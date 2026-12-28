//! 用 Microsoft Entra ID 登录 SQL Server：取得访问令牌，快过期时自动更新。
//!
//! 浏览器登录用授权码加 PKCE，回调地址是本机的临时端口；服务主体用客户端密码。
//! 令牌只留在内存里，退出程序后要重新登录；令牌和密码都不写日志。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::info;

use crate::core::db::mssql::{MssqlAuth, MssqlOptions, TokenSource};
use crate::core::db::{DbError, DbResult};

/// 没有填写应用 ID 时用的公共客户端：微软的 SQL Server 驱动登记的应用，允许回调到 localhost。
const DEFAULT_CLIENT: &str = "2fd908ad-0664-4344-b9be-cd3e8b574c38";

/// 等待用户在浏览器里登录的时间。
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// 离过期还有这么久时就更新。
const MARGIN: Duration = Duration::from_secs(300);

/// 登录服务和数据库服务的地址，各个云不同。
fn cloud(host: &str) -> (&'static str, &'static str) {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.ends_with(".chinacloudapi.cn") {
        (
            "https://login.partner.microsoftonline.cn",
            "https://database.chinacloudapi.cn",
        )
    } else if h.ends_with(".usgovcloudapi.net") {
        (
            "https://login.microsoftonline.us",
            "https://database.usgovcloudapi.net",
        )
    } else {
        (
            "https://login.microsoftonline.com",
            "https://database.windows.net",
        )
    }
}

/// 一个登录账户取得的令牌。
#[derive(Default)]
struct Tokens {
    access: String,
    expires: Option<Instant>,
    refresh: String,
}

type Slot = Arc<tokio::sync::Mutex<Tokens>>;

/// 按登录方式和账户缓存令牌，同一个账户的几个连接共用。
#[derive(Default)]
pub struct EntraService {
    slots: Mutex<HashMap<String, Slot>>,
}

impl EntraService {
    /// 这个连接的令牌来源，不用 Entra ID 登录时返回 None。
    pub fn source(
        self: &Arc<Self>,
        host: &str,
        o: &MssqlOptions,
        user: &str,
        password: &str,
    ) -> Option<Arc<dyn TokenSource>> {
        if !o.auth.entra() {
            return None;
        }
        let (authority, resource) = cloud(host);
        let interactive = o.auth == MssqlAuth::EntraInteractive;
        let tenant = match o.tenant.as_str() {
            "" => "organizations",
            t => t,
        };
        let client = match (interactive, o.client_id.as_str()) {
            (false, _) => user,
            (true, "") => DEFAULT_CLIENT,
            (true, id) => id,
        };
        let secret = if interactive { "" } else { password };
        // 密码不同时不能共用，键里只放它的摘要。
        let digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
        let key = [
            authority,
            tenant,
            client,
            user,
            &URL_SAFE_NO_PAD.encode(digest.as_ref()),
        ]
        .join("\n");
        let slot = self.slots.lock().unwrap().entry(key).or_default().clone();
        Some(Arc::new(Source {
            slot,
            endpoint: format!("{authority}/{tenant}/oauth2/v2.0"),
            scope: format!("{resource}/.default"),
            client: client.to_string(),
            secret: secret.to_string(),
            user: user.to_string(),
            interactive,
        }))
    }
}

struct Source {
    slot: Slot,
    endpoint: String,
    scope: String,
    client: String,
    secret: String,
    /// 浏览器登录时预先填好的账户，可以为空。
    user: String,
    interactive: bool,
}

#[derive(Deserialize)]
struct TokenReply {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

fn failed(detail: impl std::fmt::Display) -> DbError {
    DbError::new(detail.to_string()).because(msg!("err.mssql.entra", "Microsoft Entra ID 登录失败"))
}

#[async_trait]
impl TokenSource for Source {
    async fn token(&self) -> DbResult<String> {
        // 一直占着锁：同时建立几个会话时只登录一次。
        let mut t = self.slot.lock().await;
        if t.expires.is_some_and(|e| e > Instant::now()) {
            return Ok(t.access.clone());
        }
        if !self.interactive {
            let form = [
                ("grant_type", "client_credentials"),
                ("client_id", self.client.as_str()),
                ("client_secret", self.secret.as_str()),
                ("scope", self.scope.as_str()),
            ];
            self.request(&form, &mut t).await?;
            return Ok(t.access.clone());
        }
        if !t.refresh.is_empty() {
            let refresh = t.refresh.clone();
            let scope = self.login_scope();
            let form = [
                ("grant_type", "refresh_token"),
                ("client_id", self.client.as_str()),
                ("refresh_token", refresh.as_str()),
                ("scope", scope.as_str()),
            ];
            // 更新不了（登录被撤销、要重新验证）时再登录一次。
            if self.request(&form, &mut t).await.is_ok() {
                return Ok(t.access.clone());
            }
            t.refresh.clear();
        }
        self.login(&mut t).await?;
        info!("已用 Microsoft Entra ID 登录");
        Ok(t.access.clone())
    }
}

impl Source {
    fn login_scope(&self) -> String {
        format!("{} offline_access openid profile", self.scope)
    }

    async fn request(&self, form: &[(&str, &str)], t: &mut Tokens) -> DbResult<()> {
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(failed)?;
        let reply = client
            .post(format!("{}/token", self.endpoint))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(failed)?;
        let r: TokenReply = reply.json().await.map_err(failed)?;
        if r.access_token.is_empty() {
            return Err(failed(if r.error_description.is_empty() {
                r.error
            } else {
                r.error_description
            }));
        }
        let life = Duration::from_secs(r.expires_in);
        t.access = r.access_token;
        t.expires = Some(Instant::now() + life.saturating_sub(MARGIN));
        if !r.refresh_token.is_empty() {
            t.refresh = r.refresh_token;
        }
        Ok(())
    }

    /// 打开浏览器登录，等它带着授权码回到本机的端口。
    async fn login(&self, t: &mut Tokens) -> DbResult<()> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let redirect = format!("http://localhost:{port}");
        let (verifier, state) = (random()?, random()?);
        let challenge = URL_SAFE_NO_PAD
            .encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
        let scope = self.login_scope();
        let mut query = vec![
            ("client_id", self.client.as_str()),
            ("response_type", "code"),
            ("redirect_uri", redirect.as_str()),
            ("response_mode", "query"),
            ("scope", scope.as_str()),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        if self.user.is_empty() {
            query.push(("prompt", "select_account"));
        } else {
            query.push(("login_hint", self.user.as_str()));
        }
        let query: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect();
        let url = format!("{}/authorize?{}", self.endpoint, query.join("&"));
        tauri_plugin_opener::open_url(url, None::<&str>).map_err(failed)?;

        let code = tokio::time::timeout(LOGIN_TIMEOUT, wait_code(&listener, &state))
            .await
            .map_err(|_| {
                DbError::new("timed out").because(msg!(
                    "err.mssql.entraTimeout",
                    "没有在浏览器里完成 Microsoft Entra ID 登录"
                ))
            })??;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", self.client.as_str()),
            ("code", code.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier.as_str()),
            ("scope", scope.as_str()),
        ];
        self.request(&form, t).await
    }
}

/// 32 字节的随机数，写成 43 个可以放进网址的字符。
fn random() -> DbResult<String> {
    let mut b = [0u8; 32];
    SystemRandom::new().fill(&mut b).map_err(failed)?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |n: usize| b.get(n).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b'+', _, _) => {
                out.push(b' ');
                i += 1;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 请求行里的查询参数，如 `GET /?code=a&state=b HTTP/1.1`。
fn params(request: &str) -> HashMap<String, String> {
    request
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|p| p.split_once('?'))
        .map(|(_, q)| {
            q.split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (decode(k), decode(v)))
                .collect()
        })
        .unwrap_or_default()
}

/// 等到带授权码的回调。state 对不上的请求不是这次登录的，忽略。
async fn wait_code(listener: &TcpListener, state: &str) -> DbResult<String> {
    loop {
        let (mut sock, _) = listener.accept().await.map_err(failed)?;
        let read = tokio::time::timeout(Duration::from_secs(5), read_head(&mut sock)).await;
        let Ok(Ok(head)) = read else {
            continue;
        };
        let p = params(&head);
        let ours = p.get("state").is_some_and(|s| s == state);
        let code = p.get("code").filter(|_| ours);
        let error = p.get("error").filter(|_| ours);
        reply(&mut sock, code.is_some(), code.is_some() || error.is_some()).await;
        if let Some(c) = code {
            return Ok(c.clone());
        }
        if let Some(e) = error {
            return Err(failed(p.get("error_description").unwrap_or(e)));
        }
    }
}

async fn read_head(sock: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut part = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 64 * 1024 {
        let n = sock.read(&mut part).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&part[..n]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// 浏览器里显示的结果。这个页面不在程序窗口里，按浏览器的语言选文字。
async fn reply(sock: &mut TcpStream, ok: bool, known: bool) {
    let (status, body) = if known {
        let texts = if ok {
            [
                "登录完成，可以关闭这个页面，回到 Rain Data。",
                "登入完成，可以關閉這個頁面，回到 Rain Data。",
                "Signed in. You can close this page and return to Rain Data.",
            ]
        } else {
            [
                "登录没有完成，请回到 Rain Data 查看原因。",
                "登入沒有完成，請回到 Rain Data 查看原因。",
                "Sign-in was not completed. Return to Rain Data for details.",
            ]
        };
        let body = format!(
            "<!doctype html><meta charset=\"utf-8\"><title>Rain Data</title>\
             <p style=\"font:16px system-ui;margin:3em\" id=\"t\">{en}</p><script>\
             const l=navigator.language.toLowerCase();\
             if(l.startsWith('zh'))document.getElementById('t').textContent=\
             /tw|hk|mo|hant/.test(l)?'{tw}':'{cn}';history.replaceState(null,'','/')</script>",
            cn = texts[0],
            tw = texts[1],
            en = texts[2],
        );
        ("200 OK", body)
    } else {
        ("404 Not Found", String::new())
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // 页面显示不出来不影响登录。
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(body.as_bytes()).await;
    let _ = sock.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_params() {
        let p = params("GET /?code=a%2Bb%3D&state=x+y HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(p["code"], "a+b=");
        assert_eq!(p["state"], "x y");
        assert!(params("GET /favicon.ico HTTP/1.1").is_empty());
        assert_eq!(encode("a b/ü~"), "a%20b%2F%C3%BC~");
        assert_eq!(decode("%zz%4"), "%zz%4");
    }

    #[test]
    fn clouds() {
        assert_eq!(
            cloud("a.database.windows.net").1,
            "https://database.windows.net"
        );
        assert_eq!(
            cloud("a.database.chinacloudapi.cn.").0,
            "https://login.partner.microsoftonline.cn"
        );
    }

    #[tokio::test]
    async fn callback() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let get = move |path: &'static str| async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        let client = tokio::spawn(async move {
            // state 不对的不算。
            let a = get("/?code=bad&state=other").await;
            let b = get("/?code=good&state=s").await;
            (a, b)
        });
        assert_eq!(wait_code(&listener, "s").await.unwrap(), "good");
        let (a, b) = client.await.unwrap();
        assert!(a.starts_with("HTTP/1.1 404"));
        assert!(b.starts_with("HTTP/1.1 200"));
    }
}
