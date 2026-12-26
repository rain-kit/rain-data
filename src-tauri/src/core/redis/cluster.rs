//! Redis Cluster：按键的槽位把命令发到负责它的主节点。每个节点一条多路复用连接，按需建立；
//! 节点回复 `MOVED` 时刷新槽位表再发到新节点，回复 `ASK` 时先发 `ASKING` 再发到迁移目标。
//! 连接其他节点的方式由调用方提供（经同样的隧道或代理转发到节点地址）。

use std::collections::HashMap;
use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use futures_util::future::try_join_all;
use redis::{Arg, Cmd, Pipeline, Value};

use super::{KvSession, cmd, int, items, text};
use crate::core::db::DbResult;

/// 槽位总数。
pub const SLOTS: usize = 16384;
/// 一条命令最多跟随几次重定向。
const MAX_REDIRECTS: usize = 5;

/// 节点地址（主机、端口）。
pub type Addr = (String, u16);
pub type NodeFuture = Pin<Box<dyn Future<Output = DbResult<KvSession>> + Send>>;
/// 连接另一个节点，返回进入 0 号数据库的普通连接。
pub type Connector = Arc<dyn Fn(String, u16) -> NodeFuture + Send + Sync>;

fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// 键所在的槽位。键里有 `{...}` 且括号里不为空时只按括号里的部分计算（hash tag）。
pub fn key_slot(key: &[u8]) -> u16 {
    let tagged = key.iter().position(|&b| b == b'{').and_then(|s| {
        let rest = &key[s + 1..];
        let e = rest.iter().position(|&b| b == b'}')?;
        (e > 0).then(|| &rest[..e])
    });
    crc16(tagged.unwrap_or(key)) % SLOTS as u16
}

/// 地址写成 `host:port`，IPv6 加方括号。
pub fn format_addr(a: &Addr) -> String {
    if a.0.contains(':') {
        format!("[{}]:{}", a.0, a.1)
    } else {
        format!("{}:{}", a.0, a.1)
    }
}

/// 解析 `host:port`、`[v6]:port`；主机为空时用 origin 的主机（节点不知道自己的地址时这样回复）。
pub fn parse_addr(s: &str, origin_host: &str) -> Option<Addr> {
    let (host, port) = s.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = if host.is_empty() || host == "?" {
        origin_host
    } else {
        host
    };
    Some((host.to_string(), port))
}

/// 键在命令参数里的位置；不带键的命令返回 None，发到连接的节点。
/// 只用来选节点，选错时服务器会回复 MOVED，再按回复重发。
pub fn route_key<'a>(args: &[&'a [u8]]) -> Option<&'a [u8]> {
    const KEYLESS: &[&str] = &[
        "ACL",
        "ASKING",
        "AUTH",
        "BGREWRITEAOF",
        "BGSAVE",
        "CLIENT",
        "CLUSTER",
        "COMMAND",
        "CONFIG",
        "DBSIZE",
        "DEBUG",
        "DISCARD",
        "ECHO",
        "EXEC",
        "FAILOVER",
        "FLUSHALL",
        "FLUSHDB",
        "FUNCTION",
        "HELLO",
        "INFO",
        "KEYS",
        "LASTSAVE",
        "LATENCY",
        "LOLWUT",
        "MODULE",
        "MONITOR",
        "MULTI",
        "PING",
        "PSUBSCRIBE",
        "PUBLISH",
        "PUBSUB",
        "PUNSUBSCRIBE",
        "QUIT",
        "RANDOMKEY",
        "READONLY",
        "READWRITE",
        "REPLICAOF",
        "RESET",
        "ROLE",
        "SAVE",
        "SCAN",
        "SCRIPT",
        "SELECT",
        "SENTINEL",
        "SHUTDOWN",
        "SLAVEOF",
        "SLOWLOG",
        "SPUBLISH",
        "SUBSCRIBE",
        "SWAPDB",
        "TIME",
        "UNSUBSCRIBE",
        "UNWATCH",
        "WAIT",
        "WAITAOF",
    ];
    let name = String::from_utf8_lossy(args.first()?).to_ascii_uppercase();
    let at = |i: usize| args.get(i).copied();
    match name.as_str() {
        n if KEYLESS.contains(&n) => None,
        "OBJECT" | "MEMORY" | "XINFO" | "XGROUP" => at(2),
        "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" => {
            let n: usize = std::str::from_utf8(at(2)?).ok()?.parse().ok()?;
            if n > 0 { at(3) } else { None }
        }
        "XREAD" | "XREADGROUP" => {
            let i = args
                .iter()
                .position(|a| a.eq_ignore_ascii_case(b"STREAMS"))?;
            at(i + 1)
        }
        _ => at(1),
    }
}

fn cmd_args(c: &Cmd) -> Vec<&[u8]> {
    c.args_iter()
        .filter_map(|a| match a {
            Arg::Simple(b) => Some(b),
            _ => None,
        })
        .collect()
}

/// 槽位表：每个槽位的主节点。
#[derive(Debug, Default)]
pub struct SlotMap {
    /// 槽位 → nodes 的下标；为空时没有读到槽位表。
    owners: Vec<u16>,
    nodes: Vec<Addr>,
}

const NO_OWNER: u16 = u16::MAX;

impl SlotMap {
    fn owner(&self, slot: u16) -> Option<&Addr> {
        let i = *self.owners.get(slot as usize)?;
        self.nodes.get(i as usize)
    }

    /// 负责槽位的主节点，按地址排序。
    pub fn masters(&self) -> Vec<Addr> {
        let mut m = self.nodes.clone();
        m.sort();
        m
    }
}

/// 解析 `CLUSTER SLOTS`：`[[start, end, [host, port, id, ...], 副本...], ...]`。
pub fn parse_slots(v: Value, origin_host: &str) -> SlotMap {
    let mut map = SlotMap {
        owners: vec![NO_OWNER; SLOTS],
        nodes: Vec::new(),
    };
    for range in items(v) {
        let mut it = items(range).into_iter();
        let (Some(start), Some(end), Some(master)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let (Some(start), Some(end)) = (int(&start), int(&end)) else {
            continue;
        };
        if start > end {
            continue;
        }
        let mut m = items(master).into_iter();
        let host = m.next().and_then(text).unwrap_or_default();
        let Some(port) = m
            .next()
            .and_then(|p| int(&p))
            .and_then(|p| u16::try_from(p).ok())
        else {
            continue;
        };
        let host = if host.is_empty() || host == "?" {
            origin_host.to_string()
        } else {
            host
        };
        let addr = (host, port);
        let i = match map.nodes.iter().position(|n| *n == addr) {
            Some(i) => i,
            None => {
                map.nodes.push(addr);
                map.nodes.len() - 1
            }
        };
        let (start, end) = (
            start.clamp(0, SLOTS as i64 - 1) as usize,
            end.clamp(0, SLOTS as i64 - 1) as usize,
        );
        map.owners[start..=end].fill(i as u16);
    }
    map
}

/// 重定向：MOVED（槽位已经换了节点）或 ASK（槽位正在迁移，这一次发到目标节点）。
#[derive(Debug, PartialEq, Eq)]
enum Redirect {
    Moved(Addr),
    Ask(Addr),
}

fn redirect(code: Option<&str>, detail: Option<&str>, origin_host: &str) -> Option<Redirect> {
    let addr = detail?.split_ascii_whitespace().nth(1)?;
    let addr = parse_addr(addr, origin_host)?;
    match code? {
        "MOVED" => Some(Redirect::Moved(addr)),
        "ASK" => Some(Redirect::Ask(addr)),
        _ => None,
    }
}

fn value_redirect(v: &Value, origin_host: &str) -> Option<Redirect> {
    match v {
        Value::ServerError(e) => redirect(Some(e.code()), e.details(), origin_host),
        _ => None,
    }
}

/// 节点连接：连接时用的节点就是会话本身，其他节点各一条连接。
pub(super) enum Node<'a> {
    Seed(&'a KvSession),
    Other(Arc<KvSession>),
}

impl Deref for Node<'_> {
    type Target = KvSession;

    fn deref(&self) -> &KvSession {
        match self {
            Node::Seed(s) => s,
            Node::Other(s) => s,
        }
    }
}

#[derive(Default, Clone)]
struct Sticky {
    /// 命令行上一条命令所在的节点，不带键的命令发到这里（WATCH 之后的 MULTI、MULTI 之后的 EXEC）。
    last: Option<Addr>,
    /// 在 MULTI 和 EXEC / DISCARD 之间：全部命令发到同一个节点，不跟随重定向。
    multi: bool,
}

pub(super) struct Cluster {
    /// 连接时用的节点（配置里的地址）。
    origin: Addr,
    connect: Connector,
    nodes: tokio::sync::Mutex<HashMap<Addr, Arc<KvSession>>>,
    map: RwLock<SlotMap>,
    refreshing: tokio::sync::Mutex<()>,
    sticky: Mutex<Sticky>,
}

impl Cluster {
    pub(super) async fn new(
        seed: &KvSession,
        origin: Addr,
        connect: Connector,
    ) -> DbResult<Cluster> {
        let map = parse_slots(
            seed.query_here(cmd("CLUSTER").arg("SLOTS")).await?,
            &origin.0,
        );
        Ok(Cluster {
            origin,
            connect,
            nodes: Default::default(),
            map: RwLock::new(map),
            refreshing: Default::default(),
            sticky: Default::default(),
        })
    }

    fn owner(&self, key: Option<&[u8]>) -> Addr {
        key.and_then(|k| self.map.read().unwrap().owner(key_slot(k)).cloned())
            .unwrap_or_else(|| self.origin.clone())
    }

    /// 全部主节点；没有读到槽位表时只有连接的节点。
    pub(super) fn masters(&self) -> Vec<Addr> {
        let m = self.map.read().unwrap().masters();
        if m.is_empty() {
            vec![self.origin.clone()]
        } else {
            m
        }
    }

    pub(super) fn origin_host(&self) -> &str {
        &self.origin.0
    }

    pub(super) async fn node<'a>(&self, seed: &'a KvSession, addr: &Addr) -> DbResult<Node<'a>> {
        if *addr == self.origin {
            return Ok(Node::Seed(seed));
        }
        if let Some(s) = self.nodes.lock().await.get(addr).filter(|s| !s.is_closed()) {
            return Ok(Node::Other(s.clone()));
        }
        let s = Arc::new((self.connect)(addr.0.clone(), addr.1).await?);
        self.nodes.lock().await.insert(addr.clone(), s.clone());
        Ok(Node::Other(s))
    }

    async fn forget(&self, addr: &Addr) {
        self.nodes.lock().await.remove(addr);
    }

    /// 重新读取槽位表：先问连接的节点，不行再问其他已连接的节点。
    async fn refresh(&self, seed: &KvSession) {
        let Ok(_guard) = self.refreshing.try_lock() else {
            // 别的请求正在刷新，等它完成即可。
            drop(self.refreshing.lock().await);
            return;
        };
        let mut asks: Vec<Arc<KvSession>> = self
            .nodes
            .lock()
            .await
            .values()
            .filter(|s| !s.is_closed())
            .cloned()
            .collect();
        let slots = cmd("CLUSTER").arg("SLOTS").clone();
        let mut got = None;
        if !seed.is_closed() {
            got = seed.query_here(&slots).await.ok();
        }
        while got.is_none() {
            let Some(s) = asks.pop() else { break };
            got = s.query_here(&slots).await.ok();
        }
        if let Some(v) = got {
            let map = parse_slots(v, &self.origin.0);
            if !map.nodes.is_empty() {
                *self.map.write().unwrap() = map;
            }
        }
    }

    /// 把一条命令发到负责 key 的节点，follow 时跟随重定向。target 不为空时发到 target，
    /// asking 时先发 ASKING（之前收到了 ASK）。服务器返回的错误留在结果里（`Value::ServerError`）。
    /// 返回结果和最后发到的节点。
    async fn send(
        &self,
        seed: &KvSession,
        c: &Cmd,
        key: Option<&[u8]>,
        target: Option<Addr>,
        asking: bool,
        follow: bool,
    ) -> DbResult<(Value, Addr)> {
        let mut addr = target.unwrap_or_else(|| self.owner(key));
        let mut asking = asking;
        for attempt in 0..=MAX_REDIRECTS {
            let last = attempt == MAX_REDIRECTS;
            let node = match self.node(seed, &addr).await {
                Ok(n) => n,
                Err(e) if !last && key.is_some() => {
                    // 节点可能已经下线（主从切换），刷新后按新的槽位表再发。
                    self.refresh(seed).await;
                    let next = self.owner(key);
                    if next == addr {
                        return Err(e);
                    }
                    addr = next;
                    asking = false;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let r = if asking {
                node.ask_here(c).await
            } else {
                node.one_here(c).await
            };
            let seed_node = matches!(node, Node::Seed(_));
            drop(node);
            match r {
                Ok(v) => match value_redirect(&v, &self.origin.0) {
                    Some(Redirect::Moved(a)) if follow && !last => {
                        self.refresh(seed).await;
                        addr = a;
                        asking = false;
                    }
                    Some(Redirect::Ask(a)) if follow && !last => {
                        addr = a;
                        asking = true;
                    }
                    _ => return Ok((v, addr)),
                },
                Err(e) if e.connection_lost && !seed_node && !last => {
                    self.forget(&addr).await;
                    self.refresh(seed).await;
                    addr = self.owner(key);
                    asking = false;
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    pub(super) async fn query(&self, seed: &KvSession, c: &Cmd) -> DbResult<Value> {
        let args = cmd_args(c);
        let key = route_key(&args);
        Ok(self.send(seed, c, key, None, false, true).await?.0)
    }

    /// 命令行里执行的命令：不带键的命令发到上一条命令所在的节点，事务中全部发到同一个节点。
    pub(super) async fn exec(&self, seed: &KvSession, c: &Cmd) -> DbResult<Value> {
        let args = cmd_args(c);
        let name = args
            .first()
            .map(|n| String::from_utf8_lossy(n).to_ascii_uppercase())
            .unwrap_or_default();
        let st = self.sticky.lock().unwrap().clone();
        let key = route_key(&args);
        let target = if st.multi || key.is_none() {
            st.last.clone()
        } else {
            None
        };
        let r = self.send(seed, c, key, target, false, !st.multi).await;
        let mut st = self.sticky.lock().unwrap();
        match &r {
            Ok((v, at)) => {
                st.last = Some(at.clone());
                match name.as_str() {
                    "MULTI" if !matches!(v, Value::ServerError(_)) => st.multi = true,
                    "EXEC" | "DISCARD" => st.multi = false,
                    _ => {}
                }
            }
            Err(_) => *st = Sticky::default(),
        }
        r.map(|(v, _)| v)
    }

    /// 发送一组命令：按键分到各个节点同时发送，结果按原来的顺序返回。不带键的命令跟第一条带键的命令在一起，
    /// 所以 MULTI ... EXEC 包着同一个键的命令时整组发到一个节点。回复重定向的命令单独重发（事务除外）。
    pub(super) async fn pipeline(&self, seed: &KvSession, p: &Pipeline) -> DbResult<Vec<Value>> {
        let cmds: Vec<&Cmd> = p.cmd_iter().collect();
        let owners: Vec<Option<Addr>> = cmds
            .iter()
            .map(|c| route_key(&cmd_args(c)).map(|k| self.owner(Some(k))))
            .collect();
        let first = owners
            .iter()
            .flatten()
            .next()
            .cloned()
            .unwrap_or_else(|| self.origin.clone());
        let mut groups: Vec<(Addr, Vec<usize>)> = Vec::new();
        for (i, o) in owners.into_iter().enumerate() {
            let a = o.unwrap_or_else(|| first.clone());
            match groups.iter_mut().find(|(g, _)| *g == a) {
                Some((_, idx)) => idx.push(i),
                None => groups.push((a, vec![i])),
            }
        }
        let tx = cmds.iter().any(|c| {
            cmd_args(c)
                .first()
                .is_some_and(|n| n.eq_ignore_ascii_case(b"MULTI"))
        });
        let cmds_ref = &cmds;
        let runs = groups.iter().map(|(addr, idx)| async move {
            let cmds = cmds_ref;
            let mut sub = redis::pipe();
            for &i in idx {
                sub.add_command(cmds[i].clone());
            }
            let node = self.node(seed, addr).await?;
            node.pipeline_here(&sub).await
        });
        let results = try_join_all(runs).await?;
        let mut out = vec![Value::Nil; cmds.len()];
        for ((_, idx), r) in groups.iter().zip(results) {
            for (&i, v) in idx.iter().zip(r) {
                out[i] = v;
            }
        }
        let moved: Vec<usize> = (0..out.len())
            .filter(|&i| value_redirect(&out[i], &self.origin.0).is_some())
            .collect();
        if moved.is_empty() {
            return Ok(out);
        }
        self.refresh(seed).await;
        if tx {
            return Ok(out);
        }
        for i in moved {
            let (target, asking) = match value_redirect(&out[i], &self.origin.0) {
                Some(Redirect::Moved(a)) => (a, false),
                Some(Redirect::Ask(a)) => (a, true),
                None => continue,
            };
            let args = cmd_args(cmds[i]);
            let key = route_key(&args);
            out[i] = self
                .send(seed, cmds[i], key, Some(target), asking, true)
                .await?
                .0;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots() {
        assert_eq!(key_slot(b"123456789"), 12739);
        assert_eq!(key_slot(b"foo"), 12182);
        assert_eq!(
            key_slot(b"{user1000}.following"),
            key_slot(b"{user1000}.followers")
        );
        assert_eq!(key_slot(b"foo{}{bar}"), key_slot(b"foo{}{bar}"));
        assert_ne!(key_slot(b"foo{}{bar}"), key_slot(b"bar"));
        assert_eq!(key_slot(b"foo{{bar}}zap"), key_slot(b"{bar"));
    }

    #[test]
    fn routing() {
        let k = |s: &str| {
            let a: Vec<&[u8]> = s.split(' ').map(|x| x.as_bytes()).collect();
            route_key(&a).map(|k| String::from_utf8_lossy(k).into_owned())
        };
        assert_eq!(k("GET a"), Some("a".into()));
        assert_eq!(k("object encoding a"), Some("a".into()));
        assert_eq!(k("EVAL s 1 a b"), Some("a".into()));
        assert_eq!(k("EVAL s 0"), None);
        assert_eq!(k("XREAD COUNT 1 STREAMS s 0"), Some("s".into()));
        assert_eq!(k("info"), None);
        assert_eq!(k("PING"), None);
    }

    #[test]
    fn addrs() {
        assert_eq!(
            parse_addr("10.0.0.1:7000", "h"),
            Some(("10.0.0.1".into(), 7000))
        );
        assert_eq!(parse_addr(":7001", "h"), Some(("h".into(), 7001)));
        assert_eq!(parse_addr("[::1]:7002", "h"), Some(("::1".into(), 7002)));
        assert_eq!(format_addr(&("::1".into(), 7002)), "[::1]:7002");
        assert_eq!(
            redirect(Some("MOVED"), Some("3999 :6381"), "h"),
            Some(Redirect::Moved(("h".into(), 6381)))
        );
        assert_eq!(
            redirect(Some("ASK"), Some("1 a:1"), "h"),
            Some(Redirect::Ask(("a".into(), 1)))
        );
        assert_eq!(redirect(Some("ERR"), Some("x y"), "h"), None);
    }

    #[test]
    fn slot_map() {
        let node = |h: &str, p: i64| {
            Value::Array(vec![
                Value::BulkString(h.into()),
                Value::Int(p),
                Value::BulkString(b"id".to_vec()),
            ])
        };
        let v = Value::Array(vec![
            Value::Array(vec![
                Value::Int(0),
                Value::Int(5460),
                node("a", 7000),
                node("b", 7003),
            ]),
            Value::Array(vec![Value::Int(5461), Value::Int(16383), node("", 7001)]),
        ]);
        let m = parse_slots(v, "seed");
        assert_eq!(m.owner(0), Some(&("a".into(), 7000)));
        assert_eq!(m.owner(16383), Some(&("seed".into(), 7001)));
        assert_eq!(m.masters().len(), 2);
    }
}
