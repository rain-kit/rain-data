use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State, Wry};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};

use crate::app::AppState;
use crate::core::db::{BIN_PREVIEW, Cell, hex_upper};
use crate::core::export::Format;
use crate::core::sql::dml::MAX_FILE_BYTES;
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::service::edit::{self, CellReq};
use crate::service::export::{self, ExportReq, ExportResult};
use crate::service::history::HistoryEntry;
use crate::service::saved_query::{SavedQuery, SavedQueryInfo};
use crate::util::write_file_atomic;

type S<'a> = State<'a, AppState>;

/// 查询历史，最新的在前。conn_id 为空时返回全部连接的。
#[tauri::command]
pub async fn history_list(
    s: S<'_>,
    conn_id: String,
    query: String,
    limit: usize,
) -> ApiResult<Vec<HistoryEntry>> {
    Ok(s.history.list(&conn_id, &query, limit.min(1000)))
}

#[tauri::command]
pub async fn history_clear(s: S<'_>, conn_id: String) -> ApiResult<()> {
    s.history.clear(&conn_id);
    Ok(())
}

/// 保存的查询，不带 SQL。conn_id 为空时返回全部连接的。
#[tauri::command]
pub async fn saved_query_list(s: S<'_>, conn_id: String) -> ApiResult<Vec<SavedQueryInfo>> {
    s.saved_queries.list(&conn_id)
}

#[tauri::command]
pub async fn saved_query_get(s: S<'_>, id: String) -> ApiResult<SavedQuery> {
    s.saved_queries.get(&id)
}

/// ID 为空时新建；已有的查询只改名称和 SQL。
#[tauri::command]
pub async fn saved_query_save(s: S<'_>, query: SavedQuery) -> ApiResult<SavedQueryInfo> {
    s.saved_queries.save(query)
}

#[tauri::command]
pub async fn saved_query_rename(s: S<'_>, id: String, name: String) -> ApiResult<SavedQueryInfo> {
    s.saved_queries.rename(&id, &name)
}

#[tauri::command]
pub async fn saved_query_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.saved_queries.delete(&id)
}

#[derive(Serialize)]
pub struct SqlFile {
    path: String,
    content: String,
}

/// 选择并读取 SQL 文件，取消时返回 None。
#[tauri::command]
pub async fn sql_file_open(app: AppHandle) -> ApiResult<Option<SqlFile>> {
    let dlg = open_filters(
        app.dialog()
            .file()
            .set_title(pick(["打开 SQL 文件", "開啟 SQL 檔案", "Open SQL file"])),
        "SQL",
        &["sql", "txt"],
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_file(move |p| {
        let _ = tx.send(p);
    });
    let Some(path) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    read_sql(&path).map(Some)
}

/// 读取指定路径的 SQL 文件，快速打开最近的文件时用。
#[tauri::command]
pub async fn sql_file_read(path: String) -> ApiResult<SqlFile> {
    read_sql(Path::new(&path))
}

fn read_sql(path: &Path) -> ApiResult<SqlFile> {
    let bytes = std::fs::read(path).map_err(|e| error::FILE_IO.cause(e))?;
    // 去掉 UTF-8 BOM；不是 UTF-8 的文件按有损方式读入。
    let content =
        String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
    Ok(SqlFile {
        path: path.display().to_string(),
        content,
    })
}

/// 打开文件时的过滤：先列出 exts（为空时不列），再允许任意文件。
/// macOS 把所有过滤合并成一个扩展名列表，`*` 不算通配符，没有扩展名的文件（如 ~/.ssh/id_rsa）会变灰，所以不设过滤。
pub fn open_filters(
    dlg: FileDialogBuilder<Wry>,
    name: &str,
    exts: &[&str],
) -> FileDialogBuilder<Wry> {
    if cfg!(target_os = "macos") {
        return dlg;
    }
    let dlg = if exts.is_empty() {
        dlg
    } else {
        dlg.add_filter(name, exts)
    };
    dlg.add_filter("*", &["*"])
}

/// 选择保存位置，取消时返回 None。default_name 是建议的文件名。
pub async fn pick_save(dlg: FileDialogBuilder<Wry>, default_name: &str) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.set_file_name(default_name).save_file(move |p| {
        let _ = tx.send(p);
    });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// 选择导出文件的位置，取消时返回 None。
#[tauri::command]
pub async fn export_pick(
    app: AppHandle,
    name: String,
    format: Format,
) -> ApiResult<Option<String>> {
    let ext = format.extension();
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导出", "匯出", "Export"]))
        .add_filter(ext.to_uppercase(), &[ext]);
    Ok(pick_save(dlg, &format!("{name}.{ext}"))
        .await
        .map(|p| p.display().to_string()))
}

/// 导出查询结果或整张表。id 是标签会话；进度（已写入的行数）经 channel 推送，可用 query_cancel 停止。
#[tauri::command]
pub async fn export_run(
    s: S<'_>,
    id: String,
    req: ExportReq,
    channel: Channel<u64>,
) -> ApiResult<ExportResult> {
    let tab = s.pool.tab(&id)?;
    export::run(&s.queries, &tab, &req, channel).await
}

/// 选择要载入到单元格的文件，返回路径、大小和开头部分的十六进制；取消时返回 None。
#[tauri::command]
pub async fn bin_file_pick(app: AppHandle) -> ApiResult<Option<BinFile>> {
    let dlg = open_filters(
        app.dialog()
            .file()
            .set_title(pick(["从文件载入", "從檔案載入", "Load from file"])),
        "",
        &[],
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_file(move |p| {
        let _ = tx.send(p);
    });
    let Some(path) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    let len = std::fs::metadata(&path)
        .map_err(|e| error::FILE_IO.cause(e))?
        .len();
    if len > MAX_FILE_BYTES {
        return Err(error::EDIT_FILE_TOO_LARGE.err());
    }
    let mut head = vec![0; (len as usize).min(BIN_PREVIEW)];
    std::fs::File::open(&path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(BinFile {
        path: path.display().to_string(),
        len,
        hex: hex_upper(&head),
    }))
}

#[derive(Serialize)]
pub struct BinFile {
    path: String,
    len: u64,
    hex: String,
}

/// 读取单元格开头 limit 字节（二进制显示为十六进制）。id 是表数据标签的会话。
#[tauri::command]
pub async fn data_cell(s: S<'_>, id: String, req: CellReq, limit: usize) -> ApiResult<Cell> {
    let tab = s.pool.tab(&id)?;
    edit::read_cell(&s.pool, &s.queries, &tab, &req, limit.max(1)).await
}

/// 把单元格的完整内容保存到文件，返回保存的路径，取消时返回 None。
#[tauri::command]
pub async fn data_cell_save(
    app: AppHandle,
    s: S<'_>,
    id: String,
    req: CellReq,
    name: String,
) -> ApiResult<Option<String>> {
    let tab = s.pool.tab(&id)?;
    let bytes = edit::read_bytes(&s.pool, &s.queries, &tab, &req).await?;
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["保存到文件", "儲存到檔案", "Save to file"]));
    let Some(path) = pick_save(dlg, &name).await else {
        return Ok(None);
    };
    write_file_atomic(&path, &bytes).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(path.display().to_string()))
}

/// 选择位置保存文本（导出的消息、日志等），name 是建议的文件名，按它的扩展名过滤。
/// 返回保存的路径，取消时返回 None。
#[tauri::command]
pub async fn text_file_save(
    app: AppHandle,
    name: String,
    content: String,
) -> ApiResult<Option<String>> {
    save_named(&app, &name, content.as_bytes()).await
}

/// 与 text_file_save 相同，内容是字节（工具页生成的图片等）。
#[tauri::command]
pub async fn bytes_file_save(
    app: AppHandle,
    name: String,
    data: Vec<u8>,
) -> ApiResult<Option<String>> {
    save_named(&app, &name, &data).await
}

async fn save_named(app: &AppHandle, name: &str, data: &[u8]) -> ApiResult<Option<String>> {
    let mut dlg = app
        .dialog()
        .file()
        .set_title(pick(["保存", "儲存", "Save"]));
    if let Some((_, ext)) = name
        .rsplit_once('.')
        .filter(|(b, e)| !b.is_empty() && !e.is_empty())
    {
        dlg = dlg.add_filter(ext.to_uppercase(), &[ext]);
    }
    let Some(path) = pick_save(dlg, name).await else {
        return Ok(None);
    };
    write_file_atomic(&path, data).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(path.display().to_string()))
}

/// 保存 SQL 文件。path 为空时先选择位置；返回保存的路径，取消时返回 None。
#[tauri::command]
pub async fn sql_file_save(
    app: AppHandle,
    path: Option<String>,
    name: String,
    content: String,
) -> ApiResult<Option<String>> {
    let path = match path.filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let dlg = app
                .dialog()
                .file()
                .set_title(pick(["保存 SQL 文件", "儲存 SQL 檔案", "Save SQL file"]))
                .add_filter("SQL", &["sql"]);
            match pick_save(dlg, &format!("{name}.sql")).await {
                Some(p) => p,
                None => return Ok(None),
            }
        }
    };
    write_file_atomic(&path, content.as_bytes()).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(Some(path.display().to_string()))
}
