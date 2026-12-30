//! 工具窗口里的 HTTP 请求：只允许 http / https，响应体超过上限时截断。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{self, ApiResult};

const MAX_BODY: usize = 8 << 20;
const HEX_PREVIEW: usize = 64 << 10;
const DEFAULT_TIMEOUT: u64 = 30;
const MAX_TIMEOUT: u64 = 120;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpReq {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<HttpHeader>,
    #[serde(default)]
    pub body: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub follow_redirects: bool,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpResult {
    pub status: u16,
    pub status_text: String,
    pub url: String,
    pub request_headers: Vec<HttpHeader>,
    pub headers: Vec<HttpHeader>,
    pub body: String,
    pub binary: bool,
    pub truncated: bool,
    pub size: u64,
    pub elapsed_ms: u64,
}

pub struct HttpTool {
    follow: Client,
    nofollow: Client,
    current: Mutex<Option<(u64, CancellationToken)>>,
    seq: AtomicU64,
}

impl Default for HttpTool {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTool {
    pub fn new() -> Self {
        Self {
            follow: client(Policy::limited(10)),
            nofollow: client(Policy::none()),
            current: Mutex::new(None),
            seq: AtomicU64::new(0),
        }
    }

    pub fn cancel(&self) {
        if let Some((_, token)) = self.current.lock().unwrap().take() {
            token.cancel();
        }
    }

    pub async fn send(&self, req: HttpReq) -> ApiResult<HttpResult> {
        let method = parse_method(&req.method)?;
        let url = parse_url(&req.url)?;
        let headers = parse_headers(&req.headers)?;
        let timeout = req.timeout_secs.clamp(1, MAX_TIMEOUT);
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let token = CancellationToken::new();
        {
            let mut cur = self.current.lock().unwrap();
            if let Some((_, prev)) = cur.take() {
                prev.cancel();
            }
            *cur = Some((id, token.clone()));
        }

        let client = if req.follow_redirects {
            &self.follow
        } else {
            &self.nofollow
        };
        let mut builder = client
            .request(method.clone(), url)
            .headers(headers.clone())
            .timeout(Duration::from_secs(timeout));
        let send_body = method != Method::GET && method != Method::HEAD && !req.body.is_empty();
        if send_body {
            if !headers.contains_key(CONTENT_TYPE) {
                let ct = if looks_like_json(&req.body) {
                    "application/json"
                } else {
                    "text/plain; charset=utf-8"
                };
                builder = builder.header(CONTENT_TYPE, ct);
            }
            builder = builder.body(req.body);
        }

        let mut request = match builder.build() {
            Ok(r) => r,
            Err(e) => {
                self.clear(id);
                return Err(error::HTTP_FAILED.cause(e));
            }
        };
        if !request.headers().contains_key(USER_AGENT) {
            request.headers_mut().insert(
                USER_AGENT,
                HeaderValue::from_static(concat!("rain-data/", env!("CARGO_PKG_VERSION"))),
            );
        }
        let request_headers = collect_headers(request.headers());

        let started = Instant::now();
        let sent = tokio::select! {
            _ = token.cancelled() => {
                self.clear(id);
                return Err(error::HTTP_CANCELLED.into());
            }
            r = client.execute(request) => r,
        };
        let resp = match sent {
            Ok(r) => r,
            Err(e) => {
                self.clear(id);
                return Err(map_reqwest(e, &token));
            }
        };

        let status = resp.status();
        let final_url = resp.url().to_string();
        let resp_headers = collect_headers(resp.headers());
        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        let mut truncated = false;
        loop {
            let next = tokio::select! {
                _ = token.cancelled() => {
                    self.clear(id);
                    return Err(error::HTTP_CANCELLED.into());
                }
                n = stream.next() => n,
            };
            let Some(chunk) = next else { break };
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    self.clear(id);
                    return Err(map_reqwest(e, &token));
                }
            };
            if buf.len() + chunk.len() > MAX_BODY {
                let keep = MAX_BODY - buf.len();
                buf.extend_from_slice(&chunk[..keep]);
                truncated = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        self.clear(id);

        let size = buf.len() as u64;
        let (body, binary, truncated) = match String::from_utf8(buf) {
            Ok(s) => (s, false, truncated),
            Err(e) => {
                let bytes = e.as_bytes();
                let preview = bytes.len().min(HEX_PREVIEW);
                (
                    to_hex(&bytes[..preview]),
                    true,
                    truncated || bytes.len() > HEX_PREVIEW,
                )
            }
        };
        Ok(HttpResult {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_string(),
            url: final_url,
            request_headers,
            headers: resp_headers,
            body,
            binary,
            truncated,
            size,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn clear(&self, id: u64) {
        let mut cur = self.current.lock().unwrap();
        if cur.as_ref().is_some_and(|(i, _)| *i == id) {
            *cur = None;
        }
    }
}

fn client(redirect: Policy) -> Client {
    Client::builder()
        .user_agent(concat!("rain-data/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect)
        .build()
        .expect("HTTP client")
}

fn parse_method(method: &str) -> ApiResult<Method> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        "HEAD" => Ok(Method::HEAD),
        "OPTIONS" => Ok(Method::OPTIONS),
        _ => Err(error::HTTP_METHOD_INVALID.into()),
    }
}

fn parse_url(url: &str) -> ApiResult<Url> {
    let url = Url::parse(url.trim()).map_err(|_| error::HTTP_URL_INVALID)?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(error::HTTP_URL_INVALID.into());
    }
    Ok(url)
}

fn parse_headers(headers: &[HttpHeader]) -> ApiResult<HeaderMap> {
    let mut map = HeaderMap::new();
    for h in headers {
        let name = h.name.trim();
        if name.is_empty() {
            continue;
        }
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| error::HTTP_HEADER_INVALID)?;
        let value =
            HeaderValue::from_str(h.value.trim()).map_err(|_| error::HTTP_HEADER_INVALID)?;
        map.append(name, value);
    }
    Ok(map)
}

fn collect_headers(headers: &HeaderMap) -> Vec<HttpHeader> {
    headers
        .iter()
        .map(|(k, v)| HttpHeader {
            name: k.as_str().to_string(),
            value: v.to_str().unwrap_or("").to_string(),
        })
        .collect()
}

fn looks_like_json(body: &str) -> bool {
    matches!(
        body.trim_start().as_bytes().first(),
        Some(b'{') | Some(b'[')
    )
}

fn map_reqwest(e: reqwest::Error, token: &CancellationToken) -> crate::error::ApiError {
    if token.is_cancelled() {
        error::HTTP_CANCELLED.into()
    } else if e.is_timeout() {
        error::HTTP_TIMEOUT.into()
    } else {
        error::HTTP_FAILED.cause(e)
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
