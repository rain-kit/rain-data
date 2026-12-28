//! 达梦（DM8）：模式当作数据库这一层，切换用 `SET SCHEMA`。驱动在 `crates/dm`。
//!
//! 是否自动提交是每次请求带的开关。平时打开；执行 `SET TRANSACTION` 后关闭，
//! 直到提交、回滚或执行 DDL（隐式提交），和 Oracle 的会话一样。

mod meta;
mod users;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;
use dm::{CertError, Connection, GmOptions, Reply, Tls, TlsOptions, Value, Verify};
use tokio::net::TcpStream;
use tokio::sync::Notify;

use super::explain::{Plan, PlanNode};
use super::postgres::tls_connector;
use super::{
    Canceller, Cell, Collect, Column, ColumnInfo, ColumnSource, ConnectOptions, DatabaseInfo,
    DbError, DbKind, DbObject, DbResult, Grid, LintInfo, ObjRef, Relation, ResultSink, Session,
    SslMode, TableStat, Variable, query_scalar, query_strings, read_pem,
};
use crate::core::schema::{
    DesignInfo, ForeignKeyDef, RoutineDef, SequenceDef, TableDef, UnitError, UserDef, UserInfo,
    UserItem, ViewDef,
};
use crate::core::sql::classify::{Tx, first_keyword, tx_effect};
use crate::i18n::Msg;

/// 系统自带的模式。SYSDBA 常被直接拿来建表，不算在内。
pub const SYSTEM_SCHEMAS: &[&str] = &["CTISYS", "SYS", "SYSAUDITOR", "SYSSSO"];

/// 没有执行这个过程或查询这个对象的权限。
const DENIED: [i32; 5] = [-5504, -5598, -5669, -5567, -5730];

/// 一行元数据。
type Row = Vec<Option<String>>;

fn convert(e: dm::Error, sql: &str) -> DbError {
    let lost = e.is_fatal();
    let message = e.to_string();
    let err = DbError {
        position: match &e {
            dm::Error::Server { message, .. } => position(message, sql),
            _ => None,
        },
        connection_lost: lost,
        ..DbError::new(message)
    };
    match e {
        dm::Error::TlsUnavailable => {
            err.because(msg!("err.dameng.noSsl", "服务器没有打开 SSL，不能加密连接"))
        }
        dm::Error::TlsRequired => err.because(msg!(
            "err.dameng.sslRequired",
            "服务器要求加密连接，请在 SSL 页里打开"
        )),
        dm::Error::Unmappable => err.because(msg!(
            "err.dameng.unmappable",
            "语句里有服务器字符集表示不了的字符"
        )),
        dm::Error::Cert(e) => err.because(cert_reason(&e)),
        dm::Error::Alert(_) => err.because(msg!(
            "err.dameng.gmAlert",
            "服务器拒绝了国密 SSL 连接，请检查证书设置"
        )),
        _ => err,
    }
}

/// 国密 SSL 的证书或私钥哪里不对。
fn cert_reason(e: &CertError) -> Msg {
    match e {
        CertError::NoCa => msg!(
            "err.dameng.gmNoCa",
            "服务器使用国密 SSL，校验证书时要在 SSL 页里选择 CA 证书"
        ),
        CertError::Untrusted => msg!(
            "err.dameng.gmUntrusted",
            "服务器的国密证书不是由所选的 CA 签发的"
        ),
        CertError::Expired => msg!("err.dameng.gmExpired", "服务器的国密证书已过期或还没有生效"),
        CertError::Host(h) => msg!(
            "err.dameng.gmHost",
            "服务器的国密证书和主机名 {host} 不一致",
            host = h
        ),
        CertError::ClientRequired => msg!(
            "err.dameng.gmClient",
            "服务器要求客户端证书，请在 SSL 页里选择国密的客户端证书和私钥"
        ),
        CertError::File(_) => msg!("err.dameng.gmCertFile", "国密证书文件不能使用"),
        CertError::Key(_) => msg!("err.dameng.gmKeyFile", "国密私钥文件不能使用"),
        CertError::Password => msg!("err.dameng.gmKeyPassword", "国密私钥的密码不对"),
        CertError::Mismatch => msg!("err.dameng.gmMismatch", "国密的客户端证书和私钥不是一对"),
    }
}

/// 包体或类型体编译出错；头出错是 -3327。
const BODY_ERROR: i32 = -3328;

/// 错误码：消息开头方括号里的数字。
fn code(e: &DbError) -> Option<i32> {
    e.message.strip_prefix('[')?.split(']').next()?.parse().ok()
}

fn denied(e: &DbError) -> bool {
    code(e).is_some_and(|c| DENIED.contains(&c))
}

/// 出错位置（字符偏移）。消息里只有行号可靠，如 `第 3 行, 第 20 列[x]附近出现错误`、
/// `第1 行附近出现错误:\n无效的列名[X]`：在这一行里找方括号里的记号，找不到时指向行首。
pub(crate) fn position(message: &str, sql: &str) -> Option<usize> {
    // 开头的错误码不是位置。
    let message = match message.trim_start().strip_prefix("[-") {
        Some(rest) => rest.split_once(']')?.1,
        None => message,
    };
    let mut nums = message
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty());
    let head = message.trim_start();
    let line: usize = if head.starts_with('第') || head.to_ascii_lowercase().contains("line") {
        nums.next()?.parse().ok()?
    } else {
        return None;
    };
    let text = sql.split('\n').nth(line.checked_sub(1)?)?;
    let before: usize = sql
        .split('\n')
        .take(line - 1)
        .map(|l| l.chars().count() + 1)
        .sum();
    // 方括号里也可能是另一个错误码。
    let token = message
        .split('[')
        .skip(1)
        .filter_map(|r| Some(r.split_once(']')?.0.trim()))
        .find(|t| !t.is_empty() && !(t.starts_with('-') && t[1..].parse::<u32>().is_ok()));
    let found = token.and_then(|t| {
        // 对象名会带上模式名，语句里不一定写了。
        let (text, t) = (text.to_lowercase(), t.to_lowercase());
        find_word(&text, &t).or_else(|| find_word(&text, t.rsplit('.').next()?))
    });
    let at = match found {
        Some(i) => i,
        None => text.chars().take_while(|c| c.is_whitespace()).count(),
    };
    Some(before + at)
}

/// 整词出现的位置（字符），没有整词时取第一次出现。
fn find_word(text: &str, word: &str) -> Option<usize> {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let whole = text.match_indices(word).find(|(i, _)| {
        !part(text[..*i].chars().next_back()) && !part(text[i + word.len()..].chars().next())
    });
    let (i, _) = whole.or_else(|| text.match_indices(word).next())?;
    Some(text[..i].chars().count())
}

/// 去掉结尾单独一行的 `/`，出错位置不变。结尾有没有分号都能执行。
fn normalize(sql: &str) -> &str {
    let s = sql.trim_end();
    match s.strip_suffix('/') {
        Some(rest) if rest.trim_end_matches([' ', '\t']).ends_with('\n') => rest.trim_end(),
        _ => s,
    }
}

/// 正在执行的请求，取消时用。
#[derive(Default)]
struct Running {
    /// 每执行一条语句加一，空闲时为 0，避免取消到下一条语句。
    current: AtomicU64,
    next: AtomicU64,
    /// 要求停止，分批读取时据此不再读下一批。
    stop: AtomicBool,
    /// 没有权限取消时，直接放弃等待，断开连接。
    abandon: Notify,
}

struct Guard(Arc<Running>);

impl Running {
    fn begin(self: &Arc<Self>) -> Guard {
        self.stop.store(false, Ordering::SeqCst);
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.current.store(n, Ordering::SeqCst);
        Guard(self.clone())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.current.store(0, Ordering::SeqCst);
    }
}

struct DmCanceller {
    opts: ConnectOptions,
    session: Option<i64>,
    running: Arc<Running>,
}

#[async_trait]
impl Canceller for DmCanceller {
    /// 另开一条连接调用 SP_CANCEL_SESSION_OPERATION，会话保留。
    /// 它只有 DBA 能执行，没有权限时断开正在执行的会话，服务器会跟着停下并回滚。
    async fn cancel(&self) -> DbResult<()> {
        let n = self.running.current.load(Ordering::SeqCst);
        if n == 0 {
            return Ok(());
        }
        self.running.stop.store(true, Ordering::SeqCst);
        let r = async {
            let id = self
                .session
                .ok_or_else(|| DbError::new("unknown session id"))?;
            let mut c = open(&self.opts, false).await?;
            let r = if self.running.current.load(Ordering::SeqCst) == n {
                c.execute(&format!("SP_CANCEL_SESSION_OPERATION({id})"))
                    .await
                    .map(|_| ())
                    .map_err(|e| convert(e, ""))
            } else {
                Ok(())
            };
            c.close().await;
            r
        }
        .await;
        if r.is_err() && self.running.current.load(Ordering::SeqCst) == n {
            self.running.abandon.notify_waiters();
        }
        Ok(())
    }
}

/// 连接服务器并登录。
async fn open(o: &ConnectOptions, read_only: bool) -> DbResult<Connection> {
    let tcp = TcpStream::connect((o.host.as_str(), o.port))
        .await
        .map_err(|e| DbError::lost(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    // 国密证书在普通 SSL 里不能用，服务器用普通 SSL 时才报这个错误。
    let (connector, tls_error) = match o.ssl.mode {
        SslMode::Disable => (None, None),
        _ => match tls_connector(&o.ssl) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        },
    };
    let tls = match o.ssl.mode {
        SslMode::Disable => Tls::Off,
        mode => {
            let t = TlsOptions {
                connector,
                gm: gm_options(o)?,
            };
            if mode == SslMode::Prefer {
                Tls::Prefer(t)
            } else {
                Tls::Require(t)
            }
        }
    };
    Connection::open(
        tcp,
        &dm::Options {
            user: o.user.clone(),
            password: o.password.clone(),
            read_only,
            compress: false,
            tls,
            app_name: "Rain Data".into(),
            host_name: String::new(),
        },
    )
    .await
    .map_err(|e| match (e, tls_error) {
        (dm::Error::TlsConfig, Some(t)) => t,
        (e, _) => convert(e, ""),
    })
}

/// 国密 SSL 的设置。客户端证书只支持 PEM。
fn gm_options(o: &ConnectOptions) -> DbResult<GmOptions> {
    let text =
        |path: &str| Ok::<_, DbError>(String::from_utf8_lossy(&read_pem(path)?).into_owned());
    let s = &o.ssl;
    Ok(GmOptions {
        host: o.tls_host().to_string(),
        verify: match s.mode {
            SslMode::VerifyCa => Verify::Ca,
            SslMode::VerifyFull => Verify::Full,
            _ => Verify::None,
        },
        ca: (!s.ca_file.is_empty())
            .then(|| text(&s.ca_file))
            .transpose()?,
        client: if s.cert_file.is_empty() || s.key_file.is_empty() || s.pkcs12() {
            None
        } else {
            Some((text(&s.cert_file)?, text(&s.key_file)?, s.password.clone()))
        },
    })
}

pub struct DmSession {
    conn: Connection,
    running: Arc<Running>,
    canceller: Arc<DmCanceller>,
    /// 执行了 SET TRANSACTION，之后的语句不自动提交。
    manual: bool,
    /// 当前模式。
    schema: String,
    /// 已经打开 DBMS_OUTPUT。
    output: bool,
    closed: bool,
    /// 能不能查系统表，普通用户不能。
    system: Option<bool>,
}

impl DmSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let conn = open(o, o.read_only).await?;
        let running = Arc::new(Running::default());
        let mut s = DmSession {
            canceller: Arc::new(DmCanceller {
                opts: o.clone(),
                session: conn.session_id(),
                running: running.clone(),
            }),
            running,
            manual: false,
            schema: conn.schema().to_string(),
            output: false,
            closed: false,
            system: None,
            conn,
        };
        if !o.database.is_empty() {
            s.use_database(&o.database).await?;
        } else if s.schema.is_empty() {
            s.current_database().await?;
        }
        Ok(s)
    }

    /// 发一次请求并等待。要求停止又没有权限取消时放弃等待，连接作废。
    async fn request<T>(
        &mut self,
        sql: &str,
        f: impl AsyncFnOnce(&mut Connection) -> dm::Result<T>,
    ) -> DbResult<T> {
        let running = self.running.clone();
        let abandon = running.abandon.notified();
        let r = tokio::select! {
            r = f(&mut self.conn) => r.map_err(|e| convert(e, sql)),
            _ = abandon => Err(DbError::lost("canceled").because(msg!(
                "err.dameng.cancelDisconnected",
                "已停止。当前用户没有权限只中断语句，连接已断开，没有提交的修改已回滚；授予 DBA 角色后可以保留连接"
            ))),
        };
        if self.conn.is_broken() || r.as_ref().is_err_and(|e| e.connection_lost) {
            self.closed = true;
            self.manual = false;
        }
        r
    }

    /// 执行一条语句并把结果交给 sink。
    async fn run(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let running = self.running.clone();
        let _guard = running.begin();
        if sink.wants_messages() && !self.output {
            self.output = true;
            // 没有权限使用时没有输出，不影响执行。
            let r = self
                .request("", async |c| {
                    c.execute("CALL DBMS_OUTPUT.ENABLE(NULL)").await
                })
                .await;
            if let Err(e) = r
                && e.connection_lost
            {
                return Err(e);
            }
        }
        self.conn.set_auto_commit(!self.manual);
        let mut next = Some(self.request(sql, async |c| c.execute(sql).await).await?);
        while let Some(reply) = next.take() {
            self.result(&reply, sink).await?;
            if reply.sql_type == dm::SQL_BLOCK && !running.stop.load(Ordering::SeqCst) {
                next = self
                    .request(sql, async |c| c.next_result().await)
                    .await?
                    // 没有结果集的语句块已经报过完成。
                    .filter(|r| !r.columns.is_empty() || !r.print.is_empty());
            }
        }
        Ok(())
    }

    async fn result(&mut self, r: &Reply, sink: &mut dyn ResultSink) -> DbResult<()> {
        if !r.print.trim().is_empty() {
            sink.message(r.print.trim_end().to_string()).await;
        }
        if let Some(plan) = &r.plan {
            sink.columns(vec![Column {
                name: "PLAN".into(),
                ..Default::default()
            }])
            .await;
            let lines = plan
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .map(|l| vec![Cell::Text(l.to_string())]);
            sink.rows(lines.collect()).await;
            sink.done(None).await;
            return Ok(());
        }
        if r.columns.is_empty() {
            let dml = matches!(
                r.sql_type,
                dm::SQL_INSERT | dm::SQL_DELETE | dm::SQL_UPDATE | dm::SQL_MERGE
            );
            sink.done(r.affected.filter(|_| dml)).await;
            return Ok(());
        }
        let limit = sink.binary_limit();
        sink.columns(r.columns.iter().map(column).collect()).await;
        let running = self.running.clone();
        while !running.stop.load(Ordering::SeqCst) {
            let rows = self
                .request("", async |c| c.fetch(limit).await)
                .await?
                .into_iter()
                .map(|r| r.into_iter().map(|v| cell(v, limit)).collect())
                .collect::<Vec<_>>();
            if rows.is_empty() || !sink.rows(rows).await {
                break;
            }
        }
        sink.done(None).await;
        Ok(())
    }

    /// 元数据查询的全部行。
    async fn rows(&mut self, sql: &str) -> DbResult<Vec<Row>> {
        query_strings(self, sql).await
    }

    /// 能不能查系统表（SYSOBJECTS 等），只查一次。
    async fn system(&mut self) -> DbResult<bool> {
        if let Some(v) = self.system {
            return Ok(v);
        }
        let v = match self.rows("SELECT ID FROM SYSOBJECTS LIMIT 1").await {
            Ok(_) => true,
            Err(e) if denied(&e) => false,
            Err(e) => return Err(e),
        };
        self.system = Some(v);
        Ok(v)
    }
}

fn column(c: &dm::Column) -> Column {
    Column {
        name: c.name.clone(),
        type_name: c.type_name.clone(),
        numeric: matches!(
            c.col_type,
            dm::TINYINT | dm::SMALLINT | dm::INT | dm::BIGINT | dm::DECIMAL | dm::REAL | dm::DOUBLE
        ),
        source: (!c.table.is_empty() && !c.base_name.is_empty()).then(|| ColumnSource {
            database: c.schema.clone(),
            schema: String::new(),
            table: c.table.clone(),
            column: c.base_name.clone(),
        }),
    }
}

fn cell(v: Value, limit: usize) -> Cell {
    match v {
        Value::Null => Cell::Null,
        Value::Text(s) => Cell::Text(s),
        Value::Bytes { data, len } => match Cell::bin_upto(&data, limit) {
            Cell::Bin { hex, .. } => Cell::Bin { hex, len },
            c => c,
        },
    }
}

#[async_trait]
impl Session for DmSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed || self.conn.is_broken()
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.manual)
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        const K: DbKind = DbKind::Dameng;
        let effect = tx_effect(sql, K);
        let first = first_keyword(sql, K);
        match (effect, first.as_str()) {
            (Some(Tx::End), "COMMIT" | "ROLLBACK") => {
                let commit = first == "COMMIT";
                self.request("", async |c| {
                    if commit {
                        c.commit().await
                    } else {
                        c.rollback().await
                    }
                })
                .await?;
                self.manual = false;
                sink.done(None).await;
                return Ok(());
            }
            (Some(Tx::Begin), _) => {
                self.conn.set_auto_commit(false);
                let text = normalize(sql);
                self.request(text, async |c| c.execute(text).await).await?;
                self.manual = true;
                sink.done(None).await;
                return Ok(());
            }
            _ => {}
        }
        let was = self.manual && self.conn.in_transaction();
        let r = self.run(normalize(sql), sink).await;
        // DDL 不论成败都已经提交了前面的修改；死锁等错误会回滚整个事务。
        let rolled_back = r.is_err() && was && !self.conn.in_transaction();
        if effect == Some(Tx::End) || rolled_back {
            self.manual = false;
        }
        if first == "SET" && r.is_ok() {
            self.schema = self.conn.schema().to_string();
        }
        r
    }

    async fn use_database(&mut self, database: &str) -> DbResult<()> {
        let sql = format!("SET SCHEMA {}", DbKind::Dameng.quote_ident(database));
        self.execute(&sql, &mut Collect::with_limit(1)).await?;
        self.schema = database.to_string();
        Ok(())
    }

    async fn current_database(&mut self) -> DbResult<String> {
        self.schema = query_scalar(self, "SELECT SF_GET_SCHEMA_NAME_BY_ID(CURRENT_SCHID)").await?;
        Ok(self.schema.clone())
    }

    async fn server_version(&mut self) -> DbResult<String> {
        // 加密名称写错时服务器会换成别的算法，所以显示实际用的。
        let c = &self.conn;
        let mut used = Vec::new();
        match c.gm_suite() {
            Some(s) => used.push(format!("TLCP {s}")),
            None if c.is_tls() => used.push("TLS".into()),
            None => {}
        }
        used.extend(c.cipher().map(str::to_string));
        Ok(if used.is_empty() {
            c.version().to_string()
        } else {
            format!("{} ({})", c.version(), used.join(", "))
        })
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        self.schema_names().await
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
        self.schema_info(database).await
    }

    async fn ddl(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        self.object_ddl(database, obj).await
    }

    async fn columns(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        self.column_infos(database, table).await
    }

    async fn unique_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        self.load_unique_keys(database, table).await
    }

    async fn table_def(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        Ok(self.load_tables(database, Some(table)).await?.remove(table))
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
        let mut all = match tables {
            [] => return Ok(Vec::new()),
            [one] => self.load_tables(database, Some(one)).await?,
            _ => self.load_tables(database, None).await?,
        };
        Ok(tables.iter().filter_map(|t| all.remove(t)).collect())
    }

    async fn foreign_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        self.load_foreign_keys(database, table).await
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        Ok(meta::design_info())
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
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        self.load_routine(database, obj).await
    }

    async fn unit_errors(&mut self, database: &str, obj: &ObjRef) -> DbResult<Vec<UnitError>> {
        self.compile(database, obj).await
    }

    async fn sequence_def(
        &mut self,
        database: &str,
        _schema: &str,
        name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        self.load_sequence(database, name).await
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        self.load_sessions().await
    }

    async fn kill(&mut self, id: &str, query_only: bool) -> DbResult<()> {
        let id = super::process_id(id.trim())?;
        let name = if query_only {
            "SP_CANCEL_SESSION_OPERATION"
        } else {
            "SP_CLOSE_SESSION"
        };
        let r = self
            .run(&format!("CALL {name}({id})"), &mut Collect::default())
            .await;
        users::need(r, "DBA")
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        self.load_variables(status).await
    }

    async fn user_info(&mut self) -> DbResult<UserInfo> {
        let r = self.load_user_info().await;
        users::need(r, users::DICTIONARY)
    }

    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        let r = self.load_users().await;
        users::need(r, users::DICTIONARY)
    }

    async fn user_def(
        &mut self,
        name: &str,
        _host: &str,
        _scope: &str,
    ) -> DbResult<Option<UserDef>> {
        let r = self.load_user(name).await;
        users::need(r, users::DICTIONARY)
    }

    async fn user_script(
        &mut self,
        name: &str,
        _host: &str,
        _scope: &str,
    ) -> DbResult<Option<Vec<String>>> {
        let r = self.load_user_script(name).await;
        users::need(r, users::DICTIONARY)
    }

    async fn owned_objects(&mut self, name: &str) -> DbResult<Vec<String>> {
        let r = self.load_owned(name).await;
        users::need(r, users::DICTIONARY)
    }

    async fn lint_info(&mut self, database: &str) -> DbResult<LintInfo> {
        self.load_lint(database).await
    }

    async fn explain(&mut self, sql: &str) -> DbResult<Option<Plan>> {
        const PREFIX: &str = "EXPLAIN FOR ";
        let text = normalize(sql).trim_end_matches(';').to_string();
        let full = format!("{PREFIX}{text}");
        let mut c = Collect::default();
        self.run(&full, &mut c).await.map_err(|mut e| {
            e.position = e.position.and_then(|p| p.checked_sub(PREFIX.len()));
            e
        })?;
        let nodes = plan_nodes(&c);
        Ok(Some(Plan {
            sql: full,
            nodes,
            ..Default::default()
        }))
    }

    async fn close(self: Box<Self>) {
        self.conn.close().await;
    }
}

/// `EXPLAIN FOR` 的结果按 LEVEL_ID 缩进，组成树。
fn plan_nodes(c: &Collect) -> Vec<PlanNode> {
    const DETAILS: [&str; 8] = [
        "BYTES",
        "CPU_COST",
        "IO_COST",
        "SCAN_TYPE",
        "SCAN_RANGE",
        "FILTER",
        "JOIN_COND",
        "ADVICE_INFO",
    ];
    let at = |name: &str| c.columns.iter().position(|x| x.name == name);
    let get = |r: &[Cell], name: &str| {
        at(name)
            .and_then(|i| r.get(i)?.as_text())
            .filter(|v| *v != "NULL")
            .unwrap_or_default()
            .to_string()
    };
    // 栈里是从根到当前节点的一条路径。
    let mut stack: Vec<(usize, PlanNode)> = Vec::new();
    let mut roots = Vec::new();
    fn pop(stack: &mut Vec<(usize, PlanNode)>, roots: &mut Vec<PlanNode>) {
        if let Some((_, n)) = stack.pop() {
            match stack.last_mut() {
                Some((_, p)) => p.children.push(n),
                None => roots.push(n),
            }
        }
    }
    for r in &c.rows {
        let level = get(r, "LEVEL_ID").parse().unwrap_or(0);
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            pop(&mut stack, &mut roots);
        }
        let mut title = get(r, "OPERATION");
        for name in ["TAB_NAME", "IDX_NAME"] {
            let v = get(r, name);
            if !v.is_empty() {
                title.push(' ');
                title.push_str(&v);
            }
        }
        stack.push((
            level,
            PlanNode {
                title,
                cost: get(r, "COST"),
                rows: get(r, "ROW_NUMS"),
                details: DETAILS
                    .iter()
                    .map(|n| (n.to_string(), get(r, n)))
                    .filter(|(_, v)| !v.is_empty())
                    .collect(),
                children: Vec::new(),
            },
        ));
    }
    while !stack.is_empty() {
        pop(&mut stack, &mut roots);
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_positions() {
        let sql = "SELECT id,\n  名称, nope\nFROM t";
        assert_eq!(
            position("第2 行附近出现错误:\n无效的列名[NOPE]", sql),
            Some(17)
        );
        assert_eq!(
            position("第 3 行, 第 20 列[from]附近出现错误: \n语法分析出错", sql),
            Some(22)
        );
        assert_eq!(
            position("第2 行附近出现错误:\n数据类型不匹配", sql),
            Some(13)
        );
        // 表名前会带模式名；`t` 是整词，不是别的词的一部分。
        assert_eq!(
            position("第 3 行附近出现错误:\n无效的表或视图名[S.T]", sql),
            Some(27)
        );
        assert_eq!(position("违反唯一性约束[U1]", sql), None);
        assert_eq!(
            position("[-2120] 第2 行附近出现错误:\n无效的变量名[NOPE]", sql),
            position("第2 行附近出现错误:\n无效的列名[NOPE]", sql)
        );
        assert_eq!(
            position(
                "[-3328] 第2 行附近出现错误[-2207]:无法解析的成员访问表达式[NOPE]\n[-3328]:包/对象[P]主体解析出错",
                sql
            ),
            position("第2 行附近出现错误:\n无效的列名[NOPE]", sql)
        );
        assert_eq!(position("第 9 行附近出现错误", sql), None);
    }

    #[test]
    fn statement_ends() {
        assert_eq!(normalize("BEGIN NULL; END;\n/\n"), "BEGIN NULL; END;");
        assert_eq!(normalize("SELECT 4\n  /2"), "SELECT 4\n  /2");
        assert_eq!(normalize("SELECT 1; "), "SELECT 1;");
        assert_eq!(code(&DbError::new("[-5504] 没有权限")), Some(-5504));
    }

    #[test]
    fn plans() {
        let columns = ["LEVEL_ID", "OPERATION", "TAB_NAME", "COST", "FILTER"];
        let row = |v: [&str; 5]| v.map(|s| Cell::Text(s.into())).to_vec();
        let c = Collect {
            columns: columns
                .map(|n| Column {
                    name: n.into(),
                    ..Default::default()
                })
                .to_vec(),
            rows: vec![
                row(["0", "NSET2", "NULL", "3", "NULL"]),
                row(["1", "JOIN", "NULL", "2", "NULL"]),
                row(["2", "CSCN2", "A", "1", "A.X > 1"]),
                row(["2", "CSCN2", "B", "1", "NULL"]),
            ],
            ..Default::default()
        };
        let n = plan_nodes(&c);
        assert_eq!((n.len(), n[0].title.as_str()), (1, "NSET2"));
        let join = &n[0].children[0];
        assert_eq!(join.children.len(), 2);
        assert_eq!(join.children[0].title, "CSCN2 A");
        assert_eq!(
            join.children[0].details,
            [("FILTER".to_string(), "A.X > 1".to_string())]
        );
    }
}
