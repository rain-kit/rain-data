//! 执行计划：Oracle、达梦、SQL Server 由驱动读取（见 [`Session::explain`]），MySQL 用 EXPLAIN 的表格，PostgreSQL 用 EXPLAIN (FORMAT JSON)、SQLite 用 EXPLAIN QUERY PLAN 组成树。

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use super::{Cell, Collect, Column, DbError, DbKind, DbResult, Session};

/// 执行计划。表格形式时 columns、rows 有内容，树形式时 nodes 有内容。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// 实际执行的 EXPLAIN 语句。
    pub sql: String,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub nodes: Vec<PlanNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNode {
    pub title: String,
    /// 估算的代价（启动..总计），没有时为空。
    pub cost: String,
    /// 估算的行数，没有时为空。
    pub rows: String,
    /// 其他属性：名称和值。
    pub details: Vec<(String, String)>,
    pub children: Vec<PlanNode>,
}

fn prefix(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Mysql => "EXPLAIN ",
        DbKind::Postgres => "EXPLAIN (FORMAT JSON) ",
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse
        | DbKind::Oracle
        | DbKind::Dameng
        | DbKind::Mssql => "EXPLAIN QUERY PLAN ",
    }
}

/// 查看一条语句的执行计划，不会执行语句本身。出错位置换算成在 sql 里的位置。
pub async fn explain(s: &mut dyn Session, kind: DbKind, sql: &str) -> DbResult<Plan> {
    if let Some(plan) = s.explain(sql).await? {
        return Ok(plan);
    }
    let p = prefix(kind);
    let full = format!("{p}{sql}");
    let mut c = Collect::default();
    if let Err(mut e) = s.execute(&full, &mut c).await {
        let n = p.chars().count();
        e.position = e.position.and_then(|x| x.checked_sub(n));
        return Err(e);
    }
    let mut plan = Plan {
        sql: full,
        ..Default::default()
    };
    match kind {
        DbKind::Mysql => {
            plan.columns = c.columns;
            plan.rows = c.rows;
        }
        DbKind::Postgres => {
            let text = c
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(Cell::as_text)
                .unwrap_or("[]");
            plan.nodes =
                pg_nodes(text).ok_or_else(|| DbError::new(format!("无法解析执行计划：{text}")))?;
        }
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse
        | DbKind::Oracle
        | DbKind::Dameng
        | DbKind::Mssql => plan.nodes = sqlite_nodes(&c.rows),
    }
    Ok(plan)
}

/// EXPLAIN (FORMAT JSON) 的结果：`[{"Plan": {...}}]`。
fn pg_nodes(text: &str) -> Option<Vec<PlanNode>> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter_map(|x| x.get("Plan"))
            .map(pg_node)
            .collect(),
    )
}

/// 组成标题、代价和行数的属性，不再放进 details。
const PG_CONSUMED: [&str; 17] = [
    "Node Type",
    "Plans",
    "Startup Cost",
    "Total Cost",
    "Plan Rows",
    "Relation Name",
    "Alias",
    "Index Name",
    "Join Type",
    "Strategy",
    "Scan Direction",
    "Parallel Aware",
    "Async Capable",
    "Parent Relationship",
    "CTE Name",
    "Function Name",
    "Schema",
];

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join(", "),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

fn number(v: Option<&Value>) -> Option<String> {
    let f = v?.as_f64()?;
    Some(if f.fract() == 0.0 {
        format!("{f:.0}")
    } else {
        format!("{f:.2}")
    })
}

/// 和 EXPLAIN 文本格式一样的标题，如 `Hash Left Join`、`Index Scan Backward using idx on t x`。
fn pg_title(o: &serde_json::Map<String, Value>) -> String {
    let s = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("");
    let mut title = s("Node Type").to_string();
    if title == "Aggregate" || title == "SetOp" {
        let strategy = match s("Strategy") {
            "Hashed" => "Hash",
            "Sorted" if title == "Aggregate" => "Group",
            "Mixed" => "Mixed",
            _ => "",
        };
        title = format!("{strategy}{title}");
    }
    let join = s("Join Type");
    if !join.is_empty() && join != "Inner" {
        title = match title.strip_suffix(" Join") {
            Some(base) => format!("{base} {join} Join"),
            None => format!("{title} {join} Join"),
        };
    }
    if o.get("Parallel Aware").and_then(Value::as_bool) == Some(true) {
        title = format!("Parallel {title}");
    }
    if s("Scan Direction") == "Backward" {
        title.push_str(" Backward");
    }
    if !s("Index Name").is_empty() {
        title.push_str(&format!(" using {}", s("Index Name")));
    }
    let target = [s("Relation Name"), s("CTE Name"), s("Function Name")]
        .into_iter()
        .find(|x| !x.is_empty());
    if let Some(target) = target {
        title.push_str(&format!(" on {target}"));
        let alias = s("Alias");
        if !alias.is_empty() && alias != target {
            title.push_str(&format!(" {alias}"));
        }
    }
    title
}

fn pg_node(v: &Value) -> PlanNode {
    let Some(o) = v.as_object() else {
        return PlanNode::default();
    };
    let cost = match (number(o.get("Startup Cost")), number(o.get("Total Cost"))) {
        (Some(a), Some(b)) => format!("{a}..{b}"),
        _ => String::new(),
    };
    PlanNode {
        title: pg_title(o),
        cost,
        rows: number(o.get("Plan Rows")).unwrap_or_default(),
        details: o
            .iter()
            .filter(|(k, _)| !PG_CONSUMED.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), text(v)))
            .collect(),
        children: o
            .get("Plans")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(pg_node).collect())
            .unwrap_or_default(),
    }
}

/// EXPLAIN QUERY PLAN 的结果：每行是 id、parent、notused、detail，按 parent 组成树。
fn sqlite_nodes(rows: &[Vec<Cell>]) -> Vec<PlanNode> {
    let num = |c: Option<&Cell>| {
        c.and_then(Cell::as_text)
            .and_then(|t| t.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let mut children: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for r in rows {
        let detail = r
            .get(3)
            .and_then(Cell::as_text)
            .unwrap_or_default()
            .to_string();
        children
            .entry(num(r.get(1)))
            .or_default()
            .push((num(r.first()), detail));
    }
    fn build(id: i64, map: &HashMap<i64, Vec<(i64, String)>>, depth: usize) -> Vec<PlanNode> {
        if depth > 64 {
            return Vec::new();
        }
        map.get(&id)
            .map(|list| {
                list.iter()
                    .map(|(cid, title)| PlanNode {
                        title: title.clone(),
                        children: build(*cid, map, depth + 1),
                        ..Default::default()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    build(0, &children, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_tree() {
        let json = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Left", "Startup Cost": 1.5,
            "Total Cost": 30.25, "Plan Rows": 100, "Plan Width": 8, "Hash Cond": "(a.id = b.aid)",
            "Plans": [
              {"Node Type": "Seq Scan", "Parent Relationship": "Outer", "Relation Name": "a", "Alias": "a",
               "Startup Cost": 0, "Total Cost": 10, "Plan Rows": 50, "Filter": "(x > 1)"},
              {"Node Type": "Index Scan", "Scan Direction": "Backward", "Index Name": "b_pk",
               "Relation Name": "b", "Alias": "bb", "Startup Cost": 0.29, "Total Cost": 8.3, "Plan Rows": 1}
            ]}}]"#;
        let nodes = pg_nodes(json).unwrap();
        assert_eq!(nodes.len(), 1);
        let root = &nodes[0];
        assert_eq!(root.title, "Hash Left Join");
        assert_eq!(
            (root.cost.as_str(), root.rows.as_str()),
            ("1.50..30.25", "100")
        );
        assert!(
            root.details
                .contains(&("Hash Cond".into(), "(a.id = b.aid)".into()))
        );
        assert!(root.details.contains(&("Plan Width".into(), "8".into())));
        assert_eq!(root.children[0].title, "Seq Scan on a");
        assert_eq!(
            root.children[0].details,
            vec![("Filter".to_string(), "(x > 1)".to_string())]
        );
        assert_eq!(
            root.children[1].title,
            "Index Scan Backward using b_pk on b bb"
        );
        let agg =
            pg_nodes(r#"[{"Plan": {"Node Type": "Aggregate", "Strategy": "Hashed"}}]"#).unwrap();
        assert_eq!(agg[0].title, "HashAggregate");
        assert!(pg_nodes("not json").is_none());
    }

    #[test]
    fn sqlite_tree() {
        let row = |id: i64, parent: i64, detail: &str| {
            vec![
                Cell::Text(id.to_string()),
                Cell::Text(parent.to_string()),
                Cell::Text("0".into()),
                Cell::Text(detail.into()),
            ]
        };
        let nodes = sqlite_nodes(&[
            row(2, 0, "SCAN a"),
            row(5, 0, "SEARCH b USING INDEX ib (x=?)"),
            row(8, 0, "COMPOUND QUERY"),
            row(9, 8, "LEFT-MOST SUBQUERY"),
        ]);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            ["SCAN a", "SEARCH b USING INDEX ib (x=?)", "COMPOUND QUERY"]
        );
        assert_eq!(nodes[2].children[0].title, "LEFT-MOST SUBQUERY");
    }
}
