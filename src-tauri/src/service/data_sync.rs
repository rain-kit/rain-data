//! 数据同步：比较同类型数据库里配对的表，差异明细写到临时文件；按勾选的差异生成语句，在目标上执行或保存为脚本。
//!
//! 两边按比较键排序读取并归并（core/sync/data_diff），表再大也只占少量内存。MySQL、PostgreSQL 的大表先按源表的键分段，
//! 两边各算每段的校验和，相同的段不再逐行比较。执行顺序固定为先删除、再修改、最后新增：
//! 删除从子表到父表，修改和新增从父表到子表，避免唯一索引和外键冲突。

use std::collections::{HashMap, HashSet};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tracing::info;

use super::data_transfer::{Cancellers, Endpoint, TableState};
use super::export::part_path;
use super::pool::DbPool;
use super::sqlfile::{Discard, snippet};
use super::task::{TaskCtl, Throttle};
use crate::core::db::{
    BIN_PREVIEW, Cell, Column, DbError, DbKind, DbResult, ResultSink, Session, query_scalar,
    query_strings,
};
use crate::core::schema::{ColumnDef, TableDef};
use crate::core::sql::design;
use crate::core::sql::dml::{self, text_literal};
use crate::core::sync::data_diff::{
    Diff, KeyOrder, MergeError, RowSql, RowStream, Side, Spec, SwapCheck, ValueKind, checksum_sql,
    key_order, merge, select_sql, value_kind,
};
use crate::core::sync::diff_file::{DiffFile, DiffWriter, Record};
use crate::core::sync::schema::table_order;
use crate::core::sync::type_map::base_name;
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Msg;

/// 分段校验时每段的行数。
const SEGMENT_ROWS: u64 = 10_000;
/// 源表估计的行数达到这么多才分段校验；估计不出行数时也分段。
const SEGMENT_MIN_ROWS: u64 = 50_000;
/// 一条 INSERT 或 DELETE 最多的行数和字节数。
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 1 << 20;
/// 执行时最多推送的出错语句数，超过的只计数。
const MAX_ERRORS: u64 = 200;
/// 预览脚本最多的字节数。
const PREVIEW_BYTES: usize = 256 << 10;
/// 差异明细里文本最多显示的字符数。
const TEXT_PREVIEW: usize = 500;
const SAVEPOINT: &str = "rd_sync";

/// 一对要比较的表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TablePair {
    pub source: String,
    pub target: String,
    /// 比较键的列（源表的列名），为空时用主键，没有主键时用唯一键。
    pub key: Vec<String>,
    /// 不参与比较的列（源表的列名）。
    pub exclude: Vec<String>,
}

/// 比较哪几种差异。没勾选的不比较，也不统计：不比较修改时，两边都有的行只核对比较键，都算相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompareOps {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
}

impl Default for CompareOps {
    fn default() -> Self {
        CompareOps {
            insert: true,
            update: true,
            delete: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompareReq {
    pub source: Endpoint,
    pub target: Endpoint,
    pub tables: Vec<TablePair>,
    pub ops: CompareOps,
}

/// 一张表的比较结果，比较过程中也用它推送进度。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableSummary {
    pub source: String,
    pub target: String,
    /// 比较的列（目标表的列名），前 key 列是比较键。
    pub columns: Vec<String>,
    pub key: usize,
    pub state: TableState,
    /// 已比较的源表行数。
    pub rows: u64,
    /// 源表的行数（估计值，分段校验时是准确值）。
    pub total: Option<u64>,
    pub same: u64,
    pub insert: u64,
    pub update: u64,
    pub delete: u64,
    /// 可能因两行互换唯一值而冲突的修改。
    pub conflicts: u64,
    pub error: Option<ApiError>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableProgress {
    pub index: usize,
    #[serde(flatten)]
    pub table: TableSummary,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompareResult {
    /// 比较结果的 ID，查看明细、生成脚本和执行时用。
    pub id: String,
    pub kind: DbKind,
    pub tables: Vec<TableSummary>,
    /// 这次比较了哪几种差异。
    pub ops: CompareOps,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

/// 差异的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Op {
    Insert,
    Update,
    Delete,
}

impl Op {
    fn slot(self) -> usize {
        self as usize
    }
}

struct TableData {
    summary: TableSummary,
    /// 带库名或模式名的目标表名。
    table: String,
    values: Vec<ValueKind>,
    types: Vec<String>,
    /// PostgreSQL 的自增列：插入指定的值，插入后重设序列。
    identity: Vec<String>,
    /// Oracle、达梦要写入的标识列：写入前放开，写完恢复。
    identity_defs: Vec<ColumnDef>,
    /// 插入、更新、删除三个差异文件，比较失败的表为空。
    files: Vec<DiffFile>,
    conflicts: HashSet<u64>,
}

/// 一次比较的结果，差异明细在 dir 下，释放时删除。
pub struct SyncData {
    dir: PathBuf,
    kind: DbKind,
    source: Endpoint,
    target: Endpoint,
    backslash: bool,
    tables: Vec<TableData>,
    /// 表的外键顺序：被引用的表在前。
    order: Vec<usize>,
}

impl Drop for SyncData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 保存的比较结果，关闭向导时释放。
pub struct DataSyncs {
    root: PathBuf,
    map: Mutex<HashMap<String, Arc<SyncData>>>,
}

impl DataSyncs {
    /// root 下是各次比较的临时文件，启动时清掉上次留下的。
    pub fn new(root: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&root);
        DataSyncs {
            root,
            map: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, id: &str) -> ApiResult<Arc<SyncData>> {
        self.map
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| error::DATA_SYNC_EXPIRED.err())
    }

    pub fn close(&self, id: &str) {
        let gone = self.map.lock().unwrap().remove(id);
        drop(gone);
    }
}

/// 把读出的行按批交给归并。
struct RowSink {
    tx: mpsc::Sender<Vec<Vec<Cell>>>,
    first: bool,
    /// 空字符串换成 NULL，见 [`Resolved::empty_null`]。
    empty_null: bool,
}

#[async_trait]
impl ResultSink for RowSink {
    fn binary_limit(&self) -> usize {
        usize::MAX
    }

    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, mut rows: Vec<Vec<Cell>>) -> bool {
        if self.empty_null {
            for c in rows.iter_mut().flatten() {
                if matches!(c, Cell::Text(s) if s.is_empty()) {
                    *c = Cell::Null;
                }
            }
        }
        self.first && self.tx.send(rows).await.is_ok()
    }

    async fn done(&mut self, _affected: Option<u64>) {
        self.first = false;
    }
}

/// 读出源表的全部比较键，每 SEGMENT_ROWS 行记下一个分段点。
struct KeySink<'a> {
    ctl: &'a TaskCtl,
    rows: u64,
    bounds: Vec<Vec<Cell>>,
    first: bool,
}

#[async_trait]
impl ResultSink for KeySink<'_> {
    fn binary_limit(&self) -> usize {
        usize::MAX
    }

    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool {
        if !self.first {
            return false;
        }
        for r in rows {
            self.rows += 1;
            if self.rows % SEGMENT_ROWS == 1 && self.rows > 1 {
                self.bounds.push(r);
            }
        }
        !self.ctl.stopped()
    }

    async fn done(&mut self, _affected: Option<u64>) {
        self.first = false;
    }
}

/// 两边读取时的会话设置：时间按 UTC，浮点数和日期的文本格式固定，两边才能直接比较。
async fn setup(s: &mut dyn Session, kind: DbKind) -> DbResult<()> {
    let stmts: &[&str] = match kind {
        DbKind::Mysql => &[
            "SET time_zone = '+00:00'",
            "SET SESSION net_write_timeout = 3600",
        ],
        DbKind::Postgres => &[
            "SET TIME ZONE 'UTC'",
            "SET extra_float_digits = 3",
            "SET DateStyle = 'ISO'",
            "SET IntervalStyle = 'postgres'",
            "SET bytea_output = 'hex'",
        ],
        DbKind::Oracle => &["ALTER SESSION SET TIME_ZONE = '+00:00'"],
        DbKind::Dameng => &["SET TIME ZONE '+00:00'"],
        DbKind::Mssql => &[],
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => &[],
    };
    for sql in stmts {
        s.execute(sql, &mut Discard).await?;
    }
    Ok(())
}

/// 每张表在一个只读快照里读取，两边各自前后一致。
fn snapshot(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Mysql => "START TRANSACTION WITH CONSISTENT SNAPSHOT",
        DbKind::Postgres => "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
        DbKind::Oracle => "SET TRANSACTION READ ONLY",
        DbKind::Dameng => "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        DbKind::Mssql => crate::core::sql::dml::MSSQL_SNAPSHOT,
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => "BEGIN",
    }
}

/// 有以这些列开头的主键或索引，按范围读取时用得上。
fn indexed(def: &TableDef, key: &[String]) -> bool {
    let starts = |cols: Vec<&str>| {
        cols.len() >= key.len()
            && key
                .iter()
                .zip(&cols)
                .all(|(k, c)| k.eq_ignore_ascii_case(c))
    };
    starts(def.primary_key.iter().map(String::as_str).collect())
        || def
            .indexes
            .iter()
            .any(|ix| starts(ix.columns.iter().map(|p| p.column.as_str()).collect()))
}

fn side_msg(side: Side) -> Msg {
    match side {
        Side::Source => msg!("sync.side.source", "源"),
        Side::Target => msg!("sync.side.target", "目标"),
    }
}

fn key_text(key: &[Cell]) -> String {
    key.iter()
        .map(|c| match c {
            Cell::Null => "NULL".to_string(),
            Cell::Text(s) => snippet(s),
            Cell::Bin { hex, .. } => format!("0x{}", &hex[..hex.len().min(BIN_PREVIEW * 2)]),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn merge_error(e: MergeError) -> ApiError {
    match e {
        MergeError::Duplicate(side, key) => error::DATA_SYNC_DUPLICATE_KEY.msg(msg!(
            "err.dataSyncDuplicateKey",
            "{side}中比较键为 ({key}) 的行不止一行，不能用它定位行",
            side = side_msg(side),
            key = key_text(&key)
        )),
        MergeError::Order(side) => error::DATA_SYNC_ORDER.msg(msg!(
            "err.dataSyncOrder",
            "{side}返回的行没有按比较键排序，无法比较",
            side = side_msg(side)
        )),
    }
}

/// 解析好的一对表：比较的列、比较键和写入时要用的信息。
struct Resolved {
    src_table: String,
    dst_table: String,
    src_cols: Vec<String>,
    dst_cols: Vec<String>,
    types: Vec<String>,
    spec: Spec,
    /// 可以分段校验：比较键按数据库自己的顺序排序、不为 NULL，两边都有以它开头的索引。
    segmentable: bool,
    swap_sets: Vec<Vec<usize>>,
    identity: Vec<String>,
    /// Oracle、达梦要写入的标识列。
    identity_defs: Vec<ColumnDef>,
    /// 目标把空字符串存成 NULL，源不是（达梦由实例的兼容模式决定）：源的空字符串按 NULL 比较，否则每次比较都不同。
    empty_null: bool,
    def: TableDef,
}

/// 正在比较的一张表：差异写入文件，统计行数，推送进度。
struct TableRun<'a> {
    index: usize,
    ops: CompareOps,
    summary: &'a mut TableSummary,
    writers: [DiffWriter; 3],
    swap: SwapCheck,
    started: Instant,
    throttle: Throttle,
    channel: &'a Channel<TableProgress>,
    ctl: &'a TaskCtl,
    io_error: Option<io::Error>,
}

impl TableRun<'_> {
    fn progress(&mut self) {
        self.summary.elapsed_ms = self.started.elapsed().as_millis() as u64;
        let _ = self.channel.send(TableProgress {
            index: self.index,
            table: self.summary.clone(),
        });
    }

    fn emit(&mut self, d: Diff) -> bool {
        let s = &mut *self.summary;
        let r = match d {
            Diff::Same => {
                s.same += 1;
                s.rows += 1;
                Ok(())
            }
            Diff::Insert(_) if !self.ops.insert => {
                s.rows += 1;
                Ok(())
            }
            Diff::Delete(_) if !self.ops.delete => Ok(()),
            Diff::Insert(source) => {
                s.insert += 1;
                s.rows += 1;
                self.writers[Op::Insert.slot()]
                    .push(&Record {
                        source,
                        ..Default::default()
                    })
                    .map(drop)
            }
            Diff::Delete(target) => {
                s.delete += 1;
                self.writers[Op::Delete.slot()]
                    .push(&Record {
                        target,
                        ..Default::default()
                    })
                    .map(drop)
            }
            Diff::Update {
                source,
                target,
                changed,
            } => {
                s.update += 1;
                s.rows += 1;
                let r = Record {
                    source,
                    target,
                    changed,
                };
                self.writers[Op::Update.slot()]
                    .push(&r)
                    .map(|_| self.swap.update(&r.source, &r.target))
            }
        };
        if let Err(e) = r {
            self.io_error = Some(e);
            return false;
        }
        if self.throttle.ready() {
            self.progress();
        }
        !self.ctl.stopped()
    }

    /// 分段校验相同的 n 行。
    fn same(&mut self, n: u64) {
        self.summary.same += n;
        self.summary.rows += n;
        if self.throttle.ready() {
            self.progress();
        }
    }
}

/// 两边按比较键排序读取 cond 范围内的行并归并。
async fn merge_range(
    src: &mut dyn Session,
    dst: &mut dyn Session,
    kind: DbKind,
    r: &Resolved,
    conds: (&str, &str),
    run: &mut TableRun<'_>,
) -> ApiResult<()> {
    // 不比较修改时，不比较新增就只读源的比较键，不比较删除就只读目标的比较键。
    let k = r.spec.orders.len();
    let ops = run.ops;
    let src_cols = if ops.update || ops.insert {
        &r.src_cols[..]
    } else {
        &r.src_cols[..k]
    };
    let dst_cols = if ops.update || ops.delete {
        &r.dst_cols[..]
    } else {
        &r.dst_cols[..k]
    };
    let qs = select_sql(kind, &r.src_table, src_cols, &r.spec.orders, conds.0);
    let qt = select_sql(kind, &r.dst_table, dst_cols, &r.spec.orders, conds.1);
    let (stx, srx) = mpsc::channel(4);
    let (ttx, trx) = mpsc::channel(4);
    let read_src = async {
        let mut sink = RowSink {
            tx: stx,
            first: true,
            empty_null: r.empty_null,
        };
        let r = src.execute(&qs, &mut sink).await;
        drop(sink);
        r
    };
    let read_dst = async {
        let mut sink = RowSink {
            tx: ttx,
            first: true,
            empty_null: false,
        };
        let r = dst.execute(&qt, &mut sink).await;
        drop(sink);
        r
    };
    let spec = &r.spec;
    let sink = &mut *run;
    let merged = async move {
        let mut a = RowStream::new(srx, Side::Source);
        let mut b = RowStream::new(trx, Side::Target);
        merge(&mut a, &mut b, spec, |d| sink.emit(d)).await
    };
    let (rs, rt, rm) = tokio::join!(read_src, read_dst, merged);
    if let Some(e) = run.io_error.take() {
        return Err(error::FILE_IO.cause(e));
    }
    if run.ctl.stopped() {
        return Ok(());
    }
    // 一边读取出错时另一边的行会被当成只有一边有，先报读取的错误，这张表的结果不用。
    rs?;
    rt?;
    rm.map_err(merge_error)?;
    Ok(())
}

struct Comparer<'a> {
    kind: DbKind,
    req: &'a CompareReq,
    ctl: &'a TaskCtl,
    channel: &'a Channel<TableProgress>,
    dir: &'a Path,
}

impl Comparer<'_> {
    fn emit(&self, index: usize, s: &TableSummary) {
        let _ = self.channel.send(TableProgress {
            index,
            table: s.clone(),
        });
    }

    async fn run(
        &self,
        src: &mut dyn Session,
        dst: &mut dyn Session,
    ) -> ApiResult<(Vec<TableData>, Vec<usize>, bool)> {
        setup(src, self.kind).await?;
        setup(dst, self.kind).await?;
        let backslash = self.kind != DbKind::Mysql
            || !query_scalar(dst, "SELECT @@SESSION.sql_mode")
                .await?
                .contains("NO_BACKSLASH_ESCAPES");
        let estimates: HashMap<String, u64> = src
            .table_stats(&self.req.source.database, &self.req.source.schema)
            .await
            .map(|l| {
                l.into_iter()
                    .filter_map(|t| Some((t.name, t.rows?)))
                    .collect()
            })
            .unwrap_or_default();
        let mut tables = Vec::new();
        let mut defs = Vec::new();
        for (i, pair) in self.req.tables.iter().enumerate() {
            let (t, def) = self
                .table(src, dst, i, pair, estimates.get(&pair.source).copied())
                .await;
            tables.push(t);
            defs.push(def);
        }
        Ok((tables, table_order(&defs), backslash))
    }

    async fn table(
        &self,
        src: &mut dyn Session,
        dst: &mut dyn Session,
        index: usize,
        pair: &TablePair,
        estimate: Option<u64>,
    ) -> (TableData, TableDef) {
        let started = Instant::now();
        let mut data = TableData {
            summary: TableSummary {
                source: pair.source.clone(),
                target: pair.target.clone(),
                columns: Vec::new(),
                key: 0,
                state: TableState::Running,
                rows: 0,
                total: estimate,
                same: 0,
                insert: 0,
                update: 0,
                delete: 0,
                conflicts: 0,
                error: None,
                elapsed_ms: 0,
            },
            table: String::new(),
            values: Vec::new(),
            types: Vec::new(),
            identity: Vec::new(),
            identity_defs: Vec::new(),
            files: Vec::new(),
            conflicts: HashSet::new(),
        };
        let mut def = TableDef {
            name: pair.target.clone(),
            ..Default::default()
        };
        if self.ctl.stopped() {
            data.summary.state = TableState::Skipped;
            self.emit(index, &data.summary);
            return (data, def);
        }
        self.emit(index, &data.summary);
        let result = match self.resolve(src, dst, pair).await {
            Ok(r) => {
                data.summary.columns = r.dst_cols.clone();
                data.summary.key = r.spec.orders.len();
                data.table = r.dst_table.clone();
                data.values = r.spec.values.clone();
                data.types = r.types.clone();
                data.identity = r.identity.clone();
                data.identity_defs = r.identity_defs.clone();
                self.emit(index, &data.summary);
                let res = self
                    .compare_rows(src, dst, index, &r, &mut data, estimate)
                    .await;
                def = r.def;
                res
            }
            Err(e) => Err(e),
        };
        data.summary.state = match result {
            Ok(()) if self.ctl.stopped() => {
                data.files.clear();
                TableState::Skipped
            }
            Ok(()) => TableState::Done,
            Err(e) => {
                data.files.clear();
                data.summary.error = Some(ApiError {
                    position: None,
                    ..e
                });
                TableState::Failed
            }
        };
        data.summary.elapsed_ms = started.elapsed().as_millis() as u64;
        self.emit(index, &data.summary);
        (data, def)
    }

    async fn resolve(
        &self,
        src: &mut dyn Session,
        dst: &mut dyn Session,
        pair: &TablePair,
    ) -> ApiResult<Resolved> {
        let (se, te) = (&self.req.source, &self.req.target);
        let kind = self.kind;
        let sdef = src
            .table_def(&se.database, &se.schema, &pair.source)
            .await?
            .ok_or_else(|| error::DATA_SYNC_TABLE_MISSING.cause(&pair.source))?;
        let tdef = dst
            .table_def(&te.database, &te.schema, &pair.target)
            .await?
            .ok_or_else(|| error::DATA_SYNC_TABLE_MISSING.cause(&pair.target))?;
        let find = |cols: &[ColumnDef], name: &str| {
            cols.iter()
                .position(|c| c.name == name)
                .or_else(|| cols.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
        };
        // 两边都有、目标里不是生成列的列，按源表的顺序。
        let common: Vec<(usize, usize)> = sdef
            .columns
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                find(&tdef.columns, &c.name)
                    .filter(|&j| {
                        let c = &tdef.columns[j];
                        c.generated.is_empty() && !design::row_version(kind, &c.data_type)
                    })
                    .map(|j| (i, j))
            })
            .collect();
        let scol = |p: usize| &sdef.columns[common[p].0];
        let tcol = |p: usize| &tdef.columns[common[p].1];
        let pos = |name: &str| (0..common.len()).find(|&p| scol(p).name.eq_ignore_ascii_case(name));
        let all_in = |names: &[String]| !names.is_empty() && names.iter().all(|n| pos(n).is_some());

        let key: Vec<String> = if !pair.key.is_empty() {
            if let Some(k) = pair.key.iter().find(|k| pos(k).is_none()) {
                return Err(error::DATA_SYNC_KEY_MISSING.cause(k));
            }
            pair.key.clone()
        } else if all_in(&sdef.primary_key) {
            sdef.primary_key.clone()
        } else {
            let uniques = src
                .unique_keys(&se.database, &se.schema, &pair.source)
                .await?;
            let not_null = |u: &Vec<String>| {
                u.iter().all(|n| {
                    sdef.columns
                        .iter()
                        .any(|c| c.name.eq_ignore_ascii_case(n) && c.not_null)
                })
            };
            let target_pk: Vec<String> = tdef
                .primary_key
                .iter()
                .filter_map(|n| {
                    (0..common.len())
                        .find(|&p| tcol(p).name.eq_ignore_ascii_case(n))
                        .map(|p| scol(p).name.clone())
                })
                .collect();
            uniques
                .iter()
                .find(|u| all_in(u) && not_null(u))
                .or_else(|| uniques.iter().find(|u| all_in(u)))
                .cloned()
                .or_else(|| {
                    (!target_pk.is_empty() && target_pk.len() == tdef.primary_key.len())
                        .then_some(target_pk)
                })
                .ok_or_else(|| error::DATA_SYNC_NO_KEY.err())?
        };
        let key_pos: Vec<usize> = key.iter().filter_map(|n| pos(n)).collect();
        let excluded = |name: &str| pair.exclude.iter().any(|x| x.eq_ignore_ascii_case(name));
        let mut picked = key_pos.clone();
        picked.extend(
            (0..common.len()).filter(|p| !key_pos.contains(p) && !excluded(&scol(*p).name)),
        );
        let k = key_pos.len();
        let src_cols: Vec<String> = picked.iter().map(|&p| scol(p).name.clone()).collect();
        let dst_cols: Vec<String> = picked.iter().map(|&p| tcol(p).name.clone()).collect();
        let mut orders: Vec<KeyOrder> = picked[..k]
            .iter()
            .map(|&p| key_order(kind, &tcol(p).data_type))
            .collect();
        // 数据库字符集是 UTF-8 时，文本列自己的顺序就是字节的顺序，能用上索引。
        if kind == DbKind::Oracle && orders.contains(&KeyOrder::Text) {
            let sql =
                "SELECT value FROM nls_database_parameters WHERE parameter = 'NLS_CHARACTERSET'";
            if query_scalar(src, sql).await? == "AL32UTF8"
                && query_scalar(dst, sql).await? == "AL32UTF8"
            {
                let plain = |ty: &str| matches!(base_name(ty).as_str(), "varchar2" | "char");
                for (o, &p) in orders.iter_mut().zip(&picked[..k]) {
                    if plain(&scol(p).data_type) && plain(&tcol(p).data_type) {
                        *o = KeyOrder::Native;
                    }
                }
            }
        }
        let spec = Spec {
            orders,
            values: picked
                .iter()
                .map(|&p| value_kind(kind, &tcol(p).data_type))
                .collect(),
            compare_values: self.req.ops.update,
        };
        // 分段的范围条件按数据库自己的顺序比较，只有键的顺序与它一致时才能分段。
        let segmentable = spec.orders.iter().all(|o| o.native())
            && picked[..k]
                .iter()
                .all(|&p| scol(p).not_null && tcol(p).not_null)
            && indexed(&sdef, &src_cols[..k])
            && indexed(&tdef, &dst_cols[..k]);

        // 目标的主键和唯一索引（不含部分索引、表达式索引），用来检查互换唯一值。
        let mut uniques: Vec<Vec<String>> = Vec::new();
        if !tdef.primary_key.is_empty() {
            uniques.push(tdef.primary_key.clone());
        }
        for ix in tdef
            .indexes
            .iter()
            .filter(|ix| ix.unique && !ix.sql.to_ascii_uppercase().contains(" WHERE "))
        {
            if ix.columns.iter().all(|c| !c.column.is_empty()) {
                uniques.push(ix.columns.iter().map(|c| c.column.clone()).collect());
            }
        }
        let key_set: Vec<usize> = (0..k).collect();
        let swap_sets = uniques
            .iter()
            .filter_map(|u| {
                let mut ps: Vec<usize> = u
                    .iter()
                    .map(|n| dst_cols.iter().position(|c| c.eq_ignore_ascii_case(n)))
                    .collect::<Option<_>>()?;
                ps.sort_unstable();
                (ps != key_set).then_some(ps)
            })
            .collect();
        let identity = if kind == DbKind::Postgres {
            dst.columns(&te.database, &te.schema, &tdef.name)
                .await?
                .into_iter()
                .filter(|c| c.auto_increment && dst_cols.contains(&c.name))
                .map(|c| c.name)
                .collect()
        } else {
            Vec::new()
        };
        let identity_defs = tdef
            .columns
            .iter()
            .filter(|_| kind.plsql() || kind == DbKind::Mssql)
            .filter(|c| c.auto_increment && dst_cols.contains(&c.name))
            .cloned()
            .collect();
        let empty_null = if kind == DbKind::Dameng {
            let sql = "SELECT COUNT(*) FROM DUAL WHERE '' IS NULL";
            query_scalar(dst, sql).await? != "0" && query_scalar(src, sql).await? == "0"
        } else {
            false
        };
        Ok(Resolved {
            src_table: kind.qualified(&se.database, &se.schema, &sdef.name),
            dst_table: kind.qualified(&te.database, &te.schema, &tdef.name),
            src_cols,
            dst_cols,
            types: picked.iter().map(|&p| tcol(p).data_type.clone()).collect(),
            spec,
            segmentable,
            swap_sets,
            identity,
            identity_defs,
            empty_null,
            def: tdef,
        })
    }

    async fn compare_rows(
        &self,
        src: &mut dyn Session,
        dst: &mut dyn Session,
        index: usize,
        r: &Resolved,
        data: &mut TableData,
        estimate: Option<u64>,
    ) -> ApiResult<()> {
        let base = |op: &str| self.dir.join(format!("t{index}-{op}"));
        let io = |e: io::Error| error::FILE_IO.cause(e);
        let writers = [
            DiffWriter::create(&base("insert")).map_err(io)?,
            DiffWriter::create(&base("update")).map_err(io)?,
            DiffWriter::create(&base("delete")).map_err(io)?,
        ];
        let mut run = TableRun {
            index,
            ops: self.req.ops,
            summary: &mut data.summary,
            writers,
            swap: SwapCheck::new(r.swap_sets.clone(), r.spec.values.clone()),
            started: Instant::now(),
            throttle: Throttle::default(),
            channel: self.channel,
            ctl: self.ctl,
            io_error: None,
        };
        let begin = snapshot(self.kind);
        src.execute(begin, &mut Discard).await?;
        let res = match dst.execute(begin, &mut Discard).await {
            Ok(()) => {
                self.compare_in_snapshot(src, dst, r, &mut run, estimate)
                    .await
            }
            Err(e) => Err(e.into()),
        };
        let _ = src.execute("ROLLBACK", &mut Discard).await;
        let _ = dst.execute("ROLLBACK", &mut Discard).await;
        res?;
        let TableRun { writers, swap, .. } = run;
        let mut files = Vec::with_capacity(3);
        for w in writers {
            files.push(w.finish().map_err(io)?);
        }
        let updates = files[Op::Update.slot()].clone();
        data.files = files;
        data.conflicts = tokio::task::spawn_blocking(move || {
            swap.finish(
                updates
                    .iter()?
                    .map(|r| r.map(|(i, r)| (i, r.source, r.target))),
            )
        })
        .await
        .map_err(|e| error::FILE_IO.cause(e))?
        .map_err(io)?;
        data.summary.conflicts = data.conflicts.len() as u64;
        Ok(())
    }

    async fn compare_in_snapshot(
        &self,
        src: &mut dyn Session,
        dst: &mut dyn Session,
        r: &Resolved,
        run: &mut TableRun<'_>,
        estimate: Option<u64>,
    ) -> ApiResult<()> {
        let kind = self.kind;
        let k = r.spec.orders.len();
        if !matches!(
            kind,
            DbKind::Sqlite | DbKind::Oracle | DbKind::Dameng | DbKind::Mssql
        ) && r.segmentable
            && estimate.is_none_or(|n| n >= SEGMENT_MIN_ROWS)
        {
            let mut keys = KeySink {
                ctl: self.ctl,
                rows: 0,
                bounds: Vec::new(),
                first: true,
            };
            src.execute(
                &select_sql(kind, &r.src_table, &r.src_cols[..k], &r.spec.orders, ""),
                &mut keys,
            )
            .await?;
            if self.ctl.stopped() {
                return Ok(());
            }
            if !keys.bounds.is_empty() {
                run.summary.total = Some(keys.rows);
                let sw = RowSql {
                    kind,
                    table: &r.src_table,
                    columns: &r.src_cols,
                    values: &r.spec.values,
                    types: &r.types,
                    key: k,
                    backslash: true,
                    overriding: false,
                };
                let tw = RowSql {
                    table: &r.dst_table,
                    columns: &r.dst_cols,
                    ..sw
                };
                let bounds = &keys.bounds;
                // 不比较修改时只校验比较键，值不同的段也可以跳过。
                let sum_cols = if self.req.ops.update {
                    r.src_cols.len()
                } else {
                    k
                };
                for seg in 0..=bounds.len() {
                    if self.ctl.stopped() {
                        break;
                    }
                    let lo = seg.checked_sub(1).map(|j| bounds[j].as_slice());
                    let hi = bounds.get(seg).map(Vec::as_slice);
                    let (cs, ct) = (sw.range(lo, hi), tw.range(lo, hi));
                    let qs = checksum_sql(kind, &r.src_table, &r.src_cols[..sum_cols], &cs)
                        .expect("SQLite、Oracle、达梦不分段");
                    let qt = checksum_sql(kind, &r.dst_table, &r.dst_cols[..sum_cols], &ct)
                        .expect("SQLite、Oracle、达梦不分段");
                    let (a, b) = tokio::join!(query_strings(src, &qs), query_strings(dst, &qt));
                    let a = a?;
                    if a == b? {
                        let n = a
                            .first()
                            .and_then(|r| r.first().cloned().flatten())
                            .and_then(|n| n.parse().ok())
                            .unwrap_or(0);
                        run.same(n);
                    } else {
                        merge_range(src, dst, kind, r, (&cs, &ct), run).await?;
                    }
                }
                return Ok(());
            }
        }
        merge_range(src, dst, kind, r, ("", ""), run).await
    }
}

/// 比较配对的表。id 是前端生成的任务 ID，同时作为结果的 ID；同一个 ID 之前的结果会被替换。
pub async fn compare(
    syncs: &DataSyncs,
    pool: &DbPool,
    ctl: &TaskCtl,
    id: &str,
    req: &CompareReq,
    channel: Channel<TableProgress>,
) -> ApiResult<CompareResult> {
    let started = Instant::now();
    let ops = req.ops;
    if id.is_empty()
        || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        || !(ops.insert || ops.update || ops.delete)
    {
        return Err(error::PARAM_INVALID.err());
    }
    let kind = pool.conn(&req.target.conn_id)?.kind;
    if pool.conn(&req.source.conn_id)?.kind != kind {
        return Err(error::DATA_SYNC_KIND_MISMATCH.err());
    }
    syncs.close(id);
    let dir = syncs.root.join(id);
    std::fs::create_dir_all(&dir).map_err(|e| error::FILE_IO.cause(e))?;
    let opened = async {
        let src = pool
            .temp_session(&req.source.conn_id, &req.source.database)
            .await?;
        match pool
            .temp_session(&req.target.conn_id, &req.target.database)
            .await
        {
            Ok(dst) => Ok((src, dst)),
            Err(e) => {
                src.close().await;
                Err(e)
            }
        }
    }
    .await;
    let (mut src, mut dst) = match opened {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    ctl.set_canceller(Arc::new(Cancellers(vec![src.canceller(), dst.canceller()])));
    let c = Comparer {
        kind,
        req,
        ctl,
        channel: &channel,
        dir: &dir,
    };
    let r = c.run(&mut *src, &mut *dst).await;
    src.close().await;
    dst.close().await;
    let (tables, order, backslash) = match r {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    let cancelled = ctl.stopped();
    let summaries: Vec<TableSummary> = tables.iter().map(|t| t.summary.clone()).collect();
    let data = SyncData {
        dir,
        kind,
        source: req.source.clone(),
        target: req.target.clone(),
        backslash,
        tables,
        order,
    };
    syncs
        .map
        .lock()
        .unwrap()
        .insert(id.to_string(), Arc::new(data));
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        tables = summaries.len(),
        ?ops,
        elapsed_ms,
        cancelled,
        "数据比较结束"
    );
    Ok(CompareResult {
        id: id.to_string(),
        kind,
        tables: summaries,
        ops,
        elapsed_ms,
        cancelled,
    })
}

// ---------------- 差异明细 ---------------- //

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRow {
    /// 在这一种差异里的序号，取消勾选时用。
    pub index: u64,
    pub source: Vec<Cell>,
    pub target: Vec<Cell>,
    pub changed: Vec<u32>,
    /// 可能因互换唯一值而冲突。
    pub conflict: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsPage {
    pub total: u64,
    pub rows: Vec<DiffRow>,
}

/// 显示用的值：长文本和二进制只带开头部分。
fn preview(row: Vec<Cell>) -> Vec<Cell> {
    row.into_iter()
        .map(|c| match c {
            Cell::Text(s) => match s.char_indices().nth(TEXT_PREVIEW) {
                Some((i, _)) => Cell::Text(format!("{}…", &s[..i])),
                None => Cell::Text(s),
            },
            Cell::Bin { hex, len } if hex.len() > BIN_PREVIEW * 2 => Cell::Bin {
                hex: hex[..BIN_PREVIEW * 2].to_string(),
                len,
            },
            c => c,
        })
        .collect()
}

pub fn rows(
    syncs: &DataSyncs,
    id: &str,
    table: usize,
    op: Op,
    offset: u64,
    limit: usize,
) -> ApiResult<RowsPage> {
    let data = syncs.get(id)?;
    let t = data
        .tables
        .get(table)
        .ok_or_else(|| error::PARAM_INVALID.err())?;
    let Some(f) = t.files.get(op.slot()) else {
        return Ok(RowsPage {
            total: 0,
            rows: Vec::new(),
        });
    };
    let records = f
        .page(offset, limit.min(1000))
        .map_err(|e| error::FILE_IO.cause(e))?;
    let rows = records
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let index = offset + i as u64;
            DiffRow {
                index,
                source: preview(r.source),
                target: preview(r.target),
                changed: r.changed,
                conflict: op == Op::Update && t.conflicts.contains(&index),
            }
        })
        .collect();
    Ok(RowsPage {
        total: f.count,
        rows,
    })
}

// ---------------- 生成语句 ---------------- //

/// 一张表要执行哪些差异，skip 是取消勾选的行的序号；对应的 pick 为 true 时 skip 改为勾选的行，其余的都不执行。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TableSel {
    pub index: usize,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub skip_insert: Vec<u64>,
    pub skip_update: Vec<u64>,
    pub skip_delete: Vec<u64>,
    pub pick_insert: bool,
    pub pick_update: bool,
    pub pick_delete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecOptions {
    /// 在一个事务里执行，出错停止时全部回滚。
    pub transaction: bool,
    pub continue_on_error: bool,
    /// 执行时关闭外键检查（MySQL、SQLite）。
    pub disable_fk_checks: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        ExecOptions {
            transaction: true,
            continue_on_error: false,
            disable_fk_checks: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecReq {
    pub tables: Vec<TableSel>,
    pub options: ExecOptions,
}

struct Sel {
    on: [bool; 3],
    /// pick 为 false 时是不执行的行，为 true 时是要执行的行。
    rows: [HashSet<u64>; 3],
    pick: [bool; 3],
}

impl Sel {
    fn includes(&self, op: Op, index: u64) -> bool {
        self.rows[op.slot()].contains(&index) == self.pick[op.slot()]
    }
}

/// 一条语句和它涉及的行，出错且继续时逐行重试。
struct Batch {
    table: usize,
    op: Op,
    records: Vec<Record>,
    sql: String,
}

/// 按“先删除、再修改、最后新增”的顺序读出差异，拼成语句。
struct Planner<'a> {
    data: &'a SyncData,
    sels: HashMap<usize, Sel>,
    steps: Vec<(Op, usize)>,
    step: usize,
    iter: Option<crate::core::sync::diff_file::DiffIter>,
    /// 一次发送的 UPDATE 条数。SQLite 一次只能执行一条；不在事务里又出错停止时，
    /// MySQL 一批里出错之前的语句已经生效，逐条执行才能准确统计。Oracle 由驱动改成数组绑定，
    /// 达梦放在匿名块里（见 [`Executor::batch`]），出错时整批撤销。
    update_rows: usize,
}

fn approx_size(r: &Record) -> usize {
    r.source
        .iter()
        .chain(&r.target)
        .map(|c| match c {
            Cell::Null => 4,
            Cell::Text(s) => s.len() + 3,
            Cell::Bin { hex, .. } => hex.len() + 3,
        })
        .sum()
}

impl<'a> Planner<'a> {
    fn new(data: &'a SyncData, req: &ExecReq) -> Self {
        let sels: HashMap<usize, Sel> = req
            .tables
            .iter()
            .filter(|t| data.tables.get(t.index).is_some_and(|d| d.files.len() == 3))
            .map(|t| {
                let set = |v: &[u64]| v.iter().copied().collect::<HashSet<u64>>();
                (
                    t.index,
                    Sel {
                        on: [t.insert, t.update, t.delete],
                        rows: [
                            set(&t.skip_insert),
                            set(&t.skip_update),
                            set(&t.skip_delete),
                        ],
                        pick: [t.pick_insert, t.pick_update, t.pick_delete],
                    },
                )
            })
            .collect();
        let on = |op: Op, t: usize| {
            sels.get(&t).is_some_and(|s| s.on[op.slot()])
                && data.tables[t].files[op.slot()].count > 0
        };
        let mut steps = Vec::new();
        steps.extend(
            data.order
                .iter()
                .rev()
                .filter(|&&t| on(Op::Delete, t))
                .map(|&t| (Op::Delete, t)),
        );
        steps.extend(
            data.order
                .iter()
                .filter(|&&t| on(Op::Update, t))
                .map(|&t| (Op::Update, t)),
        );
        steps.extend(
            data.order
                .iter()
                .filter(|&&t| on(Op::Insert, t))
                .map(|&t| (Op::Insert, t)),
        );
        let opts = &req.options;
        let update_rows = if data.kind.plsql()
            || (data.kind != DbKind::Sqlite && (opts.transaction || opts.continue_on_error))
        {
            BATCH_ROWS
        } else {
            1
        };
        Planner {
            data,
            sels,
            steps,
            step: 0,
            iter: None,
            update_rows,
        }
    }

    /// 要执行的行数：插入、更新、删除。
    fn totals(&self) -> [u64; 3] {
        let mut out = [0; 3];
        for &(op, t) in &self.steps {
            let count = self.data.tables[t].files[op.slot()].count;
            let sel = &self.sels[&t];
            let listed = sel.rows[op.slot()].iter().filter(|&&i| i < count).count() as u64;
            out[op.slot()] += if sel.pick[op.slot()] {
                listed
            } else {
                count - listed
            };
        }
        out
    }

    /// 有插入的表（PostgreSQL 插入后要重设序列）。
    fn inserted(&self) -> Vec<usize> {
        self.steps
            .iter()
            .filter(|(op, _)| *op == Op::Insert)
            .map(|&(_, t)| t)
            .collect()
    }

    fn writer(&self, t: usize) -> RowSql<'_> {
        let d = &self.data.tables[t];
        RowSql {
            kind: self.data.kind,
            table: &d.table,
            columns: &d.summary.columns,
            values: &d.values,
            types: &d.types,
            key: d.summary.key,
            backslash: self.data.backslash,
            overriding: !d.identity.is_empty(),
        }
    }

    fn sql(&self, t: usize, op: Op, records: &[Record]) -> String {
        let w = self.writer(t);
        match op {
            Op::Insert => w.insert(
                &records
                    .iter()
                    .map(|r| r.source.as_slice())
                    .collect::<Vec<_>>(),
            ),
            Op::Delete => w.delete(
                &records
                    .iter()
                    .map(|r| r.target.as_slice())
                    .collect::<Vec<_>>(),
            ),
            Op::Update => records
                .iter()
                .map(|r| w.update(&r.source, &r.target, &r.changed))
                .collect::<Vec<_>>()
                .join(";\n"),
        }
    }

    fn next(&mut self) -> io::Result<Option<Batch>> {
        loop {
            let Some(&(op, t)) = self.steps.get(self.step) else {
                return Ok(None);
            };
            if self.iter.is_none() {
                self.iter = Some(self.data.tables[t].files[op.slot()].iter()?);
            }
            let iter = self.iter.as_mut().expect("刚打开");
            let sel = &self.sels[&t];
            let mut records = Vec::new();
            let mut bytes = 0;
            for item in iter.by_ref() {
                let (i, r) = item?;
                if !sel.includes(op, i) {
                    continue;
                }
                bytes += approx_size(&r);
                records.push(r);
                let rows = if op == Op::Update {
                    self.update_rows
                } else {
                    BATCH_ROWS
                };
                if records.len() >= rows || bytes >= BATCH_BYTES {
                    break;
                }
            }
            if records.is_empty() {
                self.iter = None;
                self.step += 1;
                continue;
            }
            let sql = self.sql(t, op, &records);
            return Ok(Some(Batch {
                table: t,
                op,
                records,
                sql,
            }));
        }
    }

    fn single(&self, b: &Batch, r: &Record) -> String {
        self.sql(b.table, b.op, std::slice::from_ref(r))
    }
}

/// PostgreSQL 插入了指定的自增值后，把序列设到最大值之后。
fn identity_sql(data: &SyncData, t: usize) -> Vec<String> {
    let d = &data.tables[t];
    let lit = |s: &str| text_literal(DbKind::Postgres, s, false);
    d.identity
        .iter()
        .map(|c| {
            let q = DbKind::Postgres.quote_ident(c);
            format!("SELECT setval(pg_get_serial_sequence({}, {}), COALESCE(MAX({q}), 0) + 1, false) FROM {}", lit(&d.table), lit(c), d.table)
        })
        .collect()
}

/// 达梦、SQL Server 往自增列写入指定的值：开关不结束事务，同时只能对一张表打开。open 是已经打开的表，next 是接下来要插入的表。
fn identity_switch(data: &SyncData, open: &mut Option<usize>, next: Option<usize>) -> Vec<String> {
    let next = next.filter(|&t| {
        matches!(data.kind, DbKind::Dameng | DbKind::Mssql)
            && !data.tables[t].identity_defs.is_empty()
    });
    if *open == next {
        return Vec::new();
    }
    let set = |t: usize, on: bool| design::identity_insert(&data.tables[t].table, on);
    let mut out = Vec::new();
    out.extend(open.map(|t| set(t, false)));
    out.extend(next.map(|t| set(t, true)));
    *open = next;
    out
}

/// Oracle 写入指定的标识列值之前执行。是 DDL，会提交事务，要放在事务外面。
fn identity_open(data: &SyncData, tables: &[usize]) -> Vec<String> {
    if data.kind != DbKind::Oracle {
        return Vec::new();
    }
    let tables = tables.iter().map(|&t| &data.tables[t]);
    tables
        .flat_map(|d| {
            let always = d.identity_defs.iter().filter(|c| c.always);
            always.map(|c| design::identity_open(&d.table, &c.name))
        })
        .collect()
}

/// 写完后恢复标识列原来的写法，并设好下一个值。
fn identity_close(data: &SyncData, tables: &[usize]) -> Vec<String> {
    if data.kind != DbKind::Oracle {
        return Vec::new();
    }
    let tables = tables.iter().map(|&t| &data.tables[t]);
    tables
        .flat_map(|d| {
            let cols = d.identity_defs.iter();
            cols.map(|c| design::identity_close(&d.table, c))
        })
        .collect()
}

fn prelude(kind: DbKind, opts: &ExecOptions) -> Vec<&'static str> {
    let mut v = match kind {
        DbKind::Mysql => vec![
            "SET time_zone = '+00:00'",
            "SET SESSION sql_mode = TRIM(BOTH ',' FROM CONCAT(@@SESSION.sql_mode, ',NO_AUTO_VALUE_ON_ZERO'))",
        ],
        DbKind::Postgres => vec!["SET TIME ZONE 'UTC'"],
        DbKind::Dameng => vec!["SET TIME ZONE '+00:00'"],
        // 日期写成年月日的顺序，不受登录名的语言影响。
        DbKind::Mssql => vec!["SET DATEFORMAT ymd"],
        // 后面几句和会话的默认设置一样，写进脚本后在别处执行也能认出时间的格式。
        DbKind::Oracle => vec![
            "ALTER SESSION SET TIME_ZONE = '+00:00'",
            "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS'",
            "ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF'",
            "ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZR'",
            "ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,'",
        ],
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => vec![],
    };
    if opts.disable_fk_checks {
        match kind {
            DbKind::Mysql => v.push("SET FOREIGN_KEY_CHECKS = 0"),
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => v.push("PRAGMA foreign_keys = OFF"),
            DbKind::Postgres | DbKind::Oracle | DbKind::Dameng | DbKind::Mssql => {}
        }
    }
    v
}

fn postlude(kind: DbKind, opts: &ExecOptions) -> Vec<&'static str> {
    match kind {
        DbKind::Mysql if opts.disable_fk_checks => vec!["SET FOREIGN_KEY_CHECKS = 1"],
        DbKind::Sqlite if opts.disable_fk_checks => vec!["PRAGMA foreign_keys = ON"],
        _ => vec![],
    }
}

/// 写出脚本，超过 limit 字节时停下并返回 true。
fn write_script(
    data: &SyncData,
    req: &ExecReq,
    out: &mut dyn Write,
    limit: usize,
) -> io::Result<bool> {
    let kind = data.kind;
    let opts = &req.options;
    // SQL Server 每条语句单独一个批次，否则整个脚本会作为一个批次编译。
    let end = if kind == DbKind::Mssql {
        ";\nGO\n"
    } else {
        ";\n"
    };
    let mut written = 0usize;
    let mut put = |s: &str| -> io::Result<bool> {
        out.write_all(s.as_bytes())?;
        written += s.len();
        Ok(written <= limit)
    };
    let place = |e: &Endpoint| {
        [e.database.as_str(), e.schema.as_str()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(".")
    };
    put(&format!(
        "-- Rain Data Data Sync\n--\n-- Source: {}\n-- Target: {}\n-- Date: {}\n\n",
        place(&data.source),
        place(&data.target),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    ))?;
    for s in prelude(kind, opts) {
        put(&format!("{s}{end}"))?;
    }
    let mut planner = Planner::new(data, req);
    let inserted = planner.inserted();
    for s in identity_open(data, &inserted) {
        put(&format!("{s}{end}"))?;
    }
    if opts.transaction {
        put(&format!("{}{end}", dml::begin(kind)))?;
    }
    put("\n")?;
    let mut open = None;
    while let Some(b) = planner.next()? {
        for s in identity_switch(data, &mut open, (b.op == Op::Insert).then_some(b.table)) {
            put(&format!("{s}{end}"))?;
        }
        if b.op == Op::Insert && !dml::multi_row_files(kind) {
            for r in &b.records {
                if !put(&format!("{};\n", planner.single(&b, r)))? {
                    return Ok(true);
                }
            }
            continue;
        }
        if !put(&format!("{}{end}", b.sql))? {
            return Ok(true);
        }
    }
    for s in identity_switch(data, &mut open, None) {
        put(&format!("{s}{end}"))?;
    }
    for t in planner.inserted() {
        for s in identity_sql(data, t) {
            put(&format!("{s}{end}"))?;
        }
    }
    if opts.transaction {
        put(&format!("COMMIT{end}"))?;
    }
    for s in identity_close(data, &inserted) {
        put(&format!("{s}{end}"))?;
    }
    for s in postlude(kind, opts) {
        put(&format!("{s}{end}"))?;
    }
    Ok(false)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptPreview {
    pub sql: String,
    /// 脚本太长，只有开头部分。
    pub truncated: bool,
}

pub fn script(syncs: &DataSyncs, id: &str, req: &ExecReq) -> ApiResult<ScriptPreview> {
    let data = syncs.get(id)?;
    let mut buf = Vec::new();
    let truncated =
        write_script(&data, req, &mut buf, PREVIEW_BYTES).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(ScriptPreview {
        sql: String::from_utf8_lossy(&buf).into_owned(),
        truncated,
    })
}

/// 把完整的脚本写到 path：先写临时文件，写完再改名。
pub fn script_save(syncs: &DataSyncs, id: &str, req: &ExecReq, path: &Path) -> ApiResult<()> {
    let data = syncs.get(id)?;
    let part = part_path(path);
    let r = (|| {
        let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(&part)?);
        write_script(&data, req, &mut w, usize::MAX)?;
        w.flush()?;
        drop(w);
        std::fs::rename(&part, path)
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&part);
        return Err(error::FILE_IO.cause(e));
    }
    Ok(())
}

// ---------------- 执行 ---------------- //

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RunEvent {
    /// 要执行的行数。
    Plan {
        insert: u64,
        update: u64,
        delete: u64,
    },
    /// 已执行的行数。
    Progress {
        insert: u64,
        update: u64,
        delete: u64,
        errors: u64,
    },
    Error {
        table: String,
        op: Op,
        sql: String,
        error: ApiError,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub insert: u64,
    pub update: u64,
    pub delete: u64,
    pub errors: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    /// 在事务里执行且出错停止或取消，已全部回滚。
    pub rolled_back: bool,
}

struct Executor<'a> {
    s: &'a mut dyn Session,
    data: &'a SyncData,
    opts: &'a ExecOptions,
    ctl: &'a TaskCtl,
    channel: &'a Channel<RunEvent>,
    throttle: Throttle,
    done: [u64; 3],
    errors: u64,
    halted: bool,
}

impl Executor<'_> {
    fn stopped(&self) -> bool {
        self.halted || self.ctl.stopped()
    }

    /// SQL Server 的类型转换错误会回滚整个事务，保存点也撤销不了：出错继续时每条语句各自提交。
    fn in_tx(&self) -> bool {
        self.opts.transaction && !(self.data.kind == DbKind::Mssql && self.opts.continue_on_error)
    }

    fn progress(&self) {
        let _ = self.channel.send(RunEvent::Progress {
            insert: self.done[0],
            update: self.done[1],
            delete: self.done[2],
            errors: self.errors,
        });
    }

    fn fail(&mut self, t: usize, op: Op, sql: &str, e: DbError) {
        self.errors += 1;
        if e.connection_lost || !self.opts.continue_on_error {
            self.halted = true;
        }
        if self.errors <= MAX_ERRORS {
            let _ = self.channel.send(RunEvent::Error {
                table: self.data.tables[t].summary.target.clone(),
                op,
                sql: snippet(sql),
                error: ApiError {
                    position: None,
                    ..ApiError::from(e)
                },
            });
        }
    }

    /// 执行一条语句；guarded 时用保存点隔开，出错只撤销这一条（PostgreSQL 出错后事务不能继续用）。
    async fn exec(&mut self, sql: &str, guarded: bool) -> Result<(), DbError> {
        if !guarded {
            return self.s.execute(sql, &mut Discard).await;
        }
        let kind = self.data.kind;
        self.s
            .execute(&dml::savepoint(kind, SAVEPOINT), &mut Discard)
            .await?;
        match self.s.execute(sql, &mut Discard).await {
            Ok(()) => match dml::release(kind, SAVEPOINT) {
                Some(sql) => self.s.execute(&sql, &mut Discard).await,
                None => Ok(()),
            },
            Err(e) => {
                if !e.connection_lost {
                    self.s
                        .execute(&dml::rollback_to(kind, SAVEPOINT), &mut Discard)
                        .await?;
                }
                Err(e)
            }
        }
    }

    async fn batch(&mut self, planner: &Planner<'_>, b: &Batch) {
        let guarded = self.in_tx() && self.opts.continue_on_error;
        // 达梦一次只能执行一条语句，多条 UPDATE 放在匿名块里。
        let block = (self.data.kind == DbKind::Dameng && b.op == Op::Update && b.records.len() > 1)
            .then(|| format!("BEGIN\n{};\nEND;", b.sql));
        match self.exec(block.as_deref().unwrap_or(&b.sql), guarded).await {
            Ok(()) => self.done[b.op.slot()] += b.records.len() as u64,
            Err(e) if !self.opts.continue_on_error || e.connection_lost || b.records.len() == 1 => {
                self.fail(b.table, b.op, &b.sql, e)
            }
            Err(_) => {
                for r in &b.records {
                    if self.stopped() {
                        break;
                    }
                    let sql = planner.single(b, r);
                    match self.exec(&sql, guarded).await {
                        Ok(()) => self.done[b.op.slot()] += 1,
                        Err(e) => self.fail(b.table, b.op, &sql, e),
                    }
                }
            }
        }
    }

    async fn run(&mut self, req: &ExecReq) -> ApiResult<bool> {
        let kind = self.data.kind;
        let mut planner = Planner::new(self.data, req);
        let [insert, update, delete] = planner.totals();
        let _ = self.channel.send(RunEvent::Plan {
            insert,
            update,
            delete,
        });
        for sql in prelude(kind, self.opts) {
            self.s.execute(sql, &mut Discard).await?;
        }
        let inserted = planner.inserted();
        for sql in identity_open(self.data, &inserted) {
            self.s.execute(&sql, &mut Discard).await?;
        }
        let tx = self.in_tx();
        if tx {
            self.s.execute(dml::begin(kind), &mut Discard).await?;
        }
        let mut open = None;
        while !self.stopped() {
            let Some(b) = planner.next().map_err(|e| error::FILE_IO.cause(e))? else {
                break;
            };
            let next = (b.op == Op::Insert).then_some(b.table);
            for sql in identity_switch(self.data, &mut open, next) {
                if let Err(e) = self.s.execute(&sql, &mut Discard).await {
                    self.fail(b.table, b.op, &sql, e);
                }
            }
            if self.stopped() {
                break;
            }
            self.batch(&planner, &b).await;
            if self.throttle.ready() {
                self.progress();
            }
        }
        if !self.stopped() {
            for t in planner.inserted() {
                for sql in identity_sql(self.data, t) {
                    if let Err(e) = self.exec(&sql, tx && self.opts.continue_on_error).await {
                        self.fail(t, Op::Insert, &sql, e);
                    }
                }
            }
        }
        let mut rolled_back =
            tx && (self.ctl.stopped() || (self.halted && !self.opts.continue_on_error));
        if tx {
            let end = if rolled_back { "ROLLBACK" } else { "COMMIT" };
            if let Err(e) = self.s.execute(end, &mut Discard).await
                && !rolled_back
            {
                rolled_back = true;
                let t = planner.steps.first().map_or(0, |s| s.1);
                self.fail(t, Op::Insert, end, e);
            }
        }
        // 回滚或停止后也要恢复。
        for sql in identity_close(self.data, &inserted) {
            if let Err(e) = self.s.execute(&sql, &mut Discard).await {
                self.fail(inserted[0], Op::Insert, &sql, e);
            }
        }
        for sql in postlude(kind, self.opts) {
            let _ = self.s.execute(sql, &mut Discard).await;
        }
        if rolled_back {
            self.done = [0; 3];
        }
        self.progress();
        Ok(rolled_back)
    }
}

/// 在目标上执行勾选的差异。
pub async fn run(
    syncs: &DataSyncs,
    pool: &DbPool,
    ctl: &TaskCtl,
    id: &str,
    req: &ExecReq,
    channel: Channel<RunEvent>,
) -> ApiResult<RunResult> {
    let started = Instant::now();
    let data = syncs.get(id)?;
    let conn = pool.conn(&data.target.conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let mut s = pool
        .temp_session(&data.target.conn_id, &data.target.database)
        .await?;
    ctl.set_canceller(s.canceller());
    let mut ex = Executor {
        s: &mut *s,
        data: &data,
        opts: &req.options,
        ctl,
        channel: &channel,
        throttle: Throttle::default(),
        done: [0; 3],
        errors: 0,
        halted: false,
    };
    let r = ex.run(req).await;
    let (done, errors) = (ex.done, ex.errors);
    s.close().await;
    let rolled_back = r?;
    let cancelled = ctl.stopped();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, insert = done[0], update = done[1], delete = done[2], errors, elapsed_ms, cancelled, rolled_back, "数据同步执行结束");
    Ok(RunResult {
        insert: done[0],
        update: done[1],
        delete: done[2],
        errors,
        elapsed_ms,
        cancelled,
        rolled_back,
    })
}
