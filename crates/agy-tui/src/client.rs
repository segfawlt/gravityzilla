use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agy_protocol::config_dto::PiAgyConfig;
use agy_protocol::session::{
    ElicitationReplyRequest, MarginSummary, SessionDetailEnvelope, SessionSummaryLite,
    WebChatImportEntry,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, AgyCommandResponse, BootstrapResponse, BtwActionRequest,
    BtwActionResponse, CreateSessionRequest, DialogReplyRequest, FolderCandidateDto, HubEnvelope,
    LaunchCwdAction, MarkReadRequest, OpenWebChatRequest, PatchSessionModelRequest,
    PatchTriageRequest, RenameSessionRequest, ResolveLaunchCwdRequest, SendPromptRequest,
    SetCapabilitiesRequest, WorkspaceActionRequest, WorkspaceActionResponse,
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

const HEALTH_TIMEOUT: Duration = Duration::from_millis(1500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(15);
const SSE_FRAME_TIMEOUT: Duration = Duration::from_secs(90);

fn systemd_listen_contains_socket(listen_output: &str, sock_path: &Path) -> bool {
    listen_output
        .split_whitespace()
        .any(|tok| Path::new(tok) == sock_path)
}

async fn run_systemctl_user(args: &[&str]) -> Result<std::process::Output, String> {
    let mut cmd = tokio::process::Command::new("systemctl");
    cmd.arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let fut = cmd.output();
    match tokio::time::timeout(Duration::from_secs(2), fut).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("systemctl {} spawn failed: {e}", args.join(" "))),
        Err(_) => Err(format!("systemctl {} timed out", args.join(" "))),
    }
}

async fn systemd_manages_unix_socket_async(sock_path: &Path) -> bool {
    let Ok(active) = run_systemctl_user(&["is-active", "--quiet", "agy-hub.socket"]).await else {
        return false;
    };
    if !active.status.success() {
        return false;
    }
    let Ok(out) = run_systemctl_user(&["show", "-p", "Listen", "--value", "agy-hub.socket"]).await
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    systemd_listen_contains_socket(&String::from_utf8_lossy(&out.stdout), sock_path)
}

fn canonicalize_sock_path(path: &Path) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    match std::fs::canonicalize(parent) {
        Ok(canon_parent) => canon_parent.join(name),
        Err(_) => path.to_path_buf(),
    }
}

fn is_connect_socket_missing_or_refused(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.starts_with("uds connect ")
        && (lower.contains("no such file")
            || lower.contains("refused")
            || lower.contains("enoent")
            || lower.contains("econnrefused"))
}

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

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_default_sock_path_from_env(
    xdg_runtime: Option<&Path>,
    xdg_state: Option<&Path>,
    home: &Path,
) -> PathBuf {
    let state_dir = xdg_state
        .filter(|p| p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("agy");
    let runtime_dir = xdg_runtime
        .filter(|p| p.is_absolute())
        .map(|p| p.join("agy"))
        .unwrap_or(state_dir);
    runtime_dir.join("hub.sock")
}

pub fn resolve_default_sock_path() -> PathBuf {
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_runtime = non_empty_env_path("XDG_RUNTIME_DIR");
    let xdg_state = non_empty_env_path("XDG_STATE_HOME");
    resolve_default_sock_path_from_env(xdg_runtime.as_deref(), xdg_state.as_deref(), &home)
}

fn percent_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0').to_ascii_uppercase());
            out.push(char::from_digit((b & 0x0f) as u32, 16).unwrap_or('0').to_ascii_uppercase());
        }
    }
    out
}

#[derive(Debug, Clone)]
pub enum Transport {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

#[derive(Debug, Clone)]
pub struct HubCasError {
    pub message: String,
    pub latest: Option<Box<SessionSummaryLite>>,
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

    pub fn resolve_default() -> Result<Self, String> {
        let default_sock = resolve_default_sock_path();
        Self::from_paths(&default_sock)
    }

    pub fn from_paths(sock_path: impl AsRef<Path>) -> Result<Self, String> {
        Self::from_env_with_fallback(
            std::env::var("AGY_HUB_URL").ok().as_deref(),
            std::env::var("AGY_HUB_SOCK").ok().as_deref(),
            sock_path.as_ref(),
        )
    }

    pub fn from_env_with_fallback(
        hub_url: Option<&str>,
        hub_sock: Option<&str>,
        fallback_sock: &Path,
    ) -> Result<Self, String> {
        if let Some(raw) = hub_url.map(str::trim).filter(|s| !s.is_empty()) {
            return Self::from_url(raw);
        }
        if let Some(raw_sock) = hub_sock.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(Self::from_unix(PathBuf::from(raw_sock)));
        }
        Ok(Self::from_unix(fallback_sock.to_path_buf()))
    }

    pub fn transport(&self) -> &Transport {
        &self.transport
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
        let mut last_err = match self.health().await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        if let Transport::Unix(ref sock_path) = self.transport {
            let is_default_sock =
                canonicalize_sock_path(sock_path) == canonicalize_sock_path(&resolve_default_sock_path());
            if is_default_sock {
                let _ = run_systemctl_user(&["start", "agy-hub.socket"]).await;
                if systemd_manages_unix_socket_async(sock_path).await {
                    if sock_path.exists() {
                        let deadline = std::time::Instant::now() + Duration::from_secs(3);
                        loop {
                            match self.health().await {
                                Ok(()) => return Ok(()),
                                Err(e) => last_err = e,
                            }
                            if std::time::Instant::now() >= deadline {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                    let should_restart =
                        !sock_path.exists() || is_connect_socket_missing_or_refused(&last_err);
                    if !should_restart {
                        return Err(last_err);
                    }
                    match run_systemctl_user(&["restart", "agy-hub.socket"]).await {
                        Ok(out) if out.status.success() => {}
                        Ok(out) => {
                            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            return Err(format!(
                                "systemctl --user restart agy-hub.socket failed ({}): {}",
                                out.status,
                                if stderr.is_empty() { &last_err } else { &stderr }
                            ));
                        }
                        Err(e) => return Err(format!("{e} (last health error: {last_err})")),
                    }
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    loop {
                        match self.health().await {
                            Ok(()) => return Ok(()),
                            Err(e) => last_err = e,
                        }
                        if std::time::Instant::now() >= deadline {
                            return Err(last_err);
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }

            if let Ok(()) = self.health().await {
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

            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                match self.health().await {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = e,
                }
                if std::time::Instant::now() >= deadline {
                    return Err(last_err);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Err(last_err)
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
        self.send_raw_with_extra_headers(method, path_and_query, body_bytes, &[], timeout)
            .await
    }

    async fn send_raw_with_extra_headers(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
        extra_headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<(StatusCode, HeaderMap, Incoming), String> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", "localhost")
            .header("content-type", "application/json");
        for (name, val) in extra_headers {
            builder = builder.header(*name, val.as_str());
        }
        let req = builder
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
            return Err(format_http_status_error(status, path, &txt));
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

    pub async fn post_config(&self, cfg: &PiAgyConfig) -> Result<PiAgyConfig, String> {
        self.request_json(Method::POST, "/v1/config", Some(Self::encode_body(cfg)?))
            .await
    }

    pub async fn reload_config(&self) -> Result<AgyCommandResponse, String> {
        self.agy_command(&AgyCommandRequest::ReloadConfig).await
    }

    pub async fn get_session_page(
        &self,
        id: &str,
        limit: Option<usize>,
        before_id: Option<&str>,
    ) -> Result<SessionDetailEnvelope, String> {
        let encoded = percent_encode_component(id);
        let mut params = Vec::new();
        if let Some(lim) = limit {
            params.push(format!("limit={lim}"));
        }
        if let Some(before) = before_id.filter(|s| !s.is_empty()) {
            params.push(format!("before_id={}", percent_encode_component(before)));
        }
        let path = if params.is_empty() {
            format!("/v1/sessions/{encoded}")
        } else {
            format!("/v1/sessions/{encoded}?{}", params.join("&"))
        };
        self.request_json(Method::GET, &path, None).await
    }

    pub async fn get_session_detail(&self, session_id: &str) -> Result<SessionDetailEnvelope, String> {
        self.get_session_page(session_id, None, None).await
    }

    pub async fn get_session_margin(&self, session_id: &str) -> Result<MarginSummary, String> {
        let encoded = percent_encode_component(session_id);
        let path = format!("/v1/sessions/{encoded}/margin");
        self.request_json(Method::GET, &path, None).await
    }

    pub async fn mark_read(
        &self,
        session_id: &str,
        up_to_seq: u64,
    ) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        let path = format!("/v1/sessions/{encoded}/read");
        self.request_json(
            Method::POST,
            &path,
            Some(Self::encode_body(&MarkReadRequest { up_to_seq })?),
        )
        .await
    }

    pub async fn create_session(
        &self,
        req: &CreateSessionRequest,
    ) -> Result<SessionSummaryLite, String> {
        self.request_json(Method::POST, "/v1/sessions", Some(Self::encode_body(req)?))
            .await
    }

    pub async fn rename_session(
        &self,
        session_id: &str,
        req: &RenameSessionRequest,
    ) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/rename"),
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn archive_session(&self, session_id: &str) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/archive"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn unarchive_session(&self, session_id: &str) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/unarchive"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn delete_session_cas(
        &self,
        session_id: &str,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    ) -> Result<(), String> {
        self.delete_session_cas_sync(session_id, expected_rev, only_if_empty)
            .await
            .map_err(|e| e.message)
    }

    pub async fn delete_session_cas_sync(
        &self,
        session_id: &str,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    ) -> Result<(), HubCasError> {
        let encoded = percent_encode_component(session_id);
        let mut params = Vec::new();
        if let Some(rev) = expected_rev {
            params.push(format!("expected_rev={rev}"));
        }
        if only_if_empty {
            params.push("only_if_empty=true".to_string());
        }
        let path = if params.is_empty() {
            format!("/v1/sessions/{encoded}")
        } else {
            format!("/v1/sessions/{encoded}?{}", params.join("&"))
        };
        let (status, body) = self
            .send_raw(Method::DELETE, &path, Bytes::new())
            .await
            .map_err(|message| HubCasError {
                message,
                latest: None,
            })?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "delete_session_cas body")
                .await
                .map_err(|message| HubCasError {
                    message,
                    latest: None,
                })?;
        if status.is_success() {
            Ok(())
        } else if status == StatusCode::CONFLICT {
            Err(HubCasError {
                message: format_conflict_error("delete_session_cas", status, &collected),
                latest: extract_conflict_latest(&collected).map(Box::new),
            })
        } else {
            Err(HubCasError {
                message: format!(
                    "delete_session_cas failed ({status}): {}",
                    String::from_utf8_lossy(&collected)
                ),
                latest: None,
            })
        }
    }

    pub async fn cancel_turn(&self, session_id: &str) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/cancel"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn btw_action(
        &self,
        session_id: &str,
        req: &BtwActionRequest,
    ) -> Result<BtwActionResponse, String> {
        self.btw_action_with_status(session_id, req)
            .await
            .map_err(|(_, msg)| msg)
    }

    pub async fn btw_action_with_status(
        &self,
        session_id: &str,
        req: &BtwActionRequest,
    ) -> Result<BtwActionResponse, (Option<StatusCode>, String)> {
        let encoded = percent_encode_component(session_id);
        let path = format!("/v1/sessions/{encoded}/btw");
        let payload = Self::encode_body(req).map_err(|e| (None, e))?;
        let (status, body) = self
            .send_raw(Method::POST, &path, payload)
            .await
            .map_err(|e| (None, e))?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, &format!("read body {path}"))
                .await
                .map_err(|e| (None, e))?;
        if !status.is_success() {
            let txt = String::from_utf8_lossy(&collected);
            return Err((Some(status), format_http_status_error(status, &path, &txt)));
        }
        serde_json::from_slice::<BtwActionResponse>(&collected)
            .map_err(|e| (Some(status), format!("decode json {path}: {e}")))
    }

    pub async fn send_prompt(
        &self,
        session_id: &str,
        req: &SendPromptRequest,
    ) -> Result<(), String> {
        let encoded = percent_encode_component(session_id);
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/sessions/{encoded}/prompt"),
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

    pub async fn patch_model(
        &self,
        session_id: &str,
        req: &PatchSessionModelRequest,
    ) -> Result<SessionSummaryLite, String> {
        self.patch_model_cas(session_id, req)
            .await
            .map_err(|e| e.message)
    }

    pub async fn patch_model_cas(
        &self,
        session_id: &str,
        req: &PatchSessionModelRequest,
    ) -> Result<SessionSummaryLite, HubCasError> {
        let encoded = percent_encode_component(session_id);
        let payload = Self::encode_body(req).map_err(|message| HubCasError {
            message,
            latest: None,
        })?;
        let (status, body) = self
            .send_raw(
                Method::PATCH,
                &format!("/v1/sessions/{encoded}/model"),
                payload,
            )
            .await
            .map_err(|message| HubCasError {
                message,
                latest: None,
            })?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_model body")
                .await
                .map_err(|message| HubCasError {
                    message,
                    latest: None,
                })?;
        if status.is_success() {
            serde_json::from_slice::<SessionSummaryLite>(&collected).map_err(|e| HubCasError {
                message: format!("decode patch_model: {e}"),
                latest: None,
            })
        } else if status == StatusCode::CONFLICT {
            Err(HubCasError {
                message: format_conflict_error("patch_model", status, &collected),
                latest: extract_conflict_latest(&collected).map(Box::new),
            })
        } else {
            Err(HubCasError {
                message: format!(
                    "patch_model failed ({status}): {}",
                    String::from_utf8_lossy(&collected)
                ),
                latest: None,
            })
        }
    }

    pub async fn patch_model_non_strict(
        &self,
        session_id: &str,
        req: &PatchSessionModelRequest,
    ) -> Result<Option<SessionSummaryLite>, String> {
        let encoded = percent_encode_component(session_id);
        let (status, body) = self
            .send_raw(
                Method::PATCH,
                &format!("/v1/sessions/{encoded}/model"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_model body").await?;
        if status.is_success() {
            let summary = serde_json::from_slice::<SessionSummaryLite>(&collected)
                .map_err(|e| format!("decode patch_model: {e}"))?;
            Ok(Some(summary))
        } else if status == StatusCode::CONFLICT {
            Ok(None)
        } else {
            Err(format!(
                "patch_model failed ({status}): {}",
                String::from_utf8_lossy(&collected)
            ))
        }
    }

    pub async fn patch_triage(
        &self,
        session_id: &str,
        req: &PatchTriageRequest,
    ) -> Result<SessionSummaryLite, String> {
        self.patch_triage_cas(session_id, req)
            .await
            .map_err(|e| e.message)
    }

    pub async fn patch_triage_cas(
        &self,
        session_id: &str,
        req: &PatchTriageRequest,
    ) -> Result<SessionSummaryLite, HubCasError> {
        let encoded = percent_encode_component(session_id);
        let payload = Self::encode_body(req).map_err(|message| HubCasError {
            message,
            latest: None,
        })?;
        let (status, body) = self
            .send_raw(
                Method::PATCH,
                &format!("/v1/sessions/{encoded}/triage"),
                payload,
            )
            .await
            .map_err(|message| HubCasError {
                message,
                latest: None,
            })?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_triage body")
                .await
                .map_err(|message| HubCasError {
                    message,
                    latest: None,
                })?;
        if status.is_success() {
            serde_json::from_slice::<SessionSummaryLite>(&collected).map_err(|e| HubCasError {
                message: format!("decode patch_triage: {e}"),
                latest: None,
            })
        } else {
            let latest = if status == StatusCode::CONFLICT {
                extract_conflict_latest(&collected).map(Box::new)
            } else {
                None
            };
            Err(HubCasError {
                message: format_conflict_error("patch_triage", status, &collected),
                latest,
            })
        }
    }

    pub async fn set_capabilities(
        &self,
        session_id: &str,
        req: &SetCapabilitiesRequest,
    ) -> Result<SessionSummaryLite, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/capabilities"),
            Some(Self::encode_body(req)?),
        )
        .await
    }

    pub async fn pin_model(&self, model_id: &str) -> Result<Vec<String>, String> {
        #[derive(serde::Deserialize)]
        struct PinResp {
            pinned_model_ids: Vec<String>,
        }
        let encoded = percent_encode_component(model_id);
        let resp: PinResp = self
            .request_json(Method::PUT, &format!("/v1/catalog/pins/{encoded}"), None)
            .await?;
        Ok(resp.pinned_model_ids)
    }

    pub async fn unpin_model(&self, model_id: &str) -> Result<Vec<String>, String> {
        #[derive(serde::Deserialize)]
        struct PinResp {
            pinned_model_ids: Vec<String>,
        }
        let encoded = percent_encode_component(model_id);
        let resp: PinResp = self
            .request_json(Method::DELETE, &format!("/v1/catalog/pins/{encoded}"), None)
            .await?;
        Ok(resp.pinned_model_ids)
    }

    pub async fn get_folders(
        &self,
        query: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<Vec<FolderCandidateDto>, String> {
        let mut params = Vec::new();
        if let Some(q) = query {
            params.push(format!("q={}", percent_encode_component(q)));
        }
        if let Some(c) = cwd {
            params.push(format!("cwd={}", percent_encode_component(c)));
        }
        let path = if params.is_empty() {
            "/v1/folders".to_string()
        } else {
            format!("/v1/folders?{}", params.join("&"))
        };
        self.request_json(Method::GET, &path, None).await
    }

    pub async fn resolve_launch_cwd(&self, cwd: &str) -> Result<LaunchCwdAction, String> {
        self.request_json(
            Method::POST,
            "/v1/folders/resolve-launch",
            Some(Self::encode_body(&ResolveLaunchCwdRequest {
                cwd: cwd.to_string(),
            })?),
        )
        .await
    }

    pub async fn reply_dialog(
        &self,
        request_id: &str,
        req: &DialogReplyRequest,
    ) -> Result<StatusCode, String> {
        let encoded = percent_encode_component(request_id);
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/dialogs/{encoded}/reply"),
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
        self.reply_elicitation_detail(request_id, req)
            .await
            .map(|(status, _)| status)
    }

    pub async fn reply_elicitation_detail(
        &self,
        request_id: &str,
        req: &ElicitationReplyRequest,
    ) -> Result<(StatusCode, Option<String>), String> {
        let encoded = percent_encode_component(request_id);
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/elicitations/{encoded}/reply"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_elicitation body").await?;
        let detail = if status.is_success() {
            None
        } else {
            serde_json::from_slice::<serde_json::Value>(&collected)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .or_else(|| {
                    let s = String::from_utf8_lossy(&collected).trim().to_string();
                    (!s.is_empty()).then_some(s)
                })
        };
        Ok((status, detail))
    }

    pub async fn reply_action(
        &self,
        toast_id: &str,
        req: &ActionReplyRequest,
    ) -> Result<StatusCode, String> {
        let encoded = percent_encode_component(toast_id);
        let (status, body) = self
            .send_raw(
                Method::POST,
                &format!("/v1/toasts/{encoded}/action"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ = Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_action body").await?;
        Ok(status)
    }

    pub async fn list_web_chats(&self) -> Result<Vec<WebChatImportEntry>, String> {
        self.request_json(Method::GET, "/v1/web-chats", None).await
    }

    pub async fn open_web_chat(
        &self,
        req: &OpenWebChatRequest,
    ) -> Result<SessionSummaryLite, String> {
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
        self.stream_events_with_timeout(since, tx, SSE_FRAME_TIMEOUT)
            .await
    }

    pub async fn stream_events_with_timeout(
        &self,
        since: Option<(u64, u64)>,
        tx: mpsc::UnboundedSender<HubEnvelope>,
        frame_timeout: Duration,
    ) -> Result<(), String> {
        let (uri, extra_headers) = match since {
            Some((ep, sq)) => (
                format!("/v1/events?since={ep}:{sq}"),
                vec![("Last-Event-ID", format!("{ep}:{sq}"))],
            ),
            None => ("/v1/events".to_string(), Vec::new()),
        };
        let (status, _headers, mut body) = self
            .send_raw_with_extra_headers(
                Method::GET,
                &uri,
                Bytes::new(),
                &extra_headers,
                REQUEST_TIMEOUT,
            )
            .await?;
        if !status.is_success() {
            return Err(format!("SSE /v1/events returned {status}"));
        }

        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        loop {
            let next_frame = tokio::time::timeout(frame_timeout, body.frame())
                .await
                .map_err(|_| format!("SSE frame timed out after {frame_timeout:?}"))?;
            let Some(frame_res) = next_frame else {
                return Err("SSE stream ended unexpectedly (EOF)".to_string());
            };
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

fn format_http_status_error(status: StatusCode, path: &str, body: &str) -> String {
    let detail = body.trim();
    match status {
        StatusCode::SERVICE_UNAVAILABLE => format!(
            "HTTP {status} on {path} (transient service unavailable, retry shortly): {detail}"
        ),
        StatusCode::FORBIDDEN => {
            format!("HTTP {status} on {path} (access denied): {detail}")
        }
        _ => format!("HTTP {status} on {path}: {detail}"),
    }
}

fn extract_conflict_latest(collected: &[u8]) -> Option<SessionSummaryLite> {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(collected)
        && let Some(latest_val) = val.get("latest")
        && let Ok(summary) = serde_json::from_value::<SessionSummaryLite>(latest_val.clone())
    {
        return Some(summary);
    }
    serde_json::from_slice::<SessionSummaryLite>(collected).ok()
}

fn format_conflict_error(op: &str, status: StatusCode, collected: &[u8]) -> String {
    let prefix = if status == StatusCode::CONFLICT {
        format!("{op} conflict ({status})")
    } else {
        format!("{op} failed ({status})")
    };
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
                return format!("{prefix}: {e}: {r}");
            }
            (Some(e), _) => return format!("{prefix}: {e}"),
            (None, Some(r)) => return format!("{prefix}: {r}"),
            (None, None) => {}
        }
    }
    if let Ok(summary) = serde_json::from_slice::<SessionSummaryLite>(collected) {
        if summary.lifecycle.is_archived() {
            return format!("{prefix}: session is archived");
        }
        return format!("{prefix}: stale triage_rev (latest rev={})", summary.triage.rev);
    }
    let txt = String::from_utf8_lossy(collected);
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        prefix
    } else {
        format!("{prefix}: {trimmed}")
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
    fn from_env_with_fallback_honors_url_then_agy_hub_sock_then_fallback() {
        let fb = Path::new("/run/user/1000/agy/hub.sock");

        let c_url = HubClient::from_env_with_fallback(
            Some("http://127.0.0.1:8788"),
            Some("/tmp/override.sock"),
            fb,
        )
        .unwrap();
        assert!(matches!(c_url.transport(), Transport::Tcp(_)));

        let c_sock = HubClient::from_env_with_fallback(
            Some("  "),
            Some("/tmp/override.sock"),
            fb,
        )
        .unwrap();
        assert!(
            matches!(c_sock.transport(), Transport::Unix(p) if p == Path::new("/tmp/override.sock"))
        );

        let c_fb = HubClient::from_env_with_fallback(None, Some(""), fb).unwrap();
        assert!(matches!(c_fb.transport(), Transport::Unix(p) if p == fb));
    }

    #[test]
    fn resolve_default_sock_path_uses_xdg_runtime_then_state_then_home() {
        assert_eq!(
            resolve_default_sock_path_from_env(
                Some(Path::new("/run/user/1000")),
                Some(Path::new("/var/state")),
                Path::new("/home/u"),
            ),
            PathBuf::from("/run/user/1000/agy/hub.sock")
        );
        assert_eq!(
            resolve_default_sock_path_from_env(
                None,
                Some(Path::new("/var/state")),
                Path::new("/home/u"),
            ),
            PathBuf::from("/var/state/agy/hub.sock")
        );
        assert_eq!(
            resolve_default_sock_path_from_env(None, None, Path::new("/home/u")),
            PathBuf::from("/home/u/.local/state/agy/hub.sock")
        );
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
            elapsed < Duration::from_millis(2500),
            "health() took {elapsed:?}"
        );
        server.abort();
        let _ = std::fs::remove_file(&sock_path);
    }

    #[tokio::test]
    async fn patch_model_strict_returns_conflict_err_while_non_strict_returns_none() {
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
        let req = PatchSessionModelRequest {
            model_id: Some("gemini-2.5-pro".into()),
            ..Default::default()
        };

        let non_strict = client.patch_model_non_strict("s1", &req).await.unwrap();
        assert!(non_strict.is_none());

        let strict_err = client.patch_model("s1", &req).await.unwrap_err();
        assert!(
            strict_err.contains("locked") && strict_err.contains("model locked by desktop"),
            "unexpected conflict error: {strict_err}"
        );

        server.await.unwrap();
    }

    #[tokio::test]
    async fn patch_triage_cas_extracts_latest_summary_on_409_without_raw_json_dump() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut latest_summary = SessionSummaryLite {
            id: agy_protocol::session::SessionId::from("sess-4"),
            rev: 9,
            ..Default::default()
        };
        latest_summary.triage.rev = 5;
        let body = serde_json::to_string(&latest_summary).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        });

        let client = HubClient::from_url(&format!("http://{addr}")).unwrap();
        let err = client
            .patch_triage_cas(
                "sess-4",
                &PatchTriageRequest {
                    expected_triage_rev: 1,
                    parked: Some(true),
                    cluster: None,
                    waiting_on: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.message.contains("stale triage_rev (latest rev=5)")
                && !err.message.contains("\"lifecycle\""),
            "unexpected conflict message: {}",
            err.message
        );
        let latest = err.latest.expect("expected latest SessionSummaryLite on 409");
        assert_eq!(latest.id.as_str(), "sess-4");
        assert_eq!(latest.triage.rev, 5);

        server.await.unwrap();
    }

    #[tokio::test]
    async fn stream_events_sends_last_event_id_and_returns_err_on_eof_and_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (hdr_tx, hdr_rx) = tokio::sync::oneshot::channel::<String>();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = hdr_tx.send(req_text);
            let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await.unwrap();

            let (mut stream2, _) = listener.accept().await.unwrap();
            let _ = stream2.read(&mut buf).await;
            let resp2 = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
            stream2.write_all(resp2.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        });

        let client = HubClient::from_url(&format!("http://{addr}")).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();

        let eof_err = client.stream_events(Some((7, 42)), tx.clone()).await.unwrap_err();
        assert!(eof_err.contains("EOF"), "expected EOF error, got {eof_err}");

        let raw_req = hdr_rx.await.unwrap().to_ascii_lowercase();
        assert!(
            raw_req.contains("last-event-id: 7:42"),
            "missing Last-Event-ID header in request:\n{raw_req}"
        );

        let timeout_err = client
            .stream_events_with_timeout(Some((7, 42)), tx, Duration::from_millis(80))
            .await
            .unwrap_err();
        assert!(
            timeout_err.contains("timed out"),
            "expected timeout error, got {timeout_err}"
        );

        server.await.unwrap();
    }

    #[tokio::test]
    async fn status_errors_distinguish_503_from_403_and_btw_exposes_404() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (code, body) in [
                ("503 Service Unavailable", "tailscale lookup failed"),
                ("403 Forbidden", "unauthorized peer"),
                ("404 Not Found", "tab not found"),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {code}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = HubClient::from_url(&format!("http://{addr}")).unwrap();
        let e503 = client.bootstrap().await.unwrap_err();
        assert!(
            e503.contains("503") && e503.contains("transient"),
            "unexpected 503 error: {e503}"
        );
        let e403 = client.bootstrap().await.unwrap_err();
        assert!(
            e403.contains("403") && e403.contains("access denied"),
            "unexpected 403 error: {e403}"
        );
        let (status, e404) = client
            .btw_action_with_status(
                "s1",
                &BtwActionRequest::SelectTab {
                    tab_id: "stale".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(status, Some(StatusCode::NOT_FOUND));
        assert!(e404.contains("404"), "unexpected 404 error: {e404}");

        server.await.unwrap();
    }
}
