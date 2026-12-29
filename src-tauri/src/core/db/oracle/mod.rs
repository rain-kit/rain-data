//! Oracle（12c 及以上）：模式当作数据库这一层，切换用 `ALTER SESSION SET CURRENT_SCHEMA`。
//! 客户端库是同步接口，语句在阻塞线程里执行，结果经通道交给异步一侧（和 SQLite 一样）。
//!
//! Oracle 没有自动提交，由会话模拟：平时每条语句成功后提交；执行 `SET TRANSACTION` 后停止，
//! 直到提交、回滚或执行 DDL（隐式提交）。
//!
//! 多行 INSERT 和超过长度限制的字面量由 [`bind`] 改成绑定变量再执行。

mod bind;
mod client;
mod jobs;
mod meta;
pub mod net;
mod partition;
mod users;
pub mod wallet;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;

use self::client::{Conn, Params, Role, Value};
use super::explain::{Plan, PlanNode};
use super::running::{RESPOND, Running, unresponsive};
use super::{
    Canceller, Cell, Column, ColumnInfo, ConnectOptions, DatabaseInfo, DbError, DbObject, DbResult,
    Grid, LintInfo, ObjRef, OracleRole, Pdb, Relation, ResultSink, Session, TableStat, Variable,
};
use crate::core::forward::Forwarder;
use crate::core::schema::{
    DesignInfo, ForeignKeyDef, RoutineDef, SequenceDef, TableDef, UnitError, UserDef, UserInfo,
    UserItem, ViewDef,
};
use crate::core::sql::classify::{Tx, first_keyword, tx_effect};
use crate::core::sql::job::{JobDetail, JobInfo, JobItem, JobRun};
use crate::core::sql::source::{SingleTable, single_table};
use crate::core::sql::split::is_plsql;

/// 随数据库安装的模式，不同版本和选件装的不一样，列出常见的。
pub const SYSTEM_SCHEMAS: &[&str] = &[
    "ANONYMOUS",
    "APPQOSSYS",
    "AUDSYS",
    "AVSYS",
    "BAASSYS",
    "CTXSYS",
    "DBSFWUSER",
    "DBSNMP",
    "DGPDB_INT",
    "DIP",
    "DVF",
    "DVSYS",
    "GGSHAREDCAP",
    "GGSYS",
    "GSMADMIN_INTERNAL",
    "GSMCATUSER",
    "GSMROOTUSER",
    "GSMUSER",
    "LBACSYS",
    "MDDATA",
    "MDSYS",
    "OJVMSYS",
    "OLAPSYS",
    "ORACLE_OCM",
    "ORDDATA",
    "ORDPLUGINS",
    "ORDSYS",
    "OUTLN",
    "REMOTE_SCHEDULER_AGENT",
    "SI_INFORMTN_SCHEMA",
    "SYS",
    "SYS$UMF",
    "SYSBACKUP",
    "SYSDG",
    "SYSKM",
    "SYSRAC",
    "SYSTEM",
    "VECSYS",
    "WMSYS",
    "XDB",
    "XS$NULL",
];

/// 会话的日期、时间和数字格式：和读出来的文本一致，编辑时写入的字面量才能隐式转换回去。
const NLS: &str = "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS' \
     NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF' \
     NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZR' \
     NLS_NUMERIC_CHARACTERS = '.,' NLS_SORT = BINARY NLS_COMP = BINARY";

/// 从这个版本起可以把会话设为只读，由服务器拒绝写入。
const READ_ONLY_SESSION: u32 = 23;

/// 从这个版本起可以在另一个会话里中断语句（ALTER SYSTEM CANCEL SQL）。
const CANCEL_SQL: u32 = 18;

/// 加载客户端库并返回它的版本。dir 为空时由系统查找；找不到时返回客户端库的错误。
pub fn client_version(dir: &str) -> DbResult<String> {
    client::client_version(dir).map_err(|e| convert(e, ""))
}

/// 已经加载的客户端库所在的目录，见 [`client::loaded_dir`]。
pub fn client_dir() -> Option<String> {
    client::loaded_dir()
}

/// 连接失败是因为没有可用的客户端库。
pub fn client_missing(message: &str) -> bool {
    ["DPI-1047", "DPI-1050", "DPI-1072"]
        .iter()
        .any(|c| message.starts_with(c))
}

/// 连接前由上层准备好的转发端口和钱包。
#[derive(Default)]
pub struct Prepared {
    pub routes: Vec<net::Route>,
    pub forwards: Vec<Arc<Forwarder>>,
    pub wallet: Option<wallet::Wallet>,
}

/// 连接要用到的地址和钱包目录（没有加密或没有钱包时为空）。
pub fn requirements(o: &ConnectOptions) -> (Vec<net::Address>, String) {
    let Some(d) = net::target(&o.host, o.port, &o.oracle, &o.ssl) else {
        return Default::default();
    };
    let wallet = if !d.tls() {
        String::new()
    } else if o.oracle.wallet_dir.is_empty() {
        d.wallet_dir().unwrap_or_default()
    } else {
        o.oracle.wallet_dir.clone()
    };
    (d.addresses(), wallet)
}

/// 主机和服务名会写进连接描述符，不能带描述符的语法字符。
pub fn valid_name(s: &str) -> bool {
    !s.chars()
        .any(|c| matches!(c, '(' | ')' | '=' | '\'' | '"' | '\\') || c.is_whitespace())
}

fn convert(e: client::Error, sql: &str) -> DbError {
    DbError {
        position: position(&e, sql),
        connection_lost: e.lost(),
        ..DbError::new(e.message)
    }
}

/// 没有权限时说明缺哪个。看不到的视图报“表或视图不存在”，不能直接显示。
fn need<T>(r: DbResult<T>, privilege: &str) -> DbResult<T> {
    r.map_err(|e| {
        let denied = ["ORA-00942", "ORA-01031", "ORA-41900"]
            .iter()
            .any(|c| e.message.contains(c));
        if denied {
            e.because(msg!(
                "err.privilegeRequired",
                "没有权限，需要授予：{privilege}",
                privilege
            ))
        } else {
            e
        }
    })
}

/// 出错位置换算成字符偏移。
fn position(e: &client::Error, sql: &str) -> Option<usize> {
    if sql.is_empty() {
        return None;
    }
    // PL/SQL 的编译错误在说明里给出行和列（各种语言的说明里都是先行后列）。
    if e.code == 6550 {
        let line = e.message.lines().next()?;
        let mut nums = line
            .get("ORA-06550".len()..)?
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse::<usize>().ok());
        let (row, col) = (nums.next()?, nums.next()?);
        let before: usize = sql
            .split('\n')
            .take(row.checked_sub(1)?)
            .map(|l| l.chars().count() + 1)
            .sum();
        // 列按字节计，从 1 开始（行首是 0 或 1）。
        let text = sql.split('\n').nth(row - 1)?;
        let within = text
            .char_indices()
            .take_while(|(i, _)| *i < col.saturating_sub(1))
            .count();
        return Some(before + within);
    }
    // 不是解析错误时偏移为 0。
    if e.offset == 0 && e.code != 900 {
        return None;
    }
    let end = (0..=e.offset.min(sql.len()))
        .rev()
        .find(|&i| sql.is_char_boundary(i))?;
    Some(sql[..end].chars().count())
}

fn join_error(e: tokio::task::JoinError) -> DbError {
    DbError::new(e.to_string())
}

/// 连接，以及保证同一时间只有一个线程在用它的锁。上一次调用被放弃时，它的线程可能还没有结束。
struct Shared {
    conn: Conn,
    busy: Mutex<()>,
    /// 停止后放弃了等待，还在执行的语句结束时回滚，不能提交。
    abandoned: AtomicBool,
}

struct OracleCanceller {
    /// 不占用连接，会话丢弃后就能断开。
    shared: Weak<Shared>,
    running: Arc<Running>,
    /// 另开连接时用。
    opts: ConnectOptions,
    /// 会话的 SID 和所在的实例，服务器不支持从别的会话中断时为空。
    session: Option<(u64, u64)>,
}

#[async_trait]
impl Canceller for OracleCanceller {
    /// 先由客户端库发送中断。经过端口映射或防火墙时它可能到不了服务器，过一会儿还没有停下时
    /// 另开连接执行 ALTER SYSTEM CANCEL SQL（要有 ALTER SYSTEM 权限），仍然没有停下就放弃等待。
    async fn cancel(&self) -> DbResult<()> {
        let Some(s) = self.shared.upgrade() else {
            return Ok(());
        };
        let n = self.running.current();
        let sent = tokio::task::spawn_blocking(move || s.conn.interrupt());
        if n == 0 {
            return sent.await.map_err(join_error)?.map_err(|e| convert(e, ""));
        }
        if self.running.settled(n, Duration::from_secs(2)).await {
            return Ok(());
        }
        if let Some(session) = self.session {
            let (opts, running) = (self.opts.clone(), self.running.clone());
            let job = tokio::task::spawn_blocking(move || cancel_sql(&opts, session, &running, n));
            // 没有权限或连不上时，只能等前面发送的中断。
            let _ = tokio::time::timeout(RESPOND * 2, job).await;
        }
        if !self.running.settled(n, RESPOND).await {
            self.running.abandon.notify_waiters();
        }
        Ok(())
    }
}

/// 另开一个会话，中断 (sid, 实例) 正在执行的语句。已经不在执行请求 n 时什么也不做。
fn cancel_sql(
    o: &ConnectOptions,
    (sid, inst): (u64, u64),
    running: &Running,
    n: u64,
) -> client::Result<()> {
    let side = OracleSession::open(o)?;
    let c = &side.shared.conn;
    let rows = c.query(
        "SELECT serial# FROM gv$session WHERE sid = :1 AND inst_id = :2",
        &[&sid.to_string(), &inst.to_string()],
    )?;
    if let Some(serial) = rows.first().and_then(|r| meta::num(r, 0))
        && running.current() == n
    {
        c.prepare(&format!(
            "ALTER SYSTEM CANCEL SQL '{sid}, {serial}, @{inst}'"
        ))?
        .execute()?;
    }
    Ok(())
}

pub struct OracleSession {
    shared: Arc<Shared>,
    running: Arc<Running>,
    canceller: Arc<OracleCanceller>,
    /// 执行了 SET TRANSACTION，之后的语句不自动提交。
    manual: bool,
    /// 连接是只读的，并且服务器不支持只读会话：查询前开始只读事务，函数里也不能写入。
    guard_reads: bool,
    read_only: bool,
    /// 主版本号，如 19、23。
    major: u32,
    version: String,
    /// 当前模式。
    schema: String,
    /// 已经打开 DBMS_OUTPUT。
    output: bool,
    closed: bool,
    _forwards: Vec<Arc<Forwarder>>,
}

enum Event {
    Columns(Vec<Column>),
    Rows(Vec<Vec<Cell>>),
    Message(String),
    Done(Option<u64>),
}

/// 一次执行的要求。
struct Request {
    sql: String,
    bin_limit: usize,
    /// 执行成功后提交。
    auto: bool,
    /// 收集 DBMS_OUTPUT；enable 为第一次使用，要先打开。
    output: bool,
    enable: bool,
    guard: bool,
    source: Option<(SingleTable, String)>,
}

/// 执行前整理语句：PL/SQL 要以分号结尾，其他语句不能带分号；去掉结尾单独一行的 `/`。
/// 只改动结尾，出错位置不变。
fn normalize(sql: &str) -> String {
    let mut s = sql.trim_end();
    if let Some(rest) = s.strip_suffix('/')
        && rest.trim_end_matches([' ', '\t']).ends_with('\n')
    {
        s = rest.trim_end();
    }
    if !is_plsql(s) {
        return s.trim_end_matches([';', ' ', '\t', '\r', '\n']).to_string();
    }
    let word = |w: &str| w.eq_ignore_ascii_case("END");
    let mut tail = s
        .rsplit(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '"')))
        .filter(|w| !w.is_empty());
    let ends =
        !s.ends_with(';') && (tail.next().is_some_and(word) || tail.next().is_some_and(word));
    if ends { format!("{s};") } else { s.to_string() }
}

/// 在阻塞线程里执行一条语句，结果经 tx 送出。stop 为 true 时不再读取后面的行。
fn run(
    shared: &Shared,
    r: &Request,
    tx: &mpsc::Sender<Event>,
    stop: &AtomicBool,
) -> client::Result<()> {
    let c = &shared.conn;
    let abandoned = || shared.abandoned.load(Ordering::SeqCst);
    let send = |e: Event| {
        if tx.blocking_send(e).is_err() {
            stop.store(true, Ordering::Relaxed);
        }
    };
    let output = || {
        if r.output
            && let Ok(lines) = c.take_output()
            && !lines.is_empty()
        {
            send(Event::Message(lines.join("\n")));
        }
    };
    let settle = || -> client::Result<()> {
        if r.auto && !abandoned() && c.in_transaction()? {
            c.commit()?;
        }
        Ok(())
    };
    if r.enable {
        // 没有权限使用时没有输出，不影响执行。
        let _ = c
            .prepare("BEGIN DBMS_OUTPUT.ENABLE(NULL); END;")
            .and_then(|mut s| s.execute());
    }
    if r.guard {
        c.prepare("SET TRANSACTION READ ONLY")?.execute()?;
    }
    let result: client::Result<()> = (|| {
        let list =
            bind::updates(&r.sql).unwrap_or_else(|| bind::rewrite(&r.sql).into_iter().collect());
        if !list.is_empty() {
            let (affected, rowid) = bound(c, &list)?;
            if list[0].returning {
                send(Event::Columns(vec![Column {
                    name: "ROWID".into(),
                    type_name: "ROWID".into(),
                    ..Default::default()
                }]));
                send(Event::Rows(
                    rowid.map(|r| vec![Cell::Text(r)]).into_iter().collect(),
                ));
            }
            output();
            settle()?;
            send(Event::Done(Some(affected)));
            return Ok(());
        }
        let mut stmt = c.prepare(&r.sql)?;
        let warning = stmt.execute()?;
        if stmt.is_query() {
            rows(&mut stmt, r, &send, stop)?;
            output();
            settle()?;
            send(Event::Done(None));
            return Ok(());
        }
        let affected = stmt.is_dml().then(|| stmt.row_count()).transpose()?;
        if stmt.is_plsql() {
            while let Some(mut s) = stmt.implicit_result()? {
                rows(&mut s, r, &send, stop)?;
                send(Event::Done(None));
                // 下一个结果集重新开始读。
                if !tx.is_closed() {
                    stop.store(false, Ordering::Relaxed);
                }
            }
        }
        output();
        if let Some(w) = warning {
            send(Event::Message(
                meta::compile_errors(c, &r.sql).unwrap_or(w.message),
            ));
        }
        settle()?;
        send(Event::Done(affected));
        Ok(())
    })();
    if let Err(e) = &result
        && !e.lost()
    {
        output();
        if r.auto {
            let _ = c.rollback();
        }
    }
    if abandoned() {
        let _ = c.rollback();
    }
    result
}

/// 依次执行改成绑定变量的语句，出错时撤销已经写入的行。返回影响的行数和最后一条的 ROWID。
fn bound(c: &Conn, list: &[bind::Bound]) -> client::Result<(u64, Option<String>)> {
    let point = |sql: &str| c.prepare(sql)?.execute().map(|_| ());
    let many = list.iter().map(|b| b.rows).sum::<usize>() > 1;
    if many {
        point("SAVEPOINT rd_rows")?;
    }
    let mut total = (0, None);
    for b in list {
        let (n, rowid) = c.execute_bound(b).map_err(|mut e| {
            if many && !e.lost() {
                let _ = point("ROLLBACK TO SAVEPOINT rd_rows");
            }
            // 语句改写过，位置对不上。
            e.offset = 0;
            e
        })?;
        total = (total.0 + n, rowid);
    }
    Ok(total)
}

fn rows(
    stmt: &mut client::Stmt,
    r: &Request,
    send: &dyn Fn(Event),
    stop: &AtomicBool,
) -> client::Result<()> {
    let desc = stmt.columns();
    let names: Vec<&str> = desc.iter().map(|c| c.name.as_str()).collect();
    let mut sources = match &r.source {
        Some((t, schema)) => t.sources(&names, schema),
        None => vec![None; desc.len()],
    };
    send(Event::Columns(
        desc.iter()
            .zip(sources.iter_mut())
            .map(|(c, source)| Column {
                name: c.name.clone(),
                type_name: c.type_name.clone(),
                numeric: c.numeric,
                source: source.take(),
            })
            .collect(),
    ));
    loop {
        let mut batch = Vec::new();
        let more = stmt.fetch(|row| {
            batch.push(
                row.iter()
                    .map(|v| match v {
                        Value::Null => Cell::Null,
                        Value::Text(t) => Cell::Text(t.to_string()),
                        Value::Bytes(b) => Cell::bin_upto(b, r.bin_limit),
                    })
                    .collect(),
            );
        })?;
        if !batch.is_empty() {
            send(Event::Rows(batch));
        }
        if !more || stop.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}

impl OracleSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let o = o.clone();
        tokio::task::spawn_blocking(move || Self::open(&o))
            .await
            .map_err(join_error)?
            .map_err(|e| convert(e, ""))
    }

    fn open(o: &ConnectOptions) -> client::Result<Self> {
        let lib_dir = o.oracle.client_dir.trim();
        let client = major(&client::client_version(lib_dir)?);
        let target = net::target(&o.host, o.port, &o.oracle, &o.ssl).ok_or(client::Error {
            code: 0,
            message: "Invalid connect descriptor".into(),
            offset: 0,
        })?;
        let none = Prepared::default();
        let p = o.prepared.as_deref().unwrap_or(&none);
        let conn = Conn::connect(&Params {
            lib_dir,
            user: &o.user,
            password: &o.password,
            dsn: &net::dsn(
                target,
                &o.oracle,
                &o.ssl,
                p.wallet.as_ref().map(|w| w.dir()).as_deref(),
                &p.routes,
                o.connect_timeout.as_secs().max(1),
                client,
            ),
            role: match o.oracle.role {
                OracleRole::Default => Role::Default,
                OracleRole::Sysdba => Role::Sysdba,
                OracleRole::Sysoper => Role::Sysoper,
            },
        })?;
        let (version, _) = conn.server_version()?;
        let major = major(&version);
        conn.prepare(NLS)?.execute()?;
        let native_read_only = o.read_only
            && major >= READ_ONLY_SESSION
            && conn
                .prepare("ALTER SESSION SET READ_ONLY = TRUE")?
                .execute()
                .is_ok();
        if !o.database.is_empty() {
            set_schema(&conn, &o.database)?;
        }
        let schema = current_schema(&conn)?;
        let session = (major >= CANCEL_SQL).then(|| session_id(&conn)).flatten();
        let shared = Arc::new(Shared {
            conn,
            busy: Mutex::new(()),
            abandoned: AtomicBool::new(false),
        });
        let running = Arc::new(Running::default());
        Ok(OracleSession {
            canceller: Arc::new(OracleCanceller {
                shared: Arc::downgrade(&shared),
                running: running.clone(),
                opts: ConnectOptions {
                    read_only: false,
                    database: String::new(),
                    connect_timeout: o.connect_timeout.min(RESPOND),
                    // 不留着临时的钱包目录，要用到它的连接就不能另开。
                    prepared: Some(Arc::new(Prepared {
                        routes: p.routes.clone(),
                        forwards: p.forwards.clone(),
                        wallet: None,
                    })),
                    ..o.clone()
                },
                session,
            }),
            shared,
            running,
            manual: false,
            guard_reads: o.read_only && !native_read_only,
            read_only: o.read_only,
            major,
            version,
            schema,
            output: false,
            closed: false,
            _forwards: p.forwards.clone(),
        })
    }

    /// 在阻塞线程里使用连接。
    async fn with<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&Conn) -> client::Result<T> + Send + 'static,
    ) -> DbResult<T> {
        let s = self.shared.clone();
        let r = tokio::task::spawn_blocking(move || {
            let _busy = s.busy.lock().unwrap_or_else(|e| e.into_inner());
            f(&s.conn)
        })
        .await
        .map_err(join_error)?
        .map_err(|e| convert(e, ""));
        self.note(&r);
        r
    }

    fn note<T>(&mut self, r: &DbResult<T>) {
        if r.as_ref().is_err_and(|e| e.connection_lost) {
            self.closed = true;
            self.manual = false;
        }
    }
}

/// 版本号的第一段。
fn major(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn set_schema(c: &Conn, schema: &str) -> client::Result<()> {
    let name = super::DbKind::Oracle.quote_ident(schema);
    c.prepare(&format!("ALTER SESSION SET CURRENT_SCHEMA = {name}"))?
        .execute()?;
    Ok(())
}

/// 只读事务开始前几秒内改过结构的表读不出来（ORA-01466），当前模式里有这样的表时等一会儿再开始。
fn settle_ddl(c: &Conn) -> client::Result<()> {
    let sql = "SELECT 1 FROM all_objects WHERE owner = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') \
               AND object_type IN ('TABLE', 'TABLE PARTITION') AND last_ddl_time > SYSDATE - 5 / 86400 AND ROWNUM = 1";
    for _ in 0..12 {
        if c.query(sql, &[])?.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Ok(())
}

/// 会话的 SID 和所在的实例。
fn session_id(c: &Conn) -> Option<(u64, u64)> {
    let rows = c
        .query(
            "SELECT SYS_CONTEXT('USERENV', 'SID'), SYS_CONTEXT('USERENV', 'INSTANCE') FROM dual",
            &[],
        )
        .ok()?;
    let r = rows.first()?;
    Some((meta::num(r, 0)?, meta::num(r, 1)?))
}

fn current_schema(c: &Conn) -> client::Result<String> {
    Ok(c.query(
        "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual",
        &[],
    )?
    .into_iter()
    .next()
    .and_then(|r| r.into_iter().next().flatten())
    .unwrap_or_default())
}

#[async_trait]
impl Session for OracleSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.manual)
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        const K: super::DbKind = super::DbKind::Oracle;
        let effect = tx_effect(sql, K);
        let first = first_keyword(sql, K);
        match (effect, first.as_str()) {
            // 没有释放保存点的语句，重名的保存点会覆盖旧的，不用释放。
            (_, "RELEASE") => {
                sink.done(None).await;
                return Ok(());
            }
            (Some(Tx::End), "COMMIT" | "ROLLBACK") => {
                let commit = first == "COMMIT";
                self.with(move |c| if commit { c.commit() } else { c.rollback() })
                    .await?;
                self.manual = false;
                sink.done(None).await;
                return Ok(());
            }
            (Some(Tx::Begin), _) => {
                // 只读连接上开始的事务也是只读的。
                let sql = if self.read_only {
                    "SET TRANSACTION READ ONLY".to_string()
                } else {
                    normalize(sql)
                };
                let read_only = sql.to_ascii_uppercase().contains("READ ONLY");
                self.with(move |c| {
                    if read_only {
                        settle_ddl(c)?;
                    }
                    c.prepare(&sql)?.execute().map(|_| ())
                })
                .await?;
                self.manual = true;
                sink.done(None).await;
                return Ok(());
            }
            _ => {}
        }
        let query = matches!(first.as_str(), "SELECT" | "WITH");
        let output = sink.wants_messages();
        let request = Request {
            sql: normalize(sql),
            bin_limit: sink.binary_limit(),
            auto: !self.manual,
            output,
            enable: output && !self.output,
            guard: self.guard_reads && query && !self.manual,
            source: if query && sink.wants_source() {
                single_table(sql).map(|t| (t, self.schema.clone()))
            } else {
                None
            },
        };
        self.output |= output;
        let sent = request.sql.clone();
        let shared = self.shared.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (tx, mut rx) = mpsc::channel::<Event>(4);
        let running = self.running.clone();
        let _guard = running.begin();
        let abandon = running.abandon.notified();
        tokio::pin!(abandon);
        let worker = tokio::task::spawn_blocking(move || {
            let _busy = shared.busy.lock().unwrap_or_else(|e| e.into_inner());
            run(&shared, &request, &tx, &worker_stop)
        });
        let mut skip = false;
        loop {
            let ev = tokio::select! {
                ev = rx.recv() => ev,
                _ = &mut abandon => {
                    // 执行语句的线程还在等服务器，由它在结束时回滚并断开。
                    self.shared.abandoned.store(true, Ordering::SeqCst);
                    stop.store(true, Ordering::Relaxed);
                    self.closed = true;
                    self.manual = false;
                    return Err(unresponsive());
                }
            };
            let Some(ev) = ev else {
                break;
            };
            match ev {
                Event::Columns(c) => {
                    skip = false;
                    sink.columns(c).await;
                }
                Event::Rows(_) if skip => {}
                Event::Rows(r) => {
                    if !sink.rows(r).await {
                        skip = true;
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                Event::Message(m) => sink.message(m).await,
                Event::Done(a) => sink.done(a).await,
            }
        }
        let r = worker
            .await
            .map_err(join_error)?
            .map_err(|e| convert(e, &sent));
        // DDL 不论成败都已经提交了前面的修改。
        if effect == Some(Tx::End) {
            self.manual = false;
        }
        self.note(&r);
        r
    }

    async fn ping(&mut self) -> DbResult<()> {
        self.with(|c| c.ping()).await
    }

    async fn use_database(&mut self, database: &str) -> DbResult<()> {
        let name = database.to_string();
        self.with(move |c| set_schema(c, &name)).await?;
        self.schema = database.to_string();
        Ok(())
    }

    async fn current_database(&mut self) -> DbResult<String> {
        self.schema = self.with(current_schema).await?;
        Ok(self.schema.clone())
    }

    async fn server_version(&mut self) -> DbResult<String> {
        Ok(self.version.clone())
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        self.with(meta::schemas).await
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn objects(&mut self, database: &str, _schema: &str) -> DbResult<Vec<DbObject>> {
        let owner = database.to_string();
        self.with(move |c| meta::objects(c, &owner)).await
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        self.with(meta::relations).await
    }

    async fn table_stats(&mut self, database: &str, _schema: &str) -> DbResult<Vec<TableStat>> {
        let owner = database.to_string();
        self.with(move |c| meta::table_stats(c, &owner, None)).await
    }

    async fn table_stat(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        let (owner, table) = (database.to_string(), table.to_string());
        self.with(move |c| Ok(meta::table_stats(c, &owner, Some(&table))?.pop()))
            .await
    }

    async fn database_info(&mut self, database: &str, _schema: &str) -> DbResult<DatabaseInfo> {
        let owner = database.to_string();
        self.with(move |c| meta::schema_info(c, &owner)).await
    }

    async fn ddl(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let (owner, obj, major) = (database.to_string(), obj.clone(), self.major);
        self.with(move |c| meta::ddl(c, major, &owner, &obj)).await
    }

    async fn ddls(
        &mut self,
        database: &str,
        _schema: &str,
        objs: &[ObjRef],
    ) -> DbResult<Vec<Option<String>>> {
        let (owner, objs, major) = (database.to_string(), objs.to_vec(), self.major);
        self.with(move |c| {
            let is_view = |o: &&ObjRef| o.kind == super::ObjectKind::View;
            let mut views = if objs.iter().filter(is_view).count() > 1 {
                meta::view_ddls(c, major, &owner)?
            } else {
                Default::default()
            };
            objs.iter()
                .map(|o| match views.remove(&o.name).filter(|_| is_view(&o)) {
                    Some(sql) => Ok(Some(sql)),
                    None => meta::ddl(c, major, &owner, o),
                })
                .collect()
        })
        .await
    }

    async fn columns(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let (owner, table, major) = (database.to_string(), table.to_string(), self.major);
        self.with(move |c| meta::columns(c, major, &owner, &table))
            .await
    }

    async fn unique_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let (owner, table) = (database.to_string(), table.to_string());
        self.with(move |c| meta::unique_keys(c, &owner, &table))
            .await
    }

    async fn table_def(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        let (owner, table, major) = (database.to_string(), table.to_string(), self.major);
        self.with(move |c| Ok(meta::table_defs(c, major, &owner, Some(&table))?.remove(&table)))
            .await
    }

    /// 多张表时整个模式一起读，分批会重复读。
    fn read_batch(&self) -> usize {
        usize::MAX
    }

    async fn table_defs(
        &mut self,
        database: &str,
        _schema: &str,
        tables: &[String],
    ) -> DbResult<Vec<TableDef>> {
        let (owner, tables, major) = (database.to_string(), tables.to_vec(), self.major);
        self.with(move |c| {
            // 数据字典一次读一张表很慢，多张表时整个模式一起读。
            let mut all = match tables.as_slice() {
                [] => return Ok(Vec::new()),
                [one] => meta::table_defs(c, major, &owner, Some(one))?,
                _ => meta::table_defs(c, major, &owner, None)?,
            };
            Ok(tables.iter().filter_map(|t| all.remove(t)).collect())
        })
        .await
    }

    async fn foreign_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        let (owner, table) = (database.to_string(), table.to_string());
        self.with(move |c| Ok(meta::foreign_keys(c, &owner, Some(&table))?.remove(&table)))
            .await
            .map(Option::unwrap_or_default)
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        Ok(meta::design_info(self.major))
    }

    async fn view_def(
        &mut self,
        database: &str,
        _schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let (owner, view) = (database.to_string(), view.to_string());
        self.with(move |c| meta::view_def(c, &owner, &view)).await
    }

    /// 例程只能查看，不能编辑和执行。
    async fn routine_def(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        let (owner, obj) = (database.to_string(), obj.clone());
        self.with(move |c| meta::routine_def(c, &owner, &obj)).await
    }

    async fn unit_errors(&mut self, database: &str, obj: &ObjRef) -> DbResult<Vec<UnitError>> {
        let (owner, obj) = (database.to_string(), obj.clone());
        self.with(move |c| meta::unit_errors(c, &owner, &obj)).await
    }

    async fn sequence_def(
        &mut self,
        database: &str,
        _schema: &str,
        name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        let (owner, name, major) = (database.to_string(), name.to_string(), self.major);
        self.with(move |c| meta::sequence_def(c, major, &owner, &name))
            .await
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        let r = self.with(meta::sessions).await;
        need(
            r,
            "SELECT ON SYS.V_$SESSION, SELECT ON SYS.V_$SQL (SELECT_CATALOG_ROLE)",
        )
    }

    async fn kill(&mut self, id: &str, query_only: bool) -> DbResult<()> {
        let parts: Vec<&str> = id.split(',').map(str::trim).collect();
        let [sid, serial] = parts[..] else {
            return Err(DbError::new(format!("invalid session id: {id}")));
        };
        let (sid, serial) = (super::process_id(sid)?, super::process_id(serial)?);
        if query_only && self.major < 18 {
            let version = self.version.clone();
            return Err(DbError::new("unsupported").because(msg!(
                "err.oracle.cancelVersion",
                "Oracle 18c 及以上才能只中断语句，当前版本是 {version}，可以改为结束会话",
                version
            )));
        }
        let sql = if query_only {
            format!("ALTER SYSTEM CANCEL SQL '{sid}, {serial}'")
        } else {
            format!("ALTER SYSTEM KILL SESSION '{sid},{serial}' IMMEDIATE")
        };
        let r = self
            .with(move |c| match c.prepare(&sql)?.execute() {
                // 会话已标记为要结束，等它自己退出。
                Err(e) if e.code == 31 => Ok(()),
                r => r.map(|_| ()),
            })
            .await;
        need(r, "ALTER SYSTEM")
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        let r = self.with(move |c| meta::variables(c, status)).await;
        need(
            r,
            if status {
                "SELECT ON SYS.V_$SYSSTAT (SELECT_CATALOG_ROLE)"
            } else {
                "SELECT ON SYS.V_$PARAMETER (SELECT_CATALOG_ROLE)"
            },
        )
    }

    async fn lint_info(&mut self, database: &str) -> DbResult<LintInfo> {
        let schema = if database.is_empty() {
            self.schema.clone()
        } else {
            database.to_string()
        };
        let version = self.version.clone();
        self.with(move |c| meta::lint_info(c, version, schema))
            .await
    }

    async fn explain(&mut self, sql: &str) -> DbResult<Option<Plan>> {
        const PREFIX: &str = "EXPLAIN PLAN SET STATEMENT_ID = 'rain-data' FOR ";
        let full = format!("{PREFIX}{}", normalize(sql));
        let (text, auto) = (full.clone(), !self.manual);
        let locked = self.read_only && !self.guard_reads;
        let shared = self.shared.clone();
        let r = tokio::task::spawn_blocking(move || {
            let _busy = shared.busy.lock().unwrap_or_else(|e| e.into_inner());
            let c = &shared.conn;
            let read_only = |on: &str| {
                c.prepare(&format!("ALTER SESSION SET READ_ONLY = {on}"))?
                    .execute()
                    .map(|_| ())
            };
            // 执行计划写在会话私有的临时表里，只读会话要先放开；这里只执行固定的语句。
            if locked {
                read_only("FALSE")?;
            }
            let r: client::Result<Vec<PlanNode>> = (|| {
                c.prepare(&text)?.execute()?;
                let nodes = meta::plan_nodes(c)?;
                c.prepare("DELETE FROM plan_table WHERE statement_id = 'rain-data'")?
                    .execute()?;
                Ok(nodes)
            })();
            if auto && !matches!(&r, Err(e) if e.lost()) {
                let _ = c.commit();
            }
            if locked {
                read_only("TRUE")?;
            }
            r
        })
        .await
        .map_err(join_error)?
        .map_err(|e| {
            let mut e = convert(e, &full);
            e.position = e.position.and_then(|p| p.checked_sub(PREFIX.len()));
            e
        });
        self.note(&r);
        let nodes: Vec<PlanNode> = r?;
        Ok(Some(Plan {
            sql: full,
            nodes,
            ..Default::default()
        }))
    }

    async fn user_info(&mut self) -> DbResult<UserInfo> {
        let major = self.major;
        let r = self.with(move |c| users::info(c, major)).await;
        need(r, users::PRIVILEGE)
    }

    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        let r = self.with(users::list).await;
        need(r, users::PRIVILEGE)
    }

    async fn user_def(
        &mut self,
        name: &str,
        _host: &str,
        scope: &str,
    ) -> DbResult<Option<UserDef>> {
        let (name, scope, major) = (name.to_string(), scope.to_string(), self.major);
        let r = self
            .with(move |c| users::load(c, major, &name, &scope))
            .await;
        need(r, users::PRIVILEGE)
    }

    async fn user_script(
        &mut self,
        name: &str,
        _host: &str,
        _scope: &str,
    ) -> DbResult<Option<Vec<String>>> {
        let (name, major) = (name.to_string(), self.major);
        let r = self.with(move |c| users::script(c, major, &name)).await;
        need(r, users::PRIVILEGE)
    }

    async fn owned_objects(&mut self, name: &str) -> DbResult<Vec<String>> {
        let name = name.to_string();
        let r = self.with(move |c| users::owned(c, &name)).await;
        need(r, users::PRIVILEGE)
    }

    async fn job_info(&mut self) -> DbResult<JobInfo> {
        self.with(jobs::info).await
    }

    async fn jobs(&mut self) -> DbResult<Vec<JobItem>> {
        self.with(jobs::list).await
    }

    async fn job(&mut self, owner: &str, name: &str) -> DbResult<Option<JobDetail>> {
        let (owner, name) = (owner.to_string(), name.to_string());
        self.with(move |c| jobs::load(c, &owner, &name)).await
    }

    async fn job_runs(&mut self, owner: &str, name: &str) -> DbResult<Vec<JobRun>> {
        let (owner, name) = (owner.to_string(), name.to_string());
        self.with(move |c| jobs::runs(c, &owner, &name)).await
    }

    async fn containers(&mut self) -> DbResult<Vec<Pdb>> {
        let r = self.with(meta::pdbs).await;
        need(
            r,
            "SELECT ON SYS.V_$PDBS, SELECT ON SYS.V_$ACTIVE_SERVICES (SELECT_CATALOG_ROLE)",
        )
    }

    async fn close(self: Box<Self>) {
        // 断开要和服务器交互，不占用异步线程。
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!((major("23.26.4.0.0"), major("")), (23, 0));
        assert!(valid_name("orcl.example.com"));
        assert!(!valid_name("a)(HOST=b"));
        assert!(!valid_name("a b"));
    }

    #[test]
    fn statement_ends() {
        assert_eq!(normalize("SELECT 1 FROM dual ;\n"), "SELECT 1 FROM dual");
        assert_eq!(normalize("SELECT 1 FROM dual\n/"), "SELECT 1 FROM dual");
        assert_eq!(normalize("BEGIN NULL; END"), "BEGIN NULL; END;");
        assert_eq!(normalize("BEGIN NULL; END;\n/\n"), "BEGIN NULL; END;");
        assert_eq!(
            normalize("CREATE FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END f"),
            "CREATE FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END f;"
        );
        assert_eq!(
            normalize("CREATE TRIGGER t BEFORE INSERT ON a CALL p"),
            "CREATE TRIGGER t BEFORE INSERT ON a CALL p"
        );
    }

    #[test]
    fn error_positions() {
        let err = |code, message: &str, offset| client::Error {
            code,
            message: message.into(),
            offset,
        };
        assert_eq!(position(&err(904, "ORA-00904", 9), "SELECT '中文"), Some(8));
        assert_eq!(position(&err(1, "ORA-00001", 0), "INSERT"), None);
        assert_eq!(position(&err(900, "ORA-00900", 0), "x"), Some(0));
        assert_eq!(
            position(
                &err(6550, "ORA-06550: line 2, column 3:\nPLS-00201", 0),
                "BEGIN\n  x := 1;\nEND;"
            ),
            Some(8)
        );
    }
}
