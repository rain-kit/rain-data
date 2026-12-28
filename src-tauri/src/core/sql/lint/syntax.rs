//! 语法检查：用 sqlparser 按方言解析一条语句，只报第一个错误。

use sqlparser::dialect::{
    ClickHouseDialect, Dialect, MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::{Parser, ParserError};

use super::token::{Scan, T};
use super::{Diag, Severity};
use crate::core::db::DbKind;

/// 检查的语句类型（开头的关键字）。DDL、存储过程等写法 sqlparser 覆盖不全，暂不检查。
pub(super) fn checked(first: &str, kind: DbKind) -> bool {
    match first {
        "SELECT" | "WITH" | "INSERT" | "UPDATE" | "DELETE" => true,
        "VALUES" => !kind.plsql(),
        "REPLACE" => kind != DbKind::Postgres && !kind.plsql(),
        _ => false,
    }
}

/// MySQL（含 MariaDB）可以作为语句开头的关键字。没用 DELIMITER 时存储过程体会按分号拆开，
/// 拆出来的 DECLARE、IF、END 等片段也算。
const MYSQL_STARTS: &[&str] = &[
    "ALTER",
    "ANALYZE",
    "BACKUP",
    "BEGIN",
    "BINLOG",
    "CACHE",
    "CALL",
    "CASE",
    "CHANGE",
    "CHECK",
    "CHECKSUM",
    "CLONE",
    "CLOSE",
    "COMMIT",
    "CREATE",
    "DEALLOCATE",
    "DECLARE",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DO",
    "DROP",
    "ELSE",
    "ELSEIF",
    "END",
    "EXECUTE",
    "EXPLAIN",
    "FETCH",
    "FLUSH",
    "FOR",
    "GET",
    "GRANT",
    "HANDLER",
    "HELP",
    "IF",
    "IMPORT",
    "INSERT",
    "INSTALL",
    "ITERATE",
    "KILL",
    "LEAVE",
    "LOAD",
    "LOCK",
    "LOOP",
    "OPEN",
    "OPTIMIZE",
    "PREPARE",
    "PURGE",
    "RELEASE",
    "RENAME",
    "REPAIR",
    "REPEAT",
    "REPLACE",
    "RESET",
    "RESIGNAL",
    "RESTART",
    "RETURN",
    "REVOKE",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "SHOW",
    "SHUTDOWN",
    "SIGNAL",
    "START",
    "STOP",
    "TABLE",
    "TRUNCATE",
    "UNINSTALL",
    "UNLOCK",
    "UNTIL",
    "UPDATE",
    "USE",
    "VALUES",
    "WHEN",
    "WHILE",
    "WITH",
    "XA",
];

/// PostgreSQL 可以作为语句开头的关键字（PL/pgSQL 的过程体在 $$ 字符串里，不会被拆开）。
const POSTGRES_STARTS: &[&str] = &[
    "ABORT",
    "ALTER",
    "ANALYZE",
    "BEGIN",
    "CALL",
    "CHECKPOINT",
    "CLOSE",
    "CLUSTER",
    "COMMENT",
    "COMMIT",
    "COPY",
    "CREATE",
    "DEALLOCATE",
    "DECLARE",
    "DELETE",
    "DISCARD",
    "DO",
    "DROP",
    "END",
    "EXECUTE",
    "EXPLAIN",
    "FETCH",
    "GRANT",
    "IMPORT",
    "INSERT",
    "LISTEN",
    "LOAD",
    "LOCK",
    "MERGE",
    "MOVE",
    "NOTIFY",
    "PREPARE",
    "REASSIGN",
    "REFRESH",
    "REINDEX",
    "RELEASE",
    "RESET",
    "REVOKE",
    "ROLLBACK",
    "SAVEPOINT",
    "SECURITY",
    "SELECT",
    "SET",
    "SHOW",
    "START",
    "TABLE",
    "TRUNCATE",
    "UNLISTEN",
    "UPDATE",
    "VACUUM",
    "VALUES",
    "WITH",
];

/// SQLite 可以作为语句开头的关键字（触发器整段是一条语句）。
const SQLITE_STARTS: &[&str] = &[
    "ALTER",
    "ANALYZE",
    "ATTACH",
    "BEGIN",
    "COMMIT",
    "CREATE",
    "DELETE",
    "DETACH",
    "DROP",
    "END",
    "EXPLAIN",
    "INSERT",
    "PRAGMA",
    "REINDEX",
    "RELEASE",
    "REPLACE",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "UPDATE",
    "VACUUM",
    "VALUES",
    "WITH",
];

/// Oracle 可以作为语句开头的关键字（PL/SQL 整段是一条语句）。
const ORACLE_STARTS: &[&str] = &[
    "ADMINISTER",
    "ALTER",
    "ANALYZE",
    "ASSOCIATE",
    "AUDIT",
    "BEGIN",
    "CALL",
    "COMMENT",
    "COMMIT",
    "CREATE",
    "DECLARE",
    "DELETE",
    "DISASSOCIATE",
    "DROP",
    "EXPLAIN",
    "FLASHBACK",
    "GRANT",
    "INSERT",
    "LOCK",
    "MERGE",
    "NOAUDIT",
    "PURGE",
    "RENAME",
    "REVOKE",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TRUNCATE",
    "UPDATE",
    "WITH",
];

/// 达梦可以作为语句开头的关键字。过程可以不写 CALL 直接执行，见 [`unknown_start`]。
const DAMENG_STARTS: &[&str] = &[
    "ALTER",
    "ASSOCIATE",
    "AUDIT",
    "BACKUP",
    "BEGIN",
    "CALL",
    "CASE",
    "CHECKPOINT",
    "COMMENT",
    "COMMIT",
    "CREATE",
    "DECLARE",
    "DELETE",
    "DISASSOCIATE",
    "DROP",
    "EXEC",
    "EXECUTE",
    "EXPLAIN",
    "FLASHBACK",
    "FOR",
    "GRANT",
    "IF",
    "INSERT",
    "LOCK",
    "LOOP",
    "MERGE",
    "NOAUDIT",
    "PRINT",
    "PURGE",
    "RELEASE",
    "REPEAT",
    "RESTORE",
    "REVOKE",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "STAT",
    "TRUNCATE",
    "UPDATE",
    "WHILE",
    "WITH",
];

/// SQL Server 可以作为语句开头的常用关键字，只用来给出拼写建议：批次可以直接以过程名开头。
const MSSQL_STARTS: &[&str] = &[
    "ALTER", "BACKUP", "BEGIN", "BULK", "COMMIT", "CREATE", "DBCC", "DECLARE", "DELETE", "DENY",
    "DROP", "EXEC", "EXECUTE", "GRANT", "IF", "INSERT", "KILL", "MERGE", "PRINT", "RESTORE",
    "REVOKE", "ROLLBACK", "SELECT", "SET", "TRUNCATE", "UPDATE", "USE", "WHILE", "WITH",
];

/// 含有这些词的 SQL Server 语句不检查：解析器不认识，或者支持得不完整。
const MSSQL_SKIPPED: &[&str] = &[
    "BULK",
    "CHANGES",
    "CONTAINSTABLE",
    "CURRENT",
    "EXEC",
    "EXECUTE",
    "FREETEXTTABLE",
    "GROUPING",
    "HASH",
    "LOOP",
    "MATCH",
    "MERGE",
    "NEXT",
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
    "OPENXML",
    "OPTION",
    "OUTPUT",
    "PIVOT",
    "REMOTE",
    "SYSTEM_TIME",
    "TABLESAMPLE",
    "TIES",
    "UNPIVOT",
    "WITHIN",
    "WRITE",
    "XMLNAMESPACES",
];

/// 达梦在 [`ORACLE_SKIPPED`] 之外解析器不认识的词。
const DAMENG_SKIPPED: &[&str] = &["TOP", "PERCENT", "IDENTITY", "BULK", "REPLACE"];

/// 含有这些词的 Oracle 语句不检查：解析器不认识，或者有表里没有的伪列和别名规则。
const ORACLE_SKIPPED: &[&str] = &[
    "CONNECT",
    "PRIOR",
    "MODEL",
    "PIVOT",
    "UNPIVOT",
    "MINUS",
    "KEEP",
    "MATCH_RECOGNIZE",
    "VERSIONS",
    "SAMPLE",
    "MULTISET",
    "XMLTABLE",
    "JSON_TABLE",
    "GRAPH_TABLE",
    "CONTAINERS",
    "CYCLE",
    "UNIQUE",
    "ERRORS",
    "CURSOR",
    "THE",
    "RETURNING",
    "RETURN",
];

/// 拼写建议里同样接近时优先的常用语句。
const COMMON_STARTS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "WITH", "SHOW", "SET",
    "EXPLAIN", "TRUNCATE",
];

/// ClickHouse 可以作为语句开头的关键字。
const CLICKHOUSE_STARTS: &[&str] = &[
    "ALTER", "ANALYZE", "ATTACH", "BACKUP", "BEGIN", "CHECK", "COMMIT", "COPY", "CREATE", "DELETE",
    "DESC", "DESCRIBE", "DETACH", "DROP", "EXCHANGE", "EXECUTE", "EXISTS", "EXPLAIN", "FROM",
    "GRANT", "INSERT", "KILL", "MOVE", "OPTIMIZE", "PARALLEL", "RENAME", "REPLACE", "RESTORE",
    "REVOKE", "ROLLBACK", "SELECT", "SET", "SHOW", "SYSTEM", "TRUNCATE", "UNDROP", "UPDATE", "USE",
    "WATCH", "WITH",
];

/// 含有这些词的 ClickHouse 语句不检查：解析器不认识，或只认识一部分写法。
const CLICKHOUSE_SKIPPED: &[&str] = &[
    "ANTI",
    "ANY",
    "APPLY",
    "ARRAY",
    "ASOF",
    "COLUMNS",
    "CUBE",
    "FILL",
    "FINAL",
    "FORMAT",
    "GLOBAL",
    "GROUPING",
    "INTERPOLATE",
    "INTERVAL",
    "OFFSET",
    "PARALLEL",
    "PASTE",
    "PREWHERE",
    "QUALIFY",
    "REPLACE",
    "ROLLUP",
    "SAMPLE",
    "SEMI",
    "SETTINGS",
    "TOP",
    "TOTALS",
    "VIEW",
    "WINDOW",
];

fn statement_starts(kind: DbKind) -> &'static [&'static str] {
    match kind {
        DbKind::Clickhouse => CLICKHOUSE_STARTS,
        DbKind::Mysql => MYSQL_STARTS,
        DbKind::Postgres => POSTGRES_STARTS,
        DbKind::Sqlite => SQLITE_STARTS,
        DbKind::Oracle => ORACLE_STARTS,
        DbKind::Dameng => DAMENG_STARTS,
        DbKind::Mssql => MSSQL_STARTS,
        DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => &[],
    }
}

/// 编辑距离。
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// 语句开头的单词不是当前数据库任何语句的开头（如把 SELECT 写成 seL）：标在这个单词上，拼写接近时给出建议。
/// 以数字、字符串或参数开头的语句也不合法。
pub(super) fn unknown_start(scan: &Scan, kind: DbKind) -> Option<Diag> {
    let starts = statement_starts(kind);
    let t = *scan.toks.first()?;
    if starts.is_empty() {
        return None;
    }
    if matches!(t.t, T::Num | T::Str | T::Param) {
        let token: String = scan.text(0).chars().take(40).collect();
        let m = msg!("lint.badStart", "语法错误：语句不能以 {token} 开头", token);
        return Some(Diag::new(t.start, t.end, Severity::Error, m));
    }
    // MySQL 存储过程里的标签 `lbl: LOOP`。
    if t.t != T::Word || (kind == DbKind::Mysql && scan.punct(1, ':')) {
        return None;
    }
    // 达梦直接执行过程：`SP_SET_PARA_VALUE(...)`、`模式.过程(...)`。
    if kind == DbKind::Dameng && (scan.punct(1, '(') || scan.punct(1, '.')) {
        return None;
    }
    // SQL Server 的批次可以直接写过程名和参数，后面的符号或 FROM 说明不是过程。
    if kind == DbKind::Mssql {
        let operator = scan.toks.get(1).is_some_and(|t| t.t == T::Punct)
            && !matches!(scan.text(1), "." | ";" | "-");
        if !operator && !scan.is(2, "FROM") {
            return None;
        }
    }
    let word = scan.text(0).to_ascii_uppercase();
    if starts.contains(&word.as_str()) || (kind == DbKind::Mssql && is_keyword(&word)) {
        return None;
    }
    let token: String = scan.text(0).chars().take(40).collect();
    let suggest = starts
        .iter()
        .map(|k| {
            let d = if word.len() >= 2 && k.starts_with(&word) {
                1
            } else {
                distance(&word, k)
            };
            let rank = COMMON_STARTS
                .iter()
                .position(|c| c == k)
                .unwrap_or(COMMON_STARTS.len());
            (d, rank, *k)
        })
        .filter(|&(d, _, _)| d <= 2 && word.len() >= 2 && d < word.len())
        .min_by_key(|&(d, rank, _)| (d, rank))
        .map(|(_, _, k)| k);
    let m = match suggest {
        Some(suggest) => msg!(
            "lint.unknownStatementHint",
            "语法错误：不认识的语句开头 {token}，是不是 {suggest}？",
            token,
            suggest
        ),
        None => msg!(
            "lint.unknownStatement",
            "语法错误：不认识的语句开头 {token}",
            token
        ),
    };
    Some(Diag::new(t.start, t.end, Severity::Error, m))
}

/// MySQL 里这些单词后面的字符串是值；其他单词后面的字符串是别名（`SELECT a 'x'`）。
const BEFORE_STRING: &[&str] = &[
    "SELECT",
    "DISTINCT",
    "ALL",
    "AS",
    "AND",
    "OR",
    "NOT",
    "XOR",
    "WHERE",
    "HAVING",
    "ON",
    "BY",
    "IN",
    "IS",
    "LIKE",
    "REGEXP",
    "RLIKE",
    "BETWEEN",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "DIV",
    "MOD",
    "BINARY",
    "INTERVAL",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "ESCAPE",
    "SEPARATOR",
    "COLLATE",
    "RETURNING",
    "VALUES",
    "FROM",
    "BOTH",
    "LEADING",
    "TRAILING",
];

/// sqlparser 不认识但数据库支持的写法，含有它们的语句不检查。
pub(super) fn unsupported(scan: &Scan, kind: DbKind) -> bool {
    if scan.special_comment {
        return true;
    }
    let n = scan.toks.len();
    let any = |i: usize, words: &[&str]| words.iter().any(|w| scan.is(i, w));
    let query = any(0, &["SELECT", "WITH"]) || scan.punct(0, '(');
    // 多表更新 `UPDATE a, b SET …`。
    if kind == DbKind::Mysql && scan.is(0, "UPDATE") {
        let mut i = 1;
        while i < n && !scan.is(i, "SET") {
            if scan.punct(i, ',') {
                return true;
            }
            i = if scan.punct(i, '(') {
                scan.matching(i) + 1
            } else {
                i + 1
            };
        }
    }
    (0..n).any(|i| match kind {
        DbKind::Mysql => {
            let alias = i > 0
                && scan.toks[i].t == T::Str
                && match scan.toks[i - 1].t {
                    T::Ident | T::Num => true,
                    T::Word => !any(i - 1, BEFORE_STRING),
                    T::Punct => scan.punct(i - 1, ')'),
                    _ => false,
                };
            // 8.0 以前 GROUP BY 可以带升降序。
            let grouped = || {
                scan.is(i, "GROUP")
                    && scan.is(i + 1, "BY")
                    && (i + 2..n)
                        .take_while(|&j| !any(j, &["HAVING", "ORDER", "LIMIT", "UNION"]))
                        .any(|j| any(j, &["ASC", "DESC"]))
            };
            let unit = || {
                let w = scan.text(i).to_ascii_uppercase();
                ["YEAR_", "DAY_", "HOUR_", "MINUTE_", "SECOND_"]
                    .iter()
                    .any(|p| w.starts_with(p))
                    && ["_MONTH", "_HOUR", "_MINUTE", "_SECOND", "_MICROSECOND"]
                        .iter()
                        .any(|s| w.ends_with(s))
            };
            if alias
                || grouped()
                || unit()
                || scan.is(i, "STRAIGHT_JOIN")
                || (query && scan.is(i, "INTO"))
                || (!query && scan.is(i, "PARTITION"))
            {
                return true;
            }
            (scan.is(i, "MOD") && !scan.punct(i + 1, '('))
                || (scan.is(i, "LOCK") && scan.is(i + 1, "IN"))
                || (scan.is(i, "CHAR")
                    && scan.punct(i + 1, '(')
                    && (i + 2..scan.matching(i + 1)).any(|j| scan.is(j, "USING")))
        }
        DbKind::Postgres => {
            scan.is(i, "SYMMETRIC")
                || (scan.is(i, "FOR") && any(i + 1, &["NO", "KEY"]))
                || (any(i, &["ISNULL", "NOTNULL"]) && !scan.punct(i + 1, '('))
        }
        DbKind::Sqlite => any(i, &["ISNULL", "NOTNULL"]) && !scan.punct(i + 1, '('),
        DbKind::Oracle | DbKind::Dameng => {
            any(i, ORACLE_SKIPPED)
                || (kind == DbKind::Dameng && any(i, DAMENG_SKIPPED))
                // 数据库链接 `t@link`、外连接 `a.id = b.id(+)`、闪回查询 `t AS OF …`。
                || scan.punct(i, '@')
                || scan.text(i).starts_with('@')
                || (scan.punct(i, '(') && scan.punct(i + 1, '+') && scan.punct(i + 2, ')'))
                || (scan.is(i, "AS") && scan.is(i + 1, "OF"))
                || (scan.is(i, "TABLE") && scan.punct(i + 1, '('))
                || (scan.is(i, "INSERT") && any(i + 1, &["ALL", "FIRST"]))
                || (scan.is(i, "WITH") && any(i + 1, &["FUNCTION", "PROCEDURE"]))
        }
        // WITH 可以写成 `WITH 表达式 AS 名称`，花括号是查询参数，`->` 是 lambda，`t.1` 取元组的元素。
        DbKind::Clickhouse => {
            any(i, CLICKHOUSE_SKIPPED)
                || !query
                || (scan.is(i, "WITH") && !(scan.is(i + 2, "AS") && scan.punct(i + 3, '(')))
                || (scan.is(0, "WITH")
                    && scan.is(i, "AS")
                    && scan.is_name(i + 1)
                    && (scan.punct(i + 2, ',') || scan.is(i + 2, "SELECT")))
                || ['{', '[', '?'].into_iter().any(|c| scan.punct(i, c))
                || (scan.punct(i, '-') && scan.punct(i + 1, '>'))
                || (scan.is(i, "LIMIT") && (i + 1..n).any(|j| scan.is(j, "BY")))
        }
        DbKind::Mssql => {
            let pair = |c: char| {
                scan.punct(i, c)
                    && scan.punct(i + 1, c)
                    && scan.toks[i].end == scan.toks[i + 1].start
            };
            any(i, MSSQL_SKIPPED)
                // `db..t`、`geography::Point(...)`、`%%physloc%%`。
                || ['.', ':', '%'].into_iter().any(pair)
                || (scan.is(i, "TOP") && any(0, &["INSERT", "UPDATE", "DELETE"]))
                || (scan.is(i, "DEFAULT") && scan.is(i + 1, "VALUES"))
                || (i == 0 && scan.is(0, "DELETE") && !(1..n).any(|j| scan.is(j, "FROM")))
        }
        _ => false,
    })
}

/// 解析结果：Ok 表示通过或不检查，Err 是第一个语法错误（语句内的字节偏移）。
pub(super) fn check(text: &str, scan: &Scan, kind: DbKind) -> Result<(), Diag> {
    if unsupported(scan, kind) {
        return Ok(());
    }
    let dialect: &dyn Dialect = match kind {
        DbKind::Mysql => &MySqlDialect {},
        DbKind::Postgres => &PostgreSqlDialect {},
        DbKind::Sqlite => &SQLiteDialect {},
        DbKind::Oracle | DbKind::Dameng => &OracleDialect {},
        DbKind::Mssql => &MsSqlDialect {},
        DbKind::Clickhouse => &ClickHouseDialect {},
        DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => return Ok(()),
    };
    let msg = match Parser::parse_sql(dialect, text) {
        Ok(_) => return Ok(()),
        Err(ParserError::ParserError(m)) => m,
        // 记号切分出错和嵌套太深都不算语法错误，交给执行时处理。
        Err(_) => return Ok(()),
    };
    Err(locate(text, scan, &msg))
}

/// 从报错里取出错的记号和行列号，对应到我们自己切出的记号上。
/// sqlparser 的列号遇到非 ASCII 字符时不准，所以按行号和记号原文匹配，列号只用来挑最近的一个。
fn locate(text: &str, scan: &Scan, msg: &str) -> Diag {
    let (body, line, col) = match msg.rfind(" at Line: ") {
        Some(p) => {
            let loc = &msg[p + " at Line: ".len()..];
            let mut it = loc.split(", Column: ");
            let line = it.next().and_then(|s| s.trim().parse::<usize>().ok());
            let col = it.next().and_then(|s| s.trim().parse::<usize>().ok());
            (&msg[..p], line, col)
        }
        None => (msg, None, None),
    };
    let found = body.find("found: ").map(|p| &body[p + "found: ".len()..]);
    let n = scan.toks.len();
    let at_end = found.is_none_or(|f| f == "EOF") || line.is_none();
    let idx = if at_end || n == 0 {
        n.checked_sub(1)
    } else {
        let (line, col) = (line.unwrap_or(1), col.unwrap_or(1));
        let found = found.unwrap_or_default();
        let pos = |i: usize| {
            let start = scan.toks[i].start;
            let before = &text[..start];
            let l = before.matches('\n').count() + 1;
            let c = before[before.rfind('\n').map_or(0, |p| p + 1)..]
                .chars()
                .count()
                + 1;
            (l, c)
        };
        let distance = |i: usize| {
            let (l, c) = pos(i);
            (l.abs_diff(line), c.abs_diff(col))
        };
        let same: Vec<usize> = (0..n)
            .filter(|&i| scan.text(i).eq_ignore_ascii_case(found))
            .collect();
        let pool: Vec<usize> = if same.is_empty() {
            (0..n).collect()
        } else {
            same
        };
        pool.into_iter().min_by_key(|&i| distance(i))
    };
    let cause = body.to_string();
    let m = match (idx, at_end) {
        (Some(_), false) => {
            let i = idx.unwrap_or_default();
            let token: String = scan.text(i).chars().take(40).collect();
            msg!("lint.unexpected", "语法错误：这里不能出现 {token}", token)
        }
        _ => msg!("lint.incomplete", "语法错误：语句不完整"),
    };
    let (from, to) = match idx {
        Some(i) => (scan.toks[i].start, scan.toks[i].end),
        None => (0, text.len()),
    };
    let mut d = Diag::new(from, to, Severity::Error, m);
    d.cause = Some(cause);
    d
}

/// 记号是不是关键字以外的名称：用于引用检查跳过关键字。
pub(super) fn is_keyword(word: &str) -> bool {
    let upper = word.to_ascii_uppercase();
    sqlparser::keywords::ALL_KEYWORDS
        .binary_search(&upper.as_str())
        .is_ok()
}

/// 第 i 个记号是不带引号的关键字。
pub(super) fn keyword_at(scan: &Scan, i: usize) -> bool {
    scan.toks.get(i).is_some_and(|t| t.t == T::Word) && is_keyword(scan.text(i))
}

#[cfg(test)]
mod tests {
    use super::super::token::scan;
    use super::*;

    fn err(sql: &str, kind: DbKind) -> Option<(&'static str, String)> {
        let s = scan(sql, kind);
        check(sql, &s, kind)
            .err()
            .map(|d| (d.message.i18n, sql[d.from..d.to].to_string()))
    }

    #[test]
    fn reports_first_error_token() {
        let sql = "SELECT customer_id,\n       first_name\nFROM customer c\nORDER BY total_spend DESCENDING\nLIMIT 1";
        assert_eq!(
            err(sql, DbKind::Mysql),
            Some(("lint.unexpected", "DESCENDING".into()))
        );
        assert_eq!(
            err("SELECT a,, b FROM t", DbKind::Postgres),
            Some(("lint.unexpected", ",".into()))
        );
        assert_eq!(
            err("SELECT '中文' , FROM t", DbKind::Mysql),
            Some(("lint.unexpected", "FROM".into()))
        );
        assert_eq!(
            err("SELECT a FROM t WHERE", DbKind::Sqlite),
            Some(("lint.incomplete", "WHERE".into()))
        );
        assert_eq!(
            err("UPDATE t SET WHERE a = 1", DbKind::Mysql).map(|e| e.0),
            Some("lint.unexpected")
        );
    }

    #[test]
    fn accepts_dialect_syntax() {
        for sql in [
            "SELECT SQL_CALC_FOUND_ROWS * FROM t USE INDEX (i) WHERE a = 1 LIMIT 1, 10",
            "INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE a = VALUES(a)",
            "SELECT a FROM t LOCK IN SHARE MODE",
            "SELECT a MOD 3 FROM t",
            "SELECT /*+ BKA(t) */ a FROM t",
            "DELETE t1 FROM t1 JOIN t2 ON t1.id = t2.id WHERE t2.x = 1",
            "UPDATE a, b SET a.x = b.x WHERE a.id = b.id",
            "SELECT a 'name', COUNT(*) 'n' FROM t",
            "SELECT NOW() + INTERVAL '1 2' DAY_HOUR",
            "SELECT a FROM t GROUP BY a DESC",
            "SELECT STRAIGHT_JOIN a FROM t JOIN u ON t.id = u.id",
            "SELECT a, b FROM t LIMIT 1 INTO @x, @y",
            "SELECT a FROM t INTO OUTFILE '/tmp/a'",
            "INSERT INTO t PARTITION (p0) (a) VALUES (1)",
        ] {
            assert_eq!(err(sql, DbKind::Mysql), None, "{sql}");
        }
        for sql in [
            "INSERT INTO t (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET a = EXCLUDED.a RETURNING *",
            "SELECT DISTINCT ON (a) a::text FROM ONLY t WHERE a ILIKE 'x%' AND b BETWEEN SYMMETRIC 1 AND 2",
            "SELECT * FROM t ORDER BY a FETCH FIRST 5 ROWS WITH TIES",
            "SELECT * FROM t FOR NO KEY UPDATE",
            "SELECT * FROM t FOR KEY SHARE",
            "SELECT * FROM t WHERE a ISNULL",
        ] {
            assert_eq!(err(sql, DbKind::Postgres), None, "{sql}");
        }
        for sql in [
            "INSERT OR REPLACE INTO t (a) VALUES (1)",
            "SELECT [a b], ?1, :name FROM t INDEXED BY idx",
            "SELECT * FROM pragma_table_info('t')",
        ] {
            assert_eq!(err(sql, DbKind::Sqlite), None, "{sql}");
        }
    }

    #[test]
    fn unknown_statement_start() {
        let hit_in = |sql: &str, kind: DbKind| {
            unknown_start(&scan(sql, kind), kind).map(|d| {
                let suggest = d.message.params.get("suggest").map(|p| p.to_string());
                (d.message.i18n, sql[d.from..d.to].to_string(), suggest)
            })
        };
        let hit = |sql: &str| hit_in(sql, DbKind::Mysql);
        assert_eq!(
            hit("seL * FROM AA"),
            Some((
                "lint.unknownStatementHint",
                "seL".into(),
                Some("SELECT".into())
            ))
        );
        assert_eq!(
            hit("slect 1"),
            Some((
                "lint.unknownStatementHint",
                "slect".into(),
                Some("SELECT".into())
            ))
        );
        assert_eq!(
            hit("updte t set a = 1"),
            Some((
                "lint.unknownStatementHint",
                "updte".into(),
                Some("UPDATE".into())
            ))
        );
        assert_eq!(
            hit("foobarbaz 1").map(|h| h.0),
            Some("lint.unknownStatement")
        );
        assert_eq!(
            hit("123 SELECT 1"),
            Some(("lint.badStart", "123".into(), None))
        );
        assert_eq!(hit("1.5e3").map(|h| h.1), Some("1.5e3".into()));
        assert_eq!(
            hit("'abc' SELECT").map(|h| (h.0, h.1)),
            Some(("lint.badStart", "'abc'".into()))
        );
        assert_eq!(hit("? SELECT").map(|h| h.0), Some("lint.badStart"));
        for sql in [
            "select 1",
            "SHOW TABLES",
            "USE shop",
            "lbl: LOOP",
            "`t`",
            "(SELECT 1)",
            "DESC t",
        ] {
            assert_eq!(hit(sql), None, "{sql}");
        }
        // 每种数据库只认自己的语句。
        let kinds = [DbKind::Mysql, DbKind::Postgres, DbKind::Sqlite];
        for (sql, ok) in [
            ("PRAGMA foreign_keys = ON", [false, false, true]),
            ("ATTACH 'a.db' AS a", [false, false, true]),
            ("VACUUM", [false, true, true]),
            ("COPY t FROM STDIN", [false, true, false]),
            ("SHOW TABLES", [true, true, false]),
            ("USE shop", [true, false, false]),
            ("DESC t", [true, false, false]),
            ("lbl: LOOP", [true, false, false]),
        ] {
            for (kind, ok) in kinds.into_iter().zip(ok) {
                assert_eq!(hit_in(sql, kind).is_none(), ok, "{sql} {kind:?}");
            }
        }
        assert_eq!(
            hit_in("pragm x", DbKind::Sqlite).and_then(|h| h.2),
            Some("PRAGMA".into())
        );
        assert_eq!(hit_in("pragm x", DbKind::Mysql).and_then(|h| h.2), None);
    }

    #[test]
    fn keywords_sorted() {
        assert!(is_keyword("select") && is_keyword("Status"));
        assert!(!is_keyword("customer_id"));
    }
}
