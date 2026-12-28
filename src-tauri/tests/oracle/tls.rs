use std::path::Path;

use rain_data::core::db::SslMode;

use super::oracle::{Server, first, tab_on};
use super::*;

/// 证书是 tests/docker/oracle-tls 里的：服务器证书的主机名是 docker 网络里的服务名 oracle。
const CERT_DN: &str = "CN=oracle,O=Rain Data";
const WALLET_PASSWORD: &str = "Rain_wallet1";

fn wallet(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/docker/oracle-tls")
        .join(name)
        .display()
        .to_string()
}

struct Tls<'a> {
    f: &'a Fixture,
    base: Connection,
}

impl Tls<'_> {
    fn conn(&self, mode: SslMode, dir: &str, dn: &str) -> Connection {
        let mut c = self.base.clone();
        c.ssl.mode = mode;
        c.oracle.wallet_dir = wallet(dir);
        c.oracle.cert_dn = dn.into();
        c
    }

    /// 连上并确认会话是加密的。
    async fn works(&self, c: Connection) {
        let id = self.f.save(c);
        let tab = tab_on(self.f, &id, "").await;
        let sql = "SELECT SYS_CONTEXT('USERENV', 'NETWORK_PROTOCOL') FROM dual";
        assert_eq!(first(self.f, &tab, sql).await[0], "tcps");
        self.f.pool.close(&id);
    }

    async fn fails(&self, c: Connection, code: &str) {
        let id = self.f.save(c);
        let e = self.f.pool.open(&id, None).await.unwrap_err();
        assert!(e.to_string().contains(code), "应报 {code}：{e}");
        self.f.pool.close(&id);
    }
}

/// 加密连接（TCPS）：证书正确和错误、钱包、连接描述，以及经 SSH 隧道和代理。
pub async fn run(f: &Fixture, server: &Server, password: &str, c: &Containers) {
    let mut base = server.conn("system", password);
    base.port = c.port("oracle", "2484");
    let t = Tls { f, base };
    use SslMode::{VerifyCa, VerifyFull};

    t.works(t.conn(VerifyCa, "trust", "")).await;
    t.works(t.conn(VerifyFull, "trust", CERT_DN)).await;
    // 别的 CA、主机名和证书不符、DN 不符。
    t.fails(t.conn(VerifyCa, "wrong", ""), "ORA-29024").await;
    t.fails(t.conn(VerifyFull, "trust", ""), "ORA-29002").await;
    t.fails(t.conn(VerifyFull, "trust", "CN=other"), "ORA-29003")
        .await;

    // 经 SSH 隧道：主机名是隧道另一端看到的，仍然按它核对证书。
    let ssh = f.ssh(ssh_host(c.port("ssh", "22")), vec![]);
    let mut tunneled = t.conn(VerifyFull, "trust", "");
    tunneled.host = "oracle".into();
    tunneled.port = 2484;
    tunneled.ssh_id = ssh.clone();
    t.works(tunneled.clone()).await;
    tunneled.oracle.cert_dn = "CN=other".into();
    t.fails(tunneled, "ORA-29003").await;

    // 连接描述里第一个地址连不上，换第二个；两个地址各有自己的转发端口。
    let mut tns = t.conn(SslMode::Disable, "trust", "");
    tns.ssl.mode = VerifyFull;
    tns.ssh_id = ssh;
    tns.oracle.descriptor = "(DESCRIPTION=(ADDRESS_LIST=(LOAD_BALANCE=OFF)(FAILOVER=ON)\
         (ADDRESS=(PROTOCOL=TCPS)(HOST=oracle)(PORT=2))\
         (ADDRESS=(PROTOCOL=TCPS)(HOST=oracle)(PORT=2484)))\
         (CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))"
        .into();
    t.works(tns.clone()).await;
    tns.oracle.descriptor = tns.oracle.descriptor.replace("PORT=2484", "PORT=3");
    let e = f.pool.open(&f.save(tns), None).await.unwrap_err();
    assert_eq!(e.msg.i18n, "err.ssh.channelFailed", "{e}");

    let (port, count) = socks5_proxy().await;
    let mut proxied = t.conn(VerifyFull, "trust", CERT_DN);
    proxied.proxy_mode = ProxyMode::Custom;
    proxied.proxy = ProxyConfig {
        kind: ProxyKind::Socks5,
        host: "127.0.0.1".into(),
        port,
        ..Default::default()
    };
    t.works(proxied).await;
    assert!(count.load(Ordering::SeqCst) >= 2, "会话没有经过代理");

    // 要求客户端证书：只有信任证书的钱包被拒绝，带客户端证书、要密码的钱包能连上。
    let out = c
        .compose(&[
            "exec",
            "-T",
            "oracle",
            "bash",
            "-c",
            "cd $ORACLE_HOME/network/admin \
             && sed -i 's/^SSL_CLIENT_AUTHENTICATION.*/SSL_CLIENT_AUTHENTICATION = TRUE/' listener.ora sqlnet.ora \
             && lsnrctl reload && echo 'ALTER SYSTEM REGISTER;' | sqlplus -s / as sysdba",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let dir = std::env::temp_dir().join(format!("rain-wallet-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(
        Path::new(&wallet("client")).join("ewallet.p12"),
        dir.join("ewallet.p12"),
    )
    .unwrap();
    let mut mutual = t.conn(VerifyFull, "client", CERT_DN);
    t.works(mutual.clone()).await;
    mutual.oracle.wallet_dir = dir.display().to_string();
    let e = f.pool.open(&f.save(mutual.clone()), None).await;
    assert_eq!(e.unwrap_err().msg.i18n, "err.oracle.walletPassword");
    mutual.ssl.password = "wrong".into();
    let e = f.pool.open(&f.save(mutual.clone()), None).await;
    assert_eq!(e.unwrap_err().msg.i18n, "err.oracle.walletInvalid");
    mutual.ssl.password = WALLET_PASSWORD.into();
    t.works(mutual).await;
    std::fs::remove_dir_all(&dir).unwrap();
    t.fails(t.conn(VerifyFull, "trust", CERT_DN), "ORA-").await;
}
