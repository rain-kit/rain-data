//! 把一段 SQL 拆成多条语句：识别字符串、引号标识符、注释、PostgreSQL 的 $$ 字符串、
//! MySQL 的 DELIMITER 命令、SQLite 触发器里的 BEGIN ... END、PostgreSQL 函数的 BEGIN ATOMIC ... END，
//! 以及 Oracle 的 PL/SQL（见 [`PlSql`]）、单独一行的 `/` 和 q'[...]' 字符串。
//! SQL Server 以 GO 分隔的批次为单位，见 [`super::tsql::batches`]。

use serde::Serialize;

use super::tsql;
use crate::core::db::{DbKind, terminate};

/// 一条语句在原文中的位置，不含结尾的分隔符和前后空白。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stmt {
    /// 字节偏移，后端截取语句用。
    #[serde(skip)]
    pub start: usize,
    #[serde(skip)]
    pub end: usize,
    /// UTF-16 偏移，前端编辑器用。
    #[serde(rename = "start")]
    pub start16: usize,
    #[serde(rename = "end")]
    pub end16: usize,
    /// 执行的次数，只有 SQL Server 的 `GO n` 不是 1。
    #[serde(skip)]
    pub repeat: u32,
}

impl Stmt {
    pub fn text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.start..self.end]
    }
}

struct Splitter<'a> {
    src: &'a str,
    b: &'a [u8],
    kind: DbKind,
    i: usize,
    delimiter: String,
    out: Vec<(usize, usize)>,
    /// 当前语句第一个有效字符的位置，还没有内容时为 None。
    start: Option<usize>,
    /// 当前语句开头的几个关键字（大写），用来识别 CREATE TRIGGER、CREATE FUNCTION。
    words: Vec<String>,
    /// 当前语句的主体可以是 BEGIN ... END，里面的分号不结束语句，见 [`Splitter::has_body`]。
    body: bool,
    /// 上一个单词是 BEGIN，用来识别 PostgreSQL 的 BEGIN ATOMIC。
    begin: bool,
    /// 上一个单词是 ClickHouse 的 INSERT 语句里的 FORMAT，下一个是格式名。
    format: bool,
    /// 主体内 BEGIN/CASE 与 END 的嵌套深度。
    depth: usize,
    /// Oracle 的 PL/SQL 主体。
    plsql: PlSql,
    /// 已经完整处理到的位置：最后一个分隔符或 DELIMITER 命令之后。
    consumed: usize,
    /// 只判断第一条语句是不是 PL/SQL，见 [`is_plsql`]。
    stop_at_unit: bool,
    found_unit: bool,
}

/// 跟踪 Oracle 语句里 PL/SQL 的嵌套，判断一个分号是不是语句的结尾。
#[derive(Default)]
struct PlSql {
    /// 语句开头的关键字还没有认完。
    head: Vec<String>,
    /// 语句是 PL/SQL：匿名块，或 CREATE 函数、过程、包、触发器、类型体。结尾的分号是语句的一部分。
    unit: bool,
    /// 语句是 WITH FUNCTION ... SELECT：主查询开始之前的分号不结束语句。
    with: bool,
    frames: Vec<Frame>,
    /// 读到了 FUNCTION、PROCEDURE 等，后面的 IS / AS 开始它的主体。
    pending: Option<Frame>,
    parens: usize,
    /// 上一个单词。
    last: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// 块或子程序：还在声明部分，之后的 BEGIN 属于它。
    Declare,
    /// 包、类型体、复合触发器：里面是子程序的声明，可以有 BEGIN 开始的初始化部分。
    Package,
    /// BEGIN 之后，以及 IF、LOOP、CASE。
    Body,
}

impl PlSql {
    fn word(&mut self, w: &str) {
        let w = w.to_ascii_uppercase();
        let last = std::mem::replace(&mut self.last, w.clone());
        if self.head.len() < 8 {
            self.head.push(w.clone());
            self.classify();
        }
        // WITH 的主查询开始。
        if self.with && self.frames.is_empty() && self.pending.is_none() && w == "SELECT" {
            self.with = false;
        }
        if !self.unit && !self.with {
            return;
        }
        // END 后面是 IF、LOOP、CASE 或名称，不是新的开头。
        if last == "END" {
            return;
        }
        let top = self.frames.last().copied();
        match w.as_str() {
            "IS" | "AS" if self.parens == 0 => {
                if let Some(f) = self.pending.take() {
                    self.frames.push(f);
                }
            }
            // AS LANGUAGE JAVA NAME ...、AS MLE ...、IS EXTERNAL 没有主体。
            "LANGUAGE" | "MLE" | "EXTERNAL"
                if matches!(last.as_str(), "IS" | "AS") && top == Some(Frame::Declare) =>
            {
                self.frames.pop();
            }
            "DECLARE" => self.frames.push(Frame::Declare),
            "BEGIN" => match self.frames.last_mut() {
                Some(f) if *f != Frame::Body => *f = Frame::Body,
                _ => self.frames.push(Frame::Body),
            },
            "IF" | "LOOP" | "CASE" if top == Some(Frame::Body) => self.frames.push(Frame::Body),
            // 声明部分的默认值里也可以有 CASE 表达式。
            "CASE" if top.is_some() => self.frames.push(Frame::Body),
            "END" => {
                self.frames.pop();
            }
            "FUNCTION" | "PROCEDURE" if matches!(top, Some(Frame::Declare | Frame::Package)) => {
                self.pending = Some(Frame::Declare);
            }
            "TRIGGER" if last == "COMPOUND" => self.frames.push(Frame::Package),
            "BEFORE" | "AFTER" | "INSTEAD" if top == Some(Frame::Package) => {
                self.pending = Some(Frame::Declare);
            }
            _ => {}
        }
    }

    /// 按语句开头的关键字判断是不是 PL/SQL。
    fn classify(&mut self) {
        if self.unit || self.with {
            return;
        }
        let head: Vec<&str> = self.head.iter().map(String::as_str).collect();
        match head.as_slice() {
            ["BEGIN" | "DECLARE"] => self.unit = true,
            ["WITH", "FUNCTION" | "PROCEDURE"] => {
                self.with = true;
                self.pending = Some(Frame::Declare);
            }
            ["CREATE", rest @ ..] => {
                let mut rest = rest;
                while let [
                    "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE" | "FORCE" | "NOFORCE",
                    tail @ ..,
                ] = rest
                {
                    rest = tail;
                }
                match rest {
                    ["FUNCTION" | "PROCEDURE"] => {
                        self.unit = true;
                        self.pending = Some(Frame::Declare);
                    }
                    ["PACKAGE"] | ["TYPE", "BODY"] | ["CLASS"] => {
                        self.unit = true;
                        self.pending = Some(Frame::Package);
                    }
                    ["TRIGGER"] => self.unit = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// 读到分号：语句在这里结束时返回 true。
    fn semicolon(&mut self) -> bool {
        // 只有声明没有主体的子程序。
        if !self.frames.is_empty() {
            self.pending = None;
        }
        self.last.clear();
        self.frames.is_empty() && !self.with
    }
}

/// 写进脚本时给语句加上结尾：分号，Oracle、达梦的 PL/SQL 再加单独一行的 `/`，SQL Server 再加单独一行的 GO。
pub fn finish(sql: &str, kind: DbKind) -> String {
    let s = sql.trim_end();
    if kind == DbKind::Mssql {
        if s.lines().next_back().is_some_and(|l| l.trim() == "GO") {
            return s.to_string();
        }
        // 过程等的定义原样保留，加上分号会成为定义的一部分。
        return if tsql::is_module_sql(s) {
            format!("{s}\nGO")
        } else {
            format!("{}\nGO", terminate(s))
        };
    }
    if kind.plsql() {
        if s.ends_with("\n/") {
            return s.to_string();
        }
        // 后面还跟着其他语句的（如启用触发器）已经带了 /。
        if !s.contains("\n/\n") && is_plsql(s) {
            return format!("{};\n/", s.trim_end_matches(';'));
        }
    }
    terminate(s)
}

/// Oracle 和达梦的 PL/SQL：匿名块，或主体是 PL/SQL 的 CREATE 语句。执行时要保留结尾的分号。
pub fn is_plsql(sql: &str) -> bool {
    let mut s = Splitter::new(sql, DbKind::Oracle, ";");
    s.stop_at_unit = true;
    s.run(true).found_unit
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

impl<'a> Splitter<'a> {
    fn new(src: &'a str, kind: DbKind, delimiter: &str) -> Self {
        Splitter {
            src,
            b: src.as_bytes(),
            kind,
            i: 0,
            delimiter: delimiter.into(),
            out: Vec::new(),
            start: None,
            words: Vec::new(),
            body: false,
            begin: false,
            format: false,
            depth: 0,
            plsql: PlSql::default(),
            consumed: 0,
            stop_at_unit: false,
            found_unit: false,
        }
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.b.get(self.i + off).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.b[self.i..].starts_with(s.as_bytes())
    }

    fn mark_content(&mut self) {
        if self.start.is_none() {
            self.start = Some(self.i);
        }
    }

    /// 结束当前语句，end 是语句内容之后的位置（分隔符之前）。
    fn finish(&mut self, end: usize) {
        if let Some(start) = self.start.take() {
            let end = start + self.src[start..end].trim_end().len();
            if end > start {
                self.out.push((start, end));
            }
        }
        self.words.clear();
        self.body = false;
        self.begin = false;
        self.format = false;
        self.depth = 0;
        self.plsql = PlSql::default();
    }

    /// 单独一行的 `/`（前后可以有空白），self.i 指向它。
    fn slash_line(&self) -> bool {
        let blank = |s: &str| s.bytes().all(|c| c.is_ascii_whitespace());
        let line = self.src[..self.i].rfind('\n').map_or(0, |p| p + 1);
        let end = self.src[self.i..]
            .find('\n')
            .map_or(self.src.len(), |p| self.i + p);
        blank(&self.src[line..self.i]) && blank(&self.src[self.i + 1..end])
    }

    /// Oracle 的 q'[...]'，self.i 指向引号，前面是 q 或 nq。
    fn is_q_quote(&self) -> bool {
        let at = |n: usize| self.i.checked_sub(n).map(|p| self.b[p]);
        matches!(at(1), Some(b'q' | b'Q'))
            && match at(2) {
                Some(b'n' | b'N') => at(3).is_none_or(|c| !is_ident(c)),
                c => c.is_none_or(|c| !is_ident(c)),
            }
            && self.src[self.i + 1..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace())
    }

    fn skip_q_quote(&mut self) {
        let Some(open) = self.src[self.i + 1..].chars().next() else {
            self.i = self.b.len();
            return;
        };
        let close = match open {
            '[' => ']',
            '(' => ')',
            '{' => '}',
            '<' => '>',
            c => c,
        };
        let body = self.i + 1 + open.len_utf8();
        let end = format!("{close}'");
        self.i = self.src[body..]
            .find(&end)
            .map_or(self.b.len(), |p| body + p + end.len());
    }

    fn skip_line(&mut self) {
        while let Some(c) = self.peek(0) {
            self.i += 1;
            if c == b'\n' {
                break;
            }
        }
    }

    fn skip_block_comment(&mut self) {
        let nested = matches!(self.kind, DbKind::Postgres | DbKind::Clickhouse);
        let mut level = 0usize;
        while self.i < self.b.len() {
            if self.starts_with("/*") {
                level += 1;
                self.i += 2;
                if !nested && level > 1 {
                    level = 1;
                }
            } else if self.starts_with("*/") {
                self.i += 2;
                level -= 1;
                if level == 0 {
                    return;
                }
            } else {
                self.i += 1;
            }
        }
    }

    /// 从 self.i 处的引号开始，跳到对应的结束引号之后。引号重复两次表示引号本身。
    fn skip_quoted(&mut self, close: u8, backslash: bool) {
        self.i += 1;
        while let Some(c) = self.peek(0) {
            if backslash && c == b'\\' {
                self.i += 2;
                continue;
            }
            self.i += 1;
            if c == close {
                if self.peek(0) == Some(close) && close != b']' {
                    self.i += 1;
                    continue;
                }
                return;
            }
        }
    }

    /// PostgreSQL 的 $tag$ ... $tag$，self.i 指向第一个 $。不是 $ 字符串时返回 false。
    fn try_dollar(&mut self) -> bool {
        if self.i > 0 && is_ident(self.b[self.i - 1]) {
            return false;
        }
        let mut j = self.i + 1;
        while j < self.b.len() && is_ident(self.b[j]) && self.b[j] != b'$' {
            j += 1;
        }
        if j >= self.b.len() || self.b[j] != b'$' {
            return false;
        }
        let tag = &self.src[self.i..=j];
        if tag.len() > 2 && tag.as_bytes()[1].is_ascii_digit() {
            return false;
        }
        let body = j + 1;
        self.i = match self.src[body..].find(tag) {
            Some(p) => body + p + tag.len(),
            None => self.b.len(),
        };
        true
    }

    /// MySQL 客户端命令 DELIMITER xx，只在语句开头识别，整行不算语句。
    fn try_delimiter_command(&mut self) -> bool {
        const KW: &str = "DELIMITER";
        let rest = &self.src[self.i..];
        let b = rest.as_bytes();
        if b.len() <= KW.len()
            || !b[..KW.len()].eq_ignore_ascii_case(KW.as_bytes())
            || !b[KW.len()].is_ascii_whitespace()
        {
            return false;
        }
        let line_end = rest.find('\n').unwrap_or(rest.len());
        let d = rest[KW.len()..line_end].trim();
        if d.is_empty() {
            return false;
        }
        self.delimiter = d.to_string();
        self.i += line_end;
        true
    }

    fn word(&mut self) {
        let s = self.i;
        while self.peek(0).is_some_and(is_ident) {
            self.i += 1;
        }
        if self.kind.plsql() {
            self.plsql.word(&self.src[s..self.i]);
            return;
        }
        if self.kind == DbKind::Clickhouse {
            return self.insert_format(&self.src[s..self.i]);
        }
        if !matches!(self.kind, DbKind::Sqlite | DbKind::Postgres) {
            return;
        }
        let w = &self.src[s..self.i];
        if self.words.len() < 4 {
            self.words.push(w.to_ascii_uppercase());
            self.body = self.has_body();
        }
        if !self.body {
            return;
        }
        let is = |k: &str| w.eq_ignore_ascii_case(k);
        // PostgreSQL 只有 BEGIN ATOMIC 开始主体，它之前的 CASE（参数默认值）不算。
        let opens = if self.kind == DbKind::Postgres {
            (self.begin && is("ATOMIC")) || (self.depth > 0 && is("CASE"))
        } else {
            is("BEGIN") || is("CASE")
        };
        self.begin = is("BEGIN");
        if opens {
            self.depth += 1;
        } else if is("END") {
            self.depth = self.depth.saturating_sub(1);
        }
    }

    /// ClickHouse 的 `INSERT INTO t FORMAT CSV 数据`：格式名后面的数据不是 SQL，里面的引号和分号不算数。
    /// 数据到空行或以分号结尾的行为止。VALUES 的数据照常拆分。
    fn insert_format(&mut self, w: &str) {
        if self.words.is_empty() {
            self.words.push(w.to_ascii_uppercase());
        }
        if self.words[0] != "INSERT" || self.plsql.parens > 0 {
            return;
        }
        if !std::mem::take(&mut self.format) {
            self.format = w.eq_ignore_ascii_case("FORMAT");
            return;
        }
        if w.eq_ignore_ascii_case("VALUES") {
            return;
        }
        while self.peek(0).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
        if matches!(self.peek(0), None | Some(b';')) {
            return;
        }
        loop {
            let rest = &self.src[self.i..];
            let line = rest.split('\n').next().unwrap_or_default();
            let text = line.trim_end();
            if text.ends_with(';') {
                self.i += text.len() - 1;
                return;
            }
            if text.is_empty() || line.len() == rest.len() {
                // 空行：语句到这里结束；没有空行时到末尾。
                self.i += line.len();
                if self.i < self.b.len() {
                    self.finish(self.i);
                    self.consumed = self.i;
                }
                return;
            }
            self.i += line.len() + 1;
        }
    }

    /// SQLite 的触发器，PostgreSQL 的函数和存储过程（主体可以写成 BEGIN ATOMIC ... END）。
    fn has_body(&self) -> bool {
        let w: Vec<&str> = self.words.iter().map(String::as_str).collect();
        match self.kind {
            DbKind::Sqlite => matches!(
                w.as_slice(),
                ["CREATE", "TRIGGER", ..] | ["CREATE", "TEMP" | "TEMPORARY", "TRIGGER", ..]
            ),
            DbKind::Postgres => matches!(
                w.as_slice(),
                ["CREATE", "FUNCTION" | "PROCEDURE", ..]
                    | ["CREATE", "OR", "REPLACE", "FUNCTION" | "PROCEDURE"]
            ),
            _ => false,
        }
    }

    /// eof 为 false 时，最后一段没有分隔符结尾的内容不算语句，留给调用方和后面的内容一起再拆。
    fn run(mut self, eof: bool) -> Self {
        let mysql = self.kind == DbKind::Mysql;
        let clickhouse = self.kind == DbKind::Clickhouse;
        let oracle = self.kind.plsql();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if oracle && self.stop_at_unit && (self.plsql.unit || self.plsql.head.len() >= 8) {
                self.found_unit = self.plsql.unit;
                return self;
            }
            if oracle && c == b'/' && self.slash_line() {
                let end = self.i;
                self.i += 1;
                self.finish(end);
                self.consumed = self.i;
                continue;
            }
            if oracle && c == b';' {
                if self.start.is_none() || self.plsql.semicolon() {
                    let end = self.i;
                    self.i += 1;
                    self.finish(if self.plsql.unit { self.i } else { end });
                    self.consumed = self.i;
                } else {
                    self.i += 1;
                }
                continue;
            }
            if self.start.is_none() && mysql && self.try_delimiter_command() {
                self.consumed = self.i;
                continue;
            }
            if !oracle && self.depth == 0 && self.starts_with(&self.delimiter.clone()) {
                let end = self.i;
                self.i += self.delimiter.len();
                self.finish(end);
                self.consumed = self.i;
                continue;
            }
            match c {
                b'-' if self.peek(1) == Some(b'-')
                    && (!mysql || self.peek(2).is_none_or(|c| c.is_ascii_whitespace())) =>
                {
                    self.skip_line()
                }
                b'#' if mysql || (clickhouse && matches!(self.peek(1), Some(b' ' | b'!'))) => {
                    self.skip_line()
                }
                b'/' if self.kind == DbKind::Dameng && self.peek(1) == Some(b'/') => {
                    self.skip_line()
                }
                // MySQL 的 /*! ... */ 是会执行的条件注释，当作语句内容。
                b'/' if self.peek(1) == Some(b'*') && !(mysql && self.peek(2) == Some(b'!')) => {
                    self.skip_block_comment()
                }
                b'\'' if oracle && self.is_q_quote() => self.skip_q_quote(),
                b'\'' => {
                    self.mark_content();
                    let backslash = mysql
                        || clickhouse
                        || (self.kind == DbKind::Postgres
                            && self.i > 0
                            && matches!(self.b[self.i - 1], b'e' | b'E')
                            && (self.i < 2 || !is_ident(self.b[self.i - 2])));
                    self.skip_quoted(b'\'', backslash);
                }
                b'"' => {
                    self.mark_content();
                    self.skip_quoted(b'"', mysql || clickhouse);
                }
                b'`' if self.kind != DbKind::Postgres && !oracle => {
                    self.mark_content();
                    self.skip_quoted(b'`', clickhouse);
                }
                b'[' if self.kind == DbKind::Sqlite => {
                    self.mark_content();
                    self.skip_quoted(b']', false);
                }
                b'$' if self.kind == DbKind::Postgres || clickhouse => {
                    self.mark_content();
                    if !self.try_dollar() {
                        self.i += 1;
                    }
                }
                c if c.is_ascii_whitespace() => self.i += 1,
                c if is_ident(c) => {
                    self.mark_content();
                    self.word();
                }
                _ => {
                    self.mark_content();
                    match c {
                        b'(' => self.plsql.parens += 1,
                        b')' => self.plsql.parens = self.plsql.parens.saturating_sub(1),
                        _ => {}
                    }
                    self.i += 1;
                }
            }
        }
        if eof {
            self.found_unit = self.plsql.unit;
            self.finish(self.b.len());
            self.consumed = self.b.len();
        }
        self
    }
}

/// 流式拆分的结果，见 [`split_complete`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// 完整语句的字节范围。
    pub stmts: Vec<(usize, usize)>,
    /// 和 stmts 对应的执行次数（SQL Server 的 `GO n`），其他数据库为空，都执行一次。
    pub repeats: Vec<u32>,
    /// 这个位置之前的内容已经处理完，之后的内容要和后面读到的内容一起再拆。
    pub consumed: usize,
    /// 处理到 consumed 时的分隔符（MySQL 的 DELIMITER 命令会改变它），下一段从它开始。
    pub delimiter: String,
}

/// 拆分大文件的一段。delimiter 是上一段结束时的分隔符，开始时为 ";"。
/// eof 为 false 时只返回以分隔符结尾的语句；调用方应在换行处截断，保证 DELIMITER 命令所在的行是完整的。
pub fn split_complete(sql: &str, kind: DbKind, delimiter: &str, eof: bool) -> Chunk {
    if kind == DbKind::Mssql {
        let b = tsql::batches(sql, eof);
        return Chunk {
            stmts: b.list.iter().map(|b| (b.start, b.end)).collect(),
            repeats: b.list.iter().map(|b| b.repeat).collect(),
            consumed: b.consumed,
            delimiter: delimiter.into(),
        };
    }
    let s = Splitter::new(sql, kind, delimiter).run(eof);
    Chunk {
        stmts: s.out,
        repeats: Vec::new(),
        consumed: s.consumed,
        delimiter: s.delimiter,
    }
}

/// 拆分语句，空语句和只有注释的部分不算。
pub fn split(sql: &str, kind: DbKind) -> Vec<Stmt> {
    let Chunk {
        stmts: ranges,
        repeats,
        ..
    } = split_complete(sql, kind, ";", true);
    let mut out = Vec::with_capacity(ranges.len());
    let (mut pos, mut pos16) = (0usize, 0usize);
    for (i, (start, end)) in ranges.into_iter().enumerate() {
        let start16 = pos16 + super::utf16_len(&sql[pos..start]);
        let end16 = start16 + super::utf16_len(&sql[start..end]);
        out.push(Stmt {
            start,
            end,
            start16,
            end16,
            repeat: repeats.get(i).copied().unwrap_or(1),
        });
        (pos, pos16) = (end, end16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str, kind: DbKind) -> Vec<String> {
        split(sql, kind)
            .iter()
            .map(|s| s.text(sql).to_string())
            .collect()
    }

    #[test]
    fn clickhouse() {
        let k = DbKind::Clickhouse;
        assert_eq!(
            texts(
                "SELECT 'a\\';b', `c\\`;`; # 注释; x\nSELECT $$;$$; /* a /* ; */ ; */ SELECT 2",
                k
            ),
            ["SELECT 'a\\';b', `c\\`;`", "SELECT $$;$$", "SELECT 2"]
        );
        // 内联数据里的引号和分号。
        assert_eq!(
            texts(
                "INSERT INTO t (format, a) FORMAT CSV\n1,it's;x\n2,b\n\nSELECT 1; INSERT INTO t FORMAT TSV 1\t';\nSELECT 2",
                k
            ),
            [
                "INSERT INTO t (format, a) FORMAT CSV\n1,it's;x\n2,b",
                "SELECT 1",
                "INSERT INTO t FORMAT TSV 1\t'",
                "SELECT 2"
            ]
        );
        assert_eq!(
            texts(
                "INSERT INTO t FORMAT Values (';'); SELECT 1 FORMAT CSV; SELECT 2",
                k
            ),
            [
                "INSERT INTO t FORMAT Values (';')",
                "SELECT 1 FORMAT CSV",
                "SELECT 2"
            ]
        );
        // 读到一半时留给后面的内容。
        let c = split_complete("SELECT 1; INSERT INTO t FORMAT CSV\n1,'", k, ";", false);
        assert_eq!((c.stmts.len(), c.consumed), (1, 9));
    }

    #[test]
    fn basic() {
        assert_eq!(
            texts("select 1; select 2;\n\n  select 3  ", DbKind::Mysql),
            ["select 1", "select 2", "select 3"]
        );
        assert!(texts("  ;; -- only comment\n /* x */ ", DbKind::Postgres).is_empty());
    }

    #[test]
    fn strings_and_identifiers() {
        assert_eq!(
            texts(r"select 'a;b', 'it''s;', `x;y`; select 2", DbKind::Mysql),
            [r"select 'a;b', 'it''s;', `x;y`", "select 2"]
        );
        assert_eq!(
            texts(r"select 'a\';b'; select 2", DbKind::Mysql),
            [r"select 'a\';b'", "select 2"]
        );
        // PostgreSQL 普通字符串里的反斜杠不转义，E'' 才转义。
        assert_eq!(
            texts(r"select 'a\'; select E'b\';c'; select 3", DbKind::Postgres),
            [r"select 'a\'", r"select E'b\';c'", "select 3"]
        );
        assert_eq!(
            texts(r#"select "a;b" from [t;1]; select 2"#, DbKind::Sqlite),
            [r#"select "a;b" from [t;1]"#, "select 2"]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            texts(
                "select 1 -- a;b\n; # c;d\nselect 2 /* e;f */;",
                DbKind::Mysql
            ),
            ["select 1 -- a;b", "select 2 /* e;f */"]
        );
        // MySQL 的 -- 后面必须有空白才是注释。
        assert_eq!(
            texts("select 1--1; select 2", DbKind::Mysql),
            ["select 1--1", "select 2"]
        );
        // PostgreSQL 块注释可以嵌套。
        assert_eq!(
            texts("/* a /* b; */ c; */ select 1; select 2", DbKind::Postgres),
            ["select 1", "select 2"]
        );
        // 开头的注释不算语句内容。
        assert_eq!(texts("-- note\nselect 1", DbKind::Sqlite), ["select 1"]);
        // MySQL 条件注释会执行，是语句内容。
        assert_eq!(
            texts("/*!40101 SET NAMES utf8 */;\nselect 1", DbKind::Mysql),
            ["/*!40101 SET NAMES utf8 */", "select 1"]
        );
    }

    #[test]
    fn dollar_quoted() {
        let sql = "create function f() returns int as $$ begin; return 1; end $$ language plpgsql;\n\
                   select $tag$ ; $$ $tag$; select $1";
        assert_eq!(
            texts(sql, DbKind::Postgres),
            [
                "create function f() returns int as $$ begin; return 1; end $$ language plpgsql",
                "select $tag$ ; $$ $tag$",
                "select $1"
            ]
        );
    }

    #[test]
    fn mysql_delimiter() {
        let sql = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END //\nDELIMITER ;\nCALL p();";
        assert_eq!(
            texts(sql, DbKind::Mysql),
            [
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "CALL p()"
            ]
        );
    }

    #[test]
    fn sqlite_trigger() {
        let sql = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = CASE WHEN 1 THEN 2 END; DELETE FROM u; END; SELECT 1";
        assert_eq!(
            texts(sql, DbKind::Sqlite),
            [
                "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = CASE WHEN 1 THEN 2 END; DELETE FROM u; END",
                "SELECT 1"
            ]
        );
        assert_eq!(texts("BEGIN; COMMIT;", DbKind::Sqlite), ["BEGIN", "COMMIT"]);
    }

    #[test]
    fn postgres_begin_atomic() {
        let f = "CREATE FUNCTION f(a int DEFAULT CASE WHEN true THEN 1 END) RETURNS int LANGUAGE sql\nBEGIN ATOMIC\n  \
                 SELECT CASE WHEN a > 1 THEN 1 ELSE 2 END;\n  SELECT a;\nEND";
        let p = "create or replace procedure p(a int) begin /* x; */ atomic insert into t values (a); delete from u; end";
        let sql = format!("{f};\n{p};\nSELECT 1");
        assert_eq!(texts(&sql, DbKind::Postgres), [f, p, "SELECT 1"]);
        for cut in 1..12 {
            assert_eq!(
                streamed(&sql, DbKind::Postgres, cut),
                [f, p, "SELECT 1"],
                "cut = {cut}"
            );
        }
        // 事务的 BEGIN、END 和其他函数照常按分号拆开。
        assert_eq!(
            texts(
                "BEGIN; SELECT 1; END; CREATE FUNCTION g() RETURNS int RETURN 1; SELECT 2",
                DbKind::Postgres
            ),
            [
                "BEGIN",
                "SELECT 1",
                "END",
                "CREATE FUNCTION g() RETURNS int RETURN 1",
                "SELECT 2"
            ]
        );
    }

    #[test]
    fn mssql_batches() {
        let sql = "DECLARE @a int = 1;\nSELECT @a, '中';\nGO 3\nCREATE PROC p AS\nSELECT 1;\nSELECT 2;\nGO\nSELECT 3";
        let want = [
            "DECLARE @a int = 1;\nSELECT @a, '中';",
            "CREATE PROC p AS\nSELECT 1;\nSELECT 2;",
            "SELECT 3",
        ];
        assert_eq!(texts(sql, DbKind::Mssql), want);
        assert_eq!(split(sql, DbKind::Mssql)[0].repeat, 3);
        for cut in 1..12 {
            assert_eq!(streamed(sql, DbKind::Mssql, cut), want, "cut = {cut}");
        }
        let f = |s: &str| finish(s, DbKind::Mssql);
        assert_eq!(f("DROP TABLE t"), "DROP TABLE t;\nGO");
        assert_eq!(f("DROP TABLE t;\nGO\n"), "DROP TABLE t;\nGO");
        assert_eq!(
            f("CREATE VIEW v AS SELECT 1 a"),
            "CREATE VIEW v AS SELECT 1 a\nGO"
        );
    }

    #[test]
    fn oracle_finish() {
        let f = |s: &str| finish(s, DbKind::Oracle);
        assert_eq!(f("SELECT 1 FROM dual\n"), "SELECT 1 FROM dual;");
        assert_eq!(f("SELECT 1 FROM dual;"), "SELECT 1 FROM dual;");
        assert_eq!(f("BEGIN NULL; END;"), "BEGIN NULL; END;\n/");
        assert_eq!(f("BEGIN NULL; END"), "BEGIN NULL; END;\n/");
        assert_eq!(f("BEGIN NULL; END;\n/"), "BEGIN NULL; END;\n/");
        let trigger =
            "CREATE OR REPLACE TRIGGER t BEFORE INSERT ON a FOR EACH ROW BEGIN NULL; END;";
        assert_eq!(f(trigger), format!("{trigger}\n/"));
        let enabled = format!("{trigger}\n/\nALTER TRIGGER t ENABLE");
        assert_eq!(f(&enabled), format!("{enabled};"));
        assert_eq!(finish("SELECT 1", DbKind::Mysql), "SELECT 1;");
    }

    #[test]
    fn oracle_plsql() {
        let units = [
            "BEGIN\n  IF a > 1 THEN NULL; END IF;\n  FOR r IN (SELECT 1 FROM dual) LOOP NULL; END LOOP;\n  x := CASE WHEN a THEN 1 END;\n  CASE a WHEN 1 THEN NULL; END CASE;\nEND;",
            "DECLARE\n  n NUMBER := 1;\n  PROCEDURE p;\n  PROCEDURE p IS BEGIN NULL; END p;\n  FUNCTION f(a NUMBER DEFAULT CAST(1 AS NUMBER)) RETURN NUMBER IS BEGIN RETURN a; END;\nBEGIN\n  p;\n  DECLARE m NUMBER; BEGIN NULL; END;\nEND;",
            "CREATE OR REPLACE FUNCTION f(a IN NUMBER) RETURN NUMBER IS\n  n NUMBER;\nBEGIN\n  RETURN a; -- ;\nEND f;",
            "create or replace editionable package pk as\n  c constant number := 1;\n  procedure p(a number);\n  function f return number;\nend pk;",
            "CREATE OR REPLACE PACKAGE BODY pk AS\n  n NUMBER;\n  PROCEDURE p(a NUMBER) IS BEGIN NULL; END;\n  FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END;\nBEGIN\n  n := 1;\nEND pk;",
            "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW WHEN (new.a IS NULL)\nDECLARE n NUMBER;\nBEGIN\n  :new.a := 1;\nEND;",
            "CREATE TRIGGER tr FOR UPDATE ON t COMPOUND TRIGGER\n  n NUMBER;\n  BEFORE STATEMENT IS BEGIN n := 0; END BEFORE STATEMENT;\n  AFTER EACH ROW IS BEGIN n := n + 1; END AFTER EACH ROW;\nEND tr;",
            "CREATE TYPE BODY ty AS\n  MEMBER FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END;\nEND;",
            "CREATE FUNCTION j(a VARCHAR2) RETURN VARCHAR2 AS LANGUAGE JAVA NAME 'A.b(java.lang.String) return java.lang.String';",
        ];
        let plain = [
            "SELECT q'[it's; ]', nq'!a;b!', 'x;' FROM dual",
            "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END;\nSELECT f FROM dual",
            "CREATE TYPE ty AS OBJECT (a NUMBER, MEMBER FUNCTION f RETURN NUMBER)",
            "CREATE TABLE t (a NUMBER)",
            "SELECT 1 / 2 FROM dual",
        ];
        let mut sql = String::new();
        let mut want = Vec::new();
        // 单元之间有没有单独一行的 / 都要能拆开。
        for (i, u) in units.iter().enumerate() {
            sql.push_str(u);
            sql.push_str(if i % 2 == 0 { "\n/\n" } else { "\n" });
            want.push(u.to_string());
        }
        for p in plain {
            sql.push_str(p);
            sql.push_str(";\n");
            want.push(p.to_string());
        }
        sql.push_str("SELECT 2 FROM dual\n / \nSELECT 3 FROM dual");
        want.extend(["SELECT 2 FROM dual".into(), "SELECT 3 FROM dual".into()]);
        assert_eq!(texts(&sql, DbKind::Oracle), want);
        for cut in [1, 2, 3, 5, 7, 11, 40] {
            assert_eq!(streamed(&sql, DbKind::Oracle, cut), want, "cut = {cut}");
        }
        for u in units {
            assert!(is_plsql(u), "{u}");
        }
        for p in plain {
            assert!(!is_plsql(p), "{p}");
        }
        assert!(is_plsql("/* c */ BEGIN NULL; END;"));
    }

    /// 按任意位置切成几段依次拆分，结果应与一次拆完相同。
    fn streamed(sql: &str, kind: DbKind, cut: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = String::new();
        let mut delimiter = ";".to_string();
        let mut rest = sql;
        loop {
            let take = rest.char_indices().nth(cut).map_or(rest.len(), |(i, _)| i);
            buf.push_str(&rest[..take]);
            rest = &rest[take..];
            let eof = rest.is_empty();
            let limit = if eof {
                buf.len()
            } else {
                buf.rfind('\n').map_or(0, |i| i + 1)
            };
            let c = split_complete(&buf[..limit], kind, &delimiter, eof);
            out.extend(c.stmts.iter().map(|&(s, e)| buf[s..e].to_string()));
            delimiter = c.delimiter;
            buf.drain(..c.consumed);
            if eof {
                return out;
            }
        }
    }

    #[test]
    fn streaming() {
        let sql = "select 1;\nselect 'a;\nb';\nDELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END //\n\
                   DELIMITER ;\n/* c;\n */ select 2;\nselect 3";
        let want = texts(sql, DbKind::Mysql);
        assert_eq!(want.len(), 5);
        for cut in 1..12 {
            assert_eq!(streamed(sql, DbKind::Mysql, cut), want, "cut = {cut}");
        }
        let c = split_complete("select 1; sel", DbKind::Postgres, ";", false);
        assert_eq!(c.stmts, [(0, 8)]);
        assert_eq!(c.consumed, 9);
        let c = split_complete(
            "DELIMITER $$\nselect 1$$\nselect",
            DbKind::Mysql,
            ";",
            false,
        );
        assert_eq!((c.stmts.len(), c.delimiter.as_str()), (1, "$$"));
    }

    #[test]
    fn utf16_offsets() {
        let sql = "select '中文😀'; select 2";
        let s = split(sql, DbKind::Mysql);
        assert_eq!((s[0].start16, s[0].end16), (0, 13));
        assert_eq!((s[1].start16, s[1].end16), (15, 23));
        assert_eq!(s[1].text(sql), "select 2");
    }
}
