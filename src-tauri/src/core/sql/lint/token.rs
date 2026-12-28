//! 检查用的记号切分：按方言识别字符串、引号标识符、注释、参数和符号，规则与 `split.rs` 一致。

use crate::core::db::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum T {
    /// 不带引号的单词：关键字或标识符。
    Word,
    /// 带引号的标识符。
    Ident,
    /// 字符串（含前缀，如 `E'..'`、`_utf8mb4'..'`）和 PostgreSQL 的 `$$` 字符串。
    Str,
    Num,
    /// 参数和变量：`?`、`$1`、`:name`、`@x`。
    Param,
    /// 单个符号。
    Punct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tok {
    pub start: usize,
    pub end: usize,
    pub t: T,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unclosed {
    Str,
    Ident,
    Comment,
    Dollar,
}

pub(crate) struct Scan<'a> {
    pub src: &'a str,
    pub toks: Vec<Tok>,
    /// 没闭合的字符串、标识符或注释：开头那几个字符的范围。之后的内容都算在它里面。
    pub unclosed: Option<(usize, usize, Unclosed)>,
    /// 有 MySQL 的条件注释 `/*! */` 或优化器提示 `/*+ */`，里面的内容会被执行。
    pub special_comment: bool,
    /// MySQL 里后面没有空白的 `--`，不是注释。
    pub dashes: Vec<usize>,
}

impl<'a> Scan<'a> {
    pub fn text(&self, i: usize) -> &'a str {
        let t = self.toks[i];
        &self.src[t.start..t.end]
    }

    /// 第 i 个记号是这个关键字（不区分大小写，不带引号）。
    pub fn is(&self, i: usize, kw: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.t == T::Word) && self.text(i).eq_ignore_ascii_case(kw)
    }

    /// 第 i 个记号是这个符号。
    pub fn punct(&self, i: usize, c: char) -> bool {
        self.toks.get(i).is_some_and(|t| t.t == T::Punct) && self.text(i).starts_with(c)
    }

    /// 是名称：单词或带引号的标识符。
    pub fn is_name(&self, i: usize) -> bool {
        self.toks
            .get(i)
            .is_some_and(|t| matches!(t.t, T::Word | T::Ident))
    }

    /// 名称去掉引号后的值，以及是否带引号。
    pub fn name(&self, i: usize) -> (String, bool) {
        let t = self.toks[i];
        let s = &self.src[t.start..t.end];
        if t.t != T::Ident {
            return (s.to_string(), false);
        }
        let (open, close) = (s.as_bytes()[0], s.as_bytes()[s.len() - 1]);
        let inner = &s[1..s.len() - 1];
        let unescaped = if open == b'[' {
            inner.replace("]]", "]")
        } else {
            let q = close as char;
            inner.replace(&format!("{q}{q}"), &q.to_string())
        };
        (unescaped, true)
    }

    /// 匹配的右括号的位置，没有时为记号总数。
    pub fn matching(&self, open: usize) -> usize {
        let mut depth = 0usize;
        for i in open..self.toks.len() {
            if self.punct(i, '(') {
                depth += 1;
            } else if self.punct(i, ')') {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
        }
        self.toks.len()
    }
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// 切分一条语句（或一段脚本），遇到没闭合的字符串或注释时停止。
pub(crate) fn scan(src: &str, kind: DbKind) -> Scan<'_> {
    let b = src.as_bytes();
    let mysql = kind == DbKind::Mysql;
    let pg = kind == DbKind::Postgres;
    let sqlite = kind == DbKind::Sqlite;
    let oracle = kind.plsql();
    let mssql = kind == DbKind::Mssql;
    let clickhouse = kind == DbKind::Clickhouse;
    // 临时表和名称里的 #、@。
    let part = |c: u8| {
        is_ident(c) || c == b'$' || (oracle && c == b'#') || (mssql && matches!(c, b'#' | b'@'))
    };
    let mut s = Scan {
        src,
        toks: Vec::new(),
        unclosed: None,
        special_comment: false,
        dashes: Vec::new(),
    };
    let mut i = 0;
    let push = |s: &mut Scan, start: usize, end: usize, t: T| s.toks.push(Tok { start, end, t });
    // 从 i 处的引号开始找结束引号，返回结束引号之后的位置。
    let quoted = |i: usize, close: u8, backslash: bool| -> Option<usize> {
        let mut j = i + 1;
        while j < b.len() {
            let c = b[j];
            if backslash && c == b'\\' {
                j += 2;
                continue;
            }
            j += 1;
            if c == close {
                if b.get(j) == Some(&close) && (close != b']' || mssql) {
                    j += 1;
                    continue;
                }
                return Some(j);
            }
        }
        None
    };
    while i < b.len() {
        let c = b[i];
        match c {
            c if c.is_ascii_whitespace() => i += 1,
            b'-' if b.get(i + 1) == Some(&b'-') => {
                let next = b.get(i + 2).copied();
                if !mysql || next.is_none_or(|c| c.is_ascii_whitespace()) {
                    i = src[i..].find('\n').map_or(b.len(), |p| i + p + 1);
                } else {
                    if next.is_some_and(|c| !c.is_ascii_digit() && !b"(.@'\"`".contains(&c)) {
                        s.dashes.push(i);
                    }
                    push(&mut s, i, i + 1, T::Punct);
                    i += 1;
                }
            }
            b'/' if kind == DbKind::Dameng && b.get(i + 1) == Some(&b'/') => {
                i = src[i..].find('\n').map_or(b.len(), |p| i + p + 1)
            }
            b'#' if mysql || (clickhouse && matches!(b.get(i + 1), Some(b' ' | b'!'))) => {
                i = src[i..].find('\n').map_or(b.len(), |p| i + p + 1)
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                if mysql && matches!(b.get(i + 2), Some(b'!' | b'+')) {
                    s.special_comment = true;
                }
                let mut level = 0usize;
                let mut j = i;
                let mut closed = false;
                while j < b.len() {
                    if b[j..].starts_with(b"/*") {
                        level = if pg || mssql || clickhouse {
                            level + 1
                        } else {
                            1
                        };
                        j += 2;
                    } else if b[j..].starts_with(b"*/") {
                        j += 2;
                        level -= 1;
                        if level == 0 {
                            closed = true;
                            break;
                        }
                    } else {
                        j += 1;
                    }
                }
                if !closed {
                    s.unclosed = Some((i, i + 2, Unclosed::Comment));
                    return s;
                }
                i = j;
            }
            b'\'' => {
                // 紧挨着的前缀（E、N、X、B、_utf8mb4）和字符串算一个记号。
                let mut start = i;
                if let Some(last) = s.toks.last()
                    && last.t == T::Word
                    && last.end == i
                {
                    start = last.start;
                    s.toks.pop();
                }
                let backslash = mysql
                    || clickhouse
                    || (pg
                        && i > 0
                        && matches!(b[i - 1], b'e' | b'E')
                        && (i < 2 || !is_ident(b[i - 2])));
                // Oracle 的 `q'[…]'`、`nq'{…}'`：到对应的结束符加单引号为止。
                let alternative =
                    oracle && matches!(b[start..i].to_ascii_lowercase().as_slice(), b"q" | b"nq");
                let end = match src[i + 1..].chars().next() {
                    Some(open) if alternative => {
                        let close = match open {
                            '[' => ']',
                            '{' => '}',
                            '(' => ')',
                            '<' => '>',
                            c => c,
                        };
                        let from = i + 1 + open.len_utf8();
                        let tail = format!("{close}'");
                        src[from..].find(&tail).map(|p| from + p + tail.len())
                    }
                    _ => quoted(i, b'\'', backslash),
                };
                match end {
                    Some(end) => {
                        push(&mut s, start, end, T::Str);
                        i = end;
                    }
                    None => {
                        s.unclosed = Some((i, i + 1, Unclosed::Str));
                        return s;
                    }
                }
            }
            b'"' => {
                let (t, u) = if mysql {
                    (T::Str, Unclosed::Str)
                } else {
                    (T::Ident, Unclosed::Ident)
                };
                match quoted(i, b'"', mysql || clickhouse) {
                    Some(end) => {
                        push(&mut s, i, end, t);
                        i = end;
                    }
                    None => {
                        s.unclosed = Some((i, i + 1, u));
                        return s;
                    }
                }
            }
            b'`' | b'[' if (c == b'`' && !pg && !mssql) || (c == b'[' && (sqlite || mssql)) => {
                let close = if c == b'[' { b']' } else { b'`' };
                match quoted(i, close, clickhouse) {
                    Some(end) => {
                        push(&mut s, i, end, T::Ident);
                        i = end;
                    }
                    None => {
                        s.unclosed = Some((i, i + 1, Unclosed::Ident));
                        return s;
                    }
                }
            }
            b'$' if pg || clickhouse => {
                let mut j = i + 1;
                if b.get(j).is_some_and(u8::is_ascii_digit) {
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    push(&mut s, i, j, T::Param);
                    i = j;
                    continue;
                }
                while j < b.len() && is_ident(b[j]) {
                    j += 1;
                }
                let prev_ident = i > 0 && is_ident(b[i - 1]);
                if prev_ident || b.get(j) != Some(&b'$') {
                    push(&mut s, i, i + 1, T::Punct);
                    i += 1;
                    continue;
                }
                let tag = &src[i..=j];
                match src[j + 1..].find(tag) {
                    Some(p) => {
                        let end = j + 1 + p + tag.len();
                        push(&mut s, i, end, T::Str);
                        i = end;
                    }
                    None => {
                        s.unclosed = Some((i, j + 1, Unclosed::Dollar));
                        return s;
                    }
                }
            }
            b'?' => {
                let mut j = i + 1;
                while sqlite && j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                push(&mut s, i, j, T::Param);
                i = j;
            }
            b'@' | b'$' | b':'
                if b.get(i + 1)
                    .is_some_and(|&n| is_ident(n) || (c == b'@' && n == b'@'))
                    && (c != b':' || sqlite || oracle)
                    && (c != b'@' || !oracle) =>
            {
                let mut j = i + 1;
                while j < b.len() && b[j] == b'@' {
                    j += 1;
                }
                while j < b.len() && (is_ident(b[j]) || b[j] == b'$' || (mysql && b[j] == b'.')) {
                    j += 1;
                }
                push(&mut s, i, j, T::Param);
                i = j;
            }
            c if c.is_ascii_digit()
                || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) =>
            {
                let mut j = i;
                if c == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X' | b'b' | b'B')) {
                    j += 2;
                }
                while j < b.len() {
                    let d = b[j];
                    if is_ident(d)
                        || d == b'.'
                        || (matches!(d, b'+' | b'-')
                            && matches!(b[j - 1], b'e' | b'E')
                            && b[i..j]
                                .iter()
                                .all(|x| x.is_ascii_digit() || matches!(x, b'.' | b'e' | b'E')))
                    {
                        j += 1;
                    } else {
                        break;
                    }
                }
                push(&mut s, i, j, T::Num);
                i = j;
            }
            c if is_ident(c) || (mssql && c == b'#') => {
                let mut j = i;
                while j < b.len() && part(b[j]) {
                    j += 1;
                }
                push(&mut s, i, j, T::Word);
                i = j;
            }
            _ => {
                let len = src[i..].chars().next().map_or(1, char::len_utf8);
                push(&mut s, i, i + len, T::Punct);
                i += len;
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(sql: &str, kind: DbKind) -> Vec<(String, T)> {
        let s = scan(sql, kind);
        (0..s.toks.len())
            .map(|i| (s.text(i).to_string(), s.toks[i].t))
            .collect()
    }

    #[test]
    fn basic_tokens() {
        let k = kinds(
            "select a.b, 'x''y', `c d`, 1.5e-3, ? from t -- tail",
            DbKind::Mysql,
        );
        let texts: Vec<&str> = k.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            texts,
            [
                "select", "a", ".", "b", ",", "'x''y'", ",", "`c d`", ",", "1.5e-3", ",", "?",
                "from", "t"
            ]
        );
        assert_eq!(k[5].1, T::Str);
        assert_eq!(k[7].1, T::Ident);
        assert_eq!(k[9].1, T::Num);
        assert_eq!(k[11].1, T::Param);
    }

    #[test]
    fn dialect_quotes() {
        assert_eq!(kinds(r#""a""#, DbKind::Mysql)[0].1, T::Str);
        assert_eq!(kinds(r#""a""#, DbKind::Postgres)[0].1, T::Ident);
        assert_eq!(kinds("[a b]", DbKind::Sqlite)[0].1, T::Ident);
        assert_eq!(
            kinds("E'a\\'b'", DbKind::Postgres),
            [("E'a\\'b'".to_string(), T::Str)]
        );
        assert_eq!(kinds("$tag$ a ' $tag$", DbKind::Postgres)[0].1, T::Str);
        assert_eq!(kinds("$1", DbKind::Postgres)[0].1, T::Param);
        assert_eq!(
            kinds("_utf8mb4'x'", DbKind::Mysql),
            [("_utf8mb4'x'".to_string(), T::Str)]
        );
        assert_eq!(kinds("@a := @@session.x", DbKind::Mysql)[0].1, T::Param);
        assert_eq!(kinds(":name", DbKind::Sqlite)[0].1, T::Param);
        assert_eq!(kinds("a::int", DbKind::Postgres).len(), 4);
    }

    #[test]
    fn mssql() {
        let k = kinds(
            "select [a]]b], N'x', @v from #t /* /* */ */ x",
            DbKind::Mssql,
        );
        let texts: Vec<&str> = k.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            texts,
            [
                "select", "[a]]b]", ",", "N'x'", ",", "@v", "from", "#t", "x"
            ]
        );
        assert_eq!((k[1].1, k[5].1, k[7].1), (T::Ident, T::Param, T::Word));
        let s = scan("[a]]b]", DbKind::Mssql);
        assert_eq!(s.name(0), ("a]b".to_string(), true));
    }

    #[test]
    fn unclosed() {
        assert_eq!(
            scan("select 'abc", DbKind::Mysql).unclosed,
            Some((7, 8, Unclosed::Str))
        );
        assert_eq!(
            scan("select `a", DbKind::Mysql).unclosed,
            Some((7, 8, Unclosed::Ident))
        );
        assert_eq!(
            scan("select /* x", DbKind::Sqlite).unclosed,
            Some((7, 9, Unclosed::Comment))
        );
        assert_eq!(
            scan("select $x$ abc", DbKind::Postgres).unclosed,
            Some((7, 10, Unclosed::Dollar))
        );
        // PostgreSQL 的块注释可以嵌套。
        assert!(
            scan("/* a /* b */ select 1", DbKind::Postgres)
                .unclosed
                .is_some()
        );
        assert!(
            scan("/* a /* b */ select 1", DbKind::Mysql)
                .unclosed
                .is_none()
        );
        assert!(scan("select 'a\\'", DbKind::Postgres).unclosed.is_none());
        assert!(scan("select 'a\\'", DbKind::Mysql).unclosed.is_some());
    }

    #[test]
    fn comments_and_dashes() {
        let s = scan("select 1 --abc\n, 2--1 # c", DbKind::Mysql);
        assert_eq!(s.dashes, [9]);
        assert!(!s.special_comment);
        assert!(scan("select /*+ BKA(t) */ 1", DbKind::Mysql).special_comment);
        assert_eq!(kinds("select 1 --abc", DbKind::Postgres).len(), 2);
    }
}
