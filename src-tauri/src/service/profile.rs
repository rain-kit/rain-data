//! 保存的配置：数据传输、结构同步、数据同步的设置保存在数据目录的 profiles/<id>.json，下次直接载入运行。

use std::path::{Path, PathBuf};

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
    /// 列表里的位置，小的在前。新建时排到最后，保存时保留原来的位置，只由 [`Profiles::reorder`] 修改。
    #[serde(default)]
    pub order: i64,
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

    fn read(path: &Path) -> Result<Profile, String> {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&data).map_err(|e| e.to_string())
    }

    fn write(path: &Path, p: &Profile) -> ApiResult<()> {
        let data = serde_json::to_vec_pretty(p).map_err(|e| error::PROFILE_IO.cause(e))?;
        write_file_atomic(path, &data).map_err(|e| error::PROFILE_IO.cause(e))
    }

    /// 某一种的全部配置，按拖动排好的顺序，顺序相同的按名称。读不了的文件跳过。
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
            match Self::read(&path) {
                Ok(p) if kind.is_empty() || p.kind == kind => out.push(p),
                Ok(_) => {}
                Err(e) => warn!(path = %path.display(), error = %e, "读取配置失败"),
            }
        }
        out.sort_by_cached_key(|p| (p.order, p.name.to_lowercase()));
        Ok(out)
    }

    /// 保存配置，ID 为空时新建。
    pub fn save(&self, mut p: Profile) -> ApiResult<Profile> {
        if p.name.trim().is_empty() {
            return Err(error::OBJECT_NAME_EMPTY.err());
        }
        let old = if p.id.is_empty() {
            p.id = new_id();
            None
        } else {
            Self::read(&self.path(&p.id)?).ok()
        };
        p.order = match old {
            Some(old) => old.order,
            None => self.list("")?.iter().map(|x| x.order + 1).max().unwrap_or(0),
        };
        p.name = p.name.trim().to_string();
        p.updated_at = chrono::Utc::now().timestamp_millis();
        Self::write(&self.path(&p.id)?, &p)?;
        Ok(p)
    }

    /// 按 ids 的先后重新排列，不改修改时间；已经不存在的 ID 跳过。
    pub fn reorder(&self, ids: &[String]) -> ApiResult<()> {
        for (i, id) in ids.iter().enumerate() {
            let path = self.path(id)?;
            let Ok(mut p) = Self::read(&path) else { continue };
            if p.order != i as i64 {
                p.order = i as i64;
                Self::write(&path, &p)?;
            }
        }
        Ok(())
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
                order: 0,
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

    #[test]
    fn reorder_keeps_position() {
        let dir = std::env::temp_dir().join(format!("rdata-profiles-{}", new_id()));
        let p = Profiles::new(dir.clone());
        let add = |name: &str| {
            p.save(Profile { id: String::new(), name: name.into(), kind: "dataSync".into(), updated_at: 0, order: 0, config: serde_json::json!({}) })
                .unwrap()
        };
        let names = |p: &Profiles| p.list("dataSync").unwrap().into_iter().map(|x| x.name).collect::<Vec<_>>();
        // 新建的排在最后，不按名称。
        let c = add("c");
        let a = add("a");
        let b = add("b");
        assert_eq!(names(&p), ["c", "a", "b"]);

        let before = p.list("dataSync").unwrap();
        p.reorder(&[b.id.clone(), "gone".into(), c.id.clone(), a.id.clone()]).unwrap();
        assert_eq!(names(&p), ["b", "c", "a"]);
        let after = p.list("dataSync").unwrap();
        let stamp = |l: &[Profile], id: &str| l.iter().find(|x| x.id == id).unwrap().updated_at;
        assert_eq!(stamp(&after, &a.id), stamp(&before, &a.id));

        // 保存时不传位置也保留原来的位置。
        p.save(Profile { name: "a2".into(), order: 0, ..a.clone() }).unwrap();
        assert_eq!(names(&p), ["b", "c", "a2"]);
        add("d");
        assert_eq!(names(&p), ["b", "c", "a2", "d"]);
        assert_eq!(p.reorder(&["../x".into()]).unwrap_err().code, error::PARAM_INVALID.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
