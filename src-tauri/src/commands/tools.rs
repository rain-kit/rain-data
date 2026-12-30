use tauri::State;

use crate::app::AppState;
use crate::error::ApiResult;
use crate::service::http::{HttpReq, HttpResult};
use crate::service::ws::{WsConnectReq, WsConnectResult, WsSendReq};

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

/// 工具窗口建立 WebSocket。同时只能有一条，新的连接会先断开上一次。
#[tauri::command]
pub async fn ws_connect(s: S<'_>, req: WsConnectReq) -> ApiResult<WsConnectResult> {
    s.ws.connect(req).await
}

#[tauri::command]
pub fn ws_send(s: S<'_>, req: WsSendReq) -> ApiResult<()> {
    s.ws.send(req)
}

#[tauri::command]
pub async fn ws_disconnect(s: S<'_>) -> ApiResult<()> {
    s.ws.disconnect().await;
    Ok(())
}
