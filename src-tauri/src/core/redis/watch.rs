//! 发布订阅和 MONITOR：各用一条独占的连接持续接收服务器推送的消息。

use std::sync::Arc;

use futures_util::StreamExt;
use redis::aio::{PubSub, PubSubSink, PubSubStream};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::{Blob, Bytes, MEMBER_PREVIEW, Stream, cmd, conn_info, convert, open_stream};
use crate::core::db::{ConnectOptions, DbError, DbResult};
use crate::core::forward::Forwarder;

/// MONITOR 一行里命令部分最多保留的字符数。
const MONITOR_TEXT: usize = 2000;
/// MONITOR 一行最多读取的字节数，超过时丢弃这一行（写入很大的值时）。
const MONITOR_LINE: usize = 1024 * 1024;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 订阅收到的一条消息。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PubMessage {
    /// 收到的时间（Unix 毫秒）。
    pub at: i64,
    pub channel: Bytes,
    /// 按模式订阅收到时是匹配的模式。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<Bytes>,
    pub payload: Blob,
}

/// 订阅连接：stream 接收消息，sink 可以在接收的同时增减订阅。
pub struct Subscriber {
    sink: PubSubSink,
    stream: PubSubStream,
    _forward: Option<Arc<Forwarder>>,
}

impl Subscriber {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let stream = open_stream(o).await?;
        let (sink, stream) = PubSub::new(&conn_info(o, 0), stream)
            .await
            .map_err(convert)?
            .split();
        Ok(Subscriber {
            sink,
            stream,
            _forward: o.forward.clone(),
        })
    }

    pub fn sink(&self) -> SubSink {
        SubSink(self.sink.clone())
    }

    /// 下一条消息，连接断开时为 None。
    pub async fn next(&mut self) -> Option<PubMessage> {
        let m = self.stream.next().await?;
        Some(PubMessage {
            at: now_ms(),
            channel: Bytes(m.get_channel::<Vec<u8>>().unwrap_or_default()),
            pattern: m.get_pattern::<Option<Vec<u8>>>().ok().flatten().map(Bytes),
            payload: Blob::new(m.get_payload_bytes().to_vec(), MEMBER_PREVIEW),
        })
    }
}

#[derive(Clone)]
pub struct SubSink(PubSubSink);

impl SubSink {
    /// 订阅频道和模式（`SUBSCRIBE` / `PSUBSCRIBE`）。
    pub async fn subscribe(&mut self, channels: &[Bytes], patterns: &[Bytes]) -> DbResult<()> {
        let list = |v: &[Bytes]| v.iter().map(|b| b.0.clone()).collect::<Vec<_>>();
        if !channels.is_empty() {
            self.0.subscribe(list(channels)).await.map_err(convert)?;
        }
        if !patterns.is_empty() {
            self.0.psubscribe(list(patterns)).await.map_err(convert)?;
        }
        Ok(())
    }

    pub async fn unsubscribe(&mut self, channels: &[Bytes], patterns: &[Bytes]) -> DbResult<()> {
        let list = |v: &[Bytes]| v.iter().map(|b| b.0.clone()).collect::<Vec<_>>();
        if !channels.is_empty() {
            self.0.unsubscribe(list(channels)).await.map_err(convert)?;
        }
        if !patterns.is_empty() {
            self.0.punsubscribe(list(patterns)).await.map_err(convert)?;
        }
        Ok(())
    }
}

/// MONITOR 的一行：`1339518083.107412 [0 127.0.0.1:60866] "keys" "*"`。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorLine {
    /// 服务器执行的时间（Unix 毫秒）。
    pub at: i64,
    pub db: String,
    /// 客户端地址，Lua 脚本里执行的是 `lua`。
    pub client: String,
    /// 命令名（大写）。
    pub name: String,
    /// 命令和参数，按服务器的写法加引号；太长时截断。
    pub command: String,
}

/// 解析 MONITOR 的一行（不含开头的 `+`）。
pub fn parse_monitor(line: &str) -> Option<MonitorLine> {
    let (ts, rest) = line.split_once(' ')?;
    let secs: f64 = ts.parse().ok()?;
    let rest = rest.strip_prefix('[')?;
    let (who, command) = rest.split_once("] ")?;
    let (db, client) = who.split_once(' ').unwrap_or((who, ""));
    let name = command
        .strip_prefix('"')
        .and_then(|s| s.split('"').next())
        .unwrap_or_else(|| command.split(' ').next().unwrap_or(""))
        .to_ascii_uppercase();
    let command = match command.char_indices().nth(MONITOR_TEXT) {
        Some((i, _)) => format!("{}…", &command[..i]),
        None => command.to_string(),
    };
    Some(MonitorLine {
        at: (secs * 1000.0) as i64,
        db: db.to_string(),
        client: client.to_string(),
        name,
        command,
    })
}

/// MONITOR 连接。回复都是单行的状态字符串，按行读取，不经过驱动的解析。
pub struct Monitor {
    reader: BufReader<Box<dyn Stream>>,
    buf: Vec<u8>,
    _forward: Option<Arc<Forwarder>>,
}

impl Monitor {
    pub async fn connect(o: &ConnectOptions) -> DbResult<Self> {
        let mut m = Monitor {
            reader: BufReader::new(open_stream(o).await?),
            buf: Vec::new(),
            _forward: o.forward.clone(),
        };
        if !o.password.is_empty() {
            let mut c = cmd("AUTH");
            if !o.user.is_empty() {
                c.arg(&o.user);
            }
            c.arg(&o.password);
            m.call(&c).await?;
        }
        m.call(&cmd("MONITOR")).await?;
        Ok(m)
    }

    async fn call(&mut self, c: &redis::Cmd) -> DbResult<()> {
        let w = self.reader.get_mut();
        w.write_all(&c.get_packed_command())
            .await
            .map_err(|e| DbError::lost(e.to_string()))?;
        w.flush().await.map_err(|e| DbError::lost(e.to_string()))?;
        match self.line().await? {
            Some(l) if l.starts_with('+') => Ok(()),
            Some(l) => Err(DbError::new(l.trim_start_matches('-').to_string())),
            None => Err(DbError::lost("connection closed")),
        }
    }

    /// 读一行，去掉行尾的 `\r\n`。连接关闭时为 None；太长的行返回空字符串。
    /// 读到一半被取消（tokio::select!）时已读的部分留在 buf 里，下次接着读。
    async fn line(&mut self) -> DbResult<Option<String>> {
        loop {
            let chunk = self
                .reader
                .fill_buf()
                .await
                .map_err(|e| DbError::lost(e.to_string()))?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let (used, done) = match chunk.iter().position(|&b| b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            if self.buf.len() <= MONITOR_LINE {
                self.buf.extend_from_slice(&chunk[..used]);
            }
            self.reader.consume(used);
            if done {
                break;
            }
        }
        let mut line = std::mem::take(&mut self.buf);
        if line.len() > MONITOR_LINE {
            return Ok(Some(String::new()));
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        Ok(Some(String::from_utf8_lossy(&line).into_owned()))
    }

    /// 下一条命令，连接断开时为 None。
    pub async fn next(&mut self) -> DbResult<Option<MonitorLine>> {
        loop {
            let Some(l) = self.line().await? else {
                return Ok(None);
            };
            if let Some(e) = l.strip_prefix('-') {
                return Err(DbError::new(e.to_string()));
            }
            if let Some(m) = l.strip_prefix('+').and_then(parse_monitor) {
                return Ok(Some(m));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_line() {
        let m = parse_monitor(r#"1339518083.107412 [0 127.0.0.1:60866] "keys" "*""#).unwrap();
        assert_eq!(m.at, 1339518083107);
        assert_eq!(
            (m.db.as_str(), m.client.as_str(), m.name.as_str()),
            ("0", "127.0.0.1:60866", "KEYS")
        );
        assert_eq!(m.command, r#""keys" "*""#);
        let m = parse_monitor(r#"1339518099.363778 [0 lua] "set" "foo" "bar""#).unwrap();
        assert_eq!((m.client.as_str(), m.name.as_str()), ("lua", "SET"));
        assert!(parse_monitor("OK").is_none());
    }
}
