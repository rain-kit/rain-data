//! ClickHouse 特有的功能：变更进度、存储、集群，以及由服务器转换格式的导入导出。

use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::conn::choose;
use super::file::{open_filters, pick_save};
use crate::app::AppState;
use crate::error::ApiResult;
use crate::i18n::pick;
use crate::service::clickhouse::{
    self, Cluster, ImportProgress, ImportReq, ImportResult, Mutation, Storage,
};
use crate::service::edit::{self, EditReq, Impact};

type S<'a> = State<'a, AppState>;

/// 提交前统计每处修改会影响多少行。id 是标签会话。
#[tauri::command]
pub async fn edit_impact(s: S<'_>, id: String, req: EditReq) -> ApiResult<Vec<Impact>> {
    let tab = s.pool.tab(&id)?;
    edit::impact(&s.pool, &s.queries, &tab, &req).await
}

/// 变更列表，table 为空时列出全部。
#[tauri::command]
pub async fn mutation_list(
    s: S<'_>,
    id: String,
    database: String,
    table: String,
) -> ApiResult<Vec<Mutation>> {
    clickhouse::mutations(&s.pool, &id, &database, &table).await
}

/// 取消一处变更。
#[tauri::command]
pub async fn mutation_kill(
    s: S<'_>,
    id: String,
    database: String,
    table: String,
    mutation: String,
) -> ApiResult<()> {
    clickhouse::kill_mutation(&s.pool, &id, &database, &table, &mutation).await
}

/// 磁盘和各分区的占用。
#[tauri::command]
pub async fn server_storage(s: S<'_>, id: String) -> ApiResult<Storage> {
    clickhouse::storage(&s.pool, &id).await
}

/// 集群的分片、副本和复制表的状态。
#[tauri::command]
pub async fn server_cluster(s: S<'_>, id: String) -> ApiResult<Cluster> {
    clickhouse::cluster(&s.pool, &id).await
}

/// 选择导出文件的位置，取消时返回 None。ext 是扩展名。
#[tauri::command]
pub async fn server_export_pick(
    app: AppHandle,
    name: String,
    ext: String,
) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导出", "匯出", "Export"]))
        .add_filter(ext.to_uppercase(), &[ext.as_str()]);
    Ok(pick_save(dlg, &format!("{name}.{ext}"))
        .await
        .map(|p| p.display().to_string()))
}

/// 选择要导入的文件，取消时返回 None。
#[tauri::command]
pub async fn server_import_pick(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = open_filters(
        app.dialog()
            .file()
            .set_title(pick(["导入文件", "匯入檔案", "Import file"])),
        "CSV / TSV / JSON / Parquet",
        &[
            "csv", "txt", "tsv", "json", "ndjson", "jsonl", "parquet", "pq",
        ],
    );
    Ok(choose(dlg).await.map(|p| p.display().to_string()))
}

/// 把文件导入到表。task 是前端生成的任务 ID，用 task_cancel 停止。
#[tauri::command]
pub async fn server_import(
    s: S<'_>,
    task: String,
    req: ImportReq,
    channel: Channel<ImportProgress>,
) -> ApiResult<ImportResult> {
    clickhouse::import(&s.pool, &s.tasks, &task, &req, channel).await
}
