//! 定时作业（Oracle 的 `DBMS_SCHEDULER`、SQL Server 代理）：读取列表、定义和运行记录，按修改生成语句给界面预览，
//! 确认后在临时会话上执行。

use std::time::Instant;

use serde::Deserialize;
use tracing::info;

use super::object::{RunResult, run_on_temp};
use super::pool::DbPool;
use crate::core::sql::job::{self, JobDef, JobDetail, JobInfo, JobItem, JobOp, JobRun};
use crate::error::{self, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobReq {
    /// 修改前的作业，新建时为空。
    #[serde(default)]
    pub original: Option<JobDef>,
    pub job: JobDef,
}

fn supported(pool: &DbPool, conn_id: &str) -> ApiResult<()> {
    if pool.conn(conn_id)?.kind.caps().jobs {
        Ok(())
    } else {
        Err(error::OBJECT_UNSUPPORTED.err())
    }
}

pub async fn info(pool: &DbPool, conn_id: &str) -> ApiResult<JobInfo> {
    supported(pool, conn_id)?;
    pool.with_meta(conn_id, "", |s| Box::pin(s.job_info()))
        .await
}

pub async fn list(pool: &DbPool, conn_id: &str) -> ApiResult<Vec<JobItem>> {
    supported(pool, conn_id)?;
    pool.with_meta(conn_id, "", |s| Box::pin(s.jobs())).await
}

pub async fn load(pool: &DbPool, conn_id: &str, owner: &str, name: &str) -> ApiResult<JobDetail> {
    supported(pool, conn_id)?;
    let (o, n) = (owner.to_string(), name.to_string());
    pool.with_meta(conn_id, "", move |s| {
        let (o, n) = (o.clone(), n.clone());
        Box::pin(async move { s.job(&o, &n).await })
    })
    .await?
    .ok_or_else(|| error::JOB_NOT_FOUND.err())
}

pub async fn runs(pool: &DbPool, conn_id: &str, owner: &str, name: &str) -> ApiResult<Vec<JobRun>> {
    supported(pool, conn_id)?;
    let (o, n) = (owner.to_string(), name.to_string());
    pool.with_meta(conn_id, "", move |s| {
        let (o, n) = (o.clone(), n.clone());
        Box::pin(async move { s.job_runs(&o, &n).await })
    })
    .await
}

/// 要执行的语句。没有修改时是现在的定义（新建它的语句），edited 为假。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSql {
    pub sql: String,
    pub edited: bool,
}

pub fn statement(req: &JobReq) -> ApiResult<JobSql> {
    let r = match &req.original {
        None => job::create(&req.job).map(Some),
        Some(old) => job::alter(old, &req.job),
    };
    match r.map_err(|m| error::DEF_INVALID.msg(m))? {
        Some(sql) => Ok(JobSql { sql, edited: true }),
        None => job::create(&req.job)
            .map(|sql| JobSql { sql, edited: false })
            .map_err(|m| error::DEF_INVALID.msg(m)),
    }
}

/// 新建或修改作业。只读连接上不能执行。
pub async fn save(pool: &DbPool, conn_id: &str, req: &JobReq) -> ApiResult<RunResult> {
    let sql = statement(req)?;
    let started = Instant::now();
    if sql.edited {
        run(pool, conn_id, sql.sql).await?;
        info!(conn_id, owner = %req.job.owner, job = %req.job.name, "作业已保存");
    }
    Ok(RunResult {
        statements: sql.edited as usize,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// 启用、停用、立即执行、停止或删除作业。只读连接上不能执行。
pub async fn run_op(
    pool: &DbPool,
    conn_id: &str,
    owner: &str,
    name: &str,
    op: JobOp,
) -> ApiResult<()> {
    let kind = pool.conn(conn_id)?.kind;
    let sql = job::op(kind, owner, name, op).map_err(|m| error::DEF_INVALID.msg(m))?;
    run(pool, conn_id, sql).await?;
    info!(conn_id, owner, job = name, ?op, "已操作作业");
    Ok(())
}

async fn run(pool: &DbPool, conn_id: &str, sql: String) -> ApiResult<()> {
    supported(pool, conn_id)?;
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    run_on_temp(pool, conn_id, "", conn.kind, &[sql]).await
}
