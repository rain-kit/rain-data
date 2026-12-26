//! 保存的配置：数据传输、结构同步、数据同步的设置保存在数据目录的 profiles/<id>.json，下次直接载入运行。
//! 分组保存在同一目录的 _groups.json，按列表的先后排列。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
    /// 所在分组的 ID，空为不分组。新建时可以指定，保存已有的配置时保留原来的分组，只由 [`Profiles::reorder`] 和删除分组修改。
    #[serde(default)]
    pub group: String,
    /// 各功能自己的设置，由前端解释。
    pub config: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileGroup {
    /// 新建时为空，保存时生成。
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// 和配置的 kind 相同，分组只放同一种配置。
    pub kind: String,
}

/// 调整顺序时的一项：配置和它放进的分组（空为不分组）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSlot {
    pub id: String,
    #[serde(default)]
    pub group: String,
}

#[derive(Default, Serialize, Deserialize)]
struct GroupFile {
    groups: Vec<ProfileGroup>,
}

pub struct Profiles {
    dir: PathBuf,
    /// 修改分组文件，以及按分组改写配置时持有。
    lock: Mutex<()>,
}

/// ID 只能是字母、数字和 -，防止拼出目录外的路径。
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Profiles {
    pub fn new(dir: PathBuf) -> Self {
        Profiles {
            dir,
            lock: Mutex::new(()),
        }
    }

    fn path(&self, id: &str) -> ApiResult<PathBuf> {
        if !valid_id(id) {
            return Err(error::PARAM_INVALID.err());
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn groups_path(&self) -> PathBuf {
        self.dir.join("_groups.json")
    }

    fn read(path: &Path) -> Result<Profile, String> {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&data).map_err(|e| e.to_string())
    }

    fn write(path: &Path, p: &Profile) -> ApiResult<()> {
        let data = serde_json::to_vec_pretty(p).map_err(|e| error::PROFILE_IO.cause(e))?;
        write_file_atomic(path, &data).map_err(|e| error::PROFILE_IO.cause(e))
    }

    fn read_groups(&self) -> ApiResult<Vec<ProfileGroup>> {
        match std::fs::read(self.groups_path()) {
            Ok(data) => serde_json::from_slice::<GroupFile>(&data)
                .map(|f| f.groups)
                .map_err(|e| error::PROFILE_IO.cause(e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(error::PROFILE_IO.cause(e)),
        }
    }

    fn write_groups(&self, groups: Vec<ProfileGroup>) -> ApiResult<()> {
        let data = serde_json::to_vec_pretty(&GroupFile { groups })
            .map_err(|e| error::PROFILE_IO.cause(e))?;
        write_file_atomic(&self.groups_path(), &data).map_err(|e| error::PROFILE_IO.cause(e))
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
            if path.extension().is_none_or(|e| e != "json")
                || !path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(valid_id)
            {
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
        match old {
            Some(old) => {
                p.order = old.order;
                p.group = old.group;
            }
            None => {
                p.order = self
                    .list("")?
                    .iter()
                    .map(|x| x.order + 1)
                    .max()
                    .unwrap_or(0);
                if !p.group.is_empty()
                    && !self
                        .read_groups()?
                        .iter()
                        .any(|g| g.id == p.group && g.kind == p.kind)
                {
                    p.group.clear();
                }
            }
        }
        p.name = p.name.trim().to_string();
        p.updated_at = chrono::Utc::now().timestamp_millis();
        Self::write(&self.path(&p.id)?, &p)?;
        Ok(p)
    }

    /// 按 items 的先后重新排列，并放进各自的分组，不改修改时间；已经不存在的配置跳过，分组不存在时报错。
    pub fn reorder(&self, items: &[ProfileSlot]) -> ApiResult<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let groups = self.read_groups()?;
        let mut found = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let path = self.path(&item.id)?;
            let Ok(p) = Self::read(&path) else { continue };
            if !item.group.is_empty()
                && !groups
                    .iter()
                    .any(|g| g.id == item.group && g.kind == p.kind)
            {
                return Err(error::PROFILE_GROUP_NOT_FOUND.err());
            }
            found.push((i, item, path, p));
        }
        for (i, item, path, mut p) in found {
            if p.order != i as i64 || p.group != item.group {
                p.order = i as i64;
                p.group = item.group.clone();
                Self::write(&path, &p)?;
            }
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> ApiResult<()> {
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(error::PROFILE_NOT_FOUND.err())
            }
            Err(e) => Err(error::PROFILE_IO.cause(e)),
        }
    }

    /// 某一种的分组（kind 为空时全部），按排好的顺序。
    pub fn groups(&self, kind: &str) -> ApiResult<Vec<ProfileGroup>> {
        Ok(self
            .read_groups()?
            .into_iter()
            .filter(|g| kind.is_empty() || g.kind == kind)
            .collect())
    }

    /// 新建（ID 为空，排到最后）或重命名分组；同一种配置下名称不区分大小写、不能重复。
    pub fn save_group(&self, mut g: ProfileGroup) -> ApiResult<ProfileGroup> {
        let name = g.name.trim().to_string();
        if name.is_empty() {
            return Err(error::OBJECT_NAME_EMPTY.err());
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut groups = self.read_groups()?;
        let lower = name.to_lowercase();
        if groups
            .iter()
            .any(|x| x.id != g.id && x.kind == g.kind && x.name.to_lowercase() == lower)
        {
            return Err(error::PROFILE_GROUP_EXISTS.err());
        }
        g.name = name;
        if g.id.is_empty() {
            g.id = new_id();
            groups.push(g.clone());
        } else {
            let Some(old) = groups.iter_mut().find(|x| x.id == g.id) else {
                return Err(error::PROFILE_GROUP_NOT_FOUND.err());
            };
            old.name = g.name.clone();
            g.kind = old.kind.clone();
        }
        self.write_groups(groups)?;
        Ok(g)
    }

    /// 删除分组，里面的配置改为不分组，位置不变。
    pub fn delete_group(&self, id: &str) -> ApiResult<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut groups = self.read_groups()?;
        let before = groups.len();
        groups.retain(|g| g.id != id);
        if groups.len() == before {
            return Err(error::PROFILE_GROUP_NOT_FOUND.err());
        }
        for mut p in self.list("")?.into_iter().filter(|p| p.group == id) {
            p.group.clear();
            Self::write(&self.path(&p.id)?, &p)?;
        }
        self.write_groups(groups)
    }

    /// 按 ids 的先后重新排列这些分组，其他分组的位置不变；已经不存在的 ID 跳过。
    pub fn reorder_groups(&self, ids: &[String]) -> ApiResult<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let groups = self.read_groups()?;
        let listed: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut picked = ids
            .iter()
            .filter_map(|id| groups.iter().find(|g| &g.id == id))
            .cloned();
        let next: Vec<ProfileGroup> = groups
            .iter()
            .map(|g| {
                if listed.contains(g.id.as_str()) {
                    picked.next().unwrap_or_else(|| g.clone())
                } else {
                    g.clone()
                }
            })
            .collect();
        if next != groups {
            self.write_groups(next)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(name: &str, kind: &str) -> Profile {
        Profile {
            id: String::new(),
            name: name.into(),
            kind: kind.into(),
            updated_at: 0,
            order: 0,
            group: String::new(),
            config: serde_json::json!({}),
        }
    }

    fn group(name: &str, kind: &str) -> ProfileGroup {
        ProfileGroup {
            id: String::new(),
            name: name.into(),
            kind: kind.into(),
        }
    }

    fn slot(id: &str, group: &str) -> ProfileSlot {
        ProfileSlot {
            id: id.into(),
            group: group.into(),
        }
    }

    #[test]
    fn save_list_delete() {
        let dir = std::env::temp_dir().join(format!("rdata-profiles-{}", new_id()));
        let p = Profiles::new(dir.clone());
        assert!(p.list("transfer").unwrap().is_empty());
        let saved = p
            .save(Profile {
                name: " nightly ".into(),
                config: serde_json::json!({ "a": 1 }),
                ..profile("", "transfer")
            })
            .unwrap();
        assert!(valid_id(&saved.id));
        assert_eq!(saved.name, "nightly");
        let again = p
            .save(Profile {
                name: "b".into(),
                ..saved.clone()
            })
            .unwrap();
        assert_eq!(again.id, saved.id);
        let list = p.list("transfer").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "b");
        assert!(p.list("dataSync").unwrap().is_empty());
        assert_eq!(p.delete("../x").unwrap_err().code, error::PARAM_INVALID.0);
        p.delete(&saved.id).unwrap();
        assert_eq!(
            p.delete(&saved.id).unwrap_err().code,
            error::PROFILE_NOT_FOUND.0
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reorder_keeps_position() {
        let dir = std::env::temp_dir().join(format!("rdata-profiles-{}", new_id()));
        let p = Profiles::new(dir.clone());
        let add = |name: &str| p.save(profile(name, "dataSync")).unwrap();
        let names = |p: &Profiles| {
            p.list("dataSync")
                .unwrap()
                .into_iter()
                .map(|x| x.name)
                .collect::<Vec<_>>()
        };
        // 新建的排在最后，不按名称。
        let c = add("c");
        let a = add("a");
        let b = add("b");
        assert_eq!(names(&p), ["c", "a", "b"]);

        let before = p.list("dataSync").unwrap();
        p.reorder(&[
            slot(&b.id, ""),
            slot("gone", ""),
            slot(&c.id, ""),
            slot(&a.id, ""),
        ])
        .unwrap();
        assert_eq!(names(&p), ["b", "c", "a"]);
        let after = p.list("dataSync").unwrap();
        let stamp = |l: &[Profile], id: &str| l.iter().find(|x| x.id == id).unwrap().updated_at;
        assert_eq!(stamp(&after, &a.id), stamp(&before, &a.id));

        // 保存时不传位置也保留原来的位置。
        p.save(Profile {
            name: "a2".into(),
            order: 0,
            ..a.clone()
        })
        .unwrap();
        assert_eq!(names(&p), ["b", "c", "a2"]);
        add("d");
        assert_eq!(names(&p), ["b", "c", "a2", "d"]);
        assert_eq!(
            p.reorder(&[slot("../x", "")]).unwrap_err().code,
            error::PARAM_INVALID.0
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn groups() {
        let dir = std::env::temp_dir().join(format!("rdata-profiles-{}", new_id()));
        let p = Profiles::new(dir.clone());
        let g1 = p.save_group(group(" daily ", "transfer")).unwrap();
        assert_eq!(g1.name, "daily");
        assert_eq!(
            p.save_group(group("DAILY", "transfer")).unwrap_err().code,
            error::PROFILE_GROUP_EXISTS.0
        );
        let other = p.save_group(group("daily", "dataSync")).unwrap();
        let g2 = p.save_group(group("weekly", "transfer")).unwrap();
        assert_eq!(
            p.save_group(group(" ", "transfer")).unwrap_err().code,
            error::OBJECT_NAME_EMPTY.0
        );
        let names = |kind: &str| {
            p.groups(kind)
                .unwrap()
                .into_iter()
                .map(|g| g.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("transfer"), ["daily", "weekly"]);
        assert_eq!(names(""), ["daily", "daily", "weekly"]);
        // 分组文件不当作配置读取。
        assert!(p.list("").unwrap().is_empty());

        // 重命名不改种类，名称不能和同种的其他分组重复。
        let renamed = p
            .save_group(ProfileGroup {
                name: "nightly".into(),
                kind: "dataSync".into(),
                ..g1.clone()
            })
            .unwrap();
        assert_eq!(renamed.kind, "transfer");
        assert_eq!(
            p.save_group(ProfileGroup {
                name: "Weekly".into(),
                ..g1.clone()
            })
            .unwrap_err()
            .code,
            error::PROFILE_GROUP_EXISTS.0
        );
        assert_eq!(
            p.save_group(ProfileGroup {
                id: "gone".into(),
                ..group("x", "transfer")
            })
            .unwrap_err()
            .code,
            error::PROFILE_GROUP_NOT_FOUND.0
        );

        p.reorder_groups(&[g2.id.clone(), "gone".into(), g1.id.clone()])
            .unwrap();
        assert_eq!(names("transfer"), ["weekly", "nightly"]);
        assert_eq!(names(""), ["weekly", "daily", "nightly"]);

        // 新建的配置默认不分组；指定的分组不存在或不是同一种时也不分组。
        let a = p.save(profile("a", "transfer")).unwrap();
        assert_eq!(a.group, "");
        let b = p
            .save(Profile {
                group: g1.id.clone(),
                ..profile("b", "transfer")
            })
            .unwrap();
        assert_eq!(b.group, g1.id);
        assert_eq!(
            p.save(Profile {
                group: other.id.clone(),
                ..profile("c", "transfer")
            })
            .unwrap()
            .group,
            ""
        );

        // 移动到分组；再次保存时保留分组。
        p.reorder(&[slot(&b.id, &g1.id), slot(&a.id, &g2.id)])
            .unwrap();
        assert_eq!(
            p.save(Profile {
                group: String::new(),
                ..a.clone()
            })
            .unwrap()
            .group,
            g2.id
        );
        assert_eq!(
            p.reorder(&[slot(&a.id, &other.id)]).unwrap_err().code,
            error::PROFILE_GROUP_NOT_FOUND.0
        );

        // 删除分组后里面的配置改为不分组。
        p.delete_group(&g2.id).unwrap();
        assert_eq!(names("transfer"), ["nightly"]);
        let list = p.list("transfer").unwrap();
        assert_eq!(list.iter().find(|x| x.id == a.id).unwrap().group, "");
        assert_eq!(list.iter().find(|x| x.id == b.id).unwrap().group, g1.id);
        assert_eq!(
            p.delete_group(&g2.id).unwrap_err().code,
            error::PROFILE_GROUP_NOT_FOUND.0
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
