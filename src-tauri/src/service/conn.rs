use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::Serialize;
use tracing::{error, info, warn};

use tokio_util::sync::CancellationToken;

use super::entra::EntraService;
use super::proxy::ProxyService;
use super::ssh::{SshBundle, SshService};
use super::tunnel::{ConnDialer, TunnelService, TunnelSpec};
use crate::core::db::DataModel;
use crate::core::db::oracle::{self, net};
use crate::core::db::{self, ConnectOptions, DbKind, Dialer, SentinelOptions, Session};
use crate::core::proxy::ProxyConfig;
use crate::core::redis::KvSession;
use crate::core::redis::cluster::{Connector, format_addr};
use crate::core::search::aws::{self, AwsCredentials, AwsSigner};
use crate::core::search::{self, Auth, SearchClient, SearchInfo};
use crate::core::ssh::jump;
use crate::error::{self, ApiError, ApiResult};
use crate::events::{self, EventSink};
use crate::i18n::pick;
use crate::model::{
    ConnView, Connection, DbGroup, ProxyMode, REDIS_PORT, SENTINEL_PORT, SaveConnReq, SearchAuth,
    SshProfile, TestResult, parse_addr,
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
    ssh: SshService,
    events: Arc<dyn EventSink>,
    tunnels: Arc<TunnelService>,
    /// Microsoft Entra ID 的访问令牌，只在内存里。
    entra: Arc<EntraService>,
    /// 不保存密码的连接，本次运行中输入过的密码。
    typed: Mutex<HashMap<String, String>>,
}

/// 建立会话：经隧道连接时先准备好转发端口（等用户确认指纹的时间不算），再连接数据库，超过 connect_timeout 时放弃。
pub async fn open_session(opts: &ConnectOptions) -> ApiResult<Box<dyn Session>> {
    let opts = dial(opts).await?;
    let connect = async {
        let mut s = db::connect(&opts)
            .await
            .map_err(|e| connect_error(&opts, e))?;
        db::init_session(s.as_mut(), &opts)
            .await
            .map_err(|(sql, e)| error::CONN_INIT_FAILED.cause(format!("{sql}\n{}", e.message)))?;
        Ok(s)
    };
    tokio::time::timeout(opts.connect_timeout, connect)
        .await
        .unwrap_or_else(|_| Err(connect_timeout(&opts)))
}

/// 搜索引擎的认证：password 里是密码、API Key、令牌或 Secret Access Key。
/// IAM 认证没有填写区域、也不能从地址识别时返回错误。
pub fn search_auth(c: &Connection, password: &str) -> ApiResult<Auth> {
    Ok(match c.search.auth {
        SearchAuth::None => Auth::None,
        SearchAuth::Basic => Auth::Basic {
            user: c.user.clone(),
            password: password.to_string(),
        },
        SearchAuth::ApiKey => Auth::ApiKey(password.to_string()),
        SearchAuth::Bearer => Auth::Bearer(password.to_string()),
        SearchAuth::Aws => Auth::Aws(aws_signer(c, password)?),
    })
}

fn aws_signer(c: &Connection, password: &str) -> ApiResult<AwsSigner> {
    let a = &c.search.aws;
    let region = Some(a.region.clone())
        .filter(|r| !r.is_empty())
        .or_else(|| aws::region_from_host(&c.host))
        .ok_or_else(|| {
            error::CONN_INVALID.msg(msg!(
                "err.conn.awsRegionRequired",
                "无法从地址识别区域，请填写区域，例如 us-east-1"
            ))
        })?;
    Ok(AwsSigner {
        creds: AwsCredentials {
            access_key: c.user.clone(),
            secret_key: password.to_string(),
            session_token: a.session_token.clone(),
        },
        region,
        service: aws::SERVICE.to_string(),
    })
}

/// 连接搜索引擎并识别版本。经隧道时先准备好转发端口，超过 connect_timeout 时放弃。
pub async fn open_search(
    opts: &ConnectOptions,
    c: &Connection,
) -> ApiResult<(SearchClient, SearchInfo)> {
    let opts = dial(opts).await?;
    let connect = async {
        let client = SearchClient::new(&opts, &search_auth(c, &opts.password)?, &c.search.path)
            .map_err(|e| connect_error(&opts, e))?;
        let info = search::identify(&client).await.map_err(|e| match e {
            search::IdentifyError::Db(e) => connect_error(&opts, e),
            search::IdentifyError::Unsupported(search::RootError::NotSearch) => {
                error::SEARCH_UNSUPPORTED.err()
            }
            search::IdentifyError::Unsupported(search::RootError::TooOld(version)) => {
                error::SEARCH_UNSUPPORTED.msg(msg!(
                    "err.search.tooOld",
                    "不支持 Elasticsearch {version}，需要 7.0 或更高版本",
                    version
                ))
            }
        })?;
        Ok((client, info))
    };
    tokio::time::timeout(opts.connect_timeout, connect)
        .await
        .unwrap_or_else(|_| Err(connect_timeout(&opts)))
}

/// 测试连接时的提醒：服务器和连接类型不一致、没有 PIT 不能深翻页。
pub fn search_warnings(c: &Connection, info: &SearchInfo) -> Vec<crate::i18n::Msg> {
    let mut out = Vec::new();
    if info.distribution.kind() != c.kind {
        let actual = info.distribution.label();
        out.push(msg!(
            "search.warn.kindMismatch",
            "服务器是 {actual}，和连接类型不一致，建议修改连接类型",
            actual
        ));
    }
    if !info.features.pit {
        out.push(msg!(
            "search.warn.noPit",
            "这个版本不支持 PIT，超过 1 万条的结果不能继续翻页"
        ));
    }
    out
}

/// Redis 连接默认进入的数据库编号。
pub fn kv_db(c: &Connection) -> u32 {
    c.database.parse().unwrap_or(0)
}

/// 建立 Redis 连接并进入 db 号数据库。经 Sentinel 连接时先查到当前的主节点；
/// Cluster 时依次尝试种子节点，用第一个连上的作为入口。
pub async fn open_kv(
    opts: &ConnectOptions,
    db: u32,
    timeout: Option<Duration>,
) -> ApiResult<KvSession> {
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
async fn connect_kv(
    opts: &ConnectOptions,
    db: u32,
    timeout: Option<Duration>,
) -> ApiResult<KvSession> {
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

async fn open_cluster(
    opts: &ConnectOptions,
    seeds: &[(String, u16)],
    timeout: Option<Duration>,
) -> ApiResult<KvSession> {
    let base = retarget(opts, &opts.host, opts.port);
    let connector: Connector = {
        let base = base.clone();
        Arc::new(move |host: String, port: u16| {
            let o = retarget(&base, &host, port);
            Box::pin(async move {
                connect_kv(&o, 0, timeout).await.map_err(|e| {
                    db::DbError::new(format!("{}: {}", format_addr(&(host, port)), e.msg.text()))
                })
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
    // 在浏览器里登录要很久，不能算在连接的超时里；建立会话时直接用缓存的令牌。
    if let Some(t) = &opts.token {
        t.token().await.map_err(|e| connect_error(&opts, e))?;
    }
    if opts.kind == DbKind::Oracle {
        let p = prepare_oracle(&opts).await?;
        opts.to_mut().prepared = Some(Arc::new(p));
        return Ok(opts);
    }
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

/// 连接描述里可以有几个地址，每个地址准备一个转发端口；钱包也在连接前准备好，出错时能说明原因。
async fn prepare_oracle(opts: &ConnectOptions) -> ApiResult<db::oracle::Prepared> {
    use db::oracle::{Prepared, net::Route, requirements, wallet};
    let (addrs, dir) = requirements(opts);
    let mut p = Prepared::default();
    if let Some(d) = &opts.dialer {
        for a in &addrs {
            let d = if a.tls {
                d.retarget_http(&a.host, a.port)
            } else {
                d.retarget(&a.host, a.port)
            };
            let fwd = d.dial().await?;
            fwd.take_error();
            p.routes.push(Route {
                host: a.host.clone(),
                port: a.port,
                local: fwd.port(),
            });
            p.forwards.push(fwd);
        }
    }
    if !dir.is_empty() {
        let password = opts.ssl.password.clone();
        let w = tokio::task::spawn_blocking(move || wallet::open(&dir, &password))
            .await
            .map_err(|e| error::SERVICE_ERROR.cause(e))?;
        p.wallet = Some(w.map_err(|m| error::DB_CONNECT_FAILED.msg(m))?);
    }
    Ok(p)
}

fn connect_error(opts: &ConnectOptions, e: db::DbError) -> ApiError {
    let many = opts.prepared.iter().flat_map(|p| &p.forwards);
    match opts.forward.iter().chain(many).find_map(|f| f.take_error()) {
        Some(m) => error::TUNNEL_FAILED.msg(m),
        None if opts.kind == DbKind::Oracle && db::oracle::client_missing(&e.message) => {
            error::ORACLE_CLIENT_MISSING.cause(e)
        }
        None => error::DB_CONNECT_FAILED.cause(e),
    }
}

fn connect_timeout(opts: &ConnectOptions) -> ApiError {
    let secs = opts.connect_timeout.as_secs();
    error::DB_CONNECT_FAILED.msg(msg!("err.db.connectTimeout", "连接超时（{secs} 秒）", secs))
}

impl ConnService {
    /// ssh_file 是保存 SSH 配置的 ssh.json。
    pub fn new(
        store: ConnStore,
        ssh_file: PathBuf,
        secrets: Secrets,
        events: Arc<dyn EventSink>,
        tunnels: Arc<TunnelService>,
    ) -> Self {
        let secrets = Arc::new(secrets);
        ConnService {
            store,
            proxy: ProxyService::new(secrets.clone()),
            ssh: SshService::new(ssh_file, secrets.clone(), events.clone()),
            secrets,
            events,
            tunnels,
            entra: Arc::default(),
            typed: Mutex::new(HashMap::new()),
        }
    }

    /// 设置里的默认代理。
    pub fn proxy(&self) -> &ProxyService {
        &self.proxy
    }

    /// 设置里的 SSH 配置。
    pub fn ssh(&self) -> &SshService {
        &self.ssh
    }

    /// 使用这个 SSH 配置的连接：(ID, 名称)。
    pub fn ssh_users(&self, ssh_id: &str) -> ApiResult<Vec<(String, String)>> {
        Ok(self
            .store
            .list()?
            .into_iter()
            .filter(|c| c.ssh_id == ssh_id)
            .map(|c| (c.id, c.name))
            .collect())
    }

    /// 删除 SSH 配置。还有连接在用时拒绝，提示是哪些连接。
    pub fn delete_ssh(&self, id: &str) -> ApiResult<()> {
        let users = self.ssh_users(id)?;
        if !users.is_empty() {
            let (count, names) = (
                users.len(),
                users
                    .iter()
                    .map(|u| u.1.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            return Err(error::SSH_IN_USE.msg(msg!(
                "err.ssh.inUse",
                "还有 {count} 个连接在使用这个 SSH 配置：{names}",
                count,
                names
            )));
        }
        self.ssh.delete(id)
    }

    /// 用编辑器里尚未保存的内容登录一次 SSH 服务器（经全部跳板机），返回耗时（毫秒）；密码留空时用已保存的。
    pub async fn test_ssh(&self, mut p: SshProfile) -> ApiResult<u64> {
        p.normalize();
        p.validate().map_err(|e| error::SSH_INVALID.msg(e))?;
        if !p.id.is_empty() {
            self.ssh.fill(&mut p)?;
        }
        self.ssh.load_keys(&mut p)?;
        let begin = Instant::now();
        let opts = self.tunnels.host_keys().dial_options("", &p.name);
        let client = jump::connect_chain(&p.chain(), &opts, None, &CancellationToken::new())
            .await
            .map_err(|e| error::SSH_FAILED.msg(e.msg()))?;
        client.close();
        let elapsed_ms = begin.elapsed().as_millis() as u64;
        info!(ssh = %p.name, elapsed_ms, "SSH 测试成功");
        Ok(elapsed_ms)
    }

    /// 连接用的 SSH 配置（带密码），不用 SSH 时返回 None。
    fn ssh_for(&self, c: &Connection) -> ApiResult<Option<SshProfile>> {
        if c.kind.is_file() || c.ssh_id.is_empty() {
            return Ok(None);
        }
        self.ssh.resolve(&c.ssh_id).map(Some)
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
        let ssh = self.ssh_for(c)?;
        let dialer = TunnelSpec::from_conn(c, ssh.as_ref(), self.proxy_for(c)?).map(|spec| {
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
            port: if c.port == 0 && !c.mssql.instance.is_empty() {
                0
            } else {
                c.port()
            },
            user: c.user.clone(),
            password: c.password.clone(),
            database: c.database.clone(),
            file: expand_home(&c.file),
            connect_timeout: Duration::from_secs(c.connect_timeout.into()),
            read_only: c.read_only,
            charset: c.charset.clone(),
            time_zone: c.time_zone.clone(),
            init_sql: c.init_sql.clone(),
            oracle: c.oracle.clone(),
            ssl: c.ssl.clone(),
            tls_host: String::new(),
            dialer,
            forward: None,
            prepared: None,
            token: self.entra.source(&c.host, &c.mssql, &c.user, &c.password),
            mssql: c.mssql.clone(),
            path: c.clickhouse.path.clone(),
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
                        .chain(
                            c.kv.cluster
                                .nodes
                                .iter()
                                .filter_map(|n| parse_addr(n, REDIS_PORT)),
                        )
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
        self.check_ssh(&c)?;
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

    /// 选了 SSH 配置时它必须存在。
    fn check_ssh(&self, c: &Connection) -> ApiResult<()> {
        if !c.ssh_id.is_empty() {
            self.ssh.get(&c.ssh_id)?;
        }
        Ok(())
    }

    /// 保存密码：有值时保存，留空时保持原值（数据库密码勾选清除时删除）；不再用到的种类删除。
    fn store_secrets(&self, c: &mut Connection, clear: bool) -> ApiResult<()> {
        let used: Vec<(String, String)> = c
            .secrets_mut()
            .into_iter()
            .map(|(k, v)| (k, std::mem::take(v)))
            .collect();
        let clear: &[&str] = if clear { &[secrets::PASSWORD] } else { &[] };
        self.secrets.replace(&c.id, &used, clear).map_err(|e| {
            error!(conn = %c.name, err = %e, "保存密码失败");
            error::SECRET_STORE_FAILED.cause(e)
        })
    }

    /// 复制一个连接（含密码），名称加“副本”，放在原连接后面。
    pub fn duplicate(&self, id: &str) -> ApiResult<ConnView> {
        let mut c = self.store.get(id)?;
        c.name.push_str(pick([" 副本", " 副本", " Copy"]));
        self.insert_copy(id, c)
    }

    /// 用另一个服务名连接同一台 Oracle 服务器的连接，用来打开 PDB：已有相同的直接返回，
    /// 没有时复制原来的连接，名称加上 PDB 的名称。
    pub fn for_service(&self, id: &str, service: &str, name: &str) -> ApiResult<ConnView> {
        let service = service.trim();
        if service.is_empty() || !oracle::valid_name(service) {
            return Err(error::CONN_INVALID.err());
        }
        let mut c = self.store.get(id)?;
        if let Some(mut d) = net::Descriptor::parse(&c.oracle.descriptor) {
            d.set_service(service);
            c.oracle.descriptor = d.to_string();
        }
        c.oracle.service = service.into();
        c.oracle.sid = false;
        // 服务名和用户名不区分大小写。只读和生产环境的标记不一样时算另一个连接，不能从只读的打开成可写的。
        let options = |x: &Connection| {
            let mut o = x.oracle.clone();
            o.service = o.service.to_lowercase();
            o.descriptor = o.descriptor.to_lowercase();
            o
        };
        let wanted = options(&c);
        let same = |x: &Connection| {
            (x.kind, &x.host, x.port, &x.ssh_id) == (c.kind, &c.host, c.port, &c.ssh_id)
                && (x.read_only, x.production) == (c.read_only, c.production)
                && x.user.eq_ignore_ascii_case(&c.user)
                && options(x) == wanted
        };
        if let Some(x) = self.store.list()?.into_iter().find(same) {
            return Ok(self.view(x));
        }
        // 模式是每个 PDB 各自的。
        c.database.clear();
        c.show_databases.clear();
        c.db_groups.clear();
        c.name = format!("{} · {name}", c.name);
        self.insert_copy(id, c)
    }

    /// 把 id 这个连接的副本 c（还没有密码）存为新连接，放在原连接后面。
    fn insert_copy(&self, id: &str, mut c: Connection) -> ApiResult<ConnView> {
        self.fill_secrets(&mut c)?;
        c.id = new_id();
        c.created_at = Some(Local::now());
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
    /// 连接带着 SSH 设置时存为 SSH 配置，已有登录目标相同的就复用，同一个文件里的多个连接也共用一个。
    pub fn import(&self, conns: Vec<Connection>) -> ApiResult<ImportConnResult> {
        let mut failed = Vec::new();
        let mut valid = Vec::new();
        for mut c in conns {
            c.normalize();
            let r = c
                .validate()
                .map_err(|e| error::CONN_INVALID.msg(e))
                .and_then(|()| {
                    if let Some(p) = c.ssh.take() {
                        c.ssh_id = self.ssh.import(p)?;
                    }
                    self.check_ssh(&c)
                });
            match r {
                Ok(()) => valid.push(c),
                Err(error) => failed.push(ImportConnFailure {
                    name: c.name.clone(),
                    error,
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

    /// 导入本应用导出的文件：先保存文件里的密钥（同一个私钥复用已有的）和 SSH 配置（登录目标相同的复用已有的），
    /// 把引用的密钥 ID 和 SSH 配置 ID 换成本机的，再导入连接。
    pub fn import_with_ssh(
        &self,
        mut conns: Vec<Connection>,
        ssh: SshBundle,
    ) -> ApiResult<ImportConnResult> {
        let mut key_ids = HashMap::new();
        for k in ssh.keys {
            let (saved, _) = self
                .ssh
                .keys()
                .add(&k.key.name, &k.private_key, &k.passphrase)?;
            key_ids.insert(k.key.id, saved.id);
        }
        let mut ids = HashMap::new();
        for mut p in ssh.profiles {
            for h in p.hosts_mut() {
                if let Some(id) = key_ids.get(&h.key_id) {
                    h.key_id = id.clone();
                }
            }
            let from = p.id.clone();
            ids.insert(from, self.ssh.import(p)?);
        }
        for c in &mut conns {
            if !c.ssh_id.is_empty() {
                c.ssh_id = ids.get(&c.ssh_id).cloned().unwrap_or_default();
            }
        }
        self.import(conns)
    }

    /// 导出连接时一起导出的 SSH 配置（带密码）和密钥（带私钥）：all 为 true 时导出全部，否则只导出 conns 用到的。
    pub fn export_ssh(&self, conns: &[Connection], all: bool) -> ApiResult<SshBundle> {
        if all {
            return Ok(SshBundle {
                profiles: self.ssh.export(None)?,
                keys: self.ssh.keys().export(None)?,
            });
        }
        let ids: Vec<String> = conns
            .iter()
            .filter(|c| !c.ssh_id.is_empty())
            .map(|c| c.ssh_id.clone())
            .collect();
        let profiles = self.ssh.export(Some(&ids))?;
        let key_ids: Vec<&str> = profiles.iter().flat_map(|p| p.key_ids()).collect();
        let keys = self.ssh.keys().export(Some(&key_ids))?;
        Ok(SshBundle { profiles, keys })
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
            let c = list
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or(StoreError::NotFound)?;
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
        match c.kind.caps().model {
            DataModel::KeyValue => {
                let s = open_kv(&opts, kv_db(&c), c.kv.command_timeout()).await?;
                let info = s
                    .server_info()
                    .await
                    .map_err(|e| error::DB_CONNECT_FAILED.cause(e))?;
                let mode = if c.kv.sentinel.enabled() {
                    "sentinel".into()
                } else {
                    info.mode
                };
                return Ok(TestResult {
                    elapsed_ms: begin.elapsed().as_millis() as u64,
                    server_version: info.version,
                    mode: Some(mode),
                    warnings: Vec::new(),
                });
            }
            DataModel::Search => {
                let (_, info) = open_search(&opts, &c).await?;
                return Ok(TestResult {
                    elapsed_ms: begin.elapsed().as_millis() as u64,
                    server_version: info.display(),
                    mode: None,
                    warnings: search_warnings(&c, &info),
                });
            }
            DataModel::Sql => {}
        }
        let mut s = open_session(&opts).await?;
        let version = s.server_version().await;
        s.close().await;
        Ok(TestResult {
            elapsed_ms: begin.elapsed().as_millis() as u64,
            server_version: version.map_err(|e| error::DB_CONNECT_FAILED.cause(e))?,
            mode: None,
            warnings: Vec::new(),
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
            dir.join("ssh.json"),
            Secrets::new(Box::new(MemoryBackend::default())),
            Arc::new(NoopSink),
            TunnelService::new(host_keys),
        );
        (s, dir)
    }

    fn bastion(user: &str, password: &str) -> SshProfile {
        use crate::core::ssh::{SshAuth, SshHost};
        SshProfile {
            server: SshHost {
                host: "bastion".into(),
                user: user.into(),
                auth: SshAuth::Password,
                password: password.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn connections_share_ssh() {
        let (s, dir) = service();
        let ssh = s.ssh().save(bastion("u", "sshpw")).unwrap().profile.id;
        let mut c = mysql("", "");
        c.ssh_id = "missing".into();
        assert_eq!(
            s.save(req(c.clone())).unwrap_err().code,
            error::SSH_NOT_FOUND.0
        );
        c.ssh_id = ssh.clone();
        let a = s.save(req(c.clone())).unwrap().conn.id;
        c.name = "b".into();
        let b = s.save(req(c)).unwrap().conn.id;
        assert!(
            s.get(&a)
                .unwrap()
                .saved_secrets
                .iter()
                .all(|k| !k.starts_with("ssh.")),
            "SSH 密码不按连接保存"
        );
        assert!(s.connect_options(&a, None).unwrap().1.dialer.is_some());
        assert_eq!(s.ssh_users(&ssh).unwrap().len(), 2);

        let err = s.delete_ssh(&ssh).unwrap_err();
        assert_eq!(
            (err.code, err.msg.i18n),
            (error::SSH_IN_USE.0, "err.ssh.inUse")
        );
        let mut plain = s.get(&b).unwrap().conn;
        plain.ssh_id.clear();
        s.save(req(plain)).unwrap();
        assert!(s.connect_options(&b, None).unwrap().1.dialer.is_none());
        s.delete(&a).unwrap();
        s.delete_ssh(&ssh).unwrap();
        assert!(s.ssh().list().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn import_turns_ssh_into_profiles() {
        let (s, dir) = service();
        let with = |name: &str, user: &str| {
            let mut c = mysql("", "");
            c.name = name.into();
            c.ssh = Some(bastion(user, "sshpw"));
            c
        };
        let mut bad = with("bad", "u");
        bad.ssh.as_mut().unwrap().server.host.clear();
        let r = s
            .import(vec![with("a", "u"), with("b", "u"), with("c", "root"), bad])
            .unwrap();
        assert_eq!((r.imported, r.failed.len()), (3, 1));
        assert_eq!(r.failed[0].error.code, error::CONN_INVALID.0);
        let list = s.list().unwrap();
        assert_eq!(
            list[0].conn.ssh_id, list[1].conn.ssh_id,
            "相同的 SSH 设置共用一个配置"
        );
        assert_ne!(list[0].conn.ssh_id, list[2].conn.ssh_id);
        assert_eq!(s.ssh().list().unwrap().len(), 2);
        assert_eq!(
            s.ssh()
                .resolve(&list[0].conn.ssh_id)
                .unwrap()
                .server
                .password,
            "sshpw"
        );

        // 本应用导出的文件：连接按文件里的 ID 引用 SSH 配置，导入时换成本机的。
        let mut from_file = bastion("u", "");
        from_file.id = "file-ssh".into();
        let mut c = mysql("", "");
        c.ssh_id = "file-ssh".into();
        let r = s
            .import_with_ssh(
                vec![c],
                SshBundle {
                    profiles: vec![from_file],
                    keys: vec![],
                },
            )
            .unwrap();
        assert_eq!(r.imported, 1);
        assert_eq!(s.list().unwrap()[3].conn.ssh_id, list[0].conn.ssh_id);
        assert_eq!(s.ssh().list().unwrap().len(), 2);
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
    fn service_connection_is_reused() {
        let (s, dir) = service();
        let conn = |name: &str, service: &str, read_only| Connection {
            name: name.into(),
            kind: DbKind::Oracle,
            host: "h".into(),
            user: "system".into(),
            read_only,
            oracle: crate::core::db::OracleOptions {
                service: service.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let save = |c| s.save(req(c)).unwrap().conn.id;
        let root = save(conn("root", "FREE", false));
        let pdb = save(conn("pdb", "FREEPDB1", false));
        let ro = save(conn("ro", "FREE", true));
        // 服务名不区分大小写；只读的不能打开成可写的。
        let found = s.for_service(&root, "freepdb1", "FREEPDB1").unwrap();
        assert_eq!(found.conn.id, pdb);
        let copy = s.for_service(&ro, "freepdb1", "FREEPDB1").unwrap().conn;
        assert!(copy.id != pdb && copy.read_only);
        assert_eq!(copy.name, "ro · FREEPDB1");
        assert_eq!(
            s.for_service(&ro, "freepdb1", "FREEPDB1").unwrap().conn.id,
            copy.id
        );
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
        assert!(
            s.connect_options(&plain, None).unwrap().1.dialer.is_none(),
            "不用代理的连接不受影响"
        );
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
        assert_eq!(
            s.set_db_groups("zzz", vec![]).unwrap_err().code,
            error::CONN_NOT_FOUND.0
        );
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
