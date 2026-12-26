//! 改写和解析 CREATE 语句用的简单记号切分：单词、带引号的名称和字符串、单个符号，跳过空白和注释。

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// 不带引号的单词（关键字或标识符），保留原文。
    Word(String),
    /// 带引号的标识符或字符串，已去掉引号。
    Quoted(String),
    Punct(char),
}

impl Tok {
    pub(crate) fn is(&self, kw: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }

    /// 作为名称时的值。
    pub(crate) fn ident(&self) -> Option<&str> {
        match self {
            Tok::Word(w) | Tok::Quoted(w) => Some(w),
            Tok::Punct(_) => None,
        }
    }
}

pub(crate) struct Lexer<'a> {
    pub(crate) s: &'a str,
    pub(crate) i: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Lexer { s, i: 0 }
    }

    /// 下一个记号和它在原文中的范围。
    pub(crate) fn next(&mut self) -> Option<(usize, usize, Tok)> {
        let b = self.s.as_bytes();
        loop {
            while self.i < b.len() && b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
            if self.s[self.i..].starts_with("--") {
                self.i = self.s[self.i..]
                    .find('\n')
                    .map_or(b.len(), |p| self.i + p + 1);
            } else if self.s[self.i..].starts_with("/*") {
                self.i = self.s[self.i + 2..]
                    .find("*/")
                    .map_or(b.len(), |p| self.i + p + 4);
            } else {
                break;
            }
        }
        let start = self.i;
        let c = *b.get(start)?;
        let close = match c {
            b'"' | b'`' | b'\'' => Some(c),
            b'[' => Some(b']'),
            _ => None,
        };
        if let Some(close) = close {
            let mut value = String::new();
            let mut j = start + 1;
            loop {
                let rest = &self.s[j..];
                let p = rest.find(close as char)?;
                value.push_str(&rest[..p]);
                j += p + 1;
                if close != b']' && b.get(j) == Some(&close) {
                    value.push(close as char);
                    j += 1;
                    continue;
                }
                break;
            }
            self.i = j;
            return Some((start, j, Tok::Quoted(value)));
        }
        let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
        if ident(c) {
            let mut j = start;
            while j < b.len() && ident(b[j]) {
                j += 1;
            }
            self.i = j;
            return Some((start, j, Tok::Word(self.s[start..j].to_string())));
        }
        let ch = self.s[start..].chars().next()?;
        self.i = start + ch.len_utf8();
        Some((start, self.i, Tok::Punct(ch)))
    }

    /// 可能带库名前缀的名称：返回范围和最后一段的名称。
    pub(crate) fn name(&mut self) -> Option<(usize, usize, String)> {
        let (start, mut end, tok) = self.next()?;
        let mut name = tok.ident()?.to_string();
        let save = self.i;
        match self.next() {
            Some((_, _, Tok::Punct('.'))) => {
                let (_, e, t) = self.next()?;
                name = t.ident()?.to_string();
                end = e;
            }
            _ => self.i = save,
        }
        Some((start, end, name))
    }

    /// 跳过可选的 IF NOT EXISTS。
    pub(crate) fn if_not_exists(&mut self) -> Option<()> {
        let save = self.i;
        if self.next()?.2.is("IF") {
            (self.next()?.2.is("NOT") && self.next()?.2.is("EXISTS")).then_some(())
        } else {
            self.i = save;
            Some(())
        }
    }
}
