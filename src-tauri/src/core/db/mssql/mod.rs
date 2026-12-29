//! SQL Server 和 Azure SQL Database：执行单位是 `GO` 分开的批次，驱动在 `crates/mssql-tds`。
//!
//! 每个数据库单独建会话（Azure SQL Database 不能用 `USE` 切换）。没有会话级的只读，只读连接靠语句分类拦截。
//! 登录时语言固定为 us_english，日期按年月日写都能识别，不受登录名的语言影响。

mod jobs;
mod meta;
mod plan;
mod udt;
mod users;
mod value;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mssql_tds::connection::client_context::{ClientContext, TdsAuthenticationMethod};
use mssql_tds::connection::tds_client::{
    BatchErrorMode, ExecuteOptions, ResultSet, StatementResult, TdsClient,
};
use mssql_tds::connection_provider::tds_connection_provider::TdsConnectionProvider;
use mssql_tds::core::{CancelHandle, EncryptionOptions, EncryptionSetting};
use mssql_tds::error::{Error, SqlErrorInfo};
use mssql_tds::message::login_options::ApplicationIntent;
use serde::{Deserialize, Serialize};

use super::explain::Plan;
use super::{
    BATCH_ROWS, Canceller, Capabilities, Collect, Column, ColumnInfo, ColumnSource, ConnectOptions,
    DatabaseInfo, DbError, DbKind, DbObject, DbResult, Grid, LintInfo, ObjRef, Relation,
    ResultSink, Session, SslMode, TableStat, Variable, query_strings,
};
use crate::core::forward::Forwarder;
use crate::core::schema::{
    DatabaseOptions, DesignInfo, ForeignKeyDef, RoutineDef, SequenceDef, TableDef, UserDef,
    UserInfo, UserItem, ViewDef,
};
use crate::core::sql::job::{JobDetail, JobInfo, JobItem, JobRun};
use crate::core::sql::{classify, tsql};
use crate::util::expand_home;

const K: DbKind = DbKind::Mssql;

/// 取消、停止读取后等服务器确认的秒数，超过时连接作废。
const SETTLE_SECS: u32 = 10;

/// 一行元数据。
type Row = Vec<Option<String>>;

/// 怎么登录。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MssqlAuth {
    /// 登录名和密码。
    #[default]
    Sql,
    /// Windows 身份验证：Windows 上是当前用户，其他系统用 Kerberos 票据。
    Windows,
    /// Microsoft Entra ID，在浏览器里登录。
    EntraInteractive,
    /// Microsoft Entra ID 的服务主体：用户名是应用的客户端 ID，密码是客户端密码。
    EntraPrincipal,
}

impl MssqlAuth {
    pub fn entra(self) -> bool {
        matches!(
            self,
            MssqlAuth::EntraInteractive | MssqlAuth::EntraPrincipal
        )
    }
}

/// SQL Server 连接特有的设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MssqlOptions {
    /// 实例名。没有填端口时向 SQL Server Browser（UDP 1434）查询它的端口。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance: String,
    /// TDS 8.0：先建立 TLS 再通信，一定校验证书（SQL Server 2022 起）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub strict: bool,
    pub auth: MssqlAuth,
    /// Entra ID 的租户（ID 或域名），为空时由登录的账户决定。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tenant: String,
    /// 浏览器登录 Entra ID 用的应用（客户端）ID，为空时用微软驱动的公共应用。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// Windows 身份验证用的服务主体名称，为空时按主机和端口拼出。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub spn: String,
    /// 声明只读取数据，可用性组会转到只读副本。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_intent: bool,
}

impl MssqlOptions {
    pub fn is_default(&self) -> bool {
        *self == MssqlOptions::default()
    }
}

/// 取得 Entra ID 的访问令牌，每次建立会话时调用，由它负责缓存和更新。
#[async_trait]
pub trait TokenSource: Send + Sync {
    async fn token(&self) -> DbResult<String>;
}

fn convert(e: Error, sql: &str) -> DbError {
    match e {
        Error::SqlServerError { diagnostics } => server_error(&diagnostics.errors, sql),
        Error::OperationCancelledError(m) => DbError::new(m),
        e => {
            let lost = matches!(
                e,
                Error::Io(_)
                    | Error::ConnectionError(_)
                    | Error::ConnectionClosed(_)
                    | Error::TlsError(_)
                    | Error::TlsHandshakeError { .. }
                    | Error::TimeoutError(_)
            );
            let reason = match &e {
                Error::TlsHandshakeError { .. } => Some(msg!(
                    "err.mssql.tls",
                    "加密连接没有建立，请检查 SSL 页里的校验方式和 CA 证书"
                )),
                Error::CertificateNotFound { path }
                | Error::InvalidCertificateFormat { path }
                | Error::CertificateFileIoError { path, .. } => Some(msg!(
                    "err.mssql.caFile",
                    "CA 证书文件 {path} 不能使用",
                    path = path.display()
                )),
                _ => None,
            };
            let err = DbError {
                connection_lost: lost,
                ..DbError::new(e.to_string())
            };
            match reason {
                Some(r) => err.because(r),
                None => err,
            }
        }
    }
}

/// 服务器返回的错误，写成 `[错误号] 消息`，在过程里出错时带上过程名和行号。
fn server_error(errors: &[SqlErrorInfo], sql: &str) -> DbError {
    let mut lines = Vec::new();
    for e in errors {
        let mut s = format!("[{}] {}", e.number, e.message.trim_end());
        if let Some(p) = e.proc_name.as_deref().filter(|p| !p.is_empty()) {
            s.push_str(&format!(" ({p}, line {})", e.line_number.unwrap_or(0)));
        }
        lines.push(s);
    }
    // 创建过程、触发器时的语法错误也带着它的名称，行号是批次里的。
    let module = tsql::is_module_sql(sql);
    let position = errors
        .iter()
        .find(|e| module || e.proc_name.as_deref().is_none_or(str::is_empty))
        .and_then(|e| position(&e.message, u32::try_from(e.line_number?).ok()?, sql));
    DbError {
        position,
        ..DbError::new(lines.join("\n"))
    }
}

/// 错误号：消息开头方括号里的数字。
fn code(e: &DbError) -> Option<u32> {
    e.message.strip_prefix('[')?.split(']').next()?.parse().ok()
}

/// 没有执行或查看的权限：229 对象、230 列、297 和 300 服务器或数据库状态、262 数据库、
/// 916 不能进入数据库、15247 过程里检查出没有权限。
fn denied(e: &DbError) -> bool {
    code(e).is_some_and(|c| matches!(c, 229 | 230 | 262 | 297 | 300 | 371 | 916 | 15247))
}

/// 出错位置（字符偏移）。服务器只给出批次里的行号，多行的语句给的是开头那一行：
/// 从这一行起找消息里引号中的名称，找不到时指向行首。
fn position(message: &str, line: u32, sql: &str) -> Option<usize> {
    let start = tsql::line_position(sql, line.max(1))?;
    let rest: String = sql.chars().skip(start).collect::<String>().to_lowercase();
    // Incorrect syntax near 'x'.  Invalid column name 'x'.  Must declare the scalar variable "@x".
    let quoted = |q: char| message.split(q).nth(1).map(str::to_lowercase);
    let token = quoted('\'').or_else(|| quoted('"'));
    let found = token.filter(|t| !t.is_empty()).and_then(|t| {
        find_word(&rest, &t).or_else(|| find_word(&rest, t.rsplit('.').next().unwrap_or(&t)))
    });
    Some(start + found.unwrap_or(0))
}

/// 整词第一次出现的位置（字符）。
fn find_word(text: &str, word: &str) -> Option<usize> {
    let part =
        |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#'));
    let edge = |c: Option<char>| part(c);
    let (first, last) = (word.chars().next(), word.chars().next_back());
    text.match_indices(word)
        .find(|(i, _)| {
            !(edge(first) && part(text[..*i].chars().next_back()))
                && !(edge(last) && part(text[i + word.len()..].chars().next()))
        })
        .map(|(i, _)| text[..i].chars().count())
}

/// 正在执行的请求，取消时用；空闲时为空，不会取消到下一条语句。
#[derive(Default)]
struct Running(Mutex<Option<Arc<CancelHandle>>>);

struct Guard(Arc<Running>);

impl Drop for Guard {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() = None;
    }
}

impl Running {
    fn begin(self: &Arc<Self>) -> (Guard, Arc<CancelHandle>) {
        let mut h = CancelHandle::new();
        h.set_cancel_timeout_secs(SETTLE_SECS);
        let h = Arc::new(h);
        *self.0.lock().unwrap() = Some(h.clone());
        (Guard(self.clone()), h)
    }
}

#[async_trait]
impl Canceller for Running {
    async fn cancel(&self) -> DbResult<()> {
        if let Some(h) = self.0.lock().unwrap().as_ref() {
            h.cancel();
        }
        Ok(())
    }
}

/// 登录前后的各项设置。
async fn context(o: &ConnectOptions) -> DbResult<ClientContext> {
    let host = o.tls_host();
    let mut c = ClientContext::default();
    c.application_name = "Rain Data".into();
    c.library_name = "Rain Data".into();
    c.database = o.database.clone();
    c.connect_timeout = o.connect_timeout.as_secs().max(1) as u32;
    // 断开后由上层重新连接，不在原来的会话上悄悄恢复，否则未提交的修改和临时表丢了也不知道。
    c.connect_retry_count = 0;
    c.ssrp_timeout_ms = 3000;
    if o.mssql.read_intent {
        c.application_intent = ApplicationIntent::ReadOnly;
    }
    let verify = o.ssl.mode.verify();
    c.encryption_options = EncryptionOptions {
        mode: match o.ssl.mode {
            _ if o.mssql.strict => EncryptionSetting::Strict,
            SslMode::Disable => EncryptionSetting::PreferOff,
            SslMode::Prefer => EncryptionSetting::On,
            _ => EncryptionSetting::Required,
        },
        trust_server_certificate: !verify && !o.mssql.strict,
        host_name_in_cert: (host != o.host).then(|| host.to_string()),
        ca_certificate: ((verify || o.mssql.strict) && !o.ssl.ca_file.is_empty())
            .then(|| expand_home(&o.ssl.ca_file)),
        skip_host_name: o.ssl.mode == SslMode::VerifyCa,
        ..EncryptionOptions::new()
    };
    if host != o.host {
        c.login_server_name = Some(host.to_string());
    }
    match o.mssql.auth {
        MssqlAuth::Sql => {
            c.user_name = o.user.clone();
            c.password = o.password.clone();
        }
        MssqlAuth::Windows => {
            c.tds_authentication_method = TdsAuthenticationMethod::SSPI;
            c.server_spn = if !o.mssql.spn.is_empty() {
                Some(o.mssql.spn.clone())
            } else {
                // 经转发端口连接时，按真实的主机名找服务主体。
                (host != o.host).then(|| {
                    let port = o
                        .forward
                        .as_ref()
                        .map_or(K.default_port(), |f| f.target_port());
                    format!("MSSQLSvc/{host}:{port}")
                })
            };
        }
        MssqlAuth::EntraInteractive | MssqlAuth::EntraPrincipal => {
            let source = o
                .token
                .as_ref()
                .ok_or_else(|| DbError::new("no Entra ID token source"))?;
            c.tds_authentication_method = TdsAuthenticationMethod::AccessToken;
            c.access_token = Some(source.token().await?);
        }
    }
    Ok(c)
}

/// 服务器的版本信息。
#[derive(Debug, Clone, Default)]
struct Server {
    /// 如 16.0.1000.6。
    version: String,
    edition: String,
    /// 主版本号：11 是 2012，13 是 2016，16 是 2022。Azure 上总是 12，按最新的处理。
    major: u32,
    /// Azure SQL Database。
    azure: bool,
    /// Azure SQL 托管实例。
    managed: bool,
    /// Express 版没有代理。
    express: bool,
}

pub struct MssqlSession {
    client: TdsClient,
    running: Arc<Running>,
    server: Server,
    closed: bool,
    _forward: Option<Arc<Forwarder>>,
}

impl MssqlSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let context = context(o).await?;
        // port 为 0 表示按实例名查询端口。
        let source = if o.port == 0 {
            format!("tcp:{}\\{}", o.host, o.mssql.instance)
        } else {
            format!("tcp:{},{}", o.host, o.port)
        };
        let client = Box::pin(TdsConnectionProvider::new().create_client(context, &source, None))
            .await
            .map_err(|e| login_error(convert(e, "")))?;
        let mut s = MssqlSession {
            client,
            running: Arc::default(),
            server: Server::default(),
            closed: false,
            _forward: o.forward.clone(),
        };
        // 登录时的“已切换数据库”之类的提示不显示。
        s.client.take_info_messages();
        // 建过滤索引、索引视图、计算列索引都要求这些设置。
        s.run(
            "SET ANSI_NULLS, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT, CONCAT_NULL_YIELDS_NULL, QUOTED_IDENTIFIER ON; \
             SET NUMERIC_ROUNDABORT OFF; SET TEXTSIZE 2147483647",
            &mut Collect::default(),
        )
        .await?;
        s.load_server().await?;
        Ok(s)
    }

    async fn load_server(&mut self) -> DbResult<()> {
        let rows = self
            .rows(
                "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), \
                 CAST(SERVERPROPERTY('Edition') AS nvarchar(128)), CAST(SERVERPROPERTY('EngineEdition') AS int)",
            )
            .await?;
        let r = rows.first().cloned().unwrap_or_default();
        let version = meta::text(&r, 0);
        let engine = meta::num(&r, 2).unwrap_or(0);
        let (azure, managed) = (engine == 5, engine == 8);
        self.server = Server {
            major: if azure || managed {
                99
            } else {
                version
                    .split('.')
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            },
            edition: meta::text(&r, 1),
            version,
            azure,
            managed,
            express: engine == 4,
        };
        Ok(())
    }

    /// 执行一个批次。出错后批次里后面的语句可能还会执行，照样把结果交给 sink，最后返回第一个错误，其余的作为消息。
    async fn run(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let running = self.running.clone();
        let (_guard, handle) = running.begin();
        let r = self.batch(sql, &handle, sink).await;
        if self.client.is_connection_dead() {
            self.closed = true;
        }
        r.map_err(|e| DbError {
            connection_lost: e.connection_lost || self.closed,
            ..e
        })
    }

    async fn batch(
        &mut self,
        sql: &str,
        handle: &CancelHandle,
        sink: &mut dyn ResultSink,
    ) -> DbResult<()> {
        let mut failed: Option<DbError> = None;
        let mut reported = false;
        let options = ExecuteOptions::new()
            .cancel(handle)
            .on_error(BatchErrorMode::Continue);
        let mut step = Box::pin(self.client.execute(sql.to_string(), options)).await;
        loop {
            self.messages(sink).await;
            let result = match step {
                Ok(StatementResult::End) => break,
                Ok(StatementResult::NoRows { rows_affected }) => {
                    if rows_affected.is_some() {
                        sink.done(rows_affected).await;
                        reported = true;
                    }
                    Ok(true)
                }
                Ok(StatementResult::Rows) => {
                    reported = true;
                    self.result(sql, sink).await
                }
                Err(e) => Err(convert(e, sql)),
            };
            match result {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    match &failed {
                        None => failed = Some(e),
                        Some(_) => sink.message(e.message).await,
                    }
                    if !self.client.has_open_batch() {
                        break;
                    }
                }
            }
            step = Box::pin(self.client.advance()).await;
        }
        self.messages(sink).await;
        match failed {
            Some(e) => Err(e),
            None => {
                if !reported {
                    sink.done(None).await;
                }
                Ok(())
            }
        }
    }

    /// 读出当前的结果集。返回 false 表示不再需要后面的内容，请求已经停止。
    async fn result(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<bool> {
        let limit = sink.binary_limit();
        let meta = self.client.get_metadata().clone();
        let columns: Vec<Column> = meta.iter().map(value::column).collect();
        sink.columns(columns).await;
        let mut rows = Vec::new();
        let mut wanted = true;
        let r = loop {
            match self.client.next_row().await {
                Ok(Some(r)) => {
                    if !wanted {
                        continue;
                    }
                    rows.push(
                        r.into_iter()
                            .zip(meta.iter())
                            .map(|(v, m)| value::cell(v, Some(m), limit))
                            .collect(),
                    );
                    if rows.len() >= BATCH_ROWS {
                        wanted = sink.rows(std::mem::take(&mut rows)).await;
                        // 只有一条查询时直接停止；批次里还有别的语句时要读完，否则后面的不会执行。
                        if !wanted && classify::is_pure_query(sql, K) {
                            self.client
                                .abandon_query(SETTLE_SECS)
                                .await
                                .map_err(|e| convert(e, sql))?;
                            sink.done(None).await;
                            return Ok(false);
                        }
                    }
                }
                Ok(None) => break Ok(true),
                Err(e) => break Err(convert(e, sql)),
            }
        };
        if wanted && !rows.is_empty() {
            sink.rows(rows).await;
        }
        sink.done(None).await;
        r
    }

    /// PRINT、低级别的 RAISERROR 和统计信息，不含切换数据库和语言的提示。
    async fn messages(&mut self, sink: &mut dyn ResultSink) {
        for m in self.client.take_info_messages() {
            if !matches!(m.number, 5701 | 5703) {
                sink.message(m.message.trim_end().to_string()).await;
            }
        }
    }

    /// 结果各列来自哪张表。读不到时返回 None，结果按只读处理。
    async fn sources(&mut self, sql: &str) -> DbResult<Option<Vec<Option<ColumnSource>>>> {
        let q = format!(
            "SELECT source_database, source_schema, source_table, source_column \
             FROM sys.dm_exec_describe_first_result_set({}, NULL, 1) \
             WHERE is_hidden = 0 AND error_number IS NULL ORDER BY column_ordinal",
            meta::lit(sql)
        );
        let rows = match self.rows(&q).await {
            Ok(r) => r,
            Err(e) if e.connection_lost => return Err(e),
            Err(_) => return Ok(None),
        };
        let current = self.client.database().to_string();
        Ok(Some(
            rows.iter()
                .map(|r| {
                    let (db, table, column) =
                        (meta::text(r, 0), meta::text(r, 2), meta::text(r, 3));
                    let same = db.is_empty() || db.eq_ignore_ascii_case(&current);
                    (same && !table.is_empty() && !column.is_empty()).then(|| ColumnSource {
                        database: String::new(),
                        schema: meta::text(r, 1),
                        table,
                        column,
                    })
                })
                .collect(),
        ))
    }

    /// 元数据查询的全部行。
    async fn rows(&mut self, sql: &str) -> DbResult<Vec<Row>> {
        query_strings(self, sql).await
    }
}

/// 常见的登录失败，说清楚原因。
fn login_error(e: DbError) -> DbError {
    match code(&e) {
        Some(18456) => e.because(msg!("err.mssql.login", "登录失败，请检查登录名和密码")),
        Some(4060) => e.because(msg!(
            "err.mssql.database",
            "不能打开这个数据库：它不存在，或登录名没有访问权限"
        )),
        Some(18452) => e.because(msg!(
            "err.mssql.windowsLogin",
            "服务器不接受当前的 Windows 账户，或只允许 Windows 身份验证"
        )),
        _ => e,
    }
}

/// 给结果列补上来源。
struct WithSource<'a> {
    sink: &'a mut dyn ResultSink,
    sources: Vec<Option<ColumnSource>>,
}

#[async_trait]
impl ResultSink for WithSource<'_> {
    fn binary_limit(&self) -> usize {
        self.sink.binary_limit()
    }
    fn wants_messages(&self) -> bool {
        self.sink.wants_messages()
    }
    async fn columns(&mut self, mut columns: Vec<Column>) {
        // 列数对不上时不知道哪一列是哪一列，都不填。
        if columns.len() == self.sources.len() {
            for (c, s) in columns.iter_mut().zip(self.sources.drain(..)) {
                c.source = s;
            }
        }
        self.sink.columns(columns).await;
    }
    async fn rows(&mut self, rows: Vec<Vec<super::Cell>>) -> bool {
        self.sink.rows(rows).await
    }
    async fn done(&mut self, affected: Option<u64>) {
        self.sink.done(affected).await;
    }
    async fn message(&mut self, text: String) {
        self.sink.message(text).await;
    }
}

#[async_trait]
impl Session for MssqlSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.running.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed || self.client.is_connection_dead()
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.client.has_active_transaction())
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        if sink.wants_source()
            && classify::is_pure_query(sql, K)
            && let Some(sources) = self.sources(sql).await?
        {
            return self.run(sql, &mut WithSource { sink, sources }).await;
        }
        self.run(sql, sink).await
    }

    async fn use_database(&mut self, database: &str) -> DbResult<()> {
        let sql = format!("USE {}", K.quote_ident(database));
        self.run(&sql, &mut Collect::default()).await
    }

    async fn current_database(&mut self) -> DbResult<String> {
        Ok(self.client.database().to_string())
    }

    fn adjust_caps(&self, caps: &mut Capabilities) {
        // Express 和 Azure SQL Database 没有代理。
        caps.jobs = !self.no_agent();
    }

    async fn server_version(&mut self) -> DbResult<String> {
        let s = &self.server;
        Ok(if s.azure {
            format!("Azure SQL Database {}", s.version)
        } else if s.managed {
            format!("Azure SQL Managed Instance {}", s.version)
        } else {
            format!("{} ({})", s.version, s.edition)
        })
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        self.database_names().await
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        self.schema_names().await
    }

    async fn objects(&mut self, _database: &str, schema: &str) -> DbResult<Vec<DbObject>> {
        self.load_objects(schema).await
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        self.load_relations().await
    }

    async fn table_stats(&mut self, _database: &str, schema: &str) -> DbResult<Vec<TableStat>> {
        self.load_stats(schema, None).await
    }

    async fn table_stat(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        Ok(self.load_stats(schema, Some(table)).await?.pop())
    }

    async fn database_info(&mut self, database: &str, schema: &str) -> DbResult<DatabaseInfo> {
        self.load_info(database, schema).await
    }

    async fn ddl(
        &mut self,
        _database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        self.object_ddl(schema, obj).await
    }

    async fn columns(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        self.column_infos(schema, table).await
    }

    async fn unique_keys(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        self.load_unique_keys(schema, table).await
    }

    async fn table_def(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        Ok(self.load_tables(schema, Some(table)).await?.remove(table))
    }

    /// 多张表时整个模式一起读，分批会重复读。
    fn read_batch(&self) -> usize {
        usize::MAX
    }

    async fn table_defs(
        &mut self,
        _database: &str,
        schema: &str,
        tables: &[String],
    ) -> DbResult<Vec<TableDef>> {
        let mut all = match tables {
            [] => return Ok(Vec::new()),
            [one] => self.load_tables(schema, Some(one)).await?,
            _ => self.load_tables(schema, None).await?,
        };
        Ok(tables.iter().filter_map(|t| all.remove(t)).collect())
    }

    async fn foreign_keys(
        &mut self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        self.load_foreign_keys(schema, table).await
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        self.load_design_info().await
    }

    async fn database_options(&mut self) -> DbResult<DatabaseOptions> {
        self.load_database_options().await
    }

    async fn view_def(
        &mut self,
        _database: &str,
        schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        self.load_view(schema, view).await
    }

    async fn routine_def(
        &mut self,
        _database: &str,
        schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        self.load_routine(schema, obj).await
    }

    async fn sequence_def(
        &mut self,
        _database: &str,
        schema: &str,
        name: &str,
    ) -> DbResult<Option<SequenceDef>> {
        self.load_sequence(schema, name).await
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        self.load_processes().await
    }

    async fn kill(&mut self, id: &str, _query_only: bool) -> DbResult<()> {
        // 没有只中断语句的命令。
        let id = super::process_id(id.trim())?;
        let r = self
            .run(&format!("KILL {id}"), &mut Collect::default())
            .await;
        users::need(r, "ALTER ANY CONNECTION")
    }

    async fn variables(&mut self, status: bool, _global: bool) -> DbResult<Vec<Variable>> {
        self.load_variables(status).await
    }

    async fn lint_info(&mut self, _database: &str) -> DbResult<LintInfo> {
        self.load_lint().await
    }

    async fn explain(&mut self, sql: &str) -> DbResult<Option<Plan>> {
        // 打开后只返回计划，不执行语句；要单独成一个批次。
        self.run("SET SHOWPLAN_XML ON", &mut Collect::default())
            .await
            .or_else(|e| users::need(Err(e), "SHOWPLAN"))?;
        let mut c = Collect::default();
        let r = self.run(sql, &mut c).await;
        let off = self
            .run("SET SHOWPLAN_XML OFF", &mut Collect::default())
            .await;
        if off.is_err() {
            // 关不掉时后面的语句都不会执行，不能再用这个会话。
            self.closed = true;
        }
        users::need(r, "SHOWPLAN")?;
        off?;
        let xml: String = c.rows.iter().filter_map(|r| r.first()?.as_text()).collect();
        Ok(Some(Plan {
            sql: format!("SET SHOWPLAN_XML ON;\nGO\n{sql}\nGO\nSET SHOWPLAN_XML OFF;"),
            nodes: plan::nodes(&xml).map_err(DbError::new)?,
            ..Default::default()
        }))
    }

    async fn user_info(&mut self) -> DbResult<UserInfo> {
        self.load_user_info().await
    }

    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        self.load_users().await
    }

    async fn user_def(
        &mut self,
        name: &str,
        host: &str,
        _database: &str,
    ) -> DbResult<Option<UserDef>> {
        self.load_user(name, host).await
    }

    async fn user_script(
        &mut self,
        name: &str,
        host: &str,
        _database: &str,
    ) -> DbResult<Option<Vec<String>>> {
        self.load_user_script(name, host).await
    }

    async fn owned_objects(&mut self, _name: &str) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn job_info(&mut self) -> DbResult<JobInfo> {
        self.load_job_info().await
    }

    async fn jobs(&mut self) -> DbResult<Vec<JobItem>> {
        self.load_jobs().await
    }

    async fn job(&mut self, _owner: &str, name: &str) -> DbResult<Option<JobDetail>> {
        self.load_job(name).await
    }

    async fn job_runs(&mut self, _owner: &str, name: &str) -> DbResult<Vec<JobRun>> {
        self.load_job_runs(name).await
    }

    async fn close(mut self: Box<Self>) {
        let _ = self.client.close_connection().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_positions() {
        let sql = "SELECT id,\n  名称, nope\nFROM t WHERE x = 'a'";
        // 行号是语句开头的那一行，名称在后面的行里。
        assert_eq!(position("Invalid column name 'nope'.", 1, sql), Some(17));
        assert_eq!(position("Invalid column name 'nope'.", 2, sql), Some(17));
        assert_eq!(position("Invalid object name 'dbo.t'.", 1, sql), Some(27));
        assert_eq!(
            position("Divide by zero error encountered.", 2, sql),
            Some(13)
        );
        assert_eq!(position("x", 9, sql), None);
        assert_eq!(
            position(
                "Must declare the scalar variable \"@b\".",
                1,
                "SELECT @bb, @b"
            ),
            Some(12)
        );
        assert_eq!(
            position("Incorrect syntax near ','.", 1, "SELECT a,,b"),
            Some(8)
        );
    }

    #[test]
    fn codes() {
        let e = DbError::new("[229] The SELECT permission was denied");
        assert_eq!(code(&e), Some(229));
        assert!(denied(&e));
        assert!(!denied(&DbError::new("oops")));
    }
}
