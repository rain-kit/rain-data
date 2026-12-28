//! 对象管理的语句：删除对象，重命名、清空、截断、复制表，新建和删除数据库、模式，表维护。

use serde::Deserialize;

use super::lexer::Lexer;
use super::split::split;
use crate::core::db::{DbKind, ObjRef, ObjectKind};

/// MySQL 的表维护操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Maintain {
    Analyze,
    Check,
    Optimize,
    Repair,
}

impl Maintain {
    /// 只读取或更新统计信息，只读连接上也可以执行。
    pub fn read_only(self) -> bool {
        matches!(self, Maintain::Analyze | Maintain::Check)
    }
}

/// 对象所在的位置：数据库类型、数据库、模式。
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    pub kind: DbKind,
    pub database: &'a str,
    pub schema: &'a str,
}

impl Scope<'_> {
    /// 带库名或模式名的对象名。
    pub fn name(&self, name: &str) -> String {
        self.kind.qualified(self.database, self.schema, name)
    }

    fn quote(&self, name: &str) -> String {
        self.kind.quote_ident(name)
    }

    /// 删除对象，数据库没有这种对象时返回 None。
    pub fn drop_object(&self, obj: &ObjRef) -> Option<String> {
        use DbKind::{Clickhouse, Dameng, Mssql, Mysql, Oracle, Postgres};
        use ObjectKind::*;
        let name = self.name(&obj.name);
        Some(match (obj.kind, self.kind) {
            (Table, _) => format!("DROP TABLE {name}"),
            (View, _) => format!("DROP VIEW {name}"),
            (MaterializedView, Postgres | Oracle | Dameng) => {
                format!("DROP MATERIALIZED VIEW {name}")
            }
            (MaterializedView, Clickhouse) => format!("DROP VIEW {name}"),
            (Dictionary, Clickhouse) => format!("DROP DICTIONARY {name}"),
            (Function, Postgres) => format!("DROP FUNCTION {name}({})", obj.args),
            (Procedure, Postgres) => format!("DROP PROCEDURE {name}({})", obj.args),
            (Function, Mysql | Oracle | Dameng | Mssql) => format!("DROP FUNCTION {name}"),
            (Procedure, Mysql | Oracle | Dameng | Mssql) => {
                format!("DROP PROCEDURE {name}")
            }
            (Trigger, Postgres) => format!(
                "DROP TRIGGER {} ON {}",
                self.quote(&obj.name),
                self.name(&obj.table)
            ),
            (Trigger, _) => format!("DROP TRIGGER {name}"),
            (Event, Mysql) => format!("DROP EVENT {name}"),
            (Sequence, Postgres | Mysql | Oracle | Dameng | Mssql) => {
                format!("DROP SEQUENCE {name}")
            }
            (Package, Oracle | Dameng) => format!("DROP PACKAGE {name}"),
            (Type, Oracle | Dameng | Mssql) => format!("DROP TYPE {name}"),
            (Synonym, Mssql) => format!("DROP SYNONYM {name}"),
            (Synonym, Oracle | Dameng) => super::plsql::drop_synonym(*self, &obj.name, &obj.args),
            _ => return None,
        })
    }

    /// 重命名表，新表在同一个数据库（模式）里。
    pub fn rename_table(&self, from: &str, to: &str) -> String {
        match self.kind {
            DbKind::Mysql | DbKind::Clickhouse => {
                format!("RENAME TABLE {} TO {}", self.name(from), self.name(to))
            }
            DbKind::Mssql => super::design::mssql::rename(&self.name(from), to, "OBJECT"),
            _ => format!(
                "ALTER TABLE {} RENAME TO {}",
                self.name(from),
                self.quote(to)
            ),
        }
    }

    /// 截断表，SQLite 没有 TRUNCATE，返回 None。
    pub fn truncate(&self, table: &str) -> Option<String> {
        (self.kind != DbKind::Sqlite).then(|| format!("TRUNCATE TABLE {}", self.name(table)))
    }

    /// 清空表：逐行删除，会触发触发器，自增值不重置。
    pub fn empty(&self, table: &str) -> String {
        // ClickHouse 的 DELETE 必须有 WHERE，整张表清空和截断是一回事。
        if self.kind == DbKind::Clickhouse {
            return format!("TRUNCATE TABLE {}", self.name(table));
        }
        format!("DELETE FROM {}", self.name(table))
    }

    /// 复制表的结构，columns 不为空时把这些列的数据也复制过去（生成列不能写入，由调用方去掉）。
    /// SQLite 要传入原表的定义（CREATE TABLE 和 CREATE INDEX），无法改写时返回 None。
    /// Oracle 的 CREATE TABLE AS SELECT 不带主键、默认值和索引，由 [`super::design::copy_table`] 生成。
    pub fn copy_table(
        &self,
        from: &str,
        to: &str,
        columns: &[String],
        sqlite_ddl: &str,
    ) -> Option<Vec<String>> {
        let (src, dst) = (self.name(from), self.name(to));
        let cols = columns
            .iter()
            .map(|c| self.quote(c))
            .collect::<Vec<_>>()
            .join(", ");
        let insert = |overriding: &str| {
            format!("INSERT INTO {dst} ({cols}){overriding} SELECT {cols} FROM {src}")
        };
        let mut out = Vec::new();
        match self.kind {
            DbKind::Mysql => {
                out.push(format!("CREATE TABLE {dst} LIKE {src}"));
                if !columns.is_empty() {
                    out.push(insert(""));
                }
            }
            DbKind::Postgres => {
                out.push(format!("CREATE TABLE {dst} (LIKE {src} INCLUDING ALL)"));
                if !columns.is_empty() {
                    out.push(insert(" OVERRIDING SYSTEM VALUE"));
                }
            }
            // 引擎、排序键和索引都一样。
            DbKind::Clickhouse => {
                out.push(format!("CREATE TABLE {dst} AS {src}"));
                if !columns.is_empty() {
                    out.push(insert(""));
                }
            }
            DbKind::Oracle | DbKind::Dameng | DbKind::Mssql => return None,
            DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => {
                let stmts: Vec<&str> = split(sqlite_ddl, DbKind::Sqlite)
                    .iter()
                    .map(|s| s.text(sqlite_ddl))
                    .collect();
                let (table, indexes) = stmts.split_first()?;
                out.push(rename_create_table(table, &dst)?);
                if !columns.is_empty() {
                    out.push(insert(""));
                }
                for idx in indexes {
                    out.push(rename_create_index(idx, self, from, to)?);
                }
            }
        }
        Some(out)
    }

    /// PostgreSQL 复制数据后，新表标识列的序列还从 1 开始，设到最大值之后。
    pub fn reset_identity(&self, table: &str, columns: &[String]) -> Vec<String> {
        if self.kind != DbKind::Postgres {
            return Vec::new();
        }
        let t = self.name(table);
        let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
        columns
            .iter()
            .map(|c| {
                format!(
                    "SELECT setval(pg_get_serial_sequence({}, {}), COALESCE(MAX({}), 0) + 1, false) FROM {t}",
                    lit(&t),
                    lit(c),
                    self.quote(c)
                )
            })
            .collect()
    }

    /// 表维护（MySQL），多张表一起执行。
    pub fn maintain(&self, tables: &[String], op: Maintain) -> String {
        let verb = match op {
            Maintain::Analyze => "ANALYZE",
            Maintain::Check => "CHECK",
            Maintain::Optimize => "OPTIMIZE",
            Maintain::Repair => "REPAIR",
        };
        let names: Vec<String> = tables.iter().map(|t| self.name(t)).collect();
        format!("{verb} TABLE {}", names.join(", "))
    }
}

/// 字符集、排序规则这类选项只允许字母、数字和 `_-.`，避免拼进语句时出问题。
fn valid_option(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// 新建数据库。charset、collation 可以为空；含有不允许的字符时返回 None。
/// PostgreSQL 的区域放在字符串里，Windows 上的区域名带空格和括号（如 `Chinese (Simplified)_China.936`），只排除引号和控制字符。
pub fn create_database(kind: DbKind, name: &str, charset: &str, collation: &str) -> Option<String> {
    let (charset, collation) = (charset.trim(), collation.trim());
    let valid_locale = |s: &str| !s.chars().any(|c| c == '\'' || c == '\\' || c.is_control());
    let collation_ok = if kind == DbKind::Postgres {
        valid_locale(collation)
    } else {
        valid_option(collation)
    };
    if !valid_option(charset) || !collation_ok {
        return None;
    }
    let mut sql = format!("CREATE DATABASE {}", kind.quote_ident(name));
    match kind {
        DbKind::Clickhouse => {}
        DbKind::Mssql => {
            if !collation.is_empty() {
                sql.push_str(&format!(" COLLATE {collation}"));
            }
        }
        DbKind::Mysql => {
            if !charset.is_empty() {
                sql.push_str(&format!(" CHARACTER SET {charset}"));
            }
            if !collation.is_empty() {
                sql.push_str(&format!(" COLLATE {collation}"));
            }
        }
        DbKind::Postgres => {
            if !charset.is_empty() {
                sql.push_str(&format!(" ENCODING '{charset}'"));
            }
            if !collation.is_empty() {
                sql.push_str(&format!(" LC_COLLATE '{collation}' LC_CTYPE '{collation}'"));
            }
            // 编码、区域和 template1 不同时，只能从 template0 复制。
            if !charset.is_empty() || !collation.is_empty() {
                sql.push_str(" TEMPLATE template0");
            }
        }
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Oracle
        | DbKind::Dameng => return None,
    }
    Some(sql)
}

pub fn drop_database(kind: DbKind, name: &str) -> String {
    format!("DROP DATABASE {}", kind.quote_ident(name))
}

pub fn create_schema(kind: DbKind, name: &str) -> String {
    format!("CREATE SCHEMA {}", kind.quote_ident(name))
}

/// cascade 时连同模式里的对象一起删除，SQL Server 没有这个选项。
pub fn drop_schema(kind: DbKind, name: &str, cascade: bool) -> String {
    let cascade = if cascade && kind != DbKind::Mssql {
        " CASCADE"
    } else {
        ""
    };
    format!("DROP SCHEMA {}{cascade}", kind.quote_ident(name))
}

// ---------- 改写 SQLite 的 CREATE 语句 ----------

/// `CREATE [TEMP] TABLE [IF NOT EXISTS] 名称 ...` 换成新的表名（已加引号）。
fn rename_create_table(sql: &str, new_name: &str) -> Option<String> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let mut t = lx.next()?.2;
    if t.is("TEMP") || t.is("TEMPORARY") {
        t = lx.next()?.2;
    }
    if !t.is("TABLE") {
        return None;
    }
    lx.if_not_exists()?;
    let (start, end, _) = lx.name()?;
    Some(format!("{}{new_name}{}", &sql[..start], &sql[end..]))
}

/// `CREATE [UNIQUE] INDEX [IF NOT EXISTS] 索引名 ON 表名 ...` 换成新的索引名和表名。
/// 索引名里有原表名时替换成新表名，否则在前面加上新表名，避免和原表的索引重名。
fn rename_create_index(sql: &str, scope: &Scope, from: &str, to: &str) -> Option<String> {
    let mut lx = Lexer::new(sql);
    if !lx.next()?.2.is("CREATE") {
        return None;
    }
    let mut t = lx.next()?.2;
    if t.is("UNIQUE") {
        t = lx.next()?.2;
    }
    if !t.is("INDEX") {
        return None;
    }
    lx.if_not_exists()?;
    let (i_start, i_end, index) = lx.name()?;
    if !lx.next()?.2.is("ON") {
        return None;
    }
    let (t_start, t_end, _) = lx.name()?;
    let new_index = if index.contains(from) {
        index.replacen(from, to, 1)
    } else {
        format!("{to}_{index}")
    };
    Some(format!(
        "{}{}{}{}{}",
        &sql[..i_start],
        scope.name(&new_index),
        &sql[i_end..t_start],
        scope.kind.quote_ident(to),
        &sql[t_end..]
    ))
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

    fn obj(kind: ObjectKind, name: &str) -> ObjRef {
        ObjRef {
            kind,
            name: name.into(),
            table: String::new(),
            args: String::new(),
        }
    }

    #[test]
    fn drop_statements() {
        let my = scope(DbKind::Mysql);
        let pg = scope(DbKind::Postgres);
        let lite = scope(DbKind::Sqlite);
        assert_eq!(
            my.drop_object(&obj(ObjectKind::Table, "t")).unwrap(),
            "DROP TABLE `shop`.`t`"
        );
        assert_eq!(
            my.drop_object(&obj(ObjectKind::Event, "e")).unwrap(),
            "DROP EVENT `shop`.`e`"
        );
        let mut f = obj(ObjectKind::Function, "f");
        f.args = "a integer, text".into();
        assert_eq!(
            pg.drop_object(&f).unwrap(),
            "DROP FUNCTION \"public\".\"f\"(a integer, text)"
        );
        let mut tr = obj(ObjectKind::Trigger, "tr");
        tr.table = "t".into();
        assert_eq!(
            pg.drop_object(&tr).unwrap(),
            "DROP TRIGGER \"tr\" ON \"public\".\"t\""
        );
        assert_eq!(
            Scope {
                database: "main",
                ..lite
            }
            .drop_object(&tr)
            .unwrap(),
            "DROP TRIGGER \"tr\""
        );
        assert!(lite.drop_object(&obj(ObjectKind::Sequence, "s")).is_none());
        assert!(
            my.drop_object(&obj(ObjectKind::MaterializedView, "m"))
                .is_none()
        );
    }

    #[test]
    fn table_statements() {
        let my = scope(DbKind::Mysql);
        let pg = scope(DbKind::Postgres);
        assert_eq!(
            my.rename_table("a", "b"),
            "RENAME TABLE `shop`.`a` TO `shop`.`b`"
        );
        assert_eq!(
            pg.rename_table("a", "b"),
            "ALTER TABLE \"public\".\"a\" RENAME TO \"b\""
        );
        assert_eq!(pg.truncate("a").unwrap(), "TRUNCATE TABLE \"public\".\"a\"");
        assert!(scope(DbKind::Sqlite).truncate("a").is_none());
        assert_eq!(my.empty("a"), "DELETE FROM `shop`.`a`");
        assert_eq!(
            my.maintain(&["a".into(), "b".into()], Maintain::Optimize),
            "OPTIMIZE TABLE `shop`.`a`, `shop`.`b`"
        );
    }

    #[test]
    fn copy_mysql_and_postgres() {
        let cols = vec!["id".to_string(), "name".to_string()];
        assert_eq!(
            scope(DbKind::Mysql)
                .copy_table("a", "b", &cols, "")
                .unwrap(),
            vec![
                "CREATE TABLE `shop`.`b` LIKE `shop`.`a`",
                "INSERT INTO `shop`.`b` (`id`, `name`) SELECT `id`, `name` FROM `shop`.`a`",
            ]
        );
        assert_eq!(
            scope(DbKind::Postgres)
                .copy_table("a", "b", &[], "")
                .unwrap(),
            vec!["CREATE TABLE \"public\".\"b\" (LIKE \"public\".\"a\" INCLUDING ALL)"]
        );
        assert_eq!(
            scope(DbKind::Postgres)
                .copy_table("a", "b", &cols, "")
                .unwrap()[1],
            "INSERT INTO \"public\".\"b\" (\"id\", \"name\") OVERRIDING SYSTEM VALUE \
             SELECT \"id\", \"name\" FROM \"public\".\"a\""
        );
    }

    #[test]
    fn identity_after_copy() {
        assert_eq!(
            scope(DbKind::Postgres).reset_identity("b", &["id".into()]),
            vec![
                "SELECT setval(pg_get_serial_sequence('\"public\".\"b\"', 'id'), COALESCE(MAX(\"id\"), 0) + 1, false) FROM \"public\".\"b\""
            ]
        );
        assert!(
            scope(DbKind::Mysql)
                .reset_identity("b", &["id".into()])
                .is_empty()
        );
    }

    #[test]
    fn copy_sqlite() {
        let lite = Scope {
            kind: DbKind::Sqlite,
            database: "main",
            schema: "",
        };
        let ddl = "CREATE TABLE IF NOT EXISTS \"order item\" (id INTEGER PRIMARY KEY, \"a(b\" TEXT);\n\
                   CREATE UNIQUE INDEX \"order item_a\" ON \"order item\" (\"a(b\");\n\
                   CREATE INDEX /* c */ idx2 ON [order item] (id DESC);";
        let out = lite
            .copy_table("order item", "copy", &["id".into()], ddl)
            .unwrap();
        assert_eq!(
            out,
            vec![
                "CREATE TABLE IF NOT EXISTS \"copy\" (id INTEGER PRIMARY KEY, \"a(b\" TEXT)",
                "INSERT INTO \"copy\" (\"id\") SELECT \"id\" FROM \"order item\"",
                "CREATE UNIQUE INDEX \"copy_a\" ON \"copy\" (\"a(b\")",
                "CREATE INDEX /* c */ \"copy_idx2\" ON \"copy\" (id DESC)",
            ]
        );
        assert_eq!(
            rename_create_table("create temp table aux.t(x)", "\"n\"").unwrap(),
            "create temp table \"n\"(x)"
        );
        assert!(rename_create_table("CREATE VIEW v AS SELECT 1", "\"n\"").is_none());
        assert!(lite.copy_table("a", "b", &[], "").is_none());
    }

    #[test]
    fn databases_and_schemas() {
        assert_eq!(
            create_database(DbKind::Mysql, "a`b", "utf8mb4", "utf8mb4_bin").unwrap(),
            "CREATE DATABASE `a``b` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"
        );
        assert_eq!(
            create_database(DbKind::Postgres, "x", "", "").unwrap(),
            "CREATE DATABASE \"x\""
        );
        assert_eq!(
            create_database(DbKind::Postgres, "x", "UTF8", "C.UTF-8").unwrap(),
            "CREATE DATABASE \"x\" ENCODING 'UTF8' LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8' TEMPLATE template0"
        );
        assert_eq!(
            create_database(DbKind::Postgres, "x", "", "Chinese (Simplified)_China.936").unwrap(),
            "CREATE DATABASE \"x\" LC_COLLATE 'Chinese (Simplified)_China.936' LC_CTYPE 'Chinese (Simplified)_China.936' TEMPLATE template0"
        );
        assert!(create_database(DbKind::Postgres, "x", "", "a'b").is_none());
        assert!(create_database(DbKind::Mysql, "x", "", "a b").is_none());
        assert!(create_database(DbKind::Mysql, "x", "utf8'; DROP", "").is_none());
        assert_eq!(drop_database(DbKind::Mysql, "x"), "DROP DATABASE `x`");
        assert_eq!(create_schema(DbKind::Postgres, "s"), "CREATE SCHEMA \"s\"");
        assert_eq!(
            drop_schema(DbKind::Postgres, "s", true),
            "DROP SCHEMA \"s\" CASCADE"
        );
    }
}
