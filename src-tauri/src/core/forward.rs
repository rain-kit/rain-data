//! 本机端口转发：数据库驱动连接 127.0.0.1 上的随机端口，每条连接经 SSH 通道或代理转到数据库。

use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::core::proxy::{self, ProxyConfig};
use crate::core::ssh::SshClient;
use crate::i18n::Msg;

/// CONNECT 请求头的最大长度。
const MAX_CONNECT_HEAD: usize = 8192;

pub enum Upstream {
    /// name 是 SSH 主机的地址，出错时提示。
    Ssh {
        client: Arc<SshClient>,
        name: String,
    },
    Proxy(ProxyConfig),
}

struct Shared {
    upstream: Upstream,
    host: String,
    port: u16,
    /// 客户端可能先发 HTTP CONNECT。
    http: bool,
    timeout: Duration,
    stop: CancellationToken,
    /// 最近一次转发失败的原因：驱动只能看到连接被关闭，连接失败时用它说明原因。
    error: Mutex<Option<Msg>>,
}

pub struct Forwarder {
    port: u16,
    shared: Arc<Shared>,
}

impl Forwarder {
    /// 开始监听，把每条连接转到 host:port；timeout 是经上游建立连接的超时。
    /// http 为 true 时，客户端先发 CONNECT 就按 HTTP 代理应答，目标地址不看请求里写的；不发的直接转发。
    pub async fn start(
        upstream: Upstream,
        host: &str,
        port: u16,
        http: bool,
        timeout: Duration,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let local = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            upstream,
            host: host.to_string(),
            port,
            http,
            timeout,
            stop: CancellationToken::new(),
            error: Mutex::new(None),
        });
        tokio::spawn(accept_loop(listener, shared.clone()));
        Ok(Forwarder {
            port: local,
            shared,
        })
    }

    /// 本机监听的端口。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 转发到的端口。
    pub fn target_port(&self) -> u16 {
        self.shared.port
    }

    /// SSH 连接已断开，需要重建。
    pub fn is_closed(&self) -> bool {
        self.shared.stop.is_cancelled()
            || matches!(&self.shared.upstream, Upstream::Ssh { client, .. } if client.is_closed())
    }

    /// 取出最近一次转发失败的原因。
    pub fn take_error(&self) -> Option<Msg> {
        self.shared.error.lock().unwrap().take()
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.shared.stop.cancel();
        if let Upstream::Ssh { client, .. } = &self.shared.upstream {
            client.close();
        }
    }
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    loop {
        let sock = tokio::select! {
            _ = shared.stop.cancelled() => return,
            r = listener.accept() => match r {
                Ok((s, _)) => s,
                Err(e) => {
                    warn!(err = %e, "转发端口接受连接失败");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let _ = sock.set_nodelay(true);
        tokio::spawn(relay(sock, shared.clone()));
    }
}

/// 客户端先发 CONNECT 时读完请求头并返回 true。请求头不完整时出错。
async fn read_connect(sock: &mut TcpStream) -> io::Result<bool> {
    const VERB: &[u8] = b"CONNECT ";
    let mut first = [0];
    if sock.peek(&mut first).await? == 0 || first[0] != VERB[0] {
        return Ok(false);
    }
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_CONNECT_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        head.push(sock.read_u8().await?);
    }
    if head.starts_with(VERB) {
        Ok(true)
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

async fn relay(mut sock: TcpStream, shared: Arc<Shared>) {
    let stop = &shared.stop;
    let mut connect = false;
    if shared.http {
        let head = tokio::time::timeout(shared.timeout, read_connect(&mut sock));
        match head.await {
            Ok(Ok(c)) => connect = c,
            _ => return,
        }
    }
    let ready = async |sock: &mut TcpStream| match connect {
        true => sock.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await,
        false => Ok(()),
    };
    let fail = |m: Msg| {
        warn!(target = %format!("{}:{}", shared.host, shared.port), err = %m.text(), "转发失败");
        *shared.error.lock().unwrap() = Some(m);
    };
    let r = match &shared.upstream {
        Upstream::Ssh { client, name } => {
            match client
                .open_tunnel(name, &shared.host, shared.port, shared.timeout, stop)
                .await
            {
                Ok(mut remote) => tokio::select! {
                    _ = stop.cancelled() => Ok(()),
                    r = async {
                        ready(&mut sock).await?;
                        tokio::io::copy_bidirectional(&mut sock, &mut remote).await
                    } => r.map(|_| ()),
                },
                Err(e) => return fail(e.msg()),
            }
        }
        Upstream::Proxy(p) => {
            match proxy::dial(Some(p), &shared.host, shared.port, shared.timeout).await {
                Ok(mut remote) => tokio::select! {
                    _ = stop.cancelled() => Ok(()),
                    r = async {
                        ready(&mut sock).await?;
                        tokio::io::copy_bidirectional(&mut sock, &mut remote).await
                    } => r.map(|_| ()),
                },
                Err(m) => return fail(m),
            }
        }
    };
    if let Err(e) = r
        && !stop.is_cancelled()
    {
        tracing::debug!(err = %e, "转发连接结束");
    }
}
