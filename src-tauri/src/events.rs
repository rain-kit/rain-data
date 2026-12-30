/// 推送给前端的事件名，前端在 src/lib/api.ts 中订阅。
/// 连接列表变化（新增、修改、删除、排序），前端收到后重新拉取列表。
pub const CONN_CHANGED: &str = "conn:changed";
/// 设置里的 SSH 配置变化（新增、修改、删除、导入），前端收到后重新拉取列表。
pub const SSH_CHANGED: &str = "ssh:changed";
/// 密钥管理的密钥变化（导入、改名、删除），前端收到后重新拉取列表。
pub const KEYS_CHANGED: &str = "keys:changed";
/// 设置在设置页以外被修改（导入文件里带的设置），前端收到后重新读取设置。
pub const SETTINGS_CHANGED: &str = "settings:changed";
/// 检查更新的结果，载荷为 UpdateInfo。
pub const UPDATE: &str = "update:status";
/// 下载更新的进度，载荷为 { downloaded, total }。
pub const UPDATE_PROGRESS: &str = "update:progress";
/// 连接到未知的 SSH 主机，请用户确认指纹，载荷为 HostKeyPrompt。
pub const HOST_KEY: &str = "hostkey:prompt";
/// 指纹确认结束（已回答、超时或取消），载荷为请求 ID，前端关掉对应的弹窗。
pub const HOST_KEY_DONE: &str = "hostkey:done";
/// 在 macOS 菜单栏的数据管理里选了一项，载荷为页面名（transfer、structureSync、dataSync、runs）。
pub const DATA_MANAGE: &str = "menu:data";
/// 工具窗口的 WebSocket 收到消息、关闭或出错，载荷为 WsEvent。
pub const WS_MESSAGE: &str = "ws:message";

/// 业务层通过它通知界面，测试中可以替换成记录或空实现。
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &str, payload: serde_json::Value);
    /// 需要用户处理时把主窗口显示出来。
    fn show_main_window(&self) {}
}

pub struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: &str, _payload: serde_json::Value) {}
}
