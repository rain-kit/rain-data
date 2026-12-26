//! 导出和导入本应用的数据：连接和系统设置合在一个 JSON 文件里，按英文 key 分开存放。
//! 连接里的各类密码用导出时设置的密码加密后放在 secrets 里，其余内容是明文。
//! Navicat 导出的 .ncx 文件另外导入，见 [`super::navicat`]。

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Local};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::pbkdf2;
use serde::{Deserialize, Serialize};

use super::keys::KeyMaterial;
use super::ssh::SshBundle;
use crate::config::{AppConfig, DataConfig, EditorConfig, Keymap, ProxySettings, UiConfig};
use crate::core::ssh::keyfile;
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Msg;
use crate::model::{Connection, SshKey, SshProfile};
use crate::secrets::random;

const EXPORT_APP: &str = "rain-data";
const EXPORT_VERSION: u32 = 1;
const KDF: &str = "pbkdf2-sha256";
/// debug 构建下 PBKDF2 很慢，测试用很小的次数。
const KDF_ITERATIONS: u32 = if cfg!(test) { 1_000 } else { 600_000 };
/// 导入时不接受更大的次数，免得改坏的文件让程序长时间卡住。
const MAX_KDF_ITERATIONS: u32 = 10_000_000;
const SALT_LEN: usize = 16;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportFile {
    app: String,
    version: u32,
    exported_at: DateTime<Local>,
    connections: Vec<Connection>,
    /// 设置里的 SSH 配置，连接按 ID 引用。导出全部时是全部配置，单独导出连接时是这些连接用到的。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ssh: Vec<SshProfile>,
    /// SSH 配置用到的密钥（导出全部时是全部密钥），私钥在 secrets 里。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keys: Vec<SshKey>,
    /// 只在导出全部时写入，单独导出连接时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<Settings>,
    secrets: Sealed,
}

/// 系统设置：界面、编辑器、数据显示、快捷键和默认代理。日志级别不导出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub ui: UiConfig,
    pub editor: EditorConfig,
    pub data: DataConfig,
    #[serde(default)]
    pub keymap: Keymap,
    /// 旧版本导出的文件没有，导入时保持当前的默认代理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxySettings>,
    /// 默认代理的密码，加密后放在 secrets 里，不以明文写进文件。
    #[serde(skip)]
    pub proxy_password: String,
}

impl Settings {
    pub fn from_config(cfg: &AppConfig, proxy_password: String) -> Self {
        Settings {
            ui: cfg.ui.clone(),
            editor: cfg.editor.clone(),
            data: cfg.data.clone(),
            keymap: cfg.keymap.clone(),
            proxy: Some(cfg.proxy.clone()),
            proxy_password,
        }
    }

    /// 换成文件里的设置，其他设置保持不变。密码由调用方保存。
    pub fn apply(self, cfg: &mut AppConfig) {
        cfg.ui = self.ui;
        cfg.editor = self.editor;
        cfg.data = self.data;
        cfg.keymap = self.keymap;
        if let Some(p) = self.proxy {
            cfg.proxy = p;
        }
    }
}

/// 加密后的 [`SecretPayload`]：用 PBKDF2 从导出密码得到密钥，再做 AES-256-GCM 加密。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sealed {
    kdf: String,
    iterations: u32,
    salt: String,
    nonce: String,
    data: String,
}

/// 按导出文件里的连接 ID 存放的密码。
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SecretPayload {
    /// 连接 ID → 凭据种类（见 Connection::secrets_mut）→ 值
    connections: BTreeMap<String, BTreeMap<String, String>>,
    /// SSH 配置 ID → 凭据种类（见 SshProfile::secrets_mut）→ 值
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    ssh: BTreeMap<String, BTreeMap<String, String>>,
    /// 密钥 ID → 私钥和私钥密码
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, KeySecret>,
    /// 设置里默认代理的密码。
    #[serde(skip_serializing_if = "String::is_empty")]
    proxy_password: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct KeySecret {
    private_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    passphrase: String,
}

/// 读出的导入文件，连接、SSH 配置和密钥已经填好密码并校验过，设置也校验过，由调用方保存。
#[derive(Debug)]
pub struct Imported {
    pub connections: Vec<Connection>,
    /// 连接的 ssh_id、SSH 配置的 key_id 还是文件里的 ID。
    pub ssh: SshBundle,
    pub settings: Option<Settings>,
}

/// 取出密码类字段的值（不含空的），字段清空。
fn take_secrets(fields: Vec<(String, &mut String)>) -> BTreeMap<String, String> {
    fields
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k, std::mem::take(v)))
        .collect()
}

/// 把 m 里的密码填回对应的字段。
fn put_secrets(fields: Vec<(String, &mut String)>, mut m: BTreeMap<String, String>) {
    for (k, v) in fields {
        if let Some(x) = m.remove(&k) {
            *v = x;
        }
    }
}

fn invalid_file() -> ApiError {
    error::CONN_FILE_UNKNOWN.err()
}

/// 导出为一个 JSON 文件。conns 和 ssh 带着已保存的密码和私钥；settings 只在导出全部时传入。
pub fn export(
    conns: Vec<Connection>,
    ssh: SshBundle,
    mut settings: Option<Settings>,
    password: &str,
) -> ApiResult<String> {
    if password.is_empty() {
        return Err(error::EXPORT_PASSWORD_REQUIRED.err());
    }
    let mut payload = SecretPayload {
        proxy_password: settings
            .as_mut()
            .map(|s| std::mem::take(&mut s.proxy_password))
            .unwrap_or_default(),
        ..Default::default()
    };
    let connections = conns
        .into_iter()
        .map(|mut c| {
            let secrets = take_secrets(c.secrets_mut());
            if !secrets.is_empty() {
                payload.connections.insert(c.id.clone(), secrets);
            }
            c.clear_secrets();
            c.created_at = None;
            c
        })
        .collect();
    let keys = ssh
        .keys
        .into_iter()
        .map(|k| {
            payload.keys.insert(
                k.key.id.clone(),
                KeySecret {
                    private_key: k.private_key,
                    passphrase: k.passphrase,
                },
            );
            SshKey {
                created_at: None,
                ..k.key
            }
        })
        .collect();
    let ssh = ssh
        .profiles
        .into_iter()
        .map(|mut p| {
            let secrets = take_secrets(p.secrets_mut());
            if !secrets.is_empty() {
                payload.ssh.insert(p.id.clone(), secrets);
            }
            p.clear_secrets();
            p.created_at = None;
            p
        })
        .collect();
    let file = ExportFile {
        app: EXPORT_APP.into(),
        version: EXPORT_VERSION,
        exported_at: Local::now(),
        connections,
        ssh,
        keys,
        settings,
        secrets: seal(password, &payload)?,
    };
    serde_json::to_string_pretty(&file).map_err(|e| error::SERVICE_ERROR.cause(e))
}

/// 读取要导入的文件并检查是不是本应用导出的，不需要密码，用于选好文件后再询问密码。
pub fn read_import_file(path: &Path) -> ApiResult<String> {
    let bytes = std::fs::read(path).map_err(|e| error::FILE_IO.cause(e))?;
    let text = String::from_utf8(bytes).map_err(|_| invalid_file())?;
    parse(&text)?;
    Ok(text)
}

/// 解密并检查导入文件的全部内容，有一项无效时返回错误，什么都不导入。
pub fn import(text: &str, password: &str) -> ApiResult<Imported> {
    let mut file = parse(text)?;
    if let Some(s) = &file.settings {
        let mut cfg = AppConfig::default();
        s.clone().apply(&mut cfg);
        cfg.validate().map_err(|reason| {
            error::CONN_IMPORT_FAILED.msg(msg!(
                "err.import.invalidSettings",
                "设置无效：{reason}",
                reason
            ))
        })?;
    }
    let mut payload = open(password, &file.secrets)?;
    if let Some(s) = &mut file.settings {
        s.proxy_password = std::mem::take(&mut payload.proxy_password);
    }
    let mut keys = Vec::new();
    for key in std::mem::take(&mut file.keys) {
        let s = payload.keys.remove(&key.id).unwrap_or_default();
        keyfile::decode(&s.private_key, &s.passphrase).map_err(|reason| {
            let name = &key.name;
            error::CONN_IMPORT_FAILED.msg(msg!(
                "err.import.invalidKey",
                "密钥“{name}”无效：{reason}",
                name,
                reason
            ))
        })?;
        keys.push(KeyMaterial {
            key,
            private_key: s.private_key,
            passphrase: s.passphrase,
        });
    }
    // 文件里的明文密码不生效，只用加密的内容。
    for p in &mut file.ssh {
        p.clear_secrets();
        if let Some(m) = payload.ssh.remove(&p.id) {
            put_secrets(p.secrets_mut(), m);
        }
        p.normalize();
        let invalid = |reason: Msg| {
            let name = &p.name;
            error::CONN_IMPORT_FAILED.msg(msg!(
                "err.import.invalidSsh",
                "SSH 配置“{name}”无效：{reason}",
                name,
                reason
            ))
        };
        p.validate().map_err(invalid)?;
        if p.key_ids().any(|id| !keys.iter().any(|k| k.key.id == id)) {
            return Err(invalid(msg!("err.keyNotFound", "密钥不存在，可能已被删除")));
        }
    }
    for c in &mut file.connections {
        // 先补上旧文件没有的代理方式，不然代理密码没有地方放。
        c.upgrade();
        c.clear_secrets();
        if let Some(m) = payload.connections.remove(&c.id) {
            put_secrets(c.secrets_mut(), m);
        }
        c.normalize();
        let invalid = |reason: Msg| {
            let name = &c.name;
            error::CONN_IMPORT_FAILED.msg(msg!(
                "err.import.invalidConn",
                "连接“{name}”无效：{reason}",
                name,
                reason
            ))
        };
        c.validate().map_err(invalid)?;
        if !c.ssh_id.is_empty() && !file.ssh.iter().any(|p| p.id == c.ssh_id) {
            return Err(invalid(msg!(
                "err.sshNotFound",
                "SSH 配置不存在，可能已被删除"
            )));
        }
    }
    Ok(Imported {
        connections: file.connections,
        ssh: SshBundle {
            profiles: file.ssh,
            keys,
        },
        settings: file.settings,
    })
}

/// 只接受本应用当前的导出格式。
fn parse(text: &str) -> ApiResult<ExportFile> {
    let text = text.trim_start_matches('\u{feff}');
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| invalid_file())?;
    let ours = value.get("app").and_then(|v| v.as_str()) == Some(EXPORT_APP)
        && value.get("version").and_then(|v| v.as_u64()) == Some(EXPORT_VERSION as u64);
    if !ours {
        return Err(invalid_file());
    }
    serde_json::from_value(value).map_err(|e| error::CONN_FILE_UNKNOWN.cause(e))
}

fn derive_key(password: &str, salt: &[u8], iterations: NonZeroU32) -> LessSafeKey {
    let mut key = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        salt,
        password.as_bytes(),
        &mut key,
    );
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("AES-256 密钥长度固定为 32"))
}

fn seal(password: &str, payload: &SecretPayload) -> ApiResult<Sealed> {
    let failed = |e: String| error::SERVICE_ERROR.cause(e);
    let salt = random::<SALT_LEN>().map_err(failed)?;
    let nonce = random::<NONCE_LEN>().map_err(failed)?;
    let iterations = NonZeroU32::new(KDF_ITERATIONS).expect("次数大于 0");
    let key = derive_key(password, &salt, iterations);
    let mut buf = serde_json::to_vec(payload).map_err(|e| error::SERVICE_ERROR.cause(e))?;
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| failed("加密失败".into()))?;
    Ok(Sealed {
        kdf: KDF.into(),
        iterations: KDF_ITERATIONS,
        salt: B64.encode(salt),
        nonce: B64.encode(nonce),
        data: B64.encode(buf),
    })
}

fn open(password: &str, sealed: &Sealed) -> ApiResult<SecretPayload> {
    let iterations = NonZeroU32::new(sealed.iterations)
        .filter(|n| sealed.kdf == KDF && n.get() <= MAX_KDF_ITERATIONS)
        .ok_or_else(invalid_file)?;
    let salt = B64.decode(&sealed.salt).map_err(|_| invalid_file())?;
    let nonce: [u8; NONCE_LEN] = B64
        .decode(&sealed.nonce)
        .ok()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(invalid_file)?;
    let mut buf = B64.decode(&sealed.data).map_err(|_| invalid_file())?;
    let key = derive_key(password, &salt, iterations);
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| error::CONN_FILE_PASSWORD_WRONG.err())?;
    serde_json::from_slice(plain).map_err(|_| invalid_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ssh::{SshAuth, SshHost};
    use crate::model::tests::mysql;

    fn with_ssh() -> (Connection, SshBundle) {
        let mut a = mysql("a", "g");
        a.ssh_id = "s1".into();
        let p = SshProfile {
            id: "s1".into(),
            name: "bastion".into(),
            server: SshHost {
                host: "bastion".into(),
                user: "u".into(),
                auth: SshAuth::Password,
                password: "sshpw".into(),
                ..Default::default()
            },
            jumps: vec![SshHost {
                id: "j1".into(),
                host: "jump".into(),
                user: "u".into(),
                auth: SshAuth::Key,
                key_id: "k1".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (private_key, _) = keyfile::generate("kp").unwrap();
        let key = KeyMaterial {
            key: SshKey {
                id: "k1".into(),
                name: "deploy".into(),
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:x".into(),
                encrypted: true,
                ..Default::default()
            },
            private_key,
            passphrase: "kp".into(),
        };
        (
            a,
            SshBundle {
                profiles: vec![p],
                keys: vec![key],
            },
        )
    }

    #[test]
    fn round_trip_with_settings() {
        let mut cfg = AppConfig::default();
        cfg.ui.theme = "dark".into();
        cfg.editor.font_size = 16;
        cfg.keymap.insert("run".into(), vec!["F9".into()]);
        cfg.proxy = ProxySettings {
            kind: "http".into(),
            host: "proxy.local".into(),
            port: 3128,
            user: "pu".into(),
        };
        let (conn, ssh) = with_ssh();
        let text = export(
            vec![conn],
            ssh,
            Some(Settings::from_config(&cfg, "proxypw".into())),
            "export-pw",
        )
        .unwrap();
        for secret in ["\"pw\"", "sshpw", "proxypw", "PRIVATE KEY", "\"kp\""] {
            assert!(!text.contains(secret), "导出文件里没有明文 {secret}");
        }
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for k in [
            "app",
            "version",
            "exportedAt",
            "connections",
            "ssh",
            "keys",
            "settings",
            "secrets",
        ] {
            assert!(value.get(k).is_some(), "导出文件有 {k}");
        }

        assert_eq!(
            import(&text, "wrong").unwrap_err().code,
            error::CONN_FILE_PASSWORD_WRONG.0
        );
        assert_eq!(
            import(&text, "").unwrap_err().code,
            error::CONN_FILE_PASSWORD_WRONG.0
        );
        let r = import(&text, "export-pw").unwrap();
        let c = &r.connections[0];
        assert_eq!((c.password.as_str(), c.ssh_id.as_str()), ("pw", "s1"));
        let p = &r.ssh.profiles[0];
        assert_eq!(
            (
                p.name.as_str(),
                p.server.host.as_str(),
                p.server.password.as_str()
            ),
            ("bastion", "bastion", "sshpw")
        );
        assert_eq!(p.jumps[0].key_id, "k1");
        let k = &r.ssh.keys[0];
        assert_eq!(
            (k.key.name.as_str(), k.passphrase.as_str()),
            ("deploy", "kp")
        );
        assert!(k.private_key.contains("PRIVATE KEY"));

        // 连接引用了文件里没有的 SSH 配置，SSH 配置引用了文件里没有的密钥。
        let mut bad = value.clone();
        bad["ssh"] = serde_json::json!([]);
        assert_eq!(
            import(&bad.to_string(), "export-pw").unwrap_err().msg.i18n,
            "err.import.invalidConn"
        );
        let mut bad = value.clone();
        bad["keys"] = serde_json::json!([]);
        assert_eq!(
            import(&bad.to_string(), "export-pw").unwrap_err().msg.i18n,
            "err.import.invalidSsh"
        );
        let s = r.settings.unwrap();
        assert_eq!(s.ui.theme, "dark");
        assert_eq!(s.editor.font_size, 16);
        assert_eq!(s.keymap["run"], vec!["F9"]);
        assert_eq!(s.proxy.as_ref(), Some(&cfg.proxy));
        assert_eq!(s.proxy_password, "proxypw");
    }

    #[test]
    fn old_file_keeps_current_proxy() {
        let mut value: serde_json::Value = serde_json::from_str(
            &export(
                vec![],
                SshBundle::default(),
                Some(Settings::from_config(&AppConfig::default(), String::new())),
                "p",
            )
            .unwrap(),
        )
        .unwrap();
        value["settings"].as_object_mut().unwrap().remove("proxy");
        let s = import(&value.to_string(), "p").unwrap().settings.unwrap();
        assert_eq!(s.proxy, None);
        let mut cfg = AppConfig::default();
        cfg.proxy.kind = "socks5".into();
        cfg.proxy.host = "h".into();
        let before = cfg.proxy.clone();
        s.apply(&mut cfg);
        assert_eq!(cfg.proxy, before, "文件里没有代理时保持不变");
    }

    #[test]
    fn selected_export_has_no_settings_and_needs_password() {
        let text = export(vec![mysql("a", "")], SshBundle::default(), None, "p").unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(value.get("settings").is_none());
        assert!(value.get("ssh").is_none());
        assert_eq!(import(&text, "p").unwrap().settings, None);
        assert_eq!(
            export(vec![mysql("a", "")], SshBundle::default(), None, "")
                .unwrap_err()
                .code,
            error::EXPORT_PASSWORD_REQUIRED.0
        );
    }

    #[test]
    fn import_checks_everything_first() {
        let text = export(
            vec![mysql("a", ""), mysql("b", "")],
            SshBundle::default(),
            Some(Settings::from_config(&AppConfig::default(), String::new())),
            "p",
        )
        .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();

        let mut bad = value.clone();
        bad["connections"][1]["host"] = "".into();
        assert_eq!(
            import(&bad.to_string(), "p").unwrap_err().msg.i18n,
            "err.import.invalidConn"
        );
        let mut bad = value.clone();
        bad["settings"]["ui"]["theme"] = "neon".into();
        assert_eq!(
            import(&bad.to_string(), "p").unwrap_err().msg.i18n,
            "err.import.invalidSettings"
        );

        value["connections"][0]["password"] = "plain".into();
        let r = import(&value.to_string(), "p").unwrap();
        assert_eq!(r.connections[0].password, "pw", "文件里的明文密码不生效");
    }

    #[test]
    fn rejects_other_formats() {
        let old = r#"{"format":"rain-data-connections","version":1,"connections":[]}"#;
        let other_app = r#"{"app":"rain-term","version":2,"connections":[]}"#;
        let ncx = r#"<?xml version="1.0"?><Connections Ver="1.5"></Connections>"#;
        for text in [old, other_app, ncx, "{}", "[]"] {
            assert_eq!(
                import(text, "p").unwrap_err().code,
                error::CONN_FILE_UNKNOWN.0,
                "{text}"
            );
        }
    }
}
