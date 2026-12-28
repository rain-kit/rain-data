use tauri::State;

use crate::app::AppState;
use crate::core::sql::job::{JobDetail, JobInfo, JobItem, JobOp, JobRun};
use crate::error::ApiResult;
use crate::service::job::{self, JobReq, JobSql};
use crate::service::object::RunResult;

type S<'a> = State<'a, AppState>;

/// 编辑作业时可以选的程序、计划、作业类等。
#[tauri::command]
pub async fn job_info(s: S<'_>, id: String) -> ApiResult<JobInfo> {
    job::info(&s.pool, &id).await
}

#[tauri::command]
pub async fn job_list(s: S<'_>, id: String) -> ApiResult<Vec<JobItem>> {
    job::list(&s.pool, &id).await
}

#[tauri::command]
pub async fn job_load(s: S<'_>, id: String, owner: String, name: String) -> ApiResult<JobDetail> {
    job::load(&s.pool, &id, &owner, &name).await
}

/// 运行记录，正在运行的排在最前。
#[tauri::command]
pub async fn job_runs(s: S<'_>, id: String, owner: String, name: String) -> ApiResult<Vec<JobRun>> {
    job::runs(&s.pool, &id, &owner, &name).await
}

/// 预览要执行的语句，没有修改时是现在的定义。
#[tauri::command]
pub async fn job_sql(req: JobReq) -> ApiResult<JobSql> {
    job::statement(&req)
}

#[tauri::command]
pub async fn job_save(s: S<'_>, id: String, req: JobReq) -> ApiResult<RunResult> {
    job::save(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn job_op(s: S<'_>, id: String, owner: String, name: String, op: JobOp) -> ApiResult<()> {
    job::run_op(&s.pool, &id, &owner, &name, op).await
}
