use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::model::Connection;
use crate::util::write_file_atomic;

/// 数据库密码。其他种类见 [`Connection::secrets_mut`]。
pub const PASSWORD: &str = "password";
/// 设置里的默认代理的密码按这个 ID 保存，不会和连接 ID 重复。
pub const DEFAULT_PROXY_ID: &str = "@settings";
pub const DEFAULT_PROXY_PASS: &str = "proxy.password";
/// 设置里的 SSH 配置的密码按“前缀 + 配置 ID”保存，见 [`crate::model::SshProfile::secret_id`]。
pub const SSH_ID_PREFIX: &str = "@ssh:";
/// 密钥管理里的私钥和私钥密码按“前缀 + 密钥 ID”保存。
pub const KEY_ID_PREFIX: &str = "@key:";
pub const PRIVATE_KEY: &str = "privateKey";
pub const KEY_PASSPHRASE: &str = "passphrase";

/// 密码存储后端：正式运行用加密文件，测试用内存实现。
pub trait SecretBackend: Send + Sync {
    /// 不存在时返回空字符串。
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String>;
    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String>;
    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String>;
    /// 这个连接保存了哪些种类的密码。
    fn kinds(&self, conn_id: &str) -> Vec<String>;
}

/// 按连接 ID 保存连接用到的各种密码。
pub struct Secrets {
    backend: Box<dyn SecretBackend>,
}

impl Secrets {
    pub fn new(backend: Box<dyn SecretBackend>) -> Self {
        Secrets { backend }
    }

    pub fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        self.backend.get(conn_id, kind)
    }

    pub fn has(&self, conn_id: &str, kind: &str) -> bool {
        self.get(conn_id, kind).is_ok_and(|v| !v.is_empty())
    }

    pub fn kinds(&self, conn_id: &str) -> Vec<String> {
        self.backend.kinds(conn_id)
    }

    /// value 为空表示删除。
    pub fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            self.backend.delete(conn_id, kind)
        } else {
            self.backend.set(conn_id, kind, value)
        }
    }

    /// 把已保存的密码填入连接中为空的密码类字段。
    pub fn fill(&self, conn: &mut Connection) -> Result<(), String> {
        let id = conn.id.clone();
        self.fill_pairs(&id, conn.secrets_mut())
    }

    /// 把 id 下已保存的密码填入 fields 里为空的字段：(凭据种类, 值)。
    pub fn fill_pairs(&self, id: &str, fields: Vec<(String, &mut String)>) -> Result<(), String> {
        for (kind, value) in fields {
            if value.is_empty() {
                *value = self.get(id, &kind)?;
            }
        }
        Ok(())
    }

    /// 按 used（用到的种类和值）更新 id 下的密码：有值时保存，留空时保持原值，种类在 clear 里时删除；
    /// 不在 used 里的种类删除。
    pub fn replace(
        &self,
        id: &str,
        used: &[(String, String)],
        clear: &[&str],
    ) -> Result<(), String> {
        let mut writes: Vec<(String, &str)> = Vec::new();
        for (kind, value) in used {
            if !value.is_empty() {
                writes.push((kind.clone(), value));
            } else if clear.contains(&kind.as_str()) {
                writes.push((kind.clone(), ""));
            }
        }
        for kind in self.kinds(id) {
            if !used.iter().any(|(k, _)| *k == kind) {
                writes.push((kind, ""));
            }
        }
        for (kind, value) in writes {
            self.set(id, &kind, value)?;
        }
        Ok(())
    }

    pub fn delete_all(&self, conn_id: &str) -> Result<(), String> {
        let errs: Vec<String> = self
            .kinds(conn_id)
            .iter()
            .filter_map(|k| self.backend.delete(conn_id, k).err())
            .collect();
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }
}

const SECRETS_FILE: &str = "secrets.json";
const KEY_FILE: &str = "secret.key";
const KEY_LEN: usize = 32;
const FILE_VERSION: u32 = 1;

/// 加密文件：密码保存在数据目录的 secrets.json，用同目录 secret.key 里的随机密钥做 AES-256-GCM 加密。
/// 密钥和密码放在一起，只是不让人直接看到明文，能读取数据目录的人都能解出密码。
pub struct FileBackend {
    path: PathBuf,
    key_path: PathBuf,
    key: LessSafeKey,
    state: Mutex<FileState>,
}

struct FileState {
    data: SecretData,
    /// 新生成、还没写进 secret.key 的密钥，第一次保存时写入。
    unsaved_key: Option<[u8; KEY_LEN]>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretData {
    /// 连接或密钥 ID → 密码类型 → 密码。
    #[serde(default)]
    secrets: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    nonce: String,
    data: String,
}

impl FileBackend {
    /// 读取数据目录下的密码文件。密钥或密码文件损坏时改名留在原处并从空白开始，不影响启动。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(SECRETS_FILE);
        let key_path = dir.join(KEY_FILE);
        let stored = read_key(&key_path).unwrap_or_else(|e| {
            error!(err = %e, "密钥文件无效");
            move_aside(&key_path);
            None
        });
        let (key_bytes, unsaved_key) = match stored {
            Some(k) => (k, None),
            None => {
                let k = random::<KEY_LEN>()?;
                (k, Some(k))
            }
        };
        let key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &key_bytes).map_err(|_| "密钥长度错误".to_string())?,
        );
        let data = if unsaved_key.is_some() {
            if path.exists() {
                error!("找不到密钥，无法解开已保存的密码");
                move_aside(&path);
            }
            SecretData::default()
        } else {
            read_data(&path, &key).unwrap_or_else(|e| {
                error!(err = %e, "读取密码文件失败");
                move_aside(&path);
                SecretData::default()
            })
        };
        Ok(FileBackend {
            path,
            key_path,
            key,
            state: Mutex::new(FileState { data, unsaved_key }),
        })
    }

    /// 修改一份副本并写入文件，写入成功后才替换内存里的数据。
    fn update(&self, f: impl FnOnce(&mut SecretData)) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        let mut next = st.data.clone();
        f(&mut next);
        if let Some(k) = st.unsaved_key {
            write_file_atomic(&self.key_path, B64.encode(k).as_bytes())
                .map_err(|e| format!("写入 {} 失败: {e}", self.key_path.display()))?;
            st.unsaved_key = None;
        }
        let plain = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        let env = seal(&self.key, plain)?;
        let text = serde_json::to_vec_pretty(&env).map_err(|e| e.to_string())?;
        write_file_atomic(&self.path, &text)
            .map_err(|e| format!("写入 {} 失败: {e}", self.path.display()))?;
        st.data = next;
        Ok(())
    }
}

impl SecretBackend for FileBackend {
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        let st = self.state.lock().unwrap();
        Ok(st
            .data
            .secrets
            .get(conn_id)
            .and_then(|m| m.get(kind))
            .cloned()
            .unwrap_or_default())
    }

    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        self.update(|d| {
            d.secrets
                .entry(conn_id.to_string())
                .or_default()
                .insert(kind.to_string(), value.to_string());
        })
    }

    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String> {
        let exists = {
            let st = self.state.lock().unwrap();
            st.data
                .secrets
                .get(conn_id)
                .is_some_and(|m| m.contains_key(kind))
        };
        if !exists {
            return Ok(());
        }
        self.update(|d| {
            if let Some(m) = d.secrets.get_mut(conn_id) {
                m.remove(kind);
                if m.is_empty() {
                    d.secrets.remove(conn_id);
                }
            }
        })
    }

    fn kinds(&self, conn_id: &str) -> Vec<String> {
        let st = self.state.lock().unwrap();
        st.data
            .secrets
            .get(conn_id)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| "生成随机数失败".to_string())?;
    Ok(buf)
}

/// 文件不存在时返回 None。
fn read_key(path: &Path) -> Result<Option<[u8; KEY_LEN]>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读取 {} 失败: {e}", path.display())),
    };
    let bytes = B64.decode(text.trim()).map_err(|e| e.to_string())?;
    let key: [u8; KEY_LEN] = bytes
        .try_into()
        .map_err(|_| format!("{} 长度不对", path.display()))?;
    Ok(Some(key))
}

fn read_data(path: &Path, key: &LessSafeKey) -> Result<SecretData, String> {
    let text = match std::fs::read(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SecretData::default()),
        Err(e) => return Err(format!("读取 {} 失败: {e}", path.display())),
    };
    let env: Envelope = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    if env.version != FILE_VERSION {
        return Err(format!("不支持的密码文件版本 {}", env.version));
    }
    let plain = open_sealed(key, &env)?;
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

fn seal(key: &LessSafeKey, mut buf: Vec<u8>) -> Result<Envelope, String> {
    let nonce = random::<NONCE_LEN>()?;
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| "加密失败".to_string())?;
    Ok(Envelope {
        version: FILE_VERSION,
        nonce: B64.encode(nonce),
        data: B64.encode(buf),
    })
}

fn open_sealed(key: &LessSafeKey, env: &Envelope) -> Result<Vec<u8>, String> {
    let nonce: [u8; NONCE_LEN] = B64
        .decode(&env.nonce)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "nonce 长度不对".to_string())?;
    let mut buf = B64.decode(&env.data).map_err(|e| e.to_string())?;
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| "解密失败，密钥和密码文件对不上".to_string())?;
    Ok(plain.to_vec())
}

/// 把无法使用的文件改名为 "原名.broken-时间"，留给用户自己处理。
fn move_aside(path: &Path) {
    if !path.exists() {
        return;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let target = path.with_file_name(format!("{name}.broken-{stamp}"));
    match std::fs::rename(path, &target) {
        Ok(()) => warn!(file = %target.display(), "无法使用的文件已改名保留"),
        Err(e) => error!(file = %path.display(), err = %e, "改名失败"),
    }
}

#[derive(Default)]
pub struct MemoryBackend {
    map: Mutex<HashMap<(String, String), String>>,
}

impl SecretBackend for MemoryBackend {
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        let map = self.map.lock().unwrap();
        Ok(map
            .get(&(conn_id.to_string(), kind.to_string()))
            .cloned()
            .unwrap_or_default())
    }

    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        self.map
            .lock()
            .unwrap()
            .insert((conn_id.into(), kind.into()), value.into());
        Ok(())
    }

    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String> {
        self.map
            .lock()
            .unwrap()
            .remove(&(conn_id.to_string(), kind.to_string()));
        Ok(())
    }

    fn kinds(&self, conn_id: &str) -> Vec<String> {
        let mut kinds: Vec<String> = self
            .map
            .lock()
            .unwrap()
            .keys()
            .filter(|(c, _)| c == conn_id)
            .map(|(_, k)| k.clone())
            .collect();
        kinds.sort();
        kinds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("rdata-secrets-{}", crate::util::new_id()))
    }

    #[test]
    fn set_empty_deletes() {
        let s = Secrets::new(Box::new(MemoryBackend::default()));
        s.set("c1", PASSWORD, "pw").unwrap();
        assert!(s.has("c1", PASSWORD));
        s.set("c1", PASSWORD, "").unwrap();
        assert!(!s.has("c1", PASSWORD));
    }

    #[test]
    fn delete_all_only_touches_one_connection() {
        let s = Secrets::new(Box::new(MemoryBackend::default()));
        s.set("c1", PASSWORD, "a").unwrap();
        s.set("c2", PASSWORD, "c").unwrap();
        s.delete_all("c1").unwrap();
        assert!(!s.has("c1", PASSWORD));
        assert_eq!(s.get("c2", PASSWORD).unwrap(), "c");
    }

    #[test]
    fn file_backend_persists_encrypted() {
        let dir = temp_dir();
        let b = FileBackend::open(&dir).unwrap();
        assert!(!dir.join(KEY_FILE).exists(), "没有保存过密码时不写文件");
        b.set("c1", PASSWORD, "s3cret-pw").unwrap();
        b.set("c1", "other", "phrase").unwrap();
        b.set("c2", PASSWORD, "other").unwrap();
        b.delete("c2", PASSWORD).unwrap();

        let raw = std::fs::read_to_string(dir.join(SECRETS_FILE)).unwrap();
        assert!(!raw.contains("s3cret-pw"), "文件里没有明文");

        let b = FileBackend::open(&dir).unwrap();
        assert_eq!(b.get("c1", PASSWORD).unwrap(), "s3cret-pw");
        assert_eq!(b.get("c1", "other").unwrap(), "phrase");
        assert_eq!(b.get("c2", PASSWORD).unwrap(), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_key_moves_file_aside() {
        let dir = temp_dir();
        FileBackend::open(&dir)
            .unwrap()
            .set("c1", PASSWORD, "pw")
            .unwrap();
        std::fs::write(dir.join(KEY_FILE), B64.encode([7u8; KEY_LEN])).unwrap();

        let b = FileBackend::open(&dir).unwrap();
        assert_eq!(b.get("c1", PASSWORD).unwrap(), "");
        assert!(!dir.join(SECRETS_FILE).exists());
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("secrets.json.broken-")
            });
        assert!(kept, "解不开的文件改名保留");
        b.set("c1", PASSWORD, "new").unwrap();
        assert_eq!(
            FileBackend::open(&dir)
                .unwrap()
                .get("c1", PASSWORD)
                .unwrap(),
            "new"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
