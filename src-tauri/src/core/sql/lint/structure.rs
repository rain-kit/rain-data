//! 结构检查：引号、注释、括号没闭合，SQLite 触发器缺少 END，MySQL 不是注释的 `--`。

use super::token::{Scan, Unclosed};
use super::{Diag, Severity};
use crate::core::db::DbKind;

/// 检查一条语句，返回的位置是语句内的字节偏移。有错误时第二个值为 true，后面的检查不再进行。
pub(super) fn check(scan: &Scan, kind: DbKind) -> (Vec<Diag>, bool) {
    let mut out = Vec::new();
    for &at in &scan.dashes {
        out.push(Diag::new(
            at,
            at + 2,
            Severity::Warning,
            msg!("lint.mysqlDashComment", "MySQL 里 -- 后面要有空格才是注释"),
        ));
    }
    if let Some((from, to, what)) = scan.unclosed {
        let m = match what {
            Unclosed::Str => msg!("lint.unclosedString", "字符串没有结束引号"),
            Unclosed::Ident => msg!("lint.unclosedIdent", "名称没有结束引号"),
            Unclosed::Comment => msg!("lint.unclosedComment", "注释没有结束的 */"),
            Unclosed::Dollar => msg!("lint.unclosedDollar", "$ 字符串没有结束标记"),
        };
        out.push(Diag::new(from, to, Severity::Error, m));
        return (out, true);
    }
    let mut failed = false;
    let mut stack = Vec::new();
    for (i, t) in scan.toks.iter().enumerate() {
        if scan.punct(i, '(') {
            stack.push(i);
        } else if scan.punct(i, ')') && stack.pop().is_none() {
            out.push(Diag::new(
                t.start,
                t.end,
                Severity::Error,
                msg!("lint.extraParen", "多余的右括号"),
            ));
            failed = true;
        }
    }
    for i in stack {
        let t = scan.toks[i];
        out.push(Diag::new(
            t.start,
            t.end,
            Severity::Error,
            msg!("lint.unclosedParen", "括号没有闭合"),
        ));
        failed = true;
    }
    if kind == DbKind::Sqlite
        && let Some(begin) = unclosed_trigger(scan)
    {
        let t = scan.toks[begin];
        out.push(Diag::new(
            t.start,
            t.end,
            Severity::Error,
            msg!("lint.unclosedBegin", "BEGIN 没有对应的 END"),
        ));
        failed = true;
    }
    (out, failed)
}

/// SQLite 的 CREATE TRIGGER 里没有对应 END 的第一个 BEGIN。
fn unclosed_trigger(scan: &Scan) -> Option<usize> {
    let temp = scan.is(1, "TEMP") || scan.is(1, "TEMPORARY");
    if !scan.is(0, "CREATE") || !scan.is(if temp { 2 } else { 1 }, "TRIGGER") {
        return None;
    }
    let mut open: Vec<(usize, bool)> = Vec::new();
    for i in 0..scan.toks.len() {
        if scan.is(i, "BEGIN") {
            open.push((i, true));
        } else if scan.is(i, "CASE") {
            open.push((i, false));
        } else if scan.is(i, "END") {
            open.pop();
        }
    }
    open.into_iter().find(|&(_, begin)| begin).map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::super::token::scan;
    use super::*;

    fn keys(sql: &str, kind: DbKind) -> Vec<(&'static str, usize)> {
        let s = scan(sql, kind);
        check(&s, kind)
            .0
            .iter()
            .map(|d| (d.message.i18n, d.from))
            .collect()
    }

    #[test]
    fn parens() {
        assert_eq!(
            keys("select count(a from t", DbKind::Mysql),
            [("lint.unclosedParen", 12)]
        );
        assert_eq!(
            keys("select a) from t", DbKind::Mysql),
            [("lint.extraParen", 8)]
        );
        assert!(keys("select '(' , \"(\", (1) -- (\n", DbKind::Postgres).is_empty());
        assert!(keys("select f((1), (2))", DbKind::Sqlite).is_empty());
    }

    #[test]
    fn unclosed() {
        assert_eq!(
            keys("select 'abc", DbKind::Mysql),
            [("lint.unclosedString", 7)]
        );
        assert_eq!(
            keys("select (a /* x", DbKind::Mysql),
            [("lint.unclosedComment", 10)]
        );
        assert_eq!(
            keys("select $f$ x", DbKind::Postgres),
            [("lint.unclosedDollar", 7)]
        );
        assert_eq!(
            keys("select \"a", DbKind::Sqlite),
            [("lint.unclosedIdent", 7)]
        );
    }

    #[test]
    fn trigger() {
        let ok = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = CASE WHEN 1 THEN 2 END; END";
        assert!(keys(ok, DbKind::Sqlite).is_empty());
        let bad =
            "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = CASE WHEN 1 THEN 2 END;";
        assert_eq!(keys(bad, DbKind::Sqlite), [("lint.unclosedBegin", 36)]);
    }

    #[test]
    fn dash() {
        assert_eq!(
            keys("select 1 --note", DbKind::Mysql),
            [("lint.mysqlDashComment", 9)]
        );
        assert!(keys("select 1 --note", DbKind::Sqlite).is_empty());
    }
}
