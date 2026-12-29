//! 后台任务：运行 SQL 文件、转储、导入这类长时间操作。ID 由前端生成，任务开始前就能用它取消。
//! 进度经各自命令的 Channel 推送，结果作为命令的返回值。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use tracing::warn;

use crate::core::db::Canceller;
use crate::error::{self, ApiResult};

/// 进度最多这么久推送一次。
pub const PROGRESS_EVERY: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct TaskCtl {
    stop: AtomicBool,
    cancellers: Mutex<Vec<Arc<dyn Canceller>>>,
}

/// 释放时不再用这个会话取消，见 [`TaskCtl::add_canceller`]。
pub struct CancelGuard<'a> {
    ctl: &'a TaskCtl,
    canceller: Arc<dyn Canceller>,
}

impl Drop for CancelGuard<'_> {
    fn drop(&mut self) {
        let mut list = self.ctl.cancellers.lock().unwrap();
        list.retain(|c| !Arc::ptr_eq(c, &self.canceller));
    }
}

impl TaskCtl {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// 取消时用它中断正在执行的语句。
    pub fn set_canceller(&self, c: Arc<dyn Canceller>) {
        *self.cancellers.lock().unwrap() = vec![c];
    }

    /// 同时用几个会话时各加一个，取消时都中断。
    #[must_use]
    pub fn add_canceller(&self, c: Arc<dyn Canceller>) -> CancelGuard<'_> {
        self.cancellers.lock().unwrap().push(c.clone());
        CancelGuard {
            ctl: self,
            canceller: c,
        }
    }
}

#[derive(Default)]
pub struct Tasks {
    map: Mutex<HashMap<String, Arc<TaskCtl>>>,
}

/// 正在运行的任务，释放时从列表中移除。
pub struct TaskGuard<'a> {
    tasks: &'a Tasks,
    id: String,
    pub ctl: Arc<TaskCtl>,
}

impl Drop for TaskGuard<'_> {
    fn drop(&mut self) {
        self.tasks.map.lock().unwrap().remove(&self.id);
    }
}

impl Tasks {
    pub fn start(&self, id: &str) -> ApiResult<TaskGuard<'_>> {
        if id.is_empty() {
            return Err(error::PARAM_INVALID.err());
        }
        let ctl = Arc::new(TaskCtl::default());
        let mut map = self.map.lock().unwrap();
        if map.contains_key(id) {
            return Err(error::SESSION_BUSY.err());
        }
        map.insert(id.to_string(), ctl.clone());
        Ok(TaskGuard {
            tasks: self,
            id: id.to_string(),
            ctl,
        })
    }

    /// 让任务停下：不再读取后面的内容，并中断正在执行的语句。任务不存在时什么也不做。
    pub async fn cancel(&self, id: &str) {
        let Some(ctl) = self.map.lock().unwrap().get(id).cloned() else {
            return;
        };
        ctl.stop.store(true, Ordering::Relaxed);
        let list = ctl.cancellers.lock().unwrap().clone();
        for r in join_all(list.iter().map(|c| c.cancel())).await {
            if let Err(e) = r {
                warn!(err = %e, "取消任务失败");
            }
        }
    }
}

/// 控制进度推送的频率。
pub struct Throttle(Instant);

impl Default for Throttle {
    fn default() -> Self {
        Throttle(Instant::now())
    }
}

impl Throttle {
    /// 距上次推送已经超过 PROGRESS_EVERY 时返回 true。
    pub fn ready(&mut self) -> bool {
        if self.0.elapsed() >= PROGRESS_EVERY {
            self.0 = Instant::now();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn start_cancel_finish() {
        let tasks = Tasks::default();
        let g = tasks.start("a").unwrap();
        assert_eq!(tasks.start("a").err().unwrap().code, error::SESSION_BUSY.0);
        tasks.cancel("a").await;
        assert!(g.ctl.stopped());
        drop(g);
        assert!(tasks.start("a").is_ok());
        tasks.cancel("missing").await;
    }
}
