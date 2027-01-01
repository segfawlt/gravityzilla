use std::fmt;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agy_protocol::config_dto::PiAgyConfig;
use agy_protocol::session::{
    ElicitationReplyRequest, MarginSummary, SessionDetailEnvelope, SessionSummaryLite,
    WebChatImportEntry,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, AgyCommandResponse, BootstrapResponse,
    BrowseFoldersResponse, BtwActionRequest, BtwActionResponse, CreateSessionRequest,
    DialogReplyRequest, FocusSessionRequest, FolderCandidateDto, HubEnvelope, LaunchCwdAction,
    MarkReadRequest, OpenWebChatRequest, PatchSessionModelRequest, PatchTriageRequest,
    QueueActionRequest, QueueActionResponse,
    RenameSessionRequest, ResolveLaunchCwdRequest, SendPromptRequest, SetCapabilitiesRequest,
    TurnRevertResponse, WorkspaceActionRequest, WorkspaceActionResponse,
};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

pub const DEFAULT_REMOTE_HTTPS_PORT: u16 = 9443;
const MAX_IDLE_HTTPS_CONNS: usize = 4;
const HTTPS_IDLE_TTL: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(1500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const UPLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BODY_TIMEOUT: Duration = Duration::from_secs(15);
const SSE_FRAME_TIMEOUT: Duration = Duration::from_secs(90);
const TAILSCALE_STATUS_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_TAILSCALE_STATUS_BYTES: usize = 2 * 1024 * 1024;

type Http1Sender = hyper::client::conn::http1::SendRequest<Full<Bytes>>;

pub struct HttpsEndpoint {
    host: String,
    port: u16,
    base_path: String,
    authority: String,
    tls_connector: TlsConnector,
    idle_pool: Mutex<Vec<(Http1Sender, Instant)>>,
}

impl fmt::Debug for HttpsEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpsEndpoint")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("base_path", &self.base_path)
            .field("authority", &self.authority)
            .finish()
    }
}

struct PooledHttpsHandle {
    endpoint: Arc<HttpsEndpoint>,
    sender: Option<Http1Sender>,
}

impl PooledHttpsHandle {
    fn return_idle(mut self) {
        if let Some(sender) = self.sender.take()
            && !sender.is_closed()
            && let Ok(mut pool) = self.endpoint.idle_pool.lock()
        {
            pool.retain(|(s, at)| !s.is_closed() && at.elapsed() < HTTPS_IDLE_TTL);
            if pool.len() < MAX_IDLE_HTTPS_CONNS {
                pool.push((sender, Instant::now()));
            }
        }
    }
}

fn response_requests_close(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn is_tailscale_magicdns_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return false;
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() < 3 {
        return false;
    }
    labels.iter().all(|l| is_valid_dns_label(l))
        && labels[labels.len() - 2].eq_ignore_ascii_case("ts")
        && labels[labels.len() - 1].eq_ignore_ascii_case("net")
}

fn build_tls_connector_with_roots(roots: RootCertStore) -> Result<TlsConnector, String> {
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let mut cfg = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol versions failed: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(cfg)))
}

fn default_webpki_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots
}

impl HttpsEndpoint {
    pub fn from_https_with_roots(
        raw_url: &str,
        roots: RootCertStore,
        allow_non_ts_net: bool,
    ) -> Result<Self, String> {
        let trimmed = raw_url.trim();
        let rest = trimmed
            .strip_prefix("https://")
            .ok_or_else(|| format!("expected https:// URL, got '{trimmed}'"))?;
        if rest.contains('?') {
            return Err("https:// hub URL must not contain a query string".to_string());
        }
        if rest.contains('#') {
            return Err("https:// hub URL must not contain a fragment".to_string());
        }
        let (authority_raw, path_rest) = match rest.split_once('/') {
            Some((a, p)) => (a, p),
            None => (rest, ""),
        };
        if authority_raw.is_empty() {
            return Err("https:// hub URL requires a host".to_string());
        }
        if authority_raw.contains('@') {
            return Err("https:// hub URL must not contain credentials".to_string());
        }
        if authority_raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!("invalid characters in https:// authority '{authority_raw}'"));
        }

        let (raw_host, port_opt) = if let Some(after_bracket) = authority_raw.strip_prefix('[') {
            let Some((ipv6_str, tail)) = after_bracket.split_once(']') else {
                return Err(format!("unclosed IPv6 literal in '{authority_raw}'"));
            };
            ipv6_str
                .parse::<Ipv6Addr>()
                .map_err(|e| format!("invalid IPv6 host '[{ipv6_str}]': {e}"))?;
            let port_opt = if tail.is_empty() {
                None
            } else if let Some(p_str) = tail.strip_prefix(':') {
                if p_str.is_empty() {
                    return Err(format!("empty port in '{authority_raw}'"));
                }
                let p: u16 = p_str
                    .parse()
                    .map_err(|e| format!("invalid port '{p_str}' in '{authority_raw}': {e}"))?;
                if p == 0 {
                    return Err("https:// hub URL port must be non-zero".to_string());
                }
                Some(p)
            } else {
                return Err(format!("invalid authority '{authority_raw}'"));
            };
            (ipv6_str, port_opt)
        } else if let Some((h, p_str)) = authority_raw.rsplit_once(':') {
            if h.contains(':') || p_str.is_empty() {
                return Err(format!("invalid host:port '{authority_raw}'"));
            }
            let p: u16 = p_str
                .parse()
                .map_err(|e| format!("invalid port '{p_str}' in '{authority_raw}': {e}"))?;
            if p == 0 {
                return Err("https:// hub URL port must be non-zero".to_string());
            }
            (h, Some(p))
        } else {
            (authority_raw, None)
        };

        let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return Err("https:// hub URL requires a non-empty host".to_string());
        }
        if !allow_non_ts_net && !is_tailscale_magicdns_host(&host) {
            return Err(format!(
                "https:// hub URL must target a Tailscale MagicDNS *.ts.net host, got '{host}'"
            ));
        }
        ServerName::try_from(host.clone())
            .map_err(|e| format!("invalid TLS server name '{host}': {e}"))?;

        let port = port_opt.unwrap_or(443);
        let trimmed_path = path_rest.trim_matches('/');
        let base_path = if trimmed_path.is_empty() {
            String::new()
        } else {
            format!("/{trimmed_path}")
        };
        let host_disp = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let authority = if port == 443 {
            host_disp
        } else {
            format!("{host_disp}:{port}")
        };
        let tls_connector = build_tls_connector_with_roots(roots)?;
        Ok(Self {
            host,
            port,
            base_path,
            authority,
            tls_connector,
            idle_pool: Mutex::new(Vec::new()),
        })
    }

    fn target_path(&self, path_and_query: &str) -> String {
        if self.base_path.is_empty() {
            path_and_query.to_string()
        } else if path_and_query.starts_with('/') {
            format!("{}{path_and_query}", self.base_path)
        } else {
            format!("{}/{path_and_query}", self.base_path)
        }
    }

    fn pop_idle(&self) -> Option<Http1Sender> {
        let mut pool = self.idle_pool.lock().ok()?;
        pool.retain(|(s, at)| !s.is_closed() && at.elapsed() < HTTPS_IDLE_TTL);
        if let Some(pos) = pool.iter().rposition(|(s, _)| s.is_ready()) {
            return Some(pool.remove(pos).0);
        }
        pool.pop().map(|(s, _)| s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiCliAction {
    Run {
        remote_target: Option<String>,
        board_only: bool,
    },
    Help,
}

pub fn parse_tui_cli_args(args: &[String]) -> Result<TuiCliAction, String> {
    let mut remote_target = None;
    let mut board_only = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(TuiCliAction::Help),
            "--board" => {
                board_only = true;
                i += 1;
            }
            "-r" | "--remote" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(format!("missing value for {arg}"));
                };
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.starts_with('-') {
                    return Err(format!("invalid target '{val}' for {arg}"));
                }
                remote_target = Some(trimmed.to_string());
                i += 2;
            }
            _ if arg.starts_with("--remote=") => {
                let val = &arg["--remote=".len()..];
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.starts_with('-') {
                    return Err(format!("invalid target '{val}' for --remote="));
                }
                remote_target = Some(trimmed.to_string());
                i += 1;
            }
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    if board_only && remote_target.is_some() {
        return Err("--board cannot be combined with -r/--remote (focus broadcast is local operator-only)".to_string());
    }
    Ok(TuiCliAction::Run {
        remote_target,
        board_only,
    })
}

pub fn resolve_tailscale_host_from_status_json(
    raw_host: &str,
    status_json: &str,
) -> Result<String, String> {
    let trimmed = raw_host.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Err("Tailscale host must not be empty".to_string());
    }
    if is_tailscale_magicdns_host(trimmed) {
        return Ok(trimmed.to_ascii_lowercase());
    }
    let val: serde_json::Value = serde_json::from_str(status_json)
        .map_err(|e| format!("failed to parse tailscale status JSON: {e}"))?;

    let mut saw_host_without_dns = false;
    let mut hostname_fallback: Option<String> = None;
    let mut match_entry = |entry: &serde_json::Value| -> Option<String> {
        let dns = entry
            .get("DNSName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_end_matches('.'))
            .unwrap_or("");
        let host_match = entry
            .get("HostName")
            .and_then(|v| v.as_str())
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(trimmed));
        if !is_tailscale_magicdns_host(dns) {
            if host_match {
                saw_host_without_dns = true;
            }
            return None;
        }
        let first_label_match = dns
            .split('.')
            .next()
            .is_some_and(|lbl| lbl.eq_ignore_ascii_case(trimmed));
        if first_label_match {
            return Some(dns.to_ascii_lowercase());
        }
        if host_match && hostname_fallback.is_none() {
            hostname_fallback = Some(dns.to_ascii_lowercase());
        }
        None
    };

    if let Some(self_node) = val.get("Self")
        && let Some(fqdn) = match_entry(self_node)
    {
        return Ok(fqdn);
    }
    if let Some(peers) = val.get("Peer").and_then(|v| v.as_object()) {
        for peer in peers.values() {
            if let Some(fqdn) = match_entry(peer) {
                return Ok(fqdn);
            }
        }
    }
    if let Some(fqdn) = hostname_fallback {
        return Ok(fqdn);
    }
    if saw_host_without_dns {
        return Err(format!(
            "Tailscale host '{trimmed}' has no valid MagicDNS name"
        ));
    }
    if is_valid_dns_label(trimmed)
        && let Some(suffix) = val
            .get("MagicDNSSuffix")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_end_matches('.'))
            .filter(|s| !s.is_empty())
        && suffix.to_ascii_lowercase().ends_with(".ts.net")
    {
        let candidate = format!("{trimmed}.{suffix}").to_ascii_lowercase();
        if is_tailscale_magicdns_host(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!(
        "could not resolve Tailscale host '{trimmed}' from tailscale status"
    ))
}

pub fn resolve_remote_target_url(
    target: &str,
    tailscale_json_loader: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("remote target must not be empty".to_string());
    }
    if trimmed.starts_with("unix://")
        || trimmed.starts_with("http://")
        || Path::new(trimmed).is_absolute()
    {
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let (authority, path_suffix) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.is_empty()
            || authority.contains('@')
            || authority.starts_with('[')
            || rest.contains('?')
            || rest.contains('#')
        {
            return Ok(trimmed.to_string());
        }
        let (host, port_suffix) = match authority.split_once(':') {
            Some((h, p)) => {
                if p.contains(':') {
                    return Ok(trimmed.to_string());
                }
                (h, &authority[h.len()..])
            }
            None => (authority, ""),
        };
        let host_clean = host.trim_end_matches('.');
        if !host_clean.is_empty() && !host_clean.contains('.') {
            let status_json = tailscale_json_loader()?;
            let fqdn = resolve_tailscale_host_from_status_json(host_clean, &status_json)?;
            return Ok(format!("https://{fqdn}{port_suffix}{path_suffix}"));
        }
        return Ok(trimmed.to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '?' | '#'))
    {
        return Err(format!("invalid remote target '{trimmed}'"));
    }
    let (raw_host, port) = if let Some((h, p_str)) = trimmed.rsplit_once(':') {
        if h.contains(':') || p_str.is_empty() {
            return Err(format!("invalid host:port remote target '{trimmed}'"));
        }
        let port: u16 = p_str
            .parse()
            .map_err(|e| format!("invalid port '{p_str}' in remote target '{trimmed}': {e}"))?;
        if port == 0 {
            return Err(format!("remote target port must be non-zero in '{trimmed}'"));
        }
        (h, port)
    } else {
        (trimmed, DEFAULT_REMOTE_HTTPS_PORT)
    };
    let host_clean = raw_host.trim_end_matches('.');
    if host_clean.is_empty() {
        return Err(format!("invalid remote target '{trimmed}'"));
    }
    let fqdn = if is_tailscale_magicdns_host(host_clean) {
        host_clean.to_ascii_lowercase()
    } else {
        let status_json = tailscale_json_loader()?;
        resolve_tailscale_host_from_status_json(host_clean, &status_json)?
    };
    Ok(format!("https://{fqdn}:{port}"))
}

fn load_tailscale_status_json() -> Result<String, String> {
    use std::io::Read;

    let mut child = std::process::Command::new("tailscale")
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run tailscale status --json: {e}"))?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture tailscale status stdout".to_string())?;
    let stderr_pipe = child.stderr.take();

    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout_pipe
            .take((MAX_TAILSCALE_STATUS_BYTES + 1) as u64)
            .read_to_end(&mut buf);
        res.map(|_| buf)
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let _ = pipe.take(8192).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + TAILSCALE_STATUS_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "tailscale status --json timed out after {TAILSCALE_STATUS_TIMEOUT:?}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting on tailscale status --json: {e}"));
            }
        }
    };

    let stderr_bytes = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(format!(
            "tailscale status --json failed ({status}): {stderr}"
        ));
    }
    let stdout_bytes = stdout_reader
        .join()
        .map_err(|_| "tailscale status stdout reader panicked".to_string())?
        .map_err(|e| format!("failed reading tailscale status stdout: {e}"))?;
    if stdout_bytes.len() > MAX_TAILSCALE_STATUS_BYTES {
        return Err(format!(
            "tailscale status --json output exceeded {MAX_TAILSCALE_STATUS_BYTES} bytes"
        ));
    }
    String::from_utf8(stdout_bytes)
        .map_err(|e| format!("tailscale status --json returned invalid UTF-8: {e}"))
}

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
    Https(Arc<HttpsEndpoint>),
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

pub struct BtwPromptRecoveryOutcome {
    pub refreshed_detail: Option<SessionDetailEnvelope>,
    pub created_tab: Option<BtwActionResponse>,
    pub result: Result<BtwActionResponse, (Option<StatusCode>, String)>,
}

impl HubClient {
    pub fn from_unix(sock_path: impl Into<PathBuf>) -> Self {
        Self {
            transport: Transport::Unix(sock_path.into()),
        }
    }

    pub fn resolve_default() -> Result<Self, String> {
        Self::resolve_with_cli_remote(None)
    }

    pub fn resolve_with_cli_remote(cli_remote: Option<&str>) -> Result<Self, String> {
        if let Some(raw) = cli_remote.map(str::trim).filter(|s| !s.is_empty()) {
            let url = resolve_remote_target_url(raw, load_tailscale_status_json)?;
            return Self::from_url(&url);
        }
        if let Some(raw) = std::env::var("AGY_HUB_URL")
            .ok()
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let url = resolve_remote_target_url(raw, load_tailscale_status_json)?;
            return Self::from_url(&url);
        }
        Self::from_env_with_fallback(
            None,
            std::env::var("AGY_HUB_SOCK").ok().as_deref(),
            &resolve_default_sock_path(),
        )
    }

    pub fn from_https_with_roots(
        raw_url: &str,
        roots: RootCertStore,
        allow_non_ts_net: bool,
    ) -> Result<Self, String> {
        let ep = HttpsEndpoint::from_https_with_roots(raw_url, roots, allow_non_ts_net)?;
        Ok(Self {
            transport: Transport::Https(Arc::new(ep)),
        })
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.transport, Transport::Https(_))
    }

    pub fn remote_display_label(&self) -> Option<String> {
        match &self.transport {
            Transport::Https(ep) => Some(ep.authority.clone()),
            _ => None,
        }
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
            return Self::from_https_with_roots(trimmed, default_webpki_roots(), false);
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
    ) -> Result<(StatusCode, Incoming, Option<PooledHttpsHandle>), String> {
        let (status, _headers, body, pool) = self
            .send_raw_with_extra_headers(
                method,
                path_and_query,
                body_bytes,
                &[],
                REQUEST_TIMEOUT,
                true,
            )
            .await?;
        Ok((status, body, pool))
    }

    async fn send_raw_with_timeout(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
        timeout: Duration,
    ) -> Result<(StatusCode, Incoming, Option<PooledHttpsHandle>), String> {
        let (status, _headers, body, pool) = self
            .send_raw_with_extra_headers(method, path_and_query, body_bytes, &[], timeout, true)
            .await?;
        Ok((status, body, pool))
    }

    fn build_request(
        method: &Method,
        uri: &str,
        host_header: &str,
        body_bytes: &Bytes,
        extra_headers: &[(&str, String)],
    ) -> Result<Request<Full<Bytes>>, String> {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header("host", host_header)
            .header("content-type", "application/json");
        if !body_bytes.is_empty()
            || matches!(*method, Method::POST | Method::PUT | Method::PATCH)
        {
            builder = builder.header("content-length", body_bytes.len().to_string());
        }
        for (name, val) in extra_headers {
            builder = builder.header(*name, val.as_str());
        }
        builder
            .body(Full::new(body_bytes.clone()))
            .map_err(|e| format!("request build error: {e}"))
    }

    async fn send_raw_with_extra_headers(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
        extra_headers: &[(&str, String)],
        timeout: Duration,
        use_pool: bool,
    ) -> Result<(StatusCode, HeaderMap, Incoming, Option<PooledHttpsHandle>), String> {
        let transport = &self.transport;
        let send_fut = async move {
            match transport {
                Transport::Unix(sock) => {
                    let req = Self::build_request(
                        &method,
                        path_and_query,
                        "localhost",
                        &body_bytes,
                        extra_headers,
                    )?;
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
                    Ok((parts.status, parts.headers, body, None))
                }
                Transport::Tcp(addr) => {
                    let host = addr.to_string();
                    let req = Self::build_request(
                        &method,
                        path_and_query,
                        &host,
                        &body_bytes,
                        extra_headers,
                    )?;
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
                    Ok((parts.status, parts.headers, body, None))
                }
                Transport::Https(ep) => {
                    let uri = ep.target_path(path_and_query);
                    let idempotent_retry = matches!(method, Method::GET | Method::HEAD);
                    if use_pool {
                        while let Some(mut sender) = ep.pop_idle() {
                            if sender.ready().await.is_ok() {
                                let req = Self::build_request(
                                    &method,
                                    &uri,
                                    ep.authority.as_str(),
                                    &body_bytes,
                                    extra_headers,
                                )?;
                                match sender.send_request(req).await {
                                    Ok(resp) => {
                                        let (parts, body) = resp.into_parts();
                                        let handle = (!response_requests_close(&parts.headers))
                                            .then(|| PooledHttpsHandle {
                                                endpoint: Arc::clone(ep),
                                                sender: Some(sender),
                                            });
                                        return Ok((parts.status, parts.headers, body, handle));
                                    }
                                    Err(e) if idempotent_retry
                                        && (e.is_closed()
                                            || e.is_incomplete_message()
                                            || e.is_canceled()) =>
                                    {
                                        break;
                                    }
                                    Err(e) => {
                                        return Err(format!("http1 https request {uri}: {e}"));
                                    }
                                }
                            }
                        }
                    }

                    let req = Self::build_request(
                        &method,
                        &uri,
                        ep.authority.as_str(),
                        &body_bytes,
                        extra_headers,
                    )?;
                    let tcp = tokio::time::timeout(
                        CONNECT_TIMEOUT,
                        TcpStream::connect((ep.host.as_str(), ep.port)),
                    )
                    .await
                    .map_err(|_| {
                        format!(
                            "tcp connect {}:{} timed out after {CONNECT_TIMEOUT:?}",
                            ep.host, ep.port
                        )
                    })?
                    .map_err(|e| format!("tcp connect {}:{}: {e}", ep.host, ep.port))?;
                    let _ = tcp.set_nodelay(true);
                    let sni = ServerName::try_from(ep.host.clone())
                        .map_err(|e| format!("invalid TLS server name '{}': {e}", ep.host))?;
                    let tls = ep
                        .tls_connector
                        .connect(sni, tcp)
                        .await
                        .map_err(|e| format!("tls connect {}:{}: {e}", ep.host, ep.port))?;
                    let (mut sender, conn) =
                        hyper::client::conn::http1::handshake(TokioIo::new(tls))
                            .await
                            .map_err(|e| format!("http1 https handshake: {e}"))?;
                    tokio::spawn(async move {
                        let _ = conn.await;
                    });
                    let resp = sender
                        .send_request(req)
                        .await
                        .map_err(|e| format!("http1 https request {uri}: {e}"))?;
                    let (parts, body) = resp.into_parts();
                    let handle = (use_pool && !response_requests_close(&parts.headers)).then(|| {
                        PooledHttpsHandle {
                            endpoint: Arc::clone(ep),
                            sender: Some(sender),
                        }
                    });
                    Ok((parts.status, parts.headers, body, handle))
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
        pool_handle: Option<PooledHttpsHandle>,
    ) -> Result<Bytes, String> {
        let collected = tokio::time::timeout(timeout, body.collect())
            .await
            .map_err(|_| format!("{label}: body timed out after {timeout:?}"))?
            .map_err(|e| format!("{label}: {e}"))?;
        if let Some(handle) = pool_handle {
            handle.return_idle();
        }
        Ok(collected.to_bytes())
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        payload: Option<Bytes>,
    ) -> Result<T, String> {
        let (status, body, pool) = self
            .send_raw(method, path, payload.unwrap_or_default())
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, &format!("read body {path}"), pool)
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
            let (status, body, pool) = self
                .send_raw_with_timeout(Method::GET, "/v1/health", Bytes::new(), HEALTH_TIMEOUT)
                .await?;
            let _ = Self::collect_body_with_timeout(body, HEALTH_TIMEOUT, "health body", pool)
                .await?;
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
        let has_attachments = req
            .initial_prompt
            .as_ref()
            .is_some_and(|p| !p.attachments.is_empty());
        if has_attachments {
            let (status, body, pool) = self
                .send_raw_with_timeout(
                    Method::POST,
                    "/v1/sessions",
                    Self::encode_body(req)?,
                    UPLOAD_REQUEST_TIMEOUT,
                )
                .await?;
            let collected =
                Self::collect_body_with_timeout(body, BODY_TIMEOUT, "create_session body", pool)
                    .await?;
            if !status.is_success() {
                let txt = String::from_utf8_lossy(&collected);
                return Err(format_http_status_error(status, "/v1/sessions", &txt));
            }
            return serde_json::from_slice::<SessionSummaryLite>(&collected)
                .map_err(|e| format!("decode json /v1/sessions: {e}"));
        }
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
        let (status, body, pool) = self
            .send_raw(Method::DELETE, &path, Bytes::new())
            .await
            .map_err(|message| HubCasError {
                message,
                latest: None,
            })?;
        let collected = Self::collect_body_with_timeout(
            body,
            BODY_TIMEOUT,
            "delete_session_cas body",
            pool,
        )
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

    pub async fn revert_turn(&self, session_id: &str) -> Result<TurnRevertResponse, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/revert"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn redo_turn(&self, session_id: &str) -> Result<TurnRevertResponse, String> {
        let encoded = percent_encode_component(session_id);
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/redo"),
            Some(Bytes::from_static(b"{}")),
        )
        .await
    }

    pub async fn queue_action(
        &self,
        session_id: &str,
        req: &QueueActionRequest,
    ) -> Result<QueueActionResponse, String> {
        let encoded = percent_encode_component(session_id);
        let payload = Self::encode_body(req)?;
        self.request_json(
            Method::POST,
            &format!("/v1/sessions/{encoded}/queue"),
            Some(payload),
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
        let (status, body, pool) = self
            .send_raw_with_timeout(Method::POST, &path, payload, UPLOAD_REQUEST_TIMEOUT)
            .await
            .map_err(|e| (None, e))?;
        let collected = Self::collect_body_with_timeout(
            body,
            BODY_TIMEOUT,
            &format!("read body {path}"),
            pool,
        )
        .await
                .map_err(|e| (None, e))?;
        if !status.is_success() {
            let txt = String::from_utf8_lossy(&collected);
            return Err((Some(status), format_http_status_error(status, &path, &txt)));
        }
        serde_json::from_slice::<BtwActionResponse>(&collected)
            .map_err(|e| (Some(status), format!("decode json {path}: {e}")))
    }

    pub async fn btw_prompt_with_recovery(
        &self,
        session_id: &str,
        tab_id: String,
        text: String,
        attachments: Vec<agy_protocol::session::AttachmentPayload>,
    ) -> BtwPromptRecoveryOutcome {
        let initial_req = BtwActionRequest::Prompt {
            tab_id,
            text: text.clone(),
            attachments: attachments.clone(),
        };
        match self.btw_action_with_status(session_id, &initial_req).await {
            Ok(resp) => BtwPromptRecoveryOutcome {
                refreshed_detail: None,
                created_tab: None,
                result: Ok(resp),
            },
            Err((Some(status), _)) if status == StatusCode::NOT_FOUND => {
                let det = match self.get_session_detail(session_id).await {
                    Ok(d) => d,
                    Err(err) => {
                        return BtwPromptRecoveryOutcome {
                            refreshed_detail: None,
                            created_tab: None,
                            result: Err((Some(StatusCode::NOT_FOUND), err)),
                        };
                    }
                };
                let resolved_tab = det
                    .active_btw_tab
                    .as_deref()
                    .filter(|id| det.btw_tabs.iter().any(|t| t.id == *id))
                    .map(str::to_string)
                    .or_else(|| det.btw_tabs.first().map(|t| t.id.clone()));
                let (target_tab, created_tab) = match resolved_tab {
                    Some(tid) => (tid, None),
                    None => {
                        let created = match self
                            .btw_action_with_status(
                                session_id,
                                &BtwActionRequest::NewTab { model_id: None },
                            )
                            .await
                        {
                            Ok(c) => c,
                            Err(e) => {
                                return BtwPromptRecoveryOutcome {
                                    refreshed_detail: Some(det),
                                    created_tab: None,
                                    result: Err(e),
                                };
                            }
                        };
                        let Some(tid) = created
                            .active_tab
                            .clone()
                            .or_else(|| created.tabs.last().map(|t| t.id.clone()))
                        else {
                            return BtwPromptRecoveryOutcome {
                                refreshed_detail: Some(det),
                                created_tab: Some(created),
                                result: Err((
                                    Some(StatusCode::INTERNAL_SERVER_ERROR),
                                    "failed to allocate /btw tab".to_string(),
                                )),
                            };
                        };
                        (tid, Some(created))
                    }
                };
                let retry_req = BtwActionRequest::Prompt {
                    tab_id: target_tab,
                    text,
                    attachments,
                };
                let result = self.btw_action_with_status(session_id, &retry_req).await;
                BtwPromptRecoveryOutcome {
                    refreshed_detail: Some(det),
                    created_tab,
                    result,
                }
            }
            Err(err) => BtwPromptRecoveryOutcome {
                refreshed_detail: None,
                created_tab: None,
                result: Err(err),
            },
        }
    }

    pub async fn send_prompt(
        &self,
        session_id: &str,
        req: &SendPromptRequest,
    ) -> Result<(), String> {
        let encoded = percent_encode_component(session_id);
        let (status, body, pool) = self
            .send_raw_with_timeout(
                Method::POST,
                &format!("/v1/sessions/{encoded}/prompt"),
                Self::encode_body(req)?,
                UPLOAD_REQUEST_TIMEOUT,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "prompt body", pool).await?;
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
        let (status, body, pool) = self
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
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_model body", pool)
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

    pub async fn patch_model_cas_with_retry(
        &self,
        session_id: &str,
        req: &PatchSessionModelRequest,
    ) -> (Vec<SessionSummaryLite>, Result<SessionSummaryLite, HubCasError>) {
        let mut seen_latest = Vec::new();
        match self.patch_model_cas(session_id, req).await {
            Ok(summary) => (seen_latest, Ok(summary)),
            Err(err) => {
                let can_retry = req.expected_rev.is_some()
                    && req.force_interrupt_expected_seq.is_none()
                    && err.message.contains("rev_mismatch");
                let Some(latest) = err.latest.as_deref().cloned() else {
                    return (seen_latest, Err(err));
                };
                let latest_rev = latest.rev;
                seen_latest.push(latest);
                if !can_retry {
                    return (seen_latest, Err(err));
                }
                let mut retry_req = req.clone();
                retry_req.expected_rev = Some(latest_rev);
                match self.patch_model_cas(session_id, &retry_req).await {
                    Ok(summary) => (seen_latest, Ok(summary)),
                    Err(retry_err) => {
                        if let Some(retry_latest) = retry_err.latest.as_deref().cloned() {
                            seen_latest.push(retry_latest);
                        }
                        (seen_latest, Err(retry_err))
                    }
                }
            }
        }
    }

    pub async fn patch_model_non_strict(
        &self,
        session_id: &str,
        req: &PatchSessionModelRequest,
    ) -> Result<Option<SessionSummaryLite>, String> {
        let encoded = percent_encode_component(session_id);
        let (status, body, pool) = self
            .send_raw(
                Method::PATCH,
                &format!("/v1/sessions/{encoded}/model"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_model body", pool).await?;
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
        let (status, body, pool) = self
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
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "patch_triage body", pool)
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

    pub async fn focus_session(
        &self,
        session_id: &str,
        req: &FocusSessionRequest,
    ) -> Result<(), String> {
        let encoded = percent_encode_component(session_id);
        let payload = Self::encode_body(req)?;
        let (status, body, pool) = self
            .send_raw(
                Method::POST,
                &format!("/v1/sessions/{encoded}/focus"),
                payload,
            )
            .await?;
        let collected =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "focus_session body", pool).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format_conflict_error("focus_session", status, &collected))
        }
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

    pub async fn browse_folders(
        &self,
        path: Option<&str>,
        show_hidden: bool,
        preview: Option<&str>,
        preview_only: bool,
    ) -> Result<BrowseFoldersResponse, String> {
        let mut params = Vec::new();
        if let Some(p) = path {
            params.push(format!("path={}", percent_encode_component(p)));
        }
        if show_hidden {
            params.push("hidden=true".to_string());
        }
        if let Some(pv) = preview {
            params.push(format!("preview={}", percent_encode_component(pv)));
        }
        if preview_only {
            params.push("preview_only=true".to_string());
        }
        let route = if params.is_empty() {
            "/v1/folders/browse".to_string()
        } else {
            format!("/v1/folders/browse?{}", params.join("&"))
        };
        self.request_json(Method::GET, &route, None).await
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
        let (status, body, pool) = self
            .send_raw(
                Method::POST,
                &format!("/v1/dialogs/{encoded}/reply"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_dialog body", pool).await?;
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
        let (status, body, pool) = self
            .send_raw(
                Method::POST,
                &format!("/v1/elicitations/{encoded}/reply"),
                Self::encode_body(req)?,
            )
            .await?;
        let collected = Self::collect_body_with_timeout(
            body,
            BODY_TIMEOUT,
            "reply_elicitation body",
            pool,
        )
        .await?;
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
        let (status, body, pool) = self
            .send_raw(
                Method::POST,
                &format!("/v1/toasts/{encoded}/action"),
                Self::encode_body(req)?,
            )
            .await?;
        let _ =
            Self::collect_body_with_timeout(body, BODY_TIMEOUT, "reply_action body", pool).await?;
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
        let (status, _headers, mut body, _pool) = self
            .send_raw_with_extra_headers(
                Method::GET,
                &uri,
                Bytes::new(),
                &extra_headers,
                REQUEST_TIMEOUT,
                false,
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
            return format!("{prefix}: session is closed");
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
    fn parse_tui_cli_args_handles_remote_help_and_errors() {
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_tui_cli_args(&s(&[])).unwrap(),
            TuiCliAction::Run {
                remote_target: None,
                board_only: false,
            }
        );
        assert_eq!(
            parse_tui_cli_args(&s(&["--board"])).unwrap(),
            TuiCliAction::Run {
                remote_target: None,
                board_only: true,
            }
        );
        assert_eq!(
            parse_tui_cli_args(&s(&["-r", "archlinux"])).unwrap(),
            TuiCliAction::Run {
                remote_target: Some("archlinux".into()),
                board_only: false,
            }
        );
        assert_eq!(
            parse_tui_cli_args(&s(&["--remote", "dell"])).unwrap(),
            TuiCliAction::Run {
                remote_target: Some("dell".into()),
                board_only: false,
            }
        );
        assert_eq!(
            parse_tui_cli_args(&s(&["--remote=https://archlinux.tail2deb33.ts.net:9443"])).unwrap(),
            TuiCliAction::Run {
                remote_target: Some("https://archlinux.tail2deb33.ts.net:9443".into()),
                board_only: false,
            }
        );
        assert_eq!(parse_tui_cli_args(&s(&["-h"])).unwrap(), TuiCliAction::Help);
        assert_eq!(
            parse_tui_cli_args(&s(&["--help"])).unwrap(),
            TuiCliAction::Help
        );
        assert!(parse_tui_cli_args(&s(&["--board", "--remote", "archlinux"])).is_err());
        assert!(parse_tui_cli_args(&s(&["--board", "-r", "archlinux"])).is_err());
        assert!(parse_tui_cli_args(&s(&["--unknown"])).is_err());
        assert!(parse_tui_cli_args(&s(&["-r"])).is_err());
        assert!(parse_tui_cli_args(&s(&["--remote"])).is_err());
        assert!(parse_tui_cli_args(&s(&["--remote="])).is_err());
        assert!(parse_tui_cli_args(&s(&["--remote", "--help"])).is_err());
    }

    #[test]
    fn from_url_validates_https_tailscale_magicdns() {
        let c1 = HubClient::from_url("https://archlinux.tail2deb33.ts.net:9443").unwrap();
        assert!(c1.is_remote());
        assert_eq!(
            c1.remote_display_label().as_deref(),
            Some("archlinux.tail2deb33.ts.net:9443")
        );

        let c2 = HubClient::from_url("https://archlinux.tail2deb33.ts.net").unwrap();
        assert!(c2.is_remote());
        assert_eq!(
            c2.remote_display_label().as_deref(),
            Some("archlinux.tail2deb33.ts.net")
        );

        assert!(HubClient::from_url("https://evil.com:9443").is_err());
        assert!(HubClient::from_url("https://ts.net").is_err());
        assert!(HubClient::from_url("https://evil-ts.net:9443").is_err());
        assert!(HubClient::from_url("https://user@archlinux.tail2deb33.ts.net:9443").is_err());
        assert!(HubClient::from_url("https://100.89.47.78:9443").is_err());
        assert!(HubClient::from_url("http://100.89.47.78:8788").is_err());
        assert!(HubClient::from_url("https://archlinux.tail2deb33.ts.net:9443?a=1").is_err());
        assert!(HubClient::from_url("https://archlinux.tail2deb33.ts.net:9443#frag").is_err());
    }

    #[test]
    fn tailscale_shorthand_resolution_handles_peers_funnel_trailing_dot_and_suffix() {
        let status = r#"{
            "MagicDNSSuffix": "tail2deb33.ts.net",
            "Self": {
                "HostName": "dell",
                "DNSName": "dell-laptop.tail2deb33.ts.net."
            },
            "Peer": {
                "node1": {
                    "HostName": "archlinux",
                    "DNSName": "archlinux.tail2deb33.ts.net."
                },
                "node2": {
                    "HostName": "funnel-ingress-node",
                    "DNSName": ""
                }
            }
        }"#;

        assert_eq!(
            resolve_tailscale_host_from_status_json("archlinux", status).unwrap(),
            "archlinux.tail2deb33.ts.net"
        );
        assert_eq!(
            resolve_tailscale_host_from_status_json("dell", status).unwrap(),
            "dell-laptop.tail2deb33.ts.net"
        );
        assert_eq!(
            resolve_tailscale_host_from_status_json("dell-laptop.", status).unwrap(),
            "dell-laptop.tail2deb33.ts.net"
        );
        assert!(resolve_tailscale_host_from_status_json("funnel-ingress-node", status).is_err());

        assert_eq!(
            resolve_remote_target_url("archlinux", || Ok(status.to_string())).unwrap(),
            "https://archlinux.tail2deb33.ts.net:9443"
        );
        assert_eq!(
            resolve_remote_target_url("archlinux:8443", || Ok(status.to_string())).unwrap(),
            "https://archlinux.tail2deb33.ts.net:8443"
        );
        assert_eq!(
            resolve_remote_target_url("https://archlinux:8443/hub", || Ok(status.to_string()))
                .unwrap(),
            "https://archlinux.tail2deb33.ts.net:8443/hub"
        );
        assert_eq!(
            resolve_remote_target_url("https://archlinux", || Ok(status.to_string())).unwrap(),
            "https://archlinux.tail2deb33.ts.net"
        );

        let fallback_status = r#"{
            "MagicDNSSuffix": "tail99.ts.net.",
            "Self": { "HostName": "laptop", "DNSName": "laptop.tail99.ts.net." },
            "Peer": {}
        }"#;
        assert_eq!(
            resolve_tailscale_host_from_status_json("workbox", fallback_status).unwrap(),
            "workbox.tail99.ts.net"
        );

        let no_suffix = r#"{ "Self": {}, "Peer": {} }"#;
        assert!(resolve_tailscale_host_from_status_json("missing", no_suffix).is_err());
        assert!(resolve_remote_target_url("archlinux:abc", || Ok(status.to_string())).is_err());
        assert!(resolve_remote_target_url("archlinux:0", || Ok(status.to_string())).is_err());
        assert!(resolve_remote_target_url("user@archlinux", || Ok(status.to_string())).is_err());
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
                    heavy_next: None,
                    disposition: None,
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

    #[test]
    fn cli_rejects_flag_value_dns_label_wins_tie_and_connection_close_detected() {
        assert!(parse_tui_cli_args(&["--remote=--help".into()]).is_err());

        let colliding = r#"{
            "Self": {"HostName": "box", "DNSName": "box-1.tail2deb33.ts.net."},
            "Peer": {
                "p1": {"HostName": "other", "DNSName": "box.tail2deb33.ts.net."}
            }
        }"#;
        assert_eq!(
            resolve_tailscale_host_from_status_json("box", colliding).unwrap(),
            "box.tail2deb33.ts.net"
        );

        let mut close_hdrs = HeaderMap::new();
        close_hdrs.insert(http::header::CONNECTION, "keep-alive, Close".parse().unwrap());
        assert!(response_requests_close(&close_hdrs));

        let mut keep_hdrs = HeaderMap::new();
        keep_hdrs.insert(http::header::CONNECTION, "keep-alive".parse().unwrap());
        assert!(!response_requests_close(&keep_hdrs));
    }
}
