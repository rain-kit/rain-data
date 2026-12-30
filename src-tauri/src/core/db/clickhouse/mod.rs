//! ClickHouse：走 HTTP 接口，每个会话有自己的 `session_id`，用它保住 `SET`、`USE` 和临时表。
//!
//! 同一个 `session_id` 同时只能执行一条语句，所以取消和查询进度用不带它的请求。没有事务，每条语句单独生效。

mod http;
mod meta;
mod tsv;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::explain::{Plan, PlanNode};
use super::{
    BATCH_ROWS, ByteSink, ByteStream, Canceller, Cell, Collect, Column, ColumnInfo, ConnectOptions,
    DatabaseInfo, DbError, DbKind, DbObject, DbResult, EditInfo, Grid, LintInfo, ObjRef, Progress,
    Relation, ResultSink, ServerFormat, Session, TableStat, Variable, query_scalar, query_strings,
};
use crate::core::schema::{DesignInfo, ForeignKeyDef, RoutineDef, TableDef, ViewDef};
use crate::util::new_id;
use http::{FORMAT, Http, Reply, Stats};

const K: DbKind = DbKind::Clickhouse;

pub const SYSTEM_DATABASES: &[&str] = &["system", "information_schema", "INFORMATION_SCHEMA"];

/// 会话空闲多久后由服务器丢弃，这是服务器默认允许的最大值。
const SESSION_SECS: u64 = 3600;
/// 多久查一次正在执行的语句读取了多少行。
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
/// 上一条语句刚停止时会话还锁着，最多等这么多次。
const LOCK_RETRIES: u32 = 40;

const SESSION_NOT_FOUND: u32 = 372;
const SESSION_IS_LOCKED: u32 = 373;

/// 一行元数据。
type Row = Vec<Option<String>>;

/// 服务器的错误号，不是服务器返回的错误时为 None。
pub fn code(e: &DbError) -> Option<u32> {
    http::code(&e.message)
}

/// 正在执行的语句，取消时用；空闲时为空，不会取消到下一条。
struct Running {
    http: Http,
    current: Mutex<Option<(String, CancellationToken)>>,
}

struct Guard(Arc<Running>);

impl Drop for Guard {
    fn drop(&mut self) {
        *self.0.current.lock().unwrap() = None;
    }
}

impl Running {
    fn begin(self: &Arc<Self>, id: &str) -> (Guard, CancellationToken) {
        let token = CancellationToken::new();
        *self.current.lock().unwrap() = Some((id.to_string(), token.clone()));
        (Guard(self.clone()), token)
    }

    /// 停止语句。sync 时等它真正结束。
    async fn kill(&self, id: &str, sync: bool) -> DbResult<()> {
        let mode = if sync { "SYNC" } else { "ASYNC" };
        let sql = format!("KILL QUERY WHERE query_id = {} {mode}", meta::lit(id));
        let mut r = self.http.send(&sql, &[]).await?;
        while r.body.next().await?.is_some() {}
        Ok(())
    }
}

#[async_trait]
impl Canceller for Running {
    async fn cancel(&self) -> DbResult<()> {
        let current = self.current.lock().unwrap().clone();
        let Some((id, token)) = current else {
            return Ok(());
        };
        // 没有权限停止语句时断开这个请求，会话也不再使用。
        if self.kill(&id, false).await.is_err() {
            token.cancel();
        }
        Ok(())
    }
}

pub struct ChSession {
    http: Http,
    session_id: String,
    timeout: String,
    /// 服务器上已经有这个会话，之后的请求要求它必须还在，否则设置和临时表丢了也不知道。
    started: bool,
    running: Arc<Running>,
    version: String,
    /// 中途出错时响应里带标记。没有标记的旧版本导出时要等服务器全部算完再返回，否则认不出错误。
    tagged: bool,
    closed: bool,
    heartbeat: CancellationToken,
}

impl Drop for ChSession {
    fn drop(&mut self) {
        self.heartbeat.cancel();
    }
}

impl ChSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let mut http = Http::new(o)?;
        // 取消用的请求不能带只读设置。
        let running = Arc::new(Running {
            http: http.clone(),
            current: Mutex::default(),
        });
        // 账户本身是只读的（readonly = 1）时不能再改任何设置，也不需要改。
        let mut probe = http
            .send("SELECT version(), getSetting('readonly')", &[])
            .await
            .map_err(login_error)?;
        if probe.format.as_deref() != Some(FORMAT) {
            return Err(DbError::new("unexpected response").because(msg!(
                "err.clickhouse.notServer",
                "这个地址不是 ClickHouse 的 HTTP 接口，请检查主机、端口和路径前缀"
            )));
        }
        let mut reader = tsv::Reader::new(64, probe.tagged);
        let mut rows = Vec::new();
        while let Some(c) = probe.body.next().await? {
            rows.extend(reader.push(&c).rows);
        }
        rows.extend(reader.finish()?.rows);
        let get = |i: usize| {
            rows.first()
                .and_then(|r| r.get(i))
                .and_then(Cell::as_text)
                .unwrap_or_default()
                .to_string()
        };
        let version = get(0);
        if o.read_only && get(1) == "0" {
            // 2：不能写入，也不能再改回来，但可以改其他设置。
            http.set("readonly", "2");
        }
        let mut s = ChSession {
            http,
            session_id: new_id(),
            timeout: SESSION_SECS.to_string(),
            started: false,
            tagged: probe.tagged,
            running,
            version,
            closed: false,
            heartbeat: CancellationToken::new(),
        };
        let first = if o.database.is_empty() {
            "SELECT 1".to_string()
        } else {
            format!("USE {}", K.quote_ident(&o.database))
        };
        let mut every = SESSION_SECS / 6;
        if let Err(e) = s.run(&first, &mut Collect::default()).await {
            // 服务器允许的时间更短时用它的默认值，按默认的 60 秒保活。
            if s.started || !e.message.contains("imeout") {
                return Err(e);
            }
            s.timeout.clear();
            every = 20;
            s.run(&first, &mut Collect::default()).await?;
        }
        s.keep_alive(Duration::from_secs(every));
        Ok(s)
    }

    /// 定时用一下会话，服务器就不会丢弃它。正在执行语句时会话锁着，请求失败也没有影响。
    fn keep_alive(&self, every: Duration) {
        let (http, stop) = (self.http.clone(), self.heartbeat.clone());
        let (id, timeout) = (self.session_id.clone(), self.timeout.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tokio::time::sleep(every) => {}
                }
                let mut p = vec![("session_id", id.as_str()), ("session_check", "1")];
                if !timeout.is_empty() {
                    p.push(("session_timeout", timeout.as_str()));
                }
                if let Ok(mut r) = http.send("SELECT 1", &p).await {
                    while let Ok(Some(_)) = r.body.next().await {}
                }
            }
        });
    }

    /// 每个请求都带上的会话参数。
    fn params<'a>(&'a self, id: &'a str) -> Vec<(&'a str, &'a str)> {
        let mut p = vec![("session_id", self.session_id.as_str()), ("query_id", id)];
        if !self.timeout.is_empty() {
            p.push(("session_timeout", self.timeout.as_str()));
        }
        if self.started {
            p.push(("session_check", "1"));
        }
        p
    }

    async fn send(&self, sql: &str, id: &str) -> DbResult<Reply> {
        let p = self.params(id);
        let mut tries = 0;
        loop {
            match self.http.send(sql, &p).await {
                Err(e) if code(&e) == Some(SESSION_IS_LOCKED) && tries < LOCK_RETRIES => {
                    tries += 1;
                    tokio::time::sleep(PROGRESS_EVERY / 2).await;
                }
                r => return r,
            }
        }
    }

    async fn run(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let id = new_id();
        let running = self.running.clone();
        let (_guard, token) = running.begin(&id);
        let r = tokio::select! {
            r = self.read(sql, &id, sink) => r,
            _ = token.cancelled() => Err(DbError::lost("Query was cancelled")),
        };
        self.settle(r, sql)
    }

    /// 执行结束后更新会话的状态，错误补上位置。
    fn settle<T>(&mut self, r: DbResult<T>, sql: &str) -> DbResult<T> {
        match r {
            Ok(v) => {
                self.started = true;
                Ok(v)
            }
            Err(mut e) => {
                if code(&e) == Some(SESSION_NOT_FOUND) {
                    e.connection_lost = true;
                }
                self.closed |= e.connection_lost;
                e.position = position(&e.message, sql);
                Err(e)
            }
        }
    }

    async fn read(&self, sql: &str, id: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        // 离开这个函数时停止查询进度。
        let stop = CancellationToken::new();
        let _stop = stop.clone().drop_guard();
        let mut progress = sink
            .wants_messages()
            .then(|| watch_progress(self.running.http.clone(), id.to_string(), stop));
        let mut last = Stats::default();

        let send = self.send(sql, id);
        tokio::pin!(send);
        let mut reply = loop {
            tokio::select! {
                r = &mut send => break r?,
                Some(s) = changed(&mut progress) => {
                    last = s;
                    sink.progress(report(s, false)).await;
                }
            }
        };
        let streamed = reply.format.is_some();
        let table = reply.format.as_deref() == Some(FORMAT);
        let mut reader = tsv::Reader::new(sink.binary_limit(), reply.tagged);
        let mut raw = Raw::new(&reply);
        let mut batch: Vec<Vec<Cell>> = Vec::new();
        let mut wanted = true;
        if streamed && !table {
            sink.columns(vec![Column {
                name: reply.format.clone().unwrap_or_default(),
                ..Default::default()
            }])
            .await;
        }
        let result = loop {
            let chunk = tokio::select! {
                c = reply.body.next() => c,
                Some(s) = changed(&mut progress) => {
                    last = s;
                    sink.progress(report(s, false)).await;
                    continue;
                }
            };
            let (parsed, end) = match chunk {
                Ok(Some(c)) if table => (reader.push(&c), None),
                Ok(Some(c)) => (raw.push(&c), None),
                Ok(None) if table => match reader.finish() {
                    Ok(p) => (p, Some(Ok(()))),
                    Err(e) => break Err(e),
                },
                Ok(None) => (raw.finish(), Some(Ok(()))),
                Err(e) => break Err(e),
            };
            if let Some(c) = parsed.columns {
                sink.columns(c).await;
            }
            batch.extend(parsed.rows);
            while batch.len() >= BATCH_ROWS && wanted {
                let rest = batch.split_off(BATCH_ROWS);
                wanted = sink.rows(std::mem::replace(&mut batch, rest)).await;
            }
            if let Some(end) = end {
                break end;
            }
            if !wanted {
                break Ok(());
            }
        };
        if wanted && !batch.is_empty() {
            wanted = sink.rows(batch).await;
        }
        if !wanted {
            // 不再需要后面的行：等语句停下，会话才能执行下一条。
            let _ = self.running.kill(id, true).await;
        }
        let s = reply.stats;
        // 结果很大时，响应头里是开始返回时的数字，用执行过程中查到的更大的那个。
        let exact = wanted && (!streamed || s.total_rows <= s.read_rows);
        let best = if exact || s.read_rows >= last.read_rows {
            s
        } else {
            last
        };
        sink.progress(report(best, exact)).await;
        // 建表等语句没有影响行数。
        let affected = (!streamed && s.written_rows > 0).then(|| match s.result_rows {
            // 写入会触发物化视图，written_rows 把它们写入的也算在内。
            0 => s.written_rows,
            n => n.min(s.written_rows),
        });
        sink.done(affected).await;
        result
    }

    async fn export(
        &self,
        sql: &str,
        id: &str,
        format: &ServerFormat,
        out: &mut dyn ByteSink,
    ) -> DbResult<()> {
        let mut p = self.params(id);
        if !self.tagged {
            p.push(("wait_end_of_query", "1"));
        }
        let set = format.settings.iter();
        p.extend(set.map(|(k, v)| (k.as_str(), v.as_str())));
        let body = sql.to_string().into();
        let mut reply = self.http.request(&format.name, &p, body).await?;
        if reply.format.as_deref().is_some_and(|f| f != format.name) {
            let _ = self.running.kill(id, true).await;
            return Err(DbError::new("FORMAT in query").because(msg!(
                "err.clickhouse.ownFormat",
                "语句里已经写了 FORMAT，去掉后再导出"
            )));
        }
        while let Some(c) = reply.body.next().await? {
            if !out.write(&c).await {
                let _ = self.running.kill(id, true).await;
                break;
            }
        }
        Ok(())
    }

    async fn import(
        &self,
        sql: &str,
        id: &str,
        format: &ServerFormat,
        body: ByteStream,
    ) -> DbResult<u64> {
        let mut p = self.params(id);
        let set = format.settings.iter();
        p.extend(set.map(|(k, v)| (k.as_str(), v.as_str())));
        p.push(("query", sql));
        let body = reqwest::Body::wrap_stream(body);
        let mut reply = self.http.request(FORMAT, &p, body).await?;
        while reply.body.next().await?.is_some() {}
        let s = reply.stats;
        Ok(match s.result_rows {
            0 => s.written_rows,
            n => n.min(s.written_rows),
        })
    }

    /// 带列名的 CSV 把元组拆成几列后，表头和数据的列数对不上，也不能再导入。
    /// 服务器有这个设置、又没有另外指定时，让元组写在一列里。
    async fn whole_tuples(&mut self, format: &ServerFormat, name: &str) -> ServerFormat {
        let mut format = format.clone();
        if format.name != "CSVWithNames" || format.settings.iter().any(|(k, _)| k == name) {
            return format;
        }
        let sql = format!(
            "SELECT name FROM system.settings WHERE name = {} AND readonly = 0",
            meta::lit(name)
        );
        // 查不到时按服务器的默认方式转换。
        if self.rows(&sql).await.is_ok_and(|r| !r.is_empty()) {
            format.settings.push((name.into(), "0".into()));
        }
        format
    }

    /// 元数据查询的全部行。
    async fn rows(&mut self, sql: &str) -> DbResult<Vec<Row>> {
        query_strings(self, sql).await
    }
}

fn report(s: Stats, done: bool) -> Progress {
    Progress {
        read_rows: s.read_rows,
        read_bytes: s.read_bytes,
        total_rows: s.total_rows,
        exact: done,
    }
}

/// 有新的进度时返回；没有在查时一直等待。
async fn changed(p: &mut Option<watch::Receiver<Stats>>) -> Option<Stats> {
    if let Some(rx) = p
        && rx.changed().await.is_ok()
    {
        return Some(*rx.borrow_and_update());
    }
    std::future::pending().await
}

/// 执行期间定时从 system.processes 查读取了多少。没有权限时查不到，不显示进度。
fn watch_progress(http: Http, id: String, stop: CancellationToken) -> watch::Receiver<Stats> {
    let (tx, rx) = watch::channel(Stats::default());
    let sql = format!(
        "SELECT read_rows, read_bytes, total_rows_approx FROM system.processes WHERE query_id = {}",
        meta::lit(&id)
    );
    tokio::spawn(async move {
        let work = async {
            loop {
                tokio::time::sleep(PROGRESS_EVERY).await;
                let mut r = http.send(&sql, &[]).await?;
                let mut reader = tsv::Reader::new(0, r.tagged);
                let mut rows = Vec::new();
                while let Some(c) = r.body.next().await? {
                    rows.extend(reader.push(&c).rows);
                }
                rows.extend(reader.finish()?.rows);
                if let Some(row) = rows.first() {
                    let n = |i: usize| {
                        let text = row.get(i).and_then(Cell::as_text);
                        text.and_then(|t| t.parse().ok()).unwrap_or(0)
                    };
                    tx.send_replace(Stats {
                        read_rows: n(0),
                        read_bytes: n(1),
                        total_rows: n(2),
                        ..Default::default()
                    });
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), DbError>(())
        };
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = work => {}
        }
    });
    rx
}

/// 用户自己写了 FORMAT：文本格式每行一条，原样显示；二进制格式整个作为一个值。
struct Raw {
    text: bool,
    rest: Vec<u8>,
}

impl Raw {
    fn new(r: &Reply) -> Self {
        let t = &r.content_type;
        Raw {
            text: ["text/", "json", "xml", "yaml", "markdown", "sql"]
                .iter()
                .any(|p| t.contains(p)),
            rest: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> tsv::Parsed {
        self.rest.extend_from_slice(chunk);
        let mut out = tsv::Parsed::default();
        if self.text
            && let Some(end) = self.rest.iter().rposition(|c| *c == b'\n')
        {
            let tail = self.rest.split_off(end + 1);
            let head = std::mem::replace(&mut self.rest, tail);
            out.rows = head[..end]
                .split(|c| *c == b'\n')
                .map(|l| vec![Cell::from_bytes(l.to_vec())])
                .collect();
        }
        out
    }

    fn finish(&mut self) -> tsv::Parsed {
        let rest = std::mem::take(&mut self.rest);
        let mut out = tsv::Parsed::default();
        if !rest.is_empty() {
            out.rows.push(vec![if self.text {
                Cell::from_bytes(rest)
            } else {
                Cell::bin(&rest)
            }]);
        }
        out
    }
}

/// 登录失败，说清楚原因。
fn login_error(e: DbError) -> DbError {
    match code(&e) {
        Some(192..=194 | 516) => {
            e.because(msg!("err.clickhouse.login", "登录失败，请检查用户名和密码"))
        }
        _ => e,
    }
}

/// 出错位置（字符偏移）。语法错误给出从 1 开始的字节位置，其他错误只有名称，到语句里去找。
fn position(message: &str, sql: &str) -> Option<usize> {
    if let Some(rest) = message.split("failed at position ").nth(1) {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let at = digits.parse::<usize>().ok()?.checked_sub(1)?;
        let mut at = at.min(sql.len());
        while !sql.is_char_boundary(at) {
            at -= 1;
        }
        return Some(sql[..at].chars().count());
    }
    let name = ["identifier `", "identifier '", "function ", "Table "]
        .iter()
        .find_map(|p| message.split(p).nth(1))?;
    let name: String = name
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
        .collect();
    let name = name.trim_end_matches('.');
    [name, name.rsplit('.').next().unwrap_or(name)]
        .into_iter()
        .filter(|n| !n.is_empty())
        .find_map(|n| find_word(sql, n))
}

/// 整词第一次出现的位置（字符）。
fn find_word(text: &str, word: &str) -> Option<usize> {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(word)
        .find(|(i, _)| {
            !part(text[..*i].chars().next_back()) && !part(text[i + word.len()..].chars().next())
        })
        .map(|(i, _)| text[..i].chars().count())
}

/// `EXPLAIN json = 1` 的结果：`[{"Plan": {...}}]`。
fn plan_nodes(text: &str) -> Option<Vec<PlanNode>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let list = v.as_array()?.iter();
    Some(list.filter_map(|x| x.get("Plan")).map(plan_node).collect())
}

fn plan_node(v: &serde_json::Value) -> PlanNode {
    use serde_json::Value;
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let items = a
                .iter()
                .map(|x| x.as_str().map_or(x.to_string(), str::to_string));
            items.collect::<Vec<_>>().join(", ")
        }
        v => v.to_string(),
    };
    let mut details = Vec::new();
    for ix in v["Indexes"].as_array().into_iter().flatten() {
        let name = [&ix["Type"], &ix["Name"]]
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let of = |what: &str| {
            let (a, b) = (
                &ix[format!("Selected {what}")],
                &ix[format!("Initial {what}")],
            );
            (!a.is_null()).then(|| format!("{what} {a}/{b}"))
        };
        let parts = [
            ix["Condition"].as_str().map(str::to_string),
            of("Parts"),
            of("Granules"),
        ];
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        details.push((name, parts.join(", ")));
    }
    if let Some(o) = v.as_object() {
        const USED: [&str; 5] = ["Node Type", "Node Id", "Description", "Plans", "Indexes"];
        details.extend(
            o.iter()
                .filter(|(k, _)| !USED.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), text(v))),
        );
    }
    let description = s("Description");
    PlanNode {
        title: if description.is_empty() {
            s("Node Type").into()
        } else {
            format!("{} ({description})", s("Node Type"))
        },
        details,
        children: v["Plans"]
            .as_array()
            .map(|a| a.iter().map(plan_node).collect())
            .unwrap_or_default(),
        ..Default::default()
    }
}

#[async_trait]
impl Session for ChSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.running.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        self.run(sql, sink).await
    }

    async fn use_database(&mut self, database: &str) -> DbResult<()> {
        let sql = format!("USE {}", K.quote_ident(database));
        self.run(&sql, &mut Collect::default()).await
    }

    async fn current_database(&mut self) -> DbResult<String> {
        query_scalar(self, "SELECT currentDatabase()").await
    }

    async fn server_version(&mut self) -> DbResult<String> {
        Ok(self.version.clone())
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        self.load_databases().await
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn objects(&mut self, database: &str, _schema: &str) -> DbResult<Vec<DbObject>> {
        self.load_objects(database).await
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        self.load_relations().await
    }

    async fn table_stats(&mut self, database: &str, _schema: &str) -> DbResult<Vec<TableStat>> {
        self.load_stats(database, None).await
    }

    async fn table_stat(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        Ok(self.load_stats(database, Some(table)).await?.pop())
    }

    async fn database_info(&mut self, database: &str, _schema: &str) -> DbResult<DatabaseInfo> {
        self.load_info(database).await
    }

    async fn ddl(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        self.load_ddl(database, obj).await
    }

    async fn columns(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        self.load_columns(database, table).await
    }

    /// 主键和排序键都不保证唯一，没有唯一索引。
    async fn unique_keys(
        &mut self,
        _database: &str,
        _schema: &str,
        _table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        Ok(Vec::new())
    }

    async fn table_def(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        self.load_table(database, table).await
    }

    async fn foreign_keys(
        &mut self,
        _database: &str,
        _schema: &str,
        _table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        Ok(Vec::new())
    }

    async fn export_as(
        &mut self,
        sql: &str,
        format: &ServerFormat,
        out: &mut dyn ByteSink,
    ) -> DbResult<()> {
        let name = "output_format_csv_serialize_tuple_into_separate_columns";
        let format = self.whole_tuples(format, name).await;
        let id = new_id();
        let running = self.running.clone();
        let (_guard, token) = running.begin(&id);
        let r = tokio::select! {
            r = self.export(sql, &id, &format, out) => r,
            _ = token.cancelled() => Err(DbError::lost("Query was cancelled")),
        };
        self.settle(r, sql)
    }

    async fn import_as(
        &mut self,
        sql: &str,
        format: &ServerFormat,
        body: ByteStream,
    ) -> DbResult<u64> {
        let name = "input_format_csv_deserialize_separate_columns_into_tuple";
        let format = self.whole_tuples(format, name).await;
        let id = new_id();
        let running = self.running.clone();
        let (_guard, token) = running.begin(&id);
        let r = tokio::select! {
            r = self.import(sql, &id, &format, body) => r,
            _ = token.cancelled() => Err(DbError::lost("Query was cancelled")),
        };
        self.settle(r, sql)
    }

    async fn edit_info(&mut self, database: &str, table: &str) -> DbResult<Option<EditInfo>> {
        self.load_edit_info(database, table).await.map(Some)
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        self.load_design_info().await
    }

    async fn view_def(
        &mut self,
        database: &str,
        _schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        self.load_view(database, view).await
    }

    async fn routine_def(
        &mut self,
        _database: &str,
        _schema: &str,
        _obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        Ok(None)
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        self.load_processes().await
    }

    /// 没有常驻的连接，结束的就是正在执行的语句。
    async fn kill(&mut self, id: &str, _query_only: bool) -> DbResult<()> {
        self.running.kill(id, false).await
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        self.load_variables(status).await
    }

    async fn lint_info(&mut self, database: &str) -> DbResult<LintInfo> {
        self.load_lint(database).await
    }

    async fn explain(&mut self, sql: &str) -> DbResult<Option<Plan>> {
        // description 之外的选项 21.x 就有，更旧的版本报错时按原样提示。
        let prefix = "EXPLAIN json = 1, indexes = 1, description = 1 ";
        let full = format!("{prefix}{sql}");
        let text = query_scalar(self, &full).await.map_err(|mut e| {
            e.position = e.position.and_then(|p| p.checked_sub(prefix.len()));
            e
        })?;
        Ok(Some(Plan {
            sql: full,
            nodes: plan_nodes(&text)
                .ok_or_else(|| DbError::new(format!("invalid plan: {text}")))?,
            ..Default::default()
        }))
    }

    async fn close(self: Box<Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_positions() {
        let sql = "SELECT '中文😀', 1 FRM x";
        let m = "Code: 62. DB::Exception: Syntax error: failed at position 28 (x): x.";
        assert_eq!(position(m, sql), Some(20));
        let m =
            "Code: 47. DB::Exception: Unknown expression identifier `nope` in scope SELECT nope";
        assert_eq!(position(m, "SELECT 中, nope2, nope"), Some(17));
        let m = "Code: 60. DB::Exception: Table spk.t does not exist.";
        assert_eq!(position(m, "INSERT INTO spk.t VALUES (1)"), Some(12));
        assert_eq!(position("Code: 1. boom", sql), None);
    }

    #[test]
    fn plans() {
        let text = r#"[{"Plan": {"Node Type": "Expression", "Node Id": "E_1", "Description": "Project names", "Plans": [
            {"Node Type": "ReadFromMergeTree", "Description": "spk.t", "Indexes": [
              {"Type": "PrimaryKey", "Condition": "true", "Initial Parts": 3, "Selected Parts": 1, "Initial Granules": 9, "Selected Granules": 2}]}]}}]"#;
        let n = plan_nodes(text).unwrap();
        assert_eq!(n[0].title, "Expression (Project names)");
        let read = &n[0].children[0];
        assert_eq!(read.title, "ReadFromMergeTree (spk.t)");
        assert_eq!(
            read.details,
            [(
                "PrimaryKey".to_string(),
                "true, Parts 1/3, Granules 2/9".to_string()
            )]
        );
    }
}
