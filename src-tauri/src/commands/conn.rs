use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, State, Wry};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};
use tracing::info;

use super::file::{open_filters, pick_save};
use crate::app::AppState;
use crate::core::db::{Capabilities, DbKind, Pdb, oracle};
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::model::{ConnView, Connection, DbGroup, HostKeyPrompt, SaveConnReq, TestResult};
use crate::service::conn::{ImportConnFailure, ImportConnResult};
use crate::service::connfile::{self, Settings};
use crate::service::{ardm, dbeaver, navicat};
use crate::util::write_file_atomic;

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn conn_list(s: S<'_>) -> ApiResult<Vec<ConnView>> {
    s.conns.list()
}

#[tauri::command]
pub async fn conn_get(s: S<'_>, id: String) -> ApiResult<ConnView> {
    s.conns.get(&id)
}

/// 保存后关闭这个连接已打开的会话，下次打开时使用新的配置。
#[tauri::command]
pub async fn conn_save(s: S<'_>, req: SaveConnReq) -> ApiResult<ConnView> {
    let id = req.conn.id.clone();
    let v = s.conns.save(req)?;
    if !id.is_empty() {
        s.pool.close(&id);
        s.lint.forget(&id);
    }
    Ok(v)
}

#[tauri::command]
pub async fn conn_duplicate(s: S<'_>, id: String) -> ApiResult<ConnView> {
    s.conns.duplicate(&id)
}

/// 连接所在的实例里的可插拔数据库。
#[tauri::command]
pub async fn conn_containers(s: S<'_>, id: String) -> ApiResult<Vec<Pdb>> {
    s.pool.containers(&id).await
}

/// 用服务名打开一个 PDB 的连接，没有时新建。
#[tauri::command]
pub async fn conn_for_service(
    s: S<'_>,
    id: String,
    service: String,
    name: String,
) -> ApiResult<ConnView> {
    s.conns.for_service(&id, &service, &name)
}

#[tauri::command]
pub async fn conn_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.delete(&id)?;
    s.pool.close(&id);
    s.lint.forget(&id);
    if let Err(e) = s.saved_queries.remove_conn(&id) {
        tracing::warn!(error = %e, "删除连接的查询失败");
    }
    Ok(())
}

#[tauri::command]
pub async fn conn_reorder(s: S<'_>, ids: Vec<String>) -> ApiResult<()> {
    s.conns.reorder(&ids)
}

/// 把连接移到另一个分组（空字符串表示未分组），同时按 ids 调整顺序。
#[tauri::command]
pub async fn conn_move(s: S<'_>, id: String, group: String, ids: Vec<String>) -> ApiResult<()> {
    s.conns.move_to_group(&id, &group, &ids)
}

/// 保存对象树里数据库的分组。只改分组，不关闭已打开的会话。
#[tauri::command]
pub async fn conn_set_db_groups(s: S<'_>, id: String, groups: Vec<DbGroup>) -> ApiResult<()> {
    s.conns.set_db_groups(&id, groups)
}

#[tauri::command]
pub async fn conn_test(s: S<'_>, req: SaveConnReq) -> ApiResult<TestResult> {
    s.conns.test(req).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KindInfo {
    kind: DbKind,
    caps: Capabilities,
    charsets: &'static [&'static str],
}

/// 各种数据库的能力和可选的字符集，编辑连接时据此显示选项。
#[tauri::command]
pub async fn conn_kinds() -> ApiResult<Vec<KindInfo>> {
    Ok(DbKind::ALL
        .into_iter()
        .map(|kind| KindInfo {
            kind,
            caps: kind.caps(),
            charsets: kind.charsets(),
        })
        .collect())
}

/// 选择 SQLite 数据库文件，取消时返回 None。
#[tauri::command]
pub async fn pick_sqlite_file(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = open_filters(
        app.dialog().file().set_title(pick([
            "选择 SQLite 数据库文件",
            "選擇 SQLite 資料庫檔案",
            "Choose a SQLite database file",
        ])),
        "SQLite",
        &["db", "sqlite", "sqlite3", "db3"],
    );
    Ok(choose(dlg).await.map(|p| p.display().to_string()))
}

/// 选择位置并新建空的 SQLite 数据库文件，取消时返回 None。选了已有的文件时直接用它，不清空。
#[tauri::command]
pub async fn create_sqlite_file(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick([
            "新建 SQLite 数据库文件",
            "新增 SQLite 資料庫檔案",
            "Create a SQLite database file",
        ]))
        .add_filter("SQLite", &["db", "sqlite", "sqlite3", "db3"]);
    let Some(path) = pick_save(dlg, "database.db").await else {
        return Ok(None);
    };
    match std::fs::File::create_new(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(error::FILE_IO.cause(e)),
        _ => Ok(Some(path.display().to_string())),
    }
}

/// 选择 SSL 证书或证书私钥文件（kind 为 cert / key），取消时返回 None。
#[tauri::command]
pub async fn pick_key_file(app: AppHandle, kind: String) -> ApiResult<Option<String>> {
    let (title, exts): (_, &[&str]) = match kind.as_str() {
        "cert" => (
            pick(["选择证书文件", "選擇憑證檔案", "Choose a certificate file"]),
            &["pem", "crt", "cer"],
        ),
        _ => (
            pick(["选择私钥文件", "選擇私鑰檔案", "Choose a private key file"]),
            &["pem", "key"],
        ),
    };
    let dlg = open_filters(app.dialog().file().set_title(title), "PEM", exts);
    Ok(choose(dlg).await.map(|p| p.display().to_string()))
}

/// 选择 Oracle Instant Client 所在的目录，取消时返回 None。
#[tauri::command]
pub async fn pick_oracle_client(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = app.dialog().file().set_title(pick([
        "选择 Oracle Instant Client 所在的目录",
        "選擇 Oracle Instant Client 所在的目錄",
        "Choose the Oracle Instant Client folder",
    ]));
    Ok(choose_dir(dlg).await)
}

/// 选择 Oracle 钱包所在的目录，取消时返回 None。
#[tauri::command]
pub async fn pick_oracle_wallet(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = app.dialog().file().set_title(pick([
        "选择钱包所在的目录（含 cwallet.sso 或 ewallet.p12）",
        "選擇錢包所在的目錄（含 cwallet.sso 或 ewallet.p12）",
        "Choose the wallet folder (with cwallet.sso or ewallet.p12)",
    ]));
    Ok(choose_dir(dlg).await)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TnsNames {
    path: String,
    /// 同一个目录里有钱包时是这个目录。
    wallet_dir: String,
    entries: Vec<TnsEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TnsEntry {
    alias: String,
    descriptor: String,
    /// 第一个地址。
    address: String,
    service: String,
    tls: bool,
}

/// 选择 tnsnames.ora，返回里面的别名和连接描述。取消时返回 None。
#[tauri::command]
pub async fn pick_tnsnames(app: AppHandle) -> ApiResult<Option<TnsNames>> {
    let dlg = open_filters(
        app.dialog().file().set_title(pick([
            "选择 tnsnames.ora",
            "選擇 tnsnames.ora",
            "Choose tnsnames.ora",
        ])),
        "tnsnames.ora",
        &["ora"],
    );
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    let list = oracle::net::tnsnames(&path).map_err(|e| error::FILE_IO.cause(e))?;
    let entries = list
        .into_iter()
        .filter_map(|(alias, descriptor)| {
            let d = oracle::net::Descriptor::parse(&descriptor)?;
            let first = d.addresses().into_iter().next()?;
            Some(TnsEntry {
                alias,
                address: format!("{}:{}", first.host, first.port),
                service: d.service().map(|s| s.0).unwrap_or_default(),
                tls: d.tls(),
                descriptor,
            })
        })
        .collect();
    let dir = path.parent().unwrap_or(Path::new(""));
    let wallet = ["cwallet.sso", "ewallet.p12"]
        .iter()
        .any(|f| dir.join(f).is_file());
    Ok(Some(TnsNames {
        path: path.display().to_string(),
        wallet_dir: if wallet {
            dir.display().to_string()
        } else {
            String::new()
        },
        entries,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OracleClient {
    version: String,
    /// 之前已经从另一个目录加载过客户端库，这次的目录要重新启动后才生效。
    restart: bool,
}

/// 加载 Oracle Instant Client 并返回它的版本。dir 为空时由系统查找。
#[tauri::command]
pub async fn oracle_client(dir: String) -> ApiResult<OracleClient> {
    let dir = dir.trim().to_string();
    let version = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || oracle::client_version(&dir))
            .await
            .map_err(|e| error::ORACLE_CLIENT_MISSING.cause(e))?
            .map_err(|e| error::ORACLE_CLIENT_MISSING.cause(e))?
    };
    Ok(OracleClient {
        version,
        restart: oracle::client_dir().is_some_and(|d| d != dir),
    })
}

#[tauri::command]
pub async fn hostkey_pending(s: S<'_>) -> ApiResult<Vec<HostKeyPrompt>> {
    Ok(s.host_keys.pending())
}

#[tauri::command]
pub async fn hostkey_answer(s: S<'_>, request_id: String, accept: bool) -> ApiResult<()> {
    s.host_keys.answer(&request_id, accept)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    path: String,
    connections: usize,
}

/// 选择保存位置，把连接导出到一个文件；ids 为空时导出全部连接和设置。
/// 连接里的密码用 password 加密。取消时返回 None。
#[tauri::command]
pub async fn conn_export(
    app: AppHandle,
    s: S<'_>,
    ids: Vec<String>,
    password: String,
) -> ApiResult<Option<ExportResult>> {
    if password.is_empty() {
        return Err(error::EXPORT_PASSWORD_REQUIRED.err());
    }
    let name = format!("rain-data-{}.json", chrono::Local::now().format("%Y%m%d"));
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导出", "匯出", "Export"]))
        .add_filter("JSON", &["json"]);
    let Some(path) = pick_save(dlg, &name).await else {
        return Ok(None);
    };
    let conns = s.conns.export(&ids)?;
    let ssh = s.conns.export_ssh(&conns, ids.is_empty())?;
    let count = conns.len();
    let settings = if ids.is_empty() {
        let proxy_password = s.conns.proxy().password()?;
        Some(Settings::from_config(
            &s.config.lock().unwrap(),
            proxy_password,
        ))
    } else {
        None
    };
    let text =
        tokio::task::spawn_blocking(move || connfile::export(conns, ssh, settings, &password))
            .await
            .map_err(|e| error::SERVICE_ERROR.cause(e))??;
    write_file_atomic(&path, text.as_bytes()).map_err(|e| error::FILE_IO.cause(e))?;
    info!(connections = count, "已导出");
    Ok(Some(ExportResult {
        path: path.display().to_string(),
        connections: count,
    }))
}

/// 选择本应用导出的文件并检查格式，返回文件路径，之后再询问导出密码；取消时返回 None。
#[tauri::command]
pub async fn conn_import_pick(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入", "匯入", "Import"]))
        .add_filter("JSON", &["json"]);
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    connfile::read_import_file(&path)?;
    Ok(Some(path.display().to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    connections: usize,
    /// 文件里带有设置，已经替换。
    settings: bool,
    /// 没有导入的连接和原因。
    failed: Vec<ImportConnFailure>,
}

/// 用导出密码导入 conn_import_pick 选好的文件；文件里带有设置时一并替换。
/// 文件解不开时什么都不导入；无效的连接跳过，在 failed 里给出原因。
#[tauri::command]
pub async fn conn_import(
    app: AppHandle,
    s: S<'_>,
    path: String,
    password: String,
) -> ApiResult<ImportResult> {
    let text = connfile::read_import_file(Path::new(&path))?;
    let r = tokio::task::spawn_blocking(move || connfile::import(&text, &password))
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))??;
    let (connections, failed) = if r.connections.is_empty() && r.ssh.is_empty() {
        (0, Vec::new())
    } else {
        let done = s.conns.import_with_ssh(r.connections, r.ssh)?;
        (done.imported, done.failed)
    };
    let settings = r.settings.is_some();
    if let Some(cfg) = r.settings {
        super::settings::import_settings(&app, &s, cfg)?;
    }
    Ok(ImportResult {
        connections,
        settings,
        failed,
    })
}

/// 选择 Navicat 导出的 .ncx 文件并导入其中的连接（含已保存的密码）。取消时返回 None。
#[tauri::command]
pub async fn conn_import_navicat(app: AppHandle, s: S<'_>) -> ApiResult<Option<ImportConnResult>> {
    let dlg = open_filters(
        app.dialog().file().set_title(pick([
            "从 Navicat 导入",
            "從 Navicat 匯入",
            "Import from Navicat",
        ])),
        "Navicat",
        &["ncx"],
    );
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    let text = read_text(&path)?;
    let conns =
        navicat::parse(text.trim_start()).map_err(|e| error::NAVICAT_FILE_INVALID.cause(e))?;
    import_conns(&s, conns)
}

/// 选择 DBeaver 工作区里的 data-sources.json 并导入其中的连接，同目录的 credentials-config.json 里有已保存的密码时一起导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_dbeaver(app: AppHandle, s: S<'_>) -> ApiResult<Option<ImportConnResult>> {
    let mut dlg = open_filters(
        app.dialog().file().set_title(pick([
            "从 DBeaver 导入",
            "從 DBeaver 匯入",
            "Import from DBeaver",
        ])),
        "DBeaver",
        &["json"],
    );
    if let Some(dir) = dbeaver::default_dir() {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    let text = read_text(&path)?;
    let creds = dbeaver::credential_files(&path)
        .iter()
        .find_map(|p| std::fs::read(p).ok())
        .and_then(|b| dbeaver::decrypt_credentials(&b));
    let conns =
        dbeaver::parse(&text, creds.as_ref()).map_err(|e| error::DBEAVER_FILE_INVALID.cause(e))?;
    import_conns(&s, conns)
}

/// 选择 Another Redis Desktop Manager 导出的 .ano 文件并导入其中的连接（含密码）。取消时返回 None。
#[tauri::command]
pub async fn conn_import_ardm(app: AppHandle, s: S<'_>) -> ApiResult<Option<ImportConnResult>> {
    let dlg = open_filters(
        app.dialog().file().set_title(pick([
            "从 Another Redis Desktop Manager 导入",
            "從 Another Redis Desktop Manager 匯入",
            "Import from Another Redis Desktop Manager",
        ])),
        "Another Redis Desktop Manager",
        &["ano"],
    );
    let Some(path) = choose(dlg).await else {
        return Ok(None);
    };
    let text = read_text(&path)?;
    let conns = ardm::parse(&text).map_err(|e| error::ARDM_FILE_INVALID.cause(e))?;
    import_conns(&s, conns)
}

/// 读取文本文件，去掉 UTF-8 BOM。
fn read_text(path: &Path) -> ApiResult<String> {
    let bytes = std::fs::read(path).map_err(|e| error::FILE_IO.cause(e))?;
    Ok(String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned())
}

fn import_conns(s: &S<'_>, conns: Vec<Connection>) -> ApiResult<Option<ImportConnResult>> {
    if conns.is_empty() {
        return Err(
            error::CONN_IMPORT_FAILED.msg(msg!("err.import.empty", "文件中没有可以导入的连接"))
        );
    }
    s.conns.import(conns).map(Some)
}

async fn choose_dir(dlg: FileDialogBuilder<Wry>) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_folder(move |p| {
        let _ = tx.send(p);
    });
    let dir = rx.await.ok().flatten().and_then(|p| p.into_path().ok());
    dir.map(|p| p.display().to_string())
}

pub(crate) async fn choose(dlg: FileDialogBuilder<Wry>) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_file(move |p| {
        let _ = tx.send(p);
    });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}
