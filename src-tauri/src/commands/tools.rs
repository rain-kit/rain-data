use tauri::State;

use crate::app::AppState;
use crate::error::ApiResult;
use crate::service::http::{HttpReq, HttpResult};

type S<'a> = State<'a, AppState>;

/// 工具窗口发出的 HTTP 请求。同时只能有一次，新的请求会停掉上一次。
#[tauri::command]
pub async fn http_request(s: S<'_>, req: HttpReq) -> ApiResult<HttpResult> {
    s.http.send(req).await
}

#[tauri::command]
pub async fn http_cancel(s: S<'_>) -> ApiResult<()> {
    s.http.cancel();
    Ok(())
}
