use tauri::State;

use crate::app::AppState;
use crate::core::schema::{UserDef, UserInfo, UserItem};
use crate::error::ApiResult;
use crate::service::object::RunResult;
use crate::service::user::{self, DropPlan, DropReq, UserReq};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn user_info(s: S<'_>, id: String) -> ApiResult<UserInfo> {
    user::info(&s.pool, &id).await
}

#[tauri::command]
pub async fn user_list(s: S<'_>, id: String) -> ApiResult<Vec<UserItem>> {
    user::list(&s.pool, &id).await
}

#[tauri::command]
pub async fn user_load(
    s: S<'_>,
    id: String,
    database: String,
    name: String,
    host: String,
) -> ApiResult<UserDef> {
    user::load(&s.pool, &id, &database, &name, &host).await
}

/// 导出成 SQL。
#[tauri::command]
pub async fn user_script(
    s: S<'_>,
    id: String,
    database: String,
    name: String,
    host: String,
) -> ApiResult<Vec<String>> {
    user::script(&s.pool, &id, &database, &name, &host).await
}

/// 保存前预览要执行的语句，密码显示成星号。
#[tauri::command]
pub async fn user_sql(s: S<'_>, id: String, req: UserReq) -> ApiResult<Vec<String>> {
    user::statements(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn user_save(s: S<'_>, id: String, req: UserReq) -> ApiResult<RunResult> {
    user::save(&s.pool, &id, &req).await
}

/// 删除前预览：PostgreSQL 在哪些库里处理角色拥有的对象，以及要执行的语句。
#[tauri::command]
pub async fn user_drop_sql(s: S<'_>, id: String, req: DropReq) -> ApiResult<DropPlan> {
    user::drop_plan(&s.pool, &id, &req).await
}

#[tauri::command]
pub async fn user_drop(s: S<'_>, id: String, req: DropReq) -> ApiResult<()> {
    user::drop(&s.pool, &id, &req).await
}
