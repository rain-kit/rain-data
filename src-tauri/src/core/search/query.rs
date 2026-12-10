//! 筛选条件转 Query DSL，以及文档分页的请求体。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 条件之间的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Logic {
    #[default]
    And,
    Or,
}

/// 条件的比较方式。界面按字段类型给出可选的一部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Op {
    /// term：keyword、数字、日期、布尔、ip。
    Eq,
    Neq,
    /// terms：多个值，用逗号或换行分隔。
    In,
    /// 全文：match。
    Match,
    MatchPhrase,
    /// query_string，支持 AND、OR、通配符等语法。
    QueryString,
    Prefix,
    Wildcard,
    Regexp,
    Gt,
    Gte,
    Lt,
    Lte,
    /// 闭区间，value 和 value2 任一为空时不限制那一端。
    Between,
    Exists,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub field: String,
    /// 字段类型（映射里的 type），决定值转成数字、布尔还是字符串。
    #[serde(default, rename = "type")]
    pub ty: String,
    pub op: Op,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub value2: String,
    /// 字段所在的 nested 路径，查询时包在 nested 里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested: Option<String>,
    /// 停用的条件不参与查询。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    #[serde(default)]
    pub logic: Logic,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// 快速搜索：query_string，所有字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

const NUMERIC: &[&str] = &[
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "unsigned_long",
];

/// 按字段类型转换值：数字类型能解析时用数字，布尔用 true/false，其余用字符串。
fn typed(ty: &str, v: &str) -> Value {
    let v = v.trim();
    if NUMERIC.contains(&ty) {
        if let Ok(n) = v.parse::<i64>() {
            return json!(n);
        }
        if let Ok(n) = v.parse::<f64>()
            && n.is_finite()
        {
            return json!(n);
        }
    }
    if ty == "boolean" {
        match v.to_ascii_lowercase().as_str() {
            "true" => return json!(true),
            "false" => return json!(false),
            _ => {}
        }
    }
    json!(v)
}

fn values(ty: &str, v: &str) -> Vec<Value> {
    v.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| typed(ty, s))
        .collect()
}

/// 一个条件的查询；返回 (查询, 是否取反)。取反的放进 must_not。
fn clause(r: &Rule) -> (Value, bool) {
    let f = r.field.as_str();
    let v = || typed(&r.ty, &r.value);
    let range = |op: &str| json!({ "range": { f: { op: v() } } });
    let q = match r.op {
        Op::Eq | Op::Neq => json!({ "term": { f: { "value": v() } } }),
        Op::In => json!({ "terms": { f: values(&r.ty, &r.value) } }),
        Op::Match => json!({ "match": { f: { "query": r.value } } }),
        Op::MatchPhrase => json!({ "match_phrase": { f: { "query": r.value } } }),
        Op::QueryString => json!({ "query_string": { "query": r.value, "default_field": f } }),
        Op::Prefix => json!({ "prefix": { f: { "value": r.value } } }),
        Op::Wildcard => json!({ "wildcard": { f: { "value": r.value } } }),
        Op::Regexp => json!({ "regexp": { f: { "value": r.value } } }),
        Op::Gt => range("gt"),
        Op::Gte => range("gte"),
        Op::Lt => range("lt"),
        Op::Lte => range("lte"),
        Op::Between => {
            let mut b = serde_json::Map::new();
            if !r.value.trim().is_empty() {
                b.insert("gte".into(), typed(&r.ty, &r.value));
            }
            if !r.value2.trim().is_empty() {
                b.insert("lte".into(), typed(&r.ty, &r.value2));
            }
            json!({ "range": { f: b } })
        }
        Op::Exists | Op::Missing => json!({ "exists": { "field": f } }),
    };
    let q = match &r.nested {
        Some(path) => json!({ "nested": { "path": path, "query": q } }),
        None => q,
    };
    (q, matches!(r.op, Op::Neq | Op::Missing))
}

/// 会影响相关度得分的条件（全文查询），放在 must 里；其余放 filter，不计分、可以缓存。
fn scoring(op: Op) -> bool {
    matches!(op, Op::Match | Op::MatchPhrase | Op::QueryString)
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.rules.iter().all(|r| r.disabled)
    }

    /// 有全文条件时按相关度排序才有意义。
    pub fn scored(&self) -> bool {
        !self.text.trim().is_empty() || self.rules.iter().any(|r| !r.disabled && scoring(r.op))
    }

    /// 转成 Query DSL 的 query 部分；没有条件时为 match_all。
    pub fn to_query(&self) -> Value {
        if self.is_empty() {
            return json!({ "match_all": {} });
        }
        let mut must = Vec::new();
        let mut filter = Vec::new();
        let mut must_not = Vec::new();
        let mut should = Vec::new();
        if !self.text.trim().is_empty() {
            must.push(json!({ "query_string": { "query": self.text.trim(), "lenient": true } }));
        }
        for r in self.rules.iter().filter(|r| !r.disabled) {
            let (q, negate) = clause(r);
            match self.logic {
                Logic::And if negate => must_not.push(q),
                Logic::And if scoring(r.op) => must.push(q),
                Logic::And => filter.push(q),
                Logic::Or if negate => should.push(json!({ "bool": { "must_not": [q] } })),
                Logic::Or => should.push(q),
            }
        }
        let mut b = serde_json::Map::new();
        for (k, list) in [("must", must), ("filter", filter), ("must_not", must_not)] {
            if !list.is_empty() {
                b.insert(k.into(), Value::Array(list));
            }
        }
        if !should.is_empty() {
            b.insert("should".into(), Value::Array(should));
            b.insert("minimum_should_match".into(), json!(1));
        }
        json!({ "bool": b })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortKey {
    pub field: String,
    #[serde(default)]
    pub desc: bool,
}

/// 分页方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Paging {
    /// PIT + search_after。shard_doc 为 false 时用 _id 作为最后的排序。
    Pit {
        id: String,
        keep_alive: String,
        shard_doc: bool,
        after: Option<Vec<Value>>,
    },
    /// from + size。
    From(u64),
}

/// 一页文档的请求体。query 为 None 时查全部；source 为 None 时取完整 _source。
/// track_total 为 None 时精确计数，否则最多数到这个数。
pub fn page_body(
    query: Option<&Value>,
    sort: &[SortKey],
    scored: bool,
    source: Option<&[String]>,
    size: u32,
    paging: &Paging,
    track_total: Option<u64>,
) -> Value {
    let mut body = serde_json::Map::new();
    body.insert("size".into(), json!(size));
    body.insert(
        "query".into(),
        query.cloned().unwrap_or_else(|| json!({ "match_all": {} })),
    );
    body.insert("seq_no_primary_term".into(), json!(true));
    body.insert("version".into(), json!(true));
    body.insert(
        "track_total_hits".into(),
        match track_total {
            Some(n) => json!(n),
            None => json!(true),
        },
    );
    if let Some(fields) = source {
        body.insert("_source".into(), json!(fields));
    }
    let mut keys: Vec<Value> = sort
        .iter()
        .map(|k| json!({ k.field.clone(): { "order": if k.desc { "desc" } else { "asc" } } }))
        .collect();
    match paging {
        Paging::Pit {
            id,
            keep_alive,
            shard_doc,
            after,
        } => {
            if keys.is_empty() && scored {
                keys.push(json!({ "_score": { "order": "desc" } }));
            }
            let tie = if *shard_doc { "_shard_doc" } else { "_id" };
            if !sort.iter().any(|k| k.field == tie) {
                keys.push(json!({ tie: { "order": "asc" } }));
            }
            body.insert("pit".into(), json!({ "id": id, "keep_alive": keep_alive }));
            if let Some(a) = after {
                body.insert("search_after".into(), json!(a));
            }
            if keys.iter().any(|k| k.get("_score").is_some()) {
                body.insert("track_scores".into(), json!(true));
            }
        }
        Paging::From(from) => {
            body.insert("from".into(), json!(from));
        }
    }
    if !keys.is_empty() {
        body.insert("sort".into(), Value::Array(keys));
    }
    Value::Object(body)
}

/// 响应里的总数：7.0 起是 { value, relation }，rest_total_hits_as_int 时是数字。返回 (数量, 是否精确)。
pub fn total(resp: &Value) -> (u64, bool) {
    let t = &resp["hits"]["total"];
    match t {
        Value::Number(n) => (n.as_u64().unwrap_or(0), true),
        _ => (
            t["value"].as_u64().unwrap_or(0),
            t["relation"].as_str().unwrap_or("eq") == "eq",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(field: &str, ty: &str, op: Op, value: &str) -> Rule {
        Rule {
            field: field.into(),
            ty: ty.into(),
            op,
            value: value.into(),
            value2: String::new(),
            nested: None,
            disabled: false,
        }
    }

    #[test]
    fn and_filters() {
        let f = Filter {
            logic: Logic::And,
            rules: vec![
                rule("status", "keyword", Op::Eq, "active"),
                rule("age", "integer", Op::Gte, "18"),
                rule("title", "text", Op::Match, "quick fox"),
                rule("deleted", "boolean", Op::Neq, "true"),
                rule("email", "keyword", Op::Missing, ""),
                rule("tags", "keyword", Op::In, "a, b\nc"),
                Rule {
                    disabled: true,
                    ..rule("x", "keyword", Op::Eq, "1")
                },
            ],
            text: String::new(),
        };
        assert!(f.scored());
        assert_eq!(
            f.to_query(),
            json!({"bool": {
                "must": [{"match": {"title": {"query": "quick fox"}}}],
                "filter": [
                    {"term": {"status": {"value": "active"}}},
                    {"range": {"age": {"gte": 18}}},
                    {"terms": {"tags": ["a", "b", "c"]}}
                ],
                "must_not": [
                    {"term": {"deleted": {"value": true}}},
                    {"exists": {"field": "email"}}
                ]
            }})
        );
    }

    #[test]
    fn or_and_nested() {
        let f = Filter {
            logic: Logic::Or,
            rules: vec![
                Rule {
                    nested: Some("tags".into()),
                    ..rule("tags.label", "keyword", Op::Prefix, "re")
                },
                rule("price", "double", Op::Neq, "9.5"),
                Rule {
                    value2: "2024-12-31".into(),
                    ..rule("created", "date", Op::Between, "2024-01-01")
                },
            ],
            text: "error".into(),
        };
        assert_eq!(
            f.to_query(),
            json!({"bool": {
                "must": [{"query_string": {"query": "error", "lenient": true}}],
                "should": [
                    {"nested": {"path": "tags", "query": {"prefix": {"tags.label": {"value": "re"}}}}},
                    {"bool": {"must_not": [{"term": {"price": {"value": 9.5}}}]}},
                    {"range": {"created": {"gte": "2024-01-01", "lte": "2024-12-31"}}}
                ],
                "minimum_should_match": 1
            }})
        );
    }

    #[test]
    fn empty_and_typed_values() {
        assert_eq!(Filter::default().to_query(), json!({"match_all": {}}));
        assert_eq!(typed("long", "12"), json!(12));
        assert_eq!(typed("long", "abc"), json!("abc"));
        assert_eq!(typed("keyword", "12"), json!("12"));
        assert_eq!(typed("boolean", "FALSE"), json!(false));
    }

    #[test]
    fn pit_page() {
        let sort = vec![SortKey {
            field: "created".into(),
            desc: true,
        }];
        let paging = Paging::Pit {
            id: "p1".into(),
            keep_alive: "5m".into(),
            shard_doc: true,
            after: Some(vec![json!(1700000000000i64), json!(42)]),
        };
        let b = page_body(None, &sort, false, None, 50, &paging, Some(10000));
        assert_eq!(b["pit"], json!({"id": "p1", "keep_alive": "5m"}));
        assert_eq!(
            b["sort"],
            json!([{"created": {"order": "desc"}}, {"_shard_doc": {"order": "asc"}}])
        );
        assert_eq!(b["search_after"], json!([1700000000000i64, 42]));
        assert_eq!(b["track_total_hits"], json!(10000));
        assert!(b.get("from").is_none());

        let paging = Paging::Pit {
            id: "p1".into(),
            keep_alive: "5m".into(),
            shard_doc: false,
            after: None,
        };
        let b = page_body(None, &[], true, Some(&["a".into()]), 20, &paging, None);
        assert_eq!(
            b["sort"],
            json!([{"_score": {"order": "desc"}}, {"_id": {"order": "asc"}}])
        );
        assert_eq!(b["track_total_hits"], json!(true));
        assert_eq!(b["_source"], json!(["a"]));
        assert_eq!(b["track_scores"], json!(true));
    }

    #[test]
    fn from_page_and_total() {
        let b = page_body(None, &[], false, None, 20, &Paging::From(40), Some(10000));
        assert_eq!(b["from"], json!(40));
        assert!(b.get("sort").is_none());
        assert_eq!(
            total(&json!({"hits": {"total": {"value": 10000, "relation": "gte"}}})),
            (10000, false)
        );
        assert_eq!(total(&json!({"hits": {"total": 7}})), (7, true));
    }
}
