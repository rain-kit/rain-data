use tauri::State;

use crate::app::AppState;
use crate::core::db::{DatabaseInfo, ObjRef, TableStat};
use crate::core::schema::{DatabaseOptions, SequenceDef};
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

/// 信息面板：一张表或视图的统计信息，不存在时返回 null。
#[tauri::command]
pub async fn db_table_stat(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    table: String,
) -> ApiResult<Option<TableStat>> {
    s.pool.table_stat(&id, &database, &schema, &table).await
}

/// 信息面板：数据库的属性，schema 不为空时是模式的属性。
#[tauri::command]
pub async fn db_database_info(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
) -> ApiResult<DatabaseInfo> {
    s.pool.database_info(&id, &database, &schema).await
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
/// 新建数据库时可选的字符集和排序规则。
#[tauri::command]
pub async fn db_database_options(s: S<'_>, id: String) -> ApiResult<DatabaseOptions> {
    s.pool.database_options(&id).await
}

/// 序列的选项，修改时先读出来。
#[tauri::command]
pub async fn sequence_load(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    name: String,
) -> ApiResult<SequenceDef> {
    object::sequence(&s.pool, &id, &database, &schema, &name).await
}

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
