//! SSH 隧道：登录 SSH 服务器（可经跳板机、代理），通过 direct-tcpip 通道连接数据库端口。

pub mod auth;
pub mod jump;
pub mod keyfile;
pub mod known_hosts;

use std::borrow::Cow;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use russh::client::{self, DisconnectReason, Handle};
use russh::kex;
use russh::keys::PublicKeyOrCertificate;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use tracing::info;

use crate::core::proxy::{self, ProxyConfig};
use crate::i18n::Msg;
use crate::util::join_host_port;
use known_hosts::{Check, HostKeyStore, fingerprint};

/// TCP 连接加 SSH 握手、认证的默认超时，等用户确认指纹的时间不计入。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
/// 隧道的保活间隔，网络断开后几个周期内能发现。
pub const KEEPALIVE: Duration = Duration::from_secs(30);
/// 连续这么多次保活无响应就判定断开。
const KEEPALIVE_MAX: usize = 3;
/// 跳板机最多几级。
pub const MAX_JUMPS: usize = 5;
/// russh 默认不提供的密钥交换算法，排在最后，有些服务器只支持这几种。
const FALLBACK_KEX: [kex::Name; 4] = [
    kex::DH_G16_SHA512,
    kex::DH_G18_SHA512,
    kex::DH_G17_SHA512,
    kex::DH_G15_SHA512,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SshAuth {
    #[default]
    Password,
    /// 密钥管理里的私钥。
    Key,
    /// ssh-agent 里的密钥。
    Agent,
}

/// 一台 SSH 主机：隧道主机或跳板机。密码不写入 ssh.json，由 secrets 保存；私钥按 ID 引用密钥管理里的密钥。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SshHost {
    /// 跳板机的 ID，按它保存密码，增删跳板机时其他跳板机的密码不会错位。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub host: String,
    /// 0 表示 22。
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub auth: SshAuth,
    /// 私钥认证时用的密钥（密钥管理里的 ID）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// 登录前从密钥管理填入的私钥内容，不保存。
    #[serde(skip)]
    pub key_data: String,
    /// 私钥密码：登录前从密钥管理填入；导入其他软件的连接时和 key_file 一起出现。不保存。
    #[serde(skip)]
    pub passphrase: String,
    /// 只在导入其他软件的连接时出现：私钥文件路径（可以用 ~），导入时读进密钥管理，换成 key_id。
    #[serde(skip)]
    pub key_file: String,
}

impl SshHost {
    pub fn port(&self) -> u16 {
        if self.port == 0 { 22 } else { self.port }
    }

    pub fn addr(&self) -> String {
        join_host_port(&self.host, self.port())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("{}", .0.text())]
    Failed(Msg),
    #[error("用户拒绝信任该主机指纹")]
    HostKeyRejected,
    #[error("{}", mismatch(.host, .got, .expected).text())]
    HostKeyMismatch {
        host: String,
        got: String,
        expected: String,
    },
    #[error("已取消")]
    Cancelled,
    #[error("{}", describe(.0).text())]
    Russh(#[from] russh::Error),
}

impl SshError {
    /// 返回给前端的消息。
    pub fn msg(&self) -> Msg {
        match self {
            SshError::Failed(m) => m.clone(),
            SshError::HostKeyRejected => msg!("err.ssh.hostKeyRejected", "用户拒绝信任该主机指纹"),
            SshError::HostKeyMismatch {
                host,
                got,
                expected,
            } => mismatch(host, got, expected),
            SshError::Cancelled => msg!("err.ssh.cancelled", "已取消"),
            SshError::Russh(e) => describe(e),
        }
    }
}

fn mismatch(host: &str, got: &str, expected: &str) -> Msg {
    msg!(
        "err.ssh.hostKeyMismatch",
        "主机 {host} 的指纹与已记录的不一致（收到 {got}，记录为 {expected}），可能存在中间人攻击",
        host,
        got,
        expected
    )
}

fn describe(e: &russh::Error) -> Msg {
    use russh::Error as E;
    match e {
        E::KeepaliveTimeout => msg!(
            "err.ssh.keepaliveTimeout",
            "连续多个周期保活无响应，连接已断开"
        ),
        E::HUP | E::Disconnect => msg!("err.ssh.serverClosed", "服务器关闭了连接"),
        E::ConnectionTimeout => msg!("err.ssh.timeout", "连接超时"),
        E::IO(io) => msg!("err.ssh.connectionLost", "连接断开").with_cause(io),
        E::NoCommonAlgo { kind, .. } => {
            msg!(
                "err.ssh.noCommonAlgo",
                "与服务器没有共同支持的 {kind} 算法",
                kind = format!("{kind:?}")
            )
        }
        E::Version => msg!(
            "err.ssh.notSshServer",
            "对方不是 SSH 服务器（版本标识无效）"
        ),
        other => msg!("err.ssh.other", "SSH 错误").with_cause(other),
    }
}

/// 遇到未知主机时询问用户是否信任；cancel 取消时应尽快返回 false。
pub struct HostKeyQuery {
    pub host: String,
    pub key_type: String,
    pub fingerprint: String,
    pub cancel: CancellationToken,
}

pub type TrustFn =
    Arc<dyn Fn(HostKeyQuery) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct DialOptions {
    pub host_keys: Arc<HostKeyStore>,
    /// 为 None 时未知主机一律拒绝。
    pub trust: Option<TrustFn>,
    pub timeout: Duration,
    pub keepalive: Option<Duration>,
}

/// 握手超时计时器：等用户确认指纹的时间不计入。
#[derive(Default)]
struct PauseClock {
    state: Mutex<(Duration, Option<Instant>)>,
}

impl PauseClock {
    fn pause(&self) {
        self.state.lock().unwrap().1 = Some(Instant::now());
    }

    fn resume(&self) {
        let mut s = self.state.lock().unwrap();
        if let Some(since) = s.1.take() {
            s.0 += since.elapsed();
        }
    }

    async fn expired(&self, start: Instant, timeout: Duration) {
        loop {
            let (paused, since) = *self.state.lock().unwrap();
            if since.is_some() {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            let elapsed = start.elapsed().saturating_sub(paused);
            if elapsed >= timeout {
                return;
            }
            tokio::time::sleep(timeout - elapsed).await;
        }
    }
}

pub struct ClientHandler {
    host: String,
    port: u16,
    store: Arc<HostKeyStore>,
    trust: Option<TrustFn>,
    cancel: CancellationToken,
    clock: Arc<PauseClock>,
}

impl client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        let key = key.public_key();
        // 其他连接正在等用户确认指纹时要排队，这段时间不算连接超时。
        self.clock.pause();
        let _guard = self.store.lock().await;
        self.clock.resume();
        let name = match self.port {
            22 => self.host.clone(),
            port => join_host_port(&self.host, port),
        };
        match self.store.check(&self.host, self.port, &key) {
            Err(e) => Err(SshError::Failed(
                msg!("err.ssh.knownHostsReadFailed", "读取 known_hosts 失败").with_cause(e),
            )),
            Ok(Check::Known) => Ok(true),
            Ok(Check::Mismatch(expected)) => Err(SshError::HostKeyMismatch {
                host: name,
                got: fingerprint(&key),
                expected: expected.join(", "),
            }),
            Ok(Check::Unknown) => {
                let Some(trust) = &self.trust else {
                    return Err(SshError::HostKeyRejected);
                };
                let query = HostKeyQuery {
                    host: name,
                    key_type: key.algorithm().as_str().to_string(),
                    fingerprint: fingerprint(&key),
                    cancel: self.cancel.clone(),
                };
                self.clock.pause();
                let ok = trust(query).await;
                self.clock.resume();
                if !ok {
                    return Err(SshError::HostKeyRejected);
                }
                self.store.add(&self.host, self.port, &key).map_err(|e| {
                    SshError::Failed(
                        msg!("err.ssh.knownHostsWriteFailed", "写入 known_hosts 失败")
                            .with_cause(e),
                    )
                })?;
                Ok(true)
            }
        }
    }

    async fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> Result<(), SshError> {
        let addr = join_host_port(&self.host, self.port);
        match reason {
            DisconnectReason::ReceivedDisconnect(d) => {
                info!(host = %addr, reason = %d.message, "SSH 连接被服务器关闭");
                Ok(())
            }
            DisconnectReason::Error(e) => {
                info!(host = %addr, err = %e, "SSH 连接断开");
                Err(e)
            }
        }
    }
}

/// 包一层底层连接（TCP，或跳板机上的 direct-tcpip channel）：kill 取消后读写立即报错，SSH 会话随之结束。
/// 用来在握手卡住、隧道关闭时可靠地关闭连接（russh 的会话跑在独立任务里）。
struct Killable<S> {
    inner: S,
    killed: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<S> Killable<S> {
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        match self.killed.as_mut().poll(cx) {
            Poll::Ready(()) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "连接已关闭",
            )),
            Poll::Pending => Ok(()),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Killable<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Killable<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub struct SshClient {
    handle: Handle<ClientHandler>,
    kill: CancellationToken,
    /// 经跳板机连接时的上一级连接，只供这条连接使用，随它一起关闭。
    via: Option<Arc<SshClient>>,
}

impl SshClient {
    pub fn close(&self) {
        self.kill.cancel();
        if let Some(v) = &self.via {
            v.close();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.kill.is_cancelled()
            || self.handle.is_closed()
            || self.via.as_ref().is_some_and(|v| v.is_closed())
    }

    /// 通过 direct-tcpip 让服务器连接 t，在这条 channel 上建立到 t 的 SSH 连接；jump 是本连接在提示里的名称。
    /// 返回的连接持有本连接，关闭时一起关闭。
    pub async fn connect_via(
        self: &Arc<Self>,
        jump: &str,
        t: &SshHost,
        opts: &DialOptions,
        cancel: &CancellationToken,
    ) -> Result<Arc<SshClient>, SshError> {
        let method = auth::prepare(t).await?;
        let stream = self
            .open_tunnel(jump, &t.host, t.port(), opts.timeout, cancel)
            .await?;
        handshake(stream, t, method, opts, cancel, Some(self.clone())).await
    }

    /// 通过 direct-tcpip 让服务器连接 host:port，返回这条 channel 上的字节流；jump 是本连接在提示里的名称。
    pub async fn open_tunnel(
        &self,
        jump: &str,
        host: &str,
        port: u16,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<russh::ChannelStream<client::Msg>, SshError> {
        let addr = join_host_port(host, port);
        let failed = || {
            msg!(
                "err.ssh.channelFailed",
                "{jump} 无法连接到 {addr}",
                jump,
                addr
            )
        };
        let open = self
            .handle
            .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0);
        let channel = tokio::select! {
            _ = cancel.cancelled() => return Err(SshError::Cancelled),
            r = tokio::time::timeout(timeout, open) => match r {
                Ok(Ok(ch)) => ch,
                Ok(Err(russh::Error::ChannelOpenFailure(f))) => {
                    return Err(SshError::Failed(failed().with_cause(f.description())));
                }
                Ok(Err(e)) => return Err(SshError::Failed(failed().with_cause(e))),
                Err(_) => return Err(SshError::Failed(msg!("err.ssh.channelTimeout", "{jump} 连接 {addr} 超时", jump, addr))),
            },
        };
        Ok(channel.into_stream())
    }
}

impl Drop for SshClient {
    fn drop(&mut self) {
        self.kill.cancel();
    }
}

/// 建立 SSH 连接并完成认证；proxy 不为空时经代理连接。cancel 取消会中断 TCP 连接和握手。
pub async fn connect(
    t: &SshHost,
    opts: &DialOptions,
    proxy: Option<&ProxyConfig>,
    cancel: &CancellationToken,
) -> Result<Arc<SshClient>, SshError> {
    let method = auth::prepare(t).await?;
    let tcp = tokio::select! {
        _ = cancel.cancelled() => return Err(SshError::Cancelled),
        r = proxy::dial(proxy, &t.host, t.port(), opts.timeout) => r.map_err(SshError::Failed)?,
    };
    handshake(tcp, t, method, opts, cancel, None).await
}

/// 在已建立的底层连接上完成 SSH 握手和认证。
async fn handshake<S>(
    stream: S,
    t: &SshHost,
    method: auth::AuthMethod,
    opts: &DialOptions,
    cancel: &CancellationToken,
    via: Option<Arc<SshClient>>,
) -> Result<Arc<SshClient>, SshError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let addr = t.addr();
    let kill = cancel.child_token();
    let guard = kill.clone().drop_guard();
    let clock = Arc::new(PauseClock::default());
    let handler = ClientHandler {
        host: t.host.clone(),
        port: t.port(),
        store: opts.host_keys.clone(),
        trust: opts.trust.clone(),
        cancel: kill.clone(),
        clock: clock.clone(),
    };

    let mut config = client::Config::default();
    config.keepalive_interval = opts.keepalive;
    config.keepalive_max = KEEPALIVE_MAX;
    config.nodelay = true;
    config.preferred.kex.to_mut().extend(FALLBACK_KEX);
    let algos = opts.host_keys.known_algorithms(&t.host, t.port());
    if !algos.is_empty() {
        config.preferred.key = Cow::Owned(algos);
    }

    let stream = Killable {
        inner: stream,
        killed: Box::pin(kill.clone().cancelled_owned()),
    };
    let start = Instant::now();
    let login = async {
        let mut handle = client::connect_stream(Arc::new(config), stream, handler).await?;
        auth::authenticate(&mut handle, &t.user, method).await?;
        Ok::<_, SshError>(handle)
    };
    let handle = tokio::select! {
        r = login => r?,
        _ = cancel.cancelled() => return Err(SshError::Cancelled),
        _ = clock.expired(start, opts.timeout) => {
            return Err(SshError::Failed(msg!("err.ssh.handshakeTimeout", "与 {addr} 的 SSH 握手超时", addr)));
        }
    };
    guard.disarm();
    Ok(Arc::new(SshClient { handle, kill, via }))
}
