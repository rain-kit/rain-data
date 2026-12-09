use tauri::State;

use crate::app::AppState;
use crate::error::ApiResult;
use crate::model::SshProfile;
use crate::service::ssh::SshView;

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn ssh_list(s: S<'_>) -> ApiResult<Vec<SshView>> {
    s.conns.ssh().list()
}

/// 新建（ID 为空）或修改 SSH 配置，密码留空表示保持原值。已经打开的连接不受影响，重新打开后使用新的配置。
#[tauri::command]
pub async fn ssh_save(s: S<'_>, profile: SshProfile) -> ApiResult<SshView> {
    s.conns.ssh().save(profile)
}

/// 还有连接在用时拒绝删除。
#[tauri::command]
pub async fn ssh_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.delete_ssh(&id)
}

/// 用表单里的内容（密码留空时用已保存的）登录一次 SSH 服务器，返回耗时（毫秒）。
#[tauri::command]
pub async fn ssh_test(s: S<'_>, profile: SshProfile) -> ApiResult<u64> {
    s.conns.test_ssh(profile).await
}
