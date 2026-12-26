//! 导入导出用的文档处理：文件里的一条转成要写入的文档，按条数和字节数拼成 `_bulk` 请求体，
//! 解析 `_bulk` 响应里每条的结果；导出时把一条搜索结果写成文件里的一行。

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::core::import::{Ordered, Row};

/// 写入方式：index 覆盖同 ID 的文档，create 遇到已有的 ID 时算作失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    #[default]
    Index,
    Create,
}

/// 要写入的一条文档：ID（为空时由服务器生成）和 _source 的 JSON 文本。
#[derive(Debug, Clone, PartialEq)]
pub struct Doc {
    pub id: Option<String>,
    /// 自定义的路由（join 字段、分区索引等），不写时按 ID。
    pub routing: Option<String>,
    pub source: String,
}

/// JSON 文件里的一条：对象本身是 _source，`_id`、`_routing` 键作为 ID 和路由并去掉；
/// 搜索结果的格式（有 `_source` 对象）取 `_id`、`_routing` 和 `_source`。不是对象时报错。
pub fn doc_of_json(v: &RawValue) -> Result<Doc, String> {
    let text = v.get().trim();
    if !text.starts_with('{') {
        return Err("not a JSON object".into());
    }
    let obj: Ordered = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let id_of = |v: &RawValue| match serde_json::from_str::<Value>(v.get()) {
        Ok(Value::String(s)) => Some(s),
        Ok(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let meta = |name: &str| {
        obj.0
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| id_of(v))
    };
    let (id, routing) = (meta("_id"), meta("_routing"));
    if let Some((_, src)) = obj.0.iter().find(|(k, _)| k == "_source")
        && src.get().trim_start().starts_with('{')
    {
        return Ok(Doc {
            id,
            routing,
            source: src.get().trim().to_string(),
        });
    }
    let mut source = String::with_capacity(text.len());
    source.push('{');
    for (k, v) in obj.0.iter().filter(|(k, _)| k != "_id" && k != "_routing") {
        if source.len() > 1 {
            source.push(',');
        }
        source.push_str(&Value::String(k.clone()).to_string());
        source.push(':');
        source.push_str(v.get().trim());
    }
    source.push('}');
    Ok(Doc {
        id,
        routing,
        source,
    })
}

/// CSV、Excel 的一行：列名对应字段，空值不写；`_id` 列作为 ID。
/// infer 时把数字和 true / false 写成 JSON 的数字和布尔，否则都是字符串。
pub fn doc_of_row(columns: &[String], row: Row, infer: bool) -> Doc {
    let mut id = None;
    let mut routing = None;
    let mut source = Map::new();
    let mut order = Vec::new();
    for (name, v) in columns.iter().zip(row) {
        let Some(v) = v else { continue };
        if name == "_id" {
            id = (!v.is_empty()).then_some(v);
            continue;
        }
        if name == "_routing" {
            routing = (!v.is_empty()).then_some(v);
            continue;
        }
        if v.is_empty() {
            continue;
        }
        order.push(name.clone());
        source.insert(
            name.clone(),
            if infer {
                infer_value(&v)
            } else {
                Value::String(v)
            },
        );
    }
    let mut text = String::from("{");
    for (i, k) in order.iter().enumerate() {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&Value::String(k.clone()).to_string());
        text.push(':');
        text.push_str(&source[k].to_string());
    }
    text.push('}');
    Doc {
        id,
        routing,
        source: text,
    }
}

/// 整数（不以 0 开头，最多 15 位，避免超出 JSON 能精确表示的范围）、小数和 true / false 转成对应类型。
fn infer_value(s: &str) -> Value {
    match s {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    let leading_zero = digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.");
    if !digits.is_empty()
        && !leading_zero
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.len() <= 15
        && let Ok(n) = s.parse::<i64>()
    {
        return Value::from(n);
    }
    if !leading_zero
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && digits.bytes().filter(|&b| b == b'.').count() == 1
        && !digits.starts_with('.')
        && !digits.ends_with('.')
        && let Ok(f) = s.parse::<f64>()
        && let Some(n) = serde_json::Number::from_f64(f)
    {
        return Value::Number(n);
    }
    Value::String(s.to_string())
}

/// 拼 `_bulk` 请求体（发往 `/<索引>/_bulk`，动作行里不写索引）。条数或字节数到了上限就该发出去了。
pub struct Batch {
    action: Action,
    max_docs: usize,
    max_bytes: usize,
    body: String,
    docs: usize,
}

impl Batch {
    pub fn new(action: Action, max_docs: usize, max_bytes: usize) -> Self {
        Batch {
            action,
            max_docs: max_docs.max(1),
            max_bytes: max_bytes.max(1),
            body: String::new(),
            docs: 0,
        }
    }

    /// 加一条文档，返回加完后是否满了。
    pub fn push(&mut self, doc: &Doc) -> bool {
        let name = match self.action {
            Action::Index => "index",
            Action::Create => "create",
        };
        let meta: Vec<String> = [("_id", &doc.id), ("routing", &doc.routing)]
            .into_iter()
            .filter_map(|(k, v)| Some(format!("\"{k}\":{}", Value::String(v.clone()?))))
            .collect();
        self.body
            .push_str(&format!("{{\"{name}\":{{{}}}}}\n", meta.join(",")));
        // 每条文档只能占一行。JSON 的字符串里不会有没转义的换行，直接换成空格不影响内容。
        if doc.source.contains(['\n', '\r']) {
            self.body.push_str(&doc.source.replace(['\n', '\r'], " "));
        } else {
            self.body.push_str(&doc.source);
        }
        self.body.push('\n');
        self.docs += 1;
        self.full()
    }

    pub fn full(&self) -> bool {
        self.docs >= self.max_docs || self.body.len() >= self.max_bytes
    }

    pub fn is_empty(&self) -> bool {
        self.docs == 0
    }

    /// 取出请求体和其中的文档数，之后重新开始。
    pub fn take(&mut self) -> (String, usize) {
        let n = std::mem::take(&mut self.docs);
        (std::mem::take(&mut self.body), n)
    }
}

/// 写入失败的一条：在文件里的序号（从 1 开始）、ID 和原因。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub item: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub reason: String,
}

/// 解析 `_bulk` 的响应：返回成功的条数和失败的条目。items 是这一批每条在文件里的序号。
pub fn parse_response(v: &Value, items_no: &[u64]) -> (u64, Vec<Failure>) {
    let items = v["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut ok = 0;
    let mut failed = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(r) = item.as_object().and_then(|o| o.values().next()) else {
            continue;
        };
        let err = &r["error"];
        if err.is_null() {
            ok += 1;
            continue;
        }
        failed.push(Failure {
            item: items_no.get(i).copied().unwrap_or_default(),
            id: r["_id"].as_str().map(str::to_string),
            reason: error_text(err),
        });
    }
    (ok, failed)
}

fn error_text(err: &Value) -> String {
    if let Some(s) = err.as_str() {
        return s.to_string();
    }
    let mut out = match (err["type"].as_str(), err["reason"].as_str()) {
        (Some(t), Some(r)) => format!("{t}: {r}"),
        (Some(t), None) => t.to_string(),
        (None, Some(r)) => r.to_string(),
        (None, None) => err.to_string(),
    };
    if let Some(c) = err["caused_by"]["reason"].as_str() {
        out.push_str(&format!(" ({c})"));
    }
    out
}

/// 导出时一条搜索结果写成的对象：_source 的字段，with_id 时在最前面加上 `_id`，有自定义路由时再加上 `_routing`。
pub fn export_object(hit: &Value, with_id: bool) -> Value {
    let mut out = Map::new();
    if with_id && let Some(id) = hit["_id"].as_str() {
        out.insert("_id".into(), Value::String(id.into()));
        if let Some(r) = hit["_routing"].as_str() {
            out.insert("_routing".into(), Value::String(r.into()));
        }
    }
    if let Some(src) = hit["_source"].as_object() {
        for (k, v) in src {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// _source 里点号路径的值：先找同名的键，再逐级往下找；中间是数组时取出每个元素的值。
pub fn field_value(src: &Value, path: &str) -> Option<Value> {
    if let Some(v) = src.get(path) {
        return Some(v.clone());
    }
    if let Value::Array(items) = src {
        let vals: Vec<Value> = items.iter().filter_map(|v| field_value(v, path)).collect();
        return (!vals.is_empty()).then_some(Value::Array(vals));
    }
    let (head, rest) = path.split_once('.')?;
    field_value(src.get(head)?, rest)
}

/// CSV、Excel 的单元格：字符串原样，数字和布尔写成文字，对象和数组写成 JSON，没有值为 None。
pub fn export_cell(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_printed_source_stays_on_one_line() {
        let v: Box<RawValue> = serde_json::from_str(
            "{\n  \"_id\": \"1\",\r\n  \"a\": {\n    \"b\": \"x\\ny\"\n  }\n}",
        )
        .unwrap();
        let mut b = Batch::new(Action::Index, 10, 1000);
        b.push(&doc_of_json(&v).unwrap());
        let (body, _) = b.take();
        assert_eq!(body.lines().count(), 2, "{body}");
        let doc: Value = serde_json::from_str(body.lines().nth(1).unwrap()).unwrap();
        assert_eq!(doc["a"]["b"], "x\ny");
    }
    use serde_json::json;

    fn raw(s: &str) -> Box<RawValue> {
        RawValue::from_string(s.to_string()).unwrap()
    }

    #[test]
    fn json_docs() {
        let d = doc_of_json(&raw(r#"{"_id": "a1", "z": 1, "a": {"b": [1, 2]}}"#)).unwrap();
        assert_eq!(d.id.as_deref(), Some("a1"));
        assert_eq!(d.source, r#"{"z":1,"a":{"b": [1, 2]}}"#);
        let d = doc_of_json(&raw(r#"{"_index": "x", "_id": 7, "_source": {"t": "x"}}"#)).unwrap();
        assert_eq!(
            (d.id.as_deref(), d.source.as_str()),
            (Some("7"), r#"{"t": "x"}"#)
        );
        let d = doc_of_json(&raw(r#"{"t": "x"}"#)).unwrap();
        assert_eq!(d.id, None);
        assert!(doc_of_json(&raw("[1]")).is_err());
    }

    #[test]
    fn routing_round_trip() {
        let hit = json!({"_id": "1", "_routing": "r", "_source": {"a": 1}});
        let line = export_object(&hit, true).to_string();
        let mut b = Batch::new(Action::Index, 10, 1000);
        b.push(&doc_of_json(&raw(&line)).unwrap());
        assert_eq!(
            b.take().0,
            "{\"index\":{\"_id\":\"1\",\"routing\":\"r\"}}\n{\"a\":1}\n"
        );
        assert_eq!(
            doc_of_json(&raw(&hit.to_string()))
                .unwrap()
                .routing
                .as_deref(),
            Some("r")
        );
    }

    #[test]
    fn row_docs() {
        let cols: Vec<String> = ["_id", "n", "f", "b", "s", "z", "e"]
            .map(String::from)
            .into();
        let row = ["k", "12", "1.5", "true", "007", "-3", ""]
            .map(|s| Some(s.to_string()))
            .to_vec();
        let d = doc_of_row(&cols, row.clone(), true);
        assert_eq!(d.id.as_deref(), Some("k"));
        assert_eq!(d.source, r#"{"n":12,"f":1.5,"b":true,"s":"007","z":-3}"#);
        let d = doc_of_row(&cols, row, false);
        assert_eq!(
            d.source,
            r#"{"n":"12","f":"1.5","b":"true","s":"007","z":"-3"}"#
        );
        assert_eq!(infer_value("1234567890123456"), json!("1234567890123456"));
        assert_eq!(infer_value("1.2.3"), json!("1.2.3"));
    }

    #[test]
    fn batches() {
        let mut b = Batch::new(Action::Create, 2, 1 << 20);
        let doc = |id: Option<&str>| Doc {
            id: id.map(str::to_string),
            routing: None,
            source: r#"{"a":1}"#.into(),
        };
        assert!(!b.push(&doc(Some("x\"y"))));
        assert!(b.push(&doc(None)));
        let (body, n) = b.take();
        assert_eq!(n, 2);
        assert_eq!(
            body,
            "{\"create\":{\"_id\":\"x\\\"y\"}}\n{\"a\":1}\n{\"create\":{}}\n{\"a\":1}\n"
        );
        assert!(b.is_empty());
        let mut b = Batch::new(Action::Index, 100, 10);
        assert!(b.push(&doc(None)));
    }

    #[test]
    fn bulk_response() {
        let v = json!({"errors": true, "items": [
            {"index": {"_id": "1", "status": 201}},
            {"index": {"_id": "2", "status": 400, "error": {"type": "mapper_parsing_exception", "reason": "failed to parse field [n]", "caused_by": {"reason": "For input string: \"x\""}}}},
            {"create": {"_id": "3", "status": 409, "error": {"type": "version_conflict_engine_exception", "reason": "document already exists"}}}
        ]});
        let (ok, failed) = parse_response(&v, &[11, 12, 14]);
        assert_eq!(ok, 1);
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[0].item, 12);
        assert_eq!(
            failed[0].reason,
            "mapper_parsing_exception: failed to parse field [n] (For input string: \"x\")"
        );
        assert_eq!(failed[1].id.as_deref(), Some("3"));
        assert_eq!(failed[1].item, 14);
    }

    #[test]
    fn export_rows() {
        let hit = json!({"_id": "1", "_source": {"b": 2, "a": {"x": [1]}, "s": "t", "n": null}});
        assert_eq!(
            export_object(&hit, true),
            json!({"_id": "1", "b": 2, "a": {"x": [1]}, "s": "t", "n": null})
        );
        assert_eq!(export_object(&hit, false).get("_id"), None);
        let src = &hit["_source"];
        assert_eq!(export_cell(src.get("a")).as_deref(), Some(r#"{"x":[1]}"#));
        assert_eq!(export_cell(src.get("n")), None);
        assert_eq!(export_cell(src.get("missing")), None);
        assert_eq!(export_cell(src.get("b")).as_deref(), Some("2"));

        let src = json!({"a": {"b": 1}, "c.d": 2, "tags": [{"n": "x"}, {"n": "y"}, {}]});
        assert_eq!(field_value(&src, "a.b"), Some(json!(1)));
        assert_eq!(field_value(&src, "c.d"), Some(json!(2)));
        assert_eq!(field_value(&src, "tags.n"), Some(json!(["x", "y"])));
        assert_eq!(field_value(&src, "a.x"), None);
    }
}
