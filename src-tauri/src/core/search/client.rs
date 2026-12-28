//! 搜索引擎的 HTTP 客户端：拼接地址、认证、TLS，把出错的响应转成 [`DbError`]。
//!
//! 经 SSH 隧道或代理时 [`ConnectOptions`] 的 host 已经换成 127.0.0.1、port 是本地转发端口，原主机名在 tls_host 里。
//! 地址里仍然写原主机名，再把它解析到 127.0.0.1，证书按原主机名校验。

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::aws::AwsSigner;
use crate::core::db::postgres::tls_connector;
use crate::core::db::{ConnectOptions, DbError, DbResult, SslMode};
use crate::core::forward::Forwarder;

/// 后台请求（对象树、映射、分页）的超时，控制台的请求不限时间，由用户停止。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// 认证方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    None,
    Basic {
        user: String,
        password: String,
    },
    /// Elasticsearch 的 API Key：填 `id:key` 时转成 Base64，已经编码过的原样使用。
    ApiKey(String),
    Bearer(String),
    /// Amazon OpenSearch Service 的 IAM 认证，每个请求单独签名。
    Aws(AwsSigner),
}

impl Auth {
    fn header(&self) -> Option<String> {
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        match self {
            Auth::None | Auth::Aws(_) => None,
            Auth::Basic { user, password } if user.is_empty() && password.is_empty() => None,
            Auth::Basic { user, password } => {
                Some(format!("Basic {}", b64(&format!("{user}:{password}"))))
            }
            Auth::ApiKey(k) if k.is_empty() => None,
            Auth::ApiKey(k) if k.contains(':') => Some(format!("ApiKey {}", b64(k))),
            Auth::ApiKey(k) => Some(format!("ApiKey {k}")),
            Auth::Bearer(t) if t.is_empty() => None,
            Auth::Bearer(t) => Some(format!("Bearer {t}")),
        }
    }
}

/// 请求体。
#[derive(Debug, Clone, Default)]
pub enum Body {
    #[default]
    None,
    Json(String),
    /// `_bulk`、`_msearch` 用的 NDJSON，每行一个 JSON，以换行结尾。
    Ndjson(String),
}

impl Body {
    pub fn json(v: &Value) -> Body {
        Body::Json(v.to_string())
    }
}

/// 一次请求的结果，状态码不是 2xx 时也返回，由调用方决定是否当作错误。
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// 响应体超过上限时只保留前面的部分。
    pub truncated: bool,
    /// 响应体的实际大小（字节），截断时是已经读到的大小。
    pub size: u64,
    /// 响应头 Warning 里的提示（通常是用了已废弃的写法）。
    pub warnings: Vec<String>,
    pub content_type: String,
    /// 响应头 X-Elastic-Product（Elasticsearch 7.14 起有）。
    pub product: Option<String>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json<T: DeserializeOwned>(&self) -> DbResult<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| DbError::new(format!("invalid response: {e}")))
    }

    /// 出错时的原因：Elasticsearch 的 `error.type: error.reason`，读不出时用状态码和响应原文。
    pub fn error(&self) -> DbError {
        DbError::new(error_reason(self.status, &self.body))
    }

    /// 错误类型（`error.type`），如 version_conflict_engine_exception。
    pub fn error_type(&self) -> Option<String> {
        let v: Value = serde_json::from_slice(&self.body).ok()?;
        v["error"]["type"].as_str().map(str::to_string)
    }
}

/// 从出错的响应里读出原因。root_cause 比外层更具体时用 root_cause。
pub fn error_reason(status: u16, body: &[u8]) -> String {
    let status_text = StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    let fallback = || {
        let text = String::from_utf8_lossy(body);
        let text = text.trim();
        let short: String = text.chars().take(500).collect();
        if short.is_empty() {
            format!("HTTP {status} {status_text}")
        } else {
            format!("HTTP {status}: {short}")
        }
    };
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return fallback();
    };
    let err = &v["error"];
    if let Some(s) = err.as_str() {
        return s.to_string();
    }
    let pick = |e: &Value| {
        let ty = e["type"].as_str().unwrap_or_default();
        let reason = e["reason"].as_str().unwrap_or_default();
        match (ty.is_empty(), reason.is_empty()) {
            (true, true) => None,
            (false, true) => Some(ty.to_string()),
            (true, false) => Some(reason.to_string()),
            (false, false) => Some(format!("{ty}: {reason}")),
        }
    };
    let top = pick(err);
    let caused = err["caused_by"]
        .is_object()
        .then(|| pick(&err["caused_by"]))
        .flatten();
    match (top, caused) {
        (Some(t), Some(c)) if !t.contains(&c) => format!("{t} ({c})"),
        (Some(t), _) => t,
        (None, _) => match v["message"].as_str() {
            Some(m) => m.to_string(),
            None => fallback(),
        },
    }
}

/// 从 Warning 响应头取出引号里的提示：`299 Elasticsearch-8.15.0-xxx "message"`。
fn warning_text(h: &str) -> String {
    match (h.find('"'), h.rfind('"')) {
        (Some(a), Some(b)) if b > a => h[a + 1..b].replace("\\\"", "\""),
        _ => h.to_string(),
    }
}

/// IPv6 地址加上方括号。
fn url_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

#[derive(Clone)]
pub struct SearchClient {
    http: reqwest::Client,
    /// scheme://host:port/前缀，不以 / 结尾。
    base: String,
    auth: Option<HeaderValue>,
    aws: Option<Arc<AwsSigner>>,
    /// 转发端口在客户端存在期间保持。
    _forward: Option<Arc<Forwarder>>,
}

impl SearchClient {
    /// path 是路径前缀（如 /es），为空表示根路径。HTTPS 由 opts.ssl 决定：关闭时用 HTTP。
    pub fn new(opts: &ConnectOptions, auth: &Auth, path: &str) -> DbResult<Self> {
        let https = opts.ssl.mode != SslMode::Disable;
        let mut b = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(opts.connect_timeout)
            .user_agent(concat!("rain-data/", env!("CARGO_PKG_VERSION")));
        if https {
            b = b.use_preconfigured_tls(tls_connector(&opts.ssl)?);
        }
        let mut host = opts.host.clone();
        if !opts.tls_host.is_empty() && opts.tls_host.parse::<IpAddr>().is_err() {
            host = opts.tls_host.clone();
            b = b.resolve(&host, SocketAddr::from(([127, 0, 0, 1], opts.port)));
        }
        let http = b.build().map_err(|e| DbError::new(e.to_string()))?;
        let scheme = if https { "https" } else { "http" };
        let header = auth
            .header()
            .map(|h| HeaderValue::from_str(&h).map_err(|e| DbError::new(e.to_string())))
            .transpose()?
            .map(|mut h| {
                h.set_sensitive(true);
                h
            });
        Ok(SearchClient {
            http,
            base: format!(
                "{scheme}://{}:{}{}",
                url_host(&host),
                opts.port,
                path.trim_end_matches('/')
            ),
            auth: header,
            aws: match auth {
                Auth::Aws(s) => Some(Arc::new(s.clone())),
                _ => None,
            },
            _forward: opts.forward.clone(),
        })
    }

    /// 带上认证和请求体；IAM 认证按方法、地址和请求体签名。
    fn request(&self, method: Method, path: &str, body: Body) -> DbResult<reqwest::RequestBuilder> {
        let url = reqwest::Url::parse(&self.url(path)).map_err(|e| DbError::new(e.to_string()))?;
        let (content_type, body) = match body {
            Body::None => (None, None),
            Body::Json(s) => (Some("application/json"), Some(s)),
            Body::Ndjson(s) => (Some("application/x-ndjson"), Some(s)),
        };
        let signed = self.aws.as_ref().map(|s| {
            let bytes = body.as_deref().unwrap_or_default().as_bytes();
            s.sign(method.as_str(), &url, bytes, chrono::Utc::now())
        });
        let mut req = self.http.request(method, url);
        if let Some(a) = &self.auth {
            req = req.header(header::AUTHORIZATION, a.clone());
        }
        for (k, v) in signed.into_iter().flatten() {
            let mut v = HeaderValue::from_str(&v).map_err(|e| DbError::new(e.to_string()))?;
            v.set_sensitive(k == "authorization" || k == "x-amz-security-token");
            req = req.header(k, v);
        }
        if let Some(t) = content_type {
            req = req.header(header::CONTENT_TYPE, t);
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        Ok(req)
    }

    /// 完整地址：path 以 / 开头，可以带查询参数。
    pub fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("{}{path}", self.base)
        } else {
            format!("{}/{path}", self.base)
        }
    }

    /// 发送请求。网络错误返回 [`DbError::lost`]；limit 为响应体的上限，超过时截断。
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        body: Body,
        opaque_id: Option<&str>,
        timeout: Option<Duration>,
        limit: Option<usize>,
    ) -> DbResult<Response> {
        let mut req = self.request(method, path, body)?;
        if let Some(id) = opaque_id {
            req = req.header("X-Opaque-Id", id);
        }
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let mut resp = req.send().await.map_err(net_error)?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let mut body = Vec::new();
        let mut truncated = false;
        let mut size = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(net_error)? {
            size += chunk.len() as u64;
            match limit {
                Some(max) if body.len() + chunk.len() > max => {
                    body.extend_from_slice(&chunk[..max - body.len()]);
                    truncated = true;
                    break;
                }
                _ => body.extend_from_slice(&chunk),
            }
        }
        Ok(Response {
            status,
            body,
            truncated,
            size,
            warnings: header_values(&headers, "warning")
                .map(|h| warning_text(&h))
                .collect(),
            content_type: header_values(&headers, "content-type")
                .next()
                .unwrap_or_default(),
            product: header_values(&headers, "x-elastic-product").next(),
        })
    }

    /// 发送请求并把响应原样写进 out，返回写入的字节数；状态码不是 2xx 时返回错误，不写入。
    pub async fn download(
        &self,
        method: Method,
        path: &str,
        body: Body,
        out: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> DbResult<u64> {
        use tokio::io::AsyncWriteExt;
        let mut resp = self
            .request(method, path, body)?
            .send()
            .await
            .map_err(net_error)?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.bytes().await.map_err(net_error)?;
            return Err(DbError::new(error_reason(status, &body)));
        }
        let mut n = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(net_error)? {
            out.write_all(&chunk)
                .await
                .map_err(|e| DbError::new(e.to_string()))?;
            n += chunk.len() as u64;
        }
        out.flush().await.map_err(|e| DbError::new(e.to_string()))?;
        Ok(n)
    }

    /// 后台请求：带默认超时，状态码不是 2xx 时返回错误，否则解析 JSON。
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Body,
    ) -> DbResult<T> {
        let r = self
            .send(method, path, body, None, Some(DEFAULT_TIMEOUT), None)
            .await?;
        if !r.ok() {
            return Err(r.error());
        }
        r.json()
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> DbResult<T> {
        self.call(Method::GET, path, Body::None).await
    }
}

fn header_values<'a>(h: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = String> + 'a {
    h.get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
}

fn net_error(e: reqwest::Error) -> DbError {
    use std::error::Error;
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let t = s.to_string();
        if !msg.contains(&t) {
            msg = format!("{msg}: {t}");
        }
        src = s.source();
    }
    DbError::lost(msg)
}

/// 路径里的一段（索引名、文档 ID）按 URL 规则转义。
pub fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'*' | b',' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_headers() {
        assert_eq!(Auth::None.header(), None);
        let basic = Auth::Basic {
            user: "elastic".into(),
            password: "pw".into(),
        };
        assert_eq!(basic.header().unwrap(), "Basic ZWxhc3RpYzpwdw==");
        assert_eq!(
            Auth::Basic {
                user: String::new(),
                password: String::new()
            }
            .header(),
            None
        );
        assert_eq!(
            Auth::ApiKey("id:key".into()).header().unwrap(),
            "ApiKey aWQ6a2V5"
        );
        assert_eq!(
            Auth::ApiKey("aWQ6a2V5".into()).header().unwrap(),
            "ApiKey aWQ6a2V5"
        );
        assert_eq!(Auth::Bearer("t0k".into()).header().unwrap(), "Bearer t0k");
    }

    #[test]
    fn error_reasons() {
        let body = br#"{"error":{"root_cause":[{"type":"index_not_found_exception","reason":"no such index [x]"}],"type":"index_not_found_exception","reason":"no such index [x]"},"status":404}"#;
        assert_eq!(
            error_reason(404, body),
            "index_not_found_exception: no such index [x]"
        );
        let nested = br#"{"error":{"type":"search_phase_execution_exception","reason":"all shards failed","caused_by":{"type":"illegal_argument_exception","reason":"Text fields are not optimised"}}}"#;
        assert_eq!(
            error_reason(400, nested),
            "search_phase_execution_exception: all shards failed (illegal_argument_exception: Text fields are not optimised)"
        );
        assert_eq!(
            error_reason(400, br#"{"error":"Incorrect HTTP method"}"#),
            "Incorrect HTTP method"
        );
        assert_eq!(error_reason(502, b""), "HTTP 502 Bad Gateway");
        assert_eq!(error_reason(401, b"Unauthorized"), "HTTP 401: Unauthorized");
    }

    #[test]
    fn warning_header() {
        assert_eq!(
            warning_text(
                r#"299 Elasticsearch-7.17.0-abc "[types removal] Specifying types is deprecated.""#
            ),
            "[types removal] Specifying types is deprecated."
        );
    }

    /// 签名用的 Host 和实际发出的一致，签名头都带上。
    #[tokio::test]
    async fn aws_signed_request() {
        use super::super::aws::AwsCredentials;
        use crate::core::db::{DbKind, SslConfig};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}")
                .await
                .unwrap();
            String::from_utf8(buf).unwrap().to_ascii_lowercase()
        });

        let opts = ConnectOptions {
            kind: DbKind::Opensearch,
            host: "127.0.0.1".into(),
            port,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            file: Default::default(),
            connect_timeout: Duration::from_secs(5),
            read_only: false,
            charset: String::new(),
            time_zone: String::new(),
            init_sql: String::new(),
            oracle: Default::default(),
            ssl: SslConfig {
                mode: SslMode::Disable,
                ..Default::default()
            },
            tls_host: String::new(),
            dialer: None,
            forward: None,
            prepared: None,
            mssql: Default::default(),
            token: None,
            path: String::new(),
            sentinel: None,
            cluster: None,
        };
        let signer = AwsSigner {
            creds: AwsCredentials {
                access_key: "AKID".into(),
                secret_key: "secret".into(),
                session_token: "tok".into(),
            },
            region: "us-east-1".into(),
            service: "es".into(),
        };
        let client = SearchClient::new(&opts, &Auth::Aws(signer.clone()), "").unwrap();
        let path = "/_cat/indices?v&s=index:desc";
        let r = client
            .send(Method::GET, path, Body::None, None, None, None)
            .await
            .unwrap();
        assert!(r.ok());

        let req = server.await.unwrap();
        let header = |name: &str| {
            req.lines()
                .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(header("host"), format!("127.0.0.1:{port}"));
        assert_eq!(header("x-amz-security-token"), "tok");
        let now = chrono::NaiveDateTime::parse_from_str(&header("x-amz-date"), "%Y%m%dt%H%M%Sz")
            .unwrap()
            .and_utc();
        let url = reqwest::Url::parse(&client.url(path)).unwrap();
        let signed = signer.sign("GET", &url, b"", now);
        let auth = signed.iter().find(|(k, _)| *k == "authorization").unwrap();
        assert_eq!(header("authorization"), auth.1.to_ascii_lowercase());
    }

    #[test]
    fn segment_encoding() {
        assert_eq!(encode("logs-2024.01"), "logs-2024.01");
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
        assert_eq!(encode("中"), "%E4%B8%AD");
        assert_eq!(url_host("::1"), "[::1]");
    }
}
