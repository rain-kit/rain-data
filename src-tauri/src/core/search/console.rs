//! 控制台：把编辑器里的文本拆成一个个请求，判断请求是否只读。
//!
//! 写法：一行 `方法 路径`，下面跟 JSON 请求体，直到下一个请求行。`#` 或 `//` 开头的行是注释；
//! 请求体里可以用 `"""` 包住多行字符串（转成 JSON 字符串）。`_bulk`、`_msearch` 的请求体是多个 JSON，
//! 发送前每个压成一行。位置都是 UTF-16 偏移。

use serde::Serialize;
use serde_json::Value;

const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleRequest {
    pub method: String,
    /// 以 / 开头，可以带查询参数。
    pub path: String,
    /// 发送的请求体：普通请求是原文（三引号已转换），NDJSON 每个 JSON 一行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub ndjson: bool,
    /// 请求在编辑器里的范围（UTF-16 偏移），从请求行开头到请求体最后一个非空行的末尾。
    pub from: usize,
    pub to: usize,
    /// 请求行所在的行号（从 0 开始）。
    pub line: usize,
    /// 只读请求：只读连接只能执行这些，生产环境执行其他请求前要确认。
    pub read: bool,
    /// 删除索引的请求（`DELETE /索引名`），要输入索引名确认。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_index: Option<String>,
    /// 请求体不是有效的 JSON 时的原因，这种请求不发送。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 请求行：返回 (方法, 路径)。
fn request_line(line: &str) -> Option<(String, String)> {
    let t = line.trim();
    let (m, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
    let m = m.to_ascii_uppercase();
    if !METHODS.contains(&m.as_str()) {
        return None;
    }
    let path = rest.trim();
    if path.is_empty() || path.starts_with('{') {
        return None;
    }
    let path = path.split_whitespace().next().unwrap_or_default();
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    Some((m, path))
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with("//")
}

/// 请求体是 NDJSON 的接口。
pub fn is_ndjson(path: &str) -> bool {
    let p = path.split('?').next().unwrap_or_default();
    p.split('/').any(|s| s == "_bulk" || s == "_msearch")
}

/// 三引号字符串转成 JSON 字符串。
fn triple_quotes(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(a) = rest.find(r#"""""#) {
        out.push_str(&rest[..a]);
        let after = &rest[a + 3..];
        match after.find(r#"""""#) {
            Some(b) => {
                out.push_str(&Value::String(after[..b].to_string()).to_string());
                rest = &after[b + 3..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// 整理请求体：NDJSON 把每个 JSON 压成一行；普通请求检查是不是一个 JSON。
fn prepare_body(text: &str, ndjson: bool) -> (String, Option<String>) {
    let text = triple_quotes(text);
    if ndjson {
        let mut lines = Vec::new();
        for v in serde_json::Deserializer::from_str(&text).into_iter::<Value>() {
            match v {
                Ok(v) => lines.push(v.to_string()),
                Err(e) => return (text, Some(e.to_string())),
            }
        }
        let mut out = lines.join("\n");
        out.push('\n');
        return (out, None);
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(_) => (text, None),
        Err(e) => (text, Some(e.to_string())),
    }
}

/// 拆分控制台文本。
pub fn split(text: &str) -> Vec<ConsoleRequest> {
    struct Pending {
        method: String,
        path: String,
        line: usize,
        from: usize,
        to: usize,
        body: Vec<String>,
    }
    let mut out = Vec::new();
    let mut cur: Option<Pending> = None;
    let mut pos = 0usize;
    let mut in_triple = false;
    let finish = |p: Pending, out: &mut Vec<ConsoleRequest>| {
        let raw = p.body.join("\n");
        let ndjson = is_ndjson(&p.path);
        let (body, error) = if raw.trim().is_empty() {
            (None, None)
        } else {
            let (b, e) = prepare_body(raw.trim(), ndjson);
            (Some(b), e)
        };
        out.push(ConsoleRequest {
            read: is_read(&p.method, &p.path),
            delete_index: delete_index(&p.method, &p.path),
            method: p.method,
            path: p.path,
            body,
            ndjson,
            from: p.from,
            to: p.to,
            line: p.line,
            error,
        });
    };
    for (no, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let len = line.encode_utf16().count();
        let start = pos;
        pos += raw_line.encode_utf16().count() + 1;
        if !in_triple {
            if let Some((method, path)) = request_line(line) {
                if let Some(p) = cur.take() {
                    finish(p, &mut out);
                }
                cur = Some(Pending {
                    method,
                    path,
                    line: no,
                    from: start + (len - line.trim_start().encode_utf16().count()),
                    to: start + line.trim_end().encode_utf16().count(),
                    body: Vec::new(),
                });
                continue;
            }
            if is_comment(line) {
                continue;
            }
        }
        if line.matches(r#"""""#).count() % 2 == 1 {
            in_triple = !in_triple;
        }
        if let Some(p) = cur.as_mut() {
            if !line.trim().is_empty() {
                p.to = start + line.trim_end().encode_utf16().count();
            }
            p.body.push(line.to_string());
        }
    }
    if let Some(p) = cur.take() {
        finish(p, &mut out);
    }
    out
}

/// 光标所在的请求：光标在某个请求的范围内，或在它和下一个请求之间。
pub fn at(requests: &[ConsoleRequest], cursor: usize) -> Option<&ConsoleRequest> {
    requests.iter().rev().find(|r| r.from <= cursor)
}

fn segments(path: &str) -> Vec<&str> {
    path.split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .filter(|s| !s.is_empty())
        .collect()
}

fn ends_with(segs: &[&str], tail: &[&str]) -> bool {
    segs.len() >= tail.len() && segs[segs.len() - tail.len()..] == *tail
}

/// 只读的 POST：搜索、计数、SQL、PIT 和滚动等，不修改数据。
const READ_POST: &[&[&str]] = &[
    &["_search"],
    &["_msearch"],
    &["_count"],
    &["_field_caps"],
    &["_mget"],
    &["_mtermvectors"],
    &["_analyze"],
    &["_sql"],
    &["_sql", "translate"],
    &["_sql", "close"],
    &["_ppl"],
    &["_query"],
    &["_search", "point_in_time"],
    &["_pit"],
    &["_search", "scroll"],
    &["_search", "template"],
    &["_msearch", "template"],
    &["_render", "template"],
    &["_validate", "query"],
    &["_eql", "search"],
    &["_async_search"],
    &["_cluster", "allocation", "explain"],
];

/// 只读的 DELETE：释放 PIT 和滚动上下文。
const READ_DELETE: &[&[&str]] = &[
    &["_pit"],
    &["_search", "point_in_time"],
    &["_search", "scroll"],
];

/// 请求是否只读。GET、HEAD 都是只读；POST 和 DELETE 只有搜索类接口算只读。
pub fn is_read(method: &str, path: &str) -> bool {
    let m = method.to_ascii_uppercase();
    if m == "GET" || m == "HEAD" {
        return true;
    }
    let segs = segments(path);
    match m.as_str() {
        "POST" => {
            READ_POST.iter().any(|t| ends_with(&segs, t))
                || segs.len() >= 2 && ["_explain", "_termvectors"].contains(&segs[segs.len() - 2])
        }
        "DELETE" => {
            READ_DELETE.iter().any(|t| ends_with(&segs, t))
                || segs.len() >= 3 && segs[segs.len() - 3..segs.len() - 1] == ["_search", "scroll"]
        }
        _ => false,
    }
}

/// `DELETE /索引名` 删除的索引（可以是逗号分隔或通配符），其他请求为 None。
pub fn delete_index(method: &str, path: &str) -> Option<String> {
    if !method.eq_ignore_ascii_case("DELETE") {
        return None;
    }
    match segments(path).as_slice() {
        [index] if !index.starts_with('_') || &index[..] == "_all" => Some(index.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(text: &str, from: usize, to: usize) -> String {
        let u: Vec<u16> = text.encode_utf16().collect();
        String::from_utf16(&u[from..to]).unwrap()
    }

    #[test]
    fn split_requests() {
        let text = "# 注释\nGET _cat/indices?v\n\nPOST /logs/_search\n{\n  \"query\": {\"match_all\": {}}\n}\n\n// another\nDELETE logs\n";
        let r = split(text);
        assert_eq!(r.len(), 3);
        assert_eq!(
            (
                r[0].method.as_str(),
                r[0].path.as_str(),
                r[0].body.is_none()
            ),
            ("GET", "/_cat/indices?v", true)
        );
        assert_eq!(r[0].line, 1);
        assert_eq!(slice(text, r[0].from, r[0].to), "GET _cat/indices?v");
        assert_eq!(r[1].path, "/logs/_search");
        assert_eq!(
            r[1].body.as_deref(),
            Some("{\n  \"query\": {\"match_all\": {}}\n}")
        );
        assert!(r[1].read && r[1].error.is_none());
        assert_eq!(
            slice(text, r[1].from, r[1].to),
            "POST /logs/_search\n{\n  \"query\": {\"match_all\": {}}\n}"
        );
        assert_eq!(r[2].delete_index.as_deref(), Some("logs"));
        assert_eq!(delete_index("DELETE", "/_all").as_deref(), Some("_all"));
        assert_eq!(delete_index("DELETE", "/_pit"), None);
        assert!(!r[2].read);
        assert_eq!(at(&r, r[1].to + 2).unwrap().line, 3);
        assert!(at(&r, 0).is_none());
    }

    #[test]
    fn utf16_ranges() {
        let text = "# 中文😀\nget idx/_doc/1\n";
        let r = split(text);
        let u16: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&u16[r[0].from..r[0].to]).unwrap(),
            "get idx/_doc/1"
        );
        assert_eq!(r[0].method, "GET");
    }

    #[test]
    fn ndjson_and_triple_quotes() {
        let text = "POST _bulk\n{\"index\": {\"_index\": \"a\"}}\n{\n  \"x\": 1\n}\n\nPOST a/_search\n{\"query\": {\"query_string\": {\"query\": \"\"\"say \"hi\"\n  now\"\"\"}}}\n";
        let r = split(text);
        assert!(r[0].ndjson);
        assert_eq!(
            r[0].body.as_deref(),
            Some("{\"index\":{\"_index\":\"a\"}}\n{\"x\":1}\n")
        );
        assert!(!r[0].read);
        let v: Value = serde_json::from_str(r[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(v["query"]["query_string"]["query"], "say \"hi\"\n  now");
    }

    #[test]
    fn invalid_body() {
        let r = split("PUT idx\n{ \"settings\": \n");
        assert!(r[0].error.is_some());
    }

    #[test]
    fn read_rules() {
        for (m, p) in [
            ("GET", "/_cluster/health"),
            ("HEAD", "/idx"),
            ("POST", "/idx/_search?size=1"),
            ("POST", "/_msearch"),
            ("POST", "/idx/_count"),
            ("POST", "/_sql?format=txt"),
            ("POST", "/_plugins/_sql"),
            ("POST", "/_plugins/_ppl"),
            ("POST", "/_query"),
            ("POST", "/idx/_pit?keep_alive=1m"),
            ("POST", "/idx/_search/point_in_time?keep_alive=1m"),
            ("POST", "/_search/scroll"),
            ("POST", "/idx/_explain/1"),
            ("POST", "/_cluster/allocation/explain"),
            ("DELETE", "/_pit"),
            ("DELETE", "/_search/scroll/abc"),
        ] {
            assert!(is_read(m, p), "{m} {p}");
        }
        for (m, p) in [
            ("PUT", "/idx"),
            ("POST", "/idx/_doc"),
            ("POST", "/idx/_update_by_query"),
            ("POST", "/idx/_delete_by_query"),
            ("POST", "/_bulk"),
            ("POST", "/idx/_close"),
            ("DELETE", "/idx"),
            ("PATCH", "/x"),
        ] {
            assert!(!is_read(m, p), "{m} {p}");
        }
        assert_eq!(delete_index("delete", "/logs-*"), Some("logs-*".into()));
        assert_eq!(delete_index("DELETE", "/idx/_doc/1"), None);
        assert_eq!(delete_index("DELETE", "/_pit"), None);
    }
}
