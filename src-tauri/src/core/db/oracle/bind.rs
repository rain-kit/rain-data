//! 把语句里的字面量换成绑定变量。上层生成的都是带字面量的完整 SQL，Oracle 有两处限制要在这里绕开：
//!
//! - `VALUES (…), (…)` 一次多行要到 23ai 才支持，而且逐条解析很慢：改成数组绑定，一次发送全部行。
//!   一次发来多条 UPDATE（数据同步）时也一样，见 [`updates`]。
//! - 字符串字面量最长 4000 字节：超过的改成绑定变量，否则写不进 CLOB 和 BLOB。

use std::borrow::Cow;

use crate::core::db::parse_hex;
use crate::core::sql::lexer::{Lexer, Tok};

/// 字符串字面量的最大字节数。
const MAX_LITERAL: usize = 4000;

/// 新行的 ROWID 由这个结尾要求返回，见 [`rewrite`]。
const RETURNING: &str = " RETURNING ROWID";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Datum<'a> {
    Null,
    Text(Cow<'a, str>),
    Raw(Vec<u8>),
}

/// 一个绑定变量在各行的值。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Column<'a>(pub Vec<Datum<'a>>);

impl Column<'_> {
    pub fn is_raw(&self) -> bool {
        self.0.iter().any(|d| matches!(d, Datum::Raw(_)))
    }

    /// 最长的值的字节数。
    pub fn max_len(&self) -> usize {
        self.0
            .iter()
            .map(|d| match d {
                Datum::Null => 0,
                Datum::Text(t) => t.len(),
                Datum::Raw(b) => b.len(),
            })
            .max()
            .unwrap_or(0)
    }
}

/// 改写后的语句，按位置绑定 columns；returning 时最后还有一个接收 ROWID 的变量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound<'a> {
    pub sql: String,
    pub columns: Vec<Column<'a>>,
    pub rows: usize,
    pub returning: bool,
}

/// 需要绑定变量时返回改写后的语句。
pub fn rewrite(sql: &str) -> Option<Bound<'_>> {
    let mut lx = Lexer::new(sql);
    let first = lx.next()?.2;
    let insert = first.is("INSERT");
    if !(insert || first.is("UPDATE") || first.is("DELETE") || first.is("MERGE")) {
        return None;
    }
    if let Some(b) = many_rows(sql, insert) {
        return Some(b);
    }
    let body = sql.strip_suffix(RETURNING).filter(|_| insert);
    let mut b = long_literals(body.unwrap_or(sql)).unwrap_or_else(|| Bound {
        sql: body.unwrap_or(sql).to_string(),
        columns: Vec::new(),
        rows: 1,
        returning: false,
    });
    if body.is_some() {
        b.returning = true;
        b.sql.push_str(" RETURNING ROWID INTO :rd_rowid");
    }
    (b.returning || !b.columns.is_empty()).then_some(b)
}

/// 分号隔开的多条 UPDATE：`= 常量` 换成绑定变量，改写后一样的合成一组。只有一条时返回 None。
pub fn updates(sql: &str) -> Option<Vec<Bound<'_>>> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("UPDATE") || !sql.contains(';') {
        return None;
    }
    let mut out: Vec<Bound> = Vec::new();
    let mut count = 0;
    let (mut text, mut values, mut copied) = (String::new(), Vec::new(), 0);
    loop {
        let t = lx.next();
        match t {
            Some((_, end, Tok::Punct('='))) => {
                let mut p = Values { s: sql, i: end };
                if let Some(d) = p.operand() {
                    text.push_str(&sql[copied..end]);
                    values.push(d);
                    text.push_str(&format!(" :rd{}", values.len()));
                    copied = p.i;
                    lx.i = p.i;
                }
            }
            None | Some((_, _, Tok::Punct(';'))) => {
                let (start, end) = t.as_ref().map_or((sql.len(), sql.len()), |t| (t.0, t.1));
                text.push_str(&sql[copied..start]);
                copied = end;
                let s = text.trim();
                if !s.is_empty() {
                    count += 1;
                    add_row(&mut out, s, std::mem::take(&mut values));
                }
                text.clear();
                if t.is_none() {
                    break;
                }
            }
            _ => {}
        }
    }
    (count > 1).then_some(out)
}

/// 放进写法相同的一组；同一个变量里不能既有文本又有二进制。
fn add_row<'a>(out: &mut Vec<Bound<'a>>, sql: &str, values: Vec<Datum<'a>>) {
    let fits = |c: &Column, d: &Datum| match d {
        Datum::Null => true,
        Datum::Text(_) => !c.is_raw(),
        Datum::Raw(_) => !c.0.iter().any(|d| matches!(d, Datum::Text(_))),
    };
    let same = out
        .iter_mut()
        .find(|b| b.sql == sql && b.columns.iter().zip(&values).all(|(c, d)| fits(c, d)));
    match same {
        Some(b) => {
            b.rows += 1;
            for (c, d) in b.columns.iter_mut().zip(values) {
                c.0.push(d);
            }
        }
        None => out.push(Bound {
            sql: sql.to_string(),
            columns: values.into_iter().map(|d| Column(vec![d])).collect(),
            rows: 1,
            returning: false,
        }),
    }
}

/// `INSERT INTO t (列) VALUES (…), (…)` 和 `MERGE INTO t USING (VALUES (…), (…)) s (列) ON …`。
/// 值必须都是常量，只有一行或者有其他写法时返回 None。
fn many_rows(sql: &str, insert: bool) -> Option<Bound<'_>> {
    // 只在开头找 VALUES：INSERT 的列清单之后，或者 MERGE 的 USING 之后。
    let mut lx = Lexer::new(sql);
    let mut depth = 0;
    let (start, at) = loop {
        let (start, end, t) = lx.next()?;
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            t if t.is("VALUES") => break (start, end),
            t if t.is("SELECT") || t.is("WHEN") => return None,
            _ => {}
        }
    };
    if depth != i32::from(!insert) {
        return None;
    }
    let mut p = Values { s: sql, i: at };
    let mut columns: Vec<Column> = Vec::new();
    let mut rows = 0;
    loop {
        p.punct(b'(')?;
        let mut n = 0;
        loop {
            let d = p.value()?;
            if rows == 0 {
                columns.push(Column::default());
            }
            columns.get_mut(n)?.0.push(d);
            n += 1;
            if p.punct(b',').is_none() {
                break;
            }
        }
        p.punct(b')')?;
        if n != columns.len() {
            return None;
        }
        rows += 1;
        if p.punct(b',').is_none() {
            break;
        }
    }
    let rest = &sql[p.i..];
    if (insert && rows < 2) || (insert && !rest.trim().is_empty()) {
        return None;
    }
    let holders: Vec<String> = (1..=columns.len()).map(|i| format!(":rd{i}")).collect();
    let text = if insert {
        format!("{}VALUES ({})", &sql[..start], holders.join(", "))
    } else {
        // `(…) s (a, b)` 这样给子查询的列命名也是 23ai 才有的写法，改成在子查询里命名。
        let after = rest.trim_start().strip_prefix(')')?;
        let mut lx = Lexer::new(after);
        let alias = lx.next()?;
        if lx.next()?.2 != Tok::Punct('(') {
            return None;
        }
        let mut names = Vec::new();
        loop {
            let (s, e, t) = lx.next()?;
            t.ident()?;
            names.push(&after[s..e]);
            match lx.next()?.2 {
                Tok::Punct(',') => {}
                Tok::Punct(')') => break,
                _ => return None,
            }
        }
        if names.len() != holders.len() {
            return None;
        }
        let list: Vec<String> = holders
            .iter()
            .zip(names)
            .map(|(h, n)| format!("{h} AS {n}"))
            .collect();
        format!(
            "{}SELECT {} FROM dual) {}{}",
            &sql[..start],
            list.join(", "),
            &after[alias.0..alias.1],
            &after[lx.i..]
        )
    };
    Some(Bound {
        sql: text,
        columns,
        rows,
        returning: false,
    })
}

/// 超过长度限制的字符串和 HEXTORAW 换成绑定变量。
fn long_literals(sql: &str) -> Option<Bound<'_>> {
    if sql.len() <= MAX_LITERAL {
        return None;
    }
    let mut out = String::new();
    let mut columns = Vec::new();
    let mut copied = 0;
    let mut lx = Lexer::new(sql);
    // 前面两个记号的开始位置，用来认出 HEXTORAW('…')。
    let mut before: [Option<(usize, bool)>; 2] = [None, None];
    while let Some((start, end, t)) = lx.next() {
        let long = end - start > MAX_LITERAL && sql[start..].starts_with('\'');
        if let Tok::Quoted(v) = &t
            && long
            && v.len() > MAX_LITERAL
        {
            let raw = match before {
                [Some((from, true)), Some((open, _))] if sql[open..].starts_with('(') => {
                    parse_hex(v).map(|b| (from, b))
                }
                _ => None,
            };
            let (from, to, d) = match raw {
                Some((from, b)) => {
                    lx.next()?;
                    (from, lx.i, Datum::Raw(b))
                }
                None => (start, end, Datum::Text(Cow::Owned(v.clone()))),
            };
            out.push_str(&sql[copied..from]);
            columns.push(Column(vec![d]));
            out.push_str(&format!(":rd{}", columns.len()));
            copied = to;
        }
        before = [before[1], Some((start, t.is("HEXTORAW")))];
    }
    if columns.is_empty() {
        return None;
    }
    out.push_str(&sql[copied..]);
    Some(Bound {
        sql: out,
        columns,
        rows: 1,
        returning: false,
    })
}

/// 读取 VALUES 后面的常量。
struct Values<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Values<'a> {
    fn space(&mut self) {
        let b = self.s.as_bytes();
        while b.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    fn punct(&mut self, c: u8) -> Option<()> {
        self.space();
        (self.s.as_bytes().get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    fn string(&mut self) -> Option<Cow<'a, str>> {
        self.punct(b'\'')?;
        let mut out = Cow::Borrowed("");
        loop {
            let rest = &self.s[self.i..];
            let p = rest.find('\'')?;
            let doubled = rest.as_bytes().get(p + 1) == Some(&b'\'');
            let part = &rest[..p + usize::from(doubled)];
            if out.is_empty() {
                out = Cow::Borrowed(part);
            } else {
                out.to_mut().push_str(part);
            }
            self.i += p + 1 + usize::from(doubled);
            if !doubled {
                return Some(out);
            }
        }
    }

    fn word(&mut self, w: &str) -> bool {
        let rest = &self.s[self.i..];
        let found = rest
            .get(..w.len())
            .is_some_and(|r| r.eq_ignore_ascii_case(w))
            && !rest[w.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if found {
            self.i += w.len();
        }
        found
    }

    /// `=` 后面单独的一个常量，后面是下一项、下一个条件或者语句结束。
    fn operand(&mut self) -> Option<Datum<'a>> {
        let d = self.value()?;
        let end = self.i;
        self.space();
        let ends = matches!(self.s.as_bytes().get(self.i), None | Some(b',' | b';'))
            || self.word("WHERE")
            || self.word("AND");
        self.i = end;
        ends.then_some(d)
    }

    fn value(&mut self) -> Option<Datum<'a>> {
        self.space();
        let b = self.s.as_bytes();
        match *b.get(self.i)? {
            b'\'' => Some(Datum::Text(self.string()?)),
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let start = self.i;
                self.i += 1;
                while let Some(&c) = b.get(self.i) {
                    let sign = matches!(c, b'+' | b'-') && matches!(b[self.i - 1], b'e' | b'E');
                    if !(c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E') || sign) {
                        break;
                    }
                    self.i += 1;
                }
                let t = &self.s[start..self.i];
                t.parse::<f64>()
                    .is_ok()
                    .then_some(Datum::Text(Cow::Borrowed(t)))
            }
            _ if self.word("NULL") => Some(Datum::Null),
            _ if self.word("HEXTORAW") => {
                self.punct(b'(')?;
                let v = parse_hex(&self.string()?)?;
                self.punct(b')')?;
                Some(if v.is_empty() {
                    Datum::Null
                } else {
                    Datum::Raw(v)
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Datum<'_> {
        Datum::Text(Cow::Borrowed(s))
    }

    #[test]
    fn rows() {
        let b = rewrite(
            "INSERT INTO \"T\" (\"A\", \"B\", \"C\") VALUES\n(1, 'a''b', HEXTORAW('00FF')),\n(-2.5e3, NULL, NULL), (3,'''',HEXTORAW(''))",
        )
        .unwrap();
        assert_eq!(
            b.sql,
            "INSERT INTO \"T\" (\"A\", \"B\", \"C\") VALUES (:rd1, :rd2, :rd3)"
        );
        assert_eq!(b.rows, 3);
        assert_eq!(b.columns[0].0, [text("1"), text("-2.5e3"), text("3")]);
        assert_eq!(b.columns[1].0, [text("a'b"), Datum::Null, text("'")]);
        assert_eq!(
            b.columns[2].0,
            [Datum::Raw(vec![0, 255]), Datum::Null, Datum::Null]
        );
        for sql in [
            "INSERT INTO t VALUES (1)",
            "INSERT INTO t VALUES (1), (1, 2)",
            "INSERT INTO t VALUES (1), (SYSDATE)",
            "INSERT INTO t VALUES (1), (1 + 2)",
            "INSERT INTO t VALUES (1), (2) RETURNING id INTO :x",
            "INSERT INTO t SELECT 1 FROM dual",
            "SELECT * FROM t",
        ] {
            assert_eq!(rewrite(sql), None, "{sql}");
        }
    }

    #[test]
    fn merge() {
        let b = rewrite(
            "MERGE INTO \"T\" t USING (VALUES ('1', 'a'), ('2', NULL)) s (\"ID\", \"N\") ON (t.\"ID\" = s.\"ID\") \
             WHEN NOT MATCHED THEN INSERT (\"ID\") VALUES (s.\"ID\")",
        )
        .unwrap();
        assert_eq!(
            b.sql,
            "MERGE INTO \"T\" t USING (SELECT :rd1 AS \"ID\", :rd2 AS \"N\" FROM dual) s ON (t.\"ID\" = s.\"ID\") \
             WHEN NOT MATCHED THEN INSERT (\"ID\") VALUES (s.\"ID\")"
        );
        assert_eq!(b.rows, 2);
        assert_eq!(b.columns[1].0, [text("a"), Datum::Null]);
    }

    #[test]
    fn many_updates() {
        let b = updates(
            "UPDATE \"T\" SET \"A\" = 'x;''y', \"B\" = 1.5 WHERE \"ID\" = 1 AND \"K\" IS NULL;\n\
             UPDATE \"T\" SET \"A\" = NULL WHERE \"ID\" = 2;\n\
             UPDATE \"T\" SET \"A\" = NULL, \"B\" = -2 WHERE \"ID\" = 3 AND \"K\" IS NULL;\n\
             UPDATE \"T\" SET \"A\" = HEXTORAW('FF') WHERE \"ID\" = 4;\n\
             UPDATE \"T\" SET \"A\" = 'z' WHERE \"ID\" = 5;\n\
             UPDATE \"T\" SET \"A\" = \"B\" + 1, \"C\" = 1 + 2 WHERE \"ID\" = 6",
        )
        .unwrap();
        let got: Vec<_> = b.iter().map(|b| (b.sql.as_str(), b.rows)).collect();
        assert_eq!(
            got,
            [
                (
                    "UPDATE \"T\" SET \"A\" = :rd1, \"B\" = :rd2 WHERE \"ID\" = :rd3 AND \"K\" IS NULL",
                    2
                ),
                ("UPDATE \"T\" SET \"A\" = :rd1 WHERE \"ID\" = :rd2", 2),
                ("UPDATE \"T\" SET \"A\" = :rd1 WHERE \"ID\" = :rd2", 1),
                (
                    "UPDATE \"T\" SET \"A\" = \"B\" + 1, \"C\" = 1 + 2 WHERE \"ID\" = :rd1",
                    1
                ),
            ]
        );
        assert_eq!(b[0].columns[0].0, [text("x;'y"), Datum::Null]);
        assert_eq!(b[0].columns[2].0, [text("1"), text("3")]);
        assert_eq!(b[1].columns[0].0, [Datum::Null, Datum::Raw(vec![255])]);
        for sql in [
            "UPDATE t SET a = ';' WHERE id = 1",
            "UPDATE t SET a = 1;",
            "DELETE FROM t; DELETE FROM t",
        ] {
            assert_eq!(updates(sql), None, "{sql}");
        }
    }

    #[test]
    fn long() {
        let (t, h) = ("中''".repeat(1500), "AB".repeat(2500));
        let sql = format!("UPDATE t SET a = '{t}', b = HEXTORAW('{h}'), c = 'x' WHERE id = 1");
        let b = rewrite(&sql).unwrap();
        assert_eq!(
            b.sql,
            "UPDATE t SET a = :rd1, b = :rd2, c = 'x' WHERE id = 1"
        );
        assert_eq!(b.columns[0].0, [text(&"中'".repeat(1500))]);
        assert_eq!(b.columns[1].0, [Datum::Raw(vec![0xab; 2500])]);
        assert_eq!(rewrite(&format!("SELECT '{t}' FROM dual")), None);
    }

    #[test]
    fn returning() {
        let b = rewrite("INSERT INTO t (a) VALUES ('1') RETURNING ROWID").unwrap();
        assert_eq!(
            b.sql,
            "INSERT INTO t (a) VALUES ('1') RETURNING ROWID INTO :rd_rowid"
        );
        assert!(b.returning && b.columns.is_empty());
    }
}
