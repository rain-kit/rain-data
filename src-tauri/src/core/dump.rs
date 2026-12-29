//! 转储：把数据库（或其中选中的对象）写成可以直接执行的 SQL 文件，不依赖 mysqldump、pg_dump。
//!
//! 在一个快照事务里读取，保证结构和数据一致。顺序按依赖排好：
//! Oracle、达梦、SQL Server 和 PostgreSQL 一样，外键放在数据之后；SQL Server 的每条语句单独一个批次；PostgreSQL 是序列、函数、表、数据、索引、序列当前值、外键、视图、触发器；外键最后加，避免表之间互相引用。
//! MySQL 关掉外键检查后按序列、表、数据、视图、例程、触发器、事件的顺序写；SQLite 是表、数据、视图、触发器。
//!
//! MySQL、PostgreSQL 的表按结构模型（[`TableDef`]）生成，与表设计器、数据传输用同一套生成逻辑；
//! 读不出模型的表（PostgreSQL 的外部表等）用数据库自己的定义。SQLite 保存的就是建表时的原文，直接用它。

use std::collections::HashSet;
use std::io::{self, Write};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::db::{
    Cell, Column, ColumnInfo, DbError, DbKind, ObjRef, ObjectKind, ResultSink, Session,
    query_scalar, query_strings, terminate,
};
use super::export::is_number;
use super::schema::{ColumnDef, TableDef};
use super::sql::clickhouse;
use super::sql::ddl::Scope;
use super::sql::design;
use super::sql::dml::{bin_literal, multi_row_files, text_literal, typed_literal};
use super::sql::split::finish;
use super::sync::schema::{READ_BATCH, table_order, topo_order};

/// 一条 INSERT 最多的行数和字节数。
const INSERT_ROWS: usize = 500;
const INSERT_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Content {
    Structure,
    Data,
    #[default]
    Both,
}

impl Content {
    fn structure(self) -> bool {
        self != Content::Data
    }
    fn data(self) -> bool {
        self != Content::Structure
    }
}

pub struct DumpSpec<'a> {
    pub kind: DbKind,
    pub database: &'a str,
    pub schema: &'a str,
    /// 要转储的对象，为空时转储全部。
    pub objects: &'a [ObjRef],
    pub content: Content,
    /// 创建前先删除已有的对象。
    pub drop: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpProgress {
    /// 正在处理的对象。
    pub object: String,
    /// 已处理的步骤数和总步骤数（结构和数据各算一步）。
    pub done: usize,
    pub total: usize,
    /// 已写出的数据行数。
    pub rows: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    #[error("{0}")]
    Db(#[from] DbError),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, DumpError>;

/// 转储过程中的进度和取消。
pub trait Monitor: Send {
    fn stopped(&self) -> bool;
    fn progress(&mut self, p: &DumpProgress);
}

type Out<'a> = dyn Write + Send + 'a;

struct Dumper<'a, 'o> {
    s: &'a mut dyn Session,
    spec: &'a DumpSpec<'a>,
    out: &'a mut Out<'o>,
    mon: &'a mut dyn Monitor,
    p: DumpProgress,
    backslash_escapes: bool,
}

/// 名称加引号，PostgreSQL 带上模式。
fn file_name(spec: &DumpSpec, name: &str) -> String {
    match spec.kind {
        DbKind::Postgres | DbKind::Mssql => spec.kind.qualified("", spec.schema, name),
        _ => spec.kind.quote_ident(name),
    }
}

/// SQL 文件开头的会话设置：关闭外键检查、时区设为 UTC 等，由 [`postamble`] 恢复。
pub fn preamble(kind: DbKind, backslash_escapes: bool, schema: &str) -> String {
    match kind {
        DbKind::Mysql => {
            let mode = if backslash_escapes {
                "NO_AUTO_VALUE_ON_ZERO"
            } else {
                "NO_AUTO_VALUE_ON_ZERO,NO_BACKSLASH_ESCAPES"
            };
            format!(
                "SET NAMES utf8mb4;\n\
                 SET @OLD_FOREIGN_KEY_CHECKS = @@FOREIGN_KEY_CHECKS;\n\
                 SET FOREIGN_KEY_CHECKS = 0;\n\
                 SET @OLD_SQL_MODE = @@SQL_MODE;\n\
                 SET SQL_MODE = '{mode}';\n\
                 SET @OLD_TIME_ZONE = @@TIME_ZONE;\n\
                 SET TIME_ZONE = '+00:00';\n\n"
            )
        }
        DbKind::Postgres => {
            let mut h = "SET client_encoding = 'UTF8';\n\
                         SET standard_conforming_strings = on;\n\
                         SET check_function_bodies = false;\n\
                         SET client_min_messages = warning;\n\
                         SET TIME ZONE 'UTC';\n\n"
                .to_string();
            if schema != "public" && !schema.is_empty() {
                h.push_str(&format!(
                    "CREATE SCHEMA IF NOT EXISTS {};\n\n",
                    kind.quote_ident(schema)
                ));
            }
            h
        }
        // 值写成文本，靠会话的格式转换成日期和数字。
        DbKind::Oracle => "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS';\n\
             ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF';\n\
             ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZR';\n\
             ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,';\n\
             ALTER SESSION SET TIME_ZONE = '+00:00';\n\n"
            .into(),
        DbKind::Dameng => "SET TIME ZONE '+00:00';\n\n".into(),
        // 日期写成年月日的顺序，不受登录名的语言影响。
        DbKind::Mssql => {
            let mut h =
                "SET NOCOUNT ON;\nSET ANSI_NULLS ON;\nSET QUOTED_IDENTIFIER ON;\nSET DATEFORMAT ymd;\nGO\n\n"
                    .to_string();
            if !schema.is_empty() && schema != "dbo" {
                let create = format!("CREATE SCHEMA {}", kind.quote_ident(schema));
                h.push_str(&format!(
                    "IF SCHEMA_ID({}) IS NULL EXEC({});\nGO\n\n",
                    text_literal(kind, schema, false),
                    text_literal(kind, &create, false)
                ));
            }
            h
        }
        DbKind::Clickhouse => String::new(),
        DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => {
            "PRAGMA foreign_keys = OFF;\nBEGIN TRANSACTION;\n\n".into()
        }
    }
}

pub fn postamble(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Mysql => {
            "\nSET TIME_ZONE = @OLD_TIME_ZONE;\n\
             SET SQL_MODE = @OLD_SQL_MODE;\n\
             SET FOREIGN_KEY_CHECKS = @OLD_FOREIGN_KEY_CHECKS;\n"
        }
        DbKind::Postgres | DbKind::Mssql => "",
        DbKind::Oracle | DbKind::Dameng => "\nCOMMIT;\n",
        DbKind::Clickhouse => "",
        DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => {
            "\nCOMMIT;\nPRAGMA foreign_keys = ON;\n"
        }
    }
}

/// 对象存在时删除它。name 把对象名换成带引号（和模式）的完整名称。
pub fn drop_if_exists(
    kind: DbKind,
    o: &ObjRef,
    name: &dyn Fn(&str) -> String,
    cascade: bool,
) -> String {
    let pg = kind == DbKind::Postgres;
    // 达梦删除被引用的表时要写 CASCADE，外键一起删除。
    let dm_table = kind == DbKind::Dameng && o.kind == ObjectKind::Table;
    let cascade = if cascade && pg || dm_table {
        " CASCADE"
    } else {
        ""
    };
    let n = name(&o.name);
    if kind == DbKind::Oracle {
        return oracle_drop(o.kind, &n);
    }
    if kind == DbKind::Mssql {
        return mssql_drop(o.kind, &n);
    }
    match o.kind {
        ObjectKind::Table => format!("DROP TABLE IF EXISTS {n}{cascade}"),
        ObjectKind::View => format!("DROP VIEW IF EXISTS {n}{cascade}"),
        // ClickHouse 的物化视图用 DROP VIEW 删除。
        ObjectKind::MaterializedView if kind == DbKind::Clickhouse => {
            format!("DROP VIEW IF EXISTS {n}")
        }
        ObjectKind::MaterializedView => format!("DROP MATERIALIZED VIEW IF EXISTS {n}{cascade}"),
        ObjectKind::Sequence => format!("DROP SEQUENCE IF EXISTS {n}{cascade}"),
        ObjectKind::Function if pg => format!("DROP FUNCTION IF EXISTS {n}({}){cascade}", o.args),
        ObjectKind::Procedure if pg => format!("DROP PROCEDURE IF EXISTS {n}({}){cascade}", o.args),
        ObjectKind::Function => format!("DROP FUNCTION IF EXISTS {n}"),
        ObjectKind::Procedure => format!("DROP PROCEDURE IF EXISTS {n}"),
        ObjectKind::Trigger if pg => format!(
            "DROP TRIGGER IF EXISTS {} ON {}",
            kind.quote_ident(&o.name),
            name(&o.table)
        ),
        ObjectKind::Trigger => format!("DROP TRIGGER IF EXISTS {n}"),
        ObjectKind::Event => format!("DROP EVENT IF EXISTS {n}"),
        ObjectKind::Package => format!("DROP PACKAGE IF EXISTS {n}"),
        ObjectKind::Type => format!("DROP TYPE IF EXISTS {n}"),
        ObjectKind::Synonym => format!("DROP SYNONYM IF EXISTS {n}"),
        ObjectKind::Dictionary => format!("DROP DICTIONARY IF EXISTS {n}"),
    }
}

/// SQL Server 2016 才有 DROP ... IF EXISTS，这里的写法 2012 也能执行。
fn mssql_drop(kind: ObjectKind, name: &str) -> String {
    let lit = text_literal(DbKind::Mssql, name, false);
    let what = match kind {
        ObjectKind::Type => return format!("IF TYPE_ID({lit}) IS NOT NULL DROP TYPE {name}"),
        ObjectKind::View | ObjectKind::MaterializedView => "VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Sequence => "SEQUENCE",
        ObjectKind::Synonym => "SYNONYM",
        ObjectKind::Table | ObjectKind::Event | ObjectKind::Package | ObjectKind::Dictionary => {
            "TABLE"
        }
    };
    format!("IF OBJECT_ID({lit}) IS NOT NULL DROP {what} {name}")
}

/// Oracle 23ai 以前没有 IF EXISTS：放在匿名块里执行，忽略对象不存在的错误。
fn oracle_drop(kind: ObjectKind, name: &str) -> String {
    let what = match kind {
        ObjectKind::Table => "TABLE",
        ObjectKind::View => "VIEW",
        ObjectKind::MaterializedView => "MATERIALIZED VIEW",
        ObjectKind::Sequence => "SEQUENCE",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Event => "EVENT",
        ObjectKind::Package => "PACKAGE",
        ObjectKind::Type => "TYPE",
        ObjectKind::Synonym => "SYNONYM",
        ObjectKind::Dictionary => "DICTIONARY",
    };
    let tail = if kind == ObjectKind::Table {
        " CASCADE CONSTRAINTS"
    } else {
        ""
    };
    format!(
        "BEGIN\n  EXECUTE IMMEDIATE {};\nEXCEPTION WHEN OTHERS THEN\n  \
         IF SQLCODE NOT IN (-942, -1434, -2289, -4043, -4080, -12003) THEN RAISE; END IF;\nEND;",
        text_literal(DbKind::Oracle, &format!("DROP {what} {name}{tail}"), false)
    )
}

/// 一张表的数据：写成多行 INSERT，Oracle 每行一条。
struct InsertSink<'a, 'o> {
    out: &'a mut Out<'o>,
    mon: &'a mut dyn Monitor,
    p: &'a mut DumpProgress,
    kind: DbKind,
    backslash_escapes: bool,
    /// INSERT INTO t (列) [OVERRIDING SYSTEM VALUE] VALUES
    head: String,
    numeric: Vec<bool>,
    types: Vec<String>,
    error: Option<DumpError>,
    first_set: bool,
}

impl InsertSink<'_, '_> {
    fn value(&self, i: usize, c: &Cell, s: &mut String) {
        match c {
            Cell::Null => s.push_str("NULL"),
            Cell::Bin { hex, .. } => s.push_str(&bin_literal(self.kind, hex)),
            Cell::Text(v) if self.numeric.get(i) == Some(&true) && is_number(v) => s.push_str(v),
            Cell::Text(v) => {
                let ty = self.types.get(i).map_or("", String::as_str);
                s.push_str(&typed_literal(self.kind, ty, v, self.backslash_escapes));
            }
        }
    }

    fn write(&mut self, rows: &[Vec<Cell>]) -> io::Result<()> {
        let mut s = String::new();
        let mut n = 0;
        let max = if multi_row_files(self.kind) {
            INSERT_ROWS
        } else {
            1
        };
        // SQL Server 的批次要整个编译，每条 INSERT 单独一个。
        let end = if self.kind == DbKind::Mssql {
            ";\nGO\n"
        } else {
            ";\n"
        };
        for row in rows {
            if n == 0 {
                s.push_str(&self.head);
                s.push('\n');
            } else {
                s.push_str(",\n");
            }
            s.push('(');
            for (i, c) in row.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                self.value(i, c, &mut s);
            }
            s.push(')');
            n += 1;
            if n >= max || s.len() >= INSERT_BYTES {
                s.push_str(end);
                self.out.write_all(s.as_bytes())?;
                s.clear();
                n = 0;
            }
        }
        if n > 0 {
            s.push_str(end);
            self.out.write_all(s.as_bytes())?;
        }
        Ok(())
    }
}

#[async_trait]
impl ResultSink for InsertSink<'_, '_> {
    fn binary_limit(&self) -> usize {
        usize::MAX
    }

    async fn columns(&mut self, columns: Vec<Column>) {
        if self.first_set {
            self.numeric = columns.iter().map(|c| c.numeric).collect();
            self.types = columns.into_iter().map(|c| c.type_name).collect();
        }
    }

    async fn rows(&mut self, rows: Vec<Vec<Cell>>) -> bool {
        if !self.first_set || self.error.is_some() {
            return false;
        }
        if self.mon.stopped() {
            self.error = Some(DumpError::Cancelled);
            return false;
        }
        if let Err(e) = self.write(&rows) {
            self.error = Some(e.into());
            return false;
        }
        self.p.rows += rows.len() as u64;
        self.mon.progress(self.p);
        true
    }

    async fn done(&mut self, _affected: Option<u64>) {
        self.first_set = false;
    }
}

/// 按名称引用排序视图：引用了别的视图的排在后面。环形引用时保持原顺序。
pub fn sort_views(views: Vec<(ObjRef, String)>) -> Vec<(ObjRef, String)> {
    let names: Vec<String> = views.iter().map(|(o, _)| o.name.clone()).collect();
    let deps: Vec<Vec<usize>> = views
        .iter()
        .enumerate()
        .map(|(i, (_, ddl))| {
            (0..views.len())
                .filter(|&j| j != i && mentions(ddl, &names[j]))
                .collect()
        })
        .collect();
    let mut slots: Vec<Option<(ObjRef, String)>> = views.into_iter().map(Some).collect();
    topo_order(&deps)
        .into_iter()
        .map(|i| slots[i].take().unwrap())
        .collect()
}

/// 定义里是否作为完整的标识符出现了这个名称（不区分大小写）。
pub fn mentions(ddl: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let hay = ddl.to_lowercase();
    let needle = name.to_lowercase();
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut from = 0;
    while let Some(i) = hay[from..].find(&needle) {
        let start = from + i;
        let end = start + needle.len();
        let before = hay[..start].chars().next_back();
        let after = hay[end..].chars().next();
        if !before.is_some_and(ident) && !after.is_some_and(ident) {
            return true;
        }
        from = start + needle.len().max(1);
        while !hay.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

fn join_statements(stmts: &[String]) -> String {
    stmts
        .iter()
        .map(|s| terminate(s))
        .collect::<Vec<_>>()
        .join("\n")
}

fn table_ref(name: &str) -> ObjRef {
    ObjRef {
        kind: ObjectKind::Table,
        name: name.to_string(),
        table: String::new(),
        args: String::new(),
    }
}

impl Dumper<'_, '_> {
    fn w(&mut self, s: &str) -> Result<()> {
        self.out.write_all(s.as_bytes())?;
        Ok(())
    }

    fn check(&self) -> Result<()> {
        if self.mon.stopped() {
            Err(DumpError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn step(&mut self, object: &str) -> Result<()> {
        self.check()?;
        self.p.object = object.to_string();
        self.mon.progress(&self.p);
        Ok(())
    }

    fn lit(&self, s: &str) -> String {
        text_literal(self.spec.kind, s, self.backslash_escapes)
    }

    async fn rows(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
        Ok(query_strings(self.s, sql).await?)
    }

    /// 生成表结构时用的范围：MySQL、SQLite 不带库名，还原到哪个库都可以；PostgreSQL、SQL Server 带模式名。
    fn scope(&self) -> Scope<'_> {
        let schema = if matches!(self.spec.kind, DbKind::Postgres | DbKind::Mssql) {
            self.spec.schema
        } else {
            ""
        };
        Scope {
            kind: self.spec.kind,
            database: "",
            schema,
        }
    }

    /// 表的结构模型，按外键和父表排好（被引用的、父表在前）；读不出模型的表放在第二个返回值里。
    async fn table_models(&mut self, tables: &[ObjRef]) -> Result<(Vec<TableDef>, Vec<ObjRef>)> {
        let spec = self.spec;
        let names: Vec<String> = tables.iter().map(|o| o.name.clone()).collect();
        let mut defs = Vec::new();
        for chunk in names.chunks(self.s.read_batch()) {
            self.check()?;
            defs.extend(self.s.table_defs(spec.database, spec.schema, chunk).await?);
        }
        let found: HashSet<String> = defs.iter().map(|d| d.name.to_lowercase()).collect();
        let rest = tables
            .iter()
            .filter(|o| !found.contains(&o.name.to_lowercase()))
            .cloned()
            .collect();
        let order = table_order(&defs);
        let mut slots: Vec<Option<TableDef>> = defs.into_iter().map(Some).collect();
        Ok((
            order.into_iter().filter_map(|i| slots[i].take()).collect(),
            rest,
        ))
    }

    async fn objects(&mut self) -> Result<Vec<ObjRef>> {
        if !self.spec.objects.is_empty() {
            return Ok(self.spec.objects.to_vec());
        }
        Ok(self
            .s
            .objects(self.spec.database, self.spec.schema)
            .await?
            .into_iter()
            .map(|o| ObjRef {
                kind: o.kind,
                name: o.name,
                table: o.table,
                args: o.args,
            })
            .collect())
    }

    fn drop_sql(&self, o: &ObjRef) -> String {
        let spec = self.spec;
        let cascade = spec.kind == DbKind::Postgres;
        let sql = drop_if_exists(spec.kind, o, &|n| file_name(spec, n), cascade);
        format!("{}\n", finish(&sql, spec.kind))
    }

    async fn header(&mut self) -> Result<()> {
        let spec = self.spec;
        let version = self.s.server_version().await.unwrap_or_default();
        let kind = match spec.kind {
            DbKind::Mysql => "MySQL",
            DbKind::Postgres => "PostgreSQL",
            DbKind::Oracle => "Oracle",
            DbKind::Dameng => "DM",
            DbKind::Mssql => "SQL Server",
            DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => "SQLite",
            DbKind::Clickhouse => "ClickHouse",
        };
        let mut h = format!(
            "-- Rain Data SQL Dump\n--\n-- Server: {kind} {version}\n-- Database: {}\n",
            spec.database
        );
        if !spec.schema.is_empty() {
            h.push_str(&format!("-- Schema: {}\n", spec.schema));
        }
        h.push_str(&format!(
            "-- Date: {}\n\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        ));
        h.push_str(&preamble(spec.kind, self.backslash_escapes, spec.schema));
        self.w(&h)
    }

    async fn footer(&mut self) -> Result<()> {
        self.w(postamble(self.spec.kind))
    }

    /// 在快照事务里读取，保证各表的数据是同一时刻的。
    async fn snapshot(&mut self) -> Result<()> {
        let stmts: &[&str] = match self.spec.kind {
            DbKind::Mysql => &[
                "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                "SET time_zone = '+00:00'",
                "START TRANSACTION WITH CONSISTENT SNAPSHOT",
            ],
            DbKind::Postgres => &["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"],
            DbKind::Oracle => &[
                "ALTER SESSION SET TIME_ZONE = '+00:00'",
                "SET TRANSACTION READ ONLY",
            ],
            DbKind::Dameng => &[
                "SET TIME ZONE '+00:00'",
                "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            ],
            DbKind::Mssql => &[super::sql::dml::MSSQL_SNAPSHOT],
            DbKind::Clickhouse => &[],
            DbKind::Sqlite | DbKind::Redis | DbKind::Elasticsearch | DbKind::Opensearch => {
                &["BEGIN"]
            }
        };
        for sql in stmts {
            self.s
                .execute(sql, &mut super::db::Collect::default())
                .await?;
        }
        Ok(())
    }

    fn section(&mut self, title: &str) -> Result<()> {
        self.w(&format!(
            "\n-- ----------------------------\n-- {title}\n-- ----------------------------\n"
        ))
    }

    /// 表的数据。生成列不能写入，跳过。
    async fn data(&mut self, table: &str, cols: &[ColumnInfo], overriding: bool) -> Result<()> {
        let spec = self.spec;
        let cols: Vec<&ColumnInfo> = cols.iter().filter(|c| !c.generated).collect();
        if cols.is_empty() {
            return Ok(());
        }
        let list = cols
            .iter()
            .map(|c| spec.kind.quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let source = spec.kind.qualified(spec.database, spec.schema, table);
        // ONLY：继承和分区的子表单独转储，父表只取自己的行。
        let only = if spec.kind == DbKind::Postgres {
            "ONLY "
        } else {
            ""
        };
        let sql = format!("SELECT {list} FROM {only}{source}");
        let head = format!(
            "INSERT INTO {} ({list}){} VALUES",
            file_name(spec, table),
            if overriding {
                " OVERRIDING SYSTEM VALUE"
            } else {
                ""
            }
        );
        let mut sink = InsertSink {
            out: &mut *self.out,
            mon: &mut *self.mon,
            p: &mut self.p,
            kind: spec.kind,
            backslash_escapes: self.backslash_escapes,
            head,
            numeric: Vec::new(),
            types: Vec::new(),
            error: None,
            first_set: true,
        };
        let r = self.s.execute(&sql, &mut sink).await;
        if let Some(e) = sink.error.take() {
            return Err(e);
        }
        r?;
        Ok(())
    }

    async fn run(&mut self) -> Result<()> {
        let spec = self.spec;
        if spec.kind == DbKind::Mysql {
            self.backslash_escapes = !query_scalar(self.s, "SELECT @@SESSION.sql_mode")
                .await?
                .contains("NO_BACKSLASH_ESCAPES");
        }
        self.snapshot().await?;
        let objects = self.objects().await?;
        match spec.kind {
            DbKind::Postgres => self.run_pg(objects).await,
            DbKind::Oracle | DbKind::Dameng | DbKind::Mssql => self.run_oracle(objects).await,
            _ => self.run_other(objects).await,
        }
    }

    fn by_kind(objects: &[ObjRef], kinds: &[ObjectKind]) -> Vec<ObjRef> {
        objects
            .iter()
            .filter(|o| kinds.contains(&o.kind))
            .cloned()
            .collect()
    }

    /// 对象的定义，每批一起读；不存在的对象跳过。
    async fn ddls(&mut self, list: Vec<ObjRef>) -> Result<Vec<(ObjRef, String)>> {
        let spec = self.spec;
        let mut out = Vec::new();
        for chunk in list.chunks(READ_BATCH) {
            self.check()?;
            let ddls = self.s.ddls(spec.database, spec.schema, chunk).await?;
            out.extend(
                chunk
                    .iter()
                    .cloned()
                    .zip(ddls)
                    .filter_map(|(o, d)| d.map(|d| (o, d))),
            );
        }
        // ClickHouse 的定义里都带着库名。
        if spec.kind == DbKind::Clickhouse && !out.is_empty() {
            let all = self.s.objects(spec.database, spec.schema).await?;
            let names: HashSet<String> = all.into_iter().map(|o| o.name).collect();
            for (_, d) in &mut out {
                *d = clickhouse::strip_database(d, spec.database, &names);
            }
        }
        Ok(out)
    }

    fn write_drops(&mut self, groups: &[&[(ObjRef, String)]]) -> Result<()> {
        if !self.spec.drop || !self.spec.content.structure() {
            return Ok(());
        }
        let mut s = String::new();
        for g in groups.iter().rev() {
            for (o, _) in g.iter().rev() {
                s.push_str(&self.drop_sql(o));
            }
        }
        if !s.is_empty() {
            self.section("Drop")?;
            self.w(&s)?;
        }
        Ok(())
    }

    fn write_ddls(&mut self, title: &str, list: &[(ObjRef, String)]) -> Result<()> {
        if !self.spec.content.structure() || list.is_empty() {
            return Ok(());
        }
        self.section(title)?;
        for (o, d) in list {
            self.step(&o.name)?;
            // 视图、过程等的 CREATE 必须是批次的第一条语句。
            if self.spec.kind == DbKind::Mssql {
                self.w(&format!("{}\n\n", finish(d, DbKind::Mssql)))?;
            } else {
                self.w(&format!("{d}\n\n"))?;
            }
            self.p.done += 1;
        }
        Ok(())
    }

    /// 索引、外键这类一条接一条的语句。
    fn write_statements(&mut self, title: &str, stmts: &[String]) -> Result<()> {
        if !self.spec.content.structure() || stmts.is_empty() {
            return Ok(());
        }
        self.section(title)?;
        let text = if self.spec.kind == DbKind::Mssql {
            let list: Vec<String> = stmts.iter().map(|s| finish(s, DbKind::Mssql)).collect();
            list.join("\n")
        } else {
            join_statements(stmts)
        };
        self.w(&format!("{text}\n"))
    }

    /// MySQL、SQLite 和 ClickHouse。
    async fn run_other(&mut self, objects: Vec<ObjRef>) -> Result<()> {
        let spec = self.spec;
        let structure = spec.content.structure();
        let table_objs = Self::by_kind(&objects, &[ObjectKind::Table]);
        // 序列（MariaDB）在前：表的默认值可能用到。
        let mut tables = if structure {
            self.ddls(Self::by_kind(&objects, &[ObjectKind::Sequence]))
                .await?
        } else {
            Vec::new()
        };
        if !structure {
            tables.extend(table_objs.into_iter().map(|o| (o, String::new())));
        } else if spec.kind == DbKind::Mysql {
            let (defs, mut rest) = self.table_models(&table_objs).await?;
            for d in defs {
                match design::create_table_synced(self.scope(), &d) {
                    Ok(stmts) => tables.push((table_ref(&d.name), join_statements(&stmts))),
                    Err(_) => rest.push(table_ref(&d.name)),
                }
            }
            tables.extend(self.ddls(rest).await?);
        } else {
            tables.extend(self.ddls(table_objs).await?);
        }
        let (views, routines, triggers, events) = if structure {
            // 物化视图和字典（ClickHouse）放在数据之后建，写入数据时不会触发物化视图。
            let kinds = [
                ObjectKind::Dictionary,
                ObjectKind::View,
                ObjectKind::MaterializedView,
            ];
            let views = sort_views(self.ddls(Self::by_kind(&objects, &kinds)).await?);
            let routines = self
                .ddls(Self::by_kind(
                    &objects,
                    &[ObjectKind::Function, ObjectKind::Procedure],
                ))
                .await?;
            let triggers = self
                .ddls(Self::by_kind(&objects, &[ObjectKind::Trigger]))
                .await?;
            let events = self
                .ddls(Self::by_kind(&objects, &[ObjectKind::Event]))
                .await?;
            (views, routines, triggers, events)
        } else {
            Default::default()
        };
        let data_tables: Vec<String> = if spec.content.data() {
            tables
                .iter()
                .filter(|(o, _)| o.kind == ObjectKind::Table)
                .map(|(o, _)| o.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.p.total = if structure {
            tables.len() + views.len() + routines.len() + triggers.len() + events.len()
        } else {
            0
        } + data_tables.len();

        self.header().await?;
        self.write_drops(&[&tables, &routines, &views, &triggers, &events])?;
        self.write_ddls("Tables", &tables)?;
        if !data_tables.is_empty() {
            self.section("Data")?;
        }
        for t in &data_tables {
            self.step(t)?;
            let cols = self.s.columns(spec.database, spec.schema, t).await?;
            self.data(t, &cols, false).await?;
            self.p.done += 1;
        }
        // 视图可能调用函数，函数要先建好。
        self.write_ddls("Routines", &routines)?;
        self.write_ddls("Views", &views)?;
        self.write_ddls("Triggers", &triggers)?;
        self.write_ddls("Events", &events)?;
        self.footer().await
    }

    /// Oracle、达梦和 SQL Server：外键在数据之后加；标识列先改成可以写入指定的值，数据写完再恢复。
    async fn run_oracle(&mut self, objects: Vec<ObjRef>) -> Result<()> {
        let spec = self.spec;
        let kind = spec.kind;
        let structure = spec.content.structure();
        let data = spec.content.data();
        let (defs, rest) = self
            .table_models(&Self::by_kind(&objects, &[ObjectKind::Table]))
            .await?;
        let mut tables: Vec<(ObjRef, String)> = Vec::new();
        let (mut indexes, mut fks) = (Vec::new(), Vec::new());
        let mut fallback = rest;
        for d in &defs {
            // 有数据时标识列先建成 BY DEFAULT，恢复见下面。
            let mut open = d.clone();
            let filled = data && d.temporary.is_empty();
            for c in open
                .columns
                .iter_mut()
                .filter(|c| filled && c.auto_increment)
            {
                c.always = false;
            }
            match design::create_table_parts(self.scope(), &open) {
                Ok(p) => {
                    tables.push((table_ref(&d.name), join_statements(&p.create)));
                    indexes.extend(p.indexes);
                    fks.extend(p.foreign_keys);
                }
                Err(_) => fallback.push(table_ref(&d.name)),
            }
        }
        tables.extend(self.ddls(fallback).await?);
        // 临时表的数据只在写入它的会话里。
        let filled: Vec<&TableDef> = defs.iter().filter(|d| d.temporary.is_empty()).collect();
        let (sequences, types, synonyms, routines, views, triggers) = if structure {
            let kinds = [
                ObjectKind::Function,
                ObjectKind::Procedure,
                ObjectKind::Package,
            ];
            (
                self.ddls(Self::by_kind(&objects, &[ObjectKind::Sequence]))
                    .await?,
                sort_views(
                    self.ddls(Self::by_kind(&objects, &[ObjectKind::Type]))
                        .await?,
                ),
                self.ddls(Self::by_kind(&objects, &[ObjectKind::Synonym]))
                    .await?,
                self.ddls(Self::by_kind(&objects, &kinds)).await?,
                sort_views(
                    self.ddls(Self::by_kind(
                        &objects,
                        &[ObjectKind::View, ObjectKind::MaterializedView],
                    ))
                    .await?,
                ),
                self.ddls(Self::by_kind(&objects, &[ObjectKind::Trigger]))
                    .await?,
            )
        } else {
            Default::default()
        };
        self.p.total = if structure {
            [
                &sequences, &types, &tables, &synonyms, &routines, &views, &triggers,
            ]
            .iter()
            .map(|v| v.len())
            .sum::<usize>()
        } else {
            0
        } + if data { filled.len() } else { 0 };

        self.header().await?;
        self.write_drops(&[
            &sequences, &types, &tables, &routines, &synonyms, &views, &triggers,
        ])?;
        self.write_ddls("Sequences", &sequences)?;
        // 表的列可能用到自定义类型。
        self.write_ddls("Types", &types)?;
        self.write_ddls("Tables", &tables)?;
        if data && !filled.is_empty() {
            self.section("Data")?;
            for d in filled {
                self.step(&d.name)?;
                let table = file_name(spec, &d.name);
                let auto: Vec<&ColumnDef> = d.columns.iter().filter(|c| c.auto_increment).collect();
                // 达梦和 SQL Server 写入前后切换 IDENTITY_INSERT，不用改列。
                let switch = matches!(kind, DbKind::Dameng | DbKind::Mssql) && !auto.is_empty();
                let set = |on: bool| finish(&design::identity_insert(&table, on), kind);
                if switch {
                    self.w(&format!("{}\n", set(true)))?;
                } else if !structure {
                    for c in auto.iter().filter(|c| c.always) {
                        self.w(&format!("{};\n", design::identity_open(&table, &c.name)))?;
                    }
                }
                let cols = self.s.columns(spec.database, spec.schema, &d.name).await?;
                self.data(&d.name, &cols, false).await?;
                if switch {
                    self.w(&format!("{}\n", set(false)))?;
                    self.p.done += 1;
                    continue;
                }
                for c in auto {
                    self.w(&format!("{};\n", design::identity_close(&table, c)))?;
                }
                self.p.done += 1;
            }
        }
        self.write_statements("Indexes", &indexes)?;
        self.write_statements("Foreign keys", &fks)?;
        self.write_ddls("Synonyms", &synonyms)?;
        let routines: Vec<_> = routines
            .into_iter()
            .map(|(o, d)| (o, finish(&d, kind)))
            .collect();
        self.write_ddls("Routines", &routines)?;
        self.write_ddls("Views", &views)?;
        self.write_ddls("Triggers", &triggers)?;
        self.footer().await
    }

    /// PostgreSQL：外键和序列当前值单独处理。
    async fn run_pg(&mut self, mut objects: Vec<ObjRef>) -> Result<()> {
        let spec = self.spec;
        let structure = spec.content.structure();
        let schema_lit = self.lit(spec.schema);

        let mut tables: Vec<(ObjRef, String)> = Vec::new();
        // 数据之后再建的索引和外键。
        let mut indexes: Vec<String> = Vec::new();
        let mut fks: Vec<String> = Vec::new();
        // 有自己数据的表：分区表本身没有数据，外部表的数据不在这个库里。
        let mut data_tables = Vec::new();
        let (defs, rest) = self
            .table_models(&Self::by_kind(&objects, &[ObjectKind::Table]))
            .await?;
        let mut fallback = rest;
        for d in &defs {
            match design::create_table_parts(self.scope(), d) {
                Ok(p) => {
                    tables.push((table_ref(&d.name), join_statements(&p.create)));
                    indexes.extend(p.indexes);
                    fks.extend(p.foreign_keys);
                    if d.partition_by.is_empty() {
                        data_tables.push(d.name.clone());
                    }
                }
                Err(_) => fallback.push(table_ref(&d.name)),
            }
        }
        tables.extend(self.ddls(fallback).await?);

        // 标识列和 serial 列：(表名, 列名, 是否标识列)
        let mut serials: Vec<(String, String, bool)> = Vec::new();
        let names: HashSet<&str> = tables.iter().map(|(o, _)| o.name.as_str()).collect();
        let rows = self
            .rows(&format!(
                "SELECT c.relname::text, a.attname::text, a.attidentity <> '', s.relname::text \
                 FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace cn ON cn.oid = c.relnamespace \
                 JOIN pg_depend d ON d.refobjid = a.attrelid AND d.refobjsubid = a.attnum \
                   AND d.classid = 'pg_class'::regclass AND d.deptype IN ('a', 'i') \
                 JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
                 JOIN pg_namespace n ON n.oid = s.relnamespace \
                 WHERE cn.nspname = {schema_lit} AND n.nspname = {schema_lit} ORDER BY c.relname, a.attnum"
            ))
            .await?;
        for r in rows {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            let mut next = || it.next().unwrap_or_default();
            let (table, col, identity, seq) = (next(), next(), next() == "t", next());
            if !names.contains(table.as_str()) {
                continue;
            }
            // serial 列用的序列没选中时也要一起转储，否则建表时默认值引用的序列不存在。
            if !identity
                && !objects
                    .iter()
                    .any(|x| x.kind == ObjectKind::Sequence && x.name == seq)
            {
                objects.push(ObjRef {
                    kind: ObjectKind::Sequence,
                    name: seq,
                    table: String::new(),
                    args: String::new(),
                });
            }
            serials.push((table, col, identity));
        }
        let sequences = self
            .ddls(Self::by_kind(&objects, &[ObjectKind::Sequence]))
            .await?;
        let (routines, views, triggers) = if structure {
            let routines = self
                .ddls(Self::by_kind(
                    &objects,
                    &[ObjectKind::Function, ObjectKind::Procedure],
                ))
                .await?;
            let views = sort_views(
                self.ddls(Self::by_kind(
                    &objects,
                    &[ObjectKind::View, ObjectKind::MaterializedView],
                ))
                .await?,
            );
            let triggers = self
                .ddls(Self::by_kind(&objects, &[ObjectKind::Trigger]))
                .await?;
            (routines, views, triggers)
        } else {
            Default::default()
        };
        if !spec.content.data() {
            data_tables.clear();
        }
        self.p.total = if structure {
            sequences.len() + routines.len() + tables.len() + views.len() + triggers.len()
        } else {
            0
        } + data_tables.len();

        self.header().await?;
        self.write_drops(&[&sequences, &routines, &tables, &views, &triggers])?;
        self.write_ddls("Sequences", &sequences)?;
        self.write_ddls("Functions", &routines)?;
        self.write_ddls("Tables", &tables)?;
        if !data_tables.is_empty() {
            self.section("Data")?;
        }
        for t in &data_tables {
            self.step(t)?;
            let cols = self.s.columns(spec.database, spec.schema, t).await?;
            let overriding = serials.iter().any(|(tb, _, id)| tb == t && *id);
            self.data(t, &cols, overriding).await?;
            self.p.done += 1;
        }
        if structure && !indexes.is_empty() {
            self.section("Indexes")?;
            self.w(&format!("{}\n", join_statements(&indexes)))?;
        }
        if spec.content.data() {
            let mut s = String::new();
            for (o, _) in &sequences {
                let q = file_name(spec, &o.name);
                let r = self
                    .rows(&format!("SELECT last_value, is_called FROM {q}"))
                    .await?;
                if let Some(r) = r.first() {
                    s.push_str(&format!(
                        "SELECT setval({}, {}, {});\n",
                        self.lit(&q),
                        r[0].as_deref().unwrap_or("1"),
                        if r[1].as_deref() == Some("t") {
                            "true"
                        } else {
                            "false"
                        }
                    ));
                }
            }
            for (t, col, _) in serials.iter().filter(|(_, _, id)| *id) {
                if !data_tables.contains(t) {
                    continue;
                }
                let tq = self.lit(&file_name(spec, t));
                let cl = self.lit(col);
                let seq = query_scalar(
                    self.s,
                    &format!("SELECT pg_get_serial_sequence({tq}, {cl})"),
                )
                .await?;
                if seq.is_empty() {
                    continue;
                }
                let r = self
                    .rows(&format!("SELECT last_value, is_called FROM {seq}"))
                    .await?;
                if let Some(r) = r.first() {
                    s.push_str(&format!(
                        "SELECT setval(pg_get_serial_sequence({tq}, {cl}), {}, {});\n",
                        r[0].as_deref().unwrap_or("1"),
                        if r[1].as_deref() == Some("t") {
                            "true"
                        } else {
                            "false"
                        }
                    ));
                }
            }
            if !s.is_empty() {
                self.section("Sequence values")?;
                self.w(&s)?;
            }
        }
        if structure && !fks.is_empty() {
            self.section("Foreign keys")?;
            self.w(&format!("{}\n", join_statements(&fks)))?;
        }
        self.write_ddls("Views", &views)?;
        self.write_ddls("Triggers", &triggers)?;
        self.footer().await
    }
}

/// 转储到 out。读取时开启的快照事务由调用方关闭会话时结束。
pub async fn dump(
    s: &mut dyn Session,
    spec: &DumpSpec<'_>,
    out: &mut Out<'_>,
    mon: &mut dyn Monitor,
) -> Result<DumpProgress> {
    let mut d = Dumper {
        s,
        spec,
        out,
        mon,
        p: DumpProgress::default(),
        backslash_escapes: true,
    };
    d.run().await?;
    d.out.flush()?;
    d.p.object.clear();
    Ok(d.p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(name: &str, ddl: &str) -> (ObjRef, String) {
        (
            ObjRef {
                kind: ObjectKind::View,
                name: name.into(),
                table: String::new(),
                args: String::new(),
            },
            ddl.into(),
        )
    }

    #[test]
    fn view_order() {
        let v = sort_views(vec![
            view("a", "CREATE VIEW a AS SELECT * FROM b JOIN c"),
            view("b", "CREATE VIEW `b` AS SELECT * FROM `c`"),
            view("c", "CREATE VIEW c AS SELECT * FROM t_c"),
            view("x", "CREATE VIEW x AS SELECT * FROM y"),
            view("y", "CREATE VIEW y AS SELECT * FROM x"),
        ]);
        let names: Vec<&str> = v.iter().map(|(o, _)| o.name.as_str()).collect();
        assert_eq!(names, ["c", "b", "a", "x", "y"]);
        assert!(mentions("select * from \"Ab\"", "ab"));
        assert!(!mentions("select * from abc", "ab"));
    }

    #[test]
    fn insert_batches() {
        struct M;
        impl Monitor for M {
            fn stopped(&self) -> bool {
                false
            }
            fn progress(&mut self, _p: &DumpProgress) {}
        }
        let mut out = Vec::new();
        let mut p = DumpProgress::default();
        let mut sink = InsertSink {
            out: &mut out,
            mon: &mut M,
            p: &mut p,
            kind: DbKind::Mysql,
            backslash_escapes: true,
            head: "INSERT INTO `t` (`a`, `b`) VALUES".into(),
            numeric: vec![true, false],
            types: Vec::new(),
            error: None,
            first_set: true,
        };
        sink.write(&[
            vec![Cell::Text("1".into()), Cell::Text("x'\\".into())],
            vec![Cell::Null, Cell::bin(&[1, 2])],
        ])
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "INSERT INTO `t` (`a`, `b`) VALUES\n(1, 'x''\\\\'),\n(NULL, X'0102');\n"
        );
    }
}
