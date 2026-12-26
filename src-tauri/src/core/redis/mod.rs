//! Redis：键值数据库，不实现 SQL 的 `Session`。`KvSession` 是一条多路复用连接，
//! 提供扫描键、读取键的信息和成员、写入成员、执行一条命令。键和值都按字节处理。

pub mod analyze;
pub mod cluster;
pub mod command;
pub mod decode;
pub mod docs;
pub mod server;
pub mod split;
pub mod watch;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use redis::aio::MultiplexedConnection;
use redis::{
    AsyncConnectionConfig, Cmd, Pipeline, RedisConnectionInfo, RedisError, ServerError, Value,
};
use serde::de::Error as _;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::core::db::{ConnectOptions, DbError, DbResult, SslMode};
use crate::core::forward::Forwarder;

/// 字符串值只读取开头这么多字节。
pub const STRING_PREVIEW: usize = 64 * 1024;
/// 成员的值（hash 的值、list 的元素、stream 字段的值）只传开头这么多字节。
pub const MEMBER_PREVIEW: usize = 4 * 1024;
/// 命令行结果最多显示的元素个数（含嵌套）。
pub const MAX_ITEMS: usize = 10_000;
/// 命令行结果里字符串的总字节数上限。
const MAX_BYTES: usize = 4 * 1024 * 1024;

// ---------- 字节 ----------

/// 二进制安全的字节串：是 UTF-8 时序列化为字符串，否则为 `{ hex }`。前端回传时两种形式都可以。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Bytes(v)
    }
}

impl From<&str> for Bytes {
    fn from(v: &str) -> Self {
        Bytes(v.as_bytes().to_vec())
    }
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.as_bytes();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|c| {
            let h = (c[0] as char).to_digit(16)?;
            let l = (c[1] as char).to_digit(16)?;
            Some((h * 16 + l) as u8)
        })
        .collect()
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match std::str::from_utf8(&self.0) {
            Ok(t) => s.serialize_str(t),
            Err(_) => {
                let mut st = s.serialize_struct("Bytes", 1)?;
                st.serialize_field("hex", &to_hex(&self.0))?;
                st.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Text(String),
            Hex { hex: String },
        }
        match Repr::deserialize(d)? {
            Repr::Text(t) => Ok(Bytes(t.into_bytes())),
            Repr::Hex { hex } => from_hex(&hex)
                .map(Bytes)
                .ok_or_else(|| D::Error::custom("invalid hex")),
        }
    }
}

/// 值的开头部分。完整且是 UTF-8 时序列化为字符串；
/// 否则为 `{ text, len }`（截断的 UTF-8）或 `{ hex, len }`（二进制），len 是完整长度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    data: Vec<u8>,
    len: usize,
}

impl Blob {
    pub fn new(mut data: Vec<u8>, limit: usize) -> Self {
        let len = data.len();
        data.truncate(limit);
        Blob { data, len }
    }

    pub fn partial(data: Vec<u8>, len: usize) -> Self {
        Blob { data, len }
    }
}

impl Serialize for Blob {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let truncated = self.data.len() < self.len;
        let text = match std::str::from_utf8(&self.data) {
            Ok(t) if !truncated => return s.serialize_str(t),
            Ok(t) => Some(t),
            // 截断处可能落在一个字符的中间。
            Err(e) if truncated && e.error_len().is_none() => {
                std::str::from_utf8(&self.data[..e.valid_up_to()]).ok()
            }
            Err(_) => None,
        };
        let mut st = s.serialize_struct("Blob", 2)?;
        match text {
            Some(t) => st.serialize_field("text", t)?,
            None => st.serialize_field("hex", &to_hex(&self.data))?,
        }
        st.serialize_field("len", &self.len)?;
        st.end()
    }
}

// ---------- 返回给前端的结构 ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// 显示用的版本，如 `Redis 7.2.4`、`Valkey 8.0.1`。
    pub version: String,
    /// `standalone`、`cluster` 或 `sentinel`。
    pub mode: String,
    /// Redis 协议版本的主版本号，用来判断命令是否可用。
    pub major: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    pub key: Bytes,
    #[serde(rename = "type")]
    pub ty: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    #[serde(rename = "type")]
    pub ty: String,
    /// 剩余的过期时间（毫秒），-1 表示不过期。
    pub ttl: i64,
    pub len: Option<u64>,
    pub encoding: Option<String>,
    pub memory: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanPage {
    /// 下一次扫描的游标，为 "0" 时已扫描完。游标可能超过 JS 的安全整数，用字符串传。
    pub cursor: String,
    pub keys: Vec<KeyEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldValue {
    pub field: Bytes,
    pub value: Blob,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoredMember {
    pub member: Bytes,
    /// 分数按服务器返回的文本传，避免精度损失。
    pub score: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamEntry {
    pub id: String,
    pub fields: Vec<FieldValue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamGroup {
    pub name: String,
    pub consumers: i64,
    /// 已投递但还没有确认的消息数。
    pub pending: i64,
    pub last_delivered_id: String,
    /// 还没有投递给这个组的条目数（7.0 以上才有）。
    pub lag: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamConsumer {
    pub name: String,
    pub pending: i64,
    /// 距上次读取的毫秒数。
    pub idle_ms: i64,
}

/// 待确认的消息。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingEntry {
    pub id: String,
    pub consumer: String,
    pub idle_ms: i64,
    pub deliveries: i64,
}

/// 成员分页：cursor 为 "0" 时已读完（SCAN 类），或 None（按下标、分数读取时）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Members<T> {
    pub cursor: Option<String>,
    pub items: Vec<T>,
}

/// 写入一个键的操作，在一个事务里提交。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum KvOp {
    /// 替换整个字符串值，保留过期时间。expect 是打开时读到的值，不一致时放弃提交。
    Set {
        value: Bytes,
        #[serde(default)]
        expect: Option<Expect>,
    },
    /// 修改已有的字段时带 expect，新增的字段没有。
    HSet {
        field: Bytes,
        value: Bytes,
        #[serde(default)]
        expect: Option<Expect>,
    },
    HDel {
        field: Bytes,
    },
    /// 修改 list 的元素，expect 是打开时读到的值，不一致时放弃提交。
    LSet {
        index: i64,
        value: Bytes,
        expect: Expect,
    },
    LDel {
        index: i64,
        expect: Expect,
    },
    Push {
        value: Bytes,
        head: bool,
    },
    SAdd {
        member: Bytes,
    },
    SRem {
        member: Bytes,
    },
    ZAdd {
        member: Bytes,
        score: String,
    },
    ZRem {
        member: Bytes,
    },
    XAdd {
        id: String,
        fields: Vec<(Bytes, Bytes)>,
    },
    XDel {
        id: String,
    },
}

/// 值的开头部分和完整长度，用来确认 list 的元素没有变化。
#[derive(Debug, Clone, Deserialize)]
pub struct Expect {
    pub prefix: Bytes,
    pub len: usize,
}

impl Expect {
    fn matches(&self, v: &[u8]) -> bool {
        v.len() == self.len && v.starts_with(self.prefix.as_slice())
    }
}

/// 新建键的第一个值。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NewValue {
    String {
        value: Bytes,
    },
    Hash {
        field: Bytes,
        value: Bytes,
    },
    List {
        value: Bytes,
    },
    Set {
        member: Bytes,
    },
    Zset {
        member: Bytes,
        score: String,
    },
    Stream {
        id: String,
        fields: Vec<(Bytes, Bytes)>,
    },
}

/// 事务提交的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    Done,
    /// 键在打开后被修改过，这次提交已放弃。
    Changed,
    /// 新建的键已存在。
    Exists,
    /// 要修改的键已经不存在（被删除或已过期）。
    Missing,
}

// ---------- 命令行结果 ----------

/// 一个 RESP 值，元素和字符串超过上限时只显示开头。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Resp {
    Nil,
    /// 整数按文本传，避免超过 JS 的安全整数。
    Int {
        value: String,
    },
    Bulk {
        value: Blob,
    },
    Status {
        value: String,
    },
    Error {
        value: String,
    },
    Array {
        items: Vec<Resp>,
        total: usize,
    },
    Set {
        items: Vec<Resp>,
        total: usize,
    },
    Map {
        entries: Vec<(Resp, Resp)>,
        total: usize,
    },
    Double {
        value: String,
    },
    Bool {
        value: bool,
    },
    Verbatim {
        format: String,
        value: String,
    },
    BigNumber {
        value: String,
    },
    Push {
        kind: String,
        items: Vec<Resp>,
        total: usize,
    },
}

struct Budget {
    items: usize,
    bytes: usize,
}

impl Resp {
    pub fn from_value(v: Value) -> Resp {
        let mut b = Budget {
            items: MAX_ITEMS,
            bytes: MAX_BYTES,
        };
        Resp::convert(v, &mut b)
    }

    fn list(v: Vec<Value>, b: &mut Budget) -> (Vec<Resp>, usize) {
        let total = v.len();
        let mut out = Vec::new();
        for x in v {
            if b.items == 0 {
                break;
            }
            b.items -= 1;
            out.push(Resp::convert(x, b));
        }
        (out, total)
    }

    fn convert(v: Value, b: &mut Budget) -> Resp {
        match v {
            Value::Nil => Resp::Nil,
            Value::Int(n) => Resp::Int {
                value: n.to_string(),
            },
            Value::BulkString(d) => {
                let limit = b.bytes.min(STRING_PREVIEW);
                let blob = Blob::new(d, limit);
                b.bytes -= blob.data.len();
                Resp::Bulk { value: blob }
            }
            Value::SimpleString(s) => Resp::Status { value: s },
            Value::Okay => Resp::Status { value: "OK".into() },
            Value::ServerError(e) => Resp::Error {
                value: server_error(&e),
            },
            Value::Array(a) => {
                let (items, total) = Resp::list(a, b);
                Resp::Array { items, total }
            }
            Value::Set(a) => {
                let (items, total) = Resp::list(a, b);
                Resp::Set { items, total }
            }
            Value::Map(m) => {
                let total = m.len();
                let mut entries = Vec::new();
                for (k, v) in m {
                    if b.items == 0 {
                        break;
                    }
                    b.items -= 1;
                    entries.push((Resp::convert(k, b), Resp::convert(v, b)));
                }
                Resp::Map { entries, total }
            }
            Value::Attribute { data, .. } => Resp::convert(*data, b),
            Value::Double(d) => Resp::Double {
                value: d.to_string(),
            },
            Value::Boolean(x) => Resp::Bool { value: x },
            Value::VerbatimString { format, text } => Resp::Verbatim {
                format: format.to_string(),
                value: text,
            },
            Value::BigNumber(n) => Resp::BigNumber {
                value: String::from_utf8_lossy(&n).into_owned(),
            },
            Value::Push { kind, data } => {
                let (items, total) = Resp::list(data, b);
                Resp::Push {
                    kind: kind.to_string(),
                    items,
                    total,
                }
            }
            other => Resp::Status {
                value: format!("{other:?}"),
            },
        }
    }
}

// ---------- 值的转换 ----------

fn server_error(e: &ServerError) -> String {
    match e.details() {
        Some(d) => format!("{} {d}", e.code()),
        None => e.code().to_string(),
    }
}

fn convert(e: RedisError) -> DbError {
    let msg = match (e.code(), e.detail()) {
        (Some(c), Some(d)) => format!("{c} {d}"),
        (Some(c), None) => c.to_string(),
        _ => e.to_string(),
    };
    if e.is_io_error() || e.is_connection_dropped() {
        DbError::lost(msg)
    } else {
        DbError::new(msg)
    }
}

fn check(v: Value) -> DbResult<Value> {
    match v {
        Value::ServerError(e) => Err(DbError::new(server_error(&e))),
        v => Ok(v),
    }
}

fn bytes(v: Value) -> Option<Vec<u8>> {
    match v {
        Value::BulkString(b) => Some(b),
        Value::SimpleString(s) => Some(s.into_bytes()),
        Value::VerbatimString { text, .. } => Some(text.into_bytes()),
        Value::Okay => Some(b"OK".to_vec()),
        Value::Int(n) => Some(n.to_string().into_bytes()),
        Value::Double(d) => Some(d.to_string().into_bytes()),
        _ => None,
    }
}

fn text(v: Value) -> Option<String> {
    bytes(v).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::BulkString(b) => std::str::from_utf8(b).ok()?.parse().ok(),
        Value::SimpleString(s) => s.parse().ok(),
        _ => None,
    }
}

fn items(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) | Value::Set(a) => a,
        Value::Map(m) => m.into_iter().flat_map(|(k, v)| [k, v]).collect(),
        Value::Attribute { data, .. } => items(*data),
        _ => Vec::new(),
    }
}

/// 展平一层：RESP3 的 `[[m, s], ...]` 和 RESP2 的 `[m, s, ...]` 都变成后者。
fn flat(v: Value) -> Vec<Value> {
    let mut out = Vec::new();
    for x in items(v) {
        match x {
            Value::Array(a) => out.extend(a),
            x => out.push(x),
        }
    }
    out
}

fn pairs(v: Vec<Value>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut it = v.into_iter();
    let mut out = Vec::new();
    while let (Some(a), Some(b)) = (it.next(), it.next()) {
        out.push((bytes(a).unwrap_or_default(), bytes(b).unwrap_or_default()));
    }
    out
}

/// XINFO 返回的 `[name, value, ...]`（RESP3 是 map）。
fn named(v: Value) -> Vec<(String, Value)> {
    let mut it = items(v).into_iter();
    let mut out = Vec::new();
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        out.push((text(k).unwrap_or_default(), v));
    }
    out
}

fn take(fields: &mut [(String, Value)], name: &str) -> Value {
    fields
        .iter_mut()
        .find(|(k, _)| k == name)
        .map(|(_, v)| std::mem::replace(v, Value::Nil))
        .unwrap_or(Value::Nil)
}

/// `[cursor, [items...]]`
fn scan_reply(v: Value) -> (String, Vec<Value>) {
    let mut it = items(v).into_iter();
    let cursor = it.next().and_then(text).unwrap_or_else(|| "0".into());
    let list = it.next().map(flat).unwrap_or_default();
    (cursor, list)
}

/// 解析 INFO 的 `name:value` 行。
pub fn parse_info(s: &str) -> Vec<(String, String)> {
    s.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn cmd(name: &str) -> Cmd {
    redis::cmd(name)
}

/// 读取键长度的命令：字符串是字节数，其他类型是元素个数。模块类型没有。
fn len_command(ty: &str) -> Option<&'static str> {
    match ty {
        "string" => Some("STRLEN"),
        "hash" => Some("HLEN"),
        "list" => Some("LLEN"),
        "set" => Some("SCARD"),
        "zset" => Some("ZCARD"),
        "stream" => Some("XLEN"),
        _ => None,
    }
}

/// 对一个键的修改换成在事务里依次执行的命令，每条是参数列表。
/// 键的元素全部删掉时键会消失，过期时间也跟着丢失，所以先写入再删除，删除后又写回的元素不再删除。
/// list 删除的元素先改成占位值，最后用一条 LREM 一起删掉；追加放在修改之后，因为 LPUSH 会改变已有元素的下标。
/// restore_ttl 是不支持 KEEPTTL 时，写入字符串后要设回的过期时间。
fn plan(key: &[u8], ops: &[KvOp], keep_ttl: bool, restore_ttl: Option<i64>) -> Vec<Vec<Vec<u8>>> {
    let word = |s: &str| s.as_bytes().to_vec();
    let num = |n: i64| n.to_string().into_bytes();
    let placeholder = format!("__rain_data_deleted_{}__", std::process::id()).into_bytes();
    let mut out: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut removed: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut deleted = false;
    for (i, op) in ops.iter().enumerate() {
        let back = |x: &Bytes| {
            ops[i + 1..].iter().any(|o| match o {
                KvOp::HSet { field: m, .. }
                | KvOp::SAdd { member: m }
                | KvOp::ZAdd { member: m, .. } => m.0 == x.0,
                _ => false,
            })
        };
        match op {
            KvOp::Set { value, .. } => {
                let mut c = vec![word("SET"), key.to_vec(), value.0.clone()];
                if keep_ttl {
                    c.push(word("KEEPTTL"));
                }
                out.push(c);
                if let Some(t) = restore_ttl {
                    out.push(vec![word("PEXPIRE"), key.to_vec(), num(t)]);
                }
            }
            KvOp::HSet { field, value, .. } => out.push(vec![
                word("HSET"),
                key.to_vec(),
                field.0.clone(),
                value.0.clone(),
            ]),
            KvOp::HDel { field: m } | KvOp::SRem { member: m } | KvOp::ZRem { member: m }
                if back(m) => {}
            KvOp::HDel { field } => removed.push(vec![word("HDEL"), key.to_vec(), field.0.clone()]),
            KvOp::LSet { index, value, .. } => out.push(vec![
                word("LSET"),
                key.to_vec(),
                num(*index),
                value.0.clone(),
            ]),
            KvOp::LDel { index, .. } => {
                out.push(vec![
                    word("LSET"),
                    key.to_vec(),
                    num(*index),
                    placeholder.clone(),
                ]);
                deleted = true;
            }
            KvOp::SAdd { member } => out.push(vec![word("SADD"), key.to_vec(), member.0.clone()]),
            KvOp::SRem { member } => {
                removed.push(vec![word("SREM"), key.to_vec(), member.0.clone()])
            }
            KvOp::ZAdd { member, score } => out.push(vec![
                word("ZADD"),
                key.to_vec(),
                word(score),
                member.0.clone(),
            ]),
            KvOp::ZRem { member } => {
                removed.push(vec![word("ZREM"), key.to_vec(), member.0.clone()])
            }
            KvOp::XDel { id } => out.push(vec![word("XDEL"), key.to_vec(), word(id)]),
            KvOp::Push { .. } | KvOp::XAdd { .. } => {}
        }
    }
    for op in ops {
        match op {
            KvOp::Push { value, head } => {
                out.push(vec![
                    word(if *head { "LPUSH" } else { "RPUSH" }),
                    key.to_vec(),
                    value.0.clone(),
                ]);
            }
            KvOp::XAdd { id, fields } => {
                let mut c = vec![
                    word("XADD"),
                    key.to_vec(),
                    word(if id.is_empty() { "*" } else { id }),
                ];
                for (f, v) in fields {
                    c.push(f.0.clone());
                    c.push(v.0.clone());
                }
                out.push(c);
            }
            _ => {}
        }
    }
    out.append(&mut removed);
    if deleted {
        out.push(vec![word("LREM"), key.to_vec(), num(0), placeholder]);
    }
    out
}

// ---------- 会话 ----------

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// 连接服务器，需要时加上 TLS。
async fn open_stream(o: &ConnectOptions) -> DbResult<Box<dyn Stream>> {
    let tcp = TcpStream::connect((o.host.as_str(), o.port))
        .await
        .map_err(|e| DbError::new(format!("{}:{}: {e}", o.host, o.port)))?;
    let _ = tcp.set_nodelay(true);
    Ok(match o.ssl.mode {
        SslMode::Disable | SslMode::Prefer => Box::new(tcp),
        _ => {
            let c = crate::core::db::postgres::tls_connector(&o.ssl)?;
            let c = tokio_native_tls::TlsConnector::from(c);
            Box::new(
                c.connect(o.tls_host(), tcp)
                    .await
                    .map_err(|e| DbError::new(format!("TLS: {e}")))?,
            )
        }
    })
}

fn conn_info(o: &ConnectOptions, db: u32) -> RedisConnectionInfo {
    let mut info = RedisConnectionInfo::default()
        .set_db(db as i64)
        .set_skip_set_lib_name();
    if !o.user.is_empty() {
        info = info.set_username(&o.user);
    }
    if !o.password.is_empty() {
        info = info.set_password(&o.password);
    }
    info
}

/// 一条 Redis 连接。可以并发发送命令（多路复用），连接断开后 `is_closed` 为真。
/// 连接 Cluster 时按键把命令发到对应的节点，`is_closed` 只看连接时用的节点。
pub struct KvSession {
    conn: MultiplexedConnection,
    closed: Arc<AtomicBool>,
    _forward: Option<Arc<Forwarder>>,
    cluster: Option<cluster::Cluster>,
}

/// Cluster 扫描的游标写成 `节点地址/节点上的游标`，一个节点扫完换下一个，全部扫完为 `0`。
fn split_cursor(cursor: &str, origin_host: &str) -> Option<(cluster::Addr, String)> {
    let (addr, c) = cursor.rsplit_once('/')?;
    Some((cluster::parse_addr(addr, origin_host)?, c.to_string()))
}

impl KvSession {
    /// 建立连接并进入 db 号数据库。response_timeout 为 None 时命令不超时（命令行里的阻塞命令）。
    pub async fn connect(
        o: &ConnectOptions,
        db: u32,
        response_timeout: Option<Duration>,
    ) -> DbResult<Self> {
        let stream = open_stream(o).await?;
        let info = conn_info(o, db);
        let cfg = AsyncConnectionConfig::new()
            .set_connection_timeout(None)
            .set_response_timeout(response_timeout);
        let (conn, driver) = MultiplexedConnection::new_with_config(&info, stream, cfg)
            .await
            .map_err(convert)?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        tokio::spawn(async move {
            driver.await;
            flag.store(true, Ordering::SeqCst);
        });
        Ok(KvSession {
            conn,
            closed,
            _forward: o.forward.clone(),
            cluster: None,
        })
    }

    /// 把这条连接作为 Cluster 的入口：读取槽位表，之后按键把命令发到对应的节点。
    /// origin 是这个节点在配置里的地址，connect 用来连接其他节点。
    pub async fn into_cluster(
        mut self,
        origin: cluster::Addr,
        connect: cluster::Connector,
    ) -> DbResult<Self> {
        self.cluster = Some(cluster::Cluster::new(&self, origin, connect).await?);
        Ok(self)
    }

    pub fn is_cluster(&self) -> bool {
        self.cluster.is_some()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 发送一条命令，服务器返回的错误作为 Err。
    async fn query(&self, c: &Cmd) -> DbResult<Value> {
        match &self.cluster {
            Some(cl) => check(cl.query(self, c).await?),
            None => self.query_here(c).await,
        }
    }

    /// 发送一组命令，返回每条命令的结果；服务器返回的错误留在结果里。
    async fn pipeline(&self, p: &Pipeline) -> DbResult<Vec<Value>> {
        if p.is_empty() {
            return Ok(Vec::new());
        }
        match &self.cluster {
            Some(cl) => cl.pipeline(self, p).await,
            None => self.pipeline_here(p).await,
        }
    }

    /// 在这条连接上发送一条命令，不按 Cluster 路由。
    async fn query_here(&self, c: &Cmd) -> DbResult<Value> {
        let mut conn = self.conn.clone();
        check(conn.send_packed_command(c).await.map_err(convert)?)
    }

    async fn pipeline_here(&self, p: &Pipeline) -> DbResult<Vec<Value>> {
        let mut conn = self.conn.clone();
        conn.send_packed_commands(p, 0, p.len())
            .await
            .map_err(convert)
    }

    /// 在这条连接上发送一条命令，服务器返回的错误留在结果里。
    async fn one_here(&self, c: &Cmd) -> DbResult<Value> {
        let mut p = redis::pipe();
        p.add_command(c.clone());
        let mut conn = self.conn.clone();
        let r = conn.send_packed_commands(&p, 0, 1).await.map_err(convert)?;
        Ok(r.into_iter().next().unwrap_or(Value::Nil))
    }

    /// 槽位正在迁移时发到目标节点：先发 ASKING。
    async fn ask_here(&self, c: &Cmd) -> DbResult<Value> {
        let mut p = redis::pipe();
        p.cmd("ASKING");
        p.add_command(c.clone());
        let mut conn = self.conn.clone();
        let r = conn.send_packed_commands(&p, 1, 1).await.map_err(convert)?;
        Ok(r.into_iter().next().unwrap_or(Value::Nil))
    }

    /// 执行命令行里的一条命令。服务器返回的错误作为结果而不是 Err。
    pub async fn exec(&self, args: &[Vec<u8>]) -> DbResult<Resp> {
        let mut c = Cmd::new();
        for a in args {
            c.arg(a.as_slice());
        }
        if let Some(cl) = &self.cluster {
            return Ok(Resp::from_value(cl.exec(self, &c).await?));
        }
        let mut conn = self.conn.clone();
        match conn.send_packed_command(&c).await {
            Ok(v) => Ok(Resp::from_value(v)),
            Err(e) if e.code().is_some() && !e.is_io_error() => Ok(Resp::Error {
                value: convert(e).message,
            }),
            Err(e) => Err(convert(e)),
        }
    }

    pub async fn ping(&self) -> DbResult<()> {
        self.query(&cmd("PING")).await.map(|_| ())
    }

    /// 在 Sentinel 上查主节点的地址，不认识这个名称时返回 None。
    pub async fn sentinel_master(&self, name: &str) -> DbResult<Option<(String, u16)>> {
        let v = self
            .query(cmd("SENTINEL").arg("GET-MASTER-ADDR-BY-NAME").arg(name))
            .await?;
        let mut it = items(v).into_iter();
        let host = it.next().and_then(text);
        let port = it.next().and_then(|p| text(p)?.parse().ok());
        Ok(host.zip(port))
    }

    pub async fn client_id(&self) -> DbResult<i64> {
        int(&self.query(cmd("CLIENT").arg("ID")).await?).ok_or_else(|| DbError::new("CLIENT ID"))
    }

    /// 从另一条连接中断 id 号客户端的阻塞命令，返回是否中断了。
    pub async fn unblock(&self, id: i64) -> DbResult<bool> {
        let v = self
            .query(cmd("CLIENT").arg("UNBLOCK").arg(id).arg("ERROR"))
            .await?;
        Ok(int(&v) == Some(1))
    }

    /// 停止正在执行的 Lua 脚本（`SCRIPT KILL`）。返回 false 表示没有脚本在执行；
    /// 脚本已经写入数据时服务器拒绝（`UNKILLABLE`），返回错误。
    pub async fn script_kill(&self) -> DbResult<bool> {
        match self.query(cmd("SCRIPT").arg("KILL")).await {
            Ok(_) => Ok(true),
            Err(e) if !e.connection_lost && e.message.contains("NOTBUSY") => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn server_info(&self) -> DbResult<ServerInfo> {
        let v = self.query(cmd("INFO").arg("server")).await?;
        let info = parse_info(&text(v).unwrap_or_default());
        let get = |k: &str| info.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let redis_version = get("redis_version").unwrap_or_default();
        let version = match get("valkey_version") {
            Some(v) => format!("Valkey {v}"),
            None => format!("Redis {redis_version}"),
        };
        let major = redis_version
            .split('.')
            .next()
            .and_then(|m| m.parse().ok())
            .unwrap_or(0);
        Ok(ServerInfo {
            version,
            mode: get("redis_mode").unwrap_or_else(|| "standalone".into()),
            major,
        })
    }

    /// 数据库个数：`CONFIG GET databases`，没有权限时为 16。
    pub async fn database_count(&self) -> u32 {
        let Ok(v) = self.query(cmd("CONFIG").arg("GET").arg("databases")).await else {
            return 16;
        };
        flat(v)
            .into_iter()
            .nth(1)
            .and_then(|v| int(&v))
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(16)
    }

    /// 在每个主节点上执行同一条命令；不是 Cluster 时只在这条连接上执行。
    async fn on_masters(&self, c: &Cmd) -> DbResult<Vec<Value>> {
        let Some(cl) = &self.cluster else {
            return Ok(vec![self.query_here(c).await?]);
        };
        let mut out = Vec::new();
        for m in cl.masters() {
            out.push(cl.node(self, &m).await?.query_here(c).await?);
        }
        Ok(out)
    }

    /// `INFO keyspace`：有键的数据库和键数，Cluster 下是各主节点的合计。
    pub async fn keyspace(&self) -> DbResult<Vec<(u32, u64)>> {
        let mut out: Vec<(u32, u64)> = Vec::new();
        for v in self.on_masters(cmd("INFO").arg("keyspace")).await? {
            for (k, v) in parse_info(&text(v).unwrap_or_default()) {
                let Some(db) = k.strip_prefix("db").and_then(|d| d.parse().ok()) else {
                    continue;
                };
                let Some(keys) = v
                    .split(',')
                    .find_map(|p| p.strip_prefix("keys="))
                    .and_then(|n| n.parse::<u64>().ok())
                else {
                    continue;
                };
                match out.iter_mut().find(|(d, _)| *d == db) {
                    Some((_, n)) => *n += keys,
                    None => out.push((db, keys)),
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub async fn dbsize(&self) -> DbResult<u64> {
        let all = self.on_masters(&cmd("DBSIZE")).await?;
        Ok(all.iter().map(|v| int(v).unwrap_or(0).max(0) as u64).sum())
    }

    /// 一次 SCAN，返回下一个游标和这一批键名。Cluster 下依次扫描每个主节点。
    async fn scan_step(
        &self,
        cursor: &str,
        pattern: &str,
        ty: Option<&str>,
        server_type: bool,
        count: u32,
    ) -> DbResult<(String, Vec<Value>)> {
        let build = |cursor: &str| {
            let mut c = cmd("SCAN");
            c.arg(cursor)
                .arg("MATCH")
                .arg(if pattern.is_empty() { "*" } else { pattern });
            c.arg("COUNT").arg(count.max(1));
            if let (Some(t), true) = (ty, server_type) {
                c.arg("TYPE").arg(t);
            }
            c
        };
        let Some(cl) = &self.cluster else {
            return Ok(scan_reply(self.query_here(&build(cursor)).await?));
        };
        let masters = cl.masters();
        let (addr, at) = split_cursor(cursor, cl.origin_host())
            .unwrap_or_else(|| (masters[0].clone(), "0".into()));
        let (next, list) = scan_reply(cl.node(self, &addr).await?.query_here(&build(&at)).await?);
        let next = if next != "0" {
            format!("{}/{next}", cluster::format_addr(&addr))
        } else {
            match masters.iter().find(|m| **m > addr) {
                Some(m) => format!("{}/0", cluster::format_addr(m)),
                None => "0".into(),
            }
        };
        Ok((next, list))
    }

    /// 从 cursor 开始扫描，直到拿到 target 个键、扫描完或用完时间预算。
    /// ty 只在 6.0 以上传给 SCAN，更早的版本扫描后按 TYPE 过滤。
    pub async fn scan(
        &self,
        cursor: &str,
        pattern: &str,
        ty: Option<&str>,
        server_type: bool,
        count: u32,
        target: usize,
    ) -> DbResult<ScanPage> {
        let started = Instant::now();
        let mut cursor = cursor.to_string();
        let mut keys = Vec::new();
        loop {
            let (next, list) = self
                .scan_step(&cursor, pattern, ty, server_type, count)
                .await?;
            cursor = next;
            let names: Vec<Vec<u8>> = list.into_iter().filter_map(bytes).collect();
            let mut p = redis::pipe();
            for k in &names {
                p.cmd("TYPE").arg(k.as_slice());
            }
            let types = self.pipeline(&p).await?;
            for (k, t) in names.into_iter().zip(types) {
                let t = text(t).unwrap_or_default();
                if t == "none" || ty.is_some_and(|w| w != t) {
                    continue;
                }
                keys.push(KeyEntry {
                    key: Bytes(k),
                    ty: t,
                });
            }
            if cursor == "0"
                || keys.len() >= target
                || started.elapsed() > Duration::from_millis(300)
            {
                break;
            }
        }
        Ok(ScanPage { cursor, keys })
    }

    /// 扫描一批键名，不读取类型。ty 不为空且服务器不支持 `SCAN ... TYPE` 时按 TYPE 过滤。
    pub async fn scan_names(
        &self,
        cursor: &str,
        pattern: &str,
        ty: Option<&str>,
        server_type: bool,
        count: u32,
    ) -> DbResult<(String, Vec<Vec<u8>>)> {
        let (next, list) = self
            .scan_step(cursor, pattern, ty, server_type, count)
            .await?;
        let names: Vec<Vec<u8>> = list.into_iter().filter_map(bytes).collect();
        let Some(t) = ty.filter(|_| !server_type) else {
            return Ok((next, names));
        };
        let mut p = redis::pipe();
        for k in &names {
            p.cmd("TYPE").arg(k.as_slice());
        }
        let types = self.pipeline(&p).await?;
        let names = names
            .into_iter()
            .zip(types)
            .filter(|(_, v)| matches!(text(v.clone()), Some(s) if s == t))
            .map(|(k, _)| k)
            .collect();
        Ok((next, names))
    }

    /// 键的类型、TTL、长度、编码和内存。键不存在时返回 None。
    pub async fn key_info(&self, key: &[u8]) -> DbResult<Option<KeyInfo>> {
        let ty = text(self.query(cmd("TYPE").arg(key)).await?).unwrap_or_default();
        if ty == "none" {
            return Ok(None);
        }
        let len_cmd = len_command(&ty);
        let mut p = redis::pipe();
        p.cmd("PTTL").arg(key);
        p.cmd("OBJECT").arg("ENCODING").arg(key);
        p.cmd("MEMORY").arg("USAGE").arg(key);
        if let Some(c) = len_cmd {
            p.cmd(c).arg(key);
        }
        let mut r = self.pipeline(&p).await?.into_iter();
        let ttl = r.next().and_then(|v| int(&v)).unwrap_or(-1);
        let encoding = r.next().and_then(text);
        let memory = r.next().and_then(|v| int(&v)).map(|n| n.max(0) as u64);
        let len = r.next().and_then(|v| int(&v)).map(|n| n.max(0) as u64);
        Ok(Some(KeyInfo {
            ty,
            ttl: if ttl < 0 { -1 } else { ttl },
            len,
            encoding,
            memory,
        }))
    }

    /// 字符串值的开头 limit 字节。
    pub async fn string_value(&self, key: &[u8], limit: usize) -> DbResult<Blob> {
        let mut p = redis::pipe();
        p.cmd("STRLEN").arg(key);
        p.cmd("GETRANGE")
            .arg(key)
            .arg(0)
            .arg(limit.max(1) as i64 - 1);
        let mut r = self.pipeline(&p).await?.into_iter();
        let len = check(r.next().unwrap_or(Value::Nil))?;
        let data = check(r.next().unwrap_or(Value::Nil))?;
        let len = int(&len).unwrap_or(0).max(0) as usize;
        Ok(Blob::partial(bytes(data).unwrap_or_default(), len))
    }

    /// 完整的字符串值，键不存在时为 None。
    pub async fn get(&self, key: &[u8]) -> DbResult<Option<Vec<u8>>> {
        Ok(bytes(self.query(cmd("GET").arg(key)).await?))
    }

    pub async fn hash_scan(
        &self,
        key: &[u8],
        cursor: &str,
        pattern: &str,
        count: u32,
    ) -> DbResult<Members<FieldValue>> {
        let mut c = cmd("HSCAN");
        c.arg(key)
            .arg(cursor)
            .arg("MATCH")
            .arg(if pattern.is_empty() { "*" } else { pattern });
        c.arg("COUNT").arg(count.max(1));
        let (cursor, list) = scan_reply(self.query(&c).await?);
        Ok(Members {
            cursor: Some(cursor),
            items: pairs(list)
                .into_iter()
                .map(|(f, v)| FieldValue {
                    field: Bytes(f),
                    value: Blob::new(v, MEMBER_PREVIEW),
                })
                .collect(),
        })
    }

    pub async fn hash_get(&self, key: &[u8], field: &[u8]) -> DbResult<Option<Vec<u8>>> {
        Ok(bytes(self.query(cmd("HGET").arg(key).arg(field)).await?))
    }

    /// list 的 [start, stop] 下标范围（含两端）。
    pub async fn list_range(&self, key: &[u8], start: i64, stop: i64) -> DbResult<Vec<Blob>> {
        let v = self
            .query(cmd("LRANGE").arg(key).arg(start).arg(stop))
            .await?;
        Ok(items(v)
            .into_iter()
            .map(|x| Blob::new(bytes(x).unwrap_or_default(), MEMBER_PREVIEW))
            .collect())
    }

    pub async fn list_index(&self, key: &[u8], index: i64) -> DbResult<Option<Vec<u8>>> {
        Ok(bytes(self.query(cmd("LINDEX").arg(key).arg(index)).await?))
    }

    pub async fn set_scan(
        &self,
        key: &[u8],
        cursor: &str,
        pattern: &str,
        count: u32,
    ) -> DbResult<Members<Bytes>> {
        let mut c = cmd("SSCAN");
        c.arg(key)
            .arg(cursor)
            .arg("MATCH")
            .arg(if pattern.is_empty() { "*" } else { pattern });
        c.arg("COUNT").arg(count.max(1));
        let (cursor, list) = scan_reply(self.query(&c).await?);
        Ok(Members {
            cursor: Some(cursor),
            items: list.into_iter().filter_map(bytes).map(Bytes).collect(),
        })
    }

    fn scored(v: Vec<Value>) -> Vec<ScoredMember> {
        pairs(v)
            .into_iter()
            .map(|(m, s)| ScoredMember {
                member: Bytes(m),
                score: String::from_utf8_lossy(&s).into_owned(),
            })
            .collect()
    }

    /// 按分数排序的 [start, stop] 名次范围，rev 时从高到低。
    pub async fn zset_range(
        &self,
        key: &[u8],
        start: i64,
        stop: i64,
        rev: bool,
    ) -> DbResult<Vec<ScoredMember>> {
        let mut c = cmd(if rev { "ZREVRANGE" } else { "ZRANGE" });
        c.arg(key).arg(start).arg(stop).arg("WITHSCORES");
        Ok(Self::scored(flat(self.query(&c).await?)))
    }

    /// 分数在 [min, max] 之间的成员（min、max 可以是 `-inf`、`(1.5` 等），从 offset 开始取 count 个。
    pub async fn zset_by_score(
        &self,
        key: &[u8],
        min: &str,
        max: &str,
        rev: bool,
        offset: i64,
        count: i64,
    ) -> DbResult<Vec<ScoredMember>> {
        let mut c = cmd(if rev {
            "ZREVRANGEBYSCORE"
        } else {
            "ZRANGEBYSCORE"
        });
        c.arg(key);
        if rev {
            c.arg(max).arg(min);
        } else {
            c.arg(min).arg(max);
        }
        c.arg("WITHSCORES").arg("LIMIT").arg(offset).arg(count);
        Ok(Self::scored(flat(self.query(&c).await?)))
    }

    pub async fn zset_scan(
        &self,
        key: &[u8],
        cursor: &str,
        pattern: &str,
        count: u32,
    ) -> DbResult<Members<ScoredMember>> {
        let mut c = cmd("ZSCAN");
        c.arg(key)
            .arg(cursor)
            .arg("MATCH")
            .arg(if pattern.is_empty() { "*" } else { pattern });
        c.arg("COUNT").arg(count.max(1));
        let (cursor, list) = scan_reply(self.query(&c).await?);
        Ok(Members {
            cursor: Some(cursor),
            items: Self::scored(list),
        })
    }

    /// stream 的 ID 范围：正序时从 start 到 end，rev 时从 end 到 start，最多 count 条。
    pub async fn stream_range(
        &self,
        key: &[u8],
        start: &str,
        end: &str,
        rev: bool,
        count: u32,
    ) -> DbResult<Vec<StreamEntry>> {
        let mut c = cmd(if rev { "XREVRANGE" } else { "XRANGE" });
        c.arg(key);
        if rev {
            c.arg(end).arg(start);
        } else {
            c.arg(start).arg(end);
        }
        c.arg("COUNT").arg(count.max(1));
        let v = self.query(&c).await?;
        Ok(items(v)
            .into_iter()
            .filter_map(|e| {
                let mut it = items(e).into_iter();
                let id = text(it.next()?)?;
                let fields = pairs(items(it.next()?))
                    .into_iter()
                    .map(|(f, v)| FieldValue {
                        field: Bytes(f),
                        value: Blob::new(v, MEMBER_PREVIEW),
                    })
                    .collect();
                Some(StreamEntry { id, fields })
            })
            .collect())
    }

    /// stream 的消费组（`XINFO GROUPS`）。
    pub async fn stream_groups(&self, key: &[u8]) -> DbResult<Vec<StreamGroup>> {
        let v = self.query(cmd("XINFO").arg("GROUPS").arg(key)).await?;
        Ok(items(v)
            .into_iter()
            .map(|g| {
                let mut f = named(g);
                StreamGroup {
                    name: text(take(&mut f, "name")).unwrap_or_default(),
                    consumers: int(&take(&mut f, "consumers")).unwrap_or(0),
                    pending: int(&take(&mut f, "pending")).unwrap_or(0),
                    last_delivered_id: text(take(&mut f, "last-delivered-id")).unwrap_or_default(),
                    lag: int(&take(&mut f, "lag")),
                }
            })
            .collect())
    }

    /// 消费组里的消费者（`XINFO CONSUMERS`）。
    pub async fn stream_consumers(&self, key: &[u8], group: &str) -> DbResult<Vec<StreamConsumer>> {
        let v = self
            .query(cmd("XINFO").arg("CONSUMERS").arg(key).arg(group))
            .await?;
        Ok(items(v)
            .into_iter()
            .map(|c| {
                let mut f = named(c);
                StreamConsumer {
                    name: text(take(&mut f, "name")).unwrap_or_default(),
                    pending: int(&take(&mut f, "pending")).unwrap_or(0),
                    idle_ms: int(&take(&mut f, "idle")).unwrap_or(0),
                }
            })
            .collect())
    }

    /// 消费组里最早的 count 条待确认消息（`XPENDING key group - + count`）。
    pub async fn stream_pending(
        &self,
        key: &[u8],
        group: &str,
        count: u32,
    ) -> DbResult<Vec<PendingEntry>> {
        let mut c = cmd("XPENDING");
        c.arg(key).arg(group).arg("-").arg("+").arg(count.max(1));
        Ok(items(self.query(&c).await?)
            .into_iter()
            .filter_map(|e| {
                let mut it = items(e).into_iter();
                Some(PendingEntry {
                    id: text(it.next()?)?,
                    consumer: text(it.next()?)?,
                    idle_ms: int(&it.next()?).unwrap_or(0),
                    deliveries: int(&it.next()?).unwrap_or(0),
                })
            })
            .collect())
    }

    /// 修剪 stream：minid 为假时只保留最新的 threshold 条（MAXLEN），否则删掉 ID 小于 threshold 的条目（MINID，6.2 以上）。
    /// approx 时加 `~`，按内部节点整块删除，更快但可能多留一些。返回删掉的条目数。
    pub async fn stream_trim(
        &self,
        key: &[u8],
        minid: bool,
        threshold: &str,
        approx: bool,
    ) -> DbResult<u64> {
        let mut c = cmd("XTRIM");
        c.arg(key).arg(if minid { "MINID" } else { "MAXLEN" });
        if approx {
            c.arg("~");
        }
        c.arg(threshold);
        Ok(int(&self.query(&c).await?).unwrap_or(0).max(0) as u64)
    }

    pub async fn delete(&self, keys: &[Bytes]) -> DbResult<u64> {
        if keys.is_empty() {
            return Ok(0);
        }
        if self.is_cluster() {
            // 不同槽位的键不能在一条命令里删除，逐个发到各自的节点。
            let mut p = redis::pipe();
            for k in keys {
                p.cmd("UNLINK").arg(k.as_slice());
            }
            let mut n = 0;
            for v in self.pipeline(&p).await? {
                n += int(&check(v)?).unwrap_or(0).max(0) as u64;
            }
            return Ok(n);
        }
        let mut c = cmd("UNLINK");
        for k in keys {
            c.arg(k.as_slice());
        }
        let n = match self.query(&c).await {
            Ok(v) => v,
            Err(e) if !e.connection_lost && e.message.contains("unknown command") => {
                let mut c = cmd("DEL");
                for k in keys {
                    c.arg(k.as_slice());
                }
                self.query(&c).await?
            }
            Err(e) => return Err(e),
        };
        Ok(int(&n).unwrap_or(0).max(0) as u64)
    }

    /// 重命名。overwrite 为假且目标已存在时返回 false。
    pub async fn rename(&self, key: &[u8], to: &[u8], overwrite: bool) -> DbResult<bool> {
        if overwrite {
            self.query(cmd("RENAME").arg(key).arg(to)).await?;
            return Ok(true);
        }
        Ok(int(&self.query(cmd("RENAMENX").arg(key).arg(to)).await?) == Some(1))
    }

    pub async fn exists(&self, key: &[u8]) -> DbResult<bool> {
        Ok(int(&self.query(cmd("EXISTS").arg(key)).await?) == Some(1))
    }

    /// `COPY`（6.2 以上）复制到 db 号数据库（None 时当前库）的 to。服务器不认识 COPY、
    /// 或 Cluster 下两个键不在同一个槽位时返回 None，由调用方改用 DUMP + RESTORE；
    /// 源不存在或目标已存在且不覆盖时返回 Some(false)。
    pub async fn copy(
        &self,
        key: &[u8],
        to: &[u8],
        db: Option<u32>,
        replace: bool,
    ) -> DbResult<Option<bool>> {
        let mut c = cmd("COPY");
        c.arg(key).arg(to);
        if let Some(d) = db {
            c.arg("DB").arg(d);
        }
        if replace {
            c.arg("REPLACE");
        }
        if self.is_cluster() && cluster::key_slot(key) != cluster::key_slot(to) {
            return Ok(None);
        }
        match self.query(&c).await {
            Ok(v) => Ok(Some(int(&v) == Some(1))),
            Err(e)
                if !e.connection_lost
                    && e.message.to_ascii_lowercase().contains("unknown command") =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// `DUMP` 序列化的值和剩余过期时间（毫秒，0 表示不过期），键不存在时为 None。
    pub async fn dump(&self, key: &[u8]) -> DbResult<Option<(Vec<u8>, i64)>> {
        let mut p = redis::pipe();
        p.cmd("DUMP").arg(key);
        p.cmd("PTTL").arg(key);
        let mut r = self.pipeline(&p).await?.into_iter();
        let Some(data) = bytes(check(r.next().unwrap_or(Value::Nil))?) else {
            return Ok(None);
        };
        let ttl = r.next().and_then(|v| int(&v)).unwrap_or(-1);
        Ok(Some((data, ttl.max(0))))
    }

    /// `RESTORE` DUMP 得到的值，目标已存在且不覆盖时返回 false。
    pub async fn restore(
        &self,
        key: &[u8],
        ttl_ms: i64,
        data: &[u8],
        replace: bool,
    ) -> DbResult<bool> {
        let mut c = cmd("RESTORE");
        c.arg(key).arg(ttl_ms.max(0)).arg(data);
        if replace {
            c.arg("REPLACE");
        }
        match self.query(&c).await {
            Ok(_) => Ok(true),
            Err(e) if !e.connection_lost && e.message.starts_with("BUSYKEY") => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `MOVE` 到 db 号数据库，源不存在或目标已有同名键时返回 false。
    pub async fn move_to(&self, key: &[u8], db: u32) -> DbResult<bool> {
        Ok(int(&self.query(cmd("MOVE").arg(key).arg(db)).await?) == Some(1))
    }

    /// 设置过期时间（毫秒），None 时移除过期时间。返回键是否存在。
    pub async fn expire(&self, key: &[u8], ttl_ms: Option<i64>) -> DbResult<bool> {
        let v = match ttl_ms {
            Some(ms) => self.query(cmd("PEXPIRE").arg(key).arg(ms.max(1))).await?,
            None => {
                let v = self.query(cmd("PERSIST").arg(key)).await?;
                if int(&v) == Some(0) {
                    return Ok(int(&self.query(cmd("EXISTS").arg(key)).await?) == Some(1));
                }
                v
            }
        };
        Ok(int(&v) == Some(1))
    }

    /// 给一组键设置过期时间（毫秒），None 时移除过期时间。返回改了几个键（已不存在的键不算）。
    pub async fn expire_many(&self, keys: &[Vec<u8>], ttl_ms: Option<i64>) -> DbResult<u64> {
        let mut p = redis::pipe();
        for k in keys {
            match ttl_ms {
                Some(ms) => p.cmd("PEXPIRE").arg(k.as_slice()).arg(ms.max(1)),
                None => p.cmd("PERSIST").arg(k.as_slice()),
            };
        }
        let mut n = 0;
        for v in self.pipeline(&p).await? {
            if int(&check(v)?) == Some(1) {
                n += 1;
            }
        }
        Ok(n)
    }

    /// 清空当前数据库，all 时清空全部数据库。用 ASYNC 在后台释放内存，不阻塞服务器。
    /// Cluster 下在每个主节点上执行。
    pub async fn flush(&self, all: bool) -> DbResult<()> {
        self.on_masters(cmd(if all { "FLUSHALL" } else { "FLUSHDB" }).arg("ASYNC"))
            .await
            .map(|_| ())
    }

    /// WATCH + MULTI + EXEC 执行 cmds。键在 WATCH 之后被修改时返回 Changed。
    async fn transact(&self, p: &Pipeline) -> DbResult<Applied> {
        let mut t = redis::pipe();
        t.cmd("MULTI");
        for c in p.cmd_iter() {
            t.add_command(c.clone());
        }
        t.cmd("EXEC");
        let r = self.pipeline(&t).await?;
        // 排队时出错（参数不对等）的命令会让 EXEC 返回 EXECABORT，整个事务不执行。
        if let Some(Value::ServerError(e)) = r.iter().find(|v| matches!(v, Value::ServerError(_))) {
            return Err(DbError::new(server_error(e)));
        }
        match r.into_iter().last() {
            Some(Value::Nil) => Ok(Applied::Changed),
            Some(Value::ServerError(e)) => Err(DbError::new(server_error(&e))),
            Some(v) => {
                for x in items(v) {
                    if let Value::ServerError(e) = x {
                        return Err(DbError::new(server_error(&e)));
                    }
                }
                Ok(Applied::Done)
            }
            None => Ok(Applied::Done),
        }
    }

    /// 新建键并写入第一个值。只应在独占的连接上调用（用到 WATCH）。
    pub async fn create(
        &self,
        key: &[u8],
        value: &NewValue,
        ttl_ms: Option<i64>,
    ) -> DbResult<Applied> {
        self.query(cmd("WATCH").arg(key)).await?;
        if int(&self.query(cmd("EXISTS").arg(key)).await?) == Some(1) {
            self.query(&cmd("UNWATCH")).await?;
            return Ok(Applied::Exists);
        }
        let mut p = redis::pipe();
        match value {
            NewValue::String { value } => {
                p.cmd("SET").arg(key).arg(value.as_slice());
            }
            NewValue::Hash { field, value } => {
                p.cmd("HSET")
                    .arg(key)
                    .arg(field.as_slice())
                    .arg(value.as_slice());
            }
            NewValue::List { value } => {
                p.cmd("RPUSH").arg(key).arg(value.as_slice());
            }
            NewValue::Set { member } => {
                p.cmd("SADD").arg(key).arg(member.as_slice());
            }
            NewValue::Zset { member, score } => {
                p.cmd("ZADD").arg(key).arg(score).arg(member.as_slice());
            }
            NewValue::Stream { id, fields } => {
                let c = p
                    .cmd("XADD")
                    .arg(key)
                    .arg(if id.is_empty() { "*" } else { id });
                for (f, v) in fields {
                    c.arg(f.as_slice()).arg(v.as_slice());
                }
            }
        }
        if let Some(ms) = ttl_ms {
            p.cmd("PEXPIRE").arg(key).arg(ms.max(1));
        }
        match self.transact(&p).await? {
            Applied::Changed => Ok(Applied::Exists),
            r => Ok(r),
        }
    }

    /// 在一个事务里提交对一个键的修改。只应在独占的连接上调用（用到 WATCH）。
    /// 修改的值先按 expect 确认没有变化；删除的元素先改成占位值，再用 LREM 一起删掉。
    pub async fn apply(&self, key: &[u8], ops: &[KvOp], keep_ttl: bool) -> DbResult<Applied> {
        self.query(cmd("WATCH").arg(key)).await?;
        if int(&self.query(cmd("EXISTS").arg(key)).await?) != Some(1) {
            self.query(&cmd("UNWATCH")).await?;
            return Ok(Applied::Missing);
        }
        let mut checks = redis::pipe();
        let mut expects = Vec::new();
        for op in ops {
            match op {
                KvOp::LSet { index, expect, .. } | KvOp::LDel { index, expect } => {
                    checks.cmd("LINDEX").arg(key).arg(*index);
                    expects.push(expect);
                }
                KvOp::Set {
                    expect: Some(expect),
                    ..
                } => {
                    checks.cmd("GET").arg(key);
                    expects.push(expect);
                }
                KvOp::HSet {
                    field,
                    expect: Some(expect),
                    ..
                } => {
                    checks.cmd("HGET").arg(key).arg(field.as_slice());
                    expects.push(expect);
                }
                _ => {}
            }
        }
        let got = self.pipeline(&checks).await?;
        for (v, e) in got.into_iter().zip(expects) {
            if !bytes(check(v)?).is_some_and(|b| e.matches(&b)) {
                self.query(&cmd("UNWATCH")).await?;
                return Ok(Applied::Changed);
            }
        }
        let restore_ttl = self.restore_ttl(key, ops, keep_ttl).await?;
        let mut p = redis::pipe();
        for args in plan(key, ops, keep_ttl, restore_ttl) {
            let mut c = Cmd::new();
            for a in &args {
                c.arg(a.as_slice());
            }
            p.add_command(c);
        }
        self.transact(&p).await
    }

    /// 旧版本没有 `SET ... KEEPTTL`：要替换字符串时先记下剩余时间，写入后再设回去。
    async fn restore_ttl(&self, key: &[u8], ops: &[KvOp], keep_ttl: bool) -> DbResult<Option<i64>> {
        if keep_ttl || !ops.iter().any(|o| matches!(o, KvOp::Set { .. })) {
            return Ok(None);
        }
        let t = int(&self.query(cmd("PTTL").arg(key)).await?).unwrap_or(-1);
        Ok((t > 0).then_some(t))
    }

    /// 提交 ops 时会执行的命令，每条一行，参数按命令行的写法加引号。不修改数据。
    pub async fn preview(&self, key: &[u8], ops: &[KvOp], keep_ttl: bool) -> DbResult<Vec<String>> {
        let restore_ttl = self.restore_ttl(key, ops, keep_ttl).await?;
        let line = |args: &[Vec<u8>]| {
            args.iter()
                .map(|a| split::quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut out = vec![
            line(&[b"WATCH".to_vec(), key.to_vec()]),
            "MULTI".to_string(),
        ];
        out.extend(
            plan(key, ops, keep_ttl, restore_ttl)
                .iter()
                .map(|c| line(c)),
        );
        out.push("EXEC".into());
        Ok(out)
    }

    /// 命令的标志（`COMMAND INFO`），服务器不支持或命令不存在时为 None。
    /// 全部命令的说明（`COMMAND DOCS`，7.0 以上）。
    pub async fn command_docs(&self) -> DbResult<Vec<docs::CommandDoc>> {
        let v = self.query(cmd("COMMAND").arg("DOCS")).await?;
        Ok(docs::parse_docs(v))
    }

    pub async fn command_flags(&self, name: &str) -> Option<Vec<String>> {
        let v = self
            .query(cmd("COMMAND").arg("INFO").arg(name))
            .await
            .ok()?;
        let info = items(v).into_iter().next()?;
        let flags = items(info).into_iter().nth(2)?;
        Some(items(flags).into_iter().filter_map(text).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_serde() {
        assert_eq!(serde_json::to_string(&Bytes::from("键")).unwrap(), "\"键\"");
        assert_eq!(
            serde_json::to_string(&Bytes(vec![0xff, 0])).unwrap(),
            r#"{"hex":"ff00"}"#
        );
        let b: Bytes = serde_json::from_str(r#"{"hex":"ff00"}"#).unwrap();
        assert_eq!(b.0, [0xff, 0]);
        let b: Bytes = serde_json::from_str("\"a\"").unwrap();
        assert_eq!(b.0, b"a");
        assert!(serde_json::from_str::<Bytes>(r#"{"hex":"f"}"#).is_err());
    }

    #[test]
    fn blob_serde() {
        assert_eq!(
            serde_json::to_string(&Blob::new(b"abc".to_vec(), 10)).unwrap(),
            "\"abc\""
        );
        assert_eq!(
            serde_json::to_string(&Blob::new("中文".as_bytes().to_vec(), 4)).unwrap(),
            r#"{"text":"中","len":6}"#
        );
        assert_eq!(
            serde_json::to_string(&Blob::new(vec![0xff, 1, 2], 2)).unwrap(),
            r#"{"hex":"ff01","len":3}"#
        );
    }

    #[test]
    fn info_lines() {
        let i = parse_info(
            "# Keyspace\r\ndb0:keys=3,expires=0,avg_ttl=0\r\ndb5:keys=1,expires=1,avg_ttl=9\r\n",
        );
        assert_eq!(i.len(), 2);
        assert_eq!(i[1], ("db5".into(), "keys=1,expires=1,avg_ttl=9".into()));
    }
}
