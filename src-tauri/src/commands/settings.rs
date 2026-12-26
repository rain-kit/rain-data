use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_opener::OpenerExt;
use tracing::{info, warn};

use crate::app::AppState;
use crate::config::{self, AppConfig, DataConfig, EditorConfig, Keymap, ProxySettings};
use crate::error::{self, ApiResult};
use crate::service::connfile::Settings;
use crate::service::fonts::{self, FontFamily};
use crate::service::proxy;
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
    proxy: ProxyView,
    version: String,
}

/// 设置里的默认代理，不含密码。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyView {
    #[serde(flatten)]
    config: ProxySettings,
    has_password: bool,
}

/// 保存或测试默认代理：密码留空表示使用已保存的，clear_password 为 true 时删除已保存的密码。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyInput {
    #[serde(flatten)]
    config: ProxySettings,
    #[serde(default)]
    password: String,
    #[serde(default)]
    clear_password: bool,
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
        proxy: ProxyView {
            config: cfg.proxy,
            has_password: s.conns.proxy().has_password(),
        },
        version: app.package_info().version.to_string(),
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
    if let Err(e) = crate::menu::apply(&app) {
        warn!(err = %e, "更新菜单失败");
    }
    info!(theme = %cfg.ui.theme, language = %cfg.ui.language, "设置已保存");
    *s.config.lock().unwrap() = cfg;
    Ok(settings_view(&app, &s))
}

/// 保存默认代理。已经打开的会话不受影响，之后新建的会话使用新设置。
#[tauri::command]
pub async fn proxy_save(app: AppHandle, s: S<'_>, input: ProxyInput) -> ApiResult<SettingsView> {
    let mut cfg: AppConfig = s.config.lock().unwrap().clone();
    let mut p = input.config;
    p.host = p.host.trim().to_string();
    p.user = p.user.trim().to_string();
    p.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    proxy::check_password(&input.password)?;
    cfg.proxy = p;
    let svc = s.conns.proxy();
    svc.store_password(&input.password, input.clear_password)?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;
    svc.set_config(cfg.proxy.clone());
    info!(kind = %cfg.proxy.kind, host = %cfg.proxy.host, port = cfg.proxy.port, "代理设置已保存");
    *s.config.lock().unwrap() = cfg;
    Ok(settings_view(&app, &s))
}

/// 用表单里的内容（密码留空时用已保存的）经代理连接 github.com:443，返回耗时（毫秒）。
#[tauri::command]
pub async fn proxy_test(s: S<'_>, input: ProxyInput) -> ApiResult<u64> {
    let mut cfg = input.config;
    cfg.host = cfg.host.trim().to_string();
    cfg.user = cfg.user.trim().to_string();
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    let svc = s.conns.proxy();
    let pass = if input.password.is_empty() && !input.clear_password {
        svc.password()?
    } else {
        input.password
    };
    let p = proxy::build(&cfg, pass).ok_or_else(|| {
        error::PARAM_INVALID.msg(msg!("err.config.proxyDisabled", "请先选择代理类型"))
    })?;
    proxy::test(&p).await
}

/// 保存导入文件里带的设置（含默认代理和它的密码），并通知前端重新读取设置。
pub(super) fn import_settings(
    app: &AppHandle,
    s: &AppState,
    mut settings: Settings,
) -> ApiResult<()> {
    let old: AppConfig = s.config.lock().unwrap().clone();
    let mut cfg = old.clone();
    let proxy_password = settings
        .proxy
        .is_some()
        .then(|| std::mem::take(&mut settings.proxy_password));
    settings.apply(&mut cfg);
    if let Some(pass) = &proxy_password {
        s.conns.proxy().store_password(pass, true)?;
    }
    if cfg == old {
        if proxy_password.is_some() {
            let _ = app.emit(events::SETTINGS_CHANGED, ());
        }
        return Ok(());
    }
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;
    s.conns.proxy().set_config(cfg.proxy.clone());
    window::apply_theme(app, &cfg.ui.theme);
    i18n::set(&cfg.ui.language);
    if let Err(e) = crate::menu::apply(app) {
        warn!(err = %e, "更新菜单失败");
    }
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
