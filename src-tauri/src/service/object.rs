//! 对象管理：删除对象，重命名、清空、截断、复制表，新建和删除数据库、模式，表维护。
//! 先生成语句给界面确认，再在临时会话上执行，不占用对象树的元数据会话。

use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::info;

use super::pool::DbPool;
use crate::core::db::{Cell, Collect, Column, DbKind, ObjRef, ObjectKind, Session};
use crate::core::schema::SequenceDef;
use crate::core::sql::ddl::{self, Maintain, Scope};
use crate::core::sql::design::{self, SQLITE_REBUILD};
use crate::core::sql::{dml, plsql, tsql_objects};
use crate::error::{self, ApiError, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ObjectOp {
    Drop {
        obj: ObjRef,
    },
    Rename {
        name: String,
        to: String,
    },
    Truncate {
        name: String,
    },
    /// 逐行删除全部数据。
    Empty {
        name: String,
    },
    /// 复制表，data 为 true 时连同数据。
    Copy {
        name: String,
        to: String,
        #[serde(default)]
        data: bool,
    },
    CreateDatabase {
        name: String,
        #[serde(default)]
        charset: String,
        #[serde(default)]
        collation: String,
    },
    DropDatabase {
        name: String,
    },
    CreateSchema {
        name: String,
    },
    DropSchema {
        name: String,
        #[serde(default)]
        cascade: bool,
    },
    /// 启用或停用触发器。
    SetTrigger {
        name: String,
        /// 触发器所在的表，SQL Server 要用。
        #[serde(default)]
        table: String,
        enable: bool,
    },
    CreateSequence {
        def: SequenceDef,
    },
    /// def.start 不为空时从这个值重新开始。
    AlterSequence {
        name: String,
        def: SequenceDef,
    },
    CreateSynonym {
        name: String,
        #[serde(default)]
        public: bool,
        #[serde(default)]
        owner: String,
        target: String,
        /// 数据库链接的名称；SQL Server 是目标所在的 `数据库` 或 `服务器.数据库`。
        #[serde(default)]
        link: String,
    },
}

/// 在哪个数据库（模式）上做什么。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectReq {
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub op: ObjectOp,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub statements: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintainResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
}

fn required(name: &str) -> ApiResult<&str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(error::OBJECT_NAME_EMPTY.err());
    }
    Ok(name)
}

fn unsupported() -> ApiError {
    error::OBJECT_UNSUPPORTED.err()
}

/// 要执行的语句，界面上确认后再调用 run。
pub async fn statements(pool: &DbPool, conn_id: &str, req: &ObjectReq) -> ApiResult<Vec<String>> {
    let kind = pool.conn(conn_id)?.kind;
    let caps = kind.caps();
    let scope = Scope {
        kind,
        database: &req.database,
        schema: &req.schema,
    };
    Ok(match &req.op {
        ObjectOp::Drop { obj } => vec![scope.drop_object(obj).ok_or_else(unsupported)?],
        ObjectOp::Rename { name, to } => vec![scope.rename_table(name, required(to)?)],
        ObjectOp::Truncate { name } => vec![scope.truncate(name).ok_or_else(unsupported)?],
        ObjectOp::Empty { name } => vec![scope.empty(name)],
        ObjectOp::Copy { name, to, data } if kind.plsql() || kind == DbKind::Mssql => {
            let to = required(to)?;
            let def = pool
                .table_def(conn_id, &req.database, &req.schema, name)
                .await?
                .ok_or_else(unsupported)?;
            design::copy_table(scope, &def, to, *data).map_err(|m| error::OBJECT_FAILED.msg(m))?
        }
        ObjectOp::Copy { name, to, data } => {
            let to = required(to)?;
            let mut identity = Vec::new();
            let mut columns = Vec::new();
            if *data {
                for c in pool
                    .columns(conn_id, &req.database, &req.schema, name)
                    .await?
                {
                    if c.auto_increment {
                        identity.push(c.name.clone());
                    }
                    if !c.generated {
                        columns.push(c.name);
                    }
                }
            }
            let source = if kind == DbKind::Sqlite {
                let table = ObjRef {
                    kind: ObjectKind::Table,
                    name: name.clone(),
                    table: String::new(),
                    args: String::new(),
                };
                pool.ddl(conn_id, &req.database, &req.schema, &table)
                    .await?
            } else {
                String::new()
            };
            let mut stmts = scope
                .copy_table(name, to, &columns, &source)
                .ok_or_else(unsupported)?;
            stmts.extend(scope.reset_identity(to, &identity));
            stmts
        }
        ObjectOp::CreateDatabase {
            name,
            charset,
            collation,
        } => {
            if !caps.databases || caps.databases_are_schemas {
                return Err(unsupported());
            }
            vec![
                ddl::create_database(kind, required(name)?, charset, collation)
                    .ok_or(error::OBJECT_OPTION_INVALID)?,
            ]
        }
        ObjectOp::DropDatabase { name } if caps.databases && !caps.databases_are_schemas => {
            vec![ddl::drop_database(kind, name)]
        }
        ObjectOp::CreateSchema { name } if caps.schemas => {
            vec![ddl::create_schema(kind, required(name)?)]
        }
        ObjectOp::DropSchema { name, cascade } if caps.schemas => {
            vec![ddl::drop_schema(kind, name, *cascade)]
        }
        ObjectOp::SetTrigger {
            name,
            table,
            enable,
        } if caps.trigger_edit => {
            vec![if kind == DbKind::Mssql {
                tsql_objects::set_trigger(scope, table, name, *enable)
            } else {
                plsql::set_trigger(scope, name, *enable)
            }]
        }
        ObjectOp::CreateSequence { def } if caps.sequence_edit => {
            required(&def.name)?;
            let sql = if kind == DbKind::Mssql {
                tsql_objects::create_sequence(scope, def)
            } else {
                plsql::create_sequence(scope, def)
            };
            vec![sql.ok_or_else(sequence_number)?]
        }
        ObjectOp::AlterSequence { name, def } if caps.sequence_edit => {
            let old = sequence(pool, conn_id, &req.database, &req.schema, name).await?;
            if kind == DbKind::Mssql {
                tsql_objects::alter_sequence(scope, &old, def)
            } else {
                plsql::alter_sequence(scope, &old, def)
            }
            .ok_or_else(sequence_number)?
        }
        ObjectOp::CreateSynonym {
            name,
            owner,
            target,
            link,
            ..
        } if kind == DbKind::Mssql => vec![
            tsql_objects::create_synonym(scope, required(name)?, owner, required(target)?, link)
                .ok_or_else(|| {
                    error::OBJECT_OPTION_INVALID.msg(msg!(
                        "err.synonym.location",
                        "目标所在的位置要写成 数据库 或 服务器.数据库"
                    ))
                })?,
        ],
        ObjectOp::CreateSynonym {
            name,
            public,
            owner,
            target,
            link,
        } if caps.synonyms => vec![
            plsql::create_synonym(
                scope,
                required(name)?,
                *public,
                owner,
                required(target)?,
                link,
            )
            .ok_or_else(|| {
                error::OBJECT_OPTION_INVALID.msg(msg!(
                    "err.synonym.link",
                    "数据库链接的名称只能包含字母、数字和 _ $ # . @"
                ))
            })?,
        ],
        ObjectOp::DropDatabase { .. }
        | ObjectOp::CreateSchema { .. }
        | ObjectOp::DropSchema { .. }
        | ObjectOp::SetTrigger { .. }
        | ObjectOp::CreateSequence { .. }
        | ObjectOp::AlterSequence { .. }
        | ObjectOp::CreateSynonym { .. } => return Err(unsupported()),
    })
}

fn sequence_number() -> ApiError {
    error::OBJECT_OPTION_INVALID.msg(msg!("err.sequence.number", "序列的数值要填整数"))
}

/// 序列的选项，修改序列时用。
pub async fn sequence(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    schema: &str,
    name: &str,
) -> ApiResult<SequenceDef> {
    if !pool.conn(conn_id)?.kind.caps().sequence_edit {
        return Err(unsupported());
    }
    pool.sequence_def(conn_id, database, schema, name)
        .await?
        .ok_or_else(|| error::DDL_NOT_FOUND.err())
}

/// 执行对象操作。只读连接上不能执行。
pub async fn run(pool: &DbPool, conn_id: &str, req: &ObjectReq) -> ApiResult<RunResult> {
    let conn = pool.conn(conn_id)?;
    if conn.read_only {
        return Err(error::READ_ONLY.err());
    }
    let stmts = statements(pool, conn_id, req).await?;
    let started = Instant::now();
    let database = match &req.op {
        ObjectOp::CreateDatabase { .. } | ObjectOp::DropDatabase { .. }
            if conn.kind.caps().database_per_session =>
        {
            // PostgreSQL 不能删除当前连接所在的数据库，换到另一个库上执行；SQL Server 固定用 master。
            let target = match &req.op {
                ObjectOp::DropDatabase { name } => name.as_str(),
                _ => "",
            };
            let mut db = Some(conn.database.clone())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "postgres".into());
            if conn.kind == DbKind::Mssql {
                db = "master".into();
            } else if db == target {
                db = if target == "postgres" {
                    "template1"
                } else {
                    "postgres"
                }
                .into();
            }
            db
        }
        ObjectOp::CreateDatabase { .. } | ObjectOp::DropDatabase { .. } => String::new(),
        _ => req.database.clone(),
    };
    if let ObjectOp::DropDatabase { name } = &req.op {
        pool.release_database(conn_id, name).await;
    }
    run_on_temp(pool, conn_id, &database, conn.kind, &stmts).await?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(conn = %conn.name, statements = stmts.len(), elapsed_ms, "对象操作已执行");
    Ok(RunResult {
        statements: stmts.len(),
        elapsed_ms,
    })
}

/// SQLite 上建在 table（表或视图）上的触发器的定义，删除重建表或视图后要重新创建。
pub(super) async fn sqlite_triggers(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    schema: &str,
    table: &str,
) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    for o in pool.objects(conn_id, database, schema).await? {
        if o.kind != ObjectKind::Trigger || o.table != table {
            continue;
        }
        let obj = ObjRef {
            kind: ObjectKind::Trigger,
            name: o.name,
            table: o.table,
            args: String::new(),
        };
        let sql = pool.ddl(conn_id, database, schema, &obj).await?;
        out.push(sql.trim_end().trim_end_matches(';').to_string());
    }
    Ok(out)
}

/// 在临时会话上依次执行，见 [`exec_all`]。
pub(super) async fn run_on_temp(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    kind: DbKind,
    stmts: &[String],
) -> ApiResult<()> {
    let mut s = pool.temp_session(conn_id, database).await?;
    let r = exec_all(&mut *s, kind, stmts).await;
    s.close().await;
    r
}

async fn exec(s: &mut dyn Session, sql: &str) -> ApiResult<()> {
    s.execute(sql, &mut Collect::with_limit(1)).await?;
    Ok(())
}

/// 依次执行。多条语句时放在一个事务里，失败整体回滚；MySQL、Oracle 的 DDL 会隐式提交，不用事务。
async fn exec_all(s: &mut dyn Session, kind: DbKind, stmts: &[String]) -> ApiResult<()> {
    let tx = stmts.len() > 1 && kind != DbKind::Mysql && !kind.plsql() && kind.caps().transactions;
    // SQLite 重建表时要删除旧表，外键检查打开时会先删除它的行，引用它的子表的行被级联删除或挡住删除。
    // 事务里不能修改这个设置，要在开始前关闭；临时会话用完就关，不用恢复。
    if kind == DbKind::Sqlite && stmts.first().is_some_and(|s| s == SQLITE_REBUILD) {
        exec(s, "PRAGMA foreign_keys = OFF").await?;
    }
    if tx {
        exec(s, dml::begin(kind)).await?;
    }
    for (i, sql) in stmts.iter().enumerate() {
        let Err(e) = s.execute(sql, &mut Collect::with_limit(1)).await else {
            continue;
        };
        if tx {
            let _ = exec(s, "ROLLBACK").await;
        }
        if stmts.len() == 1 {
            return Err(e.into());
        }
        let n = i + 1;
        let msg = if tx {
            msg!(
                "err.object.stmtFailedRolledBack",
                "第 {n} 条语句执行失败，已回滚",
                n
            )
        } else {
            msg!("err.object.stmtFailed", "第 {n} 条语句执行失败", n)
        };
        return Err(error::OBJECT_FAILED.msg(msg.with_cause(&e.message)));
    }
    if tx {
        exec(s, "COMMIT").await?;
    }
    Ok(())
}

/// 表维护，返回数据库给出的每张表的结果。
pub async fn maintain(
    pool: &DbPool,
    conn_id: &str,
    database: &str,
    tables: &[String],
    op: Maintain,
) -> ApiResult<MaintainResult> {
    let conn = pool.conn(conn_id)?;
    if !conn.kind.caps().maintenance || tables.is_empty() {
        return Err(unsupported());
    }
    if conn.read_only && !op.read_only() {
        return Err(error::READ_ONLY.err());
    }
    let sql = Scope {
        kind: conn.kind,
        database,
        schema: "",
    }
    .maintain(tables, op);
    let mut s = pool.temp_session(conn_id, database).await?;
    let mut c = Collect::default();
    let r = s.execute(&sql, &mut c).await;
    s.close().await;
    r?;
    info!(conn = %conn.name, tables = tables.len(), ?op, "表维护已执行");
    Ok(MaintainResult {
        columns: c.columns,
        rows: c.rows,
    })
}
