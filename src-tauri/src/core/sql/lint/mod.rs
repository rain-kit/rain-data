//! 实时语法检查：结构检查、语法检查（含版本规则）和引用检查，全部在本地完成，不访问数据库。
//! 返回的位置是 UTF-16 偏移。

mod refs;
mod structure;
mod syntax;
mod token;
mod version;

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use super::classify::first_keyword;
use super::split::{split, split_complete};
use super::utf16_len;
use crate::core::db::DbKind;
use crate::i18n::Msg;
use token::Scan;

/// 单条语句超过这个长度时只做结构检查。
const MAX_STMT: usize = 100_000;
/// 整段超过这个长度时只做结构检查。
const MAX_SCRIPT: usize = 5_000_000;
/// 每条语句最多报这么多条。
const MAX_PER_STMT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Error,
    Warning,
}

/// 一条检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    /// UTF-16 偏移（检查过程中是语句内的字节偏移）。
    pub from: usize,
    pub to: usize,
    pub severity: Severity,
    pub message: Msg,
    /// 解析器给出的原文，不翻译。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

type Diag = Diagnostic;

impl Diagnostic {
    fn new(from: usize, to: usize, severity: Severity, message: Msg) -> Self {
        Diagnostic { from, to, severity, message, cause: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LintMode {
    /// 只检查语法（含版本规则）。
    Syntax,
    /// 检查语法和表、列引用。
    #[default]
    Full,
}

/// 从服务器取的检查用信息，连接时取一次，之后离线也能用。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LintInfo {
    /// 版本字符串，用来识别产品和版本。
    pub version: String,
    /// 表名和表别名区分大小写（MySQL 的 lower_case_table_names = 0）。
    pub case_sensitive: bool,
    /// 不带前缀的表名按顺序在这些库或模式里查找。
    pub search: Vec<String>,
    /// search 里各库或模式的表和视图：（库或模式，名称）。
    pub relations: Vec<(String, String)>,
}

/// 名称的比较规则。
#[derive(Debug, Clone, Copy)]
pub struct Names {
    kind: DbKind,
    case_sensitive: bool,
}

impl Names {
    pub fn new(kind: DbKind, case_sensitive: bool) -> Self {
        Names { kind, case_sensitive }
    }

    /// 语句里写的表名、库名或别名：PostgreSQL 没加引号的转成小写，MySQL 按 lower_case_table_names，SQLite 不区分大小写。
    fn table(&self, name: &str, quoted: bool) -> String {
        match self.kind {
            DbKind::Postgres if quoted => name.to_string(),
            DbKind::Mysql if self.case_sensitive => name.to_string(),
            _ => name.to_lowercase(),
        }
    }

    /// 服务器上的表名。
    fn stored_table(&self, name: &str) -> String {
        match self.kind {
            DbKind::Postgres => name.to_string(),
            DbKind::Mysql if self.case_sensitive => name.to_string(),
            _ => name.to_lowercase(),
        }
    }

    /// 语句里写的列名：只有 PostgreSQL 加了引号时区分大小写。
    fn column(&self, name: &str, quoted: bool) -> String {
        match self.kind {
            DbKind::Postgres if quoted => name.to_string(),
            _ => name.to_lowercase(),
        }
    }

    fn stored_column(&self, name: &str) -> String {
        match self.kind {
            DbKind::Postgres => name.to_string(),
            _ => name.to_lowercase(),
        }
    }
}

/// 整理好的 [`LintInfo`]，按「连接 + 数据库」缓存。
#[derive(Debug)]
pub struct LintIndex {
    names: Names,
    product: Option<(version::Product, version::Ver)>,
    search: Vec<String>,
    tables: HashSet<(String, String)>,
}

impl LintIndex {
    pub fn new(kind: DbKind, info: &LintInfo) -> Self {
        let names = Names::new(kind, info.case_sensitive);
        LintIndex {
            names,
            product: version::detect(kind, &info.version),
            search: info.search.iter().map(|s| names.stored_table(s)).collect(),
            tables: info.relations.iter().map(|(s, t)| (names.stored_table(s), names.stored_table(t))).collect(),
        }
    }
}

/// 一次检查用到的上下文。
pub struct LintContext<'a> {
    pub mode: LintMode,
    names: Names,
    index: Option<&'a LintIndex>,
    /// 已加载的列：表名 → 列名（都已规范化），表都在 columns_schema 里。
    columns: &'a HashMap<String, HashSet<String>>,
    columns_schema: String,
    /// 标签里执行过改变表查找范围的语句（SET search_path、ATTACH、临时表），不检查不带前缀的表是否存在。
    loose: bool,
}

/// 前端传来的已加载的列，按比较规则整理。
pub fn columns_map(kind: DbKind, index: Option<&LintIndex>, columns: &HashMap<String, Vec<String>>) -> HashMap<String, HashSet<String>> {
    let names = index.map_or(Names::new(kind, false), |x| x.names);
    columns
        .iter()
        .map(|(t, cols)| (names.stored_table(t), cols.iter().map(|c| names.stored_column(c)).collect()))
        .collect()
}

impl<'a> LintContext<'a> {
    pub fn new(
        kind: DbKind,
        mode: LintMode,
        index: Option<&'a LintIndex>,
        columns: &'a HashMap<String, HashSet<String>>,
        columns_schema: &str,
        loose: bool,
    ) -> Self {
        let names = index.map_or(Names::new(kind, false), |x| x.names);
        LintContext {
            mode,
            names,
            index,
            columns,
            columns_schema: names.stored_table(columns_schema),
            loose,
        }
    }
}

/// 脚本里前面的语句造成的影响。
#[derive(Default)]
struct Script {
    /// 前面创建过（或改名得到）的表和视图（小写）。
    created: HashSet<String>,
    /// 前面切换过数据库或表的查找范围。
    scope_changed: bool,
}

impl Script {
    fn update(&mut self, scan: &Scan, first: &str) {
        match first {
            "USE" | "ATTACH" | "DETACH" => self.scope_changed = true,
            "SET" if (0..scan.toks.len().min(4)).any(|i| scan.is(i, "search_path") || scan.is(i, "SCHEMA")) => {
                self.scope_changed = true
            }
            "CREATE" => {
                let n = scan.toks.len().min(12);
                if let Some(i) = (0..n).find(|&i| scan.is(i, "TABLE") || scan.is(i, "VIEW")) {
                    let mut j = i + 1;
                    while scan.is(j, "IF") || scan.is(j, "NOT") || scan.is(j, "EXISTS") {
                        j += 1;
                    }
                    self.add_name(scan, j);
                }
            }
            "ALTER" | "RENAME" => {
                if let Some(i) = (0..scan.toks.len()).find(|&i| scan.is(i, "TO")) {
                    self.add_name(scan, i + 1);
                }
            }
            _ => {}
        }
    }

    /// 记下 i 处的（可能带前缀的）名称的最后一段。
    fn add_name(&mut self, scan: &Scan, mut i: usize) {
        if !scan.is_name(i) {
            return;
        }
        while scan.punct(i + 1, '.') && scan.is_name(i + 2) {
            i += 2;
        }
        self.created.insert(scan.name(i).0.to_lowercase());
    }
}

/// WITH 后面定义的公用表表达式：各名称所在的记号，以及整个列表之后的位置。不是 WITH 列表时名称为空。
fn cte_list(scan: &Scan, with: usize) -> (Vec<usize>, usize) {
    let mut names = Vec::new();
    let mut i = with + 1;
    if scan.is(i, "RECURSIVE") {
        i += 1;
    }
    loop {
        if !scan.is_name(i) {
            break;
        }
        let name = i;
        let mut j = i + 1;
        if scan.punct(j, '(') {
            j = scan.matching(j) + 1;
        }
        if !scan.is(j, "AS") {
            break;
        }
        j += 1;
        if scan.is(j, "NOT") {
            j += 1;
        }
        if scan.is(j, "MATERIALIZED") {
            j += 1;
        }
        if !scan.punct(j, '(') {
            break;
        }
        names.push(name);
        i = scan.matching(j) + 1;
        if scan.punct(i, ',') {
            i += 1;
        } else {
            break;
        }
    }
    if names.is_empty() {
        return (names, with + 1);
    }
    (names, i)
}

/// 语法检查结果的缓存，没改动的语句不再解析。
#[derive(Default)]
pub struct SyntaxCache {
    map: HashMap<(DbKind, u64), Result<(), Diagnostic>>,
}

impl SyntaxCache {
    const CAP: usize = 20_000;

    fn get_or(&mut self, kind: DbKind, text: &str, f: impl FnOnce() -> Result<(), Diagnostic>) -> Result<(), Diagnostic> {
        let mut h = DefaultHasher::new();
        text.hash(&mut h);
        let key = (kind, h.finish());
        if let Some(r) = self.map.get(&key) {
            return r.clone();
        }
        if self.map.len() >= Self::CAP {
            self.map.clear();
        }
        let r = f();
        self.map.insert(key, r.clone());
        r
    }
}

/// 检查一段 SQL。
pub fn lint(sql: &str, kind: DbKind, ctx: &LintContext, cache: &mut SyntaxCache) -> Vec<Diagnostic> {
    if !kind.is_sql() {
        return Vec::new();
    }
    let big = sql.len() > MAX_SCRIPT;
    let mut script = Script::default();
    let mut out = Vec::new();
    let stmts = split(sql, kind);
    for stmt in &stmts {
        let text = stmt.text(sql);
        let scan = token::scan(text, kind);
        let (mut diags, failed) = structure::check(&scan, kind);
        let first = first_keyword(text, kind);
        if !failed && !syntax::checked(&first, kind) {
            diags.extend(syntax::unknown_start(&scan, kind));
        } else if !failed && !big && text.len() <= MAX_STMT {
            match cache.get_or(kind, text, || syntax::check(text, &scan, kind)) {
                Err(d) => diags.push(d),
                Ok(()) => {
                    if let Some((p, v)) = ctx.index.and_then(|x| x.product) {
                        diags.extend(version::check(&scan, &first, p, v));
                    }
                }
            }
            if ctx.mode == LintMode::Full {
                diags.extend(refs::check(&scan, kind, ctx, &script));
            }
        }
        if !failed {
            script.update(&scan, &first);
        }
        diags.sort_by_key(|d| d.from);
        diags.truncate(MAX_PER_STMT);
        for mut d in diags {
            d.from = stmt.start16 + utf16_len(&text[..d.from]);
            d.to = stmt.start16 + utf16_len(&text[..d.to.min(text.len())]);
            out.push(d);
        }
    }
    if kind == DbKind::Mysql
        && let Some(d) = delimiter_not_restored(sql, &stmts)
    {
        out.push(d);
    }
    out
}

/// MySQL 脚本里用 DELIMITER 改了分隔符，到结尾也没改回分号：标出最后一条 DELIMITER 命令。
fn delimiter_not_restored(sql: &str, stmts: &[super::split::Stmt]) -> Option<Diagnostic> {
    if split_complete(sql, DbKind::Mysql, ";", true).delimiter == ";" {
        return None;
    }
    let mut last = None;
    let mut pos = 0;
    for line in sql.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let at = pos + (line.len() - trimmed.len());
        let is_cmd = trimmed.len() > 9 && trimmed.as_bytes()[..9].eq_ignore_ascii_case(b"DELIMITER") && trimmed.as_bytes()[9].is_ascii_whitespace();
        if is_cmd && !stmts.iter().any(|s| s.start <= at && at < s.end) {
            last = Some(at);
        }
        pos += line.len();
    }
    let at = last?;
    let from = utf16_len(&sql[..at]);
    Some(Diagnostic::new(
        from,
        from + 9,
        Severity::Warning,
        msg!("lint.delimiterNotRestored", "DELIMITER 改过分隔符，到结尾也没有改回分号"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with(sql: &str, kind: DbKind, mode: LintMode, info: Option<&LintInfo>, columns: &[(&str, &[&str])], schema: &str) -> Vec<(String, &'static str, Severity)> {
        let index = info.map(|i| LintIndex::new(kind, i));
        let raw: HashMap<String, Vec<String>> =
            columns.iter().map(|(t, c)| (t.to_string(), c.iter().map(|x| x.to_string()).collect())).collect();
        let cols = columns_map(kind, index.as_ref(), &raw);
        let ctx = LintContext::new(kind, mode, index.as_ref(), &cols, schema, false);
        let units: Vec<u16> = sql.encode_utf16().collect();
        lint(sql, kind, &ctx, &mut SyntaxCache::default())
            .into_iter()
            .map(|d| (String::from_utf16_lossy(&units[d.from..d.to]), d.message.i18n, d.severity))
            .collect()
    }

    fn run(sql: &str, kind: DbKind) -> Vec<(String, &'static str, Severity)> {
        run_with(sql, kind, LintMode::Full, None, &[], "")
    }

    fn keys<'a>(v: &'a [(String, &'static str, Severity)]) -> Vec<(&'a str, &'static str)> {
        v.iter().map(|(t, k, _)| (t.as_str(), *k)).collect()
    }

    fn sakila() -> LintInfo {
        LintInfo {
            version: "8.0.36".into(),
            case_sensitive: false,
            search: vec!["sakila".into()],
            relations: vec![("sakila".into(), "customer".into()), ("sakila".into(), "payment".into())],
        }
    }

    const CUSTOMER: (&str, &[&str]) = ("customer", &["customer_id", "first_name", "last_name"]);
    const PAYMENT: (&str, &[&str]) = ("payment", &["payment_id", "customer_id", "amount"]);

    #[test]
    fn navicat_example() {
        let sql = "SELECT customer_id,\n       first_name,\n       last_name,\n       SUM(amount) AS total_spend\n\
                   FROM customer c\nLEFT JOIN payment AS p ON customer_id = customer_id\n\
                   GROUP BY customer_id, first_name, cust.last_name\nORDER BY total_spend DESCENDING\nLIMIT 1;";
        let r = run_with(sql, DbKind::Mysql, LintMode::Full, Some(&sakila()), &[CUSTOMER, PAYMENT], "sakila");
        assert_eq!(
            keys(&r),
            [
                ("customer_id", "lint.ambiguousColumn"),
                ("customer_id", "lint.ambiguousColumn"),
                ("customer_id", "lint.ambiguousColumn"),
                ("customer_id", "lint.ambiguousColumn"),
                ("cust", "lint.undefinedAlias"),
                ("DESCENDING", "lint.unexpected"),
            ]
        );
        assert_eq!(r[5].2, Severity::Error);
        assert!(r[..5].iter().all(|x| x.2 == Severity::Warning));

        let fixed = "SELECT c.customer_id, c.first_name, c.last_name, SUM(p.amount) AS total_spend\n\
                     FROM customer c LEFT JOIN payment AS p ON p.customer_id = c.customer_id\n\
                     GROUP BY c.customer_id, c.first_name, c.last_name ORDER BY total_spend DESC LIMIT 1;";
        assert!(run_with(fixed, DbKind::Mysql, LintMode::Full, Some(&sakila()), &[CUSTOMER, PAYMENT], "sakila").is_empty());
        // 只检查语法时不报引用问题。
        assert_eq!(keys(&run_with(sql, DbKind::Mysql, LintMode::Syntax, Some(&sakila()), &[CUSTOMER, PAYMENT], "sakila")), [("DESCENDING", "lint.unexpected")]);
    }

    #[test]
    fn tables_and_columns() {
        let info = sakila();
        let r = |sql: &str| keys(&run_with(sql, DbKind::Mysql, LintMode::Full, Some(&info), &[CUSTOMER, PAYMENT], "sakila")).iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let one = |t: &str, k: &str| vec![(t.to_string(), k.to_string())];
        assert_eq!(r("select * from custmer"), one("custmer", "lint.unknownTable"));
        assert_eq!(r("select c.frist_name from customer c"), one("frist_name", "lint.unknownColumn"));
        assert_eq!(r("select frist_name from customer"), one("frist_name", "lint.unknownColumnBare"));
        assert_eq!(r("insert into payment (amount, amout) values (1, 2)"), one("amout", "lint.unknownColumn"));
        assert_eq!(r("update customer set frist_name = 'a' where customer_id = 1"), one("frist_name", "lint.unknownColumnBare"));
        assert!(r("select * from other_db.whatever, dual").is_empty(), "其他库的表不检查");
        assert!(r("create table x (a int); select * from x").is_empty(), "前面刚建的表");
        assert!(r("use other; select * from y").is_empty(), "切换过数据库");
        assert!(r("with x as (select 1 a) select a from x").is_empty());
        assert!(r("select CUSTOMER_ID from Customer where first_name in (select first_name from customer)").is_empty());
        assert!(r("select customer_id from customer c where exists (select 1 from payment p where p.customer_id = c.customer_id)").is_empty());
        assert!(r("select amount from payment where customer_id in (select customer_id from customer)").is_empty());
        assert!(r("select first_name fn, count(*) n from customer group by fn order by n desc").is_empty());
        assert!(r("select * from customer join payment using (customer_id) where customer_id = 1").is_empty());
        assert!(r("select x.a from (select 1 a) x join customer c on c.customer_id = x.a").is_empty());
        assert!(r("select customer_id from customer union select customer_id from payment order by customer_id").is_empty());
        assert!(r("select CONVERT(first_name USING utf8mb4), CAST(customer_id AS CHAR) from customer").is_empty());
    }

    #[test]
    fn case_sensitive_mysql() {
        let mut info = sakila();
        info.case_sensitive = true;
        let r = run_with("select * from Customer; select * from customer", DbKind::Mysql, LintMode::Full, Some(&info), &[], "sakila");
        assert_eq!(keys(&r), [("Customer", "lint.unknownTable")]);
    }

    #[test]
    fn postgres_search_path() {
        let info = LintInfo {
            version: "PostgreSQL 16.4".into(),
            case_sensitive: false,
            search: vec!["public".into(), "app".into(), "pg_catalog".into()],
            relations: vec![("public".into(), "users".into()), ("app".into(), "orders".into()), ("pg_catalog".into(), "pg_class".into())],
        };
        let r = |sql: &str| run_with(sql, DbKind::Postgres, LintMode::Full, Some(&info), &[("users", &["id", "Title"])], "public");
        assert!(r("select * from users u join orders o on o.user_id = u.id, pg_class").is_empty());
        assert!(r("select * from app.orders, other.t").is_empty());
        assert_eq!(keys(&r("select * from app.users")), [("users", "lint.unknownTable")]);
        assert_eq!(keys(&r("select * from \"Users\"")), [("\"Users\"", "lint.unknownTable")]);
        assert!(r("select \"Title\" from users").is_empty());
        assert_eq!(keys(&r("select title from users")), [("title", "lint.unknownColumnBare")]);
        assert!(r("select ctid, u from users u").is_empty());
    }

    #[test]
    fn sqlite_attached_and_quirks() {
        let info = LintInfo {
            version: "3.46.0".into(),
            case_sensitive: false,
            search: vec!["temp".into(), "main".into(), "aux".into()],
            relations: vec![("main".into(), "t".into()), ("aux".into(), "logs".into()), ("main".into(), "sqlite_master".into())],
        };
        let r = |sql: &str| run_with(sql, DbKind::Sqlite, LintMode::Full, Some(&info), &[("t", &["a", "b"])], "main");
        assert!(r("select rowid, a, \"zzz\" from t join logs; select * from aux.logs, sqlite_master").is_empty());
        assert!(r("select * from json_each('[1]') j, pragma_table_info('t')").is_empty());
        assert_eq!(keys(&r("select c from t")), [("c", "lint.unknownColumnBare")]);
    }

    #[test]
    fn structure_and_scripts() {
        assert_eq!(keys(&run("select 'abc", DbKind::Mysql)), [("'", "lint.unclosedString")]);
        assert_eq!(keys(&run("select 1; select (1", DbKind::Postgres)), [("(", "lint.unclosedParen")]);
        let sql = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END //\n";
        assert_eq!(keys(&run(sql, DbKind::Mysql)), [("DELIMITER", "lint.delimiterNotRestored")]);
        assert_eq!(keys(&run("select 1;\nseL * FROM AA;", DbKind::Mysql)), [("seL", "lint.unknownStatementHint")]);
        assert_eq!(keys(&run("SELECT 1;\n42 SELECT 1;", DbKind::Postgres)), [("42", "lint.badStart")]);
        assert!(run(&format!("{sql}DELIMITER ;\nCALL p();"), DbKind::Mysql).is_empty());
        // 不检查的语句类型写错也不报。
        assert!(run("CREATE TABLE t (a int,, b int); SHOW TABLESS; SET x = ;", DbKind::Mysql).is_empty());
    }

    #[test]
    fn utf16_positions() {
        let r = run("select '中文😀'; select a,, b from t", DbKind::Mysql);
        assert_eq!(keys(&r), [(",", "lint.unexpected")]);
    }

    #[test]
    fn version_rules_need_info() {
        let sql = "with x as (select 1) select * from x";
        assert!(run(sql, DbKind::Mysql).is_empty(), "不知道版本时不检查");
        let mut info = sakila();
        info.version = "5.7.44-log".into();
        let r = run_with(sql, DbKind::Mysql, LintMode::Syntax, Some(&info), &[], "sakila");
        assert_eq!(keys(&r), [("with", "lint.versionTooLow")]);
    }
}
