//! 批量执行大量写入语句（查询标签执行前由用户选择）：只回报进度和出错的语句，结果集丢弃。
//! 相邻的增删改语句可以合并成一次请求发送，减少网络往返；可以在一个事务里执行，全部执行完再提交。
//!
//! 合并发送时出错的语句：依次执行的数据库（MySQL）按已经回报的结果数确定，前面的已经生效；
//! 整批不生效的数据库（PostgreSQL）先按出错位置、再按结果数确定，然后重新执行这一批里它前面的语句。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde::Deserialize;

use super::{ChannelSink, QueryEvent};
use crate::core::db::{Batch, Cell, Collect, Column, ResultSink, Session};
use crate::core::sql::classify::{self, Tx};
use crate::core::sql::split::Stmt;
use crate::core::sql::{char_to_utf16, dml};
use crate::error::{self, ApiError};
use crate::service::pool::{Tab, TabState};
use crate::service::sqlfile::MAX_LOG;
use crate::service::task::Throttle;

/// 一次请求最多合并的语句数。
const BATCH_STMTS: usize = 500;
/// 一次请求最多合并的字节数，低于 MySQL 较早版本默认的 max_allowed_packet（1 MB）。
const BATCH_BYTES: usize = 512 * 1024;
const SAVEPOINT: &str = "rain_data_bulk";
/// 合并发送时语句之间的分隔：先换行，语句末尾的单行注释不会吞掉分号。
const SEP: &str = "\n;\n";

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkOpts {
    /// 出错后继续执行后面的语句。
    #[serde(default)]
    pub continue_on_error: bool,
    /// 相邻的增删改语句合并成一次请求发送，数据库不支持时逐条执行。
    #[serde(default)]
    pub batch: bool,
    /// 关掉自动提交：没有事务时先开始事务，全部执行完再提交，中途停下时回滚。
    /// 手动提交模式下本来就在事务里，执行完不提交，由用户提交或回滚。
    #[serde(default)]
    pub no_autocommit: bool,
}

pub(super) struct Ctx<'a> {
    pub tab: &'a Tab,
    pub sql: &'a str,
    pub stmts: &'a [Stmt],
    /// sql 在编辑器里的起始 UTF-16 偏移。
    pub base: usize,
    pub manual: bool,
    pub opts: BulkOpts,
    pub sink: &'a ChannelSink,
    pub stop: &'a AtomicBool,
}

pub(super) struct Outcome {
    /// 结束时会话上还有没结束的事务。
    pub tx: bool,
    /// 有语句出错，或者没有执行完。
    pub failed: bool,
}

/// 统计结果数和影响的行数，丢弃结果集。read_all 为 false 时读到第一批行就停下；
/// 一次发送多条语句时要读完，否则拿不到后面语句的结果和错误。
struct Counter {
    results: usize,
    affected: u64,
    read_all: bool,
}

#[async_trait]
impl ResultSink for Counter {
    fn wants_column_types(&self) -> bool {
        false
    }
    async fn columns(&mut self, _columns: Vec<Column>) {}
    async fn rows(&mut self, _rows: Vec<Vec<Cell>>) -> bool {
        self.read_all
    }
    async fn done(&mut self, affected: Option<u64>) {
        self.results += 1;
        self.affected += affected.unwrap_or(0);
    }
}

/// 执行一次请求（一条语句或合并的一批）的结果。
enum Step {
    Ok,
    /// 第 n 条出错，这一批里它前面的已经生效。
    Failed(usize),
    /// 第 n 条出错，整批都没有生效，它前面的要重新执行。前面的语句也可能出错，
    /// 这条的错误等重新执行到它时再报，出错的语句才按顺序列出。
    Undone(usize, ApiError),
    /// 不能再继续（连接断开、被取消、事务已经不能用），参数是已经处理到的位置。
    Halt(usize),
}

struct Runner<'a> {
    c: Ctx<'a>,
    batch: Batch,
    aborts_tx: bool,
    tx: bool,
    /// 当前事务里已经建好了保存点。每次请求末尾重新建一次，请求出错（包括整串都没有执行的语法错误）时
    /// 上一次建的还在，可以撤销到那里。
    savepoint: bool,
    errors: usize,
    affected: u64,
    /// 语句改变了事务状态（隐式提交、脚本自己开始事务），当前的事务不再属于批量执行。
    disowned: bool,
}

impl<'a> Runner<'a> {
    fn stopped(&self) -> bool {
        self.c.stop.load(Ordering::Relaxed)
    }

    fn text(&self, i: usize) -> &'a str {
        self.c.stmts[i].text(self.c.sql)
    }

    /// 事务开始或结束，原来的保存点随之失效。
    fn set_tx(&mut self, tx: bool) {
        self.tx = tx;
        self.savepoint = false;
    }

    async fn session<'s>(
        &mut self,
        st: &'s mut TabState,
    ) -> Result<&'s mut Box<dyn Session>, ApiError> {
        st.tx = self.tx;
        if !self.tx {
            return st.session(self.c.tab).await;
        }
        st.transaction_session().inspect_err(|_| self.set_tx(false))
    }

    /// 执行开始事务、建保存点这类语句，出错时不带位置。
    async fn control(&mut self, st: &mut TabState, sql: &str) -> Result<(), ApiError> {
        let r = match self.session(st).await {
            Ok(s) => s.execute(sql, &mut Collect::with_limit(1)).await,
            Err(e) => return Err(e),
        };
        r.map_err(|e| {
            if e.connection_lost {
                st.discard();
                self.set_tx(false);
            }
            let mut error = ApiError::from(e);
            error.position = None;
            error
        })
    }

    /// 记下出错的语句，超过 MAX_LOG 条后只计数。
    fn record(&mut self, index: usize, error: ApiError) {
        self.errors += 1;
        if self.errors <= MAX_LOG {
            let s = &self.c.stmts[index];
            self.c.sink.send(QueryEvent::StmtError {
                index,
                start: self.c.base + s.start16,
                end: self.c.base + s.end16,
                error,
            });
        }
    }

    /// 从第 i 条开始、到 cap 为止（不含）可以合并发送的语句的结尾。
    fn batch_end(&self, i: usize, cap: usize) -> usize {
        let kind = self.c.tab.kind;
        if self.batch == Batch::None || !classify::is_dml(self.text(i), kind) {
            return i + 1;
        }
        let mut bytes = self.text(i).len();
        let mut j = i + 1;
        while j < cap && j - i < BATCH_STMTS {
            let t = self.text(j);
            if bytes + t.len() > BATCH_BYTES || !classify::is_dml(t, kind) {
                break;
            }
            bytes += t.len();
            j += 1;
        }
        j
    }

    /// 执行第 i 到 j 条（不含 j）。wrap 为用保存点隔开：出错时只撤销这一批，事务还能继续用。
    async fn exec(&mut self, st: &mut TabState, i: usize, j: usize, wrap: bool) -> Step {
        if wrap && !self.savepoint {
            if let Err(error) = self.control(st, &format!("SAVEPOINT {SAVEPOINT}")).await {
                self.record(i, error);
                return Step::Halt(i + 1);
            }
            self.savepoint = true;
        }
        let multi = j - i > 1;
        // 每条语句在发送内容里的起始位置（按字符计），按出错位置找语句用。
        let mut starts = vec![0];
        let joined = (multi || wrap).then(|| {
            starts.clear();
            let mut s = String::new();
            let mut chars = 0;
            for k in i..j {
                if k > i {
                    s.push_str(SEP);
                    chars += SEP.len();
                }
                let t = self.text(k);
                starts.push(chars);
                s.push_str(t);
                chars += t.chars().count();
            }
            if wrap {
                s.push_str(&format!(
                    "{SEP}RELEASE SAVEPOINT {SAVEPOINT}{SEP}SAVEPOINT {SAVEPOINT}"
                ));
            }
            s
        });
        let body = joined.as_deref().unwrap_or(self.text(i));
        let mut counter = Counter {
            results: 0,
            affected: 0,
            read_all: joined.is_some(),
        };
        let session = match self.session(st).await {
            Ok(s) => s,
            Err(error) => {
                self.record(i, error);
                return Step::Halt(i + 1);
            }
        };
        let r = session.execute(body, &mut counter).await;
        let e = match r {
            Ok(()) => {
                let active = session.in_transaction().unwrap_or(self.tx);
                self.affected += counter.affected;
                if active != self.tx {
                    self.set_tx(active);
                    self.disowned = true;
                }
                return Step::Ok;
            }
            Err(e) => e,
        };
        let ended = self.tx && session.in_transaction() == Some(false);
        // MySQL 的 DDL 先隐式提交再执行，出错时前面的修改已经提交，不是回滚。
        let committed =
            ended && !multi && classify::tx_effect(self.text(i), self.c.tab.kind) == Some(Tx::End);
        if committed {
            self.set_tx(false);
            self.disowned = true;
        }
        // SQLite 的 INSERT OR ROLLBACK、MySQL 的死锁等可能已撤销整个事务，不能继续自动提交后面的语句。
        let auto_rollback = ended && !committed;
        if e.connection_lost || auto_rollback {
            if e.connection_lost {
                st.discard();
            }
            self.set_tx(false);
        }
        if self.stopped() {
            return Step::Halt(i);
        }
        let by_count = || i + counter.results;
        let at = if !multi {
            i
        } else if self.batch == Batch::Atomic {
            e.position
                .and_then(|p| starts.iter().rposition(|&s| s <= p))
                .map_or_else(by_count, |k| i + k)
        } else {
            by_count()
        }
        .min(j - 1);
        let lost = e.connection_lost;
        let text = self.text(at);
        let position = e
            .position
            .and_then(|p| p.checked_sub(starts[at - i]))
            .filter(|&p| p <= text.chars().count())
            .map(|p| self.c.base + self.c.stmts[at].start16 + char_to_utf16(text, p));
        let mut error = ApiError::from(e);
        error.position = position;
        if lost || auto_rollback {
            self.record(at, error);
            return Step::Halt(at + 1);
        }
        if multi && self.batch == Batch::Sequential {
            self.record(at, error);
            self.affected += counter.affected;
            return Step::Failed(at);
        }
        if !self.aborts_tx {
            self.record(at, error);
            return Step::Failed(at);
        }
        if self.tx && !wrap {
            self.record(at, error);
            return Step::Halt(at + 1);
        }
        if wrap {
            // 撤销到保存点后保存点还在，下一次请求接着用。
            let undo = format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}");
            if let Err(undo_error) = self.control(st, &undo).await {
                self.record(at, error);
                self.record(at, undo_error);
                return Step::Halt(at + 1);
            }
        }
        if multi {
            Step::Undone(at, error)
        } else {
            self.record(at, error);
            Step::Failed(at)
        }
    }
}

pub(super) async fn run(c: Ctx<'_>, st: &mut TabState, tx: bool) -> Outcome {
    let caps = c.tab.kind.caps();
    let total = c.stmts.len();
    let opts = c.opts;
    let want_tx = caps.transactions && (c.manual || opts.no_autocommit);
    let mut r = Runner {
        batch: if opts.batch { caps.batch } else { Batch::None },
        aborts_tx: caps.error_aborts_tx,
        c,
        tx,
        savepoint: false,
        errors: 0,
        affected: 0,
        disowned: false,
    };
    let mut throttle = Throttle::default();
    // 批量执行自己开始的事务，结束时提交或回滚；手动提交模式下留给用户。
    let mut owns_tx = false;
    // 整批撤销后要跳过的语句：先重新执行它前面的，到它时跳过（不继续时停下）。
    let mut undone = BTreeMap::new();
    let mut halted = false;
    let mut i = 0;
    while i < total {
        if r.stopped() {
            halted = true;
            break;
        }
        if let Some(error) = undone.remove(&i) {
            r.record(i, error);
            i += 1;
            if !opts.continue_on_error {
                halted = true;
                break;
            }
            continue;
        }
        let text = r.text(i);
        let kind = r.c.tab.kind;
        if r.c.tab.read_only() && !classify::is_read_only(text, kind) {
            let mut error = error::READ_ONLY.err();
            error.position = Some(r.c.base + r.c.stmts[i].start16);
            r.record(i, error);
            i += 1;
            halted = true;
            break;
        }
        let effect = classify::tx_effect(text, kind);
        if want_tx && !r.tx && effect.is_none() {
            if let Err(error) = r.control(st, dml::begin(kind)).await {
                r.record(i, error);
                i += 1;
                halted = true;
                break;
            }
            r.set_tx(true);
            owns_tx = !r.c.manual;
        }
        let cap = undone.range(i..).next().map_or(total, |(&k, _)| k);
        let j = r.batch_end(i, cap);
        // 不继续时也要隔开：整批被撤销后要重新执行出错位置前面的语句，才知道第一条出错的是哪条。
        let wrap = r.aborts_tx && r.tx && effect.is_none();
        let step = r.exec(st, i, j, wrap).await;
        if std::mem::take(&mut r.disowned) {
            owns_tx = false;
        }
        match step {
            Step::Ok => {
                if let Some(effect) = effect {
                    // 脚本显式开启的新事务不属于批量执行。
                    owns_tx = false;
                    r.set_tx(effect == Tx::Begin);
                }
                i = j;
            }
            Step::Failed(at) => {
                i = at + 1;
                if !opts.continue_on_error {
                    halted = true;
                    break;
                }
            }
            Step::Undone(at, error) => {
                undone.insert(at, error);
            }
            Step::Halt(at) => {
                i = at;
                halted = true;
                break;
            }
        }
        if throttle.ready() {
            r.c.sink.send(QueryEvent::Progress {
                done: i,
                total,
                errors: r.errors,
            });
        }
    }
    halted |= r.stopped();
    let (mut committed, mut rolled_back) = (false, false);
    if owns_tx {
        if r.tx {
            let commit = !halted;
            st.tx = true;
            match st.end_tx(r.c.tab.kind, commit).await {
                Ok(()) => {
                    r.set_tx(false);
                    committed = commit;
                    rolled_back = !commit;
                }
                Err(error) => {
                    halted = true;
                    r.set_tx(st.tx);
                    // 连接断开时不知道有没有提交成功。
                    rolled_back = st.connected() && !st.tx;
                    r.c.sink.send(QueryEvent::Error { error });
                }
            }
        } else if halted {
            // 连接断开或数据库已自动回滚整个事务。
            rolled_back = true;
        }
    } else if r.tx && r.savepoint {
        // 手动提交模式下事务留给用户，去掉批量执行建的保存点。
        let _ = r
            .control(st, &format!("RELEASE SAVEPOINT {SAVEPOINT}"))
            .await;
    }
    r.c.sink.send(QueryEvent::Summary {
        statements: i.min(total),
        errors: r.errors,
        affected: r.affected,
        committed,
        rolled_back,
    });
    Outcome {
        tx: r.tx,
        failed: halted || r.errors > 0,
    }
}
