//! SQLite：rusqlite 是同步接口，语句在阻塞线程里执行，结果经通道交给异步一侧。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rusqlite::types::ValueRef;
use rusqlite::{InterruptHandle, OpenFlags, OptionalExtension};
use tokio::sync::mpsc;

use super::{
    BATCH_ROWS, Canceller, Cell, Column, ColumnInfo, ColumnSource, ConnectOptions, DatabaseInfo,
    DbError, DbObject, DbResult, LintInfo, MAX_RELATIONS, ObjRef, ObjectKind, Relation, ResultSink,
    Session, TableStat, ValueKind, Variable, query_scalar, terminate,
};
use crate::core::schema::{
    CheckDef, Collation, ColumnDef, DesignInfo, FK_RULES, ForeignKeyDef, IndexDef, IndexPart,
    RoutineDef, TableDef, TypeSize, ViewDef, strip_parens,
};
use crate::core::sql::lexer::{Lexer, Tok};
use crate::core::sql::view::parse_create_view;

pub struct SqliteSession {
    conn: Arc<Mutex<rusqlite::Connection>>,
    canceller: Arc<SqliteCanceller>,
}

struct SqliteCanceller(InterruptHandle);

#[async_trait]
impl Canceller for SqliteCanceller {
    async fn cancel(&self) -> DbResult<()> {
        self.0.interrupt();
        Ok(())
    }
}

fn convert(e: rusqlite::Error) -> DbError {
    DbError::new(e.to_string())
}

fn join_error(e: tokio::task::JoinError) -> DbError {
    DbError::new(e.to_string())
}

fn quote(name: &str) -> String {
    super::DbKind::Sqlite.quote_ident(name)
}

const NUMERIC_AFFINITY: [&str; 5] = ["INT", "REAL", "FLOA", "DOUB", "NUM"];

fn is_numeric(decl: &str) -> bool {
    let up = decl.to_ascii_uppercase();
    NUMERIC_AFFINITY.iter().any(|k| up.contains(k)) || up.starts_with("DECIMAL")
}

fn cell(v: ValueRef<'_>, bin_limit: usize) -> Cell {
    match v {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(i) => Cell::Text(i.to_string()),
        ValueRef::Real(f) => Cell::Text(f.to_string()),
        ValueRef::Text(t) => Cell::from_bytes_upto(t.to_vec(), bin_limit),
        ValueRef::Blob(b) => Cell::bin_upto(b, bin_limit),
    }
}

enum Event {
    Columns(Vec<Column>),
    Rows(Vec<Vec<Cell>>),
    Done(Option<u64>),
}

impl SqliteSession {
    pub async fn open(o: &ConnectOptions) -> DbResult<Self> {
        let path = o.file.clone();
        // 不自动创建：路径写错或文件移走时，会悄悄变成一个空的数据库。
        let name = path.display().to_string();
        let missing = !name.starts_with("file:") && name != ":memory:" && !path.exists();
        let mode = if o.read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let conn = tokio::task::spawn_blocking(move || {
            rusqlite::Connection::open_with_flags(
                &path,
                mode | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
        })
        .await
        .map_err(join_error)?
        .map_err(|e| match convert(e) {
            e if missing => e.because(msg!(
                "err.sqlite.fileMissing",
                "数据库文件不存在：{file}。要新建数据库，请在连接编辑窗口的“数据库文件”旁边点“新建”",
                file = name
            )),
            e => e,
        })?;
        let canceller = Arc::new(SqliteCanceller(conn.get_interrupt_handle()));
        Ok(SqliteSession {
            conn: Arc::new(Mutex::new(conn)),
            canceller,
        })
    }

    /// 在阻塞线程里使用连接。
    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> DbResult<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || f(&conn.lock().unwrap()))
            .await
            .map_err(join_error)?
            .map_err(convert)
    }
}

#[async_trait]
impl Session for SqliteSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn is_closed(&self) -> bool {
        false
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(!self.conn.lock().unwrap().is_autocommit())
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let conn = self.conn.clone();
        let sql = sql.to_string();
        let bin_limit = sink.binary_limit();
        let (tx, mut rx) = mpsc::channel::<Event>(4);
        let worker = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let c = conn.lock().unwrap();
            let mut stmt = c.prepare(&sql)?;
            if stmt.column_count() == 0 {
                let n = stmt.raw_execute()?;
                let _ = tx.blocking_send(Event::Done(Some(n as u64)));
                return Ok(());
            }
            let columns = stmt
                .columns()
                .zip(stmt.columns_with_metadata())
                .map(|(c, m)| {
                    let decl = c.decl_type().unwrap_or_default().to_string();
                    let source = match (m.database_name(), m.table_name(), m.origin_name()) {
                        (Some(db), Some(table), Some(column)) => Some(ColumnSource {
                            database: db.to_string(),
                            schema: String::new(),
                            table: table.to_string(),
                            column: column.to_string(),
                        }),
                        _ => None,
                    };
                    Column {
                        name: c.name().to_string(),
                        numeric: is_numeric(&decl),
                        type_name: decl,
                        source,
                    }
                })
                .collect::<Vec<_>>();
            let n = columns.len();
            if tx.blocking_send(Event::Columns(columns)).is_err() {
                return Ok(());
            }
            let mut rows = stmt.raw_query();
            let mut batch = Vec::new();
            while let Some(row) = rows.next()? {
                batch.push(
                    (0..n)
                        .map(|i| row.get_ref(i).map(|v| cell(v, bin_limit)))
                        .collect::<Result<_, _>>()?,
                );
                // 对方不再接收（已经够了）时停止读取。
                if batch.len() >= BATCH_ROWS
                    && tx
                        .blocking_send(Event::Rows(std::mem::take(&mut batch)))
                        .is_err()
                {
                    return Ok(());
                }
            }
            if !batch.is_empty() && tx.blocking_send(Event::Rows(batch)).is_err() {
                return Ok(());
            }
            let _ = tx.blocking_send(Event::Done(None));
            Ok(())
        });
        while let Some(ev) = rx.recv().await {
            match ev {
                Event::Columns(c) => sink.columns(c).await,
                Event::Rows(r) => {
                    if !sink.rows(r).await {
                        sink.done(None).await;
                        break;
                    }
                }
                Event::Done(a) => sink.done(a).await,
            }
        }
        drop(rx);
        worker.await.map_err(join_error)?.map_err(convert)
    }

    async fn use_database(&mut self, _database: &str) -> DbResult<()> {
        Ok(())
    }

    async fn current_database(&mut self) -> DbResult<String> {
        Ok("main".into())
    }

    async fn server_version(&mut self) -> DbResult<String> {
        self.with(|c| c.query_row("SELECT sqlite_version()", [], |r| r.get(0)))
            .await
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        self.with(|c| {
            let mut stmt = c.prepare("PRAGMA database_list")?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names.into_iter().filter(|n| n != "temp").collect())
        })
        .await
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn objects(&mut self, database: &str, _schema: &str) -> DbResult<Vec<DbObject>> {
        let sql = format!(
            "SELECT name, type, tbl_name FROM {}.sqlite_master \
             WHERE type IN ('table', 'view', 'trigger') \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            quote(database)
        );
        self.with(move |c| {
            let mut stmt = c.prepare(&sql)?;
            stmt.query_map([], |r| {
                let ty: String = r.get(1)?;
                let kind = match ty.as_str() {
                    "view" => ObjectKind::View,
                    "trigger" => ObjectKind::Trigger,
                    _ => ObjectKind::Table,
                };
                let mut o = DbObject::new(r.get(0)?, kind, String::new());
                if kind == ObjectKind::Trigger {
                    o.table = r.get(2)?;
                }
                Ok(o)
            })?
            .collect()
        })
        .await
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        let databases = self.databases().await?;
        self.with(move |c| {
            let mut out = Vec::new();
            for db in &databases {
                let sql = format!(
                    "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table', 'view') \
                     AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
                    quote(db)
                );
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt.query_map([], |r| {
                    let kind = if r.get::<_, String>(1)? == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    };
                    Ok(Relation {
                        database: db.clone(),
                        schema: String::new(),
                        name: r.get(0)?,
                        kind,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            }
            out.sort_by(|a, b| {
                a.name
                    .cmp(&b.name)
                    .then_with(|| a.database.cmp(&b.database))
            });
            out.truncate(MAX_RELATIONS);
            Ok(out)
        })
        .await
    }

    async fn table_stats(&mut self, database: &str, schema: &str) -> DbResult<Vec<TableStat>> {
        Ok(self
            .objects(database, schema)
            .await?
            .into_iter()
            .filter(|o| o.kind.is_relation())
            .map(|o| TableStat {
                name: o.name,
                kind: Some(o.kind),
                ..Default::default()
            })
            .collect())
    }

    async fn database_info(&mut self, database: &str, _schema: &str) -> DbResult<DatabaseInfo> {
        let db = quote(database);
        let name = database.to_string();
        self.with(move |c| {
            let pragma =
                |p: &str| c.query_row(&format!("PRAGMA {db}.{p}"), [], |r| r.get::<_, i64>(0));
            let size = pragma("page_count")?.checked_mul(pragma("page_size")?);
            let charset = c.query_row(&format!("PRAGMA {db}.encoding"), [], |r| r.get(0))?;
            let mut stmt = c.prepare("PRAGMA database_list")?;
            let file = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .find(|(n, _)| *n == name)
                .and_then(|(_, f)| f)
                .unwrap_or_default();
            Ok(DatabaseInfo {
                charset,
                size: size.and_then(|n| u64::try_from(n).ok()),
                file,
                ..Default::default()
            })
        })
        .await
    }

    async fn ddl(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let ty = match obj.kind {
            ObjectKind::Table => "table",
            ObjectKind::View => "view",
            ObjectKind::Trigger => "trigger",
            _ => return Ok(None),
        };
        let master = format!("{}.sqlite_master", quote(database));
        let (name, table) = (obj.name.clone(), obj.kind == ObjectKind::Table);
        self.with(move |c| {
            let sql: Option<String> = c
                .query_row(
                    &format!("SELECT sql FROM {master} WHERE type = ?1 AND name = ?2"),
                    [ty, name.as_str()],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let Some(sql) = sql else {
                return Ok(None);
            };
            let mut out = terminate(&sql);
            if table {
                // 主键、UNIQUE 约束自动建的索引没有 sql。
                let mut stmt = c.prepare(&format!(
                    "SELECT sql FROM {master} WHERE type = 'index' AND tbl_name = ?1 \
                     AND sql IS NOT NULL ORDER BY name"
                ))?;
                for idx in stmt.query_map([name.as_str()], |r| r.get::<_, String>(0))? {
                    out.push('\n');
                    out.push_str(&terminate(&idx?));
                }
            }
            Ok(Some(out))
        })
        .await
    }

    async fn columns(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        // table_xinfo 比 table_info 多了生成列；hidden 为 1 的是虚拟表的隐藏列，2、3 是生成列。
        let sql = format!("PRAGMA {}.table_xinfo({})", quote(database), quote(table));
        self.with(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let cols = stmt
                .query_map([], |r| {
                    let type_name: String = r.get(2)?;
                    let pk: i64 = r.get(5)?;
                    let hidden: i64 = r.get(6)?;
                    let boolean = matches!(
                        type_name.trim().to_ascii_uppercase().as_str(),
                        "BOOLEAN" | "BOOL"
                    );
                    Ok((
                        hidden,
                        ColumnInfo {
                            name: r.get(1)?,
                            nullable: r.get::<_, i64>(3)? == 0,
                            default: r.get(4)?,
                            primary_key: pk > 0,
                            auto_increment: pk == 1 && type_name.eq_ignore_ascii_case("INTEGER"),
                            generated: hidden == 2 || hidden == 3,
                            type_name,
                            comment: String::new(),
                            value_kind: if boolean {
                                ValueKind::Bool
                            } else {
                                ValueKind::Plain
                            },
                            options: if boolean {
                                vec!["1".into(), "0".into()]
                            } else {
                                Vec::new()
                            },
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols
                .into_iter()
                .filter(|(hidden, _)| *hidden != 1)
                .map(|(_, c)| c)
                .collect())
        })
        .await
    }

    async fn unique_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let db = database.replace('"', "\"\"");
        let list = format!(
            "PRAGMA \"{db}\".index_list(\"{}\")",
            table.replace('"', "\"\"")
        );
        self.with(move |c| {
            // index_list 的列：seq, name, unique, origin（pk 是主键）, partial。
            let indexes: Vec<String> = c
                .prepare(&list)?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?
                .filter_map(|r| r.ok())
                .filter(|(_, unique, origin, partial)| {
                    *unique == 1 && origin != "pk" && *partial == 0
                })
                .map(|(name, ..)| name)
                .collect();
            let mut keys = Vec::new();
            for name in indexes {
                let sql = format!(
                    "PRAGMA \"{db}\".index_info(\"{}\")",
                    name.replace('"', "\"\"")
                );
                // 表达式索引的列名为 NULL，整个索引跳过。
                let cols: Vec<Option<String>> = c
                    .prepare(&sql)?
                    .query_map([], |r| r.get(2))?
                    .collect::<Result<_, _>>()?;
                if !cols.is_empty() && cols.iter().all(Option::is_some) {
                    keys.push(cols.into_iter().flatten().collect());
                }
            }
            Ok(keys)
        })
        .await
    }

    async fn foreign_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        let db = quote(database);
        let table = table.to_string();
        self.with(move |c| {
            let sql: Option<String> = c
                .query_row(
                    &format!(
                        "SELECT sql FROM {db}.sqlite_master WHERE type = 'table' AND name = ?1"
                    ),
                    [table.as_str()],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            match sql {
                Some(sql) => foreign_keys(c, &db, &table, &parse_create(&sql).fks),
                None => Ok(Vec::new()),
            }
        })
        .await
    }

    async fn table_def(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        let db = quote(database);
        let table = table.to_string();
        self.with(move |c| {
            let sql: Option<String> = c
                .query_row(
                    &format!(
                        "SELECT sql FROM {db}.sqlite_master WHERE type = 'table' AND name = ?1"
                    ),
                    [table.as_str()],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let Some(sql) = sql else {
                return Ok(None);
            };
            let parsed = parse_create(&sql);
            let mut t = TableDef {
                name: table.clone(),
                primary_key_name: parsed.pk_name.clone(),
                checks: parsed.checks.clone(),
                options: parsed.options.clone(),
                ..Default::default()
            };
            // table_xinfo 的列：cid, name, type, notnull, dflt_value, pk, hidden。
            let cols = c
                .prepare(&format!("PRAGMA {db}.table_xinfo({})", quote(&table)))?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut pk = Vec::new();
            for (name, data_type, not_null, default, pk_pos, hidden) in cols {
                if hidden == 1 {
                    continue;
                }
                if pk_pos > 0 {
                    pk.push((pk_pos, name.clone()));
                }
                let extra = parsed
                    .columns
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&name))
                    .map(|(_, e)| e.clone())
                    .unwrap_or_default();
                t.columns.push(ColumnDef {
                    orig: name.clone(),
                    name,
                    data_type,
                    not_null: not_null == 1,
                    default: default.unwrap_or_default(),
                    auto_increment: extra.autoincrement,
                    generated: extra.generated,
                    stored: hidden == 3,
                    collation: extra.collation,
                    ..Default::default()
                });
            }
            pk.sort();
            t.primary_key = pk.into_iter().map(|(_, n)| n).collect();

            t.foreign_keys = foreign_keys(c, &db, &table, &parsed.fks)?;

            // index_list 的列：seq, name, unique, origin（c 是 CREATE INDEX，u 是 UNIQUE 约束，pk 是主键）, partial。
            let mut indexes = c
                .prepare(&format!("PRAGMA {db}.index_list({})", quote(&table)))?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            indexes.sort();
            for (name, unique, origin) in indexes {
                if origin == "pk" {
                    continue;
                }
                let sql: String = c
                    .query_row(
                        &format!(
                            "SELECT sql FROM {db}.sqlite_master WHERE type = 'index' AND name = ?1"
                        ),
                        [name.as_str()],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()?
                    .flatten()
                    .unwrap_or_default();
                // index_xinfo 的列：seqno, cid（-2 是表达式）, name, desc, coll, key（0 是附带的 rowid 等）。
                let parts = c
                    .prepare(&format!("PRAGMA {db}.index_xinfo({})", quote(&name)))?
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)? == 1,
                            r.get::<_, i64>(5)? == 1,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let exprs = index_parts(&sql);
                let columns: Vec<IndexPart> = parts
                    .into_iter()
                    .filter(|p| p.3)
                    .enumerate()
                    .map(|(i, (cid, column, desc, _))| IndexPart {
                        expr: if cid == -2 {
                            exprs.get(i).cloned().unwrap_or_default()
                        } else {
                            String::new()
                        },
                        column: column.unwrap_or_default(),
                        length: None,
                        desc,
                    })
                    .collect();
                let constraint = origin == "u";
                let cols: Vec<String> = columns.iter().map(|p| p.column.clone()).collect();
                t.indexes.push(IndexDef {
                    name: if constraint {
                        name_of(&parsed.uniques, &cols)
                    } else {
                        name
                    },
                    columns,
                    unique: unique == 1,
                    constraint,
                    sql,
                    ..Default::default()
                });
            }
            Ok(Some(t))
        })
        .await
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Ok(DesignInfo {
            types: list(&[
                "INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC", "BOOLEAN", "DATE", "DATETIME",
                "VARCHAR",
            ]),
            sizes: TypeSize::list(
                &[("VARCHAR", 255, None)],
                &[
                    "INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC", "BOOLEAN", "DATE", "DATETIME",
                ],
            ),
            collations: ["BINARY", "NOCASE", "RTRIM"]
                .iter()
                .map(|n| Collation {
                    name: n.to_string(),
                    charset: String::new(),
                })
                .collect(),
            fk_rules: list(&FK_RULES),
            ..Default::default()
        })
    }

    async fn view_def(
        &mut self,
        database: &str,
        _schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let sql = format!(
            "SELECT sql FROM {}.sqlite_master WHERE type = 'view' AND name = ?1",
            quote(database)
        );
        let name = view.to_string();
        let Some(ddl) = self
            .with(move |c| {
                c.query_row(&sql, [name.as_str()], |r| r.get::<_, Option<String>>(0))
                    .optional()
            })
            .await?
            .flatten()
        else {
            return Ok(None);
        };
        let mut v = parse_create_view(&ddl)
            .ok_or_else(|| DbError::new(format!("无法解析视图定义：{ddl}")))?;
        v.name = view.to_string();
        Ok(Some(v))
    }

    async fn routine_def(
        &mut self,
        _database: &str,
        _schema: &str,
        _obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        Ok(None)
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        if status {
            return Ok(Vec::new());
        }
        let mut out = vec![Variable {
            name: "sqlite_version".into(),
            value: query_scalar(self, "SELECT sqlite_version()").await?,
            description: String::new(),
            group: String::new(),
        }];
        for name in PRAGMAS {
            out.push(Variable {
                name: name.to_string(),
                value: query_scalar(self, &format!("PRAGMA {name}")).await?,
                description: String::new(),
                group: String::new(),
            });
        }
        Ok(out)
    }

    async fn lint_info(&mut self, _database: &str) -> DbResult<LintInfo> {
        self.with(|c| {
            let version: String = c.query_row("SELECT sqlite_version()", [], |r| r.get(0))?;
            let mut dbs: Vec<String> = c
                .prepare("PRAGMA database_list")?
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<_>>()?;
            dbs.retain(|d| d != "temp");
            dbs.insert(0, "temp".into());
            let mut relations = Vec::new();
            for db in &dbs {
                let master = if db == "temp" {
                    "sqlite_temp_master".to_string()
                } else {
                    format!("{}.sqlite_master", quote(db))
                };
                let sql = format!("SELECT name FROM {master} WHERE type IN ('table', 'view')");
                let mut stmt = c.prepare(&sql)?;
                for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    relations.push((db.clone(), name?));
                }
                let builtin: &[&str] = if db == "temp" {
                    &["sqlite_temp_master", "sqlite_temp_schema"]
                } else {
                    &["sqlite_master", "sqlite_schema"]
                };
                relations.extend(builtin.iter().map(|t| (db.clone(), t.to_string())));
            }
            Ok(LintInfo {
                version,
                case_sensitive: false,
                search: dbs,
                scopes: Vec::new(),
                all_scopes: true,
                relations,
            })
        })
        .await
    }

    async fn close(self: Box<Self>) {}
}

/// 变量页显示的 PRAGMA。
const PRAGMAS: &[&str] = &[
    "application_id",
    "auto_vacuum",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "cell_size_check",
    "checkpoint_fullfsync",
    "defer_foreign_keys",
    "encoding",
    "foreign_keys",
    "freelist_count",
    "fullfsync",
    "hard_heap_limit",
    "ignore_check_constraints",
    "journal_mode",
    "journal_size_limit",
    "locking_mode",
    "max_page_count",
    "mmap_size",
    "page_count",
    "page_size",
    "query_only",
    "read_uncommitted",
    "recursive_triggers",
    "reverse_unordered_selects",
    "schema_version",
    "secure_delete",
    "soft_heap_limit",
    "synchronous",
    "temp_store",
    "threads",
    "trusted_schema",
    "user_version",
    "wal_autocheckpoint",
];

/// 列和 cols 相同（不区分大小写）的约束的名字，没有名字时为空。
fn name_of(list: &[(Vec<String>, String)], cols: &[String]) -> String {
    let same = |a: &[String]| {
        a.len() == cols.len() && a.iter().zip(cols).all(|(x, y)| x.eq_ignore_ascii_case(y))
    };
    list.iter()
        .find(|(c, _)| same(c))
        .map(|(_, n)| n.clone())
        .unwrap_or_default()
}

/// 表的外键，按声明的顺序；names 是从 CREATE TABLE 里解析出的外键约束名。db 是加了引号的库名。
fn foreign_keys(
    c: &rusqlite::Connection,
    db: &str,
    table: &str,
    names: &[(Vec<String>, String)],
) -> rusqlite::Result<Vec<ForeignKeyDef>> {
    // foreign_key_list 的列：id, seq, table, from, to, on_update, on_delete, match。
    // id 按声明的倒序编号。
    let mut rows = c
        .prepare(&format!("PRAGMA {db}.foreign_key_list({})", quote(table)))?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.sort_by_key(|f| (std::cmp::Reverse(f.0), f.1));
    let mut fks: Vec<ForeignKeyDef> = Vec::new();
    let mut last = None;
    for (id, _, ref_table, from, to, on_update, on_delete) in rows {
        if last != Some(id) {
            last = Some(id);
            fks.push(ForeignKeyDef {
                ref_table,
                on_update,
                on_delete,
                ..Default::default()
            });
        }
        let fk = fks.last_mut().unwrap();
        fk.columns.push(from);
        fk.ref_columns.extend(to);
    }
    for fk in &mut fks {
        // 没写引用的列时引用对方的主键。
        if fk.ref_columns.is_empty() {
            let mut pk = c
                .prepare(&format!("PRAGMA {db}.table_info({})", quote(&fk.ref_table)))?
                .query_map([], |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            pk.retain(|(p, _)| *p > 0);
            pk.sort();
            fk.ref_columns = pk.into_iter().map(|(_, n)| n).collect();
        }
        fk.name = name_of(names, &fk.columns);
    }
    Ok(fks)
}

/// CREATE TABLE 里 PRAGMA 读不到的部分：生成列的表达式、排序规则、AUTOINCREMENT、CHECK 和约束名。
#[derive(Debug, Default)]
struct Parsed {
    columns: Vec<(String, ColumnExtra)>,
    checks: Vec<CheckDef>,
    pk_name: String,
    /// UNIQUE 约束的列和约束名。
    uniques: Vec<(Vec<String>, String)>,
    /// 外键的列和约束名。
    fks: Vec<(Vec<String>, String)>,
    options: String,
}

#[derive(Debug, Default, Clone)]
struct ColumnExtra {
    generated: String,
    collation: String,
    autoincrement: bool,
}

type Toks = Vec<(usize, usize, Tok)>;

/// 第一个左括号里按顶层逗号分开的各项，以及右括号的结束位置。
fn paren_items(lx: &mut Lexer) -> Option<(Vec<Toks>, usize)> {
    while !matches!(lx.next()?.2, Tok::Punct('(')) {}
    let mut items: Vec<Toks> = vec![Vec::new()];
    let mut depth = 0;
    loop {
        let t = lx.next()?;
        match t.2 {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') if depth == 0 => return Some((items, t.1)),
            Tok::Punct(')') => depth -= 1,
            Tok::Punct(',') if depth == 0 => {
                items.push(Vec::new());
                continue;
            }
            _ => {}
        }
        items.last_mut()?.push(t);
    }
}

/// toks[i] 是左括号时，返回括号里的原文和右括号后面的位置。
fn group(sql: &str, toks: &[(usize, usize, Tok)], i: usize) -> Option<(String, usize)> {
    if !matches!(toks.get(i)?.2, Tok::Punct('(')) {
        return None;
    }
    let mut depth = 0;
    for (j, t) in toks.iter().enumerate().skip(i) {
        match t.2 {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some((sql[toks[i].1..t.0].trim().to_string(), j + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// toks[i] 是左括号时，括号里逗号分开的各项开头的名称。
fn group_names(toks: &[(usize, usize, Tok)], i: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut expect = false;
    for t in toks.iter().skip(i) {
        match &t.2 {
            Tok::Punct('(') => {
                depth += 1;
                expect = depth == 1;
            }
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tok::Punct(',') if depth == 1 => expect = true,
            t if expect => {
                out.extend(t.ident().map(str::to_string));
                expect = false;
            }
            _ => {}
        }
    }
    out
}

fn parse_create(sql: &str) -> Parsed {
    let mut p = Parsed::default();
    let mut lx = Lexer::new(sql);
    let Some((items, end)) = paren_items(&mut lx) else {
        return p;
    };
    p.options = sql[end..].trim().trim_end_matches(';').trim().to_string();
    for toks in items {
        let Some((_, _, first)) = toks.first() else {
            continue;
        };
        let table_level = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
            .iter()
            .any(|k| first.is(k));
        let column = (!table_level).then(|| first.ident().unwrap_or_default().to_string());
        if let Some(c) = &column {
            p.columns.push((c.clone(), ColumnExtra::default()));
        }
        let mut name = String::new();
        let mut i = usize::from(column.is_some());
        while i < toks.len() {
            let t = &toks[i].2;
            let extra = column
                .as_ref()
                .and_then(|_| p.columns.last_mut())
                .map(|(_, e)| e);
            if t.is("CONSTRAINT") {
                name = toks
                    .get(i + 1)
                    .and_then(|t| t.2.ident())
                    .unwrap_or_default()
                    .to_string();
                i += 2;
                continue;
            }
            if t.is("CHECK") {
                if let Some((expr, next)) = group(sql, &toks, i + 1) {
                    p.checks.push(CheckDef {
                        name: std::mem::take(&mut name),
                        expr,
                    });
                    i = next;
                    continue;
                }
            } else if t.is("AS") && extra.is_some() {
                if let Some((expr, next)) = group(sql, &toks, i + 1) {
                    extra.unwrap().generated = expr;
                    i = next;
                    continue;
                }
            } else if t.is("COLLATE") {
                if let (Some(e), Some(c)) = (extra, toks.get(i + 1).and_then(|t| t.2.ident())) {
                    e.collation = c.to_string();
                }
                i += 2;
                continue;
            } else if t.is("AUTOINCREMENT") {
                if let Some(e) = extra {
                    e.autoincrement = true;
                }
            } else if t.is("PRIMARY") {
                p.pk_name = std::mem::take(&mut name);
            } else if t.is("UNIQUE") {
                let cols = column
                    .clone()
                    .map_or_else(|| group_names(&toks, i + 1), |c| vec![c]);
                p.uniques.push((cols, std::mem::take(&mut name)));
            } else if t.is("FOREIGN") || (t.is("REFERENCES") && column.is_some()) {
                let cols = column
                    .clone()
                    .map_or_else(|| group_names(&toks, i + 2), |c| vec![c]);
                p.fks.push((cols, std::mem::take(&mut name)));
            } else if t.is("NOT") || t.is("DEFAULT") || t.is("GENERATED") {
                name.clear();
            }
            i += 1;
        }
    }
    p
}

/// CREATE INDEX 括号里的各项（去掉结尾的 ASC / DESC），用来取表达式索引的表达式。
fn index_parts(sql: &str) -> Vec<String> {
    let mut lx = Lexer::new(sql);
    let Some((items, _)) = paren_items(&mut lx) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|toks| {
            let (start, mut end) = (toks.first()?.0, toks.last()?.1);
            if toks.len() > 1 && (toks.last()?.2.is("ASC") || toks.last()?.2.is("DESC")) {
                end = toks[toks.len() - 2].1;
            }
            Some(strip_parens(&sql[start..end]).to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::core::db::{Collect, DbKind, connect};

    fn temp_db() -> PathBuf {
        let p = std::env::temp_dir().join(format!("rdata-sqlite-{}.db", crate::util::new_id()));
        rusqlite::Connection::open(&p).unwrap();
        p
    }

    fn opts(file: PathBuf) -> ConnectOptions {
        ConnectOptions {
            kind: DbKind::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            file,
            connect_timeout: Duration::from_secs(5),
            read_only: false,
            charset: String::new(),
            time_zone: String::new(),
            init_sql: String::new(),
            oracle: Default::default(),
            ssl: Default::default(),
            tls_host: String::new(),
            dialer: None,
            forward: None,
            prepared: None,
            mssql: Default::default(),
            token: None,
            path: String::new(),
            sentinel: None,
            cluster: None,
        }
    }

    #[tokio::test]
    async fn execute_and_metadata() {
        let file = temp_db();
        let mut s = connect(&opts(file.clone())).await.unwrap();
        let mut c = Collect::default();
        s.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, data BLOB)",
            &mut c,
        )
        .await
        .unwrap();
        assert_eq!(c.affected, Some(0));

        let mut c = Collect::default();
        s.execute(
            "INSERT INTO t (name, score, data) VALUES ('a', 1.5, x'00ff'), ('b', NULL, NULL)",
            &mut c,
        )
        .await
        .unwrap();
        assert_eq!(c.affected, Some(2));

        let mut c = Collect::default();
        s.execute("SELECT * FROM t ORDER BY id", &mut c)
            .await
            .unwrap();
        assert_eq!(c.columns.len(), 4);
        assert!(c.columns[0].numeric);
        assert_eq!(c.rows[0][1], Cell::Text("a".into()));
        assert_eq!(
            c.rows[0][3],
            Cell::Bin {
                hex: "00FF".into(),
                len: 2
            }
        );
        assert_eq!(c.rows[1][2], Cell::Null);

        let objects = s.objects("main", "").await.unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].name, "t");
        let cols = s.columns("main", "", "t").await.unwrap();
        assert!(cols[0].primary_key && cols[0].auto_increment);
        assert!(!cols[1].nullable);
        assert_eq!(s.databases().await.unwrap(), vec!["main".to_string()]);

        for sql in [
            "CREATE TABLE u (a TEXT, b INT, c INT UNIQUE, d INT, UNIQUE (b, a))",
            "CREATE UNIQUE INDEX u_d ON u (d) WHERE d > 0",
            "CREATE UNIQUE INDEX u_expr ON u (lower(a))",
        ] {
            s.execute(sql, &mut Collect::default()).await.unwrap();
        }
        let mut keys = s.unique_keys("main", "", "u").await.unwrap();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                vec!["b".to_string(), "a".to_string()],
                vec!["c".to_string()]
            ]
        );

        let mut c = Collect::default();
        let err = s.execute("SELEC 1", &mut c).await.unwrap_err();
        assert!(err.message.contains("syntax error"), "{}", err.message);
        s.close().await;
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn parses_create_table() {
        let p = parse_create(
            "CREATE TABLE \"t\" (\n  id INTEGER CONSTRAINT pk PRIMARY KEY AUTOINCREMENT,\n  \
             name TEXT COLLATE NOCASE CONSTRAINT u_name UNIQUE,\n  \
             total REAL GENERATED ALWAYS AS (price * (qty + 1)) STORED,\n  \
             pid INT REFERENCES p(id), CHECK (total > 0),\n  \
             CONSTRAINT fk_x FOREIGN KEY (pid, name) REFERENCES p (id, n),\n  \
             CONSTRAINT ck CHECK (length(name) > 1)\n) WITHOUT ROWID;",
        );
        assert_eq!(p.pk_name, "pk");
        assert!(p.columns[0].1.autoincrement);
        assert_eq!(p.columns[1].1.collation, "NOCASE");
        assert_eq!(p.columns[2].1.generated, "price * (qty + 1)");
        assert_eq!(
            p.uniques,
            vec![(vec!["name".to_string()], "u_name".to_string())]
        );
        assert_eq!(
            p.fks,
            vec![
                (vec!["pid".to_string()], String::new()),
                (
                    vec!["pid".to_string(), "name".to_string()],
                    "fk_x".to_string()
                ),
            ]
        );
        let checks: Vec<(&str, &str)> = p
            .checks
            .iter()
            .map(|c| (c.name.as_str(), c.expr.as_str()))
            .collect();
        assert_eq!(checks, vec![("", "total > 0"), ("ck", "length(name) > 1")]);
        assert_eq!(p.options, "WITHOUT ROWID");
        assert_eq!(
            index_parts("CREATE INDEX i ON t (lower(a) DESC, b, (a + b))"),
            vec!["lower(a)", "b", "a + b"]
        );
    }

    #[tokio::test]
    async fn reads_table_def() {
        let file = temp_db();
        let mut s = connect(&opts(file.clone())).await.unwrap();
        for sql in [
            "CREATE TABLE p (id INTEGER PRIMARY KEY, code TEXT)",
            "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL DEFAULT 'x' COLLATE NOCASE, \
             pid INT REFERENCES p ON DELETE CASCADE, CONSTRAINT u_n UNIQUE (name, pid), CHECK (id > 0))",
            "CREATE INDEX t_expr ON t (lower(name) DESC, pid)",
        ] {
            s.execute(sql, &mut Collect::default()).await.unwrap();
        }
        let t = s.table_def("main", "", "t").await.unwrap().unwrap();
        assert_eq!(t.primary_key, vec!["id"]);
        assert!(t.columns[0].auto_increment);
        assert_eq!(t.columns[1].default, "'x'");
        assert_eq!(t.columns[1].collation, "NOCASE");
        assert!(t.columns[1].not_null);
        assert_eq!(t.foreign_keys.len(), 1);
        assert_eq!(t.foreign_keys[0].ref_columns, vec!["id"]);
        assert_eq!(t.foreign_keys[0].on_delete, "CASCADE");
        assert_eq!(t.checks[0].expr, "id > 0");
        let u = t.indexes.iter().find(|i| i.constraint).unwrap();
        assert_eq!((u.name.as_str(), u.columns.len()), ("u_n", 2));
        let e = t.indexes.iter().find(|i| i.name == "t_expr").unwrap();
        assert_eq!(e.columns[0].expr, "lower(name)");
        assert!(e.columns[0].desc);
        assert_eq!(e.columns[1].column, "pid");
        assert!(s.table_def("main", "", "nope").await.unwrap().is_none());
        s.close().await;
        let _ = std::fs::remove_file(file);
    }

    #[tokio::test]
    async fn stops_reading_when_sink_has_enough() {
        let file = temp_db();
        let mut s = connect(&opts(file.clone())).await.unwrap();
        let mut c = Collect::with_limit(10);
        s.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5000) SELECT x FROM n",
            &mut c,
        )
        .await
        .unwrap();
        assert_eq!(c.rows.len(), 10);
        // 会话之后仍能正常使用。
        let mut c = Collect::default();
        s.execute("SELECT 1", &mut c).await.unwrap();
        assert_eq!(c.rows.len(), 1);
        let _ = std::fs::remove_file(file);
    }
}
