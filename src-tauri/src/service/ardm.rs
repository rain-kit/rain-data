//! 读取 Another Redis Desktop Manager 在设置里导出的连接文件（`connections.ano`）：
//! 内容是连接数组的 JSON 经 Base64 编码，密码是明文。也接受没有编码的 JSON。

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;

use crate::core::db::{DbKind, SslMode};
use crate::core::ssh::SshAuth;
use crate::model::{Connection, SshProfile};

fn text(v: Option<&Value>) -> String {
    raw(v).trim().to_string()
}

/// 不去掉首尾空格（密码用）。
fn raw(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn decode(input: &str) -> Result<Value, String> {
    let t = input.trim();
    if t.starts_with('[') || t.starts_with('{') {
        return serde_json::from_str(t).map_err(|e| e.to_string());
    }
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = B64.decode(compact).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// 解析导出文件，返回的错误是给用户看的原因。
pub fn parse(input: &str) -> Result<Vec<Connection>, String> {
    let items = match decode(input)? {
        Value::Array(a) => a,
        // 早期版本导出的是以连接的键为键的对象。
        Value::Object(m) => {
            let mut v: Vec<Value> = m.into_iter().map(|(_, v)| v).collect();
            v.sort_by_key(|c| c.get("order").and_then(Value::as_i64).unwrap_or(i64::MAX));
            v
        }
        _ => return Err("not a connection list".into()),
    };
    let mut out = Vec::new();
    for item in items.iter().filter(|v| v.is_object()) {
        let a = |k: &str| text(item.get(k));
        let flag = |k: &str| item.get(k).and_then(Value::as_bool).unwrap_or(false);
        let mut c = Connection {
            name: a("name"),
            kind: DbKind::Redis,
            host: a("host"),
            port: a("port").parse().unwrap_or(0),
            user: a("username"),
            password: raw(item.get("auth")),
            save_password: true,
            read_only: flag("connectionReadOnly"),
            ..Default::default()
        };
        if c.host.is_empty() {
            c.host = "127.0.0.1".into();
        }
        if let Ok(db) = a("db").parse::<u32>() {
            c.database = db.to_string();
        }
        if let Some(Value::String(sep)) = item.get("separator") {
            c.kv.separator = sep.clone();
        }
        if let Some(s) = item.get("sentinelOptions").filter(|s| s.is_object()) {
            // 主机和端口是 Sentinel 的，填写的用户名和密码用来登录 Sentinel，nodePassword 是 Redis 节点的密码。
            let master = text(s.get("masterName"));
            c.kv.sentinel.master = if master.is_empty() {
                "mymaster".into()
            } else {
                master
            };
            c.kv.sentinel.user = std::mem::take(&mut c.user);
            c.kv.sentinel.password = std::mem::replace(&mut c.password, raw(s.get("nodePassword")));
        } else if flag("cluster") {
            c.kv.cluster.enabled = true;
        }
        if let Some(s) = item.get("sslOptions").filter(|s| s.is_object()) {
            // 不校验服务器证书。
            c.ssl.mode = SslMode::Require;
            c.ssl.ca_file = text(s.get("ca"));
            c.ssl.cert_file = text(s.get("cert"));
            c.ssl.key_file = text(s.get("key"));
        }
        if let Some(s) = item
            .get("sshOptions")
            .filter(|s| !text(s.get("host")).is_empty())
        {
            let h = &mut c.ssh.insert(SshProfile::default()).server;
            h.host = text(s.get("host"));
            h.port = text(s.get("port")).parse().unwrap_or(0);
            h.user = text(s.get("username"));
            h.key_file = text(s.get("privatekey"));
            if h.key_file.is_empty() {
                h.auth = SshAuth::Password;
                h.password = raw(s.get("password"));
            } else {
                h.auth = SshAuth::Key;
                h.passphrase = raw(s.get("passphrase"));
            }
        }
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_file() {
        let json = r#"[
  {"host": "r1", "port": 6380, "auth": "pw", "username": "", "name": "cache", "separator": "",
   "cluster": false, "connectionReadOnly": true, "key": "k1", "order": 0, "db": 2},
  {"host": "s1", "port": "26379", "auth": "spw", "username": "sentinel", "name": "ha",
   "sentinelOptions": {"masterName": "main", "nodePassword": "npw"},
   "sslOptions": {"ca": "/ca.pem", "cert": "", "key": ""}},
  {"host": "c1", "port": 7000, "name": "", "cluster": true,
   "sshOptions": {"host": "bastion", "port": 22, "username": "ops", "password": "", "privatekey": "~/.ssh/id", "passphrase": "kp"}},
  "x"
]"#;
        let encoded = B64.encode(json);
        for input in [
            json.to_string(),
            encoded.clone(),
            format!("{}\n{}\n", &encoded[..10], &encoded[10..]),
        ] {
            let list = parse(&input).unwrap();
            assert_eq!(list.len(), 3);
            assert!(list.iter().all(|c| c.kind == DbKind::Redis));
            let a = &list[0];
            assert_eq!(
                (a.host.as_str(), a.port, a.password.as_str()),
                ("r1", 6380, "pw")
            );
            assert_eq!((a.database.as_str(), a.kv.separator.as_str()), ("2", ""));
            assert!(a.read_only && !a.kv.cluster.enabled);
            let b = &list[1];
            assert_eq!(
                (b.kv.sentinel.master.as_str(), b.kv.sentinel.user.as_str()),
                ("main", "sentinel")
            );
            assert_eq!(
                (
                    b.kv.sentinel.password.as_str(),
                    b.password.as_str(),
                    b.user.as_str()
                ),
                ("spw", "npw", "")
            );
            assert_eq!(
                (b.port, b.ssl.mode, b.ssl.ca_file.as_str()),
                (26379, SslMode::Require, "/ca.pem")
            );
            let c = &list[2];
            let ssh = c.ssh.as_ref().unwrap();
            assert!(c.kv.cluster.enabled);
            assert_eq!(
                (ssh.server.auth, ssh.server.passphrase.as_str()),
                (SshAuth::Key, "kp")
            );
            assert_eq!(c.kv.separator, ":");
        }
        let obj = r#"{"b": {"host": "h2", "order": 1}, "a": {"host": "h1", "order": 0}}"#;
        let list = parse(obj).unwrap();
        assert_eq!((list[0].host.as_str(), list[1].host.as_str()), ("h1", "h2"));
        assert!(parse("not base64!").is_err());
        assert!(parse("1").is_err());
    }
}
