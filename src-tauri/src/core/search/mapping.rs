//! 解析映射（`GET /{index}/_mapping`）：多层对象、nested、多字段（如 title.keyword），
//! 按别名或通配符读到多个索引时按路径合并，同一路径类型不同时记为冲突。

use serde::Serialize;
use serde_json::{Map, Value};

/// 有 doc values、可以排序和聚合的类型。text 要排序时用它的 keyword 子字段。
const SORTABLE: &[&str] = &[
    "keyword",
    "constant_keyword",
    "wildcard",
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "unsigned_long",
    "date",
    "date_nanos",
    "boolean",
    "ip",
    "version",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    /// 完整路径，如 user.name、title.keyword。
    pub path: String,
    pub name: String,
    /// 映射里的 type；有 properties 没写 type 的是 object。
    #[serde(rename = "type")]
    pub ty: String,
    /// 下级字段（object、nested 的属性和多字段），按名称排序。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Field>,
    /// 是父字段的多字段（fields 里的），不在 _source 里。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multi: bool,
    /// 排序用的字段：本身能排序时是自己，text 有 keyword 子字段时是子字段，都没有时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_field: Option<String>,
    /// index: false 的字段不能查询。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_indexed: bool,
    /// 最近的 nested 上级（包括自己）的路径，查询时要包在 nested 里。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested: Option<String>,
    /// date 的 format。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mapping {
    /// 读到的具体索引。
    pub indices: Vec<String>,
    pub fields: Vec<Field>,
    /// 在不同索引里类型不同的字段路径。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// 关闭了 _source 的索引，文档只能看到 _id 等元数据。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub source_disabled: bool,
}

/// 一个索引的 mappings：typeless 时直接有 properties；6.x 建的带类型的索引多一层类型名。
fn properties(mappings: &Value) -> Option<&Map<String, Value>> {
    if let Some(p) = mappings["properties"].as_object() {
        return Some(p);
    }
    let obj = mappings.as_object()?;
    obj.iter()
        .filter(|(k, _)| k.as_str() != "_meta")
        .find_map(|(_, v)| v["properties"].as_object())
}

fn source_disabled(mappings: &Value) -> bool {
    let check = |m: &Value| m["_source"]["enabled"].as_bool() == Some(false);
    check(mappings)
        || mappings
            .as_object()
            .is_some_and(|o| o.values().any(|v| v.is_object() && check(v)))
}

fn parse_props(props: &Map<String, Value>, prefix: &str, nested: Option<&str>) -> Vec<Field> {
    let mut out: Vec<Field> = props
        .iter()
        .map(|(name, def)| parse_field(name, def, prefix, nested, false))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn parse_field(name: &str, def: &Value, prefix: &str, nested: Option<&str>, multi: bool) -> Field {
    let path = if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    };
    let ty = def["type"].as_str().unwrap_or("object").to_string();
    let own_nested = if ty == "nested" {
        Some(path.clone())
    } else {
        nested.map(str::to_string)
    };
    let mut children = def["properties"]
        .as_object()
        .map(|p| parse_props(p, &path, own_nested.as_deref()))
        .unwrap_or_default();
    if let Some(fields) = def["fields"].as_object() {
        let mut subs: Vec<Field> = fields
            .iter()
            .map(|(n, d)| parse_field(n, d, &path, own_nested.as_deref(), true))
            .collect();
        subs.sort_by(|a, b| a.name.cmp(&b.name));
        children.extend(subs);
    }
    let sortable = SORTABLE.contains(&ty.as_str())
        || (ty == "text" && def["fielddata"].as_bool() == Some(true));
    let sort_field = if sortable {
        Some(path.clone())
    } else if ty == "text" {
        children
            .iter()
            .filter(|c| c.multi && c.sort_field.as_deref() == Some(c.path.as_str()))
            .min_by_key(|c| (c.ty != "keyword", c.name != "keyword"))
            .map(|c| c.path.clone())
    } else {
        None
    };
    Field {
        name: name.to_string(),
        not_indexed: def["index"].as_bool() == Some(false),
        format: def["format"].as_str().map(str::to_string),
        nested: own_nested,
        sort_field,
        children,
        multi,
        ty,
        path,
    }
}

/// 把 b 合并进 a（同名字段递归合并），类型不同时把路径记到 conflicts。
fn merge(a: &mut Vec<Field>, b: Vec<Field>, conflicts: &mut Vec<String>) {
    for f in b {
        match a
            .iter_mut()
            .find(|x| x.name == f.name && x.multi == f.multi)
        {
            Some(x) => {
                if x.ty != f.ty && !conflicts.contains(&x.path) {
                    conflicts.push(x.path.clone());
                }
                merge(&mut x.children, f.children, conflicts);
                if x.sort_field.is_none() {
                    x.sort_field = f.sort_field;
                }
            }
            None => a.push(f),
        }
    }
    a.sort_by(|x, y| (x.multi, &x.name).cmp(&(y.multi, &y.name)));
}

/// 解析 `GET /{index}/_mapping` 的响应：{ 索引名: { mappings: {...} } }。
pub fn parse(v: &Value) -> Mapping {
    let mut m = Mapping::default();
    let Some(obj) = v.as_object() else { return m };
    let mut names: Vec<&String> = obj.keys().collect();
    names.sort();
    for name in names {
        let mappings = &obj[name]["mappings"];
        m.indices.push(name.clone());
        m.source_disabled |= source_disabled(mappings);
        if let Some(p) = properties(mappings) {
            let fields = parse_props(p, "", None);
            merge(&mut m.fields, fields, &mut m.conflicts);
        }
    }
    m.conflicts.sort();
    m
}

impl Mapping {
    /// 按路径找字段（包括多字段）。
    pub fn find(&self, path: &str) -> Option<&Field> {
        fn walk<'a>(fields: &'a [Field], path: &str) -> Option<&'a Field> {
            for f in fields {
                if f.path == path {
                    return Some(f);
                }
                if path.starts_with(&f.path)
                    && path.as_bytes().get(f.path.len()) == Some(&b'.')
                    && let Some(x) = walk(&f.children, path)
                {
                    return Some(x);
                }
            }
            None
        }
        walk(&self.fields, path)
    }

    /// 全部叶子字段的路径（不含多字段），按映射顺序，用于补全和列选择。
    pub fn leaf_paths(&self) -> Vec<String> {
        fn walk(fields: &[Field], out: &mut Vec<String>) {
            for f in fields.iter().filter(|f| !f.multi) {
                if f.children.iter().any(|c| !c.multi) {
                    walk(&f.children, out);
                } else {
                    out.push(f.path.clone());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.fields, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "products": {"mappings": {
                "properties": {
                    "title": {"type": "text", "fields": {"keyword": {"type": "keyword", "ignore_above": 256}}},
                    "price": {"type": "scaled_float", "scaling_factor": 100},
                    "created": {"type": "date", "format": "yyyy-MM-dd||epoch_millis"},
                    "user": {"properties": {
                        "name": {"type": "keyword"},
                        "address": {"properties": {"city": {"type": "text"}}}
                    }},
                    "tags": {"type": "nested", "properties": {
                        "label": {"type": "keyword"},
                        "weight": {"type": "integer", "index": false}
                    }},
                    "body": {"type": "text"}
                }
            }}
        })
    }

    #[test]
    fn fields_tree() {
        let m = parse(&sample());
        assert_eq!(m.indices, ["products"]);
        let names: Vec<&str> = m.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["body", "created", "price", "tags", "title", "user"]);

        let title = m.find("title").unwrap();
        assert_eq!(title.ty, "text");
        assert_eq!(title.sort_field.as_deref(), Some("title.keyword"));
        let kw = m.find("title.keyword").unwrap();
        assert!(kw.multi);
        assert_eq!(kw.sort_field.as_deref(), Some("title.keyword"));

        assert_eq!(m.find("body").unwrap().sort_field, None);
        assert_eq!(
            m.find("price").unwrap().sort_field.as_deref(),
            Some("price")
        );
        assert_eq!(
            m.find("created").unwrap().format.as_deref(),
            Some("yyyy-MM-dd||epoch_millis")
        );

        let user = m.find("user").unwrap();
        assert_eq!(user.ty, "object");
        assert_eq!(
            m.find("user.address.city").unwrap().path,
            "user.address.city"
        );
        assert_eq!(m.find("user.address.city").unwrap().nested, None);

        let weight = m.find("tags.weight").unwrap();
        assert_eq!(weight.nested.as_deref(), Some("tags"));
        assert!(weight.not_indexed);
        assert_eq!(m.find("tags").unwrap().nested.as_deref(), Some("tags"));

        assert_eq!(
            m.leaf_paths(),
            [
                "body",
                "created",
                "price",
                "tags.label",
                "tags.weight",
                "title",
                "user.address.city",
                "user.name"
            ]
        );
    }

    #[test]
    fn merged_with_conflicts() {
        let v = json!({
            "logs-2": {"mappings": {"properties": {
                "code": {"type": "keyword"},
                "msg": {"type": "text"}
            }}},
            "logs-1": {"mappings": {"properties": {
                "code": {"type": "long"},
                "host": {"type": "keyword"}
            }}}
        });
        let m = parse(&v);
        assert_eq!(m.indices, ["logs-1", "logs-2"]);
        assert_eq!(
            m.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["code", "host", "msg"]
        );
        assert_eq!(m.find("code").unwrap().ty, "long");
        assert_eq!(m.conflicts, ["code"]);
    }

    #[test]
    fn typed_mapping_and_disabled_source() {
        let v = json!({"old": {"mappings": {
            "_doc": {"_source": {"enabled": false}, "properties": {"a": {"type": "keyword"}}}
        }}});
        let m = parse(&v);
        assert_eq!(m.fields[0].path, "a");
        assert!(m.source_disabled);
        assert!(parse(&json!({"empty": {"mappings": {}}})).fields.is_empty());
    }
}
