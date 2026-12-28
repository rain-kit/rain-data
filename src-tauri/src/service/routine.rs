//! 函数、存储过程和事件：读取源码和参数，保存编辑后的定义，生成填好参数的调用语句。

use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::pool::DbPool;
use crate::core::db::{Cell, Collect, DbKind, ObjRef, ObjectKind, Session, query_strings};
use crate::core::schema::{RoutineDef, RoutineParam, UnitError};
use crate::core::sql::ddl::Scope;
use crate::core::sql::split::Stmt;
use crate::core::sql::{char_to_utf16, dml, plsql, routine, tsql_objects, utf16_len};
use crate::error::{self, ApiError, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineReq {
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    /// 正在编辑的例程，新建时为空。
    #[serde(default)]
    pub original: Option<ObjRef>,
    /// 编辑器里的 CREATE 语句。
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    /// 保存后的例程，改了名称或参数时和 original 不同。
    pub obj: ObjRef,
    pub elapsed_ms: u64,
}

/// 生成调用语句：values 是各参数的 SQL 表达式，空的表示 NULL。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallReq {
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub kind: ObjectKind,
    /// 所在的包（Oracle），独立的例程为空。
    #[serde(default)]
    pub package: String,
    pub name: String,
    #[serde(default)]
    pub pipelined: bool,
    #[serde(default)]
    pub params: Vec<RoutineParam>,
    #[serde(default)]
    pub values: Vec<String>,
}

fn unsupported() -> ApiError {
    error::OBJECT_UNSUPPORTED.err()
}

pub async fn load(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    schema: &str,
    obj: &ObjRef,
) -> ApiResult<RoutineDef> {
    pool.routine_def(conn_id, database, schema, obj)
        .await?
        .ok_or_else(|| error::DDL_NOT_FOUND.err())
}

/// 新建函数、存储过程或事件等时编辑器里的模板。table 是触发器所属的表。
pub fn template(
    kind: DbKind,
    database: &str,
    schema: &str,
    obj_kind: ObjectKind,
    table: &str,
) -> ApiResult<String> {
    let scope = Scope {
        kind,
        database,
        schema,
    };
    if kind.plsql() {
        plsql::template(scope, obj_kind, table)
    } else if kind == DbKind::Mssql {
        tsql_objects::template(scope, obj_kind, table)
    } else {
        routine::template(scope, obj_kind)
    }
    .ok_or_else(unsupported)
}

pub fn call_sql(kind: DbKind, req: &CallReq) -> ApiResult<String> {
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    if kind.plsql() {
        let callee = plsql::Callee {
            package: &req.package,
            name: &req.name,
            pipelined: req.pipelined,
        };
        return Ok(plsql::call(scope, callee, &req.params, &req.values));
    }
    routine::call(scope, req.kind, &req.name, &req.params, &req.values).ok_or_else(unsupported)
}

/// 保存编辑器里的定义。只读连接上不能执行。
/// MySQL 不能替换例程：先用临时名称建一次检查能否创建，再删除原来的并新建，失败时恢复原来的定义。
/// PostgreSQL 在一个事务里执行；名称或参数变了时会新建一个例程，这时删除原来的。
pub async fn save(pool: &DbPool, conn_id: &str, req: &RoutineReq) -> ApiResult<SaveResult> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let kind = conn.kind;
    let caps = kind.caps();
    if !caps.routine_edit && !caps.events {
        return Err(unsupported());
    }
    if kind.plsql() {
        let started = Instant::now();
        let mut s = pool.temp_session(conn_id, &req.database).await?;
        let r = save_plsql(&mut *s, kind, req).await;
        s.close().await;
        let obj = r?;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(conn = %conn.name, unit = %obj.name, elapsed_ms, "定义已保存");
        return Ok(SaveResult { obj, elapsed_ms });
    }
    if kind == DbKind::Mssql {
        let started = Instant::now();
        let mut s = pool.temp_session(conn_id, &req.database).await?;
        let r = save_mssql(&mut *s, req).await;
        s.close().await;
        let obj = r?;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(conn = %conn.name, module = %obj.name, elapsed_ms, "定义已保存");
        return Ok(SaveResult { obj, elapsed_ms });
    }
    let stmts = routine::source_statements(kind, &req.source);
    let Some(first) = stmts.first() else {
        return Err(error::DEF_INVALID.msg(msg!("err.routine.empty", "定义不能为空")));
    };
    let (obj_kind, name) = routine::parse_name(first.text(&req.source)).ok_or_else(|| {
        error::DEF_INVALID.msg(msg!(
            "err.routine.parse",
            "第一条语句应当是 CREATE FUNCTION、CREATE PROCEDURE 或 CREATE EVENT"
        ))
    })?;
    if !(if obj_kind == ObjectKind::Event {
        caps.events
    } else {
        caps.routine_edit
    }) {
        return Err(unsupported());
    }
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    let started = Instant::now();
    let mut s = pool.temp_session(conn_id, &req.database).await?;
    let r = if kind == DbKind::Mysql {
        save_mysql(&mut *s, scope, req, &stmts, obj_kind)
            .await
            .map(|()| ObjRef {
                kind: obj_kind,
                name: name.clone(),
                table: String::new(),
                args: String::new(),
            })
    } else {
        save_postgres(&mut *s, scope, req, &stmts, &name).await
    };
    s.close().await;
    let obj = r?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, routine = %obj.name, elapsed_ms, "例程已保存");
    Ok(SaveResult { obj, elapsed_ms })
}

/// 执行源码里的一条语句，出错位置换算成编辑器里的 UTF-16 偏移。
async fn exec_stmt(s: &mut dyn Session, src: &str, stmt: &Stmt) -> ApiResult<()> {
    let text = stmt.text(src);
    if let Err(e) = s.execute(text, &mut Collect::with_limit(1)).await {
        let position = e.position.map(|p| stmt.start16 + char_to_utf16(text, p));
        let mut err = ApiError::from(e);
        err.position = position;
        return Err(err);
    }
    Ok(())
}

/// 执行生成的语句，出错位置对编辑器没有意义，不带出去。
async fn exec(s: &mut dyn Session, sql: &str) -> ApiResult<()> {
    if let Err(e) = s.execute(sql, &mut Collect::with_limit(1)).await {
        let mut err = ApiError::from(e);
        err.position = None;
        return Err(err);
    }
    Ok(())
}

async fn save_mysql(
    s: &mut dyn Session,
    scope: Scope<'_>,
    req: &RoutineReq,
    stmts: &[Stmt],
    obj_kind: ObjectKind,
) -> ApiResult<()> {
    let Some(orig) = &req.original else {
        for stmt in stmts {
            exec_stmt(s, &req.source, stmt).await?;
        }
        return Ok(());
    };
    // 先用临时名称建一次：语法或权限有问题时，原来的例程还在。
    // 事件建好后可能马上按计划执行，不建临时的，失败时靠恢复原来的定义。
    if obj_kind != ObjectKind::Event {
        let short: String = orig.name.chars().take(48).collect();
        let tmp = scope.kind.quote_ident(&format!("_rd_tmp_{short}"));
        let tmp_sql =
            routine::with_name(stmts[0].text(&req.source), &tmp).ok_or_else(unsupported)?;
        let what = if obj_kind == ObjectKind::Procedure {
            "PROCEDURE"
        } else {
            "FUNCTION"
        };
        let drop_tmp = format!("DROP {what} IF EXISTS {tmp}");
        exec(s, &drop_tmp).await?;
        exec(s, &tmp_sql).await?;
        exec(s, &drop_tmp).await?;
    }

    let backup = s
        .routine_def(scope.database, scope.schema, orig)
        .await?
        .map(|d| d.source);
    exec(s, &scope.drop_object(orig).ok_or_else(unsupported)?).await?;
    for stmt in stmts {
        let Err(e) = exec_stmt(s, &req.source, stmt).await else {
            continue;
        };
        let restored = match &backup {
            Some(src) => exec(s, src).await.is_ok(),
            None => false,
        };
        if !restored {
            warn!(routine = %orig.name, "保存失败，原来的定义没能恢复");
            return Err(e);
        }
        let mut err = error::OBJECT_FAILED
            .msg(msg!("err.routine.restored", "保存失败，已恢复原来的定义").with_cause(cause(&e)));
        err.position = e.position;
        return Err(err);
    }
    Ok(())
}

/// 编译出错时的说明：每条错误一行，行号是编辑器里的。position 是第一条错误在编辑器里的 UTF-16 偏移。
fn compile_failure(
    src: &str,
    units: &[(Stmt, plsql::Unit)],
    errors: &[&UnitError],
) -> (String, Option<usize>) {
    let mut first = None;
    let lines: Vec<String> = errors
        .iter()
        .take(20)
        .map(|e| {
            let at = units
                .iter()
                .find(|(_, u)| u.body == e.body)
                .and_then(|(st, u)| plsql::error_offset(st.text(src), u, e).map(|p| st.start + p));
            let Some(at) = at else {
                return e.text.clone();
            };
            first.get_or_insert_with(|| utf16_len(&src[..at]));
            let line = src[..at].matches('\n').count() + 1;
            let col = src[..at].rsplit('\n').next().unwrap_or("").chars().count() + 1;
            format!("{line}:{col} {}", e.text)
        })
        .collect();
    (lines.join("\n"), first)
}

/// Oracle 的 `CREATE OR REPLACE` 有编译错误时也会替换掉原来的定义，留下不能用的对象：
/// 执行后读编译错误，有错误时恢复原来的定义，新建的则删掉。包和类型只执行改过的头或体。
/// 改了名称时先建新的，再删除原来的。
async fn save_plsql(s: &mut dyn Session, kind: DbKind, req: &RoutineReq) -> ApiResult<ObjRef> {
    let src = req.source.as_str();
    if src.trim().is_empty() {
        return Err(error::DEF_INVALID.msg(msg!("err.routine.empty", "定义不能为空")));
    }
    let mut units = plsql::units(src).ok_or_else(|| {
        error::DEF_INVALID.msg(msg!(
            "err.unit.parse",
            "只能包含同一个对象的 CREATE 语句，包和类型可以有头和体两条，用单独一行的 / 隔开"
        ))
    })?;
    units.sort_by_key(|(_, u)| u.body);
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    if let Some((_, u)) = units
        .iter()
        .find(|(_, u)| !u.owner.is_empty() && u.owner != req.database)
    {
        return Err(error::DEF_INVALID.msg(msg!(
            "err.unit.schema",
            "名称里的模式 {owner} 和当前模式 {schema} 不同",
            owner = &u.owner,
            schema = &req.database
        )));
    }
    let target = ObjRef {
        kind: units[0].1.kind,
        name: units[0].1.name.clone(),
        table: String::new(),
        args: String::new(),
    };
    let same = |o: &ObjRef| o.kind == target.kind && o.name == target.name;
    let replacing = req.original.as_ref().is_some_and(same);
    let current = s
        .routine_def(&req.database, &req.schema, &target)
        .await?
        .map(|d| d.source);
    if !replacing && current.is_some() {
        return Err(error::OBJECT_FAILED.msg(msg!(
            "err.unit.exists",
            "已经有名为 {name} 的对象，没有覆盖它",
            name = &target.name
        )));
    }
    if replacing && current.is_none() {
        return Err(error::DDL_NOT_FOUND.err());
    }
    let old_src = current.unwrap_or_default();
    let old = if replacing {
        plsql::units(&old_src).ok_or_else(unsupported)?
    } else {
        Vec::new()
    };
    let old_part = |body: bool| {
        old.iter()
            .find(|(_, u)| u.body == body)
            .map(|(st, _)| st.text(&old_src))
    };
    let what = if target.kind == ObjectKind::Type {
        "TYPE"
    } else {
        "PACKAGE"
    };
    let name = scope.name(&target.name);
    // 达梦的头和体只能一起编译。
    let compile = if kind == DbKind::Dameng {
        format!("ALTER {what} {name} COMPILE")
    } else {
        format!("ALTER {what} {name} COMPILE BODY")
    };
    if old_part(true).is_some() && !units.iter().any(|(_, u)| u.body) {
        return Err(error::DEF_INVALID.msg(msg!(
            "err.unit.bodyMissing",
            "编辑器里没有 {what} BODY，数据库里的不会删除；要去掉它，请在查询里执行 DROP {what} BODY {name}",
            what,
            name = &name
        )));
    }
    let changed: Vec<&(Stmt, plsql::Unit)> = units
        .iter()
        .filter(|(st, u)| old_part(u.body).is_none_or(|o| !plsql::same_source(o, st.text(src))))
        .collect();
    if changed.is_empty() {
        return Ok(target);
    }
    // 重新创建触发器会把它启用，原来停用的要再停用。
    let disabled = match &req.original {
        Some(o) if o.kind == ObjectKind::Trigger => trigger_disabled(s, &req.database, o).await?,
        _ => false,
    };
    let before = if replacing {
        s.unit_errors(&req.database, &target).await?
    } else {
        Vec::new()
    };

    let mut done: Vec<&plsql::Unit> = Vec::new();
    let mut failure: Option<(String, Option<usize>)> = None;
    for (st, u) in &changed {
        if let Err(e) = exec_stmt(s, src, st).await {
            failure = Some((cause(&e), e.position));
            break;
        }
        done.push(u);
    }
    if failure.is_none() {
        let touched = |body: bool| changed.iter().any(|(_, u)| u.body == body);
        if !touched(true) && old_part(true).is_some() {
            // 只改了头：体要重新编译才知道还能不能用。
            let _ = exec(s, &compile).await;
        }
        let errors = s.unit_errors(&req.database, &target).await?;
        let new: Vec<&UnitError> = errors
            .iter()
            .filter(|e| touched(e.body) || !before.iter().any(|b| b.body == e.body))
            .collect();
        if !new.is_empty() {
            failure = Some(compile_failure(src, &units, &new));
        }
    }
    let disable = plsql::set_trigger(scope, &target.name, false);
    let Some((text, position)) = failure else {
        if disabled {
            exec(s, &disable).await?;
        }
        if let Some(orig) = req.original.as_ref().filter(|o| !same(o)) {
            exec(s, &scope.drop_object(orig).ok_or_else(unsupported)?).await?;
        }
        return Ok(target);
    };

    let mut restored = true;
    for u in &done {
        let sql = match old_part(u.body) {
            Some(o) => o.to_string(),
            None if u.body && (replacing || units.len() == 1) => format!("DROP {what} BODY {name}"),
            None if u.body => continue,
            None => scope.drop_object(&target).ok_or_else(unsupported)?,
        };
        restored &= exec(s, &sql).await.is_ok();
    }
    if replacing && !done.is_empty() {
        if disabled {
            restored &= exec(s, &disable).await.is_ok();
        }
        if old_part(true).is_some() {
            let _ = exec(s, &compile).await;
        }
    }
    let msg = if !restored {
        warn!(unit = %target.name, "保存失败，原来的定义没能恢复");
        msg!(
            "err.unit.notRestored",
            "保存失败，{name} 原来的定义也没能恢复，请检查它现在的状态",
            name = &target.name
        )
    } else if replacing {
        msg!("err.routine.restored", "保存失败，已恢复原来的定义")
    } else {
        msg!("err.unit.notCreated", "编译出错，没有创建")
    };
    let mut err = error::OBJECT_FAILED.msg(msg.with_cause(text));
    err.position = position;
    Err(err)
}

/// SQL Server 的过程、函数、触发器和类型：全部批次在一个事务里执行，失败时回滚。
/// 修改原来的对象时用 ALTER，保留它的权限；新建时用 CREATE，不会覆盖已有的同名对象。
/// 改了名称时先建新的，再删除原来的。类型不能修改，先删除再建。
async fn save_mssql(s: &mut dyn Session, req: &RoutineReq) -> ApiResult<ObjRef> {
    let src = req.source.as_str();
    if src.trim().is_empty() {
        return Err(error::DEF_INVALID.msg(msg!("err.routine.empty", "定义不能为空")));
    }
    let scope = Scope {
        kind: DbKind::Mssql,
        database: &req.database,
        schema: &req.schema,
    };
    let stmts = routine::source_statements(scope.kind, src);
    let mut found = stmts
        .iter()
        .enumerate()
        .filter_map(|(i, st)| Some((i, tsql_objects::parse_module(st.text(src))?)))
        .filter(|(_, m)| m.kind != ObjectKind::View);
    let (Some((at, module)), None) = (found.next(), found.next()) else {
        return Err(error::DEF_INVALID.msg(msg!(
            "err.unit.parseMssql",
            "只能包含一个过程、函数、表触发器或类型的 CREATE 语句，其他语句用单独一行的 GO 隔开"
        )));
    };
    if !module.schema.is_empty() && !module.schema.eq_ignore_ascii_case(&req.schema) {
        return Err(error::DEF_INVALID.msg(msg!(
            "err.unit.schema",
            "名称里的模式 {owner} 和当前模式 {schema} 不同",
            owner = &module.schema,
            schema = &req.schema
        )));
    }
    let same = |o: &&ObjRef| o.kind == module.kind && o.name.eq_ignore_ascii_case(&module.name);
    let replaced = req.original.as_ref().filter(same);
    let target = replaced.cloned().unwrap_or_else(|| ObjRef {
        kind: module.kind,
        name: module.name.clone(),
        table: module.table.clone(),
        args: String::new(),
    });
    let is_type = module.kind == ObjectKind::Type;
    let verb = if replaced.is_some() && !is_type {
        "ALTER"
    } else {
        "CREATE"
    };
    let state = match &req.original {
        Some(o) if !is_type => module_state(s, scope, &o.name).await?,
        _ => ModuleState::default(),
    };

    // 建过程时的这两项设置和它一起保存，保持原来的；源码里写了 SET 时以源码为准。
    if state.ansi_nulls_off {
        exec(s, "SET ANSI_NULLS OFF").await?;
    }
    if state.quoted_off {
        exec(s, "SET QUOTED_IDENTIFIER OFF").await?;
    }
    exec(s, dml::begin(scope.kind)).await?;
    let r = async {
        if is_type && let Some(o) = replaced {
            exec(s, &scope.drop_object(o).ok_or_else(unsupported)?).await?;
        }
        for (i, st) in stmts.iter().enumerate() {
            if i != at {
                exec_stmt(s, src, st).await?;
                continue;
            }
            let text = st.text(src);
            let sql = module.rewrite(text, verb, &scope.name(&target.name));
            if let Err(e) = s.execute(&sql.sql, &mut Collect::with_limit(1)).await {
                let position = e.position.map(|p| {
                    let byte = sql
                        .sql
                        .char_indices()
                        .nth(p)
                        .map_or(sql.sql.len(), |(b, _)| b);
                    let byte = sql.original(byte).min(text.len());
                    st.start16 + utf16_len(text.get(..byte).unwrap_or(text))
                });
                let mut err = ApiError::from(e);
                err.position = position;
                return Err(err);
            }
        }
        if state.disabled {
            // 修改或重新创建触发器会把它启用。
            let off = tsql_objects::set_trigger(scope, &module.table, &target.name, false);
            exec(s, &off).await?;
        }
        if replaced.is_none()
            && let Some(o) = &req.original
        {
            exec(s, &scope.drop_object(o).ok_or_else(unsupported)?).await?;
        }
        exec(s, "COMMIT").await
    }
    .await;
    if let Err(e) = r {
        let _ = exec(s, "ROLLBACK").await;
        return Err(e);
    }
    Ok(target)
}

/// 重新保存时要保持的状态。
#[derive(Default)]
struct ModuleState {
    ansi_nulls_off: bool,
    quoted_off: bool,
    /// 触发器停用了。
    disabled: bool,
}

async fn module_state(s: &mut dyn Session, scope: Scope<'_>, name: &str) -> ApiResult<ModuleState> {
    let rows = query_strings(
        s,
        &format!(
            "SELECT CAST(m.uses_ansi_nulls AS int), CAST(m.uses_quoted_identifier AS int), \
             CAST(t.is_disabled AS int) FROM sys.sql_modules m \
             LEFT JOIN sys.triggers t ON t.object_id = m.object_id WHERE m.object_id = OBJECT_ID({})",
            dml::text_literal(scope.kind, &scope.name(name), false)
        ),
    )
    .await?;
    let is = |i: usize, v: &str| {
        rows.first()
            .and_then(|r| r.get(i)?.as_deref())
            .is_some_and(|x| x == v)
    };
    Ok(ModuleState {
        ansi_nulls_off: is(0, "0"),
        quoted_off: is(1, "0"),
        disabled: is(2, "1"),
    })
}

/// 错误里数据库返回的原文。
fn cause(e: &ApiError) -> String {
    e.msg
        .params
        .get("cause")
        .map(|p| p.to_string())
        .unwrap_or_default()
}

async fn trigger_disabled(s: &mut dyn Session, owner: &str, o: &ObjRef) -> ApiResult<bool> {
    let lit = |v: &str| dml::text_literal(DbKind::Oracle, v, false);
    let mut c = Collect::with_limit(1);
    s.execute(
        &format!(
            "SELECT status FROM all_triggers WHERE owner = {} AND trigger_name = {}",
            lit(owner),
            lit(&o.name)
        ),
        &mut c,
    )
    .await?;
    Ok(c.rows
        .first()
        .and_then(|r| r.first())
        .is_some_and(|v| matches!(v, Cell::Text(t) if t == "DISABLED" || t == "N")))
}

/// 模式下的全部函数和存储过程。
async fn routines(s: &mut dyn Session, scope: Scope<'_>) -> ApiResult<Vec<ObjRef>> {
    Ok(s.objects(scope.database, scope.schema)
        .await?
        .into_iter()
        .filter(|o| matches!(o.kind, ObjectKind::Function | ObjectKind::Procedure))
        .map(|o| ObjRef {
            kind: o.kind,
            name: o.name,
            table: String::new(),
            args: o.args,
        })
        .collect())
}

async fn save_postgres(
    s: &mut dyn Session,
    scope: Scope<'_>,
    req: &RoutineReq,
    stmts: &[Stmt],
    name: &str,
) -> ApiResult<ObjRef> {
    let before = routines(s, scope).await?;
    exec(s, dml::begin(scope.kind)).await?;
    let r = async {
        for stmt in stmts {
            exec_stmt(s, &req.source, stmt).await?;
        }
        let after = routines(s, scope).await?;
        let created: Vec<&ObjRef> = after.iter().filter(|o| !before.contains(o)).collect();
        if let Some(orig) = &req.original
            && !created.is_empty()
            && after.contains(orig)
        {
            exec(s, &scope.drop_object(orig).ok_or_else(unsupported)?).await?;
        }
        let saved = created
            .first()
            .map(|o| (*o).clone())
            .or_else(|| {
                req.original
                    .clone()
                    .filter(|o| o.name == name && after.contains(o))
            })
            .or_else(|| after.iter().find(|o| o.name == name).cloned())
            .unwrap_or_else(|| ObjRef {
                kind: ObjectKind::Function,
                name: name.to_string(),
                table: String::new(),
                args: String::new(),
            });
        Ok::<_, ApiError>(saved)
    }
    .await;
    match r {
        Ok(saved) => {
            exec(s, "COMMIT").await?;
            Ok(saved)
        }
        Err(e) => {
            let _ = exec(s, "ROLLBACK").await;
            Err(e)
        }
    }
}
