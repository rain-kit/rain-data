//! Oracle 的完整流程。需要 Oracle Instant Client：目录用 RAIN_DATA_ORACLE_CLIENT 指定，没设置时由系统查找，找不到时跳过。
//! 数据库用 tests/docker/compose.yaml 的 oracle profile；设置 RAIN_DATA_ORACLE（主机:端口/服务名）时用已有的数据库，
//! 用户是 system，密码取 RAIN_DATA_ORACLE_PASSWORD。会新建并删除 RD_A、RD_B、RD_LIMITED 三个用户。

use rain_data::core::db::{OracleOptions, oracle};
use serde_json::json;

use super::*;

const PROJECT: &[&str] = &["-p", "rain-data-it-oracle", "--profile", "oracle"];
pub const USER_PASSWORD: &str = "Rain_123";
pub const A: &str = "RD_A";
pub const B: &str = "RD_B";

#[test]
fn oracle_server() {
    let dir = std::env::var("RAIN_DATA_ORACLE_CLIENT").unwrap_or_default();
    if let Err(e) = oracle::client_version(&dir) {
        // CI 上指定了目录就必须能用。
        assert!(dir.is_empty(), "{}", e.message);
        eprintln!("没有 Oracle Instant Client，跳过 Oracle 测试");
        return;
    }
    if std::env::var_os("RAIN_DATA_ORACLE").is_none() && !docker_available() {
        eprintln!("没有 docker，跳过 Oracle 测试");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("oracle_server".into())
        .stack_size(8 << 20)
        .spawn(move || rt.block_on(body(dir)))
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

pub struct Server {
    host: String,
    port: u16,
    service: String,
    client_dir: String,
}

impl Server {
    pub fn conn(&self, user: &str, password: &str) -> Connection {
        Connection {
            kind: DbKind::Oracle,
            host: self.host.clone(),
            port: self.port,
            user: user.into(),
            password: password.into(),
            save_password: true,
            oracle: OracleOptions {
                service: self.service.clone(),
                client_dir: self.client_dir.clone(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

async fn body(client_dir: String) {
    let given = std::env::var("RAIN_DATA_ORACLE").ok();
    let docker = docker_available();
    let containers = docker.then(|| {
        let mut services = vec!["mysql", "postgres"];
        if given.is_none() {
            services.extend(["oracle", "ssh"]);
        }
        Containers::start(PROJECT, &services)
    });
    let server = match &given {
        Some(addr) => {
            let (addr, service) = addr.split_once('/').expect("主机:端口/服务名");
            let (host, port) = addr.rsplit_once(':').expect("主机:端口/服务名");
            Server {
                host: host.into(),
                port: port.parse().unwrap(),
                service: service.into(),
                client_dir,
            }
        }
        None => Server {
            host: "127.0.0.1".into(),
            port: containers.as_ref().unwrap().port("oracle", "1521"),
            service: "FREEPDB1".into(),
            client_dir,
        },
    };
    let password =
        std::env::var("RAIN_DATA_ORACLE_PASSWORD").unwrap_or_else(|_| USER_PASSWORD.into());
    let f = Fixture::new();
    let admin = f.save(server.conn("system", &password));
    // 加密的监听只在 compose 的容器里有。
    if let (None, Some(c)) = (&given, &containers) {
        oracle_tls::run(&f, &server, &password, c).await;
    }
    setup_users(&f, &admin).await;

    let id = f.save(server.conn(A, USER_PASSWORD));
    login_errors(&f, &server).await;
    query(&f, &id).await;
    types(&f, &id).await;
    special(&f, &id).await;
    plsql(&f, &id).await;
    let mut ro = server.conn(A, USER_PASSWORD);
    ro.read_only = true;
    oracle_units::run(&f, &id, &f.save(ro)).await;
    edit_rows(&f, &id).await;
    transactions(&f, &id).await;
    objects(&f, &id).await;
    design_table(&f, &id).await;
    views(&f, &id).await;
    lint_and_plan(&f, &id).await;
    import_export(&f, &id).await;
    dump_restore(&f, &id).await;
    sync_structure(&f, &id).await;
    sync_data(&f, &id).await;
    transfers(&f, &id, containers.as_ref()).await;
    oracle_partitions::run(&f, &id).await;
    oracle_monitor::run(&f, &id).await;
    oracle_users::run(&f, &admin, &server, &password).await;
    oracle_jobs::run(&f, &id, &server).await;
    limited_user(&f, &server).await;
    readonly(&f, &server, &id).await;
    cancel_long_query(
        &f,
        &id,
        A,
        "SELECT COUNT(*) FROM all_objects a, all_objects b, all_objects c",
    )
    .await;
    f.pool.close(&id);

    for u in [A, B, "RD_LIMITED"] {
        drop_user(&f, &admin, u).await;
    }
    f.pool.close(&admin);
}

pub async fn ok(f: &Fixture, tab: &Tab, sql: &str) -> Vec<Value> {
    let ev = f.run(&tab.id, sql, 1000).await;
    assert!(
        of_type(&ev, "error").is_empty(),
        "{}\n{ev:?}",
        sql.chars().take(2000).collect::<String>()
    );
    ev
}

pub async fn first(f: &Fixture, tab: &Tab, sql: &str) -> Value {
    all_rows(f, tab, sql)
        .await
        .first()
        .cloned()
        .unwrap_or(Value::Null)
}

pub async fn tab_on(f: &Fixture, id: &str, database: &str) -> Arc<Tab> {
    f.pool.open(id, None).await.unwrap();
    f.pool.tab_open(id, database).await.unwrap()
}

async fn drop_user(f: &Fixture, admin: &str, user: &str) {
    let tab = tab_on(f, admin, "").await;
    let sql = format!(
        "BEGIN EXECUTE IMMEDIATE 'DROP USER {user} CASCADE'; \
         EXCEPTION WHEN OTHERS THEN IF SQLCODE != -1918 THEN RAISE; END IF; END;"
    );
    ok(f, &tab, &sql).await;
    f.pool.tab_close(&tab.id);
}

async fn setup_users(f: &Fixture, admin: &str) {
    for u in [A, B, "RD_LIMITED"] {
        drop_user(f, admin, u).await;
    }
    let tab = tab_on(f, admin, "").await;
    for u in [A, B, "RD_LIMITED"] {
        ok(
            f,
            &tab,
            &format!(
                "CREATE USER {u} IDENTIFIED BY \"{USER_PASSWORD}\" QUOTA UNLIMITED ON USERS;\n\
                 GRANT CREATE SESSION TO {u}"
            ),
        )
        .await;
    }
    ok(f, &tab, "GRANT DBA TO RD_A; GRANT DBA TO RD_B").await;
    f.pool.tab_close(&tab.id);
}

/// 删除模式里的全部对象。
pub async fn clear(f: &Fixture, id: &str, schema: &str) {
    let tab = tab_on(f, id, schema).await;
    let sql = format!(
        // 引用分区的父表要等子表删掉才能删，多删几遍。
        "BEGIN FOR i IN 1 .. 3 LOOP
  FOR o IN (SELECT object_type t, object_name n FROM all_objects WHERE owner = '{schema}'
            AND object_type IN ('MATERIALIZED VIEW', 'VIEW', 'TABLE', 'SEQUENCE', 'FUNCTION', 'PROCEDURE', 'PACKAGE',
                                'SYNONYM', 'TYPE')
            AND object_name NOT LIKE 'BIN$%' AND object_name NOT LIKE 'ISEQ$$%'
            ORDER BY DECODE(object_type, 'MATERIALIZED VIEW', 0, 'VIEW', 1, 'TYPE', 3, 2)) LOOP
    BEGIN
      EXECUTE IMMEDIATE 'DROP ' || o.t || ' \"{schema}\".\"' || o.n || '\"' ||
        CASE o.t WHEN 'TABLE' THEN ' CASCADE CONSTRAINTS PURGE' WHEN 'TYPE' THEN ' FORCE' END;
    EXCEPTION WHEN OTHERS THEN
      IF SQLCODE NOT IN (-942, -4043, -12003, -14656) THEN RAISE; END IF;
    END;
  END LOOP;
END LOOP; END;"
    );
    ok(f, &tab, &sql).await;
    f.pool.tab_close(&tab.id);
}

async fn login_errors(f: &Fixture, server: &Server) {
    let bad = f.save(server.conn(A, "wrong"));
    let e = f.pool.open(&bad, None).await.unwrap_err();
    assert_eq!(e.code, 300001, "{e}");
    let mut c = server.conn(A, USER_PASSWORD);
    c.oracle.service = "no_such_service".into();
    let e = f.pool.open(&f.save(c), None).await.unwrap_err();
    assert_eq!(e.code, 300001, "{e}");
}

/// 查询、多语句、分页、出错位置、中文、超过读取上限、快速打开、补全用的列。
async fn query(f: &Fixture, id: &str) {
    let info = f.pool.open(id, None).await.unwrap();
    assert!(
        info.server_version
            .starts_with(|c: char| c.is_ascii_digit()),
        "{info:?}"
    );
    assert!(info.databases.iter().any(|d| d == A), "{info:?}");
    assert!(f.pool.ping(id).await.unwrap().is_some());
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "CREATE TABLE item (id NUMBER(10) PRIMARY KEY, name VARCHAR2(20 CHAR) NOT NULL, price NUMBER(10,2), data BLOB);\n\
         INSERT INTO item VALUES (1, '苹果', 1.50, NULL), (2, 'pear', 2.25, NULL), (3, 'plum', NULL, NULL);\n\
         SELECT id, name, price FROM item ORDER BY id;",
    )
    .await;
    assert_eq!(of_type(&ev, "stmt").len(), 3);
    assert_eq!(of_type(&ev, "done")[1]["affected"], 3, "{ev:?}");
    assert_eq!(of_type(&ev, "columns")[0]["columns"][0]["name"], "ID");
    assert_eq!(of_type(&ev, "columns")[0]["columns"][0]["numeric"], true);
    let rows = &of_type(&ev, "rows")[0]["rows"];
    assert_eq!(rows[0], json!(["1", "苹果", "1.5"]));
    assert_eq!(rows[2][2], Value::Null);

    let sql = "SELECT 1 FROM dual; SELECT '中', nosuch FROM item; SELECT 2 FROM dual";
    let ev = f.run(&tab.id, sql, 100).await;
    assert_eq!(of_type(&ev, "stmt").len(), 2);
    let err = &of_type(&ev, "error")[0]["error"];
    let at = sql[..sql.find("nosuch").unwrap()].encode_utf16().count();
    assert_eq!(err["position"], at, "{err}");

    let ev = f
        .run(
            &tab.id,
            "SELECT LEVEL FROM dual CONNECT BY LEVEL <= 900",
            700,
        )
        .await;
    assert_eq!(row_count(&ev), 700);
    assert_eq!(of_type(&ev, "done")[0]["truncated"], true);

    let mut req = PageReq {
        database: A.into(),
        schema: String::new(),
        table: "ITEM".into(),
        page: 0,
        page_size: 2,
        sort: vec![Sort {
            column: "ID".into(),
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
    req.filter = "price > 2".into();
    assert_eq!(f.queries.count(&tab, &req).await.unwrap().count, 1);

    let hit = f.pool.relations(id, &[A.to_string()]).await.unwrap();
    assert!(
        hit.iter().any(|r| r.name == "ITEM" && r.database == A),
        "{hit:?}"
    );
    let columns = f.pool.columns(id, A, "", "ITEM").await.unwrap();
    assert_eq!(columns.len(), 4);
    assert!(columns[0].primary_key && !columns[1].nullable);
    assert_eq!(columns[1].type_name, "VARCHAR2(20 CHAR)");
    // 一个会话能访问其他模式。
    let other = tab_on(f, id, B).await;
    assert_eq!(
        first(
            f,
            &other,
            "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual"
        )
        .await,
        json!([B])
    );
    f.pool.tab_close(&other.id);
    f.pool.tab_close(&tab.id);
}

/// 各种类型的读取、写入和大字段。
async fn types(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE ty (id NUMBER PRIMARY KEY, n NUMBER, f BINARY_DOUBLE, d DATE, ts TIMESTAMP(3), \
           tz TIMESTAMP(3) WITH TIME ZONE, ltz TIMESTAMP(3) WITH LOCAL TIME ZONE, ds INTERVAL DAY TO SECOND, \
           ym INTERVAL YEAR TO MONTH, r RAW(16), c CHAR(5), nv NVARCHAR2(20), cl CLOB, b BLOB)",
    )
    .await;
    let long = "长文本'x".repeat(3000);
    let hex = "00FFA1".repeat(3000);
    ok(
        f,
        &tab,
        &format!(
            "INSERT INTO ty VALUES (1, 12345678901234567890.123, 1.5, '2024-01-02 03:04:05', '2024-01-02 03:04:05.678', \
             '2024-01-02 03:04:05.678 +08:00', '2024-01-02 03:04:05.678', '1 02:03:04.5', '1-2', HEXTORAW('00FF'), \
             'ab', '国家', '{}', HEXTORAW('{hex}'))",
            long.replace('\'', "''")
        ),
    )
    .await;
    // 只有日期的文本。
    ok(
        f,
        &tab,
        "INSERT INTO ty (id, d, ts) VALUES (2, '2024-05-06', '2024-05-06')",
    )
    .await;
    let r = first(f, &tab, "SELECT * FROM ty WHERE id = 1").await;
    assert_eq!(r[1], "12345678901234567890.123", "{r}");
    assert_eq!(r[2], "1.5");
    assert_eq!(r[3], "2024-01-02 03:04:05");
    assert_eq!(r[4], "2024-01-02 03:04:05.678");
    assert_eq!(r[5], "2024-01-02 03:04:05.678 +08:00");
    assert!(
        r[6].as_str()
            .unwrap()
            .starts_with("2024-01-02 03:04:05.678"),
        "{r}"
    );
    assert_eq!(r[10], "ab   ");
    assert_eq!(r[11], "国家");
    assert_eq!(r[12], long);
    let cell = edit::read_cell(
        &f.pool,
        &f.queries,
        &tab,
        &serde_json::from_value::<CellReq>(json!({
            "database": A, "table": "TY", "key": [{ "column": "ID", "value": "1" }], "column": "B",
        }))
        .unwrap(),
        1 << 20,
    )
    .await
    .unwrap();
    assert!(
        matches!(&cell, Cell::Bin { hex: h, len } if *h == hex && *len == 9000),
        "BLOB 读回不一致"
    );
    let r = first(f, &tab, "SELECT d, ts FROM ty WHERE id = 2").await;
    assert_eq!(r[0], "2024-05-06 00:00:00");
    f.pool.tab_close(&tab.id);
}

/// 长文本写入 JSON、XML，空的大字段，索引组织表，空表上的标识列，很长的键。
async fn special(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let long = "x".repeat(6000);
    ok(
        f,
        &tab,
        &format!(
            "CREATE TABLE sp (id NUMBER PRIMARY KEY, j CLOB CHECK (j IS JSON), x XMLTYPE, b BLOB, nc NCLOB);\n\
             INSERT INTO sp VALUES (1, '{{\"a\":\"{long}\"}}', '<a>{long}</a>', HEXTORAW(''), '{long}国');\n\
             INSERT INTO sp (id, b) VALUES (2, NULL), (3, HEXTORAW('01'));\n\
             UPDATE sp SET nc = '{long}二', x = '<b/>' WHERE id = 2"
        ),
    )
    .await;
    assert_eq!(
        first(
            f,
            &tab,
            "SELECT DBMS_LOB.GETLENGTH(j), ROUND(LENGTH(XMLSERIALIZE(CONTENT x AS CLOB)), -2), b, DBMS_LOB.GETLENGTH(nc) FROM sp WHERE id = 1"
        )
        .await,
        json!(["6008", "6000", null, "6001"])
    );
    let r = first(f, &tab, "SELECT x, nc FROM sp WHERE id = 2").await;
    assert_eq!(r[0].as_str().unwrap().trim(), "<b/>");
    assert_eq!(r[1].as_str().unwrap().chars().count(), 6001);

    // 索引组织表的行号是逻辑行号，新增后也能读回。
    ok(
        f,
        &tab,
        "CREATE TABLE iot (a VARCHAR2(20), n NUMBER DEFAULT 7, PRIMARY KEY (a)) ORGANIZATION INDEX OVERFLOW",
    )
    .await;
    let req = edits(
        "IOT",
        json!([{ "op": "insert", "values": [{ "column": "A", "value": { "t": "text", "v": "k" } }] }]),
        &["A", "N"],
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&r.inserted[0]).unwrap(),
        json!(["k", "7"]),
        "{:?}",
        r.inserted
    );

    // 空表：标识列从 1 开始。
    ok(
        f,
        &tab,
        "CREATE TABLE idn (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v NUMBER)",
    )
    .await;
    object_op(
        f,
        id,
        json!({ "type": "copy", "name": "IDN", "to": "IDN2", "data": true }),
    )
    .await
    .unwrap();
    ok(f, &tab, "INSERT INTO idn2 (v) VALUES (1)").await;
    assert_eq!(first(f, &tab, "SELECT id FROM idn2").await, json!(["1"]));

    // 数据同步按键的字节排序，键超过 2000 字节。
    let k = "键".repeat(1000);
    ok(
        f,
        &tab,
        "CREATE TABLE lk (a VARCHAR2(4000) PRIMARY KEY, n NUMBER); CREATE TABLE iot2 (a VARCHAR2(4000) PRIMARY KEY, n NUMBER); INSERT INTO lk VALUES ('k', 7)",
    )
    .await;
    ok(f, &tab, &format!("INSERT INTO lk VALUES ('{k}', 1)")).await;

    let syncs = DataSyncs::new(f.dir.join("oracle-key"));
    let e = end(id, A);
    let r = ds_compare(
        f,
        &syncs,
        "k",
        e,
        e,
        json!([{ "source": "LK", "target": "IOT2" }]),
    )
    .await;
    assert_eq!(r.tables[0].insert, 2, "{r:?}");
    let (r, ev) = ds_run(
        f,
        &syncs,
        "k",
        json!({ "tables": [{ "index": 0, "insert": true }] }),
    )
    .await;
    assert_eq!(r.errors, 0, "{ev:?}");
    let r = ds_compare(
        f,
        &syncs,
        "k",
        e,
        e,
        json!([{ "source": "LK", "target": "IOT2" }]),
    )
    .await;
    assert_eq!(ds_counts(&r)[0].1[1..], [0, 0, 0, 0], "{r:?}");
    ok(
        f,
        &tab,
        "DROP TABLE sp; DROP TABLE iot; DROP TABLE lk; DROP TABLE iot2; DROP TABLE idn; DROP TABLE idn2",
    )
    .await;
    f.pool.tab_close(&tab.id);
}

/// 存储过程、匿名块、DBMS_OUTPUT 的输出、编译错误。
async fn plsql(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "CREATE OR REPLACE FUNCTION f_add(a NUMBER, b NUMBER) RETURN NUMBER IS\nBEGIN\n  RETURN a + b;\nEND;\n/\n\
         CREATE OR REPLACE PROCEDURE p_out(x NUMBER) IS\nBEGIN\n  DBMS_OUTPUT.PUT_LINE('输出 ' || x);\nEND;\n/\n\
         BEGIN\n  p_out(f_add(1, 2));\nEND;\n/\n\
         SELECT f_add(2, 3) FROM dual;",
    )
    .await;
    assert_eq!(of_type(&ev, "stmt").len(), 4);
    let texts: Vec<&str> = of_type(&ev, "message")
        .iter()
        .map(|m| m["text"].as_str().unwrap().trim_end())
        .collect();
    assert_eq!(texts, ["输出 3"], "{ev:?}");
    assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], "5");

    let ev = f
        .run(
            &tab.id,
            "CREATE OR REPLACE PROCEDURE p_bad IS\nBEGIN\n  nosuch_proc;\nEND;",
            10,
        )
        .await;
    let all = format!("{ev:?}");
    assert!(all.contains("PLS-00201"), "编译错误没有显示：{all}");
    ok(f, &tab, "DROP PROCEDURE p_bad").await;
    f.pool.tab_close(&tab.id);
}

fn edits(table: &str, changes: Value, returning: &[&str]) -> EditReq {
    serde_json::from_value(
        json!({ "database": A, "table": table, "changes": changes, "returning": returning }),
    )
    .unwrap()
}

async fn edit_rows(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE ed (id NUMBER(10) GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code VARCHAR2(10) UNIQUE, \
           name VARCHAR2(50), at DATE DEFAULT SYSDATE);\n\
         INSERT INTO ed (code, name) VALUES ('a', 'one');\nINSERT INTO ed (code, name) VALUES ('b', NULL)",
    )
    .await;
    let meta = f.pool.table_meta(id, A, "", "ED").await.unwrap();
    assert_eq!(meta.key, ["ID"]);
    let text = |v: &str| json!({ "t": "text", "v": v });
    let req = edits(
        "ED",
        json!([
            { "op": "update", "key": [{ "column": "ID", "value": "1" }], "set": [{ "column": "NAME", "value": text("a'b\\中") }] },
            { "op": "insert", "values": [{ "column": "CODE", "value": text("c") }, { "column": "AT", "value": text("2024-01-02 03:04:05") }] },
            { "op": "insert", "values": [{ "column": "CODE", "value": { "t": "default" } }] },
            { "op": "delete", "key": [{ "column": "ID", "value": "2" }] },
        ]),
        &["ID"],
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!(r.statements, 4);
    let ids: Vec<String> = r
        .inserted
        .iter()
        .map(|r| r.as_ref().unwrap()[0].as_text().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(
        all_rows(f, &tab, "SELECT name, code FROM ed ORDER BY id").await,
        [
            json!(["a'b\\中", "a"]),
            json!([null, "c"]),
            json!([null, null])
        ]
    );
    // 行不存在、唯一键重复时整体回滚。
    for (changes, code) in [
        (
            json!([
                { "op": "delete", "key": [{ "column": "ID", "value": "1" }] },
                { "op": "update", "key": [{ "column": "ID", "value": "99" }], "set": [{ "column": "NAME", "value": text("x") }] },
            ]),
            500003,
        ),
        (
            json!([
                { "op": "update", "key": [{ "column": "ID", "value": "1" }], "set": [{ "column": "NAME", "value": text("x") }] },
                { "op": "insert", "values": [{ "column": "CODE", "value": text("a") }] },
            ]),
            500004,
        ),
    ] {
        let e = edit::apply(&f.pool, &f.queries, &tab, &edits("ED", changes, &[]), false)
            .await
            .unwrap_err();
        assert_eq!(e.code, code, "{e}");
        assert_eq!(
            first(f, &tab, "SELECT name, COUNT(*) OVER () FROM ed ORDER BY id").await,
            json!(["a'b\\中", "3"])
        );
    }

    // 查询结果来自一张表并带着键时可以编辑。
    let ev = ok(f, &tab, "SELECT e.id, e.name AS n FROM ed e WHERE id < 100").await;
    let cols = &of_type(&ev, "columns")[0]["columns"];
    assert_eq!(cols[1]["source"]["table"], "ED", "{cols}");
    assert_eq!(cols[1]["source"]["column"], "NAME", "{cols}");
    super::batch_updates(f, &tab, A, "").await;
    f.pool.tab_close(&tab.id);
}

async fn transactions(f: &Fixture, id: &str) {
    let (tab, other) = (tab_on(f, id, A).await, tab_on(f, id, A).await);
    ok(f, &tab, "CREATE TABLE tx (id NUMBER PRIMARY KEY)").await;
    // 默认自动提交，其他会话立即可见。
    ok(f, &tab, "INSERT INTO tx VALUES (1)").await;
    let count = "SELECT COUNT(*) FROM tx";
    assert_eq!(first(f, &other, count).await, json!(["1"]));
    // 手动提交。
    let ev = f
        .run_with(&tab.id, "INSERT INTO tx VALUES (2)", true, 10)
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    assert_eq!(first(f, &other, count).await, json!(["1"]));
    let ev = f.run_with(&tab.id, "ROLLBACK", true, 10).await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    let ev = f
        .run_with(&tab.id, "INSERT INTO tx VALUES (3); COMMIT", true, 10)
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    assert_eq!(first(f, &other, count).await, json!(["2"]));
    // DDL 隐式提交。
    let ev = f
        .run_with(
            &tab.id,
            "INSERT INTO tx VALUES (4); CREATE TABLE tx2 (id NUMBER)",
            true,
            10,
        )
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    assert_eq!(first(f, &other, count).await, json!(["3"]));
    // 出错的语句不影响事务里前面的语句。
    f.run_with(&tab.id, "INSERT INTO tx VALUES (5)", true, 10)
        .await;
    let ev = f
        .run_with(&tab.id, "INSERT INTO tx VALUES (5)", true, 10)
        .await;
    assert_eq!(of_type(&ev, "error").len(), 1);
    f.run_with(&tab.id, "COMMIT", true, 10).await;
    assert_eq!(first(f, &other, count).await, json!(["4"]));
    // 批量执行：出错时继续。
    let script: String = (5..30)
        .map(|i| format!("INSERT INTO tx VALUES ({i});\n"))
        .collect();
    let opts: BulkOpts = serde_json::from_value(
        json!({ "continueOnError": true, "batch": false, "noAutocommit": true }),
    )
    .unwrap();
    f.run_bulk(&tab.id, &script, false, opts).await;
    assert_eq!(first(f, &other, count).await, json!(["28"]));
    f.pool.tab_close(&tab.id);
    f.pool.tab_close(&other.id);
}

pub fn obj(kind: ObjectKind, name: &str) -> ObjRef {
    ObjRef {
        kind,
        name: name.into(),
        table: String::new(),
        args: String::new(),
    }
}

pub async fn object_op(f: &Fixture, id: &str, op: Value) -> rain_data::error::ApiResult<()> {
    let req: ObjectReq = serde_json::from_value(json!({ "database": A, "op": op })).unwrap();
    object::run(&f.pool, id, &req).await.map(|_| ())
}

async fn objects(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE src (id NUMBER(10) GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name VARCHAR2(20) NOT NULL, \
           name_len NUMBER GENERATED ALWAYS AS (LENGTH(name)) VIRTUAL, up DATE, CONSTRAINT ck_src CHECK (id > 0));\n\
         CREATE INDEX idx_src_name ON src (name DESC, UPPER(name));\n\
         COMMENT ON TABLE src IS '源表';\nCOMMENT ON COLUMN src.name IS '名''称';\n\
         CREATE VIEW v_src AS SELECT id, name FROM src;\n\
         CREATE MATERIALIZED VIEW mv_src AS SELECT id FROM src;\n\
         CREATE SEQUENCE seq_x START WITH 10;\n\
         CREATE OR REPLACE TRIGGER trg_src BEFORE INSERT ON src FOR EACH ROW\nBEGIN\n  :NEW.up := SYSDATE;\nEND;\n/\n\
         INSERT INTO src (name) VALUES ('a');\nINSERT INTO src (name) VALUES ('bb');",
    )
    .await;
    let list = f.pool.objects(id, A, "").await.unwrap();
    for (name, kind) in [
        ("SRC", ObjectKind::Table),
        ("V_SRC", ObjectKind::View),
        ("MV_SRC", ObjectKind::MaterializedView),
        ("SEQ_X", ObjectKind::Sequence),
        ("TRG_SRC", ObjectKind::Trigger),
        ("F_ADD", ObjectKind::Function),
        ("P_OUT", ObjectKind::Procedure),
    ] {
        let o: Vec<_> = list.iter().filter(|o| o.name == name).collect();
        assert_eq!(o.len(), 1, "{name}: {list:?}");
        assert_eq!(o[0].kind, kind);
        let sql = f.pool.ddl(id, A, "", &obj(kind, name)).await.unwrap();
        assert!(
            sql.contains("CREATE") && sql.contains(name) && !sql.contains("\"RD_A\""),
            "{name}: {sql}"
        );
    }
    assert!(
        !list.iter().any(|o| o.name.starts_with("ISEQ$$")),
        "{list:?}"
    );
    assert_eq!(
        list.iter().find(|o| o.name == "SRC").unwrap().comment,
        "源表"
    );
    let stats = f.pool.table_stats(id, A, "").await.unwrap();
    assert!(stats.iter().any(|s| s.name == "SRC"), "{stats:?}");

    // 复制、改名、清空、删除。
    object_op(
        f,
        id,
        json!({ "type": "copy", "name": "SRC", "to": "SRC_COPY", "data": true }),
    )
    .await
    .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*), MAX(id) FROM src_copy").await,
        json!(["2", "2"])
    );
    ok(f, &tab, "INSERT INTO src_copy (name) VALUES ('new')").await;
    assert_eq!(
        first(f, &tab, "SELECT MAX(id) FROM src_copy").await,
        json!(["3"])
    );
    let copy = f
        .pool
        .table_def(id, A, "", "SRC_COPY")
        .await
        .unwrap()
        .unwrap();
    let src = f.pool.table_def(id, A, "", "SRC").await.unwrap().unwrap();
    assert_eq!(copy.primary_key, src.primary_key);
    assert_eq!(copy.indexes.len(), src.indexes.len(), "{copy:?}");
    assert_eq!(copy.comment, "源表");
    object_op(
        f,
        id,
        json!({ "type": "copy", "name": "SRC", "to": "SRC_EMPTY" }),
    )
    .await
    .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM src_empty").await,
        json!(["0"])
    );
    object_op(
        f,
        id,
        json!({ "type": "rename", "name": "SRC_COPY", "to": "Src 2" }),
    )
    .await
    .unwrap();
    object_op(f, id, json!({ "type": "truncate", "name": "Src 2" }))
        .await
        .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM \"Src 2\"").await,
        json!(["0"])
    );
    for (kind, name) in [
        ("table", "Src 2"),
        ("table", "SRC_EMPTY"),
        ("trigger", "TRG_SRC"),
        ("materializedView", "MV_SRC"),
        ("sequence", "SEQ_X"),
        ("view", "V_SRC"),
        ("table", "SRC"),
    ] {
        object_op(
            f,
            id,
            json!({ "type": "drop", "obj": { "kind": kind, "name": name } }),
        )
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    // 不能新建或删除模式。
    assert!(
        object_op(f, id, json!({ "type": "dropDatabase", "name": B }))
            .await
            .is_err()
    );
    f.pool.tab_close(&tab.id);
}

async fn design_table(f: &Fixture, id: &str) {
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
        columns: vec![col("ID", "NUMBER(10)"), col("CODE", "VARCHAR2(20 CHAR)")],
        primary_key: vec!["ID".into()],
        ..Default::default()
    };
    design::save(&f.pool, id, &req(None, parent)).await.unwrap();
    let child = TableDef {
        name: "D_CHILD".into(),
        columns: vec![
            ColumnDef {
                not_null: true,
                auto_increment: true,
                always: true,
                ..col("ID", "NUMBER(10)")
            },
            ColumnDef {
                not_null: true,
                default: "'x'".into(),
                comment: "名'称".into(),
                ..col("NAME", "VARCHAR2(20 CHAR)")
            },
            col("PID", "NUMBER(10)"),
            ColumnDef {
                default: "1".into(),
                ..col("QTY", "NUMBER(5)")
            },
        ],
        primary_key: vec!["ID".into()],
        indexes: vec![IndexDef {
            name: "IDX_D_NAME".into(),
            columns: vec![IndexPart {
                column: "NAME".into(),
                ..Default::default()
            }],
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
            expr: "qty >= 0".into(),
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
    assert!(loaded.columns[0].auto_increment && loaded.columns[0].always);
    assert_eq!(loaded.columns[1].comment, "名'称");
    assert_eq!(loaded.comment, "子表");
    let same = design::statements(&f.pool, id, &req(Some(loaded.clone()), loaded.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");

    // 改表名、改列、加列、删列，换索引、约束，数据保留。
    let mut new = loaded.clone();
    new.name = "D_CHILD2".into();
    new.comment = String::new();
    new.columns[1].name = "TITLE".into();
    new.columns[1].data_type = "VARCHAR2(50 CHAR)".into();
    new.columns[1].not_null = false;
    new.columns[1].default = String::new();
    new.columns[1].comment = "标题".into();
    new.columns.remove(3);
    new.columns.push(ColumnDef {
        generated: "UPPER(\"TITLE\")".into(),
        ..col("UP", "VARCHAR2(50 CHAR)")
    });
    new.columns.push(ColumnDef {
        not_null: true,
        default: "SYSDATE".into(),
        ..col("AT", "DATE")
    });
    new.checks.clear();
    new.foreign_keys[0].on_delete = "SET NULL".into();
    new.indexes = vec![
        IndexDef {
            name: "UQ_D".into(),
            unique: true,
            constraint: true,
            columns: vec![IndexPart {
                column: "TITLE".into(),
                ..Default::default()
            }],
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
    assert_eq!(now.foreign_keys[0].on_delete, "SET NULL");
    assert_eq!(now.indexes.len(), 2, "{now:?}");
    let same = design::statements(&f.pool, id, &req(Some(now.clone()), now.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    assert_eq!(
        first(f, &tab, "SELECT title, up FROM d_child2").await,
        json!(["n1", "N1"])
    );

    // 去掉标识列和主键。
    let mut plain = now.clone();
    plain.columns[0].auto_increment = false;
    plain.columns[0].always = false;
    plain.primary_key.clear();
    design::save(&f.pool, id, &req(Some(now), plain))
        .await
        .unwrap();
    let info = f.pool.design_info(id, A).await.unwrap();
    assert!(info.types.iter().any(|t| t == "VARCHAR2"), "{info:?}");
    ok(f, &tab, "DROP TABLE d_child2; DROP TABLE d_parent").await;
    f.pool.tab_close(&tab.id);
}

/// 一次读多个视图的定义，和逐个读的完全一样。
async fn view_ddls(f: &Fixture, id: &str, tab: &Tab) {
    let views = [
        ("d_plain", "(a, \"b c\") AS SELECT 1, 'x' FROM dual"),
        ("d_star", "AS SELECT * FROM dual"),
        (
            "d_with",
            "AS WITH q AS (SELECT 1 n FROM dual)\n  SELECT n FROM q  ",
        ),
        ("d_note", "AS SELECT 1 n FROM dual -- 注释"),
        ("d_ro", "AS SELECT dummy FROM dual WITH READ ONLY"),
        ("d_user", "BEQUEATH CURRENT_USER AS SELECT 1 n FROM dual"),
        ("d_hidden", "(a, b INVISIBLE) AS SELECT 1, 2 FROM dual"),
        (
            "d_key",
            "(a, CONSTRAINT d_key_pk PRIMARY KEY (a) DISABLE NOVALIDATE) AS SELECT 1 FROM dual",
        ),
        ("d_bad", "AS SELECT 1 n FROM dual"),
    ];
    for (name, body) in views {
        ok(f, tab, &format!("CREATE VIEW {name} {body}")).await;
    }
    let refs: Vec<ObjRef> = views
        .iter()
        .map(|(n, _)| ObjRef {
            kind: ObjectKind::View,
            name: n.to_uppercase(),
            table: String::new(),
            args: String::new(),
        })
        .collect();
    let mut s = f.pool.temp_session(id, A).await.unwrap();
    let all = s.ddls(A, "", &refs).await.unwrap();
    for (r, got) in refs.iter().zip(&all) {
        let one = s.ddl(A, "", r).await.unwrap();
        assert!(one.is_some(), "{}", r.name);
        assert_eq!(*got, one, "{}", r.name);
    }
    s.close().await;
    for (name, _) in views {
        ok(f, tab, &format!("DROP VIEW {name}")).await;
    }
}

async fn views(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let req = |original: Value, view: Value| -> ViewReq {
        serde_json::from_value(json!({ "database": A, "original": original, "view": view }))
            .unwrap()
    };
    let make = |name: &str, columns: &str, check: &str| {
        serde_json::to_value(ViewDef {
            name: name.into(),
            columns: columns.into(),
            definition: "SELECT id, name FROM item WHERE id < 3".into(),
            check_option: check.into(),
            ..Default::default()
        })
        .unwrap()
    };
    view::save(
        &f.pool,
        id,
        &req(Value::Null, make("V_ONE", "", "CASCADED")),
    )
    .await
    .unwrap();
    let loaded = view::load(&f.pool, id, A, "", "V_ONE").await.unwrap();
    assert_eq!(loaded.check_option, "CASCADED");
    assert!(
        !loaded.definition.to_uppercase().contains("CHECK OPTION"),
        "{loaded:?}"
    );
    assert!(loaded.columns.is_empty(), "{loaded:?}");
    let old = serde_json::to_value(&loaded).unwrap();
    view::save(&f.pool, id, &req(old, make("V_TWO", "a, b", "")))
        .await
        .unwrap();
    let loaded = view::load(&f.pool, id, A, "", "V_TWO").await.unwrap();
    assert_eq!(loaded.columns, "\"A\", \"B\"", "{loaded:?}");
    assert!(view::load(&f.pool, id, A, "", "V_ONE").await.is_err());
    assert_eq!(
        first(f, &tab, "SELECT COUNT(a) FROM v_two").await,
        json!(["2"])
    );
    ok(f, &tab, "DROP VIEW v_two").await;
    view_ddls(f, id, &tab).await;
    f.pool.tab_close(&tab.id);
}

async fn lint_and_plan(f: &Fixture, id: &str) {
    let info = f.pool.lint_info(id, A).await.unwrap();
    let svc = LintService::default();
    svc.set(id, A, DbKind::Oracle, &info);
    let keys = |sql: &str| -> Vec<&'static str> {
        let req = LintReq {
            kind: DbKind::Oracle,
            sql: sql.into(),
            conn_id: Some(id.into()),
            database: A.into(),
            mode: LintMode::Full,
            columns: [(
                "ITEM".to_string(),
                ["ID", "NAME", "PRICE", "DATA"].map(String::from).to_vec(),
            )]
            .into(),
            columns_schema: A.into(),
            other_columns: Vec::new(),
            loose: false,
        };
        svc.lint(&req).into_iter().map(|d| d.message.i18n).collect()
    };
    for sql in [
        "SELECT i.id, rowid, sysdate FROM item i WHERE price > 1",
        "SELECT 1 FROM dual",
        "SELECT * FROM user_tables",
        "SELECT * FROM v$version",
        "SELECT * FROM sys.all_objects WHERE ROWNUM < 2",
    ] {
        assert!(keys(sql).is_empty(), "{sql}: {:?}", keys(sql));
    }
    assert_eq!(
        keys("SELECT nme FROM item; SELECT * FROM no_such_table"),
        ["lint.unknownColumnBare", "lint.unknownTable"]
    );

    let tab = tab_on(f, id, A).await;
    let plan = f
        .queries
        .explain(&tab, "SELECT * FROM item WHERE id = 1", 0)
        .await
        .unwrap();
    assert!(!plan.nodes.is_empty(), "{plan:?}");
    assert!(format!("{plan:?}").contains("INDEX"), "{plan:?}");
    let e = f
        .queries
        .explain(&tab, "SELECT nosuch FROM item", 0)
        .await
        .unwrap_err();
    assert!(e.position.is_some(), "{e:?}");
    f.pool.tab_close(&tab.id);
}

async fn import_export(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE imp (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50 CHAR), at DATE, note CLOB)",
    )
    .await;
    let dir = f.dir.join("oracle");
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("in.csv");
    let long = "长".repeat(5000);
    std::fs::write(
        &csv,
        format!("id,name,at,note\n1,一,2024-01-02 03:04:05,{long}\n2,b,,x\n"),
    )
    .unwrap();
    let req = |mode: &str| {
        let map: Vec<Value> = ["ID", "NAME", "AT", "NOTE"]
            .iter()
            .enumerate()
            .map(|(i, c)| json!({ "source": i, "target": c }))
            .collect();
        json!({
            "connId": id, "database": A, "schema": "", "path": csv,
            "source": { "format": "csv", "header": true }, "table": "IMP", "columns": map,
            "mode": mode, "key": ["ID"], "emptyAsNull": true,
        })
    };
    let r = import_data(f, req("append")).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 0), "{:?}", r.log);
    assert_eq!(
        first(
            f,
            &tab,
            "SELECT DBMS_LOB.GETLENGTH(note), at FROM imp WHERE id = 1"
        )
        .await,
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
    std::fs::write(&csv, "id,name,at,note\n3,三,,z\n").unwrap();
    let r = import_data(f, req("update")).await.unwrap();
    assert_eq!((r.imported, r.errors), (1, 0), "{:?}", r.log);
    let r = import_data(f, req("replace")).await.unwrap();
    assert_eq!((r.imported, r.errors), (1, 0), "{:?}", r.log);
    assert_eq!(all_rows(f, &tab, names).await, [json!(["三"])]);
    ok(f, &tab, "DROP TABLE imp").await;
    f.pool.tab_close(&tab.id);
}

/// 建一套有各种对象的结构和数据。
const SAMPLE: &str = "\
CREATE SEQUENCE m_seq START WITH 100;
CREATE TABLE m_parent (id NUMBER(10) GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name VARCHAR2(50 CHAR) DEFAULT 'x' NOT NULL,
  note CLOB, data BLOB, at TIMESTAMP(3), tz TIMESTAMP(0) WITH TIME ZONE, total NUMBER GENERATED ALWAYS AS (LENGTH(name)) VIRTUAL);
COMMENT ON TABLE m_parent IS '父''表';
CREATE TABLE m_child (id NUMBER(10) PRIMARY KEY, parent_id NUMBER(10) CONSTRAINT fk_m_child REFERENCES m_parent (id) ON DELETE CASCADE, qty NUMBER);
CREATE INDEX idx_m_qty ON m_child (qty);
INSERT INTO m_parent (name, note, data, at, tz) VALUES ('a''b\\c', '中文', HEXTORAW('00FF'), '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00');
INSERT INTO m_parent (name) VALUES ('x');
INSERT INTO m_child VALUES (10, 1, 1.5);
INSERT INTO m_child VALUES (11, 2, NULL);
CREATE VIEW m_vb AS SELECT c.id, p.name FROM m_child c JOIN m_parent p ON p.id = c.parent_id;
CREATE VIEW m_va AS SELECT id FROM m_vb;
CREATE OR REPLACE FUNCTION m_fn(x NUMBER) RETURN NUMBER IS
BEGIN
  RETURN x + 1;
END;
/
CREATE OR REPLACE TRIGGER m_trg BEFORE INSERT ON m_child FOR EACH ROW
BEGIN
  :NEW.qty := NVL(:NEW.qty, 0);
END;
/
CREATE OR REPLACE TYPE m_zt AS OBJECT (a NUMBER, MEMBER FUNCTION twice RETURN NUMBER);
/
CREATE OR REPLACE TYPE BODY m_zt AS MEMBER FUNCTION twice RETURN NUMBER IS BEGIN RETURN a * 2; END; END;
/
CREATE OR REPLACE TYPE m_list AS TABLE OF m_zt;
/
CREATE TABLE m_typed (id NUMBER, o m_zt);
CREATE SYNONYM m_syn FOR m_child;
CREATE OR REPLACE PACKAGE m_pk AS
  FUNCTION cnt RETURN NUMBER;
END;
/
CREATE OR REPLACE PACKAGE BODY m_pk AS
  FUNCTION cnt RETURN NUMBER IS
    n NUMBER;
  BEGIN
    SELECT COUNT(*) INTO n FROM m_syn;
    RETURN n;
  END;
END;
/
";

const SAMPLE_UNITS: &str = "SELECT m_pk.cnt, m_zt(4).twice() FROM dual";

const SAMPLE_ROWS: &str = "SELECT p.id, p.name, p.note, RAWTOHEX(DBMS_LOB.SUBSTR(p.data, 100, 1)), p.at, p.tz, p.total, c.id, c.qty \
     FROM m_parent p LEFT JOIN m_child c ON c.parent_id = p.id ORDER BY p.id";

async fn dump_restore(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let path = f.dir.join("oracle-dump.sql");
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(json!({
        "connId": id, "database": A, "path": path, "content": "both", "drop": true,
    }))
    .unwrap();
    let d = dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    assert_eq!(d.rows, 4);
    let sql = std::fs::read_to_string(&path).unwrap();
    assert!(!sql.contains("\"RD_A\"."), "{sql}");
    // 还原两次：第二次先删除已有的对象。
    for _ in 0..2 {
        let r = run_file(f, id, B, &path, false).await;
        assert_eq!(r.errors, 0, "{:?}\n{sql}", r.log);
    }
    let other = tab_on(f, id, B).await;
    assert_eq!(all_rows(f, &other, SAMPLE_ROWS).await, want);
    assert_eq!(first(f, &other, SAMPLE_UNITS).await, json!(["2", "8"]));
    assert_eq!(
        first(f, &other, "SELECT m_fn(1) FROM dual").await,
        json!(["2"])
    );
    ok(f, &other, "INSERT INTO m_parent (name) VALUES ('n')").await;
    assert_eq!(
        first(f, &other, "SELECT MAX(id) FROM m_parent").await,
        json!(["3"])
    );
    // 恢复成 GENERATED ALWAYS。
    let def = f
        .pool
        .table_def(id, B, "", "M_PARENT")
        .await
        .unwrap()
        .unwrap();
    assert!(def.columns[0].always, "{def:?}");
    f.pool.tab_close(&tab.id);
    f.pool.tab_close(&other.id);
}

pub fn end<'a>(id: &'a str, database: &'a str) -> End<'a> {
    End {
        id,
        kind: DbKind::Oracle,
        database,
        schema: "",
    }
}

async fn sync_structure(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let (a, b) = (tab_on(f, id, A).await, tab_on(f, id, B).await);
    ok(f, &a, SAMPLE).await;
    ok(
        f,
        &b,
        "CREATE TABLE m_parent (id NUMBER(10) GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name VARCHAR2(30 CHAR), \
           legacy NUMBER, note CLOB);\n\
         INSERT INTO m_parent (name) VALUES ('keep');\n\
         CREATE TABLE only_dst (id NUMBER);\n\
         CREATE VIEW m_va AS SELECT id FROM m_parent;\n\
         CREATE TYPE m_zt AS OBJECT (a NUMBER);\n/\n\
         CREATE TYPE only_type AS OBJECT (z m_zt);\n/\n\
         CREATE PACKAGE m_pk AS\n  x NUMBER;\nEND;\n/\n\
         CREATE PACKAGE only_pk AS\n  x NUMBER;\nEND;\n/\n\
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
    let kinds = [
        "table",
        "view",
        "materializedView",
        "function",
        "procedure",
        "trigger",
        "sequence",
        "package",
        "type",
        "synonym",
    ];
    let req: CompareReq = serde_json::from_value(json!({
        "source": { "connId": id, "database": A, "schema": "", "snapshot": "" },
        "target": { "connId": id, "database": B, "schema": "" },
        "kinds": kinds,
    }))
    .unwrap();
    let stored = schema_sync::compare_stored(
        &syncs,
        "ora",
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
    let plan = schema_sync::plan(&syncs, "ora", &all).unwrap();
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
    let tables = "CREATE TABLE p (id NUMBER(10) GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code VARCHAR2(20) UNIQUE, name VARCHAR2(50), \
           data BLOB, noted TIMESTAMP(3), tz TIMESTAMP(0) WITH TIME ZONE);\n\
         CREATE TABLE c (id NUMBER(10) PRIMARY KEY, pid NUMBER(10) NOT NULL REFERENCES p (id));\n\
         CREATE TABLE k (a NVARCHAR2(10), b DATE, v CLOB, PRIMARY KEY (a, b));\n";
    ok(f, &a, tables).await;
    ok(f, &b, tables).await;
    ok(
        f,
        &a,
        "INSERT INTO p (code, name, data, noted, tz) VALUES ('A', 'a', HEXTORAW('00FF'), '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00');\n\
         INSERT INTO p (code, name) VALUES ('B', '中文');\n\
         INSERT INTO p (code, name) VALUES ('C', NULL);\n\
         INSERT INTO c VALUES (1, 3);\n\
         INSERT INTO k VALUES ('a', '2024-01-01', 'x');\n\
         INSERT INTO k VALUES ('B', '2024-01-01', 'y');\n\
         INSERT INTO k VALUES ('中', '2024-01-01', 'z')",
    )
    .await;
    ok(
        f,
        &b,
        "INSERT INTO p (code, name, data, noted, tz) VALUES ('A', 'a', HEXTORAW('00FF'), '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00');\n\
         INSERT INTO p (code, name) VALUES ('B', 'old');\n\
         INSERT INTO k VALUES ('B', '2024-01-01', 'was');\n\
         INSERT INTO k VALUES ('z', '2024-01-01', 'gone')",
    )
    .await;
    let syncs = DataSyncs::new(f.dir.join("oracle-data-sync"));
    let (s, t) = (end(id, A), end(id, B));
    let pairs = json!([
        { "source": "P", "target": "P" }, { "source": "C", "target": "C" }, { "source": "K", "target": "K" },
    ]);
    let r = ds_compare(f, &syncs, "o1", s, t, pairs.clone()).await;
    let counts: Vec<[u64; 5]> = ds_counts(&r).into_iter().map(|c| c.1).collect();
    assert_eq!(
        counts,
        [[1, 1, 1, 0, 0], [0, 1, 0, 0, 0], [0, 2, 1, 1, 0]],
        "{r:?}"
    );
    let all: Vec<Value> = (0..3)
        .map(|i| json!({ "index": i, "insert": true, "update": true, "delete": true }))
        .collect();
    let exec: ExecReq = serde_json::from_value(json!({ "tables": all })).unwrap();
    let script = data_sync::script(&syncs, "o1", &exec).unwrap().sql;
    assert!(script.contains("BY DEFAULT AS IDENTITY"), "{script}");
    let (r, ev) = ds_run(f, &syncs, "o1", json!({ "tables": all })).await;
    assert_eq!((r.errors, r.rolled_back), (0, false), "{ev:?}");
    let r = ds_compare(f, &syncs, "o2", s, t, pairs).await;
    assert!(
        ds_counts(&r).iter().all(|(_, c)| c[1..] == [0, 0, 0, 0]),
        "{r:?}"
    );
    // 标识列恢复，下一个值接着最大值。
    ok(f, &b, "INSERT INTO p (code) VALUES ('new')").await;
    assert_eq!(
        first(f, &b, "SELECT id FROM p WHERE code = 'new'").await,
        json!(["4"])
    );
    let def = f.pool.table_def(id, B, "", "P").await.unwrap().unwrap();
    assert!(def.columns[0].always);
    // 保存的脚本能直接运行。
    ok(
        f,
        &b,
        "DELETE FROM c; DELETE FROM p WHERE id > 2; DELETE FROM k",
    )
    .await;
    let r = ds_compare(
        f,
        &syncs,
        "o3",
        s,
        t,
        json!([{ "source": "P", "target": "P" }, { "source": "K", "target": "K" }]),
    )
    .await;
    assert_eq!(r.tables[0].insert, 1);
    let path = f.dir.join("oracle-sync.sql");
    let exec: ExecReq = serde_json::from_value(json!({ "tables": &all[..2] })).unwrap();
    data_sync::script_save(&syncs, "o3", &exec, &path).unwrap();
    let r = run_file(f, id, B, &path, false).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    assert_eq!(first(f, &b, "SELECT COUNT(*) FROM k").await, json!(["3"]));
    f.pool.tab_close(&a.id);
    f.pool.tab_close(&b.id);
}

/// 和其他数据库互相传输，Oracle 之间传输，写成 SQL 文件再运行。
async fn transfers(f: &Fixture, id: &str, c: Option<&Containers>) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let file = f.dir.join("oracle-x.db");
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
        let label = format!("{kind:?} -> Oracle");
        let req = |options: Value| {
            json!({
                "source": other, "target": { "connId": id, "database": A, "schema": "" },
                "objects": objects_json(&["t_parent", "t_child"]), "options": options,
            })
        };
        let r = transfer(f, req(json!({ "drop": true, "nameCase": "upper" }))).await;
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        check_transferred(f, id, A, &label).await;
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
        let label = format!("Oracle -> {kind:?}");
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
        // 之前建的视图在 PostgreSQL 上随表一起删除，其他数据库不影响建表。
        assert_eq!((r.errors, r.rows), (0, 4), "{label}: {:?}", r.log);
        transfer_check(f, e, false, &label).await;
    }

    // Oracle 之间，连同视图、函数、触发器和序列。
    clear(f, id, A).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let all: Vec<Value> = f
        .pool
        .objects(id, A, "")
        .await
        .unwrap()
        .iter()
        .map(|o| json!({ "kind": o.kind, "name": o.name, "table": o.table }))
        .collect();
    let path = f.dir.join("oracle-transfer.sql");
    for (label, target) in [
        (
            "数据库",
            json!({ "connId": id, "database": B, "schema": "" }),
        ),
        ("文件", json!({ "path": path, "kind": "oracle" })),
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
        assert_eq!(first(f, &other, SAMPLE_UNITS).await, json!(["2", "8"]));
        assert_eq!(
            first(f, &other, "SELECT COUNT(*) FROM m_va").await,
            json!(["2"])
        );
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

async fn check_transferred(f: &Fixture, id: &str, database: &str, label: &str) {
    let tab = tab_on(f, id, database).await;
    let rows = all_rows(
        f,
        &tab,
        "SELECT id, name, price, flag, created, RAWTOHEX(DBMS_LOB.SUBSTR(data, 100, 1)), note FROM t_parent ORDER BY id",
    )
    .await;
    assert_eq!(rows.len(), 2, "{label}");
    let r = &rows[0];
    assert_eq!(
        (&r[0], &r[1], &r[2], &r[3]),
        (&json!("1"), &json!("a'b\\c"), &json!("1.5"), &json!("1")),
        "{label}"
    );
    assert_eq!(
        &r[4].as_str().unwrap()[..19],
        "2024-01-02 03:04:05",
        "{label}"
    );
    assert_eq!((&r[5], &r[6]), (&json!("00FF"), &json!("中文")), "{label}");
    assert_eq!(
        (&rows[1][2], &rows[1][3]),
        (&Value::Null, &json!("0")),
        "{label}"
    );
    let def = f
        .pool
        .table_def(id, database, "", "T_CHILD")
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

/// 只有登录权限的用户：能打开连接、看到有权限的对象，看不到的不报错。
async fn limited_user(f: &Fixture, server: &Server) {
    let id = f.save(server.conn("RD_LIMITED", USER_PASSWORD));
    let info = f.pool.open(&id, None).await.unwrap();
    assert!(info.databases.iter().any(|d| d == "RD_LIMITED"), "{info:?}");
    assert!(
        f.pool
            .objects(&id, "RD_LIMITED", "")
            .await
            .unwrap()
            .is_empty()
    );
    f.pool.objects(&id, A, "").await.unwrap();
    f.pool.table_stats(&id, "RD_LIMITED", "").await.unwrap();
    f.pool.lint_info(&id, "RD_LIMITED").await.unwrap();
    // 看不到监控用的视图时，说明缺哪个权限。
    let missing = [
        f.pool.processes(&id).await.err(),
        f.pool.variables(&id, false, false).await.err(),
        f.pool.variables(&id, true, false).await.err(),
        f.pool.kill(&id, "1,1", false).await.err(),
    ];
    for e in missing {
        assert_eq!(e.unwrap().msg.i18n, "err.privilegeRequired");
    }
    f.pool.close(&id);
}

/// 只读连接：查询和执行计划可以用，写入被拒绝。
async fn readonly(f: &Fixture, server: &Server, writable: &str) {
    let mut c = server.conn(A, USER_PASSWORD);
    c.read_only = true;
    let id = f.save(c);
    let rw = tab_on(f, writable, A).await;
    ok(
        f,
        &rw,
        "CREATE TABLE ro_t (id NUMBER); INSERT INTO ro_t VALUES (1);\nCREATE PROCEDURE ro_p IS BEGIN DELETE FROM ro_t; END;\n/\n\
         CREATE FUNCTION ro_f RETURN NUMBER IS PRAGMA AUTONOMOUS_TRANSACTION;\nBEGIN DELETE FROM ro_t; COMMIT; RETURN 1; END;\n/",
    )
    .await;
    let tab = tab_on(f, &id, A).await;
    for sql in [
        "INSERT INTO ro_t VALUES (2)",
        "UPDATE ro_t SET id = 2",
        "/* x */ DELETE FROM ro_t",
        "MERGE INTO ro_t t USING dual ON (t.id = 1) WHEN MATCHED THEN UPDATE SET t.id = 2 WHERE t.id < 0",
        "TRUNCATE TABLE ro_t",
        "LOCK TABLE ro_t IN EXCLUSIVE MODE",
        "CREATE TABLE ro_x (id NUMBER)",
        "ALTER TABLE ro_t ADD b NUMBER",
        "DROP TABLE ro_t",
        "COMMENT ON TABLE ro_t IS 'x'",
        "BEGIN DELETE FROM ro_t; END;",
        "DECLARE n NUMBER; BEGIN n := ro_f; END;",
        "CALL ro_p()",
        "GRANT SELECT ON ro_t TO RD_B",
        "REVOKE CREATE SESSION FROM RD_B",
        "CREATE USER RD_RO IDENTIFIED BY \"x\"",
        "ALTER USER RD_B ACCOUNT LOCK",
        "DROP USER RD_B",
        "CREATE ROLE RD_RO",
        "ALTER SYSTEM SET open_cursors = 301",
        "ALTER SYSTEM KILL SESSION '1,1'",
        "ALTER SESSION SET READ_ONLY = FALSE",
        "ALTER PROCEDURE ro_p COMPILE",
        "ALTER PACKAGE SYS.DBMS_OUTPUT COMPILE BODY",
        "CREATE OR REPLACE PROCEDURE ro_p IS BEGIN NULL; END;",
        "CREATE SEQUENCE ro_s",
        "CREATE SYNONYM ro_y FOR ro_t",
        "BEGIN DBMS_SCHEDULER.RUN_JOB('x'); END;",
        "PURGE RECYCLEBIN",
        "RENAME ro_t TO ro_z",
        "ANALYZE TABLE ro_t COMPUTE STATISTICS",
    ] {
        let ev = f.run(&tab.id, sql, 10).await;
        let e = of_type(&ev, "error");
        assert_eq!(e.len(), 1, "{sql}: {ev:?}");
        assert_eq!(e[0]["error"]["i18n"], "err.readOnly", "{sql}: {ev:?}");
    }
    // 查询里调用会写入的函数，看不出来，由服务器拒绝。
    let ev = f.run(&tab.id, "SELECT ro_f FROM dual", 10).await;
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*), MAX(id) FROM ro_t").await,
        json!(["1", "1"])
    );
    assert!(!f.pool.processes(&id).await.unwrap().rows.is_empty());
    let e = f.pool.kill(&id, "1,1", true).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.readOnly", "{e}");
    f.queries
        .explain(&tab, "SELECT * FROM ro_t", 0)
        .await
        .unwrap();
    f.pool.close(&id);
    ok(
        f,
        &rw,
        "DROP FUNCTION ro_f; DROP PROCEDURE ro_p; DROP TABLE ro_t PURGE",
    )
    .await;
    f.pool.tab_close(&rw.id);
}
