//! 筛选条件转 Query DSL，以及文档分页的请求体。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 和前一项之间的连接词。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Logic {
    #[default]
    And,
    Or,
}

/// 条件的比较方式，名称和表数据筛选的运算符一致。界面按字段类型给出可选的一部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Op {
    /// term：keyword、数字、日期、布尔、ip。
    Eq,
    Ne,
    /// terms：多个值，用逗号或换行分隔。
    In,
    /// 全文：match。
    Match,
    MatchPhrase,
    /// query_string，支持 AND、OR、通配符等语法。
    QueryString,
    /// prefix。
    StartsWith,
    Wildcard,
    Regexp,
    Gt,
    Ge,
    Lt,
    Le,
    /// 闭区间，value 和 value2 任一为空时不限制那一端。
    Between,
    /// exists。
    NotNull,
    /// 没有 exists。
    IsNull,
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
}

/// 条件树的一项：一个条件或一对括号。停用的项和没填完的条件由前端去掉。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Node {
    Rule {
        /// 和前一项之间的连接词，每层的第一项不用。
        #[serde(default)]
        join: Logic,
        #[serde(flatten)]
        rule: Rule,
    },
    Group {
        #[serde(default)]
        join: Logic,
        #[serde(default)]
        children: Vec<Node>,
    },
}

impl Node {
    fn join(&self) -> Logic {
        match self {
            Node::Rule { join, .. } | Node::Group { join, .. } => *join,
        }
    }

    fn scored(&self) -> bool {
        match self {
            Node::Rule { rule, .. } => scoring(rule.op),
            Node::Group { children, .. } => children.iter().any(Node::scored),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    /// AND 比 OR 优先，和 SQL 的 WHERE 一样。
    #[serde(default)]
    pub nodes: Vec<Node>,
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
        if let Ok(n) = v.parse::<u64>() {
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
        Op::Eq | Op::Ne => json!({ "term": { f: { "value": v() } } }),
        Op::In => json!({ "terms": { f: values(&r.ty, &r.value) } }),
        Op::Match => json!({ "match": { f: { "query": r.value } } }),
        Op::MatchPhrase => json!({ "match_phrase": { f: { "query": r.value } } }),
        Op::QueryString if f.is_empty() => {
            json!({ "query_string": { "query": r.value, "lenient": true } })
        }
        Op::QueryString => json!({ "query_string": { "query": r.value, "default_field": f } }),
        Op::StartsWith => json!({ "prefix": { f: { "value": r.value } } }),
        Op::Wildcard => json!({ "wildcard": { f: { "value": r.value } } }),
        Op::Regexp => json!({ "regexp": { f: { "value": r.value } } }),
        Op::Gt => range("gt"),
        Op::Ge => range("gte"),
        Op::Lt => range("lt"),
        Op::Le => range("lte"),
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
        Op::NotNull | Op::IsNull => json!({ "exists": { "field": f } }),
    };
    let q = match &r.nested {
        Some(path) => json!({ "nested": { "path": path, "query": q } }),
        None => q,
    };
    (q, matches!(r.op, Op::Ne | Op::IsNull))
}

/// 会影响相关度得分的条件（全文查询），放在 must 里；其余放 filter，不计分、可以缓存。
fn scoring(op: Op) -> bool {
    matches!(op, Op::Match | Op::MatchPhrase | Op::QueryString)
}

/// 用 AND 连起来的几项。
#[derive(Default)]
struct AndList {
    must: Vec<Value>,
    filter: Vec<Value>,
    must_not: Vec<Value>,
}

impl AndList {
    fn into_bool(self) -> Value {
        let mut b = serde_json::Map::new();
        for (k, list) in [
            ("must", self.must),
            ("filter", self.filter),
            ("must_not", self.must_not),
        ] {
            if !list.is_empty() {
                b.insert(k.into(), Value::Array(list));
            }
        }
        json!({ "bool": b })
    }

    /// 只有一项不取反的条件时直接用它，放在 should 里不用再包一层。
    fn into_query(mut self) -> Value {
        if self.must_not.is_empty() && self.must.len() + self.filter.len() == 1 {
            return self.must.pop().or_else(|| self.filter.pop()).unwrap();
        }
        self.into_bool()
    }
}

/// 一层条件按 OR 分开，每段是用 AND 连起来的几项；空括号跳过，每层第一项的连接词不用。
fn or_parts(nodes: &[Node]) -> Vec<AndList> {
    let mut parts: Vec<AndList> = Vec::new();
    for n in nodes {
        let (q, negate) = match n {
            Node::Rule { rule, .. } => clause(rule),
            Node::Group { children, .. } => match combine(or_parts(children)) {
                Some(q) => (q, false),
                None => continue,
            },
        };
        if parts.is_empty() || n.join() == Logic::Or {
            parts.push(AndList::default());
        }
        let p = parts.last_mut().unwrap();
        if negate {
            p.must_not.push(q);
        } else if n.scored() {
            p.must.push(q);
        } else {
            p.filter.push(q);
        }
    }
    parts
}

fn should(parts: Vec<AndList>) -> Value {
    Value::Array(parts.into_iter().map(AndList::into_query).collect())
}

fn combine(mut parts: Vec<AndList>) -> Option<Value> {
    match parts.len() {
        0 => None,
        1 => Some(parts.pop().unwrap().into_bool()),
        _ => Some(json!({ "bool": { "should": should(parts), "minimum_should_match": 1 } })),
    }
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && or_parts(&self.nodes).is_empty()
    }

    /// 有全文条件时按相关度排序才有意义。
    pub fn scored(&self) -> bool {
        !self.text.trim().is_empty() || self.nodes.iter().any(Node::scored)
    }

    /// 转成 Query DSL 的 query 部分；没有条件时为 match_all。快速搜索和条件之间是 AND。
    pub fn to_query(&self) -> Value {
        let mut parts = or_parts(&self.nodes);
        let text = self.text.trim();
        if text.is_empty() {
            return combine(parts).unwrap_or_else(|| json!({ "match_all": {} }));
        }
        let qs = json!({ "query_string": { "query": text, "lenient": true } });
        if parts.len() <= 1 {
            let mut p = parts.pop().unwrap_or_default();
            p.must.insert(0, qs);
            return p.into_bool();
        }
        json!({ "bool": { "must": [qs], "should": should(parts), "minimum_should_match": 1 } })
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
        }
    }

    fn and(rule: Rule) -> Node {
        Node::Rule {
            join: Logic::And,
            rule,
        }
    }

    fn or(rule: Rule) -> Node {
        Node::Rule {
            join: Logic::Or,
            rule,
        }
    }

    #[test]
    fn and_filters() {
        let f = Filter {
            nodes: vec![
                and(rule("status", "keyword", Op::Eq, "active")),
                and(rule("age", "integer", Op::Ge, "18")),
                and(rule("title", "text", Op::Match, "quick fox")),
                and(rule("deleted", "boolean", Op::Ne, "true")),
                and(rule("email", "keyword", Op::IsNull, "")),
                and(rule("tags", "keyword", Op::In, "a, b\nc")),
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
            nodes: vec![
                // 第一项的连接词不用。
                or(Rule {
                    nested: Some("tags".into()),
                    ..rule("tags.label", "keyword", Op::StartsWith, "re")
                }),
                or(rule("price", "double", Op::Ne, "9.5")),
                or(Rule {
                    value2: "2024-12-31".into(),
                    ..rule("created", "date", Op::Between, "2024-01-01")
                }),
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
    fn precedence_and_groups() {
        // a AND b OR (c OR d) AND NOT e：AND 先算。
        let f = Filter {
            nodes: vec![
                and(rule("a", "keyword", Op::Eq, "1")),
                and(rule("b", "text", Op::Match, "x")),
                Node::Group {
                    join: Logic::Or,
                    children: vec![
                        and(rule("c", "keyword", Op::Eq, "3")),
                        or(rule("d", "keyword", Op::Eq, "4")),
                    ],
                },
                and(rule("e", "keyword", Op::Ne, "5")),
                Node::Group {
                    join: Logic::And,
                    children: vec![],
                },
            ],
            text: String::new(),
        };
        assert!(f.scored());
        let c = json!({"bool": {"should": [
            {"term": {"c": {"value": "3"}}},
            {"term": {"d": {"value": "4"}}}
        ], "minimum_should_match": 1}});
        assert_eq!(
            f.to_query(),
            json!({"bool": {"should": [
                {"bool": {
                    "must": [{"match": {"b": {"query": "x"}}}],
                    "filter": [{"term": {"a": {"value": "1"}}}]
                }},
                {"bool": {
                    "filter": [c],
                    "must_not": [{"term": {"e": {"value": "5"}}}]
                }}
            ], "minimum_should_match": 1}})
        );

        let empty = Filter {
            nodes: vec![Node::Group {
                join: Logic::And,
                children: vec![],
            }],
            text: String::new(),
        };
        assert!(empty.is_empty());
        assert_eq!(empty.to_query(), json!({"match_all": {}}));

        let only_text = Filter {
            text: " hello ".into(),
            ..Default::default()
        };
        assert_eq!(
            only_text.to_query(),
            json!({"bool": {"must": [{"query_string": {"query": "hello", "lenient": true}}]}})
        );

        let all_fields = Filter {
            nodes: vec![and(rule("", "", Op::QueryString, "a AND b"))],
            text: String::new(),
        };
        assert_eq!(
            all_fields.to_query(),
            json!({"bool": {"must": [{"query_string": {"query": "a AND b", "lenient": true}}]}})
        );

        let parsed: Filter = serde_json::from_value(json!({"nodes": [
            {"kind": "rule", "join": "and", "field": "n", "type": "long", "op": "ge", "value": "3"},
            {"kind": "group", "join": "or", "children": [
                {"kind": "rule", "field": "s", "type": "keyword", "op": "isNull"}
            ]}
        ]}))
        .unwrap();
        assert_eq!(
            parsed.to_query(),
            json!({"bool": {"should": [
                {"range": {"n": {"gte": 3}}},
                {"bool": {"must_not": [{"exists": {"field": "s"}}]}}
            ], "minimum_should_match": 1}})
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
