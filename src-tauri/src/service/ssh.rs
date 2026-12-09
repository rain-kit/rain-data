//! 设置里的 SSH 配置：保存在数据目录的 ssh.json，密码加密存进 secrets.json。
//! 连接按 ID 引用（`Connection::ssh_id`），多个连接可以共用一个；建立隧道时由 [`super::conn::ConnService`] 读取。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::Local;
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::error::{self, ApiResult};
use crate::events::{self, EventSink};
use crate::model::SshProfile;
use crate::secrets::Secrets;
use crate::util::{new_id, write_file_atomic};

#[derive(Default, Serialize, Deserialize)]
struct SshFile {
    #[serde(default)]
    profiles: Vec<SshProfile>,
}

/// 返回给前端的 SSH 配置：不含密码，只告诉前端保存了哪些。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshView {
    #[serde(flatten)]
    pub profile: SshProfile,
    /// 已保存的密码种类（见 [`SshProfile::secrets_mut`]），编辑时据此提示“留空保持不变”。
    pub saved_secrets: Vec<String>,
}

pub struct SshService {
    path: PathBuf,
    lock: Mutex<()>,
    secrets: Arc<Secrets>,
    events: Arc<dyn EventSink>,
}

impl SshService {
    pub fn new(path: PathBuf, secrets: Arc<Secrets>, events: Arc<dyn EventSink>) -> Self {
        SshService {
            path,
            lock: Mutex::new(()),
            secrets,
            events,
        }
    }

    fn load(&self) -> ApiResult<Vec<SshProfile>> {
        let data = match std::fs::read(&self.path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error::SSH_FILE_IO.cause(e)),
        };
        if data.iter().all(u8::is_ascii_whitespace) {
            return Ok(Vec::new());
        }
        let f: SshFile = serde_json::from_slice(&data).map_err(|e| error::SSH_FILE_IO.cause(e))?;
        Ok(f.profiles
            .into_iter()
            .map(|mut p| {
                p.normalize();
                p
            })
            .collect())
    }

    /// 读出列表交给 `f` 修改，`f` 成功后写回（不含密码）。整个过程持有锁。
    fn modify<T>(&self, f: impl FnOnce(&mut Vec<SshProfile>) -> ApiResult<T>) -> ApiResult<T> {
        let _g = self.lock.lock().unwrap();
        let mut list = self.load()?;
        let out = f(&mut list)?;
        let profiles = list
            .into_iter()
            .map(|mut p| {
                p.clear_secrets();
                p
            })
            .collect();
        let data = serde_json::to_vec_pretty(&SshFile { profiles }).map_err(|e| error::SSH_FILE_IO.cause(e))?;
        write_file_atomic(&self.path, &data).map_err(|e| error::SSH_FILE_IO.cause(e))?;
        Ok(out)
    }

    fn all(&self) -> ApiResult<Vec<SshProfile>> {
        let _g = self.lock.lock().unwrap();
        self.load()
    }

    fn changed(&self) {
        self.events.emit(events::SSH_CHANGED, serde_json::Value::Null);
    }

    fn view(&self, mut p: SshProfile) -> SshView {
        let saved_secrets = self.secrets.kinds(&p.secret_id());
        p.clear_secrets();
        SshView {
            profile: p,
            saved_secrets,
        }
    }

    /// 全部 SSH 配置（不含密码），按保存顺序。
    pub fn list(&self) -> ApiResult<Vec<SshView>> {
        Ok(self.all()?.into_iter().map(|p| self.view(p)).collect())
    }

    /// 不含密码。
    pub fn get(&self, id: &str) -> ApiResult<SshProfile> {
        self.all()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| error::SSH_NOT_FOUND.err())
    }

    /// 读出 SSH 配置并填好已保存的密码，建立隧道用。
    pub fn resolve(&self, id: &str) -> ApiResult<SshProfile> {
        let mut p = self.get(id)?;
        self.fill(&mut p)?;
        Ok(p)
    }

    /// 把已保存的密码填入为空的密码字段。
    pub fn fill(&self, p: &mut SshProfile) -> ApiResult<()> {
        let id = p.secret_id();
        self.secrets
            .fill_pairs(&id, p.secrets_mut())
            .map_err(|e| error::SECRET_READ_FAILED.cause(e))
    }

    /// 新建（ID 为空）或修改。密码留空表示保持原值，认证方式不再用到的密码删除。
    pub fn save(&self, mut p: SshProfile) -> ApiResult<SshView> {
        p.normalize();
        p.validate().map_err(|e| error::SSH_INVALID.msg(e))?;
        let is_new = p.id.is_empty();
        let saved = self.modify(|list| {
            if is_new {
                p.id = new_id();
                p.created_at = Some(Local::now());
            } else {
                let old = list.iter().find(|x| x.id == p.id).ok_or(error::SSH_NOT_FOUND)?;
                p.created_at = old.created_at;
            }
            self.store_secrets(&mut p)?;
            match list.iter_mut().find(|x| x.id == p.id) {
                Some(slot) => *slot = p.clone(),
                None => list.push(p.clone()),
            }
            Ok(p)
        })?;
        info!(ssh = %saved.name, new = is_new, "SSH 配置已保存");
        self.changed();
        Ok(self.view(saved))
    }

    fn store_secrets(&self, p: &mut SshProfile) -> ApiResult<()> {
        let id = p.secret_id();
        let used: Vec<(String, String)> = p
            .secrets_mut()
            .into_iter()
            .map(|(k, v)| (k, std::mem::take(v)))
            .collect();
        self.secrets.replace(&id, &used, &[]).map_err(|e| {
            error!(ssh = %p.name, err = %e, "保存 SSH 密码失败");
            error::SECRET_STORE_FAILED.cause(e)
        })
    }

    /// 删除配置和它的密码。是否还有连接在用由调用方检查。
    pub(super) fn delete(&self, id: &str) -> ApiResult<()> {
        let p = self.modify(|list| {
            let idx = list.iter().position(|p| p.id == id).ok_or(error::SSH_NOT_FOUND)?;
            Ok(list.remove(idx))
        })?;
        if let Err(e) = self.secrets.delete_all(&p.secret_id()) {
            warn!(ssh = %p.name, err = %e, "删除 SSH 密码失败");
        }
        info!(ssh = %p.name, "SSH 配置已删除");
        self.changed();
        Ok(())
    }

    /// 保存导入的 SSH 配置（带密码），返回使用的 ID：已有登录目标相同的就复用它，
    /// 并补上它还没保存的密码；没有时新建。
    pub fn import(&self, mut p: SshProfile) -> ApiResult<String> {
        p.normalize();
        p.validate().map_err(|e| error::SSH_INVALID.msg(e))?;
        let (id, created) = self.modify(|list| {
            if let Some(old) = list.iter().find(|x| x.same_target(&p)) {
                p.id = old.id.clone();
                for (j, o) in p.jumps.iter_mut().zip(&old.jumps) {
                    j.id = o.id.clone();
                }
                let sid = p.secret_id();
                for (kind, value) in p.secrets_mut() {
                    if !value.is_empty() && !self.secrets.has(&sid, &kind) {
                        self.secrets
                            .set(&sid, &kind, value)
                            .map_err(|e| error::SECRET_STORE_FAILED.cause(e))?;
                    }
                }
                return Ok((p.id.clone(), false));
            }
            p.id = new_id();
            p.created_at = Some(Local::now());
            self.store_secrets(&mut p)?;
            list.push(p.clone());
            Ok((p.id.clone(), true))
        })?;
        if created {
            info!(ssh = %p.name, "已导入 SSH 配置");
            self.changed();
        }
        Ok(id)
    }

    /// 带密码导出；only 为 None 时导出全部，否则只导出这些 ID 的。
    pub fn export(&self, only: Option<&[String]>) -> ApiResult<Vec<SshProfile>> {
        let mut list = self.all()?;
        if let Some(ids) = only {
            list.retain(|p| ids.contains(&p.id));
        }
        for p in &mut list {
            self.fill(p)?;
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ssh::{SshAuth, SshHost};
    use crate::events::NoopSink;
    use crate::secrets::MemoryBackend;

    fn service() -> (SshService, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rdata-ssh-{}", new_id()));
        let s = SshService::new(
            dir.join("ssh.json"),
            Arc::new(Secrets::new(Box::new(MemoryBackend::default()))),
            Arc::new(NoopSink),
        );
        (s, dir)
    }

    fn profile(password: &str) -> SshProfile {
        SshProfile {
            server: SshHost {
                host: "bastion".into(),
                user: "ops".into(),
                auth: SshAuth::Password,
                password: password.into(),
                ..Default::default()
            },
            jumps: vec![SshHost {
                host: "jump".into(),
                user: "ops".into(),
                auth: SshAuth::Key,
                key_file: "~/.ssh/id".into(),
                passphrase: "kp".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn save_keeps_secrets_out_of_file() {
        let (s, dir) = service();
        let v = s.save(profile("sshpw")).unwrap();
        let jump = v.profile.jumps[0].id.clone();
        assert_eq!(v.profile.name, "ops@bastion");
        assert!(v.profile.server.password.is_empty());
        assert_eq!(v.saved_secrets, [format!("jump.{jump}.passphrase"), "ssh.password".to_string()]);
        let raw = std::fs::read_to_string(dir.join("ssh.json")).unwrap();
        assert!(!raw.contains("sshpw") && !raw.contains("\"kp\""), "密码不能写入 ssh.json");

        // 密码留空保持原值；改成 Agent 后不再保存密码。
        let mut p = v.profile.clone();
        p.name = "prod".into();
        let v = s.save(p.clone()).unwrap();
        assert_eq!(v.saved_secrets.len(), 2);
        let r = s.resolve(&p.id).unwrap();
        assert_eq!((r.server.password.as_str(), r.jumps[0].passphrase.as_str()), ("sshpw", "kp"));
        p.server.auth = SshAuth::Agent;
        assert_eq!(s.save(p.clone()).unwrap().saved_secrets, [format!("jump.{jump}.passphrase")]);

        p.server.host.clear();
        assert_eq!(s.save(p.clone()).unwrap_err().code, error::SSH_INVALID.0);
        p.id = "nope".into();
        p.server.host = "h".into();
        assert_eq!(s.save(p).unwrap_err().code, error::SSH_NOT_FOUND.0);

        s.delete(&v.profile.id).unwrap();
        assert!(s.list().unwrap().is_empty());
        assert_eq!(s.resolve(&v.profile.id).unwrap_err().code, error::SSH_NOT_FOUND.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn import_reuses_same_target() {
        let (s, dir) = service();
        let id = s.save(profile("")).unwrap().profile.id;
        let mut other = profile("sshpw");
        other.name = "from file".into();
        assert_eq!(s.import(other.clone()).unwrap(), id, "登录目标相同时复用");
        assert_eq!(s.resolve(&id).unwrap().server.password, "sshpw", "补上没保存的密码");
        other.server.password = "changed".into();
        s.import(other.clone()).unwrap();
        assert_eq!(s.resolve(&id).unwrap().server.password, "sshpw", "已保存的密码不覆盖");

        other.server.user = "root".into();
        let new = s.import(other).unwrap();
        assert_ne!(new, id);
        assert_eq!(s.list().unwrap().len(), 2);
        assert_eq!(s.export(Some(&[new.clone()])).unwrap()[0].server.password, "changed");
        assert_eq!(s.export(None).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
