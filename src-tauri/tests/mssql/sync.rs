//! SQL Server 的表设计器、结构同步、数据同步和数据传输。

use serde_json::json;

use super::mssql::{A, B, DBO, SAMPLE, SAMPLE_ROWS, SAMPLE_UNITS, clear, end};
use super::oracle::{first, ok, tab_on};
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
        schema: DBO.into(),
        original,
        table,
    };
    let parent = TableDef {
        name: "d_parent".into(),
        columns: vec![
            ColumnDef {
                not_null: true,
                ..col("id", "int")
            },
            col("code", "nvarchar(20)"),
        ],
        primary_key: vec!["id".into()],
        ..Default::default()
    };
    design::save(&f.pool, id, &req(None, parent)).await.unwrap();
    let child = TableDef {
        name: "d_child".into(),
        columns: vec![
            ColumnDef {
                not_null: true,
                auto_increment: true,
                identity: "10, 5".into(),
                ..col("id", "bigint")
            },
            ColumnDef {
                not_null: true,
                default: "N'x'".into(),
                comment: "名'称".into(),
                ..col("name", "nvarchar(20)")
            },
            col("pid", "int"),
            ColumnDef {
                default: "1".into(),
                ..col("qty", "int")
            },
        ],
        primary_key: vec!["id".into()],
        indexes: vec![IndexDef {
            name: "idx_d_name".into(),
            columns: vec![part("name")],
            ..Default::default()
        }],
        foreign_keys: vec![ForeignKeyDef {
            name: "fk_d".into(),
            columns: vec!["pid".into()],
            ref_schema: DBO.into(),
            ref_table: "d_parent".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            ..Default::default()
        }],
        checks: vec![CheckDef {
            name: "ck_qty".into(),
            expr: "[qty] >= 0".into(),
        }],
        comment: "子表".into(),
        ..Default::default()
    };
    design::save(&f.pool, id, &req(None, child)).await.unwrap();
    ok(
        f,
        &tab,
        "INSERT INTO d_parent VALUES (1, 'a'); INSERT INTO d_child (name, pid, qty) VALUES ('n1', 1, 2)",
    )
    .await;
    let loaded = design::load(&f.pool, id, A, DBO, "d_child").await.unwrap();
    assert!(loaded.columns[0].auto_increment, "{loaded:?}");
    assert_eq!(loaded.columns[0].identity.replace(' ', ""), "10,5");
    assert_eq!(loaded.columns[1].comment, "名'称");
    assert_eq!(loaded.comment, "子表");
    let same = design::statements(&f.pool, id, &req(Some(loaded.clone()), loaded.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");

    // 改表名、改列、加列、删列，换索引、约束，数据保留。
    let mut new = loaded.clone();
    new.name = "d_child2".into();
    new.comment = String::new();
    new.columns[1].name = "title".into();
    new.columns[1].data_type = "nvarchar(50)".into();
    new.columns[1].not_null = false;
    new.columns[1].default = String::new();
    new.columns[1].comment = "标题".into();
    new.columns.remove(3);
    new.columns.push(ColumnDef {
        generated: "upper([title])".into(),
        ..col("up", "")
    });
    new.columns.push(ColumnDef {
        not_null: true,
        default: "sysdatetime()".into(),
        ..col("at", "datetime2(0)")
    });
    new.checks.clear();
    new.foreign_keys[0].on_delete = "SET NULL".into();
    new.foreign_keys[0].on_update = "CASCADE".into();
    new.indexes = vec![IndexDef {
        name: "uq_d".into(),
        unique: true,
        constraint: true,
        columns: vec![part("title")],
        ..Default::default()
    }];
    let stmts = design::statements(&f.pool, id, &req(Some(loaded.clone()), new.clone()))
        .await
        .unwrap();
    design::save(&f.pool, id, &req(Some(loaded), new))
        .await
        .unwrap_or_else(|e| panic!("{e}\n{stmts:#?}"));
    let now = design::load(&f.pool, id, A, DBO, "d_child2").await.unwrap();
    let names: Vec<&str> = now.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "title", "pid", "up", "at"]);
    assert_eq!(now.columns[1].comment, "标题");
    assert!(
        !now.columns[1].not_null && now.columns[1].default.is_empty(),
        "{now:?}"
    );
    assert!(now.checks.is_empty() && now.comment.is_empty(), "{now:?}");
    assert_eq!(now.foreign_keys[0].on_delete, "SET NULL");
    assert_eq!(now.indexes.len(), 1, "{now:?}");
    let same = design::statements(&f.pool, id, &req(Some(now.clone()), now.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    assert_eq!(
        first(f, &tab, "SELECT id, title, up FROM d_child2").await,
        json!(["10", "n1", "N1"])
    );
    let info = f.pool.design_info(id, A).await.unwrap();
    assert!(info.types.iter().any(|t| t == "nvarchar"), "{info:?}");
    f.pool.tab_close(&tab.id);
}

async fn sync_structure(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let (a, b) = (tab_on(f, id, A).await, tab_on(f, id, B).await);
    ok(f, &a, SAMPLE).await;
    ok(
        f,
        &b,
        "CREATE TABLE m_parent (id INT IDENTITY(5, 5) PRIMARY KEY, name NVARCHAR(30), legacy INT, note NVARCHAR(MAX));\n\
         INSERT INTO m_parent (name) VALUES ('keep');\n\
         CREATE TABLE only_dst (id INT);\nGO\n\
         CREATE VIEW m_va AS SELECT id FROM dbo.m_parent;\nGO\n\
         CREATE FUNCTION m_fn(@x INT) RETURNS INT AS BEGIN RETURN @x; END;\nGO\n\
         CREATE SYNONYM m_syn FOR dbo.m_parent;",
    )
    .await;
    let (s, t) = (end(id, A), end(id, B));
    let r = sync_compare(f, s, t, "").await;
    let status = |name: &str| r.diffs.iter().find(|d| d.name == name).unwrap().status;
    assert_eq!(status("m_parent"), DiffStatus::Alter);
    assert_eq!(status("m_child"), DiffStatus::Create);
    assert_eq!(status("only_dst"), DiffStatus::Drop);
    assert_eq!(status("m_va"), DiffStatus::Alter);

    let syncs = SchemaSyncs::default();
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: CompareReq = serde_json::from_value(json!({
        "source": { "connId": id, "database": A, "schema": DBO, "snapshot": "" },
        "target": { "connId": id, "database": B, "schema": DBO },
        "kinds": ["table", "view", "function", "procedure", "trigger", "sequence", "type", "synonym"],
    }))
    .unwrap();
    let stored = schema_sync::compare_stored(
        &syncs,
        "ms",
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
    let plan = schema_sync::plan(&syncs, "ms", &all).unwrap();
    let run: RunReq = serde_json::from_value(json!({
        "connId": id, "database": B, "schema": DBO, "script": plan.script,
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
    let tables = "CREATE TABLE p (id INT IDENTITY(1, 1) PRIMARY KEY, code VARCHAR(20) UNIQUE, name NVARCHAR(50), \
           data VARBINARY(MAX), noted DATETIME2(3), tz DATETIMEOFFSET(0), flag BIT, g UNIQUEIDENTIFIER, rv ROWVERSION);\n\
         CREATE TABLE c (id INT IDENTITY(1, 1) PRIMARY KEY, pid INT NOT NULL REFERENCES p (id));\n\
         CREATE TABLE k (a NVARCHAR(10), b DATE, v NVARCHAR(MAX), PRIMARY KEY (a, b));\n\
         CREATE TABLE u (g UNIQUEIDENTIFIER PRIMARY KEY, v INT);\n";
    ok(f, &a, tables).await;
    ok(f, &b, tables).await;
    // uniqueidentifier 的顺序和文本不一样，比较时要用同一种顺序。
    let guids: String = (0..300)
        .map(|i| {
            format!(
                "INSERT INTO u VALUES ('{:08x}-0000-0000-{:04x}-{:012x}', {i});\n",
                i * 7919 % 1000,
                300 - i,
                i * 104_729 % 65_536
            )
        })
        .collect();
    ok(f, &a, &guids).await;
    ok(f, &b, &guids).await;
    ok(
        f,
        &b,
        "DELETE FROM u WHERE v < 5; UPDATE u SET v = -1 WHERE v = 9",
    )
    .await;
    ok(
        f,
        &a,
        "INSERT INTO p (code, name, data, noted, tz, flag, g) VALUES \
           ('A', N'a', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', 1, '6F9619FF-8B86-D011-B42D-00C04FC964FF');\n\
         INSERT INTO p (code, name) VALUES ('B', N'中文😀'), ('C', ''), ('D', NULL);\n\
         INSERT INTO c (pid) VALUES (3);\n\
         INSERT INTO k VALUES (N'a', '2024-01-01', 'x'), (N'B', '2024-01-01', 'y'), (N'中', '2024-01-01', 'z'), \
           (N'é', '2024-01-01', 'e'), (N'_', '2024-01-01', 'u')",
    )
    .await;
    ok(
        f,
        &b,
        "INSERT INTO p (code, name, data, noted, tz, flag, g) VALUES \
           ('A', N'a', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', 1, '6F9619FF-8B86-D011-B42D-00C04FC964FF');\n\
         INSERT INTO p (code, name) VALUES ('B', 'old'), ('C', 'old');\n\
         INSERT INTO k VALUES (N'B', '2024-01-01', 'was'), (N'z', '2024-01-01', 'gone')",
    )
    .await;
    let syncs = DataSyncs::new(f.dir.join("mssql-data-sync"));
    let (s, t) = (end(id, A), end(id, B));
    let pairs = json!([
        { "source": "p", "target": "p" }, { "source": "c", "target": "c" },
        { "source": "k", "target": "k" }, { "source": "u", "target": "u" },
    ]);
    let r = ds_compare(f, &syncs, "m1", s, t, pairs.clone()).await;
    let counts: Vec<[u64; 5]> = ds_counts(&r).into_iter().map(|c| c.1).collect();
    assert_eq!(
        counts,
        [
            [1, 1, 2, 0, 0],
            [0, 1, 0, 0, 0],
            [0, 4, 1, 1, 0],
            [294, 5, 1, 0, 0]
        ],
        "{r:?}"
    );
    let all: Vec<Value> = (0..4)
        .map(|i| json!({ "index": i, "insert": true, "update": true, "delete": true }))
        .collect();
    let (r, ev) = ds_run(f, &syncs, "m1", json!({ "tables": all })).await;
    assert_eq!((r.errors, r.rolled_back), (0, false), "{ev:?}");
    let r = ds_compare(f, &syncs, "m2", s, t, pairs.clone()).await;
    assert!(
        ds_counts(&r).iter().all(|(_, c)| c[1..] == [0, 0, 0, 0]),
        "{r:?}"
    );
    ok(f, &b, "INSERT INTO p (code) VALUES ('new')").await;
    assert_eq!(
        first(f, &b, "SELECT id FROM p WHERE code = 'new'").await,
        json!(["5"])
    );

    // 保存的脚本能直接运行。
    ok(
        f,
        &b,
        "DELETE FROM c; DELETE FROM p WHERE id > 1; DELETE FROM k; DELETE FROM u",
    )
    .await;
    ds_compare(f, &syncs, "m3", s, t, pairs).await;
    let path = f.dir.join("mssql-sync.sql");
    let exec: ExecReq = serde_json::from_value(json!({ "tables": all })).unwrap();
    data_sync::script_save(&syncs, "m3", &exec, &path).unwrap();
    let r = run_file(f, id, B, &path, false).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    assert_eq!(
        first(
            f,
            &b,
            "SELECT (SELECT COUNT(*) FROM k), (SELECT COUNT(*) FROM p), (SELECT COUNT(*) FROM u)"
        )
        .await,
        json!(["5", "4", "300"])
    );
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}

/// 和 SQLite、MySQL、PostgreSQL 互相传输，SQL Server 之间传输，写成 SQL 文件再运行。
async fn transfers(f: &Fixture, id: &str, c: Option<&Containers>) {
    clear(f, id, A).await;
    let file = f.dir.join("mssql-x.db");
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
    let here = json!({ "connId": id, "database": A, "schema": DBO });
    for (oid, kind, database, schema) in &others {
        let e = End {
            id: oid,
            kind: *kind,
            database,
            schema,
        };
        transfer_source(f, e).await;
        let other = json!({ "connId": oid, "database": database, "schema": schema });
        let req = |from: &Value, to: &Value, options: Value| {
            json!({
                "source": from, "target": to,
                "objects": objects_json(&["t_parent", "t_child"]), "options": options,
            })
        };
        let label = format!("{kind:?} -> SQL Server");
        let r = transfer(f, req(&other, &here, json!({ "drop": true }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        check_transferred(f, id, &label).await;
        // 主键冲突只跳过冲突的行；清空后再写入。
        let r = transfer(f, req(&other, &here, json!({ "continueOnError": true }))).await;
        assert_eq!(r.rows, 0, "{label}: {:?}", r.log);
        let r = transfer(f, req(&other, &here, json!({ "empty": true }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);

        let label = format!("SQL Server -> {kind:?}");
        let r = transfer(f, req(&here, &other, json!({ "drop": true }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        transfer_check(f, e, false, &label).await;
    }

    // SQL Server 之间，连同视图、函数、触发器和序列。
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let units = first(f, &tab, SAMPLE_UNITS).await;
    let all: Vec<Value> = f
        .pool
        .objects(id, A, DBO)
        .await
        .unwrap()
        .iter()
        .map(|o| json!({ "kind": o.kind, "name": o.name, "table": o.table }))
        .collect();
    let path = f.dir.join("mssql-transfer.sql");
    for (label, target) in [
        (
            "数据库",
            json!({ "connId": id, "database": B, "schema": DBO }),
        ),
        ("文件", json!({ "path": path, "kind": "mssql" })),
    ] {
        clear(f, id, B).await;
        for _ in 0..2 {
            let r = transfer(
                f,
                json!({ "source": here, "target": target, "objects": all, "options": { "drop": true } }),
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
        f.pool.tab_close(&other.id);
    }
    f.pool.tab_close(&tab.id);
}

async fn check_transferred(f: &Fixture, id: &str, label: &str) {
    let tab = tab_on(f, id, A).await;
    let rows = all_rows(
        f,
        &tab,
        "SELECT id, name, price, flag, created, data, note FROM t_parent ORDER BY id",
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
        .table_def(id, A, DBO, "t_child")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(def.foreign_keys[0].on_delete, "CASCADE", "{label}: {def:?}");
    assert!(
        def.indexes.iter().any(|i| i.columns[0].column == "qty"),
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
