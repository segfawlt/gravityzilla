use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agy_core::server_config::GeminiWebConfig;
use agy_protocol::session::{
    AttachmentPayload, ChatMessage, GeminiWebStatus, MessageRole, ModelEntry, ProviderKind,
    ProviderSourceKind, SessionPhase, SubagentStatus, ToastSeverity, WebChatImportEntry,
};
use agy_protocol::wire::ExternalRunAnchor;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const MODELS_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const SSE_FRAME_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_GW_BODY_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_BASE_POLL_MS: u64 = 2_000;
const MAX_POLL_BACKOFF_MS: u64 = 10_000;
const MAX_CONSECUTIVE_POLL_ERRORS: u32 = 5;
const BINDINGS_FILENAME: &str = "gemini-web-chats.json";
const IMAGE_OMITTED_NOTE: &str = "\n[image omitted: HTTP Tasks mode is text-only]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GwScheme {
    Http,
    Https,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GwEndpoint {
    pub scheme: GwScheme,
    pub host: String,
    pub port: u16,
    pub base_path: String,
    pub raw: String,
}

impl GwEndpoint {
    fn authority(&self) -> String {
        let default = (self.scheme == GwScheme::Http && self.port == 80)
            || (self.scheme == GwScheme::Https && self.port == 443);
        let h = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if default {
            h
        } else {
            format!("{h}:{}", self.port)
        }
    }

    fn target_path(&self, pq: &str) -> String {
        let s = if pq.starts_with('/') {
            pq.to_string()
        } else {
            format!("/{pq}")
        };
        if self.base_path.is_empty() {
            s
        } else {
            format!("{}{s}", self.base_path)
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare == "127.0.0.1" || bare == "::1" || bare.eq_ignore_ascii_case("localhost")
}

pub fn encode_url_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub fn validate_server_url(raw: &str) -> Result<(), String> {
    parse_and_validate_endpoint(raw).map(|_| ())
}

pub fn parse_and_validate_endpoint(raw_url: &str) -> Result<GwEndpoint, String> {
    let trimmed = raw_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("gemini-web endpoint URL is empty".into());
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (GwScheme::Http, r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (GwScheme::Https, r)
    } else {
        return Err(format!("unsupported scheme in gemini-web URL: {trimmed}"));
    };
    if rest.contains('?') || rest.contains('#') {
        return Err(format!(
            "gemini-web base URL must not contain query/fragment: {trimmed}"
        ));
    }
    let (authority, base_path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].trim_end_matches('/').to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(format!("invalid authority in gemini-web URL: {trimmed}"));
    }
    let (host, port_opt) = if let Some(after) = authority.strip_prefix('[') {
        let close = after
            .find(']')
            .ok_or_else(|| format!("unclosed IPv6 host: {trimmed}"))?;
        let h = after[..close].to_string();
        let tail = &after[close + 1..];
        if tail.is_empty() {
            (h, None)
        } else if let Some(p) = tail.strip_prefix(':') {
            (
                h,
                Some(
                    p.parse::<u16>()
                        .map_err(|_| format!("invalid port: {trimmed}"))?,
                ),
            )
        } else {
            return Err(format!("invalid IPv6 authority: {trimmed}"));
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (
            h.to_string(),
            Some(
                p.parse::<u16>()
                    .map_err(|_| format!("invalid port: {trimmed}"))?,
            ),
        )
    } else {
        (authority.to_string(), None)
    };
    if host.is_empty() {
        return Err(format!("missing host in URL: {trimmed}"));
    }
    if scheme == GwScheme::Http && !is_loopback_host(&host) {
        return Err(format!(
            "refusing plain http:// to non-loopback host '{host}'; use https:// or loopback"
        ));
    }
    let port = port_opt.unwrap_or(if scheme == GwScheme::Http { 80 } else { 443 });
    Ok(GwEndpoint {
        scheme,
        host,
        port,
        base_path,
        raw: trimmed.to_string(),
    })
}

fn build_tls_connector() -> Result<TlsConnector, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let cfg = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol versions failed: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(cfg)))
}

fn env_api_key() -> Option<String> {
    std::env::var("GEMINI_WEB_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn send_request(
    ep: &GwEndpoint,
    method: Method,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
    body: Option<Bytes>,
) -> Result<http::Response<Incoming>, String> {
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((ep.host.as_str(), ep.port)))
        .await
        .map_err(|_| format!("connect {}:{} timed out after {CONNECT_TIMEOUT:?}", ep.host, ep.port))?
        .map_err(|e| format!("connect {}:{} failed: {e}", ep.host, ep.port))?;
    let mut builder = Request::builder()
        .method(method)
        .uri(ep.target_path(path_and_query))
        .header("host", ep.authority());
    if let Some(key) = env_api_key() {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    for (k, v) in extra_headers {
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("bad header {k}: {e}"))?;
        let val = HeaderValue::from_str(v).map_err(|e| format!("bad value for {k}: {e}"))?;
        builder = builder.header(name, val);
    }
    let payload = body.unwrap_or_default();
    if !payload.is_empty() {
        builder = builder.header("content-length", payload.len().to_string());
    }
    let req = builder
        .body(Full::new(payload))
        .map_err(|e| format!("build request failed: {e}"))?;
    let req_fut = async {
        match ep.scheme {
            GwScheme::Http => {
                let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
                    .await
                    .map_err(|e| format!("http1 handshake failed: {e}"))?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                sender
                    .send_request(req)
                    .await
                    .map_err(|e| format!("http request failed: {e}"))
            }
            GwScheme::Https => {
                let sni = ServerName::try_from(ep.host.clone())
                    .map_err(|e| format!("bad SNI '{}': {e}", ep.host))?;
                let tls = build_tls_connector()?
                    .connect(sni, tcp)
                    .await
                    .map_err(|e| format!("tls connect failed: {e}"))?;
                let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
                    .await
                    .map_err(|e| format!("https handshake failed: {e}"))?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                sender
                    .send_request(req)
                    .await
                    .map_err(|e| format!("https request failed: {e}"))
            }
        }
    };
    tokio::time::timeout(REQUEST_TIMEOUT, req_fut)
        .await
        .map_err(|_| format!("request {path_and_query} timed out after {REQUEST_TIMEOUT:?}"))?
}

async fn read_body_bytes(
    resp: http::Response<Incoming>,
) -> Result<(StatusCode, HeaderMap, Bytes), String> {
    let (status, headers) = (resp.status(), resp.headers().clone());
    let mut body = resp.into_body();
    let bytes = tokio::time::timeout(BODY_TIMEOUT, async {
        let mut buf = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|e| format!("read body failed: {e}"))?;
            if let Ok(data) = frame.into_data() {
                if buf.len().saturating_add(data.len()) > MAX_GW_BODY_BYTES {
                    return Err(format!(
                        "gemini-web response body exceeded {MAX_GW_BODY_BYTES} bytes"
                    ));
                }
                buf.extend_from_slice(&data);
            }
        }
        Ok::<_, String>(Bytes::from(buf))
    })
    .await
    .map_err(|_| format!("read body timed out after {BODY_TIMEOUT:?}"))??;
    Ok((status, headers, bytes))
}

fn friendly_tasks_name(id: &str) -> String {
    let stem = id.strip_suffix(":tasks").unwrap_or(id);
    match stem.to_ascii_lowercase().as_str() {
        "carbon" => return "Gemini 4 Carbon (Tasks)".to_string(),
        "neon" => return "Gemini 4 Neon (Tasks)".to_string(),
        "helium" => return "Gemini Helium (Tasks)".to_string(),
        _ => {}
    }
    let mut ch = stem.chars();
    let cap = match ch.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), ch.as_str()),
        None => stem.to_string(),
    };
    format!("Gemini {cap} (Tasks)")
}

fn tasks_model_entry(id: String, name: Option<String>) -> ModelEntry {
    let name = name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| friendly_tasks_name(&id));
    ModelEntry {
        id,
        name,
        family: "gemini-web".into(),
        supported_efforts: Vec::new(),
        quota_group_key: Some("gemini".into()),
        leaving_soon: false,
        provider: ProviderKind::GeminiWebTasks,
        provider_slug: Some("gemini-web".into()),
        provider_source: ProviderSourceKind::Extension,
        default_effort: None,
    }
}

pub fn fallback_tasks_models() -> Vec<ModelEntry> {
    vec![
        tasks_model_entry("carbon:tasks".into(), Some("Gemini 4 Carbon (Tasks)".into())),
        tasks_model_entry("neon:tasks".into(), Some("Gemini 4 Neon (Tasks)".into())),
        tasks_model_entry("helium:tasks".into(), Some("Gemini Helium (Tasks)".into())),
    ]
}

pub async fn fetch_tasks_models(cfg: &GeminiWebConfig) -> Result<Vec<ModelEntry>, String> {
    let ep = parse_and_validate_endpoint(&cfg.effective_server_url())?;
    let resp = tokio::time::timeout(
        MODELS_TIMEOUT,
        send_request(&ep, Method::GET, "/v1/models", &[], None),
    )
    .await
    .map_err(|_| "GET /v1/models timed out after 4s".to_string())??;
    let (status, _, body) = tokio::time::timeout(MODELS_TIMEOUT, read_body_bytes(resp))
        .await
        .map_err(|_| "GET /v1/models body timed out".to_string())??;
    if !status.is_success() {
        return Err(format!("GET /v1/models returned HTTP {status}"));
    }
    let val: Value =
        serde_json::from_slice(&body).map_err(|e| format!("invalid /v1/models JSON: {e}"))?;
    let out: Vec<ModelEntry> = val
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id").and_then(Value::as_str)?;
            id.ends_with(":tasks").then(|| {
                tasks_model_entry(
                    id.into(),
                    item.get("name").and_then(Value::as_str).map(ToOwned::to_owned),
                )
            })
        })
        .collect();
    Ok(if out.is_empty() {
        fallback_tasks_models()
    } else {
        out
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GwChatBinding {
    pub session_id: String,
    pub gw_session_id: String,
    pub active_cid: Option<String>,
    pub last_request_id: Option<String>,
    pub synced_message_count: usize,
    #[serde(default)]
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTasksMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTasksTurn {
    pub reused_session: bool,
    pub gw_session_id: String,
    pub active_cid: Option<String>,
    pub messages: Vec<PlannedTasksMessage>,
    pub outgoing_synced_count: usize,
}

pub fn plan_tasks_turn(
    cfg: &GeminiWebConfig,
    binding: &GwChatBinding,
    history: &[ChatMessage],
    attachments: &[AttachmentPayload],
) -> PlannedTasksTurn {
    let mut messages = Vec::new();
    let reused_session = binding.active_cid.is_some() && binding.synced_message_count <= history.len();
    let active_cid = if reused_session {
        binding.active_cid.clone()
    } else {
        None
    };
    if reused_session {
        let delta: Vec<&str> = history[binding.synced_message_count..]
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| m.text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        if !delta.is_empty() {
            messages.push(PlannedTasksMessage {
                role: "user".into(),
                content: delta.join("\n\n"),
            });
        }
    } else {
        let custom = cfg.custom_prompt.trim();
        if !custom.is_empty() {
            messages.push(PlannedTasksMessage {
                role: "system".into(),
                content: custom.to_string(),
            });
        }
        for m in history {
            match m.role {
                MessageRole::User if !m.text.is_empty() => messages.push(PlannedTasksMessage {
                    role: "user".into(),
                    content: m.text.clone(),
                }),
                MessageRole::Assistant if !m.text.trim().is_empty() => {
                    messages.push(PlannedTasksMessage {
                        role: "assistant".into(),
                        content: m.text.clone(),
                    })
                }
                MessageRole::User
                | MessageRole::Assistant
                | MessageRole::Tool
                | MessageRole::System => {}
            }
        }
    }
    if !attachments.is_empty() {
        let notes = IMAGE_OMITTED_NOTE.repeat(attachments.len());
        if let Some(last) = messages.iter_mut().rev().find(|m| m.role == "user") {
            last.content.push_str(&notes);
        } else {
            messages.push(PlannedTasksMessage {
                role: "user".into(),
                content: notes.trim_start().to_string(),
            });
        }
    }
    PlannedTasksTurn {
        reused_session,
        gw_session_id: binding.gw_session_id.clone(),
        active_cid,
        messages,
        outgoing_synced_count: history.len(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GwStreamMeta {
    pub cid: Option<String>,
    pub request_id: Option<String>,
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GwSseItem {
    Meta(GwStreamMeta),
    Status(GeminiWebStatus),
    Delta {
        text: String,
        thought: Option<String>,
    },
    Error(String),
    Done,
}

#[derive(Debug, Default)]
pub struct GwSseDecoder {
    buf: Vec<u8>,
}

impl GwSseDecoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<GwSseItem> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_GW_BODY_BYTES {
            self.buf.clear();
            return vec![GwSseItem::Error(format!(
                "SSE buffer exceeded {MAX_GW_BODY_BYTES} bytes"
            ))];
        }
        self.buf.extend_from_slice(chunk);
        let mut items = Vec::new();
        while let Some((end, sep)) = find_sse_delimiter(&self.buf) {
            let frame = self.buf[..end].to_vec();
            self.buf.drain(..end + sep);
            parse_sse_frame(&frame, &mut items);
        }
        items
    }

    pub fn finish(&mut self) -> Vec<GwSseItem> {
        let mut items = Vec::new();
        if !self.buf.is_empty() {
            let frame = std::mem::take(&mut self.buf);
            parse_sse_frame(&frame, &mut items);
        }
        items
    }
}

fn find_sse_delimiter(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

fn parse_json_account_u32(val: &Value) -> Option<u32> {
    val.get("account").and_then(|v| {
        v.as_u64()
            .and_then(|a| u32::try_from(a).ok())
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
    })
}

fn parse_gw_stream_meta(val: &Value) -> Option<GwStreamMeta> {
    let cid = val
        .get("cid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let request_id = val
        .get("request_id")
        .or_else(|| val.get("req_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let account = parse_json_account_u32(val).map(|a| a.to_string());
    (cid.is_some() || request_id.is_some() || account.is_some()).then_some(GwStreamMeta {
        cid,
        request_id,
        account,
    })
}

fn parse_sse_frame(raw_frame: &[u8], out: &mut Vec<GwSseItem>) {
    let text = String::from_utf8_lossy(raw_frame);
    let mut data_lines = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(comment) = line.strip_prefix(':') {
            let trimmed = comment.trim();
            if let Some(j) = trimmed.strip_prefix("status")
                && let Ok(val) = serde_json::from_str::<Value>(j.trim())
            {
                if let Some(meta) = parse_gw_stream_meta(&val) {
                    out.push(GwSseItem::Meta(meta));
                }
                if let Some(st) = parse_gw_status(&val) {
                    out.push(GwSseItem::Status(st));
                }
            } else if let Some(j) = trimmed
                .strip_prefix("stream-open")
                .or_else(|| trimmed.strip_prefix("keep-alive"))
                && let Ok(val) = serde_json::from_str::<Value>(j.trim())
                && let Some(meta) = parse_gw_stream_meta(&val)
            {
                out.push(GwSseItem::Meta(meta));
            } else if let Some(err_rest) = trimmed.strip_prefix("error")
                && (err_rest.is_empty()
                    || err_rest.starts_with(char::is_whitespace)
                    || err_rest.starts_with(':'))
            {
                let msg = err_rest.trim_start_matches(':').trim();
                let msg = if msg.is_empty() {
                    "gemini-web SSE error".to_string()
                } else {
                    msg.to_string()
                };
                out.push(GwSseItem::Error(msg));
            }
            continue;
        }
        if let Some(d) = line.strip_prefix("data:") {
            data_lines.push(d.trim_start());
        }
    }
    if data_lines.is_empty() {
        return;
    }
    let payload = data_lines.join("\n");
    if payload == "[DONE]" {
        out.push(GwSseItem::Done);
        return;
    }
    if let Ok(val) = serde_json::from_str::<Value>(&payload)
        && let Some(delta) = val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("delta"))
    {
        let text = delta
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let thought = delta
            .get("reasoning_content")
            .or_else(|| delta.get("thought"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if !text.is_empty() || thought.is_some() {
            out.push(GwSseItem::Delta { text, thought });
        }
    }
}

fn value_u32(val: &Value, k1: &str, k2: &str) -> u32 {
    val.get(k1)
        .or_else(|| val.get(k2))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32
}

pub fn parse_gw_status(val: &Value) -> Option<GeminiWebStatus> {
    const STATUS_KEYS: &[&str] = &[
        "phase",
        "status",
        "subagents",
        "subagents_running",
        "subagentsRunning",
        "subagents_total",
        "subagentsTotal",
        "awaiting_subagents",
        "awaitingSubagents",
        "steps_count",
        "stepsCount",
    ];
    let obj = val.as_object()?;
    if !STATUS_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return None;
    }
    let mut phase = val
        .get("phase")
        .or_else(|| val.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let subagents: Vec<SubagentStatus> = val
        .get("subagents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| {
            let running = s.get("running").and_then(Value::as_bool).unwrap_or(false);
            SubagentStatus {
                cid: s
                    .get("cid")
                    .or_else(|| s.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                title: s
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                running,
                done: s.get("done").and_then(Value::as_bool).unwrap_or(!running),
                steps_count: value_u32(s, "steps_count", "stepsCount"),
            }
        })
        .collect();
    let awaiting_subagents = val
        .get("awaiting_subagents")
        .or_else(|| val.get("awaitingSubagents"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut subagents_running = value_u32(val, "subagents_running", "subagentsRunning");
    if subagents_running == 0 {
        subagents_running = subagents.iter().filter(|s| s.running).count() as u32;
    }
    if (subagents_running > 0 || awaiting_subagents) && (phase.is_empty() || phase == "thinking") {
        phase = "waiting_subagents".to_string();
    }
    Some(GeminiWebStatus {
        phase,
        subagents_running,
        subagents_total: value_u32(val, "subagents_total", "subagentsTotal"),
        steps_count: value_u32(val, "steps_count", "stepsCount"),
        subagents,
    })
}

fn status_needs_polling(st: &GeminiWebStatus) -> bool {
    st.subagents_running > 0
        || matches!(
            st.phase.as_str(),
            "waiting_subagents" | "running" | "pending"
        )
}

fn status_is_settled(val: &Value, st: &GeminiWebStatus) -> bool {
    val.get("done").and_then(Value::as_bool) == Some(true)
        || matches!(
            st.phase.as_str(),
            "completed" | "done" | "idle" | "settled" | "failed"
        )
        || !status_needs_polling(st)
}

pub const MAX_RECOVERY_ANCHOR_AGE_MS: u64 = 30 * 60 * 1000;
pub const RECOVERY_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorRecoveryOutcome {
    Recovered(Vec<ChatMessage>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GwEvent {
    TurnDelta {
        session_id: String,
        message_id: String,
        text_delta: String,
        thought_delta: Option<String>,
    },
    StatusUpdated {
        session_id: String,
        message_id: String,
        status: GeminiWebStatus,
    },
    BindingUpdated {
        session_id: String,
        message_id: String,
        binding: GwChatBinding,
    },
    AnchorUpdated {
        session_id: String,
        message_id: String,
        anchor: Option<ExternalRunAnchor>,
    },
    MessageAppended {
        session_id: String,
        message: ChatMessage,
    },
    TurnCompleted {
        session_id: String,
        message_id: String,
        phase: SessionPhase,
        error: Option<String>,
    },
    Toast {
        session_id: Option<String>,
        severity: ToastSeverity,
        title: String,
        body: String,
    },
}

#[derive(Debug, Clone)]
pub struct GeminiWebEngine {
    pub cfg: GeminiWebConfig,
    pub state_dir: PathBuf,
    base_poll_ms: u64,
}

impl GeminiWebEngine {
    pub fn new(cfg: GeminiWebConfig, state_dir: PathBuf) -> Self {
        Self {
            cfg,
            state_dir,
            base_poll_ms: DEFAULT_BASE_POLL_MS,
        }
    }

    pub fn with_base_poll_ms(mut self, ms: u64) -> Self {
        self.base_poll_ms = ms;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_tasks_turn(
        &self,
        session_id: String,
        message_id: String,
        model_id: String,
        mut binding: GwChatBinding,
        history: &[ChatMessage],
        attachments: &[AttachmentPayload],
        tx: mpsc::UnboundedSender<GwEvent>,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        let ep = match parse_and_validate_endpoint(&self.cfg.effective_server_url()) {
            Ok(ep) => ep,
            Err(e) => {
                emit_done(&tx, session_id, message_id, SessionPhase::Failed, Some(e));
                return;
            }
        };
        let plan = plan_tasks_turn(&self.cfg, &binding, history, attachments);
        let mut req_json = json!({
            "model": model_id,
            "stream": true,
            "messages": plan.messages,
        });
        if !plan.gw_session_id.trim().is_empty() {
            req_json["session_id"] = Value::String(plan.gw_session_id.clone());
        }
        if let Some(ref cid) = plan.active_cid
            && !cid.trim().is_empty()
        {
            req_json["cid"] = Value::String(cid.clone());
        }
        if let Some(acct_num) = binding
            .account
            .as_deref()
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            req_json["account"] = json!(acct_num);
        }
        let body_bytes = match serde_json::to_vec(&req_json) {
            Ok(b) => Bytes::from(b),
            Err(e) => {
                emit_done(
                    &tx,
                    session_id,
                    message_id,
                    SessionPhase::Failed,
                    Some(format!("serialize failed: {e}")),
                );
                return;
            }
        };
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "text/event-stream"),
            ("x-detach-on-disconnect", "1"),
            ("x-session-id", plan.gw_session_id.as_str()),
        ];
        if let Some(ref acct) = binding.account
            && !acct.trim().is_empty()
        {
            headers.push(("x-account", acct.as_str()));
        }
        if let Some(ref cid) = plan.active_cid {
            headers.push(("x-active-cid", cid.as_str()));
        }
        let resp = tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    emit_done(&tx, session_id, message_id, SessionPhase::Aborted, None);
                }
                return;
            }
            res = send_request(&ep, Method::POST, "/v1/chat/completions", &headers, Some(body_bytes)) => match res {
                Ok(r) => r,
                Err(e) => {
                    emit_done(&tx, session_id, message_id, SessionPhase::Failed, Some(e));
                    return;
                }
            }
        };
        if !resp.status().is_success() {
            emit_done(
                &tx,
                session_id,
                message_id,
                SessionPhase::Failed,
                Some(format!("gemini-web returned HTTP {}", resp.status())),
            );
            return;
        }
        let rh = resp.headers().clone();
        let prev_req_id = binding.last_request_id.take();
        let mut changed = prev_req_id.is_some();
        if !plan.reused_session && binding.active_cid.take().is_some() {
            changed = true;
        }
        if let Some(v) = header_str(&rh, "x-request-id") {
            binding.last_request_id = Some(v);
            changed = true;
        }
        if let Some(v) = header_str(&rh, "x-active-cid") {
            binding.active_cid = Some(v);
            changed = true;
        }
        if let Some(v) = header_str(&rh, "x-session-id") {
            binding.gw_session_id = v;
            changed = true;
        }
        if let Some(v) = header_str(&rh, "x-account") {
            binding.account = Some(v);
            changed = true;
        }
        let anchor_started_at_ms = now_ms();
        let turn_index = u32::try_from(history.len()).unwrap_or(u32::MAX);
        let expected_user_turns = history
            .iter()
            .filter(|m| m.role == MessageRole::User && !m.text.trim().is_empty())
            .count();
        let latest_user_text = history
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .map(|m| m.text.as_str())
            .unwrap_or("");
        let turn_ctx = GwTurnCtx {
            session_id: &session_id,
            message_id: &message_id,
            turn_index,
            anchor_started_at_ms,
            reused_session: plan.reused_session,
            expected_user_turns,
            latest_user_text,
            tx: &tx,
        };
        binding.synced_message_count = plan.outgoing_synced_count;
        emit_binding_and_anchor(
            turn_ctx.tx,
            turn_ctx.session_id,
            turn_ctx.message_id,
            &binding,
            turn_ctx.turn_index,
            turn_ctx.anchor_started_at_ms,
            changed || plan.reused_session,
        );
        let frame_idle_timeout = if self.cfg.timeout_ms > 0 {
            Duration::from_millis(self.cfg.timeout_ms.clamp(1_000, 60_000))
        } else {
            SSE_FRAME_IDLE_TIMEOUT
        };
        let mut body = resp.into_body();
        let mut decoder = GwSseDecoder::new();
        let mut last_status = GeminiWebStatus::default();
        let mut streamed_text = String::new();
        let mut streamed_thoughts = String::new();
        let mut total_sse_bytes = 0usize;
        let mut stream_err: Option<String> = None;
        loop {
            tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        emit_done(&tx, session_id, message_id, SessionPhase::Aborted, None);
                        return;
                    }
                }
                frame_res = tokio::time::timeout(frame_idle_timeout, body.frame()) => match frame_res {
                    Err(_) => {
                        emit_done(
                            &tx,
                            session_id,
                            message_id,
                            SessionPhase::Failed,
                            Some(format!("SSE stream idle timed out after {frame_idle_timeout:?}")),
                        );
                        return;
                    }
                    Ok(Some(Ok(frame))) => {
                        if let Ok(data) = frame.into_data() {
                            total_sse_bytes = total_sse_bytes.saturating_add(data.len());
                            if total_sse_bytes > MAX_GW_BODY_BYTES {
                                emit_done(
                                    &tx,
                                    session_id,
                                    message_id,
                                    SessionPhase::Failed,
                                    Some(format!(
                                        "gemini-web SSE stream exceeded {MAX_GW_BODY_BYTES} bytes"
                                    )),
                                );
                                return;
                            }
                            for item in decoder.push(&data) {
                                handle_sse_item(
                                    item,
                                    &turn_ctx,
                                    &mut binding,
                                    &mut last_status,
                                    &mut streamed_text,
                                    &mut streamed_thoughts,
                                    &mut stream_err,
                                );
                                if let Some(err) = stream_err.take() {
                                    emit_done(&tx, session_id, message_id, SessionPhase::Failed, Some(err));
                                    return;
                                }
                            }
                        }
                    }
                    Ok(Some(Err(e))) => {
                        emit_done(
                            &tx,
                            session_id,
                            message_id,
                            SessionPhase::Failed,
                            Some(format!("SSE error: {e}")),
                        );
                        return;
                    }
                    Ok(None) => break,
                }
            }
        }
        for item in decoder.finish() {
            handle_sse_item(
                item,
                &turn_ctx,
                &mut binding,
                &mut last_status,
                &mut streamed_text,
                &mut streamed_thoughts,
                &mut stream_err,
            );
            if let Some(err) = stream_err.take() {
                emit_done(&tx, session_id, message_id, SessionPhase::Failed, Some(err));
                return;
            }
        }
        let should_probe = binding.active_cid.is_some()
            || !binding.gw_session_id.trim().is_empty()
            || (status_needs_polling(&last_status) && binding.last_request_id.is_some());
        if should_probe {
            let stream_state = GwStreamState {
                last_status: &last_status,
                streamed_text: &streamed_text,
                streamed_thoughts: &streamed_thoughts,
            };
            self.settle_post_sse(&ep, &turn_ctx, &mut binding, &stream_state, &mut cancel_rx)
                .await;
        } else {
            emit_done(&tx, session_id, message_id, SessionPhase::Idle, None);
        }
    }

    async fn settle_post_sse(
        &self,
        ep: &GwEndpoint,
        turn_ctx: &GwTurnCtx<'_>,
        binding: &mut GwChatBinding,
        stream_state: &GwStreamState<'_>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) {
        let session_id = turn_ctx.session_id;
        let message_id = turn_ctx.message_id;
        let tx = turn_ctx.tx;
        let last_status = stream_state.last_status;
        let streamed_text = stream_state.streamed_text;
        let streamed_thoughts = stream_state.streamed_thoughts;
        let mut use_requests_fallback =
            binding.active_cid.is_none() && binding.gw_session_id.trim().is_empty();
        let mut was_remote_running = status_needs_polling(last_status);
        let deadline = Duration::from_millis(if self.cfg.timeout_ms > 0 {
            self.cfg.timeout_ms.max(5_000)
        } else {
            agy_protocol::config_dto::GEMINI_WEB_DEFAULT_TIMEOUT_MS
        });
        let started = Instant::now();
        let mut backoff_ms = self.base_poll_ms;
        let mut errs = 0u32;
        let mut initial_probe = true;
        let mut sleep_before_next = false;

        loop {
            if sleep_before_next {
                if started.elapsed() >= deadline {
                    let _ = tx.send(GwEvent::Toast {
                        session_id: Some(session_id.into()),
                        severity: ToastSeverity::Warning,
                        title: "Gemini Web background task timed out".into(),
                        body: format!("Stopped polling after {}ms", deadline.as_millis()),
                    });
                    emit_done(
                        tx,
                        session_id.into(),
                        message_id.into(),
                        SessionPhase::Failed,
                        Some("poll timed out".into()),
                    );
                    return;
                }
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            emit_done(tx, session_id.into(), message_id.into(), SessionPhase::Aborted, None);
                            return;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
            }
            let cur_initial = initial_probe;
            initial_probe = false;
            sleep_before_next = true;

            let acct_u32 = binding
                .account
                .as_deref()
                .and_then(|s| s.trim().parse::<u32>().ok());
            let poll_path = if use_requests_fallback {
                let Some(ref req_id) = binding.last_request_id else {
                    emit_done(tx, session_id.into(), message_id.into(), SessionPhase::Idle, None);
                    return;
                };
                format!("/v1/requests/{}", encode_url_component(req_id))
            } else if let Some(ref cid) = binding.active_cid {
                let mut p = format!("/v1/chats/status?cid={}", encode_url_component(cid));
                if let Some(a) = acct_u32 {
                    p.push_str(&format!("&account={a}"));
                }
                p
            } else {
                let mut p = format!(
                    "/v1/chats/status?session_id={}",
                    encode_url_component(binding.gw_session_id.trim())
                );
                if let Some(a) = acct_u32 {
                    p.push_str(&format!("&account={a}"));
                }
                p
            };

            let mut poll_headers = Vec::new();
            if let Some(ref acct) = binding.account
                && !acct.trim().is_empty()
            {
                poll_headers.push(("x-account", acct.as_str()));
            }
            let res = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        emit_done(tx, session_id.into(), message_id.into(), SessionPhase::Aborted, None);
                        return;
                    }
                    continue;
                }
                r = async {
                    match send_request(ep, Method::GET, &poll_path, &poll_headers, None).await {
                        Ok(resp) => read_body_bytes(resp).await,
                        Err(e) => Err(e),
                    }
                } => r,
            };
            let err_msg = match res {
                Ok((status, _, body)) if status.is_success() => {
                    match serde_json::from_slice::<Value>(&body) {
                        Ok(val) if val.is_object() => {
                            errs = 0;
                            backoff_ms = self.base_poll_ms;
                            if let Some(meta) = parse_gw_stream_meta(&val) {
                                apply_stream_meta_to_binding(meta, turn_ctx, binding);
                            }
                            let parsed_st = parse_gw_status(&val);
                            let st = parsed_st.clone().unwrap_or_default();
                            let remote_failed = val.get("failed").and_then(Value::as_bool)
                                == Some(true)
                                || matches!(st.phase.as_str(), "error" | "failed")
                                || val.get("state").and_then(Value::as_str) == Some("error");
                            if remote_failed {
                                let err = val
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Gemini Web background task failed")
                                    .to_string();
                                emit_done(
                                    tx,
                                    session_id.into(),
                                    message_id.into(),
                                    SessionPhase::Failed,
                                    Some(err),
                                );
                                return;
                            }
                            let has_pending_action = val.get("pending_action").is_some_and(|v| {
                                v.is_object()
                                    || v.as_bool() == Some(true)
                                    || v.as_str().is_some_and(|s| !s.trim().is_empty())
                            });
                            let still_running = if has_pending_action {
                                false
                            } else if let Some(r) = val.get("running").and_then(Value::as_bool) {
                                r
                            } else {
                                !status_is_settled(&val, &st)
                            };
                            if still_running {
                                was_remote_running = true;
                                if let Some(st_to_emit) = parsed_st {
                                    let _ = tx.send(GwEvent::StatusUpdated {
                                        session_id: session_id.into(),
                                        message_id: message_id.into(),
                                        status: st_to_emit,
                                    });
                                }
                                continue;
                            }
                            if was_remote_running && let Some(st_to_emit) = parsed_st {
                                let _ = tx.send(GwEvent::StatusUpdated {
                                    session_id: session_id.into(),
                                    message_id: message_id.into(),
                                    status: st_to_emit,
                                });
                            }
                            let remote_latest_len = val
                                .get("latest_text_len")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as usize;
                            let should_harvest = binding.active_cid.is_some()
                                && (was_remote_running
                                    || streamed_text.trim().is_empty()
                                    || remote_latest_len > streamed_text.chars().count()
                                    || has_pending_action);
                            let mut body_txt = binding
                                .active_cid
                                .clone()
                                .unwrap_or_else(|| session_id.into());
                            if should_harvest
                                && let Some(title) = self
                                    .harvest_post_sse(
                                        turn_ctx,
                                        binding,
                                        streamed_text,
                                        streamed_thoughts,
                                        cancel_rx,
                                    )
                                    .await
                            {
                                body_txt = title;
                            }
                            if *cancel_rx.borrow() {
                                emit_done(
                                    tx,
                                    session_id.into(),
                                    message_id.into(),
                                    SessionPhase::Aborted,
                                    None,
                                );
                                return;
                            }
                            if was_remote_running {
                                let _ = tx.send(GwEvent::Toast {
                                    session_id: Some(session_id.into()),
                                    severity: ToastSeverity::Success,
                                    title: "Gemini Web background task finished".into(),
                                    body: body_txt,
                                });
                            }
                            emit_done(
                                tx,
                                session_id.into(),
                                message_id.into(),
                                SessionPhase::Idle,
                                None,
                            );
                            return;
                        }
                        Ok(_) => "invalid status JSON: expected object".to_string(),
                        Err(e) => format!("invalid status JSON: {e}"),
                    }
                }
                Ok((
                    StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED,
                    _,
                    _,
                )) if cur_initial || !use_requests_fallback => {
                    if !use_requests_fallback
                        && was_remote_running
                        && binding.last_request_id.is_some()
                    {
                        use_requests_fallback = true;
                        sleep_before_next = false;
                        continue;
                    }
                    if cur_initial && !was_remote_running {
                        if streamed_text.trim().is_empty() && binding.active_cid.is_some() {
                            let _ = self
                                .harvest_post_sse(
                                    turn_ctx,
                                    binding,
                                    streamed_text,
                                    streamed_thoughts,
                                    cancel_rx,
                                )
                                .await;
                        }
                        emit_done(
                            tx,
                            session_id.into(),
                            message_id.into(),
                            if *cancel_rx.borrow() {
                                SessionPhase::Aborted
                            } else {
                                SessionPhase::Idle
                            },
                            None,
                        );
                        return;
                    }
                    "HTTP 404".to_string()
                }
                Ok((s, _, _)) => format!("HTTP {s}"),
                Err(e) => e,
            };

            errs += 1;
            if errs >= MAX_CONSECUTIVE_POLL_ERRORS {
                let _ = tx.send(GwEvent::Toast {
                    session_id: Some(session_id.into()),
                    severity: ToastSeverity::Warning,
                    title: "Gemini Web status polling stopped".into(),
                    body: err_msg.clone(),
                });
                if !was_remote_running && !streamed_text.trim().is_empty() {
                    emit_done(
                        tx,
                        session_id.into(),
                        message_id.into(),
                        SessionPhase::Idle,
                        None,
                    );
                } else {
                    emit_done(
                        tx,
                        session_id.into(),
                        message_id.into(),
                        SessionPhase::Failed,
                        Some(err_msg),
                    );
                }
                return;
            }
            backoff_ms = (backoff_ms * 2).min(MAX_POLL_BACKOFF_MS);
        }
    }

    async fn harvest_post_sse(
        &self,
        turn_ctx: &GwTurnCtx<'_>,
        binding: &mut GwChatBinding,
        streamed_text: &str,
        streamed_thoughts: &str,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Option<String> {
        let cid = binding.active_cid.clone()?;
        let acct_u32 = binding
            .account
            .as_deref()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let fetched = tokio::select! {
            _ = cancel_rx.changed() => return None,
            res = fetch_web_chat_messages_live_for_account(&self.cfg, &cid, acct_u32) => res,
        };
        let Ok((title, msgs, resolved_acct)) = fetched else {
            return None;
        };
        if binding.account.is_none()
            && let Some(a) = resolved_acct
        {
            binding.account = Some(a.to_string());
            let _ = turn_ctx.tx.send(GwEvent::BindingUpdated {
                session_id: turn_ctx.session_id.into(),
                message_id: turn_ctx.message_id.into(),
                binding: binding.clone(),
            });
        }
        let (text_delta, thought_delta) = compute_post_sse_harvest_delta(
            streamed_text,
            streamed_thoughts,
            &msgs,
            turn_ctx.reused_session,
            turn_ctx.expected_user_turns,
            turn_ctx.latest_user_text,
        );
        if !text_delta.is_empty() || thought_delta.is_some() {
            let _ = turn_ctx.tx.send(GwEvent::TurnDelta {
                session_id: turn_ctx.session_id.into(),
                message_id: turn_ctx.message_id.into(),
                text_delta,
                thought_delta,
            });
        }
        (!title.trim().is_empty()).then_some(title)
    }
}

struct GwStreamState<'a> {
    last_status: &'a GeminiWebStatus,
    streamed_text: &'a str,
    streamed_thoughts: &'a str,
}

struct GwTurnCtx<'a> {
    session_id: &'a str,
    message_id: &'a str,
    turn_index: u32,
    anchor_started_at_ms: u64,
    reused_session: bool,
    expected_user_turns: usize,
    latest_user_text: &'a str,
    tx: &'a mpsc::UnboundedSender<GwEvent>,
}

fn normalize_ws(s: &str) -> String {
    let cleaned = s.replace(IMAGE_OMITTED_NOTE.trim(), " ");
    cleaned
        .lines()
        .filter(|line| !line.trim_start().starts_with("[attached:"))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

fn compute_single_field_harvest_delta(
    streamed: &str,
    combined: &str,
    later_parts: &[&str],
) -> String {
    if combined.trim().is_empty() {
        return String::new();
    }
    if streamed.is_empty() {
        return combined.to_string();
    }
    if let Some(rest) = combined.strip_prefix(streamed) {
        return rest.to_string();
    }
    let trimmed_end = streamed.trim_end();
    if !trimmed_end.is_empty()
        && let Some(rest) = combined.strip_prefix(trimmed_end)
    {
        return rest.to_string();
    }
    if combined.trim() == streamed.trim() {
        return String::new();
    }
    if !later_parts.is_empty() {
        let extra: Vec<&str> = later_parts
            .iter()
            .copied()
            .filter(|p| !p.trim().is_empty() && !streamed.contains(p.trim()))
            .collect();
        if !extra.is_empty() {
            let sep = if streamed.ends_with('\n') { "\n" } else { "\n\n" };
            return format!("{sep}{}", extra.join("\n\n"));
        }
    }
    String::new()
}

pub(crate) fn compute_post_sse_harvest_delta(
    streamed_text: &str,
    streamed_thoughts: &str,
    remote_msgs: &[ChatMessage],
    reused_session: bool,
    expected_user_turns: usize,
    latest_user_text: &str,
) -> (String, Option<String>) {
    let remote_users: Vec<&ChatMessage> = remote_msgs
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .collect();
    if reused_session {
        let Some(last_remote_user) = remote_users.last() else {
            return (String::new(), None);
        };
        let expected_norm = normalize_ws(latest_user_text);
        let remote_last_norm = normalize_ws(&last_remote_user.text);
        let count_ok = remote_users.len() >= expected_user_turns || remote_msgs.len() >= 500;
        let text_ok = expected_norm.is_empty()
            || remote_last_norm.contains(&expected_norm)
            || expected_norm.contains(&remote_last_norm);
        if !count_ok || !text_ok {
            return (String::new(), None);
        }
    } else if !remote_users.is_empty()
        && !latest_user_text.trim().is_empty()
        && expected_user_turns > remote_users.len()
    {
        return (String::new(), None);
    }

    let start_idx = remote_msgs
        .iter()
        .rposition(|m| m.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    let reply_turns: Vec<&ChatMessage> = remote_msgs[start_idx..]
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    if reply_turns.is_empty() {
        return (String::new(), None);
    }
    let combined_text = reply_turns
        .iter()
        .map(|m| m.text.as_str())
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let combined_thoughts = reply_turns
        .iter()
        .filter_map(|m| m.thought.as_deref())
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let later = reply_turns.get(1..).unwrap_or(&[]);
    let later_texts: Vec<&str> = later.iter().map(|m| m.text.as_str()).collect();
    let later_thoughts: Vec<&str> = later.iter().filter_map(|m| m.thought.as_deref()).collect();
    let text_delta = compute_single_field_harvest_delta(streamed_text, &combined_text, &later_texts);
    let text_delta = if text_delta.trim().is_empty() {
        String::new()
    } else {
        text_delta
    };
    let thought_delta = {
        let d = compute_single_field_harvest_delta(
            streamed_thoughts,
            &combined_thoughts,
            &later_thoughts,
        );
        (!d.trim().is_empty()).then_some(d)
    };
    (text_delta, thought_delta)
}

pub fn coalesce_consecutive_assistant_messages(msgs: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(msgs.len());
    for msg in msgs {
        if msg.role == MessageRole::Assistant
            && let Some(prev) = out.last_mut().filter(|p| p.role == MessageRole::Assistant)
        {
            if !msg.text.trim().is_empty() {
                if prev.text.trim().is_empty() {
                    prev.text = msg.text;
                } else {
                    prev.text.push_str("\n\n");
                    prev.text.push_str(&msg.text);
                }
            }
            if let Some(th) = msg.thought.filter(|s| !s.trim().is_empty()) {
                match prev.thought {
                    None => prev.thought = Some(th),
                    Some(ref mut existing) if existing.trim().is_empty() => *existing = th,
                    Some(ref mut existing) => {
                        existing.push_str("\n\n");
                        existing.push_str(&th);
                    }
                }
            }
            prev.is_recovered = prev.is_recovered || msg.is_recovered;
            continue;
        }
        out.push(msg);
    }
    out
}

fn emit_binding_and_anchor(
    tx: &mpsc::UnboundedSender<GwEvent>,
    session_id: &str,
    message_id: &str,
    binding: &GwChatBinding,
    turn_index: u32,
    anchor_started_at_ms: u64,
    emit_binding: bool,
) {
    if emit_binding {
        let _ = tx.send(GwEvent::BindingUpdated {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            binding: binding.clone(),
        });
    }
    if let Some(ref cid) = binding.active_cid {
        let _ = tx.send(GwEvent::AnchorUpdated {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            anchor: Some(ExternalRunAnchor {
                version: 1,
                provider_chat_id: cid.clone(),
                request_id: binding.last_request_id.clone(),
                turn_index,
                started_at_ms: anchor_started_at_ms,
            }),
        });
    }
}

fn apply_stream_meta_to_binding(
    meta: GwStreamMeta,
    turn_ctx: &GwTurnCtx<'_>,
    binding: &mut GwChatBinding,
) {
    let mut changed = false;
    if let Some(cid) = meta.cid
        && binding.active_cid.as_deref() != Some(cid.as_str())
    {
        binding.active_cid = Some(cid);
        changed = true;
    }
    if let Some(req_id) = meta.request_id
        && binding.last_request_id.as_deref() != Some(req_id.as_str())
    {
        binding.last_request_id = Some(req_id);
        changed = true;
    }
    if let Some(acct) = meta.account
        && binding.account.as_deref() != Some(acct.as_str())
    {
        binding.account = Some(acct);
        changed = true;
    }
    if changed {
        emit_binding_and_anchor(
            turn_ctx.tx,
            turn_ctx.session_id,
            turn_ctx.message_id,
            binding,
            turn_ctx.turn_index,
            turn_ctx.anchor_started_at_ms,
            true,
        );
    }
}

fn emit_done(
    tx: &mpsc::UnboundedSender<GwEvent>,
    session_id: String,
    message_id: String,
    phase: SessionPhase,
    error: Option<String>,
) {
    let _ = tx.send(GwEvent::TurnCompleted {
        session_id,
        message_id,
        phase,
        error,
    });
}

fn handle_sse_item(
    item: GwSseItem,
    turn_ctx: &GwTurnCtx<'_>,
    binding: &mut GwChatBinding,
    last_status: &mut GeminiWebStatus,
    streamed_text: &mut String,
    streamed_thoughts: &mut String,
    stream_err: &mut Option<String>,
) {
    match item {
        GwSseItem::Meta(meta) => {
            apply_stream_meta_to_binding(meta, turn_ctx, binding);
        }
        GwSseItem::Status(st) => {
            *last_status = st.clone();
            let _ = turn_ctx.tx.send(GwEvent::StatusUpdated {
                session_id: turn_ctx.session_id.into(),
                message_id: turn_ctx.message_id.into(),
                status: st,
            });
        }
        GwSseItem::Delta { text, thought } => {
            if !text.is_empty() {
                streamed_text.push_str(&text);
            }
            if let Some(ref th) = thought {
                streamed_thoughts.push_str(th);
            }
            let _ = turn_ctx.tx.send(GwEvent::TurnDelta {
                session_id: turn_ctx.session_id.into(),
                message_id: turn_ctx.message_id.into(),
                text_delta: text,
                thought_delta: thought,
            });
        }
        GwSseItem::Error(msg) => {
            *stream_err = Some(msg);
        }
        GwSseItem::Done => {}
    }
}

fn header_str(h: &HeaderMap, k: &str) -> Option<String> {
    h.get(k)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const WEB_CHATS_FETCH_LIMIT: usize = 1000;

fn parse_timestamp_ms(item: &Value) -> u64 {
    if let Some(v) = item.get("updated_at_ms").or_else(|| item.get("updatedAtMs")) {
        if let Some(u) = v.as_u64()
            && u > 0
        {
            return u;
        }
        if let Some(f) = v.as_f64()
            && f.is_finite()
            && f > 0.0
        {
            return f.round() as u64;
        }
    }
    if let Some(f) = item
        .get("timestamp")
        .or_else(|| item.get("synced_at"))
        .and_then(Value::as_f64)
        && f.is_finite()
        && f > 0.0
    {
        return if f < 10_000_000_000.0 {
            (f * 1000.0).round() as u64
        } else {
            f.round() as u64
        };
    }
    0
}

fn parse_web_chats_json(val: &Value) -> Vec<WebChatImportEntry> {
    let envelope_account = parse_json_account_u32(val);
    let arr = val
        .get("chats")
        .or_else(|| val.get("data"))
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    arr.into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item
                .get("id")
                .or_else(|| item.get("cid"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let model_hint = item
                .get("model_hint")
                .or_else(|| item.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let is_pinned = item
                .get("is_pinned")
                .or_else(|| item.get("isPinned"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let account = parse_json_account_u32(item).or(envelope_account);
            Some(WebChatImportEntry {
                id: id.into(),
                title: title.into(),
                model_hint,
                updated_at_ms: parse_timestamp_ms(item),
                is_pinned,
                account,
            })
        })
        .collect()
}

fn sort_and_dedup_web_chats(
    primary: Vec<WebChatImportEntry>,
    secondary: Vec<WebChatImportEntry>,
) -> Vec<WebChatImportEntry> {
    use std::collections::HashSet;
    let mut seen_exact: HashSet<(Option<u32>, String)> = HashSet::new();
    let mut seen_with_acct: HashSet<String> = HashSet::new();
    let mut seen_without_acct: HashSet<String> = HashSet::new();
    let mut merged: Vec<WebChatImportEntry> = Vec::with_capacity(primary.len() + secondary.len());

    for entry in primary {
        let key = (entry.account, entry.id.clone());
        if seen_exact.insert(key) {
            if entry.account.is_some() {
                seen_with_acct.insert(entry.id.clone());
            } else {
                seen_without_acct.insert(entry.id.clone());
            }
            merged.push(entry);
        }
    }
    for entry in secondary {
        let key = (entry.account, entry.id.clone());
        if seen_exact.contains(&key) {
            continue;
        }
        if entry.account.is_none() && seen_with_acct.contains(&entry.id) {
            continue;
        }
        if entry.account.is_some() && seen_without_acct.contains(&entry.id) {
            continue;
        }
        seen_exact.insert(key);
        if entry.account.is_some() {
            seen_with_acct.insert(entry.id.clone());
        } else {
            seen_without_acct.insert(entry.id.clone());
        }
        merged.push(entry);
    }

    merged.sort_by(|a, b| {
        b.is_pinned
            .cmp(&a.is_pinned)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

async fn fetch_chats_endpoint(
    ep: &GwEndpoint,
    cached: bool,
) -> Result<Vec<WebChatImportEntry>, String> {
    let path = if cached {
        format!("/v1/chats?limit={WEB_CHATS_FETCH_LIMIT}&all_accounts=true&cached=true")
    } else {
        format!("/v1/chats?limit={WEB_CHATS_FETCH_LIMIT}&all_accounts=true")
    };
    let (status, _, body) =
        read_body_bytes(send_request(ep, Method::GET, &path, &[], None).await?).await?;
    if !status.is_success() {
        return Err(format!("GET {path} returned HTTP {status}"));
    }
    let val: Value =
        serde_json::from_slice(&body).map_err(|e| format!("invalid {path} JSON: {e}"))?;
    Ok(parse_web_chats_json(&val))
}

pub async fn list_web_chats_with_refresh(
    cfg: &GeminiWebConfig,
    refresh: bool,
) -> Result<Vec<WebChatImportEntry>, String> {
    let ep = parse_and_validate_endpoint(&cfg.effective_server_url())?;
    if !refresh {
        match fetch_chats_endpoint(&ep, true).await {
            Ok(cached) if !cached.is_empty() => {
                return Ok(sort_and_dedup_web_chats(cached, Vec::new()));
            }
            Err(err) if err.contains("exceeded") => return Err(err),
            _ => {}
        }
        let live = fetch_chats_endpoint(&ep, false).await?;
        return Ok(sort_and_dedup_web_chats(live, Vec::new()));
    }

    match fetch_chats_endpoint(&ep, false).await {
        Ok(live) => {
            let cached = fetch_chats_endpoint(&ep, true).await.unwrap_or_default();
            Ok(sort_and_dedup_web_chats(live, cached))
        }
        Err(live_err) if live_err.contains("exceeded") => Err(live_err),
        Err(live_err) => match fetch_chats_endpoint(&ep, true).await {
            Ok(cached) => Ok(sort_and_dedup_web_chats(cached, Vec::new())),
            Err(cache_err) if cache_err.contains("exceeded") => Err(cache_err),
            Err(_) => Err(live_err),
        },
    }
}

pub async fn list_web_chats(cfg: &GeminiWebConfig) -> Result<Vec<WebChatImportEntry>, String> {
    list_web_chats_with_refresh(cfg, false).await
}

fn parse_web_chat_messages_json(
    val: &Value,
    cid: &str,
    fallback_account: Option<u32>,
) -> (String, Vec<ChatMessage>, Option<u32>) {
    let title = val.get("title").and_then(Value::as_str).unwrap_or("").into();
    let resolved_account = parse_json_account_u32(val).or(fallback_account);
    let is_recovered = val
        .get("is_recovered")
        .or_else(|| val.get("recovered"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let msgs = val
        .get("messages")
        .or_else(|| val.get("turns"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, m)| {
            let role = match m.get("role").and_then(Value::as_str).unwrap_or("assistant") {
                "user" => MessageRole::User,
                "system" => MessageRole::System,
                "tool" => MessageRole::Tool,
                _ => MessageRole::Assistant,
            };
            ChatMessage {
                id: m
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("{cid}-{i}")),
                role,
                text: m
                    .get("content")
                    .or_else(|| m.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                thought: m
                    .get("thought")
                    .or_else(|| m.get("thoughts"))
                    .or_else(|| m.get("reasoning_content"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                created_at_ms: m
                    .get("created_at_ms")
                    .or_else(|| m.get("createdAtMs"))
                    .and_then(Value::as_u64)
                    .unwrap_or_else(now_ms),
                tool_calls: Vec::new(),
                is_recovered,
                telemetry: None,
            }
        })
        .collect();
    (title, msgs, resolved_account)
}

async fn fetch_web_chat_messages_inner(
    cfg: &GeminiWebConfig,
    cid: &str,
    account: Option<u32>,
    allow_cached_fallback: bool,
) -> Result<(String, Vec<ChatMessage>, Option<u32>), String> {
    let ep = parse_and_validate_endpoint(&cfg.effective_server_url())?;
    let encoded_cid = encode_url_component(cid);
    let mut base_path = format!("/v1/chats/{encoded_cid}?limit=500");
    if let Some(acct) = account {
        base_path.push_str(&format!("&account={acct}"));
    }
    let live_res = match send_request(&ep, Method::GET, &base_path, &[], None).await {
        Ok(resp) => match read_body_bytes(resp).await {
            Ok((status, _, body)) if status.is_success() => Ok(body),
            Ok((status, _, _)) => Err(format!("GET {base_path} returned HTTP {status}")),
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    };
    let body = match live_res {
        Ok(b) => b,
        Err(err) if err.contains("exceeded") || !allow_cached_fallback => return Err(err),
        Err(live_err) => {
            let cached_path = format!("{base_path}&cached=true");
            let (status, _, cached_body) =
                read_body_bytes(send_request(&ep, Method::GET, &cached_path, &[], None).await?)
                    .await
                    .map_err(|e| if e.contains("exceeded") { e } else { live_err.clone() })?;
            if !status.is_success() {
                return Err(live_err);
            }
            cached_body
        }
    };
    let val: Value =
        serde_json::from_slice(&body).map_err(|e| format!("invalid {base_path} JSON: {e}"))?;
    Ok(parse_web_chat_messages_json(&val, cid, account))
}

pub async fn fetch_web_chat_messages_live_for_account(
    cfg: &GeminiWebConfig,
    cid: &str,
    account: Option<u32>,
) -> Result<(String, Vec<ChatMessage>, Option<u32>), String> {
    fetch_web_chat_messages_inner(cfg, cid, account, false).await
}

pub async fn fetch_web_chat_messages_for_account(
    cfg: &GeminiWebConfig,
    cid: &str,
    account: Option<u32>,
) -> Result<(String, Vec<ChatMessage>, Option<u32>), String> {
    fetch_web_chat_messages_inner(cfg, cid, account, true).await
}

pub async fn fetch_web_chat_messages(
    cfg: &GeminiWebConfig,
    cid: &str,
) -> Result<(String, Vec<ChatMessage>), String> {
    let (title, msgs, _) = fetch_web_chat_messages_for_account(cfg, cid, None).await?;
    Ok((title, msgs))
}

pub async fn put_remote_session_binding(
    cfg: &GeminiWebConfig,
    gw_session_id: &str,
    cid: &str,
) -> Result<(), String> {
    let ep = parse_and_validate_endpoint(&cfg.effective_server_url())?;
    let path = format!("/v1/sessions/{}", encode_url_component(gw_session_id));
    let body = Bytes::from(
        serde_json::to_vec(&json!({ "mode": "tasks", "cid": cid }))
            .map_err(|e| format!("serialize failed: {e}"))?,
    );
    let (status, _, _) = read_body_bytes(
        send_request(
            &ep,
            Method::PUT,
            &path,
            &[("content-type", "application/json")],
            Some(body),
        )
        .await?,
    )
    .await?;
    if !status.is_success() {
        return Err(format!("PUT {path} returned HTTP {status}"));
    }
    Ok(())
}

pub async fn delete_remote_session_binding(
    cfg: &GeminiWebConfig,
    gw_session_id: &str,
) -> Result<(), String> {
    let ep = parse_and_validate_endpoint(&cfg.effective_server_url())?;
    let path = format!("/v1/sessions/{}", encode_url_component(gw_session_id));
    let (status, _, _) =
        read_body_bytes(send_request(&ep, Method::DELETE, &path, &[], None).await?).await?;
    if !status.is_success() && status != StatusCode::NOT_FOUND {
        return Err(format!("DELETE {path} returned HTTP {status}"));
    }
    Ok(())
}

pub async fn reconcile_external_run_anchor(
    cfg: &GeminiWebConfig,
    anchor: &ExternalRunAnchor,
    local_messages: &[ChatMessage],
    now_ms_val: u64,
) -> AnchorRecoveryOutcome {
    reconcile_external_run_anchor_for_account(cfg, anchor, None, local_messages, now_ms_val).await
}

pub async fn reconcile_external_run_anchor_for_account(
    cfg: &GeminiWebConfig,
    anchor: &ExternalRunAnchor,
    account: Option<u32>,
    local_messages: &[ChatMessage],
    now_ms_val: u64,
) -> AnchorRecoveryOutcome {
    if now_ms_val.saturating_sub(anchor.started_at_ms) >= MAX_RECOVERY_ANCHOR_AGE_MS {
        return AnchorRecoveryOutcome::Failed(
            "Gemini Web run anchor expired (>30 min)".to_string(),
        );
    }
    let ep = match parse_and_validate_endpoint(&cfg.effective_server_url()) {
        Ok(ep) => ep,
        Err(e) => return AnchorRecoveryOutcome::Failed(e),
    };

    let fut = async {
        // 1. Check chat transcript first.
        if !anchor.provider_chat_id.trim().is_empty()
            && let Ok((_, remote_msgs, _)) =
                fetch_web_chat_messages_for_account(cfg, &anchor.provider_chat_id, account).await
        {
            let mut recovered = Vec::new();
            for mut m in coalesce_consecutive_assistant_messages(remote_msgs) {
                if m.role != MessageRole::Assistant || m.text.trim().is_empty() {
                    continue;
                }
                let already_id = local_messages.iter().any(|lm| lm.id == m.id);
                let already_text = local_messages.iter().any(|lm| {
                    lm.role == MessageRole::Assistant
                        && !lm.text.trim().is_empty()
                        && lm.text.trim() == m.text.trim()
                });
                if !already_id && !already_text {
                    m.is_recovered = true;
                    recovered.push(m);
                }
            }
            if !recovered.is_empty() {
                return AnchorRecoveryOutcome::Recovered(recovered);
            }
        }

        // 2. Fall back to request tracker.
        if let Some(ref req_id) = anchor.request_id
            && !req_id.trim().is_empty()
        {
            let path = format!("/v1/requests/{}", encode_url_component(req_id));
            let acct_str = account.map(|a| a.to_string());
            let mut headers = Vec::new();
            if let Some(ref s) = acct_str {
                headers.push(("x-account", s.as_str()));
            }
            if let Ok(resp) = send_request(&ep, Method::GET, &path, &headers, None).await
                && let Ok((status, _, body)) = read_body_bytes(resp).await
                && status.is_success()
                && let Ok(val) = serde_json::from_slice::<Value>(&body)
            {
                let text = val
                    .get("text")
                    .or_else(|| val.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let st = parse_gw_status(&val).unwrap_or_default();
                if !text.is_empty() && status_is_settled(&val, &st) {
                    let already_text = local_messages.iter().any(|lm| {
                        lm.role == MessageRole::Assistant
                            && !lm.text.trim().is_empty()
                            && lm.text.trim() == text
                    });
                    if !already_text {
                        return AnchorRecoveryOutcome::Recovered(vec![ChatMessage {
                            id: format!(
                                "rec-{}-{}",
                                anchor.provider_chat_id, anchor.turn_index
                            ),
                            role: MessageRole::Assistant,
                            text: text.to_string(),
                            thought: val
                                .get("thoughts")
                                .or_else(|| val.get("reasoning_content"))
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            created_at_ms: now_ms_val,
                            tool_calls: Vec::new(),
                            is_recovered: true,
                            telemetry: None,
                        }]);
                    }
                }
            }
        }

        AnchorRecoveryOutcome::Failed(
            "Could not recover Gemini Web output after hub restart".to_string(),
        )
    };

    match tokio::time::timeout(RECOVERY_CHECK_TIMEOUT, fut).await {
        Ok(outcome) => outcome,
        Err(_) => AnchorRecoveryOutcome::Failed(
            "Gemini Web recovery check timed out after 2s".to_string(),
        ),
    }
}

pub fn load_chat_bindings(state_dir: &Path) -> BTreeMap<String, GwChatBinding> {
    let path = state_dir.join(BINDINGS_FILENAME);
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

static BINDINGS_SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static BINDINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn save_chat_bindings_0600(
    state_dir: &Path,
    map: &BTreeMap<String, GwChatBinding>,
) -> io::Result<()> {
    let _guard = BINDINGS_SAVE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(state_dir)?;
    let _ = fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700));
    let path = state_dir.join(BINDINGS_FILENAME);
    let seq = BINDINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let mut payload = serde_json::to_vec_pretty(map).map_err(io::Error::other)?;
    payload.push(b'\n');
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&payload)?;
    f.sync_all()?;
    drop(f);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Path as AxumPath;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn endpoint_rejects_non_loopback_plain_http_and_allows_https() {
        assert!(parse_and_validate_endpoint("http://127.0.0.1:8787").is_ok());
        assert!(parse_and_validate_endpoint("http://localhost:8787").is_ok());
        assert!(parse_and_validate_endpoint("http://[::1]:8787").is_ok());
        assert!(parse_and_validate_endpoint("https://gw.tailnet.ts.net").is_ok());
        assert!(parse_and_validate_endpoint("http://100.64.0.5:8787").is_err());
        assert!(parse_and_validate_endpoint("http://example.com:8787").is_err());
    }

    #[test]
    fn sse_decoder_preserves_split_multibyte_utf8_and_status_comments() {
        let frame = concat!(
            ": status {\"phase\":\"waiting_subagents\",\"subagents_running\":2,\"subagents_total\":3,\"steps_count\":4}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"考\",\"content\":\"🦀漢字\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let bytes = frame.as_bytes();
        let mut dec = GwSseDecoder::new();
        let mut items = Vec::new();
        // Split 1 byte at a time across every multi-byte emoji and CJK codepoint!
        for b in bytes {
            items.extend(dec.push(std::slice::from_ref(b)));
        }
        items.extend(dec.finish());
        assert_eq!(items.len(), 3);
        assert!(matches!(
            &items[0],
            GwSseItem::Status(st) if st.subagents_running == 2 && st.subagents_total == 3
        ));
        assert_eq!(
            items[1],
            GwSseItem::Delta {
                text: "🦀漢字".into(),
                thought: Some("考".into()),
            }
        );
        assert_eq!(items[2], GwSseItem::Done);
    }

    #[tokio::test]
    async fn live_mock_geminiweb2api_streaming_and_subagent_poller() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_c = polls.clone();

        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({
                        "data": [
                            {"id": "carbon:tasks", "name": "Gemini Carbon (Web Tasks)"},
                            {"id": "regular-flash", "name": "Ignore Me"}
                        ]
                    }))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get("x-detach-on-disconnect")
                            .and_then(|v| v.to_str().ok()),
                        Some("1")
                    );
                    let sse = concat!(
                        ": status {\"phase\":\"waiting_subagents\",\"subagents_running\":1,\"subagents_total\":1,\"steps_count\":1}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("x-request-id", "req-99"),
                            ("x-active-cid", "c_abc123"),
                            ("x-session-id", "gws-1"),
                        ],
                        sse,
                    )
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(move |AxumPath(id): AxumPath<String>| {
                    let polls_c = polls_c.clone();
                    async move {
                        assert_eq!(id, "req-99");
                        let n = polls_c.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            Json(json!({"phase": "waiting_subagents", "subagents_running": 1, "done": false}))
                        } else {
                            Json(json!({"phase": "completed", "subagents_running": 0, "done": true}))
                        }
                    }
                }),
            )
            .route(
                "/v1/chats",
                get(|| async {
                    Json(json!({"chats": [{"id": "c_abc123", "title": "Web Task 1", "updated_at_ms": 500}]}))
                }),
            )
            .route(
                "/v1/chats/{cid}",
                get(|AxumPath(cid): AxumPath<String>| async move {
                    Json(json!({
                        "id": cid,
                        "title": "Web Task 1",
                        "messages": [{"id": "m1", "role": "assistant", "content": "Recovered reply"}]
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            timeout_ms: 10_000,
            ..Default::default()
        };
        let models = fetch_tasks_models(&cfg).await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "carbon:tasks");
        assert_eq!(models[0].provider, ProviderKind::GeminiWebTasks);

        let chats = list_web_chats(&cfg).await.unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].id, "c_abc123");

        let dir = std::env::temp_dir().join(format!("agy-gw-test-{}", std::process::id()));
        let engine = GeminiWebEngine::new(cfg.clone(), dir.clone()).with_base_poll_ms(20);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let hist = vec![ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "run tasks".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: vec![],
            is_recovered: false,
            telemetry: None,
        }];
        let binding = GwChatBinding {
            session_id: "s1".into(),
            gw_session_id: "gws-1".into(),
            ..Default::default()
        };
        engine
            .run_tasks_turn(
                "s1".into(),
                "a1".into(),
                "carbon:tasks".into(),
                binding,
                &hist,
                &[],
                tx,
                cancel_rx,
            )
            .await;

        let mut saw_finish_toast = false;
        let mut saw_idle = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                GwEvent::Toast { title, .. } if title.contains("finished") => {
                    saw_finish_toast = true;
                }
                GwEvent::TurnCompleted {
                    phase: SessionPhase::Idle,
                    ..
                } => {
                    saw_idle = true;
                }
                _ => {}
            }
        }
        assert!(saw_finish_toast);
        assert!(saw_idle);

        let _ = fs::remove_dir_all(&dir);
        srv.abort();
    }

    #[test]
    fn df16_encode_url_component_blocks_traversal_and_query_injection() {
        let encoded = encode_url_component("../admin?role=root#frag 1");
        assert_eq!(encoded, "..%2Fadmin%3Frole%3Droot%23frag%201");
        assert!(!encoded.contains('/'));
        assert!(!encoded.contains('?'));
        assert!(!encoded.contains('#'));
        assert!(!encoded.contains(' '));
        assert_eq!(encode_url_component("safe_id-1.2~ok"), "safe_id-1.2~ok");
    }

    #[tokio::test]
    async fn external_run_anchor_reconciles_recent_runs_and_rejects_expired_ones() {
        let app = Router::new()
            .route(
                "/v1/chats/{cid}",
                get(|AxumPath(cid): AxumPath<String>| async move {
                    if cid == "cid-chat" {
                        Json(json!({
                            "id": cid,
                            "title": "Recovered Chat",
                            "messages": [
                                {"id": "u-1", "role": "user", "content": "hi"},
                                {"id": "a-rec", "role": "assistant", "content": "recovered from chat"}
                            ]
                        }))
                    } else {
                        Json(json!({ "id": cid, "messages": [] }))
                    }
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(|AxumPath(id): AxumPath<String>| async move {
                    if id == "req-tracker" {
                        Json(json!({
                            "phase": "completed",
                            "done": true,
                            "text": "recovered from tracker"
                        }))
                    } else {
                        Json(json!({ "phase": "failed", "done": true }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            ..Default::default()
        };
        let local = vec![ChatMessage {
            id: "u-1".into(),
            role: MessageRole::User,
            text: "hi".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: vec![],
            is_recovered: false,
            telemetry: None,
        }];

        // 1. Expired (> 30 min) anchor fails immediately without network recovery.
        let expired = ExternalRunAnchor {
            version: 1,
            provider_chat_id: "cid-chat".into(),
            request_id: None,
            turn_index: 1,
            started_at_ms: 1_000,
        };
        let res_exp = reconcile_external_run_anchor(
            &cfg,
            &expired,
            &local,
            1_000 + MAX_RECOVERY_ANCHOR_AGE_MS,
        )
        .await;
        assert!(matches!(res_exp, AnchorRecoveryOutcome::Failed(_)));

        // 2. Recent (< 30 min) anchor recovers from /v1/chats/{cid} with is_recovered=true.
        let recent_chat = ExternalRunAnchor {
            version: 1,
            provider_chat_id: "cid-chat".into(),
            request_id: None,
            turn_index: 1,
            started_at_ms: 50_000,
        };
        let res_chat =
            reconcile_external_run_anchor(&cfg, &recent_chat, &local, 60_000).await;
        match res_chat {
            AnchorRecoveryOutcome::Recovered(msgs) => {
                assert_eq!(msgs.len(), 1);
                assert_eq!(msgs[0].text, "recovered from chat");
                assert!(msgs[0].is_recovered);
            }
            other => panic!("expected Recovered, got {other:?}"),
        }

        // 3. Fallback to /v1/requests/{id} when chat has no new turns.
        let recent_tracker = ExternalRunAnchor {
            version: 1,
            provider_chat_id: "cid-empty".into(),
            request_id: Some("req-tracker".into()),
            turn_index: 2,
            started_at_ms: 50_000,
        };
        let res_tracker =
            reconcile_external_run_anchor(&cfg, &recent_tracker, &local, 60_000).await;
        assert!(matches!(res_tracker, AnchorRecoveryOutcome::Recovered(_)));
        srv.abort();
    }

    #[tokio::test]
    async fn sse_error_comment_fails_turn_captures_account_and_caps_8mib_body() {
        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(|headers: HeaderMap| async move {
                    let req_acct = headers
                        .get("x-account")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    assert_eq!(req_acct, "acct-1");
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"partial \"}}]}\n\n",
                        ": error upstream exploded\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("x-active-cid", "cid-new"),
                            ("x-request-id", "req-new"),
                            ("x-account", "acct-2"),
                        ],
                        sse,
                    )
                }),
            )
            .route(
                "/v1/chats",
                get(|| async {
                    // > 8 MiB payload must fail read_body_bytes cap cleanly.
                    "x".repeat(MAX_GW_BODY_BYTES + 1024)
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            timeout_ms: 5_000,
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("agy-gw-err-{}", std::process::id()));
        let engine = GeminiWebEngine::new(cfg.clone(), dir.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let binding = GwChatBinding {
            session_id: "s1".into(),
            gw_session_id: "gws-1".into(),
            active_cid: Some("cid-old".into()),
            last_request_id: Some("req-stale".into()),
            synced_message_count: 0,
            account: Some("acct-1".into()),
        };
        let hist = vec![ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "hi".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: vec![],
            is_recovered: false,
            telemetry: None,
        }];

        engine
            .run_tasks_turn(
                "s1".into(),
                "a1".into(),
                "carbon:tasks".into(),
                binding,
                &hist,
                &[],
                tx,
                cancel_rx,
            )
            .await;

        let mut anchors = Vec::new();
        let mut updated_binding = None;
        let mut terminal = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                GwEvent::AnchorUpdated { anchor, .. } => anchors.push(anchor),
                GwEvent::BindingUpdated { binding, .. } => updated_binding = Some(binding),
                GwEvent::TurnCompleted { phase, error, .. } => terminal = Some((phase, error)),
                _ => {}
            }
        }
        assert_eq!(anchors.len(), 1, "must not emit stale pre-POST anchor");
        assert_eq!(
            anchors[0].as_ref().and_then(|a| a.request_id.as_deref()),
            Some("req-new")
        );
        assert_eq!(
            updated_binding.as_ref().and_then(|b| b.account.as_deref()),
            Some("acct-2")
        );
        assert!(matches!(
            terminal,
            Some((SessionPhase::Failed, Some(ref msg))) if msg.contains("upstream exploded")
        ));

        let cap_err = list_web_chats(&cfg).await.unwrap_err();
        assert!(cap_err.contains("exceeded"), "unexpected cap err: {cap_err}");

        let _ = fs::remove_dir_all(&dir);
        srv.abort();
    }

    #[tokio::test]
    async fn web_chats_parse_pins_timestamps_merge_and_turns_fallback() {
        let app = Router::new()
            .route(
                "/v1/chats",
                get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    let is_cached = params.get("cached").map(String::as_str) == Some("true");
                    assert_eq!(params.get("all_accounts").map(String::as_str), Some("true"));
                    assert_eq!(params.get("limit").map(String::as_str), Some("1000"));
                    if is_cached {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "account": null,
                                "cached": true,
                                "chats": [
                                    {"cid": "c_pin", "title": "Pinned Old", "is_pinned": true, "timestamp": 1700000100.5, "account": 1},
                                    {"cid": "c_hist", "title": "Cached History", "is_pinned": false, "timestamp": 1700000200.0, "account": 0},
                                    {"cid": "c_new", "title": "Stale Title", "is_pinned": false, "timestamp": 1700000300.0, "account": 1}
                                ]
                            })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "account": null,
                                "cached": false,
                                "chats": [
                                    {"cid": "c_new", "title": "Fresh Title", "is_pinned": false, "timestamp": 1700000400.0, "account": 1}
                                ]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1/chats/{cid}",
                get(|AxumPath(cid): AxumPath<String>, axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(cid, "c_pin");
                    assert_eq!(params.get("limit").map(String::as_str), Some("500"));
                    assert_eq!(params.get("account").map(String::as_str), Some("1"));
                    if params.get("cached").map(String::as_str) == Some("true") {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "cid": "c_pin",
                                "title": "Pinned Old",
                                "account": 1,
                                "cached": true,
                                "turns": [
                                    {"role": "user", "text": "Question"},
                                    {"role": "assistant", "text": "Answer", "thoughts": "Thinking"}
                                ]
                            })),
                        )
                    } else {
                        (StatusCode::BAD_GATEWAY, Json(json!({"detail": "bridge offline"})))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            ..Default::default()
        };

        // Fast load uses cached=true and sorts pinned first, then newest timestamp.
        let cached = list_web_chats_with_refresh(&cfg, false).await.unwrap();
        assert_eq!(cached.len(), 3);
        assert_eq!(cached[0].id, "c_pin");
        assert!(cached[0].is_pinned);
        assert_eq!(cached[0].account, Some(1));
        assert_eq!(cached[0].updated_at_ms, 1_700_000_100_500);
        assert_eq!(cached[1].id, "c_new");
        assert_eq!(cached[2].id, "c_hist");

        // Refresh merges live results (winner) with historical cached entries.
        let refreshed = list_web_chats_with_refresh(&cfg, true).await.unwrap();
        assert_eq!(refreshed.len(), 3);
        assert_eq!(refreshed[0].id, "c_pin");
        assert_eq!(refreshed[1].id, "c_new");
        assert_eq!(refreshed[1].title, "Fresh Title");
        assert_eq!(refreshed[1].updated_at_ms, 1_700_000_400_000);
        assert_eq!(refreshed[2].id, "c_hist");

        // Transcript fetch falls back to cached=true and parses turns + thoughts.
        let (title, msgs, acct) = fetch_web_chat_messages_for_account(&cfg, "c_pin", Some(1))
            .await
            .unwrap();
        assert_eq!(title, "Pinned Old");
        assert_eq!(acct, Some(1));
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, MessageRole::User);
        assert_eq!(msgs[0].text, "Question");
        assert_eq!(msgs[1].role, MessageRole::Assistant);
        assert_eq!(msgs[1].text, "Answer");
        assert_eq!(msgs[1].thought.as_deref(), Some("Thinking"));

        srv.abort();

        // Offline refresh falls back to cached=true when live returns 502.
        let app_offline = Router::new().route(
            "/v1/chats",
            get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                if params.get("cached").map(String::as_str) == Some("true") {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "chats": [
                                {"cid": "c_only_cached", "title": "Offline Ok", "is_pinned": false, "timestamp": 1700000500.0, "account": 0}
                            ]
                        })),
                    )
                } else {
                    (StatusCode::BAD_GATEWAY, Json(json!({"detail": "offline"})))
                }
            }),
        );
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = tokio::spawn(async move {
            let _ = axum::serve(listener2, app_offline).await;
        });
        let cfg2 = GeminiWebConfig {
            server_url: format!("http://{addr2}"),
            ..Default::default()
        };
        let fallback = list_web_chats_with_refresh(&cfg2, true).await.unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "c_only_cached");
        srv2.abort();
    }

    #[tokio::test]
    async fn multi_wave_tasks_captures_sse_meta_polls_chat_status_and_harvests_wave2() {
        let status_polls = Arc::new(AtomicUsize::new(0));
        let status_polls_c = status_polls.clone();
        let req_polls = Arc::new(AtomicUsize::new(0));
        let req_polls_c = req_polls.clone();

        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body.get("session_id").and_then(Value::as_str), Some("gw-s1"));
                    let msgs = body.get("messages").and_then(Value::as_array).unwrap();
                    assert_eq!(msgs.len(), 1, "must omit empty trailing assistant placeholder");
                    assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("user"));
                    let sse = concat!(
                        ": stream-open {\"req_id\":\"req-1\",\"account\":1}\n\n",
                        ": status {\"cid\":\"c_6caccfb808013045\",\"phase\":\"thinking\",\"request_id\":\"req-1\",\"account\":1}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Wave 1 \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thoughts...\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("x-request-id", "req-1"),
                        ],
                        sse,
                    )
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(move |AxumPath(id): AxumPath<String>| {
                    let req_polls_c = req_polls_c.clone();
                    async move {
                        req_polls_c.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(id, "req-1");
                        Json(json!({"state": "done", "phase": "done", "text": ""}))
                    }
                }),
            )
            .route(
                "/v1/chats/status",
                get(move |axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| {
                    let status_polls_c = status_polls_c.clone();
                    async move {
                        assert_eq!(params.get("cid").map(String::as_str), Some("c_6caccfb808013045"));
                        assert_eq!(params.get("account").map(String::as_str), Some("1"));
                        let n = status_polls_c.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            Json(json!({
                                "cid": "c_6caccfb808013045",
                                "running": true,
                                "phase": "thinking",
                                "awaiting_subagents": true,
                                "subagents_running": 2,
                                "subagents_total": 2,
                                "account": 1
                            }))
                        } else {
                            Json(json!({
                                "cid": "c_6caccfb808013045",
                                "running": false,
                                "phase": "idle",
                                "subagents_running": 0,
                                "subagents_total": 2,
                                "turns_count": 2,
                                "latest_text_len": 23,
                                "account": 1
                            }))
                        }
                    }
                }),
            )
            .route(
                "/v1/chats/{cid}",
                get(|AxumPath(cid): AxumPath<String>, axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(cid, "c_6caccfb808013045");
                    assert_eq!(params.get("account").map(String::as_str), Some("1"));
                    Json(json!({
                        "cid": cid,
                        "title": "ValEngine Audit",
                        "account": 1,
                        "turns": [
                            {"role": "user", "text": "audit repo"},
                            {"role": "assistant", "text": "", "thoughts": "Wave 1 thoughts..."},
                            {"role": "assistant", "text": "**TL;DR:** Safe to run.", "thoughts": "Wave 2 thoughts."}
                        ]
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            timeout_ms: 10_000,
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("agy-gw-mw-{}", std::process::id()));
        let engine = GeminiWebEngine::new(cfg.clone(), dir.clone()).with_base_poll_ms(20);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let hist = vec![
            ChatMessage {
                id: "u1".into(),
                role: MessageRole::User,
                text: "audit repo".into(),
                thought: None,
                created_at_ms: 1,
                tool_calls: vec![],
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: 2,
                tool_calls: vec![],
                is_recovered: false,
                telemetry: None,
            },
        ];
        let binding = GwChatBinding {
            session_id: "s1".into(),
            gw_session_id: "gw-s1".into(),
            ..Default::default()
        };
        engine
            .run_tasks_turn(
                "s1".into(),
                "a1".into(),
                "carbon:tasks".into(),
                binding,
                &hist,
                &[],
                tx,
                cancel_rx,
            )
            .await;

        assert_eq!(req_polls.load(Ordering::SeqCst), 0, "must poll /v1/chats/status, not /v1/requests");
        assert_eq!(status_polls.load(Ordering::SeqCst), 2);

        let mut last_binding = None;
        let mut last_anchor = None;
        let mut saw_waiting_subagents = false;
        let mut acc_text = String::new();
        let mut acc_thoughts = String::new();
        let mut saw_finish_toast = false;
        let mut saw_idle = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                GwEvent::BindingUpdated { binding, .. } => last_binding = Some(binding),
                GwEvent::AnchorUpdated { anchor, .. } => last_anchor = anchor,
                GwEvent::StatusUpdated { status, .. } => {
                    if status.phase == "waiting_subagents"
                        && status.subagents_running == 2
                        && status.subagents_total == 2
                    {
                        saw_waiting_subagents = true;
                    }
                }
                GwEvent::TurnDelta {
                    message_id,
                    text_delta,
                    thought_delta,
                    ..
                } => {
                    assert_eq!(message_id, "a1");
                    acc_text.push_str(&text_delta);
                    if let Some(th) = thought_delta {
                        acc_thoughts.push_str(&th);
                    }
                }
                GwEvent::Toast { title, body, .. } if title.contains("finished") => {
                    assert_eq!(body, "ValEngine Audit");
                    saw_finish_toast = true;
                }
                GwEvent::TurnCompleted {
                    phase: SessionPhase::Idle,
                    error: None,
                    ..
                } => saw_idle = true,
                _ => {}
            }
        }
        let b = last_binding.expect("BindingUpdated expected");
        assert_eq!(b.active_cid.as_deref(), Some("c_6caccfb808013045"));
        assert_eq!(b.account.as_deref(), Some("1"));
        assert_eq!(b.synced_message_count, 2, "must stay in local transcript units, not remote 3");
        assert_eq!(
            last_anchor.as_ref().map(|a| a.provider_chat_id.as_str()),
            Some("c_6caccfb808013045")
        );
        assert!(saw_waiting_subagents);
        assert_eq!(acc_text, "**TL;DR:** Safe to run.");
        assert!(acc_thoughts.contains("Wave 1 thoughts..."));
        assert!(acc_thoughts.contains("Wave 2 thoughts."));
        assert_eq!(
            acc_thoughts.matches("Wave 1 thoughts...").count(),
            1,
            "Wave 1 thoughts must not be duplicated"
        );
        assert!(saw_finish_toast);
        assert!(saw_idle);

        let follow_hist = vec![
            hist[0].clone(),
            ChatMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                text: acc_text,
                thought: Some(acc_thoughts),
                created_at_ms: 2,
                tool_calls: vec![],
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "u2".into(),
                role: MessageRole::User,
                text: "follow up question".into(),
                thought: None,
                created_at_ms: 3,
                tool_calls: vec![],
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a2".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: 4,
                tool_calls: vec![],
                is_recovered: false,
                telemetry: None,
            },
        ];
        let next_plan = plan_tasks_turn(&cfg, &b, &follow_hist, &[]);
        assert!(next_plan.reused_session);
        assert_eq!(next_plan.active_cid.as_deref(), Some("c_6caccfb808013045"));
        assert_eq!(next_plan.messages.len(), 1);
        assert_eq!(next_plan.messages[0].role, "user");
        assert_eq!(next_plan.messages[0].content, "follow up question");
        assert_eq!(next_plan.outgoing_synced_count, 4);

        let _ = fs::remove_dir_all(&dir);
        srv.abort();
    }

    #[tokio::test]
    async fn single_wave_tasks_settles_without_extra_delay_or_duplicate_delta() {
        let chat_fetches = Arc::new(AtomicUsize::new(0));
        let chat_fetches_c = chat_fetches.clone();

        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(|| async move {
                    let sse = concat!(
                        ": keep-alive {\"phase\":\"streaming\",\"cid\":\"c_fast\"}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Fast reply\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    ([("content-type", "text/event-stream")], sse)
                }),
            )
            .route(
                "/v1/chats/status",
                get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(params.get("cid").map(String::as_str), Some("c_fast"));
                    Json(json!({
                        "cid": "c_fast",
                        "running": false,
                        "phase": "idle",
                        "subagents_running": 0,
                        "subagents_total": 0,
                        "latest_text_len": 10
                    }))
                }),
            )
            .route(
                "/v1/chats/{cid}",
                get(move || {
                    let chat_fetches_c = chat_fetches_c.clone();
                    async move {
                        chat_fetches_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"cid": "c_fast", "turns": []}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            timeout_ms: 10_000,
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("agy-gw-fast-{}", std::process::id()));
        // Intentionally huge base_poll_ms to prove probe #0 executes without pre-sleep.
        let engine = GeminiWebEngine::new(cfg, dir.clone()).with_base_poll_ms(60_000);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let hist = vec![ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "hi".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: vec![],
            is_recovered: false,
            telemetry: None,
        }];
        let binding = GwChatBinding {
            session_id: "s1".into(),
            gw_session_id: "gw-fast".into(),
            ..Default::default()
        };
        let started = Instant::now();
        engine
            .run_tasks_turn(
                "s1".into(),
                "a1".into(),
                "carbon:tasks".into(),
                binding,
                &hist,
                &[],
                tx,
                cancel_rx,
            )
            .await;
        assert!(started.elapsed() < Duration::from_secs(2), "probe #0 must not sleep");
        assert_eq!(chat_fetches.load(Ordering::SeqCst), 0);

        let mut acc = String::new();
        let mut saw_toast = false;
        let mut saw_idle = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                GwEvent::TurnDelta { text_delta, .. } => acc.push_str(&text_delta),
                GwEvent::Toast { .. } => saw_toast = true,
                GwEvent::TurnCompleted {
                    phase: SessionPhase::Idle,
                    error: None,
                    ..
                } => saw_idle = true,
                _ => {}
            }
        }
        assert_eq!(acc, "Fast reply");
        assert!(!saw_toast);
        assert!(saw_idle);

        let _ = fs::remove_dir_all(&dir);
        srv.abort();
    }

    #[tokio::test]
    async fn follow_up_turn2_skips_lagged_remote_and_harvests_when_caught_up() {
        let lagged = vec![
            ChatMessage {
                id: "ru1".into(),
                role: MessageRole::User,
                text: "first prompt".into(),
                thought: None,
                created_at_ms: 1,
                tool_calls: vec![],
                is_recovered: true,
                telemetry: None,
            },
            ChatMessage {
                id: "ra1".into(),
                role: MessageRole::Assistant,
                text: "Turn 1 answer".into(),
                thought: Some("Turn 1 thought".into()),
                created_at_ms: 2,
                tool_calls: vec![],
                is_recovered: true,
                telemetry: None,
            },
        ];
        let (t_lag, th_lag) =
            compute_post_sse_harvest_delta("", "", &lagged, true, 2, "second prompt");
        assert!(t_lag.is_empty(), "must not duplicate Turn 1 answer into Turn 2");
        assert!(th_lag.is_none(), "must not duplicate Turn 1 thought into Turn 2");

        let mut caught_up = lagged;
        caught_up.push(ChatMessage {
            id: "ru2".into(),
            role: MessageRole::User,
            text: "User: second prompt".into(),
            thought: None,
            created_at_ms: 3,
            tool_calls: vec![],
            is_recovered: true,
            telemetry: None,
        });
        caught_up.push(ChatMessage {
            id: "ra2-w1".into(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: Some("T2 wave 1".into()),
            created_at_ms: 4,
            tool_calls: vec![],
            is_recovered: true,
            telemetry: None,
        });
        caught_up.push(ChatMessage {
            id: "ra2-w2".into(),
            role: MessageRole::Assistant,
            text: "Turn 2 final".into(),
            thought: Some("T2 wave 2".into()),
            created_at_ms: 5,
            tool_calls: vec![],
            is_recovered: true,
            telemetry: None,
        });
        let (t_ok, th_ok) =
            compute_post_sse_harvest_delta("", "T2 wave 1", &caught_up, true, 2, "second prompt");
        assert_eq!(t_ok, "Turn 2 final");
        assert_eq!(th_ok.as_deref(), Some("\n\nT2 wave 2"));

        // Ensure live-only fetch never falls back to ?cached=true.
        let cached_hits = Arc::new(AtomicUsize::new(0));
        let cached_hits_c = cached_hits.clone();
        let app = Router::new().route(
            "/v1/chats/{cid}",
            get(move |axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| {
                let cached_hits_c = cached_hits_c.clone();
                async move {
                    if params.get("cached").map(String::as_str) == Some("true") {
                        cached_hits_c.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::OK, Json(json!({"cid": "c_lag", "turns": []})))
                    } else {
                        (StatusCode::BAD_GATEWAY, Json(json!({"detail": "live down"})))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            ..Default::default()
        };
        assert!(fetch_web_chat_messages_live_for_account(&cfg, "c_lag", Some(1)).await.is_err());
        assert_eq!(cached_hits.load(Ordering::SeqCst), 0);
        srv.abort();
    }

    #[tokio::test]
    async fn probe0_transient_502_retries_and_harvests_wave2() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_c = polls.clone();
        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(|| async move {
                    let sse = concat!(
                        ": status {\"cid\":\"c_retry\",\"phase\":\"thinking\",\"account\":1}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"W1\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    ([("content-type", "text/event-stream")], sse)
                }),
            )
            .route(
                "/v1/chats/status",
                get(move || {
                    let polls_c = polls_c.clone();
                    async move {
                        let n = polls_c.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            (StatusCode::BAD_GATEWAY, Json(json!({"detail": "blip"})))
                        } else if n == 1 {
                            (StatusCode::OK, Json(json!("not-an-object-oops")))
                        } else {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "cid": "c_retry",
                                    "running": false,
                                    "phase": "idle",
                                    "pending_action": false,
                                    "latest_text_len": 12
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1/chats/{cid}",
                get(|| async move {
                    Json(json!({
                        "cid": "c_retry",
                        "account": 1,
                        "turns": [
                            {"role": "user", "text": "go"},
                            {"role": "assistant", "text": "", "thoughts": "W1"},
                            {"role": "assistant", "text": "Wave 2 alive", "thoughts": "W2"}
                        ]
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            timeout_ms: 10_000,
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("agy-gw-retry-{}", std::process::id()));
        let engine = GeminiWebEngine::new(cfg, dir.clone()).with_base_poll_ms(20);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let hist = vec![ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "go".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: vec![],
            is_recovered: false,
            telemetry: None,
        }];
        let binding = GwChatBinding {
            session_id: "s1".into(),
            gw_session_id: "gw-retry".into(),
            ..Default::default()
        };
        engine
            .run_tasks_turn(
                "s1".into(),
                "a1".into(),
                "carbon:tasks".into(),
                binding,
                &hist,
                &[],
                tx,
                cancel_rx,
            )
            .await;
        assert_eq!(polls.load(Ordering::SeqCst), 3);
        let mut text = String::new();
        let mut saw_idle = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                GwEvent::TurnDelta { text_delta, .. } => text.push_str(&text_delta),
                GwEvent::TurnCompleted {
                    phase: SessionPhase::Idle,
                    error: None,
                    ..
                } => saw_idle = true,
                _ => {}
            }
        }
        assert_eq!(text, "Wave 2 alive");
        assert!(saw_idle);
        let _ = fs::remove_dir_all(&dir);
        srv.abort();
    }

    #[tokio::test]
    async fn metadata_only_status_and_account_aware_anchor_coalescing() {
        let mut dec = GwSseDecoder::new();
        let mut items = dec.push(b": status {\"cid\":\"c_meta\",\"account\":1}\n\n");
        items.extend(dec.finish());
        assert_eq!(items.len(), 1, "metadata-only : status must not emit empty Status");
        assert!(matches!(
            &items[0],
            GwSseItem::Meta(m) if m.cid.as_deref() == Some("c_meta") && m.account.as_deref() == Some("1")
        ));
        assert!(parse_gw_stream_meta(&json!({"account": 999999999999u64})).is_none());

        let app = Router::new().route(
            "/v1/chats/{cid}",
            get(|AxumPath(cid): AxumPath<String>, axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                assert_eq!(cid, "c_coal");
                assert_eq!(params.get("account").map(String::as_str), Some("1"));
                Json(json!({
                    "cid": cid,
                    "account": 1,
                    "turns": [
                        {"role": "user", "text": "q"},
                        {"role": "assistant", "text": "", "thoughts": "W1"},
                        {"role": "assistant", "text": "Final merged", "thoughts": "W2"}
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cfg = GeminiWebConfig {
            server_url: format!("http://{addr}"),
            ..Default::default()
        };
        let anchor = ExternalRunAnchor {
            version: 1,
            provider_chat_id: "c_coal".into(),
            request_id: None,
            turn_index: 1,
            started_at_ms: 1_000,
        };
        match reconcile_external_run_anchor_for_account(&cfg, &anchor, Some(1), &[], 2_000).await {
            AnchorRecoveryOutcome::Recovered(msgs) => {
                assert_eq!(msgs.len(), 1);
                assert_eq!(msgs[0].text, "Final merged");
                assert_eq!(msgs[0].thought.as_deref(), Some("W1\n\nW2"));
            }
            other => panic!("expected Recovered, got {other:?}"),
        }
        srv.abort();
    }
}
