use std::collections::BTreeSet;
use std::path::PathBuf;

use agy_protocol::session::SessionId;
use agy_protocol::wire::PatchTriageRequest;
use serde_json::{Value, json};

use crate::client::{
    PeerClient, PeerScope, decode_unverified_claims, parse_bucket, resolve_peer_token,
    resolve_peers_sock,
};

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const MAX_MCP_LINE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct McpConfig {
    pub sock_path: PathBuf,
    pub token: Option<String>,
}

impl McpConfig {
    pub fn from_env() -> Self {
        Self {
            sock_path: resolve_peers_sock(),
            token: resolve_peer_token(),
        }
    }

    fn normalized_token(&self) -> Option<&str> {
        self.token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn scope(&self) -> Option<PeerScope> {
        let tok = self.normalized_token()?;
        decode_unverified_claims(tok).map(|c| c.scope)
    }
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn tool_peer_sessions_list() -> Value {
    json!({
        "name": "peer_sessions_list",
        "description": "List active peer sessions on this agy-hub instance, optionally filtered by cluster or triage bucket.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "cluster": {
                    "type": "string",
                    "description": "Optional cluster slug filter"
                },
                "bucket": {
                    "type": "string",
                    "enum": ["needs_decision", "running", "parked", "idle"],
                    "description": "Optional triage bucket filter"
                },
                "include_self": {
                    "type": "boolean",
                    "description": "Include the caller session in the result (default false)"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "description": "Maximum number of peer sessions to return (1..50)"
                }
            }
        }
    })
}

fn tool_peer_session_get() -> Value {
    json!({
        "name": "peer_session_get",
        "description": "Inspect one peer session in detail by session ID (sess-*) or ACP UUID, including dirty git files and margin details.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Target session ID (sess-*) or ACP session UUID"
                }
            },
            "required": ["session_id"]
        }
    })
}

fn tool_session_triage_set() -> Value {
    json!({
        "name": "session_triage_set",
        "description": "Update triage state (parked, cluster, waiting_on) on a target session using optimistic CAS (expected_triage_rev). Requires organizer_triage scope.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Target session ID (sess-*) or ACP session UUID"
                },
                "expected_triage_rev": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Expected current triage_rev for optimistic CAS"
                },
                "parked": {
                    "type": "boolean",
                    "description": "Optional parked state"
                },
                "cluster": {
                    "type": ["string", "null"],
                    "description": "Optional cluster slug, or null to clear"
                },
                "waiting_on": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional full replacement list of blocker session IDs"
                }
            },
            "required": ["session_id", "expected_triage_rev"]
        }
    })
}

pub fn advertised_tools(cfg: &McpConfig) -> Vec<Value> {
    match cfg.scope() {
        None => Vec::new(),
        Some(PeerScope::PeerRead) => {
            vec![tool_peer_sessions_list(), tool_peer_session_get()]
        }
        Some(PeerScope::OrganizerTriage) => vec![
            tool_peer_sessions_list(),
            tool_peer_session_get(),
            tool_session_triage_set(),
        ],
    }
}

fn tool_text_ok(payload: &impl serde::Serialize) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_text_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true
    })
}

fn extract_session_id(args: &Value) -> Result<String, String> {
    let raw = args
        .get("session_id")
        .or_else(|| args.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing non-empty 'session_id' string".to_string())?;
    Ok(raw.to_string())
}

async fn execute_tool_call(
    cfg: &McpConfig,
    token: &str,
    scope: PeerScope,
    name: &str,
    args: &Value,
) -> Result<Value, (i64, String)> {
    let client = PeerClient::new(cfg.sock_path.clone(), token.to_string());
    match name {
        "peer_sessions_list" => {
            let obj = match args {
                Value::Null => None,
                Value::Object(map) => Some(map),
                _ => return Err((-32602, "arguments must be an object".to_string())),
            };
            let cluster = obj
                .and_then(|m| m.get("cluster"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let bucket = match obj.and_then(|m| m.get("bucket")) {
                None | Some(Value::Null) => None,
                Some(Value::String(raw)) => {
                    Some(parse_bucket(raw).map_err(|e| (-32602, e))?)
                }
                Some(_) => {
                    return Err((-32602, "'bucket' must be a string".to_string()));
                }
            };
            let include_self = match obj.and_then(|m| m.get("include_self")) {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err((-32602, "'include_self' must be a boolean".to_string())),
            };
            let limit = match obj.and_then(|m| m.get("limit")) {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let n = v
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| (-32602, "'limit' must be an integer in 1..=50".to_string()))?;
                    if !(1..=50).contains(&n) {
                        return Err((-32602, "'limit' must be between 1 and 50".to_string()));
                    }
                    Some(n)
                }
            };
            match client.list_peers(cluster, bucket, include_self, limit).await {
                Ok(list) => Ok(tool_text_ok(&list)),
                Err(e) => Ok(tool_text_err(e.to_string())),
            }
        }
        "peer_session_get" => {
            if !args.is_object() {
                return Err((-32602, "arguments must be an object".to_string()));
            }
            let sid = extract_session_id(args).map_err(|e| (-32602, e))?;
            match client.get_peer(&sid).await {
                Ok(view) => Ok(tool_text_ok(&view)),
                Err(e) => Ok(tool_text_err(e.to_string())),
            }
        }
        "session_triage_set" => {
            if scope != PeerScope::OrganizerTriage {
                return Err((
                    -32601,
                    "Method/tool not found: organizer_triage scope required".to_string(),
                ));
            }
            let Some(obj) = args.as_object() else {
                return Err((-32602, "arguments must be an object".to_string()));
            };
            let sid = extract_session_id(args).map_err(|e| (-32602, e))?;
            let expected_triage_rev = obj
                .get("expected_triage_rev")
                .or_else(|| obj.get("expected_rev"))
                .and_then(Value::as_u64)
                .ok_or_else(|| (-32602, "missing integer 'expected_triage_rev'".to_string()))?;

            let parked = match obj.get("parked") {
                None => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => return Err((-32602, "'parked' must be a boolean".to_string())),
            };

            let cluster = match obj.get("cluster") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => return Err((-32602, "'cluster' must be a string or null".to_string())),
            };

            let waiting_on = match obj.get("waiting_on") {
                None => None,
                Some(Value::Array(items)) => {
                    let mut set = BTreeSet::new();
                    for item in items {
                        let s = item
                            .as_str()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .ok_or_else(|| {
                                (
                                    -32602,
                                    "'waiting_on' entries must be non-empty strings".to_string(),
                                )
                            })?;
                        set.insert(SessionId::from(s));
                    }
                    Some(set)
                }
                Some(_) => {
                    return Err((-32602, "'waiting_on' must be an array of strings".to_string()));
                }
            };

            let req = PatchTriageRequest {
                expected_triage_rev,
                parked,
                cluster,
                waiting_on,
                heavy_next: None,
                disposition: None,
            };
            match client.patch_triage(&sid, &req).await {
                Ok(summary) => Ok(tool_text_ok(&summary)),
                Err(e) => Ok(tool_text_err(e.to_string())),
            }
        }
        other => Err((-32601, format!("Method/tool not found: {other}"))),
    }
}

pub async fn handle_line_bytes(raw: Result<&[u8], ()>, cfg: &McpConfig) -> Option<Value> {
    let bytes = match raw {
        Ok(b) => b,
        Err(()) => {
            return Some(rpc_err(
                Value::Null,
                -32700,
                "parse error: request line exceeds 2 MiB limit",
            ));
        }
    };
    let line = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => {
            return Some(rpc_err(
                Value::Null,
                -32700,
                format!("parse error: invalid UTF-8: {e}"),
            ));
        }
    };
    handle_line(line, cfg).await
}

pub async fn handle_line(line: &str, cfg: &McpConfig) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let raw_val: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return Some(rpc_err(Value::Null, -32700, format!("parse error: {e}")));
        }
    };
    let Some(obj) = raw_val.as_object() else {
        return Some(rpc_err(Value::Null, -32600, "invalid request"));
    };
    let raw_id = obj.get("id").cloned();
    let method = match obj.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return Some(rpc_err(
                raw_id.unwrap_or(Value::Null),
                -32600,
                "invalid request: missing method",
            ));
        }
    };
    let jsonrpc = match obj.get("jsonrpc") {
        None => None,
        Some(Value::String(v)) => Some(v.as_str()),
        Some(_) => {
            return Some(rpc_err(
                raw_id.unwrap_or(Value::Null),
                -32600,
                "invalid jsonrpc version",
            ));
        }
    };

    // Notifications (missing "id" key) emit no response; explicit "id": null IS a request.
    let id = raw_id?;

    if let Some(ver) = jsonrpc
        && ver != "2.0"
    {
        return Some(rpc_err(id, -32600, "invalid jsonrpc version"));
    }

    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => Some(rpc_ok(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "agy-ctl",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )),
        "ping" => Some(rpc_ok(id, json!({}))),
        "tools/list" => Some(rpc_ok(id, json!({ "tools": advertised_tools(cfg) }))),
        "tools/call" => {
            let Some(token) = cfg.normalized_token() else {
                return Some(rpc_err(
                    id,
                    -32601,
                    "Method/tool not found when AGY_PEER_TOKEN is unconfigured",
                ));
            };
            let Some(scope) = cfg.scope() else {
                return Some(rpc_err(
                    id,
                    -32601,
                    "Method/tool not found: invalid AGY_PEER_TOKEN claims",
                ));
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_err(id, -32602, "missing tool 'name'"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or(Value::Object(Default::default()));
            match execute_tool_call(cfg, token, scope, name, &args).await {
                Ok(result) => Some(rpc_ok(id, result)),
                Err((code, msg)) => Some(rpc_err(id, code, msg)),
            }
        }
        other => Some(rpc_err(id, -32601, format!("method not found: {other}"))),
    }
}

fn read_bounded_line_sync<R: std::io::BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<Result<Vec<u8>, ()>>> {
    let mut buf = Vec::new();
    let mut over = false;
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if over {
                return Ok(Some(Err(())));
            }
            if buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(Ok(buf)));
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            if !over && buf.len().saturating_add(nl) <= max_bytes {
                buf.extend_from_slice(&avail[..nl]);
            } else {
                over = true;
            }
            reader.consume(nl + 1);
            if over {
                return Ok(Some(Err(())));
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(Ok(buf)));
        }
        let n = avail.len();
        if !over && buf.len().saturating_add(n) <= max_bytes {
            buf.extend_from_slice(avail);
        } else {
            over = true;
            buf.clear();
        }
        reader.consume(n);
    }
}

#[cfg(test)]
async fn read_bounded_line_async<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<Result<Vec<u8>, ()>>> {
    use tokio::io::AsyncBufReadExt;

    let mut buf = Vec::new();
    let mut over = false;
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            if over {
                return Ok(Some(Err(())));
            }
            if buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(Ok(buf)));
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            if !over && buf.len().saturating_add(nl) <= max_bytes {
                buf.extend_from_slice(&avail[..nl]);
            } else {
                over = true;
            }
            reader.consume(nl + 1);
            if over {
                return Ok(Some(Err(())));
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(Ok(buf)));
        }
        let n = avail.len();
        if !over && buf.len().saturating_add(n) <= max_bytes {
            buf.extend_from_slice(avail);
        } else {
            over = true;
            buf.clear();
        }
        reader.consume(n);
    }
}

#[cfg(test)]
pub async fn run_stdio_loop<R, W>(
    mut reader: R,
    mut writer: W,
    cfg: McpConfig,
) -> std::io::Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;

    while let Some(line_res) = read_bounded_line_async(&mut reader, MAX_MCP_LINE_BYTES).await? {
        if let Some(resp) = handle_line_bytes(line_res.as_deref().map_err(|_| ()), &cfg).await {
            let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| {
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialize error"}}"#
                    .to_string()
            });
            out.push('\n');
            writer.write_all(out.as_bytes()).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

pub async fn serve_stdio() -> std::io::Result<()> {
    use std::io::Write;

    let cfg = McpConfig::from_env();
    let (tx, mut rx) =
        tokio::sync::mpsc::unbounded_channel::<std::io::Result<Result<Vec<u8>, ()>>>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut locked = stdin.lock();
        loop {
            match read_bounded_line_sync(&mut locked, MAX_MCP_LINE_BYTES) {
                Ok(Some(line)) => {
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });

    let stdout = std::io::stdout();
    while let Some(line_res) = rx.recv().await {
        let line = line_res?;
        if let Some(resp) = handle_line_bytes(line.as_deref().map_err(|_| ()), &cfg).await {
            let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| {
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialize error"}}"#
                    .to_string()
            });
            out.push('\n');
            let mut locked = stdout.lock();
            locked.write_all(out.as_bytes())?;
            locked.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{LifecycleState, SessionPhase, SessionSummaryLite};
    use agy_protocol::triage::TriageBucket;
    use agy_protocol::wire::PeerSessionView;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;
    use tokio::sync::Mutex;

    use crate::client::PeerTokenClaims;

    fn mint_fake_token(sid: &str, scope: PeerScope) -> String {
        let claims = PeerTokenClaims {
            sid: SessionId::from(sid),
            acp_sid: Some(format!("acp-{sid}")),
            scope,
            iat_ms: 1_798_330_000_000,
        };
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        format!("v1.{payload}.fakesig")
    }

    fn temp_sock_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "agy_ctl_test_{label}_{}_{}.sock",
            std::process::id(),
            nanos
        ))
    }

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        target: String,
        auth: Option<String>,
        body: String,
    }

    async fn spawn_mock_peer_server(
        sock_path: PathBuf,
    ) -> (
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = recorded.clone();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let rec = rec_clone.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // Read HTTP headers
                    let header_end = loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = head.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("").to_string();

                    let mut content_len = 0usize;
                    let mut auth = None;
                    for hdr in lines {
                        if let Some((k, v)) = hdr.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("authorization") {
                                auth = Some(v.trim().to_string());
                            }
                        }
                    }

                    let body_start = header_end + 4;
                    while buf.len() < body_start + content_len {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[body_start..buf.len().min(body_start + content_len)],
                    )
                    .to_string();

                    rec.lock().await.push(RecordedRequest {
                        method: method.clone(),
                        target: target.clone(),
                        auth,
                        body: body.clone(),
                    });

                    let (status_line, resp_body) = match (method.as_str(), target.as_str()) {
                        ("GET", t) if t.starts_with("/v1/peers?") || t == "/v1/peers" => {
                            let peer = PeerSessionView {
                                id: SessionId::from("sess-2"),
                                acp_session_id: Some("acp-2".into()),
                                is_self: false,
                                title: "Worker A".into(),
                                repo_group: "repo".into(),
                                cwd: "/tmp/repo".into(),
                                phase: SessionPhase::Idle,
                                bucket: Some(TriageBucket::Idle),
                                triage_rev: 3,
                                parked: false,
                                cluster: Some("ops".into()),
                                waiting_on: BTreeSet::new(),
                                heavy_next: false,
                                disposition: None,
                                git_branch: Some("main".into()),
                                dirty_files: vec![],
                                margin_goal: Some("implement feature".into()),
                                margin_stance: Some("fine".into()),
                                margin_take_why: None,
                                margin_steps: vec![],
                                margin_outcome: None,
                                updated_at_ms: 1_000,
                            };
                            ("200 OK", serde_json::to_string(&vec![peer]).unwrap())
                        }
                        ("GET", "/v1/peers/sess-2") => {
                            let peer = PeerSessionView {
                                id: SessionId::from("sess-2"),
                                acp_session_id: Some("acp-2".into()),
                                is_self: false,
                                title: "Worker A".into(),
                                repo_group: "repo".into(),
                                cwd: "/tmp/repo".into(),
                                phase: SessionPhase::Idle,
                                bucket: Some(TriageBucket::Idle),
                                triage_rev: 3,
                                parked: false,
                                cluster: Some("ops".into()),
                                waiting_on: BTreeSet::new(),
                                heavy_next: false,
                                disposition: None,
                                git_branch: Some("main".into()),
                                dirty_files: vec!["src/lib.rs".into()],
                                margin_goal: Some("implement feature".into()),
                                margin_stance: Some("fine".into()),
                                margin_take_why: Some("small scope".into()),
                                margin_steps: vec![],
                                margin_outcome: None,
                                updated_at_ms: 1_000,
                            };
                            ("200 OK", serde_json::to_string(&peer).unwrap())
                        }
                        ("PATCH", "/v1/sessions/sess-2/triage") => {
                            let parsed: PatchTriageRequest = serde_json::from_str(&body).unwrap();
                            let mut summary = SessionSummaryLite {
                                id: SessionId::from("sess-2"),
                                title: "Worker A".into(),
                                lifecycle: LifecycleState::Active {
                                    slot_number: Some(2),
                                    parked: parsed.parked.unwrap_or(false),
                                },
                                ..SessionSummaryLite::default()
                            };
                            summary.triage.rev = parsed.expected_triage_rev + 1;
                            if let Some(c) = parsed.cluster {
                                summary.triage.cluster = c;
                            }
                            if let Some(w) = parsed.waiting_on {
                                summary.triage.waiting_on = w;
                            }
                            ("200 OK", serde_json::to_string(&summary).unwrap())
                        }
                        _ => ("404 Not Found", r#"{"error":"not found"}"#.to_string()),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        (recorded, handle)
    }

    #[tokio::test]
    async fn agy_ctl_mcp_empty_token_returns_empty_tools() {
        for token in [None, Some(String::new()), Some("   \t  ".to_string())] {
            let cfg = McpConfig {
                sock_path: PathBuf::from("/tmp/nonexistent-peers.sock"),
                token,
            };

            let init = handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
                &cfg,
            )
            .await
            .unwrap();
            assert_eq!(init["result"]["protocolVersion"], "2024-11-05");

            // Notification yields no output.
            assert!(
                handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &cfg)
                    .await
                    .is_none()
            );

            let ping = handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &cfg)
                .await
                .unwrap();
            assert_eq!(ping["result"], json!({}));

            let list = handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#, &cfg)
                .await
                .unwrap();
            assert_eq!(list["result"]["tools"], json!([]));

            let call = handle_line(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"peer_sessions_list","arguments":{}}}"#,
                &cfg,
            )
            .await
            .unwrap();
            assert_eq!(call["error"]["code"], -32601);
        }
    }

    #[tokio::test]
    async fn mcp_tool_list_respects_peer_read_vs_organizer_triage() {
        let read_cfg = McpConfig {
            sock_path: PathBuf::from("/tmp/nonexistent-peers.sock"),
            token: Some(mint_fake_token("sess-1", PeerScope::PeerRead)),
        };
        let read_list = handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            &read_cfg,
        )
        .await
        .unwrap();
        let read_names: Vec<&str> = read_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(read_names, vec!["peer_sessions_list", "peer_session_get"]);

        // peer_read cannot invoke session_triage_set
        let denied = handle_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"session_triage_set","arguments":{"session_id":"sess-2","expected_triage_rev":1,"parked":true}}}"#,
            &read_cfg,
        )
        .await
        .unwrap();
        assert_eq!(denied["error"]["code"], -32601);

        let org_cfg = McpConfig {
            sock_path: PathBuf::from("/tmp/nonexistent-peers.sock"),
            token: Some(mint_fake_token("sess-1", PeerScope::OrganizerTriage)),
        };
        let org_list = handle_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            &org_cfg,
        )
        .await
        .unwrap();
        let org_names: Vec<&str> = org_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            org_names,
            vec![
                "peer_sessions_list",
                "peer_session_get",
                "session_triage_set"
            ]
        );
    }

    #[tokio::test]
    async fn mcp_tools_call_executes_against_mock_unix_socket() {
        let sock = temp_sock_path("mcp");
        let (recorded, server) = spawn_mock_peer_server(sock.clone()).await;
        let token = mint_fake_token("sess-org", PeerScope::OrganizerTriage);

        let cfg = McpConfig {
            sock_path: sock.clone(),
            token: Some(token.clone()),
        };

        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#, "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"peer_sessions_list","arguments":{"cluster":"ops","bucket":"idle","include_self":true,"limit":10}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"peer_session_get","arguments":{"session_id":"sess-2"}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"session_triage_set","arguments":{"session_id":"sess-2","expected_triage_rev":3,"parked":true,"cluster":null,"waiting_on":["sess-9"]}}}"#, "\n",
        );

        let mut output_buf = Vec::new();
        run_stdio_loop(input.as_bytes(), &mut output_buf, cfg)
            .await
            .unwrap();

        let out_str = String::from_utf8(output_buf).unwrap();
        let resp_lines: Vec<Value> = out_str
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect();
        // 4 responses (notification emits nothing)
        assert_eq!(resp_lines.len(), 4);
        assert_eq!(resp_lines[0]["id"], 1);
        assert_eq!(resp_lines[1]["id"], 2);
        assert_eq!(resp_lines[1]["result"]["isError"], false);
        assert!(
            resp_lines[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Worker A")
        );

        assert_eq!(resp_lines[2]["id"], 3);
        assert_eq!(resp_lines[2]["result"]["isError"], false);
        assert!(
            resp_lines[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("src/lib.rs")
        );

        assert_eq!(resp_lines[3]["id"], 4);
        assert_eq!(resp_lines[3]["result"]["isError"], false);
        let updated: SessionSummaryLite = serde_json::from_str(
            resp_lines[3]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(updated.triage.rev, 4);
        assert!(updated.lifecycle.is_parked());
        assert_eq!(updated.triage.cluster, None);
        assert_eq!(
            updated.triage.waiting_on,
            BTreeSet::from([SessionId::from("sess-9")])
        );

        let reqs = recorded.lock().await;
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(
            reqs[0].target,
            "/v1/peers?include_self=true&cluster=ops&bucket=idle&limit=10"
        );
        assert_eq!(reqs[0].auth.as_deref(), Some(format!("Bearer {token}").as_str()));

        assert_eq!(reqs[1].method, "GET");
        assert_eq!(reqs[1].target, "/v1/peers/sess-2");

        assert_eq!(reqs[2].method, "PATCH");
        assert_eq!(reqs[2].target, "/v1/sessions/sess-2/triage");
        assert!(reqs[2].body.contains(r#""cluster":null"#));

        server.abort();
        let _ = std::fs::remove_file(&sock);
    }

    #[tokio::test]
    async fn mcp_handles_id_null_invalid_utf8_and_oversized_lines() {
        let cfg = McpConfig {
            sock_path: PathBuf::from("/tmp/nonexistent-peers.sock"),
            token: None,
        };
        let mut input = Vec::new();
        input.extend_from_slice(b"\xff\xfeinvalid-utf8\n");
        input.extend_from_slice(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        input.push(b'\n');
        input.extend_from_slice(br#"{"jsonrpc":"2.0","id":null,"method":"unknown_method"}"#);
        input.push(b'\n');
        input.extend_from_slice(br#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#);
        input.push(b'\n');
        input.extend_from_slice(&vec![b'a'; MAX_MCP_LINE_BYTES + 16]);
        input.push(b'\n');
        input.extend_from_slice(br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        input.push(b'\n');

        let mut output = Vec::new();
        run_stdio_loop(input.as_slice(), &mut output, cfg)
            .await
            .unwrap();
        let resps: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect();

        // Notification emits nothing; 4 responses emitted (invalid UTF-8, id:null err, id:null ok, oversize err, id:7 ok -> 5 total).
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["id"], Value::Null);
        assert_eq!(resps[0]["error"]["code"], -32700);
        assert_eq!(resps[1]["id"], Value::Null);
        assert_eq!(resps[1]["error"]["code"], -32601);
        assert_eq!(resps[2]["id"], Value::Null);
        assert_eq!(resps[2]["result"], json!({}));
        assert_eq!(resps[3]["id"], Value::Null);
        assert_eq!(resps[3]["error"]["code"], -32700);
        assert_eq!(resps[4]["id"], 7);
        assert_eq!(resps[4]["result"], json!({}));
    }
}
