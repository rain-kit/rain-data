//! 数据传输：把一个数据库（模式）里的表、数据和其他对象复制到另一个数据库或 SQL 文件，源和目标可以是不同类型的数据库。
//!
//! 源在快照事务里读取，经有界通道交给写入方按批写入目标，表再大也只占少量内存。顺序：
//! 删除已有的对象 → 序列、例程 → 建表（不带索引和外键）→ 数据（被引用的表在前）→ 索引、外键 → 自增值 → 视图、触发器、事件。
//! 表以外的对象保存的是数据库自己的定义原文，只在同类型的数据库之间传输。

use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::export::part_path;
use super::pool::DbPool;
use super::sqlfile::Discard;
use super::task::{TaskCtl, Throttle};
use crate::core::db::{
    Canceller, Cell, Column, DbError, DbKind, DbObject, DbResult, ObjRef, ObjectKind, ResultSink,
    Session, query_scalar, query_strings,
};
use crate::core::dump::{self, Content, drop_if_exists, sort_views};
use crate::core::export::is_number;
use crate::core::schema::{ColumnDef, TableDef};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design::{self, TableDdl};
use crate::core::sql::dml::{self, bin_literal, text_literal};
use crate::core::sql::split::{finish, split};
use crate::core::sync::convert::{ColumnMap, ConvertOptions, NameCase, convert_table, drop_spaces};
use crate::core::sync::diff::requalify;
use crate::core::sync::schema::{ObjectDef, read_schema, table_order};
use crate::core::sync::type_map::{Conv, Family, family, value_conv};
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Msg;

/// 一条 INSERT 最多的字节数，行数由选项决定。
const BATCH_BYTES: usize = 1 << 20;
/// 每张表最多记录的出错行数。
const ROW_ERRORS: u64 = 100;
/// 结果里最多带回的日志条数，超过的只经 Channel 推送。
const MAX_ENTRIES: usize = 5000;
const SAVEPOINT: &str = "rd_transfer";
const READ_SAVEPOINT: &str = "rd_read";

/// 源：连接、数据库和模式。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Endpoint {
    pub conn_id: String,
    pub database: String,
    pub schema: String,
}

/// 目标：连接上的数据库（模式），或 SQL 文件。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TargetSpec {
    /// 为空时写入 SQL 文件。
    pub conn_id: String,
    pub database: String,
    pub schema: String,
    pub path: String,
    /// SQL 文件的方言。
    pub kind: Option<DbKind>,
}

/// 单张表的设置。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TableOpt {
    pub name: String,
    /// 目标表名，为空时按名称大小写选项取源表名。
    pub target: String,
    /// 只复制满足条件的行：WHERE 后面的部分。
    pub filter: String,
    /// 指定的目标列类型，按源列名。
    pub types: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TransferOptions {
    pub content: Content,
    /// 目标中没有的表新建。
    pub create: bool,
    /// 创建前删除目标中已有的同名对象。
    pub drop: bool,
    /// 写入已有的表前清空它。
    pub empty: bool,
    pub indexes: bool,
    pub foreign_keys: bool,
    pub name_case: NameCase,
    pub batch_rows: usize,
    /// 每张表的数据在一个事务里写入，出错停止时回滚这张表。
    pub transaction: bool,
    pub continue_on_error: bool,
    /// 写入时关闭外键检查（MySQL、SQLite）。
    pub disable_fk_checks: bool,
    /// 数据写完再建索引，速度更快。
    pub indexes_after_data: bool,
}

impl Default for TransferOptions {
    fn default() -> Self {
        TransferOptions {
            content: Content::Both,
            create: true,
            drop: false,
            empty: false,
            indexes: true,
            foreign_keys: true,
            name_case: NameCase::Keep,
            batch_rows: 10000,
            transaction: true,
            continue_on_error: false,
            disable_fk_checks: true,
            indexes_after_data: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TransferReq {
    pub source: Endpoint,
    pub target: TargetSpec,
    /// 要传输的对象，为空时传输全部。
    pub objects: Vec<ObjRef>,
    pub tables: Vec<TableOpt>,
    pub options: TransferOptions,
}

/// 预览字段映射。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapReq {
    pub source: Endpoint,
    pub target_kind: DbKind,
    /// 目标连接，写成文件时为空。
    #[serde(default)]
    pub target_conn_id: String,
    #[serde(default)]
    pub target_schema: String,
    /// 要预览的表，target 和 types 为当前的设置。
    pub tables: Vec<TableOpt>,
    #[serde(default)]
    pub options: TransferOptions,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableMap {
    pub name: String,
    pub target: String,
    pub columns: Vec<ColumnMap>,
    pub warnings: Vec<Msg>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TableState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// 毫秒时间戳。
    pub time: i64,
    pub level: Level,
    pub msg: Msg,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTable {
    pub name: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TransferEvent {
    /// 开始写入：要处理的表（按处理顺序）和其他对象的数量。
    Plan {
        tables: Vec<PlanTable>,
        objects: usize,
    },
    Table {
        index: usize,
        state: TableState,
        rows: u64,
        total: Option<u64>,
        errors: u64,
        elapsed_ms: u64,
    },
    Log {
        entry: LogEntry,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferResult {
    pub tables: usize,
    pub objects: usize,
    pub rows: u64,
    pub errors: u64,
    pub warnings: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    pub log: Vec<LogEntry>,
}

/// 一张表的传输计划：源定义、转换后的目标定义和列对应关系。
struct TablePlan {
    source: TableDef,
    target: TableDef,
    columns: Vec<ColumnMap>,
    warnings: Vec<Msg>,
    filter: String,
}

/// 对象种类的名称，作为嵌套消息由前端翻译。
fn kind_msg(kind: ObjectKind) -> Msg {
    match kind {
        ObjectKind::Table => msg!("obj.kind.table", "表"),
        ObjectKind::View => msg!("obj.kind.view", "视图"),
        ObjectKind::MaterializedView => msg!("obj.kind.materializedView", "物化视图"),
        ObjectKind::Function => msg!("obj.kind.function", "函数"),
        ObjectKind::Procedure => msg!("obj.kind.procedure", "存储过程"),
        ObjectKind::Trigger => msg!("obj.kind.trigger", "触发器"),
        ObjectKind::Event => msg!("obj.kind.event", "事件"),
        ObjectKind::Sequence => msg!("obj.kind.sequence", "序列"),
        ObjectKind::Package => msg!("obj.kind.package", "包"),
        ObjectKind::Type => msg!("obj.kind.type", "类型"),
        ObjectKind::Synonym => msg!("obj.kind.synonym", "同义词"),
        ObjectKind::Dictionary => msg!("obj.kind.dictionary", "字典"),
    }
}

/// SQLite 没有声明类型的列：按前 1000 个非空值的存储类型推断。
async fn infer_sqlite_types(s: &mut dyn Session, database: &str, t: &mut TableDef) {
    let table = DbKind::Sqlite.qualified(database, "", &t.name);
    for c in t
        .columns
        .iter_mut()
        .filter(|c| c.data_type.trim().is_empty())
    {
        let col = DbKind::Sqlite.quote_ident(&c.name);
        let sql = format!(
            "SELECT DISTINCT typeof({col}) FROM (SELECT {col} FROM {table} WHERE {col} IS NOT NULL LIMIT 1000)"
        );
        let types: Vec<String> = match query_strings(s, &sql).await {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|r| r.into_iter().next().flatten())
                .collect(),
            Err(_) => continue,
        };
        let all = |allowed: &[&str]| {
            !types.is_empty() && types.iter().all(|t| allowed.contains(&t.as_str()))
        };
        c.data_type = if all(&["integer"]) {
            "INTEGER"
        } else if all(&["integer", "real"]) {
            "REAL"
        } else if all(&["blob"]) {
            "BLOB"
        } else {
            "TEXT"
        }
        .into();
    }
}

/// 源表对应的目标表名。
fn target_of(opts: &TransferOptions, table_opts: &[TableOpt], name: &str) -> String {
    match table_opts
        .iter()
        .find(|t| t.name == name)
        .map(|t| t.target.trim())
        .filter(|t| !t.is_empty())
    {
        Some(t) => t.to_string(),
        None => opts.name_case.apply(name),
    }
}

/// 转换各表的定义。defs 按 table_order 排好序；used 是目标里已有的索引、约束等名称（小写）。
#[allow(clippy::too_many_arguments)]
fn plan(
    from: DbKind,
    to: DbKind,
    defs: Vec<TableDef>,
    opts: &TransferOptions,
    table_opts: &[TableOpt],
    keep_index_sql: bool,
    char_length: bool,
    mut used: HashSet<String>,
) -> Vec<TablePlan> {
    let opt = |name: &str| table_opts.iter().find(|t| t.name == name);
    let target_name = |name: &str| target_of(opts, table_opts, name);
    let names: Vec<(String, String)> = defs
        .iter()
        .map(|t| (t.name.clone(), target_name(&t.name)))
        .collect();
    let rename = |n: &str| {
        names
            .iter()
            .find(|(s, _)| s == n)
            .or_else(|| names.iter().find(|(s, _)| s.eq_ignore_ascii_case(n)))
            .map_or_else(|| opts.name_case.apply(n), |(_, t)| t.clone())
    };
    let copts = ConvertOptions {
        name_case: opts.name_case,
        indexes: opts.indexes,
        foreign_keys: opts.foreign_keys,
        keep_index_sql,
        char_length,
    };
    let empty = HashMap::new();
    let mut plans: Vec<TablePlan> = defs
        .into_iter()
        .map(|t| {
            let o = opt(&t.name);
            let target = target_name(&t.name);
            let c = convert_table(
                from,
                to,
                &t,
                &target,
                &copts,
                o.map_or(&empty, |o| &o.types),
                &rename,
                &mut used,
            );
            TablePlan {
                filter: o.map(|o| o.filter.trim().to_string()).unwrap_or_default(),
                source: t,
                target: c.table,
                columns: c.columns,
                warnings: c.warnings,
            }
        })
        .collect();
    if from != to {
        align_foreign_keys(to, &mut plans, table_opts);
    }
    plans
}

/// 外键两边的整数列类型要一致（MySQL 要求），引用方改成被引用列的类型。用户指定了类型的列不改。
fn align_foreign_keys(to: DbKind, plans: &mut [TablePlan], table_opts: &[TableOpt]) {
    let mut changes: Vec<(usize, String, String)> = Vec::new();
    for (i, p) in plans.iter().enumerate() {
        for fk in p
            .target
            .foreign_keys
            .iter()
            .filter(|f| f.ref_schema.is_empty())
        {
            let Some(r) = plans.iter().find(|r| r.target.name == fk.ref_table) else {
                continue;
            };
            for (col, ref_col) in fk.columns.iter().zip(&fk.ref_columns) {
                let (Some(c), Some(rc)) = (
                    p.target.columns.iter().find(|c| &c.name == col),
                    r.target.columns.iter().find(|c| &c.name == ref_col),
                ) else {
                    continue;
                };
                if c.data_type != rc.data_type
                    && family(to, &c.data_type) == Family::Integer
                    && family(to, &rc.data_type) == Family::Integer
                {
                    changes.push((i, col.clone(), rc.data_type.clone()));
                }
            }
        }
    }
    for (i, col, ty) in changes {
        let p = &mut plans[i];
        let Some(m) = p.columns.iter_mut().find(|m| m.target == col) else {
            continue;
        };
        let overridden = table_opts.iter().any(|t| {
            t.name == p.source.name && t.types.get(&m.name).is_some_and(|v| !v.trim().is_empty())
        });
        if overridden {
            continue;
        }
        m.target_type = ty.clone();
        if let Some(c) = p.target.columns.iter_mut().find(|c| c.name == col) {
            c.data_type = ty;
        }
    }
}

/// 按外键排序表的定义。
fn ordered(defs: Vec<TableDef>) -> Vec<TableDef> {
    let order = table_order(&defs);
    let mut slots: Vec<Option<TableDef>> = defs.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|i| slots[i].take().unwrap())
        .collect()
}

/// 读取要预览的表，返回字段映射。
pub async fn map(pool: &DbPool, req: &MapReq) -> ApiResult<Vec<TableMap>> {
    let from = pool.conn(&req.source.conn_id)?.kind;
    let mut s = pool
        .temp_session(&req.source.conn_id, &req.source.database)
        .await?;
    let r = async {
        let mut defs = Vec::new();
        for t in &req.tables {
            if let Some(mut d) = s
                .table_def(&req.source.database, &req.source.schema, &t.name)
                .await?
            {
                if from == DbKind::Sqlite && req.target_kind != DbKind::Sqlite {
                    infer_sqlite_types(&mut *s, &req.source.database, &mut d).await;
                }
                defs.push(d);
            }
        }
        let source = match (from, req.target_kind) {
            (DbKind::Dameng, DbKind::Dameng) => Some(dm_flags(&mut *s).await?),
            _ => None,
        };
        Ok::<_, DbError>((defs, source))
    }
    .await;
    s.close().await;
    let (defs, source) = r?;
    let mut char_length = false;
    if let Some(source) = source {
        let target = if req.target_conn_id.is_empty() {
            None
        } else {
            let mut t = pool.temp_session(&req.target_conn_id, "").await?;
            let r = dm_flags(&mut *t).await;
            t.close().await;
            Some(r?)
        };
        char_length = by_chars(&source, target.as_ref());
    }
    let keep = from == req.target_kind
        && (matches!(from, DbKind::Postgres | DbKind::Mssql)
            || req.source.schema == req.target_schema);
    Ok(plan(
        from,
        req.target_kind,
        defs,
        &req.options,
        &req.tables,
        keep,
        char_length,
        HashSet::new(),
    )
    .into_iter()
    .map(|p| TableMap {
        name: p.source.name,
        target: p.target.name,
        columns: p.columns,
        warnings: p.warnings,
    })
    .collect())
}

/// SQL Server 表定义里带模式名的部分（别名类型、表达式、按原文建的索引）换成目标的模式。
fn requalify_table(t: &mut TableDef, from: &str, to: &str) {
    let change = |s: &mut String| *s = requalify(DbKind::Mssql, s, from, to);
    for c in &mut t.columns {
        change(&mut c.data_type);
        change(&mut c.default);
        change(&mut c.generated);
    }
    t.checks.iter_mut().for_each(|c| change(&mut c.expr));
    t.indexes.iter_mut().for_each(|i| change(&mut i.sql));
}

/// 取消时同时中断源和目标上正在执行的语句。
pub(crate) struct Cancellers(pub(crate) Vec<Arc<dyn Canceller>>);

#[async_trait]
impl Canceller for Cancellers {
    async fn cancel(&self) -> DbResult<()> {
        // 同时发出：等一边停下可能要几秒。
        join_all(self.0.iter().map(|c| c.cancel()))
            .await
            .into_iter()
            .collect()
    }
}

/// 写入的目标。写文件出错按连接断开处理，后面不再写入。
enum Out {
    Db(Box<dyn Session>),
    File(BufWriter<std::fs::File>, DbKind),
}

impl Out {
    async fn exec(&mut self, sql: &str) -> Result<(), DbError> {
        match self {
            Out::Db(s) => s.execute(sql, &mut Discard).await,
            // Oracle 的删除语句放在匿名块里，见 dump::drop_if_exists。
            Out::File(w, _) if sql.starts_with("BEGIN\n") => w
                .write_all(finish(sql, DbKind::Oracle).as_bytes())
                .and_then(|_| w.write_all(b"\n"))
                .map_err(|e| DbError::lost(e.to_string())),
            // 每条语句单独一个批次，否则整个文件会作为一个批次编译。
            Out::File(w, DbKind::Mssql) => w
                .write_all(sql.as_bytes())
                .and_then(|_| w.write_all(b";\nGO\n"))
                .map_err(|e| DbError::lost(e.to_string())),
            Out::File(w, _) => w
                .write_all(sql.as_bytes())
                .and_then(|_| w.write_all(b";\n"))
                .map_err(|e| DbError::lost(e.to_string())),
        }
    }

    fn write_raw(&mut self, text: &str) -> Result<(), DbError> {
        match self {
            Out::File(w, _) => w
                .write_all(text.as_bytes())
                .map_err(|e| DbError::lost(e.to_string())),
            Out::Db(_) => Ok(()),
        }
    }

    fn session(&mut self) -> Option<&mut dyn Session> {
        match self {
            Out::Db(s) => Some(&mut **s),
            Out::File(..) => None,
        }
    }
}

/// 读取一张表的数据，按批交给写入方。
struct Reader {
    tx: mpsc::Sender<Vec<Vec<Cell>>>,
    first_set: bool,
}

#[async_trait]
impl ResultSink for Reader {
    fn binary_limit(&self) -> usize {
        usize::MAX
    }

    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool {
        self.first_set && self.tx.send(rows).await.is_ok()
    }

    async fn done(&mut self, _affected: Option<u64>) {
        self.first_set = false;
    }
}

/// 正在写入的一张表。
struct TableWrite {
    index: usize,
    name: String,
    head: String,
    convs: Vec<Conv>,
    families: Vec<Family>,
    /// 目标列的类型。
    types: Vec<String>,
    batch: Vec<String>,
    bytes: usize,
    /// 已读取的行数，出错时据此报告行号。
    read: u64,
    rows: u64,
    total: Option<u64>,
    errors: u64,
    started: Instant,
    in_tx: bool,
}

/// 对象名称区分大小写。达梦要看实例的设置，连上目标后再确定。
fn exact_names(kind: DbKind) -> bool {
    kind == DbKind::Postgres || kind.plsql()
}

/// 达梦实例建库时定下的设置。
struct DmFlags {
    case_sensitive: bool,
    /// 0 是 GB18030，1 是 UTF-8，2 是 EUC-KR。
    charset: String,
}

async fn dm_flags(s: &mut dyn Session) -> DbResult<DmFlags> {
    let rows = query_strings(
        s,
        "SELECT SF_GET_CASE_SENSITIVE_FLAG(), SF_GET_UNICODE_FLAG()",
    )
    .await?;
    let get = |i: usize| rows.first()?.get(i)?.clone();
    Ok(DmFlags {
        case_sensitive: get(0).is_none_or(|v| v != "0"),
        charset: get(1).unwrap_or_default(),
    })
}

/// 字符集不同时，同样的字节长度放不下同样的文本，要按字符数建列。写成文件时不知道目标的字符集。
fn by_chars(source: &DmFlags, target: Option<&DmFlags>) -> bool {
    match target {
        Some(t) => source.charset != t.charset,
        None => source.charset != "1",
    }
}

struct Engine<'a> {
    out: Out,
    from: DbKind,
    to: DbKind,
    source: &'a Endpoint,
    target: &'a TargetSpec,
    opts: &'a TransferOptions,
    ctl: &'a TaskCtl,
    channel: Channel<TransferEvent>,
    throttle: Throttle,
    backslash: bool,
    /// 目标的对象名称区分大小写。
    exact: bool,
    existing: Vec<DbObject>,
    log: Vec<LogEntry>,
    errors: u64,
    warnings: u64,
    rows: u64,
    tables_done: usize,
    objects_done: usize,
    /// 已有的目标表在写入前一起清空过了。
    emptied: bool,
    /// 出错且不继续，或连接断开，后面的步骤不再执行。
    halted: bool,
}

impl Engine<'_> {
    fn file(&self) -> bool {
        matches!(self.out, Out::File(..))
    }

    fn scope(&self) -> Scope<'_> {
        // 写文件时不带库名，在哪个库里执行就写入哪个库；PostgreSQL、SQL Server 带上模式。
        let database = if self.file() {
            ""
        } else {
            self.target.database.as_str()
        };
        Scope {
            kind: self.to,
            database,
            schema: &self.target.schema,
        }
    }

    fn tname(&self, name: &str) -> String {
        self.scope().name(name)
    }

    fn sname(&self, name: &str) -> String {
        self.from
            .qualified(&self.source.database, &self.source.schema, name)
    }

    fn lit(&self, s: &str) -> String {
        text_literal(self.to, s, self.backslash)
    }

    fn stopped(&self) -> bool {
        self.halted || self.ctl.stopped()
    }

    fn entry(&mut self, level: Level, msg: Msg, sql: Option<&str>, error: Option<DbError>) {
        match level {
            Level::Warn => self.warnings += 1,
            Level::Error => self.errors += 1,
            Level::Info => {}
        }
        let entry = LogEntry {
            time: chrono::Utc::now().timestamp_millis(),
            level,
            msg,
            sql: sql.map(super::sqlfile::snippet),
            error: error.map(|e| {
                let mut e = ApiError::from(e);
                e.position = None;
                e
            }),
        };
        let _ = self.channel.send(TransferEvent::Log {
            entry: entry.clone(),
        });
        if self.log.len() < MAX_ENTRIES {
            self.log.push(entry);
        }
    }

    fn info(&mut self, msg: Msg) {
        self.entry(Level::Info, msg, None, None);
    }

    /// 记录出错。不继续或连接断开时停止后面的步骤。
    fn fail(&mut self, msg: Msg, sql: &str, e: DbError) {
        if e.connection_lost || !self.opts.continue_on_error {
            self.halted = true;
        }
        self.entry(Level::Error, msg, Some(sql), Some(e));
    }

    fn table_event(&self, w: &TableWrite, state: TableState) {
        let _ = self.channel.send(TransferEvent::Table {
            index: w.index,
            state,
            rows: w.rows,
            total: w.total,
            errors: w.errors,
            elapsed_ms: w.started.elapsed().as_millis() as u64,
        });
    }

    fn state(&self, index: usize, state: TableState) {
        let _ = self.channel.send(TransferEvent::Table {
            index,
            state,
            rows: 0,
            total: None,
            errors: 0,
            elapsed_ms: 0,
        });
    }

    /// 执行一组语句，出错时记录并返回 false。
    async fn run_all(&mut self, stmts: &[String], msg: impl Fn() -> Msg) -> bool {
        for sql in stmts {
            if self.ctl.stopped() {
                return false;
            }
            if let Err(e) = self.out.exec(sql).await {
                self.fail(msg(), sql, e);
                return false;
            }
        }
        true
    }

    /// 目标里同名的对象：PostgreSQL、Oracle 区分大小写，达梦看实例的设置，其他数据库不区分。
    fn find_existing(&self, kinds: &[ObjectKind], name: &str) -> Option<String> {
        let list = || self.existing.iter().filter(|o| kinds.contains(&o.kind));
        list()
            .find(|o| o.name == name)
            .or_else(|| {
                (!self.exact)
                    .then(|| list().find(|o| o.name.eq_ignore_ascii_case(name)))
                    .flatten()
            })
            .map(|o| o.name.clone())
    }

    async fn setup_source(&mut self, src: &mut dyn Session, snapshot: bool) -> DbResult<()> {
        let mut stmts: Vec<&str> = match self.from {
            DbKind::Mysql => vec![
                "SET SESSION net_write_timeout = 3600",
                "SET time_zone = '+00:00'",
            ],
            DbKind::Postgres => vec!["SET TIME ZONE 'UTC'", "SET extra_float_digits = 3"],
            // 时区写成偏移，其他数据库不一定认识地区名。
            DbKind::Oracle if self.to != DbKind::Oracle => vec![
                "ALTER SESSION SET TIME_ZONE = '+00:00'",
                "ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'",
            ],
            DbKind::Oracle => vec!["ALTER SESSION SET TIME_ZONE = '+00:00'"],
            DbKind::Dameng => vec!["SET TIME ZONE '+00:00'"],
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse
            | DbKind::Mssql => vec![],
        };
        if snapshot {
            stmts.extend_from_slice(match self.from {
                DbKind::Mysql => &[
                    "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                    "START TRANSACTION WITH CONSISTENT SNAPSHOT",
                ][..],
                DbKind::Postgres => &["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"][..],
                DbKind::Oracle => &["SET TRANSACTION READ ONLY"][..],
                DbKind::Dameng => &["SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"][..],
                DbKind::Mssql => &[crate::core::sql::dml::MSSQL_SNAPSHOT][..],
                DbKind::Sqlite
                | DbKind::Redis
                | DbKind::Elasticsearch
                | DbKind::Opensearch
                | DbKind::Clickhouse => &["BEGIN"][..],
            });
        }
        for sql in stmts {
            src.execute(sql, &mut Discard).await?;
        }
        Ok(())
    }

    /// 定义里可能有不带模式名的对象（源模式在 search_path 里时），要先在目标模式里找。
    fn search_path(&self) -> Option<String> {
        (self.to == DbKind::Postgres && !self.target.schema.is_empty()).then(|| {
            format!(
                "SET search_path TO {}, public",
                self.to.quote_ident(&self.target.schema)
            )
        })
    }

    /// 源的定义原文换成目标的库名（模式名），否则会在源的位置创建对象。
    fn object_ddl(&self, o: &ObjectDef) -> String {
        match self.to {
            DbKind::Mysql | DbKind::Oracle | DbKind::Dameng => requalify(
                self.to,
                &o.ddl,
                &self.source.database,
                if self.file() {
                    ""
                } else {
                    &self.target.database
                },
            ),
            DbKind::Postgres | DbKind::Mssql => {
                requalify(self.to, &o.ddl, &self.source.schema, &self.target.schema)
            }
            _ => o.ddl.clone(),
        }
    }

    /// 目标里不能再用的索引（MySQL 是外键）名称，小写；要删除重建的表的不算。
    async fn used_names(&mut self, recreated: &HashSet<String>) -> DbResult<HashSet<String>> {
        let sql = match self.to {
            DbKind::Mysql => format!(
                "SELECT CONSTRAINT_NAME, TABLE_NAME FROM information_schema.TABLE_CONSTRAINTS \
                 WHERE CONSTRAINT_SCHEMA = {} AND CONSTRAINT_TYPE = 'FOREIGN KEY'",
                self.lit(&self.target.database)
            ),
            DbKind::Postgres => format!(
                "SELECT c.relname::text, COALESCE(t.relname, c.relname)::text FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_index i ON i.indexrelid = c.oid LEFT JOIN pg_class t ON t.oid = i.indrelid \
                 WHERE n.nspname = {}",
                self.lit(&self.target.schema)
            ),
            DbKind::Oracle | DbKind::Dameng => format!(
                "SELECT index_name, table_name FROM all_indexes WHERE owner = {0} \
                 UNION ALL SELECT constraint_name, table_name FROM all_constraints WHERE owner = {0}",
                self.lit(&self.target.database)
            ),
            // 约束和表、视图等共用一套名称。
            DbKind::Mssql => format!(
                "SELECT o.name, COALESCE(OBJECT_NAME(o.parent_object_id), o.name) FROM sys.objects o \
                 WHERE o.schema_id = SCHEMA_ID({})",
                self.lit(&self.target.schema)
            ),
            _ => {
                let db = if self.target.database.is_empty() {
                    "main"
                } else {
                    &self.target.database
                };
                format!(
                    "SELECT name, tbl_name FROM {}.sqlite_master",
                    self.to.quote_ident(db)
                )
            }
        };
        let Some(s) = self.out.session() else {
            return Ok(HashSet::new());
        };
        Ok(query_strings(s, &sql)
            .await?
            .into_iter()
            .filter_map(|r| {
                let mut it = r.into_iter().flatten();
                let (name, table) = (it.next()?, it.next()?);
                (!recreated.contains(&table.to_lowercase())).then(|| name.to_lowercase())
            })
            .collect())
    }

    async fn setup_target(&mut self) -> DbResult<()> {
        let to = self.to;
        if self.file() {
            let mut h = format!(
                "-- Rain Data Data Transfer\n--\n-- Source database: {}\n",
                self.source.database
            );
            if !self.source.schema.is_empty() {
                h.push_str(&format!("-- Source schema: {}\n", self.source.schema));
            }
            h.push_str(&format!(
                "-- Date: {}\n\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            ));
            h.push_str(&dump::preamble(to, true, &self.target.schema));
            if let Some(sql) = self.search_path() {
                h.push_str(&format!("{sql};\n\n"));
            }
            return self.out.write_raw(&h);
        }
        let mut stmts: Vec<&str> = match to {
            DbKind::Mysql => vec![
                "SET time_zone = '+00:00'",
                "SET SESSION sql_mode = TRIM(BOTH ',' FROM CONCAT(@@SESSION.sql_mode, ',NO_AUTO_VALUE_ON_ZERO'))",
            ],
            DbKind::Postgres => vec![
                "SET TIME ZONE 'UTC'",
                "SET check_function_bodies = false",
                "SET client_min_messages = warning",
            ],
            DbKind::Oracle => vec!["ALTER SESSION SET TIME_ZONE = '+00:00'"],
            DbKind::Dameng => vec!["SET TIME ZONE '+00:00'"],
            DbKind::Mssql => vec!["SET DATEFORMAT ymd"],
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => vec![],
        };
        if self.opts.disable_fk_checks {
            match to {
                DbKind::Mysql => stmts.push("SET FOREIGN_KEY_CHECKS = 0"),
                DbKind::Sqlite
                | DbKind::Redis
                | DbKind::Elasticsearch
                | DbKind::Opensearch
                | DbKind::Clickhouse => stmts.push("PRAGMA foreign_keys = OFF"),
                DbKind::Postgres | DbKind::Oracle | DbKind::Dameng | DbKind::Mssql => {}
            }
        }
        let (database, schema) = (self.target.database.clone(), self.target.schema.clone());
        let search_path = self.search_path();
        stmts.extend(search_path.as_deref());
        let s = self.out.session().expect("目标是数据库");
        for sql in stmts {
            s.execute(sql, &mut Discard).await?;
        }
        let backslash = to != DbKind::Mysql
            || !query_scalar(s, "SELECT @@SESSION.sql_mode")
                .await?
                .contains("NO_BACKSLASH_ESCAPES");
        let existing = s.objects(&database, &schema).await?;
        self.backslash = backslash;
        self.existing = existing;
        Ok(())
    }

    /// 删除目标中已有的、要重新创建的视图和表：视图在前，表按引用关系从子表开始。
    async fn drop_existing(&mut self, plans: &[TablePlan], views: &[&ObjectDef]) -> HashSet<usize> {
        let mut dropped = HashSet::new();
        let view_kinds = [ObjectKind::View, ObjectKind::MaterializedView];
        for v in views.iter().rev() {
            let name = if self.file() {
                Some(v.name.clone())
            } else {
                self.find_existing(&view_kinds, &v.name)
            };
            let Some(name) = name else { continue };
            let o = ObjRef {
                name: name.clone(),
                ..v.obj_ref()
            };
            let sql = drop_if_exists(self.to, &o, &|n| self.tname(n), false);
            self.info(msg!("transfer.log.drop", "删除 {name}", name = &name));
            if let Err(e) = self.out.exec(&sql).await {
                self.fail(
                    msg!("transfer.log.dropFailed", "删除 {name} 失败", name = &name),
                    &sql,
                    e,
                );
                if self.halted {
                    return dropped;
                }
            }
        }
        for (i, p) in plans.iter().enumerate().rev() {
            if self.ctl.stopped() {
                break;
            }
            let name = if self.file() {
                Some(p.target.name.clone())
            } else {
                self.find_existing(&[ObjectKind::Table], &p.target.name)
            };
            let Some(name) = name else { continue };
            let o = ObjRef {
                kind: ObjectKind::Table,
                name: name.clone(),
                table: String::new(),
                args: String::new(),
            };
            // PostgreSQL 有视图依赖这张表时不能直接删除，依赖它的对象一起删除。
            let sql = drop_if_exists(self.to, &o, &|n| self.tname(n), true);
            self.info(msg!("transfer.log.drop", "删除 {name}", name = &name));
            match self.out.exec(&sql).await {
                Ok(()) => {
                    dropped.insert(i);
                }
                Err(e) => {
                    self.fail(
                        msg!("transfer.log.dropFailed", "删除 {name} 失败", name = &name),
                        &sql,
                        e,
                    );
                    if self.halted {
                        break;
                    }
                }
            }
        }
        dropped
    }

    /// 删除目标里已有的自定义类型：从用到别的类型的开始删，用到它们的表已经删除。
    async fn drop_types(&mut self, types: &[&ObjectDef]) {
        for o in types.iter().rev() {
            if self.halted || self.ctl.stopped() {
                return;
            }
            let name = if self.file() {
                Some(o.name.clone())
            } else {
                self.find_existing(&[ObjectKind::Type], &o.name)
            };
            let Some(name) = name else { continue };
            let r = ObjRef {
                name: name.clone(),
                ..o.obj_ref()
            };
            let sql = drop_if_exists(self.to, &r, &|n| self.tname(n), false);
            self.info(msg!("transfer.log.drop", "删除 {name}", name = &name));
            if let Err(e) = self.out.exec(&sql).await {
                self.fail(
                    msg!("transfer.log.dropFailed", "删除 {name} 失败", name = &name),
                    &sql,
                    e,
                );
            }
        }
    }

    /// 创建表以外的对象（只在同类型数据库之间），返回是否创建了。
    async fn create_object(&mut self, o: &ObjectDef) -> bool {
        if self.stopped() {
            return false;
        }
        let name = o.name.clone();
        if self.from != self.to {
            self.entry(
                Level::Warn,
                msg!(
                    "transfer.log.skipObject",
                    "{kind} {name} 不能在不同类型的数据库之间传输，已跳过",
                    kind = kind_msg(o.kind),
                    name = &name
                ),
                None,
                None,
            );
            return false;
        }
        let kinds = match o.kind {
            ObjectKind::View | ObjectKind::MaterializedView => {
                vec![ObjectKind::View, ObjectKind::MaterializedView]
            }
            ObjectKind::Function | ObjectKind::Procedure => {
                vec![ObjectKind::Function, ObjectKind::Procedure]
            }
            k => vec![k],
        };
        // 视图和自定义类型已经在前面删除。
        let predropped = matches!(
            o.kind,
            ObjectKind::View | ObjectKind::MaterializedView | ObjectKind::Type
        );
        if self.file() {
            if self.opts.drop && !predropped {
                let sql = drop_if_exists(self.to, &o.obj_ref(), &|n| self.tname(n), false);
                let _ = self.out.exec(&sql).await;
            }
        } else if let Some(existing) = self.find_existing(&kinds, &o.name) {
            if !self.opts.drop {
                self.entry(
                    Level::Warn,
                    msg!(
                        "transfer.log.objectExists",
                        "目标中已有 {name}，跳过",
                        name = &existing
                    ),
                    None,
                    None,
                );
                return false;
            }
            if !predropped {
                let r = ObjRef {
                    name: existing.clone(),
                    ..o.obj_ref()
                };
                let sql = drop_if_exists(self.to, &r, &|n| self.tname(n), false);
                self.info(msg!("transfer.log.drop", "删除 {name}", name = &existing));
                if let Err(e) = self.out.exec(&sql).await {
                    self.fail(
                        msg!(
                            "transfer.log.dropFailed",
                            "删除 {name} 失败",
                            name = &existing
                        ),
                        &sql,
                        e,
                    );
                    return false;
                }
            }
        }
        self.info(msg!(
            "transfer.log.createObject",
            "创建{kind} {name}",
            kind = kind_msg(o.kind),
            name = &name
        ));
        let ddl = self.object_ddl(o);
        if self.file() {
            let ddl = if self.to == DbKind::Mssql {
                finish(&ddl, self.to)
            } else {
                ddl.trim_end().to_string()
            };
            if let Err(e) = self.out.write_raw(&format!("{ddl}\n\n")) {
                self.fail(
                    msg!(
                        "transfer.log.objectFailed",
                        "创建 {name} 失败",
                        name = &name
                    ),
                    "",
                    e,
                );
            }
            self.objects_done += 1;
            return true;
        }
        let stmts: Vec<String> = split(&ddl, self.to)
            .iter()
            .map(|s| s.text(&ddl).to_string())
            .collect();
        let ok = self
            .run_all(&stmts, || {
                msg!(
                    "transfer.log.objectFailed",
                    "创建 {name} 失败",
                    name = &name
                )
            })
            .await;
        if ok {
            self.objects_done += 1;
        }
        ok
    }

    /// 转换后的建表语句，出错时记录。
    fn table_ddl(&mut self, p: &TablePlan) -> Option<TableDdl> {
        // Oracle 的标识列先建成可以写入指定的值，数据写完再恢复，见 copy_data。
        let open =
            (self.to == DbKind::Oracle && self.opts.content != Content::Structure).then(|| {
                let mut t = p.target.clone();
                if t.temporary.is_empty() {
                    t.columns.iter_mut().for_each(|c| c.always = false);
                }
                t
            });
        match design::create_table_parts(self.scope(), open.as_ref().unwrap_or(&p.target)) {
            Ok(d) => Some(d),
            Err(m) => {
                let name = p.target.name.clone();
                self.halted |= !self.opts.continue_on_error;
                self.entry(
                    Level::Error,
                    msg!(
                        "transfer.log.tableInvalid",
                        "无法生成表 {name} 的建表语句：{detail}",
                        name = &name,
                        detail = m
                    ),
                    None,
                    None,
                );
                None
            }
        }
    }

    fn value(&self, c: Cell, fam: Family, ty: &str, s: &mut String) {
        match c {
            Cell::Null => s.push_str("NULL"),
            Cell::Bin { hex, .. } => s.push_str(&bin_literal(self.to, &hex)),
            Cell::Text(v)
                if (matches!(fam, Family::Integer | Family::Numeric)
                    || (fam == Family::Bool && self.to != DbKind::Postgres))
                    && is_number(&v) =>
            {
                s.push_str(&v)
            }
            Cell::Text(v) => s.push_str(&dml::typed_literal(self.to, ty, &v, self.backslash)),
        }
    }

    async fn exec_guarded(&mut self, sql: &str, savepoint: bool) -> Result<(), DbError> {
        if !savepoint {
            return self.out.exec(sql).await;
        }
        self.out.exec(&dml::savepoint(self.to, SAVEPOINT)).await?;
        match self.out.exec(sql).await {
            Ok(()) => match dml::release(self.to, SAVEPOINT) {
                Some(sql) => self.out.exec(&sql).await,
                None => Ok(()),
            },
            Err(e) => {
                if !e.connection_lost {
                    self.out.exec(&dml::rollback_to(self.to, SAVEPOINT)).await?;
                }
                Err(e)
            }
        }
    }

    fn row_failed(&mut self, w: &mut TableWrite, row: u64, sql: &str, e: DbError) {
        w.errors += 1;
        if e.connection_lost || !self.opts.continue_on_error {
            self.halted = true;
        }
        if w.errors <= ROW_ERRORS {
            let name = w.name.clone();
            self.entry(
                Level::Error,
                msg!(
                    "transfer.log.rowError",
                    "表 {name} 第 {row} 行写入失败",
                    name,
                    row
                ),
                Some(sql),
                Some(e),
            );
        } else {
            self.errors += 1;
        }
    }

    /// 写入积攒的行。出错跳过时整批失败再逐行写入，只跳过出错的行。
    async fn flush(&mut self, w: &mut TableWrite) {
        let rows = std::mem::take(&mut w.batch);
        w.bytes = 0;
        if rows.is_empty() || self.halted {
            return;
        }
        let first = w.read - rows.len() as u64 + 1;
        if self.file() && !dml::multi_row_files(self.to) {
            for (i, r) in rows.iter().enumerate() {
                let sql = format!("{} {r}", w.head);
                if let Err(e) = self.out.exec(&sql).await {
                    self.row_failed(w, first + i as u64, &sql, e);
                    return;
                }
                w.rows += 1;
            }
            return;
        }
        let sql = format!("{}\n{}", w.head, rows.join(",\n"));
        let retry = self.opts.continue_on_error && rows.len() > 1 && !self.file();
        match self.exec_guarded(&sql, retry && w.in_tx).await {
            Ok(()) => {
                w.rows += rows.len() as u64;
                return;
            }
            Err(e) if !retry || e.connection_lost => {
                self.row_failed(w, first, &sql, e);
                return;
            }
            Err(_) => {}
        }
        for (i, r) in rows.iter().enumerate() {
            let sql = format!("{}\n{r}", w.head);
            match self.exec_guarded(&sql, w.in_tx).await {
                Ok(()) => w.rows += 1,
                Err(e) => {
                    self.row_failed(w, first + i as u64, &sql, e);
                    if self.halted {
                        return;
                    }
                }
            }
        }
    }

    async fn write_rows(&mut self, mut rx: mpsc::Receiver<Vec<Vec<Cell>>>, w: &mut TableWrite) {
        // SQL Server 的一条 INSERT 最多 1000 行。
        let max = if self.to == DbKind::Mssql {
            1000
        } else {
            usize::MAX
        };
        let batch_rows = self.opts.batch_rows.clamp(1, max);
        while let Some(rows) = rx.recv().await {
            if self.stopped() {
                break;
            }
            for row in rows {
                let mut s = String::from("(");
                for (i, c) in row.into_iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    let c = w.convs.get(i).copied().unwrap_or_default().apply(c);
                    self.value(
                        c,
                        w.families.get(i).copied().unwrap_or(Family::Other),
                        w.types.get(i).map_or("", String::as_str),
                        &mut s,
                    );
                }
                s.push(')');
                w.read += 1;
                w.bytes += s.len();
                w.batch.push(s);
                if w.batch.len() >= batch_rows || w.bytes >= BATCH_BYTES {
                    self.flush(w).await;
                    if self.stopped() {
                        return;
                    }
                }
            }
            if self.throttle.ready() {
                self.table_event(w, TableState::Running);
            }
        }
        if !self.stopped() {
            self.flush(w).await;
        }
    }

    /// 复制一张表的数据。existed 表示写入目标中已有的表。
    async fn copy_data(
        &mut self,
        src: &mut dyn Session,
        index: usize,
        p: &TablePlan,
        existed: bool,
    ) -> TableState {
        let name = p.target.name.clone();
        let target = self.tname(&name);
        // 目标列：新建的表按转换后的定义，已有的表按目标里实际的列。
        let mut cols: Vec<(&ColumnMap, String, String)> = Vec::new();
        let identity = if existed {
            let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
            let info = match self
                .out
                .session()
                .expect("目标是数据库")
                .columns(&db, &schema, &name)
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    self.fail(
                        msg!(
                            "transfer.log.copyFailed",
                            "复制表 {name} 的数据失败",
                            name = &name
                        ),
                        "",
                        e,
                    );
                    return TableState::Failed;
                }
            };
            for m in p.columns.iter().filter(|m| m.copy) {
                match info
                    .iter()
                    .find(|c| c.name == m.target && !c.generated)
                    .or_else(|| {
                        info.iter()
                            .find(|c| c.name.eq_ignore_ascii_case(&m.target) && !c.generated)
                    }) {
                    Some(c) => cols.push((m, c.name.clone(), c.type_name.clone())),
                    None => self.entry(
                        Level::Warn,
                        msg!(
                            "transfer.log.skipColumn",
                            "目标表 {name} 没有列 {column}，跳过这一列",
                            name = &name,
                            column = &m.target
                        ),
                        None,
                        None,
                    ),
                }
            }
            info.iter().any(|c| c.auto_increment)
        } else {
            for m in p.columns.iter().filter(|m| m.copy) {
                let ty = p
                    .target
                    .columns
                    .iter()
                    .find(|c| c.name == m.target)
                    .map_or("", |c| c.data_type.as_str());
                cols.push((m, m.target.clone(), ty.to_string()));
            }
            p.target.columns.iter().any(|c| c.auto_increment)
        };
        if cols.is_empty() {
            return TableState::Done;
        }
        let source = self.sname(&p.source.name);
        let only = if self.from == DbKind::Postgres {
            "ONLY "
        } else {
            ""
        };
        let filter = if p.filter.is_empty() {
            String::new()
        } else {
            format!(" WHERE ({})", p.filter)
        };
        let select = format!(
            "SELECT {} FROM {only}{source}{filter}",
            cols.iter()
                .map(|(m, ..)| self.from.quote_ident(&m.name))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let overriding = if self.to == DbKind::Postgres && identity {
            " OVERRIDING SYSTEM VALUE"
        } else {
            ""
        };
        let head = format!(
            "INSERT INTO {target} ({}){overriding} VALUES",
            cols.iter()
                .map(|(_, n, _)| self.to.quote_ident(n))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let cols_named: Vec<String> = cols.iter().map(|(_, n, _)| n.clone()).collect();
        let pg_src = self.from == DbKind::Postgres;
        let mut w = TableWrite {
            index,
            name: name.clone(),
            head,
            convs: cols
                .iter()
                .map(|(m, ..)| {
                    if self.from == self.to {
                        Conv::None
                    } else {
                        value_conv(self.from, self.to, &m.source_type)
                    }
                })
                .collect(),
            families: cols.iter().map(|(.., t)| family(self.to, t)).collect(),
            types: cols.iter().map(|(.., t)| t.clone()).collect(),
            batch: Vec::new(),
            bytes: 0,
            read: 0,
            rows: 0,
            total: None,
            errors: 0,
            started: Instant::now(),
            // SQL Server 的类型转换错误会回滚整个事务，保存点也撤销不了：出错继续时每条语句各自提交。
            in_tx: self.opts.transaction
                && !self.file()
                && !(self.to == DbKind::Mssql && self.opts.continue_on_error),
        };

        // PostgreSQL 的读取在事务里，语句出错（例如条件写错）会让整个事务不可用，用保存点隔开。
        if pg_src
            && let Err(e) = src
                .execute(&format!("SAVEPOINT {READ_SAVEPOINT}"), &mut Discard)
                .await
        {
            self.fail(
                msg!(
                    "transfer.log.copyFailed",
                    "复制表 {name} 的数据失败",
                    name = &name
                ),
                "",
                e,
            );
            return TableState::Failed;
        }
        let count_sql = format!("SELECT COUNT(*) FROM {only}{source}{filter}");
        match query_scalar(src, &count_sql).await {
            Ok(n) => w.total = n.parse().ok(),
            Err(e) => {
                if pg_src {
                    let _ = src
                        .execute(
                            &format!("ROLLBACK TO SAVEPOINT {READ_SAVEPOINT}"),
                            &mut Discard,
                        )
                        .await;
                }
                self.fail(
                    msg!(
                        "transfer.log.copyFailed",
                        "复制表 {name} 的数据失败",
                        name = &name
                    ),
                    &count_sql,
                    e,
                );
                return TableState::Failed;
            }
        }
        self.table_event(&w, TableState::Running);

        // Oracle 往标识列写入指定的值：修改表会提交事务，在事务前后执行。
        // 达梦、SQL Server 的开关只影响当前会话，同时只能对一张表打开。
        let identities = self.identities(&cols_named, p, existed).await;
        let switch = matches!(self.to, DbKind::Dameng | DbKind::Mssql) && !identities.is_empty();
        let opens: Vec<String> = if switch {
            vec![design::identity_insert(&target, true)]
        } else if existed {
            identities
                .iter()
                .filter(|c| c.always)
                .map(|c| design::identity_open(&target, &c.name))
                .collect()
        } else {
            Vec::new()
        };
        {
            for sql in opens {
                if let Err(e) = self.out.exec(&sql).await {
                    self.fail(
                        msg!(
                            "transfer.log.copyFailed",
                            "复制表 {name} 的数据失败",
                            name = &name
                        ),
                        &sql,
                        e,
                    );
                    return TableState::Failed;
                }
            }
        }

        if w.in_tx
            && let Err(e) = self.out.exec(dml::begin(self.to)).await
        {
            self.fail(
                msg!(
                    "transfer.log.copyFailed",
                    "复制表 {name} 的数据失败",
                    name = &name
                ),
                dml::begin(self.to),
                e,
            );
            return TableState::Failed;
        }
        if existed && self.opts.empty && !self.emptied {
            let sql = self.scope().empty(&name);
            self.info(msg!("transfer.log.empty", "清空表 {name}", name = &name));
            if let Err(e) = self.out.exec(&sql).await {
                self.fail(
                    msg!(
                        "transfer.log.copyFailed",
                        "复制表 {name} 的数据失败",
                        name = &name
                    ),
                    &sql,
                    e,
                );
            }
        }

        let read_result = if self.halted {
            Ok(())
        } else {
            let (tx, rx) = mpsc::channel::<Vec<Vec<Cell>>>(4);
            let reader = async {
                let mut sink = Reader {
                    tx,
                    first_set: true,
                };
                let r = src.execute(&select, &mut sink).await;
                drop(sink);
                r
            };
            let (r, ()) = tokio::join!(reader, self.write_rows(rx, &mut w));
            r
        };
        let cancelled = self.ctl.stopped();
        if let Err(e) = &read_result
            && !cancelled
        {
            self.fail(
                msg!(
                    "transfer.log.copyFailed",
                    "复制表 {name} 的数据失败",
                    name = &name
                ),
                &select,
                e.clone(),
            );
        }
        if pg_src {
            let sp = if read_result.is_err() {
                "ROLLBACK TO SAVEPOINT"
            } else {
                "RELEASE SAVEPOINT"
            };
            let _ = src
                .execute(&format!("{sp} {READ_SAVEPOINT}"), &mut Discard)
                .await;
        }
        let failed = cancelled || self.halted || read_result.is_err();
        if w.in_tx {
            // 出错停止或取消时回滚这张表；出错跳过时保留写入成功的行。
            let rollback = cancelled || (self.halted && !self.opts.continue_on_error);
            let sql = if rollback { "ROLLBACK" } else { "COMMIT" };
            match self.out.exec(sql).await {
                Ok(()) if rollback => w.rows = 0,
                Ok(()) => {}
                Err(e) => {
                    self.fail(
                        msg!(
                            "transfer.log.copyFailed",
                            "复制表 {name} 的数据失败",
                            name = &name
                        ),
                        sql,
                        e,
                    );
                    w.rows = 0;
                }
            }
        }
        // 停止或出错后也要恢复标识列。
        let closes: Vec<String> = if switch {
            vec![design::identity_insert(&target, false)]
        } else {
            identities
                .iter()
                .map(|c| design::identity_close(&target, c))
                .collect()
        };
        for sql in closes {
            if let Err(e) = self.out.exec(&sql).await {
                self.fail(
                    msg!(
                        "transfer.log.sequenceFailed",
                        "设置表 {name} 的自增值失败",
                        name = &name
                    ),
                    &sql,
                    e,
                );
            }
        }
        self.rows += w.rows;
        let state = if failed || (w.errors > 0 && !self.opts.continue_on_error) {
            TableState::Failed
        } else {
            TableState::Done
        };
        if !cancelled {
            self.info(msg!(
                "transfer.log.copied",
                "表 {name} 写入 {rows} 行",
                name = &name,
                rows = w.rows
            ));
        }
        self.table_event(&w, state);
        state
    }

    /// 目标是 Oracle、达梦、SQL Server 时要写入的标识列。
    async fn identities(
        &mut self,
        columns: &[String],
        p: &TablePlan,
        existed: bool,
    ) -> Vec<ColumnDef> {
        if !self.to.plsql() && self.to != DbKind::Mssql {
            return Vec::new();
        }
        let def = if existed {
            let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
            match self.out.session() {
                Some(s) => s
                    .table_def(&db, &schema, &p.target.name)
                    .await
                    .ok()
                    .flatten(),
                None => None,
            }
        } else {
            Some(p.target.clone())
        };
        def.map(|d| d.columns)
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.auto_increment && columns.contains(&c.name))
            .collect()
    }

    /// PostgreSQL 的标识列：数据写完后把序列设到最大值之后。
    async fn reset_identity(&mut self, p: &TablePlan, existed: bool) {
        if self.to != DbKind::Postgres || self.stopped() {
            return;
        }
        let cols: Vec<String> = if existed {
            let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
            match self.out.session() {
                Some(s) => s
                    .columns(&db, &schema, &p.target.name)
                    .await
                    .map(|c| {
                        c.into_iter()
                            .filter(|c| c.auto_increment)
                            .map(|c| c.name)
                            .collect()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        } else {
            p.target
                .columns
                .iter()
                .filter(|c| c.auto_increment)
                .map(|c| c.name.clone())
                .collect()
        };
        let table = self.tname(&p.target.name);
        for c in cols {
            let q = self.to.quote_ident(&c);
            let sql = format!(
                "SELECT setval(pg_get_serial_sequence({}, {}), COALESCE(MAX({q}), 0) + 1, false) FROM {table}",
                self.lit(&table),
                self.lit(&c)
            );
            if let Err(e) = self.out.exec(&sql).await {
                let name = p.target.name.clone();
                self.fail(
                    msg!(
                        "transfer.log.sequenceFailed",
                        "设置表 {name} 的自增值失败",
                        name
                    ),
                    &sql,
                    e,
                );
            }
        }
    }

    /// 同类型的 PostgreSQL 之间：序列的当前值和源一样。
    async fn copy_sequence(&mut self, src: &mut dyn Session, o: &ObjectDef) {
        if self.from != DbKind::Postgres || self.to != DbKind::Postgres || self.stopped() {
            return;
        }
        let Ok(rows) = query_strings(
            src,
            &format!("SELECT last_value, is_called FROM {}", self.sname(&o.name)),
        )
        .await
        else {
            return;
        };
        let Some(r) = rows.first() else { return };
        let sql = format!(
            "SELECT setval({}, {}, {})",
            self.lit(&self.tname(&o.name)),
            r[0].as_deref().unwrap_or("1"),
            if r[1].as_deref() == Some("t") {
                "true"
            } else {
                "false"
            }
        );
        if let Err(e) = self.out.exec(&sql).await {
            let name = o.name.clone();
            self.fail(
                msg!(
                    "transfer.log.sequenceFailed",
                    "设置表 {name} 的自增值失败",
                    name
                ),
                &sql,
                e,
            );
        }
    }

    async fn run(
        &mut self,
        src: &mut dyn Session,
        req: &TransferReq,
        snapshot: bool,
        same_place: bool,
    ) -> ApiResult<()> {
        self.setup_source(src, snapshot).await?;
        self.setup_target().await?;
        let mut char_length = false;
        if self.to == DbKind::Dameng {
            let target = match self.out.session() {
                Some(s) => Some(dm_flags(s).await?),
                None => None,
            };
            if let Some(t) = &target {
                self.exact = t.case_sensitive;
            }
            if self.from == DbKind::Dameng {
                char_length = by_chars(&dm_flags(src).await?, target.as_ref());
            }
        }
        let ctl = self.ctl;
        let mut schema = read_schema(
            src,
            &req.source.database,
            &req.source.schema,
            &req.objects,
            &|| ctl.stopped(),
            &mut |_, _, _| {},
        )
        .await?;
        if ctl.stopped() {
            return Ok(());
        }
        if schema.tables.is_empty() && schema.objects.is_empty() {
            return Err(error::TRANSFER_NO_OBJECTS.err());
        }
        if self.from == DbKind::Sqlite && self.to != DbKind::Sqlite {
            for t in schema.tables.iter_mut() {
                infer_sqlite_types(src, &req.source.database, t).await;
            }
        }
        let keep_sql = self.from == self.to
            && (matches!(self.to, DbKind::Postgres | DbKind::Mssql)
                || req.source.schema == self.target.schema)
            && (self.to != DbKind::Sqlite || matches!(self.target.database.as_str(), "" | "main"));
        let structure = self.opts.content != Content::Data;
        let recreated: HashSet<String> = if structure && self.opts.drop {
            schema
                .tables
                .iter()
                .map(|t| target_of(self.opts, &req.tables, &t.name).to_lowercase())
                .collect()
        } else {
            HashSet::new()
        };
        let used = self.used_names(&recreated).await?;
        let mut moved = Vec::new();
        if self.from == DbKind::Mssql && self.to == DbKind::Mssql {
            let same_database = req.source.conn_id == self.target.conn_id
                && req.source.database == self.target.database;
            for t in schema.tables.iter_mut() {
                if !same_database && drop_spaces(t) {
                    moved.push(t.name.clone());
                }
                requalify_table(t, &req.source.schema, &self.target.schema);
            }
        }
        let mut plans = plan(
            self.from,
            self.to,
            ordered(std::mem::take(&mut schema.tables)),
            self.opts,
            &req.tables,
            keep_sql,
            char_length,
            used,
        );
        for p in plans.iter_mut().filter(|p| moved.contains(&p.source.name)) {
            p.warnings.push(msg!(
                "transfer.warn.space",
                "所在的文件组或分区方案没有带过去，建在目标默认的文件组里"
            ));
        }
        if same_place
            && plans.iter().any(|p| {
                p.target.name == p.source.name
                    || (!self.exact && p.target.name.eq_ignore_ascii_case(&p.source.name))
            })
        {
            return Err(error::TRANSFER_SAME_TARGET.err());
        }

        let by_kind = |kinds: &[ObjectKind]| -> Vec<&ObjectDef> {
            schema
                .objects
                .iter()
                .filter(|o| kinds.contains(&o.kind))
                .collect()
        };
        let sequences = by_kind(&[ObjectKind::Sequence]);
        let synonyms = by_kind(&[ObjectKind::Synonym]);
        let routines = by_kind(&[
            ObjectKind::Function,
            ObjectKind::Procedure,
            ObjectKind::Package,
        ]);
        let triggers = by_kind(&[ObjectKind::Trigger]);
        let events = by_kind(&[ObjectKind::Event]);
        let sorted = |list: Vec<&ObjectDef>| -> Vec<&ObjectDef> {
            sort_views(
                list.into_iter()
                    .map(|o| (o.obj_ref(), o.ddl.clone()))
                    .collect(),
            )
            .into_iter()
            .filter_map(|(r, _)| schema.objects.iter().find(|o| o.obj_ref() == r))
            .collect()
        };
        let types = sorted(by_kind(&[ObjectKind::Type]));
        let views = sorted(by_kind(&[ObjectKind::View, ObjectKind::MaterializedView]));

        let _ = self.channel.send(TransferEvent::Plan {
            tables: plans
                .iter()
                .map(|p| PlanTable {
                    name: p.source.name.clone(),
                    target: p.target.name.clone(),
                })
                .collect(),
            objects: schema.objects.len(),
        });
        self.info(msg!(
            "transfer.log.start",
            "开始传输：{tables} 张表，{objects} 个其他对象",
            tables = plans.len(),
            objects = schema.objects.len()
        ));
        for p in &plans {
            for w in &p.warnings {
                let name = p.source.name.clone();
                self.entry(
                    Level::Warn,
                    msg!(
                        "transfer.log.warn",
                        "表 {name}：{detail}",
                        name,
                        detail = w.clone()
                    ),
                    None,
                    None,
                );
            }
        }

        let data = self.opts.content != Content::Structure;
        let same = self.from == self.to;
        let dropped = if structure && self.opts.drop {
            self.drop_existing(&plans, if same { &views[..] } else { &[] })
                .await
        } else {
            HashSet::new()
        };
        let mut new_sequences = Vec::new();
        if structure {
            for o in &sequences {
                if self.create_object(o).await {
                    new_sequences.push(*o);
                }
            }
            if same && self.opts.drop {
                self.drop_types(&types).await;
            }
            for o in types.iter().chain(&synonyms).chain(&routines) {
                self.create_object(o).await;
            }
        }
        // 目标检查外键时，被引用的表要等引用它的表清空后才能清空：写入前从子表开始一起清空。
        // 级联删除的外键不需要这样，仍在每张表的事务里清空，出错时可以回滚。
        let checked = matches!(self.to, DbKind::Postgres | DbKind::Mssql)
            || self.to.plsql()
            || !self.opts.disable_fk_checks;
        if data
            && self.opts.empty
            && !self.file()
            && checked
            && plans.iter().any(|p| {
                p.source
                    .foreign_keys
                    .iter()
                    .any(|k| !k.on_delete.eq_ignore_ascii_case("CASCADE"))
            })
        {
            self.emptied = true;
            for (i, p) in plans.iter().enumerate().rev() {
                if self.stopped() {
                    break;
                }
                let found = if dropped.contains(&i) {
                    None
                } else {
                    self.find_existing(&[ObjectKind::Table], &p.target.name)
                };
                let Some(name) = found else { continue };
                let sql = self.scope().empty(&name);
                self.info(msg!("transfer.log.empty", "清空表 {name}", name = &name));
                if let Err(e) = self.out.exec(&sql).await {
                    self.fail(
                        msg!(
                            "transfer.log.copyFailed",
                            "复制表 {name} 的数据失败",
                            name = &name
                        ),
                        &sql,
                        e,
                    );
                }
            }
        }

        // 每张表：是否写入已有的表、建表语句。
        let mut created: Vec<Option<TableDdl>> = (0..plans.len()).map(|_| None).collect();
        let mut existed = vec![false; plans.len()];
        let mut states = vec![TableState::Pending; plans.len()];
        for (i, p) in plans.iter().enumerate() {
            if self.stopped() {
                break;
            }
            self.state(i, TableState::Running);
            let name = p.target.name.clone();
            let found = if self.file() || dropped.contains(&i) {
                None
            } else {
                self.find_existing(&[ObjectKind::Table], &name)
            };
            if let Some(actual) = found {
                existed[i] = true;
                if structure {
                    self.info(msg!(
                        "transfer.log.exists",
                        "目标中已有表 {name}，写入已有的表",
                        name = &actual
                    ));
                }
            } else if structure && self.opts.create {
                let Some(ddl) = self.table_ddl(p) else {
                    states[i] = TableState::Failed;
                    self.state(i, TableState::Failed);
                    continue;
                };
                self.info(msg!(
                    "transfer.log.createTable",
                    "创建表 {name}",
                    name = &name
                ));
                if !self
                    .run_all(&ddl.create, || {
                        msg!(
                            "transfer.log.createFailed",
                            "创建表 {name} 失败",
                            name = &name
                        )
                    })
                    .await
                {
                    states[i] = TableState::Failed;
                    self.state(i, TableState::Failed);
                    continue;
                }
                if !self.opts.indexes_after_data {
                    self.run_all(&ddl.indexes, || {
                        msg!(
                            "transfer.log.indexFailed",
                            "为表 {name} 创建索引失败",
                            name = &name
                        )
                    })
                    .await;
                }
                created[i] = Some(ddl);
            } else if !self.file() {
                self.entry(
                    Level::Warn,
                    msg!(
                        "transfer.log.missing",
                        "目标中没有表 {name}，跳过",
                        name = &name
                    ),
                    None,
                    None,
                );
                states[i] = TableState::Skipped;
                self.state(i, TableState::Skipped);
                continue;
            }
            states[i] = if !data {
                self.state(i, TableState::Done);
                TableState::Done
            } else if self.stopped() {
                self.state(i, TableState::Skipped);
                TableState::Skipped
            } else if same && !p.source.temporary.is_empty() {
                self.info(msg!(
                    "transfer.log.temporary",
                    "表 {name} 是临时表，数据只在写入它的会话里，只传输结构",
                    name = &name
                ));
                self.state(i, TableState::Done);
                TableState::Done
            } else {
                self.copy_data(src, i, p, existed[i]).await
            };
            if states[i] == TableState::Done {
                self.tables_done += 1;
            }
        }

        if !self.ctl.stopped() {
            for (i, ddl) in created.iter().enumerate() {
                let Some(ddl) = ddl else { continue };
                if self.halted {
                    break;
                }
                let name = plans[i].target.name.clone();
                if self.opts.indexes_after_data {
                    self.run_all(&ddl.indexes, || {
                        msg!(
                            "transfer.log.indexFailed",
                            "为表 {name} 创建索引失败",
                            name = &name
                        )
                    })
                    .await;
                }
            }
            for (i, ddl) in created.iter().enumerate() {
                let Some(ddl) = ddl else { continue };
                if self.halted {
                    break;
                }
                let name = plans[i].target.name.clone();
                self.run_all(&ddl.foreign_keys, || {
                    msg!(
                        "transfer.log.fkFailed",
                        "为表 {name} 添加外键失败",
                        name = &name
                    )
                })
                .await;
            }
            if data {
                for (i, p) in plans.iter().enumerate() {
                    if matches!(states[i], TableState::Done | TableState::Failed) {
                        self.reset_identity(p, existed[i]).await;
                    }
                }
                if structure {
                    // 目标里原来就有、跳过没建的序列保持它自己的值。
                    for o in new_sequences {
                        self.copy_sequence(src, o).await;
                    }
                }
            }
            if structure {
                for o in views.iter().chain(triggers.iter()).chain(events.iter()) {
                    self.create_object(o).await;
                }
            }
        }
        for (i, s) in states.iter().enumerate() {
            if *s == TableState::Pending {
                self.state(i, TableState::Skipped);
            }
        }
        if self.file() {
            self.out.write_raw(dump::postamble(self.to))?;
        }
        Ok(())
    }
}

pub async fn run(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &TransferReq,
    channel: Channel<TransferEvent>,
) -> ApiResult<TransferResult> {
    let started = Instant::now();
    let src_conn = pool.conn(&req.source.conn_id)?;
    let from = src_conn.kind;
    let file = req.target.conn_id.is_empty();
    let (to, same_file) = if file {
        if req.target.path.trim().is_empty() {
            return Err(error::PARAM_INVALID.err());
        }
        (
            req.target.kind.ok_or_else(|| error::PARAM_INVALID.err())?,
            false,
        )
    } else {
        let c = pool.conn(&req.target.conn_id)?;
        if c.read_only {
            return Err(error::READ_ONLY.err());
        }
        (
            c.kind,
            c.kind == DbKind::Sqlite && from == DbKind::Sqlite && c.file == src_conn.file,
        )
    };
    let same_place = !file
        && req.target.conn_id == req.source.conn_id
        && req.target.database == req.source.database
        && req.target.schema == req.source.schema;

    let mut src = pool
        .temp_session(&req.source.conn_id, &req.source.database)
        .await?;
    let path = PathBuf::from(&req.target.path);
    let part = part_path(&path);
    let out = if file {
        match std::fs::File::create(&part) {
            Ok(f) => Out::File(BufWriter::with_capacity(1 << 20, f), to),
            Err(e) => {
                src.close().await;
                return Err(error::FILE_IO.cause(e));
            }
        }
    } else {
        match pool
            .temp_session(&req.target.conn_id, &req.target.database)
            .await
        {
            Ok(s) => Out::Db(s),
            Err(e) => {
                src.close().await;
                return Err(e);
            }
        }
    };
    let mut cancellers = vec![src.canceller()];
    if let Out::Db(s) = &out {
        cancellers.push(s.canceller());
    }
    ctl.set_canceller(Arc::new(Cancellers(cancellers)));

    let mut target = req.target.clone();
    // SQL Server 调用标量函数必须写模式名，写成文件时不能去掉，用源的模式。
    if file && from == DbKind::Mssql && to == DbKind::Mssql && target.schema.is_empty() {
        target.schema = req.source.schema.clone();
    }
    let mut eng = Engine {
        out,
        from,
        to,
        source: &req.source,
        target: &target,
        opts: &req.options,
        ctl,
        channel,
        throttle: Throttle::default(),
        backslash: true,
        exact: exact_names(to),
        existing: Vec::new(),
        log: Vec::new(),
        errors: 0,
        warnings: 0,
        rows: 0,
        tables_done: 0,
        objects_done: 0,
        emptied: false,
        halted: false,
    };
    // 同一个 SQLite 文件：读事务会挡住写入，不用快照。
    let r = eng.run(&mut *src, req, !same_file, same_place).await;
    let cancelled = ctl.stopped();
    if r.is_ok() {
        if cancelled {
            eng.info(msg!("transfer.log.cancelled", "已停止"));
        } else {
            eng.info(msg!(
                "transfer.log.done",
                "传输结束：{tables} 张表，{rows} 行，{errors} 个错误",
                tables = eng.tables_done,
                rows = eng.rows,
                errors = eng.errors
            ));
        }
    }
    src.close().await;
    let r = match eng.out {
        Out::Db(s) => {
            s.close().await;
            r
        }
        Out::File(w, _) => {
            let flushed = w.into_inner().map_err(|e| error::FILE_IO.cause(e.error()));
            let ok = r.is_ok() && flushed.is_ok() && !cancelled;
            let r = r.and(flushed.map(|_| ())).and_then(|_| {
                if ok {
                    std::fs::rename(&part, &path).map_err(|e| error::FILE_IO.cause(e))
                } else {
                    Ok(())
                }
            });
            if (r.is_err() || !ok)
                && let Err(e) = std::fs::remove_file(&part)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                warn!(error = %e, "删除临时文件失败");
            }
            r
        }
    };
    r?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        tables = eng.tables_done,
        rows = eng.rows,
        errors = eng.errors,
        elapsed_ms,
        cancelled,
        "数据传输结束"
    );
    Ok(TransferResult {
        tables: eng.tables_done,
        objects: eng.objects_done,
        rows: eng.rows,
        errors: eng.errors,
        warnings: eng.warnings,
        elapsed_ms,
        cancelled,
        log: eng.log,
    })
}
