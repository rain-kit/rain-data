use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::{App, AppHandle, Emitter, Manager, RunEvent};
use tracing::info;

use crate::config::AppConfig;
use crate::core::ssh::known_hosts::HostKeyStore;
use crate::events::EventSink;
use crate::secrets::{FileBackend, Secrets};
use crate::service::conn::ConnService;
use crate::service::data_sync::DataSyncs;
use crate::service::history::History;
use crate::service::hostkey::HostKeyService;
use crate::service::http::HttpTool;
use crate::service::lint::LintService;
use crate::service::pool::DbPool;
use crate::service::profile::Profiles;
use crate::service::query::QueryService;
use crate::service::run_log::RunLogs;
use crate::service::saved_query::SavedQueries;
use crate::service::schema_sync::SchemaSyncs;
use crate::service::task::Tasks;
use crate::service::tunnel::TunnelService;
use crate::service::ws::WsTool;
use crate::store::ConnStore;
use crate::update::{self, Updater};
use crate::window;

pub struct AppState {
    pub data_dir: PathBuf,
    pub config: Mutex<AppConfig>,
    pub conns: Arc<ConnService>,
    pub pool: Arc<DbPool>,
    pub queries: Arc<QueryService>,
    pub lint: Arc<LintService>,
    pub history: Arc<History>,
    pub saved_queries: SavedQueries,
    pub host_keys: Arc<HostKeyService>,
    pub tasks: Arc<Tasks>,
    pub data_syncs: DataSyncs,
    pub schema_syncs: SchemaSyncs,
    pub profiles: Profiles,
    pub run_logs: RunLogs,
    pub updater: Updater,
    pub http: HttpTool,
    pub ws: WsTool,
}

struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.emit(event, payload);
    }

    fn show_main_window(&self) {
        window::show_main(&self.0);
    }
}

pub fn setup(
    app: &mut App,
    data_dir: PathBuf,
    cfg: AppConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let sink: Arc<dyn EventSink> = Arc::new(TauriSink(handle.clone()));
    let host_keys = HostKeyService::new(
        HostKeyStore::new(
            data_dir.join("known_hosts"),
            HostKeyStore::user_known_hosts(),
        ),
        sink.clone(),
    );
    let conns = Arc::new(ConnService::new(
        ConnStore::new(data_dir.join("connections.json")),
        data_dir.join("ssh.json"),
        Secrets::new(Box::new(FileBackend::open(&data_dir)?)),
        sink.clone(),
        TunnelService::new(host_keys.clone()),
    ));
    conns.proxy().set_config(cfg.proxy.clone());
    let pool = DbPool::new(conns.clone());
    let history = Arc::new(History::new(data_dir.join("history.jsonl")));
    pool.kv().set_history(history.clone());
    pool.search().set_history(history.clone());
    let updater = Updater::new(app.package_info().version.to_string());
    app.manage(AppState {
        profiles: Profiles::new(data_dir.join("profiles")),
        run_logs: RunLogs::new(data_dir.join("runs")),
        saved_queries: SavedQueries::new(data_dir.join("queries.json")),
        data_syncs: DataSyncs::new(data_dir.join("tmp").join("data-sync")),
        schema_syncs: SchemaSyncs::default(),
        data_dir,
        config: Mutex::new(cfg),
        conns,
        pool,
        queries: Arc::new(QueryService::with_history(history.clone())),
        lint: Arc::new(LintService::default()),
        history,
        host_keys,
        tasks: Arc::new(Tasks::default()),
        updater,
        http: HttpTool::new(),
        ws: WsTool::new(sink),
    });

    update::spawn(handle.clone());
    window::show_main(&handle);
    Ok(())
}

pub fn on_run_event(app: &AppHandle, ev: RunEvent) {
    match ev {
        RunEvent::Exit => {
            if let Some(s) = app.try_state::<AppState>() {
                s.pool.close_all();
            }
            info!("程序退出");
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => window::show_main(app),
        _ => {}
    }
}
