use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::conn::choose;
use crate::app::AppState;
use crate::error::ApiResult;
use crate::i18n::pick;
use crate::model::{KeyImportReq, SshKey};
use crate::service::keys::read_key_file;

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn key_list(s: S<'_>) -> ApiResult<Vec<SshKey>> {
    s.conns.ssh().keys().list()
}

/// 导入粘贴或从文件读出的私钥，已经导入过同一个私钥时报错。
#[tauri::command]
pub async fn key_import(s: S<'_>, req: KeyImportReq) -> ApiResult<SshKey> {
    s.conns.ssh().keys().import(req)
}

#[tauri::command]
pub async fn key_rename(s: S<'_>, id: String, name: String) -> ApiResult<SshKey> {
    s.conns.ssh().keys().rename(&id, &name)
}

/// 还有 SSH 配置在用时拒绝删除。
#[tauri::command]
pub async fn key_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.ssh().delete_key(&id)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyFileContent {
    /// 不含扩展名的文件名，用作默认的密钥名称。
    name: String,
    content: String,
}

/// 选择私钥文件并读出内容，导入前在界面上显示；默认打开 ~/.ssh，取消时返回 None。
#[tauri::command]
pub async fn key_read_file(app: AppHandle) -> ApiResult<Option<KeyFileContent>> {
    let mut dlg = app.dialog().file().set_title(pick([
        "选择私钥文件",
        "選擇私鑰檔案",
        "Choose a private key file",
    ]));
    if let Some(home) = dirs::home_dir() {
        let ssh = home.join(".ssh");
        dlg = dlg.set_directory(if ssh.is_dir() { ssh } else { home });
    }
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    let content = read_key_file(&path)?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(Some(KeyFileContent { name, content }))
}
