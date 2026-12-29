//! 读取 DBeaver 工作区里的连接配置（`.dbeaver/data-sources*.json`）。
//! 已保存的用户名和密码在同目录的 `credentials-config.json`：前 16 字节是初始向量，
//! 其余是用固定密钥 AES-128-CBC 加密的 JSON。密码存在 Eclipse 安全存储里时读不到，只导入连接。

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde_json::Value;

use super::navicat::aes128_cbc_decrypt;
use crate::core::db::{DbKind, OracleRole, SslMode, mssql::MssqlAuth, oracle::net};
use crate::core::proxy::{ProxyConfig, ProxyKind};
use crate::core::ssh::SshAuth;
use crate::model::{Connection, MAX_KEEPALIVE, ProxyMode, SshProfile, parse_addr};

const CREDENTIALS_KEY: &[u8; 16] = &[
    0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a,
];

/// DBeaver 默认工作区的配置目录，不存在时返回 None。
pub fn default_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = dirs::home_dir()?.join("Library");
    #[cfg(not(target_os = "macos"))]
    let base = dirs::data_dir()?;
    let dir = base
        .join("DBeaverData")
        .join("workspace6")
        .join("General")
        .join(".dbeaver");
    dir.is_dir().then_some(dir)
}

/// 和 data-sources 文件对应的凭据文件：`data-sources-2.json` 先找 `credentials-config-2.json`，再找 `credentials-config.json`。
pub fn credential_files(data_sources: &Path) -> Vec<PathBuf> {
    let Some(dir) = data_sources.parent() else {
        return Vec::new();
    };
    let stem = data_sources
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let mut out = Vec::new();
    if let Some(suffix) = stem.strip_prefix("data-sources").filter(|s| !s.is_empty()) {
        out.push(dir.join(format!("credentials-config{suffix}.json")));
    }
    out.push(dir.join("credentials-config.json"));
    out
}

/// 解密 credentials-config.json，内容是 `{连接 ID: {"#connection": {user, password}, "network/ssh_tunnel": {...}}}`。
pub fn decrypt_credentials(data: &[u8]) -> Option<Value> {
    if data.len() <= 16 {
        return None;
    }
    let (iv, rest) = data.split_at(16);
    let plain = aes128_cbc_decrypt(CREDENTIALS_KEY, iv.try_into().ok()?, rest)?;
    serde_json::from_slice(&plain).ok()
}

/// 按文件里的顺序读取 connections 对象。
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Entries;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Entries, A::Error> {
                let mut out = Vec::new();
                while let Some(e) = m.next_entry::<String, Value>()? {
                    out.push(e);
                }
                Ok(Entries(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[derive(Deserialize)]
struct File {
    connections: Option<Entries>,
}

fn text(v: Option<&Value>) -> String {
    raw(v).trim().to_string()
}

/// 字符串、数字和布尔值都转成文本，不去掉首尾空格（密码用）。
fn raw(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn first(items: impl IntoIterator<Item = String>) -> String {
    items
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// 只填了 JDBC URL 的连接：`jdbc:mysql://host:port/db?…` 取出主机、端口和数据库。
fn parse_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.trim().strip_prefix("jdbc:").unwrap_or(url);
    let (_, rest) = rest.split_once("://")?;
    let rest = rest.split(['?', ';']).next()?;
    let (addr, db) = rest.split_once('/').unwrap_or((rest, ""));
    let addr = addr.rsplit_once('@').map_or(addr, |(_, a)| a);
    let (host, port) = parse_addr(addr.split(',').next()?, 0)?;
    Some((host, port, db.to_string()))
}

/// Oracle 连接的服务名、身份和连接描述。名称里的 `@dbeaver-…@` 是文件里的写法。
fn oracle(c: &mut Connection, cfg: &Value) {
    let find = |group: &str, k: &str| text(cfg.get(group).and_then(|g| g.get(k)));
    let prop = |k: &str| find("provider-properties", k);
    let internal = |k: &str| prop(&format!("@dbeaver-{k}@"));
    let role = first([
        prop("oracle.logon-as"),
        find("auth-properties", "oracle.logon-as"),
        internal("internal-logon"),
    ]);
    c.oracle.role = match role.to_ascii_uppercase().as_str() {
        "SYSDBA" => OracleRole::Sysdba,
        "SYSOPER" => OracleRole::Sysoper,
        _ => OracleRole::Default,
    };
    let database = std::mem::take(&mut c.database);
    let url = text(cfg.get("url"));
    let target = url.split_once('@').map_or("", |(_, t)| t).trim();
    let by_url = match internal("connection-type").to_ascii_uppercase().as_str() {
        "TNS" => {
            let found = match target.starts_with('(') {
                true => Some(target.to_string()),
                false => net::resolve_alias(&database, &internal("tns-path")),
            };
            c.oracle.descriptor = found.unwrap_or(database);
            return;
        }
        "CUSTOM" => true,
        _ => c.host.is_empty(),
    };
    if !by_url {
        c.oracle.service = database;
        c.oracle.sid = internal("sid-service").eq_ignore_ascii_case("SID");
        return;
    }
    if target.starts_with('(') {
        c.oracle.descriptor = target.to_string();
    } else if let Some((host, port, service, sid, tls)) = net::parse_easy(target) {
        c.host = host;
        c.port = port;
        c.oracle.service = service;
        c.oracle.sid = sid;
        if tls {
            c.ssl.mode = SslMode::VerifyFull;
        }
    }
}

/// SQL Server 连接的地址、登录方式和加密。地址是 `jdbc:sqlserver://主机\实例:端口;属性=值`。
fn mssql(c: &mut Connection, cfg: &Value) {
    let url = text(cfg.get("url"));
    let mut parts = url.split(';');
    let addr = parts.next().unwrap_or("");
    let options: Vec<(String, &str)> = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim()))
        .collect();
    let prop = |group: &str, k: &str| text(cfg.get(group).and_then(|g| g.get(k)));
    let option = |k: &str| {
        let found = options.iter().find(|(n, _)| n.eq_ignore_ascii_case(k));
        first([
            prop("properties", k),
            found.map_or(String::new(), |(_, v)| v.to_string()),
        ])
    };
    if c.host.is_empty()
        && let Some((_, addr)) = addr.split_once("://")
    {
        let (host, port) = addr.rsplit_once(':').unwrap_or((addr, ""));
        c.host = host.to_string();
        c.port = port.parse().unwrap_or(0);
    }
    if c.database.is_empty() {
        c.database = first([option("databaseName"), option("database")]);
    }
    // 命名实例不填端口，向 SQL Server Browser 查询。
    if c.port == 0 && !c.host.contains(['\\', ',']) {
        c.port = DbKind::Mssql.default_port();
    }
    let auth = [
        text(cfg.get("auth-model")),
        prop("provider-properties", "@dbeaver-authentication@"),
    ]
    .join(" ")
    .to_ascii_lowercase();
    c.mssql.auth =
        if auth.contains("windows") || option("integratedSecurity").eq_ignore_ascii_case("true") {
            MssqlAuth::Windows
        } else if auth.contains("interactive")
            || option("authentication").eq_ignore_ascii_case("ActiveDirectoryInteractive")
        {
            MssqlAuth::EntraInteractive
        } else if option("authentication").eq_ignore_ascii_case("ActiveDirectoryServicePrincipal") {
            MssqlAuth::EntraPrincipal
        } else {
            MssqlAuth::Sql
        };
    if option("encrypt").eq_ignore_ascii_case("true") {
        c.ssl.mode = match option("trustServerCertificate").eq_ignore_ascii_case("false") {
            true => SslMode::VerifyFull,
            false => SslMode::Require,
        };
    }
    c.mssql.strict = option("encrypt").eq_ignore_ascii_case("strict");
}

/// ClickHouse 连接的加密和路径前缀，写在驱动属性或连接地址的参数里。
fn clickhouse(c: &mut Connection, cfg: &Value) {
    let url = text(cfg.get("url"));
    let query = url.split_once('?').map_or("", |(_, q)| q);
    let option = |k: &str| {
        let set = text(cfg.get("properties").and_then(|p| p.get(k)));
        let found = query
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(n, _)| n.eq_ignore_ascii_case(k));
        first([set, found.map_or(String::new(), |(_, v)| v.to_string())])
    };
    let scheme = url.split("://").next().unwrap_or("");
    if option("ssl").eq_ignore_ascii_case("true")
        || option("protocol").eq_ignore_ascii_case("https")
        || scheme.ends_with(":https")
    {
        c.ssl.mode = match option("sslmode").to_ascii_lowercase().as_str() {
            "none" => SslMode::Require,
            _ => SslMode::VerifyFull,
        };
        c.ssl.ca_file = option("sslrootcert");
    } else {
        c.ssl.mode = SslMode::Disable;
    }
    c.clickhouse.path = option("http_path").trim_matches('/').to_string();
}

/// 解析 data-sources.json。只取 Rain Data 支持的数据库类型，其他类型的连接跳过。
pub fn parse(
    json: &str,
    credentials: Option<&Value>,
) -> Result<Vec<Connection>, serde_json::Error> {
    let file: File = serde_json::from_str(json)?;
    let entries = file
        .connections
        .ok_or_else(|| <serde_json::Error as de::Error>::missing_field("connections"))?;
    let mut out = Vec::new();
    for (id, obj) in entries.0 {
        let a = |k: &str| text(obj.get(k));
        let driver = a("driver").to_ascii_lowercase();
        let cfg = obj.get("configuration").unwrap_or(&Value::Null);
        let cf = |k: &str| text(cfg.get(k));
        let kind = match a("provider").to_ascii_lowercase().as_str() {
            "mysql" => DbKind::Mysql,
            "postgresql" => DbKind::Postgres,
            "sqlite" => DbKind::Sqlite,
            "generic" if driver.contains("sqlite") => DbKind::Sqlite,
            "redis" => DbKind::Redis,
            "oracle" => DbKind::Oracle,
            // 只支持 HTTP 接口，旧的原生协议驱动连的是另一个端口。
            "clickhouse" if !driver.contains("native") => DbKind::Clickhouse,
            "sqlserver" | "mssql" if !driver.contains("sybase") => DbKind::Mssql,
            // 达梦没有自己的驱动类别，自己添加的驱动名称不固定，看连接地址。
            _ if driver.contains("dameng") || cf("url").starts_with("jdbc:dm:") => DbKind::Dameng,
            _ => continue,
        };
        let cred = |k: &str| credentials.and_then(|c| c.get(&id)).and_then(|c| c.get(k));
        let mut c = Connection {
            name: a("name"),
            kind,
            group: a("folder"),
            read_only: flag(obj.get("read-only")),
            production: cf("type").eq_ignore_ascii_case("prod"),
            save_password: true,
            ..Default::default()
        };
        if kind == DbKind::Sqlite {
            c.file = first([
                cf("database"),
                cf("url")
                    .strip_prefix("jdbc:sqlite:")
                    .unwrap_or("")
                    .to_string(),
            ]);
            out.push(c);
            continue;
        }
        c.host = cf("host");
        c.port = cf("port").parse().unwrap_or(0);
        c.database = cf("database");
        if kind == DbKind::Mssql {
            mssql(&mut c, cfg);
        }
        if kind == DbKind::Oracle {
            oracle(&mut c, cfg);
        } else if c.host.is_empty()
            && let Some((host, port, db)) = parse_url(&cf("url"))
        {
            c.host = host;
            c.port = port;
            if c.database.is_empty() {
                c.database = db;
            }
        }
        if kind == DbKind::Clickhouse {
            clickhouse(&mut c, cfg);
        }
        let main = cred("#connection");
        c.user = first([text(main.and_then(|m| m.get("user"))), cf("user")]);
        c.password = first([
            raw(main.and_then(|m| m.get("password"))),
            raw(cfg.get("password")),
        ]);
        c.save_password = flag(obj.get("save-password")) || !c.password.is_empty();
        if kind == DbKind::Redis && c.database.parse::<u32>().is_err() {
            c.database.clear();
        }
        if let Some(queries) = cfg
            .pointer("/bootstrap/initQueries")
            .and_then(Value::as_array)
        {
            let lines: Vec<&str> = queries
                .iter()
                .filter_map(Value::as_str)
                .map(|q| q.trim().trim_end_matches(';').trim_end())
                .filter(|q| !q.is_empty())
                .collect();
            if !lines.is_empty() {
                c.init_sql = format!("{};", lines.join(";\n"));
            }
        }
        if let Ok(n) = cf("keepAliveInterval").parse::<u32>() {
            c.keepalive = n.min(MAX_KEEPALIVE);
        }
        let handlers = cfg.get("handlers").and_then(Value::as_object);
        for (hid, h) in handlers.into_iter().flatten() {
            if !flag(h.get("enabled")) {
                continue;
            }
            let props = h.get("properties").unwrap_or(&Value::Null);
            let p = |k: &str| text(props.get(k));
            let hc = cred(&format!("network/{hid}"));
            let user = first([
                text(hc.and_then(|m| m.get("user"))),
                text(h.get("user")),
                p("user"),
            ]);
            let password = first([
                raw(hc.and_then(|m| m.get("password"))),
                raw(h.get("password")),
            ]);
            match hid.as_str() {
                "ssh_tunnel" => {
                    let s = c.ssh.insert(SshProfile::default());
                    s.server.host = p("host");
                    s.server.port = p("port").parse().unwrap_or(0);
                    s.server.user = user;
                    match p("authType").to_ascii_uppercase().as_str() {
                        // 私钥认证时保存的密码就是私钥密码。
                        "PUBLIC_KEY" => {
                            s.server.auth = SshAuth::Key;
                            s.server.key_file = p("keyPath");
                            s.server.passphrase = password;
                        }
                        "AGENT" => s.server.auth = SshAuth::Agent,
                        _ => {
                            s.server.auth = SshAuth::Password;
                            s.server.password = password;
                        }
                    }
                }
                "socks_proxy" => {
                    c.proxy_mode = ProxyMode::Custom;
                    c.proxy = ProxyConfig {
                        kind: ProxyKind::Socks5,
                        host: p("socks-host"),
                        port: p("socks-port").parse().unwrap_or(1080),
                        user,
                        password,
                    };
                }
                id if id.ends_with("ssl") => {
                    c.ssl.ca_file = first([p("ssl.ca.cert"), p("sslRootCert"), p("ssl.root.cert")]);
                    c.ssl.cert_file = first([p("ssl.client.cert"), p("sslClientCert")]);
                    c.ssl.key_file = first([p("ssl.client.key"), p("sslClientKey")]);
                    c.ssl.mode = match first([p("ssl.mode"), p("sslMode")])
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "disable" => SslMode::Disable,
                        "allow" | "prefer" => SslMode::Prefer,
                        "require" => SslMode::Require,
                        "verify-ca" => SslMode::VerifyCa,
                        "verify-full" => SslMode::VerifyFull,
                        _ if flag(props.get("ssl.verify.server")) => SslMode::VerifyCa,
                        _ => SslMode::Require,
                    };
                }
                _ => {}
            }
        }
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt(iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        use aes::Aes128;
        use aes::cipher::{Block, BlockCipherEncrypt, KeyInit};
        let c = Aes128::new_from_slice(CREDENTIALS_KEY).unwrap();
        let pad = 16 - plain.len() % 16;
        let mut data = plain.to_vec();
        data.extend(std::iter::repeat_n(pad as u8, pad));
        let mut prev = *iv;
        let mut out = iv.to_vec();
        for chunk in data.chunks(16) {
            let mut b = Block::<Aes128>::default();
            b.copy_from_slice(chunk);
            for (x, y) in b.iter_mut().zip(&prev) {
                *x ^= y;
            }
            c.encrypt_block(&mut b);
            prev.copy_from_slice(&b);
            out.extend_from_slice(&b);
        }
        out
    }

    #[test]
    fn credentials() {
        let plain = r##"{"mysql8-1":{"#connection":{"user":"root","password":"密码"}}}"##;
        let v = decrypt_credentials(&encrypt(&[7; 16], plain.as_bytes())).unwrap();
        assert_eq!(v["mysql8-1"]["#connection"]["password"], "密码");
        assert!(decrypt_credentials(b"short").is_none());
        assert!(decrypt_credentials(&[0; 33]).is_none());
    }

    #[test]
    fn files() {
        let p = Path::new("/w/.dbeaver/data-sources-2.json");
        assert_eq!(
            credential_files(p),
            [
                PathBuf::from("/w/.dbeaver/credentials-config-2.json"),
                PathBuf::from("/w/.dbeaver/credentials-config.json")
            ]
        );
        assert_eq!(credential_files(Path::new("/w/data-sources.json")).len(), 1);
    }

    #[test]
    fn parse_file() {
        let json = r#"{
  "folders": {"Prod": {}},
  "connections": {
    "pg-1": {
      "provider": "postgresql", "driver": "postgres-jdbc", "name": "pg", "save-password": true,
      "folder": "Prod", "read-only": true,
      "configuration": {
        "host": "db", "port": "5433", "database": "app", "type": "prod",
        "bootstrap": {"initQueries": ["SET search_path = app;", "SET a = 1"]},
        "handlers": {
          "ssh_tunnel": {"type": "TUNNEL", "enabled": true, "save-password": true,
            "properties": {"host": "bastion", "port": 2222, "authType": "PUBLIC_KEY", "keyPath": "~/.ssh/id_rsa"}},
          "postgre_ssl": {"type": "CONFIG", "enabled": true, "properties": {"ssl.mode": "verify-full", "sslRootCert": "/ca.pem"}},
          "socks_proxy": {"type": "PROXY", "enabled": false, "properties": {"socks-host": "p"}}
        }
      }
    },
    "mysql8-1": {
      "provider": "mysql", "driver": "mysql8", "name": "local",
      "configuration": {"url": "jdbc:mysql://127.0.0.1:3307/shop?useSSL=false", "type": "dev",
        "handlers": {"mysql_ssl": {"enabled": true, "properties": {"ssl.verify.server": "true"}}}}
    },
    "sqlite_jdbc-1": {"provider": "generic", "driver": "sqlite_jdbc", "name": "lite",
      "configuration": {"database": "C:\\data\\a.db"}},
    "db2-1": {"provider": "db2", "name": "db2", "configuration": {"host": "x"}}
  }
}"#;
        let creds = serde_json::json!({
            "pg-1": {"#connection": {"user": "app", "password": "pw"}, "network/ssh_tunnel": {"user": "ops", "password": "kp"}},
            "mysql8-1": {"#connection": {"user": "root"}}
        });
        let list = parse(json, Some(&creds)).unwrap();
        assert_eq!(list.len(), 3);
        let pg = &list[0];
        assert_eq!(
            (pg.kind, pg.name.as_str(), pg.group.as_str()),
            (DbKind::Postgres, "pg", "Prod")
        );
        assert_eq!(
            (pg.host.as_str(), pg.port, pg.database.as_str()),
            ("db", 5433, "app")
        );
        assert_eq!((pg.user.as_str(), pg.password.as_str()), ("app", "pw"));
        assert!(pg.production && pg.read_only && pg.save_password);
        assert_eq!(pg.init_sql, "SET search_path = app;\nSET a = 1;");
        let ssh = pg.ssh.as_ref().unwrap();
        assert_eq!(ssh.server.auth, SshAuth::Key);
        assert_eq!((ssh.server.port, ssh.server.user.as_str()), (2222, "ops"));
        assert_eq!(ssh.server.passphrase, "kp");
        assert_eq!(
            (pg.ssl.mode, pg.ssl.ca_file.as_str()),
            (SslMode::VerifyFull, "/ca.pem")
        );
        assert!(pg.proxy_mode.is_none());

        let my = &list[1];
        assert_eq!(my.kind, DbKind::Mysql);
        assert_eq!(
            (my.host.as_str(), my.port, my.database.as_str()),
            ("127.0.0.1", 3307, "shop")
        );
        assert_eq!(my.user, "root");
        assert!(!my.save_password && !my.production);
        assert_eq!(my.ssl.mode, SslMode::VerifyCa);

        assert_eq!(
            (list[2].kind, list[2].file.as_str()),
            (DbKind::Sqlite, "C:\\data\\a.db")
        );

        // 没有凭据文件时只导入连接。
        assert!(parse(json, None).unwrap()[0].password.is_empty());
        assert!(parse(r#"{"a": 1}"#, None).is_err());
        assert!(parse("[]", None).is_err());
    }

    #[test]
    fn parse_dameng() {
        let json = r#"{"connections": {
    "d1": {"provider": "generic", "driver": "dameng", "name": "a", "configuration": {
      "host": "db", "port": "5237", "database": "APP", "url": "jdbc:dm://db:5237"}},
    "d2": {"provider": "generic", "driver": "3F2A", "name": "b", "configuration": {"url": "jdbc:dm://h:5236?schema=X"}},
    "x": {"provider": "generic", "driver": "h2", "name": "c", "configuration": {"url": "jdbc:h2:mem"}}
  }}"#;
        let list = parse(json, None).unwrap();
        let got: Vec<_> = list
            .iter()
            .map(|c| (c.kind, c.host.as_str(), c.port, c.database.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (DbKind::Dameng, "db", 5237, "APP"),
                (DbKind::Dameng, "h", 5236, "")
            ]
        );
    }

    #[test]
    fn parse_mssql() {
        let json = r#"{"connections": {
    "s1": {"provider": "sqlserver", "driver": "microsoft", "name": "a", "configuration": {
      "host": "db", "port": "1434", "database": "app", "url": "jdbc:sqlserver://;serverName=db;databaseName=app",
      "auth-model": "sqlserver_database", "properties": {"encrypt": "true", "trustServerCertificate": "false"}}},
    "s2": {"provider": "sqlserver", "driver": "microsoft", "name": "b", "configuration": {
      "url": "jdbc:sqlserver://h\\EXPRESS;databaseName=x;integratedSecurity=true"}},
    "s3": {"provider": "mssql", "driver": "sybase_jtds", "name": "c", "configuration": {"host": "h"}}
  }}"#;
        let mut list = parse(json, None).unwrap();
        assert_eq!(list.len(), 2);
        list.iter_mut().for_each(Connection::normalize);
        let (a, b) = (&list[0], &list[1]);
        assert_eq!(
            (a.kind, a.port, a.database.as_str()),
            (DbKind::Mssql, 1434, "app")
        );
        assert_eq!(
            (a.ssl.mode, a.mssql.auth),
            (SslMode::VerifyFull, MssqlAuth::Sql)
        );
        assert_eq!((b.host.as_str(), b.port), ("h", 0));
        assert_eq!(
            (b.mssql.instance.as_str(), b.database.as_str()),
            ("EXPRESS", "x")
        );
        assert_eq!(b.mssql.auth, MssqlAuth::Windows);
    }

    #[test]
    fn parse_clickhouse() {
        let json = r#"{"connections": {
    "c1": {"provider": "clickhouse", "driver": "com_clickhouse", "name": "a", "configuration": {
      "host": "ch", "port": "8443", "database": "logs", "url": "jdbc:clickhouse://ch:8443/logs",
      "properties": {"ssl": "true", "sslmode": "none"}}},
    "c2": {"provider": "clickhouse", "driver": "yandex_clickhouse", "name": "b", "configuration": {
      "url": "jdbc:clickhouse://h:8123/default?http_path=/ch"}}
  }}"#;
        let mut list = parse(json, None).unwrap();
        list.iter_mut().for_each(Connection::normalize);
        let (a, b) = (&list[0], &list[1]);
        assert_eq!(
            (a.kind, a.host.as_str(), a.port(), a.database.as_str()),
            (DbKind::Clickhouse, "ch", 8443, "logs")
        );
        assert_eq!(a.ssl.mode, SslMode::Require);
        assert_eq!((b.host.as_str(), b.port()), ("h", 8123));
        assert_eq!(b.ssl.mode, SslMode::Disable);
        assert_eq!(b.clickhouse.path, "/ch");
    }

    #[test]
    fn parse_oracle() {
        let json = r#"{"connections": {
    "o1": {"provider": "oracle", "driver": "oracle_thin", "name": "sid", "configuration": {
      "host": "db", "port": "1522", "database": "ORCL", "url": "jdbc:oracle:thin:@db:1522:ORCL",
      "provider-properties": {"@dbeaver-sid-service@": "SID", "@dbeaver-connection-type@": "BASIC", "oracle.logon-as": "SYSDBA"}}},
    "o2": {"provider": "oracle", "name": "service", "configuration": {
      "host": "db", "port": "1521", "database": "app", "url": "jdbc:oracle:thin:@//db:1521/app",
      "provider-properties": {"@dbeaver-sid-service@": "SERVICE", "@dbeaver-internal-logon@": "SYSOPER"}}},
    "o3": {"provider": "oracle", "name": "url", "configuration": {
      "url": "jdbc:oracle:thin:@tcps://db.example.com:2484/app", "provider-properties": {"@dbeaver-connection-type@": "CUSTOM"}}},
    "o4": {"provider": "oracle", "name": "tns", "configuration": {"database": "PROD",
      "url": "jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))",
      "provider-properties": {"@dbeaver-connection-type@": "TNS"}}},
    "o5": {"provider": "oracle", "name": "alias", "configuration": {"database": "rain-missing-alias",
      "url": "jdbc:oracle:thin:@rain-missing-alias", "provider-properties": {"@dbeaver-connection-type@": "TNS"}}}
  }}"#;
        let creds = serde_json::json!({"o1": {"#connection": {"user": "sys", "password": "pw"}}});
        let mut list = parse(json, Some(&creds)).unwrap();
        for c in &mut list {
            if c.user.is_empty() {
                c.user = "app".into();
            }
            c.normalize();
        }
        let get = |i: usize| {
            let c = &list[i];
            (
                c.host.as_str(),
                c.port(),
                c.oracle.service.as_str(),
                c.oracle.sid,
            )
        };
        assert_eq!(get(0), ("db", 1522, "ORCL", true));
        assert_eq!(
            (
                list[0].user.as_str(),
                list[0].password.as_str(),
                list[0].oracle.role
            ),
            ("sys", "pw", OracleRole::Sysdba)
        );
        assert_eq!(get(1), ("db", 1521, "app", false));
        assert_eq!(list[1].oracle.role, OracleRole::Sysoper);
        assert_eq!(get(2), ("db.example.com", 2484, "app", false));
        assert_eq!(list[2].ssl.mode, SslMode::VerifyFull);
        assert_eq!(get(3), ("h", 1521, "s", false));
        assert!(list[..4].iter().all(|c| c.validate().is_ok()));
        assert_eq!(list[4].validate().unwrap_err().i18n, "err.conn.oracleAlias");
    }
}
