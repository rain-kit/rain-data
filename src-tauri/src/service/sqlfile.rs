//! 运行 SQL 文件：分块读取，边读边拆分语句、逐条执行，文件再大也只占用少量内存。
//! 在单独的临时会话上执行，每条语句自动提交，不影响查询标签和对象树的会话。

use std::time::Instant;

use async_trait::async_trait;
use encoding_rs::Encoding;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::io::AsyncReadExt;
use tracing::info;

use super::pool::DbPool;
use super::task::{TaskCtl, Throttle};
use crate::core::db::{Cell, Column, DbKind, ResultSink, Session};
use crate::core::sql::split::split_complete;
use crate::error::{self, ApiError, ApiResult};

/// 每次从文件读取的字节数。
const CHUNK: usize = 1 << 20;
/// 出错的语句最多记录这么多条。
pub const MAX_LOG: usize = 1000;
/// 出错记录里语句最多保留的字符数。
const SNIPPET: usize = 300;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileReq {
    pub conn_id: String,
    #[serde(default)]
    pub database: String,
    pub path: String,
    /// 文件编码，为空时按 UTF-8；有 BOM 时以 BOM 为准。
    #[serde(default)]
    pub encoding: String,
    /// 出错后继续执行后面的语句。
    #[serde(default)]
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileProgress {
    /// 已读取的字节数。
    pub bytes: u64,
    pub total: u64,
    /// 已执行的语句数（含出错的）。
    pub statements: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StmtError {
    /// 语句开始的行号，从 1 开始。
    pub line: u64,
    pub sql: String,
    pub error: ApiError,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileResult {
    pub statements: u64,
    pub errors: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    /// 出错的语句，最多 MAX_LOG 条。
    pub log: Vec<StmtError>,
}

/// 丢弃结果集。
pub(crate) struct Discard;

#[async_trait]
impl ResultSink for Discard {
    async fn columns(&mut self, _columns: Vec<Column>) {}
    async fn rows(&mut self, _rows: Vec<Vec<Cell>>) -> bool {
        false
    }
    async fn done(&mut self, _affected: Option<u64>) {}
}

/// 按名称找编码，空或不认识时用 UTF-8。
pub(crate) fn encoding(label: &str) -> &'static Encoding {
    Encoding::for_label(label.trim().as_bytes()).unwrap_or(encoding_rs::UTF_8)
}

pub(crate) fn snippet(sql: &str) -> String {
    match sql.char_indices().nth(SNIPPET) {
        Some((i, _)) => format!("{}…", &sql[..i]),
        None => sql.to_string(),
    }
}

struct Runner<'a> {
    session: Box<dyn Session>,
    kind: DbKind,
    ctl: &'a TaskCtl,
    continue_on_error: bool,
    progress: Channel<RunFileProgress>,
    throttle: Throttle,
    state: RunFileProgress,
    log: Vec<StmtError>,
    /// 出错且不继续，或连接断开、被取消，后面的语句不再执行。
    halted: bool,
}

impl Runner<'_> {
    async fn exec(&mut self, sql: &str, line: u64) {
        let r = self.session.execute(sql, &mut Discard).await;
        self.state.statements += 1;
        if self.ctl.stopped() {
            self.halted = true;
            return;
        }
        if let Err(e) = r {
            self.state.errors += 1;
            if e.connection_lost || !self.continue_on_error {
                self.halted = true;
            }
            if self.log.len() < MAX_LOG {
                let mut error = ApiError::from(e);
                error.position = None;
                self.log.push(StmtError {
                    line,
                    sql: snippet(sql),
                    error,
                });
            }
        }
        if self.throttle.ready() {
            let _ = self.progress.send(self.state.clone());
        }
    }

    /// 执行 buf 里完整的语句，返回已经处理完的字节数和这部分的换行数。
    async fn run_chunk(
        &mut self,
        buf: &str,
        delimiter: &mut String,
        eof: bool,
        line: u64,
    ) -> (usize, u64) {
        let chunk = split_complete(buf, self.kind, delimiter, eof);
        let mut cursor = 0;
        let mut line = line;
        'stmts: for (i, &(s, e)) in chunk.stmts.iter().enumerate() {
            line += buf[cursor..s].bytes().filter(|&b| b == b'\n').count() as u64;
            cursor = s;
            for _ in 0..chunk.repeats.get(i).copied().unwrap_or(1) {
                self.exec(&buf[s..e], line).await;
                if self.halted {
                    break 'stmts;
                }
            }
        }
        *delimiter = chunk.delimiter;
        let consumed = chunk.consumed.max(cursor);
        let lines = buf[..consumed].bytes().filter(|&b| b == b'\n').count() as u64;
        (consumed, lines)
    }
}

pub async fn run(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &RunFileReq,
    progress: Channel<RunFileProgress>,
) -> ApiResult<RunFileResult> {
    let conn = pool.conn(&req.conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let started = Instant::now();
    let mut file = tokio::fs::File::open(&req.path)
        .await
        .map_err(|e| error::FILE_IO.cause(e))?;
    let total = file
        .metadata()
        .await
        .map_err(|e| error::FILE_IO.cause(e))?
        .len();
    let session = pool.temp_session(&req.conn_id, &req.database).await?;
    ctl.set_canceller(session.canceller());
    let mut r = Runner {
        session,
        kind: conn.kind,
        ctl,
        continue_on_error: req.continue_on_error,
        progress,
        throttle: Throttle::default(),
        state: RunFileProgress {
            total,
            ..Default::default()
        },
        log: Vec::new(),
        halted: false,
    };

    let mut decoder = encoding(&req.encoding).new_decoder();
    let mut raw = vec![0u8; CHUNK];
    let mut buf = String::new();
    let mut delimiter = ";".to_string();
    let mut line = 1u64;
    // 一条语句跨很多块时，等缓冲区翻倍再拆，避免反复扫描同一段内容。
    let mut next_split = 0usize;
    let result: ApiResult<()> = async {
        loop {
            if ctl.stopped() {
                r.halted = true;
            }
            if r.halted {
                return Ok(());
            }
            let n = file
                .read(&mut raw)
                .await
                .map_err(|e| error::FILE_IO.cause(e))?;
            let eof = n == 0;
            r.state.bytes += n as u64;
            buf.reserve(decoder.max_utf8_buffer_length(n).unwrap_or(n * 3));
            let _ = decoder.decode_to_string(&raw[..n], &mut buf, eof);
            if !eof && buf.len() < next_split {
                continue;
            }
            // 没读完时只拆到最后一个换行，保证 DELIMITER 命令所在的行完整。
            let limit = if eof {
                buf.len()
            } else {
                buf.rfind('\n').map_or(0, |i| i + 1)
            };
            let (consumed, lines) = r.run_chunk(&buf[..limit], &mut delimiter, eof, line).await;
            buf.drain(..consumed);
            line += lines;
            next_split = buf.len() * 2;
            if eof {
                return Ok(());
            }
        }
    }
    .await;
    let cancelled = ctl.stopped();
    r.session.close().await;
    result?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        statements = r.state.statements,
        errors = r.state.errors,
        elapsed_ms,
        cancelled,
        "运行 SQL 文件结束"
    );
    Ok(RunFileResult {
        statements: r.state.statements,
        errors: r.state.errors,
        elapsed_ms,
        cancelled,
        log: r.log,
    })
}
