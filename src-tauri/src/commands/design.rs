use tauri::State;

use crate::app::AppState;
use crate::core::schema::{DesignInfo, TableDef, ViewDef};
use crate::error::ApiResult;
use crate::service::design::{self, DesignReq};
use crate::service::object::RunResult;
use crate::service::view::{self, ViewReq};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn design_load(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    table: String,
) -> ApiResult<TableDef> {
    design::load(&s.pool, &id, &database, &schema, &table).await
}

#[tauri::command]
pub async fn design_info(s: S<'_>, id: String, database: String) -> ApiResult<DesignInfo> {
    design::info(&s.pool, &id, &database).await
}

/// 保存前预览要执行的语句。
#[tauri::command]
pub async fn design_sql(s: S<'_>, id: String, req: DesignReq) -> ApiResult<Vec<String>> {
    design::statements(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn design_save(s: S<'_>, id: String, req: DesignReq) -> ApiResult<RunResult> {
    design::save(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn view_load(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    name: String,
) -> ApiResult<ViewDef> {
    view::load(&s.pool, &id, &database, &schema, &name).await
}

/// 保存视图前预览要执行的语句。
#[tauri::command]
pub async fn view_sql(s: S<'_>, id: String, req: ViewReq) -> ApiResult<Vec<String>> {
    view::statements(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn view_save(s: S<'_>, id: String, req: ViewReq) -> ApiResult<RunResult> {
    view::save(&s.pool, &id, &req).await
}
