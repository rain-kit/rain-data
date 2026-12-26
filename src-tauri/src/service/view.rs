//! 视图编辑器：读取视图定义，按修改生成新建、替换、改名语句给界面预览，确认后在临时会话上执行。

use std::time::Instant;

use serde::Deserialize;
use tracing::info;

use super::object::{RunResult, run_on_temp, sqlite_triggers};
use super::pool::DbPool;
use crate::core::db::DbKind;
use crate::core::schema::ViewDef;
use crate::core::sql::ddl::Scope;
use crate::core::sql::view;
use crate::error::{self, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewReq {
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    /// 修改前的定义，新建视图时为空。
    #[serde(default)]
    pub original: Option<ViewDef>,
    pub view: ViewDef,
}

pub async fn load(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    schema: &str,
    name: &str,
) -> ApiResult<ViewDef> {
    pool.view_def(conn_id, database, schema, name)
        .await?
        .ok_or_else(|| error::DDL_NOT_FOUND.err())
}

/// 保存要执行的语句；没有修改时为空。
pub async fn statements(pool: &DbPool, conn_id: &str, req: &ViewReq) -> ApiResult<Vec<String>> {
    let kind = pool.conn(conn_id)?.kind;
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    let triggers = match &req.original {
        Some(old) if kind == DbKind::Sqlite => {
            sqlite_triggers(pool, conn_id, &req.database, &req.schema, &old.name).await?
        }
        _ => Vec::new(),
    };
    view::view_statements(scope, req.original.as_ref(), &req.view, &triggers)
        .map_err(|m| error::DEF_INVALID.msg(m))
}

/// 新建或修改视图。只读连接上不能执行。
pub async fn save(pool: &DbPool, conn_id: &str, req: &ViewReq) -> ApiResult<RunResult> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let stmts = statements(pool, conn_id, req).await?;
    let started = Instant::now();
    if !stmts.is_empty() {
        run_on_temp(pool, conn_id, &req.database, conn.kind, &stmts).await?;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, view = %req.view.name, statements = stmts.len(), elapsed_ms, "视图已保存");
    Ok(RunResult {
        statements: stmts.len(),
        elapsed_ms,
    })
}
