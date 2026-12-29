//! 数据字典：读取模式、对象、表结构和定义。用 ALL_ 开头的视图，只看得到有权限的对象。

use std::collections::{BTreeMap, HashMap, HashSet};

use super::client::{Conn, Result};
use super::partition;
use crate::core::db::explain::PlanNode;
use crate::core::db::{
    ColumnInfo, DatabaseInfo, DbKind, DbObject, Grid, LintInfo, MAX_LINT_RELATIONS, MAX_RELATIONS,
    ObjRef, ObjectKind, PUBLIC_SYNONYM, Pdb, Relation, TableStat, ValueKind, Variable, terminate,
};
use crate::core::schema::{
    CheckDef, ColumnDef, DesignInfo, ForeignKeyDef, IndexDef, IndexPart, ParamShape, RoutineDef,
    RoutineMember, RoutineParam, SequenceDef, TableDef, TypeSize, UnitError, ViewDef,
};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design;
use crate::core::sql::dml::text_literal;
use crate::core::sql::lexer::Lexer;
use crate::core::sql::partition::with_movement;

pub(super) type Row = Vec<Option<String>>;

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

/// 查询一个模式的内容，table 不为空时只查这张表；column 是表名所在的列。
pub(super) fn scoped(
    c: &Conn,
    sql: &str,
    owner: &str,
    column: &str,
    table: Option<&str>,
    tail: &str,
) -> Result<Vec<Row>> {
    match table {
        Some(t) => c.query(&format!("{sql} AND {column} = :2 {tail}"), &[owner, t]),
        None => c.query(&format!("{sql} {tail}"), &[owner]),
    }
}

pub fn schemas(c: &Conn) -> Result<Vec<String>> {
    Ok(
        c.query("SELECT username FROM all_users ORDER BY username", &[])?
            .iter()
            .map(|r| text(r, 0))
            .collect(),
    )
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
        "TYPE" => ObjectKind::Type,
        "SYNONYM" => ObjectKind::Synonym,
        _ => return None,
    })
}

/// 系统为嵌套表、物化视图日志、索引组织表的溢出段建的表，以及标识列的序列，不列出。
const HIDDEN: &str = "o.object_name NOT LIKE 'BIN$%' AND o.object_name NOT LIKE 'ISEQ$$\\_%' ESCAPE '\\' \
     AND o.object_name NOT LIKE 'MLOG$\\_%' ESCAPE '\\' AND o.object_name NOT LIKE 'RUPD$\\_%' ESCAPE '\\' \
     AND o.object_name NOT LIKE 'SYS\\_IOT\\_OVER\\_%' ESCAPE '\\' \
     AND o.object_name NOT LIKE 'DR$%' AND o.secondary = 'N'";

pub fn objects(c: &Conn, owner: &str) -> Result<Vec<DbObject>> {
    let rows = c.query(
        &format!(
            "SELECT o.object_name, o.object_type, o.status FROM all_objects o WHERE o.owner = :1 \
             AND o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW', 'FUNCTION', 'PROCEDURE', 'SEQUENCE', \
             'PACKAGE', 'PACKAGE BODY', 'TYPE', 'TYPE BODY', 'SYNONYM', 'TRIGGER') \
             AND o.subobject_name IS NULL AND o.object_name NOT LIKE 'SYS\\_PLSQL\\_%' ESCAPE '\\' \
             AND o.object_name NOT LIKE 'SYSTP%==' AND {HIDDEN} ORDER BY o.object_name"
        ),
        &[owner],
    )?;
    // 包和类型的头或体有一个无效就算无效。
    let invalid: HashSet<(ObjectKind, String)> = rows
        .iter()
        .filter(|r| text(r, 2) == "INVALID")
        .filter_map(|r| {
            let ty = text(r, 1);
            let kind = object_kind(ty.trim_end_matches(" BODY"))?;
            Some((kind, text(r, 0)))
        })
        .collect();
    // 物化视图还有一张同名的表。
    let mviews: HashSet<String> = rows
        .iter()
        .filter(|r| text(r, 1) == "MATERIALIZED VIEW")
        .map(|r| text(r, 0))
        .collect();
    let mut out: Vec<DbObject> = rows
        .iter()
        .filter_map(|r| {
            let (name, kind) = (text(r, 0), object_kind(&text(r, 1))?);
            // 触发器在下面和所属的表一起读。
            if kind == ObjectKind::Trigger || kind == ObjectKind::Table && mviews.contains(&name) {
                return None;
            }
            Some(DbObject::new(name, kind, String::new()))
        })
        .collect();
    let targets = synonyms(c, owner)?;
    for o in out.iter_mut().filter(|o| o.kind == ObjectKind::Synonym) {
        o.table = targets.get(&o.name).cloned().unwrap_or_default();
    }
    // 指向这个模式的公有同义词也列出来；数据库自带的模式有上万个，不列。
    if !super::SYSTEM_SCHEMAS.contains(&owner) {
        for r in c.query(
            "SELECT synonym_name, table_owner, table_name, db_link FROM all_synonyms \
             WHERE owner = 'PUBLIC' AND table_owner = :1 ORDER BY synonym_name",
            &[owner],
        )? {
            let mut o = DbObject::new(text(&r, 0), ObjectKind::Synonym, String::new());
            o.table = synonym_target(&r);
            o.args = PUBLIC_SYNONYM.into();
            out.push(o);
        }
    }
    let comments = table_comments(c, owner, None)?;
    for o in out.iter_mut().filter(|o| o.kind.is_relation()) {
        o.comment = comments.get(&o.name).cloned().unwrap_or_default();
    }
    for r in c.query(
        "SELECT trigger_name, table_name, status FROM all_triggers WHERE owner = :1 \
         AND trigger_name NOT LIKE 'BIN$%' ORDER BY trigger_name",
        &[owner],
    )? {
        let mut o = DbObject::new(text(&r, 0), ObjectKind::Trigger, String::new());
        o.table = text(&r, 1);
        o.disabled = text(&r, 2) == "DISABLED";
        out.push(o);
    }
    for o in out.iter_mut().filter(|o| o.args.is_empty()) {
        o.invalid = invalid.contains(&(o.kind, o.name.clone()));
    }
    Ok(out)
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

/// 模式里的同义词指向哪里。ALL_SYNONYMS 不含经数据库链接指向别处的，有权限时用 DBA_SYNONYMS。
fn synonyms(c: &Conn, owner: &str) -> Result<HashMap<String, String>> {
    let read = |view: &str| {
        c.query(
            &format!(
                "SELECT synonym_name, table_owner, table_name, db_link FROM {view} WHERE owner = :1"
            ),
            &[owner],
        )
    };
    Ok(read("dba_synonyms")
        .or_else(|_| read("all_synonyms"))?
        .iter()
        .map(|r| (text(r, 0), synonym_target(r)))
        .collect())
}

fn table_comments(c: &Conn, owner: &str, table: Option<&str>) -> Result<HashMap<String, String>> {
    let mut out: HashMap<String, String> = scoped(
        c,
        "SELECT table_name, comments FROM all_tab_comments WHERE comments IS NOT NULL AND owner = :1",
        owner,
        "table_name",
        table,
        "",
    )?
    .iter()
    .map(|r| (text(r, 0), text(r, 1)))
    .collect();
    for r in scoped(
        c,
        "SELECT mview_name, comments FROM all_mview_comments WHERE comments IS NOT NULL AND owner = :1",
        owner,
        "mview_name",
        table,
        "",
    )? {
        // 没有写注释的物化视图，数据库会填一句默认的说明。
        let comment = text(&r, 1);
        if comment.starts_with("snapshot table for snapshot ") {
            out.remove(&text(&r, 0));
        } else {
            out.insert(text(&r, 0), comment);
        }
    }
    Ok(out)
}

pub fn relations(c: &Conn) -> Result<Vec<Relation>> {
    let rows = c.query(
        &format!(
            "SELECT * FROM (SELECT o.owner, o.object_name, MAX(o.object_type) KEEP \
             (DENSE_RANK FIRST ORDER BY DECODE(o.object_type, 'MATERIALIZED VIEW', 0, 1)) \
             FROM all_objects o JOIN all_users u ON u.username = o.owner AND u.oracle_maintained = 'N' \
             WHERE o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') AND {HIDDEN} \
             GROUP BY o.owner, o.object_name ORDER BY o.object_name, o.owner) WHERE ROWNUM <= {MAX_RELATIONS}"
        ),
        &[],
    )?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(Relation {
                database: text(r, 0),
                schema: String::new(),
                name: text(r, 1),
                kind: object_kind(&text(r, 2))?,
            })
        })
        .collect())
}

/// 行数和占用的空间来自最近一次收集的统计信息。
pub fn table_stats(c: &Conn, owner: &str, table: Option<&str>) -> Result<Vec<TableStat>> {
    let kinds = scoped(
        c,
        &format!(
            "SELECT o.object_name, o.object_type, TO_CHAR(o.created, 'YYYY-MM-DD HH24:MI:SS'), \
             TO_CHAR(o.last_ddl_time, 'YYYY-MM-DD HH24:MI:SS') FROM all_objects o \
             WHERE o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') AND {HIDDEN} AND o.owner = :1"
        ),
        owner,
        "o.object_name",
        table,
        "ORDER BY o.object_name",
    )?;
    let stats: HashMap<String, Row> = scoped(
        c,
        "SELECT t.table_name, t.num_rows, t.blocks * NVL(s.block_size, 8192) FROM all_tables t \
         LEFT JOIN user_tablespaces s ON s.tablespace_name = t.tablespace_name WHERE t.owner = :1",
        owner,
        "t.table_name",
        table,
        "",
    )?
    .into_iter()
    .map(|r| (text(&r, 0), r))
    .collect();
    // 没有收集过统计信息时块数为空，改用分配的空间。
    let segments = if stats.values().any(|r| num(r, 2).is_none()) {
        table_segments(c, owner, table)
    } else {
        HashMap::new()
    };
    let indexes: HashMap<String, Option<u64>> = scoped(
        c,
        "SELECT i.table_name, SUM(i.leaf_blocks * NVL(s.block_size, 8192)) FROM all_indexes i \
         LEFT JOIN user_tablespaces s ON s.tablespace_name = i.tablespace_name WHERE i.table_owner = :1",
        owner,
        "i.table_name",
        table,
        "GROUP BY i.table_name",
    )?
    .iter()
    .map(|r| (text(r, 0), num(r, 1)))
    .collect();
    let comments = table_comments(c, owner, table)?;
    let mviews: HashSet<String> = kinds
        .iter()
        .filter(|r| text(r, 1) == "MATERIALIZED VIEW")
        .map(|r| text(r, 0))
        .collect();
    Ok(kinds
        .iter()
        .filter_map(|r| {
            let (name, kind) = (text(r, 0), object_kind(&text(r, 1))?);
            if kind == ObjectKind::Table && mviews.contains(&name) {
                return None;
            }
            let s = stats.get(&name);
            Some(TableStat {
                kind: Some(kind),
                rows: s.and_then(|s| num(s, 1)),
                no_stats: s.is_some_and(|s| num(s, 1).is_none()),
                data_size: s
                    .and_then(|s| num(s, 2))
                    .or_else(|| segments.get(&name).copied()),
                index_size: indexes.get(&name).copied().flatten(),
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

/// 各表分配的空间（字节）。DBA_SEGMENTS 要有权限；没有时只能看到自己的，看不到的不列出。
fn table_segments(c: &Conn, owner: &str, table: Option<&str>) -> HashMap<String, u64> {
    let load = |from: &str| {
        scoped(
            c,
            &format!(
                "SELECT segment_name, SUM(bytes) FROM {from} = :1 AND segment_type LIKE 'TABLE%'"
            ),
            owner,
            "segment_name",
            table,
            "GROUP BY segment_name",
        )
    };
    load("dba_segments WHERE owner")
        .or_else(|_| load("user_segments WHERE USER"))
        .unwrap_or_default()
        .iter()
        .filter_map(|r| Some((text(r, 0), num(r, 1)?)))
        .collect()
}

pub fn schema_info(c: &Conn, owner: &str) -> Result<DatabaseInfo> {
    let charset = c
        .query(
            "SELECT value FROM nls_database_parameters WHERE parameter = 'NLS_CHARACTERSET'",
            &[],
        )?
        .first()
        .map(|r| text(r, 0))
        .unwrap_or_default();
    // DBA_SEGMENTS 要有权限；没有时只能看到自己的。
    let size = c
        .query(
            "SELECT SUM(bytes) FROM dba_segments WHERE owner = :1",
            &[owner],
        )
        .or_else(|_| {
            c.query(
                "SELECT SUM(bytes) FROM user_segments WHERE USER = :1",
                &[owner],
            )
        })?
        .first()
        .and_then(|r| num(r, 0));
    Ok(DatabaseInfo {
        charset,
        size,
        ..Default::default()
    })
}

/// 数据字典里的一列。
struct Col {
    table: String,
    def: ColumnDef,
    nullable: bool,
}

/// 完整的类型。长度单位总是写明，不受会话的 NLS_LENGTH_SEMANTICS 影响。
fn type_text(r: &Row, at: usize) -> String {
    let name = text(r, at);
    let owner = text(r, at + 1);
    let (length, chars, used) = (num(r, at + 2), num(r, at + 3), text(r, at + 4));
    let precision = num(r, at + 5);
    let scale: Option<i64> = r[at + 6].as_ref().and_then(|v| v.trim().parse().ok());
    let q = |s: &str| DbKind::Oracle.quote_ident(s);
    match name.as_str() {
        "VARCHAR2" | "CHAR" => {
            if used == "C" {
                format!("{name}({} CHAR)", chars.unwrap_or(1))
            } else {
                format!("{name}({} BYTE)", length.unwrap_or(1))
            }
        }
        "NVARCHAR2" | "NCHAR" => format!("{name}({})", chars.unwrap_or(1)),
        "RAW" => format!("RAW({})", length.unwrap_or(1)),
        "UROWID" => format!("UROWID({})", length.unwrap_or(4000)),
        "NUMBER" => match (precision, scale) {
            (None, None) => "NUMBER".into(),
            (None, Some(s)) => format!("NUMBER(*,{s})"),
            (Some(p), None | Some(0)) => format!("NUMBER({p})"),
            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
        },
        "FLOAT" => format!("FLOAT({})", precision.unwrap_or(126)),
        "XMLTYPE" => name,
        _ if owner.is_empty() || owner == "PUBLIC" => name,
        _ => format!("{}.{}", q(&owner), q(&name)),
    }
}

/// 标识列的 GENERATED 后面的写法：表名、列名到是否 ALWAYS。
fn identities(
    c: &Conn,
    owner: &str,
    table: Option<&str>,
) -> Result<HashMap<(String, String), bool>> {
    Ok(scoped(
        c,
        "SELECT table_name, column_name, generation_type FROM all_tab_identity_cols WHERE owner = :1",
        owner,
        "table_name",
        table,
        "",
    )?
    .iter()
    .map(|r| ((text(r, 0), text(r, 1)), text(r, 2) == "ALWAYS"))
    .collect())
}

fn load_columns(c: &Conn, major: u32, owner: &str, table: Option<&str>) -> Result<Vec<Col>> {
    // 向量的维数和格式只在 23ai 的 VECTOR_INFO 里。
    let vector = if major >= 23 {
        "c.vector_info"
    } else {
        "CAST(NULL AS VARCHAR2(1))"
    };
    let rows = scoped(
        c,
        &format!(
            "SELECT c.table_name, c.column_name, c.data_type, c.data_type_owner, c.data_length, c.char_length, \
             c.char_used, c.data_precision, c.data_scale, c.nullable, c.virtual_column, c.identity_column, \
             c.default_on_null, m.comments, {vector}, c.data_default \
             FROM all_tab_cols c LEFT JOIN all_col_comments m \
             ON m.owner = c.owner AND m.table_name = c.table_name AND m.column_name = c.column_name \
             WHERE c.hidden_column = 'NO' AND c.owner = :1"
        ),
        owner,
        "c.table_name",
        table,
        "ORDER BY c.table_name, c.column_id",
    )?;
    let identity = if rows.iter().any(|r| yes(r, 11)) {
        identities(c, owner, table)?
    } else {
        HashMap::new()
    };
    Ok(rows
        .iter()
        .map(|r| {
            let (table, name) = (text(r, 0), text(r, 1));
            let auto = yes(r, 11);
            let expr = text(r, 15).trim().to_string();
            let generated = yes(r, 10);
            let mut data_type = type_text(r, 2);
            if data_type == "VECTOR" && !text(r, 14).is_empty() {
                data_type = text(r, 14);
            }
            // 同一个模式里的自定义类型不带模式名，转储和传输到别的模式时才能用。
            let own = format!("{}.", DbKind::Oracle.quote_ident(owner));
            if let Some(t) = data_type.strip_prefix(&own) {
                data_type = t.to_string();
            }
            let def = ColumnDef {
                orig: name.clone(),
                data_type,
                not_null: !yes(r, 9),
                always: auto
                    && identity
                        .get(&(table.clone(), name.clone()))
                        .copied()
                        .unwrap_or(true),
                auto_increment: auto,
                default: if auto && yes(r, 12) {
                    "ON NULL".into()
                } else if auto || generated || expr.eq_ignore_ascii_case("NULL") {
                    String::new()
                } else if yes(r, 12) {
                    format!("ON NULL {expr}")
                } else {
                    expr.clone()
                },
                generated: if generated { expr } else { String::new() },
                comment: text(r, 13),
                name,
                ..Default::default()
            };
            Col {
                nullable: yes(r, 9),
                table,
                def,
            }
        })
        .collect())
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

fn load_constraints(
    c: &Conn,
    owner: &str,
    table: Option<&str>,
    kinds: &str,
) -> Result<Vec<Constraint>> {
    let mut columns: HashMap<(String, String), Vec<String>> = HashMap::new();
    for r in scoped(
        c,
        "SELECT table_name, constraint_name, column_name FROM all_cons_columns WHERE owner = :1",
        owner,
        "table_name",
        table,
        "ORDER BY constraint_name, position",
    )? {
        columns
            .entry((text(&r, 0), text(&r, 1)))
            .or_default()
            .push(text(&r, 2));
    }
    Ok(scoped(
        c,
        &format!(
            "SELECT table_name, constraint_name, constraint_type, r_owner, r_constraint_name, delete_rule, \
             index_name, search_condition FROM all_constraints \
             WHERE constraint_type IN ({kinds}) AND constraint_name NOT LIKE 'BIN$%' AND owner = :1"
        ),
        owner,
        "table_name",
        table,
        "ORDER BY table_name, constraint_name",
    )?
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

pub fn columns(c: &Conn, major: u32, owner: &str, table: &str) -> Result<Vec<ColumnInfo>> {
    let pk: Vec<String> = load_constraints(c, owner, Some(table), "'P'")?
        .into_iter()
        .flat_map(|k| k.columns)
        .collect();
    Ok(load_columns(c, major, owner, Some(table))?
        .into_iter()
        .map(|x| {
            let d = x.def;
            let boolean = d.data_type == "BOOLEAN";
            ColumnInfo {
                nullable: x.nullable,
                default: Some(d.default).filter(|s| !s.is_empty()),
                primary_key: pk.contains(&d.name),
                auto_increment: d.auto_increment,
                generated: !d.generated.is_empty(),
                comment: d.comment,
                value_kind: if boolean {
                    ValueKind::Bool
                } else {
                    ValueKind::Plain
                },
                options: if boolean {
                    vec!["TRUE".into(), "FALSE".into()]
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
pub fn unique_keys(c: &Conn, owner: &str, table: &str) -> Result<Vec<Vec<String>>> {
    let pk: HashSet<String> = load_constraints(c, owner, Some(table), "'P'")?
        .into_iter()
        .map(|k| k.index)
        .collect();
    Ok(load_indexes(c, owner, Some(table))?
        .into_iter()
        .filter(|(_, i)| {
            i.unique && !pk.contains(&i.name) && i.columns.iter().all(|p| p.expr.is_empty())
        })
        .map(|(_, i)| i.columns.into_iter().map(|p| p.column).collect())
        .collect())
}

/// 表上的索引：(表名, 索引)，不含大字段的索引。
fn load_indexes(c: &Conn, owner: &str, table: Option<&str>) -> Result<Vec<(String, IndexDef)>> {
    let mut exprs: HashMap<(String, String), String> = scoped(
        c,
        "SELECT index_name, column_position, column_expression FROM all_ind_expressions WHERE table_owner = :1",
        owner,
        "table_name",
        table,
        "",
    )?
    .iter()
    .map(|r| ((text(r, 0), text(r, 1)), text(r, 2)))
    .collect();
    let mut parts: HashMap<String, Vec<IndexPart>> = HashMap::new();
    for r in scoped(
        c,
        "SELECT index_name, column_position, column_name, descend FROM all_ind_columns WHERE table_owner = :1",
        owner,
        "table_name",
        table,
        "ORDER BY index_name, column_position",
    )? {
        let mut p = IndexPart {
            column: text(&r, 2),
            desc: text(&r, 3) == "DESC",
            ..Default::default()
        };
        if let Some(e) = exprs.remove(&(text(&r, 0), text(&r, 1))) {
            // 降序的列在字典里也是表达式，内容是带引号的列名。
            match e.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                Some(name) if !name.contains('"') => p.column = name.to_string(),
                _ => {
                    p.column.clear();
                    p.expr = e.trim().to_string();
                }
            }
        }
        parts.entry(text(&r, 0)).or_default().push(p);
    }
    Ok(scoped(
        c,
        "SELECT table_name, index_name, uniqueness, index_type FROM all_indexes \
         WHERE index_type NOT IN ('LOB', 'CLUSTER') AND index_name NOT LIKE 'BIN$%' AND table_owner = :1",
        owner,
        "table_name",
        table,
        "ORDER BY table_name, index_name",
    )?
    .iter()
    .map(|r| {
        let (name, ty) = (text(r, 1), text(r, 3));
        let index = IndexDef {
            columns: parts.remove(&name).unwrap_or_default(),
            unique: text(r, 2) == "UNIQUE",
            kind: if ty.contains("BITMAP") {
                "BITMAP".into()
            } else if ty.contains("DOMAIN") || ty == "VECTOR" {
                ty
            } else {
                String::new()
            },
            name,
            ..Default::default()
        };
        (text(r, 0), index)
    })
    .collect())
}

pub fn foreign_keys(
    c: &Conn,
    owner: &str,
    table: Option<&str>,
) -> Result<HashMap<String, Vec<ForeignKeyDef>>> {
    let list = load_constraints(c, owner, table, "'R'")?;
    fks(c, owner, table, &list)
}

fn fks(
    c: &Conn,
    owner: &str,
    table: Option<&str>,
    list: &[Constraint],
) -> Result<HashMap<String, Vec<ForeignKeyDef>>> {
    let mut out: HashMap<String, Vec<ForeignKeyDef>> = HashMap::new();
    if !list.iter().any(|k| k.kind == "R") {
        return Ok(out);
    }
    // 引用的约束可能在其他模式里，都在手上时不用再查。
    let mut refs: HashMap<(String, String), (String, Vec<String>)> = list
        .iter()
        .filter(|k| matches!(k.kind.as_str(), "P" | "U"))
        .map(|k| {
            (
                (owner.to_string(), k.name.clone()),
                (k.table.clone(), k.columns.clone()),
            )
        })
        .collect();
    let known = |k: &Constraint| refs.contains_key(&(k.r_owner.clone(), k.r_name.clone()));
    let rows = if list.iter().filter(|k| k.kind == "R").all(known) {
        Vec::new()
    } else {
        refs.clear();
        scoped(
            c,
            "SELECT cc.owner, cc.constraint_name, cc.table_name, cc.column_name FROM all_constraints k \
         JOIN all_cons_columns cc ON cc.owner = k.r_owner AND cc.constraint_name = k.r_constraint_name \
         WHERE k.constraint_type = 'R' AND k.owner = :1",
            owner,
            "k.table_name",
            table,
            "GROUP BY cc.owner, cc.constraint_name, cc.table_name, cc.column_name, cc.position \
         ORDER BY cc.owner, cc.constraint_name, cc.position",
        )?
    };
    for r in rows {
        let e = refs
            .entry((text(&r, 0), text(&r, 1)))
            .or_insert_with(|| (text(&r, 2), Vec::new()));
        e.1.push(text(&r, 3));
    }
    for k in list.iter().filter(|k| k.kind == "R") {
        let (ref_table, ref_columns) = refs
            .get(&(k.r_owner.clone(), k.r_name.clone()))
            .cloned()
            .unwrap_or_default();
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
            on_update: String::new(),
            on_delete: if k.delete_rule == "NO ACTION" {
                String::new()
            } else {
                k.delete_rule.clone()
            },
        });
    }
    Ok(out)
}

/// 列的 NOT NULL 在字典里也是检查约束。
fn is_not_null(k: &Constraint) -> bool {
    match k.columns.as_slice() {
        [c] => k.condition.trim() == format!("\"{c}\" IS NOT NULL"),
        _ => false,
    }
}

/// 表的结构，table 为空时读整个模式。
pub fn table_defs(
    c: &Conn,
    major: u32,
    owner: &str,
    table: Option<&str>,
) -> Result<BTreeMap<String, TableDef>> {
    let rows = scoped(
        c,
        "SELECT table_name, temporary, duration, partitioned, row_movement FROM all_tables WHERE nested = 'NO' AND secondary = 'N' \
         AND (iot_type IS NULL OR iot_type = 'IOT') AND table_name NOT LIKE 'BIN$%' AND owner = :1",
        owner,
        "table_name",
        table,
        "",
    )?;
    let mut parts = if rows.iter().any(|r| yes(r, 3)) {
        partition::tables(c, owner, table)?
    } else {
        HashMap::new()
    };
    let mut out: BTreeMap<String, TableDef> = rows
        .iter()
        .map(|r| {
            let name = text(r, 0);
            let mut partition_by = parts.remove(&name).unwrap_or_default();
            if !partition_by.is_empty() && text(r, 4) == "ENABLED" {
                partition_by = with_movement(partition_by);
            }
            let def = TableDef {
                name: name.clone(),
                partition_by,
                temporary: match (yes(r, 1), text(r, 2).as_str()) {
                    (false, _) => String::new(),
                    (true, "SYS$SESSION") => "PRESERVE ROWS".into(),
                    (true, _) => "DELETE ROWS".into(),
                },
                ..Default::default()
            };
            (name, def)
        })
        .collect();
    if out.is_empty() {
        return Ok(out);
    }
    let mut index_parts = partition::indexes(c, owner, table)?;
    for (name, comment) in table_comments(c, owner, table)? {
        if let Some(t) = out.get_mut(&name) {
            t.comment = comment;
        }
    }
    for x in load_columns(c, major, owner, table)? {
        if let Some(t) = out.get_mut(&x.table) {
            t.columns.push(x.def);
        }
    }
    let list = load_constraints(c, owner, table, "'P', 'U', 'R', 'C'")?;
    for (name, keys) in fks(c, owner, table, &list)? {
        if let Some(t) = out.get_mut(&name) {
            t.foreign_keys = keys;
        }
    }
    let mut backing = HashSet::new();
    for k in list {
        let Some(t) = out.get_mut(&k.table) else {
            continue;
        };
        match k.kind.as_str() {
            "P" => {
                t.primary_key_partition = index_parts.remove(&k.index).unwrap_or_default();
                backing.insert(k.index);
                t.primary_key = k.columns;
                t.primary_key_name = k.name;
            }
            "U" => {
                let partition = index_parts.remove(&k.index).unwrap_or_default();
                backing.insert(k.index);
                t.indexes.push(IndexDef {
                    partition,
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
            "C" if !is_not_null(&k) => t.checks.push(CheckDef {
                name: k.name,
                expr: k.condition.trim().to_string(),
            }),
            _ => {}
        }
    }
    for (name, mut index) in load_indexes(c, owner, table)? {
        if backing.contains(&index.name) {
            continue;
        }
        if let Some(t) = out.get_mut(&name) {
            // 全文、空间、向量索引设计器表达不了，按原来的定义重建。
            if !index.kind.is_empty() && index.kind != "BITMAP" {
                index.sql = get_ddl(c, "INDEX", owner, &index.name)?.unwrap_or_default();
            }
            index.partition = index_parts.remove(&index.name).unwrap_or_default();
            t.indexes.push(index);
        }
    }
    Ok(out)
}

pub fn view_def(c: &Conn, owner: &str, view: &str) -> Result<Option<ViewDef>> {
    let Some(definition) = view_text(c, owner, view)? else {
        return Ok(None);
    };
    let checked = !c
        .query(
            "SELECT 1 FROM all_constraints WHERE constraint_type = 'V' AND owner = :1 AND table_name = :2",
            &[owner, view],
        )?
        .is_empty();
    let names: Vec<String> = c
        .query(
            "SELECT column_name FROM all_tab_columns WHERE owner = :1 AND table_name = :2 ORDER BY column_id",
            &[owner, view],
        )?
        .iter()
        .map(|r| text(r, 0))
        .collect();
    let mut body = definition
        .trim()
        .trim_end_matches(';')
        .trim_end()
        .to_string();
    if checked {
        body = strip_check_option(&body).to_string();
    }
    // 视图名后面写了列名时，查询结果的列名和视图的不一样。
    let same = c
        .prepare(&body)
        .and_then(|mut s| {
            s.describe()?;
            Ok(s.columns()
                .into_iter()
                .map(|c| c.name)
                .eq(names.iter().cloned()))
        })
        .unwrap_or(false);
    Ok(Some(ViewDef {
        name: view.to_string(),
        columns: if same {
            String::new()
        } else {
            quoted_list(&names)
        },
        definition: body,
        check_option: if checked { "CASCADED" } else { "" }.into(),
        ..Default::default()
    }))
}

fn quoted_list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| DbKind::Oracle.quote_ident(n))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 去掉查询结尾的 `WITH CHECK OPTION [CONSTRAINT 名称]`。
fn strip_check_option(sql: &str) -> &str {
    let mut lx = Lexer::new(sql);
    let mut found = None;
    let mut prev: Option<(usize, bool)> = None;
    while let Some((start, _, t)) = lx.next() {
        match prev {
            Some((at, true)) if t.is("CHECK") => found = Some(at),
            _ => {}
        }
        prev = Some((start, t.is("WITH")));
    }
    found.map_or(sql, |at| sql[..at].trim_end())
}

fn view_text(c: &Conn, owner: &str, view: &str) -> Result<Option<String>> {
    Ok(c.query(
        "SELECT text FROM all_views WHERE owner = :1 AND view_name = :2",
        &[owner, view],
    )?
    .into_iter()
    .next()
    .map(|r| text(&r, 0)))
}

/// 模式里普通视图的定义，写法和 [`get_ddl`] 的结果一样：逐个取很慢，这里一次读完。
/// 对象视图、带约束或隐藏列等写法拼不出来的不在结果里。
pub fn view_ddls(c: &Conn, major: u32, owner: &str) -> Result<HashMap<String, String>> {
    let mut columns: HashMap<String, Vec<String>> = HashMap::new();
    let mut other: HashSet<String> = c
        .query(
            "SELECT DISTINCT table_name FROM all_constraints WHERE owner = :1 \
             AND table_name IN (SELECT view_name FROM all_views WHERE owner = :2)",
            &[owner, owner],
        )?
        .iter()
        .map(|r| text(r, 0))
        .collect();
    for r in c.query(
        "SELECT table_name, column_name, hidden_column FROM all_tab_cols WHERE owner = :1 \
         AND table_name IN (SELECT view_name FROM all_views WHERE owner = :2) \
         ORDER BY table_name, column_id",
        &[owner, owner],
    )? {
        if yes(&r, 2) {
            other.insert(text(&r, 0));
        }
        columns.entry(text(&r, 0)).or_default().push(text(&r, 1));
    }
    // 12.2 才有这一列，按主版本号分不出 12.1 和 12.2。
    let collation = if major >= 18 {
        "AND v.default_collation = 'USING_NLS_COMP'"
    } else {
        ""
    };
    let rows = c.query(
        &format!(
            "SELECT v.view_name, v.text FROM all_views v JOIN all_objects o \
             ON o.owner = v.owner AND o.object_name = v.view_name AND o.object_type = 'VIEW' \
             WHERE v.owner = :1 AND v.view_type IS NULL AND v.superview_name IS NULL \
             AND v.bequeath = 'DEFINER' AND o.editionable = 'Y' {collation}"
        ),
        &[owner],
    )?;
    Ok(rows
        .iter()
        .map(|r| (text(r, 0), text(r, 1)))
        // 结尾是行注释时，后面加的分号会被注释掉。
        .filter(|(name, body)| {
            !other.contains(name)
                && !body.is_empty()
                && !body.lines().next_back().is_some_and(|l| l.contains("--"))
        })
        .filter_map(|(name, body)| {
            let list = quoted_list(columns.get(&name)?);
            let sql = format!(
                "CREATE OR REPLACE FORCE EDITIONABLE VIEW {} ({list}) AS \n  {body};",
                DbKind::Oracle.quote_ident(&name)
            );
            Some((name, sql))
        })
        .collect())
}

/// 用 DBMS_METADATA 取定义，对象不存在或没有权限时返回 None。
fn get_ddl(c: &Conn, ty: &str, owner: &str, name: &str) -> Result<Option<String>> {
    c.prepare(
        "BEGIN\n\
         DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SQLTERMINATOR', TRUE);\n\
         DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', TRUE);\n\
         DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SEGMENT_ATTRIBUTES', FALSE);\n\
         BEGIN DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'EMIT_SCHEMA', FALSE);\n\
         EXCEPTION WHEN OTHERS THEN NULL; END;\n\
         END;",
    )?
    .execute()?;
    match c.query(
        "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual",
        &[ty, name, owner],
    ) {
        Ok(rows) => Ok(rows
            .first()
            .map(|r| text(r, 0).trim().to_string())
            .filter(|s| !s.is_empty())),
        // 不存在，或者没有查看其他模式的权限。
        Err(e) if matches!(e.code, 31603 | 31604 | 31608) || e.message.contains("ORA-31603") => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// 对象在数据字典里的类型。
fn dict_type(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "TABLE",
        ObjectKind::View => "VIEW",
        ObjectKind::MaterializedView => "MATERIALIZED VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Sequence => "SEQUENCE",
        ObjectKind::Package => "PACKAGE",
        ObjectKind::Type => "TYPE",
        ObjectKind::Synonym => "SYNONYM",
        ObjectKind::Event | ObjectKind::Dictionary => "",
    }
}

/// ALL_SOURCE 里的源码，拼成可以执行的 CREATE 语句；包和类型的头和体各一条。
fn source(c: &Conn, ty: &str, owner: &str, name: &str) -> Result<Option<String>> {
    let body = format!("{ty} BODY");
    let rows = c.query(
        "SELECT s.type, s.text, o.editionable FROM all_source s LEFT JOIN all_objects o \
         ON o.owner = s.owner AND o.object_name = s.name AND o.object_type = s.type \
         AND o.subobject_name IS NULL \
         WHERE s.owner = :1 AND s.name = :2 AND s.type IN (:3, :4) ORDER BY s.type, s.line",
        &[owner, name, ty, &body],
    )?;
    let mut parts: Vec<(String, String)> = Vec::new();
    for r in &rows {
        if parts.last().is_none_or(|(t, _)| *t != text(r, 0)) {
            // 替换时不能改变这个属性，要照原样写上。
            let head = if text(r, 2) == "N" {
                "CREATE OR REPLACE NONEDITIONABLE "
            } else {
                "CREATE OR REPLACE "
            };
            parts.push((text(r, 0), head.to_string()));
        }
        if let Some((_, s)) = parts.last_mut() {
            s.push_str(&text(r, 1));
        }
    }
    let list: Vec<String> = parts
        .iter()
        .map(|(_, s)| format!("{}\n/", s.trim_end()))
        .collect();
    Ok((!list.is_empty()).then(|| list.join("\n\n")))
}

/// 参数或返回值的类型：可以用来声明变量的写法，和能不能放进查询结果。
/// 从 at 起依次是 data_type、type_owner、type_name、type_subname。
fn param_type(r: &Row, at: usize) -> (String, ParamShape) {
    let q = |s: String| DbKind::Oracle.quote_ident(&s);
    let (ty, owner, name, sub) = (
        text(r, at),
        text(r, at + 1),
        text(r, at + 2),
        text(r, at + 3),
    );
    let shape = match ty.as_str() {
        "REF CURSOR" => return ("SYS_REFCURSOR".into(), ParamShape::Cursor),
        "PL/SQL BOOLEAN" => return ("BOOLEAN".into(), ParamShape::Scalar),
        _ if ty.starts_with("OPAQUE") && name == "XMLTYPE" => {
            return ("XMLTYPE".into(), ParamShape::Scalar);
        }
        _ if name.is_empty() => return (ty, ParamShape::Scalar),
        _ if !sub.is_empty() => ParamShape::Opaque,
        "OBJECT" => ParamShape::Object,
        "TABLE" | "VARRAY" => ParamShape::Collection,
        _ => ParamShape::Opaque,
    };
    let mut full = if owner.is_empty() || owner == "PUBLIC" {
        q(name)
    } else {
        format!("{}.{}", q(owner), q(name))
    };
    match sub.as_str() {
        "" => {}
        "ROWTYPE" => full.push_str("%ROWTYPE"),
        _ => {
            full.push('.');
            full.push_str(&q(sub));
        }
    }
    if ty == "REF" {
        full = format!("REF {full}");
    }
    (full, shape)
}

/// 函数、存储过程的参数，或包里各个过程和函数的参数。
fn members(c: &Conn, owner: &str, obj: &ObjRef) -> Result<Vec<RoutineMember>> {
    let package = obj.kind == ObjectKind::Package;
    let (procs, args) = if package {
        (
            "object_name = :2 AND subprogram_id > 0",
            "package_name = :2",
        )
    } else {
        (
            "object_name = :2 AND procedure_name IS NULL AND object_type IN ('FUNCTION', 'PROCEDURE')",
            "package_name IS NULL AND object_name = :2",
        )
    };
    let mut out: Vec<(String, RoutineMember)> = c
        .query(
            &format!(
                "SELECT subprogram_id, NVL(procedure_name, object_name), pipelined FROM all_procedures \
                 WHERE owner = :1 AND {procs} ORDER BY subprogram_id"
            ),
            &[owner, &obj.name],
        )?
        .iter()
        .map(|r| {
            let m = RoutineMember {
                name: text(r, 1),
                pipelined: yes(r, 2),
                ..Default::default()
            };
            (text(r, 0), m)
        })
        .collect();
    for r in c.query(
        &format!(
            "SELECT subprogram_id, argument_name, position, in_out, defaulted, data_type, type_owner, type_name, \
             type_subname FROM all_arguments WHERE owner = :1 AND {args} AND data_level = 0 \
             AND data_type IS NOT NULL ORDER BY subprogram_id, sequence"
        ),
        &[owner, &obj.name],
    )? {
        let id = text(&r, 0);
        let Some((_, m)) = out.iter_mut().find(|(i, _)| *i == id) else {
            continue;
        };
        let (data_type, shape) = param_type(&r, 5);
        let ret = text(&r, 2) == "0";
        if ret {
            m.returns = data_type.clone();
        }
        m.params.push(RoutineParam {
            name: text(&r, 1),
            mode: if ret {
                "RETURN".into()
            } else {
                text(&r, 3).replace('/', "")
            },
            data_type,
            has_default: yes(&r, 4),
            shape,
            fields: Vec::new(),
        });
    }
    Ok(out.into_iter().map(|(_, m)| m).collect())
}

/// 编辑用的源码和执行用的参数。
pub fn routine_def(c: &Conn, owner: &str, obj: &ObjRef) -> Result<Option<RoutineDef>> {
    if !matches!(
        obj.kind,
        ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Package
            | ObjectKind::Type
            | ObjectKind::Trigger
    ) {
        return Ok(None);
    }
    let Some(source) = source(c, dict_type(obj.kind), owner, &obj.name)? else {
        return Ok(None);
    };
    let mut def = RoutineDef {
        source,
        ..Default::default()
    };
    match obj.kind {
        ObjectKind::Package => def.members = members(c, owner, obj)?,
        ObjectKind::Function | ObjectKind::Procedure => {
            if let Some(m) = members(c, owner, obj)?.into_iter().next() {
                def.params = m.params;
                def.returns = m.returns;
                def.pipelined = m.pipelined;
            }
        }
        _ => {}
    }
    Ok(Some(def))
}

pub fn unit_errors(c: &Conn, owner: &str, obj: &ObjRef) -> Result<Vec<UnitError>> {
    let ty = dict_type(obj.kind);
    let body = format!("{ty} BODY");
    Ok(c.query(
        "SELECT type, line, position, text FROM all_errors WHERE owner = :1 AND name = :2 \
         AND type IN (:3, :4) AND attribute = 'ERROR' ORDER BY type, sequence",
        &[owner, &obj.name, ty, &body],
    )?
    .iter()
    .map(|r| UnitError {
        body: text(r, 0) == body,
        line: num(r, 1).unwrap_or(1) as usize,
        column: num(r, 2).unwrap_or(1) as usize,
        text: text(r, 3).trim().to_string(),
    })
    .collect())
}

/// 会话列表。第一列是结束会话要用的 ID；阻塞者在别的实例上时写成 SID@实例。
pub fn sessions(c: &Conn) -> Result<Grid> {
    let rows = c.query(
        "SELECT s.sid || ',' || s.serial#, s.username, s.status, s.osuser, s.machine, s.program, \
                s.event, s.last_call_et, \
                CASE WHEN s.blocking_session IS NULL THEN NULL \
                     WHEN s.blocking_instance = SYS_CONTEXT('USERENV', 'INSTANCE') \
                     THEN s.blocking_session || ',' || \
                          (SELECT b.serial# FROM v$session b WHERE b.sid = s.blocking_session) \
                     ELSE s.blocking_session || '@' || s.blocking_instance END, \
                (SELECT q.sql_text FROM v$sql q WHERE q.sql_id = s.sql_id AND ROWNUM = 1) \
         FROM v$session s WHERE s.type <> 'BACKGROUND' ORDER BY s.sid",
        &[],
    )?;
    Ok(Grid {
        columns: [
            "SID,SERIAL#",
            "USERNAME",
            "STATUS",
            "OSUSER",
            "MACHINE",
            "PROGRAM",
            "EVENT",
            "SECONDS",
            "BLOCKED_BY",
            "SQL",
        ]
        .map(String::from)
        .to_vec(),
        rows,
    })
}

/// CDB 里的可插拔数据库和它们的服务名。种子库不能使用，不列出；连到 PDB 时只看得到自己。
pub fn pdbs(c: &Conn) -> Result<Vec<Pdb>> {
    let services = c.query(
        "SELECT con_id, network_name FROM v$active_services WHERE network_name IS NOT NULL ORDER BY network_name",
        &[],
    )?;
    Ok(c.query(
        "SELECT con_id, name, open_mode, restricted, \
         CASE WHEN con_id = SYS_CONTEXT('USERENV', 'CON_ID') THEN 'Y' ELSE 'N' END \
         FROM v$pdbs WHERE con_id > 2 ORDER BY name",
        &[],
    )?
    .iter()
    .map(|r| {
        let (id, name) = (text(r, 0), text(r, 1));
        let mut list: Vec<String> = services
            .iter()
            .filter(|s| text(s, 0) == id)
            .map(|s| text(s, 1))
            .collect();
        // 默认的服务和 PDB 同名，后面可能带域名。
        list.sort_by_key(|s| {
            let base = s.split('.').next().unwrap_or(s);
            !base.eq_ignore_ascii_case(&name)
        });
        Pdb {
            name,
            open_mode: text(r, 2),
            restricted: yes(r, 3),
            services: list,
            current: yes(r, 4),
        }
    })
    .collect())
}

/// 实例参数，status 为真时是累计的统计值。
pub fn variables(c: &Conn, status: bool) -> Result<Vec<Variable>> {
    let sql = if status {
        "SELECT name, value, NULL FROM v$sysstat ORDER BY name"
    } else {
        "SELECT name, display_value, description FROM v$parameter ORDER BY name"
    };
    Ok(c.query(sql, &[])?
        .into_iter()
        .map(|r| {
            let mut r = r.into_iter().map(Option::unwrap_or_default);
            let mut next = || r.next().unwrap_or_default();
            Variable {
                name: next(),
                value: next(),
                description: next(),
                group: String::new(),
            }
        })
        .collect())
}

pub fn sequence_def(c: &Conn, major: u32, owner: &str, name: &str) -> Result<Option<SequenceDef>> {
    Ok(c.query(
        "SELECT min_value, max_value, increment_by, cycle_flag, order_flag, cache_size, last_number \
         FROM all_sequences WHERE sequence_owner = :1 AND sequence_name = :2",
        &[owner, name],
    )?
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
        restartable: major >= 18,
        data_type: String::new(),
    }))
}

fn synonym_ddl(c: &Conn, owner: &str, name: &str) -> Result<Option<String>> {
    let q = |s: String| DbKind::Oracle.quote_ident(&s);
    Ok(c.query(
        "SELECT synonym_name, table_owner, table_name, db_link FROM all_synonyms \
         WHERE owner = :1 AND synonym_name = :2",
        &[owner, name],
    )?
    .first()
    .map(|r| {
        let public = if owner == PUBLIC_SYNONYM {
            "PUBLIC "
        } else {
            ""
        };
        let mut target = q(text(r, 2));
        if !text(r, 1).is_empty() {
            target = format!("{}.{target}", q(text(r, 1)));
        }
        if !text(r, 3).is_empty() {
            target = format!("{target}@{}", text(r, 3));
        }
        format!(
            "CREATE OR REPLACE {public}SYNONYM {} FOR {target};",
            q(name.to_string())
        )
    }))
}

fn sequence(c: &Conn, owner: &str, name: &str) -> Result<Option<String>> {
    let rows = c.query(
        "SELECT min_value, max_value, increment_by, cycle_flag, order_flag, cache_size, last_number \
         FROM all_sequences WHERE sequence_owner = :1 AND sequence_name = :2",
        &[owner, name],
    )?;
    Ok(rows.first().map(|r| {
        let cache = match text(r, 5).as_str() {
            "0" => "NOCACHE".to_string(),
            n => format!("CACHE {n}"),
        };
        format!(
            "CREATE SEQUENCE {} MINVALUE {} MAXVALUE {} INCREMENT BY {} START WITH {} {cache}{}{};",
            DbKind::Oracle.quote_ident(name),
            text(r, 0),
            text(r, 1),
            text(r, 2),
            text(r, 6),
            if yes(r, 4) { " ORDER" } else { "" },
            if yes(r, 3) { " CYCLE" } else { "" },
        )
    }))
}

pub fn ddl(c: &Conn, major: u32, owner: &str, obj: &ObjRef) -> Result<Option<String>> {
    let ty = match obj.kind {
        ObjectKind::Table => "TABLE",
        ObjectKind::View => "VIEW",
        ObjectKind::MaterializedView => "MATERIALIZED_VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Trigger => "TRIGGER",
        ObjectKind::Sequence => "SEQUENCE",
        ObjectKind::Package => "PACKAGE",
        ObjectKind::Type => "TYPE",
        ObjectKind::Synonym => "SYNONYM",
        ObjectKind::Event | ObjectKind::Dictionary => return Ok(None),
    };
    let name = obj.name.as_str();
    if obj.kind == ObjectKind::Table {
        return table_ddl(c, major, owner, name);
    }
    let owner = if obj.kind == ObjectKind::Synonym && obj.args == PUBLIC_SYNONYM {
        PUBLIC_SYNONYM
    } else {
        owner
    };
    if let Some(s) = get_ddl(c, ty, owner, name)? {
        return Ok(Some(s));
    }
    match obj.kind {
        ObjectKind::View => Ok(view_text(c, owner, name)?.map(|t| {
            terminate(&format!(
                "CREATE OR REPLACE VIEW {} AS\n{}",
                DbKind::Oracle.quote_ident(name),
                t.trim()
            ))
        })),
        ObjectKind::Sequence => sequence(c, owner, name),
        ObjectKind::Function
        | ObjectKind::Procedure
        | ObjectKind::Trigger
        | ObjectKind::Package
        | ObjectKind::Type => source(c, ty, owner, name),
        ObjectKind::Synonym => synonym_ddl(c, owner, name),
        _ => Ok(None),
    }
}

/// 建表语句，后面跟着单独建的索引和注释。名称都不带模式名。
fn table_ddl(c: &Conn, major: u32, owner: &str, name: &str) -> Result<Option<String>> {
    let Some(def) = table_defs(c, major, owner, Some(name))?.remove(name) else {
        return Ok(None);
    };
    let scope = Scope {
        kind: DbKind::Oracle,
        database: "",
        schema: "",
    };
    let Some(create) = get_ddl(c, "TABLE", owner, name)? else {
        // 没有权限用 DBMS_METADATA 时按数据字典拼出来。
        return Ok(design::create_table(scope, &def).ok().map(|v| {
            v.iter()
                .map(|s| terminate(s))
                .collect::<Vec<_>>()
                .join("\n")
        }));
    };
    let mut out = vec![create];
    for i in def.indexes.iter().filter(|i| !i.constraint) {
        if let Some(s) = get_ddl(c, "INDEX", owner, &i.name)? {
            out.push(s);
        }
    }
    let table = scope.name(name);
    let lit = |s: &str| text_literal(DbKind::Oracle, s, false);
    if !def.comment.is_empty() {
        out.push(format!(
            "COMMENT ON TABLE {table} IS {};",
            lit(&def.comment)
        ));
    }
    for x in def.columns.iter().filter(|x| !x.comment.is_empty()) {
        out.push(format!(
            "COMMENT ON COLUMN {table}.{} IS {};",
            DbKind::Oracle.quote_ident(&x.name),
            lit(&x.comment)
        ));
    }
    Ok(Some(out.join("\n")))
}

/// 创建过程等对象有编译错误时，每条错误一行；读不到时返回 None。
pub fn compile_errors(c: &Conn, sql: &str) -> Option<String> {
    let mut lx = Lexer::new(sql);
    let mut ty = String::new();
    while let Some((_, _, t)) = lx.next() {
        if [
            "FUNCTION",
            "PROCEDURE",
            "PACKAGE",
            "TRIGGER",
            "TYPE",
            "VIEW",
        ]
        .iter()
        .any(|k| t.is(k))
        {
            ty = t.ident()?.to_ascii_uppercase();
            break;
        }
    }
    if ty.is_empty() {
        return None;
    }
    let save = lx.i;
    if lx.next()?.2.is("BODY") {
        ty.push_str(" BODY");
    } else {
        lx.i = save;
    }
    let mut parts = Vec::new();
    loop {
        let (start, _, t) = lx.next()?;
        let name = t.ident()?;
        parts.push(if sql[start..].starts_with('"') {
            name.to_string()
        } else {
            name.to_uppercase()
        });
        if !matches!(
            lx.next(),
            Some((_, _, crate::core::sql::lexer::Tok::Punct('.')))
        ) {
            break;
        }
    }
    let name = parts.pop()?;
    let owner = match parts.pop() {
        Some(o) => o,
        None => super::current_schema(c).ok()?,
    };
    let rows = c
        .query(
            "SELECT line, position, text FROM all_errors WHERE owner = :1 AND name = :2 AND type = :3 \
             AND attribute = 'ERROR' ORDER BY sequence",
            &[&owner, &name, &ty],
        )
        .ok()?;
    let lines: Vec<String> = rows
        .iter()
        .map(|r| format!("{}:{} {}", text(r, 0), text(r, 1), text(r, 2).trim()))
        .collect();
    (!lines.is_empty()).then(|| format!("ORA-24344: {ty} {owner}.{name}\n{}", lines.join("\n")))
}

pub fn lint_info(c: &Conn, version: String, schema: String) -> Result<LintInfo> {
    const RELATIONS: &str = "SELECT owner, object_name FROM all_objects \
         WHERE object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW', 'SYNONYM')";
    let limit = MAX_LINT_RELATIONS + 1;
    let pairs = |rows: Vec<Row>| -> Vec<(String, String)> {
        rows.iter().map(|r| (text(r, 0), text(r, 1))).collect()
    };
    let mut relations = pairs(c.query(&format!("{RELATIONS} AND ROWNUM <= {limit}"), &[])?);
    let all_scopes = relations.len() < limit;
    let mut scopes = Vec::new();
    if all_scopes {
        scopes = schemas(c)?;
        scopes.push("PUBLIC".into());
    } else {
        relations = pairs(c.query(
            &format!("{RELATIONS} AND owner IN (:1, 'PUBLIC') AND ROWNUM <= {limit}"),
            &[&schema],
        )?);
    }
    Ok(LintInfo {
        version,
        case_sensitive: true,
        search: vec![schema, "PUBLIC".into()],
        scopes,
        all_scopes,
        relations,
    })
}

const TYPES: [&str; 24] = [
    "NUMBER",
    "VARCHAR2",
    "NVARCHAR2",
    "CHAR",
    "NCHAR",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "TIMESTAMP WITH LOCAL TIME ZONE",
    "INTEGER",
    "FLOAT",
    "BINARY_FLOAT",
    "BINARY_DOUBLE",
    "CLOB",
    "NCLOB",
    "BLOB",
    "RAW",
    "INTERVAL YEAR TO MONTH",
    "INTERVAL DAY TO SECOND",
    "XMLTYPE",
    "ROWID",
    "UROWID",
    "BFILE",
    "LONG",
];

pub fn design_info(major: u32) -> DesignInfo {
    let mut types: Vec<&str> = TYPES.to_vec();
    if major >= 21 {
        types.push("JSON");
    }
    if major >= 23 {
        types.extend(["BOOLEAN", "VECTOR"]);
    }
    DesignInfo {
        sizes: TypeSize::list(
            &[
                ("varchar2", 255, None),
                ("nvarchar2", 255, None),
                ("char", 1, None),
                ("nchar", 1, None),
                ("raw", 255, None),
            ],
            &types,
        ),
        types: types.iter().map(|s| s.to_string()).collect(),
        index_kinds: vec!["BITMAP".into()],
        fk_rules: vec!["CASCADE".into(), "SET NULL".into()],
        fk_delete_only: true,
        virtual_only: true,
        ..Default::default()
    }
}

/// 读出刚刚生成的执行计划，组成树。
pub fn plan_nodes(c: &Conn) -> Result<Vec<PlanNode>> {
    const DETAILS: [&str; 9] = [
        "Bytes",
        "Time",
        "CPU Cost",
        "IO Cost",
        "Temp Space",
        "Partition Start",
        "Partition Stop",
        "Access Predicates",
        "Filter Predicates",
    ];
    let rows = c.query(
        "SELECT id, parent_id, operation, options, object_owner, object_name, object_alias, cost, cardinality, \
         bytes, time, cpu_cost, io_cost, temp_space, partition_start, partition_stop, access_predicates, \
         filter_predicates FROM plan_table WHERE statement_id = 'rain-data' ORDER BY id",
        &[],
    )?;
    let mut children: HashMap<String, Vec<(String, PlanNode)>> = HashMap::new();
    for r in &rows {
        let mut title = text(r, 2);
        for (i, prefix) in [(3, " "), (5, " ")] {
            let v = text(r, i);
            if !v.is_empty() {
                title.push_str(prefix);
                title.push_str(&v);
            }
        }
        let node = PlanNode {
            title,
            cost: text(r, 7),
            rows: text(r, 8),
            details: DETAILS
                .iter()
                .enumerate()
                .map(|(i, n)| (n.to_string(), text(r, 9 + i)))
                .filter(|(_, v)| !v.is_empty())
                .collect(),
            children: Vec::new(),
        };
        children
            .entry(text(r, 1))
            .or_default()
            .push((text(r, 0), node));
    }
    fn build(id: &str, map: &mut HashMap<String, Vec<(String, PlanNode)>>) -> Vec<PlanNode> {
        map.remove(id)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, mut n)| {
                n.children = build(&id, map);
                n
            })
            .collect()
    }
    Ok(build("", &mut children))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_option() {
        assert_eq!(
            strip_check_option("SELECT * FROM t WHERE a > 0 WITH CHECK OPTION"),
            "SELECT * FROM t WHERE a > 0"
        );
        assert_eq!(
            strip_check_option("SELECT 'WITH CHECK' FROM t"),
            "SELECT 'WITH CHECK' FROM t"
        );
    }

    #[test]
    fn types() {
        let row = |name: &str, owner: Option<&str>, rest: [Option<&str>; 5]| -> Row {
            let mut v = vec![Some(name.to_string()), owner.map(str::to_string)];
            v.extend(rest.iter().map(|s| s.map(str::to_string)));
            v
        };
        let t = |r: Row| type_text(&r, 0);
        let chars = |n, u| [Some("80"), Some(n), Some(u), None, None];
        assert_eq!(
            t(row("VARCHAR2", None, chars("20", "C"))),
            "VARCHAR2(20 CHAR)"
        );
        assert_eq!(
            t(row("VARCHAR2", None, chars("20", "B"))),
            "VARCHAR2(80 BYTE)"
        );
        assert_eq!(t(row("NVARCHAR2", None, chars("20", "C"))), "NVARCHAR2(20)");
        let n = |p, s| [Some("22"), None, None, p, s];
        assert_eq!(t(row("NUMBER", None, n(None, None))), "NUMBER");
        assert_eq!(t(row("NUMBER", None, n(None, Some("0")))), "NUMBER(*,0)");
        assert_eq!(
            t(row("NUMBER", None, n(Some("10"), Some("0")))),
            "NUMBER(10)"
        );
        assert_eq!(
            t(row("NUMBER", None, n(Some("10"), Some("-2")))),
            "NUMBER(10,-2)"
        );
        assert_eq!(
            t(row("TIMESTAMP(6)", None, n(None, Some("6")))),
            "TIMESTAMP(6)"
        );
        assert_eq!(t(row("XMLTYPE", Some("SYS"), n(None, None))), "XMLTYPE");
        assert_eq!(t(row("ADDR", Some("HR"), n(None, None))), "\"HR\".\"ADDR\"");
    }
}
