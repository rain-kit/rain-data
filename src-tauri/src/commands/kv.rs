//! Redis：键的浏览和编辑、命令行标签。键和值用 `Bytes` 传，不是 UTF-8 时为 `{ hex }`。

use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::file::pick_save;
use crate::app::AppState;
use crate::core::redis::{
    Blob, Bytes, FieldValue, KeyInfo, KvOp, Members, NewValue, PendingEntry, ScanPage, ScoredMember, StreamConsumer,
    StreamEntry, StreamGroup,
    decode::{Codec, Decoded},
    docs::CommandDoc,
    server::{AclEdit, Metrics},
};
use crate::core::sql::dml::MAX_FILE_BYTES;
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::service::kv::{
    AclUsers, AnalyzeProgress, AnalyzeReq, AnalyzeResult, BatchProgress, BatchReq, BatchResult, CmdRange, ExecResult, KvDb, KvPool, MemberRef, ScanReq, WatchEvent, ZsetQuery,
    split_commands,
};
use crate::util::write_file_atomic;

type S<'a> = State<'a, AppState>;

/// 各数据库的键数。
#[tauri::command]
pub async fn kv_keyspace(s: S<'_>, id: String) -> ApiResult<Vec<KvDb>> {
    s.pool.kv().keyspace(&id).await
}

#[tauri::command]
pub async fn kv_scan(s: S<'_>, id: String, db: u32, req: ScanReq) -> ApiResult<ScanPage> {
    s.pool.kv().scan(&id, db, req).await
}

#[tauri::command]
pub async fn kv_key_info(s: S<'_>, id: String, db: u32, key: Bytes) -> ApiResult<KeyInfo> {
    s.pool.kv().key_info(&id, db, &key).await
}

/// 字符串值的开头部分。
#[tauri::command]
pub async fn kv_string(s: S<'_>, id: String, db: u32, key: Bytes) -> ApiResult<Blob> {
    s.pool.kv().string(&id, db, &key).await
}

#[tauri::command]
pub async fn kv_hash(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    cursor: String,
    pattern: String,
    count: u32,
) -> ApiResult<Members<FieldValue>> {
    s.pool.kv().hash(&id, db, &key, &cursor, &pattern, count).await
}

#[tauri::command]
pub async fn kv_list(s: S<'_>, id: String, db: u32, key: Bytes, start: i64, stop: i64) -> ApiResult<Vec<Blob>> {
    s.pool.kv().list(&id, db, &key, start, stop).await
}

#[tauri::command]
pub async fn kv_set(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    cursor: String,
    pattern: String,
    count: u32,
) -> ApiResult<Members<Bytes>> {
    s.pool.kv().set(&id, db, &key, &cursor, &pattern, count).await
}

#[tauri::command]
pub async fn kv_zset(s: S<'_>, id: String, db: u32, key: Bytes, query: ZsetQuery) -> ApiResult<Members<ScoredMember>> {
    s.pool.kv().zset(&id, db, &key, &query).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn kv_stream(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    start: String,
    end: String,
    rev: bool,
    count: u32,
) -> ApiResult<Vec<StreamEntry>> {
    s.pool.kv().stream(&id, db, &key, &start, &end, rev, count).await
}

#[tauri::command]
pub async fn kv_stream_groups(s: S<'_>, id: String, db: u32, key: Bytes) -> ApiResult<Vec<StreamGroup>> {
    s.pool.kv().stream_groups(&id, db, &key).await
}

#[tauri::command]
pub async fn kv_stream_consumers(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    group: String,
) -> ApiResult<Vec<StreamConsumer>> {
    s.pool.kv().stream_consumers(&id, db, &key, &group).await
}

#[tauri::command]
pub async fn kv_stream_pending(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    group: String,
    count: u32,
) -> ApiResult<Vec<PendingEntry>> {
    s.pool.kv().stream_pending(&id, db, &key, &group, count).await
}

/// 修剪 stream，返回删掉的条目数。minid 为假时按 MAXLEN 保留最新的 threshold 条。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn kv_stream_trim(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    minid: bool,
    threshold: String,
    approx: bool,
) -> ApiResult<u64> {
    s.pool.kv().stream_trim(&id, db, &key, minid, &threshold, approx).await
}

/// 值的完整内容（编辑只读取了开头部分的值时用）。
#[tauri::command]
pub async fn kv_member_value(s: S<'_>, id: String, db: u32, key: Bytes, member: MemberRef) -> ApiResult<Bytes> {
    s.pool.kv().member_value(&id, db, &key, &member).await
}

#[tauri::command]
pub async fn kv_delete(s: S<'_>, id: String, db: u32, keys: Vec<Bytes>) -> ApiResult<u64> {
    s.pool.kv().delete(&id, db, &keys).await
}

#[tauri::command]
pub async fn kv_rename(s: S<'_>, id: String, db: u32, key: Bytes, to: Bytes, overwrite: bool) -> ApiResult<()> {
    s.pool.kv().rename(&id, db, &key, &to, overwrite).await
}

/// 复制键，to_db 可以是当前数据库。目标已存在且 replace 为假时报 KV_KEY_EXISTS。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn kv_copy(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    to_db: u32,
    to: Bytes,
    replace: bool,
) -> ApiResult<()> {
    s.pool.kv().copy(&id, db, &key, to_db, &to, replace).await
}

/// 把键移动到其他数据库。
#[tauri::command]
pub async fn kv_move(s: S<'_>, id: String, db: u32, key: Bytes, to_db: u32) -> ApiResult<()> {
    s.pool.kv().move_key(&id, db, &key, to_db).await
}

/// 设置过期时间（毫秒），ttl 为 None 时移除过期时间。
#[tauri::command]
pub async fn kv_expire(s: S<'_>, id: String, db: u32, key: Bytes, ttl: Option<i64>) -> ApiResult<()> {
    s.pool.kv().expire(&id, db, &key, ttl).await
}

#[tauri::command]
pub async fn kv_create(
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    value: NewValue,
    ttl: Option<i64>,
) -> ApiResult<()> {
    s.pool.kv().create(&id, db, &key, &value, ttl).await
}

#[tauri::command]
pub async fn kv_apply(s: S<'_>, id: String, db: u32, key: Bytes, ops: Vec<KvOp>) -> ApiResult<()> {
    s.pool.kv().apply(&id, db, &key, &ops).await
}

/// 提交这些修改时会执行的命令，每条一行。
#[tauri::command]
pub async fn kv_preview(s: S<'_>, id: String, db: u32, key: Bytes, ops: Vec<KvOp>) -> ApiResult<Vec<String>> {
    s.pool.kv().preview(&id, db, &key, &ops).await
}

/// 按模式批量统计、删除键或设置过期时间。进度经 channel 推送，用 task_cancel 停止。
#[tauri::command]
pub async fn kv_batch(
    s: S<'_>,
    task: String,
    id: String,
    db: u32,
    req: BatchReq,
    channel: Channel<BatchProgress>,
) -> ApiResult<BatchResult> {
    let guard = s.tasks.start(&task)?;
    s.pool.kv().batch(&id, db, &req, &guard.ctl, &channel).await
}

/// 大键分析，task 用 `task_cancel` 停止。
#[tauri::command]
pub async fn kv_analyze(
    s: S<'_>,
    task: String,
    id: String,
    db: u32,
    req: AnalyzeReq,
    channel: Channel<AnalyzeProgress>,
) -> ApiResult<AnalyzeResult> {
    let guard = s.tasks.start(&task)?;
    s.pool.kv().analyze(&id, db, &req, &guard.ctl, &channel).await
}

/// 清空数据库，db 为空时清空全部数据库。
#[tauri::command]
pub async fn kv_flush(s: S<'_>, id: String, db: Option<u32>) -> ApiResult<()> {
    s.pool.kv().flush(&id, db).await
}

/// 把值的完整内容保存到文件，返回保存的路径，取消时返回 None。
#[tauri::command]
pub async fn kv_value_save(
    app: AppHandle,
    s: S<'_>,
    id: String,
    db: u32,
    key: Bytes,
    member: MemberRef,
    name: String,
) -> ApiResult<Option<String>> {
    let bytes = s.pool.kv().member_value(&id, db, &key, &member).await?;
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["保存到文件", "儲存到檔案", "Save to file"]));
    let Some(path) = pick_save(dlg, &name).await else {
        return Ok(None);
    };
    write_file_atomic(&path, bytes.as_slice()).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(path.display().to_string()))
}

/// 用文件内容替换字符串的值（保留过期时间）。
#[tauri::command]
pub async fn kv_string_load(s: S<'_>, id: String, db: u32, key: Bytes, path: String) -> ApiResult<()> {
    let len = std::fs::metadata(&path).map_err(|e| error::FILE_IO.cause(e))?.len();
    if len > MAX_FILE_BYTES {
        return Err(error::EDIT_FILE_TOO_LARGE.err());
    }
    let value = std::fs::read(&path).map_err(|e| error::FILE_IO.cause(e))?;
    s.pool
        .kv()
        .apply(&id, db, &key, &[KvOp::Set { value: Bytes(value) }])
        .await
}

/// 拆分命令行，返回每条命令的 UTF-16 范围、是否危险、是否写入。
#[tauri::command]
pub fn kv_split(text: String) -> Vec<CmdRange> {
    split_commands(&text)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KvTabInfo {
    id: String,
    db: u32,
}

/// 新建命令行标签，db 为空时用连接的默认数据库。
#[tauri::command]
pub async fn kv_tab_open(s: S<'_>, conn_id: String, db: Option<u32>) -> ApiResult<KvTabInfo> {
    let (id, db) = s.pool.kv().tab_open(&conn_id, db).await?;
    Ok(KvTabInfo { id, db })
}

#[tauri::command]
pub async fn kv_tab_use(s: S<'_>, id: String, db: u32) -> ApiResult<()> {
    s.pool.kv().tab_use(&id, db).await
}

#[tauri::command]
pub async fn kv_tab_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.pool.kv().tab_close(&id);
    Ok(())
}

/// 在命令行标签上执行一条命令。
#[tauri::command]
pub async fn kv_exec(s: S<'_>, id: String, text: String) -> ApiResult<ExecResult> {
    s.pool.kv().exec(&id, &text).await
}

/// 在命令行标签上执行 Lua 脚本。
#[tauri::command]
pub async fn kv_eval(s: S<'_>, id: String, script: String, keys: Vec<Bytes>, args: Vec<Bytes>) -> ApiResult<ExecResult> {
    s.pool.kv().eval(&id, &script, &keys, &args).await
}

/// 解码值：解压、MessagePack、Protobuf。
#[tauri::command]
pub async fn kv_decode(data: Bytes, codec: Codec) -> ApiResult<Decoded> {
    KvPool::decode(data, codec).await
}

/// 补全用的命令说明。
#[tauri::command]
pub async fn kv_command_docs(s: S<'_>, id: String) -> ApiResult<Vec<CommandDoc>> {
    s.pool.kv().command_docs(&id).await
}

/// 命令行标签是否在事务中，执行中时返回 null。
#[tauri::command]
pub async fn kv_tab_multi(s: S<'_>, id: String) -> ApiResult<Option<bool>> {
    s.pool.kv().tab_multi(&id)
}

#[tauri::command]
pub async fn kv_cancel(s: S<'_>, id: String) -> ApiResult<()> {
    s.pool.kv().cancel(&id).await
}

/// 发布消息，返回收到的客户端数。
#[tauri::command]
pub async fn kv_publish(s: S<'_>, id: String, channel: Bytes, message: Bytes) -> ApiResult<u64> {
    s.pool.kv().publish(&id, &channel, &message).await
}

/// 监控面板的一次采样。
#[tauri::command]
pub async fn kv_metrics(s: S<'_>, id: String) -> ApiResult<Metrics> {
    s.pool.kv().metrics(&id).await
}

/// ACL 用户（Redis 6 以上）。
#[tauri::command]
pub async fn kv_acl_users(s: S<'_>, id: String) -> ApiResult<AclUsers> {
    s.pool.kv().acl_users(&id).await
}

/// 保存 ACL 用户时要执行的命令（新密码显示成星号）。
#[tauri::command]
pub fn kv_acl_preview(s: S<'_>, id: String, original: String, user: AclEdit) -> ApiResult<Vec<String>> {
    s.pool.kv().acl_preview(&id, &original, &user)
}

/// 新建或修改 ACL 用户；original 是改名前的名称，新建时为空。
#[tauri::command]
pub async fn kv_acl_save(s: S<'_>, id: String, original: String, user: AclEdit, persist: bool) -> ApiResult<()> {
    s.pool.kv().acl_save(&id, &original, &user, persist).await
}

#[tauri::command]
pub async fn kv_acl_drop(s: S<'_>, id: String, name: String, persist: bool) -> ApiResult<()> {
    s.pool.kv().acl_drop(&id, &name, persist).await
}

/// 有订阅者的频道和订阅数。
#[tauri::command]
pub async fn kv_channels(s: S<'_>, id: String, pattern: String) -> ApiResult<Vec<(Bytes, u64)>> {
    s.pool.kv().channels(&id, &pattern).await
}

/// 开始订阅，返回订阅的 ID；消息经 channel 推送。
#[tauri::command]
pub async fn kv_subscribe(
    s: S<'_>,
    id: String,
    channels: Vec<Bytes>,
    patterns: Vec<Bytes>,
    channel: Channel<WatchEvent>,
) -> ApiResult<String> {
    s.pool.kv().subscribe(&id, &channels, &patterns, channel).await
}

/// 增加（add 为真）或取消订阅的频道和模式。
#[tauri::command]
pub async fn kv_watch_update(s: S<'_>, watch: String, channels: Vec<Bytes>, patterns: Vec<Bytes>, add: bool) -> ApiResult<()> {
    s.pool.kv().watch_update(&watch, &channels, &patterns, add).await
}

/// 开始 MONITOR，返回 ID；执行的命令经 channel 推送。
#[tauri::command]
pub async fn kv_monitor(s: S<'_>, id: String, channel: Channel<WatchEvent>) -> ApiResult<String> {
    s.pool.kv().monitor(&id, channel).await
}

/// 结束订阅或 MONITOR。
#[tauri::command]
pub fn kv_watch_stop(s: S<'_>, watch: String) {
    s.pool.kv().watch_stop(&watch);
}
