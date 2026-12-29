//! SQL Server 的 T-SQL：按 GO 拆成批次，把一个批次拆成语句，判断批次是否只读、有没有危险操作和事务语句。
//!
//! 变量只在一个批次里有效，所以执行的单位是批次；语句之间可以不写分号，按语句开头的保留字识别。

use std::collections::HashSet;

use super::classify::{Danger, Tx};
use super::view::strip_check_option;
use crate::core::schema::ViewDef;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 不带引号的单词：关键字、标识符、变量（@a）、临时表（#t）。
    Word,
    /// `[a]` 或 `"a"`。
    Ident,
    /// `'a'`，前面的 N 是单独的单词。
    Text,
    Number,
    Punct,
}

/// 一个记号，start、end 是字节偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Token<'a> {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    pub text: &'a str,
}

impl Token<'_> {
    pub(crate) fn is(&self, kw: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(kw)
    }

    fn any(&self, kws: &[&str]) -> bool {
        kws.iter().any(|k| self.is(k))
    }

    pub(crate) fn punct(&self, c: char) -> bool {
        self.kind == Kind::Punct && self.text.starts_with(c)
    }

    /// 作为名称时的值，去掉引号。
    pub(crate) fn ident(&self) -> Option<String> {
        match self.kind {
            Kind::Word => Some(self.text.to_string()),
            Kind::Ident => {
                let inner = self.text.get(1..self.text.len() - 1)?;
                Some(if self.text.starts_with('[') {
                    inner.replace("]]", "]")
                } else {
                    inner.replace("\"\"", "\"")
                })
            }
            _ => None,
        }
    }
}

/// 从 i 处开始的字符串或带引号的标识符的结尾，close 重复两次表示它本身；没有结尾时返回 None。
fn quoted_end(s: &str, i: usize, close: u8) -> Option<usize> {
    let b = s.as_bytes();
    let mut j = i + 1;
    while j < b.len() {
        if b[j] == close {
            if b.get(j + 1) == Some(&close) {
                j += 2;
                continue;
            }
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// 块注释的结尾，可以嵌套；没有结尾时返回 None。
fn comment_end(s: &str, i: usize) -> Option<usize> {
    let b = s.as_bytes();
    let (mut j, mut depth) = (i, 0usize);
    while j + 1 < b.len() {
        match (b[j], b[j + 1]) {
            (b'/', b'*') => {
                depth += 1;
                j += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                j += 2;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => j += 1,
        }
    }
    None
}

/// 可以出现在单词里的字符。全角空格等其他 Unicode 字符都当作分隔，SQL Server 会把其中一些当作空白。
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$')
}

/// 切分记号，跳过空白和注释。没有结尾的字符串和注释一直到最后。
pub(crate) struct Tokens<'a> {
    s: &'a str,
    i: usize,
    /// 停在没有结尾的字符串或注释里。
    pub(crate) open: bool,
}

impl<'a> Tokens<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Tokens {
            s,
            i: 0,
            open: false,
        }
    }

    fn number_end(&self) -> usize {
        let b = self.s.as_bytes();
        let digits = |mut j: usize| {
            while b.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            j
        };
        let start = self.i;
        if b[start] == b'0' && matches!(b.get(start + 1), Some(b'x' | b'X')) {
            let mut j = start + 2;
            while b.get(j).is_some_and(u8::is_ascii_hexdigit) {
                j += 1;
            }
            return j;
        }
        let mut j = digits(start);
        if b.get(j) == Some(&b'.') {
            j = digits(j + 1);
        }
        if matches!(b.get(j), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(b.get(j + 1), Some(b'+' | b'-')));
            let e = digits(j + 1 + sign);
            if e > j + 1 + sign {
                j = e;
            }
        }
        j
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let rest = &self.s[self.i..];
            let c = rest.chars().next()?;
            if c.is_whitespace() {
                self.i += c.len_utf8();
            } else if rest.starts_with("--") {
                self.i += rest.find('\n').map_or(rest.len(), |p| p + 1);
            } else if rest.starts_with("/*") {
                let end = comment_end(self.s, self.i);
                self.open = end.is_none();
                self.i = end.unwrap_or(self.s.len());
            } else {
                break;
            }
        }
        let start = self.i;
        let c = self.s[start..].chars().next()?;
        let close = match c {
            '\'' => Some((b'\'', Kind::Text)),
            '"' => Some((b'"', Kind::Ident)),
            '[' => Some((b']', Kind::Ident)),
            _ => None,
        };
        let kind = if let Some((close, kind)) = close {
            let end = quoted_end(self.s, start, close);
            self.open = end.is_none();
            self.i = end.unwrap_or(self.s.len());
            // 没有结尾时不能当名称用。
            if self.open { Kind::Punct } else { kind }
        } else if c.is_ascii_digit() {
            self.i = self.number_end();
            Kind::Number
        } else if word_char(c) && c != '$' {
            self.i = self.s[start..]
                .find(|c| !word_char(c))
                .map_or(self.s.len(), |p| start + p);
            Kind::Word
        } else {
            self.i += c.len_utf8();
            Kind::Punct
        };
        Some(Token {
            kind,
            start,
            end: self.i,
            text: &self.s[start..self.i],
        })
    }
}

/// 一个批次的位置（字节偏移，不含前后空白和 GO）和 `GO n` 指定的执行次数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Batch {
    pub start: usize,
    pub end: usize,
    pub repeat: u32,
}

pub(crate) struct Batches {
    pub list: Vec<Batch>,
    /// 最后一个 GO 所在的行之后；eof 时是结尾。
    pub consumed: usize,
}

/// 一行是不是 `GO` 或 `GO n`，后面可以有行注释。返回执行次数。
fn go_line(line: &str) -> Option<u32> {
    let line = line.trim();
    let head = line.get(..2)?;
    if !head.eq_ignore_ascii_case("GO") {
        return None;
    }
    let rest = &line[2..];
    let rest = rest.find("--").map_or(rest, |p| &rest[..p]);
    if rest.trim().is_empty() {
        return Some(1);
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let n = rest.trim();
    n.bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| n.parse().ok())
        .flatten()
}

/// 按单独一行的 GO 拆成批次，字符串、标识符和注释里的不算；只有注释的批次不要。
/// eof 为 false 时，最后一个 GO 之后的内容留到下次，没有换行结尾的 GO 也不算。
pub(crate) fn batches(sql: &str, eof: bool) -> Batches {
    let mut list = Vec::new();
    let mut consumed = 0;
    let mut first: Option<usize> = None;
    let mut last = 0;
    let mut t = Tokens::new(sql);
    while let Some(tok) = t.next() {
        if tok.is("GO") {
            let from = sql[..tok.start].rfind('\n').map_or(0, |p| p + 1);
            let to = sql[tok.start..].find('\n').map(|p| tok.start + p);
            let repeat = if sql[from..tok.start].trim().is_empty() && (eof || to.is_some()) {
                go_line(&sql[tok.start..to.unwrap_or(sql.len())])
            } else {
                None
            };
            if let Some(repeat) = repeat {
                if let Some(start) = first.take()
                    && repeat > 0
                {
                    list.push(Batch {
                        start,
                        end: last,
                        repeat,
                    });
                }
                t.i = to.map_or(sql.len(), |p| p + 1);
                consumed = t.i;
                continue;
            }
        }
        first.get_or_insert(tok.start);
        last = tok.end;
    }
    if eof {
        if let Some(start) = first {
            // 没有结尾的注释留在语句里，由服务器报错。
            let end = if t.open { sql.len() } else { last };
            list.push(Batch {
                start,
                end: start + sql[start..end].trim_end().len(),
                repeat: 1,
            });
        }
        consumed = sql.len();
    }
    Batches { list, consumed }
}

/// 批次里的一条语句。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Statement {
    /// 开头的关键字（大写）；WITH 开头的是后面主语句的关键字。
    pub verb: String,
    /// 第二个单词（大写），没有时为空。
    pub second: String,
    pub start: usize,
    pub end: usize,
    /// 括号外面有 WHERE。
    pub filtered: bool,
    /// 主体是 T-SQL 的 CREATE、ALTER：过程、函数、触发器、视图，一直到批次结尾，必须单独成为一个批次。
    pub module: bool,
}

/// 出现在括号外面时开始一条新语句的保留字。
const STARTERS: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "EXEC",
    "EXECUTE",
    "DECLARE",
    "SET",
    "PRINT",
    "IF",
    "ELSE",
    "WHILE",
    "BEGIN",
    "END",
    "GRANT",
    "REVOKE",
    "DENY",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
    "USE",
    "RETURN",
    "BREAK",
    "CONTINUE",
    "GOTO",
    "RAISERROR",
    "WAITFOR",
    "OPEN",
    "CLOSE",
    "DEALLOCATE",
    "KILL",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "BULK",
    "CHECKPOINT",
    "RECONFIGURE",
    "SHUTDOWN",
];

const QUERY_VERBS: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "MERGE"];

/// ALTER 语句里 DROP 后面跟着这些时，是另一条 DROP 语句。
const DROP_OBJECTS: &[&str] = &[
    "TABLE",
    "VIEW",
    "PROC",
    "PROCEDURE",
    "FUNCTION",
    "TRIGGER",
    "DATABASE",
    "SCHEMA",
];

/// CREATE [OR ALTER]、ALTER 后面的对象是不是过程、函数、触发器或视图。
fn is_module(tokens: &[Token], i: usize) -> bool {
    let mut j = i + 1;
    if tokens[i].is("CREATE")
        && tokens.get(j).is_some_and(|t| t.is("OR"))
        && tokens.get(j + 1).is_some_and(|t| t.is("ALTER"))
    {
        j += 2;
    }
    tokens
        .get(j)
        .is_some_and(|t| t.any(&["PROC", "PROCEDURE", "FUNCTION", "TRIGGER", "VIEW"]))
}

/// 把一个批次拆成语句。
pub(crate) fn statements(sql: &str) -> Vec<Statement> {
    let tokens: Vec<Token> = Tokens::new(sql).collect();
    let mut out: Vec<Statement> = Vec::new();
    // 当前语句还没有结束。
    let mut open = false;
    let (mut depth, mut cases) = (0usize, 0usize);
    // 当前语句里已经出现过：UPDATE 的 SET、INSERT 的 VALUES、SELECT 或 EXEC、授权语句的 TO 或 FROM。
    let mut inner = false;
    // WITH 开头，还没有读到主语句。
    let mut cte = false;
    for (i, t) in tokens.iter().enumerate() {
        if let Some(s) = out.last_mut()
            && open
            && s.module
        {
            s.end = t.end;
            continue;
        }
        if t.punct('(') {
            depth += 1;
        } else if t.punct(')') {
            depth = depth.saturating_sub(1);
        } else if t.punct(';') {
            (open, depth, cases) = (false, 0, 0);
            continue;
        }
        let prev = i.checked_sub(1).map(|p| &tokens[p]);
        let next = tokens.get(i + 1);
        // a.select 这样的名称不是关键字。
        let word = t.kind == Kind::Word && depth == 0 && !prev.is_some_and(|p| p.punct('.'));
        // 括号开头的查询，从括号里的第一个词算起。
        let mut start = !open && !t.punct('(');
        if word && open {
            let cur = out.last_mut().expect("语句已经开始");
            if t.is("CASE") {
                cases += 1;
            } else if cases > 0 && t.is("END") {
                cases -= 1;
            } else if cte && t.any(QUERY_VERBS) {
                cte = false;
                cur.verb = t.text.to_ascii_uppercase();
                cur.second = next.map_or(String::new(), |n| n.text.to_ascii_uppercase());
            } else if cases == 0 && t.any(STARTERS) {
                let after = |kws: &[&str]| prev.is_some_and(|p| p.any(kws));
                let goes_on = match cur.verb.as_str() {
                    // MERGE 必须以分号结尾。
                    "MERGE" => true,
                    "UPDATE" if t.is("SET") => !std::mem::replace(&mut inner, true),
                    "INSERT" if t.any(&["SELECT", "EXEC", "EXECUTE"]) => {
                        !std::mem::replace(&mut inner, true)
                    }
                    "GRANT" | "REVOKE" | "DENY" => !inner,
                    "ALTER" if t.any(&["ALTER", "SET"]) => true,
                    "ALTER" if t.is("DROP") => !next.is_some_and(|n| n.any(DROP_OBJECTS)),
                    // DROP TABLE IF EXISTS t
                    "DROP" | "ALTER" if t.is("IF") => next.is_some_and(|n| n.is("EXISTS")),
                    _ => false,
                } || after(&["UNION", "ALL", "EXCEPT", "INTERSECT", "FOR", "OF"])
                    // 外键的 ON DELETE、ON UPDATE；SET NOCOUNT ON 后面的是新语句。
                    || (after(&["ON"]) && matches!(cur.verb.as_str(), "CREATE" | "ALTER"));
                start = !goes_on;
            } else if t.any(&["TO", "FROM"]) || (t.is("VALUES") && cur.verb == "INSERT") {
                inner = true;
            } else if t.is("WHERE") {
                cur.filtered = true;
            } else if t.is("WITH") && after_block(prev) {
                start = true;
            }
        }
        if start {
            let verb = if t.kind == Kind::Word {
                t.text.to_ascii_uppercase()
            } else {
                String::new()
            };
            cte = verb == "WITH";
            inner = false;
            cases = 0;
            out.push(Statement {
                module: matches!(verb.as_str(), "CREATE" | "ALTER") && is_module(&tokens, i),
                second: next
                    .filter(|n| n.kind == Kind::Word)
                    .map_or(String::new(), |n| n.text.to_ascii_uppercase()),
                verb,
                start: t.start,
                end: t.end,
                filtered: false,
            });
            open = true;
        } else if let Some(s) = out.last_mut() {
            s.end = t.end;
        }
    }
    out
}

/// BEGIN、ELSE 后面的 WITH 是公用表表达式，其他位置的是表提示或选项。
fn after_block(prev: Option<&Token>) -> bool {
    prev.is_some_and(|p| p.any(&["BEGIN", "ELSE", "TRY", "CATCH"]))
}

impl Statement {
    fn begins_tx(&self) -> bool {
        self.verb == "BEGIN"
            && matches!(self.second.as_str(), "TRAN" | "TRANSACTION" | "DISTRIBUTED")
    }

    fn tx(&self) -> Option<Tx> {
        if self.begins_tx() {
            return Some(Tx::Begin);
        }
        matches!(self.verb.as_str(), "COMMIT" | "ROLLBACK").then_some(Tx::End)
    }
}

/// 批次执行完后事务的状态：以最后一条事务语句为准。`ROLLBACK TRAN 名称` 可能只回到保存点，
/// 实际的状态由驱动从服务器取得。
pub(crate) fn tx_effect(sql: &str) -> Option<Tx> {
    statements(sql).iter().rev().find_map(Statement::tx)
}

/// 批次自己先开始事务，手动提交时不用再替它开始。前面有其他操作的不算，那些操作也要能回滚。
pub(crate) fn opens_tx(sql: &str) -> bool {
    statements(sql)
        .iter()
        .find(|s| {
            !matches!(
                s.verb.as_str(),
                "SET" | "DECLARE" | "PRINT" | "USE" | "IF" | "ELSE" | "WHILE"
            ) && !(s.verb == "BEGIN" && !s.begins_tx())
        })
        .is_some_and(|s| s.tx().is_some())
}

pub(crate) fn commits(sql: &str) -> bool {
    statements(sql).iter().any(|s| s.verb == "COMMIT")
}

/// 批次里最危险的操作：DROP、TRUNCATE，再是没有 WHERE 的 DELETE、UPDATE。
pub(crate) fn danger(sql: &str) -> Option<Danger> {
    let rank = |d: &Danger| match d {
        Danger::Drop => 0,
        Danger::Truncate => 1,
        Danger::DeleteNoWhere => 2,
        Danger::UpdateNoWhere => 3,
        Danger::Mutation => 4,
    };
    statements(sql)
        .iter()
        .filter_map(|s| match s.verb.as_str() {
            "DROP" => Some(Danger::Drop),
            "TRUNCATE" => Some(Danger::Truncate),
            "DELETE" if !s.filtered => Some(Danger::DeleteNoWhere),
            "UPDATE" if !s.filtered && s.second != "STATISTICS" => Some(Danger::UpdateNoWhere),
            _ => None,
        })
        .min_by_key(rank)
}

/// 批次里全部是增删改语句。
pub(crate) fn is_dml(sql: &str) -> bool {
    let s = statements(sql);
    !s.is_empty()
        && s.iter().all(|s| {
            matches!(s.verb.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
                && s.second != "STATISTICS"
        })
}

/// 必须单独成为一个批次的语句：过程、函数、触发器、视图。
pub fn is_module_sql(sql: &str) -> bool {
    statements(sql).first().is_some_and(|s| s.module)
}

/// 出现在任何位置（引号和注释外面）都不算只读的词。大多是保留字，没有引号时不会是列名；
/// 不是保留字的几个用作列名时加上方括号就能执行。
const WRITES: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    // SELECT ... INTO 建新表。
    "INTO",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "ADD",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "REVOKE",
    "DENY",
    "BULK",
    "BACKUP",
    "RESTORE",
    "DUMP",
    "LOAD",
    "KILL",
    "DBCC",
    "CHECKPOINT",
    "RECONFIGURE",
    "SHUTDOWN",
    "SETUSER",
    "REVERT",
    "WRITETEXT",
    "UPDATETEXT",
    // 可以在其他服务器上执行任意语句。
    "OPENROWSET",
    "OPENQUERY",
    "OPENDATASOURCE",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
    "TRAN",
    // Service Broker。
    "SEND",
    "RECEIVE",
    "CONVERSATION",
    "DIALOG",
    // 锁住读到的行或表。
    "UPDLOCK",
    "XLOCK",
    "TABLOCKX",
];

/// 只读的批次里，每段（以分号隔开）只能以这些词开头。不在里面的包括不写 EXEC 直接调用过程的写法。
const READ_STARTS: &[&str] = &[
    "SELECT",
    "WITH",
    "DECLARE",
    "SET",
    "PRINT",
    "IF",
    "ELSE",
    "BEGIN",
    "END",
    "WHILE",
    "BREAK",
    "CONTINUE",
    "RETURN",
    "GOTO",
    "USE",
    "WAITFOR",
    "OPEN",
    "FETCH",
    "CLOSE",
    "DEALLOCATE",
    "RAISERROR",
    "THROW",
];

/// 整个批次只读取数据。SQL Server 没有只读的会话，这是只读连接唯一的保护，识别不了的都算写入。
pub(crate) fn is_read_only(sql: &str) -> bool {
    let mut it = Tokens::new(sql);
    let mut prev: Option<Token> = None;
    let mut at_start = true;
    let mut any = false;
    for t in it.by_ref() {
        // 1DELETE 这样粘在一起的写法，服务器会拆成两个词。
        if t.kind == Kind::Word && prev.is_some_and(|p| p.kind == Kind::Number && p.end == t.start)
        {
            return false;
        }
        if t.punct(';') {
            at_start = true;
            prev = Some(t);
            continue;
        }
        if at_start && !t.punct('(') {
            if !t.any(READ_STARTS) {
                return false;
            }
            at_start = false;
            any = true;
        }
        // 点后面的只能是名称，如 a.send。
        if t.any(WRITES) && !prev.is_some_and(|p| p.punct('.')) {
            return false;
        }
        let after = |kw: &str| prev.is_some_and(|p| p.is(kw));
        // SET TRANSACTION ISOLATION LEVEL 只影响读取。
        if t.is("TRANSACTION") && !after("SET") {
            return false;
        }
        // NEXT VALUE FOR 会推进序列；ENABLE、DISABLE TRIGGER 修改触发器。
        if (t.is("VALUE") && after("NEXT"))
            || (t.is("TRIGGER") && (after("ENABLE") || after("DISABLE")))
        {
            return false;
        }
        prev = Some(t);
    }
    any && !it.open
}

/// 只有一条查询，重新执行没有副作用。
pub(crate) fn is_pure_query(sql: &str) -> bool {
    let s = statements(sql);
    matches!(s.as_slice(), [one] if one.verb == "SELECT") && is_read_only(sql)
}

/// 解析 `CREATE [OR ALTER] VIEW`。选项（SCHEMABINDING 等）放在 options 里。
pub(crate) fn parse_view(sql: &str) -> Option<ViewDef> {
    let mut it = Tokens::new(sql).peekable();
    it.next().filter(|t| t.is("CREATE") || t.is("ALTER"))?;
    if it.next_if(|t| t.is("OR")).is_some() {
        it.next().filter(|t| t.is("ALTER"))?;
    }
    it.next().filter(|t| t.is("VIEW"))?;
    let mut v = ViewDef {
        name: it.next()?.ident()?,
        ..Default::default()
    };
    while it.next_if(|t| t.punct('.')).is_some() {
        v.name = it.next()?.ident()?;
    }
    if let Some(open) = it.next_if(|t| t.punct('(')) {
        let close = it.find(|t| t.punct(')'))?;
        v.columns = sql[open.end..close.start].trim().to_string();
    }
    let mut t = it.next()?;
    if t.is("WITH") {
        let start = t.end;
        t = it.find(|t| t.is("AS"))?;
        v.options = sql[start..t.start].trim().to_string();
    }
    if !t.is("AS") {
        return None;
    }
    let body = sql[t.end..].trim().trim_end_matches(';').trim_end();
    let (body, check) = strip_check_option(body);
    v.definition = body.to_string();
    v.check_option = check;
    Some(v)
}

/// 过程和函数里有默认值的参数，名称转成小写，带 @。
pub(crate) fn default_params(sql: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut it =
        Tokens::new(sql).skip_while(|t| !["PROC", "PROCEDURE", "FUNCTION"].iter().any(|k| t.is(k)));
    it.next();
    let mut depth = 0;
    let mut param: Option<String> = None;
    // 参数里 AS 可以写在类型前面：`@a AS int = 1`；这时前面刚好是参数名。
    let mut fresh = false;
    for t in it {
        if t.kind == Kind::Word && t.text.starts_with('@') {
            param = Some(t.text.to_lowercase());
            fresh = true;
            continue;
        }
        if t.punct('(') {
            depth += 1;
        } else if t.punct(')') {
            depth -= 1;
        } else if t.punct('=')
            && let Some(p) = param.take()
        {
            out.insert(p);
        } else if t.is("RETURNS") || (t.is("AS") && !fresh && depth == 0) {
            break;
        }
        fresh = false;
    }
    out
}

/// 批次里第 line 行（从 1 开始）第一个有效字符的字符偏移，用来标出服务器报告的出错位置。
pub fn line_position(sql: &str, line: u32) -> Option<usize> {
    let n = usize::try_from(line).ok()?.checked_sub(1)?;
    let mut pos = 0;
    for (i, l) in sql.split('\n').enumerate() {
        if i == n {
            return Some(pos + l.chars().take_while(|c| c.is_whitespace()).count());
        }
        pos += l.chars().count() + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str) -> Vec<(&str, u32)> {
        batches(sql, true)
            .list
            .iter()
            .map(|b| (&sql[b.start..b.end], b.repeat))
            .collect()
    }

    fn verbs(sql: &str) -> Vec<String> {
        statements(sql).into_iter().map(|s| s.verb).collect()
    }

    #[test]
    fn go_batches() {
        assert_eq!(
            texts(
                "DECLARE @a int = 1;\nSELECT @a;\nGO\r\n-- 只有注释\ngo -- 结束\n  Go 3 \nSELECT 2\nGO 5"
            ),
            [("DECLARE @a int = 1;\nSELECT @a;", 1), ("SELECT 2", 5)]
        );
        // 字符串、标识符和嵌套注释里的不算，和其他内容在同一行的也不算。
        let sql = "SELECT 'a\nGO\n', [b]]\nGO\n], \"c\nGO\n\" /* /* */\nGO\n*/ x GO\nGO";
        assert_eq!(texts(sql), [(&sql[..sql.len() - 3], 1)]);
        assert_eq!(
            texts("SELECT 1\nGOTO x\nGO;"),
            [("SELECT 1\nGOTO x\nGO;", 1)]
        );
        assert!(texts("GO\nGO\n/* x */").is_empty());
        assert_eq!(texts("SELECT 1\nGO 0\nSELECT 2"), [("SELECT 2", 1)]);
    }

    #[test]
    fn go_streaming() {
        let sql = "SELECT 1\nGO\nSELECT 'a\nGO";
        let b = batches(sql, false);
        assert_eq!((b.list.len(), b.consumed), (1, 12));
        // 后面还没有读到，不知道是不是 GOTO。
        assert_eq!(batches("SELECT 1\nGO", false).consumed, 0);
        assert_eq!(batches("SELECT 1\nGO", true).list.len(), 1);
    }

    #[test]
    fn statements_without_semicolons() {
        assert_eq!(
            verbs(
                "SELECT 1 UPDATE t SET a = 1 DELETE FROM t WHERE a = CASE WHEN 1 = 1 THEN 1 ELSE 2 END DROP TABLE t"
            ),
            ["SELECT", "UPDATE", "DELETE", "DROP"]
        );
        assert_eq!(
            verbs("INSERT INTO t SELECT * FROM u UNION ALL SELECT * FROM v SELECT 2"),
            ["INSERT", "SELECT"]
        );
        assert_eq!(
            verbs(
                "MERGE t USING u ON t.a = u.a WHEN MATCHED THEN UPDATE SET b = 1 WHEN NOT MATCHED THEN INSERT VALUES (1); SELECT 1"
            ),
            ["MERGE", "SELECT"]
        );
        assert_eq!(
            verbs("GRANT SELECT, UPDATE, DELETE ON t TO u DELETE FROM t"),
            ["GRANT", "DELETE"]
        );
        assert_eq!(
            verbs(
                "ALTER TABLE t DROP COLUMN a ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES u (a) ON DELETE CASCADE ON UPDATE SET NULL"
            ),
            ["ALTER"]
        );
        assert_eq!(
            verbs("ALTER TABLE t ADD a int DROP TABLE u"),
            ["ALTER", "DROP"]
        );
        assert_eq!(
            verbs(
                "WITH x AS (SELECT 1 a) DELETE FROM x; WITH y AS (SELECT 1 a) SELECT * FROM y WITH (NOLOCK)"
            ),
            ["DELETE", "SELECT"]
        );
        let proc = statements("CREATE OR ALTER PROC p AS DELETE FROM t; SELECT 1; DROP TABLE t");
        assert_eq!(proc.len(), 1);
        assert!(proc[0].module);
        assert!(!is_module_sql("CREATE TABLE t (a int)"));
        assert_eq!(verbs("SET NOCOUNT ON DELETE FROM t"), ["SET", "DELETE"]);
        assert_eq!(
            verbs("(SELECT 1) UNION (SELECT 2) DROP TABLE t"),
            ["SELECT", "DROP"]
        );
    }

    #[test]
    fn read_only_batches() {
        for sql in [
            "SELECT * FROM t WITH (NOLOCK)",
            "DECLARE @a int = 1; SELECT @a",
            "SET NOCOUNT ON SET TRANSACTION ISOLATION LEVEL SNAPSHOT SELECT 1",
            "WITH x AS (SELECT 1 a) SELECT * FROM x",
            "IF 1 = 1 BEGIN SELECT 1 END ELSE PRINT 'delete'",
            "SELECT [update], 'drop' FROM t -- delete\n/* /* */ insert */",
            "(SELECT 1.5e3, 0xDE)",
            "SELECT a.send FROM a",
        ] {
            assert!(is_read_only(sql), "{sql}");
        }
        for sql in [
            "",
            "-- x",
            "sp_who",
            "EXEC sp_who",
            "SELECT 1; sp_who",
            "SELECT * INTO u FROM t",
            "SELECT 1 DELETE FROM t",
            "SELECT 1DELETE FROM t",
            "SELECT 1.DELETE FROM t",
            "SELECT 1\u{3000}DELETE\u{3000}FROM t",
            "SELECT 1\u{a0}DELETE FROM t",
            "SELECT 'a'DELETE FROM t",
            "SELECT $1DELETE FROM t",
            "WITH x AS (SELECT 1 a) UPDATE x SET a = 2",
            "SELECT NEXT VALUE FOR s",
            "SELECT * FROM OPENQUERY(srv, 'DELETE FROM t')",
            "SELECT * FROM t WITH (UPDLOCK)",
            "IF 1 = 1 DROP TABLE t",
            "BEGIN TRAN",
            "BEGIN TRANSACTION",
            "DISABLE TRIGGER a ON t",
            "SELECT 1; ENABLE TRIGGER ALL ON DATABASE",
            "SELECT /* /* */ 1 */ 1 /* DELETE",
            "SELECT 'a",
            "DBCC CHECKDB",
        ] {
            assert!(!is_read_only(sql), "{sql}");
        }
        assert!(is_pure_query("WITH x AS (SELECT 1 a) SELECT * FROM x;"));
        assert!(!is_pure_query("SELECT 1 SELECT 2"));
        assert!(!is_pure_query("DECLARE @a int; SELECT @a"));
    }

    #[test]
    fn dangers() {
        assert_eq!(
            danger("SELECT 1 UPDATE t SET a = 1"),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(
            danger("UPDATE t SET a = (SELECT 1 WHERE 1 = 1)"),
            Some(Danger::UpdateNoWhere)
        );
        assert_eq!(danger("UPDATE t SET a = 1 WHERE b = 1"), None);
        assert_eq!(
            danger("UPDATE t SET a = 1; DELETE t; TRUNCATE TABLE t"),
            Some(Danger::Truncate)
        );
        assert_eq!(danger("DROP TABLE IF EXISTS t"), Some(Danger::Drop));
        assert_eq!(danger("UPDATE STATISTICS t"), None);
        assert_eq!(danger("CREATE PROC p AS DROP TABLE t"), None);
        assert_eq!(danger("ALTER TABLE t DROP COLUMN a"), None);
    }

    #[test]
    fn transactions() {
        assert_eq!(tx_effect("BEGIN TRAN; UPDATE t SET a = 1"), Some(Tx::Begin));
        assert_eq!(
            tx_effect("BEGIN TRAN UPDATE t SET a = 1 COMMIT"),
            Some(Tx::End)
        );
        assert_eq!(tx_effect("BEGIN SELECT 1 END"), None);
        assert_eq!(tx_effect("CREATE PROC p AS BEGIN TRAN COMMIT"), None);
        assert!(opens_tx(
            "SET NOCOUNT ON; BEGIN TRY BEGIN TRAN; COMMIT END TRY BEGIN CATCH ROLLBACK END CATCH"
        ));
        assert!(!opens_tx("INSERT t VALUES (1) BEGIN TRAN COMMIT"));
        assert!(commits("SELECT 1 COMMIT"));
        assert!(is_dml("INSERT t VALUES (1) DELETE t"));
        assert!(!is_dml("INSERT t VALUES (1) SELECT 1"));
    }

    #[test]
    fn views() {
        let v = parse_view(
            "-- x\ncreate or alter view [dbo].[v] ([a], b)\nWITH SCHEMABINDING, VIEW_METADATA AS\nSELECT a, b FROM dbo.t\nWITH CHECK OPTION;",
        )
        .unwrap();
        assert_eq!(
            (v.name.as_str(), v.columns.as_str(), v.options.as_str()),
            ("v", "[a], b", "SCHEMABINDING, VIEW_METADATA")
        );
        assert_eq!(v.definition, "SELECT a, b FROM dbo.t");
        assert_eq!(v.check_option, "CASCADED");
        assert_eq!(
            parse_view("CREATE VIEW v AS SELECT 1 AS a")
                .unwrap()
                .definition,
            "SELECT 1 AS a"
        );
        assert!(parse_view("CREATE TABLE v (a int)").is_none());
    }

    #[test]
    fn param_defaults() {
        let names = |sql: &str| {
            let mut v: Vec<String> = default_params(sql).into_iter().collect();
            v.sort();
            v
        };
        assert_eq!(
            names(
                "CREATE PROC p @A int = 1, @b varchar(10), @c AS int = NULL OUTPUT AS DECLARE @d int = 1"
            ),
            ["@a", "@c"]
        );
        assert_eq!(
            names(
                "CREATE FUNCTION f (@a decimal(10, 2) = 1.5, @b int) RETURNS int AS BEGIN DECLARE @c int = 1; RETURN 1 END"
            ),
            ["@a"]
        );
    }

    #[test]
    fn names_and_lines() {
        let t: Vec<_> = Tokens::new("[a]]b].\"c\"\"d\".e")
            .filter_map(|t| t.ident())
            .collect();
        assert_eq!(t, ["a]b", "c\"d", "e"]);
        assert_eq!(line_position("SELECT 1\n  中文 x\nz", 2), Some(11));
        assert_eq!(line_position("a", 1), Some(0));
        assert_eq!(line_position("a", 0), None);
        assert_eq!(line_position("a", 3), None);
    }
}
