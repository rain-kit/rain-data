//! 达梦的完整流程。设置 RAIN_DATA_DAMENG=主机:端口[,主机:端口] 时用已有的数据库，用户是 SYSDBA，
//! 密码取 RAIN_DATA_DAMENG_PASSWORD；没设置时用 tests/docker/compose.yaml 的 dameng profile，本机没有镜像时跳过。
//! 加密连接和 SSH 隧道只用 compose 里的容器测试。
//! 会新建并删除 RD_A、RD_B、RD_LIMITED 三个用户。

use serde_json::json;

use super::oracle::{obj, tab_on};
use super::*;

const PROJECT: &[&str] = &["-p", "rain-data-it-dameng", "--profile", "dameng"];
const IMAGE: &str = "dm8_single:dm8_20241022_rev244896_x86_rh6_64";
const IMAGE_URL: &str = "https://download.dameng.com/eco/dm8/dm8_20241022_x86_rh6_64_single.tar";
pub const PASSWORD: &str = "Rain_12345";
pub const A: &str = "RD_A";
pub const B: &str = "RD_B";
/// 要执行很久的查询。
const LONG: &str = "SELECT COUNT(*) FROM (SELECT LEVEL a CONNECT BY LEVEL <= 100000) x, \
     (SELECT LEVEL b CONNECT BY LEVEL <= 100000) y WHERE MOD(a * b, 7) = 1";

/// 引号外的部分转成大写：不区分大小写的实例按写法保留名称，转成大写后两种实例的结果一样。
pub fn upper(sql: &str) -> String {
    let mut quote = None;
    sql.chars()
        .map(|c| match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                c
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                c.to_ascii_uppercase()
            }
        })
        .collect()
}

pub async fn ok(f: &Fixture, tab: &Tab, sql: &str) -> Vec<Value> {
    super::oracle::ok(f, tab, &upper(sql)).await
}

pub async fn first(f: &Fixture, tab: &Tab, sql: &str) -> Value {
    super::oracle::first(f, tab, &upper(sql)).await
}

#[test]
fn dameng_server() {
    let given = std::env::var("RAIN_DATA_DAMENG").ok();
    let docker = docker_available();
    let image = docker && has_image();
    if given.is_none() && !image {
        // CI 上准备好了镜像，不能跳过。
        assert!(
            std::env::var_os("RAIN_DATA_DAMENG_IMAGE").is_none(),
            "没有达梦镜像"
        );
        eprintln!(
            "没有 docker 或达梦镜像，跳过达梦测试。镜像下载后用 docker load -i 导入：{IMAGE_URL}"
        );
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("dameng_server".into())
        .stack_size(8 << 20)
        .spawn(move || {
            rt.block_on(async {
                let mut services = vec!["mysql", "postgres"];
                if image {
                    services.extend(["dameng-tls", "ssh"]);
                }
                if given.is_none() {
                    services.extend(["dameng", "dameng-gbk"]);
                }
                let containers = docker.then(|| Containers::start(PROJECT, &services));
                let addrs = given.unwrap_or_else(|| {
                    let c = containers.as_ref().unwrap();
                    ["dameng", "dameng-gbk"]
                        .map(|s| format!("127.0.0.1:{}", c.port(s, "5236")))
                        .join(",")
                });
                if image {
                    dameng_ssl::run(containers.as_ref().unwrap()).await;
                }
                for a in addrs.split(',') {
                    eprintln!("== 达梦 {a}");
                    body(a, containers.as_ref()).await;
                }
                let addrs: Vec<&str> = addrs.split(',').collect();
                if let [a, b, ..] = addrs[..] {
                    between(a, b).await;
                    between(b, a).await;
                }
            })
        })
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

fn has_image() -> bool {
    let name = std::env::var("RAIN_DATA_DAMENG_IMAGE").unwrap_or_else(|_| IMAGE.into());
    Command::new("docker")
        .args(["image", "inspect", &name])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub struct Server {
    pub host: String,
    port: u16,
}

pub fn admin_password() -> String {
    std::env::var("RAIN_DATA_DAMENG_PASSWORD").unwrap_or_else(|_| PASSWORD.into())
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
            kind: DbKind::Dameng,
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
    let password = admin_password();
    let f = Fixture::new();
    let admin = f.save(server.conn("SYSDBA", &password));
    setup_users(&f, &admin).await;

    let id = f.save(server.conn(A, PASSWORD));
    login_errors(&f, &server).await;
    query(&f, &id).await;
    types(&f, &id).await;
    plsql(&f, &id).await;
    edit_rows(&f, &id).await;
    transactions(&f, &id).await;
    objects(&f, &id).await;
    lint_and_plan(&f, &id).await;
    import_export(&f, &id).await;
    limited_user(&f, &server).await;
    readonly(&f, &server, &id).await;
    cancel_long_query(&f, &id, A, LONG).await;
    dump_restore(&f, &id).await;
    let mut ro = server.conn(A, PASSWORD);
    ro.read_only = true;
    dameng_units::run(&f, &id, &f.save(ro)).await;
    dameng_admin::run(&f, &admin, &server).await;
    dameng_ssl::plain(&f, &server).await;
    dameng_sync::run(&f, &id, containers).await;
    f.pool.close(&id);
    let tab = tab_on(&f, &admin, "").await;
    drop_users(&f, &tab).await;
    f.pool.tab_close(&tab.id);
    f.pool.close(&admin);
}

/// 两个实例的字符集和大小写设置不同时互相传输、同步。
async fn between(from: &str, to: &str) {
    eprintln!("== 达梦 {from} -> {to}");
    let f = Fixture::new();
    let mut ids = Vec::new();
    for addr in [from, to] {
        let server = Server::new(addr);
        let admin = f.save(server.conn("SYSDBA", &admin_password()));
        setup_users(&f, &admin).await;
        ids.push((f.save(server.conn(A, PASSWORD)), admin));
    }
    dameng_sync::between(&f, &ids[0].0, &ids[1].0).await;
    for (id, admin) in &ids {
        f.pool.close(id);
        let tab = tab_on(&f, admin, "").await;
        drop_users(&f, &tab).await;
        f.pool.tab_close(&tab.id);
        f.pool.close(admin);
    }
}

async fn drop_users(f: &Fixture, tab: &Tab) {
    for u in [A, B, "RD_LIMITED"] {
        ok(f, tab, &format!("DROP USER IF EXISTS {u} CASCADE")).await;
    }
}

async fn setup_users(f: &Fixture, admin: &str) {
    let tab = tab_on(f, admin, "").await;
    drop_users(f, &tab).await;
    for u in [A, B, "RD_LIMITED"] {
        ok(
            f,
            &tab,
            &format!("CREATE USER {u} IDENTIFIED BY \"{PASSWORD}\""),
        )
        .await;
    }
    ok(f, &tab, "GRANT DBA TO RD_A; GRANT DBA TO RD_B").await;
    f.pool.tab_close(&tab.id);
}

async fn login_errors(f: &Fixture, server: &Server) {
    let bad = f.save(server.conn(A, "wrong"));
    let e = f.pool.open(&bad, None).await.unwrap_err();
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
        "CREATE TABLE item (id INT PRIMARY KEY, name VARCHAR(20 CHAR) NOT NULL, price DECIMAL(10,2), data BLOB);\n\
         INSERT INTO item VALUES (1, '苹果', 1.50, NULL), (2, 'pear', 2.25, NULL), (3, 'plum', NULL, NULL);\n\
         SELECT id, name, price FROM item ORDER BY id; // 行注释 ; '\n",
    )
    .await;
    assert_eq!(of_type(&ev, "stmt").len(), 3);
    assert_eq!(of_type(&ev, "done")[1]["affected"], 3, "{ev:?}");
    assert_eq!(of_type(&ev, "columns")[0]["columns"][0]["name"], "ID");
    assert_eq!(of_type(&ev, "columns")[0]["columns"][0]["numeric"], true);
    let rows = &of_type(&ev, "rows")[0]["rows"];
    assert_eq!(rows[0], json!(["1", "苹果", "1.50"]));
    assert_eq!(rows[2][2], Value::Null);

    let sql = "SELECT 1; SELECT '中', nosuch FROM item; SELECT 2";
    let ev = f.run(&tab.id, sql, 100).await;
    assert_eq!(of_type(&ev, "stmt").len(), 2);
    let err = &of_type(&ev, "error")[0]["error"];
    let at = sql[..sql.find("nosuch").unwrap()].encode_utf16().count();
    assert_eq!(err["position"], at, "{err}");

    let ev = f
        .run(&tab.id, "SELECT LEVEL CONNECT BY LEVEL <= 900", 700)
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
    assert_eq!(columns[1].type_name, "VARCHAR(20 CHAR)");
    // 一个会话能访问其他模式。
    let other = tab_on(f, id, B).await;
    assert_eq!(
        first(f, &other, "SELECT SF_GET_SCHEMA_NAME_BY_ID(CURRENT_SCHID)").await,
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
        "CREATE TABLE ty (id INT PRIMARY KEY, n DECIMAL(38,3), f DOUBLE, d DATE, ts TIMESTAMP(3), \
           tz TIMESTAMP(3) WITH TIME ZONE, tm TIME(2), ds INTERVAL DAY TO SECOND, ym INTERVAL YEAR TO MONTH, \
           r VARBINARY(16), c CHAR(5), nv NVARCHAR2(20), cl CLOB, b BLOB, bt BIT)",
    )
    .await;
    let long = "长文本'x".repeat(3000);
    let hex = "00FFA1".repeat(3000);
    ok(
        f,
        &tab,
        &format!(
            "INSERT INTO ty VALUES (1, 12345678901234567890.123, 1.5, '2024-01-02', '2024-01-02 03:04:05.678', \
             '2024-01-02 03:04:05.678 +08:00', '03:04:05.67', '1 02:03:04.5', '1-2', 0x00FF, \
             'ab', '国家', '{}', 0x{hex}, 1)",
            long.replace('\'', "''")
        ),
    )
    .await;
    let r = first(f, &tab, "SELECT * FROM ty WHERE id = 1").await;
    assert_eq!(r[1], "12345678901234567890.123", "{r}");
    assert_eq!(r[2], "1.5");
    assert_eq!(r[3], "2024-01-02");
    assert_eq!(r[4], "2024-01-02 03:04:05.678");
    assert_eq!(r[5], "2024-01-02 03:04:05.678 +08:00");
    assert_eq!(r[6], "03:04:05.67");
    assert_eq!(r[10], "ab   ");
    assert_eq!(r[11], "国家");
    assert_eq!(r[12], long);
    assert_eq!(r[14], "1");
    // 读出来的文本能原样写回去。
    let lit = |i: usize| format!("'{}'", r[i].as_str().unwrap().replace('\'', "''"));
    ok(
        f,
        &tab,
        &format!(
            "INSERT INTO ty (id, n, f, d, ts, tz, tm, ds, ym, bt) VALUES ('2', {}, {}, {}, {}, {}, {}, {}, {}, {})",
            lit(1), lit(2), lit(3), lit(4), lit(5), lit(6), lit(7), lit(8), lit(14)
        ),
    )
    .await;
    let r2 = first(f, &tab, "SELECT * FROM ty WHERE id = 2").await;
    for i in (1..9).chain([14]) {
        assert_eq!(r[i], r2[i], "第 {i} 列");
    }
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
    f.pool.tab_close(&tab.id);
}

/// 存储过程、匿名块、PRINT 和 DBMS_OUTPUT 的输出、编译错误。
async fn plsql(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "CREATE OR REPLACE FUNCTION f_add(a NUMBER, b NUMBER) RETURN NUMBER IS\nBEGIN\n  RETURN a + b;\nEND;\n/\n\
         CREATE OR REPLACE PROCEDURE p_out(x NUMBER) IS\nBEGIN\n  DBMS_OUTPUT.PUT_LINE('输出 ' || x);\n  PRINT 'p';\nEND;\n/\n\
         BEGIN\n  p_out(f_add(1, 2));\nEND;\n/\n\
         CALL p_out(4);\n\
         SELECT f_add(2, 3);",
    )
    .await;
    assert_eq!(of_type(&ev, "stmt").len(), 5);
    let texts: Vec<&str> = of_type(&ev, "message")
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts.len(), 2, "{ev:?}");
    assert!(
        texts[0].contains("输出 3") && texts[0].contains('p'),
        "{texts:?}"
    );
    assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], "5");
    // 语句块里的查询各是一个结果集。
    let ev = ok(f, &tab, "BEGIN SELECT 1; SELECT 2 UNION ALL SELECT 3; END;").await;
    assert_eq!(of_type(&ev, "columns").len(), 2, "{ev:?}");
    assert_eq!(row_count(&ev), 3);

    let ev = f
        .run(
            &tab.id,
            "CREATE OR REPLACE PROCEDURE p_bad IS\nBEGIN\n  nosuch_proc;\nEND;",
            10,
        )
        .await;
    let all = format!("{ev:?}").to_uppercase();
    assert!(all.contains("NOSUCH_PROC"), "编译错误没有显示：{all}");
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
        "CREATE TABLE ed (id INT IDENTITY(1, 1) PRIMARY KEY, code VARCHAR(10) UNIQUE, \
           name VARCHAR(50), at DATETIME(0) DEFAULT SYSDATE);\n\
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
            { "op": "insert", "values": [{ "column": "ID", "value": text("20") }, { "column": "CODE", "value": text("d") }] },
            { "op": "insert", "values": [{ "column": "CODE", "value": { "t": "default" } }] },
            { "op": "delete", "key": [{ "column": "ID", "value": "2" }] },
        ]),
        &["ID"],
    );
    let preview = edit::preview(&f.pool, &tab, &req).await.unwrap();
    assert_eq!(preview.len(), 7, "{preview:?}");
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!(r.statements, 5);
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
            json!(["a'b\\中", "a"]),
            json!([null, "c"]),
            json!([null, "d"]),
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
                { "op": "insert", "values": [{ "column": "ID", "value": text("50") }, { "column": "CODE", "value": text("a") }] },
            ]),
            500004,
        ),
    ] {
        let e = edit::apply(&f.pool, &f.queries, &tab, &edits("ED", changes, &[]), false)
            .await
            .unwrap_err();
        assert_eq!(e.code, code, "{e}");
        assert_eq!(first(f, &tab, all).await, json!(["a'b\\中", "a"]));
    }
    // 会话还在，自增列的开关已经关掉。
    ok(f, &tab, "INSERT INTO ed (code) VALUES ('z')").await;

    // 手动提交时用保存点，留给用户提交。
    f.run_with(&tab.id, "UPDATE ed SET name = 'tx' WHERE id = 1", true, 10)
        .await;
    let req = edits(
        "ED",
        json!([{ "op": "insert", "values": [{ "column": "CODE", "value": text("y") }] }]),
        &["ID", "CODE"],
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, true)
        .await
        .unwrap();
    assert!(r.in_tx);
    f.run_with(&tab.id, "ROLLBACK", true, 10).await;
    assert_eq!(
        first(
            f,
            &tab,
            "SELECT COUNT(*) FROM ed WHERE code = 'y' OR name = 'tx'"
        )
        .await,
        json!(["0"])
    );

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
    ok(f, &tab, "CREATE TABLE tx (id INT PRIMARY KEY)").await;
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
            "INSERT INTO tx VALUES (4); CREATE TABLE tx2 (id INT)",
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

pub async fn object_op(f: &Fixture, id: &str, op: Value) -> rain_data::error::ApiResult<()> {
    let req: ObjectReq = serde_json::from_value(json!({ "database": A, "op": op })).unwrap();
    object::run(&f.pool, id, &req).await.map(|_| ())
}

async fn objects(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE par (id INT PRIMARY KEY);\n\
         CREATE TABLE src (id INT IDENTITY(5, 2) PRIMARY KEY, name VARCHAR(20) NOT NULL, \
           name_len INT GENERATED ALWAYS AS (LENGTH(name)) VIRTUAL, up DATETIME, pid INT, CONSTRAINT ck_src CHECK (pid > 0), \
           CONSTRAINT fk_src FOREIGN KEY (pid) REFERENCES par (id) ON DELETE SET NULL ON UPDATE CASCADE);\n\
         CREATE INDEX idx_src_name ON src (name DESC, UPPER(name));\n\
         COMMENT ON TABLE src IS '源表';\nCOMMENT ON COLUMN src.name IS '名''称';\n\
         CREATE VIEW v_src AS SELECT id, name FROM src;\n\
         CREATE MATERIALIZED VIEW mv_src AS SELECT id FROM src;\n\
         CREATE SEQUENCE seq_x START WITH 10;\n\
         CREATE OR REPLACE TRIGGER trg_src BEFORE INSERT ON src FOR EACH ROW\nBEGIN\n  :NEW.up := SYSDATE;\nEND;\n/\n\
         CREATE OR REPLACE PACKAGE pk_src AS\n  FUNCTION f1(a IN INT, b VARCHAR := 'x') RETURN INT;\nEND;\n/\n\
         CREATE OR REPLACE PACKAGE BODY pk_src AS\n  FUNCTION f1(a IN INT, b VARCHAR := 'x') RETURN INT IS\n  BEGIN\n    RETURN a;\n  END;\nEND;\n/\n\
         CREATE OR REPLACE TYPE ty_src AS OBJECT (a INT, b VARCHAR(10));\n/\n\
         CREATE SYNONYM syn_src FOR src;\n\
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
        ("PK_SRC", ObjectKind::Package),
        ("TY_SRC", ObjectKind::Type),
        ("SYN_SRC", ObjectKind::Synonym),
    ] {
        let o: Vec<_> = list.iter().filter(|o| o.name == name).collect();
        assert_eq!(o.len(), 1, "{name}: {list:?}");
        assert_eq!(o[0].kind, kind);
        assert!(!o[0].invalid, "{name}");
        let sql = f.pool.ddl(id, A, "", &obj(kind, name)).await.unwrap();
        assert!(
            sql.to_uppercase().contains("CREATE") && sql.to_uppercase().contains(name),
            "{name}: {sql}"
        );
    }
    assert!(!list.iter().any(|o| o.name.contains('$')), "{list:?}");
    assert_eq!(
        list.iter().find(|o| o.name == "SRC").unwrap().comment,
        "源表"
    );
    let stats = f.pool.table_stats(id, A, "").await.unwrap();
    assert!(
        stats
            .iter()
            .any(|s| s.name == "SRC" && s.data_size.is_some()),
        "{stats:?}"
    );

    let src = f.pool.table_def(id, A, "", "SRC").await.unwrap().unwrap();
    assert_eq!(src.columns[0].identity, "5, 2");
    assert_eq!(src.columns[1].comment, "名'称");
    assert!(!src.columns[2].generated.is_empty(), "{src:?}");
    assert_eq!(src.checks.len(), 1);
    let fk = &src.foreign_keys[0];
    assert_eq!(
        (
            fk.ref_table.as_str(),
            fk.on_delete.as_str(),
            fk.on_update.as_str()
        ),
        ("PAR", "SET NULL", "CASCADE")
    );
    assert_eq!(src.indexes.len(), 1, "{:?}", src.indexes);
    let parts = &src.indexes[0].columns;
    assert!(
        parts[0].column == "NAME" && parts[0].desc && parts[1].expr.contains("UPPER"),
        "{parts:?}"
    );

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
        json!(["2", "7"])
    );
    ok(f, &tab, "INSERT INTO src_copy (name) VALUES ('new')").await;
    assert_eq!(
        first(f, &tab, "SELECT MAX(id) FROM src_copy").await,
        json!(["9"])
    );
    let copy = f
        .pool
        .table_def(id, A, "", "SRC_COPY")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copy.primary_key, src.primary_key);
    assert_eq!(copy.indexes.len(), src.indexes.len(), "{copy:?}");
    assert_eq!(copy.comment, "源表");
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
        ("synonym", "SYN_SRC"),
        ("type", "TY_SRC"),
        ("package", "PK_SRC"),
        ("trigger", "TRG_SRC"),
        ("materializedView", "MV_SRC"),
        ("sequence", "SEQ_X"),
        ("view", "V_SRC"),
        ("table", "SRC"),
        ("table", "PAR"),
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

/// 普通用户：对象树、表结构、取消时断开连接。
async fn limited_user(f: &Fixture, server: &Server) {
    let id = f.save(server.conn("RD_LIMITED", PASSWORD));
    let info = f.pool.open(&id, None).await.unwrap();
    assert!(info.databases.iter().any(|d| d == "RD_LIMITED"), "{info:?}");
    let tab = tab_on(f, &id, "RD_LIMITED").await;
    let ev = f.run(&tab.id, "CREATE TABLE lt (id INT)", 1).await;
    if of_type(&ev, "error").is_empty() {
        let def = f.pool.table_def(&id, "RD_LIMITED", "", "LT").await.unwrap();
        assert_eq!(def.unwrap().columns.len(), 1);
    }
    assert!(f.pool.objects(&id, "RD_LIMITED", "").await.is_ok());
    assert!(f.pool.objects(&id, A, "").await.is_ok());
    let ev = f.run(&tab.id, &format!("SELECT * FROM {A}.ITEM"), 1).await;
    assert_eq!(of_type(&ev, "error").len(), 1);
    f.pool.tab_close(&tab.id);
    // 没有权限只中断语句：断开连接，下次执行时重新连接。
    cancel_long_query(f, &id, "RD_LIMITED", LONG).await;
}

/// 只读连接：写入、过程调用和语句块在执行前就被拒绝。
async fn readonly(f: &Fixture, server: &Server, writable: &str) {
    let mut c = server.conn(A, PASSWORD);
    c.read_only = true;
    let id = f.save(c);
    let tab = tab_on(f, &id, A).await;
    for sql in [
        "INSERT INTO item VALUES (9, 'x', 1, NULL)",
        "UPDATE item SET name = 'x'",
        "DELETE FROM item",
        "MERGE INTO item t USING (SELECT 1 id) s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET t.name = 'x'",
        "CREATE TABLE ro (id INT)",
        "DROP TABLE item",
        "TRUNCATE TABLE item",
        "CALL p_out(1)",
        "p_out(1)",
        "SP_SET_SESSION_READONLY(0)",
        "BEGIN NULL; END;",
        "SELECT * FROM item FOR UPDATE",
        "SET TRANSACTION READ WRITE",
        "GRANT SELECT ON item TO RD_B",
    ] {
        let ev = f.run(&tab.id, sql, 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{sql}: {ev:?}");
    }
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM item").await,
        json!(["3"])
    );
    ok(f, &tab, "EXPLAIN SELECT * FROM item").await;
    f.pool.tab_close(&tab.id);
    f.pool.close(&id);
    let tab = tab_on(f, writable, A).await;
    assert_eq!(
        first(f, &tab, "SELECT COUNT(*) FROM item").await,
        json!(["3"])
    );
    f.pool.tab_close(&tab.id);
}

/// 删除模式里的全部对象，有依赖的多删几遍。
pub async fn clear(f: &Fixture, id: &str, schema: &str) {
    let tab = tab_on(f, id, schema).await;
    for _ in 0..4 {
        for o in f.pool.objects(id, schema, "").await.unwrap() {
            let what = match o.kind {
                ObjectKind::Table => "TABLE",
                ObjectKind::View => "VIEW",
                ObjectKind::MaterializedView => "MATERIALIZED VIEW",
                ObjectKind::Sequence => "SEQUENCE",
                ObjectKind::Function => "FUNCTION",
                ObjectKind::Procedure => "PROCEDURE",
                ObjectKind::Trigger => "TRIGGER",
                ObjectKind::Package => "PACKAGE",
                ObjectKind::Type => "TYPE",
                ObjectKind::Synonym => "SYNONYM",
                ObjectKind::Event | ObjectKind::Dictionary => continue,
            };
            let tail = if o.kind == ObjectKind::Table {
                " CASCADE"
            } else {
                ""
            };
            f.run(
                &tab.id,
                &format!("DROP {what} IF EXISTS \"{}\"{tail}", o.name),
                1,
            )
            .await;
        }
    }
    let rest = f.pool.objects(id, schema, "").await.unwrap();
    assert!(rest.is_empty(), "{rest:?}");
    f.pool.tab_close(&tab.id);
}

async fn lint_and_plan(f: &Fixture, id: &str) {
    let info = f.pool.lint_info(id, A).await.unwrap();
    let svc = LintService::default();
    svc.set(id, A, DbKind::Dameng, &info);
    let keys = |sql: &str| -> Vec<&'static str> {
        let req = LintReq {
            kind: DbKind::Dameng,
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
        "SELECT i.id, rowid, sysdate FROM item i WHERE price > 1 LIMIT 1 OFFSET 2",
        "SELECT TOP 1 id FROM item // 注释",
        "SELECT 1",
        "SELECT 1 FROM dual",
        "SELECT * FROM user_tables",
        "SELECT * FROM v$version",
        "SELECT * FROM sys.all_objects WHERE ROWNUM < 2",
        "SET IDENTITY_INSERT item ON",
        "p_out(1)",
        "INSERT INTO item (id, name, data) VALUES (1, 'x', 0x00FF)",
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
        "CREATE TABLE imp (id INT IDENTITY(1, 1) PRIMARY KEY, name VARCHAR(50 CHAR), at DATETIME(0), note CLOB)",
    )
    .await;
    let dir = f.dir.join("dameng");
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
        first(f, &tab, "SELECT LENGTH(note), at FROM imp WHERE id = 1").await,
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
    ok(
        f,
        &tab,
        "INSERT INTO imp (name) VALUES ('next'); DROP TABLE imp",
    )
    .await;
    f.pool.tab_close(&tab.id);
}

/// 建一套有各种对象的结构和数据。
pub const SAMPLE: &str = "\
CREATE SEQUENCE m_seq START WITH 100 INCREMENT BY 5;
CREATE TABLE m_parent (id INT IDENTITY(1, 1) PRIMARY KEY, name VARCHAR(50 CHAR) DEFAULT 'x' NOT NULL,
  note CLOB, data BLOB, at TIMESTAMP(3), tz TIMESTAMP(0) WITH TIME ZONE, empty VARCHAR(10), total INT GENERATED ALWAYS AS (LENGTH(name)) VIRTUAL);
COMMENT ON TABLE m_parent IS '父''表';
COMMENT ON COLUMN m_parent.name IS '名称';
CREATE TABLE m_child (id INT PRIMARY KEY, parent_id INT CONSTRAINT fk_m_child REFERENCES m_parent (id) ON DELETE CASCADE, qty DECIMAL(10,2));
CREATE INDEX idx_m_qty ON m_child (qty DESC);
CREATE TABLE m_part (id INT NOT NULL, at DATE NOT NULL) PARTITION BY RANGE (at)
  (PARTITION p1 VALUES LESS THAN ('2024-01-01'), PARTITION p2 VALUES LESS THAN (MAXVALUE));
INSERT INTO m_part VALUES (1, '2023-05-01'), (2, '2024-05-01');
INSERT INTO m_parent (name, note, data, at, tz, empty) VALUES ('a''b\\c', '中文', 0x00FF, '2024-01-02 03:04:05.678', '2024-01-02 03:04:05 +08:00', '');
INSERT INTO m_parent (name) VALUES ('x');
INSERT INTO m_child VALUES (10, 1, 1.5), (11, 2, NULL);
CREATE VIEW m_vb AS SELECT c.id, p.name FROM m_child c JOIN m_parent p ON p.id = c.parent_id;
CREATE VIEW m_va AS SELECT id FROM m_vb;
CREATE MATERIALIZED VIEW m_mv AS SELECT id, name FROM m_parent;
CREATE OR REPLACE FUNCTION m_fn(x INT) RETURN INT IS
BEGIN
  RETURN x + 1;
END;
/
CREATE OR REPLACE TRIGGER m_trg BEFORE INSERT ON m_child FOR EACH ROW
BEGIN
  :NEW.qty := NVL(:NEW.qty, 0);
END;
/
CREATE OR REPLACE TYPE m_zt AS OBJECT (a INT, MEMBER FUNCTION twice RETURN INT);
/
CREATE OR REPLACE TYPE BODY m_zt AS MEMBER FUNCTION twice RETURN INT IS BEGIN RETURN a * 2; END; END;
/
CREATE SYNONYM m_syn FOR m_child;
CREATE OR REPLACE PACKAGE m_pk AS
  FUNCTION cnt RETURN INT;
END;
/
CREATE OR REPLACE PACKAGE BODY m_pk AS
  FUNCTION cnt RETURN INT IS
    n INT;
  BEGIN
    SELECT COUNT(*) INTO n FROM m_syn;
    RETURN n;
  END;
END;
/
";

pub const SAMPLE_UNITS: &str =
    "SELECT m_pk.cnt, m_zt(4).twice(), (SELECT COUNT(*) FROM m_mv), m_fn(1)";

pub const SAMPLE_ROWS: &str = "SELECT p.id, p.name, p.note, p.data, p.at, p.tz, p.empty, p.total, c.id, c.qty, (SELECT COUNT(*) FROM m_part) \
     FROM m_parent p LEFT JOIN m_child c ON c.parent_id = p.id ORDER BY p.id";

async fn dump_restore(f: &Fixture, id: &str) {
    clear(f, id, A).await;
    clear(f, id, B).await;
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, SAMPLE).await;
    let want = all_rows(f, &tab, SAMPLE_ROWS).await;
    let units = first(f, &tab, SAMPLE_UNITS).await;
    let path = f.dir.join("dameng-dump.sql");
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(json!({
        "connId": id, "database": A, "path": path, "content": "both", "drop": true,
    }))
    .unwrap();
    let d = dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    assert_eq!(d.rows, 6);
    let sql = std::fs::read_to_string(&path).unwrap();
    assert!(!sql.contains("\"RD_A\"."), "{sql}");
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
