//! 加密连接：普通 SSL、国密 SSL、SM4 通信加密，以及经 SSH 隧道连接。

use super::dameng::{PASSWORD, Server};
use super::oracle::tab_on;
use super::*;
use rain_data::error::ApiResult;

const GM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/dm/tests/gm/");
const GM_PROJECT: &[&str] = &["-p", "rain-data-it-dameng-gm", "--profile", "dameng-gm"];

/// 连接并查询一次，返回显示的服务器版本。
async fn open(f: &Fixture, conn: Connection) -> ApiResult<String> {
    let id = f.save(conn);
    let r = f.pool.open(&id, None).await;
    if r.is_ok() {
        let tab = tab_on(f, &id, "").await;
        // 超过一条加密记录的长度。
        let long = "加密x".repeat(20_000);
        let v = query_one(f, &tab, &format!("SELECT '{long}'"), 0).await;
        assert_eq!(v, long);
        f.pool.tab_close(&tab.id);
    }
    f.pool.close(&id);
    r.map(|i| i.server_version)
}

/// 连接失败，返回原因的国际化 key。
async fn reason(f: &Fixture, conn: Connection) -> String {
    let e = open(f, conn).await.unwrap_err();
    assert_eq!(e.code, 300001, "{e}");
    let v = serde_json::to_string(&e).unwrap();
    v.split('"')
        .find(|s| s.starts_with("err.dameng."))
        .unwrap_or(&v)
        .to_string()
}

fn with(server: &Server, mode: SslMode, f: impl FnOnce(&mut Connection)) -> Connection {
    let mut c = server.conn("SYSDBA", PASSWORD);
    c.ssl.mode = mode;
    f(&mut c);
    c
}

pub async fn run(c: &Containers) {
    let f = Fixture::new();
    std::fs::create_dir_all(&f.dir).unwrap();
    tls(&f, c).await;
    let build = compose_in(GM_PROJECT, &["build", "dameng-gm"])
        .output()
        .unwrap();
    if build.status.success() {
        let gm = Containers::start(GM_PROJECT, &["dameng-gm"]);
        gm_ssl(&f, &gm).await;
    } else {
        assert!(
            std::env::var_os("RAIN_DATA_DAMENG_IMAGE").is_none(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        eprintln!(
            "国密 SSL 的镜像没有编译成功，跳过这一部分：{}",
            String::from_utf8_lossy(&build.stderr)
        );
    }
}

async fn tls(f: &Fixture, c: &Containers) {
    let copy = |from: &str, to: &str| {
        let to = f.dir.join(to).display().to_string();
        let out = c
            .compose(&["cp", &format!("dameng-tls:/opt/dmdbms/bin/{from}"), &to])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        to
    };
    let ca = copy("server_ssl/ca-cert.pem", "dm-ca.pem");
    let cert = copy("client_ssl/SYSDBA/client-cert.pem", "dm-cert.pem");
    let key = copy("client_ssl/SYSDBA/client-key.pem", "dm-key.pem");
    let server = Server::new(&format!("127.0.0.1:{}", c.port("dameng-tls", "5236")));
    let client = |c: &mut Connection| {
        c.ssl.cert_file = cert.clone();
        c.ssl.key_file = key.clone();
    };
    for mode in [SslMode::Prefer, SslMode::Require] {
        let v = open(f, with(&server, mode, client)).await.unwrap();
        assert!(v.ends_with("(TLS, SM4_CBC)"), "{v}");
    }
    let v = open(
        f,
        with(&server, SslMode::VerifyCa, |c| {
            client(c);
            c.ssl.ca_file = ca.clone();
        }),
    )
    .await
    .unwrap();
    assert!(v.contains("TLS"), "{v}");
    // 证书签给 server，和 127.0.0.1 不一致；系统也不信任它的 CA。
    let e = open(
        f,
        with(&server, SslMode::VerifyFull, |c| c.ssl.ca_file = ca.clone()),
    )
    .await;
    assert_eq!(e.unwrap_err().code, 300001);
    let e = open(f, with(&server, SslMode::VerifyCa, client)).await;
    assert_eq!(e.unwrap_err().code, 300001);
    assert_eq!(
        reason(f, with(&server, SslMode::Disable, |_| {})).await,
        "err.dameng.sslRequired"
    );

    // 经 SSH 隧道连接内网地址。
    let ssh = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    let mut conn = with(&server, SslMode::Require, client);
    conn.host = "dameng-tls".into();
    conn.port = 5236;
    conn.ssh_id = ssh;
    assert!(open(f, conn).await.unwrap().contains("TLS"));
}

async fn gm_ssl(f: &Fixture, c: &Containers) {
    let mut server = Server::new(&format!("127.0.0.1:{}", c.port("dameng-gm", "5236")));
    let file = |n: &str| format!("{GM}{n}");
    let root = |c: &mut Connection| c.ssl.ca_file = file("root.pem");
    for mode in [SslMode::Prefer, SslMode::Require] {
        let v = open(f, with(&server, mode, |_| {})).await.unwrap();
        assert!(v.ends_with("(TLCP ECC_SM4_CBC_SM3)"), "{v}");
    }
    open(f, with(&server, SslMode::VerifyCa, root))
        .await
        .unwrap();
    assert_eq!(
        reason(f, with(&server, SslMode::VerifyCa, |_| {})).await,
        "err.dameng.gmNoCa"
    );
    assert_eq!(
        reason(
            f,
            with(&server, SslMode::VerifyCa, |c| c.ssl.ca_file =
                file("client.pem"))
        )
        .await,
        "err.dameng.gmUntrusted"
    );
    assert_eq!(
        reason(f, with(&server, SslMode::VerifyFull, root)).await,
        "err.dameng.gmHost"
    );
    assert_eq!(
        reason(f, with(&server, SslMode::Disable, |_| {})).await,
        "err.dameng.sslRequired"
    );
    server.host = "localhost".into();
    let client = |pw: &'static str| {
        move |c: &mut Connection| {
            c.ssl.ca_file = format!("{GM}root.pem");
            c.ssl.cert_file = format!("{GM}client.pem");
            c.ssl.key_file = format!("{GM}client-key.pem");
            c.ssl.password = pw.into();
        }
    };
    open(f, with(&server, SslMode::VerifyFull, client("1234")))
        .await
        .unwrap();
    assert_eq!(
        reason(f, with(&server, SslMode::VerifyFull, client("x"))).await,
        "err.dameng.gmKeyPassword"
    );
}

/// 服务器没有打开 SSL：“优先”用明文，“必须”报错。
pub async fn plain(f: &Fixture, server: &Server) {
    let v = open(f, with(server, SslMode::Prefer, |_| {}))
        .await
        .unwrap();
    assert!(!v.contains("TLS"), "{v}");
    for mode in [SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
        assert_eq!(
            reason(f, with(server, mode, |_| {})).await,
            "err.dameng.noSsl"
        );
    }
}
