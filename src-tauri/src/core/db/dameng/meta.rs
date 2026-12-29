//! 数据字典：读取模式、对象、表结构和定义。用 ALL_ 开头的视图，普通用户也能查，只看得到有权限的对象。
//! 视图里没有的（自增列、外键的更新规则）从系统表读，没有权限时从建表语句里取。

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{BODY_ERROR, DmSession, Row, code, denied};
use crate::core::db::{
    Collect, ColumnInfo, DatabaseInfo, DbKind, DbObject, DbResult, LintInfo, MAX_LINT_RELATIONS,
    MAX_RELATIONS, ObjRef, ObjectKind, PUBLIC_SYNONYM, Relation, TableStat, ValueKind, terminate,
};
use crate::core::schema::{
    CheckDef, ColumnDef, DesignInfo, FK_RULES, ForeignKeyDef, IndexDef, IndexPart, ParamShape,
    RoutineDef, RoutineMember, SequenceDef, TableDef, TypeSize, UnitError, ViewDef, strip_parens,
};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design::{self, LONG_ROW};
use crate::core::sql::dml::text_literal;
use crate::core::sql::lexer::{Lexer, Tok};
use crate::core::sql::plsql;
use crate::core::sql::view::parse_create_view;

const K: DbKind = DbKind::Dameng;

pub(super) fn text(r: &Row, i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

pub(super) fn num(r: &Row, i: usize) -> Option<u64> {
    r.get(i)?.as_ref()?.trim().parse().ok()
}

pub(super) fn yes(r: &Row, i: usize) -> bool {
    r.get(i)
        .and_then(|v| v.as_deref())
        .is_some_and(|v| v.starts_with('Y'))
}

pub(super) fn lit(s: &str) -> String {
    text_literal(K, s, false)
}

pub(super) fn q(s: &str) -> String {
    K.quote_ident(s)
}

/// 限定一张表的条件，table 为空时不限定。
fn only(column: &str, table: Option<&str>) -> String {
    table.map_or(String::new(), |t| format!(" AND {column} = {}", lit(t)))
}

/// 名称是前缀加数字，数据库自动生成的都是这样。
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|r| {
        !r.is_empty()
            && r.split('_')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// 物化视图、位图索引、引用动作背后由数据库建的表和触发器，不列出。
fn hidden(name: &str) -> bool {
    ["MTAB$_", "MLOG$_", "BM$_"]
        .iter()
        .any(|p| name.starts_with(p))
        || numbered(name, "REF_CON_TRIG")
        || ["SREF_CON_TRIG", "SREF_CON_TAB"].iter().any(|p| {
            name.strip_prefix(p)
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        })
}

fn object_kind(t: &str) -> Option<ObjectKind> {
    Some(match t {
        "TABLE" => ObjectKind::Table,
        "VIEW" => ObjectKind::View,
        "MATERIALIZED VIEW" => ObjectKind::MaterializedView,
        "FUNCTION" => ObjectKind::Function,
        "PROCEDURE" => ObjectKind::Procedure,
        "TRIGGER" => ObjectKind::Trigger,
        "SEQUENCE" => ObjectKind::Sequence,
        "PACKAGE" => ObjectKind::Package,
        "TYPE" | "CLASS" => ObjectKind::Type,
        "SYNONYM" => ObjectKind::Synonym,
        _ => return None,
    })
}

/// 同义词指向的对象，从第 2 列起依次是模式、名称、数据库链接。
fn synonym_target(r: &Row) -> String {
    let mut out = text(r, 1);
    if !out.is_empty() {
        out.push('.');
    }
    out.push_str(&text(r, 2));
    let link = text(r, 3);
    if !link.is_empty() {
        out.push('@');
        out.push_str(&link);
    }
    out
}

/// 数据字典里的一列。
struct Col {
    table: String,
    def: ColumnDef,
}

/// 约束和它的列（按约束里的顺序）。
struct Constraint {
    table: String,
    name: String,
    /// P 主键、U 唯一、R 外键、C 检查。
    kind: String,
    condition: String,
    r_owner: String,
    r_name: String,
    delete_rule: String,
    /// 实现主键、唯一约束的索引。
    index: String,
    columns: Vec<String>,
}

/// 完整的类型，写法和 `DBMS_METADATA.GET_DDL` 一致。
/// 从 at 起依次是 data_type、data_length、char_length、data_precision、data_scale。
fn type_text(r: &Row, at: usize) -> String {
    let name = text(r, at);
    let (length, chars, precision) = (num(r, at + 1), num(r, at + 2), num(r, at + 3));
    let scale: Option<i64> = r[at + 4].as_ref().and_then(|v| v.trim().parse().ok());
    let s = scale.unwrap_or(0);
    // 带时区的类型在高位上有标志。
    let fraction = s & 0xff;
    if let Some(rest) = name.strip_prefix("INTERVAL ") {
        let p = precision.unwrap_or(2);
        return match rest.split_once(" TO ") {
            Some((from, "SECOND")) => format!("INTERVAL {from}({p}) TO SECOND({fraction})"),
            Some((from, to)) => format!("INTERVAL {from}({p}) TO {to}"),
            None if rest == "SECOND" => format!("INTERVAL SECOND({p}, {fraction})"),
            None => format!("INTERVAL {rest}({p})"),
        };
    }
    if let Some((base, tail)) = name.split_once(" WITH ") {
        return format!("{base}({fraction}) WITH {tail}");
    }
    match name.as_str() {
        "VARCHAR" | "VARCHAR2" | "CHAR" | "CHARACTER" => {
            // 7 和 8 表示长度按字符算。
            let unit = if matches!(s, 7 | 8) { " CHAR" } else { "" };
            let n = chars.filter(|n| *n > 0).or(length).unwrap_or(1);
            format!("{name}({n}{unit})")
        }
        "NVARCHAR" | "NVARCHAR2" | "NCHAR" => {
            // NVARCHAR2 没有给出字符数，字节数是它的 4 倍。
            let n = chars
                .filter(|n| *n > 0)
                .or(length.map(|n| n.div_ceil(4)))
                .unwrap_or(1);
            format!("{name}({n})")
        }
        "BINARY" | "VARBINARY" | "RAW" => format!("{name}({})", length.unwrap_or(1)),
        "DEC" | "DECIMAL" | "NUMERIC" | "NUMBER" => match precision {
            None => name,
            Some(p) if s == 0 => format!("{name}({p})"),
            Some(p) => format!("{name}({p},{s})"),
        },
        "TIME" | "TIMESTAMP" | "DATETIME" => format!("{name}({fraction})"),
        // JSON 和 JSONB 存成带标志的 BLOB。
        "BLOB" if s & 0x4000 != 0 => "JSONB".into(),
        _ => name,
    }
}

/// 从 `(` 后面开始找到配对的 `)`，返回它的起始位置。
fn close_paren(lx: &mut Lexer) -> Option<usize> {
    let mut depth = 1;
    loop {
        let (start, _, t) = lx.next()?;
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(start);
                }
            }
            _ => {}
        }
    }
}

/// 按最外层的逗号分开。
fn split_top(s: &str) -> Vec<&str> {
    let mut lx = Lexer::new(s);
    let (mut depth, mut from, mut out) = (0, 0, Vec::new());
    while let Some((start, end, t)) = lx.next() {
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Punct(',') if depth == 0 => {
                out.push(s[from..start].trim());
                from = end;
            }
            _ => {}
        }
    }
    out.push(s[from..].trim());
    out
}

/// 索引的 CREATE 语句里括号中的各列，和括号后面有没有 GLOBAL。
fn index_parts(sql: &str) -> Option<(Vec<IndexPart>, bool)> {
    let mut lx = Lexer::new(sql);
    while !lx.next()?.2.is("ON") {}
    lx.name()?;
    let (_, open, t) = lx.next()?;
    if t != Tok::Punct('(') {
        return None;
    }
    let close = close_paren(&mut lx)?;
    let mut global = false;
    while let Some((_, _, t)) = lx.next() {
        global |= t.is("GLOBAL");
    }
    let parts = split_top(&sql[open..close])
        .into_iter()
        .map(|p| {
            let mut words = Lexer::new(p);
            let mut last = None;
            while let Some((start, _, t)) = words.next() {
                last = Some((start, t));
            }
            let (body, desc) = match last {
                Some((at, t)) if at > 0 && (t.is("DESC") || t.is("ASC")) => {
                    (p[..at].trim_end(), t.is("DESC"))
                }
                _ => (p, false),
            };
            let mut one = Lexer::new(body);
            match (one.next(), one.next()) {
                (Some((0, _, Tok::Quoted(name))), None) if body.starts_with('"') => IndexPart {
                    column: name,
                    desc,
                    ..Default::default()
                },
                (Some((0, _, Tok::Word(name))), None) => IndexPart {
                    column: name,
                    desc,
                    ..Default::default()
                },
                _ => IndexPart {
                    expr: body.to_string(),
                    desc,
                    ..Default::default()
                },
            }
        })
        .collect();
    Some((parts, global))
}

/// 建表语句里 `PARTITION BY` 后面的部分，去掉各处的 STORAGE 子句。
fn partition_clause(sql: &str) -> String {
    let mut lx = Lexer::new(sql);
    let mut depth = 0;
    let mut from = None;
    while let Some((_, _, t)) = lx.next() {
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            _ if depth == 0 && t.is("PARTITION") => {
                from = lx.next().map(|(_, end, _)| end);
                break;
            }
            _ => {}
        }
    }
    let Some(from) = from else {
        return String::new();
    };
    let mut out = String::new();
    let mut at = from;
    lx.i = from;
    while let Some((start, end, t)) = lx.next() {
        if t.is("STORAGE") {
            out.push_str(sql[at..start].trim_end());
            at = end;
            if matches!(lx.next(), Some((_, _, Tok::Punct('('))))
                && let Some(p) = close_paren(&mut lx)
            {
                at = p + 1;
            }
        } else if t == Tok::Punct(';') {
            out.push_str(&sql[at..start]);
            at = sql.len();
            break;
        }
    }
    out.push_str(&sql[at..]);
    out.replace('\r', "")
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 建表语句里各外键的动作，键是约束名；没有命名的按列名记在 `(列)` 下。
fn fk_actions(sql: &str) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    let mut lx = Lexer::new(sql);
    let mut name = String::new();
    while let Some((_, _, t)) = lx.next() {
        if t.is("CONSTRAINT") {
            name = lx
                .next()
                .and_then(|(_, _, t)| t.ident().map(str::to_string))
                .unwrap_or_default();
        } else if t.is("FOREIGN") {
            lx.next();
            let mut cols = Vec::new();
            while let Some((_, _, t)) = lx.next() {
                match t {
                    Tok::Punct(')') => break,
                    Tok::Punct(_) => {}
                    t => cols.push(t.ident().unwrap_or_default().to_string()),
                }
            }
            let key = if name.is_empty() {
                format!("({})", cols.join(","))
            } else {
                std::mem::take(&mut name)
            };
            // REFERENCES 模式.表(列)
            while let Some((_, _, t)) = lx.next() {
                if t == Tok::Punct(')') {
                    break;
                }
            }
            let mut rules = (String::new(), String::new());
            loop {
                let save = lx.i;
                if !lx.next().is_some_and(|(_, _, t)| t.is("ON")) {
                    lx.i = save;
                    break;
                }
                let update = lx.next().is_some_and(|(_, _, t)| t.is("UPDATE"));
                let mut word = || {
                    lx.next()
                        .and_then(|(_, _, t)| t.ident().map(str::to_ascii_uppercase))
                        .unwrap_or_default()
                };
                let mut rule = word();
                if matches!(rule.as_str(), "SET" | "NO") {
                    rule = format!("{rule} {}", word());
                }
                if rule == "NO ACTION" {
                    rule.clear();
                }
                if update {
                    rules.0 = rule;
                } else {
                    rules.1 = rule;
                }
            }
            out.insert(key, rules);
        } else if matches!(t, Tok::Punct(',')) {
            name.clear();
        }
    }
    out
}

/// SYSCONS.FACTION 的两位依次是更新和删除时的动作。
fn faction(c: Option<char>) -> String {
    match c {
        Some('C') => "CASCADE",
        Some('N') => "SET NULL",
        Some('D') => "SET DEFAULT",
        _ => "",
    }
    .into()
}

impl DmSession {
    pub(super) async fn schema_names(&mut self) -> DbResult<Vec<String>> {
        Ok(self
            .rows(
                "SELECT OBJECT_NAME FROM ALL_OBJECTS WHERE OBJECT_TYPE = 'SCH' ORDER BY OBJECT_NAME",
            )
            .await?
            .iter()
            .map(|r| text(r, 0))
            .collect())
    }

    pub(super) async fn load_objects(&mut self, owner: &str) -> DbResult<Vec<DbObject>> {
        let o = lit(owner);
        let rows = self
            .rows(&format!(
                "SELECT OBJECT_NAME, OBJECT_TYPE, STATUS FROM ALL_OBJECTS WHERE OWNER = {o} \
                 AND OBJECT_TYPE IN ('TABLE', 'VIEW', 'FUNCTION', 'PROCEDURE', 'SEQUENCE', 'PACKAGE', \
                 'PACKAGE BODY', 'TYPE', 'CLASS', 'CLASS BODY', 'SYNONYM', 'TRIGGER') \
                 AND SUBOBJECT_NAME IS NULL ORDER BY OBJECT_NAME"
            ))
            .await?;
        let invalid: HashSet<(ObjectKind, String)> = rows
            .iter()
            .filter(|r| text(r, 2) == "INVALID")
            .filter_map(|r| {
                let ty = text(r, 1);
                Some((object_kind(ty.trim_end_matches(" BODY"))?, text(r, 0)))
            })
            .collect();
        // 物化视图在字典里是视图，数据放在 MTAB$_ 开头的表里。
        let mviews: HashSet<String> = rows
            .iter()
            .filter(|r| text(r, 1) == "TABLE")
            .filter_map(|r| text(r, 0).strip_prefix("MTAB$_").map(str::to_string))
            .collect();
        let mut out: Vec<DbObject> = rows
            .iter()
            .filter_map(|r| {
                let (name, mut kind) = (text(r, 0), object_kind(&text(r, 1))?);
                // 触发器在下面和所属的表一起读。
                if kind == ObjectKind::Trigger || hidden(&name) {
                    return None;
                }
                if kind == ObjectKind::View && mviews.contains(&name) {
                    kind = ObjectKind::MaterializedView;
                }
                Some(DbObject::new(name, kind, String::new()))
            })
            .collect();
        let system = super::SYSTEM_SCHEMAS.contains(&owner);
        let mut targets = HashMap::new();
        for r in self
            .rows(&format!(
                "SELECT SYNONYM_NAME, TABLE_OWNER, TABLE_NAME, DB_LINK, OWNER FROM ALL_SYNONYMS \
                 WHERE OWNER = {o} OR OWNER = 'PUBLIC' AND TABLE_OWNER = {o} ORDER BY SYNONYM_NAME"
            ))
            .await?
        {
            if text(&r, 4) != "PUBLIC" || owner == "PUBLIC" {
                targets.insert(text(&r, 0), synonym_target(&r));
            } else if !system {
                // 指向这个模式的公有同义词也列出来；系统模式的很多，不列。
                let mut o = DbObject::new(text(&r, 0), ObjectKind::Synonym, String::new());
                o.table = synonym_target(&r);
                o.args = PUBLIC_SYNONYM.into();
                out.push(o);
            }
        }
        let comments = self.load_comments(owner, None).await?;
        for o in out.iter_mut() {
            if o.kind.is_relation() {
                o.comment = comments.get(&o.name).cloned().unwrap_or_default();
            } else if o.kind == ObjectKind::Synonym && o.args.is_empty() {
                o.table = targets.get(&o.name).cloned().unwrap_or_default();
            }
        }
        for r in self
            .rows(&format!(
                "SELECT TRIGGER_NAME, TABLE_NAME, STATUS FROM ALL_TRIGGERS WHERE OWNER = {o} ORDER BY TRIGGER_NAME"
            ))
            .await?
        {
            let name = text(&r, 0);
            if hidden(&name) {
                continue;
            }
            let mut o = DbObject::new(name, ObjectKind::Trigger, String::new());
            o.table = text(&r, 1);
            o.disabled = text(&r, 2) == "N";
            out.push(o);
        }
        for o in out.iter_mut().filter(|o| o.args.is_empty()) {
            o.invalid = invalid.contains(&(o.kind, o.name.clone()));
        }
        Ok(out)
    }

    async fn load_comments(
        &mut self,
        owner: &str,
        table: Option<&str>,
    ) -> DbResult<HashMap<String, String>> {
        Ok(self
            .rows(&format!(
                "SELECT TABLE_NAME, COMMENTS FROM ALL_TAB_COMMENTS WHERE OWNER = {}{} AND COMMENTS IS NOT NULL",
                lit(owner),
                only("TABLE_NAME", table)
            ))
            .await?
            .iter()
            .map(|r| (text(r, 0), text(r, 1)))
            .filter(|(_, c)| !c.is_empty())
            .collect())
    }

    pub(super) async fn load_relations(&mut self) -> DbResult<Vec<Relation>> {
        let system: Vec<String> = super::SYSTEM_SCHEMAS.iter().map(|s| lit(s)).collect();
        let rows = self
            .rows(&format!(
                "SELECT OWNER, OBJECT_NAME, OBJECT_TYPE FROM ALL_OBJECTS WHERE OBJECT_TYPE IN ('TABLE', 'VIEW') \
                 AND SUBOBJECT_NAME IS NULL AND OWNER NOT IN ({}) ORDER BY OBJECT_NAME, OWNER LIMIT {MAX_RELATIONS}",
                system.join(", ")
            ))
            .await?;
        let mviews: HashSet<(String, String)> = rows
            .iter()
            .filter_map(|r| Some((text(r, 0), text(r, 1).strip_prefix("MTAB$_")?.to_string())))
            .collect();
        Ok(rows
            .iter()
            .filter(|r| !hidden(&text(r, 1)))
            .filter_map(|r| {
                let key = (text(r, 0), text(r, 1));
                let kind = if mviews.contains(&key) {
                    ObjectKind::MaterializedView
                } else {
                    object_kind(&text(r, 2))?
                };
                Some(Relation {
                    database: key.0,
                    schema: String::new(),
                    name: key.1,
                    kind,
                })
            })
            .collect())
    }

    /// 行数来自最近一次收集的统计信息，占用的空间是分配给表的页。
    pub(super) async fn load_stats(
        &mut self,
        owner: &str,
        table: Option<&str>,
    ) -> DbResult<Vec<TableStat>> {
        let o = lit(owner);
        let objects = self
            .rows(&format!(
                "SELECT OBJECT_NAME, OBJECT_TYPE, TO_CHAR(CREATED, 'YYYY-MM-DD HH24:MI:SS'), \
                 TO_CHAR(LAST_DDL_TIME, 'YYYY-MM-DD HH24:MI:SS') FROM ALL_OBJECTS WHERE OWNER = {o} \
                 AND OBJECT_TYPE IN ('TABLE', 'VIEW') AND SUBOBJECT_NAME IS NULL{} ORDER BY OBJECT_NAME",
                match table {
                    Some(t) => format!(" AND OBJECT_NAME IN ({}, {})", lit(t), lit(&format!("MTAB$_{t}"))),
                    None => String::new(),
                }
            ))
            .await?;
        let mviews: HashSet<String> = objects
            .iter()
            .filter_map(|r| text(r, 0).strip_prefix("MTAB$_").map(str::to_string))
            .collect();
        // 没有收集过统计信息时 NUM_ROWS 为空，改用服务器记录的行数。
        let stats: HashMap<String, Row> = self
            .rows(&format!(
                "SELECT TABLE_NAME, COALESCE(NUM_ROWS, TABLE_ROWCOUNT(OWNER, TABLE_NAME)), TABLE_USED_PAGES(OWNER, TABLE_NAME) * PAGE() FROM ALL_TABLES \
                 WHERE OWNER = {o}{}",
                only("TABLE_NAME", table)
            ))
            .await?
            .into_iter()
            .map(|r| (text(&r, 0), r))
            .collect();
        // 聚集索引就是表数据本身。
        let indexes: HashMap<String, Option<u64>> = self
            .rows(&format!(
                "SELECT TABLE_NAME, SUM(INDEX_USED_PAGES(OWNER, INDEX_NAME)) * PAGE() FROM ALL_INDEXES \
                 WHERE TABLE_OWNER = {o}{} AND INDEX_TYPE NOT IN ('CLUSTER', 'VIRTUAL', 'DOMAIN') GROUP BY TABLE_NAME",
                only("TABLE_NAME", table)
            ))
            .await?
            .iter()
            .map(|r| (text(r, 0), num(r, 1)))
            .collect();
        let comments = self.load_comments(owner, table).await?;
        Ok(objects
            .iter()
            .filter(|r| !hidden(&text(r, 0)))
            .filter_map(|r| {
                let (name, mut kind) = (text(r, 0), object_kind(&text(r, 1))?);
                if mviews.contains(&name) {
                    kind = ObjectKind::MaterializedView;
                }
                let s = stats.get(&name);
                let index = indexes.get(&name).copied().flatten();
                Some(TableStat {
                    kind: Some(kind),
                    rows: s.and_then(|s| num(s, 1)),
                    data_size: s
                        .and_then(|s| num(s, 2))
                        .map(|n| n.saturating_sub(index.unwrap_or(0))),
                    index_size: s.and(Some(index.unwrap_or(0))),
                    created: text(r, 2),
                    updated: text(r, 3),
                    owner: owner.to_string(),
                    comment: comments.get(&name).cloned().unwrap_or_default(),
                    name,
                    ..Default::default()
                })
            })
            .collect())
    }

    pub(super) async fn schema_info(&mut self, owner: &str) -> DbResult<DatabaseInfo> {
        let o = lit(owner);
        let size = self
            .rows(&format!(
                "SELECT SUM(TABLE_USED_PAGES(OWNER, TABLE_NAME)) * PAGE() FROM ALL_TABLES WHERE OWNER = {o}"
            ))
            .await?
            .first()
            .and_then(|r| num(r, 0));
        let user = if self.system().await? {
            self.rows(&format!(
                "SELECT U.NAME FROM SYSOBJECTS S JOIN SYSOBJECTS U ON U.ID = S.PID WHERE S.TYPE$ = 'SCH' AND S.NAME = {o}"
            ))
            .await?
            .first()
            .map(|r| text(r, 0))
            .unwrap_or_default()
        } else {
            String::new()
        };
        Ok(DatabaseInfo {
            charset: self.conn.encoding().name().to_string(),
            owner: user,
            size,
            ..Default::default()
        })
    }

    /// 自增列：表名到列名、起始值和增量。普通用户查不了系统表，逐张表看查询结果里的标志。
    async fn identities(
        &mut self,
        owner: &str,
        tables: &[String],
    ) -> DbResult<HashMap<String, (String, String)>> {
        let mut out = HashMap::new();
        let found: Vec<(String, String)> = if self.system().await? {
            let filter = match tables {
                [one] => format!(" AND O.NAME = {}", lit(one)),
                _ => String::new(),
            };
            self.rows(&format!(
                "SELECT O.NAME, C.NAME FROM SYSOBJECTS O JOIN SYSCOLUMNS C ON C.ID = O.ID \
                 WHERE O.SUBTYPE$ = 'UTAB' AND O.PID = -1 AND BITAND(C.INFO2, 1) = 1 AND O.SCHID = \
                 (SELECT ID FROM SYSOBJECTS WHERE TYPE$ = 'SCH' AND NAME = {}){filter}",
                lit(owner)
            ))
            .await?
            .iter()
            .map(|r| (text(r, 0), text(r, 1)))
            .collect()
        } else {
            let mut list = Vec::new();
            for t in tables {
                let sql = format!("SELECT * FROM {}.{} WHERE 1 = 0", q(owner), q(t));
                let reply = self.request(&sql, async |c| c.execute(&sql).await).await;
                match reply {
                    Ok(r) => list.extend(
                        r.columns
                            .iter()
                            .find(|c| c.auto_increment)
                            .map(|c| (t.clone(), c.base_name.clone())),
                    ),
                    Err(e) if e.connection_lost => return Err(e),
                    // 看得到表，但没有查询权限。
                    Err(_) => {}
                }
            }
            list
        };
        for (table, column) in found {
            let name = lit(&format!("{}.{}", q(owner), q(&table)));
            let r = self
                .rows(&format!("SELECT IDENT_SEED({name}), IDENT_INCR({name})"))
                .await?;
            let (seed, step) = r
                .first()
                .map(|r| (text(r, 0), text(r, 1)))
                .unwrap_or_default();
            let identity = if (seed.as_str(), step.as_str()) == ("1", "1") {
                String::new()
            } else {
                format!("{seed}, {step}")
            };
            out.insert(table, (column, identity));
        }
        Ok(out)
    }

    async fn load_columns(&mut self, owner: &str, table: Option<&str>) -> DbResult<Vec<Col>> {
        let o = lit(owner);
        let filter = only("TABLE_NAME", table);
        let rows = self
            .rows(&format!(
                "SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, DATA_LENGTH, CHAR_LENGTH, DATA_PRECISION, DATA_SCALE, \
                 NULLABLE, VIRTUAL_COLUMN, DATA_DEFAULT FROM ALL_TAB_COLS WHERE OWNER = {o}{filter} \
                 ORDER BY TABLE_NAME, COLUMN_ID"
            ))
            .await?;
        let mut comments: HashMap<(String, String), String> = self
            .rows(&format!(
                "SELECT TABLE_NAME, COLUMN_NAME, COMMENTS FROM ALL_COL_COMMENTS WHERE SCHEMA_NAME = {o}{filter} \
                 AND COMMENTS IS NOT NULL"
            ))
            .await?
            .iter()
            .map(|r| ((text(r, 0), text(r, 1)), text(r, 2)))
            .collect();
        let tables: Vec<String> = self
            .rows(&format!(
                "SELECT TABLE_NAME FROM ALL_TABLES WHERE OWNER = {o}{filter}"
            ))
            .await?
            .iter()
            .map(|r| text(r, 0))
            .collect();
        let identity = self.identities(owner, &tables).await?;
        let classes = self.classes(owner, &rows).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let (table, name) = (text(r, 0), text(r, 1));
                let auto = identity.get(&table).filter(|(c, _)| *c == name);
                let expr = text(r, 9).trim().to_string();
                let generated = yes(r, 8);
                let raw = text(r, 2);
                let def = ColumnDef {
                    orig: name.clone(),
                    data_type: classes
                        .get(&raw)
                        .cloned()
                        .unwrap_or_else(|| type_text(r, 2)),
                    not_null: !yes(r, 7),
                    auto_increment: auto.is_some(),
                    identity: auto.map(|(_, i)| i.clone()).unwrap_or_default(),
                    default: if generated || auto.is_some() || expr.eq_ignore_ascii_case("NULL") {
                        String::new()
                    } else {
                        expr.clone()
                    },
                    generated: if generated {
                        strip_parens(&expr).to_string()
                    } else {
                        String::new()
                    },
                    comment: comments
                        .remove(&(table.clone(), name.clone()))
                        .unwrap_or_default(),
                    name,
                    ..Default::default()
                };
                Col { table, def }
            })
            .collect())
    }

    /// 自定义类型的列在字典里是 `CLASS加对象 ID`，换成类型名；同一个模式里的不带模式名。
    async fn classes(&mut self, owner: &str, rows: &[Row]) -> DbResult<HashMap<String, String>> {
        let ids: HashSet<String> = rows
            .iter()
            .map(|r| text(r, 2))
            .filter(|t| numbered(t, "CLASS"))
            .map(|t| t["CLASS".len()..].to_string())
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let list: Vec<String> = ids.into_iter().collect();
        Ok(self
            .rows(&format!(
                "SELECT DISTINCT OBJECT_ID, OWNER, OBJECT_NAME FROM ALL_OBJECTS WHERE OBJECT_ID IN ({})",
                list.join(", ")
            ))
            .await?
            .iter()
            .map(|r| {
                let (o, name) = (text(r, 1), q(&text(r, 2)));
                let full = if o == owner {
                    name
                } else {
                    format!("{}.{name}", q(&o))
                };
                (format!("CLASS{}", text(r, 0)), full)
            })
            .collect())
    }

    async fn load_constraints(
        &mut self,
        owner: &str,
        table: Option<&str>,
        kinds: &str,
    ) -> DbResult<Vec<Constraint>> {
        let o = lit(owner);
        let filter = only("TABLE_NAME", table);
        let mut columns: HashMap<(String, String), Vec<String>> = HashMap::new();
        for r in self
            .rows(&format!(
                "SELECT TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME FROM ALL_CONS_COLUMNS WHERE OWNER = {o}{filter} \
                 ORDER BY CONSTRAINT_NAME, POSITION"
            ))
            .await?
        {
            columns
                .entry((text(&r, 0), text(&r, 1)))
                .or_default()
                .push(text(&r, 2));
        }
        Ok(self
            .rows(&format!(
                "SELECT TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE, R_OWNER, R_CONSTRAINT_NAME, DELETE_RULE, \
                 INDEX_NAME, SEARCH_CONDITION FROM ALL_CONSTRAINTS WHERE OWNER = {o}{filter} \
                 AND CONSTRAINT_TYPE IN ({kinds}) ORDER BY TABLE_NAME, CONSTRAINT_NAME"
            ))
            .await?
            .iter()
            .map(|r| {
                let (table, name) = (text(r, 0), text(r, 1));
                Constraint {
                    columns: columns
                        .remove(&(table.clone(), name.clone()))
                        .unwrap_or_default(),
                    table,
                    name,
                    kind: text(r, 2),
                    r_owner: text(r, 3),
                    r_name: text(r, 4),
                    delete_rule: text(r, 5),
                    index: text(r, 6),
                    condition: text(r, 7),
                }
            })
            .collect())
    }

    pub(super) async fn column_infos(
        &mut self,
        owner: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let pk: Vec<String> = self
            .load_constraints(owner, Some(table), "'P'")
            .await?
            .into_iter()
            .flat_map(|k| k.columns)
            .collect();
        Ok(self
            .load_columns(owner, Some(table))
            .await?
            .into_iter()
            .map(|x| {
                let d = x.def;
                let bit = d.data_type == "BIT";
                ColumnInfo {
                    nullable: !d.not_null,
                    default: Some(d.default).filter(|s| !s.is_empty()),
                    primary_key: pk.contains(&d.name),
                    auto_increment: d.auto_increment,
                    generated: !d.generated.is_empty(),
                    comment: d.comment,
                    value_kind: if bit {
                        ValueKind::Bool
                    } else {
                        ValueKind::Plain
                    },
                    options: if bit {
                        vec!["1".into(), "0".into()]
                    } else {
                        Vec::new()
                    },
                    type_name: d.data_type,
                    name: d.name,
                }
            })
            .collect())
    }

    /// 唯一索引（含唯一约束的），不含主键的和表达式索引。
    pub(super) async fn load_unique_keys(
        &mut self,
        owner: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let pk: HashSet<String> = self
            .load_constraints(owner, Some(table), "'P'")
            .await?
            .into_iter()
            .map(|k| k.index)
            .collect();
        Ok(self
            .load_indexes(owner, Some(table))
            .await?
            .into_iter()
            .filter(|(_, i)| {
                i.unique && !pk.contains(&i.name) && i.columns.iter().all(|p| p.expr.is_empty())
            })
            .map(|(_, i)| i.columns.into_iter().map(|p| p.column).collect())
            .collect())
    }

    /// 表上的索引：(表名, 索引)，不含表自带的聚集索引和外键内部用的索引。
    async fn load_indexes(
        &mut self,
        owner: &str,
        table: Option<&str>,
    ) -> DbResult<Vec<(String, IndexDef)>> {
        let o = lit(owner);
        let filter = only("TABLE_NAME", table);
        let mut parts: HashMap<String, Vec<IndexPart>> = HashMap::new();
        for r in self
            .rows(&format!(
                "SELECT INDEX_NAME, COLUMN_NAME, DESCEND FROM ALL_IND_COLUMNS WHERE TABLE_OWNER = {o}{filter} \
                 ORDER BY INDEX_NAME, COLUMN_POSITION"
            ))
            .await?
        {
            parts.entry(text(&r, 0)).or_default().push(IndexPart {
                column: text(&r, 1),
                desc: text(&r, 2) == "DESC",
                ..Default::default()
            });
        }
        let rows = self
            .rows(&format!(
                "SELECT TABLE_NAME, INDEX_NAME, UNIQUENESS, INDEX_TYPE, PARTITIONED, OWNER FROM ALL_INDEXES \
                 WHERE TABLE_OWNER = {o}{filter} AND INDEX_TYPE <> 'VIRTUAL' ORDER BY TABLE_NAME, INDEX_NAME"
            ))
            .await?;
        let partitioned: HashSet<String> = rows
            .iter()
            .filter(|r| yes(r, 4))
            .map(|r| text(r, 0))
            .collect();
        let mut out = Vec::new();
        for r in &rows {
            let (table, name, ty) = (text(r, 0), text(r, 1), text(r, 3));
            // 聚集主键的索引也要留着，用来和约束对应；其他自动建的是表本身。
            if ty == "CLUSTER" && numbered(&name, "INDEX") && text(r, 2) != "UNIQUE" {
                continue;
            }
            let mut index = IndexDef {
                columns: parts.remove(&name).unwrap_or_default(),
                unique: text(r, 2) == "UNIQUE" && ty != "DOMAIN",
                kind: match ty.as_str() {
                    t if t.contains("BITMAP") => "BITMAP".into(),
                    "CLUSTER" => "CLUSTER".into(),
                    "DOMAIN" => "CONTEXT".into(),
                    t if t.contains("SPATIAL") => "SPATIAL".into(),
                    _ => String::new(),
                },
                name,
                ..Default::default()
            };
            // 字典里没有表达式的位置，只能从定义里取；分区表的索引要知道是不是全局的。
            let global = partitioned.contains(&table) && !yes(r, 4);
            if ty.contains("FUNCTION")
                && let Some(sql) = self.get_ddl("INDEX", &text(r, 5), &index.name).await?
                && let Some((list, _)) = index_parts(&sql)
            {
                index.columns = list;
            }
            if global && ty != "DOMAIN" {
                index.partition = "GLOBAL".into();
            }
            if ty == "DOMAIN" {
                index.sql = self.context_index(owner, &table, &index).await?;
            }
            out.push((table, index));
        }
        Ok(out)
    }

    /// 全文索引的定义。`GET_DDL` 不认全文索引，分词参数从系统表读。
    async fn context_index(
        &mut self,
        owner: &str,
        table: &str,
        index: &IndexDef,
    ) -> DbResult<String> {
        let mut lexer = String::new();
        if self.system().await? {
            let r = self
                .rows(&format!(
                    "SELECT T.TXT FROM SYSTEXTS T JOIN SYSOBJECTS O ON O.ID = T.ID WHERE O.NAME = {} \
                     AND O.SCHID = (SELECT ID FROM SYSOBJECTS WHERE TYPE$ = 'SCH' AND NAME = {})",
                    lit(&index.name),
                    lit(owner)
                ))
                .await?;
            if let Some(sql) = r.first().map(|r| text(r, 0)).filter(|s| !s.is_empty()) {
                let mut lx = Lexer::new(&sql);
                while let Some((_, _, t)) = lx.next() {
                    if t.is("LEXER")
                        && let Some((_, _, t)) = lx.next()
                    {
                        lexer = format!(" LEXER {}", t.ident().unwrap_or_default());
                    }
                }
            }
        }
        let cols: Vec<String> = index.columns.iter().map(|c| q(&c.column)).collect();
        if cols.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "CREATE CONTEXT INDEX {} ON {}.{}({}){lexer}",
            q(&index.name),
            q(owner),
            q(table),
            cols.join(", ")
        ))
    }

    /// 外键的更新和删除动作：(更新, 删除)，键是约束名。
    /// 字典视图没有更新动作，删除动作也不全对。
    async fn load_actions(
        &mut self,
        owner: &str,
        list: &[&Constraint],
    ) -> DbResult<HashMap<String, (String, String)>> {
        let mut out = HashMap::new();
        if self.system().await? {
            for r in self
                .rows(&format!(
                    "SELECT O.NAME, C.FACTION FROM SYSCONS C JOIN SYSOBJECTS O ON O.ID = C.ID WHERE C.TYPE$ = 'F' \
                     AND O.SCHID = (SELECT ID FROM SYSOBJECTS WHERE TYPE$ = 'SCH' AND NAME = {})",
                    lit(owner)
                ))
                .await?
            {
                let f = text(&r, 1);
                let mut c = f.chars();
                out.insert(text(&r, 0), (faction(c.next()), faction(c.next())));
            }
            return Ok(out);
        }
        let tables: HashSet<&str> = list.iter().map(|k| k.table.as_str()).collect();
        for t in tables {
            let Some(sql) = self.get_ddl("TABLE", owner, t).await? else {
                continue;
            };
            let mut found = fk_actions(&sql);
            for k in list.iter().filter(|k| k.table == t) {
                let rules = found
                    .remove(&k.name)
                    .or_else(|| found.remove(&format!("({})", k.columns.join(","))));
                if let Some(r) = rules {
                    out.insert(k.name.clone(), r);
                }
            }
        }
        Ok(out)
    }

    pub(super) async fn load_foreign_keys(
        &mut self,
        owner: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        let list = self.load_constraints(owner, Some(table), "'R'").await?;
        Ok(self
            .fks(owner, &list)
            .await?
            .remove(table)
            .unwrap_or_default())
    }

    async fn fks(
        &mut self,
        owner: &str,
        list: &[Constraint],
    ) -> DbResult<HashMap<String, Vec<ForeignKeyDef>>> {
        let mut out: HashMap<String, Vec<ForeignKeyDef>> = HashMap::new();
        let keys: Vec<&Constraint> = list.iter().filter(|k| k.kind == "R").collect();
        if keys.is_empty() {
            return Ok(out);
        }
        // 引用的约束可能在其他表、其他模式里。
        let owners: HashSet<&str> = keys.iter().map(|k| k.r_owner.as_str()).collect();
        let mut refs: HashMap<(String, String), (String, Vec<String>)> = HashMap::new();
        for o in owners {
            let filter = if keys.len() <= 50 {
                let names: Vec<String> = keys
                    .iter()
                    .filter(|k| k.r_owner == o)
                    .map(|k| lit(&k.r_name))
                    .collect();
                format!(" AND CONSTRAINT_NAME IN ({})", names.join(", "))
            } else {
                String::new()
            };
            for r in self
                .rows(&format!(
                    "SELECT CONSTRAINT_NAME, TABLE_NAME, COLUMN_NAME FROM ALL_CONS_COLUMNS WHERE OWNER = {}{filter} \
                     AND POSITION IS NOT NULL ORDER BY CONSTRAINT_NAME, POSITION",
                    lit(o)
                ))
                .await?
            {
                refs.entry((o.to_string(), text(&r, 0)))
                    .or_insert_with(|| (text(&r, 1), Vec::new()))
                    .1
                    .push(text(&r, 2));
            }
        }
        let actions = self.load_actions(owner, &keys).await?;
        for k in keys {
            let (ref_table, ref_columns) = refs
                .get(&(k.r_owner.clone(), k.r_name.clone()))
                .cloned()
                .unwrap_or_default();
            let (on_update, on_delete) = actions.get(&k.name).cloned().unwrap_or_else(|| {
                let d = if k.delete_rule == "NO ACTION" {
                    String::new()
                } else {
                    k.delete_rule.clone()
                };
                (String::new(), d)
            });
            out.entry(k.table.clone()).or_default().push(ForeignKeyDef {
                name: k.name.clone(),
                columns: k.columns.clone(),
                ref_schema: if k.r_owner == owner {
                    String::new()
                } else {
                    k.r_owner.clone()
                },
                ref_table,
                ref_columns,
                on_update,
                on_delete,
            });
        }
        Ok(out)
    }

    /// 表的结构，table 为空时读整个模式。
    pub(super) async fn load_tables(
        &mut self,
        owner: &str,
        table: Option<&str>,
    ) -> DbResult<BTreeMap<String, TableDef>> {
        let rows = self
            .rows(&format!(
                "SELECT TABLE_NAME, TEMPORARY, DURATION, PARTITIONED FROM ALL_TABLES WHERE OWNER = {}{}",
                lit(owner),
                only("TABLE_NAME", table)
            ))
            .await?;
        let mut out = BTreeMap::new();
        for r in &rows {
            let name = text(r, 0);
            if hidden(&name) {
                continue;
            }
            let mut def = TableDef {
                name: name.clone(),
                temporary: match (yes(r, 1), text(r, 2).as_str()) {
                    (false, _) => String::new(),
                    (true, "SYS$SESSION") => "PRESERVE ROWS".into(),
                    (true, _) => "DELETE ROWS".into(),
                },
                ..Default::default()
            };
            if yes(r, 3) {
                let sql = self.try_ddl("TABLE", owner, &name).await?;
                def.partition_by = partition_clause(&sql.unwrap_or_default());
            }
            out.insert(name, def);
        }
        if out.is_empty() {
            return Ok(out);
        }
        for name in self.long_rows(owner, table, &out).await? {
            if let Some(t) = out.get_mut(&name) {
                t.storage = vec![LONG_ROW.into()];
            }
        }
        for (name, comment) in self.load_comments(owner, table).await? {
            if let Some(t) = out.get_mut(&name) {
                t.comment = comment;
            }
        }
        for x in self.load_columns(owner, table).await? {
            if let Some(t) = out.get_mut(&x.table) {
                t.columns.push(x.def);
            }
        }
        let list = self
            .load_constraints(owner, table, "'P', 'U', 'R', 'C'")
            .await?;
        for (name, keys) in self.fks(owner, &list).await? {
            if let Some(t) = out.get_mut(&name) {
                t.foreign_keys = keys;
            }
        }
        // 主键和唯一约束用的索引：索引名 → 约束名。
        let mut backing = HashMap::new();
        for k in list {
            let Some(t) = out.get_mut(&k.table) else {
                continue;
            };
            match k.kind.as_str() {
                "P" => {
                    backing.insert(k.index, k.name.clone());
                    t.primary_key = k.columns;
                    t.primary_key_name = k.name;
                }
                "U" => {
                    backing.insert(k.index, k.name.clone());
                    t.indexes.push(IndexDef {
                        name: k.name,
                        columns: k
                            .columns
                            .into_iter()
                            .map(|column| IndexPart {
                                column,
                                ..Default::default()
                            })
                            .collect(),
                        unique: true,
                        constraint: true,
                        ..Default::default()
                    });
                }
                "C" => t.checks.push(CheckDef {
                    name: k.name,
                    expr: strip_parens(&k.condition).to_string(),
                }),
                _ => {}
            }
        }
        for (name, index) in self.load_indexes(owner, table).await? {
            if let Some(key) = backing.get(&index.name) {
                if index.kind == "CLUSTER"
                    && let Some(t) = out.get_mut(&name)
                {
                    match t
                        .indexes
                        .iter_mut()
                        .find(|i| i.constraint && i.name == *key)
                    {
                        Some(i) => i.kind = index.kind,
                        None => t.primary_key_cluster = true,
                    }
                }
                continue;
            }
            if let Some(t) = out.get_mut(&name) {
                t.indexes.push(index);
            }
        }
        Ok(out)
    }

    /// 打开了超长记录的表：一行可以超过半页。
    async fn long_rows(
        &mut self,
        owner: &str,
        table: Option<&str>,
        tables: &BTreeMap<String, TableDef>,
    ) -> DbResult<Vec<String>> {
        if self.system().await? {
            let rows = self
                .rows(&format!(
                    "SELECT NAME FROM SYSOBJECTS WHERE SUBTYPE$ = 'UTAB' AND INFO3 & 1125899906842624 <> 0 \
                     AND SCHID = (SELECT ID FROM SYSOBJECTS WHERE TYPE$ = 'SCH' AND NAME = {}){}",
                    lit(owner),
                    only("NAME", table)
                ))
                .await?;
            return Ok(rows.iter().map(|r| text(r, 0)).collect());
        }
        let mut out = Vec::new();
        for name in tables.keys() {
            let sql = self
                .try_ddl("TABLE", owner, name)
                .await?
                .unwrap_or_default();
            if sql
                .rfind("STORAGE(")
                .is_some_and(|i| sql[i..].contains(LONG_ROW))
            {
                out.push(name.clone());
            }
        }
        Ok(out)
    }

    /// 用 DBMS_METADATA 取定义，对象不存在时返回 None。
    async fn try_ddl(&mut self, ty: &str, owner: &str, name: &str) -> DbResult<Option<String>> {
        let r = self
            .rows(&format!(
                "SELECT DBMS_METADATA.GET_DDL('{ty}', {}, {})",
                lit(name),
                lit(owner)
            ))
            .await;
        match r {
            Ok(rows) => Ok(rows
                .first()
                .map(|r| text(r, 0).replace("\r\n", "\n").trim().to_string())
                .filter(|s| !s.is_empty())),
            Err(e) if matches!(code(&e), Some(-20008 | -6815)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 同上，没有权限查看时也返回 None。
    async fn get_ddl(&mut self, ty: &str, owner: &str, name: &str) -> DbResult<Option<String>> {
        match self.try_ddl(ty, owner, name).await {
            Err(e) if denied(&e) => Ok(None),
            r => r,
        }
    }

    pub(super) async fn load_view(&mut self, owner: &str, view: &str) -> DbResult<Option<ViewDef>> {
        // 创建时的原文，带有列名、注释和检查选项。
        if let Some(sql) = self.get_ddl("VIEW", owner, view).await?
            && let Some(mut v) = parse_create_view(&sql)
        {
            v.name = view.to_string();
            return Ok(Some(v));
        }
        let rows = self
            .rows(&format!(
                "SELECT TEXT FROM ALL_VIEWS WHERE OWNER = {} AND VIEW_NAME = {}",
                lit(owner),
                lit(view)
            ))
            .await?;
        let Some(definition) = rows.first().map(|r| text(r, 0)) else {
            return Ok(None);
        };
        let names: Vec<String> = self
            .load_columns(owner, Some(view))
            .await?
            .iter()
            .map(|c| q(&c.def.name))
            .collect();
        let checked = !self
            .rows(&format!(
                "SELECT 1 FROM ALL_CONSTRAINTS WHERE CONSTRAINT_TYPE = 'V' AND OWNER = {} AND TABLE_NAME = {}",
                lit(owner),
                lit(view)
            ))
            .await?
            .is_empty();
        Ok(Some(ViewDef {
            name: view.to_string(),
            columns: names.join(", "),
            definition: definition.trim().trim_end_matches(';').trim_end().into(),
            check_option: if checked { "CASCADED" } else { "" }.into(),
            ..Default::default()
        }))
    }

    /// ALL_SOURCE 里的源码（创建时的原文），包和类型的头和体各一条。
    async fn source(&mut self, kind: ObjectKind, owner: &str, name: &str) -> DbResult<Vec<String>> {
        let types = match kind {
            ObjectKind::Function | ObjectKind::Procedure => "'PROC'",
            ObjectKind::Trigger => "'TRIG'",
            ObjectKind::Package => "'PACKAGE', 'PACKAGE BODY'",
            ObjectKind::Type => "'TYPE', 'CLASS', 'CLASS BODY', 'TYPE BODY'",
            _ => return Ok(Vec::new()),
        };
        Ok(self
            .rows(&format!(
                "SELECT TEXT FROM ALL_SOURCE WHERE OWNER = {} AND NAME = {} AND TYPE IN ({types}) ORDER BY TYPE",
                lit(owner),
                lit(name)
            ))
            .await?
            .iter()
            .map(|r| text(r, 0).replace("\r\n", "\n").trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }

    async fn source_text(
        &mut self,
        kind: ObjectKind,
        owner: &str,
        name: &str,
    ) -> DbResult<Option<String>> {
        let list: Vec<String> = self
            .source(kind, owner, name)
            .await?
            .iter()
            .map(|s| format!("{}\n/", s.trim_end()))
            .collect();
        Ok((!list.is_empty()).then(|| list.join("\n\n")))
    }

    /// 编辑用的源码和执行用的参数。参数从源码里解析：字典里没有包的参数，也没有完整的类型。
    pub(super) async fn load_routine(
        &mut self,
        owner: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        let parts = self.source(obj.kind, owner, &obj.name).await?;
        let Some(head) = parts.first() else {
            return Ok(None);
        };
        let mut members = match obj.kind {
            ObjectKind::Package | ObjectKind::Function | ObjectKind::Procedure => {
                plsql::members(head)
            }
            _ => Vec::new(),
        };
        let local = if obj.kind == ObjectKind::Package {
            plsql::package_types(head)
        } else {
            Vec::new()
        };
        self.shapes(owner, &obj.name, &local, &mut members).await?;
        let mut def = RoutineDef {
            source: parts
                .iter()
                .map(|s| format!("{}\n/", s.trim_end()))
                .collect::<Vec<_>>()
                .join("\n\n"),
            ..Default::default()
        };
        if obj.kind == ObjectKind::Package {
            def.members = members;
        } else if let Some(m) = members.into_iter().next() {
            def.params = m.params;
            def.returns = m.returns;
            def.pipelined = m.pipelined;
        }
        Ok(Some(def))
    }

    /// 参数的类型是自定义类型时，区分对象和集合。local 是包里声明的类型，在包外使用要带上包名。
    async fn shapes(
        &mut self,
        owner: &str,
        package: &str,
        local: &[String],
        members: &mut [RoutineMember],
    ) -> DbResult<()> {
        let any = members
            .iter()
            .flat_map(|m| &m.params)
            .any(|p| p.shape == ParamShape::Object);
        if !any {
            return Ok(());
        }
        let types: HashMap<(String, String), bool> = self
            .rows(
                "SELECT OWNER, OBJECT_NAME, OBJECT_TYPE FROM ALL_OBJECTS WHERE OBJECT_TYPE IN ('TYPE', 'CLASS')",
            )
            .await?
            .iter()
            .map(|r| ((text(r, 0), text(r, 1)), text(r, 2) == "TYPE"))
            .collect();
        for p in members.iter_mut().flat_map(|m| &mut m.params) {
            if p.shape != ParamShape::Object {
                continue;
            }
            let (o, name) = plsql::type_name(&p.data_type);
            if o.as_deref().is_none_or(|o| o == package) && local.contains(&name) {
                p.shape = ParamShape::Opaque;
                p.data_type = format!("{}.{}.{}", q(owner), q(package), q(&name));
                continue;
            }
            let o = o.unwrap_or_else(|| owner.to_string());
            p.shape = match types.get(&(o.clone(), name.clone())) {
                Some(true) => ParamShape::Collection,
                Some(false) => ParamShape::Object,
                None => ParamShape::Opaque,
            };
            if p.shape == ParamShape::Object {
                let src = self.source(ObjectKind::Type, &o, &name).await?;
                p.fields = src
                    .first()
                    .map(|s| plsql::type_fields(s))
                    .unwrap_or_default();
            }
            if p.shape != ParamShape::Opaque {
                p.data_type = format!("{}.{}", q(&o), q(&name));
            }
        }
        Ok(())
    }

    /// 重新编译，返回编译错误。字典里没有保存编译错误，只能这样得到，每次只有第一个。
    pub(super) async fn compile(&mut self, owner: &str, obj: &ObjRef) -> DbResult<Vec<UnitError>> {
        let what = match obj.kind {
            ObjectKind::Function => "FUNCTION",
            ObjectKind::Procedure => "PROCEDURE",
            ObjectKind::Trigger => "TRIGGER",
            ObjectKind::Package => "PACKAGE",
            ObjectKind::Type => "TYPE",
            _ => return Ok(Vec::new()),
        };
        let name = format!("{}.{}", q(owner), q(&obj.name));
        // 包和类型的头和体一起编译，不能只编译体。
        let sql = format!("ALTER {what} {name} COMPILE");
        match self.run(&sql, &mut Collect::with_limit(1)).await {
            Ok(_) => Ok(Vec::new()),
            Err(e) if e.connection_lost || denied(&e) || code(&e) == Some(-2007) => Err(e),
            Err(e) => Ok(vec![UnitError {
                body: code(&e) == Some(BODY_ERROR),
                text: e.message,
                ..Default::default()
            }]),
        }
    }

    pub(super) async fn load_sequence(
        &mut self,
        owner: &str,
        name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        Ok(self
            .rows(&format!(
                "SELECT MIN_VALUE, MAX_VALUE, INCREMENT_BY, CYCLE_FLAG, ORDER_FLAG, CACHE_SIZE, LAST_NUMBER \
                 FROM ALL_SEQUENCES WHERE SEQUENCE_OWNER = {} AND SEQUENCE_NAME = {}",
                lit(owner),
                lit(name)
            ))
            .await?
            .first()
            .map(|r| SequenceDef {
                name: name.to_string(),
                start: String::new(),
                min: text(r, 0),
                max: text(r, 1),
                increment: text(r, 2),
                cycle: yes(r, 3),
                order: yes(r, 4),
                cache: text(r, 5),
                last: text(r, 6),
                restartable: true,
                data_type: String::new(),
            }))
    }

    pub(super) async fn object_ddl(
        &mut self,
        owner: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let name = obj.name.as_str();
        match obj.kind {
            ObjectKind::Table => self.table_ddl(owner, name).await,
            ObjectKind::View => {
                if let Some(s) = self.get_ddl("VIEW", owner, name).await? {
                    return Ok(Some(terminate(&s)));
                }
                Ok(self.load_view(owner, name).await?.map(|v| {
                    let check = if v.check_option.is_empty() {
                        ""
                    } else {
                        "\nWITH CHECK OPTION"
                    };
                    format!(
                        "CREATE OR REPLACE VIEW {} ({}) AS\n{}{check};",
                        q(name),
                        v.columns,
                        v.definition
                    )
                }))
            }
            ObjectKind::MaterializedView => Ok(self
                .get_ddl("MATERIALIZED_VIEW", owner, name)
                .await?
                .map(|s| terminate(&s))),
            ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Trigger
            | ObjectKind::Package
            | ObjectKind::Type => self.source_text(obj.kind, owner, name).await,
            ObjectKind::Sequence => Ok(self.load_sequence(owner, name).await?.map(|s| {
                let cache = match s.cache.as_str() {
                    "0" => "NOCACHE".to_string(),
                    n => format!("CACHE {n}"),
                };
                format!(
                    "CREATE SEQUENCE {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {} {cache}{}{};",
                    q(name),
                    s.last,
                    s.increment,
                    s.min,
                    s.max,
                    if s.order { " ORDER" } else { "" },
                    if s.cycle { " CYCLE" } else { "" },
                )
            })),
            ObjectKind::Synonym => {
                let public = obj.args == PUBLIC_SYNONYM;
                let o = if public { PUBLIC_SYNONYM } else { owner };
                Ok(self
                    .rows(&format!(
                        "SELECT SYNONYM_NAME, TABLE_OWNER, TABLE_NAME, DB_LINK FROM ALL_SYNONYMS \
                         WHERE OWNER = {} AND SYNONYM_NAME = {}",
                        lit(o),
                        lit(name)
                    ))
                    .await?
                    .first()
                    .map(|r| {
                        let mut target = q(&text(r, 2));
                        // 指向自己模式里的对象时不带模式名，换到别的模式执行时指向那里的对象。
                        let own = !public && text(r, 3).is_empty() && text(r, 1) == owner;
                        if !own && !text(r, 1).is_empty() {
                            target = format!("{}.{target}", q(&text(r, 1)));
                        }
                        if !text(r, 3).is_empty() {
                            target = format!("{target}@{}", text(r, 3));
                        }
                        format!(
                            "CREATE OR REPLACE {}SYNONYM {} FOR {target};",
                            if public { "PUBLIC " } else { "" },
                            q(name)
                        )
                    }))
            }
            ObjectKind::Event | ObjectKind::Dictionary => Ok(None),
        }
    }

    /// 建表语句，后面跟着单独建的索引和注释。
    /// 索引和注释不在 `GET_DDL` 的结果里；没有权限用它时按数据字典拼出来。
    async fn table_ddl(&mut self, owner: &str, name: &str) -> DbResult<Option<String>> {
        let Some(def) = self.load_tables(owner, Some(name)).await?.remove(name) else {
            return Ok(None);
        };
        let scope = Scope {
            kind: K,
            database: owner,
            schema: "",
        };
        let Some(create) = self.get_ddl("TABLE", owner, name).await? else {
            return Ok(design::create_table(scope, &def).ok().map(|v| {
                v.iter()
                    .map(|s| terminate(s))
                    .collect::<Vec<_>>()
                    .join("\n")
            }));
        };
        let mut out = vec![terminate(&create)];
        for i in def.indexes.iter().filter(|i| !i.constraint) {
            let sql = match self.get_ddl("INDEX", owner, &i.name).await? {
                Some(s) => s,
                None => i.sql.clone(),
            };
            if !sql.is_empty() {
                out.push(terminate(&sql));
            }
        }
        let table = scope.name(name);
        if !def.comment.is_empty() {
            out.push(format!(
                "COMMENT ON TABLE {table} IS {};",
                lit(&def.comment)
            ));
        }
        for x in def.columns.iter().filter(|x| !x.comment.is_empty()) {
            out.push(format!(
                "COMMENT ON COLUMN {table}.{} IS {};",
                q(&x.name),
                lit(&x.comment)
            ));
        }
        Ok(Some(out.join("\n")))
    }

    pub(super) async fn load_lint(&mut self, database: &str) -> DbResult<LintInfo> {
        const RELATIONS: &str = "SELECT OWNER, OBJECT_NAME FROM ALL_OBJECTS \
             WHERE OBJECT_TYPE IN ('TABLE', 'VIEW', 'SYNONYM') AND SUBOBJECT_NAME IS NULL";
        let schema = if database.is_empty() {
            self.schema.clone()
        } else {
            database.to_string()
        };
        let limit = MAX_LINT_RELATIONS + 1;
        let pairs = |rows: Vec<Row>| -> Vec<(String, String)> {
            rows.iter().map(|r| (text(r, 0), text(r, 1))).collect()
        };
        let mut relations = pairs(self.rows(&format!("{RELATIONS} LIMIT {limit}")).await?);
        let all_scopes = relations.len() < limit;
        let mut scopes = Vec::new();
        if all_scopes {
            scopes = self.schema_names().await?;
            scopes.push(PUBLIC_SYNONYM.into());
        } else {
            relations = pairs(
                self.rows(&format!(
                    "{RELATIONS} AND OWNER IN ({}, 'PUBLIC', 'SYS') LIMIT {limit}",
                    lit(&schema)
                ))
                .await?,
            );
        }
        // 公有同义词在 ALL_OBJECTS 里不一定列出。
        relations.extend(pairs(
            self.rows("SELECT OWNER, SYNONYM_NAME FROM ALL_SYNONYMS WHERE OWNER = 'PUBLIC'")
                .await?,
        ));
        Ok(LintInfo {
            version: self.conn.version().to_string(),
            case_sensitive: self.conn.case_sensitive(),
            search: vec![schema, PUBLIC_SYNONYM.into(), "SYS".into()],
            scopes,
            all_scopes,
            relations,
        })
    }
}

const TYPES: [&str; 33] = [
    "INT",
    "BIGINT",
    "SMALLINT",
    "TINYINT",
    "DEC",
    "NUMBER",
    "NUMERIC",
    "FLOAT",
    "DOUBLE",
    "REAL",
    "BIT",
    "CHAR",
    "VARCHAR",
    "VARCHAR2",
    "NCHAR",
    "NVARCHAR2",
    "TEXT",
    "CLOB",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "DATETIME",
    "TIME WITH TIME ZONE",
    "TIMESTAMP WITH TIME ZONE",
    "TIMESTAMP WITH LOCAL TIME ZONE",
    "INTERVAL YEAR TO MONTH",
    "INTERVAL DAY TO SECOND",
    "BINARY",
    "VARBINARY",
    "BLOB",
    "IMAGE",
    "BFILE",
    "JSONB",
];

pub fn design_info() -> DesignInfo {
    DesignInfo {
        sizes: TypeSize::list(
            &[
                ("varchar", 255, None),
                ("varchar2", 255, None),
                ("nvarchar2", 255, None),
                ("char", 1, None),
                ("nchar", 1, None),
                ("binary", 1, None),
                ("varbinary", 255, None),
                ("dec", 10, Some(2)),
                ("number", 10, Some(2)),
                ("numeric", 10, Some(2)),
            ],
            &TYPES,
        ),
        types: TYPES.map(String::from).to_vec(),
        index_kinds: vec!["BITMAP".into(), "CLUSTER".into()],
        fk_rules: FK_RULES
            .iter()
            .filter(|r| **r != "RESTRICT")
            .map(|r| r.to_string())
            .collect(),
        virtual_only: true,
        identity_options: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for n in [
            "MTAB$_MV",
            "BM$_33555549",
            "BM$_TRG_33555549",
            "REF_CON_TRIG134218812",
            "SREF_CON_TRIG134218834_BS",
            "SREF_CON_TAB134218834_LEVEL",
        ] {
            assert!(hidden(n), "{n}");
        }
        for n in ["REF_CON_TRIG", "REF_CON_TRIGGER1", "T", "SREF_CON_TABLE"] {
            assert!(!hidden(n), "{n}");
        }
        assert!(numbered("INDEX33555555_33555553", "INDEX"));
        assert!(!numbered("INDEX_1", "INDEX") && !numbered("INDEX1A", "INDEX"));
    }

    #[test]
    fn types() {
        let t = |name: &str, rest: [&str; 4]| {
            let mut r: Row = vec![Some(name.into())];
            r.extend(
                rest.iter()
                    .map(|s| Some(s.to_string()).filter(|s| !s.is_empty())),
            );
            type_text(&r, 0)
        };
        for (name, rest, want) in [
            ("VARCHAR", ["80", "20", "", "7"], "VARCHAR(20 CHAR)"),
            ("VARCHAR", ["10", "10", "", "0"], "VARCHAR(10)"),
            ("CHAR", ["10", "10", "", "8"], "CHAR(10 CHAR)"),
            ("NVARCHAR2", ["28", "0", "", "7"], "NVARCHAR2(7)"),
            ("DEC", ["22", "0", "10", "2"], "DEC(10,2)"),
            ("NUMBER", ["22", "0", "", ""], "NUMBER"),
            ("NUMBER", ["22", "0", "38", "0"], "NUMBER(38)"),
            ("TIMESTAMP", ["8", "0", "", "3"], "TIMESTAMP(3)"),
            (
                "DATETIME WITH TIME ZONE",
                ["10", "0", "", "6"],
                "DATETIME(6) WITH TIME ZONE",
            ),
            (
                "TIMESTAMP WITH LOCAL TIME ZONE",
                ["8", "0", "", "4102"],
                "TIMESTAMP(6) WITH LOCAL TIME ZONE",
            ),
            (
                "INTERVAL DAY TO SECOND",
                ["24", "0", "3", "2"],
                "INTERVAL DAY(3) TO SECOND(2)",
            ),
            (
                "INTERVAL YEAR TO MONTH",
                ["12", "0", "4", "6"],
                "INTERVAL YEAR(4) TO MONTH",
            ),
            (
                "INTERVAL SECOND",
                ["24", "0", "5", "3"],
                "INTERVAL SECOND(5, 3)",
            ),
            ("VARBINARY", ["20", "0", "", "0"], "VARBINARY(20)"),
            ("BLOB", ["2147483647", "0", "", "16384"], "JSONB"),
            ("INT", ["4", "0", "", "0"], "INT"),
        ] {
            assert_eq!(t(name, rest), want);
        }
    }

    #[test]
    fn index_columns() {
        let (p, global) = index_parts(
            "CREATE OR REPLACE  INDEX \"T1\".\"IX9\" ON \"T1\".\"F1\"(H,UPPER(B) DESC,\"J k\" ASC, NVL(A, 'a,)')) GLOBAL STORAGE(ON \"MAIN\") ;",
        )
        .unwrap();
        assert!(global);
        let got: Vec<(&str, &str, bool)> = p
            .iter()
            .map(|p| (p.column.as_str(), p.expr.as_str(), p.desc))
            .collect();
        assert_eq!(
            got,
            [
                ("H", "", false),
                ("", "UPPER(B)", true),
                ("J k", "", false),
                ("", "NVL(A, 'a,)')", false)
            ]
        );
    }

    #[test]
    fn partitions() {
        let sql = "CREATE TABLE \"T1\".\"PT\"\n(\n\"ID\" INT NOT NULL,\nCONSTRAINT \"PTK\" NOT CLUSTER PRIMARY KEY(\"ID\"))\n\
                   PARTITION BY RANGE(\"D\")\n(\nPARTITION  \"P1\"  VALUES LESS THAN(DATE'2020-01-01') STORAGE(ON \"MAIN\", CLUSTERBTR) ,\n\
                   PARTITION  \"P2\"  VALUES LESS THAN(MAXVALUE) STORAGE(ON \"MAIN\", CLUSTERBTR) \n) STORAGE(ON \"MAIN\", CLUSTERBTR) ;";
        assert_eq!(
            partition_clause(sql),
            "RANGE(\"D\")\n(\nPARTITION  \"P1\"  VALUES LESS THAN(DATE'2020-01-01') ,\n\
             PARTITION  \"P2\"  VALUES LESS THAN(MAXVALUE)\n)"
        );
        assert_eq!(partition_clause("CREATE TABLE T(A INT) STORAGE(ON M);"), "");
    }

    #[test]
    fn foreign_key_actions() {
        let a = fk_actions(
            "CREATE TABLE \"Q\".\"A\"(\"ID\" INT, CONSTRAINT \"F1\" FOREIGN KEY(\"A\", \"B\") REFERENCES \"Q\".\"P\"(\"X\", \"Y\") \
             ON DELETE SET NULL  ON UPDATE CASCADE  WITH INDEX , CONSTRAINT \"C1\" CHECK(A > 0), \
             FOREIGN KEY(\"P\") REFERENCES \"Q\".\"A\"(\"ID\"))",
        );
        assert_eq!(a["F1"], ("CASCADE".to_string(), "SET NULL".to_string()));
        assert_eq!(a["(P)"], (String::new(), String::new()));
    }
}
