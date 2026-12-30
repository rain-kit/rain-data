//! 工具窗口里的 WebSocket：只允许 ws / wss，同时只保持一条连接。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_native_tls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::USER_AGENT;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};
use tokio_util::sync::CancellationToken;

use crate::error::{self, ApiResult};
use crate::events::{self, EventSink};
use crate::service::http::HttpHeader;

const MAX_MESSAGE: usize = 8 << 20;
const HEX_PREVIEW: usize = 64 << 10;
const DEFAULT_TIMEOUT: u64 = 30;
const MAX_TIMEOUT: u64 = 120;
const CLOSE_WAIT: Duration = Duration::from_secs(2);

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type WsIo = WebSocketStream<Box<dyn Io>>;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsConnectReq {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<HttpHeader>,
    #[serde(default)]
    pub protocol: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsSendReq {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub data: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsConnectResult {
    pub id: u64,
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub protocol: String,
    pub request_headers: Vec<HttpHeader>,
    pub headers: Vec<HttpHeader>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsEvent {
    pub id: u64,
    pub kind: String,
    pub data: String,
    pub binary: bool,
    pub size: u64,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

struct Live {
    id: u64,
    tx: mpsc::UnboundedSender<Outgoing>,
    cancel: CancellationToken,
}

pub struct WsTool {
    sink: Arc<dyn EventSink>,
    current: Arc<Mutex<Option<Live>>>,
    seq: AtomicU64,
}

impl WsTool {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            current: Arc::new(Mutex::new(None)),
            seq: AtomicU64::new(0),
        }
    }

    pub async fn connect(&self, req: WsConnectReq) -> ApiResult<WsConnectResult> {
        self.disconnect().await;
        let url = parse_url(&req.url)?;
        let timeout = req.timeout_secs.clamp(1, MAX_TIMEOUT);
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = CancellationToken::new();
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut cur = self.current.lock().unwrap();
            *cur = Some(Live {
                id,
                tx,
                cancel: cancel.clone(),
            });
        }

        let started = Instant::now();
        let handshake = tokio::select! {
            _ = cancel.cancelled() => {
                self.clear(id);
                return Err(error::WS_CANCELLED.into());
            }
            r = tokio::time::timeout(Duration::from_secs(timeout), handshake(&url, &req)) => r,
        };
        let (ws, result) = match handshake {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                self.clear(id);
                return Err(e);
            }
            Err(_) => {
                self.clear(id);
                return Err(error::WS_TIMEOUT.into());
            }
        };
        if cancel.is_cancelled() {
            self.clear(id);
            return Err(error::WS_CANCELLED.into());
        }

        let sink = self.sink.clone();
        let token = cancel.clone();
        let current = self.current.clone();
        tokio::spawn(async move {
            run_session(id, ws, rx, token, sink).await;
            let mut cur = current.lock().unwrap();
            if cur.as_ref().is_some_and(|live| live.id == id) {
                *cur = None;
            }
        });

        Ok(WsConnectResult {
            id,
            url: url.to_string(),
            status: result.status,
            status_text: result.status_text,
            protocol: result.protocol,
            request_headers: result.request_headers,
            headers: result.headers,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    pub fn send(&self, req: WsSendReq) -> ApiResult<()> {
        let msg = parse_outgoing(&req)?;
        let cur = self.current.lock().unwrap();
        let Some(live) = cur.as_ref() else {
            return Err(error::WS_NOT_CONNECTED.into());
        };
        live.tx.send(msg).map_err(|_| error::WS_NOT_CONNECTED)?;
        Ok(())
    }

    pub async fn disconnect(&self) {
        let live = self.current.lock().unwrap().take();
        let Some(live) = live else { return };
        let _ = live.tx.send(Outgoing::Close);
        live.cancel.cancel();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    fn clear(&self, id: u64) {
        let mut cur = self.current.lock().unwrap();
        if cur.as_ref().is_some_and(|live| live.id == id) {
            *cur = None;
        }
    }
}

struct Handshake {
    status: u16,
    status_text: String,
    protocol: String,
    request_headers: Vec<HttpHeader>,
    headers: Vec<HttpHeader>,
}

async fn handshake(url: &Url, req: &WsConnectReq) -> ApiResult<(WsIo, Handshake)> {
    let host = url.host_str().ok_or(error::WS_URL_INVALID)?;
    let port = url.port_or_known_default().ok_or(error::WS_URL_INVALID)?;
    let tcp = crate::core::net::connect(host, port)
        .await
        .map_err(|e| error::WS_FAILED.cause(e))?;
    let _ = tcp.set_nodelay(true);

    let stream: Box<dyn Io> = if url.scheme() == "wss" {
        let connector = native_tls::TlsConnector::new().map_err(|e| error::WS_FAILED.cause(e))?;
        let tls = TlsConnector::from(connector);
        Box::new(
            tls.connect(host, tcp)
                .await
                .map_err(|e| error::WS_FAILED.cause(e))?,
        )
    } else {
        Box::new(tcp)
    };

    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|e| error::WS_FAILED.cause(e))?;
    apply_headers(request.headers_mut(), &req.headers)?;
    let protocol = req.protocol.trim();
    if !protocol.is_empty() {
        let value = HeaderValue::from_str(protocol).map_err(|_| error::WS_HEADER_INVALID)?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", value);
    }
    if !request.headers().contains_key(USER_AGENT) {
        request.headers_mut().insert(
            USER_AGENT,
            HeaderValue::from_static(concat!("rain-data/", env!("CARGO_PKG_VERSION"))),
        );
    }
    let request_headers = collect_headers(request.headers());

    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (ws, resp) = client_async_with_config(request, stream, Some(config))
        .await
        .map_err(map_ws)?;
    let status = resp.status();
    let headers = collect_headers(resp.headers());
    let protocol = resp
        .headers()
        .get("Sec-WebSocket-Protocol")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    Ok((
        ws,
        Handshake {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_string(),
            protocol,
            request_headers,
            headers,
        },
    ))
}

async fn run_session(
    id: u64,
    mut ws: WsIo,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    cancel: CancellationToken,
    sink: Arc<dyn EventSink>,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = tokio::time::timeout(CLOSE_WAIT, ws.close(None)).await;
                emit_close(&sink, id, None, None);
                break;
            }
            out = rx.recv() => {
                match out {
                    Some(Outgoing::Text(text)) => {
                        if ws.send(Message::text(text)).await.is_err() {
                            emit_error(&sink, id, "send failed");
                            break;
                        }
                    }
                    Some(Outgoing::Binary(bytes)) => {
                        if ws.send(Message::binary(bytes)).await.is_err() {
                            emit_error(&sink, id, "send failed");
                            break;
                        }
                    }
                    Some(Outgoing::Ping(bytes)) => {
                        if ws.send(Message::Ping(bytes.into())).await.is_err() {
                            emit_error(&sink, id, "send failed");
                            break;
                        }
                    }
                    Some(Outgoing::Close) | None => {
                        let _ = tokio::time::timeout(CLOSE_WAIT, ws.close(None)).await;
                        emit_close(&sink, id, None, None);
                        break;
                    }
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        emit_data(&sink, id, "text", text.as_str().as_bytes(), false);
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        emit_data(&sink, id, "binary", &bytes, true);
                    }
                    Some(Ok(Message::Ping(bytes))) => {
                        emit_data(&sink, id, "ping", &bytes, false);
                        let _ = ws.flush().await;
                    }
                    Some(Ok(Message::Pong(bytes))) => {
                        emit_data(&sink, id, "pong", &bytes, false);
                    }
                    Some(Ok(Message::Frame(_))) => {
                        let _ = ws.flush().await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame
                            .map(|f| (Some(u16::from(f.code)), Some(f.reason.to_string())))
                            .unwrap_or((None, None));
                        emit_close(&sink, id, code, reason);
                        break;
                    }
                    Some(Err(e)) => {
                        emit_error(&sink, id, e.to_string());
                        break;
                    }
                    None => {
                        emit_close(&sink, id, None, None);
                        break;
                    }
                }
            }
        }
    }
}

fn emit_data(sink: &Arc<dyn EventSink>, id: u64, kind: &str, bytes: &[u8], binary: bool) {
    let size = bytes.len() as u64;
    let (data, truncated) = if binary {
        let preview = bytes.len().min(HEX_PREVIEW);
        (to_hex(&bytes[..preview]), bytes.len() > HEX_PREVIEW)
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) if s.len() <= MAX_MESSAGE => (s.to_string(), false),
            Ok(s) => (s[..MAX_MESSAGE].to_string(), true),
            Err(_) => {
                let preview = bytes.len().min(HEX_PREVIEW);
                (to_hex(&bytes[..preview]), bytes.len() > HEX_PREVIEW)
            }
        }
    };
    emit(
        sink,
        WsEvent {
            id,
            kind: kind.into(),
            data,
            binary,
            size,
            truncated,
            code: None,
            reason: None,
        },
    );
}

fn emit_close(sink: &Arc<dyn EventSink>, id: u64, code: Option<u16>, reason: Option<String>) {
    emit(
        sink,
        WsEvent {
            id,
            kind: "close".into(),
            data: String::new(),
            binary: false,
            size: 0,
            truncated: false,
            code,
            reason,
        },
    );
}

fn emit_error(sink: &Arc<dyn EventSink>, id: u64, reason: impl Into<String>) {
    emit(
        sink,
        WsEvent {
            id,
            kind: "error".into(),
            data: String::new(),
            binary: false,
            size: 0,
            truncated: false,
            code: None,
            reason: Some(reason.into()),
        },
    );
}

fn emit(sink: &Arc<dyn EventSink>, event: WsEvent) {
    if let Ok(payload) = serde_json::to_value(event) {
        sink.emit(events::WS_MESSAGE, payload);
    }
}

fn parse_url(url: &str) -> ApiResult<Url> {
    let url = Url::parse(url.trim()).map_err(|_| error::WS_URL_INVALID)?;
    if url.scheme() != "ws" && url.scheme() != "wss" {
        return Err(error::WS_URL_INVALID.into());
    }
    if url.host_str().is_none() {
        return Err(error::WS_URL_INVALID.into());
    }
    Ok(url)
}

fn apply_headers(
    map: &mut tokio_tungstenite::tungstenite::http::HeaderMap,
    headers: &[HttpHeader],
) -> ApiResult<()> {
    for h in headers {
        let name = h.name.trim();
        if name.is_empty() {
            continue;
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| error::WS_HEADER_INVALID)?;
        let value = HeaderValue::from_str(h.value.trim()).map_err(|_| error::WS_HEADER_INVALID)?;
        map.append(name, value);
    }
    Ok(())
}

fn collect_headers(headers: &tokio_tungstenite::tungstenite::http::HeaderMap) -> Vec<HttpHeader> {
    headers
        .iter()
        .map(|(k, v)| HttpHeader {
            name: k.as_str().to_string(),
            value: v.to_str().unwrap_or("").to_string(),
        })
        .collect()
}

fn parse_outgoing(req: &WsSendReq) -> ApiResult<Outgoing> {
    match req.kind.trim().to_ascii_lowercase().as_str() {
        "" | "text" => Ok(Outgoing::Text(req.data.clone())),
        "binary" => Ok(Outgoing::Binary(parse_hex(&req.data)?)),
        "ping" => {
            let data = req.data.as_bytes().to_vec();
            if data.len() > 125 {
                return Err(error::WS_PAYLOAD_INVALID.into());
            }
            Ok(Outgoing::Ping(data))
        }
        _ => Err(error::WS_PAYLOAD_INVALID.into()),
    }
}

fn parse_hex(text: &str) -> ApiResult<Vec<u8>> {
    let hex: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if !hex.len().is_multiple_of(2) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(error::WS_PAYLOAD_INVALID.into());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| error::WS_PAYLOAD_INVALID.into())
        })
        .collect()
}

fn map_ws(e: WsError) -> crate::error::ApiError {
    match e {
        WsError::Http(resp) => {
            let status = resp.status();
            error::WS_FAILED.cause(format!(
                "{} {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("")
            ))
        }
        other => error::WS_FAILED.cause(other),
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ws_url() {
        assert!(parse_url("wss://example.com/socket").is_ok());
        assert!(parse_url("ws://127.0.0.1:8080").is_ok());
        assert!(parse_url("https://example.com").is_err());
        assert!(parse_url("not a url").is_err());
    }

    #[test]
    fn parse_hex_payload() {
        assert_eq!(parse_hex("0a 0b").unwrap(), vec![0x0a, 0x0b]);
        assert!(parse_hex("0").is_err());
        assert!(parse_hex("zz").is_err());
    }
}
