//! 表数据编辑：预览暂存修改对应的 SQL，或在一个事务里提交。删除和修改合并成少量几次请求，见 [`batch`]。

mod batch;

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::pool::{DbPool, Tab, TabState};
use super::query::QueryService;
use crate::core::db::ResultSink;
use crate::core::db::{
    Cell, Collect, Column, DbError, DbKind, Session, clickhouse, parse_hex, query_scalar,
};
use crate::core::sql::design;
use crate::core::sql::dml::{self, Assign, Change, DmlError, KeyPart, Target, Value};
use crate::core::sync::type_map::is_bit;
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Param;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditReq {
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
    pub changes: Vec<Change>,
    /// 新增行提交后要带回的列（表的键），查询结果用它读回新行。
    #[serde(default)]
    pub returning: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyResult {
    pub statements: usize,
    /// 实际发送了几次请求，删除和修改会合并。
    #[serde(skip)]
    pub requests: usize,
    pub elapsed_ms: u64,
    /// 提交后会话上还有没结束的事务（手动提交模式下由用户提交或回滚）。
    pub in_tx: bool,
    /// 按顺序每条新增行在 returning 列上的值；没有要求 returning 或不知道值（如 MySQL 非自增列的默认值）时为 None。
    pub inserted: Vec<Option<Vec<Cell>>>,
    /// 有修改在后台进行，还没有生效（ClickHouse）。
    pub mutation: bool,
}

/// 按键重新读取几行，查询结果里修改过的行提交后用它刷新。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsReq {
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
    pub keys: Vec<Vec<KeyPart>>,
}

/// 一次最多重新读取的行数。
const MAX_RELOAD_ROWS: usize = 1000;

fn dml_error(e: DmlError) -> ApiError {
    match e {
        DmlError::NoKey => error::EDIT_NO_KEY.err(),
        DmlError::KeyTruncated(column) => error::EDIT_KEY_TRUNCATED.msg(msg!(
            "err.edit.keyTruncated",
            "列 {column} 的二进制值太长，不能用来定位行",
            column
        )),
        DmlError::File { path, message } => error::FILE_IO
            .msg(msg!("err.edit.fileRead", "读取文件 {path} 失败", path).with_cause(message)),
        DmlError::FileTooLarge(path) => error::EDIT_FILE_TOO_LARGE.msg(msg!(
            "err.edit.fileTooLarge",
            "文件 {path} 超过 {max}，不能载入",
            path,
            max = format!("{} MB", dml::MAX_FILE_BYTES >> 20)
        )),
    }
}

/// PostgreSQL 的会话只在一个数据库里：查询标签切换数据库后，之前的结果不能再按表名读写，会改到另一个库的同名表。
fn check_database(tab: &Tab, st: &TabState, database: &str) -> ApiResult<()> {
    let known = !database.is_empty() && !st.database.is_empty();
    if tab.kind.caps().database_per_session && known && database != st.database {
        return Err(error::EDIT_OTHER_DATABASE.err());
    }
    Ok(())
}

/// 生成语句时要用到的各列的默认值和类型。
#[derive(Default)]
struct ColumnFacts {
    defaults: HashMap<String, Option<String>>,
    types: HashMap<String, String>,
}

/// SQLite 和 ClickHouse 修改为默认值时要写出默认值表达式，其他数据库直接用 DEFAULT，不用查。
/// ClickHouse 还要看列的类型；SQL Server 写回 hierarchyid、geography、geometry 时也要看类型。
async fn column_facts(
    pool: &DbPool,
    tab: &Tab,
    database: &str,
    schema: &str,
    table: &str,
) -> ApiResult<ColumnFacts> {
    let mut out = ColumnFacts::default();
    if !matches!(
        tab.kind,
        DbKind::Sqlite | DbKind::Clickhouse | DbKind::Mssql
    ) {
        return Ok(out);
    }
    let columns = pool.columns(&tab.conn_id, database, schema, table).await?;
    for c in columns {
        out.types.insert(c.name.clone(), c.type_name);
        out.defaults.insert(c.name, c.default);
    }
    Ok(out)
}

/// MySQL 的 BIT 列。没有写入文本时不用查。
async fn bit_columns(pool: &DbPool, tab: &Tab, req: &EditReq) -> ApiResult<HashSet<String>> {
    let text = |list: &[Assign]| list.iter().any(|a| matches!(a.value, Value::Text(_)));
    let any = req.changes.iter().any(|c| match c {
        Change::Update { set, .. } => text(set),
        Change::Insert { values } => text(values),
        Change::Delete { .. } => false,
    });
    if tab.kind != DbKind::Mysql || !any {
        return Ok(HashSet::new());
    }
    let meta = pool
        .table_meta(&tab.conn_id, &req.database, &req.schema, &req.table)
        .await?;
    Ok(meta
        .columns
        .into_iter()
        .filter(|c| is_bit(tab.kind, &c.type_name))
        .map(|c| c.name)
        .collect())
}

fn target<'a>(
    tab: &Tab,
    req: &'a EditReq,
    backslash_escapes: bool,
    facts: &'a ColumnFacts,
    bits: &'a HashSet<String>,
    preview: bool,
) -> Target<'a> {
    Target {
        kind: tab.kind,
        database: &req.database,
        schema: &req.schema,
        table: &req.table,
        backslash_escapes,
        defaults: &facts.defaults,
        types: &facts.types,
        bits,
        preview,
    }
}

fn statements<'a>(
    tab: &Tab,
    req: &'a EditReq,
    backslash_escapes: bool,
    facts: &ColumnFacts,
    bits: &HashSet<String>,
    preview: bool,
) -> ApiResult<Vec<(String, &'a Change)>> {
    let target = target(tab, req, backslash_escapes, facts, bits, preview);
    dml::ordered(&req.changes)
        .into_iter()
        .map(|c| target.statement(c).map(|s| (s, c)).map_err(dml_error))
        .collect()
}

/// MySQL、达梦、SQL Server 的自增列。MySQL 新增行时这一列用默认值，用 LAST_INSERT_ID() 取到它的值；
/// 达梦和 SQL Server 给它指定值时要先打开 IDENTITY_INSERT。
async fn auto_columns(pool: &DbPool, tab: &Tab, req: &EditReq) -> ApiResult<HashSet<String>> {
    let needed = match tab.kind {
        DbKind::Mysql => !req.returning.is_empty(),
        DbKind::Dameng | DbKind::Mssql => true,
        _ => false,
    };
    if !needed
        || !req
            .changes
            .iter()
            .any(|c| matches!(c, Change::Insert { .. }))
    {
        return Ok(HashSet::new());
    }
    let meta = pool
        .table_meta(&tab.conn_id, &req.database, &req.schema, &req.table)
        .await?;
    Ok(meta
        .columns
        .into_iter()
        .filter(|c| c.auto_increment)
        .map(|c| c.name)
        .collect())
}

/// 达梦、SQL Server 的这条 INSERT 给自增列指定了值。
fn sets_identity(kind: DbKind, change: &Change, auto: &HashSet<String>) -> bool {
    matches!(kind, DbKind::Dameng | DbKind::Mssql)
        && matches!(change, Change::Insert { values } if values.iter().any(|a| {
            auto.contains(&a.column) && !matches!(a.value, Value::Default | Value::Null)
        }))
}

/// 执行一条 INSERT，带回新行在 returning 列上的值。
/// PostgreSQL 和 SQLite 用 RETURNING，SQL Server 用 OUTPUT；有触发器的 SQL Server 表按标识列读回这一行。
/// MySQL 和没有标识列的 SQL Server 表取写入的值，用默认值的自增列取 LAST_INSERT_ID()，其他用默认值的列不知道值。
#[allow(clippy::too_many_arguments)]
async fn insert_returning(
    s: &mut dyn Session,
    kind: DbKind,
    table: &str,
    sql: &str,
    values: &[Assign],
    returning: &[String],
    auto: &HashSet<String>,
    bits: &HashSet<String>,
) -> Result<Option<Vec<Cell>>, DbError> {
    if kind == DbKind::Oracle {
        // Oracle 的 RETURNING 要用绑定变量接收，先取 ROWID 再按它读回这一行。
        let mut c = Collect::with_limit(2);
        let r = s.execute(&format!("{sql} RETURNING ROWID"), &mut c).await;
        let Err(e) = r else {
            let Some(Cell::Text(id)) = c.rows.first().and_then(|r| r.first()) else {
                return Ok(None);
            };
            let cols: Vec<String> = returning.iter().map(|c| kind.quote_ident(c)).collect();
            let sql = format!(
                "SELECT {} FROM {table} WHERE ROWID = {}",
                cols.join(", "),
                dml::text_literal(kind, id, false)
            );
            let mut c = Collect::with_limit(2);
            c.binary = Some(usize::MAX);
            s.execute(&sql, &mut c).await?;
            return Ok(c.rows.pop());
        };
        // 视图等对象不支持 RETURNING。
        if !e.message.contains("ORA-22816") {
            return Err(e);
        }
        exec(s, sql).await?;
        return Ok(None);
    }
    if kind == DbKind::Dameng {
        // RETURNING 只能写到变量里：放在语句块里取出 ROWID，再按它读回这一行。
        let block = format!(
            "DECLARE\n  rd_id BIGINT;\nBEGIN\n  {sql} RETURNING ROWID INTO rd_id;\n  SELECT rd_id;\nEND;"
        );
        let mut c = Collect::with_limit(2);
        s.execute(&block, &mut c).await?;
        let Some(Cell::Text(id)) = c.rows.first().and_then(|r| r.first()) else {
            return Ok(None);
        };
        let cols: Vec<String> = returning.iter().map(|c| kind.quote_ident(c)).collect();
        let sql = format!("SELECT {} FROM {table} WHERE ROWID = {id}", cols.join(", "));
        let mut c = Collect::with_limit(2);
        c.binary = Some(usize::MAX);
        s.execute(&sql, &mut c).await?;
        return Ok(c.rows.pop());
    }
    let mut last_id = None;
    if kind == DbKind::Mssql {
        let cols: Vec<String> = returning
            .iter()
            .map(|c| format!("INSERTED.{}", kind.quote_ident(c)))
            .collect();
        let given: Vec<String> = values
            .iter()
            .filter(|a| a.value != Value::Default)
            .map(|a| kind.quote_ident(&a.column))
            .collect();
        let head = if given.is_empty() {
            format!("INSERT INTO {table}")
        } else {
            format!("INSERT INTO {table} ({})", given.join(", "))
        };
        let rest = sql.strip_prefix(&head).unwrap_or_default();
        let mut c = Collect::with_limit(2);
        c.binary = Some(usize::MAX);
        let output = format!("{head} OUTPUT {}{rest}", cols.join(", "));
        match s.execute(&output, &mut c).await {
            Ok(()) => {
                return Ok(if c.rows.len() == 1 {
                    c.rows.pop()
                } else {
                    None
                });
            }
            // 表上有触发器时不能用 OUTPUT。
            Err(e) if e.message.starts_with("[334]") => {}
            Err(e) => return Err(e),
        }
        let mut c = LastRow::default();
        let sql = format!("{sql};\nSELECT CAST(SCOPE_IDENTITY() AS varchar(40))");
        s.execute(&sql, &mut c).await?;
        if let Some(Cell::Text(id)) = c.0.and_then(|r| r.into_iter().next()) {
            last_id = Some(id);
        }
        // 没有写的列用了默认值，触发器也可能改过写入的值：有标识列时按它读回这一行。
        if let (Some(id), Some(col)) = (&last_id, auto.iter().next()) {
            let cols: Vec<String> = returning.iter().map(|c| kind.quote_ident(c)).collect();
            let sql = format!(
                "SELECT {} FROM {table} WHERE {} = {id}",
                cols.join(", "),
                kind.quote_ident(col)
            );
            let mut c = Collect::with_limit(2);
            c.binary = Some(usize::MAX);
            s.execute(&sql, &mut c).await?;
            return Ok(if c.rows.len() == 1 {
                c.rows.pop()
            } else {
                None
            });
        }
    } else if kind != DbKind::Mysql {
        let cols = returning
            .iter()
            .map(|c| kind.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let mut c = Collect::with_limit(2);
        c.binary = Some(usize::MAX);
        s.execute(&format!("{sql} RETURNING {cols}"), &mut c)
            .await?;
        return Ok(if c.rows.len() == 1 {
            c.rows.pop()
        } else {
            None
        });
    }
    if kind == DbKind::Mysql {
        exec(s, sql).await?;
    }
    let mut out = Vec::with_capacity(returning.len());
    for col in returning {
        let cell = match values.iter().find(|a| &a.column == col).map(|a| &a.value) {
            // 读出来是二进制，和写入的文本不一样。
            Some(Value::Text(_)) if bits.contains(col) => return Ok(None),
            Some(Value::Text(v)) => Cell::Text(v.clone()),
            Some(Value::Null) => Cell::Null,
            Some(Value::File(_)) => return Ok(None),
            Some(Value::Default) | None if auto.contains(col) => {
                if last_id.is_none() {
                    if kind != DbKind::Mysql {
                        return Ok(None);
                    }
                    last_id = Some(query_scalar(s, "SELECT LAST_INSERT_ID()").await?);
                }
                Cell::Text(last_id.clone().unwrap_or_default())
            }
            Some(Value::Default) | None => return Ok(None),
        };
        out.push(cell);
    }
    Ok(Some(out))
}

/// 预览要执行的语句。MySQL 按默认的 sql_mode（反斜杠是转义字符）生成。
pub async fn preview(pool: &DbPool, tab: &Tab, req: &EditReq) -> ApiResult<Vec<String>> {
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let bits = bit_columns(pool, tab, req).await?;
    let auto = auto_columns(pool, tab, req).await?;
    let table = tab.kind.qualified(&req.database, &req.schema, &req.table);
    let mut out = Vec::new();
    for (sql, change) in statements(tab, req, true, &facts, &bits, true)? {
        if sets_identity(tab.kind, change, &auto) {
            out.push(design::identity_insert(&table, true));
            out.push(sql);
            out.push(design::identity_insert(&table, false));
        } else {
            out.push(sql);
        }
    }
    Ok(out)
}

/// MySQL 的反斜杠是否为转义字符（sql_mode 没有 NO_BACKSLASH_ESCAPES）。
async fn backslash_escapes(tab: &Tab, s: &mut dyn Session) -> Result<bool, DbError> {
    Ok(tab.kind == DbKind::Mysql
        && !query_scalar(s, "SELECT @@SESSION.sql_mode")
            .await?
            .contains("NO_BACKSLASH_ESCAPES"))
}

/// 表里的一个单元格：按键定位行。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellReq {
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
    pub key: Vec<KeyPart>,
    pub column: String,
}

/// 读取单元格，二进制值最多转换 limit 字节。PostgreSQL 的 bytea 以 \x 开头的文本返回，转成二进制。
pub async fn read_cell(
    pool: &DbPool,
    query: &QueryService,
    tab: &Tab,
    req: &CellReq,
    limit: usize,
) -> ApiResult<Cell> {
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let mut st = tab.state.lock().await;
    check_database(tab, &st, &req.database)?;
    let s = st.session(tab).await?;
    let target = Target {
        kind: tab.kind,
        database: &req.database,
        schema: &req.schema,
        table: &req.table,
        backslash_escapes: backslash_escapes(tab, &mut **s).await?,
        defaults: &facts.defaults,
        types: &facts.types,
        bits: &HashSet::new(),
        preview: false,
    };
    let sql = target
        .select_value(&req.key, &req.column)
        .map_err(dml_error)?;
    let mut c = Collect::with_limit(1);
    c.binary = Some(limit);
    s.execute(&sql, &mut c).await?;
    let cell = c
        .rows
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next())
        .ok_or(error::EDIT_ROW_NOT_FOUND)?;
    Ok(match cell {
        Cell::Text(t) if tab.kind == DbKind::Postgres => {
            match t.strip_prefix("\\x").and_then(parse_hex) {
                Some(bytes) => Cell::bin_upto(&bytes, limit),
                None => Cell::Text(t),
            }
        }
        c => c,
    })
}

/// 按键读取 req.columns，每个键一行；找不到或找到不止一行时为 None。
pub async fn read_rows(
    pool: &DbPool,
    query: &QueryService,
    tab: &Tab,
    req: &RowsReq,
) -> ApiResult<Vec<Option<Vec<Cell>>>> {
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let columns: Vec<&str> = req.columns.iter().map(String::as_str).collect();
    let mut st = tab.state.lock().await;
    check_database(tab, &st, &req.database)?;
    let s = st.session(tab).await?;
    let target = Target {
        kind: tab.kind,
        database: &req.database,
        schema: &req.schema,
        table: &req.table,
        backslash_escapes: backslash_escapes(tab, &mut **s).await?,
        defaults: &facts.defaults,
        types: &facts.types,
        bits: &HashSet::new(),
        preview: false,
    };
    let mut out = Vec::with_capacity(req.keys.len().min(MAX_RELOAD_ROWS));
    for key in req.keys.iter().take(MAX_RELOAD_ROWS) {
        let sql = target.select_row(key, &columns).map_err(dml_error)?;
        let mut c = Collect::with_limit(2);
        s.execute(&sql, &mut c).await?;
        out.push(if c.rows.len() == 1 {
            c.rows.pop()
        } else {
            None
        });
    }
    Ok(out)
}

/// 单元格的完整内容，NULL 时报错。
pub async fn read_bytes(
    pool: &DbPool,
    query: &QueryService,
    tab: &Tab,
    req: &CellReq,
) -> ApiResult<Vec<u8>> {
    match read_cell(pool, query, tab, req, usize::MAX).await? {
        Cell::Null => Err(error::EDIT_VALUE_NULL.err()),
        Cell::Text(t) => Ok(t.into_bytes()),
        Cell::Bin { hex, .. } => {
            parse_hex(&hex).ok_or_else(|| error::SERVICE_ERROR.cause("invalid hex"))
        }
    }
}

/// 最后一行。触发器里也可能返回结果集，要的结果在最后。
#[derive(Default)]
struct LastRow(Option<Vec<Cell>>);

#[async_trait]
impl ResultSink for LastRow {
    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, mut rows: Vec<Vec<Cell>>) -> bool {
        self.0 = rows.pop();
        true
    }

    async fn done(&mut self, _affected: Option<u64>) {}
}

/// 最后一个影响行数。SQL Server 先报告触发器里各条语句的，最后才是这条语句自己的。
#[derive(Default)]
struct LastCount(Option<u64>);

#[async_trait]
impl ResultSink for LastCount {
    async fn columns(&mut self, _columns: Vec<Column>) {}

    async fn rows(&mut self, _rows: Vec<Vec<Cell>>) -> bool {
        true
    }

    async fn done(&mut self, affected: Option<u64>) {
        if affected.is_some() {
            self.0 = affected;
        }
    }
}

/// 执行修改或删除一行的语句，返回影响的行数。
async fn exec_change(s: &mut dyn Session, kind: DbKind, sql: &str) -> Result<Option<u64>, DbError> {
    if kind != DbKind::Mssql {
        return exec(s, sql).await;
    }
    let mut c = LastCount::default();
    s.execute(sql, &mut c).await?;
    Ok(c.0)
}

async fn exec(s: &mut dyn Session, sql: &str) -> Result<Option<u64>, DbError> {
    let mut c = Collect::with_limit(1);
    s.execute(sql, &mut c).await?;
    Ok(c.affected)
}

const SAVEPOINT: &str = "rain_edit";

/// ClickHouse 一个变更最多合并的修改数：每处修改是单独的一步，太多时服务器处理很慢。
const MERGE_UPDATES: usize = 50;
/// ClickHouse 一条删除语句最多合并的行数：条件用 OR 连起来，只重写一次数据。
const MERGE_DELETES: usize = 500;
/// ClickHouse 合并后的语句最大字节数，低于默认的 max_query_size（256 KB）；统计行数时条件要写两遍。
const MERGE_BYTES: usize = 100 * 1024;

/// 要修改的行不存在或不止一行，n 从 1 开始。
fn row_changed(n: usize, count: u64) -> ApiError {
    error::EDIT_ROW_CHANGED.msg(msg!(
        "err.edit.rowChanged",
        "第 {n} 条语句影响了 {count} 行，要修改的行不存在或已被修改，已回滚",
        n,
        count
    ))
}

/// 第 n 条语句（从 1 开始）执行失败，不知道是哪一条时为 None。
fn edit_failed(n: Option<usize>, e: &DbError) -> ApiError {
    match n {
        Some(n) => error::EDIT_FAILED.msg(
            msg!("err.edit.stmtFailed", "第 {n} 条语句执行失败，已回滚", n).with_cause(&e.message),
        ),
        None => error::EDIT_FAILED.cause(&e.message),
    }
}

/// 提交前数出的影响行数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Impact {
    /// 在请求的 changes 里的位置。
    pub index: usize,
    pub rows: u64,
}

/// 主键不保证唯一时（ClickHouse），数出每处修改和删除会影响几行，只返回不是正好一行的。
pub async fn impact(
    pool: &DbPool,
    query: &QueryService,
    tab: &Tab,
    req: &EditReq,
) -> ApiResult<Vec<Impact>> {
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let bits = HashSet::new();
    let target = target(tab, req, false, &facts, &bits, false);
    let mut st = tab.state.lock().await;
    let s = st.session(tab).await?;
    let mut out = Vec::new();
    let (places, keys): (Vec<usize>, Vec<&[KeyPart]>) = req
        .changes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c {
            Change::Update { key, .. } | Change::Delete { key } => Some((i, key.as_slice())),
            Change::Insert { .. } => None,
        })
        .unzip();
    let sizes = keys
        .iter()
        .map(|k| target.count_many(&[k]).map(|s| s.len()).map_err(dml_error))
        .collect::<ApiResult<Vec<_>>>()?;
    let mut i = 0;
    while i < keys.len() {
        let end = batch::chunk_end(&sizes, i, MERGE_UPDATES, MERGE_BYTES);
        let sql = target.count_many(&keys[i..end]).map_err(dml_error)?;
        let mut c = Collect::with_limit(1);
        s.execute(&sql, &mut c).await?;
        let counts = c.rows.pop().unwrap_or_default();
        for (n, &index) in places[i..end].iter().enumerate() {
            let rows = match counts.get(n) {
                Some(Cell::Text(v)) => v.parse().unwrap_or(0),
                _ => 0,
            };
            if rows != 1 {
                out.push(Impact { index, rows });
            }
        }
        i = end;
    }
    Ok(out)
}

/// 合并的变更出错后能不能换一种方式重新执行：服务器明确拒绝时可以，修改和删除重复执行结果也一样。
/// 超时（159）、被取消（394）和连接断开时不再继续。
fn can_rerun(e: &DbError) -> bool {
    !e.connection_lost && clickhouse::code(e).is_some_and(|c| !matches!(c, 159 | 394))
}

/// 没有事务时提交到一半出错：前 done 处已经生效，不能当成什么都没改；第 done + 1 到 last 处失败。
fn partial(total: usize, done: usize, last: usize, e: DbError) -> ApiError {
    if done == 0 {
        return e.into();
    }
    let next = done + 1;
    let msg = if last > next {
        msg!(
            "err.edit.partialRange",
            "共 {total} 处修改，前 {done} 处已经提交，第 {next} 到 {last} 处失败，后面的没有执行",
            total,
            done,
            next,
            last
        )
    } else {
        msg!(
            "err.edit.partial",
            "共 {total} 处修改，前 {done} 处已经提交，第 {next} 处失败，后面的没有执行",
            total,
            done,
            next
        )
    };
    error::EDIT_PARTIAL.msg(msg.with_cause(&e.message))
}

/// 用一条语句删除几行，返回是不是改用了在后台完成的变更。
async fn delete_merged(
    s: &mut dyn Session,
    target: &Target<'_>,
    changes: &[&Change],
) -> ApiResult<Result<bool, DbError>> {
    let keys: Vec<&[KeyPart]> = changes
        .iter()
        .filter_map(|c| match c {
            Change::Delete { key } => Some(key.as_slice()),
            _ => None,
        })
        .collect();
    let sql = target.delete_many(&keys).map_err(dml_error)?;
    match exec(s, &sql).await {
        Ok(_) => return Ok(Ok(false)),
        Err(e) if !can_rerun(&e) => return Ok(Err(e)),
        Err(_) => {}
    }
    let sql = target.delete_mutation(&keys).map_err(dml_error)?;
    Ok(exec(s, &sql).await.map(|_| true))
}

/// 没有事务的数据库（ClickHouse）：按先删除、再修改、最后新增的顺序执行，出错时前面的已经生效。
/// 修改是在后台完成的变更；删除先用轻量删除，用不了时改用 ALTER TABLE ... DELETE。
/// 每条语句都要重写数据，删除和修改先各自合并成少量几条，合并的出错时再逐条执行。
async fn apply_mutations(pool: &DbPool, tab: &Tab, req: &EditReq) -> ApiResult<ApplyResult> {
    let started = Instant::now();
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let bits = HashSet::new();
    let target = target(tab, req, false, &facts, &bits, false);
    let mut st = tab.state.lock().await;
    let s = st.session(tab).await?;
    let changes = dml::ordered(&req.changes);
    let total = changes.len();
    let mut mutation = false;
    let mut requests = 0;
    let mut merged = 0;
    let mergeable = batch::mergeable(&req.changes);
    if mergeable > 0 {
        let stmts = changes[..mergeable]
            .iter()
            .map(|c| target.statement(c).map_err(dml_error))
            .collect::<ApiResult<Vec<_>>>()?;
        let sizes: Vec<usize> = stmts.iter().map(String::len).collect();
        let deletes = changes
            .iter()
            .filter(|c| matches!(c, Change::Delete { .. }))
            .count();
        while merged < mergeable {
            // 删除排在前面，和修改分开合并。
            let deleting = merged < deletes;
            let (stop, max) = if deleting {
                (deletes, MERGE_DELETES)
            } else {
                (mergeable, MERGE_UPDATES)
            };
            let end = batch::chunk_end(&sizes[..stop], merged, max, MERGE_BYTES);
            requests += 1;
            let r = if deleting {
                delete_merged(&mut **s, &target, &changes[merged..end]).await?
            } else {
                let sql = target.merge_updates(&stmts[merged..end]);
                exec(&mut **s, &sql).await.map(|_| true)
            };
            match r {
                Ok(background) => {
                    mutation |= background;
                    merged = end;
                }
                // 这一批的错误不直接报，从它的第一条开始逐条执行，由出错的那条报。
                Err(e) if can_rerun(&e) => break,
                Err(e) => {
                    warn!(table = %req.table, done = merged, total, "提交修改失败");
                    if e.connection_lost {
                        st.discard();
                    }
                    return Err(partial(total, merged, end, e));
                }
            }
        }
    }
    for (n, change) in changes.into_iter().enumerate().skip(merged) {
        let sql = target.statement(change).map_err(dml_error)?;
        requests += 1;
        let mut r = exec(&mut **s, &sql).await;
        mutation |= matches!(change, Change::Update { .. });
        if let (Err(e), Change::Delete { key }) = (&r, change)
            && !e.connection_lost
        {
            // 原来的错误可能只是不支持轻量删除，换一种还不行时报后一种的。
            let sql = target.delete_mutation(&[key]).map_err(dml_error)?;
            r = exec(&mut **s, &sql).await;
            mutation |= r.is_ok();
        }
        let Err(e) = r else { continue };
        warn!(table = %req.table, done = n, total, "提交修改失败");
        if e.connection_lost {
            st.discard();
        }
        return Err(partial(total, n, n + 1, e));
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(table = %req.table, statements = total, requests, elapsed_ms, "已提交修改");
    Ok(ApplyResult {
        statements: total,
        requests,
        elapsed_ms,
        in_tx: false,
        inserted: Vec::new(),
        mutation,
    })
}

/// 合并执行删除和修改，返回发送了几次请求。一批失败又不知道是哪一条时，逐条执行这一批。
async fn exec_merged(s: &mut dyn Session, kind: DbKind, stmts: &[String]) -> ApiResult<usize> {
    let mut requests = 0;
    let mut i = 0;
    while i < stmts.len() {
        let end = batch::end(kind, stmts, i);
        if end - i > 1 {
            requests += 1;
            if batch::run(s, kind, &stmts[i..end], i).await? {
                i = end;
                continue;
            }
        }
        for (n, sql) in stmts.iter().enumerate().take(end).skip(i) {
            requests += 1;
            match exec_change(s, kind, sql).await {
                Ok(Some(1)) => {}
                Ok(affected) => return Err(row_changed(n + 1, affected.unwrap_or(0))),
                Err(e) if e.connection_lost => return Err(e.into()),
                Err(e) => return Err(edit_failed(Some(n + 1), &e)),
            }
        }
        i = end;
    }
    Ok(requests)
}

/// 在一个事务里依次执行：先删除、再修改、最后新增。修改和删除必须正好影响一行，否则回滚。
/// 删除和修改合并成少量几次请求，新增逐条执行。
/// 会话上已经有事务（查询标签的手动提交模式）时改用保存点，出错只撤销这次的修改；
/// keep_tx 为 true 时开始的事务不提交，留给用户提交或回滚。
pub async fn apply(
    pool: &DbPool,
    query: &QueryService,
    tab: &Tab,
    req: &EditReq,
    keep_tx: bool,
) -> ApiResult<ApplyResult> {
    if tab.read_only() {
        return Err(error::READ_ONLY.err());
    }
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    if !tab.kind.caps().transactions {
        return apply_mutations(pool, tab, req).await;
    }
    let started = Instant::now();
    let facts = column_facts(pool, tab, &req.database, &req.schema, &req.table).await?;
    let bits = bit_columns(pool, tab, req).await?;
    let mut st = tab.state.lock().await;
    check_database(tab, &st, &req.database)?;
    let in_tx = st.tx;
    let (begin, rollback, commit) = if in_tx {
        (
            dml::savepoint(tab.kind, SAVEPOINT),
            dml::rollback_to(tab.kind, SAVEPOINT),
            dml::release(tab.kind, SAVEPOINT),
        )
    } else {
        let commit = (!keep_tx).then(|| "COMMIT".to_string());
        (
            dml::begin(tab.kind).to_string(),
            "ROLLBACK".to_string(),
            commit,
        )
    };
    let auto = auto_columns(pool, tab, req).await?;
    let mut inserted = Vec::new();
    let r = async {
        let s = st.session(tab).await?;
        let backslash = backslash_escapes(tab, &mut **s).await?;
        let stmts = statements(tab, req, backslash, &facts, &bits, false)?;
        let table = tab.kind.qualified(&req.database, &req.schema, &req.table);
        exec(&mut **s, &begin).await?;
        let merged = batch::mergeable(&req.changes);
        let mut requests = stmts.len() - merged;
        if merged > 0 {
            let list: Vec<String> = stmts[..merged].iter().map(|(sql, _)| sql.clone()).collect();
            match exec_merged(&mut **s, tab.kind, &list).await {
                Ok(n) => requests += n,
                // 连接断开等情况由下面丢掉会话。
                Err(e) if e.code == error::DB_EXEC_FAILED.0 => return Err(e),
                Err(err) => {
                    if let Err(e) = exec(&mut **s, &rollback).await {
                        warn!(error = %e.message, "回滚失败");
                    }
                    return Err(err);
                }
            }
        }
        for (i, (sql, change)) in stmts.iter().enumerate().skip(merged) {
            let n = i + 1;
            let identity = sets_identity(tab.kind, change, &auto);
            if identity {
                exec(&mut **s, &design::identity_insert(&table, true)).await?;
            }
            let r = match change {
                Change::Insert { values } if !req.returning.is_empty() => insert_returning(
                    &mut **s,
                    tab.kind,
                    &table,
                    sql,
                    values,
                    &req.returning,
                    &auto,
                    &bits,
                )
                .await
                .map(|row| {
                    inserted.push(row);
                    Some(1)
                }),
                Change::Insert { .. } => exec(&mut **s, sql).await.map(|_| {
                    inserted.push(None);
                    Some(1)
                }),
                _ => exec_change(&mut **s, tab.kind, sql).await,
            };
            if identity && !r.as_ref().is_err_and(|e| e.connection_lost) {
                // SQL Server 的开关不受事务影响，出错后也要关闭。
                exec(&mut **s, &design::identity_insert(&table, false)).await?;
            }
            let failed = match r {
                Ok(affected) if affected != Some(1) => Some(row_changed(n, affected.unwrap_or(0))),
                Ok(_) => None,
                Err(e) if e.connection_lost => return Err(ApiError::from(e)),
                Err(e) => Some(edit_failed(Some(n), &e)),
            };
            if let Some(err) = failed {
                if let Err(e) = exec(&mut **s, &rollback).await {
                    warn!(error = %e.message, "回滚失败");
                }
                return Err(err);
            }
        }
        if let Some(commit) = &commit {
            exec(&mut **s, commit).await?;
        }
        Ok((stmts.len(), requests))
    }
    .await;
    match r {
        Ok((statements, requests)) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            if commit.is_none() {
                st.tx = true;
            }
            info!(
                statements,
                requests,
                elapsed_ms,
                in_tx = st.tx,
                "表数据已提交"
            );
            Ok(ApplyResult {
                statements,
                requests,
                elapsed_ms,
                in_tx: st.tx,
                inserted,
                mutation: false,
            })
        }
        Err(e) => {
            // 连接断开或开始、提交事务失败时事务状态不明，丢掉会话，下次重新连接。
            if e.code == error::DB_EXEC_FAILED.0 {
                st.discard();
                return Err(e);
            }
            // 死锁等错误会让数据库回滚整个事务，不只是这次的修改。
            st.sync_tx();
            Err(if in_tx && !st.tx && e.code == error::EDIT_FAILED.0 {
                match e.msg.params.get("cause") {
                    Some(Param::Text(cause)) => error::TX_FAILED.cause(cause),
                    _ => error::TX_FAILED.err(),
                }
            } else {
                e
            })
        }
    }
}
