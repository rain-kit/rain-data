//! 搜索引擎连接（Elasticsearch、OpenSearch）：每个打开的连接一个 HTTP 客户端，
//! 缓存映射，管理文档分页用的 PIT，执行控制台请求并支持停止。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Local;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::conn::open_search;
use super::history::{History, HistoryEntry};
use super::pool::OpenInfo;
use crate::core::db::{ConnectOptions, DbError};
use crate::core::search::cat::{self, IndexList};
use crate::core::search::client::{DEFAULT_TIMEOUT, encode};
use crate::core::search::console;
use crate::core::search::mapping::{self, Mapping};
use crate::core::search::query::{self, Filter, Paging, SortKey};
use crate::core::search::{Body, SearchClient, SearchInfo};
use crate::error::{self, ApiError, ApiResult};
use crate::model::Connection;

mod transfer;

pub use transfer::{
    DocExportProgress, DocExportReq, DocExportResult, DocFormat, DocImportProgress, DocImportReq,
    DocImportResult,
};

/// 文档分页的 PIT 保留时间，每次翻页都会延长。
const PIT_KEEP_ALIVE: &str = "5m";
/// 不精确计数时最多数到这么多（track_total_hits）。
const TRACK_TOTAL: u64 = 10_000;
/// 控制台响应体的上限，超过时截断，可以另存为文件。
pub const CONSOLE_LIMIT: usize = 10 * 1024 * 1024;
/// 停止请求时找任务用的 X-Opaque-Id 前缀。
const OPAQUE_PREFIX: &str = "rain-data-";

/// 一个标签的连续翻页：条件不变时沿用同一个 PIT。
struct Browse {
    sig: String,
    pit: Option<String>,
    /// from + size 分页时的 index.max_result_window。
    window: Option<u64>,
}

struct Opened {
    conn: Connection,
    client: SearchClient,
    info: SearchInfo,
    next_ping: Option<Instant>,
    mappings: HashMap<String, Arc<Mapping>>,
    browses: HashMap<String, Browse>,
    /// 正在执行的控制台请求，键为请求 ID。
    running: HashMap<String, CancellationToken>,
}

#[derive(Default)]
pub struct SearchPool {
    opened: Mutex<HashMap<String, Opened>>,
    history: OnceLock<Arc<History>>,
}

fn next_ping(conn: &Connection) -> Option<Instant> {
    (conn.keepalive > 0).then(|| Instant::now() + Duration::from_secs(conn.keepalive.into()))
}

fn failed(e: DbError) -> ApiError {
    error::SEARCH_FAILED.cause(e.message)
}

/// 一页文档。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocsReq {
    /// 翻页的标识（文档标签的 ID），同一个标识条件不变时共用 PIT。
    pub browse: String,
    pub index: String,
    /// 手写的查询（Query DSL 的 query 部分），有它时不用 filter。
    #[serde(default)]
    pub query: Option<Value>,
    #[serde(default)]
    pub filter: Filter,
    #[serde(default)]
    pub sort: Vec<SortKey>,
    /// 只取这些字段的 _source，为空时取完整的。
    #[serde(default)]
    pub source: Vec<String>,
    pub size: u32,
    /// PIT 分页时：上一页最后一条的 sort 值，第一页为空。
    #[serde(default)]
    pub after: Option<Vec<Value>>,
    /// from + size 分页时的偏移。
    #[serde(default)]
    pub from: u64,
    /// 精确计数（track_total_hits: true）。
    #[serde(default)]
    pub exact: bool,
    /// 重新打开 PIT，看到最新的数据。
    #[serde(default)]
    pub fresh: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocSource {
    pub source: String,
    pub seq_no: Option<i64>,
    pub primary_term: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocsPage {
    pub hits: Vec<Value>,
    pub total: u64,
    /// 总数是精确的；否则表示至少这么多。
    pub exact: bool,
    pub took: u64,
    /// 查询失败的分片数，大于 0 时结果不完整。
    pub shards_failed: u64,
    pub shards_total: u64,
    /// 用 PIT 分页。
    pub pit: bool,
    /// PIT 分页时下一页的 search_after；没有更多时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Vec<Value>>,
    /// from + size 分页的上限（index.max_result_window）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// 等价的请求（不含 PIT），用于在控制台中打开。
    pub request: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 没有 `_shard_doc` 时 PIT 分页自己加了 `_id` 排序，服务器提示对 `_id` 加载 fielddata 已弃用。
    /// 这条提示不放进 warnings，由前端显示说明。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub id_sort: bool,
}

/// 服务器对 `_id` 排序的弃用提示。
const ID_FIELDDATA_WARNING: &str = "fielddata on the _id field";

/// 控制台的一个请求。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleCall {
    /// 请求 ID，停止时用。
    pub id: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub ndjson: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleResult {
    pub status: u16,
    pub elapsed_ms: u64,
    pub body: String,
    pub truncated: bool,
    pub size: u64,
    pub content_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn method(m: &str) -> ApiResult<Method> {
    Method::from_bytes(m.trim().to_ascii_uppercase().as_bytes())
        .map_err(|_| error::PARAM_INVALID.err())
}

fn body_of(call: &ConsoleCall) -> Body {
    match &call.body {
        None => Body::None,
        Some(b) if call.ndjson => Body::Ndjson(b.clone()),
        Some(b) => Body::Json(b.clone()),
    }
}

/// 改变索引结构的写请求（不是文档读写）之后，映射和对象树要刷新。
fn changes_indices(path: &str) -> bool {
    let p = path.split('?').next().unwrap_or_default();
    !p.split('/').any(|s| {
        matches!(
            s,
            "_doc" | "_create" | "_update" | "_bulk" | "_update_by_query" | "_delete_by_query"
        )
    })
}

impl SearchPool {
    pub fn set_history(&self, history: Arc<History>) {
        let _ = self.history.set(history);
    }

    pub async fn open(&self, conn: Connection, opts: ConnectOptions) -> ApiResult<OpenInfo> {
        let (client, info) = open_search(&opts, &conn).await?;
        info!(conn = %conn.name, version = %info.display(), "连接已打开");
        let open = OpenInfo {
            server_version: info.display(),
            databases: Vec::new(),
            database: String::new(),
            caps: conn.kind.caps(),
            kv: None,
            search: Some(info.clone()),
        };
        let old = self.opened.lock().unwrap().insert(
            conn.id.clone(),
            Opened {
                next_ping: next_ping(&conn),
                conn,
                client,
                info,
                mappings: HashMap::new(),
                browses: HashMap::new(),
                running: HashMap::new(),
            },
        );
        if let Some(o) = old {
            Self::release(o);
        }
        Ok(open)
    }

    /// 停止正在执行的请求，关闭 PIT。
    fn release(o: Opened) {
        for t in o.running.values() {
            t.cancel();
        }
        let pits: Vec<String> = o.browses.into_values().filter_map(|b| b.pit).collect();
        if pits.is_empty() {
            return;
        }
        let (client, info) = (o.client, o.info);
        tauri::async_runtime::spawn(async move {
            for id in pits {
                close_pit(&client, &info, &id).await;
            }
        });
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

    pub fn close(&self, conn_id: &str) {
        let o = self.opened.lock().unwrap().remove(conn_id);
        if let Some(o) = o {
            info!(conn = %o.conn.name, "连接已关闭");
            Self::release(o);
        }
    }

    pub fn close_all(&self) {
        let all: Vec<Opened> = self
            .opened
            .lock()
            .unwrap()
            .drain()
            .map(|(_, o)| o)
            .collect();
        for o in all {
            Self::release(o);
        }
    }

    /// 到了保活时间的连接各请求一次 `GET /`。
    pub fn keepalive(&self) {
        let now = Instant::now();
        let mut due = Vec::new();
        for o in self.opened.lock().unwrap().values_mut() {
            if o.next_ping.is_some_and(|t| t <= now) {
                o.next_ping = next_ping(&o.conn);
                due.push(o.client.clone());
            }
        }
        for c in due {
            tauri::async_runtime::spawn(async move {
                let _ = c.get::<Value>("/").await;
            });
        }
    }

    fn client(&self, conn_id: &str) -> ApiResult<(SearchClient, SearchInfo, Connection)> {
        let map = self.opened.lock().unwrap();
        let o = map.get(conn_id).ok_or(error::SESSION_NOT_FOUND)?;
        Ok((o.client.clone(), o.info.clone(), o.conn.clone()))
    }

    pub fn info(&self, conn_id: &str) -> ApiResult<SearchInfo> {
        Ok(self.client(conn_id)?.1)
    }

    /// 测量延迟（微秒）。
    pub async fn ping(&self, conn_id: &str) -> ApiResult<u64> {
        let (client, ..) = self.client(conn_id)?;
        let start = Instant::now();
        client.get::<Value>("/").await.map_err(failed)?;
        Ok(start.elapsed().as_micros() as u64)
    }

    pub async fn indices(&self, conn_id: &str) -> ApiResult<IndexList> {
        let (client, info, _) = self.client(conn_id)?;
        cat::list(&client, info.features.data_streams)
            .await
            .map_err(failed)
    }

    /// 索引（或别名、数据流、通配符）的映射。refresh 时不用缓存。
    pub async fn mapping(
        &self,
        conn_id: &str,
        index: &str,
        refresh: bool,
    ) -> ApiResult<Arc<Mapping>> {
        if !refresh
            && let Some(m) = self
                .opened
                .lock()
                .unwrap()
                .get(conn_id)
                .and_then(|o| o.mappings.get(index).cloned())
        {
            return Ok(m);
        }
        let (client, ..) = self.client(conn_id)?;
        let v: Value = client
            .get(&format!("/{}/_mapping", encode(index)))
            .await
            .map_err(failed)?;
        let m = Arc::new(mapping::parse(&v));
        if let Some(o) = self.opened.lock().unwrap().get_mut(conn_id) {
            o.mappings.insert(index.to_string(), m.clone());
        }
        Ok(m)
    }

    fn invalidate(&self, conn_id: &str) {
        if let Some(o) = self.opened.lock().unwrap().get_mut(conn_id) {
            o.mappings.clear();
        }
    }

    /// 打开 PIT。
    async fn open_pit(client: &SearchClient, info: &SearchInfo, index: &str) -> ApiResult<String> {
        let v: Value = client
            .call(
                Method::POST,
                &info.pit_open_path(&encode(index), PIT_KEEP_ALIVE),
                Body::None,
            )
            .await
            .map_err(failed)?;
        info.pit_id(&v)
            .ok_or_else(|| error::SEARCH_FAILED.cause("no PIT id in response"))
    }

    /// 读 index.max_result_window，多个索引时取最小的。
    async fn max_window(client: &SearchClient, index: &str) -> u64 {
        let path = format!(
            "/{}/_settings/index.max_result_window?include_defaults=true&flat_settings=true",
            encode(index)
        );
        let Ok(v) = client.get::<Value>(&path).await else {
            return 10_000;
        };
        v.as_object()
            .into_iter()
            .flat_map(|o| o.values())
            .filter_map(|i| {
                let s = &i["settings"]["index.max_result_window"];
                let d = &i["defaults"]["index.max_result_window"];
                let v = if s.is_null() { d } else { s };
                v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64())
            })
            .min()
            .unwrap_or(10_000)
    }

    /// 这个标签当前的 PIT：条件变了或要求刷新时关掉旧的再打开新的。返回 (PIT, 新打开的)。
    async fn browse_pit(
        &self,
        conn_id: &str,
        req: &DocsReq,
        sig: &str,
        client: &SearchClient,
        info: &SearchInfo,
    ) -> ApiResult<String> {
        let old = {
            let map = self.opened.lock().unwrap();
            map.get(conn_id)
                .and_then(|o| o.browses.get(&req.browse))
                .map(|b| (b.sig.clone(), b.pit.clone()))
        };
        if let Some((old_sig, Some(pit))) = &old
            && old_sig == sig
            && !req.fresh
        {
            return Ok(pit.clone());
        }
        if let Some((_, Some(pit))) = old {
            let (c, i) = (client.clone(), info.clone());
            tauri::async_runtime::spawn(async move { close_pit(&c, &i, &pit).await });
        }
        let pit = Self::open_pit(client, info, &req.index).await?;
        self.set_browse(conn_id, &req.browse, sig, Some(pit.clone()), None);
        Ok(pit)
    }

    fn set_browse(
        &self,
        conn_id: &str,
        browse: &str,
        sig: &str,
        pit: Option<String>,
        window: Option<u64>,
    ) {
        if let Some(o) = self.opened.lock().unwrap().get_mut(conn_id) {
            o.browses.insert(
                browse.to_string(),
                Browse {
                    sig: sig.to_string(),
                    pit,
                    window,
                },
            );
        }
    }

    /// 读一页文档：有 PIT 时用 PIT + search_after，否则用 from + size。
    pub async fn docs(&self, conn_id: &str, req: DocsReq) -> ApiResult<DocsPage> {
        let (client, info, _) = self.client(conn_id)?;
        let query = req.query.clone().unwrap_or_else(|| req.filter.to_query());
        let scored = req.query.is_some() || req.filter.scored();
        let source = (!req.source.is_empty()).then_some(req.source.as_slice());
        let track = (!req.exact).then_some(TRACK_TOTAL);
        let sig = json!([req.index, query, req.sort, req.source]).to_string();
        let size = req.size.clamp(1, 10_000);
        let request = query::page_body(
            Some(&query),
            &req.sort,
            scored,
            source,
            size,
            &Paging::From(0),
            track,
        );
        let mut request = request;
        if let Some(o) = request.as_object_mut() {
            o.remove("from");
            o.remove("seq_no_primary_term");
            o.remove("version");
        }
        if !info.features.pit {
            let window = {
                let cached = self
                    .opened
                    .lock()
                    .unwrap()
                    .get(conn_id)
                    .and_then(|o| o.browses.get(&req.browse))
                    .filter(|b| b.sig == sig)
                    .and_then(|b| b.window);
                match cached {
                    Some(w) => w,
                    None => {
                        let w = Self::max_window(&client, &req.index).await;
                        self.set_browse(conn_id, &req.browse, &sig, None, Some(w));
                        w
                    }
                }
            };
            if req.from >= window {
                return Err(error::SEARCH_WINDOW.err());
            }
            let size = size.min((window - req.from) as u32);
            let body = query::page_body(
                Some(&query),
                &req.sort,
                scored,
                source,
                size,
                &Paging::From(req.from),
                track,
            );
            let r = client
                .send(
                    Method::POST,
                    &format!("/{}/_search", encode(&req.index)),
                    Body::json(&body),
                    None,
                    Some(DEFAULT_TIMEOUT),
                    None,
                )
                .await
                .map_err(failed)?;
            if !r.ok() {
                return Err(failed(r.error()));
            }
            let v: Value = r.json().map_err(failed)?;
            let (total, exact) = query::total(&v);
            return Ok(DocsPage {
                hits: v["hits"]["hits"].as_array().cloned().unwrap_or_default(),
                total,
                exact,
                took: v["took"].as_u64().unwrap_or(0),
                shards_failed: v["_shards"]["failed"].as_u64().unwrap_or(0),
                shards_total: v["_shards"]["total"].as_u64().unwrap_or(0),
                pit: false,
                next: None,
                window: Some(window),
                request,
                warnings: r.warnings,
                id_sort: false,
            });
        }
        let mut retried = false;
        let mut fresh = req.fresh;
        loop {
            let pit = self
                .browse_pit(
                    conn_id,
                    &DocsReq {
                        fresh,
                        ..req.clone()
                    },
                    &sig,
                    &client,
                    &info,
                )
                .await?;
            let paging = Paging::Pit {
                id: pit,
                keep_alive: PIT_KEEP_ALIVE.into(),
                shard_doc: info.features.shard_doc,
                after: req.after.clone(),
            };
            let body = query::page_body(
                Some(&query),
                &req.sort,
                scored,
                source,
                size,
                &paging,
                track,
            );
            let r = client
                .send(
                    Method::POST,
                    "/_search",
                    Body::json(&body),
                    None,
                    Some(DEFAULT_TIMEOUT),
                    None,
                )
                .await
                .map_err(failed)?;
            if !r.ok() {
                // PIT 过期（标签放了很久）时重新打开一次。
                let expired = r
                    .error_type()
                    .is_some_and(|t| t.contains("search_context_missing"))
                    || r.text().contains("No search context found");
                if expired && !retried {
                    retried = true;
                    fresh = true;
                    continue;
                }
                return Err(failed(r.error()));
            }
            let v: Value = r.json().map_err(failed)?;
            let new_pit = v["pit_id"].as_str().map(str::to_string);
            if let Some(p) = new_pit
                && let Some(b) = self
                    .opened
                    .lock()
                    .unwrap()
                    .get_mut(conn_id)
                    .and_then(|o| o.browses.get_mut(&req.browse))
            {
                b.pit = Some(p);
            }
            let hits = v["hits"]["hits"].as_array().cloned().unwrap_or_default();
            let next = (hits.len() as u32 >= size)
                .then(|| hits.last().and_then(|h| h["sort"].as_array().cloned()))
                .flatten();
            let (total, exact) = query::total(&v);
            let added_id = !info.features.shard_doc && !req.sort.iter().any(|k| k.field == "_id");
            let (id_warnings, warnings): (Vec<_>, Vec<_>) = r
                .warnings
                .into_iter()
                .partition(|w| added_id && w.contains(ID_FIELDDATA_WARNING));
            return Ok(DocsPage {
                hits,
                total,
                exact,
                took: v["took"].as_u64().unwrap_or(0),
                shards_failed: v["_shards"]["failed"].as_u64().unwrap_or(0),
                shards_total: v["_shards"]["total"].as_u64().unwrap_or(0),
                pit: true,
                next,
                window: None,
                request,
                warnings,
                id_sort: !id_warnings.is_empty(),
            });
        }
    }

    /// 文档标签关闭时释放它的 PIT。
    pub fn docs_close(&self, conn_id: &str, browse: &str) {
        let found = {
            let mut map = self.opened.lock().unwrap();
            map.get_mut(conn_id).and_then(|o| {
                let b = o.browses.remove(browse)?;
                Some((o.client.clone(), o.info.clone(), b.pit?))
            })
        };
        if let Some((client, info, pit)) = found {
            tauri::async_runtime::spawn(async move { close_pit(&client, &info, &pit).await });
        }
    }

    /// 精确的文档数。
    pub async fn count(
        &self,
        conn_id: &str,
        index: &str,
        query: Option<Value>,
        filter: Filter,
    ) -> ApiResult<u64> {
        let (client, ..) = self.client(conn_id)?;
        let q = query.unwrap_or_else(|| filter.to_query());
        let v: Value = client
            .call(
                Method::POST,
                &format!("/{}/_count", encode(index)),
                Body::json(&json!({ "query": q })),
            )
            .await
            .map_err(failed)?;
        Ok(v["count"].as_u64().unwrap_or(0))
    }

    /// 执行控制台的一个请求。状态码不是 2xx 时也返回结果；只读连接只能执行只读请求。
    pub async fn request(&self, conn_id: &str, call: ConsoleCall) -> ApiResult<ConsoleResult> {
        let (client, _, conn) = self.client(conn_id)?;
        let read = console::is_read(&call.method, &call.path);
        if conn.read_only && !read {
            return Err(error::READ_ONLY.err());
        }
        let m = method(&call.method)?;
        let token = CancellationToken::new();
        if let Some(o) = self.opened.lock().unwrap().get_mut(conn_id) {
            o.running.insert(call.id.clone(), token.clone());
        }
        let opaque = format!("{OPAQUE_PREFIX}{}", call.id);
        let start = Instant::now();
        let send = client.send(
            m,
            &call.path,
            body_of(&call),
            Some(&opaque),
            None,
            Some(CONSOLE_LIMIT),
        );
        let r = tokio::select! {
            r = send => Some(r),
            _ = token.cancelled() => None,
        };
        if let Some(o) = self.opened.lock().unwrap().get_mut(conn_id) {
            o.running.remove(&call.id);
        }
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let r = match r {
            Some(r) => r,
            None => {
                // 断开连接后搜索会自动取消（7.4 起），其他任务（如 _update_by_query）要按 X-Opaque-Id 取消。
                tauri::async_runtime::spawn(async move { cancel_tasks(&client, &opaque).await });
                return Err(error::SEARCH_CANCELLED.err());
            }
        };
        self.record(conn_id, &call, elapsed_ms, r.as_ref().is_ok_and(|r| r.ok()));
        let r = r.map_err(failed)?;
        if !read && r.ok() && changes_indices(&call.path) {
            self.invalidate(conn_id);
        }
        Ok(ConsoleResult {
            status: r.status,
            elapsed_ms,
            body: r.text(),
            truncated: r.truncated,
            size: r.size,
            content_type: r.content_type,
            warnings: r.warnings,
        })
    }

    fn record(&self, conn_id: &str, call: &ConsoleCall, elapsed_ms: u64, ok: bool) {
        let Some(h) = self.history.get() else { return };
        let mut text = format!("{} {}", call.method.to_ascii_uppercase(), call.path);
        if let Some(b) = &call.body {
            text.push('\n');
            text.push_str(b.trim_end());
        }
        h.add(HistoryEntry {
            at: Local::now(),
            conn_id: conn_id.to_string(),
            database: String::new(),
            sql: text,
            elapsed_ms,
            ok,
        });
    }

    /// 停止控制台请求。
    pub fn cancel(&self, conn_id: &str, id: &str) {
        if let Some(t) = self
            .opened
            .lock()
            .unwrap()
            .get(conn_id)
            .and_then(|o| o.running.get(id).cloned())
        {
            t.cancel();
        }
    }

    /// 重新执行一个只读请求，把完整的响应写进文件（响应太大被截断时用）。
    pub async fn save_response(
        &self,
        conn_id: &str,
        call: ConsoleCall,
        path: &str,
    ) -> ApiResult<u64> {
        let (client, ..) = self.client(conn_id)?;
        if !console::is_read(&call.method, &call.path) {
            return Err(error::READ_ONLY.err());
        }
        let mut f = tokio::fs::File::create(path)
            .await
            .map_err(|e| error::FILE_IO.cause(e))?;
        client
            .download(method(&call.method)?, &call.path, body_of(&call), &mut f)
            .await
            .map_err(failed)
    }

    /// 只读请求：返回解析后的 JSON，用于服务器监控等。
    pub async fn get(&self, conn_id: &str, path: &str) -> ApiResult<Value> {
        let (client, ..) = self.client(conn_id)?;
        client.get(path).await.map_err(failed)
    }

    /// 一篇文档的 `_source` 原文和版本。经过 JSON 数字转换会改掉很大的整数，编辑时用原文。
    pub async fn doc_source(&self, conn_id: &str, path: &str) -> ApiResult<DocSource> {
        #[derive(Deserialize)]
        struct Doc {
            #[serde(rename = "_source")]
            source: Option<Box<serde_json::value::RawValue>>,
            #[serde(rename = "_seq_no")]
            seq_no: Option<i64>,
            #[serde(rename = "_primary_term")]
            primary_term: Option<i64>,
        }
        let (client, ..) = self.client(conn_id)?;
        let d: Doc = client.get(path).await.map_err(failed)?;
        Ok(DocSource {
            source: d
                .source
                .map_or_else(|| "{}".into(), |s| s.get().to_string()),
            seq_no: d.seq_no,
            primary_term: d.primary_term,
        })
    }

    /// 同 [`Self::exec`]，请求体是 JSON 原文，原样发送。
    pub async fn exec_text(
        &self,
        conn_id: &str,
        method_name: &str,
        path: &str,
        text: String,
    ) -> ApiResult<Value> {
        self.send(conn_id, method_name, path, Body::Json(text))
            .await
    }

    /// 写入请求（文档、索引、别名的修改）。只读连接拒绝；版本冲突时返回 SEARCH_CONFLICT。
    pub async fn exec(
        &self,
        conn_id: &str,
        method_name: &str,
        path: &str,
        body: Option<Value>,
    ) -> ApiResult<Value> {
        let body = match body {
            None => Body::None,
            Some(Value::String(s)) if console::is_ndjson(path) => Body::Ndjson(s),
            Some(v) => Body::json(&v),
        };
        self.send(conn_id, method_name, path, body).await
    }

    async fn send(
        &self,
        conn_id: &str,
        method_name: &str,
        path: &str,
        body: Body,
    ) -> ApiResult<Value> {
        let (client, _, conn) = self.client(conn_id)?;
        if conn.read_only && !console::is_read(method_name, path) {
            return Err(error::READ_ONLY.err());
        }
        let r = client
            .send(method(method_name)?, path, body, None, None, None)
            .await
            .map_err(failed)?;
        if r.status == 409 {
            return Err(error::SEARCH_CONFLICT.cause(r.error().message));
        }
        if !r.ok() {
            return Err(failed(r.error()));
        }
        if changes_indices(path) {
            self.invalidate(conn_id);
        }
        if r.body.is_empty() {
            return Ok(Value::Null);
        }
        Ok(r.json().unwrap_or(Value::Null))
    }

    /// 取消任务（服务器监控的任务页），只读连接也可以。
    pub async fn cancel_task(&self, conn_id: &str, task_id: &str) -> ApiResult<()> {
        let (client, ..) = self.client(conn_id)?;
        client
            .call::<Value>(
                Method::POST,
                &format!("/_tasks/{}/_cancel", encode(task_id)),
                Body::None,
            )
            .await
            .map_err(failed)?;
        Ok(())
    }
}

async fn close_pit(client: &SearchClient, info: &SearchInfo, id: &str) {
    let (path, body) = info.pit_close(id);
    if let Err(e) = client
        .call::<Value>(Method::DELETE, path, Body::json(&body))
        .await
    {
        warn!(err = %e, "关闭 PIT 失败");
    }
}

/// 按 X-Opaque-Id 找到还在执行的任务并取消。
async fn cancel_tasks(client: &SearchClient, opaque: &str) {
    let Ok(v) = client
        .get::<Value>("/_tasks?detailed=true&group_by=none")
        .await
    else {
        return;
    };
    let tasks = v["tasks"].as_array().cloned().unwrap_or_default();
    for t in tasks {
        let mine = t["headers"]["X-Opaque-Id"].as_str() == Some(opaque);
        let top = t["parent_task_id"].is_null();
        if !(mine && top && t["cancellable"].as_bool().unwrap_or(false)) {
            continue;
        }
        let id = format!("{}:{}", t["node"].as_str().unwrap_or_default(), t["id"]);
        if let Err(e) = client
            .call::<Value>(Method::POST, &format!("/_tasks/{id}/_cancel"), Body::None)
            .await
        {
            warn!(task = %id, err = %e, "取消任务失败");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_changing_paths() {
        assert!(changes_indices("/logs/_mapping"));
        assert!(changes_indices("/logs"));
        assert!(changes_indices("/_aliases"));
        assert!(!changes_indices("/logs/_doc/1?refresh=true"));
        assert!(!changes_indices("/_bulk"));
        assert!(!changes_indices("/logs/_update/1"));
    }
}
