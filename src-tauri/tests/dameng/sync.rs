//! 达梦的表设计器、结构同步、数据同步和数据传输。

use serde_json::json;

use super::dameng::{A, B, SAMPLE, SAMPLE_ROWS, SAMPLE_UNITS, clear, first, ok, upper};
use super::oracle::{end, tab_on};
use super::*;

pub async fn run(f: &Fixture, id: &str, c: Option<&Containers>) {
    design_table(f, id).await;
    sync_structure(f, id).await;
    sync_data(f, id).await;
    transfers(f, id, c).await;
}

fn part(column: &str) -> IndexPart {
    IndexPart {
        column: column.into(),
        ..Default::default()
    }
}

async fn design_table(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    let col = |name: &str, ty: &str| ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        ..Default::default()
    };
    let req = |original: Option<TableDef>, table: TableDef| DesignReq {
        database: A.into(),
        schema: String::new(),
        original,
        table,
    };
    let parent = TableDef {
        name: "D_PARENT".into(),
        columns: vec![col("ID", "INT"), col("CODE", "VARCHAR(20 CHAR)")],
        primary_key: vec!["ID".into()],
        primary_key_cluster: true,
        ..Default::default()
    };
    design::save(&f.pool, id, &req(None, parent)).await.unwrap();
    let loaded = design::load(&f.pool, id, A, "", "D_PARENT").await.unwrap();
    assert!(loaded.primary_key_cluster, "{loaded:?}");
    let mut plain = loaded.clone();
    plain.primary_key.clear();
    let e = design::statements(&f.pool, id, &req(Some(loaded), plain))
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.design.clusterKey");

    let child = TableDef {
        name: "D_CHILD".into(),
        columns: vec![
            ColumnDef {
                not_null: true,
                auto_increment: true,
                identity: "10, 5".into(),
                ..col("ID", "BIGINT")
            },
            ColumnDef {
                not_null: true,
                default: "'x'".into(),
                comment: "名'称".into(),
                ..col("NAME", "VARCHAR(20 CHAR)")
            },
            col("PID", "INT"),
            ColumnDef {
                default: "1".into(),
                ..col("QTY", "INT")
            },
        ],
        primary_key: vec!["ID".into()],
        indexes: vec![IndexDef {
            name: "IDX_D_NAME".into(),
            columns: vec![part("NAME")],
            ..Default::default()
        }],
        foreign_keys: vec![ForeignKeyDef {
            name: "FK_D".into(),
            columns: vec!["PID".into()],
            ref_table: "D_PARENT".into(),
            ref_columns: vec!["ID".into()],
            on_delete: "CASCADE".into(),
            ..Default::default()
        }],
        checks: vec![CheckDef {
            name: "CK_QTY".into(),
            expr: "\"QTY\" >= 0".into(),
        }],
        comment: "子表".into(),
        ..Default::default()
    };
    design::save(&f.pool, id, &req(None, child)).await.unwrap();
    ok(
        f,
        &tab,
        "INSERT INTO d_parent VALUES (1, 'a');\nINSERT INTO d_child (name, pid, qty) VALUES ('n1', 1, 2)",
    )
    .await;
    let loaded = design::load(&f.pool, id, A, "", "D_CHILD").await.unwrap();
    assert!(loaded.columns[0].auto_increment, "{loaded:?}");
    assert_eq!(loaded.columns[0].identity.replace(' ', ""), "10,5");
    assert_eq!(loaded.columns[1].comment, "名'称");
    assert_eq!(loaded.comment, "子表");
    let same = design::statements(&f.pool, id, &req(Some(loaded.clone()), loaded.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");

    // 改表名、改列、加列、删列，换索引、约束，允许超长记录，数据保留。
    let mut new = loaded.clone();
    new.name = "D_CHILD2".into();
    new.comment = String::new();
    new.storage = vec!["USING LONG ROW".into()];
    new.columns[1].name = "TITLE".into();
    new.columns[1].data_type = "VARCHAR(50 CHAR)".into();
    new.columns[1].not_null = false;
    new.columns[1].default = String::new();
    new.columns[1].comment = "标题".into();
    new.columns.remove(3);
    new.columns.push(ColumnDef {
        generated: "UPPER(\"TITLE\")".into(),
        ..col("UP", "VARCHAR(50 CHAR)")
    });
    new.columns.push(ColumnDef {
        not_null: true,
        default: "SYSDATE".into(),
        ..col("AT", "TIMESTAMP(0)")
    });
    new.checks.clear();
    new.foreign_keys[0].on_delete = "SET NULL".into();
    new.foreign_keys[0].on_update = "CASCADE".into();
    new.indexes = vec![
        IndexDef {
            name: "UQ_D".into(),
            unique: true,
            constraint: true,
            columns: vec![part("TITLE")],
            ..Default::default()
        },
        IndexDef {
            name: "IDX_D_EXPR".into(),
            columns: vec![IndexPart {
                expr: "LOWER(\"TITLE\")".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    ];
    let stmts = design::statements(&f.pool, id, &req(Some(loaded.clone()), new.clone()))
        .await
        .unwrap();
    design::save(&f.pool, id, &req(Some(loaded), new))
        .await
        .unwrap_or_else(|e| panic!("{e}\n{stmts:#?}"));
    let now = design::load(&f.pool, id, A, "", "D_CHILD2").await.unwrap();
    let names: Vec<&str> = now.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["ID", "TITLE", "PID", "UP", "AT"]);
    assert_eq!(now.columns[1].comment, "标题");
    assert!(
        !now.columns[1].not_null && now.columns[1].default.is_empty(),
        "{now:?}"
    );
    assert!(now.checks.is_empty() && now.comment.is_empty(), "{now:?}");
    assert_eq!(now.storage, ["USING LONG ROW"]);
    assert_eq!(now.foreign_keys[0].on_delete, "SET NULL");
    assert_eq!(now.foreign_keys[0].on_update, "CASCADE");
    assert_eq!(now.indexes.len(), 2, "{now:?}");
    let same = design::statements(&f.pool, id, &req(Some(now.clone()), now.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    assert_eq!(
        first(f, &tab, "SELECT id, title, up FROM d_child2").await,
        json!(["10", "n1", "N1"])
    );

    // 去掉自增列和主键。
    let mut plain = now.clone();
    plain.columns[0].auto_increment = false;
    plain.columns[0].identity.clear();
    plain.primary_key.clear();
    design::save(&f.pool, id, &req(Some(now), plain))
        .await
        .unwrap();
    let now = design::load(&f.pool, id, A, "", "D_CHILD2").await.unwrap();
    assert!(
        now.primary_key.is_empty() && !now.columns[0].auto_increment,
        "{now:?}"
    );
    let info = f.pool.design_info(id, A).await.unwrap();
    assert!(info.types.iter().any(|t| t == "VARCHAR"), "{info:?}");
    f.pool.tab_close(&tab.id);
}

async fn sync_structure(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let (a, b) = (tab_on(f, id, A).await, tab_on(f, id, B).await);
    ok(f, &a, SAMPLE).await;
    ok(
        f,
        &a,
        "CREATE TABLE m_long (id INT CLUSTER PRIMARY KEY, a VARCHAR(8000), b VARCHAR(8000)) STORAGE(USING LONG ROW)",
    )
    .await;
    ok(
        f,
        &b,
        "CREATE TABLE m_parent (id INT IDENTITY(5, 5) PRIMARY KEY, name VARCHAR(30 CHAR), legacy INT, note CLOB);\n\
         INSERT INTO m_parent (name) VALUES ('keep');\n\
         CREATE TABLE only_dst (id INT);\n\
         CREATE VIEW m_va AS SELECT id FROM m_parent;\n\
         CREATE TYPE m_zt AS OBJECT (a INT);\n/\n\
         CREATE PACKAGE m_pk AS\n  x INT;\nEND;\n/\n\
         CREATE PACKAGE only_pk AS\n  x INT;\nEND;\n/\n\
         CREATE SYNONYM m_syn FOR m_parent;",
    )
    .await;
    let (s, t) = (end(id, A), end(id, B));
    let r = sync_compare(f, s, t, "").await;
    let status = |name: &str| r.diffs.iter().find(|d| d.name == name).unwrap().status;
    assert_eq!(status("M_PARENT"), DiffStatus::Alter);
    assert_eq!(status("M_CHILD"), DiffStatus::Create);
    assert_eq!(status("ONLY_DST"), DiffStatus::Drop);
    assert_eq!(status("M_VA"), DiffStatus::Alter);

    let syncs = SchemaSyncs::default();
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: CompareReq = serde_json::from_value(json!({
        "source": { "connId": id, "database": A, "schema": "", "snapshot": "" },
        "target": { "connId": id, "database": B, "schema": "" },
        "kinds": [
            "table", "view", "materializedView", "function", "procedure", "trigger", "sequence",
            "package", "type", "synonym",
        ],
    }))
    .unwrap();
    let stored = schema_sync::compare_stored(
        &syncs,
        "dm",
        &f.pool,
        &g.ctl,
        &req,
        Channel::new(|_| Ok(())),
    )
    .await
    .unwrap();
    let all: Vec<ObjectSelection> = stored
        .diffs
        .iter()
        .filter(|d| d.status != DiffStatus::Same)
        .map(|d| ObjectSelection {
            kind: d.kind,
            name: d.name.clone(),
            table: d.table.clone(),
            args: d.args.clone(),
            items: None,
        })
        .collect();
    let plan = schema_sync::plan(&syncs, "dm", &all).unwrap();
    let run: RunReq = serde_json::from_value(json!({
        "connId": id, "database": B, "schema": "", "script": plan.script,
    }))
    .unwrap();
    let r = schema_sync::run(&f.pool, &g.ctl, &run, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    assert_eq!(r.errors, 0, "{r:?}\n{}", plan.script);
    let r = sync_compare(f, s, t, "").await;
    assert!(not_same(&r).is_empty(), "{}", not_same(&r).join("\n\n"));
    assert_eq!(
        first(f, &b, "SELECT name FROM m_parent").await,
        json!(["keep"])
    );
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}

async fn sync_data(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let (a, b) = (tab_on(f, id, A).await, tab_on(f, id, B).await);
    let tables = "CREATE TABLE p (id INT IDENTITY(1, 1) PRIMARY KEY, code VARCHAR(20) UNIQUE, name VARCHAR(50), \
           data BLOB, noted TIMESTAMP(3), tz TIMESTAMP(0) WITH TIME ZONE, flag BIT);\n\
         CREATE TABLE c (id INT IDENTITY(1, 1) PRIMARY KEY, pid INT NOT NULL REFERENCES p (id));\n\
         CREATE TABLE k (a VARCHAR(10 CHAR), b DATE, v CLOB, PRIMARY KEY (a, b));\n";
    ok(f, &a, tables).await;
    ok(f, &b, tables).await;
    ok(
        f,
        &a,
        "INSERT INTO p (code, name, data, noted, tz, flag) VALUES ('A', 'a', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', 1);\n\
         INSERT INTO p (code, name) VALUES ('B', '中文');\n\
         INSERT INTO p (code, name) VALUES ('C', '');\n\
         INSERT INTO p (code, name) VALUES ('D', NULL);\n\
         INSERT INTO c (pid) VALUES (3);\n\
         INSERT INTO k VALUES ('a', '2024-01-01', 'x'), ('B', '2024-01-01', 'y'), ('中', '2024-01-01', 'z'), \
           ('é', '2024-01-01', 'e'), ('_', '2024-01-01', 'u')",
    )
    .await;
    ok(
        f,
        &b,
        "INSERT INTO p (code, name, data, noted, tz, flag) VALUES ('A', 'a', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', 1);\n\
         INSERT INTO p (code, name) VALUES ('B', 'old');\n\
         INSERT INTO p (code, name) VALUES ('C', 'old');\n\
         INSERT INTO k VALUES ('B', '2024-01-01', 'was'), ('z', '2024-01-01', 'gone'), ('y', '2024-01-01', 'gone')",
    )
    .await;
    let syncs = DataSyncs::new(f.dir.join("dameng-data-sync"));
    let (s, t) = (end(id, A), end(id, B));
    let pairs = json!([
        { "source": "P", "target": "P" }, { "source": "C", "target": "C" }, { "source": "K", "target": "K" },
    ]);
    let r = ds_compare(f, &syncs, "d1", s, t, pairs.clone()).await;
    let counts: Vec<[u64; 5]> = ds_counts(&r).into_iter().map(|c| c.1).collect();
    assert_eq!(
        counts,
        [[1, 1, 2, 0, 0], [0, 1, 0, 0, 0], [0, 4, 1, 2, 0]],
        "{r:?}"
    );
    let all: Vec<Value> = (0..3)
        .map(|i| json!({ "index": i, "insert": true, "update": true, "delete": true }))
        .collect();
    let exec: ExecReq = serde_json::from_value(json!({ "tables": all })).unwrap();
    let script = data_sync::script(&syncs, "d1", &exec).unwrap().sql;
    assert_eq!(script.matches("SET IDENTITY_INSERT").count(), 4, "{script}");
    let (r, ev) = ds_run(f, &syncs, "d1", json!({ "tables": all })).await;
    assert_eq!((r.errors, r.rolled_back), (0, false), "{ev:?}");
    let r = ds_compare(f, &syncs, "d2", s, t, pairs.clone()).await;
    assert!(
        ds_counts(&r).iter().all(|(_, c)| c[1..] == [0, 0, 0, 0]),
        "{r:?}"
    );
    // 下一个自增的值接着最大值。
    ok(f, &b, "INSERT INTO p (code) VALUES ('new')").await;
    assert_eq!(
        first(f, &b, "SELECT id FROM p WHERE code = 'new'").await,
        json!(["5"])
    );

    // 出错跳过：唯一值冲突的一行失败，其余的照常写入。
    ok(
        f,
        &b,
        "DELETE FROM c; DELETE FROM p WHERE id > 1; DELETE FROM k; INSERT INTO p (code) VALUES ('B')",
    )
    .await;
    let r = ds_compare(f, &syncs, "d3", s, t, pairs.clone()).await;
    assert_eq!(r.tables[0].insert, 3, "{r:?}");
    let ins: Vec<Value> = (0..3)
        .map(|i| json!({ "index": i, "insert": true }))
        .collect();
    let (r, ev) = ds_run(
        f,
        &syncs,
        "d3",
        json!({ "tables": ins, "options": { "transaction": true, "continueOnError": true } }),
    )
    .await;
    assert_eq!((r.errors, r.insert, r.rolled_back), (1, 8, false), "{ev:?}");

    // 保存的脚本能直接运行。
    ok(
        f,
        &b,
        "DELETE FROM c; DELETE FROM p WHERE id > 1; DELETE FROM k",
    )
    .await;
    let r = ds_compare(f, &syncs, "d4", s, t, pairs).await;
    assert_eq!(r.tables[0].insert, 3, "{r:?}");
    let path = f.dir.join("dameng-sync.sql");
    let exec: ExecReq = serde_json::from_value(json!({ "tables": all })).unwrap();
    data_sync::script_save(&syncs, "d4", &exec, &path).unwrap();
    let r = run_file(f, id, B, &path, false).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    assert_eq!(first(f, &b, "SELECT COUNT(*) FROM k").await, json!(["5"]));
    assert_eq!(first(f, &b, "SELECT COUNT(*) FROM p").await, json!(["4"]));
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}

/// 和其他数据库互相传输，达梦之间传输，写成 SQL 文件再运行。
async fn transfers(f: &Fixture, id: &str, c: Option<&Containers>) {
    clear(f, id, A).await;
    let file = f.dir.join("dameng-x.db");
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "").unwrap();
    let lite = f.save(Connection {
        kind: DbKind::Sqlite,
        file: file.display().to_string(),
        ..Default::default()
    });
    let mut others = vec![(lite, DbKind::Sqlite, "main", "")];
    if let Some(c) = c {
        let my = server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw");
        others.push((f.save(my), DbKind::Mysql, "shop", ""));
        let pg = server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        );
        others.push((f.save(pg), DbKind::Postgres, "shop", "public"));
    }
    for (oid, kind, database, schema) in &others {
        let e = End {
            id: oid,
            kind: *kind,
            database,
            schema,
        };
        transfer_source(f, e).await;
        let other = json!({ "connId": oid, "database": database, "schema": schema });
        let label = format!("{kind:?} -> 达梦");
        let req = |options: Value| {
            json!({
                "source": other, "target": { "connId": id, "database": A, "schema": "" },
                "objects": objects_json(&["t_parent", "t_child"]), "options": options,
            })
        };
        let r = transfer(f, req(json!({ "drop": true, "nameCase": "upper" }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        check_transferred(f, id, &label).await;
        // 主键冲突只跳过冲突的行；清空后再写入。
        let r = transfer(
            f,
            req(json!({ "continueOnError": true, "nameCase": "upper" })),
        )
        .await;
        assert_eq!(r.rows, 0, "{label}: {:?}", r.log);
        let r = transfer(f, req(json!({ "empty": true, "nameCase": "upper" }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);

        // 再传回去。
        let label = format!("达梦 -> {kind:?}");
        let r = transfer(
            f,
            json!({
                "source": { "connId": id, "database": A, "schema": "" },
                "target": other,
                "objects": [{ "kind": "table", "name": "T_PARENT" }, { "kind": "table", "name": "T_CHILD" }],
                "options": { "drop": true, "nameCase": "lower" },
            }),
        )
        .await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        transfer_check(f, e, false, &label).await;
    }
    special_types(f, id, &others).await;
    with_oracle(f, id).await;

    // 达梦之间，连同视图、函数、触发器和序列。
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let units = first(f, &tab, SAMPLE_UNITS).await;
    let all: Vec<Value> = f
        .pool
        .objects(id, A, "")
        .await
        .unwrap()
        .iter()
        .map(|o| json!({ "kind": o.kind, "name": o.name, "table": o.table }))
        .collect();
    let path = f.dir.join("dameng-transfer.sql");
    for (label, target) in [
        (
            "数据库",
            json!({ "connId": id, "database": B, "schema": "" }),
        ),
        ("文件", json!({ "path": path, "kind": "dameng" })),
    ] {
        clear(f, id, B).await;
        for _ in 0..2 {
            let r = transfer(
                f,
                json!({
                    "source": { "connId": id, "database": A, "schema": "" }, "target": target,
                    "objects": all, "options": { "drop": true },
                }),
            )
            .await;
            assert_eq!(r.errors, 0, "{label}: {:?}", r.log);
        }
        if label == "文件" {
            let r = run_file(f, id, B, &path, false).await;
            assert_eq!(
                r.errors,
                0,
                "{:?}\n{}",
                r.log,
                std::fs::read_to_string(&path).unwrap()
            );
        }
        let other = tab_on(f, id, B).await;
        assert_eq!(all_rows(f, &other, SAMPLE_ROWS).await, want, "{label}");
        assert_eq!(first(f, &other, SAMPLE_UNITS).await, units, "{label}");
        ok(f, &other, "INSERT INTO m_parent (name) VALUES ('n')").await;
        assert_eq!(
            first(f, &other, "SELECT MAX(id) FROM m_parent").await,
            json!(["3"]),
            "{label}"
        );
        f.pool.tab_close(&other.id);
    }
    f.pool.tab_close(&tab.id);
}

/// 带时区的时间、间隔、超过半页的行，以及 MySQL 布尔列里 0 和 1 以外的整数。
async fn special_types(f: &Fixture, id: &str, others: &[(String, DbKind, &str, &str)]) {
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE z (id INT PRIMARY KEY, tz TIMESTAMP(3) WITH TIME ZONE, t TIME(0) WITH TIME ZONE, \
           ds INTERVAL DAY TO SECOND(0), ym INTERVAL YEAR TO MONTH);\n\
         INSERT INTO z VALUES (1, '2024-01-02 03:04:05.6 +08:00', '03:04:05 +08:00', INTERVAL '1 02:03:04' DAY TO SECOND, INTERVAL '1-2' YEAR TO MONTH)",
    )
    .await;
    for (oid, kind, database, schema) in others {
        let other = json!({ "connId": oid, "database": database, "schema": schema });
        let r = transfer(
            f,
            json!({
                "source": { "connId": id, "database": A, "schema": "" }, "target": other,
                "objects": [{ "kind": "table", "name": "Z" }], "options": { "drop": true, "nameCase": "lower" },
            }),
        )
        .await;
        assert_eq!((r.errors, r.rows), (0, 1), "{kind:?}: {:?}", r.log);
        let o = f.pool.tab_open(oid, database).await.unwrap();
        let sql = if *kind == DbKind::Postgres {
            "SELECT (tz AT TIME ZONE 'UTC')::text, (t AT TIME ZONE 'UTC')::time::text, ds::text, ym::text FROM z"
        } else {
            "SELECT tz, t FROM z"
        };
        let row = all_rows(f, &o, sql).await.remove(0);
        assert_eq!(
            &row[0].as_str().unwrap()[..21],
            "2024-01-01 19:04:05.6",
            "{kind:?}"
        );
        assert_eq!(&row[1].as_str().unwrap()[..8], "19:04:05", "{kind:?}");
        if *kind == DbKind::Postgres {
            assert_eq!(
                (&row[2], &row[3]),
                (&json!("1 day 02:03:04"), &json!("1 year 2 mons"))
            );
        }
        let ev = f
            .run(
                &o.id,
                match kind {
                    DbKind::Mysql => {
                        "DROP TABLE IF EXISTS w; CREATE TABLE w (id SMALLINT AUTO_INCREMENT PRIMARY KEY, b TINYINT(1), v VARCHAR(1500), x VARCHAR(1500), \
                         y VARCHAR(1500), KEY w1 (b), KEY w2 (b)); INSERT INTO w VALUES (1, 2, REPEAT('中', 1500), REPEAT('中', 1500), REPEAT('中', 1500))"
                    }
                    DbKind::Postgres => {
                        "DROP TABLE IF EXISTS w; CREATE TABLE w (id SMALLINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, b SMALLINT, v VARCHAR(1500), x VARCHAR(1500), \
                         y VARCHAR(1500), tz TIMESTAMPTZ); CREATE INDEX w1 ON w (b); CREATE INDEX w2 ON w (b); \
                         INSERT INTO w (b, v, x, y, tz) VALUES (2, REPEAT('中', 1500), REPEAT('中', 1500), REPEAT('中', 1500), '2024-01-02 03:04:05+05:30')"
                    }
                    _ => {
                        "DROP TABLE IF EXISTS w; CREATE TABLE w (id INTEGER PRIMARY KEY, b BOOLEAN, v VARCHAR(1500), x VARCHAR(1500), y VARCHAR(1500)); \
                         INSERT INTO w VALUES (1, 2, printf('%.1500c', '中'), printf('%.1500c', '中'), printf('%.1500c', '中'))"
                    }
                },
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{kind:?}: {ev:?}");
        f.pool.tab_close(&o.id);
        let r = transfer(
            f,
            json!({
                "source": other, "target": { "connId": id, "database": A, "schema": "" },
                "objects": [{ "kind": "table", "name": "w" }], "options": { "drop": true, "nameCase": "upper" },
            }),
        )
        .await;
        assert_eq!((r.errors, r.rows), (0, 1), "{kind:?}: {:?}", r.log);
        assert_eq!(
            first(
                f,
                &tab,
                "SELECT id, b, LENGTH(v) + LENGTH(x) + LENGTH(y) FROM w"
            )
            .await,
            json!(["1", "2", "4500"]),
            "{kind:?}"
        );
        ok(f, &tab, "INSERT INTO w (b) VALUES (1)").await;
        assert_eq!(
            first(f, &tab, "SELECT MAX(id) FROM w").await,
            json!(["2"]),
            "{kind:?}"
        );
    }
    f.pool.tab_close(&tab.id);
}

async fn check_transferred(f: &Fixture, id: &str, label: &str) {
    let tab = tab_on(f, id, A).await;
    let rows = all_rows(
        f,
        &tab,
        "SELECT ID, NAME, PRICE, FLAG, CREATED, DATA, NOTE FROM T_PARENT ORDER BY ID",
    )
    .await;
    assert_eq!(rows.len(), 2, "{label}");
    let r = &rows[0];
    assert_eq!(
        (&r[0], &r[1], &r[2], &r[3]),
        (&json!("1"), &json!("a'b\\c"), &json!("1.50"), &json!("1")),
        "{label}"
    );
    assert_eq!(
        &r[4].as_str().unwrap()[..19],
        "2024-01-02 03:04:05",
        "{label}"
    );
    assert_eq!(
        (&r[5]["hex"], &r[6]),
        (&json!("00FF"), &json!("中文")),
        "{label}: {r:?}"
    );
    assert_eq!(
        (&rows[1][2], &rows[1][3]),
        (&Value::Null, &json!("0")),
        "{label}"
    );
    let def = f
        .pool
        .table_def(id, A, "", "T_CHILD")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(def.foreign_keys[0].on_delete, "CASCADE", "{label}: {def:?}");
    assert!(
        def.indexes.iter().any(|i| i.columns[0].column == "QTY"),
        "{label}: {def:?}"
    );
    ok(f, &tab, "INSERT INTO t_parent (name) VALUES ('new')").await;
    assert_eq!(
        first(f, &tab, "SELECT MAX(id) FROM t_parent").await,
        json!(["3"]),
        "{label}"
    );
    f.pool.tab_close(&tab.id);
}

/// 和 Oracle 互相传输，设置了 RAIN_DATA_ORACLE 时才测。
async fn with_oracle(f: &Fixture, id: &str) {
    let Ok(addr) = std::env::var("RAIN_DATA_ORACLE") else {
        eprintln!("没有设置 RAIN_DATA_ORACLE，跳过达梦和 Oracle 互传");
        return;
    };
    let (addr, service) = addr.split_once('/').expect("主机:端口/服务名");
    let (host, port) = addr.rsplit_once(':').expect("主机:端口/服务名");
    let password = std::env::var("RAIN_DATA_ORACLE_PASSWORD").unwrap_or_else(|_| "Rain_123".into());
    let conn = |user: &str, password: &str| Connection {
        kind: DbKind::Oracle,
        host: host.into(),
        port: port.parse().unwrap(),
        user: user.into(),
        password: password.into(),
        save_password: true,
        oracle: rain_data::core::db::OracleOptions {
            service: service.into(),
            client_dir: std::env::var("RAIN_DATA_ORACLE_CLIENT").unwrap_or_default(),
            ..Default::default()
        },
        ..Default::default()
    };
    const U: &str = "RD_DM";
    let admin = f.save(conn("system", &password));
    let sys = tab_on(f, &admin, "").await;
    let drop = "BEGIN EXECUTE IMMEDIATE 'DROP USER rd_dm CASCADE'; EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -1918 THEN RAISE; END IF; END;\n/\n";
    super::oracle::ok(
        f,
        &sys,
        &format!("{drop}CREATE USER rd_dm IDENTIFIED BY \"Rain_123\" QUOTA UNLIMITED ON users;\nGRANT CONNECT, RESOURCE, CREATE VIEW TO rd_dm"),
    )
    .await;
    let oid = f.save(conn(U, "Rain_123"));
    let o = tab_on(f, &oid, U).await;
    super::oracle::ok(
        f,
        &o,
        "CREATE TABLE o_p (id NUMBER(10) GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name VARCHAR2(20 CHAR) DEFAULT 'x' NOT NULL, \
           price NUMBER(10,2), n NUMBER, c CHAR(4), d DATE DEFAULT SYSDATE, ts TIMESTAMP(3), tz TIMESTAMP(3) WITH TIME ZONE, \
           r RAW(16), b BLOB, t CLOB, f BINARY_DOUBLE, ds INTERVAL DAY TO SECOND, ym INTERVAL YEAR TO MONTH);\n\
         CREATE TABLE o_c (id NUMBER(10) PRIMARY KEY, pid NUMBER(10) NOT NULL REFERENCES o_p (id) ON DELETE CASCADE);\n\
         CREATE INDEX o_c_pid ON o_c (pid);\n\
         INSERT INTO o_p VALUES (1, '苹''果', 1.5, 1e20, 'ab', DATE '2024-01-02' + 3/24, TIMESTAMP '2024-01-02 03:04:05.678', \
           TIMESTAMP '2024-01-02 03:04:05.678 +08:00', HEXTORAW('00FF'), HEXTORAW('0102'), '长文本', 1.25, INTERVAL '1 02:03:04' DAY TO SECOND, INTERVAL '1-2' YEAR TO MONTH);\n\
         INSERT INTO o_p (id, name) VALUES (2, 'b');\n\
         INSERT INTO o_c VALUES (10, 1);\nINSERT INTO o_c VALUES (11, 2)",
    )
    .await;
    let cols = "SELECT id, name, TO_CHAR(price, '0.00'), TO_CHAR(n), RTRIM(c), TO_CHAR(d, 'YYYY-MM-DD HH24:MI:SS'), TO_CHAR(ts, 'YYYY-MM-DD HH24:MI:SS.FF3'), \
         TO_CHAR(SYS_EXTRACT_UTC(tz), 'YYYY-MM-DD HH24:MI:SS.FF3'), RAWTOHEX(r), t, \
         CASE WHEN f = 1.25 THEN 1 ELSE 0 END, LENGTH(b) FROM o_p WHERE id = 1";
    let want = all_rows(f, &o, cols).await;
    assert_eq!(want[0][7], "2024-01-01 19:04:05.678", "{want:?}");

    clear(f, id, A).await;
    let (ora, dm) = (
        json!({ "connId": oid, "database": U, "schema": "" }),
        json!({ "connId": id, "database": A, "schema": "" }),
    );
    let tab = tab_on(f, id, A).await;
    let req = |source: &Value, target: &Value| {
        json!({
            "source": source, "target": target,
            "objects": [{ "kind": "table", "name": "O_P" }, { "kind": "table", "name": "O_C" }],
            "options": { "drop": true },
        })
    };
    let r = transfer(f, req(&ora, &dm)).await;
    assert_eq!((r.errors, r.rows), (0, 4), "{:?}", r.log);
    assert_eq!(
        all_rows(f, &tab, &upper(cols)).await,
        want,
        "Oracle -> 达梦"
    );
    // 间隔存成文本。
    assert_eq!(
        first(f, &tab, "SELECT ds, ym FROM o_p WHERE id = 1").await,
        json!(["+1 02:03:04.000000", "+1-2"])
    );
    ok(f, &tab, "INSERT INTO o_p (name) VALUES ('new')").await;
    assert_eq!(
        first(f, &tab, "SELECT id FROM o_p WHERE name = 'new'").await,
        json!(["3"])
    );
    let r = transfer(f, req(&dm, &ora)).await;
    assert_eq!((r.errors, r.rows), (0, 5), "{:?}", r.log);
    assert_eq!(all_rows(f, &o, cols).await, want, "达梦 -> Oracle");
    super::oracle::ok(f, &o, "INSERT INTO o_p (name) VALUES ('new2')").await;
    let def = f.pool.table_def(&oid, U, "", "O_C").await.unwrap().unwrap();
    assert_eq!(def.foreign_keys[0].on_delete, "CASCADE", "{def:?}");
    f.pool.tab_close(&tab.id);
    f.pool.tab_close(&o.id);
    f.pool.close(&oid);
    super::oracle::ok(f, &sys, drop).await;
    f.pool.tab_close(&sys.id);
    f.pool.close(&admin);
}

/// 字符集不同的两个实例：文本列放得下同样多的字，名称只差大小写的已有表能找到。
pub async fn between(f: &Fixture, from: &str, to: &str) {
    for id in [from, to] {
        f.pool.open(id, None).await.unwrap();
    }
    let a = tab_on(f, from, A).await;
    let b = tab_on(f, to, A).await;
    ok(
        f,
        &a,
        "CREATE TABLE t_len (id INT PRIMARY KEY, v VARCHAR(10), c CHAR(6), n VARCHAR(5 CHAR), t CLOB)",
    )
    .await;
    // 按源的字符集把 v 和 c 填满。
    let utf8 = first(f, &a, "SELECT SF_GET_UNICODE_FLAG()").await == json!(["1"]);
    let (v, c, w) = if utf8 {
        ("中文éé", "中文", "ÀÈÌÒÙ")
    } else {
        ("中文字符集", "中文字", "x")
    };
    ok(
        f,
        &a,
        &format!("INSERT INTO t_len VALUES (1, '{v}', '{c}', '一二三四五', '长文本'), (2, '{w}', 'a', '', NULL)"),
    )
    .await;
    let rows = "SELECT id, v, RTRIM(c), n, t FROM t_len ORDER BY id";
    let want = all_rows(f, &a, rows).await;
    let source = json!({ "connId": from, "database": A, "schema": "" });
    let target = json!({ "connId": to, "database": A, "schema": "" });
    let req = |options: Value| {
        json!({
            "source": source, "target": target,
            "objects": [{ "kind": "table", "name": "T_LEN" }], "options": options,
        })
    };
    let r = transfer(f, req(json!({ "drop": true }))).await;
    assert_eq!((r.errors, r.rows), (0, 2), "{:?}", r.log);
    assert_eq!(all_rows(f, &b, rows).await, want);
    let def = f.pool.table_def(to, A, "", "T_LEN").await.unwrap().unwrap();
    let types: Vec<&str> = def.columns.iter().map(|c| c.data_type.as_str()).collect();
    assert_eq!(
        types,
        [
            "INT",
            "VARCHAR(10 CHAR)",
            "CHAR(6 CHAR)",
            "VARCHAR(5 CHAR)",
            "CLOB"
        ]
    );
    // 目标不区分大小写时，小写的表名是同一张表。
    if first(f, &b, "SELECT SF_GET_CASE_SENSITIVE_FLAG()").await == json!(["0"]) {
        let r = transfer(f, req(json!({ "empty": true, "nameCase": "lower" }))).await;
        assert_eq!((r.errors, r.rows), (0, 2), "{:?}", r.log);
        assert_eq!(all_rows(f, &b, rows).await, want);
    }
    // 数据比较按同样的顺序和字节。
    let syncs = DataSyncs::new(f.dir.join("dameng-between"));
    let r = ds_compare(
        f,
        &syncs,
        "x1",
        end(from, A),
        end(to, A),
        json!([{ "source": "T_LEN", "target": "T_LEN" }]),
    )
    .await;
    assert!(
        ds_counts(&r).iter().all(|(_, c)| c[1..] == [0, 0, 0, 0]),
        "{r:?}"
    );
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}
