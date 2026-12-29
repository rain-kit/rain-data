//! 表设计器生成的语句：按表结构模型生成 CREATE TABLE，比较修改前后的模型生成 ALTER TABLE。
//! SQLite 的 ALTER TABLE 能力有限，改了列或约束时“建新表 → 复制数据 → 删旧表 → 改名”。

pub mod mssql;

use super::clickhouse;
use super::ddl::Scope;
use super::lexer::{Lexer, Tok};
use super::lint::token::{T, scan};
use super::partition;
use crate::core::db::DbKind;
use crate::core::schema::{CheckDef, ColumnDef, ForeignKeyDef, IndexDef, IndexPart, TableDef};
use crate::i18n::Msg;

type R<T> = Result<T, Msg>;

/// SQLite 重建表的第一条语句，执行时据此关闭外键检查。
pub const SQLITE_REBUILD: &str = "PRAGMA legacy_alter_table = ON";

/// SQLite 的默认值是表达式时要加括号；读出来的定义（`PRAGMA table_xinfo`）不带括号。
fn sqlite_default(expr: &str) -> String {
    let e = expr.trim();
    let s = scan(e, DbKind::Sqlite);
    let n = s.toks.len();
    let signed = n == 2 && (s.punct(0, '-') || s.punct(0, '+')) && s.toks[1].t == T::Num;
    let wrapped = n > 1 && s.punct(0, '(') && s.matching(0) == n - 1;
    if n <= 1 || signed || wrapped || s.unclosed.is_some() {
        e.to_string()
    } else {
        format!("({e})")
    }
}

/// 检查表定义：名称不能为空或重复，引用的列要存在，外键的列和引用的列一一对应。
pub fn validate(kind: DbKind, t: &TableDef) -> R<()> {
    if t.name.trim().is_empty() {
        return Err(msg!("err.design.tableNameEmpty", "表名不能为空"));
    }
    if t.columns.is_empty() {
        return Err(msg!("err.design.noColumns", "至少要有一列"));
    }
    let mut seen: Vec<String> = Vec::new();
    for (i, c) in t.columns.iter().enumerate() {
        let name = c.name.trim();
        if name.is_empty() {
            return Err(msg!(
                "err.design.columnNameEmpty",
                "第 {n} 列没有名称",
                n = i + 1
            ));
        }
        if seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            return Err(msg!("err.design.columnDuplicate", "列名 {name} 重复", name));
        }
        seen.push(name.to_string());
        // SQLite 的列可以没有类型，SQL Server 计算列的类型由表达式决定。
        let untyped =
            kind == DbKind::Sqlite || (kind == DbKind::Mssql && !c.generated.trim().is_empty());
        if c.data_type.trim().is_empty() && !untyped {
            return Err(msg!("err.design.typeEmpty", "列 {name} 没有类型", name));
        }
    }
    let known = |n: &String| seen.iter().any(|s| s == n);
    let unknown = |list: &[String]| list.iter().find(|n| !known(n)).cloned();
    if let Some(name) = unknown(&t.primary_key) {
        return Err(msg!(
            "err.design.unknownColumn",
            "引用了不存在的列 {name}",
            name
        ));
    }
    for (i, idx) in t.indexes.iter().enumerate() {
        // SQLite 没有命名的 UNIQUE 约束没有名称。
        if idx.name.trim().is_empty() && !idx.constraint {
            return Err(msg!(
                "err.design.indexNameEmpty",
                "第 {n} 个索引没有名称",
                n = i + 1
            ));
        }
        if idx.columns.is_empty() {
            return Err(msg!(
                "err.design.indexNoColumns",
                "索引 {name} 没有选择列",
                name = &idx.name
            ));
        }
        let cols: Vec<String> = idx
            .columns
            .iter()
            .filter(|p| p.expr.is_empty())
            .map(|p| p.column.clone())
            .collect();
        if let Some(name) = unknown(&cols) {
            return Err(msg!(
                "err.design.unknownColumn",
                "引用了不存在的列 {name}",
                name
            ));
        }
    }
    for (i, fk) in t.foreign_keys.iter().enumerate() {
        if fk.columns.is_empty()
            || fk.ref_table.trim().is_empty()
            || fk.columns.len() != fk.ref_columns.len()
        {
            return Err(msg!(
                "err.design.fkIncomplete",
                "第 {n} 个外键要选择列和引用的表，并且列和引用的列一一对应",
                n = i + 1
            ));
        }
        if let Some(name) = unknown(&fk.columns) {
            return Err(msg!(
                "err.design.unknownColumn",
                "引用了不存在的列 {name}",
                name
            ));
        }
    }
    for (i, ck) in t.checks.iter().enumerate() {
        if ck.expr.trim().is_empty() {
            return Err(msg!(
                "err.design.checkEmpty",
                "第 {n} 个检查约束没有条件",
                n = i + 1
            ));
        }
    }
    Ok(())
}

/// 字符串字面量。MySQL 默认把反斜杠当转义符，也要重复一次。
fn literal(kind: DbKind, s: &str) -> String {
    let s = if kind == DbKind::Mysql {
        s.replace('\\', "\\\\")
    } else {
        s.to_string()
    };
    format!("'{}'", s.replace('\'', "''"))
}

struct Gen<'a> {
    scope: Scope<'a>,
    /// 结构同步：索引带着读取时的定义（sql）时按它创建，比较时也比较定义里列以外的部分。
    index_sql: bool,
}

impl Gen<'_> {
    fn kind(&self) -> DbKind {
        self.scope.kind
    }

    fn q(&self, name: &str) -> String {
        self.scope.kind.quote_ident(name)
    }

    fn list(&self, names: &[String]) -> String {
        names
            .iter()
            .map(|n| self.q(n))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// 列定义。inline_pk 时（SQLite 的自增主键）写成 `PRIMARY KEY AUTOINCREMENT`。
    fn column(&self, c: &ColumnDef, inline_pk: bool) -> String {
        let mut s = self.q(c.name.trim());
        let ty = c.data_type.trim();
        if !ty.is_empty() {
            s.push(' ');
            s.push_str(ty);
        }
        let generated = !c.generated.trim().is_empty();
        let gen_clause = || {
            format!(
                " GENERATED ALWAYS AS ({}) {}",
                c.generated.trim(),
                if c.stored { "STORED" } else { "VIRTUAL" }
            )
        };
        match self.kind() {
            DbKind::Mssql => return mssql::column(self, c),
            DbKind::Mysql => {
                if !c.charset.is_empty() {
                    s.push_str(&format!(" CHARACTER SET {}", c.charset));
                }
                if !c.collation.is_empty() {
                    s.push_str(&format!(" COLLATE {}", c.collation));
                }
                if generated {
                    s.push_str(&gen_clause());
                }
                s.push_str(if c.not_null { " NOT NULL" } else { " NULL" });
                if !generated && !c.default.trim().is_empty() {
                    s.push_str(&format!(" DEFAULT {}", c.default.trim()));
                }
                if !c.on_update.trim().is_empty() {
                    s.push_str(&format!(" ON UPDATE {}", c.on_update.trim()));
                }
                if c.auto_increment {
                    s.push_str(" AUTO_INCREMENT");
                }
                if !c.comment.is_empty() {
                    s.push_str(&format!(" COMMENT {}", literal(DbKind::Mysql, &c.comment)));
                }
            }
            DbKind::Postgres => {
                if !c.collation.is_empty() {
                    s.push_str(&format!(" COLLATE {}", self.q(&c.collation)));
                }
                if c.auto_increment {
                    s.push_str(&format!(" GENERATED {} AS IDENTITY", identity(c)));
                } else if generated {
                    s.push_str(&gen_clause());
                }
                if c.not_null {
                    s.push_str(" NOT NULL");
                }
                if !generated && !c.auto_increment && !c.default.trim().is_empty() {
                    s.push_str(&format!(" DEFAULT {}", c.default.trim()));
                }
            }
            DbKind::Oracle => {
                if c.auto_increment {
                    s.push_str(&format!(" GENERATED {} AS IDENTITY", identity(c)));
                } else if generated {
                    s.push_str(&gen_clause());
                } else if !c.default.trim().is_empty() {
                    s.push_str(&format!(" DEFAULT {}", c.default.trim()));
                }
                if c.not_null {
                    s.push_str(" NOT NULL");
                }
            }
            DbKind::Dameng => {
                if c.auto_increment {
                    s.push_str(&format!(" {}", dm_identity(c)));
                } else if generated {
                    s.push_str(&gen_clause());
                } else if !c.default.trim().is_empty() {
                    s.push_str(&format!(" DEFAULT {}", c.default.trim()));
                }
                if c.not_null {
                    s.push_str(" NOT NULL");
                }
            }
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => {
                if inline_pk {
                    s.push_str(" PRIMARY KEY AUTOINCREMENT");
                }
                if c.not_null {
                    s.push_str(" NOT NULL");
                }
                if !generated && !c.default.trim().is_empty() {
                    s.push_str(&format!(" DEFAULT {}", sqlite_default(&c.default)));
                }
                if !c.collation.is_empty() {
                    s.push_str(&format!(" COLLATE {}", c.collation));
                }
                if generated {
                    s.push_str(&gen_clause());
                }
            }
        }
        s
    }

    fn part(&self, p: &IndexPart) -> String {
        let mut s = if p.expr.trim().is_empty() {
            let mut s = self.q(&p.column);
            if let (Some(n), DbKind::Mysql) = (p.length, self.kind()) {
                s.push_str(&format!("({n})"));
            }
            s
        } else {
            format!("({})", p.expr.trim())
        };
        if p.desc {
            s.push_str(" DESC");
        }
        s
    }

    fn parts(&self, idx: &IndexDef) -> String {
        idx.columns
            .iter()
            .map(|p| self.part(p))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn named(&self, name: &str) -> String {
        if name.trim().is_empty()
            || (self.kind().plsql() && generated_name(name))
            || (self.kind() == DbKind::Mssql && mssql::generated_name(name))
        {
            String::new()
        } else {
            format!("CONSTRAINT {} ", self.q(name.trim()))
        }
    }

    fn primary_key(&self, t: &TableDef) -> String {
        let name = if self.kind() == DbKind::Mysql {
            String::new()
        } else {
            self.named(&t.primary_key_name)
        };
        let cluster = if self.kind() == DbKind::Dameng && t.primary_key_cluster {
            "CLUSTER "
        } else {
            ""
        };
        // SQL Server 的主键默认是聚集的，不是时记在 primary_key_partition 里。
        if self.kind() == DbKind::Mssql {
            let sep = if t.primary_key_partition.is_empty() {
                ""
            } else {
                " "
            };
            return format!(
                "{name}PRIMARY KEY{sep}{} ({})",
                t.primary_key_partition,
                self.list(&t.primary_key)
            );
        }
        format!(
            "{name}{cluster}PRIMARY KEY ({}){}",
            self.list(&t.primary_key),
            self.using_index(&t.primary_key_partition)
        )
    }

    /// 达梦的唯一约束也可以是聚集的。
    fn unique(&self, idx: &IndexDef) -> &'static str {
        if self.kind() == DbKind::Dameng && idx.kind == "CLUSTER" {
            "CLUSTER UNIQUE"
        } else {
            "UNIQUE"
        }
    }

    /// SQL Server 的唯一约束，列可以倒序。
    fn unique_constraint(&self, idx: &IndexDef) -> String {
        let sep = if idx.kind.is_empty() { "" } else { " " };
        format!(
            "{}UNIQUE{sep}{} ({})",
            self.named(&idx.name),
            idx.kind,
            self.parts(idx)
        )
    }

    /// Oracle：主键和唯一约束的索引怎么分区。
    fn using_index(&self, partition: &str) -> String {
        if self.kind() == DbKind::Oracle && !partition.trim().is_empty() {
            format!(" USING INDEX {}", partition.trim())
        } else {
            String::new()
        }
    }

    fn foreign_key(&self, fk: &ForeignKeyDef) -> String {
        let table = match (self.kind(), fk.ref_schema.trim()) {
            (
                DbKind::Sqlite
                | DbKind::Redis
                | DbKind::Elasticsearch
                | DbKind::Opensearch
                | DbKind::Clickhouse,
                _,
            )
            | (_, "") => {
                if self.kind() == DbKind::Sqlite {
                    self.q(&fk.ref_table)
                } else {
                    self.scope.name(&fk.ref_table)
                }
            }
            (DbKind::Mysql | DbKind::Oracle | DbKind::Dameng, s) => {
                self.kind().qualified(s, "", &fk.ref_table)
            }
            (DbKind::Postgres | DbKind::Mssql, s) => self.kind().qualified("", s, &fk.ref_table),
        };
        let mut s = format!(
            "{}FOREIGN KEY ({}) REFERENCES {table} ({})",
            self.named(&fk.name),
            self.list(&fk.columns),
            self.list(&fk.ref_columns)
        );
        if !fk.on_delete.is_empty() {
            s.push_str(&format!(" ON DELETE {}", fk.on_delete));
        }
        if !fk.on_update.is_empty() {
            s.push_str(&format!(" ON UPDATE {}", fk.on_update));
        }
        s
    }

    fn check(&self, ck: &CheckDef) -> String {
        format!("{}CHECK ({})", self.named(&ck.name), ck.expr.trim())
    }

    /// MySQL 写在 CREATE TABLE 里或 ALTER TABLE ADD 后面的索引。
    fn mysql_index(&self, idx: &IndexDef) -> String {
        let kind = if !idx.kind.is_empty() {
            format!("{} ", idx.kind.to_ascii_uppercase())
        } else if idx.unique {
            "UNIQUE ".into()
        } else {
            String::new()
        };
        let mut s = format!("{kind}INDEX {} ({})", self.q(&idx.name), self.parts(idx));
        if !idx.method.is_empty() && idx.kind.is_empty() {
            s.push_str(&format!(" USING {}", idx.method.to_ascii_uppercase()));
        }
        s
    }

    /// PostgreSQL、SQLite、Oracle 单独的 CREATE INDEX。
    fn create_index(&self, table: &str, idx: &IndexDef) -> String {
        let unique = if self.kind() == DbKind::Mssql && idx.kind == "CLUSTERED" {
            if idx.unique {
                "UNIQUE CLUSTERED "
            } else {
                "CLUSTERED "
            }
        } else if idx.unique {
            "UNIQUE "
        } else if self.kind().plsql() && idx.kind == "BITMAP" {
            "BITMAP "
        } else if self.kind() == DbKind::Dameng && idx.kind == "CLUSTER" {
            "CLUSTER "
        } else {
            ""
        };
        let (name, on) = match self.kind() {
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => (self.scope.name(&idx.name), self.q(table)),
            DbKind::Oracle | DbKind::Dameng => (self.scope.name(&idx.name), self.scope.name(table)),
            _ => (self.q(&idx.name), self.scope.name(table)),
        };
        let using = if !idx.method.is_empty() && self.kind() == DbKind::Postgres {
            format!(" USING {}", idx.method)
        } else {
            String::new()
        };
        let partition = if self.kind().plsql() && !idx.partition.trim().is_empty() {
            format!(" {}", idx.partition.trim())
        } else {
            String::new()
        };
        format!(
            "CREATE {unique}INDEX {name} ON {on}{using} ({}){partition}",
            self.parts(idx)
        )
    }

    /// 按读取时的定义建索引；PostgreSQL 的定义换成这个范围里的表名和索引名。
    fn stored_index(&self, table: &str, idx: &IndexDef) -> String {
        let sql = idx.sql.trim().trim_end_matches(';').trim_end();
        match self.kind() {
            DbKind::Postgres => {
                pg_index_sql(sql, idx.unique, &self.q(&idx.name), &self.scope.name(table))
                    .unwrap_or_else(|| sql.to_string())
            }
            // 换成这个范围里的表名和索引名，列以外的部分照原来的。
            DbKind::Mssql if !mssql::verbatim(idx) => self.with_extra(table, idx),
            _ => sql.to_string(),
        }
    }

    /// 要新建的索引（PostgreSQL、SQLite）。
    fn new_index(&self, table: &str, idx: &IndexDef) -> String {
        // Oracle 的定义只有全文、空间这类索引才有，都按原来的定义建。
        let stored = self.index_sql || self.kind().plsql();
        if stored && self.kind() != DbKind::Mysql && !idx.sql.trim().is_empty() {
            self.stored_index(table, idx)
        } else if self.kind() == DbKind::Mssql && mssql::verbatim(idx) {
            idx.sql.trim().to_string()
        } else {
            self.with_extra(table, idx)
        }
    }

    /// 设计器里不能编辑的部分（WHERE、INCLUDE、WITH）按原来的定义保留。
    fn with_extra(&self, table: &str, idx: &IndexDef) -> String {
        let extra = index_extra(self.kind(), &idx.sql);
        let sep = if extra.is_empty() { "" } else { " " };
        format!("{}{sep}{extra}", self.create_index(table, idx))
    }

    /// PostgreSQL 分区上的索引建好后挂到父表的索引下面。
    fn attach_index(&self, idx: &IndexDef) -> Option<String> {
        (self.kind() == DbKind::Postgres && !idx.attach_to.is_empty()).then(|| {
            format!(
                "ALTER INDEX {} ATTACH PARTITION {}",
                self.scope.name(&idx.attach_to),
                self.scope.name(&idx.name)
            )
        })
    }

    /// 分区或继承的父表：同一模式的按范围加前缀，其他模式的已经带引号写全。
    fn parent(&self, name: &str) -> String {
        if name.starts_with('"') {
            name.to_string()
        } else {
            self.scope.name(name)
        }
    }

    /// 索引在修改前后是否相同（不看是否约束）。
    fn same_index(&self, a: &IndexDef, b: &IndexDef) -> bool {
        a.name == b.name
            && a.columns == b.columns
            && a.unique == b.unique
            && a.kind == b.kind
            && a.method == b.method
            && same_text(&a.partition, &b.partition)
            && (!self.index_sql
                || (index_tail(self.kind(), &a.sql) == index_tail(self.kind(), &b.sql)
                    && index_only(&a.sql) == index_only(&b.sql)
                    && a.attach_to == b.attach_to))
    }

    /// CREATE TABLE 的列和约束。SQLite 的单列自增主键写在列上，PostgreSQL 继承来的列不写。
    fn body(&self, t: &TableDef) -> Vec<String> {
        let inline_pk = self.kind() == DbKind::Sqlite
            && t.primary_key.len() == 1
            && t.columns
                .iter()
                .any(|c| c.name == t.primary_key[0] && c.auto_increment);
        let pg = self.kind() == DbKind::Postgres;
        let skip_inherited = pg && t.has_parent();
        let mut lines: Vec<String> = t
            .columns
            .iter()
            .filter(|c| !(skip_inherited && c.inherited))
            .map(|c| self.column(c, inline_pk && c.name == t.primary_key[0]))
            .collect();
        if !t.primary_key.is_empty() && !inline_pk {
            lines.push(self.primary_key(t));
        }
        for idx in &t.indexes {
            match self.kind() {
                DbKind::Mysql => lines.push(self.mysql_index(idx)),
                DbKind::Mssql if idx.constraint => lines.push(self.unique_constraint(idx)),
                _ if idx.constraint && idx.columns.iter().all(|p| p.expr.is_empty() && !p.desc) => {
                    let cols: Vec<String> = idx.columns.iter().map(|p| p.column.clone()).collect();
                    lines.push(format!(
                        "{}{} ({}){}",
                        self.named(&idx.name),
                        self.unique(idx),
                        self.list(&cols),
                        self.using_index(&idx.partition)
                    ));
                }
                _ => {}
            }
        }
        lines.extend(t.foreign_keys.iter().map(|f| self.foreign_key(f)));
        lines.extend(t.checks.iter().map(|c| self.check(c)));
        if pg {
            lines.extend(t.exclusions.iter().map(|x| self.exclusion(x)));
        }
        lines
    }

    fn exclusion(&self, x: &CheckDef) -> String {
        format!("{}{}", self.named(&x.name), x.expr.trim())
    }

    /// 写在 CREATE TABLE 外面的索引（PostgreSQL、SQLite）。
    fn standalone_indexes<'t>(&self, t: &'t TableDef) -> impl Iterator<Item = &'t IndexDef> {
        let mysql = self.kind() == DbKind::Mysql;
        let mssql = self.kind() == DbKind::Mssql;
        t.indexes.iter().filter(move |i| {
            !mysql
                && !(i.constraint
                    && (mssql || i.columns.iter().all(|p| p.expr.is_empty() && !p.desc)))
        })
    }

    fn mysql_options(&self, t: &TableDef) -> String {
        let mut s = String::new();
        if !t.engine.is_empty() {
            s.push_str(&format!(" ENGINE={}", t.engine));
        }
        if !t.charset.is_empty() {
            s.push_str(&format!(" DEFAULT CHARSET={}", t.charset));
        }
        if !t.collation.is_empty() {
            s.push_str(&format!(" COLLATE={}", t.collation));
        }
        if let Some(n) = t.auto_increment {
            s.push_str(&format!(" AUTO_INCREMENT={n}"));
        }
        if !t.comment.is_empty() {
            s.push_str(&format!(" COMMENT={}", literal(DbKind::Mysql, &t.comment)));
        }
        if !t.row_format.is_empty() {
            s.push_str(&format!(" ROW_FORMAT={}", t.row_format));
        }
        if let Some(n) = positive_key_block(t.key_block_size) {
            s.push_str(&format!(" KEY_BLOCK_SIZE={n}"));
        }
        if !t.partition_by.trim().is_empty() {
            s.push_str(&format!("\nPARTITION BY {}", t.partition_by.trim()));
        }
        s
    }

    /// PostgreSQL 写在右括号后面的继承、分区、存储参数和表空间。
    fn pg_options(&self, t: &TableDef) -> String {
        let mut s = String::new();
        if t.partition_of.is_empty() && !t.inherits.is_empty() {
            let parents: Vec<String> = t.inherits.iter().map(|p| self.parent(p)).collect();
            s.push_str(&format!("\nINHERITS ({})", parents.join(", ")));
        }
        if !t.partition_by.trim().is_empty() {
            s.push_str(&format!("\nPARTITION BY {}", t.partition_by.trim()));
        }
        if !t.storage.is_empty() {
            s.push_str(&format!("\nWITH ({})", t.storage.join(", ")));
        }
        if !t.tablespace.is_empty() {
            s.push_str(&format!("\nTABLESPACE {}", self.q(&t.tablespace)));
        }
        s
    }

    fn create(&self, t: &TableDef, name: &str) -> Vec<String> {
        let table = self.scope.name(name);
        let pg = self.kind() == DbKind::Postgres;
        let lines = self.body(t);
        let head = if pg && t.unlogged {
            "CREATE UNLOGGED TABLE"
        } else if self.kind().plsql() && !t.temporary.is_empty() {
            "CREATE GLOBAL TEMPORARY TABLE"
        } else {
            "CREATE TABLE"
        };
        let mut sql = if pg && !t.partition_of.is_empty() {
            let body = if lines.is_empty() {
                String::new()
            } else {
                format!(" (\n  {}\n)", lines.join(",\n  "))
            };
            let bound = match t.partition_bound.trim() {
                "" => "DEFAULT",
                b => b,
            };
            format!(
                "{head} {table} PARTITION OF {}{body}\n{bound}",
                self.parent(&t.partition_of)
            )
        } else {
            format!("{head} {table} (\n  {}\n)", lines.join(",\n  "))
        };
        match self.kind() {
            DbKind::Mysql => sql.push_str(&self.mysql_options(t)),
            DbKind::Postgres => sql.push_str(&self.pg_options(t)),
            DbKind::Sqlite if !t.options.trim().is_empty() => {
                sql.push(' ');
                sql.push_str(t.options.trim());
            }
            DbKind::Sqlite
            | DbKind::Redis
            | DbKind::Elasticsearch
            | DbKind::Opensearch
            | DbKind::Clickhouse => {}
            DbKind::Mssql => {
                if !t.tablespace.is_empty() {
                    sql.push_str(&format!("\nON {}", t.tablespace));
                }
                if !t.storage.is_empty() {
                    sql.push_str(&format!("\nWITH ({})", t.storage.join(", ")));
                }
            }
            DbKind::Oracle | DbKind::Dameng => {
                if !t.temporary.is_empty() {
                    sql.push_str(&format!("\nON COMMIT {}", t.temporary));
                }
                if !t.partition_by.trim().is_empty() {
                    sql.push_str(&format!("\nPARTITION BY {}", t.partition_by.trim()));
                }
                if self.kind() == DbKind::Dameng && !t.storage.is_empty() && t.temporary.is_empty()
                {
                    sql.push_str(&format!("\nSTORAGE({})", t.storage.join(", ")));
                }
            }
        }
        let mut out = vec![sql];
        for idx in self.standalone_indexes(t) {
            out.push(self.new_index(name, idx));
            out.extend(self.attach_index(idx));
        }
        if self.kind() == DbKind::Postgres || self.kind().plsql() {
            if !t.comment.is_empty() {
                out.push(self.table_comment(&table, &t.comment));
            }
            for c in t.columns.iter().filter(|c| !c.comment.is_empty()) {
                out.push(self.column_comment(&table, &c.name, &c.comment));
            }
        }
        if self.kind() == DbKind::Mssql {
            let schema = self.scope.schema;
            if !t.comment.is_empty() {
                out.push(mssql::comment(
                    schema, "TABLE", name, None, &t.comment, true,
                ));
            }
            for c in t.columns.iter().filter(|c| !c.comment.is_empty()) {
                out.push(mssql::comment(
                    schema,
                    "TABLE",
                    name,
                    Some(&c.name),
                    &c.comment,
                    true,
                ));
            }
        }
        out
    }

    /// COMMENT ON 的值，为空时去掉注释。
    fn comment_value(&self, comment: &str) -> String {
        if comment.is_empty() && self.kind() == DbKind::Postgres {
            "NULL".into()
        } else {
            literal(self.kind(), comment)
        }
    }

    fn table_comment(&self, table: &str, comment: &str) -> String {
        format!(
            "COMMENT ON TABLE {table} IS {}",
            self.comment_value(comment)
        )
    }

    fn column_comment(&self, table: &str, column: &str, comment: &str) -> String {
        format!(
            "COMMENT ON COLUMN {table}.{} IS {}",
            self.q(column),
            self.comment_value(comment)
        )
    }
}

/// 新建表的语句。
pub fn create_table(scope: Scope, t: &TableDef) -> R<Vec<String>> {
    validate(scope.kind, t)?;
    if scope.kind == DbKind::Clickhouse {
        return Ok(vec![clickhouse::create_table(scope.database, t)]);
    }
    let t = normalized(t);
    Ok(Gen {
        scope,
        index_sql: false,
    }
    .create(&t, &t.name))
}

/// 结构同步用的建表语句：外键写在表里，索引带着读取时的定义时按它创建。
pub fn create_table_synced(scope: Scope, t: &TableDef) -> R<Vec<String>> {
    validate(scope.kind, t)?;
    let t = normalized(t);
    Ok(Gen {
        scope,
        index_sql: true,
    }
    .create(&t, &t.name))
}

/// 结构同步用的修改表语句：索引比较和新建都带上读取时的定义（部分索引的条件、操作符类等）。
/// 调用方要保证 new 里索引的 sql 对目标表成立。
pub fn alter_table_synced(
    scope: Scope,
    old: &TableDef,
    new: &TableDef,
    sqlite_triggers: &[String],
) -> R<Vec<String>> {
    validate(scope.kind, new)?;
    check_alter(scope.kind, old, new)?;
    let new = normalized(new);
    let g = Gen {
        scope,
        index_sql: true,
    };
    Ok(match scope.kind {
        DbKind::Mysql => alter_mysql(&g, old, &new),
        DbKind::Postgres => alter_postgres(&g, old, &new),
        DbKind::Oracle => alter_oracle(&g, old, &new)?,
        DbKind::Dameng => alter_dameng(&g, old, &new),
        DbKind::Mssql => mssql::alter(&g, old, &new),
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => alter_sqlite(&g, old, &new, sqlite_triggers),
    })
}

/// 给已有的表加外键（MySQL、PostgreSQL）。
pub fn add_foreign_key(scope: Scope, table: &str, fk: &ForeignKeyDef) -> String {
    let g = Gen {
        scope,
        index_sql: false,
    };
    format!(
        "ALTER TABLE {} ADD {}",
        scope.name(table),
        g.foreign_key(fk)
    )
}

/// 删除外键（MySQL、PostgreSQL）。
pub fn drop_foreign_key(scope: Scope, table: &str, fk: &ForeignKeyDef) -> String {
    let what = if scope.kind == DbKind::Mysql {
        "FOREIGN KEY"
    } else {
        "CONSTRAINT"
    };
    format!(
        "ALTER TABLE {} DROP {what} {}",
        scope.name(table),
        scope.kind.quote_ident(&fk.name)
    )
}

/// 用于结构同步明细显示的列定义片段（不含列名；PostgreSQL 额外附带列注释）。
pub fn column_spec(kind: DbKind, c: &ColumnDef, inline_pk: bool) -> String {
    let scope = Scope {
        kind,
        database: "",
        schema: "",
    };
    let g = Gen {
        scope,
        index_sql: true,
    };
    let full = g.column(c, inline_pk);
    let q = g.q(c.name.trim());
    let mut s = full.strip_prefix(&q).unwrap_or(&full).trim().to_string();
    if (kind == DbKind::Postgres || kind == DbKind::Mssql || kind.plsql()) && !c.comment.is_empty()
    {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&format!("COMMENT {}", literal(kind, &c.comment)));
    }
    s
}

/// 用于结构同步明细显示的主键定义片段（不含约束名）。
pub fn pk_spec(kind: DbKind, t: &TableDef) -> String {
    if t.primary_key.is_empty() {
        return String::new();
    }
    let sep = if t.primary_key_partition.is_empty() {
        ""
    } else {
        " "
    };
    let cluster = if kind == DbKind::Dameng && t.primary_key_cluster {
        "CLUSTER "
    } else {
        ""
    };
    format!(
        "{cluster}({}){sep}{}",
        t.primary_key.join(", "),
        t.primary_key_partition
    )
}

/// 用于结构同步明细显示的索引定义片段（不含表名与索引名）。
pub fn index_spec(kind: DbKind, _table: &str, idx: &IndexDef) -> String {
    let scope = Scope {
        kind,
        database: "",
        schema: "",
    };
    let g = Gen {
        scope,
        index_sql: true,
    };
    let prefix = if !idx.kind.is_empty() {
        format!("{} ", idx.kind.to_ascii_uppercase())
    } else if idx.unique {
        "UNIQUE ".to_string()
    } else {
        String::new()
    };
    let mut s = format!("{prefix}({})", g.parts(idx));
    if !idx.method.is_empty() && idx.kind.is_empty() {
        s.push_str(&format!(" USING {}", idx.method));
    }
    let tail = index_tail(kind, &idx.sql);
    if !tail.is_empty() {
        s.push(' ');
        s.push_str(&tail);
    }
    if kind == DbKind::Postgres && !idx.attach_to.is_empty() {
        s.push_str(&format!(" ATTACH TO {}", idx.attach_to));
    }
    if !idx.partition.is_empty() {
        s.push_str(&format!(" {}", idx.partition));
    }
    s
}

/// 用于结构同步明细显示的外键定义片段（不含外键约束名）。
pub fn fk_spec(_kind: DbKind, fk: &ForeignKeyDef) -> String {
    let ref_tbl = if fk.ref_schema.is_empty() {
        fk.ref_table.clone()
    } else {
        format!("{}.{}", fk.ref_schema, fk.ref_table)
    };
    let mut s = format!(
        "({}) → {} ({})",
        fk.columns.join(", "),
        ref_tbl,
        fk.ref_columns.join(", ")
    );
    if !fk.on_delete.is_empty() {
        s.push_str(&format!(" ON DELETE {}", fk.on_delete));
    }
    if !fk.on_update.is_empty() {
        s.push_str(&format!(" ON UPDATE {}", fk.on_update));
    }
    s
}

/// 用于结构同步明细显示的检查约束定义片段（不含约束名）。
pub fn check_spec(_kind: DbKind, ck: &CheckDef) -> String {
    format!("CHECK ({})", ck.expr.trim())
}

/// 用于结构同步明细显示的排除约束定义片段（不含约束名）。
pub fn exclusion_spec(_kind: DbKind, x: &CheckDef) -> String {
    x.expr.trim().to_string()
}

/// 标识列的 GENERATED 后面的写法。Oracle 的 BY DEFAULT ON NULL 记在默认值里。
pub(crate) fn identity(c: &ColumnDef) -> &'static str {
    if c.always {
        "ALWAYS"
    } else if c.default.trim() == "ON NULL" {
        "BY DEFAULT ON NULL"
    } else {
        "BY DEFAULT"
    }
}

/// 达梦建表时允许一行超过半页。
pub const LONG_ROW: &str = "USING LONG ROW";

/// 达梦的自增列。
pub fn dm_identity(c: &ColumnDef) -> String {
    match c.identity.trim() {
        "" => "IDENTITY(1, 1)".into(),
        v => format!("IDENTITY({v})"),
    }
}

/// Oracle（`SYS_C` 加数字）和达梦（`CONS` 加对象 ID）自动生成的约束名：
/// 同一张表在每个库里都不一样，新建时不写。
pub(crate) fn generated_name(name: &str) -> bool {
    let digits = |prefix: &str, min: usize| {
        name.trim()
            .strip_prefix(prefix)
            .is_some_and(|n| n.len() >= min && n.bytes().all(|b| b.is_ascii_digit()))
    };
    digits("SYS_C", 1) || digits("CONS", 9)
}

/// Oracle 往 GENERATED ALWAYS 的标识列写入指定的值之前执行。
pub fn identity_open(table: &str, column: &str) -> String {
    format!(
        "ALTER TABLE {table} MODIFY ({} GENERATED BY DEFAULT AS IDENTITY)",
        DbKind::Oracle.quote_ident(column)
    )
}

/// 写完后恢复标识列原来的写法，并把下一个值设到最大值之后。
pub fn identity_close(table: &str, c: &ColumnDef) -> String {
    format!(
        "ALTER TABLE {table} MODIFY ({} GENERATED {} AS IDENTITY (START WITH LIMIT VALUE))",
        DbKind::Oracle.quote_ident(&c.name),
        identity(c)
    )
}

/// 达梦、SQL Server 允许或不再允许往自增列写入指定的值，只影响当前会话，同时只能对一张表打开。
/// 写入后下一个自动生成的值会接在最大值后面。
pub fn identity_insert(table: &str, on: bool) -> String {
    format!(
        "SET IDENTITY_INSERT {table} {}",
        if on { "ON" } else { "OFF" }
    )
}

/// SQL Server 自动取的约束名，如 `PK__orders__3213E83F1A14E395`。
pub fn mssql_generated_name(name: &str) -> bool {
    mssql::generated_name(name)
}

/// SQL Server 的列存储、XML、空间索引，只能照读取时的定义建。
pub fn verbatim_index(idx: &IndexDef) -> bool {
    mssql::verbatim(idx)
}

/// SQL Server 的 rowversion（旧名 timestamp）：值由服务器生成，不能写入。
pub fn row_version(kind: DbKind, data_type: &str) -> bool {
    kind == DbKind::Mssql
        && matches!(
            data_type.trim().to_ascii_lowercase().as_str(),
            "rowversion" | "timestamp"
        )
}

/// 复制表（Oracle、达梦、SQL Server）：按结构模型建新表，data 为 true 时再复制数据。约束由数据库命名，索引换成新表名开头的名称。
pub fn copy_table(scope: Scope, t: &TableDef, to: &str, data: bool) -> R<Vec<String>> {
    let mut n = t.clone();
    n.name = to.trim().to_string();
    n.primary_key_name.clear();
    // 引用分区要写出外键的名称，约束名在模式里不能重复。
    let reference = reference_key(t).map(|i| t.foreign_keys[i].name.clone());
    n.foreign_keys.iter_mut().for_each(|k| k.name.clear());
    if let (Some(i), Some(old)) = (reference_key(t), reference) {
        let name = format!("{}_{old}", n.name);
        n.partition_by = rename_reference(&n.partition_by, &old, &name);
        n.foreign_keys[i].name = name;
    }
    n.checks.iter_mut().for_each(|k| k.name.clear());
    // 全文、空间索引的定义里写着原来的表名。
    n.indexes.retain(|i| i.sql.trim().is_empty());
    for i in &mut n.indexes {
        i.name = if i.constraint {
            String::new()
        } else if i.name.contains(&t.name) {
            i.name.replacen(&t.name, &n.name, 1)
        } else {
            format!("{}_{}", n.name, i.name)
        };
    }
    let identities: Vec<ColumnDef> = t
        .columns
        .iter()
        .filter(|c| data && c.auto_increment)
        .cloned()
        .collect();
    for c in n.columns.iter_mut().filter(|c| data && c.auto_increment) {
        c.always = false;
    }
    let mut out = create_table(scope, &n)?;
    let cols: Vec<String> = t
        .columns
        .iter()
        .filter(|c| c.generated.trim().is_empty() && !row_version(scope.kind, &c.data_type))
        .map(|c| scope.kind.quote_ident(&c.name))
        .collect();
    let table = scope.name(&n.name);
    // 临时表的数据只在写入它的会话里。
    let data = data && t.temporary.is_empty();
    if data && !cols.is_empty() {
        let cols = cols.join(", ");
        let insert = format!(
            "INSERT INTO {table} ({cols}) SELECT {cols} FROM {}",
            scope.name(&t.name)
        );
        if matches!(scope.kind, DbKind::Dameng | DbKind::Mssql) {
            if identities.is_empty() {
                out.push(insert);
                return Ok(out);
            }
            out.push(identity_insert(&table, true));
            out.push(insert);
            out.push(identity_insert(&table, false));
        } else {
            out.push(insert);
            out.extend(identities.iter().map(|c| identity_close(&table, c)));
        }
    }
    Ok(out)
}

/// PostgreSQL 读到的索引定义带着原来的模式名和表名：换成 on 指定的表、name 指定的索引名（已加引号），
/// 保留 ON ONLY 和 USING 后面的全部。不是 `CREATE ... INDEX ... USING ...` 的写法时返回 None。
pub fn pg_index_sql(sql: &str, unique: bool, name: &str, on: &str) -> Option<String> {
    let (head, tail) = sql.split_once(" USING ")?;
    let only = if head.contains(" ON ONLY ") {
        "ONLY "
    } else {
        ""
    };
    Some(format!(
        "CREATE {}INDEX {name} ON {only}{on} USING {}",
        if unique { "UNIQUE " } else { "" },
        tail.trim().trim_end_matches(';').trim_end()
    ))
}

/// 索引定义是否 ON ONLY（PostgreSQL 分区表上只建在父表、不自动建到分区的索引）。
pub fn index_only(sql: &str) -> bool {
    sql.split_once(" USING ")
        .is_some_and(|(head, _)| head.contains(" ON ONLY "))
}

pub(crate) fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// ALTER 做不到的修改。
fn check_alter(kind: DbKind, old: &TableDef, new: &TableDef) -> R<()> {
    if kind == DbKind::Mssql {
        return mssql::check(old, new);
    }
    if kind == DbKind::Postgres && !same_text(&old.partition_by, &new.partition_by) {
        return Err(msg!(
            "err.design.partitionKey",
            "PostgreSQL 不能修改表 {name} 的分区方式，要删除后重新创建",
            name = &new.name
        ));
    }
    if kind == DbKind::Dameng && !same_text(&old.partition_by, &new.partition_by) {
        return Err(msg!(
            "err.design.oraclePartition",
            "表 {name} 的分区不能直接改成这样，要重建表；取消勾选分区这一项可以先修改其他内容",
            name = &new.name
        ));
    }
    if kind == DbKind::Dameng
        && old.primary_key_cluster
        && !old.primary_key.is_empty()
        && dm_key_changed(&renamed(old, new), new)
    {
        return Err(msg!(
            "err.design.clusterKey",
            "表 {name} 的主键是聚集主键，不能修改或删除，要重建表",
            name = &new.name
        ));
    }
    if kind.plsql() {
        if old.temporary != new.temporary {
            return Err(msg!(
                "err.design.oracleTemporary",
                "普通表和临时表之间、临时表提交时的行为都不能直接修改，要重建表 {name}",
                name = &new.name
            ));
        }
        if kind == DbKind::Oracle
            && partition::alter(&old.partition_by, &new.partition_by).is_none()
        {
            return Err(msg!(
                "err.design.oraclePartition",
                "表 {name} 的分区不能直接改成这样，要重建表；取消勾选分区这一项可以先修改其他内容",
                name = &new.name
            ));
        }
    }
    Ok(())
}

/// 引用分区（Oracle）用的是第几个外键。它要写在 CREATE TABLE 里，不能以后再加。
fn reference_key(t: &TableDef) -> Option<usize> {
    let name = partition::reference(&t.partition_by)?;
    t.foreign_keys.iter().position(|k| k.name == name)
}

pub(crate) fn rename_reference(partition_by: &str, from: &str, to: &str) -> String {
    partition_by.replacen(
        &format!("REFERENCE (\"{from}\")"),
        &format!("REFERENCE (\"{to}\")"),
        1,
    )
}

/// 索引定义里列清单后面的部分（INCLUDE、WITH、WHERE 等）的原文，没有时为空。
fn index_extra(kind: DbKind, sql: &str) -> &str {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let list = match kind {
        DbKind::Mysql | DbKind::Oracle | DbKind::Dameng => return "",
        DbKind::Postgres => sql.split_once(" USING ").map_or("", |(_, t)| t),
        _ => sql,
    };
    let mut lx = Lexer::new(list);
    let mut depth = 0i32;
    while let Some((_, end, tok)) = lx.next() {
        match tok {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return list[end..].trim();
                }
            }
            _ => {}
        }
    }
    ""
}

/// 修改过的索引：定义里列清单后面的部分引用了改名的列时换成新名字；引用了已删除的列时没法保留，整段去掉。
fn remap_extra(kind: DbKind, sql: &str, old: &TableDef, new: &TableDef) -> String {
    let extra = index_extra(kind, sql);
    if extra.is_empty() {
        return sql.to_string();
    }
    let head = &sql[..extra.as_ptr() as usize - sql.as_ptr() as usize];
    let mut out = head.to_string();
    let mut at = 0;
    let mut lx = Lexer::new(extra);
    while let Some((start, end, tok)) = lx.next() {
        let col = match &tok {
            Tok::Word(w) => old.columns.iter().find(|c| c.name.eq_ignore_ascii_case(w)),
            Tok::Quoted(w) if !extra[start..end].contains('\'') => {
                old.columns.iter().find(|c| &c.name == w)
            }
            _ => None,
        };
        let Some(col) = col else { continue };
        match new.columns.iter().find(|n| n.orig == col.name) {
            None => return head.trim_end().to_string(),
            Some(n) if n.name != col.name => {
                out.push_str(&extra[at..start]);
                out.push_str(&kind.quote_ident(&n.name));
                at = end;
            }
            Some(_) => {}
        }
    }
    out.push_str(&extra[at..]);
    out
}

/// 索引定义里列以外的部分，用来比较：PostgreSQL 是 USING 后面的全部（方法、列和操作符类、INCLUDE、WITH、WHERE），
/// SQLite 是 WHERE 条件，MySQL 为空。空白统一成一个空格。
pub fn index_tail(kind: DbKind, sql: &str) -> String {
    let sql = sql.trim().trim_end_matches(';');
    let tail = match kind {
        DbKind::Mysql => "",
        DbKind::Oracle | DbKind::Dameng => sql,
        DbKind::Mssql => index_extra(kind, sql),
        DbKind::Postgres => sql.split_once(" USING ").map_or("", |(_, t)| t),
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => {
            let mut lx = Lexer::new(sql);
            let mut depth = 0i32;
            let mut found = "";
            while let Some((_, end, tok)) = lx.next() {
                match tok {
                    Tok::Punct('(') => depth += 1,
                    Tok::Punct(')') => depth -= 1,
                    t if depth == 0 && t.is("WHERE") => {
                        found = &sql[end..];
                        break;
                    }
                    _ => {}
                }
            }
            found
        }
    };
    tail.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 分开生成的建表语句：先建表、导入数据，再建索引和外键，导入更快，也不受表的先后顺序限制。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableDdl {
    /// CREATE TABLE 和注释（主键、唯一约束和 MySQL 自增列所在的索引在表里）。
    pub create: Vec<String>,
    pub indexes: Vec<String>,
    pub foreign_keys: Vec<String>,
}

/// 数据传输用的建表语句。SQLite 不能给已有的表加外键，外键始终写在 CREATE TABLE 里。
/// 索引带着读取时的定义（sql）时按它创建，调用方要保证它对目标表成立。
pub fn create_table_parts(scope: Scope, t: &TableDef) -> R<TableDdl> {
    validate(scope.kind, t)?;
    let t = normalized(t);
    let g = Gen {
        scope,
        index_sql: false,
    };
    let kind = scope.kind;
    let table = scope.name(&t.name);
    let auto_key = if kind == DbKind::Mysql {
        mysql_auto_key(&t)
    } else {
        None
    };
    let inline = |n: usize, i: &IndexDef| {
        auto_key == Some(n)
            || (kind != DbKind::Mysql
                && i.constraint
                && (kind == DbKind::Mssql
                    || i.columns.iter().all(|p| p.expr.is_empty() && !p.desc)))
    };
    let mut bare = t.clone();
    bare.indexes = t
        .indexes
        .iter()
        .enumerate()
        .filter(|(n, i)| inline(*n, i))
        .map(|(_, i)| i.clone())
        .collect();
    let reference = reference_key(&t);
    if kind != DbKind::Sqlite {
        bare.foreign_keys = reference
            .map(|i| t.foreign_keys[i].clone())
            .into_iter()
            .collect();
    }
    let create = g.create(&bare, &t.name);
    let indexes = t
        .indexes
        .iter()
        .enumerate()
        .filter(|(n, i)| !inline(*n, i))
        .flat_map(|(_, i)| {
            let create = match kind {
                _ if !i.sql.trim().is_empty() && kind != DbKind::Mysql => {
                    g.stored_index(&t.name, i)
                }
                DbKind::Mysql => format!("ALTER TABLE {table} ADD {}", g.mysql_index(i)),
                _ => g.create_index(&t.name, i),
            };
            std::iter::once(create).chain(g.attach_index(i))
        })
        .collect();
    let foreign_keys = if kind == DbKind::Sqlite {
        Vec::new()
    } else {
        t.foreign_keys
            .iter()
            .enumerate()
            .filter(|(i, _)| reference != Some(*i))
            .map(|(_, f)| format!("ALTER TABLE {table} ADD {}", g.foreign_key(f)))
            .collect()
    };
    Ok(TableDdl {
        create,
        indexes,
        foreign_keys,
    })
}

/// MySQL 的自增列必须是某个键的第一列。它不是主键的第一列时，返回以它开头的索引（优先唯一索引），
/// 这个索引要写在 CREATE TABLE 里，不能等建表后再加。
fn mysql_auto_key(t: &TableDef) -> Option<usize> {
    let col = t.columns.iter().find(|c| c.auto_increment)?;
    if t.primary_key.first() == Some(&col.name) {
        return None;
    }
    let leads = |i: &IndexDef| {
        i.columns
            .first()
            .is_some_and(|p| p.expr.is_empty() && p.column == col.name)
    };
    t.indexes
        .iter()
        .position(|i| i.unique && leads(i))
        .or_else(|| t.indexes.iter().position(leads))
}

/// 去掉名称两端的空白，方便比较；去掉缺了前提的分区写法（引用分区没有外键、普通表上的本地索引）。
fn normalized(t: &TableDef) -> TableDef {
    let mut t = t.clone();
    t.name = t.name.trim().to_string();
    for c in &mut t.columns {
        c.name = c.name.trim().to_string();
    }
    if partition::reference(&t.partition_by).is_some() && reference_key(&t).is_none() {
        t.partition_by.clear();
    }
    if t.partition_by.trim().is_empty() {
        let local = |p: &mut String| {
            if p.trim().eq_ignore_ascii_case("LOCAL") {
                p.clear();
            }
        };
        local(&mut t.primary_key_partition);
        t.indexes.iter_mut().for_each(|i| local(&mut i.partition));
    }
    t
}

/// 列在修改前后是否不同（不看 orig）。
pub(crate) fn column_changed(a: &ColumnDef, b: &ColumnDef) -> bool {
    let strip = |c: &ColumnDef| ColumnDef {
        orig: String::new(),
        ..c.clone()
    };
    strip(a) != strip(b)
}

/// 修改表的语句；没有修改时返回空列表。
/// sqlite_triggers 是表上触发器的定义，SQLite 重建表时要重新创建。
pub fn alter_table(
    scope: Scope,
    old: &TableDef,
    new: &TableDef,
    sqlite_triggers: &[String],
) -> R<Vec<String>> {
    validate(scope.kind, new)?;
    if scope.kind == DbKind::Clickhouse {
        if let Some(item) = clickhouse::fixed_changed(old, new) {
            return Err(msg!(
                "err.design.fixed",
                "表建好之后不能修改 {item}，要新建一张表",
                item
            ));
        }
        return Ok(clickhouse::alter_table(scope.database, old, new));
    }
    check_alter(scope.kind, old, new)?;
    let mut new = normalized(new);
    let g = Gen {
        scope,
        index_sql: false,
    };
    let before = renamed(old, &new);
    for i in 0..new.indexes.len() {
        let idx = &new.indexes[i];
        if !before.indexes.iter().any(|o| g.same_index(o, idx)) {
            new.indexes[i].sql = remap_extra(scope.kind, &idx.sql, old, &new);
        }
    }
    Ok(match scope.kind {
        DbKind::Mysql => alter_mysql(&g, old, &new),
        DbKind::Postgres => alter_postgres(&g, old, &new),
        DbKind::Oracle => alter_oracle(&g, old, &new)?,
        DbKind::Dameng => alter_dameng(&g, old, &new),
        DbKind::Mssql => mssql::alter(&g, old, &new),
        DbKind::Sqlite
        | DbKind::Redis
        | DbKind::Elasticsearch
        | DbKind::Opensearch
        | DbKind::Clickhouse => alter_sqlite(&g, old, &new, sqlite_triggers),
    })
}

fn dropped_columns<'a>(old: &'a TableDef, new: &TableDef) -> Vec<&'a ColumnDef> {
    old.columns
        .iter()
        .filter(|c| !new.columns.iter().any(|n| n.orig == c.name))
        .collect()
}

fn existing<'a>(old: &'a TableDef, c: &ColumnDef) -> Option<&'a ColumnDef> {
    if c.orig.is_empty() {
        None
    } else {
        old.columns.iter().find(|o| o.name == c.orig)
    }
}

/// 把旧定义里主键、索引、外键引用的列名换成改名后的名字。
/// MySQL、PostgreSQL 改列名时这些引用跟着改，比较时不应算作修改。
fn renamed(old: &TableDef, new: &TableDef) -> TableDef {
    let map = |n: &String| {
        new.columns
            .iter()
            .find(|c| !c.orig.is_empty() && &c.orig == n)
            .map_or_else(|| n.clone(), |c| c.name.clone())
    };
    let mut t = old.clone();
    t.primary_key = t.primary_key.iter().map(map).collect();
    for idx in &mut t.indexes {
        for p in idx.columns.iter_mut().filter(|p| p.expr.is_empty()) {
            p.column = map(&p.column);
        }
    }
    for fk in &mut t.foreign_keys {
        fk.columns = fk.columns.iter().map(map).collect();
    }
    t
}

/// `KEY_BLOCK_SIZE=0` 和没写是一回事，MySQL 也不会把它留在表选项里。
pub(crate) fn positive_key_block(v: Option<u32>) -> Option<u32> {
    v.filter(|n| *n > 0)
}

fn alter_mysql(g: &Gen, old: &TableDef, new: &TableDef) -> Vec<String> {
    let old = &renamed(old, new);
    let mut out = Vec::new();
    if new.name != old.name {
        out.push(g.scope.rename_table(&old.name, &new.name));
    }
    let table = g.scope.name(&new.name);
    let fk_drop: Vec<&ForeignKeyDef> = old
        .foreign_keys
        .iter()
        .filter(|f| !new.foreign_keys.contains(f))
        .collect();
    let fk_add: Vec<&ForeignKeyDef> = new
        .foreign_keys
        .iter()
        .filter(|f| !old.foreign_keys.contains(f))
        .collect();
    // 外键要先删，否则删除它用到的索引会失败。
    if !fk_drop.is_empty() {
        let clauses: Vec<String> = fk_drop
            .iter()
            .map(|f| format!("DROP FOREIGN KEY {}", g.q(&f.name)))
            .collect();
        out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
    }

    let mut clauses = Vec::new();
    for idx in old
        .indexes
        .iter()
        .filter(|i| !new.indexes.iter().any(|n| g.same_index(n, i)))
    {
        clauses.push(format!("DROP INDEX {}", g.q(&idx.name)));
    }
    let pk_changed = old.primary_key != new.primary_key;
    if pk_changed && !old.primary_key.is_empty() {
        clauses.push("DROP PRIMARY KEY".into());
    }
    for ck in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        clauses.push(format!("DROP CONSTRAINT {}", g.q(&ck.name)));
    }
    for c in dropped_columns(old, new) {
        clauses.push(format!("DROP COLUMN {}", g.q(&c.name)));
    }
    // 模拟列的顺序：新列、改过的列和位置变了的列用 FIRST / AFTER 放到新位置。
    let mut order: Vec<String> = old
        .columns
        .iter()
        .filter(|c| new.columns.iter().any(|n| n.orig == c.name))
        .map(|c| c.name.clone())
        .collect();
    for (i, c) in new.columns.iter().enumerate() {
        let place = if i == 0 {
            " FIRST".to_string()
        } else {
            format!(" AFTER {}", g.q(&new.columns[i - 1].name))
        };
        match existing(old, c) {
            None => {
                clauses.push(format!("ADD COLUMN {}{place}", g.column(c, false)));
                order.insert(i, format!("\0{i}"));
            }
            Some(o) => {
                let moved = order.get(i) != Some(&o.name);
                if moved || column_changed(o, c) {
                    clauses.push(format!(
                        "CHANGE COLUMN {} {}{place}",
                        g.q(&o.name),
                        g.column(c, false)
                    ));
                    order.retain(|x| x != &o.name);
                    order.insert(i, o.name.clone());
                }
            }
        }
    }
    if pk_changed && !new.primary_key.is_empty() {
        clauses.push(format!("ADD {}", g.primary_key(new)));
    }
    for idx in new
        .indexes
        .iter()
        .filter(|n| !old.indexes.iter().any(|i| g.same_index(n, i)))
    {
        clauses.push(format!("ADD {}", g.mysql_index(idx)));
    }
    for ck in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        clauses.push(format!("ADD {}", g.check(ck)));
    }
    if new.engine != old.engine && !new.engine.is_empty() {
        clauses.push(format!("ENGINE={}", new.engine));
    }
    if new.charset != old.charset && !new.charset.is_empty() {
        clauses.push(format!("DEFAULT CHARSET={}", new.charset));
    }
    if new.collation != old.collation && !new.collation.is_empty() {
        clauses.push(format!("COLLATE={}", new.collation));
    }
    if let Some(n) = new
        .auto_increment
        .filter(|_| new.auto_increment != old.auto_increment)
    {
        clauses.push(format!("AUTO_INCREMENT={n}"));
    }
    if new.comment != old.comment {
        clauses.push(format!("COMMENT={}", literal(DbKind::Mysql, &new.comment)));
    }
    if !new.row_format.eq_ignore_ascii_case(&old.row_format) {
        clauses.push(format!(
            "ROW_FORMAT={}",
            if new.row_format.is_empty() {
                "DEFAULT"
            } else {
                &new.row_format
            }
        ));
    }
    if positive_key_block(new.key_block_size) != positive_key_block(old.key_block_size) {
        clauses.push(format!(
            "KEY_BLOCK_SIZE={}",
            positive_key_block(new.key_block_size).unwrap_or(0)
        ));
    }
    if !clauses.is_empty() {
        out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
    }
    // 分区子句不能和其他修改用逗号连在一起，单独一条。
    if !same_text(&new.partition_by, &old.partition_by) {
        out.push(match new.partition_by.trim() {
            "" => format!("ALTER TABLE {table} REMOVE PARTITIONING"),
            p => format!("ALTER TABLE {table}\nPARTITION BY {p}"),
        });
    }
    if !fk_add.is_empty() {
        let clauses: Vec<String> = fk_add
            .iter()
            .map(|f| format!("ADD {}", g.foreign_key(f)))
            .collect();
        out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
    }
    out
}

fn alter_postgres(g: &Gen, old: &TableDef, new: &TableDef) -> Vec<String> {
    let old = &renamed(old, new);
    let mut out = Vec::new();
    if new.name != old.name {
        out.push(g.scope.rename_table(&old.name, &new.name));
    }
    let table = g.scope.name(&new.name);
    let alter = |clause: String| format!("ALTER TABLE {table} {clause}");
    let drop_constraint = |name: &str| alter(format!("DROP CONSTRAINT {}", g.q(name)));

    // 换父表或改分区范围：先从原来的父表分离，最后再挂上。
    let repartition = old.partition_of != new.partition_of
        || (!new.partition_of.is_empty() && !same_text(&old.partition_bound, &new.partition_bound));
    if repartition && !old.partition_of.is_empty() {
        out.push(format!(
            "ALTER TABLE {} DETACH PARTITION {table}",
            g.parent(&old.partition_of)
        ));
    }
    for p in old.inherits.iter().filter(|p| !new.inherits.contains(p)) {
        out.push(alter(format!("NO INHERIT {}", g.parent(p))));
    }
    for f in old
        .foreign_keys
        .iter()
        .filter(|f| !new.foreign_keys.contains(f))
    {
        out.push(drop_constraint(&f.name));
    }
    for ck in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        out.push(drop_constraint(&ck.name));
    }
    for x in old
        .exclusions
        .iter()
        .filter(|x| !new.exclusions.contains(x))
    {
        out.push(drop_constraint(&x.name));
    }
    for idx in old
        .indexes
        .iter()
        .filter(|i| !new.indexes.iter().any(|n| g.same_index(n, i)))
    {
        out.push(if idx.constraint {
            drop_constraint(&idx.name)
        } else {
            format!("DROP INDEX {}", g.scope.name(&idx.name))
        });
    }
    let pk_changed = old.primary_key != new.primary_key
        || old.primary_key_name != new.primary_key_name
        || !same_text(&old.primary_key_partition, &new.primary_key_partition);
    if pk_changed && !old.primary_key.is_empty() {
        out.push(drop_constraint(&old.primary_key_name));
    }
    // 继承来的列随父表增删、改类型，分区和子表上不能单独改。
    for c in dropped_columns(old, new)
        .into_iter()
        .filter(|c| !c.inherited)
    {
        out.push(alter(format!("DROP COLUMN {}", g.q(&c.name))));
    }

    let mut added: Vec<&ColumnDef> = Vec::new();
    for c in &new.columns {
        let Some(o) = existing(old, c) else {
            if !(c.inherited && new.has_parent()) {
                added.push(c);
            }
            continue;
        };
        let inherited = o.inherited && c.inherited;
        let col = g.q(&c.name);
        if o.name != c.name {
            out.push(alter(format!("RENAME COLUMN {} TO {col}", g.q(&o.name))));
        }
        // 生成列的表达式改不了，删掉重建（值由表达式算出，不丢数据）。
        if o.generated != c.generated || (!c.generated.is_empty() && o.stored != c.stored) {
            out.push(alter(format!("DROP COLUMN {col}")));
            added.push(c);
            continue;
        }
        let mut clauses = Vec::new();
        if (o.data_type != c.data_type || o.collation != c.collation) && !inherited {
            let collate = if c.collation.is_empty() {
                String::new()
            } else {
                format!(" COLLATE {}", g.q(&c.collation))
            };
            clauses.push(format!(
                "ALTER COLUMN {col} TYPE {}{collate} USING {col}::{}",
                c.data_type, c.data_type
            ));
        }
        if o.auto_increment && !c.auto_increment {
            clauses.push(format!("ALTER COLUMN {col} DROP IDENTITY IF EXISTS"));
        }
        if o.auto_increment && c.auto_increment && o.always != c.always {
            clauses.push(format!("ALTER COLUMN {col} SET GENERATED {}", identity(c)));
        }
        if o.default != c.default && !c.auto_increment {
            clauses.push(if c.default.trim().is_empty() {
                format!("ALTER COLUMN {col} DROP DEFAULT")
            } else {
                format!("ALTER COLUMN {col} SET DEFAULT {}", c.default.trim())
            });
        }
        if o.not_null != c.not_null || (c.auto_increment && !o.auto_increment && !c.not_null) {
            clauses.push(format!(
                "ALTER COLUMN {col} {} NOT NULL",
                if c.not_null || c.auto_increment {
                    "SET"
                } else {
                    "DROP"
                }
            ));
        }
        if c.auto_increment && !o.auto_increment {
            if !o.default.is_empty() {
                clauses.push(format!("ALTER COLUMN {col} DROP DEFAULT"));
            }
            clauses.push(format!(
                "ALTER COLUMN {col} ADD GENERATED {} AS IDENTITY",
                identity(c)
            ));
        }
        if !clauses.is_empty() {
            out.push(alter(clauses.join(",\n  ")));
        }
        if o.comment != c.comment {
            out.push(g.column_comment(&table, &c.name, &c.comment));
        }
    }
    for c in &added {
        out.push(alter(format!("ADD COLUMN {}", g.column(c, false))));
        if !c.comment.is_empty() {
            out.push(g.column_comment(&table, &c.name, &c.comment));
        }
    }
    if pk_changed && !new.primary_key.is_empty() {
        out.push(alter(format!("ADD {}", g.primary_key(new))));
    }
    for idx in new
        .indexes
        .iter()
        .filter(|n| !old.indexes.iter().any(|i| g.same_index(n, i)))
    {
        if idx.constraint && idx.columns.iter().all(|p| p.expr.is_empty() && !p.desc) {
            let cols: Vec<String> = idx.columns.iter().map(|p| p.column.clone()).collect();
            out.push(alter(format!(
                "ADD {}UNIQUE ({})",
                g.named(&idx.name),
                g.list(&cols)
            )));
        } else {
            out.push(g.new_index(&new.name, idx));
            out.extend(g.attach_index(idx));
        }
    }
    for ck in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        out.push(alter(format!("ADD {}", g.check(ck))));
    }
    for x in new
        .exclusions
        .iter()
        .filter(|x| !old.exclusions.contains(x))
    {
        out.push(alter(format!("ADD {}", g.exclusion(x))));
    }
    for f in new
        .foreign_keys
        .iter()
        .filter(|f| !old.foreign_keys.contains(f))
    {
        out.push(alter(format!("ADD {}", g.foreign_key(f))));
    }
    if old.comment != new.comment {
        out.push(g.table_comment(&table, &new.comment));
    }
    if old.unlogged != new.unlogged {
        out.push(alter(format!(
            "SET {}",
            if new.unlogged { "UNLOGGED" } else { "LOGGED" }
        )));
    }
    if old.tablespace != new.tablespace {
        let ts = if new.tablespace.is_empty() {
            "pg_default".to_string()
        } else {
            g.q(&new.tablespace)
        };
        out.push(alter(format!("SET TABLESPACE {ts}")));
    }
    let key = |o: &str| o.split_once('=').map_or(o, |(k, _)| k).trim().to_string();
    let reset: Vec<String> = old
        .storage
        .iter()
        .map(|o| key(o))
        .filter(|k| !new.storage.iter().any(|n| key(n) == *k))
        .collect();
    if !reset.is_empty() {
        out.push(alter(format!("RESET ({})", reset.join(", "))));
    }
    let set: Vec<&str> = new
        .storage
        .iter()
        .filter(|n| !old.storage.contains(n))
        .map(String::as_str)
        .collect();
    if !set.is_empty() {
        out.push(alter(format!("SET ({})", set.join(", "))));
    }
    for p in new.inherits.iter().filter(|p| !old.inherits.contains(p)) {
        out.push(alter(format!("INHERIT {}", g.parent(p))));
    }
    if repartition && !new.partition_of.is_empty() {
        let bound = match new.partition_bound.trim() {
            "" => "DEFAULT",
            b => b,
        };
        out.push(format!(
            "ALTER TABLE {} ATTACH PARTITION {table} {bound}",
            g.parent(&new.partition_of)
        ));
    }
    out
}

fn alter_oracle(g: &Gen, old: &TableDef, new: &TableDef) -> R<Vec<String>> {
    let old = &renamed(old, new);
    let mut out = Vec::new();
    if new.name != old.name {
        out.push(g.scope.rename_table(&old.name, &new.name));
    }
    let table = g.scope.name(&new.name);
    let alter = |clause: String| format!("ALTER TABLE {table} {clause}");
    let drop_constraint = |name: &str| alter(format!("DROP CONSTRAINT {}", g.q(name)));
    let simple = |i: &IndexDef| i.constraint && i.columns.iter().all(|p| p.expr.is_empty());

    for f in &old.foreign_keys {
        if !new.foreign_keys.contains(f) {
            out.push(drop_constraint(&f.name));
        }
    }
    for ck in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        out.push(drop_constraint(&ck.name));
    }
    for i in &old.indexes {
        if new.indexes.iter().any(|n| g.same_index(n, i)) {
            continue;
        }
        out.push(if i.constraint {
            drop_constraint(&i.name)
        } else {
            format!("DROP INDEX {}", g.scope.name(&i.name))
        });
    }
    let pk_changed = old.primary_key != new.primary_key
        || old.primary_key_name != new.primary_key_name
        || !same_text(&old.primary_key_partition, &new.primary_key_partition);
    if pk_changed && !old.primary_key.is_empty() {
        out.push(alter("DROP PRIMARY KEY".into()));
    }

    out.extend(
        partition::alter(&old.partition_by, &new.partition_by)
            .unwrap_or_default()
            .into_iter()
            .map(alter),
    );

    // 虚拟列用到的列不能改也不能删，不要的虚拟列先删。
    let dropped = dropped_columns(old, new);
    let is_virtual = |c: &ColumnDef| !c.generated.trim().is_empty();
    let drop_columns = |list: &[&ColumnDef]| {
        let list: Vec<String> = list.iter().map(|c| g.q(&c.name)).collect();
        alter(format!("DROP ({})", list.join(", ")))
    };
    let (dropped_virtual, dropped): (Vec<&ColumnDef>, Vec<&ColumnDef>) =
        dropped.into_iter().partition(|c| is_virtual(c));
    if !dropped_virtual.is_empty() {
        out.push(drop_columns(&dropped_virtual));
    }
    let mut added: Vec<&ColumnDef> = Vec::new();
    let mut modify = Vec::new();
    let mut modify_virtual = Vec::new();
    let mut comments = Vec::new();
    for c in &new.columns {
        let Some(o) = existing(old, c) else {
            added.push(c);
            continue;
        };
        let col = g.q(&c.name);
        if o.name != c.name {
            out.push(alter(format!("RENAME COLUMN {} TO {col}", g.q(&o.name))));
        }
        // 普通列和虚拟列之间不能直接改，删掉重建。
        if o.generated.trim().is_empty() != c.generated.trim().is_empty() {
            out.push(alter(format!("DROP COLUMN {col}")));
            added.push(c);
            continue;
        }
        if c.auto_increment && !o.auto_increment {
            return Err(msg!(
                "err.design.oracleIdentity",
                "Oracle 不能把已有的列 {name} 改为标识列，要新建一列",
                name = &c.name
            ));
        }
        if o.auto_increment && !c.auto_increment {
            out.push(alter(format!("MODIFY ({col} DROP IDENTITY)")));
        }
        let mut s = String::new();
        if !same_text(&o.data_type, &c.data_type) {
            s.push_str(&format!(" {}", c.data_type.trim()));
        }
        if c.auto_increment {
            if identity(o) != identity(c) {
                s.push_str(&format!(" GENERATED {} AS IDENTITY", identity(c)));
            }
        } else if !c.generated.trim().is_empty() {
            if !same_text(&o.generated, &c.generated) {
                s.push_str(&format!(
                    " GENERATED ALWAYS AS ({}) VIRTUAL",
                    c.generated.trim()
                ));
            }
        } else if !same_text(&o.default, &c.default) && !o.auto_increment {
            let value = match c.default.trim() {
                "" => "NULL",
                d => d,
            };
            s.push_str(&format!(" DEFAULT {value}"));
        } else if o.auto_increment && !c.default.trim().is_empty() {
            s.push_str(&format!(" DEFAULT {}", c.default.trim()));
        }
        if o.not_null != c.not_null {
            s.push_str(if c.not_null { " NOT NULL" } else { " NULL" });
        }
        if !s.is_empty() {
            let list = if is_virtual(c) {
                &mut modify_virtual
            } else {
                &mut modify
            };
            list.push(format!("{col}{s}"));
        }
        if o.comment != c.comment {
            comments.push(g.column_comment(&table, &c.name, &c.comment));
        }
    }
    // 一张表只能有一个标识列。
    if added.iter().any(|c| c.auto_increment)
        && let Some(o) = dropped.iter().find(|c| c.auto_increment)
    {
        out.push(alter(format!("MODIFY ({} DROP IDENTITY)", g.q(&o.name))));
    }
    if !modify.is_empty() {
        out.push(alter(format!("MODIFY (\n  {}\n)", modify.join(",\n  "))));
    }
    // 不能删掉全部的列，新列先加。
    if !added.is_empty() {
        let list: Vec<String> = added.iter().map(|c| g.column(c, false)).collect();
        out.push(alter(format!("ADD (\n  {}\n)", list.join(",\n  "))));
        comments.extend(
            added
                .iter()
                .filter(|c| !c.comment.is_empty())
                .map(|c| g.column_comment(&table, &c.name, &c.comment)),
        );
    }
    if !modify_virtual.is_empty() {
        let list = modify_virtual.join(",\n  ");
        out.push(alter(format!("MODIFY (\n  {list}\n)")));
    }
    if !dropped.is_empty() {
        out.push(drop_columns(&dropped));
    }
    if pk_changed && !new.primary_key.is_empty() {
        out.push(alter(format!("ADD {}", g.primary_key(new))));
    }
    for i in &new.indexes {
        if old.indexes.iter().any(|o| g.same_index(i, o)) {
            continue;
        }
        if simple(i) {
            let cols: Vec<String> = i.columns.iter().map(|p| p.column.clone()).collect();
            out.push(alter(format!(
                "ADD {}UNIQUE ({}){}",
                g.named(&i.name),
                g.list(&cols),
                g.using_index(&i.partition)
            )));
        } else {
            out.push(g.new_index(&new.name, i));
        }
    }
    for ck in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        out.push(alter(format!("ADD {}", g.check(ck))));
    }
    for f in &new.foreign_keys {
        if !old.foreign_keys.contains(f) {
            out.push(alter(format!("ADD {}", g.foreign_key(f))));
        }
    }
    if old.comment != new.comment {
        out.push(g.table_comment(&table, &new.comment));
    }
    out.extend(comments);
    Ok(out)
}

/// 表达式里有没有用到这一列。
fn mentions(expr: &str, column: &str) -> bool {
    let mut lx = Lexer::new(expr);
    while let Some((_, _, t)) = lx.next() {
        if t.ident().is_some_and(|w| w.eq_ignore_ascii_case(column)) {
            return true;
        }
    }
    false
}

/// 达梦：一条语句只能修改或删除一列；虚拟列用到的列不能修改和删除，要先删掉虚拟列，改完再加回来。
/// 主键要不要重建。
fn dm_key_changed(old: &TableDef, new: &TableDef) -> bool {
    old.primary_key != new.primary_key
        || old.primary_key_name != new.primary_key_name
        || old.primary_key_cluster != new.primary_key_cluster
}

fn alter_dameng(g: &Gen, old: &TableDef, new: &TableDef) -> Vec<String> {
    let old = &renamed(old, new);
    let mut out = Vec::new();
    if new.name != old.name {
        out.push(g.scope.rename_table(&old.name, &new.name));
    }
    let table = g.scope.name(&new.name);
    let alter = |clause: String| format!("ALTER TABLE {table} {clause}");
    let drop_constraint = |name: &str| alter(format!("DROP CONSTRAINT {}", g.q(name)));
    let drop_column = |name: &str| alter(format!("DROP COLUMN {}", g.q(name)));

    let long = |t: &TableDef| t.storage.iter().any(|s| s == LONG_ROW);
    if long(old) != long(new) {
        let what = if long(new) { "ENABLE" } else { "DISABLE" };
        out.push(alter(format!("{what} {LONG_ROW}")));
    }
    for f in &old.foreign_keys {
        if !new.foreign_keys.contains(f) {
            out.push(drop_constraint(&f.name));
        }
    }
    for ck in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        out.push(drop_constraint(&ck.name));
    }
    for i in &old.indexes {
        if new.indexes.iter().any(|n| g.same_index(n, i)) {
            continue;
        }
        out.push(if i.constraint {
            drop_constraint(&i.name)
        } else {
            format!("DROP INDEX {}", g.scope.name(&i.name))
        });
    }
    let pk_changed = dm_key_changed(old, new);
    if pk_changed && !old.primary_key.is_empty() {
        out.push(alter("DROP PRIMARY KEY".into()));
    }

    let is_virtual = |c: &ColumnDef| !c.generated.trim().is_empty();
    let dropped = dropped_columns(old, new);
    let mut added: Vec<&ColumnDef> = Vec::new();
    let mut comments = Vec::new();
    // 要修改或删除的列原来的名称，用到它们的虚拟列要重建。
    let mut touched: Vec<&str> = dropped
        .iter()
        .filter(|c| !is_virtual(c))
        .map(|c| c.name.as_str())
        .collect();
    for c in &new.columns {
        if let Some(o) = existing(old, c)
            && (o.name != c.name
                || !same_text(&o.data_type, &c.data_type)
                || !same_text(&o.default, &c.default)
                || o.not_null != c.not_null)
        {
            touched.push(&o.name);
        }
    }
    // 表里要至少留一列，新列在删除之前加。
    for c in dropped.iter().filter(|c| is_virtual(c)) {
        out.push(drop_column(&c.name));
    }
    let mut rebuilt: Vec<&str> = Vec::new();
    for c in &new.columns {
        let Some(o) = existing(old, c) else {
            continue;
        };
        let depends = is_virtual(o) && touched.iter().any(|t| mentions(&o.generated, t));
        if is_virtual(o) != is_virtual(c) || depends {
            out.push(drop_column(&o.name));
            rebuilt.push(&c.name);
        }
    }
    let identity = |c: &ColumnDef| {
        c.auto_increment
            .then(|| dm_identity(c).split_whitespace().collect::<String>())
    };
    // 一张表只能有一个自增列，原来的先去掉。
    let old_identity = old.columns.iter().find(|c| c.auto_increment);
    let kept = old_identity.and_then(|o| new.columns.iter().find(|c| c.orig == o.name));
    if let Some(o) = old_identity
        && kept.is_none_or(|c| identity(c) != identity(o))
        && (kept.is_some() || new.columns.iter().any(|c| c.auto_increment))
    {
        out.push(alter("DROP IDENTITY".into()));
    }
    for c in &new.columns {
        let col = g.q(&c.name);
        let o = match existing(old, c) {
            Some(o) if !rebuilt.contains(&c.name.as_str()) => o,
            _ => {
                added.push(c);
                continue;
            }
        };
        if o.name != c.name {
            out.push(alter(format!("RENAME COLUMN {} TO {col}", g.q(&o.name))));
        }
        if o.comment != c.comment {
            comments.push(g.column_comment(&table, &c.name, &c.comment));
        }
        if is_virtual(c) {
            if !same_text(&o.data_type, &c.data_type) || !same_text(&o.generated, &c.generated) {
                out.push(alter(format!("MODIFY {}", g.column(c, false))));
            }
            continue;
        }
        if !same_text(&o.data_type, &c.data_type) {
            out.push(alter(format!("MODIFY {col} {}", c.data_type.trim())));
        }
        let set = |what: String| alter(format!("ALTER COLUMN {col} {what}"));
        if !c.auto_increment && !same_text(&o.default, &c.default) {
            out.push(set(match c.default.trim() {
                "" => "DROP DEFAULT".into(),
                d => format!("SET DEFAULT {d}"),
            }));
        }
        if o.not_null != c.not_null {
            out.push(set(if c.not_null {
                "SET NOT NULL"
            } else {
                "SET NULL"
            }
            .into()));
        }
        if c.auto_increment && identity(c) != identity(o) {
            out.push(alter(format!("ADD COLUMN {col} {}", dm_identity(c))));
        }
    }
    for c in added {
        out.push(alter(format!("ADD COLUMN {}", g.column(c, false))));
        if !c.comment.is_empty() {
            comments.push(g.column_comment(&table, &c.name, &c.comment));
        }
    }
    for c in dropped.iter().filter(|c| !is_virtual(c)) {
        out.push(drop_column(&c.name));
    }
    if pk_changed && !new.primary_key.is_empty() {
        out.push(alter(format!("ADD {}", g.primary_key(new))));
    }
    for i in &new.indexes {
        if old.indexes.iter().any(|o| g.same_index(i, o)) {
            continue;
        }
        if i.constraint && i.columns.iter().all(|p| p.expr.is_empty()) {
            let cols: Vec<String> = i.columns.iter().map(|p| p.column.clone()).collect();
            out.push(alter(format!(
                "ADD {}{} ({})",
                g.named(&i.name),
                g.unique(i),
                g.list(&cols)
            )));
        } else {
            out.push(g.new_index(&new.name, i));
        }
    }
    for ck in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        out.push(alter(format!("ADD {}", g.check(ck))));
    }
    for f in &new.foreign_keys {
        if !old.foreign_keys.contains(f) {
            out.push(alter(format!("ADD {}", g.foreign_key(f))));
        }
    }
    if old.comment != new.comment {
        out.push(g.table_comment(&table, &new.comment));
    }
    out.extend(comments);
    out
}

/// SQLite 的表选项（WITHOUT ROWID、STRICT），不看大小写、空白和顺序。
pub(crate) fn sqlite_options(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s
        .split(',')
        .map(|o| {
            o.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase()
        })
        .filter(|o| !o.is_empty())
        .collect();
    v.sort();
    v
}

fn alter_sqlite(g: &Gen, old: &TableDef, new: &TableDef, triggers: &[String]) -> Vec<String> {
    let columns_same = old.columns.len() == new.columns.len()
        && old
            .columns
            .iter()
            .zip(&new.columns)
            .all(|(o, n)| n.orig == o.name && !column_changed(o, n));
    let constraint_indexes = |t: &TableDef| {
        t.indexes
            .iter()
            .filter(|i| i.constraint)
            .cloned()
            .collect::<Vec<_>>()
    };
    let rebuild = !columns_same
        || old.primary_key != new.primary_key
        || old.foreign_keys != new.foreign_keys
        || old.checks != new.checks
        || constraint_indexes(old) != constraint_indexes(new)
        || sqlite_options(&old.options) != sqlite_options(&new.options);

    let mut out = Vec::new();
    if rebuild {
        let tmp = format!("_rd_new_{}", old.name);
        // 改名和删表时不改写视图、触发器里对这张表的引用：重建完成后表名不变，引用依然有效。
        out.push(SQLITE_REBUILD.to_string());
        let mut created = g.create(
            &TableDef {
                indexes: Vec::new(),
                ..new.clone()
            },
            &tmp,
        );
        out.push(created.remove(0));
        let copied: Vec<(&ColumnDef, &ColumnDef)> = new
            .columns
            .iter()
            .filter(|c| c.generated.is_empty())
            .filter_map(|c| existing(old, c).map(|o| (o, c)))
            .collect();
        if !copied.is_empty() {
            let to: Vec<String> = copied.iter().map(|(_, c)| g.q(&c.name)).collect();
            let from: Vec<String> = copied.iter().map(|(o, _)| g.q(&o.name)).collect();
            out.push(format!(
                "INSERT INTO {} ({}) SELECT {} FROM {}",
                g.scope.name(&tmp),
                to.join(", "),
                from.join(", "),
                g.scope.name(&old.name)
            ));
        }
        out.push(format!("DROP TABLE {}", g.scope.name(&old.name)));
        out.push(format!(
            "ALTER TABLE {} RENAME TO {}",
            g.scope.name(&tmp),
            g.q(&old.name)
        ));
        for idx in g.standalone_indexes(new) {
            let unchanged = old
                .indexes
                .iter()
                .find(|i| g.same_index(i, idx))
                .map(|i| i.sql.as_str())
                .filter(|s| !s.is_empty());
            out.push(unchanged.map_or_else(|| g.new_index(&old.name, idx), str::to_string));
        }
        out.extend(triggers.iter().cloned());
        out.push("PRAGMA legacy_alter_table = OFF".to_string());
    } else {
        for idx in old
            .indexes
            .iter()
            .filter(|i| !new.indexes.iter().any(|n| g.same_index(n, i)))
        {
            out.push(format!("DROP INDEX {}", g.scope.name(&idx.name)));
        }
        for idx in new
            .indexes
            .iter()
            .filter(|n| !old.indexes.iter().any(|i| g.same_index(n, i)))
        {
            out.push(g.new_index(&old.name, idx));
        }
    }
    if new.name != old.name {
        out.push(g.scope.rename_table(&old.name, &new.name));
    }
    out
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

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            orig: name.into(),
            ..Default::default()
        }
    }

    fn sample() -> TableDef {
        TableDef {
            name: "t".into(),
            columns: vec![
                ColumnDef {
                    not_null: true,
                    auto_increment: true,
                    ..col("id", "int")
                },
                ColumnDef {
                    default: "'a'".into(),
                    comment: "名称".into(),
                    ..col("name", "varchar(20)")
                },
            ],
            primary_key: vec!["id".into()],
            indexes: vec![IndexDef {
                name: "idx_name".into(),
                columns: vec![IndexPart {
                    column: "name".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn validation() {
        let mut t = sample();
        assert!(validate(DbKind::Mysql, &t).is_ok());
        t.columns[1].name = "ID".into();
        assert_eq!(
            validate(DbKind::Mysql, &t).unwrap_err().i18n,
            "err.design.columnDuplicate"
        );
        t.columns[1].name = "name".into();
        t.columns[1].data_type = " ".into();
        assert_eq!(
            validate(DbKind::Mysql, &t).unwrap_err().i18n,
            "err.design.typeEmpty"
        );
        assert!(validate(DbKind::Sqlite, &t).is_ok());
        t.indexes[0].columns[0].column = "nope".into();
        assert_eq!(
            validate(DbKind::Sqlite, &t).unwrap_err().i18n,
            "err.design.unknownColumn"
        );
    }

    #[test]
    fn create_mysql() {
        let mut t = sample();
        t.engine = "InnoDB".into();
        t.comment = "it's".into();
        assert_eq!(
            create_table(scope(DbKind::Mysql), &t).unwrap(),
            vec![
                "CREATE TABLE `shop`.`t` (\n  `id` int NOT NULL AUTO_INCREMENT,\n  \
                 `name` varchar(20) NULL DEFAULT 'a' COMMENT '名称',\n  PRIMARY KEY (`id`),\n  \
                 INDEX `idx_name` (`name`)\n) ENGINE=InnoDB COMMENT='it''s'"
            ]
        );
    }

    #[test]
    fn create_parts_keeps_mysql_auto_key() {
        let part = |name: &str| IndexPart {
            column: name.into(),
            ..Default::default()
        };
        let mut t = sample();
        t.columns[0].auto_increment = false;
        t.columns.push(ColumnDef {
            not_null: true,
            auto_increment: true,
            ..col("seq", "bigint")
        });
        t.indexes.push(IndexDef {
            name: "idx_seq".into(),
            columns: vec![part("seq")],
            ..Default::default()
        });
        t.indexes.push(IndexDef {
            name: "uk_seq".into(),
            columns: vec![part("seq"), part("name")],
            unique: true,
            ..Default::default()
        });
        let ddl = create_table_parts(scope(DbKind::Mysql), &t).unwrap();
        assert_eq!(
            ddl.create,
            vec![
                "CREATE TABLE `shop`.`t` (\n  `id` int NOT NULL,\n  \
                 `name` varchar(20) NULL DEFAULT 'a' COMMENT '名称',\n  `seq` bigint NOT NULL AUTO_INCREMENT,\n  \
                 PRIMARY KEY (`id`),\n  UNIQUE INDEX `uk_seq` (`seq`, `name`)\n)"
            ]
        );
        assert_eq!(
            ddl.indexes,
            vec![
                "ALTER TABLE `shop`.`t` ADD INDEX `idx_name` (`name`)",
                "ALTER TABLE `shop`.`t` ADD INDEX `idx_seq` (`seq`)"
            ]
        );
        // 没有唯一索引时用普通索引；自增列是主键的第一列时索引都放到后面。
        t.indexes.pop();
        assert!(
            create_table_parts(scope(DbKind::Mysql), &t).unwrap().create[0]
                .contains("INDEX `idx_seq` (`seq`)")
        );
        t.primary_key = vec!["seq".into()];
        assert!(
            create_table_parts(scope(DbKind::Mysql), &t).unwrap().create[0]
                .ends_with("PRIMARY KEY (`seq`)\n)")
        );
    }

    #[test]
    fn create_postgres_and_sqlite() {
        let t = sample();
        assert_eq!(
            create_table(scope(DbKind::Postgres), &t).unwrap(),
            vec![
                "CREATE TABLE \"public\".\"t\" (\n  \"id\" int GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \
                 \"name\" varchar(20) DEFAULT 'a',\n  PRIMARY KEY (\"id\")\n)",
                "CREATE INDEX \"idx_name\" ON \"public\".\"t\" (\"name\")",
                "COMMENT ON COLUMN \"public\".\"t\".\"name\" IS '名称'",
            ]
        );
        let mut t = sample();
        t.columns[0].data_type = "INTEGER".into();
        assert_eq!(
            create_table(scope(DbKind::Sqlite), &t).unwrap(),
            vec![
                "CREATE TABLE \"t\" (\n  \"id\" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,\n  \
                 \"name\" varchar(20) DEFAULT 'a'\n)",
                "CREATE INDEX \"idx_name\" ON \"t\" (\"name\")",
            ]
        );
    }

    #[test]
    fn alter_mysql_columns_and_order() {
        let old = sample();
        let mut new = old.clone();
        // 改名并挪到最前面，新加一列，删除索引。
        new.columns[1].name = "title".into();
        new.columns.swap(0, 1);
        new.columns.push(ColumnDef {
            not_null: true,
            ..col("age", "int")
        });
        new.columns[2].orig.clear();
        new.indexes.clear();
        let sql = alter_table(scope(DbKind::Mysql), &old, &new, &[]).unwrap();
        assert_eq!(
            sql,
            vec![
                "ALTER TABLE `shop`.`t`\n  DROP INDEX `idx_name`,\n  \
                 CHANGE COLUMN `name` `title` varchar(20) NULL DEFAULT 'a' COMMENT '名称' FIRST,\n  \
                 ADD COLUMN `age` int NOT NULL AFTER `id`"
            ]
        );
        assert!(
            alter_table(scope(DbKind::Mysql), &old, &old, &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn alter_mysql_foreign_keys_run_separately() {
        let old = sample();
        let mut new = old.clone();
        new.foreign_keys.push(ForeignKeyDef {
            name: "fk".into(),
            columns: vec!["id".into()],
            ref_table: "u".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            ..Default::default()
        });
        assert_eq!(
            alter_table(scope(DbKind::Mysql), &old, &new, &[]).unwrap(),
            vec![
                "ALTER TABLE `shop`.`t`\n  ADD CONSTRAINT `fk` FOREIGN KEY (`id`) REFERENCES `shop`.`u` (`id`) ON DELETE CASCADE"
            ]
        );
        assert_eq!(
            alter_table(scope(DbKind::Mysql), &new, &old, &[]).unwrap(),
            vec!["ALTER TABLE `shop`.`t`\n  DROP FOREIGN KEY `fk`"]
        );
    }

    #[test]
    fn alter_postgres() {
        let mut old = sample();
        old.primary_key_name = "t_pkey".into();
        let mut new = old.clone();
        new.name = "t2".into();
        new.columns[1].name = "title".into();
        new.columns[1].data_type = "text".into();
        new.columns[1].not_null = true;
        new.columns[1].default.clear();
        new.columns[1].comment.clear();
        // 索引跟着列改名，不用重建。
        new.indexes[0].columns[0].column = "title".into();
        new.checks.push(CheckDef {
            name: "ck".into(),
            expr: "id > 0".into(),
        });
        assert_eq!(
            alter_table(scope(DbKind::Postgres), &old, &new, &[]).unwrap(),
            vec![
                "ALTER TABLE \"public\".\"t\" RENAME TO \"t2\"",
                "ALTER TABLE \"public\".\"t2\" RENAME COLUMN \"name\" TO \"title\"",
                "ALTER TABLE \"public\".\"t2\" ALTER COLUMN \"title\" TYPE text USING \"title\"::text,\n  \
                 ALTER COLUMN \"title\" DROP DEFAULT,\n  ALTER COLUMN \"title\" SET NOT NULL",
                "COMMENT ON COLUMN \"public\".\"t2\".\"title\" IS NULL",
                "ALTER TABLE \"public\".\"t2\" ADD CONSTRAINT \"ck\" CHECK (id > 0)",
            ]
        );
    }

    #[test]
    fn oracle() {
        let scope = Scope {
            kind: DbKind::Oracle,
            database: "SHOP",
            schema: "",
        };
        let mut t = sample();
        t.columns[0].data_type = "NUMBER(10)".into();
        t.columns[1].data_type = "VARCHAR2(20 CHAR)".into();
        t.columns.push(ColumnDef {
            generated: "\"id\" * 2".into(),
            ..col("twice", "NUMBER")
        });
        assert_eq!(
            create_table(scope, &t).unwrap(),
            vec![
                "CREATE TABLE \"SHOP\".\"t\" (\n  \"id\" NUMBER(10) GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \
                 \"name\" VARCHAR2(20 CHAR) DEFAULT 'a',\n  \
                 \"twice\" NUMBER GENERATED ALWAYS AS (\"id\" * 2) VIRTUAL,\n  PRIMARY KEY (\"id\")\n)",
                "CREATE INDEX \"SHOP\".\"idx_name\" ON \"SHOP\".\"t\" (\"name\")",
                "COMMENT ON COLUMN \"SHOP\".\"t\".\"name\" IS '名称'",
            ]
        );
        let mut n = t.clone();
        n.columns[1].name = "title".into();
        n.columns[1].data_type = "VARCHAR2(50 CHAR)".into();
        n.columns[1].default.clear();
        n.columns[1].not_null = true;
        n.columns[2].generated = "\"id\" * 3".into();
        n.columns.push(ColumnDef {
            orig: String::new(),
            ..col("added", "DATE")
        });
        n.indexes[0].columns[0].column = "title".into();
        assert_eq!(
            alter_table(scope, &t, &n, &[]).unwrap(),
            vec![
                "ALTER TABLE \"SHOP\".\"t\" RENAME COLUMN \"name\" TO \"title\"",
                "ALTER TABLE \"SHOP\".\"t\" MODIFY (\n  \"title\" VARCHAR2(50 CHAR) DEFAULT NULL NOT NULL\n)",
                "ALTER TABLE \"SHOP\".\"t\" ADD (\n  \"added\" DATE\n)",
                "ALTER TABLE \"SHOP\".\"t\" MODIFY (\n  \"twice\" GENERATED ALWAYS AS (\"id\" * 3) VIRTUAL\n)",
            ]
        );
        // 已有的列不能改成标识列。
        let mut n = t.clone();
        n.columns[1].auto_increment = true;
        assert_eq!(
            alter_table(scope, &t, &n, &[]).unwrap_err().i18n,
            "err.design.oracleIdentity"
        );
        // 复制的数据写进标识列后，下一个值从已有的最大值之后开始。
        assert_eq!(
            copy_table(scope, &t, "t2", true).unwrap()[3..],
            [
                "INSERT INTO \"SHOP\".\"t2\" (\"id\", \"name\") SELECT \"id\", \"name\" FROM \"SHOP\".\"t\"",
                "ALTER TABLE \"SHOP\".\"t2\" MODIFY (\"id\" GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))",
            ]
        );
    }

    #[test]
    fn sqlite_defaults() {
        for (from, to) in [
            ("1", "1"),
            ("-1.5", "-1.5"),
            ("'a''b'", "'a''b'"),
            ("X'00'", "X'00'"),
            ("CURRENT_TIMESTAMP", "CURRENT_TIMESTAMP"),
            ("(1 + 2)", "(1 + 2)"),
            ("datetime('now')", "(datetime('now'))"),
            ("(1) + (2)", "((1) + (2))"),
            ("1 + 2", "(1 + 2)"),
        ] {
            assert_eq!(sqlite_default(from), to);
        }
    }

    #[test]
    fn alter_sqlite_rebuilds() {
        let mut old = sample();
        old.columns[0].data_type = "INTEGER".into();
        old.indexes[0].sql = "CREATE INDEX idx_name ON t (name) WHERE name <> ''".into();
        let mut new = old.clone();
        new.columns.remove(1);
        new.columns.push(ColumnDef {
            orig: String::new(),
            ..col("age", "INT")
        });
        new.indexes[0].columns[0].column = "age".into();
        let triggers = vec!["CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END".to_string()];
        assert_eq!(
            alter_table(scope(DbKind::Sqlite), &old, &new, &triggers).unwrap(),
            vec![
                "PRAGMA legacy_alter_table = ON",
                "CREATE TABLE \"_rd_new_t\" (\n  \"id\" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,\n  \"age\" INT\n)",
                "INSERT INTO \"_rd_new_t\" (\"id\") SELECT \"id\" FROM \"t\"",
                "DROP TABLE \"t\"",
                "ALTER TABLE \"_rd_new_t\" RENAME TO \"t\"",
                "CREATE INDEX \"idx_name\" ON \"t\" (\"age\")",
                "CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END",
                "PRAGMA legacy_alter_table = OFF",
            ]
        );
        // 只改索引和表名时不重建，未修改的索引不动。
        let mut new = old.clone();
        new.name = "t2".into();
        new.indexes.push(IndexDef {
            name: "idx_id".into(),
            unique: true,
            columns: vec![IndexPart {
                column: "id".into(),
                desc: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(
            alter_table(scope(DbKind::Sqlite), &old, &new, &triggers).unwrap(),
            vec![
                "CREATE UNIQUE INDEX \"idx_id\" ON \"t\" (\"id\" DESC)",
                "ALTER TABLE \"t\" RENAME TO \"t2\"",
            ]
        );
        // 表选项变化要重建。
        let mut new = old.clone();
        new.options = "strict".into();
        assert_eq!(
            alter_table(scope(DbKind::Sqlite), &old, &new, &[]).unwrap()[0],
            "PRAGMA legacy_alter_table = ON"
        );
        old.options = "STRICT".into();
        assert!(
            alter_table(scope(DbKind::Sqlite), &old, &new, &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn postgres_partitions_and_options() {
        let mut parent = sample();
        parent.partition_by = "RANGE (id)".into();
        parent.unlogged = true;
        parent.storage = vec!["fillfactor=70".into()];
        parent.indexes[0].sql = "CREATE INDEX idx_name ON ONLY public.t USING btree (name)".into();
        let sql = create_table_synced(scope(DbKind::Postgres), &parent).unwrap();
        assert!(
            sql[0].starts_with("CREATE UNLOGGED TABLE \"public\".\"t\" ("),
            "{}",
            sql[0]
        );
        assert!(
            sql[0].ends_with(")\nPARTITION BY RANGE (id)\nWITH (fillfactor=70)"),
            "{}",
            sql[0]
        );
        assert_eq!(
            sql[1],
            "CREATE INDEX \"idx_name\" ON ONLY \"public\".\"t\" USING btree (name)"
        );

        let mut part = sample();
        part.name = "t_1".into();
        part.primary_key.clear();
        part.columns.iter_mut().for_each(|c| c.inherited = true);
        part.partition_of = "t".into();
        part.partition_bound = "FOR VALUES FROM (1) TO (10)".into();
        part.indexes[0].name = "t_1_name_idx".into();
        part.indexes[0].sql = "CREATE INDEX t_1_name_idx ON public.t_1 USING btree (name)".into();
        part.indexes[0].attach_to = "idx_name".into();
        let sql = create_table_synced(scope(DbKind::Postgres), &part).unwrap();
        assert_eq!(
            sql[0],
            "CREATE TABLE \"public\".\"t_1\" PARTITION OF \"public\".\"t\"\nFOR VALUES FROM (1) TO (10)"
        );
        assert_eq!(
            sql[2],
            "ALTER INDEX \"public\".\"idx_name\" ATTACH PARTITION \"public\".\"t_1_name_idx\""
        );

        // 分区方式改不了；换分区范围先分离再挂上。
        let mut other = parent.clone();
        other.partition_by = "LIST (id)".into();
        assert_eq!(
            alter_table(scope(DbKind::Postgres), &parent, &other, &[])
                .unwrap_err()
                .i18n,
            "err.design.partitionKey"
        );
        let mut moved = part.clone();
        moved.partition_bound = "FOR VALUES FROM (10) TO (20)".into();
        assert_eq!(
            alter_table(scope(DbKind::Postgres), &part, &moved, &[]).unwrap(),
            vec![
                "ALTER TABLE \"public\".\"t\" DETACH PARTITION \"public\".\"t_1\"",
                "ALTER TABLE \"public\".\"t\" ATTACH PARTITION \"public\".\"t_1\" FOR VALUES FROM (10) TO (20)",
            ]
        );
    }

    #[test]
    fn mysql_table_options() {
        let old = sample();
        let mut new = old.clone();
        new.row_format = "COMPRESSED".into();
        new.key_block_size = Some(8);
        new.partition_by = "HASH (`id`)\nPARTITIONS 4".into();
        assert!(
            create_table(scope(DbKind::Mysql), &new).unwrap()[0].ends_with(
                ") ROW_FORMAT=COMPRESSED KEY_BLOCK_SIZE=8\nPARTITION BY HASH (`id`)\nPARTITIONS 4"
            )
        );
        assert_eq!(
            alter_table(scope(DbKind::Mysql), &old, &new, &[]).unwrap(),
            vec![
                "ALTER TABLE `shop`.`t`\n  ROW_FORMAT=COMPRESSED,\n  KEY_BLOCK_SIZE=8",
                "ALTER TABLE `shop`.`t`\nPARTITION BY HASH (`id`)\nPARTITIONS 4",
            ]
        );
        assert_eq!(
            alter_table(scope(DbKind::Mysql), &new, &old, &[]).unwrap(),
            vec![
                "ALTER TABLE `shop`.`t`\n  ROW_FORMAT=DEFAULT,\n  KEY_BLOCK_SIZE=0",
                "ALTER TABLE `shop`.`t` REMOVE PARTITIONING"
            ]
        );
        // 大小写不同、KEY_BLOCK_SIZE=0 和没写，都不是修改。
        let mut dynamic = old.clone();
        dynamic.row_format = "dynamic".into();
        dynamic.key_block_size = Some(0);
        let mut upper = old.clone();
        upper.row_format = "DYNAMIC".into();
        assert!(
            alter_table(scope(DbKind::Mysql), &dynamic, &upper, &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pg_index_rewrite() {
        assert_eq!(
            pg_index_sql(
                "CREATE UNIQUE INDEX a ON ONLY s.t USING btree (x) WHERE (x > 0);",
                true,
                "\"b\"",
                "\"u\".\"t2\""
            )
            .unwrap(),
            "CREATE UNIQUE INDEX \"b\" ON ONLY \"u\".\"t2\" USING btree (x) WHERE (x > 0)"
        );
        assert!(index_only("CREATE INDEX a ON ONLY s.t USING btree (x)"));
        assert!(!index_only("CREATE INDEX a ON s.t USING btree (x)"));
    }

    #[test]
    fn edited_index_keeps_where_and_include() {
        let extra = " INCLUDE (seq) WHERE (name <> 'a  b')";
        let mut old = sample();
        old.indexes[0].sql =
            format!("CREATE INDEX idx_name ON public.t USING btree (lower(name), name){extra}");
        let mut new = old.clone();
        new.indexes[0].name = "idx_new".into();
        let sql = alter_table(scope(DbKind::Postgres), &old, &new, &[]).unwrap();
        assert!(
            sql.iter()
                .any(|s| s.starts_with("CREATE INDEX \"idx_new\"") && s.ends_with(extra)),
            "{sql:?}"
        );
        // WHERE 里的列改名时跟着改，字符串不动。
        let c = new.columns.iter_mut().find(|c| c.name == "name").unwrap();
        c.name = "title".into();
        for p in new.indexes[0]
            .columns
            .iter_mut()
            .filter(|p| p.column == "name")
        {
            p.column = "title".into();
        }
        old.indexes[0].sql =
            "CREATE INDEX idx_name ON public.t USING btree (name) WHERE (name <> 'name')".into();
        new.indexes[0].sql = old.indexes[0].sql.clone();
        let sql = alter_table(scope(DbKind::Postgres), &old, &new, &[]).unwrap();
        assert!(
            sql.iter()
                .any(|s| s.ends_with(" WHERE (\"title\" <> 'name')")),
            "{sql:?}"
        );
        assert_eq!(
            index_extra(
                DbKind::Sqlite,
                "CREATE INDEX i ON t (a, (b + 1)) WHERE a > 0;"
            ),
            "WHERE a > 0"
        );
        assert_eq!(index_extra(DbKind::Sqlite, "CREATE INDEX i ON t (a)"), "");
        assert_eq!(index_extra(DbKind::Postgres, ""), "");
    }

    #[test]
    fn index_tails() {
        assert_eq!(
            index_tail(
                DbKind::Postgres,
                "CREATE INDEX i ON public.t USING btree (lower(name) text_pattern_ops) WHERE (a > 0)"
            ),
            "btree (lower(name) text_pattern_ops) WHERE (a > 0)"
        );
        assert_eq!(
            index_tail(
                DbKind::Sqlite,
                "CREATE INDEX i ON t (coalesce(a, 'where'))  WHERE  a  IS NOT NULL;"
            ),
            "a IS NOT NULL"
        );
        assert_eq!(index_tail(DbKind::Sqlite, "CREATE INDEX i ON t (a)"), "");
        assert_eq!(index_tail(DbKind::Mysql, "anything"), "");
    }

    #[test]
    fn synced_keeps_index_definitions() {
        let mut old = sample();
        old.indexes[0].sql =
            "CREATE INDEX \"idx_name\" ON \"public\".\"t\" USING btree (name)".into();
        let mut new = old.clone();
        new.indexes[0].sql =
            "CREATE INDEX \"idx_name\" ON \"public\".\"t\" USING btree (name) WHERE (name <> '')"
                .into();
        // 表设计器不看定义；结构同步按定义重建。
        assert!(
            alter_table(scope(DbKind::Postgres), &old, &new, &[])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            alter_table_synced(scope(DbKind::Postgres), &old, &new, &[]).unwrap(),
            vec![
                "DROP INDEX \"public\".\"idx_name\"",
                "CREATE INDEX \"idx_name\" ON \"public\".\"t\" USING btree (name) WHERE (name <> '')",
            ]
        );
        assert_eq!(
            create_table_synced(scope(DbKind::Postgres), &new).unwrap()[1],
            "CREATE INDEX \"idx_name\" ON \"public\".\"t\" USING btree (name) WHERE (name <> '')"
        );
        let fk = ForeignKeyDef {
            name: "fk".into(),
            columns: vec!["id".into()],
            ref_table: "u".into(),
            ref_columns: vec!["id".into()],
            ..Default::default()
        };
        assert_eq!(
            add_foreign_key(scope(DbKind::Postgres), "t", &fk),
            "ALTER TABLE \"public\".\"t\" ADD CONSTRAINT \"fk\" FOREIGN KEY (\"id\") REFERENCES \"public\".\"u\" (\"id\")"
        );
        assert_eq!(
            drop_foreign_key(scope(DbKind::Mysql), "t", &fk),
            "ALTER TABLE `shop`.`t` DROP FOREIGN KEY `fk`"
        );
    }
}
