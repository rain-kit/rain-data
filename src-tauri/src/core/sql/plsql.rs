//! Oracle 和达梦的例程、包、类型和触发器：识别源码里的 CREATE 语句，换算编译错误的位置，生成新建模板和调用用的匿名块；
//! 以及序列和同义词的语句。

use super::ddl::Scope;
use super::lexer::{Lexer, Tok};
use super::split::{Stmt, split};
use crate::core::db::{DbKind, ObjectKind, PUBLIC_SYNONYM, dameng};
use crate::core::schema::{ParamShape, RoutineMember, RoutineParam, SequenceDef, UnitError};

/// 源码里的一条 CREATE 语句。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub kind: ObjectKind,
    /// 包体或类型体。
    pub body: bool,
    /// 名称前面写的模式名，没写时为空。
    pub owner: String,
    pub name: String,
    /// 类型关键字的位置（字节）：数据库从这里开始保存源码，编译错误的行号也从这里算。
    pub head: usize,
}

/// 从 `at` 起的一个名称：返回结束位置和名称，没加引号的转成大写。
fn ident_at(sql: &str, at: usize) -> Option<(usize, String)> {
    let start = at + (sql[at..].len() - sql[at..].trim_start().len());
    let rest = &sql[start..];
    if let Some(q) = rest.strip_prefix('"') {
        let end = q.find('"')?;
        return Some((start + end + 2, q[..end].to_string()));
    }
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
        .unwrap_or(rest.len());
    (end > 0).then(|| (start + end, rest[..end].to_uppercase()))
}

/// 识别 `CREATE [OR REPLACE] [EDITIONABLE | NONEDITIONABLE] 类型 [BODY] [IF NOT EXISTS] [模式.]名称`。
pub fn parse_unit(sql: &str) -> Option<Unit> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let (head, kind) = loop {
        let (start, _, t) = lx.next()?;
        let kind = match t.ident()?.to_ascii_uppercase().as_str() {
            "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE" => continue,
            "FUNCTION" => ObjectKind::Function,
            "PROCEDURE" => ObjectKind::Procedure,
            "PACKAGE" => ObjectKind::Package,
            // CLASS 是达梦的写法，和 TYPE ... AS OBJECT 是同一种对象。
            "TYPE" | "CLASS" => ObjectKind::Type,
            "TRIGGER" => ObjectKind::Trigger,
            _ => return None,
        };
        break (start, kind);
    };
    let mut body = false;
    if matches!(kind, ObjectKind::Package | ObjectKind::Type) {
        let save = lx.i;
        body = lx.next()?.2.is("BODY");
        if !body {
            lx.i = save;
        }
    }
    lx.if_not_exists()?;
    // 名称前可能有注释，跳到下一个记号再取。
    let (start, _, _) = lx.next()?;
    let (mut end, mut name) = ident_at(sql, start)?;
    let mut owner = String::new();
    if let Some(rest) = sql[end..].trim_start().strip_prefix('.') {
        owner = name;
        (end, name) = ident_at(sql, sql.len() - rest.len())?;
    }
    debug_assert!(end <= sql.len());
    Some(Unit {
        kind,
        body,
        owner,
        name,
        head,
    })
}

/// 触发器的编译错误从主体（`DECLARE`、`BEGIN`、`COMPOUND TRIGGER`、`CALL`）开始算行号。
fn trigger_body(sql: &str, head: usize) -> usize {
    let mut lx = Lexer::new(sql);
    lx.i = head;
    let mut depth = 0i32;
    while let Some((start, _, t)) = lx.next() {
        match &t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Word(_)
                if depth == 0
                    && ["DECLARE", "BEGIN", "COMPOUND", "CALL"]
                        .iter()
                        .any(|k| t.is(k)) =>
            {
                return start;
            }
            _ => {}
        }
    }
    head
}

/// 编译错误在语句里的位置（字节）。
pub fn error_offset(sql: &str, unit: &Unit, e: &UnitError) -> Option<usize> {
    // 达梦的位置在说明里，从 CREATE 所在的行算起。
    if e.line == 0 {
        let n = dameng::position(&e.text, sql)?;
        return sql.char_indices().nth(n).map(|(i, _)| i);
    }
    let base = if unit.kind == ObjectKind::Trigger {
        trigger_body(sql, unit.head)
    } else {
        unit.head
    };
    let mut at = base;
    for _ in 1..e.line {
        at += sql[at..].find('\n')? + 1;
    }
    let line = sql[at..].split('\n').next()?;
    let col = e.column.saturating_sub(1).min(line.len());
    (0..=col)
        .rev()
        .find(|&i| line.is_char_boundary(i))
        .map(|i| at + i)
}

/// 编辑器里的语句，每条都要是同一个对象的 CREATE 语句（包和类型可以有头和体两条），否则返回 None。
pub fn units(src: &str) -> Option<Vec<(Stmt, Unit)>> {
    let mut out: Vec<(Stmt, Unit)> = Vec::new();
    for st in split(src, DbKind::Oracle) {
        let u = parse_unit(st.text(src))?;
        if let Some((_, first)) = out.first()
            && (first.kind != u.kind || first.name != u.name)
        {
            return None;
        }
        if out.iter().any(|(_, x)| x.body == u.body) {
            return None;
        }
        out.push((st, u));
    }
    (!out.is_empty()).then_some(out)
}

/// 两段源码只差结尾的分号、`/` 和空白时算没有修改。
pub fn same_source(a: &str, b: &str) -> bool {
    let trim = |s: &str| {
        s.trim()
            .trim_end_matches(|c: char| c == ';' || c == '/' || c.is_whitespace())
            .replace("\r\n", "\n")
    };
    trim(a) == trim(b)
}

/// 新建时编辑器里的模板，table 是触发器建在哪张表上。
pub fn template(scope: Scope, kind: ObjectKind, table: &str) -> Option<String> {
    let q = |s: &str| scope.name(s);
    Some(match kind {
        ObjectKind::Function => format!(
            "CREATE OR REPLACE FUNCTION {}(p1 IN NUMBER)\nRETURN NUMBER\nIS\nBEGIN\n  RETURN p1;\nEND;\n/\n",
            q("NEW_FUNCTION")
        ),
        ObjectKind::Procedure => format!(
            "CREATE OR REPLACE PROCEDURE {}(p1 IN NUMBER)\nIS\nBEGIN\n  DBMS_OUTPUT.PUT_LINE('p1 = ' || p1);\nEND;\n/\n",
            q("NEW_PROCEDURE")
        ),
        ObjectKind::Package => {
            let n = q("NEW_PACKAGE");
            format!(
                "CREATE OR REPLACE PACKAGE {n}\nAS\n  FUNCTION f1(p1 IN NUMBER) RETURN NUMBER;\nEND;\n/\n\n\
                 CREATE OR REPLACE PACKAGE BODY {n}\nAS\n  FUNCTION f1(p1 IN NUMBER) RETURN NUMBER\n  IS\n  BEGIN\n    \
                 RETURN p1;\n  END;\nEND;\n/\n"
            )
        }
        ObjectKind::Type => {
            let n = q("NEW_TYPE");
            format!(
                "CREATE OR REPLACE TYPE {n} AS OBJECT (\n  id NUMBER,\n  MEMBER FUNCTION label RETURN VARCHAR2\n);\n/\n\n\
                 CREATE OR REPLACE TYPE BODY {n}\nAS\n  MEMBER FUNCTION label RETURN VARCHAR2\n  IS\n  BEGIN\n    \
                 RETURN TO_CHAR(id);\n  END;\nEND;\n/\n"
            )
        }
        ObjectKind::Trigger => format!(
            "CREATE OR REPLACE TRIGGER {}\nBEFORE INSERT ON {}\nFOR EACH ROW\nBEGIN\n  NULL;\nEND;\n/\n",
            q("NEW_TRIGGER"),
            if table.is_empty() {
                "table_name".to_string()
            } else {
                q(table)
            }
        ),
        _ => return None,
    })
}

/// 声明变量用的类型：补上长度和不限精度的写法。
fn declared(ty: &str) -> String {
    match ty {
        "VARCHAR2" | "CHAR" | "LONG" => "VARCHAR2(32767)",
        "NVARCHAR2" | "NCHAR" => "NVARCHAR2(16383)",
        "RAW" | "LONG RAW" => "RAW(32767)",
        "TIMESTAMP" => "TIMESTAMP_UNCONSTRAINED",
        "TIMESTAMP WITH TIME ZONE" => "TIMESTAMP_TZ_UNCONSTRAINED",
        "TIMESTAMP WITH LOCAL TIME ZONE" => "TIMESTAMP_LTZ_UNCONSTRAINED",
        "INTERVAL YEAR TO MONTH" => "YMINTERVAL_UNCONSTRAINED",
        "INTERVAL DAY TO SECOND" => "DSINTERVAL_UNCONSTRAINED",
        _ => ty,
    }
    .to_string()
}

/// 要调用的例程。
#[derive(Debug, Clone, Copy)]
pub struct Callee<'a> {
    /// 所在的包，独立的例程为空。
    pub package: &'a str,
    pub name: &'a str,
    pub pipelined: bool,
}

/// 调用例程的语句。values 和 params 一一对应，是各参数的 PL/SQL 表达式，空的表示 NULL；有默认值的参数留空时不传。
///
/// 每个参数声明一个变量再按名称传递，同名的重载才能按类型选对。返回值和 OUT 参数作为一行查询结果返回，
/// 游标和集合各返回一个结果集。逐行返回结果的函数直接查询。
pub fn call(scope: Scope, f: Callee, params: &[RoutineParam], values: &[String]) -> String {
    let q = |s: &str| DbKind::Oracle.quote_ident(s);
    let mut target = q(scope.database);
    for part in [f.package, f.name].iter().filter(|p| !p.is_empty()) {
        target.push('.');
        target.push_str(&q(part));
    }
    let value = |i: usize| values.get(i).map_or("", |v| v.trim());
    let list = |args: &[String]| {
        if args.is_empty() {
            String::new()
        } else {
            format!("({})", args.join(", "))
        }
    };
    if f.pipelined {
        let args: Vec<String> = params
            .iter()
            .enumerate()
            .filter(|(i, p)| p.mode != "RETURN" && !(p.has_default && value(*i).is_empty()))
            .map(|(i, p)| {
                let v = value(i);
                format!(
                    "{} => {}",
                    q(&p.name),
                    if v.is_empty() { "NULL" } else { v }
                )
            })
            .collect();
        return format!("SELECT * FROM TABLE({target}{});", list(&args));
    }
    if scope.kind == DbKind::Dameng {
        return dm_call(&target, params, &|i| value(i).to_string());
    }

    let (mut vars, mut after, mut columns, mut sets) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut args = Vec::new();
    let mut assign = "";
    for (i, p) in params.iter().enumerate() {
        let ret = p.mode == "RETURN";
        let v = value(i);
        if !ret && p.has_default && v.is_empty() {
            continue;
        }
        let var = if ret {
            assign = "rd_return := ";
            "rd_return".to_string()
        } else {
            format!("rd_{}", args.len() + 1)
        };
        let input = matches!(p.mode.as_str(), "" | "IN" | "INOUT");
        let init = if input && !v.is_empty() {
            format!(" := {v}")
        } else {
            String::new()
        };
        vars.push(format!("  {var} {}{init};", declared(&p.data_type)));
        if !ret {
            args.push(format!("{} => {var}", q(&p.name)));
        }
        if matches!(p.mode.as_str(), "" | "IN") {
            continue;
        }
        let label = if ret { q("RETURN") } else { q(&p.name) };
        // 超过 4000 字节的文本不能从 PL/SQL 直接传给查询，先放进大对象。
        let mut copy = |ty: &str, expr: String| {
            vars.push(format!("  {var}_v {ty};"));
            after.push(format!("  {var}_v := {expr};"));
            columns.push(format!("{var}_v AS {label}"));
        };
        match p.shape {
            ParamShape::Scalar => match p.data_type.as_str() {
                "VARCHAR2" | "LONG" => copy("CLOB", var.clone()),
                // 变量比参数长，返回的值会用空格补满。
                "CHAR" => copy("CLOB", format!("RTRIM({var})")),
                "NVARCHAR2" => copy("NCLOB", var.clone()),
                "NCHAR" => copy("NCLOB", format!("RTRIM({var})")),
                "RAW" | "LONG RAW" => copy("BLOB", var.clone()),
                "BOOLEAN" => copy(
                    "VARCHAR2(5)",
                    format!("CASE WHEN {var} THEN 'TRUE' WHEN NOT {var} THEN 'FALSE' END"),
                ),
                _ => columns.push(format!("{var} AS {label}")),
            },
            ParamShape::Object => columns.push(format!(
                "CASE WHEN {var} IS NOT NULL THEN XMLTYPE({var}).getClobVal() END AS {label}"
            )),
            ParamShape::Cursor => sets.push(format!(
                "  IF {var}%ISOPEN THEN\n    DBMS_SQL.RETURN_RESULT({var});\n  END IF;"
            )),
            ParamShape::Collection => sets.push(format!(
                "  OPEN rd_rows FOR SELECT * FROM TABLE({var});\n  DBMS_SQL.RETURN_RESULT(rd_rows);"
            )),
            ParamShape::Opaque => {}
        }
    }
    let mut out = String::new();
    if !columns.is_empty() || sets.iter().any(|s| s.contains("rd_rows")) {
        vars.push("  rd_rows SYS_REFCURSOR;".into());
    }
    if !vars.is_empty() {
        out.push_str(&format!("DECLARE\n{}\n", vars.join("\n")));
    }
    out.push_str(&format!("BEGIN\n  {assign}{target}{};\n", list(&args)));
    for l in after {
        out.push_str(&l);
        out.push('\n');
    }
    if !columns.is_empty() {
        out.push_str(&format!(
            "  OPEN rd_rows FOR SELECT {} FROM dual;\n  DBMS_SQL.RETURN_RESULT(rd_rows);\n",
            columns.join(", ")
        ));
    }
    for s in sets {
        out.push_str(&s);
        out.push('\n');
    }
    out.push_str("END;\n/");
    out
}

/// 达梦：把游标里的行作为结果集返回。没有 `DBMS_SQL.RETURN_RESULT`，也不能直接查询游标：
/// 先读出各列的名称和类型，再在动态块里按这些类型取出全部行。
const DM_SHOW: &str = r#"  PROCEDURE rd_show(c IN OUT SYS_REFCURSOR) IS
    h INT;
    n INT;
    d DBMS_SQL.DESC_TAB;
    ty VARCHAR(100);
    types CLOB;
    cols CLOB;
  BEGIN
    IF NOT c%ISOPEN THEN
      RETURN;
    END IF;
    h := DBMS_SQL.TO_CURSOR_NUMBER(c);
    DBMS_SQL.DESCRIBE_COLUMNS(h, n, d);
    FOR i IN 1..n LOOP
      ty := CASE
        WHEN d(i).COL_TYPE = 2 AND d(i).COL_SCALE < 0 THEN 'DOUBLE'
        WHEN d(i).COL_TYPE = 2 AND d(i).COL_PRECISION > 0 THEN 'DECIMAL(' || d(i).COL_PRECISION || ',' || d(i).COL_SCALE || ')'
        WHEN d(i).COL_TYPE = 2 THEN 'NUMBER'
        WHEN d(i).COL_TYPE IN (23, 113) THEN 'BLOB'
        ELSE 'CLOB' END;
      types := types || CASE WHEN i > 1 THEN ', ' END || 'c' || i || ' ' || ty;
      cols := cols || CASE WHEN i > 1 THEN ', ' END || 'c' || i || ' AS "' || REPLACE(d(i).COL_NAME, '"', '""') || '"';
    END LOOP;
    c := DBMS_SQL.TO_REFCURSOR(h);
    EXECUTE IMMEDIATE 'DECLARE TYPE rd_row IS RECORD (' || types || '); TYPE rd_rows IS TABLE OF rd_row; k SYS_REFCURSOR := ?; l rd_rows; '
      || 'BEGIN FETCH k BULK COLLECT INTO l; SELECT ' || cols || ' FROM TABLE(l); END;' USING c;
  END;"#;

/// 达梦：语句块里的查询直接作为结果集返回，返回值和 OUT 参数是一行，对象、集合和游标各一个结果集。
fn dm_call(target: &str, params: &[RoutineParam], value: &dyn Fn(usize) -> String) -> String {
    let q = |s: &str| DbKind::Dameng.quote_ident(s);
    let (mut vars, mut args) = (Vec::new(), Vec::new());
    let (mut columns, mut sets) = (Vec::new(), Vec::new());
    let (mut assign, mut cursors) = ("", false);
    for (i, p) in params.iter().enumerate() {
        let ret = p.mode == "RETURN";
        let v = value(i);
        if !ret && p.has_default && v.is_empty() {
            continue;
        }
        let var = if ret {
            assign = "rd_return := ";
            "rd_return".to_string()
        } else {
            format!("rd_{}", args.len() + 1)
        };
        let input = matches!(p.mode.as_str(), "" | "IN" | "INOUT");
        let init = if input && !v.is_empty() {
            format!(" := {v}")
        } else {
            String::new()
        };
        // 没写长度的参数按最长的声明，否则默认只有一个字符。
        let base = p.data_type.trim().to_ascii_uppercase();
        let ty = match base.as_str() {
            "VARCHAR" | "VARCHAR2" | "NVARCHAR" | "NVARCHAR2" | "CHAR" | "CHARACTER" | "NCHAR" => {
                "VARCHAR(8188)"
            }
            "BINARY" | "VARBINARY" | "RAW" => "VARBINARY(8188)",
            _ => p.data_type.trim(),
        };
        vars.push(format!("  {var} {ty}{init};"));
        if !ret {
            args.push(format!("{} => {var}", q(&p.name)));
        }
        if matches!(p.mode.as_str(), "" | "IN") {
            continue;
        }
        let name = if ret { "RETURN" } else { p.name.as_str() };
        let label = q(name);
        match p.shape {
            ParamShape::Scalar if base.starts_with("CHAR") || base.starts_with("NCHAR") => {
                columns.push(format!("RTRIM({var}) AS {label}"))
            }
            ParamShape::Scalar if matches!(base.as_str(), "BOOLEAN" | "BOOL") => columns.push(
                format!("CASE WHEN {var} THEN 'TRUE' WHEN NOT {var} THEN 'FALSE' END AS {label}"),
            ),
            ParamShape::Scalar => columns.push(format!("{var} AS {label}")),
            ParamShape::Object if !p.fields.is_empty() => {
                let cols: Vec<String> = p
                    .fields
                    .iter()
                    .map(|c| format!("{var}.{} AS {}", q(c), q(&format!("{name}.{c}"))))
                    .collect();
                sets.push(format!(
                    "  IF {var} IS NOT NULL THEN\n    SELECT {};\n  END IF;",
                    cols.join(", ")
                ));
            }
            ParamShape::Cursor => {
                cursors = true;
                sets.push(format!("  rd_show({var});"));
            }
            ParamShape::Collection => sets.push(format!(
                "  IF {var} IS NOT NULL THEN\n    SELECT * FROM TABLE({var});\n  END IF;"
            )),
            ParamShape::Object | ParamShape::Opaque => {}
        }
    }
    let mut out = String::new();
    if !vars.is_empty() {
        out.push_str(&format!("DECLARE\n{}\n", vars.join("\n")));
        if cursors {
            out.push_str(DM_SHOW);
            out.push('\n');
        }
    }
    let list = if args.is_empty() {
        String::new()
    } else {
        format!("({})", args.join(", "))
    };
    out.push_str(&format!("BEGIN\n  {assign}{target}{list};\n"));
    if !columns.is_empty() {
        out.push_str(&format!("  SELECT {};\n", columns.join(", ")));
    }
    for s in sets {
        out.push_str(&s);
        out.push('\n');
    }
    out.push_str("END;\n/");
    out
}

/// 对象类型的属性名：`CREATE TYPE x AS OBJECT (a INT, MEMBER FUNCTION ...)`，或达梦的
/// `CREATE CLASS x AS a INT; FUNCTION ...; END;`。
pub fn type_fields(src: &str) -> Vec<String> {
    let mut lx = Lexer::new(src);
    let mut object = false;
    // 找到属性列表的开头。
    loop {
        let Some((_, at, t)) = lx.next() else {
            return Vec::new();
        };
        if t.is("OBJECT") || t.is("UNDER") {
            object = true;
        } else if object && t == Tok::Punct('(') {
            break;
        } else if !object && (t.is("AS") || t.is("IS")) {
            let mut ahead = Lexer::new(&src[at..]);
            if ahead.next().is_none_or(|(_, _, t)| !t.is("OBJECT")) {
                break;
            }
        }
    }
    let end = if object { ',' } else { ';' };
    let mut out = Vec::new();
    let (mut depth, mut start) = (0, true);
    while let Some((_, _, t)) = lx.next() {
        match &t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') if depth == 0 => break,
            Tok::Punct(')') => depth -= 1,
            Tok::Punct(c) if *c == end && depth == 0 => {
                start = true;
                continue;
            }
            _ if start && depth == 0 => {
                let routine = [
                    "MEMBER",
                    "STATIC",
                    "CONSTRUCTOR",
                    "MAP",
                    "ORDER",
                    "FUNCTION",
                    "PROCEDURE",
                    "OVERRIDING",
                    "FINAL",
                    "INSTANTIABLE",
                    "NOT",
                    "TYPE",
                    "END",
                ];
                if matches!(t, Tok::Word(_)) && routine.iter().any(|w| t.is(w)) {
                    // 属性都写在方法前面。
                    break;
                }
                out.push(match &t {
                    Tok::Word(w) => w.to_uppercase(),
                    Tok::Quoted(w) => w.clone(),
                    Tok::Punct(_) => return out,
                });
            }
            _ => {}
        }
        start = false;
    }
    out
}

/// 不用查数据字典就知道的标量类型（开头的单词）。
const SCALARS: &[&str] = &[
    "BFILE",
    "BIGINT",
    "BINARY",
    "BINARY_DOUBLE",
    "BINARY_FLOAT",
    "BINARY_INTEGER",
    "BIT",
    "BLOB",
    "BOOL",
    "BOOLEAN",
    "BYTE",
    "CHAR",
    "CHARACTER",
    "CLOB",
    "DATE",
    "DATETIME",
    "DEC",
    "DECIMAL",
    "DOUBLE",
    "FLOAT",
    "IMAGE",
    "INT",
    "INTEGER",
    "INTERVAL",
    "JSON",
    "JSONB",
    "LONG",
    "LONGVARBINARY",
    "LONGVARCHAR",
    "NCHAR",
    "NUMBER",
    "NUMERIC",
    "NVARCHAR",
    "NVARCHAR2",
    "PLS_INTEGER",
    "RAW",
    "REAL",
    "ROWID",
    "SMALLINT",
    "TEXT",
    "TIME",
    "TIMESTAMP",
    "TINYINT",
    "VARBINARY",
    "VARCHAR",
    "VARCHAR2",
];

/// 包头里声明的类型名。
pub fn package_types(src: &str) -> Vec<String> {
    let mut lx = Lexer::new(src);
    let mut out = Vec::new();
    let mut attr = false;
    while let Some((_, _, t)) = lx.next() {
        // `x%TYPE` 不是声明。
        if !attr && (t.is("TYPE") || t.is("SUBTYPE")) {
            match lx.next() {
                Some((_, _, Tok::Word(w))) => out.push(w.to_uppercase()),
                Some((_, _, Tok::Quoted(w))) => out.push(w),
                _ => {}
            }
        }
        attr = t == Tok::Punct('%');
    }
    out
}

/// 自定义类型的名称：(模式, 名称)。
pub fn type_name(ty: &str) -> (Option<String>, String) {
    let Some((end, first)) = ident_at(ty, 0) else {
        return (None, ty.trim().to_string());
    };
    match ty[end..].trim_start().strip_prefix('.') {
        Some(rest) => match ident_at(rest, 0) {
            Some((_, name)) => (Some(first), name),
            None => (None, first),
        },
        None => (None, first),
    }
}

/// 参数类型能不能直接作为查询的列返回。自定义类型先当作对象，由驱动查出是不是集合。
fn shape(ty: &str) -> ParamShape {
    let up = ty.to_uppercase();
    let first = up
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    if up.ends_with("%ROWTYPE") {
        ParamShape::Opaque
    } else if up.ends_with("%TYPE") || SCALARS.contains(&first) {
        ParamShape::Scalar
    } else if matches!(first, "SYS_REFCURSOR" | "CURSOR" | "REF") {
        ParamShape::Cursor
    } else {
        ParamShape::Object
    }
}

/// 从源码里读出过程和函数的参数：独立的例程得到一个，包头得到全部公开的。
/// 达梦的数据字典没有包的参数，独立例程的类型也不完整。
pub fn members(src: &str) -> Vec<RoutineMember> {
    let Some(unit) = parse_unit(src) else {
        return Vec::new();
    };
    let mut lx = Lexer::new(src);
    lx.i = unit.head;
    let package = unit.kind == ObjectKind::Package;
    let mut out = Vec::new();
    // 只有在声明的开头，FUNCTION、PROCEDURE 才是子程序。
    let mut start = !package;
    while let Some((_, _, t)) = lx.next() {
        if start && (t.is("FUNCTION") || t.is("PROCEDURE")) {
            match member(src, &mut lx) {
                Some(m) => out.push(m),
                None => break,
            }
            if !package {
                break;
            }
            // 停在结尾的分号上。
            continue;
        }
        start = t == Tok::Punct(';') || (out.is_empty() && (t.is("AS") || t.is("IS")));
    }
    out
}

/// 关键字 FUNCTION、PROCEDURE 之后的声明，读到分号（或独立例程的 AS、IS）之前。
fn member(src: &str, lx: &mut Lexer) -> Option<RoutineMember> {
    lx.if_not_exists()?;
    let (at, _, _) = lx.next()?;
    let (mut end, mut name) = ident_at(src, at)?;
    if let Some(rest) = src[end..].trim_start().strip_prefix('.') {
        (end, name) = ident_at(src, src.len() - rest.len())?;
    }
    lx.i = end;
    let mut m = RoutineMember {
        name,
        ..Default::default()
    };
    loop {
        let save = lx.i;
        let Some((_, end, t)) = lx.next() else { break };
        match &t {
            Tok::Punct(';') => {
                lx.i = save;
                break;
            }
            Tok::Punct('(') if m.returns.is_empty() && m.params.is_empty() => {
                m.params = params(src, lx, end)?;
            }
            _ if t.is("AS") || t.is("IS") => break,
            _ if t.is("PIPELINED") => m.pipelined = true,
            _ if t.is("RETURN") || t.is("RETURNS") => m.returns = return_type(src, lx, end),
            _ => {}
        }
    }
    if !m.returns.is_empty() {
        m.params.insert(
            0,
            RoutineParam {
                mode: "RETURN".into(),
                shape: shape(&m.returns),
                data_type: m.returns.clone(),
                ..Default::default()
            },
        );
    }
    Some(m)
}

/// RETURN 后面的类型，读到类型之外的词为止。
fn return_type(src: &str, lx: &mut Lexer, from: usize) -> String {
    const ENDS: [&str; 11] = [
        "AS",
        "IS",
        "PIPELINED",
        "DETERMINISTIC",
        "AUTHID",
        "RESULT_CACHE",
        "PARALLEL_ENABLE",
        "FOR",
        "EXTERNAL",
        "LANGUAGE",
        "AGGREGATE",
    ];
    let mut end = from;
    loop {
        let save = lx.i;
        match lx.next() {
            Some((_, _, t)) if t == Tok::Punct(';') || ENDS.iter().any(|k| t.is(k)) => {
                lx.i = save;
                break;
            }
            Some((_, e, _)) => end = e,
            None => break,
        }
    }
    src[from..end].trim().to_string()
}

/// 括号里的参数，lx 在左括号之后。
fn params(src: &str, lx: &mut Lexer, from: usize) -> Option<Vec<RoutineParam>> {
    let mut out = Vec::new();
    let (mut depth, mut at) = (0, from);
    loop {
        let (start, end, t) = lx.next()?;
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') if depth > 0 => depth -= 1,
            Tok::Punct(c @ (',' | ')')) if depth == 0 => {
                out.extend(param(&src[at..start]));
                at = end;
                if c == ')' {
                    return Some(out);
                }
            }
            _ => {}
        }
    }
}

/// `名称 [IN | OUT | IN OUT] [NOCOPY] 类型 [:= 默认值 | DEFAULT 默认值]`。
fn param(s: &str) -> Option<RoutineParam> {
    let mut lx = Lexer::new(s);
    let (at, _, _) = lx.next()?;
    let (end, name) = ident_at(s, at)?;
    lx.i = end;
    let mut p = RoutineParam {
        name,
        ..Default::default()
    };
    let mut from = None;
    let mut to = s.len();
    while let Some((start, _, t)) = lx.next() {
        if from.is_none() {
            if t.is("IN") {
                p.mode = "IN".into();
                continue;
            } else if t.is("OUT") || t.is("INOUT") {
                let both = p.mode == "IN" || t.is("INOUT");
                p.mode = if both { "INOUT" } else { "OUT" }.into();
                continue;
            } else if t.is("NOCOPY") {
                continue;
            }
            from = Some(start);
        } else if t.is("DEFAULT") || matches!(t, Tok::Punct(':' | '=')) {
            p.has_default = true;
            to = start;
            break;
        }
    }
    if p.mode.is_empty() {
        p.mode = "IN".into();
    }
    p.data_type = s[from?..to].trim().to_string();
    p.shape = shape(&p.data_type);
    Some(p)
}

fn integer(s: &str) -> Option<&str> {
    let s = s.trim();
    let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
    (!digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit())).then_some(s)
}

/// `关键字 数值`；为空时是 none，不是整数时返回 None。
fn number(keyword: &str, v: &str, none: &str) -> Option<String> {
    if v.trim().is_empty() {
        return Some(none.to_string());
    }
    integer(v).map(|n| format!("{keyword} {n}"))
}

fn cache(v: &str) -> Option<String> {
    match v.trim() {
        "0" => Some("NOCACHE".into()),
        v => number("CACHE", v, ""),
    }
}

/// 新建序列，数值不是整数时返回 None。
pub fn create_sequence(scope: Scope, d: &SequenceDef) -> Option<String> {
    let parts = [
        number("START WITH", &d.start, "")?,
        number("INCREMENT BY", &d.increment, "")?,
        number("MINVALUE", &d.min, "")?,
        number("MAXVALUE", &d.max, "")?,
        cache(&d.cache)?,
        if d.cycle { "CYCLE" } else { "" }.to_string(),
        if d.order { "ORDER" } else { "" }.to_string(),
    ];
    let mut sql = format!("CREATE SEQUENCE {}", scope.name(d.name.trim()));
    for p in parts.iter().filter(|p| !p.is_empty()) {
        sql.push(' ');
        sql.push_str(p);
    }
    Some(sql)
}

/// 把序列 old 改成 new，没有修改时为空；数值不是整数时返回 None。
pub fn alter_sequence(scope: Scope, old: &SequenceDef, new: &SequenceDef) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let changed = |a: &str, b: &str| a.trim() != b.trim();
    if changed(&old.increment, &new.increment) {
        parts.push(number("INCREMENT BY", &new.increment, "")?);
    }
    if changed(&old.min, &new.min) {
        parts.push(number("MINVALUE", &new.min, "NOMINVALUE")?);
    }
    if changed(&old.max, &new.max) {
        parts.push(number("MAXVALUE", &new.max, "NOMAXVALUE")?);
    }
    if changed(&old.cache, &new.cache) {
        parts.push(cache(&new.cache)?);
    }
    if old.cycle != new.cycle {
        parts.push(if new.cycle { "CYCLE" } else { "NOCYCLE" }.into());
    }
    if old.order != new.order {
        parts.push(if new.order { "ORDER" } else { "NOORDER" }.into());
    }
    if !new.start.trim().is_empty() {
        let restart = if scope.kind == DbKind::Dameng {
            "CURRENT VALUE"
        } else {
            "RESTART START WITH"
        };
        parts.push(format!("{restart} {}", integer(&new.start)?));
    }
    parts.retain(|p| !p.is_empty());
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

pub fn set_trigger(scope: Scope, name: &str, enable: bool) -> String {
    format!(
        "ALTER TRIGGER {} {}",
        scope.name(name),
        if enable { "ENABLE" } else { "DISABLE" }
    )
}

/// 新建同义词，数据库链接的写法不对时返回 None。
pub fn create_synonym(
    scope: Scope,
    name: &str,
    public: bool,
    owner: &str,
    target: &str,
    link: &str,
) -> Option<String> {
    let q = |s: &str| DbKind::Oracle.quote_ident(s);
    let link = link.trim();
    if !link
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '.' | '@'))
    {
        return None;
    }
    let mut sql = if public {
        format!("CREATE PUBLIC SYNONYM {} FOR ", q(name))
    } else {
        format!("CREATE SYNONYM {} FOR ", scope.name(name))
    };
    if !owner.trim().is_empty() {
        sql.push_str(&q(owner.trim()));
        sql.push('.');
    }
    sql.push_str(&q(target));
    if !link.is_empty() {
        sql.push('@');
        sql.push_str(link);
    }
    Some(sql)
}

pub fn drop_synonym(scope: Scope, name: &str, args: &str) -> String {
    if args == PUBLIC_SYNONYM {
        format!("DROP PUBLIC SYNONYM {}", DbKind::Oracle.quote_ident(name))
    } else {
        format!("DROP SYNONYM {}", scope.name(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HR: Scope = Scope {
        kind: DbKind::Oracle,
        database: "HR",
        schema: "",
    };

    fn param(name: &str, mode: &str, ty: &str, shape: ParamShape) -> RoutineParam {
        RoutineParam {
            name: name.into(),
            mode: mode.into(),
            data_type: ty.into(),
            shape,
            ..Default::default()
        }
    }

    #[test]
    fn unit_names() {
        let u = |sql: &str| {
            let u = parse_unit(sql).unwrap();
            (u.kind, u.body, u.owner, u.name)
        };
        assert_eq!(
            u("create or replace package body hr . p#1$ as end;"),
            (ObjectKind::Package, true, "HR".into(), "P#1$".into())
        );
        assert_eq!(
            u("-- x\nCREATE NONEDITIONABLE TYPE \"Hr\".\"a b\" AS OBJECT (x NUMBER)"),
            (ObjectKind::Type, false, "Hr".into(), "a b".into())
        );
        assert_eq!(
            u("CREATE FUNCTION IF NOT EXISTS /* n */ 函数 RETURN NUMBER IS BEGIN RETURN 1; END;"),
            (ObjectKind::Function, false, String::new(), "函数".into())
        );
        assert!(parse_unit("CREATE TABLE t (a NUMBER)").is_none());
        assert!(parse_unit("ALTER TRIGGER t DISABLE").is_none());
    }

    #[test]
    fn parts() {
        let src = template(HR, ObjectKind::Package, "").unwrap();
        let u = units(&src).unwrap();
        assert_eq!((u.len(), u[0].1.body, u[1].1.body), (2, false, true));
        for k in [
            ObjectKind::Function,
            ObjectKind::Procedure,
            ObjectKind::Type,
            ObjectKind::Trigger,
        ] {
            assert_eq!(units(&template(HR, k, "T").unwrap()).unwrap()[0].1.kind, k);
        }
        assert!(
            units("CREATE TYPE a AS OBJECT (x NUMBER);\n/\nCREATE TYPE b AS OBJECT (x NUMBER);\n/")
                .is_none()
        );
        assert!(units("CREATE PROCEDURE p IS BEGIN NULL; END;\n/\nDROP TABLE t;").is_none());
        assert!(same_source(
            "CREATE TYPE a AS OBJECT (x NUMBER);\r\n/",
            "CREATE TYPE a AS OBJECT (x NUMBER)\n"
        ));
    }

    #[test]
    fn error_positions() {
        let at = |sql: &str, line, column| {
            let u = parse_unit(sql).unwrap();
            let e = UnitError {
                line,
                column,
                ..Default::default()
            };
            sql[error_offset(sql, &u, &e).unwrap()..]
                .chars()
                .take(4)
                .collect::<String>()
        };
        let sql = "CREATE OR REPLACE\nPROCEDURE p IS\nBEGIN\n  /* 中文 */ nope;\nEND;";
        assert_eq!(at(sql, 3, 16), "nope");
        assert_eq!(at(sql, 1, 11), "p IS");
        let sql = "CREATE TRIGGER t BEFORE INSERT ON a\nFOR EACH ROW WHEN (new.id > 0)\n\nDECLARE\n  n NUMBER;\nBEGIN\n  n := nope;\nEND;";
        assert_eq!(at(sql, 4, 8), "nope");
        // 超出范围时停在行尾，不出错。
        assert_eq!(at(sql, 1, 100), "\n  n");
    }

    #[test]
    fn calls() {
        let params = [
            param("", "RETURN", "BOOLEAN", ParamShape::Scalar),
            param("A", "IN", "NUMBER", ParamShape::Scalar),
            param("B", "INOUT", "VARCHAR2", ParamShape::Scalar),
            param("C", "OUT", "SYS_REFCURSOR", ParamShape::Cursor),
        ];
        let values = ["", "1", "'x'", ""].map(String::from);
        let f = Callee {
            package: "PK",
            name: "F",
            pipelined: false,
        };
        assert_eq!(
            call(HR, f, &params, &values),
            "DECLARE\n  rd_return BOOLEAN;\n  rd_return_v VARCHAR2(5);\n  rd_1 NUMBER := 1;\n  \
             rd_2 VARCHAR2(32767) := 'x';\n  rd_2_v CLOB;\n  rd_3 SYS_REFCURSOR;\n  rd_rows SYS_REFCURSOR;\nBEGIN\n  \
             rd_return := \"HR\".\"PK\".\"F\"(\"A\" => rd_1, \"B\" => rd_2, \"C\" => rd_3);\n  \
             rd_return_v := CASE WHEN rd_return THEN 'TRUE' WHEN NOT rd_return THEN 'FALSE' END;\n  rd_2_v := rd_2;\n  \
             OPEN rd_rows FOR SELECT rd_return_v AS \"RETURN\", rd_2_v AS \"B\" FROM dual;\n  \
             DBMS_SQL.RETURN_RESULT(rd_rows);\n  IF rd_3%ISOPEN THEN\n    DBMS_SQL.RETURN_RESULT(rd_3);\n  END IF;\nEND;\n/"
        );
        let f = Callee { package: "", ..f };
        let mut p = param("P", "IN", "NUMBER", ParamShape::Scalar);
        p.has_default = true;
        assert_eq!(
            call(HR, f, &[p.clone()], &[]),
            "BEGIN\n  \"HR\".\"F\";\nEND;\n/"
        );
        let f = Callee {
            pipelined: true,
            ..f
        };
        assert_eq!(
            call(HR, f, &[p], &["2".into()]),
            "SELECT * FROM TABLE(\"HR\".\"F\"(\"P\" => 2));"
        );
    }

    #[test]
    fn dameng_calls() {
        let src = "CREATE OR REPLACE TYPE u_obj AS OBJECT (a DECIMAL(10,2), \"b x\" VARCHAR(10), MEMBER FUNCTION f(z INT) RETURN INT)";
        assert_eq!(type_fields(src), ["A", "b x"]);
        assert_eq!(
            type_fields(
                "CREATE CLASS c AS\n  a INT;\n  b VARCHAR(5) := 'x;';\n  FUNCTION f(x INT) RETURN INT;\nEND;"
            ),
            ["A", "B"]
        );
        assert_eq!(
            package_types(
                "PACKAGE p AS TYPE rec IS RECORD (a t.b%TYPE); SUBTYPE \"s\" IS INT; END;"
            ),
            ["REC", "s"]
        );
        let scope = Scope {
            kind: DbKind::Dameng,
            database: "HR",
            schema: "",
        };
        let mut o = param("O", "OUT", "\"HR\".\"T\"", ParamShape::Object);
        o.fields = vec!["A".into()];
        let params = [
            param("", "RETURN", "CHAR", ParamShape::Scalar),
            param("A", "IN", "INT", ParamShape::Scalar),
            o,
        ];
        let f = Callee {
            package: "",
            name: "F",
            pipelined: false,
        };
        assert_eq!(
            call(
                scope,
                f,
                &params,
                &[String::new(), "1".into(), String::new()]
            ),
            "DECLARE\n  rd_return VARCHAR(8188);\n  rd_1 INT := 1;\n  rd_2 \"HR\".\"T\";\nBEGIN\n  \
             rd_return := \"HR\".\"F\"(\"A\" => rd_1, \"O\" => rd_2);\n  SELECT RTRIM(rd_return) AS \"RETURN\";\n  \
             IF rd_2 IS NOT NULL THEN\n    SELECT rd_2.\"A\" AS \"O.A\";\n  END IF;\nEND;\n/"
        );
    }

    #[test]
    fn sequences_and_synonyms() {
        let mut d = SequenceDef {
            name: "S".into(),
            start: "10".into(),
            increment: "2".into(),
            max: "9999999999999999999999999999".into(),
            cache: "0".into(),
            cycle: true,
            ..Default::default()
        };
        assert_eq!(
            create_sequence(HR, &d).unwrap(),
            "CREATE SEQUENCE \"HR\".\"S\" START WITH 10 INCREMENT BY 2 MAXVALUE 9999999999999999999999999999 NOCACHE CYCLE"
        );
        let old = SequenceDef {
            start: String::new(),
            ..d.clone()
        };
        d.start = String::new();
        assert_eq!(alter_sequence(HR, &old, &d), Some(Vec::new()));
        d.max = String::new();
        d.cache = "20".into();
        d.cycle = false;
        d.start = "-5".into();
        assert_eq!(
            alter_sequence(HR, &old, &d).unwrap(),
            ["ALTER SEQUENCE \"HR\".\"S\" NOMAXVALUE CACHE 20 NOCYCLE RESTART START WITH -5"]
        );
        d.increment = "1; DROP".into();
        assert!(alter_sequence(HR, &old, &d).is_none());
        assert_eq!(
            create_synonym(HR, "E", false, "SCOTT", "emp", "db.example").unwrap(),
            "CREATE SYNONYM \"HR\".\"E\" FOR \"SCOTT\".\"emp\"@db.example"
        );
        assert_eq!(
            create_synonym(HR, "E", true, "", "EMP", "").unwrap(),
            "CREATE PUBLIC SYNONYM \"E\" FOR \"EMP\""
        );
        assert!(create_synonym(HR, "E", true, "", "EMP", "a b").is_none());
        assert_eq!(
            drop_synonym(HR, "E", PUBLIC_SYNONYM),
            "DROP PUBLIC SYNONYM \"E\""
        );
    }
}
