//! 判断查询结果的行能不能对应回表里的同一行。驱动给出的列来源只有表名，没有别名：
//! 自连接时两列都来自同一张表，却是不同的行，按主键修改会改错。

use std::collections::{HashMap, HashSet};

use super::lint::token::scan;
use crate::core::db::{ColumnSource, DbKind};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Clause {
    /// SELECT 的列等。
    Other,
    From,
    /// JOIN 的 ON、USING，同一层的逗号之后又是表。
    On,
    /// WHERE、GROUP BY、ORDER BY 等，里面的子查询不产生结果列。
    Filter,
    /// 条件里的括号，整段跳过。
    Skip,
}

/// table 在产生结果列的部分里出现了不止一次（自连接、列里的子查询、多次引用的 WITH），
/// 或者用 UNION 等合并了几个查询：结果里的列不一定来自同一行。
pub fn repeats_table(sql: &str, kind: DbKind, table: &str) -> bool {
    let s = scan(sql, kind);
    if s.unclosed.is_some() {
        return true;
    }
    let n = s.toks.len();
    let mut ctes = HashSet::new();
    if (0..n).any(|i| s.is(i, "WITH")) {
        for i in 1..n {
            if !s.is_name(i)
                || !(s.is(i - 1, "WITH") || s.is(i - 1, "RECURSIVE") || s.punct(i - 1, ','))
            {
                continue;
            }
            let mut j = i + 1;
            if s.punct(j, '(') {
                j = s.matching(j) + 1;
            }
            if s.is(j, "AS")
                && (s.punct(j + 1, '(') || s.is(j + 1, "MATERIALIZED") || s.is(j + 1, "NOT"))
            {
                ctes.insert(s.name(i).0.to_lowercase());
            }
        }
    }
    let mut refs: HashMap<String, usize> = HashMap::new();
    let mut stack = vec![Clause::Other];
    for i in 0..n {
        let cur = *stack.last().unwrap_or(&Clause::Other);
        if s.punct(i, '(') {
            stack.push(match cur {
                Clause::On | Clause::Filter | Clause::Skip => Clause::Skip,
                c => c,
            });
            continue;
        }
        if s.punct(i, ')') {
            if stack.len() > 1 {
                stack.pop();
            }
            continue;
        }
        if cur == Clause::Skip {
            continue;
        }
        let is = |words: &[&str]| words.iter().any(|w| s.is(i, w));
        if is(&["UNION", "INTERSECT", "EXCEPT"]) {
            return true;
        }
        let next = if is(&["FROM"]) {
            // IS DISTINCT FROM 不是 FROM 子句。
            (i == 0 || !s.is(i - 1, "DISTINCT")).then_some(Clause::From)
        } else if is(&["JOIN", "STRAIGHT_JOIN"]) {
            Some(Clause::From)
        } else if is(&["SELECT"]) {
            Some(Clause::Other)
        } else if is(&["ON", "USING"]) {
            Some(Clause::On)
        } else if is(&[
            "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "WINDOW", "OFFSET", "FETCH", "FOR",
        ]) {
            Some(Clause::Filter)
        } else if cur == Clause::On && s.punct(i, ',') {
            Some(Clause::From)
        } else {
            None
        };
        if let Some(next) = next {
            if let Some(top) = stack.last_mut() {
                *top = next;
            }
            continue;
        }
        let starts = i > 0
            && (["FROM", "JOIN", "STRAIGHT_JOIN", "ONLY", "LATERAL"]
                .iter()
                .any(|w| s.is(i - 1, w))
                || [',', '(', '.'].iter().any(|&c| s.punct(i - 1, c)));
        if cur == Clause::From && starts && s.is_name(i) && !s.punct(i + 1, '.') {
            *refs.entry(s.name(i).0.to_lowercase()).or_default() += 1;
        }
    }
    let repeated = |name: &String| refs.get(name).is_some_and(|&c| c > 1);
    repeated(&table.to_lowercase()) || ctes.iter().any(repeated)
}

/// 只查一张表的 Oracle 查询。驱动不返回列来自哪里，由语句得出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleTable {
    /// 写了模式名时不为空。
    pub schema: String,
    pub table: String,
    items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// `*` 或 `t.*`。
    Star,
    Column(String),
    /// 表达式。
    Other,
}

impl SingleTable {
    /// 结果各列的来源。names 是结果的列名，schema 是当前模式。
    pub fn sources(&self, names: &[&str], schema: &str) -> Vec<Option<ColumnSource>> {
        let source = |column: &str| {
            Some(ColumnSource {
                database: if self.schema.is_empty() {
                    schema.to_string()
                } else {
                    self.schema.clone()
                },
                schema: String::new(),
                table: self.table.clone(),
                column: column.to_string(),
            })
        };
        let stars = self.items.iter().filter(|i| **i == Item::Star).count();
        let fixed = self.items.len() - stars;
        if stars > 1 || names.len() < fixed || (stars == 0 && names.len() != fixed) {
            return vec![None; names.len()];
        }
        let mut out = Vec::with_capacity(names.len());
        for i in &self.items {
            match i {
                Item::Star => {
                    let end = out.len() + names.len() - fixed;
                    out.extend(names[out.len()..end].iter().map(|n| source(n)));
                }
                Item::Column(c) => out.push(source(c)),
                Item::Other => out.push(None),
            }
        }
        out
    }
}

/// 解析 `SELECT 列 FROM 表 [WHERE ...] [ORDER BY ...]` 这样的 Oracle 查询；
/// 连接、分组、去重、集合运算和其他认不出的写法返回 None。
pub fn single_table(sql: &str) -> Option<SingleTable> {
    const BANNED: [&str; 17] = [
        "DISTINCT",
        "UNIQUE",
        "GROUP",
        "HAVING",
        "UNION",
        "INTERSECT",
        "MINUS",
        "EXCEPT",
        "CONNECT",
        "START",
        "JOIN",
        "MODEL",
        "PIVOT",
        "UNPIVOT",
        "MATCH_RECOGNIZE",
        "INTO",
        "APPLY",
    ];
    // 不带括号也不是列的名称。
    const PSEUDO: [&str; 9] = [
        "ROWNUM",
        "ROWID",
        "LEVEL",
        "SYSDATE",
        "SYSTIMESTAMP",
        "USER",
        "UID",
        "NULL",
        "ORA_ROWSCN",
    ];
    let s = scan(sql, DbKind::Oracle);
    let n = s.toks.len();
    if s.unclosed.is_some() || !s.is(0, "SELECT") {
        return None;
    }
    let name = |i: usize| {
        let (text, quoted) = s.name(i);
        if quoted {
            text.to_string()
        } else {
            text.to_uppercase()
        }
    };
    // 括号外面的位置。
    let mut depth = 0usize;
    let mut top = Vec::new();
    for i in 0..n {
        if s.punct(i, '(') {
            depth += 1;
        } else if s.punct(i, ')') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            top.push(i);
        }
    }
    if top.iter().any(|&i| BANNED.iter().any(|w| s.is(i, w))) {
        return None;
    }
    let from = *top.iter().find(|&&i| s.is(i, "FROM"))?;
    let mut i = from + 1;
    if !s.is_name(i) {
        return None;
    }
    let (mut schema, mut table) = (String::new(), name(i));
    i += 1;
    if s.punct(i, '.') {
        if !s.is_name(i + 1) {
            return None;
        }
        schema = std::mem::replace(&mut table, name(i + 1));
        i += 2;
    }
    let tail = |i: usize| {
        i >= n
            || ["WHERE", "ORDER", "OFFSET", "FETCH", "FOR"]
                .iter()
                .any(|w| s.is(i, w))
            || (s.punct(i, ';') && i + 1 == n)
    };
    let mut alias = table.clone();
    if !tail(i) {
        if !s.is_name(i) || !tail(i + 1) {
            return None;
        }
        alias = name(i);
    }
    let mut items = Vec::new();
    let mut start = 1;
    let ends = top.iter().copied().filter(|&i| i < from && s.punct(i, ','));
    for end in ends.chain([from]) {
        let mut a = start;
        start = end + 1;
        if a >= end {
            return None;
        }
        // 表名或别名前缀。
        if a + 2 < end && s.is_name(a) && s.punct(a + 1, '.') && name(a) == alias {
            a += 2;
        }
        let rest = end - a;
        items.push(if rest == 1 && s.punct(a, '*') {
            Item::Star
        } else if s.is_name(a)
            && !PSEUDO.iter().any(|w| s.is(a, w))
            && (rest == 1
                || (rest == 2 && s.is_name(a + 1))
                || (rest == 3 && s.is(a + 1, "AS") && s.is_name(a + 2)))
        {
            Item::Column(name(a))
        } else {
            Item::Other
        });
    }
    Some(SingleTable {
        schema,
        table,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_single_table() {
        let cols = |sql: &str, names: &[&str]| -> Vec<String> {
            single_table(sql).map_or(vec!["-".into()], |t| {
                t.sources(names, "ME")
                    .into_iter()
                    .map(|s| {
                        s.map_or("?".into(), |s| {
                            format!("{}.{}.{}", s.database, s.table, s.column)
                        })
                    })
                    .collect()
            })
        };
        assert_eq!(
            cols("select * from emp", &["ID", "NAME"]),
            ["ME.EMP.ID", "ME.EMP.NAME"]
        );
        assert_eq!(
            cols(
                "SELECT e.*, UPPER(name) u FROM hr.\"emp\" e WHERE id IN (SELECT id FROM x JOIN y ON 1 = 1) ORDER BY 1",
                &["ID", "NAME", "U"]
            ),
            ["HR.emp.ID", "HR.emp.NAME", "?"]
        );
        assert_eq!(
            cols(
                "SELECT id AS a, e.name b, rownum, 1 FROM emp e FETCH FIRST 5 ROWS ONLY",
                &["A", "B", "ROWNUM", "1"]
            ),
            ["ME.EMP.ID", "ME.EMP.NAME", "?", "?"]
        );
        for sql in [
            "SELECT * FROM a, b",
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT DISTINCT a FROM t",
            "SELECT a FROM t GROUP BY a",
            "SELECT a FROM t UNION ALL SELECT a FROM u",
            "SELECT a FROM t MINUS SELECT a FROM u",
            "SELECT * FROM (SELECT * FROM t)",
            "SELECT * FROM t@link",
            "SELECT * FROM TABLE(f)",
            "WITH x AS (SELECT 1 a FROM dual) SELECT * FROM x",
            "SELECT a FROM t PARTITION (p)",
        ] {
            assert_eq!(cols(sql, &["A"]), ["-"], "{sql}");
        }
    }

    #[test]
    fn repeated_tables() {
        let all = [DbKind::Mysql, DbKind::Postgres, DbKind::Sqlite];
        for kind in all {
            let r = |sql: &str| repeats_table(sql, kind, "emp");
            for sql in [
                "SELECT e.id, m.name FROM emp e JOIN emp m ON m.id = e.manager_id",
                "select e.id, m.name from emp e, Emp m where m.id = e.manager_id",
                "SELECT e.id, m.name FROM hr.emp e LEFT JOIN hr.emp AS m ON m.id = e.boss",
                "SELECT e.id, m.name FROM emp e JOIN dept d ON d.id = e.dept, emp m",
                "SELECT e.id, (SELECT name FROM emp m WHERE m.id = e.boss) FROM emp e",
                "SELECT a.id, b.name FROM emp a JOIN (SELECT id, name FROM emp) b ON b.id = a.boss",
                "WITH x AS (SELECT * FROM emp) SELECT a.id, b.name FROM x a JOIN x b ON b.id = a.boss",
                "SELECT id, name FROM emp UNION ALL SELECT id, name FROM old_emp",
            ] {
                assert!(r(sql), "{kind:?}: {sql}");
            }
            for sql in [
                "SELECT * FROM emp",
                "SELECT emp.id, emp.name FROM emp WHERE emp.id > 1 ORDER BY emp.id",
                "SELECT id, emp FROM emp",
                "SELECT e.* FROM emp e JOIN dept d ON d.id = e.dept",
                "SELECT * FROM emp WHERE id IN (SELECT boss FROM emp)",
                "SELECT * FROM emp e WHERE EXISTS (SELECT 1 FROM emp m UNION SELECT 2)",
                "WITH x AS (SELECT * FROM emp) SELECT * FROM x",
                "SELECT * FROM emp -- join emp\n",
                "SELECT 'from emp, emp' AS s, id FROM emp",
            ] {
                assert!(!r(sql), "{kind:?}: {sql}");
            }
        }
        assert!(!repeats_table(
            "SELECT * FROM `emp` LIMIT 5",
            DbKind::Mysql,
            "emp"
        ));
        assert!(repeats_table(
            "SELECT * FROM \"emp\" a JOIN \"emp\" b USING (id)",
            DbKind::Postgres,
            "emp"
        ));
    }
}
