use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agy_core::config::AgyHubPaths;
use agy_core::pi_config::PiAgyConfig;
use agy_core::types::{
    ActionReplyRequest, AgyCommandRequest, AgyCommandResponse, BootstrapResponse,
    BtwActionRequest, BtwActionResponse, CreateSessionRequest, DialogReplyRequest,
    ElicitationReplyRequest, HubEnvelope, OpenWebChatRequest, RenameSessionRequest,
    SendPromptRequest, SessionDetail, SessionSummary, UpdateModelRequest, WebChatImportEntry,
    WorkspaceActionRequest, WorkspaceActionResponse,
};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;

const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(15);

pub fn resolve_hub_binary_path(current_exe: Option<&Path>, home: Option<&Path>) -> PathBuf {
    if let Some(sibling) = current_exe
        .and_then(|p| p.parent().map(|d| d.join("agy-hub")))
        .filter(|p| p.is_file())
    {
        return sibling;
    }
    if let Some(home_bin) = home
        .map(|h| h.join(".local/bin/agy-hub"))
        .filter(|p| p.is_file())
    {
        return home_bin;
    }
    PathBuf::from("agy-hub")
}

#[derive(Debug, Clone)]
pub enum Transport {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

#[derive(Debug, Clone)]
pub struct HubClient {
    transport: Transport,
}

impl HubClient {
    pub fn from_unix(sock_path: impl Into<PathBuf>) -> Self {
        Self {
            transport: Transport::Unix(sock_path.into()),
        }
    }

    pub fn from_paths(paths: &AgyHubPaths) -> Result<Self, String> {
        if let Ok(raw) = std::env::var("AGY_HUB_URL")
            && !raw.trim().is_empty()
        {
            return Self::from_url(&raw);
        }
        Ok(Self::from_unix(paths.sock_path.clone()))
    }

    pub fn from_url(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.starts_with("https://") {
            return Err(
                "https:// is not supported by local HubClient; connect via unix:// or loopback http://"
                    .to_string(),
            );
        }
        if let Some(rest) = trimmed.strip_prefix("unix://") {
            if rest.is_empty() {
                return Err("unix:// URL requires a socket path".to_string());
            }
            return Ok(Self {
                transport: Transport::Unix(PathBuf::from(rest)),
            });
        }
        if let Some(rest) = trimmed.strip_prefix("http://") {
            let authority = rest.split('/').next().unwrap_or("");
            let addr: SocketAddr = authority
                .parse()
                .map_err(|e| format!("invalid http:// socket address '{authority}': {e}"))?;
            if !addr.ip().is_loopback() {
                return Err(format!(
                    "http:// hub URL must target a loopback IP, got '{}'",
                    addr.ip()
                ));
            }
            return Ok(Self {
                transport: Transport::Tcp(addr),
            });
        }
        if Path::new(trimmed).is_absolute() {
            return Ok(Self {
                transport: Transport::Unix(PathBuf::from(trimmed)),
            });
        }
        Err(format!("unsupported hub URL '{trimmed}'"))
    }

    pub async fn ensure_hub_running(&self) -> Result<(), String> {
        if self.health().await.is_ok() {
            return Ok(());
        }
        if matches!(self.transport, Transport::Unix(_)) {
            let _ = tokio::process::Command::new("systemctl")
                .args(["--user", "start", "agy-hub.socket"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;

            if self.health().await.is_ok() {
                return Ok(());
            }

            let current_exe = std::env::current_exe().ok();
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let bin = resolve_hub_binary_path(current_exe.as_deref(), home.as_deref());
            let _ = std::process::Command::new(bin)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();

            for _ in 0..30 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if self.health().await.is_ok() {
                    return Ok(());
                }
            }
        }
        self.health().await
    }

    async fn send_raw(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
    ) -> Result<(StatusCode, Incoming), String> {
        let (status, _headers, body) = self
            .send_raw_with_headers(method, path_and_query, body_bytes, REQUEST_TIMEOUT)
            .await?;
        Ok((status, body))
    }

    async fn send_raw_with_timeout(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
        timeout: Duration,
    ) -> Result<(StatusCode, Incoming), String> {
        let (status, _headers, body) = self
            .send_raw_with_headers(method, path_and_query, body_bytes, timeout)
            .await?;
        Ok((status, body))
    }

    async fn send_raw_with_headers(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
        timeout: Duration,
    ) -> Result<(StatusCode, HeaderMap, Incoming), String> {
        let req = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(body_bytes))
            .map_err(|e| format!("request build error: {e}"))?;

        let transport = &self.transport;
        let send_fut = async move {
            match transport {
                Transport::Unix(sock) => {
                    let stream = UnixStream::connect(sock)
                        .await
                        .map_err(|e| format!("uds connect {}: {e}", sock.display()))?;
                    let (mut sender, conn) =
                        hyper::client::conn::http1::handshake(TokioIo::new(stream))
                            .await
                            .map_err(|e| format!("http1 uds handshake: {e}"))?;
                    tokio::spawn(async move {
                        let _ = conn.await;
                    });
                    let resp = sender
                        .send_request(req)
                        .await
                        .map_err(|e| format!("http1 uds request {path_and_query}: {e}"))?;
                    let (parts, body) = resp.into_parts();
                    Ok((parts.status, parts.headers, body))
                }
                Transport::Tcp(addr) => {
                    let stream = TcpStream::connect(addr)
                        .await
                        .map_err(|e| format!("tcp connect {addr}: {e}"))?;
                    let (mut sender, conn) =
                        hyper::client::conn::http1::handshake(TokioIo::new(stream))
                            .await
                            .map_err(|e| format!("http1 tcp handshake: {e}"))?;
                    tokio::spawn(async move {
                        let _ = conn.await;
                    });
                    let resp = sender
                        .send_request(req)
                        .await
                        .map_err(|e| format!("http1 tcp request {path_and_query}: {e}"))?;
                    let (parts, body) = resp.into_parts();
                    Ok((parts.status, parts.headers, body))
                }
            }
        };

        tokio::time::timeout(timeout, send_fut)
            .await
            .map_err(|_| format!("request {path_and_query} timed out after {timeout:?}"))?
    }

    async fn collect_body_with_timeout(
        body: Incoming,
        timeout: Duration,
        label: &str,
    ) -> Result<Bytes, String> {
        let collected = tokio::time::timeout(timeout, body.collect())
            .await
            .map_err(|_| format!("{label}: body timed out after {timeout:?}"))?
            .map_err(|e| format!("{label}: {e}"))?;
        Ok(collected.to_bytes())
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        payload: Option<Bytes>,
    ) -> Result<T, String> {
        let (status, body) = self
            .send_raw(method, path, payload.unwrap_or_default())
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, &format!("read body {path}"))
                .await?;
        if !status.is_success() {
            let txt = String::from_utf8_lossy(&collected);
            return Err(format!("HTTP {status} on {path}: {txt}"));
        }
        serde_json::from_slice::<T>(&collected)
            .map_err(|e| format!("decode json {path}: {e}"))
    }

    fn encode_body<B: Serialize>(val: &B) -> Result<Bytes, String> {
        serde_json::to_vec(val)
            .map(Bytes::from)
            .map_err(|e| format!("encode json: {e}"))
    }

    pub async fn health(&self) -> Result<(), String> {
        let probe = async {
            let (status, body) = self
                .send_raw_with_timeout(Method::GET, "/v1/health", Bytes::new(), HEALTH_TIMEOUT)
                .await?;
            let _ = body.collect().await;
            if status.is_success() {
                Ok(())
            } else {
                Err(format!("health check returned {status}"))
            }
        };
        tokio::time::timeout(HEALTH_TIMEOUT, probe)
            .await
            .map_err(|_| format!("health check timed out after {HEALTH_TIMEOUT:?}"))?
    }

    pub async fn bootstrap(&self) -> Result<BootstrapResponse, String> {
        self.request_json(Method::GET, "/v1/bootstrap", None).await
    }

    pub async fn get_config(&self) -> Result<PiAgyConfig, String> {
        self.request_json(Method::GET, "/v1/config", None).await
    }

    pub async fn update_config(&self, cfg: &PiAgyConfig) -> Result<PiAgyConfig, String> {
        self.request_json(Method::POST, "/v1/config", Some(Self::encode_body(cfg)?))
            .await
    }

    pub async fn get_session(&self, session_id: &str) -> Result<SessionDetail, String> {
        let (det, _) = self.get_session_with_cursor(session_id).await?;
        Ok(det)
    }

    pub async fn get_session_with_cursor(
        &self,
        session_id: &str,
    ) -> Result<(SessionDetail, Option<(u64, u64)>), String> {
        let path = format!("/v1/sessions/{session_id}");
        let (status, headers, body) = self
            .send_raw_with_headers(Method::GET, &path, Bytes::new(), REQUEST_TIMEOUT)
            .await?;
        let cursor = headers
            .get("x-agy-snapshot-seq")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split_once(':'))
            .and_then(|(ep, sq)| Some((ep.parse().ok()?, sq.parse().ok()?)));
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, &format!("read body {path}"))
                .await?;
        if !status.is_success() {
            let txt = String::from_utf8_lossy(&collected);
            return Err(format!("HTTP {status} on {path}: {txt}"));
        }
        let det = serde_json::from_slice::<SessionDetail>(&collected)
            .map_err(|e| format!("decode json {path}: {e}"))?;
        Ok((det, cursor))
    }

    pub async fn activate_session(&self, session_id: &str) -> Result<SessionSummary, String> {
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{session_id}/activate"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn create_session(
        &self,
        req: &CreateSessionRequest,
    ) -> Result<SessionSummary, String> {
        self.request_json(Method::POST, "/v1/sessions", Some(Self::encode_body(req)?))
            .await
    }

    pub async fn rename_session(
        &self,
        session_id: &str,
        req: &RenameSessionRequest,
    ) -> Result<SessionSummary, String> {
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{session_id}/rename"),
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn archive_session(&self, session_id: &str) -> Result<SessionSummary, String> {
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{session_id}/archive"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<(), String> {
        let (status, body) = self
            .send_raw(
                Method::DELETE,
                &format!("/v1/sessions/{session_id}"),
                Bytes::new(),
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "delete_session body").await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!(
                "delete_session failed ({status}): {}",
                String::from_utf8_lossy(&collected)
            ))
        }
    }

    pub async fn cancel_turn(&self, session_id: &str) -> Result<SessionSummary, String> {
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{session_id}/cancel"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn btw_action(
        &self,
        session_id: &str,
        req: &BtwActionRequest,
    ) -> Result<BtwActionResponse, String> {
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{session_id}/btw"),
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn send_prompt(
        &self,
        session_id: &str,
        req: &SendPromptRequest,
    ) -> Result<(), String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/sessions/{session_id}/prompt"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected = Self::collect_body_with_timeout(body, BODY_TIMEOUT, "prompt body").await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!(
                "prompt failed ({status}): {}",
                String::from_utf8_lossy(&collected)
            ))
        }
    }

    pub async fn update_model(
        &self,
        session_id: &str,
        req: &UpdateModelRequest,
    ) -> Result<Option<SessionSummary>, String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/sessions/{session_id}/model"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "update_model body").await?;
        if status.is_success() {
            let summary = serde_json::from_slice::<SessionSummary>(&collected)
                .map_err(|e| format!("decode update_model: {e}"))?;
            Ok(Some(summary))
        } else if status == StatusCode::CONFLICT {
            Ok(None)
        } else {
            Err(format!(
                "update_model failed ({status}): {}",
                String::from_utf8_lossy(&collected)
            ))
        }
    }

    pub async fn update_model_strict(
        &self,
        session_id: &str,
        req: &UpdateModelRequest,
    ) -> Result<SessionSummary, String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/sessions/{session_id}/model"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "update_model body").await?;
        if status.is_success() {
            serde_json::from_slice::<SessionSummary>(&collected)
                .map_err(|e| format!("decode update_model: {e}"))
        } else if status == StatusCode::CONFLICT {
            Err(format_conflict_error(status, &collected))
        } else {
            Err(format!(
                "update_model failed ({status}): {}",
                String::from_utf8_lossy(&collected)
            ))
        }
    }

    pub async fn reply_dialog(
        &self,
        request_id: &str,
        req: &DialogReplyRequest,
    ) -> Result<StatusCode, String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/dialogs/{request_id}/reply"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ = Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_dialog body").await?;
        Ok(status)
    }

    pub async fn reply_elicitation(
        &self,
        request_id: &str,
        req: &ElicitationReplyRequest,
    ) -> Result<StatusCode, String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/elicitations/{request_id}/reply"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_elicitation body").await?;
        Ok(status)
    }

    pub async fn reply_action(
        &self,
        toast_id: &str,
        req: &ActionReplyRequest,
    ) -> Result<StatusCode, String> {
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/toasts/{toast_id}/action"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ = Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_action body").await?;
        Ok(status)
    }

    pub async fn list_web_chats(&self) -> Result<Vec<WebChatImportEntry>, String> {
        self.request_json(Method::GET, "/v1/web-chats", None).await
    }

    pub async fn open_web_chat(&self, req: &OpenWebChatRequest) -> Result<SessionSummary, String> {
        self.request_json(
            Method::POST,
            "/v1/web-chats/open",
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn workspace_action(
        &self,
        req: &WorkspaceActionRequest,
    ) -> Result<WorkspaceActionResponse, String> {
        self.request_json(
            Method::POST,
            "/v1/workspaces",
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn agy_command(&self, req: &AgyCommandRequest) -> Result<AgyCommandResponse, String> {
        self.request_json(
            Method::POST,
            "/v1/agy/command",
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn stream_events(
        &self,
        since: Option<(u64, u64)>,
        tx: mpsc::UnboundedSender<HubEnvelope>,
    ) -> Result<(), String> {
        let uri = match since {
            Some((ep, sq)) => format!("/v1/events?since={ep}:{sq}"),
            None => "/v1/events".to_string(),
        };
        let (status, mut body) = self.send_raw(Method::GET, &uri, Bytes::new()).await?;
        if !status.is_success() {
            return Err(format!("SSE /v1/events returned {status}"));
        }

        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|e| format!("SSE frame read error: {e}"))?;
            if let Ok(chunk) = frame.into_data() {
                buf.extend_from_slice(&chunk);
                while let Some((end_idx, delim_len)) = find_sse_event_boundary(&buf) {
                    let raw_event = String::from_utf8_lossy(&buf[..end_idx]).into_owned();
                    buf.drain(..end_idx + delim_len);
                    if let Some(env) = parse_sse_envelope(&raw_event)
                        && tx.send(env).is_err()
                    {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn find_sse_event_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

pub fn parse_sse_envelope(raw_block: &str) -> Option<HubEnvelope> {
    let mut data_lines: Vec<&str> = Vec::new();
    for line in raw_block.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let joined = data_lines.join("\n");
    serde_json::from_str::<HubEnvelope>(&joined).ok()
}

fn format_conflict_error(status: StatusCode, collected: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(collected) {
        let err = val
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let reason = val
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (err, reason) {
            (Some(e), Some(r)) if e != r => {
                return format!("update_model conflict ({status}): {e}: {r}");
            }
            (Some(e), _) => return format!("update_model conflict ({status}): {e}"),
            (None, Some(r)) => return format!("update_model conflict ({status}): {r}"),
            (None, None) => {}
        }
    }
    let txt = String::from_utf8_lossy(collected);
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        format!("update_model conflict ({status})")
    } else {
        format!("update_model conflict ({status}): {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UnixListener};

    #[test]
    fn from_url_enforces_loopback_http() {
        assert!(HubClient::from_url("http://100.64.0.5:8788").is_err());
        assert!(HubClient::from_url("http://127.0.0.1:8788").is_ok());
    }

    #[test]
    fn resolve_hub_binary_path_prefers_sibling_then_home_then_path() {
        let root = std::env::temp_dir().join(format!(
            "agy_client_bin_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin_dir = root.join("bin");
        let home_dir = root.join("home");
        let local_bin = home_dir.join(".local/bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&local_bin).unwrap();

        let fake_exe = bin_dir.join("agy-tui");
        let sibling_hub = bin_dir.join("agy-hub");
        let home_hub = local_bin.join("agy-hub");

        std::fs::write(&fake_exe, b"").unwrap();
        assert_eq!(
            resolve_hub_binary_path(Some(&fake_exe), Some(&home_dir)),
            PathBuf::from("agy-hub")
        );

        std::fs::write(&home_hub, b"").unwrap();
        assert_eq!(
            resolve_hub_binary_path(Some(&fake_exe), Some(&home_dir)),
            home_hub
        );

        std::fs::write(&sibling_hub, b"").unwrap();
        assert_eq!(
            resolve_hub_binary_path(Some(&fake_exe), Some(&home_dir)),
            sibling_hub
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn health_times_out_on_stalled_uds_socket() {
        let sock_path = std::env::temp_dir().join(format!(
            "agy_stalled_{}_{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
                drop(stream);
            }
        });

        let client = HubClient::from_unix(&sock_path);
        let start = std::time::Instant::now();
        let res = client.health().await;
        let elapsed = start.elapsed();

        assert!(res.is_err());
        assert!(
            elapsed < Duration::from_millis(1500),
            "health() took {elapsed:?}"
        );
        server.abort();
        let _ = std::fs::remove_file(&sock_path);
    }

    #[tokio::test]
    async fn update_model_strict_returns_conflict_err_while_update_model_returns_none() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"error":"locked","reason":"model locked by desktop"}"#;
                let resp = format!(
                    "HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = HubClient::from_url(&format!("http://{addr}")).unwrap();
        let req = UpdateModelRequest {
            model_id: Some("gemini-2.5-pro".into()),
            desired_effort: None,
            mode: None,
            toggle_lock: false,
            toggle_pin_model_id: None,
            force_interrupt_expected_seq: None,
        };

        let non_strict = client.update_model("s1", &req).await.unwrap();
        assert!(non_strict.is_none());

        let strict_err = client.update_model_strict("s1", &req).await.unwrap_err();
        assert!(
            strict_err.contains("locked") && strict_err.contains("model locked by desktop"),
            "unexpected conflict error: {strict_err}"
        );

        server.await.unwrap();
    }
}
