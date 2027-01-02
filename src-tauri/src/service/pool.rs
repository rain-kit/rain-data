//! 会话管理：每个打开的连接有几个元数据会话（对象树、补全、统计信息用，PostgreSQL 按数据库分开），
//! 每个查询标签和表数据标签各有一个独占会话，互不阻塞。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::Serialize;
use tracing::{info, warn};

use super::conn::{ConnService, open_session};
use super::kv::KvPool;
use super::search::SearchPool;
use crate::core::db::{
    Canceller, Capabilities, Collect, ColumnInfo, ConnectOptions, DatabaseInfo, DbError, DbKind,
    DbObject, DbResult, Grid, LintInfo, ObjRef, Relation, Session, TableStat, Variable,
};
use crate::core::db::{DataModel, Pdb};
use crate::core::redis::ServerInfo;
use crate::core::redis::server::SlowEntry;
use crate::core::schema::{
    DatabaseOptions, DesignInfo, ForeignKeyDef, RoutineDef, SequenceDef, TableDef, UserDef,
    UserInfo, UserItem, ViewDef,
};
use crate::core::search::SearchInfo;
use crate::error::{self, ApiError, ApiResult};
use crate::model::Connection;
use crate::util::new_id;

/// 会话建好后还要切换到指定的数据库：同一个会话能访问全部数据库的 MySQL 和 Oracle。
fn switches_database(kind: DbKind) -> bool {
    let caps = kind.caps();
    caps.model == DataModel::Sql && caps.databases && !caps.database_per_session
}

type Shared = Arc<tokio::sync::Mutex<Box<dyn Session>>>;
type Guard = tokio::sync::OwnedMutexGuard<Box<dyn Session>>;

/// 检查哪些连接到了保活时间的间隔。
const KEEPALIVE_TICK: Duration = Duration::from_secs(1);

/// 标签会话空闲超过这么久，使用前先确认连接还在：服务器或防火墙断开空闲连接时，
/// 多数驱动要到下一次请求才发现。
const IDLE_CHECK: Duration = Duration::from_secs(30);
/// 确认时等这么久没有响应就当作已经断开（防火墙丢弃数据包时不会报错，只会一直等）。
const IDLE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// 同一个数据库最多同时使用的元数据会话数。已有的会话都在执行时才新建，
/// 展开对象树不用排在补全、统计信息这类慢查询后面。
const META_SESSIONS: usize = 3;

#[derive(Default)]
struct Metas {
    list: Vec<Shared>,
    /// 正在新建的会话数，和 list 一起计入上限。
    opening: usize,
}

struct Opened {
    conn: Connection,
    opts: ConnectOptions,
    /// 元数据会话，键为数据库名（只有 PostgreSQL 区分，其他数据库都用空字符串）。
    meta: HashMap<String, Metas>,
    /// 下次保活的时间，不保活时为 None。
    next_ping: Option<Instant>,
}

/// 新建元数据会话期间占着一个名额，结束（包括请求被取消）时归还。
struct Opening<'a> {
    pool: &'a DbPool,
    conn_id: &'a str,
    key: &'a str,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut map = self.pool.opened.lock().unwrap();
        if let Some(m) = map
            .get_mut(self.conn_id)
            .and_then(|o| o.meta.get_mut(self.key))
        {
            m.opening = m.opening.saturating_sub(1);
        }
    }
}

fn next_ping(conn: &Connection) -> Option<Instant> {
    (conn.keepalive > 0).then(|| Instant::now() + Duration::from_secs(conn.keepalive.into()))
}

/// 打开连接的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenInfo {
    pub server_version: String,
    pub databases: Vec<String>,
    /// 连接后所在的数据库。
    pub database: String,
    pub caps: Capabilities,
    /// Redis 的服务器信息（部署方式、主版本号）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kv: Option<ServerInfo>,
    /// 搜索引擎的发行版、版本和可用的功能。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableMeta {
    pub columns: Vec<ColumnInfo>,
    /// 定位一行的列，为空表示没有主键或唯一键，不能编辑。
    pub key: Vec<String>,
    /// 已有的行里不能修改的列（ClickHouse 的排序键和分区键）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub locked: Vec<String>,
    /// 表的外键，表数据里用来跳转到关联记录和选择参考值。
    pub foreign_keys: Vec<ForeignKeyDef>,
}

pub struct DbPool {
    conns: Arc<ConnService>,
    opened: Mutex<HashMap<String, Opened>>,
    tabs: Mutex<HashMap<String, Arc<Tab>>>,
    /// 正在关闭的标签会话，关闭完成后引用失效。
    closing: Mutex<Vec<Weak<Tab>>>,
    /// 键值数据库（Redis）的连接。
    kv: KvPool,
    /// 搜索引擎（Elasticsearch、OpenSearch）的连接。
    search: SearchPool,
}

/// 查询标签或表数据标签的会话。断开后下次使用时自动重连并回到原来的数据库。
pub struct Tab {
    pub id: String,
    pub conn_id: String,
    pub kind: DbKind,
    opts: ConnectOptions,
    pub state: tokio::sync::Mutex<TabState>,
    canceller: Mutex<Option<Arc<dyn Canceller>>>,
    /// 标签正在关闭，连接断开后不再重试。
    closing: AtomicBool,
}

pub struct TabState {
    session: Option<Box<dyn Session>>,
    pub database: String,
    /// 会话上有没结束的事务。
    pub tx: bool,
    /// 最近一次取用会话的时间。
    pub used: Instant,
}

impl Tab {
    async fn connect(&self, database: &str) -> ApiResult<Box<dyn Session>> {
        let mut opts = self.opts.clone();
        if self.kind.caps().database_per_session && !database.is_empty() {
            opts.database = database.to_string();
        }
        let mut s = open_session(&opts).await?;
        if switches_database(self.kind) && !database.is_empty() {
            s.use_database(database).await?;
        }
        *self.canceller.lock().unwrap() = Some(s.canceller());
        Ok(s)
    }

    pub fn read_only(&self) -> bool {
        self.opts.read_only
    }

    /// 中断正在执行的语句。
    pub async fn cancel(&self) {
        let c = self.canceller.lock().unwrap().clone();
        if let Some(c) = c
            && let Err(e) = c.cancel().await
        {
            warn!(err = %e, "取消执行失败");
        }
    }
}

impl TabState {
    /// 当前会话，断开时先重连。有没提交的事务时不重连：事务已经丢失，不能在新会话上接着执行。
    /// 空闲了一段时间的会话先确认连接还在。
    pub async fn session(&mut self, tab: &Tab) -> ApiResult<&mut Box<dyn Session>> {
        if !self.tx
            && self.used.elapsed() >= IDLE_CHECK
            && let Some(s) = self.session.as_mut().filter(|s| !s.is_closed())
        {
            let lost = match tokio::time::timeout(IDLE_CHECK_TIMEOUT, s.ping()).await {
                Ok(r) => r.is_err_and(|e| e.connection_lost),
                Err(_) => true,
            };
            if lost {
                info!(tab = %tab.id, "空闲的会话已断开，重新连接");
                self.discard();
            }
        }
        self.used = Instant::now();
        if !self.connected() {
            let lost = self.tx;
            self.discard();
            if lost {
                return Err(error::SESSION_NOT_FOUND.err());
            }
            self.session = Some(tab.connect(&self.database).await?);
        }
        Ok(self.session.as_mut().unwrap())
    }

    pub fn connected(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.is_closed())
    }

    /// 事务内只能使用原来的连接，不能重连后在自动提交模式下继续。
    pub(super) fn transaction_session(&mut self) -> ApiResult<&mut Box<dyn Session>> {
        if !self.connected() {
            self.discard();
            return Err(error::SESSION_NOT_FOUND.err());
        }
        Ok(self.session.as_mut().unwrap())
    }

    /// 连接已经不可用，下次使用时重连。没提交的事务随连接一起丢掉。
    pub fn discard(&mut self) {
        self.session = None;
        self.tx = false;
    }

    /// 只读取数据的操作出错后能不能重新执行：连接断开时丢弃会话，第一次断开并且没有事务时可以，
    /// 重新执行时会重连。
    pub(super) fn retry_read(&mut self, tab: &Tab, e: &DbError, retried: &mut bool) -> bool {
        if !e.connection_lost {
            return false;
        }
        let retry = !self.tx && !*retried && !tab.closing.load(Ordering::Relaxed);
        *retried = true;
        self.discard();
        retry
    }

    /// 按驱动报告的状态更新 tx，驱动不知道时不变。
    pub(super) fn sync_tx(&mut self) {
        if let Some(active) = self.session.as_ref().and_then(|s| s.in_transaction()) {
            self.tx = active;
        }
    }

    /// 事务里有语句出错后只能回滚的数据库（PostgreSQL）这时执行 COMMIT 不报错，实际是回滚。
    /// 提交前先检查，遇到这种情况时回滚并返回错误。
    pub(super) async fn check_commit(&mut self, kind: DbKind) -> ApiResult<()> {
        if !kind.caps().error_aborts_tx {
            return Ok(());
        }
        let s = self.transaction_session()?;
        let Err(e) = s.execute("SELECT 1", &mut Collect::with_limit(1)).await else {
            return Ok(());
        };
        if e.connection_lost
            || s.execute("ROLLBACK", &mut Collect::with_limit(1))
                .await
                .is_err()
        {
            self.discard();
        }
        self.tx = false;
        Err(error::TX_FAILED.cause(e.message))
    }

    /// 提交或回滚当前事务。
    pub async fn end_tx(&mut self, kind: DbKind, commit: bool) -> ApiResult<()> {
        if !self.tx {
            return Err(error::SESSION_NOT_FOUND.err());
        }
        if commit {
            self.check_commit(kind).await?;
        }
        let s = self.transaction_session()?;
        let sql = if commit { "COMMIT" } else { "ROLLBACK" };
        if let Err(e) = s.execute(sql, &mut Collect::with_limit(1)).await {
            if e.connection_lost {
                self.discard();
                return Err(e.into());
            }
            if kind.caps().error_aborts_tx {
                // PostgreSQL 提交失败（如延迟检查的外键）时事务已经回滚。
                self.tx = false;
            } else {
                self.sync_tx();
            }
            return Err(if self.tx {
                e.into()
            } else {
                error::TX_FAILED.cause(e.message)
            });
        }
        self.tx = false;
        // SQL Server 可以嵌套事务，COMMIT 只结束最里面的一层。
        self.sync_tx();
        Ok(())
    }

    /// 执行完 USE 之类的语句后，同步当前数据库。
    pub async fn refresh_database(&mut self, tab: &Tab) {
        // SQL Server 的批次里可以写 USE。
        if tab.kind.caps().database_per_session && tab.kind != DbKind::Mssql {
            return;
        }
        if let Some(s) = self.session.as_mut()
            && let Ok(db) = s.current_database().await
        {
            self.database = db;
        }
    }

    /// 切换数据库：PostgreSQL 重新连接，MySQL 执行 USE。
    async fn use_database(&mut self, tab: &Tab, database: &str) -> ApiResult<()> {
        if self.tx && tab.kind.caps().database_per_session {
            return Err(error::TX_OPEN.err());
        }
        if tab.kind.caps().database_per_session {
            let s = tab.connect(database).await?;
            if let Some(old) = self.session.replace(s) {
                old.close().await;
            }
        } else if !database.is_empty() {
            self.session(tab).await?.use_database(database).await?;
        }
        self.database = database.to_string();
        Ok(())
    }
}

impl DbPool {
    pub fn new(conns: Arc<ConnService>) -> Arc<Self> {
        let pool = Arc::new(DbPool {
            conns,
            opened: Mutex::new(HashMap::new()),
            tabs: Mutex::new(HashMap::new()),
            closing: Mutex::new(Vec::new()),
            kv: KvPool::default(),
            search: SearchPool::default(),
        });
        let weak = Arc::downgrade(&pool);
        tauri::async_runtime::spawn(async move {
            let mut tick = tokio::time::interval(KEEPALIVE_TICK);
            loop {
                tick.tick().await;
                let Some(pool) = weak.upgrade() else { break };
                pool.keepalive();
            }
        });
        pool
    }

    pub fn kv(&self) -> &KvPool {
        &self.kv
    }

    pub fn search(&self) -> &SearchPool {
        &self.search
    }

    /// 到了保活时间的连接，在它空闲的会话上各 ping 一次；正在使用的会话跳过。
    fn keepalive(&self) {
        self.kv.keepalive();
        self.search.keepalive();
        let now = Instant::now();
        let mut metas = Vec::new();
        let mut due = Vec::new();
        for (id, o) in self.opened.lock().unwrap().iter_mut() {
            if o.next_ping.is_some_and(|t| t <= now) {
                o.next_ping = next_ping(&o.conn);
                metas.extend(o.meta.values().flat_map(|m| m.list.iter().cloned()));
                due.push(id.clone());
            }
        }
        if due.is_empty() {
            return;
        }
        let tabs: Vec<Arc<Tab>> = self
            .tabs
            .lock()
            .unwrap()
            .values()
            .filter(|t| due.contains(&t.conn_id))
            .cloned()
            .collect();
        for m in metas {
            tauri::async_runtime::spawn(async move {
                if let Ok(mut s) = m.try_lock()
                    && !s.is_closed()
                {
                    let _ = s.ping().await;
                }
            });
        }
        for t in tabs {
            tauri::async_runtime::spawn(async move {
                if let Ok(mut st) = t.state.try_lock()
                    && let Some(s) = st.session.as_mut().filter(|s| !s.is_closed())
                {
                    let _ = s.ping().await;
                }
            });
        }
    }

    /// 先中断正在执行的语句，再关闭会话。
    fn spawn_close_tab(&self, t: Arc<Tab>) {
        t.closing.store(true, Ordering::Relaxed);
        self.closing.lock().unwrap().push(Arc::downgrade(&t));
        tauri::async_runtime::spawn(async move {
            t.cancel().await;
            let s = t.state.lock().await.session.take();
            // 取消句柄里有另开连接要用的转发端口，不清掉时别处还拿着标签就一直占着。
            t.canceller.lock().unwrap().take();
            if let Some(s) = s {
                s.close().await;
            }
        });
    }

    fn meta_key(kind: DbKind, database: &str) -> String {
        if kind.caps().database_per_session {
            database.to_string()
        } else {
            String::new()
        }
    }

    /// 打开连接：建立元数据会话，返回服务器版本和数据库列表。已经打开时重新读取。
    pub async fn open(&self, conn_id: &str, password: Option<String>) -> ApiResult<OpenInfo> {
        let (conn, opts) = self.conns.connect_options(conn_id, password)?;
        match conn.kind.caps().model {
            DataModel::KeyValue => {
                let info = self.kv.open(conn.clone(), opts).await?;
                self.conns.remember_password(&conn);
                return Ok(info);
            }
            DataModel::Search => {
                let info = self.search.open(conn.clone(), opts).await?;
                self.conns.remember_password(&conn);
                return Ok(info);
            }
            DataModel::Sql => {}
        }
        let mut s = open_session(&opts).await?;
        let info = async {
            let server_version = s.server_version().await?;
            let database = s.current_database().await?;
            let databases = filter_databases(&conn, s.databases().await?);
            let mut caps = conn.kind.caps();
            s.adjust_caps(&mut caps);
            DbResult::Ok(OpenInfo {
                server_version,
                databases,
                database,
                caps,
                kv: None,
                search: None,
            })
        }
        .await;
        let info = match info {
            Ok(i) => i,
            Err(e) => {
                s.close().await;
                return Err(e.into());
            }
        };
        self.conns.remember_password(&conn);
        info!(conn = %conn.name, version = %info.server_version, "连接已打开");
        let key = Self::meta_key(conn.kind, &info.database);
        let old = self.opened.lock().unwrap().insert(
            conn_id.to_string(),
            Opened {
                next_ping: next_ping(&conn),
                conn,
                opts,
                meta: HashMap::from([(
                    key,
                    Metas {
                        list: vec![Arc::new(tokio::sync::Mutex::new(s))],
                        opening: 0,
                    },
                )]),
            },
        );
        if let Some(old) = old {
            close_shared(old.meta.into_values().flat_map(|m| m.list).collect());
        }
        Ok(info)
    }

    pub fn is_open(&self, conn_id: &str) -> bool {
        self.opened.lock().unwrap().contains_key(conn_id)
            || self.kv.is_open(conn_id)
            || self.search.is_open(conn_id)
    }

    /// 关闭连接的全部会话，包括它的查询标签。
    pub fn close(&self, conn_id: &str) {
        self.kv.close(conn_id);
        self.search.close(conn_id);
        let opened = self.opened.lock().unwrap().remove(conn_id);
        let tabs: Vec<Arc<Tab>> = {
            let mut map = self.tabs.lock().unwrap();
            let ids: Vec<String> = map
                .values()
                .filter(|t| t.conn_id == conn_id)
                .map(|t| t.id.clone())
                .collect();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        if let Some(o) = opened {
            info!(conn = %o.conn.name, "连接已关闭");
            close_shared(o.meta.into_values().flat_map(|m| m.list).collect());
        }
        for t in tabs {
            self.spawn_close_tab(t);
        }
    }

    pub fn close_all(&self) {
        self.kv.close_all();
        self.search.close_all();
        let ids: Vec<String> = self.opened.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id);
        }
    }

    fn opened_opts(&self, conn_id: &str) -> ApiResult<(DbKind, ConnectOptions)> {
        let map = self.opened.lock().unwrap();
        let o = map.get(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
        Ok((o.conn.kind, o.opts.clone()))
    }

    /// 取一个空闲的元数据会话并锁住。都在使用中时新建一个，到了上限就等最先空出来的那个；
    /// 新建失败时也去等已有的会话。
    async fn meta(&self, conn_id: &str, database: &str) -> ApiResult<(Guard, Shared, String)> {
        let (kind, mut opts) = self.opened_opts(conn_id)?;
        let key = Self::meta_key(kind, database);
        if !key.is_empty() {
            opts.database = key.clone();
        }
        loop {
            let (ready, busy, open) = {
                let mut map = self.opened.lock().unwrap();
                let o = map.get_mut(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
                let m = o.meta.entry(key.clone()).or_default();
                let mut ready = None;
                m.list.retain(|s| match s.clone().try_lock_owned() {
                    Ok(g) if g.is_closed() => false,
                    Ok(g) => {
                        if ready.is_none() {
                            ready = Some((g, s.clone()));
                        }
                        true
                    }
                    Err(_) => true,
                });
                // 会话都在新建、还没有可等的时候也再新建一个。
                let open = ready.is_none()
                    && (m.list.len() + m.opening < META_SESSIONS || m.list.is_empty());
                if open {
                    m.opening += 1;
                }
                (ready, m.list.clone(), open)
            };
            if let Some((g, s)) = ready {
                return Ok((g, s, key));
            }
            if open {
                let opening = Opening {
                    pool: self,
                    conn_id,
                    key: &key,
                };
                match open_session(&opts).await {
                    Ok(s) => {
                        let s: Shared = Arc::new(tokio::sync::Mutex::new(s));
                        let g = s.clone().lock_owned().await;
                        let mut map = self.opened.lock().unwrap();
                        let o = map.get_mut(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
                        o.meta.entry(key.clone()).or_default().list.push(s.clone());
                        drop(map);
                        drop(opening);
                        return Ok((g, s, key));
                    }
                    Err(e) if busy.is_empty() => return Err(e),
                    Err(e) => warn!(error = ?e, "新建元数据会话失败，等待已有的会话"),
                }
            }
            let waits = busy.iter().map(|s| Box::pin(s.clone().lock_owned()));
            let (g, i, _) = futures_util::future::select_all(waits).await;
            if !g.is_closed() {
                return Ok((g, busy[i].clone(), key));
            }
            drop(g);
            self.drop_meta(conn_id, &key, &busy[i]);
        }
    }

    fn drop_meta(&self, conn_id: &str, key: &str, s: &Shared) {
        let mut map = self.opened.lock().unwrap();
        if let Some(m) = map.get_mut(conn_id).and_then(|o| o.meta.get_mut(key)) {
            m.list.retain(|x| !Arc::ptr_eq(x, s));
        }
    }

    /// 一个元数据会话断开后，其他空闲的多半也断开了，一起丢掉，重试时才会新建。
    /// 正在使用的由使用它的请求自己发现。
    fn drop_idle_metas(&self, conn_id: &str, key: &str, lost: &Shared) {
        let mut idle = Vec::new();
        if let Some(m) = self
            .opened
            .lock()
            .unwrap()
            .get_mut(conn_id)
            .and_then(|o| o.meta.get_mut(key))
        {
            m.list.retain(|s| {
                let keep = !Arc::ptr_eq(s, lost) && s.try_lock().is_err();
                if !keep {
                    idle.push(s.clone());
                }
                keep
            });
        }
        close_shared(idle);
    }

    /// 在元数据会话上执行 f；连接断开时重连再试一次。
    pub(super) async fn with_meta<T, F>(&self, conn_id: &str, database: &str, f: F) -> ApiResult<T>
    where
        F: for<'a> Fn(
            &'a mut dyn Session,
        ) -> std::pin::Pin<Box<dyn Future<Output = DbResult<T>> + Send + 'a>>,
    {
        let mut retried = false;
        loop {
            let (mut g, shared, key) = self.meta(conn_id, database).await?;
            let r = f(&mut **g).await;
            drop(g);
            match r {
                Err(e) if e.connection_lost => {
                    self.drop_idle_metas(conn_id, &key, &shared);
                    if retried {
                        return Err(e.into());
                    }
                    retried = true;
                }
                r => return r.map_err(ApiError::from),
            }
        }
    }

    /// 测量延迟（微秒）：在一个空闲的元数据会话上 ping 一次，没有可用的会话时先重连。
    /// 会话都在使用中时返回 None，不等待，也不打断正在执行的操作。
    pub async fn ping(&self, conn_id: &str) -> ApiResult<Option<u64>> {
        if self.kv.is_open(conn_id) {
            return self.kv.ping(conn_id).await.map(Some);
        }
        if self.search.is_open(conn_id) {
            return self.search.ping(conn_id).await.map(Some);
        }
        let (metas, default_db) = {
            let map = self.opened.lock().unwrap();
            let o = map.get(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
            let default_db = if o.conn.kind.caps().database_per_session {
                o.conn.database.clone()
            } else {
                String::new()
            };
            let metas: Vec<(String, Shared)> = o
                .meta
                .iter()
                .flat_map(|(k, m)| m.list.iter().map(move |s| (k.clone(), s.clone())))
                .collect();
            (metas, default_db)
        };
        let mut busy = false;
        let mut target = None;
        for (key, s) in metas {
            match s.clone().try_lock_owned() {
                Err(_) => busy = true,
                Ok(g) if !g.is_closed() => {
                    target = Some((g, s, key));
                    break;
                }
                Ok(_) => {}
            }
        }
        let (mut g, s, key) = match target {
            Some(t) => t,
            None if busy => return Ok(None),
            None => self.meta(conn_id, &default_db).await?,
        };
        let start = Instant::now();
        let r = g.ping().await;
        let us = start.elapsed().as_micros() as u64;
        drop(g);
        match r {
            Ok(()) => Ok(Some(us)),
            Err(e) => {
                if e.connection_lost {
                    self.drop_meta(conn_id, &key, &s);
                }
                Err(e.into())
            }
        }
    }

    pub async fn databases(&self, conn_id: &str) -> ApiResult<Vec<String>> {
        if self.kv.is_open(conn_id) {
            return self.kv.databases(conn_id).await;
        }
        if self.search.is_open(conn_id) {
            return Ok(Vec::new());
        }
        let conn = {
            let map = self.opened.lock().unwrap();
            map.get(conn_id)
                .ok_or(error::SESSION_NOT_FOUND)?
                .conn
                .clone()
        };
        let default_db = if conn.kind.caps().database_per_session {
            conn.database.clone()
        } else {
            String::new()
        };
        let list = self
            .with_meta(conn_id, &default_db, |s| Box::pin(s.databases()))
            .await?;
        Ok(filter_databases(&conn, list))
    }

    pub async fn schemas(&self, conn_id: &str, database: &str) -> ApiResult<Vec<String>> {
        self.with_meta(conn_id, database, |s| Box::pin(s.schemas()))
            .await
    }

    pub async fn objects(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
    ) -> ApiResult<Vec<DbObject>> {
        let (db, sc) = (database.to_string(), schema.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc) = (db.clone(), sc.clone());
            Box::pin(async move { s.objects(&db, &sc).await })
        })
        .await
    }

    pub async fn table_comments(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
    ) -> ApiResult<Vec<(String, String)>> {
        let (db, sc) = (database.to_string(), schema.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc) = (db.clone(), sc.clone());
            Box::pin(async move { s.table_comments(&db, &sc).await })
        })
        .await
    }

    /// 快速打开用的表和视图，只保留对象树里显示的数据库。每个数据库要单独连接时（PostgreSQL）
    /// 只读 databases 里的这些，读取失败的数据库跳过。
    pub async fn relations(&self, conn_id: &str, databases: &[String]) -> ApiResult<Vec<Relation>> {
        let conn = {
            let map = self.opened.lock().unwrap();
            map.get(conn_id)
                .ok_or(error::SESSION_NOT_FOUND)?
                .conn
                .clone()
        };
        let mut out = Vec::new();
        if conn.kind.caps().database_per_session {
            for db in filter_databases(&conn, databases.to_vec()) {
                match self
                    .with_meta(conn_id, &db, |s| Box::pin(s.relations()))
                    .await
                {
                    Ok(list) => out.extend(list.into_iter().map(|r| Relation {
                        database: db.clone(),
                        ..r
                    })),
                    Err(e) => warn!(database = %db, error = ?e, "读取表和视图失败"),
                }
            }
        } else {
            out = self
                .with_meta(conn_id, "", |s| Box::pin(s.relations()))
                .await?;
            if !conn.show_databases.is_empty() {
                out.retain(|r| conn.show_databases.contains(&r.database));
            }
        }
        Ok(out)
    }

    /// 实时语法检查用的信息。
    pub async fn lint_info(&self, conn_id: &str, database: &str) -> ApiResult<LintInfo> {
        let db = database.to_string();
        self.with_meta(conn_id, database, move |s| {
            let db = db.clone();
            Box::pin(async move { s.lint_info(&db).await })
        })
        .await
    }

    pub async fn columns(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        table: &str,
    ) -> ApiResult<Vec<ColumnInfo>> {
        let (db, sc, t) = (database.to_string(), schema.to_string(), table.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, t) = (db.clone(), sc.clone(), t.clone());
            Box::pin(async move { s.columns(&db, &sc, &t).await })
        })
        .await
    }

    pub async fn table_stats(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
    ) -> ApiResult<Vec<TableStat>> {
        let (db, sc) = (database.to_string(), schema.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc) = (db.clone(), sc.clone());
            Box::pin(async move { s.table_stats(&db, &sc).await })
        })
        .await
    }

    /// 信息面板用的一张表或视图的统计信息，不存在时返回 None。
    pub async fn table_stat(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        table: &str,
    ) -> ApiResult<Option<TableStat>> {
        let (db, sc, t) = (database.to_string(), schema.to_string(), table.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, t) = (db.clone(), sc.clone(), t.clone());
            Box::pin(async move { s.table_stat(&db, &sc, &t).await })
        })
        .await
    }

    /// 信息面板用的数据库属性；schema 不为空时是这个模式的属性。
    pub async fn database_info(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
    ) -> ApiResult<DatabaseInfo> {
        let (db, sc) = (database.to_string(), schema.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc) = (db.clone(), sc.clone());
            Box::pin(async move { s.database_info(&db, &sc).await })
        })
        .await
    }

    /// 对象的定义，对象不存在或没有权限查看时报错。
    pub async fn ddl(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> ApiResult<String> {
        let (db, sc, o) = (database.to_string(), schema.to_string(), obj.clone());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, o) = (db.clone(), sc.clone(), o.clone());
            Box::pin(async move { s.ddl(&db, &sc, &o).await })
        })
        .await?
        .ok_or_else(|| error::DDL_NOT_FOUND.err())
    }

    /// 表设计器用的表结构，表不存在时返回 None。
    pub async fn table_def(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        table: &str,
    ) -> ApiResult<Option<TableDef>> {
        let (db, sc, t) = (database.to_string(), schema.to_string(), table.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, t) = (db.clone(), sc.clone(), t.clone());
            Box::pin(async move { s.table_def(&db, &sc, &t).await })
        })
        .await
    }

    pub async fn design_info(&self, conn_id: &str, database: &str) -> ApiResult<DesignInfo> {
        self.with_meta(conn_id, database, |s| {
            Box::pin(async move { s.design_info().await })
        })
        .await
    }

    /// 新建数据库时可选的字符集和排序规则，在连接的默认库上读取。
    pub async fn database_options(&self, conn_id: &str) -> ApiResult<DatabaseOptions> {
        self.with_meta(conn_id, "", |s| {
            Box::pin(async move { s.database_options().await })
        })
        .await
    }

    /// 视图编辑器用的视图定义，视图不存在时返回 None。
    pub async fn view_def(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        view: &str,
    ) -> ApiResult<Option<ViewDef>> {
        let (db, sc, v) = (database.to_string(), schema.to_string(), view.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, v) = (db.clone(), sc.clone(), v.clone());
            Box::pin(async move { s.view_def(&db, &sc, &v).await })
        })
        .await
    }

    /// 序列的选项，不存在时返回 None。
    pub async fn sequence_def(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        name: &str,
    ) -> ApiResult<Option<SequenceDef>> {
        let (db, sc, n) = (database.to_string(), schema.to_string(), name.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, n) = (db.clone(), sc.clone(), n.clone());
            Box::pin(async move { s.sequence_def(&db, &sc, &n).await })
        })
        .await
    }

    /// 函数或存储过程的源码和参数，不存在或没有权限查看时返回 None。
    pub async fn routine_def(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> ApiResult<Option<RoutineDef>> {
        let (db, sc, o) = (database.to_string(), schema.to_string(), obj.clone());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, o) = (db.clone(), sc.clone(), o.clone());
            Box::pin(async move { s.routine_def(&db, &sc, &o).await })
        })
        .await
    }

    /// 服务器上全部可以连接的数据库，不按连接设置里显示哪些库筛选。
    pub async fn all_databases(&self, conn_id: &str) -> ApiResult<Vec<String>> {
        let db = self.server_database(conn_id)?;
        self.with_meta(conn_id, &db, |s| Box::pin(s.databases()))
            .await
    }

    /// 用户和权限页的服务器信息。
    pub async fn user_info(&self, conn_id: &str) -> ApiResult<UserInfo> {
        let db = self.server_database(conn_id)?;
        self.with_meta(conn_id, &db, |s| Box::pin(s.user_info()))
            .await
    }

    /// 全部账户和角色。
    pub async fn users(&self, conn_id: &str) -> ApiResult<Vec<UserItem>> {
        let db = self.server_database(conn_id)?;
        self.with_meta(conn_id, &db, |s| Box::pin(s.users())).await
    }

    /// 实例里的可插拔数据库，不是 CDB 时为空。
    pub async fn containers(&self, conn_id: &str) -> ApiResult<Vec<Pdb>> {
        self.with_meta(conn_id, "", |s| Box::pin(s.containers()))
            .await
    }

    /// 用户拥有的、删除时要一起删掉的对象。
    pub async fn owned_objects(&self, conn_id: &str, name: &str) -> ApiResult<Vec<String>> {
        let (db, name) = (self.server_database(conn_id)?, name.to_string());
        self.with_meta(conn_id, &db, move |s| {
            let n = name.clone();
            Box::pin(async move { s.owned_objects(&n).await })
        })
        .await
    }

    /// 读账户用的数据库，以及传给驱动的 database：每个会话只能连一个库时是授权所在的库，
    /// 其他时候不切换数据库，原样交给驱动（Oracle 的根容器里是授权的范围）。
    fn user_scope(&self, conn_id: &str, database: &str) -> ApiResult<(String, String)> {
        let own = self.conn(conn_id)?.kind.caps().database_per_session;
        Ok(if own && !database.is_empty() {
            (database.to_string(), database.to_string())
        } else {
            let db = self.server_database(conn_id)?;
            let scope = if own {
                db.clone()
            } else {
                database.to_string()
            };
            (db, scope)
        })
    }

    /// 一个账户的属性和授权；database 为空时读连接默认库里的表授权。不存在时返回 None。
    pub async fn user_def(
        &self,
        conn_id: &str,
        database: &str,
        name: &str,
        host: &str,
    ) -> ApiResult<Option<UserDef>> {
        let (db, d) = self.user_scope(conn_id, database)?;
        let (n, h) = (name.to_string(), host.to_string());
        self.with_meta(conn_id, &db, move |s| {
            let (n, h, d) = (n.clone(), h.clone(), d.clone());
            Box::pin(async move { s.user_def(&n, &h, &d).await })
        })
        .await
    }

    /// 重新建出这个账户的语句；database 为空时用连接默认库里的授权。不存在时返回 None。
    pub async fn user_script(
        &self,
        conn_id: &str,
        database: &str,
        name: &str,
        host: &str,
    ) -> ApiResult<Option<Vec<String>>> {
        let (db, d) = self.user_scope(conn_id, database)?;
        let (n, h) = (name.to_string(), host.to_string());
        self.with_meta(conn_id, &db, move |s| {
            let (n, h, d) = (n.clone(), h.clone(), d.clone());
            Box::pin(async move { s.user_script(&n, &h, &d).await })
        })
        .await
    }

    /// 服务器监控用的数据库：每个会话只能连一个库时用连接的默认库。
    fn server_database(&self, conn_id: &str) -> ApiResult<String> {
        let conn = self.conn(conn_id)?;
        Ok(if conn.kind.caps().database_per_session {
            conn.database
        } else {
            String::new()
        })
    }

    fn is_kv(&self, conn_id: &str) -> bool {
        self.kv.conn(conn_id).is_some()
    }

    /// 修改服务器变量（`Capabilities::variable_edit`，目前只有 Redis 的 `CONFIG SET`）。
    pub async fn set_variable(&self, conn_id: &str, name: &str, value: &str) -> ApiResult<()> {
        if !self.is_kv(conn_id) {
            return Err(error::OBJECT_UNSUPPORTED.err());
        }
        self.kv.set_config(conn_id, name, value).await
    }

    /// 慢查询日志（`Capabilities::slowlog`）。
    pub async fn slowlog(&self, conn_id: &str, count: u32) -> ApiResult<Vec<SlowEntry>> {
        if !self.is_kv(conn_id) {
            return Err(error::OBJECT_UNSUPPORTED.err());
        }
        self.kv.slowlog(conn_id, count).await
    }

    pub async fn slowlog_reset(&self, conn_id: &str) -> ApiResult<()> {
        if !self.is_kv(conn_id) {
            return Err(error::OBJECT_UNSUPPORTED.err());
        }
        self.kv.slowlog_reset(conn_id).await
    }

    /// 集群节点；不是集群时返回 None。
    pub async fn cluster_nodes(&self, conn_id: &str) -> ApiResult<Option<Grid>> {
        if !self.is_kv(conn_id) {
            return Ok(None);
        }
        self.kv.cluster_nodes(conn_id).await
    }

    /// 进程列表；Redis 为 `CLIENT LIST`。
    pub async fn processes(&self, conn_id: &str) -> ApiResult<Grid> {
        if self.is_kv(conn_id) {
            return self.kv.clients(conn_id).await;
        }
        let db = self.server_database(conn_id)?;
        self.with_meta(conn_id, &db, |s| Box::pin(s.processes()))
            .await
    }

    /// 结束进程；Redis 为 `CLIENT KILL`，query_only 时 `CLIENT UNBLOCK`。
    pub async fn kill(&self, conn_id: &str, id: &str, query_only: bool) -> ApiResult<()> {
        if self.is_kv(conn_id) {
            let id = crate::core::db::process_id(id)?;
            return self.kv.kill_client(conn_id, id, query_only).await;
        }
        if self.conn(conn_id)?.read_only {
            return Err(error::READ_ONLY.err());
        }
        let db = self.server_database(conn_id)?;
        let id = id.to_string();
        self.with_meta(conn_id, &db, move |s| {
            let id = id.clone();
            let id = id.clone();
            Box::pin(async move { s.kill(&id, query_only).await })
        })
        .await
    }

    /// 服务器变量或状态；Redis 为 `CONFIG GET *` 或 `INFO`。
    pub async fn variables(
        &self,
        conn_id: &str,
        status: bool,
        global: bool,
    ) -> ApiResult<Vec<Variable>> {
        if self.is_kv(conn_id) {
            return self.kv.variables(conn_id, status).await;
        }
        let db = self.server_database(conn_id)?;
        self.with_meta(conn_id, &db, move |s| Box::pin(s.variables(status, global)))
            .await
    }

    /// 连接的数据库类型和配置。
    pub fn conn(&self, conn_id: &str) -> ApiResult<Connection> {
        if let Some(c) = self.kv.conn(conn_id).or_else(|| self.search.conn(conn_id)) {
            return Ok(c);
        }
        let map = self.opened.lock().unwrap();
        Ok(map
            .get(conn_id)
            .ok_or(error::SESSION_NOT_FOUND)?
            .conn
            .clone())
    }

    /// 新建一个临时会话执行结构修改，避免长时间占住对象树用的元数据会话；database 为空时用默认数据库。
    pub async fn temp_session(&self, conn_id: &str, database: &str) -> ApiResult<Box<dyn Session>> {
        let (kind, mut opts) = self.opened_opts(conn_id)?;
        if kind.caps().database_per_session && !database.is_empty() {
            opts.database = database.to_string();
        }
        let mut s = open_session(&opts).await?;
        if switches_database(kind)
            && !database.is_empty()
            && let Err(e) = s.use_database(database).await
        {
            s.close().await;
            return Err(e.into());
        }
        Ok(s)
    }

    /// 关闭或删除数据库前关掉连在它上面的元数据会话和标签会话（PostgreSQL 不能删除有连接的数据库）。
    pub async fn release_database(&self, conn_id: &str, database: &str) {
        let meta = {
            let mut map = self.opened.lock().unwrap();
            map.get_mut(conn_id).and_then(|o| o.meta.remove(database))
        };
        // 正在执行语句的标签不动，删除时由数据库报错。
        let gone: Vec<String> = {
            let map = self.tabs.lock().unwrap();
            map.values()
                .filter(|t| {
                    t.conn_id == conn_id
                        && t.state.try_lock().is_ok_and(|st| st.database == database)
                })
                .map(|t| t.id.clone())
                .collect()
        };
        for id in gone {
            self.tab_close(&id);
        }
        for m in meta.map(|m| m.list).unwrap_or_default() {
            // 别的任务还在用时等它用完。
            drop(m.lock().await);
            if let Ok(m) = Arc::try_unwrap(m) {
                m.into_inner().close().await;
            }
        }
        // 等这个连接正在关闭的标签会话都断开，最多等几秒。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            let pending = {
                let mut list = self.closing.lock().unwrap();
                list.retain(|w| w.strong_count() > 0);
                list.iter()
                    .filter_map(Weak::upgrade)
                    .any(|t| t.conn_id == conn_id)
            };
            if !pending {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// 表的列和用来定位一行的键：主键，没有主键时用列都不允许 NULL 的唯一索引；都没有时 key 为空，表只读。
    pub async fn table_meta(
        &self,
        conn_id: &str,
        database: &str,
        schema: &str,
        table: &str,
    ) -> ApiResult<TableMeta> {
        let (db, sc, t) = (database.to_string(), schema.to_string(), table.to_string());
        self.with_meta(conn_id, database, move |s| {
            let (db, sc, t) = (db.clone(), sc.clone(), t.clone());
            Box::pin(async move {
                let columns = s.columns(&db, &sc, &t).await?;
                if let Some(info) = s.edit_info(&db, &t).await? {
                    return Ok(TableMeta {
                        columns,
                        key: info.key,
                        locked: info.locked,
                        foreign_keys: Vec::new(),
                    });
                }
                let mut key: Vec<String> = columns
                    .iter()
                    .filter(|c| c.primary_key)
                    .map(|c| c.name.clone())
                    .collect();
                if key.is_empty() {
                    let not_null = |n: &String| columns.iter().any(|c| &c.name == n && !c.nullable);
                    key = s
                        .unique_keys(&db, &sc, &t)
                        .await?
                        .into_iter()
                        .find(|k| k.iter().all(not_null))
                        .unwrap_or_default();
                }
                let foreign_keys = s.foreign_keys(&db, &sc, &t).await?;
                Ok(TableMeta {
                    columns,
                    key,
                    locked: Vec::new(),
                    foreign_keys,
                })
            })
        })
        .await
    }

    /// 为标签新建会话，database 为空时用连接的默认数据库。
    pub async fn tab_open(&self, conn_id: &str, database: &str) -> ApiResult<Arc<Tab>> {
        let (kind, opts) = self.opened_opts(conn_id)?;
        let tab = Arc::new(Tab {
            id: new_id(),
            conn_id: conn_id.to_string(),
            kind,
            opts,
            state: tokio::sync::Mutex::new(TabState {
                session: None,
                database: database.to_string(),
                tx: false,
                used: Instant::now(),
            }),
            canceller: Mutex::new(None),
            closing: AtomicBool::new(false),
        });
        {
            let mut st = tab.state.lock().await;
            st.session(&tab).await?;
            if st.database.is_empty() {
                st.refresh_database(&tab).await;
                if kind.caps().database_per_session {
                    st.database = tab.opts.database.clone();
                }
            }
        }
        self.tabs
            .lock()
            .unwrap()
            .insert(tab.id.clone(), tab.clone());
        Ok(tab)
    }

    pub fn tab(&self, id: &str) -> ApiResult<Arc<Tab>> {
        self.tabs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| error::SESSION_NOT_FOUND.err())
    }

    pub async fn tab_use(&self, id: &str, database: &str) -> ApiResult<()> {
        let tab = self.tab(id)?;
        let mut st = tab.state.lock().await;
        st.use_database(&tab, database).await
    }

    pub fn tab_close(&self, id: &str) {
        let t = self.tabs.lock().unwrap().remove(id);
        if let Some(t) = t {
            self.spawn_close_tab(t);
        }
    }
}

fn filter_databases(conn: &Connection, list: Vec<String>) -> Vec<String> {
    if conn.show_databases.is_empty() {
        return list;
    }
    list.into_iter()
        .filter(|d| conn.show_databases.contains(d))
        .collect()
}

fn close_shared(list: Vec<Shared>) {
    if list.is_empty() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        for s in list {
            if let Ok(m) = Arc::try_unwrap(s) {
                m.into_inner().close().await;
            }
        }
    });
}
