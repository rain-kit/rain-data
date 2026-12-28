//! SQL Server 的序列、同义词、触发器语句，以及编辑器里过程、函数、触发器、类型的定义：
//! 找出种类和名称，保存前改写开头的 CREATE、ALTER 和名称。

use super::ddl::Scope;
use super::tsql::{Token, Tokens};
use crate::core::db::{DbKind, ObjectKind};
use crate::core::schema::SequenceDef;

const K: DbKind = DbKind::Mssql;

/// 可以带正负号的整数，去掉正号；其他写法返回 None。
fn integer(s: &str) -> Option<&str> {
    let t = s.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    let digits = t.strip_prefix('-').unwrap_or(t);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(t)
}

/// 一个数值选项，为空时写 none。
fn option(word: &str, value: &str, none: &str) -> Option<String> {
    if value.trim().is_empty() {
        return Some(none.to_string());
    }
    Some(format!("{word} {}", integer(value)?))
}

/// 缓存：0 是不缓存，为空时由服务器决定大小。
fn cache(value: &str) -> Option<String> {
    match value.trim() {
        "0" => Some("NO CACHE".into()),
        "" => Some("CACHE".into()),
        v => Some(format!("CACHE {}", integer(v)?)),
    }
}

/// 序列的类型：整数、没有小数的 decimal，或它们的别名类型（可以带模式名和方括号）。
fn sequence_type(ty: &str) -> bool {
    ty.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '(' | ')' | '.' | ',' | ' ' | '[' | ']'))
}

/// 新建序列；数值不是整数或类型不对时返回 None。
pub fn create_sequence(scope: Scope, d: &SequenceDef) -> Option<String> {
    let ty = d.data_type.trim();
    if !sequence_type(ty) {
        return None;
    }
    let mut parts = vec![
        if ty.is_empty() {
            String::new()
        } else {
            format!("AS {ty}")
        },
        option("START WITH", &d.start, "")?,
        option("INCREMENT BY", &d.increment, "")?,
        option("MINVALUE", &d.min, "")?,
        option("MAXVALUE", &d.max, "")?,
        if d.cycle { "CYCLE" } else { "" }.to_string(),
        if d.cache.trim().is_empty() {
            String::new()
        } else {
            cache(&d.cache)?
        },
    ];
    parts.retain(|p| !p.is_empty());
    let mut sql = format!("CREATE SEQUENCE {}", scope.name(d.name.trim()));
    for p in parts {
        sql.push(' ');
        sql.push_str(&p);
    }
    Some(sql)
}

/// 把序列 old 改成 new，没有修改时为空；数值不是整数时返回 None。类型不能修改。
pub fn alter_sequence(scope: Scope, old: &SequenceDef, new: &SequenceDef) -> Option<Vec<String>> {
    let changed = |a: &str, b: &str| a.trim() != b.trim();
    let mut parts = Vec::new();
    if !new.start.trim().is_empty() {
        parts.push(format!("RESTART WITH {}", integer(&new.start)?));
    }
    if changed(&old.increment, &new.increment) {
        parts.push(option("INCREMENT BY", &new.increment, "INCREMENT BY 1")?);
    }
    if changed(&old.min, &new.min) {
        parts.push(option("MINVALUE", &new.min, "NO MINVALUE")?);
    }
    if changed(&old.max, &new.max) {
        parts.push(option("MAXVALUE", &new.max, "NO MAXVALUE")?);
    }
    if old.cycle != new.cycle {
        parts.push(if new.cycle { "CYCLE" } else { "NO CYCLE" }.into());
    }
    if changed(&old.cache, &new.cache) {
        parts.push(cache(&new.cache)?);
    }
    Some(if parts.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "ALTER SEQUENCE {} {}",
            scope.name(&old.name),
            parts.join(" ")
        )]
    })
}

/// 按点拆开的名称，可以带方括号或双引号；写法不对时返回 None。
fn name_parts(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut tokens = Tokens::new(s);
    loop {
        out.push(tokens.next()?.ident()?);
        match tokens.next() {
            None => return Some(out),
            Some(t) if t.punct('.') => {}
            Some(_) => return None,
        }
    }
}

/// 新建同义词。location 是目标所在的 `数据库` 或 `服务器.数据库`，为空时在当前数据库；
/// owner 是目标的模式，为空时用当前模式。location 的写法不对时返回 None。
pub fn create_synonym(
    scope: Scope,
    name: &str,
    owner: &str,
    target: &str,
    location: &str,
) -> Option<String> {
    let mut parts = if location.trim().is_empty() {
        Vec::new()
    } else {
        name_parts(location).filter(|p| p.len() <= 2)?
    };
    let owner = owner.trim();
    parts.push(
        if owner.is_empty() {
            scope.schema
        } else {
            owner
        }
        .to_string(),
    );
    parts.push(target.to_string());
    let target: Vec<String> = parts
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| K.quote_ident(p))
        .collect();
    Some(format!(
        "CREATE SYNONYM {} FOR {}",
        scope.name(name),
        target.join(".")
    ))
}

/// 启用或停用表（视图）上的触发器。
pub fn set_trigger(scope: Scope, table: &str, name: &str, enable: bool) -> String {
    format!(
        "{} TRIGGER {} ON {}",
        if enable { "ENABLE" } else { "DISABLE" },
        scope.name(name),
        scope.name(table)
    )
}

/// 新建触发器、类型时编辑器里的模板；过程和函数的见 [`super::routine::template`]。
pub fn template(scope: Scope, kind: ObjectKind, table: &str) -> Option<String> {
    match kind {
        ObjectKind::Trigger => {
            let on = scope.name(if table.is_empty() {
                "table_name"
            } else {
                table
            });
            Some(format!(
                "CREATE TRIGGER {}\nON {on}\nAFTER INSERT, UPDATE\nAS\nBEGIN\n  SET NOCOUNT ON;\n  \
                 -- inserted 是新的行，deleted 是原来的行\n  SELECT COUNT(*) FROM inserted;\nEND",
                scope.name("new_trigger")
            ))
        }
        ObjectKind::Type => Some(format!(
            "CREATE TYPE {} AS TABLE (\n  [id] int NOT NULL PRIMARY KEY,\n  [name] nvarchar(100) NULL\n)",
            scope.name("new_type")
        )),
        _ => super::routine::template(scope, kind),
    }
}

/// 编辑器里的一个定义，位置是字节偏移。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub kind: ObjectKind,
    /// 没有写模式名时为空。
    pub schema: String,
    pub name: String,
    /// 触发器所在的表。
    pub table: String,
    /// CREATE、ALTER 或 CREATE OR ALTER。
    verb: (usize, usize),
    /// 名称，含模式名。
    at: (usize, usize),
}

/// 从 tokens 里读出 `[模式.]名称`：模式（没有时为空）、名称、起止位置，和名称后面的记号。
#[allow(clippy::type_complexity)]
fn name<'a>(
    tokens: &mut impl Iterator<Item = Token<'a>>,
) -> Option<(String, String, (usize, usize), Option<Token<'a>>)> {
    let first = tokens.next()?;
    let mut parts = vec![first.ident()?];
    let mut end = first.end;
    let next = loop {
        match tokens.next() {
            Some(t) if t.punct('.') => {
                let t = tokens.next()?;
                parts.push(t.ident()?);
                end = t.end;
            }
            t => break t,
        }
    };
    let name = parts.pop()?;
    // 创建时名称不能带数据库名。
    (parts.len() <= 1).then(|| {
        (
            parts.pop().unwrap_or_default(),
            name,
            (first.start, end),
            next,
        )
    })
}

/// 解析一个批次：不是过程、函数、触发器、视图或类型的定义时返回 None。数据库和服务器上的 DDL 触发器不支持。
pub fn parse_module(sql: &str) -> Option<Module> {
    let mut tokens = Tokens::new(sql);
    let first = tokens.next()?;
    let mut verb = (first.start, first.end);
    let mut t = tokens.next()?;
    if first.is("CREATE") {
        if t.is("OR") {
            let alter = tokens.next().filter(|t| t.is("ALTER"))?;
            verb.1 = alter.end;
            t = tokens.next()?;
        }
    } else if !first.is("ALTER") {
        return None;
    }
    let kind = if t.is("PROC") || t.is("PROCEDURE") {
        ObjectKind::Procedure
    } else if t.is("FUNCTION") {
        ObjectKind::Function
    } else if t.is("TRIGGER") {
        ObjectKind::Trigger
    } else if t.is("VIEW") {
        ObjectKind::View
    } else if t.is("TYPE") {
        ObjectKind::Type
    } else {
        return None;
    };
    let (schema, name_, at, next) = name(&mut tokens)?;
    let table = if kind == ObjectKind::Trigger {
        next.filter(|t| t.is("ON"))?;
        let (_, table, at, next) = name(&mut tokens)?;
        // 不带引号的 ON DATABASE、ON ALL SERVER。
        let on = &sql[at.0..at.1];
        if on.eq_ignore_ascii_case("DATABASE")
            || (on.eq_ignore_ascii_case("ALL") && next.is_some_and(|t| t.is("SERVER")))
        {
            return None;
        }
        table
    } else {
        String::new()
    };
    Some(Module {
        kind,
        schema,
        name: name_,
        table,
        verb,
        at,
    })
}

/// 改写后的语句，出错位置可以换算回原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    pub sql: String,
    /// 原文里替换的范围和新内容的长度，按位置排好。
    edits: Vec<(usize, usize, usize)>,
}

impl Rewritten {
    /// 改写后的字节偏移对应原文里的哪里；落在替换的内容里时指向它的开头。
    pub fn original(&self, at: usize) -> usize {
        let mut shift = 0isize;
        for &(start, end, len) in &self.edits {
            let new_start = start.saturating_add_signed(shift);
            if at < new_start {
                break;
            }
            if at < new_start + len {
                return start;
            }
            shift += len as isize - (end - start) as isize;
        }
        at.saturating_add_signed(-shift)
    }
}

impl Module {
    /// 换成 CREATE 或 ALTER，名称换成 name（已加引号）。
    pub fn rewrite(&self, sql: &str, verb: &str, name: &str) -> Rewritten {
        Rewritten {
            sql: format!(
                "{}{verb}{}{name}{}",
                &sql[..self.verb.0],
                &sql[self.verb.1..self.at.0],
                &sql[self.at.1..]
            ),
            edits: vec![
                (self.verb.0, self.verb.1, verb.len()),
                (self.at.0, self.at.1, name.len()),
            ],
        }
    }
}

/// 数据库里保存的原文换成现在的名称：对象改名后原文里还是旧名称，原文里也可能没有写模式名。
pub fn stored_definition(scope: Scope, name: &str, sql: &str) -> String {
    match parse_module(sql) {
        Some(m) if m.name != name || m.schema != scope.schema => {
            m.rewrite(sql, "CREATE", &scope.name(name)).sql
        }
        _ => sql.to_string(),
    }
}

/// 函数的种类，不同种类之间不能用 ALTER 修改。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Returns {
    Scalar,
    /// 只有一条查询的表值函数。
    Table,
    /// 返回表变量的表值函数。
    Variable,
}

fn returns(sql: &str) -> Option<Returns> {
    let mut tokens = Tokens::new(sql);
    tokens.find(|t| t.is("RETURNS"))?;
    let t = tokens.next()?;
    Some(if t.is("TABLE") {
        Returns::Table
    } else if t.text.starts_with('@') {
        Returns::Variable
    } else {
        Returns::Scalar
    })
}

/// 把目标里的 old 改成 new 的 ALTER 语句，保留权限；不能这样改时返回 None。name 是目标的完整名称。
pub fn alter_module(old: &str, new: &str, name: &str) -> Option<String> {
    let (a, b) = (parse_module(old)?, parse_module(new)?);
    let same = a.kind == b.kind
        && a.kind != ObjectKind::Type
        && a.table.eq_ignore_ascii_case(&b.table)
        && (a.kind != ObjectKind::Function || returns(old) == returns(new));
    same.then(|| b.rewrite(new, "ALTER", name).sql)
}

/// 查询主键列的语句，按键里的顺序；没有主键时没有结果。
pub fn primary_key_sql(scope: Scope, table: &str) -> String {
    format!(
        "SELECT c.name FROM sys.indexes i \
         JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id \
         JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
         WHERE i.object_id = OBJECT_ID({}) AND i.is_primary_key = 1 ORDER BY k.key_ordinal",
        super::dml::text_literal(K, &scope.name(table), false)
    )
}

/// 能用 TRY_CONVERT 检查文本的系统类型。别名类型（带模式名）和其他类型返回 None。
fn checked_type(ty: &str) -> Option<&str> {
    let ty = ty.trim();
    let base = ty.split('(').next().unwrap_or(ty).trim();
    [
        "bit",
        "tinyint",
        "smallint",
        "int",
        "bigint",
        "decimal",
        "numeric",
        "money",
        "smallmoney",
        "float",
        "real",
        "date",
        "datetime",
        "datetime2",
        "smalldatetime",
        "time",
        "datetimeoffset",
        "uniqueidentifier",
        "xml",
    ]
    .iter()
    .any(|t| base.eq_ignore_ascii_case(t))
    .then_some(ty)
}

/// 找出不能转换成列类型的行。类型转换出错会回滚整个事务，保存点也撤销不了，所以要在写入前先查出来。
/// 返回的每行是出错的行和列的下标。没有要检查的列时返回 None。
pub fn conversion_check(types: &[String], rows: &[&Vec<Option<String>>]) -> Option<String> {
    let columns: Vec<(usize, &str)> = types
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, checked_type(t)?)))
        .collect();
    if columns.is_empty() || rows.is_empty() {
        return None;
    }
    let cases: Vec<String> = columns
        .iter()
        .map(|(i, ty)| {
            format!("WHEN r.c{i} IS NOT NULL AND TRY_CONVERT({ty}, r.c{i}) IS NULL THEN {i}")
        })
        .collect();
    let values: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(n, row)| {
            let cells: Vec<String> = columns
                .iter()
                .map(|(i, _)| match row.get(*i).and_then(Option::as_ref) {
                    Some(v) => super::dml::text_literal(K, v, false),
                    // 整列都是 NULL 时服务器推断不出类型。
                    None => "CAST(NULL AS nvarchar(max))".into(),
                })
                .collect();
            format!("({n}, {})", cells.join(", "))
        })
        .collect();
    let names: Vec<String> = columns.iter().map(|(i, _)| format!("c{i}")).collect();
    Some(format!(
        "SELECT x.n, x.c FROM (SELECT r.n, CASE {} END AS c FROM (VALUES {}) r(n, {})) x WHERE x.c IS NOT NULL",
        cases.join(" "),
        values.join(", "),
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Scope = Scope {
        kind: K,
        database: "db",
        schema: "dbo",
    };

    #[test]
    fn sequences() {
        let d = SequenceDef {
            name: "s".into(),
            data_type: "decimal(18, 0)".into(),
            start: "1".into(),
            increment: "+2".into(),
            max: "99".into(),
            cache: "0".into(),
            cycle: true,
            ..Default::default()
        };
        assert_eq!(
            create_sequence(S, &d).unwrap(),
            "CREATE SEQUENCE [dbo].[s] AS decimal(18, 0) START WITH 1 INCREMENT BY 2 MAXVALUE 99 CYCLE NO CACHE"
        );
        let bad = SequenceDef {
            data_type: "int; DROP TABLE t".into(),
            ..d.clone()
        };
        assert!(create_sequence(S, &bad).is_none());
        let new = SequenceDef {
            start: "5".into(),
            increment: "2".into(),
            max: String::new(),
            cache: String::new(),
            cycle: false,
            ..d.clone()
        };
        let old = SequenceDef {
            start: String::new(),
            increment: "2".into(),
            ..d
        };
        assert_eq!(
            alter_sequence(S, &old, &new).unwrap(),
            ["ALTER SEQUENCE [dbo].[s] RESTART WITH 5 NO MAXVALUE NO CYCLE CACHE"]
        );
        assert!(alter_sequence(S, &old, &old).unwrap().is_empty());
    }

    #[test]
    fn synonyms() {
        let c = |owner, link| create_synonym(S, "a", owner, "t", link);
        assert_eq!(c("", "").unwrap(), "CREATE SYNONYM [dbo].[a] FOR [dbo].[t]");
        assert_eq!(
            c("x", "[my srv].db2").unwrap(),
            "CREATE SYNONYM [dbo].[a] FOR [my srv].[db2].[x].[t]"
        );
        assert!(c("", "a.b.c").is_none());
        assert!(c("", "a; DROP TABLE t").is_none());
    }

    #[test]
    fn modules() {
        let sql = "-- 说明\nCREATE OR ALTER PROC [p]]1]\n@a int AS SELECT @a";
        let m = parse_module(sql).unwrap();
        assert_eq!((m.kind, m.name.as_str()), (ObjectKind::Procedure, "p]1"));
        let r = m.rewrite(sql, "ALTER", "[dbo].[p]]1]");
        assert_eq!(
            r.sql,
            "-- 说明\nALTER PROC [dbo].[p]]1]\n@a int AS SELECT @a"
        );
        // 替换内容后面的位置换算回原文。
        let (new, old) = (r.sql.find("SELECT").unwrap(), sql.find("SELECT").unwrap());
        assert_eq!(r.original(new), old);
        assert_eq!(r.original(3), 3);
        assert_eq!(
            r.original(r.sql.find("[dbo]").unwrap() + 2),
            sql.find("[p]").unwrap()
        );

        let m =
            parse_module("create trigger dbo.tr on [dbo].[t] after insert as select 1").unwrap();
        assert_eq!(
            (m.schema.as_str(), m.name.as_str(), m.table.as_str()),
            ("dbo", "tr", "t")
        );
        assert_eq!(
            parse_module("CREATE TYPE t FROM int").unwrap().kind,
            ObjectKind::Type
        );
        for sql in [
            "CREATE TRIGGER tr ON DATABASE FOR CREATE_TABLE AS SELECT 1",
            "CREATE TRIGGER tr ON ALL SERVER FOR LOGON AS SELECT 1",
            "CREATE TABLE t (a int)",
            "CREATE PROC db.dbo.p AS SELECT 1",
            "SELECT 1",
        ] {
            assert!(parse_module(sql).is_none(), "{sql}");
        }
        for kind in [ObjectKind::Trigger, ObjectKind::Type, ObjectKind::Function] {
            let sql = template(S, kind, "t").unwrap();
            assert_eq!(parse_module(&sql).unwrap().kind, kind);
        }
    }

    #[test]
    fn definitions() {
        let d = |sql: &str| stored_definition(S, "p", sql);
        assert_eq!(
            d("CREATE PROC old AS SELECT 1"),
            "CREATE PROC [dbo].[p] AS SELECT 1"
        );
        assert_eq!(
            d("CREATE VIEW dbo.p AS SELECT 1 a"),
            "CREATE VIEW dbo.p AS SELECT 1 a"
        );
        let scalar = "CREATE FUNCTION f () RETURNS int AS BEGIN RETURN 1 END";
        let table = "CREATE FUNCTION f () RETURNS TABLE AS RETURN SELECT 1 a";
        assert_eq!(
            alter_module(scalar, &scalar.replace("1 END", "2 END"), "[x].[f]").unwrap(),
            "ALTER FUNCTION [x].[f] () RETURNS int AS BEGIN RETURN 2 END"
        );
        assert!(alter_module(scalar, table, "[x].[f]").is_none());
        assert!(alter_module("CREATE TYPE t FROM int", "CREATE TYPE t FROM bigint", "t").is_none());
    }

    #[test]
    fn conversions() {
        let types = vec!["int".to_string(), "nvarchar(10)".into(), "date".into()];
        let (a, b) = (
            vec![Some("x".to_string()), Some("y".into()), None],
            vec![None, None, Some("2024-01-01".into())],
        );
        assert_eq!(
            conversion_check(&types, &[&a, &b]).unwrap(),
            "SELECT x.n, x.c FROM (SELECT r.n, CASE \
             WHEN r.c0 IS NOT NULL AND TRY_CONVERT(int, r.c0) IS NULL THEN 0 \
             WHEN r.c2 IS NOT NULL AND TRY_CONVERT(date, r.c2) IS NULL THEN 2 END AS c \
             FROM (VALUES (0, N'x', CAST(NULL AS nvarchar(max))), (1, CAST(NULL AS nvarchar(max)), N'2024-01-01')) \
             r(n, c0, c2)) x WHERE x.c IS NOT NULL"
        );
        assert!(conversion_check(&types[1..2], &[&a]).is_none());
        assert!(conversion_check(&["[dbo].[code]".into()], &[&a]).is_none());
    }
}
