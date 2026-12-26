//! 数据传输、结构同步、数据同步的运行记录。每条一个文件，放在数据目录的 runs/<id>.json，只保留最近 100 条。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{self, ApiResult};
use crate::util::{new_id, write_file_atomic};

/// 超过这个长度的日志截断，避免一次运行把记录文件撑得太大。
const MAX_LOG_CHARS: usize = 1_000_000;
const KEEP: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLog {
    #[serde(default)]
    pub id: String,
    /// 开始时间（毫秒时间戳）。
    pub started_at: i64,
    pub elapsed_ms: i64,
    /// transfer、structureSync、dataSync。
    pub kind: String,
    /// 没有从配置运行时为空。
    #[serde(default)]
    pub profile_name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub target: String,
    /// success、failed、stopped。
    pub result: String,
    #[serde(default)]
    pub rows: i64,
    #[serde(default)]
    pub errors: i64,
    #[serde(default)]
    pub log: String,
}

/// 列表不带日志正文。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLogInfo {
    pub id: String,
    pub started_at: i64,
    pub elapsed_ms: i64,
    pub kind: String,
    pub profile_name: String,
    pub source: String,
    pub target: String,
    pub result: String,
    pub rows: i64,
    pub errors: i64,
}

impl From<&RunLog> for RunLogInfo {
    fn from(r: &RunLog) -> Self {
        RunLogInfo {
            id: r.id.clone(),
            started_at: r.started_at,
            elapsed_ms: r.elapsed_ms,
            kind: r.kind.clone(),
            profile_name: r.profile_name.clone(),
            source: r.source.clone(),
            target: r.target.clone(),
            result: r.result.clone(),
            rows: r.rows,
            errors: r.errors,
        }
    }
}

pub struct RunLogs {
    dir: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn known_kind(kind: &str) -> bool {
    matches!(kind, "transfer" | "structureSync" | "dataSync")
}

fn known_result(result: &str) -> bool {
    matches!(result, "success" | "failed" | "stopped")
}

fn truncate_log(log: &str) -> String {
    let count = log.chars().count();
    if count <= MAX_LOG_CHARS {
        return log.to_string();
    }
    let mut out: String = log.chars().take(MAX_LOG_CHARS).collect();
    out.push_str("\n…");
    out
}

impl RunLogs {
    pub fn new(dir: PathBuf) -> Self {
        RunLogs { dir }
    }

    fn path(&self, id: &str) -> ApiResult<PathBuf> {
        if !valid_id(id) {
            return Err(error::PARAM_INVALID.err());
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn read_all(&self) -> Vec<RunLog> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            match std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<RunLog>(&b).map_err(|e| e.to_string()))
            {
                Ok(r) => out.push(r),
                Err(e) => warn!(path = %path.display(), error = %e, "读取运行记录失败"),
            }
        }
        out
    }

    /// 最近的在前，不含日志正文。
    pub fn list(&self) -> ApiResult<Vec<RunLogInfo>> {
        let mut all = self.read_all();
        all.sort_by(|a, b| b.started_at.cmp(&a.started_at).then(b.id.cmp(&a.id)));
        Ok(all.iter().map(RunLogInfo::from).collect())
    }

    pub fn get(&self, id: &str) -> ApiResult<RunLog> {
        let path = self.path(id)?;
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| error::RUN_LOG_IO.cause(e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(error::RUN_LOG_NOT_FOUND.err())
            }
            Err(e) => Err(error::RUN_LOG_IO.cause(e)),
        }
    }

    /// 追加一条记录并删掉超出 100 条的旧记录。ID 由这里生成。
    pub fn add(&self, mut rec: RunLog) -> ApiResult<RunLog> {
        if !known_kind(&rec.kind) || !known_result(&rec.result) {
            return Err(error::PARAM_INVALID.err());
        }
        rec.id = new_id();
        rec.profile_name = rec.profile_name.trim().to_string();
        rec.log = truncate_log(&rec.log);
        let path = self.path(&rec.id)?;
        let data = serde_json::to_vec_pretty(&rec).map_err(|e| error::RUN_LOG_IO.cause(e))?;
        write_file_atomic(&path, &data).map_err(|e| error::RUN_LOG_IO.cause(e))?;
        self.prune()?;
        Ok(rec)
    }

    fn prune(&self) -> ApiResult<()> {
        let mut all = self.read_all();
        if all.len() <= KEEP {
            return Ok(());
        }
        all.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        let extra = all.len() - KEEP;
        for old in all.into_iter().take(extra) {
            let path = self.path(&old.id)?;
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(error::RUN_LOG_IO.cause(e)),
            }
        }
        Ok(())
    }

    pub fn clear(&self) -> ApiResult<()> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(error::RUN_LOG_IO.cause(e)),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json") {
                std::fs::remove_file(&path).map_err(|e| error::RUN_LOG_IO.cause(e))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(started: i64) -> RunLog {
        RunLog {
            id: String::new(),
            started_at: started,
            elapsed_ms: 10,
            kind: "transfer".into(),
            profile_name: " nightly ".into(),
            source: "a".into(),
            target: "b".into(),
            result: "success".into(),
            rows: 3,
            errors: 0,
            log: "ok".into(),
        }
    }

    #[test]
    fn add_list_prune_clear() {
        let dir = std::env::temp_dir().join(format!("rdata-runs-{}", new_id()));
        let logs = RunLogs::new(dir.clone());
        assert!(logs.list().unwrap().is_empty());
        let saved = logs.add(sample(1)).unwrap();
        assert!(valid_id(&saved.id));
        assert_eq!(saved.profile_name, "nightly");
        assert_eq!(logs.get(&saved.id).unwrap().log, "ok");
        assert!(logs.get(&saved.id).unwrap().log.len() < 10);
        let info = &logs.list().unwrap()[0];
        assert_eq!(info.id, saved.id);
        assert_eq!(info.rows, 3);

        for i in 2..=101 {
            logs.add(sample(i)).unwrap();
        }
        let list = logs.list().unwrap();
        assert_eq!(list.len(), KEEP);
        assert_eq!(list[0].started_at, 101);
        assert_eq!(list.last().unwrap().started_at, 2);
        assert_eq!(
            logs.get(&saved.id).unwrap_err().code,
            error::RUN_LOG_NOT_FOUND.0
        );

        assert_eq!(
            logs.add(RunLog {
                kind: "nope".into(),
                ..sample(200)
            })
            .unwrap_err()
            .code,
            error::PARAM_INVALID.0
        );
        assert_eq!(logs.get("../x").unwrap_err().code, error::PARAM_INVALID.0);
        logs.clear().unwrap();
        assert!(logs.list().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
