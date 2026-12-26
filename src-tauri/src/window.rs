use std::sync::atomic::{AtomicBool, Ordering};

use tauri::utils::config::WindowConfig;
use tauri::window::Color;
use tauri::{AppHandle, Manager, Theme, WebviewUrl, WebviewWindowBuilder};
use tracing::error;

use crate::app::AppState;
use crate::config::APP_NAME;

pub const MAIN: &str = "main";

static CREATING: AtomicBool = AtomicBool::new(false);

pub fn native_theme(theme: &str) -> Option<Theme> {
    match theme {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

fn is_dark(app: &AppHandle, theme: Option<Theme>) -> bool {
    match theme {
        Some(t) => t == Theme::Dark,
        None => app
            .get_webview_window(MAIN)
            .and_then(|w| w.theme().ok())
            .map(|t| t == Theme::Dark)
            .unwrap_or_else(system_dark),
    }
}

#[cfg(windows)]
fn system_dark() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    // 读取 AppsUseLightTheme，为 0 表示深色。只在创建窗口时调用一次，用来设置背景色避免白屏闪烁。
    Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .creation_flags(0x0800_0000)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("0x0"))
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn system_dark() -> bool {
    false
}

/// 显示主窗口，窗口还不存在时创建。
pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    if CREATING.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Err(e) = create_main(app) {
        error!(err = %e, "创建主窗口失败");
    }
    CREATING.store(false, Ordering::SeqCst);
}

fn create_main(app: &AppHandle) -> tauri::Result<()> {
    let theme = native_theme(&app.state::<AppState>().config.lock().unwrap().ui.theme);
    let bg = if is_dark(app, theme) {
        Color(0x0f, 0x11, 0x15, 0xff)
    } else {
        Color(0xf6, 0xf7, 0xf9, 0xff)
    };

    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut cfg = WindowConfig {
        label: MAIN.into(),
        url: WebviewUrl::App("index.html".into()),
        title: APP_NAME.into(),
        width: 1360.0,
        height: 840.0,
        min_width: Some(960.0),
        min_height: Some(600.0),
        center: true,
        theme,
        background_color: Some(bg),
        ..Default::default()
    };
    #[cfg(windows)]
    {
        cfg.decorations = false;
        cfg.shadow = true;
    }
    #[cfg(target_os = "macos")]
    {
        // 走 WindowConfig 同时给窗口层（tao）和 WebView 层（wry）写入红绿灯偏移；
        // 直接调 WebviewWindowBuilder::traffic_light_position 只写 wry，首次渲染与退出全屏时容易落回系统默认高度。
        cfg.title_bar_style = tauri::TitleBarStyle::Overlay;
        cfg.hidden_title = true;
        cfg.traffic_light_position =
            Some(tauri::utils::config::LogicalPosition { x: 15.0, y: 20.0 });
    }

    let w = WebviewWindowBuilder::from_config(app, &cfg)?.build()?;
    #[cfg(target_os = "macos")]
    let _ = w.set_title(APP_NAME);
    let _ = w.set_focus();
    Ok(())
}

/// 设置页修改主题后同步原生窗口主题（影响 macOS 标题栏和滚动条等）。
pub fn apply_theme(app: &AppHandle, theme: &str) {
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.set_theme(native_theme(theme));
    }
}
