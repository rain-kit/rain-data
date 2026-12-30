//! SQL Server 的完整流程。设置 RAIN_DATA_MSSQL=主机:端口[,主机:端口] 时用已有的服务器，用户是 sa，
//! 密码取 RAIN_DATA_MSSQL_PASSWORD；没设置时用 tests/docker/compose.yaml 的 mssql profile（2022、2019、2017，只有 x64）。
//! 会新建并删除 rd_a、rd_b 两个数据库，以及 rd_ 开头的登录名、服务器角色和代理作业。

use serde_json::json;

use super::oracle::{first, obj, ok, tab_on};
use super::*;

const PROJECT: &[&str] = &["-p", "rain-data-it-mssql", "--profile", "mssql"];
const SERVICES: [&str; 3] = ["mssql", "mssql-2019", "mssql-2017"];
pub const PASSWORD: &str = "Rain_12345";
pub const A: &str = "rd_a";
pub const B: &str = "rd_b";
pub const DBO: &str = "dbo";

pub fn admin_password() -> String {
    std::env::var("RAIN_DATA_MSSQL_PASSWORD").unwrap_or_else(|_| PASSWORD.into())
}

pub fn end<'a>(id: &'a str, database: &'a str) -> End<'a> {
    End {
        id,
        kind: DbKind::Mssql,
        database,
        schema: DBO,
    }
}

#[test]
fn mssql_server() {
    let given = std::env::var("RAIN_DATA_MSSQL").ok();
    let docker = docker_available();
    if given.is_none() && !(docker && cfg!(target_arch = "x86_64")) {
        eprintln!("没有 docker 或不是 x64，跳过 SQL Server 测试");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("mssql_server".into())
        .stack_size(8 << 20)
        .spawn(move || {
            rt.block_on(async {
                let mut services = vec!["mysql", "postgres"];
                if given.is_none() {
                    services.extend(SERVICES);
                    services.push("ssh");
                }
                let containers = docker.then(|| Containers::start(PROJECT, &services));
                if given.is_none() {
                    mssql_admin::encrypted(containers.as_ref().unwrap()).await;
                }
                let addrs = given.unwrap_or_else(|| {
                    let c = containers.as_ref().unwrap();
                    SERVICES
                        .map(|s| format!("127.0.0.1:{}", c.port(s, "1433")))
                        .join(",")
                });
                for a in addrs.split(',') {
                    eprintln!("== SQL Server {a}");
                    body(a, containers.as_ref()).await;
                }
            })
        })
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

pub struct Server {
    pub host: String,
    pub port: u16,
}

impl Server {
    pub fn new(addr: &str) -> Self {
        let (host, port) = addr.rsplit_once(':').expect("主机:端口");
        Server {
            host: host.into(),
            port: port.parse().unwrap(),
        }
    }

    pub fn conn(&self, user: &str, password: &str) -> Connection {
        Connection {
            kind: DbKind::Mssql,
            host: self.host.clone(),
            port: self.port,
            user: user.into(),
            password: password.into(),
            save_password: true,
            ..Default::default()
        }
    }
}

async fn body(addr: &str, containers: Option<&Containers>) {
    let server = Server::new(addr);
    let f = Fixture::new();
    let id = f.save(server.conn("sa", &admin_password()));
    drop_databases(&f, &id).await;
    let tab = tab_on(&f, &id, "master").await;
    ok(&f, &tab, "CREATE DATABASE rd_a;\nGO\nCREATE DATABASE rd_b;").await;
    f.pool.tab_close(&tab.id);

    login_errors(&f, &server).await;
    query(&f, &id).await;
    batches(&f, &id).await;
    types(&f, &id).await;
    edit_rows(&f, &id).await;
    transactions(&f, &id).await;
    objects(&f, &id).await;
    routines(&f, &id).await;
    lint_and_plan(&f, &id).await;
    import_export(&f, &id).await;
    readonly(&f, &server, &id).await;
    cancel_long_query(&f, &id, A, "WAITFOR DELAY '00:01:00'").await;
    dump_restore(&f, &id).await;
    mssql_admin::run(&f, &id, &server).await;
    mssql_sync::run(&f, &id, containers).await;

    drop_databases(&f, &id).await;
    f.pool.close(&id);
}

async fn drop_databases(f: &Fixture, id: &str) {
    f.pool.close(id);
    let tab = tab_on(f, id, "master").await;
    for d in [A, B] {
        ok(
            f,
            &tab,
            &format!(
                "IF DB_ID('{d}') IS NOT NULL BEGIN ALTER DATABASE {d} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {d}; END"
            ),
        )
        .await;
    }
    f.pool.tab_close(&tab.id);
}

async fn login_errors(f: &Fixture, server: &Server) {
    let bad = f.save(server.conn("sa", "wrong"));
    let e = f.pool.open(&bad, None).await.unwrap_err();
    assert_eq!(e.code, 300001, "{e}");
}

/// 查询、分页、中文、出错位置、超过读取上限、快速打开、补全用的列。
async fn query(f: &Fixture, id: &str) {
    let info = f.pool.open(id, None).await.unwrap();
    assert!(info.databases.iter().any(|d| d == A), "{info:?}");
    assert!(f.pool.ping(id).await.unwrap().is_some());
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "CREATE TABLE item (id INT PRIMARY KEY, name NVARCHAR(20) NOT NULL, price DECIMAL(10,2), data VARBINARY(MAX));\n\
         INSERT INTO item VALUES (1, N'苹果😀', 1.50, NULL), (2, 'pear', 2.25, NULL), (3, 'plum', NULL, NULL);\n\
         SELECT id, name, price FROM item ORDER BY id;",
    )
    .await;
    let rows = &of_type(&ev, "rows")[0]["rows"];
    assert_eq!(rows[0], json!(["1", "苹果😀", "1.50"]));
    assert_eq!(rows[2][2], Value::Null);
    let cols = &of_type(&ev, "columns")[0]["columns"];
    assert_eq!(cols[0]["numeric"], true);

    let sql = "SELECT 1;\nGO\nSELECT N'中😀',\n nosuch FROM item;\nGO\nSELECT 2";
    let ev = f.run(&tab.id, sql, 100).await;
    let err = &of_type(&ev, "error")[0]["error"];
    let at = sql[..sql.find("nosuch").unwrap()].encode_utf16().count();
    assert_eq!(err["position"], at, "{err}");

    let ev = f
        .run(
            &tab.id,
            "SELECT TOP 900 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) FROM sys.all_columns",
            700,
        )
        .await;
    assert_eq!(row_count(&ev), 700);
    assert_eq!(of_type(&ev, "done")[0]["truncated"], true);

    let mut req = PageReq {
        database: A.into(),
        schema: DBO.into(),
        table: "item".into(),
        page: 0,
        page_size: 2,
        sort: vec![Sort {
            column: "id".into(),
            desc: true,
        }],
        filter: String::new(),
    };
    let page = f.queries.page(&tab, &req).await.unwrap();
    assert!(page.has_more);
    assert_eq!(page.rows[0][0].as_text(), Some("3"));
    req.page = 1;
    let page = f.queries.page(&tab, &req).await.unwrap();
    assert_eq!((page.rows.len(), page.has_more), (1, false));
    // 没有指定排序时也能翻页。
    req.sort.clear();
    assert_eq!(f.queries.page(&tab, &req).await.unwrap().rows.len(), 1);
    req.filter = "price > 2".into();
    assert_eq!(f.queries.count(&tab, &req).await.unwrap().count, 1);

    let hit = f.pool.relations(id, &[A.to_string()]).await.unwrap();
    assert!(
        hit.iter()
            .any(|r| r.name == "item" && r.database == A && r.schema == DBO),
        "{hit:?}"
    );
    let columns = f.pool.columns(id, A, DBO, "item").await.unwrap();
    assert_eq!(columns.len(), 4);
    assert!(columns[0].primary_key && !columns[1].nullable);
    assert_eq!(columns[1].type_name, "nvarchar(20)");
    f.pool.tab_close(&tab.id);
}

/// GO 分开的批次、变量、多个结果集，以及消息的顺序。
async fn batches(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "DECLARE @n INT = 1;\nPRINT N'甲';\nSELECT @n AS a;\nRAISERROR(N'乙', 0, 1) WITH NOWAIT;\nSELECT 2 AS b UNION ALL SELECT 3;\n\
         GO\nSELECT 'GO\nGO' AS c; /* \nGO\n */\ngo",
    )
    .await;
    assert_eq!(of_type(&ev, "columns").len(), 3, "{ev:?}");
    let order: Vec<&str> = ev
        .iter()
        .filter_map(|e| match e["type"].as_str().unwrap() {
            "message" => Some(if e["text"].as_str().unwrap().contains('甲') {
                "甲"
            } else {
                "乙"
            }),
            "columns" => Some("结果"),
            _ => None,
        })
        .collect();
    assert_eq!(order[..4], ["甲", "结果", "乙", "结果"], "{ev:?}");

    // GO n 重复执行。
    ok(
        f,
        &tab,
        "CREATE TABLE go_t (id INT IDENTITY(1, 1));\nGO\nINSERT INTO go_t DEFAULT VALUES;\nGO 3",
    )
    .await;
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM go_t").await,
        json!(["3"])
    );
    // USE 之后跟随当前库。
    let ev = ok(f, &tab, "USE rd_b;\nGO\nSELECT DB_NAME()").await;
    assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], B);
    ok(f, &tab, "USE rd_a;\nGO\nDROP TABLE go_t").await;
    f.pool.tab_close(&tab.id);
}

/// 各种类型读出来的文本，能原样写回去。
async fn types(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let long = "长文本😀'x".repeat(3000);
    ok(
        f,
        &tab,
        &format!(
            "CREATE TABLE ty (id INT PRIMARY KEY, n DECIMAL(38, 3), f FLOAT, re REAL, m MONEY, sm SMALLMONEY, d DATE, \
               dt DATETIME, d2 DATETIME2(7), sd SMALLDATETIME, tz DATETIMEOFFSET(3), tm TIME(2), g UNIQUEIDENTIFIER, bt BIT, \
               c CHAR(5), nc NCHAR(3), nv NVARCHAR(MAX), b VARBINARY(MAX), x XML, h HIERARCHYID, v SQL_VARIANT, rv ROWVERSION, \
               geo GEOGRAPHY);\n\
             INSERT INTO ty (id, n, f, re, m, sm, d, dt, d2, sd, tz, tm, g, bt, c, nc, nv, b, x, h, v, geo) VALUES \
               (1, 12345678901234567890123456789012345.678, 1.5, 0.1, -922337203685477.5808, 1.25, '0001-01-01', \
                '2024-01-02 03:04:05.997', '9999-12-31 23:59:59.9999999', '2024-01-02 03:04', '2024-01-02 03:04:05.678 +08:00', \
                '03:04:05.67', '6F9619FF-8B86-D011-B42D-00C04FC964FF', 1, 'ab', N'国', N'{}', 0x00FF, '<a>1</a>', '/1/2/', \
                CAST(12.50 AS DECIMAL(5, 2)), geography::Point(10, 20, 4326));",
            long.replace('\'', "''")
        ),
    )
    .await;
    let r = first(f, &tab, "SELECT * FROM ty WHERE id = 1").await;
    for (i, want) in [
        (1, "12345678901234567890123456789012345.678"),
        (2, "1.5"),
        (3, "0.1"),
        (4, "-922337203685477.5808"),
        (5, "1.2500"),
        (6, "0001-01-01"),
        (7, "2024-01-02 03:04:05.997"),
        (8, "9999-12-31 23:59:59.9999999"),
        (10, "2024-01-02 03:04:05.678 +08:00"),
        (11, "03:04:05.67"),
        (13, "1"),
        (14, "ab   "),
        (18, "<a>1</a>"),
        (19, "/1/2/"),
        (20, "12.50"),
    ] {
        assert_eq!(r[i], want, "第 {i} 列：{r}");
    }
    assert_eq!(
        r[12].as_str().unwrap().to_uppercase(),
        "6F9619FF-8B86-D011-B42D-00C04FC964FF"
    );
    assert_eq!(r[16], long);
    assert!(r[22].as_str().unwrap().contains("POINT"), "{r}");
    let lit = |i: usize| format!("N'{}'", r[i].as_str().unwrap().replace('\'', "''"));
    ok(
        f,
        &tab,
        &format!(
            "INSERT INTO ty (id, n, f, re, m, d, dt, d2, sd, tz, tm, g, bt, nv, x, h) VALUES (2, {})",
            [1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 16, 18, 19]
                .map(lit)
                .join(", ")
        ),
    )
    .await;
    let r2 = first(f, &tab, "SELECT * FROM ty WHERE id = 2").await;
    for i in [1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 16, 18, 19] {
        assert_eq!(r[i], r2[i], "第 {i} 列");
    }
    f.pool.tab_close(&tab.id);
}

fn edits(table: &str, changes: Value, returning: &[&str]) -> EditReq {
    serde_json::from_value(json!({
        "database": A, "schema": DBO, "table": table, "changes": changes, "returning": returning,
    }))
    .unwrap()
}

async fn edit_rows(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE ed (id INT IDENTITY(1, 1) PRIMARY KEY, code VARCHAR(10), name NVARCHAR(50), \
           at DATETIME2(0) DEFAULT SYSDATETIME(), rv ROWVERSION);\n\
         CREATE UNIQUE INDEX uq_ed ON ed (code) WHERE code IS NOT NULL;\n\
         INSERT INTO ed (code, name) VALUES ('a', 'one'), ('b', NULL);",
    )
    .await;
    let meta = f.pool.table_meta(id, A, DBO, "ed").await.unwrap();
    assert_eq!(meta.key, ["id"]);
    let text = |v: &str| json!({ "t": "text", "v": v });
    let req = edits(
        "ed",
        json!([
            { "op": "update", "key": [{ "column": "id", "value": "1" }], "set": [{ "column": "name", "value": text("a'b\\中😀") }] },
            { "op": "insert", "values": [{ "column": "code", "value": text("c") }, { "column": "at", "value": text("2024-01-02 03:04:05") }] },
            { "op": "insert", "values": [{ "column": "id", "value": text("20") }, { "column": "code", "value": text("d") }] },
            { "op": "insert", "values": [{ "column": "code", "value": { "t": "default" } }] },
            { "op": "delete", "key": [{ "column": "id", "value": "2" }] },
        ]),
        &["id"],
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    let ids: Vec<&str> = r
        .inserted
        .iter()
        .map(|r| r.as_ref().unwrap()[0].as_text().unwrap())
        .collect();
    assert_eq!(ids, ["3", "20", "21"]);
    let all = "SELECT name, code FROM ed ORDER BY id";
    assert_eq!(
        all_rows(f, &tab, all).await,
        [
            json!(["a'b\\中😀", "a"]),
            json!([null, "c"]),
            json!([null, "d"]),
            json!([null, null])
        ]
    );
    // 行不存在、唯一键重复时整体回滚。
    for (changes, code) in [
        (
            json!([
                { "op": "delete", "key": [{ "column": "id", "value": "1" }] },
                { "op": "update", "key": [{ "column": "id", "value": "99" }], "set": [{ "column": "name", "value": text("x") }] },
            ]),
            500003,
        ),
        (
            json!([
                { "op": "update", "key": [{ "column": "id", "value": "1" }], "set": [{ "column": "name", "value": text("x") }] },
                { "op": "insert", "values": [{ "column": "code", "value": text("a") }] },
            ]),
            500004,
        ),
    ] {
        let e = edit::apply(&f.pool, &f.queries, &tab, &edits("ed", changes, &[]), false)
            .await
            .unwrap_err();
        assert_eq!(e.code, code, "{e}");
        assert_eq!(first(f, &tab, all).await, json!(["a'b\\中😀", "a"]));
    }
    // IDENTITY_INSERT 已经关掉。
    ok(f, &tab, "INSERT INTO ed (code) VALUES ('z')").await;

    // 查询结果来自一张表并带着键时可以编辑。
    let ev = ok(f, &tab, "SELECT e.id, e.name AS n FROM ed e WHERE id < 100").await;
    let cols = &of_type(&ev, "columns")[0]["columns"];
    assert_eq!(cols[1]["source"]["table"], "ed", "{cols}");
    assert_eq!(cols[1]["source"]["column"], "name", "{cols}");

    // 表上有触发器时也能取回新行的键。
    ok(
        f,
        &tab,
        "CREATE TRIGGER trg_ed ON ed AFTER INSERT AS SET NOCOUNT ON; UPDATE ed SET name = 't' WHERE id IN (SELECT id FROM inserted);",
    )
    .await;
    let req = edits(
        "ed",
        json!([{ "op": "insert", "values": [{ "column": "code", "value": text("trg") }] }]),
        &["id", "name"],
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert!(r.inserted[0].is_some(), "{r:?}");
    // 触发器里的语句影响多行时，仍然按修改语句自己的行数检查。
    ok(
        f,
        &tab,
        "CREATE TRIGGER trg_ed2 ON ed AFTER UPDATE AS UPDATE ed SET at = at;",
    )
    .await;
    let rename = |id: &str| json!({ "op": "update", "key": [{ "column": "id", "value": id }], "set": [{ "column": "name", "value": text("y") }] });
    let req = edits("ed", json!([rename("1"), rename("3")]), &[]);
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!((r.statements, r.requests), (2, 1));
    ok(f, &tab, "DROP TABLE ed").await;
    super::batch_updates(f, &tab, A, DBO).await;
    f.pool.tab_close(&tab.id);
}

async fn transactions(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, "CREATE TABLE tx (id INT PRIMARY KEY)").await;
    let count = "SELECT COUNT(*) FROM tx";
    let ev = f
        .run_with(&tab.id, "INSERT INTO tx VALUES (1)", true, 10)
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    let ev = f.run_with(&tab.id, "ROLLBACK", true, 10).await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    assert_eq!(first(f, &tab, count).await, json!(["0"]));
    let ev = f
        .run_with(&tab.id, "INSERT INTO tx VALUES (2);\nGO\nCOMMIT", true, 10)
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    assert_eq!(first(f, &tab, count).await, json!(["1"]));
    // DDL 不会提交事务。
    f.run_with(&tab.id, "CREATE TABLE tx2 (id INT)", true, 10)
        .await;
    f.run_with(&tab.id, "ROLLBACK", true, 10).await;
    assert_eq!(
        first(f, &tab, "SELECT OBJECT_ID('tx2')").await,
        json!([null])
    );
    // 批量执行：出错时继续。
    let script: String = (1..30)
        .map(|i| format!("INSERT INTO tx VALUES ({i});\n"))
        .collect();
    for (batch, no_auto) in [(false, false), (true, false), (true, true)] {
        ok(f, &tab, "DELETE FROM tx WHERE id <> 2").await;
        let opts: BulkOpts = serde_json::from_value(
            json!({ "continueOnError": true, "batch": batch, "noAutocommit": no_auto }),
        )
        .unwrap();
        f.run_bulk(&tab.id, &script, false, opts).await;
        assert_eq!(
            first(f, &tab, count).await,
            json!(["29"]),
            "batch={batch} noAutocommit={no_auto}"
        );
    }
    ok(f, &tab, "DROP TABLE tx").await;
    f.pool.tab_close(&tab.id);
}

pub async fn object_op(f: &Fixture, id: &str, op: Value) -> rain_data::error::ApiResult<()> {
    let req: ObjectReq =
        serde_json::from_value(json!({ "database": A, "schema": DBO, "op": op })).unwrap();
    object::run(&f.pool, id, &req).await.map(|_| ())
}

async fn objects(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE par (id INT PRIMARY KEY);\n\
         CREATE TABLE src (id INT IDENTITY(5, 2) PRIMARY KEY, name NVARCHAR(20) NOT NULL, name_len AS (LEN(name)), pid INT, \
           CONSTRAINT ck_src CHECK (pid > 0), CONSTRAINT fk_src FOREIGN KEY (pid) REFERENCES par (id) ON DELETE SET NULL ON UPDATE CASCADE);\n\
         CREATE INDEX idx_src ON src (name DESC) INCLUDE (pid) WHERE pid IS NOT NULL;\n\
         EXEC sp_addextendedproperty 'MS_Description', N'源表', 'SCHEMA', 'dbo', 'TABLE', 'src';\n\
         EXEC sp_addextendedproperty 'MS_Description', N'名''称', 'SCHEMA', 'dbo', 'TABLE', 'src', 'COLUMN', 'name';\nGO\n\
         CREATE VIEW v_src AS SELECT id, name FROM src;\nGO\n\
         CREATE SEQUENCE seq_x AS INT START WITH 10;\nGO\n\
         CREATE TRIGGER trg_src ON src AFTER INSERT AS SET NOCOUNT ON;\nGO\n\
         CREATE FUNCTION f_add(@a INT, @b INT) RETURNS INT AS BEGIN RETURN @a + @b; END;\nGO\n\
         CREATE PROCEDURE p_out @x INT AS PRINT @x;\nGO\n\
         CREATE TYPE ty_src AS TABLE (id INT);\nGO\n\
         CREATE SYNONYM syn_src FOR dbo.src;\nGO\n\
         INSERT INTO src (name) VALUES (N'a'), (N'bb');",
    )
    .await;
    let list = f.pool.objects(id, A, DBO).await.unwrap();
    for (name, kind) in [
        ("src", ObjectKind::Table),
        ("v_src", ObjectKind::View),
        ("seq_x", ObjectKind::Sequence),
        ("trg_src", ObjectKind::Trigger),
        ("f_add", ObjectKind::Function),
        ("p_out", ObjectKind::Procedure),
        ("ty_src", ObjectKind::Type),
        ("syn_src", ObjectKind::Synonym),
    ] {
        let o: Vec<_> = list.iter().filter(|o| o.name == name).collect();
        assert_eq!(o.len(), 1, "{name}: {list:?}");
        assert_eq!(o[0].kind, kind);
        let mut r = obj(kind, name);
        r.table = o[0].table.clone();
        let sql = f.pool.ddl(id, A, DBO, &r).await.unwrap();
        assert!(
            sql.to_uppercase().contains("CREATE") && sql.contains(name),
            "{name}: {sql}"
        );
    }
    let stats = f.pool.table_stats(id, A, DBO).await.unwrap();
    assert!(
        stats
            .iter()
            .any(|s| s.name == "src" && s.data_size.is_some()),
        "{stats:?}"
    );
    let src = f.pool.table_def(id, A, DBO, "src").await.unwrap().unwrap();
    assert_eq!(src.columns[0].identity.replace(' ', ""), "5,2");
    assert_eq!(src.columns[1].comment, "名'称");
    assert_eq!(src.comment, "源表");
    assert!(!src.columns[2].generated.is_empty(), "{src:?}");
    assert_eq!(src.checks.len(), 1);
    let fk = &src.foreign_keys[0];
    assert_eq!(
        (
            fk.ref_table.as_str(),
            fk.on_delete.as_str(),
            fk.on_update.as_str()
        ),
        ("par", "SET NULL", "CASCADE")
    );
    assert_eq!(src.indexes.len(), 1, "{:?}", src.indexes);
    assert!(src.indexes[0].columns[0].desc);

    // 复制、改名、清空、删除。
    let op = |v: Value| object_op(f, id, v);
    op(json!({ "type": "copy", "name": "src", "to": "src_copy", "data": true }))
        .await
        .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*), MAX(id) FROM src_copy").await,
        json!(["2", "7"])
    );
    ok(f, &tab, "INSERT INTO src_copy (name) VALUES ('new')").await;
    assert_eq!(
        first(f, &tab, "SELECT MAX(id) FROM src_copy").await,
        json!(["9"])
    );
    op(json!({ "type": "rename", "name": "src_copy", "to": "Src ]2" }))
        .await
        .unwrap();
    op(json!({ "type": "truncate", "name": "Src ]2" }))
        .await
        .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM [Src ]]2]").await,
        json!(["0"])
    );
    for (kind, name, table) in [
        ("table", "Src ]2", ""),
        ("synonym", "syn_src", ""),
        ("type", "ty_src", ""),
        ("trigger", "trg_src", "src"),
        ("sequence", "seq_x", ""),
        ("view", "v_src", ""),
        ("function", "f_add", ""),
        ("procedure", "p_out", ""),
        ("table", "src", ""),
        ("table", "par", ""),
    ] {
        op(json!({ "type": "drop", "obj": { "kind": kind, "name": name, "table": table } }))
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    f.pool.tab_close(&tab.id);
}

/// 函数和存储过程的新建、修改和执行；保存失败时原来的定义不变。
async fn routines(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let req = |original: Option<ObjRef>, source: &str| RoutineReq {
        database: A.into(),
        schema: DBO.into(),
        original,
        source: source.into(),
    };
    for kind in [ObjectKind::Function, ObjectKind::Procedure] {
        let source = routine::template(DbKind::Mssql, A, DBO, kind, "").unwrap();
        let saved = routine::save(&f.pool, id, &req(None, &source))
            .await
            .unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert_eq!(saved.obj.kind, kind);
        object_op(
            f,
            id,
            json!({ "type": "drop", "obj": { "kind": kind, "name": saved.obj.name } }),
        )
        .await
        .unwrap();
    }
    let source = "CREATE PROCEDURE dbo.e_proc @a INT, @b INT OUTPUT, @c NVARCHAR(10) = N'默认' AS\nBEGIN\n  SELECT @c AS c;\n  SELECT 2 AS d;\n  SET @b = @a * 2;\n  RETURN 7;\nEND";
    let saved = routine::save(&f.pool, id, &req(None, source))
        .await
        .unwrap();
    let def = routine::load(&f.pool, id, A, DBO, &saved.obj)
        .await
        .unwrap();
    assert_eq!(def.params.len(), 3, "{def:?}");
    let sql = routine::call_sql(
        DbKind::Mssql,
        &CallReq {
            database: A.into(),
            schema: DBO.into(),
            kind: saved.obj.kind,
            package: String::new(),
            name: saved.obj.name.clone(),
            pipelined: false,
            params: def.params.clone(),
            values: ["5", "", "N'中'"].map(String::from).to_vec(),
        },
    )
    .unwrap();
    let ev = ok(f, &tab, &sql).await;
    let all = format!("{:?}", of_type(&ev, "rows"));
    for v in ["中", "10", "7"] {
        assert!(all.contains(v), "{v}: {all}\n{sql}");
    }
    let broken = def.source.replace("@a * 2", "@a *");
    assert!(
        routine::save(&f.pool, id, &req(Some(saved.obj.clone()), &broken))
            .await
            .is_err()
    );
    let now = routine::load(&f.pool, id, A, DBO, &saved.obj)
        .await
        .unwrap();
    assert_eq!(now.source, def.source);
    let edited = def.source.replace("@a * 2", "@a * 3");
    routine::save(&f.pool, id, &req(Some(saved.obj), &edited))
        .await
        .unwrap();
    let ev = ok(f, &tab, &sql).await;
    assert!(format!("{:?}", of_type(&ev, "rows")).contains("15"));
    ok(f, &tab, "DROP PROCEDURE e_proc").await;
    f.pool.tab_close(&tab.id);
}

/// 只读连接：写入、过程调用在执行前就被拒绝。
async fn readonly(f: &Fixture, server: &Server, writable: &str) {
    let mut c = server.conn("sa", &admin_password());
    c.read_only = true;
    let id = f.save(c);
    let tab = tab_on(f, &id, A).await;
    for sql in [
        "INSERT INTO item VALUES (9, 'x', 1, NULL)",
        "UPDATE item SET name = 'x'",
        "DELETE FROM item",
        "SELECT 1; DELETE FROM item",
        "DECLARE @a INT = 1; UPDATE item SET name = 'x' WHERE id = @a",
        "WITH c AS (SELECT * FROM item) DELETE FROM c",
        "MERGE item AS t USING (SELECT 1 AS id) s ON t.id = s.id WHEN MATCHED THEN DELETE;",
        "SELECT * INTO item2 FROM item",
        "CREATE TABLE ro (id INT)",
        "DROP TABLE item",
        "TRUNCATE TABLE item",
        "EXEC sp_who",
        "sp_who",
        "IF 1 = 1 DELETE FROM item",
        "BEGIN TRAN",
        "SELECT NEXT VALUE FOR nosuch",
        "SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'DELETE FROM item')",
        "GRANT SELECT ON item TO public",
        "BACKUP DATABASE rd_a TO DISK = 'x'",
        "DBCC FREEPROCCACHE",
        "SELECT 1\nGO\nDELETE FROM item",
    ] {
        let ev = f.run(&tab.id, sql, 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{sql}: {ev:?}");
    }
    ok(
        f,
        &tab,
        "WITH c AS (SELECT * FROM item) SELECT * FROM c;\nDECLARE @a INT = 1; SELECT @a",
    )
    .await;
    f.pool.tab_close(&tab.id);
    f.pool.close(&id);
    let tab = tab_on(f, writable, A).await;
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM item").await,
        json!(["3"])
    );
    f.pool.tab_close(&tab.id);
}

async fn lint_and_plan(f: &Fixture, id: &str) {
    let info = f.pool.lint_info(id, A).await.unwrap();
    let svc = LintService::default();
    svc.set(id, A, DbKind::Mssql, &info);
    let keys = |sql: &str| -> Vec<&'static str> {
        let req = LintReq {
            kind: DbKind::Mssql,
            sql: sql.into(),
            conn_id: Some(id.into()),
            database: A.into(),
            mode: LintMode::Full,
            columns: [(
                "item".to_string(),
                ["id", "name", "price", "data"].map(String::from).to_vec(),
            )]
            .into(),
            columns_schema: DBO.into(),
            other_columns: Vec::new(),
            loose: false,
        };
        svc.lint(&req).into_iter().map(|d| d.message.i18n).collect()
    };
    for sql in [
        "SELECT TOP (1) i.id FROM item i WHERE price > 1",
        "SELECT id FROM dbo.item ORDER BY id OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY",
        "SELECT [id], N'中' FROM [dbo].[item] WITH (NOLOCK)",
        "DECLARE @t TABLE (id INT); INSERT INTO @t VALUES (1); SELECT * FROM @t",
        "SELECT * INTO #t FROM item; SELECT * FROM #t",
        "SELECT * FROM sys.tables",
        "SELECT * FROM item FOR JSON PATH",
        "SELECT i.id, x.v FROM item i CROSS APPLY (SELECT i.id AS v) x",
        "EXEC sp_who",
        "SELECT 1\nGO 2\nSELECT 2",
    ] {
        assert!(keys(sql).is_empty(), "{sql}: {:?}", keys(sql));
    }
    assert_eq!(keys("SELECT nme FROM item"), ["lint.unknownColumnBare"]);
    assert_eq!(keys("SELECT * FROM no_such_table"), ["lint.unknownTable"]);

    let tab = tab_on(f, id, A).await;
    let plan = f
        .queries
        .explain(&tab, "SELECT * FROM item WHERE id = 1", 0)
        .await
        .unwrap();
    assert!(!plan.nodes.is_empty(), "{plan:?}");
    // 看完执行计划后，会话恢复成正常执行。
    assert_eq!(first(f, &tab, "SELECT 1").await, json!(["1"]));
    f.pool.tab_close(&tab.id);
}

async fn import_export(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE imp (id INT IDENTITY(1, 1) PRIMARY KEY, name NVARCHAR(50), at DATETIME2(0), note NVARCHAR(MAX))",
    )
    .await;
    let dir = f.dir.join("mssql");
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("in.csv");
    let long = "长".repeat(5000);
    std::fs::write(
        &csv,
        format!("id,name,at,note\n1,一,2024-01-02 03:04:05,{long}\n2,b,,x\n"),
    )
    .unwrap();
    let req = |mode: &str| {
        let map: Vec<Value> = ["id", "name", "at", "note"]
            .iter()
            .enumerate()
            .map(|(i, c)| json!({ "source": i, "target": c }))
            .collect();
        json!({
            "connId": id, "database": A, "schema": DBO, "path": csv,
            "source": { "format": "csv", "header": true }, "table": "imp", "columns": map,
            "mode": mode, "key": ["id"], "emptyAsNull": true,
        })
    };
    let r = import_data(f, req("append")).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 0), "{:?}", r.log);
    assert_eq!(
        first(f, &tab, "SELECT LEN(note), at FROM imp WHERE id = 1").await,
        json!(["5000", "2024-01-02 03:04:05"])
    );
    std::fs::write(&csv, "id,name,at,note\n2,改,,y\n3,新,,z\n").unwrap();
    let r = import_data(f, req("upsert")).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 0), "{:?}", r.log);
    let names = "SELECT name FROM imp ORDER BY id";
    assert_eq!(
        all_rows(f, &tab, names).await,
        [json!(["一"]), json!(["改"]), json!(["新"])]
    );
    // 转换不了的值只跳过那一行。
    std::fs::write(
        &csv,
        "id,name,at,note\n7,七,2024-01-02,a\n8,八,not a date,b\n9,九,,c\n",
    )
    .unwrap();
    let mut bad = req("append");
    bad["continueOnError"] = json!(true);
    let r = import_data(f, bad).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 1), "{:?}", r.log);
    std::fs::write(&csv, "id,name,at,note\n3,三,,z\n").unwrap();
    let r = import_data(f, req("replace")).await.unwrap();
    assert_eq!((r.imported, r.errors), (1, 0), "{:?}", r.log);
    assert_eq!(all_rows(f, &tab, names).await, [json!(["三"])]);
    ok(
        f,
        &tab,
        "INSERT INTO imp (name) VALUES ('next'); DROP TABLE imp",
    )
    .await;
    f.pool.tab_close(&tab.id);
}

/// 删除模式里的全部对象，有依赖的多删几遍。
pub async fn clear(f: &Fixture, id: &str, database: &str) {
    let tab = tab_on(f, id, database).await;
    for _ in 0..5 {
        for o in f.pool.objects(id, database, DBO).await.unwrap() {
            let what = match o.kind {
                ObjectKind::Table => "TABLE",
                ObjectKind::View => "VIEW",
                ObjectKind::Sequence => "SEQUENCE",
                ObjectKind::Function => "FUNCTION",
                ObjectKind::Procedure => "PROCEDURE",
                ObjectKind::Trigger => "TRIGGER",
                ObjectKind::Type => "TYPE",
                ObjectKind::Synonym => "SYNONYM",
                _ => continue,
            };
            f.run(
                &tab.id,
                &format!("DROP {what} [dbo].[{}]", o.name.replace(']', "]]")),
                1,
            )
            .await;
        }
    }
    let rest = f.pool.objects(id, database, DBO).await.unwrap();
    assert!(rest.is_empty(), "{rest:?}");
    f.pool.tab_close(&tab.id);
}

/// 建一套有各种对象的结构和数据。
pub const SAMPLE: &str = "\
CREATE TYPE m_code FROM NVARCHAR(10) NOT NULL;
GO
CREATE SEQUENCE m_seq AS BIGINT START WITH 100 INCREMENT BY 5;
CREATE TABLE m_parent (id INT IDENTITY(1, 1) CONSTRAINT pk_m_parent PRIMARY KEY, name NVARCHAR(50) CONSTRAINT df_m_name DEFAULT N'x' NOT NULL,
  note NVARCHAR(MAX), data VARBINARY(MAX), at DATETIME2(3), tz DATETIMEOFFSET(0), empty VARCHAR(10), g UNIQUEIDENTIFIER, total AS (LEN(name)) PERSISTED);
CREATE TABLE m_child (id INT NOT NULL, parent_id INT CONSTRAINT fk_m_child REFERENCES m_parent (id) ON DELETE CASCADE, qty DECIMAL(10,2),
  code m_code CONSTRAINT df_m_code DEFAULT 'c', CONSTRAINT pk_m_child PRIMARY KEY NONCLUSTERED (id), CONSTRAINT ck_m_qty CHECK (qty >= 0));
CREATE CLUSTERED INDEX cx_m_child ON m_child (parent_id);
CREATE INDEX idx_m_qty ON m_child (qty DESC) INCLUDE (code) WHERE qty IS NOT NULL;
EXEC sp_addextendedproperty 'MS_Description', N'父''表', 'SCHEMA', 'dbo', 'TABLE', 'm_parent';
EXEC sp_addextendedproperty 'MS_Description', N'名称', 'SCHEMA', 'dbo', 'TABLE', 'm_parent', 'COLUMN', 'name';
INSERT INTO m_parent (name, note, data, at, tz, empty, g) VALUES (N'a''b\\c', N'中文😀', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', '', '6F9619FF-8B86-D011-B42D-00C04FC964FF');
INSERT INTO m_parent (name) VALUES ('x');
INSERT INTO m_child (id, parent_id, qty) VALUES (10, 1, 1.5), (11, 2, NULL);
GO
CREATE VIEW m_vb AS SELECT c.id, p.name FROM dbo.m_child c JOIN dbo.m_parent p ON p.id = c.parent_id;
GO
CREATE VIEW m_va AS SELECT id FROM dbo.m_vb;
GO
CREATE FUNCTION m_fn(@x INT) RETURNS INT AS
BEGIN
  DECLARE @n INT;
  SELECT @n = COUNT(*) FROM dbo.m_va;
  RETURN @x + @n;
END;
GO
CREATE PROCEDURE m_pr @x INT AS
BEGIN
  SELECT dbo.m_fn(@x);
END;
GO
CREATE TRIGGER m_trg ON m_child AFTER INSERT AS
BEGIN
  SET NOCOUNT ON;
  UPDATE c SET qty = ISNULL(c.qty, 0) FROM dbo.m_child c JOIN inserted i ON i.id = c.id;
END;
GO
CREATE SYNONYM m_syn FOR dbo.m_child;
GO
";

pub const SAMPLE_UNITS: &str = "SELECT dbo.m_fn(1), (SELECT COUNT(*) FROM m_syn)";

pub const SAMPLE_ROWS: &str = "SELECT p.id, p.name, p.note, p.data, p.at, p.tz, p.empty, p.g, p.total, c.id, c.qty, c.code \
     FROM m_parent p LEFT JOIN m_child c ON c.parent_id = p.id ORDER BY p.id";

async fn dump_restore(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let units = first(f, &tab, SAMPLE_UNITS).await;
    let path = f.dir.join("mssql-dump.sql");
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(json!({
        "connId": id, "database": A, "schema": DBO, "path": path, "content": "both", "drop": true,
    }))
    .unwrap();
    let d = dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    assert_eq!(d.rows, 4);
    let sql = std::fs::read_to_string(&path).unwrap();
    // 还原两次：第二次先删除已有的对象。
    for _ in 0..2 {
        let r = run_file(f, id, B, &path, false).await;
        assert_eq!(r.errors, 0, "{:?}\n{sql}", r.log);
    }
    let other = tab_on(f, id, B).await;
    assert_eq!(all_rows(f, &other, SAMPLE_ROWS).await, want);
    assert_eq!(first(f, &other, SAMPLE_UNITS).await, units);
    ok(f, &other, "INSERT INTO m_parent (name) VALUES ('n')").await;
    assert_eq!(
        first(f, &other, "SELECT MAX(id) FROM m_parent").await,
        json!(["3"])
    );
    f.pool.tab_close(&tab.id);
    f.pool.tab_close(&other.id);
}
