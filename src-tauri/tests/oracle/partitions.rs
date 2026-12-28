//! 分区表、分区索引和临时表：读出的定义能建出一样的表，经过结构同步、传输、转储还原后不变。

use std::collections::BTreeMap;

use rain_data::core::schema::TableDef;
use serde_json::json;

use super::oracle::{A, B, clear, end, first, object_op, ok, tab_on};
use super::*;

const TABLES: &str = "\
CREATE TABLE r1 (id NUMBER CONSTRAINT r1_pk PRIMARY KEY, d DATE NOT NULL, k VARCHAR2(10)) \
  PARTITION BY RANGE (d) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
  (PARTITION p1 VALUES LESS THAN (DATE '2024-01-01'), PARTITION VALUES LESS THAN (DATE '2024-02-01')) \
  ENABLE ROW MOVEMENT;
CREATE TABLE r2 (id NUMBER, d NUMBER, note VARCHAR2(20)) PARTITION BY RANGE (d, id) \
  (PARTITION p1 VALUES LESS THAN (10, 5), PARTITION p2 VALUES LESS THAN (20, MAXVALUE));
CREATE TABLE l1 (id NUMBER, k VARCHAR2(10)) PARTITION BY LIST (k) AUTOMATIC \
  (PARTITION pa VALUES ('A', 'it''s, (x)'), PARTITION pn VALUES (null));
CREATE TABLE l2 (a NUMBER, b VARCHAR2(5)) PARTITION BY LIST (a, b) \
  (PARTITION p1 VALUES ((1, 'x'), (2, 'y')), PARTITION pd VALUES (default));
CREATE TABLE h1 (id NUMBER) PARTITION BY HASH (id) PARTITIONS 4;
CREATE TABLE h2 (id NUMBER) PARTITION BY HASH (id) (PARTITION a, PARTITION b);
CREATE TABLE c1 (id NUMBER, d TIMESTAMP, k NUMBER) PARTITION BY RANGE (d) SUBPARTITION BY HASH (k) SUBPARTITIONS 3 \
  (PARTITION p1 VALUES LESS THAN (TIMESTAMP '2024-01-01 00:00:00'), PARTITION p2 VALUES LESS THAN (MAXVALUE) SUBPARTITIONS 2);
CREATE TABLE c2 (id NUMBER, \"k k\" NUMBER) PARTITION BY RANGE (id) SUBPARTITION BY LIST (\"k k\") \
  SUBPARTITION TEMPLATE (SUBPARTITION a VALUES (1), SUBPARTITION b VALUES (DEFAULT)) \
  (PARTITION p1 VALUES LESS THAN (10), \
   PARTITION p2 VALUES LESS THAN (20) (SUBPARTITION x VALUES (5), SUBPARTITION y VALUES (DEFAULT)));
CREATE TABLE z_parent (id NUMBER PRIMARY KEY, d NUMBER) PARTITION BY RANGE (d) INTERVAL (10) \
  (PARTITION p1 VALUES LESS THAN (10));
CREATE TABLE child (id NUMBER PRIMARY KEY, pid NUMBER NOT NULL, v VARCHAR2(10), \
  CONSTRAINT child_fk FOREIGN KEY (pid) REFERENCES z_parent (id)) PARTITION BY REFERENCE (child_fk);
CREATE TABLE u1 (id NUMBER, d NUMBER, CONSTRAINT u1_pk PRIMARY KEY (d, id) USING INDEX LOCAL, \
  CONSTRAINT u1_u UNIQUE (id) USING INDEX GLOBAL PARTITION BY HASH (id) PARTITIONS 2) \
  PARTITION BY RANGE (d) (PARTITION p1 VALUES LESS THAN (10));
CREATE INDEX r1_loc ON r1 (d) LOCAL;
CREATE INDEX r1_g ON r1 (id, k) GLOBAL PARTITION BY RANGE (id) \
  (PARTITION g1 VALUES LESS THAN (100), PARTITION g2 VALUES LESS THAN (MAXVALUE));
CREATE BITMAP INDEX r1_b ON r1 (k) LOCAL;
CREATE GLOBAL TEMPORARY TABLE t1 (id NUMBER PRIMARY KEY) ON COMMIT DELETE ROWS;
CREATE GLOBAL TEMPORARY TABLE t2 (id NUMBER, v VARCHAR2(10)) ON COMMIT PRESERVE ROWS;
COMMENT ON TABLE r1 IS '分区表'";

const ROWS: &str = "\
INSERT INTO r1 VALUES (1, DATE '2024-05-05', 'a');
INSERT INTO r1 VALUES (2, DATE '2023-05-05', 'b');
INSERT INTO l1 VALUES (1, 'Z');
INSERT INTO c2 VALUES (1, 1);
INSERT INTO z_parent VALUES (1, 55);
INSERT INTO child VALUES (7, 1, 'x');
INSERT INTO t2 VALUES (1, 'gone')";

const COUNTS: &str = "SELECT (SELECT COUNT(*) FROM r1), (SELECT COUNT(*) FROM l1), (SELECT COUNT(*) FROM c2), \
     (SELECT COUNT(*) FROM child), (SELECT COUNT(*) FROM t2) FROM dual";

pub async fn run(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let (a, b) = (tab_on(f, id, A).await, tab_on(f, id, B).await);
    ok(f, &a, TABLES).await;
    ok(f, &a, ROWS).await;
    let want = defs(f, id, A).await;
    check_read(&want);

    // 结构同步：全部新建后没有差异，数据不同、间隔分区不同也不算差异。
    sync(f, id, None).await;
    assert_eq!(defs(f, id, B).await, want);
    alters(f, id, &a, &b).await;
    let want = defs(f, id, A).await;

    // 传输：写入数据库和生成文件，已有的先删除。
    let all = Value::Array(
        want.keys()
            .map(|n| json!({ "kind": "table", "name": n }))
            .collect(),
    );
    let path = f.dir.join("oracle-partitions.sql");
    for target in [
        json!({ "connId": id, "database": B, "schema": "" }),
        json!({ "path": path, "kind": "oracle" }),
    ] {
        let to_file = target.get("path").is_some();
        for _ in 0..2 {
            let r = transfer(
                f,
                json!({
                    "source": { "connId": id, "database": A, "schema": "" }, "target": target,
                    "objects": all, "options": { "drop": true },
                }),
            )
            .await;
            assert_eq!(r.errors, 0, "{:?}", r.log);
            assert!(
                r.log.iter().any(|l| l.msg.i18n == "transfer.log.temporary"),
                "{:?}",
                r.log
            );
        }
        if to_file {
            restore(f, id, &path).await;
        }
        check_copy(f, id, &b, &want).await;
    }

    // 转储和还原，还原两次：第二次先删除已有的表。
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(json!({
        "connId": id, "database": A, "path": path, "content": "both", "drop": true,
    }))
    .unwrap();
    dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    for _ in 0..2 {
        restore(f, id, &path).await;
        check_copy(f, id, &b, &want).await;
    }

    // 复制表：约束名不能重复，引用分区跟着新的外键名。
    for (table, to) in [("CHILD", "CHILD2"), ("R1", "R1_COPY"), ("T2", "T2_COPY")] {
        object_op(
            f,
            id,
            json!({ "type": "copy", "name": table, "to": to, "data": true }),
        )
        .await
        .unwrap();
    }
    let copied = defs(f, id, A).await;
    assert_eq!(
        copied["CHILD2"].partition_by,
        "REFERENCE (\"CHILD2_CHILD_FK\")"
    );
    assert_eq!(copied["R1_COPY"].partition_by, want["R1"].partition_by);
    assert_eq!(copied["T2_COPY"].temporary, "PRESERVE ROWS");
    assert_eq!(
        first(
            f,
            &a,
            "SELECT (SELECT COUNT(*) FROM child2), (SELECT COUNT(*) FROM r1_copy) FROM dual"
        )
        .await,
        json!(["1", "2"])
    );

    to_sqlite(f, id).await;
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}

/// 表的结构，约束名由数据库生成时去掉。
async fn defs(f: &Fixture, id: &str, schema: &str) -> BTreeMap<String, TableDef> {
    let mut out = BTreeMap::new();
    for o in f.pool.objects(id, schema, "").await.unwrap() {
        if o.kind != ObjectKind::Table {
            continue;
        }
        let mut t = f
            .pool
            .table_def(id, schema, "", &o.name)
            .await
            .unwrap()
            .unwrap();
        let clean = |n: &mut String| {
            if n.starts_with("SYS_C") {
                n.clear();
            }
        };
        clean(&mut t.primary_key_name);
        t.foreign_keys.iter_mut().for_each(|k| clean(&mut k.name));
        t.checks.iter_mut().for_each(|k| clean(&mut k.name));
        out.insert(t.name.clone(), t);
    }
    out
}

fn check_read(defs: &BTreeMap<String, TableDef>) {
    let part = |n: &str| defs[n].partition_by.as_str();
    assert_eq!(
        part("R1"),
        "RANGE (\"D\") INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))\n(\n  \
         PARTITION \"P1\" VALUES LESS THAN (TO_DATE(' 2024-01-01 00:00:00', 'SYYYY-MM-DD HH24:MI:SS', 'NLS_CALENDAR=GREGORIAN')),\n  \
         PARTITION VALUES LESS THAN (TO_DATE(' 2024-02-01 00:00:00', 'SYYYY-MM-DD HH24:MI:SS', 'NLS_CALENDAR=GREGORIAN'))\n)\n\
         ENABLE ROW MOVEMENT"
    );
    assert_eq!(
        part("L1"),
        "LIST (\"K\") AUTOMATIC\n(\n  PARTITION \"PA\" VALUES ('A', 'it''s, (x)'),\n  PARTITION \"PN\" VALUES (NULL)\n)"
    );
    assert_eq!(part("H1"), "HASH (\"ID\")\nPARTITIONS 4");
    assert_eq!(part("CHILD"), "REFERENCE (\"CHILD_FK\")");
    let index = |t: &str, n: &str| {
        let list = &defs[t].indexes;
        let i = list.iter().find(|i| i.name == n).unwrap();
        i.partition.clone()
    };
    assert_eq!(index("R1", "R1_LOC"), "LOCAL");
    assert_eq!(index("R1", "R1_B"), "LOCAL");
    assert!(index("R1", "R1_G").starts_with("GLOBAL PARTITION BY RANGE (\"ID\")"));
    assert_eq!(
        index("U1", "U1_U"),
        "GLOBAL PARTITION BY HASH (\"ID\")\nPARTITIONS 2"
    );
    assert_eq!(defs["U1"].primary_key_partition, "LOCAL");
    assert_eq!(defs["T1"].temporary, "DELETE ROWS");
    assert_eq!(defs["T2"].temporary, "PRESERVE ROWS");
}

/// 把 A 的结构同步到 B，之后不能再有差异。skip 不为空时先不同步这一项。
async fn sync(f: &Fixture, id: &str, skip: Option<&str>) {
    let syncs = SchemaSyncs::default();
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: CompareReq = serde_json::from_value(json!({
        "source": { "connId": id, "database": A, "schema": "", "snapshot": "" },
        "target": { "connId": id, "database": B, "schema": "" },
        "kinds": ["table"],
    }))
    .unwrap();
    let stored = schema_sync::compare_stored(
        &syncs,
        "part",
        &f.pool,
        &g.ctl,
        &req,
        Channel::new(|_| Ok(())),
    )
    .await
    .unwrap();
    let picked: Vec<ObjectSelection> = stored
        .diffs
        .iter()
        .filter(|d| d.status != DiffStatus::Same)
        .map(|d| ObjectSelection {
            kind: d.kind,
            name: d.name.clone(),
            items: skip.map(|s| {
                let ids = d.items.iter().map(|i| i.id.clone());
                ids.filter(|i| i != s).collect()
            }),
            ..Default::default()
        })
        .collect();
    let plan = schema_sync::plan(&syncs, "part", &picked).unwrap();
    let run: RunReq = serde_json::from_value(json!({
        "connId": id, "database": B, "schema": "", "script": plan.script,
    }))
    .unwrap();
    let r = schema_sync::run(&f.pool, &g.ctl, &run, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    assert_eq!(r.errors, 0, "{r:?}\n{}", plan.script);
    if skip.is_none() {
        let r = sync_compare(f, end(id, A), end(id, B), "").await;
        assert!(not_same(&r).is_empty(), "{}", not_same(&r).join("\n\n"));
    }
}

/// 能直接改的分区直接改，数据留着；不能直接改的给出提示，不动表。
async fn alters(f: &Fixture, id: &str, a: &Tab, b: &Tab) {
    ok(f, b, "INSERT INTO r2 VALUES (1, 1, 'keep')").await;
    ok(
        f,
        a,
        "CREATE TABLE r3 (id NUMBER) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (10));
         ALTER TABLE r3 SET INTERVAL (5);
         ALTER TABLE r3 ENABLE ROW MOVEMENT;
         DROP TABLE r2;
         CREATE TABLE r2 (id NUMBER, d NUMBER, note VARCHAR2(20)) PARTITION BY RANGE (d, id) \
           (PARTITION p1 VALUES LESS THAN (10, 5), PARTITION p2 VALUES LESS THAN (20, MAXVALUE), \
            PARTITION p3 VALUES LESS THAN (30, 1), PARTITION p4 VALUES LESS THAN (MAXVALUE, MAXVALUE));
         DROP INDEX r1_loc;
         CREATE INDEX r1_loc ON r1 (d)",
    )
    .await;
    ok(
        f,
        b,
        "CREATE TABLE r3 (id NUMBER) PARTITION BY RANGE (id) (PARTITION p1 VALUES LESS THAN (10));
         INSERT INTO r3 VALUES (3)",
    )
    .await;
    sync(f, id, None).await;
    assert_eq!(
        first(
            f,
            b,
            "SELECT (SELECT note FROM r2), (SELECT id FROM r3) FROM dual"
        )
        .await,
        json!(["keep", "3"])
    );

    ok(
        f,
        b,
        "DROP TABLE h1;
         CREATE TABLE h1 (id NUMBER);
         INSERT INTO h1 VALUES (9);
         DROP TABLE t2;
         CREATE TABLE t2 (id NUMBER, v VARCHAR2(10))",
    )
    .await;
    ok(f, a, "ALTER TABLE h1 ADD (extra NUMBER)").await;
    let r = sync_compare(f, end(id, A), end(id, B), "").await;
    let error = |name: &str| {
        let d = r.diffs.iter().find(|d| d.name == name).unwrap();
        assert!(d.steps.is_empty());
        d.error.as_ref().unwrap().i18n
    };
    assert_eq!(error("H1"), "err.design.oraclePartition");
    assert_eq!(error("T2"), "err.design.oracleTemporary");
    ok(f, b, "DROP TABLE t2").await;
    // 不同步分区时其他修改照常。
    sync(f, id, Some("opt:partition")).await;
    let t = f.pool.table_def(id, B, "", "H1").await.unwrap().unwrap();
    assert_eq!((t.columns.len(), t.partition_by.as_str()), (2, ""));
    ok(f, b, "DROP TABLE h1").await;
    sync(f, id, None).await;
}

async fn restore(f: &Fixture, id: &str, path: &std::path::Path) {
    let r = run_file(f, id, B, path, false).await;
    assert_eq!(
        r.errors,
        0,
        "{:?}\n{}",
        r.log,
        std::fs::read_to_string(path).unwrap()
    );
}

async fn check_copy(f: &Fixture, id: &str, b: &Tab, want: &BTreeMap<String, TableDef>) {
    assert_eq!(&defs(f, id, B).await, want);
    assert_eq!(first(f, b, COUNTS).await, json!(["2", "1", "1", "1", "0"]));
}

/// 传到其他数据库时是普通表，日志里写明。
async fn to_sqlite(f: &Fixture, id: &str) {
    let file = f.dir.join("oracle-partitions.db");
    std::fs::write(&file, "").unwrap();
    let lite = f.save(Connection {
        kind: DbKind::Sqlite,
        file: file.display().to_string(),
        ..Default::default()
    });
    f.pool.open(&lite, None).await.unwrap();
    let r = transfer(
        f,
        json!({
            "source": { "connId": id, "database": A, "schema": "" },
            "target": { "connId": lite, "database": "main", "schema": "" },
            "objects": [{ "kind": "table", "name": "R1" }, { "kind": "table", "name": "T2" }],
        }),
    )
    .await;
    assert_eq!((r.errors, r.rows), (0, 2), "{:?}", r.log);
    let log = format!("{:?}", r.log);
    assert!(log.contains("transfer.warn.partition") && log.contains("transfer.warn.temporary"));
    let t = f
        .pool
        .table_def(&lite, "main", "", "R1")
        .await
        .unwrap()
        .unwrap();
    assert!(t.partition_by.is_empty() && t.indexes.iter().all(|i| i.partition.is_empty()));
    f.pool.close(&lite);
}
