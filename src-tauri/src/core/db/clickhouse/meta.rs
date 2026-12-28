//! 从 system 库读取数据库、表、列、视图和服务器信息。

use super::tsv::inner_type;
use super::{ChSession, K, Row, SYSTEM_DATABASES};
use crate::core::db::{
    ColumnInfo, DatabaseInfo, DbObject, DbResult, EditInfo, Grid, LintInfo, MAX_LINT_RELATIONS,
    MAX_RELATIONS, ObjRef, ObjectKind, Relation, TableStat, ValueKind, Variable, parse_u64,
    query_grid, query_variables,
};
use crate::core::schema::{ColumnDef, DesignInfo, TableDef, ViewDef};
use crate::core::sql::clickhouse as ddl;

pub use ddl::lit;

/// 表设计器里列出的常用类型。
const TYPES: &[&str] = &[
    "String",
    "FixedString(16)",
    "Bool",
    "Int8",
    "Int16",
    "Int32",
    "Int64",
    "Int128",
    "Int256",
    "UInt8",
    "UInt16",
    "UInt32",
    "UInt64",
    "UInt128",
    "UInt256",
    "Float32",
    "Float64",
    "Decimal(18, 2)",
    "Decimal(38, 10)",
    "Decimal(76, 10)",
    "Date",
    "Date32",
    "DateTime",
    "DateTime64(3)",
    "UUID",
    "IPv4",
    "IPv6",
    "Enum8('a' = 1)",
    "Enum16('a' = 1)",
    "LowCardinality(String)",
    "Nullable(String)",
    "Array(String)",
    "Map(String, String)",
    "Tuple(String, String)",
    "JSON",
];

/// 跳数索引的类型。
const INDEX_KINDS: &[&str] = &[
    "minmax",
    "set(100)",
    "bloom_filter(0.01)",
    "ngrambf_v1(4, 1024, 3, 0)",
    "tokenbf_v1(1024, 3, 0)",
];

fn text(r: &Row, i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

/// 表引擎对应的对象种类。
fn kind(engine: &str) -> ObjectKind {
    match engine {
        "View" | "LiveView" => ObjectKind::View,
        "MaterializedView" | "WindowView" => ObjectKind::MaterializedView,
        "Dictionary" => ObjectKind::Dictionary,
        _ => ObjectKind::Table,
    }
}

/// 物化视图没有指定目标表时，数据放在自动建的 `.inner…` 表里，不单独列出。
const VISIBLE: &str = "NOT is_temporary AND NOT startsWith(name, '.inner')";

/// Enum8('a' = 1, 'b' = 2) 的各个名称。
fn enum_names(ty: &str) -> Vec<String> {
    let t = inner_type(ty);
    let body = ["Enum8(", "Enum16(", "Enum("]
        .iter()
        .find_map(|p| t.strip_prefix(p)?.strip_suffix(')'));
    let mut out = Vec::new();
    let mut it = body.unwrap_or_default().chars();
    while let Some(c) = it.next() {
        if c != '\'' {
            continue;
        }
        let mut name = String::new();
        while let Some(c) = it.next() {
            match c {
                '\\' => name.extend(it.next()),
                '\'' => break,
                c => name.push(c),
            }
        }
        out.push(name);
    }
    out
}

fn nullable(ty: &str) -> bool {
    ty.strip_prefix("LowCardinality(")
        .unwrap_or(ty)
        .starts_with("Nullable(")
}

/// 能不能和文本写法比较相等。
fn comparable(ty: &str) -> bool {
    ![
        "AggregateFunction(",
        "JSON",
        "Object(",
        "Dynamic",
        "Variant(",
    ]
    .iter()
    .any(|t| ty.contains(t))
}

impl ChSession {
    /// 系统库排在最后。
    pub(super) async fn load_databases(&mut self) -> DbResult<Vec<String>> {
        let rows = self
            .rows("SELECT name FROM system.databases ORDER BY name")
            .await?;
        let names = rows.iter().map(|r| text(r, 0));
        let (system, mut out): (Vec<String>, Vec<String>) =
            names.partition(|n| SYSTEM_DATABASES.contains(&n.as_str()));
        out.extend(system);
        Ok(out)
    }

    pub(super) async fn load_objects(&mut self, database: &str) -> DbResult<Vec<DbObject>> {
        let sql = format!(
            "SELECT name, engine, comment FROM system.tables WHERE database = {} AND {VISIBLE} ORDER BY name",
            lit(database)
        );
        let rows = self.rows(&sql).await?;
        let object = |r: &Row| DbObject::new(text(r, 0), kind(&text(r, 1)), text(r, 2));
        Ok(rows.iter().map(object).collect())
    }

    pub(super) async fn load_relations(&mut self) -> DbResult<Vec<Relation>> {
        let sql = format!(
            "SELECT database, name, engine FROM system.tables WHERE {VISIBLE} \
             AND lower(database) != 'information_schema' ORDER BY name, database LIMIT {MAX_RELATIONS}"
        );
        let rows = self.rows(&sql).await?;
        Ok(rows
            .iter()
            .map(|r| Relation {
                database: text(r, 0),
                schema: String::new(),
                name: text(r, 1),
                kind: kind(&text(r, 2)),
            })
            .collect())
    }

    pub(super) async fn load_stats(
        &mut self,
        database: &str,
        table: Option<&str>,
    ) -> DbResult<Vec<TableStat>> {
        let one = table.map_or(String::new(), |t| format!(" AND name = {}", lit(t)));
        let sql = format!(
            "SELECT name, engine, total_rows, total_bytes, comment, toString(metadata_modification_time) \
             FROM system.tables WHERE database = {} AND {VISIBLE}{one} ORDER BY name",
            lit(database)
        );
        let rows = self.rows(&sql).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let engine = text(r, 1);
                TableStat {
                    name: text(r, 0),
                    kind: Some(kind(&engine)),
                    engine,
                    rows: parse_u64(r.get(2).cloned().flatten()),
                    data_size: parse_u64(r.get(3).cloned().flatten()),
                    comment: text(r, 4),
                    updated: text(r, 5),
                    ..Default::default()
                }
            })
            .collect())
    }

    pub(super) async fn load_info(&mut self, database: &str) -> DbResult<DatabaseInfo> {
        let db = lit(database);
        let sql = format!(
            "SELECT (SELECT sum(total_bytes) FROM system.tables WHERE database = {db}), comment \
             FROM system.databases WHERE name = {db}"
        );
        let rows = self.rows(&sql).await?;
        let r = rows.first().cloned().unwrap_or_default();
        Ok(DatabaseInfo {
            size: parse_u64(r.first().cloned().flatten()),
            comment: text(&r, 1),
            ..Default::default()
        })
    }

    pub(super) async fn load_ddl(
        &mut self,
        database: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        if !obj.kind.is_relation() {
            return Ok(None);
        }
        let what = if obj.kind == ObjectKind::Dictionary {
            "DICTIONARY"
        } else {
            "TABLE"
        };
        let name = K.qualified(database, "", &obj.name);
        let rows = self.rows(&format!("SHOW CREATE {what} {name}")).await?;
        Ok(rows.first().map(|r| format!("{};", text(r, 0))))
    }

    pub(super) async fn load_columns(
        &mut self,
        database: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let sql = format!(
            "SELECT name, type, default_kind, default_expression, comment, is_in_primary_key OR is_in_sorting_key \
             FROM system.columns WHERE database = {} AND table = {} ORDER BY position",
            lit(database),
            lit(table)
        );
        let rows = self.rows(&sql).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let (type_name, default_kind) = (text(r, 1), text(r, 2));
                let names = enum_names(&type_name);
                let boolean = inner_type(&type_name) == "Bool";
                ColumnInfo {
                    name: text(r, 0),
                    nullable: nullable(&type_name),
                    default: (default_kind == "DEFAULT").then(|| text(r, 3)),
                    // 不保证唯一，只用来在界面上标出排序键。
                    primary_key: text(r, 5) == "1",
                    auto_increment: false,
                    generated: matches!(default_kind.as_str(), "MATERIALIZED" | "ALIAS"),
                    comment: text(r, 4),
                    value_kind: if boolean {
                        ValueKind::Bool
                    } else if names.is_empty() {
                        ValueKind::Plain
                    } else {
                        ValueKind::Enum
                    },
                    options: if boolean {
                        vec!["true".into(), "false".into()]
                    } else {
                        names
                    },
                    type_name,
                }
            })
            .collect())
    }

    /// 主键不保证唯一，用所有能比较的列定位一行，排序键在前。
    /// 只有 MergeTree 系列和 Memory 支持修改和删除。
    pub(super) async fn load_edit_info(
        &mut self,
        database: &str,
        table: &str,
    ) -> DbResult<EditInfo> {
        let (db, name) = (lit(database), lit(table));
        let sql = format!(
            "SELECT c.name, c.type, c.is_in_sorting_key OR c.is_in_partition_key OR c.is_in_primary_key AS k \
             FROM system.columns AS c WHERE c.database = {db} AND c.table = {name} \
             AND c.default_kind IN ('', 'DEFAULT') AND (SELECT count() FROM system.tables \
             WHERE database = {db} AND name = {name} AND (endsWith(engine, 'MergeTree') OR engine = 'Memory')) > 0 \
             ORDER BY k DESC, c.position"
        );
        let rows = self.rows(&sql).await?;
        let mut info = EditInfo::default();
        for r in &rows {
            let (name, ty) = (text(r, 0), text(r, 1));
            if text(r, 2) == "1" {
                info.locked.push(name.clone());
            }
            if comparable(&ty) {
                info.key.push(name);
            }
        }
        Ok(info)
    }

    /// 只有普通的表能在设计器里打开。
    pub(super) async fn load_table(
        &mut self,
        database: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        let filter = format!("database = {} AND table = {}", lit(database), lit(table));
        let rows = self
            .rows(&format!(
                "SELECT engine, create_table_query, comment FROM system.tables WHERE {filter}"
            ))
            .await?;
        let Some(r) = rows
            .first()
            .filter(|r| kind(&text(r, 0)) == ObjectKind::Table)
        else {
            return Ok(None);
        };
        let parsed = ddl::parse_create(&text(r, 1)).unwrap_or_default();
        let comment = text(r, 2);
        let cols = self
            .rows(&format!(
                "SELECT name, type, default_kind, default_expression, comment, compression_codec \
                 FROM system.columns WHERE {filter} ORDER BY position"
            ))
            .await?;
        let columns = cols
            .iter()
            .map(|r| {
                let (name, data_type, expr) = (text(r, 0), text(r, 1), text(r, 3));
                let default_kind = text(r, 2);
                let generated = matches!(default_kind.as_str(), "MATERIALIZED" | "ALIAS");
                let codec = text(r, 5);
                let ttl = parsed.ttls.iter().find(|(n, _)| *n == name);
                let ttl = ttl.map(|(_, e)| e.clone()).unwrap_or_default();
                let (generated, default) = if generated {
                    (expr, String::new())
                } else {
                    (String::new(), expr)
                };
                ColumnDef {
                    not_null: !nullable(&data_type),
                    stored: default_kind == "MATERIALIZED",
                    ephemeral: default_kind == "EPHEMERAL",
                    codec: codec
                        .strip_prefix("CODEC(")
                        .and_then(|c| c.strip_suffix(')'))
                        .unwrap_or(&codec)
                        .to_string(),
                    comment: text(r, 4),
                    orig: name.clone(),
                    ttl,
                    name,
                    data_type,
                    generated,
                    default,
                    ..Default::default()
                }
            })
            .collect();
        Ok(Some(TableDef {
            name: table.to_string(),
            columns,
            indexes: parsed.indexes,
            checks: parsed.checks,
            engine: parsed.engine,
            partition_by: parsed.partition_by,
            merge_tree: parsed.merge_tree,
            comment,
            ..Default::default()
        }))
    }

    pub(super) async fn load_view(
        &mut self,
        database: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let sql = format!(
            "SELECT as_select FROM system.tables WHERE database = {} AND name = {} AND engine = 'View'",
            lit(database),
            lit(view)
        );
        let rows = self.rows(&sql).await?;
        Ok(rows.first().map(|r| ViewDef {
            name: view.to_string(),
            definition: text(r, 0),
            ..Default::default()
        }))
    }

    pub(super) async fn load_design_info(&mut self) -> DbResult<DesignInfo> {
        // MergeTree 系列排在前面，再是带参数的其他引擎。
        let rows = self
            .rows(
                "SELECT name FROM system.table_engines \
                 WHERE name NOT IN ('View', 'MaterializedView', 'LiveView', 'WindowView', 'Dictionary') \
                 ORDER BY name != 'MergeTree', NOT endsWith(name, 'MergeTree'), startsWith(name, 'Replicated'), name",
            )
            .await?;
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Ok(DesignInfo {
            types: list(TYPES),
            engines: rows.iter().map(|r| text(r, 0)).collect(),
            index_kinds: list(INDEX_KINDS),
            merge_tree: true,
            ..Default::default()
        })
    }

    pub(super) async fn load_lint(&mut self, database: &str) -> DbResult<LintInfo> {
        let search = if database.is_empty() {
            Vec::new()
        } else {
            vec![database.to_string()]
        };
        let sql = |filter: &str| {
            format!(
                "SELECT database, name FROM system.tables{filter} LIMIT {}",
                MAX_LINT_RELATIONS + 1
            )
        };
        let mut rows = self.rows(&sql("")).await?;
        let all_scopes = rows.len() <= MAX_LINT_RELATIONS;
        let mut scopes = Vec::new();
        if all_scopes {
            scopes = self.load_databases().await?;
        } else {
            let only = format!(" WHERE database = {}", lit(database));
            rows = self.rows(&sql(&only)).await?;
        }
        Ok(LintInfo {
            version: self.version.clone(),
            case_sensitive: true,
            search,
            scopes,
            all_scopes,
            relations: rows.iter().map(|r| (text(r, 0), text(r, 1))).collect(),
        })
    }

    /// 正在执行的语句，不含这条查询自己。
    pub(super) async fn load_processes(&mut self) -> DbResult<Grid> {
        query_grid(
            self,
            "SELECT query_id, user, toString(address) AS address, round(elapsed, 1) AS elapsed, read_rows, \
             formatReadableSize(read_bytes) AS read, total_rows_approx AS total_rows, \
             formatReadableSize(memory_usage) AS memory, query \
             FROM system.processes WHERE query_id != queryID() ORDER BY elapsed DESC",
        )
        .await
    }

    /// 参数是会话的设置，状态是各项指标。
    pub(super) async fn load_variables(&mut self, status: bool) -> DbResult<Vec<Variable>> {
        if !status {
            let sql = "SELECT name, value, description FROM system.settings ORDER BY name";
            return query_variables(self, sql).await;
        }
        let mut out = Vec::new();
        for (sql, group) in [
            (
                "SELECT metric, toString(value), description FROM system.metrics ORDER BY metric",
                "metrics",
            ),
            (
                "SELECT metric, toString(value) FROM system.asynchronous_metrics ORDER BY metric",
                "asynchronous_metrics",
            ),
            (
                "SELECT event, toString(value), description FROM system.events ORDER BY event",
                "events",
            ),
        ] {
            out.extend(
                query_variables(self, sql)
                    .await?
                    .into_iter()
                    .map(|v| Variable {
                        group: group.into(),
                        ..v
                    }),
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums() {
        assert_eq!(
            enum_names("LowCardinality(Nullable(Enum8('a' = 1, 'b\\'c, (' = -2)))"),
            ["a", "b'c, ("]
        );
        assert!(enum_names("String").is_empty());
    }

    #[test]
    fn nullability() {
        assert!(nullable("Nullable(Int8)"));
        assert!(nullable("LowCardinality(Nullable(String))"));
        assert!(!nullable("Array(Nullable(Int8))"));
    }
}
