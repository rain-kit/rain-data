//! ClickHouse 的 HTTP 接口：拼请求、认证、TLS，读取响应并识别中途的错误。
//!
//! 结果返回一部分之后出错时，状态码仍然是 200。新版本在响应末尾写上 `__exception__` 和响应头里给出的标记，
//! 并且不正常结束分块传输；旧版本只在末尾写错误原文，由 [`super::tsv`] 识别。

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use base64::Engine;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::Value;

use crate::core::db::postgres::tls_connector;
use crate::core::db::{ConnectOptions, DbError, DbResult, SslMode};
use crate::core::forward::Forwarder;

/// 结果的格式：第一行列名，第二行类型，值是转义过的原文。
pub const FORMAT: &str = "TabSeparatedWithNamesAndTypes";

/// 出错的响应最多读这么多字节。
const MAX_ERROR: usize = 64 << 10;

/// 读取和写入的行数、字节数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub read_rows: u64,
    pub read_bytes: u64,
    /// 预计要读取的行数，不知道时为 0。
    pub total_rows: u64,
    pub written_rows: u64,
    pub result_rows: u64,
}

impl Stats {
    /// 响应头 X-ClickHouse-Summary，数字都写成字符串。
    fn parse(s: &str) -> Stats {
        let v: Value = serde_json::from_str(s).unwrap_or_default();
        let n = |k: &str| match &v[k] {
            Value::String(s) => s.parse().unwrap_or(0),
            v => v.as_u64().unwrap_or(0),
        };
        Stats {
            read_rows: n("read_rows"),
            read_bytes: n("read_bytes"),
            total_rows: n("total_rows_to_read"),
            written_rows: n("written_rows"),
            result_rows: n("result_rows"),
        }
    }
}

#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
    base: Url,
    auth: Option<HeaderValue>,
    /// 每个请求都带上的设置。
    settings: Vec<(String, String)>,
    /// 转发端口在会话存在期间保持。
    _forward: Option<Arc<Forwarder>>,
}

impl Http {
    /// 是否用 HTTPS 由 opts.ssl 决定。经转发端口连接时地址里仍然写真实的主机名，证书按它校验。
    pub fn new(o: &ConnectOptions) -> DbResult<Self> {
        let https = o.ssl.mode != SslMode::Disable;
        let mut b = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(o.connect_timeout)
            .user_agent(concat!("rain-data/", env!("CARGO_PKG_VERSION")));
        if https {
            b = b.use_preconfigured_tls(tls_connector(&o.ssl)?);
        }
        let mut host = o.host.clone();
        if !o.tls_host.is_empty() && o.tls_host.parse::<IpAddr>().is_err() {
            host = o.tls_host.clone();
            b = b.resolve(&host, SocketAddr::from(([127, 0, 0, 1], o.port)));
        }
        if host.contains(':') && !host.starts_with('[') {
            host = format!("[{host}]");
        }
        let scheme = if https { "https" } else { "http" };
        let path = o.path.trim_matches('/');
        let slash = if path.is_empty() { "" } else { "/" };
        let base = format!("{scheme}://{host}:{}/{path}{slash}", o.port);
        let auth = (!o.user.is_empty() || !o.password.is_empty())
            .then(|| {
                // 只填了密码时按 default 用户登录。
                let user = if o.user.is_empty() {
                    "default"
                } else {
                    o.user.as_str()
                };
                let pair = format!("{user}:{}", o.password);
                let b64 = base64::engine::general_purpose::STANDARD.encode(pair);
                HeaderValue::from_str(&format!("Basic {b64}")).map(|mut h| {
                    h.set_sensitive(true);
                    h
                })
            })
            .transpose()
            .map_err(|e| DbError::new(e.to_string()))?;
        Ok(Http {
            client: b.build().map_err(|e| DbError::new(e.to_string()))?,
            base: Url::parse(&base).map_err(|e| DbError::new(e.to_string()))?,
            auth,
            settings: Vec::new(),
            _forward: o.forward.clone(),
        })
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.settings.push((name.into(), value.into()));
    }

    /// 发送一条语句，返回时已经收到响应头。状态码不是 2xx 时返回服务器给出的错误。
    pub async fn send(&self, sql: &str, params: &[(&str, &str)]) -> DbResult<Reply> {
        self.request(FORMAT, params, sql.to_string().into()).await
    }

    /// format 是语句里没有写 FORMAT 时结果的格式。
    pub async fn request(
        &self,
        format: &str,
        params: &[(&str, &str)],
        body: reqwest::Body,
    ) -> DbResult<Reply> {
        let mut url = self.base.clone();
        url.query_pairs_mut()
            .append_pair("default_format", format)
            .extend_pairs(&self.settings)
            .extend_pairs(params);
        let mut req = self.client.post(url).body(body);
        if let Some(a) = &self.auth {
            req = req.header(AUTHORIZATION, a.clone());
        }
        let mut resp = req.send().await.map_err(net_error)?;
        let header = |k: &str| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let status = resp.status();
        let code = header("x-clickhouse-exception-code");
        let reply = (
            header("x-clickhouse-format"),
            header("x-clickhouse-exception-tag"),
            header("x-clickhouse-summary"),
            header("content-type").unwrap_or_default(),
        );
        if !status.is_success() || code.is_some() {
            let mut body = Vec::new();
            while body.len() < MAX_ERROR {
                match resp.chunk().await {
                    Ok(Some(c)) => body.extend_from_slice(&c),
                    // 错误原文已经读到了，后面断开不影响。
                    Ok(None) | Err(_) => break,
                }
            }
            return Err(server_error(status.as_u16(), &body));
        }
        let (format, tag, summary, content_type) = reply;
        Ok(Reply {
            format,
            content_type,
            stats: summary.map(|s| Stats::parse(&s)).unwrap_or_default(),
            tagged: tag.is_some(),
            body: Body {
                resp,
                marker: tag.map(|t| format!("\r\n__exception__\r\n{t}\r\n").into_bytes()),
                buf: Vec::new(),
                failed: false,
                end: None,
            },
        })
    }
}

pub struct Reply {
    /// 结果的格式，没有结果的语句为空。
    pub format: Option<String>,
    pub content_type: String,
    /// 收到响应头时的数字。结果较大时还没有读完，不是最后的值。
    pub stats: Stats,
    /// 中途出错时带有标记，不用按内容猜测。
    pub tagged: bool,
    pub body: Body,
}

/// 响应体。[`Body::next`] 在等待时被取消不会丢数据。
pub struct Body {
    resp: reqwest::Response,
    /// 出错时写在正常内容后面的标记。
    marker: Option<Vec<u8>>,
    buf: Vec<u8>,
    /// 已经读到标记，buf 里是错误原文。
    failed: bool,
    /// 响应已经读完，再调用时返回它。
    end: Option<Option<DbError>>,
}

impl Body {
    /// 下一段内容，读完时返回 None；中途出错时先返回前面的内容，再返回错误。
    pub async fn next(&mut self) -> DbResult<Option<Vec<u8>>> {
        loop {
            if let Some(end) = &self.end {
                return match end {
                    Some(e) => Err(e.clone()),
                    None => Ok(None),
                };
            }
            let r = self.resp.chunk().await;
            if let Some(out) = self.take(r.map(|c| c.map(|b| b.to_vec())).map_err(net_error)) {
                return Ok(Some(out));
            }
        }
    }

    /// 处理读到的一段，有可以交出去的内容时返回它。
    fn take(&mut self, chunk: DbResult<Option<Vec<u8>>>) -> Option<Vec<u8>> {
        let end = match chunk {
            Ok(Some(c)) => {
                self.buf.extend_from_slice(&c);
                None
            }
            Ok(None) => Some(None),
            Err(e) => Some(Some(e)),
        };
        let mut out = Vec::new();
        if !self.failed {
            let marker = self.marker.as_deref().unwrap_or_default();
            let found = (!marker.is_empty())
                .then(|| find(&self.buf, marker))
                .flatten();
            if let Some(i) = found {
                out = self.buf[..i].to_vec();
                self.buf.drain(..i + marker.len());
                self.failed = true;
            } else {
                // 标记可能只到了一半，结尾的几个字节留到下一次。
                let keep = if end.is_some() {
                    0
                } else {
                    marker.len().saturating_sub(1).min(self.buf.len())
                };
                let rest = self.buf.split_off(self.buf.len() - keep);
                out = std::mem::replace(&mut self.buf, rest);
            }
        }
        if let Some(end) = end {
            self.end = Some(if self.failed {
                Some(server_error(200, trailer(&self.buf)))
            } else {
                end
            });
        }
        (!out.is_empty()).then_some(out)
    }
}

/// 错误原文后面还有一行长度和标记，去掉。
fn trailer(b: &[u8]) -> &[u8] {
    let Some(end) = find(b, b"\r\n__exception__") else {
        return b;
    };
    let head = &b[..end];
    head.iter()
        .rposition(|c| *c == b'\n')
        .map_or(head, |i| &head[..i])
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(p) = hay[from..].iter().position(|c| *c == first) {
        let at = from + p;
        if hay[at..].starts_with(needle) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

/// 服务器返回的错误：`Code: 47. DB::Exception: … (UNKNOWN_IDENTIFIER) (version 26.8 (official build))`，去掉版本。
pub fn server_error(status: u16, body: &[u8]) -> DbError {
    let text = String::from_utf8_lossy(body);
    let mut s = text.trim();
    if code(s).is_none() {
        let short: String = s.chars().take(500).collect();
        let e = DbError::new(format!("HTTP {status}: {short}").trim_end_matches([':', ' ']));
        // 原生协议的端口收到 HTTP 请求时的回答。
        return if s.contains("clickhouse-client program") {
            e.because(msg!(
                "err.clickhouse.nativePort",
                "这是原生协议的端口，请填写 HTTP 接口的端口，默认是 8123，HTTPS 是 8443"
            ))
        } else {
            e
        };
    }
    if let Some(i) = s.rfind(" (version ") {
        s = &s[..i];
    }
    DbError::new(s)
}

/// 错误号：开头的 `Code: 47.`。
pub fn code(message: &str) -> Option<u32> {
    message
        .strip_prefix("Code: ")?
        .split('.')
        .next()?
        .parse()
        .ok()
}

fn net_error(e: reqwest::Error) -> DbError {
    use std::error::Error;
    let e = e.without_url();
    let mut text = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let t = s.to_string();
        if !text.contains(&t) {
            text = format!("{text}: {t}");
        }
        src = s.source();
    }
    DbError::lost(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors() {
        let e = server_error(
            404,
            b"Code: 47. DB::Exception: Unknown `x`. (UNKNOWN_IDENTIFIER) (version 26.8.78.4 (official build))\n",
        );
        assert_eq!(
            e.message,
            "Code: 47. DB::Exception: Unknown `x`. (UNKNOWN_IDENTIFIER)"
        );
        assert_eq!(code(&e.message), Some(47));
        assert_eq!(server_error(502, b"").message, "HTTP 502");
        assert_eq!(server_error(502, b"Bad").message, "HTTP 502: Bad");
        let native = server_error(400, b"Port 9000 is for clickhouse-client program");
        assert!(native.reason.is_some());
    }

    #[test]
    fn summary() {
        let s = Stats::parse(r#"{"read_rows":"3","read_bytes":"24","total_rows_to_read":"5"}"#);
        assert_eq!((s.read_rows, s.read_bytes, s.total_rows), (3, 24, 5));
        assert_eq!(Stats::parse("x"), Stats::default());
    }

    #[test]
    fn exception_trailer() {
        let body = b"Code: 395. DB::Exception: boom. (X)\n284 tagtag\r\n__exception__\r\n";
        assert_eq!(trailer(body), b"Code: 395. DB::Exception: boom. (X)");
        assert_eq!(trailer(b"cut"), b"cut");
        assert_eq!(find(b"a\r\r\nb", b"\r\nb"), Some(2));
        assert_eq!(find(b"abc", b"d"), None);
    }
}
