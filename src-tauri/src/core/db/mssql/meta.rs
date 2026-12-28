//! 从系统目录视图读数据库、模式、对象和表结构。查询要能在 SQL Server 2012 上执行，新版本才有的列按版本加上。
//!
//! 没有权限的对象在目录视图里不出现，不会报错。

use std::collections::HashMap;

use super::super::{
    MAX_LINT_RELATIONS, MAX_RELATIONS, ObjectKind, ValueKind, group_keys, parse_u64, terminate,
};
use super::*;
use crate::core::schema::{
    CheckDef, Collation, ColumnDef, IndexDef, IndexPart, RoutineParam, TypeSize, strip_parens,
};
use crate::core::sql::ddl::Scope;
use crate::core::sql::design;
use crate::core::sql::dml::text_literal;
use crate::core::sql::tsql_objects;

/// 注释所在的扩展属性。
const COMMENT: &str = "MS_Description";

/// 分区函数和文件组之外，各种索引的编号（sys.indexes.type）。
const CLUSTERED: u64 = 1;
const XML: u64 = 3;
const SPATIAL: u64 = 4;
const CLUSTERED_COLUMNSTORE: u64 = 5;
const COLUMNSTORE: u64 = 6;

pub(super) fn text(r: &Row, i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

pub(super) fn num(r: &Row, i: usize) -> Option<u64> {
    parse_u64(r.get(i).cloned().flatten())
}

/// bit 列。
pub(super) fn yes(r: &Row, i: usize) -> bool {
    matches!(
        r.get(i).and_then(|v| v.as_deref()),
        Some("1" | "true" | "True")
    )
}

pub(super) fn lit(s: &str) -> String {
    text_literal(K, s, false)
}

fn q(name: &str) -> String {
    K.quote_ident(name)
}

/// 某个模式里的对象（sys.objects 的别名是 o），table 不为空时只要这一个。
fn within(schema: &str, table: Option<&str>) -> String {
    let mut s = format!("o.schema_id = SCHEMA_ID({})", lit(schema));
    if let Some(t) = table {
        s.push_str(&format!(" AND o.name = {}", lit(t)));
    }
    s
}

/// 对象（minor 为 0）或列的注释。
fn comment_of(class: u32, major: &str, minor: &str) -> String {
    format!(
        "(SELECT CAST(ep.value AS nvarchar(4000)) FROM sys.extended_properties ep WHERE ep.class = {class} \
         AND ep.major_id = {major} AND ep.minor_id = {minor} AND ep.name = N'{COMMENT}')"
    )
}

fn object_kind(ty: &str) -> Option<ObjectKind> {
    Some(match ty.trim() {
        "U" => ObjectKind::Table,
        "V" => ObjectKind::View,
        "FN" | "IF" | "TF" | "FS" | "FT" => ObjectKind::Function,
        "P" | "PC" => ObjectKind::Procedure,
        "TR" | "TA" => ObjectKind::Trigger,
        "SO" => ObjectKind::Sequence,
        "SN" => ObjectKind::Synonym,
        _ => return None,
    })
}

/// 类型的完整写法。length 是字节数，-1 表示 max；schema 不为空时是自定义类型。
fn type_name(name: &str, schema: &str, length: i64, precision: u64, scale: u64) -> String {
    if !schema.is_empty() {
        return K.qualified("", schema, name);
    }
    let sized = |n: i64| {
        if length < 0 {
            format!("{name}(max)")
        } else {
            format!("{name}({n})")
        }
    };
    match name {
        "char" | "varchar" | "binary" | "varbinary" => sized(length),
        "nchar" | "nvarchar" => sized(length / 2),
        "decimal" | "numeric" => format!("{name}({precision},{scale})"),
        "time" | "datetime2" | "datetimeoffset" => format!("{name}({scale})"),
        "float" if precision != 53 => format!("float({precision})"),
        // timestamp 是旧名称，和日期时间没有关系。
        "timestamp" => "rowversion".into(),
        // 8 字节的头，每个分量 4 字节。
        "vector" => format!("vector({})", (length - 8).max(0) / 4),
        _ => name.to_string(),
    }
}

/// 去掉数据库给默认值加的括号：`((0))` → `0`。
fn bare(s: &str) -> String {
    let mut s = s.trim();
    loop {
        let t = strip_parens(s);
        if t.len() == s.len() {
            return s.to_string();
        }
        s = t;
    }
}

/// 外键动作；NO_ACTION 是默认的，记为空。
fn rule(s: &str) -> String {
    match s {
        "NO_ACTION" => String::new(),
        s => s.replace('_', " "),
    }
}

struct Col {
    table: String,
    def: ColumnDef,
    /// 值由数据库写入：rowversion、时态表的起止时间。
    system: bool,
    bit: bool,
}

struct Idx {
    table: String,
    primary: bool,
    clustered: bool,
    def: IndexDef,
}

impl MssqlSession {
    pub(super) async fn database_names(&mut self) -> DbResult<Vec<String>> {
        let rows = self
            .rows("SELECT name FROM sys.databases WHERE HAS_DBACCESS(name) = 1 ORDER BY name")
            .await?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    /// 不含固定数据库角色的模式和系统模式，dbo 排在最前面。
    pub(super) async fn schema_names(&mut self) -> DbResult<Vec<String>> {
        let rows = self
            .rows(
                "SELECT name FROM sys.schemas WHERE schema_id < 16384 \
                 AND name NOT IN (N'guest', N'sys', N'INFORMATION_SCHEMA') \
                 ORDER BY CASE WHEN name = N'dbo' THEN 0 ELSE 1 END, name",
            )
            .await?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    pub(super) async fn load_objects(&mut self, schema: &str) -> DbResult<Vec<DbObject>> {
        let rows = self
            .rows(&format!(
                "SELECT o.name, o.type, {}, OBJECT_NAME(o.parent_object_id), t.is_disabled, s.base_object_name \
                 FROM sys.objects o LEFT JOIN sys.triggers t ON t.object_id = o.object_id \
                 LEFT JOIN sys.synonyms s ON s.object_id = o.object_id \
                 WHERE {} AND o.is_ms_shipped = 0 \
                 AND o.type IN ('U', 'V', 'FN', 'IF', 'TF', 'FS', 'FT', 'P', 'PC', 'TR', 'TA', 'SO', 'SN') \
                 ORDER BY o.name",
                comment_of(1, "o.object_id", "0"),
                within(schema, None)
            ))
            .await?;
        let mut out: Vec<DbObject> = rows
            .iter()
            .filter_map(|r| {
                let kind = object_kind(&text(r, 1))?;
                let mut o = DbObject::new(text(r, 0), kind, text(r, 2));
                match kind {
                    ObjectKind::Trigger => {
                        o.table = text(r, 3);
                        o.disabled = yes(r, 4);
                    }
                    ObjectKind::Synonym => o.table = text(r, 5),
                    _ => {}
                }
                Some(o)
            })
            .collect();
        let types = self
            .rows(&format!(
                "SELECT t.name, {} FROM sys.types t WHERE t.is_user_defined = 1 AND t.schema_id = SCHEMA_ID({}) \
                 ORDER BY t.name",
                comment_of(6, "t.user_type_id", "0"),
                lit(schema)
            ))
            .await?;
        out.extend(
            types
                .iter()
                .map(|r| DbObject::new(text(r, 0), ObjectKind::Type, text(r, 1))),
        );
        Ok(out)
    }

    pub(super) async fn load_relations(&mut self) -> DbResult<Vec<Relation>> {
        let database = self.client.database().to_string();
        let rows = self
            .rows(&format!(
                "SELECT TOP ({MAX_RELATIONS}) SCHEMA_NAME(o.schema_id), o.name, o.type FROM sys.objects o \
                 WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 ORDER BY 1, 2"
            ))
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(Relation {
                    database: database.clone(),
                    schema: text(r, 0),
                    name: text(r, 1),
                    kind: object_kind(&text(r, 2))?,
                })
            })
            .collect())
    }

    pub(super) async fn load_stats(
        &mut self,
        schema: &str,
        table: Option<&str>,
    ) -> DbResult<Vec<TableStat>> {
        // LOB 的分配单元挂在分区上，其他的挂在 hobt 上；行数不能和分配单元一起连接，会重复计算。
        let rows = self
            .rows(&format!(
                "SELECT o.name, o.type, CONVERT(varchar(19), o.create_date, 120), \
                 CONVERT(varchar(19), o.modify_date, 120), \
                 (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id < 2), \
                 s.data_pages * 8192, s.index_pages * 8192, \
                 TRY_CAST(ic.last_value AS bigint) + TRY_CAST(ic.increment_value AS bigint), \
                 USER_NAME(OBJECTPROPERTY(o.object_id, 'OwnerId')), {} \
                 FROM sys.objects o \
                 LEFT JOIN (SELECT p.object_id, SUM(CASE WHEN p.index_id < 2 THEN a.total_pages ELSE 0 END) AS data_pages, \
                 SUM(CASE WHEN p.index_id < 2 THEN 0 ELSE a.total_pages END) AS index_pages FROM sys.partitions p \
                 JOIN sys.allocation_units a ON a.container_id = CASE WHEN a.type = 2 THEN p.partition_id ELSE p.hobt_id END \
                 GROUP BY p.object_id) s ON s.object_id = o.object_id \
                 LEFT JOIN sys.identity_columns ic ON ic.object_id = o.object_id \
                 WHERE {} AND o.type IN ('U', 'V') AND o.is_ms_shipped = 0 ORDER BY o.name",
                comment_of(1, "o.object_id", "0"),
                within(schema, table)
            ))
            .await?;
        Ok(rows
            .iter()
            .map(|r| TableStat {
                name: text(r, 0),
                kind: object_kind(&text(r, 1)),
                created: text(r, 2),
                updated: text(r, 3),
                rows: num(r, 4),
                data_size: num(r, 5),
                index_size: num(r, 6),
                auto_increment: num(r, 7),
                owner: text(r, 8),
                comment: text(r, 9),
                ..Default::default()
            })
            .collect())
    }

    pub(super) async fn load_info(
        &mut self,
        database: &str,
        schema: &str,
    ) -> DbResult<DatabaseInfo> {
        let rows = self
            .rows(&format!(
                "SELECT d.collation_name, CAST(COLLATIONPROPERTY(d.collation_name, 'CodePage') AS int), \
                 SUSER_SNAME(d.owner_sid), (SELECT SUM(CAST(f.size AS bigint)) * 8192 FROM sys.database_files f), {} \
                 FROM sys.databases d WHERE d.name = {}",
                comment_of(0, "0", "0"),
                if database.is_empty() {
                    "DB_NAME()".into()
                } else {
                    lit(database)
                }
            ))
            .await?;
        let r = rows.first().cloned().unwrap_or_default();
        let mut info = DatabaseInfo {
            collation: text(&r, 0),
            charset: match num(&r, 1) {
                Some(65001) => "UTF-8".into(),
                Some(0) | None => String::new(),
                Some(n) => format!("CP{n}"),
            },
            owner: text(&r, 2),
            size: num(&r, 3),
            comment: text(&r, 4),
            ..Default::default()
        };
        if !schema.is_empty() {
            let rows = self
                .rows(&format!(
                    "SELECT USER_NAME(s.principal_id), {}, (SELECT SUM(a.total_pages) * 8192 FROM sys.objects o \
                     JOIN sys.partitions p ON p.object_id = o.object_id \
                     JOIN sys.allocation_units a ON a.container_id = CASE WHEN a.type = 2 THEN p.partition_id ELSE p.hobt_id END \
                     WHERE o.schema_id = s.schema_id) FROM sys.schemas s WHERE s.name = {}",
                    comment_of(3, "s.schema_id", "0"),
                    lit(schema)
                ))
                .await?;
            let r = rows.first().cloned().unwrap_or_default();
            info.owner = text(&r, 0);
            info.comment = text(&r, 1);
            info.size = Some(num(&r, 2).unwrap_or(0));
        }
        Ok(info)
    }

    /// 列，filter 限定 sys.objects（别名 o）。
    async fn load_columns(&mut self, filter: &str) -> DbResult<Vec<Col>> {
        // 时态表是 2016 起才有的。
        let period = if self.server.major >= 13 {
            "c.generated_always_type"
        } else {
            "0"
        };
        let rows = self
            .rows(&format!(
                "SELECT o.name, c.name, t.name, CASE WHEN t.is_user_defined = 1 THEN SCHEMA_NAME(t.schema_id) END, \
                 CAST(c.max_length AS int), CAST(c.precision AS int), CAST(c.scale AS int), c.is_nullable, c.is_identity, \
                 CAST(ic.seed_value AS nvarchar(40)), CAST(ic.increment_value AS nvarchar(40)), d.definition, \
                 cc.definition, cc.is_persisted, \
                 CASE WHEN c.collation_name <> CAST(DATABASEPROPERTYEX(DB_NAME(), 'Collation') AS sysname) \
                 THEN c.collation_name END, {}, CAST({period} AS int), \
                 CASE WHEN x.xml_collection_id > 0 THEN SCHEMA_NAME(x.schema_id) END, x.name, c.is_xml_document \
                 FROM sys.objects o JOIN sys.columns c ON c.object_id = o.object_id \
                 JOIN sys.types t ON t.user_type_id = c.user_type_id \
                 LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
                 LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id \
                 LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
                 LEFT JOIN sys.xml_schema_collections x ON x.xml_collection_id = c.xml_collection_id \
                 AND c.xml_collection_id > 0 \
                 WHERE {filter} ORDER BY o.name, c.column_id",
                comment_of(1, "c.object_id", "c.column_id")
            ))
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let base = text(r, 2);
                let mut data_type = type_name(
                    &base,
                    &text(r, 3),
                    text(r, 4).parse().unwrap_or(0),
                    num(r, 5).unwrap_or(0),
                    num(r, 6).unwrap_or(0),
                );
                if !text(r, 17).is_empty() {
                    data_type = format!(
                        "xml({}{})",
                        if yes(r, 19) { "DOCUMENT " } else { "" },
                        K.qualified("", &text(r, 17), &text(r, 18))
                    );
                }
                let identity = yes(r, 8);
                let seed = format!("{}, {}", text(r, 9), text(r, 10));
                let name = text(r, 1);
                Col {
                    table: text(r, 0),
                    system: base == "timestamp" || num(r, 16).is_some_and(|n| n > 0),
                    bit: base == "bit",
                    def: ColumnDef {
                        orig: name.clone(),
                        name,
                        data_type,
                        not_null: !yes(r, 7),
                        default: bare(&text(r, 11)),
                        auto_increment: identity,
                        identity: if identity && seed != "1, 1" {
                            seed
                        } else {
                            String::new()
                        },
                        generated: strip_parens(&text(r, 12)).to_string(),
                        stored: yes(r, 13),
                        collation: text(r, 14),
                        comment: text(r, 15),
                        ..Default::default()
                    },
                }
            })
            .collect())
    }

    /// 索引（含主键和唯一约束的），filter 限定 sys.objects（别名 o）。
    async fn load_indexes(&mut self, filter: &str) -> DbResult<Vec<Idx>> {
        let rows = self
            .rows(&format!(
                "SELECT o.name, i.name, CAST(i.type AS int), i.is_unique, i.is_primary_key, i.is_unique_constraint, \
                 i.filter_definition, CAST(i.fill_factor AS int), i.is_padded, i.ignore_dup_key, \
                 (SELECT MAX(p.data_compression_desc) FROM sys.partitions p WHERE p.object_id = i.object_id \
                 AND p.index_id = i.index_id), \
                 CASE WHEN ds.is_default = 0 THEN ds.name END, ds.type, c.name, CAST(k.key_ordinal AS int), \
                 k.is_descending_key, k.is_included_column, CAST(k.partition_ordinal AS int), \
                 SCHEMA_NAME(o.schema_id), i.object_id, i.index_id \
                 FROM sys.objects o JOIN sys.indexes i ON i.object_id = o.object_id \
                 LEFT JOIN sys.data_spaces ds ON ds.data_space_id = i.data_space_id \
                 JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id \
                 JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
                 WHERE {filter} AND i.type > 0 AND i.is_hypothetical = 0 \
                 ORDER BY o.name, i.index_id, k.key_ordinal, k.index_column_id"
            ))
            .await?;
        let mut groups: Vec<Vec<&Row>> = Vec::new();
        for r in &rows {
            match groups.last_mut() {
                Some(g) if g[0][19] == r[19] && g[0][20] == r[20] => g.push(r),
                _ => groups.push(vec![r]),
            }
        }
        let special = rows
            .iter()
            .any(|r| matches!(num(r, 2), Some(XML | SPATIAL)));
        let special = if special {
            self.special_indexes(filter).await?
        } else {
            HashMap::new()
        };
        Ok(groups
            .iter()
            .map(|g| {
                let tail = special.get(&(text(g[0], 19), text(g[0], 20)));
                index(g, tail.map_or("", String::as_str))
            })
            .collect())
    }

    /// XML 和空间索引写在列后面的部分，按（对象，索引）查。主 XML 索引记为 `PRIMARY`。
    async fn special_indexes(
        &mut self,
        filter: &str,
    ) -> DbResult<HashMap<(String, String), String>> {
        let mut out = HashMap::new();
        for r in self
            .rows(&format!(
                "SELECT i.object_id, i.index_id, i.secondary_type_desc, p.name FROM sys.objects o \
                 JOIN sys.xml_indexes i ON i.object_id = o.object_id \
                 LEFT JOIN sys.xml_indexes p ON p.object_id = i.object_id AND p.index_id = i.using_xml_index_id \
                 WHERE {filter}"
            ))
            .await?
        {
            let tail = if text(&r, 2).is_empty() {
                "PRIMARY".into()
            } else {
                format!("USING XML INDEX {} FOR {}", q(&text(&r, 3)), text(&r, 2))
            };
            out.insert((text(&r, 0), text(&r, 1)), tail);
        }
        for r in self
            .rows(&format!(
                "SELECT t.object_id, t.index_id, t.tessellation_scheme, \
                 CONVERT(varchar(40), t.bounding_box_xmin, 2), CONVERT(varchar(40), t.bounding_box_ymin, 2), \
                 CONVERT(varchar(40), t.bounding_box_xmax, 2), CONVERT(varchar(40), t.bounding_box_ymax, 2), \
                 t.cells_per_object, t.level_1_grid_desc, t.level_2_grid_desc, t.level_3_grid_desc, t.level_4_grid_desc \
                 FROM sys.objects o JOIN sys.spatial_index_tessellations t ON t.object_id = o.object_id WHERE {filter}"
            ))
            .await?
        {
            let mut with = Vec::new();
            if !text(&r, 3).is_empty() {
                let edges: Vec<String> = (3..7).map(|i| text(&r, i)).collect();
                with.push(format!("BOUNDING_BOX = ({})", edges.join(", ")));
            }
            if !text(&r, 8).is_empty() {
                let grids: Vec<String> = (8..12)
                    .map(|i| format!("LEVEL_{} = {}", i - 7, text(&r, i)))
                    .collect();
                with.push(format!("GRIDS = ({})", grids.join(", ")));
            }
            if !text(&r, 7).is_empty() {
                with.push(format!("CELLS_PER_OBJECT = {}", text(&r, 7)));
            }
            let mut tail = format!("USING {}", text(&r, 2));
            if !with.is_empty() {
                tail.push_str(&format!(" WITH ({})", with.join(", ")));
            }
            out.insert((text(&r, 0), text(&r, 1)), tail);
        }
        Ok(out)
    }

    async fn foreign_keys_of(&mut self, filter: &str) -> DbResult<Vec<(String, ForeignKeyDef)>> {
        let rows = self
            .rows(&format!(
                "SELECT o.name, f.name, CASE WHEN r.schema_id <> o.schema_id THEN SCHEMA_NAME(r.schema_id) END, r.name, \
                 f.update_referential_action_desc, f.delete_referential_action_desc, pc.name, rc.name \
                 FROM sys.objects o JOIN sys.foreign_keys f ON f.parent_object_id = o.object_id \
                 JOIN sys.objects r ON r.object_id = f.referenced_object_id \
                 JOIN sys.foreign_key_columns k ON k.constraint_object_id = f.object_id \
                 JOIN sys.columns pc ON pc.object_id = k.parent_object_id AND pc.column_id = k.parent_column_id \
                 JOIN sys.columns rc ON rc.object_id = k.referenced_object_id AND rc.column_id = k.referenced_column_id \
                 WHERE {filter} ORDER BY o.name, f.name, k.constraint_column_id"
            ))
            .await?;
        let mut out: Vec<(String, ForeignKeyDef)> = Vec::new();
        for r in &rows {
            let (table, name) = (text(r, 0), text(r, 1));
            if !out
                .last()
                .is_some_and(|(t, f)| *t == table && f.name == name)
            {
                out.push((
                    table,
                    ForeignKeyDef {
                        name,
                        ref_schema: text(r, 2),
                        ref_table: text(r, 3),
                        on_update: rule(&text(r, 4)),
                        on_delete: rule(&text(r, 5)),
                        ..Default::default()
                    },
                ));
            }
            if let Some((_, f)) = out.last_mut() {
                f.columns.push(text(r, 6));
                f.ref_columns.push(text(r, 7));
            }
        }
        Ok(out)
    }

    async fn checks_of(&mut self, filter: &str) -> DbResult<Vec<(String, CheckDef)>> {
        let rows = self
            .rows(&format!(
                "SELECT o.name, c.name, c.definition FROM sys.objects o \
                 JOIN sys.check_constraints c ON c.parent_object_id = o.object_id WHERE {filter} ORDER BY o.name, c.name"
            ))
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    text(r, 0),
                    CheckDef {
                        name: text(r, 1),
                        expr: strip_parens(&text(r, 2)).to_string(),
                    },
                )
            })
            .collect())
    }

    pub(super) async fn column_infos(
        &mut self,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let filter = within(schema, Some(table));
        let pk: Vec<String> = self
            .load_indexes(&filter)
            .await?
            .into_iter()
            .filter(|i| i.primary)
            .flat_map(|i| i.def.columns)
            .map(|p| p.column)
            .collect();
        Ok(self
            .load_columns(&filter)
            .await?
            .into_iter()
            .map(|c| {
                let d = c.def;
                ColumnInfo {
                    nullable: !d.not_null,
                    default: Some(d.default).filter(|s| !s.is_empty()),
                    primary_key: pk.contains(&d.name),
                    auto_increment: d.auto_increment,
                    generated: c.system || !d.generated.is_empty(),
                    comment: d.comment,
                    value_kind: if c.bit {
                        ValueKind::Bool
                    } else {
                        ValueKind::Plain
                    },
                    options: if c.bit {
                        vec!["1".into(), "0".into()]
                    } else {
                        Vec::new()
                    },
                    type_name: d.data_type,
                    name: d.name,
                }
            })
            .collect())
    }

    /// 唯一索引和唯一约束，不含主键、停用的和带条件的。
    pub(super) async fn load_unique_keys(
        &mut self,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let rows = self
            .rows(&format!(
                "SELECT i.name, c.name FROM sys.objects o JOIN sys.indexes i ON i.object_id = o.object_id \
                 JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id AND k.key_ordinal > 0 \
                 JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
                 WHERE {} AND i.is_unique = 1 AND i.is_primary_key = 0 AND i.has_filter = 0 AND i.is_disabled = 0 \
                 AND i.is_hypothetical = 0 ORDER BY i.index_id, k.key_ordinal",
                within(schema, Some(table))
            ))
            .await?;
        Ok(group_keys(rows.iter().map(|r| (text(r, 0), text(r, 1)))))
    }

    pub(super) async fn load_foreign_keys(
        &mut self,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        Ok(self
            .foreign_keys_of(&within(schema, Some(table)))
            .await?
            .into_iter()
            .map(|(_, f)| f)
            .collect())
    }

    /// 表结构，按表名。
    pub(super) async fn load_tables(
        &mut self,
        schema: &str,
        table: Option<&str>,
    ) -> DbResult<HashMap<String, TableDef>> {
        let filter = format!(
            "{} AND o.type = 'U' AND o.is_ms_shipped = 0",
            within(schema, table)
        );
        // 堆和聚集索引所在的位置就是表的位置；分区表写成 `分区方案(列)`。
        let rows = self
            .rows(&format!(
                "SELECT o.name, {}, CASE WHEN ds.is_default = 0 THEN ds.name END, ds.type, \
                 (SELECT c.name FROM sys.index_columns k JOIN sys.columns c ON c.object_id = k.object_id \
                 AND c.column_id = k.column_id WHERE k.object_id = i.object_id AND k.index_id = i.index_id \
                 AND k.partition_ordinal = 1), \
                 (SELECT MAX(p.data_compression_desc) FROM sys.partitions p WHERE p.object_id = i.object_id \
                 AND p.index_id = i.index_id) \
                 FROM sys.objects o LEFT JOIN sys.indexes i ON i.object_id = o.object_id AND i.index_id < 2 \
                 LEFT JOIN sys.data_spaces ds ON ds.data_space_id = i.data_space_id WHERE {filter}",
                comment_of(1, "o.object_id", "0")
            ))
            .await?;
        let mut out: HashMap<String, TableDef> = rows
            .iter()
            .map(|r| {
                let name = text(r, 0);
                let def = TableDef {
                    name: name.clone(),
                    comment: text(r, 1),
                    tablespace: space(&text(r, 2), &text(r, 3), &text(r, 4)),
                    storage: compression(&text(r, 5)).into_iter().collect(),
                    ..Default::default()
                };
                (name, def)
            })
            .collect();
        for c in self.load_columns(&filter).await? {
            if let Some(t) = out.get_mut(&c.table) {
                t.columns.push(c.def);
            }
        }
        for i in self.load_indexes(&filter).await? {
            let Some(t) = out.get_mut(&i.table) else {
                continue;
            };
            if i.primary {
                t.primary_key = i.def.columns.into_iter().map(|p| p.column).collect();
                t.primary_key_name = i.def.name;
                if !i.clustered {
                    t.primary_key_partition = "NONCLUSTERED".into();
                }
            } else {
                t.indexes.push(i.def);
            }
        }
        for (table, f) in self.foreign_keys_of(&filter).await? {
            if let Some(t) = out.get_mut(&table) {
                t.foreign_keys.push(f);
            }
        }
        for (table, c) in self.checks_of(&filter).await? {
            if let Some(t) = out.get_mut(&table) {
                t.checks.push(c);
            }
        }
        Ok(out)
    }

    async fn collations(&mut self) -> DbResult<Vec<Collation>> {
        let rows = self
            .rows("SELECT name FROM sys.fn_helpcollations() ORDER BY name")
            .await?;
        Ok(rows
            .iter()
            .map(|r| Collation {
                name: text(r, 0),
                charset: String::new(),
            })
            .collect())
    }

    pub(super) async fn load_design_info(&mut self) -> DbResult<DesignInfo> {
        let mut types: Vec<String> = TYPES.iter().map(|s| s.to_string()).collect();
        // 版本不同，json、vector 不一定有。
        let rows = self
            .rows(
                "SELECT t.name, CASE WHEN t.is_user_defined = 1 THEN SCHEMA_NAME(t.schema_id) END FROM sys.types t \
                 WHERE t.is_table_type = 0 AND (t.is_user_defined = 1 OR t.name IN (N'json', N'vector')) \
                 ORDER BY t.is_user_defined, 2, 1",
            )
            .await?;
        types.extend(rows.iter().map(|r| {
            let (name, schema) = (text(r, 0), text(r, 1));
            if schema.is_empty() {
                name
            } else {
                K.qualified("", &schema, &name)
            }
        }));
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Ok(DesignInfo {
            types,
            collations: self.collations().await?,
            index_kinds: strings(&["CLUSTERED"]),
            fk_rules: strings(&["CASCADE", "SET NULL", "SET DEFAULT", "NO ACTION"]),
            sizes: TypeSize::list(
                &[
                    ("char", 10, None),
                    ("nchar", 10, None),
                    ("varchar", 255, None),
                    ("nvarchar", 255, None),
                    ("binary", 50, None),
                    ("varbinary", 255, None),
                    ("decimal", 18, Some(2)),
                    ("numeric", 18, Some(2)),
                    ("datetime2", 7, None),
                    ("datetimeoffset", 7, None),
                    ("time", 7, None),
                    ("vector", 1536, None),
                ],
                &TYPES,
            ),
            identity_options: true,
            ..Default::default()
        })
    }

    pub(super) async fn load_database_options(&mut self) -> DbResult<DatabaseOptions> {
        let rows = self
            .rows("SELECT CAST(SERVERPROPERTY('Collation') AS nvarchar(128))")
            .await?;
        Ok(DatabaseOptions {
            collations: self.collations().await?,
            collation: rows.first().map(|r| text(r, 0)).unwrap_or_default(),
            ..Default::default()
        })
    }

    /// 视图、过程、函数、触发器创建时的原文。加密的、CLR 的和没有权限的读不到。
    async fn definition(&mut self, schema: &str, name: &str) -> DbResult<Option<String>> {
        let rows = self
            .rows(&format!(
                "SELECT m.definition FROM sys.objects o JOIN sys.sql_modules m ON m.object_id = o.object_id WHERE {}",
                within(schema, Some(name))
            ))
            .await?;
        Ok(rows
            .first()
            .map(|r| text(r, 0).replace("\r\n", "\n").trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| {
                let scope = Scope {
                    kind: K,
                    database: "",
                    schema,
                };
                tsql_objects::stored_definition(scope, name, &s)
            }))
    }

    pub(super) async fn load_view(
        &mut self,
        schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let Some(sql) = self.definition(schema, view).await? else {
            return Ok(None);
        };
        // sp_rename 之后原文里还是旧名称。
        Ok(tsql::parse_view(&sql).map(|v| ViewDef {
            name: view.to_string(),
            ..v
        }))
    }

    pub(super) async fn load_routine(
        &mut self,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        let source = if obj.kind == ObjectKind::Type {
            self.type_ddl(schema, &obj.name).await?
        } else {
            self.definition(schema, &obj.name).await?
        };
        let Some(source) = source else {
            return Ok(None);
        };
        let mut def = RoutineDef {
            source,
            ..Default::default()
        };
        if !matches!(obj.kind, ObjectKind::Function | ObjectKind::Procedure) {
            return Ok(Some(def));
        }
        // 目录里只记 CLR 参数有没有默认值，其他的看原文。
        let defaults = tsql::default_params(&def.source);
        let filter = within(schema, Some(&obj.name));
        let rows = self
            .rows(&format!(
                "SELECT p.parameter_id, p.name, t.name, CASE WHEN t.is_user_defined = 1 THEN SCHEMA_NAME(t.schema_id) END, \
                 CAST(p.max_length AS int), CAST(p.precision AS int), CAST(p.scale AS int), p.is_output \
                 FROM sys.objects o JOIN sys.parameters p ON p.object_id = o.object_id \
                 JOIN sys.types t ON t.user_type_id = p.user_type_id WHERE {filter} ORDER BY p.parameter_id"
            ))
            .await?;
        for r in &rows {
            let data_type = type_name(
                &text(r, 2),
                &text(r, 3),
                text(r, 4).parse().unwrap_or(0),
                num(r, 5).unwrap_or(0),
                num(r, 6).unwrap_or(0),
            );
            if num(r, 0) == Some(0) {
                def.returns = data_type;
                continue;
            }
            let name = text(r, 1);
            def.params.push(RoutineParam {
                mode: if yes(r, 7) { "INOUT" } else { "IN" }.into(),
                data_type,
                has_default: defaults.contains(&name.to_lowercase()),
                name,
                ..Default::default()
            });
        }
        if obj.kind == ObjectKind::Function && def.returns.is_empty() {
            def.returns = "TABLE".into();
            for c in self.load_columns(&filter).await? {
                def.params.push(RoutineParam {
                    name: c.def.name,
                    mode: "TABLE".into(),
                    data_type: c.def.data_type,
                    ..Default::default()
                });
            }
        }
        Ok(Some(def))
    }

    pub(super) async fn load_sequence(
        &mut self,
        schema: &str,
        name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        // 用过之后 current_value 是最后一次给出的值；2017 之前分不出只用过一次和没有用过。
        let used = if self.server.major >= 14 {
            "s.last_used_value IS NOT NULL"
        } else {
            "s.current_value <> s.start_value"
        };
        let v = |c: &str| format!("CAST(CAST(s.{c} AS decimal(38, 0)) AS varchar(40))");
        let rows = self
            .rows(&format!(
                "SELECT {}, {}, {}, s.is_cycling, s.is_cached, s.cache_size, \
                 CAST(CAST(s.current_value AS decimal(38, 0)) + CASE WHEN {used} THEN CAST(s.increment AS decimal(38, 0)) \
                 ELSE 0 END AS varchar(40)), t.name, CASE WHEN t.is_user_defined = 1 THEN SCHEMA_NAME(t.schema_id) END, \
                 CAST(s.precision AS int) FROM sys.sequences s JOIN sys.types t ON t.user_type_id = s.user_type_id \
                 WHERE s.schema_id = SCHEMA_ID({}) AND s.name = {}",
                v("minimum_value"),
                v("maximum_value"),
                v("increment"),
                lit(schema),
                lit(name)
            ))
            .await?;
        Ok(rows.first().map(|r| SequenceDef {
            name: name.to_string(),
            min: text(r, 0),
            max: text(r, 1),
            increment: text(r, 2),
            cycle: yes(r, 3),
            cache: if yes(r, 4) { text(r, 5) } else { "0".into() },
            last: text(r, 6),
            data_type: type_name(&text(r, 7), &text(r, 8), 0, num(r, 9).unwrap_or(0), 0),
            restartable: true,
            ..Default::default()
        }))
    }

    pub(super) async fn object_ddl(
        &mut self,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let name = obj.name.as_str();
        let full = K.qualified("", schema, name);
        match obj.kind {
            ObjectKind::Table => {
                let Some(def) = self.load_tables(schema, Some(name)).await?.remove(name) else {
                    return Ok(None);
                };
                let scope = Scope {
                    kind: K,
                    database: "",
                    schema,
                };
                Ok(design::create_table(scope, &def)
                    .ok()
                    .map(|v| v.iter().map(|s| terminate(s)).collect::<Vec<_>>().join("\n")))
            }
            ObjectKind::View
            | ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Trigger => self.definition(schema, name).await,
            ObjectKind::Sequence => Ok(self.load_sequence(schema, name).await?.map(|s| {
                let cache = match s.cache.as_str() {
                    "0" => " NO CACHE".to_string(),
                    "" => " CACHE".to_string(),
                    n => format!(" CACHE {n}"),
                };
                format!(
                    "CREATE SEQUENCE {full} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {}{}{cache};",
                    s.data_type,
                    s.last,
                    s.increment,
                    s.min,
                    s.max,
                    if s.cycle { " CYCLE" } else { "" },
                )
            })),
            ObjectKind::Synonym => {
                let rows = self
                    .rows(&format!(
                        "SELECT o.base_object_name FROM sys.synonyms o WHERE {}",
                        within(schema, Some(name))
                    ))
                    .await?;
                Ok(rows
                    .first()
                    .map(|r| format!("CREATE SYNONYM {full} FOR {};", text(r, 0))))
            }
            ObjectKind::Type => self.type_ddl(schema, name).await,
            ObjectKind::MaterializedView
            | ObjectKind::Package
            | ObjectKind::Event
            | ObjectKind::Dictionary => Ok(None),
        }
    }

    /// 别名类型和表类型；CLR 类型的定义在程序集里，读不到。
    async fn type_ddl(&mut self, schema: &str, name: &str) -> DbResult<Option<String>> {
        let full = K.qualified("", schema, name);
        let rows = self
            .rows(&format!(
                "SELECT b.name, CAST(t.max_length AS int), CAST(t.precision AS int), CAST(t.scale AS int), t.is_nullable, \
                 tt.type_table_object_id, t.is_assembly_type FROM sys.types t \
                 LEFT JOIN sys.types b ON b.user_type_id = t.system_type_id \
                 LEFT JOIN sys.table_types tt ON tt.user_type_id = t.user_type_id \
                 WHERE t.is_user_defined = 1 AND t.schema_id = SCHEMA_ID({}) AND t.name = {}",
                lit(schema),
                lit(name)
            ))
            .await?;
        let Some(r) = rows.first().filter(|r| !yes(r, 6)) else {
            return Ok(None);
        };
        let object = text(r, 5);
        if object.is_empty() {
            let base = type_name(
                &text(r, 0),
                "",
                text(r, 1).parse().unwrap_or(0),
                num(r, 2).unwrap_or(0),
                num(r, 3).unwrap_or(0),
            );
            let null = if yes(r, 4) { "" } else { " NOT NULL" };
            return Ok(Some(format!("CREATE TYPE {full} FROM {base}{null};")));
        }
        let filter = format!("o.object_id = {object}");
        let mut lines: Vec<String> = self
            .load_columns(&filter)
            .await?
            .iter()
            .map(|c| design::column_spec(K, &c.def, false))
            .collect();
        // 表类型里的约束不能有名称。
        for i in self.load_indexes(&filter).await? {
            let columns: Vec<String> = i
                .def
                .columns
                .iter()
                .map(|p| format!("{}{}", q(&p.column), if p.desc { " DESC" } else { "" }))
                .collect();
            let columns = columns.join(", ");
            lines.push(if i.primary {
                let kind = if i.clustered { "" } else { " NONCLUSTERED" };
                format!("PRIMARY KEY{kind} ({columns})")
            } else if i.def.constraint {
                let kind = if i.clustered { " CLUSTERED" } else { "" };
                format!("UNIQUE{kind} ({columns})")
            } else {
                let kind = if i.clustered { " CLUSTERED" } else { "" };
                format!("INDEX {}{kind} ({columns})", q(&i.def.name))
            });
        }
        lines.extend(
            self.checks_of(&filter)
                .await?
                .iter()
                .map(|(_, c)| format!("CHECK ({})", c.expr)),
        );
        Ok(Some(format!(
            "CREATE TYPE {full} AS TABLE (\n  {}\n);",
            lines.join(",\n  ")
        )))
    }

    pub(super) async fn load_processes(&mut self) -> DbResult<Grid> {
        let mut c = Collect::default();
        let r = self
            .run(
                "SELECT s.session_id AS [ID], s.login_name AS [Login], DB_NAME(s.database_id) AS [Database], \
                 s.host_name AS [Host], s.program_name AS [Program], ISNULL(r.status, s.status) AS [Status], \
                 r.command AS [Command], CASE WHEN r.session_id IS NULL THEN \
                 DATEDIFF(second, s.last_request_end_time, GETDATE()) ELSE r.total_elapsed_time / 1000 END AS [Seconds], \
                 r.wait_type AS [Wait], NULLIF(r.blocking_session_id, 0) AS [Blocked by], \
                 s.open_transaction_count AS [Transactions], t.text AS [SQL] \
                 FROM sys.dm_exec_sessions s LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id \
                 LEFT JOIN sys.dm_exec_connections c ON c.session_id = s.session_id AND c.parent_connection_id IS NULL \
                 OUTER APPLY sys.dm_exec_sql_text(ISNULL(r.sql_handle, c.most_recent_sql_handle)) t \
                 WHERE s.is_user_process = 1 ORDER BY s.session_id",
                &mut c,
            )
            .await;
        users::need(r, "VIEW SERVER STATE")?;
        Ok(Grid {
            columns: c.columns.into_iter().map(|c| c.name).collect(),
            rows: c
                .rows
                .iter()
                .map(|r| r.iter().map(|v| v.as_text().map(str::to_string)).collect())
                .collect(),
        })
    }

    /// 服务器配置，或性能计数器（只取合计的）。
    pub(super) async fn load_variables(&mut self, status: bool) -> DbResult<Vec<Variable>> {
        let sql = if status {
            "SELECT RTRIM(counter_name), CAST(cntr_value AS varchar(30)), N'', \
             RTRIM(SUBSTRING(object_name, CHARINDEX(':', object_name) + 1, 128)) FROM sys.dm_os_performance_counters \
             WHERE instance_name IN (N'', N'_Total') AND cntr_type <> 1073939712 ORDER BY 4, 1"
        } else if self.server.azure {
            "SELECT name, CAST(value AS nvarchar(4000)), N'', N'' FROM sys.database_scoped_configurations ORDER BY name"
        } else {
            "SELECT name, CAST(value_in_use AS nvarchar(4000)), description, N'' FROM sys.configurations ORDER BY name"
        };
        let rows = users::need(self.rows(sql).await, "VIEW SERVER STATE")?;
        Ok(rows
            .iter()
            .map(|r| Variable {
                name: text(r, 0),
                value: text(r, 1),
                description: text(r, 2),
                group: text(r, 3),
            })
            .collect())
    }

    pub(super) async fn load_lint(&mut self) -> DbResult<LintInfo> {
        let rows = self
            .rows(
                "SELECT ISNULL(SCHEMA_NAME(), N'dbo'), CAST(DATABASEPROPERTYEX(DB_NAME(), 'Collation') AS nvarchar(128))",
            )
            .await?;
        let r = rows.first().cloned().unwrap_or_default();
        let (schema, collation) = (text(&r, 0), text(&r, 1));
        let limit = MAX_LINT_RELATIONS + 1;
        let mut search = vec![schema];
        if search[0] != "dbo" {
            search.push("dbo".into());
        }
        search.push("sys".into());
        let query = |only: &str| {
            format!(
                "SELECT TOP ({limit}) SCHEMA_NAME(o.schema_id), o.name FROM sys.all_objects o \
                 WHERE o.type IN ('U', 'V', 'S', 'SN', 'IF', 'TF', 'FT'){only}"
            )
        };
        let pairs = |rows: Vec<Row>| -> Vec<(String, String)> {
            rows.iter().map(|r| (text(r, 0), text(r, 1))).collect()
        };
        let mut relations = pairs(self.rows(&query("")).await?);
        let all_scopes = relations.len() < limit;
        let mut scopes = Vec::new();
        if all_scopes {
            let rows = self.rows("SELECT name FROM sys.schemas").await?;
            scopes = rows.iter().map(|r| text(r, 0)).collect();
        } else {
            let names: Vec<String> = search.iter().map(|s| lit(s)).collect();
            let only = format!(" AND SCHEMA_NAME(o.schema_id) IN ({})", names.join(", "));
            relations = pairs(self.rows(&query(&only)).await?);
        }
        Ok(LintInfo {
            // Azure 的版本号固定是 12，按最新的检查。
            version: if self.server.major == 99 {
                format!("Azure {}", self.server.version)
            } else {
                self.server.version.clone()
            },
            case_sensitive: collation.contains("_CS_") || collation.contains("_BIN"),
            search,
            scopes,
            all_scopes,
            relations,
        })
    }
}

/// 所在的文件组（name 为空是默认的）或分区方案。
fn space(name: &str, ty: &str, column: &str) -> String {
    match (name, ty.trim()) {
        ("", _) => String::new(),
        (n, "PS") if !column.is_empty() => format!("{}({})", q(n), q(column)),
        (n, _) => q(n),
    }
}

/// 数据压缩；列存储的不用写。
fn compression(s: &str) -> Option<String> {
    matches!(s, "ROW" | "PAGE").then(|| format!("DATA_COMPRESSION = {s}"))
}

/// 一个索引的各列拼成定义，tail 是 XML 和空间索引写在列后面的部分。
fn index(g: &[&Row], tail: &str) -> Idx {
    let r = g[0];
    let ty = num(r, 2).unwrap_or(0);
    let name = text(r, 1);
    let on = K.qualified("", &text(r, 18), &text(r, 0));
    let unique = yes(r, 3);
    let included: Vec<String> = g
        .iter()
        .filter(|r| yes(r, 16))
        .map(|r| q(&text(r, 13)))
        .collect();
    let columns: Vec<IndexPart> = g
        .iter()
        // 分区列不在键里时 key_ordinal 是 0；列存储、XML、空间索引的列没有顺序。
        .filter(|r| {
            num(r, 14).is_some_and(|n| n > 0) || (ty > 2 && ty != COLUMNSTORE && !yes(r, 16))
        })
        .map(|r| IndexPart {
            column: text(r, 13),
            desc: yes(r, 15),
            ..Default::default()
        })
        .collect();
    let keys: Vec<String> = columns
        .iter()
        .map(|p| format!("{}{}", q(&p.column), if p.desc { " DESC" } else { "" }))
        .collect();
    let keys = keys.join(", ");
    let filter = match text(r, 6) {
        f if f.is_empty() => String::new(),
        f => format!(" WHERE {f}"),
    };
    let mut with = Vec::new();
    if let Some(n) = num(r, 7).filter(|n| !matches!(n, 0 | 100)) {
        with.push(format!("FILLFACTOR = {n}"));
    }
    if yes(r, 8) {
        with.push("PAD_INDEX = ON".into());
    }
    if yes(r, 9) {
        with.push("IGNORE_DUP_KEY = ON".into());
    }
    with.extend(compression(&text(r, 10)));
    let with = if with.is_empty() {
        String::new()
    } else {
        format!(" WITH ({})", with.join(", "))
    };
    let partition = g.iter().find(|r| num(r, 17) == Some(1));
    let place = match space(
        &text(r, 11),
        &text(r, 12),
        &partition.map(|r| text(r, 13)).unwrap_or_default(),
    ) {
        s if s.is_empty() => s,
        s => format!(" ON {s}"),
    };
    let qname = q(&name);
    let (kind, sql) = match ty {
        CLUSTERED_COLUMNSTORE => (
            "COLUMNSTORE",
            format!("CREATE CLUSTERED COLUMNSTORE INDEX {qname} ON {on}{place}"),
        ),
        COLUMNSTORE => (
            "COLUMNSTORE",
            format!(
                "CREATE NONCLUSTERED COLUMNSTORE INDEX {qname} ON {on} ({}){filter}{place}",
                included.join(", ")
            ),
        ),
        XML if tail == "PRIMARY" => (
            "XML",
            format!("CREATE PRIMARY XML INDEX {qname} ON {on} ({keys})"),
        ),
        XML => (
            "XML",
            format!("CREATE XML INDEX {qname} ON {on} ({keys}) {tail}"),
        ),
        SPATIAL => (
            "SPATIAL",
            format!("CREATE SPATIAL INDEX {qname} ON {on} ({keys}) {tail}"),
        ),
        _ => {
            let include = if included.is_empty() {
                String::new()
            } else {
                format!(" INCLUDE ({})", included.join(", "))
            };
            (
                if ty == CLUSTERED { "CLUSTERED" } else { "" },
                format!(
                    "CREATE {}{}INDEX {qname} ON {on} ({keys}){include}{filter}{with}{place}",
                    if unique { "UNIQUE " } else { "" },
                    if ty == CLUSTERED { "CLUSTERED " } else { "" },
                ),
            )
        }
    };
    let columns = if ty == COLUMNSTORE {
        g.iter()
            .map(|r| IndexPart {
                column: text(r, 13),
                ..Default::default()
            })
            .collect()
    } else {
        columns
    };
    let constraint = yes(r, 5);
    Idx {
        table: text(r, 0),
        primary: yes(r, 4),
        clustered: ty == CLUSTERED,
        def: IndexDef {
            name,
            columns,
            unique,
            kind: kind.into(),
            constraint,
            // 约束写在建表语句里，不用索引的定义。
            sql: if constraint { String::new() } else { sql },
            ..Default::default()
        },
    }
}

const TYPES: [&str; 33] = [
    "int",
    "bigint",
    "smallint",
    "tinyint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "float",
    "real",
    "char",
    "varchar",
    "varchar(max)",
    "nchar",
    "nvarchar",
    "nvarchar(max)",
    "text",
    "ntext",
    "date",
    "time",
    "datetime",
    "datetime2",
    "smalldatetime",
    "datetimeoffset",
    "binary",
    "varbinary",
    "varbinary(max)",
    "uniqueidentifier",
    "rowversion",
    "xml",
    "sql_variant",
    "hierarchyid",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        assert_eq!(type_name("nvarchar", "", 40, 0, 0), "nvarchar(20)");
        assert_eq!(type_name("varbinary", "", -1, 0, 0), "varbinary(max)");
        assert_eq!(type_name("decimal", "", 9, 18, 2), "decimal(18,2)");
        assert_eq!(type_name("datetime2", "", 8, 27, 7), "datetime2(7)");
        assert_eq!(type_name("float", "", 8, 53, 0), "float");
        assert_eq!(type_name("timestamp", "", 8, 0, 0), "rowversion");
        assert_eq!(type_name("vector", "", 20, 0, 0), "vector(3)");
        assert_eq!(type_name("phone", "dbo", 40, 0, 0), "[dbo].[phone]");
    }

    #[test]
    fn defaults() {
        assert_eq!(bare("((0))"), "0");
        assert_eq!(bare("(getdate())"), "getdate()");
        assert_eq!(bare("((1)+(2))"), "(1)+(2)");
        assert_eq!(bare("(N'(a)')"), "N'(a)'");
        assert_eq!(bare(""), "");
    }

    fn row(values: [&str; 21]) -> Row {
        values
            .iter()
            .map(|v| (!v.is_empty()).then(|| v.to_string()))
            .collect()
    }

    #[test]
    fn indexes() {
        let key = row([
            "t",
            "ix",
            "2",
            "1",
            "0",
            "0",
            "([a]>(1))",
            "80",
            "0",
            "0",
            "PAGE",
            "",
            "FG",
            "a",
            "1",
            "1",
            "0",
            "0",
            "dbo",
            "5",
            "2",
        ]);
        let mut inc = key.clone();
        inc[13] = Some("b".into());
        inc[14] = Some("0".into());
        inc[15] = Some("0".into());
        inc[16] = Some("1".into());
        let i = index(&[&key, &inc], "");
        assert_eq!(
            i.def.sql,
            "CREATE UNIQUE INDEX [ix] ON [dbo].[t] ([a] DESC) INCLUDE ([b]) WHERE ([a]>(1)) \
             WITH (FILLFACTOR = 80, DATA_COMPRESSION = PAGE)"
        );
        assert_eq!(i.def.columns.len(), 1);
        assert!(i.def.unique && i.def.kind.is_empty() && !i.clustered);

        let mut store = inc.clone();
        store[2] = Some("6".into());
        store[3] = Some("0".into());
        store[6] = None;
        let i = index(&[&store], "");
        assert_eq!(
            i.def.sql,
            "CREATE NONCLUSTERED COLUMNSTORE INDEX [ix] ON [dbo].[t] ([b])"
        );
        assert_eq!(
            (i.def.kind.as_str(), i.def.columns.len()),
            ("COLUMNSTORE", 1)
        );
    }

    #[test]
    fn spaces() {
        assert_eq!(space("", "FG", ""), "");
        assert_eq!(space("ARCHIVE", "FG", ""), "[ARCHIVE]");
        assert_eq!(space("ps", "PS", "day"), "[ps]([day])");
    }
}
