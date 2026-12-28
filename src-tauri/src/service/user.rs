//! 用户和权限：读取账户和授权，按修改生成语句给界面预览，确认后在临时会话上执行。

use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::info;

use super::object::{RunResult, run_on_temp};
use super::pool::DbPool;
use crate::core::db::DbKind;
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

/// 授权所在的数据库：SQL Server 里属于某个库的用户和角色总是它自己的库。
fn scope<'a>(pool: &DbPool, conn_id: &str, database: &'a str, host: &'a str) -> ApiResult<&'a str> {
    let mssql = pool.conn(conn_id)?.kind == DbKind::Mssql;
    Ok(if mssql && !host.is_empty() {
        host
    } else {
        database
    })
}

pub async fn load(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    name: &str,
    host: &str,
) -> ApiResult<UserDef> {
    supported(pool, conn_id)?;
    let database = scope(pool, conn_id, database, host)?;
    pool.user_def(conn_id, database, name, host)
        .await?
        .ok_or_else(|| error::USER_NOT_FOUND.err())
}

/// 导出成 SQL：重新建出这个账户的语句，能读到时带上密码的摘要。
pub async fn script(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    name: &str,
    host: &str,
) -> ApiResult<Vec<String>> {
    supported(pool, conn_id)?;
    let database = scope(pool, conn_id, database, host)?;
    pool.user_script(conn_id, database, name, host)
        .await?
        .ok_or_else(|| error::USER_NOT_FOUND.err())
}

async fn build(pool: &DbPool, conn_id: &str, req: &UserReq, mask: bool) -> ApiResult<Vec<String>> {
    supported(pool, conn_id)?;
    let kind = pool.conn(conn_id)?.kind;
    let info = pool.user_info(conn_id).await?;
    let mut new = req.user.clone();
    if new.database.is_empty() {
        new.database = req.database.clone();
    }
    user::user_statements(kind, &info, req.original.as_ref(), &new, mask)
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
        let database = scope(pool, conn_id, &req.database, &req.user.host)?;
        run_on_temp(pool, conn_id, database, conn.kind, &stmts).await?;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, user = %req.user.name, statements = stmts.len(), elapsed_ms, "用户已保存");
    Ok(RunResult {
        statements: stmts.len(),
        elapsed_ms,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropReq {
    pub user: UserDef,
    /// PostgreSQL：先在每个库里处理这个角色拥有的对象和授权。
    /// SQL Server：先在每个库里删除登录名对应的用户。
    #[serde(default)]
    pub release: bool,
    /// release 时把拥有的对象转给这个角色；为空时直接删掉这些对象。
    #[serde(default)]
    pub reassign: String,
    /// Oracle、达梦：连同用户拥有的对象一起删除。
    #[serde(default)]
    pub cascade: bool,
}

/// 删除时要执行的语句：databases 里每个库各执行一遍 each，最后执行 last。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropPlan {
    pub databases: Vec<String>,
    pub each: Vec<String>,
    pub last: String,
    /// 会跟着用户一起删掉的对象，最多列 [`MAX_OWNED`] 个；要确认后带上 cascade 才能删除。
    pub owned: Vec<String>,
    pub owned_total: usize,
}

const MAX_OWNED: usize = 500;

pub async fn drop_plan(pool: &DbPool, conn_id: &str, req: &DropReq) -> ApiResult<DropPlan> {
    supported(pool, conn_id)?;
    if req.user.name.trim().is_empty() {
        return Err(error::OBJECT_NAME_EMPTY.err());
    }
    let kind = pool.conn(conn_id)?.kind;
    let info = pool.user_info(conn_id).await?;
    let last = user::drop_user(kind, &info, &req.user, req.cascade);
    if kind == DbKind::Mssql {
        let mapped = req.release && req.user.host.is_empty() && !req.user.role;
        let (databases, each) = if mapped {
            (
                pool.all_databases(conn_id).await?,
                vec![user::drop_mapped(&req.user)],
            )
        } else {
            (Vec::new(), Vec::new())
        };
        return Ok(DropPlan {
            databases,
            each,
            last,
            owned: Vec::new(),
            owned_total: 0,
        });
    }
    if !req.release || !info.members {
        let mut owned = if req.user.role {
            Vec::new()
        } else {
            pool.owned_objects(conn_id, &req.user.name).await?
        };
        let owned_total = owned.len();
        owned.truncate(MAX_OWNED);
        return Ok(DropPlan {
            databases: Vec::new(),
            each: Vec::new(),
            last,
            owned,
            owned_total,
        });
    }
    Ok(DropPlan {
        databases: pool.all_databases(conn_id).await?,
        each: user::release_owned(&req.user, &req.reassign),
        last,
        owned: Vec::new(),
        owned_total: 0,
    })
}

/// 删除账户。只读连接上不能执行。
pub async fn drop(pool: &DbPool, conn_id: &str, req: &DropReq) -> ApiResult<()> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let plan = drop_plan(pool, conn_id, req).await?;
    for db in &plan.databases {
        run_on_temp(pool, conn_id, db, conn.kind, &plan.each).await?;
    }
    let database = scope(pool, conn_id, "", &req.user.host)?;
    run_on_temp(pool, conn_id, database, conn.kind, &[plan.last]).await?;
    info!(conn = %conn.name, user = %req.user.name, databases = plan.databases.len(), "用户已删除");
    Ok(())
}
