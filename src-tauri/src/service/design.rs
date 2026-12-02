//! 表设计器：读取表结构，按修改生成 CREATE / ALTER 给界面预览，确认后在临时会话上执行。

use std::time::Instant;

use serde::Deserialize;
use tracing::info;

use super::object::{RunResult, run_on_temp, sqlite_triggers};
use super::pool::DbPool;
use crate::core::db::DbKind;
use crate::core::schema::{DesignInfo, TableDef};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design;
use crate::error::{self, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignReq {
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    /// 修改前的表结构，新建表时为空。
    #[serde(default)]
    pub original: Option<TableDef>,
    pub table: TableDef,
}

pub async fn load(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    schema: &str,
    table: &str,
) -> ApiResult<TableDef> {
    pool.table_def(conn_id, database, schema, table)
        .await?
        .ok_or_else(|| error::DESIGN_NOT_FOUND.err())
}

pub async fn info(pool: &DbPool, conn_id: &str, database: &str) -> ApiResult<DesignInfo> {
    pool.design_info(conn_id, database).await
}

/// 保存要执行的语句；没有修改时为空。
pub async fn statements(pool: &DbPool, conn_id: &str, req: &DesignReq) -> ApiResult<Vec<String>> {
    let kind = pool.conn(conn_id)?.kind;
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    let r = match &req.original {
        None => design::create_table(scope, &req.table),
        Some(old) => {
            let triggers = if kind == DbKind::Sqlite {
                sqlite_triggers(pool, conn_id, &req.database, &req.schema, &old.name).await?
            } else {
                Vec::new()
            };
            design::alter_table(scope, old, &req.table, &triggers)
        }
    };
    r.map_err(|m| error::DESIGN_INVALID.msg(m))
}

/// 新建或修改表。只读连接上不能执行。
pub async fn save(pool: &DbPool, conn_id: &str, req: &DesignReq) -> ApiResult<RunResult> {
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
    info!(conn = %conn.name, table = %req.table.name, statements = stmts.len(), elapsed_ms, "表结构已保存");
    Ok(RunResult {
        statements: stmts.len(),
        elapsed_ms,
    })
}
