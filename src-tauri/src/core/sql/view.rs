//! 视图：解析 CREATE VIEW，按视图编辑器的修改生成新建、替换、改名语句。

use super::ddl::Scope;
use super::lexer::{Lexer, Tok};
use crate::core::db::DbKind;
use crate::core::schema::ViewDef;
use crate::i18n::Msg;

type R<T> = Result<T, Msg>;

const ALGORITHMS: [&str; 3] = ["UNDEFINED", "MERGE", "TEMPTABLE"];
const SECURITY: [&str; 2] = ["DEFINER", "INVOKER"];
const CHECK_OPTIONS: [&str; 2] = ["CASCADED", "LOCAL"];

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

fn expect(lx: &mut Lexer, c: char) -> Option<()> {
    (lx.next()?.2 == Tok::Punct(c)).then_some(())
}

/// 去掉结尾的 `WITH [CASCADED | LOCAL] CHECK OPTION`，返回剩下的查询和选项。
pub(super) fn strip_check_option(body: &str) -> (&str, String) {
    let words: Vec<(usize, &str)> = body
        .split_whitespace()
        .rev()
        .take(4)
        .map(|w| (w.as_ptr() as usize - body.as_ptr() as usize, w))
        .collect();
    let is = |i: usize, kw: &str| {
        words
            .get(i)
            .is_some_and(|(_, w)| w.eq_ignore_ascii_case(kw))
    };
    if !(is(0, "OPTION") && is(1, "CHECK")) {
        return (body, String::new());
    }
    let (at, option) = if is(2, "WITH") {
        (words[2].0, "CASCADED".to_string())
    } else if is(3, "WITH") && CHECK_OPTIONS.iter().any(|o| is(2, o)) {
        (words[3].0, words[2].1.to_ascii_uppercase())
    } else {
        return (body, String::new());
    };
    (body[..at].trim_end(), option)
}

/// 解析 CREATE VIEW 语句（MySQL 的 SHOW CREATE VIEW、SQLite 保存的定义）。
pub fn parse_create_view(sql: &str) -> Option<ViewDef> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let mut v = ViewDef::default();
    loop {
        let t = lx.next()?.2;
        if t.is("OR") {
            lx.next()?;
        } else if t.is("TEMP") || t.is("TEMPORARY") {
        } else if t.is("ALGORITHM") {
            expect(&mut lx, '=')?;
            v.algorithm = lx.next()?.2.ident()?.to_ascii_uppercase();
        } else if t.is("DEFINER") {
            expect(&mut lx, '=')?;
            // `root`@`%`、'u'@'localhost'、CURRENT_USER、CURRENT_USER()
            let (start, mut end, _) = lx.next()?;
            let save = lx.i;
            match lx.next() {
                Some((_, _, Tok::Punct('@'))) => end = lx.next()?.1,
                Some((_, _, Tok::Punct('('))) => end = lx.next()?.1,
                _ => lx.i = save,
            }
            v.definer = sql[start..end].to_string();
        } else if t.is("SQL") {
            lx.next()?;
            v.security = lx.next()?.2.ident()?.to_ascii_uppercase();
        } else if t.is("VIEW") {
            break;
        } else {
            return None;
        }
    }
    lx.if_not_exists()?;
    v.name = lx.name()?.2;
    let (_, mut as_end, t) = lx.next()?;
    if t == Tok::Punct('(') {
        let start = lx.i;
        let close = close_paren(&mut lx)?;
        v.columns = sql[start..close].trim().to_string();
        let (_, e, t) = lx.next()?;
        if !t.is("AS") {
            return None;
        }
        as_end = e;
    } else if !t.is("AS") {
        return None;
    }
    let body = sql[as_end..].trim().trim_end_matches(';').trim_end();
    let (body, check) = strip_check_option(body);
    v.definition = body.to_string();
    v.check_option = check;
    Some(v)
}

/// 去掉前后空白和查询结尾的分号，选项转成大写，方便比较和生成语句。
fn normalized(v: &ViewDef) -> ViewDef {
    ViewDef {
        name: v.name.trim().to_string(),
        columns: v.columns.trim().to_string(),
        definition: v
            .definition
            .trim()
            .trim_end_matches(';')
            .trim_end()
            .to_string(),
        algorithm: v.algorithm.trim().to_ascii_uppercase(),
        definer: v.definer.trim().to_string(),
        security: v.security.trim().to_ascii_uppercase(),
        check_option: v.check_option.trim().to_ascii_uppercase(),
        options: v.options.trim().to_string(),
    }
}

fn validate(v: &ViewDef) -> R<()> {
    if v.name.is_empty() {
        return Err(msg!("err.view.nameEmpty", "视图名不能为空"));
    }
    if v.definition.is_empty() {
        return Err(msg!("err.view.definitionEmpty", "视图的查询不能为空"));
    }
    let allowed = |value: &str, list: &[&str]| value.is_empty() || list.contains(&value);
    for (value, list) in [
        (v.algorithm.as_str(), &ALGORITHMS[..]),
        (v.security.as_str(), &SECURITY[..]),
        (v.check_option.as_str(), &CHECK_OPTIONS[..]),
    ] {
        if !allowed(value, list) {
            return Err(msg!(
                "err.view.optionInvalid",
                "视图选项无效：{value}",
                value
            ));
        }
    }
    Ok(())
}

fn create(scope: Scope, v: &ViewDef, name: &str, replace: bool) -> String {
    let mut s = String::from(if replace && scope.kind == DbKind::Mssql {
        "ALTER "
    } else {
        "CREATE "
    });
    if replace && scope.kind != DbKind::Mssql {
        s.push_str("OR REPLACE ");
    }
    if scope.kind == DbKind::Mysql {
        if !v.algorithm.is_empty() {
            s.push_str(&format!("ALGORITHM = {} ", v.algorithm));
        }
        if !v.definer.is_empty() {
            s.push_str(&format!("DEFINER = {} ", v.definer));
        }
        if !v.security.is_empty() {
            s.push_str(&format!("SQL SECURITY {} ", v.security));
        }
    }
    s.push_str(&format!("VIEW {}", scope.name(name)));
    if !v.columns.is_empty() {
        s.push_str(&format!(" ({})", v.columns));
    }
    if scope.kind == DbKind::Postgres && !v.options.is_empty() {
        s.push_str(&format!(" WITH ({})", v.options));
    }
    // SCHEMABINDING、ENCRYPTION、VIEW_METADATA。
    if scope.kind == DbKind::Mssql && !v.options.is_empty() {
        s.push_str(&format!(" WITH {}", v.options));
    }
    s.push_str(&format!(" AS\n{}", v.definition));
    if (scope.kind.plsql() || scope.kind == DbKind::Mssql) && !v.check_option.is_empty() {
        s.push_str("\nWITH CHECK OPTION");
    } else if scope.kind != DbKind::Sqlite && !v.check_option.is_empty() {
        s.push_str(&format!("\nWITH {} CHECK OPTION", v.check_option));
    }
    s
}

/// 新建视图（old 为空）或修改视图要执行的语句，没有修改时为空。
/// SQLite 不能替换视图，要先删除再新建，删除时视图上的触发器也会删除，由 sqlite_triggers 重新创建。
pub fn view_statements(
    scope: Scope,
    old: Option<&ViewDef>,
    new: &ViewDef,
    sqlite_triggers: &[String],
) -> R<Vec<String>> {
    let new = normalized(new);
    validate(&new)?;
    let Some(old) = old.map(normalized) else {
        return Ok(vec![create(scope, &new, &new.name, false)]);
    };
    if old == new {
        return Ok(Vec::new());
    }
    let renamed = old.name != new.name;
    let mut out = Vec::new();
    match scope.kind {
        DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => {
            out.push(format!("DROP VIEW {}", scope.name(&old.name)));
            out.push(create(scope, &new, &new.name, false));
            for trigger in sqlite_triggers {
                let sql = if renamed {
                    retarget_trigger(trigger, &scope.kind.quote_ident(&new.name))
                        .ok_or_else(|| msg!("err.view.triggerRewrite", "无法改写视图上的触发器"))?
                } else {
                    trigger.clone()
                };
                out.push(sql);
            }
        }
        // Oracle 的 RENAME 只能改自己模式里的视图，达梦的视图不能改名，SQL Server 改名后保存的定义还是原来的名称：
        // 用新名称建好再删除原来的。
        DbKind::Oracle | DbKind::Dameng | DbKind::Mssql if renamed => {
            out.push(create(scope, &new, &new.name, false));
            out.push(format!("DROP VIEW {}", scope.name(&old.name)));
        }
        DbKind::Mysql
        | DbKind::Postgres
        | DbKind::Oracle
        | DbKind::Dameng
        | DbKind::Mssql
        | DbKind::Clickhouse => {
            // 先在原名上替换，失败时什么都没改；再改名。
            let changed = ViewDef {
                name: old.name.clone(),
                ..new.clone()
            } != old;
            if changed {
                out.push(create(scope, &new, &old.name, true));
            }
            if renamed {
                out.push(match scope.kind {
                    DbKind::Mysql => format!(
                        "RENAME TABLE {} TO {}",
                        scope.name(&old.name),
                        scope.name(&new.name)
                    ),
                    _ => format!(
                        "ALTER VIEW {} RENAME TO {}",
                        scope.name(&old.name),
                        scope.kind.quote_ident(&new.name)
                    ),
                });
            }
        }
    }
    Ok(out)
}

/// SQLite 的 `CREATE TRIGGER ... ON 表名 ...` 换成新的表名（已加引号）。
pub(crate) fn retarget_trigger(sql: &str, new_name: &str) -> Option<String> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let mut t = lx.next()?.2;
    if t.is("TEMP") || t.is("TEMPORARY") {
        t = lx.next()?.2;
    }
    if !t.is("TRIGGER") {
        return None;
    }
    lx.if_not_exists()?;
    lx.name()?;
    while !lx.next()?.2.is("ON") {}
    let (start, end, _) = lx.name()?;
    Some(format!("{}{new_name}{}", &sql[..start], &sql[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(kind: DbKind) -> Scope<'static> {
        Scope {
            kind,
            database: if kind == DbKind::Sqlite {
                "main"
            } else {
                "shop"
            },
            schema: "public",
        }
    }

    #[test]
    fn parses_views() {
        let v = parse_create_view(
            "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v_a` AS \
             select `shop`.`t`.`id` AS `id` from `shop`.`t` WITH CASCADED CHECK OPTION",
        )
        .unwrap();
        assert_eq!(v.name, "v_a");
        assert_eq!(v.algorithm, "UNDEFINED");
        assert_eq!(v.definer, "`root`@`%`");
        assert_eq!(v.security, "DEFINER");
        assert_eq!(v.check_option, "CASCADED");
        assert_eq!(
            v.definition,
            "select `shop`.`t`.`id` AS `id` from `shop`.`t`"
        );

        let v = parse_create_view(
            "create view if not exists main.\"v b\" (x, \"y(z\") as\n  SELECT 1, 2 -- 注释\n;",
        )
        .unwrap();
        assert_eq!(v.name, "v b");
        assert_eq!(v.columns, "x, \"y(z\"");
        assert_eq!(v.definition, "SELECT 1, 2 -- 注释");
        assert_eq!(v.check_option, "");

        let v =
            parse_create_view("CREATE VIEW v AS SELECT a FROM t WITH LOCAL CHECK OPTION").unwrap();
        assert_eq!(
            (v.definition.as_str(), v.check_option.as_str()),
            ("SELECT a FROM t", "LOCAL")
        );
        let v = parse_create_view("CREATE VIEW v AS SELECT 'option' AS check_option").unwrap();
        assert_eq!(v.definition, "SELECT 'option' AS check_option");
        assert!(parse_create_view("CREATE TABLE t (a int)").is_none());
    }

    #[test]
    fn creates_and_replaces() {
        let v = ViewDef {
            name: "v".into(),
            definition: "SELECT id FROM t;".into(),
            check_option: "local".into(),
            algorithm: "MERGE".into(),
            ..Default::default()
        };
        assert_eq!(
            view_statements(scope(DbKind::Mysql), None, &v, &[]).unwrap(),
            vec![
                "CREATE ALGORITHM = MERGE VIEW `shop`.`v` AS\nSELECT id FROM t\nWITH LOCAL CHECK OPTION"
            ]
        );
        assert_eq!(
            view_statements(scope(DbKind::Postgres), None, &v, &[]).unwrap(),
            vec!["CREATE VIEW \"public\".\"v\" AS\nSELECT id FROM t\nWITH LOCAL CHECK OPTION"]
        );
        assert_eq!(
            view_statements(scope(DbKind::Sqlite), None, &v, &[]).unwrap(),
            vec!["CREATE VIEW \"v\" AS\nSELECT id FROM t"]
        );
        // 只改名
        let renamed = ViewDef {
            name: "w".into(),
            ..v.clone()
        };
        assert_eq!(
            view_statements(scope(DbKind::Postgres), Some(&v), &renamed, &[]).unwrap(),
            vec!["ALTER VIEW \"public\".\"v\" RENAME TO \"w\""]
        );
        // 改查询和名称：先替换再改名
        let both = ViewDef {
            definition: "SELECT 1".into(),
            ..renamed
        };
        assert_eq!(
            view_statements(scope(DbKind::Mysql), Some(&v), &both, &[]).unwrap(),
            vec![
                "CREATE OR REPLACE ALGORITHM = MERGE VIEW `shop`.`v` AS\nSELECT 1\nWITH LOCAL CHECK OPTION",
                "RENAME TABLE `shop`.`v` TO `shop`.`w`",
            ]
        );
        let triggers = [
            "CREATE TRIGGER tr INSTEAD OF UPDATE OF a, b ON \"v\" BEGIN SELECT 1; END".to_string(),
        ];
        assert_eq!(
            view_statements(scope(DbKind::Sqlite), Some(&v), &both, &triggers).unwrap(),
            vec![
                "DROP VIEW \"v\"",
                "CREATE VIEW \"w\" AS\nSELECT 1",
                "CREATE TRIGGER tr INSTEAD OF UPDATE OF a, b ON \"w\" BEGIN SELECT 1; END",
            ]
        );
        // 只有空白和分号不同算没有修改
        let same = ViewDef {
            definition: " SELECT id FROM t ".into(),
            check_option: "LOCAL".into(),
            ..v.clone()
        };
        assert!(
            view_statements(scope(DbKind::Mysql), Some(&v), &same, &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_invalid() {
        let v = ViewDef {
            name: "v".into(),
            definition: "SELECT 1".into(),
            ..Default::default()
        };
        let err = |v: &ViewDef| {
            view_statements(scope(DbKind::Mysql), None, v, &[])
                .unwrap_err()
                .i18n
        };
        assert_eq!(
            err(&ViewDef {
                name: " ".into(),
                ..v.clone()
            }),
            "err.view.nameEmpty"
        );
        assert_eq!(
            err(&ViewDef {
                definition: ";".into(),
                ..v.clone()
            }),
            "err.view.definitionEmpty"
        );
        assert_eq!(
            err(&ViewDef {
                security: "x; DROP".into(),
                ..v.clone()
            }),
            "err.view.optionInvalid"
        );
    }
}
