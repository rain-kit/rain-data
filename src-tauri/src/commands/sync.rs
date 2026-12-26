//! 数据传输、结构同步和保存的配置。传输、比较和执行是后台任务，进度经 Channel 推送，用 task_cancel 停止。

use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::file::{open_filters, pick_save};
use crate::app::AppState;
use crate::core::sync::diff::{ObjectSelection, PlanOut, Step};
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::service::data_sync::{self, ExecReq, Op, RowsPage, ScriptPreview, TableProgress};
use crate::service::data_transfer::{
    self, Endpoint, MapReq, TableMap, TransferEvent, TransferReq, TransferResult,
};
use crate::service::profile::{Profile, ProfileGroup, ProfileSlot};
use crate::service::run_log::{RunLog, RunLogInfo};
use crate::service::schema_sync::{
    self, CompareReq, CompareResult, ReadProgress, RunEvent, RunReq, RunResult, SnapshotInfo,
    SnapshotReq,
};
use crate::util::write_file_atomic;

type S<'a> = State<'a, AppState>;

/// 预览表的字段映射：目标类型、是否精确对应，以及转换时会去掉的内容。
#[tauri::command]
pub async fn transfer_map(s: S<'_>, req: MapReq) -> ApiResult<Vec<TableMap>> {
    data_transfer::map(&s.pool, &req).await
}

/// 运行数据传输。task 是前端生成的任务 ID。
#[tauri::command]
pub async fn transfer_run(
    s: S<'_>,
    task: String,
    req: TransferReq,
    channel: Channel<TransferEvent>,
) -> ApiResult<TransferResult> {
    let guard = s.tasks.start(&task)?;
    data_transfer::run(&s.pool, &guard.ctl, &req, channel).await
}

/// 选择目标 SQL 文件的位置，取消时返回 None。
#[tauri::command]
pub async fn transfer_pick_file(app: AppHandle, name: String) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["数据传输", "資料傳輸", "Data transfer"]))
        .add_filter("SQL", &["sql"]);
    Ok(pick_save(dlg, &format!("{name}.sql"))
        .await
        .map(|p| p.display().to_string()))
}

/// 保存运行日志（前端按当前语言生成的文本），返回保存的路径，取消时返回 None。
#[tauri::command]
pub async fn transfer_log_save(
    app: AppHandle,
    name: String,
    content: String,
) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导出日志", "匯出日誌", "Export log"]))
        .add_filter("Log", &["log", "txt"]);
    let Some(path) = pick_save(dlg, &format!("{name}.log")).await else {
        return Ok(None);
    };
    write_file_atomic(&path, content.as_bytes()).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(path.display().to_string()))
}

/// 比较源和目标的结构。
#[tauri::command]
pub async fn schema_compare(
    s: S<'_>,
    task: String,
    req: CompareReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<CompareResult> {
    let guard = s.tasks.start(&task)?;
    schema_sync::compare_stored(&s.schema_syncs, &task, &s.pool, &guard.ctl, &req, channel).await
}

/// 按勾选的对象和表内细项生成同步脚本与预览。
#[tauri::command]
pub async fn schema_plan(
    s: S<'_>,
    id: String,
    selections: Vec<ObjectSelection>,
) -> ApiResult<PlanOut> {
    schema_sync::plan(&s.schema_syncs, &id, &selections)
}

/// 释放结构比较结果缓存。
#[tauri::command]
pub async fn schema_sync_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.schema_syncs.close(&id);
    Ok(())
}

/// 把选中对象的部署语句拼成脚本。
#[tauri::command]
pub async fn schema_script(s: S<'_>, target: Endpoint, steps: Vec<Step>) -> ApiResult<String> {
    schema_sync::script(&s.pool, &target, &steps)
}

/// 在目标上执行部署脚本。
#[tauri::command]
pub async fn schema_sync_run(
    s: S<'_>,
    task: String,
    req: RunReq,
    channel: Channel<RunEvent>,
) -> ApiResult<RunResult> {
    let guard = s.tasks.start(&task)?;
    schema_sync::run(&s.pool, &guard.ctl, &req, channel).await
}

/// 选择结构快照的保存位置，取消时返回 None。
#[tauri::command]
pub async fn schema_snapshot_pick_save(app: AppHandle, name: String) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick([
            "保存结构快照",
            "儲存結構快照",
            "Save schema snapshot",
        ]))
        .add_filter("JSON", &["json"]);
    Ok(pick_save(dlg, &format!("{name}.json"))
        .await
        .map(|p| p.display().to_string()))
}

/// 选择结构快照文件并读取概况，取消时返回 None。
#[tauri::command]
pub async fn schema_snapshot_pick_open(app: AppHandle) -> ApiResult<Option<SnapshotInfo>> {
    let dlg = open_filters(
        app.dialog().file().set_title(pick([
            "打开结构快照",
            "開啟結構快照",
            "Open schema snapshot",
        ])),
        "JSON",
        &["json"],
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_file(move |p| {
        let _ = tx.send(p);
    });
    let Some(path) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    schema_sync::snapshot_info(&path.display().to_string()).map(Some)
}

/// 读取快照文件的概况（载入配置时检查文件）。
#[tauri::command]
pub async fn schema_snapshot_info(path: String) -> ApiResult<SnapshotInfo> {
    schema_sync::snapshot_info(&path)
}

/// 读取结构并保存为快照，停止时返回 None。
#[tauri::command]
pub async fn schema_snapshot_save(
    s: S<'_>,
    task: String,
    req: SnapshotReq,
    channel: Channel<ReadProgress>,
) -> ApiResult<Option<SnapshotInfo>> {
    let guard = s.tasks.start(&task)?;
    schema_sync::snapshot_save(&s.pool, &guard.ctl, &req, channel).await
}

/// 比较配对的表的数据。task 是前端生成的任务 ID，同时作为比较结果的 ID。
#[tauri::command]
pub async fn data_sync_compare(
    s: S<'_>,
    task: String,
    req: data_sync::CompareReq,
    channel: Channel<TableProgress>,
) -> ApiResult<data_sync::CompareResult> {
    let guard = s.tasks.start(&task)?;
    data_sync::compare(&s.data_syncs, &s.pool, &guard.ctl, &task, &req, channel).await
}

/// 一张表某一种差异的明细，按页读取。
#[tauri::command]
pub async fn data_sync_rows(
    s: S<'_>,
    id: String,
    table: usize,
    op: Op,
    offset: u64,
    limit: usize,
) -> ApiResult<RowsPage> {
    data_sync::rows(&s.data_syncs, &id, table, op, offset, limit)
}

/// 预览要执行的语句，太长时只有开头部分。
#[tauri::command]
pub async fn data_sync_script(s: S<'_>, id: String, req: ExecReq) -> ApiResult<ScriptPreview> {
    data_sync::script(&s.data_syncs, &id, &req)
}

/// 选择同步脚本的保存位置，取消时返回 None。
#[tauri::command]
pub async fn data_sync_pick_script(app: AppHandle, name: String) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["保存同步脚本", "儲存同步指令碼", "Save sync script"]))
        .add_filter("SQL", &["sql"]);
    Ok(pick_save(dlg, &format!("{name}.sql"))
        .await
        .map(|p| p.display().to_string()))
}

#[tauri::command]
pub async fn data_sync_script_save(
    s: S<'_>,
    id: String,
    req: ExecReq,
    path: String,
) -> ApiResult<()> {
    data_sync::script_save(&s.data_syncs, &id, &req, std::path::Path::new(&path))
}

/// 在目标上执行勾选的差异。task 是这次执行的任务 ID，id 是比较结果的 ID。
#[tauri::command]
pub async fn data_sync_run(
    s: S<'_>,
    task: String,
    id: String,
    req: ExecReq,
    channel: Channel<data_sync::RunEvent>,
) -> ApiResult<data_sync::RunResult> {
    let guard = s.tasks.start(&task)?;
    data_sync::run(&s.data_syncs, &s.pool, &guard.ctl, &id, &req, channel).await
}

/// 释放比较结果和它的临时文件。
#[tauri::command]
pub async fn data_sync_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.data_syncs.close(&id);
    Ok(())
}

/// 某一种的全部配置，按拖动排好的顺序。
#[tauri::command]
pub async fn profile_list(s: S<'_>, kind: String) -> ApiResult<Vec<Profile>> {
    s.profiles.list(&kind)
}

/// 按 items 的先后调整配置的顺序，并放进各自的分组。
#[tauri::command]
pub async fn profile_reorder(s: S<'_>, items: Vec<ProfileSlot>) -> ApiResult<()> {
    s.profiles.reorder(&items)
}

/// 某一种配置的分组（kind 为空时全部），按排好的顺序。
#[tauri::command]
pub async fn profile_groups(s: S<'_>, kind: String) -> ApiResult<Vec<ProfileGroup>> {
    s.profiles.groups(&kind)
}

/// 新建（ID 为空）或重命名分组。
#[tauri::command]
pub async fn profile_group_save(s: S<'_>, group: ProfileGroup) -> ApiResult<ProfileGroup> {
    s.profiles.save_group(group)
}

/// 删除分组，里面的配置改为不分组。
#[tauri::command]
pub async fn profile_group_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.profiles.delete_group(&id)
}

/// 按 ids 的先后调整分组的顺序。
#[tauri::command]
pub async fn profile_group_reorder(s: S<'_>, ids: Vec<String>) -> ApiResult<()> {
    s.profiles.reorder_groups(&ids)
}

/// 保存配置，ID 为空时新建；返回保存后的配置。
#[tauri::command]
pub async fn profile_save(s: S<'_>, profile: Profile) -> ApiResult<Profile> {
    s.profiles.save(profile)
}

#[tauri::command]
pub async fn profile_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.profiles.delete(&id)
}

/// 运行记录，最近的在前，不含日志正文。
#[tauri::command]
pub async fn run_log_list(s: S<'_>) -> ApiResult<Vec<RunLogInfo>> {
    s.run_logs.list()
}

/// 一条运行记录，包含日志正文。
#[tauri::command]
pub async fn run_log_get(s: S<'_>, id: String) -> ApiResult<RunLog> {
    s.run_logs.get(&id)
}

/// 追加一条运行记录，只保留最近 100 条。
#[tauri::command]
pub async fn run_log_add(s: S<'_>, record: RunLog) -> ApiResult<RunLog> {
    s.run_logs.add(record)
}

#[tauri::command]
pub async fn run_log_clear(s: S<'_>) -> ApiResult<()> {
    s.run_logs.clear()
}
