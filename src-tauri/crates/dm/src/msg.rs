//! 各命令的请求和响应（规格 §3–§12）。

use bytes::{Bytes, BytesMut};

use crate::error::{Error, Result, invalid};
use crate::types::*;
use crate::value::LobHead;
use crate::wire::{Encoding, Frame, HEADER_LEN, Reader, Writer};

const CMD_LOGIN: i16 = 1;
const CMD_STMT_ALLOC: i16 = 3;
const CMD_PREPARE: i16 = 5;
const CMD_FETCH: i16 = 7;
const CMD_COMMIT: i16 = 8;
const CMD_ROLLBACK: i16 = 9;
const CMD_LOB_LENGTH: i16 = 29;
const CMD_LOB_READ: i16 = 32;
const CMD_NEXT_RESULT: i16 = 44;
const CMD_STARTUP: i16 = 200;

/// 本端的消息版本。
pub const MSG_VERSION: u16 = 8;
const DRIVER_VERSION: &str = "8.1.3.62";

/// 没有更多结果集。
pub const RC_RESULT_END: i32 = 111;
/// 游标已经取完。
pub const RC_NOT_PREPARED: i32 = -2002;
/// 起始行超过了总行数。
pub const RC_PAST_END: i32 = -7036;

const NULL_MARK: u16 = 0xfffe;
const LONG_MARK: u16 = 0xffff;

// ---------- 建立连接 ----------

/// compress 为 2 时较长的消息压缩；public 不为空时加密登录信息。
pub fn startup(compress: u8, public: Option<&[u8; 64]>) -> BytesMut {
    let mut w = Writer::new(CMD_STARTUP, 0);
    w.set(24, &(compress as i32).to_le_bytes());
    if let Some(key) = public {
        w.set_u8(28, 1);
        w.set_u8(29, 2);
        w.push_sized(DRIVER_VERSION.as_bytes());
        w.push_u8(0);
        w.push_sized(key);
    } else {
        w.push_sized(DRIVER_VERSION.as_bytes());
        w.push_u8(0);
    }
    w.set_u8(34, 1);
    w.set(35, &MSG_VERSION.to_le_bytes());
    w.finish()
}

#[derive(Debug, Clone)]
pub struct Startup {
    pub ssl: i32,
    pub encoding: Encoding,
    pub compress: u8,
    /// 压缩算法，0 是 zlib。
    pub compress_id: u8,
    /// 要求按列存放结果集。
    pub bdta: bool,
    pub crc: bool,
    pub new_client_type: bool,
    pub msg_version: u16,
    pub version: Option<String>,
    pub cipher: Option<i32>,
    pub public: Option<Bytes>,
    pub hash: Option<i32>,
}

/// 变长部分的起点：老版本紧跟包头，新版本中间多 16 个字节。
fn var_starts(server_msg_version: u16) -> [usize; 2] {
    if server_msg_version <= 6 {
        [64, 80]
    } else {
        [80, 64]
    }
}

/// 依次按两种起点解析，都不行时返回第一种的错误。
fn at_either<T>(msg_version: u16, parse: impl Fn(usize) -> Result<T>) -> Result<T> {
    let [first, second] = var_starts(msg_version);
    parse(first).or_else(|e| parse(second).map_err(|_| e))
}

impl Startup {
    pub fn parse(f: &Frame) -> Result<Self> {
        let msg_version = f.u16_at(48)?;
        at_either(msg_version, |start| Self::parse_at(f, start, msg_version))
    }

    fn parse_at(f: &Frame, start: usize, msg_version: u16) -> Result<Self> {
        let (key_flag, cipher_flag) = (f.u8_at(40)?, f.u8_at(41)?);
        let mut r = Reader::new(f.data.clone(), start);
        let v = r.sized()?;
        let printable = |c: &u8| c.is_ascii_alphanumeric() || b".- ".contains(c);
        if v.is_empty() || v.len() > 64 || !v.iter().all(printable) {
            return Err(invalid("not a DM server"));
        }
        let version = Some(String::from_utf8_lossy(&v).into_owned());
        let cipher = (cipher_flag > 0).then(|| r.i32()).transpose()?;
        let public = (key_flag > 0).then(|| r.sized()).transpose()?;
        if public
            .as_ref()
            .is_some_and(|k| k.is_empty() || k.len() > 1024)
        {
            return Err(invalid("key exchange data has a wrong length"));
        }
        let hash = (cipher_flag == 2).then(|| r.i32()).transpose()?;
        Ok(Startup {
            ssl: f.i32_at(20)?,
            encoding: Encoding::from_code(f.i32_at(28)?),
            compress: f.i32_at(32)?.clamp(0, 2) as u8,
            compress_id: f.u8_at(43)?,
            bdta: f.u8_at(42)? > 0,
            crc: f.u8_at(45)? == 1,
            new_client_type: f.u8_at(47)? == 1,
            msg_version,
            version,
            cipher,
            public,
            hash,
        })
    }
}

pub struct LoginRequest<'a> {
    pub new_client_type: bool,
    pub read_only: bool,
    pub time_zone: i16,
    /// 按需要加密过。
    pub user: &'a [u8],
    pub password: &'a [u8],
    pub app_name: &'a [u8],
    pub os_name: &'a [u8],
    pub host_name: &'a [u8],
}

pub fn login(p: &LoginRequest) -> BytesMut {
    let mut w = Writer::new(CMD_LOGIN, 0);
    w.set(
        20,
        &(if p.new_client_type { 5i32 } else { 2 }).to_le_bytes(),
    );
    // 隔离级别用服务器的默认值。
    w.set(24, &(-1i32).to_le_bytes());
    w.set_u8(32, p.read_only as u8);
    w.set(33, &p.time_zone.to_le_bytes());
    // 支持新的大字段格式。
    w.set_u8(41, 1);
    for s in [p.user, p.password, p.app_name, p.os_name, p.host_name] {
        w.push_sized(s);
    }
    w.push(&[0; 3]);
    w.finish()
}

#[derive(Debug, Clone, Default)]
pub struct Login {
    pub case_sensitive: bool,
    /// 数据库时区，单位分钟。
    pub db_time_zone: i16,
    pub new_lob: bool,
    pub instance: String,
    pub schema: String,
    pub db_name: String,
    pub session_id: Option<i64>,
}

impl Login {
    pub fn parse(f: &Frame, enc: Encoding, msg_version: u16) -> Result<Self> {
        at_either(msg_version, |start| Self::parse_at(f, enc, start))
    }

    fn parse_at(f: &Frame, enc: Encoding, start: usize) -> Result<Self> {
        let mut r = Reader::new(f.data.clone(), start);
        let instance = r.sized_text(enc)?;
        let schema = r.sized_text(enc)?;
        // 上次登录的地址和时间。
        r.sized()?;
        r.sized()?;
        // 失败次数、警告、宽限期。
        r.skip(12)?;
        r.sized()?;
        let db_name = r.sized_text(enc)?;
        if f.u8_at(42)? == 1 {
            // 备库的地址。
            r.sized()?;
            r.skip(6)?;
        }
        Ok(Login {
            case_sensitive: f.u8_at(33)? != 0,
            db_time_zone: f.i16_at(40)?,
            new_lob: f.u8_at(43)? == 1,
            instance,
            schema,
            db_name,
            session_id: r.i64().ok(),
        })
    }
}

// ---------- 语句 ----------

pub fn alloc() -> BytesMut {
    let mut w = Writer::new(CMD_STMT_ALLOC, 0);
    w.set_u8(20, 1);
    w.finish()
}

pub fn commit() -> BytesMut {
    Writer::new(CMD_COMMIT, 0).finish()
}

pub fn rollback() -> BytesMut {
    Writer::new(CMD_ROLLBACK, 0).finish()
}

/// 直接执行，不经过准备。
pub fn execute(stmt_id: i32, sql: &[u8], auto_commit: bool, msg_version: u16) -> BytesMut {
    let mut w = Writer::new(CMD_PREPARE, stmt_id);
    w.set_u8(20, auto_commit as u8);
    w.set_u8(21, 1);
    w.set_u8(23, 1);
    // 最多返回多少行。
    w.set(27, &i64::MAX.to_le_bytes());
    if msg_version >= 3 {
        w.set_u8(38, 1);
    }
    w.push(sql);
    w.push_u8(0);
    w.finish()
}

/// 结果列（规格 §10.1）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Column {
    /// 显示的名称，有别名时是别名。
    pub name: String,
    pub type_name: String,
    /// 类型码，见 [`crate::types`]。
    pub col_type: i32,
    pub prec: i32,
    pub scale: i32,
    pub nullable: bool,
    pub auto_increment: bool,
    /// 直接取自表的列时，它所在的模式、表和原来的列名；其他情况为空。
    pub schema: String,
    pub table: String,
    pub base_name: String,
    /// `TIMESTAMP WITH LOCAL TIME ZONE`。
    pub local_tz: bool,
    /// 自定义类型，内容不解析，显示成类型名。
    pub object: bool,
    pub(crate) lob_tab_id: i32,
    pub(crate) lob_col_id: i16,
}

fn parse_column(r: &mut Reader, enc: Encoding, with_base: bool) -> Result<Column> {
    let mut c = Column {
        col_type: r.i32()?,
        prec: r.i32()?,
        scale: r.i32()?,
        nullable: r.i32()? != 0,
        ..Default::default()
    };
    let flags = r.i16()?;
    c.auto_increment = flags & 1 != 0;
    r.skip(6)?;
    let mut len = [0usize; 4];
    for n in &mut len {
        *n = r.i16()?.max(0) as usize;
    }
    c.name = r.text(len[0], enc)?;
    c.type_name = r.text(len[1], enc)?;
    c.table = r.text(len[2], enc)?;
    c.schema = r.text(len[3], enc)?;
    if with_base {
        let n = r.u16()? as usize;
        c.base_name = r.text(n, enc)?;
    }
    if flags & 2 != 0 {
        c.lob_tab_id = r.i32()?;
        c.lob_col_id = r.i16()?;
    }
    match c.col_type {
        DATETIME | DATETIME2 => {
            c.local_tz = c.scale & 0x1000 != 0;
            c.scale &= !0x3000;
        }
        BLOB => c.object = c.scale == 5,
        // 语句块里的数组、游标、记录，不支持。
        117 | 119..=122 => {
            return Err(Error::Unsupported(format!(
                "column {} of type {}",
                c.name, c.type_name
            )));
        }
        _ => {}
    }
    Ok(c)
}

/// 跳过自定义类型的描述，它排在所有列之后。结构是实测出来的：
/// i32 类型（119 是自定义类型）；其他类型再加 i32 精度、i32 标度就结束。自定义类型接着是
/// 名称、i32 模式编号、i32 0，然后分两种：
/// 对象是 i32 编号、i32 0、u16 字段数和每个字段的描述；
/// 集合是 i32 4、i32 0、i32 编号、i32 0、i16 -1、u16 种类、i32 长度和元素的描述。
fn skip_descriptor(r: &mut Reader, depth: usize) -> Result<()> {
    if depth > 32 {
        return Err(invalid("type descriptor is nested too deeply"));
    }
    if r.i32()? != 119 {
        return r.skip(8);
    }
    let name = r.u16()? as usize;
    r.skip(name + 8)?;
    if r.i32()? == 4 {
        r.skip(20)?;
        return skip_descriptor(r, depth + 1);
    }
    r.skip(4)?;
    for _ in 0..r.u16()? {
        skip_descriptor(r, depth + 1)?;
    }
    Ok(())
}

pub type RawRow = Vec<Option<Bytes>>;

fn parse_rows(r: &mut Reader, cols: usize, rows: usize) -> Result<Vec<RawRow>> {
    let mut out = Vec::new();
    for _ in 0..rows {
        // 每行开头是行号和各列的偏移。
        r.skip(10 + 2 * cols)?;
        let mut row = Vec::with_capacity(cols);
        for _ in 0..cols {
            row.push(match r.u16()? {
                NULL_MARK => None,
                LONG_MARK => Some(r.sized()?),
                n => Some(r.bytes(n as usize)?),
            });
        }
        out.push(row);
    }
    Ok(out)
}

/// 执行一条语句或取下一个结果集的响应。
#[derive(Debug, Default)]
pub struct Executed {
    pub sql_type: i16,
    /// 有列时是总行数（未知时为 `i64::MAX`），否则是影响的行数。
    pub count: i64,
    pub print: String,
    pub in_tx: bool,
    pub columns: Vec<Column>,
    pub rows: Vec<RawRow>,
    pub extra: Extra,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Extra {
    #[default]
    None,
    TimeZone(i16),
    Schema(String),
    Explain(String),
}

impl Executed {
    pub fn parse(f: &Frame, enc: Encoding, with_base: bool) -> Result<Self> {
        let sql_type = f.i16_at(20)?;
        let mut out = Executed {
            sql_type,
            count: f.i64_at(24)?,
            in_tx: f.u32_at(60)? != 0,
            ..Default::default()
        };
        let mut r = f.body();
        let print = f.u32_at(39)? as usize;
        out.print = r.text(print, enc)?;
        if matches!(sql_type, SQL_SELECT | SQL_BLOCK) {
            if f.u8_at(43)? == 2 {
                return Err(Error::Unsupported("column-major result set".into()));
            }
            let cols = f.u16_at(22)?;
            for _ in 0..cols {
                out.columns.push(parse_column(&mut r, enc, with_base)?);
            }
            let object = out.columns.iter().find(|c| c.object);
            let rows = f.u32_at(35)? as usize;
            if let Some(c) = object {
                // 描述的结构和预期不一样时，后面的行都会错位，要靠正好读完来确认。
                let parsed = out
                    .columns
                    .iter()
                    .filter(|c| c.object)
                    .try_for_each(|_| skip_descriptor(&mut r, 0))
                    .and_then(|_| parse_rows(&mut r, cols as usize, rows))
                    .ok()
                    .filter(|_| r.remaining() == 0);
                out.rows = parsed.ok_or_else(|| {
                    Error::Unsupported(format!("column {} of type {}", c.name, c.type_name))
                })?;
            } else if cols > 0 {
                out.rows = parse_rows(&mut r, cols as usize, rows)?;
            }
        } else {
            out.extra = match sql_type {
                SQL_SET_TIME_ZONE => Extra::TimeZone(r.i16()?),
                SQL_SET_SCHEMA => Extra::Schema(r.sized_text(enc)?),
                SQL_EXPLAIN => Extra::Explain(r.sized_text(enc)?),
                _ => Extra::None,
            };
        }
        Ok(out)
    }
}

/// 从 start（已经收到的行数）开始取当前结果集的后续行。
pub fn fetch(stmt_id: i32, start: i64, count: i64) -> BytesMut {
    let mut w = Writer::new(CMD_FETCH, stmt_id);
    w.set(20, &start.to_le_bytes());
    w.set(28, &count.to_le_bytes());
    w.finish()
}

/// 返回总行数和这一批的行。
pub fn parse_fetch(f: &Frame, cols: usize) -> Result<(i64, Vec<RawRow>)> {
    let rows = parse_rows(&mut f.body(), cols, f.u32_at(28)? as usize)?;
    Ok((f.i64_at(20)?, rows))
}

pub fn next_result(stmt_id: i32) -> BytesMut {
    Writer::new(CMD_NEXT_RESULT, stmt_id).finish()
}

/// 返回码为负时的错误消息。
pub fn error_message(f: &Frame, enc: Encoding) -> String {
    let parse = || -> Result<String> {
        let mut r = f.body();
        for _ in 0..3 {
            r.sized()?;
        }
        r.sized_text(enc)
    };
    match parse() {
        Ok(m) if !m.is_empty() => m,
        _ => enc
            .decode_lossy(&f.data[HEADER_LEN..])
            .trim_matches('\0')
            .to_string(),
    }
}

// ---------- 大字段 ----------

/// 一次最多读多少：BLOB 按字节，CLOB 按字符。
pub const BLOB_CHUNK: usize = 32000;
pub const CLOB_CHUNK: usize = 16000;

pub fn lob_length(stmt_id: i32, h: &LobHead, new_lob: bool) -> BytesMut {
    let mut w = Writer::new(CMD_LOB_LENGTH, stmt_id);
    w.push_u8(h.is_clob as u8);
    w.push_i64(h.blob_id);
    w.push_i16(h.group_id);
    w.push_i16(h.file_id);
    w.push_i32(h.page_no);
    if new_lob {
        w.push_i32(h.table_id);
        w.push_i16(h.col_id);
        push_ex(&mut w, h);
    }
    w.finish()
}

fn push_ex(w: &mut Writer, h: &LobHead) {
    w.push_i64(h.row_id);
    w.push_i16(h.ex_group_id);
    w.push_i16(h.ex_file_id);
    w.push_i32(h.ex_page_no);
}

pub fn parse_lob_length(f: &Frame) -> Result<usize> {
    let mut r = f.body();
    let n = if r.remaining() >= 8 {
        r.i64()?
    } else {
        r.u32()? as i64
    };
    usize::try_from(n).map_err(|_| invalid(format!("large object length {n}")))
}

/// 读到了哪一页，下一次读取时原样带上。
#[derive(Debug, Clone, Copy, Default)]
pub struct LobCursor {
    pub file_id: i16,
    pub page_no: i32,
    pub offset: i32,
}

pub fn lob_read(
    stmt_id: i32,
    h: &LobHead,
    cur: LobCursor,
    offset: i32,
    len: usize,
    new_lob: bool,
) -> BytesMut {
    let mut w = Writer::new(CMD_LOB_READ, stmt_id);
    w.push_u8(h.is_clob as u8);
    w.push_i32(h.table_id);
    w.push_i16(h.col_id);
    w.push_i64(h.blob_id);
    w.push_i16(h.group_id);
    w.push_i16(h.file_id);
    w.push_i32(h.page_no);
    w.push_i16(cur.file_id);
    w.push_i32(cur.page_no);
    w.push_i32(cur.offset);
    w.push_i32(offset);
    w.push_i32(len as i32);
    if new_lob {
        push_ex(&mut w, h);
    }
    w.finish()
}

pub struct LobChunk {
    pub over: bool,
    pub data: Bytes,
    pub cursor: LobCursor,
    /// CLOB 这一段的字符数。
    pub chars: Option<u32>,
}

pub fn parse_lob_read(f: &Frame) -> Result<LobChunk> {
    let mut r = f.body();
    let over = r.u8()? == 1;
    let n = r.i32()?;
    if n <= 0 {
        return Ok(LobChunk {
            over: true,
            data: Bytes::new(),
            cursor: LobCursor::default(),
            chars: None,
        });
    }
    let cursor = LobCursor {
        file_id: r.i16()?,
        page_no: r.i32()?,
        offset: r.i32()?,
    };
    Ok(LobChunk {
        over,
        data: r.bytes(n as usize)?,
        cursor,
        chars: r.u32().ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: Writer) -> Frame {
        Frame::new(w.finish().freeze()).unwrap()
    }

    fn sized(out: &mut Vec<u8>, b: &[u8]) {
        out.extend_from_slice(&(b.len() as i32).to_le_bytes());
        out.extend_from_slice(b);
    }

    fn response(head: &[(usize, &[u8])], start: usize, var: &[u8]) -> Frame {
        let mut d = vec![0u8; start];
        for (o, b) in head {
            d[*o..*o + b.len()].copy_from_slice(b);
        }
        d.extend_from_slice(var);
        Frame::new(d.into()).unwrap()
    }

    #[test]
    fn startup_layouts() {
        let f = Frame::new(startup(0, Some(&[7; 64])).freeze()).unwrap();
        assert_eq!(f.u8_at(28).unwrap(), 1);
        assert_eq!(f.u8_at(29).unwrap(), 2);
        assert_eq!(f.u16_at(35).unwrap(), 8);
        let mut r = f.body();
        assert_eq!(r.sized().unwrap(), DRIVER_VERSION);
        r.skip(1).unwrap();
        assert_eq!(r.sized().unwrap().len(), 64);
        assert_eq!(r.remaining(), 0);

        for (msg_version, start, version) in [(6u16, 64, "8.0.0.0"), (11, 80, "8.1.4.6")] {
            let mut v = Vec::new();
            sized(&mut v, version.as_bytes());
            v.extend_from_slice(&(-1i32).to_le_bytes());
            sized(&mut v, &[0x5a; 64]);
            v.extend_from_slice(&4352i32.to_le_bytes());
            let head: [(usize, &[u8]); 2] = [(40, &[1, 2]), (48, &msg_version.to_le_bytes())];
            let s = Startup::parse(&response(&head, start, &v)).unwrap();
            assert_eq!(s.version.as_deref(), Some(version));
            assert_eq!((s.cipher, s.hash), (Some(-1), Some(4352)));
            assert_eq!(s.public.unwrap().len(), 64);
        }
        assert!(Startup::parse(&Frame::new(vec![0x48; 100].into()).unwrap()).is_err());
    }

    #[test]
    fn login_layouts() {
        for (msg_version, start) in [(6, 64), (11, 80)] {
            let mut v = Vec::new();
            for s in ["DMSERVER", "SYSDBA", "", ""] {
                sized(&mut v, s.as_bytes());
            }
            v.extend_from_slice(&[0; 12]);
            sized(&mut v, b"GUID");
            sized(&mut v, b"DAMENG");
            let l = Login::parse(&response(&[], start, &v), Encoding::Utf8, msg_version).unwrap();
            assert_eq!((l.schema.as_str(), l.session_id), ("SYSDBA", None));
            v.extend_from_slice(&77i64.to_le_bytes());
            let l = Login::parse(&response(&[], start, &v), Encoding::Utf8, msg_version).unwrap();
            assert_eq!((l.db_name.as_str(), l.session_id), ("DAMENG", Some(77)));
        }
    }

    /// 两列（INT、VARCHAR）的结果集。
    fn result(rows: u32, damage: usize) -> Frame {
        let mut w = Writer::new(CMD_PREPARE, 1);
        w.set(20, &SQL_SELECT.to_le_bytes());
        w.set(22, &2u16.to_le_bytes());
        w.set(24, &(rows as i64).to_le_bytes());
        w.set(35, &rows.to_le_bytes());
        w.set(39, &3u32.to_le_bytes());
        w.push(b"hi\n");
        for (t, name) in [(INT, "A"), (VARCHAR, "B")] {
            for n in [t, 4, 0, 1] {
                w.push_i32(n);
            }
            w.push(&[0; 8]);
            for n in [1, 3, 1, 1] {
                w.push_i16(n);
            }
            w.push(name.as_bytes());
            w.push(b"TYPTS");
            w.push(&[1, 0]);
            w.push(b"C");
        }
        for i in 0..rows {
            w.push(&[0; 14]);
            w.push(&[4, 0]);
            w.push_i32(i as i32);
            if i % 2 == 0 {
                w.push(&NULL_MARK.to_le_bytes());
            } else {
                w.push(&LONG_MARK.to_le_bytes());
                w.push_sized(b"long");
            }
        }
        let b = w.finish().freeze();
        Frame::new(b.slice(..b.len() - damage)).unwrap()
    }

    #[test]
    fn result_sets() {
        let e = Executed::parse(&result(3, 0), Encoding::Utf8, true).unwrap();
        assert_eq!((e.print.as_str(), e.count), ("hi\n", 3));
        assert_eq!(e.columns[1].name, "B");
        assert_eq!(e.columns[1].table, "T");
        assert_eq!(e.columns[1].schema, "S");
        assert_eq!(e.columns[1].base_name, "C");
        assert_eq!(e.rows[1][1].as_deref(), Some(&b"long"[..]));
        assert_eq!(e.rows[2][1], None);
        // 截断的响应报错，不会崩溃。
        let full = result(3, 0).data.len();
        for damage in 1..full - HEADER_LEN {
            assert!(Executed::parse(&result(3, damage), Encoding::Utf8, true).is_err());
        }
        // 行数写得很大时，也不会先分配内存。
        let mut b = result(1, 0).data.to_vec();
        b[35..39].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Executed::parse(&Frame::new(b.into()).unwrap(), Encoding::Utf8, true).is_err());
    }

    #[test]
    fn statements_without_rows() {
        let mut w = Writer::new(CMD_PREPARE, 3);
        w.set(20, &SQL_BLOCK.to_le_bytes());
        w.set(24, &2i64.to_le_bytes());
        w.set(60, &1u32.to_le_bytes());
        let e = Executed::parse(&frame(w), Encoding::Utf8, true).unwrap();
        assert!(e.columns.is_empty() && e.in_tx);
        assert_eq!(e.count, 2);
        let mut w = Writer::new(CMD_PREPARE, 3);
        w.set(20, &SQL_SET_TIME_ZONE.to_le_bytes());
        w.push_i16(120);
        let e = Executed::parse(&frame(w), Encoding::Utf8, true).unwrap();
        assert_eq!(e.extra, Extra::TimeZone(120));
    }

    #[test]
    fn errors() {
        let mut w = Writer::new(CMD_PREPARE, 0);
        w.push_sized(&[1, 2]);
        w.push_sized(&[]);
        w.push_sized(&[9]);
        w.push_sized("语法分析出错".as_bytes());
        assert_eq!(error_message(&frame(w), Encoding::Utf8), "语法分析出错");
        let mut w = Writer::new(CMD_PREPARE, 0);
        w.push(b"plain\0");
        assert_eq!(error_message(&frame(w), Encoding::Utf8), "plain");
    }
}
