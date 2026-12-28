use tauri::State;

use crate::app::AppState;
use crate::core::db::{ObjRef, ObjectKind};
use crate::core::schema::RoutineDef;
use crate::error::ApiResult;
use crate::service::routine::{self, CallReq, RoutineReq, SaveResult};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn routine_load(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    obj: ObjRef,
) -> ApiResult<RoutineDef> {
    routine::load(&s.pool, &id, &database, &schema, &obj).await
}

/// 新建函数、存储过程或事件等的模板，table 是触发器所属的表。
#[tauri::command]
pub async fn routine_template(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    kind: ObjectKind,
    table: Option<String>,
) -> ApiResult<String> {
    routine::template(
        s.pool.conn(&id)?.kind,
        &database,
        &schema,
        kind,
        table.as_deref().unwrap_or_default(),
    )
}

#[tauri::command]
pub async fn routine_save(s: S<'_>, id: String, req: RoutineReq) -> ApiResult<SaveResult> {
    routine::save(&s.pool, &id, &req).await
}

/// 填好参数的调用语句。
#[tauri::command]
pub async fn routine_call(s: S<'_>, id: String, req: CallReq) -> ApiResult<String> {
    routine::call_sql(s.pool.conn(&id)?.kind, &req)
}
