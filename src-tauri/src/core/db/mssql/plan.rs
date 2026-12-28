//! 把 SHOWPLAN XML 转成执行计划的树：每条语句一个根，下面是各个运算符。

use roxmltree::{Document, Node};

use super::super::explain::PlanNode;

/// 运算符的属性里要显示的（XML 里的名称和界面上的写法）。
const ATTRS: [(&str, &str); 6] = [
    ("EstimateIO", "I/O"),
    ("EstimateCPU", "CPU"),
    ("AvgRowSize", "Row size"),
    ("EstimatedExecutionMode", "Mode"),
    ("Parallel", "Parallel"),
    ("TableCardinality", "Table rows"),
];

/// 一个批次里有几个计划时是连在一起的几个文档，分开解析。
pub(super) fn nodes(xml: &str) -> Result<Vec<PlanNode>, String> {
    let mut out = Vec::new();
    let starts: Vec<usize> = xml.match_indices("<ShowPlanXML").map(|(i, _)| i).collect();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(xml.len());
        let part = xml[start..end].trim_end();
        let part = part.strip_suffix("?>").map_or(part, |p| {
            p.rfind("<?xml").map_or(part, |i| part[..i].trim_end())
        });
        let doc = Document::parse(part).map_err(|e| e.to_string())?;
        out.extend(statements(doc.root()));
    }
    Ok(out)
}

fn is(n: &Node, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}

/// 批次里的语句，按先后；IF、WHILE 里面的也展开。
fn statements(root: Node) -> Vec<PlanNode> {
    root.descendants()
        .filter(|n| n.is_element() && n.tag_name().name().starts_with("Stmt"))
        .filter(|n| n.has_attribute("StatementType"))
        .map(|n| {
            let mut details = Vec::new();
            if let Some(t) = n.attribute("StatementText") {
                details.push(("SQL".into(), t.trim().to_string()));
            }
            for (attr, label) in [
                ("StatementOptmLevel", "Optimization"),
                ("StatementOptmEarlyAbortReason", "Early abort"),
                ("CardinalityEstimationModelVersion", "Cardinality model"),
            ] {
                if let Some(v) = n.attribute(attr) {
                    details.push((label.into(), v.to_string()));
                }
            }
            details.extend(missing_indexes(n));
            PlanNode {
                title: n.attribute("StatementType").unwrap_or("").to_string(),
                cost: n
                    .attribute("StatementSubTreeCost")
                    .map(number)
                    .unwrap_or_default(),
                rows: n
                    .attribute("StatementEstRows")
                    .map(number)
                    .unwrap_or_default(),
                details,
                children: operators(n),
            }
        })
        .collect()
}

/// 离 n 最近的一层运算符，不进入里面嵌套的语句。
fn operators(n: Node) -> Vec<PlanNode> {
    let mut out = Vec::new();
    for c in n.children().filter(Node::is_element) {
        if is(&c, "RelOp") {
            out.push(operator(c));
        } else if !c.tag_name().name().starts_with("Stmt") {
            out.extend(operators(c));
        }
    }
    out
}

fn operator(n: Node) -> PlanNode {
    let physical = n.attribute("PhysicalOp").unwrap_or("");
    let logical = n.attribute("LogicalOp").unwrap_or("");
    let own = own_nodes(n);
    let mut title = physical.to_string();
    if !logical.is_empty() && logical != physical {
        title.push_str(&format!(" ({logical})"));
    }
    let mut details = Vec::new();
    if let Some(o) = own.iter().find(|o| is(o, "Object")) {
        let name = object(*o);
        if !name.is_empty() {
            title.push_str(&format!(" {name}"));
        }
        if let Some(i) = o.attribute("Index") {
            details.push(("Index".into(), unquote(i)));
        }
        if let Some(a) = o.attribute("Alias") {
            details.push(("Alias".into(), unquote(a)));
        }
    }
    for (tag, label) in [
        ("SeekPredicates", "Seek"),
        ("Predicate", "Predicate"),
        ("ProbeResidual", "Probe residual"),
        ("Residual", "Residual"),
        ("StartupExpression", "Startup"),
    ] {
        let text: Vec<String> = own
            .iter()
            .filter(|c| is(c, tag))
            .flat_map(|c| {
                if tag == "SeekPredicates" {
                    seeks(*c)
                } else {
                    scalar(*c)
                }
            })
            .collect();
        if !text.is_empty() {
            details.push((label.into(), text.join(" AND ")));
        }
    }
    let order: Vec<String> = own
        .iter()
        .filter(|c| is(c, "OrderByColumn"))
        .filter_map(|c| {
            let name = column(c.children().find(|x| is(x, "ColumnReference"))?);
            let desc = matches!(c.attribute("Ascending"), Some("false" | "0"));
            Some(format!("{name}{}", if desc { " DESC" } else { "" }))
        })
        .collect();
    if !order.is_empty() {
        details.push(("Order by".into(), order.join(", ")));
    }
    for (attr, label) in ATTRS {
        if let Some(v) = n.attribute(attr).filter(|v| !matches!(*v, "false" | "0")) {
            details.push((label.into(), number(v)));
        }
    }
    let warnings: Vec<&str> = own
        .iter()
        .filter(|c| is(c, "Warnings"))
        .flat_map(|c| {
            let tags = c.children().filter(Node::is_element);
            c.attributes()
                .map(|a| a.name())
                .chain(tags.map(|t| t.tag_name().name()))
                .collect::<Vec<_>>()
        })
        .collect();
    if !warnings.is_empty() {
        details.push(("Warnings".into(), warnings.join(", ")));
    }
    PlanNode {
        title,
        cost: n
            .attribute("EstimatedTotalSubtreeCost")
            .map(number)
            .unwrap_or_default(),
        rows: n.attribute("EstimateRows").map(number).unwrap_or_default(),
        details,
        children: n
            .children()
            .filter(Node::is_element)
            .flat_map(operators)
            .collect(),
    }
}

/// 属于这个运算符自己的元素，不含下一层运算符里的。
fn own_nodes<'a, 'b>(n: Node<'a, 'b>) -> Vec<Node<'a, 'b>> {
    let mut out = Vec::new();
    for c in n.children().filter(Node::is_element) {
        if !is(&c, "RelOp") {
            out.push(c);
            out.extend(own_nodes(c));
        }
    }
    out
}

/// 条件的文本：最外层的 ScalarOperator 带着完整的写法。
fn scalar(n: Node) -> Vec<String> {
    n.children()
        .filter(|c| is(c, "ScalarOperator"))
        .filter_map(|c| c.attribute("ScalarString"))
        .map(str::to_string)
        .collect()
}

/// 索引查找的条件，如 `[dbo].[t].[id] = (1)`。
fn seeks(n: Node) -> Vec<String> {
    let mut out = Vec::new();
    for r in n
        .descendants()
        .filter(|d| matches!(d.tag_name().name(), "Prefix" | "StartRange" | "EndRange"))
    {
        let op = match r.attribute("ScanType") {
            Some("EQ") | None => "=",
            Some("GT") => ">",
            Some("GE") => ">=",
            Some("LT") => "<",
            Some("LE") => "<=",
            Some(o) => o,
        };
        let part = |tag: &str| r.children().find(|c| is(c, tag));
        let columns: Vec<String> = part("RangeColumns")
            .map(|c| {
                c.children()
                    .filter(|x| is(x, "ColumnReference"))
                    .map(column)
                    .collect()
            })
            .unwrap_or_default();
        let values = part("RangeExpressions").map(scalar).unwrap_or_default();
        out.extend(
            columns
                .iter()
                .zip(&values)
                .map(|(c, v)| format!("{c} {op} {v}")),
        );
    }
    out
}

fn column(n: Node) -> String {
    let name = unquote(n.attribute("Column").unwrap_or(""));
    match n.attribute("Alias").or_else(|| n.attribute("Table")) {
        Some(t) => format!("{}.{name}", unquote(t)),
        None => name,
    }
}

/// `模式.表`，不带库名。
fn object(n: Node) -> String {
    ["Schema", "Table"]
        .iter()
        .filter_map(|a| n.attribute(*a))
        .map(unquote)
        .collect::<Vec<_>>()
        .join(".")
}

/// 优化器建议的索引，写成可以执行的语句。
fn missing_indexes(n: Node) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for g in n.descendants().filter(|d| is(d, "MissingIndexGroup")) {
        for i in g.children().filter(|c| is(c, "MissingIndex")) {
            let columns = |usage: &[&str]| -> Vec<&str> {
                i.children()
                    .filter(|c| c.attribute("Usage").is_some_and(|u| usage.contains(&u)))
                    .flat_map(|c| c.children().filter(Node::is_element).collect::<Vec<_>>())
                    .filter_map(|c| c.attribute("Name"))
                    .collect()
            };
            let mut keys = columns(&["EQUALITY"]);
            keys.extend(columns(&["INEQUALITY"]));
            let include = columns(&["INCLUDE"]);
            let mut sql = format!(
                "CREATE INDEX ... ON {}.{} ({})",
                i.attribute("Schema").unwrap_or(""),
                i.attribute("Table").unwrap_or(""),
                keys.join(", ")
            );
            if !include.is_empty() {
                sql.push_str(&format!(" INCLUDE ({})", include.join(", ")));
            }
            let impact = g.attribute("Impact").unwrap_or("");
            out.push((format!("Missing index ({impact}%)"), sql));
        }
    }
    out
}

fn unquote(s: &str) -> String {
    match s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        Some(t) => t.replace("]]", "]"),
        None => s.to_string(),
    }
}

/// `1.57e-006`、`0.0032831` 这样的数写短一些，不是数字时原样返回。
fn number(s: &str) -> String {
    match s.parse::<f64>() {
        Ok(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{v:.0}"),
        Ok(v) if v.abs() >= 1.0 => format!("{v:.2}"),
        Ok(v) => {
            let t = format!("{v:.7}");
            t.trim_end_matches('0').trim_end_matches('.').to_string()
        }
        Err(_) => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.5">
<BatchSequence><Batch><Statements>
<StmtSimple StatementText="SELECT * FROM t WHERE id = 1" StatementType="SELECT" StatementSubTreeCost="0.0032831" StatementEstRows="1">
<QueryPlan><RelOp PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="1.5" EstimatedTotalSubtreeCost="0.0032831" Parallel="0">
<OutputList/><NestedLoops>
<RelOp PhysicalOp="Clustered Index Seek" LogicalOp="Clustered Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="0.0032831" EstimateIO="0.003125">
<IndexScan><Object Database="[d]" Schema="[dbo]" Table="[t]" Index="[PK_t]"/>
<SeekPredicates><SeekPredicateNew><SeekKeys><Prefix ScanType="EQ"><RangeColumns><ColumnReference Table="[t]" Column="id"/></RangeColumns>
<RangeExpressions><ScalarOperator ScalarString="(1)"/></RangeExpressions></Prefix></SeekKeys></SeekPredicateNew></SeekPredicates>
<Predicate><ScalarOperator ScalarString="[a]&gt;(2)"><Compare/></ScalarOperator></Predicate></IndexScan></RelOp>
</NestedLoops></RelOp></QueryPlan></StmtSimple>
</Statements></Batch></BatchSequence></ShowPlanXML>"#;

    #[test]
    fn plan() {
        let v = nodes(&format!("{XML}{XML}")).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(
            (v[0].title.as_str(), v[0].cost.as_str()),
            ("SELECT", "0.0032831")
        );
        let join = &v[0].children[0];
        assert_eq!(join.title, "Nested Loops (Inner Join)");
        assert_eq!(join.rows, "1.50");
        // 下一层的条件不算在这一层。
        assert!(join.details.is_empty());
        let seek = &join.children[0];
        assert_eq!(seek.title, "Clustered Index Seek dbo.t");
        assert_eq!(
            seek.details,
            [
                ("Index", "PK_t"),
                ("Seek", "t.id = (1)"),
                ("Predicate", "[a]>(2)"),
                ("I/O", "0.003125"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        assert!(nodes("").unwrap().is_empty());
        assert!(nodes("<ShowPlanXML>").is_err());
    }
}
