//! 执行 SQL：按语句拆开依次执行，结果分批经 Channel 推给前端。
//! 前端每处理完一批调用 ack，未确认的批数达到上限时暂停读取，避免结果太多把界面撑爆。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::sync::Semaphore;
use tracing::{info, warn};

mod bulk;

pub use bulk::BulkOpts;

use super::history::{History, HistoryEntry};
use super::pool::Tab;
use crate::core::db::explain::{self, Plan};
use crate::core::db::{Cell, Collect, Column, DbKind, DbResult, Progress, ResultSink, Session};
use crate::core::sql::classify::{self, Tx};
use crate::core::sql::ddl::Scope;
use crate::core::sql::{char_to_utf16, dml, source::repeats_table, split::split, tsql_objects};
use crate::error::{self, ApiError, ApiResult};

/// 前端可以积压的批数。
const IN_FLIGHT: usize = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum QueryEvent {
    /// 开始执行第 index 条语句，start/end 是它在编辑器里的 UTF-16 偏移，total 是这次要执行的语句总数。
    Stmt {
        index: usize,
        total: usize,
        start: usize,
        end: usize,
    },
    /// 一个结果集开始。repeated 表示列来自的表在语句里出现了不止一次（自连接、UNION 等），
    /// 各列不一定来自同一行，不能编辑。
    Columns {
        columns: Vec<Column>,
        repeated: bool,
    },
    Rows {
        rows: Vec<Vec<Cell>>,
    },
    /// 一个结果集或一条不返回行的语句结束。truncated 表示超过最大行数后没有再读取。
    Done {
        affected: Option<u64>,
        rows: usize,
        truncated: bool,
        elapsed_ms: u64,
    },
    /// 正在执行的语句读取了多少（ClickHouse）。
    Read {
        #[serde(flatten)]
        progress: Progress,
    },
    /// 语句执行时数据库输出的文字（Oracle 的 DBMS_OUTPUT、编译错误）。
    Message {
        text: String,
    },
    Error {
        error: ApiError,
    },
    /// 批量执行的进度：已经执行了 done 条（含出错的），共 total 条，其中 errors 条出错。
    Progress {
        done: usize,
        total: usize,
        errors: usize,
    },
    /// 批量执行时出错的语句，最多回报 [`super::sqlfile::MAX_LOG`] 条；start/end 是它在编辑器里的 UTF-16 偏移。
    StmtError {
        index: usize,
        start: usize,
        end: usize,
        error: ApiError,
    },
    /// 批量执行结束。committed、rolled_back 表示最后提交或回滚了批量执行开始的事务。
    Summary {
        statements: usize,
        errors: usize,
        affected: u64,
        committed: bool,
        rolled_back: bool,
    },
    /// 全部结束。database 是执行后所在的数据库（可能被 USE 改变），in_tx 表示还有没结束的事务。
    Finished {
        elapsed_ms: u64,
        cancelled: bool,
        database: String,
        in_tx: bool,
    },
}

struct Run {
    sem: Arc<Semaphore>,
    stop: Arc<AtomicBool>,
}

pub(crate) struct Occupied<'a> {
    svc: &'a QueryService,
    tab_id: String,
    pub stop: Arc<AtomicBool>,
}

impl Drop for Occupied<'_> {
    fn drop(&mut self) {
        self.svc.runs.lock().unwrap().remove(&self.tab_id);
    }
}

#[derive(Default)]
pub struct QueryService {
    runs: Mutex<HashMap<String, Run>>,
    history: Option<Arc<History>>,
}

struct ChannelSink {
    ch: Channel<QueryEvent>,
    kind: DbKind,
    /// 正在执行的语句。
    sql: String,
    sem: Arc<Semaphore>,
    stop: Arc<AtomicBool>,
    max_rows: usize,
    rows: usize,
    truncated: bool,
    started: Instant,
}

impl ChannelSink {
    fn send(&self, ev: QueryEvent) {
        if self.ch.send(ev).is_err() {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

#[async_trait]
impl ResultSink for ChannelSink {
    /// 查询结果来自一张表并且带着它的键时可以直接编辑，要知道每列来自哪里。
    fn wants_source(&self) -> bool {
        true
    }

    fn wants_messages(&self) -> bool {
        true
    }

    async fn message(&mut self, text: String) {
        self.send(QueryEvent::Message { text });
    }

    async fn progress(&mut self, progress: Progress) {
        self.send(QueryEvent::Read { progress });
    }

    async fn columns(&mut self, columns: Vec<Column>) {
        self.rows = 0;
        self.truncated = false;
        let repeated = columns
            .iter()
            .find_map(|c| c.source.as_ref())
            .is_some_and(|s| repeats_table(&self.sql, self.kind, &s.table));
        self.send(QueryEvent::Columns { columns, repeated });
    }

    async fn rows(&mut self, mut rows: Vec<Vec<Cell>>) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        let left = self.max_rows - self.rows;
        if rows.len() > left {
            rows.truncate(left);
            self.truncated = true;
        }
        if rows.is_empty() {
            return !self.truncated;
        }
        match self.sem.acquire().await {
            Ok(p) => p.forget(),
            Err(_) => return false,
        }
        self.rows += rows.len();
        self.send(QueryEvent::Rows { rows });
        !self.truncated && !self.stop.load(Ordering::Relaxed)
    }

    async fn done(&mut self, affected: Option<u64>) {
        self.send(QueryEvent::Done {
            affected,
            rows: self.rows,
            truncated: self.truncated,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
        });
        self.rows = 0;
        self.truncated = false;
        self.started = Instant::now();
    }
}

/// 打开表时的分页请求。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageReq {
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
    /// 从 0 开始。
    #[serde(default)]
    pub page: u64,
    pub page_size: u32,
    #[serde(default)]
    pub sort: Vec<Sort>,
    /// 用户输入的 WHERE 条件，原样拼进语句。
    #[serde(default)]
    pub filter: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sort {
    pub column: String,
    #[serde(default)]
    pub desc: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    /// 后面还有数据。
    pub has_more: bool,
    /// 实际执行的语句，界面上显示。
    pub sql: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CountResult {
    pub count: u64,
    /// 实际执行的语句，界面上显示。
    pub sql: String,
}

fn where_clause(filter: &str) -> String {
    let f = filter.trim();
    if f.is_empty() {
        String::new()
    } else {
        format!(" WHERE {f}")
    }
}

/// 整张表按筛选和排序查询，导出表时用。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableReq {
    pub database: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
    #[serde(default)]
    pub sort: Vec<Sort>,
    #[serde(default)]
    pub filter: String,
}

pub fn select_sql(kind: DbKind, t: &TableReq) -> String {
    let mut sql = format!(
        "SELECT * FROM {}{}",
        kind.qualified(&t.database, &t.schema, &t.table),
        where_clause(&t.filter)
    );
    if !t.sort.is_empty() {
        let order: Vec<String> = t
            .sort
            .iter()
            .map(|s| {
                let dir = if s.desc { " DESC" } else { "" };
                format!("{}{dir}", kind.quote_ident(&s.column))
            })
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&order.join(", "));
    }
    sql
}

/// 跳过 offset 行后取 limit 行，写在查询的最后。SQL Server 要求前面有 ORDER BY。
pub fn limit_clause(kind: DbKind, offset: u64, limit: u64) -> String {
    match kind {
        DbKind::Oracle | DbKind::Mssql => {
            format!(" OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
        }
        _ => format!(" LIMIT {limit} OFFSET {offset}"),
    }
}

/// ClickHouse 不排序时各页之间会重复或漏掉行，按表的排序键排；它可以是表达式，照原文写。
async fn clickhouse_order(s: &mut dyn Session, req: &PageReq) -> DbResult<String> {
    let lit = |s: &str| dml::text_literal(DbKind::Clickhouse, s, false);
    let sql = format!(
        "SELECT sorting_key FROM system.tables WHERE database = {} AND name = {}",
        lit(&req.database),
        lit(&req.table)
    );
    let mut c = Collect::with_limit(1);
    s.execute(&sql, &mut c).await?;
    let key = c.rows.first().and_then(|r| r.first()?.as_text());
    Ok(key
        .filter(|k| !k.is_empty())
        .map_or(String::new(), |k| format!(" ORDER BY {k}")))
}

/// order 是 req 里没有排序时用的 ORDER BY 子句，可以为空。
pub fn page_sql(kind: DbKind, req: &PageReq, order: &str) -> String {
    let mut sql = select_sql(
        kind,
        &TableReq {
            database: req.database.clone(),
            schema: req.schema.clone(),
            table: req.table.clone(),
            sort: req.sort.clone(),
            filter: req.filter.clone(),
        },
    );
    // 没有指定排序，也没有主键（有主键时由 [`QueryService::page`] 填进 sort）。
    if kind == DbKind::Mssql && req.sort.is_empty() {
        sql.push_str(" ORDER BY (SELECT NULL)");
    }
    if req.sort.is_empty() {
        sql.push_str(order);
    }
    let size = u64::from(req.page_size);
    // 多取一行，用来判断后面还有没有数据。
    sql.push_str(&limit_clause(kind, req.page * size, size + 1));
    sql
}

/// 读取一页，多取一行。返回实际执行的语句和结果。
async fn read_page(
    s: &mut dyn Session,
    kind: DbKind,
    req: &PageReq,
) -> DbResult<(String, Collect)> {
    let mut keyed = req.clone();
    if kind == DbKind::Mssql && req.sort.is_empty() {
        // 不排序时各页之间会重复或漏掉行，按主键排。
        let scope = Scope {
            kind,
            database: &req.database,
            schema: &req.schema,
        };
        let q = tsql_objects::primary_key_sql(scope, &req.table);
        let mut key = Collect::default();
        s.execute(&q, &mut key).await?;
        keyed.sort = key
            .rows
            .iter()
            .filter_map(|r| r.first()?.as_text())
            .map(|column| Sort {
                column: column.to_string(),
                desc: false,
            })
            .collect();
    }
    let mut order = String::new();
    if kind == DbKind::Clickhouse && req.sort.is_empty() {
        order = clickhouse_order(s, req).await?;
    }
    let sql = page_sql(kind, &keyed, &order);
    let mut c = Collect::with_limit(req.page_size as usize + 1);
    s.execute(&sql, &mut c).await?;
    Ok((sql, c))
}

pub fn count_sql(kind: DbKind, req: &PageReq) -> String {
    format!(
        "SELECT COUNT(*) FROM {}{}",
        kind.qualified(&req.database, &req.schema, &req.table),
        where_clause(&req.filter)
    )
}

impl QueryService {
    /// 执行过的 SQL 记入 history。
    pub fn with_history(history: Arc<History>) -> Self {
        QueryService {
            history: Some(history),
            ..Default::default()
        }
    }

    /// 在标签的会话上执行 sql。base 是 sql 在编辑器里的起始 UTF-16 偏移，用于回报语句和出错位置。
    /// manual 为手动提交：没有事务时先开始事务，由用户提交或回滚。
    /// bulk 为批量执行（大量写入语句）：只回报进度和出错的语句，见 [`bulk`]。
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        self: &Arc<Self>,
        tab: Arc<Tab>,
        sql: String,
        base: usize,
        manual: bool,
        bulk: Option<BulkOpts>,
        max_rows: usize,
        ch: Channel<QueryEvent>,
    ) -> ApiResult<()> {
        let sem = Arc::new(Semaphore::new(IN_FLIGHT));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut runs = self.runs.lock().unwrap();
            if runs.contains_key(&tab.id) {
                return Err(error::SESSION_BUSY.err());
            }
            runs.insert(
                tab.id.clone(),
                Run {
                    sem: sem.clone(),
                    stop: stop.clone(),
                },
            );
        }
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            let started = Instant::now();
            let mut sink = ChannelSink {
                ch: ch.clone(),
                kind: tab.kind,
                sql: String::new(),
                sem,
                stop: stop.clone(),
                max_rows: max_rows.max(1),
                rows: 0,
                truncated: false,
                started,
            };
            let mut stmts = split(&sql, tab.kind);
            // SQL Server 的 GO n。
            let total: usize = stmts.iter().map(|s| s.repeat as usize).sum();
            let mut st = tab.state.lock().await;
            let database = st.database.clone();
            let mut tx = st.tx;
            let mut failed = false;
            if let Some(opts) = bulk {
                if total != stmts.len() {
                    stmts = stmts
                        .iter()
                        .flat_map(|s| std::iter::repeat_n(*s, s.repeat as usize))
                        .collect();
                }
                let ctx = bulk::Ctx {
                    tab: &tab,
                    sql: &sql,
                    stmts: &stmts,
                    base,
                    manual,
                    opts,
                    sink: &sink,
                    stop: &stop,
                };
                let r = bulk::run(ctx, &mut st, tx).await;
                tx = r.tx;
                failed = r.failed;
            } else {
                let runs = stmts
                    .iter()
                    .flat_map(|s| std::iter::repeat_n(s, s.repeat as usize));
                for (index, stmt) in runs.enumerate() {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let (start, end) = (base + stmt.start16, base + stmt.end16);
                    sink.send(QueryEvent::Stmt {
                        index,
                        total,
                        start,
                        end,
                    });
                    sink.started = Instant::now();
                    failed = true;
                    st.tx = tx;
                    let text = stmt.text(&sql);
                    if tab.read_only() && !classify::is_read_only(text, tab.kind) {
                        let mut error = error::READ_ONLY.err();
                        error.position = Some(start);
                        sink.send(QueryEvent::Error { error });
                        break;
                    }
                    let commit = classify::is_commit(text, tab.kind);
                    if tx
                        && commit
                        && let Err(error) = st.check_commit(tab.kind).await
                    {
                        tx = false;
                        sink.send(QueryEvent::Error { error });
                        break;
                    }
                    let session = match st.session(&tab).await {
                        Ok(s) => s,
                        Err(error) => {
                            tx = false;
                            sink.send(QueryEvent::Error { error });
                            break;
                        }
                    };
                    // 重新连接可能要等一会儿，期间可能已经点了停止。
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    sink.sql = text.to_string();
                    let effect = classify::tx_effect(text, tab.kind);
                    let begin = manual
                        && tab.kind.caps().transactions
                        && !tx
                        && !classify::controls_tx(text, tab.kind);
                    let r = async {
                        if begin {
                            session
                                .execute(dml::begin(tab.kind), &mut Collect::with_limit(1))
                                .await
                                .map_err(|mut e| {
                                    e.position = None;
                                    e
                                })?;
                            tx = true;
                        }
                        session.execute(text, &mut sink).await
                    }
                    .await;
                    if let Err(e) = r {
                        let lost = e.connection_lost;
                        let mut error = ApiError::from(e);
                        error.position = error.position.map(|p| start + char_to_utf16(text, p));
                        if lost {
                            st.discard();
                            tx = false;
                        } else if let Some(active) = session.in_transaction() {
                            tx = active;
                        } else if commit && tab.kind.caps().error_aborts_tx {
                            // 提交失败时事务已经回滚。
                            tx = false;
                        }
                        // 停止时断开了连接，要让用户知道。
                        if lost || !stop.load(Ordering::Relaxed) {
                            sink.send(QueryEvent::Error { error });
                        }
                        break;
                    }
                    match effect {
                        Some(Tx::Begin) => tx = true,
                        Some(Tx::End) => tx = false,
                        None => {}
                    }
                    if let Some(active) = session.in_transaction() {
                        tx = active;
                    }
                    failed = false;
                }
            }
            st.tx = tx;
            st.refresh_database(&tab).await;
            let after = st.database.clone();
            drop(st);
            this.runs.lock().unwrap().remove(&tab.id);
            let cancelled = stop.load(Ordering::Relaxed);
            if let Some(h) = &this.history {
                h.add(HistoryEntry {
                    at: chrono::Local::now(),
                    conn_id: tab.conn_id.clone(),
                    database,
                    sql: sql.trim().to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    ok: !failed && !cancelled,
                });
            }
            info!(
                statements = total,
                elapsed_ms = started.elapsed().as_millis() as u64,
                cancelled,
                "SQL 执行结束"
            );
            let _ = ch.send(QueryEvent::Finished {
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled,
                database: after,
                in_tx: tx,
            });
        });
        Ok(())
    }

    /// 前端处理完一批结果。
    pub fn ack(&self, tab_id: &str) {
        if let Some(r) = self.runs.lock().unwrap().get(tab_id) {
            r.sem.add_permits(1);
        }
    }

    /// 停止执行：不再读取结果，并让数据库中断当前语句。
    pub async fn cancel(&self, tab: &Tab) {
        let running = {
            let runs = self.runs.lock().unwrap();
            runs.get(&tab.id).map(|r| {
                r.stop.store(true, Ordering::Relaxed);
                r.sem.close();
            })
        };
        if running.is_some() {
            tab.cancel().await;
        } else {
            warn!(tab = %tab.id, "没有正在执行的语句");
        }
    }

    pub fn is_running(&self, tab_id: &str) -> bool {
        self.runs.lock().unwrap().contains_key(tab_id)
    }

    /// 把标签标记为正在执行（导出等长时间操作用），可以用 cancel 停止。guard 释放时结束。
    pub(crate) fn occupy(&self, tab_id: &str) -> ApiResult<Occupied<'_>> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut runs = self.runs.lock().unwrap();
        if runs.contains_key(tab_id) {
            return Err(error::SESSION_BUSY.err());
        }
        runs.insert(
            tab_id.to_string(),
            Run {
                sem: Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)),
                stop: stop.clone(),
            },
        );
        Ok(Occupied {
            svc: self,
            tab_id: tab_id.to_string(),
            stop,
        })
    }

    /// 提交或回滚标签会话上的事务。
    pub async fn end_tx(&self, tab: &Tab, commit: bool) -> ApiResult<()> {
        if self.is_running(&tab.id) {
            return Err(error::SESSION_BUSY.err());
        }
        tab.state.lock().await.end_tx(tab.kind, commit).await?;
        info!(tab = %tab.id, commit, "事务已结束");
        Ok(())
    }

    pub async fn page(&self, tab: &Tab, req: &PageReq) -> ApiResult<PageResult> {
        if self.is_running(&tab.id) {
            return Err(error::SESSION_BUSY.err());
        }
        let size = req.page_size as usize;
        let started = Instant::now();
        let mut st = tab.state.lock().await;
        let mut retried = false;
        let (sql, mut c) = loop {
            let s = st.session(tab).await?;
            match read_page(&mut **s, tab.kind, req).await {
                Ok(r) => break r,
                Err(e) if st.retry_read(tab, &e, &mut retried) => {}
                Err(e) => return Err(e.into()),
            }
        };
        let has_more = c.rows.len() > size;
        c.rows.truncate(size);
        Ok(PageResult {
            columns: c.columns,
            rows: c.rows,
            has_more,
            sql,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// 执行一条查询语句，最多取 limit 行（视图编辑器预览结果用），可以用 cancel 停止。
    /// 出错位置换算成在 sql 里的 UTF-16 偏移。
    pub async fn preview(&self, tab: &Tab, sql: &str, limit: usize) -> ApiResult<PageResult> {
        let stmts = split(sql, tab.kind);
        let [stmt] = stmts.as_slice() else {
            return Err(error::PREVIEW_NOT_QUERY.err());
        };
        let text = stmt.text(sql);
        if !classify::is_pure_query(text, tab.kind) {
            return Err(error::PREVIEW_NOT_QUERY.err());
        }
        let _busy = self.occupy(&tab.id)?;
        let started = Instant::now();
        let mut c = Collect::with_limit(limit + 1);
        let mut st = tab.state.lock().await;
        let r = st.session(tab).await?.execute(text, &mut c).await;
        if let Err(e) = r {
            if e.connection_lost {
                st.discard();
            }
            let position = e.position.map(|p| stmt.start16 + char_to_utf16(text, p));
            let mut err = ApiError::from(e);
            err.position = position;
            return Err(err);
        }
        let has_more = c.rows.len() > limit;
        c.rows.truncate(limit);
        Ok(PageResult {
            columns: c.columns,
            rows: c.rows,
            has_more,
            sql: text.to_string(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// 查看一条语句的执行计划，不执行语句本身。base 是 sql 在编辑器里的起始 UTF-16 偏移。
    pub async fn explain(&self, tab: &Tab, sql: &str, base: usize) -> ApiResult<Plan> {
        let stmts = split(sql, tab.kind);
        let [stmt] = stmts.as_slice() else {
            return Err(error::EXPLAIN_ONE.err());
        };
        let text = stmt.text(sql);
        let _busy = self.occupy(&tab.id)?;
        let mut st = tab.state.lock().await;
        let r = explain::explain(&mut **st.session(tab).await?, tab.kind, text).await;
        r.map_err(|e| {
            if e.connection_lost {
                st.discard();
            }
            let position = e
                .position
                .map(|p| base + stmt.start16 + char_to_utf16(text, p));
            let mut err = ApiError::from(e);
            err.position = position;
            err
        })
    }

    pub async fn count(&self, tab: &Tab, req: &PageReq) -> ApiResult<CountResult> {
        if self.is_running(&tab.id) {
            return Err(error::SESSION_BUSY.err());
        }
        let sql = count_sql(tab.kind, req);
        let mut st = tab.state.lock().await;
        let mut retried = false;
        let v = loop {
            let s = st.session(tab).await?;
            match crate::core::db::query_scalar(&mut **s, &sql).await {
                Ok(v) => break v,
                Err(e) if st.retry_read(tab, &e, &mut retried) => {}
                Err(e) => return Err(e.into()),
            }
        };
        let count = v
            .parse()
            .map_err(|_| error::DB_EXEC_FAILED.cause(format!("COUNT = {v}")))?;
        Ok(CountResult { count, sql })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> PageReq {
        PageReq {
            database: "shop".into(),
            schema: "public".into(),
            table: "orders".into(),
            page: 2,
            page_size: 100,
            sort: vec![
                Sort {
                    column: "created".into(),
                    desc: true,
                },
                Sort {
                    column: "id".into(),
                    desc: false,
                },
            ],
            filter: " status = 1 ".into(),
        }
    }

    #[test]
    fn page_statements() {
        assert_eq!(
            page_sql(DbKind::Mysql, &req(), ""),
            "SELECT * FROM `shop`.`orders` WHERE status = 1 ORDER BY `created` DESC, `id` LIMIT 101 OFFSET 200"
        );
        assert_eq!(
            count_sql(DbKind::Postgres, &req()),
            "SELECT COUNT(*) FROM \"public\".\"orders\" WHERE status = 1"
        );
        let mut r = req();
        r.filter.clear();
        r.sort.clear();
        r.page = 0;
        r.database = "main".into();
        assert_eq!(
            page_sql(DbKind::Sqlite, &r, ""),
            "SELECT * FROM \"orders\" LIMIT 101 OFFSET 0"
        );
        let mut r = req();
        r.database = "SHOP".into();
        r.schema.clear();
        r.page = 1;
        assert_eq!(
            page_sql(DbKind::Oracle, &r, ""),
            "SELECT * FROM \"SHOP\".\"orders\" WHERE status = 1 ORDER BY \"created\" DESC, \"id\" \
             OFFSET 100 ROWS FETCH NEXT 101 ROWS ONLY"
        );
    }

    #[test]
    fn event_serialization() {
        let v = serde_json::to_value(QueryEvent::Done {
            affected: Some(3),
            rows: 0,
            truncated: false,
            elapsed_ms: 5,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "type": "done", "affected": 3, "rows": 0, "truncated": false, "elapsedMs": 5 })
        );
    }
}
