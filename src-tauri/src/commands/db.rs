use serde::Serialize;
use tauri::State;
use tauri::ipc::Channel;

use crate::app::AppState;
use crate::core::db::explain::Plan;
use crate::core::db::{Cell, ColumnInfo, DbKind, DbObject, Grid, Relation, Variable};
use crate::core::redis::server::SlowEntry;
use crate::core::sql::classify;
use crate::core::sql::lint::Diagnostic;
use crate::core::sql::split::{Stmt, split};
use crate::error::{self, ApiResult};
use crate::service::edit::{self, ApplyResult, EditReq, RowsReq};
use crate::service::lint::LintReq;
use crate::service::pool::{OpenInfo, TableMeta};
use crate::service::query::{BulkOpts, CountResult, PageReq, PageResult, QueryEvent};

type S<'a> = State<'a, AppState>;

/// 打开连接。不保存密码的连接第一次打开时要传 password。
#[tauri::command]
pub async fn db_open(s: S<'_>, id: String, password: Option<String>) -> ApiResult<OpenInfo> {
    s.pool.open(&id, password).await
}

#[tauri::command]
pub async fn db_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.pool.close(&id);
    s.lint.forget(&id);
    Ok(())
}

/// 页面加载时调用，关掉上一次页面留下的会话。
#[tauri::command]
pub async fn db_close_all(s: S<'_>) -> ApiResult<()> {
    s.pool.close_all();
    Ok(())
}

/// 关闭一个数据库：释放连在它上面的会话，连接保持打开。
#[tauri::command]
pub async fn db_close_database(s: S<'_>, id: String, database: String) -> ApiResult<()> {
    s.pool.release_database(&id, &database).await;
    Ok(())
}

/// 连接的延迟（微秒），会话都在使用中时返回 null。
#[tauri::command]
pub async fn db_ping(s: S<'_>, id: String) -> ApiResult<Option<u64>> {
    s.pool.ping(&id).await
}

#[tauri::command]
pub async fn db_databases(s: S<'_>, id: String) -> ApiResult<Vec<String>> {
    s.pool.databases(&id).await
}

#[tauri::command]
pub async fn db_schemas(s: S<'_>, id: String, database: String) -> ApiResult<Vec<String>> {
    s.pool.schemas(&id, &database).await
}

#[tauri::command]
pub async fn db_objects(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
) -> ApiResult<Vec<DbObject>> {
    s.pool.objects(&id, &database, &schema).await
}

/// db_objects 为了快没有带上的表注释（表名、注释），在对象列表显示出来以后读取。
#[tauri::command]
pub async fn db_table_comments(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
) -> ApiResult<Vec<(String, String)>> {
    s.pool.table_comments(&id, &database, &schema).await
}

/// 快速打开用的表和视图。databases 是 PostgreSQL 要读取的数据库，其他类型读取全部数据库。
#[tauri::command]
pub async fn db_relations(
    s: S<'_>,
    id: String,
    databases: Vec<String>,
) -> ApiResult<Vec<Relation>> {
    s.pool.relations(&id, &databases).await
}

#[tauri::command]
pub async fn db_columns(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    table: String,
) -> ApiResult<Vec<ColumnInfo>> {
    s.pool.columns(&id, &database, &schema, &table).await
}

/// 进程列表。
#[tauri::command]
pub async fn server_processes(s: S<'_>, id: String) -> ApiResult<Grid> {
    s.pool.processes(&id).await
}

/// 结束进程；query_only 时只中断正在执行的语句。
#[tauri::command]
pub async fn server_kill(s: S<'_>, id: String, pid: String, query_only: bool) -> ApiResult<()> {
    s.pool.kill(&id, &pid, query_only).await
}

/// 服务器变量或状态。
#[tauri::command]
pub async fn server_variables(
    s: S<'_>,
    id: String,
    status: bool,
    global: bool,
) -> ApiResult<Vec<Variable>> {
    s.pool.variables(&id, status, global).await
}

/// 修改服务器变量（Redis 的 `CONFIG SET`）。
#[tauri::command]
pub async fn server_set_variable(
    s: S<'_>,
    id: String,
    name: String,
    value: String,
) -> ApiResult<()> {
    s.pool.set_variable(&id, &name, &value).await
}

/// 慢查询日志，最新的在前。
#[tauri::command]
pub async fn server_slowlog(s: S<'_>, id: String, count: u32) -> ApiResult<Vec<SlowEntry>> {
    s.pool.slowlog(&id, count).await
}

#[tauri::command]
pub async fn server_slowlog_reset(s: S<'_>, id: String) -> ApiResult<()> {
    s.pool.slowlog_reset(&id).await
}

/// 集群节点；不是集群时返回 null。
#[tauri::command]
pub async fn server_cluster_nodes(s: S<'_>, id: String) -> ApiResult<Option<Grid>> {
    s.pool.cluster_nodes(&id).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabInfo {
    id: String,
    database: String,
}

/// 为查询标签或表数据标签新建会话。
#[tauri::command]
pub async fn tab_open(s: S<'_>, conn_id: String, database: String) -> ApiResult<TabInfo> {
    let tab = s.pool.tab_open(&conn_id, &database).await?;
    let database = tab.state.lock().await.database.clone();
    Ok(TabInfo {
        id: tab.id.clone(),
        database,
    })
}

#[tauri::command]
pub async fn tab_use(s: S<'_>, id: String, database: String) -> ApiResult<()> {
    s.pool.tab_use(&id, &database).await
}

#[tauri::command]
pub async fn tab_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.pool.tab_close(&id);
    Ok(())
}

/// 执行 sql，结果经 channel 推送。base 是 sql 在编辑器里的起始 UTF-16 偏移，manual 为手动提交。
#[tauri::command]
pub async fn query_run(
    s: S<'_>,
    id: String,
    sql: String,
    base: usize,
    manual: bool,
    bulk: Option<BulkOpts>,
    channel: Channel<QueryEvent>,
) -> ApiResult<()> {
    let tab = s.pool.tab(&id)?;
    let max_rows = s.config.lock().unwrap().data.max_rows as usize;
    s.queries
        .run(tab, sql, base, manual, bulk, max_rows, channel)
}

#[tauri::command]
pub async fn query_ack(s: S<'_>, id: String) -> ApiResult<()> {
    s.queries.ack(&id);
    Ok(())
}

#[tauri::command]
pub async fn query_cancel(s: S<'_>, id: String) -> ApiResult<()> {
    let tab = s.pool.tab(&id)?;
    s.queries.cancel(&tab).await;
    Ok(())
}

/// 提交（commit 为 true）或回滚事务。
#[tauri::command]
pub async fn tx_end(s: S<'_>, id: String, commit: bool) -> ApiResult<()> {
    let tab = s.pool.tab(&id)?;
    s.queries.end_tx(&tab, commit).await
}

#[tauri::command]
pub async fn data_page(s: S<'_>, id: String, req: PageReq) -> ApiResult<PageResult> {
    let tab = s.pool.tab(&id)?;
    s.queries.page(&tab, &req).await
}

/// 执行一条查询语句，最多返回 limit 行。视图编辑器预览结果用。
#[tauri::command]
pub async fn query_preview(
    s: S<'_>,
    id: String,
    sql: String,
    limit: usize,
) -> ApiResult<PageResult> {
    let tab = s.pool.tab(&id)?;
    s.queries.preview(&tab, &sql, limit.clamp(1, 10_000)).await
}

/// 查看一条语句的执行计划。base 是 sql 在编辑器里的起始 UTF-16 偏移。
#[tauri::command]
pub async fn query_explain(s: S<'_>, id: String, sql: String, base: usize) -> ApiResult<Plan> {
    let tab = s.pool.tab(&id)?;
    s.queries.explain(&tab, &sql, base).await
}

/// 按筛选条件统计行数，同时返回执行的语句。
#[tauri::command]
pub async fn data_count(s: S<'_>, id: String, req: PageReq) -> ApiResult<CountResult> {
    let tab = s.pool.tab(&id)?;
    s.queries.count(&tab, &req).await
}

/// 表的列和定位行用的键，表数据编辑用。
#[tauri::command]
pub async fn data_meta(
    s: S<'_>,
    id: String,
    database: String,
    schema: String,
    table: String,
) -> ApiResult<TableMeta> {
    s.pool.table_meta(&id, &database, &schema, &table).await
}

/// 预览暂存修改对应的语句。id 是标签会话。
#[tauri::command]
pub async fn data_sql(s: S<'_>, id: String, req: EditReq) -> ApiResult<Vec<String>> {
    let tab = s.pool.tab(&id)?;
    edit::preview(&s.pool, &tab, &req).await
}

/// 在一个事务里提交暂存的修改。manual 为查询标签的手动提交模式，修改留在事务里不提交。
#[tauri::command]
pub async fn data_apply(
    s: S<'_>,
    id: String,
    req: EditReq,
    manual: Option<bool>,
) -> ApiResult<ApplyResult> {
    let tab = s.pool.tab(&id)?;
    edit::apply(&s.pool, &s.queries, &tab, &req, manual.unwrap_or(false)).await
}

/// 按键重新读取几行。
#[tauri::command]
pub async fn data_rows(s: S<'_>, id: String, req: RowsReq) -> ApiResult<Vec<Option<Vec<Cell>>>> {
    let tab = s.pool.tab(&id)?;
    edit::read_rows(&s.pool, &s.queries, &tab, &req).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StmtInfo {
    #[serde(flatten)]
    stmt: Stmt,
    /// 只读取数据，生产连接上执行其他语句前要确认。
    read_only: bool,
    /// 危险语句，执行前要确认。
    #[serde(skip_serializing_if = "Option::is_none")]
    danger: Option<classify::Danger>,
    /// 增删改语句，数量很多时执行前让用户选择批量执行的方式。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dml: bool,
    /// 执行时会隐式提交的 DDL（Oracle），有没提交的修改时执行前要确认。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    commits: bool,
}

/// 拆分语句，前端用来找光标所在的语句。
#[tauri::command]
pub async fn sql_split(kind: DbKind, sql: String) -> ApiResult<Vec<StmtInfo>> {
    Ok(split(&sql, kind)
        .into_iter()
        .map(|stmt| {
            let text = stmt.text(&sql);
            StmtInfo {
                read_only: classify::is_read_only(text, kind),
                danger: classify::danger(text, kind),
                dml: classify::is_dml(text, kind),
                commits: classify::implicit_commit(text, kind),
                stmt,
            }
        })
        .collect())
}

/// 读取实时语法检查用的服务器信息并缓存，之后的检查不再访问数据库。
#[tauri::command]
pub async fn lint_refresh(s: S<'_>, id: String, database: String) -> ApiResult<()> {
    let kind = s.pool.conn(&id)?.kind;
    if !kind.is_sql() {
        return Ok(());
    }
    let info = s.pool.lint_info(&id, &database).await?;
    s.lint.set(&id, &database, kind, &info);
    Ok(())
}

/// 实时语法检查。
#[tauri::command]
pub async fn sql_lint(s: S<'_>, req: LintReq) -> ApiResult<Vec<Diagnostic>> {
    let lint = s.lint.clone();
    tokio::task::spawn_blocking(move || lint.lint(&req))
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))
}
