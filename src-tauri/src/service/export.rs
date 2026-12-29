//! 导出查询结果或整张表：在标签的会话上重新执行只读语句，结果直接写入文件，不受最大行数限制。
//! 先写到同目录的临时文件，成功后再改名，失败或取消时不会留下不完整的文件。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use super::clickhouse::FormatOptions;
use super::pool::Tab;
use super::query::{QueryService, TableReq, select_sql};
use crate::core::db::{ByteSink, Cell, Column, DbKind, ResultSink, query_scalar};
use crate::core::export::{self, ExportError, Options, SqlTarget, Writer};
use crate::core::sql::classify;
use crate::error::{self, ApiError, ApiResult};

/// 进度最多这么久推送一次。
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReq {
    pub path: String,
    pub options: Options,
    /// 导出查询结果：重新执行这条语句，只允许只读查询。
    #[serde(default)]
    pub sql: Option<String>,
    /// 语句返回多个结果集时导出第几个，从 0 开始。
    #[serde(default)]
    pub result: usize,
    /// 导出整张表（按当前的筛选和排序）。
    #[serde(default)]
    pub table: Option<TableReq>,
    /// SQL 格式 INSERT 语句里的表名，导出查询结果时由用户填写；导出表时用表的完整名称。
    #[serde(default)]
    pub insert_table: String,
    /// 由服务器转换格式（ClickHouse），这时不用 options。
    #[serde(default)]
    pub server: Option<FormatOptions>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub rows: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    /// 所选编码里没有、写成 `?` 的字符数。
    pub replaced: u64,
    /// 由服务器转换格式时不知道行数，改为写入的字节数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

struct ExportSink {
    writer: Option<Box<dyn Writer>>,
    stop: Arc<AtomicBool>,
    progress: Channel<u64>,
    last: Instant,
    rows: u64,
    /// 要导出的结果集前面还有几个。
    skip: usize,
    columns: bool,
    /// 要导出的结果集已经结束，后面的不再写入。
    finished: bool,
    error: Option<ExportError>,
}

#[async_trait]
impl ResultSink for ExportSink {
    fn binary_limit(&self) -> usize {
        usize::MAX
    }

    async fn columns(&mut self, columns: Vec<Column>) {
        // 只导出选中的结果集。
        if self.columns {
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.columns = true;
        if let Some(w) = self.writer.as_mut()
            && let Err(e) = w.columns(&columns)
        {
            self.error = Some(e);
        }
    }

    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool {
        if self.finished || self.error.is_some() || self.stop.load(Ordering::Relaxed) {
            return false;
        }
        if !self.columns {
            return true;
        }
        let Some(w) = self.writer.as_mut() else {
            return false;
        };
        if let Err(e) = w.rows(&rows) {
            self.error = Some(e);
            return false;
        }
        self.rows += rows.len() as u64;
        if self.last.elapsed() >= PROGRESS_EVERY {
            self.last = Instant::now();
            let _ = self.progress.send(self.rows);
        }
        true
    }

    async fn done(&mut self, _affected: Option<u64>) {
        if self.columns {
            self.finished = true;
        }
    }
}

/// 把服务器转换好的内容写进文件，进度是写入的字节数。
struct FileSink {
    file: tokio::io::BufWriter<tokio::fs::File>,
    stop: Arc<AtomicBool>,
    progress: Channel<u64>,
    last: Instant,
    bytes: u64,
    error: Option<std::io::Error>,
}

#[async_trait]
impl ByteSink for FileSink {
    async fn write(&mut self, bytes: &[u8]) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        if let Err(e) = self.file.write_all(bytes).await {
            self.error = Some(e);
            return false;
        }
        self.bytes += bytes.len() as u64;
        if self.last.elapsed() >= PROGRESS_EVERY {
            self.last = Instant::now();
            let _ = self.progress.send(self.bytes);
        }
        true
    }
}

/// 由服务器转换格式，边收边写文件。
async fn run_server(
    queries: &QueryService,
    tab: &Tab,
    path: &Path,
    sql: &str,
    options: &FormatOptions,
    progress: Channel<u64>,
) -> ApiResult<ExportResult> {
    let occupied = queries.occupy(&tab.id)?;
    let started = Instant::now();
    let part = part_path(path);
    let format = options.server();
    let mut st = tab.state.lock().await;
    let session = st.session(tab).await?;
    let file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| error::FILE_IO.cause(e))?;
    let mut sink = FileSink {
        file: tokio::io::BufWriter::new(file),
        stop: occupied.stop.clone(),
        progress,
        last: Instant::now(),
        bytes: 0,
        error: None,
    };
    let r = session.export_as(sql, &format, &mut sink).await;
    let cancelled = sink.error.is_none() && occupied.stop.load(Ordering::Relaxed);
    if r.as_ref().is_err_and(|e| e.connection_lost) {
        st.discard();
    }
    drop(st);
    let bytes = sink.bytes;
    let result = async {
        match (r, sink.error.take()) {
            (_, Some(e)) => return Err(error::FILE_IO.cause(e)),
            (Err(e), None) if !cancelled => return Err(e.into()),
            _ => {}
        }
        let flushed = sink.file.flush().await;
        drop(sink);
        if !cancelled {
            flushed.map_err(|e| error::FILE_IO.cause(e))?;
            tokio::fs::rename(&part, path)
                .await
                .map_err(|e| error::FILE_IO.cause(e))?;
        }
        Ok(())
    }
    .await;
    if (result.is_err() || cancelled)
        && let Err(e) = std::fs::remove_file(&part)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!(error = %e, "删除临时文件失败");
    }
    result?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(bytes, elapsed_ms, cancelled, format = %format.name, "导出结束");
    Ok(ExportResult {
        rows: 0,
        elapsed_ms,
        cancelled,
        replaced: 0,
        bytes: Some(bytes),
    })
}

fn convert(e: ExportError) -> ApiError {
    match e {
        ExportError::TooManyRows => error::EXPORT_TOO_MANY_ROWS.err(),
        e => error::FILE_IO.cause(e),
    }
}

/// 临时文件：目标文件名后面加 .part。
pub(crate) fn part_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

pub async fn run(
    queries: &QueryService,
    tab: &Tab,
    req: &ExportReq,
    progress: Channel<u64>,
) -> ApiResult<ExportResult> {
    let kind = tab.kind;
    let (sql, insert_table) = match (&req.table, &req.sql) {
        (Some(t), _) => (
            select_sql(kind, t),
            kind.qualified(&t.database, &t.schema, &t.table),
        ),
        (None, Some(sql)) => {
            if !classify::is_pure_query(sql, kind) {
                return Err(error::EXPORT_NOT_QUERY.err());
            }
            let name = req.insert_table.trim();
            (
                sql.clone(),
                kind.quote_ident(if name.is_empty() { "t" } else { name }),
            )
        }
        (None, None) => return Err(error::PARAM_INVALID.err()),
    };
    if let Some(options) = req.server.as_ref().filter(|_| kind.caps().server_formats) {
        return run_server(queries, tab, Path::new(&req.path), &sql, options, progress).await;
    }
    let occupied = queries.occupy(&tab.id)?;
    let started = Instant::now();
    let path = PathBuf::from(&req.path);
    let part = part_path(&path);

    let mut st = tab.state.lock().await;
    let session = st.session(tab).await?;
    let backslash_escapes = kind == DbKind::Mysql
        && !query_scalar(&mut **session, "SELECT @@SESSION.sql_mode")
            .await?
            .contains("NO_BACKSLASH_ESCAPES");
    let target = SqlTarget {
        kind,
        table: insert_table,
        backslash_escapes,
    };
    let writer = export::create(&part, &req.options, target).map_err(convert)?;
    let mut sink = ExportSink {
        writer: Some(writer),
        stop: occupied.stop.clone(),
        progress,
        last: Instant::now(),
        rows: 0,
        skip: req.result,
        columns: false,
        finished: false,
        error: None,
    };
    let r = session.execute(&sql, &mut sink).await;
    // 被取消时驱动可能正常结束（rows 返回 false 后停止读取），也可能返回“语句被中断”的错误。
    let cancelled = sink.error.is_none() && occupied.stop.load(Ordering::Relaxed);
    if let Err(e) = &r
        && e.connection_lost
    {
        st.discard();
    }
    drop(st);

    let writer = sink.writer.take();
    let result = match (r, sink.error.take()) {
        (_, Some(e)) => Err(convert(e)),
        (Err(_), None) if cancelled => Ok(()),
        (Err(e), None) => Err(e.into()),
        (Ok(()), None) if !sink.columns => Err(error::EXPORT_NO_RESULT.err()),
        (Ok(()), None) => Ok(()),
    };
    let finish = match (result, writer) {
        (Ok(()), Some(w)) if !cancelled => {
            let part = part.clone();
            let path = path.clone();
            tauri::async_runtime::spawn_blocking(move || -> ApiResult<u64> {
                let replaced = w.finish().map_err(convert)?;
                std::fs::rename(&part, &path).map_err(|e| error::FILE_IO.cause(e))?;
                Ok(replaced)
            })
            .await
            .map_err(|e| error::SERVICE_ERROR.cause(e))?
        }
        (r, _) => r.map(|()| 0),
    };
    if (finish.is_err() || cancelled)
        && let Err(e) = std::fs::remove_file(&part)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!(error = %e, "删除临时文件失败");
    }
    let replaced = finish?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(rows = sink.rows, elapsed_ms, cancelled, replaced, format = ?req.options.format, "导出结束");
    Ok(ExportResult {
        rows: sink.rows,
        elapsed_ms,
        cancelled,
        replaced,
        bytes: None,
    })
}
