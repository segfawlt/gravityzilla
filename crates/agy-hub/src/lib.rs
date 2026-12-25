pub mod acp_worker;
pub mod gemini_web;

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agy_core::acp::{
    MAX_CHILD_PIPE_BYTES, configure_child_safety, kill_process_group, read_pipe_draining,
    resolve_agy_agent_command,
};
use agy_core::config::{AgyHubPaths, resolve_hub_paths};
#[cfg(test)]
use agy_core::types::DialogRequest;
use agy_core::margin::{find_brain_dir, read_full_margin_and_tasks};
use agy_core::pi_config::{
    AUTO_COMPACT_MAX_TOKENS, AUTO_COMPACT_MIN_TOKENS, PiAgyConfig,
    load_antigravity_catalog_strict, load_models_json_strict, load_pi_agy_config_from_path,
    load_pi_agy_config_strict, load_saved_model_efforts_strict, resolve_pi_agent_dir,
    resolve_pi_agy_config_path, save_pi_agy_config_to_path,
};
use crate::acp_worker::{
    AcpPromptJob, AcpSessionInit, AcpWorkerEvent, AcpWorkerManager, AutoCompactGate,
    MAX_QUEUED_PROMPTS,
};
use crate::gemini_web::{
    GeminiWebEngine, GwChatBinding, GwEvent, fallback_tasks_models,
    fetch_web_chat_messages, list_web_chats, load_chat_bindings, save_chat_bindings_0600,
};
use agy_core::picker_state::{
    SwitchDecision, evaluate_model_switch, group_models_by_provider,
    is_non_reasoning_orchestrator_id, sanitize_antigravity_models,
};
use agy_core::quota::{parse_agy_usage_json, primary_remaining_pct};
use agy_core::security::{validate_worktree_slug, verify_tailscale_http_auth};
use agy_core::toast_state::{ToastEngine, ToastSideEffect};
use agy_core::types::{
    ActionReplyRequest, AgyCommandRequest, AgyCommandResponse, AttachmentPayload, BootstrapResponse, BtwActionRequest,
    BtwActionResponse, BtwTab, CasOutcome, ChatMessage, CreateSessionRequest, DialogReplyRequest,
    EffortLevel, ElicitationReplyAction, ElicitationReplyRequest, GitSummary,
    HubEnvelope, HubPayload, MarginSummary, MessageRole, ModelEntry, OpenWebChatRequest,
    PermissionMode, PromptDelivery, ProviderKind, QuotaSnapshot, RenameSessionRequest,
    SendPromptRequest, SessionDetail, SessionPhase, SessionSummary, ToastAction, ToastEvent,
    ToastRecord, ToastSeverity, UpdateModelRequest, WebChatImportEntry, WorkspaceActionRequest,
    WorkspaceActionResponse,
};
use axum::extract::{ConnectInfo, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

pub const MAX_REPLAY_EVENTS: usize = 4096;
pub const QUOTA_CLI_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_TOAST_INBOX: usize = 200;
pub const UNDO_ARCHIVE_TTL_MS: u64 = 8_000;
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_TAILSCALE_CACHE_SECS: u64 = 60;
pub const SSE_KEEPALIVE_SECS: u64 = 15;

pub fn format_prompt_display_text(text: &str, attachments: &[AttachmentPayload]) -> (String, String) {
    let att_label = if attachments.is_empty() {
        String::new()
    } else {
        attachments
            .iter()
            .map(|a| format!("[attached: {}]", a.filename))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let display = if att_label.is_empty() {
        text.to_string()
    } else if text.trim().is_empty() {
        att_label.clone()
    } else {
        format!("{att_label}\n{text}")
    };
    (att_label, display)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HubMeta {
    hub_epoch: u64,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn atomic_write_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    let res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Some(dir) = parent {
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

fn load_and_bump_epoch(meta_path: &Path) -> io::Result<u64> {
    let prev = match fs::read_to_string(meta_path) {
        Ok(raw) => serde_json::from_str::<HubMeta>(&raw)
            .map(|m| m.hub_epoch)
            .unwrap_or(0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let next = prev.saturating_add(1).max(1);
    let data = serde_json::to_vec(&HubMeta { hub_epoch: next }).map_err(io::Error::other)?;
    atomic_write_0600(meta_path, &data)?;
    Ok(next)
}

fn persist_toast_inbox(inbox_path: &Path, inbox: &[ToastRecord]) -> io::Result<()> {
    let start = inbox.len().saturating_sub(MAX_TOAST_INBOX);
    let mut buf = Vec::new();
    for rec in &inbox[start..] {
        serde_json::to_writer(&mut buf, rec).map_err(io::Error::other)?;
        buf.push(b'\n');
    }
    atomic_write_0600(inbox_path, &buf)
}

fn load_toast_inbox(inbox_path: &Path) -> Vec<ToastRecord> {
    let Ok(raw) = fs::read_to_string(inbox_path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| serde_json::from_str::<ToastRecord>(line).ok())
        .collect()
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSessionsFile {
    active_session_id: Option<String>,
    next_slot: usize,
    next_id: u64,
    sessions: Vec<SessionDetail>,
}

fn parse_session_numeric_id(id: &str) -> Option<u64> {
    id.strip_prefix("sess-")?.parse::<u64>().ok()
}

fn load_pinned_models(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

fn load_state_catalog(path: &Path) -> Vec<ModelEntry> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<ModelEntry>>(&raw).ok())
        .map(|ms| {
            let filtered = ms
                .into_iter()
                .filter(|m| m.provider == ProviderKind::AntigravityAcp)
                .map(|mut m| {
                    if m.provider_slug.is_none() {
                        m.provider_slug = Some("antigravity".to_string());
                    }
                    if m.provider_source == agy_core::types::ProviderSourceKind::BuiltIn {
                        m.provider_source = agy_core::types::ProviderSourceKind::Extension;
                    }
                    m
                })
                .collect();
            sanitize_antigravity_models(filtered)
        })
        .unwrap_or_default()
}

fn load_persisted_sessions(path: &Path) -> Option<PersistedSessionsFile> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<PersistedSessionsFile>(&raw).ok()
}

pub trait TailscaleStatusProvider: Send + Sync + 'static {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>>;
}

pub struct SystemTailscaleProvider;

impl TailscaleStatusProvider for SystemTailscaleProvider {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async {
            let mut cmd = tokio::process::Command::new("tailscale");
            cmd.args(["status", "--json"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            configure_child_safety(&mut cmd);
            let output = cmd
                .output()
                .await
                .map_err(|e| format!("tailscale exec failed: {e}"))?;
            if !output.status.success() {
                return Err(format!("tailscale status exit {}", output.status));
            }
            let val: serde_json::Value = serde_json::from_slice(&output.stdout)
                .map_err(|e| format!("invalid tailscale json: {e}"))?;
            let user_id = val
                .get("Self")
                .and_then(|s| s.get("UserID"))
                .and_then(|u| {
                    u.as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| u.as_str().map(String::from))
                })
                .ok_or_else(|| "missing Self.UserID".to_string())?;
            let login = val
                .get("User")
                .and_then(|u| u.get(&user_id))
                .and_then(|entry| entry.get("LoginName"))
                .and_then(|l| l.as_str())
                .ok_or_else(|| "missing User.LoginName".to_string())?;
            Ok(login.to_string())
        })
    }
}

pub struct CachedTailscaleAuth {
    provider: Arc<dyn TailscaleStatusProvider>,
    ttl: Duration,
    cache: Mutex<Option<(Instant, String)>>,
}

impl CachedTailscaleAuth {
    pub fn new(provider: Arc<dyn TailscaleStatusProvider>, ttl: Duration) -> Self {
        Self {
            provider,
            ttl,
            cache: Mutex::new(None),
        }
    }

    pub async fn owner_login(&self) -> Option<String> {
        {
            let guard = self.cache.lock().await;
            if let Some((fetched_at, ref login)) = *guard
                && fetched_at.elapsed() < self.ttl
            {
                return Some(login.clone());
            }
        }
        match self.provider.fetch_self_login().await {
            Ok(login) if !login.trim().is_empty() => {
                let mut guard = self.cache.lock().await;
                *guard = Some((Instant::now(), login.clone()));
                Some(login)
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct InheritedSockets {
    pub unix: Vec<StdUnixListener>,
    pub tcp: Vec<std::net::TcpListener>,
}

impl InheritedSockets {
    pub fn is_systemd_managed(&self) -> bool {
        !self.unix.is_empty() || !self.tcp.is_empty()
    }
}

fn set_nonblock_cloexec(fd: RawFd) -> io::Result<()> {
    let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if fl < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if fd_flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn take_systemd_listen_fds() -> io::Result<InheritedSockets> {
    let listen_pid = std::env::var("LISTEN_PID").ok();
    let listen_fds = std::env::var("LISTEN_FDS").ok();

    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }

    let mut out = InheritedSockets {
        unix: Vec::new(),
        tcp: Vec::new(),
    };

    let (Some(pid_str), Some(fds_str)) = (listen_pid, listen_fds) else {
        return Ok(out);
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return Ok(out);
    };
    if pid != std::process::id() {
        return Ok(out);
    }
    let count: usize = match fds_str.parse::<isize>() {
        Ok(n) if n <= 0 => return Ok(out),
        Ok(n) if n <= 32 => n as usize,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "LISTEN_FDS out of range",
            ));
        }
    };

    for offset in 0..count {
        let fd = 3 + (offset as RawFd);
        set_nonblock_cloexec(fd)?;
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        if unsafe { libc::getsockname(fd, (&raw mut storage).cast(), &mut len) } < 0 {
            return Err(io::Error::last_os_error());
        }
        match storage.ss_family as libc::c_int {
            libc::AF_UNIX => {
                let listener = unsafe { StdUnixListener::from_raw_fd(fd) };
                out.unix.push(listener);
            }
            libc::AF_INET | libc::AF_INET6 => {
                let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
                out.tcp.push(listener);
            }
            _ => {
                unsafe { libc::close(fd) };
            }
        }
    }
    Ok(out)
}

pub struct InstanceLock {
    _file: File,
}

pub fn acquire_instance_lock(lock_path: &Path) -> io::Result<InstanceLock> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(lock_path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(InstanceLock { _file: file })
}

pub fn bind_standalone_uds(paths: &AgyHubPaths) -> io::Result<(InstanceLock, StdUnixListener)> {
    fs::create_dir_all(&paths.runtime_dir)?;
    fs::set_permissions(&paths.runtime_dir, fs::Permissions::from_mode(0o700))?;

    let lock = acquire_instance_lock(&paths.lock_path)?;

    if paths.sock_path.exists() {
        fs::remove_file(&paths.sock_path)?;
    }

    let listener = StdUnixListener::bind(&paths.sock_path)?;
    fs::set_permissions(&paths.sock_path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok((lock, listener))
}

pub fn maybe_unlink_socket(sock_path: &Path, systemd_managed: bool) {
    if !systemd_managed && sock_path.exists() {
        let _ = fs::remove_file(sock_path);
    }
}

pub struct PeerCredUnixListener {
    inner: UnixListener,
    expected_uid: u32,
}

impl PeerCredUnixListener {
    pub fn from_std(listener: StdUnixListener) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            inner: UnixListener::from_std(listener)?,
            expected_uid: unsafe { libc::geteuid() },
        })
    }
}

impl axum::serve::Listener for PeerCredUnixListener {
    type Io = UnixStream;
    type Addr = String;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _addr)) => match stream.peer_cred() {
                    Ok(cred) if cred.uid() == self.expected_uid => {
                        return (stream, format!("uid:{}", cred.uid()));
                    }
                    _ => {
                        drop(stream);
                    }
                },
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self
            .inner
            .local_addr()
            .ok()
            .and_then(|a| a.as_pathname().map(|p| p.display().to_string()))
            .unwrap_or_else(|| "unix".to_string()))
    }
}

struct ActiveTurn {
    abort_handle: AbortHandle,
    child_pid: Option<u32>,
}

struct SessionRecord {
    detail: SessionDetail,
    active_turn: Option<ActiveTurn>,
    active_prompt_msg_id: Option<String>,
    gw_cancel_tx: Option<watch::Sender<bool>>,
    queued_prompts: VecDeque<AcpPromptJob>,
    compact_gate: AutoCompactGate,
    next_btw_idx: u32,
}

pub struct HubState {
    pub hub_epoch: u64,
    pub seq: u64,
    replay: VecDeque<HubEnvelope>,
    sessions: BTreeMap<String, SessionRecord>,
    active_session_id: Option<String>,
    models: Vec<ModelEntry>,
    pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub toast_engine: ToastEngine,
    web_chats: Vec<WebChatImportEntry>,
    worktrees_dir: PathBuf,
    dialog_waiters: BTreeMap<String, oneshot::Sender<String>>,
    elicitation_waiters: BTreeMap<String, oneshot::Sender<ElicitationReplyRequest>>,
    config: PiAgyConfig,
    cfg_path: PathBuf,
    agent_dir: PathBuf,
    catalog_slices: CatalogSlices,
    state_dir: PathBuf,
    workspaces_path: PathBuf,
    available_commands: Vec<String>,
    chat_bindings: BTreeMap<String, GwChatBinding>,
    next_slot: usize,
    next_id: u64,
    tx: broadcast::Sender<HubEnvelope>,
    inbox_path: PathBuf,
    idle_notify: Arc<tokio::sync::Notify>,
}

#[derive(Debug, Clone, Default)]
pub struct CatalogSlices {
    pub antigravity: Vec<ModelEntry>,
    pub gemini_web: Vec<ModelEntry>,
    pub custom_models_json: Vec<ModelEntry>,
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
    pub has_live_acp: bool,
}

impl CatalogSlices {
    pub fn merge_sorted(&self, cfg: &agy_core::pi_config::ModelEffortConfig) -> Vec<ModelEntry> {
        let mut combined: Vec<ModelEntry> = Vec::new();
        let agy_src = if self.antigravity.is_empty() {
            default_antigravity_models()
        } else {
            self.antigravity.clone()
        };
        let mut push_dedup = |m: ModelEntry| {
            let key = m.canonical_key();
            if !combined.iter().any(|existing| existing.canonical_key() == key) {
                combined.push(m);
            }
        };
        for m in agy_src {
            push_dedup(m);
        }
        let gw_src = if self.gemini_web.is_empty() {
            fallback_tasks_models()
        } else {
            self.gemini_web.clone()
        };
        for m in gw_src {
            push_dedup(m);
        }
        for m in &self.custom_models_json {
            push_dedup(m.clone());
        }
        group_models_by_provider(&combined, cfg, true)
            .into_iter()
            .flat_map(|g| g.models)
            .collect()
    }
}

fn resolve_cfg_path(paths: &AgyHubPaths) -> PathBuf {
    if paths.state_dir.starts_with(std::env::temp_dir())
        && (cfg!(test) || std::env::var_os("PI_CODING_AGENT_DIR").is_none())
    {
        paths.state_dir.join("pi-agy.json")
    } else {
        resolve_pi_agy_config_path()
    }
}

fn resolve_hub_agent_dir(paths: &AgyHubPaths) -> PathBuf {
    if cfg!(test) && paths.state_dir.starts_with(std::env::temp_dir()) {
        paths.state_dir.clone()
    } else {
        resolve_pi_agent_dir()
    }
}

pub fn default_antigravity_models() -> Vec<ModelEntry> {
    vec![
        ModelEntry {
            id: "gemini-helium".into(),
            name: "Gemini Helium".into(),
            family: "Gemini".into(),
            supported_efforts: vec![
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
                EffortLevel::Xhigh,
            ],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_core::types::ProviderSourceKind::Extension,
            default_effort: None,
        },
        ModelEntry {
            id: "gemini-pro-orchestrator-neon".into(),
            name: "Orchestrator (Neon)".into(),
            family: "Gemini".into(),
            supported_efforts: Vec::new(),
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_core::types::ProviderSourceKind::Extension,
            default_effort: None,
        },
        ModelEntry {
            id: "gemini-pro-orchestrator".into(),
            name: "Orchestrator (Carbon)".into(),
            family: "Gemini".into(),
            supported_efforts: Vec::new(),
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_core::types::ProviderSourceKind::Extension,
            default_effort: None,
        },
    ]
}

fn default_fallback_model() -> ModelEntry {
    default_antigravity_models()
        .into_iter()
        .next()
        .unwrap_or_else(|| ModelEntry {
            id: "gemini-helium".into(),
            name: "Gemini Helium".into(),
            family: "Gemini".into(),
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_core::types::ProviderSourceKind::Extension,
            ..Default::default()
        })
}

pub fn default_models() -> Vec<ModelEntry> {
    let mut models = default_antigravity_models();
    models.extend(fallback_tasks_models());
    models
}

impl HubState {
    pub fn new(paths: &AgyHubPaths) -> io::Result<Self> {
        ensure_dir_0700(&paths.state_dir)?;
        let hub_epoch = load_and_bump_epoch(&paths.meta_path)?;
        let (tx, _rx) = broadcast::channel(MAX_REPLAY_EVENTS);
        let mut toast_engine = ToastEngine::new();
        toast_engine.restore_persisted_inbox(load_toast_inbox(&paths.inbox_path));
        let cfg_path = resolve_cfg_path(paths);
        let agent_dir = resolve_hub_agent_dir(paths);
        let mut config = load_pi_agy_config_from_path(&cfg_path);
        let state_agy = load_state_catalog(&paths.state_dir.join("catalog.json"));
        let disk_agy = load_antigravity_catalog_strict(&agent_dir.join("antigravity/catalog.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let antigravity = if !disk_agy.is_empty() {
            disk_agy
        } else {
            state_agy
        };
        let custom_models_json = load_models_json_strict(&agent_dir.join("models.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let saved_model_efforts = load_saved_model_efforts_strict(&agent_dir.join("settings.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let catalog_slices = CatalogSlices {
            antigravity,
            gemini_web: fallback_tasks_models(),
            custom_models_json,
            saved_model_efforts,
            has_live_acp: false,
        };
        let models = catalog_slices.merge_sorted(&config.model_effort);
        let pinned_model_ids = load_pinned_models(&paths.state_dir.join("pinned_models.json"));
        let mut sessions: BTreeMap<String, SessionRecord> = BTreeMap::new();
        let mut next_slot: usize = 1;
        let mut next_id: u64 = 1;
        let mut persisted_active: Option<String> = None;

        if let Some(pf) = load_persisted_sessions(&paths.state_dir.join("sessions.json")) {
            persisted_active = pf.active_session_id;
            let mut max_slot = pf.next_slot.saturating_sub(1);
            let mut max_id = pf.next_id.saturating_sub(1);
            for mut detail in pf.sessions {
                if matches!(
                    detail.summary.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                ) {
                    detail.summary.phase = SessionPhase::Idle;
                    detail.summary.started_work_at_ms = None;
                    detail.summary.busy_step = None;
                }
                detail.summary.queued_switch = None;
                detail.summary.queued_prompts.clear();
                if config
                    .session_mux
                    .archived_sessions
                    .iter()
                    .any(|sid| sid == &detail.summary.id)
                {
                    detail.summary.archived = true;
                } else if detail.summary.archived {
                    config
                        .session_mux
                        .archived_sessions
                        .push(detail.summary.id.clone());
                }
                max_slot = max_slot.max(detail.summary.slot_number);
                if let Some(n) = parse_session_numeric_id(&detail.summary.id) {
                    max_id = max_id.max(n);
                }
                let sid = detail.summary.id.clone();
                let next_btw_idx = detail
                    .btw_tabs
                    .iter()
                    .map(|t| t.index)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1)
                    .max(1);
                sessions.insert(
                    sid,
                    SessionRecord {
                        detail,
                        active_turn: None,
                        active_prompt_msg_id: None,
                        gw_cancel_tx: None,
                        queued_prompts: VecDeque::new(),
                        compact_gate: AutoCompactGate::default(),
                        next_btw_idx,
                    },
                );
            }
            next_slot = max_slot.saturating_add(1).max(1);
            next_id = max_id.saturating_add(1).max(1);
        }

        let mut st = Self {
            hub_epoch,
            seq: 0,
            replay: VecDeque::with_capacity(MAX_REPLAY_EVENTS),
            sessions,
            active_session_id: None,
            models,
            pinned_model_ids,
            quota: QuotaSnapshot {
                groups: Vec::new(),
                fetched_at_ms: now_ms(),
            },
            toast_engine,
            web_chats: Vec::new(),
            worktrees_dir: paths.worktrees_dir.clone(),
            dialog_waiters: BTreeMap::new(),
            elicitation_waiters: BTreeMap::new(),
            config,
            cfg_path,
            agent_dir,
            catalog_slices,
            state_dir: paths.state_dir.clone(),
            workspaces_path: paths.state_dir.join("workspaces.json"),
            available_commands: Vec::new(),
            chat_bindings: load_chat_bindings(&paths.state_dir),
            next_slot,
            next_id,
            tx,
            inbox_path: paths.inbox_path.clone(),
            idle_notify: Arc::new(tokio::sync::Notify::new()),
        };
        st.active_session_id = persisted_active
            .filter(|id| st.sessions.get(id).is_some_and(|r| !r.detail.summary.archived))
            .or_else(|| st.pick_fallback_active_session(None));
        Ok(st)
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    pub fn emit(&mut self, payload: HubPayload) -> HubEnvelope {
        self.seq = self.seq.saturating_add(1);
        let env = HubEnvelope {
            hub_epoch: self.hub_epoch,
            seq: self.seq,
            payload,
        };
        if self.replay.len() >= MAX_REPLAY_EVENTS {
            self.replay.pop_front();
        }
        self.replay.push_back(env.clone());
        let _ = self.tx.send(env.clone());
        env
    }

    fn oldest_retained_seq(&self) -> Option<u64> {
        self.replay.front().map(|e| e.seq)
    }

    pub fn persist_inbox(&self) {
        let _ = persist_toast_inbox(&self.inbox_path, &self.toast_engine.inbox());
    }

    pub fn persist_pinned_models(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.pinned_model_ids) {
            let _ = atomic_write_0600(&self.state_dir.join("pinned_models.json"), &bytes);
        }
    }

    pub fn persist_catalog(&self) {
        let agy_only: Vec<&ModelEntry> = self
            .catalog_slices
            .antigravity
            .iter()
            .filter(|m| m.provider == ProviderKind::AntigravityAcp)
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&agy_only) {
            let _ = atomic_write_0600(&self.state_dir.join("catalog.json"), &bytes);
        }
    }

    pub fn reload_disk_slices(&mut self) -> bool {
        let mut changed = false;
        if let Ok(Some(cfg)) = load_pi_agy_config_strict(&self.cfg_path)
            && cfg != self.config
        {
            self.config = cfg;
            changed = true;
        }
        if !self.catalog_slices.has_live_acp
            && let Ok(Some(agy)) =
                load_antigravity_catalog_strict(&self.agent_dir.join("antigravity/catalog.json"))
            && !agy.is_empty()
            && agy != self.catalog_slices.antigravity
        {
            self.catalog_slices.antigravity = agy;
            changed = true;
        }
        match load_models_json_strict(&self.agent_dir.join("models.json")) {
            Ok(Some(custom)) if custom != self.catalog_slices.custom_models_json => {
                self.catalog_slices.custom_models_json = custom;
                changed = true;
            }
            Ok(None) if !self.catalog_slices.custom_models_json.is_empty() => {
                self.catalog_slices.custom_models_json.clear();
                changed = true;
            }
            _ => {}
        }
        match load_saved_model_efforts_strict(&self.agent_dir.join("settings.json")) {
            Ok(Some(efforts)) if efforts != self.catalog_slices.saved_model_efforts => {
                self.catalog_slices.saved_model_efforts = efforts;
                changed = true;
            }
            Ok(None) if !self.catalog_slices.saved_model_efforts.is_empty() => {
                self.catalog_slices.saved_model_efforts.clear();
                changed = true;
            }
            _ => {}
        }
        let merged = self.catalog_slices.merge_sorted(&self.config.model_effort);
        if merged != self.models {
            self.models = merged;
            changed = true;
        }
        changed
    }

    pub fn persist_sessions(&self) {
        let payload = PersistedSessionsFile {
            active_session_id: self.active_session_id.clone(),
            next_slot: self.next_slot,
            next_id: self.next_id,
            sessions: self.sessions.values().map(|r| r.detail.clone()).collect(),
        };
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = atomic_write_0600(&self.state_dir.join("sessions.json"), &bytes);
        }
    }

    pub fn persist_config(&self) {
        let _ = save_pi_agy_config_to_path(&self.cfg_path, &self.config);
    }

    fn sync_archived_config(&mut self, session_id: &str, archived: bool) {
        let list = &mut self.config.session_mux.archived_sessions;
        if archived {
            if !list.iter().any(|sid| sid == session_id) {
                list.push(session_id.to_string());
            }
        } else {
            list.retain(|sid| sid != session_id);
        }
        self.persist_config();
    }

    pub fn pick_fallback_active_session(&self, preferred_cwd: Option<&str>) -> Option<String> {
        self.sessions
            .values()
            .filter(|r| !r.detail.summary.archived)
            .max_by_key(|r| {
                let s = &r.detail.summary;
                (
                    s.message_count > 0 || s.touched,
                    preferred_cwd.is_some_and(|c| s.cwd == c),
                    s.phase == SessionPhase::Working,
                    s.updated_at_ms,
                    std::cmp::Reverse(s.slot_number),
                )
            })
            .map(|r| r.detail.summary.id.clone())
    }

    pub fn active_turns_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|s| {
                matches!(
                    s.detail.summary.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                )
            })
            .count()
    }

    pub fn pending_dialogs_count(&self) -> usize {
        self.toast_engine.pending_dialogs_count()
    }

    pub fn pending_undos_count(&self, now: u64) -> usize {
        self.toast_engine.pending_undos_count(now)
    }

    fn find_model(&self, model_id: &str) -> Option<ModelEntry> {
        self.models
            .iter()
            .find(|m| m.canonical_key() == model_id)
            .or_else(|| self.models.iter().find(|m| m.id == model_id))
            .cloned()
    }

    fn resolve_model(&self, model_id: &str) -> ModelEntry {
        self.find_model(model_id)
            .or_else(|| self.models.first().cloned())
            .unwrap_or_else(default_fallback_model)
    }

    fn emit_toast_event(&mut self, ev: ToastEvent) {
        self.persist_inbox();
        self.emit(HubPayload::Toast { event: ev });
        self.idle_notify.notify_waiters();
    }

    fn emit_toast(&mut self, record: ToastRecord) {
        let ev = self.toast_engine.upsert(record);
        self.emit_toast_event(ev);
    }
}

#[derive(Clone)]
pub struct AppContext {
    pub state: Arc<Mutex<HubState>>,
    pub tailscale_auth: Arc<CachedTailscaleAuth>,
    pub active_sse_clients: Arc<AtomicUsize>,
    pub idle_timeout: Duration,
    pub systemd_managed: bool,
    pub sock_path: PathBuf,
    pub acp_bin_override: Option<PathBuf>,
    pub warn_missing_acp_bin: bool,
    pub shutdown_tx: watch::Sender<bool>,
    quota_refresh_lock: Arc<Mutex<()>>,
    acp_mgr: Arc<std::sync::Mutex<Option<Arc<AcpWorkerManager>>>>,
    acp_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    acp_rx: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<AcpWorkerEvent>>>>,
    gw_tx: mpsc::UnboundedSender<GwEvent>,
    gw_rx: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<GwEvent>>>>,
    pumps_started: Arc<AtomicBool>,
}

impl AppContext {
    pub fn new(
        paths: &AgyHubPaths,
        tailscale_provider: Arc<dyn TailscaleStatusProvider>,
        idle_timeout: Duration,
        systemd_managed: bool,
    ) -> io::Result<Self> {
        let state = HubState::new(paths)?;
        let (shutdown_tx, _rx) = watch::channel(false);
        let (acp_tx, acp_rx) = mpsc::unbounded_channel();
        let (gw_tx, gw_rx) = mpsc::unbounded_channel();
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            tailscale_auth: Arc::new(CachedTailscaleAuth::new(
                tailscale_provider,
                Duration::from_secs(DEFAULT_TAILSCALE_CACHE_SECS),
            )),
            active_sse_clients: Arc::new(AtomicUsize::new(0)),
            idle_timeout,
            systemd_managed,
            sock_path: paths.sock_path.clone(),
            acp_bin_override: None,
            warn_missing_acp_bin: false,
            shutdown_tx,
            quota_refresh_lock: Arc::new(Mutex::new(())),
            acp_mgr: Arc::new(std::sync::Mutex::new(None)),
            acp_tx,
            acp_rx: Arc::new(std::sync::Mutex::new(Some(acp_rx))),
            gw_tx,
            gw_rx: Arc::new(std::sync::Mutex::new(Some(gw_rx))),
            pumps_started: Arc::new(AtomicBool::new(false)),
        })
    }

    pub async fn refresh_quota_from_cli(&self) -> bool {
        let Ok(_refresh_guard) = self.quota_refresh_lock.try_lock() else {
            return false;
        };
        let Some((bin, _)) = resolve_agy_agent_command() else {
            return false;
        };
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(["usage", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_child_safety(&mut cmd);
        let Ok(mut child) = cmd.spawn() else {
            return false;
        };
        let child_pid = child.id();
        let Some(stdout) = child.stdout.take() else {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return false;
        };
        let res = tokio::time::timeout(QUOTA_CLI_TIMEOUT, async {
            let out = read_pipe_draining(stdout, MAX_CHILD_PIPE_BYTES).await?;
            let status = child.wait().await?;
            Ok::<_, io::Error>((out, status))
        })
        .await;
        let Ok(Ok((out, status))) = res else {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return false;
        };
        if !status.success() {
            return false;
        }
        if let Ok(raw) = String::from_utf8(out.bytes)
            && let Some(snap) = parse_agy_usage_json(&raw, now_ms())
        {
            let mut st = self.state.lock().await;
            st.quota = snap.clone();
            st.emit(HubPayload::QuotaUpdated { quota: snap });
            return true;
        }
        false
    }

    fn acp_manager(&self) -> Arc<AcpWorkerManager> {
        let mut guard = self.acp_mgr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mgr) = *guard {
            return mgr.clone();
        }
        let override_cmd = self
            .acp_bin_override
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| (p.clone(), vec!["acp".to_string()]));
        let mgr = Arc::new(AcpWorkerManager::new(override_cmd, self.acp_tx.clone()));
        *guard = Some(mgr.clone());
        mgr
    }

    fn ensure_pumps_started(&self) {
        if self.pumps_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.acp_manager();
        if let Some(rx) = self.acp_rx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            spawn_acp_pump(self.clone(), rx);
        }
        if let Some(rx) = self.gw_rx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            spawn_gw_pump(self.clone(), rx);
        }
    }

    async fn dispatch_next_queued(&self, sid: String) {
        let dispatch = {
            let mut st = self.state.lock().await;
            let Some(rec) = st.sessions.get_mut(&sid) else {
                return;
            };
            if rec.detail.summary.phase != SessionPhase::Idle {
                return;
            }
            let Some(job) = rec.queued_prompts.pop_front() else {
                return;
            };
            rec.detail.summary.queued_prompts = rec
                .queued_prompts
                .iter()
                .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                .collect();
            let now = now_ms();
            let user_msg_id = format!("u-{}-{now}", rec.detail.messages.len() + 1);
            let (_, display_text) = format_prompt_display_text(&job.text, &job.attachments);
            let user_msg = ChatMessage {
                id: user_msg_id,
                role: MessageRole::User,
                text: display_text.clone(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            };
            rec.detail.messages.push(user_msg.clone());
            rec.detail.summary.message_count += 1;
            rec.detail.summary.phase = SessionPhase::Working;
            rec.detail.summary.started_work_at_ms = Some(now);
            rec.detail.summary.updated_at_ms = now;
            rec.detail.summary.last_message_preview = Some(display_text);
            let summary = rec.detail.summary.clone();
            let init = AcpSessionInit {
                session_id: sid.clone(),
                cwd: PathBuf::from(&summary.cwd),
                existing_acp_session_id: summary.acp_session_id.clone(),
                expected_user_turns: rec
                    .detail
                    .messages
                    .iter()
                    .filter(|m| m.role == MessageRole::User)
                    .count()
                    .saturating_sub(1),
                model_id: summary.model_id.clone(),
                effort: summary.effective_effort,
                mode: summary.mode,
            };
            let is_gw = summary.provider == ProviderKind::GeminiWebTasks;
            let hist = rec.detail.messages.clone();
            let asst_msg_id = job.message_id.clone();
            let asst_msg = ChatMessage {
                id: asst_msg_id.clone(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            };
            rec.detail.messages.push(asst_msg.clone());
            rec.active_prompt_msg_id = Some(asst_msg_id.clone());
            let gw_cfg = st.config.gemini_web.clone();
            let state_dir = st.state_dir.clone();
            let binding = st.chat_bindings.get(&sid).cloned();
            st.emit(HubPayload::MessageAppended {
                session_id: sid.clone(),
                message: user_msg,
            });
            st.emit(HubPayload::MessageAppended {
                session_id: sid.clone(),
                message: asst_msg,
            });
            st.emit(HubPayload::SessionUpsert { session: summary });
            (is_gw, init, job, gw_cfg, state_dir, binding, hist, asst_msg_id)
        };
        let (is_gw, init, job, gw_cfg, state_dir, binding, hist, asst_msg_id) = dispatch;
        self.ensure_pumps_started();
        if is_gw {
            let (c_tx, c_rx) = watch::channel(false);
            {
                let mut st = self.state.lock().await;
                if let Some(rec) = st.sessions.get_mut(&sid) {
                    rec.gw_cancel_tx = Some(c_tx);
                }
            }
            let tx = self.gw_tx.clone();
            tokio::spawn(async move {
                let eng = GeminiWebEngine::new(gw_cfg, state_dir);
                let b = binding.unwrap_or_else(|| GwChatBinding {
                    session_id: sid.clone(),
                    gw_session_id: format!("gw-{sid}"),
                    active_cid: None,
                    last_request_id: None,
                    synced_message_count: 0,
                });
                eng.run_tasks_turn(sid, asst_msg_id, init.model_id, b, &hist, &job.attachments, tx, c_rx)
                    .await;
            });
        } else {
            let mgr = self.acp_manager();
            let state_clone = self.state.clone();
            let sid_err = sid;
            let asst_err = asst_msg_id;
            tokio::spawn(async move {
                if let Err(err) = mgr.send_prompt(init, job).await {
                    handle_acp_send_prompt_error(state_clone, sid_err, asst_err, err).await;
                }
            });
        }
    }

    pub async fn is_idle(&self) -> bool {
        let acp_mgr = self.acp_manager();
        acp_mgr.reap_stale_bg_tasks(Duration::from_secs(1800));
        let mut st = self.state.lock().await;
        let mut changed_summaries = Vec::new();
        for (sid, r) in st.sessions.iter_mut() {
            if let Some(h) = acp_mgr.handle(sid) {
                let live_tasks = h.bg_tasks();
                if r.detail.summary.bg_tasks != live_tasks {
                    r.detail.summary.bg_tasks = live_tasks;
                    changed_summaries.push(r.detail.summary.clone());
                }
            }
        }
        for summary in changed_summaries {
            st.emit(HubPayload::SessionUpsert { session: summary });
        }
        let running_bg = st
            .sessions
            .values()
            .any(|r| r.detail.summary.bg_tasks.iter().any(|t| t.running));
        st.active_turns_count() == 0
            && !running_bg
            && self.active_sse_clients.load(Ordering::SeqCst) == 0
            && st.pending_dialogs_count() == 0
            && st.toast_engine.pending_elicitations_count() == 0
            && st.pending_undos_count(now_ms()) == 0
    }

    pub async fn run_idle_watcher(&self) {
        let mut idle_since: Option<Instant> = None;
        let notify = { self.state.lock().await.idle_notify.clone() };
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            if self.is_idle().await {
                let start = *idle_since.get_or_insert_with(Instant::now);
                let elapsed = start.elapsed();
                if elapsed >= self.idle_timeout {
                    self.state.lock().await.persist_sessions();
                    self.acp_manager().close_all().await;
                    let _ = self.shutdown_tx.send(true);
                    return;
                }
                let remaining = self.idle_timeout.saturating_sub(elapsed);
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => {},
                    _ = notify.notified() => {},
                    _ = shutdown_rx.changed() => return,
                }
            } else {
                idle_since = None;
                tokio::select! {
                    _ = notify.notified() => {},
                    _ = shutdown_rx.changed() => return,
                }
            }
        }
    }

    #[cfg(test)]
    pub async fn seed_dialog(
        &self,
        session_id: &str,
        title: &str,
        prompt: &str,
        options: Vec<String>,
    ) -> DialogRequest {
        let mut st = self.state.lock().await;
        let request_id = st.alloc_id("dlg");
        let toast_id = st.alloc_id("tst");
        let now = now_ms();
        let dialog = DialogRequest {
            request_id,
            session_id: session_id.to_string(),
            toast_id,
            title: title.to_string(),
            prompt: prompt.to_string(),
            options,
            created_at_ms: now,
        };
        let ev = st.toast_engine.register_dialog(dialog.clone(), now);
        st.emit_toast_event(ev);
        st.emit(HubPayload::DialogRequested {
            dialog: dialog.clone(),
        });
        dialog
    }

    #[cfg(test)]
    pub async fn seed_undo_toast(&self, session_id: &str, ttl_ms: u64) -> (String, String) {
        let mut st = self.state.lock().await;
        let token = st.alloc_id("undo");
        let toast_id = format!("undo:{token}");
        let ev = st
            .toast_engine
            .register_undo_archive(session_id, "Session", &token, ttl_ms, now_ms());
        st.emit_toast_event(ev);
        (toast_id, token)
    }
}

struct SseClientGuard {
    counter: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for SseClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

async fn tailscale_auth_middleware(
    State(ctx): State<AppContext>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let headers = req.headers();
    let funnel_count = headers.get_all("tailscale-funnel-request").iter().count();
    let raw_logins = headers.get_all("tailscale-user-login");
    let raw_count = raw_logins.iter().count();
    if raw_count > 1 {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let mut logins: Vec<String> = Vec::with_capacity(raw_count);
    for val in raw_logins {
        let Ok(txt) = val.to_str() else {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "unauthorized" })),
            )
                .into_response();
        };
        logins.push(txt.to_string());
    }
    let owner = ctx.tailscale_auth.owner_login().await;
    let peer_ip: IpAddr = addr.ip();
    match verify_tailscale_http_auth(peer_ip, funnel_count, &logins, owner.as_deref()) {
        Ok(_verified) => next.run(req).await,
        Err(code) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::FORBIDDEN);
            (status, Json(serde_json::json!({ "error": "unauthorized" }))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    since: Option<String>,
}

fn parse_cursor(raw: &str) -> Option<(u64, u64)> {
    let (ep, sq) = raw.split_once(':')?;
    Some((ep.parse().ok()?, sq.parse().ok()?))
}

fn make_sse_event(env: &HubEnvelope) -> Event {
    let json = serde_json::to_string(env).unwrap_or_else(|_| "{}".to_string());
    Event::default().id(env.sse_id()).data(json)
}

async fn health(State(ctx): State<AppContext>) -> Json<serde_json::Value> {
    let st = ctx.state.lock().await;
    let now = now_ms();
    Json(serde_json::json!({
        "ok": true,
        "status": "ok",
        "hub_epoch": st.hub_epoch,
        "seq": st.seq,
        "sessions": st.sessions.len(),
        "active_turns": st.active_turns_count(),
        "active_sse_clients": ctx.active_sse_clients.load(Ordering::SeqCst),
        "pending_dialogs": st.pending_dialogs_count(),
        "pending_elicitations": st.toast_engine.pending_elicitations_count(),
        "bg_tasks": st.sessions.values().flat_map(|r| r.detail.summary.bg_tasks.clone()).collect::<Vec<_>>(),
        "pending_undos": st.pending_undos_count(now),
    }))
}

async fn bootstrap(State(ctx): State<AppContext>) -> Json<BootstrapResponse> {
    let mut st = ctx.state.lock().await;
    let _ = st.reload_disk_slices();
    let now = now_ms();
    let sessions = st
        .sessions
        .values()
        .map(|r| r.detail.summary.clone())
        .collect();
    Json(BootstrapResponse {
        hub_epoch: st.hub_epoch,
        snapshot_seq: st.seq,
        sessions,
        active_session_id: st.active_session_id.clone(),
        models: st.models.clone(),
        pinned_model_ids: st.pinned_model_ids.clone(),
        quota: st.quota.clone(),
        active_toasts: st.toast_engine.active_stack(now),
        toast_inbox: st.toast_engine.inbox(),
        pending_dialogs: st.toast_engine.pending_dialogs(),
        web_chats: st.web_chats.clone(),
        config: st.config.clone(),
        pending_elicitations: st.toast_engine.pending_elicitations(),
        available_commands: st.available_commands.clone(),
        saved_model_efforts: st.catalog_slices.saved_model_efforts.clone(),
    })
}

async fn events_sse(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let cursor_str = query.since.or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    });

    let (preamble, rx, notify, hub_epoch) = {
        let st = ctx.state.lock().await;
        let rx = st.tx.subscribe();
        let hub_epoch = st.hub_epoch;
        let latest_seq = st.seq;
        let oldest_seq = st.oldest_retained_seq();
        let mut preamble = Vec::new();

        if let Some(raw) = cursor_str.as_deref() {
            match parse_cursor(raw) {
                Some((ep, since_seq)) if ep == hub_epoch => {
                    let too_old = match oldest_seq {
                        Some(oldest) => since_seq.saturating_add(1) < oldest,
                        None => since_seq < latest_seq,
                    };
                    if too_old || since_seq > latest_seq {
                        preamble.push(HubEnvelope {
                            hub_epoch,
                            seq: latest_seq,
                            payload: HubPayload::SnapshotRequired {
                                hub_epoch,
                                latest_seq,
                            },
                        });
                    } else {
                        for env in &st.replay {
                            if env.seq > since_seq {
                                preamble.push(env.clone());
                            }
                        }
                    }
                }
                _ => {
                    preamble.push(HubEnvelope {
                        hub_epoch,
                        seq: latest_seq,
                        payload: HubPayload::SnapshotRequired {
                            hub_epoch,
                            latest_seq,
                        },
                    });
                }
            }
        }
        (preamble, rx, st.idle_notify.clone(), hub_epoch)
    };

    ctx.active_sse_clients.fetch_add(1, Ordering::SeqCst);
    let guard = SseClientGuard {
        counter: ctx.active_sse_clients.clone(),
        notify,
    };

    let state_arc = ctx.state.clone();
    let s = stream::unfold(
        (VecDeque::from(preamble), rx, guard, state_arc, hub_epoch),
        |(mut pre, mut rx, guard, state_arc, hub_epoch)| async move {
            if let Some(env) = pre.pop_front() {
                return Some((Ok(make_sse_event(&env)), (pre, rx, guard, state_arc, hub_epoch)));
            }
            match rx.recv().await {
                Ok(env) => Some((Ok(make_sse_event(&env)), (pre, rx, guard, state_arc, hub_epoch))),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let latest_seq = state_arc.lock().await.seq;
                    let snap = HubEnvelope {
                        hub_epoch,
                        seq: latest_seq,
                        payload: HubPayload::SnapshotRequired {
                            hub_epoch,
                            latest_seq,
                        },
                    };
                    Some((Ok(make_sse_event(&snap)), (pre, rx, guard, state_arc, hub_epoch)))
                }
                Err(broadcast::error::RecvError::Closed) => None,
            }
        },
    );

    Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(SSE_KEEPALIVE_SECS)))
}

async fn create_session(
    State(ctx): State<AppContext>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    if let Some(slug) = req.auto_worktree_slug.as_deref()
        && let Err(msg) = validate_worktree_slug(slug)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }

    let canon_cwd = match fs::canonicalize(&req.cwd) {
        Ok(p) if p.is_dir() => p,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "cwd must be an existing directory" })),
            )
                .into_response();
        }
    };
    {
        let st = ctx.state.lock().await;
        if let Some(ref mid) = req.model_id
            && st.find_model(mid).is_none()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "unknown model_id" })),
            )
                .into_response();
        }
    }

    let mut worktree_path: Option<String> = None;
    let mut final_cwd = canon_cwd.display().to_string();
    if let Some(slug) = req.auto_worktree_slug.as_deref() {
        let wt_base = { ctx.state.lock().await.worktrees_dir.clone() };
        if let Err(e) = fs::create_dir_all(&wt_base) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": format!("worktree dir creation failed: {e}") })),
            )
                .into_response();
        }
        let base_repo = canon_cwd
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo");
        let dest = wt_base.join(format!("{base_repo}-{slug}"));
        let mut cmd = tokio::process::Command::new("git");
        cmd.current_dir(&canon_cwd)
            .args(["worktree", "add", "-b", slug, "--"])
            .arg(&dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        configure_child_safety(&mut cmd);
        match cmd.output().await {
            Ok(out) if out.status.success() => {
                final_cwd = dest.display().to_string();
                worktree_path = Some(final_cwd.clone());
            }
            Ok(out) => {
                let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": if err_txt.is_empty() { "git worktree add failed".to_string() } else { err_txt }
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": format!("git exec failed: {e}") })),
                )
                    .into_response();
            }
        }
    }

    let mut st = ctx.state.lock().await;
    let parent_detail = match req.parent_id.as_deref() {
        Some(pid) => match st.sessions.get(pid) {
            Some(rec) => Some(rec.detail.clone()),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": "parent session not found" })),
                )
                    .into_response();
            }
        },
        None => None,
    };
    let id = st.alloc_id("sess");
    let slot = st.next_slot;
    st.next_slot += 1;
    let model_id = req.model_id.unwrap_or_else(|| {
        parent_detail
            .as_ref()
            .map(|p| p.summary.model_id.clone())
            .unwrap_or_else(|| {
                st.models
                    .first()
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| default_fallback_model().id)
            })
    });
    let model = st.resolve_model(&model_id);
    let now = now_ms();
    let repo_group = Path::new(&final_cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("default")
        .to_string();
    let (title, messages, message_count, touched, desired_effort, effective_effort, mode) =
        match parent_detail {
            Some(parent) => {
                let msgs = parent.messages;
                let count = msgs.len();
                let is_touched = !msgs.is_empty();
                let title = req
                    .title
                    .unwrap_or_else(|| format!("{} (fork)", parent.summary.title));
                (
                    title,
                    msgs,
                    count,
                    is_touched,
                    parent.summary.desired_effort,
                    parent.summary.effective_effort,
                    parent.summary.mode,
                )
            }
            None => (
                req.title.unwrap_or_else(|| "(empty session)".to_string()),
                Vec::new(),
                0,
                false,
                EffortLevel::Medium,
                EffortLevel::Medium,
                PermissionMode::Default,
            ),
        };
    let model_provider_slug = model.provider_slug().to_string();
    let summary = SessionSummary {
        id: id.clone(),
        slot_number: slot,
        title,
        repo_group,
        cwd: final_cwd,
        parent_id: req.parent_id,
        phase: SessionPhase::Idle,
        started_work_at_ms: None,
        updated_at_ms: now,
        message_count,
        touched,
        archived: false,
        model_id: model.id,
        model_name: model.name,
        desired_effort,
        effective_effort,
        mode,
        model_locked_by: None,
        queued_switch: None,
        context_tokens: 0,
        max_context_tokens: 350_000,
        git: GitSummary {
            branch: req.auto_worktree_slug.clone(),
            is_auto_worktree: req.auto_worktree_slug.is_some(),
            worktree_path,
            ..Default::default()
        },
        margin: MarginSummary::default(),
        last_message_preview: messages.iter().rev().find(|m| !m.text.is_empty()).map(|m| m.text.clone()),
        provider: model.provider,
        provider_slug: Some(model_provider_slug),
        ..Default::default()
    };
    let detail = SessionDetail {
        summary: summary.clone(),
        messages,
        btw_tabs: vec![BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: summary.model_name.clone(),
            messages: Vec::new(),
            working: false,
            queued_prompts: Vec::new(),
        }],
        active_btw_tab: Some("btw-1".into()),
    };
    st.sessions.insert(
        id.clone(),
        SessionRecord {
            detail,
            active_turn: None,
            active_prompt_msg_id: None,
            gw_cancel_tx: None,
            queued_prompts: VecDeque::new(),
            compact_gate: AutoCompactGate::default(),
            next_btw_idx: 2,
        },
    );
    let needs_active = st
        .active_session_id
        .as_deref()
        .is_none_or(|aid| st.sessions.get(aid).is_none_or(|r| r.detail.summary.archived));
    if needs_active {
        st.active_session_id = Some(id);
    }
    st.persist_sessions();
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    (StatusCode::CREATED, Json(summary)).into_response()
}

async fn get_session(State(ctx): State<AppContext>, AxumPath(id): AxumPath<String>) -> Response {
    let st = ctx.state.lock().await;
    match st.sessions.get(&id) {
        Some(rec) => {
            let cursor = format!("{}:{}", st.hub_epoch, st.seq);
            let mut resp = (StatusCode::OK, Json(rec.detail.clone())).into_response();
            if let Ok(val) = axum::http::HeaderValue::from_str(&cursor) {
                resp.headers_mut().insert("x-agy-snapshot-seq", val);
            }
            resp
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response(),
    }
}

async fn activate_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let mut st = ctx.state.lock().await;
    if !st.sessions.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    st.active_session_id = Some(id.clone());
    st.sync_archived_config(&id, false);
    let summary = {
        let rec = st.sessions.get_mut(&id).unwrap();
        rec.detail.summary.unread_done = false;
        rec.detail.summary.archived = false;
        rec.detail.summary.clone()
    };
    st.persist_sessions();
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    (StatusCode::OK, Json(summary)).into_response()
}

async fn send_prompt(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SendPromptRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let now = now_ms();
    let Some(cur_summary) = st.sessions.get(&id).map(|r| r.detail.summary.clone()) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    let cur_slug = cur_summary.effective_provider_slug().to_string();
    let cur_canonical = format!("{cur_slug}/{}", cur_summary.model_id);
    let model = if st
        .models
        .iter()
        .any(|m| m.canonical_key().eq_ignore_ascii_case(&cur_canonical))
    {
        st.resolve_model(&cur_canonical)
    } else {
        st.resolve_model(&cur_summary.model_id)
    };
    if cur_summary.provider == ProviderKind::External || model.provider == ProviderKind::External {
        let slug = if cur_summary.provider == ProviderKind::External {
            cur_slug
        } else {
            model.provider_slug().to_string()
        };
        let tid = st.alloc_id("tst");
        st.emit_toast(ToastRecord {
            id: tid,
            dedupe_key: Some(format!("ext-unsupported:{slug}")),
            session_id: Some(id),
            severity: ToastSeverity::Warning,
            title: format!("Provider '{slug}' unsupported in agy-hub"),
            body: "Switch to an Antigravity or Gemini Web model to send prompts.".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms: Some(now + 5_000),
            resolved: false,
        });
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "external_provider_unsupported",
                "provider": slug,
            })),
        )
            .into_response();
    }
    if let Some(ref gk) = model.quota_group_key
        && let Some((0, _)) = primary_remaining_pct(&st.quota, gk)
    {
        let tid = st.alloc_id("tst");
        st.emit_toast(ToastRecord {
            id: tid,
            dedupe_key: Some(format!("quota-zero:{gk}")),
            session_id: Some(id),
            severity: ToastSeverity::Warning,
            title: format!("{} quota exhausted (0%)", model.name),
            body: "Switch to a model with remaining capacity".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![ToastAction {
                id: "switch_model".into(),
                label: "Switch model".into(),
                hotkey_hint: Some("alt+p".into()),
                dialog_request_id: None,
                undo_token: None,
            }],
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms: None,
            resolved: false,
        });
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "quota_exhausted" })),
        )
            .into_response();
    }

    if let Some(ref btw_id) = req.btw_tab_id {
        let msg_id = st.alloc_id("bmsg");
        let reply_id = st.alloc_id("bmsg");
        let Some(rec) = st.sessions.get_mut(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if let Some(tab) = rec.detail.btw_tabs.iter_mut().find(|t| &t.id == btw_id) {
            tab.messages.push(ChatMessage {
                id: msg_id,
                role: MessageRole::User,
                text: req.text.clone(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            });
            tab.messages.push(ChatMessage {
                id: reply_id,
                role: MessageRole::Assistant,
                text: format!("[/btw] {}", req.text),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            });
        }
        let tabs = rec.detail.btw_tabs.clone();
        let active_tab = rec.detail.active_btw_tab.clone();
        st.emit(HubPayload::BtwUpdated {
            session_id: id,
            tabs,
            active_tab,
        });
        return (StatusCode::ACCEPTED, Json(serde_json::json!({ "btw": true }))).into_response();
    }

    if req.attachments.len() > 4 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "too many attachments (max 4)" })),
        )
            .into_response();
    }
    let total_att_bytes: usize = req.attachments.iter().map(|a| a.base64_data.len()).sum();
    if total_att_bytes > 14_000_000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "attachments exceed 14MB limit" })),
        )
            .into_response();
    }

    let msg_id = st.alloc_id("msg");
    let assistant_msg_id = st.alloc_id("msg");
    let auto_compact_cfg = st.config.auto_compact.clone();
    let gw_cfg = st.config.gemini_web.clone();
    let state_dir = st.state_dir.clone();
    let binding = st.chat_bindings.get(&id).cloned();
    let is_gw = model.provider == ProviderKind::GeminiWebTasks;
    let has_acp = match &ctx.acp_bin_override {
        Some(p) => !p.as_os_str().is_empty(),
        None => resolve_agy_agent_command().is_some(),
    };
    let use_acp_worker = !is_gw && has_acp;

    let rec = st.sessions.get_mut(&id).unwrap();
    let is_busy = matches!(
        rec.detail.summary.phase,
        SessionPhase::Working | SessionPhase::WaitingInput
    );

    if is_busy {
        if use_acp_worker && req.delivery == PromptDelivery::ImmediateOrQueue {
            if rec.queued_prompts.len() >= MAX_QUEUED_PROMPTS {
                let sid_copy = rec.detail.summary.id.clone();
                let tid = st.alloc_id("tst");
                let now = now_ms();
                st.emit_toast(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("queue-full:{sid_copy}")),
                    session_id: Some(sid_copy),
                    severity: ToastSeverity::Warning,
                    title: "Prompt queue full (max 16)".into(),
                    body: "Wait for a running prompt to finish before queueing more.".into(),
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 5_000),
                    resolved: false,
                });
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({ "error": "prompt queue full" })),
                )
                    .into_response();
            }
            rec.queued_prompts.push_back(AcpPromptJob {
                message_id: assistant_msg_id,
                text: req.text,
                attachments: req.attachments,
                is_compact: false,
            });
            rec.detail.summary.queued_prompts = rec
                .queued_prompts
                .iter()
                .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                .collect();
            let depth = rec.queued_prompts.len();
            let summary = rec.detail.summary.clone();
            st.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "session": summary, "queued": true, "queue_depth": depth, "seq": st.seq })),
            )
                .into_response();
        }
        if use_acp_worker && req.delivery == PromptDelivery::SteerInterrupt {
            let sid_cancel = id.clone();
            let mgr = ctx.acp_manager();
            tokio::spawn(async move {
                mgr.cancel_or_steer(&sid_cancel).await;
            });
        } else {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "turn already active" })),
            )
                .into_response();
        }
    }

    let prior_history: Vec<(String, String)> = rec
        .detail
        .messages
        .iter()
        .rev()
        .take(12)
        .rev()
        .map(|m| {
            let role = match m.role {
                MessageRole::User => "User",
                MessageRole::Assistant => "Assistant",
                MessageRole::Tool => "Tool",
                MessageRole::System => "System",
            };
            (role.to_string(), m.text.clone())
        })
        .collect();
    let (att_label, display_text) = format_prompt_display_text(&req.text, &req.attachments);
    let user_msg = ChatMessage {
        id: msg_id,
        role: MessageRole::User,
        text: display_text.clone(),
        thought: None,
        created_at_ms: now,
        tool_calls: Vec::new(),
        is_recovered: false,
    };
    if !rec.detail.summary.touched {
        let title_src = if req.text.trim().is_empty() && !att_label.is_empty() {
            att_label.as_str()
        } else {
            req.text.as_str()
        };
        rec.detail.summary.title = title_src.chars().take(48).collect();
    }
    rec.detail.messages.push(user_msg.clone());
    rec.detail.summary.message_count += 1;
    rec.detail.summary.touched = true;
    rec.detail.summary.phase = SessionPhase::Working;
    rec.detail.summary.started_work_at_ms = Some(now);
    rec.detail.summary.updated_at_ms = now;
    rec.detail.summary.last_message_preview = Some(display_text);

    let session_id = id.clone();
    let prompt_text = req.text;
    let session_cwd = rec.detail.summary.cwd.clone();
    let turn_model_id = rec.detail.summary.model_id.clone();
    let turn_effort = rec.detail.summary.effective_effort;
    let turn_mode = rec.detail.summary.mode;
    let acp_sid = rec.detail.summary.acp_session_id.clone();
    let expected_turns = rec
        .detail
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .count()
        .saturating_sub(1);
    let hist_msgs = rec.detail.messages.clone();

    if is_gw {
        let asst_msg = ChatMessage {
            id: assistant_msg_id.clone(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: now,
            tool_calls: Vec::new(),
            is_recovered: false,
        };
        rec.detail.messages.push(asst_msg.clone());
        rec.active_prompt_msg_id = Some(assistant_msg_id.clone());
        let summary = rec.detail.summary.clone();
        let seq_now = st.seq;
        st.emit(HubPayload::MessageAppended {
            session_id: id.clone(),
            message: user_msg,
        });
        st.emit(HubPayload::MessageAppended {
            session_id: id,
            message: asst_msg,
        });
        st.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        let (c_tx, c_rx) = watch::channel(false);
        if let Some(rec) = st.sessions.get_mut(&session_id) {
            rec.gw_cancel_tx = Some(c_tx);
        }
        st.idle_notify.notify_waiters();
        drop(st);
        ctx.ensure_pumps_started();
        let tx = ctx.gw_tx.clone();
        tokio::spawn(async move {
            let eng = GeminiWebEngine::new(gw_cfg, state_dir);
            let b = binding.unwrap_or_else(|| GwChatBinding {
                session_id: session_id.clone(),
                gw_session_id: format!("gw-{session_id}"),
                active_cid: None,
                last_request_id: None,
                synced_message_count: 0,
            });
            eng.run_tasks_turn(
                session_id,
                assistant_msg_id,
                turn_model_id,
                b,
                &hist_msgs,
                &req.attachments,
                tx,
                c_rx,
            )
            .await;
        });
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "session": summary, "seq": seq_now })),
        )
            .into_response();
    }

    if use_acp_worker {
        let raw_job = AcpPromptJob {
            message_id: assistant_msg_id.clone(),
            text: prompt_text,
            attachments: req.attachments,
            is_compact: false,
        };
        let (job, _compacted) = rec.compact_gate.intercept_prompt(
            raw_job,
            &auto_compact_cfg,
            rec.detail.summary.provider,
            rec.detail.summary.context_tokens,
            format!("cmp-{}", now),
        );
        let active_asst_id = job.message_id.clone();
        let asst_msg = ChatMessage {
            id: active_asst_id.clone(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: now,
            tool_calls: Vec::new(),
            is_recovered: false,
        };
        rec.detail.messages.push(asst_msg.clone());
        rec.active_prompt_msg_id = Some(active_asst_id.clone());
        let summary = rec.detail.summary.clone();
        let seq_now = st.seq;
        st.emit(HubPayload::MessageAppended {
            session_id: id.clone(),
            message: user_msg,
        });
        st.emit(HubPayload::MessageAppended {
            session_id: id,
            message: asst_msg,
        });
        st.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        st.idle_notify.notify_waiters();
        drop(st);
        ctx.ensure_pumps_started();
        let init = AcpSessionInit {
            session_id: session_id.clone(),
            cwd: PathBuf::from(&session_cwd),
            existing_acp_session_id: acp_sid,
            expected_user_turns: expected_turns,
            model_id: turn_model_id,
            effort: turn_effort,
            mode: turn_mode,
        };
        let mgr = ctx.acp_manager();
        let state_clone = ctx.state.clone();
        let sid_err = session_id;
        let asst_err = active_asst_id;
        tokio::spawn(async move {
            if let Err(err) = mgr.send_prompt(init, job).await {
                handle_acp_send_prompt_error(state_clone, sid_err, asst_err, err).await;
            }
        });
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "session": summary, "seq": seq_now })),
        )
            .into_response();
    }

    let _ = (
        &assistant_msg_id,
        &session_cwd,
        &turn_model_id,
        &turn_effort,
        &turn_mode,
        &prior_history,
        &prompt_text,
    );
    let warn_msg = if ctx.warn_missing_acp_bin {
        let text = "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy.".to_string();
        let diag_msg = ChatMessage {
            id: assistant_msg_id,
            role: MessageRole::Assistant,
            text: text.clone(),
            thought: None,
            created_at_ms: now,
            tool_calls: Vec::new(),
            is_recovered: false,
        };
        if let Some(rec) = st.sessions.get_mut(&id) {
            rec.detail.messages.push(diag_msg.clone());
            rec.detail.summary.message_count += 1;
            rec.detail.summary.last_message_preview = Some(text.clone());
        }
        Some((diag_msg, text))
    } else {
        None
    };
    let state_clone = ctx.state.clone();
    let task = tokio::spawn(async move {
        run_session_turn(state_clone, session_id).await;
    });
    if let Some(rec) = st.sessions.get_mut(&id) {
        rec.active_turn = Some(ActiveTurn {
            abort_handle: task.abort_handle(),
            child_pid: None,
        });
    }
    let summary = st.sessions[&id].detail.summary.clone();
    st.emit(HubPayload::MessageAppended {
        session_id: id.clone(),
        message: user_msg,
    });
    if let Some((diag_msg, text)) = warn_msg {
        st.emit(HubPayload::MessageAppended {
            session_id: id.clone(),
            message: diag_msg,
        });
        let tid = st.alloc_id("tst");
        st.emit_toast(ToastRecord {
            id: tid,
            dedupe_key: Some(format!("missing-acp-bin:{id}")),
            session_id: Some(id),
            severity: ToastSeverity::Warning,
            title: "Antigravity ACP binary not found".into(),
            body: text,
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms: Some(now + 8_000),
            resolved: false,
        });
    }
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    st.persist_sessions();
    st.idle_notify.notify_waiters();
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "session": summary, "seq": st.seq })),
    )
        .into_response()
}

async fn handle_acp_send_prompt_error(
    state: Arc<Mutex<HubState>>,
    session_id: String,
    assistant_msg_id: String,
    err: String,
) {
    let mut st = state.lock().await;
    let now = now_ms();
    let is_active = st.sessions.get(&session_id).is_some_and(|r| {
        matches!(
            r.detail.summary.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        ) && r.active_prompt_msg_id.as_deref() == Some(assistant_msg_id.as_str())
    });
    if !is_active {
        return;
    }
    let err_text = format!("ACP worker error: {err}");
    let mut delta_event = None;
    let mut appended_event = None;
    if let Some(rec) = st.sessions.get_mut(&session_id) {
        rec.active_turn = None;
        rec.active_prompt_msg_id = None;
        rec.detail.summary.phase = SessionPhase::Failed;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.busy_step = None;
        rec.detail.summary.updated_at_ms = now;
        rec.detail.summary.last_message_preview = Some(err_text.clone());
        if let Some(msg) = rec
            .detail
            .messages
            .iter_mut()
            .find(|m| m.id == assistant_msg_id)
        {
            let delta = if msg.text.is_empty() {
                msg.text = err_text.clone();
                err_text.clone()
            } else {
                let appended = format!("\n{err_text}");
                msg.text.push_str(&appended);
                appended
            };
            delta_event = Some(HubPayload::TurnDelta {
                session_id: session_id.clone(),
                message_id: assistant_msg_id,
                text_delta: delta,
                thought_delta: None,
            });
        } else {
            let msg = ChatMessage {
                id: assistant_msg_id,
                role: MessageRole::Assistant,
                text: err_text.clone(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            };
            rec.detail.messages.push(msg.clone());
            rec.detail.summary.message_count += 1;
            appended_event = Some(HubPayload::MessageAppended {
                session_id: session_id.clone(),
                message: msg,
            });
        }
    }
    cleanup_session_dialogs(&mut st, &session_id, now);
    for (eid, ev) in st
        .toast_engine
        .abort_session_elicitations(&session_id, now)
    {
        st.elicitation_waiters.remove(&eid);
        st.emit(HubPayload::ElicitationResolved {
            request_id: eid,
            action: ElicitationReplyAction::Cancel,
        });
        st.emit_toast_event(ev);
    }
    if let Some(ev) = delta_event {
        st.emit(ev);
    }
    if let Some(ev) = appended_event {
        st.emit(ev);
    }
    let tid = st.alloc_id("tst");
    st.emit_toast(ToastRecord {
        id: tid,
        dedupe_key: Some(format!("acp-send-err:{session_id}")),
        session_id: Some(session_id.clone()),
        severity: ToastSeverity::Error,
        title: "ACP worker error".into(),
        body: err_text,
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: now,
        updated_at_ms: now,
        expires_at_ms: Some(now + 8_000),
        resolved: false,
    });
    if let Some(summary) = st.sessions.get(&session_id).map(|r| r.detail.summary.clone()) {
        st.emit(HubPayload::SessionUpsert { session: summary });
    }
    st.persist_sessions();
    st.idle_notify.notify_waiters();
}

fn apply_promoted_switch(st: &mut HubState, session_id: &str, q: agy_core::types::QueuedModelSwitch, now: u64) {
    let model = st.resolve_model(&q.model_id);
    let has_reasoning = !is_non_reasoning_orchestrator_id(&model.id) && model.has_reasoning();
    if let Some(rec) = st.sessions.get_mut(session_id) {
        rec.detail.summary.model_id = model.id.clone();
        rec.detail.summary.model_name = model.name.clone();
        rec.detail.summary.provider = model.provider;
        rec.detail.summary.provider_slug = Some(model.provider_slug().to_string());
        rec.detail.summary.desired_effort = q.desired_effort;
        rec.detail.summary.effective_effort = q.effective_effort;
    }
    let body = if has_reasoning {
        format!("Queued model applied (effort: {})", q.effective_effort.as_str())
    } else {
        "Queued model applied".to_string()
    };
    let tid = st.alloc_id("tst");
    st.emit_toast(ToastRecord {
        id: tid,
        dedupe_key: Some(format!("model-switch:{session_id}")),
        session_id: Some(session_id.to_string()),
        severity: ToastSeverity::Info,
        title: format!("Switched to {}", model.name),
        body,
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: now,
        updated_at_ms: now,
        expires_at_ms: Some(now + 4_000),
        resolved: false,
    });
}

async fn run_session_turn(state: Arc<Mutex<HubState>>, session_id: String) {
    tokio::time::sleep(Duration::from_millis(80)).await;
    complete_turn(state, session_id).await;
}

fn cleanup_session_dialogs(st: &mut HubState, session_id: &str, now: u64) {
    for (req_id, toast_ev) in st.toast_engine.abort_session_dialogs(session_id, now) {
        st.dialog_waiters.remove(&req_id);
        st.emit_toast_event(toast_ev);
        st.emit(HubPayload::DialogResolved {
            request_id: req_id,
            choice: "cancelled".into(),
        });
    }
}

async fn complete_turn(state: Arc<Mutex<HubState>>, session_id: String) {
    let mut st = state.lock().await;
    let now = now_ms();
    let promoted = {
        let Some(rec) = st.sessions.get_mut(&session_id) else {
            return;
        };
        if !matches!(
            rec.detail.summary.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        ) {
            return;
        }
        rec.active_turn = None;
        rec.active_prompt_msg_id = None;
        rec.detail.summary.phase = SessionPhase::Idle;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.updated_at_ms = now;
        rec.detail.summary.queued_switch.take()
    };
    cleanup_session_dialogs(&mut st, &session_id, now);

    if let Some(q) = promoted {
        apply_promoted_switch(&mut st, &session_id, q, now);
    }

    if let Some(summary) = st.sessions.get(&session_id).map(|r| r.detail.summary.clone()) {
        st.emit(HubPayload::SessionUpsert { session: summary });
    }
    st.persist_sessions();
    st.idle_notify.notify_waiters();
}

fn abort_session_turn(st: &mut HubState, session_id: &str) {
    let now = now_ms();
    if let Some(rec) = st.sessions.get_mut(session_id) {
        if let Some(turn) = rec.active_turn.take() {
            turn.abort_handle.abort();
            if let Some(pid) = turn.child_pid {
                kill_process_group(pid);
            }
        }
        rec.active_prompt_msg_id = None;
        if let Some(tx) = rec.gw_cancel_tx.take() {
            let _ = tx.send(true);
        }
        rec.queued_prompts.clear();
        rec.detail.summary.queued_prompts.clear();
        rec.detail.summary.phase = SessionPhase::Aborted;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.updated_at_ms = now;
    }
    cleanup_session_dialogs(st, session_id, now);
    for (eid, ev) in st.toast_engine.abort_session_elicitations(session_id, now) {
        st.elicitation_waiters.remove(&eid);
        st.emit(HubPayload::ElicitationResolved {
            request_id: eid,
            action: ElicitationReplyAction::Cancel,
        });
        st.emit_toast_event(ev);
    }
    st.idle_notify.notify_waiters();
}

async fn cancel_turn(State(ctx): State<AppContext>, AxumPath(id): AxumPath<String>) -> Response {
    let mut st = ctx.state.lock().await;
    if !st.sessions.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    abort_session_turn(&mut st, &id);
    let summary = st.sessions[&id].detail.summary.clone();
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    drop(st);
    let mgr = ctx.acp_manager();
    let sid = id;
    tokio::spawn(async move {
        mgr.cancel_or_steer(&sid).await;
    });
    (StatusCode::OK, Json(summary)).into_response()
}

async fn archive_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let undo_token = st.alloc_id("undo");
    let now = now_ms();
    let Some(rec) = st.sessions.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    let preferred_cwd = rec.detail.summary.cwd.clone();
    rec.detail.summary.archived = true;
    rec.detail.summary.touched = true;
    rec.detail.summary.updated_at_ms = now;
    let summary = rec.detail.summary.clone();
    st.sync_archived_config(&id, true);
    if st.active_session_id.as_deref() == Some(id.as_str()) {
        st.active_session_id = st.pick_fallback_active_session(Some(&preferred_cwd));
    }
    let ev = st.toast_engine.register_undo_archive(
        &id,
        &summary.title,
        &undo_token,
        UNDO_ARCHIVE_TTL_MS,
        now,
    );
    st.emit_toast_event(ev);
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    st.persist_sessions();
    (StatusCode::OK, Json(summary)).into_response()
}

async fn update_model(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateModelRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let current_seq = st.seq;
    let now = now_ms();

    if !st.sessions.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }

    if let Some(ref mid) = req.model_id
        && st.find_model(mid).is_none()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "unknown model_id" })),
        )
            .into_response();
    }

    if let Some(pin_id) = req.toggle_pin_model_id.clone() {
        if let Some(pos) = st.pinned_model_ids.iter().position(|p| p == &pin_id) {
            st.pinned_model_ids.remove(pos);
        } else {
            st.pinned_model_ids.push(pin_id);
        }
        st.persist_pinned_models();
        let models = st.models.clone();
        let pins = st.pinned_model_ids.clone();
        st.emit(HubPayload::CatalogUpdated {
            models,
            pinned_model_ids: pins,
        });
    }

    let cur_summary = st.sessions[&id].detail.summary.clone();
    let next_lock = if req.toggle_lock {
        if cur_summary.model_locked_by.is_some() {
            None
        } else {
            Some("user".to_string())
        }
    } else {
        cur_summary.model_locked_by.clone()
    };

    let wants_model_change = req.model_id.as_deref().is_some_and(|mid| {
        if let Some(target) = st.find_model(mid) {
            target.id != cur_summary.model_id
                || target.provider_slug() != cur_summary.effective_provider_slug()
        } else {
            mid != cur_summary.model_id
        }
    });
    let wants_effort_change = req
        .desired_effort
        .is_some_and(|eff| eff != cur_summary.desired_effort);
    let needs_switch_eval =
        wants_model_change || wants_effort_change || req.force_interrupt_expected_seq.is_some();

    let mut push_model_and_effort = false;
    if needs_switch_eval {
        let mut eval_summary = cur_summary.clone();
        if req.toggle_lock {
            eval_summary.model_locked_by = None;
        }
        let target_id = req.model_id.clone().unwrap_or_else(|| {
            format!(
                "{}/{}",
                cur_summary.effective_provider_slug(),
                cur_summary.model_id
            )
        });
        let target_model = st.resolve_model(&target_id);
        let desired_effort = req.desired_effort.unwrap_or(cur_summary.desired_effort);
        let quota_clone = st.quota.clone();

        let decision = match evaluate_model_switch(
            &eval_summary,
            &target_model,
            desired_effort,
            &quota_clone,
            current_seq,
            req.force_interrupt_expected_seq,
        ) {
            Ok(d) => d,
            Err("stale_expected_seq") => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "stale_expected_seq",
                        "current_seq": current_seq,
                    })),
                )
                    .into_response();
            }
            Err(other) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": other })),
                )
                    .into_response();
            }
        };

        match decision {
            SwitchDecision::BlockedLocked { locked_by } => {
                let tid = st.alloc_id("tst");
                st.emit_toast(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("lock-warn:{id}")),
                    session_id: Some(id),
                    severity: ToastSeverity::Warning,
                    title: "Model is locked".into(),
                    body: format!("Locked by {locked_by} (press Alt+K to unlock)"),
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 4_000),
                    resolved: false,
                });
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "model_locked", "locked_by": locked_by })),
                )
                    .into_response();
            }
            SwitchDecision::BlockedQuotaZero { model_id } => {
                let tid = st.alloc_id("tst");
                st.emit_toast(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("quota-zero:{model_id}")),
                    session_id: Some(id),
                    severity: ToastSeverity::Warning,
                    title: format!("{} quota exhausted (0%)", target_model.name),
                    body: "Pick another model with remaining capacity".into(),
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 5_000),
                    resolved: false,
                });
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "quota_zero", "model_id": model_id })),
                )
                    .into_response();
            }
            SwitchDecision::QueuedNextTurn(mut queued) => {
                queued.model_id = target_model.canonical_key();
                let rec = st.sessions.get_mut(&id).unwrap();
                if target_model.has_reasoning()
                    && !is_non_reasoning_orchestrator_id(&target_model.id)
                {
                    rec.detail.summary.desired_effort = desired_effort;
                } else {
                    queued.desired_effort = rec.detail.summary.desired_effort;
                    queued.effective_effort = rec.detail.summary.effective_effort;
                }
                rec.detail.summary.queued_switch = Some(queued);
            }
            SwitchDecision::AppliedImmediate {
                model_id,
                effective_effort,
            } => {
                push_model_and_effort = true;
                if req.force_interrupt_expected_seq.is_some()
                    && matches!(
                        st.sessions[&id].detail.summary.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    )
                {
                    abort_session_turn(&mut st, &id);
                    let mgr = ctx.acp_manager();
                    let sid_c = id.clone();
                    tokio::spawn(async move {
                        mgr.cancel_or_steer(&sid_c).await;
                    });
                }
                let target_provider_slug = target_model.provider_slug().to_string();
                let target_has_reasoning =
                    target_model.has_reasoning() && !is_non_reasoning_orchestrator_id(&model_id);
                let rec = st.sessions.get_mut(&id).unwrap();
                rec.detail.summary.model_id = model_id;
                rec.detail.summary.model_name = target_model.name;
                rec.detail.summary.provider = target_model.provider;
                rec.detail.summary.provider_slug = Some(target_provider_slug);
                if target_has_reasoning {
                    rec.detail.summary.desired_effort = desired_effort;
                    rec.detail.summary.effective_effort = effective_effort;
                }
                rec.detail.summary.queued_switch = None;
            }
        }
    }

    {
        let rec = st.sessions.get_mut(&id).unwrap();
        rec.detail.summary.model_locked_by = next_lock;
        if let Some(mode) = req.mode {
            rec.detail.summary.mode = mode;
        }
        rec.detail.summary.updated_at_ms = now;
    }

    let summary = st.sessions[&id].detail.summary.clone();
    let model_has_reasoning = !is_non_reasoning_orchestrator_id(&summary.model_id)
        && st
            .find_model(&format!(
                "{}/{}",
                summary.effective_provider_slug(),
                summary.model_id
            ))
            .or_else(|| st.find_model(&summary.model_id))
            .is_some_and(|m| m.has_reasoning());
    st.persist_sessions();
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    st.idle_notify.notify_waiters();
    drop(st);
    let mgr = ctx.acp_manager();
    if summary.provider == ProviderKind::AntigravityAcp && mgr.handle(&id).is_some() {
        let sid_cfg = id;
        let mid = summary.model_id.clone();
        let eff = summary.effective_effort;
        let req_mode = req.mode;
        tokio::spawn(async move {
            if push_model_and_effort {
                let _ = mgr.set_config_option(&sid_cfg, "model", &mid).await;
                if model_has_reasoning {
                    let _ = mgr
                        .set_config_option(&sid_cfg, "thought_level", eff.as_str())
                        .await;
                }
            }
            if let Some(mode) = req_mode {
                let _ = mgr
                    .set_config_option(&sid_cfg, "mode", mode.as_str())
                    .await;
            }
        });
    }
    (StatusCode::OK, Json(summary)).into_response()
}

fn maybe_resume_working(st: &mut HubState, session_id: &str) {
    let has_pending_dialog = st
        .toast_engine
        .pending_dialogs()
        .iter()
        .any(|d| d.session_id == session_id);
    let has_pending_elic = st
        .toast_engine
        .pending_elicitations()
        .iter()
        .any(|e| e.session_id == session_id);
    if !has_pending_dialog
        && !has_pending_elic
        && let Some(rec) = st.sessions.get_mut(session_id)
        && rec.detail.summary.phase == SessionPhase::WaitingInput
    {
        rec.detail.summary.phase = SessionPhase::Working;
        rec.detail.summary.updated_at_ms = now_ms();
        let summary = rec.detail.summary.clone();
        st.emit(HubPayload::SessionUpsert { session: summary });
    }
}

async fn reply_dialog(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<DialogReplyRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    if st
        .toast_engine
        .pending_dialogs()
        .iter()
        .any(|d| d.request_id == request_id)
        && !st.toast_engine.dialog_has_option(&request_id, &req.choice)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid dialog option" })),
        )
            .into_response();
    }
    let dlg_sid = st
        .toast_engine
        .pending_dialogs()
        .into_iter()
        .find(|d| d.request_id == request_id)
        .map(|d| d.session_id);
    let (outcome, toast_ev) = st
        .toast_engine
        .resolve_dialog(&request_id, &req.choice, now_ms());
    match outcome {
        CasOutcome::Applied => {
            if let Some(ev) = toast_ev {
                st.emit_toast_event(ev);
            }
            if let Some(tx) = st.dialog_waiters.remove(&request_id) {
                let _ = tx.send(req.choice.clone());
            }
            st.emit(HubPayload::DialogResolved {
                request_id,
                choice: req.choice,
            });
            if let Some(sid) = dlg_sid {
                maybe_resume_working(&mut st, &sid);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "outcome": "applied" })),
            )
                .into_response()
        }
        CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}

async fn toast_action(
    State(ctx): State<AppContext>,
    AxumPath(toast_id): AxumPath<String>,
    Json(req): Json<ActionReplyRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let now = now_ms();
    let (outcome, toast_ev, side_effect) = st.toast_engine.resolve_toast_action(
        &toast_id,
        &req.action_id,
        req.undo_token.as_deref(),
        now,
    );
    if let Some(ev) = toast_ev {
        st.emit_toast_event(ev);
    }
    match outcome {
        CasOutcome::Applied => {
            match side_effect {
                Some(ToastSideEffect::UndoArchive { session_id }) => {
                    if let Some(rec) = st.sessions.get_mut(&session_id) {
                        rec.detail.summary.archived = false;
                        rec.detail.summary.updated_at_ms = now;
                        let summary = rec.detail.summary.clone();
                        st.sync_archived_config(&session_id, false);
                        st.persist_sessions();
                        st.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                Some(ToastSideEffect::DialogReply { request_id, choice }) => {
                    let sid = st
                        .toast_engine
                        .inbox()
                        .into_iter()
                        .find(|t| t.id == toast_id)
                        .and_then(|t| t.session_id);
                    if let Some(tx) = st.dialog_waiters.remove(&request_id) {
                        let _ = tx.send(choice.clone());
                    }
                    st.emit(HubPayload::DialogResolved { request_id, choice });
                    if let Some(s) = sid {
                        maybe_resume_working(&mut st, &s);
                    }
                }
                Some(ToastSideEffect::ElicitationReply { request_id, action }) => {
                    let sid = st
                        .toast_engine
                        .inbox()
                        .into_iter()
                        .find(|t| t.id == toast_id)
                        .and_then(|t| t.session_id);
                    if let Some(tx) = st.elicitation_waiters.remove(&request_id) {
                        let _ = tx.send(ElicitationReplyRequest {
                            action,
                            values: BTreeMap::new(),
                        });
                    }
                    st.emit(HubPayload::ElicitationResolved { request_id, action });
                    if let Some(s) = sid {
                        maybe_resume_working(&mut st, &s);
                    }
                }
                None => {}
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "outcome": "applied" })),
            )
                .into_response()
        }
        CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}


fn spawn_acp_pump(ctx: AppContext, mut rx: mpsc::UnboundedReceiver<AcpWorkerEvent>) {
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let mut next_sid = None;
            {
                let mut st = ctx.state.lock().await;
                let now = now_ms();
                match ev {
                    AcpWorkerEvent::CatalogDiscovered { models } => {
                        st.catalog_slices.antigravity = models;
                        st.catalog_slices.has_live_acp = true;
                        st.models = st.catalog_slices.merge_sorted(&st.config.model_effort);
                        st.persist_catalog();
                        let (ms, pins) = (st.models.clone(), st.pinned_model_ids.clone());
                        st.emit(HubPayload::CatalogUpdated {
                            models: ms,
                            pinned_model_ids: pins,
                        });
                    }
                    AcpWorkerEvent::CommandsUpdated { commands, .. } => {
                        st.available_commands = commands.clone();
                        st.emit(HubPayload::CommandsUpdated { commands });
                    }
                    AcpWorkerEvent::AcpSessionBound {
                        session_id,
                        acp_session_id,
                        ..
                    } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.acp_session_id = Some(acp_session_id);
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::SessionInfoUpdated { session_id, title } => {
                        if let Some(t) = title.filter(|x| !x.trim().is_empty())
                            && let Some(r) = st.sessions.get_mut(&session_id)
                        {
                            r.detail.summary.title = t;
                            r.detail.summary.updated_at_ms = now;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::ConfigSynced {
                        session_id,
                        model_id,
                        effort,
                        mode,
                    } => {
                        let resolved_model = model_id
                            .as_deref()
                            .and_then(|mid| st.find_model(mid));
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            let guard_active = r.detail.summary.model_locked_by.is_some()
                                || r.detail.summary.queued_switch.is_some();
                            if !guard_active {
                                if let Some(mid) = model_id
                                    && r.detail.summary.model_id != mid
                                {
                                    r.detail.summary.model_id = mid;
                                    if let Some(m) = resolved_model {
                                        r.detail.summary.model_name = m.name;
                                        r.detail.summary.provider = m.provider;
                                    }
                                }
                                if let Some(ef) = effort
                                    && !is_non_reasoning_orchestrator_id(&r.detail.summary.model_id)
                                {
                                    r.detail.summary.effective_effort = ef;
                                }
                            }
                            if let Some(md) = mode {
                                r.detail.summary.mode = md;
                            }
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::PlanUpdated { session_id, steps } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.margin.steps = steps;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::UsageUpdated {
                        session_id,
                        context_tokens,
                        max_context_tokens,
                    } => {
                        let thr = st.config.auto_compact.threshold_tokens;
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.context_tokens = context_tokens;
                            if let Some(mx) = max_context_tokens {
                                r.detail.summary.max_context_tokens = mx;
                            }
                            r.compact_gate.on_usage_update(context_tokens, thr);
                            r.detail.summary.post_compact_stale = r.compact_gate.post_compact_stale;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::TurnStarted { session_id, .. } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.phase = SessionPhase::Working;
                            r.detail.summary.started_work_at_ms = Some(now);
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::TurnDelta {
                        session_id,
                        message_id,
                        text_delta,
                        thought_delta,
                    } => {
                        let new_msg = if let Some(r) = st.sessions.get_mut(&session_id) {
                            if let Some(m) = r.detail.messages.iter_mut().find(|m| m.id == message_id)
                            {
                                m.text.push_str(&text_delta);
                                if let Some(ref th) = thought_delta {
                                    m.thought.get_or_insert_with(String::new).push_str(th);
                                }
                                None
                            } else {
                                let placeholder = ChatMessage {
                                    id: message_id.clone(),
                                    role: MessageRole::Assistant,
                                    text: String::new(),
                                    thought: None,
                                    created_at_ms: now,
                                    tool_calls: Vec::new(),
                                    is_recovered: false,
                                };
                                let mut stored = placeholder.clone();
                                stored.text = text_delta.clone();
                                stored.thought = thought_delta.clone();
                                r.detail.messages.push(stored);
                                Some(placeholder)
                            }
                        } else {
                            None
                        };
                        if let Some(message) = new_msg {
                            st.emit(HubPayload::MessageAppended {
                                session_id: session_id.clone(),
                                message,
                            });
                        }
                        st.emit(HubPayload::TurnDelta {
                            session_id,
                            message_id,
                            text_delta,
                            thought_delta,
                        });
                    }
                    AcpWorkerEvent::ToolCallUpsert {
                        session_id,
                        message_id,
                        tool_call,
                    } => {
                        let busy = format!("{} {}", tool_call.verb_active, tool_call.target);
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.busy_step = Some(busy);
                            let updated_msg = if let Some(m) =
                                r.detail.messages.iter_mut().find(|m| m.id == message_id)
                            {
                                if let Some(pos) =
                                    m.tool_calls.iter().position(|t| t.id == tool_call.id)
                                {
                                    m.tool_calls[pos] = tool_call;
                                } else {
                                    m.tool_calls.push(tool_call);
                                }
                                m.clone()
                            } else {
                                let msg = ChatMessage {
                                    id: message_id,
                                    role: MessageRole::Assistant,
                                    text: String::new(),
                                    thought: None,
                                    created_at_ms: now,
                                    tool_calls: vec![tool_call],
                                    is_recovered: false,
                                };
                                r.detail.messages.push(msg.clone());
                                msg
                            };
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::MessageAppended {
                                session_id: session_id.clone(),
                                message: updated_msg,
                            });
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::BgTasksChanged {
                        session_id,
                        bg_tasks,
                    } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.bg_tasks = bg_tasks;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    AcpWorkerEvent::TurnCompleted {
                        session_id,
                        phase,
                        error,
                        is_compact,
                        ..
                    } => {
                        let is_active = st.active_session_id.as_deref() == Some(session_id.as_str());
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.active_prompt_msg_id = None;
                            r.detail.summary.phase = phase;
                            r.detail.summary.busy_step = None;
                            r.detail.summary.updated_at_ms = now;
                            if !is_active {
                                r.detail.summary.unread_done = true;
                            }
                            if let Ok(Some(job)) =
                                r.compact_gate.on_turn_finished(is_compact, phase == SessionPhase::Idle && error.is_none())
                            {
                                r.queued_prompts.push_front(job);
                            }
                            r.detail.summary.post_compact_stale = r.compact_gate.post_compact_stale;
                            if let Some(cid) = r.detail.summary.acp_session_id.clone()
                                && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
                                && let Some(brain) = find_brain_dir(&home, &cid)
                            {
                                let (margin, tasks, _) =
                                    read_full_margin_and_tasks(&brain, Some(&home), Some(&cid), now);
                                r.detail.summary.margin = margin;
                                let mut merged = tasks;
                                for existing in r.detail.summary.bg_tasks.iter() {
                                    if !merged.iter().any(|t| t.id == existing.id) {
                                        merged.push(existing.clone());
                                    }
                                }
                                r.detail.summary.bg_tasks = merged;
                            }
                        }
                        cleanup_session_dialogs(&mut st, &session_id, now);
                        for (eid, ev) in st.toast_engine.abort_session_elicitations(&session_id, now) {
                            st.elicitation_waiters.remove(&eid);
                            st.emit(HubPayload::ElicitationResolved {
                                request_id: eid,
                                action: ElicitationReplyAction::Cancel,
                            });
                            st.emit_toast_event(ev);
                        }
                        let promoted = st
                            .sessions
                            .get_mut(&session_id)
                            .and_then(|r| r.detail.summary.queued_switch.take());
                        if let Some(q) = promoted {
                            apply_promoted_switch(&mut st, &session_id, q, now);
                        }
                        if let Some(r) = st.sessions.get(&session_id) {
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        st.persist_sessions();
                        st.idle_notify.notify_waiters();
                        next_sid = (phase == SessionPhase::Idle && error.is_none()).then_some(session_id);
                    }
                    AcpWorkerEvent::PermissionRequested { dialog, responder } => {
                        let req_id = dialog.request_id.clone();
                        let sid = dialog.session_id.clone();
                        st.dialog_waiters.insert(req_id, responder);
                        if let Some(r) = st.sessions.get_mut(&sid) {
                            r.detail.summary.phase = SessionPhase::WaitingInput;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        let ev = st.toast_engine.register_dialog(dialog.clone(), now);
                        st.emit_toast_event(ev);
                        st.emit(HubPayload::DialogRequested { dialog });
                    }
                    AcpWorkerEvent::ElicitationRequested {
                        elicitation,
                        responder,
                    } => {
                        let req_id = elicitation.request_id.clone();
                        let sid = elicitation.session_id.clone();
                        st.elicitation_waiters.insert(req_id, responder);
                        if let Some(r) = st.sessions.get_mut(&sid) {
                            r.detail.summary.phase = SessionPhase::WaitingInput;
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        let ev = st.toast_engine.register_elicitation(elicitation.clone(), now);
                        st.emit_toast_event(ev);
                        st.emit(HubPayload::ElicitationRequested { elicitation });
                    }
                    AcpWorkerEvent::Toast {
                        session_id,
                        severity,
                        title,
                        body,
                    } => {
                        let tid = st.alloc_id("tst");
                        st.emit_toast(ToastRecord {
                            id: tid,
                            dedupe_key: None,
                            session_id,
                            severity,
                            title,
                            body,
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: None,
                            resolved: false,
                        });
                    }
                    AcpWorkerEvent::AuthRequired {
                        session_id,
                        message,
                        auth_methods,
                    } => {
                        let tid = st.alloc_id("tst");
                        st.emit_toast(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("auth-req:{session_id}")),
                            session_id: Some(session_id),
                            severity: ToastSeverity::Error,
                            title: "ACP authentication required".into(),
                            body: format!("{message} ({})", auth_methods.join(", ")),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: None,
                            resolved: false,
                        });
                    }
                    AcpWorkerEvent::WorkerExited {
                        session_id,
                        unexpected,
                    } => {
                        let had_active_turn = st
                            .sessions
                            .get(&session_id)
                            .is_some_and(|r| matches!(r.detail.summary.phase, SessionPhase::Working | SessionPhase::WaitingInput));
                        if unexpected && had_active_turn {
                            if let Some(r) = st.sessions.get_mut(&session_id) {
                                r.detail.summary.phase = SessionPhase::Failed;
                                r.detail.summary.busy_step = None;
                                let summary = r.detail.summary.clone();
                                st.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            cleanup_session_dialogs(&mut st, &session_id, now);
                            for (eid, ev) in
                                st.toast_engine.abort_session_elicitations(&session_id, now)
                            {
                                st.elicitation_waiters.remove(&eid);
                                st.emit(HubPayload::ElicitationResolved {
                                    request_id: eid,
                                    action: ElicitationReplyAction::Cancel,
                                });
                                st.emit_toast_event(ev);
                            }
                            let tid = st.alloc_id("tst");
                            st.emit_toast(ToastRecord {
                                id: tid,
                                dedupe_key: Some(format!("acp-exit:{session_id}")),
                                session_id: Some(session_id.clone()),
                                severity: ToastSeverity::Error,
                                title: "ACP process exited unexpectedly".into(),
                                body: "Retry your prompt to respawn the ACP worker".into(),
                                progress_pct: None,
                                repeat_count: 1,
                                actions: Vec::new(),
                                created_at_ms: now,
                                updated_at_ms: now,
                                expires_at_ms: None,
                                resolved: false,
                            });
                        }
                        if unexpected
                            && let Some(r) = st.sessions.get_mut(&session_id)
                            && !r.detail.summary.bg_tasks.is_empty()
                        {
                            r.detail.summary.bg_tasks.clear();
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        st.idle_notify.notify_waiters();
                    }
                }
            }
            if let Some(sid) = next_sid {
                ctx.dispatch_next_queued(sid).await;
            }
        }
    });
}

fn spawn_gw_pump(ctx: AppContext, mut rx: mpsc::UnboundedReceiver<GwEvent>) {
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let mut next_sid = None;
            {
                let mut st = ctx.state.lock().await;
                let now = now_ms();
                match ev {
                    GwEvent::TurnDelta {
                        session_id,
                        message_id,
                        text_delta,
                        thought_delta,
                    } => {
                        if let Some(r) = st.sessions.get_mut(&session_id)
                            && let Some(m) = r.detail.messages.iter_mut().find(|m| m.id == message_id)
                        {
                            m.text.push_str(&text_delta);
                            if let Some(ref th) = thought_delta {
                                m.thought.get_or_insert_with(String::new).push_str(th);
                            }
                        }
                        st.emit(HubPayload::TurnDelta {
                            session_id,
                            message_id,
                            text_delta,
                            thought_delta,
                        });
                    }
                    GwEvent::StatusUpdated { session_id, status } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.summary.gw_status = Some(status);
                            let summary = r.detail.summary.clone();
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                    }
                    GwEvent::BindingUpdated {
                        session_id,
                        binding,
                    } => {
                        st.chat_bindings.insert(session_id, binding);
                        let _ = save_chat_bindings_0600(&st.state_dir, &st.chat_bindings);
                    }
                    GwEvent::MessageAppended {
                        session_id,
                        message,
                    } => {
                        if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.detail.messages.push(message.clone());
                            r.detail.summary.message_count = r.detail.messages.len();
                        }
                        st.emit(HubPayload::MessageAppended {
                            session_id,
                            message,
                        });
                    }
                    GwEvent::TurnCompleted {
                        session_id,
                        phase,
                        error,
                        ..
                    } => {
                        let promoted = if let Some(r) = st.sessions.get_mut(&session_id) {
                            r.gw_cancel_tx = None;
                            r.active_prompt_msg_id = None;
                            r.detail.summary.phase = phase;
                            r.detail.summary.updated_at_ms = now;
                            r.detail.summary.queued_switch.take()
                        } else {
                            None
                        };
                        if let Some(q) = promoted {
                            apply_promoted_switch(&mut st, &session_id, q, now);
                        }
                        if let Some(summary) = st.sessions.get(&session_id).map(|r| r.detail.summary.clone()) {
                            st.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        st.persist_sessions();
                        st.idle_notify.notify_waiters();
                        next_sid = (phase == SessionPhase::Idle && error.is_none()).then_some(session_id);
                    }
                    GwEvent::Toast {
                        session_id,
                        severity,
                        title,
                        body,
                    } => {
                        let tid = st.alloc_id("tst");
                        st.emit_toast(ToastRecord {
                            id: tid,
                            dedupe_key: None,
                            session_id,
                            severity,
                            title,
                            body,
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: None,
                            resolved: false,
                        });
                    }
                }
            }
            if let Some(sid) = next_sid {
                ctx.dispatch_next_queued(sid).await;
            }
        }
    });
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct WorkspacesFile {
    active_name: Option<String>,
    #[serde(default)]
    presets: BTreeMap<String, Vec<String>>,
}

async fn get_config(State(ctx): State<AppContext>) -> Json<PiAgyConfig> {
    Json(ctx.state.lock().await.config.clone())
}

async fn update_config(State(ctx): State<AppContext>, Json(mut cfg): Json<PiAgyConfig>) -> Response {
    if let Err(msg) = crate::gemini_web::validate_server_url(&cfg.gemini_web.effective_server_url()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }
    cfg.auto_compact.threshold_tokens = cfg
        .auto_compact
        .threshold_tokens
        .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
    let mut st = ctx.state.lock().await;
    match save_pi_agy_config_to_path(&st.cfg_path, &cfg) {
        Ok(saved) => {
            st.config = saved.clone();
            let catalog_changed = st.reload_disk_slices();
            if catalog_changed {
                let (ms, pins) = (st.models.clone(), st.pinned_model_ids.clone());
                st.emit(HubPayload::CatalogUpdated {
                    models: ms,
                    pinned_model_ids: pins,
                });
            }
            st.emit(HubPayload::ConfigUpdated {
                config: saved.clone(),
            });
            (StatusCode::OK, Json(saved)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_session(State(ctx): State<AppContext>, AxumPath(id): AxumPath<String>) -> Response {
    let exists = {
        let mut st = ctx.state.lock().await;
        let now = now_ms();
        let preferred_cwd = st.sessions.get(&id).map(|r| r.detail.summary.cwd.clone());
        abort_session_turn(&mut st, &id);
        cleanup_session_dialogs(&mut st, &id, now);
        for (eid, ev) in st.toast_engine.abort_session_elicitations(&id, now) {
            st.elicitation_waiters.remove(&eid);
            st.emit(HubPayload::ElicitationResolved {
                request_id: eid,
                action: ElicitationReplyAction::Cancel,
            });
            st.emit_toast_event(ev);
        }
        let removed = st.sessions.remove(&id).is_some();
        if removed {
            st.sync_archived_config(&id, false);
            if st.active_session_id.as_deref() == Some(id.as_str()) {
                st.active_session_id =
                    st.pick_fallback_active_session(preferred_cwd.as_deref());
            }
            st.persist_sessions();
            st.emit(HubPayload::SessionRemoved {
                session_id: id.clone(),
            });
            st.idle_notify.notify_waiters();
        }
        removed
    };
    if !exists {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mgr = ctx.acp_manager();
    tokio::spawn(async move {
        mgr.close_session(&id).await;
    });
    (StatusCode::OK, Json(serde_json::json!({ "deleted": true }))).into_response()
}

async fn rename_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RenameSessionRequest>,
) -> Response {
    let trimmed = req.title.trim();
    if trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "title must not be empty" })),
        )
            .into_response();
    }
    let mut st = ctx.state.lock().await;
    let Some(rec) = st.sessions.get_mut(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    rec.detail.summary.title = trimmed.to_string();
    rec.detail.summary.touched = true;
    rec.detail.summary.updated_at_ms = now_ms();
    let summary = rec.detail.summary.clone();
    st.persist_sessions();
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    (StatusCode::OK, Json(summary)).into_response()
}

async fn btw_action(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<BtwActionRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let now = now_ms();
    if !st.sessions.contains_key(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut promoted_session = None;
    let mut summary_text = None;
    match req {
        BtwActionRequest::NewTab { model_id } => {
            let mname = model_id.as_deref().map(|mid| st.resolve_model(mid).name);
            let rec = st.sessions.get_mut(&id).unwrap();
            let idx = rec.next_btw_idx;
            rec.next_btw_idx += 1;
            let tid = format!("btw-{idx}");
            rec.detail.btw_tabs.push(BtwTab {
                id: tid.clone(),
                index: idx,
                model_name: mname.unwrap_or_else(|| rec.detail.summary.model_name.clone()),
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            });
            rec.detail.active_btw_tab = Some(tid);
        }
        BtwActionRequest::CloseTab { tab_id } => {
            let rec = st.sessions.get_mut(&id).unwrap();
            rec.detail.btw_tabs.retain(|t| t.id != tab_id);
            if rec.detail.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                rec.detail.active_btw_tab = rec.detail.btw_tabs.last().map(|t| t.id.clone());
            }
        }
        BtwActionRequest::SelectTab { tab_id } => {
            let rec = st.sessions.get_mut(&id).unwrap();
            rec.detail.active_btw_tab = Some(tab_id);
        }
        BtwActionRequest::ClearTab { tab_id } => {
            let rec = st.sessions.get_mut(&id).unwrap();
            if let Some(t) = rec.detail.btw_tabs.iter_mut().find(|t| t.id == tab_id) {
                t.messages.clear();
            }
        }
        BtwActionRequest::PromoteTab { tab_id } => {
            let (parent_cwd, parent_repo, model_id, model_name, provider, tab_msgs) = {
                let rec = st.sessions.get_mut(&id).unwrap();
                let Some(pos) = rec.detail.btw_tabs.iter().position(|t| t.id == tab_id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let tab = rec.detail.btw_tabs.remove(pos);
                if rec.detail.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                    rec.detail.active_btw_tab = rec.detail.btw_tabs.last().map(|t| t.id.clone());
                }
                (
                    rec.detail.summary.cwd.clone(),
                    rec.detail.summary.repo_group.clone(),
                    rec.detail.summary.model_id.clone(),
                    rec.detail.summary.model_name.clone(),
                    rec.detail.summary.provider,
                    tab.messages,
                )
            };
            let child_id = st.alloc_id("sess");
            let slot = st.next_slot;
            st.next_slot += 1;
            let title = tab_msgs
                .first()
                .map(|m| m.text.chars().take(48).collect())
                .unwrap_or_else(|| "Promoted /btw".into());
            let child_summary = SessionSummary {
                id: child_id.clone(),
                slot_number: slot,
                title,
                repo_group: parent_repo,
                cwd: parent_cwd,
                parent_id: Some(id.clone()),
                phase: SessionPhase::Idle,
                started_work_at_ms: None,
                updated_at_ms: now,
                message_count: tab_msgs.len(),
                touched: true,
                archived: false,
                model_id,
                model_name: model_name.clone(),
                desired_effort: EffortLevel::Medium,
                effective_effort: EffortLevel::Medium,
                mode: PermissionMode::Default,
                provider,
                ..Default::default()
            };
            let child_detail = SessionDetail {
                summary: child_summary.clone(),
                messages: tab_msgs,
                btw_tabs: vec![BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name,
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                }],
                active_btw_tab: Some("btw-1".into()),
            };
            st.sessions.insert(
                child_id,
                SessionRecord {
                    detail: child_detail,
                    active_turn: None,
                    active_prompt_msg_id: None,
                    gw_cancel_tx: None,
                    queued_prompts: VecDeque::new(),
                    compact_gate: AutoCompactGate::default(),
                    next_btw_idx: 2,
                },
            );
            st.emit(HubPayload::SessionUpsert {
                session: child_summary.clone(),
            });
            promoted_session = Some(child_summary);
        }
        BtwActionRequest::SummarizeTab { tab_id } => {
            let rec = st.sessions.get(&id).unwrap();
            let Some(t) = rec.detail.btw_tabs.iter().find(|t| t.id == tab_id) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            summary_text = Some(
                t.messages
                    .iter()
                    .map(|m| m.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
        BtwActionRequest::AbortTab { tab_id } => {
            let rec = st.sessions.get_mut(&id).unwrap();
            let Some(t) = rec.detail.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            t.working = false;
            t.queued_prompts.clear();
        }
    }
    let rec = st.sessions.get(&id).unwrap();
    let tabs = rec.detail.btw_tabs.clone();
    let active_tab = rec.detail.active_btw_tab.clone();
    st.emit(HubPayload::BtwUpdated {
        session_id: id,
        tabs: tabs.clone(),
        active_tab: active_tab.clone(),
    });
    (
        StatusCode::OK,
        Json(BtwActionResponse {
            tabs,
            active_tab,
            promoted_session,
            summary_text,
        }),
    )
        .into_response()
}

async fn reply_elicitation(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<ElicitationReplyRequest>,
) -> Response {
    let mut st = ctx.state.lock().await;
    let elic_sid = st
        .toast_engine
        .pending_elicitations()
        .into_iter()
        .find(|e| e.request_id == request_id)
        .map(|e| e.session_id);
    if elic_sid.is_some()
        && let Err(msg) = st.toast_engine.validate_elicitation_reply(&request_id, &req)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }
    let (outcome, toast_ev) = st
        .toast_engine
        .resolve_elicitation(&request_id, &req, now_ms());
    if let Some(ev) = toast_ev {
        st.emit_toast_event(ev);
    }
    match outcome {
        CasOutcome::Applied => {
            let action = req.action;
            if let Some(tx) = st.elicitation_waiters.remove(&request_id) {
                let _ = tx.send(req);
            }
            st.emit(HubPayload::ElicitationResolved { request_id, action });
            if let Some(sid) = elic_sid {
                maybe_resume_working(&mut st, &sid);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "outcome": "applied" })),
            )
                .into_response()
        }
        CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}

async fn get_web_chats(State(ctx): State<AppContext>) -> Response {
    let cfg = ctx.state.lock().await.config.gemini_web.clone();
    match list_web_chats(&cfg).await {
        Ok(list) => {
            let mut st = ctx.state.lock().await;
            st.web_chats = list.clone();
            st.emit(HubPayload::WebChatsUpdated {
                web_chats: list.clone(),
            });
            (StatusCode::OK, Json(list)).into_response()
        }
        Err(_) => {
            let list = ctx.state.lock().await.web_chats.clone();
            (StatusCode::OK, Json(list)).into_response()
        }
    }
}

async fn open_web_chat(
    State(ctx): State<AppContext>,
    Json(req): Json<OpenWebChatRequest>,
) -> Response {
    let cfg = ctx.state.lock().await.config.gemini_web.clone();
    let (title, msgs) = fetch_web_chat_messages(&cfg, &req.cid)
        .await
        .unwrap_or_else(|_| (req.cid.clone(), Vec::new()));
    let mut st = ctx.state.lock().await;
    let now = now_ms();
    let existing_sid = st
        .chat_bindings
        .iter()
        .find(|(_, b)| b.active_cid.as_deref() == Some(req.cid.as_str()))
        .map(|(k, _)| k.clone())
        .filter(|sid| st.sessions.contains_key(sid));
    let summary = if let Some(sid) = existing_sid {
        let rec = st.sessions.get_mut(&sid).unwrap();
        let cur_len = rec.detail.messages.len();
        if msgs.len() > cur_len {
            for m in &msgs[cur_len..] {
                rec.detail.messages.push(m.clone());
            }
            rec.detail.summary.message_count = rec.detail.messages.len();
            rec.detail.summary.updated_at_ms = now;
        }
        let s = rec.detail.summary.clone();
        st.active_session_id = Some(sid.clone());
        st.emit(HubPayload::SessionUpsert { session: s.clone() });
        s
    } else {
        let sid = st.alloc_id("sess");
        let slot = st.next_slot;
        st.next_slot += 1;
        let repo_group = Path::new(&req.cwd)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("web")
            .to_string();
        let s = SessionSummary {
            id: sid.clone(),
            slot_number: slot,
            title,
            repo_group,
            cwd: req.cwd,
            parent_id: None,
            phase: SessionPhase::Idle,
            started_work_at_ms: None,
            updated_at_ms: now,
            message_count: msgs.len(),
            touched: true,
            archived: false,
            model_id: "carbon:tasks".into(),
            model_name: "Carbon Tasks".into(),
            desired_effort: EffortLevel::Medium,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            provider: ProviderKind::GeminiWebTasks,
            ..Default::default()
        };
        let detail = SessionDetail {
            summary: s.clone(),
            messages: msgs.clone(),
            btw_tabs: vec![BtwTab {
                id: "btw-1".into(),
                index: 1,
                model_name: s.model_name.clone(),
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            }],
            active_btw_tab: Some("btw-1".into()),
        };
        st.sessions.insert(
            sid.clone(),
            SessionRecord {
                detail,
                active_turn: None,
                active_prompt_msg_id: None,
                gw_cancel_tx: None,
                queued_prompts: VecDeque::new(),
                compact_gate: AutoCompactGate::default(),
                next_btw_idx: 2,
            },
        );
        st.chat_bindings.insert(
            sid.clone(),
            GwChatBinding {
                session_id: sid.clone(),
                gw_session_id: format!("gw-{sid}"),
                active_cid: Some(req.cid),
                last_request_id: None,
                synced_message_count: msgs.len(),
            },
        );
        let _ = save_chat_bindings_0600(&st.state_dir, &st.chat_bindings);
        st.active_session_id = Some(sid);
        st.emit(HubPayload::SessionUpsert { session: s.clone() });
        s
    };
    (StatusCode::OK, Json(summary)).into_response()
}

async fn workspaces(
    State(ctx): State<AppContext>,
    Json(req): Json<WorkspaceActionRequest>,
) -> Response {
    let st = ctx.state.lock().await;
    let mut wf: WorkspacesFile = fs::read(&st.workspaces_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let message = match req {
        WorkspaceActionRequest::Save { name } => {
            let n = name.unwrap_or_else(|| "default".into());
            wf.presets
                .insert(n.clone(), st.sessions.keys().cloned().collect());
            wf.active_name = Some(n.clone());
            if let Err(e) = atomic_write_0600(
                &st.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            format!("saved {n}")
        }
        WorkspaceActionRequest::Restore { name } => {
            wf.active_name = name.or(wf.active_name);
            "restored".into()
        }
        WorkspaceActionRequest::Clear => {
            wf.presets.clear();
            wf.active_name = None;
            if let Err(e) = atomic_write_0600(
                &st.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            "cleared".into()
        }
        WorkspaceActionRequest::Status => "status".into(),
    };
    let saved_sessions = wf
        .active_name
        .as_ref()
        .and_then(|n| wf.presets.get(n))
        .map(|v| v.len())
        .unwrap_or(0);
    (
        StatusCode::OK,
        Json(WorkspaceActionResponse {
            saved_sessions,
            active_name: wf.active_name,
            message,
        }),
    )
        .into_response()
}

async fn agy_command(
    State(ctx): State<AppContext>,
    Json(req): Json<AgyCommandRequest>,
) -> Response {
    match req {
        AgyCommandRequest::GwReload => {
            let cfg = ctx.state.lock().await.config.gemini_web.clone();
            let message = match list_web_chats(&cfg).await {
                Ok(list) => {
                    let count = list.len();
                    let mut st = ctx.state.lock().await;
                    st.web_chats = list.clone();
                    st.emit(HubPayload::WebChatsUpdated { web_chats: list });
                    format!("Reloaded {count} Gemini Web chats")
                }
                Err(e) => {
                    let cached_len = ctx.state.lock().await.web_chats.len();
                    format!("Gemini Web reload offline ({cached_len} cached): {e}")
                }
            };
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message,
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::GwSave => {
            let st = ctx.state.lock().await;
            if let Err(e) = save_chat_bindings_0600(&st.state_dir, &st.chat_bindings) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Saved {} Gemini Web bindings", st.chat_bindings.len()),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::MemoryStatus => {
            let st = ctx.state.lock().await;
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!(
                        "Memory status: {} sessions, {} web bindings",
                        st.sessions.len(),
                        st.chat_bindings.len()
                    ),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::MemorySync => {
            let st = ctx.state.lock().await;
            let _ = save_chat_bindings_0600(&st.state_dir, &st.chat_bindings);
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Memory synced ({} sessions)", st.sessions.len()),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::RefreshQuota => {
            let refresh_ctx = ctx.clone();
            tokio::spawn(async move {
                let _ = refresh_ctx.refresh_quota_from_cli().await;
            });
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: "Refreshing usage quota...".to_string(),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        _ => {}
    }
    if let AgyCommandRequest::LoadSavedSession {
        ref acp_session_id,
        ref cwd,
    } = req
    {
        let mut st = ctx.state.lock().await;
        let sid = st.alloc_id("sess");
        let slot = st.next_slot;
        st.next_slot += 1;
        let now = now_ms();
        let repo_group = Path::new(cwd)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("default")
            .to_string();
        let model = st.resolve_model("gemini-pro-orchestrator");
        let summary = SessionSummary {
            id: sid.clone(),
            slot_number: slot,
            title: format!("Saved {acp_session_id}"),
            repo_group,
            cwd: cwd.clone(),
            parent_id: None,
            phase: SessionPhase::Idle,
            started_work_at_ms: None,
            updated_at_ms: now,
            message_count: 0,
            touched: true,
            archived: false,
            model_id: model.id,
            model_name: model.name.clone(),
            desired_effort: EffortLevel::Medium,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            provider: ProviderKind::AntigravityAcp,
            acp_session_id: Some(acp_session_id.clone()),
            ..Default::default()
        };
        let detail = SessionDetail {
            summary: summary.clone(),
            messages: Vec::new(),
            btw_tabs: vec![BtwTab {
                id: "btw-1".into(),
                index: 1,
                model_name: model.name,
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            }],
            active_btw_tab: Some("btw-1".into()),
        };
        st.sessions.insert(
            sid.clone(),
            SessionRecord {
                detail,
                active_turn: None,
                active_prompt_msg_id: None,
                gw_cancel_tx: None,
                queued_prompts: VecDeque::new(),
                compact_gate: AutoCompactGate::default(),
                next_btw_idx: 2,
            },
        );
        st.active_session_id = Some(sid);
        st.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        return (
            StatusCode::OK,
            Json(AgyCommandResponse {
                message: format!("Loaded session {acp_session_id}"),
                saved_sessions: Vec::new(),
                loaded_session: Some(summary),
                auth_methods: Vec::new(),
            }),
        )
            .into_response();
    }
    match ctx.acp_manager().run_agy_command(&req).await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

pub fn build_api_router(ctx: AppContext) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/bootstrap", get(bootstrap))
        .route("/v1/events", get(events_sse))
        .route("/v1/sessions", post(create_session))
        .route("/v1/config", get(get_config).post(update_config))
        .route("/v1/sessions/{id}", get(get_session).delete(delete_session))
        .route("/v1/sessions/{id}/activate", post(activate_session))
        .route("/v1/sessions/{id}/rename", post(rename_session))
        .route("/v1/sessions/{id}/prompt", post(send_prompt))
        .route("/v1/sessions/{id}/cancel", post(cancel_turn))
        .route("/v1/sessions/{id}/archive", post(archive_session))
        .route("/v1/sessions/{id}/model", post(update_model))
        .route("/v1/sessions/{id}/btw", post(btw_action))
        .route("/v1/dialogs/{request_id}/reply", post(reply_dialog))
        .route("/v1/elicitations/{request_id}/reply", post(reply_elicitation))
        .route("/v1/toasts/{toast_id}/action", post(toast_action))
        .route("/v1/web-chats", get(get_web_chats))
        .route("/v1/web-chats/open", post(open_web_chat))
        .route("/v1/workspaces", post(workspaces))
        .route("/v1/agy/command", post(agy_command))
        .with_state(ctx)
}

pub fn build_tcp_router(ctx: AppContext) -> Router {
    build_api_router(ctx.clone()).layer(middleware::from_fn_with_state(
        ctx,
        tailscale_auth_middleware,
    ))
}

pub async fn run_daemon() -> io::Result<()> {
    let inherited = take_systemd_listen_fds()?;
    let systemd_managed = inherited.is_systemd_managed();
    let paths = resolve_hub_paths();
    let idle_ms = std::env::var("AGY_HUB_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_TIMEOUT_MS);

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(SystemTailscaleProvider),
        Duration::from_millis(idle_ms),
        systemd_managed,
    )?;
    ctx.warn_missing_acp_bin = true;

    let quota_ctx = ctx.clone();
    tokio::spawn(async move {
        quota_ctx.refresh_quota_from_cli().await;
    });

    let quota_tick_ctx = ctx.clone();
    let mut quota_shutdown_rx = ctx.shutdown_tx.subscribe();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(120));
        interval.tick().await;
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    quota_tick_ctx.refresh_quota_from_cli().await;
                }
                _ = quota_shutdown_rx.changed() => break,
            }
        }
    });

    let gw_refresh_ctx = ctx.clone();
    tokio::spawn(async move {
        let cfg = { gw_refresh_ctx.state.lock().await.config.gemini_web.clone() };
        if cfg.server_url.trim().is_empty() {
            return;
        }
        if let Ok(Ok(fetched)) =
            tokio::time::timeout(Duration::from_secs(2), gemini_web::fetch_tasks_models(&cfg))
                .await
            && !fetched.is_empty()
        {
            let mut st = gw_refresh_ctx.state.lock().await;
            st.catalog_slices.gemini_web = fetched;
            st.models = st.catalog_slices.merge_sorted(&st.config.model_effort);
            let (models, pinned_model_ids) = (st.models.clone(), st.pinned_model_ids.clone());
            st.emit(HubPayload::CatalogUpdated {
                models,
                pinned_model_ids,
            });
        }
    });

    let mut _lock: Option<InstanceLock> = None;
    let mut unix_listeners: Vec<PeerCredUnixListener> = Vec::new();
    let mut tcp_listeners: Vec<TcpListener> = Vec::new();

    if systemd_managed {
        for std_unix in inherited.unix {
            unix_listeners.push(PeerCredUnixListener::from_std(std_unix)?);
        }
        for std_tcp in inherited.tcp {
            std_tcp.set_nonblocking(true)?;
            tcp_listeners.push(TcpListener::from_std(std_tcp)?);
        }
    } else {
        let (lock, std_unix) = bind_standalone_uds(&paths)?;
        _lock = Some(lock);
        unix_listeners.push(PeerCredUnixListener::from_std(std_unix)?);
        if let Ok(tcp_addr) = std::env::var("AGY_HUB_TCP_BIND")
            && !tcp_addr.trim().is_empty()
        {
            let parsed: SocketAddr = tcp_addr.trim().parse().map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid AGY_HUB_TCP_BIND: {e}"),
                )
            })?;
            if !parsed.ip().is_loopback() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "AGY_HUB_TCP_BIND must be a loopback address",
                ));
            }
            tcp_listeners.push(TcpListener::bind(parsed).await?);
        }
    }

    let sig_tx = ctx.shutdown_tx.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match signal(SignalKind::terminate()) {
                Ok(mut sigterm) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = sigterm.recv() => {}
                    }
                }
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = sig_tx.send(true);
    });

    let idle_ctx = ctx.clone();
    tokio::spawn(async move {
        idle_ctx.run_idle_watcher().await;
    });

    let mut handles = Vec::new();
    for listener in unix_listeners {
        let app = build_api_router(ctx.clone());
        let mut rx = ctx.shutdown_tx.subscribe();
        handles.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
        }));
    }
    for listener in tcp_listeners {
        let app = build_tcp_router(ctx.clone());
        let mut rx = ctx.shutdown_tx.subscribe();
        handles.push(tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
        }));
    }

    for h in handles {
        let _ = h.await;
    }
    maybe_unlink_socket(&ctx.sock_path, ctx.systemd_managed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct MockTailscale {
        login: Option<String>,
    }

    impl TailscaleStatusProvider for MockTailscale {
        fn fetch_self_login(
            &self,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
            let login = self.login.clone();
            Box::pin(async move { login.ok_or_else(|| "tailscale unavailable".into()) })
        }
    }

    fn temp_paths(tag: &str) -> AgyHubPaths {
        let root = std::env::temp_dir().join(format!("agy-hub-test-{tag}-{}", now_ms()));
        let _ = fs::create_dir_all(&root);
        let runtime_dir = root.join("rt");
        let state_dir = root.join("st");
        let _ = fs::create_dir_all(&runtime_dir);
        let _ = fs::create_dir_all(&state_dir);
        AgyHubPaths {
            sock_path: runtime_dir.join("hub.sock"),
            lock_path: state_dir.join("hub.lock"),
            meta_path: state_dir.join("hub_meta.json"),
            inbox_path: state_dir.join("toast_inbox.jsonl"),
            worktrees_dir: state_dir.join("worktrees"),
            runtime_dir,
            state_dir,
        }
    }

    async fn raw_tcp_get(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        let code = resp
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, resp)
    }

    async fn raw_http_post(
        addr: SocketAddr,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, String) {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        let code = resp
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        let body_part = resp.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (code, body_part)
    }

    async fn spawn_tcp(ctx: AppContext) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_tcp_router(ctx);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        addr
    }

    #[tokio::test]
    async fn uds_200_and_tcp_auth_matrix() {
        let paths = temp_paths("auth");
        let (_lock, std_unix) = bind_standalone_uds(&paths).unwrap();
        let uds_listener = PeerCredUnixListener::from_std(std_unix).unwrap();
        let ctx_ok = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let uds_app = build_api_router(ctx_ok.clone());
        tokio::spawn(async move {
            let _ = axum::serve(uds_listener, uds_app).await;
        });
        let mut us = UnixStream::connect(&paths.sock_path).await.unwrap();
        us.write_all(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut uresp = String::new();
        us.read_to_string(&mut uresp).await.unwrap();
        assert!(uresp.starts_with("HTTP/1.1 200 OK"), "uds resp: {uresp}");

        let addr = spawn_tcp(ctx_ok).await;
        assert_eq!(raw_tcp_get(addr, "/v1/health", &[]).await.0, 403);
        assert_eq!(
            raw_tcp_get(
                addr,
                "/v1/health",
                &[
                    ("Tailscale-User-Login", "owner@example.com"),
                    ("Tailscale-Funnel-Request", "1"),
                ],
            )
            .await
            .0,
            403
        );
        assert_eq!(
            raw_tcp_get(
                addr,
                "/v1/health",
                &[
                    ("Tailscale-User-Login", "owner@example.com"),
                    ("Tailscale-User-Login", "owner@example.com"),
                ],
            )
            .await
            .0,
            403
        );
        assert_eq!(
            raw_tcp_get(
                addr,
                "/v1/health",
                &[("Tailscale-User-Login", "evil@example.com")],
            )
            .await
            .0,
            403
        );
        assert_eq!(
            raw_tcp_get(
                addr,
                "/v1/health",
                &[("Tailscale-User-Login", "owner@example.com")],
            )
            .await
            .0,
            200
        );

        let paths_503 = temp_paths("auth503");
        let ctx_503 = AppContext::new(
            &paths_503,
            Arc::new(MockTailscale { login: None }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr_503 = spawn_tcp(ctx_503).await;
        assert_eq!(
            raw_tcp_get(
                addr_503,
                "/v1/health",
                &[("Tailscale-User-Login", "owner@example.com")],
            )
            .await
            .0,
            503
        );
    }

    #[tokio::test]
    async fn sse_zero_gap_replay_epoch_mismatch_and_overflow() {
        let paths = temp_paths("sse");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let epoch = ctx.state.lock().await.hub_epoch;

        {
            let mut st = ctx.state.lock().await;
            for i in 1..=3 {
                st.emit(HubPayload::SessionRemoved {
                    session_id: format!("s-{i}"),
                });
            }
        }

        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /v1/events HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\nLast-Event-ID: {epoch}:1\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_millis(500), s.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(text.contains(&format!("id: {epoch}:2")));
        assert!(text.contains(&format!("id: {epoch}:3")));
        drop(s);

        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req2 = format!(
            "GET /v1/events?since={}:1 HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\n\r\n",
            epoch + 99
        );
        s2.write_all(req2.as_bytes()).await.unwrap();
        let n2 = tokio::time::timeout(Duration::from_millis(500), s2.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&buf[..n2]).contains("snapshot_required"));
        drop(s2);

        {
            let mut st = ctx.state.lock().await;
            for i in 0..(MAX_REPLAY_EVENTS + 44) {
                st.emit(HubPayload::SessionRemoved {
                    session_id: format!("ov-{i}"),
                });
            }
        }
        let mut s3 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req3 = format!(
            "GET /v1/events?since={epoch}:1 HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\n\r\n"
        );
        s3.write_all(req3.as_bytes()).await.unwrap();
        let n3 = tokio::time::timeout(Duration::from_millis(500), s3.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&buf[..n3]).contains("snapshot_required"));
    }

    #[tokio::test]
    async fn concurrent_dialog_reply_vs_toast_action_cas_and_archive_undo() {
        let paths = temp_paths("cas");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let dialog = ctx
            .seed_dialog(
                "s-1",
                "Approve tool?",
                "Run git reset?",
                vec!["approve".into(), "deny".into()],
            )
            .await;

        let hdrs = [("Tailscale-User-Login", "owner@example.com")];
        let d_path = format!("/v1/dialogs/{}/reply", dialog.request_id);
        let t_path = format!("/v1/toasts/{}/action", dialog.toast_id);
        let (r1, r2) = tokio::join!(
            raw_http_post(addr, &d_path, r#"{"choice":"approve"}"#, &hdrs),
            raw_http_post(addr, &t_path, r#"{"action_id":"opt_1"}"#, &hdrs),
        );
        let mut codes = [r1.0, r2.0];
        codes.sort();
        assert_eq!(codes, [200, 409]);

        let (_, body) =
            raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp","title":"S1"}"#, &hdrs).await;
        let created: SessionSummary = serde_json::from_str(&body).unwrap();
        let (acode, abody) =
            raw_http_post(addr, &format!("/v1/sessions/{}/archive", created.id), "{}", &hdrs).await;
        assert_eq!(acode, 200);
        assert!(serde_json::from_str::<SessionSummary>(&abody).unwrap().archived);

        let (_, boot_raw) = raw_tcp_get(addr, "/v1/bootstrap", &hdrs).await;
        let boot_json = boot_raw.split("\r\n\r\n").nth(1).unwrap();
        let boot: BootstrapResponse = serde_json::from_str(boot_json).unwrap();
        let undo_toast = boot
            .active_toasts
            .iter()
            .find(|t| t.id.starts_with("undo:"))
            .unwrap();
        let tok = undo_toast.actions[0].undo_token.as_deref().unwrap();
        let (ucode, _) = raw_http_post(
            addr,
            &format!("/v1/toasts/{}/action", undo_toast.id),
            &format!(r#"{{"action_id":"undo","undo_token":"{tok}"}}"#),
            &hdrs,
        )
        .await;
        assert_eq!(ucode, 200);
        assert!(
            !ctx.state.lock().await.sessions[&created.id]
                .detail
                .summary
                .archived
        );
    }

    #[tokio::test]
    async fn model_force_interrupt_cas_queued_promotion_and_auto_reap() {
        let paths = temp_paths("model");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(PathBuf::new());
        let addr = spawn_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let (_, b1) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let empty_s1: SessionSummary = serde_json::from_str(&b1).unwrap();
        let (_, b2) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let s2: SessionSummary = serde_json::from_str(&b2).unwrap();

        let (act_code, _) =
            raw_http_post(addr, &format!("/v1/sessions/{}/activate", s2.id), "{}", &hdrs).await;
        assert_eq!(act_code, 200);
        assert!(ctx.state.lock().await.sessions.contains_key(&empty_s1.id));

        let (arch_code, _) =
            raw_http_post(addr, &format!("/v1/sessions/{}/archive", empty_s1.id), "{}", &hdrs)
                .await;
        assert_eq!(arch_code, 200);
        assert!(
            ctx.state.lock().await.sessions[&empty_s1.id]
                .detail
                .summary
                .archived
        );

        let (p_code, p_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", s2.id),
            r#"{"text":"hi"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 202);
        let p_val: serde_json::Value = serde_json::from_str(&p_body).unwrap();
        let cur_seq = p_val["seq"].as_u64().unwrap();

        let (q_code, q_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", s2.id),
            r#"{"model_id":"gemini-helium","desired_effort":"high","toggle_lock":false}"#,
            &hdrs,
        )
        .await;
        assert_eq!(q_code, 200);
        assert!(
            serde_json::from_str::<SessionSummary>(&q_body)
                .unwrap()
                .queued_switch
                .is_some()
        );

        let (stale_code, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", s2.id),
            &format!(
                r#"{{"model_id":"gemini-helium","desired_effort":"low","toggle_lock":false,"force_interrupt_expected_seq":{}}}"#,
                cur_seq.saturating_sub(1)
            ),
            &hdrs,
        )
        .await;
        assert_eq!(stale_code, 409);

        tokio::time::sleep(Duration::from_millis(160)).await;
        {
            let st = ctx.state.lock().await;
            let after = &st.sessions[&s2.id].detail.summary;
            assert_eq!(after.phase, SessionPhase::Idle);
            assert_eq!(after.model_id, "gemini-helium");
            assert!(after.queued_switch.is_none());
        }

        let (p2_code, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", s2.id),
            r#"{"text":"second"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(p2_code, 202);
        let latest_seq = ctx.state.lock().await.seq;
        let (f_code, f_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", s2.id),
            &format!(
                r#"{{"model_id":"gemini-pro-orchestrator-neon","desired_effort":"medium","toggle_lock":false,"force_interrupt_expected_seq":{latest_seq}}}"#
            ),
            &hdrs,
        )
        .await;
        assert_eq!(f_code, 200);
        let f_sess: SessionSummary = serde_json::from_str(&f_body).unwrap();
        assert_eq!(f_sess.phase, SessionPhase::Aborted);
        assert_eq!(f_sess.model_id, "gemini-pro-orchestrator-neon");

        // Image-only prompt with empty text labels both title and user message.
        let (_, b3) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let s3: SessionSummary = serde_json::from_str(&b3).unwrap();
        let (img_code, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", s3.id),
            r#"{"text":"","attachments":[{"filename":"shot.png","mime_type":"image/png","base64_data":"iVBORw0KGgo="}]}"#,
            &hdrs,
        )
        .await;
        assert_eq!(img_code, 202);
        {
            let st = ctx.state.lock().await;
            let rec = &st.sessions[&s3.id];
            assert_eq!(rec.detail.summary.title, "[attached: shot.png]");
            assert_eq!(rec.detail.messages[0].text, "[attached: shot.png]");
        }
    }

    #[tokio::test]
    async fn idle_drain_blocked_by_undo_and_sse_then_preserves_systemd_socket() {
        let paths = temp_paths("idle");
        fs::write(&paths.sock_path, b"placeholder").unwrap();
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_millis(80),
            true,
        )
        .unwrap();

        let (toast_id, undo_token) = ctx.seed_undo_toast("s-1", 60_000).await;
        ctx.active_sse_clients.fetch_add(1, Ordering::SeqCst);

        let drained = Arc::new(AtomicBool::new(false));
        let drained_clone = drained.clone();
        let watch_ctx = ctx.clone();
        let rx = ctx.shutdown_tx.subscribe();
        let watcher = tokio::spawn(async move {
            watch_ctx.run_idle_watcher().await;
            if *rx.borrow() {
                drained_clone.store(true, Ordering::SeqCst);
            }
        });

        tokio::time::sleep(Duration::from_millis(140)).await;
        assert!(!drained.load(Ordering::SeqCst));

        {
            let mut st = ctx.state.lock().await;
            assert_eq!(
                st.toast_engine
                    .resolve_toast_action(&toast_id, "undo", Some(&undo_token), now_ms())
                    .0,
                CasOutcome::Applied
            );
            st.idle_notify.notify_waiters();
        }
        tokio::time::sleep(Duration::from_millis(140)).await;
        assert!(!drained.load(Ordering::SeqCst));

        ctx.active_sse_clients.fetch_sub(1, Ordering::SeqCst);
        ctx.state.lock().await.idle_notify.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .unwrap()
            .unwrap();
        assert!(drained.load(Ordering::SeqCst));

        maybe_unlink_socket(&ctx.sock_path, ctx.systemd_managed);
        assert!(ctx.sock_path.exists());
    }

    #[tokio::test]
    async fn live_acp_ndjson_turn_fs_nofollow_and_toast_permission_roundtrip() {
        let paths = temp_paths("acp");
        let ws = paths.state_dir.join("repo");
        fs::create_dir_all(&ws).unwrap();
        let real_file = ws.join("note.txt");
        fs::write(&real_file, b"SAFE_CONTENT").unwrap();
        let sym_file = ws.join("evil_link.txt");
        std::os::unix::fs::symlink(&real_file, &sym_file).unwrap();

        let script = paths.state_dir.join("mock_agy.py");
        let py_body = format!(
            "#!/usr/bin/env python3\nimport json, sys\nfor raw in sys.stdin:\n    m = json.loads(raw)\n    if m.get('id') == 1:\n        print(json.dumps({{'jsonrpc':'2.0','id':1,'result':{{'protocolVersion':1}}}}), flush=True)\n    elif m.get('id') == 2:\n        print(json.dumps({{'jsonrpc':'2.0','id':2,'result':{{'sessionId':'12345678-aaaa-bbbb-cccc-1234567890ab'}}}}), flush=True)\n    elif m.get('id') == 3:\n        print(json.dumps({{'jsonrpc':'2.0','id':10,'method':'fs/read_text_file','params':{{'path':'note.txt'}}}}), flush=True)\n        r_ok = json.loads(sys.stdin.readline())\n        print(json.dumps({{'jsonrpc':'2.0','id':11,'method':'fs/read_text_file','params':{{'path':{sym_q}}}}}), flush=True)\n        r_sym = json.loads(sys.stdin.readline())\n        assert 'error' in r_sym\n        print(json.dumps({{'jsonrpc':'2.0','id':12,'method':'session/request_permission','params':{{'toolCall':{{'title':'Run cargo test'}},'options':[{{'optionId':'allow_once','name':'Allow'}},{{'optionId':'reject_once','name':'Deny'}}]}}}}), flush=True)\n        r_perm = json.loads(sys.stdin.readline())\n        oid = r_perm['result']['outcome']['optionId']\n        txt = f\"Read={{r_ok['result']['content']}} Perm={{oid}}\"\n        print(json.dumps({{'jsonrpc':'2.0','method':'session/update','params':{{'update':{{'sessionUpdate':'agent_message_chunk','content':{{'type':'text','text':txt}}}}}}}}), flush=True)\n        print(json.dumps({{'jsonrpc':'2.0','id':3,'result':{{'stopReason':'end_turn'}}}}), flush=True)\n        break\n",
            sym_q = serde_json::to_string(&sym_file.display().to_string()).unwrap(),
        );
        fs::write(&script, py_body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let (_, s_body) = raw_http_post(
            addr,
            "/v1/sessions",
            &format!(r#"{{"cwd":"{}"}}"#, ws.display()),
            &hdrs,
        )
        .await;
        let created: SessionSummary = serde_json::from_str(&s_body).unwrap();

        let (p_code, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", created.id),
            r#"{"text":"audit files"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 202);

        let mut perm_toast_id = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let st = ctx.state.lock().await;
            if let Some(t) = st
                .toast_engine
                .active_stack(now_ms())
                .into_iter()
                .find(|t| t.severity == ToastSeverity::ActionRequired)
            {
                perm_toast_id = Some(t.id);
                break;
            }
        }
        let tid = perm_toast_id.expect("expected live ACP permission toast");

        let (acode, _) = raw_http_post(
            addr,
            &format!("/v1/toasts/{tid}/action"),
            r#"{"action_id":"opt_0"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(acode, 200);

        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let st = ctx.state.lock().await;
            if st.sessions[&created.id].detail.summary.phase == SessionPhase::Idle {
                break;
            }
        }
        let (_, d_raw) = raw_tcp_get(addr, &format!("/v1/sessions/{}", created.id), &hdrs).await;
        let detail: SessionDetail =
            serde_json::from_str(d_raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(detail.summary.phase, SessionPhase::Idle);
        assert!(
            detail
                .messages
                .iter()
                .any(|m| m.role == MessageRole::Assistant
                    && m.text.contains("Read=SAFE_CONTENT Perm=allow_once")),
            "messages: {:?}",
            detail.messages
        );
    }

    #[tokio::test]
    async fn lock_toggle_200_and_non_utf8_duplicate_tailscale_header_403() {
        let paths = temp_paths("lock_and_hdr");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut raw_req = b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nTailscale-User-Login: owner@example.com\r\nTailscale-User-Login: ".to_vec();
        raw_req.extend_from_slice(&[0xff, 0xfe]);
        raw_req.extend_from_slice(b"\r\n\r\n");
        s.write_all(&raw_req).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 403"));

        let (_, b1) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let sess: SessionSummary = serde_json::from_str(&b1).unwrap();
        let (l_code, l_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", sess.id),
            r#"{"toggle_lock":true}"#,
            &hdrs,
        )
        .await;
        assert_eq!(l_code, 200, "lock toggle body: {l_body}");
        let locked_sess: SessionSummary = serde_json::from_str(&l_body).unwrap();
        assert_eq!(locked_sess.model_locked_by.as_deref(), Some("user"));

        let (b_code, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", sess.id),
            r#"{"model_id":"gemini-pro-orchestrator-neon","toggle_lock":false}"#,
            &hdrs,
        )
        .await;
        assert_eq!(b_code, 409);

        let _dlg = ctx
            .seed_dialog(&sess.id, "Perm", "Run?", vec!["Allow".into(), "Deny".into()])
            .await;
        assert_eq!(ctx.state.lock().await.pending_dialogs_count(), 1);
        let (c_code, _) =
            raw_http_post(addr, &format!("/v1/sessions/{}/cancel", sess.id), "{}", &hdrs).await;
        assert_eq!(c_code, 200);
        assert_eq!(ctx.state.lock().await.pending_dialogs_count(), 0);
    }

    async fn tcp_req_json(
        addr: SocketAddr,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body_str = body.map(|v| v.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
            body_str.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        let code = resp
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        let json_part = resp.split("\r\n\r\n").nth(1).unwrap_or("");
        (code, serde_json::from_str(json_part).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn persistent_acp_mid_turn_prompt_queue_autodrain_and_elicitation_cas() {
        let paths = temp_paths("w3-persist");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let mock_py = paths.state_dir.join("mock_agy.py");
        fs::write(
            &mock_py,
            r#"#!/usr/bin/env python3
import json, os, sys
turn = 0
pid = os.getpid()
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-persist-1"}})
    elif m == "session/prompt":
        turn += 1
        if turn == 1:
            send({"jsonrpc": "2.0", "id": "elic-1", "method": "elicitation/create", "params": {"message": "Need name", "mode": "form", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}}})
            ans = json.loads(sys.stdin.readline())
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "acp-persist-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"t1-pid={pid}-ans={ans.get('result',{}).get('action','')}"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "acp-persist-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"t2-pid={pid}"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#,
        )
        .unwrap();
        fs::set_permissions(&mock_py, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(mock_py);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_api_router(ctx.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (st_c, body_c) = tcp_req_json(
            addr,
            "POST",
            "/v1/sessions",
            Some(serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() })),
        )
        .await;
        assert_eq!(st_c, 201);
        let sid = body_c["id"].as_str().unwrap().to_string();

        let (st_p1, _) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/prompt"),
            Some(serde_json::json!({ "text": "first turn" })),
        )
        .await;
        assert_eq!(st_p1, 202);

        let mut req_id = None;
        for _ in 0..60 {
            let elics = ctx.state.lock().await.toast_engine.pending_elicitations();
            if let Some(e) = elics.first() {
                req_id = Some(e.request_id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let req_id = req_id.expect("elicitation/create should arrive");

        let (st_p2, body_p2) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/prompt"),
            Some(serde_json::json!({ "text": "second turn", "delivery": "immediate_or_queue" })),
        )
        .await;
        assert_eq!(st_p2, 202);
        assert_eq!(body_p2["queued"], true);

        let (st_bad, _) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(serde_json::json!({ "action": "accept", "values": {} })),
        )
        .await;
        assert_eq!(st_bad, 400);

        let (st_ok, _) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(serde_json::json!({ "action": "accept", "values": { "name": "alice" } })),
        )
        .await;
        assert_eq!(st_ok, 200);
        let (st_dup, _) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(serde_json::json!({ "action": "decline", "values": {} })),
        )
        .await;
        assert_eq!(st_dup, 409);

        let mut t1 = String::new();
        let mut t2 = String::new();
        for _ in 0..80 {
            let st = ctx.state.lock().await;
            let msgs = &st.sessions.get(&sid).unwrap().detail.messages;
            for m in msgs {
                if m.text.contains("t1-pid=") {
                    t1 = m.text.clone();
                }
                if m.text.contains("t2-pid=") {
                    t2 = m.text.clone();
                }
            }
            if !t1.is_empty() && !t2.is_empty() {
                break;
            }
            drop(st);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(t1.contains("ans=accept"), "got t1={t1}");
        let pid1 = t1.split("t1-pid=").nth(1).unwrap().split('-').next().unwrap();
        let pid2 = t2.split("t2-pid=").nth(1).unwrap();
        assert_eq!(pid1, pid2, "Turn 2 must run on same persistent PID");
        ctx.acp_manager().close_all().await;
        srv.abort();
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn single_writer_config_btw_promote_rename_delete_and_workspaces() {
        let paths = temp_paths("w3-cfg");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_api_router(ctx);
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (st_cfg, _) = tcp_req_json(addr, "GET", "/v1/config", None).await;
        assert_eq!(st_cfg, 200);

        let (st_c, body_c) = tcp_req_json(
            addr,
            "POST",
            "/v1/sessions",
            Some(serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "old" })),
        )
        .await;
        assert_eq!(st_c, 201);
        let sid = body_c["id"].as_str().unwrap().to_string();

        let (st_r, body_r) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/rename"),
            Some(serde_json::json!({ "title": "renamed" })),
        )
        .await;
        assert_eq!(st_r, 200);
        assert_eq!(body_r["title"], "renamed");

        let (st_btw, body_btw) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/btw"),
            Some(serde_json::json!({ "action": "promote_tab", "tab_id": "btw-1" })),
        )
        .await;
        assert_eq!(st_btw, 200);
        let child_id = body_btw["promoted_session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(body_btw["promoted_session"]["parent_id"], sid);
        assert_eq!(body_btw["promoted_session"]["touched"], true);

        let (st_ws, body_ws) = tcp_req_json(
            addr,
            "POST",
            "/v1/workspaces",
            Some(serde_json::json!({ "action": "save", "name": "main" })),
        )
        .await;
        assert_eq!(st_ws, 200);
        assert!(body_ws["saved_sessions"].as_u64().unwrap() >= 2);

        let (st_d, _) = tcp_req_json(addr, "DELETE", &format!("/v1/sessions/{child_id}"), None).await;
        assert_eq!(st_d, 200);
        srv.abort();
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn df14_update_config_rejects_non_loopback_url_with_400() {
        let dir = std::env::temp_dir().join(format!("agy-hub-df14-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = agy_core::config::resolve_hub_paths_from_env(
            Some(&dir.join("run")),
            Some(&dir.join("state")),
            Some(&dir.join("data")),
            &dir,
        );
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_api_router(ctx);
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = PiAgyConfig::default();
        cfg.gemini_web.server_url = "http://100.64.0.9:8787".into();
        let (st, _) = tcp_req_json(
            addr,
            "POST",
            "/v1/config",
            Some(serde_json::to_value(&cfg).unwrap()),
        )
        .await;
        assert_eq!(st, 400);
        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn df10_failed_or_aborted_session_halts_queued_prompt_drain() {
        let dir = std::env::temp_dir().join(format!("agy-hub-df10-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = agy_core::config::resolve_hub_paths_from_env(
            Some(&dir.join("run")),
            Some(&dir.join("state")),
            Some(&dir.join("data")),
            &dir,
        );
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_api_router(ctx.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let (st_c, body_c) = tcp_req_json(
            addr,
            "POST",
            "/v1/sessions",
            Some(serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() })),
        )
        .await;
        assert_eq!(st_c, 201);
        let sid = body_c["id"].as_str().unwrap().to_string();
        {
            let mut st = ctx.state.lock().await;
            let s = st.sessions.get_mut(&sid).unwrap();
            s.queued_prompts.push_back(AcpPromptJob {
                message_id: "m-queued".into(),
                text: "should stay queued".into(),
                attachments: Vec::new(),
                is_compact: false,
            });
            s.detail.summary.phase = SessionPhase::Failed;
        }
        ctx.dispatch_next_queued(sid.clone()).await;
        {
            let st = ctx.state.lock().await;
            assert_eq!(st.sessions.get(&sid).unwrap().queued_prompts.len(), 1);
        }
        {
            let mut st = ctx.state.lock().await;
            st.sessions.get_mut(&sid).unwrap().detail.summary.phase = SessionPhase::Aborted;
        }
        ctx.dispatch_next_queued(sid.clone()).await;
        {
            let st = ctx.state.lock().await;
            assert_eq!(st.sessions.get(&sid).unwrap().queued_prompts.len(), 1);
        }
        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn activate_clears_archived_and_unread_done_and_btw_abort_and_agy_commands() {
        let dir = std::env::temp_dir().join(format!("agy-hub-b1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = agy_core::config::resolve_hub_paths_from_env(
            Some(&dir.join("run")),
            Some(&dir.join("state")),
            Some(&dir.join("data")),
            &dir,
        );
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale {
                login: Some("owner@example.com".into()),
            }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_api_router(ctx.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (st_c, body_c) = tcp_req_json(
            addr,
            "POST",
            "/v1/sessions",
            Some(serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() })),
        )
        .await;
        assert_eq!(st_c, 201);
        let sid = body_c["id"].as_str().unwrap().to_string();

        let tab_id = "btw-1".to_string();
        {
            let mut st = ctx.state.lock().await;
            st.config.session_mux.archived_sessions.push(sid.clone());
            let rec = st.sessions.get_mut(&sid).unwrap();
            rec.detail.summary.unread_done = true;
            rec.detail.summary.archived = true;
            rec.detail.btw_tabs.push(BtwTab {
                id: tab_id.clone(),
                index: 1,
                model_name: "Test".into(),
                messages: Vec::new(),
                working: true,
                queued_prompts: vec!["queued-1".into()],
            });
        }

        let (st_a, body_a) =
            tcp_req_json(addr, "POST", &format!("/v1/sessions/{sid}/activate"), None).await;
        assert_eq!(st_a, 200);
        assert_eq!(body_a["unread_done"], false);
        assert_eq!(body_a["archived"], false);
        {
            let st = ctx.state.lock().await;
            assert!(!st.config.session_mux.archived_sessions.contains(&sid));
        }

        let (st_b, _) = tcp_req_json(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/btw"),
            Some(serde_json::json!({ "action": "abort_tab", "tab_id": tab_id })),
        )
        .await;
        assert_eq!(st_b, 200);
        {
            let st = ctx.state.lock().await;
            let tab = st.sessions[&sid]
                .detail
                .btw_tabs
                .iter()
                .find(|t| t.id == tab_id)
                .unwrap();
            assert!(!tab.working);
            assert!(tab.queued_prompts.is_empty());
        }

        for req in [
            AgyCommandRequest::GwReload,
            AgyCommandRequest::GwSave,
            AgyCommandRequest::MemoryStatus,
            AgyCommandRequest::MemorySync,
        ] {
            let (st_cmd, body_cmd) = tcp_req_json(
                addr,
                "POST",
                "/v1/agy/command",
                Some(serde_json::to_value(req).unwrap()),
            )
            .await;
            assert_eq!(st_cmd, 200);
            assert!(body_cmd["message"].as_str().is_some_and(|m| !m.is_empty()));
        }

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persistence_reloads_sessions_catalog_pins_resets_transient_and_recovers_corrupt() {
        let paths = temp_paths("b1b-persist");
        ensure_dir_0700(&paths.state_dir).unwrap();
        fs::write(paths.state_dir.join("sessions.json"), "{not-valid-json").unwrap();
        fs::write(paths.state_dir.join("catalog.json"), "{broken").unwrap();
        fs::write(paths.state_dir.join("pinned_models.json"), "not-an-array").unwrap();

        let st_recovered = HubState::new(&paths).unwrap();
        assert!(st_recovered.sessions.is_empty());
        assert!(st_recovered.pinned_model_ids.is_empty());
        assert!(!st_recovered.models.is_empty());
        drop(st_recovered);

        let ctx1 = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr1 = spawn_tcp(ctx1.clone()).await;

        let cwd = paths.state_dir.display().to_string();
        let (st_c, created) = raw_http_post(
            addr1,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd, "title": "Persisted Chat" }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_c, 201);
        let s1: SessionSummary = serde_json::from_str(&created).unwrap();

        let (st_m, _) = raw_http_post(
            addr1,
            &format!("/v1/sessions/{}/model", s1.id),
            &serde_json::json!({ "toggle_lock": false, "toggle_pin_model_id": "claude-opus-4.6" }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_m, 200);

        {
            let mut st = ctx1.state.lock().await;
            let custom_model = ModelEntry {
                id: "acp-persisted-model".into(),
                name: "ACP Persisted".into(),
                provider: ProviderKind::AntigravityAcp,
                ..Default::default()
            };
            st.catalog_slices.antigravity.push(custom_model);
            st.persist_catalog();
            if let Some(rec) = st.sessions.get_mut(&s1.id) {
                rec.detail.summary.phase = SessionPhase::Working;
                rec.detail.summary.queued_switch = Some(agy_core::types::QueuedModelSwitch {
                    model_id: "claude-opus-4.6".into(),
                    desired_effort: EffortLevel::High,
                    effective_effort: EffortLevel::High,
                    expected_seq: 1,
                });
                rec.detail.messages.push(ChatMessage {
                    id: "msg-kept".into(),
                    role: MessageRole::User,
                    text: "survive restart".into(),
                    thought: None,
                    created_at_ms: 1,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                });
                rec.detail.summary.message_count = 1;
                rec.detail.summary.touched = true;
            }
            st.persist_sessions();
        }
        #[cfg(unix)]
        {
            for name in ["sessions.json", "catalog.json", "pinned_models.json"] {
                let mode = fs::metadata(paths.state_dir.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600, "{name} must have mode 0600");
            }
        }

        let ctx2 = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr2 = spawn_tcp(ctx2.clone()).await;
        {
            let st = ctx2.state.lock().await;
            assert_eq!(st.pinned_model_ids, vec!["claude-opus-4.6".to_string()]);
            assert!(st.models.iter().any(|m| m.id == "acp-persisted-model"));
            let rec = st.sessions.get(&s1.id).expect("session reloaded");
            assert_eq!(rec.detail.summary.phase, SessionPhase::Idle);
            assert!(rec.detail.summary.queued_switch.is_none());
            assert_eq!(rec.detail.messages.len(), 1);
            assert_eq!(rec.detail.messages[0].text, "survive restart");
        }

        let (st_c2, created2) = raw_http_post(
            addr2,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd, "title": "Next Chat" }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_c2, 201);
        let s2: SessionSummary = serde_json::from_str(&created2).unwrap();
        assert_ne!(s2.id, s1.id);
        assert!(s2.slot_number > s1.slot_number);

        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn acp_send_prompt_error_transitions_to_failed_and_aborts_pending_inputs() {
        let paths = temp_paths("b1b-acp-err");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();
        let (_, created) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let s: SessionSummary = serde_json::from_str(&created).unwrap();

        let dialog = ctx
            .seed_dialog(&s.id, "Confirm", "Proceed?", vec!["Allow".into(), "Deny".into()])
            .await;
        let elic_id = "elic-b1b".to_string();
        let (etx, _erx) = oneshot::channel();
        {
            let mut st = ctx.state.lock().await;
            st.elicitation_waiters.insert(elic_id.clone(), etx);
            st.toast_engine.register_elicitation(
                agy_core::types::ElicitationRequest {
                    request_id: elic_id.clone(),
                    session_id: s.id.clone(),
                    toast_id: "tst-elic-b1b".into(),
                    is_url: false,
                    title: "Need input".into(),
                    message: "Fill in field".into(),
                    url: None,
                    fields: Vec::new(),
                    created_at_ms: now_ms(),
                },
                now_ms(),
            );
            let rec = st.sessions.get_mut(&s.id).unwrap();
            rec.detail.summary.phase = SessionPhase::Working;
            rec.active_prompt_msg_id = Some("asst-err-1".into());
            rec.detail.messages.push(ChatMessage {
                id: "asst-err-1".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: now_ms(),
                tool_calls: Vec::new(),
                is_recovered: false,
            });
        }

        handle_acp_send_prompt_error(
            ctx.state.clone(),
            s.id.clone(),
            "asst-stale".into(),
            "stale error".into(),
        )
        .await;

        {
            let st = ctx.state.lock().await;
            let rec = st.sessions.get(&s.id).unwrap();
            assert_eq!(rec.detail.summary.phase, SessionPhase::Working);
            assert_eq!(rec.active_prompt_msg_id.as_deref(), Some("asst-err-1"));
            assert!(st.elicitation_waiters.contains_key(&elic_id));
            assert_eq!(st.pending_dialogs_count(), 1);
            assert_eq!(st.toast_engine.pending_elicitations_count(), 1);
        }

        handle_acp_send_prompt_error(
            ctx.state.clone(),
            s.id.clone(),
            "asst-err-1".into(),
            "binary exited 127".into(),
        )
        .await;

        let st = ctx.state.lock().await;
        let rec = st.sessions.get(&s.id).unwrap();
        assert_eq!(rec.detail.summary.phase, SessionPhase::Failed);
        assert!(rec.active_turn.is_none());
        assert!(rec.active_prompt_msg_id.is_none());
        let msg = rec
            .detail
            .messages
            .iter()
            .find(|m| m.id == "asst-err-1")
            .unwrap();
        assert_eq!(msg.text, "ACP worker error: binary exited 127");
        assert!(!st.dialog_waiters.contains_key(&dialog.request_id));
        assert!(!st.elicitation_waiters.contains_key(&elic_id));
        assert_eq!(st.pending_dialogs_count(), 0);
        assert_eq!(st.toast_engine.pending_elicitations_count(), 0);
        assert!(
            st.toast_engine
                .inbox()
                .iter()
                .any(|t| t.severity == ToastSeverity::Error && t.body.contains("binary exited 127"))
        );

        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn warn_missing_acp_bin_emits_diagnostic_and_warning_toast_only_when_enabled() {
        let paths = temp_paths("b1b-warn-bin");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        assert!(!ctx.warn_missing_acp_bin);
        ctx.warn_missing_acp_bin = true;
        ctx.acp_bin_override = Some(PathBuf::new());

        let addr = spawn_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();
        let (_, created) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let s: SessionSummary = serde_json::from_str(&created).unwrap();

        let (st_p, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", s.id),
            &serde_json::json!({ "text": "hello" }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_p, 202);

        let st = ctx.state.lock().await;
        let rec = st.sessions.get(&s.id).unwrap();
        assert!(rec.detail.messages.iter().any(|m| {
            m.role == MessageRole::Assistant
                && m.text == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy."
        }));
        assert!(
            st.toast_engine
                .inbox()
                .iter()
                .any(|t| t.severity == ToastSeverity::Warning
                    && t.body == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy.")
        );

        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn create_session_fork_validates_parent_and_clones_state_with_fresh_btw() {
        let paths = temp_paths("b1b-fork");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();

        let (st_missing, _) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd, "parent_id": "sess-does-not-exist" }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_missing, 404);

        let (_, created) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd, "title": "Origin", "model_id": "gemini-helium" })
                .to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let parent: SessionSummary = serde_json::from_str(&created).unwrap();
        {
            let mut st = ctx.state.lock().await;
            let rec = st.sessions.get_mut(&parent.id).unwrap();
            rec.detail.summary.desired_effort = EffortLevel::High;
            rec.detail.summary.effective_effort = EffortLevel::High;
            rec.detail.summary.mode = PermissionMode::Auto;
            rec.detail.summary.message_count = 1;
            rec.detail.summary.touched = true;
            rec.detail.messages.push(ChatMessage {
                id: "m1".into(),
                role: MessageRole::User,
                text: "seed prompt".into(),
                thought: None,
                created_at_ms: 10,
                tool_calls: Vec::new(),
                is_recovered: false,
            });
            rec.detail.btw_tabs.push(BtwTab {
                id: "btw-2".into(),
                index: 2,
                model_name: "Claude Opus 4.6".into(),
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            });
        }

        let (st_fork, fork_body) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": cwd, "parent_id": parent.id }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_fork, 201);
        let fork: SessionSummary = serde_json::from_str(&fork_body).unwrap();
        assert_eq!(fork.title, "Origin (fork)");
        assert_eq!(fork.model_id, "gemini-helium");
        assert_eq!(fork.desired_effort, EffortLevel::High);
        assert_eq!(fork.effective_effort, EffortLevel::High);
        assert_eq!(fork.mode, PermissionMode::Auto);
        assert_eq!(fork.message_count, 1);
        assert!(fork.touched);

        let st = ctx.state.lock().await;
        let frec = st.sessions.get(&fork.id).unwrap();
        assert_eq!(frec.detail.messages.len(), 1);
        assert_eq!(frec.detail.messages[0].text, "seed prompt");
        assert_eq!(frec.detail.btw_tabs.len(), 1);
        assert_eq!(frec.detail.btw_tabs[0].id, "btw-1");
        assert!(frec.detail.btw_tabs[0].messages.is_empty());

        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn archive_delete_rename_enforce_ranked_fallback_config_persistence_and_blank_guard() {
        let paths = temp_paths("b1b-fallback");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_tcp(ctx.clone()).await;
        let dir_a = paths.state_dir.join("repo-a");
        let dir_b = paths.state_dir.join("repo-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let make = |cwd: &Path, title: &str| {
            serde_json::json!({ "cwd": cwd.display().to_string(), "title": title }).to_string()
        };
        let (_, b1) = raw_http_post(
            addr,
            "/v1/sessions",
            &make(&dir_a, "Active"),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let s_active: SessionSummary = serde_json::from_str(&b1).unwrap();
        let (_, b2) = raw_http_post(
            addr,
            "/v1/sessions",
            &make(&dir_b, "EmptyOther"),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let s_empty: SessionSummary = serde_json::from_str(&b2).unwrap();
        let (_, b3) = raw_http_post(
            addr,
            "/v1/sessions",
            &make(&dir_a, "TouchedSameCwd"),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        let s_best: SessionSummary = serde_json::from_str(&b3).unwrap();

        {
            let mut st = ctx.state.lock().await;
            st.sessions.get_mut(&s_best.id).unwrap().detail.summary.touched = true;
            st.sessions.get_mut(&s_best.id).unwrap().detail.summary.message_count = 2;
            st.sessions.get_mut(&s_empty.id).unwrap().detail.summary.updated_at_ms = u64::MAX - 1;
            st.active_session_id = Some(s_active.id.clone());
        }

        let (st_bad_rename, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/rename", s_active.id),
            &serde_json::json!({ "title": "   \t  " }).to_string(),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_bad_rename, 400);

        let (st_arch, _) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/archive", s_active.id),
            "{}",
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_arch, 200);
        {
            let st = ctx.state.lock().await;
            assert_eq!(st.active_session_id.as_deref(), Some(s_best.id.as_str()));
            assert!(
                st.config
                    .session_mux
                    .archived_sessions
                    .contains(&s_active.id)
            );
            let reloaded_cfg = load_pi_agy_config_from_path(&st.cfg_path);
            assert!(
                reloaded_cfg
                    .session_mux
                    .archived_sessions
                    .contains(&s_active.id)
            );
        }

        let (st_del, _) = raw_http_delete(
            addr,
            &format!("/v1/sessions/{}", s_best.id),
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await;
        assert_eq!(st_del, 200);
        {
            let st = ctx.state.lock().await;
            assert_eq!(st.active_session_id.as_deref(), Some(s_empty.id.as_str()));
        }

        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    async fn raw_http_delete(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!("DELETE {path} HTTP/1.1\r\nHost: localhost\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let raw = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let code = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (code, body.to_string())
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[tokio::test]
    async fn corrupt_reload_preserves_last_good_slices_and_redacts_secrets() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let paths = temp_paths("rf1");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let models_path = agent.join("models.json");
        fs::write(
            &models_path,
            r#"{"providers":{"opencode-free":{"apiKey":"sk-super-secret-rf1","models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true}]}}}"#,
        )
        .unwrap();
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        {
            let mut st = ctx.state.lock().await;
            st.agent_dir = agent.clone();
            assert!(st.reload_disk_slices());
            assert!(st.models.iter().any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free"));
            fs::write(&models_path, r#"{"providers": "sk-super-secret-rf1-broken""#).unwrap();
            let _ = st.reload_disk_slices();
            assert!(st.models.iter().any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free"));
            assert!(!format!("{:?}", st.models).contains("sk-super-secret-rf1"));
            assert!(!format!("{:?}", st.toast_engine).contains("sk-super-secret-rf1"));
        }
        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn catalog_slices_isolate_refreshes_and_do_not_resurrect_deleted_external_providers() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let paths = temp_paths("rf2");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let models_path = agent.join("models.json");
        fs::write(
            &models_path,
            r#"{"providers":{"opencode-free":{"models":[{"id":"ds-1","name":"DS1"}]}}}"#,
        )
        .unwrap();
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        {
            let mut st = ctx.state.lock().await;
            st.agent_dir = agent.clone();
            assert!(st.reload_disk_slices());
            st.catalog_slices.antigravity.push(ModelEntry {
                id: "acp-fresh".into(),
                name: "ACP Fresh".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::High],
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: agy_core::types::ProviderSourceKind::Extension,
                default_effort: None,
            });
            st.models = st.catalog_slices.merge_sorted(&st.config.model_effort);
            st.persist_catalog();
            assert!(st.models.iter().any(|m| m.canonical_key() == "opencode-free/ds-1"));
            assert!(st.models.iter().any(|m| m.id == "acp-fresh"));

            fs::remove_file(&models_path).unwrap();
            assert!(st.reload_disk_slices());
            assert!(!st.models.iter().any(|m| m.provider_slug() == "opencode-free"));
            assert!(st.models.iter().any(|m| m.id == "acp-fresh"));
        }
        let persisted = fs::read_to_string(paths.state_dir.join("catalog.json")).unwrap();
        assert!(!persisted.contains("opencode-free"));
        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn external_provider_selection_persists_slug_skips_acp_config_and_blocks_prompt_cleanly() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let paths = temp_paths("rf3");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("models.json"),
            r#"{"providers":{"opencode-free":{"models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true},{"id":"gemini-helium","name":"Helium External","reasoning":true}]}}}"#,
        )
        .unwrap();
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        {
            let mut st = ctx.state.lock().await;
            st.agent_dir = agent;
            let _ = st.reload_disk_slices();
        }
        let addr = spawn_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];
        let (_, created) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Ext" }).to_string(),
            &hdrs,
        )
        .await;
        let sess: SessionSummary = serde_json::from_str(&created).unwrap();
        let (m_code, m_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", sess.id),
            r#"{"model_id":"opencode-free/deepseek-v4.1-flash-1214-free","desired_effort":"high","toggle_lock":false}"#,
            &hdrs,
        )
        .await;
        assert_eq!(m_code, 200, "model body: {m_body}");
        let updated: SessionSummary = serde_json::from_str(&m_body).unwrap();
        assert_eq!(updated.provider, ProviderKind::External);
        assert_eq!(updated.provider_slug.as_deref(), Some("opencode-free"));

        let (p_code, p_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", sess.id),
            r#"{"text":"hello external"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 400, "prompt body: {p_body}");
        assert!(p_body.contains("external_provider_unsupported"));

        // Colliding bare ID ("gemini-helium" shared with antigravity)
        let (c_code, c_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", sess.id),
            r#"{"model_id":"opencode-free/gemini-helium","desired_effort":"high","toggle_lock":false}"#,
            &hdrs,
        )
        .await;
        assert_eq!(c_code, 200, "collide model body: {c_body}");
        let (e_code, e_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/model", sess.id),
            r#"{"desired_effort":"low","toggle_lock":false}"#,
            &hdrs,
        )
        .await;
        assert_eq!(e_code, 200, "effort-only body: {e_body}");
        let eff_updated: SessionSummary = serde_json::from_str(&e_body).unwrap();
        assert_eq!(eff_updated.provider, ProviderKind::External);
        assert_eq!(eff_updated.provider_slug.as_deref(), Some("opencode-free"));

        let (cp_code, cp_body) = raw_http_post(
            addr,
            &format!("/v1/sessions/{}/prompt", sess.id),
            r#"{"text":"hello colliding external"}"#,
            &hdrs,
        )
        .await;
        assert_eq!(cp_code, 400, "collide prompt body: {cp_body}");
        assert!(cp_body.contains("external_provider_unsupported"));
        let _ = fs::remove_dir_all(&paths.state_dir);
    }

    #[tokio::test]
    async fn dispatch_next_queued_emits_assistant_placeholder_message() {
        let paths = temp_paths("queued-placeholder");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale { login: Some("owner@example.com".into()) }),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(paths.state_dir.join("nonexistent-agy"));
        let addr = spawn_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];
        let (code, created) = raw_http_post(
            addr,
            "/v1/sessions",
            &serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Q" }).to_string(),
            &hdrs,
        )
        .await;
        assert_eq!(code, 201, "create body: {created}");
        let sess: SessionSummary = serde_json::from_str(&created).unwrap();
        {
            let mut st = ctx.state.lock().await;
            let rec = st.sessions.get_mut(&sess.id).unwrap();
            rec.detail.summary.phase = SessionPhase::Idle;
            rec.queued_prompts.push_back(AcpPromptJob {
                message_id: "asst-q1".into(),
                text: "run queued".into(),
                attachments: Vec::new(),
                is_compact: false,
            });
        }
        ctx.dispatch_next_queued(sess.id.clone()).await;
        let st = ctx.state.lock().await;
        let rec = &st.sessions[&sess.id];
        assert_eq!(rec.detail.messages.len(), 2);
        assert_eq!(rec.detail.messages[0].role, MessageRole::User);
        assert_eq!(rec.detail.messages[1].role, MessageRole::Assistant);
        assert_eq!(rec.detail.messages[1].id, "asst-q1");
        let appended_asst = st.replay.iter().any(|env| {
            matches!(
                &env.payload,
                HubPayload::MessageAppended { session_id, message }
                    if session_id == &sess.id && message.id == "asst-q1" && message.role == MessageRole::Assistant
            )
        });
        assert!(appended_asst, "expected assistant placeholder MessageAppended in replay");
        drop(st);
        let _ = ctx.shutdown_tx.send(true);
        let _ = fs::remove_dir_all(&paths.state_dir);
    }
}
