use tauri::State;

use crate::app::AppState;
use crate::core::db::{ObjRef, TableStat};
use crate::core::sql::ddl::Maintain;
use crate::error::ApiResult;
use crate::service::object::{self, MaintainResult, ObjectReq, RunResult};

type S<'a> = State<'a, AppState>;

/// 对象列表页：表和视图的行数、大小等。
#[tauri::command]
pub async fn db_table_stats(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
) -> ApiResult<Vec<TableStat>> {
    s.pool.table_stats(&id, &database, &schema).await
}

#[tauri::command]
pub async fn db_ddl(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    obj: ObjRef,
) -> ApiResult<String> {
    s.pool.ddl(&id, &database, &schema, &obj).await
}

/// 对象操作要执行的语句，确认前预览。
#[tauri::command]
pub async fn object_sql(s: S<'_>, id: String, req: ObjectReq) -> ApiResult<Vec<String>> {
    object::statements(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn object_run(s: S<'_>, id: String, req: ObjectReq) -> ApiResult<RunResult> {
    object::run(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn table_maintain(
    s: S<'_>,
    id: String,
    database: String,
    tables: Vec<String>,
    op: Maintain,
) -> ApiResult<MaintainResult> {
    object::maintain(&s.pool, &id, &database, &tables, op).await
}
