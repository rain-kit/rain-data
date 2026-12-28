//! 引用检查：表、列是否存在，别名有没有定义，列名有没有歧义。
//! 只在记号上分析，不依赖语法树，语句有语法错误时也能检查。信息不完整时宁可不报。

use std::collections::HashSet;

use super::syntax::{keyword_at, unsupported};
use super::token::{Scan, T};
use super::{Diag, LintContext, LintIndex, Script, Severity, cte_list};
use crate::core::db::DbKind;

/// 当前所在的子句。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum C {
    None,
    Select,
    /// 等着读一张表。
    From,
    /// 读完一张表，后面可能是别名、索引提示或下一张表。
    Factor,
    On,
    Where,
    Group,
    Having,
    Order,
    Set,
    Using,
    /// INSERT 等着读目标表。
    Target,
    /// INSERT 目标表后面的列名列表。
    InsertCols,
    /// 不检查的部分，遇到 FROM、WHERE 等再开始检查。
    Skip,
    /// 后面都不检查（ON CONFLICT、RETURNING、FOR UPDATE）。
    Stop,
}

impl C {
    fn is_expr(self) -> bool {
        matches!(
            self,
            C::Select | C::On | C::Where | C::Group | C::Having | C::Order | C::Set
        )
    }
}

struct Table<'a> {
    /// 可以用来限定列的名称（已规范化）：表名，有别名时加上别名。
    quals: Vec<String>,
    /// 显示用的名称：有别名时是别名。
    label: String,
    /// 列（已规范化），不知道时为 None（子查询、表函数、没加载的表）。
    cols: Option<&'a HashSet<String>>,
}

#[derive(Default)]
struct Block<'a> {
    parent: Option<usize>,
    tables: Vec<Table<'a>>,
    /// FROM 里有分析不了的写法，不检查这一块和里面的子查询。
    uncertain: bool,
    /// 用了 USING 或 NATURAL JOIN，不检查列名歧义。
    no_ambiguity: bool,
    /// SELECT 列表里定义的别名（小写）。
    aliases: HashSet<String>,
    /// SELECT 列表里没有别名的 `t.col` 的列名（小写），`t.*` 记为 `*`；ORDER BY 优先按它们解析。
    outputs: HashSet<String>,
    refs: Vec<Ref>,
}

enum Ref {
    /// `q.col` 或 `q.*`。
    Qualified { q: usize, col: Option<usize> },
    /// 不带前缀的列名。
    Bare { tok: usize, clause: C },
    /// INSERT 列名列表里的列。
    InsertCol { tok: usize },
}

/// 后面跟着表达式的关键字：它们后面的名称是列引用，其他单词后面的名称是别名。
const EXPR_START: &[&str] = &[
    "SELECT", "WHERE", "AND", "OR", "NOT", "ON", "BY", "HAVING", "WHEN", "THEN", "ELSE", "CASE",
    "IN", "IS", "LIKE", "ILIKE", "BETWEEN", "DISTINCT", "ALL", "ANY", "SOME", "EXISTS", "SET",
    "XOR", "REGEXP", "RLIKE", "GLOB", "MATCH", "DIV", "MOD", "FROM", "FOR",
];

/// 表名后面不是别名的单词（子句关键字由 `clause` 先处理）。
const JOIN_WORDS: &[&str] = &[
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "CROSS",
    "FULL",
    "WITH",
    "ORDINALITY",
];

/// 表名前面可以出现的修饰词。
const TABLE_MODIFIERS: &[&str] = &[
    "LATERAL",
    "ONLY",
    "LOW_PRIORITY",
    "HIGH_PRIORITY",
    "DELAYED",
    "IGNORE",
    "QUICK",
];

/// MySQL 里不带括号的函数和 SELECT 的修饰词，不是列。
const MYSQL_NOT_COLUMNS: &[&str] = &[
    "UTC_DATE",
    "UTC_TIME",
    "UTC_TIMESTAMP",
    "STRAIGHT_JOIN",
    "HIGH_PRIORITY",
    "SQL_CACHE",
    "SQL_NO_CACHE",
    "SQL_CALC_FOUND_ROWS",
    "SQL_SMALL_RESULT",
    "SQL_BIG_RESULT",
    "SQL_BUFFER_RESULT",
];

/// SQL Server 里第一个参数是日期部分或类型名的函数。
const MSSQL_WORD_ARG: &[&str] = &[
    "DATEADD",
    "DATEDIFF",
    "DATEDIFF_BIG",
    "DATENAME",
    "DATEPART",
    "DATETRUNC",
    "DATE_BUCKET",
    "CONVERT",
    "TRY_CONVERT",
];

/// 表里不显示在列清单中的隐藏列。
fn implicit_column(kind: DbKind, name: &str) -> bool {
    match kind {
        DbKind::Sqlite => matches!(name, "rowid" | "oid" | "_rowid_"),
        DbKind::Postgres => matches!(
            name,
            "ctid" | "xmin" | "xmax" | "cmin" | "cmax" | "tableoid" | "oid"
        ),
        // 伪列和不带括号的函数。
        DbKind::Oracle => matches!(
            name,
            "ROWID"
                | "ROWNUM"
                | "LEVEL"
                | "ORA_ROWSCN"
                | "OBJECT_ID"
                | "OBJECT_VALUE"
                | "SYSDATE"
                | "SYSTIMESTAMP"
                | "USER"
                | "UID"
                | "SESSIONTIMEZONE"
                | "DBTIMEZONE"
                | "LOCALTIMESTAMP"
        ),
        // 不区分大小写时名称统一成小写。
        DbKind::Dameng => matches!(
            name.to_ascii_uppercase().as_str(),
            "ROWID"
                | "ROWNUM"
                | "LEVEL"
                | "TRXID"
                | "SYSDATE"
                | "SYSTIMESTAMP"
                | "USER"
                | "UID"
                | "SESSIONTIMEZONE"
                | "DBTIMEZONE"
                | "LOCALTIMESTAMP"
                | "LOCALTIME"
                | "CURDATE"
                | "CURTIME"
                | "CURRENT_SCHID"
                | "PAGE"
                | "SESSID"
        ),
        // `%%physloc%%` 和不带括号的函数。
        DbKind::Mssql => matches!(
            name,
            "physloc" | "lockres" | "system_user" | "session_user" | "current_user"
        ),
        _ => false,
    }
}

struct Walker<'s, 'a> {
    scan: &'s Scan<'s>,
    kind: DbKind,
    ctx: &'s LintContext<'a>,
    script: &'s Script,
    blocks: Vec<Block<'a>>,
    ctes: HashSet<String>,
    /// INSERT 的目标表的列。
    target_cols: Option<&'a HashSet<String>>,
    target_label: String,
    out: Vec<Diag>,
}

pub(super) fn check(scan: &Scan, kind: DbKind, ctx: &LintContext, script: &Script) -> Vec<Diag> {
    if (kind.plsql() || kind == DbKind::Clickhouse) && unsupported(scan, kind) {
        return Vec::new();
    }
    let mut w = Walker {
        scan,
        kind,
        ctx,
        script,
        blocks: Vec::new(),
        ctes: HashSet::new(),
        target_cols: None,
        target_label: String::new(),
        out: Vec::new(),
    };
    for i in 0..scan.toks.len() {
        if scan.is(i, "WITH") {
            for n in cte_list(scan, i).0 {
                w.ctes.insert(scan.name(n).0.to_lowercase());
            }
        }
    }
    let mut pending = vec![(0, scan.toks.len(), None)];
    while let Some((start, end, parent)) = pending.pop() {
        for (s, e, after_setop) in w.segments(start, end) {
            let children = w.block(s, e, parent, after_setop);
            pending.extend(children);
        }
    }
    w.resolve();
    w.out
}

impl<'s, 'a> Walker<'s, 'a> {
    fn mssql(&self) -> bool {
        self.kind == DbKind::Mssql
    }

    /// 括号外面后面还有 FROM。
    fn later_from(&self, mut i: usize, end: usize) -> bool {
        while i < end {
            if self.scan.is(i, "FROM") {
                return true;
            }
            i = if self.scan.punct(i, '(') {
                self.scan.matching(i) + 1
            } else {
                i + 1
            };
        }
        false
    }

    fn upper(&self, i: usize) -> String {
        self.scan.text(i).to_ascii_uppercase()
    }

    /// 括号里是子查询。
    fn is_subquery(&self, open: usize) -> bool {
        self.scan.is(open + 1, "SELECT") || self.scan.is(open + 1, "WITH")
    }

    /// 按 UNION / INTERSECT / EXCEPT 把一段查询分成几块，后面的块里 ORDER BY 等属于整个结果，不检查。
    fn segments(&self, start: usize, end: usize) -> Vec<(usize, usize, bool)> {
        let s = self.scan;
        let mut out = Vec::new();
        let mut seg = start;
        let mut i = start;
        while i < end {
            if s.punct(i, '(') {
                i = s.matching(i) + 1;
                continue;
            }
            if s.is(i, "UNION") || s.is(i, "INTERSECT") || s.is(i, "EXCEPT") {
                out.push((seg, i, !out.is_empty()));
                seg = i + 1;
                while s.is(seg, "ALL") || s.is(seg, "DISTINCT") {
                    seg += 1;
                }
            }
            i += 1;
        }
        out.push((seg, end, !out.is_empty()));
        out
    }

    /// 分析一块查询，返回里面的子查询（起止位置和所属的块）。
    fn block(
        &mut self,
        start: usize,
        end: usize,
        parent: Option<usize>,
        after_setop: bool,
    ) -> Vec<(usize, usize, Option<usize>)> {
        let s = self.scan;
        let id = self.blocks.len();
        self.blocks.push(Block {
            parent,
            ..Default::default()
        });
        let top = parent.is_none() && start == 0;
        let mut children = Vec::new();
        let mut c = C::None;
        let mut stmt = String::new();
        let mut depth = 0usize;
        // 刚读完表名：后面的括号是表函数的参数。
        let mut named = false;
        // 在表函数的参数里：只检查带前缀的列。
        let mut args_end: Option<usize> = None;
        let mut into = false;
        let mut i = start;
        while i < end {
            if s.punct(i, '(') {
                let close = s.matching(i).min(end);
                if self.is_subquery(i) {
                    children.push((i + 1, close, Some(id)));
                    if c == C::From {
                        self.add_derived(id);
                        c = C::Factor;
                        named = false;
                    }
                    i = close + 1;
                    continue;
                }
                if depth == 0 && args_end.is_none() {
                    match c {
                        C::From => {
                            if s.is(i + 1, "VALUES") {
                                self.add_derived(id);
                            } else {
                                self.blocks[id].uncertain = true;
                            }
                            c = C::Factor;
                            named = false;
                            i = close + 1;
                            continue;
                        }
                        C::Factor if named => {
                            if let Some(t) = self.blocks[id].tables.last_mut() {
                                t.cols = None;
                            }
                            named = false;
                            args_end = Some(close);
                            depth += 1;
                            i += 1;
                            continue;
                        }
                        C::InsertCols if i > 0 && s.is(i - 1, "PARTITION") => {
                            i = close + 1;
                            continue;
                        }
                        C::InsertCols => {
                            for j in i + 1..close {
                                if s.is_name(j) {
                                    self.blocks[id].refs.push(Ref::InsertCol { tok: j });
                                }
                            }
                            c = C::None;
                            i = close + 1;
                            continue;
                        }
                        c if !c.is_expr() => {
                            i = close + 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                depth += 1;
                i += 1;
                continue;
            }
            if s.punct(i, ')') {
                depth = depth.saturating_sub(1);
                if args_end == Some(i) {
                    args_end = None;
                }
                i += 1;
                continue;
            }
            if args_end.is_some() {
                i = self.expr(id, i, C::From, true, depth);
                continue;
            }
            if depth == 0 && s.toks[i].t == T::Word && c != C::Stop {
                let w = self.upper(i);
                if w == "WITH" {
                    let (names, after) = cte_list(s, i);
                    if !names.is_empty() {
                        let mut j = i;
                        while j < after {
                            if s.punct(j, '(') {
                                let close = s.matching(j);
                                if self.is_subquery(j) {
                                    children.push((j + 1, close, Some(id)));
                                }
                                j = close;
                            }
                            j += 1;
                        }
                        i = after;
                        continue;
                    }
                }
                if let Some(next) =
                    self.clause(i, &w, c, top && i == start, &mut stmt, after_setop, id)
                {
                    if next == C::Group || next == C::Order {
                        i += 1;
                    }
                    into = false;
                    c = next;
                    named = false;
                    i += 1;
                    continue;
                }
            }
            match c {
                C::From if self.mssql() && s.toks[i].t == T::Param => {
                    // 表变量。
                    self.add_derived(id);
                    c = C::Factor;
                    // `@x.nodes('…')`
                    while s.punct(i + 1, '.') && s.is_name(i + 2) {
                        i += 2;
                    }
                    named = s.punct(i + 1, '(');
                    i += 1;
                }
                C::From if self.mssql() && s.is(i, "TOP") && s.punct(i + 1, '(') => {
                    i = s.matching(i + 1) + 1;
                    i += usize::from(s.is(i, "PERCENT"));
                }
                // `UPDATE c SET … FROM customer c`、`DELETE FROM c FROM customer c`：前面的可以是别名。
                C::From
                    if self.mssql()
                        && s.is_name(i)
                        && matches!(stmt.as_str(), "UPDATE" | "DELETE")
                        && self.blocks[id].tables.is_empty()
                        && self.later_from(i, end) =>
                {
                    self.add_derived(id);
                    i = self.qualified(i).last().map_or(i, |&l| l) + 1;
                    c = C::Factor;
                    named = false;
                }
                C::From => {
                    if s.is_name(i) && !TABLE_MODIFIERS.iter().any(|m| s.is(i, m)) {
                        let parts = self.qualified(i);
                        let last = *parts.last().unwrap_or(&i);
                        let func = s.punct(last + 1, '(');
                        self.add_table(id, &parts, func);
                        c = C::Factor;
                        named = func;
                        i = last + 1;
                        continue;
                    }
                    i += 1;
                }
                C::Factor => {
                    if s.punct(i, ',') {
                        c = C::From;
                        i += 1;
                    } else if s.is(i, "AS") && s.is_name(i + 1) {
                        self.set_alias(id, i + 1);
                        named = false;
                        i += 2;
                    } else if ["USE", "FORCE", "IGNORE"].iter().any(|k| s.is(i, k))
                        && (s.is(i + 1, "INDEX") || s.is(i + 1, "KEY"))
                    {
                        named = false;
                        while i < end && !s.punct(i, '(') {
                            i += 1;
                        }
                    } else if s.is(i, "PARTITION") {
                        named = false;
                        i += 1;
                    } else if s.is(i, "INDEXED") {
                        i += 3;
                    } else if s.is(i, "NOT") && s.is(i + 1, "INDEXED") {
                        i += 2;
                    } else if s.is(i, "TABLESAMPLE") {
                        self.blocks[id].uncertain = true;
                        c = C::Skip;
                        i += 1;
                    } else if s.is(i + 1, "JOIN") && JOIN_WORDS.iter().any(|k| s.is(i - 1, k)) {
                        // SQL Server 的 `INNER HASH JOIN`。
                        i += 1;
                    } else if s.is_name(i) && !JOIN_WORDS.iter().any(|k| s.is(i, k)) {
                        self.set_alias(id, i);
                        named = false;
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
                C::Target => {
                    if s.is(i, "INTO") {
                        into = true;
                        i += 1;
                    } else if s.is_name(i)
                        && (into || (self.mssql() && i == start + 1 && !s.is(i, "TOP")))
                    {
                        let parts = self.qualified(i);
                        let last = *parts.last().unwrap_or(&i);
                        self.insert_target(&parts);
                        c = C::InsertCols;
                        i = last + 1;
                    } else {
                        i += 1;
                    }
                }
                C::InsertCols if s.is(i, "AS") => i += 2,
                // `FROM a JOIN b ON …, c`
                C::On | C::Using if depth == 0 && s.punct(i, ',') => {
                    c = C::From;
                    i += 1;
                }
                c if c.is_expr() => i = self.expr(id, i, c, false, depth),
                _ => i += 1,
            }
        }
        children
    }

    /// 遇到子句关键字时的新状态，不是子句关键字时返回 None。
    #[allow(clippy::too_many_arguments)]
    fn clause(
        &mut self,
        i: usize,
        w: &str,
        c: C,
        first: bool,
        stmt: &mut String,
        after_setop: bool,
        id: usize,
    ) -> Option<C> {
        let s = self.scan;
        let skipping = c == C::Skip;
        let tables = matches!(c, C::From | C::Factor);
        if self.mssql() {
            match w {
                "APPLY" if tables => return Some(C::From),
                "OPTION" => return Some(C::Stop),
                "OUTPUT" if !stmt.is_empty() => return Some(C::Skip),
                "PIVOT" | "UNPIVOT" if tables => {
                    self.blocks[id].uncertain = true;
                    return Some(C::Skip);
                }
                "FOR" if tables && s.is(i + 1, "SYSTEM_TIME") => {
                    self.blocks[id].uncertain = true;
                    return Some(C::Skip);
                }
                _ => {}
            }
        }
        // `DELETE t WHERE t.a = 1` 没有 FROM，没读到表。
        if w == "WHERE" && stmt == "DELETE" && self.blocks[id].tables.is_empty() {
            self.blocks[id].uncertain = true;
        }
        let next = match w {
            "SELECT" if !skipping => C::Select,
            "UPDATE" | "DELETE" | "INSERT" | "REPLACE" if first => {
                *stmt = w.to_string();
                match w {
                    "UPDATE" => C::From,
                    "DELETE" => C::Skip,
                    _ => C::Target,
                }
            }
            // IS [NOT] DISTINCT FROM
            "FROM"
                if c.is_expr()
                    && i >= 2
                    && s.is(i - 1, "DISTINCT")
                    && (s.is(i - 2, "IS") || s.is(i - 2, "NOT")) =>
            {
                return None;
            }
            "FROM" => C::From,
            "STRAIGHT_JOIN" if c == C::Select => return None,
            "JOIN" | "STRAIGHT_JOIN" if !skipping => C::From,
            "NATURAL" if tables => {
                self.blocks[id].no_ambiguity = true;
                return None;
            }
            "ON" if s.is(i + 1, "CONFLICT") || s.is(i + 1, "DUPLICATE") => C::Stop,
            "ON" if tables => C::On,
            "USING" if tables || (skipping && stmt == "DELETE") => {
                if s.punct(i + 1, '(') {
                    self.blocks[id].no_ambiguity = true;
                    C::Using
                } else {
                    C::From
                }
            }
            "SET" if !skipping && stmt == "UPDATE" && tables => C::Set,
            "SET" if stmt == "INSERT" || stmt == "REPLACE" => C::Skip,
            "WHERE" => C::Where,
            "GROUP" if s.is(i + 1, "BY") => C::Group,
            "HAVING" => C::Having,
            "ORDER" if s.is(i + 1, "BY") => {
                if after_setop {
                    C::Stop
                } else {
                    C::Order
                }
            }
            "WINDOW" | "LIMIT" | "OFFSET" | "FETCH" => C::Skip,
            "VALUES" if !skipping => C::Skip,
            "INTO" if c == C::Select => C::Skip,
            "FOR" | "LOCK" | "RETURNING" => C::Stop,
            _ => return None,
        };
        Some(next)
    }

    /// 从 i 开始的 a.b.c 形式的名称，返回各段所在的记号。
    fn qualified(&self, i: usize) -> Vec<usize> {
        let s = self.scan;
        let mut parts = vec![i];
        let mut j = i;
        // `db..t` 省略了模式名，和写全三段的一样不检查。
        if self.mssql() && s.punct(j + 1, '.') && s.punct(j + 2, '.') && s.is_name(j + 3) {
            return vec![i, i, i + 3];
        }
        while s.punct(j + 1, '.') && s.is_name(j + 2) {
            j += 2;
            parts.push(j);
        }
        parts
    }

    fn add_derived(&mut self, id: usize) {
        self.blocks[id].tables.push(Table {
            quals: Vec::new(),
            label: String::new(),
            cols: None,
        });
    }

    fn set_alias(&mut self, id: usize, tok: usize) {
        let (name, quoted) = self.scan.name(tok);
        let norm = self.ctx.names.table(&name, quoted);
        if let Some(t) = self.blocks[id].tables.last_mut() {
            t.quals.push(norm);
            t.label = name;
        }
    }

    /// 读到一张表：检查是否存在，找出它的列。
    fn add_table(&mut self, id: usize, parts: &[usize], func: bool) {
        let s = self.scan;
        let (name, quoted) = s.name(*parts.last().unwrap_or(&0));
        let norm = self.ctx.names.table(&name, quoted);
        let cols = if func { None } else { self.lookup(parts) };
        self.blocks[id].tables.push(Table {
            quals: vec![norm],
            label: name,
            cols,
        });
    }

    fn insert_target(&mut self, parts: &[usize]) {
        self.target_cols = self.lookup(parts);
        self.target_label = self.scan.name(*parts.last().unwrap_or(&0)).0;
    }

    /// 查表是否存在（不存在时报警告），返回已加载的列。
    fn lookup(&mut self, parts: &[usize]) -> Option<&'a HashSet<String>> {
        let s = self.scan;
        let ctx = self.ctx;
        let names = ctx.names;
        let last = *parts.last()?;
        let (name, quoted) = s.name(last);
        let lower = name.to_lowercase();
        if parts.len() > 2 || self.ctes.contains(&lower) || self.script.created.contains(&lower) {
            return None;
        }
        if self.kind == DbKind::Mysql && parts.len() == 1 && lower == "dual" {
            return None;
        }
        // SQL Server 的临时表。
        if self.kind == DbKind::Mssql && lower.starts_with('#') {
            return None;
        }
        // 达梦的动态视图不在数据字典里，普通用户也读不到清单。
        if self.kind == DbKind::Dameng && lower.starts_with("v$") {
            return None;
        }
        let schema = (parts.len() == 2).then(|| {
            let (sc, q) = s.name(parts[0]);
            (names.scope(&sc, q), sc)
        });
        let norm = match &schema {
            Some((sc, _)) if names.fold_schema(sc) => lower.clone(),
            _ => names.table(&name, quoted),
        };
        let Some(index) = ctx.index else {
            let sc = schema.map_or_else(|| ctx.columns_schema.clone(), |(sc, _)| sc);
            return ctx.columns.get(&(sc, norm));
        };
        let found = match &schema {
            Some((sc, raw)) if !index.scopes.contains(sc) => {
                self.unknown_scope(index, parts[0], raw);
                return None;
            }
            Some((sc, _)) => index
                .tables
                .contains(&(sc.clone(), norm.clone()))
                .then(|| sc.clone()),
            None if ctx.loose || self.script.scope_changed || index.search.is_empty() => {
                return None;
            }
            None => index
                .search
                .iter()
                .find(|sc| index.tables.contains(&((*sc).clone(), norm.clone())))
                .cloned(),
        };
        match found {
            Some(sc) => ctx.columns.get(&(sc, norm)),
            None if self.script.scope_changed => None,
            None => {
                let t = s.toks[last];
                self.out.push(Diag::new(
                    t.start,
                    t.end,
                    Severity::Warning,
                    msg!("lint.unknownTable", "表 {table} 不存在", table = name),
                ));
                None
            }
        }
    }

    /// 表名前缀不是服务器上的库或模式。只在知道全部库或模式、标签和脚本里也没有新建或挂载时报。
    fn unknown_scope(&mut self, index: &LintIndex, tok: usize, name: &str) {
        let lower = name.to_lowercase();
        // PostgreSQL 的临时模式（pg_temp、pg_temp_N）不在列表里。
        let temp = self.kind == DbKind::Postgres
            && (lower.starts_with("pg_temp") || lower.starts_with("pg_toast_temp"));
        if !index.all_scopes
            || self.ctx.loose
            || self.script.scope_changed
            || self.script.created_scopes.contains(&lower)
            || temp
        {
            return;
        }
        let t = self.scan.toks[tok];
        let message = if self.kind.caps().schemas || self.kind.plsql() {
            msg!("lint.unknownSchema", "模式 {schema} 不存在", schema = name)
        } else {
            msg!(
                "lint.unknownDatabase",
                "数据库 {database} 不存在",
                database = name
            )
        };
        self.out
            .push(Diag::new(t.start, t.end, Severity::Warning, message));
    }

    /// 前一个记号说明当前名称不是列引用（类型转换、别名定义、排序规则等）。
    fn not_column(&self, i: usize) -> bool {
        let s = self.scan;
        i > 0
            && (s.punct(i - 1, '.')
                || s.punct(i - 1, ':')
                || s.is(i - 1, "AS")
                || s.is(i - 1, "COLLATE"))
    }

    /// 名称在别名的位置上：前面是一个完整的表达式（值、名称或右括号）。
    fn alias_position(&self, i: usize) -> bool {
        let s = self.scan;
        if i == 0 {
            return false;
        }
        let p = s.toks[i - 1];
        match p.t {
            T::Num | T::Str | T::Ident | T::Param => true,
            T::Punct => s.punct(i - 1, ')'),
            T::Word => !EXPR_START.iter().any(|k| s.is(i - 1, k)),
        }
    }

    /// 表达式里的一个记号，返回下一个要处理的位置。
    fn expr(&mut self, id: usize, i: usize, clause: C, quals_only: bool, depth: usize) -> usize {
        let s = self.scan;
        if !s.is_name(i) {
            return i + 1;
        }
        if s.punct(i + 1, '.') && (s.is_name(i + 2) || s.punct(i + 2, '*')) {
            let mut j = i;
            while s.punct(j + 1, '.') && (s.is_name(j + 2) || s.punct(j + 2, '*')) {
                j += 2;
            }
            let two = j == i + 2;
            if clause == C::Select
                && depth == 0
                && (j + 1 >= s.toks.len() || s.punct(j + 1, ',') || s.is(j + 1, "FROM"))
            {
                let name = if s.is_name(j) {
                    s.name(j).0.to_lowercase()
                } else {
                    "*".into()
                };
                self.blocks[id].outputs.insert(name);
            }
            if two && !self.not_column(i) && !s.punct(j + 1, '(') {
                let col = s.is_name(i + 2).then_some(i + 2);
                self.blocks[id].refs.push(Ref::Qualified { q: i, col });
            }
            return j + 1;
        }
        if quals_only
            || s.punct(i + 1, '(')
            || (i > 0 && (s.punct(i - 1, '.') || s.punct(i - 1, ':')))
        {
            return i + 1;
        }
        if self.mssql() && i > 0 {
            let word_arg =
                i > 1 && s.punct(i - 1, '(') && MSSQL_WORD_ARG.iter().any(|k| s.is(i - 2, k));
            // `db..t.a`、`WHERE CURRENT OF c`。
            let other = s.punct(i + 1, '.') || s.is(i - 1, "OF");
            // `SELECT 别名 = 表达式`
            let assigned = clause == C::Select
                && depth == 0
                && s.punct(i + 1, '=')
                && (s.punct(i - 1, ',')
                    || ["SELECT", "DISTINCT", "ALL", "PERCENT"]
                        .iter()
                        .any(|k| s.is(i - 1, k)));
            if assigned {
                self.blocks[id].aliases.insert(s.name(i).0.to_lowercase());
            }
            if word_arg || other || assigned {
                return i + 1;
            }
        }
        if i > 0 && (s.is(i - 1, "AS") || self.alias_position(i)) {
            if clause == C::Select && depth == 0 {
                self.blocks[id].aliases.insert(s.name(i).0.to_lowercase());
            }
            return i + 1;
        }
        let word = s.toks[i].t == T::Word;
        if word
            && (keyword_at(s, i)
                || (self.kind == DbKind::Mysql && MYSQL_NOT_COLUMNS.iter().any(|k| s.is(i, k))))
        {
            return i + 1;
        }
        // 按名称传的参数：`f(a => 1)`、`f(a := 1)`。
        if depth > 0
            && ((s.punct(i + 1, '=') && s.punct(i + 2, '>'))
                || (s.punct(i + 1, ':') && s.punct(i + 2, '=')))
        {
            return i + 1;
        }
        self.blocks[id].refs.push(Ref::Bare { tok: i, clause });
        i + 1
    }

    /// 从 id 往外层找能用 q 限定的表。
    fn find_qual(&self, id: usize, q: &str) -> Option<&Table<'a>> {
        let mut cur = Some(id);
        while let Some(b) = cur {
            if let Some(t) = self.blocks[b]
                .tables
                .iter()
                .rev()
                .find(|t| t.quals.iter().any(|x| x == q))
            {
                return Some(t);
            }
            cur = self.blocks[b].parent;
        }
        None
    }

    fn chain(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = Some(id);
        while let Some(b) = cur {
            out.push(b);
            cur = self.blocks[b].parent;
        }
        out
    }

    /// 看得到的表里有这一列，或者不知道有哪些列。
    fn maybe_column(&self, chain: &[usize], name: &str) -> bool {
        chain.iter().any(|&b| {
            self.blocks[b]
                .tables
                .iter()
                .any(|t| t.cols.is_some_and(|c| c.contains(name)))
        })
    }

    fn complete(&self, b: usize) -> bool {
        let blk = &self.blocks[b];
        !blk.uncertain && blk.tables.iter().all(|t| t.cols.is_some())
    }

    fn resolve(&mut self) {
        let s = self.scan;
        let names = self.ctx.names;
        let mut out = Vec::new();
        for id in 0..self.blocks.len() {
            let chain = self.chain(id);
            let uncertain = chain.iter().any(|&b| self.blocks[b].uncertain);
            for r in &self.blocks[id].refs {
                match *r {
                    Ref::Qualified { q, col } => {
                        if uncertain {
                            continue;
                        }
                        let (qn, qq) = s.name(q);
                        let qnorm = names.table(&qn, qq);
                        match self.find_qual(id, &qnorm) {
                            Some(t) => {
                                if let (Some(col), Some(cols)) = (col, t.cols) {
                                    let (cn, cq) = s.name(col);
                                    let cnorm = names.column(&cn, cq);
                                    if !cols.contains(&cnorm) && !implicit_column(self.kind, &cnorm)
                                    {
                                        let tk = s.toks[col];
                                        out.push(Diag::new(
                                            tk.start,
                                            tk.end,
                                            Severity::Warning,
                                            msg!(
                                                "lint.unknownColumn",
                                                "表 {table} 没有列 {column}",
                                                table = t.label,
                                                column = cn
                                            ),
                                        ));
                                    }
                                }
                            }
                            // 列的属性：`geo.Lat`。
                            None if self.mssql()
                                && self.maybe_column(&chain, &names.column(&qn, qq)) => {}
                            None => {
                                let tk = s.toks[q];
                                out.push(Diag::new(
                                    tk.start,
                                    tk.end,
                                    Severity::Warning,
                                    msg!(
                                        "lint.undefinedAlias",
                                        "没有定义表或别名 {name}",
                                        name = qn
                                    ),
                                ));
                            }
                        }
                    }
                    Ref::Bare { tok, clause } => {
                        if uncertain {
                            continue;
                        }
                        if let Some(d) = self.bare(id, &chain, tok, clause) {
                            out.push(d);
                        }
                    }
                    Ref::InsertCol { tok } => {
                        let Some(cols) = self.target_cols else {
                            continue;
                        };
                        let (cn, cq) = s.name(tok);
                        if !cols.contains(&names.column(&cn, cq)) {
                            let tk = s.toks[tok];
                            out.push(Diag::new(
                                tk.start,
                                tk.end,
                                Severity::Warning,
                                msg!(
                                    "lint.unknownColumn",
                                    "表 {table} 没有列 {column}",
                                    table = self.target_label,
                                    column = cn
                                ),
                            ));
                        }
                    }
                }
            }
        }
        self.out.extend(out);
    }

    /// 不带前缀的列：在这一块里出现在多张表中是歧义，所有能看到的表里都没有是不存在。
    fn bare(&self, id: usize, chain: &[usize], tok: usize, clause: C) -> Option<Diag> {
        let s = self.scan;
        let names = self.ctx.names;
        let (name, quoted) = s.name(tok);
        let norm = names.column(&name, quoted);
        let lower = name.to_lowercase();
        if implicit_column(self.kind, &norm) {
            return None;
        }
        let blk = &self.blocks[id];
        if matches!(clause, C::Group | C::Having | C::Order) && blk.aliases.contains(&lower) {
            return None;
        }
        if clause == C::Order && (blk.outputs.contains(&lower) || blk.outputs.contains("*")) {
            return None;
        }
        let tnorm = names.table(&name, quoted);
        if chain.iter().any(|&b| {
            self.blocks[b]
                .tables
                .iter()
                .any(|t| t.quals.contains(&tnorm))
        }) {
            return None;
        }
        let tk = s.toks[tok];
        if self.complete(id) {
            let hits: Vec<&Table> = blk
                .tables
                .iter()
                .filter(|t| t.cols.is_some_and(|c| c.contains(&norm)))
                .collect();
            if hits.len() >= 2 && !blk.no_ambiguity {
                let tables = hits
                    .iter()
                    .map(|t| t.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Some(Diag::new(
                    tk.start,
                    tk.end,
                    Severity::Warning,
                    msg!(
                        "lint.ambiguousColumn",
                        "列 {column} 有歧义，{tables} 里都有",
                        column = name,
                        tables
                    ),
                ));
            }
            if !hits.is_empty() {
                return None;
            }
        }
        let mut any_table = false;
        for &b in chain {
            if !self.complete(b) {
                return None;
            }
            for t in &self.blocks[b].tables {
                any_table = true;
                if t.cols.is_some_and(|c| c.contains(&norm)) {
                    return None;
                }
            }
        }
        // SQLite 里找不到列时，双引号的名称会当成字符串。
        if !any_table
            || (quoted && self.kind == DbKind::Sqlite)
            || (blk.aliases.contains(&lower) && clause != C::Select)
        {
            return None;
        }
        Some(Diag::new(
            tk.start,
            tk.end,
            Severity::Warning,
            msg!("lint.unknownColumnBare", "找不到列 {column}", column = name),
        ))
    }
}
