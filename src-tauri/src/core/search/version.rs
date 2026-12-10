//! 识别服务器：从 `GET /` 读出发行版和版本，结合 `GET /_xpack` 和已安装的插件算出可用的功能。
//!
//! | 功能 | Elasticsearch | OpenSearch |
//! | --- | --- | --- |
//! | PIT | 7.10，默认发行版，`/{index}/_pit` | 2.4，`/{index}/_search/point_in_time` |
//! | `_shard_doc` 排序 | 7.12 | 3.3 |
//! | 数据流 | 7.9，默认发行版 | 1.0 |
//! | flattened 类型 | 7.3，默认发行版 | 无 |
//! | SQL | 默认发行版且 `_xpack` 里可用 | 安装了 opensearch-sql 插件 |
//! | PPL | 无 | 安装了 opensearch-sql 插件 |
//! | ES\|QL | 8.11 | 无 |
//! | 客户端断开时取消搜索 | 7.4 | 1.0 |

use serde::Serialize;
use serde_json::Value;

use crate::core::db::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Distribution {
    Elasticsearch,
    Opensearch,
}

impl Distribution {
    pub fn kind(self) -> DbKind {
        match self {
            Distribution::Elasticsearch => DbKind::Elasticsearch,
            Distribution::Opensearch => DbKind::Opensearch,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Distribution::Elasticsearch => "Elasticsearch",
            Distribution::Opensearch => "OpenSearch",
        }
    }
}

/// `GET /` 的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub distribution: Distribution,
    pub number: String,
    pub version: (u32, u32, u32),
    /// Elasticsearch 的 build_flavor：default 或 oss（7.10.2 之后没有 oss 版）；OpenSearch 为空。
    pub flavor: String,
    pub cluster_name: String,
    pub cluster_uuid: String,
}

impl Root {
    fn at_least(&self, major: u32, minor: u32) -> bool {
        (self.version.0, self.version.1) >= (major, minor)
    }

    fn es(&self) -> bool {
        self.distribution == Distribution::Elasticsearch
    }

    /// 带 X-Pack 的默认发行版。
    fn default_flavor(&self) -> bool {
        self.es() && self.flavor != "oss"
    }
}

/// 不支持的服务器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootError {
    /// 响应不是 Elasticsearch 或 OpenSearch。
    NotSearch,
    /// Elasticsearch 7.0 以前的版本。
    TooOld(String),
}

/// 解析 `GET /`。product 是响应头 X-Elastic-Product（7.14 起有）。
pub fn parse_root(v: &Value, product: Option<&str>) -> Result<Root, RootError> {
    let ver = &v["version"];
    let number = ver["number"]
        .as_str()
        .ok_or(RootError::NotSearch)?
        .to_string();
    let distribution = if ver["distribution"].as_str() == Some("opensearch") {
        Distribution::Opensearch
    } else if product == Some("Elasticsearch")
        || v["tagline"].as_str() == Some("You Know, for Search")
        || ver["build_flavor"].is_string()
    {
        Distribution::Elasticsearch
    } else {
        return Err(RootError::NotSearch);
    };
    let mut parts = number
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    let version = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    if distribution == Distribution::Elasticsearch && version.0 < 7 {
        return Err(RootError::TooOld(number));
    }
    let flavor = match distribution {
        Distribution::Elasticsearch => ver["build_flavor"]
            .as_str()
            .unwrap_or("default")
            .to_string(),
        Distribution::Opensearch => String::new(),
    };
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Ok(Root {
        distribution,
        number,
        version,
        flavor,
        cluster_name: s("cluster_name"),
        cluster_uuid: s("cluster_uuid"),
    })
}

/// `GET /_xpack` 里用到的部分。OSS 版返回 400，这时为 None。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XPack {
    pub sql: bool,
    pub security: bool,
}

pub fn parse_xpack(v: &Value) -> XPack {
    let on = |name: &str| {
        let f = &v["features"][name];
        f["available"].as_bool().unwrap_or(false) && f["enabled"].as_bool().unwrap_or(true)
    };
    XPack {
        sql: on("sql"),
        security: on("security"),
    }
}

/// 版本决定的功能，界面和请求据此选择写法。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    /// 有 PIT：分页用 PIT + search_after，没有时用 from + size，不能超过 index.max_result_window。
    pub pit: bool,
    /// PIT 分页可以用 `_shard_doc` 作为最后的排序，没有时用 `_id`。
    pub shard_doc: bool,
    pub data_streams: bool,
    pub flattened: bool,
    pub sql: bool,
    pub ppl: bool,
    pub esql: bool,
    /// 能用 API Key 认证（Elasticsearch 开启了安全功能）。
    pub api_key: bool,
    /// 客户端断开时服务器会取消搜索；没有时停止请求后还要调用 `_tasks/_cancel`。
    pub cancel_on_close: bool,
    /// 开启了认证和权限（X-Pack security 或 OpenSearch security 插件）。
    pub security: bool,
}

/// plugins 是 `_cat/plugins` 的 component 列，只对 OpenSearch 有用。
pub fn features(root: &Root, xpack: Option<XPack>, plugins: &[String]) -> Features {
    let has_plugin = |name: &str| plugins.iter().any(|p| p == name);
    match root.distribution {
        Distribution::Elasticsearch => {
            let x = if root.default_flavor() { xpack } else { None };
            Features {
                pit: x.is_some() && root.at_least(7, 10),
                shard_doc: root.at_least(7, 12),
                data_streams: x.is_some() && root.at_least(7, 9),
                flattened: x.is_some() && root.at_least(7, 3),
                sql: x.is_some_and(|x| x.sql),
                ppl: false,
                esql: x.is_some() && root.at_least(8, 11),
                api_key: x.is_some_and(|x| x.security),
                cancel_on_close: root.at_least(7, 4),
                security: x.is_some_and(|x| x.security),
            }
        }
        Distribution::Opensearch => Features {
            pit: root.at_least(2, 4),
            shard_doc: root.at_least(3, 3),
            data_streams: true,
            flattened: false,
            sql: has_plugin("opensearch-sql"),
            ppl: has_plugin("opensearch-sql"),
            esql: false,
            api_key: false,
            cancel_on_close: true,
            security: has_plugin("opensearch-security"),
        },
    }
}

/// 打开连接时识别出的服务器。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchInfo {
    pub distribution: Distribution,
    pub version: String,
    pub major: u32,
    pub minor: u32,
    /// default 或 oss；OpenSearch 为空。
    pub flavor: String,
    pub cluster_name: String,
    pub cluster_uuid: String,
    pub features: Features,
}

impl SearchInfo {
    pub fn new(root: &Root, features: Features) -> Self {
        SearchInfo {
            distribution: root.distribution,
            version: root.number.clone(),
            major: root.version.0,
            minor: root.version.1,
            flavor: root.flavor.clone(),
            cluster_name: root.cluster_name.clone(),
            cluster_uuid: root.cluster_uuid.clone(),
            features,
        }
    }

    /// 显示用的版本，如 “Elasticsearch 8.15.0”、“Elasticsearch 7.10.2 (OSS)”。
    pub fn display(&self) -> String {
        let oss = if self.flavor == "oss" { " (OSS)" } else { "" };
        format!("{} {}{oss}", self.distribution.label(), self.version)
    }

    /// 打开 PIT 的路径（带 keep_alive）。
    pub fn pit_open_path(&self, index: &str, keep_alive: &str) -> String {
        match self.distribution {
            Distribution::Elasticsearch => format!("/{index}/_pit?keep_alive={keep_alive}"),
            Distribution::Opensearch => {
                format!("/{index}/_search/point_in_time?keep_alive={keep_alive}")
            }
        }
    }

    /// 打开 PIT 的响应里的 ID。
    pub fn pit_id(&self, v: &Value) -> Option<String> {
        let key = match self.distribution {
            Distribution::Elasticsearch => "id",
            Distribution::Opensearch => "pit_id",
        };
        v[key].as_str().map(str::to_string)
    }

    /// 关闭 PIT 的路径和请求体。
    pub fn pit_close(&self, id: &str) -> (&'static str, Value) {
        match self.distribution {
            Distribution::Elasticsearch => ("/_pit", serde_json::json!({ "id": id })),
            Distribution::Opensearch => (
                "/_search/point_in_time",
                serde_json::json!({ "pit_id": [id] }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn es(number: &str, flavor: &str) -> Value {
        json!({
            "name": "node-1",
            "cluster_name": "docker-cluster",
            "cluster_uuid": "abc",
            "version": {
                "number": number,
                "build_flavor": flavor,
                "build_type": "docker",
                "lucene_version": "9.11.1",
                "minimum_wire_compatibility_version": "7.17.0",
                "minimum_index_compatibility_version": "7.0.0"
            },
            "tagline": "You Know, for Search"
        })
    }

    fn os(number: &str) -> Value {
        json!({
            "name": "opensearch-node1",
            "cluster_name": "opensearch-cluster",
            "cluster_uuid": "def",
            "version": {
                "distribution": "opensearch",
                "number": number,
                "build_type": "tar",
                "lucene_version": "9.7.0",
                "minimum_wire_compatibility_version": "7.10.0",
                "minimum_index_compatibility_version": "7.0.0"
            },
            "tagline": "The OpenSearch Project: https://opensearch.org/"
        })
    }

    const XPACK_ALL: XPack = XPack {
        sql: true,
        security: true,
    };

    #[test]
    fn elasticsearch_versions() {
        let r = parse_root(&es("8.15.0", "default"), Some("Elasticsearch")).unwrap();
        assert_eq!(r.distribution, Distribution::Elasticsearch);
        assert_eq!(r.version, (8, 15, 0));
        let f = features(&r, Some(XPACK_ALL), &[]);
        assert!(
            f.pit && f.shard_doc && f.data_streams && f.flattened && f.sql && f.esql && f.api_key
        );
        assert_eq!(SearchInfo::new(&r, f).display(), "Elasticsearch 8.15.0");

        let r = parse_root(&es("7.17.24", "default"), None).unwrap();
        let f = features(
            &r,
            Some(XPack {
                sql: true,
                security: false,
            }),
            &[],
        );
        assert!(f.pit && f.shard_doc && f.sql && !f.esql && !f.api_key && !f.security);

        let r = parse_root(&es("7.11.2", "default"), None).unwrap();
        let f = features(&r, Some(XPACK_ALL), &[]);
        assert!(f.pit && !f.shard_doc);

        let r = parse_root(&es("7.9.3", "default"), None).unwrap();
        let f = features(&r, Some(XPACK_ALL), &[]);
        assert!(!f.pit && f.data_streams && f.flattened);

        let r = parse_root(&es("7.0.1", "default"), None).unwrap();
        let f = features(&r, Some(XPACK_ALL), &[]);
        assert!(!f.pit && !f.data_streams && !f.flattened && !f.cancel_on_close && f.sql);
    }

    #[test]
    fn elasticsearch_oss() {
        let r = parse_root(&es("7.10.2", "oss"), None).unwrap();
        assert_eq!(r.flavor, "oss");
        let f = features(&r, None, &[]);
        assert!(!f.pit && !f.data_streams && !f.sql && !f.flattened && !f.shard_doc);
        assert!(f.cancel_on_close);
        assert_eq!(
            SearchInfo::new(&r, f).display(),
            "Elasticsearch 7.10.2 (OSS)"
        );
        // OSS 版即使读到 _xpack 也不算。
        assert!(!features(&r, Some(XPACK_ALL), &[]).sql);
    }

    #[test]
    fn opensearch_versions() {
        let plugins = vec![
            "opensearch-sql".to_string(),
            "opensearch-security".to_string(),
        ];
        let r = parse_root(&os("2.17.1"), None).unwrap();
        assert_eq!(r.distribution, Distribution::Opensearch);
        let f = features(&r, None, &plugins);
        assert!(
            f.pit && !f.shard_doc && f.sql && f.ppl && f.security && f.data_streams && !f.api_key
        );
        let info = SearchInfo::new(&r, f);
        assert_eq!(info.display(), "OpenSearch 2.17.1");
        assert_eq!(
            info.pit_open_path("logs", "5m"),
            "/logs/_search/point_in_time?keep_alive=5m"
        );
        assert_eq!(info.pit_id(&json!({"pit_id": "x"})).as_deref(), Some("x"));

        let r = parse_root(&os("2.3.0"), None).unwrap();
        assert!(!features(&r, None, &[]).pit);
        let r = parse_root(&os("1.3.20"), None).unwrap();
        let f = features(&r, None, &[]);
        assert!(!f.pit && !f.sql && f.cancel_on_close);
        let r = parse_root(&os("3.3.0"), None).unwrap();
        assert!(features(&r, None, &[]).shard_doc);
    }

    #[test]
    fn opensearch_compat_mode() {
        // compatibility.override_main_response_version 打开时版本号报成 7.10.2，distribution 仍是 opensearch。
        let mut v = os("2.11.0");
        v["version"]["number"] = json!("7.10.2");
        assert_eq!(
            parse_root(&v, None).unwrap().distribution,
            Distribution::Opensearch
        );
    }

    #[test]
    fn rejected() {
        assert_eq!(
            parse_root(&es("6.8.23", "default"), None),
            Err(RootError::TooOld("6.8.23".into()))
        );
        assert_eq!(
            parse_root(&json!({"ok": true}), None),
            Err(RootError::NotSearch)
        );
        assert_eq!(
            parse_root(&json!({"version": {"number": "1.0"}}), None),
            Err(RootError::NotSearch)
        );
    }

    #[test]
    fn xpack_info() {
        let v = json!({
            "build": {},
            "features": {
                "security": {"available": true, "enabled": false},
                "sql": {"available": true, "enabled": true}
            }
        });
        assert_eq!(
            parse_xpack(&v),
            XPack {
                sql: true,
                security: false
            }
        );
    }
}
