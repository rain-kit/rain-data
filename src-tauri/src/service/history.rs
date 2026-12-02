//! 查询历史：每次执行追加一行到 history.jsonl，最多保留 MAX_ENTRIES 条。

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::util::write_file_atomic;

const MAX_ENTRIES: usize = 2000;
/// 太长的 SQL（例如粘贴的整个脚本）不记录。
const MAX_SQL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub at: DateTime<Local>,
    pub conn_id: String,
    pub database: String,
    pub sql: String,
    pub elapsed_ms: u64,
    /// 全部语句执行成功。
    pub ok: bool,
}

pub struct History {
    path: PathBuf,
    /// 第一次使用时从文件读入，最新的在最后。
    entries: Mutex<Option<VecDeque<HistoryEntry>>>,
}

impl History {
    pub fn new(path: PathBuf) -> Self {
        History {
            path,
            entries: Mutex::new(None),
        }
    }

    fn load(&self) -> VecDeque<HistoryEntry> {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        let mut entries: VecDeque<HistoryEntry> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        if entries.len() > MAX_ENTRIES {
            entries.drain(..entries.len() - MAX_ENTRIES);
            self.rewrite(&entries);
        }
        entries
    }

    fn rewrite(&self, entries: &VecDeque<HistoryEntry>) {
        let mut out = String::new();
        for e in entries {
            if let Ok(line) = serde_json::to_string(e) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        if let Err(e) = write_file_atomic(&self.path, out.as_bytes()) {
            warn!(error = %e, "写入查询历史失败");
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut VecDeque<HistoryEntry>) -> T) -> T {
        let mut g = self.entries.lock().unwrap();
        let entries = g.get_or_insert_with(|| self.load());
        f(entries)
    }

    pub fn add(&self, entry: HistoryEntry) {
        if entry.sql.trim().is_empty() || entry.sql.len() > MAX_SQL_BYTES {
            return;
        }
        self.with(|entries| {
            let line = match serde_json::to_string(&entry) {
                Ok(l) => l,
                Err(_) => return,
            };
            entries.push_back(entry);
            // 超出一半再整体重写，平时只追加。
            if entries.len() > MAX_ENTRIES * 3 / 2 {
                entries.drain(..entries.len() - MAX_ENTRIES);
                self.rewrite(entries);
                return;
            }
            let r = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .and_then(|mut f| writeln!(f, "{line}"));
            if let Err(e) = r {
                warn!(error = %e, "写入查询历史失败");
            }
        });
    }

    /// 最新的在前。conn_id 为空时返回全部连接的历史；query 按 SQL 内容过滤（不区分大小写）。
    pub fn list(&self, conn_id: &str, query: &str, limit: usize) -> Vec<HistoryEntry> {
        let q = query.trim().to_lowercase();
        self.with(|entries| {
            entries
                .iter()
                .rev()
                .filter(|e| conn_id.is_empty() || e.conn_id == conn_id)
                .filter(|e| q.is_empty() || e.sql.to_lowercase().contains(&q))
                .take(limit)
                .cloned()
                .collect()
        })
    }

    /// 清除一个连接的历史，conn_id 为空时全部清除。
    pub fn clear(&self, conn_id: &str) {
        self.with(|entries| {
            entries.retain(|e| !conn_id.is_empty() && e.conn_id != conn_id);
            self.rewrite(entries);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(conn: &str, sql: &str) -> HistoryEntry {
        HistoryEntry {
            at: Local::now(),
            conn_id: conn.into(),
            database: "db".into(),
            sql: sql.into(),
            elapsed_ms: 1,
            ok: true,
        }
    }

    #[test]
    fn add_list_clear_and_reload() {
        let dir = std::env::temp_dir().join(format!("rdata-hist-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let h = History::new(path.clone());
        h.add(entry("a", "select 1"));
        h.add(entry("b", "SELECT name FROM users"));
        h.add(entry("a", "  "));
        h.add(entry("a", "update t set x = 1"));
        let all = h.list("", "", 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].sql, "update t set x = 1");
        assert_eq!(h.list("a", "", 10).len(), 2);
        assert_eq!(h.list("", "users", 10)[0].conn_id, "b");

        let again = History::new(path.clone());
        assert_eq!(again.list("", "", 10), all);
        again.clear("a");
        assert_eq!(again.list("", "", 10).len(), 1);
        assert_eq!(History::new(path).list("", "", 10).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
