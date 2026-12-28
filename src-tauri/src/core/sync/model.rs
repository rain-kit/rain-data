//! 视图、例程、触发器、事件、序列的结构化模型。
//!
//! 从数据库返回的定义里拆出各个部分，结构比较按模型逐项比较：数据库补上的默认选项、选项的先后、
//! 触发事件的先后、事件没写开始时间时自动填上的创建时间等写法差异不算修改。
//! 拆不开的定义返回 None，比较时退回比较定义原文。

use serde::Serialize;

use crate::core::db::{DbKind, ObjectKind};
use crate::core::sql::lexer::{Lexer, Tok};
use crate::core::sql::split::split;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjModel {
    /// 触发器所属的表。
    pub table: String,
    /// 视图名后面括号里的列名。
    pub columns: Vec<String>,
    /// 函数、存储过程的参数，函数的返回类型。
    pub params: Vec<Param>,
    pub returns: String,
    /// 触发器的时机（BEFORE、AFTER、INSTEAD OF）、事件（排好序）和是否逐行触发。
    pub timing: String,
    pub events: Vec<String>,
    pub row_level: bool,
    /// 事件的计划（`AT ...` 或 `EVERY ... [ENDS ...]`），不含 STARTS：没写时 MySQL 填创建时间，各库都不一样。
    pub schedule: String,
    /// 其他选项，关键字大写、去掉默认值、排好序：例程的 DETERMINISTIC、SQL SECURITY、LANGUAGE，
    /// 视图的 ALGORITHM、CHECK OPTION，触发器的 WHEN 条件，事件的 ON COMPLETION，物化视图上的索引等。
    pub options: Vec<String>,
    /// 主体：视图的查询，例程、触发器、事件执行的语句。
    pub body: String,
    pub comment: String,
    pub sequence: Option<SequenceModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Param {
    /// OUT、INOUT、VARIADIC；IN 为空。
    pub mode: String,
    /// 参数名和类型。
    pub def: String,
    pub default: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceModel {
    pub data_type: String,
    pub start: Option<i64>,
    pub increment: Option<i64>,
    /// None 表示 NO MINVALUE / NO MAXVALUE。
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub cache: Option<i64>,
    pub cycle: bool,
}

impl SequenceModel {
    /// 把 old 改成 self 的 ALTER SEQUENCE 子句；没有不同时为空。
    pub fn alter_clauses(&self, old: &SequenceModel) -> Vec<String> {
        let mut out = Vec::new();
        if !self.data_type.is_empty() && !self.data_type.eq_ignore_ascii_case(&old.data_type) {
            out.push(format!("AS {}", self.data_type));
        }
        let num = |v: Option<i64>| v.map(|n| n.to_string());
        if self.increment != old.increment
            && let Some(n) = num(self.increment)
        {
            out.push(format!("INCREMENT BY {n}"));
        }
        if self.min != old.min {
            out.push(num(self.min).map_or("NO MINVALUE".into(), |n| format!("MINVALUE {n}")));
        }
        if self.max != old.max {
            out.push(num(self.max).map_or("NO MAXVALUE".into(), |n| format!("MAXVALUE {n}")));
        }
        if self.start != old.start
            && let Some(n) = num(self.start)
        {
            out.push(format!("START WITH {n}"));
        }
        if self.cache != old.cache
            && let Some(n) = num(self.cache)
        {
            out.push(format!("CACHE {n}"));
        }
        if self.cycle != old.cycle {
            out.push(if self.cycle { "CYCLE" } else { "NO CYCLE" }.into());
        }
        out
    }
}

/// 拆出对象的模型。ddl 是数据库返回的定义（可以带 DELIMITER 和 PostgreSQL 的 COMMENT ON）。
pub fn parse(kind: DbKind, obj: ObjectKind, ddl: &str) -> Option<ObjModel> {
    // T-SQL 的写法和这里的不同，只解析序列，其他对象比较原文。
    if kind == DbKind::Mssql {
        return (obj == ObjectKind::Sequence).then(|| mssql_sequence(ddl))?;
    }
    let mut m = ObjModel::default();
    let mut main: Option<&str> = None;
    for st in split(ddl, kind) {
        let text = st.text(ddl).trim().trim_end_matches(';').trim_end();
        if text.is_empty() || starts_with_ci(text, "DELIMITER") {
            continue;
        }
        if starts_with_ci(text, "COMMENT ON") {
            m.comment = comment_value(text)?;
        } else if main.is_none() && starts_with_ci(text, "CREATE") {
            main = Some(text);
        } else {
            // 物化视图上的索引等跟在后面的语句。
            m.options.push(format!("+ {}", collapse(text)));
        }
    }
    let mut t = Toks::new(main?);
    let what = header(&mut t, &mut m)?;
    let expected = match obj {
        ObjectKind::View | ObjectKind::MaterializedView => "VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Event => "EVENT",
        ObjectKind::Sequence => "SEQUENCE",
        // 只比较定义原文。
        ObjectKind::Table
        | ObjectKind::Package
        | ObjectKind::Type
        | ObjectKind::Synonym
        | ObjectKind::Dictionary => {
            return None;
        }
    };
    if what != expected {
        return None;
    }
    match obj {
        ObjectKind::View | ObjectKind::MaterializedView => view(&mut t, &mut m)?,
        ObjectKind::Function | ObjectKind::Procedure => routine(&mut t, &mut m, kind)?,
        ObjectKind::Trigger => trigger(&mut t, &mut m, kind)?,
        ObjectKind::Event => event(&mut t, &mut m)?,
        ObjectKind::Sequence => m.sequence = Some(sequence(&mut t)?),
        ObjectKind::Table
        | ObjectKind::Package
        | ObjectKind::Type
        | ObjectKind::Synonym
        | ObjectKind::Dictionary => {
            return None;
        }
    }
    m.options.sort();
    m.options.dedup();
    Some(m)
}

/// 记号和它在原文里的位置。
struct Toks<'a> {
    s: &'a str,
    v: Vec<(usize, usize, Tok)>,
    i: usize,
}

impl<'a> Toks<'a> {
    fn new(s: &'a str) -> Self {
        let mut lx = Lexer::new(s);
        let mut v = Vec::new();
        while let Some(t) = lx.next() {
            v.push(t);
        }
        Toks { s, v, i: 0 }
    }

    fn peek(&self) -> Option<&Tok> {
        self.v.get(self.i).map(|t| &t.2)
    }

    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.v.get(self.i + n).map(|t| &t.2)
    }

    fn peek_is(&self, kw: &str) -> bool {
        self.peek().is_some_and(|t| t.is(kw))
    }

    fn peek_punct(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Punct(c))
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.v.get(self.i)?.2.clone();
        self.i += 1;
        Some(t)
    }

    fn eat(&mut self, kw: &str) -> bool {
        let hit = self.peek_is(kw);
        if hit {
            self.i += 1;
        }
        hit
    }

    fn eat_punct(&mut self, c: char) -> bool {
        let hit = self.peek_punct(c);
        if hit {
            self.i += 1;
        }
        hit
    }

    /// 下一个记号的原文。
    fn next_text(&mut self) -> Option<&'a str> {
        let (s, e) = self.v.get(self.i).map(|t| (t.0, t.1))?;
        self.i += 1;
        Some(&self.s[s..e])
    }

    fn word_upper(&mut self) -> Option<String> {
        match self.next()? {
            Tok::Word(w) => Some(w.to_ascii_uppercase()),
            _ => None,
        }
    }

    /// 当前位置之后的原文。
    fn rest(&self) -> &'a str {
        let pos = self.v.get(self.i).map_or(self.s.len(), |t| t.0);
        self.s[pos..].trim()
    }

    /// 可能带库名或模式名的名称，返回最后一段。
    fn name(&mut self) -> Option<String> {
        let mut name = self.next()?.ident()?.to_string();
        while self.peek_punct('.') {
            self.i += 1;
            name = self.next()?.ident()?.to_string();
        }
        Some(name)
    }

    /// 当前是左括号时，跳到配对的右括号之后，返回括号里的原文。
    fn group(&mut self) -> Option<&'a str> {
        if !self.peek_punct('(') {
            return None;
        }
        let start = self.v[self.i].1;
        let mut depth = 0;
        while let Some((s, _, t)) = self.v.get(self.i) {
            let s = *s;
            self.i += 1;
            match t {
                Tok::Punct('(') => depth += 1,
                Tok::Punct(')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&self.s[start..s]);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// CREATE 到对象名为止的部分，返回对象类型的关键字（物化视图返回 VIEW）。
fn header(t: &mut Toks, m: &mut ObjModel) -> Option<String> {
    if !t.eat("CREATE") {
        return None;
    }
    loop {
        if t.eat("OR") {
            t.eat("REPLACE");
        } else if t.eat("ALGORITHM") {
            t.eat_punct('=');
            let v = t.word_upper()?;
            if v != "UNDEFINED" {
                m.options.push(format!("ALGORITHM={v}"));
            }
        } else if t.eat("DEFINER") {
            t.eat_punct('=');
            t.next()?;
            if t.eat_punct('@') {
                t.next()?;
            } else if t.eat_punct('(') {
                t.eat_punct(')');
            }
        } else if t.peek_is("SQL") && t.peek_at(1).is_some_and(|x| x.is("SECURITY")) {
            t.i += 2;
            let v = t.word_upper()?;
            if v != "DEFINER" {
                m.options.push(format!("SQL SECURITY {v}"));
            }
        } else if t.eat("CONSTRAINT") {
            m.options.push("CONSTRAINT".into());
        } else if t.eat("RECURSIVE") {
            m.options.push("RECURSIVE".into());
        } else if t.eat("TEMP") || t.eat("TEMPORARY") || t.eat("MATERIALIZED") || t.eat("AGGREGATE")
        {
        } else {
            break;
        }
    }
    let what = t.word_upper()?;
    if t.peek_is("IF") {
        t.i += 1;
        t.eat("NOT");
        t.eat("EXISTS");
    }
    t.name()?;
    Some(what)
}

fn view(t: &mut Toks, m: &mut ObjModel) -> Option<()> {
    if t.peek_punct('(') {
        m.columns = split_list(t.group()?)
            .into_iter()
            .map(|c| unquote(&c))
            .collect();
    }
    if t.peek_is("WITH") && t.peek_at(1) == Some(&Tok::Punct('(')) {
        t.i += 1;
        m.options
            .extend(split_list(t.group()?).iter().map(|o| norm_opt(o)));
    }
    if !t.eat("AS") {
        return None;
    }
    let mut body = t.rest();
    loop {
        let upper = body.to_ascii_uppercase();
        let tail = |suffix: &str| {
            upper
                .ends_with(suffix)
                .then(|| upper[..upper.len() - suffix.len()].trim_end().len())
        };
        if let Some(end) = tail("CHECK OPTION") {
            let head = &upper[..end];
            let (level, head) = if let Some(h) = head.strip_suffix("CASCADED") {
                ("CASCADED", h)
            } else if let Some(h) = head.strip_suffix("LOCAL") {
                ("LOCAL", h)
            } else {
                ("CASCADED", head)
            };
            let head = head.trim_end();
            let cut = head.strip_suffix("WITH")?.trim_end().len();
            m.options.push(format!("CHECK OPTION={level}"));
            body = body[..cut].trim_end();
        } else if let Some(end) = tail("WITH NO DATA") {
            m.options.push("WITH NO DATA".into());
            body = body[..end].trim_end();
        } else if let Some(end) = tail("WITH DATA") {
            body = body[..end].trim_end();
        } else {
            break;
        }
    }
    m.body = body.to_string();
    Some(())
}

fn routine(t: &mut Toks, m: &mut ObjModel, kind: DbKind) -> Option<()> {
    m.params = split_list(t.group()?)
        .iter()
        .filter_map(|p| param(p))
        .collect();
    let rest = t.rest();
    if kind == DbKind::Postgres {
        // pg_get_functiondef 每个子句一行，AS 或 BEGIN ATOMIC 之后是主体。
        let mut offset = 0;
        for line in rest.split_inclusive('\n') {
            let l = line.trim();
            let at = offset;
            offset += line.len();
            if l.is_empty() {
                continue;
            }
            if let Some(r) = strip_prefix_ci(l, "RETURNS ") {
                m.returns = collapse(r);
            } else if starts_with_ci(l, "AS ") || l.eq_ignore_ascii_case("AS") {
                m.body = dollar_body(rest[at..].trim()[2..].trim());
                return Some(());
            } else if starts_with_ci(l, "BEGIN ATOMIC") || starts_with_ci(l, "RETURN ") {
                m.body = rest[at..].trim().to_string();
                return Some(());
            } else {
                let o = norm_opt(l);
                let o = if o == "RETURNS NULL ON NULL INPUT" {
                    "STRICT".to_string()
                } else {
                    o
                };
                if !matches!(
                    o.as_str(),
                    "VOLATILE"
                        | "CALLED ON NULL INPUT"
                        | "SECURITY INVOKER"
                        | "EXTERNAL SECURITY INVOKER"
                        | "PARALLEL UNSAFE"
                        | "NOT LEAKPROOF"
                ) {
                    m.options.push(o);
                }
            }
        }
        return None;
    }
    // MySQL：RETURNS 写在参数后面同一行，特性每个一行，然后是主体。
    let mut rest = rest;
    if let Some(r) = strip_prefix_ci(rest, "RETURNS ") {
        let end = r.find('\n').unwrap_or(r.len());
        m.returns = collapse(&r[..end]);
        rest = r[end..].trim_start();
    }
    let mut t = Toks::new(rest);
    loop {
        if t.eat("COMMENT") {
            m.comment = t.next()?.ident()?.to_string();
        } else if t.eat("LANGUAGE") {
            let v = t.word_upper()?;
            if v != "SQL" {
                m.options.push(format!("LANGUAGE {v}"));
            }
        } else if t.peek_is("NOT") && t.peek_at(1).is_some_and(|x| x.is("DETERMINISTIC")) {
            t.i += 2;
        } else if t.eat("DETERMINISTIC") {
            m.options.push("DETERMINISTIC".into());
        } else if t.peek_is("CONTAINS") && t.peek_at(1).is_some_and(|x| x.is("SQL")) {
            t.i += 2;
        } else if t.peek_is("NO") && t.peek_at(1).is_some_and(|x| x.is("SQL")) {
            t.i += 2;
            m.options.push("NO SQL".into());
        } else if (t.peek_is("READS") || t.peek_is("MODIFIES"))
            && t.peek_at(1).is_some_and(|x| x.is("SQL"))
            && t.peek_at(2).is_some_and(|x| x.is("DATA"))
        {
            let v = t.word_upper()?;
            t.i += 2;
            m.options.push(format!("{v} SQL DATA"));
        } else if t.peek_is("SQL") && t.peek_at(1).is_some_and(|x| x.is("SECURITY")) {
            t.i += 2;
            let v = t.word_upper()?;
            if v != "DEFINER" {
                m.options.push(format!("SQL SECURITY {v}"));
            }
        } else {
            break;
        }
    }
    m.body = t.rest().to_string();
    Some(())
}

/// `$tag$ ... $tag$` 里面的部分；不是美元符号引用时原样返回（C 函数的 'obj', 'symbol' 等）。
fn dollar_body(s: &str) -> String {
    if let Some(rest) = s.strip_prefix('$')
        && let Some(i) = rest.find('$')
    {
        let tag = &s[..i + 2];
        let inner = &s[tag.len()..];
        if let Some(j) = inner.rfind(tag) {
            return inner[..j].trim().to_string();
        }
    }
    s.trim().to_string()
}

fn param(text: &str) -> Option<Param> {
    let mut t = Toks::new(text);
    let mode = match t.peek() {
        Some(w) if w.is("IN") => {
            t.i += 1;
            String::new()
        }
        Some(w) if w.is("OUT") || w.is("INOUT") || w.is("VARIADIC") => t.word_upper()?,
        _ => String::new(),
    };
    let rest = t.rest();
    let mut t = Toks::new(rest);
    let mut depth = 0;
    let mut split_at = None;
    while let Some((s, e, tok)) = t.v.get(t.i) {
        match tok {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Punct('=') if depth == 0 => split_at = Some((*s, *e)),
            w if depth == 0 && w.is("DEFAULT") => split_at = Some((*s, *e)),
            _ => {}
        }
        if split_at.is_some() {
            break;
        }
        t.i += 1;
    }
    let (def, default) = match split_at {
        Some((s, e)) => (&rest[..s], &rest[e..]),
        None => (rest, ""),
    };
    Some(Param {
        mode,
        def: collapse(def),
        default: collapse(default),
    })
}

fn trigger(t: &mut Toks, m: &mut ObjModel, kind: DbKind) -> Option<()> {
    m.timing = if t.eat("INSTEAD") {
        t.eat("OF");
        "INSTEAD OF".into()
    } else {
        t.word_upper()?
    };
    loop {
        let mut ev = t.word_upper()?;
        if ev == "UPDATE" && t.eat("OF") {
            let mut cols = Vec::new();
            loop {
                cols.push(t.next()?.ident()?.to_string());
                if !t.eat_punct(',') {
                    break;
                }
            }
            cols.sort();
            ev = format!("UPDATE OF {}", cols.join(", "));
        }
        m.events.push(ev);
        if !t.eat("OR") {
            break;
        }
    }
    m.events.sort();
    if !t.eat("ON") {
        return None;
    }
    m.table = t.name()?;
    let mut misc: Vec<String> = Vec::new();
    loop {
        if t.eat("FOR") {
            t.eat("EACH");
            m.row_level = t.word_upper()? == "ROW";
        } else if t.eat("WHEN") {
            m.options.push(format!("WHEN {}", collapse(t.group()?)));
        } else if t.eat("EXECUTE") {
            t.next()?;
            m.body = t.rest().to_string();
            break;
        } else if t.peek_is("FOLLOWS") || t.peek_is("PRECEDES") {
            let w = t.word_upper()?;
            m.options.push(format!("{w} {}", t.name()?));
        } else if kind == DbKind::Mysql {
            m.body = t.rest().to_string();
            break;
        } else {
            match t.next()? {
                Tok::Word(w) => misc.push(w.to_ascii_uppercase()),
                Tok::Quoted(q) => misc.push(q),
                Tok::Punct(c) => misc.push(c.to_string()),
            }
        }
    }
    let misc = misc
        .join(" ")
        .replace("NOT DEFERRABLE", "")
        .replace("INITIALLY IMMEDIATE", "");
    let misc = collapse(&misc);
    if !misc.is_empty() {
        m.options.push(misc);
    }
    Some(())
}

fn event(t: &mut Toks, m: &mut ObjModel) -> Option<()> {
    if !(t.eat("ON") && t.eat("SCHEDULE")) {
        return None;
    }
    let mut words: Vec<&str> = Vec::new();
    let mut skip = false;
    loop {
        let stop = ["ON", "ENABLE", "DISABLE", "COMMENT", "DO"];
        if t.peek().is_none_or(|x| stop.iter().any(|k| x.is(k))) {
            break;
        }
        if t.peek_is("STARTS") {
            skip = true;
        } else if t.peek_is("ENDS") {
            skip = false;
        }
        let w = t.next_text()?;
        if !skip {
            words.push(w);
        }
    }
    m.schedule = words.join(" ");
    loop {
        if t.eat("ON") {
            t.eat("COMPLETION");
            if !t.eat("NOT") {
                m.options.push("ON COMPLETION PRESERVE".into());
            }
            t.eat("PRESERVE");
        } else if t.eat("ENABLE") {
        } else if t.eat("DISABLE") {
            let mut o = "DISABLE".to_string();
            if t.eat("ON") {
                o.push_str(" ON REPLICA");
                t.next()?;
            }
            m.options.push(o);
        } else if t.eat("COMMENT") {
            m.comment = t.next()?.ident()?.to_string();
        } else if t.eat("DO") {
            m.body = t.rest().to_string();
            return Some(());
        } else {
            return None;
        }
    }
}

fn sequence(t: &mut Toks) -> Option<SequenceModel> {
    let mut s = SequenceModel::default();
    fn num(t: &mut Toks) -> Option<i64> {
        t.eat_punct('=');
        let neg = t.eat_punct('-');
        let v: i128 = match t.next()? {
            Tok::Word(w) => w.parse().ok()?,
            _ => return None,
        };
        i64::try_from(if neg { -v } else { v }).ok()
    }
    while let Some(w) = t.word_upper() {
        match w.as_str() {
            "AS" => s.data_type = t.word_upper()?.to_ascii_lowercase(),
            "START" => {
                t.eat("WITH");
                s.start = Some(num(t)?);
            }
            "INCREMENT" => {
                t.eat("BY");
                s.increment = Some(num(t)?);
            }
            "MINVALUE" => s.min = Some(num(t)?),
            "MAXVALUE" => s.max = Some(num(t)?),
            "CACHE" => s.cache = Some(num(t)?),
            "CYCLE" => s.cycle = true,
            "NOCYCLE" | "NOMINVALUE" | "NOMAXVALUE" | "NOCACHE" => {}
            "NO" => {
                t.word_upper()?;
            }
            "OWNED" => {
                t.eat("BY");
                t.name()?;
            }
            "ENGINE" => {
                t.eat_punct('=');
                t.next()?;
            }
            _ => return None,
        }
    }
    Some(s)
}

/// SQL Server 的序列。定义里的 START WITH 是当前的值，不参与比较；cache 为 0 是不缓存，None 由服务器决定。
fn mssql_sequence(ddl: &str) -> Option<ObjModel> {
    let (_, options) = ddl.split_once(" AS ")?;
    let (data_type, options) = options.split_once(" START WITH ")?;
    let words: Vec<&str> = options.trim_end_matches(';').split_whitespace().collect();
    let after = |word: &str| {
        let i = words.iter().position(|w| *w == word)?;
        let skip = usize::from(words.get(i + 1) == Some(&"BY"));
        words.get(i + 1 + skip)?.parse::<i64>().ok()
    };
    Some(ObjModel {
        sequence: Some(SequenceModel {
            data_type: data_type.trim().to_string(),
            start: None,
            increment: Some(after("INCREMENT")?),
            min: Some(after("MINVALUE")?),
            max: Some(after("MAXVALUE")?),
            cache: if options.contains(" NO CACHE") {
                Some(0)
            } else {
                after("CACHE")
            },
            cycle: words.contains(&"CYCLE"),
        }),
        ..Default::default()
    })
}

/// COMMENT ON ... IS '...' 里的注释，IS NULL 为空。
fn comment_value(text: &str) -> Option<String> {
    let mut t = Toks::new(text);
    while t.next().is_some() {
        if t.peek_is("IS") {
            t.i += 1;
            return match t.next()? {
                Tok::Quoted(q) => Some(q),
                w if w.is("NULL") => Some(String::new()),
                _ => None,
            };
        }
    }
    None
}

/// 按顶层的逗号拆开。
fn split_list(s: &str) -> Vec<String> {
    let t = Toks::new(s);
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (b, e, tok) in &t.v {
        match tok {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Punct(',') if depth == 0 => {
                out.push(s[start..*b].trim().to_string());
                start = *e;
            }
            _ => {}
        }
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        out.push(last.to_string());
    }
    out
}

fn unquote(s: &str) -> String {
    let t = Toks::new(s);
    match t.v.as_slice() {
        [(_, _, tok)] => tok.ident().unwrap_or(s).to_string(),
        _ => s.to_string(),
    }
}

/// 选项的规范写法：空白合并成一个空格，引号外的部分大写。
fn norm_opt(s: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    for c in collapse(s).chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None => {
                out.extend(c.to_uppercase());
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|h| h.eq_ignore_ascii_case(prefix))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    starts_with_ci(s, prefix).then(|| &s[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_objects() {
        let v = parse(
            DbKind::Mysql,
            ObjectKind::View,
            "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id` from `t` WITH CASCADED CHECK OPTION;",
        )
        .unwrap();
        assert_eq!(v.body, "select `t`.`id` AS `id` from `t`");
        assert_eq!(v.options, ["CHECK OPTION=CASCADED"]);
        let plain = parse(
            DbKind::Mysql,
            ObjectKind::View,
            "CREATE VIEW `v` AS select `t`.`id` AS `id` from `t` WITH CHECK OPTION",
        )
        .unwrap();
        assert_eq!(plain, v);

        let f = parse(
            DbKind::Mysql,
            ObjectKind::Function,
            "DELIMITER $$\nCREATE DEFINER=`a`@`%` FUNCTION `f`(x int, s varchar(10)) RETURNS int\n    DETERMINISTIC\n    COMMENT 'hi'\nRETURN x + 1$$\nDELIMITER ;",
        )
        .unwrap();
        assert_eq!(f.params.len(), 2);
        assert_eq!(f.params[1].def, "s varchar(10)");
        assert_eq!(
            (f.returns.as_str(), f.comment.as_str(), f.body.as_str()),
            ("int", "hi", "RETURN x + 1")
        );
        assert_eq!(f.options, ["DETERMINISTIC"]);

        let p = parse(
            DbKind::Mysql,
            ObjectKind::Procedure,
            "DELIMITER $$\nCREATE PROCEDURE `p`(IN a int, OUT b int)\n    READS SQL DATA\n    SQL SECURITY INVOKER\nBEGIN SELECT a INTO b; END$$\nDELIMITER ;",
        )
        .unwrap();
        assert_eq!(p.params[0].mode, "");
        assert_eq!(p.params[1].mode, "OUT");
        assert_eq!(p.options, ["READS SQL DATA", "SQL SECURITY INVOKER"]);
        assert_eq!(p.body, "BEGIN SELECT a INTO b; END");

        let tr = parse(
            DbKind::Mysql,
            ObjectKind::Trigger,
            "DELIMITER $$\nCREATE DEFINER=`root`@`%` TRIGGER `trg` BEFORE INSERT ON `t` FOR EACH ROW FOLLOWS `x` SET NEW.a = 1$$\nDELIMITER ;",
        )
        .unwrap();
        assert_eq!(
            (tr.timing.as_str(), tr.table.as_str(), tr.row_level),
            ("BEFORE", "t", true)
        );
        assert_eq!(tr.events, ["INSERT"]);
        assert_eq!(tr.options, ["FOLLOWS x"]);
        assert_eq!(tr.body, "SET NEW.a = 1");

        // 没写开始时间时 STARTS 是创建时间，不比较。
        let e1 = parse(
            DbKind::Mysql,
            ObjectKind::Event,
            "DELIMITER $$\nCREATE EVENT `e` ON SCHEDULE EVERY 1 DAY STARTS '2024-01-01 00:00:00' ON COMPLETION NOT PRESERVE ENABLE COMMENT 'c' DO DELETE FROM t$$\nDELIMITER ;",
        )
        .unwrap();
        let e2 = parse(
            DbKind::Mysql,
            ObjectKind::Event,
            "DELIMITER $$\nCREATE EVENT `e` ON SCHEDULE EVERY 1 DAY STARTS '2025-06-01 08:00:00' ON COMPLETION NOT PRESERVE ENABLE COMMENT 'c' DO DELETE FROM t$$\nDELIMITER ;",
        )
        .unwrap();
        assert_eq!(e1, e2);
        assert_eq!(
            (e1.schedule.as_str(), e1.body.as_str()),
            ("EVERY 1 DAY", "DELETE FROM t")
        );

        let s = parse(
            DbKind::Mysql,
            ObjectKind::Sequence,
            "CREATE SEQUENCE `s` start with 1 minvalue 1 maxvalue 9223372036854775806 increment by 1 cache 1000 nocycle ENGINE=InnoDB;",
        )
        .unwrap();
        let s = s.sequence.unwrap();
        assert_eq!(
            (s.start, s.increment, s.cache, s.cycle),
            (Some(1), Some(1), Some(1000), false)
        );
    }

    #[test]
    fn postgres_objects() {
        let f = parse(
            DbKind::Postgres,
            ObjectKind::Function,
            "CREATE OR REPLACE FUNCTION public.f(x integer, y text DEFAULT 'a'::text)\n RETURNS integer\n LANGUAGE sql\n IMMUTABLE\nAS $function$ SELECT x + 1; $function$;\nCOMMENT ON FUNCTION public.f(integer, text) IS 'note';",
        )
        .unwrap();
        assert_eq!(f.params[1].default, "'a'::text");
        assert_eq!(
            (f.returns.as_str(), f.body.as_str(), f.comment.as_str()),
            ("integer", "SELECT x + 1;", "note")
        );
        assert_eq!(f.options, ["IMMUTABLE", "LANGUAGE SQL"]);

        let a = parse(
            DbKind::Postgres,
            ObjectKind::Trigger,
            "CREATE TRIGGER trg AFTER UPDATE OF b, a OR INSERT ON public.t FOR EACH ROW WHEN ((new.a > 0)) EXECUTE FUNCTION f();",
        )
        .unwrap();
        let b = parse(
            DbKind::Postgres,
            ObjectKind::Trigger,
            "CREATE TRIGGER trg AFTER INSERT OR UPDATE OF a, b ON public.t NOT DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW WHEN ((new.a > 0)) EXECUTE PROCEDURE f();",
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.events, ["INSERT", "UPDATE OF a, b"]);
        assert_eq!(a.body, "f()");

        let s = parse(
            DbKind::Postgres,
            ObjectKind::Sequence,
            "CREATE SEQUENCE public.s\n  AS bigint\n  START WITH 100\n  INCREMENT BY 1\n  MINVALUE 1\n  MAXVALUE 9223372036854775807\n  CACHE 1\n  NO CYCLE;",
        )
        .unwrap()
        .sequence
        .unwrap();
        assert_eq!(
            (s.data_type.as_str(), s.start, s.max),
            ("bigint", Some(100), Some(i64::MAX))
        );
        let mut n = s.clone();
        n.increment = Some(5);
        n.cycle = true;
        assert_eq!(n.alter_clauses(&s), ["INCREMENT BY 5", "CYCLE"]);

        let v = parse(
            DbKind::Postgres,
            ObjectKind::MaterializedView,
            "CREATE MATERIALIZED VIEW public.mv AS\n SELECT 1 AS x\nWITH DATA;\nCREATE INDEX mv_x ON public.mv USING btree (x);",
        )
        .unwrap();
        assert_eq!(v.body, "SELECT 1 AS x");
        assert_eq!(
            v.options,
            ["+ CREATE INDEX mv_x ON public.mv USING btree (x)"]
        );
    }
}
