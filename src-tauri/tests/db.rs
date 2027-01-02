//! 从连接配置到执行结果的完整流程：连接服务、会话池、查询服务一起测。
//! SQLite 总是运行；MySQL、PostgreSQL、Redis、Elasticsearch 和 OpenSearch 在 docker（tests/docker）里运行，
//! 需要 docker compose v2，本机没有 docker 或设置了 RAIN_DATA_SKIP_DOCKER 时跳过。结束时删除容器。

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use rain_data::config::ProxySettings;
use rain_data::core::db::{Cell, DbKind, ObjRef, ObjectKind, SslConfig, SslMode, ValueKind};
use rain_data::core::import::{Format as ImportFormat, SourceOptions};
use rain_data::core::proxy::{ProxyConfig, ProxyKind};
use rain_data::core::redis::server::AclEdit;
use rain_data::core::redis::{Bytes, Expect, KvOp, NewValue};
use rain_data::core::schema::{
    CheckDef, ColumnDef, DefaultGrant, DefaultObject, ForeignKeyDef, Grant, GrantLevel, IndexDef,
    IndexPart, RoleGrant, RoutineParam, TableDef, UserDef, ViewDef,
};
use rain_data::core::search::bulk::Action as BulkAction;
use rain_data::core::search::query::{Filter, Node as QueryNode, Op as QueryOp, Rule, SortKey};
use rain_data::core::sql::ddl::Maintain;
use rain_data::core::sql::dml;
use rain_data::core::sql::lint::LintMode;
use rain_data::core::ssh::known_hosts::HostKeyStore;
use rain_data::core::ssh::{SshAuth, SshHost, keyfile};
use rain_data::core::sync::diff::{DiffStatus, ObjectSelection, Step};
use rain_data::events::{self, EventSink, NoopSink};
use rain_data::model::{Connection, ProxyMode, SaveConnReq, SearchAuth, SearchConfig, SshProfile};
use rain_data::secrets::{MemoryBackend, Secrets};
use rain_data::service::conn::ConnService;
use rain_data::service::connfile;
use rain_data::service::data_sync::{
    self, CompareResult as DsResult, DataSyncs, ExecReq, Op as DsOp,
};
use rain_data::service::data_transfer::{self, TransferReq};
use rain_data::service::design::{self, DesignReq};
use rain_data::service::dump::{self, DumpReq};
use rain_data::service::edit::{self, CellReq, EditReq, RowsReq};
use rain_data::service::export::{self, ExportReq};
use rain_data::service::hostkey::HostKeyService;
use rain_data::service::import::{self, ImportReq, ImportResult};
use rain_data::service::kv::{BatchAction, BatchReq, MemberRef, ScanReq, ZsetQuery};
use rain_data::service::lint::{LintReq, LintService};
use rain_data::service::object::{self, ObjectReq};
use rain_data::service::pool::{DbPool, Tab};
use rain_data::service::query::{BulkOpts, PageReq, QueryService, Sort};
use rain_data::service::routine::{self, CallReq, RoutineReq};
use rain_data::service::schema_sync::{
    self, CompareReq, CompareResult, RunReq, SchemaSyncs, SnapshotReq,
};
use rain_data::service::search::{ConsoleCall, DocExportReq, DocFormat, DocImportReq, DocsReq};
use rain_data::service::sqlfile::{self, RunFileReq, RunFileResult};
use rain_data::service::task::Tasks;
use rain_data::service::tunnel::{TunnelService, TunnelSpec};
use rain_data::service::user::{self, DropReq, UserReq};
use rain_data::service::view::{self, ViewReq};
use rain_data::store::ConnStore;
use serde_json::{Value, json};
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[path = "clickhouse/flow.rs"]
mod clickhouse;
#[path = "dameng/flow.rs"]
mod dameng;
#[path = "dameng/admin.rs"]
mod dameng_admin;
#[path = "dameng/ssl.rs"]
mod dameng_ssl;
#[path = "dameng/sync.rs"]
mod dameng_sync;
#[path = "dameng/units.rs"]
mod dameng_units;
#[path = "mssql/flow.rs"]
mod mssql;
#[path = "mssql/admin.rs"]
mod mssql_admin;
#[path = "mssql/sync.rs"]
mod mssql_sync;
#[path = "oracle/flow.rs"]
mod oracle;
#[path = "oracle/jobs.rs"]
mod oracle_jobs;
#[path = "oracle/monitor.rs"]
mod oracle_monitor;
#[path = "oracle/partitions.rs"]
mod oracle_partitions;
#[path = "oracle/tls.rs"]
mod oracle_tls;
#[path = "oracle/units.rs"]
mod oracle_units;
#[path = "oracle/users.rs"]
mod oracle_users;

const COMPOSE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/docker/compose.yaml");
/// 只用来发现卡住：CI 上 SQLite 逐条提交时每条都要等写盘，同时还在启动容器，一千多条要跑一分钟左右。
const WAIT: Duration = Duration::from_secs(180);

struct Fixture {
    conns: Arc<ConnService>,
    pool: Arc<DbPool>,
    queries: Arc<QueryService>,
    tunnels: Arc<TunnelService>,
    trust: Arc<AutoTrust>,
    dir: std::path::PathBuf,
}

/// 收到指纹确认请求时自动回答信任，记录问过哪些主机。
#[derive(Default)]
struct AutoTrust {
    svc: OnceLock<Weak<HostKeyService>>,
    asked: Mutex<Vec<String>>,
}

impl EventSink for AutoTrust {
    fn emit(&self, event: &str, payload: Value) {
        if event != events::HOST_KEY {
            return;
        }
        self.asked
            .lock()
            .unwrap()
            .push(payload["host"].as_str().unwrap_or_default().to_string());
        if let Some(svc) = self.svc.get().and_then(Weak::upgrade) {
            svc.answer(payload["requestId"].as_str().unwrap(), true)
                .unwrap();
        }
    }
}

impl Fixture {
    fn new() -> Fixture {
        let dir = std::env::temp_dir().join(format!("rdata-it-{}", rain_data::util::new_id()));
        let trust = Arc::new(AutoTrust::default());
        let host_keys = HostKeyService::new(
            HostKeyStore::new(dir.join("known_hosts"), vec![]),
            trust.clone(),
        );
        let _ = trust.svc.set(Arc::downgrade(&host_keys));
        let tunnels = TunnelService::new(host_keys);
        let conns = Arc::new(ConnService::new(
            ConnStore::new(dir.join("connections.json")),
            dir.join("ssh.json"),
            Secrets::new(Box::new(MemoryBackend::default())),
            Arc::new(NoopSink),
            tunnels.clone(),
        ));
        Fixture {
            pool: DbPool::new(conns.clone()),
            conns,
            queries: Arc::new(QueryService::default()),
            tunnels,
            trust,
            dir,
        }
    }

    fn save(&self, conn: Connection) -> String {
        self.conns
            .save(SaveConnReq {
                conn,
                clear_password: false,
            })
            .unwrap()
            .conn
            .id
    }

    /// 保存一个 SSH 配置（jumps 是依次经过的跳板机），返回 ID。
    fn ssh(&self, server: SshHost, jumps: Vec<SshHost>) -> String {
        self.conns
            .ssh()
            .save(SshProfile {
                server,
                jumps,
                ..Default::default()
            })
            .unwrap()
            .profile
            .id
    }

    /// 执行 sql 并收集全部事件，直到 finished。每收到一批行就确认一次。
    async fn run(&self, tab_id: &str, sql: &str, max_rows: usize) -> Vec<Value> {
        self.run_with(tab_id, sql, false, max_rows).await
    }

    async fn run_with(&self, tab_id: &str, sql: &str, manual: bool, max_rows: usize) -> Vec<Value> {
        self.run_opts(tab_id, sql, manual, None, max_rows).await
    }

    /// 批量执行，见 service/query/bulk.rs。
    async fn run_bulk(&self, tab_id: &str, sql: &str, manual: bool, opts: BulkOpts) -> Vec<Value> {
        self.run_opts(tab_id, sql, manual, Some(opts), 100).await
    }

    async fn run_opts(
        &self,
        tab_id: &str,
        sql: &str,
        manual: bool,
        bulk: Option<BulkOpts>,
        max_rows: usize,
    ) -> Vec<Value> {
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (sink, queries, id) = (events.clone(), self.queries.clone(), tab_id.to_string());
        let ch = Channel::new(move |body| {
            let InvokeResponseBody::Json(s) = body else {
                panic!("应该是 JSON");
            };
            let v: Value = serde_json::from_str(&s).unwrap();
            if v["type"] == "rows" {
                queries.ack(&id);
            }
            sink.lock().unwrap().push(v);
            Ok(())
        });
        let tab = self.pool.tab(tab_id).unwrap();
        self.queries
            .run(tab, sql.to_string(), 0, manual, bulk, max_rows, ch)
            .unwrap();
        wait_finished(&events).await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn wait_finished(events: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        {
            let ev = events.lock().unwrap();
            if ev.last().is_some_and(|e| e["type"] == "finished") {
                return ev.clone();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "执行超时：{:?}",
            events.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn of_type<'a>(events: &'a [Value], ty: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == ty).collect()
}

fn row_count(events: &[Value]) -> usize {
    of_type(events, "rows")
        .iter()
        .map(|e| e["rows"].as_array().unwrap().len())
        .sum()
}

/// 三种数据库共同的流程。blob 是二进制列的类型名。
async fn exercise(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    let info = f.pool.open(id, None).await.unwrap();
    assert!(!info.server_version.is_empty());
    if kind != DbKind::Sqlite {
        assert!(
            info.databases.iter().any(|d| d == database),
            "{:?}",
            info.databases
        );
    }
    // 底部栏的延迟：元数据会话空闲时测得到，没打开的连接报会话不存在。
    assert!(f.pool.ping(id).await.unwrap().is_some());
    assert_eq!(f.pool.ping("no-such-conn").await.unwrap_err().code, 300002);
    let tab = f.pool.tab_open(id, database).await.unwrap();

    let blob = match kind {
        DbKind::Postgres => "bytea",
        _ => "blob",
    };
    let script = format!(
        "DROP TABLE IF EXISTS item;\n\
         CREATE TABLE item (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, price DECIMAL(10, 2), data {blob});\n\
         INSERT INTO item VALUES (1, '苹果', 1.50, NULL), (2, 'pear', 2.25, NULL), (3, 'plum', NULL, NULL);\n\
         SELECT id, name, price FROM item ORDER BY id;"
    );
    let ev = f.run(&tab.id, &script, 1000).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(of_type(&ev, "stmt").len(), 4);
    assert_eq!(of_type(&ev, "stmt")[3]["total"], 4);
    let done = of_type(&ev, "done");
    assert_eq!(done[2]["affected"], 3, "{ev:?}");
    let cols = &of_type(&ev, "columns")[0]["columns"];
    assert_eq!(cols[0]["name"], "id");
    assert_eq!(cols[0]["numeric"], true);
    let rows = &of_type(&ev, "rows")[0]["rows"];
    assert_eq!(rows[0][1], "苹果");
    assert_eq!(rows[0][2].as_str().unwrap().trim_end_matches('0'), "1.5");
    assert_eq!(rows[2][2], Value::Null);

    // 出错时停在出错的语句，PostgreSQL 和 SQLite 之外 MySQL 不返回位置。
    let sql = "SELECT 1; SELECT nosuch FROM item; SELECT 2";
    let ev = f.run(&tab.id, sql, 1000).await;
    assert_eq!(of_type(&ev, "stmt").len(), 2);
    let err = &of_type(&ev, "error")[0]["error"];
    assert_eq!(err["code"], 400001);
    if kind == DbKind::Postgres {
        assert_eq!(err["position"], sql.find("nosuch").unwrap());
    }

    // 最多读取 max_rows 行。
    let ev = f
        .run(
            &tab.id,
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 900) SELECT x FROM n",
            700,
        )
        .await;
    assert_eq!(row_count(&ev), 700);
    assert_eq!(of_type(&ev, "done")[0]["truncated"], true);

    // 对象树。
    let objects = f.pool.objects(id, database, schema).await.unwrap();
    let item = objects
        .iter()
        .find(|o| o.name == "item")
        .expect("有 item 表");
    assert_eq!(item.kind, ObjectKind::Table);
    // 快速打开：PostgreSQL 只读传入的数据库。
    let relations = f.pool.relations(id, &[database.to_string()]).await.unwrap();
    let hit = relations
        .iter()
        .find(|r| r.name == "item")
        .expect("快速打开里有 item 表");
    assert_eq!(
        (hit.database.as_str(), hit.schema.as_str(), hit.kind),
        (database, schema, ObjectKind::Table)
    );
    if kind == DbKind::Postgres {
        assert!(f.pool.relations(id, &[]).await.unwrap().is_empty());
    }
    let columns = f.pool.columns(id, database, schema, "item").await.unwrap();
    assert_eq!(columns.len(), 4);
    assert!(columns[0].primary_key);
    assert!(!columns[1].nullable);
    assert!(
        columns
            .iter()
            .all(|c| c.value_kind == ValueKind::Plain && c.options.is_empty())
    );

    // 枚举、SET、布尔列的可选值，按定义顺序。
    let script = match kind {
        DbKind::Mysql => {
            "DROP TABLE IF EXISTS opt;\n\
             CREATE TABLE opt (id INT PRIMARY KEY, mood ENUM('sad','it''s ok','happy'), perm SET('r','w','x'), flag TINYINT(1));"
        }
        DbKind::Postgres => {
            "DROP TABLE IF EXISTS opt;\n\
             DROP DOMAIN IF EXISTS mood_d;\n\
             DROP TYPE IF EXISTS mood;\n\
             CREATE TYPE mood AS ENUM ('sad', 'it''s ok', 'happy');\n\
             CREATE DOMAIN mood_d AS mood;\n\
             CREATE TABLE opt (id INT PRIMARY KEY, mood mood, mood2 mood_d, flag BOOLEAN);"
        }
        _ => {
            "DROP TABLE IF EXISTS opt;\n\
             CREATE TABLE opt (id INT PRIMARY KEY, flag BOOLEAN);"
        }
    };
    let ev = f.run(&tab.id, script, 1000).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let opt = f.pool.columns(id, database, schema, "opt").await.unwrap();
    let col = |name: &str| {
        opt.iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("没有列 {name}"))
    };
    let moods = vec!["sad".to_string(), "it's ok".into(), "happy".into()];
    assert_eq!(col("id").value_kind, ValueKind::Plain);
    match kind {
        DbKind::Mysql => {
            assert_eq!(
                (col("mood").value_kind, &col("mood").options),
                (ValueKind::Enum, &moods)
            );
            assert_eq!(col("perm").value_kind, ValueKind::Set);
            assert_eq!(col("perm").options, ["r", "w", "x"]);
            assert_eq!(
                (col("flag").value_kind, col("flag").options.as_slice()),
                (ValueKind::Bool, ["1", "0"].map(String::from).as_slice())
            );
        }
        DbKind::Postgres => {
            assert_eq!(
                (col("mood").value_kind, &col("mood").options),
                (ValueKind::Enum, &moods)
            );
            assert_eq!(
                (col("mood2").value_kind, &col("mood2").options),
                (ValueKind::Enum, &moods),
                "基于枚举的域"
            );
            assert_eq!(col("flag").value_kind, ValueKind::Bool);
            assert_eq!(col("flag").options, ["t", "f"]);
        }
        _ => {
            assert_eq!(col("flag").value_kind, ValueKind::Bool);
            assert_eq!(col("flag").options, ["1", "0"]);
        }
    }
    let cleanup = if kind == DbKind::Postgres {
        "DROP TABLE opt; DROP DOMAIN mood_d; DROP TYPE mood;"
    } else {
        "DROP TABLE opt;"
    };
    assert!(of_type(&f.run(&tab.id, cleanup, 1000).await, "error").is_empty());

    // 表数据分页。
    let mut req = PageReq {
        database: database.into(),
        schema: schema.into(),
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
    assert_eq!(page.rows.len(), 2);
    assert!(page.has_more);
    assert_eq!(page.rows[0][0].as_text(), Some("3"));
    req.page = 1;
    let page = f.queries.page(&tab, &req).await.unwrap();
    assert_eq!(page.rows.len(), 1);
    assert!(!page.has_more);
    assert_eq!(f.queries.count(&tab, &req).await.unwrap().count, 3);
    req.filter = "price > 2".into();
    let c = f.queries.count(&tab, &req).await.unwrap();
    assert_eq!(c.count, 1);
    assert!(
        c.sql.starts_with("SELECT COUNT(*) FROM ") && c.sql.ends_with(" WHERE price > 2"),
        "{}",
        c.sql
    );

    edit_table(f, id, &tab, database, schema).await;

    f.pool.close(id);
    assert!(!f.pool.is_open(id));
    assert!(f.pool.tab(&tab.id).is_err());
}

/// 表数据编辑：定位行的键、事务提交、行不存在或语句出错时整体回滚。
async fn edit_table(f: &Fixture, id: &str, tab: &Tab, database: &str, schema: &str) {
    let meta = f
        .pool
        .table_meta(id, database, schema, "item")
        .await
        .unwrap();
    assert_eq!(meta.key, ["id"]);
    let ev = f
        .run(
            &tab.id,
            "DROP TABLE IF EXISTS tag;\n\
             CREATE TABLE tag (code VARCHAR(10) NOT NULL, alt VARCHAR(10), name VARCHAR(20), UNIQUE (alt), UNIQUE (code))",
            100,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let meta = f
        .pool
        .table_meta(id, database, schema, "tag")
        .await
        .unwrap();
    assert_eq!(meta.key, ["code"]);
    assert!(meta.foreign_keys.is_empty());

    // 外键：表数据里跳转到关联记录、选择参考值时用。
    let ev = f
        .run(
            &tab.id,
            "DROP TABLE IF EXISTS item_ref;\n\
             CREATE TABLE item_ref (id INT PRIMARY KEY, item_id INT, tag_code VARCHAR(10), \
             CONSTRAINT fk_ref_item FOREIGN KEY (item_id) REFERENCES item (id), \
             CONSTRAINT fk_ref_tag FOREIGN KEY (tag_code) REFERENCES tag (code))",
            100,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let meta = f
        .pool
        .table_meta(id, database, schema, "item_ref")
        .await
        .unwrap();
    let fks: Vec<_> = meta
        .foreign_keys
        .iter()
        .map(|fk| {
            (
                fk.name.as_str(),
                fk.columns.clone(),
                fk.ref_schema.as_str(),
                fk.ref_table.as_str(),
                fk.ref_columns.clone(),
            )
        })
        .collect();
    assert_eq!(
        fks,
        [
            (
                "fk_ref_item",
                vec!["item_id".to_string()],
                "",
                "item",
                vec!["id".to_string()]
            ),
            (
                "fk_ref_tag",
                vec!["tag_code".to_string()],
                "",
                "tag",
                vec!["code".to_string()]
            ),
        ]
    );
    let ev = f.run(&tab.id, "DROP TABLE item_ref", 100).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    let req = |changes: Value| EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "item".into(),
        changes: serde_json::from_value(changes).unwrap(),
        returning: vec![],
    };
    let names = || async {
        let page = PageReq {
            database: database.into(),
            schema: schema.into(),
            table: "item".into(),
            page: 0,
            page_size: 100,
            sort: vec![Sort {
                column: "id".into(),
                desc: false,
            }],
            filter: String::new(),
        };
        let rows = f.queries.page(tab, &page).await.unwrap().rows;
        rows.iter()
            .map(|r| r[1].as_text().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };
    let text = |v: &str| serde_json::json!({ "t": "text", "v": v });

    // 新增排在最后执行；值没变的 UPDATE 也算影响一行。
    let ok = req(serde_json::json!([
        { "op": "insert", "values": [
            { "column": "id", "value": text("4") },
            { "column": "name", "value": text("a'b\\c") },
            { "column": "price", "value": { "t": "default" } },
        ] },
        { "op": "update", "key": [{ "column": "id", "value": "1" }], "set": [{ "column": "name", "value": text("苹果") }] },
        { "op": "delete", "key": [{ "column": "id", "value": "3" }] },
    ]));
    let sql = edit::preview(&f.pool, tab, &ok).await.unwrap();
    assert!(sql[0].starts_with("DELETE"), "{sql:?}");
    let r = edit::apply(&f.pool, &f.queries, tab, &ok, false)
        .await
        .unwrap();
    assert_eq!(r.statements, 3);
    assert_eq!(names().await, ["苹果", "pear", "a'b\\c"]);

    // 要修改的行不存在：之前执行的删除也回滚。
    let missing = req(serde_json::json!([
        { "op": "delete", "key": [{ "column": "id", "value": "2" }] },
        { "op": "update", "key": [{ "column": "id", "value": "99" }], "set": [{ "column": "name", "value": text("x") }] },
    ]));
    let err = edit::apply(&f.pool, &f.queries, tab, &missing, false)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500003, "{err}");
    assert_eq!(names().await, ["苹果", "pear", "a'b\\c"]);

    // 主键重复。
    let dup = req(serde_json::json!([
        { "op": "update", "key": [{ "column": "id", "value": "2" }], "set": [{ "column": "name", "value": text("x") }] },
        { "op": "insert", "values": [{ "column": "id", "value": text("1") }, { "column": "name", "value": text("dup") }] },
    ]));
    let err = edit::apply(&f.pool, &f.queries, tab, &dup, false)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500004, "{err}");
    assert_eq!(names().await, ["苹果", "pear", "a'b\\c"]);

    edit_result(f, id, tab, database, schema).await;
    batch_updates(f, tab, database, schema).await;
}

/// 删除和修改合并成少量请求提交，新增逐条执行；出错时整体回滚，错误里的序号和逐条执行时一样。
async fn batch_updates(f: &Fixture, tab: &Tab, database: &str, schema: &str) {
    let name = |s: &str| {
        if tab.kind.plsql() {
            s.to_uppercase()
        } else {
            s.to_string()
        }
    };
    let ddl = "CREATE TABLE batch_item (id INT PRIMARY KEY, name VARCHAR(50), n INT NOT NULL)";
    let ev = f.run(&tab.id, ddl, 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let text = |v: &str| json!({ "t": "text", "v": v });
    let insert = |id: u32| {
        json!({ "op": "insert", "values": [
            { "column": name("id"), "value": text(&id.to_string()) },
            { "column": name("name"), "value": text("a") },
            { "column": name("n"), "value": text("1") },
        ] })
    };
    let update = |id: u32, n: &str| {
        json!({ "op": "update", "key": [{ "column": name("id"), "value": id.to_string() }], "set": [
            { "column": name("name"), "value": text("a'b;\n-- :x ? /* 中") },
            { "column": name("n"), "value": text(n) },
        ] })
    };
    let updates = |n: &str| -> Vec<Value> { (1..=1200).map(|i| update(i, n)).collect() };
    let apply = async |changes: Vec<Value>| {
        let req = EditReq {
            database: database.into(),
            schema: schema.into(),
            table: name("batch_item"),
            changes: serde_json::from_value(Value::Array(changes)).unwrap(),
            returning: vec![],
        };
        let r = edit::apply(&f.pool, &f.queries, tab, &req, false).await;
        if let Ok(r) = &r {
            eprintln!(
                "batch_updates {:?}：{} 处修改，{} 次请求，{} ms",
                tab.kind, r.statements, r.requests, r.elapsed_ms
            );
        }
        r
    };
    let state = async || {
        let sql = "SELECT COUNT(*), SUM(n), COUNT(DISTINCT name) FROM batch_item";
        let ev = f.run(&tab.id, sql, 10).await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        of_type(&ev, "rows")[0]["rows"][0].clone()
    };

    // 新增逐条执行，同时提交的删除和修改仍然合并。
    let sqlite = tab.kind == DbKind::Sqlite;
    let r = apply((1..=1200).map(insert).collect()).await.unwrap();
    assert_eq!((r.statements, r.requests), (1200, 1200));
    let mut mixed: Vec<Value> = (1..=20).map(|i| update(i, "1")).collect();
    mixed.push(insert(1201));
    let r = apply(mixed.clone()).await.unwrap();
    assert_eq!(
        (r.statements, r.requests),
        (21, if sqlite { 21 } else { 2 })
    );
    mixed.pop();
    mixed.push(json!({ "op": "delete", "key": [{ "column": name("id"), "value": "1201" }] }));
    let r = apply(mixed).await.unwrap();
    assert_eq!(
        (r.statements, r.requests),
        (21, if sqlite { 21 } else { 1 })
    );
    assert_eq!(state().await, json!(["1200", "1200", "2"]));

    // 全部是修改：合并。
    let max = match tab.kind {
        DbKind::Sqlite => 1200,
        DbKind::Mysql | DbKind::Postgres => 3,
        _ => 6,
    };
    let r = apply(updates("2")).await.unwrap();
    assert_eq!((r.statements, r.requests), (1200, max));
    let after = json!(["1200", "2400", "1"]);
    assert_eq!(state().await, after);

    // 第 650 条出错：行不存在、值为空、值不能转换（SQLite 不检查类型）。
    let mut null = update(650, "3");
    null["set"][1]["value"] = json!({ "t": "null" });
    let mut cases = vec![(update(9999, "3"), 500003), (null, 500004)];
    if tab.kind != DbKind::Sqlite {
        cases.push((update(650, "x"), 500004));
    }
    for (bad, code) in cases {
        let mut list = updates("3");
        list[649] = bad.clone();
        let e = apply(list).await.unwrap_err();
        let body = serde_json::to_value(&e).unwrap();
        assert_eq!(e.code, code, "{:?} {bad} {body}", tab.kind);
        assert_eq!(body["params"]["n"], "650", "{:?} {bad} {body}", tab.kind);
        assert_eq!(state().await, after, "{:?} {bad}", tab.kind);
    }

    // 已经有事务时只撤销这次提交的，前面的写入还在。
    let sql = "UPDATE batch_item SET n = 100 WHERE id = 1200";
    let ev = f.run_with(&tab.id, sql, true, 10).await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    let mut list = updates("3");
    list[649] = update(9999, "3");
    assert_eq!(apply(list).await.unwrap_err().code, 500003);
    assert_eq!(state().await, json!(["1200", "2498", "1"]));
    let r = apply(updates("3")).await.unwrap();
    assert!(r.in_tx && r.requests == max, "{r:?}");
    assert_eq!(state().await, json!(["1200", "3600", "1"]));
    f.queries.end_tx(tab, false).await.unwrap();
    assert_eq!(state().await, after);

    // 删除：第 650 条的行不存在，或者被外键引用（SQLite 不一定检查外键）。
    let delete = |id: u32| json!({ "op": "delete", "key": [{ "column": name("id"), "value": id.to_string() }] });
    let deletes = |to: u32| -> Vec<Value> { (1..=to).map(delete).collect() };
    let mut list = deletes(1200);
    list[649] = delete(9999);
    let e = apply(list).await.unwrap_err();
    let body = serde_json::to_value(&e).unwrap();
    assert_eq!((e.code, &body["params"]["n"]), (500003, &json!("650")));
    assert_eq!(state().await, after);
    if !sqlite {
        for sql in [
            "CREATE TABLE batch_ref (id INT, FOREIGN KEY (id) REFERENCES batch_item (id))",
            "INSERT INTO batch_ref (id) VALUES (650)",
        ] {
            let ev = f.run(&tab.id, sql, 10).await;
            assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        }
        let e = apply(deletes(1200)).await.unwrap_err();
        let body = serde_json::to_value(&e).unwrap();
        assert_eq!(e.code, 500004, "{:?} {body}", tab.kind);
        assert_eq!(body["params"]["n"], "650", "{:?} {body}", tab.kind);
        assert_eq!(state().await, after);
        let ev = f.run(&tab.id, "DROP TABLE batch_ref", 10).await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }
    let mut list = deletes(1199);
    list.extend([update(1200, "5"), insert(1201)]);
    let r = apply(list).await.unwrap();
    assert_eq!((r.statements, r.requests), (1201, max + 1));
    assert_eq!(state().await, json!(["2", "6", "2"]));
    let ev = f.run(&tab.id, "DROP TABLE batch_item", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
}

/// 查询结果编辑：每列的来源表，手动提交模式下修改留在事务里，已有事务时用保存点，提交后按键重新读取。
async fn edit_result(f: &Fixture, id: &str, tab: &Tab, database: &str, schema: &str) {
    let ev = f
        .run(
            &tab.id,
            "SELECT id, name AS n, 1 + 1 AS two FROM item ORDER BY id",
            100,
        )
        .await;
    let cols = &of_type(&ev, "columns")[0]["columns"];
    let src = &cols[1]["source"];
    assert_eq!(src["table"], "item", "{cols}");
    assert_eq!(src["column"], "name", "{cols}");
    assert_eq!(cols[0]["source"]["column"], "id", "{cols}");
    assert!(cols[2].get("source").is_none(), "{cols}");
    match tab.kind {
        DbKind::Postgres => assert_eq!(src["schema"], schema),
        DbKind::Sqlite => assert_eq!(src["database"], "main"),
        _ => assert_eq!(src["database"], database),
    }

    let other = f.pool.tab_open(id, database).await.unwrap();
    let name_of = async |t: &Tab, id: u32| {
        let ev = f
            .run(&t.id, &format!("SELECT name FROM item WHERE id = {id}"), 10)
            .await;
        of_type(&ev, "rows")
            .first()
            .and_then(|r| r["rows"][0][0].as_str().map(String::from))
    };
    let rename = |key: &str, name: &str| {
        EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "item".into(),
        changes: serde_json::from_value(serde_json::json!([
            { "op": "update", "key": [{ "column": "id", "value": key }], "set": [{ "column": "name", "value": { "t": "text", "v": name } }] },
        ]))
        .unwrap(),
        returning: vec![],
    }
    };

    // 手动提交：修改留在事务里，别的会话看不到，回滚后不生效。
    let r = edit::apply(&f.pool, &f.queries, tab, &rename("2", "tx"), true)
        .await
        .unwrap();
    assert!(r.in_tx);
    assert_eq!(name_of(&other, 2).await.as_deref(), Some("pear"));
    f.queries.end_tx(tab, false).await.unwrap();
    assert_eq!(name_of(tab, 2).await.as_deref(), Some("pear"));

    // 已有事务：出错只撤销这次修改，之前的写入还在事务里，最后一起提交。
    let ev = f
        .run_with(
            &tab.id,
            "INSERT INTO item (id, name) VALUES (950, 'sp')",
            true,
            10,
        )
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    let err = edit::apply(&f.pool, &f.queries, tab, &rename("99", "x"), false)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500003, "{err}");
    assert_eq!(name_of(tab, 950).await.as_deref(), Some("sp"));
    let r = edit::apply(&f.pool, &f.queries, tab, &rename("2", "tx2"), false)
        .await
        .unwrap();
    assert!(r.in_tx);
    assert_eq!(name_of(&other, 950).await, None);
    f.queries.end_tx(tab, true).await.unwrap();
    assert_eq!(name_of(&other, 950).await.as_deref(), Some("sp"));

    let rows = edit::read_rows(
        &f.pool,
        &f.queries,
        tab,
        &RowsReq {
            database: database.into(),
            schema: schema.into(),
            table: "item".into(),
            columns: vec!["name".into(), "id".into()],
            keys: serde_json::from_value(serde_json::json!([
                [{ "column": "id", "value": "2" }],
                [{ "column": "id", "value": "99" }],
            ]))
            .unwrap(),
        },
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    let row = rows[0].as_ref().unwrap();
    assert_eq!(row[0].as_text(), Some("tx2"));
    assert_eq!(row[1].as_text(), Some("2"));
    assert!(rows[1].is_none());

    let ev = f
        .run(
            &tab.id,
            "DELETE FROM item WHERE id = 950; UPDATE item SET name = 'pear' WHERE id = 2",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.tab_close(&other.id);

    // 新增行带回键：自增列用默认值时取数据库生成的值，写入的键原样带回。
    let ddl = match tab.kind {
        DbKind::Mysql => {
            "CREATE TABLE auto_item (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(20))"
        }
        DbKind::Postgres => "CREATE TABLE auto_item (id SERIAL PRIMARY KEY, name VARCHAR(20))",
        _ => "CREATE TABLE auto_item (id INTEGER PRIMARY KEY AUTOINCREMENT, name VARCHAR(20))",
    };
    let ev = f.run(&tab.id, ddl, 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let req = EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "auto_item".into(),
        changes: serde_json::from_value(serde_json::json!([
            { "op": "insert", "values": [{ "column": "id", "value": { "t": "default" } }, { "column": "name", "value": { "t": "text", "v": "a" } }] },
            { "op": "insert", "values": [{ "column": "id", "value": { "t": "text", "v": "10" } }, { "column": "name", "value": { "t": "text", "v": "b" } }] },
        ]))
        .unwrap(),
        returning: vec!["id".into()],
    };
    let r = edit::apply(&f.pool, &f.queries, tab, &req, false)
        .await
        .unwrap();
    let keys: Vec<_> = r
        .inserted
        .iter()
        .map(|k| k.as_ref().and_then(|k| k[0].as_text().map(String::from)))
        .collect();
    assert_eq!(
        keys,
        [Some("1".to_string()), Some("10".to_string())],
        "{:?}",
        tab.kind
    );
    let ev = f.run(&tab.id, "DROP TABLE auto_item", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
}

/// 只读连接：查询正常，写入语句和表数据提交被拒绝。
async fn read_only(f: &Fixture, mut conn: Connection, database: &str, schema: &str) {
    conn.read_only = true;
    let id = f.save(conn);
    f.pool.open(&id, None).await.unwrap();
    let tab = f.pool.tab_open(&id, database).await.unwrap();
    let ev = f
        .run(&tab.id, "SELECT COUNT(*) FROM item; DELETE FROM item", 100)
        .await;
    assert_eq!(row_count(&ev), 1);
    let err = &of_type(&ev, "error")[0]["error"];
    assert_eq!(err["code"], 500005, "{ev:?}");
    assert_eq!(err["position"], "SELECT COUNT(*) FROM item; ".len());
    let req = EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "item".into(),
        changes: serde_json::from_value(
            serde_json::json!([{ "op": "delete", "key": [{ "column": "id", "value": "1" }] }]),
        )
        .unwrap(),
        returning: vec![],
    };
    let err = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500005);
    f.pool.close(&id);
}

/// 手动提交：写入在提交前别的会话看不到，回滚后不生效。
async fn manual_tx(f: &Fixture, id: &str, database: &str) {
    f.pool.open(id, None).await.unwrap();
    let a = f.pool.tab_open(id, database).await.unwrap();
    let b = f.pool.tab_open(id, database).await.unwrap();
    let count = async || {
        let ev = f.run(&b.id, "SELECT COUNT(*) FROM item", 100).await;
        of_type(&ev, "rows")[0]["rows"][0][0]
            .as_str()
            .unwrap()
            .to_string()
    };
    let before = count().await;
    let insert = "INSERT INTO item (id, name) VALUES (900, 'tx')";

    let ev = f.run_with(&a.id, insert, true, 100).await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    assert_eq!(count().await, before);
    f.queries.end_tx(&a, false).await.unwrap();
    assert_eq!(count().await, before);

    f.run_with(&a.id, insert, true, 100).await;
    f.queries.end_tx(&a, true).await.unwrap();
    assert_ne!(count().await, before);

    // 语句里自己写 COMMIT 也会结束事务。
    let ev = f
        .run_with(&a.id, "DELETE FROM item WHERE id = 900; COMMIT", true, 100)
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    assert_eq!(count().await, before);
    // 自动提交模式下自己写的 BEGIN 也算打开事务。
    let ev = f.run(&a.id, "BEGIN", 100).await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    f.queries.end_tx(&a, false).await.unwrap();

    // 事务期间物理连接失效，不能用重连后的会话继续写入，也不能报告提交成功。
    for bulk in [None, Some(BulkOpts::default())] {
        {
            let mut st = a.state.lock().await;
            st.discard();
            st.tx = true;
        }
        let ev = f.run_opts(&a.id, insert, false, bulk, 10).await;
        let event = if bulk.is_some() { "stmtError" } else { "error" };
        assert!(
            of_type(&ev, event)
                .iter()
                .any(|e| e["error"]["code"] == 300002),
            "{ev:?}"
        );
        assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
        assert_eq!(count().await, before);
        assert_eq!(f.queries.end_tx(&a, true).await.unwrap_err().code, 300002);
    }
    f.pool.close(id);
}

/// 自连接、UNION 的结果标记为不能编辑，单表查询不标记。
async fn repeated_tables(f: &Fixture, id: &str, database: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    for (sql, want) in [
        ("SELECT id, name FROM item", false),
        (
            "SELECT a.id, b.name FROM item a JOIN item b ON a.id <> b.id",
            true,
        ),
    ] {
        let ev = f.run(&tab.id, sql, 10).await;
        assert_eq!(
            of_type(&ev, "columns")[0]["repeated"],
            want,
            "{sql}: {ev:?}"
        );
    }
    f.pool.close(id);
}

/// MySQL：DDL 隐式提交后事务状态跟着变，后面的语句重新开启事务。
async fn mysql_implicit_commit(f: &Fixture, id: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, "shop").await.unwrap();
    let ev = f
        .run_with(
            &tab.id,
            "INSERT INTO item (id, name) VALUES (901, 'ddl'); CREATE TABLE tx_ddl (id INT)",
            true,
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
    let ev = f
        .run_with(&tab.id, "DELETE FROM item WHERE id = 901", true, 10)
        .await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    f.queries.end_tx(&tab, true).await.unwrap();
    let ev = f.run(&tab.id, "DROP TABLE tx_ddl", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.close(id);
}

/// PostgreSQL：事务里出错后提交要报告已回滚；COPY FROM STDIN 报错后会话还能用；切换数据库后不能把修改写到新库。
async fn postgres_tx_failed(f: &Fixture, id: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, "shop").await.unwrap();
    let insert = "INSERT INTO item (id, name) VALUES (902, 'failed')";
    for typed in [false, true] {
        f.run_with(&tab.id, insert, true, 10).await;
        let ev = f.run_with(&tab.id, "SELECT 1 / 0", true, 10).await;
        assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
        if typed {
            let ev = f.run_with(&tab.id, "COMMIT", true, 10).await;
            assert_eq!(of_type(&ev, "error")[0]["error"]["code"], 400010, "{ev:?}");
            assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
        } else {
            assert_eq!(f.queries.end_tx(&tab, true).await.unwrap_err().code, 400010);
        }
        assert_eq!(
            query_one(f, &tab, "SELECT COUNT(*) FROM item WHERE id = 902", 0).await,
            "0"
        );
    }

    let ev = f.run(&tab.id, "COPY item FROM STDIN", 10).await;
    assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
    assert_eq!(query_one(f, &tab, "SELECT 42", 0).await, "42");

    f.pool.tab_use(&tab.id, "postgres").await.unwrap();
    let req = EditReq {
        database: "shop".into(),
        schema: "public".into(),
        table: "item".into(),
        changes: serde_json::from_value(
            json!([{ "op": "delete", "key": [{ "column": "id", "value": "1" }] }]),
        )
        .unwrap(),
        returning: vec![],
    };
    let err = edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500009, "{err}");
    f.pool.close(id);
}

/// MySQL 的 BIT 列按数字写入，不存成字符编码。
async fn mysql_bit(f: &Fixture, id: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, "shop").await.unwrap();
    let ev = f.run(&tab.id, "CREATE TABLE bit_t (id INT PRIMARY KEY, b BIT(8), one BIT(1)); INSERT INTO bit_t VALUES (1, 1, 0)", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let req = EditReq {
        database: "shop".into(),
        schema: String::new(),
        table: "bit_t".into(),
        changes: serde_json::from_value(json!([
            { "op": "update", "key": [{ "column": "id", "value": "1" }], "set": [{ "column": "b", "value": { "t": "text", "v": "5" } }] },
            { "op": "insert", "values": [
                { "column": "id", "value": { "t": "text", "v": "2" } },
                { "column": "b", "value": { "t": "text", "v": "0x0A" } },
                { "column": "one", "value": { "t": "text", "v": "1" } },
            ] },
        ]))
        .unwrap(),
        returning: vec![],
    };
    edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    let sql = "SELECT GROUP_CONCAT(b + 0, '/', one + 0 ORDER BY id) FROM bit_t";
    assert_eq!(query_one(f, &tab, sql, 0).await, "5/0,10/1");
    // 唯一索引含表达式时，其余的列不能单独定位行。
    let ev = f.run(&tab.id, "CREATE UNIQUE INDEX uq_expr ON bit_t (one, (b + 0)); CREATE UNIQUE INDEX uq_b ON bit_t (b)", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let mut s = f.pool.temp_session(id, "shop").await.unwrap();
    assert_eq!(s.unique_keys("shop", "", "bit_t").await.unwrap(), [["b"]]);
    drop(s);
    let ev = f.run(&tab.id, "DROP TABLE bit_t", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.close(id);
}

/// SQLite 重建表：引用它的子表的行保留，表达式默认值还在。
async fn sqlite_rebuild(f: &Fixture, id: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, "main").await.unwrap();
    let ev = f
        .run(
            &tab.id,
            "CREATE TABLE rb_parent (id INTEGER PRIMARY KEY, at TEXT DEFAULT (datetime('now')), n INT);\n\
             CREATE TABLE rb_child (id INTEGER PRIMARY KEY, pid INT REFERENCES rb_parent (id) ON DELETE CASCADE);\n\
             INSERT INTO rb_parent (id, n) VALUES (1, 1);\nINSERT INTO rb_child VALUES (1, 1), (2, 1)",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let old = design::load(&f.pool, id, "main", "", "rb_parent")
        .await
        .unwrap();
    let mut new = old.clone();
    new.columns.retain(|c| c.name != "n");
    let req = DesignReq {
        database: "main".into(),
        schema: String::new(),
        original: Some(old),
        table: new,
    };
    design::save(&f.pool, id, &req).await.unwrap();
    assert_eq!(
        query_one(f, &tab, "SELECT COUNT(*) FROM rb_child", 0).await,
        "2"
    );
    let def = design::load(&f.pool, id, "main", "", "rb_parent")
        .await
        .unwrap();
    assert_eq!(def.columns.len(), 2, "{def:?}");
    assert!(def.columns[1].default.contains("datetime"), "{def:?}");
    let ev = f
        .run(&tab.id, "DROP TABLE rb_child; DROP TABLE rb_parent", 10)
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.close(id);
}

/// PostgreSQL 传输到同一个库的另一个模式：视图、函数建在目标模式里，引用的也是目标模式的对象。
async fn postgres_transfer_schema(f: &Fixture, id: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, "shop").await.unwrap();
    let ev = f
        .run(
            &tab.id,
            "DROP SCHEMA IF EXISTS xs_a CASCADE; DROP SCHEMA IF EXISTS xs_b CASCADE; CREATE SCHEMA xs_a; CREATE SCHEMA xs_b;\n\
             CREATE TABLE xs_a.t (id INT PRIMARY KEY, at TIMESTAMP);\n\
             CREATE TABLE xs_a.c (id INT PRIMARY KEY, tid INT REFERENCES xs_a.t (id));\n\
             CREATE FUNCTION xs_a.twice(v INT) RETURNS INT LANGUAGE sql AS $$ SELECT v * 2 $$;\n\
             CREATE VIEW xs_a.v AS SELECT xs_a.twice(id) AS n FROM xs_a.t;\n\
             INSERT INTO xs_a.t VALUES (1, NULL), (2, NULL);\nINSERT INTO xs_a.c VALUES (1, 1)",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let req = |options: Value| {
        json!({
            "source": { "connId": id, "database": "shop", "schema": "xs_a" },
            "target": { "connId": id, "database": "shop", "schema": "xs_b" },
            "options": options,
        })
    };
    let r = transfer(f, req(json!({}))).await;
    assert_eq!((r.errors, r.tables, r.objects), (0, 2, 2), "{:?}", r.log);
    // 外键不是级联删除，清空后重写也不能被挡住。
    let r = transfer(f, req(json!({ "content": "data", "empty": true }))).await;
    assert_eq!((r.errors, r.rows), (0, 3), "{:?}", r.log);
    let ev = f.run(&tab.id, "DROP SCHEMA xs_a CASCADE", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(
        query_one(f, &tab, "SELECT SUM(n) FROM xs_b.v", 0).await,
        "6"
    );
    // 编辑视图后原来的选项还在。
    let ev = f
        .run(
            &tab.id,
            "ALTER VIEW xs_b.v SET (security_invoker = true, security_barrier = true)",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    let old = view::load(&f.pool, id, "shop", "xs_b", "v").await.unwrap();
    let changed = ViewDef {
        definition: "SELECT id AS n FROM xs_b.t".into(),
        ..old.clone()
    };
    let req = ViewReq {
        database: "shop".into(),
        schema: "xs_b".into(),
        original: Some(old.clone()),
        view: changed,
    };
    view::save(&f.pool, id, &req).await.unwrap();
    let new = view::load(&f.pool, id, "shop", "xs_b", "v").await.unwrap();
    assert!(
        new.options.contains("security_invoker=true") && new.options == old.options,
        "{new:?}"
    );
    let ev = f.run(&tab.id, "DROP SCHEMA xs_b CASCADE", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.close(id);
}

/// 元数据会话被慢查询占着时另开一个会话，读取对象列表不用排在后面。
async fn meta_sessions(f: &Fixture, id: &str, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let ev = f
        .run_with(
            &tab.id,
            "LOCK TABLE item IN ACCESS EXCLUSIVE MODE",
            true,
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    // 统计模式大小要等表锁释放。
    let info = f.pool.database_info(id, database, schema);
    let objects = async {
        let list = tokio::time::timeout(
            Duration::from_secs(10),
            f.pool.objects(id, database, schema),
        )
        .await
        .expect("读取对象列表在等前面的慢查询")
        .unwrap();
        assert!(list.iter().any(|o| o.name == "item"), "{list:?}");
        f.queries.end_tx(&tab, false).await.unwrap();
    };
    let (info, ()) = tokio::join!(info, objects);
    assert!(info.unwrap().size.is_some());
    f.pool.close(id);
}

/// 用户和权限：新建账户并授权，新账户能登录；读回后改名、改权限，再删除。预览里不出现密码。
async fn users(f: &Fixture, id: &str, kind: DbKind, port: u16, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let mysql = kind == DbKind::Mysql;
    let host = if mysql { "%" } else { "" };
    let info = user::info(&f.pool, id).await.unwrap();
    let table_level = info
        .levels
        .iter()
        .find(|l| l.level == GrantLevel::Table)
        .expect("表一级");
    assert!(
        table_level.privileges.contains(&"SELECT".to_string()),
        "{info:?}"
    );
    assert!(
        info.levels.iter().any(|l| l.level == GrantLevel::Column),
        "{info:?}"
    );
    assert!(info.roles, "{info:?}");
    assert_eq!(info.host, mysql);
    assert_eq!(info.members, !mysql);
    assert_eq!(info.resource_limits, mysql);
    if mysql {
        assert!(info.global.iter().any(|p| p.name == "PROCESS"), "{info:?}");
        assert!(!info.plugins.is_empty());
    }
    let list = user::list(&f.pool, id).await.unwrap();
    assert!(list.iter().any(|u| u.current), "{list:?}");
    let req = |original: Option<&UserDef>, u: &UserDef| UserReq {
        database: database.to_string(),
        original: original.cloned(),
        user: u.clone(),
    };
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let setup = if mysql {
        "CREATE PROCEDURE rd_it_p() SELECT 1"
    } else {
        "CREATE FUNCTION rd_it_f(a integer, b text) RETURNS integer LANGUAGE sql AS $$ SELECT a $$; \
         CREATE SEQUENCE rd_it_seq; CREATE TABLE rd_it_owned (id int)"
    };
    let ev = f.run(&tab.id, setup, 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    // 角色：MySQL 8.0 用 CREATE ROLE，PostgreSQL 是不能登录的角色。
    let role = UserDef {
        name: "rd_it_role".into(),
        host: host.into(),
        role: mysql,
        ..UserDef::default()
    };
    user::save(&f.pool, id, &req(None, &role)).await.unwrap();

    let grant = |level, name: &str, privileges: &[&str]| Grant {
        level,
        database: database.into(),
        schema: if level == GrantLevel::Database {
            String::new()
        } else {
            schema.into()
        },
        name: name.into(),
        privileges: privileges.iter().map(|p| p.to_string()).collect(),
        ..Grant::default()
    };
    let mut u = UserDef {
        name: "rd_it_user".into(),
        host: host.into(),
        password: "Pw_it_1234".into(),
        login: true,
        roles: vec![RoleGrant {
            name: "rd_it_role".into(),
            host: host.into(),
            admin: true,
            default: mysql,
            inherit: mysql,
            ..RoleGrant::default()
        }],
        ..UserDef::default()
    };
    if !mysql {
        u.default_grants = vec![
            DefaultGrant {
                owner: "postgres".into(),
                object: DefaultObject::Sequences,
                privileges: vec!["USAGE".into()],
                grant_option: true,
                ..DefaultGrant::default()
            },
            DefaultGrant {
                owner: "postgres".into(),
                schema: schema.into(),
                privileges: vec!["SELECT".into()],
                ..DefaultGrant::default()
            },
        ];
    }
    if mysql {
        u.global = vec!["PROCESS".into()];
        u.max_user_connections = 4;
        u.max_queries = 1000;
        u.grants = vec![
            grant(GrantLevel::Database, "", &["SELECT"]),
            Grant {
                grant_option: true,
                ..grant(GrantLevel::Table, "item", &["INSERT", "UPDATE"])
            },
            Grant {
                column: "name".into(),
                ..grant(GrantLevel::Column, "item", &["SELECT", "UPDATE"])
            },
            grant(GrantLevel::Procedure, "rd_it_p", &["EXECUTE"]),
        ];
    } else {
        u.grants = vec![
            grant(GrantLevel::Database, "", &["CONNECT"]),
            grant(GrantLevel::Schema, "", &["USAGE"]),
            Grant {
                grant_option: true,
                ..grant(GrantLevel::Table, "item", &["INSERT", "UPDATE"])
            },
            Grant {
                column: "price".into(),
                ..grant(GrantLevel::Column, "item", &["UPDATE"])
            },
            grant(GrantLevel::Sequence, "rd_it_seq", &["USAGE"]),
            Grant {
                args: "a integer, b text".into(),
                ..grant(GrantLevel::Function, "rd_it_f", &["EXECUTE"])
            },
        ];
    }
    let preview = user::statements(&f.pool, id, &req(None, &u)).await.unwrap();
    assert!(
        preview.iter().any(|s| s.contains("'******'")),
        "{preview:?}"
    );
    assert!(
        !preview.iter().any(|s| s.contains("Pw_it_1234")),
        "{preview:?}"
    );
    user::save(&f.pool, id, &req(None, &u)).await.unwrap();

    let loaded = user::load(&f.pool, id, database, "rd_it_user", host)
        .await
        .unwrap();
    assert!(loaded.password.is_empty());
    assert_eq!(loaded.grants, u.grants);
    assert_eq!(loaded.roles, u.roles);
    assert_eq!(loaded.default_grants, u.default_grants);
    let script = user::script(&f.pool, id, database, "rd_it_user", host)
        .await
        .unwrap();
    assert!(
        script[0].starts_with(if mysql { "CREATE USER" } else { "CREATE ROLE" }),
        "{script:?}"
    );
    assert!(
        script.iter().any(|s| s.contains("rd_it_role")),
        "{script:?}"
    );
    if !mysql {
        assert!(script[0].contains("PASSWORD 'SCRAM-SHA-256$"), "{script:?}");
        assert!(
            script
                .iter()
                .any(|s| s.starts_with("ALTER DEFAULT PRIVILEGES FOR ROLE \"postgres\"")),
            "{script:?}"
        );
    }
    if mysql {
        assert_eq!(loaded.global, ["PROCESS"]);
        assert_eq!((loaded.max_user_connections, loaded.max_queries), (4, 1000));
    } else {
        assert!(loaded.login && !loaded.superuser && loaded.inherit && loaded.conn_limit == -1);
        let r = user::load(&f.pool, id, database, "rd_it_role", host)
            .await
            .unwrap();
        assert!(!r.login);
        assert_eq!(
            r.members,
            [RoleGrant {
                name: "rd_it_user".into(),
                admin: true,
                inherit: false,
                ..RoleGrant::default()
            }]
        );
    }
    let listed = user::list(&f.pool, id).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|x| x.name == "rd_it_user" && x.host == host && !x.role && !x.current),
        "{listed:?}"
    );
    if mysql {
        assert!(
            listed.iter().any(|x| x.name == "rd_it_role" && x.role),
            "{listed:?}"
        );
        assert!(
            user::load(&f.pool, id, database, "rd_it_role", host)
                .await
                .unwrap()
                .role
        );
    }
    let login = f.save(Connection {
        name: "rd_it_user".into(),
        ..server(kind, port, "rd_it_user", "Pw_it_1234")
    });
    f.pool.open(&login, None).await.unwrap();
    f.pool.close(&login);
    assert!(
        user::statements(&f.pool, id, &req(Some(&loaded), &loaded))
            .await
            .unwrap()
            .is_empty()
    );

    let mut changed = loaded.clone();
    changed.name = "rd_it_user2".into();
    changed.grants.truncate(1);
    changed.grants[0].privileges = if mysql {
        vec!["INSERT".into(), "SELECT".into()]
    } else {
        vec!["CONNECT".into(), "CREATE".into()]
    };
    changed.roles[0].admin = false;
    changed.roles[0].default = false;
    changed.roles[0].inherit = true;
    changed.default_grants.truncate(1);
    if mysql {
        changed.global.clear();
        changed.locked = true;
        changed.expire = "interval".into();
        changed.expire_days = 30;
        changed.max_user_connections = 0;
    } else {
        changed.conn_limit = 3;
        changed.create_db = true;
        changed.comment = "集成测试".into();
    }
    user::save(&f.pool, id, &req(Some(&loaded), &changed))
        .await
        .unwrap();
    let again = user::load(&f.pool, id, database, "rd_it_user2", host)
        .await
        .unwrap();
    assert_eq!(again, changed);
    let gone = user::load(&f.pool, id, database, "rd_it_user", host)
        .await
        .unwrap_err();
    assert_eq!(gone.code, 600009);

    let drop_req = |user: &UserDef, release: bool, reassign: &str| DropReq {
        user: user.clone(),
        release,
        reassign: reassign.into(),
        cascade: false,
    };
    if mysql {
        user::drop(&f.pool, id, &drop_req(&again, false, ""))
            .await
            .unwrap();
    } else {
        // 角色还拥有对象、带着授权时，先在每个库里把对象转给 postgres 并撤销授权，再删除。
        let ev = f
            .run(&tab.id, "ALTER TABLE rd_it_owned OWNER TO rd_it_user2", 10)
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        assert!(
            user::drop(&f.pool, id, &drop_req(&again, false, ""))
                .await
                .is_err()
        );
        let plan = user::drop_plan(&f.pool, id, &drop_req(&again, true, "postgres"))
            .await
            .unwrap();
        assert!(plan.databases.iter().any(|d| d == database), "{plan:?}");
        assert_eq!(
            plan.each,
            [
                "REASSIGN OWNED BY \"rd_it_user2\" TO \"postgres\"",
                "DROP OWNED BY \"rd_it_user2\""
            ]
        );
        user::drop(&f.pool, id, &drop_req(&again, true, "postgres"))
            .await
            .unwrap();
        let ev = f
            .run(
                &tab.id,
                "SELECT tableowner FROM pg_tables WHERE tablename = 'rd_it_owned'",
                10,
            )
            .await;
        assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], "postgres", "{ev:?}");
    }
    user::drop(&f.pool, id, &drop_req(&role, false, ""))
        .await
        .unwrap();
    let after = user::list(&f.pool, id).await.unwrap();
    assert!(
        !after.iter().any(|x| x.name.starts_with("rd_it_")),
        "{after:?}"
    );
    let cleanup = if mysql {
        "DROP PROCEDURE rd_it_p"
    } else {
        "DROP FUNCTION rd_it_f(integer, text); DROP SEQUENCE rd_it_seq; DROP TABLE rd_it_owned"
    };
    let ev = f.run(&tab.id, cleanup, 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.tab_close(&tab.id);
    f.pool.close(id);
}

/// 导出：整张表（按筛选）和查询结果，二进制值完整写出；非只读语句不能导出。
async fn export_data(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let item = kind.qualified(database, schema, "item");
    let hex = "AB".repeat(100);
    f.run(
        &tab.id,
        &format!(
            "INSERT INTO {item} (id, name, data) VALUES (901, 'blob', {})",
            dml::bin_literal(kind, &hex)
        ),
        10,
    )
    .await;
    let dir = f.dir.join("export");
    std::fs::create_dir_all(&dir).unwrap();
    let export = async |req: Value| {
        let req: ExportReq = serde_json::from_value(req).unwrap();
        export::run(&f.queries, &tab, &req, Channel::new(|_| Ok(()))).await
    };

    let csv = dir.join("item.csv");
    let r = export(serde_json::json!({
        "path": csv,
        "options": { "format": "csv", "bom": false },
        "table": { "database": database, "schema": schema, "table": "item", "filter": "id = 901" },
    }))
    .await
    .unwrap();
    assert_eq!(r.rows, 1);
    let text = std::fs::read_to_string(&csv).unwrap();
    let want = match kind {
        DbKind::Postgres => format!("\\x{}", hex.to_lowercase()),
        _ => format!("0x{hex}"),
    };
    assert!(text.starts_with("id,name,price,data\r\n"), "{text}");
    assert!(text.contains(&want), "{text}");
    assert!(!dir.join("item.csv.part").exists());

    let sql = dir.join("q.sql");
    export(serde_json::json!({
        "path": sql,
        "options": { "format": "sql" },
        "sql": "SELECT id, name FROM item WHERE id = 901",
        "insertTable": "copy",
    }))
    .await
    .unwrap();
    let text = std::fs::read_to_string(&sql).unwrap();
    let copy = kind.quote_ident("copy");
    assert_eq!(
        text,
        format!(
            "INSERT INTO {copy} ({}, {}) VALUES (901, 'blob');\n",
            kind.quote_ident("id"),
            kind.quote_ident("name")
        )
    );

    let xlsx = dir.join("q.xlsx");
    let r = export(serde_json::json!({
        "path": xlsx,
        "options": { "format": "xlsx" },
        "sql": "SELECT * FROM item ORDER BY id",
    }))
    .await
    .unwrap();
    assert!(r.rows >= 1);
    assert!(std::fs::read(&xlsx).unwrap().starts_with(b"PK"));

    let err = export(serde_json::json!({
        "path": dir.join("x.csv"),
        "options": { "format": "csv" },
        "sql": "DELETE FROM item",
    }))
    .await
    .unwrap_err();
    assert_eq!(err.code, rain_data::error::EXPORT_NOT_QUERY.0);
    assert!(!dir.join("x.csv").exists());

    f.run(&tab.id, &format!("DELETE FROM {item} WHERE id = 901"), 10)
        .await;
    f.pool.close(id);
}

/// 二进制值：从文件载入后提交，读取开头部分用于十六进制查看，完整读出用于保存到文件。
async fn binary_cell(f: &Fixture, id: &str, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let bytes: Vec<u8> = (0..300u32).map(|i| (i * 7 % 256) as u8).collect();
    let file = f.dir.join("blob.bin");
    std::fs::write(&file, &bytes).unwrap();
    let req = EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "item".into(),
        changes: serde_json::from_value(serde_json::json!([
            { "op": "insert", "values": [
                { "column": "id", "value": { "t": "text", "v": "902" } },
                { "column": "name", "value": { "t": "text", "v": "bin" } },
                { "column": "data", "value": { "t": "file", "v": { "path": file, "len": 300, "hex": "" } } },
            ] },
        ]))
        .unwrap(),
        returning: vec![],
    };
    let preview = edit::preview(&f.pool, &tab, &req).await.unwrap();
    assert!(preview[0].contains("/* … 300 bytes */"), "{preview:?}");
    edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();

    let cell = |id: &str, column: &str| CellReq {
        database: database.into(),
        schema: schema.into(),
        table: "item".into(),
        key: serde_json::from_value(serde_json::json!([{ "column": "id", "value": id }])).unwrap(),
        column: column.into(),
    };
    let head = edit::read_cell(&f.pool, &f.queries, &tab, &cell("902", "data"), 16)
        .await
        .unwrap();
    assert_eq!(head, Cell::bin_upto(&bytes, 16));
    let full = edit::read_bytes(&f.pool, &f.queries, &tab, &cell("902", "data"))
        .await
        .unwrap();
    assert_eq!(full, bytes);

    let err = edit::read_bytes(&f.pool, &f.queries, &tab, &cell("1", "data"))
        .await
        .unwrap_err();
    assert_eq!(err.code, 500008, "{err}");
    let err = edit::read_cell(&f.pool, &f.queries, &tab, &cell("999", "data"), 16)
        .await
        .unwrap_err();
    assert_eq!(err.code, 500006, "{err}");

    let item = tab.kind.qualified(database, schema, "item");
    f.run(&tab.id, &format!("DELETE FROM {item} WHERE id = 902"), 10)
        .await;
    f.pool.close(id);
}

/// 类型覆盖：一列一种类型，写入边界值后检查读出的值；用读出的值在表数据里编辑另一行，结果相同；
/// 导出 CSV、JSON、Excel、SQL 后导入同结构的另一张表，值不变。
/// CSV 和 Excel 分不出空字符串和 NULL，按“空字符串作为 NULL”导入，空字符串变成 NULL。
async fn type_coverage(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let text = "中文 😀𠮷 a'b\"c\\d\ttab\r\nline";
    let s = |v: &str| Value::String(v.into());
    let bin = serde_json::json!({ "hex": "00FF7F80", "len": 4 });
    // (列名, 类型, 写入的表达式, 读出的值)
    let cols: Vec<(&str, &str, String, Value)> = match kind {
        DbKind::Mysql => vec![
            (
                "i64",
                "BIGINT",
                "-9223372036854775808".into(),
                s("-9223372036854775808"),
            ),
            (
                "u64",
                "BIGINT UNSIGNED",
                "18446744073709551615".into(),
                s("18446744073709551615"),
            ),
            (
                "dec",
                "DECIMAL(38,10)",
                "1234567890123456789012345678.0123456789".into(),
                s("1234567890123456789012345678.0123456789"),
            ),
            ("dbl", "DOUBLE", "0.1".into(), s("0.1")),
            ("flag", "BOOLEAN", "TRUE".into(), s("1")),
            ("d", "DATE", "'2024-02-29'".into(), s("2024-02-29")),
            (
                "dt",
                "DATETIME(6)",
                "'9999-12-31 23:59:59.999999'".into(),
                s("9999-12-31 23:59:59.999999"),
            ),
            (
                "ts",
                "TIMESTAMP(3) NULL",
                "'2038-01-19 03:14:07.123'".into(),
                s("2038-01-19 03:14:07.123"),
            ),
            ("tm", "TIME", "'-838:59:59'".into(), s("-838:59:59")),
            ("yr", "YEAR", "2155".into(), s("2155")),
            (
                "js",
                "JSON",
                r#"'{"s": "中文😀", "a": [1, 2.5, null]}'"#.into(),
                s(r#"{"a": [1, 2.5, null], "s": "中文😀"}"#),
            ),
            ("en", "ENUM('a','b c')", "'b c'".into(), s("b c")),
            ("bin", "VARBINARY(16)", "X'00FF7F80'".into(), bin),
            ("txt", "TEXT", dml::text_literal(kind, text, true), s(text)),
            ("empty", "VARCHAR(10)", "''".into(), s("")),
        ],
        DbKind::Postgres => vec![
            (
                "i64",
                "BIGINT",
                "-9223372036854775808".into(),
                s("-9223372036854775808"),
            ),
            (
                "num",
                "NUMERIC",
                "1234567890123456789012345678.0123456789".into(),
                s("1234567890123456789012345678.0123456789"),
            ),
            ("nan", "NUMERIC", "'NaN'".into(), s("NaN")),
            ("dbl", "DOUBLE PRECISION", "0.1".into(), s("0.1")),
            ("flag", "BOOLEAN", "TRUE".into(), s("t")),
            ("d", "DATE", "'2024-02-29'".into(), s("2024-02-29")),
            (
                "ts",
                "TIMESTAMP(6)",
                "'9999-12-31 23:59:59.999999'".into(),
                s("9999-12-31 23:59:59.999999"),
            ),
            (
                "tstz",
                "TIMESTAMPTZ",
                "'2024-01-02 03:04:05.123+08'".into(),
                s("2024-01-01 19:04:05.123+00"),
            ),
            (
                "tm",
                "TIME",
                "'23:59:59.999999'".into(),
                s("23:59:59.999999"),
            ),
            (
                "iv",
                "INTERVAL",
                "'1 year 2 mons 3 days 04:05:06'".into(),
                s("1 year 2 mons 3 days 04:05:06"),
            ),
            (
                "js",
                "JSONB",
                r#"'{"s": "中文😀", "a": [1, 2.5, null]}'"#.into(),
                s(r#"{"a": [1, 2.5, null], "s": "中文😀"}"#),
            ),
            (
                "uid",
                "UUID",
                "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'".into(),
                s("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
            ),
            ("arr", "INTEGER[]", "'{1,2,NULL}'".into(), s("{1,2,NULL}")),
            ("ip", "INET", "'192.168.0.1/24'".into(), s("192.168.0.1/24")),
            ("bin", "BYTEA", "'\\x00ff7f80'".into(), s("\\x00ff7f80")),
            ("txt", "TEXT", dml::text_literal(kind, text, false), s(text)),
            ("empty", "VARCHAR(10)", "''".into(), s("")),
        ],
        _ => vec![
            (
                "i64",
                "INTEGER",
                "-9223372036854775808".into(),
                s("-9223372036854775808"),
            ),
            ("dbl", "REAL", "0.1".into(), s("0.1")),
            ("dec", "DECIMAL(10,2)", "12.50".into(), s("12.5")),
            ("flag", "BOOLEAN", "TRUE".into(), s("1")),
            ("d", "DATE", "'2024-02-29'".into(), s("2024-02-29")),
            (
                "dt",
                "DATETIME",
                "'2024-02-29 23:59:59.999'".into(),
                s("2024-02-29 23:59:59.999"),
            ),
            (
                "js",
                "JSON",
                r#"'{"s":"中文😀","a":[1,2.5,null]}'"#.into(),
                s(r#"{"s":"中文😀","a":[1,2.5,null]}"#),
            ),
            ("bin", "BLOB", "X'00FF7F80'".into(), bin),
            ("txt", "TEXT", dml::text_literal(kind, text, false), s(text)),
            ("empty", "TEXT", "''".into(), s("")),
        ],
    };
    let defs: Vec<String> = cols
        .iter()
        .map(|c| format!("{} {}", kind.quote_ident(c.0), c.1))
        .collect();
    let names = cols
        .iter()
        .map(|c| kind.quote_ident(c.0))
        .collect::<Vec<_>>()
        .join(", ");
    let exprs = cols
        .iter()
        .map(|c| c.2.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let (ty, ty_imp) = (
        kind.qualified(database, schema, "ty"),
        kind.qualified(database, schema, "ty_imp"),
    );
    for t in [&ty, &ty_imp] {
        let ev = f
            .run(
                &tab.id,
                &format!(
                    "DROP TABLE IF EXISTS {t};\nCREATE TABLE {t} (id INT PRIMARY KEY, {})",
                    defs.join(", ")
                ),
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }
    all_rows(
        f,
        &tab,
        &format!("INSERT INTO {ty} (id, {names}) VALUES (1, {exprs})"),
    )
    .await;
    all_rows(f, &tab, &format!("INSERT INTO {ty} (id) VALUES (2)")).await;
    let select = |table: &str, id: u32| format!("SELECT {names} FROM {table} WHERE id = {id}");

    let row = all_rows(f, &tab, &select(&ty, 1)).await.remove(0);
    for (i, c) in cols.iter().enumerate() {
        assert_eq!(row[i], c.3, "{kind:?} {} {}", c.0, c.1);
    }
    let nulls = all_rows(f, &tab, &select(&ty, 2)).await.remove(0);
    assert!(
        nulls.as_array().unwrap().iter().all(Value::is_null),
        "{nulls}"
    );

    // 表数据编辑：把读出的值写进第二行。二进制从文件载入。
    std::fs::create_dir_all(&f.dir).unwrap();
    let bin_file = f.dir.join(format!("types-{kind:?}.bin"));
    std::fs::write(&bin_file, [0x00, 0xFF, 0x7F, 0x80]).unwrap();
    let set: Vec<Value> = cols
        .iter()
        .map(|c| match &c.3 {
            Value::String(v) => serde_json::json!({ "column": c.0, "value": { "t": "text", "v": v } }),
            _ => serde_json::json!({ "column": c.0, "value": { "t": "file", "v": { "path": bin_file } } }),
        })
        .collect();
    let req = EditReq {
        database: database.into(),
        schema: schema.into(),
        table: "ty".into(),
        changes: serde_json::from_value(serde_json::json!([
            { "op": "update", "key": [{ "column": "id", "value": "2" }], "set": set },
        ]))
        .unwrap(),
        returning: vec![],
    };
    edit::apply(&f.pool, &f.queries, &tab, &req, false)
        .await
        .unwrap();
    assert_eq!(
        all_rows(f, &tab, &select(&ty, 2)).await[0],
        row,
        "{kind:?} 编辑后"
    );
    let clear = cols
        .iter()
        .map(|c| format!("{} = NULL", kind.quote_ident(c.0)))
        .collect::<Vec<_>>()
        .join(", ");
    all_rows(f, &tab, &format!("UPDATE {ty} SET {clear} WHERE id = 2")).await;

    // 导出后导入。
    let dir = f.dir.join(format!("types-{kind:?}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mapping: Vec<Value> = std::iter::once("id")
        .chain(cols.iter().map(|c| c.0))
        .enumerate()
        .map(|(i, name)| serde_json::json!({ "target": name, "source": i }))
        .collect();
    for format in ["csv", "json", "xlsx", "sql"] {
        let path = dir.join(format!("ty.{format}"));
        // 整张表导出成 SQL 时写回原表，导出查询结果才能指定 INSERT 的表。
        let source = match format {
            "sql" => {
                serde_json::json!({ "sql": format!("SELECT * FROM {ty}"), "insertTable": "ty_imp" })
            }
            _ => {
                serde_json::json!({ "table": { "database": database, "schema": schema, "table": "ty" } })
            }
        };
        let mut req = serde_json::json!({ "path": path, "options": { "format": format } });
        req.as_object_mut()
            .unwrap()
            .extend(source.as_object().unwrap().clone());
        let req: ExportReq = serde_json::from_value(req).unwrap();
        let r = export::run(&f.queries, &tab, &req, Channel::new(|_| Ok(())))
            .await
            .unwrap();
        assert_eq!(r.rows, 2, "{kind:?} {format}");
        all_rows(f, &tab, &format!("DELETE FROM {ty_imp}")).await;
        if format == "sql" {
            let r = run_file(f, id, database, &path, false).await;
            assert_eq!(r.errors, 0, "{kind:?} {:?}", r.log);
        } else {
            let source = match format {
                "xlsx" => serde_json::json!({ "format": "excel", "header": true }),
                _ => serde_json::json!({ "format": format, "header": true }),
            };
            let r = import_data(
                f,
                serde_json::json!({
                    "connId": id, "database": database, "schema": schema, "path": path,
                    "source": source, "table": "ty_imp", "columns": mapping,
                    "mode": "append", "emptyAsNull": format != "json",
                }),
            )
            .await
            .unwrap();
            assert_eq!(
                (r.imported, r.errors),
                (2, 0),
                "{kind:?} {format}: {:?}",
                r.log
            );
        }
        let got = all_rows(f, &tab, &select(&ty_imp, 1)).await.remove(0);
        for (i, c) in cols.iter().enumerate() {
            let want = match &c.3 {
                Value::String(v) if v.is_empty() && matches!(format, "csv" | "xlsx") => Value::Null,
                v => v.clone(),
            };
            assert_eq!(got[i], want, "{kind:?} {format} {} {}", c.0, c.1);
        }
        let empty = all_rows(f, &tab, &select(&ty_imp, 2)).await.remove(0);
        assert!(
            empty.as_array().unwrap().iter().all(Value::is_null),
            "{kind:?} {format}: {empty}"
        );
    }
    all_rows(f, &tab, &format!("DROP TABLE {ty_imp}")).await;
    all_rows(f, &tab, &format!("DROP TABLE {ty}")).await;
    f.pool.close(id);
}

/// 对象树里的各类对象、DDL、对象列表统计；复制、重命名、清空、截断、删除表和其他对象；
/// 新建、删除数据库和模式；MySQL 表维护。
async fn objects_and_ddl(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let script = match kind {
        DbKind::Mysql => {
            "DROP TABLE IF EXISTS src, src_copy, src_new, src_renamed;\n\
             CREATE TABLE src (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL COMMENT '名称', \
               name_len INT AS (CHAR_LENGTH(name)), KEY idx_src_name (name)) COMMENT '源表';\n\
             CREATE OR REPLACE VIEW v_src AS SELECT id, name FROM src;\n\
             DROP FUNCTION IF EXISTS f_add;\n\
             CREATE FUNCTION f_add(a INT, b INT) RETURNS INT DETERMINISTIC RETURN a + b;\n\
             DROP PROCEDURE IF EXISTS p_one;\n\
             CREATE PROCEDURE p_one() SELECT 1;\n\
             CREATE TRIGGER trg_src BEFORE INSERT ON src FOR EACH ROW SET NEW.name = TRIM(NEW.name);\n\
             DROP EVENT IF EXISTS ev_clean;\n\
             CREATE EVENT ev_clean ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM src WHERE id < 0;\n\
             INSERT INTO src (id, name) VALUES (1, ' a '), (2, 'bb');"
        }
        DbKind::Postgres => {
            "DROP SCHEMA IF EXISTS rt CASCADE;\n\
             DROP TABLE IF EXISTS src, src_copy, src_new, src_renamed CASCADE;\n\
             CREATE TABLE src (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, \
               name_len INT GENERATED ALWAYS AS (length(name)) STORED, \
               serial_no INT GENERATED BY DEFAULT AS IDENTITY, CHECK (id > 0));\n\
             CREATE INDEX idx_src_name ON src (name);\n\
             COMMENT ON TABLE src IS '源表';\n\
             COMMENT ON COLUMN src.name IS '名称';\n\
             CREATE VIEW v_src AS SELECT id, name FROM src;\n\
             CREATE MATERIALIZED VIEW mv_src AS SELECT id FROM src;\n\
             CREATE OR REPLACE FUNCTION f_add(a integer, b integer) RETURNS integer LANGUAGE sql AS $$ SELECT a + b $$;\n\
             CREATE OR REPLACE FUNCTION f_add(a text) RETURNS text LANGUAGE sql AS $$ SELECT a $$;\n\
             CREATE OR REPLACE PROCEDURE p_one() LANGUAGE sql AS $$ SELECT 1 $$;\n\
             CREATE OR REPLACE FUNCTION trg_fn() RETURNS trigger LANGUAGE plpgsql AS $$ \
               BEGIN NEW.name := trim(NEW.name); RETURN NEW; END $$;\n\
             CREATE TRIGGER trg_src BEFORE INSERT ON src FOR EACH ROW EXECUTE FUNCTION trg_fn();\n\
             DROP SEQUENCE IF EXISTS seq_x;\n\
             CREATE SEQUENCE seq_x START 10;\n\
             INSERT INTO src (id, name) VALUES (1, ' a '), (2, 'bb');"
        }
        _ => {
            "DROP TABLE IF EXISTS src; DROP TABLE IF EXISTS src_copy; DROP TABLE IF EXISTS src_new;\n\
             DROP TABLE IF EXISTS src_renamed; DROP VIEW IF EXISTS v_src;\n\
             CREATE TABLE src (id INTEGER PRIMARY KEY, name TEXT NOT NULL, \
               name_len INT GENERATED ALWAYS AS (length(name)));\n\
             CREATE INDEX idx_src_name ON src (name);\n\
             CREATE VIEW v_src AS SELECT id, name FROM src;\n\
             CREATE TRIGGER trg_src AFTER INSERT ON src BEGIN \
               UPDATE src SET name = trim(name) WHERE id = NEW.id; END;\n\
             INSERT INTO src (id, name) VALUES (1, ' a '), (2, 'bb');"
        }
    };
    let ev = f.run(&tab.id, script, 100).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    let objects = f.pool.objects(id, database, schema).await.unwrap();
    let find = |name: &str, k: ObjectKind| {
        objects
            .iter()
            .find(|o| o.name == name && o.kind == k)
            .unwrap_or_else(|| panic!("没有 {name}：{objects:?}"))
            .clone()
    };
    let mut expected = vec![
        find("src", ObjectKind::Table),
        find("v_src", ObjectKind::View),
        find("trg_src", ObjectKind::Trigger),
    ];
    assert_eq!(expected[2].table, "src");
    match kind {
        DbKind::Mysql => expected.extend([
            find("f_add", ObjectKind::Function),
            find("p_one", ObjectKind::Procedure),
            find("ev_clean", ObjectKind::Event),
        ]),
        DbKind::Postgres => {
            let overloads: Vec<&str> = objects
                .iter()
                .filter(|o| o.name == "f_add")
                .map(|o| o.args.as_str())
                .collect();
            assert_eq!(overloads, ["a integer, b integer", "a text"]);
            // 标识列自动建的序列不显示。
            assert!(!objects.iter().any(|o| o.name == "src_serial_no_seq"));
            expected.extend([
                find("p_one", ObjectKind::Procedure),
                find("mv_src", ObjectKind::MaterializedView),
                find("seq_x", ObjectKind::Sequence),
            ]);
            expected.extend(objects.iter().filter(|o| o.name == "f_add").cloned());
        }
        _ => {}
    }
    let obj_ref = |o: &rain_data::core::db::DbObject| ObjRef {
        kind: o.kind,
        name: o.name.clone(),
        table: o.table.clone(),
        args: o.args.clone(),
    };
    for o in &expected {
        let ddl = f.pool.ddl(id, database, schema, &obj_ref(o)).await.unwrap();
        assert!(ddl.contains(&o.name), "{o:?}: {ddl}");
    }
    let table_ddl = f
        .pool
        .ddl(id, database, schema, &obj_ref(&expected[0]))
        .await
        .unwrap();
    assert!(table_ddl.contains("idx_src_name"), "{table_ddl}");
    if kind == DbKind::Postgres {
        for part in [
            "GENERATED ALWAYS AS (",
            "GENERATED BY DEFAULT AS IDENTITY",
            "PRIMARY KEY (id)",
            "CHECK (id > 0)",
            "COMMENT ON COLUMN",
        ] {
            assert!(table_ddl.contains(part), "{part}: {table_ddl}");
        }
        // 生成的 DDL 可以直接执行：换到另一个模式里重建。
        let rebuilt = table_ddl
            .replace("\"public\".", "\"rt\".")
            .replace("public.", "rt.");
        let ev = f
            .run(&tab.id, &format!("CREATE SCHEMA rt;\n{rebuilt}"), 10)
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{rebuilt}\n{ev:?}");
        let ev = f.run(&tab.id, "DROP SCHEMA rt CASCADE", 10).await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }
    let missing = ObjRef {
        kind: ObjectKind::Table,
        name: "no_such_table".into(),
        table: String::new(),
        args: String::new(),
    };
    let err = f
        .pool
        .ddl(id, database, schema, &missing)
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::DDL_NOT_FOUND.0);

    let columns = f.pool.columns(id, database, schema, "src").await.unwrap();
    assert!(columns.iter().any(|c| c.name == "name_len" && c.generated));
    assert!(columns.iter().any(|c| c.name == "name" && !c.generated));

    let stats = f.pool.table_stats(id, database, schema).await.unwrap();
    let src = stats.iter().find(|s| s.name == "src").expect("有 src");
    assert_eq!(src.kind, Some(ObjectKind::Table));
    match kind {
        DbKind::Mysql => {
            assert_eq!(src.engine, "InnoDB");
            assert!(src.data_size.is_some() && src.rows.is_some());
            assert_eq!(src.comment, "源表");
        }
        DbKind::Postgres => {
            assert!(src.data_size.is_some());
            assert_eq!(src.owner, "postgres");
        }
        _ => {}
    }
    let one = f
        .pool
        .table_stat(id, database, schema, "src")
        .await
        .unwrap()
        .expect("有 src");
    assert_eq!(
        (one.kind, &one.engine, &one.owner, &one.comment),
        (src.kind, &src.engine, &src.owner, &src.comment)
    );
    assert!(
        f.pool
            .table_stat(id, database, schema, "no_such_table")
            .await
            .unwrap()
            .is_none()
    );

    let info = f.pool.database_info(id, database, "").await.unwrap();
    match kind {
        DbKind::Mysql => {
            assert!(
                !info.charset.is_empty() && !info.collation.is_empty(),
                "{info:?}"
            );
            assert!(info.size.is_some_and(|n| n > 0), "{info:?}");
        }
        DbKind::Postgres => {
            assert_eq!(info.charset, "UTF8");
            assert_eq!(info.owner, "postgres");
            assert!(info.size.is_some_and(|n| n > 0), "{info:?}");
            let sc = f.pool.database_info(id, database, schema).await.unwrap();
            assert!(
                !sc.owner.is_empty() && sc.size.is_some_and(|n| n > 0),
                "{sc:?}"
            );
        }
        DbKind::Sqlite => {
            assert_eq!(info.charset, "UTF-8");
            assert!(info.size.is_some_and(|n| n > 0), "{info:?}");
        }
        _ => {}
    }

    let op = |v: Value| -> ObjectReq {
        serde_json::from_value(
            serde_json::json!({ "database": database, "schema": schema, "op": v }),
        )
        .unwrap()
    };
    let run = |v: Value| {
        let req = op(v);
        async move { object::run(&f.pool, id, &req).await }
    };
    let tab_ref: &Tab = &tab;
    let count = |table: &'static str| async move {
        let sql = format!(
            "SELECT COUNT(*) FROM {}",
            kind.qualified(database, schema, table)
        );
        query_one(f, tab_ref, &sql, 0).await
    };

    // 复制表：连同数据、只复制结构，索引一起复制。
    run(serde_json::json!({ "type": "copy", "name": "src", "to": "src_copy", "data": true }))
        .await
        .unwrap();
    assert_eq!(count("src_copy").await, "2");
    let copy_ddl = f
        .pool
        .ddl(
            id,
            database,
            schema,
            &ObjRef {
                name: "src_copy".into(),
                ..missing.clone()
            },
        )
        .await
        .unwrap();
    assert!(copy_ddl.contains("name_len"), "{copy_ddl}");
    run(serde_json::json!({ "type": "copy", "name": "src", "to": "src_new" }))
        .await
        .unwrap();
    assert_eq!(count("src_new").await, "0");
    let err = run(serde_json::json!({ "type": "copy", "name": "src", "to": "  " }))
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::OBJECT_NAME_EMPTY.0);

    // 重命名、清空、截断。
    run(serde_json::json!({ "type": "rename", "name": "src_new", "to": "src_renamed" }))
        .await
        .unwrap();
    let names: Vec<String> = f
        .pool
        .objects(id, database, schema)
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect();
    assert!(names.contains(&"src_renamed".to_string()) && !names.contains(&"src_new".to_string()));
    run(serde_json::json!({ "type": "empty", "name": "src_copy" }))
        .await
        .unwrap();
    assert_eq!(count("src_copy").await, "0");
    let truncate = op(serde_json::json!({ "type": "truncate", "name": "src" }));
    if kind.caps().truncate {
        // PostgreSQL 的物化视图依赖 src，TRUNCATE 不受影响。
        object::run(&f.pool, id, &truncate).await.unwrap();
        assert_eq!(count("src").await, "0");
    } else {
        let err = object::statements(&f.pool, id, &truncate)
            .await
            .unwrap_err();
        assert_eq!(err.code, rain_data::error::OBJECT_UNSUPPORTED.0);
    }

    // 删除：先预览语句，再执行。
    let drop = op(
        serde_json::json!({ "type": "drop", "obj": { "kind": "table", "name": "src_renamed" } }),
    );
    assert_eq!(
        object::statements(&f.pool, id, &drop).await.unwrap(),
        [format!(
            "DROP TABLE {}",
            kind.qualified(database, schema, "src_renamed")
        )]
    );
    object::run(&f.pool, id, &drop).await.unwrap();
    for o in expected.iter().skip(1) {
        let req = op(serde_json::json!({ "type": "drop", "obj": obj_ref(o) }));
        if let Err(e) = object::run(&f.pool, id, &req).await {
            panic!("删除 {o:?} 失败：{e}");
        }
    }
    let left = f.pool.objects(id, database, schema).await.unwrap();
    for o in expected.iter().skip(1) {
        assert!(
            !left
                .iter()
                .any(|x| x.name == o.name && x.kind == o.kind && x.args == o.args),
            "{o:?} 没有删除"
        );
    }

    // 新建、删除数据库和模式。
    if kind.caps().databases {
        let tmp = "rd_tmp";
        let ev = f
            .run(&tab.id, &format!("DROP DATABASE IF EXISTS {tmp}"), 10)
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        let opts = f.pool.database_options(id).await.unwrap();
        assert!(
            !opts.charset.is_empty() && !opts.collation.is_empty(),
            "{opts:?}"
        );
        let create = if kind == DbKind::Mysql {
            assert!(
                opts.charsets
                    .iter()
                    .any(|c| c.name == "utf8mb4" && !c.collation.is_empty())
            );
            assert!(
                opts.collations
                    .iter()
                    .any(|c| c.name == "utf8mb4_bin" && c.charset == "utf8mb4")
            );
            serde_json::json!({ "type": "createDatabase", "name": tmp, "charset": "utf8mb4", "collation": "utf8mb4_bin" })
        } else {
            assert!(opts.charsets.iter().any(|c| c.name == "UTF8"));
            let c = opts.collations.iter().find(|c| c.name == "C").unwrap();
            assert!(c.charset.is_empty() || c.charset == "UTF8", "{c:?}");
            serde_json::json!({ "type": "createDatabase", "name": tmp, "charset": "UTF8", "collation": "C" })
        };
        run(create).await.unwrap();
        assert!(f.pool.databases(id).await.unwrap().iter().any(|d| d == tmp));
        if kind.caps().schemas {
            run(serde_json::json!({ "type": "createSchema", "name": "s_tmp" }))
                .await
                .unwrap();
            assert!(
                f.pool
                    .schemas(id, database)
                    .await
                    .unwrap()
                    .iter()
                    .any(|s| s == "s_tmp")
            );
            run(serde_json::json!({ "type": "dropSchema", "name": "s_tmp", "cascade": true }))
                .await
                .unwrap();
            assert!(
                !f.pool
                    .schemas(id, database)
                    .await
                    .unwrap()
                    .iter()
                    .any(|s| s == "s_tmp")
            );
        }
        // 连在这个库上的元数据会话和标签会话不影响删除。
        f.pool.objects(id, tmp, schema).await.unwrap();
        let on_tmp = f.pool.tab_open(id, tmp).await.unwrap();
        run(serde_json::json!({ "type": "dropDatabase", "name": tmp }))
            .await
            .unwrap();
        assert!(!f.pool.databases(id).await.unwrap().iter().any(|d| d == tmp));
        assert!(f.pool.tab(&on_tmp.id).is_err());
    }

    // MySQL 表维护。
    if kind.caps().maintenance {
        let r = object::maintain(&f.pool, id, database, &["src".into()], Maintain::Analyze)
            .await
            .unwrap();
        assert_eq!(r.columns[0].name, "Table");
        assert!(!r.rows.is_empty());
    } else {
        let err = object::maintain(&f.pool, id, database, &["src".into()], Maintain::Check)
            .await
            .unwrap_err();
        assert_eq!(err.code, rain_data::error::OBJECT_UNSUPPORTED.0);
    }
    f.run(
        &tab.id,
        &format!("DROP TABLE {}", kind.qualified(database, schema, "src")),
        10,
    )
    .await;
    f.pool.tab_close(&tab.id);
}

/// 表设计器：新建表、读回结构、修改列和索引并改名（SQLite 重建表），数据和触发器保留。
async fn table_design(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let q = |t: &str| kind.qualified(database, schema, t);
    for t in ["d_child2", "d_child", "d_parent"] {
        f.run(&tab.id, &format!("DROP TABLE IF EXISTS {}", q(t)), 10)
            .await;
    }
    let (int, big, text) = match kind {
        DbKind::Mysql => ("int", "bigint", "varchar(20)"),
        DbKind::Postgres => ("integer", "bigint", "varchar(20)"),
        _ => ("INTEGER", "BIGINT", "TEXT"),
    };
    let col = |name: &str, ty: &str| ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        ..Default::default()
    };
    let req = |original: Option<TableDef>, table: TableDef| DesignReq {
        database: database.into(),
        schema: schema.into(),
        original,
        table,
    };
    let parent = TableDef {
        name: "d_parent".into(),
        columns: vec![
            ColumnDef {
                not_null: true,
                ..col("id", int)
            },
            col("code", text),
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
                ..col("id", int)
            },
            ColumnDef {
                not_null: true,
                default: "'x'".into(),
                comment: if kind.caps().comments {
                    "名称".into()
                } else {
                    String::new()
                },
                ..col("name", text)
            },
            col("pid", int),
            ColumnDef {
                default: "1".into(),
                ..col("qty", int)
            },
        ],
        primary_key: vec!["id".into()],
        indexes: vec![IndexDef {
            name: "idx_name".into(),
            columns: vec![IndexPart {
                column: "name".into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        foreign_keys: vec![ForeignKeyDef {
            name: "fk_child_parent".into(),
            columns: vec!["pid".into()],
            ref_table: "d_parent".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            ..Default::default()
        }],
        checks: vec![CheckDef {
            name: "ck_qty".into(),
            expr: "qty >= 0".into(),
        }],
        ..Default::default()
    };
    let preview = design::statements(&f.pool, id, &req(None, child.clone()))
        .await
        .unwrap();
    assert!(preview[0].starts_with("CREATE TABLE"), "{preview:?}");
    design::save(&f.pool, id, &req(None, child)).await.unwrap();
    if kind == DbKind::Sqlite {
        let ev = f
            .run(
                &tab.id,
                "CREATE TRIGGER trg_child AFTER INSERT ON d_child BEGIN \
                 UPDATE d_child SET qty = qty WHERE id = NEW.id; END",
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }
    let ev = f
        .run(
            &tab.id,
            &format!(
                "INSERT INTO {} (id, code) VALUES (1, 'a');\nINSERT INTO {} (name, pid, qty) VALUES ('n1', 1, 2)",
                q("d_parent"),
                q("d_child")
            ),
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    // 读回的结构和设计一致，原样保存时没有语句。
    let loaded = design::load(&f.pool, id, database, schema, "d_child")
        .await
        .unwrap();
    assert_eq!(loaded.primary_key, vec!["id"]);
    assert!(loaded.columns[0].auto_increment, "{loaded:?}");
    assert!(
        loaded.columns[1].not_null && loaded.columns[1].default.contains("'x'"),
        "{loaded:?}"
    );
    assert_eq!(
        loaded.columns[1].comment,
        if kind.caps().comments { "名称" } else { "" }
    );
    assert!(
        loaded.indexes.iter().any(|i| i.name == "idx_name"),
        "{loaded:?}"
    );
    assert_eq!(loaded.foreign_keys.len(), 1, "{loaded:?}");
    assert_eq!(loaded.foreign_keys[0].ref_table, "d_parent");
    assert_eq!(loaded.foreign_keys[0].on_delete, "CASCADE");
    assert!(
        loaded.checks.iter().any(|c| c.expr.contains("qty")),
        "{loaded:?}"
    );
    let same = design::statements(&f.pool, id, &req(Some(loaded.clone()), loaded.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");

    // 改自增起始值后马上读回的是新值，不是 MySQL 8 缓存的统计信息。
    let loaded = if kind == DbKind::Mysql {
        let mut bumped = loaded.clone();
        bumped.auto_increment = Some(100);
        design::save(&f.pool, id, &req(Some(loaded), bumped))
            .await
            .unwrap();
        let reread = design::load(&f.pool, id, database, schema, "d_child")
            .await
            .unwrap();
        assert_eq!(reread.auto_increment, Some(100), "{reread:?}");
        let stat = f
            .pool
            .table_stat(id, database, schema, "d_child")
            .await
            .unwrap()
            .expect("有 d_child");
        assert_eq!(stat.auto_increment, Some(100), "{stat:?}");
        reread
    } else {
        loaded
    };

    // 改列名和类型、加列、换索引、删检查约束，并改表名。
    let mut changed = loaded.clone();
    changed.name = "d_child2".into();
    changed.columns[1].name = "title".into();
    changed.columns[3].data_type = big.into();
    changed.columns.push(col("note", text));
    changed.indexes.retain(|i| i.name != "idx_name");
    changed.indexes.push(IndexDef {
        name: "uk_title".into(),
        unique: true,
        columns: vec![IndexPart {
            column: "title".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    changed.checks.clear();
    let r = design::save(&f.pool, id, &req(Some(loaded), changed)).await;
    assert!(r.is_ok(), "{r:?}");
    let after = design::load(&f.pool, id, database, schema, "d_child2")
        .await
        .unwrap();
    let names: Vec<&str> = after.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "title", "pid", "qty", "note"]);
    assert!(
        after.columns[3]
            .data_type
            .to_ascii_lowercase()
            .starts_with("bigint"),
        "{after:?}"
    );
    assert!(
        after
            .indexes
            .iter()
            .any(|i| i.name == "uk_title" && i.unique),
        "{after:?}"
    );
    assert!(
        !after.indexes.iter().any(|i| i.name == "idx_name"),
        "{after:?}"
    );
    assert!(after.checks.is_empty(), "{after:?}");
    assert_eq!(after.foreign_keys.len(), 1, "{after:?}");
    let tab_ref: &Tab = &tab;
    let sql = format!("SELECT title, qty FROM {}", q("d_child2"));
    assert_eq!(query_one(f, tab_ref, &sql, 0).await, "n1");
    assert_eq!(query_one(f, tab_ref, &sql, 1).await, "2");
    let same = design::statements(&f.pool, id, &req(Some(after.clone()), after))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    if kind == DbKind::Sqlite {
        let objects = f.pool.objects(id, database, schema).await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "trg_child" && o.table == "d_child2"),
            "{objects:?}"
        );
    }

    let invalid = TableDef {
        name: " ".into(),
        ..Default::default()
    };
    let err = design::statements(&f.pool, id, &req(None, invalid))
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::DESIGN_INVALID.0);
    assert_eq!(err.msg.i18n, "err.design.tableNameEmpty");
    let err = design::load(&f.pool, id, database, schema, "no_such")
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::DESIGN_NOT_FOUND.0);

    for t in ["d_child2", "d_parent"] {
        f.run(&tab.id, &format!("DROP TABLE IF EXISTS {}", q(t)), 10)
            .await;
    }
    f.pool.tab_close(&tab.id);
}

/// 最后一个结果集第一行第一列。
fn last_value(ev: &[Value]) -> Value {
    let rows = of_type(ev, "rows");
    assert!(!rows.is_empty(), "{ev:?}");
    rows.last().unwrap()["rows"][0][0].clone()
}

/// 实时语法检查：从服务器读取的版本、表的查找范围和表，再用它们离线检查表和列。需要 exercise 建的 item 表。
async fn lint(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let info = f.pool.lint_info(id, database).await.unwrap();
    assert!(!info.version.is_empty());
    let home = if schema.is_empty() { database } else { schema };
    assert!(info.search.iter().any(|s| s == home), "{:?}", info.search);
    assert!(
        info.relations.iter().any(|(s, t)| s == home && t == "item"),
        "{:?}",
        info.search
    );
    let svc = LintService::default();
    svc.set(id, database, kind, &info);
    let keys = |sql: &str| -> Vec<&'static str> {
        let req = LintReq {
            kind,
            sql: sql.into(),
            conn_id: Some(id.into()),
            database: database.into(),
            mode: LintMode::Full,
            columns: [(
                "item".to_string(),
                ["id", "name", "price", "data"].map(String::from).to_vec(),
            )]
            .into(),
            columns_schema: home.into(),
            other_columns: Vec::new(),
            loose: false,
        };
        svc.lint(&req).into_iter().map(|d| d.message.i18n).collect()
    };
    assert!(keys("SELECT i.id, name FROM item i WHERE price > 1 ORDER BY 1").is_empty());
    assert_eq!(
        keys("SELECT nme FROM item; SELECT * FROM no_such_table"),
        ["lint.unknownColumnBare", "lint.unknownTable"]
    );
    let builtin = match kind {
        DbKind::Postgres => "pg_class",
        DbKind::Sqlite => "sqlite_master",
        _ => "item",
    };
    assert!(
        keys(&format!("SELECT * FROM {builtin}")).is_empty(),
        "{builtin}"
    );
    // 同一连接下其他库或模式的表。
    let (other, unknown) = match kind {
        DbKind::Postgres => ("information_schema.tables", "lint.unknownSchema"),
        DbKind::Sqlite => ("temp.sqlite_temp_master", "lint.unknownDatabase"),
        _ => ("information_schema.TABLES", "lint.unknownDatabase"),
    };
    let prefix = other.split('.').next().unwrap();
    assert!(
        keys(&format!("SELECT * FROM {other}, {home}.item")).is_empty(),
        "{other}"
    );
    assert_eq!(
        keys(&format!("SELECT * FROM {prefix}.no_such_table")),
        ["lint.unknownTable"]
    );
    assert_eq!(keys("SELECT * FROM no_such_scope.item"), [unknown]);
}

/// 执行计划、视图编辑、函数和存储过程的编辑和调用。
async fn editors(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let q = |t: &str| kind.qualified(database, schema, t);
    for v in ["e_view2", "e_view"] {
        f.run(&tab.id, &format!("DROP VIEW IF EXISTS {}", q(v)), 10)
            .await;
    }
    f.run(&tab.id, &format!("DROP TABLE IF EXISTS {}", q("e_src")), 10)
        .await;
    let ev = f
        .run(
            &tab.id,
            &format!(
                "CREATE TABLE {t} (id INT PRIMARY KEY, name VARCHAR(20));\n\
                 INSERT INTO {t} (id, name) VALUES (1, 'a'), (2, 'b'), (3, 'c')",
                t = q("e_src")
            ),
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    // 执行计划：MySQL 是表格，PostgreSQL、SQLite 是树。
    let plan = f
        .queries
        .explain(
            &tab,
            &format!("SELECT * FROM {} WHERE id = 2", q("e_src")),
            0,
        )
        .await
        .unwrap();
    if kind == DbKind::Mysql {
        assert!(
            plan.columns.iter().any(|c| c.name == "type") && !plan.rows.is_empty(),
            "{plan:?}"
        );
    } else {
        assert!(
            !plan.nodes.is_empty() && plan.columns.is_empty(),
            "{plan:?}"
        );
    }
    let err = f
        .queries
        .explain(&tab, "SELECT 1; SELECT 2", 0)
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::EXPLAIN_ONE.0);
    let sql = format!("SELECT nosuch FROM {}", q("e_src"));
    let err = f.queries.explain(&tab, &sql, 10).await.unwrap_err();
    if kind == DbKind::Postgres {
        assert_eq!(err.position, Some(17), "{err:?}");
    }

    // 预览只取需要的行数，只接受一条查询语句。
    let page = f
        .queries
        .preview(
            &tab,
            &format!("SELECT id, name FROM {} ORDER BY id", q("e_src")),
            2,
        )
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 2);
    assert!(page.has_more);
    let err = f
        .queries
        .preview(&tab, &format!("DELETE FROM {}", q("e_src")), 2)
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::PREVIEW_NOT_QUERY.0);

    // 视图：新建、读回、原样保存没有语句、修改查询并改名。
    let caps = kind.caps();
    let vreq = |original: Option<ViewDef>, view: ViewDef| ViewReq {
        database: database.into(),
        schema: schema.into(),
        original,
        view,
    };
    let def = ViewDef {
        name: "e_view".into(),
        definition: format!("SELECT id, name FROM {} WHERE id > 0", q("e_src")),
        check_option: if caps.check_option {
            "CASCADED".into()
        } else {
            String::new()
        },
        ..Default::default()
    };
    view::save(&f.pool, id, &vreq(None, def)).await.unwrap();
    let loaded = view::load(&f.pool, id, database, schema, "e_view")
        .await
        .unwrap();
    assert!(loaded.definition.contains("e_src"), "{loaded:?}");
    assert_eq!(
        loaded.check_option,
        if caps.check_option { "CASCADED" } else { "" }
    );
    let same = view::statements(&f.pool, id, &vreq(Some(loaded.clone()), loaded.clone()))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    if kind == DbKind::Sqlite {
        let ev = f
            .run(
                &tab.id,
                "CREATE TRIGGER e_trg INSTEAD OF DELETE ON e_view BEGIN DELETE FROM e_src WHERE id = OLD.id; END",
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }
    let changed = ViewDef {
        name: "e_view2".into(),
        definition: format!("SELECT id, name FROM {} WHERE id > 1", q("e_src")),
        ..loaded.clone()
    };
    let r = view::save(&f.pool, id, &vreq(Some(loaded), changed)).await;
    assert!(r.is_ok(), "{r:?}");
    let after = view::load(&f.pool, id, database, schema, "e_view2")
        .await
        .unwrap();
    assert!(after.definition.contains('1'), "{after:?}");
    assert_eq!(
        query_one(
            f,
            &tab,
            &format!("SELECT COUNT(*) FROM {}", q("e_view2")),
            0
        )
        .await,
        "2"
    );
    let err = view::load(&f.pool, id, database, schema, "e_view")
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::DDL_NOT_FOUND.0);
    if kind == DbKind::Sqlite {
        let objects = f.pool.objects(id, database, schema).await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "e_trg" && o.table == "e_view2"),
            "{objects:?}"
        );
    }
    let err = view::statements(
        &f.pool,
        id,
        &vreq(
            None,
            ViewDef {
                name: "x".into(),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err.msg.i18n, "err.view.definitionEmpty");

    if caps.routines {
        routines(f, id, kind, database, schema, &tab).await;
    }

    f.run(
        &tab.id,
        &format!("DROP VIEW IF EXISTS {}", q("e_view2")),
        10,
    )
    .await;
    f.run(&tab.id, &format!("DROP TABLE IF EXISTS {}", q("e_src")), 10)
        .await;
    f.pool.tab_close(&tab.id);
}

async fn routines(f: &Fixture, id: &str, kind: DbKind, database: &str, schema: &str, tab: &Tab) {
    let q = |t: &str| kind.qualified(database, schema, t);
    let rreq = |original: Option<ObjRef>, source: String| RoutineReq {
        database: database.into(),
        schema: schema.into(),
        original,
        source,
    };
    let call = |obj: &ObjRef, params: Vec<RoutineParam>, values: &[&str]| {
        routine::call_sql(
            kind,
            &CallReq {
                database: database.into(),
                schema: schema.into(),
                kind: obj.kind,
                package: String::new(),
                name: obj.name.clone(),
                pipelined: false,
                params,
                values: values.iter().map(|v| v.to_string()).collect(),
            },
        )
        .unwrap()
    };
    let cleanup = match kind {
        DbKind::Mysql => format!(
            "DROP FUNCTION IF EXISTS {};\nDROP FUNCTION IF EXISTS {};\nDROP PROCEDURE IF EXISTS {}",
            q("new_function"),
            q("e_func"),
            q("e_proc")
        ),
        _ => format!(
            "DROP FUNCTION IF EXISTS {}(integer);\nDROP FUNCTION IF EXISTS {}(bigint);\nDROP PROCEDURE IF EXISTS {}(integer, integer)",
            q("new_function"),
            q("new_function"),
            q("e_proc")
        ),
    };
    f.run(&tab.id, &cleanup, 10).await;

    // 用模板新建函数，读回参数，调用。
    let source = routine::template(kind, database, schema, ObjectKind::Function, "").unwrap();
    let saved = routine::save(&f.pool, id, &rreq(None, source))
        .await
        .unwrap();
    assert_eq!(saved.obj.name, "new_function");
    assert_eq!(saved.obj.kind, ObjectKind::Function);
    let def = routine::load(&f.pool, id, database, schema, &saved.obj)
        .await
        .unwrap();
    assert_eq!(def.params.len(), 1, "{def:?}");
    assert_eq!(def.params[0].name, "p1");
    assert!(
        def.returns.to_ascii_lowercase().starts_with("int"),
        "{def:?}"
    );
    let ev = f
        .run(&tab.id, &call(&saved.obj, def.params.clone(), &["41"]), 10)
        .await;
    assert_eq!(last_value(&ev), "41");

    // 修改函数体。
    let edited = def.source.replace("RETURN p1;", "RETURN p1 + 1;");
    let saved = routine::save(&f.pool, id, &rreq(Some(saved.obj.clone()), edited.clone()))
        .await
        .unwrap();
    let ev = f
        .run(&tab.id, &call(&saved.obj, def.params.clone(), &["41"]), 10)
        .await;
    assert_eq!(last_value(&ev), "42");

    // 保存失败时原来的函数还在。
    let broken = edited.replace("RETURN p1 + 1;", "RETURN p1 +;");
    let err = routine::save(&f.pool, id, &rreq(Some(saved.obj.clone()), broken))
        .await
        .unwrap_err();
    assert!(!err.msg.text().is_empty());
    let ev = f
        .run(&tab.id, &call(&saved.obj, def.params.clone(), &["1"]), 10)
        .await;
    assert_eq!(last_value(&ev), "2");

    // 改名（MySQL）或改参数类型（PostgreSQL）后，原来的函数被替换。
    let (renamed, expect) = match kind {
        DbKind::Mysql => (
            edited.replacen("`new_function`", "`e_func`", 1),
            ("e_func", ""),
        ),
        _ => (
            edited.replacen("(p1 integer)", "(p1 bigint)", 1),
            ("new_function", "p1 bigint"),
        ),
    };
    let moved = routine::save(&f.pool, id, &rreq(Some(saved.obj.clone()), renamed))
        .await
        .unwrap();
    assert_eq!(
        (moved.obj.name.as_str(), moved.obj.args.as_str()),
        expect,
        "{moved:?}"
    );
    let objects = f.pool.objects(id, database, schema).await.unwrap();
    let exists = |o: &ObjRef| {
        objects
            .iter()
            .any(|x| x.kind == o.kind && x.name == o.name && x.args == o.args)
    };
    assert!(exists(&moved.obj) && !exists(&saved.obj), "{objects:?}");

    // 存储过程：输出参数由调用语句取回。
    let source = match kind {
        DbKind::Mysql => {
            "CREATE PROCEDURE e_proc(IN a INT, OUT b INT)\nBEGIN\n  SET b = a * 2;\nEND".to_string()
        }
        _ => format!(
            "CREATE OR REPLACE PROCEDURE {}(a integer, INOUT b integer)\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  b := a * 2;\nEND;\n$$",
            q("e_proc")
        ),
    };
    let proc = routine::save(&f.pool, id, &rreq(None, source))
        .await
        .unwrap()
        .obj;
    assert_eq!(proc.kind, ObjectKind::Procedure);
    let def = routine::load(&f.pool, id, database, schema, &proc)
        .await
        .unwrap();
    let modes: Vec<&str> = def.params.iter().map(|p| p.mode.as_str()).collect();
    assert_eq!(
        modes,
        if kind == DbKind::Mysql {
            ["IN", "OUT"]
        } else {
            ["IN", "INOUT"]
        }
    );
    let ev = f
        .run(&tab.id, &call(&proc, def.params, &["5", ""]), 10)
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(last_value(&ev), "10");

    // BEGIN ATOMIC 主体里的分号不结束语句：在查询标签里执行，读回的定义也能再保存。
    if kind == DbKind::Postgres {
        let name = q("e_atomic");
        let source = format!(
            "CREATE OR REPLACE FUNCTION {name}(a integer) RETURNS integer LANGUAGE sql\nBEGIN ATOMIC\n  \
             SELECT a;\n  SELECT CASE WHEN a > 1 THEN a * 2 ELSE 0 END;\nEND"
        );
        let ev = f
            .run(&tab.id, &format!("{source};\nSELECT {name}(4);"), 10)
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        assert_eq!(last_value(&ev), "8");
        let saved = routine::save(&f.pool, id, &rreq(None, source))
            .await
            .unwrap();
        let def = routine::load(&f.pool, id, database, schema, &saved.obj)
            .await
            .unwrap();
        assert!(def.source.contains("BEGIN ATOMIC"), "{def:?}");
        routine::save(&f.pool, id, &rreq(Some(saved.obj), def.source))
            .await
            .unwrap();
        let ev = f
            .run(
                &tab.id,
                &format!("SELECT {name}(5);\nDROP FUNCTION {name}(integer)"),
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    }

    let cleanup = match kind {
        DbKind::Mysql => format!(
            "DROP FUNCTION IF EXISTS {};\nDROP PROCEDURE IF EXISTS {}",
            q("e_func"),
            q("e_proc")
        ),
        _ => format!(
            "DROP FUNCTION IF EXISTS {}(bigint);\nDROP PROCEDURE IF EXISTS {}(integer, integer)",
            q("new_function"),
            q("e_proc")
        ),
    };
    let ev = f.run(&tab.id, &cleanup, 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
}

fn ssh_host(port: u16) -> SshHost {
    SshHost {
        host: "127.0.0.1".into(),
        port,
        user: "tunnel".into(),
        auth: SshAuth::Password,
        password: "tunnelpw".into(),
        ..Default::default()
    }
}

async fn query_one(f: &Fixture, tab: &Tab, sql: &str, col: usize) -> Value {
    let ev = f.run(&tab.id, sql, 10).await;
    let rows = of_type(&ev, "rows");
    assert!(!rows.is_empty(), "{sql}: {ev:?}");
    rows[0]["rows"][0][col].clone()
}

/// SSH 隧道：数据库地址写隧道主机看到的地址（docker 网络里的服务名）。
async fn ssh_tunnel(f: &Fixture, c: &Containers) {
    let ssh_port = c.port("ssh", "22");
    let mut my = server(DbKind::Mysql, 3306, "root", "rootpw");
    my.host = "mysql".into();
    my.ssh_id = f.ssh(ssh_host(ssh_port), vec![]);
    let id = f.save(my.clone());
    let info = f.pool.open(&id, None).await.unwrap();
    assert!(info.databases.iter().any(|d| d == "shop"));
    assert_eq!(
        *f.trust.asked.lock().unwrap(),
        [format!("127.0.0.1:{ssh_port}")],
        "第一次连接询问指纹"
    );
    let tab = f.pool.tab_open(&id, "shop").await.unwrap();
    assert_eq!(query_one(f, &tab, "SELECT 1", 0).await, "1");
    // 元数据会话和标签会话共用一条隧道。
    let (conn, _) = f.conns.connect_options(&id, None).unwrap();
    let ssh = f.conns.ssh().resolve(&conn.ssh_id).unwrap();
    let t = f
        .tunnels
        .get(
            &id,
            &conn.name,
            &TunnelSpec::from_conn(&conn, Some(&ssh), None).unwrap(),
        )
        .await
        .unwrap();
    assert!(Arc::strong_count(&t) >= 3, "会话没有共用隧道");
    drop(t);
    f.pool.close(&id);
    cancel_long_query(f, &id, "shop", "SELECT SLEEP(30)").await;
    // 指纹已记录，测试连接时不再询问。
    let r = f
        .conns
        .test(SaveConnReq {
            conn: my.clone(),
            clear_password: false,
        })
        .await
        .unwrap();
    assert!(r.server_version.starts_with("8.4"), "{}", r.server_version);
    assert_eq!(f.trust.asked.lock().unwrap().len(), 1);

    // PostgreSQL 经跳板机，隧道主机用加了密码的私钥登录。
    let (key, public) = keyfile::generate("phrase").unwrap();
    let key_id = f
        .conns
        .ssh()
        .keys()
        .add("tunnel", &key, "phrase")
        .unwrap()
        .0
        .id;
    let out = compose(&[
        "exec",
        "-T",
        "ssh",
        "sh",
        "-c",
        &format!(
            "install -d -o tunnel -g tunnel -m 700 /home/tunnel/.ssh \
             && echo '{public}' > /home/tunnel/.ssh/authorized_keys \
             && chown tunnel:tunnel /home/tunnel/.ssh/authorized_keys \
             && chmod 600 /home/tunnel/.ssh/authorized_keys"
        ),
    ])
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let jump_port = c.port("jump", "22");
    let mut pg = server(DbKind::Postgres, 5432, "postgres", "pgpw");
    pg.host = "postgres".into();
    let tunnel = SshHost {
        host: "ssh".into(),
        port: 22,
        user: "tunnel".into(),
        auth: SshAuth::Key,
        key_id,
        ..Default::default()
    };
    pg.ssh_id = f.ssh(tunnel, vec![ssh_host(jump_port)]);
    let pg_id = f.save(pg);
    f.pool.open(&pg_id, None).await.unwrap();
    assert_eq!(
        f.trust.asked.lock().unwrap()[1..],
        [format!("127.0.0.1:{jump_port}"), "ssh".to_string()]
    );
    let tab = f.pool.tab_open(&pg_id, "shop").await.unwrap();
    assert_eq!(
        query_one(f, &tab, "SELECT current_database()", 0).await,
        "shop"
    );
    f.pool.close(&pg_id);
    // 取消请求也经过隧道。
    cancel_long_query(f, &pg_id, "shop", "SELECT pg_sleep(30)").await;

    let mut bad = my.clone();
    bad.ssh_id = f.ssh(
        SshHost {
            password: "wrong".into(),
            ..ssh_host(ssh_port)
        },
        vec![],
    );
    let err = f.pool.open(&f.save(bad), None).await.unwrap_err();
    assert_eq!(
        (err.code, err.msg.i18n),
        (200001, "err.ssh.authDenied"),
        "{err}"
    );
    let mut lost = my.clone();
    lost.host = "nohost".into();
    let err = f.pool.open(&f.save(lost), None).await.unwrap_err();
    assert_eq!(
        (err.code, err.msg.i18n),
        (200004, "err.ssh.channelFailed"),
        "{err}"
    );
}

/// 测试用的 SOCKS5 代理（不认证），返回端口和收到的连接数。
async fn socks5_proxy() -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let n = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            n.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _ = async {
                    let mut greet = [0u8; 3];
                    s.read_exact(&mut greet).await?;
                    s.write_all(&[5, 0]).await?;
                    let mut head = [0u8; 4];
                    s.read_exact(&mut head).await?;
                    let host = match head[3] {
                        1 => {
                            let mut ip = [0u8; 4];
                            s.read_exact(&mut ip).await?;
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        _ => {
                            let mut name = vec![0u8; s.read_u8().await? as usize];
                            s.read_exact(&mut name).await?;
                            String::from_utf8_lossy(&name).into_owned()
                        }
                    };
                    let port = s.read_u16().await?;
                    let mut up = TcpStream::connect((host.as_str(), port)).await?;
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    tokio::io::copy_bidirectional(&mut s, &mut up).await?;
                    Ok::<_, std::io::Error>(())
                }
                .await;
            });
        }
    });
    (port, count)
}

/// 经代理连接数据库，以及经代理连接 SSH 服务器。
async fn proxy(f: &Fixture, c: &Containers) {
    let (port, count) = socks5_proxy().await;
    let socks = ProxyConfig {
        kind: ProxyKind::Socks5,
        host: "127.0.0.1".into(),
        port,
        ..Default::default()
    };
    let mut direct = server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw");
    direct.proxy_mode = ProxyMode::Custom;
    direct.proxy = socks.clone();
    let id = f.save(direct);
    f.pool.open(&id, None).await.unwrap();
    let tab = f.pool.tab_open(&id, "shop").await.unwrap();
    assert_eq!(query_one(f, &tab, "SELECT 1", 0).await, "1");
    assert!(count.load(Ordering::SeqCst) >= 2, "会话没有经过代理");
    f.pool.close(&id);

    // 默认代理：设置里没有配置时报错，配置后经它连接。
    let mut by_default = server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw");
    by_default.proxy_mode = ProxyMode::Default;
    let id = f.save(by_default);
    let err = f.pool.open(&id, None).await.unwrap_err();
    assert_eq!(err.msg.i18n, "err.conn.proxyNotConfigured", "{err}");
    f.conns.proxy().set_config(ProxySettings {
        kind: "socks5".into(),
        host: "127.0.0.1".into(),
        port,
        user: String::new(),
    });
    let before = count.load(Ordering::SeqCst);
    f.pool.open(&id, None).await.unwrap();
    assert!(count.load(Ordering::SeqCst) > before, "没有经过默认代理");
    f.pool.close(&id);
    f.conns.proxy().set_config(ProxySettings::default());

    let mut tunneled = server(DbKind::Postgres, 5432, "postgres", "pgpw");
    tunneled.host = "postgres".into();
    tunneled.ssh_id = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    tunneled.proxy_mode = ProxyMode::Custom;
    tunneled.proxy = socks;
    let before = count.load(Ordering::SeqCst);
    let id = f.save(tunneled);
    f.pool.open(&id, None).await.unwrap();
    let tab = f.pool.tab_open(&id, "shop").await.unwrap();
    assert_eq!(query_one(f, &tab, "SELECT 2", 0).await, "2");
    assert_eq!(
        count.load(Ordering::SeqCst),
        before + 1,
        "只有 SSH 连接经过代理"
    );
    f.pool.close(&id);

    let mut bad = server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw");
    bad.proxy_mode = ProxyMode::Custom;
    bad.proxy = ProxyConfig {
        kind: ProxyKind::Http,
        host: "127.0.0.1".into(),
        port: 1,
        ..Default::default()
    };
    let err = f.pool.open(&f.save(bad), None).await.unwrap_err();
    assert_eq!(
        (err.code, err.msg.i18n),
        (200004, "err.proxy.connectFailed"),
        "{err}"
    );
}

/// SSL：MySQL 8.4 自动生成了自签名证书；PostgreSQL 镜像默认没开 SSL。
async fn ssl(f: &Fixture, c: &Containers) {
    let port = c.port("mysql", "3306");
    let cipher = async |mode: SslMode, ca: &str| {
        let mut conn = server(DbKind::Mysql, port, "root", "rootpw");
        conn.ssl.mode = mode;
        conn.ssl.ca_file = ca.to_string();
        let id = f.save(conn);
        let r = match f.pool.open(&id, None).await {
            Ok(_) => {
                let tab = f.pool.tab_open(&id, "shop").await.unwrap();
                Ok(query_one(f, &tab, "SHOW SESSION STATUS LIKE 'Ssl_cipher'", 1).await)
            }
            Err(e) => Err(e),
        };
        f.pool.close(&id);
        r
    };
    assert_eq!(cipher(SslMode::Disable, "").await.unwrap(), "");
    assert_ne!(cipher(SslMode::Prefer, "").await.unwrap(), "");
    assert_ne!(cipher(SslMode::Require, "").await.unwrap(), "");
    std::fs::create_dir_all(&f.dir).unwrap();
    let ca = f.dir.join("ca.pem");
    let out = compose(&[
        "cp",
        "mysql:/var/lib/mysql/ca.pem",
        &ca.display().to_string(),
    ])
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ca = ca.display().to_string();
    assert_ne!(cipher(SslMode::VerifyCa, &ca).await.unwrap(), "");
    // 自动生成的证书里没有 127.0.0.1。
    let err = cipher(SslMode::VerifyFull, &ca).await.unwrap_err();
    assert_eq!(err.code, 300001, "{err}");
    // 没有 CA 时，自签名证书校验不过。
    assert_eq!(
        cipher(SslMode::VerifyCa, "").await.unwrap_err().code,
        300001
    );

    let pg = |mode| {
        let mut conn = server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        );
        conn.ssl.mode = mode;
        f.save(conn)
    };
    f.pool.open(&pg(SslMode::Prefer), None).await.unwrap();
    let err = f.pool.open(&pg(SslMode::Require), None).await.unwrap_err();
    assert_eq!(err.code, 300001, "{err}");
    f.pool.close_all();
}

/// 执行查询，返回全部行。
async fn all_rows(f: &Fixture, tab: &Tab, sql: &str) -> Vec<Value> {
    let ev = f.run(&tab.id, sql, 10000).await;
    assert!(of_type(&ev, "error").is_empty(), "{sql}: {ev:?}");
    of_type(&ev, "rows")
        .iter()
        .flat_map(|e| e["rows"].as_array().unwrap().clone())
        .collect()
}

async fn run_file(
    f: &Fixture,
    id: &str,
    database: &str,
    path: &std::path::Path,
    go_on: bool,
) -> RunFileResult {
    let tasks = Tasks::default();
    let g = tasks.start("t").unwrap();
    let req = RunFileReq {
        conn_id: id.into(),
        database: database.into(),
        path: path.display().to_string(),
        encoding: String::new(),
        continue_on_error: go_on,
    };
    sqlfile::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap()
}

async fn import_data(f: &Fixture, req: Value) -> rain_data::error::ApiResult<ImportResult> {
    let tasks = Tasks::default();
    let g = tasks.start("t").unwrap();
    let req: ImportReq = serde_json::from_value(req).unwrap();
    import::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(()))).await
}

/// 数据迁移：运行 SQL 文件、转储后在另一个库里还原并比较、导入向导、进程列表和变量。
/// restore 是还原用的连接和数据库。
async fn migration(
    f: &Fixture,
    id: &str,
    kind: DbKind,
    database: &str,
    schema: &str,
    restore: (&str, &str),
) {
    f.pool.open(id, None).await.unwrap();
    let dir = f.dir.join(format!("migration-{kind:?}"));
    std::fs::create_dir_all(&dir).unwrap();
    let script = match kind {
        DbKind::Mysql => "DROP VIEW IF EXISTS m_va;\nDROP VIEW IF EXISTS m_vb;\n\
             DROP TABLE IF EXISTS m_child, m_parent, m_imp, m_new, m_part;\nDROP PROCEDURE IF EXISTS m_proc;\n\
             CREATE TABLE m_parent (id INT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(50) NOT NULL, note TEXT, \
               data BLOB, total INT GENERATED ALWAYS AS (CHAR_LENGTH(name)) VIRTUAL);\n\
             CREATE TABLE m_part (id INT NOT NULL PRIMARY KEY) ROW_FORMAT=DYNAMIC \
               PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN MAXVALUE);\n\
             INSERT INTO m_part VALUES (1), (20);\n\
             CREATE TABLE m_child (id INT PRIMARY KEY, parent_id INT, \
               CONSTRAINT fk_child FOREIGN KEY (parent_id) REFERENCES m_parent (id));\n\
             CREATE TABLE m_imp (id INT PRIMARY KEY, name VARCHAR(50), qty INT);\n\
             INSERT INTO m_parent (id, name, note, data) VALUES (1, 'a''b\\\\c', '中文', X'00FF'), (2, 'x', NULL, NULL);\n\
             INSERT INTO m_child VALUES (10, 1), (11, 2);\n\
             CREATE VIEW m_vb AS SELECT c.id, p.name FROM m_child c JOIN m_parent p ON p.id = c.parent_id;\n\
             CREATE VIEW m_va AS SELECT id FROM m_vb;\n\
             CREATE TRIGGER m_trg BEFORE INSERT ON m_child FOR EACH ROW SET NEW.id = NEW.id;\n\
             DELIMITER $$\n\
             CREATE PROCEDURE m_proc() BEGIN SELECT 1; SELECT 2; END $$\n\
             DELIMITER ;\n"
            .to_string(),
        DbKind::Postgres => "DROP VIEW IF EXISTS m_va;\nDROP VIEW IF EXISTS m_vb;\n\
             DROP TABLE IF EXISTS m_child, m_parent, m_imp, m_new, m_part, m_inh_child, m_inh;\n\
             DROP FUNCTION IF EXISTS m_fn(integer);\nDROP SEQUENCE IF EXISTS m_seq;\n\
             CREATE SEQUENCE m_seq START 100;\n\
             CREATE TABLE m_part (id INT NOT NULL, created DATE NOT NULL) PARTITION BY RANGE (created);\n\
             CREATE TABLE m_part_2024 PARTITION OF m_part FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');\n\
             CREATE TABLE m_part_def PARTITION OF m_part DEFAULT;\n\
             CREATE INDEX m_part_idx ON m_part (id);\n\
             CREATE UNLOGGED TABLE m_inh (id INT, note TEXT) WITH (fillfactor = 70);\n\
             CREATE TABLE m_inh_child (extra INT) INHERITS (m_inh);\n\
             INSERT INTO m_part VALUES (1, '2024-05-01'), (2, '2030-01-01');\n\
             INSERT INTO m_inh VALUES (1, 'p');\n\
             INSERT INTO m_inh_child VALUES (2, 'c', 3);\n\
             CREATE TABLE m_parent (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name VARCHAR(50) NOT NULL, \
               note TEXT, data BYTEA, total INT GENERATED ALWAYS AS (length(name)) STORED, s SERIAL);\n\
             CREATE TABLE m_child (id INT PRIMARY KEY, parent_id INT CONSTRAINT fk_child REFERENCES m_parent (id));\n\
             CREATE TABLE m_imp (id INT PRIMARY KEY, name VARCHAR(50), qty INT);\n\
             INSERT INTO m_parent (name, note, data) VALUES ('a''b\\c', '中文', '\\x00ff'), ('x', NULL, NULL);\n\
             INSERT INTO m_child VALUES (10, 1), (11, 2);\n\
             SELECT nextval('m_seq');\n\
             CREATE VIEW m_vb AS SELECT c.id, p.name FROM m_child c JOIN m_parent p ON p.id = c.parent_id;\n\
             CREATE VIEW m_va AS SELECT id FROM m_vb;\n\
             CREATE FUNCTION m_fn(x integer) RETURNS integer LANGUAGE sql AS $$ SELECT x + 1; $$;\n"
            .to_string(),
        _ => "DROP VIEW IF EXISTS m_va;\nDROP VIEW IF EXISTS m_vb;\n\
             DROP TABLE IF EXISTS m_child;\nDROP TABLE IF EXISTS m_parent;\n\
             DROP TABLE IF EXISTS m_imp;\nDROP TABLE IF EXISTS m_new;\n\
             CREATE TABLE m_parent (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, note TEXT, \
               data BLOB, total INT GENERATED ALWAYS AS (id * 2) VIRTUAL);\n\
             CREATE TABLE m_child (id INTEGER PRIMARY KEY, parent_id INT REFERENCES m_parent (id));\n\
             CREATE TABLE m_imp (id INT PRIMARY KEY, name VARCHAR(50), qty INT);\n\
             INSERT INTO m_parent (id, name, note, data) VALUES (1, 'a''b\\c', '中文', X'00FF'), (2, 'x', NULL, NULL);\n\
             INSERT INTO m_child VALUES (10, 1), (11, 2);\n\
             CREATE VIEW m_vb AS SELECT c.id, p.name FROM m_child c JOIN m_parent p ON p.id = c.parent_id;\n\
             CREATE VIEW m_va AS SELECT id FROM m_vb;\n\
             CREATE TRIGGER m_trg AFTER INSERT ON m_child BEGIN\n  UPDATE m_parent SET note = 'x' WHERE id = NEW.parent_id;\nEND;\n"
            .to_string(),
    };

    // 运行 SQL 文件（带 BOM）。
    let file = dir.join("setup.sql");
    std::fs::write(&file, format!("\u{feff}{script}")).unwrap();
    let r = run_file(f, id, database, &file, false).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    assert!(r.statements >= 12, "{r:?}");
    let bad = dir.join("bad.sql");
    std::fs::write(
        &bad,
        "SELECT 1;\n\nSELECT nosuch FROM nosuch_table;\nSELECT 2;\n",
    )
    .unwrap();
    let r = run_file(f, id, database, &bad, true).await;
    assert_eq!((r.statements, r.errors), (3, 1));
    assert_eq!(r.log[0].line, 3);
    let r = run_file(f, id, database, &bad, false).await;
    assert_eq!((r.statements, r.errors), (2, 1));

    // 转储选中的对象，在另一个库里运行，结果应该一样。
    let names = [
        "m_parent",
        "m_child",
        "m_va",
        "m_vb",
        "m_trg",
        "m_proc",
        "m_fn",
        "m_seq",
        "m_part",
        "m_part_2024",
        "m_part_def",
        "m_inh",
        "m_inh_child",
    ];
    let objects: Vec<ObjRef> = f
        .pool
        .objects(id, database, schema)
        .await
        .unwrap()
        .into_iter()
        .filter(|o| names.contains(&o.name.as_str()))
        .map(|o| ObjRef {
            kind: o.kind,
            name: o.name,
            table: o.table,
            args: o.args,
        })
        .collect();
    let out = dir.join("dump.sql");
    let tasks = Tasks::default();
    let g = tasks.start("d").unwrap();
    let req: DumpReq = serde_json::from_value(serde_json::json!({
        "connId": id, "database": database, "schema": schema, "path": out,
        "objects": objects, "content": "both", "drop": true,
    }))
    .unwrap();
    let d = dump::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap();
    // 分区表、继承表的行各转储一次：父表只取自己的行。
    let extra = match kind {
        DbKind::Mysql => 2,
        DbKind::Postgres => 4,
        _ => 0,
    };
    assert_eq!(d.rows, 4 + extra);
    assert!(!dir.join("dump.sql.part").exists());
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("DROP VIEW IF EXISTS"), "{text}");
    // 视图按依赖排序：m_va 引用 m_vb，要在后面创建。
    let created = |name: &str| {
        text.lines()
            .position(|l| l.starts_with("CREATE") && l.contains("VIEW") && l.contains(name))
            .unwrap_or_else(|| panic!("没有创建 {name}：{text}"))
    };
    assert!(created("m_va") > created("m_vb"));

    let (rid, rdb) = restore;
    if !f.pool.is_open(rid) {
        f.pool.open(rid, None).await.unwrap();
    }
    let r = run_file(f, rid, rdb, &out, false).await;
    assert_eq!(r.errors, 0, "{:?}\n{text}", r.log);
    // 再运行一次：DROP 语句先删掉已有对象。
    let r = run_file(f, rid, rdb, &out, false).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    let src = f.pool.tab_open(id, database).await.unwrap();
    let dst = f.pool.tab_open(rid, rdb).await.unwrap();
    for sql in [
        "SELECT * FROM m_parent ORDER BY id",
        "SELECT * FROM m_child ORDER BY id",
        "SELECT * FROM m_va ORDER BY id",
    ] {
        assert_eq!(
            all_rows(f, &src, sql).await,
            all_rows(f, &dst, sql).await,
            "{sql}"
        );
    }
    // 自增值、外键、例程、序列都还原了。
    all_rows(f, &dst, "INSERT INTO m_parent (name) VALUES ('new')").await;
    let max = all_rows(f, &dst, "SELECT MAX(id) FROM m_parent").await;
    assert_eq!(max[0][0], "3");
    if kind != DbKind::Sqlite {
        let ev = f
            .run(&dst.id, "INSERT INTO m_child VALUES (99, 12345)", 10)
            .await;
        assert_eq!(of_type(&ev, "error").len(), 1, "外键应该还在");
    }
    match kind {
        DbKind::Mysql => {
            all_rows(f, &dst, "CALL m_proc()").await;
            let sql = "SELECT * FROM m_part ORDER BY id";
            assert_eq!(all_rows(f, &src, sql).await, all_rows(f, &dst, sql).await);
            let opts = all_rows(
                f,
                &dst,
                "SELECT CREATE_OPTIONS FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'm_part'",
            )
            .await;
            let opts = opts[0][0].as_str().unwrap().to_lowercase();
            assert!(
                opts.contains("partitioned") && opts.contains("row_format=dynamic"),
                "{opts}"
            );
        }
        DbKind::Postgres => {
            assert_eq!(all_rows(f, &dst, "SELECT m_fn(1)").await[0][0], "2");
            assert_eq!(
                all_rows(f, &dst, "SELECT nextval('m_seq')").await[0][0],
                "101"
            );
            for sql in [
                "SELECT * FROM m_part ORDER BY id",
                "SELECT * FROM m_inh ORDER BY id",
                "SELECT * FROM m_inh_child ORDER BY id",
            ] {
                assert_eq!(
                    all_rows(f, &src, sql).await,
                    all_rows(f, &dst, sql).await,
                    "{sql}"
                );
            }
            let sql = "SELECT c.relname::text, c.relkind::text, c.relpersistence::text, COALESCE(c.reloptions::text, ''), \
                       COALESCE((SELECT p.relname::text FROM pg_inherits h JOIN pg_class p ON p.oid = h.inhparent \
                         WHERE h.inhrelid = c.oid), '') \
                       FROM pg_class c WHERE c.relname IN ('m_part', 'm_part_2024', 'm_inh', 'm_inh_child') \
                       AND c.relnamespace = current_schema()::regnamespace ORDER BY 1";
            assert_eq!(
                all_rows(f, &src, sql).await,
                all_rows(f, &dst, sql).await,
                "分区、继承和表选项"
            );
            // 父表的索引建到了每个分区上，分区上没有多出的索引。
            let sql = "SELECT tablename::text, indexname::text FROM pg_indexes \
                       WHERE schemaname = current_schema() AND tablename LIKE 'm_part%' ORDER BY 1, 2";
            let idx = all_rows(f, &dst, sql).await;
            assert_eq!(idx.len(), 3, "{idx:?}");
            assert_eq!(all_rows(f, &src, sql).await, idx);
        }
        _ => {
            let t = all_rows(
                f,
                &dst,
                "SELECT name FROM sqlite_master WHERE type = 'trigger'",
            )
            .await;
            assert_eq!(t[0][0], "m_trg");
        }
    }

    // 导入向导：追加时跳过出错的行。
    let csv = dir.join("imp.csv");
    std::fs::write(&csv, "id,name,qty\n1,a,10\n2,b,\n1,dup,5\n").unwrap();
    let base = serde_json::json!({
        "connId": id, "database": database, "schema": schema, "path": csv,
        "source": { "format": "csv", "header": true },
        "table": "m_imp",
        "columns": [{ "target": "id", "source": 0 }, { "target": "name", "source": 1 }, { "target": "qty", "source": 2 }],
        "mode": "append", "continueOnError": true, "emptyAsNull": true,
    });
    let r = import_data(f, base.clone()).await.unwrap();
    assert_eq!((r.read, r.imported, r.errors), (3, 2, 1), "{r:?}");
    assert_eq!(r.log[0].row, 3);
    let rows = all_rows(f, &src, "SELECT id, qty FROM m_imp ORDER BY id").await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1][1], Value::Null);
    // 出错停止时整体回滚，替换模式清空的数据也恢复。
    let mut req = base.clone();
    req["mode"] = "replace".into();
    req["continueOnError"] = false.into();
    let r = import_data(f, req).await.unwrap();
    assert!(r.rolled_back);
    assert_eq!(all_rows(f, &src, "SELECT id FROM m_imp").await.len(), 2);
    // 更新和插入：JSON。
    let json = dir.join("imp.json");
    std::fs::write(
        &json,
        r#"[{"id": 2, "name": "B", "qty": 20}, {"id": 4, "name": "d", "qty": 1}]"#,
    )
    .unwrap();
    let mut req = base.clone();
    req["path"] = json.display().to_string().into();
    req["source"] = serde_json::json!({ "format": "json" });
    req["mode"] = "upsert".into();
    let r = import_data(f, req).await.unwrap();
    assert_eq!(r.imported, 2, "{r:?}");
    let rows = all_rows(f, &src, "SELECT id, name FROM m_imp ORDER BY id").await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1][1], "B");
    // 只更新。
    let upd = dir.join("upd.csv");
    std::fs::write(&upd, "id,qty\n1,99\n").unwrap();
    let mut req = base.clone();
    req["path"] = upd.display().to_string().into();
    req["mode"] = "update".into();
    req["columns"] =
        serde_json::json!([{ "target": "id", "source": 0 }, { "target": "qty", "source": 1 }]);
    import_data(f, req).await.unwrap();
    let rows = all_rows(f, &src, "SELECT qty FROM m_imp WHERE id = 1").await;
    assert_eq!(rows[0][0], "99");
    // 没有主键时不能更新。
    let mut req = base.clone();
    req["mode"] = "upsert".into();
    req["create"] = true.into();
    req["table"] = "m_new".into();
    assert_eq!(
        import_data(f, req).await.unwrap_err().code,
        rain_data::error::IMPORT_NO_KEY.0
    );
    // 新建表：类型用预览推测的。
    let p = import::preview(
        csv.display().to_string(),
        serde_json::from_value(base["source"].clone()).unwrap(),
        kind,
    )
    .await
    .unwrap();
    assert_eq!(p.columns, ["id", "name", "qty"]);
    let mut req = base.clone();
    req["create"] = true.into();
    req["table"] = "m_new".into();
    req["columns"] = serde_json::json!(
        (0..3).map(|i| serde_json::json!({ "target": p.columns[i], "source": i, "typeName": p.types[i] })).collect::<Vec<_>>()
    );
    let r = import_data(f, req).await.unwrap();
    assert_eq!(r.imported, 3, "{r:?}");
    assert_eq!(all_rows(f, &src, "SELECT * FROM m_new").await.len(), 3);

    // 进程列表和变量。
    let vars = f.pool.variables(id, false, false).await.unwrap();
    assert!(!vars.is_empty());
    let caps = kind.caps();
    if caps.server_status {
        assert!(
            !f.pool
                .variables(id, true, caps.variable_scope)
                .await
                .unwrap()
                .is_empty()
        );
    }
    if caps.processes {
        let pid_sql = if kind == DbKind::Mysql {
            "SELECT CONNECTION_ID()"
        } else {
            "SELECT pg_backend_pid()"
        };
        let victim = f.pool.tab_open(id, database).await.unwrap();
        let pid: u64 = all_rows(f, &victim, pid_sql).await[0][0]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let p = f.pool.processes(id).await.unwrap();
        assert!(
            p.rows
                .iter()
                .any(|r| r[0].as_deref() == Some(&pid.to_string())),
            "{p:?}"
        );
        f.pool.kill(id, &pid.to_string(), false).await.unwrap();
    }
    f.pool.close(id);
    f.pool.close(rid);
}

/// 数据传输的一端：连接、数据库、模式和数据库类型。
#[derive(Clone, Copy)]
struct End<'a> {
    id: &'a str,
    kind: DbKind,
    database: &'a str,
    schema: &'a str,
}

/// 在源上建两张有外键的表和一个视图。
async fn transfer_source(f: &Fixture, e: End<'_>) {
    f.pool.open(e.id, None).await.unwrap();
    let script = match e.kind {
        DbKind::Mysql => {
            "DROP VIEW IF EXISTS v_parent;\nDROP TABLE IF EXISTS t_child, t_parent;\n\
             CREATE TABLE t_parent (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL DEFAULT 'x', \
               price DECIMAL(10,2), flag TINYINT(1), created DATETIME, data BLOB, note TEXT);\n\
             CREATE TABLE t_child (id INT PRIMARY KEY, parent_id INT NOT NULL, qty INT, KEY idx_t_child_qty (qty), \
               CONSTRAINT fk_t_child FOREIGN KEY (parent_id) REFERENCES t_parent (id) ON DELETE CASCADE);\n\
             INSERT INTO t_parent VALUES (1, 'a''b\\\\c', 1.50, 1, '2024-01-02 03:04:05', X'00FF', '中文'), \
               (2, 'x', NULL, 0, NULL, NULL, NULL);\n\
             INSERT INTO t_child VALUES (10, 1, 5), (11, 2, 7);\n\
             CREATE VIEW v_parent AS SELECT id, name FROM t_parent;\n"
        }
        DbKind::Postgres => {
            "DROP VIEW IF EXISTS v_parent;\nDROP TABLE IF EXISTS t_child, t_parent;\n\
             CREATE TABLE t_parent (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, \
               name VARCHAR(50) NOT NULL DEFAULT 'x', price NUMERIC(10,2), flag BOOLEAN, created TIMESTAMP, \
               data BYTEA, note TEXT);\n\
             CREATE TABLE t_child (id INT PRIMARY KEY, parent_id INT NOT NULL REFERENCES t_parent (id) ON DELETE CASCADE, qty INT);\n\
             CREATE INDEX idx_t_child_qty ON t_child (qty);\n\
             INSERT INTO t_parent VALUES (1, 'a''b\\c', 1.50, true, '2024-01-02 03:04:05', '\\x00ff', '中文'), \
               (2, 'x', NULL, false, NULL, NULL, NULL);\n\
             SELECT setval(pg_get_serial_sequence('t_parent', 'id'), 2);\n\
             INSERT INTO t_child VALUES (10, 1, 5), (11, 2, 7);\n\
             CREATE VIEW v_parent AS SELECT id, name FROM t_parent;\n"
        }
        _ => {
            "DROP VIEW IF EXISTS v_parent;\nDROP TABLE IF EXISTS t_child;\nDROP TABLE IF EXISTS t_parent;\n\
             CREATE TABLE t_parent (id INTEGER PRIMARY KEY AUTOINCREMENT, name VARCHAR(50) NOT NULL DEFAULT 'x', \
               price NUMERIC(10,2), flag BOOLEAN, created DATETIME, data BLOB, note TEXT);\n\
             CREATE TABLE t_child (id INTEGER PRIMARY KEY, parent_id INT NOT NULL REFERENCES t_parent (id) ON DELETE CASCADE, qty INT);\n\
             CREATE INDEX idx_t_child_qty ON t_child (qty);\n\
             INSERT INTO t_parent VALUES (1, 'a''b\\c', 1.50, 1, '2024-01-02 03:04:05', X'00FF', '中文'), \
               (2, 'x', NULL, 0, NULL, NULL, NULL);\n\
             INSERT INTO t_child VALUES (10, 1, 5), (11, 2, 7);\n\
             CREATE VIEW v_parent AS SELECT id, name FROM t_parent;\n"
        }
    };
    let tab = f.pool.tab_open(e.id, e.database).await.unwrap();
    let ev = f.run(&tab.id, script, 100).await;
    assert!(of_type(&ev, "error").is_empty(), "{:?}: {ev:?}", e.kind);
    f.pool.tab_close(&tab.id);
}

async fn transfer(f: &Fixture, req: Value) -> rain_data::service::data_transfer::TransferResult {
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: TransferReq = serde_json::from_value(req).unwrap();
    data_transfer::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap()
}

fn objects_json(names: &[&str]) -> Value {
    Value::Array(
        names
            .iter()
            .map(|n| {
                let kind = if n.starts_with("v_") { "view" } else { "table" };
                serde_json::json!({ "kind": kind, "name": n })
            })
            .collect(),
    )
}

/// 检查目标里的表：数据、外键、索引、自增值；same 时视图也应该传过来。
async fn transfer_check(f: &Fixture, t: End<'_>, same: bool, label: &str) {
    f.pool.open(t.id, None).await.unwrap();
    let tab = f.pool.tab_open(t.id, t.database).await.unwrap();
    let hex = match t.kind {
        DbKind::Mysql => "HEX(data)",
        DbKind::Postgres => "upper(encode(data, 'hex'))",
        _ => "hex(data)",
    };
    let rows = all_rows(
        f,
        &tab,
        &format!("SELECT id, name, price, flag, created, {hex}, note FROM t_parent ORDER BY id"),
    )
    .await;
    assert_eq!(rows.len(), 2, "{label}");
    let r = rows[0].as_array().unwrap();
    assert_eq!(r[0], "1", "{label}");
    assert_eq!(r[1], "a'b\\c", "{label}");
    assert_eq!(
        r[2].as_str().unwrap().parse::<f64>().unwrap(),
        1.5,
        "{label}"
    );
    assert!(
        matches!(r[3].as_str(), Some("1" | "t" | "true")),
        "{label}: {r:?}"
    );
    assert_eq!(
        &r[4].as_str().unwrap()[..19],
        "2024-01-02 03:04:05",
        "{label}"
    );
    assert_eq!(r[5], "00FF", "{label}");
    assert_eq!(r[6], "中文", "{label}");
    let r = rows[1].as_array().unwrap();
    assert!(
        matches!(r[3].as_str(), Some("0" | "f" | "false")),
        "{label}: {r:?}"
    );
    assert_eq!(r[2], Value::Null, "{label}");
    assert_eq!(
        all_rows(f, &tab, "SELECT COUNT(*) FROM t_child").await[0][0],
        "2",
        "{label}"
    );
    let def = f
        .pool
        .table_def(t.id, t.database, t.schema, "t_child")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(def.foreign_keys.len(), 1, "{label}: {def:?}");
    assert_eq!(def.foreign_keys[0].on_delete, "CASCADE", "{label}");
    assert!(
        def.indexes.iter().any(|i| i.columns[0].column == "qty"),
        "{label}: {def:?}"
    );
    // 批量读取：按要求的顺序，跳过不存在的表，和单独读取的结果一样。
    let mut s = f.pool.temp_session(t.id, t.database).await.unwrap();
    let names = ["t_child", "no_such_table", "t_parent"].map(String::from);
    let defs = s.table_defs(t.database, t.schema, &names).await.unwrap();
    let parent = f
        .pool
        .table_def(t.id, t.database, t.schema, "t_parent")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(defs, [def, parent], "{label}");
    s.close().await;
    if same {
        assert_eq!(
            all_rows(f, &tab, "SELECT COUNT(*) FROM v_parent").await[0][0],
            "2",
            "{label}"
        );
    }
    // 自增值接着源里最大的值。
    let ev = f
        .run(&tab.id, "INSERT INTO t_parent (name) VALUES ('new')", 10)
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{label}: {ev:?}");
    assert_eq!(
        all_rows(f, &tab, "SELECT MAX(id) FROM t_parent").await[0][0],
        "3",
        "{label}"
    );
    f.pool.tab_close(&tab.id);
}

/// 在各端之间两两传输。targets 里和源同类型的一端应该是另一个数据库。
async fn transfer_matrix(f: &Fixture, sources: &[End<'_>], targets: &[End<'_>]) {
    for s in sources {
        transfer_source(f, *s).await;
        for t in targets {
            let label = format!("{:?} -> {:?}", s.kind, t.kind);
            let same = s.kind == t.kind;
            f.pool.open(t.id, None).await.unwrap();
            // 跨类型时目标里没有视图，先删掉上一次同类型传输留下的。
            if !same {
                let tab = f.pool.tab_open(t.id, t.database).await.unwrap();
                f.run(&tab.id, "DROP VIEW IF EXISTS v_parent", 10).await;
                f.pool.tab_close(&tab.id);
            }
            let r = transfer(
                f,
                serde_json::json!({
                    "source": { "connId": s.id, "database": s.database, "schema": s.schema },
                    "target": { "connId": t.id, "database": t.database, "schema": t.schema },
                    "objects": objects_json(&["t_parent", "t_child", "v_parent"]),
                    "options": { "drop": true }
                }),
            )
            .await;
            assert_eq!(r.errors, 0, "{label}: {:?}", r.log);
            assert_eq!((r.tables, r.rows), (2, 4), "{label}");
            assert_eq!(r.objects, if same { 1 } else { 0 }, "{label}");
            transfer_check(f, *t, same, &label).await;
        }
    }
}

/// 写入已有的表：主键冲突时出错跳过只跳过冲突的行，清空后再写入没有错误；传输到 SQL 文件后在 restore 上运行。
async fn transfer_existing_and_file(
    f: &Fixture,
    s: End<'_>,
    t: End<'_>,
    file_kind: DbKind,
    restore: End<'_>,
) {
    transfer_source(f, s).await;
    f.pool.open(t.id, None).await.unwrap();
    let base = serde_json::json!({
        "source": { "connId": s.id, "database": s.database, "schema": s.schema },
        "target": { "connId": t.id, "database": t.database, "schema": t.schema },
        "objects": objects_json(&["t_parent", "t_child"]),
    });
    let with = |options: Value| {
        let mut v = base.clone();
        v["options"] = options;
        v
    };
    let r = transfer(f, with(serde_json::json!({ "drop": true }))).await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    let r = transfer(f, with(serde_json::json!({ "continueOnError": true }))).await;
    assert_eq!((r.rows, r.errors), (0, 4), "{:?}", r.log);
    let r = transfer(f, with(serde_json::json!({ "empty": true }))).await;
    assert_eq!((r.rows, r.errors), (4, 0), "{:?}", r.log);
    // 出错停止：第一张表回滚，后面的表不再处理。
    let r = transfer(f, with(serde_json::json!({}))).await;
    assert_eq!(r.errors, 1, "{:?}", r.log);
    assert_eq!(r.rows, 0);

    // 同一张表不能既是源又是目标。
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let mut same = base.clone();
    same["target"] = same["source"].clone();
    let req: TransferReq = serde_json::from_value(same).unwrap();
    let err = data_transfer::run(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap_err();
    assert_eq!(err.code, 800001);

    let path = f
        .dir
        .join(format!("transfer-{:?}-{file_kind:?}.sql", s.kind));
    let r = transfer(
        f,
        serde_json::json!({
            "source": { "connId": s.id, "database": s.database, "schema": s.schema },
            "target": { "path": path.display().to_string(), "kind": file_kind },
            "objects": objects_json(&["t_parent", "t_child", "v_parent"]),
            "options": { "drop": true }
        }),
    )
    .await;
    assert_eq!(r.errors, 0, "{:?}", r.log);
    let sql = std::fs::read_to_string(&path).unwrap();
    assert!(sql.contains("CREATE TABLE"), "{sql}");
    let tab = f.pool.tab_open(restore.id, restore.database).await.unwrap();
    f.run(&tab.id, "DROP VIEW IF EXISTS v_parent", 10).await;
    f.pool.tab_close(&tab.id);
    let r = run_file(f, restore.id, restore.database, &path, false).await;
    assert_eq!(r.errors, 0, "{:?}\n{sql}", r.log);
    transfer_check(
        f,
        restore,
        s.kind == file_kind,
        &format!("file {:?} -> {file_kind:?}", s.kind),
    )
    .await;
}

/// 导出连接（用导出密码加密已保存的密码）后导入，得到同样配置和密码的新连接。
/// 比较 s 和 t 的结构；snapshot 不为空时以快照文件为源。
async fn sync_compare(f: &Fixture, s: End<'_>, t: End<'_>, snapshot: &str) -> CompareResult {
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: CompareReq = serde_json::from_value(serde_json::json!({
        "source": {
            "connId": if snapshot.is_empty() { s.id } else { "" },
            "database": s.database,
            "schema": s.schema,
            "snapshot": snapshot,
        },
        "target": { "connId": t.id, "database": t.database, "schema": t.schema },
        "kinds": ["table", "view", "materializedView", "function", "procedure", "trigger", "event", "sequence"],
    }))
    .unwrap();
    schema_sync::compare(&f.pool, &g.ctl, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap()
}

fn not_same(r: &CompareResult) -> Vec<String> {
    r.diffs
        .iter()
        .filter(|d| d.status != DiffStatus::Same)
        .map(|d| {
            format!(
                "{} {:?}\n--- source\n{}\n--- target\n{}\n--- steps\n{:?}",
                d.name, d.status, d.source_ddl, d.target_ddl, d.steps
            )
        })
        .collect()
}

/// 结构同步：两侧建不同的结构，同步全部差异后再比较应该全部相同，目标原有的数据保留。
async fn schema_sync_check(f: &Fixture, s: End<'_>, t: End<'_>, setup_db: &str) {
    let kind = s.kind;
    let (source, target) = match kind {
        DbKind::Mysql => (
            "DROP DATABASE IF EXISTS sync_a; CREATE DATABASE sync_a; USE sync_a;\n\
             CREATE TABLE customer (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL, email VARCHAR(100), KEY idx_email (email)) COMMENT='客户';\n\
             CREATE TABLE orders (id INT AUTO_INCREMENT PRIMARY KEY, customer_id INT NOT NULL, total DECIMAL(10,2) DEFAULT 0, \
               note VARCHAR(200), CONSTRAINT ck_total CHECK (total >= 0), \
               CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customer (id));\n\
             CREATE TABLE only_src (id INT PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id, c.name FROM orders o JOIN customer c ON c.id = o.customer_id;\n\
             CREATE TRIGGER trg_orders BEFORE INSERT ON orders FOR EACH ROW SET NEW.note = COALESCE(NEW.note, '');\n\
             DELIMITER $$\n\
             CREATE PROCEDURE p_count() BEGIN SELECT COUNT(*) FROM orders; END$$\n\
             DELIMITER ;\n",
            "DROP DATABASE IF EXISTS sync_b; CREATE DATABASE sync_b; USE sync_b;\n\
             CREATE TABLE customer (id INT PRIMARY KEY, name VARCHAR(30) NOT NULL, legacy INT) COMMENT='旧';\n\
             CREATE TABLE orders (id INT AUTO_INCREMENT PRIMARY KEY, customer_id INT NOT NULL, total DECIMAL(8,2) DEFAULT 0, note TEXT);\n\
             CREATE TABLE only_dst (id INT PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id FROM orders o;\n\
             DELIMITER $$\n\
             CREATE PROCEDURE p_count() BEGIN SELECT 1; END$$\n\
             DELIMITER ;\n\
             INSERT INTO customer VALUES (1, 'a', 0);\n\
             INSERT INTO orders (customer_id, total, note) VALUES (1, 5, 'x');\n",
        ),
        DbKind::Postgres => (
            "DROP SCHEMA IF EXISTS sync_a CASCADE; CREATE SCHEMA sync_a; SET search_path TO sync_a;\n\
             CREATE TABLE customer (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL, email VARCHAR(100));\n\
             CREATE INDEX idx_email ON customer (email);\n\
             COMMENT ON TABLE customer IS '客户';\n\
             CREATE TABLE orders (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, customer_id INT NOT NULL, \
               total NUMERIC(10,2) DEFAULT 0, note VARCHAR(200), CONSTRAINT ck_total CHECK (total >= 0), \
               CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customer (id));\n\
             CREATE INDEX idx_note ON orders (note) WHERE note IS NOT NULL;\n\
             CREATE TABLE only_src (id INT PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id, c.name FROM orders o JOIN customer c ON c.id = o.customer_id;\n\
             CREATE SEQUENCE seq_a START WITH 10;\n\
             CREATE FUNCTION f_total(x integer) RETURNS integer LANGUAGE sql AS $$ SELECT x * 2 $$;\n\
             CREATE FUNCTION trg_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.note := COALESCE(NEW.note, ''); RETURN NEW; END $$;\n\
             CREATE TRIGGER trg_orders BEFORE INSERT ON orders FOR EACH ROW EXECUTE FUNCTION trg_fn();\n",
            "DROP SCHEMA IF EXISTS sync_b CASCADE; CREATE SCHEMA sync_b; SET search_path TO sync_b;\n\
             CREATE TABLE customer (id INT PRIMARY KEY, name VARCHAR(30) NOT NULL, legacy INT);\n\
             COMMENT ON TABLE customer IS '旧';\n\
             CREATE TABLE orders (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, customer_id INT NOT NULL, \
               total NUMERIC(8,2) DEFAULT 0, note TEXT);\n\
             CREATE TABLE only_dst (id INT PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id FROM orders o;\n\
             CREATE FUNCTION f_total(x integer) RETURNS integer LANGUAGE sql AS $$ SELECT x $$;\n\
             INSERT INTO customer VALUES (1, 'a', 0);\n\
             INSERT INTO orders (customer_id, total, note) VALUES (1, 5, 'x');\n",
        ),
        _ => (
            "CREATE TABLE customer (id INTEGER PRIMARY KEY, name VARCHAR(50) NOT NULL, email VARCHAR(100));\n\
             CREATE INDEX idx_email ON customer (email);\n\
             CREATE TABLE orders (id INTEGER PRIMARY KEY AUTOINCREMENT, customer_id INT NOT NULL REFERENCES customer (id), \
               total NUMERIC(10,2) DEFAULT 0, note VARCHAR(200), CONSTRAINT ck_total CHECK (total >= 0));\n\
             CREATE INDEX idx_note ON orders (note) WHERE note IS NOT NULL;\n\
             CREATE TABLE only_src (id INTEGER PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id, c.name FROM orders o JOIN customer c ON c.id = o.customer_id;\n\
             CREATE TRIGGER trg_orders AFTER INSERT ON orders BEGIN UPDATE orders SET note = COALESCE(note, '') WHERE id = NEW.id; END;\n",
            "CREATE TABLE customer (id INTEGER PRIMARY KEY, name VARCHAR(30) NOT NULL, legacy INT);\n\
             CREATE TABLE orders (id INTEGER PRIMARY KEY AUTOINCREMENT, customer_id INT NOT NULL, total NUMERIC(8,2) DEFAULT 0, note TEXT);\n\
             CREATE TABLE only_dst (id INTEGER PRIMARY KEY);\n\
             CREATE VIEW v_orders AS SELECT o.id FROM orders o;\n\
             INSERT INTO customer VALUES (1, 'a', 0);\n\
             INSERT INTO orders (customer_id, total, note) VALUES (1, 5, 'x');\n",
        ),
    };
    for (e, script) in [(s, source), (t, target)] {
        f.pool.open(e.id, None).await.unwrap();
        let db = if setup_db.is_empty() {
            e.database
        } else {
            setup_db
        };
        let tab = f.pool.tab_open(e.id, db).await.unwrap();
        let ev = f.run(&tab.id, script, 100).await;
        assert!(of_type(&ev, "error").is_empty(), "{kind:?}: {ev:?}");
        f.pool.tab_close(&tab.id);
    }

    let r = sync_compare(f, s, t, "").await;
    let find = |name: &str| {
        r.diffs
            .iter()
            .find(|d| d.name == name)
            .unwrap_or_else(|| panic!("{kind:?} {name}: {:?}", r.diffs))
    };
    let status = |name: &str| find(name).status;
    assert_eq!(status("customer"), DiffStatus::Alter, "{kind:?}");
    assert_eq!(status("orders"), DiffStatus::Alter, "{kind:?}");
    assert_eq!(status("only_src"), DiffStatus::Create, "{kind:?}");
    assert_eq!(status("only_dst"), DiffStatus::Drop, "{kind:?}");
    assert_eq!(status("v_orders"), DiffStatus::Alter, "{kind:?}");
    assert_eq!(status("trg_orders"), DiffStatus::Create, "{kind:?}");
    assert!(!find("customer").data_loss.is_empty(), "{kind:?}");
    assert!(!find("only_dst").data_loss.is_empty(), "{kind:?}");
    match kind {
        DbKind::Mysql => assert_eq!(status("p_count"), DiffStatus::Alter),
        DbKind::Postgres => {
            assert_eq!(status("f_total"), DiffStatus::Alter);
            assert_eq!(status("trg_fn"), DiffStatus::Create);
            assert_eq!(status("seq_a"), DiffStatus::Create);
        }
        _ => {}
    }

    let target_end = data_transfer::Endpoint {
        conn_id: t.id.into(),
        database: t.database.into(),
        schema: t.schema.into(),
    };
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();

    // 第一阶段：只勾选 customer 表的新增列 email，不同步其索引、删列和其他表。
    let syncs = SchemaSyncs::default();
    let cmp_req: CompareReq = serde_json::from_value(serde_json::json!({
        "source": {
            "connId": s.id,
            "database": s.database,
            "schema": s.schema,
            "snapshot": "",
        },
        "target": { "connId": t.id, "database": t.database, "schema": t.schema },
        "kinds": ["table", "view", "materializedView", "function", "procedure", "trigger", "event", "sequence"],
    }))
    .unwrap();
    let stored = schema_sync::compare_stored(
        &syncs,
        "sync-test-1",
        &f.pool,
        &g.ctl,
        &cmp_req,
        Channel::new(|_| Ok(())),
    )
    .await
    .unwrap();
    let cust_items = &stored
        .diffs
        .iter()
        .find(|d| d.name == "customer")
        .unwrap()
        .items;
    assert!(
        cust_items.iter().any(|i| i.id == "col:+:email"),
        "{kind:?}: {cust_items:?}"
    );
    assert!(
        cust_items.iter().any(|i| i.name == "idx_email"),
        "{kind:?}: {cust_items:?}"
    );
    assert!(
        cust_items.iter().any(|i| i.id == "col:-:legacy"),
        "{kind:?}: {cust_items:?}"
    );
    let partial = schema_sync::plan(
        &syncs,
        &stored.id,
        &[ObjectSelection {
            kind: ObjectKind::Table,
            name: "customer".into(),
            table: String::new(),
            args: String::new(),
            items: Some(vec!["col:+:email".into()]),
        }],
    )
    .unwrap();
    assert_eq!(partial.losses, 0, "{kind:?}: {:?}", partial.data_loss);
    assert!(
        !partial.script.contains("idx_email"),
        "{kind:?}:\n{}",
        partial.script
    );
    let partial_run = schema_sync::run(
        &f.pool,
        &g.ctl,
        &RunReq {
            target: target_end.clone(),
            script: partial.script.clone(),
            continue_on_error: false,
        },
        Channel::new(|_| Ok(())),
    )
    .await
    .unwrap();
    assert_eq!(partial_run.errors, 0, "{kind:?}:\n{}", partial.script);
    syncs.close(&stored.id);

    // 重新比较：email 列已同步，但 idx_email 与 legacy 列仍待同步，再同步全部剩余差异。
    let r = sync_compare(f, s, t, "").await;
    let cust_after_partial = r.diffs.iter().find(|d| d.name == "customer").unwrap();
    assert!(
        !cust_after_partial
            .items
            .iter()
            .any(|i| i.id == "col:+:email"),
        "{kind:?}: {:?}",
        cust_after_partial.items
    );
    assert!(
        cust_after_partial
            .items
            .iter()
            .any(|i| i.name == "idx_email"),
        "{kind:?}: {:?}",
        cust_after_partial.items
    );
    assert!(
        cust_after_partial
            .items
            .iter()
            .any(|i| i.id == "col:-:legacy"),
        "{kind:?}: {:?}",
        cust_after_partial.items
    );

    let steps: Vec<Step> = r.diffs.iter().flat_map(|d| d.steps.clone()).collect();
    let script = schema_sync::script(&f.pool, &target_end, &steps).unwrap();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = events.clone();
    let ch = Channel::new(move |body| {
        if let InvokeResponseBody::Json(s) = body {
            sink.lock().unwrap().push(s);
        }
        Ok(())
    });
    let req = RunReq {
        target: target_end.clone(),
        script: script.clone(),
        continue_on_error: false,
    };
    let run = schema_sync::run(&f.pool, &g.ctl, &req, ch).await.unwrap();
    assert_eq!(
        run.errors,
        0,
        "{kind:?}:\n{script}\n{:?}",
        events.lock().unwrap()
    );
    assert!(run.statements > 5, "{kind:?}");

    let again = sync_compare(f, s, t, "").await;
    assert!(
        not_same(&again).is_empty(),
        "{kind:?}:\n{script}\n{}",
        not_same(&again).join("\n\n")
    );

    // 目标原有的数据保留。
    let prefix = match kind {
        DbKind::Mysql => "sync_b.",
        DbKind::Postgres => "sync_b.",
        _ => "",
    };
    let db = if setup_db.is_empty() {
        t.database
    } else {
        setup_db
    };
    let tab = f.pool.tab_open(t.id, db).await.unwrap();
    let rows = all_rows(f, &tab, &format!("SELECT c.name, o.note FROM {prefix}orders o JOIN {prefix}customer c ON c.id = o.customer_id")).await;
    assert_eq!(rows, vec![serde_json::json!(["a", "x"])], "{kind:?}");
    f.pool.tab_close(&tab.id);

    // 以结构快照为源比较。
    let path = f
        .dir
        .join(format!("snapshot-{kind:?}.json"))
        .display()
        .to_string();
    let snap_req = SnapshotReq {
        source: data_transfer::Endpoint {
            conn_id: s.id.into(),
            database: s.database.into(),
            schema: s.schema.into(),
        },
        path: path.clone(),
    };
    let info = schema_sync::snapshot_save(&f.pool, &g.ctl, &snap_req, Channel::new(|_| Ok(())))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.tables, 3, "{kind:?}");
    assert_eq!(schema_sync::snapshot_info(&path).unwrap().kind, kind);
    let from_snap = sync_compare(f, s, t, &path).await;
    assert!(
        not_same(&from_snap).is_empty(),
        "{kind:?}: {}",
        not_same(&from_snap).join("\n\n")
    );
}

async fn ds_compare(
    f: &Fixture,
    syncs: &DataSyncs,
    id: &str,
    s: End<'_>,
    t: End<'_>,
    tables: Value,
) -> DsResult {
    let all = serde_json::json!({ "insert": true, "update": true, "delete": true });
    ds_compare_ops(f, syncs, id, s, t, tables, all).await
}

/// 只比较 ops 里勾选的差异。
async fn ds_compare_ops(
    f: &Fixture,
    syncs: &DataSyncs,
    id: &str,
    s: End<'_>,
    t: End<'_>,
    tables: Value,
    ops: Value,
) -> DsResult {
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: data_sync::CompareReq = serde_json::from_value(serde_json::json!({
        "source": { "connId": s.id, "database": s.database, "schema": s.schema },
        "target": { "connId": t.id, "database": t.database, "schema": t.schema },
        "tables": tables,
        "ops": ops,
    }))
    .unwrap();
    data_sync::compare(syncs, &f.pool, &g.ctl, id, &req, Channel::new(|_| Ok(())))
        .await
        .unwrap()
}

/// 每张表的结果：相同、新增、修改、删除、冲突。
fn ds_counts(r: &DsResult) -> Vec<(String, [u64; 5])> {
    r.tables
        .iter()
        .map(|t| {
            assert!(t.error.is_none(), "{}: {:?}", t.target, t.error);
            (
                t.target.clone(),
                [t.same, t.insert, t.update, t.delete, t.conflicts],
            )
        })
        .collect()
}

async fn ds_run(
    f: &Fixture,
    syncs: &DataSyncs,
    id: &str,
    req: Value,
) -> (data_sync::RunResult, Vec<String>) {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = events.clone();
    let ch = Channel::new(move |body| {
        if let InvokeResponseBody::Json(s) = body {
            sink.lock().unwrap().push(s);
        }
        Ok(())
    });
    let tasks = Tasks::default();
    let g = tasks.start("x").unwrap();
    let req: ExecReq = serde_json::from_value(req).unwrap();
    let r = data_sync::run(syncs, &f.pool, &g.ctl, id, &req, ch)
        .await
        .unwrap();
    let ev = events.lock().unwrap().clone();
    (r, ev)
}

/// 数据同步：唯一值在删除和新增的行之间转移、父子表、复合键、指定比较键并排除列、互换唯一值；
/// 同步后再比较只剩没有勾选的差异。big 为 true 时再用十几万行的表检查分段校验。
async fn data_sync_check(f: &Fixture, s: End<'_>, t: End<'_>, setup_db: &str, big: bool) {
    let kind = s.kind;
    let syncs = DataSyncs::new(f.dir.join(format!("data-sync-{kind:?}")));
    let (blob, ts) = match kind {
        DbKind::Mysql => ("BLOB", "DATETIME"),
        DbKind::Postgres => ("BYTEA", "TIMESTAMP"),
        _ => ("BLOB", "DATETIME"),
    };
    let bin = |hex: &str| match kind {
        DbKind::Postgres => format!("'\\x{hex}'"),
        _ => format!("X'{hex}'"),
    };
    let tables = format!(
        "CREATE TABLE parent (id INT PRIMARY KEY, code VARCHAR(20) NOT NULL, name VARCHAR(50), data {blob}, \
           amount DECIMAL(10,2), noted {ts}, CONSTRAINT uq_parent_code UNIQUE (code));\n\
         CREATE TABLE child (id INT PRIMARY KEY, parent_id INT NOT NULL, qty INT, \
           CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES parent (id));\n\
         CREATE TABLE pair_key (a INT NOT NULL, b VARCHAR(10) NOT NULL, v TEXT, PRIMARY KEY (a, b));\n\
         CREATE TABLE nokey (code VARCHAR(10) NOT NULL, v INT);\n\
         CREATE TABLE swap (id INT PRIMARY KEY, u INT NOT NULL, CONSTRAINT uq_swap_u UNIQUE (u));\n"
    );
    let source = format!(
        "{tables}\
         INSERT INTO parent VALUES (1, 'A', 'a', {}, 1.50, '2024-01-02 03:04:05'), (2, 'B', 'b', NULL, NULL, NULL), \
           (3, 'C', '中文', {}, 2.00, NULL), (5, 'E', 'new', NULL, NULL, NULL);\n\
         INSERT INTO child VALUES (10, 1, 5), (11, 5, 7), (12, 3, 1);\n\
         INSERT INTO pair_key VALUES (1, 'x', 'v1'), (1, 'y', NULL), (2, 'x', 'v3');\n\
         INSERT INTO nokey VALUES ('a', 1), ('b', 2);\n\
         INSERT INTO swap VALUES (1, 10), (2, 20);\n",
        bin("00ff"),
        bin("01"),
    );
    let target = format!(
        "{tables}\
         INSERT INTO parent VALUES (1, 'A', 'a', {}, 1.50, '2024-01-02 03:04:05'), (2, 'B', 'old', {}, NULL, NULL), \
           (3, 'D', 'c', {}, 2.00, NULL), (4, 'E', 'gone', NULL, NULL, NULL), (6, 'C', 'gone too', NULL, NULL, NULL);\n\
         INSERT INTO child VALUES (10, 1, 6), (13, 4, 1), (14, 6, 2);\n\
         INSERT INTO pair_key VALUES (1, 'x', 'v1'), (1, 'y', 'was'), (3, 'z', 'gone');\n\
         INSERT INTO nokey VALUES ('a', 9), ('c', 3);\n\
         INSERT INTO swap VALUES (1, 20), (2, 10);\n",
        bin("00ff"),
        bin("02"),
        bin("01"),
    );
    const N: u32 = 120_000;
    let big_sql = |extra: &str| match kind {
        DbKind::Mysql => format!(
            "CREATE TABLE big (id INT PRIMARY KEY, v VARCHAR(20) NOT NULL);\n\
             SET SESSION cte_max_recursion_depth = 1000000;\n\
             INSERT INTO big SELECT n, CONCAT('v', n) FROM (WITH RECURSIVE seq (n) AS \
               (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < {N}) SELECT n FROM seq) s;\n\
             {extra}ANALYZE TABLE big;\n"
        ),
        _ => format!(
            "CREATE TABLE big (id INT PRIMARY KEY, v VARCHAR(20) NOT NULL);\n\
             INSERT INTO big SELECT n, 'v' || n FROM generate_series(1, {N}) n;\n\
             {extra}ANALYZE big;\n"
        ),
    };
    let (src_db, dst_db) = match kind {
        DbKind::Mysql => (
            "DROP DATABASE IF EXISTS ds_a; CREATE DATABASE ds_a; USE ds_a;\n",
            "DROP DATABASE IF EXISTS ds_b; CREATE DATABASE ds_b; USE ds_b;\n",
        ),
        DbKind::Postgres => (
            "DROP SCHEMA IF EXISTS ds_a CASCADE; CREATE SCHEMA ds_a; SET search_path TO ds_a;\n",
            "DROP SCHEMA IF EXISTS ds_b CASCADE; CREATE SCHEMA ds_b; SET search_path TO ds_b;\n",
        ),
        _ => ("", ""),
    };
    let mut scripts = [format!("{src_db}{source}"), format!("{dst_db}{target}")];
    if big {
        scripts[0] += &big_sql("INSERT INTO big VALUES (150000, 'src');\n");
        scripts[1] += &big_sql(
            "UPDATE big SET v = 'changed' WHERE id = 55555;\nDELETE FROM big WHERE id = 77777;\nINSERT INTO big VALUES (200000, 'extra');\n",
        );
    }
    for (e, script) in [(s, &scripts[0]), (t, &scripts[1])] {
        f.pool.open(e.id, None).await.unwrap();
        let db = if setup_db.is_empty() {
            e.database
        } else {
            setup_db
        };
        let tab = f.pool.tab_open(e.id, db).await.unwrap();
        let ev = f.run(&tab.id, script, 100).await;
        assert!(of_type(&ev, "error").is_empty(), "{kind:?}: {ev:?}");
        f.pool.tab_close(&tab.id);
    }

    // 没有主键和唯一键又没指定比较键的表比较失败，其他表不受影响。
    let r = ds_compare(f, &syncs, "nokey", s, t, serde_json::json!([{ "source": "nokey", "target": "nokey" }, { "source": "swap", "target": "swap" }])).await;
    assert_eq!(
        r.tables[0].error.as_ref().map(|e| e.code),
        Some(rain_data::error::DATA_SYNC_NO_KEY.0),
        "{kind:?}"
    );
    assert_eq!(r.tables[1].update, 2, "{kind:?}");
    syncs.close("nokey");

    let pairs = serde_json::json!([
        { "source": "child", "target": "child" },
        { "source": "parent", "target": "parent" },
        { "source": "pair_key", "target": "pair_key" },
        { "source": "nokey", "target": "nokey", "key": ["code"], "exclude": ["v"] },
        { "source": "swap", "target": "swap" },
    ]);
    let r = ds_compare(f, &syncs, "first", s, t, pairs.clone()).await;
    let counts =
        |name: &str, r: &DsResult| ds_counts(r).into_iter().find(|(n, _)| n == name).unwrap().1;
    assert_eq!(counts("parent", &r), [1, 1, 2, 2, 0], "{kind:?}");
    assert_eq!(counts("child", &r), [0, 2, 1, 2, 0], "{kind:?}");
    assert_eq!(counts("pair_key", &r), [1, 1, 1, 1, 0], "{kind:?}");
    assert_eq!(counts("nokey", &r), [1, 1, 0, 1, 0], "{kind:?}");
    assert_eq!(counts("swap", &r), [0, 0, 2, 0, 2], "{kind:?}");
    assert_eq!(
        r.tables[1].columns,
        ["id", "code", "name", "data", "amount", "noted"],
        "{kind:?}"
    );

    // 明细：修改的行标出变化的列，互换唯一值的行标为冲突。
    let page = data_sync::rows(&syncs, "first", 1, DsOp::Update, 0, 10).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.rows[0].changed, [2, 3], "{kind:?}: {:?}", page.rows[0]);
    assert_eq!(page.rows[1].changed, [1, 2], "{kind:?}: {:?}", page.rows[1]);
    assert!(
        matches!(&page.rows[0].target[3], Cell::Bin { .. } | Cell::Text(_)),
        "{kind:?}"
    );
    let swaps = data_sync::rows(&syncs, "first", 4, DsOp::Update, 0, 10).unwrap();
    assert!(
        swaps.rows.iter().all(|r| r.conflict),
        "{kind:?}: {:?}",
        swaps.rows
    );

    // 只比较一部分差异：没勾选的种类不统计，不比较修改时两边都有的行都算相同。
    let only = |op: &str| serde_json::json!({ "insert": op == "insert", "update": op == "update", "delete": op == "delete" });
    let expect = [
        (
            "insert",
            [
                [3, 1, 0, 0, 0],
                [1, 2, 0, 0, 0],
                [2, 1, 0, 0, 0],
                [1, 1, 0, 0, 0],
                [2, 0, 0, 0, 0],
            ],
        ),
        (
            "update",
            [
                [1, 0, 2, 0, 0],
                [0, 0, 1, 0, 0],
                [1, 0, 1, 0, 0],
                [1, 0, 0, 0, 0],
                [0, 0, 2, 0, 2],
            ],
        ),
        (
            "delete",
            [
                [3, 0, 0, 2, 0],
                [1, 0, 0, 2, 0],
                [2, 0, 0, 1, 0],
                [1, 0, 0, 1, 0],
                [2, 0, 0, 0, 0],
            ],
        ),
    ];
    for (op, want) in expect {
        let r = ds_compare_ops(f, &syncs, op, s, t, pairs.clone(), only(op)).await;
        assert_eq!(
            r.ops,
            serde_json::from_value::<data_sync::CompareOps>(only(op)).unwrap(),
            "{kind:?}"
        );
        for (name, c) in ["parent", "child", "pair_key", "nokey", "swap"]
            .iter()
            .zip(want)
        {
            assert_eq!(counts(name, &r), c, "{kind:?} {op} {name}");
        }
        syncs.close(op);
    }
    // 只比较新增或删除时，明细里仍是整行的值。
    let r = ds_compare_ops(f, &syncs, "partial", s, t, pairs.clone(), only("insert")).await;
    let ins = data_sync::rows(&syncs, "partial", 1, DsOp::Insert, 0, 10).unwrap();
    assert_eq!(
        ins.rows[0].source.len(),
        r.tables[1].columns.len(),
        "{kind:?}"
    );
    let r = ds_compare_ops(f, &syncs, "partial", s, t, pairs.clone(), only("delete")).await;
    let del = data_sync::rows(&syncs, "partial", 1, DsOp::Delete, 0, 10).unwrap();
    assert_eq!(
        del.rows[0].target.len(),
        r.tables[1].columns.len(),
        "{kind:?}"
    );
    syncs.close("partial");

    // 只执行互换唯一值的修改：违反唯一约束，在事务里整体回滚。
    let swap_only = serde_json::json!({ "tables": [{ "index": 4, "update": true }] });
    let (res, ev) = ds_run(f, &syncs, "first", swap_only).await;
    assert!(
        res.errors >= 1 && res.rolled_back && res.update == 0,
        "{kind:?}: {res:?} {ev:?}"
    );

    // 挑选模式：只执行列出的行，列表为空时这一类都不执行。
    let picked = serde_json::json!({ "tables": [{
        "index": 0, "insert": true, "update": true,
        "pickInsert": true, "skipInsert": [1], "pickUpdate": true,
    }] });
    let script =
        data_sync::script(&syncs, "first", &serde_json::from_value(picked).unwrap()).unwrap();
    let stmts = |op: &str| script.sql.lines().filter(|l| l.starts_with(op)).count();
    assert_eq!(
        (stmts("INSERT"), stmts("UPDATE")),
        (1, 0),
        "{kind:?}:\n{}",
        script.sql
    );
    assert!(
        script.sql.contains("(12, 3, 1)") && !script.sql.contains("(11, 5, 7)"),
        "{kind:?}:\n{}",
        script.sql
    );

    // 互换的修改不执行，pair_key 的那一行删除不执行。
    let all = |i: usize| serde_json::json!({ "index": i, "insert": true, "update": true, "delete": true });
    let mut tables: Vec<Value> = (0..4).map(all).collect();
    tables[2]["skipDelete"] = serde_json::json!([0]);
    tables.push(serde_json::json!({ "index": 4, "insert": true, "delete": true }));
    let req = serde_json::json!({ "tables": tables, "options": { "transaction": true } });
    let script = data_sync::script(
        &syncs,
        "first",
        &serde_json::from_value(req.clone()).unwrap(),
    )
    .unwrap();
    let line = |op: &str, table: &str| {
        script
            .sql
            .lines()
            .position(|l| l.starts_with(op) && l.contains(&kind.quote_ident(table)))
            .unwrap_or_else(|| panic!("{kind:?} {op} {table}:\n{}", script.sql))
    };
    assert!(
        line("DELETE", "child") < line("DELETE", "parent"),
        "{kind:?}:\n{}",
        script.sql
    );
    assert!(
        line("DELETE", "parent") < line("UPDATE", "parent"),
        "{kind:?}:\n{}",
        script.sql
    );
    assert!(
        line("INSERT", "parent") < line("INSERT", "child"),
        "{kind:?}:\n{}",
        script.sql
    );
    assert!(!script.truncated);
    let path = f.dir.join(format!("data-sync-{kind:?}.sql"));
    data_sync::script_save(
        &syncs,
        "first",
        &serde_json::from_value(req.clone()).unwrap(),
        &path,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().lines().count(),
        script.sql.lines().count()
    );

    let (res, ev) = ds_run(f, &syncs, "first", req).await;
    assert_eq!(res.errors, 0, "{kind:?}:\n{}\n{ev:?}", script.sql);
    assert_eq!(
        (res.insert, res.update, res.delete),
        (5, 4, 5),
        "{kind:?}: {ev:?}"
    );
    assert!(!res.rolled_back);

    let again = ds_compare(f, &syncs, "again", s, t, pairs).await;
    for (name, c) in ds_counts(&again) {
        let expect = match name.as_str() {
            "parent" => [4, 0, 0, 0, 0],
            "child" => [3, 0, 0, 0, 0],
            "pair_key" => [3, 0, 0, 1, 0],
            "nokey" => [2, 0, 0, 0, 0],
            _ => [0, 0, 2, 0, 2],
        };
        assert_eq!(c, expect, "{kind:?} {name}:\n{}", script.sql);
    }
    // 排除的列保持目标原来的值。
    let db = if setup_db.is_empty() {
        t.database
    } else {
        setup_db
    };
    let prefix = if kind == DbKind::Sqlite { "" } else { "ds_b." };
    let tab = f.pool.tab_open(t.id, db).await.unwrap();
    let rows = all_rows(
        f,
        &tab,
        &format!("SELECT code, v FROM {prefix}nokey ORDER BY code"),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            serde_json::json!(["a", "9"]),
            serde_json::json!(["b", null])
        ],
        "{kind:?}"
    );
    f.pool.tab_close(&tab.id);
    assert!(data_sync::rows(&syncs, "first", 0, DsOp::Insert, 0, 10).is_ok());
    syncs.close("first");
    assert!(data_sync::rows(&syncs, "first", 0, DsOp::Insert, 0, 10).is_err());

    if big {
        let r = ds_compare(
            f,
            &syncs,
            "big",
            s,
            t,
            serde_json::json!([{ "source": "big", "target": "big" }]),
        )
        .await;
        let b = &r.tables[0];
        assert!(b.error.is_none(), "{kind:?}: {:?}", b.error);
        assert_eq!(
            (b.same, b.insert, b.update, b.delete),
            (u64::from(N) - 2, 2, 1, 1),
            "{kind:?}"
        );
        // 分段校验时总行数是数出来的准确值。
        assert_eq!(b.total, Some(u64::from(N) + 1), "{kind:?}");
        // 不比较修改时只校验比较键，改了值的那一段也算相同。
        let big_pair = serde_json::json!([{ "source": "big", "target": "big" }]);
        for (op, want) in [
            ("insert", (u64::from(N) - 1, 2, 0, 0)),
            ("delete", (u64::from(N) - 1, 0, 0, 1)),
        ] {
            let ops = serde_json::json!({ "insert": op == "insert", "update": false, "delete": op == "delete" });
            let r = ds_compare_ops(f, &syncs, "big-part", s, t, big_pair.clone(), ops).await;
            let p = &r.tables[0];
            assert!(p.error.is_none(), "{kind:?}: {:?}", p.error);
            assert_eq!(
                (p.same, p.insert, p.update, p.delete),
                want,
                "{kind:?} {op}"
            );
        }
        syncs.close("big-part");
        let (res, ev) = ds_run(f, &syncs, "big", serde_json::json!({ "tables": [all(0)] })).await;
        assert_eq!(
            (res.errors, res.insert, res.update, res.delete),
            (0, 2, 1, 1),
            "{kind:?}: {ev:?}"
        );
        let again = ds_compare(
            f,
            &syncs,
            "big2",
            s,
            t,
            serde_json::json!([{ "source": "big", "target": "big" }]),
        )
        .await;
        let b = &again.tables[0];
        assert_eq!(
            (b.same, b.insert, b.update, b.delete),
            (u64::from(N) + 1, 0, 0, 0),
            "{kind:?}"
        );
    }
}

fn conn_file(f: &Fixture) {
    let mut c = server(DbKind::Mysql, 3307, "root", "secret");
    c.name = "exported".into();
    c.ssh_id = f.ssh(
        SshHost {
            host: "bastion".into(),
            user: "ops".into(),
            auth: SshAuth::Password,
            password: "sshpw".into(),
            ..Default::default()
        },
        vec![],
    );
    let id = f.save(c);
    let conns = f.conns.export(std::slice::from_ref(&id)).unwrap();
    let ssh = f.conns.export_ssh(&conns, false).unwrap();
    let data = connfile::export(conns, ssh, None, "pw").unwrap();
    let parsed = connfile::import(&data, "pw").unwrap();

    // 导入到另一台电脑：SSH 配置和密码一起带过去。
    let other = Fixture::new();
    let r = other
        .conns
        .import_with_ssh(parsed.connections.clone(), parsed.ssh.clone())
        .unwrap();
    assert_eq!((r.imported, r.failed.len()), (1, 0));
    let new = &other.conns.list().unwrap()[0];
    assert_eq!(new.conn.name, "exported");
    let (conn, opts) = other.conns.connect_options(&new.conn.id, None).unwrap();
    assert_eq!(opts.password, "secret");
    assert_eq!(
        other
            .conns
            .ssh()
            .resolve(&conn.ssh_id)
            .unwrap()
            .server
            .password,
        "sshpw"
    );

    // 导入到同一台电脑：复用已有的 SSH 配置。
    let before = f.conns.list().unwrap().len();
    f.conns
        .import_with_ssh(parsed.connections, parsed.ssh)
        .unwrap();
    let list = f.conns.list().unwrap();
    assert_eq!(list.len(), before + 1);
    let new = list.last().unwrap();
    assert_eq!(new.conn.ssh_id, f.conns.get(&id).unwrap().conn.ssh_id);
    f.conns.delete(&new.conn.id).unwrap();
}

/// 批量执行大量写入语句：合并发送、出错时继续、关掉自动提交的各种组合，出错的语句都要定位准确。
async fn bulk_run(f: &Fixture, id: &str, database: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let ev = f
        .run(
            &tab.id,
            "DROP TABLE IF EXISTS bulk_t; CREATE TABLE bulk_t (id INT PRIMARY KEY, v INT)",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    // 1200 条跨过几批；100、300、1100 主键重复，250 有语法错误（同一批里排在主键重复后面），
    // 5 的末尾是单行注释。
    let mut script = String::new();
    for i in 0..1200 {
        let line = match i {
            100 | 300 | 1100 => "INSERT INTO bulk_t VALUES (0, 0);\n".to_string(),
            250 => "INSERT INTO bulk_t VALUES (250 250);\n".to_string(),
            5 => "INSERT INTO bulk_t VALUES (5, 5) -- 注释\n;\n".to_string(),
            _ => format!("INSERT INTO bulk_t VALUES ({i}, {i});\n"),
        };
        script.push_str(&line);
    }
    let count = |ev: Vec<Value>| -> u64 {
        let v = &of_type(&ev, "rows")[0]["rows"][0][0];
        v.as_u64()
            .unwrap_or_else(|| v.as_str().unwrap().parse().unwrap())
    };
    let opts = |continue_on_error, batch, no_autocommit| BulkOpts {
        continue_on_error,
        batch,
        no_autocommit,
    };
    let cases = [
        // (选项, 出错的语句, 执行到第几条, 剩下的行数, 提交, 回滚)
        (
            opts(true, true, true),
            vec![100, 250, 300, 1100],
            1200,
            1196,
            true,
            false,
        ),
        (
            opts(true, true, false),
            vec![100, 250, 300, 1100],
            1200,
            1196,
            false,
            false,
        ),
        (
            opts(true, false, true),
            vec![100, 250, 300, 1100],
            1200,
            1196,
            true,
            false,
        ),
        (opts(false, true, false), vec![100], 101, 100, false, false),
        (opts(false, true, true), vec![100], 101, 0, false, true),
    ];
    for (opts, errors, statements, rows, committed, rolled_back) in cases {
        let ev = f.run(&tab.id, "DELETE FROM bulk_t", 10).await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        let ev = f.run_bulk(&tab.id, &script, false, opts).await;
        let failed: Vec<u64> = of_type(&ev, "stmtError")
            .iter()
            .map(|e| e["index"].as_u64().unwrap())
            .collect();
        assert_eq!(failed, errors, "{opts:?} {ev:?}");
        for e in of_type(&ev, "stmtError") {
            if let Some(p) = e["error"]["position"].as_u64() {
                assert!(
                    e["start"].as_u64().unwrap() <= p && p <= e["end"].as_u64().unwrap(),
                    "{e}"
                );
            }
        }
        let summary = of_type(&ev, "summary")[0];
        assert_eq!(summary["statements"], statements, "{opts:?} {summary}");
        assert_eq!(summary["errors"], errors.len(), "{opts:?} {summary}");
        assert_eq!(summary["committed"], committed, "{opts:?} {summary}");
        assert_eq!(summary["rolledBack"], rolled_back, "{opts:?} {summary}");
        if !rolled_back {
            assert_eq!(summary["affected"], rows, "{opts:?} {summary}");
        }
        assert!(of_type(&ev, "stmt").is_empty() && of_type(&ev, "rows").is_empty());
        assert_eq!(ev.last().unwrap()["inTx"], false, "{opts:?}");
        let n = count(f.run(&tab.id, "SELECT COUNT(*) FROM bulk_t", 10).await);
        assert_eq!(n, rows, "{opts:?}");
    }
    // 手动提交模式下执行完不提交，留给用户回滚。
    f.run(&tab.id, "DELETE FROM bulk_t", 10).await;
    let ev = f
        .run_bulk(&tab.id, &script, true, opts(true, true, true))
        .await;
    assert_eq!(of_type(&ev, "summary")[0]["committed"], false, "{ev:?}");
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    f.queries
        .end_tx(&f.pool.tab(&tab.id).unwrap(), false)
        .await
        .unwrap();
    assert_eq!(
        count(f.run(&tab.id, "SELECT COUNT(*) FROM bulk_t", 10).await),
        0
    );

    // 脚本结束了批量执行开启的事务，又显式开启一个；后者必须留给用户。
    let ev = f
        .run_bulk(
            &tab.id,
            "INSERT INTO bulk_t VALUES (1,1); COMMIT; BEGIN; INSERT INTO bulk_t VALUES (2,2)",
            false,
            opts(true, true, true),
        )
        .await;
    assert_eq!(of_type(&ev, "summary")[0]["committed"], false, "{ev:?}");
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    f.queries.end_tx(&tab, false).await.unwrap();
    assert_eq!(
        count(f.run(&tab.id, "SELECT COUNT(*) FROM bulk_t", 10).await),
        1
    );

    // 查询夹在写入语句中间时也能正常执行，包括 PostgreSQL 的保存点模式。
    let ev = f
        .run_bulk(
            &tab.id,
            "INSERT INTO bulk_t VALUES (2,2); SELECT * FROM bulk_t; DELETE FROM bulk_t",
            false,
            opts(false, true, true),
        )
        .await;
    assert_eq!(of_type(&ev, "summary")[0]["committed"], true, "{ev:?}");
    assert_eq!(
        count(f.run(&tab.id, "SELECT COUNT(*) FROM bulk_t", 10).await),
        0
    );

    if tab.kind == DbKind::Sqlite {
        // 冲突策略撤销了整个事务，后续语句不能落在自动提交模式里。
        let ev = f.run_bulk(
            &tab.id,
            "INSERT INTO bulk_t VALUES (1,1); INSERT OR ROLLBACK INTO bulk_t VALUES (1,2); INSERT INTO bulk_t VALUES (3,3)",
            false,
            opts(true, true, true),
        ).await;
        let summary = of_type(&ev, "summary")[0];
        assert_eq!(summary["statements"], 2, "{ev:?}");
        assert_eq!(summary["rolledBack"], true, "{ev:?}");
        assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
        assert_eq!(
            count(f.run(&tab.id, "SELECT COUNT(*) FROM bulk_t", 10).await),
            0
        );

        // 延迟外键到提交时才报错，必须保留此前的逐条错误和仍未提交的事务。
        let ev = f.run(
            &tab.id,
            "PRAGMA foreign_keys = ON; CREATE TABLE bulk_child (id INT REFERENCES bulk_t(id) DEFERRABLE INITIALLY DEFERRED)",
            10,
        ).await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        let ev = f.run_bulk(
            &tab.id,
            "INSERT INTO bulk_t VALUES (1,1); INSERT INTO bulk_t VALUES (1,2); INSERT INTO bulk_child VALUES (2)",
            false,
            opts(true, true, true),
        ).await;
        assert_eq!(of_type(&ev, "stmtError").len(), 1, "{ev:?}");
        assert_eq!(of_type(&ev, "error").len(), 1, "{ev:?}");
        assert_eq!(of_type(&ev, "summary")[0]["committed"], false, "{ev:?}");
        assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
        f.queries.end_tx(&tab, false).await.unwrap();
        f.run(&tab.id, "DROP TABLE bulk_child", 10).await;
    }
    f.run(&tab.id, "DROP TABLE bulk_t", 10).await;
    f.pool.close(id);
}

/// 停止执行：长时间运行的语句被中断，会话之后还能用。
async fn cancel_long_query(f: &Fixture, id: &str, database: &str, sleep_sql: &str) {
    f.pool.open(id, None).await.unwrap();
    let tab = f.pool.tab_open(id, database).await.unwrap();
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = events.clone();
    let ch = Channel::new(move |body| {
        if let InvokeResponseBody::Json(s) = body {
            sink.lock().unwrap().push(serde_json::from_str(&s).unwrap());
        }
        Ok(())
    });
    let begin = std::time::Instant::now();
    f.queries
        .run(tab.clone(), sleep_sql.into(), 0, false, None, 100, ch)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    f.queries.cancel(&tab).await;
    let ev = wait_finished(&events).await;
    assert!(begin.elapsed() < Duration::from_secs(10), "没有中断");
    assert_eq!(ev.last().unwrap()["cancelled"], true);
    let ev = f.run(&tab.id, "SELECT 42", 100).await;
    assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], "42");
    f.pool.close(id);
}

/// 连接参数：时区、字符集和初始化 SQL 在每个会话上生效；初始化语句出错时报专门的错误。
async fn session_params(
    f: &Fixture,
    mut conn: Connection,
    database: &str,
    checks: &[(&str, &str)],
) {
    let id = f.save(conn.clone());
    f.pool.open(&id, None).await.unwrap();
    let tab = f.pool.tab_open(&id, database).await.unwrap();
    for (sql, want) in checks {
        assert_eq!(query_one(f, &tab, sql, 0).await, *want, "{sql}");
    }
    f.pool.close(&id);
    conn.name = "params-bad".into();
    conn.init_sql.push_str(";\nSELECT * FROM no_such_table");
    let bad = f.save(conn);
    let err = f.pool.open(&bad, None).await.unwrap_err();
    assert_eq!(err.code, 300003, "{err:?}");
    assert!(err.msg.text().contains("no_such_table"), "{err:?}");
}

/// 保活：服务器 2 秒断开空闲连接，开了保活的会话空闲 4 秒后仍然可用，没开的被断开。
async fn keepalive(f: &Fixture, mut conn: Connection, database: &str) {
    conn.init_sql = "SET SESSION wait_timeout = 2".into();
    for secs in [1, 0] {
        conn.name = format!("keepalive-{secs}");
        conn.keepalive = secs;
        let id = f.save(conn.clone());
        f.pool.open(&id, None).await.unwrap();
        let tab = f.pool.tab_open(&id, database).await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let ev = f.run(&tab.id, "SELECT 1", 10).await;
        assert_eq!(
            of_type(&ev, "error").is_empty(),
            secs > 0,
            "keepalive={secs}: {ev:?}"
        );
        if secs == 0 {
            reconnect_idle(f, &tab).await;
        }
        f.pool.close(&id);
    }
}

/// 空闲的会话被断开后，读取表数据时重连再试；空闲较久的会话执行语句前先确认连接还在；
/// 有没提交的事务时不重连。
async fn reconnect_idle(f: &Fixture, tab: &Tab) {
    let wait = || tokio::time::sleep(Duration::from_secs(4));
    let req = PageReq {
        database: "information_schema".into(),
        schema: String::new(),
        table: "SCHEMATA".into(),
        page: 0,
        page_size: 1,
        sort: vec![],
        filter: String::new(),
    };
    f.queries.page(tab, &req).await.unwrap();
    wait().await;
    assert_eq!(f.queries.page(tab, &req).await.unwrap().rows.len(), 1);
    wait().await;
    assert!(f.queries.count(tab, &req).await.unwrap().count > 0);
    wait().await;
    let long_ago = Instant::now() - Duration::from_secs(60);
    tab.state.lock().await.used = long_ago;
    let ev = f.run(&tab.id, "SELECT 1", 10).await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");

    let ev = f.run(&tab.id, "BEGIN", 10).await;
    assert_eq!(ev.last().unwrap()["inTx"], true, "{ev:?}");
    wait().await;
    tab.state.lock().await.used = long_ago;
    let ev = f.run(&tab.id, "SELECT 1", 10).await;
    assert!(!of_type(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(ev.last().unwrap()["inTx"], false, "{ev:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_end_to_end() {
    let f = Fixture::new();
    std::fs::create_dir_all(&f.dir).unwrap();
    let file = f.dir.join("app.db");
    rusqlite::Connection::open(&file).unwrap();
    let conn = Connection {
        kind: DbKind::Sqlite,
        file: file.display().to_string(),
        ..Default::default()
    };
    let id = f.save(conn.clone());
    exercise(&f, &id, DbKind::Sqlite, "main", "").await;
    lint(&f, &id, DbKind::Sqlite, "main", "").await;
    manual_tx(&f, &id, "main").await;
    repeated_tables(&f, &id, "main").await;
    sqlite_rebuild(&f, &id).await;
    bulk_run(&f, &id, "main").await;
    export_data(&f, &id, DbKind::Sqlite, "main", "").await;
    binary_cell(&f, &id, "main", "").await;
    type_coverage(&f, &id, DbKind::Sqlite, "main", "").await;
    objects_and_ddl(&f, &id, DbKind::Sqlite, "main", "").await;
    table_design(&f, &id, DbKind::Sqlite, "main", "").await;
    editors(&f, &id, DbKind::Sqlite, "main", "").await;
    let restore = f.dir.join("restore.db");
    rusqlite::Connection::open(&restore).unwrap();
    let rid = f.save(Connection {
        kind: DbKind::Sqlite,
        file: restore.display().to_string(),
        ..Default::default()
    });
    migration(&f, &id, DbKind::Sqlite, "main", "", (&rid, "main")).await;
    let xfer = f.dir.join("xfer.db");
    rusqlite::Connection::open(&xfer).unwrap();
    let xid = f.save(Connection {
        kind: DbKind::Sqlite,
        file: xfer.display().to_string(),
        ..Default::default()
    });
    let src = End {
        id: &id,
        kind: DbKind::Sqlite,
        database: "main",
        schema: "",
    };
    let dst = End {
        id: &xid,
        kind: DbKind::Sqlite,
        database: "main",
        schema: "",
    };
    transfer_matrix(&f, &[src], &[dst]).await;
    transfer_existing_and_file(&f, src, dst, DbKind::Sqlite, dst).await;
    let sync_file = |name: &str| {
        let file = f.dir.join(name);
        rusqlite::Connection::open(&file).unwrap();
        f.save(Connection {
            kind: DbKind::Sqlite,
            file: file.display().to_string(),
            ..Default::default()
        })
    };
    let (sa, sb) = (sync_file("sync-a.db"), sync_file("sync-b.db"));
    schema_sync_check(
        &f,
        End {
            id: &sa,
            kind: DbKind::Sqlite,
            database: "main",
            schema: "",
        },
        End {
            id: &sb,
            kind: DbKind::Sqlite,
            database: "main",
            schema: "",
        },
        "",
    )
    .await;
    let (da, db) = (sync_file("ds-a.db"), sync_file("ds-b.db"));
    data_sync_check(
        &f,
        End {
            id: &da,
            kind: DbKind::Sqlite,
            database: "main",
            schema: "",
        },
        End {
            id: &db,
            kind: DbKind::Sqlite,
            database: "main",
            schema: "",
        },
        "",
        false,
    )
    .await;
    conn_file(&f);
    session_params(
        &f,
        Connection {
            init_sql: "CREATE TEMP TABLE rd_init(v INTEGER);\nINSERT INTO rd_init VALUES (42)"
                .into(),
            ..conn.clone()
        },
        "main",
        &[("SELECT v FROM rd_init", "42")],
    )
    .await;
    read_only(&f, conn, "main", "").await;
}

fn compose(args: &[&str]) -> Command {
    compose_in(&[], args)
}

/// project 是项目名、profile 等放在子命令前面的参数。
fn compose_in(project: &[&str], args: &[&str]) -> Command {
    let mut c = Command::new("docker");
    c.args(["compose", "-f", COMPOSE]).args(project).args(args);
    c
}

/// 搜索引擎的容器用单独的项目名，和 servers 同时运行时互不删除对方的容器。
const SEARCH_PROJECT: &[&str] = &["-p", "rain-data-it-search", "--profile", "search"];

fn docker_available() -> bool {
    let ok = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    std::env::var_os("RAIN_DATA_SKIP_DOCKER").is_none()
        && ok(&["info"])
        && ok(&["compose", "version"])
}

/// 离开作用域时（包括测试失败）删除容器。
struct Containers {
    project: &'static [&'static str],
}

impl Containers {
    fn up() -> Containers {
        Self::start(&[], &[])
    }

    /// services 为空时启动默认的全部服务。
    fn start(project: &'static [&'static str], services: &[&str]) -> Containers {
        let mut args = vec!["up", "-d", "--wait"];
        args.extend_from_slice(services);
        let out = compose_in(project, &args)
            .output()
            .expect("无法运行 docker compose");
        let c = Containers { project };
        assert!(
            out.status.success(),
            "docker compose up 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        c
    }

    fn compose(&self, args: &[&str]) -> Command {
        compose_in(self.project, args)
    }

    fn port(&self, service: &str, port: &str) -> u16 {
        let out = self.compose(&["port", service, port]).output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        s.rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("查询 {service} 的端口失败：{s:?}"))
    }
}

impl Drop for Containers {
    fn drop(&mut self) {
        let _ = self.compose(&["down", "--timeout", "1"]).output();
    }
}

fn server(kind: DbKind, port: u16, user: &str, password: &str) -> Connection {
    Connection {
        kind,
        host: "127.0.0.1".into(),
        port,
        user: user.into(),
        password: password.into(),
        save_password: true,
        database: "shop".into(),
        ..Default::default()
    }
}

/// 默认线程栈放不下这个测试的异步状态（MySQL、PostgreSQL 和 Redis 的流程叠在一起）。
#[test]
fn servers() {
    if !docker_available() {
        eprintln!("没有 docker，跳过 MySQL / PostgreSQL / Redis 测试");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("servers".into())
        .stack_size(8 << 20)
        .spawn(move || rt.block_on(servers_body()))
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

async fn servers_body() {
    let c = Containers::up();
    let f = Fixture::new();

    let my = f.save(server(
        DbKind::Mysql,
        c.port("mysql", "3306"),
        "root",
        "rootpw",
    ));
    exercise(&f, &my, DbKind::Mysql, "shop", "").await;
    lint(&f, &my, DbKind::Mysql, "shop", "").await;
    manual_tx(&f, &my, "shop").await;
    repeated_tables(&f, &my, "shop").await;
    mysql_implicit_commit(&f, &my).await;
    mysql_bit(&f, &my).await;
    bulk_run(&f, &my, "shop").await;
    users(&f, &my, DbKind::Mysql, c.port("mysql", "3306"), "shop", "").await;
    export_data(&f, &my, DbKind::Mysql, "shop", "").await;
    binary_cell(&f, &my, "shop", "").await;
    type_coverage(&f, &my, DbKind::Mysql, "shop", "").await;
    objects_and_ddl(&f, &my, DbKind::Mysql, "shop", "").await;
    table_design(&f, &my, DbKind::Mysql, "shop", "").await;
    editors(&f, &my, DbKind::Mysql, "shop", "").await;
    read_only(
        &f,
        server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw"),
        "shop",
        "",
    )
    .await;
    cancel_long_query(&f, &my, "shop", "SELECT SLEEP(30)").await;
    let my_conn = || server(DbKind::Mysql, c.port("mysql", "3306"), "root", "rootpw");
    session_params(
        &f,
        Connection {
            name: "params-my".into(),
            charset: "gbk".into(),
            time_zone: "+08:00".into(),
            init_sql: "SET @rd_init = 42".into(),
            ..my_conn()
        },
        "shop",
        &[
            ("SELECT @@time_zone", "+08:00"),
            ("SELECT @rd_init", "42"),
            ("SELECT @@character_set_client", "gbk"),
            ("SELECT '中文'", "中文"),
            ("SELECT HEX(CONVERT('中文' USING utf8mb4))", "E4B8ADE69687"),
        ],
    )
    .await;
    keepalive(&f, my_conn(), "shop").await;
    // USE 之后标签所在的数据库跟着变。
    f.pool.open(&my, None).await.unwrap();
    let tab = f.pool.tab_open(&my, "shop").await.unwrap();
    let ev = f.run(&tab.id, "USE mysql", 100).await;
    assert_eq!(ev.last().unwrap()["database"], "mysql");
    // 再切换时回报的也是新的库，不是第一次读取时所在的库。
    f.pool.tab_use(&tab.id, "shop").await.unwrap();
    let ev = f.run(&tab.id, "SELECT 1", 100).await;
    assert_eq!(ev.last().unwrap()["database"], "shop");
    let ev = f.run(&tab.id, "USE mysql", 100).await;
    assert_eq!(ev.last().unwrap()["database"], "mysql");
    let ev = f
        .run(
            &tab.id,
            "DROP DATABASE IF EXISTS shop_restore; CREATE DATABASE shop_restore",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    f.pool.close(&my);
    migration(&f, &my, DbKind::Mysql, "shop", "", (&my, "shop_restore")).await;

    let pg = f.save(server(
        DbKind::Postgres,
        c.port("postgres", "5432"),
        "postgres",
        "pgpw",
    ));
    exercise(&f, &pg, DbKind::Postgres, "shop", "public").await;
    lint(&f, &pg, DbKind::Postgres, "shop", "public").await;
    manual_tx(&f, &pg, "shop").await;
    repeated_tables(&f, &pg, "shop").await;
    postgres_tx_failed(&f, &pg).await;
    postgres_transfer_schema(&f, &pg).await;
    bulk_run(&f, &pg, "shop").await;
    meta_sessions(&f, &pg, "shop", "public").await;
    users(
        &f,
        &pg,
        DbKind::Postgres,
        c.port("postgres", "5432"),
        "shop",
        "public",
    )
    .await;
    export_data(&f, &pg, DbKind::Postgres, "shop", "public").await;
    binary_cell(&f, &pg, "shop", "public").await;
    type_coverage(&f, &pg, DbKind::Postgres, "shop", "public").await;
    objects_and_ddl(&f, &pg, DbKind::Postgres, "shop", "public").await;
    table_design(&f, &pg, DbKind::Postgres, "shop", "public").await;
    editors(&f, &pg, DbKind::Postgres, "shop", "public").await;
    read_only(
        &f,
        server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        ),
        "shop",
        "public",
    )
    .await;
    // 绕过语句检查时，数据库本身也拒绝写入。
    let mut ro = server(
        DbKind::Postgres,
        c.port("postgres", "5432"),
        "postgres",
        "pgpw",
    );
    ro.read_only = true;
    let ro = f.save(ro);
    f.pool.open(&ro, None).await.unwrap();
    let tab = f.pool.tab_open(&ro, "shop").await.unwrap();
    let ev = f
        .run(
            &tab.id,
            "WITH d AS (DELETE FROM item RETURNING id) SELECT * FROM d",
            100,
        )
        .await;
    let err = &of_type(&ev, "error")[0]["error"];
    assert!(
        err["params"]["cause"]
            .as_str()
            .unwrap()
            .contains("read-only"),
        "{ev:?}"
    );
    f.pool.close(&ro);
    cancel_long_query(&f, &pg, "shop", "SELECT pg_sleep(30)").await;
    session_params(
        &f,
        Connection {
            name: "params-pg".into(),
            time_zone: "Asia/Shanghai".into(),
            init_sql: "SET application_name = 'rd_init'".into(),
            ..server(
                DbKind::Postgres,
                c.port("postgres", "5432"),
                "postgres",
                "pgpw",
            )
        },
        "shop",
        &[
            ("SHOW TimeZone", "Asia/Shanghai"),
            ("SHOW application_name", "rd_init"),
        ],
    )
    .await;
    // PostgreSQL 切换数据库要重新连接。
    f.pool.open(&pg, None).await.unwrap();
    let tab = f.pool.tab_open(&pg, "shop").await.unwrap();
    f.pool.tab_use(&tab.id, "postgres").await.unwrap();
    let ev = f.run(&tab.id, "SELECT current_database()", 100).await;
    assert_eq!(of_type(&ev, "rows")[0]["rows"][0][0], "postgres");
    let ev = f
        .run(
            &tab.id,
            "DROP DATABASE IF EXISTS shop_restore; CREATE DATABASE shop_restore",
            10,
        )
        .await;
    assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
    migration(
        &f,
        &pg,
        DbKind::Postgres,
        "shop",
        "public",
        (&pg, "shop_restore"),
    )
    .await;
    f.pool.open(&pg, None).await.unwrap();
    assert_eq!(
        f.pool
            .schemas(&pg, "shop")
            .await
            .unwrap()
            .first()
            .map(String::as_str),
        Some("public")
    );

    // 密码错误时报连接失败。
    let bad = f.save(server(
        DbKind::Postgres,
        c.port("postgres", "5432"),
        "postgres",
        "wrong",
    ));
    let err = f.pool.open(&bad, None).await.unwrap_err();
    assert_eq!(err.code, 300001);

    // 数据传输：三种数据库两两之间，以及写入已有的表和 SQL 文件。
    for id in [&my, &pg] {
        f.pool.open(id, None).await.unwrap();
        let tab = f.pool.tab_open(id, "shop").await.unwrap();
        let ev = f
            .run(
                &tab.id,
                "DROP DATABASE IF EXISTS shop_xfer; CREATE DATABASE shop_xfer",
                10,
            )
            .await;
        assert!(of_type(&ev, "error").is_empty(), "{ev:?}");
        f.pool.tab_close(&tab.id);
    }
    std::fs::create_dir_all(&f.dir).unwrap();
    let sqlite = |name: &str| {
        let file = f.dir.join(name);
        rusqlite::Connection::open(&file).unwrap();
        f.save(Connection {
            kind: DbKind::Sqlite,
            file: file.display().to_string(),
            ..Default::default()
        })
    };
    let (sl_src, sl_dst) = (sqlite("xfer-src.db"), sqlite("xfer-dst.db"));
    let end = |id, kind, database, schema| End {
        id,
        kind,
        database,
        schema,
    };
    let my_src = end(&my, DbKind::Mysql, "shop", "");
    let my_dst = end(&my, DbKind::Mysql, "shop_xfer", "");
    let pg_src = end(&pg, DbKind::Postgres, "shop", "public");
    let pg_dst = end(&pg, DbKind::Postgres, "shop_xfer", "public");
    transfer_matrix(
        &f,
        &[my_src, pg_src, end(&sl_src, DbKind::Sqlite, "main", "")],
        &[my_dst, pg_dst, end(&sl_dst, DbKind::Sqlite, "main", "")],
    )
    .await;
    transfer_existing_and_file(&f, my_src, pg_dst, DbKind::Postgres, pg_dst).await;
    transfer_existing_and_file(&f, pg_src, my_dst, DbKind::Mysql, my_dst).await;

    // 结构同步：MySQL 在两个数据库之间，PostgreSQL 在同一数据库的两个模式之间。
    schema_sync_check(
        &f,
        end(&my, DbKind::Mysql, "sync_a", ""),
        end(&my, DbKind::Mysql, "sync_b", ""),
        "shop",
    )
    .await;
    schema_sync_check(
        &f,
        end(&pg, DbKind::Postgres, "shop", "sync_a"),
        end(&pg, DbKind::Postgres, "shop", "sync_b"),
        "shop",
    )
    .await;
    data_sync_check(
        &f,
        end(&my, DbKind::Mysql, "ds_a", ""),
        end(&my, DbKind::Mysql, "ds_b", ""),
        "shop",
        true,
    )
    .await;
    data_sync_check(
        &f,
        end(&pg, DbKind::Postgres, "shop", "ds_a"),
        end(&pg, DbKind::Postgres, "shop", "ds_b"),
        "shop",
        true,
    )
    .await;
    f.pool.close_all();

    ssl(&f, &c).await;
    ssh_tunnel(&f, &c).await;
    proxy(&f, &c).await;
    f.pool.close_all();
    // 这个测试的异步状态已经很大，再内联 Redis 的流程会在 Windows 上撑爆线程栈。
    Box::pin(redis(&f, &c)).await;
    Box::pin(redis_more(&f, &c)).await;
}

async fn kv_exec(f: &Fixture, tab: &str, cmd: &str) -> Value {
    let r = f
        .pool
        .kv()
        .exec(tab, cmd)
        .await
        .unwrap_or_else(|e| panic!("{cmd}: {e}"));
    serde_json::to_value(&r.value).unwrap()
}

fn kv_scan_req(pattern: &str, ty: Option<&str>) -> ScanReq {
    ScanReq {
        cursor: String::new(),
        pattern: pattern.into(),
        ty: ty.map(Into::into),
        count: 100,
        target: 1000,
    }
}

async fn redis(f: &Fixture, c: &Containers) {
    let port = c.port("redis", "6379");
    let mut conn = server(DbKind::Redis, port, "", "redispw");
    conn.database = "1".into();
    let r = f
        .conns
        .test(SaveConnReq {
            conn: conn.clone(),
            clear_password: false,
        })
        .await
        .unwrap();
    assert!(
        r.server_version.starts_with("Redis 7"),
        "{}",
        r.server_version
    );
    assert_eq!(r.mode.as_deref(), Some("standalone"));
    let id = f.save(conn.clone());
    let info = f.pool.open(&id, None).await.unwrap();
    assert_eq!(info.databases.len(), 16);
    assert_eq!(info.database, "1");
    assert_eq!(f.pool.databases(&id).await.unwrap().len(), 16);
    assert!(f.pool.ping(&id).await.unwrap().is_some());
    let kv = f.pool.kv();

    // 服务器监控：客户端列表、INFO 按节分组、配置读写、慢查询日志。
    let clients = f.pool.processes(&id).await.unwrap();
    assert_eq!(clients.columns[0], "id");
    assert!(!clients.rows.is_empty());
    let info = f.pool.variables(&id, true, false).await.unwrap();
    assert!(
        info.iter()
            .any(|v| v.group == "Server" && v.name == "redis_version"),
        "{info:?}"
    );
    let config = f.pool.variables(&id, false, false).await.unwrap();
    assert!(config.iter().any(|v| v.name == "maxmemory"));
    f.pool
        .set_variable(&id, "slowlog-log-slower-than", "0")
        .await
        .unwrap();
    kv.key_info(&id, 1, &Bytes::from("nothing")).await.ok();
    assert!(!f.pool.slowlog(&id, 10).await.unwrap().is_empty());
    f.pool.slowlog_reset(&id).await.unwrap();
    f.pool
        .set_variable(&id, "slowlog-log-slower-than", "10000")
        .await
        .unwrap();
    assert!(
        f.pool
            .set_variable(&id, "no-such-option", "1")
            .await
            .is_err()
    );
    assert_eq!(f.pool.cluster_nodes(&id).await.unwrap(), None);

    // 补全用的命令说明来自 COMMAND DOCS。
    let docs = kv.command_docs(&id).await.unwrap();
    let doc = |n: &str| {
        docs.iter()
            .find(|d| d.name == n)
            .unwrap_or_else(|| panic!("{n}"))
    };
    assert!(
        doc("SET").syntax.starts_with("key value"),
        "{:?}",
        doc("SET")
    );
    assert!(!doc("SET").summary.is_empty());
    assert_eq!(doc("DEL").keys, rain_data::core::redis::docs::KeyArgs::All);
    assert!(
        doc("CLIENT KILL").syntax.contains("ID"),
        "{:?}",
        doc("CLIENT KILL")
    );

    // 命令行：参数的引号和转义、RESP 类型、切换数据库。
    let (tab, db) = kv.tab_open(&id, None).await.unwrap();
    assert_eq!(db, 1);
    assert_eq!(kv_exec(f, &tab, "FLUSHDB").await["value"], "OK");
    assert_eq!(
        kv_exec(f, &tab, r#"SET "user:1" "中文😀""#).await["value"],
        "OK"
    );
    kv_exec(f, &tab, r#"SET bin "\xff\x00\x01""#).await;
    kv_exec(f, &tab, r#"SET "\xfe\xff" v"#).await;
    assert_eq!(
        kv_exec(f, &tab, "HSET h f1 v1 f2 v2").await,
        serde_json::json!({"type": "int", "value": "2"})
    );
    kv_exec(f, &tab, "RPUSH l a b c d").await;
    kv_exec(f, &tab, "SADD s x y z").await;
    kv_exec(f, &tab, "ZADD z 1 one 2 two 3 three").await;
    kv_exec(f, &tab, "XADD st 1-1 a 1 b 2").await;
    let v = kv_exec(f, &tab, "GET bin").await;
    assert_eq!(v["value"], serde_json::json!({"hex": "ff0001", "len": 3}));
    let v = kv_exec(f, &tab, "LRANGE l 0 -1").await;
    assert_eq!(
        (v["type"].as_str(), v["total"].as_u64()),
        (Some("array"), Some(4))
    );
    assert_eq!(kv_exec(f, &tab, "GET nothing").await["type"], "nil");
    let v = kv_exec(f, &tab, "HGET l x").await;
    assert!(v["value"].as_str().unwrap().starts_with("WRONGTYPE"), "{v}");
    assert_eq!(kv.exec(&tab, "SET 'a").await.unwrap_err().code, 900004);
    assert_eq!(
        kv.exec(&tab, "SUBSCRIBE ch").await.unwrap_err().code,
        900005
    );
    let r = kv.exec(&tab, "SELECT 2").await.unwrap();
    assert_eq!(r.db, 2);
    assert_eq!(kv_exec(f, &tab, "DBSIZE").await["value"], "0");
    kv.tab_use(&tab, 1).await.unwrap();
    assert_eq!(kv_exec(f, &tab, "DBSIZE").await["value"], "8");

    // 事务：MULTI 到 EXEC / DISCARD 之间标记为事务中，不能切换数据库；排队的 SELECT 在 EXEC 后生效。
    let r = kv.exec(&tab, "MULTI").await.unwrap();
    assert!(r.multi);
    assert_eq!(kv.exec(&tab, "SELECT 3").await.unwrap().db, 1);
    assert_eq!(kv.tab_use(&tab, 2).await.unwrap_err().code, 400004);
    assert_eq!(kv.tab_multi(&tab).unwrap(), Some(true));
    let r = kv.exec(&tab, "EXEC").await.unwrap();
    assert!(!r.multi);
    assert_eq!(r.db, 3);
    assert!(kv.exec(&tab, "MULTI").await.unwrap().multi);
    assert!(!kv.exec(&tab, "DISCARD").await.unwrap().multi);
    kv.tab_use(&tab, 1).await.unwrap();

    let ranges = rain_data::service::kv::split_commands("GET a\n\nFLUSHALL\nSET k 'x");
    assert_eq!(ranges.len(), 3);
    assert!(ranges[1].danger && ranges[1].write && !ranges[0].write);
    assert!(ranges[2].invalid);

    // 阻塞命令可以停止。
    let pool = f.pool.clone();
    let t = tab.clone();
    let h = tokio::spawn(async move { pool.kv().exec(&t, "BLPOP rd:none 0").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    kv.cancel(&tab).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        serde_json::to_value(&r.value).unwrap()["value"]
            .as_str()
            .unwrap()
            .starts_with("UNBLOCKED")
    );
    assert_eq!(kv_exec(f, &tab, "PING").await["value"], "PONG");

    // 扫描：按模式、按类型，二进制键名。
    let page = kv.scan(&id, 1, kv_scan_req("", None)).await.unwrap();
    assert_eq!(page.cursor, "0");
    assert_eq!(page.keys.len(), 8);
    let bkey = Bytes(vec![0xfe, 0xff]);
    assert!(page.keys.iter().any(|k| k.key == bkey && k.ty == "string"));
    assert_eq!(
        serde_json::to_value(&bkey).unwrap(),
        serde_json::json!({"hex": "feff"})
    );
    let page = kv
        .scan(&id, 1, kv_scan_req("", Some("hash")))
        .await
        .unwrap();
    assert_eq!(page.keys.len(), 1);
    let page = kv.scan(&id, 1, kv_scan_req("user:*", None)).await.unwrap();
    assert_eq!(page.keys[0].key, Bytes::from("user:1"));
    assert!(
        kv.keyspace(&id)
            .await
            .unwrap()
            .iter()
            .any(|d| d.db == 1 && d.keys == 8)
    );

    // 按类型读取。
    let k = |s: &str| Bytes::from(s);
    let i = kv.key_info(&id, 1, &k("l")).await.unwrap();
    assert_eq!((i.ty.as_str(), i.len, i.ttl), ("list", Some(4), -1));
    assert!(i.encoding.is_some());
    assert_eq!(
        kv.key_info(&id, 1, &k("nothing")).await.unwrap_err().code,
        900002
    );
    assert_eq!(
        serde_json::to_value(kv.string(&id, 1, &k("user:1")).await.unwrap()).unwrap(),
        "中文😀"
    );
    kv.create(
        &id,
        1,
        &k("big"),
        &NewValue::String {
            value: Bytes(vec![b'x'; 70_000]),
        },
        None,
    )
    .await
    .unwrap();
    let v = serde_json::to_value(kv.string(&id, 1, &k("big")).await.unwrap()).unwrap();
    assert_eq!(
        (v["len"].as_u64(), v["text"].as_str().map(str::len)),
        (Some(70_000), Some(64 * 1024))
    );
    let full = kv
        .member_value(&id, 1, &k("big"), &MemberRef::Value)
        .await
        .unwrap();
    assert_eq!(full.0.len(), 70_000);
    let h = kv.hash(&id, 1, &k("h"), "0", "", 100).await.unwrap();
    assert_eq!((h.cursor.as_deref(), h.items.len()), (Some("0"), 2));
    let h = kv.hash(&id, 1, &k("h"), "0", "f1", 100).await.unwrap();
    assert_eq!(h.items.len(), 1);
    assert_eq!(kv.list(&id, 1, &k("l"), 1, 2).await.unwrap().len(), 2);
    assert_eq!(
        kv.set(&id, 1, &k("s"), "0", "", 100)
            .await
            .unwrap()
            .items
            .len(),
        3
    );
    let z = kv
        .zset(
            &id,
            1,
            &k("z"),
            &ZsetQuery::Rank {
                start: 0,
                stop: 0,
                rev: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (z.items[0].member.clone(), z.items[0].score.as_str()),
        (k("three"), "3")
    );
    let z = kv
        .zset(
            &id,
            1,
            &k("z"),
            &ZsetQuery::Score {
                min: "2".into(),
                max: "+inf".into(),
                rev: false,
                offset: 0,
                count: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(z.items.len(), 2);
    let st = kv
        .stream(&id, 1, &k("st"), "-", "+", false, 10)
        .await
        .unwrap();
    assert_eq!((st[0].id.as_str(), st[0].fields.len()), ("1-1", 2));

    // 编辑：一次提交多项修改。
    let e = |s: &str| Expect {
        prefix: k(s),
        len: s.len(),
    };
    kv.apply(
        &id,
        1,
        &k("h"),
        &[
            KvOp::HSet {
                field: k("f3"),
                value: k("v3"),
                expect: None,
            },
            KvOp::HDel { field: k("f1") },
        ],
    )
    .await
    .unwrap();
    assert_eq!(kv_exec(f, &tab, "HKEYS h").await["total"], 2);
    kv.apply(
        &id,
        1,
        &k("l"),
        &[
            KvOp::LSet {
                index: 1,
                value: k("B"),
                expect: e("b"),
            },
            KvOp::LDel {
                index: 2,
                expect: e("c"),
            },
            KvOp::Push {
                value: k("e"),
                head: false,
            },
        ],
    )
    .await
    .unwrap();
    let v = kv_exec(f, &tab, "LRANGE l 0 -1").await;
    let items: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["value"].as_str().unwrap())
        .collect();
    assert_eq!(items, ["a", "B", "d", "e"]);
    let err = kv
        .apply(
            &id,
            1,
            &k("l"),
            &[KvOp::LDel {
                index: 0,
                expect: e("zzz"),
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, 900003);
    kv.apply(
        &id,
        1,
        &k("z"),
        &[
            KvOp::ZAdd {
                member: k("one"),
                score: "10".into(),
            },
            KvOp::ZRem { member: k("two") },
        ],
    )
    .await
    .unwrap();
    assert_eq!(kv_exec(f, &tab, "ZSCORE z one").await["value"], "10");
    kv.apply(
        &id,
        1,
        &k("s"),
        &[KvOp::SRem { member: k("x") }, KvOp::SAdd { member: k("w") }],
    )
    .await
    .unwrap();
    assert_eq!(kv_exec(f, &tab, "SISMEMBER s w").await["value"], "1");
    // 元素全部换掉时键不会中途消失，过期时间保留。
    kv_exec(f, &tab, "SADD ttl_s a b").await;
    kv_exec(f, &tab, "RPUSH ttl_l a").await;
    kv_exec(f, &tab, "EXPIRE ttl_s 500").await;
    kv_exec(f, &tab, "EXPIRE ttl_l 500").await;
    let swap = [
        KvOp::SRem { member: k("a") },
        KvOp::SRem { member: k("b") },
        KvOp::SAdd { member: k("a") },
        KvOp::SAdd { member: k("c") },
    ];
    kv.apply(&id, 1, &k("ttl_s"), &swap).await.unwrap();
    let swap = [
        KvOp::LDel {
            index: 0,
            expect: e("a"),
        },
        KvOp::Push {
            value: k("z"),
            head: true,
        },
    ];
    kv.apply(&id, 1, &k("ttl_l"), &swap).await.unwrap();
    assert_eq!(kv_exec(f, &tab, "SCARD ttl_s").await["value"], "2");
    assert_eq!(kv_exec(f, &tab, "SISMEMBER ttl_s a").await["value"], "1");
    assert_eq!(kv_exec(f, &tab, "LLEN ttl_l").await["value"], "1");
    for key in ["ttl_s", "ttl_l"] {
        let ttl: i64 = kv_exec(f, &tab, &format!("TTL {key}")).await["value"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(ttl > 0, "{key}: {ttl}");
        kv_exec(f, &tab, &format!("DEL {key}")).await;
    }
    // 修改字符串保留过期时间。
    kv.expire(&id, 1, &k("user:1"), Some(100_000))
        .await
        .unwrap();
    kv.apply(
        &id,
        1,
        &k("user:1"),
        &[KvOp::Set {
            value: Bytes(vec![0, 1]),
            expect: None,
        }],
    )
    .await
    .unwrap();
    // 打开后被别人改过的值不覆盖。
    kv_exec(f, &tab, "SET race new").await;
    kv_exec(f, &tab, "HSET raceh f new").await;
    let old = || Some(e("old"));
    kv.apply(
        &id,
        1,
        &k("race"),
        &[KvOp::Set {
            value: k("mine"),
            expect: old(),
        }],
    )
    .await
    .unwrap_err();
    kv.apply(
        &id,
        1,
        &k("raceh"),
        &[KvOp::HSet {
            field: k("f"),
            value: k("mine"),
            expect: old(),
        }],
    )
    .await
    .unwrap_err();
    assert_eq!(kv_exec(f, &tab, "GET race").await["value"], "new");
    kv.apply(
        &id,
        1,
        &k("race"),
        &[KvOp::Set {
            value: k("mine"),
            expect: Some(e("new")),
        }],
    )
    .await
    .unwrap();
    assert_eq!(kv_exec(f, &tab, "GET race").await["value"], "mine");
    kv_exec(f, &tab, "DEL race raceh").await;
    let i = kv.key_info(&id, 1, &k("user:1")).await.unwrap();
    assert!(i.ttl > 0 && i.len == Some(2), "{i:?}");
    kv.expire(&id, 1, &k("user:1"), None).await.unwrap();
    assert_eq!(kv.key_info(&id, 1, &k("user:1")).await.unwrap().ttl, -1);
    assert_eq!(
        kv.apply(&id, 1, &k("gone"), &[KvOp::SAdd { member: k("a") }])
            .await
            .unwrap_err()
            .code,
        900002
    );
    // 新建、重命名、删除。
    let err = kv
        .create(&id, 1, &k("h"), &NewValue::Set { member: k("a") }, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, 900001);
    kv.create(
        &id,
        1,
        &bkey,
        &NewValue::Hash {
            field: k("f"),
            value: k("v"),
        },
        Some(50_000),
    )
    .await
    .unwrap_err();
    kv.create(
        &id,
        1,
        &k("nz"),
        &NewValue::Zset {
            member: k("m"),
            score: "1.5".into(),
        },
        Some(50_000),
    )
    .await
    .unwrap();
    assert!(kv.key_info(&id, 1, &k("nz")).await.unwrap().ttl > 0);
    kv.create(
        &id,
        1,
        &k("ns"),
        &NewValue::Stream {
            id: String::new(),
            fields: vec![(k("a"), k("1"))],
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        kv.rename(&id, 1, &k("nz"), &k("h"), false)
            .await
            .unwrap_err()
            .code,
        900001
    );
    kv.rename(&id, 1, &k("nz"), &k("h"), true).await.unwrap();
    assert_eq!(kv.key_info(&id, 1, &k("h")).await.unwrap().ty, "zset");
    assert_eq!(
        kv.delete(&id, 1, &[k("h"), bkey.clone(), k("nothing")])
            .await
            .unwrap(),
        2
    );
    kv.tab_close(&tab);
    f.pool.close(&id);

    // 只读连接：写命令和修改都被拒绝，COMMAND INFO 标记为写入的命令也拒绝。
    let mut ro = conn.clone();
    ro.read_only = true;
    let ro = f.save(ro);
    f.pool.open(&ro, None).await.unwrap();
    let (tab, _) = f.pool.kv().tab_open(&ro, None).await.unwrap();
    let kv = f.pool.kv();
    assert_eq!(kv_exec(f, &tab, "GET bin").await["value"]["hex"], "ff0001");
    assert_eq!(kv.exec(&tab, "SET bin 1").await.unwrap_err().code, 500005);
    assert_eq!(
        kv.exec(&tab, "XREADGROUP GROUP g c STREAMS st >")
            .await
            .unwrap_err()
            .code,
        500005
    );
    assert_eq!(
        kv.delete(&ro, 1, &[k("bin")]).await.unwrap_err().code,
        500005
    );
    assert_eq!(
        kv.apply(&ro, 1, &k("s"), &[KvOp::SAdd { member: k("q") }])
            .await
            .unwrap_err()
            .code,
        500005
    );
    assert_eq!(
        kv.acl_drop(&ro, "app", false).await.unwrap_err().code,
        500005
    );
    f.pool.close(&ro);

    // ACL 用户：新建、保留密码改名、删除；没有配置文件时写入配置失败，但修改已经生效。
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let user = AclEdit {
        name: "rd_acl".into(),
        enabled: true,
        passwords: s(&["pw1"]),
        keys: s(&["~app:*"]),
        channels: s(&["&news"]),
        commands: s(&["+@all", "-flushdb"]),
        selectors: s(&["~tmp:* +@write"]),
        ..AclEdit::default()
    };
    f.pool.open(&id, None).await.unwrap();
    let preview = kv.acl_preview(&id, "", &user).unwrap();
    assert!(
        preview[0].starts_with("ACL SETUSER rd_acl on resetpass >******"),
        "{preview:?}"
    );
    kv.acl_save(&id, "", &user, false).await.unwrap();
    let users = kv.acl_users(&id).await.unwrap().users;
    let u = users.iter().find(|u| u.name == "rd_acl").unwrap();
    assert_eq!((u.passwords, u.hashes.len()), (1, 1));
    assert_eq!(u.keys, ["~app:*"]);
    assert_eq!(u.channels, ["resetchannels", "&news"]);
    assert!(
        u.commands.contains(&"+@all".to_string()) && u.commands.contains(&"-flushdb".to_string()),
        "{:?}",
        u.commands
    );
    assert!(
        u.selectors[0].contains("~tmp:*") && u.selectors[0].contains("+@write"),
        "{:?}",
        u.selectors
    );
    let login = |name: &str| {
        f.save(Connection {
            user: name.into(),
            password: "pw1".into(),
            ..conn.clone()
        })
    };
    let l = login("rd_acl");
    f.pool.open(&l, None).await.unwrap();
    f.pool.close(&l);

    let renamed = AclEdit {
        name: "rd_acl2".into(),
        hashes: u.hashes.clone(),
        passwords: vec![],
        ..user.clone()
    };
    assert_eq!(
        kv.acl_preview(&id, "rd_acl", &renamed).unwrap()[1],
        "ACL DELUSER rd_acl"
    );
    assert_eq!(
        kv.acl_save(&id, "rd_acl", &renamed, true)
            .await
            .unwrap_err()
            .code,
        900010
    );
    let names: Vec<String> = kv
        .acl_users(&id)
        .await
        .unwrap()
        .users
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert!(
        names.contains(&"rd_acl2".to_string()) && !names.contains(&"rd_acl".to_string()),
        "{names:?}"
    );
    let l = login("rd_acl2");
    f.pool.open(&l, None).await.unwrap();
    f.pool.close(&l);
    assert_eq!(
        kv.acl_save(
            &id,
            "",
            &AclEdit {
                keys: s(&["app:*"]),
                ..renamed.clone()
            },
            false
        )
        .await
        .unwrap_err()
        .code,
        600008
    );
    // 名称已被占用时不能新建，default 用户不能改名。
    assert_eq!(
        kv.acl_save(&id, "", &renamed, false)
            .await
            .unwrap_err()
            .code,
        900011
    );
    let other = AclEdit {
        name: "rd_acl3".into(),
        ..renamed.clone()
    };
    assert_eq!(
        kv.acl_save(&id, "default", &other, false)
            .await
            .unwrap_err()
            .code,
        900012
    );
    kv.acl_drop(&id, "rd_acl2", false).await.unwrap();
    assert!(
        !kv.acl_users(&id)
            .await
            .unwrap()
            .users
            .iter()
            .any(|u| u.name == "rd_acl2")
    );

    // ACL 用户名登录；密码错误时报连接失败。
    let acl = f.save(Connection {
        user: "app".into(),
        password: "apppw".into(),
        ..conn.clone()
    });
    f.pool.open(&acl, None).await.unwrap();
    f.pool.close(&acl);
    let bad = f.save(Connection {
        password: "wrong".into(),
        ..conn.clone()
    });
    assert_eq!(f.pool.open(&bad, None).await.unwrap_err().code, 300001);

    // 经 SSH 隧道。
    let mut tun = server(DbKind::Redis, 6379, "", "redispw");
    tun.host = "redis".into();
    tun.database = "1".into();
    tun.ssh_id = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    let tun = f.save(tun);
    f.pool.open(&tun, None).await.unwrap();
    let page = f
        .pool
        .kv()
        .scan(&tun, 1, kv_scan_req("st", None))
        .await
        .unwrap();
    assert_eq!(page.keys.len(), 1);
    f.pool.close(&tun);
}

fn redis_base(port: u16, password: &str) -> Connection {
    let mut conn = server(DbKind::Redis, port, "", password);
    conn.database = "0".into();
    conn.kv.command_timeout = 0;
    conn
}

/// 经 SSH 访问容器网络里的地址（Cluster 节点、Sentinel、主节点）。
fn redis_ssh(f: &Fixture, host: &str, port: u16, password: &str, ssh_port: u16) -> Connection {
    let mut conn = redis_base(port, password);
    conn.host = host.into();
    conn.ssh_id = f.ssh(ssh_host(ssh_port), vec![]);
    conn
}

async fn redis_more(f: &Fixture, c: &Containers) {
    let port = c.port("redis", "6379");
    Box::pin(redis_large_value(f, port)).await;
    Box::pin(redis_scan_stop(f, port)).await;
    Box::pin(redis_batch_delete(f, port)).await;
    Box::pin(redis5(f, c)).await;
    Box::pin(redis_tls(f, c)).await;
    Box::pin(redis_cluster(f, c)).await;
    Box::pin(redis_sentinel(f, c)).await;
}

/// 超过预览长度的字符串和 hash 字段：列表里只给开头，按需读取完整内容。
async fn redis_large_value(f: &Fixture, port: u16) {
    let id = f.save(Connection {
        database: "8".into(),
        ..redis_base(port, "redispw")
    });
    f.pool.open(&id, None).await.unwrap();
    let kv = f.pool.kv();
    let (tab, _) = kv.tab_open(&id, Some(8)).await.unwrap();
    kv_exec(f, &tab, "FLUSHDB").await;
    kv_exec(
        f,
        &tab,
        r#"EVAL "redis.call('SET','huge',string.rep('x',1048576)); redis.call('HSET','hf','f',string.rep('y',8192)); return 'OK'" 0"#,
    )
    .await;
    let k = |s: &str| Bytes::from(s);
    let v = serde_json::to_value(kv.string(&id, 8, &k("huge")).await.unwrap()).unwrap();
    assert_eq!(
        (v["len"].as_u64(), v["text"].as_str().map(str::len)),
        (Some(1_048_576), Some(64 * 1024))
    );
    let full = kv
        .member_value(&id, 8, &k("huge"), &MemberRef::Value)
        .await
        .unwrap();
    assert_eq!(full.0.len(), 1_048_576);
    assert!(full.0.iter().all(|b| *b == b'x'));
    let h = kv.hash(&id, 8, &k("hf"), "0", "", 10).await.unwrap();
    let v = serde_json::to_value(&h.items[0].value).unwrap();
    assert_eq!(
        (v["len"].as_u64(), v["text"].as_str().map(str::len)),
        (Some(8192), Some(4096))
    );
    let full = kv
        .member_value(&id, 8, &k("hf"), &MemberRef::Field { field: k("f") })
        .await
        .unwrap();
    assert_eq!(full.0.len(), 8192);
    kv.tab_close(&tab);
    f.pool.close(&id);
}

/// 键很多时一次扫描按目标数量停在中途，不再继续则已有的键不受影响。
async fn redis_scan_stop(f: &Fixture, port: u16) {
    let id = f.save(Connection {
        database: "9".into(),
        ..redis_base(port, "redispw")
    });
    f.pool.open(&id, None).await.unwrap();
    let kv = f.pool.kv();
    let (tab, _) = kv.tab_open(&id, Some(9)).await.unwrap();
    kv_exec(f, &tab, "FLUSHDB").await;
    kv_exec(
        f,
        &tab,
        r#"EVAL "for i=1,8000 do redis.call('SET','scan:'..i,'v') end return 'OK'" 0"#,
    )
    .await;
    let page = kv
        .scan(
            &id,
            9,
            ScanReq {
                cursor: String::new(),
                pattern: "scan:*".into(),
                ty: None,
                count: 100,
                target: 300,
            },
        )
        .await
        .unwrap();
    assert_ne!(page.cursor, "0");
    assert!(
        page.keys.len() >= 300 && page.keys.len() < 8000,
        "停在中途：{}",
        page.keys.len()
    );
    assert_eq!(kv_exec(f, &tab, "DBSIZE").await["value"], "8000");
    kv.tab_close(&tab);
    f.pool.close(&id);
}

/// 批量删除只删匹配的键：按类型筛选时同名模式的 hash 和其他前缀的键留下。已经取消的任务不删。
async fn redis_batch_delete(f: &Fixture, port: u16) {
    let id = f.save(Connection {
        database: "10".into(),
        ..redis_base(port, "redispw")
    });
    f.pool.open(&id, None).await.unwrap();
    let kv = f.pool.kv();
    let (tab, _) = kv.tab_open(&id, Some(10)).await.unwrap();
    kv_exec(f, &tab, "FLUSHDB").await;
    kv_exec(
        f,
        &tab,
        r#"EVAL "redis.call('SET','keep:a','1'); redis.call('SET','keep:b','1'); redis.call('SET','del:a','1'); redis.call('SET','del:b','1'); redis.call('SET','del:c','1'); redis.call('HSET','del:h','f','v'); return 'OK'" 0"#,
    )
    .await;
    let tasks = Tasks::default();
    let channel = Channel::new(|_| Ok(()));
    let req = |ty: Option<&str>, action| BatchReq {
        pattern: "del:*".into(),
        ty: ty.map(str::to_string),
        action,
    };
    let g = tasks.start("stopped").unwrap();
    tasks.cancel("stopped").await;
    let res = kv
        .batch(
            &id,
            10,
            &req(Some("string"), BatchAction::Delete),
            &g.ctl,
            &channel,
        )
        .await
        .unwrap();
    assert!(res.stopped && res.affected == 0, "{res:?}");
    drop(g);
    assert_eq!(kv_exec(f, &tab, "EXISTS del:a").await["value"], "1");

    let g = tasks.start("count").unwrap();
    let res = kv
        .batch(
            &id,
            10,
            &req(Some("string"), BatchAction::Count),
            &g.ctl,
            &channel,
        )
        .await
        .unwrap();
    drop(g);
    assert!(res.matched >= 3, "{res:?}");
    let names: Vec<String> = res
        .sample
        .iter()
        .map(|b| String::from_utf8_lossy(&b.0).into_owned())
        .collect();
    assert!(names.iter().any(|n| n == "del:a"));
    assert!(!names.iter().any(|n| n == "del:h" || n.starts_with("keep:")));

    let g = tasks.start("del").unwrap();
    let res = kv
        .batch(
            &id,
            10,
            &req(Some("string"), BatchAction::Delete),
            &g.ctl,
            &channel,
        )
        .await
        .unwrap();
    drop(g);
    assert_eq!((res.affected, res.stopped), (3, false), "{res:?}");
    for key in ["del:a", "del:b", "del:c"] {
        assert_eq!(
            kv_exec(f, &tab, &format!("EXISTS {key}")).await["value"],
            "0",
            "{key}"
        );
    }
    assert_eq!(kv_exec(f, &tab, "EXISTS del:h").await["value"], "1");
    assert_eq!(kv_exec(f, &tab, "EXISTS keep:a").await["value"], "1");
    assert_eq!(kv_exec(f, &tab, "EXISTS keep:b").await["value"], "1");
    kv.tab_close(&tab);
    f.pool.close(&id);
}

/// Redis 5：按类型筛选在客户端完成，COPY 退化为 DUMP + RESTORE，命令说明用内置列表。
async fn redis5(f: &Fixture, c: &Containers) {
    let conn = redis_base(c.port("redis5", "6379"), "redispw");
    let r = f
        .conns
        .test(SaveConnReq {
            conn: conn.clone(),
            clear_password: false,
        })
        .await
        .unwrap();
    assert!(
        r.server_version.starts_with("Redis 5"),
        "{}",
        r.server_version
    );
    let id = f.save(conn);
    f.pool.open(&id, None).await.unwrap();
    let kv = f.pool.kv();
    let (tab, _) = kv.tab_open(&id, Some(0)).await.unwrap();
    kv_exec(f, &tab, "FLUSHDB").await;
    kv_exec(f, &tab, "SET t:s v").await;
    kv_exec(f, &tab, "HSET t:h f v").await;
    let page = kv
        .scan(
            &id,
            0,
            ScanReq {
                cursor: String::new(),
                pattern: "t:*".into(),
                ty: Some("hash".into()),
                count: 100,
                target: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.keys.len(), 1);
    assert_eq!(
        (page.keys[0].ty.as_str(), &page.keys[0].key),
        ("hash", &Bytes::from("t:h"))
    );
    kv_exec(f, &tab, "SET old v").await;
    kv_exec(f, &tab, "PEXPIRE old 120000").await;
    kv.copy(&id, 0, &Bytes::from("old"), 0, &Bytes::from("new"), false)
        .await
        .unwrap();
    assert_eq!(kv_exec(f, &tab, "GET new").await["value"], "v");
    let ttl: i64 = kv_exec(f, &tab, "PTTL new").await["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(ttl > 0, "{ttl}");
    let docs = kv.command_docs(&id).await.unwrap();
    let set = docs.iter().find(|d| d.name == "SET").unwrap();
    assert!(set.summary.is_empty(), "Redis 5 没有 COMMAND DOCS");
    kv.tab_close(&tab);
    f.pool.close(&id);
}

fn copy_tls(name: &str, dest: &std::path::Path) -> String {
    let path = dest.join(name);
    let out = compose(&[
        "cp",
        &format!("redis-tls:/tls/{name}"),
        &path.display().to_string(),
    ])
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    path.display().to_string()
}

/// TLS：不加密连不上；要求加密、校验 CA、校验主机名、带客户端证书都可以读写。
async fn redis_tls(f: &Fixture, c: &Containers) {
    let port = c.port("redis-tls", "6379");
    std::fs::create_dir_all(&f.dir).unwrap();
    let ca = copy_tls("ca.crt", &f.dir);
    let cert = copy_tls("client.crt", &f.dir);
    let key = copy_tls("client.pk8", &f.dir);
    let fail = |mode: SslMode| {
        let mut conn = redis_base(port, "redispw");
        conn.ssl.mode = mode;
        f.save(conn)
    };
    assert_eq!(
        f.pool
            .open(&fail(SslMode::Disable), None)
            .await
            .unwrap_err()
            .code,
        300001
    );
    assert_eq!(
        f.pool
            .open(&fail(SslMode::Prefer), None)
            .await
            .unwrap_err()
            .code,
        300001
    );

    let mut require = redis_base(port, "redispw");
    require.ssl.mode = SslMode::Require;
    let id = f.save(require);
    f.pool.open(&id, None).await.unwrap();
    let (tab, _) = f.pool.kv().tab_open(&id, Some(0)).await.unwrap();
    assert_eq!(kv_exec(f, &tab, "PING").await["value"], "PONG");
    f.pool.kv().tab_close(&tab);
    f.pool.close(&id);

    for mode in [SslMode::VerifyCa, SslMode::VerifyFull] {
        let mut conn = redis_base(port, "redispw");
        conn.ssl.mode = mode;
        conn.ssl.ca_file = ca.clone();
        let id = f.save(conn);
        f.pool
            .open(&id, None)
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        f.pool.close(&id);
    }
    let mut no_ca = redis_base(port, "redispw");
    no_ca.ssl.mode = SslMode::VerifyCa;
    assert_eq!(
        f.pool.open(&f.save(no_ca), None).await.unwrap_err().code,
        300001
    );

    let mut client = redis_base(port, "redispw");
    client.ssl.mode = SslMode::VerifyCa;
    client.ssl.ca_file = ca;
    client.ssl.cert_file = cert;
    client.ssl.key_file = key;
    let id = f.save(client);
    f.pool.open(&id, None).await.unwrap();
    let (tab, _) = f.pool.kv().tab_open(&id, Some(0)).await.unwrap();
    kv_exec(f, &tab, "SET tls:k v").await;
    assert_eq!(kv_exec(f, &tab, "GET tls:k").await["value"], "v");
    f.pool.kv().tab_close(&tab);
    f.pool.close(&id);
}

/// 经 SSH 连接 Cluster：跨节点扫描、跟随重定向读写，以及没勾选 Cluster 时自动按 Cluster 重连。
async fn redis_cluster(f: &Fixture, c: &Containers) {
    let ssh_port = c.port("ssh", "22");
    let mut conn = redis_ssh(f, "c1", 6379, "", ssh_port);
    conn.kv.cluster.enabled = true;
    conn.kv.cluster.nodes = vec!["c2:6379".into()];
    let r = f
        .conns
        .test(SaveConnReq {
            conn: conn.clone(),
            clear_password: false,
        })
        .await
        .unwrap();
    assert_eq!(r.mode.as_deref(), Some("cluster"));
    assert!(
        r.server_version.starts_with("Redis 7"),
        "{}",
        r.server_version
    );

    let id = f.save(conn);
    f.pool.open(&id, None).await.unwrap();
    assert_eq!(f.pool.databases(&id).await.unwrap(), ["0"]);
    assert!(f.pool.ping(&id).await.unwrap().is_some());
    let nodes = f
        .pool
        .kv()
        .cluster_nodes(&id)
        .await
        .unwrap()
        .expect("Cluster 节点列表");
    assert!(nodes.rows.len() >= 6, "{}", nodes.rows.len());
    let kv = f.pool.kv();
    kv.flush(&id, Some(0)).await.unwrap();
    let (tab, db) = kv.tab_open(&id, None).await.unwrap();
    assert_eq!(db, 0);
    for _ in 0..50 {
        if kv_exec(f, &tab, "DBSIZE").await["value"] == "0" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for i in 0..200 {
        kv_exec(f, &tab, &format!("SET it:{i} v{i}")).await;
    }
    let mut cursor = String::new();
    let mut seen = std::collections::HashSet::new();
    let mut crossed = false;
    for _ in 0..100 {
        let page = kv
            .scan(
                &id,
                0,
                ScanReq {
                    cursor: cursor.clone(),
                    pattern: "it:*".into(),
                    ty: None,
                    count: 50,
                    target: 40,
                },
            )
            .await
            .unwrap();
        if page.cursor.contains('/') {
            crossed = true;
        }
        seen.extend(page.keys.into_iter().map(|k| k.key.0));
        if page.cursor == "0" {
            break;
        }
        cursor = page.cursor;
    }
    assert_eq!(seen.len(), 200, "跨节点扫描应看到全部键");
    assert!(crossed, "游标应带上节点地址");
    assert_eq!(kv_exec(f, &tab, "GET it:0").await["value"], "v0");
    assert_eq!(kv_exec(f, &tab, "GET it:199").await["value"], "v199");
    kv.copy(
        &id,
        0,
        &Bytes::from("it:0"),
        0,
        &Bytes::from("it:copy"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(kv_exec(f, &tab, "GET it:copy").await["value"], "v0");
    kv.tab_close(&tab);
    f.pool.close(&id);

    let auto = f.save(redis_ssh(f, "c1", 6379, "", ssh_port));
    let info = f.pool.open(&auto, None).await.unwrap();
    assert_eq!(info.database, "0");
    assert!(f.pool.kv().cluster_nodes(&auto).await.unwrap().is_some());
    let (tab, _) = f.pool.kv().tab_open(&auto, None).await.unwrap();
    assert_eq!(kv_exec(f, &tab, "GET it:50").await["value"], "v50");
    f.pool.kv().tab_close(&tab);
    f.pool.close(&auto);
}

/// 经 SSH 向 Sentinel 查询主节点并读写；前面的 Sentinel 连不上时用后面的。
async fn redis_sentinel(f: &Fixture, c: &Containers) {
    let ssh_port = c.port("ssh", "22");
    let mut conn = redis_ssh(f, "se1", 26379, "redispw", ssh_port);
    conn.kv.sentinel.master = "mymaster".into();
    conn.kv.sentinel.nodes = vec!["se2:26379".into(), "se3:26379".into()];
    conn.kv.sentinel.password = "sentinelpw".into();
    let r = f
        .conns
        .test(SaveConnReq {
            conn: conn.clone(),
            clear_password: false,
        })
        .await
        .unwrap();
    assert_eq!(r.mode.as_deref(), Some("sentinel"));
    assert!(
        r.server_version.starts_with("Redis 7"),
        "{}",
        r.server_version
    );
    let id = f.save(conn);
    f.pool.open(&id, None).await.unwrap();
    let (tab, _) = f.pool.kv().tab_open(&id, Some(0)).await.unwrap();
    kv_exec(f, &tab, "SET sentinel:k v").await;
    assert_eq!(kv_exec(f, &tab, "GET sentinel:k").await["value"], "v");
    f.pool.kv().tab_close(&tab);
    f.pool.close(&id);

    let mut fallback = redis_ssh(f, "no-such-sentinel", 26379, "redispw", ssh_port);
    fallback.connect_timeout = 2;
    fallback.kv.sentinel.master = "mymaster".into();
    fallback.kv.sentinel.nodes = vec!["se1:26379".into()];
    fallback.kv.sentinel.password = "sentinelpw".into();
    let id = f.save(fallback);
    f.pool.open(&id, None).await.unwrap();
    f.pool.close(&id);

    let mut bad = redis_ssh(f, "se1", 26379, "redispw", ssh_port);
    bad.kv.sentinel.master = "no-such-master".into();
    bad.kv.sentinel.password = "sentinelpw".into();
    let err = f.pool.open(&f.save(bad), None).await.unwrap_err();
    assert_eq!(err.code, 300001, "{err}");
}

/// 一个搜索引擎容器和它应有的版本、功能。
struct SearchCase {
    service: &'static str,
    kind: DbKind,
    /// 测试连接显示的版本的开头。
    label: &'static str,
    auth: SearchAuth,
    user: &'static str,
    password: &'static str,
    ssl: SslMode,
    pit: bool,
    sql: bool,
    ppl: bool,
    esql: bool,
}

const OS2_PASSWORD: &str = "Rain-Data-Os2#Test";

const SEARCH_CASES: &[SearchCase] = &[
    SearchCase {
        service: "es8",
        kind: DbKind::Elasticsearch,
        label: "Elasticsearch 8.",
        auth: SearchAuth::Basic,
        user: "elastic",
        password: "espw",
        ssl: SslMode::Require,
        pit: true,
        sql: true,
        ppl: false,
        esql: true,
    },
    SearchCase {
        service: "es7",
        kind: DbKind::Elasticsearch,
        label: "Elasticsearch 7.17",
        auth: SearchAuth::Basic,
        user: "elastic",
        password: "espw",
        ssl: SslMode::Disable,
        pit: true,
        sql: true,
        ppl: false,
        esql: false,
    },
    SearchCase {
        service: "es7oss",
        kind: DbKind::Elasticsearch,
        label: "Elasticsearch 7.10.2 (OSS)",
        auth: SearchAuth::None,
        user: "",
        password: "",
        ssl: SslMode::Disable,
        pit: false,
        sql: false,
        ppl: false,
        esql: false,
    },
    SearchCase {
        service: "os2",
        kind: DbKind::Opensearch,
        label: "OpenSearch 2.",
        auth: SearchAuth::Basic,
        user: "admin",
        password: OS2_PASSWORD,
        ssl: SslMode::Require,
        pit: true,
        sql: true,
        ppl: true,
        esql: false,
    },
    SearchCase {
        service: "os1",
        kind: DbKind::Opensearch,
        label: "OpenSearch 1.",
        auth: SearchAuth::Basic,
        user: "admin",
        password: "admin",
        ssl: SslMode::Require,
        pit: false,
        sql: true,
        ppl: true,
        esql: false,
    },
];

fn search_conn(case: &SearchCase, host: &str, port: u16) -> Connection {
    Connection {
        name: format!("search-{}", case.service),
        kind: case.kind,
        host: host.into(),
        port,
        user: case.user.into(),
        password: case.password.into(),
        save_password: true,
        ssl: SslConfig {
            mode: case.ssl,
            ..Default::default()
        },
        search: SearchConfig {
            auth: case.auth,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// 默认线程栈放不下这个测试的异步状态。
#[test]
fn search_servers() {
    if !docker_available() {
        eprintln!("没有 docker，跳过 Elasticsearch / OpenSearch 测试");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap();
    std::thread::Builder::new()
        .name("search_servers".into())
        .stack_size(8 << 20)
        .spawn(move || rt.block_on(search_servers_body()))
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

async fn search_servers_body() {
    let mut services: Vec<&str> = SEARCH_CASES.iter().map(|c| c.service).collect();
    services.push("ssh");
    let c = Containers::start(SEARCH_PROJECT, &services);
    let f = Fixture::new();
    for case in SEARCH_CASES {
        let port = c.port(case.service, "9200");
        search_exercise(&f, case, search_conn(case, "127.0.0.1", port)).await;
    }
    search_auth(&f, &c).await;
    search_tunnel(&f, &c).await;
}

/// bulk 写入的文档数，超过默认的 max_result_window（1 万）。
const SEARCH_DOCS: u64 = 12_000;

fn rule(field: &str, ty: &str, op: QueryOp, value: &str, nested: Option<&str>) -> Rule {
    Rule {
        field: field.into(),
        ty: ty.into(),
        op,
        value: value.into(),
        value2: String::new(),
        nested: nested.map(str::to_string),
    }
}

fn filter(rules: Vec<Rule>) -> Filter {
    Filter {
        nodes: rules
            .into_iter()
            .map(|rule| QueryNode::Rule {
                join: Default::default(),
                rule,
            })
            .collect(),
        ..Default::default()
    }
}

fn console_call(method: &str, path: &str, body: Option<&str>) -> ConsoleCall {
    ConsoleCall {
        id: rain_data::util::new_id(),
        method: method.into(),
        path: path.into(),
        body: body.map(str::to_string),
        ndjson: false,
    }
}

/// 每个容器都跑一遍：测试连接、版本和功能、映射、类型往返、分页、条件、编辑冲突、控制台、只读、SQL / PPL。
async fn search_exercise(f: &Fixture, case: &SearchCase, conn: Connection) {
    let svc = case.service;
    let r = f
        .conns
        .test(SaveConnReq {
            conn: conn.clone(),
            clear_password: false,
        })
        .await
        .unwrap_or_else(|e| panic!("{svc}: {e}"));
    assert!(
        r.server_version.starts_with(case.label),
        "{svc}: {}",
        r.server_version
    );
    let warnings: Vec<&str> = r.warnings.iter().map(|m| m.i18n).collect();
    assert_eq!(
        warnings.contains(&"search.warn.noPit"),
        !case.pit,
        "{svc}: {warnings:?}"
    );
    assert!(!warnings.contains(&"search.warn.kindMismatch"), "{svc}");

    let id = f.save(conn.clone());
    let info = f.pool.open(&id, None).await.unwrap();
    let s = info.search.expect("搜索引擎的连接信息");
    assert_eq!(s.distribution.kind(), case.kind, "{svc}");
    let feat = &s.features;
    assert_eq!(
        (feat.pit, feat.sql, feat.ppl, feat.esql),
        (case.pit, case.sql, case.ppl, case.esql),
        "{svc}: {feat:?}"
    );
    let sp = f.pool.search();

    // 建索引：2 个分片，覆盖常用的字段类型。
    let _ = sp.exec(&id, "DELETE", "/rd_items", None).await;
    sp.exec(
        &id,
        "PUT",
        "/rd_items",
        Some(json!({
            "settings": { "number_of_shards": 2, "number_of_replicas": 0 },
            "mappings": { "properties": {
                "tag": { "type": "keyword" },
                "title": { "type": "text", "fields": { "keyword": { "type": "keyword" } } },
                "body": { "type": "text" },
                "at": { "type": "date" },
                "n": { "type": "long" },
                "price": { "type": "double" },
                "ok": { "type": "boolean" },
                "loc": { "type": "geo_point" },
                "items": { "type": "nested", "properties": {
                    "sku": { "type": "keyword" },
                    "qty": { "type": "integer" }
                } }
            } }
        })),
    )
    .await
    .unwrap_or_else(|e| panic!("{svc}: {e}"));

    let mut bulk = String::new();
    for i in 0..SEARCH_DOCS {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_id\":\"d{i}\"}}}}\n{{\"tag\":\"t{}\",\"title\":\"item {i}\",\"n\":{i},\"ok\":{}}}\n",
            i % 3,
            i % 2 == 0
        ));
    }
    let v = sp
        .exec(
            &id,
            "POST",
            "/rd_items/_bulk?refresh=true",
            Some(Value::String(bulk)),
        )
        .await
        .unwrap();
    assert_eq!(v["errors"], false, "{svc}: bulk 有失败的项");

    // 类型往返：中文、emoji、日期、大整数、小数、布尔、坐标、nested 数组读出来不变。
    let full = json!({
        "tag": "标签",
        "title": "Hello 世界 😀",
        "at": "2026-12-10T08:30:00.123Z",
        "n": 9_007_199_254_740_991i64,
        "price": 12.5,
        "ok": true,
        "loc": { "lat": 31.23, "lon": 121.47 },
        "items": [{ "sku": "a", "qty": 1 }, { "sku": "b", "qty": 2 }]
    });
    sp.exec(
        &id,
        "PUT",
        "/rd_items/_doc/full?refresh=true",
        Some(full.clone()),
    )
    .await
    .unwrap();
    let got = sp.get(&id, "/rd_items/_doc/full").await.unwrap();
    assert_eq!(got["_source"], full, "{svc}");
    let total = SEARCH_DOCS + 1;

    let m = sp.mapping(&id, "rd_items", true).await.unwrap();
    let field = |path: &str| {
        m.fields
            .iter()
            .find(|x| x.path == path)
            .unwrap_or_else(|| panic!("{svc}: 映射里没有 {path}"))
    };
    assert_eq!(field("title").sort_field.as_deref(), Some("title.keyword"));
    assert_eq!(field("body").sort_field, None);
    assert_eq!(field("n").sort_field.as_deref(), Some("n"));
    let items = field("items");
    assert_eq!(items.ty, "nested");
    assert!(items.children.iter().any(|x| x.path == "items.sku"));

    let list = sp.indices(&id).await.unwrap();
    let idx = list
        .indices
        .iter()
        .find(|i| i.name == "rd_items")
        .unwrap_or_else(|| panic!("{svc}: 索引列表里没有 rd_items"));
    // _cat 的文档数包含 nested 的子文档（full 里有两个）。
    assert_eq!(
        (idx.status.as_str(), idx.docs),
        ("open", Some(total + 2)),
        "{svc}"
    );

    // 分页：有 PIT 时用 search_after 翻完全部且不重复；没有时翻到结果窗口上限后报错。
    let req = DocsReq {
        browse: format!("it-{svc}"),
        index: "rd_items".into(),
        query: None,
        filter: Filter::default(),
        sort: vec![],
        source: vec![],
        size: 1000,
        after: None,
        from: 0,
        exact: false,
        fresh: false,
    };
    let first = sp.docs(&id, req.clone()).await.unwrap();
    assert_eq!(first.pit, case.pit, "{svc}");
    assert_eq!((first.total, first.exact), (10_000, false), "{svc}");
    let mut seen = std::collections::HashSet::new();
    let mut fetched = 0u64;
    if case.pit {
        let mut page = first;
        loop {
            fetched += page.hits.len() as u64;
            seen.extend(page.hits.iter().map(|h| h["_id"].to_string()));
            let Some(next) = page.next else { break };
            page = sp
                .docs(
                    &id,
                    DocsReq {
                        after: Some(next),
                        ..req.clone()
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!((fetched, seen.len() as u64), (total, total), "{svc}");
    } else {
        assert_eq!(first.window, Some(10_000), "{svc}");
        let mut from = 0;
        while from < 10_000 {
            let page = sp
                .docs(
                    &id,
                    DocsReq {
                        from,
                        ..req.clone()
                    },
                )
                .await
                .unwrap();
            fetched += page.hits.len() as u64;
            seen.extend(page.hits.iter().map(|h| h["_id"].to_string()));
            from += 1000;
        }
        assert_eq!((fetched, seen.len() as u64), (10_000, 10_000), "{svc}");
        let err = sp
            .docs(
                &id,
                DocsReq {
                    from: 10_000,
                    ..req.clone()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, rain_data::error::SEARCH_WINDOW.0, "{svc}: {err}");
    }
    sp.docs_close(&id, &req.browse);

    let exact = sp
        .docs(
            &id,
            DocsReq {
                browse: format!("it-{svc}-exact"),
                exact: true,
                size: 1,
                sort: vec![SortKey {
                    field: "n".into(),
                    desc: true,
                }],
                ..req.clone()
            },
        )
        .await
        .unwrap();
    assert_eq!((exact.total, exact.exact), (total, true), "{svc}");
    assert_eq!(exact.hits[0]["_id"], "full", "{svc}");
    sp.docs_close(&id, &format!("it-{svc}-exact"));

    // 条件：keyword 等于、nested 字段、快速搜索。
    let count = |flt: Filter| sp.count(&id, "rd_items", None, flt);
    assert_eq!(
        count(filter(vec![rule(
            "tag",
            "keyword",
            QueryOp::Eq,
            "t1",
            None
        )]))
        .await
        .unwrap(),
        SEARCH_DOCS / 3,
        "{svc}"
    );
    assert_eq!(
        count(filter(vec![rule(
            "items.sku",
            "keyword",
            QueryOp::Eq,
            "b",
            Some("items")
        )]))
        .await
        .unwrap(),
        1,
        "{svc}"
    );
    assert_eq!(
        count(filter(vec![Rule {
            value2: "19".into(),
            ..rule("n", "long", QueryOp::Between, "10", None)
        }]))
        .await
        .unwrap(),
        10,
        "{svc}"
    );
    assert_eq!(
        count(Filter {
            text: "title:hello".into(),
            ..Default::default()
        })
        .await
        .unwrap(),
        1,
        "{svc}"
    );

    // 编辑冲突：按读到的 _seq_no / _primary_term 保存一次成功，再用旧的保存时冲突。
    let (seq, term) = (got["_seq_no"].clone(), got["_primary_term"].clone());
    let path = format!("/rd_items/_doc/full?if_seq_no={seq}&if_primary_term={term}&refresh=true");
    let mut changed = full.clone();
    changed["price"] = json!(13.5);
    sp.exec(&id, "PUT", &path, Some(changed.clone()))
        .await
        .unwrap();
    let err = sp.exec(&id, "PUT", &path, Some(changed)).await.unwrap_err();
    // 编辑窗口用原文读写，超过 2^53 的整数不变。
    let raw = "{\n  \"big_num\": 9007199254740993,\n  \"n\": 1\n}";
    sp.exec_text(&id, "PUT", "/rd_items/_doc/raw?refresh=true", raw.into())
        .await
        .unwrap();
    let doc = sp.doc_source(&id, "/rd_items/_doc/raw").await.unwrap();
    assert!(
        doc.source.contains("9007199254740993") && doc.seq_no.is_some(),
        "{doc:?}"
    );
    sp.exec(&id, "DELETE", "/rd_items/_doc/raw?refresh=true", None)
        .await
        .unwrap();
    assert_eq!(
        err.code,
        rain_data::error::SEARCH_CONFLICT.0,
        "{svc}: {err}"
    );

    // 控制台：一次拆出多个请求，按顺序执行，404 也返回结果。
    let text = "GET /rd_items/_count\n\n\
                POST /rd_items/_search\n{ \"size\": 1, \"query\": { \"term\": { \"tag\": \"t2\" } } }\n\n\
                DELETE /rd_items_missing\n";
    let reqs = rain_data::core::search::console::split(text);
    assert_eq!(
        reqs.iter().map(|r| r.read).collect::<Vec<_>>(),
        [true, true, false],
        "{svc}"
    );
    let mut statuses = Vec::new();
    for r in &reqs {
        let res = sp
            .request(
                &id,
                ConsoleCall {
                    id: rain_data::util::new_id(),
                    method: r.method.clone(),
                    path: r.path.clone(),
                    body: r.body.clone(),
                    ndjson: r.ndjson,
                },
            )
            .await
            .unwrap();
        statuses.push(res.status);
        if r.path == "/rd_items/_count" {
            let v: Value = serde_json::from_str(&res.body).unwrap();
            assert_eq!(v["count"], total, "{svc}");
        }
    }
    assert_eq!(statuses, [200, 200, 404], "{svc}");

    // SQL、ES|QL、PPL：功能打开时能执行。
    let mut extra = Vec::new();
    if case.sql {
        let path = match case.kind {
            DbKind::Opensearch => "/_plugins/_sql",
            _ => "/_sql?format=json",
        };
        extra.push((path, r#"{"query":"SELECT COUNT(*) FROM rd_items"}"#));
    }
    if case.ppl {
        extra.push((
            "/_plugins/_ppl",
            r#"{"query":"source=rd_items | stats count()"}"#,
        ));
    }
    if case.esql {
        extra.push((
            "/_query",
            r#"{"query":"FROM rd_items | STATS c = COUNT(*)"}"#,
        ));
    }
    for (path, body) in extra {
        let res = sp
            .request(&id, console_call("POST", path, Some(body)))
            .await
            .unwrap();
        assert_eq!(res.status, 200, "{svc} {path}: {}", res.body);
        assert!(
            res.body.contains(&total.to_string()),
            "{svc} {path}: {}",
            res.body
        );
    }

    // 导出导入：全部文档导出成 NDJSON（超过结果窗口，没有 PIT 时用 scroll），导入新索引后数量一致；
    // 只新建时 ID 都已存在，全部失败；按条件导出 CSV。
    std::fs::create_dir_all(&f.dir).unwrap();
    let tasks = Tasks::default();
    let nd = f.dir.join(format!("{svc}-docs.ndjson"));
    let export_req = DocExportReq {
        index: "rd_items".into(),
        query: None,
        filter: Filter::default(),
        sort: vec![],
        fields: vec![],
        with_id: true,
        format: DocFormat::Ndjson,
        path: nd.display().to_string(),
    };
    let g = tasks.start("export").unwrap();
    let r = sp
        .export_docs(&id, &g.ctl, &export_req, Channel::new(|_| Ok(())))
        .await
        .unwrap_or_else(|e| panic!("{svc}: {e}"));
    drop(g);
    assert_eq!((r.docs, r.cancelled), (total, false), "{svc}");
    let text = std::fs::read_to_string(&nd).unwrap();
    assert_eq!(text.lines().count() as u64, total, "{svc}");
    let line = text.lines().find(|l| l.contains("\"full\"")).unwrap();
    let v: Value = serde_json::from_str(line).unwrap();
    assert_eq!(
        (&v["_id"], &v["tag"]),
        (&json!("full"), &json!("标签")),
        "{svc}"
    );

    let _ = sp.exec(&id, "DELETE", "/rd_copy", None).await;
    let import_req = DocImportReq {
        index: "rd_copy".into(),
        path: nd.display().to_string(),
        source: SourceOptions {
            format: ImportFormat::Json,
            ..Default::default()
        },
        action: BulkAction::Index,
        batch_size: 5000,
        infer: false,
        stop_on_error: false,
    };
    let g = tasks.start("import").unwrap();
    let r = sp
        .import_docs(&id, &g.ctl, &import_req, Channel::new(|_| Ok(())))
        .await
        .unwrap_or_else(|e| panic!("{svc}: {e}"));
    drop(g);
    assert_eq!(
        (r.read, r.ok, r.failed),
        (total, total, 0),
        "{svc}: {:?}",
        r.errors
    );
    assert_eq!(
        sp.count(&id, "rd_copy", None, Filter::default())
            .await
            .unwrap(),
        total,
        "{svc}"
    );
    let got = sp.get(&id, "/rd_copy/_doc/full").await.unwrap();
    assert_eq!(got["_source"]["items"], full["items"], "{svc}");

    let g = tasks.start("import").unwrap();
    let r = sp
        .import_docs(
            &id,
            &g.ctl,
            &DocImportReq {
                action: BulkAction::Create,
                ..import_req.clone()
            },
            Channel::new(|_| Ok(())),
        )
        .await
        .unwrap();
    drop(g);
    assert_eq!((r.ok, r.failed), (0, total), "{svc}");
    assert!(
        r.errors[0].reason.contains("version_conflict"),
        "{svc}: {}",
        r.errors[0].reason
    );

    let csv = f.dir.join(format!("{svc}-docs.csv"));
    let g = tasks.start("export").unwrap();
    let r = sp
        .export_docs(
            &id,
            &g.ctl,
            &DocExportReq {
                filter: filter(vec![rule("tag", "keyword", QueryOp::Eq, "t1", None)]),
                fields: vec!["n".into(), "tag".into()],
                format: DocFormat::Csv,
                path: csv.display().to_string(),
                ..export_req.clone()
            },
            Channel::new(|_| Ok(())),
        )
        .await
        .unwrap();
    drop(g);
    assert_eq!(r.docs, SEARCH_DOCS / 3, "{svc}");
    let text = std::fs::read_to_string(&csv).unwrap();
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    assert_eq!(lines.next(), Some("_id,n,tag"), "{svc}");
    assert!(lines.all(|l| l.ends_with(",t1")), "{svc}");
    sp.exec(&id, "DELETE", "/rd_copy", None).await.unwrap();

    // 只读连接：控制台和写入接口都拒绝写请求，查询照常。
    let ro = f.save(Connection {
        name: format!("search-{svc}-ro"),
        read_only: true,
        ..conn.clone()
    });
    f.pool.open(&ro, None).await.unwrap();
    let err = sp
        .request(&ro, console_call("DELETE", "/rd_items", None))
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::READ_ONLY.0, "{svc}");
    let err = sp
        .exec(&ro, "PUT", "/rd_items/_doc/x", Some(json!({ "n": 1 })))
        .await
        .unwrap_err();
    assert_eq!(err.code, rain_data::error::READ_ONLY.0, "{svc}");
    let g = tasks.start("import").unwrap();
    let err = sp
        .import_docs(&ro, &g.ctl, &import_req, Channel::new(|_| Ok(())))
        .await
        .unwrap_err();
    drop(g);
    assert_eq!(err.code, rain_data::error::READ_ONLY.0, "{svc}");
    let res = sp
        .request(
            &ro,
            console_call("POST", "/rd_items/_search", Some(r#"{"size":0}"#)),
        )
        .await
        .unwrap();
    assert_eq!(res.status, 200, "{svc}");
    f.pool.close(&ro);

    sp.exec(&id, "DELETE", "/rd_items", None).await.unwrap();
    f.pool.close(&id);
}

/// 认证和证书：密码错误、ES 的 API Key、校验 CA 和主机名、HTTPS 服务器用 HTTP 连不上、类型不一致的提示。
async fn search_auth(f: &Fixture, c: &Containers) {
    let es8 = &SEARCH_CASES[0];
    let port = c.port("es8", "9200");
    let base = search_conn(es8, "127.0.0.1", port);

    let bad = f.save(Connection {
        password: "wrong".into(),
        ..base.clone()
    });
    assert!(f.pool.open(&bad, None).await.is_err(), "密码错误应连不上");
    let plain = f.save(Connection {
        ssl: SslConfig {
            mode: SslMode::Disable,
            ..Default::default()
        },
        ..base.clone()
    });
    assert!(
        f.pool.open(&plain, None).await.is_err(),
        "HTTPS 服务器用 HTTP 应连不上"
    );

    let id = f.save(base.clone());
    f.pool.open(&id, None).await.unwrap();
    let key = f
        .pool
        .search()
        .exec(
            &id,
            "POST",
            "/_security/api_key",
            Some(json!({ "name": "rain-data-it" })),
        )
        .await
        .unwrap();
    f.pool.close(&id);
    let api = f.save(Connection {
        user: String::new(),
        password: key["encoded"].as_str().unwrap().into(),
        search: SearchConfig {
            auth: SearchAuth::ApiKey,
            ..Default::default()
        },
        ..base.clone()
    });
    f.pool.open(&api, None).await.unwrap();
    assert!(f.pool.search().indices(&api).await.is_ok());
    f.pool.close(&api);

    std::fs::create_dir_all(&f.dir).unwrap();
    let ca = f.dir.join("es8_ca.crt");
    let out = c
        .compose(&[
            "cp",
            "es8:/usr/share/elasticsearch/config/certs/http_ca.crt",
            &ca.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let verified = f.save(Connection {
        ssl: SslConfig {
            mode: SslMode::VerifyFull,
            ca_file: ca.display().to_string(),
            ..Default::default()
        },
        ..base.clone()
    });
    f.pool.open(&verified, None).await.unwrap();
    f.pool.close(&verified);
    // 系统根证书不认自签的 CA。
    let untrusted = f.save(Connection {
        ssl: SslConfig {
            mode: SslMode::VerifyCa,
            ..Default::default()
        },
        ..base.clone()
    });
    assert!(f.pool.open(&untrusted, None).await.is_err());

    // OSS 服务器配成 OpenSearch 类型：能连上，但提示类型不一致。
    let oss = &SEARCH_CASES[2];
    let r = f
        .conns
        .test(SaveConnReq {
            conn: Connection {
                kind: DbKind::Opensearch,
                ..search_conn(oss, "127.0.0.1", c.port("es7oss", "9200"))
            },
            clear_password: false,
        })
        .await
        .unwrap();
    assert!(
        r.warnings
            .iter()
            .any(|m| m.i18n == "search.warn.kindMismatch"),
        "{:?}",
        r.warnings.iter().map(|m| m.i18n).collect::<Vec<_>>()
    );
}

/// SSH 隧道：HTTP 和 HTTPS 都能经隧道连接；校验主机名时用隧道主机看到的名字（es8）。
async fn search_tunnel(f: &Fixture, c: &Containers) {
    let ssh_port = c.port("ssh", "22");
    let ssh_id = f.ssh(ssh_host(ssh_port), vec![]);
    let es7 = f.save(Connection {
        ssh_id: ssh_id.clone(),
        ..search_conn(&SEARCH_CASES[1], "es7", 9200)
    });
    f.pool.open(&es7, None).await.unwrap();
    assert!(f.pool.search().indices(&es7).await.is_ok());
    f.pool.close(&es7);

    let ca = f.dir.join("es8_ca.crt");
    let es8 = f.save(Connection {
        ssh_id,
        ssl: SslConfig {
            mode: SslMode::VerifyFull,
            ca_file: ca.display().to_string(),
            ..Default::default()
        },
        ..search_conn(&SEARCH_CASES[0], "es8", 9200)
    });
    let info = f.pool.open(&es8, None).await.unwrap();
    assert!(info.server_version.starts_with("Elasticsearch 8."));
    f.pool.close(&es8);
}
