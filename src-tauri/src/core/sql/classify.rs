//! 识别语句类型：取开头的关键字（跳过注释和左括号）。

use serde::Serialize;

use crate::core::db::DbKind;

/// 语句开头的关键字（大写），没有时为空字符串。
pub fn first_keyword(sql: &str, kind: DbKind) -> String {
    keywords(sql, kind, 1).pop().unwrap_or_default()
}

/// 语句开头的 n 个关键字（大写）。
fn keywords(sql: &str, kind: DbKind, n: usize) -> Vec<String> {
    sql[body_start(sql, kind)..]
        .split_whitespace()
        .map(|w| {
            w.chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<String>()
                .to_ascii_uppercase()
        })
        .take_while(|w| !w.is_empty())
        .take(n)
        .collect()
}

/// 跳过开头的空白、注释和左括号。
fn body_start(sql: &str, kind: DbKind) -> usize {
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            c if c.is_ascii_whitespace() || c == b'(' => i += 1,
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i = sql[i..].find('\n').map_or(b.len(), |p| i + p + 1);
            }
            b'#' if kind == DbKind::Mysql => {
                i = sql[i..].find('\n').map_or(b.len(), |p| i + p + 1);
            }
            b'/' if b.get(i + 1) == Some(&b'*')
                && !(kind == DbKind::Mysql && b.get(i + 2) == Some(&b'!')) =>
            {
                i = sql[i + 2..].find("*/").map_or(b.len(), |p| i + 2 + p + 2);
            }
            _ => break,
        }
    }
    i
}

/// 语句对事务的影响。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tx {
    Begin,
    /// 提交或回滚，事务结束。
    End,
}

/// 开始、结束事务的语句；MySQL 的 DDL 等语句会隐式提交，也算结束。
pub fn tx_effect(sql: &str, kind: DbKind) -> Option<Tx> {
    let w = keywords(sql, kind, 4);
    let second = w.get(1).map_or("", String::as_str);
    // COMMIT AND CHAIN 结束后立即开始新的事务；ROLLBACK [WORK] TO 只回到保存点。
    let chain = w.windows(2).any(|p| p[0] == "AND" && p[1] == "CHAIN");
    let to = second == "TO"
        || (matches!(second, "WORK" | "TRANSACTION") && w.get(2).is_some_and(|x| x == "TO"));
    match w.first().map_or("", String::as_str) {
        "BEGIN" | "START" => Some(Tx::Begin),
        "COMMIT" | "END" | "ABORT" | "ROLLBACK" if chain => Some(Tx::Begin),
        "COMMIT" | "END" | "ABORT" => Some(Tx::End),
        "ROLLBACK" if !to => Some(Tx::End),
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "GRANT" | "REVOKE" | "LOCK"
            if kind == DbKind::Mysql && second != "TEMPORARY" =>
        {
            Some(Tx::End)
        }
        _ => None,
    }
}

/// 可能返回结果集的语句。
pub fn returns_rows(sql: &str, kind: DbKind) -> bool {
    matches!(
        first_keyword(sql, kind).as_str(),
        "SELECT"
            | "WITH"
            | "VALUES"
            | "TABLE"
            | "SHOW"
            | "EXPLAIN"
            | "DESCRIBE"
            | "DESC"
            | "PRAGMA"
    )
}

/// 增删改语句：INSERT、UPDATE、DELETE，以及 MySQL、SQLite 的 REPLACE。
pub fn is_dml(sql: &str, kind: DbKind) -> bool {
    matches!(
        first_keyword(sql, kind).as_str(),
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE"
    )
}

/// 只读取数据的语句，只读连接只允许执行这些。
/// 白名单之外的都算写入：SET、BEGIN 等也可能把会话改回可写（数据库层面另有只读设置兜底）。
pub fn is_read_only(sql: &str, kind: DbKind) -> bool {
    matches!(
        first_keyword(sql, kind).as_str(),
        "SELECT"
            | "WITH"
            | "VALUES"
            | "TABLE"
            | "SHOW"
            | "EXPLAIN"
            | "DESCRIBE"
            | "DESC"
            | "USE"
            | "HELP"
    ) || (kind == DbKind::Sqlite && is_query_pragma(sql))
}

/// 只读取数据并返回结果集的语句，重新执行没有副作用（导出查询结果时会重新执行）。
/// PostgreSQL 的 WITH 里可以写 INSERT/UPDATE/DELETE，出现这些词就不算。
pub fn is_pure_query(sql: &str, kind: DbKind) -> bool {
    if !returns_rows(sql, kind) || !is_read_only(sql, kind) {
        return false;
    }
    first_keyword(sql, kind) != "WITH"
        || !sql
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|w| {
                ["INSERT", "UPDATE", "DELETE", "MERGE"]
                    .iter()
                    .any(|k| w.eq_ignore_ascii_case(k))
            })
}

/// 不带赋值的 PRAGMA 只是查询，例如 `PRAGMA table_info(t)`。
fn is_query_pragma(sql: &str) -> bool {
    first_keyword(sql, DbKind::Sqlite) == "PRAGMA" && !sql.contains('=')
}

/// 执行前要确认的危险语句。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Danger {
    UpdateNoWhere,
    DeleteNoWhere,
    Drop,
    Truncate,
}

/// 没有 WHERE 的 UPDATE、DELETE，以及 DROP、TRUNCATE。
pub fn danger(sql: &str, kind: DbKind) -> Option<Danger> {
    match first_keyword(sql, kind).as_str() {
        "DROP" => Some(Danger::Drop),
        "TRUNCATE" => Some(Danger::Truncate),
        "UPDATE" if !has_top_level_where(sql, kind) => Some(Danger::UpdateNoWhere),
        "DELETE" if !has_top_level_where(sql, kind) => Some(Danger::DeleteNoWhere),
        _ => None,
    }
}

/// 括号外面有 WHERE（子查询里的不算），跳过字符串、引号标识符和注释。
fn has_top_level_where(sql: &str, kind: DbKind) -> bool {
    let b = sql.as_bytes();
    let mysql = kind == DbKind::Mysql;
    let mut depth = 0usize;
    let mut i = 0;
    let line_end = |i: usize| sql[i..].find('\n').map_or(b.len(), |p| i + p + 1);
    while i < b.len() {
        match b[i] {
            b'-' if b.get(i + 1) == Some(&b'-') => i = line_end(i),
            b'#' if mysql => i = line_end(i),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..].find("*/").map_or(b.len(), |p| i + p + 4);
            }
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() {
                    if mysql && q != b'`' && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if b[i - 1] == q {
                        if b.get(i) == Some(&q) {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                }
            }
            b'$' if kind == DbKind::Postgres => {
                let tag_end = sql[i + 1..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .map(|p| i + 1 + p);
                match tag_end {
                    Some(e) if b[e] == b'$' && !b[i + 1].is_ascii_digit() => {
                        let tag = &sql[i..=e];
                        i = sql[e + 1..]
                            .find(tag)
                            .map_or(b.len(), |p| e + 1 + p + tag.len());
                    }
                    _ => i += 1,
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80)
                {
                    i += 1;
                }
                if depth == 0 && sql[start..i].eq_ignore_ascii_case("WHERE") {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only() {
        assert!(is_read_only("select 1", DbKind::Mysql));
        assert!(is_read_only("/* x */ show tables", DbKind::Mysql));
        assert!(is_read_only("PRAGMA table_info(t)", DbKind::Sqlite));
        assert!(!is_read_only("PRAGMA foreign_keys = ON", DbKind::Sqlite));
        assert!(!is_read_only("PRAGMA x", DbKind::Mysql));
        assert!(!is_read_only("update t set a = 1", DbKind::Postgres));
        assert!(!is_read_only(
            "SET SESSION TRANSACTION READ WRITE",
            DbKind::Mysql
        ));
        assert!(!is_read_only("begin read write", DbKind::Postgres));
        assert!(!is_read_only("", DbKind::Postgres));
    }

    #[test]
    fn pure_query() {
        assert!(is_pure_query("select * from t", DbKind::Mysql));
        assert!(is_pure_query(
            "with x as (select 1) select * from x",
            DbKind::Postgres
        ));
        assert!(!is_pure_query(
            "WITH d AS (DELETE FROM t RETURNING id) SELECT * FROM d",
            DbKind::Postgres
        ));
        assert!(!is_pure_query("update t set a = 1", DbKind::Mysql));
        assert!(!is_pure_query("use shop", DbKind::Mysql));
    }

    #[test]
    fn transactions() {
        assert_eq!(tx_effect("begin", DbKind::Postgres), Some(Tx::Begin));
        assert_eq!(
            tx_effect("START TRANSACTION", DbKind::Mysql),
            Some(Tx::Begin)
        );
        assert_eq!(tx_effect("commit;", DbKind::Sqlite), Some(Tx::End));
        assert_eq!(tx_effect("rollback", DbKind::Mysql), Some(Tx::End));
        assert_eq!(tx_effect("rollback to sp1", DbKind::Postgres), None);
        assert_eq!(
            tx_effect("rollback work to savepoint sp1", DbKind::Postgres),
            None
        );
        assert_eq!(tx_effect("rollback work", DbKind::Postgres), Some(Tx::End));
        assert_eq!(
            tx_effect("commit and chain", DbKind::Postgres),
            Some(Tx::Begin)
        );
        assert_eq!(
            tx_effect("commit and no chain", DbKind::Postgres),
            Some(Tx::End)
        );
        assert_eq!(
            tx_effect("create table t (a int)", DbKind::Mysql),
            Some(Tx::End)
        );
        assert_eq!(tx_effect("create table t (a int)", DbKind::Postgres), None);
        assert_eq!(
            tx_effect("create temporary table t (a int)", DbKind::Mysql),
            None
        );
        assert_eq!(tx_effect("update t set a = 1", DbKind::Mysql), None);
    }

    #[test]
    fn dangers() {
        let my = DbKind::Mysql;
        let pg = DbKind::Postgres;
        assert_eq!(
            danger("update t set a = 1", my),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(danger("UPDATE t SET a = 1 WHERE id = 2", my), None);
        assert_eq!(danger("delete from t", pg), Some(Danger::DeleteNoWhere));
        assert_eq!(danger("delete from t where id in (1)", pg), None);
        assert_eq!(
            danger("update t set a = (select b from u where u.id = 1)", my),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(
            danger("update t set a = 'where' -- where\n", my),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(
            danger("update t set a = $$ where $$", pg),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(
            danger("update t set a = 'it''s', b = \"where\" /* where */", pg),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(danger("update `where` set a = 1\nWHERE id = 1", my), None);
        assert_eq!(danger("DROP TABLE t", my), Some(Danger::Drop));
        assert_eq!(danger("truncate t", pg), Some(Danger::Truncate));
        assert_eq!(danger("select * from t", pg), None);
        assert_eq!(
            danger("update t set a = 1 where_x = 1", my),
            Some(Danger::UpdateNoWhere)
        );
    }

    #[test]
    fn keywords() {
        assert_eq!(first_keyword("  select 1", DbKind::Mysql), "SELECT");
        assert_eq!(
            first_keyword(
                "-- c\n/* d */ (With x as (select 1) select * from x)",
                DbKind::Postgres
            ),
            "WITH"
        );
        assert_eq!(
            first_keyword("# c\nupdate t set a=1", DbKind::Mysql),
            "UPDATE"
        );
        assert_eq!(first_keyword("", DbKind::Sqlite), "");
        assert!(returns_rows("explain select 1", DbKind::Postgres));
        assert!(!returns_rows("insert into t values (1)", DbKind::Postgres));
        assert!(is_dml("/* x */ insert into t values (1)", DbKind::Mysql));
        assert!(is_dml("REPLACE INTO t VALUES (1)", DbKind::Mysql));
        assert!(is_dml("delete from t", DbKind::Postgres));
        assert!(!is_dml("select 1", DbKind::Postgres));
        assert!(!is_dml("create table t (a int)", DbKind::Sqlite));
    }
}
