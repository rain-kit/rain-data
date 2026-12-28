//! 函数、存储过程和事件：读取源码和参数，保存编辑后的定义，生成填好参数的调用语句。

use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::pool::DbPool;
use crate::core::db::{Collect, DbKind, ObjRef, ObjectKind, Session};
use crate::core::schema::{RoutineDef, RoutineParam};
use crate::core::sql::ddl::Scope;
use crate::core::sql::split::Stmt;
use crate::core::sql::{char_to_utf16, dml, routine};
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
    pub name: String,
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

/// 新建函数、存储过程或事件时编辑器里的模板。
pub fn template(
    kind: DbKind,
    database: &str,
    schema: &str,
    obj_kind: ObjectKind,
) -> ApiResult<String> {
    routine::template(
        Scope {
            kind,
            database,
            schema,
        },
        obj_kind,
    )
    .ok_or_else(unsupported)
}

pub fn call_sql(kind: DbKind, req: &CallReq) -> ApiResult<String> {
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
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
        let cause = e
            .msg
            .params
            .get("cause")
            .map(|p| p.to_string())
            .unwrap_or_default();
        let mut err = error::OBJECT_FAILED
            .msg(msg!("err.routine.restored", "保存失败，已恢复原来的定义").with_cause(cause));
        err.position = e.position;
        return Err(err);
    }
    Ok(())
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
