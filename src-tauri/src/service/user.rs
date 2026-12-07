//! 用户和权限：读取账户和授权，按修改生成语句给界面预览，确认后在临时会话上执行。

use std::time::Instant;

use serde::Deserialize;
use tracing::info;

use super::object::{RunResult, run_on_temp};
use super::pool::DbPool;
use crate::core::schema::{UserDef, UserInfo, UserItem};
use crate::core::sql::user;
use crate::error::{self, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserReq {
    /// 执行授权的数据库（PostgreSQL 的表授权要在表所在的库里执行），为空时用连接的默认库。
    #[serde(default)]
    pub database: String,
    /// 修改前的账户，新建时为空。
    #[serde(default)]
    pub original: Option<UserDef>,
    pub user: UserDef,
}

fn supported(pool: &DbPool, conn_id: &str) -> ApiResult<()> {
    if pool.conn(conn_id)?.kind.caps().users {
        Ok(())
    } else {
        Err(error::OBJECT_UNSUPPORTED.err())
    }
}

pub async fn info(pool: &DbPool, conn_id: &str) -> ApiResult<UserInfo> {
    supported(pool, conn_id)?;
    pool.user_info(conn_id).await
}

pub async fn list(pool: &DbPool, conn_id: &str) -> ApiResult<Vec<UserItem>> {
    supported(pool, conn_id)?;
    pool.users(conn_id).await
}

pub async fn load(pool: &DbPool, conn_id: &str, database: &str, name: &str, host: &str) -> ApiResult<UserDef> {
    supported(pool, conn_id)?;
    pool.user_def(conn_id, database, name, host)
        .await?
        .ok_or_else(|| error::USER_NOT_FOUND.err())
}

async fn build(pool: &DbPool, conn_id: &str, req: &UserReq, mask: bool) -> ApiResult<Vec<String>> {
    supported(pool, conn_id)?;
    let kind = pool.conn(conn_id)?.kind;
    let info = pool.user_info(conn_id).await?;
    user::user_statements(kind, &info, req.original.as_ref(), &req.user, mask)
        .map_err(|m| error::DEF_INVALID.msg(m))
}

/// 预览用的语句，密码显示成星号；没有修改时为空。
pub async fn statements(pool: &DbPool, conn_id: &str, req: &UserReq) -> ApiResult<Vec<String>> {
    build(pool, conn_id, req, true).await
}

/// 新建或修改账户。只读连接上不能执行。
pub async fn save(pool: &DbPool, conn_id: &str, req: &UserReq) -> ApiResult<RunResult> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let stmts = build(pool, conn_id, req, false).await?;
    let started = Instant::now();
    if !stmts.is_empty() {
        run_on_temp(pool, conn_id, &req.database, conn.kind, &stmts).await?;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, user = %req.user.name, statements = stmts.len(), elapsed_ms, "用户已保存");
    Ok(RunResult {
        statements: stmts.len(),
        elapsed_ms,
    })
}

/// 删除账户。只读连接上不能执行。
pub async fn drop(pool: &DbPool, conn_id: &str, user: &UserDef) -> ApiResult<()> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    supported(pool, conn_id)?;
    if user.name.trim().is_empty() {
        return Err(error::OBJECT_NAME_EMPTY.err());
    }
    let info = pool.user_info(conn_id).await?;
    let sql = user::drop_user(conn.kind, &info, user);
    run_on_temp(pool, conn_id, "", conn.kind, &[sql]).await?;
    info!(conn = %conn.name, user = %user.name, "用户已删除");
    Ok(())
}
