//! 运行 SQL 文件、转储、导入向导：长时间运行的任务，进度经 Channel 推送，用 task_cancel 停止。

use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::conn::choose;
use super::file::{open_filters, pick_save};
use crate::app::AppState;
use crate::core::db::DbKind;
use crate::core::dump::DumpProgress;
use crate::core::import::SourceOptions;
use crate::error::ApiResult;
use crate::i18n::pick;
use crate::service::dump::{self, DumpReq, DumpResult};
use crate::service::import::{self, ImportProgress, ImportReq, ImportResult, PreviewResult};
use crate::service::sqlfile::{self, RunFileProgress, RunFileReq, RunFileResult};

type S<'a> = State<'a, AppState>;

/// 停止后台任务，任务不存在（已经结束）时什么也不做。
#[tauri::command]
pub async fn task_cancel(s: S<'_>, task: String) -> ApiResult<()> {
    s.tasks.cancel(&task).await;
    Ok(())
}

/// 选择要运行的 SQL 文件，取消时返回 None。
#[tauri::command]
pub async fn run_file_pick(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = open_filters(
        app.dialog()
            .file()
            .set_title(pick(["运行 SQL 文件", "執行 SQL 檔案", "Run SQL file"])),
        "SQL",
        &["sql", "txt"],
    );
    Ok(choose(dlg).await.map(|p| p.display().to_string()))
}

/// 选择转储文件的保存位置，取消时返回 None。
#[tauri::command]
pub async fn dump_pick(app: AppHandle, name: String) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["转储 SQL 文件", "傾印 SQL 檔案", "Dump SQL file"]))
        .add_filter("SQL", &["sql"]);
    Ok(pick_save(dlg, &format!("{name}.sql"))
        .await
        .map(|p| p.display().to_string()))
}

/// 转储为 SQL 文件。
#[tauri::command]
pub async fn dump_run(
    s: S<'_>,
    task: String,
    req: DumpReq,
    channel: Channel<DumpProgress>,
) -> ApiResult<DumpResult> {
    let guard = s.tasks.start(&task)?;
    dump::run(&s.pool, &guard.ctl, &req, channel).await
}

/// 选择要导入的数据文件，取消时返回 None。
#[tauri::command]
pub async fn import_pick(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = open_filters(
        app.dialog()
            .file()
            .set_title(pick(["导入向导", "匯入精靈", "Import wizard"])),
        "CSV / JSON / Excel",
        &[
            "csv", "txt", "tsv", "json", "ndjson", "jsonl", "xlsx", "xls", "xlsm", "ods",
        ],
    );
    Ok(choose(dlg).await.map(|p| p.display().to_string()))
}

/// 预览导入文件：列名、开头的行、工作表、新建表时建议的列类型。
#[tauri::command]
pub async fn import_preview(
    path: String,
    source: SourceOptions,
    kind: DbKind,
) -> ApiResult<PreviewResult> {
    import::preview(path, source, kind).await
}

/// 导入数据。
#[tauri::command]
pub async fn import_run(
    s: S<'_>,
    task: String,
    req: ImportReq,
    channel: Channel<ImportProgress>,
) -> ApiResult<ImportResult> {
    let guard = s.tasks.start(&task)?;
    import::run(&s.pool, &guard.ctl, &req, channel).await
}

/// 运行 SQL 文件。task 是前端生成的任务 ID。
#[tauri::command]
pub async fn run_file(
    s: S<'_>,
    task: String,
    req: RunFileReq,
    channel: Channel<RunFileProgress>,
) -> ApiResult<RunFileResult> {
    let guard = s.tasks.start(&task)?;
    sqlfile::run(&s.pool, &guard.ctl, &req, channel).await
}
