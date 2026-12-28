//! 性能测试，统计每一步的耗时和堆内存峰值：
//! - `data_sync_million_rows`：百万行表的数据同步；
//! - `large_workloads`：十万行的查询结果、百万行表的分页 / 计数 / 导出、千张表的库、上 GB 的 SQL 文件；
//! - `bulk_inserts`：查询标签里十万条单行 INSERT 逐条执行和批量执行的耗时；
//! - `oracle_workloads`：以上几项在 Oracle 上的耗时。
//!
//! 耗时较长，设置环境变量 RAIN_DATA_PERF 时才运行，建议用 release 编译：
//! `RAIN_DATA_PERF=1 cargo test --release --test perf -- --nocapture`，只跑一项时在后面加测试名。
//! - RAIN_DATA_PERF_ROWS：大表的行数（默认 1000000，取 200 的整数倍）；
//! - RAIN_DATA_PERF_TABLES：千张表的库里的表数（默认 1000）；
//! - RAIN_DATA_PERF_SQL_MB：SQL 文件的大小（默认 1024 MB）；
//! - RAIN_DATA_PERF_STMTS：批量执行的 INSERT 条数（默认 100000）；
//! - RAIN_DATA_PERF_DIR：SQLite 文件、SQL 文件和导出文件放在哪里（默认系统临时目录）。
//!
//! MySQL 和 PostgreSQL 用 tests/docker 里的容器，没有 docker 或设置了 RAIN_DATA_SKIP_DOCKER 时只测 SQLite。
//! Oracle 需要 Instant Client，环境变量和 tests/oracle/flow.rs 一样，找不到客户端库时跳过；堆内存不含客户端库自己占用的。

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rain_data::core::db::{Collect, DbKind, ObjectKind, OracleOptions, oracle};
use rain_data::core::redis::Bytes;
use rain_data::core::ssh::known_hosts::HostKeyStore;
use rain_data::core::sync::diff::DiffStatus;
use rain_data::events::NoopSink;
use rain_data::model::{Connection, SaveConnReq};
use rain_data::secrets::{MemoryBackend, Secrets};
use rain_data::service::conn::ConnService;
use rain_data::service::data_sync::{self, CompareResult, DataSyncs, ExecReq, RunResult};
use rain_data::service::export::{self, ExportReq};
use rain_data::service::hostkey::HostKeyService;
use rain_data::service::kv::{ScanReq, ZsetQuery};
use rain_data::service::pool::{DbPool, Tab};
use rain_data::service::query::{BulkOpts, PageReq, QueryService};
use rain_data::service::schema_sync;
use rain_data::service::sqlfile::{self, RunFileReq};
use rain_data::service::task::Tasks;
use rain_data::service::tunnel::TunnelService;
use rain_data::store::ConnStore;
use serde_json::Value;
use tauri::ipc::{Channel, InvokeResponseBody};

const COMPOSE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/docker/compose.yaml");
/// 每一步堆内存峰值的上限：比较和执行都是流式的，峰值不应随行数增长（检查互换唯一值的布隆过滤器固定占 16 MB）。
const PEAK_LIMIT: usize = 64 << 20;

/// 统计当前和峰值的堆内存。
struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(n: usize) {
    let now = CURRENT.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            grow(new_size);
        }
        p
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// 一步的耗时和这一步里比开始时多出来的堆内存峰值。
struct Measured<T> {
    value: T,
    elapsed: Duration,
    peak: usize,
}

async fn measure<T>(f: impl Future<Output = T>) -> Measured<T> {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let started = Instant::now();
    let value = f.await;
    let elapsed = started.elapsed();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    Measured {
        value,
        elapsed,
        peak,
    }
}

fn mb(n: usize) -> f64 {
    n as f64 / (1 << 20) as f64
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.replace('_', "").parse().ok())
        .unwrap_or(default)
}

fn perf_enabled() -> bool {
    if std::env::var_os("RAIN_DATA_PERF").is_none() {
        eprintln!("没有设置 RAIN_DATA_PERF，跳过性能测试");
        return false;
    }
    true
}

/// 两个测试都要启动和删除同一组容器，不能同时进行。
static DOCKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    pool: Arc<DbPool>,
    conns: Arc<ConnService>,
    dir: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let base = std::env::var_os("RAIN_DATA_PERF_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("rdata-perf-{}", rain_data::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host_keys = HostKeyService::new(
            HostKeyStore::new(dir.join("known_hosts"), vec![]),
            Arc::new(NoopSink),
        );
        let conns = Arc::new(ConnService::new(
            ConnStore::new(dir.join("connections.json")),
            dir.join("ssh.json"),
            Secrets::new(Box::new(MemoryBackend::default())),
            Arc::new(NoopSink),
            TunnelService::new(host_keys),
        ));
        Fixture {
            pool: DbPool::new(conns.clone()),
            conns,
            dir,
        }
    }

    async fn add(&self, conn: Connection) -> String {
        let id = self
            .conns
            .save(SaveConnReq {
                conn,
                clear_password: false,
            })
            .unwrap()
            .conn
            .id;
        self.pool.open(&id, None).await.unwrap();
        id
    }

    /// 依次执行语句，出错时测试失败。
    async fn exec(&self, id: &str, database: &str, stmts: &[String]) {
        let mut s = self.pool.temp_session(id, database).await.unwrap();
        for sql in stmts {
            s.execute(sql, &mut Collect::default())
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        }
        s.close().await;
    }

    /// 关闭连接后删除它们的 SQLite 文件。Windows 上文件被打开时删不掉，会话是在后台关闭的，所以要重试。
    async fn remove_files(&self, ids: &[String], files: &[&str]) {
        for id in ids {
            self.pool.close(id);
        }
        for name in files {
            let path = self.dir.join(name);
            for _ in 0..50 {
                if std::fs::remove_file(&path).is_ok() || !path.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 比较的一侧。
#[derive(Clone, Copy)]
struct End<'a> {
    id: &'a str,
    database: &'a str,
    schema: &'a str,
}

/// 建表并写入 1..=n 行的语句；table 是带库名或模式名的表名。
fn create_sql(kind: DbKind, table: &str, n: u64) -> Vec<String> {
    match kind {
        DbKind::Mysql => vec![
            format!(
                "CREATE TABLE {table} (id BIGINT PRIMARY KEY, code VARCHAR(20) NOT NULL, qty INT NOT NULL, price DECIMAL(12,2), \
                 created DATETIME, note VARCHAR(200), UNIQUE KEY uq_code (code))"
            ),
            "SET SESSION cte_max_recursion_depth = 100000000".into(),
            format!(
                "INSERT INTO {table} WITH RECURSIVE seq (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < {n}) \
                 SELECT n, CONCAT('C', LPAD(n, 9, '0')), n % 1000, (n % 100000) / 100, \
                 TIMESTAMP '2024-01-01 00:00:00' + INTERVAL n SECOND, CONCAT('note ', n, ' ', REPEAT('x', 50)) FROM seq"
            ),
        ],
        DbKind::Postgres => vec![
            format!(
                "CREATE TABLE {table} (id BIGINT PRIMARY KEY, code VARCHAR(20) NOT NULL UNIQUE, qty INT NOT NULL, \
                 price NUMERIC(12,2), created TIMESTAMP, note VARCHAR(200))"
            ),
            format!(
                "INSERT INTO {table} SELECT n, 'C' || lpad(n::text, 9, '0'), n % 1000, (n % 100000) / 100.0, \
                 TIMESTAMP '2024-01-01' + n * INTERVAL '1 second', 'note ' || n || ' ' || repeat('x', 50) \
                 FROM generate_series(1, {n}) n"
            ),
        ],
        DbKind::Oracle => vec![
            format!(
                "CREATE TABLE {table} (id NUMBER(19) PRIMARY KEY, code VARCHAR2(20) NOT NULL UNIQUE, qty NUMBER(10) NOT NULL, \
                 price NUMBER(12,2), created DATE, note VARCHAR2(200))"
            ),
            format!(
                "INSERT INTO {table} SELECT n, 'C' || LPAD(n, 9, '0'), MOD(n, 1000), MOD(n, 100000) / 100, \
                 DATE '2024-01-01' + n / 86400, 'note ' || n || ' ' || RPAD('x', 50, 'x') \
                 FROM (SELECT (a.l - 1) * 1000 + b.l n FROM (SELECT LEVEL l FROM dual CONNECT BY LEVEL <= {}) a, \
                 (SELECT LEVEL l FROM dual CONNECT BY LEVEL <= 1000) b) WHERE n <= {n}",
                n.div_ceil(1000)
            ),
        ],
        _ => vec![
            format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, code VARCHAR(20) NOT NULL UNIQUE, qty INT NOT NULL, \
                 price DECIMAL(12,2), created DATETIME, note VARCHAR(200))"
            ),
            format!(
                "INSERT INTO {table} WITH RECURSIVE seq (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < {n}) \
                 SELECT n, printf('C%09d', n), n % 1000, (n % 100000) / 100.0, \
                 datetime('2024-01-01', '+' || n || ' seconds'), 'note ' || n || ' ' || replace(hex(zeroblob(25)), '0', 'x') FROM seq"
            ),
        ],
    }
}

/// 目标在源的基础上：多出 5000 行（源要删除），每 200 行少一行（要插入），每 100 行改一行（要修改）。
fn diverge_sql(kind: DbKind, table: &str, n: u64) -> Vec<String> {
    let code = match kind {
        DbKind::Mysql => "CONCAT('X', id)",
        _ => "'X' || id",
    };
    let rem = |d: u32| match kind {
        DbKind::Oracle => format!("MOD(id, {d})"),
        _ => format!("id % {d}"),
    };
    vec![
        format!(
            "INSERT INTO {table} SELECT id + {n}, {code}, qty, price, created, note FROM {table} WHERE id <= 5000"
        ),
        format!("DELETE FROM {table} WHERE id <= {n} AND {} = 0", rem(200)),
        format!(
            "UPDATE {table} SET note = 'changed' WHERE id <= {n} AND {} = 1",
            rem(100)
        ),
    ]
}

fn analyze_sql(kind: DbKind, table: &str) -> Vec<String> {
    match kind {
        DbKind::Mysql => vec![format!("ANALYZE TABLE {table}")],
        DbKind::Postgres => vec![format!("ANALYZE {table}")],
        DbKind::Oracle => {
            let (owner, name) = table.split_once('.').unwrap();
            vec![format!(
                "BEGIN DBMS_STATS.GATHER_TABLE_STATS('{owner}', '{name}'); END;"
            )]
        }
        _ => vec![],
    }
}

async fn compare(
    f: &Fixture,
    syncs: &DataSyncs,
    id: &str,
    s: End<'_>,
    t: End<'_>,
) -> Measured<CompareResult> {
    let tasks = Tasks::default();
    let g = tasks.start("perf").unwrap();
    let req: data_sync::CompareReq = serde_json::from_value(serde_json::json!({
        "source": { "connId": s.id, "database": s.database, "schema": s.schema },
        "target": { "connId": t.id, "database": t.database, "schema": t.schema },
        "tables": [{ "source": "big", "target": "big" }],
    }))
    .unwrap();
    let m = measure(data_sync::compare(
        syncs,
        &f.pool,
        &g.ctl,
        id,
        &req,
        Channel::new(|_| Ok(())),
    ))
    .await;
    Measured {
        value: m.value.unwrap(),
        elapsed: m.elapsed,
        peak: m.peak,
    }
}

async fn run(f: &Fixture, syncs: &DataSyncs, id: &str) -> Measured<RunResult> {
    let tasks = Tasks::default();
    let g = tasks.start("perf").unwrap();
    let req: ExecReq = serde_json::from_value(serde_json::json!({
        "tables": [{ "index": 0, "insert": true, "update": true, "delete": true }],
        "options": { "transaction": true },
    }))
    .unwrap();
    let m = measure(data_sync::run(
        syncs,
        &f.pool,
        &g.ctl,
        id,
        &req,
        Channel::new(|_| Ok(())),
    ))
    .await;
    Measured {
        value: m.value.unwrap(),
        elapsed: m.elapsed,
        peak: m.peak,
    }
}

/// 比较一次，检查行数，打印并检查内存峰值。step 同时作为比较结果的 ID；expect 是相同、插入、修改、删除的行数。
async fn compare_step(
    f: &Fixture,
    syncs: &DataSyncs,
    kind: DbKind,
    step: &str,
    ends: (End<'_>, End<'_>),
    expect: [u64; 4],
) {
    let m = compare(f, syncs, step, ends.0, ends.1).await;
    let t = &m.value.tables[0];
    assert!(t.error.is_none(), "{kind:?} {step}: {:?}", t.error);
    assert_eq!(
        [t.same, t.insert, t.update, t.delete],
        expect,
        "{kind:?} {step}"
    );
    report(kind, &format!("比较 {step}"), &m);
}

async fn run_step(f: &Fixture, syncs: &DataSyncs, kind: DbKind, step: &str, expect: [u64; 3]) {
    let m = run(f, syncs, step).await;
    let r = &m.value;
    assert_eq!((r.errors, r.rolled_back), (0, false), "{kind:?} {step}");
    assert_eq!([r.insert, r.update, r.delete], expect, "{kind:?} {step}");
    report(kind, &format!("执行 {step}"), &m);
    syncs.close(step);
}

fn report<T>(kind: DbKind, step: &str, m: &Measured<T>) {
    eprintln!(
        "[perf] {kind:?} {step}: {:.1}s，堆内存峰值 +{:.1} MB",
        m.elapsed.as_secs_f64(),
        mb(m.peak)
    );
    assert!(
        m.peak < PEAK_LIMIT,
        "{kind:?} {step}：堆内存峰值 {:.1} MB 超过 {:.0} MB",
        mb(m.peak),
        mb(PEAK_LIMIT)
    );
}

/// 一种数据库的完整流程：少量分散的差异、目标为空时全部插入、每一行都要修改，每种情况比较、同步后再比较。
async fn data_sync_perf(f: &Fixture, kind: DbKind, s: End<'_>, t: End<'_>, setup_db: &str, n: u64) {
    let qualified = |e: End| match kind {
        DbKind::Mysql => format!("{}.big", e.database),
        DbKind::Postgres => format!("{}.big", e.schema),
        DbKind::Oracle => kind.qualified(e.database, "", "big"),
        _ => "big".to_string(),
    };
    let (st, tt) = (qualified(s), qualified(t));
    let started = Instant::now();
    for (e, table, extra) in [(s, &st, false), (t, &tt, true)] {
        let mut stmts = match kind {
            DbKind::Sqlite => vec!["DROP TABLE IF EXISTS big".into()],
            _ => reset_sql(kind, e),
        };
        stmts.extend(create_sql(kind, table, n));
        if extra {
            stmts.extend(diverge_sql(kind, table, n));
        }
        stmts.extend(analyze_sql(kind, table));
        let db = if setup_db.is_empty() {
            e.database
        } else {
            setup_db
        };
        f.exec(e.id, db, &stmts).await;
    }
    eprintln!(
        "[perf] {kind:?} 准备 {n} 行的两张表：{:.1}s",
        started.elapsed().as_secs_f64()
    );

    let syncs = DataSyncs::new(f.dir.join(format!("data-sync-{kind:?}")));
    let (insert, update, delete) = (n / 200, n / 100, 5000);
    // 少量分散的差异 → 同步后全部相同。
    compare_step(
        f,
        &syncs,
        kind,
        "scattered",
        (s, t),
        [n - insert - update, insert, update, delete],
    )
    .await;
    run_step(f, &syncs, kind, "scattered", [insert, update, delete]).await;
    compare_step(f, &syncs, kind, "same", (s, t), [n, 0, 0, 0]).await;
    syncs.close("same");

    // 目标为空 → 全部插入。
    let db = if setup_db.is_empty() {
        t.database
    } else {
        setup_db
    };
    f.exec(t.id, db, &[format!("DELETE FROM {tt}")]).await;
    compare_step(f, &syncs, kind, "empty", (s, t), [0, n, 0, 0]).await;
    run_step(f, &syncs, kind, "empty", [n, 0, 0]).await;
    compare_step(f, &syncs, kind, "filled", (s, t), [n, 0, 0, 0]).await;
    syncs.close("filled");

    // 每一行的唯一列都不同 → 全部修改，同时检查互换唯一值。
    let code = match kind {
        DbKind::Mysql => "CONCAT('Z', id)",
        _ => "'Z' || id",
    };
    f.exec(
        t.id,
        db,
        &[format!("UPDATE {tt} SET code = {code}, note = 'changed'")],
    )
    .await;
    compare_step(f, &syncs, kind, "updated", (s, t), [0, 0, n, 0]).await;
    run_step(f, &syncs, kind, "updated", [0, n, 0]).await;
    compare_step(f, &syncs, kind, "restored", (s, t), [n, 0, 0, 0]).await;
    syncs.close("restored");
}

fn compose(args: &[&str]) -> Command {
    let mut c = Command::new("docker");
    c.args(["compose", "-f", COMPOSE]).args(args);
    c
}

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

/// 离开作用域时（包括测试失败）删除容器。里面是项目名、profile 等放在子命令前面的参数。
struct Containers(&'static [&'static str]);

impl Containers {
    fn up() -> Containers {
        Self::up_services(&["mysql", "postgres"])
    }

    fn up_services(services: &[&str]) -> Containers {
        Self::up_in(&[], services)
    }

    fn up_in(project: &'static [&'static str], services: &[&str]) -> Containers {
        let mut args = [project, &["up", "-d", "--wait"]].concat();
        args.extend_from_slice(services);
        let out = compose(&args).output().expect("无法运行 docker compose");
        assert!(
            out.status.success(),
            "docker compose up 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Containers(project)
    }

    fn port(&self, service: &str, port: &str) -> u16 {
        let out = compose(&[self.0, &["port", service, port]].concat())
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        s.rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("查询 {service} 的端口失败：{s:?}"))
    }
}

impl Drop for Containers {
    fn drop(&mut self) {
        let _ = compose(&[self.0, &["down", "--timeout", "1"]].concat()).output();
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

fn rows_setting() -> u64 {
    env_num("RAIN_DATA_PERF_ROWS", 1_000_000).max(10_000) / 200 * 200
}

fn sqlite_conn(f: &Fixture, name: &str) -> Connection {
    let file = f.dir.join(name);
    rusqlite::Connection::open(&file).unwrap();
    Connection {
        kind: DbKind::Sqlite,
        file: file.display().to_string(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn data_sync_million_rows() {
    if !perf_enabled() {
        return;
    }
    let n = rows_setting();
    let f = Fixture::new();

    let ids = [
        f.add(sqlite_conn(&f, "perf-a.db")).await,
        f.add(sqlite_conn(&f, "perf-b.db")).await,
    ];
    let end = |id, database, schema| End {
        id,
        database,
        schema,
    };
    data_sync_perf(
        &f,
        DbKind::Sqlite,
        end(&ids[0], "main", ""),
        end(&ids[1], "main", ""),
        "",
        n,
    )
    .await;
    f.remove_files(&ids, &["perf-a.db", "perf-b.db"]).await;

    if !docker_available() {
        eprintln!("没有 docker，跳过 MySQL / PostgreSQL");
        return;
    }
    let _docker = DOCKER.lock().await;
    let c = Containers::up();
    let my = f
        .add(server(
            DbKind::Mysql,
            c.port("mysql", "3306"),
            "root",
            "rootpw",
        ))
        .await;
    data_sync_perf(
        &f,
        DbKind::Mysql,
        end(&my, "perf_a", ""),
        end(&my, "perf_b", ""),
        "shop",
        n,
    )
    .await;
    let pg = f
        .add(server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        ))
        .await;
    data_sync_perf(
        &f,
        DbKind::Postgres,
        end(&pg, "shop", "perf_a"),
        end(&pg, "shop", "perf_b"),
        "shop",
        n,
    )
    .await;
    f.pool.close_all();
}

// ---------- 大结果、大表、多表、大文件 ----------

/// 重建 e 所在的库（MySQL）或模式（PostgreSQL）；SQLite 每一项用单独的文件，不用重建。
fn reset_sql(kind: DbKind, e: End<'_>) -> Vec<String> {
    match kind {
        DbKind::Mysql => vec![
            format!("DROP DATABASE IF EXISTS {0}", e.database),
            format!("CREATE DATABASE {0}", e.database),
        ],
        DbKind::Postgres => vec![
            format!("DROP SCHEMA IF EXISTS {0} CASCADE", e.schema),
            format!("CREATE SCHEMA {0}", e.schema),
        ],
        DbKind::Oracle => vec![
            format!("DROP USER IF EXISTS {0} CASCADE", e.database),
            format!(
                "CREATE USER {0} NO AUTHENTICATION QUOTA UNLIMITED ON USERS",
                e.database
            ),
        ],
        _ => vec![],
    }
}

/// 做完一项后删掉库或模式，腾出容器的磁盘空间。
fn drop_sql(kind: DbKind, e: End<'_>) -> Vec<String> {
    match kind {
        DbKind::Mysql => vec![format!("DROP DATABASE IF EXISTS {0}", e.database)],
        DbKind::Postgres => vec![format!("DROP SCHEMA IF EXISTS {0} CASCADE", e.schema)],
        DbKind::Oracle => vec![format!("DROP USER IF EXISTS {0} CASCADE", e.database)],
        _ => vec![],
    }
}

struct QueryOutcome {
    rows: usize,
    truncated: bool,
    error: Option<String>,
}

/// 像前端一样执行查询：每收到一批行先解析 JSON 再确认，直到 finished。bulk 为批量执行。
async fn query_all(
    queries: &Arc<QueryService>,
    tab: &Arc<Tab>,
    sql: &str,
    max_rows: usize,
    bulk: Option<BulkOpts>,
) -> QueryOutcome {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let tx = Mutex::new(Some(tx));
    let rows = Arc::new(AtomicUsize::new(0));
    let truncated = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(None::<String>));
    let (q, id, r, tr, er) = (
        queries.clone(),
        tab.id.clone(),
        rows.clone(),
        truncated.clone(),
        error.clone(),
    );
    let ch = Channel::new(move |body| {
        let InvokeResponseBody::Json(s) = body else {
            return Ok(());
        };
        let v: Value = serde_json::from_str(&s).unwrap();
        match v["type"].as_str() {
            Some("rows") => {
                r.fetch_add(v["rows"].as_array().map_or(0, Vec::len), Ordering::Relaxed);
                q.ack(&id);
            }
            Some("done") if v["truncated"] == true => tr.store(true, Ordering::Relaxed),
            Some("error" | "stmtError") => *er.lock().unwrap() = Some(v["error"].to_string()),
            Some("finished") => {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
            _ => {}
        }
        Ok(())
    });
    queries
        .run(tab.clone(), sql.to_string(), 0, false, bulk, max_rows, ch)
        .unwrap();
    rx.await.unwrap();
    QueryOutcome {
        rows: rows.load(Ordering::Relaxed),
        truncated: truncated.load(Ordering::Relaxed),
        error: error.lock().unwrap().take(),
    }
}

fn page_req(e: End<'_>, table: &str, page: u64, sort: &[(&str, bool)]) -> PageReq {
    serde_json::from_value(serde_json::json!({
        "database": e.database,
        "schema": e.schema,
        "table": table,
        "page": page,
        "pageSize": 1000,
        "sort": sort.iter().map(|(c, desc)| serde_json::json!({ "column": c, "desc": desc })).collect::<Vec<_>>(),
    }))
    .unwrap()
}

/// 百万行表：查询 10 万行结果、翻到第一页和最后一页、按没有索引的列排序、统计行数、导出 CSV 和 Excel。
async fn big_table_perf(
    f: &Fixture,
    queries: &Arc<QueryService>,
    kind: DbKind,
    e: End<'_>,
    setup_db: &str,
    n: u64,
) {
    let db = if setup_db.is_empty() {
        e.database
    } else {
        setup_db
    };
    let table = kind.qualified(e.database, e.schema, "wl_big");
    let started = Instant::now();
    let mut stmts = reset_sql(kind, e);
    stmts.extend(create_sql(kind, &table, n));
    stmts.extend(analyze_sql(kind, &table));
    f.exec(e.id, db, &stmts).await;
    eprintln!(
        "[perf] {kind:?} 准备 {n} 行的表：{:.1}s",
        started.elapsed().as_secs_f64()
    );

    let tab = f.pool.tab_open(e.id, e.database).await.unwrap();
    let limit = 100_000.min(n as usize);
    let m = measure(query_all(
        queries,
        &tab,
        &format!("SELECT * FROM {table}"),
        limit,
        None,
    ))
    .await;
    assert!(m.value.error.is_none(), "{kind:?}: {:?}", m.value.error);
    assert_eq!((m.value.rows, m.value.truncated), (limit, true), "{kind:?}");
    report(kind, &format!("查询结果 {limit} 行"), &m);

    let last = n.div_ceil(1000) - 1;
    let by_qty: &[(&str, bool)] = match kind {
        DbKind::Oracle => &[("QTY", true), ("ID", false)],
        _ => &[("qty", true), ("id", false)],
    };
    for (step, req, rows, more) in [
        ("第一页", page_req(e, "wl_big", 0, &[]), 1000, true),
        (
            "最后一页",
            page_req(e, "wl_big", last, &[]),
            n - last * 1000,
            false,
        ),
        (
            "按 qty 倒序的第一页",
            page_req(e, "wl_big", 0, by_qty),
            1000,
            true,
        ),
    ] {
        let m = measure(queries.page(&tab, &req)).await;
        let p = m.value.as_ref().unwrap();
        assert_eq!(
            (p.rows.len() as u64, p.has_more),
            (rows, more),
            "{kind:?} {step}"
        );
        report(kind, &format!("分页 {step}"), &m);
    }
    let m = measure(queries.count(&tab, &page_req(e, "wl_big", 0, &[]))).await;
    assert_eq!(m.value.as_ref().unwrap().count, n, "{kind:?}");
    report(kind, "统计行数", &m);

    // Excel 一个工作表最多 1048576 行（含列名）。
    let formats: &[&str] = if n < 1 << 20 {
        &["csv", "xlsx"]
    } else {
        &["csv"]
    };
    for &format in formats {
        let path = f.dir.join(format!("export-{kind:?}.{format}"));
        let req: ExportReq = serde_json::from_value(serde_json::json!({
            "path": path,
            "options": { "format": format, "bom": false },
            "table": { "database": e.database, "schema": e.schema, "table": "wl_big" },
        }))
        .unwrap();
        let m = measure(export::run(queries, &tab, &req, Channel::new(|_| Ok(())))).await;
        assert_eq!(m.value.as_ref().unwrap().rows, n, "{kind:?} {format}");
        let size = std::fs::metadata(&path).unwrap().len();
        report(
            kind,
            &format!("导出 {format}（{:.0} MB）", mb(size as usize)),
            &m,
        );
        std::fs::remove_file(&path).unwrap();
    }
    f.pool.tab_close(&tab.id);
    f.exec(e.id, db, &drop_sql(kind, e)).await;
}

/// 千张表的库：每张表有主键、唯一约束和指向上一张表的外键，每 10 张表有一个视图。
/// 统计列出对象、读取表和视图（快速打开）、对象列表的统计信息、和自己做结构比较的耗时。
async fn many_tables_perf(f: &Fixture, kind: DbKind, e: End<'_>, setup_db: &str, count: u32) {
    let db = if setup_db.is_empty() {
        e.database
    } else {
        setup_db
    };
    let name = |n: &str| kind.qualified(e.database, e.schema, n);
    let started = Instant::now();
    let mut stmts = reset_sql(kind, e);
    for i in 1..=count {
        let fk = if i > 1 {
            format!(
                ", FOREIGN KEY (parent_id) REFERENCES {}(id)",
                name(&format!("t{:04}", i - 1))
            )
        } else {
            String::new()
        };
        stmts.push(format!(
            "CREATE TABLE {} (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL, parent_id INT, amount DECIMAL(12,2), created DATE, UNIQUE (name){fk})",
            name(&format!("t{i:04}"))
        ));
        if i % 10 == 0 {
            stmts.push(format!(
                "CREATE VIEW {} AS SELECT id, name FROM {}",
                name(&format!("v{i:04}")),
                name(&format!("t{i:04}"))
            ));
        }
    }
    let views = count / 10;
    f.exec(e.id, db, &stmts).await;
    eprintln!(
        "[perf] {kind:?} 准备 {count} 张表和 {views} 个视图：{:.1}s",
        started.elapsed().as_secs_f64()
    );

    let m = measure(f.pool.objects(e.id, e.database, e.schema)).await;
    let objects = m.value.as_ref().unwrap();
    let of = |k: ObjectKind| objects.iter().filter(|o| o.kind == k).count() as u32;
    assert_eq!(
        (of(ObjectKind::Table), of(ObjectKind::View)),
        (count, views),
        "{kind:?}"
    );
    report(kind, "对象树列出对象", &m);

    let m = measure(f.pool.relations(e.id, &[e.database.to_string()])).await;
    assert!(
        m.value.as_ref().unwrap().len() as u32 >= count + views,
        "{kind:?}"
    );
    report(kind, "快速打开读取表和视图", &m);

    let m = measure(f.pool.table_stats(e.id, e.database, e.schema)).await;
    assert!(m.value.as_ref().unwrap().len() as u32 >= count, "{kind:?}");
    report(kind, "对象列表的统计信息", &m);

    let tasks = Tasks::default();
    let g = tasks.start("perf").unwrap();
    let side = serde_json::json!({ "connId": e.id, "database": e.database, "schema": e.schema });
    let req: schema_sync::CompareReq = serde_json::from_value(
        serde_json::json!({ "source": side, "target": side, "kinds": ["table", "view"] }),
    )
    .unwrap();
    let m = measure(schema_sync::compare(
        &f.pool,
        &g.ctl,
        &req,
        Channel::new(|_| Ok(())),
    ))
    .await;
    let diffs = &m.value.as_ref().unwrap().diffs;
    assert_eq!(diffs.len() as u32, count + views, "{kind:?}");
    assert!(
        diffs.iter().all(|d| d.status == DiffStatus::Same),
        "{kind:?}"
    );
    report(kind, "结构比较", &m);
    // 目标：一千张表 5 秒以内（读两侧的结构加比较），按表数折算，少于一千张时也给 1 秒余量。
    let limit = Duration::from_secs_f64(5.0 * f64::from(count) / 1000.0 + 1.0);
    assert!(
        m.elapsed < limit,
        "{kind:?} 结构比较 {count} 张表用了 {:.1}s，超过 {:.1}s",
        m.elapsed.as_secs_f64(),
        limit.as_secs_f64()
    );
    f.exec(e.id, db, &drop_sql(kind, e)).await;
}

/// 写一个约 bytes 字节的 SQL 文件：建表，然后是每条 500 行的 INSERT。字符串里有分号、注释符号和转义的引号，
/// 每条语句前有块注释。返回总行数和语句数。
fn write_sql_file(path: &std::path::Path, kind: DbKind, table: &str, bytes: u64) -> (u64, u64) {
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path).unwrap());
    let (id, text) = match kind {
        DbKind::Sqlite => ("INTEGER", "TEXT"),
        DbKind::Oracle => ("NUMBER(19)", "CLOB"),
        _ => ("BIGINT", "TEXT"),
    };
    writeln!(w, "-- Rain Data 性能测试生成的 SQL 文件\nCREATE TABLE {table} (id {id} PRIMARY KEY, name VARCHAR(80) NOT NULL, note {text});").unwrap();
    let filler = "x".repeat(300);
    let (mut written, mut rows, mut statements) = (0u64, 0u64, 1u64);
    let mut s = String::new();
    while written < bytes {
        s.clear();
        statements += 1;
        s.push_str(&format!(
            "/* 第 {statements} 条 */\nINSERT INTO {table} (id, name, note) VALUES\n"
        ));
        for j in 0..500 {
            rows += 1;
            if j > 0 {
                s.push_str(",\n");
            }
            s.push_str(&format!(
                "({rows}, 'name {rows}; -- 不是注释', 'it''s 第 {rows} 行 {filler}')"
            ));
        }
        s.push_str(";\n");
        written += s.len() as u64;
        w.write_all(s.as_bytes()).unwrap();
    }
    w.flush().unwrap();
    (rows, statements)
}

/// 上 GB 的 SQL 文件：分块读取、边读边执行，内存不随文件大小增长。
async fn sql_file_perf(
    f: &Fixture,
    queries: &Arc<QueryService>,
    kind: DbKind,
    e: End<'_>,
    setup_db: &str,
    size_mb: u64,
) {
    let db = if setup_db.is_empty() {
        e.database
    } else {
        setup_db
    };
    f.exec(e.id, db, &reset_sql(kind, e)).await;
    let path = f.dir.join(format!("big-{kind:?}.sql"));
    let started = Instant::now();
    let (rows, statements) = write_sql_file(
        &path,
        kind,
        &kind.qualified(e.database, e.schema, "sqlfile_big"),
        size_mb << 20,
    );
    let size = std::fs::metadata(&path).unwrap().len();
    eprintln!(
        "[perf] {kind:?} 生成 {:.0} MB 的 SQL 文件（{statements} 条语句、{rows} 行）：{:.1}s",
        mb(size as usize),
        started.elapsed().as_secs_f64()
    );

    let tasks = Tasks::default();
    let g = tasks.start("perf").unwrap();
    let req = RunFileReq {
        conn_id: e.id.into(),
        database: e.database.into(),
        path: path.display().to_string(),
        encoding: String::new(),
        continue_on_error: false,
    };
    let m = measure(sqlfile::run(
        &f.pool,
        &g.ctl,
        &req,
        Channel::new(|_| Ok(())),
    ))
    .await;
    let r = m.value.as_ref().unwrap();
    assert_eq!(
        (r.errors, r.statements),
        (0, statements),
        "{kind:?}: {:?}",
        r.log.first().map(|l| &l.error)
    );
    report(
        kind,
        &format!("运行 {:.0} MB 的 SQL 文件", mb(size as usize)),
        &m,
    );
    std::fs::remove_file(&path).unwrap();

    let tab = f.pool.tab_open(e.id, e.database).await.unwrap();
    assert_eq!(
        queries
            .count(&tab, &page_req(e, "sqlfile_big", 0, &[]))
            .await
            .unwrap()
            .count,
        rows,
        "{kind:?}"
    );
    f.pool.tab_close(&tab.id);
    f.exec(e.id, db, &drop_sql(kind, e)).await;
}

/// 一种数据库的三项：大表、多表、大文件分别在 ends 的三个位置。
async fn workloads(
    f: &Fixture,
    queries: &Arc<QueryService>,
    kind: DbKind,
    ends: [End<'_>; 3],
    setup_db: &str,
) {
    let (n, tables, sql_mb) = (
        rows_setting(),
        env_num("RAIN_DATA_PERF_TABLES", 1000) as u32,
        env_num("RAIN_DATA_PERF_SQL_MB", 1024),
    );
    big_table_perf(f, queries, kind, ends[0], setup_db, n).await;
    many_tables_perf(f, kind, ends[1], setup_db, tables.max(10)).await;
    sql_file_perf(f, queries, kind, ends[2], setup_db, sql_mb.max(1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn large_workloads() {
    if !perf_enabled() {
        return;
    }
    let f = Fixture::new();
    let queries = Arc::new(QueryService::default());
    let end = |id, database, schema| End {
        id,
        database,
        schema,
    };
    let ids = [
        f.add(sqlite_conn(&f, "work-big.db")).await,
        f.add(sqlite_conn(&f, "work-many.db")).await,
        f.add(sqlite_conn(&f, "work-file.db")).await,
    ];
    workloads(
        &f,
        &queries,
        DbKind::Sqlite,
        ids.each_ref().map(|id| end(id, "main", "")),
        "",
    )
    .await;
    f.remove_files(&ids, &["work-big.db", "work-many.db", "work-file.db"])
        .await;

    if !docker_available() {
        eprintln!("没有 docker，跳过 MySQL / PostgreSQL");
        return;
    }
    let _docker = DOCKER.lock().await;
    let c = Containers::up();
    let my = f
        .add(server(
            DbKind::Mysql,
            c.port("mysql", "3306"),
            "root",
            "rootpw",
        ))
        .await;
    workloads(
        &f,
        &queries,
        DbKind::Mysql,
        [
            end(&my, "perf_big", ""),
            end(&my, "perf_many", ""),
            end(&my, "perf_file", ""),
        ],
        "shop",
    )
    .await;
    let pg = f
        .add(server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        ))
        .await;
    workloads(
        &f,
        &queries,
        DbKind::Postgres,
        [
            end(&pg, "shop", "perf_big"),
            end(&pg, "shop", "perf_many"),
            end(&pg, "shop", "perf_file"),
        ],
        "shop",
    )
    .await;
    f.pool.close_all();
}

/// n 条单行 INSERT：逐条执行（每条自动提交）和批量执行（合并发送、关闭自动提交）各跑一次。
async fn bulk_insert_perf(
    f: &Fixture,
    queries: &Arc<QueryService>,
    kind: DbKind,
    e: End<'_>,
    setup_db: &str,
    n: u64,
) {
    let db = if setup_db.is_empty() {
        e.database
    } else {
        setup_db
    };
    f.exec(e.id, db, &reset_sql(kind, e)).await;
    let table = kind.qualified(e.database, e.schema, "bulk_perf");
    let mut script = String::new();
    for i in 0..n {
        script.push_str(&format!("INSERT INTO {table} VALUES ({i}, 'name-{i}');\n"));
    }
    let tab = f.pool.tab_open(e.id, e.database).await.unwrap();
    let bulk = BulkOpts {
        continue_on_error: true,
        batch: true,
        no_autocommit: true,
    };
    for (label, bulk) in [("逐条执行", None), ("批量执行", Some(bulk))] {
        let setup = format!(
            "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id INT PRIMARY KEY, name VARCHAR(20))"
        );
        let r = query_all(queries, &tab, &setup, 10, None).await;
        assert!(r.error.is_none(), "{kind:?}: {:?}", r.error);
        let m = measure(query_all(queries, &tab, &script, 10, bulk)).await;
        assert!(
            m.value.error.is_none(),
            "{kind:?} {label}: {:?}",
            m.value.error
        );
        report(kind, &format!("{label} {n} 条单行 INSERT"), &m);
        let count = queries
            .count(&tab, &page_req(e, "bulk_perf", 0, &[]))
            .await
            .unwrap()
            .count;
        assert_eq!(count, n, "{kind:?} {label}");
    }
    f.pool.tab_close(&tab.id);
    f.exec(e.id, db, &drop_sql(kind, e)).await;
}

/// 十万条单行 INSERT 逐条执行和批量执行的耗时，RAIN_DATA_PERF_STMTS 改语句条数。
#[tokio::test(flavor = "multi_thread")]
async fn bulk_inserts() {
    if !perf_enabled() {
        return;
    }
    let n = env_num("RAIN_DATA_PERF_STMTS", 100_000).max(1000);
    let f = Fixture::new();
    let queries = Arc::new(QueryService::default());
    let end = |id, database, schema| End {
        id,
        database,
        schema,
    };
    let lite = f.add(sqlite_conn(&f, "bulk.db")).await;
    bulk_insert_perf(&f, &queries, DbKind::Sqlite, end(&lite, "main", ""), "", n).await;
    f.remove_files(std::slice::from_ref(&lite), &["bulk.db"])
        .await;

    if !docker_available() {
        eprintln!("没有 docker，跳过 MySQL / PostgreSQL");
        return;
    }
    let _docker = DOCKER.lock().await;
    let c = Containers::up();
    let my = f
        .add(server(
            DbKind::Mysql,
            c.port("mysql", "3306"),
            "root",
            "rootpw",
        ))
        .await;
    bulk_insert_perf(
        &f,
        &queries,
        DbKind::Mysql,
        end(&my, "perf_bulk", ""),
        "shop",
        n,
    )
    .await;
    let pg = f
        .add(server(
            DbKind::Postgres,
            c.port("postgres", "5432"),
            "postgres",
            "pgpw",
        ))
        .await;
    bulk_insert_perf(
        &f,
        &queries,
        DbKind::Postgres,
        end(&pg, "shop", "perf_bulk"),
        "shop",
        n,
    )
    .await;
    f.pool.close_all();
}

/// Oracle：数据同步、大表、多表、大文件和逐条执行。批量执行没有合并发送，只是关掉自动提交。
#[tokio::test(flavor = "multi_thread")]
async fn oracle_workloads() {
    if !perf_enabled() {
        return;
    }
    let client_dir = std::env::var("RAIN_DATA_ORACLE_CLIENT").unwrap_or_default();
    if let Err(e) = oracle::client_version(&client_dir) {
        eprintln!("没有 Oracle Instant Client，跳过 Oracle：{}", e.message);
        return;
    }
    let given = std::env::var("RAIN_DATA_ORACLE").ok();
    if given.is_none() && !docker_available() {
        eprintln!("没有 docker，跳过 Oracle");
        return;
    }
    let _docker = DOCKER.lock().await;
    let containers = given.is_none().then(|| {
        Containers::up_in(
            &["-p", "rain-data-perf-oracle", "--profile", "oracle"],
            &["oracle"],
        )
    });
    let addr = given.unwrap_or_else(|| {
        let port = containers.as_ref().unwrap().port("oracle", "1521");
        format!("127.0.0.1:{port}/FREEPDB1")
    });
    let (addr, service) = addr.split_once('/').expect("主机:端口/服务名");
    let (host, port) = addr.rsplit_once(':').expect("主机:端口/服务名");
    let password = std::env::var("RAIN_DATA_ORACLE_PASSWORD").unwrap_or_else(|_| "Rain_123".into());
    let f = Fixture::new();
    let queries = Arc::new(QueryService::default());
    let id = f
        .add(Connection {
            host: host.into(),
            database: String::new(),
            oracle: OracleOptions {
                service: service.into(),
                client_dir,
                ..Default::default()
            },
            ..server(DbKind::Oracle, port.parse().unwrap(), "system", &password)
        })
        .await;
    let end = |database| End {
        id: &id,
        database,
        schema: "",
    };
    let (a, b) = (end("PERF_A"), end("PERF_B"));
    data_sync_perf(&f, DbKind::Oracle, a, b, "SYSTEM", rows_setting()).await;
    for e in [a, b] {
        f.exec(&id, "SYSTEM", &drop_sql(DbKind::Oracle, e)).await;
    }
    workloads(&f, &queries, DbKind::Oracle, [a; 3], "SYSTEM").await;
    let n = env_num("RAIN_DATA_PERF_STMTS", 100_000).max(1000);
    bulk_insert_perf(&f, &queries, DbKind::Oracle, a, "SYSTEM", n).await;
    f.pool.close_all();
}

/// 一百万个键分页扫描并按前缀分组，十万成员的 hash 和 zset 分页。堆内存峰值不超过 64MB。
/// RAIN_DATA_PERF_ROWS 改键的数量（取 5000 的整数倍），RAIN_DATA_PERF_MEMBERS 改成员数量（同样取整）。
#[tokio::test(flavor = "multi_thread")]
async fn redis_scan_and_pages() {
    if !perf_enabled() {
        return;
    }
    if !docker_available() {
        eprintln!("没有 docker，跳过 Redis 性能测试");
        return;
    }
    let keys = env_num("RAIN_DATA_PERF_ROWS", 1_000_000).max(5_000) / 5_000 * 5_000;
    let members = env_num("RAIN_DATA_PERF_MEMBERS", 100_000).max(5_000) / 5_000 * 5_000;
    let _docker = DOCKER.lock().await;
    let c = Containers::up_services(&["redis"]);
    let f = Fixture::new();
    let mut conn = server(DbKind::Redis, c.port("redis", "6379"), "", "redispw");
    conn.database = "2".into();
    conn.kv.command_timeout = 0;
    let id = f.add(conn).await;
    let kv = f.pool.kv();
    let (tab, _) = kv.tab_open(&id, Some(2)).await.unwrap();
    kv.exec(&tab, "FLUSHDB").await.unwrap();

    let eval = async |script: &str, base: u64| {
        kv.exec(&tab, &format!("EVAL \"{script}\" 0 {base}"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    };
    let started = Instant::now();
    let set = "local b=tonumber(ARGV[1]) for i=0,4999 do redis.call('SET','p:'..((b+i)%200)..':k:'..(b+i),'v') end return 1";
    for base in (0..keys).step_by(5_000) {
        eval(set, base).await;
    }
    let hash = "local b=tonumber(ARGV[1]) for i=0,4999 do redis.call('HSET','big:hash','f'..(b+i),'v'..(b+i)) end return 1";
    let zset = "local b=tonumber(ARGV[1]) for i=0,4999 do redis.call('ZADD','big:zset',b+i,'m'..(b+i)) end return 1";
    for base in (0..members).step_by(5_000) {
        eval(hash, base).await;
        eval(zset, base).await;
    }
    eprintln!(
        "[perf] Redis 准备 {keys} 个键、{members} 个成员：{:.1}s",
        started.elapsed().as_secs_f64()
    );

    let m = measure(async {
        let mut cursor = String::new();
        let mut total = 0u64;
        let mut folders = std::collections::HashMap::<String, u64>::new();
        loop {
            let page = kv
                .scan(
                    &id,
                    2,
                    ScanReq {
                        cursor: cursor.clone(),
                        pattern: "p:*".into(),
                        ty: None,
                        count: 1000,
                        target: 5000,
                    },
                )
                .await
                .unwrap();
            for key in &page.keys {
                total += 1;
                let name = String::from_utf8_lossy(&key.key.0);
                let bucket = name.split(':').nth(1).unwrap_or("").to_string();
                *folders.entry(bucket).or_default() += 1;
            }
            if page.cursor == "0" {
                break;
            }
            cursor = page.cursor;
        }
        assert_eq!(total, keys);
        assert_eq!(folders.len(), 200);
        assert!(folders.values().all(|n| *n == keys / 200));
    })
    .await;
    report(DbKind::Redis, "扫描并分组", &m);

    let key = Bytes::from("big:hash");
    let m = measure(async {
        let mut cursor = "0".to_string();
        let mut total = 0usize;
        loop {
            let page = kv.hash(&id, 2, &key, &cursor, "", 1000).await.unwrap();
            total += page.items.len();
            match page.cursor.as_deref() {
                None | Some("0") => break,
                Some(c) => cursor = c.to_string(),
            }
        }
        assert_eq!(total, members as usize);
    })
    .await;
    report(DbKind::Redis, "hash 分页", &m);

    let key = Bytes::from("big:zset");
    let m = measure(async {
        let mut start = 0i64;
        let mut total = 0usize;
        loop {
            let page = kv
                .zset(
                    &id,
                    2,
                    &key,
                    &ZsetQuery::Rank {
                        start,
                        stop: start + 999,
                        rev: false,
                    },
                )
                .await
                .unwrap();
            if page.items.is_empty() {
                break;
            }
            total += page.items.len();
            start += page.items.len() as i64;
        }
        assert_eq!(total, members as usize);
    })
    .await;
    report(DbKind::Redis, "zset 分页", &m);
    kv.tab_close(&tab);
    f.pool.close(&id);
}
