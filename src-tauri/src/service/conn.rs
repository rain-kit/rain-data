use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::Serialize;
use tracing::{error, info, warn};

use super::proxy::ProxyService;
use super::tunnel::{ConnDialer, TunnelService, TunnelSpec};
use crate::core::db::{self, ConnectOptions, Dialer, SentinelOptions, Session};
use crate::core::proxy::ProxyConfig;
use crate::core::redis::KvSession;
use crate::core::redis::cluster::{Connector, format_addr};
use crate::error::{self, ApiError, ApiResult};
use crate::events::{self, EventSink};
use crate::i18n::pick;
use crate::model::{
    ConnView, Connection, DbGroup, ProxyMode, REDIS_PORT, SENTINEL_PORT, SaveConnReq, TestResult, parse_addr,
};
use crate::secrets::{self, Secrets};
use crate::store::{ConnStore, StoreError};
use crate::util::{expand_home, new_id};

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => error::CONN_NOT_FOUND.err(),
            StoreError::Json(e) => error::CONN_FILE_INVALID.cause(e),
            StoreError::Io(e) => error::CONN_FILE_IO.cause(e),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportConnFailure {
    pub name: String,
    pub error: ApiError,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportConnResult {
    pub imported: usize,
    pub failed: Vec<ImportConnFailure>,
}

pub struct ConnService {
    store: ConnStore,
    secrets: Arc<Secrets>,
    proxy: ProxyService,
    events: Arc<dyn EventSink>,
    tunnels: Arc<TunnelService>,
    /// 不保存密码的连接，本次运行中输入过的密码。
    typed: Mutex<HashMap<String, String>>,
}

/// 建立会话：经隧道连接时先准备好转发端口（等用户确认指纹的时间不算），再连接数据库，超过 connect_timeout 时放弃。
pub async fn open_session(opts: &ConnectOptions) -> ApiResult<Box<dyn Session>> {
    let opts = dial(opts).await?;
    let connect = async {
        let mut s = db::connect(&opts).await.map_err(|e| connect_error(&opts, e))?;
        db::init_session(s.as_mut(), &opts)
            .await
            .map_err(|(sql, e)| error::CONN_INIT_FAILED.cause(format!("{sql}\n{}", e.message)))?;
        Ok(s)
    };
    tokio::time::timeout(opts.connect_timeout, connect)
        .await
        .unwrap_or_else(|_| Err(connect_timeout(&opts)))
}

/// Redis 连接默认进入的数据库编号。
pub fn kv_db(c: &Connection) -> u32 {
    c.database.parse().unwrap_or(0)
}

/// 建立 Redis 连接并进入 db 号数据库。经 Sentinel 连接时先查到当前的主节点；
/// Cluster 时依次尝试种子节点，用第一个连上的作为入口。
pub async fn open_kv(opts: &ConnectOptions, db: u32, timeout: Option<Duration>) -> ApiResult<KvSession> {
    if let Some(seeds) = &opts.cluster {
        return open_cluster(opts, seeds, timeout).await;
    }
    let master;
    let opts = match &opts.sentinel {
        Some(s) => {
            master = find_master(opts, s).await?;
            &master
        }
        None => opts,
    };
    connect_kv(opts, db, timeout).await
}

/// 用 f 建立一条独占的 Redis 连接（订阅、MONITOR）：经 Sentinel 时连主节点，Cluster 时连第一个种子节点。
pub async fn open_kv_with<T, F, Fut>(opts: &ConnectOptions, f: F) -> ApiResult<T>
where
    F: FnOnce(ConnectOptions) -> Fut,
    Fut: Future<Output = db::DbResult<T>>,
{
    let master;
    let opts = match &opts.sentinel {
        Some(s) => {
            master = find_master(opts, s).await?;
            &master
        }
        None => opts,
    };
    let mut o = opts.clone();
    o.cluster = None;
    let o = dial(&o).await?.into_owned();
    match tokio::time::timeout(o.connect_timeout, f(o.clone())).await {
        Ok(r) => r.map_err(|e| connect_error(&o, e)),
        Err(_) => Err(connect_timeout(&o)),
    }
}

/// 连接一个 Redis 节点。
async fn connect_kv(opts: &ConnectOptions, db: u32, timeout: Option<Duration>) -> ApiResult<KvSession> {
    let opts = dial(opts).await?;
    let connect = async {
        KvSession::connect(&opts, db, timeout)
            .await
            .map_err(|e| connect_error(&opts, e))
    };
    tokio::time::timeout(opts.connect_timeout, connect)
        .await
        .unwrap_or_else(|_| Err(connect_timeout(&opts)))
}

/// 连接另一个地址用的参数：经隧道或代理时转发到这个地址。
fn retarget(opts: &ConnectOptions, host: &str, port: u16) -> ConnectOptions {
    let mut o = opts.clone();
    o.host = host.to_string();
    o.port = port;
    o.sentinel = None;
    o.cluster = None;
    o.dialer = opts.dialer.as_ref().map(|d| d.retarget(host, port));
    o
}

async fn open_cluster(opts: &ConnectOptions, seeds: &[(String, u16)], timeout: Option<Duration>) -> ApiResult<KvSession> {
    let base = retarget(opts, &opts.host, opts.port);
    let connector: Connector = {
        let base = base.clone();
        Arc::new(move |host: String, port: u16| {
            let o = retarget(&base, &host, port);
            Box::pin(async move {
                connect_kv(&o, 0, timeout)
                    .await
                    .map_err(|e| db::DbError::new(format!("{}: {}", format_addr(&(host, port)), e.msg.text())))
            })
        })
    };
    let mut last = None;
    for (host, port) in seeds {
        let o = retarget(&base, host, *port);
        let r = match connect_kv(&o, 0, timeout).await {
            Ok(s) => s
                .into_cluster((host.clone(), *port), connector.clone())
                .await
                .map_err(|e| error::DB_CONNECT_FAILED.cause(e)),
            Err(e) => Err(e),
        };
        match r {
            Ok(s) => return Ok(s),
            Err(e) => {
                warn!(node = %format_addr(&(host.clone(), *port)), err = ?e, "Cluster 节点连接失败");
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| error::DB_CONNECT_FAILED.err()))
}

/// 依次询问各个 Sentinel，返回连接主节点用的参数（主机和端口换成主节点的，经隧道时转发到主节点）。
async fn find_master(opts: &ConnectOptions, s: &SentinelOptions) -> ApiResult<ConnectOptions> {
    let at = |host: &str, port: u16| retarget(opts, host, port);
    let mut last = None;
    for (host, port) in &s.addrs {
        let mut o = at(host, *port);
        o.user = s.user.clone();
        o.password = s.password.clone();
        let o = match dial(&o).await {
            Ok(o) => o,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let ask = async {
            let session = KvSession::connect(&o, 0, Some(o.connect_timeout))
                .await
                .map_err(|e| connect_error(&o, e))?;
            session
                .sentinel_master(&s.master)
                .await
                .map_err(|e| error::DB_CONNECT_FAILED.cause(e))
        };
        let r = tokio::time::timeout(o.connect_timeout, ask)
            .await
            .unwrap_or_else(|_| Err(connect_timeout(&o)));
        match r {
            Ok(Some((h, p))) => {
                info!(sentinel = %format!("{host}:{port}"), master = %s.master, addr = %format!("{h}:{p}"), "Sentinel 返回主节点");
                return Ok(at(&h, p));
            }
            Ok(None) => {
                let master = &s.master;
                last = Some(error::DB_CONNECT_FAILED.msg(msg!(
                    "err.kv.sentinelNoMaster",
                    "Sentinel 不认识主节点名称 {master}",
                    master
                )));
            }
            Err(e) => {
                warn!(sentinel = %format!("{host}:{port}"), err = ?e, "Sentinel 连接失败");
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| error::DB_CONNECT_FAILED.err()))
}

/// 经隧道或代理连接时先准备转发端口，改为连接 127.0.0.1 上的转发端口。
async fn dial(opts: &ConnectOptions) -> ApiResult<Cow<'_, ConnectOptions>> {
    let mut opts = Cow::Borrowed(opts);
    if let Some(d) = &opts.dialer {
        let fwd = d.dial().await?;
        fwd.take_error();
        let o = opts.to_mut();
        o.tls_host = std::mem::replace(&mut o.host, "127.0.0.1".into());
        o.port = fwd.port();
        o.forward = Some(fwd);
    }
    Ok(opts)
}

fn connect_error(opts: &ConnectOptions, e: db::DbError) -> ApiError {
    match opts.forward.as_ref().and_then(|f| f.take_error()) {
        Some(m) => error::TUNNEL_FAILED.msg(m),
        None => error::DB_CONNECT_FAILED.cause(e),
    }
}

fn connect_timeout(opts: &ConnectOptions) -> ApiError {
    let secs = opts.connect_timeout.as_secs();
    error::DB_CONNECT_FAILED.msg(msg!("err.db.connectTimeout", "连接超时（{secs} 秒）", secs))
}

impl ConnService {
    pub fn new(
        store: ConnStore,
        secrets: Secrets,
        events: Arc<dyn EventSink>,
        tunnels: Arc<TunnelService>,
    ) -> Self {
        let secrets = Arc::new(secrets);
        ConnService {
            store,
            proxy: ProxyService::new(secrets.clone()),
            secrets,
            events,
            tunnels,
            typed: Mutex::new(HashMap::new()),
        }
    }

    /// 设置里的默认代理。
    pub fn proxy(&self) -> &ProxyService {
        &self.proxy
    }

    /// 连接实际要经过的代理。选了默认代理但设置里没有启用时报错，不直接连接。
    fn proxy_for(&self, c: &Connection) -> ApiResult<Option<ProxyConfig>> {
        match c.proxy_mode {
            _ if c.kind.is_file() => Ok(None),
            ProxyMode::None => Ok(None),
            ProxyMode::Custom => Ok(Some(c.proxy.clone())),
            ProxyMode::Default => match self.proxy.current()? {
                Some(p) => Ok(Some(p)),
                None => {
                    let name = &c.name;
                    Err(error::CONN_INVALID.msg(msg!(
                        "err.conn.proxyNotConfigured",
                        "连接“{name}”设置了使用默认代理，但设置里还没有配置代理",
                        name
                    )))
                }
            },
        }
    }

    fn options(&self, c: &Connection) -> ApiResult<ConnectOptions> {
        let dialer = TunnelSpec::from_conn(c, self.proxy_for(c)?).map(|spec| {
            Arc::new(ConnDialer {
                svc: self.tunnels.clone(),
                conn_id: c.id.clone(),
                conn_name: c.name.clone(),
                spec,
            }) as Arc<dyn Dialer>
        });
        Ok(ConnectOptions {
            kind: c.kind,
            host: c.host.clone(),
            port: c.port(),
            user: c.user.clone(),
            password: c.password.clone(),
            database: c.database.clone(),
            file: expand_home(&c.file),
            connect_timeout: Duration::from_secs(c.connect_timeout.into()),
            read_only: c.read_only,
            charset: c.charset.clone(),
            time_zone: c.time_zone.clone(),
            init_sql: c.init_sql.clone(),
            ssl: c.ssl.clone(),
            tls_host: String::new(),
            dialer,
            forward: None,
            sentinel: c.kv.sentinel.enabled().then(|| {
                let s = &c.kv.sentinel;
                let first = (c.host.clone(), c.port());
                Arc::new(SentinelOptions {
                    master: s.master.clone(),
                    addrs: std::iter::once(first)
                        .chain(s.nodes.iter().filter_map(|n| parse_addr(n, SENTINEL_PORT)))
                        .collect(),
                    user: s.user.clone(),
                    password: s.password.clone(),
                })
            }),
            cluster: c.kv.cluster.enabled.then(|| {
                let first = (c.host.clone(), c.port());
                Arc::new(
                    std::iter::once(first)
                        .chain(c.kv.cluster.nodes.iter().filter_map(|n| parse_addr(n, REDIS_PORT)))
                        .collect(),
                )
            }),
        })
    }

    fn changed(&self) {
        self.events
            .emit(events::CONN_CHANGED, serde_json::Value::Null);
    }

    fn view(&self, mut c: Connection) -> ConnView {
        let saved_secrets = self.secrets.kinds(&c.id);
        let has_password = saved_secrets.iter().any(|k| k == secrets::PASSWORD);
        c.clear_secrets();
        let caps = c.kind.caps();
        ConnView {
            conn: c,
            has_password,
            saved_secrets,
            caps,
        }
    }

    /// 把已保存的密码填入连接中为空的密码类字段。
    fn fill_secrets(&self, c: &mut Connection) -> ApiResult<()> {
        self.secrets
            .fill(c)
            .map_err(|e| error::SECRET_READ_FAILED.cause(e))
    }

    pub fn list(&self) -> ApiResult<Vec<ConnView>> {
        let list = self
            .store
            .list()
            .inspect_err(|e| error!(err = %e, "读取连接列表失败"))?;
        Ok(list.into_iter().map(|c| self.view(c)).collect())
    }

    pub fn get(&self, id: &str) -> ApiResult<ConnView> {
        Ok(self.view(self.store.get(id)?))
    }

    /// 连接的名称，日志用。
    pub fn name(&self, id: &str) -> String {
        self.store.get(id).map(|c| c.name).unwrap_or_default()
    }

    /// 读取连接并填好密码，得到建立会话的参数。
    /// 不保存密码的连接用 password，没传时用本次运行中输入过的，都没有时返回 CONN_PASSWORD_REQUIRED。
    pub fn connect_options(
        &self,
        id: &str,
        password: Option<String>,
    ) -> ApiResult<(Connection, ConnectOptions)> {
        let mut c = self.store.get(id)?;
        if !c.kind.is_file() {
            self.fill_secrets(&mut c)?;
            if !c.save_password {
                match password.or_else(|| self.typed.lock().unwrap().get(id).cloned()) {
                    Some(pw) => c.password = pw,
                    None => return Err(error::CONN_PASSWORD_REQUIRED.err()),
                }
            }
        }
        let opts = self.options(&c)?;
        Ok((c, opts))
    }

    /// 连接成功后记住输入的密码，本次运行中不再询问。
    pub fn remember_password(&self, c: &Connection) {
        if !c.save_password && !c.kind.is_file() {
            self.typed
                .lock()
                .unwrap()
                .insert(c.id.clone(), c.password.clone());
        }
    }

    pub fn forget_password(&self, id: &str) {
        self.typed.lock().unwrap().remove(id);
    }

    /// 新建（ID 为空）或修改连接。
    pub fn save(&self, req: SaveConnReq) -> ApiResult<ConnView> {
        let mut c = req.conn;
        let is_new = c.id.is_empty();
        c.normalize();
        c.validate().map_err(|e| error::CONN_INVALID.msg(e))?;
        let saved = self.store.modify(|list| {
            if is_new {
                c.id = new_id();
                c.created_at = Some(Local::now());
            } else {
                let old = list
                    .iter()
                    .find(|x| x.id == c.id)
                    .ok_or(error::CONN_NOT_FOUND)?;
                c.created_at = old.created_at;
                c.db_groups = old.db_groups.clone();
                c.normalize();
            }
            self.store_secrets(&mut c, req.clear_password)?;
            match list.iter_mut().find(|x| x.id == c.id) {
                Some(slot) => *slot = c.clone(),
                None => list.push(c.clone()),
            }
            Ok::<_, ApiError>(c)
        })?;
        self.forget_password(&saved.id);
        info!(conn = %saved.name, kind = ?saved.kind, new = is_new, "连接已保存");
        self.changed();
        Ok(self.view(saved))
    }

    /// 保存密码：有值时保存，留空时保持原值（数据库密码勾选清除时删除）；不再用到的种类删除。
    fn store_secrets(&self, c: &mut Connection, clear: bool) -> ApiResult<()> {
        let id = c.id.clone();
        let name = c.name.clone();
        let used: Vec<(String, String)> = c
            .secrets_mut()
            .into_iter()
            .map(|(k, v)| (k, std::mem::take(v)))
            .collect();
        let mut writes: Vec<(String, &str)> = Vec::new();
        for (kind, value) in &used {
            if !value.is_empty() {
                writes.push((kind.clone(), value));
            } else if clear && kind == secrets::PASSWORD {
                writes.push((kind.clone(), ""));
            }
        }
        for kind in self.secrets.kinds(&id) {
            if !used.iter().any(|(k, _)| *k == kind) {
                writes.push((kind, ""));
            }
        }
        for (kind, value) in writes {
            self.secrets.set(&id, &kind, value).map_err(|e| {
                error!(conn = %name, err = %e, "保存密码失败");
                error::SECRET_STORE_FAILED.cause(e)
            })?;
        }
        Ok(())
    }

    /// 复制一个连接（含密码），名称加“副本”，放在原连接后面。
    pub fn duplicate(&self, id: &str) -> ApiResult<ConnView> {
        let mut c = self.store.get(id)?;
        self.fill_secrets(&mut c)?;
        c.id = new_id();
        c.created_at = Some(Local::now());
        c.name.push_str(pick([" 副本", " 副本", " Copy"]));
        self.store_secrets(&mut c, false)?;
        let copy = c.clone();
        self.store.modify(|list| {
            let at = list
                .iter()
                .position(|x| x.id == id)
                .map_or(list.len(), |i| i + 1);
            list.insert(at, c);
            Ok::<_, StoreError>(())
        })?;
        info!(conn = %copy.name, "连接已复制");
        self.changed();
        Ok(self.view(copy))
    }

    /// 导出连接：按列表顺序，带上已保存的密码；ids 为空时导出全部。
    pub fn export(&self, ids: &[String]) -> ApiResult<Vec<Connection>> {
        let mut list = self.store.list()?;
        if !ids.is_empty() {
            if let Some(id) = ids.iter().find(|id| !list.iter().any(|c| &c.id == *id)) {
                warn!(conn_id = %id, "要导出的连接不存在");
                return Err(error::CONN_NOT_FOUND.err());
            }
            list.retain(|c| ids.contains(&c.id));
        }
        for c in &mut list {
            self.fill_secrets(c)?;
        }
        Ok(list)
    }

    /// 导入连接，都作为新连接加在最后。配置不完整的跳过，返回跳过的连接名和原因。
    pub fn import(&self, conns: Vec<Connection>) -> ApiResult<ImportConnResult> {
        let mut failed = Vec::new();
        let mut valid = Vec::new();
        for mut c in conns {
            c.normalize();
            match c.validate() {
                Ok(()) => valid.push(c),
                Err(e) => failed.push(ImportConnFailure {
                    name: c.name.clone(),
                    error: error::CONN_INVALID.msg(e),
                }),
            }
        }
        let imported = valid.len();
        self.store.modify(|list| {
            for mut c in valid {
                c.id = new_id();
                c.created_at = Some(Local::now());
                self.store_secrets(&mut c, false)?;
                list.push(c);
            }
            Ok::<_, ApiError>(())
        })?;
        info!(imported, failed = failed.len(), "连接已导入");
        if imported > 0 {
            self.changed();
        }
        Ok(ImportConnResult { imported, failed })
    }

    pub fn delete(&self, id: &str) -> ApiResult<()> {
        let name = self.store.modify(|list| {
            let idx = list
                .iter()
                .position(|c| c.id == id)
                .ok_or(error::CONN_NOT_FOUND)?;
            Ok::<_, ApiError>(list.remove(idx).name)
        })?;
        if let Err(e) = self.secrets.delete_all(id) {
            warn!(conn = %name, err = %e, "删除连接密码失败");
        }
        self.forget_password(id);
        info!(conn = %name, "连接已删除");
        self.changed();
        Ok(())
    }

    pub fn reorder(&self, ids: &[String]) -> ApiResult<()> {
        self.store.reorder(ids)?;
        self.changed();
        Ok(())
    }

    /// 拖到其他分组：改分组并按 ids 重排，一次写入。
    pub fn move_to_group(&self, id: &str, group: &str, ids: &[String]) -> ApiResult<()> {
        self.store.move_to_group(id, group, ids)?;
        self.changed();
        Ok(())
    }

    /// 保存对象树里数据库的分组，不影响已打开的会话。
    pub fn set_db_groups(&self, id: &str, groups: Vec<DbGroup>) -> ApiResult<()> {
        self.store.modify(|list| {
            let c = list.iter_mut().find(|c| c.id == id).ok_or(StoreError::NotFound)?;
            c.db_groups = groups;
            c.normalize();
            Ok::<_, StoreError>(())
        })?;
        self.changed();
        Ok(())
    }

    /// 用编辑器里尚未保存的内容测试连接；密码留空时使用已保存的密码。不保存密码时也用输入的密码测试。
    pub async fn test(&self, req: SaveConnReq) -> ApiResult<TestResult> {
        let mut c = req.conn;
        let typed = std::mem::take(&mut c.password);
        c.normalize();
        if !c.kind.is_file() {
            c.password = typed;
        }
        c.validate().map_err(|e| error::CONN_INVALID.msg(e))?;
        if !c.id.is_empty() {
            let (save, typed) = (c.save_password, std::mem::take(&mut c.password));
            // 不保存密码时也读出已保存的 SSH、代理密码；数据库密码只在没输入、没勾选清除时读取。
            c.save_password = !req.clear_password && typed.is_empty() && save;
            self.fill_secrets(&mut c)?;
            if !typed.is_empty() {
                c.password = typed;
            }
            c.save_password = save;
        }
        // ID 留空：测试用的隧道不和已打开的会话共用。
        c.id.clear();
        let begin = Instant::now();
        let opts = self.options(&c)?;
        if !c.kind.is_sql() {
            let s = open_kv(&opts, kv_db(&c), c.kv.command_timeout()).await?;
            let info = s.server_info().await.map_err(|e| error::DB_CONNECT_FAILED.cause(e))?;
            let mode = if c.kv.sentinel.enabled() { "sentinel".into() } else { info.mode };
            return Ok(TestResult {
                elapsed_ms: begin.elapsed().as_millis() as u64,
                server_version: info.version,
                mode: Some(mode),
            });
        }
        let mut s = open_session(&opts).await?;
        let version = s.server_version().await;
        s.close().await;
        Ok(TestResult {
            elapsed_ms: begin.elapsed().as_millis() as u64,
            server_version: version.map_err(|e| error::DB_CONNECT_FAILED.cause(e))?,
            mode: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::DbKind;
    use crate::events::NoopSink;
    use crate::model::tests::mysql;
    use crate::secrets::MemoryBackend;

    fn service() -> (ConnService, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("rdata-conn-{}", new_id()));
        let host_keys = super::super::hostkey::HostKeyService::new(
            crate::core::ssh::known_hosts::HostKeyStore::new(dir.join("known_hosts"), vec![]),
            Arc::new(NoopSink),
        );
        let s = ConnService::new(
            ConnStore::new(dir.join("connections.json")),
            Secrets::new(Box::new(MemoryBackend::default())),
            Arc::new(NoopSink),
            TunnelService::new(host_keys),
        );
        (s, dir)
    }

    #[test]
    fn ssh_secrets_follow_hosts() {
        use crate::core::ssh::{SshAuth, SshHost};
        let (s, dir) = service();
        let host = |auth, password: &str, passphrase: &str| SshHost {
            host: "bastion".into(),
            user: "u".into(),
            auth,
            key_file: "~/.ssh/id_ed25519".into(),
            password: password.into(),
            passphrase: passphrase.into(),
            ..Default::default()
        };
        let mut c = mysql("", "");
        c.save_password = false;
        c.ssh.enabled = true;
        c.ssh.server = host(SshAuth::Password, "sshpw", "ignored");
        c.ssh.jumps = vec![
            host(SshAuth::Key, "", "phrase1"),
            host(SshAuth::Password, "jumppw", ""),
        ];
        let v = s.save(req(c)).unwrap();
        let ids: Vec<String> = v.conn.ssh.jumps.iter().map(|j| j.id.clone()).collect();
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert!(!v.has_password);
        let mut want = vec![
            format!("jump.{}.passphrase", ids[0]),
            format!("jump.{}.password", ids[1]),
            "ssh.password".to_string(),
        ];
        want.sort();
        assert_eq!(v.saved_secrets, want);
        assert!(v.conn.ssh.server.password.is_empty());

        let (conn, opts) = s.connect_options(&v.conn.id, Some("dbpw".into())).unwrap();
        assert_eq!(opts.password, "dbpw");
        assert!(opts.dialer.is_some());
        assert_eq!(conn.ssh.server.password, "sshpw");
        assert_eq!(conn.ssh.jumps[0].passphrase, "phrase1");
        assert_eq!(conn.ssh.jumps[1].password, "jumppw");

        // 删掉第一台跳板机：第二台的密码不受影响，第一台的密码删除。
        let mut c = v.conn.clone();
        c.ssh.jumps.remove(0);
        let v = s.save(req(c)).unwrap();
        assert_eq!(
            v.saved_secrets,
            vec![format!("jump.{}.password", ids[1]), "ssh.password".to_string()]
        );
        let mut c = v.conn.clone();
        c.ssh.enabled = false;
        assert!(s.save(req(c)).unwrap().saved_secrets.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn req(c: Connection) -> SaveConnReq {
        SaveConnReq {
            conn: c,
            clear_password: false,
        }
    }

    #[test]
    fn password_is_kept_when_left_empty() {
        let (s, dir) = service();
        let mut c = mysql("", "");
        let v = s.save(req(c.clone())).unwrap();
        assert!(v.has_password);
        assert!(v.conn.password.is_empty());

        c.id = v.conn.id.clone();
        c.password.clear();
        c.name = "renamed".into();
        let v = s.save(req(c.clone())).unwrap();
        assert!(v.has_password);
        let (_, opts) = s.connect_options(&c.id, None).unwrap();
        assert_eq!(opts.password, "pw");
        assert_eq!(opts.port, 3306);

        let v = s
            .save(SaveConnReq {
                conn: c.clone(),
                clear_password: true,
            })
            .unwrap();
        assert!(!v.has_password);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unsaved_password_must_be_typed() {
        let (s, dir) = service();
        let mut c = mysql("", "");
        c.save_password = false;
        let id = s.save(req(c)).unwrap().conn.id;
        assert!(!s.get(&id).unwrap().has_password);
        let err = s.connect_options(&id, None).unwrap_err();
        assert_eq!(err.code, error::CONN_PASSWORD_REQUIRED.0);

        let (conn, opts) = s.connect_options(&id, Some("typed".into())).unwrap();
        assert_eq!(opts.password, "typed");
        s.remember_password(&conn);
        assert_eq!(s.connect_options(&id, None).unwrap().1.password, "typed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn default_proxy_comes_from_settings() {
        let (s, dir) = service();
        let mut c = mysql("", "");
        c.proxy_mode = ProxyMode::Default;
        let id = s.save(req(c)).unwrap().conn.id;
        let plain = s.save(req(mysql("", ""))).unwrap().conn.id;

        let err = s.connect_options(&id, None).unwrap_err();
        assert_eq!(err.msg.i18n, "err.conn.proxyNotConfigured");
        assert!(s.connect_options(&plain, None).unwrap().1.dialer.is_none());

        s.proxy().set_config(crate::config::ProxySettings {
            kind: "socks5".into(),
            host: "127.0.0.1".into(),
            port: 7890,
            user: String::new(),
        });
        assert!(s.connect_options(&id, None).unwrap().1.dialer.is_some());
        assert!(s.connect_options(&plain, None).unwrap().1.dialer.is_none(), "不用代理的连接不受影响");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn db_groups_survive_editing() {
        let (s, dir) = service();
        let id = s.save(req(mysql("", ""))).unwrap().conn.id;
        let groups = vec![DbGroup {
            name: "biz".into(),
            databases: vec!["shop".into()],
        }];
        s.set_db_groups(&id, groups.clone()).unwrap();
        assert_eq!(s.get(&id).unwrap().conn.db_groups, groups);

        // 编辑器不带分组，保存后仍保留原来的分组。
        let mut c = s.get(&id).unwrap().conn;
        c.db_groups.clear();
        c.name = "renamed".into();
        let v = s.save(req(c)).unwrap();
        assert_eq!(v.conn.db_groups, groups);
        assert!(v.has_password);
        assert_eq!(s.duplicate(&id).unwrap().conn.db_groups, groups);

        s.set_db_groups(&id, vec![]).unwrap();
        assert!(s.get(&id).unwrap().conn.db_groups.is_empty());
        assert_eq!(s.set_db_groups("zzz", vec![]).unwrap_err().code, error::CONN_NOT_FOUND.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicate_and_delete() {
        let (s, dir) = service();
        let a = s.save(req(mysql("", ""))).unwrap().conn.id;
        let mut sq = Connection {
            kind: DbKind::Sqlite,
            file: "x.db".into(),
            ..Default::default()
        };
        sq.normalize();
        s.save(req(sq)).unwrap();
        let copy = s.duplicate(&a).unwrap();
        assert!(copy.has_password);
        let names: Vec<_> = s.list().unwrap().into_iter().map(|v| v.conn.name).collect();
        assert_eq!(names.len(), 3);
        assert!(names[1].ends_with(pick([" 副本", " 副本", " Copy"])));
        s.delete(&a).unwrap();
        assert_eq!(s.delete(&a).unwrap_err().code, error::CONN_NOT_FOUND.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
