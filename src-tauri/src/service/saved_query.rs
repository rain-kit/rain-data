//! 保存的查询：按连接和数据库保存命名的 SQL（搜索引擎是控制台的请求），放在数据目录的 queries.json，对象树的“查询”分类里列出。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{self, ApiResult};
use crate::util::{new_id, write_file_atomic};

/// 名称最多的字符数。
const MAX_NAME_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    /// 新建时为空，保存时生成。
    #[serde(default)]
    pub id: String,
    pub conn_id: String,
    /// 没有数据库一层的连接（SQLite）是 main。
    pub database: String,
    pub name: String,
    pub sql: String,
    /// 搜索引擎控制台的查询模式（rest、sql、esql、ppl），关系型数据库为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    /// 最后保存的时间（毫秒时间戳）。
    #[serde(default)]
    pub updated_at: i64,
}

/// 列表里的一项，不带 SQL。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQueryInfo {
    pub id: String,
    pub conn_id: String,
    pub database: String,
    pub name: String,
    pub updated_at: i64,
}

impl From<&SavedQuery> for SavedQueryInfo {
    fn from(q: &SavedQuery) -> Self {
        SavedQueryInfo {
            id: q.id.clone(),
            conn_id: q.conn_id.clone(),
            database: q.database.clone(),
            name: q.name.clone(),
            updated_at: q.updated_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct QueryFile {
    #[serde(default)]
    queries: Vec<SavedQuery>,
}

pub struct SavedQueries {
    path: PathBuf,
    /// 第一次使用时从文件读入。
    list: Mutex<Option<Vec<SavedQuery>>>,
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl SavedQueries {
    pub fn new(path: PathBuf) -> Self {
        SavedQueries {
            path,
            list: Mutex::new(None),
        }
    }

    /// 文件读不出来时返回错误，不能当作空列表：下一次保存会覆盖掉原来的查询。
    fn load(&self) -> ApiResult<Vec<SavedQuery>> {
        let data = match std::fs::read(&self.path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                warn!(error = %e, "读取保存的查询失败");
                return Err(error::SAVED_QUERY_IO.cause(e));
            }
        };
        serde_json::from_slice::<QueryFile>(&data)
            .map(|f| f.queries)
            .map_err(|e| {
                warn!(error = %e, "queries.json 格式错误");
                error::SAVED_QUERY_IO.cause(e)
            })
    }

    /// 读出列表交给 `f`，`f` 返回 true 时写回文件。整个过程持有锁。
    fn with<T>(
        &self,
        f: impl FnOnce(&mut Vec<SavedQuery>) -> ApiResult<(T, bool)>,
    ) -> ApiResult<T> {
        let mut g = self.list.lock().unwrap();
        let list = match &mut *g {
            Some(list) => list,
            None => g.insert(self.load()?),
        };
        let mut next = list.clone();
        let (out, changed) = f(&mut next)?;
        if changed {
            let data = serde_json::to_vec_pretty(&QueryFile {
                queries: next.clone(),
            })
            .map_err(|e| error::SAVED_QUERY_IO.cause(e))?;
            write_file_atomic(&self.path, &data).map_err(|e| error::SAVED_QUERY_IO.cause(e))?;
            *list = next;
        }
        Ok(out)
    }

    /// 一个连接的全部查询，按数据库和名称排序；conn_id 为空时返回全部连接的。
    pub fn list(&self, conn_id: &str) -> ApiResult<Vec<SavedQueryInfo>> {
        self.with(|list| {
            let mut out: Vec<SavedQueryInfo> = list
                .iter()
                .filter(|q| conn_id.is_empty() || q.conn_id == conn_id)
                .map(SavedQueryInfo::from)
                .collect();
            out.sort_by_key(|q| (q.conn_id.clone(), q.database.clone(), q.name.to_lowercase()));
            Ok((out, false))
        })
    }

    pub fn get(&self, id: &str) -> ApiResult<SavedQuery> {
        self.with(|list| {
            let q = list
                .iter()
                .find(|q| q.id == id)
                .ok_or(error::SAVED_QUERY_NOT_FOUND)?;
            Ok((q.clone(), false))
        })
    }

    /// 保存查询，ID 为空时在 conn_id、database 下新建；已有的查询只改名称和 SQL，位置不变。
    /// 同一个数据库下的名称不区分大小写，不能重复。
    pub fn save(&self, mut q: SavedQuery) -> ApiResult<SavedQueryInfo> {
        q.name = q.name.trim().to_string();
        if q.name.is_empty() {
            return Err(error::OBJECT_NAME_EMPTY.err());
        }
        if q.name.chars().count() > MAX_NAME_CHARS
            || q.conn_id.is_empty()
            || (q.id.is_empty() && q.database.is_empty())
        {
            return Err(error::PARAM_INVALID.err());
        }
        q.updated_at = chrono::Utc::now().timestamp_millis();
        self.with(|list| {
            if !q.id.is_empty() {
                let old = list
                    .iter()
                    .find(|x| x.id == q.id)
                    .ok_or(error::SAVED_QUERY_NOT_FOUND)?;
                q.conn_id = old.conn_id.clone();
                q.database = old.database.clone();
            }
            if list.iter().any(|x| {
                x.id != q.id
                    && x.conn_id == q.conn_id
                    && x.database == q.database
                    && same_name(&x.name, &q.name)
            }) {
                return Err(error::SAVED_QUERY_EXISTS.err());
            }
            if q.id.is_empty() {
                q.id = new_id();
                list.push(q.clone());
            } else if let Some(x) = list.iter_mut().find(|x| x.id == q.id) {
                *x = q.clone();
            }
            Ok((SavedQueryInfo::from(&q), true))
        })
    }

    pub fn rename(&self, id: &str, name: &str) -> ApiResult<SavedQueryInfo> {
        let mut q = self.get(id)?;
        q.name = name.to_string();
        self.save(q)
    }

    pub fn delete(&self, id: &str) -> ApiResult<()> {
        self.with(|list| {
            let before = list.len();
            list.retain(|q| q.id != id);
            if list.len() == before {
                return Err(error::SAVED_QUERY_NOT_FOUND.err());
            }
            Ok(((), true))
        })
    }

    /// 删除连接时一起删除它的查询。
    pub fn remove_conn(&self, conn_id: &str) -> ApiResult<()> {
        self.with(|list| {
            let before = list.len();
            list.retain(|q| q.conn_id != conn_id);
            Ok(((), list.len() != before))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(conn: &str, database: &str, name: &str, sql: &str) -> SavedQuery {
        SavedQuery {
            id: String::new(),
            conn_id: conn.into(),
            database: database.into(),
            name: name.into(),
            sql: sql.into(),
            mode: String::new(),
            updated_at: 0,
        }
    }

    #[test]
    fn broken_file_is_not_overwritten() {
        let path = std::env::temp_dir().join(format!("rdata-queries-{}.json", new_id()));
        std::fs::write(&path, "{ broken").unwrap();
        let s = SavedQueries::new(path.clone());
        assert_eq!(
            s.list("").unwrap_err().code,
            error::SAVED_QUERY_IO.err().code
        );
        let q = SavedQuery {
            id: String::new(),
            conn_id: "c".into(),
            database: "main".into(),
            name: "q".into(),
            sql: "SELECT 1".into(),
            mode: String::new(),
            updated_at: 0,
        };
        assert!(s.save(q).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn save_list_rename_delete_and_reload() {
        let dir = std::env::temp_dir().join(format!("rdata-queries-{}", new_id()));
        let path = dir.join("queries.json");
        let s = SavedQueries::new(path.clone());
        assert!(s.list("a").unwrap().is_empty());

        let q1 = s.save(query("a", "shop", " orders ", "select 1")).unwrap();
        assert_eq!(q1.name, "orders");
        assert!(!q1.id.is_empty());
        s.save(query("a", "shop", "Archive", "select 2")).unwrap();
        s.save(query("a", "crm", "orders", "select 3")).unwrap();
        s.save(query("b", "shop", "orders", "select 4")).unwrap();
        let err = s.save(query("a", "shop", "ORDERS", "x")).unwrap_err();
        assert_eq!(err.code, error::SAVED_QUERY_EXISTS.0);
        assert_eq!(
            s.save(query("a", "shop", "  ", "x")).unwrap_err().code,
            error::OBJECT_NAME_EMPTY.0
        );
        assert_eq!(
            s.save(query("a", "", "q", "x")).unwrap_err().code,
            error::PARAM_INVALID.0
        );

        let names: Vec<_> = s
            .list("a")
            .unwrap()
            .into_iter()
            .map(|q| format!("{}/{}", q.database, q.name))
            .collect();
        assert_eq!(names, ["crm/orders", "shop/Archive", "shop/orders"]);
        assert_eq!(s.list("").unwrap().len(), 4);

        // 修改时位置不变，改成自己原来的名称不算重复。
        let mut edit = s.get(&q1.id).unwrap();
        edit.database = "crm".into();
        edit.name = "Orders".into();
        edit.sql = "select 10".into();
        let saved = s.save(edit).unwrap();
        assert_eq!(saved.database, "shop");
        assert_eq!(s.get(&q1.id).unwrap().sql, "select 10");
        assert_eq!(
            s.rename(&q1.id, "archive").unwrap_err().code,
            error::SAVED_QUERY_EXISTS.0
        );
        assert_eq!(s.rename(&q1.id, "recent").unwrap().name, "recent");

        let mut es = query("es", "main", "health", "GET /_cluster/health");
        es.mode = "rest".into();
        let es = s.save(es).unwrap();

        let again = SavedQueries::new(path.clone());
        assert_eq!(again.get(&q1.id).unwrap().name, "recent");
        assert_eq!(again.get(&q1.id).unwrap().mode, "");
        assert_eq!(again.get(&es.id).unwrap().mode, "rest");
        again.delete(&es.id).unwrap();
        again.delete(&q1.id).unwrap();
        assert_eq!(
            again.delete(&q1.id).unwrap_err().code,
            error::SAVED_QUERY_NOT_FOUND.0
        );
        assert_eq!(
            again.get("zzz").unwrap_err().code,
            error::SAVED_QUERY_NOT_FOUND.0
        );
        again.remove_conn("a").unwrap();
        assert!(again.list("a").unwrap().is_empty());
        assert_eq!(SavedQueries::new(path).list("").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
