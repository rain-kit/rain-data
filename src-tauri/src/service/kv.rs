//! Redis 连接：对象树和键查看按数据库各用一条多路复用连接，按需建立；
//! 命令行标签各自独占一条连接，SELECT、MULTI 等互不影响；提交修改用临时连接（WATCH + MULTI）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::sync::Notify;
use tracing::info;

use super::conn::{kv_db, open_kv, open_kv_with};
use super::history::{History, HistoryEntry};
use super::pool::OpenInfo;
use super::task::{TaskCtl, Throttle};
use crate::core::db::{ConnectOptions, DbResult, Grid, Variable};
use crate::core::redis::analyze::{Analysis, KeySize, TypeStats};
use crate::core::redis::decode::{self, Codec, DecodeError, Decoded};
use crate::core::redis::server::{
    AclEdit, AclLevel, AclUser, Metrics, SlowEntry, acl_setuser_args,
};
use crate::core::redis::watch::{Monitor, MonitorLine, PubMessage, SubSink, Subscriber};
use crate::core::redis::{
    Applied, Blob, Bytes, FieldValue, KeyInfo, KvOp, KvSession, Members, NewValue, PendingEntry,
    Resp, ScanPage, ScoredMember, ServerInfo, StreamConsumer, StreamEntry, StreamGroup, command,
    docs::{self, CommandDoc},
    split,
};
use crate::error::{self, ApiError, ApiResult};
use crate::model::Connection;
use crate::util::new_id;

struct Opened {
    conn: Connection,
    opts: ConnectOptions,
    info: ServerInfo,
    /// 每个数据库一条连接。
    meta: HashMap<u32, Arc<KvSession>>,
    next_ping: Option<Instant>,
}

fn next_ping(conn: &Connection) -> Option<Instant> {
    (conn.keepalive > 0).then(|| Instant::now() + Duration::from_secs(conn.keepalive.into()))
}

#[derive(Default)]
pub struct KvPool {
    opened: Mutex<HashMap<String, Opened>>,
    tabs: Mutex<HashMap<String, Arc<KvTab>>>,
    /// `COMMAND INFO` 查到的命令是否写入，键为（连接，小写命令名）。
    writes: Mutex<HashMap<(String, String), bool>>,
    /// 命令行执行过的命令记入查询历史。
    history: OnceLock<Arc<History>>,
    /// 正在进行的订阅和 MONITOR。
    watches: Arc<Mutex<HashMap<String, Watch>>>,
}

/// 订阅或 MONITOR：后台任务接收消息，按批推送给前端。
struct Watch {
    conn_id: String,
    stop: Arc<Notify>,
    /// 订阅时用来增减频道。
    sink: Option<SubSink>,
}

/// 推送给前端的批次间隔。
const WATCH_FLUSH: Duration = Duration::from_millis(200);
/// 两次推送之间最多积攒的消息数，更多的丢弃并计数。
const WATCH_PENDING: usize = 2000;
/// 列出活跃频道时最多返回的个数。
const MAX_CHANNELS: usize = 1000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AclUsers {
    pub users: Vec<AclUser>,
    /// 这个连接登录的用户。
    pub current: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WatchEvent {
    /// 订阅收到的消息；dropped 是来不及推送而丢弃的条数。
    Messages {
        items: Vec<PubMessage>,
        dropped: u64,
    },
    Monitor {
        items: Vec<MonitorLine>,
        dropped: u64,
    },
    /// 连接断开或出错，订阅或 MONITOR 已结束。
    Closed { error: Option<ApiError> },
}

/// 积攒一个批次的消息。
struct Batch<T> {
    items: Vec<T>,
    dropped: u64,
}

impl<T> Batch<T> {
    fn new() -> Self {
        Batch {
            items: Vec::new(),
            dropped: 0,
        }
    }

    fn push(&mut self, x: T) {
        if self.items.len() < WATCH_PENDING {
            self.items.push(x);
        } else {
            self.dropped += 1;
        }
    }

    fn take(&mut self) -> Option<(Vec<T>, u64)> {
        if self.items.is_empty() && self.dropped == 0 {
            return None;
        }
        Some((
            std::mem::take(&mut self.items),
            std::mem::take(&mut self.dropped),
        ))
    }
}

/// 命令行标签。连接断开后下次执行时重连并回到原来的数据库。
pub struct KvTab {
    pub id: String,
    pub conn_id: String,
    opts: ConnectOptions,
    read_only: bool,
    state: tokio::sync::Mutex<TabState>,
    running: Mutex<Option<Running>>,
}

#[derive(Clone)]
struct Running {
    client_id: Option<i64>,
    stop: Arc<Notify>,
    /// 在执行 Lua 脚本：断开连接停不了服务器上的脚本，要先 `SCRIPT KILL`。
    script: bool,
}

struct TabState {
    session: Option<(KvSession, Option<i64>)>,
    db: u32,
    /// 在 MULTI 和 EXEC / DISCARD 之间；连接断开后服务器会丢弃事务。
    multi: bool,
    /// 事务里排队的 SELECT，EXEC 成功后生效。
    queued_db: Option<u32>,
}

impl TabState {
    fn in_multi(&self) -> bool {
        self.multi && self.session.as_ref().is_some_and(|(s, _)| !s.is_closed())
    }

    async fn session(&mut self, opts: &ConnectOptions) -> ApiResult<&(KvSession, Option<i64>)> {
        if self.session.as_ref().is_none_or(|(s, _)| s.is_closed()) {
            self.session = None;
            self.multi = false;
            self.queued_db = None;
            let s = open_kv(opts, self.db, None).await?;
            let id = s.client_id().await.ok();
            self.session = Some((s, id));
        }
        Ok(self.session.as_ref().unwrap())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KvDb {
    pub db: u32,
    pub keys: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    pub value: Resp,
    pub elapsed_ms: u64,
    /// 执行后所在的数据库。
    pub db: u32,
    /// 执行后是否在事务中（MULTI 之后还没有 EXEC / DISCARD）。
    pub multi: bool,
}

/// 命令行里的一条命令。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CmdRange {
    pub start: usize,
    pub end: usize,
    /// 引号不配对。
    pub invalid: bool,
    pub danger: bool,
    pub write: bool,
    pub name: String,
}

/// 拆分命令行，返回每条命令的 UTF-16 范围和性质。
pub fn split_commands(text: &str) -> Vec<CmdRange> {
    split::lines(text)
        .into_iter()
        .map(|l| {
            let args = l.args.unwrap_or_default();
            CmdRange {
                start: l.start,
                end: l.end,
                invalid: args.is_empty(),
                danger: command::danger(&args),
                write: command::builtin_write(&args),
                name: command::name(&args),
            }
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReq {
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub pattern: String,
    /// 只列出这种类型的键。
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    /// 每次 SCAN 的 COUNT。
    pub count: u32,
    /// 这次至少拿到多少个键（扫描完或超过时间预算时提前返回）。
    pub target: usize,
}

/// 批量处理时每次 SCAN 的 COUNT。
const BATCH_COUNT: u32 = 1000;
/// 统计时返回的前若干个键。
pub const BATCH_SAMPLE: usize = 100;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReq {
    #[serde(default)]
    pub pattern: String,
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    pub action: BatchAction,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BatchAction {
    /// 只统计匹配的键数，返回前若干个键。
    Count,
    /// 用 UNLINK 删除（不支持时用 DEL）。
    Delete,
    /// 设置过期时间（毫秒），ttl 为 None 时移除过期时间。
    Expire { ttl: Option<i64> },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchProgress {
    pub matched: u64,
    pub affected: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub matched: u64,
    pub affected: u64,
    pub sample: Vec<Bytes>,
    /// 中途停止了。
    pub stopped: bool,
}

/// 大键分析每次 SCAN 的 COUNT。
const ANALYZE_COUNT: u32 = 1000;
/// 每个排行最多保留的键数。
const MAX_TOP: usize = 1000;
/// 批次之间最长的间隔。
const MAX_PAUSE_MS: u64 = 1000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeReq {
    #[serde(default)]
    pub pattern: String,
    /// 每个排行保留的键数。
    pub top: usize,
    /// 每批之间暂停的毫秒数，减轻服务器压力。
    #[serde(default)]
    pub pause_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeProgress {
    pub scanned: u64,
    /// 开始时数据库的键数（`DBSIZE`）。
    pub total: u64,
    pub memory: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeResult {
    pub scanned: u64,
    pub total: u64,
    pub memory: u64,
    /// 按内存从大到小。
    pub types: Vec<TypeStats>,
    /// 内存最大的键。
    pub biggest: Vec<KeySize>,
    /// 元素最多的键（不含字符串）。
    pub longest: Vec<KeySize>,
    pub stopped: bool,
    pub elapsed_ms: u64,
}

/// 要读取完整内容的值。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MemberRef {
    /// 字符串的值。
    Value,
    /// hash 字段的值。
    Field { field: Bytes },
    /// list 的元素。
    Index { index: i64 },
}

fn check_key(info: Option<KeyInfo>) -> ApiResult<KeyInfo> {
    info.ok_or_else(|| error::KV_KEY_NOT_FOUND.err())
}

fn applied(r: Applied) -> ApiResult<()> {
    match r {
        Applied::Done => Ok(()),
        Applied::Changed => Err(error::KV_KEY_CHANGED.err()),
        Applied::Exists => Err(error::KV_KEY_EXISTS.err()),
        Applied::Missing => Err(error::KV_KEY_NOT_FOUND.err()),
    }
}

impl KvPool {
    pub fn set_history(&self, history: Arc<History>) {
        let _ = self.history.set(history);
    }

    /// 打开连接：建立默认数据库的连接，返回服务器版本和数据库列表。已经打开时重新读取。
    pub async fn open(
        &self,
        mut conn: Connection,
        mut opts: ConnectOptions,
    ) -> ApiResult<OpenInfo> {
        let mut db = kv_db(&conn);
        let mut s = open_kv(&opts, db, conn.kv.command_timeout()).await?;
        let mut info = s
            .server_info()
            .await
            .map_err(|e| error::DB_CONNECT_FAILED.cause(e))?;
        if info.mode == "cluster" && !s.is_cluster() && opts.sentinel.is_none() {
            // 没有选 Cluster 但服务器是 Cluster：按 Cluster 重新连接，否则访问别的节点上的键会报 MOVED。
            opts.cluster = Some(Arc::new(vec![(opts.host.clone(), opts.port)]));
            s = open_kv(&opts, 0, conn.kv.command_timeout()).await?;
        }
        if s.is_cluster() {
            db = 0;
            conn.database = "0".into();
        }
        if conn.kv.sentinel.enabled() {
            info.mode = "sentinel".into();
        }
        let count = if info.mode == "cluster" {
            1
        } else {
            s.database_count().await
        };
        let open = OpenInfo {
            server_version: info.version.clone(),
            databases: filter_dbs(&conn, count),
            database: db.to_string(),
            caps: conn.kind.caps(),
            kv: Some(info.clone()),
            search: None,
        };
        info!(conn = %conn.name, version = %info.version, "连接已打开");
        let old = self.opened.lock().unwrap().insert(
            conn.id.clone(),
            Opened {
                next_ping: next_ping(&conn),
                conn,
                opts,
                info,
                meta: HashMap::from([(db, Arc::new(s))]),
            },
        );
        drop(old);
        Ok(open)
    }

    pub fn is_open(&self, conn_id: &str) -> bool {
        self.opened.lock().unwrap().contains_key(conn_id)
    }

    pub fn conn(&self, conn_id: &str) -> Option<Connection> {
        self.opened
            .lock()
            .unwrap()
            .get(conn_id)
            .map(|o| o.conn.clone())
    }

    /// 关闭连接的全部连接，包括命令行标签。
    pub fn close(&self, conn_id: &str) {
        let opened = self.opened.lock().unwrap().remove(conn_id);
        if let Some(o) = opened {
            info!(conn = %o.conn.name, "连接已关闭");
        }
        let tabs: Vec<Arc<KvTab>> = {
            let mut map = self.tabs.lock().unwrap();
            let ids: Vec<String> = map
                .values()
                .filter(|t| t.conn_id == conn_id)
                .map(|t| t.id.clone())
                .collect();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        for t in tabs {
            t.stop();
        }
        self.writes.lock().unwrap().retain(|(c, _), _| c != conn_id);
        let mut watches = self.watches.lock().unwrap();
        for w in watches.values().filter(|w| w.conn_id == conn_id) {
            w.stop.notify_one();
        }
        watches.retain(|_, w| w.conn_id != conn_id);
    }

    pub fn close_all(&self) {
        let ids: Vec<String> = self.opened.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id);
        }
    }

    /// 到了保活时间的连接，在每条连接上 PING 一次；正在执行命令的命令行标签跳过。
    pub fn keepalive(&self) {
        let now = Instant::now();
        let mut metas = Vec::new();
        let mut due = Vec::new();
        for (id, o) in self.opened.lock().unwrap().iter_mut() {
            if o.next_ping.is_some_and(|t| t <= now) {
                o.next_ping = next_ping(&o.conn);
                metas.extend(o.meta.values().cloned());
                due.push(id.clone());
            }
        }
        if due.is_empty() {
            return;
        }
        let tabs: Vec<Arc<KvTab>> = self
            .tabs
            .lock()
            .unwrap()
            .values()
            .filter(|t| due.contains(&t.conn_id))
            .cloned()
            .collect();
        tauri::async_runtime::spawn(async move {
            for m in metas {
                if !m.is_closed() {
                    let _ = m.ping().await;
                }
            }
            for t in tabs {
                if let Ok(st) = t.state.try_lock()
                    && let Some((s, _)) = st.session.as_ref().filter(|(s, _)| !s.is_closed())
                {
                    let _ = s.ping().await;
                }
            }
        });
    }

    /// 测量延迟（微秒）：在默认数据库的连接上 PING 一次。连接是多路复用的，不会被其他命令阻塞。
    pub async fn ping(&self, conn_id: &str) -> ApiResult<u64> {
        let db = self.default_db(conn_id)?;
        self.with_db(conn_id, db, false, |s| async move {
            let start = Instant::now();
            s.ping().await?;
            Ok(start.elapsed().as_micros() as u64)
        })
        .await
    }

    fn opened<T>(&self, conn_id: &str, f: impl FnOnce(&Opened) -> T) -> ApiResult<T> {
        let map = self.opened.lock().unwrap();
        map.get(conn_id)
            .map(f)
            .ok_or_else(|| error::SESSION_NOT_FOUND.err())
    }

    fn default_db(&self, conn_id: &str) -> ApiResult<u32> {
        self.opened(conn_id, |o| kv_db(&o.conn))
    }

    /// 数据库 db 的连接，没有或已断开时新建。
    async fn meta(&self, conn_id: &str, db: u32) -> ApiResult<Arc<KvSession>> {
        let (opts, timeout, existing) = self.opened(conn_id, |o| {
            (
                o.opts.clone(),
                o.conn.kv.command_timeout(),
                o.meta.get(&db).cloned(),
            )
        })?;
        if let Some(s) = existing.filter(|s| !s.is_closed()) {
            return Ok(s);
        }
        let s = Arc::new(open_kv(&opts, db, timeout).await?);
        let mut map = self.opened.lock().unwrap();
        let o = map.get_mut(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
        o.meta.insert(db, s.clone());
        Ok(s)
    }

    /// 在数据库 db 的连接上执行 f。连接断开时丢掉它，只读的操作重连再试一次。
    async fn with_db<T, F, Fut>(&self, conn_id: &str, db: u32, retry: bool, f: F) -> ApiResult<T>
    where
        F: Fn(Arc<KvSession>) -> Fut,
        Fut: Future<Output = DbResult<T>>,
    {
        let mut retried = false;
        loop {
            let s = self.meta(conn_id, db).await?;
            match f(s.clone()).await {
                Err(e) if e.connection_lost => {
                    {
                        let mut map = self.opened.lock().unwrap();
                        if let Some(o) = map.get_mut(conn_id)
                            && o.meta.get(&db).is_some_and(|x| Arc::ptr_eq(x, &s))
                        {
                            o.meta.remove(&db);
                        }
                    }
                    if !retry || retried {
                        return Err(e.into());
                    }
                    retried = true;
                }
                r => return r.map_err(ApiError::from),
            }
        }
    }

    fn writable(&self, conn_id: &str) -> ApiResult<()> {
        if self.opened(conn_id, |o| o.conn.read_only)? {
            return Err(error::READ_ONLY.err());
        }
        Ok(())
    }

    /// 临时连接：提交修改用（WATCH 需要独占连接）。
    async fn temp(&self, conn_id: &str, db: u32) -> ApiResult<KvSession> {
        let (opts, timeout) =
            self.opened(conn_id, |o| (o.opts.clone(), o.conn.kv.command_timeout()))?;
        open_kv(&opts, db, timeout).await
    }

    pub async fn databases(&self, conn_id: &str) -> ApiResult<Vec<String>> {
        let (conn, cluster) =
            self.opened(conn_id, |o| (o.conn.clone(), o.info.mode == "cluster"))?;
        if cluster {
            return Ok(filter_dbs(&conn, 1));
        }
        let count = self
            .with_db(conn_id, kv_db(&conn), true, |s| async move {
                Ok(s.database_count().await)
            })
            .await?;
        Ok(filter_dbs(&conn, count))
    }

    /// 各数据库的键数（`INFO keyspace`，没有键的数据库不在里面）。
    pub async fn keyspace(&self, conn_id: &str) -> ApiResult<Vec<KvDb>> {
        let db = self.default_db(conn_id)?;
        let list = self
            .with_db(conn_id, db, true, |s| async move { s.keyspace().await })
            .await?;
        Ok(list
            .into_iter()
            .map(|(db, keys)| KvDb { db, keys })
            .collect())
    }

    pub async fn scan(&self, conn_id: &str, db: u32, req: ScanReq) -> ApiResult<ScanPage> {
        let server_type = self.opened(conn_id, |o| o.info.major >= 6)?;
        let req = &req;
        self.with_db(conn_id, db, true, |s| async move {
            let cursor = if req.cursor.is_empty() {
                "0"
            } else {
                &req.cursor
            };
            s.scan(
                cursor,
                &req.pattern,
                req.ty.as_deref(),
                server_type,
                req.count,
                req.target.max(1),
            )
            .await
        })
        .await
    }

    pub async fn key_info(&self, conn_id: &str, db: u32, key: &Bytes) -> ApiResult<KeyInfo> {
        check_key(
            self.with_db(
                conn_id,
                db,
                true,
                |s| async move { s.key_info(&key.0).await },
            )
            .await?,
        )
    }

    pub async fn string(&self, conn_id: &str, db: u32, key: &Bytes) -> ApiResult<Blob> {
        self.with_db(conn_id, db, true, |s| async move {
            s.string_value(&key.0, crate::core::redis::STRING_PREVIEW)
                .await
        })
        .await
    }

    pub async fn hash(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        cursor: &str,
        pattern: &str,
        count: u32,
    ) -> ApiResult<Members<FieldValue>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.hash_scan(&key.0, cursor, pattern, count).await
        })
        .await
    }

    pub async fn list(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        start: i64,
        stop: i64,
    ) -> ApiResult<Vec<Blob>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.list_range(&key.0, start, stop).await
        })
        .await
    }

    pub async fn set(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        cursor: &str,
        pattern: &str,
        count: u32,
    ) -> ApiResult<Members<Bytes>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.set_scan(&key.0, cursor, pattern, count).await
        })
        .await
    }

    pub async fn zset(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        q: &ZsetQuery,
    ) -> ApiResult<Members<ScoredMember>> {
        self.with_db(conn_id, db, true, |s| async move {
            Ok(match q {
                ZsetQuery::Rank { start, stop, rev } => Members {
                    cursor: None,
                    items: s.zset_range(&key.0, *start, *stop, *rev).await?,
                },
                ZsetQuery::Score {
                    min,
                    max,
                    rev,
                    offset,
                    count,
                } => Members {
                    cursor: None,
                    items: s
                        .zset_by_score(&key.0, min, max, *rev, *offset, *count)
                        .await?,
                },
                ZsetQuery::Scan {
                    cursor,
                    pattern,
                    count,
                } => s.zset_scan(&key.0, cursor, pattern, *count).await?,
            })
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stream(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        start: &str,
        end: &str,
        rev: bool,
        count: u32,
    ) -> ApiResult<Vec<StreamEntry>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.stream_range(&key.0, start, end, rev, count).await
        })
        .await
    }

    pub async fn stream_groups(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
    ) -> ApiResult<Vec<StreamGroup>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.stream_groups(&key.0).await
        })
        .await
    }

    pub async fn stream_consumers(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        group: &str,
    ) -> ApiResult<Vec<StreamConsumer>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.stream_consumers(&key.0, group).await
        })
        .await
    }

    pub async fn stream_pending(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        group: &str,
        count: u32,
    ) -> ApiResult<Vec<PendingEntry>> {
        self.with_db(conn_id, db, true, |s| async move {
            s.stream_pending(&key.0, group, count).await
        })
        .await
    }

    pub async fn stream_trim(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        minid: bool,
        threshold: &str,
        approx: bool,
    ) -> ApiResult<u64> {
        self.writable(conn_id)?;
        self.with_db(conn_id, db, false, |s| async move {
            s.stream_trim(&key.0, minid, threshold, approx).await
        })
        .await
    }

    /// 值的完整内容。
    pub async fn member_value(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        m: &MemberRef,
    ) -> ApiResult<Bytes> {
        let v = self
            .with_db(conn_id, db, true, |s| async move {
                match m {
                    MemberRef::Value => s.get(&key.0).await,
                    MemberRef::Field { field } => s.hash_get(&key.0, &field.0).await,
                    MemberRef::Index { index } => s.list_index(&key.0, *index).await,
                }
            })
            .await?;
        v.map(Bytes).ok_or_else(|| error::KV_KEY_NOT_FOUND.err())
    }

    /// 解码值（解压、MessagePack、Protobuf），不访问服务器，在后台线程上执行。
    pub async fn decode(data: Bytes, codec: Codec) -> ApiResult<Decoded> {
        let r = tokio::task::spawn_blocking(move || decode::decode(&data.0, codec))
            .await
            .map_err(|e| error::SERVICE_ERROR.cause(e))?;
        r.map_err(|e| {
            error::KV_DECODE_FAILED.msg(match e {
                DecodeError::Inflate(codec, cause) => {
                    msg!("err.kv.decodeInflate", "{codec} 解压失败", codec).with_cause(cause)
                }
                DecodeError::TooLarge => msg!(
                    "err.kv.decodeTooLarge",
                    "解压后超过 {max}，不再显示",
                    max = format!("{} MB", decode::MAX_INFLATED >> 20)
                ),
                DecodeError::Msgpack(offset) => msg!(
                    "err.kv.decodeMsgpack",
                    "不是有效的 MessagePack（在第 {offset} 字节）",
                    offset
                ),
                DecodeError::Protobuf(offset) => msg!(
                    "err.kv.decodeProtobuf",
                    "不是有效的 Protobuf（在第 {offset} 字节）",
                    offset
                ),
                DecodeError::Unknown => msg!(
                    "err.kv.decodeUnknown",
                    "没有识别出压缩或编码格式，可以手动选择解码方式"
                ),
            })
        })
    }

    pub async fn delete(&self, conn_id: &str, db: u32, keys: &[Bytes]) -> ApiResult<u64> {
        self.writable(conn_id)?;
        self.with_db(conn_id, db, false, |s| async move { s.delete(keys).await })
            .await
    }

    /// 重命名，overwrite 为假且目标已存在时报 KV_KEY_EXISTS。
    pub async fn rename(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        to: &Bytes,
        overwrite: bool,
    ) -> ApiResult<()> {
        self.writable(conn_id)?;
        let ok = self
            .with_db(conn_id, db, false, |s| async move {
                s.rename(&key.0, &to.0, overwrite).await
            })
            .await?;
        if ok {
            Ok(())
        } else {
            Err(error::KV_KEY_EXISTS.err())
        }
    }

    /// 复制或移动没有成功时，按源键是否还在报错：在就是目标已有同名键。
    async fn not_done(&self, conn_id: &str, db: u32, key: &Bytes) -> ApiResult<()> {
        let exists = self
            .with_db(conn_id, db, true, |s| async move { s.exists(&key.0).await })
            .await?;
        Err(if exists {
            error::KV_KEY_EXISTS
        } else {
            error::KV_KEY_NOT_FOUND
        }
        .err())
    }

    /// 复制键到 to_db 号数据库的 to，保留过期时间。不支持 COPY 的旧版本用 DUMP + RESTORE。
    pub async fn copy(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        to_db: u32,
        to: &Bytes,
        replace: bool,
    ) -> ApiResult<()> {
        self.writable(conn_id)?;
        let target = (to_db != db).then_some(to_db);
        let copied = self
            .with_db(conn_id, db, false, |s| async move {
                s.copy(&key.0, &to.0, target, replace).await
            })
            .await?;
        let ok = match copied {
            Some(ok) => ok,
            None => {
                let dumped = self
                    .with_db(conn_id, db, true, |s| async move { s.dump(&key.0).await })
                    .await?;
                let Some((data, ttl)) = dumped else {
                    return Err(error::KV_KEY_NOT_FOUND.err());
                };
                let data = &data;
                self.with_db(conn_id, to_db, false, |s| async move {
                    s.restore(&to.0, ttl, data, replace).await
                })
                .await?
            }
        };
        if ok {
            Ok(())
        } else {
            self.not_done(conn_id, db, key).await
        }
    }

    /// 把键移动到 to_db 号数据库，目标已有同名键时报 KV_KEY_EXISTS。
    pub async fn move_key(&self, conn_id: &str, db: u32, key: &Bytes, to_db: u32) -> ApiResult<()> {
        self.writable(conn_id)?;
        if to_db == db {
            return Err(error::PARAM_INVALID.err());
        }
        let ok = self
            .with_db(conn_id, db, false, |s| async move {
                s.move_to(&key.0, to_db).await
            })
            .await?;
        if ok {
            Ok(())
        } else {
            self.not_done(conn_id, db, key).await
        }
    }

    pub async fn expire(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        ttl_ms: Option<i64>,
    ) -> ApiResult<()> {
        self.writable(conn_id)?;
        let ok = self
            .with_db(conn_id, db, false, |s| async move {
                s.expire(&key.0, ttl_ms).await
            })
            .await?;
        if ok {
            Ok(())
        } else {
            Err(error::KV_KEY_NOT_FOUND.err())
        }
    }

    pub async fn create(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        value: &NewValue,
        ttl_ms: Option<i64>,
    ) -> ApiResult<()> {
        self.writable(conn_id)?;
        let s = self.temp(conn_id, db).await?;
        applied(s.create(&key.0, value, ttl_ms).await?)
    }

    /// 在一个事务里提交对一个键的修改。
    pub async fn apply(&self, conn_id: &str, db: u32, key: &Bytes, ops: &[KvOp]) -> ApiResult<()> {
        self.writable(conn_id)?;
        if ops.is_empty() {
            return Ok(());
        }
        let keep_ttl = self.opened(conn_id, |o| o.info.major >= 6)?;
        let s = self.temp(conn_id, db).await?;
        applied(s.apply(&key.0, ops, keep_ttl).await?)
    }

    /// 按模式批量处理键：先 SCAN 一批再处理这一批，批次之间检查是否取消。
    /// SCAN 可能重复返回少量键，统计时 matched 是估计值；删除和设置过期时间的 affected 是实际改了的键数。
    pub async fn batch(
        &self,
        conn_id: &str,
        db: u32,
        req: &BatchReq,
        ctl: &TaskCtl,
        channel: &Channel<BatchProgress>,
    ) -> ApiResult<BatchResult> {
        if !matches!(req.action, BatchAction::Count) {
            self.writable(conn_id)?;
        }
        let server_type = self.opened(conn_id, |o| o.info.major >= 6)?;
        let s = self.meta(conn_id, db).await?;
        let mut res = BatchResult::default();
        let mut cursor = "0".to_string();
        let mut throttle = Throttle::default();
        loop {
            if ctl.stopped() {
                res.stopped = true;
                break;
            }
            let (next, names) = s
                .scan_names(
                    &cursor,
                    &req.pattern,
                    req.ty.as_deref(),
                    server_type,
                    BATCH_COUNT,
                )
                .await?;
            cursor = next;
            res.matched += names.len() as u64;
            match &req.action {
                BatchAction::Count => {
                    let room = BATCH_SAMPLE.saturating_sub(res.sample.len());
                    res.sample.extend(names.into_iter().take(room).map(Bytes));
                }
                BatchAction::Delete => {
                    let keys: Vec<Bytes> = names.into_iter().map(Bytes).collect();
                    res.affected += s.delete(&keys).await?;
                }
                BatchAction::Expire { ttl } => res.affected += s.expire_many(&names, *ttl).await?,
            }
            if cursor == "0" {
                break;
            }
            if throttle.ready() {
                let _ = channel.send(BatchProgress {
                    matched: res.matched,
                    affected: res.affected,
                });
            }
        }
        info!(
            conn = conn_id,
            db,
            matched = res.matched,
            affected = res.affected,
            "批量处理键"
        );
        Ok(res)
    }

    /// 大键分析：分批扫描数据库里匹配的键，读取类型、内存和长度，批次之间检查是否取消。
    /// 停止时返回已经统计的部分。
    pub async fn analyze(
        &self,
        conn_id: &str,
        db: u32,
        req: &AnalyzeReq,
        ctl: &TaskCtl,
        channel: &Channel<AnalyzeProgress>,
    ) -> ApiResult<AnalyzeResult> {
        let s = self.meta(conn_id, db).await?;
        let total = s.dbsize().await?;
        let started = Instant::now();
        let mut a = Analysis::new(req.top.clamp(1, MAX_TOP));
        let mut cursor = "0".to_string();
        let mut throttle = Throttle::default();
        let mut stopped = false;
        loop {
            if ctl.stopped() {
                stopped = true;
                break;
            }
            let (next, names) = s
                .scan_names(&cursor, &req.pattern, None, false, ANALYZE_COUNT)
                .await?;
            cursor = next;
            for k in s.key_sizes(names).await? {
                a.add(k);
            }
            if cursor == "0" {
                break;
            }
            if throttle.ready() {
                let _ = channel.send(AnalyzeProgress {
                    scanned: a.scanned,
                    total,
                    memory: a.memory,
                });
            }
            if req.pause_ms > 0 {
                tokio::time::sleep(Duration::from_millis(req.pause_ms.min(MAX_PAUSE_MS))).await;
            }
        }
        let (scanned, memory) = (a.scanned, a.memory);
        let (types, biggest, longest) = a.finish();
        info!(conn = conn_id, db, scanned, stopped, "大键分析");
        Ok(AnalyzeResult {
            scanned,
            total,
            memory,
            types,
            biggest,
            longest,
            stopped,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// 清空数据库 db，db 为 None 时清空全部数据库。
    pub async fn flush(&self, conn_id: &str, db: Option<u32>) -> ApiResult<()> {
        self.writable(conn_id)?;
        let on = match db {
            Some(d) => d,
            None => self.default_db(conn_id)?,
        };
        self.with_db(conn_id, on, false, |s| async move {
            s.flush(db.is_none()).await
        })
        .await?;
        info!(conn = conn_id, ?db, "已清空数据库");
        Ok(())
    }

    // ---------- 服务器监控 ----------

    async fn on_server<T, F, Fut>(&self, conn_id: &str, retry: bool, f: F) -> ApiResult<T>
    where
        F: Fn(Arc<KvSession>) -> Fut,
        Fut: Future<Output = DbResult<T>>,
    {
        let db = self.default_db(conn_id)?;
        self.with_db(conn_id, db, retry, f).await
    }

    pub async fn clients(&self, conn_id: &str) -> ApiResult<Grid> {
        self.on_server(conn_id, true, |s| async move { s.client_list().await })
            .await
    }

    pub async fn kill_client(&self, conn_id: &str, id: u64, query_only: bool) -> ApiResult<()> {
        self.writable(conn_id)?;
        self.on_server(conn_id, false, |s| async move {
            s.client_kill(id, query_only).await
        })
        .await?;
        info!(conn = conn_id, id, query_only, "已结束客户端");
        Ok(())
    }

    /// status 时为 `INFO`（按节分组），否则为 `CONFIG GET *`。
    pub async fn variables(&self, conn_id: &str, status: bool) -> ApiResult<Vec<Variable>> {
        self.on_server(conn_id, true, |s| async move {
            if status {
                s.info_sections().await
            } else {
                s.config_all().await
            }
        })
        .await
    }

    pub async fn set_config(&self, conn_id: &str, name: &str, value: &str) -> ApiResult<()> {
        self.writable(conn_id)?;
        self.on_server(conn_id, false, |s| async move {
            s.config_set(name, value).await
        })
        .await?;
        info!(conn = conn_id, name, "已修改配置");
        Ok(())
    }

    pub async fn slowlog(&self, conn_id: &str, count: u32) -> ApiResult<Vec<SlowEntry>> {
        self.on_server(conn_id, true, |s| async move { s.slowlog(count).await })
            .await
    }

    pub async fn slowlog_reset(&self, conn_id: &str) -> ApiResult<()> {
        self.writable(conn_id)?;
        self.on_server(conn_id, false, |s| async move { s.slowlog_reset().await })
            .await
    }

    /// Cluster 的节点列表；不是 Cluster 时返回 None。
    pub async fn cluster_nodes(&self, conn_id: &str) -> ApiResult<Option<Grid>> {
        if !self.opened(conn_id, |o| o.info.mode == "cluster")? {
            return Ok(None);
        }
        self.on_server(conn_id, true, |s| async move { s.cluster_nodes().await })
            .await
            .map(Some)
    }

    /// 提交这些修改时会执行的命令，每条一行。
    pub async fn preview(
        &self,
        conn_id: &str,
        db: u32,
        key: &Bytes,
        ops: &[KvOp],
    ) -> ApiResult<Vec<String>> {
        let keep_ttl = self.opened(conn_id, |o| o.info.major >= 6)?;
        self.with_db(conn_id, db, true, |s| async move {
            s.preview(&key.0, ops, keep_ttl).await
        })
        .await
    }

    /// 监控面板的一次采样。
    pub async fn metrics(&self, conn_id: &str) -> ApiResult<Metrics> {
        self.on_server(conn_id, true, |s| async move { s.metrics().await })
            .await
    }

    /// ACL 用户和当前登录的用户。
    pub async fn acl_users(&self, conn_id: &str) -> ApiResult<AclUsers> {
        let (users, current) = self
            .on_server(conn_id, true, |s| async move { s.acl_users().await })
            .await?;
        Ok(AclUsers { users, current })
    }

    fn acl_args(&self, conn_id: &str, user: &AclEdit, mask: bool) -> ApiResult<Vec<String>> {
        let level = self.opened(conn_id, |o| AclLevel::of(o.info.major, &o.info.version))?;
        acl_setuser_args(user, level, mask).map_err(|m| error::DEF_INVALID.msg(m))
    }

    /// 保存时要执行的命令，新密码显示成星号。original 是改名前的名称，新建时为空。
    pub fn acl_preview(
        &self,
        conn_id: &str,
        original: &str,
        user: &AclEdit,
    ) -> ApiResult<Vec<String>> {
        let args = self.acl_args(conn_id, user, true)?;
        let line = |cmd: &str, args: &[String]| {
            let quoted: Vec<String> = args.iter().map(|a| split::quote(a.as_bytes())).collect();
            format!("{cmd} {}", quoted.join(" "))
        };
        let mut out = vec![line("ACL SETUSER", &args)];
        let original = original.trim();
        if !original.is_empty() && original != args[0] {
            out.push(line("ACL DELUSER", &[original.to_string()]));
        }
        Ok(out)
    }

    /// 新建或修改 ACL 用户；改名时建好新用户再删掉原来的。persist 时写进配置文件。
    pub async fn acl_save(
        &self,
        conn_id: &str,
        original: &str,
        user: &AclEdit,
        persist: bool,
    ) -> ApiResult<()> {
        self.writable(conn_id)?;
        let args = &self.acl_args(conn_id, user, false)?;
        let original = original.trim();
        // SETUSER 先清空再重建，名称已被占用时会替换掉那个用户。
        if original != args[0] {
            let AclUsers { users, current } = self.acl_users(conn_id).await?;
            if users.iter().any(|u| u.name == args[0]) {
                return Err(error::KV_ACL_EXISTS.err());
            }
            if !original.is_empty() && (original == "default" || original == current) {
                return Err(error::KV_ACL_RENAME_DENIED.err());
            }
        }
        self.on_server(conn_id, false, |s| async move { s.acl_setuser(args).await })
            .await?;
        if !original.is_empty() && original != args[0] {
            self.on_server(
                conn_id,
                false,
                |s| async move { s.acl_deluser(original).await },
            )
            .await?;
        }
        if persist {
            self.acl_persist(conn_id).await?;
        }
        Ok(())
    }

    pub async fn acl_drop(&self, conn_id: &str, name: &str, persist: bool) -> ApiResult<()> {
        self.writable(conn_id)?;
        self.on_server(conn_id, false, |s| async move { s.acl_deluser(name).await })
            .await?;
        if persist {
            self.acl_persist(conn_id).await?;
        }
        Ok(())
    }

    async fn acl_persist(&self, conn_id: &str) -> ApiResult<()> {
        let r = self
            .on_server(conn_id, false, |s| async move {
                Ok(s.acl_persist().await.map_err(|e| e.message))
            })
            .await?;
        r.map_err(|m| error::KV_ACL_PERSIST_FAILED.cause(m))
    }

    // ---------- 发布订阅和 MONITOR ----------

    /// 发布消息，返回收到的客户端数。
    pub async fn publish(&self, conn_id: &str, channel: &Bytes, message: &Bytes) -> ApiResult<u64> {
        self.writable(conn_id)?;
        self.on_server(conn_id, false, |s| async move {
            s.publish(&channel.0, &message.0).await
        })
        .await
    }

    /// 有订阅者的频道和订阅数。
    pub async fn channels(&self, conn_id: &str, pattern: &str) -> ApiResult<Vec<(Bytes, u64)>> {
        self.on_server(conn_id, true, |s| async move {
            s.channels(pattern, MAX_CHANNELS).await
        })
        .await
    }

    fn add_watch(&self, conn_id: &str, sink: Option<SubSink>) -> (String, Arc<Notify>) {
        let id = new_id();
        let stop = Arc::new(Notify::new());
        self.watches.lock().unwrap().insert(
            id.clone(),
            Watch {
                conn_id: conn_id.to_string(),
                stop: stop.clone(),
                sink,
            },
        );
        (id, stop)
    }

    /// 开始订阅，返回订阅的 ID。消息按批经 channel 推送，用 watch_stop 结束。
    pub async fn subscribe(
        &self,
        conn_id: &str,
        channels: &[Bytes],
        patterns: &[Bytes],
        channel: Channel<WatchEvent>,
    ) -> ApiResult<String> {
        let opts = self.opened(conn_id, |o| o.opts.clone())?;
        let mut sub = open_kv_with(&opts, |o| async move { Subscriber::connect(&o).await }).await?;
        let mut sink = sub.sink();
        sink.subscribe(channels, patterns).await?;
        let (id, stop) = self.add_watch(conn_id, Some(sink));
        let watches = self.watches.clone();
        let wid = id.clone();
        tauri::async_runtime::spawn(async move {
            let mut batch = Batch::new();
            let mut tick = tokio::time::interval(WATCH_FLUSH);
            let closed = loop {
                tokio::select! {
                    _ = stop.notified() => break false,
                    _ = tick.tick() => {
                        if let Some((items, dropped)) = batch.take() {
                            let _ = channel.send(WatchEvent::Messages { items, dropped });
                        }
                    }
                    m = sub.next() => match m {
                        Some(m) => batch.push(m),
                        None => break true,
                    },
                }
            };
            if let Some((items, dropped)) = batch.take() {
                let _ = channel.send(WatchEvent::Messages { items, dropped });
            }
            if closed {
                let _ = channel.send(WatchEvent::Closed {
                    error: Some(error::KV_WATCH_CLOSED.err()),
                });
            }
            watches.lock().unwrap().remove(&wid);
        });
        info!(
            conn = conn_id,
            channels = channels.len(),
            patterns = patterns.len(),
            "开始订阅"
        );
        Ok(id)
    }

    /// 增加（add）或取消订阅的频道和模式。
    pub async fn watch_update(
        &self,
        id: &str,
        channels: &[Bytes],
        patterns: &[Bytes],
        add: bool,
    ) -> ApiResult<()> {
        let sink = self
            .watches
            .lock()
            .unwrap()
            .get(id)
            .and_then(|w| w.sink.clone());
        let mut sink = sink.ok_or_else(|| error::SESSION_NOT_FOUND.err())?;
        if add {
            sink.subscribe(channels, patterns).await?;
        } else {
            sink.unsubscribe(channels, patterns).await?;
        }
        Ok(())
    }

    /// 开始 MONITOR，返回 ID。执行的命令按批经 channel 推送，用 watch_stop 结束。
    pub async fn monitor(&self, conn_id: &str, channel: Channel<WatchEvent>) -> ApiResult<String> {
        let opts = self.opened(conn_id, |o| o.opts.clone())?;
        let mut mon = open_kv_with(&opts, |o| async move { Monitor::connect(&o).await }).await?;
        let (id, stop) = self.add_watch(conn_id, None);
        let watches = self.watches.clone();
        let wid = id.clone();
        tauri::async_runtime::spawn(async move {
            let mut batch = Batch::new();
            let mut tick = tokio::time::interval(WATCH_FLUSH);
            let closed = loop {
                tokio::select! {
                    _ = stop.notified() => break None,
                    _ = tick.tick() => {
                        if let Some((items, dropped)) = batch.take() {
                            let _ = channel.send(WatchEvent::Monitor { items, dropped });
                        }
                    }
                    m = mon.next() => match m {
                        Ok(Some(m)) => batch.push(m),
                        Ok(None) => break Some(error::KV_WATCH_CLOSED.err()),
                        Err(e) => break Some(error::KV_WATCH_CLOSED.cause(e)),
                    },
                }
            };
            if let Some((items, dropped)) = batch.take() {
                let _ = channel.send(WatchEvent::Monitor { items, dropped });
            }
            if let Some(e) = closed {
                let _ = channel.send(WatchEvent::Closed { error: Some(e) });
            }
            watches.lock().unwrap().remove(&wid);
        });
        info!(conn = conn_id, "开始 MONITOR");
        Ok(id)
    }

    /// 结束订阅或 MONITOR，断开它的连接。
    pub fn watch_stop(&self, id: &str) {
        if let Some(w) = self.watches.lock().unwrap().remove(id) {
            w.stop.notify_one();
        }
    }

    // ---------- 命令行 ----------

    /// 补全用的命令说明：7.0 以上读 `COMMAND DOCS`，更早或读取失败时用内置列表。
    pub async fn command_docs(&self, conn_id: &str) -> ApiResult<Vec<CommandDoc>> {
        let (major, db) = self.opened(conn_id, |o| (o.info.major, kv_db(&o.conn)))?;
        if major >= 7 {
            let r = self
                .with_db(conn_id, db, true, |s| async move { s.command_docs().await })
                .await;
            match r {
                Ok(d) if !d.is_empty() => return Ok(d),
                Ok(_) => {}
                Err(e) => info!(error = %e, "读取 COMMAND DOCS 失败，使用内置命令列表"),
            }
        }
        Ok(docs::builtin())
    }

    /// 新建命令行标签，db 为 None 时用连接的默认数据库。返回标签 ID 和所在的数据库。
    pub async fn tab_open(&self, conn_id: &str, db: Option<u32>) -> ApiResult<(String, u32)> {
        let (opts, default, read_only) = self.opened(conn_id, |o| {
            (o.opts.clone(), kv_db(&o.conn), o.conn.read_only)
        })?;
        let db = db.unwrap_or(default);
        let tab = Arc::new(KvTab {
            id: new_id(),
            conn_id: conn_id.to_string(),
            opts,
            read_only,
            state: tokio::sync::Mutex::new(TabState {
                session: None,
                db,
                multi: false,
                queued_db: None,
            }),
            running: Mutex::new(None),
        });
        tab.state.lock().await.session(&tab.opts).await?;
        self.tabs
            .lock()
            .unwrap()
            .insert(tab.id.clone(), tab.clone());
        Ok((tab.id.clone(), db))
    }

    fn tab(&self, id: &str) -> ApiResult<Arc<KvTab>> {
        self.tabs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| error::SESSION_NOT_FOUND.err())
    }

    pub fn tab_close(&self, id: &str) {
        let t = self.tabs.lock().unwrap().remove(id);
        if let Some(t) = t {
            t.stop();
        }
    }

    /// 切换命令行标签的数据库。
    pub async fn tab_use(&self, id: &str, db: u32) -> ApiResult<()> {
        let tab = self.tab(id)?;
        let mut st = tab
            .state
            .try_lock()
            .map_err(|_| error::SESSION_BUSY.err())?;
        if st.in_multi() {
            return Err(error::TX_OPEN.err());
        }
        if let Some((s, _)) = st.session.as_ref().filter(|(s, _)| !s.is_closed()) {
            let r = s
                .exec(&[b"SELECT".to_vec(), db.to_string().into_bytes()])
                .await;
            match r {
                Ok(Resp::Error { value }) => return Err(error::DB_EXEC_FAILED.cause(value)),
                Ok(_) => {}
                Err(e) => {
                    st.session = None;
                    if !e.connection_lost {
                        return Err(e.into());
                    }
                }
            }
        }
        st.db = db;
        Ok(())
    }

    /// 命令是否写入：内置列表，或服务器 `COMMAND INFO` 的 write 标记。
    async fn is_write(&self, conn_id: &str, args: &[Vec<u8>]) -> bool {
        if command::builtin_write(args) {
            return true;
        }
        let name = command::name(args).to_ascii_lowercase();
        let key = (conn_id.to_string(), name.clone());
        if let Some(w) = self.writes.lock().unwrap().get(&key) {
            return *w;
        }
        let Ok(db) = self.default_db(conn_id) else {
            return false;
        };
        let flags = self
            .with_db(conn_id, db, true, |s| {
                let name = name.clone();
                async move { Ok(s.command_flags(&name).await) }
            })
            .await
            .ok()
            .flatten();
        let Some(flags) = flags else {
            return false;
        };
        let w = flags.iter().any(|f| f.eq_ignore_ascii_case("write"));
        self.writes.lock().unwrap().insert(key, w);
        w
    }

    /// 在命令行标签上执行一条命令。
    pub async fn exec(&self, id: &str, text: &str) -> ApiResult<ExecResult> {
        let tab = self.tab(id)?;
        let args = split::parse_args(text.trim()).ok_or(error::KV_COMMAND_INVALID)?;
        if args.is_empty() {
            return Err(error::KV_COMMAND_INVALID.err());
        }
        if command::unsupported(&args) {
            return Err(error::KV_COMMAND_UNSUPPORTED.err());
        }
        if tab.read_only && self.is_write(&tab.conn_id, &args).await {
            return Err(error::READ_ONLY.err());
        }
        let script = command::is_script(&args);
        self.run(&tab, args, text.trim().to_string(), script).await
    }

    /// 在命令行标签上执行 Lua 脚本（`EVAL`）。只读连接在 Redis 7 以上用 `EVAL_RO`，更早的版本拒绝。
    pub async fn eval(
        &self,
        id: &str,
        script: &str,
        keys: &[Bytes],
        argv: &[Bytes],
    ) -> ApiResult<ExecResult> {
        let tab = self.tab(id)?;
        let name = if !tab.read_only {
            "EVAL"
        } else if self.opened(&tab.conn_id, |o| o.info.major >= 7)? {
            "EVAL_RO"
        } else {
            return Err(error::READ_ONLY.err());
        };
        let mut args = vec![
            name.as_bytes().to_vec(),
            script.as_bytes().to_vec(),
            keys.len().to_string().into_bytes(),
        ];
        args.extend(keys.iter().map(|k| k.0.clone()));
        args.extend(argv.iter().map(|a| a.0.clone()));
        let shown = args
            .iter()
            .map(|a| split::quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        self.run(&tab, args, shown, true).await
    }

    /// 执行一条命令并记入历史；shown 是记入历史的写法，script 表示停止时要先 `SCRIPT KILL`。
    async fn run(
        &self,
        tab: &KvTab,
        args: Vec<Vec<u8>>,
        shown: String,
        script: bool,
    ) -> ApiResult<ExecResult> {
        let mut st = tab
            .state
            .try_lock()
            .map_err(|_| error::SESSION_BUSY.err())?;
        let database = st.db;
        let (s, client_id) = st.session(&tab.opts).await?;
        let stop = Arc::new(Notify::new());
        *tab.running.lock().unwrap() = Some(Running {
            client_id: *client_id,
            stop: stop.clone(),
            script,
        });
        let begin = Instant::now();
        let r = tokio::select! {
            r = s.exec(&args) => Some(r),
            _ = stop.notified() => None,
        };
        *tab.running.lock().unwrap() = None;
        let elapsed_ms = begin.elapsed().as_millis() as u64;
        if let Some(h) = self.history.get()
            && !command::sensitive(&args)
        {
            h.add(HistoryEntry {
                at: chrono::Local::now(),
                conn_id: tab.conn_id.clone(),
                database: database.to_string(),
                sql: shown,
                elapsed_ms,
                ok: matches!(&r, Some(Ok(v)) if !matches!(v, Resp::Error { .. })),
            });
        }
        match r {
            None => {
                st.session = None;
                Err(error::KV_CANCELLED.err())
            }
            Some(Err(e)) => {
                if e.connection_lost {
                    st.session = None;
                }
                Err(e.into())
            }
            Some(Ok(value)) => {
                let status = |v: &str| matches!(&value, Resp::Status { value } if value == v);
                match command::name(&args).as_str() {
                    "MULTI" if status("OK") => {
                        st.multi = true;
                        st.queued_db = None;
                    }
                    "EXEC" | "DISCARD" if st.multi => {
                        let queued = st.queued_db.take();
                        st.multi = false;
                        if command::name(&args) == "EXEC"
                            && matches!(value, Resp::Array { .. })
                            && let Some(db) = queued
                        {
                            st.db = db;
                        }
                    }
                    _ => {
                        if let Some(db) = command::select_db(&args) {
                            if status("OK") {
                                st.db = db;
                            } else if st.multi && status("QUEUED") {
                                st.queued_db = Some(db);
                            }
                        }
                    }
                }
                Ok(ExecResult {
                    value,
                    elapsed_ms,
                    db: st.db,
                    multi: st.in_multi(),
                })
            }
        }
    }

    /// 命令行标签是否在事务中。执行中时返回 None。
    pub fn tab_multi(&self, id: &str) -> ApiResult<Option<bool>> {
        let tab = self.tab(id)?;
        Ok(tab.state.try_lock().ok().map(|st| st.in_multi()))
    }

    /// 停止命令行标签正在执行的命令：Lua 脚本从另一条连接 `SCRIPT KILL`（脚本已经写入数据时报错，不断开），
    /// 阻塞命令 `CLIENT UNBLOCK`，其他命令无法中断，断开这条连接（服务器上的命令会继续执行完）。
    pub async fn cancel(&self, id: &str) -> ApiResult<()> {
        let tab = self.tab(id)?;
        let Some(r) = tab.running.lock().unwrap().clone() else {
            return Ok(());
        };
        let db = self.default_db(&tab.conn_id)?;
        if r.script {
            let killed = self
                .with_db(
                    &tab.conn_id,
                    db,
                    false,
                    |s| async move { s.script_kill().await },
                )
                .await;
            match killed {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) if e.msg.text().contains("UNKILLABLE") => {
                    return Err(error::KV_SCRIPT_UNKILLABLE.err());
                }
                Err(_) => {}
            }
        }
        let mut unblocked = false;
        if let Some(client_id) = r.client_id {
            unblocked = self
                .with_db(&tab.conn_id, db, false, |s| async move {
                    s.unblock(client_id).await
                })
                .await
                .unwrap_or(false);
        }
        if !unblocked {
            r.stop.notify_one();
        }
        Ok(())
    }
}

impl KvTab {
    fn stop(&self) {
        if let Some(r) = self.running.lock().unwrap().as_ref() {
            r.stop.notify_one();
        }
    }
}

/// zset 的读取方式。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "by", rename_all = "camelCase")]
pub enum ZsetQuery {
    /// 按名次（分数从低到高，rev 时从高到低）。
    Rank { start: i64, stop: i64, rev: bool },
    /// 按分数范围。
    Score {
        min: String,
        max: String,
        rev: bool,
        offset: i64,
        count: i64,
    },
    /// 按成员搜索（ZSCAN MATCH）。
    Scan {
        cursor: String,
        pattern: String,
        count: u32,
    },
}

/// 只有一个数据库（Cluster）时总是列出它，不按“只显示指定的数据库”过滤。
fn filter_dbs(conn: &Connection, count: u32) -> Vec<String> {
    if count <= 1 {
        return vec!["0".into()];
    }
    (0..count)
        .map(|d| d.to_string())
        .filter(|d| conn.show_databases.is_empty() || conn.show_databases.contains(d))
        .collect()
}
