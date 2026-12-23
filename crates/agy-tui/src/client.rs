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
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;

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

            let home_bin = std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".local/bin/agy-hub"))
                .filter(|p| p.is_file());
            let bin = home_bin.unwrap_or_else(|| PathBuf::from("agy-hub"));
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
        let req = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(body_bytes))
            .map_err(|e| format!("request build error: {e}"))?;

        match &self.transport {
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
                Ok((resp.status(), resp.into_body()))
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
                Ok((resp.status(), resp.into_body()))
            }
        }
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
        let collected = body
            .collect()
            .await
            .map_err(|e| format!("read body {path}: {e}"))?
            .to_bytes();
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
        let (status, body) = self
            .send_raw(Method::GET, "/v1/health", Bytes::new())
            .await?;
        let _ = body.collect().await;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("health check returned {status}"))
        }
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
        self.request_json(Method::GET, &format!("/v1/sessions/{session_id}"), None)
            .await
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
        let collected = body
            .collect()
            .await
            .map_err(|e| format!("delete_session body: {e}"))?
            .to_bytes();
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
        let collected = body
            .collect()
            .await
            .map_err(|e| format!("prompt body: {e}"))?
            .to_bytes();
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
        let collected = body
            .collect()
            .await
            .map_err(|e| format!("update_model body: {e}"))?
            .to_bytes();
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
        let _ = body.collect().await;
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
        let _ = body.collect().await;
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
        let _ = body.collect().await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_url_enforces_loopback_http() {
        assert!(HubClient::from_url("http://100.64.0.5:8788").is_err());
        assert!(HubClient::from_url("http://127.0.0.1:8788").is_ok());
    }
}
