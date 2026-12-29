//! 建立 TCP 连接。

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::net::TcpStream;

/// 一个地址这么久没有连上时，同时试下一个。
const STAGGER: Duration = Duration::from_millis(250);
const SESSION_STAGGER: Duration = Duration::from_secs(2);

/// 连接 host:port。主机名有几个地址时不等前一个失败就试下一个，用最先连上的：
/// `localhost` 常先解析成 `::1`，服务器只监听 `127.0.0.1` 时，前者可能很久都没有响应。
pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    connect_any(tokio::net::lookup_host((host, port)).await?.collect()).await
}

async fn connect_any(addrs: Vec<SocketAddr>) -> io::Result<TcpStream> {
    race(addrs, STAGGER, TcpStream::connect, |_| false)
        .await
        .unwrap_or_else(|| {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no address found for the host",
            ))
        })
}

/// 主机名对应几个地址时返回它们和换下一个地址前等待的时间，由自己建立连接的驱动交给 [`race`]。
/// 只有一个地址或解析不出来时返回 None，照常让驱动去连接。
pub async fn choices(host: &str, port: u16) -> Option<(Vec<SocketAddr>, Duration)> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await.ok()?.collect();
    // 这时一次尝试还包括加密和登录，远程的服务器多等一会儿，免得多开连接。
    let wait = if addrs.iter().all(|a| a.ip().is_loopback()) {
        STAGGER
    } else {
        SESSION_STAGGER
    };
    (addrs.len() > 1).then_some((addrs, wait))
}

/// 依次尝试各个地址：前一个失败，或者过了 wait 还没有结果时，开始下一个，返回最先成功的。
/// fatal 表示已经连上了服务器、换地址也没有用的错误，直接返回。没有地址时返回 None。
pub async fn race<T, E, F>(
    addrs: Vec<SocketAddr>,
    wait: Duration,
    attempt: impl Fn(SocketAddr) -> F,
    fatal: impl Fn(&E) -> bool,
) -> Option<Result<T, E>>
where
    F: Future<Output = Result<T, E>>,
{
    let mut rest = addrs.into_iter();
    let mut tries = FuturesUnordered::new();
    let mut error = None;
    loop {
        let more = match rest.next() {
            Some(a) => {
                tries.push(attempt(a));
                true
            }
            None => false,
        };
        tokio::select! {
            r = tries.next() => match r {
                Some(Err(e)) if !fatal(&e) => {
                    // 保留第一个错误，它对应系统优先选择的地址。
                    error.get_or_insert(e);
                }
                Some(r) => return Some(r),
                None => return error.map(Err),
            },
            _ = tokio::time::sleep(wait), if more => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn skips_dead_addresses() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = l.local_addr().unwrap();
        // 保留给文档的地址，不会有响应。
        let dead: SocketAddr = "192.0.2.1:9".parse().unwrap();
        let s = tokio::time::timeout(Duration::from_secs(5), connect_any(vec![dead, good]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.peer_addr().unwrap(), good);
    }

    #[tokio::test]
    async fn stops_at_fatal_errors() {
        let addr = |n: u16| SocketAddr::from(([127, 0, 0, 1], n));
        let run = |fatal: u16| {
            race(
                vec![addr(1), addr(2), addr(3)],
                Duration::from_secs(5),
                async |a: SocketAddr| match a.port() {
                    3 => Ok(3),
                    n => Err(n),
                },
                move |e| *e == fatal,
            )
        };
        assert_eq!(run(0).await, Some(Ok(3)));
        assert_eq!(run(2).await, Some(Err(2)));
    }

    #[tokio::test]
    async fn reports_errors() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = l.local_addr().unwrap();
        drop(l);
        assert!(connect_any(vec![closed]).await.is_err());
        let e = connect_any(Vec::new()).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }
}
