//! 文档的导出和导入：后台任务，进度经 Channel 推送，用 task_cancel 停止。
//! 导出按批读取（有 PIT 时用 PIT + search_after，否则用 scroll），边读边写临时文件，完成后改名；
//! 导入在单独的线程里读文件，经有界通道交给发送 `_bulk` 的任务，文件再大也只占用少量内存。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::{PIT_KEEP_ALIVE, SearchPool, close_pit, failed};
use crate::core::db::{Cell, Column, DbKind};
use crate::core::export::{self, ExportError, SqlTarget, Writer};
use crate::core::import::{self, ReadError, Row, RowSink, SourceOptions};
use crate::core::search::bulk::{self, Action, Batch, Doc, Failure};
use crate::core::search::client::encode;
use crate::core::search::query::{self, Filter, Paging, SortKey};
use crate::core::search::{Body, SearchClient, SearchInfo};
use crate::error::{self, ApiError, ApiResult};
use crate::service::export::part_path;
use crate::service::sqlfile::MAX_LOG;
use crate::service::task::{TaskCtl, Throttle};

/// 导出时每批读取的文档数。
const EXPORT_BATCH: u32 = 1000;
const SCROLL_KEEP_ALIVE: &str = "2m";
/// 导入时一个 `_bulk` 请求默认的文档数和最多的字节数。
const BULK_DOCS: usize = 1000;
const BULK_BYTES: usize = 5 << 20;
const BULK_TIMEOUT: Duration = Duration::from_secs(300);
/// 服务器忙（429）时最多重试的次数。
const BULK_RETRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocFormat {
    Ndjson,
    Json,
    Csv,
    Xlsx,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocExportReq {
    pub index: String,
    /// 手写的查询（Query DSL 的 query 部分），有它时不用 filter。
    #[serde(default)]
    pub query: Option<Value>,
    #[serde(default)]
    pub filter: Filter,
    #[serde(default)]
    pub sort: Vec<SortKey>,
    /// 要导出的字段（可以是点号路径）；为空时导出完整的 _source，CSV、Excel 的列取第一批文档的顶层字段。
    #[serde(default)]
    pub fields: Vec<String>,
    /// 带上文档 ID（`_id`）。
    #[serde(default)]
    pub with_id: bool,
    pub format: DocFormat,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocExportProgress {
    pub docs: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocExportResult {
    pub docs: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocImportReq {
    /// 写入的索引，不存在时由服务器按自动创建的规则处理。
    pub index: String,
    pub path: String,
    pub source: SourceOptions,
    #[serde(default)]
    pub action: Action,
    /// 每个 `_bulk` 请求的文档数，为 0 时用默认值。
    #[serde(default)]
    pub batch_size: usize,
    /// CSV、Excel：数字和 true / false 写成对应的类型，否则都是字符串。
    #[serde(default)]
    pub infer: bool,
    /// 有一条失败就停止；否则跳过失败的继续导入。
    #[serde(default)]
    pub stop_on_error: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocImportProgress {
    /// 已读取的条数。
    pub read: u64,
    pub ok: u64,
    pub failed: u64,
    /// 文件读取进度（CSV、JSON 按字节，Excel 按行）。
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocImportResult {
    pub read: u64,
    pub ok: u64,
    pub failed: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    /// 出错停止。
    pub halted: bool,
    /// 失败的条目，最多 MAX_LOG 条。
    pub errors: Vec<Failure>,
    /// 文件没有读完就出错了，前面读到的已经写入。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_error: Option<ApiError>,
}

fn convert(e: ExportError) -> ApiError {
    match e {
        ExportError::TooManyRows => error::EXPORT_TOO_MANY_ROWS.err(),
        e => error::FILE_IO.cause(e),
    }
}

/// 写导出文件：JSON、NDJSON 直接写；CSV、Excel 交给 core::export。
struct DocWriter {
    text: Option<BufWriter<File>>,
    table: Option<Box<dyn Writer>>,
    json: bool,
    /// JSON 数组还没有写过元素。
    first: bool,
    with_id: bool,
    columns: Vec<String>,
    started: bool,
}

impl DocWriter {
    fn create(path: &Path, req: &DocExportReq, kind: DbKind) -> Result<Self, ExportError> {
        let (text, table) = match req.format {
            DocFormat::Ndjson | DocFormat::Json => (
                Some(BufWriter::with_capacity(1 << 16, File::create(path)?)),
                None,
            ),
            DocFormat::Csv | DocFormat::Xlsx => {
                let opts = export::Options {
                    format: if req.format == DocFormat::Csv {
                        export::Format::Csv
                    } else {
                        export::Format::Xlsx
                    },
                    header: true,
                    bom: true,
                    delimiter: ',',
                    encoding: String::new(),
                    null_text: String::new(),
                    date_format: String::new(),
                };
                let target = SqlTarget {
                    kind,
                    table: String::new(),
                    backslash_escapes: false,
                };
                (None, Some(export::create(path, &opts, target)?))
            }
        };
        Ok(DocWriter {
            text,
            table,
            json: req.format == DocFormat::Json,
            first: true,
            with_id: req.with_id,
            columns: req.fields.clone(),
            started: false,
        })
    }

    /// CSV、Excel 写列名：没有指定字段时取这一批文档里出现的顶层字段。
    fn start(&mut self, hits: &[Value]) -> Result<(), ExportError> {
        self.started = true;
        let Some(w) = &mut self.table else {
            return Ok(());
        };
        if self.columns.is_empty() {
            for h in hits {
                for k in h["_source"].as_object().into_iter().flat_map(|o| o.keys()) {
                    if !self.columns.contains(k) {
                        self.columns.push(k.clone());
                    }
                }
            }
        }
        let names = self
            .with_id
            .then_some("_id")
            .into_iter()
            .chain(self.columns.iter().map(String::as_str));
        let columns: Vec<Column> = names
            .map(|name| Column {
                name: name.to_string(),
                type_name: String::new(),
                numeric: false,
                source: None,
            })
            .collect();
        w.columns(&columns)
    }

    fn write(&mut self, hits: &[Value]) -> Result<(), ExportError> {
        if !self.started {
            self.start(hits)?;
        }
        if let Some(w) = &mut self.text {
            let mut s = String::new();
            for h in hits {
                if self.json {
                    s.push_str(if self.first { "[\n  " } else { ",\n  " });
                    self.first = false;
                }
                s.push_str(&bulk::export_object(h, self.with_id).to_string());
                if !self.json {
                    s.push('\n');
                }
            }
            return Ok(w.write_all(s.as_bytes())?);
        }
        let Some(w) = &mut self.table else {
            return Ok(());
        };
        let cell = |v: Option<&Value>| match bulk::export_cell(v) {
            Some(s) => Cell::Text(s),
            None => Cell::Null,
        };
        let rows: Vec<Vec<Cell>> = hits
            .iter()
            .map(|h| {
                let mut r = Vec::with_capacity(self.columns.len() + 1);
                if self.with_id {
                    r.push(cell(h.get("_id")));
                }
                for c in &self.columns {
                    r.push(cell(bulk::field_value(&h["_source"], c).as_ref()));
                }
                r
            })
            .collect();
        w.rows(&rows)
    }

    fn finish(mut self) -> Result<(), ExportError> {
        if !self.started {
            self.start(&[])?;
        }
        if let Some(mut w) = self.text.take() {
            if self.json {
                w.write_all(if self.first { b"[]\n" } else { b"\n]\n" })?;
            }
            w.flush()?;
        }
        if let Some(w) = self.table.take() {
            w.finish()?;
        }
        Ok(())
    }
}

/// 导出时的分批读取：有 PIT 时用 PIT + search_after，否则用 scroll。
struct Cursor<'a> {
    client: &'a SearchClient,
    info: &'a SearchInfo,
    req: &'a DocExportReq,
    query: Value,
    scored: bool,
    pit: Option<String>,
    after: Option<Vec<Value>>,
    scroll: Option<String>,
    done: bool,
}

impl Cursor<'_> {
    fn body(&self, paging: &Paging) -> Value {
        let source = (!self.req.fields.is_empty()).then_some(self.req.fields.as_slice());
        let mut body = query::page_body(
            Some(&self.query),
            &self.req.sort,
            self.scored,
            source,
            EXPORT_BATCH,
            paging,
            None,
        );
        if let Some(o) = body.as_object_mut() {
            o.remove("from");
            o.remove("seq_no_primary_term");
            o.remove("version");
            if self.pit.is_none() && self.req.sort.is_empty() && !self.scored {
                o.insert("sort".into(), json!(["_doc"]));
            }
        }
        body
    }

    async fn post(&self, path: &str, body: &Value) -> ApiResult<Value> {
        self.client
            .call(Method::POST, path, Body::json(body))
            .await
            .map_err(failed)
    }

    /// 下一批文档，第一批同时返回总数。
    async fn next(&mut self) -> ApiResult<(Vec<Value>, Option<u64>)> {
        let first = self.after.is_none() && self.scroll.is_none();
        let v = if let Some(pit) = &self.pit {
            let paging = Paging::Pit {
                id: pit.clone(),
                keep_alive: PIT_KEEP_ALIVE.into(),
                shard_doc: self.info.features.shard_doc,
                after: self.after.take(),
            };
            let v = self.post("/_search", &self.body(&paging)).await?;
            if let Some(p) = v["pit_id"].as_str() {
                self.pit = Some(p.to_string());
            }
            v
        } else if let Some(id) = &self.scroll {
            let body = json!({ "scroll": SCROLL_KEEP_ALIVE, "scroll_id": id });
            self.post("/_search/scroll", &body).await?
        } else {
            let path = format!(
                "/{}/_search?scroll={SCROLL_KEEP_ALIVE}",
                encode(&self.req.index)
            );
            self.post(&path, &self.body(&Paging::From(0))).await?
        };
        if let Some(id) = v["_scroll_id"].as_str() {
            self.scroll = Some(id.to_string());
        }
        // 部分分片失败时返回的文档不全，不能当成导出成功。
        let shards = &v["_shards"];
        if let Some(n) = shards["failed"].as_u64().filter(|&n| n > 0) {
            let reason = shards["failures"][0]["reason"]["reason"]
                .as_str()
                .unwrap_or("unknown");
            return Err(error::SEARCH_FAILED.cause(format!(
                "{n} of {} shards failed: {reason}",
                shards["total"]
            )));
        }
        let hits = v["hits"]["hits"].as_array().cloned().unwrap_or_default();
        if self.pit.is_some() {
            self.done = hits.len() < EXPORT_BATCH as usize;
            self.after = hits.last().and_then(|h| h["sort"].as_array().cloned());
            if self.after.is_none() {
                self.done = true;
            }
        } else {
            self.done = hits.is_empty();
        }
        Ok((hits, first.then(|| query::total(&v).0)))
    }

    async fn close(self) {
        if let Some(pit) = &self.pit {
            close_pit(self.client, self.info, pit).await;
        }
        if let Some(id) = &self.scroll
            && let Err(e) = self
                .client
                .call::<Value>(
                    Method::DELETE,
                    "/_search/scroll",
                    Body::json(&json!({ "scroll_id": [id] })),
                )
                .await
        {
            warn!(err = %e, "清除 scroll 失败");
        }
    }
}

/// 读取线程交给发送任务的一条：文档（或读不出来的原因）和文件读取进度。
struct Item {
    doc: Result<Doc, String>,
    done: u64,
    total: u64,
}

struct RowDocs {
    tx: mpsc::Sender<Item>,
    infer: bool,
}

impl RowSink for RowDocs {
    fn row(&mut self, columns: &[String], row: Row, done: u64, total: u64) -> bool {
        let doc = Ok(bulk::doc_of_row(columns, row, self.infer));
        self.tx.blocking_send(Item { doc, done, total }).is_ok()
    }
}

fn read_docs(
    path: &Path,
    source: &SourceOptions,
    infer: bool,
    tx: mpsc::Sender<Item>,
) -> Result<(), ReadError> {
    if source.format == import::Format::Json {
        return import::read_json_values(path, &mut |v, done, total| {
            let doc = bulk::doc_of_json(v);
            Ok(tx.blocking_send(Item { doc, done, total }).is_ok())
        });
    }
    import::read(path, source, &mut RowDocs { tx, infer })
}

/// 拼 `_bulk` 请求并发送，统计结果。
struct Bulk<'a> {
    client: &'a SearchClient,
    path: String,
    batch: Batch,
    /// 这一批每条在文件里的序号。
    items: Vec<u64>,
    stop_on_error: bool,
    p: DocImportProgress,
    errors: Vec<Failure>,
    halted: bool,
}

impl Bulk<'_> {
    fn fail(&mut self, f: Failure) {
        self.p.failed += 1;
        if self.stop_on_error {
            self.halted = true;
        }
        if self.errors.len() < MAX_LOG {
            self.errors.push(f);
        }
    }

    /// 整个请求失败（认证、网络、索引只读等），后面的请求多半也会失败，直接停止。
    fn fail_all(&mut self, items: &[u64], reason: String) {
        self.p.failed += items.len() as u64;
        if self.errors.len() < MAX_LOG {
            self.errors.push(Failure {
                item: items.first().copied().unwrap_or_default(),
                id: None,
                reason,
            });
        }
        self.halted = true;
    }

    async fn flush(&mut self) {
        if self.batch.is_empty() || self.halted {
            return;
        }
        let (body, _) = self.batch.take();
        let items = std::mem::take(&mut self.items);
        let mut tries = 0;
        let r = loop {
            let r = self
                .client
                .send(
                    Method::POST,
                    &self.path,
                    Body::Ndjson(body.clone()),
                    None,
                    Some(BULK_TIMEOUT),
                    None,
                )
                .await;
            match r {
                Ok(r) if r.status == 429 && tries < BULK_RETRIES => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_secs(1 << tries)).await;
                }
                r => break r,
            }
        };
        match r {
            Ok(r) if r.ok() => match r.json::<Value>() {
                Ok(v) => {
                    let (ok, failures) = bulk::parse_response(&v, &items);
                    self.p.ok += ok;
                    for f in failures {
                        self.fail(f);
                    }
                }
                Err(e) => self.fail_all(&items, e.message),
            },
            Ok(r) => self.fail_all(&items, r.error().message),
            Err(e) => self.fail_all(&items, e.message),
        }
    }
}

impl SearchPool {
    /// 导出索引里符合条件的文档。
    pub async fn export_docs(
        &self,
        conn_id: &str,
        ctl: &TaskCtl,
        req: &DocExportReq,
        progress: Channel<DocExportProgress>,
    ) -> ApiResult<DocExportResult> {
        let (client, info, _) = self.client(conn_id)?;
        let started = Instant::now();
        let path = PathBuf::from(&req.path);
        let part = part_path(&path);
        let mut out = DocWriter::create(&part, req, info.distribution.kind()).map_err(convert)?;
        let pit = if info.features.pit {
            match Self::open_pit(&client, &info, &req.index).await {
                Ok(p) => Some(p),
                Err(e) => {
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    return Err(e);
                }
            }
        } else {
            None
        };
        let mut cursor = Cursor {
            client: &client,
            info: &info,
            req,
            query: req.query.clone().unwrap_or_else(|| req.filter.to_query()),
            scored: req.query.is_some() || req.filter.scored(),
            pit,
            after: None,
            scroll: None,
            done: false,
        };
        let mut p = DocExportProgress::default();
        let mut throttle = Throttle::default();
        let r: ApiResult<()> = async {
            while !ctl.stopped() {
                let (hits, total) = cursor.next().await?;
                if let Some(t) = total {
                    p.total = t;
                }
                out.write(&hits).map_err(convert)?;
                p.docs += hits.len() as u64;
                if throttle.ready() {
                    let _ = progress.send(p.clone());
                }
                if cursor.done {
                    break;
                }
            }
            Ok(())
        }
        .await;
        cursor.close().await;
        let cancelled = ctl.stopped();
        let finish = match r {
            Ok(()) if !cancelled => {
                let (part, path) = (part.clone(), path.clone());
                tauri::async_runtime::spawn_blocking(move || -> ApiResult<()> {
                    out.finish().map_err(convert)?;
                    std::fs::rename(&part, &path).map_err(|e| error::FILE_IO.cause(e))
                })
                .await
                .map_err(|e| error::SERVICE_ERROR.cause(e))?
            }
            r => {
                drop(out);
                r
            }
        };
        if (finish.is_err() || cancelled)
            && let Err(e) = std::fs::remove_file(&part)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(error = %e, "删除临时文件失败");
        }
        finish?;
        let _ = progress.send(p.clone());
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(docs = p.docs, elapsed_ms, cancelled, format = ?req.format, "导出文档结束");
        Ok(DocExportResult {
            docs: p.docs,
            elapsed_ms,
            cancelled,
        })
    }

    /// 从 NDJSON、JSON、CSV、Excel 文件导入文档，用 `_bulk` 分批写入，结束后刷新索引。
    pub async fn import_docs(
        &self,
        conn_id: &str,
        ctl: &TaskCtl,
        req: &DocImportReq,
        progress: Channel<DocImportProgress>,
    ) -> ApiResult<DocImportResult> {
        let (client, _, conn) = self.client(conn_id)?;
        if conn.read_only {
            return Err(error::READ_ONLY.err());
        }
        let index = req.index.trim();
        if index.is_empty() {
            return Err(error::PARAM_INVALID.err());
        }
        let started = Instant::now();
        let size = if req.batch_size == 0 {
            BULK_DOCS
        } else {
            req.batch_size.min(10_000)
        };
        let mut im = Bulk {
            client: &client,
            path: format!("/{}/_bulk", encode(index)),
            batch: Batch::new(req.action, size, BULK_BYTES),
            items: Vec::new(),
            stop_on_error: req.stop_on_error,
            p: DocImportProgress::default(),
            errors: Vec::new(),
            halted: false,
        };
        let (tx, mut rx) = mpsc::channel::<Item>(size.max(256) * 2);
        let path = PathBuf::from(&req.path);
        let (source, infer) = (req.source.clone(), req.infer);
        let reader =
            tauri::async_runtime::spawn_blocking(move || read_docs(&path, &source, infer, tx));
        let mut throttle = Throttle::default();
        while let Some(item) = rx.recv().await {
            if ctl.stopped() || im.halted {
                break;
            }
            im.p.read += 1;
            im.p.done = item.done;
            im.p.total = item.total;
            match item.doc {
                Ok(doc) => {
                    im.items.push(im.p.read);
                    if im.batch.push(&doc) {
                        im.flush().await;
                    }
                }
                Err(reason) => im.fail(Failure {
                    item: im.p.read,
                    id: None,
                    reason,
                }),
            }
            if throttle.ready() {
                let _ = progress.send(im.p.clone());
            }
        }
        // 停止读取：关闭通道后读取线程的发送会失败，随即结束。
        drop(rx);
        let read_result = reader.await.map_err(|e| error::SERVICE_ERROR.cause(e))?;
        let cancelled = ctl.stopped();
        if !cancelled {
            im.flush().await;
        }
        let file_error = if cancelled || im.halted {
            None
        } else {
            read_result
                .err()
                .map(|e| error::IMPORT_FILE_INVALID.cause(e))
        };
        if im.p.ok > 0 {
            if let Err(e) = client
                .call::<Value>(
                    Method::POST,
                    &format!("/{}/_refresh", encode(index)),
                    Body::None,
                )
                .await
            {
                warn!(err = %e, "导入后刷新索引失败");
            }
            self.invalidate(conn_id);
        }
        let _ = progress.send(im.p.clone());
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(
            read = im.p.read,
            ok = im.p.ok,
            failed = im.p.failed,
            elapsed_ms,
            cancelled,
            halted = im.halted,
            "导入文档结束"
        );
        Ok(DocImportResult {
            read: im.p.read,
            ok: im.p.ok,
            failed: im.p.failed,
            elapsed_ms,
            cancelled,
            halted: im.halted,
            errors: im.errors,
            file_error,
        })
    }
}
