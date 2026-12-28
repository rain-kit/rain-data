//! 一个连接：登录、执行语句、逐批读取结果。

use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::debug;

use crate::codec::Codec;
use crate::crypto::{Cipher, DES_CFB, DhKey, HASH_MD5};
use crate::error::{Error, Result, invalid};
use crate::msg::{self, Column, Executed, Extra, LobCursor, Login, RawRow, Startup};
use crate::tlcp::{self, GmOptions};
use crate::types::*;
use crate::value::{Context, Decoded, LobHead, Value};
use crate::wire::{Encoding, Frame, HEADER_LEN};

/// 一次最多取多少行；服务器还会按消息大小限制。
const FETCH_ROWS: i64 = 1000;

/// 什么时候加密连接。
pub enum Tls {
    /// 不加密，服务器要求加密时报错。
    Off,
    /// 服务器要求时加密。
    Prefer(TlsOptions),
    /// 必须加密，服务器没有打开时报错。
    Require(TlsOptions),
}

/// 用普通 SSL 还是国密 SSL 由服务器决定，两种都要准备。
pub struct TlsOptions {
    /// 普通 SSL，证书怎么校验由它决定；设置有问题时为空，服务器用普通 SSL 时才报错。
    pub connector: Option<native_tls::TlsConnector>,
    /// 国密 SSL，主机名两种都用这里的。
    pub gm: GmOptions,
}

pub struct Options {
    pub user: String,
    pub password: String,
    /// 服务器拒绝这个会话的写入。
    pub read_only: bool,
    /// 较长的消息压缩后收发。
    pub compress: bool,
    pub tls: Tls,
    /// 在服务器的会话列表里显示的程序名和主机名。
    pub app_name: String,
    pub host_name: String,
}

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// 当前结果集读到了哪里。
struct Cursor {
    columns: Arc<Vec<Column>>,
    /// 已经收到、还没有交出去的行。
    ready: Vec<RawRow>,
    received: i64,
    /// 未知时为 `i64::MAX`。
    total: i64,
}

/// 一条语句或者它的一个结果集。
#[derive(Debug)]
pub struct Reply {
    pub sql_type: i16,
    /// 影响的行数，返回结果集时为空。
    pub affected: Option<u64>,
    /// `PRINT` 和 `DBMS_OUTPUT` 的内容，以及过程、触发器的编译错误。
    pub print: String,
    /// 不为空时用 [`Connection::fetch`] 读取行。
    pub columns: Arc<Vec<Column>>,
    /// `EXPLAIN` 的执行计划。
    pub plan: Option<String>,
}

pub struct Connection {
    io: Box<dyn Io>,
    codec: Codec,
    /// 所有语句共用的句柄。
    stmt: i32,
    with_base: bool,
    msg_version: u16,
    ctx: Context,
    login: Login,
    version: String,
    tls: bool,
    suite: Option<&'static str>,
    time_zone: i16,
    auto_commit: bool,
    in_tx: bool,
    cursor: Option<Cursor>,
    /// 正在收发，或者收发到一半被放弃。
    broken: bool,
}

impl Connection {
    pub async fn open(tcp: TcpStream, opts: &Options) -> Result<Connection> {
        use chrono::Offset;
        tcp.set_nodelay(true)?;
        let time_zone = (chrono::Local::now().offset().fix().local_minus_utc() / 60) as i16;
        let mut io: Box<dyn Io> = Box::new(tcp);
        let mut codec = Codec::default();

        let dh = DhKey::generate()?;
        let req = msg::startup(if opts.compress { 2 } else { 0 }, Some(&dh.public()));
        let f = roundtrip(&mut io, &codec, req).await?;
        check(&f, Encoding::Gb18030)?;
        let s = Startup::parse(&f)?;
        debug!(
            version = s.version,
            ssl = s.ssl,
            cipher = s.cipher,
            "connected"
        );
        if s.bdta {
            return Err(Error::Unsupported("column-major result set".into()));
        }
        if s.compress != 0 && s.compress_id != 0 {
            return Err(Error::Unsupported("snappy compression".into()));
        }
        codec.crc = s.crc;
        codec.compress = s.compress;

        let tls = s.ssl != 0;
        let mut suite = None;
        if tls {
            let t = match &opts.tls {
                Tls::Off => return Err(Error::TlsRequired),
                Tls::Prefer(t) | Tls::Require(t) => t,
            };
            match s.ssl {
                1 | 4 => {
                    let c = t.connector.clone().ok_or(Error::TlsConfig)?;
                    let c = tokio_native_tls::TlsConnector::from(c);
                    io = Box::new(c.connect(&t.gm.host, io).await?);
                }
                3 => {
                    io = Box::new(tlcp::connect(io, &t.gm).await?);
                    suite = Some(tlcp::SUITE);
                }
                n => return Err(Error::Unsupported(format!("SSL mode {n}"))),
            }
        } else if matches!(opts.tls, Tls::Require(..)) {
            return Err(Error::TlsUnavailable);
        }

        let enc = s.encoding;
        let (mut user, mut password) = (enc.encode(&opts.user)?, enc.encode(&opts.password)?);
        if user.len() > 128 || password.len() > 128 {
            return Err(Error::Unsupported(
                "user name or password longer than 128 bytes".into(),
            ));
        }
        if let Some(public) = &s.public {
            let key = dh.session_key(public);
            match s.cipher {
                None | Some(-1) => {
                    let c = Cipher::new(DES_CFB, &key)?;
                    user = c.encrypt(&user);
                    password = c.encrypt(&password);
                }
                Some(id) => {
                    if let Some(h) = s.hash.filter(|h| *h != HASH_MD5) {
                        return Err(Error::Unsupported(format!("message digest {h}")));
                    }
                    codec.cipher = Some(Cipher::new(id, &key)?);
                }
            }
        }
        let req = msg::login(&msg::LoginRequest {
            new_client_type: s.new_client_type,
            read_only: opts.read_only,
            time_zone,
            user: &user,
            password: &password,
            app_name: opts.app_name.as_bytes(),
            os_name: std::env::consts::OS.as_bytes(),
            // 主机名可能有字符集表示不了的字符，只用来显示。
            host_name: &enc.encode(&opts.host_name).unwrap_or_default(),
        });
        let f = roundtrip(&mut io, &codec, req).await?;
        check(&f, enc)?;
        let login = Login::parse(&f, enc, s.msg_version)?;

        let f = roundtrip(&mut io, &codec, msg::alloc()).await?;
        check(&f, enc)?;
        Ok(Connection {
            io,
            codec,
            stmt: f.stmt_id()?,
            with_base: f.u8_at(20)? == 1,
            msg_version: s.msg_version.min(msg::MSG_VERSION),
            ctx: Context {
                enc,
                new_lob: login.new_lob,
                tz_shift: time_zone - login.db_time_zone,
            },
            version: s.version.unwrap_or_default(),
            tls,
            suite,
            time_zone,
            login,
            auto_commit: true,
            in_tx: false,
            cursor: None,
            broken: false,
        })
    }

    /// 如 `8.1.4.6`。
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn encoding(&self) -> Encoding {
        self.ctx.enc
    }

    /// 名称是否区分大小写。
    pub fn case_sensitive(&self) -> bool {
        self.login.case_sensitive
    }

    pub fn instance(&self) -> &str {
        &self.login.instance
    }

    pub fn database(&self) -> &str {
        &self.login.db_name
    }

    /// 当前模式，随 `SET SCHEMA` 变化。
    pub fn schema(&self) -> &str {
        &self.login.schema
    }

    /// `V$SESSIONS` 里的编号，取消语句时用。
    pub fn session_id(&self) -> Option<i64> {
        self.login.session_id
    }

    pub fn is_tls(&self) -> bool {
        self.tls
    }

    /// 国密 SSL 的加密套件；没有加密或者用普通 SSL 时为空。
    pub fn gm_suite(&self) -> Option<&'static str> {
        self.suite
    }

    /// 实际使用的通信加密算法，如 `SM4_CBC`；没有加密时为空。
    pub fn cipher(&self) -> Option<&str> {
        self.codec.cipher.as_ref().map(Cipher::name)
    }

    /// 会话时区，单位分钟。
    pub fn time_zone(&self) -> i16 {
        self.time_zone
    }

    /// 连接已经不能再用。
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    pub fn auto_commit(&self) -> bool {
        self.auto_commit
    }

    /// 从下一条语句起生效，不会提交已有的事务。
    pub fn set_auto_commit(&mut self, on: bool) {
        self.auto_commit = on;
    }

    /// 最近一条语句之后有没有打开的事务。关闭自动提交时，查询也会打开事务。
    pub fn in_transaction(&self) -> bool {
        self.in_tx
    }

    async fn request(&mut self, req: BytesMut) -> Result<Frame> {
        if self.broken {
            return Err(Error::Broken);
        }
        self.broken = true;
        let f = roundtrip(&mut self.io, &self.codec, req).await?;
        // 收到了完整的响应，内容有没有错误都不影响下一次请求。
        self.broken = false;
        check(&f, self.ctx.enc)?;
        Ok(f)
    }

    /// 执行一条语句。上一个结果集没有读完时直接丢弃。
    pub async fn execute(&mut self, sql: &str) -> Result<Reply> {
        self.cursor = None;
        let sql = self.ctx.enc.encode(sql)?;
        let req = msg::execute(self.stmt, &sql, self.auto_commit, self.msg_version);
        let f = self.request(req).await?;
        self.reply(&f)
    }

    /// 语句块、过程和多条语句的下一个结果集，没有时返回 None。
    pub async fn next_result(&mut self) -> Result<Option<Reply>> {
        self.cursor = None;
        let f = self.request(msg::next_result(self.stmt)).await?;
        if f.ret_code()? == msg::RC_RESULT_END || f.i16_at(20)? == 0 {
            return Ok(None);
        }
        self.reply(&f).map(Some)
    }

    fn reply(&mut self, f: &Frame) -> Result<Reply> {
        let e = Executed::parse(f, self.ctx.enc, self.with_base)?;
        self.in_tx = e.in_tx;
        let mut plan = None;
        match e.extra {
            Extra::None => {}
            Extra::Schema(s) => self.login.schema = s,
            Extra::TimeZone(m) => {
                self.time_zone = m;
                self.ctx.tz_shift = m - self.login.db_time_zone;
            }
            Extra::Explain(s) => plan = Some(s),
        }
        let columns = Arc::new(e.columns);
        if !columns.is_empty() {
            self.cursor = Some(Cursor {
                columns: columns.clone(),
                received: e.rows.len() as i64,
                ready: e.rows,
                total: e.count,
            });
        }
        Ok(Reply {
            sql_type: e.sql_type,
            affected: columns
                .is_empty()
                .then(|| u64::try_from(e.count).unwrap_or(0)),
            print: e.print,
            columns,
            plan,
        })
    }

    /// 取下一批行，读完后返回空的。二进制大字段最多读 blob_limit 个字节。
    pub async fn fetch(&mut self, blob_limit: usize) -> Result<Vec<Vec<Value>>> {
        let Some(mut cur) = self.cursor.take() else {
            return Ok(Vec::new());
        };
        if cur.ready.is_empty() {
            if cur.received >= cur.total {
                return Ok(Vec::new());
            }
            let req = msg::fetch(self.stmt, cur.received, FETCH_ROWS);
            let f = match self.request(req).await {
                Ok(f) => f,
                Err(Error::Server {
                    code: msg::RC_NOT_PREPARED | msg::RC_PAST_END,
                    ..
                }) => return Ok(Vec::new()),
                Err(e) => return Err(e),
            };
            (cur.total, cur.ready) = msg::parse_fetch(&f, cur.columns.len())?;
            cur.received += cur.ready.len() as i64;
        }
        let mut out = Vec::with_capacity(cur.ready.len());
        for raw in std::mem::take(&mut cur.ready) {
            let mut row = Vec::with_capacity(raw.len());
            for (col, data) in cur.columns.iter().zip(raw) {
                row.push(match data.map(|d| self.ctx.decode(col, d)).transpose()? {
                    None => Value::Null,
                    Some(Decoded::Value(v)) => truncate(v, col, blob_limit),
                    Some(Decoded::Lob(h)) => self.read_lob(&h, blob_limit).await?,
                });
            }
            out.push(row);
        }
        if !out.is_empty() {
            self.cursor = Some(cur);
        }
        Ok(out)
    }

    async fn read_lob(&mut self, h: &LobHead, blob_limit: usize) -> Result<Value> {
        let new_lob = self.ctx.new_lob;
        let mut cur = LobCursor {
            file_id: h.file_id,
            page_no: h.page_no,
            offset: 0,
        };
        let mut buf = Vec::new();
        let mut offset = 0i32;
        let mut over = false;
        while !over {
            let want = if h.is_clob {
                msg::CLOB_CHUNK
            } else if buf.len() < blob_limit {
                msg::BLOB_CHUNK.min(blob_limit - buf.len())
            } else {
                break;
            };
            let req = msg::lob_read(self.stmt, h, cur, offset, want, new_lob);
            let chunk = msg::parse_lob_read(&self.request(req).await?)?;
            let step = if h.is_clob {
                match chunk.chars {
                    Some(n) => n as i32,
                    None => self.ctx.enc.decode_lossy(&chunk.data).chars().count() as i32,
                }
            } else {
                chunk.data.len() as i32
            };
            offset = offset
                .checked_add(step)
                .ok_or_else(|| invalid("large object is too long"))?;
            cur = chunk.cursor;
            buf.extend_from_slice(&chunk.data);
            over = chunk.over || step <= 0;
        }
        let len = if over || h.is_clob {
            buf.len()
        } else {
            let f = self.request(msg::lob_length(self.stmt, h, new_lob)).await?;
            msg::parse_lob_length(&f)?.max(buf.len())
        };
        let data = Bytes::from(buf);
        Ok(if h.is_clob {
            Value::text(data, self.ctx.enc)
        } else {
            Value::Bytes { data, len }
        })
    }

    pub async fn commit(&mut self) -> Result<()> {
        self.request(msg::commit()).await?;
        self.in_tx = false;
        Ok(())
    }

    pub async fn rollback(&mut self) -> Result<()> {
        self.request(msg::rollback()).await?;
        self.in_tx = false;
        Ok(())
    }

    /// 关闭网络连接，服务器会回滚未提交的修改。
    pub async fn close(mut self) {
        let _ = self.io.shutdown().await;
    }
}

fn truncate(v: Value, col: &Column, limit: usize) -> Value {
    match v {
        Value::Bytes { data, len } if col.col_type == BLOB && data.len() > limit => Value::Bytes {
            // 复制出来，不要为了一小段留着整条消息。
            data: Bytes::copy_from_slice(&data[..limit]),
            len,
        },
        v => v,
    }
}

fn check(f: &Frame, enc: Encoding) -> Result<()> {
    let code = f.ret_code()?;
    if code < 0 {
        return Err(Error::Server {
            code,
            message: msg::error_message(f, enc),
        });
    }
    Ok(())
}

async fn roundtrip(io: &mut Box<dyn Io>, codec: &Codec, req: BytesMut) -> Result<Frame> {
    io.write_all(&codec.encode(req)?).await?;
    io.flush().await?;
    let mut head = [0u8; HEADER_LEN];
    io.read_exact(&mut head).await?;
    let len = Codec::body_len(&head)?;
    // 按实际收到的数据增长，不按对方给出的长度分配。
    let mut raw = Vec::with_capacity(HEADER_LEN + len.min(1 << 16));
    raw.extend_from_slice(&head);
    io.take(len as u64).read_to_end(&mut raw).await?;
    if raw.len() != HEADER_LEN + len {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    codec.decode(raw)
}
