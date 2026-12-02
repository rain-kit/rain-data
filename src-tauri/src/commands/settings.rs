use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_opener::OpenerExt;
use tracing::info;

use crate::app::AppState;
use crate::config::{self, AppConfig, DataConfig, EditorConfig, Keymap};
use crate::error::{self, ApiResult};
use crate::service::connfile::Settings;
use crate::service::fonts::{self, FontFamily};
use crate::{events, i18n, window};

type S<'a> = State<'a, AppState>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    theme: String,
    language: String,
    system_language: &'static str,
    editor: EditorConfig,
    data: DataConfig,
    keymap: Keymap,
    version: String,
    data_dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsInput {
    theme: String,
    language: String,
    /// 不传时保持不变。
    #[serde(default)]
    editor: Option<EditorConfig>,
    /// 不传时保持不变。
    #[serde(default)]
    data: Option<DataConfig>,
    /// 不传时保持不变。
    #[serde(default)]
    keymap: Option<Keymap>,
}

fn settings_view(app: &AppHandle, s: &AppState) -> SettingsView {
    let cfg = s.config.lock().unwrap().clone();
    SettingsView {
        theme: cfg.ui.theme,
        language: cfg.ui.language,
        system_language: i18n::system().tag(),
        editor: cfg.editor,
        data: cfg.data,
        keymap: cfg.keymap,
        version: app.package_info().version.to_string(),
        data_dir: s.data_dir.display().to_string(),
    }
}

#[tauri::command]
pub async fn settings_get(app: AppHandle, s: S<'_>) -> ApiResult<SettingsView> {
    Ok(settings_view(&app, &s))
}

#[tauri::command]
pub async fn settings_save(
    app: AppHandle,
    s: S<'_>,
    input: SettingsInput,
) -> ApiResult<SettingsView> {
    let mut cfg: AppConfig = s.config.lock().unwrap().clone();
    cfg.ui.theme = input.theme;
    cfg.ui.language = input.language;
    if let Some(e) = input.editor {
        cfg.editor = e;
    }
    if let Some(d) = input.data {
        cfg.data = d;
    }
    if let Some(k) = input.keymap {
        cfg.keymap = k;
    }
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;

    window::apply_theme(&app, &cfg.ui.theme);
    i18n::set(&cfg.ui.language);
    info!(theme = %cfg.ui.theme, language = %cfg.ui.language, "设置已保存");
    *s.config.lock().unwrap() = cfg;
    Ok(settings_view(&app, &s))
}

/// 保存导入文件里带的设置，并通知前端重新读取设置。
pub(super) fn import_settings(app: &AppHandle, s: &AppState, settings: Settings) -> ApiResult<()> {
    let old: AppConfig = s.config.lock().unwrap().clone();
    let mut cfg = old.clone();
    settings.apply(&mut cfg);
    if cfg == old {
        return Ok(());
    }
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;
    window::apply_theme(app, &cfg.ui.theme);
    i18n::set(&cfg.ui.language);
    *s.config.lock().unwrap() = cfg;
    info!("已导入设置");
    let _ = app.emit(events::SETTINGS_CHANGED, ());
    Ok(())
}

/// 本机安装的字体，按族名排序。
#[tauri::command]
pub async fn font_list() -> ApiResult<Vec<FontFamily>> {
    tokio::task::spawn_blocking(fonts::installed)
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))
}

/// 用系统浏览器打开链接，只接受 http / https。
#[tauri::command]
pub async fn open_url(app: AppHandle, url: String) -> ApiResult<()> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err(error::PARAM_INVALID.err());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| error::OPEN_URL_FAILED.cause(e))
}
