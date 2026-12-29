//! 会话正在执行的请求，取消时用（Oracle、达梦）：服务器中断不了时放弃等待，断开连接。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::DbError;

/// 要求服务器停止后最多等这么久，超过就放弃等待。中断大量修改时服务器要先撤销，不能太短。
pub const RESPOND: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Running {
    /// 每执行一条语句加一，空闲时为 0，避免取消到下一条语句。
    current: AtomicU64,
    next: AtomicU64,
    /// 要求停止，分批读取时据此不再读下一批。
    pub stop: AtomicBool,
    /// 放弃等待，断开连接。
    pub abandon: Notify,
}

pub struct Guard(Arc<Running>);

impl Running {
    pub fn begin(self: &Arc<Self>) -> Guard {
        self.stop.store(false, Ordering::SeqCst);
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.current.store(n, Ordering::SeqCst);
        Guard(self.clone())
    }

    /// 正在执行的请求，空闲时为 0。
    pub fn current(&self) -> u64 {
        self.current.load(Ordering::SeqCst)
    }

    /// 等请求 n 结束，过了 wait 还没有结束时返回 false。
    pub async fn settled(&self, n: u64, wait: Duration) -> bool {
        let end = Instant::now() + wait;
        while self.current() == n {
            if Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.current.store(0, Ordering::SeqCst);
    }
}

/// 服务器一直没有响应中断，放弃等待时的错误。
pub fn unresponsive() -> DbError {
    DbError::lost("canceled").because(msg!(
        "err.db.cancelTimeout",
        "已停止。服务器没有响应中断，连接已断开；这条语句可能还会在服务器上执行一会儿，没有提交的修改会回滚"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settles() {
        let r = Arc::new(Running::default());
        let short = Duration::from_millis(10);
        assert_eq!(r.current(), 0);
        let g = r.begin();
        let n = r.current();
        assert!(!r.settled(n, short).await);
        drop(g);
        assert!(r.settled(n, short).await);
        // 已经换成下一条语句。
        let _g = r.begin();
        assert_ne!(r.current(), n);
        assert!(r.settled(n, short).await);
    }
}
