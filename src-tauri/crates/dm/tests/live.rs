//! 连真实的 DM8 测试。`DM_TEST` 是逗号分隔的 `主机:端口`，没有设置时跳过；
//! `DM_TEST_PASSWORD` 是 `SYSDBA` 的密码。会新建并删除以 `RDT_` 开头的对象。
//! `DM_TEST_GM` 是打开了国密 SSL 的服务器，证书用 `tests/gm` 里的。

use std::time::{Duration, Instant};

use dm::{CertError, Connection, Error, GmOptions, Options, Reply, Tls, TlsOptions, Value, Verify};
use tokio::net::TcpStream;

fn options() -> Options {
    Options {
        user: "SYSDBA".into(),
        password: std::env::var("DM_TEST_PASSWORD").unwrap_or_else(|_| "SYSDBA".into()),
        read_only: false,
        compress: false,
        tls: Tls::Off,
        app_name: "rain-data".into(),
        host_name: "测试机".into(),
    }
}

fn servers() -> Vec<String> {
    let v = std::env::var("DM_TEST").unwrap_or_default();
    let v: Vec<String> = v
        .split(',')
        .filter(|s| !s.is_empty())
        .map(Into::into)
        .collect();
    if v.is_empty() {
        eprintln!("DM_TEST is not set, skipped");
    }
    v
}

async fn open(addr: &str, opts: &Options) -> Connection {
    let tcp = TcpStream::connect(addr).await.unwrap();
    Connection::open(tcp, opts).await.unwrap()
}

async fn run(c: &mut Connection, sql: &str) -> Reply {
    match c.execute(sql).await {
        Ok(r) => r,
        Err(e) => panic!("{e}: {}", sql.chars().take(200).collect::<String>()),
    }
}

async fn rows(c: &mut Connection, limit: usize) -> Vec<Vec<Value>> {
    let mut out = Vec::new();
    loop {
        let batch = c.fetch(limit).await.unwrap();
        if batch.is_empty() {
            return out;
        }
        out.extend(batch);
    }
}

fn show(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Text(s) => s.clone(),
        Value::Bytes { data, len } => format!("{:02x?}/{len}", &data[..]),
    }
}

async fn query(c: &mut Connection, sql: &str) -> Vec<Vec<String>> {
    run(c, sql).await;
    let rows = rows(c, usize::MAX).await;
    rows.iter().map(|r| r.iter().map(show).collect()).collect()
}

async fn one(c: &mut Connection, sql: &str) -> String {
    query(c, sql).await.remove(0).remove(0)
}

fn code(r: Result<Reply, Error>) -> i32 {
    match r {
        Err(Error::Server { code, .. }) => code,
        r => panic!("{r:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn live() {
    for addr in servers() {
        for compress in [false, true] {
            let opts = Options {
                compress,
                ..options()
            };
            let mut c = open(&addr, &opts).await;
            println!(
                "{addr}: {} {} cipher {:?} session {:?}",
                c.version(),
                c.encoding().name(),
                c.cipher(),
                c.session_id()
            );
            values(&mut c).await;
            large_objects(&mut c).await;
            streaming(&mut c).await;
            statements(&mut c).await;
            transactions(&mut c).await;
            cancel(&mut c, &addr).await;
            c.close().await;
        }
        login(&addr).await;
    }
}

/// 国密 SSL：校验到各级、客户端证书、出错的原因，以及加密之后读写大量数据。
#[tokio::test(flavor = "multi_thread")]
async fn gm_ssl() {
    let Ok(addr) = std::env::var("DM_TEST_GM") else {
        eprintln!("DM_TEST_GM is not set, skipped");
        return;
    };
    let root = include_str!("gm/root.pem");
    let client = include_str!("gm/client.pem");
    let key = include_str!("gm/client-key.pem");
    let good = GmOptions {
        host: "localhost".into(),
        verify: Verify::Full,
        ca: Some(root.into()),
        client: Some((client.into(), key.into(), "1234".into())),
    };
    let connect = async |gm: GmOptions, prefer: bool| {
        let t = TlsOptions {
            connector: None,
            gm,
        };
        let opts = Options {
            tls: if prefer {
                Tls::Prefer(t)
            } else {
                Tls::Require(t)
            },
            ..options()
        };
        let tcp = TcpStream::connect(&addr).await.unwrap();
        Connection::open(tcp, &opts).await
    };
    let mut c = connect(good.clone(), false).await.unwrap();
    println!("{addr}: {:?} cipher {:?}", c.gm_suite(), c.cipher());
    assert!(c.is_tls() && c.gm_suite().is_some());
    values(&mut c).await;
    large_objects(&mut c).await;
    streaming(&mut c).await;
    statements(&mut c).await;
    c.close().await;

    let plain = GmOptions {
        host: "10.0.0.1".into(),
        verify: Verify::None,
        ca: None,
        client: good.client.clone(),
    };
    connect(plain.clone(), true).await.unwrap().close().await;
    let ca_only = GmOptions {
        host: "10.0.0.1".into(),
        verify: Verify::Ca,
        ..good.clone()
    };
    connect(ca_only, false).await.unwrap().close().await;

    let cert = async |gm: GmOptions| match connect(gm, true).await {
        Err(Error::Cert(e)) => e,
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("connected"),
    };
    let with = |f: &dyn Fn(&mut GmOptions)| {
        let mut o = good.clone();
        f(&mut o);
        o
    };
    assert_eq!(
        cert(with(&|o| o.host = "10.0.0.1".into())).await,
        CertError::Host("10.0.0.1".into())
    );
    assert_eq!(cert(with(&|o| o.ca = None)).await, CertError::NoCa);
    assert_eq!(
        cert(with(&|o| o.ca = Some(client.into()))).await,
        CertError::Untrusted
    );
    // DM8 不请求客户端证书，不填也能连接。
    let c = connect(with(&|o| o.client = None), true).await;
    c.unwrap().close().await;
    assert_eq!(
        cert(with(&|o| o.client.as_mut().unwrap().2 = "x".into())).await,
        CertError::Password
    );
    let tcp = TcpStream::connect(&addr).await.unwrap();
    let r = Connection::open(tcp, &options()).await;
    assert!(matches!(r, Err(Error::TlsRequired)));
}

/// 小数按列的精度补零，服务器转成文本时有的不补。
fn trim(s: &str) -> &str {
    if s.contains('.') && !s.contains(['+', '\'']) {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// 每种类型显示的文本和服务器自己转换的一样。
async fn values(c: &mut Connection) {
    let mut wrong = Vec::new();
    for e in [
        "cast(-128 as tinyint)",
        "cast(-32768 as smallint)",
        "cast(-2147483648 as int)",
        "cast(9223372036854775807 as bigint)",
        "cast(1.5 as dec(10, 2))",
        "cast(0 as dec(10, 2))",
        "cast(-0.05 as dec(10, 2))",
        "cast(12345678901234567890123456789012345678 as dec(38, 0))",
        "cast(-1234567.891 as number)",
        "cast(100 as number)",
        "cast(0.001 as number)",
        "cast('达梦𠀀' as varchar(50))",
        "cast('ab' as char(5))",
        "date '2024-05-06'",
        "date '1000-01-01'",
        "date '9999-12-31'",
        "time '07:08:09'",
        "cast('07:08:09.123' as time(3))",
        "cast('2024-05-06 07:08:09.123456' as timestamp(6))",
        "cast('2024-05-06 07:08:09' as timestamp(6))",
        "cast('2024-05-06 07:08:09' as datetime(0))",
        "cast('2024-05-06 07:08:09.123456789' as timestamp(9))",
        "cast('2024-05-06 07:08:09.123 -03:30' as timestamp(3) with time zone)",
        "interval '1-2' year to month",
        "interval '-3' month",
        "interval '3 04:05:06.789' day to second",
        "interval '-0.000001' second",
        "interval '5:06' hour to minute",
        "cast(1 as bit)",
    ] {
        let sql = format!("select {e}, cast({e} as varchar(200)) from dual");
        let r = query(c, &sql).await.remove(0);
        if trim(&r[0]) != trim(&r[1]) {
            wrong.push(format!("{e}: got {:?}, server {:?}", r[0], r[1]));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    assert_eq!(
        query(
            c,
            "select null, 0x00ff, cast(0.1 as double), cast(0.1 as real)"
        )
        .await[0],
        ["NULL", "[00, ff]/2", "0.1", "0.1"]
    );

    // 本地时区的列随会话时区变化。
    run(c, "drop table if exists RDT_Z").await;
    run(
        c,
        "create table RDT_Z(A timestamp(6) with local time zone, \"中文列\" int identity)",
    )
    .await;
    let own = c.time_zone();
    run(
        c,
        "insert into RDT_Z(A) values('2024-05-06 07:08:09.123456')",
    )
    .await;
    for zone in ["+02:00", "-05:30", "+08:00"] {
        run(c, &format!("set time zone '{zone}'")).await;
        let r = query(c, "select A, cast(A as varchar(100)) from RDT_Z").await;
        assert_eq!(r[0][0], r[0][1], "{zone}");
    }
    assert_eq!(c.time_zone(), 480);
    let sign = if own < 0 { '-' } else { '+' };
    let own = own.unsigned_abs();
    run(
        c,
        &format!("set time zone '{sign}{:02}:{:02}'", own / 60, own % 60),
    )
    .await;

    let r = run(c, "select \"中文列\" as X, A, 1 + 1 from RDT_Z t").await;
    let col = &r.columns[0];
    assert_eq!(
        (&*col.name, &*col.base_name, &*col.table, &*col.schema),
        ("X", "中文列", "RDT_Z", "SYSDBA")
    );
    assert!(col.auto_increment && !col.nullable && r.columns[1].local_tz);
    assert_eq!(r.columns[2].table, "");
    run(c, "drop table RDT_Z").await;
}

async fn large_objects(c: &mut Connection) {
    run(c, "drop table if exists RDT_L").await;
    run(c, "create table RDT_L(ID int, B blob, C clob)").await;
    let sizes = [0usize, 1, 2000, 32000, 32001, 100_000, 1_500_000];
    for (i, n) in sizes.iter().enumerate() {
        let hex: String = (0..*n).map(|k| format!("{:02x}", k % 251)).collect();
        let text: String = "达a梦".chars().cycle().take(*n).collect();
        // 空的十六进制字面量不能写。
        let blob = if *n == 0 {
            "empty_blob()".into()
        } else {
            format!("0x{hex}")
        };
        let r = run(
            c,
            &format!("insert into RDT_L values({i}, {blob}, '{text}')"),
        )
        .await;
        assert_eq!(r.affected, Some(1));
    }
    run(c, "insert into RDT_L values(99, null, null)").await;
    for limit in [16, 32000, 50_000, usize::MAX] {
        run(c, "select B, C, ID from RDT_L order by ID").await;
        let got = rows(c, limit).await;
        assert_eq!(got.len(), sizes.len() + 1);
        for (i, n) in sizes.iter().enumerate() {
            let want: Vec<u8> = (0..(*n).min(limit)).map(|k| (k % 251) as u8).collect();
            let Value::Bytes { data, len } = &got[i][0] else {
                panic!("{:?}", got[i][0]);
            };
            assert_eq!((data.as_ref(), *len), (&want[..], *n), "limit {limit}");
            let text: String = "达a梦".chars().cycle().take(*n).collect();
            assert!(got[i][1] == Value::Text(text), "clob {n}");
            assert_eq!(got[i][2], Value::Text(i.to_string()));
        }
        assert_eq!(got[sizes.len()][..2], [Value::Null, Value::Null]);
    }
    run(c, "drop table RDT_L").await;
}

async fn streaming(c: &mut Connection) {
    let sql = "select level, rpad('x', 100, 'x') from dual connect by level <= 50000";
    run(c, sql).await;
    let got = rows(c, 0).await;
    assert_eq!(got.len(), 50000);
    assert_eq!(got[49999][0], Value::Text("50000".into()));
    // 读到一半换别的语句。
    run(c, sql).await;
    assert!(!c.fetch(0).await.unwrap().is_empty());
    assert!(!c.fetch(0).await.unwrap().is_empty());
    assert_eq!(one(c, "select 7").await, "7");
    assert!(c.fetch(0).await.unwrap().is_empty());
    // 读的过程中出错，会话还能用。
    run(
        c,
        "select 1 / (3000 - level) from dual connect by level <= 5000",
    )
    .await;
    let e = loop {
        match c.fetch(0).await {
            Ok(b) => assert!(!b.is_empty()),
            Err(e) => break e,
        }
    };
    assert!(matches!(e, Error::Server { .. }), "{e}");
    assert!(!c.is_broken());
    let r = run(c, "select 1 from dual where 1 = 0").await;
    assert_eq!((r.columns.len(), r.affected), (1, None));
    assert!(c.fetch(0).await.unwrap().is_empty());
}

async fn statements(c: &mut Connection) {
    assert_eq!(code(c.execute("select * from RDT_NONE").await), -2106);
    assert_eq!(code(c.execute("selec 1").await), -2007);
    let r = run(c, "select 1 a from dual; select 2 b, 3 c from dual").await;
    assert_eq!((r.sql_type, r.columns.len()), (dm::SQL_BLOCK, 1));
    assert_eq!(rows(c, 0).await.len(), 1);
    let r = c.next_result().await.unwrap().unwrap();
    assert_eq!(r.columns.len(), 2);
    assert_eq!(rows(c, 0).await.len(), 1);
    assert!(c.next_result().await.unwrap().is_none());

    run(c, "begin dbms_output.enable(null); end;").await;
    let r = run(c, "begin dbms_output.put_line('一'); print 'two'; end;").await;
    assert_eq!(r.print, "一\ntwo\n");
    let r = run(c, "create or replace procedure RDT_P as begin x := 1; end;").await;
    assert!(r.print.contains("-2120"), "{}", r.print);
    run(c, "drop procedure RDT_P").await;

    assert!(!run(c, "explain select 1").await.plan.unwrap().is_empty());
    run(c, "set schema SYS").await;
    assert_eq!(c.schema(), "SYS");
    run(c, "set schema SYSDBA").await;
    assert_eq!(c.schema(), "SYSDBA");

    // 自定义类型的列只显示类型名，不影响别的列。先删掉上一次失败时留下的表。
    run(c, "drop table if exists RDT_O").await;
    for sql in [
        "create or replace type RDT_I as object(X int, Y varchar(10))",
        "create or replace type RDT_V as varray(3) of RDT_I",
        "create or replace type RDT_T as object(A dec(10, 2), V RDT_V, I RDT_I)",
        "create table RDT_O(O RDT_T, ID int, N RDT_V)",
        "insert into RDT_O values(RDT_T(1, RDT_V(RDT_I(1, 'a')), null), 1, null)",
    ] {
        run(c, sql).await;
    }
    assert_eq!(
        query(c, "select O, ID, N from RDT_O").await,
        [["[RDT_T]", "1", "NULL"]]
    );
    for sql in [
        "drop table RDT_O",
        "drop type RDT_T",
        "drop type RDT_V",
        "drop type RDT_I",
    ] {
        run(c, sql).await;
    }
}

async fn transactions(c: &mut Connection) {
    run(c, "drop table if exists RDT_X").await;
    run(c, "create table RDT_X(A int)").await;
    c.set_auto_commit(false);
    let r = run(c, "insert into RDT_X values(1), (2)").await;
    assert_eq!(r.affected, Some(2));
    assert!(c.in_transaction());
    c.rollback().await.unwrap();
    assert!(!c.in_transaction());
    run(c, "insert into RDT_X values(3)").await;
    c.commit().await.unwrap();
    c.set_auto_commit(true);
    run(c, "update RDT_X set A = A + 1").await;
    assert!(!c.in_transaction());
    assert_eq!(query(c, "select A from RDT_X").await, [["4"]]);
    run(c, "drop table RDT_X").await;
}

async fn cancel(c: &mut Connection, addr: &str) {
    let id = c.session_id().unwrap();
    let addr = addr.to_string();
    let other = tokio::spawn(async move {
        let mut o = open(&addr, &options()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        run(&mut o, &format!("sp_cancel_session_operation({id})")).await;
    });
    let start = Instant::now();
    let r = c
        .execute(
            "select count(*) from (select level a from dual connect by level <= 100000) a, \
             (select level b from dual connect by level <= 100000) b where a.a <> b.b",
        )
        .await;
    assert_eq!(code(r), -6515);
    assert!(start.elapsed() < Duration::from_secs(10));
    other.await.unwrap();
    assert_eq!(one(c, "select 5").await, "5");
}

async fn login(addr: &str) {
    let mut opts = options();
    opts.read_only = true;
    let mut c = open(addr, &opts).await;
    assert_eq!(code(c.execute("create table RDT_RO(A int)").await), -6506);
    opts.password = "wrong".into();
    let tcp = TcpStream::connect(addr).await.unwrap();
    match Connection::open(tcp, &opts).await {
        Err(Error::Server { code: -2501, .. }) => {}
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("logged in with a wrong password"),
    }
    // 中途放弃的请求让连接不能再用，不会把响应错配给下一条语句。
    let wait = c.execute(
        "select count(*) from (select level a from dual connect by level <= 1000000) where a > 0",
    );
    let r = tokio::time::timeout(Duration::from_millis(1), wait).await;
    assert!(r.is_err(), "{r:?}");
    assert!(matches!(c.execute("select 1").await, Err(Error::Broken)));
}
