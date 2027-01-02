use tauri::State;

use crate::app::AppState;
use crate::core::crypto::{self, AesReq, RsaReq, RsaResult};
use crate::error::{self, ApiResult};
use crate::i18n::Msg;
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

/// 内容很长或 RSA 密钥很大时要算一会，不占用异步线程。
async fn compute<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Msg> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))?
        .map_err(|m| error::CRYPTO_FAILED.msg(m))
}

#[tauri::command]
pub async fn crypto_aes(req: AesReq) -> ApiResult<String> {
    compute(move || crypto::aes(&req)).await
}

#[tauri::command]
pub async fn crypto_rsa(req: RsaReq) -> ApiResult<RsaResult> {
    compute(move || crypto::rsa(&req)).await
}
