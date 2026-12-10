//! 索引、别名和数据流列表。`_cat` 接口按列名读取（`format=json`），不依赖列的顺序。

use std::collections::{BTreeMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use super::client::SearchClient;
use crate::core::db::DbResult;

/// `_cat/indices` 要的列。
pub const INDEX_COLUMNS: &str = "health,status,index,uuid,pri,rep,docs.count,docs.deleted,store.size,pri.store.size,creation.date";

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    /// green、yellow、red，关闭的索引为空。
    pub health: String,
    /// open 或 close。
    pub status: String,
    pub uuid: String,
    pub primaries: u32,
    pub replicas: u32,
    /// 关闭的索引读不到下面这些。
    pub docs: Option<u64>,
    pub deleted: Option<u64>,
    /// 总大小（含副本，字节）。
    pub size: Option<u64>,
    pub primary_size: Option<u64>,
    /// 创建时间（毫秒时间戳）。
    pub created: Option<i64>,
    /// index.hidden 或名称以 . 开头。
    pub hidden: bool,
    /// 数据流的后备索引所属的数据流。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_stream: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AliasInfo {
    pub name: String,
    pub indices: Vec<String>,
    /// 写入时用的索引（is_write_index）。
    pub write_index: Option<String>,
    /// 有过滤条件。
    pub filtered: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataStreamInfo {
    pub name: String,
    pub timestamp_field: String,
    /// 后备索引，最后一个是写入的索引。
    pub indices: Vec<String>,
    pub generation: u64,
    /// GREEN、YELLOW、RED。
    pub status: String,
    pub template: String,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexList {
    pub indices: Vec<IndexInfo>,
    pub aliases: Vec<AliasInfo>,
    pub data_streams: Vec<DataStreamInfo>,
}

fn text(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// `_cat` 的数字列：可能是字符串、数字或 null。
fn num<T: std::str::FromStr>(v: &Value, k: &str) -> Option<T> {
    match &v[k] {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// 解析 `_cat/indices`。visible 是不含隐藏索引时列出的名称，None 表示不区分（7.7 以前没有隐藏索引）。
pub fn parse_indices(rows: &[Value], visible: Option<&HashSet<String>>) -> Vec<IndexInfo> {
    let mut out: Vec<IndexInfo> = rows
        .iter()
        .map(|r| {
            let name = text(r, "index");
            IndexInfo {
                hidden: name.starts_with('.') || visible.is_some_and(|v| !v.contains(&name)),
                health: text(r, "health"),
                status: text(r, "status"),
                uuid: text(r, "uuid"),
                primaries: num(r, "pri").unwrap_or(0),
                replicas: num(r, "rep").unwrap_or(0),
                docs: num(r, "docs.count"),
                deleted: num(r, "docs.deleted"),
                size: num(r, "store.size"),
                primary_size: num(r, "pri.store.size"),
                created: num(r, "creation.date"),
                data_stream: None,
                name,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 解析 `_cat/aliases`：同一个别名指向多个索引时合并成一项。
pub fn parse_aliases(rows: &[Value]) -> Vec<AliasInfo> {
    let mut map: BTreeMap<String, AliasInfo> = BTreeMap::new();
    for r in rows {
        let name = text(r, "alias");
        let index = text(r, "index");
        let a = map.entry(name.clone()).or_insert_with(|| AliasInfo {
            name,
            ..Default::default()
        });
        if text(r, "is_write_index") == "true" {
            a.write_index = Some(index.clone());
        }
        let filter = text(r, "filter");
        if !filter.is_empty() && filter != "-" {
            a.filtered = true;
        }
        a.indices.push(index);
    }
    let mut out: Vec<AliasInfo> = map.into_values().collect();
    for a in &mut out {
        a.indices.sort();
        a.indices.dedup();
    }
    out
}

/// 解析 `GET /_data_stream`。
pub fn parse_data_streams(v: &Value) -> Vec<DataStreamInfo> {
    let mut out: Vec<DataStreamInfo> = v["data_streams"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|d| DataStreamInfo {
            name: text(d, "name"),
            timestamp_field: d["timestamp_field"]["name"]
                .as_str()
                .unwrap_or("@timestamp")
                .to_string(),
            indices: d["indices"]
                .as_array()
                .map(|a| a.as_slice())
                .unwrap_or_default()
                .iter()
                .map(|i| text(i, "index_name"))
                .collect(),
            generation: d["generation"].as_u64().unwrap_or(0),
            status: text(d, "status"),
            template: text(d, "template"),
            hidden: d["hidden"].as_bool().unwrap_or(false),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 读出索引、别名和数据流。data_streams 为 false 时不读数据流；读取失败（没有权限等）时也当作没有。
pub async fn list(client: &SearchClient, data_streams: bool) -> DbResult<IndexList> {
    let all_path =
        format!("/_cat/indices?format=json&bytes=b&expand_wildcards=all&h={INDEX_COLUMNS}");
    let all: Vec<Value> = client.get(&all_path).await?;
    let visible: Option<HashSet<String>> = client
        .get::<Vec<Value>>("/_cat/indices?format=json&expand_wildcards=open,closed&h=index")
        .await
        .ok()
        .map(|rows| rows.iter().map(|r| text(r, "index")).collect());
    let mut indices = parse_indices(&all, visible.as_ref());
    let aliases: Vec<Value> = client
        .get("/_cat/aliases?format=json&expand_wildcards=all&h=alias,index,filter,is_write_index")
        .await
        .unwrap_or_default();
    let streams = if data_streams {
        match client
            .get::<Value>("/_data_stream?expand_wildcards=all")
            .await
        {
            Ok(v) => parse_data_streams(&v),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    for ds in &streams {
        for i in indices.iter_mut().filter(|i| ds.indices.contains(&i.name)) {
            i.data_stream = Some(ds.name.clone());
        }
    }
    Ok(IndexList {
        indices,
        aliases: parse_aliases(&aliases),
        data_streams: streams,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn indices_by_column_name() {
        let rows = vec![
            json!({"index": "logs", "health": "yellow", "status": "open", "uuid": "u1", "pri": "1", "rep": "1",
                   "docs.count": "42", "docs.deleted": "0", "store.size": "2048", "pri.store.size": "1024",
                   "creation.date": "1700000000000"}),
            json!({"status": "close", "index": "archive", "uuid": "u2", "pri": "1", "rep": "0",
                   "health": null, "docs.count": null, "store.size": null}),
            json!({"index": ".kibana_1", "health": "green", "status": "open", "pri": 1, "rep": 0, "docs.count": 3}),
            json!({"index": "ilm-history", "health": "green", "status": "open"}),
        ];
        let visible: HashSet<String> = ["logs", "archive"].iter().map(|s| s.to_string()).collect();
        let list = parse_indices(&rows, Some(&visible));
        let names: Vec<&str> = list.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, [".kibana_1", "archive", "ilm-history", "logs"]);
        let logs = &list[3];
        assert_eq!(
            (logs.docs, logs.size, logs.primary_size),
            (Some(42), Some(2048), Some(1024))
        );
        assert_eq!(logs.created, Some(1_700_000_000_000));
        assert!(!logs.hidden);
        let archive = &list[1];
        assert_eq!(
            (
                archive.status.as_str(),
                archive.docs,
                archive.health.as_str()
            ),
            ("close", None, "")
        );
        assert!(list[0].hidden && list[2].hidden);
        assert_eq!(list[0].docs, Some(3));
        // 不区分隐藏时只有 . 开头的算隐藏。
        assert!(!parse_indices(&rows, None)[2].hidden);
    }

    #[test]
    fn aliases_merged() {
        let rows = vec![
            json!({"alias": "logs", "index": "logs-2", "filter": "-", "is_write_index": "true"}),
            json!({"alias": "logs", "index": "logs-1", "filter": "-", "is_write_index": "false"}),
            json!({"alias": "errors", "index": "logs-1", "filter": "*", "is_write_index": "-"}),
        ];
        let a = parse_aliases(&rows);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].name, "errors");
        assert!(a[0].filtered);
        assert_eq!(a[1].indices, ["logs-1", "logs-2"]);
        assert_eq!(a[1].write_index.as_deref(), Some("logs-2"));
    }

    #[test]
    fn data_streams() {
        let v = json!({"data_streams": [{
            "name": "metrics-app",
            "timestamp_field": {"name": "@timestamp"},
            "indices": [{"index_name": ".ds-metrics-app-000001", "index_uuid": "x"}],
            "generation": 1,
            "status": "GREEN",
            "template": "metrics"
        }]});
        let d = parse_data_streams(&v);
        assert_eq!(d[0].indices, [".ds-metrics-app-000001"]);
        assert_eq!(
            (d[0].generation, d[0].status.as_str(), d[0].hidden),
            (1, "GREEN", false)
        );
        assert!(parse_data_streams(&json!({})).is_empty());
    }
}
