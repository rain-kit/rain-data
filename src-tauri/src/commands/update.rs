use tauri::{AppHandle, State};

use crate::app::AppState;
use crate::error::ApiResult;
use crate::update::{self, Route, UpdateInfo};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn update_status(s: S<'_>) -> ApiResult<UpdateInfo> {
    Ok(s.updater.info())
}

/// proxy 为 true 时经设置里的默认代理访问 GitHub，否则直接访问。
#[tauri::command]
pub async fn update_check(app: AppHandle, proxy: Option<bool>) -> ApiResult<UpdateInfo> {
    let route = Route::open(&app, proxy.unwrap_or(false))?;
    update::check_now(&app, &route).await
}

/// 下载并安装，成功后程序会重启，不会正常返回。proxy 的含义同 update_check。
#[tauri::command]
pub async fn update_install(app: AppHandle, proxy: Option<bool>) -> ApiResult<()> {
    let route = Route::open(&app, proxy.unwrap_or(false))?;
    update::install(&app, &route).await
}

#[tauri::command]
pub async fn open_release_page(app: AppHandle) -> ApiResult<()> {
    update::open_release_page(&app)
}
