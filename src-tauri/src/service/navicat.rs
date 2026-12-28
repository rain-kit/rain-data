//! 读取 Navicat 导出的连接文件（.ncx），解出已保存的密码。
//! Navicat 12 以后用 AES-128-CBC 加密密码，11 及以前用 Blowfish 加一种类似 CBC 的模式；
//! 文件里 Ver 属性为 1.5 及以上时是新方式，解不开时再试另一种。

use aes::Aes128;
use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use blowfish::Blowfish;
use sha1::{Digest, Sha1};

use crate::core::db::{DbKind, OracleRole, SslMode, mssql::MssqlAuth, oracle::net, parse_hex};
use crate::core::ssh::SshAuth;
use crate::model::{Connection, MAX_KEEPALIVE, SshProfile};

const AES_KEY: &[u8; 16] = b"libcckeylibcckey";
const AES_IV: &[u8; 16] = b"libcciv libcciv ";

#[cfg(test)]
fn aes() -> Aes128 {
    Aes128::new_from_slice(AES_KEY).expect("key length")
}

fn blowfish() -> Blowfish {
    Blowfish::new_from_slice(&Sha1::digest(b"3DC5CA39")).expect("key length")
}

fn xor(a: &mut [u8], b: &[u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

/// Navicat 12 以后：AES-128-CBC，PKCS#7 填充。
fn decrypt12(data: &[u8]) -> Option<Vec<u8>> {
    aes128_cbc_decrypt(AES_KEY, AES_IV, data)
}

/// AES-128-CBC 解密并去掉 PKCS#7 填充，长度或填充不对时返回 None。
pub fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let c = Aes128::new_from_slice(key).expect("key length");
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut b = Block::<Aes128>::default();
        b.copy_from_slice(chunk);
        c.decrypt_block(&mut b);
        xor(&mut b, &prev);
        out.extend_from_slice(&b);
        prev.copy_from_slice(chunk);
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|&x| x as usize != pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

/// Navicat 11：Blowfish，初始向量是加密后的 8 个 0xFF；整块解密后与向量异或，向量再异或上密文；
/// 最后不满一块的部分与加密后的向量异或。
fn decrypt11(data: &[u8]) -> Vec<u8> {
    let c = blowfish();
    let mut cv = Block::<Blowfish>::default();
    cv.fill(0xFF);
    c.encrypt_block(&mut cv);
    let mut out = Vec::with_capacity(data.len());
    let (chunks, rest) = data.as_chunks::<8>();
    for chunk in chunks {
        let mut b = Block::<Blowfish>::default();
        b.copy_from_slice(chunk);
        c.decrypt_block(&mut b);
        xor(&mut b, &cv);
        out.extend_from_slice(&b);
        xor(&mut cv, chunk);
    }
    if !rest.is_empty() {
        c.encrypt_block(&mut cv);
        let mut tail = rest.to_vec();
        xor(&mut tail, &cv);
        out.extend_from_slice(&tail);
    }
    out
}

/// 解出密码，new_format 表示优先按 Navicat 12 以后的方式解。解不出时返回空字符串。
pub fn decrypt(hex: &str, new_format: bool) -> String {
    let Some(data) = parse_hex(hex.trim()) else {
        return String::new();
    };
    if data.is_empty() {
        return String::new();
    }
    // 解错时得到的多半不是 UTF-8 或带控制字符。
    let text = |b: Vec<u8>| {
        String::from_utf8(b)
            .ok()
            .filter(|s| !s.chars().any(char::is_control))
    };
    let v12 = || decrypt12(&data).and_then(text);
    let v11 = || text(decrypt11(&data));
    let r = if new_format {
        v12().or_else(v11)
    } else {
        v11().or_else(v12)
    };
    r.unwrap_or_default()
}

/// 解析 .ncx 文件。只取 Rain Data 支持的数据库类型，其他类型的连接跳过。
pub fn parse(xml: &str) -> Result<Vec<Connection>, roxmltree::Error> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();
    let ver: f64 = root
        .attribute("Ver")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0);
    let new_format = ver >= 1.5;
    let mut out = Vec::new();
    for n in root.descendants().filter(|n| n.has_tag_name("Connection")) {
        let a = |k: &str| n.attribute(k).unwrap_or("").trim().to_string();
        let yes = |k: &str| a(k).eq_ignore_ascii_case("true");
        let secret = |k: &str| decrypt(&a(k), new_format);
        let kind = match a("ConnType").to_ascii_uppercase().as_str() {
            "MYSQL" | "MARIADB" => DbKind::Mysql,
            "POSTGRESQL" | "POSTGRES" => DbKind::Postgres,
            "SQLITE" => DbKind::Sqlite,
            // 还不支持 Sentinel。
            "REDIS" if a("Type").eq_ignore_ascii_case("Sentinel") => continue,
            "REDIS" => DbKind::Redis,
            "ORACLE" => DbKind::Oracle,
            "DM" | "DAMENG" => DbKind::Dameng,
            "SQLSERVER" | "MSSQL" => DbKind::Mssql,
            _ => continue,
        };
        let mut c = Connection {
            name: a("ConnectionName"),
            kind,
            save_password: true,
            ..Default::default()
        };
        if kind == DbKind::Sqlite {
            c.file = a("DatabaseFileName");
            out.push(c);
            continue;
        }
        c.host = a("Host");
        c.port = a("Port").parse().unwrap_or(kind.default_port());
        c.user = a("UserName");
        c.save_password = yes("SavePassword");
        if c.save_password {
            c.password = secret("Password");
        }
        c.database = [a("InitialDatabase"), a("Database")]
            .into_iter()
            .find(|d| !d.is_empty())
            .unwrap_or_default();
        if kind == DbKind::Redis {
            // default 用户只用密码认证，Redis 6 以前也能连上。
            if c.user == "default" {
                c.user.clear();
            }
            match a("AuthenticationMode").to_ascii_uppercase().as_str() {
                "NONE" => {
                    c.user.clear();
                    c.password.clear();
                }
                "PASSWORD" => c.user.clear(),
                _ => {}
            }
            if c.database.parse::<u32>().is_err() {
                c.database.clear();
            }
            if a("Type").eq_ignore_ascii_case("Cluster") {
                c.kv.cluster.enabled = true;
                c.database.clear();
            }
        }
        if kind == DbKind::Oracle {
            c.oracle.service = std::mem::take(&mut c.database);
            c.oracle.sid = a("OraServiceNameType").eq_ignore_ascii_case("SID");
            c.oracle.role = match a("OraRole").to_ascii_uppercase().as_str() {
                "SYSDBA" => OracleRole::Sysdba,
                "SYSOPER" => OracleRole::Sysoper,
                _ => OracleRole::Default,
            };
            let tns = a("TNS");
            if a("OraConnType").eq_ignore_ascii_case("TNS") && !tns.is_empty() {
                c.oracle.descriptor = match tns.contains('(') {
                    true => tns,
                    false => net::resolve_alias(&tns, "").unwrap_or(tns),
                };
            }
        }
        if kind == DbKind::Mssql {
            // 命名实例的端口由 SQL Server Browser 告知，文件里写的是默认端口。
            if c.host.contains('\\') && c.port == kind.default_port() {
                c.port = 0;
            }
            if a("MSSQLAuthenMode")
                .to_ascii_uppercase()
                .contains("WINDOWS")
            {
                c.mssql.auth = MssqlAuth::Windows;
            }
        }
        if yes("KeepAlive") {
            c.keepalive = a("KeepAliveInterval")
                .parse()
                .unwrap_or(240)
                .min(MAX_KEEPALIVE);
        }
        if yes("SSL") {
            c.ssl.ca_file = a("SSL_CACert");
            c.ssl.cert_file = a("SSL_ClientCert");
            c.ssl.key_file = a("SSL_ClientKey");
            c.ssl.mode = match a("SSL_PGSSLMode").to_ascii_uppercase().as_str() {
                "DISABLE" => SslMode::Disable,
                "ALLOW" | "PREFER" => SslMode::Prefer,
                "VERIFY-CA" | "VERIFY_CA" => SslMode::VerifyCa,
                "VERIFY-FULL" | "VERIFY_FULL" => SslMode::VerifyFull,
                "REQUIRE" => SslMode::Require,
                _ if !c.ssl.ca_file.is_empty() && !yes("SSL_WeakCertValidation") => {
                    SslMode::VerifyCa
                }
                _ => SslMode::Require,
            };
        }
        if yes("SSH") {
            let mut s = SshProfile::default();
            s.server.host = a("SSH_Host");
            s.server.port = a("SSH_Port").parse().unwrap_or(0);
            s.server.user = a("SSH_UserName");
            if a("SSH_AuthenMethod").eq_ignore_ascii_case("PUBLICKEY") {
                s.server.auth = SshAuth::Key;
                s.server.key_file = a("SSH_PrivateKey");
                if yes("SSH_SavePassphrase") || yes("SSH_SavePassword") {
                    s.server.passphrase = secret("SSH_Passphrase");
                }
            } else {
                s.server.auth = SshAuth::Password;
                if yes("SSH_SavePassword") {
                    s.server.password = secret("SSH_Password");
                }
            }
            c.ssh = Some(s);
        }
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt12(plain: &[u8]) -> Vec<u8> {
        let c = aes();
        let pad = 16 - plain.len() % 16;
        let mut data = plain.to_vec();
        data.extend(std::iter::repeat_n(pad as u8, pad));
        let mut prev = *AES_IV;
        let mut out = Vec::new();
        for chunk in data.chunks(16) {
            let mut b = Block::<Aes128>::default();
            b.copy_from_slice(chunk);
            xor(&mut b, &prev);
            c.encrypt_block(&mut b);
            prev.copy_from_slice(&b);
            out.extend_from_slice(&b);
        }
        out
    }

    #[test]
    fn known_vectors() {
        assert_eq!(
            decrypt("0EA71F51DD37BFB60CCBA219BE3A", false),
            "This is a test"
        );
        assert_eq!(
            decrypt("B75D320B6211468D63EB3B67C9E85933", true),
            "This is a test"
        );
        // 文件版本标错时换另一种方式再试。
        assert_eq!(
            decrypt("B75D320B6211468D63EB3B67C9E85933", false),
            "This is a test"
        );
        let hex = crate::core::db::hex_upper(&encrypt12("密码 123".as_bytes()));
        assert_eq!(decrypt(&hex, true), "密码 123");
        assert_eq!(decrypt("", true), "");
        assert_eq!(decrypt("zz", true), "");
    }

    #[test]
    fn parse_file() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.5">
  <Connection ConnectionName="local" ConnType="MYSQL" Host="127.0.0.1" Port="3307" UserName="root"
    Password="B75D320B6211468D63EB3B67C9E85933" SavePassword="true" Database="" SSL="false"
    SSH="true" SSH_Host="bastion" SSH_Port="22" SSH_UserName="ops" SSH_AuthenMethod="PUBLICKEY"
    SSH_PrivateKey="C:\keys\id_rsa" SSH_Passphrase="" SSH_SavePassword="false"/>
  <Connection ConnectionName="pg" ConnType="POSTGRESQL" Host="db" Port="5432" UserName="u"
    Password="" SavePassword="false" InitialDatabase="app" SSL="true" SSL_PGSSLMode="VERIFY-FULL"
    KeepAlive="true" KeepAliveInterval="120"/>
  <Connection ConnectionName="lite" ConnType="SQLITE" DatabaseFileName="/data/a.db"/>
  <Connection ConnectionName="ora" ConnType="ORACLE" OraConnType="BASIC" Host="x" Port="1522" Database="ORCL"
    OraServiceNameType="SID" TNS="" UserName="sys" Password="B75D320B6211468D63EB3B67C9E85933" SavePassword="true" OraRole="SYSDBA"/>
  <Connection ConnectionName="tns" ConnType="ORACLE" OraConnType="TNS" Host="" Database=""
    OraServiceNameType="SERVICENAME" TNS="(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1))(CONNECT_DATA=(SERVICE_NAME=s)))"
    UserName="app" OraRole="DEFAULT"/>
  <Connection ConnectionName="dm" ConnType="DM" Host="d" Port="5237" UserName="SYSDBA" Database="APP"/>
  <Connection ConnectionName="ms" ConnType="SQLSERVER" Host="m\EXPRESS" Port="1433" MSSQLAuthenMode="mamWindows" InitialDatabase="app"/>
  <Connection ConnectionName="mongo" ConnType="MONGODB" Host="x"/>
</Connections>"#;
        let mut list = parse(xml).unwrap();
        assert_eq!(list.len(), 7);
        let mut ms = list.pop().unwrap();
        ms.normalize();
        ms.validate().unwrap();
        assert_eq!((ms.kind, ms.port), (DbKind::Mssql, 0));
        assert_eq!(
            (ms.host.as_str(), ms.mssql.instance.as_str()),
            ("m", "EXPRESS")
        );
        assert_eq!(ms.mssql.auth, MssqlAuth::Windows);
        let dm = list.pop().unwrap();
        assert_eq!((dm.kind, dm.port), (DbKind::Dameng, 5237));
        assert_eq!(dm.database, "APP");
        let mut tns = list.pop().unwrap();
        tns.normalize();
        tns.validate().unwrap();
        assert_eq!((tns.host.as_str(), tns.oracle.service.as_str()), ("h", "s"));
        let ora = list.pop().unwrap();
        assert_eq!((ora.kind, ora.port), (DbKind::Oracle, 1522));
        assert_eq!(
            (ora.oracle.service.as_str(), ora.oracle.sid),
            ("ORCL", true)
        );
        assert_eq!(ora.oracle.role, OracleRole::Sysdba);
        assert_eq!(ora.password, "This is a test");
        assert!(ora.database.is_empty());
        assert_eq!(list[0].password, "This is a test");
        assert_eq!(list[0].port, 3307);
        let ssh = list[0].ssh.as_ref().unwrap();
        assert_eq!(ssh.server.auth, SshAuth::Key);
        assert_eq!(ssh.server.key_file, "C:\\keys\\id_rsa");
        assert!(list[1].ssh.is_none());
        assert_eq!(list[1].kind, DbKind::Postgres);
        assert!(!list[1].save_password);
        assert_eq!(list[1].database, "app");
        assert_eq!(list[1].ssl.mode, SslMode::VerifyFull);
        assert_eq!((list[0].keepalive, list[1].keepalive), (0, 120));
        assert_eq!(list[2].file, "/data/a.db");
    }

    #[test]
    fn parse_redis() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.5">
  <Connection ConnectionName="cache" ConnType="REDIS" Type="Standalone" Host="r1" Port="16379"
    AuthenticationMode="UsernamePassword" UserName="default" Password="B75D320B6211468D63EB3B67C9E85933"
    SavePassword="true" Database="3"/>
  <Connection ConnectionName="acl" ConnType="REDIS" Type="Cluster" Host="r2"
    AuthenticationMode="UsernamePassword" UserName="app" Password="B75D320B6211468D63EB3B67C9E85933"
    SavePassword="true" Database="x"/>
  <Connection ConnectionName="open" ConnType="REDIS" Host="r3" Port="6379"
    AuthenticationMode="None" UserName="u" Password="B75D320B6211468D63EB3B67C9E85933" SavePassword="true"/>
  <Connection ConnectionName="ha" ConnType="REDIS" Type="Sentinel" Host="s1" Port="26379"/>
</Connections>"#;
        let list = parse(xml).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list.iter().all(|c| c.kind == DbKind::Redis));
        assert_eq!(
            (list[0].user.as_str(), list[0].password.as_str()),
            ("", "This is a test")
        );
        assert_eq!((list[0].port, list[0].database.as_str()), (16379, "3"));
        assert_eq!(
            (
                list[1].user.as_str(),
                list[1].port,
                list[1].database.as_str()
            ),
            ("app", 6379, "")
        );
        assert!(list[1].kv.cluster.enabled && !list[0].kv.cluster.enabled);
        assert_eq!((list[2].user.as_str(), list[2].password.as_str()), ("", ""));
    }
}
