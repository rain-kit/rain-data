//! macOS 屏幕顶部菜单。
//!
//! 系统默认菜单里只去掉 File、View、Help，其余（应用、编辑、窗口）按应用当前语言显示。
//! 文案走 [`crate::i18n::pick`]，和文件对话框一致，不走前端翻译。

use tauri::AppHandle;

/// 按当前语言重建菜单栏。非 macOS 没有这块菜单。
pub fn apply(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    app.set_menu(build(app)?)?;
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn build(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{AboutMetadata, Menu, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID};

    use crate::i18n::pick;

    let name = app.package_info().name.clone();
    let config = app.config();
    let about = AboutMetadata {
        name: Some(name.clone()),
        version: Some(app.package_info().version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config.bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };

    let about_label = named(&name, "关于", "關於", "About");
    let hide_label = named(&name, "隐藏", "隱藏", "Hide");
    let quit_label = named(&name, "退出", "結束", "Quit");

    // 第一项在 macOS 上显示为应用菜单，标题会被系统换成应用名。
    let app_menu = Submenu::with_items(
        app,
        &name,
        true,
        &[
            &PredefinedMenuItem::about(app, Some(&about_label), Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, Some(pick(["服务", "服務", "Services"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, Some(&hide_label))?,
            &PredefinedMenuItem::hide_others(
                app,
                Some(pick(["隐藏其他", "隱藏其他", "Hide Others"])),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, Some(&quit_label))?,
        ],
    )?;

    let edit = Submenu::with_items(
        app,
        pick(["编辑", "編輯", "Edit"]),
        true,
        &[
            &PredefinedMenuItem::undo(app, Some(pick(["撤销", "還原", "Undo"])))?,
            &PredefinedMenuItem::redo(app, Some(pick(["重做", "重做", "Redo"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, Some(pick(["剪切", "剪下", "Cut"])))?,
            &PredefinedMenuItem::copy(app, Some(pick(["拷贝", "拷貝", "Copy"])))?,
            &PredefinedMenuItem::paste(app, Some(pick(["粘贴", "貼上", "Paste"])))?,
            &PredefinedMenuItem::select_all(app, Some(pick(["全选", "全選", "Select All"])))?,
        ],
    )?;

    // 固定 id，Tauri 才会把它登记成窗口菜单，系统才能在里面列出打开的窗口。
    let window = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        pick(["窗口", "視窗", "Window"]),
        true,
        &[
            &PredefinedMenuItem::minimize(app, Some(pick(["最小化", "最小化", "Minimize"])))?,
            &PredefinedMenuItem::maximize(app, Some(pick(["缩放", "縮放", "Zoom"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(
                app,
                Some(pick(["关闭窗口", "關閉視窗", "Close Window"])),
            )?,
        ],
    )?;

    Menu::with_items(app, &[&app_menu, &edit, &window])
}

#[cfg(target_os = "macos")]
fn named(name: &str, zh: &'static str, tw: &'static str, en: &'static str) -> String {
    format!("{} {name}", crate::i18n::pick([zh, tw, en]))
}
