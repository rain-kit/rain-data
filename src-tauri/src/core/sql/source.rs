//! 判断查询结果的行能不能对应回表里的同一行。驱动给出的列来源只有表名，没有别名：
//! 自连接时两列都来自同一张表，却是不同的行，按主键修改会改错。

use std::collections::{HashMap, HashSet};

use super::lint::token::scan;
use crate::core::db::DbKind;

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

#[cfg(test)]
mod tests {
    use super::*;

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
