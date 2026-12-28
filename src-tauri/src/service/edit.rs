//! 表数据编辑：预览暂存修改对应的 SQL，或在一个事务里提交。

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::pool::{DbPool, Tab, TabState};
use super::query::QueryService;
use crate::core::db::{Cell, Collect, DbError, DbKind, Session, parse_hex, query_scalar};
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
    pub elapsed_ms: u64,
    /// 提交后会话上还有没结束的事务（手动提交模式下由用户提交或回滚）。
    pub in_tx: bool,
    /// 按顺序每条新增行在 returning 列上的值；没有要求 returning 或不知道值（如 MySQL 非自增列的默认值）时为 None。
    pub inserted: Vec<Option<Vec<Cell>>>,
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

/// SQLite 修改为默认值时要写出默认值表达式，其他数据库直接用 DEFAULT。
async fn defaults(
    pool: &DbPool,
    tab: &Tab,
    req: &EditReq,
) -> ApiResult<HashMap<String, Option<String>>> {
    if tab.kind != DbKind::Sqlite {
        return Ok(HashMap::new());
    }
    let meta = pool
        .table_meta(&tab.conn_id, &req.database, &req.schema, &req.table)
        .await?;
    Ok(meta
        .columns
        .into_iter()
        .map(|c| (c.name, c.default))
        .collect())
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

fn statements<'a>(
    tab: &Tab,
    req: &'a EditReq,
    backslash_escapes: bool,
    defaults: &HashMap<String, Option<String>>,
    bits: &HashSet<String>,
    preview: bool,
) -> ApiResult<Vec<(String, &'a Change)>> {
    let target = Target {
        kind: tab.kind,
        database: &req.database,
        schema: &req.schema,
        table: &req.table,
        backslash_escapes,
        defaults,
        bits,
        preview,
    };
    dml::ordered(&req.changes)
        .into_iter()
        .map(|c| target.statement(c).map(|s| (s, c)).map_err(dml_error))
        .collect()
}

/// MySQL 的自增列：新增行时这一列用默认值，用 LAST_INSERT_ID() 取到它的值。
async fn auto_columns(pool: &DbPool, tab: &Tab, req: &EditReq) -> ApiResult<HashSet<String>> {
    if tab.kind != DbKind::Mysql
        || req.returning.is_empty()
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

/// 执行一条 INSERT，带回新行在 returning 列上的值。
/// PostgreSQL 和 SQLite 用 RETURNING；MySQL 取写入的值，用默认值的自增列取 LAST_INSERT_ID()，其他用默认值的列不知道值。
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
    if kind != DbKind::Mysql {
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
    exec(s, sql).await?;
    let mut last_id = None;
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
    let defaults = defaults(pool, tab, req).await?;
    let bits = bit_columns(pool, tab, req).await?;
    Ok(statements(tab, req, true, &defaults, &bits, true)?
        .into_iter()
        .map(|(s, _)| s)
        .collect())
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
    query: &QueryService,
    tab: &Tab,
    req: &CellReq,
    limit: usize,
) -> ApiResult<Cell> {
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    let defaults = HashMap::new();
    let mut st = tab.state.lock().await;
    check_database(tab, &st, &req.database)?;
    let s = st.session(tab).await?;
    let target = Target {
        kind: tab.kind,
        database: &req.database,
        schema: &req.schema,
        table: &req.table,
        backslash_escapes: backslash_escapes(tab, &mut **s).await?,
        defaults: &defaults,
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
    query: &QueryService,
    tab: &Tab,
    req: &RowsReq,
) -> ApiResult<Vec<Option<Vec<Cell>>>> {
    if query.is_running(&tab.id) {
        return Err(error::SESSION_BUSY.err());
    }
    let defaults = HashMap::new();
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
        defaults: &defaults,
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
pub async fn read_bytes(query: &QueryService, tab: &Tab, req: &CellReq) -> ApiResult<Vec<u8>> {
    match read_cell(query, tab, req, usize::MAX).await? {
        Cell::Null => Err(error::EDIT_VALUE_NULL.err()),
        Cell::Text(t) => Ok(t.into_bytes()),
        Cell::Bin { hex, .. } => {
            parse_hex(&hex).ok_or_else(|| error::SERVICE_ERROR.cause("invalid hex"))
        }
    }
}

async fn exec(s: &mut dyn Session, sql: &str) -> Result<Option<u64>, DbError> {
    let mut c = Collect::with_limit(1);
    s.execute(sql, &mut c).await?;
    Ok(c.affected)
}

const SAVEPOINT: &str = "rain_edit";

/// 在一个事务里依次执行：先删除、再修改、最后新增。修改和删除必须正好影响一行，否则回滚。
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
    let started = Instant::now();
    let defaults = defaults(pool, tab, req).await?;
    let bits = bit_columns(pool, tab, req).await?;
    let mut st = tab.state.lock().await;
    check_database(tab, &st, &req.database)?;
    let in_tx = st.tx;
    let (begin, rollback, commit) = if in_tx {
        (
            format!("SAVEPOINT {SAVEPOINT}"),
            format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"),
            Some(format!("RELEASE SAVEPOINT {SAVEPOINT}")),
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
        let stmts = statements(tab, req, backslash, &defaults, &bits, false)?;
        exec(&mut **s, &begin).await?;
        for (i, (sql, change)) in stmts.iter().enumerate() {
            let n = i + 1;
            let r = match change {
                Change::Insert { values } if !req.returning.is_empty() => insert_returning(
                    &mut **s,
                    tab.kind,
                    &tab.kind.qualified(&req.database, &req.schema, &req.table),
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
                _ => exec(&mut **s, sql).await,
            };
            let failed = match r {
                Ok(affected) if affected != Some(1) => Some(error::EDIT_ROW_CHANGED.msg(msg!(
                    "err.edit.rowChanged",
                    "第 {n} 条语句影响了 {count} 行，要修改的行不存在或已被修改，已回滚",
                    n,
                    count = affected.unwrap_or(0)
                ))),
                Ok(_) => None,
                Err(e) if e.connection_lost => return Err(ApiError::from(e)),
                Err(e) => Some(
                    error::EDIT_FAILED.msg(
                        msg!("err.edit.stmtFailed", "第 {n} 条语句执行失败，已回滚", n)
                            .with_cause(&e.message),
                    ),
                ),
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
        Ok(stmts.len())
    }
    .await;
    match r {
        Ok(statements) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            if commit.is_none() {
                st.tx = true;
            }
            info!(statements, elapsed_ms, in_tx = st.tx, "表数据已提交");
            Ok(ApplyResult {
                statements,
                elapsed_ms,
                in_tx: st.tx,
                inserted,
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
