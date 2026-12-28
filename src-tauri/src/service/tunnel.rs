//! 隧道池：同一连接的多个会话共用一条 SSH 隧道（或代理转发），最后一个会话关闭时隧道随之关闭。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::hostkey::HostKeyService;
use crate::core::db::Dialer;
use crate::core::forward::{Forwarder, Upstream};
use crate::core::proxy::ProxyConfig;
use crate::core::ssh::{SshHost, jump};
use crate::error::{self, ApiResult};
use crate::model::{Connection, SshProfile};

/// 建立隧道需要的信息，密码已经填好。配置变化时不再共用旧隧道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSpec {
    /// 依次登录的 SSH 主机，为空表示不用 SSH。
    pub ssh: Vec<SshHost>,
    pub proxy: Option<ProxyConfig>,
    /// 数据库的地址。
    pub host: String,
    pub port: u16,
    /// 转发端口可以按 HTTP 代理应答 CONNECT。
    pub http: bool,
    pub timeout: Duration,
}

impl TunnelSpec {
    /// ssh 是连接选的 SSH 配置（已填好密码），proxy 是这个连接实际要经过的代理（自定义的或设置里的）。
    /// 不用 SSH 隧道也不经代理时返回 None。
    pub fn from_conn(
        c: &Connection,
        ssh: Option<&SshProfile>,
        proxy: Option<ProxyConfig>,
    ) -> Option<Self> {
        let proxy = proxy.filter(ProxyConfig::enabled);
        if c.kind.is_file() || !(ssh.is_some() || proxy.is_some()) {
            return None;
        }
        Some(TunnelSpec {
            ssh: ssh.map(SshProfile::chain).unwrap_or_default(),
            proxy,
            host: c.host.clone(),
            port: c.port(),
            http: false,
            timeout: Duration::from_secs(c.connect_timeout.into()),
        })
    }
}

#[derive(Default)]
struct Slot {
    spec: Option<TunnelSpec>,
    /// 会话持有隧道，这里只记着，没有会话时隧道自动关闭。
    fwd: Weak<Forwarder>,
}

pub struct TunnelService {
    host_keys: Arc<HostKeyService>,
    /// 连接 ID 和目标地址 → 隧道。每个目标一把异步锁，同时打开多个会话时只建一条隧道。
    slots: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Slot>>>>,
}

impl TunnelService {
    pub fn new(host_keys: Arc<HostKeyService>) -> Arc<Self> {
        Arc::new(TunnelService {
            host_keys,
            slots: Mutex::new(HashMap::new()),
        })
    }

    pub fn host_keys(&self) -> &Arc<HostKeyService> {
        &self.host_keys
    }

    /// 取可用的隧道；没有、已断开或配置已改时新建。conn_id 为空（测试未保存的连接）时不共用。
    pub async fn get(
        &self,
        conn_id: &str,
        conn_name: &str,
        spec: &TunnelSpec,
    ) -> ApiResult<Arc<Forwarder>> {
        if conn_id.is_empty() {
            return self.create(conn_id, conn_name, spec).await.map(Arc::new);
        }
        let slot = self
            .slots
            .lock()
            .unwrap()
            .entry(format!("{conn_id}\0{}:{}", spec.host, spec.port))
            .or_default()
            .clone();
        let mut s = slot.lock().await;
        if s.spec.as_ref() == Some(spec)
            && let Some(f) = s.fwd.upgrade()
            && !f.is_closed()
        {
            return Ok(f);
        }
        let f = Arc::new(self.create(conn_id, conn_name, spec).await?);
        s.spec = Some(spec.clone());
        s.fwd = Arc::downgrade(&f);
        Ok(f)
    }

    async fn create(
        &self,
        conn_id: &str,
        conn_name: &str,
        spec: &TunnelSpec,
    ) -> ApiResult<Forwarder> {
        let upstream = match (spec.ssh.last(), &spec.proxy) {
            (Some(server), _) => {
                let opts = self.host_keys.dial_options(conn_id, conn_name);
                let client = jump::connect_chain(
                    &spec.ssh,
                    &opts,
                    spec.proxy.as_ref(),
                    &CancellationToken::new(),
                )
                .await
                .map_err(|e| error::SSH_FAILED.msg(e.msg()))?;
                info!(conn = %conn_name, ssh = %server.addr(), jumps = spec.ssh.len() - 1, "SSH 隧道已建立");
                Upstream::Ssh {
                    client,
                    name: server.addr(),
                }
            }
            (None, Some(p)) => Upstream::Proxy(p.clone()),
            (None, None) => return Err(error::SERVICE_ERROR.err()),
        };
        Forwarder::start(upstream, &spec.host, spec.port, spec.http, spec.timeout)
            .await
            .map_err(|e| error::TUNNEL_FAILED.cause(e))
    }
}

/// 连接用的拨号器：打开会话时从隧道池取隧道。
pub struct ConnDialer {
    pub svc: Arc<TunnelService>,
    pub conn_id: String,
    pub conn_name: String,
    pub spec: TunnelSpec,
}

impl ConnDialer {
    fn to(&self, host: &str, port: u16, http: bool) -> Arc<dyn Dialer> {
        let mut spec = self.spec.clone();
        spec.host = host.to_string();
        spec.port = port;
        spec.http = http;
        Arc::new(ConnDialer {
            svc: self.svc.clone(),
            conn_id: self.conn_id.clone(),
            conn_name: self.conn_name.clone(),
            spec,
        })
    }
}

#[async_trait]
impl Dialer for ConnDialer {
    async fn dial(&self) -> ApiResult<Arc<Forwarder>> {
        self.svc
            .get(&self.conn_id, &self.conn_name, &self.spec)
            .await
    }

    fn retarget(&self, host: &str, port: u16) -> Arc<dyn Dialer> {
        self.to(host, port, false)
    }

    fn retarget_http(&self, host: &str, port: u16) -> Arc<dyn Dialer> {
        self.to(host, port, true)
    }
}
