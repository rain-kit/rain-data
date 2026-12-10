//! 搜索引擎（Elasticsearch、OpenSearch）：索引列表、映射、文档分页、控制台和服务器监控。

use std::sync::Arc;

use serde_json::Value;
use tauri::State;

use crate::app::AppState;
use crate::core::search::SearchInfo;
use crate::core::search::cat::IndexList;
use crate::core::search::console::{self, ConsoleRequest};
use crate::core::search::mapping::Mapping;
use crate::core::search::query::Filter;
use crate::error::ApiResult;
use crate::service::search::{ConsoleCall, ConsoleResult, DocsPage, DocsReq};

type S<'a> = State<'a, AppState>;

/// 发行版、版本和可用的功能。
#[tauri::command]
pub async fn search_info(s: S<'_>, id: String) -> ApiResult<SearchInfo> {
    s.pool.search().info(&id)
}

/// 索引、别名和数据流。
#[tauri::command]
pub async fn search_indices(s: S<'_>, id: String) -> ApiResult<IndexList> {
    s.pool.search().indices(&id).await
}

#[tauri::command]
pub async fn search_mapping(
    s: S<'_>,
    id: String,
    index: String,
    refresh: Option<bool>,
) -> ApiResult<Arc<Mapping>> {
    s.pool
        .search()
        .mapping(&id, &index, refresh.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn search_docs(s: S<'_>, id: String, req: DocsReq) -> ApiResult<DocsPage> {
    s.pool.search().docs(&id, req).await
}

/// 文档标签关闭时释放分页用的 PIT。
#[tauri::command]
pub async fn search_docs_close(s: S<'_>, id: String, browse: String) -> ApiResult<()> {
    s.pool.search().docs_close(&id, &browse);
    Ok(())
}

#[tauri::command]
pub async fn search_count(
    s: S<'_>,
    id: String,
    index: String,
    query: Option<Value>,
    filter: Option<Filter>,
) -> ApiResult<u64> {
    s.pool
        .search()
        .count(&id, &index, query, filter.unwrap_or_default())
        .await
}

/// 拆分控制台文本，位置是 UTF-16 偏移。
#[tauri::command]
pub fn search_console_split(text: String) -> Vec<ConsoleRequest> {
    console::split(&text)
}

#[tauri::command]
pub async fn search_request(s: S<'_>, id: String, call: ConsoleCall) -> ApiResult<ConsoleResult> {
    s.pool.search().request(&id, call).await
}

#[tauri::command]
pub async fn search_cancel(s: S<'_>, id: String, call_id: String) -> ApiResult<()> {
    s.pool.search().cancel(&id, &call_id);
    Ok(())
}

/// 重新执行只读请求，把完整的响应保存到文件，返回字节数。
#[tauri::command]
pub async fn search_save_response(
    s: S<'_>,
    id: String,
    call: ConsoleCall,
    path: String,
) -> ApiResult<u64> {
    s.pool.search().save_response(&id, call, &path).await
}

/// 只读的 GET 请求（服务器监控、索引设置等）。
#[tauri::command]
pub async fn search_get(s: S<'_>, id: String, path: String) -> ApiResult<Value> {
    s.pool.search().get(&id, &path).await
}

/// 修改文档、索引、别名等。只读连接拒绝。
#[tauri::command]
pub async fn search_exec(
    s: S<'_>,
    id: String,
    method: String,
    path: String,
    body: Option<Value>,
) -> ApiResult<Value> {
    s.pool.search().exec(&id, &method, &path, body).await
}

#[tauri::command]
pub async fn search_task_cancel(s: S<'_>, id: String, task: String) -> ApiResult<()> {
    s.pool.search().cancel_task(&id, &task).await
}
