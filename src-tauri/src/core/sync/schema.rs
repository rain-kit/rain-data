//! 统一的结构模型：一个数据库（或模式）下的全部对象。
//! 表读成 [`TableDef`]，由方言生成 DDL；视图、例程、触发器、事件、序列保存数据库返回的定义原文，
//! 只在同类型数据库之间原样传输它们，不转换语法；结构比较时由 [`super::model`] 解析成结构化模型再比较。

use serde::{Deserialize, Serialize};

use crate::core::db::{DbKind, DbResult, ObjRef, ObjectKind, Session};
use crate::core::schema::TableDef;

/// 表以外的对象：名称和可以直接执行的定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDef {
    pub kind: ObjectKind,
    pub name: String,
    /// 触发器所属的表。
    #[serde(default)]
    pub table: String,
    /// PostgreSQL 例程的参数类型。
    #[serde(default)]
    pub args: String,
    /// 定义原文，可能有多条语句（例如带 COMMENT ON），MySQL 的例程和触发器带 DELIMITER。
    pub ddl: String,
}

impl ObjectDef {
    pub fn obj_ref(&self) -> ObjRef {
        ObjRef {
            kind: self.kind,
            name: self.name.clone(),
            table: self.table.clone(),
            args: self.args.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SchemaDef {
    pub tables: Vec<TableDef>,
    pub objects: Vec<ObjectDef>,
}

/// 结构快照文件的格式标识。
pub const SNAPSHOT_FORMAT: &str = "rain-data-schema";
pub const SNAPSHOT_VERSION: u32 = 1;

/// 结构快照：某一时刻一个数据库（或模式）的结构，可以作为结构同步的源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub format: String,
    pub version: u32,
    pub kind: DbKind,
    pub database: String,
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub server_version: String,
    /// 创建时间，Unix 毫秒。
    pub created_at: i64,
    #[serde(flatten)]
    pub def: SchemaDef,
}

/// 一批读取多少个对象的定义，批次之间检查是否停止、报告进度。表的结构见 [`Session::read_batch`]。
pub const READ_BATCH: usize = 200;

/// 读取结构模型。only 不为空时只读这些对象；读不到的对象（已被删除或没有权限）跳过。
/// 先读表再读其他对象，每次读一批；stopped 返回 true 时提前结束，返回已经读到的部分；
/// progress 在读每批之前调用（已读数、总数、这一批的第一个对象名）。
pub async fn read_schema(
    s: &mut dyn Session,
    database: &str,
    schema: &str,
    only: &[ObjRef],
    stopped: &(dyn Fn() -> bool + Sync),
    progress: &mut (dyn FnMut(usize, usize, &str) + Send),
) -> DbResult<SchemaDef> {
    let list: Vec<ObjRef> = if only.is_empty() {
        s.objects(database, schema)
            .await?
            .into_iter()
            .map(|o| ObjRef {
                kind: o.kind,
                name: o.name,
                table: o.table,
                args: o.args,
            })
            .collect()
    } else {
        only.to_vec()
    };
    let total = list.len();
    let (tables, others): (Vec<ObjRef>, Vec<ObjRef>) =
        list.into_iter().partition(|o| o.kind == ObjectKind::Table);
    let mut out = SchemaDef::default();
    let mut done = 0;
    for batch in tables.chunks(s.read_batch()) {
        if stopped() {
            return Ok(out);
        }
        progress(done, total, &batch[0].name);
        let names: Vec<String> = batch.iter().map(|o| o.name.clone()).collect();
        out.tables
            .extend(s.table_defs(database, schema, &names).await?);
        done += batch.len();
    }
    for batch in others.chunks(READ_BATCH) {
        if stopped() {
            return Ok(out);
        }
        progress(done, total, &batch[0].name);
        let ddls = s.ddls(database, schema, batch).await?;
        for (o, ddl) in batch.iter().zip(ddls) {
            if let Some(ddl) = ddl {
                out.objects.push(ObjectDef {
                    kind: o.kind,
                    name: o.name.clone(),
                    table: o.table.clone(),
                    args: o.args.clone(),
                    ddl,
                });
            }
        }
        done += batch.len();
    }
    progress(total, total, "");
    Ok(out)
}

/// 按依赖排序：deps[i] 是 i 依赖的下标，被依赖的排在前面。有环时按原顺序取环里的第一个打破循环。
pub fn topo_order(deps: &[Vec<usize>]) -> Vec<usize> {
    let n = deps.len();
    let mut placed = vec![false; n];
    let mut order = Vec::with_capacity(n);
    while order.len() < n {
        let ready: Vec<usize> = (0..n)
            .filter(|&i| !placed[i] && deps[i].iter().all(|&d| d == i || placed[d]))
            .collect();
        let next = if ready.is_empty() {
            vec![(0..n).find(|&i| !placed[i]).unwrap()]
        } else {
            ready
        };
        for i in next {
            placed[i] = true;
            order.push(i);
        }
    }
    order
}

/// 表按外键排序：被引用的表在前。只看引用同一数据库（模式）里、在列表中的表，名称不区分大小写。
pub fn table_order(tables: &[TableDef]) -> Vec<usize> {
    let find = |name: &str| {
        tables
            .iter()
            .position(|r| r.name.eq_ignore_ascii_case(name))
    };
    let deps: Vec<Vec<usize>> = tables
        .iter()
        .map(|t| {
            t.foreign_keys
                .iter()
                .filter(|fk| fk.ref_schema.is_empty())
                .map(|fk| fk.ref_table.as_str())
                // 分区和继承的子表要在父表之后建。
                .chain(std::iter::once(t.partition_of.as_str()).filter(|p| !p.is_empty()))
                .chain(t.inherits.iter().map(String::as_str))
                .filter_map(find)
                .collect()
        })
        .collect();
    topo_order(&deps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::schema::ForeignKeyDef;

    fn table(name: &str, refs: &[&str]) -> TableDef {
        TableDef {
            name: name.into(),
            foreign_keys: refs
                .iter()
                .map(|r| ForeignKeyDef {
                    ref_table: r.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn tables_by_foreign_key() {
        let tables = vec![
            table("order_item", &["orders", "product"]),
            table("orders", &["customer"]),
            table("product", &[]),
            table("Customer", &["customer"]),
            table("a", &["b"]),
            table("b", &["a"]),
        ];
        let names: Vec<&str> = table_order(&tables)
            .into_iter()
            .map(|i| tables[i].name.as_str())
            .collect();
        assert_eq!(
            names,
            ["product", "Customer", "orders", "order_item", "a", "b"]
        );
    }

    #[test]
    fn snapshot_round_trip() {
        let snap = Snapshot {
            format: SNAPSHOT_FORMAT.into(),
            version: SNAPSHOT_VERSION,
            kind: DbKind::Postgres,
            database: "shop".into(),
            schema: "public".into(),
            server_version: "16".into(),
            created_at: 1,
            def: SchemaDef {
                tables: vec![table("t", &[])],
                objects: vec![ObjectDef {
                    kind: ObjectKind::View,
                    name: "v".into(),
                    table: String::new(),
                    args: String::new(),
                    ddl: "CREATE VIEW v AS SELECT 1;".into(),
                }],
            },
        };
        let json = serde_json::to_string(&snap).unwrap();
        assert!(json.contains("\"tables\":[") && json.contains("\"format\":\"rain-data-schema\""));
        assert_eq!(serde_json::from_str::<Snapshot>(&json).unwrap(), snap);
    }
}
