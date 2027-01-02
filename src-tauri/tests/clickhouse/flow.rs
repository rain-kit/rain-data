//! ClickHouse 的完整流程。设置 RAIN_DATA_CLICKHOUSE=主机:端口[,主机:端口]（HTTP 端口）时用已有的服务器，
//! 用户和密码取 RAIN_DATA_CLICKHOUSE_USER、RAIN_DATA_CLICKHOUSE_PASSWORD；没设置时用
//! tests/docker/compose.yaml 的 clickhouse profile（最新的 LTS 和上一个 LTS）。会新建并删除 rd_a、rd_b 两个数据库。

use rain_data::core::schema::MergeTree;
use rain_data::service::clickhouse::{self, Mutation};
use serde_json::json;

use super::oracle::{first, obj, ok, tab_on};
use super::*;

const PROJECT: &[&str] = &["-p", "rain-data-it-clickhouse", "--profile", "clickhouse"];
const SERVICES: [&str; 2] = ["clickhouse", "clickhouse-prev"];
const USER: &str = "rain";
const PASSWORD: &str = "Rain_12345";
const A: &str = "rd_a";
const B: &str = "rd_b";

#[test]
fn clickhouse_server() {
    let given = std::env::var("RAIN_DATA_CLICKHOUSE").ok();
    if given.is_none() && !docker_available() {
        eprintln!("没有 docker，跳过 ClickHouse 测试");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("clickhouse_server".into())
        .stack_size(8 << 20)
        .spawn(move || {
            rt.block_on(async {
                let containers = given.is_none().then(|| {
                    let mut services = SERVICES.to_vec();
                    services.push("ssh");
                    Containers::start(PROJECT, &services)
                });
                if let Some(c) = &containers {
                    connect(c).await;
                }
                let addrs = given.unwrap_or_else(|| {
                    let c = containers.as_ref().unwrap();
                    SERVICES
                        .map(|s| format!("127.0.0.1:{}", c.port(s, "8123")))
                        .join(",")
                });
                for a in addrs.split(',') {
                    eprintln!("== ClickHouse {a}");
                    body(a).await;
                }
            })
        })
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

fn conn(host: &str, port: u16) -> Connection {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
    let mut c = Connection {
        kind: DbKind::Clickhouse,
        host: host.into(),
        port,
        user: env("RAIN_DATA_CLICKHOUSE_USER", USER),
        password: env("RAIN_DATA_CLICKHOUSE_PASSWORD", PASSWORD),
        save_password: true,
        ..Default::default()
    };
    c.ssl.mode = SslMode::Disable;
    c
}

/// HTTP、HTTPS、证书校验和 SSH 隧道；密码错误、填了原生协议的端口时说明原因。
async fn connect(c: &Containers) {
    let f = Fixture::new();
    std::fs::create_dir_all(&f.dir).unwrap();
    let ca = f.dir.join("ch-ca.crt").display().to_string();
    let out = c
        .compose(&["cp", "clickhouse:/certs/ca.crt", &ca])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ssh = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    let (http, https) = (c.port("clickhouse", "8123"), c.port("clickhouse", "8443"));
    // (校验方式, CA 证书, 经隧道, 能不能连上)
    for (mode, with_ca, tunnel, good) in [
        (SslMode::Disable, false, false, true),
        (SslMode::Require, false, false, true),
        (SslMode::VerifyCa, true, false, true),
        (SslMode::VerifyFull, true, false, true),
        (SslMode::VerifyFull, false, false, false),
        (SslMode::Disable, false, true, true),
        (SslMode::VerifyFull, true, true, true),
    ] {
        let plain = mode == SslMode::Disable;
        let mut o = match (tunnel, plain) {
            (true, true) => conn("clickhouse", 8123),
            (true, false) => conn("clickhouse", 8443),
            (false, true) => conn("localhost", http),
            (false, false) => conn("localhost", https),
        };
        o.ssl.mode = mode;
        if with_ca {
            o.ssl.ca_file = ca.clone();
        }
        if tunnel {
            o.ssh_id = ssh.clone();
        }
        let label = format!("{mode:?} ca={with_ca} tunnel={tunnel}");
        let id = f.save(o);
        let r = f.pool.open(&id, None).await;
        assert_eq!(r.is_ok(), good, "{label}: {:?}", r.err());
        if good {
            let tab = tab_on(&f, &id, "").await;
            let long = "加密x".repeat(20_000);
            let sql = format!("SELECT '{long}'");
            assert_eq!(query_one(&f, &tab, &sql, 0).await, long, "{label}");
        }
        f.pool.close(&id);
    }

    let reason = async |c: Connection| {
        let e = f.pool.open(&f.save(c), None).await.unwrap_err();
        serde_json::to_string(&e).unwrap()
    };
    let mut bad = conn("localhost", http);
    bad.password = "wrong".into();
    let e = reason(bad).await;
    assert!(e.contains("err.clickhouse.login"), "{e}");
    let mut native = conn("clickhouse", 9000);
    native.ssh_id = ssh;
    let e = reason(native).await;
    assert!(e.contains("err.clickhouse.nativePort"), "{e}");
    let e = reason(conn("127.0.0.1", c.port("ssh", "22"))).await;
    assert!(e.contains("i18n"), "{e}");
}

async fn body(addr: &str) {
    let (host, port) = addr.rsplit_once(':').expect("主机:端口");
    let server = conn(host, port.parse().unwrap());
    let f = Fixture::new();
    let id = f.save(server.clone());
    let tab = tab_on(&f, &id, "").await;
    let reset = "DROP DATABASE IF EXISTS rd_a SYNC; DROP DATABASE IF EXISTS rd_b SYNC;";
    ok(
        &f,
        &tab,
        &format!("{reset} CREATE DATABASE rd_a; CREATE DATABASE rd_b;"),
    )
    .await;
    f.pool.tab_close(&tab.id);

    query(&f, &id).await;
    failures(&f, &id).await;
    types(&f, &id).await;
    edit_rows(&f, &id).await;
    mutations(&f, &id).await;
    objects(&f, &id).await;
    designer(&f, &id).await;
    lint_and_plan(&f, &id).await;
    server_formats(&f, &id).await;
    import_wizard(&f, &id).await;
    dump_restore(&f, &id).await;
    monitor(&f, &id).await;
    readonly(&f, &server, &id).await;
    let sleep = "SELECT sleepEachRow(1) FROM numbers(100) SETTINGS max_block_size = 1";
    cancel_long_query(&f, &id, A, sleep).await;

    let tab = tab_on(&f, &id, "").await;
    ok(&f, &tab, reset).await;
    f.pool.close(&id);
}

/// 查询、会话设置、临时表、分页、筛选、读取上限，以及自己写了 FORMAT 的语句。
async fn query(f: &Fixture, id: &str) {
    let info = f.pool.open(id, None).await.unwrap();
    assert!(info.databases.iter().any(|d| d == A), "{info:?}");
    assert!(f.pool.ping(id).await.unwrap().is_some());
    let tab = tab_on(f, id, A).await;
    let ev = ok(
        f,
        &tab,
        "CREATE TABLE item (id UInt64, name String, price Nullable(Decimal(10, 2)), tags Array(String)) ENGINE = MergeTree ORDER BY id;\n\
         INSERT INTO item VALUES (1, '苹果😀', 1.50, ['a']), (2, 'pear', 2.25, []), (3, 'plum', NULL, ['x', 'y\\'z']);\n\
         SELECT id, name, price, tags FROM item ORDER BY id;",
    )
    .await;
    let rows = &of_type(&ev, "rows")[0]["rows"];
    assert_eq!(rows[0], json!(["1", "苹果😀", "1.5", "['a']"]));
    assert_eq!(rows[2][2], Value::Null);
    let cols = &of_type(&ev, "columns")[0]["columns"];
    assert_eq!(cols[0]["numeric"], true);
    assert_eq!(cols[2]["numeric"], true);
    assert_eq!(cols[2]["typeName"], "Nullable(Decimal(10, 2))");
    assert!(
        !of_type(&ev, "read").is_empty(),
        "没有读取行数和字节数：{ev:?}"
    );

    // SET 和临时表在会话里一直有效。
    ok(
        f,
        &tab,
        "SET max_threads = 3; CREATE TEMPORARY TABLE tmp (x Int32); INSERT INTO tmp VALUES (7);",
    )
    .await;
    assert_eq!(
        first(f, &tab, "SELECT getSetting('max_threads'), x FROM tmp").await,
        json!(["3", "7"])
    );

    let ev = f
        .run(&tab.id, "SELECT number FROM numbers(1000000)", 700)
        .await;
    assert_eq!(row_count(&ev), 700);
    assert_eq!(of_type(&ev, "done")[0]["truncated"], true);
    assert_eq!(first(f, &tab, "SELECT 1").await, json!(["1"]));

    let ev = ok(f, &tab, "SELECT 1 AS a, '中' AS b FORMAT JSONEachRow").await;
    let text = format!("{:?}", of_type(&ev, "rows"));
    assert!(text.contains("中") && text.contains('{'), "{text}");

    let mut req = PageReq {
        database: A.into(),
        schema: String::new(),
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
    req.filter = "`price` > '2' AND toString(`tags`) = '[]'".into();
    assert_eq!(f.queries.count(&tab, &req).await.unwrap().count, 1);

    let columns = f.pool.columns(id, A, "", "item").await.unwrap();
    assert_eq!(columns.len(), 4);
    assert!(columns[0].primary_key && !columns[0].nullable && columns[2].nullable);
    let hit = f.pool.relations(id, &[A.to_string()]).await.unwrap();
    assert!(
        hit.iter().any(|r| r.name == "item" && r.database == A),
        "{hit:?}"
    );
    f.pool.tab_close(&tab.id);
}

/// 出错位置；返回一部分结果后出错时不能当成正常结束；出错后会话还能继续用。
async fn failures(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let sql = "SELECT 1;\nSELECT '中😀',\n nosuch FROM item";
    let ev = f.run(&tab.id, sql, 100).await;
    let err = &of_type(&ev, "error")[0]["error"];
    let at = sql[..sql.find("nosuch").unwrap()].encode_utf16().count();
    assert_eq!(err["position"], at, "{err}");
    let sql = "SELECT '中', 1 +* 2";
    let ev = f.run(&tab.id, sql, 100).await;
    let err = &of_type(&ev, "error")[0]["error"];
    // `*` 可以当作表达式，服务器报的是它后面的 `2`。
    let at = sql[..sql.find('2').unwrap()].encode_utf16().count();
    assert_eq!(err["position"], at, "{err}");

    let sql = "SELECT number, throwIf(number = 200000, 'boom') FROM numbers(300000) SETTINGS max_block_size = 1000, max_threads = 1";
    let ev = f.run(&tab.id, sql, 1_000_000).await;
    let errors = of_type(&ev, "error");
    assert_eq!(errors.len(), 1, "{:?}", ev.last());
    assert!(errors[0].to_string().contains("boom"), "{}", errors[0]);
    let n = row_count(&ev);
    assert!(n > 0 && n <= 200_000, "{n}");
    assert_eq!(first(f, &tab, "SELECT 1").await, json!(["1"]));

    // 导出中途出错时不留下文件。
    let path = f.dir.join("broken.csv");
    std::fs::create_dir_all(&f.dir).unwrap();
    let req: ExportReq = serde_json::from_value(json!({
        "path": path, "options": { "format": "csv" }, "sql": sql, "server": { "format": "csv", "header": true },
    }))
    .unwrap();
    let r = export::run(&f.queries, &tab, &req, Channel::new(|_| Ok(()))).await;
    assert!(r.is_err() && !path.exists());
    f.pool.tab_close(&tab.id);
}

const TYPES: &str = "id UInt64, i8 Int8, i64 Int64, u256 UInt256, f32 Float32, f64 Float64, d Decimal(18, 4), d256 Decimal(76, 10), \
     b Bool, s String, ns Nullable(String), fs FixedString(3), u UUID, dt Date, dt32 Date32, t DateTime('UTC'), t64 DateTime64(6, 'Asia/Shanghai'), \
     e Enum8('a' = 1, 'b''c' = 2), lc LowCardinality(String), ip4 IPv4, ip6 IPv6, a Array(Nullable(Int32)), an Array(Array(String)), \
     m Map(String, Int32), tp Tuple(x Int32, y String)";

/// 含边界值的两行：读出来的文本按字符串写回去，值不变。
async fn types(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        &format!(
            "CREATE TABLE ty ({TYPES}) ENGINE = MergeTree ORDER BY id;\n\
             INSERT INTO ty VALUES (1, -128, -9223372036854775808, 115792089237316195423570985008687907853269984665640564039457584007913129639935, \
               0.1, 1.7976931348623157e308, -12345678901234.5678, 123456789012345678901234567890.0123456789, true, 'tab\\t换行\\n反斜杠\\\\引号\\'😀', \
               '', 'abc', '6f9619ff-8b86-d011-b42d-00c04fc964ff', '1970-01-01', '1900-01-01', '2106-02-07 06:28:15', \
               '2024-01-02 03:04:05.678901', 'b''c', '低', '255.255.255.255', '2001:db8::1', [1, NULL, -3], [['a\\'b', ''], []], \
               {{'k': 1, '键': -2}}, (7, 'y\\'')), \
              (2, 127, 0, 0, -0.5, 0, 0, 0, false, '\\\\N', NULL, 'x', '00000000-0000-0000-0000-000000000000', '2149-06-06', '2299-12-31', \
               0, 0, 'a', '', '0.0.0.0', '::', [], [], {{}}, (0, ''));"
        ),
    )
    .await;
    let all = "SELECT * FROM ty ORDER BY id";
    let want = all_rows(f, &tab, all).await;
    for (i, v) in [
        (2, "-9223372036854775808"),
        (
            3,
            "115792089237316195423570985008687907853269984665640564039457584007913129639935",
        ),
        (6, "-12345678901234.5678"),
        (8, "true"),
        (9, "tab\t换行\n反斜杠\\引号'😀"),
        (10, ""),
        (16, "2024-01-02 03:04:05.678901"),
        (17, "b'c"),
        (21, "[1,NULL,-3]"),
    ] {
        assert_eq!(want[0][i], v, "第 {i} 列：{}", want[0]);
    }
    // 内容是 \N 两个字符的字符串和 NULL 分得开。
    assert_eq!(want[1][9], "\\N");
    assert_eq!(want[1][10], Value::Null);

    let names: Vec<String> = f
        .pool
        .columns(id, A, "", "ty")
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    let values: Vec<Value> = names
        .iter()
        .zip(want[0].as_array().unwrap())
        .map(|(n, v)| {
            let v = if n == "id" { json!("3") } else { v.clone() };
            json!({ "column": n, "value": { "t": "text", "v": v } })
        })
        .collect();
    let req = edits("ty", json!([{ "op": "insert", "values": values }]));
    edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    let back = first(f, &tab, "SELECT * FROM ty WHERE id = 3").await;
    for (i, name) in names.iter().enumerate().skip(1) {
        assert_eq!(back[i], want[0][i], "{name}");
    }
    ok(
        f,
        &tab,
        "DELETE FROM ty WHERE id = 3 SETTINGS mutations_sync = 1",
    )
    .await;
    f.pool.tab_close(&tab.id);
}

fn edits(table: &str, changes: Value) -> EditReq {
    serde_json::from_value(json!({ "database": A, "table": table, "changes": changes })).unwrap()
}

async fn list(f: &Fixture, id: &str, table: &str) -> Vec<Mutation> {
    clickhouse::mutations(&f.pool, id, A, table).await.unwrap()
}

/// 等表上的变更全部完成。
async fn settled(f: &Fixture, id: &str, table: &str) {
    for _ in 0..300 {
        let l = list(f, id, table).await;
        if l.iter().all(|m| m.done) {
            return;
        }
        assert!(l.iter().all(|m| m.error.is_empty()), "{l:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("变更没有完成");
}

/// 第 r 行的键，和界面一样取表数据里的值。
async fn key_of(f: &Fixture, tab: &Tab, id: &str, table: &str, filter: &str) -> Value {
    let meta = f.pool.table_meta(id, A, "", table).await.unwrap();
    let sql = format!(
        "SELECT {} FROM {table} WHERE {filter} LIMIT 1",
        meta.key.join(", ")
    );
    let row = first(f, tab, &sql).await;
    let parts = meta.key.iter().zip(row.as_array().unwrap());
    parts
        .map(|(c, v)| json!({ "column": c, "value": v }))
        .collect()
}

async fn edit_rows(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE ed (id UInt64, name String, note Nullable(String), n Decimal(10, 2) DEFAULT 5, at DateTime64(3), m Map(String, Int32), a Array(String)) \
           ENGINE = MergeTree ORDER BY id;\n\
         INSERT INTO ed (id, name, at) VALUES (1, 'one', '2024-01-02 03:04:05.678'), (2, 'two', 0), (3, 'dup', 0), (3, 'dup', 0);\n\
         CREATE TABLE lg (id Int32) ENGINE = Log; CREATE VIEW ed_v AS SELECT * FROM ed;",
    )
    .await;
    let meta = f.pool.table_meta(id, A, "", "ed").await.unwrap();
    assert_eq!(
        (meta.locked, &meta.key[0]),
        (vec!["id".into()], &meta.key[0])
    );
    assert!(meta.key.iter().any(|k| k == "name"), "{:?}", meta.key);
    for t in ["lg", "ed_v"] {
        let m = f.pool.table_meta(id, A, "", t).await.unwrap();
        assert!(m.key.is_empty(), "{t}: {:?}", m.key);
    }

    let text = |v: &str| json!({ "t": "text", "v": v });
    let set = |c: &str, v: Value| json!([{ "column": c, "value": v }]);
    let (k1, k2, k3) = (
        key_of(f, &tab, id, "ed", "id = 1").await,
        key_of(f, &tab, id, "ed", "id = 2").await,
        key_of(f, &tab, id, "ed", "id = 3").await,
    );
    let mut gone = k2.clone();
    gone[0]["value"] = json!("99");
    let req = edits(
        "ed",
        json!([
            { "op": "delete", "key": gone },
            { "op": "update", "key": k3, "set": set("name", text("x")) },
            { "op": "update", "key": k1, "set": set("name", text("x")) },
            { "op": "insert", "values": set("id", text("7")) },
        ]),
    );
    let hits = edit::impact(&f.pool, &f.queries, &tab, &req).await.unwrap();
    let hits: Vec<(usize, u64)> = hits.iter().map(|h| (h.index, h.rows)).collect();
    assert_eq!(hits, [(0, 0), (1, 2)]);

    let req = edits(
        "ed",
        json!([
            { "op": "update", "key": k1, "set": [
                { "column": "name", "value": text("a'b\\中😀\n") }, { "column": "note", "value": { "t": "null" } },
                { "column": "n", "value": { "t": "default" } }, { "column": "m", "value": text("{'k':1}") },
                { "column": "a", "value": text("['x','y']") },
            ] },
            { "op": "insert", "values": [{ "column": "id", "value": text("4") }, { "column": "name", "value": text("四") }, { "column": "note", "value": text("") }] },
            { "op": "delete", "key": k2 },
        ]),
    );
    let sql = edit::preview(&f.pool, &tab, &req).await.unwrap();
    assert_eq!(sql.len(), 3, "{sql:?}");
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert!(r.mutation && r.statements == 3, "{r:?}");
    settled(f, id, "ed").await;
    assert_eq!(
        all_rows(
            f,
            &tab,
            "SELECT id, name, note, n, m, a FROM ed ORDER BY id"
        )
        .await,
        [
            json!(["1", "a'b\\中😀\n", null, "5", "{'k':1}", "['x','y']"]),
            json!(["3", "dup", null, "5", "{}", "[]"]),
            json!(["3", "dup", null, "5", "{}", "[]"]),
            json!(["4", "四", "", "5", "{}", "[]"]),
        ]
    );

    // 提交到一半出错：前面的已经生效，错误里带着完成了几处。
    let req = edits(
        "ed",
        json!([
            { "op": "insert", "values": set("id", text("5")) },
            { "op": "insert", "values": set("id", text("not a number")) },
            { "op": "insert", "values": set("id", text("6")) },
        ]),
    );
    let e = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap_err();
    let body = serde_json::to_value(&e).unwrap();
    assert_eq!(e.code, 500009, "{body}");
    assert_eq!(body["params"]["done"], "1", "{body}");
    assert_eq!(
        all_rows(f, &tab, "SELECT id FROM ed WHERE id > 4").await,
        [json!(["5"])]
    );

    // 修改合并成少量变更，结果和逐条执行一样。
    ok(
        f,
        &tab,
        "CREATE TABLE many (id UInt64, v String, n Int32) ENGINE = MergeTree ORDER BY id;\n\
         INSERT INTO many SELECT number + 1, 'a', 0 FROM numbers(150)",
    )
    .await;
    let update = |id: u32, n: &str| {
        json!({ "op": "update", "key": [{ "column": "id", "value": id.to_string() }], "set": [
            { "column": "v", "value": text(&format!("u{id}")) }, { "column": "n", "value": text(n) },
        ] })
    };
    let mut changes: Vec<Value> = (1..=120).map(|i| update(i, "1")).collect();
    changes[70] = update(9999, "1");
    let req = edits("many", Value::Array(changes));
    let hits = edit::impact(&f.pool, &f.queries, &tab, &req).await.unwrap();
    let hits: Vec<(usize, u64)> = hits.iter().map(|h| (h.index, h.rows)).collect();
    assert_eq!(hits, [(70, 0)]);
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!((r.statements, r.requests, r.mutation), (120, 3, true));
    settled(f, id, "many").await;
    assert_eq!(
        all_rows(
            f,
            &tab,
            "SELECT count(), countIf(v = concat('u', toString(id)) AND n = 1), countIf(v = 'a') FROM many"
        )
        .await,
        [json!(["150", "119", "31"])]
    );

    // 删除和修改各自合并。
    let delete =
        |id: u32| json!({ "op": "delete", "key": [{ "column": "id", "value": id.to_string() }] });
    let mut changes: Vec<Value> = (1..=100).map(delete).collect();
    changes[70] = delete(9999);
    changes.extend((101..=110).map(|i| update(i, "2")));
    let req = edits("many", Value::Array(changes));
    let hits = edit::impact(&f.pool, &f.queries, &tab, &req).await.unwrap();
    let hits: Vec<(usize, u64)> = hits.iter().map(|h| (h.index, h.rows)).collect();
    assert_eq!(hits, [(70, 0)]);
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!((r.statements, r.requests, r.mutation), (110, 2, true));
    settled(f, id, "many").await;
    assert_eq!(
        all_rows(
            f,
            &tab,
            "SELECT count(), countIf(id <= 100), countIf(n = 2) FROM many"
        )
        .await,
        [json!(["51", "1", "10"])]
    );

    // 有投影的表不能用轻量删除，改用 ALTER TABLE ... DELETE。
    ok(
        f,
        &tab,
        "CREATE TABLE pj (id UInt64, v String, PROJECTION p (SELECT v, count() GROUP BY v)) ENGINE = MergeTree ORDER BY id;\n\
         INSERT INTO pj VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd');",
    )
    .await;
    let key = key_of(f, &tab, id, "pj", "id = 1").await;
    let req = edits("pj", json!([{ "op": "delete", "key": key }]));
    edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    settled(f, id, "pj").await;
    let keys = [
        key_of(f, &tab, id, "pj", "id = 3").await,
        key_of(f, &tab, id, "pj", "id = 4").await,
    ];
    let req = edits(
        "pj",
        json!([{ "op": "delete", "key": keys[0] }, { "op": "delete", "key": keys[1] }]),
    );
    let r = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!((r.statements, r.requests, r.mutation), (2, 1, true));
    settled(f, id, "pj").await;
    assert_eq!(all_rows(f, &tab, "SELECT id FROM pj").await, [json!(["2"])]);
    f.pool.tab_close(&tab.id);
}

/// 一直失败的变更能看到原因，取消后不再重试。
async fn mutations(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "ALTER TABLE ed UPDATE name = toString(throwIf(id = 1, 'bad row')) WHERE 1",
    )
    .await;
    let mut failing = None;
    for _ in 0..100 {
        let l = list(f, id, "ed").await;
        failing = l.into_iter().find(|m| !m.done && !m.error.is_empty());
        if failing.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let m = failing.expect("没有看到失败的变更");
    assert!(m.error.contains("bad row"), "{m:?}");
    clickhouse::kill_mutation(&f.pool, id, A, "ed", &m.id)
        .await
        .unwrap();
    assert!(!list(f, id, "ed").await.iter().any(|x| x.id == m.id));
    f.pool.tab_close(&tab.id);
}

async fn object_op(f: &Fixture, id: &str, op: Value) -> rain_data::error::ApiResult<()> {
    let req: ObjectReq = serde_json::from_value(json!({ "database": A, "op": op })).unwrap();
    object::run(&f.pool, id, &req).await.map(|_| ())
}

/// 表、视图、物化视图和字典：列出、查看 DDL、重命名、复制、清空、删除。
async fn objects(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    let auth = conn("", 0);
    ok(
        f,
        &tab,
        &format!(
            "CREATE TABLE src (id UInt64, name String) ENGINE = MergeTree ORDER BY id;\n\
             CREATE TABLE agg (name String, n UInt64) ENGINE = SummingMergeTree ORDER BY name;\n\
             CREATE VIEW v_src AS SELECT id FROM src;\n\
             CREATE MATERIALIZED VIEW mv_src TO agg AS SELECT name, count() AS n FROM src GROUP BY name;\n\
             CREATE DICTIONARY dict_src (id UInt64, name String) PRIMARY KEY id \
               SOURCE(CLICKHOUSE(TABLE 'src' DB 'rd_a' USER '{}' PASSWORD '{}')) LAYOUT(FLAT()) LIFETIME(0);\n\
             INSERT INTO src VALUES (1, 'a'), (2, 'b');",
            auth.user, auth.password
        ),
    )
    .await;
    assert_eq!(
        first(
            f,
            &tab,
            "SELECT dictGet('rd_a.dict_src', 'name', toUInt64(2))"
        )
        .await,
        json!(["b"])
    );
    let objects = f.pool.objects(id, A, "").await.unwrap();
    for (kind, name) in [
        (ObjectKind::Table, "src"),
        (ObjectKind::View, "v_src"),
        (ObjectKind::MaterializedView, "mv_src"),
        (ObjectKind::Dictionary, "dict_src"),
    ] {
        assert!(
            objects.iter().any(|o| o.kind == kind && o.name == name),
            "{kind:?} {name}: {objects:?}"
        );
        let ddl = f.pool.ddl(id, A, "", &obj(kind, name)).await.unwrap();
        assert!(ddl.contains(name) && ddl.starts_with("CREATE"), "{ddl}");
    }
    let op = |op: Value| object_op(f, id, op);
    op(json!({ "type": "copy", "name": "src", "to": "src_copy", "data": true }))
        .await
        .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT count() FROM src_copy").await,
        json!(["2"])
    );
    op(json!({ "type": "rename", "name": "src_copy", "to": "Src `2" }))
        .await
        .unwrap();
    op(json!({ "type": "truncate", "name": "Src `2" }))
        .await
        .unwrap();
    assert_eq!(
        first(f, &tab, "SELECT count() FROM `Src \\`2`").await,
        json!(["0"])
    );
    for (kind, name) in [
        ("table", "Src `2"),
        ("dictionary", "dict_src"),
        ("materializedView", "mv_src"),
        ("view", "v_src"),
        ("table", "agg"),
        ("table", "src"),
    ] {
        op(json!({ "type": "drop", "obj": { "kind": kind, "name": name } }))
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    f.pool.tab_close(&tab.id);
}

/// 设计器：建表后读出来和填写的一样；逐项修改；建好后不能改的项直接报错。
async fn designer(f: &Fixture, id: &str) {
    let col = |name: &str, ty: &str| ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        ..Default::default()
    };
    let table = TableDef {
        name: "des".into(),
        columns: vec![
            ColumnDef {
                comment: "编'号".into(),
                ..col("id", "UInt64")
            },
            ColumnDef {
                default: "'x,)'".into(),
                codec: "ZSTD(3)".into(),
                ..col("name", "LowCardinality(String)")
            },
            col("at", "DateTime"),
            ColumnDef {
                ttl: "at + toIntervalYear(1)".into(),
                ..col("note", "Nullable(String)")
            },
            ColumnDef {
                generated: "id * 2".into(),
                stored: true,
                ..col("twice", "UInt64")
            },
        ],
        indexes: vec![IndexDef {
            name: "ix_name".into(),
            columns: vec![IndexPart {
                expr: "name".into(),
                ..Default::default()
            }],
            kind: "bloom_filter(0.01)".into(),
            granularity: Some(4),
            ..Default::default()
        }],
        checks: vec![CheckDef {
            name: "ck".into(),
            expr: "id > 0".into(),
        }],
        engine: "ReplacingMergeTree(at)".into(),
        partition_by: "toYYYYMM(at)".into(),
        merge_tree: MergeTree {
            order_by: "(id, name)".into(),
            primary_key: "id".into(),
            ttl: "at + toIntervalYear(5)".into(),
            settings: "index_granularity = 4096".into(),
            ..Default::default()
        },
        comment: "设计'器".into(),
        ..Default::default()
    };
    let save = async |original: Option<TableDef>, table: TableDef| {
        let req = DesignReq {
            database: A.into(),
            schema: String::new(),
            original,
            table,
        };
        design::save(&f.pool, id, &req).await
    };
    let load = async |name: &str| design::load(&f.pool, id, A, "", name).await.unwrap();
    save(None, table.clone()).await.unwrap();
    let old = load("des").await;
    assert_eq!(old.columns.len(), 5);
    assert_eq!(old.engine, table.engine);
    assert_eq!(old.partition_by, table.partition_by);
    assert_eq!(old.merge_tree.order_by, table.merge_tree.order_by);
    assert_eq!(old.merge_tree.primary_key, "id");
    assert_eq!(old.columns[1].codec, "ZSTD(3)");
    assert_eq!(old.columns[4].generated, "id * 2");
    assert_eq!(
        (old.comment.as_str(), old.columns[0].comment.as_str()),
        ("设计'器", "编'号")
    );
    // 没有改动时不生成语句。
    let req = DesignReq {
        database: A.into(),
        schema: String::new(),
        original: Some(old.clone()),
        table: old.clone(),
    };
    let sql = design::statements(&f.pool, id, &req).await.unwrap();
    assert!(sql.is_empty(), "{sql:?}");

    let mut new = old.clone();
    new.name = "des2".into();
    new.comment = "新".into();
    new.columns[1].codec.clear();
    new.columns[1].default.clear();
    new.columns[3].name = "note2".into();
    new.columns[3].ttl.clear();
    new.columns.insert(1, col("extra", "Array(Int32)"));
    new.indexes[0].kind = "set(100)".into();
    new.checks.clear();
    new.merge_tree.ttl.clear();
    new.merge_tree.settings = "index_granularity = 4096, min_bytes_for_wide_part = 0".into();
    new.merge_tree.projections = Vec::new();
    save(Some(old.clone()), new).await.unwrap();
    let now = load("des2").await;
    let names: Vec<&str> = now.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "extra", "name", "at", "note2", "twice"]);
    assert!(now.columns[2].codec.is_empty() && now.columns[2].default.is_empty());
    assert!(now.columns[4].ttl.is_empty() && now.checks.is_empty());
    assert_eq!(now.indexes[0].kind, "set(100)");
    assert!(now.merge_tree.ttl.is_empty(), "{:?}", now.merge_tree);
    assert!(
        now.merge_tree
            .settings
            .contains("min_bytes_for_wide_part = 0"),
        "{:?}",
        now.merge_tree
    );

    let mut fixed = now.clone();
    fixed.merge_tree.order_by = "id".into();
    let e = save(Some(now), fixed).await.unwrap_err();
    let body = serde_json::to_string(&e).unwrap();
    assert!(body.contains("err.design.fixed"), "{body}");
}

async fn lint_and_plan(f: &Fixture, id: &str) {
    let info = f.pool.lint_info(id, A).await.unwrap();
    let svc = LintService::default();
    svc.set(id, A, DbKind::Clickhouse, &info);
    let keys = |sql: &str| -> Vec<&'static str> {
        let req = LintReq {
            kind: DbKind::Clickhouse,
            sql: sql.into(),
            conn_id: Some(id.into()),
            database: A.into(),
            mode: LintMode::Full,
            columns: [(
                "item".to_string(),
                ["id", "name", "price", "tags"].map(String::from).to_vec(),
            )]
            .into(),
            columns_schema: A.into(),
            other_columns: Vec::new(),
            loose: false,
        };
        svc.lint(&req).into_iter().map(|d| d.message.i18n).collect()
    };
    let tab = tab_on(f, id, A).await;
    for sql in [
        "SELECT id, name FROM item PREWHERE id > 1 WHERE price > 1 LIMIT 1 BY name LIMIT 10",
        "SELECT arrayMap(x -> x || 'a', tags) FROM item",
        "SELECT id, t FROM item ARRAY JOIN tags AS t",
        "WITH 1 AS one SELECT one + id FROM item SETTINGS max_threads = 1",
        "SELECT * FROM system.tables LIMIT 1",
        "SELECT * FROM numbers(3)",
        "SELECT count() FROM item GROUP BY name WITH TOTALS",
        "SELECT 1 FORMAT JSON",
    ] {
        assert!(keys(sql).is_empty(), "{sql}: {:?}", keys(sql));
        ok(f, &tab, sql).await;
    }
    // item 是普通的 MergeTree，不能带 FINAL 执行，只检查语法。
    let sql = "SELECT id FROM item FINAL PREWHERE id > 1";
    assert!(keys(sql).is_empty(), "{sql}: {:?}", keys(sql));
    assert_eq!(keys("SELECT nme FROM item"), ["lint.unknownColumnBare"]);
    assert_eq!(keys("SELECT * FROM no_such_table"), ["lint.unknownTable"]);

    let plan = f
        .queries
        .explain(&tab, "SELECT * FROM item WHERE id = 1", 0)
        .await
        .unwrap();
    assert!(!plan.nodes.is_empty(), "{plan:?}");
    f.pool.tab_close(&tab.id);
}

/// 由服务器转换格式的导出和导入：往返后逐值相等。
async fn server_formats(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(f, &tab, "CREATE TABLE ty2 AS ty").await;
    let all = |t: &str| format!("SELECT * FROM {t} ORDER BY id");
    let want = all_rows(f, &tab, &all("ty")).await;
    let dir = f.dir.join("clickhouse");
    std::fs::create_dir_all(&dir).unwrap();
    let load = async |req: Value| {
        let req: clickhouse::ImportReq = serde_json::from_value(req).unwrap();
        let tasks = Tasks::default();
        clickhouse::import(&f.pool, &tasks, "t", &req, Channel::new(|_| Ok(()))).await
    };
    for (n, options) in [
        json!({ "format": "csv", "header": true, "delimiter": ";" }),
        json!({ "format": "csv", "header": false }),
        json!({ "format": "tsv", "header": true }),
        json!({ "format": "json", "array": true }),
        json!({ "format": "json", "array": false }),
        json!({ "format": "parquet" }),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.join(format!("{n}.dat"));
        let req: ExportReq = serde_json::from_value(json!({
            "path": path, "options": { "format": "csv" }, "table": { "database": A, "table": "ty" }, "server": options,
        }))
        .unwrap();
        let r = export::run(&f.queries, &tab, &req, Channel::new(|_| Ok(())))
            .await
            .unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        assert_eq!(r.bytes, Some(size), "{options}");
        let mut req = json!({ "connId": id, "database": A, "table": "ty2", "path": path });
        req.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let r = load(req).await.unwrap_or_else(|e| panic!("{options}: {e}"));
        assert_eq!(r.rows, 2, "{options}");
        assert_eq!(all_rows(f, &tab, &all("ty2")).await, want, "{options}");
        ok(f, &tab, "TRUNCATE TABLE ty2").await;
    }

    // GBK 编码的文件；多余的列要打开忽略才能导入。
    ok(
        f,
        &tab,
        "CREATE TABLE gbk (id Int32, name String) ENGINE = Memory",
    )
    .await;
    let path = dir.join("gbk.csv");
    let (text, _, _) = encoding_rs::GBK.encode("name,id,more\n中文,1,x\n");
    std::fs::write(&path, text).unwrap();
    let mut req = json!({
        "connId": id, "database": A, "table": "gbk", "path": path, "format": "csv", "header": true, "delimiter": ",", "encoding": "gbk",
    });
    assert!(load(req.clone()).await.is_err());
    req["skipUnknown"] = json!(true);
    load(req).await.unwrap();
    assert_eq!(
        all_rows(f, &tab, "SELECT id, name FROM gbk").await,
        [json!(["1", "中文"])]
    );
    f.pool.tab_close(&tab.id);
}

/// 导入向导：没有事务，出错停止时已经写入的行保留。
async fn import_wizard(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE imp (id Int32, name Nullable(String), at DateTime) ENGINE = MergeTree ORDER BY id",
    )
    .await;
    let csv = f.dir.join("ch-in.csv");
    std::fs::create_dir_all(&f.dir).unwrap();
    let req = |mode: &str| {
        let map: Vec<Value> = ["id", "name", "at"]
            .iter()
            .enumerate()
            .map(|(i, c)| json!({ "source": i, "target": c }))
            .collect();
        json!({
            "connId": id, "database": A, "schema": "", "path": csv,
            "source": { "format": "csv", "header": true }, "table": "imp", "columns": map,
            "mode": mode, "key": ["id"], "emptyAsNull": true,
        })
    };
    let names = "SELECT name FROM imp ORDER BY id";
    std::fs::write(
        &csv,
        "id,name,at\n1,一,2024-01-02 03:04:05\n2,,2024-01-02 03:04:05\n",
    )
    .unwrap();
    let r = import_data(f, req("append")).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 0), "{:?}", r.log);
    assert_eq!(
        all_rows(f, &tab, names).await,
        [json!(["一"]), json!([null])]
    );
    assert!(import_data(f, req("upsert")).await.is_err());

    std::fs::write(&csv, "id,name,at\n3,三,2024-01-02 03:04:05\n").unwrap();
    let r = import_data(f, req("replace")).await.unwrap();
    assert_eq!((r.imported, r.errors), (1, 0), "{:?}", r.log);
    assert_eq!(all_rows(f, &tab, names).await, [json!(["三"])]);

    // 转换不了的值只跳过那一行。
    std::fs::write(
        &csv,
        "id,name,at\n4,四,2024-01-02 03:04:05\n5,五,not a date\n6,六,2024-01-02 03:04:05\n",
    )
    .unwrap();
    let mut bad = req("append");
    bad["continueOnError"] = json!(true);
    let r = import_data(f, bad).await.unwrap();
    assert_eq!((r.imported, r.errors), (2, 1), "{:?}", r.log);
    let r = import_data(f, req("append")).await.unwrap();
    assert!(!r.rolled_back, "{r:?}");
    f.pool.tab_close(&tab.id);
}

/// 转储后在另一个库里还原，对象和数据一样。
async fn dump_restore(f: &Fixture, id: &str) {
    let tab = tab_on(f, id, A).await;
    ok(
        f,
        &tab,
        "CREATE TABLE d_src (id UInt64, name String) ENGINE = MergeTree ORDER BY id;\n\
         CREATE TABLE d_agg (name String, n UInt64) ENGINE = SummingMergeTree ORDER BY name;\n\
         CREATE MATERIALIZED VIEW d_mv TO d_agg AS SELECT name, count() AS n FROM d_src GROUP BY name;\n\
         CREATE VIEW d_v AS SELECT name FROM d_src;\n\
         INSERT INTO d_src VALUES (1, 'a'), (2, 'a'), (3, 'b');",
    )
    .await;
    let path = f.dir.join("clickhouse-dump.sql");
    let objects: Vec<Value> = [
        ("table", "ty"),
        ("table", "d_src"),
        ("table", "d_agg"),
        ("materializedView", "d_mv"),
        ("view", "d_v"),
    ]
    .iter()
    .map(|(k, n)| json!({ "kind": k, "name": n }))
    .collect();
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(json!({
        "connId": id, "database": A, "path": path, "content": "both", "drop": true, "objects": objects,
    }))
    .unwrap();
    dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    let sql = std::fs::read_to_string(&path).unwrap();
    for _ in 0..2 {
        let r = run_file(f, id, B, &path, false).await;
        assert_eq!(r.errors, 0, "{:?}\n{sql}", r.log);
    }
    let other = tab_on(f, id, B).await;
    for q in [
        "SELECT * FROM ty ORDER BY id",
        "SELECT * FROM d_src ORDER BY id",
        // 物化视图在数据之后创建，还原时不会再汇总一次。
        "SELECT name, sum(n) FROM d_agg GROUP BY name ORDER BY name",
        "SELECT name FROM d_v ORDER BY name",
    ] {
        assert_eq!(
            all_rows(f, &other, q).await,
            all_rows(f, &tab, q).await,
            "{q}\n{sql}"
        );
    }
    // 还原出来的物化视图写进新的库。
    ok(f, &other, "INSERT INTO d_src VALUES (9, 'new')").await;
    assert_eq!(
        first(f, &other, "SELECT sum(n) FROM d_agg WHERE name = 'new'").await,
        json!(["1"])
    );
    assert_eq!(
        first(f, &tab, "SELECT count() FROM d_agg WHERE name = 'new'").await,
        json!(["0"])
    );
    f.pool.tab_close(&tab.id);
    f.pool.tab_close(&other.id);
}

/// 正在执行的查询和结束查询、变量、磁盘和分区、集群。
async fn monitor(f: &Fixture, id: &str) {
    assert!(!f.pool.variables(id, false, false).await.unwrap().is_empty());
    let tab = tab_on(f, id, A).await;
    let sql = "SELECT sleepEachRow(1), 'rd_kill_me' FROM numbers(100) SETTINGS max_block_size = 1";
    let (ev, ()) = tokio::join!(f.run(&tab.id, sql, 1000), async {
        for _ in 0..100 {
            let g = f.pool.processes(id).await.unwrap();
            let hit = g.rows.iter().find(|r| {
                r.iter()
                    .flatten()
                    .any(|v| v.starts_with("SELECT sleepEachRow"))
            });
            if let Some(r) = hit {
                let query = r[0].clone().unwrap();
                f.pool.kill(id, &query, true).await.unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("进程列表里没有正在执行的查询");
    });
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    assert_eq!(first(f, &tab, "SELECT 1").await, json!(["1"]));

    let s = clickhouse::storage(&f.pool, id).await.unwrap();
    assert!(!s.disks.rows.is_empty());
    assert!(
        s.partitions
            .rows
            .iter()
            .any(|r| r[0].as_deref() == Some("rd_a.item")),
        "{:?}",
        s.partitions
    );
    clickhouse::cluster(&f.pool, id).await.unwrap();
    f.pool.tab_close(&tab.id);
}

/// 只读连接：每种写入都被拒绝，查询和会话设置照常。
async fn readonly(f: &Fixture, server: &Connection, writable: &str) {
    let mut c = server.clone();
    c.read_only = true;
    let id = f.save(c);
    let tab = tab_on(f, &id, A).await;
    for sql in [
        "INSERT INTO item (id) VALUES (9)",
        "INSERT INTO item SELECT * FROM item",
        "INSERT INTO FUNCTION file('x.csv') SELECT 1",
        "ALTER TABLE item UPDATE name = 'x' WHERE 1",
        "ALTER TABLE item DELETE WHERE 1",
        "ALTER TABLE item ADD COLUMN z Int32",
        "DELETE FROM item WHERE 1",
        "SELECT 1; DELETE FROM item WHERE 1",
        "TRUNCATE TABLE item",
        "DROP TABLE item",
        "DETACH TABLE item",
        "RENAME TABLE item TO item2",
        "EXCHANGE TABLES item AND ed",
        "CREATE TABLE ro (id Int32) ENGINE = Memory",
        "CREATE DATABASE rd_ro",
        "OPTIMIZE TABLE item FINAL",
        "SYSTEM FLUSH LOGS",
        "GRANT SELECT ON *.* TO default",
        "CREATE USER rd_ro",
        "KILL MUTATION WHERE 1",
        "SET readonly = 0; DROP TABLE item",
    ] {
        let ev = f.run(&tab.id, sql, 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{sql}: {ev:?}");
    }
    ok(
        f,
        &tab,
        "SET max_threads = 1; WITH c AS (SELECT * FROM item) SELECT * FROM c; EXPLAIN SELECT 1; SHOW TABLES",
    )
    .await;
    let req = edits(
        "item",
        json!([{ "op": "insert", "values": [{ "column": "id", "value": { "t": "text", "v": "9" } }] }]),
    );
    assert!(
        edit::apply(&f.pool, &f.queries, &tab, &req, false)
            .await
            .is_err()
    );
    f.pool.close(&id);
    let tab = tab_on(f, writable, A).await;
    assert_eq!(
        first(f, &tab, "SELECT count() FROM item").await,
        json!(["3"])
    );
    f.pool.tab_close(&tab.id);
}
