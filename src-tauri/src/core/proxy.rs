//! 经 HTTP 或 SOCKS5 代理建立 TCP 连接。

use std::net::IpAddr;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::i18n::Msg;
use crate::util::join_host_port;

/// HTTP 代理响应头的长度上限。
const MAX_HEADER: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    None,
    /// HTTP CONNECT。
    Http,
    Socks5,
}

/// 代理设置。密码不写入 connections.json，由 secrets 保存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyConfig {
    #[serde(default)]
    pub kind: ProxyKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl ProxyConfig {
    pub fn enabled(&self) -> bool {
        self.kind != ProxyKind::None
    }

    pub fn is_off(&self) -> bool {
        *self == ProxyConfig::default()
    }

    pub fn addr(&self) -> String {
        join_host_port(&self.host, self.port)
    }

    /// 给 reqwest 用的代理地址：socks5h://（由代理解析域名）或 http://，用户名密码做百分号编码。没有启用时返回 None。
    pub fn url(&self) -> Option<String> {
        let scheme = match self.kind {
            ProxyKind::None => return None,
            ProxyKind::Http => "http",
            ProxyKind::Socks5 => "socks5h",
        };
        let auth = if self.user.is_empty() {
            String::new()
        } else {
            format!(
                "{}:{}@",
                encode_userinfo(&self.user),
                encode_userinfo(&self.password)
            )
        };
        Some(format!("{scheme}://{auth}{}", self.addr()))
    }
}

/// 百分号编码 URL 里的用户名或密码，只保留 RFC 3986 的非保留字符。
fn encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 连接 host:port；proxy 不为空时经代理连接。整个过程（含代理握手）不超过 timeout。
pub async fn dial(
    proxy: Option<&ProxyConfig>,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, Msg> {
    let target = join_host_port(host, port);
    let Some(p) = proxy.filter(|p| p.enabled()) else {
        return match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                Ok(s)
            }
            Ok(Err(e)) => {
                Err(msg!("err.net.connectFailed", "连接 {target} 失败", target).with_cause(e))
            }
            Err(_) => Err(msg!("err.net.timeout", "连接 {target} 超时", target)),
        };
    };
    let addr = p.addr();
    let work = async {
        let mut s = TcpStream::connect((p.host.as_str(), p.port))
            .await
            .map_err(|e| {
                msg!("err.proxy.connectFailed", "连接代理 {addr} 失败", addr).with_cause(e)
            })?;
        let _ = s.set_nodelay(true);
        match p.kind {
            ProxyKind::Http => http_connect(&mut s, p, &target).await?,
            _ => socks5_connect(&mut s, p, host, port, &target).await?,
        }
        Ok(s)
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(r) => r,
        Err(_) => Err(msg!(
            "err.proxy.timeout",
            "经代理 {addr} 连接 {target} 超时",
            addr,
            target
        )),
    }
}

fn io_failed(e: std::io::Error) -> Msg {
    msg!("err.proxy.io", "与代理通信失败").with_cause(e)
}

fn bad_reply() -> Msg {
    msg!("err.proxy.badReply", "代理的响应无效")
}

fn rejected(target: &str, reason: impl std::fmt::Display) -> Msg {
    msg!("err.proxy.rejected", "代理拒绝连接 {target}", target).with_cause(reason)
}

async fn http_connect(s: &mut TcpStream, p: &ProxyConfig, target: &str) -> Result<(), Msg> {
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if !p.user.is_empty() {
        let token =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", p.user, p.password));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.map_err(io_failed)?;

    // 逐字节读到空行为止，不多读隧道里的数据。
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEADER {
            return Err(bad_reply());
        }
        let b = s.read_u8().await.map_err(io_failed)?;
        head.push(b);
    }
    let head = String::from_utf8_lossy(&head);
    let status = head.lines().next().unwrap_or_default();
    let mut parts = status.splitn(3, ' ');
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else {
        return Err(bad_reply());
    };
    if !version.starts_with("HTTP/") {
        return Err(bad_reply());
    }
    match code {
        c if c.starts_with('2') => Ok(()),
        "407" => Err(msg!(
            "err.proxy.authFailed",
            "代理认证失败（用户名或密码错误）"
        )),
        _ => Err(rejected(target, status.trim())),
    }
}

async fn socks5_connect(
    s: &mut TcpStream,
    p: &ProxyConfig,
    host: &str,
    port: u16,
    target: &str,
) -> Result<(), Msg> {
    let with_auth = !p.user.is_empty();
    let greet: &[u8] = if with_auth { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    s.write_all(greet).await.map_err(io_failed)?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply).await.map_err(io_failed)?;
    if reply[0] != 5 {
        return Err(bad_reply());
    }
    match reply[1] {
        0 => {}
        2 if with_auth => {
            let (user, pass) = (p.user.as_bytes(), p.password.as_bytes());
            if user.len() > 255 || pass.len() > 255 {
                return Err(msg!(
                    "err.proxy.authTooLong",
                    "SOCKS5 用户名和密码不能超过 255 字节"
                ));
            }
            let mut req = vec![1, user.len() as u8];
            req.extend_from_slice(user);
            req.push(pass.len() as u8);
            req.extend_from_slice(pass);
            s.write_all(&req).await.map_err(io_failed)?;
            s.read_exact(&mut reply).await.map_err(io_failed)?;
            if reply[1] != 0 {
                return Err(msg!(
                    "err.proxy.authFailed",
                    "代理认证失败（用户名或密码错误）"
                ));
            }
        }
        _ => {
            return Err(msg!(
                "err.proxy.authRequired",
                "代理要求的认证方式不受支持，请检查用户名和密码"
            ));
        }
    }

    let host = host.trim_start_matches('[').trim_end_matches(']');
    let mut req = vec![5, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            req.push(1);
            req.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            req.push(4);
            req.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            if host.len() > 255 {
                return Err(rejected(target, "host name too long"));
            }
            req.push(3);
            req.push(host.len() as u8);
            req.extend_from_slice(host.as_bytes());
        }
    }
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.map_err(io_failed)?;

    let mut head = [0u8; 4];
    s.read_exact(&mut head).await.map_err(io_failed)?;
    if head[0] != 5 {
        return Err(bad_reply());
    }
    if head[1] != 0 {
        return Err(rejected(target, socks_reason(head[1])));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => s.read_u8().await.map_err(io_failed)? as usize,
        _ => return Err(bad_reply()),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest).await.map_err(io_failed)?;
    Ok(())
}

fn socks_reason(code: u8) -> &'static str {
    match code {
        1 => "general failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    const T: Duration = Duration::from_secs(5);

    fn proxy(kind: ProxyKind, port: u16, user: &str) -> ProxyConfig {
        ProxyConfig {
            kind,
            host: "127.0.0.1".into(),
            port,
            user: user.into(),
            password: "pw".into(),
        }
    }

    #[tokio::test]
    async fn http_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for answer in [
                "HTTP/1.1 200 Connection established\r\n\r\n",
                "HTTP/1.1 407 Auth\r\n\r\n",
            ] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 1024];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(req.starts_with("CONNECT db.local:3306 HTTP/1.1\r\n"));
                assert!(req.contains("Proxy-Authorization: Basic dTpwdw==\r\n"));
                s.write_all(answer.as_bytes()).await.unwrap();
                s.write_all(b"tunnel").await.unwrap();
            }
        });
        let p = proxy(ProxyKind::Http, port, "u");
        let mut s = dial(Some(&p), "db.local", 3306, T).await.unwrap();
        let mut data = [0u8; 6];
        s.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"tunnel");
        let e = dial(Some(&p), "db.local", 3306, T).await.unwrap_err();
        assert_eq!(e.i18n, "err.proxy.authFailed");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut greet = [0u8; 4];
            s.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [5, 2, 0, 2]);
            s.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0u8; 6];
            s.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth, &[1, 1, b'u', 2, b'p', b'w']);
            s.write_all(&[1, 0]).await.unwrap();
            let mut req = [0u8; 4 + 1 + 8 + 2];
            s.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[..5], &[5, 1, 0, 3, 8]);
            assert_eq!(&req[5..13], b"db.local");
            assert_eq!(u16::from_be_bytes([req[13], req[14]]), 5432);
            s.write_all(&[5, 0, 0, 1, 10, 0, 0, 1, 0x15, 0x38])
                .await
                .unwrap();
            s.write_all(b"ok").await.unwrap();

            let (mut s, _) = l.accept().await.unwrap();
            let mut greet = [0u8; 3];
            s.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [5, 1, 0]);
            s.write_all(&[5, 0]).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[3..8], &[1, 10, 1, 2, 3]);
            s.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        });
        let mut s = dial(
            Some(&proxy(ProxyKind::Socks5, port, "u")),
            "db.local",
            5432,
            T,
        )
        .await
        .unwrap();
        let mut data = [0u8; 2];
        s.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"ok");
        let e = dial(Some(&proxy(ProxyKind::Socks5, port, "")), "10.1.2.3", 1, T)
            .await
            .unwrap_err();
        assert_eq!(e.i18n, "err.proxy.rejected");
        assert!(e.text().contains("connection refused"));
        server.await.unwrap();
    }

    #[test]
    fn url_encodes_credentials() {
        assert_eq!(
            proxy(ProxyKind::Socks5, 1080, "").url().as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        let mut p = proxy(ProxyKind::Http, 1080, "a@b");
        p.password = "p:w/%".into();
        p.host = "::1".into();
        assert_eq!(
            p.url().as_deref(),
            Some("http://a%40b:p%3Aw%2F%25@[::1]:1080")
        );
        assert_eq!(proxy(ProxyKind::None, 1080, "").url(), None);
    }
}
