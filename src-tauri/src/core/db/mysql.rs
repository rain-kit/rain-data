//! MySQL / MariaDB：执行用文本协议，拿到服务器返回的原始文本；元数据查询用预处理语句传参。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use encoding_rs::Encoding;
use mysql_async::consts::{ColumnFlags, ColumnType, StatusFlags};
use mysql_async::prelude::Queryable;
use mysql_async::{
    ClientIdentity, Conn, DriverError, Opts, OptsBuilder, Params, Row, SslOpts, Value,
};

use super::{
    BATCH_ROWS, Canceller, Cell, Collect, Column, ColumnInfo, ColumnSource, ConnectOptions,
    DatabaseInfo, DbError, DbObject, DbResult, Grid, LintInfo, MAX_LINT_RELATIONS, MAX_RELATIONS,
    ObjRef, ObjectKind, Relation, ResultSink, Session, SslMode, TableStat, ValueKind, Variable,
    parse_u64, query_grid, query_variables, read_pem, terminate,
};
use crate::core::forward::Forwarder;
use crate::core::net;
use crate::core::schema::{
    Charset, CheckDef, Collation, ColumnDef, DatabaseOptions, DesignInfo, FK_RULES, ForeignKeyDef,
    Grant, GrantLevel, IndexDef, IndexPart, LevelInfo, Privilege, RoleGrant, RoutineDef,
    RoutineParam, TableDef, TypeSize, UserDef, UserInfo, UserItem, ViewDef, strip_parens,
};
use crate::core::sql::dml::text_literal;
use crate::core::sql::view::parse_create_view;

/// 按 `COLUMN_TYPE` 判断列是不是枚举、SET 或布尔（`tinyint(1)`），并取出可选的值。
fn value_options(column_type: &str) -> (ValueKind, Vec<String>) {
    let lower = column_type.trim().to_ascii_lowercase();
    if lower.starts_with("tinyint(1)") {
        return (ValueKind::Bool, vec!["1".into(), "0".into()]);
    }
    let kind = if lower.starts_with("enum(") {
        ValueKind::Enum
    } else if lower.starts_with("set(") {
        ValueKind::Set
    } else {
        return (ValueKind::Plain, Vec::new());
    };
    let open = column_type.find('(').map_or(0, |i| i + 1);
    (kind, quoted_values(&column_type[open..]))
}

/// 解析 `'a','b''c','d\\e')` 这样的单引号字符串列表，处理 `''` 和反斜杠转义，遇到列表外的 `)` 结束。
fn quoted_values(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let mut v = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\'' if chars.peek() == Some(&'\'') => {
                            chars.next();
                            v.push('\'');
                        }
                        '\'' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                v.push(n);
                            }
                        }
                        _ => v.push(c),
                    }
                }
                out.push(v);
            }
            ')' => break,
            _ => {}
        }
    }
    out
}

/// binary 字符集的编号：二进制列和文本列用同样的类型码，靠字符集区分。
const BINARY_CHARSET: u16 = 63;

/// 连接可选的字符集。
pub const CHARSETS: &[&str] = &[
    "utf8mb4", "utf8mb3", "utf8", "ascii", "latin1", "latin2", "cp1250", "cp1251", "gbk", "gb2312",
    "gb18030", "big5", "sjis", "cp932", "ujis", "euckr",
];

/// 字符集对应的编码，UTF-8 兼容的字符集返回 None。
fn charset_encoding(cs: &str) -> Option<&'static Encoding> {
    Some(match cs {
        "latin1" => encoding_rs::WINDOWS_1252,
        "latin2" => encoding_rs::ISO_8859_2,
        "cp1250" => encoding_rs::WINDOWS_1250,
        "cp1251" => encoding_rs::WINDOWS_1251,
        "gbk" | "gb2312" => encoding_rs::GBK,
        "gb18030" => encoding_rs::GB18030,
        "big5" => encoding_rs::BIG5,
        "sjis" | "cp932" => encoding_rs::SHIFT_JIS,
        "ujis" => encoding_rs::EUC_JP,
        "euckr" => encoding_rs::EUC_KR,
        _ => return None,
    })
}

/// 收发文本时的编码转换，None 表示 UTF-8。
#[derive(Clone, Copy)]
struct Codec(Option<&'static Encoding>);

impl Codec {
    fn encode<'a>(self, s: &'a str) -> Cow<'a, [u8]> {
        match self.0 {
            Some(e) => e.encode(s).0,
            None => Cow::Borrowed(s.as_bytes()),
        }
    }

    /// 编码要执行的语句。字符集里没有的字符会被编码器换成 `&#128512;` 这样的内容写进数据库，所以要报错。
    fn encode_strict<'a>(self, s: &'a str) -> DbResult<Cow<'a, [u8]>> {
        let Some(e) = self.0 else {
            return Ok(Cow::Borrowed(s.as_bytes()));
        };
        let (bytes, _, unmappable) = e.encode(s);
        if !unmappable {
            return Ok(bytes);
        }
        let bad = s
            .chars()
            .enumerate()
            .find(|(_, c)| e.encode(c.encode_utf8(&mut [0; 4])).2);
        let (position, ch) = bad.unwrap_or_default();
        Err(DbError {
            position: Some(position),
            ..DbError::new(format!(
                "character '{ch}' cannot be represented in the connection charset ({})",
                e.name()
            ))
        })
    }

    /// 不能按这个编码解码时返回原字节。
    fn decode(self, b: Vec<u8>) -> Result<String, Vec<u8>> {
        match self.0 {
            Some(e) => match e.decode_without_bom_handling_and_without_replacement(&b) {
                Some(s) => Ok(s.into_owned()),
                None => Err(b),
            },
            None => String::from_utf8(b).map_err(|e| e.into_bytes()),
        }
    }

    fn decode_lossy(self, b: &[u8]) -> String {
        match self.0 {
            Some(e) => e.decode_without_bom_handling(b).0.into_owned(),
            None => String::from_utf8_lossy(b).into_owned(),
        }
    }

    /// 文本参数按连接的字符集重新编码。
    fn param(self, v: Value) -> Value {
        match (self.0, v) {
            (Some(_), Value::Bytes(b)) => match String::from_utf8(b) {
                Ok(s) => Value::Bytes(self.encode(&s).into_owned()),
                Err(e) => Value::Bytes(e.into_bytes()),
            },
            (_, v) => v,
        }
    }
}

pub struct MysqlSession {
    conn: Conn,
    canceller: Arc<MysqlCanceller>,
    closed: Arc<AtomicBool>,
    codec: Codec,
    /// 表信息在数据字典里（MySQL 8.0 起）。没有时查 information_schema.TABLES 要逐张打开表定义。
    dictionary: bool,
    version: (u16, u16, u16),
    mariadb: bool,
    /// 最近一次执行后服务器报告的事务状态。
    in_tx: Option<bool>,
}

struct MysqlCanceller {
    opts: Opts,
    thread_id: u32,
    /// 经转发端口连接时，会话和取消都要用到它。
    _forward: Option<Arc<Forwarder>>,
}

#[async_trait]
impl Canceller for MysqlCanceller {
    /// 另开一条连接发 KILL QUERY，只中断语句，不断开原连接。
    async fn cancel(&self) -> DbResult<()> {
        let mut c = Conn::new(self.opts.clone()).await.map_err(convert)?;
        let r = c
            .query_drop(format!("KILL QUERY {}", self.thread_id))
            .await
            .map_err(convert);
        let _ = c.disconnect().await;
        r
    }
}

/// 服务器断开连接前发来的错误：1927 连接被结束（MariaDB），4031 空闲太久（MySQL 8.0.24 起）。
const DISCONNECTED: &[u16] = &[1927, 4031];

fn convert(e: mysql_async::Error) -> DbError {
    match e {
        mysql_async::Error::Server(s) => DbError {
            connection_lost: DISCONNECTED.contains(&s.code),
            ..DbError::new(format!("ERROR {} ({}): {}", s.code, s.state, s.message))
        },
        mysql_async::Error::Io(e) => DbError::lost(e.to_string()),
        e @ mysql_async::Error::Driver(DriverError::ConnectionClosed) => {
            DbError::lost(e.to_string())
        }
        e => DbError::new(e.to_string()),
    }
}

fn ssl_opts(o: &ConnectOptions) -> DbResult<Option<SslOpts>> {
    let s = &o.ssl;
    if s.mode == SslMode::Disable {
        return Ok(None);
    }
    let mut ssl = SslOpts::default()
        .with_danger_accept_invalid_certs(!s.mode.verify())
        .with_danger_skip_domain_validation(s.mode != SslMode::VerifyFull)
        .with_danger_tls_hostname_override(Some(o.tls_host().to_string()));
    if !s.ca_file.is_empty() {
        ssl = ssl
            .with_root_certs(vec![read_pem(&s.ca_file)?.into()])
            .with_disable_built_in_roots(true);
    }
    if !s.cert_file.is_empty() {
        if !s.pkcs12() {
            return Err(DbError::new(
                "MySQL client certificate must be a PKCS#12 file (.p12/.pfx); convert with: \
                 openssl pkcs12 -export -in client-cert.pem -inkey client-key.pem -out client.p12",
            ));
        }
        ssl = ssl.with_client_identity(Some(
            ClientIdentity::new(read_pem(&s.cert_file)?.into()).with_password(s.password.clone()),
        ));
    }
    Ok(Some(ssl))
}

/// 建立连接。返回的设置里是连上的那个地址，取消语句时用。
async fn open(o: &ConnectOptions, builder: OptsBuilder) -> mysql_async::Result<(Opts, Conn)> {
    let attempt = |ips: Option<Vec<IpAddr>>| {
        let opts: Opts = builder.clone().resolved_ips(ips).into();
        async move { Conn::new(opts.clone()).await.map(|c| (opts, c)) }
    };
    if let Some((addrs, wait)) = net::choices(&o.host, o.port).await {
        let one = |a: SocketAddr| attempt(Some(vec![a.ip()]));
        let fatal = |e: &mysql_async::Error| !matches!(e, mysql_async::Error::Io(_));
        if let Some(r) = net::race(addrs, wait, one, fatal).await {
            return r;
        }
    }
    attempt(None).await
}

impl MysqlSession {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let mut init = Vec::new();
        let charset = o.charset.trim();
        if !charset.is_empty() {
            if !CHARSETS.contains(&charset) {
                return Err(DbError::new(format!("unsupported charset: {charset}")));
            }
            init.push(format!("SET NAMES {charset}"));
        }
        if o.read_only {
            init.push("SET SESSION TRANSACTION READ ONLY".to_string());
        }
        let builder = OptsBuilder::default()
            .ip_or_hostname(o.host.clone())
            .tcp_port(o.port)
            .user(Some(o.user.clone()))
            .pass(Some(o.password.clone()))
            .db_name((!o.database.is_empty()).then(|| o.database.clone()))
            .prefer_socket(false)
            // 受影响行数按匹配的行计算，值没变的 UPDATE 也算 1 行，表数据编辑靠它判断行是否还在。
            .client_found_rows(true)
            .init(init);
        let secure = builder.clone().ssl_opts(ssl_opts(o)?);
        let (opts, conn) = match open(o, secure).await {
            // 服务器没开 SSL：prefer 模式退回不加密的连接。
            Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer))
                if o.ssl.mode == SslMode::Prefer =>
            {
                open(o, builder.ssl_opts(None::<SslOpts>)).await
            }
            r => r,
        }
        .map_err(convert)?;
        let canceller = Arc::new(MysqlCanceller {
            opts,
            thread_id: conn.id(),
            _forward: o.forward.clone(),
        });
        // MariaDB 的版本号从 10 开始，没有数据字典。
        let version = conn.server_version();
        let dictionary = (8..10).contains(&version.0);
        Ok(MysqlSession {
            conn,
            canceller,
            closed: Arc::new(AtomicBool::new(false)),
            codec: Codec(charset_encoding(charset)),
            dictionary,
            version,
            mariadb: version.0 >= 10,
            in_tx: None,
        })
    }

    /// 带参数的查询，每行按小写列名取值，NULL 的列不在里面。
    async fn named_rows(
        &mut self,
        sql: &str,
        params: Vec<Value>,
    ) -> DbResult<Vec<HashMap<String, String>>> {
        let codec = self.codec;
        let params = params.into_iter().map(|v| codec.param(v)).collect();
        let r: Result<Vec<Row>, _> = self
            .conn
            .exec(codec.encode(sql), Params::Positional(params))
            .await;
        let rows = self.check(r)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let names: Vec<String> = r
                    .columns_ref()
                    .iter()
                    .map(|c| c.name_str().to_lowercase())
                    .collect();
                names
                    .into_iter()
                    .zip(r.unwrap())
                    .filter_map(|(n, v)| Some((n, value_text(codec, v)?)))
                    .collect()
            })
            .collect())
    }

    /// 能设置密码有效期和锁定账户（MySQL 5.7.6、MariaDB 10.4.3 起）。
    fn account_options(&self) -> bool {
        self.version >= if self.mariadb { (10, 4, 3) } else { (5, 7, 6) }
    }

    /// mysql.user 里的权限列对应的权限名。
    async fn static_privileges(&mut self) -> DbResult<Vec<String>> {
        Ok(self
            .rows(
                "SELECT COLUMN_NAME FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = 'mysql' AND TABLE_NAME = 'user' ORDER BY ORDINAL_POSITION",
                vec![],
            )
            .await?
            .into_iter()
            .filter_map(|r| column_privilege(r.into_iter().next().flatten()?.as_str()))
            .collect())
    }
}

/// 权限表里的 `Xxx_priv` 列对应的权限名，如 `Create_tmp_table_priv` → `CREATE TEMPORARY TABLES`。
/// `Grant_priv` 是转授权限，不算在内。
fn column_privilege(column: &str) -> Option<String> {
    let base = column.to_lowercase();
    let base = base.strip_suffix("_priv")?;
    Some(
        match base {
            "grant" => return None,
            "create_tmp_table" => "CREATE TEMPORARY TABLES",
            "show_db" => "SHOW DATABASES",
            "repl_slave" => "REPLICATION SLAVE",
            "repl_client" => "REPLICATION CLIENT",
            "delete_history" => "DELETE HISTORY",
            b => return Some(b.replace('_', " ").to_uppercase()),
        }
        .to_string(),
    )
}

/// tables_priv 的 Table_priv（逗号分隔的 SET）拆成权限名和是否可以转授。
fn table_privileges(set: &str) -> (Vec<String>, bool) {
    let mut grant = false;
    let mut out = Vec::new();
    for p in set.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match p.to_lowercase().as_str() {
            "grant" => grant = true,
            "delete versioning rows" => out.push("DELETE HISTORY".to_string()),
            p => out.push(p.to_uppercase()),
        }
    }
    out.sort();
    (out, grant)
}

/// 库一级可以授予的权限。
const MYSQL_DB_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "REFERENCES",
    "INDEX",
    "ALTER",
    "CREATE TEMPORARY TABLES",
    "LOCK TABLES",
    "CREATE VIEW",
    "SHOW VIEW",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EXECUTE",
    "EVENT",
    "TRIGGER",
];

/// 表一级可以授予的权限。
const MYSQL_TABLE_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "REFERENCES",
    "INDEX",
    "ALTER",
    "CREATE VIEW",
    "SHOW VIEW",
    "TRIGGER",
];

/// 角色：授予了别人的账户，以及 `CREATE ROLE` 建出来的（锁定、密码过期、没有认证串）。
const MYSQL8_ROLES: &str = "SELECT FROM_USER, FROM_HOST FROM mysql.role_edges \
     UNION SELECT User, Host FROM mysql.user \
     WHERE account_locked = 'Y' AND password_expired = 'Y' AND authentication_string = ''";

impl MysqlSession {
    async fn run(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let codec = self.codec;
        let encoded = codec.encode_strict(sql)?;
        let r = self.conn.query_iter(&*encoded).await;
        let mut result = match r {
            Ok(r) => r,
            Err(e) => {
                let e = convert(e);
                if e.connection_lost {
                    self.closed.store(true, Ordering::SeqCst);
                }
                return Err(e);
            }
        };
        let fail = |e: mysql_async::Error, closed: &AtomicBool| {
            let e = convert(e);
            if e.connection_lost {
                closed.store(true, Ordering::SeqCst);
            }
            e
        };
        let bin_limit = sink.binary_limit();
        while let Some(cols) = result.columns() {
            let no_rows = cols.is_empty();
            if no_rows {
                // 不返回行的语句：影响行数在读取下一个结果集之前取。
                sink.done(Some(result.affected_rows())).await;
                result.next().await.map_err(|e| fail(e, &self.closed))?;
            } else {
                let binary: Vec<bool> = cols.iter().map(is_binary).collect();
                sink.columns(columns_of(codec, &cols)).await;
                let mut batch = Vec::new();
                let mut stopped = false;
                while let Some(row) = result.next().await.map_err(|e| fail(e, &self.closed))? {
                    batch.push(cells(codec, row, &binary, bin_limit));
                    if batch.len() >= BATCH_ROWS && !sink.rows(std::mem::take(&mut batch)).await {
                        stopped = true;
                        break;
                    }
                }
                if !stopped && !batch.is_empty() {
                    stopped = !sink.rows(batch).await;
                }
                sink.done(None).await;
                if stopped {
                    // 不再需要这个结果集后面的数据，读完丢弃；存储过程可能还有别的结果集。
                    while result
                        .next()
                        .await
                        .map_err(|e| fail(e, &self.closed))?
                        .is_some()
                    {}
                }
            }
            if result.is_empty() {
                // 最后一条不返回行的语句已经读到、还没有回报时，is_empty() 也是 true，漏掉它会少一个结果。
                // 前面是结果集时，它是存储过程结束时的状态，不算单独的结果。
                if no_rows && result.columns().is_some() {
                    sink.done(Some(result.affected_rows())).await;
                }
                break;
            }
        }
        // 一次发送多条语句时，后面的语句出错只存在待读的结果里，columns() 拿不到，再读一次才返回错误；
        // 不读的话错误会留到这条连接的下一次请求。
        result.next().await.map_err(|e| fail(e, &self.closed))?;
        Ok(())
    }

    fn check<T>(&self, r: Result<T, mysql_async::Error>) -> DbResult<T> {
        r.map_err(|e| {
            let e = convert(e);
            if e.connection_lost {
                self.closed.store(true, Ordering::SeqCst);
            }
            e
        })
    }

    /// 服务器的字符集（带默认排序规则）和全部排序规则，按名称排序。
    async fn charsets(&mut self) -> DbResult<(Vec<Charset>, Vec<Collation>)> {
        let pairs = |rows: Vec<Vec<Option<String>>>| {
            rows.into_iter().filter_map(|r| {
                let mut it = r.into_iter();
                Some((it.next().flatten()?, it.next().flatten()?))
            })
        };
        let charsets = pairs(
            self.rows(
                "SELECT CHARACTER_SET_NAME, DEFAULT_COLLATE_NAME FROM information_schema.CHARACTER_SETS \
                 ORDER BY CHARACTER_SET_NAME",
                vec![],
            )
            .await?,
        )
        .map(|(name, collation)| Charset { name, collation })
        .collect();
        let collations = pairs(
            self.rows(
                "SELECT COLLATION_NAME, CHARACTER_SET_NAME FROM information_schema.COLLATIONS \
                 ORDER BY COLLATION_NAME",
                vec![],
            )
            .await?,
        )
        .map(|(name, charset)| Collation { name, charset })
        .collect();
        Ok((charsets, collations))
    }

    /// 带参数的元数据查询，值转成可选字符串。
    async fn rows(&mut self, sql: &str, params: Vec<Value>) -> DbResult<Vec<Vec<Option<String>>>> {
        let codec = self.codec;
        let params = params.into_iter().map(|v| codec.param(v)).collect();
        let r: Result<Vec<Row>, _> = self
            .conn
            .exec(codec.encode(sql), Params::Positional(params))
            .await;
        let rows = self.check(r)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                r.unwrap()
                    .into_iter()
                    .map(|v| value_text(codec, v))
                    .collect()
            })
            .collect())
    }

    /// MySQL 8 的 information_schema.TABLES 会缓存自增值、行数和更新时间，
    /// 改过之后要过 information_schema_stats_expiry 秒（默认一天）才变。
    /// 临时把会话的值改成 0 读最新的（这个变量不能用 SET_VAR 提示），原来的值存进用户变量，
    /// 返回 true 时要调用 `restore_stats` 恢复，连接的初始化 SQL 可能改过它。
    async fn fresh_stats(&mut self) -> bool {
        self.dictionary
            && self
                .text_rows(
                    "SET @rain_data_stats_expiry = @@SESSION.information_schema_stats_expiry, \
                     SESSION information_schema_stats_expiry = 0",
                )
                .await
                .is_ok()
    }

    async fn restore_stats(&mut self, fresh: bool) {
        if fresh {
            let _ = self
                .text_rows("SET SESSION information_schema_stats_expiry = @rain_data_stats_expiry")
                .await;
        }
    }

    /// 数据库下表和视图的统计信息，指定 table 时只查这一张，并且不用缓存的统计信息。
    async fn stats(&mut self, database: &str, table: Option<&str>) -> DbResult<Vec<TableStat>> {
        let mut sql =
            "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS, DATA_LENGTH, INDEX_LENGTH, ENGINE, \
                       TABLE_COLLATION, AUTO_INCREMENT, CREATE_TIME, UPDATE_TIME, TABLE_COMMENT \
                       FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?"
                .to_string();
        let mut params: Vec<Value> = vec![database.into()];
        if let Some(t) = table {
            sql.push_str(" AND TABLE_NAME = ?");
            params.push(t.into());
        }
        sql.push_str(" ORDER BY TABLE_NAME");
        let fresh = table.is_some() && self.fresh_stats().await;
        let rows = self.rows(&sql, params).await;
        self.restore_stats(fresh).await;
        Ok(rows?
            .into_iter()
            .map(|r| {
                let mut it = r.into_iter();
                let mut next = || it.next().flatten();
                let name = next().unwrap_or_default();
                let kind = table_kind(&next().unwrap_or_default());
                let table = kind == ObjectKind::Table;
                TableStat {
                    name,
                    kind: Some(kind),
                    rows: parse_u64(next()).filter(|_| table),
                    no_stats: false,
                    data_size: parse_u64(next()),
                    index_size: parse_u64(next()),
                    engine: next().unwrap_or_default(),
                    collation: next().unwrap_or_default(),
                    auto_increment: parse_u64(next()),
                    created: next().unwrap_or_default(),
                    updated: next().unwrap_or_default(),
                    owner: String::new(),
                    comment: next().filter(|_| table).unwrap_or_default(),
                }
            })
            .collect())
    }

    /// 用文本协议执行（SHOW CREATE 这类语句），值转成可选字符串。
    async fn text_rows(&mut self, sql: &str) -> DbResult<Vec<Vec<Option<String>>>> {
        let codec = self.codec;
        let r: Result<Vec<Row>, _> = self.conn.query(&*codec.encode(sql)).await;
        let rows = self.check(r)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                r.unwrap()
                    .into_iter()
                    .map(|v| value_text(codec, v))
                    .collect()
            })
            .collect())
    }

    /// 用文本协议执行多条语句，取每个结果集的第一行。某条出错时后面的不再执行，
    /// 返回出错前各条的结果和这个错误；错误属于第 `rows.len()` 条语句。
    /// 出错前的每条语句都要有结果行，否则无法区分错误属于哪一条。
    async fn first_rows(
        &mut self,
        sql: &str,
    ) -> (Vec<Option<Vec<Option<String>>>>, Option<DbError>) {
        let codec = self.codec;
        let mut rows = Vec::new();
        let encoded = codec.encode(sql);
        let r = self.conn.query_iter(&*encoded).await;
        let mut result = match r {
            Ok(r) => r,
            Err(e) => return (rows, Some(convert(e))),
        };
        let mut first: Option<Vec<Option<String>>> = None;
        let mut seen = false;
        let err = loop {
            match result.next().await {
                Ok(Some(row)) => {
                    seen = true;
                    if first.is_none() {
                        first = Some(
                            row.unwrap()
                                .into_iter()
                                .map(|v| value_text(codec, v))
                                .collect(),
                        );
                    }
                }
                Ok(None) => {
                    rows.push(first.take());
                    seen = false;
                    if result.is_empty() {
                        break None;
                    }
                }
                // 上一个结果集读完后才读到下一条语句的错误。
                Err(e) => {
                    if seen {
                        rows.push(first.take());
                    }
                    break Some(convert(e));
                }
            }
        };
        drop(result);
        if let Some(e) = &err
            && e.connection_lost
        {
            self.closed.store(true, Ordering::SeqCst);
        }
        (rows, err)
    }

    /// 几张表的外键，按表名分组，每张表的按名称排序；引用同一数据库的表时 ref_schema 为空。
    async fn foreign_keys_in(
        &mut self,
        database: &str,
        tables: &[String],
    ) -> DbResult<HashMap<String, Vec<ForeignKeyDef>>> {
        let params = std::iter::once(database.into())
            .chain(tables.iter().map(|t| t.as_str().into()))
            .collect();
        let sql = format!(
            "SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, \
             k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE \
             FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
             ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
             AND r.TABLE_NAME = k.TABLE_NAME \
             WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME IN ({}) AND k.REFERENCED_TABLE_NAME IS NOT NULL \
             ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
            in_list(tables.len())
        );
        let mut out: HashMap<String, Vec<ForeignKeyDef>> = HashMap::new();
        for r in self.rows(&sql, params).await? {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten().unwrap_or_default();
            let fks = out.entry(next()).or_default();
            let name = next();
            let column = next();
            let ref_schema = next();
            let ref_table = next();
            let ref_column = next();
            match fks.last_mut() {
                Some(fk) if fk.name == name => {
                    fk.columns.push(column);
                    fk.ref_columns.push(ref_column);
                }
                _ => fks.push(ForeignKeyDef {
                    name,
                    columns: vec![column],
                    ref_schema: if ref_schema == database {
                        String::new()
                    } else {
                        ref_schema
                    },
                    ref_table,
                    ref_columns: vec![ref_column],
                    on_update: next(),
                    on_delete: next(),
                }),
            }
        }
        Ok(out)
    }
}

/// n 个占位符：`?, ?, ?`。
fn in_list(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// TABLE_TYPE 对应的对象种类。MariaDB 的序列也在 TABLES 里。
fn table_kind(ty: &str) -> ObjectKind {
    if ty.contains("VIEW") {
        ObjectKind::View
    } else if ty == "SEQUENCE" {
        ObjectKind::Sequence
    } else {
        ObjectKind::Table
    }
}

/// SHOW CREATE TABLE 末尾的分区定义里 PARTITION BY 后面的部分。MySQL 写在 `/*!50100 ... */` 里，MariaDB 直接写出。
fn partition_clause(ddl: &str) -> String {
    let mut found: Option<(usize, bool)> = None;
    let mut offset = 0;
    for line in ddl.split_inclusive('\n') {
        let mut t = line.trim_start();
        let commented = t.starts_with("/*!");
        if commented {
            t = t[3..]
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start();
        }
        if t.starts_with("PARTITION BY ") {
            found = Some((
                offset + (line.len() - t.len()) + "PARTITION BY ".len(),
                commented,
            ));
            break;
        }
        offset += line.len();
    }
    let Some((start, commented)) = found else {
        return String::new();
    };
    let mut s = ddl[start..].trim_end().trim_end_matches(';').trim_end();
    if commented {
        s = s.trim_end_matches("*/").trim_end();
    }
    s.to_string()
}

/// SHOW CREATE 后面的对象类型，以及结果里定义所在的列。
fn show_create(kind: ObjectKind) -> Option<(&'static str, usize)> {
    Some(match kind {
        ObjectKind::Table => ("TABLE", 1),
        ObjectKind::View => ("VIEW", 1),
        ObjectKind::Sequence => ("SEQUENCE", 1),
        ObjectKind::Function => ("FUNCTION", 2),
        ObjectKind::Procedure => ("PROCEDURE", 2),
        ObjectKind::Trigger => ("TRIGGER", 2),
        ObjectKind::Event => ("EVENT", 3),
        ObjectKind::Package | ObjectKind::Type | ObjectKind::Synonym => return None,
        ObjectKind::MaterializedView | ObjectKind::Dictionary => return None,
    })
}

fn finish_ddl(kind: ObjectKind, sql: &str) -> String {
    match kind {
        ObjectKind::Table | ObjectKind::View | ObjectKind::Sequence => terminate(sql),
        _ => with_delimiter(sql),
    }
}

/// 对象不存在的错误：1146 表，1305 例程，1360 触发器，1539 事件。
fn not_found(e: &DbError) -> bool {
    ["1146", "1305", "1360", "1539"]
        .iter()
        .any(|c| e.message.starts_with(&format!("ERROR {c} ")))
}

/// 例程、触发器、事件的定义里有分号，加上 DELIMITER 才能整段执行。
fn with_delimiter(sql: &str) -> String {
    format!("DELIMITER $$\n{}$$\nDELIMITER ;", sql.trim_end())
}

fn value_text(codec: Codec, v: Value) -> Option<String> {
    match v {
        Value::NULL => None,
        Value::Bytes(b) => Some(codec.decode_lossy(&b)),
        v => Some(v.as_sql(true).trim_matches('\'').to_string()),
    }
}

fn is_binary(c: &mysql_async::Column) -> bool {
    c.character_set() == BINARY_CHARSET
        && matches!(
            c.column_type(),
            ColumnType::MYSQL_TYPE_TINY_BLOB
                | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
                | ColumnType::MYSQL_TYPE_LONG_BLOB
                | ColumnType::MYSQL_TYPE_BLOB
                | ColumnType::MYSQL_TYPE_VAR_STRING
                | ColumnType::MYSQL_TYPE_STRING
                | ColumnType::MYSQL_TYPE_VARCHAR
                | ColumnType::MYSQL_TYPE_BIT
                | ColumnType::MYSQL_TYPE_GEOMETRY
        )
}

fn type_name(c: &mysql_async::Column) -> (&'static str, bool) {
    use ColumnType::*;
    let binary = c.character_set() == BINARY_CHARSET;
    let flags = c.flags();
    match c.column_type() {
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => ("DECIMAL", true),
        MYSQL_TYPE_TINY => ("TINYINT", true),
        MYSQL_TYPE_SHORT => ("SMALLINT", true),
        MYSQL_TYPE_INT24 => ("MEDIUMINT", true),
        MYSQL_TYPE_LONG => ("INT", true),
        MYSQL_TYPE_LONGLONG => ("BIGINT", true),
        MYSQL_TYPE_FLOAT => ("FLOAT", true),
        MYSQL_TYPE_DOUBLE => ("DOUBLE", true),
        MYSQL_TYPE_YEAR => ("YEAR", true),
        MYSQL_TYPE_NULL => ("NULL", false),
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => ("TIMESTAMP", false),
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => ("DATE", false),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => ("TIME", false),
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => ("DATETIME", false),
        MYSQL_TYPE_BIT => ("BIT", false),
        MYSQL_TYPE_JSON => ("JSON", false),
        MYSQL_TYPE_ENUM => ("ENUM", false),
        MYSQL_TYPE_SET => ("SET", false),
        MYSQL_TYPE_GEOMETRY => ("GEOMETRY", false),
        MYSQL_TYPE_VECTOR => ("VECTOR", false),
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            if binary {
                ("BLOB", false)
            } else {
                ("TEXT", false)
            }
        }
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => ("ENUM", false),
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => ("SET", false),
        MYSQL_TYPE_STRING => {
            if binary {
                ("BINARY", false)
            } else {
                ("CHAR", false)
            }
        }
        MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR => {
            if binary {
                ("VARBINARY", false)
            } else {
                ("VARCHAR", false)
            }
        }
        _ => ("", false),
    }
}

fn columns_of(codec: Codec, cols: &[mysql_async::Column]) -> Vec<Column> {
    cols.iter()
        .map(|c| {
            let (t, numeric) = type_name(c);
            // 表达式和常量的原始表名、列名为空；派生表合并到外层查询时给的是底层的表。
            let source =
                (!c.org_table_ref().is_empty() && !c.org_name_ref().is_empty()).then(|| {
                    ColumnSource {
                        database: codec.decode_lossy(c.schema_ref()),
                        schema: String::new(),
                        table: codec.decode_lossy(c.org_table_ref()),
                        column: codec.decode_lossy(c.org_name_ref()),
                    }
                });
            Column {
                name: codec.decode_lossy(c.name_ref()),
                type_name: t.to_string(),
                numeric,
                source,
            }
        })
        .collect()
}

fn cells(codec: Codec, row: Row, binary: &[bool], bin_limit: usize) -> Vec<Cell> {
    row.unwrap()
        .into_iter()
        .enumerate()
        .map(|(i, v)| match v {
            Value::NULL => Cell::Null,
            Value::Bytes(b) if binary.get(i).copied().unwrap_or(false) => {
                Cell::bin_upto(&b, bin_limit)
            }
            Value::Bytes(b) => match codec.decode(b) {
                Ok(s) => Cell::Text(s),
                Err(b) => Cell::bin_upto(&b, bin_limit),
            },
            v => Cell::Text(v.as_sql(true).trim_matches('\'').to_string()),
        })
        .collect()
}

#[async_trait]
impl Session for MysqlSession {
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn in_transaction(&self) -> Option<bool> {
        self.in_tx
    }

    async fn execute(&mut self, sql: &str, sink: &mut dyn ResultSink) -> DbResult<()> {
        let r = self.run(sql, sink).await;
        self.in_tx = None;
        if !self.is_closed() {
            // 出错的响应不带事务状态，要再问一次：死锁会回滚整个事务，出错的 DDL 已经隐式提交。
            if self.conn.last_ok_packet().is_none() {
                let _ = self.ping().await;
            }
            self.in_tx = self.conn.last_ok_packet().map(|p| {
                p.status_flags()
                    .contains(StatusFlags::SERVER_STATUS_IN_TRANS)
            });
        }
        r
    }

    async fn ping(&mut self) -> DbResult<()> {
        let r = self.conn.ping().await;
        self.check(r)
    }

    async fn use_database(&mut self, database: &str) -> DbResult<()> {
        let sql = format!("USE `{}`", database.replace('`', "``"));
        let r = self.conn.query_drop(&*self.codec.encode(&sql)).await;
        self.check(r)
    }

    /// 不能用预处理语句：它在准备时的数据库里执行，USE 之后再用缓存的语句仍返回原来的库。
    async fn current_database(&mut self) -> DbResult<String> {
        Ok(self
            .text_rows("SELECT DATABASE()")
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .unwrap_or_default())
    }

    async fn server_version(&mut self) -> DbResult<String> {
        Ok(self
            .rows("SELECT VERSION()", vec![])
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .unwrap_or_default())
    }

    async fn databases(&mut self) -> DbResult<Vec<String>> {
        Ok(self
            .rows(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME",
                vec![],
            )
            .await?
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .collect())
    }

    async fn schemas(&mut self) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn objects(&mut self, database: &str, _schema: &str) -> DbResult<Vec<DbObject>> {
        let text =
            |v: &mut std::vec::IntoIter<Option<String>>| v.next().flatten().unwrap_or_default();
        let mut out = Vec::new();
        if self.dictionary {
            for r in self
                .rows(
                    "SELECT TABLE_NAME, TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
                    vec![database.into()],
                )
                .await?
            {
                let mut it = r.into_iter();
                let name = text(&mut it);
                let kind = table_kind(&text(&mut it));
                let mut comment = text(&mut it);
                // 视图的 TABLE_COMMENT 固定是 VIEW。
                if kind != ObjectKind::Table {
                    comment.clear();
                }
                out.push(DbObject::new(name, kind, comment));
            }
        } else {
            // SHOW FULL TABLES 只读表的类型，不打开表定义；注释由 table_comments 补上。
            let sql = format!(
                "SHOW FULL TABLES FROM {}",
                super::DbKind::Mysql.quote_ident(database)
            );
            for r in self.text_rows(&sql).await? {
                let mut it = r.into_iter();
                let name = text(&mut it);
                let kind = table_kind(&text(&mut it));
                out.push(DbObject::new(name, kind, String::new()));
            }
            out.sort_by_cached_key(|o| o.name.to_lowercase());
        }
        for r in self
            .rows(
                "SELECT ROUTINE_NAME, ROUTINE_TYPE, ROUTINE_COMMENT FROM information_schema.ROUTINES \
                 WHERE ROUTINE_SCHEMA = ? ORDER BY ROUTINE_NAME",
                vec![database.into()],
            )
            .await?
        {
            let mut it = r.into_iter();
            let name = text(&mut it);
            let kind = if text(&mut it) == "PROCEDURE" {
                ObjectKind::Procedure
            } else {
                ObjectKind::Function
            };
            out.push(DbObject::new(name, kind, text(&mut it)));
        }
        for r in self
            .rows(
                "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS \
                 WHERE TRIGGER_SCHEMA = ? ORDER BY TRIGGER_NAME",
                vec![database.into()],
            )
            .await?
        {
            let mut it = r.into_iter();
            let mut o = DbObject::new(text(&mut it), ObjectKind::Trigger, String::new());
            o.table = text(&mut it);
            out.push(o);
        }
        for r in self
            .rows(
                "SELECT EVENT_NAME, EVENT_COMMENT FROM information_schema.EVENTS \
                 WHERE EVENT_SCHEMA = ? ORDER BY EVENT_NAME",
                vec![database.into()],
            )
            .await?
        {
            let mut it = r.into_iter();
            out.push(DbObject::new(
                text(&mut it),
                ObjectKind::Event,
                text(&mut it),
            ));
        }
        Ok(out)
    }

    async fn table_comments(
        &mut self,
        database: &str,
        _schema: &str,
    ) -> DbResult<Vec<(String, String)>> {
        if self.dictionary {
            return Ok(Vec::new());
        }
        Ok(self
            .rows(
                "SELECT TABLE_NAME, TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?",
                vec![database.into()],
            )
            .await?
            .into_iter()
            .filter_map(|r| {
                let mut it = r.into_iter().map(Option::unwrap_or_default);
                let (name, kind, comment) = (it.next()?, it.next()?, it.next()?);
                (table_kind(&kind) == ObjectKind::Table && !comment.is_empty()).then_some((name, comment))
            })
            .collect())
    }

    async fn relations(&mut self) -> DbResult<Vec<Relation>> {
        let sql = format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
             WHERE TABLE_TYPE <> 'SEQUENCE' ORDER BY TABLE_NAME, TABLE_SCHEMA LIMIT {MAX_RELATIONS}"
        );
        Ok(self
            .rows(&sql, vec![])
            .await?
            .into_iter()
            .map(|r| {
                let mut it = r.into_iter().map(Option::unwrap_or_default);
                let mut next = || it.next().unwrap_or_default();
                Relation {
                    database: next(),
                    name: next(),
                    kind: table_kind(&next()),
                    schema: String::new(),
                }
            })
            .collect())
    }

    async fn table_stats(&mut self, database: &str, _schema: &str) -> DbResult<Vec<TableStat>> {
        self.stats(database, None).await
    }

    async fn table_stat(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Option<TableStat>> {
        // 表名不区分大小写时可能查到多张，优先取名称完全一致的。
        let mut list = self.stats(database, Some(table)).await?;
        let exact = list.iter().position(|s| s.name == table);
        Ok(exact.map(|i| list.swap_remove(i)).or_else(|| list.pop()))
    }

    async fn database_info(&mut self, database: &str, _schema: &str) -> DbResult<DatabaseInfo> {
        let row = self
            .rows(
                "SELECT s.DEFAULT_CHARACTER_SET_NAME, s.DEFAULT_COLLATION_NAME, \
                 (SELECT SUM(t.DATA_LENGTH + t.INDEX_LENGTH) FROM information_schema.TABLES t \
                  WHERE t.TABLE_SCHEMA = s.SCHEMA_NAME) \
                 FROM information_schema.SCHEMATA s WHERE s.SCHEMA_NAME = ?",
                vec![database.into()],
            )
            .await?
            .pop()
            .unwrap_or_default();
        let mut it = row.into_iter();
        let mut next = || it.next().flatten();
        Ok(DatabaseInfo {
            charset: next().unwrap_or_default(),
            collation: next().unwrap_or_default(),
            size: parse_u64(next()),
            ..Default::default()
        })
    }

    async fn ddl(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<String>> {
        let Some((what, col)) = show_create(obj.kind) else {
            return Ok(None);
        };
        let name = super::DbKind::Mysql.qualified(database, "", &obj.name);
        let rows = match self.text_rows(&format!("SHOW CREATE {what} {name}")).await {
            Ok(r) => r,
            Err(e) if not_found(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().nth(col).flatten())
            .map(|sql| finish_ddl(obj.kind, &sql)))
    }

    /// 每批最多 100 条 SHOW CREATE 一起发送。某条出错时后面的不再执行：
    /// 对象不存在时记为 None，从下一个接着发，其他错误直接返回。
    async fn ddls(
        &mut self,
        database: &str,
        _schema: &str,
        objs: &[ObjRef],
    ) -> DbResult<Vec<Option<String>>> {
        let mut out = vec![None; objs.len()];
        let todo: Vec<(usize, &str, usize)> = objs
            .iter()
            .enumerate()
            .filter_map(|(i, o)| show_create(o.kind).map(|(what, col)| (i, what, col)))
            .collect();
        let mut start = 0;
        while start < todo.len() {
            let batch = &todo[start..(start + 100).min(todo.len())];
            let sql = batch
                .iter()
                .map(|&(i, what, _)| {
                    format!(
                        "SHOW CREATE {what} {}",
                        super::DbKind::Mysql.qualified(database, "", &objs[i].name)
                    )
                })
                .collect::<Vec<_>>()
                .join(";\n");
            let (rows, err) = self.first_rows(&sql).await;
            for (&(i, _, col), row) in batch.iter().zip(&rows) {
                out[i] = row
                    .as_ref()
                    .and_then(|r| r.get(col).cloned().flatten())
                    .map(|sql| finish_ddl(objs[i].kind, &sql));
            }
            match err {
                Some(e) if !not_found(&e) => return Err(e),
                Some(_) => start += rows.len() + 1,
                None => start += batch.len(),
            }
        }
        Ok(out)
    }

    async fn columns(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ColumnInfo>> {
        let rows = self
            .rows(
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA, \
                 COLUMN_COMMENT FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                vec![database.into(), table.into()],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let mut it = r.into_iter();
                let mut next = || it.next().flatten();
                let name = next().unwrap_or_default();
                let type_name = next().unwrap_or_default();
                let nullable = next().is_some_and(|v| v == "YES");
                let default = next();
                let primary_key = next().is_some_and(|v| v == "PRI");
                let extra = next().unwrap_or_default().to_ascii_uppercase();
                let comment = next().unwrap_or_default();
                let (value_kind, options) = value_options(&type_name);
                ColumnInfo {
                    name,
                    type_name,
                    nullable,
                    default,
                    primary_key,
                    auto_increment: extra.contains("AUTO_INCREMENT"),
                    // MySQL 8 的表达式默认值是 DEFAULT_GENERATED，不是生成列。
                    generated: [
                        "VIRTUAL GENERATED",
                        "STORED GENERATED",
                        "PERSISTENT GENERATED",
                    ]
                    .iter()
                    .any(|g| extra.contains(g)),
                    comment,
                    value_kind,
                    options,
                }
            })
            .collect())
    }

    async fn unique_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<Vec<String>>> {
        let rows = self
            .rows(
                "SELECT INDEX_NAME, COLUMN_NAME FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND NON_UNIQUE = 0 \
                 AND INDEX_NAME <> 'PRIMARY' ORDER BY INDEX_NAME, SEQ_IN_INDEX",
                vec![database.into(), table.into()],
            )
            .await?;
        let rows: Vec<(String, Option<String>)> = rows
            .into_iter()
            .map(|r| {
                let mut it = r.into_iter();
                (it.next().flatten().unwrap_or_default(), it.next().flatten())
            })
            .collect();
        // 含表达式的索引没有列名，剩下的列单独不唯一，不能用来定位行。
        let exprs: HashSet<String> = rows
            .iter()
            .filter(|(_, c)| c.is_none())
            .map(|(n, _)| n.clone())
            .collect();
        Ok(super::group_keys(rows.into_iter().filter_map(|(n, c)| {
            if exprs.contains(&n) {
                None
            } else {
                Some((n, c?))
            }
        })))
    }

    async fn table_def(
        &mut self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> DbResult<Option<TableDef>> {
        Ok(self
            .table_defs(database, schema, &[table.to_string()])
            .await?
            .pop())
    }

    /// 每类信息一条查询，按表名分到各张表。
    async fn table_defs(
        &mut self,
        database: &str,
        _schema: &str,
        tables: &[String],
    ) -> DbResult<Vec<TableDef>> {
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        let names = in_list(tables.len());
        let params = || -> Vec<Value> {
            std::iter::once(database.into())
                .chain(tables.iter().map(|t| t.as_str().into()))
                .collect()
        };
        let mut defs: Vec<TableDef> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let fresh = self.fresh_stats().await;
        let tables_rows = self
            .rows(
                &format!(
                    "SELECT t.TABLE_NAME, t.ENGINE, t.TABLE_COLLATION, t.AUTO_INCREMENT, t.TABLE_COMMENT, c.CHARACTER_SET_NAME, \
                     t.ROW_FORMAT, t.CREATE_OPTIONS \
                     FROM information_schema.TABLES t LEFT JOIN information_schema.COLLATION_CHARACTER_SET_APPLICABILITY c \
                     ON c.COLLATION_NAME = t.TABLE_COLLATION \
                     WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME IN ({names}) AND t.TABLE_TYPE = 'BASE TABLE'"
                ),
                params(),
            )
            .await;
        self.restore_stats(fresh).await;
        for r in tables_rows? {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten();
            let name = next().unwrap_or_default();
            at.insert(name.clone(), defs.len());
            let mut t = TableDef {
                name,
                engine: next().unwrap_or_default(),
                collation: next().unwrap_or_default(),
                auto_increment: parse_u64(next()),
                comment: next().unwrap_or_default(),
                charset: next().unwrap_or_default(),
                ..Default::default()
            };
            // ROW_FORMAT 列是实际在用的格式（Dynamic、Compact…）。CREATE_OPTIONS 里的
            // row_format 只在建表时写明了才有：InnoDB 默认就是 DYNAMIC 时，两张表
            // SHOW CREATE 都是 ROW_FORMAT=DYNAMIC，但只有显式写过的那张选项里带它。
            // 按选项比较会每次都显示要改，而且 ALTER 成 DYNAMIC 之后等于默认值，下次读出来还是没有。
            let actual_rf = next().unwrap_or_default();
            let mut explicit_rf = String::new();
            for opt in next().unwrap_or_default().split_whitespace() {
                let (k, v) = opt.split_once('=').unwrap_or((opt, ""));
                if k.eq_ignore_ascii_case("row_format") {
                    explicit_rf = v.to_string();
                } else if k.eq_ignore_ascii_case("key_block_size") {
                    t.key_block_size = v.parse::<u32>().ok().filter(|n| *n > 0);
                } else if k.eq_ignore_ascii_case("partitioned") {
                    // 分区定义 information_schema 里拼不全，下面从 SHOW CREATE TABLE 里取。
                    t.partition_by = "?".into();
                }
            }
            t.row_format = mysql_row_format(&actual_rf, &explicit_rf);
            defs.push(t);
        }
        if defs.is_empty() {
            return Ok(defs);
        }
        let partitioned: Vec<ObjRef> = defs
            .iter()
            .filter(|t| !t.partition_by.is_empty())
            .map(|t| ObjRef {
                kind: ObjectKind::Table,
                name: t.name.clone(),
                table: String::new(),
                args: String::new(),
            })
            .collect();
        if !partitioned.is_empty() {
            let ddls = self.ddls(database, "", &partitioned).await?;
            for (o, ddl) in partitioned.iter().zip(ddls) {
                let i = at[&o.name];
                defs[i].partition_by = ddl.as_deref().map(partition_clause).unwrap_or_default();
            }
        }
        let mariadb = self.server_version().await?.contains("MariaDB");

        for r in self
            .rows(
                &format!(
                    "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, \
                     CHARACTER_SET_NAME, COLLATION_NAME, GENERATION_EXPRESSION FROM information_schema.COLUMNS \
                     WHERE TABLE_SCHEMA = ? AND TABLE_NAME IN ({names}) ORDER BY TABLE_NAME, ORDINAL_POSITION"
                ),
                params(),
            )
            .await?
        {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten();
            let Some(&i) = at.get(&next().unwrap_or_default()) else {
                continue;
            };
            let t = &mut defs[i];
            let name = next().unwrap_or_default();
            let data_type = next().unwrap_or_default();
            let not_null = next().is_some_and(|v| v == "NO");
            let default = next();
            let extra = next().unwrap_or_default();
            let comment = next().unwrap_or_default();
            let mut charset = next().unwrap_or_default();
            let mut collation = next().unwrap_or_default();
            let generated = next().map(|g| unescape(&g)).unwrap_or_default();
            // 和表的默认值相同时不单独写出。
            if collation == t.collation {
                charset.clear();
                collation.clear();
            }
            let upper = extra.to_ascii_uppercase();
            let is_generated = !generated.is_empty() && upper.contains("GENERATED") && !upper.contains("DEFAULT_GENERATED");
            let on_update = upper
                .find("ON UPDATE ")
                .map(|i| extra[i + "ON UPDATE ".len()..].trim().to_string())
                .unwrap_or_default();
            t.columns.push(ColumnDef {
                orig: name.clone(),
                name,
                default: if is_generated { String::new() } else { mysql_default(default, &data_type, &upper, mariadb) },
                data_type,
                not_null,
                auto_increment: upper.contains("AUTO_INCREMENT"),
                stored: upper.contains("STORED") || upper.contains("PERSISTENT"),
                generated: if is_generated { generated } else { String::new() },
                on_update,
                charset,
                collation,
                comment,
                ..Default::default()
            });
        }

        // EXPRESSION 列（函数索引）从 8.0.13 开始才有。
        let index_sql = |expr: &str| {
            format!(
                "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME, COLLATION, SUB_PART, INDEX_TYPE{expr} \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME IN ({names}) \
                 ORDER BY TABLE_NAME, INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX"
            )
        };
        let index_rows = match self.rows(&index_sql(", EXPRESSION"), params()).await {
            Ok(r) => r,
            Err(_) => self.rows(&index_sql(""), params()).await?,
        };
        for r in index_rows {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten();
            let Some(&i) = at.get(&next().unwrap_or_default()) else {
                continue;
            };
            let t = &mut defs[i];
            let name = next().unwrap_or_default();
            let unique = next().is_some_and(|v| v == "0");
            let column = next().unwrap_or_default();
            let desc = next().is_some_and(|v| v == "D");
            let length = next().and_then(|v| v.parse().ok());
            let ty = next().unwrap_or_default().to_ascii_uppercase();
            let expr = next().map(|e| unescape(&e)).unwrap_or_default();
            if name == "PRIMARY" {
                t.primary_key.push(column);
                continue;
            }
            let part = IndexPart {
                column,
                expr,
                length,
                desc,
            };
            match t.indexes.last_mut() {
                Some(idx) if idx.name == name => idx.columns.push(part),
                _ => {
                    let special = ty == "FULLTEXT" || ty == "SPATIAL";
                    t.indexes.push(IndexDef {
                        name,
                        columns: vec![part],
                        unique,
                        kind: if special { ty.clone() } else { String::new() },
                        method: if special { String::new() } else { ty },
                        ..Default::default()
                    });
                }
            }
        }

        let mut fks = self.foreign_keys_in(database, tables).await?;
        for t in &mut defs {
            t.foreign_keys = fks.remove(&t.name).unwrap_or_default();
        }

        // CHECK 约束从 MySQL 8.0.16、MariaDB 10.2 开始才有，更早的版本查询失败时忽略。
        if let Ok(rows) = self
            .rows(
                &format!(
                    "SELECT t.TABLE_NAME, c.CONSTRAINT_NAME, c.CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS c \
                     JOIN information_schema.TABLE_CONSTRAINTS t \
                     ON t.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND t.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
                     WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME IN ({names}) AND t.CONSTRAINT_TYPE = 'CHECK' \
                     ORDER BY t.TABLE_NAME, c.CONSTRAINT_NAME"
                ),
                params(),
            )
            .await
        {
            for r in rows {
                let mut it = r.into_iter();
                let Some(&i) = at.get(&it.next().flatten().unwrap_or_default()) else {
                    continue;
                };
                let name = it.next().flatten().unwrap_or_default();
                let expr = unescape(&it.next().flatten().unwrap_or_default());
                defs[i].checks.push(CheckDef { name, expr: strip_parens(&expr).to_string() });
            }
        }

        // 按要求的顺序返回；表名大小写可能和请求的不同（lower_case_table_names）。
        let pos: HashMap<String, usize> = tables
            .iter()
            .enumerate()
            .map(|(i, t)| (t.to_lowercase(), i))
            .collect();
        defs.sort_by_key(|t| {
            pos.get(&t.name.to_lowercase())
                .copied()
                .unwrap_or(usize::MAX)
        });
        Ok(defs)
    }

    async fn foreign_keys(
        &mut self,
        database: &str,
        _schema: &str,
        table: &str,
    ) -> DbResult<Vec<ForeignKeyDef>> {
        let tables = [table.to_string()];
        Ok(self
            .foreign_keys_in(database, &tables)
            .await?
            .into_values()
            .next()
            .unwrap_or_default())
    }

    async fn design_info(&mut self) -> DbResult<DesignInfo> {
        let engines = self
            .text_rows("SHOW ENGINES")
            .await?
            .into_iter()
            .filter_map(|r| {
                let mut it = r.into_iter();
                let name = it.next().flatten()?;
                let support = it.next().flatten().unwrap_or_default();
                (support == "YES" || support == "DEFAULT").then_some(name)
            })
            .collect();
        let (charsets, collations) = self.charsets().await?;
        Ok(DesignInfo {
            types: MYSQL_TYPES.iter().map(|s| s.to_string()).collect(),
            engines,
            charsets,
            collations,
            index_kinds: vec!["FULLTEXT".into(), "SPATIAL".into()],
            index_methods: vec!["BTREE".into(), "HASH".into()],
            fk_rules: FK_RULES.iter().map(|s| s.to_string()).collect(),
            sizes: mysql_type_sizes(),
            ..Default::default()
        })
    }

    async fn database_options(&mut self) -> DbResult<DatabaseOptions> {
        let (charsets, collations) = self.charsets().await?;
        let server = self
            .text_rows("SELECT @@character_set_server, @@collation_server")
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut it = server.into_iter().map(Option::unwrap_or_default);
        Ok(DatabaseOptions {
            charsets,
            collations,
            charset: it.next().unwrap_or_default(),
            collation: it.next().unwrap_or_default(),
        })
    }

    async fn view_def(
        &mut self,
        database: &str,
        _schema: &str,
        view: &str,
    ) -> DbResult<Option<ViewDef>> {
        let name = super::DbKind::Mysql.qualified(database, "", view);
        let rows = match self.text_rows(&format!("SHOW CREATE VIEW {name}")).await {
            Ok(r) => r,
            // 1347：对象不是视图。
            Err(e) if not_found(&e) || e.message.starts_with("ERROR 1347 ") => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(sql) = rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().nth(1).flatten())
        else {
            return Ok(None);
        };
        let mut v = parse_create_view(&sql)
            .ok_or_else(|| DbError::new(format!("无法解析视图定义：{sql}")))?;
        v.name = view.to_string();
        Ok(Some(v))
    }

    async fn routine_def(
        &mut self,
        database: &str,
        _schema: &str,
        obj: &ObjRef,
    ) -> DbResult<Option<RoutineDef>> {
        let what = match obj.kind {
            ObjectKind::Function => "FUNCTION",
            ObjectKind::Procedure => "PROCEDURE",
            ObjectKind::Event => "EVENT",
            _ => return Ok(None),
        };
        let name = super::DbKind::Mysql.qualified(database, "", &obj.name);
        let rows = match self.text_rows(&format!("SHOW CREATE {what} {name}")).await {
            Ok(r) => r,
            Err(e) if not_found(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let col = if obj.kind == ObjectKind::Event { 3 } else { 2 };
        // 没有权限查看定义时这一列为 NULL。
        let Some(source) = rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().nth(col).flatten())
        else {
            return Ok(None);
        };
        let mut def = RoutineDef {
            source,
            ..Default::default()
        };
        if obj.kind == ObjectKind::Event {
            return Ok(Some(def));
        }
        for r in self
            .rows(
                "SELECT ORDINAL_POSITION, PARAMETER_MODE, PARAMETER_NAME, DTD_IDENTIFIER \
                 FROM information_schema.PARAMETERS \
                 WHERE SPECIFIC_SCHEMA = ? AND SPECIFIC_NAME = ? AND ROUTINE_TYPE = ? \
                 ORDER BY ORDINAL_POSITION",
                vec![database.into(), obj.name.as_str().into(), what.into()],
            )
            .await?
        {
            let mut it = r.into_iter();
            let mut next = || it.next().flatten().unwrap_or_default();
            let (pos, mode, name, data_type) = (next(), next(), next(), next());
            // 第 0 个是函数的返回值。
            if pos == "0" {
                def.returns = data_type;
            } else {
                def.params.push(RoutineParam {
                    name,
                    mode,
                    data_type,
                    ..Default::default()
                });
            }
        }
        Ok(Some(def))
    }

    async fn processes(&mut self) -> DbResult<Grid> {
        query_grid(
            self,
            "SELECT ID, USER, HOST, DB, COMMAND, TIME, STATE, INFO \
             FROM information_schema.PROCESSLIST ORDER BY ID",
        )
        .await
    }

    async fn kill(&mut self, id: &str, query_only: bool) -> DbResult<()> {
        let id = super::process_id(id)?;
        let sql = if query_only {
            format!("KILL QUERY {id}")
        } else {
            format!("KILL {id}")
        };
        self.execute(&sql, &mut Collect::default()).await
    }

    async fn variables(&mut self, status: bool, global: bool) -> DbResult<Vec<Variable>> {
        let sql = format!(
            "SHOW {} {}",
            if global { "GLOBAL" } else { "SESSION" },
            if status { "STATUS" } else { "VARIABLES" }
        );
        query_variables(self, &sql).await
    }

    async fn lint_info(&mut self, database: &str) -> DbResult<LintInfo> {
        let row = self
            .rows(
                "SELECT CONCAT(VERSION(), ' ', @@version_comment), @@lower_case_table_names",
                vec![],
            )
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut it = row.into_iter().map(Option::unwrap_or_default);
        let version = it.next().unwrap_or_default();
        let case_sensitive = it.next().is_some_and(|v| v.trim() == "0");
        let search: Vec<String> = if database.is_empty() {
            Vec::new()
        } else {
            vec![database.to_string()]
        };
        let all = self
            .rows(
                &format!(
                    "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES LIMIT {}",
                    MAX_LINT_RELATIONS + 1
                ),
                vec![],
            )
            .await?;
        if all.len() <= MAX_LINT_RELATIONS {
            let scopes = self
                .rows(
                    "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA",
                    vec![],
                )
                .await?
                .into_iter()
                .filter_map(|r| r.into_iter().next().flatten())
                .collect();
            let relations = all
                .into_iter()
                .filter_map(|r| {
                    let mut it = r.into_iter();
                    Some((it.next().flatten()?, it.next().flatten()?))
                })
                .collect();
            return Ok(LintInfo {
                version,
                case_sensitive,
                search,
                scopes,
                all_scopes: true,
                relations,
            });
        }
        if database.is_empty() {
            return Ok(LintInfo {
                version,
                case_sensitive,
                ..LintInfo::default()
            });
        }
        let relations = self
            .rows(
                "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?",
                vec![database.into()],
            )
            .await?
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .map(|t| (database.to_string(), t))
            .collect();
        Ok(LintInfo {
            version,
            case_sensitive,
            search,
            relations,
            ..LintInfo::default()
        })
    }

    async fn user_info(&mut self) -> DbResult<UserInfo> {
        let sql_mode = self
            .rows("SELECT @@SESSION.sql_mode", vec![])
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .unwrap_or_default();
        let plugins = self
            .rows(
                "SELECT PLUGIN_NAME FROM information_schema.PLUGINS \
                 WHERE PLUGIN_TYPE = 'AUTHENTICATION' AND PLUGIN_STATUS = 'ACTIVE' ORDER BY PLUGIN_NAME",
                vec![],
            )
            .await?
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .collect();
        let columns = self.static_privileges().await?;
        // MySQL 8.0 起 SHOW PRIVILEGES 里还有动态权限，它们不在 mysql.user 的列里。
        let dynamic = !self.mariadb && self.version.0 >= 8;
        let global = self
            .text_rows("SHOW PRIVILEGES")
            .await?
            .into_iter()
            .filter_map(|r| {
                let mut it = r.into_iter();
                let name = it.next().flatten()?.to_uppercase();
                let comment = it.nth(1).flatten().unwrap_or_default();
                Some(Privilege { name, comment })
            })
            .filter(|p| !matches!(p.name.as_str(), "USAGE" | "GRANT OPTION" | "PROXY"))
            .filter(|p| dynamic || columns.contains(&p.name))
            .collect();
        let options = self.account_options();
        let roles = self.mariadb || self.version.0 >= 8;
        let routine = ["EXECUTE", "ALTER ROUTINE"];
        Ok(UserInfo {
            host: true,
            plugins,
            password_expire: options,
            lock: options,
            global,
            levels: vec![
                LevelInfo::new(GrantLevel::Database, MYSQL_DB_PRIVILEGES, true),
                LevelInfo::new(GrantLevel::Table, MYSQL_TABLE_PRIVILEGES, true),
                LevelInfo::new(
                    GrantLevel::Column,
                    &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
                    false,
                ),
                LevelInfo::new(GrantLevel::Function, &routine, true),
                LevelInfo::new(GrantLevel::Procedure, &routine, true),
            ],
            roles,
            role_host: roles && !self.mariadb,
            default_roles: roles,
            single_default_role: self.mariadb,
            resource_limits: true,
            mariadb: self.mariadb,
            backslash_escapes: !sql_mode.to_uppercase().contains("NO_BACKSLASH_ESCAPES"),
            ..UserInfo::default()
        })
    }

    async fn users(&mut self) -> DbResult<Vec<UserItem>> {
        let current = self
            .rows("SELECT CURRENT_USER()", vec![])
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .unwrap_or_default();
        let current = current
            .rsplit_once('@')
            .map(|(u, h)| (u.to_string(), h.to_string()));
        let roles_sql = if self.mariadb {
            Some("SELECT User, Host FROM mysql.user WHERE is_role = 'Y'")
        } else if self.version.0 >= 8 {
            Some(MYSQL8_ROLES)
        } else {
            None
        };
        let pair = |r: Vec<Option<String>>| {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            (it.next().unwrap_or_default(), it.next().unwrap_or_default())
        };
        let roles: Vec<(String, String)> = match roles_sql {
            Some(sql) => self
                .rows(sql, vec![])
                .await?
                .into_iter()
                .map(pair)
                .collect(),
            None => Vec::new(),
        };
        Ok(self
            .rows(
                "SELECT User, Host FROM mysql.user ORDER BY User, Host",
                vec![],
            )
            .await?
            .into_iter()
            .map(pair)
            .map(|(name, host)| {
                let key = (name, host);
                UserItem {
                    role: roles.contains(&key),
                    current: current.as_ref() == Some(&key),
                    system: false,
                    name: key.0,
                    host: key.1,
                }
            })
            .collect())
    }

    async fn user_def(
        &mut self,
        name: &str,
        host: &str,
        _database: &str,
    ) -> DbResult<Option<UserDef>> {
        let account = || -> Vec<Value> { vec![name.into(), host.into()] };
        let Some(row) = self
            .named_rows(
                "SELECT * FROM mysql.user WHERE User = ? AND Host = ?",
                account(),
            )
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let yes = |r: &HashMap<String, String>, k: &str| {
            r.get(k).is_some_and(|v| v.eq_ignore_ascii_case("Y"))
        };
        let num = |k: &str| {
            row.get(k)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(0)
        };
        let mut def = UserDef {
            name: name.to_string(),
            host: host.to_string(),
            plugin: row.get("plugin").cloned().unwrap_or_default(),
            expired: yes(&row, "password_expired"),
            locked: yes(&row, "account_locked"),
            global_grant: yes(&row, "grant_priv"),
            max_queries: num("max_questions"),
            max_updates: num("max_updates"),
            max_connections: num("max_connections"),
            max_user_connections: num("max_user_connections"),
            ..UserDef::default()
        };
        def.role = if self.mariadb {
            yes(&row, "is_role")
        } else {
            self.version.0 >= 8
                && def.locked
                && def.expired
                && row
                    .get("authentication_string")
                    .is_none_or(|v| v.is_empty())
        };
        let mut lifetime = row.get("password_lifetime").cloned();
        // MariaDB 的 mysql.user 视图里没有有效期和锁定，在 global_priv 的 JSON 里。
        if self.mariadb && self.account_options() {
            let r = self
                .rows(
                    "SELECT JSON_VALUE(Priv, '$.password_lifetime'), JSON_VALUE(Priv, '$.account_locked') \
                     FROM mysql.global_priv WHERE User = ? AND Host = ?",
                    account(),
                )
                .await?
                .pop()
                .unwrap_or_default();
            let mut it = r.into_iter();
            lifetime = it.next().flatten();
            def.locked = it.next().flatten().is_some_and(|v| v == "true" || v == "1");
        }
        match lifetime.as_deref().map(str::trim) {
            None | Some("") => {}
            Some("0") => def.expire = "never".into(),
            Some(n) => {
                def.expire = "interval".into();
                def.expire_days = n.parse().unwrap_or(0);
            }
        }
        def.global = row
            .iter()
            .filter(|(_, v)| v.eq_ignore_ascii_case("Y"))
            .filter_map(|(k, _)| column_privilege(k))
            .collect();
        if !self.mariadb && self.version.0 >= 8 {
            let dynamic = self
                .rows(
                    "SELECT PRIV FROM mysql.global_grants WHERE USER = ? AND HOST = ?",
                    account(),
                )
                .await?;
            def.global.extend(
                dynamic
                    .into_iter()
                    .filter_map(|r| r.into_iter().next().flatten())
                    .map(|p| p.to_uppercase()),
            );
        }
        def.global.sort();
        def.global.dedup();

        for r in self
            .named_rows(
                "SELECT * FROM mysql.db WHERE User = ? AND Host = ?",
                account(),
            )
            .await?
        {
            let mut privileges: Vec<String> = r
                .iter()
                .filter(|(_, v)| v.eq_ignore_ascii_case("Y"))
                .filter_map(|(k, _)| column_privilege(k))
                .collect();
            privileges.sort();
            let grant_option = yes(&r, "grant_priv");
            if privileges.is_empty() && !grant_option {
                continue;
            }
            def.grants.push(Grant {
                level: GrantLevel::Database,
                database: r.get("db").cloned().unwrap_or_default(),
                privileges,
                grant_option,
                ..Grant::default()
            });
        }
        for r in self
            .rows("SELECT Db, Table_name, Table_priv FROM mysql.tables_priv WHERE User = ? AND Host = ?", account())
            .await?
        {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            let (database, table, set) = (it.next().unwrap_or_default(), it.next().unwrap_or_default(), it.next().unwrap_or_default());
            let (privileges, grant_option) = table_privileges(&set);
            if privileges.is_empty() && !grant_option {
                continue;
            }
            def.grants.push(Grant { level: GrantLevel::Table, database, name: table, privileges, grant_option, ..Grant::default() });
        }
        for r in self
            .rows(
                "SELECT Db, Table_name, Column_name, Column_priv FROM mysql.columns_priv WHERE User = ? AND Host = ?",
                account(),
            )
            .await?
        {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            let (database, table, column) = (it.next().unwrap_or_default(), it.next().unwrap_or_default(), it.next().unwrap_or_default());
            let (privileges, _) = table_privileges(&it.next().unwrap_or_default());
            if privileges.is_empty() {
                continue;
            }
            def.grants.push(Grant { level: GrantLevel::Column, database, name: table, column, privileges, ..Grant::default() });
        }
        for r in self
            .rows(
                "SELECT Db, Routine_name, Routine_type, Proc_priv FROM mysql.procs_priv WHERE User = ? AND Host = ?",
                account(),
            )
            .await?
        {
            let mut it = r.into_iter().map(Option::unwrap_or_default);
            let (database, routine, kind) = (it.next().unwrap_or_default(), it.next().unwrap_or_default(), it.next().unwrap_or_default());
            let (privileges, grant_option) = table_privileges(&it.next().unwrap_or_default());
            if privileges.is_empty() && !grant_option {
                continue;
            }
            let level = if kind.eq_ignore_ascii_case("PROCEDURE") { GrantLevel::Procedure } else { GrantLevel::Function };
            def.grants.push(Grant { level, database, name: routine, privileges, grant_option, ..Grant::default() });
        }
        def.grants.sort_by(|a, b| {
            (a.level, &a.database, &a.name, &a.column).cmp(&(
                b.level,
                &b.database,
                &b.name,
                &b.column,
            ))
        });

        if self.mariadb {
            let default = row.get("default_role").cloned().unwrap_or_default();
            for r in self.rows("SELECT Role, Admin_option FROM mysql.roles_mapping WHERE User = ? AND Host = ?", account()).await? {
                let mut it = r.into_iter().map(Option::unwrap_or_default);
                let name = it.next().unwrap_or_default();
                let admin = it.next().is_some_and(|v| v.eq_ignore_ascii_case("Y"));
                def.roles.push(RoleGrant { default: name == default, name, admin, ..RoleGrant::default() });
            }
        } else if self.version.0 >= 8 {
            let defaults: Vec<(String, String)> = self
                .rows("SELECT DEFAULT_ROLE_USER, DEFAULT_ROLE_HOST FROM mysql.default_roles WHERE USER = ? AND HOST = ?", account())
                .await?
                .into_iter()
                .map(|r| {
                    let mut it = r.into_iter().map(Option::unwrap_or_default);
                    (it.next().unwrap_or_default(), it.next().unwrap_or_default())
                })
                .collect();
            for r in self
                .rows("SELECT FROM_USER, FROM_HOST, WITH_ADMIN_OPTION FROM mysql.role_edges WHERE TO_USER = ? AND TO_HOST = ?", account())
                .await?
            {
                let mut it = r.into_iter().map(Option::unwrap_or_default);
                let (name, host) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
                let admin = it.next().is_some_and(|v| v.eq_ignore_ascii_case("Y"));
                let default = defaults.contains(&(name.clone(), host.clone()));
                def.roles.push(RoleGrant { name, host, admin, default, ..RoleGrant::default() });
            }
        }
        def.roles
            .sort_by(|a, b| (&a.name, &a.host).cmp(&(&b.name, &b.host)));
        Ok(Some(def))
    }

    async fn user_script(
        &mut self,
        name: &str,
        host: &str,
        _database: &str,
    ) -> DbResult<Option<Vec<String>>> {
        let Some(row) = self
            .named_rows(
                "SELECT * FROM mysql.user WHERE User = ? AND Host = ?",
                vec![name.into(), host.into()],
            )
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let sql_mode = self
            .rows("SELECT @@SESSION.sql_mode", vec![])
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten())
            .unwrap_or_default();
        let backslash = !sql_mode.to_uppercase().contains("NO_BACKSLASH_ESCAPES");
        let lit = |s: &str| text_literal(super::DbKind::Mysql, s, backslash);
        let mariadb_role = self.mariadb
            && row
                .get("is_role")
                .is_some_and(|v| v.eq_ignore_ascii_case("Y"));
        let mut out = Vec::new();
        let account = if mariadb_role {
            let ident = super::DbKind::Mysql.quote_ident(name);
            out.push(format!("CREATE ROLE {ident}"));
            ident
        } else {
            let account = format!("{}@{}", lit(name), lit(host));
            // 8.0.17 起认证串可以写成十六进制，caching_sha2_password 的摘要里有不可见字符。
            if !self.mariadb && self.version >= (8, 0, 17) {
                self.text_rows("SET SESSION print_identified_with_as_hex = ON")
                    .await?;
            }
            out.extend(
                self.text_rows(&format!("SHOW CREATE USER {account}"))
                    .await?
                    .into_iter()
                    .filter_map(|r| r.into_iter().next().flatten()),
            );
            account
        };
        out.extend(
            self.text_rows(&format!("SHOW GRANTS FOR {account}"))
                .await?
                .into_iter()
                .filter_map(|r| r.into_iter().next().flatten()),
        );
        Ok(Some(out))
    }

    async fn close(self: Box<Self>) {
        let _ = self.conn.disconnect().await;
    }
}

const MYSQL_TYPES: &[&str] = &[
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "bigint",
    "decimal",
    "float",
    "double",
    "bit",
    "char",
    "varchar",
    "binary",
    "varbinary",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "tinyblob",
    "blob",
    "mediumblob",
    "longblob",
    "enum",
    "set",
    "date",
    "time",
    "datetime",
    "timestamp",
    "year",
    "json",
    "geometry",
    "point",
    "linestring",
    "polygon",
];

/// char、binary 的长度因用途而异，换过去时保留原来的长度。
fn mysql_type_sizes() -> Vec<TypeSize> {
    let plain: Vec<&str> = MYSQL_TYPES
        .iter()
        .copied()
        .filter(|t| !matches!(*t, "char" | "binary"))
        .chain(["integer", "bool", "boolean", "real", "numeric"])
        .collect();
    TypeSize::list(
        &[
            ("varchar", 255, None),
            ("varbinary", 255, None),
            ("decimal", 10, Some(2)),
            ("numeric", 10, Some(2)),
        ],
        &plain,
    )
}

/// 实际行格式优先。列是空或 DEFAULT 时才用 CREATE_OPTIONS 里写明的值。
fn mysql_row_format(actual: &str, explicit: &str) -> String {
    let actual = actual.trim();
    if !actual.is_empty() && !actual.eq_ignore_ascii_case("DEFAULT") {
        return actual.to_ascii_uppercase();
    }
    let explicit = explicit.trim();
    if explicit.is_empty() {
        String::new()
    } else {
        explicit.to_ascii_uppercase()
    }
}

/// information_schema 里表达式中的引号写成 `\'`。
fn unescape(s: &str) -> String {
    s.replace("\\'", "'")
}

/// 把 COLUMN_DEFAULT 转成可以写在 DEFAULT 后面的表达式。
/// MySQL 返回的是值本身，表达式默认值在 EXTRA 里标记 DEFAULT_GENERATED；MariaDB 返回的已经是表达式。
fn mysql_default(v: Option<String>, data_type: &str, extra: &str, mariadb: bool) -> String {
    let Some(v) = v else { return String::new() };
    if mariadb {
        return if v == "NULL" { String::new() } else { v };
    }
    let upper = v.to_ascii_uppercase();
    let now = ["CURRENT_TIMESTAMP", "NOW(", "LOCALTIME"]
        .iter()
        .any(|p| upper.starts_with(p));
    if extra.contains("DEFAULT_GENERATED") {
        let v = unescape(&v);
        return if now { v } else { format!("({v})") };
    }
    let ty = data_type.to_ascii_lowercase();
    let numeric = [
        "tinyint",
        "smallint",
        "mediumint",
        "int",
        "bigint",
        "decimal",
        "numeric",
        "float",
        "double",
        "real",
    ]
    .iter()
    .any(|p| ty.starts_with(p));
    if (numeric && v.parse::<f64>().is_ok())
        || upper.starts_with("B'")
        || (now && (ty.starts_with("timestamp") || ty.starts_with("datetime")))
    {
        v
    } else {
        text_literal(super::DbKind::Mysql, &v, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_value_options() {
        assert_eq!(
            value_options("enum('a','it''s','x\\\\y','(b)')"),
            (
                ValueKind::Enum,
                vec!["a".into(), "it's".into(), "x\\y".into(), "(b)".into()]
            )
        );
        assert_eq!(
            value_options("set('r','w')"),
            (ValueKind::Set, vec!["r".into(), "w".into()])
        );
        assert_eq!(
            value_options("tinyint(1)"),
            (ValueKind::Bool, vec!["1".into(), "0".into()])
        );
        assert_eq!(value_options("tinyint(4)"), (ValueKind::Plain, vec![]));
        assert_eq!(value_options("varchar(10)"), (ValueKind::Plain, vec![]));
    }

    #[test]
    fn partition_clauses() {
        let mysql = "CREATE TABLE `t` (\n  `id` int NOT NULL\n) ENGINE=InnoDB\n/*!50100 PARTITION BY RANGE (`id`)\n\
                     (PARTITION p0 VALUES LESS THAN (10) ENGINE = InnoDB,\n PARTITION p1 VALUES LESS THAN MAXVALUE ENGINE = InnoDB) */;";
        assert_eq!(
            partition_clause(mysql),
            "RANGE (`id`)\n(PARTITION p0 VALUES LESS THAN (10) ENGINE = InnoDB,\n PARTITION p1 VALUES LESS THAN MAXVALUE ENGINE = InnoDB)"
        );
        let mariadb = "CREATE TABLE `t` (\n  `id` int NOT NULL\n) ENGINE=InnoDB\n PARTITION BY HASH (`id`)\nPARTITIONS 4;";
        assert_eq!(partition_clause(mariadb), "HASH (`id`)\nPARTITIONS 4");
        assert_eq!(
            partition_clause("CREATE TABLE `t` (`id` int) ENGINE=InnoDB;"),
            ""
        );
    }

    #[test]
    fn row_format_uses_actual() {
        assert_eq!(mysql_row_format("Dynamic", ""), "DYNAMIC");
        assert_eq!(mysql_row_format("Dynamic", "DYNAMIC"), "DYNAMIC");
        assert_eq!(mysql_row_format("", "DYNAMIC"), "DYNAMIC");
        assert_eq!(mysql_row_format("Compact", "DYNAMIC"), "COMPACT");
        assert_eq!(mysql_row_format("DEFAULT", "COMPRESSED"), "COMPRESSED");
        assert_eq!(mysql_row_format("", ""), "");
    }
}
