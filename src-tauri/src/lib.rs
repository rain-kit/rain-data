#[macro_use]
pub mod i18n;
pub mod app;
pub mod commands;
pub mod config;
pub mod core;
pub mod error;
pub mod events;
pub mod logging;
pub mod menu;
pub mod model;
pub mod secrets;
pub mod service;
pub mod store;
pub mod update;
pub mod util;
pub mod window;

use tracing::{info, warn};

pub fn run() {
    let data_dir = config::default_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let (cfg, cfg_err) = match config::load(&data_dir) {
        Ok(c) => (c, None),
        Err(e) => (config::AppConfig::default(), Some(e)),
    };
    i18n::set(&cfg.ui.language);
    logging::init(&data_dir.join("logs"), &cfg.system.log_level);
    if let Some(e) = cfg_err {
        warn!(err = %e, "读取配置失败，使用默认配置");
    }
    info!(version = env!("CARGO_PKG_VERSION"), data_dir = %data_dir.display(), "程序启动");

    let builder = tauri::Builder::default()
        // 必须最先注册：重复启动时把已运行实例的窗口显示出来。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            window::show_main(app)
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::conn::conn_list,
            commands::conn::conn_kinds,
            commands::conn::conn_get,
            commands::conn::conn_save,
            commands::conn::conn_duplicate,
            commands::conn::conn_delete,
            commands::conn::conn_reorder,
            commands::conn::conn_move,
            commands::conn::conn_set_db_groups,
            commands::conn::conn_test,
            commands::conn::conn_export,
            commands::conn::conn_import_pick,
            commands::conn::conn_import,
            commands::conn::conn_import_navicat,
            commands::conn::conn_import_dbeaver,
            commands::conn::conn_import_ardm,
            commands::conn::pick_sqlite_file,
            commands::conn::pick_key_file,
            commands::conn::hostkey_pending,
            commands::conn::hostkey_answer,
            commands::ssh::ssh_list,
            commands::ssh::ssh_save,
            commands::ssh::ssh_delete,
            commands::ssh::ssh_test,
            commands::keys::key_list,
            commands::keys::key_import,
            commands::keys::key_rename,
            commands::keys::key_delete,
            commands::keys::key_read_file,
            commands::db::db_open,
            commands::db::db_close,
            commands::db::db_close_all,
            commands::db::db_ping,
            commands::db::db_databases,
            commands::db::db_schemas,
            commands::db::db_objects,
            commands::db::db_table_comments,
            commands::db::db_relations,
            commands::db::db_columns,
            commands::db::server_processes,
            commands::db::server_kill,
            commands::db::server_variables,
            commands::db::server_set_variable,
            commands::db::server_slowlog,
            commands::db::server_slowlog_reset,
            commands::db::server_cluster_nodes,
            commands::db::tab_open,
            commands::db::tab_use,
            commands::db::tab_close,
            commands::db::query_run,
            commands::db::query_ack,
            commands::db::query_cancel,
            commands::db::tx_end,
            commands::db::data_page,
            commands::db::data_count,
            commands::db::data_meta,
            commands::db::data_sql,
            commands::db::data_apply,
            commands::db::data_rows,
            commands::file::history_list,
            commands::file::history_clear,
            commands::file::saved_query_list,
            commands::file::saved_query_get,
            commands::file::saved_query_save,
            commands::file::saved_query_rename,
            commands::file::saved_query_delete,
            commands::file::sql_file_open,
            commands::file::sql_file_read,
            commands::file::sql_file_save,
            commands::file::text_file_save,
            commands::file::bytes_file_save,
            commands::file::export_pick,
            commands::file::export_run,
            commands::file::bin_file_pick,
            commands::file::data_cell,
            commands::file::data_cell_save,
            commands::db::sql_split,
            commands::db::lint_refresh,
            commands::db::sql_lint,
            commands::kv::kv_keyspace,
            commands::kv::kv_scan,
            commands::kv::kv_key_info,
            commands::kv::kv_string,
            commands::kv::kv_hash,
            commands::kv::kv_list,
            commands::kv::kv_set,
            commands::kv::kv_zset,
            commands::kv::kv_stream,
            commands::kv::kv_member_value,
            commands::kv::kv_delete,
            commands::kv::kv_rename,
            commands::kv::kv_expire,
            commands::kv::kv_create,
            commands::kv::kv_apply,
            commands::kv::kv_batch,
            commands::kv::kv_preview,
            commands::kv::kv_copy,
            commands::kv::kv_stream_groups,
            commands::kv::kv_stream_consumers,
            commands::kv::kv_stream_pending,
            commands::kv::kv_stream_trim,
            commands::kv::kv_move,
            commands::kv::kv_flush,
            commands::kv::kv_value_save,
            commands::kv::kv_string_load,
            commands::kv::kv_split,
            commands::kv::kv_tab_open,
            commands::kv::kv_tab_use,
            commands::kv::kv_tab_close,
            commands::kv::kv_exec,
            commands::kv::kv_eval,
            commands::kv::kv_decode,
            commands::kv::kv_tab_multi,
            commands::kv::kv_command_docs,
            commands::kv::kv_cancel,
            commands::kv::kv_publish,
            commands::kv::kv_channels,
            commands::kv::kv_acl_users,
            commands::kv::kv_acl_preview,
            commands::kv::kv_acl_save,
            commands::kv::kv_acl_drop,
            commands::kv::kv_metrics,
            commands::kv::kv_analyze,
            commands::kv::kv_subscribe,
            commands::kv::kv_watch_update,
            commands::kv::kv_monitor,
            commands::kv::kv_watch_stop,
            commands::object::db_table_stats,
            commands::object::db_table_stat,
            commands::object::db_database_info,
            commands::object::db_ddl,
            commands::object::db_database_options,
            commands::object::object_sql,
            commands::object::object_run,
            commands::object::table_maintain,
            commands::design::design_load,
            commands::design::design_info,
            commands::design::design_sql,
            commands::design::design_save,
            commands::design::view_load,
            commands::design::view_sql,
            commands::design::view_save,
            commands::user::user_info,
            commands::user::user_list,
            commands::user::user_load,
            commands::user::user_script,
            commands::user::user_sql,
            commands::user::user_save,
            commands::user::user_drop_sql,
            commands::user::user_drop,
            commands::routine::routine_load,
            commands::routine::routine_template,
            commands::routine::routine_save,
            commands::routine::routine_call,
            commands::db::query_preview,
            commands::db::query_explain,
            commands::settings::settings_get,
            commands::settings::settings_save,
            commands::settings::proxy_save,
            commands::settings::proxy_test,
            commands::settings::font_list,
            commands::settings::open_url,
            commands::transfer::task_cancel,
            commands::transfer::run_file_pick,
            commands::transfer::run_file,
            commands::transfer::dump_pick,
            commands::transfer::dump_run,
            commands::transfer::import_pick,
            commands::transfer::import_preview,
            commands::transfer::import_run,
            commands::sync::transfer_map,
            commands::sync::transfer_run,
            commands::sync::transfer_pick_file,
            commands::sync::transfer_log_save,
            commands::sync::schema_compare,
            commands::sync::schema_plan,
            commands::sync::schema_sync_close,
            commands::sync::schema_script,
            commands::sync::schema_sync_run,
            commands::sync::schema_snapshot_pick_save,
            commands::sync::schema_snapshot_pick_open,
            commands::sync::schema_snapshot_info,
            commands::sync::schema_snapshot_save,
            commands::sync::data_sync_compare,
            commands::sync::data_sync_rows,
            commands::sync::data_sync_script,
            commands::sync::data_sync_pick_script,
            commands::sync::data_sync_script_save,
            commands::sync::data_sync_run,
            commands::sync::data_sync_close,
            commands::sync::profile_list,
            commands::sync::profile_save,
            commands::sync::profile_delete,
            commands::sync::profile_reorder,
            commands::sync::run_log_list,
            commands::sync::run_log_get,
            commands::sync::run_log_add,
            commands::sync::run_log_clear,
            commands::update::update_status,
            commands::update::update_check,
            commands::update::update_install,
            commands::update::open_release_page,
        ])
        .setup(move |app| app::setup(app, data_dir, cfg));
    // 只在 macOS 替换系统默认菜单：去掉 File、View、Help，加上数据管理，其余按应用语言显示。
    #[cfg(target_os = "macos")]
    let builder = builder.menu(menu::build).on_menu_event(menu::on_event);
    builder
        .build(tauri::generate_context!())
        .expect("启动失败")
        .run(app::on_run_event);
}
