//! 识别语句类型：取开头的关键字（跳过注释和左括号）。

use serde::Serialize;

use super::lexer::Lexer;
use super::split::is_plsql;
use super::tsql;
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
            b'#' if matches!(kind, DbKind::Mysql | DbKind::Clickhouse) => {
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

/// 提交事务的语句。
pub fn is_commit(sql: &str, kind: DbKind) -> bool {
    if kind == DbKind::Mssql {
        return tsql::commits(sql);
    }
    match first_keyword(sql, kind).as_str() {
        "COMMIT" => true,
        "END" => !kind.plsql(),
        _ => false,
    }
}

/// 语句对事务的影响。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tx {
    Begin,
    /// 提交或回滚，事务结束。
    End,
}

/// 开始、结束事务的语句；MySQL 的 DDL 等语句会隐式提交，也算结束。
/// Oracle 和达梦没有 BEGIN（是 PL/SQL 块），用 SET TRANSACTION 开始事务，DDL 同样会隐式提交。
pub fn tx_effect(sql: &str, kind: DbKind) -> Option<Tx> {
    if kind == DbKind::Mssql {
        return tsql::tx_effect(sql);
    }
    if !kind.caps().transactions {
        return None;
    }
    let w = keywords(sql, kind, 4);
    let second = w.get(1).map_or("", String::as_str);
    // COMMIT AND CHAIN 结束后立即开始新的事务；ROLLBACK [WORK] TO 只回到保存点。
    let chain = w.windows(2).any(|p| p[0] == "AND" && p[1] == "CHAIN");
    let to = second == "TO"
        || (matches!(second, "WORK" | "TRANSACTION") && w.get(2).is_some_and(|x| x == "TO"));
    if kind.plsql() {
        return match w.first().map_or("", String::as_str) {
            "SET" if second == "TRANSACTION" => Some(Tx::Begin),
            "COMMIT" => Some(Tx::End),
            "ROLLBACK" if !to => Some(Tx::End),
            "ALTER" if matches!(second, "SESSION" | "SYSTEM") => None,
            _ if is_ddl(sql, kind) => Some(Tx::End),
            _ => None,
        };
    }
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

/// 语句自己会开始或结束事务，手动提交时执行前不用先开始事务。
pub fn controls_tx(sql: &str, kind: DbKind) -> bool {
    match kind {
        DbKind::Mssql => tsql::opens_tx(sql),
        _ => tx_effect(sql, kind).is_some(),
    }
}

/// 修改对象定义或权限的语句，Oracle 执行它们时会先提交当前的事务。
fn is_ddl(sql: &str, kind: DbKind) -> bool {
    matches!(
        first_keyword(sql, kind).as_str(),
        "CREATE"
            | "ALTER"
            | "DROP"
            | "TRUNCATE"
            | "RENAME"
            | "GRANT"
            | "REVOKE"
            | "COMMENT"
            | "ANALYZE"
            | "AUDIT"
            | "NOAUDIT"
            | "FLASHBACK"
            | "PURGE"
            | "ASSOCIATE"
            | "DISASSOCIATE"
    )
}

/// 执行前会隐式提交未提交的修改，手动提交时要先提醒。
pub fn implicit_commit(sql: &str, kind: DbKind) -> bool {
    kind.plsql()
        && tx_effect(sql, kind) == Some(Tx::End)
        && !matches!(first_keyword(sql, kind).as_str(), "COMMIT" | "ROLLBACK")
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
    ) || (kind == DbKind::Clickhouse && clickhouse_query(sql))
}

/// ClickHouse 另外几种查询：`EXISTS TABLE t`、`CHECK TABLE t`、`FROM t SELECT a`。
fn clickhouse_query(sql: &str) -> bool {
    matches!(
        first_keyword(sql, DbKind::Clickhouse).as_str(),
        "EXISTS" | "CHECK" | "FROM"
    )
}

/// ClickHouse 的 `ALTER TABLE ... UPDATE / DELETE`：执行后在后台慢慢完成。
fn is_mutation(sql: &str) -> bool {
    let w = keywords(sql, DbKind::Clickhouse, 2);
    if w != ["ALTER", "TABLE"] {
        return false;
    }
    // 名称可以叫 update，动作在表名（和 ON CLUSTER 集群名）或逗号后面。
    let scan = super::lint::token::scan(sql, DbKind::Clickhouse);
    let action = |i: usize| scan.is(i, "UPDATE") || scan.is(i, "DELETE");
    let mut i = 3;
    while scan.punct(i, '.') {
        i += 2;
    }
    if scan.is(i, "ON") && scan.is(i + 1, "CLUSTER") {
        i += 3;
    }
    while scan.punct(i, '(') {
        i += 1;
    }
    let mut depth = 0i32;
    action(i)
        || (i..scan.toks.len()).any(|j| {
            depth += i32::from(scan.punct(j, '(')) - i32::from(scan.punct(j, ')'));
            depth <= 0 && scan.punct(j, ',') && action(j + 1)
        })
}

/// 增删改语句：INSERT、UPDATE、DELETE，MySQL、SQLite 的 REPLACE，以及 Oracle、达梦的 MERGE。
pub fn is_dml(sql: &str, kind: DbKind) -> bool {
    if kind == DbKind::Mssql {
        return tsql::is_dml(sql);
    }
    let first = first_keyword(sql, kind);
    matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "REPLACE")
        || (kind.plsql() && first == "MERGE")
}

/// 只读取数据的语句，只读连接只允许执行这些。
/// 白名单之外的都算写入：SET、BEGIN 等也可能把会话改回可写（数据库层面另有只读设置兜底）。
pub fn is_read_only(sql: &str, kind: DbKind) -> bool {
    if kind == DbKind::Mssql {
        return tsql::is_read_only(sql);
    }
    if kind == DbKind::Dameng && first_keyword(sql, kind) == "EXPLAIN" {
        return true;
    }
    if kind.plsql() {
        // WITH 里可以定义函数，函数能用自治事务写入；FOR UPDATE 会锁行。
        return matches!(first_keyword(sql, kind).as_str(), "SELECT" | "WITH")
            && !is_plsql(sql)
            && !with_function(sql)
            && !for_update(sql);
    }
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
        || (kind == DbKind::Clickhouse && (clickhouse_query(sql) || clickhouse_set(sql)))
}

/// ClickHouse 的 `SET 名称 = 值, ...`：只影响自己的会话。能放开写入的设置除外。
fn clickhouse_set(sql: &str) -> bool {
    use super::lint::token::{T, scan};
    let s = scan(sql, DbKind::Clickhouse);
    let is = |i: usize, t: T| s.toks.get(i).is_some_and(|k| k.t == t);
    if s.unclosed.is_some() || !s.is(0, "SET") {
        return false;
    }
    let mut i = 1;
    loop {
        let locked = ["readonly", "allow_ddl", "profile"];
        if !is(i, T::Word) || locked.iter().any(|n| s.is(i, n)) || !s.punct(i + 1, '=') {
            return false;
        }
        i += 2;
        if s.punct(i, '-') {
            i += 1;
        }
        if ![T::Word, T::Num, T::Str].iter().any(|t| is(i, *t)) {
            return false;
        }
        i += 1;
        if !s.punct(i, ',') {
            break;
        }
        i += 1;
    }
    if s.punct(i, ';') {
        i += 1;
    }
    i == s.toks.len()
}

/// Oracle 的 `WITH FUNCTION ...` 和 `WITH PROCEDURE ...`。
fn with_function(sql: &str) -> bool {
    let mut lx = Lexer::new(sql);
    let mut with = false;
    while let Some((_, _, t)) = lx.next() {
        if with && (t.is("FUNCTION") || t.is("PROCEDURE")) {
            return true;
        }
        with = t.is("WITH");
    }
    false
}

fn for_update(sql: &str) -> bool {
    let mut lx = Lexer::new(sql);
    let mut after_for = false;
    while let Some((_, _, t)) = lx.next() {
        if after_for && t.is("UPDATE") {
            return true;
        }
        after_for = t.is("FOR");
    }
    false
}

/// 只读取数据并返回结果集的语句，重新执行没有副作用（导出查询结果时会重新执行）。
/// PostgreSQL 的 WITH 里可以写 INSERT/UPDATE/DELETE，出现这些词就不算。
pub fn is_pure_query(sql: &str, kind: DbKind) -> bool {
    if kind == DbKind::Mssql {
        return tsql::is_pure_query(sql);
    }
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
    /// 在后台进行的变更（ClickHouse）。
    Mutation,
}

/// 没有 WHERE 的 UPDATE、DELETE，以及 DROP、TRUNCATE。
pub fn danger(sql: &str, kind: DbKind) -> Option<Danger> {
    if kind == DbKind::Mssql {
        return tsql::danger(sql);
    }
    if kind == DbKind::Clickhouse && is_mutation(sql) {
        return Some(Danger::Mutation);
    }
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
    let clickhouse = kind == DbKind::Clickhouse;
    let mut depth = 0usize;
    let mut i = 0;
    let line_end = |i: usize| sql[i..].find('\n').map_or(b.len(), |p| i + p + 1);
    while i < b.len() {
        match b[i] {
            b'-' if b.get(i + 1) == Some(&b'-') => i = line_end(i),
            b'#' if mysql || clickhouse => i = line_end(i),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..].find("*/").map_or(b.len(), |p| i + p + 4);
            }
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() {
                    if (clickhouse || mysql && q != b'`') && b[i] == b'\\' {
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
    fn oracle() {
        let k = DbKind::Oracle;
        for sql in [
            "SELECT * FROM t",
            "with x as (select 1 a from dual) select * from x",
            "/* c */ (SELECT 1 FROM dual)",
        ] {
            assert!(is_read_only(sql, k), "{sql}");
            assert_eq!(tx_effect(sql, k), None, "{sql}");
        }
        for sql in [
            "BEGIN p; END;",
            "DECLARE n NUMBER; BEGIN NULL; END;",
            "CALL p()",
            "MERGE INTO t USING u ON (t.a = u.a) WHEN MATCHED THEN UPDATE SET b = 1",
            "SELECT * FROM t FOR UPDATE",
            "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END; SELECT f FROM dual",
            "WITH PROCEDURE p IS BEGIN NULL; END; SELECT 1 FROM dual",
            "SET ROLE ALL",
            "SET TRANSACTION READ WRITE",
            "ALTER SESSION SET READ_ONLY = FALSE",
            "EXPLAIN PLAN FOR SELECT 1 FROM dual",
            "LOCK TABLE t IN EXCLUSIVE MODE",
            "COMMIT",
            "",
        ] {
            assert!(!is_read_only(sql, k), "{sql}");
        }
        assert_eq!(tx_effect("BEGIN NULL; END;", k), None);
        assert_eq!(tx_effect("set transaction read write", k), Some(Tx::Begin));
        assert_eq!(tx_effect("commit", k), Some(Tx::End));
        assert_eq!(tx_effect("rollback to savepoint a", k), None);
        assert_eq!(tx_effect("alter session set x = 1", k), None);
        assert!(implicit_commit("comment on table t is 'x'", k));
        assert!(implicit_commit("CREATE TABLE t (a NUMBER)", k));
        assert!(!implicit_commit("ROLLBACK", k));
        assert!(!implicit_commit("CREATE TABLE t (a int)", DbKind::Mysql));
        assert!(is_dml("merge into t using u on (1 = 1)", k));
        assert!(!is_dml("merge into t using u on (1 = 1)", DbKind::Postgres));
    }

    #[test]
    fn clickhouse() {
        let k = DbKind::Clickhouse;
        for sql in [
            "SELECT 1",
            "# 注释\nEXISTS TABLE t",
            "FROM t SELECT a",
            "DESCRIBE TABLE t",
            "SHOW TABLES",
        ] {
            assert!(is_read_only(sql, k), "{sql}");
            assert!(returns_rows(sql, k), "{sql}");
        }
        for sql in [
            "SET max_threads = 1",
            "set a = -1.5, b = 'x' /* c */, d = true;",
        ] {
            assert!(is_read_only(sql, k), "{sql}");
            assert!(!is_pure_query(sql, k), "{sql}");
        }
        for sql in [
            "INSERT INTO t VALUES (1)",
            "ALTER TABLE t DELETE WHERE 1",
            "OPTIMIZE TABLE t",
            "SYSTEM FLUSH LOGS",
            "KILL QUERY WHERE 1",
            "SET readonly = 0",
            "SET max_threads = 1, `readonly` = 0",
            "SET max_threads = 1, READONLY = 0",
            "SET allow_ddl = 1",
            "SET profile = 'default'",
            "SET ROLE admin",
            "SET max_threads = 1; DROP TABLE t",
        ] {
            assert!(!is_read_only(sql, k), "{sql}");
            assert_eq!(tx_effect(sql, k), None, "{sql}");
        }
        let hit = |s: &str| danger(s, k) == Some(Danger::Mutation);
        assert!(hit("alter table d.`t` update a = 1 where b = 2"));
        assert!(hit("ALTER TABLE t ON CLUSTER c DELETE WHERE 1"));
        assert!(hit("ALTER TABLE t (DELETE WHERE 1)"));
        assert!(hit(
            "ALTER TABLE t UPDATE a = f(1, 2) WHERE 1, DELETE WHERE 2"
        ));
        assert!(hit("ALTER TABLE t DROP COLUMN a, DELETE WHERE 2"));
        assert!(!hit("ALTER TABLE `update` ADD COLUMN `delete` String"));
        assert!(!hit(
            "ALTER TABLE t MODIFY TTL d + toIntervalDay(1) DELETE WHERE a = 1"
        ));
        assert_eq!(
            danger("DELETE FROM t WHERE a = '\\' WHERE'", k),
            None,
            "引号里的反斜杠是转义"
        );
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
