//! 生成一个带示例数据的 SQLite 库，并在 Rain Data 里添加指向它的连接，不装数据库服务器也能调界面。
//! 加上 `--redis` 时，再往一台已经在运行的 Redis 里写入示例键，并添加连接。
//!
//! ```shell
//! cargo run --example dev_db                  # 写到 <数据目录>/dev_db/shop.db
//! cargo run --example dev_db -- --rows 1000000 --tables 1000 D:\tmp\big.db
//! cargo run --example dev_db -- --redis 127.0.0.1:6379 --redis-password redispw
//! ```
//!
//! - `--rows N`：`measurements` 表的行数，默认 100000，用来试大结果集的滚动、导出和数据同步。
//! - `--tables N`：另外建 N 张空表（`extra_0001` 起），用来试对象树、对象列表和快速打开。
//! - `--no-register`：只生成文件，不添加连接。
//! - `--redis 主机:端口`：写入示例键（各种类型、多层前缀、大 hash、大 zset、带 TTL 的键、二进制值）。只删除 `sample:` 开头的键。
//! - `--redis-password`：Redis 密码，为空时不认证。
//! - `--redis-db N`：写入哪个数据库，默认 0。
//!
//! 每次运行都重新生成文件；同一个文件或同一台 Redis 的连接已经存在时不重复添加。

use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use chrono::Local;
use rusqlite::{Connection as Db, params};

use rain_data::config::default_data_dir;
use rain_data::core::db::{ConnectOptions, DbKind, SslConfig};
use rain_data::core::redis::{Bytes, KvSession, Resp};
use rain_data::model::{Connection, DEFAULT_CONNECT_TIMEOUT};
use rain_data::secrets::{FileBackend, PASSWORD, Secrets};
use rain_data::store::{ConnStore, StoreError};
use rain_data::util::new_id;

const CONN_NAME: &str = "示例库 (dev_db)";
const REDIS_CONN_NAME: &str = "示例 Redis (dev_db)";

struct Args {
    path: PathBuf,
    rows: u64,
    tables: u32,
    register: bool,
    redis: Option<String>,
    redis_password: String,
    redis_db: u32,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        path: default_data_dir().join("dev_db").join("shop.db"),
        rows: 100_000,
        tables: 0,
        register: true,
        redis: None,
        redis_password: String::new(),
        redis_db: 0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut num = |name: &str| -> Result<u64, String> {
            it.next()
                .and_then(|v| v.replace('_', "").parse().ok())
                .ok_or_else(|| format!("{name} 后面要写一个数字"))
        };
        match a.as_str() {
            "--rows" => args.rows = num("--rows")?,
            "--tables" => args.tables = num("--tables")?.min(100_000) as u32,
            "--no-register" => args.register = false,
            "--redis" => {
                args.redis = Some(it.next().ok_or("--redis 后面要写 主机:端口")?);
            }
            "--redis-password" => {
                args.redis_password = it.next().ok_or("--redis-password 后面要写密码")?
            }
            "--redis-db" => args.redis_db = num("--redis-db")?.min(u32::MAX as u64) as u32,
            "-h" | "--help" => {
                return Err(
                    "用法：cargo run --example dev_db -- [--rows N] [--tables N] [--no-register] [--redis 主机:端口] [--redis-password 密码] [--redis-db N] [文件路径]"
                        .into(),
                );
            }
            _ if a.starts_with("--") => return Err(format!("不认识的参数：{a}")),
            _ => args.path = PathBuf::from(a),
        }
    }
    Ok(args)
}

/// 固定种子的伪随机数，每次生成的数据一样。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, list: &'a [T]) -> &'a T {
        &list[self.below(list.len() as u64) as usize]
    }
}

const SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE categories (
    id        INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
    name      TEXT NOT NULL UNIQUE
);

CREATE TABLE products (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    category_id INTEGER NOT NULL REFERENCES categories(id),
    sku         TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    price       NUMERIC(10,2) NOT NULL CHECK (price >= 0),
    stock       INTEGER NOT NULL DEFAULT 0,
    attrs       JSON,
    image       BLOB,
    created_at  DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  DATETIME
);
CREATE INDEX idx_products_category ON products(category_id);

CREATE TABLE customers (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL,
    email    TEXT UNIQUE,
    phone    TEXT,
    city     TEXT,
    birthday DATE,
    vip      BOOLEAN NOT NULL DEFAULT 0,
    note     TEXT
);

CREATE TABLE orders (
    id          INTEGER PRIMARY KEY,
    customer_id INTEGER NOT NULL REFERENCES customers(id),
    status      TEXT NOT NULL DEFAULT 'new' CHECK (status IN ('new', 'paid', 'shipped', 'done', 'cancelled')),
    total       NUMERIC(12,2) NOT NULL DEFAULT 0,
    ordered_at  DATETIME NOT NULL,
    shipped_at  DATETIME
);
CREATE INDEX idx_orders_customer ON orders(customer_id, ordered_at DESC);

CREATE TABLE order_items (
    order_id   INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    product_id INTEGER NOT NULL REFERENCES products(id),
    qty        INTEGER NOT NULL CHECK (qty > 0),
    price      NUMERIC(10,2) NOT NULL,
    PRIMARY KEY (order_id, product_id)
) WITHOUT ROWID;

-- 没有主键和唯一键，表格只读。
CREATE TABLE access_log (
    at     DATETIME NOT NULL,
    path   TEXT NOT NULL,
    status INTEGER NOT NULL,
    ms     REAL
);

-- 每行是一类容易出问题的值：大整数、精确小数、emoji、换行、JSON、二进制、空字符串和 NULL、时间。
CREATE TABLE type_samples (
    id       INTEGER PRIMARY KEY,
    label    TEXT NOT NULL,
    int_val  INTEGER,
    real_val REAL,
    dec_val  NUMERIC(30,10),
    text_val TEXT,
    json_val JSON,
    blob_val BLOB,
    date_val DATE,
    ts_val   DATETIME
);

CREATE TABLE measurements (
    id          INTEGER PRIMARY KEY,
    sensor      TEXT NOT NULL,
    value       REAL NOT NULL,
    ok          BOOLEAN NOT NULL,
    recorded_at DATETIME NOT NULL,
    payload     TEXT
);
CREATE INDEX idx_measurements_sensor ON measurements(sensor, recorded_at);

CREATE VIEW order_summary AS
SELECT o.id, c.name AS customer, c.city, o.status, o.total, o.ordered_at,
       (SELECT COUNT(*) FROM order_items i WHERE i.order_id = o.id) AS items
FROM orders o JOIN customers c ON c.id = o.customer_id;

CREATE VIEW category_sales AS
SELECT cat.name AS category, SUM(i.qty) AS qty, ROUND(SUM(i.qty * i.price), 2) AS amount
FROM order_items i
JOIN products p ON p.id = i.product_id
JOIN categories cat ON cat.id = p.category_id
GROUP BY cat.name;

CREATE TRIGGER trg_products_updated AFTER UPDATE ON products
WHEN NEW.updated_at IS OLD.updated_at
BEGIN
    UPDATE products SET updated_at = CURRENT_TIMESTAMP WHERE id = NEW.id;
END;

CREATE TRIGGER trg_order_items_stock AFTER INSERT ON order_items
BEGIN
    UPDATE products SET stock = stock - NEW.qty WHERE id = NEW.product_id;
END;
"#;

const CATEGORIES: [(i64, Option<i64>, &str); 8] = [
    (1, None, "电子产品"),
    (2, Some(1), "手机"),
    (3, Some(1), "笔记本电脑"),
    (4, None, "图书"),
    (5, Some(4), "程序设计"),
    (6, None, "家居"),
    (7, Some(6), "厨房用品"),
    (8, None, "Outdoor & Sports"),
];

const CITIES: [&str; 10] = [
    "北京",
    "上海",
    "深圳",
    "杭州",
    "臺北",
    "香港",
    "東京",
    "Berlin",
    "São Paulo",
    "New York",
];
const SURNAMES: [&str; 10] = ["王", "李", "张", "刘", "陈", "杨", "黄", "赵", "周", "吴"];
const GIVEN: [&str; 10] = ["伟", "芳", "娜", "敏", "静", "磊", "洋", "艳", "勇", "杰"];
const STATUS: [&str; 5] = ["new", "paid", "shipped", "done", "cancelled"];
const PATHS: [&str; 6] = [
    "/",
    "/login",
    "/api/orders",
    "/api/products?page=2",
    "/static/app.js",
    "/搜索?q=咖啡",
];
const SENSORS: [&str; 6] = [
    "temp-01",
    "temp-02",
    "humidity-01",
    "pressure-01",
    "co2-01",
    "light-01",
];

fn fill(db: &mut Db, args: &Args, rng: &mut Rng) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    {
        let mut st = tx.prepare("INSERT INTO categories VALUES (?1, ?2, ?3)")?;
        for (id, parent, name) in CATEGORIES {
            st.execute(params![id, parent, name])?;
        }

        let mut st = tx.prepare(
            "INSERT INTO products (category_id, sku, name, price, stock, attrs, image, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for i in 1..=200u64 {
            let cat = CATEGORIES[rng.below(CATEGORIES.len() as u64) as usize].0;
            let price = (rng.below(1_000_000) as f64) / 100.0;
            let attrs = format!(
                r#"{{"color":"{}","weight":{},"tags":["新品","hot"]}}"#,
                rng.pick(&["黑", "白", "red", "蓝"]),
                rng.below(5000)
            );
            let image: Option<Vec<u8>> =
                (i % 10 == 0).then(|| (0..64).map(|_| rng.below(256) as u8).collect());
            let created = format!(
                "2025-{:02}-{:02} {:02}:{:02}:00",
                1 + rng.below(12),
                1 + rng.below(28),
                rng.below(24),
                rng.below(60)
            );
            st.execute(params![
                cat,
                format!("SKU-{i:05}"),
                format!("商品 {i} 号"),
                price,
                100 + rng.below(900) as i64,
                attrs,
                image,
                created
            ])?;
        }

        let mut st = tx.prepare("INSERT INTO customers VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
        for i in 1..=500i64 {
            let name = format!(
                "{}{}{}",
                rng.pick(&SURNAMES),
                rng.pick(&GIVEN),
                if i % 7 == 0 { *rng.pick(&GIVEN) } else { "" }
            );
            let email = (i % 13 != 0).then(|| format!("user{i}@example.com"));
            let phone = format!("1{:010}", rng.below(10_000_000_000));
            let birthday = format!(
                "{}-{:02}-{:02}",
                1960 + rng.below(45),
                1 + rng.below(12),
                1 + rng.below(28)
            );
            let note = match i % 50 {
                0 => Some("老客户 🎉，多次回购"),
                1 => Some(""),
                2 => Some("第一行\n第二行\n第三行"),
                _ => None,
            };
            st.execute(params![
                i,
                name,
                email,
                phone,
                rng.pick(&CITIES),
                birthday,
                i % 5 == 0,
                note
            ])?;
        }

        let mut order = tx.prepare("INSERT INTO orders VALUES (?1, ?2, ?3, 0, ?4, ?5)")?;
        let mut item = tx.prepare("INSERT OR IGNORE INTO order_items VALUES (?1, ?2, ?3, (SELECT price FROM products WHERE id = ?2))")?;
        for i in 1..=3000i64 {
            let status = *rng.pick(&STATUS);
            let day = format!("2026-{:02}-{:02}", 1 + rng.below(11), 1 + rng.below(28));
            let shipped = matches!(status, "shipped" | "done").then(|| format!("{day} 18:00:00"));
            order.execute(params![
                i,
                1 + rng.below(500) as i64,
                status,
                format!(
                    "{day} {:02}:{:02}:{:02}",
                    rng.below(24),
                    rng.below(60),
                    rng.below(60)
                ),
                shipped
            ])?;
            for _ in 0..1 + rng.below(4) {
                item.execute(params![
                    i,
                    1 + rng.below(200) as i64,
                    1 + rng.below(3) as i64
                ])?;
            }
        }
        tx.execute_batch("UPDATE orders SET total = (SELECT COALESCE(ROUND(SUM(qty * price), 2), 0) FROM order_items WHERE order_id = orders.id);")?;

        let mut st = tx.prepare("INSERT INTO access_log VALUES (?1, ?2, ?3, ?4)")?;
        for i in 0..2000u64 {
            let ms = (i % 17 != 0).then(|| rng.below(200_000) as f64 / 100.0);
            st.execute(params![
                format!(
                    "2026-11-{:02} {:02}:{:02}:{:02}",
                    1 + i / 100,
                    rng.below(24),
                    rng.below(60),
                    rng.below(60)
                ),
                rng.pick(&PATHS),
                *rng.pick(&[200, 200, 200, 302, 404, 500]),
                ms
            ])?;
        }

        type V = rusqlite::types::Value;
        type Sample<'a> = (
            &'a str,
            V,
            V,
            &'a str,
            Option<&'a str>,
            Option<&'a str>,
            Option<Vec<u8>>,
            Option<&'a str>,
            Option<&'a str>,
        );
        let samples: [Sample; 9] = {
            use rusqlite::types::Value::{Integer, Null, Real};
            [
                (
                    "bigint 最大最小值",
                    Integer(i64::MAX),
                    Real(f64::MAX),
                    "12345678901234567890.0123456789",
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "负数",
                    Integer(i64::MIN),
                    Real(-0.1),
                    "-0.0000000001",
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "浮点精度",
                    Integer(0),
                    Real(0.1 + 0.2),
                    "0.3",
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "emoji 和多语言",
                    Null,
                    Null,
                    "0",
                    Some("😀👍🏽👨‍👩‍👧 中文 繁體 日本語 한국어 العربية"),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "换行和制表符",
                    Null,
                    Null,
                    "0",
                    Some("第一行\n\t缩进的第二行\r\n第三行"),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "JSON",
                    Null,
                    Null,
                    "0",
                    None,
                    Some(r#"{"name":"雨","list":[1,2.5,null,true],"nested":{"emoji":"🌧"}}"#),
                    None,
                    None,
                    None,
                ),
                (
                    "二进制",
                    Null,
                    Null,
                    "0",
                    None,
                    None,
                    Some((0u8..=255).collect()),
                    None,
                    None,
                ),
                (
                    "空字符串和 NULL",
                    Null,
                    Null,
                    "0",
                    Some(""),
                    None,
                    Some(Vec::new()),
                    None,
                    None,
                ),
                (
                    "日期和时间",
                    Null,
                    Null,
                    "0",
                    None,
                    None,
                    None,
                    Some("2024-02-29"),
                    Some("2026-12-01 08:59:59.123456"),
                ),
            ]
        };
        let mut st = tx.prepare("INSERT INTO type_samples (label, int_val, real_val, dec_val, text_val, json_val, blob_val, date_val, ts_val) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
        for (label, int_val, real_val, dec_val, text_val, json_val, blob_val, date_val, ts_val) in
            samples
        {
            st.execute(params![
                label, int_val, real_val, dec_val, text_val, json_val, blob_val, date_val, ts_val
            ])?;
        }
        let long = "很长的文本。".repeat(20_000);
        st.execute(params![
            "长文本（12 万字）",
            None::<i64>,
            None::<f64>,
            "0",
            long,
            None::<&str>,
            None::<Vec<u8>>,
            None::<&str>,
            None::<&str>
        ])?;

        let mut st = tx.prepare("INSERT INTO measurements VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        let start = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        for i in 1..=args.rows {
            let at = start + chrono::Duration::seconds(i as i64 * 7);
            let payload =
                (i % 3 == 0).then(|| format!(r#"{{"seq":{i},"battery":{}}}"#, rng.below(100)));
            st.execute(params![
                i as i64,
                rng.pick(&SENSORS),
                rng.below(100_000) as f64 / 1000.0,
                i % 97 != 0,
                at.format("%Y-%m-%d %H:%M:%S").to_string(),
                payload
            ])?;
        }

        for n in 1..=args.tables {
            tx.execute_batch(&format!(
                "CREATE TABLE extra_{n:04} (id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP);"
            ))?;
        }
    }
    tx.commit()
}

/// 在 connections.json 里添加连接；同一个文件已经有连接时不重复添加。
fn register(path: &std::path::Path) -> Result<bool, Box<dyn Error>> {
    let store = ConnStore::new(default_data_dir().join("connections.json"));
    let file = path.display().to_string();
    let added = store.modify(|list| {
        if list
            .iter()
            .any(|c| c.kind == DbKind::Sqlite && c.file == file)
        {
            return Ok::<_, StoreError>(false);
        }
        let mut c = Connection {
            id: new_id(),
            name: CONN_NAME.into(),
            kind: DbKind::Sqlite,
            file: file.clone(),
            save_password: true,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            note: "cargo run --example dev_db 生成".into(),
            created_at: Some(Local::now()),
            ..Default::default()
        };
        c.normalize();
        list.push(c);
        Ok(true)
    })?;
    Ok(added)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if let Some(dir) = args.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = args.path.clone().into_os_string();
        p.push(suffix);
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "删除旧文件 {} 失败（是不是正在被打开？）：{e}",
                    PathBuf::from(p).display()
                )
                .into());
            }
            _ => {}
        }
    }

    let started = std::time::Instant::now();
    let mut db = Db::open(&args.path)?;
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;")?;
    db.execute_batch(SCHEMA)?;
    fill(&mut db, &args, &mut Rng(0x2545_F491_4F6C_DD1D))?;
    db.execute_batch("ANALYZE; PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")?;
    drop(db);

    let size = std::fs::metadata(&args.path)?.len();
    println!(
        "已生成 {}（{:.1} MB，measurements {} 行，另有 {} 张空表，用时 {:.1} 秒）",
        args.path.display(),
        size as f64 / 1_048_576.0,
        args.rows,
        args.tables,
        started.elapsed().as_secs_f64()
    );
    if args.register {
        if register(&args.path)? {
            println!("已添加连接“{CONN_NAME}”，在 Rain Data 里刷新连接列表或重新打开即可看到");
        } else {
            println!("这个文件的连接已经存在");
        }
    }
    if let Some(addr) = &args.redis {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let n = rt.block_on(seed_redis(addr, &args.redis_password, args.redis_db))?;
        println!(
            "已写入 Redis {addr} 的 {} 号数据库，{n} 个示例键（前缀 sample:）",
            args.redis_db
        );
        if args.register {
            if register_redis(addr, &args.redis_password, args.redis_db)? {
                println!("已添加连接“{REDIS_CONN_NAME}”");
            } else {
                println!("这台 Redis 的连接已经存在");
            }
        }
    }
    Ok(())
}

fn redis_options(host: String, port: u16, password: String) -> ConnectOptions {
    ConnectOptions {
        kind: DbKind::Redis,
        host,
        port,
        user: String::new(),
        password,
        database: String::new(),
        file: PathBuf::new(),
        path: String::new(),
        connect_timeout: Duration::from_secs(10),
        read_only: false,
        charset: String::new(),
        time_zone: String::new(),
        init_sql: String::new(),
        ssl: SslConfig::default(),
        tls_host: String::new(),
        dialer: None,
        forward: None,
        prepared: None,
        mssql: Default::default(),
        token: None,
        sentinel: None,
        cluster: None,
        oracle: Default::default(),
    }
}

async fn redis_cmd(s: &KvSession, args: &[&[u8]]) -> Result<(), String> {
    let owned: Vec<Vec<u8>> = args.iter().map(|a| a.to_vec()).collect();
    match s.exec(&owned).await.map_err(|e| e.to_string())? {
        Resp::Error { value } => Err(value),
        _ => Ok(()),
    }
}

/// 删掉以前的 sample: 键，再写入一组用来点界面的数据。返回写入的键数。
async fn seed_redis(addr: &str, password: &str, db: u32) -> Result<usize, Box<dyn Error>> {
    let (host, port) =
        rain_data::model::parse_addr(addr, 6379).ok_or("Redis 地址应写成 主机:端口")?;
    let s = KvSession::connect(
        &redis_options(host, port, password.to_string()),
        db,
        Some(Duration::from_secs(30)),
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut cursor = "0".to_string();
    loop {
        let (next, names) = s
            .scan_names(&cursor, "sample:*", None, true, 500)
            .await
            .map_err(|e| e.to_string())?;
        if !names.is_empty() {
            let keys: Vec<Bytes> = names.into_iter().map(Bytes::from).collect();
            s.delete(&keys).await.map_err(|e| e.to_string())?;
        }
        if next == "0" {
            break;
        }
        cursor = next;
    }
    redis_cmd(&s, &[b"SET", b"sample:string:hello", "你好 😀".as_bytes()]).await?;
    redis_cmd(
        &s,
        &[
            b"SET",
            b"sample:string:json",
            r#"{"name":"雨","ok":true}"#.as_bytes(),
        ],
    )
    .await?;
    redis_cmd(&s, &[b"SET", b"sample:string:bin", &[0, 255, 1, 2]]).await?;
    redis_cmd(&s, &[b"SET", b"sample:ttl:session", b"token"]).await?;
    redis_cmd(&s, &[b"PEXPIRE", b"sample:ttl:session", b"86400000"]).await?;
    redis_cmd(
        &s,
        &[
            b"HSET",
            b"sample:hash:user",
            b"name",
            "雨".as_bytes(),
            b"city",
            "杭州".as_bytes(),
        ],
    )
    .await?;
    redis_cmd(&s, &[b"RPUSH", b"sample:list:queue", b"a", b"b", b"c"]).await?;
    redis_cmd(&s, &[b"SADD", b"sample:set:tags", b"redis", b"valkey"]).await?;
    redis_cmd(
        &s,
        &[
            b"ZADD",
            b"sample:zset:rank",
            b"1",
            b"a",
            b"2",
            b"b",
            b"3",
            b"c",
        ],
    )
    .await?;
    redis_cmd(
        &s,
        &[
            b"XADD",
            b"sample:stream:events",
            b"*",
            b"user",
            b"1",
            b"action",
            b"login",
        ],
    )
    .await?;
    redis_cmd(&s, &[b"SET", b"sample:app:user:1:name", "小雨".as_bytes()]).await?;
    redis_cmd(
        &s,
        &[b"SET", b"sample:app:user:1:email", b"xiao@example.com"],
    )
    .await?;
    redis_cmd(&s, &[b"SET", b"sample:app:shop:order:9:item:1", b"tea"]).await?;
    redis_cmd(&s, &[b"SET", b"sample:app:shop:order:9:item:2", b"cup"]).await?;
    let mut bin_key = b"sample:bin:".to_vec();
    bin_key.extend_from_slice(&[0xff, 0x00, 0xfe]);
    redis_cmd(&s, &[b"SET", &bin_key, &[0x00, 0xff]]).await?;
    let script = b"for i=1,2000 do redis.call('HSET','sample:hash:big','f'..i,'v'..i); redis.call('ZADD','sample:zset:big',i,'m'..i) end return 1";
    redis_cmd(&s, &[b"EVAL", script, b"0"]).await?;
    Ok(16)
}

/// 添加 Redis 连接。同一主机和端口已经有连接时不重复添加，有密码时写入密码库。
fn register_redis(addr: &str, password: &str, db: u32) -> Result<bool, Box<dyn Error>> {
    let (host, port) =
        rain_data::model::parse_addr(addr, 6379).ok_or("Redis 地址应写成 主机:端口")?;
    let store = ConnStore::new(default_data_dir().join("connections.json"));
    let mut created = false;
    let id = store.modify(|list| {
        if let Some(c) = list
            .iter()
            .find(|c| c.kind == DbKind::Redis && c.host == host && c.port() == port)
        {
            return Ok::<_, StoreError>(c.id.clone());
        }
        created = true;
        let mut c = Connection {
            id: new_id(),
            name: REDIS_CONN_NAME.into(),
            kind: DbKind::Redis,
            host: host.clone(),
            port,
            password: password.into(),
            save_password: !password.is_empty(),
            database: db.to_string(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            note: "cargo run --example dev_db -- --redis 生成".into(),
            created_at: Some(Local::now()),
            ..Default::default()
        };
        c.normalize();
        let id = c.id.clone();
        list.push(c);
        Ok(id)
    })?;
    if !password.is_empty() {
        let secrets = Secrets::new(Box::new(FileBackend::open(&default_data_dir())?));
        secrets.set(&id, PASSWORD, password)?;
    }
    Ok(created)
}
