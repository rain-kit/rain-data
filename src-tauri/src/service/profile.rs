//! 保存的配置：数据传输、结构同步、数据同步的设置保存在数据目录的 profiles/<id>.json，下次直接载入运行。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{self, ApiResult};
use crate::util::{new_id, write_file_atomic};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// 新建时为空，保存时生成。
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// 配置的种类：transfer、structureSync、dataSync。
    pub kind: String,
    /// 最后保存的时间（毫秒时间戳）。
    #[serde(default)]
    pub updated_at: i64,
    /// 各功能自己的设置，由前端解释。
    pub config: serde_json::Value,
}

pub struct Profiles {
    dir: PathBuf,
}

/// ID 只能是字母、数字和 -，防止拼出目录外的路径。
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Profiles {
    pub fn new(dir: PathBuf) -> Self {
        Profiles { dir }
    }

    fn path(&self, id: &str) -> ApiResult<PathBuf> {
        if !valid_id(id) {
            return Err(error::PARAM_INVALID.err());
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    /// 某一种的全部配置，按名称排序。读不了的文件跳过。
    pub fn list(&self, kind: &str) -> ApiResult<Vec<Profile>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error::PROFILE_IO.cause(e)),
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Profile>(&b).map_err(|e| e.to_string())) {
                Ok(p) if kind.is_empty() || p.kind == kind => out.push(p),
                Ok(_) => {}
                Err(e) => warn!(path = %path.display(), error = %e, "读取配置失败"),
            }
        }
        out.sort_by_key(|p| p.name.to_lowercase());
        Ok(out)
    }

    /// 保存配置，ID 为空时新建。
    pub fn save(&self, mut p: Profile) -> ApiResult<Profile> {
        if p.name.trim().is_empty() {
            return Err(error::OBJECT_NAME_EMPTY.err());
        }
        if p.id.is_empty() {
            p.id = new_id();
        }
        p.name = p.name.trim().to_string();
        p.updated_at = chrono::Utc::now().timestamp_millis();
        let path = self.path(&p.id)?;
        let data = serde_json::to_vec_pretty(&p).map_err(|e| error::PROFILE_IO.cause(e))?;
        write_file_atomic(&path, &data).map_err(|e| error::PROFILE_IO.cause(e))?;
        Ok(p)
    }

    pub fn delete(&self, id: &str) -> ApiResult<()> {
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(error::PROFILE_NOT_FOUND.err()),
            Err(e) => Err(error::PROFILE_IO.cause(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_delete() {
        let dir = std::env::temp_dir().join(format!("rdata-profiles-{}", new_id()));
        let p = Profiles::new(dir.clone());
        assert!(p.list("transfer").unwrap().is_empty());
        let saved = p
            .save(Profile {
                id: String::new(),
                name: " nightly ".into(),
                kind: "transfer".into(),
                updated_at: 0,
                config: serde_json::json!({ "a": 1 }),
            })
            .unwrap();
        assert!(valid_id(&saved.id));
        assert_eq!(saved.name, "nightly");
        let again = p.save(Profile { name: "b".into(), ..saved.clone() }).unwrap();
        assert_eq!(again.id, saved.id);
        let list = p.list("transfer").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "b");
        assert!(p.list("dataSync").unwrap().is_empty());
        assert_eq!(p.delete("../x").unwrap_err().code, error::PARAM_INVALID.0);
        p.delete(&saved.id).unwrap();
        assert_eq!(p.delete(&saved.id).unwrap_err().code, error::PROFILE_NOT_FOUND.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
