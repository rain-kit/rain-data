//! 转储为 SQL 文件：在单独的临时会话上读取，先写到 .part 临时文件，成功后再改名。

use std::io::BufWriter;
use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tracing::{info, warn};

use super::export::part_path;
use super::pool::DbPool;
use super::task::{TaskCtl, Throttle};
use crate::core::db::ObjRef;
use crate::core::dump::{self, Content, DumpError, DumpProgress, DumpSpec, Monitor};
use crate::error::{self, ApiError, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpReq {
    pub conn_id: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub path: String,
    /// 为空时转储数据库（或模式）下的全部对象。
    #[serde(default)]
    pub objects: Vec<ObjRef>,
    #[serde(default)]
    pub content: Content,
    #[serde(default)]
    pub drop: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpResult {
    pub objects: usize,
    pub rows: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

struct Mon<'a> {
    ctl: &'a TaskCtl,
    channel: Channel<DumpProgress>,
    throttle: Throttle,
}

impl Monitor for Mon<'_> {
    fn stopped(&self) -> bool {
        self.ctl.stopped()
    }

    fn progress(&mut self, p: &DumpProgress) {
        if self.throttle.ready() {
            let _ = self.channel.send(p.clone());
        }
    }
}

fn convert(e: DumpError) -> ApiError {
    match e {
        DumpError::Db(e) => e.into(),
        DumpError::Io(e) => error::FILE_IO.cause(e),
        DumpError::Cancelled => error::SERVICE_ERROR.err(),
    }
}

pub async fn run(
    pool: &DbPool,
    ctl: &TaskCtl,
    req: &DumpReq,
    channel: Channel<DumpProgress>,
) -> ApiResult<DumpResult> {
    let kind = pool.conn(&req.conn_id)?.kind;
    let started = Instant::now();
    let path = PathBuf::from(&req.path);
    let part = part_path(&path);
    let mut session = pool.temp_session(&req.conn_id, &req.database).await?;
    ctl.set_canceller(session.canceller());
    let file = match std::fs::File::create(&part) {
        Ok(f) => f,
        Err(e) => {
            session.close().await;
            return Err(error::FILE_IO.cause(e));
        }
    };
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let spec = DumpSpec {
        kind,
        database: &req.database,
        schema: &req.schema,
        objects: &req.objects,
        content: req.content,
        drop: req.drop,
    };
    let mut mon = Mon {
        ctl,
        channel,
        throttle: Throttle::default(),
    };
    let r = dump::dump(&mut *session, &spec, &mut out, &mut mon).await;
    session.close().await;
    drop(out);
    let cancelled = ctl.stopped();
    let r = match r {
        Ok(p) if !cancelled => std::fs::rename(&part, &path)
            .map(|_| p)
            .map_err(|e| error::FILE_IO.cause(e)),
        Ok(p) => Ok(p),
        // 取消时驱动可能返回“语句被中断”的错误。
        Err(_) if cancelled => Ok(DumpProgress::default()),
        Err(e) => Err(convert(e)),
    };
    if (r.is_err() || cancelled)
        && let Err(e) = std::fs::remove_file(&part)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!(error = %e, "删除临时文件失败");
    }
    let p = r?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        objects = p.done,
        rows = p.rows,
        elapsed_ms,
        cancelled,
        "转储结束"
    );
    Ok(DumpResult {
        objects: p.done,
        rows: p.rows,
        elapsed_ms,
        cancelled,
    })
}
