//! 分区表和分区索引：按数据字典拼出建表语句里 PARTITION BY 后面的部分。
//! 数据库自己命名的分区（SYS_P123）不写名称，间隔分区和自动列表分区按数据自动建出来的不写，
//! 这样同样定义的两张表拼出的文本相同，数据不同也不会有差异。

use std::collections::{HashMap, HashSet};

use super::client::{Conn, Result};
use super::meta::{Row, num, scoped, text, yes};
use crate::core::db::DbKind;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Sub {
    name: String,
    high: String,
}

#[derive(Debug, Default)]
struct Part {
    name: String,
    high: String,
    subs: Vec<Sub>,
}

#[derive(Debug, Default)]
struct Scheme {
    /// RANGE、LIST、HASH、REFERENCE、SYSTEM。
    kind: String,
    keys: Vec<String>,
    interval: String,
    automatic: bool,
    /// 子分区的方式，没有时为空。
    sub_kind: String,
    sub_keys: Vec<String>,
    sub_interval: String,
    sub_automatic: bool,
    sub_count: u64,
    template: Vec<Sub>,
    parts: Vec<Part>,
    /// 引用分区用的外键。
    constraint: String,
    /// 引用分区的分区名和父表的一样，不用写。
    inherited: bool,
}

fn quote(name: &str) -> String {
    DbKind::Oracle.quote_ident(name)
}

fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| quote(n))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 数据库命名的分区。
fn generated(name: &str) -> bool {
    ["SYS_SUBP", "SYS_P"].iter().any(|p| {
        name.strip_prefix(p)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// 分区的边界。DEFAULT、NULL 的大小写按建表时写的保存，这里统一。
fn high_value(s: &str) -> String {
    let s = s.trim();
    let upper = s.to_ascii_uppercase();
    match upper.as_str() {
        "DEFAULT" | "NULL" | "MAXVALUE" => upper,
        _ => s.to_string(),
    }
}

fn values(kind: &str, high: &str) -> String {
    match kind {
        "RANGE" => format!(" VALUES LESS THAN ({high})"),
        "LIST" => format!(" VALUES ({high})"),
        _ => String::new(),
    }
}

fn label(word: &str, name: &str) -> String {
    if name.is_empty() || generated(name) {
        word.to_string()
    } else {
        format!("{word} {}", quote(name))
    }
}

impl Scheme {
    fn sub(&self, s: &Sub) -> String {
        format!(
            "{}{}",
            label("SUBPARTITION", &s.name),
            values(&self.sub_kind, &s.high)
        )
    }

    /// 一个分区里的子分区，和默认的或模板的一样时为空。
    fn subs(&self, p: &Part) -> String {
        if self.sub_kind.is_empty() || p.subs.is_empty() {
            return String::new();
        }
        let unnamed = p.subs.iter().all(|s| generated(&s.name));
        if !self.template.is_empty() {
            let same = p.subs.len() == self.template.len()
                && p.subs.iter().zip(&self.template).all(|(s, t)| {
                    s.high == t.high
                        && (generated(&s.name) || s.name == format!("{}_{}", p.name, t.name))
                });
            if same {
                return String::new();
            }
        } else if self.sub_kind == "HASH" && unnamed {
            return if p.subs.len() as u64 == self.sub_count.max(1) {
                String::new()
            } else {
                format!(" SUBPARTITIONS {}", p.subs.len())
            };
        } else if p.subs.len() == 1
            && unnamed
            && matches!(p.subs[0].high.as_str(), "DEFAULT" | "MAXVALUE")
        {
            return String::new();
        }
        let list: Vec<String> = p.subs.iter().map(|s| self.sub(s)).collect();
        format!(" (\n    {}\n  )", list.join(",\n    "))
    }

    fn text(&self) -> String {
        let mut s = match self.kind.as_str() {
            "REFERENCE" => format!("REFERENCE ({})", quote(&self.constraint)),
            "SYSTEM" => "SYSTEM".to_string(),
            k => format!("{k} ({})", quoted(&self.keys)),
        };
        if !self.interval.is_empty() {
            s.push_str(&format!(" INTERVAL ({})", self.interval));
        }
        if self.automatic {
            s.push_str(" AUTOMATIC");
        }
        if !self.sub_kind.is_empty() {
            s.push_str(&format!(
                "\nSUBPARTITION BY {} ({})",
                self.sub_kind,
                quoted(&self.sub_keys)
            ));
            if !self.sub_interval.is_empty() {
                s.push_str(&format!(" INTERVAL ({})", self.sub_interval));
            }
            if self.sub_automatic {
                s.push_str(" AUTOMATIC");
            }
            if !self.template.is_empty() {
                let list: Vec<String> = self.template.iter().map(|t| self.sub(t)).collect();
                s.push_str(&format!(
                    "\nSUBPARTITION TEMPLATE (\n  {}\n)",
                    list.join(",\n  ")
                ));
            } else if self.sub_kind == "HASH" && self.sub_count > 1 {
                s.push_str(&format!(" SUBPARTITIONS {}", self.sub_count));
            }
        }
        if self.inherited || self.parts.is_empty() {
            return s;
        }
        let subs: Vec<String> = self.parts.iter().map(|p| self.subs(p)).collect();
        if matches!(self.kind.as_str(), "HASH" | "SYSTEM")
            && self.parts.iter().all(|p| generated(&p.name))
            && subs.iter().all(String::is_empty)
        {
            s.push_str(&format!("\nPARTITIONS {}", self.parts.len()));
            return s;
        }
        let list: Vec<String> = self
            .parts
            .iter()
            .zip(subs)
            .map(|(p, sub)| {
                format!(
                    "{}{}{sub}",
                    label("PARTITION", &p.name),
                    values(&self.kind, &p.high)
                )
            })
            .collect();
        s.push_str(&format!("\n(\n  {}\n)", list.join(",\n  ")));
        s
    }
}

/// 列名清单，按 (对象名) 分组。
fn keys(rows: &[Row]) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for r in rows {
        out.entry(text(r, 0)).or_default().push(text(r, 1));
    }
    out
}

/// 各分区表 PARTITION BY 后面的部分。
pub fn tables(c: &Conn, owner: &str, table: Option<&str>) -> Result<HashMap<String, String>> {
    let head = |auto: &str| {
        scoped(
            c,
            &format!(
                "SELECT table_name, partitioning_type, subpartitioning_type, def_subpartition_count, \
                 interval, ref_ptn_constraint_name{auto} FROM all_part_tables WHERE owner = :1"
            ),
            owner,
            "table_name",
            table,
            "",
        )
    };
    let rows = match head(", autolist, autolist_subpartition, interval_subpartition") {
        // 12.1 没有自动列表分区。
        Err(e) if e.code == 904 => head("")?,
        r => r?,
    };
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out: HashMap<String, Scheme> = rows
        .iter()
        .map(|r| {
            let kind = text(r, 1);
            let sub_kind = text(r, 2);
            let scheme = Scheme {
                // 引用分区这里写的是 YES，间隔跟着父表。
                interval: if kind == "RANGE" {
                    text(r, 4).trim().to_string()
                } else {
                    String::new()
                },
                kind,
                sub_kind: if sub_kind == "NONE" {
                    String::new()
                } else {
                    sub_kind
                },
                sub_count: num(r, 3).unwrap_or(0),
                constraint: text(r, 5),
                automatic: yes(r, 6),
                sub_automatic: yes(r, 7),
                sub_interval: text(r, 8).trim().to_string(),
                ..Default::default()
            };
            (text(r, 0), scheme)
        })
        .collect();

    let mut key_columns = keys(&scoped(
        c,
        "SELECT name, column_name FROM all_part_key_columns \
         WHERE TRIM(object_type) = 'TABLE' AND owner = :1",
        owner,
        "name",
        table,
        "ORDER BY name, column_position",
    )?);
    for (name, s) in &mut out {
        s.keys = key_columns.remove(name).unwrap_or_default();
    }

    let mut subs: HashMap<(String, String), Vec<Sub>> = HashMap::new();
    if out.values().any(|s| !s.sub_kind.is_empty()) {
        let mut sub_keys = keys(&scoped(
            c,
            "SELECT name, column_name FROM all_subpart_key_columns \
             WHERE TRIM(object_type) = 'TABLE' AND owner = :1",
            owner,
            "name",
            table,
            "ORDER BY name, column_position",
        )?);
        for (name, s) in &mut out {
            s.sub_keys = sub_keys.remove(name).unwrap_or_default();
        }
        for r in scoped(
            c,
            "SELECT table_name, subpartition_name, high_bound FROM all_subpartition_templates \
             WHERE user_name = :1",
            owner,
            "table_name",
            table,
            "ORDER BY table_name, subpartition_position",
        )? {
            if let Some(s) = out.get_mut(&text(&r, 0)) {
                s.template.push(Sub {
                    name: text(&r, 1),
                    high: high_value(&text(&r, 2)),
                });
            }
        }
        for r in scoped(
            c,
            "SELECT table_name, partition_name, subpartition_name, interval, high_value \
             FROM all_tab_subpartitions WHERE table_owner = :1",
            owner,
            "table_name",
            table,
            "ORDER BY table_name, partition_name, subpartition_position",
        )? {
            let auto = yes(&r, 3)
                || (generated(&text(&r, 2))
                    && out.get(&text(&r, 0)).is_some_and(|s| s.sub_automatic));
            if !auto {
                subs.entry((text(&r, 0), text(&r, 1)))
                    .or_default()
                    .push(Sub {
                        name: text(&r, 2),
                        high: high_value(&text(&r, 4)),
                    });
            }
        }
    }

    for r in scoped(
        c,
        "SELECT table_name, partition_name, interval, high_value FROM all_tab_partitions \
         WHERE table_owner = :1",
        owner,
        "table_name",
        table,
        "ORDER BY table_name, partition_position",
    )? {
        let name = text(&r, 1);
        if let Some(s) = out.get_mut(&text(&r, 0))
            && !yes(&r, 2)
        {
            s.parts.push(Part {
                subs: subs
                    .remove(&(text(&r, 0), name.clone()))
                    .unwrap_or_default(),
                name,
                high: high_value(&text(&r, 3)),
            });
        }
    }
    for s in out.values_mut() {
        if s.automatic && s.parts.iter().any(|p| !generated(&p.name)) {
            s.parts.retain(|p| !generated(&p.name));
        } else if s.automatic {
            // 建表时至少要写一个分区。
            s.parts.truncate(1);
        }
        if s.kind == "REFERENCE" {
            let parent = parent_names(c, owner, &s.constraint)?;
            s.inherited = s
                .parts
                .iter()
                .all(|p| generated(&p.name) || parent.contains(&p.name));
        }
    }
    Ok(out.into_iter().map(|(n, s)| (n, s.text())).collect())
}

/// 引用分区的父表的分区和子分区名。
fn parent_names(c: &Conn, owner: &str, constraint: &str) -> Result<HashSet<String>> {
    let from = |view: &str, column: &str| {
        c.query(
            &format!(
                "SELECT p.{column} FROM all_constraints k \
                 JOIN all_constraints r ON r.owner = k.r_owner AND r.constraint_name = k.r_constraint_name \
                 JOIN {view} p ON p.table_owner = r.owner AND p.table_name = r.table_name \
                 WHERE k.owner = :1 AND k.constraint_name = :2"
            ),
            &[owner, constraint],
        )
    };
    Ok(from("all_tab_partitions", "partition_name")?
        .iter()
        .chain(&from("all_tab_subpartitions", "subpartition_name")?)
        .map(|r| text(r, 0))
        .collect())
}

/// 分区索引在列清单后面的部分：`LOCAL` 或 `GLOBAL PARTITION BY ...`，按索引名查。
pub fn indexes(c: &Conn, owner: &str, table: Option<&str>) -> Result<HashMap<String, String>> {
    let rows = scoped(
        c,
        "SELECT i.owner, i.index_name, p.locality, p.partitioning_type FROM all_indexes i \
         JOIN all_part_indexes p ON p.owner = i.owner AND p.index_name = i.index_name \
         WHERE i.partitioned = 'YES' AND i.index_type <> 'LOB' AND i.table_owner = :1",
        owner,
        "i.table_name",
        table,
        "",
    )?;
    let mut out = HashMap::new();
    for r in rows {
        let (index_owner, name) = (text(&r, 0), text(&r, 1));
        let clause = if text(&r, 2) == "LOCAL" {
            "LOCAL".to_string()
        } else {
            let binds = [index_owner.as_str(), name.as_str()];
            let s = Scheme {
                kind: text(&r, 3),
                keys: c
                    .query(
                        "SELECT column_name FROM all_part_key_columns WHERE owner = :1 AND name = :2 \
                         AND TRIM(object_type) = 'INDEX' ORDER BY column_position",
                        &binds,
                    )?
                    .iter()
                    .map(|r| text(r, 0))
                    .collect(),
                parts: c
                    .query(
                        "SELECT partition_name, high_value FROM all_ind_partitions \
                         WHERE index_owner = :1 AND index_name = :2 ORDER BY partition_position",
                        &binds,
                    )?
                    .iter()
                    .map(|r| Part {
                        name: text(r, 0),
                        high: high_value(&text(r, 1)),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            format!("GLOBAL PARTITION BY {}", s.text())
        };
        // 索引可以建在别的模式里，重名时以表所在模式的为准。
        if index_owner == owner || !out.contains_key(&name) {
            out.insert(name, clause);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, high: &str, subs: &[(&str, &str)]) -> Part {
        Part {
            name: name.into(),
            high: high_value(high),
            subs: subs
                .iter()
                .map(|(n, h)| Sub {
                    name: n.to_string(),
                    high: high_value(h),
                })
                .collect(),
        }
    }

    #[test]
    fn clauses() {
        let s = Scheme {
            kind: "RANGE".into(),
            keys: vec!["D".into()],
            interval: "10".into(),
            parts: vec![part("P1", "10", &[]), part("SYS_P12", "20", &[])],
            ..Default::default()
        };
        assert_eq!(
            s.text(),
            "RANGE (\"D\") INTERVAL (10)\n(\n  PARTITION \"P1\" VALUES LESS THAN (10),\n  \
             PARTITION VALUES LESS THAN (20)\n)"
        );
        let s = Scheme {
            kind: "HASH".into(),
            keys: vec!["A".into(), "B".into()],
            parts: vec![part("SYS_P1", "", &[]), part("SYS_P2", "", &[])],
            ..Default::default()
        };
        assert_eq!(s.text(), "HASH (\"A\", \"B\")\nPARTITIONS 2");

        // 子分区和模板一样的不写。
        let sub = |name: &str, high: &str| Sub {
            name: name.into(),
            high: high.into(),
        };
        let s = Scheme {
            kind: "RANGE".into(),
            keys: vec!["ID".into()],
            sub_kind: "LIST".into(),
            sub_keys: vec!["K".into()],
            sub_count: 2,
            template: vec![sub("A", "1"), sub("B", "DEFAULT")],
            parts: vec![
                part("P1", "10", &[("P1_A", "1"), ("P1_B", "default")]),
                part("P2", "maxvalue", &[("X", "5")]),
            ],
            ..Default::default()
        };
        assert_eq!(
            s.text(),
            "RANGE (\"ID\")\nSUBPARTITION BY LIST (\"K\")\nSUBPARTITION TEMPLATE (\n  \
             SUBPARTITION \"A\" VALUES (1),\n  SUBPARTITION \"B\" VALUES (DEFAULT)\n)\n(\n  \
             PARTITION \"P1\" VALUES LESS THAN (10),\n  PARTITION \"P2\" VALUES LESS THAN (MAXVALUE) (\n    \
             SUBPARTITION \"X\" VALUES (5)\n  )\n)"
        );
        let hash = |count: usize| {
            let names: Vec<String> = (0..count).map(|i| format!("SYS_SUBP{i}")).collect();
            let subs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
            let s = Scheme {
                kind: "RANGE".into(),
                keys: vec!["ID".into()],
                sub_kind: "HASH".into(),
                sub_keys: vec!["K".into()],
                sub_count: 3,
                parts: vec![part("P1", "10", &subs)],
                ..Default::default()
            };
            s.text()
        };
        assert!(
            hash(3).ends_with("SUBPARTITIONS 3\n(\n  PARTITION \"P1\" VALUES LESS THAN (10)\n)")
        );
        assert!(hash(2).ends_with("VALUES LESS THAN (10) SUBPARTITIONS 2\n)"));
    }
}
