//! 导入向导：把 CSV、JSON、Excel 文件的数据写入已有的表或新建的表。
//! 整个导入在一个事务里：出错停止时回滚全部；出错跳过时每批用保存点，失败的批次逐行重试，只跳过出错的行。
//! 读文件在单独的线程里，经有界通道交给执行语句的任务，文件再大也只占用少量内存。

use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tracing::info;

use super::pool::DbPool;
use super::sqlfile::{Discard, MAX_LOG};
use super::task::{TaskCtl, Throttle};
use crate::core::db::{DbKind, Session, query_scalar};
use crate::core::import::{self, Mode, ReadError, Row, RowSink, SourceOptions, Target};
use crate::core::sql::dml;
use crate::core::sync::type_map::{is_binary, is_bit};
use crate::error::{self, ApiError, ApiResult};

/// 一条 INSERT 最多的行数和字节数。
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 512 << 10;
/// 预览的行数。
const PREVIEW_ROWS: usize = 50;
const SAVEPOINT: &str = "rd_import";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapCol {
    /// 目标列。
    pub target: String,
    /// 来源列的位置（预览返回的 columns 里的下标）。
    pub source: usize,
    /// 新建表时的列类型。
    #[serde(default)]
    pub type_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReq {
    pub conn_id: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub path: String,
    pub source: SourceOptions,
    pub table: String,
    /// 新建表。
    #[serde(default)]
    pub create: bool,
    pub columns: Vec<MapCol>,
    #[serde(default)]
    pub mode: Mode,
    /// 出错时跳过这一行继续导入；否则停止并回滚。
    #[serde(default)]
    pub continue_on_error: bool,
    /// 空字符串按 NULL 写入。
    #[serde(default)]
    pub empty_as_null: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewResult {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    /// Excel 的工作表。
    pub sheets: Vec<String>,
    /// 新建表时各列建议的类型。
    pub types: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    /// 已读取的行数。
    pub read: u64,
    pub imported: u64,
    pub errors: u64,
    /// 文件读取进度（CSV、JSON 按字节，Excel 按行）。
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowError {
    /// 数据行号，从 1 开始，不算列名行。
    pub row: u64,
    pub error: ApiError,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub read: u64,
    pub imported: u64,
    pub errors: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    /// 出错停止，已经回滚。
    pub rolled_back: bool,
    pub log: Vec<RowError>,
}

fn read_error(e: ReadError) -> ApiError {
    error::IMPORT_FILE_INVALID.cause(e)
}

/// 读取文件开头的行，供选择列和字段映射。
pub async fn preview(
    path: String,
    source: SourceOptions,
    kind: DbKind,
) -> ApiResult<PreviewResult> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = PathBuf::from(path);
        let sheets = if source.format == import::Format::Excel {
            import::sheets(&path).map_err(read_error)?
        } else {
            Vec::new()
        };
        let p = import::preview(&path, &source, PREVIEW_ROWS).map_err(read_error)?;
        let types = (0..p.columns.len())
            .map(|i| {
                let vals: Vec<Option<&str>> = p.rows.iter().map(|r| r[i].as_deref()).collect();
                import::infer_type(kind, &vals)
            })
            .collect();
        Ok(PreviewResult {
            columns: p.columns,
            rows: p.rows,
            sheets,
            types,
        })
    })
    .await
    .map_err(|e| error::SERVICE_ERROR.cause(e))?
}

/// 读取线程交给执行任务的一行：行号、按映射取出的值、进度。
struct Item {
    row: u64,
    values: Row,
    done: u64,
    total: u64,
}

struct Sender {
    tx: mpsc::Sender<Item>,
    sources: Vec<usize>,
    empty_as_null: bool,
    row: u64,
}

impl RowSink for Sender {
    fn row(&mut self, _columns: &[String], row: Row, done: u64, total: u64) -> bool {
        self.row += 1;
        let values = self
            .sources
            .iter()
            .map(|&i| match row.get(i).cloned().flatten() {
                Some(s) if s.is_empty() && self.empty_as_null => None,
                v => v,
            })
            .collect();
        self.tx
            .blocking_send(Item {
                row: self.row,
                values,
                done,
                total,
            })
            .is_ok()
    }
}

struct Importer<'a> {
    session: Box<dyn Session>,
    target: Target<'a>,
    continue_on_error: bool,
    p: ImportProgress,
    log: Vec<RowError>,
    /// 出错停止或连接断开。
    halted: bool,
}

impl Importer<'_> {
    async fn exec(&mut self, sql: &str) -> Result<(), crate::core::db::DbError> {
        self.session.execute(sql, &mut Discard).await
    }

    fn fail(&mut self, row: u64, e: crate::core::db::DbError) {
        self.p.errors += 1;
        if e.connection_lost || !self.continue_on_error {
            self.halted = true;
        }
        if self.log.len() < MAX_LOG {
            let mut error = ApiError::from(e);
            error.position = None;
            self.log.push(RowError { row, error });
        }
    }

    /// 执行一条语句，跳过模式下用保存点包起来，出错时只撤销这一条。
    async fn guarded(&mut self, sql: &str) -> Result<(), crate::core::db::DbError> {
        if !self.continue_on_error {
            return self.exec(sql).await;
        }
        self.exec(&format!("SAVEPOINT {SAVEPOINT}")).await?;
        match self.exec(sql).await {
            Ok(()) => self.exec(&format!("RELEASE SAVEPOINT {SAVEPOINT}")).await,
            Err(e) => {
                if !e.connection_lost {
                    self.exec(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"))
                        .await?;
                }
                Err(e)
            }
        }
    }

    async fn one(&mut self, row: u64, values: &Row) {
        let sql = if self.target.mode == Mode::Update {
            match self.target.update(values) {
                Some(s) => s,
                None => return,
            }
        } else {
            self.target.insert(&[values])
        };
        match self.guarded(&sql).await {
            Ok(()) => self.p.imported += 1,
            Err(e) => self.fail(row, e),
        }
    }

    async fn flush(&mut self, batch: &mut Vec<(u64, Row)>) {
        let rows = std::mem::take(batch);
        if rows.is_empty() || self.halted {
            return;
        }
        if self.target.mode == Mode::Update || rows.len() == 1 {
            for (n, r) in &rows {
                self.one(*n, r).await;
                if self.halted {
                    return;
                }
            }
            return;
        }
        let refs: Vec<&Row> = rows.iter().map(|(_, r)| r).collect();
        let sql = self.target.insert(&refs);
        // 整批失败时撤销这一批，再逐行执行找出出错的行。
        let r = async {
            self.exec(&format!("SAVEPOINT {SAVEPOINT}")).await?;
            match self.exec(&sql).await {
                Ok(()) => self
                    .exec(&format!("RELEASE SAVEPOINT {SAVEPOINT}"))
                    .await
                    .map(|_| true),
                Err(e) if e.connection_lost => Err(e),
                Err(_) => self
                    .exec(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"))
                    .await
                    .map(|_| false),
            }
        }
        .await;
        match r {
            Ok(true) => self.p.imported += rows.len() as u64,
            Ok(false) => {
                for (n, r) in &rows {
                    self.one(*n, r).await;
                    if self.halted {
                        return;
                    }
                }
            }
            Err(e) => self.fail(rows[0].0, e),
        }
    }
}

pub async fn run(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &ImportReq,
    progress: Channel<ImportProgress>,
) -> ApiResult<ImportResult> {
    let conn = pool.conn(&req.conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let kind = conn.kind;
    if req.columns.is_empty() || req.table.trim().is_empty() {
        return Err(error::IMPORT_NO_MAPPING.err());
    }
    let started = Instant::now();
    let table = kind.qualified(&req.database, &req.schema, &req.table);
    let columns: Vec<String> = req.columns.iter().map(|c| c.target.clone()).collect();
    let mut key = Vec::new();
    let types: Vec<String>;
    let create_sql = if req.create {
        if matches!(req.mode, Mode::Update | Mode::Upsert) {
            return Err(error::IMPORT_NO_KEY.err());
        }
        let defs: Vec<(String, String)> = req
            .columns
            .iter()
            .map(|c| (c.target.clone(), c.type_name.clone()))
            .collect();
        types = defs.iter().map(|(_, t)| t.clone()).collect();
        Some(import::create_table(kind, &table, &defs).ok_or_else(|| error::PARAM_INVALID.err())?)
    } else {
        let meta = pool
            .table_meta(&req.conn_id, &req.database, &req.schema, &req.table)
            .await?;
        let found = columns
            .iter()
            .map(|c| {
                meta.columns
                    .iter()
                    .find(|m| &m.name == c)
                    .map(|m| m.type_name.clone())
                    .ok_or(c)
            })
            .collect::<Result<Vec<_>, _>>();
        types = found.map_err(|c| error::PARAM_INVALID.cause(c))?;
        if matches!(req.mode, Mode::Update | Mode::Upsert) {
            if meta.key.is_empty() || !meta.key.iter().all(|k| columns.contains(k)) {
                return Err(error::IMPORT_NO_KEY.err());
            }
            key = meta.key;
        }
        None
    };

    let binary: Vec<bool> = types.iter().map(|t| is_binary(kind, t)).collect();
    let bits: Vec<bool> = types.iter().map(|t| is_bit(kind, t)).collect();

    let mut session = pool.temp_session(&req.conn_id, &req.database).await?;
    ctl.set_canceller(session.canceller());
    let backslash_escapes = kind == DbKind::Mysql
        && !query_scalar(&mut *session, "SELECT @@SESSION.sql_mode")
            .await
            .unwrap_or_default()
            .contains("NO_BACKSLASH_ESCAPES");
    let mut im = Importer {
        session,
        target: Target {
            kind,
            table: &table,
            columns: &columns,
            key: &key,
            mode: req.mode,
            backslash_escapes,
            binary: &binary,
            bits: &bits,
        },
        continue_on_error: req.continue_on_error,
        p: ImportProgress::default(),
        log: Vec::new(),
        halted: false,
    };

    let setup = async {
        if let Some(sql) = &create_sql {
            im.exec(sql).await?;
        }
        im.exec(dml::begin(kind)).await?;
        if req.mode == Mode::Replace {
            im.exec(&format!("DELETE FROM {table}")).await?;
        }
        Ok::<_, crate::core::db::DbError>(())
    }
    .await;
    if let Err(e) = setup {
        im.session.close().await;
        return Err(e.into());
    }

    let (tx, mut rx) = mpsc::channel::<Item>(BATCH_ROWS * 4);
    let mut sender = Sender {
        tx,
        sources: req.columns.iter().map(|c| c.source).collect(),
        empty_as_null: req.empty_as_null,
        row: 0,
    };
    let path = PathBuf::from(&req.path);
    let source = req.source.clone();
    let reader =
        tauri::async_runtime::spawn_blocking(move || import::read(&path, &source, &mut sender));

    let mut throttle = Throttle::default();
    let mut batch: Vec<(u64, Row)> = Vec::new();
    let mut bytes = 0usize;
    while let Some(item) = rx.recv().await {
        if ctl.stopped() || im.halted {
            break;
        }
        im.p.read += 1;
        im.p.done = item.done;
        im.p.total = item.total;
        bytes += item
            .values
            .iter()
            .flatten()
            .map(|s| s.len() + 4)
            .sum::<usize>();
        batch.push((item.row, item.values));
        if batch.len() >= BATCH_ROWS || bytes >= BATCH_BYTES {
            im.flush(&mut batch).await;
            bytes = 0;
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
        im.flush(&mut batch).await;
    }
    let file_error = if cancelled || im.halted {
        None
    } else {
        read_result.err().map(read_error)
    };
    let rolled_back = im.halted || file_error.is_some();
    let end = if cancelled || rolled_back {
        im.exec("ROLLBACK").await
    } else {
        im.exec("COMMIT").await
    };
    im.session.close().await;
    if let Some(e) = file_error {
        return Err(e);
    }
    if !cancelled && !rolled_back {
        end?;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        read = im.p.read,
        imported = im.p.imported,
        errors = im.p.errors,
        elapsed_ms,
        cancelled,
        rolled_back,
        "导入结束"
    );
    Ok(ImportResult {
        read: im.p.read,
        imported: if rolled_back || cancelled {
            0
        } else {
            im.p.imported
        },
        errors: im.p.errors,
        elapsed_ms,
        cancelled,
        rolled_back,
        log: im.log,
    })
}
