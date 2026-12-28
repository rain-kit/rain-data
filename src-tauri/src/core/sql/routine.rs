//! 函数和存储过程：拆分编辑器里的源码，识别 CREATE 语句里的名称，生成新建模板和调用语句。

use super::ddl::Scope;
use super::lexer::{Lexer, Tok};
use super::split::{Stmt, split};
use super::utf16_len;
use crate::core::db::{DbKind, ObjectKind};
use crate::core::schema::RoutineParam;

/// 源码拆成要执行的语句。PostgreSQL 按语句拆（可以带 COMMENT ON）；
/// MySQL 的例程体里有分号，没有写 DELIMITER 时整段作为一条语句。
pub fn source_statements(kind: DbKind, src: &str) -> Vec<Stmt> {
    let has_delimiter = src.lines().any(|l| {
        l.trim_start()
            .get(..10)
            .is_some_and(|w| w.eq_ignore_ascii_case("DELIMITER "))
    });
    if kind != DbKind::Mysql || has_delimiter {
        return split(src, kind);
    }
    let start = src.len() - src.trim_start().len();
    let end = src.trim_end().trim_end_matches(';').trim_end().len();
    if start >= end {
        return Vec::new();
    }
    let start16 = utf16_len(&src[..start]);
    vec![Stmt {
        start,
        end,
        start16,
        end16: start16 + utf16_len(&src[start..end]),
        repeat: 1,
    }]
}

/// `CREATE [OR REPLACE] [DEFINER = ...] [AGGREGATE] FUNCTION | PROCEDURE | EVENT [IF NOT EXISTS] 名称` 里的种类和名称。
pub fn parse_name(sql: &str) -> Option<(ObjectKind, String)> {
    parse(sql).map(|(kind, _, _, name)| (kind, name))
}

/// 把 CREATE 语句里的名称（连同库名前缀）换成 new_name（已加引号）。
pub fn with_name(sql: &str, new_name: &str) -> Option<String> {
    let (_, start, end, _) = parse(sql)?;
    Some(format!("{}{new_name}{}", &sql[..start], &sql[end..]))
}

/// 种类、名称在原文中的范围和名称。
fn parse(sql: &str) -> Option<(ObjectKind, usize, usize, String)> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let kind = loop {
        let t = lx.next()?.2;
        if t.is("FUNCTION") {
            break ObjectKind::Function;
        }
        if t.is("PROCEDURE") {
            break ObjectKind::Procedure;
        }
        if t.is("EVENT") {
            break ObjectKind::Event;
        }
        if t.is("DEFINER") {
            if lx.next()?.2 != Tok::Punct('=') {
                return None;
            }
            lx.next()?;
            let save = lx.i;
            match lx.next() {
                Some((_, _, Tok::Punct('@' | '('))) => {
                    lx.next()?;
                }
                _ => lx.i = save,
            }
        } else if !(t.is("OR") || t.is("REPLACE") || t.is("AGGREGATE")) {
            return None;
        }
    };
    lx.if_not_exists()?;
    let (start, end, name) = lx.name()?;
    Some((kind, start, end, name))
}

/// 新建函数、存储过程、事件的模板，数据库不支持时返回 None。
pub fn template(scope: Scope, kind: ObjectKind) -> Option<String> {
    match (scope.kind, kind) {
        (DbKind::Mysql, ObjectKind::Event) => {
            let name = scope.kind.quote_ident("new_event");
            return Some(format!(
                "CREATE EVENT {name}\nON SCHEDULE EVERY 1 DAY\nSTARTS CURRENT_TIMESTAMP + INTERVAL 1 DAY\n\
                 ON COMPLETION PRESERVE\nDO\nBEGIN\n  SELECT 1;\nEND"
            ));
        }
        (_, ObjectKind::Function | ObjectKind::Procedure) => {}
        _ => return None,
    }
    let function = kind == ObjectKind::Function;
    let name = if function {
        "new_function"
    } else {
        "new_procedure"
    };
    Some(match scope.kind {
        DbKind::Mysql => {
            let name = scope.kind.quote_ident(name);
            if function {
                format!(
                    "CREATE FUNCTION {name}(p1 INT)\nRETURNS INT\nDETERMINISTIC\nBEGIN\n  RETURN p1;\nEND"
                )
            } else {
                format!("CREATE PROCEDURE {name}(IN p1 INT)\nBEGIN\n  SELECT p1;\nEND")
            }
        }
        DbKind::Postgres => {
            let name = scope.name(name);
            if function {
                format!(
                    "CREATE OR REPLACE FUNCTION {name}(p1 integer)\nRETURNS integer\nLANGUAGE plpgsql\n\
                     AS $function$\nBEGIN\n  RETURN p1;\nEND;\n$function$"
                )
            } else {
                format!(
                    "CREATE OR REPLACE PROCEDURE {name}(p1 integer)\nLANGUAGE plpgsql\n\
                     AS $procedure$\nBEGIN\n  RAISE NOTICE 'p1 = %', p1;\nEND;\n$procedure$"
                )
            }
        }
        DbKind::Mssql => {
            let name = scope.name(name);
            if function {
                format!(
                    "CREATE FUNCTION {name} (@p1 int)\nRETURNS int\nAS\nBEGIN\n  RETURN @p1;\nEND"
                )
            } else {
                format!(
                    "CREATE PROCEDURE {name}\n  @p1 int\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SELECT @p1 AS p1;\nEND"
                )
            }
        }
        // Oracle 和达梦的见 super::plsql。
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse
        | DbKind::Oracle
        | DbKind::Dameng => return None,
    })
}

fn mode(p: &RoutineParam) -> String {
    let m = p.mode.trim().to_ascii_uppercase();
    if m.is_empty() { "IN".into() } else { m }
}

/// 调用语句。values 是各参数的 SQL 表达式，与 params 一一对应，空的表示 NULL。
/// MySQL 存储过程的 OUT / INOUT 参数用会话变量传递，调用后再查出来；
/// PostgreSQL 的参数按声明的类型转换，避免重载时选错函数。
pub fn call(
    scope: Scope,
    kind: ObjectKind,
    name: &str,
    params: &[RoutineParam],
    values: &[String],
) -> Option<String> {
    let qname = scope.name(name);
    let value = |i: usize| {
        let v = values.get(i).map_or("", |v| v.trim());
        if v.is_empty() {
            "NULL".to_string()
        } else {
            v.to_string()
        }
    };
    let mut args = Vec::new();
    Some(match (scope.kind, kind) {
        // 读取参数时，表值函数返回的列记为 TABLE。
        (DbKind::Mssql, ObjectKind::Function) => {
            let table = params.iter().any(|p| mode(p) == "TABLE");
            let given = params.iter().enumerate();
            args.extend(
                given
                    .filter(|(_, p)| mode(p) != "TABLE")
                    .map(|(i, _)| value(i)),
            );
            let from = if table { "* FROM " } else { "" };
            format!("SELECT {from}{qname}({});", args.join(", "))
        }
        // EXEC 的参数只能是常量或变量，先把表达式存进变量；最后查出返回值和 OUTPUT 参数。
        (DbKind::Mssql, ObjectKind::Procedure) => {
            let mut lines = vec!["DECLARE @return_value int;".to_string()];
            let mut outs = vec!["@return_value AS [return_value]".to_string()];
            for (i, p) in params.iter().enumerate() {
                let var = format!("@{}", p.name.trim().trim_start_matches('@'));
                let v = value(i);
                // 表类型的变量不能赋值。
                lines.push(if v == "NULL" {
                    format!("DECLARE {var} {};", p.data_type.trim())
                } else {
                    format!("DECLARE {var} {} = {v};", p.data_type.trim())
                });
                if mode(p) == "IN" {
                    args.push(format!("{var} = {var}"));
                } else {
                    args.push(format!("{var} = {var} OUTPUT"));
                    let label = scope.kind.quote_ident(var.trim_start_matches('@'));
                    outs.push(format!("{var} AS {label}"));
                }
            }
            let sep = if args.is_empty() { "" } else { " " };
            lines.push(format!(
                "EXEC @return_value = {qname}{sep}{};",
                args.join(", ")
            ));
            lines.push(format!("SELECT {};", outs.join(", ")));
            lines.join("\n")
        }
        (DbKind::Mysql, ObjectKind::Function) => {
            args.extend((0..params.len()).map(value));
            format!("SELECT {qname}({});", args.join(", "))
        }
        (DbKind::Mysql, ObjectKind::Procedure) => {
            let (mut sets, mut outs) = (Vec::new(), Vec::new());
            for (i, p) in params.iter().enumerate() {
                let m = mode(p);
                if m == "IN" {
                    args.push(value(i));
                    continue;
                }
                let var = format!("@{}", scope.kind.quote_ident(&p.name));
                let init = if m == "OUT" {
                    "NULL".to_string()
                } else {
                    value(i)
                };
                sets.push(format!("{var} = {init}"));
                outs.push(format!("{var} AS {}", scope.kind.quote_ident(&p.name)));
                args.push(var);
            }
            let mut lines = Vec::new();
            if !sets.is_empty() {
                lines.push(format!("SET {};", sets.join(", ")));
            }
            lines.push(format!("CALL {qname}({});", args.join(", ")));
            if !outs.is_empty() {
                lines.push(format!("SELECT {};", outs.join(", ")));
            }
            lines.join("\n")
        }
        (DbKind::Postgres, ObjectKind::Function | ObjectKind::Procedure) => {
            let procedure = kind == ObjectKind::Procedure;
            for (i, p) in params.iter().enumerate() {
                let m = mode(p);
                let ty = p.data_type.trim();
                let arg = match m.as_str() {
                    // 函数的 OUT 参数不传；存储过程的 OUT 参数传 NULL 占位。
                    "OUT" | "TABLE" if !procedure => continue,
                    "OUT" => format!("NULL::{ty}"),
                    _ => {
                        let v = value(i);
                        let cast = if v == "NULL" {
                            format!("NULL::{ty}")
                        } else {
                            format!("({v})::{ty}")
                        };
                        if m == "VARIADIC" {
                            format!("VARIADIC {cast}")
                        } else {
                            cast
                        }
                    }
                };
                args.push(arg);
            }
            if procedure {
                format!("CALL {qname}({});", args.join(", "))
            } else {
                format!("SELECT * FROM {qname}({});", args.join(", "))
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(kind: DbKind) -> Scope<'static> {
        Scope {
            kind,
            database: "shop",
            schema: "public",
        }
    }

    fn param(name: &str, mode: &str, ty: &str) -> RoutineParam {
        RoutineParam {
            name: name.into(),
            mode: mode.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    #[test]
    fn names() {
        assert_eq!(
            parse_name("-- x\nCREATE DEFINER=`root`@`%` PROCEDURE `p a`(IN x INT) BEGIN END"),
            Some((ObjectKind::Procedure, "p a".into()))
        );
        assert_eq!(
            parse_name(
                "CREATE OR REPLACE FUNCTION public.f(a integer) RETURNS int AS $$ SELECT 1 $$"
            ),
            Some((ObjectKind::Function, "f".into()))
        );
        assert_eq!(
            parse_name(
                "create definer = current_user() function if not exists g() returns int return 1"
            ),
            Some((ObjectKind::Function, "g".into()))
        );
        assert_eq!(
            parse_name(
                "CREATE DEFINER=`root`@`%` EVENT IF NOT EXISTS shop.`e` ON SCHEDULE EVERY 1 DAY DO SELECT 1"
            ),
            Some((ObjectKind::Event, "e".into()))
        );
        assert_eq!(parse_name("CREATE TABLE t (a int)"), None);
        assert_eq!(parse_name("SELECT 1"), None);
        assert_eq!(
            with_name("CREATE PROCEDURE shop.`p`(x INT) SELECT x", "`tmp`").unwrap(),
            "CREATE PROCEDURE `tmp`(x INT) SELECT x"
        );
    }

    #[test]
    fn statements() {
        let src = "  CREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND;\n";
        let s = source_statements(DbKind::Mysql, src);
        assert_eq!(s.len(), 1);
        assert_eq!(
            s[0].text(src),
            "CREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND"
        );
        assert_eq!(s[0].start16, 2);
        let src = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\nDELIMITER ;";
        assert_eq!(source_statements(DbKind::Mysql, src).len(), 1);
        let src = "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1; $$ LANGUAGE sql;\nCOMMENT ON FUNCTION f() IS 'x';";
        assert_eq!(source_statements(DbKind::Postgres, src).len(), 2);
        assert!(source_statements(DbKind::Mysql, " ; ").is_empty());
    }

    #[test]
    fn calls() {
        let params = [
            param("a", "IN", "int"),
            param("b", "OUT", "int"),
            param("c", "INOUT", "varchar(10)"),
        ];
        let values = ["1".to_string(), String::new(), "'x'".to_string()];
        assert_eq!(
            call(
                scope(DbKind::Mysql),
                ObjectKind::Procedure,
                "p",
                &params,
                &values
            )
            .unwrap(),
            "SET @`b` = NULL, @`c` = 'x';\nCALL `shop`.`p`(1, @`b`, @`c`);\nSELECT @`b` AS `b`, @`c` AS `c`;"
        );
        assert_eq!(
            call(
                scope(DbKind::Mysql),
                ObjectKind::Function,
                "f",
                &params[..1],
                &[String::new()]
            )
            .unwrap(),
            "SELECT `shop`.`f`(NULL);"
        );
        let params = [
            param("a", "", "integer"),
            param("b", "OUT", "text"),
            param("v", "VARIADIC", "integer[]"),
        ];
        let values = ["2".to_string(), String::new(), "ARRAY[1,2]".to_string()];
        assert_eq!(
            call(
                scope(DbKind::Postgres),
                ObjectKind::Function,
                "f",
                &params,
                &values
            )
            .unwrap(),
            "SELECT * FROM \"public\".\"f\"((2)::integer, VARIADIC (ARRAY[1,2])::integer[]);"
        );
        assert_eq!(
            call(
                scope(DbKind::Postgres),
                ObjectKind::Procedure,
                "p",
                &params[..2],
                &values
            )
            .unwrap(),
            "CALL \"public\".\"p\"((2)::integer, NULL::text);"
        );
        assert!(call(scope(DbKind::Sqlite), ObjectKind::Function, "f", &[], &[]).is_none());
        assert!(
            template(scope(DbKind::Mysql), ObjectKind::Function)
                .unwrap()
                .starts_with("CREATE FUNCTION `new_function`")
        );
        assert!(template(scope(DbKind::Sqlite), ObjectKind::Procedure).is_none());
        let ev = template(scope(DbKind::Mysql), ObjectKind::Event).unwrap();
        assert_eq!(
            parse_name(&ev),
            Some((ObjectKind::Event, "new_event".into()))
        );
        assert!(template(scope(DbKind::Postgres), ObjectKind::Event).is_none());
        assert!(template(scope(DbKind::Mysql), ObjectKind::View).is_none());
    }
}
