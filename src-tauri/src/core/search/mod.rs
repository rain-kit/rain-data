//! 搜索引擎（Elasticsearch 7.0 起、OpenSearch 1.0 起）：共用一个 HTTP 客户端，按版本选择请求的写法。
//! 不依赖 Tauri，连接、缓存和取消在 `service::search`。

pub mod aws;
pub mod bulk;
pub mod cat;
pub mod client;
pub mod console;
pub mod mapping;
pub mod query;
pub mod version;

pub use client::{Auth, Body, Response, SearchClient};
pub use version::{Distribution, Features, RootError, SearchInfo};

use reqwest::Method;
use serde_json::Value;

use crate::core::db::DbError;

pub enum IdentifyError {
    Db(DbError),
    Unsupported(RootError),
}

/// 识别服务器：读 `GET /`，Elasticsearch 默认发行版再读 `GET /_xpack`，OpenSearch 读已安装的插件。
pub async fn identify(client: &SearchClient) -> Result<SearchInfo, IdentifyError> {
    let r = client
        .send(
            Method::GET,
            "/",
            Body::None,
            None,
            Some(client::DEFAULT_TIMEOUT),
            Some(1 << 20),
        )
        .await
        .map_err(IdentifyError::Db)?;
    if !r.ok() {
        return Err(IdentifyError::Db(r.error()));
    }
    let v: Value = r
        .json()
        .map_err(|_| IdentifyError::Unsupported(RootError::NotSearch))?;
    let root = version::parse_root(&v, r.product.as_deref()).map_err(IdentifyError::Unsupported)?;
    let xpack = if root.distribution == Distribution::Elasticsearch && root.flavor != "oss" {
        match client
            .send(
                Method::GET,
                "/_xpack",
                Body::None,
                None,
                Some(client::DEFAULT_TIMEOUT),
                None,
            )
            .await
        {
            Ok(r) if r.ok() => r.json::<Value>().ok().map(|v| version::parse_xpack(&v)),
            // 没有权限读 _xpack 时说明开启了安全功能，其他功能按默认发行版都有。
            Ok(r) if r.status == 403 => Some(version::XPack {
                sql: true,
                security: true,
            }),
            _ => None,
        }
    } else {
        None
    };
    let plugins: Vec<String> = if root.distribution == Distribution::Opensearch {
        client
            .get::<Vec<Value>>("/_cat/plugins?format=json&h=component")
            .await
            .map(|rows| {
                rows.iter()
                    .filter_map(|r| r["component"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(SearchInfo::new(
        &root,
        version::features(&root, xpack, &plugins),
    ))
}
