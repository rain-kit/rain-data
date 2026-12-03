use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::Connection;
use crate::util::write_file_atomic;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("连接不存在")]
    NotFound,
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("connections.json 格式错误: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Serialize, Deserialize)]
struct ConnFile {
    #[serde(default = "file_version")]
    version: u32,
    #[serde(default)]
    connections: Vec<Connection>,
}

fn file_version() -> u32 {
    1
}

/// 把连接列表保存在数据目录下的 connections.json，列表顺序即界面上的排序；密码不写进这个文件。
pub struct ConnStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ConnStore {
    pub fn new(path: PathBuf) -> Self {
        ConnStore {
            path,
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> Result<Vec<Connection>, StoreError> {
        let data = match std::fs::read(&self.path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        if data.iter().all(u8::is_ascii_whitespace) {
            return Ok(Vec::new());
        }
        let mut f: ConnFile = serde_json::from_slice(&data)?;
        for c in &mut f.connections {
            c.upgrade();
            c.normalize();
        }
        Ok(f.connections)
    }

    fn save(&self, list: &[Connection]) -> Result<(), StoreError> {
        let connections = list
            .iter()
            .cloned()
            .map(|mut c| {
                c.clear_secrets();
                c
            })
            .collect();
        let data = serde_json::to_vec_pretty(&ConnFile {
            version: file_version(),
            connections,
        })?;
        write_file_atomic(&self.path, &data)?;
        Ok(())
    }

    /// 全部连接（不含密码），按保存顺序。
    pub fn list(&self) -> Result<Vec<Connection>, StoreError> {
        let _g = self.lock.lock().unwrap();
        self.load()
    }

    pub fn get(&self, id: &str) -> Result<Connection, StoreError> {
        self.list()?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or(StoreError::NotFound)
    }

    /// 读出列表交给 `f` 修改，`f` 成功后写回。整个过程持有锁。
    pub fn modify<T, E: From<StoreError>>(
        &self,
        f: impl FnOnce(&mut Vec<Connection>) -> Result<T, E>,
    ) -> Result<T, E> {
        let _g = self.lock.lock().unwrap();
        let mut list = self.load()?;
        let out = f(&mut list)?;
        self.save(&list)?;
        Ok(out)
    }

    /// 按给定 ID 顺序重排，未列出的连接保持原相对顺序排在最后。
    pub fn reorder(&self, ids: &[String]) -> Result<(), StoreError> {
        self.modify(|list| {
            sort_by_ids(list, ids);
            Ok::<_, StoreError>(())
        })
    }

    /// 把连接移到另一个分组（空字符串表示未分组），同时按给定 ID 顺序重排。
    pub fn move_to_group(&self, id: &str, group: &str, ids: &[String]) -> Result<(), StoreError> {
        self.modify(|list| {
            let c = list
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or(StoreError::NotFound)?;
            c.group = group.trim().to_string();
            sort_by_ids(list, ids);
            Ok::<_, StoreError>(())
        })
    }
}

fn sort_by_ids(list: &mut [Connection], ids: &[String]) {
    let rank: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    list.sort_by_key(|c| rank.get(c.id.as_str()).copied().unwrap_or(usize::MAX));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::mysql;

    fn temp_store() -> (ConnStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rdata-store-{}", crate::util::new_id()));
        (ConnStore::new(dir.join("connections.json")), dir)
    }

    fn add(store: &ConnStore, c: Connection) {
        store
            .modify(|list| {
                list.push(c);
                Ok::<_, StoreError>(())
            })
            .unwrap();
    }

    #[test]
    fn crud_and_reorder() {
        let (store, dir) = temp_store();
        assert!(store.list().unwrap().is_empty());

        add(&store, mysql("a", ""));
        add(&store, mysql("b", "g"));
        add(&store, mysql("c", "g"));
        let raw = std::fs::read_to_string(dir.join("connections.json")).unwrap();
        assert!(!raw.contains("\"pw\""), "密码不能写入 connections.json");
        assert!(raw.contains("\"kind\": \"mysql\""));

        store.reorder(&["c".into(), "a".into()]).unwrap();
        let ids: Vec<_> = store.list().unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["c", "a", "b"]);

        store.move_to_group("a", " h ", &["a".into()]).unwrap();
        assert_eq!(store.get("a").unwrap().group, "h");
        assert!(matches!(store.get("zzz"), Err(StoreError::NotFound)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn modify_error_leaves_file_unchanged() {
        let (store, dir) = temp_store();
        add(&store, mysql("a", ""));
        let r: Result<(), StoreError> = store.modify(|list| {
            list.clear();
            Err(StoreError::NotFound)
        });
        assert!(r.is_err());
        assert_eq!(store.list().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_file_is_reported() {
        let (store, dir) = temp_store();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("connections.json"), "{ not json").unwrap();
        assert!(matches!(store.list(), Err(StoreError::Json(_))));
        let _ = std::fs::remove_dir_all(dir);
    }
}
