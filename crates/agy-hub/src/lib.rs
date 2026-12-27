pub mod domain;
pub mod providers;
pub mod routers;
pub mod store;

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use agy_core::config::{AgyHubPaths, resolve_hub_paths, resolve_hub_paths_from_env};
use agy_core::margin::{BG_TASK_STALE_MS, find_brain_dir};
use agy_core::model_catalog::{is_non_reasoning_orchestrator_id, sanitize_antigravity_models};
use agy_core::quota::parse_agy_usage_json;
use agy_core::server_config::{
    PiAgyConfig, load_antigravity_catalog_strict, load_models_json_strict,
    load_pi_agy_config_from_path, load_pi_agy_config_strict, load_saved_model_efforts_strict,
    resolve_pi_agent_dir, resolve_pi_agy_config_path,
};
use agy_protocol::session::{
    AttachmentPayload, BgTaskInfo, ChatMessage, ElicitationReplyAction, ElicitationReplyRequest,
    MarginSummary, MessageRole, ModelEntry, ProviderKind, ProviderSourceKind, QueuedModelSwitch,
    SessionId, SessionPhase, ToastRecord, ToastSeverity,
};
use agy_protocol::wire::{ExternalRunAnchor, HubPayload};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

pub use domain::auth::{
    CachedTailscaleAuth, PeerCredUnixListener, PeerScope, PeerTokenClaims, PeerTokenSigner,
    SystemTailscaleProvider, TailscalePeerInfo, TailscaleStatusProvider,
    TailscaleWhoisTcpListener,
};
use domain::triage::TriageDag;
use providers::acp::{
    MAX_CHILD_PIPE_BYTES, apply_clean_worker_env, configure_child_safety, kill_process_group,
    read_pipe_draining, reap_orphaned_worker_pids, resolve_agy_agent_command,
};
use providers::acp_worker::{
    AcpPromptJob, AcpSessionInit, AcpWorkerEvent, AcpWorkerManager, AutoCompactGate, PeerAuthTag,
};
use providers::gemini_web::{
    AnchorRecoveryOutcome, GeminiWebEngine, GwChatBinding, GwEvent, fallback_tasks_models,
    load_chat_bindings, reconcile_external_run_anchor, save_chat_bindings_0600,
};
pub use routers::agent_peers::build_agent_peers_router;
pub use routers::operator_unix::build_operator_unix_router;
pub use routers::remote_tcp::build_remote_tcp_router;
use store::disk_cache::DiskCache;
use store::meta_store::{CatalogSlices, MetaState, MetaStore, PersistedMetaFile};
use store::transcript_store::TranscriptStore;
use store::{atomic_write_0600, ensure_dir_0700};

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

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HubMeta {
    hub_epoch: u64,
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
                    if m.provider_source == ProviderSourceKind::BuiltIn {
                        m.provider_source = ProviderSourceKind::Extension;
                    }
                    m
                })
                .collect();
            sanitize_antigravity_models(filtered)
        })
        .unwrap_or_default()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemdUnixKind {
    OperatorHub,
    AgentPeers,
}

pub fn classify_systemd_unix_listener(listener: &StdUnixListener) -> io::Result<SystemdUnixKind> {
    let addr = listener.local_addr()?;
    let Some(path) = addr.as_pathname() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "inherited Unix socket has no pathname",
        ));
    };
    match path.file_name().and_then(|s| s.to_str()) {
        Some("hub.sock") => Ok(SystemdUnixKind::OperatorHub),
        Some("peers.sock") => Ok(SystemdUnixKind::AgentPeers),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unrecognized systemd Unix socket path: {}", path.display()),
        )),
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

pub struct StandaloneUdsListeners {
    pub lock: InstanceLock,
    pub hub_listener: StdUnixListener,
    pub peers_listener: StdUnixListener,
}

pub fn bind_standalone_uds(paths: &AgyHubPaths) -> io::Result<StandaloneUdsListeners> {
    fs::create_dir_all(&paths.runtime_dir)?;
    fs::set_permissions(&paths.runtime_dir, fs::Permissions::from_mode(0o700))?;

    let lock = acquire_instance_lock(&paths.lock_path)?;

    if paths.sock_path.exists() {
        fs::remove_file(&paths.sock_path)?;
    }
    if paths.peers_sock_path.exists() {
        fs::remove_file(&paths.peers_sock_path)?;
    }

    let hub_listener = StdUnixListener::bind(&paths.sock_path)?;
    fs::set_permissions(&paths.sock_path, fs::Permissions::from_mode(0o600))?;
    hub_listener.set_nonblocking(true)?;

    let peers_listener = StdUnixListener::bind(&paths.peers_sock_path)?;
    fs::set_permissions(&paths.peers_sock_path, fs::Permissions::from_mode(0o600))?;
    peers_listener.set_nonblocking(true)?;

    Ok(StandaloneUdsListeners {
        lock,
        hub_listener,
        peers_listener,
    })
}

pub fn maybe_unlink_socket(sock_path: &Path, systemd_managed: bool) {
    if !systemd_managed && sock_path.exists() {
        let _ = fs::remove_file(sock_path);
    }
}

pub fn maybe_unlink_sockets(hub_sock: &Path, peers_sock: &Path, systemd_managed: bool) {
    maybe_unlink_socket(hub_sock, systemd_managed);
    maybe_unlink_socket(peers_sock, systemd_managed);
}

pub(crate) struct ActiveTurn {
    pub abort_handle: AbortHandle,
    pub child_pid: Option<u32>,
}

#[derive(Default)]
pub(crate) struct SessionRuntime {
    pub active_turn: Option<ActiveTurn>,
    pub active_prompt_msg_id: Option<String>,
    pub gw_cancel_tx: Option<watch::Sender<bool>>,
    pub queued_prompts: VecDeque<AcpPromptJob>,
    pub compact_gate: AutoCompactGate,
    pub next_btw_idx: u32,
    pub last_margin_emitted: Option<MarginSummary>,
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

#[derive(Clone)]
pub struct AppContext {
    pub meta_store: Arc<MetaStore>,
    pub transcript_store: Arc<TranscriptStore>,
    pub disk_cache: Arc<DiskCache>,
    pub peer_signer: Arc<PeerTokenSigner>,
    pub tailscale_auth: Arc<CachedTailscaleAuth>,
    pub active_sse_clients: Arc<AtomicUsize>,
    pub idle_timeout: Duration,
    pub systemd_managed: bool,
    pub sock_path: PathBuf,
    pub peers_sock_path: PathBuf,
    pub acp_bin_override: Option<PathBuf>,
    pub warn_missing_acp_bin: bool,
    pub shutdown_tx: watch::Sender<bool>,
    pub state_dir: PathBuf,
    pub cfg_path: PathBuf,
    pub agent_dir: PathBuf,
    pub inbox_path: PathBuf,
    pub worktrees_dir: PathBuf,
    pub workspaces_path: PathBuf,
    pub(crate) session_runtime: Arc<std::sync::Mutex<BTreeMap<SessionId, SessionRuntime>>>,
    pub(crate) dialog_waiters: Arc<std::sync::Mutex<BTreeMap<String, oneshot::Sender<String>>>>,
    pub(crate) elicitation_waiters:
        Arc<std::sync::Mutex<BTreeMap<String, oneshot::Sender<ElicitationReplyRequest>>>>,
    pub(crate) chat_bindings: Arc<std::sync::Mutex<BTreeMap<String, GwChatBinding>>>,
    meta_persist_lock: Arc<std::sync::Mutex<()>>,
    meta_persist_scheduled: Arc<AtomicBool>,
    aux_persist_lock: Arc<std::sync::Mutex<()>>,
    quota_refresh_lock: Arc<Mutex<()>>,
    acp_mgr: Arc<std::sync::Mutex<Option<Arc<AcpWorkerManager>>>>,
    acp_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    acp_rx: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<AcpWorkerEvent>>>>,
    gw_tx: mpsc::UnboundedSender<GwEvent>,
    gw_rx: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<GwEvent>>>>,
    pumps_started: Arc<AtomicBool>,
    pending_orphan_pids: Arc<std::sync::Mutex<Vec<(u32, u64)>>>,
    pending_gw_anchors: Arc<std::sync::Mutex<Vec<(SessionId, ExternalRunAnchor)>>>,
}

impl AppContext {
    pub fn new(
        paths: &AgyHubPaths,
        tailscale_provider: Arc<dyn TailscaleStatusProvider>,
        idle_timeout: Duration,
        systemd_managed: bool,
    ) -> io::Result<Self> {
        ensure_dir_0700(&paths.state_dir)?;
        let hub_epoch = load_and_bump_epoch(&paths.meta_path)?;
        let transcript_store = Arc::new(TranscriptStore::new(paths.state_dir.clone()));
        let persisted_meta = match transcript_store.init() {
            Ok(m) => m,
            Err(err) => {
                eprintln!(
                    "warn: corrupt sessions-meta.json in {}; starting fresh: {err}",
                    paths.state_dir.display()
                );
                PersistedMetaFile::default()
            }
        };
        let peer_signer = Arc::new(PeerTokenSigner::load_or_create(
            paths.peer_hmac_key_path.clone(),
        )?);
        let disk_cache = Arc::new(DiskCache::default());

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
        let pinned_model_ids = load_pinned_models(&paths.state_dir.join("pinned_models.json"));

        let now = now_ms();
        let mut meta_state =
            MetaState::from_persisted_file(hub_epoch, persisted_meta, config.clone(), now);
        meta_state.toast_engine.restore_persisted_inbox(load_toast_inbox(&paths.inbox_path));
        meta_state.catalog_slices = CatalogSlices {
            antigravity,
            gemini_web: fallback_tasks_models(),
            custom_models_json,
            saved_model_efforts: saved_model_efforts.clone(),
            has_live_acp: false,
        };
        meta_state.saved_model_efforts = saved_model_efforts;
        meta_state.pinned_model_ids = pinned_model_ids;
        meta_state.models = meta_state.catalog_slices.merge_sorted(&config.model_effort);

        let mut orphan_pids = Vec::new();
        let mut gw_anchors = Vec::new();
        let mut runtime_map = BTreeMap::new();
        let mut archived_cfg_dirty = false;
        let mut boot_meta_dirty = false;
        let mut boot_failed_blockers = Vec::new();
        let mut boot_archived_blockers = Vec::new();

        let mut reset_seq = meta_state.seq;
        for entry in meta_state.sessions.values_mut() {
            let prev_bg_len = entry.bg_tasks.len();
            entry
                .bg_tasks
                .retain(|t| now.saturating_sub(t.updated_at_ms) <= BG_TASK_STALE_MS);
            if entry.bg_tasks.len() != prev_bg_len {
                boot_meta_dirty = true;
            }
            if let Some(pid_ticks) = entry.active_worker_pid.take() {
                orphan_pids.push(pid_ticks);
                boot_meta_dirty = true;
            }
            if matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
                if entry.provider == ProviderKind::GeminiWebTasks
                    && let Some(anchor) = entry.external_run_anchor.clone()
                {
                    gw_anchors.push((entry.id.clone(), anchor));
                } else {
                    reset_seq = reset_seq.saturating_add(1);
                    entry.phase = SessionPhase::Failed;
                    entry.started_work_at_ms = None;
                    entry.busy_step = None;
                    entry.external_run_anchor = None;
                    entry.last_read_seq = 0;
                    entry.last_completed_turn_seq = reset_seq;
                    entry.rev = entry.rev.saturating_add(1);
                    boot_failed_blockers.push(entry.id.clone());
                    boot_meta_dirty = true;
                }
            }
            if config
                .session_mux
                .archived_sessions
                .iter()
                .any(|sid| sid == entry.id.as_str())
                && entry.lifecycle.is_active()
            {
                let parked_before = entry.lifecycle.is_parked();
                entry.lifecycle = agy_protocol::session::LifecycleState::Archived {
                    archived_at_ms: entry.updated_at_ms,
                    parked_before_archive: parked_before,
                };
                boot_archived_blockers.push(entry.id.clone());
                boot_meta_dirty = true;
            } else if entry.lifecycle.is_archived()
                && !config
                    .session_mux
                    .archived_sessions
                    .iter()
                    .any(|sid| sid == entry.id.as_str())
            {
                config.session_mux.archived_sessions.push(entry.id.0.clone());
                archived_cfg_dirty = true;
            }
            let next_btw_idx = entry
                .btw_tabs
                .iter()
                .map(|t| t.index)
                .max()
                .unwrap_or(0)
                .saturating_add(1)
                .max(1);
            runtime_map.insert(
                entry.id.clone(),
                SessionRuntime {
                    next_btw_idx,
                    compact_gate: AutoCompactGate {
                        post_compact_stale: entry.post_compact_stale,
                        deferred_post_compact: None,
                    },
                    ..Default::default()
                },
            );
        }
        if archived_cfg_dirty {
            meta_state.runtime_config = config;
        }
        meta_state.seq = reset_seq;
        for failed_id in &boot_failed_blockers {
            let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta_state, failed_id, now);
        }
        for archived_id in &boot_archived_blockers {
            let _ = TriageDag::prune_on_archive_or_delete(&mut meta_state, archived_id, now);
        }
        if boot_meta_dirty {
            meta_state.mark_dirty(true);
            let _ = transcript_store.save_meta(&meta_state.to_persisted_meta_file());
            meta_state.clear_flush_flags();
        }
        let meta_store = Arc::new(MetaStore::new(meta_state));
        let (shutdown_tx, _rx) = watch::channel(false);
        let (acp_tx, acp_rx) = mpsc::unbounded_channel();
        let (gw_tx, gw_rx) = mpsc::unbounded_channel();
        let chat_bindings = load_chat_bindings(&paths.state_dir);

        Ok(Self {
            meta_store,
            transcript_store,
            disk_cache,
            peer_signer,
            tailscale_auth: Arc::new(CachedTailscaleAuth::new(
                tailscale_provider,
                Duration::from_secs(DEFAULT_TAILSCALE_CACHE_SECS),
            )),
            active_sse_clients: Arc::new(AtomicUsize::new(0)),
            idle_timeout,
            systemd_managed,
            sock_path: paths.sock_path.clone(),
            peers_sock_path: paths.peers_sock_path.clone(),
            acp_bin_override: None,
            warn_missing_acp_bin: false,
            shutdown_tx,
            state_dir: paths.state_dir.clone(),
            cfg_path,
            agent_dir,
            inbox_path: paths.inbox_path.clone(),
            worktrees_dir: paths.worktrees_dir.clone(),
            workspaces_path: paths.state_dir.join("workspaces.json"),
            session_runtime: Arc::new(std::sync::Mutex::new(runtime_map)),
            dialog_waiters: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            elicitation_waiters: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            chat_bindings: Arc::new(std::sync::Mutex::new(chat_bindings)),
            meta_persist_lock: Arc::new(std::sync::Mutex::new(())),
            meta_persist_scheduled: Arc::new(AtomicBool::new(false)),
            aux_persist_lock: Arc::new(std::sync::Mutex::new(())),
            quota_refresh_lock: Arc::new(Mutex::new(())),
            acp_mgr: Arc::new(std::sync::Mutex::new(None)),
            acp_tx,
            acp_rx: Arc::new(std::sync::Mutex::new(Some(acp_rx))),
            gw_tx,
            gw_rx: Arc::new(std::sync::Mutex::new(Some(gw_rx))),
            pumps_started: Arc::new(AtomicBool::new(false)),
            pending_orphan_pids: Arc::new(std::sync::Mutex::new(orphan_pids)),
            pending_gw_anchors: Arc::new(std::sync::Mutex::new(gw_anchors)),
        })
    }

    pub fn persist_meta_snapshot(&self, _persisted: &PersistedMetaFile) {
        let _guard = self
            .meta_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (gen_now, latest_snapshot) = {
            let meta = self.meta_store.read();
            (meta.persist_gen, meta.to_persisted_meta_file())
        };
        if self.transcript_store.save_meta(&latest_snapshot).is_ok() {
            self.meta_store.write().clear_flush_flags_if_gen(gen_now);
        }
    }

    pub fn schedule_debounced_meta_persist(&self) {
        if self
            .meta_persist_scheduled
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let ctx = self.clone();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = shutdown_rx.changed() => {}
            }
            ctx.meta_persist_scheduled.store(false, Ordering::Release);
            let pending = ctx.meta_store.read().flush_pending;
            if pending {
                let snapshot = ctx.meta_store.read().to_persisted_meta_file();
                ctx.persist_meta_snapshot(&snapshot);
                if ctx.meta_store.read().flush_pending {
                    ctx.schedule_debounced_meta_persist();
                }
            }
        });
    }

    pub async fn append_transcript_if_exists(&self, sid: &SessionId, msgs: &[ChatMessage]) {
        if msgs.is_empty() || !self.meta_store.read().sessions.contains_key(sid) {
            return;
        }
        let _ = self.transcript_store.append_messages(sid, msgs).await;
        if !self.meta_store.read().sessions.contains_key(sid) {
            let _ = self.transcript_store.remove_session_transcript(sid).await;
        }
    }

    pub fn persist_inbox_snapshot(&self, _inbox: &[ToastRecord]) {
        let _guard = self
            .aux_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let latest = { self.meta_store.read().toast_engine.inbox() };
        let _ = persist_toast_inbox(&self.inbox_path, &latest);
    }

    pub fn persist_pinned_models_snapshot(&self, _pins: &[String]) {
        let _guard = self
            .aux_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let latest = { self.meta_store.read().pinned_model_ids.clone() };
        if let Ok(bytes) = serde_json::to_vec(&latest) {
            let _ = atomic_write_0600(&self.state_dir.join("pinned_models.json"), &bytes);
        }
    }

    pub fn persist_catalog_snapshot(&self, _agy: &[ModelEntry]) {
        let _guard = self
            .aux_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let latest = { self.meta_store.read().catalog_slices.antigravity.clone() };
        let agy_only: Vec<&ModelEntry> = latest
            .iter()
            .filter(|m| m.provider == ProviderKind::AntigravityAcp)
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&agy_only) {
            let _ = atomic_write_0600(&self.state_dir.join("catalog.json"), &bytes);
        }
    }

    pub fn persist_config_snapshot(&self, cfg: &PiAgyConfig) {
        let _guard = self
            .aux_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = agy_core::server_config::save_pi_agy_config_to_path(&self.cfg_path, cfg);
    }

    pub fn persist_latest_runtime_config(&self) {
        let _guard = self
            .aux_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let latest = { self.meta_store.read().runtime_config.clone() };
        let _ = agy_core::server_config::save_pi_agy_config_to_path(&self.cfg_path, &latest);
    }

    pub fn reload_disk_slices_into_meta(&self) -> (bool, bool) {
        let cfg_res = load_pi_agy_config_strict(&self.cfg_path);
        let agy_res = load_antigravity_catalog_strict(&self.agent_dir.join("antigravity/catalog.json"));
        let custom_res = load_models_json_strict(&self.agent_dir.join("models.json"));
        let efforts_res = load_saved_model_efforts_strict(&self.agent_dir.join("settings.json"));
        let pins_opt = fs::read_to_string(self.state_dir.join("pinned_models.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok());

        let mut meta = self.meta_store.write();
        let mut catalog_changed = false;
        let mut config_changed = false;
        if let Ok(Some(cfg)) = cfg_res
            && cfg != meta.runtime_config
        {
            meta.runtime_config = cfg;
            config_changed = true;
            catalog_changed = true;
        }
        if !meta.catalog_slices.has_live_acp
            && let Ok(Some(agy)) = agy_res
            && !agy.is_empty()
            && agy != meta.catalog_slices.antigravity
        {
            meta.catalog_slices.antigravity = agy;
            catalog_changed = true;
        }
        match custom_res {
            Ok(Some(custom)) if custom != meta.catalog_slices.custom_models_json => {
                meta.catalog_slices.custom_models_json = custom;
                catalog_changed = true;
            }
            Ok(None) if !meta.catalog_slices.custom_models_json.is_empty() => {
                meta.catalog_slices.custom_models_json.clear();
                catalog_changed = true;
            }
            _ => {}
        }
        match efforts_res {
            Ok(Some(efforts)) if efforts != meta.catalog_slices.saved_model_efforts => {
                meta.catalog_slices.saved_model_efforts = efforts.clone();
                meta.saved_model_efforts = efforts;
                catalog_changed = true;
            }
            Ok(None) if !meta.catalog_slices.saved_model_efforts.is_empty() => {
                meta.catalog_slices.saved_model_efforts.clear();
                meta.saved_model_efforts.clear();
                catalog_changed = true;
            }
            _ => {}
        }
        if let Some(pins) = pins_opt
            && pins != meta.pinned_model_ids
        {
            meta.pinned_model_ids = pins;
            catalog_changed = true;
        }
        let merged = meta
            .catalog_slices
            .merge_sorted(&meta.runtime_config.model_effort);
        if merged != meta.models {
            meta.models = merged;
            catalog_changed = true;
        }
        (catalog_changed, config_changed)
    }

    pub fn load_margin_and_tasks_for_session(
        &self,
        acp_session_id: Option<&str>,
    ) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
        let Some(cid) = acp_session_id.filter(|s| !s.trim().is_empty()) else {
            return (MarginSummary::default(), Vec::new(), None);
        };
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return (MarginSummary::default(), Vec::new(), None);
        };
        let Some(brain) = find_brain_dir(&home, cid) else {
            return (MarginSummary::default(), Vec::new(), None);
        };
        self.disk_cache
            .get_or_load_margin(cid, &brain, &home, now_ms())
    }

    pub fn load_margin_for_session(&self, acp_session_id: Option<&str>) -> MarginSummary {
        self.load_margin_and_tasks_for_session(acp_session_id).0
    }

    pub fn mint_worker_peer_env(
        &self,
        sid: &SessionId,
        acp_sid: Option<String>,
        organizer_triage: bool,
    ) -> (Option<PathBuf>, Option<String>, PeerAuthTag) {
        let scope = if organizer_triage {
            PeerScope::OrganizerTriage
        } else {
            PeerScope::PeerRead
        };
        let key_gen = self.peer_signer.key_generation();
        let claims = PeerTokenClaims {
            sid: sid.clone(),
            acp_sid,
            scope,
            iat_ms: now_ms(),
        };
        let token = self.peer_signer.mint(&claims).ok();
        let sock = Some(self.peers_sock_path.clone());
        let tag = (sock.clone(), scope, key_gen);
        (sock, token, tag)
    }

    pub fn acp_manager(&self) -> Arc<AcpWorkerManager> {
        let mut guard = self.acp_mgr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mgr) = *guard {
            return mgr.clone();
        }
        let override_cmd = self
            .acp_bin_override
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| (p.clone(), vec!["acp".to_string()]));
        let idle_notify = self.meta_store.read().idle_notify.clone();
        let mgr = Arc::new(
            AcpWorkerManager::new(override_cmd, self.acp_tx.clone()).with_idle_notify(idle_notify),
        );
        *guard = Some(mgr.clone());
        mgr
    }

    pub fn ensure_pumps_started(&self) {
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

    pub fn is_prompt_still_active(&self, sid: &SessionId, message_id: &str) -> bool {
        let session_active = self.meta_store.read().sessions.get(sid).is_some_and(|e| {
            e.lifecycle.is_active()
                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        });
        if !session_active {
            return false;
        }
        let rt_guard = self.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt_guard
            .get(sid)
            .and_then(|rt| rt.active_prompt_msg_id.as_deref())
            == Some(message_id)
    }

    pub fn spawn_acp_turn(&self, init: AcpSessionInit, job: AcpPromptJob) {
        self.spawn_acp_turn_with_steer(init, job, false);
    }

    pub fn spawn_acp_turn_with_steer(
        &self,
        init: AcpSessionInit,
        job: AcpPromptJob,
        steer_cancel: bool,
    ) {
        self.ensure_pumps_started();
        let mgr = self.acp_manager();
        let ctx = self.clone();
        let sid_err = SessionId::from(init.session_id.as_str());
        let asst_err = job.message_id.clone();
        let sid_str = init.session_id.clone();
        tokio::spawn(async move {
            if steer_cancel {
                let target_id = asst_err.clone();
                mgr.cancel_or_steer_if(&sid_str, |cur| cur != Some(target_id.as_str()))
                    .await;
            }
            if !ctx.is_prompt_still_active(&sid_err, &asst_err) {
                let close_worker = ctx
                    .meta_store
                    .read()
                    .sessions
                    .get(&sid_err)
                    .is_none_or(|e| !e.lifecycle.is_active());
                if close_worker {
                    mgr.close_session(&sid_str).await;
                }
                return;
            }
            let ctx_chk = ctx.clone();
            let sid_chk = sid_err.clone();
            let msg_chk = asst_err.clone();
            let res = mgr
                .send_prompt_if_active(init, job, move || {
                    ctx_chk.is_prompt_still_active(&sid_chk, &msg_chk)
                })
                .await;
            let close_worker = ctx
                .meta_store
                .read()
                .sessions
                .get(&sid_err)
                .is_none_or(|e| !e.lifecycle.is_active());
            if close_worker {
                mgr.close_session(&sid_str).await;
            }
            if let Err(err) = res {
                handle_acp_send_prompt_error(ctx, sid_err, asst_err, err).await;
            }
        });
    }

    pub fn spawn_gw_turn(
        &self,
        session_id: String,
        asst_msg_id: String,
        model_id: String,
        binding: GwChatBinding,
        hist: Vec<ChatMessage>,
        attachments: Vec<AttachmentPayload>,
    ) {
        self.ensure_pumps_started();
        let (c_tx, c_rx) = watch::channel(false);
        {
            let mut rt_guard = self.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            let rt = rt_guard.entry(SessionId::from(session_id.as_str())).or_default();
            rt.gw_cancel_tx = Some(c_tx);
        }
        let gw_cfg = self.meta_store.read().runtime_config.gemini_web.clone();
        let state_dir = self.state_dir.clone();
        let tx = self.gw_tx.clone();
        tokio::spawn(async move {
            let eng = GeminiWebEngine::new(gw_cfg, state_dir);
            eng.run_tasks_turn(
                session_id,
                asst_msg_id,
                model_id,
                binding,
                &hist,
                &attachments,
                tx,
                c_rx,
            )
            .await;
        });
    }

    pub fn spawn_mock_turn(&self, session_id: String) {
        let ctx = self.clone();
        let sid = SessionId::from(session_id.as_str());
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            complete_mock_turn(ctx, sid).await;
        });
        let mut rt_guard = self.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
        let rt = rt_guard.entry(SessionId::from(session_id.as_str())).or_default();
        rt.active_turn = Some(ActiveTurn {
            abort_handle: task.abort_handle(),
            child_pid: None,
        });
    }

    pub async fn run_boot_recovery(&self) {
        let orphan_pids = {
            let mut g = self.pending_orphan_pids.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g)
        };
        if !orphan_pids.is_empty() {
            reap_orphaned_worker_pids(orphan_pids).await;
        }

        let gw_anchors = {
            let mut g = self.pending_gw_anchors.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g)
        };
        if gw_anchors.is_empty() {
            return;
        }

        let gw_cfg = self.meta_store.read().runtime_config.gemini_web.clone();
        for (sid, anchor) in gw_anchors {
            let t_arc = match self.transcript_store.get_or_load(&sid).await {
                Ok(a) => a,
                Err(_) => continue,
            };
            let local_msgs = { t_arc.lock().await.snapshot_messages() };
            let outcome = reconcile_external_run_anchor(&gw_cfg, &anchor, &local_msgs, now_ms()).await;

            match outcome {
                AnchorRecoveryOutcome::Recovered(mut msgs) => {
                    let mut t_guard = t_arc.lock().await;
                    if let Some(last) = t_guard.messages.last()
                        && last.role == MessageRole::Assistant
                        && last.text.is_empty()
                        && last.tool_calls.is_empty()
                        && let Some(first) = msgs.first_mut()
                    {
                        first.id = last.id.clone();
                    }
                    for m in &msgs {
                        t_guard.fold_message(m.clone());
                    }
                    let new_count = t_guard.messages.len();
                    let (persisted, inbox) = {
                        let mut meta = self.meta_store.write();
                        let now = now_ms();
                        let next_seq = meta.seq.saturating_add(1);
                        let last_preview = msgs
                            .iter()
                            .rev()
                            .find(|m| !m.text.is_empty())
                            .map(|m| m.text.clone());
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.phase = SessionPhase::Idle;
                            entry.started_work_at_ms = None;
                            entry.busy_step = None;
                            entry.external_run_anchor = None;
                            entry.message_count = new_count;
                            entry.updated_at_ms = now;
                            entry.last_completed_turn_seq = next_seq;
                            if last_preview.is_some() {
                                entry.last_message_preview = last_preview;
                            }
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        for m in &msgs {
                            meta.emit(HubPayload::MessageAppended {
                                session_id: sid.0.clone(),
                                message: m.clone(),
                            });
                        }
                        if let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        let _ = TriageDag::settle_on_turn_completed(&mut meta, &sid, now);
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("gw-rec:{}", sid.0)),
                            session_id: Some(sid.0.clone()),
                            severity: ToastSeverity::Info,
                            title: "Recovered Gemini Web run".into(),
                            body: format!("Recovered {} message(s) after restart", msgs.len()),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: Some(now + 8_000),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.mark_dirty(true);
                        (meta.to_persisted_meta_file(), meta.toast_engine.inbox())
                    };
                    drop(t_guard);
                    let updated_bindings = {
                        let mut bindings =
                            self.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(b) = bindings.get_mut(&sid.0) {
                            b.synced_message_count = new_count;
                            Some(bindings.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(bindings) = updated_bindings {
                        let _ = save_chat_bindings_0600(&self.state_dir, &bindings);
                    }
                    self.append_transcript_if_exists(&sid, &msgs).await;
                    self.persist_meta_snapshot(&persisted);
                    self.persist_inbox_snapshot(&inbox);
                }
                AnchorRecoveryOutcome::Failed(reason) => {
                    let (persisted, inbox) = {
                        let mut meta = self.meta_store.write();
                        let now = now_ms();
                        let next_seq = meta.seq.saturating_add(1);
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.phase = SessionPhase::Failed;
                            entry.started_work_at_ms = None;
                            entry.busy_step = None;
                            entry.external_run_anchor = None;
                            entry.updated_at_ms = now;
                            entry.last_completed_turn_seq = next_seq;
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        if let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("gw-rec-fail:{}", sid.0)),
                            session_id: Some(sid.0.clone()),
                            severity: ToastSeverity::Warning,
                            title: "Gemini Web recovery failed".into(),
                            body: reason,
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: Some(now + 10_000),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.mark_dirty(true);
                        (meta.to_persisted_meta_file(), meta.toast_engine.inbox())
                    };
                    self.persist_meta_snapshot(&persisted);
                    self.persist_inbox_snapshot(&inbox);
                }
            }
        }
    }

    pub async fn refresh_quota_from_cli(&self) -> bool {
        let Ok(_refresh_guard) = self.quota_refresh_lock.try_lock() else {
            return false;
        };
        let Some((bin, _)) = resolve_agy_agent_command() else {
            return false;
        };
        let mut cmd = tokio::process::Command::new(bin);
        apply_clean_worker_env(&mut cmd, None, None);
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
            self.disk_cache.set_quota(snap.clone());
            let mut meta = self.meta_store.write();
            meta.quota = snap.clone();
            meta.emit(HubPayload::QuotaUpdated { quota: snap });
            return true;
        }
        false
    }

    pub async fn dispatch_next_queued(&self, sid: String) {
        let session_id = SessionId::from(sid.as_str());
        if !self.meta_store.read().sessions.contains_key(&session_id) {
            return;
        }
        let t_arc = match self.transcript_store.get_or_load(&session_id).await {
            Ok(a) => a,
            Err(_) => return,
        };
        let mut t_guard = t_arc.lock().await;
        let current_len = t_guard.messages.len();
        let expected_turns = t_guard
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count();

        let dispatch = {
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get_mut(&session_id) else {
                return;
            };
            if entry.phase != SessionPhase::Idle || entry.lifecycle.is_archived() {
                return;
            }
            let mut rt_guard = self.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rt) = rt_guard.get_mut(&session_id) else {
                return;
            };
            let Some(job) = rt.queued_prompts.pop_front() else {
                return;
            };
            entry.queued_prompts = rt
                .queued_prompts
                .iter()
                .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                .collect();
            let now = now_ms();
            let user_msg_id = format!("u-{}-{now}", current_len + 1);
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
            rt.active_prompt_msg_id = Some(asst_msg_id.clone());
            drop(rt_guard);

            let (is_gw, cwd, acp_sid, model_id, effort, mode, organizer_triage) = {
                let entry = meta.sessions.get_mut(&session_id).unwrap();
                entry.message_count = current_len + 2;
                entry.phase = SessionPhase::Working;
                entry.started_work_at_ms = Some(now);
                entry.updated_at_ms = now;
                entry.last_message_preview = Some(display_text);
                entry.rev = entry.rev.saturating_add(1);
                (
                    entry.provider == ProviderKind::GeminiWebTasks,
                    entry.cwd.clone(),
                    entry.acp_session_id.clone(),
                    entry.model_id.clone(),
                    entry.effective_effort,
                    entry.mode,
                    entry.organizer_triage,
                )
            };
            let summary = meta.to_summary_lite(&session_id).unwrap();

            meta.emit(HubPayload::MessageAppended {
                session_id: sid.clone(),
                message: user_msg.clone(),
            });
            meta.emit(HubPayload::MessageAppended {
                session_id: sid.clone(),
                message: asst_msg.clone(),
            });
            meta.emit(HubPayload::SessionUpsert { session: summary });
            meta.mark_dirty(true);
            let persisted = meta.to_persisted_meta_file();

            (
                is_gw,
                cwd,
                acp_sid,
                model_id,
                effort,
                mode,
                organizer_triage,
                job,
                user_msg,
                asst_msg,
                persisted,
            )
        };

        let (
            is_gw,
            cwd,
            acp_sid,
            model_id,
            effort,
            mode,
            organizer_triage,
            job,
            user_msg,
            asst_msg,
            persisted,
        ) = dispatch;

        let new_msgs = [user_msg, asst_msg];
        for m in &new_msgs {
            t_guard.fold_message(m.clone());
        }
        let hist = t_guard.snapshot_messages();
        drop(t_guard);

        self.append_transcript_if_exists(&session_id, &new_msgs).await;
        self.persist_meta_snapshot(&persisted);

        if is_gw {
            let binding = self
                .chat_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&sid)
                .cloned()
                .unwrap_or_else(|| GwChatBinding {
                    session_id: sid.clone(),
                    gw_session_id: format!("gw-{sid}"),
                    active_cid: None,
                    last_request_id: None,
                    synced_message_count: 0,
                    account: None,
                });
            self.spawn_gw_turn(
                sid,
                job.message_id,
                model_id,
                binding,
                hist,
                job.attachments,
            );
        } else {
            let (peers_sock_path, peer_token, peer_auth_tag) =
                self.mint_worker_peer_env(&session_id, acp_sid.clone(), organizer_triage);
            let init = AcpSessionInit {
                session_id: sid,
                cwd: PathBuf::from(&cwd),
                existing_acp_session_id: acp_sid,
                expected_user_turns: expected_turns,
                model_id,
                effort,
                mode,
                peers_sock_path,
                peer_token,
                peer_auth_tag,
            };
            self.spawn_acp_turn(init, job);
        }
    }

    pub async fn is_idle(&self) -> bool {
        let acp_mgr = self.acp_manager();
        acp_mgr.reap_stale_bg_tasks(Duration::from_millis(BG_TASK_STALE_MS));
        let running_terminals = acp_mgr.has_running_terminals();

        let candidates: Vec<(SessionId, Option<String>, bool)> = {
            let meta = self.meta_store.read();
            meta.sessions
                .iter()
                .filter_map(|(sid, entry)| {
                    let has_handle = acp_mgr.handle(sid.as_str()).is_some();
                    let has_existing_bg = !entry.bg_tasks.is_empty();
                    (has_handle || has_existing_bg).then(|| {
                        (
                            sid.clone(),
                            entry.acp_session_id.clone(),
                            has_existing_bg,
                        )
                    })
                })
                .collect()
        };

        let now = now_ms();
        let cutoff = now.saturating_sub(BG_TASK_STALE_MS);
        let mut reconciled: Vec<(SessionId, Option<Vec<BgTaskInfo>>)> =
            Vec::with_capacity(candidates.len());
        for (sid, acp_sid, has_existing_bg) in candidates {
            let handle = acp_mgr.handle(sid.as_str());
            if has_existing_bg && acp_sid.is_none() && handle.is_none() {
                // Synthetic/non-ACP bg_tasks without a worker: prune only stale entries.
                reconciled.push((sid, None));
                continue;
            }
            let mut merged: Vec<BgTaskInfo> = handle
                .as_ref()
                .map(providers::acp_worker::AcpWorkerHandle::bg_tasks)
                .unwrap_or_default();
            if has_existing_bg && let Some(ref cid) = acp_sid {
                for disk_task in self.load_margin_and_tasks_for_session(Some(cid)).1 {
                    if !merged.iter().any(|t| t.id == disk_task.id) {
                        merged.push(disk_task);
                    }
                }
            }
            merged.retain(|t| t.updated_at_ms >= cutoff);
            reconciled.push((sid, Some(merged)));
        }

        let needs_bg_write = {
            let meta = self.meta_store.read();
            reconciled.iter().any(|(sid, replacement_opt)| {
                meta.sessions.get(sid).is_some_and(|entry| match replacement_opt {
                    Some(next_tasks) => entry.bg_tasks != *next_tasks,
                    None => entry.bg_tasks.iter().any(|t| t.updated_at_ms < cutoff),
                })
            })
        };
        if needs_bg_write {
            let mut meta = self.meta_store.write();
            let mut changed_summaries = Vec::new();
            for (sid, replacement_opt) in reconciled {
                let changed = if let Some(entry) = meta.sessions.get_mut(&sid) {
                    match replacement_opt {
                        Some(next_tasks) if entry.bg_tasks != next_tasks => {
                            entry.bg_tasks = next_tasks;
                            true
                        }
                        None => {
                            let before = entry.bg_tasks.len();
                            entry.bg_tasks.retain(|t| t.updated_at_ms >= cutoff);
                            entry.bg_tasks.len() != before
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                if changed && let Some(summary) = meta.to_summary_lite(&sid) {
                    changed_summaries.push(summary);
                }
            }
            if !changed_summaries.is_empty() {
                meta.mark_dirty(false);
                for summary in changed_summaries {
                    meta.emit(HubPayload::SessionUpsert { session: summary });
                }
            }
            drop(meta);
            self.schedule_debounced_meta_persist();
        }
        let has_rt_queued = self
            .session_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|rt| !rt.queued_prompts.is_empty());
        let meta = self.meta_store.read();
        let running_bg = meta
            .sessions
            .values()
            .any(|r| r.bg_tasks.iter().any(|t| t.running));
        let has_meta_queued = meta.sessions.values().any(|r| !r.queued_prompts.is_empty());
        meta.active_turns_count() == 0
            && !running_bg
            && !running_terminals
            && !has_rt_queued
            && !has_meta_queued
            && self.active_sse_clients.load(Ordering::SeqCst) == 0
            && meta.toast_engine.pending_dialogs_count() == 0
            && meta.toast_engine.pending_elicitations_count() == 0
            && meta.toast_engine.pending_undos_count(now) == 0
    }

    pub async fn run_idle_watcher(&self) {
        let mut idle_since: Option<Instant> = None;
        let notify = { self.meta_store.read().idle_notify.clone() };
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            if self.is_idle().await {
                let start = *idle_since.get_or_insert_with(Instant::now);
                let elapsed = start.elapsed();
                if elapsed >= self.idle_timeout {
                    if !self.is_idle().await {
                        idle_since = None;
                        continue;
                    }
                    let persisted = { self.meta_store.read().to_persisted_meta_file() };
                    self.persist_meta_snapshot(&persisted);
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
                let poll_interval = Duration::from_millis(250)
                    .min(self.idle_timeout.max(Duration::from_millis(20)));
                tokio::select! {
                    _ = tokio::time::sleep(poll_interval) => {},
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
    ) -> agy_protocol::session::DialogRequest {
        let now = now_ms();
        let (dialog, inbox) = {
            let mut meta = self.meta_store.write();
            let request_id = meta.alloc_id("dlg");
            let toast_id = meta.alloc_id("tst");
            let dialog = agy_protocol::session::DialogRequest {
                request_id,
                session_id: session_id.to_string(),
                toast_id,
                title: title.to_string(),
                prompt: prompt.to_string(),
                options,
                created_at_ms: now,
            };
            let ev = meta.toast_engine.register_dialog(dialog.clone(), now);
            meta.emit(HubPayload::Toast { event: ev });
            meta.emit(HubPayload::DialogRequested {
                dialog: dialog.clone(),
            });
            meta.idle_notify.notify_waiters();
            (dialog, meta.toast_engine.inbox())
        };
        self.persist_inbox_snapshot(&inbox);
        dialog
    }

    #[cfg(test)]
    pub async fn seed_undo_toast(&self, session_id: &str, ttl_ms: u64) -> (String, String) {
        let now = now_ms();
        let (toast_id, token, inbox) = {
            let mut meta = self.meta_store.write();
            let token = meta.alloc_id("undo");
            let toast_id = format!("undo:{token}");
            let ev = meta
                .toast_engine
                .register_undo_archive(session_id, "Session", &token, ttl_ms, now);
            meta.emit(HubPayload::Toast { event: ev });
            meta.idle_notify.notify_waiters();
            (toast_id, token, meta.toast_engine.inbox())
        };
        self.persist_inbox_snapshot(&inbox);
        (toast_id, token)
    }
}

pub(crate) fn abort_session_runtime(
    ctx: &AppContext,
    sid: &SessionId,
) -> (Option<u32>, Option<watch::Sender<bool>>) {
    let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rt) = rt_guard.get_mut(sid) else {
        return (None, None);
    };
    let child_pid = if let Some(turn) = rt.active_turn.take() {
        turn.abort_handle.abort();
        turn.child_pid
    } else {
        None
    };
    rt.active_prompt_msg_id = None;
    let gw_cancel_tx = rt.gw_cancel_tx.take();
    rt.queued_prompts.clear();
    rt.compact_gate.deferred_post_compact = None;
    (child_pid, gw_cancel_tx)
}

pub(crate) fn cleanup_session_dialogs_and_elicitations(
    ctx: &AppContext,
    meta: &mut MetaState,
    session_id: &str,
    now: u64,
) {
    for (req_id, toast_ev) in meta.toast_engine.abort_session_dialogs(session_id, now) {
        ctx.dialog_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req_id);
        meta.emit(HubPayload::Toast { event: toast_ev });
        meta.emit(HubPayload::DialogResolved {
            request_id: req_id,
            choice: "cancelled".into(),
        });
    }
    for (eid, ev) in meta.toast_engine.abort_session_elicitations(session_id, now) {
        ctx.elicitation_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&eid);
        meta.emit(HubPayload::ElicitationResolved {
            request_id: eid,
            action: ElicitationReplyAction::Cancel,
        });
        meta.emit(HubPayload::Toast { event: ev });
    }
}

pub(crate) fn maybe_resume_working(meta: &mut MetaState, session_id: &str) {
    let sid = SessionId::from(session_id);
    if !meta.toast_engine.has_pending_prompt(session_id)
        && let Some(entry) = meta.sessions.get_mut(&sid)
        && entry.phase == SessionPhase::WaitingInput
    {
        entry.phase = SessionPhase::Working;
        entry.updated_at_ms = now_ms();
        entry.rev = entry.rev.saturating_add(1);
        let summary = entry.to_summary_lite(&meta.toast_engine);
        meta.emit(HubPayload::SessionUpsert { session: summary });
    }
}

pub(crate) fn apply_promoted_switch(
    meta: &mut MetaState,
    sid: &SessionId,
    q: QueuedModelSwitch,
    now: u64,
) {
    let model = meta.resolve_model(&q.model_id);
    let has_reasoning = !is_non_reasoning_orchestrator_id(&model.id) && model.has_reasoning();
    if let Some(entry) = meta.sessions.get_mut(sid) {
        entry.model_id = model.id.clone();
        entry.model_name = model.name.clone();
        entry.provider = model.provider;
        entry.provider_slug = Some(model.provider_slug().to_string());
        entry.desired_effort = q.desired_effort;
        entry.effective_effort = q.effective_effort;
    }
    let body = if has_reasoning {
        format!(
            "Queued model applied (effort: {})",
            q.effective_effort.as_str()
        )
    } else {
        "Queued model applied".to_string()
    };
    let tid = meta.alloc_id("tst");
    let ev = meta.toast_engine.upsert(ToastRecord {
        id: tid,
        dedupe_key: Some(format!("model-switch:{}", sid.0)),
        session_id: Some(sid.0.clone()),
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
    meta.emit(HubPayload::Toast { event: ev });
}

async fn complete_mock_turn(ctx: AppContext, sid: SessionId) {
    let now = now_ms();
    let (persisted, inbox) = {
        let mut meta = ctx.meta_store.write();
        let Some(entry) = meta.sessions.get(&sid) else {
            return;
        };
        if !matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
            return;
        }
        {
            let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rt) = rt_guard.get_mut(&sid) {
                rt.active_turn = None;
                rt.active_prompt_msg_id = None;
            }
        }
        let next_seq = meta.seq.saturating_add(1);
        let promoted = {
            let entry = meta.sessions.get_mut(&sid).unwrap();
            entry.phase = SessionPhase::Idle;
            entry.started_work_at_ms = None;
            entry.updated_at_ms = now;
            entry.last_completed_turn_seq = next_seq;
            entry.rev = entry.rev.saturating_add(1);
            entry.queued_switch.take()
        };
        cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, sid.as_str(), now);
        if let Some(q) = promoted {
            apply_promoted_switch(&mut meta, &sid, q, now);
        }
        if let Some(summary) = meta.to_summary_lite(&sid) {
            meta.emit(HubPayload::SessionUpsert { session: summary });
        }
        let _ = TriageDag::settle_on_turn_completed(&mut meta, &sid, now);
        meta.mark_dirty(true);
        meta.idle_notify.notify_waiters();
        (meta.to_persisted_meta_file(), meta.toast_engine.inbox())
    };
    ctx.persist_meta_snapshot(&persisted);
    ctx.persist_inbox_snapshot(&inbox);
}

pub(crate) async fn handle_acp_send_prompt_error(
    ctx: AppContext,
    sid: SessionId,
    assistant_msg_id: String,
    err: String,
) {
    if !ctx.meta_store.read().sessions.contains_key(&sid) {
        return;
    }
    let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
        Ok(a) => a,
        Err(_) => return,
    };
    let mut t_guard = t_arc.lock().await;
    let err_text = format!("ACP worker error: {err}");
    let now = now_ms();

    let (msg_to_persist, persisted, inbox) = {
        let is_active = {
            let meta = ctx.meta_store.read();
            let rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            meta.sessions.get(&sid).is_some_and(|e| {
                matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
            }) && rt_guard
                .get(&sid)
                .is_some_and(|rt| rt.active_prompt_msg_id.as_deref() == Some(&assistant_msg_id))
        };
        if !is_active {
            return;
        }

        let mut delta_ev = None;
        let mut appended_ev = None;
        let msg_to_persist = if let Some(existing) = t_guard.find_message(&assistant_msg_id).cloned()
        {
            let delta = if existing.text.is_empty() {
                err_text.clone()
            } else {
                format!("\n{err_text}")
            };
            t_guard.apply_delta(&assistant_msg_id, &delta, None);
            let updated = t_guard.find_message(&assistant_msg_id).cloned();
            delta_ev = Some(HubPayload::TurnDelta {
                session_id: sid.0.clone(),
                message_id: assistant_msg_id.clone(),
                text_delta: delta,
                thought_delta: None,
            });
            updated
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
            t_guard.fold_message(msg.clone());
            appended_ev = Some(HubPayload::MessageAppended {
                session_id: sid.0.clone(),
                message: msg.clone(),
            });
            Some(msg)
        };
        let msg_count = t_guard.messages.len();

        let mut meta = ctx.meta_store.write();
        {
            let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rt) = rt_guard.get_mut(&sid) {
                rt.active_turn = None;
                rt.active_prompt_msg_id = None;
            }
        }
        let next_seq = meta.seq.saturating_add(1);
        if let Some(entry) = meta.sessions.get_mut(&sid) {
            entry.phase = SessionPhase::Failed;
            entry.started_work_at_ms = None;
            entry.busy_step = None;
            entry.updated_at_ms = now;
            entry.message_count = msg_count;
            entry.last_message_preview = Some(err_text.clone());
            entry.last_completed_turn_seq = next_seq;
            entry.rev = entry.rev.saturating_add(1);
        }
        cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, sid.as_str(), now);
        if let Some(ev) = delta_ev {
            meta.emit(ev);
        }
        if let Some(ev) = appended_ev {
            meta.emit(ev);
        }
        let tid = meta.alloc_id("tst");
        let tev = meta.toast_engine.upsert(ToastRecord {
            id: tid,
            dedupe_key: Some(format!("acp-send-err:{}", sid.0)),
            session_id: Some(sid.0.clone()),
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
        meta.emit(HubPayload::Toast { event: tev });
        if let Some(summary) = meta.to_summary_lite(&sid) {
            meta.emit(HubPayload::SessionUpsert { session: summary });
        }
        let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
        meta.mark_dirty(true);
        meta.idle_notify.notify_waiters();
        (
            msg_to_persist,
            meta.to_persisted_meta_file(),
            meta.toast_engine.inbox(),
        )
    };
    drop(t_guard);

    if let Some(msg) = msg_to_persist {
        ctx.append_transcript_if_exists(&sid, &[msg]).await;
    }
    ctx.persist_meta_snapshot(&persisted);
    ctx.persist_inbox_snapshot(&inbox);
}

fn spawn_acp_pump(ctx: AppContext, mut rx: mpsc::UnboundedReceiver<AcpWorkerEvent>) {
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let now = now_ms();
            match ev {
                AcpWorkerEvent::CatalogDiscovered { models } => {
                    let agy_to_persist = {
                        let mut meta = ctx.meta_store.write();
                        meta.catalog_slices.antigravity = models;
                        meta.catalog_slices.has_live_acp = true;
                        meta.models = meta
                            .catalog_slices
                            .merge_sorted(&meta.runtime_config.model_effort);
                        let (ms, pins) = (meta.models.clone(), meta.pinned_model_ids.clone());
                        meta.emit(HubPayload::CatalogUpdated {
                            models: ms,
                            pinned_model_ids: pins,
                        });
                        meta.catalog_slices.antigravity.clone()
                    };
                    ctx.persist_catalog_snapshot(&agy_to_persist);
                }
                AcpWorkerEvent::CommandsUpdated { commands, .. } => {
                    let mut meta = ctx.meta_store.write();
                    meta.available_commands = commands.clone();
                    meta.emit(HubPayload::CommandsUpdated { commands });
                }
                AcpWorkerEvent::WorkerStarted {
                    session_id,
                    pid,
                    start_ticks,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let persisted = {
                        let mut meta = ctx.meta_store.write();
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.active_worker_pid = Some((pid, start_ticks));
                            meta.mark_dirty(true);
                            Some(meta.to_persisted_meta_file())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = persisted {
                        ctx.persist_meta_snapshot(&p);
                    }
                }
                AcpWorkerEvent::AcpSessionBound {
                    session_id,
                    acp_session_id,
                    ..
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let persisted = {
                        let mut meta = ctx.meta_store.write();
                        if meta.bind_acp_session_id(&sid, Some(acp_session_id)) {
                            if let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            Some(meta.to_persisted_meta_file())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = persisted {
                        ctx.persist_meta_snapshot(&p);
                    }
                }
                AcpWorkerEvent::SessionInfoUpdated { session_id, title } => {
                    if let Some(t) = title.filter(|x| !x.trim().is_empty()) {
                        let sid = SessionId::from(session_id.as_str());
                        let dirty = {
                            let mut meta = ctx.meta_store.write();
                            let mut updated = false;
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.title = t;
                                entry.updated_at_ms = now;
                                entry.rev = entry.rev.saturating_add(1);
                                updated = true;
                            }
                            if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.mark_dirty(false);
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            updated
                        };
                        if dirty {
                            ctx.schedule_debounced_meta_persist();
                        }
                    }
                }
                AcpWorkerEvent::ConfigSynced {
                    session_id,
                    model_id,
                    effort,
                    mode,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let dirty = {
                        let mut meta = ctx.meta_store.write();
                        let resolved_model = model_id.as_deref().and_then(|mid| meta.find_model(mid));
                        let mut updated = false;
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            let guard_active =
                                entry.model_locked_by.is_some() || entry.queued_switch.is_some();
                            if !guard_active {
                                if let Some(mid) = model_id
                                    && entry.model_id != mid
                                {
                                    entry.model_id = mid;
                                    if let Some(m) = resolved_model {
                                        let pslug = m.provider_slug().to_string();
                                        entry.model_name = m.name;
                                        entry.provider = m.provider;
                                        entry.provider_slug = Some(pslug);
                                    }
                                }
                                if let Some(ef) = effort
                                    && !is_non_reasoning_orchestrator_id(&entry.model_id)
                                {
                                    entry.effective_effort = ef;
                                }
                            }
                            if let Some(md) = mode {
                                entry.mode = md;
                            }
                            updated = true;
                        }
                        if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.mark_dirty(false);
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        updated
                    };
                    if dirty {
                        ctx.schedule_debounced_meta_persist();
                    }
                }
                AcpWorkerEvent::PlanUpdated { session_id, steps } => {
                    let sid = SessionId::from(session_id.as_str());
                    let mut meta = ctx.meta_store.write();
                    let mut updated = false;
                    if let Some(entry) = meta.sessions.get_mut(&sid) {
                        entry.margin_preview.steps_total =
                            u16::try_from(steps.len()).unwrap_or(u16::MAX);
                        entry.margin_preview.steps_done = u16::try_from(
                            steps
                                .iter()
                                .filter(|st| {
                                    st.status.eq_ignore_ascii_case("done")
                                        || st.status.eq_ignore_ascii_case("completed")
                                })
                                .count(),
                        )
                        .unwrap_or(u16::MAX);
                        updated = true;
                    }
                    if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                AcpWorkerEvent::UsageUpdated {
                    session_id,
                    context_tokens,
                    max_context_tokens,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let dirty = {
                        let mut meta = ctx.meta_store.write();
                        let thr = meta.runtime_config.auto_compact.threshold_tokens;
                        let mut updated = false;
                        if meta.sessions.contains_key(&sid) {
                            let post_stale = {
                                let mut rt_guard =
                                    ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                                let rt = rt_guard.entry(sid.clone()).or_default();
                                rt.compact_gate.on_usage_update(context_tokens, thr);
                                rt.compact_gate.post_compact_stale
                            };
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.context_tokens = context_tokens;
                                if let Some(mx) = max_context_tokens {
                                    entry.max_context_tokens = mx;
                                }
                                entry.post_compact_stale = post_stale;
                                updated = true;
                            }
                            if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.mark_dirty(false);
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                        }
                        updated
                    };
                    if dirty {
                        ctx.schedule_debounced_meta_persist();
                    }
                }
                AcpWorkerEvent::TurnStarted {
                    session_id,
                    message_id,
                    ..
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let mut meta = ctx.meta_store.write();
                    let mut updated = false;
                    if let Some(entry) = meta.sessions.get_mut(&sid)
                        && entry.lifecycle.is_active()
                    {
                        entry.phase = SessionPhase::Working;
                        entry.started_work_at_ms = Some(now);
                        updated = true;
                    }
                    if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                AcpWorkerEvent::TurnDelta {
                    session_id,
                    message_id,
                    text_delta,
                    thought_delta,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let mut t_guard = t_arc.lock().await;
                    let created_placeholder = if t_guard.find_message(&message_id).is_some() {
                        t_guard.apply_delta(&message_id, &text_delta, thought_delta.as_deref());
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
                        t_guard.fold_message(stored);
                        Some(placeholder)
                    };
                    let removed = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            true
                        } else {
                            if let Some(message) = created_placeholder {
                                meta.emit(HubPayload::MessageAppended {
                                    session_id: session_id.clone(),
                                    message,
                                });
                            }
                            meta.emit(HubPayload::TurnDelta {
                                session_id,
                                message_id,
                                text_delta,
                                thought_delta,
                            });
                            false
                        }
                    };
                    drop(t_guard);
                    if removed {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                    }
                }
                AcpWorkerEvent::ToolCallUpsert {
                    session_id,
                    message_id,
                    tool_call,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let mut t_guard = t_arc.lock().await;
                    let busy = format!("{} {}", tool_call.verb_active, tool_call.target);
                    let updated_msg = t_guard.upsert_tool_call(&message_id, tool_call, now);
                    let msg_count = t_guard.messages.len();
                    let removed = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            true
                        } else {
                            let mut updated = false;
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.busy_step = Some(busy);
                                entry.message_count = msg_count;
                                updated = true;
                            }
                            if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::MessageAppended {
                                    session_id: session_id.clone(),
                                    message: updated_msg.clone(),
                                });
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            false
                        }
                    };
                    drop(t_guard);
                    if removed {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                    } else {
                        ctx.append_transcript_if_exists(&sid, &[updated_msg]).await;
                    }
                }
                AcpWorkerEvent::BgTasksChanged {
                    session_id,
                    bg_tasks,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let dirty = {
                        let mut meta = ctx.meta_store.write();
                        let mut updated = false;
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.bg_tasks = bg_tasks;
                            updated = true;
                        }
                        if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.mark_dirty(false);
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                            meta.idle_notify.notify_waiters();
                        }
                        updated
                    };
                    if dirty {
                        ctx.schedule_debounced_meta_persist();
                    }
                }
                AcpWorkerEvent::TurnCompleted {
                    session_id,
                    message_id,
                    phase,
                    error,
                    is_compact,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let mut t_guard = t_arc.lock().await;
                    let is_active_turn = {
                        let rt_guard =
                            ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                        rt_guard
                            .get(&sid)
                            .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                            == Some(message_id.as_str())
                    };
                    if !is_active_turn {
                        let partial_msg = t_guard.find_message(&message_id).cloned();
                        drop(t_guard);
                        if let Some(msg) = partial_msg {
                            ctx.append_transcript_if_exists(&sid, &[msg]).await;
                        }
                        continue;
                    }

                    let mut err_delta_ev = None;
                    let mut err_appended_ev = None;
                    let mut err_toast_text = None;
                    if let Some(ref err_raw) = error {
                        let err_text = format!("ACP worker error: {err_raw}");
                        if let Some(existing) = t_guard.find_message(&message_id).cloned() {
                            if !existing.text.contains(&err_text) {
                                let delta = if existing.text.is_empty() {
                                    err_text.clone()
                                } else {
                                    format!("\n{err_text}")
                                };
                                t_guard.apply_delta(&message_id, &delta, None);
                                err_delta_ev = Some(HubPayload::TurnDelta {
                                    session_id: session_id.clone(),
                                    message_id: message_id.clone(),
                                    text_delta: delta,
                                    thought_delta: None,
                                });
                            }
                        } else {
                            let msg = ChatMessage {
                                id: message_id.clone(),
                                role: MessageRole::Assistant,
                                text: err_text.clone(),
                                thought: None,
                                created_at_ms: now,
                                tool_calls: Vec::new(),
                                is_recovered: false,
                            };
                            t_guard.fold_message(msg.clone());
                            err_appended_ev = Some(HubPayload::MessageAppended {
                                session_id: session_id.clone(),
                                message: msg,
                            });
                        }
                        err_toast_text = Some(err_text);
                    }

                    let final_msg = t_guard.find_message(&message_id).cloned();
                    let msg_count = t_guard.messages.len();
                    let last_preview = t_guard
                        .messages
                        .iter()
                        .rev()
                        .find(|m| !m.text.is_empty())
                        .map(|m| m.text.clone());

                    let outcome_opt = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            None
                        } else {
                            let compact_ok =
                                is_compact && phase == SessionPhase::Idle && error.is_none();
                            let (post_stale, queued_list) = {
                                let mut rt_guard =
                                    ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                                let rt = rt_guard.entry(sid.clone()).or_default();
                                rt.active_prompt_msg_id = None;
                                if let Ok(Some(job)) = rt
                                    .compact_gate
                                    .on_turn_finished(is_compact, phase == SessionPhase::Idle && error.is_none())
                                {
                                    rt.queued_prompts.push_front(job);
                                }
                                let list: Vec<String> = rt
                                    .queued_prompts
                                    .iter()
                                    .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                                    .collect();
                                (rt.compact_gate.post_compact_stale, list)
                            };

                            let next_seq = meta.seq.saturating_add(1);
                            let (promoted, acp_cid) = if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.phase = phase;
                                entry.busy_step = None;
                                entry.started_work_at_ms = None;
                                entry.updated_at_ms = now;
                                entry.message_count = msg_count;
                                if last_preview.is_some() {
                                    entry.last_message_preview = last_preview;
                                }
                                if phase != SessionPhase::Aborted {
                                    entry.last_completed_turn_seq = next_seq;
                                }
                                if compact_ok {
                                    entry.context_tokens = 0;
                                }
                                entry.post_compact_stale = post_stale;
                                entry.queued_prompts = queued_list;
                                entry.rev = entry.rev.saturating_add(1);
                                (entry.queued_switch.take(), entry.acp_session_id.clone())
                            } else {
                                (None, None)
                            };

                            cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &session_id, now);
                            if let Some(ev) = err_delta_ev {
                                meta.emit(ev);
                            }
                            if let Some(ev) = err_appended_ev {
                                meta.emit(ev);
                            }
                            if let Some(err_body) = err_toast_text {
                                let tid = meta.alloc_id("tst");
                                let tev = meta.toast_engine.upsert(ToastRecord {
                                    id: tid,
                                    dedupe_key: Some(format!("acp-send-err:{}", sid.0)),
                                    session_id: Some(sid.0.clone()),
                                    severity: ToastSeverity::Error,
                                    title: "ACP worker error".into(),
                                    body: err_body,
                                    progress_pct: None,
                                    repeat_count: 1,
                                    actions: Vec::new(),
                                    created_at_ms: now,
                                    updated_at_ms: now,
                                    expires_at_ms: Some(now + 8_000),
                                    resolved: false,
                                });
                                meta.emit(HubPayload::Toast { event: tev });
                            }
                            if let Some(q) = promoted {
                                apply_promoted_switch(&mut meta, &sid, q, now);
                            }
                            if let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            if phase == SessionPhase::Idle && error.is_none() {
                                let _ = TriageDag::settle_on_turn_completed(&mut meta, &sid, now);
                            } else {
                                let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
                            }
                            meta.mark_dirty(true);
                            meta.idle_notify.notify_waiters();
                            Some((
                                acp_cid,
                                meta.to_persisted_meta_file(),
                                meta.toast_engine.inbox(),
                            ))
                        }
                    };
                    drop(t_guard);
                    let Some((acp_cid, persisted, inbox)) = outcome_opt else {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                        continue;
                    };

                    if let Some(msg) = final_msg {
                        ctx.append_transcript_if_exists(&sid, &[msg]).await;
                    }
                    ctx.persist_meta_snapshot(&persisted);
                    ctx.persist_inbox_snapshot(&inbox);

                    if let Some(cid) = acp_cid {
                        ctx.disk_cache.invalidate_session(&cid);
                        let (full_margin, tasks, _) =
                            ctx.load_margin_and_tasks_for_session(Some(&cid));
                        let preview = full_margin.to_preview();
                        let margin_changed = {
                            let mut rt_guard =
                                ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                            let rt = rt_guard.entry(sid.clone()).or_default();
                            let ch = rt.last_margin_emitted.as_ref() != Some(&full_margin);
                            if ch {
                                rt.last_margin_emitted = Some(full_margin.clone());
                            }
                            ch
                        };
                        let updated_persisted = {
                            let mut meta = ctx.meta_store.write();
                            let mut changed = false;
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                let mut merged = tasks;
                                for existing in &entry.bg_tasks {
                                    if !merged.iter().any(|t| t.id == existing.id) {
                                        merged.push(existing.clone());
                                    }
                                }
                                if entry.margin_preview != preview || entry.bg_tasks != merged {
                                    entry.margin_preview = preview;
                                    entry.bg_tasks = merged;
                                    entry.rev = entry.rev.saturating_add(1);
                                    changed = true;
                                }
                            }
                            if changed && let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            if margin_changed {
                                meta.emit(HubPayload::MarginUpdated {
                                    session_id: sid.clone(),
                                    margin: full_margin,
                                });
                            }
                            changed.then(|| meta.to_persisted_meta_file())
                        };
                        if let Some(p) = updated_persisted {
                            ctx.persist_meta_snapshot(&p);
                        }
                    }

                    if phase == SessionPhase::Idle && error.is_none() {
                        ctx.dispatch_next_queued(session_id).await;
                    }
                }
                AcpWorkerEvent::PermissionRequested {
                    dialog,
                    turn_message_id,
                    responder,
                } => {
                    let req_id = dialog.request_id.clone();
                    let sid = SessionId::from(dialog.session_id.as_str());
                    let inbox_opt = {
                        let mut meta = ctx.meta_store.write();
                        let rt_matches = {
                            let rt_guard =
                                ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                            match turn_message_id.as_deref() {
                                Some(mid) if !mid.is_empty() => {
                                    rt_guard
                                        .get(&sid)
                                        .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                        == Some(mid)
                                }
                                _ => true,
                            }
                        };
                        let Some(entry) = meta.sessions.get_mut(&sid) else {
                            drop(responder);
                            continue;
                        };
                        if !rt_matches
                            || !entry.lifecycle.is_active()
                            || !matches!(
                                entry.phase,
                                SessionPhase::Working | SessionPhase::WaitingInput
                            )
                        {
                            drop(responder);
                            continue;
                        }
                        entry.phase = SessionPhase::WaitingInput;
                        entry.rev = entry.rev.saturating_add(1);
                        ctx.dialog_waiters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(req_id, responder);
                        let ev = meta.toast_engine.register_dialog(dialog.clone(), now);
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.emit(HubPayload::DialogRequested { dialog });
                        if let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.idle_notify.notify_waiters();
                        Some(meta.toast_engine.inbox())
                    };
                    if let Some(inbox) = inbox_opt {
                        ctx.persist_inbox_snapshot(&inbox);
                    }
                }
                AcpWorkerEvent::ElicitationRequested {
                    elicitation,
                    turn_message_id,
                    responder,
                } => {
                    let req_id = elicitation.request_id.clone();
                    let sid = SessionId::from(elicitation.session_id.as_str());
                    let inbox_opt = {
                        let mut meta = ctx.meta_store.write();
                        let rt_matches = {
                            let rt_guard =
                                ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                            match turn_message_id.as_deref() {
                                Some(mid) if !mid.is_empty() => {
                                    rt_guard
                                        .get(&sid)
                                        .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                        == Some(mid)
                                }
                                _ => true,
                            }
                        };
                        let Some(entry) = meta.sessions.get_mut(&sid) else {
                            drop(responder);
                            continue;
                        };
                        if !rt_matches
                            || !entry.lifecycle.is_active()
                            || !matches!(
                                entry.phase,
                                SessionPhase::Working | SessionPhase::WaitingInput
                            )
                        {
                            drop(responder);
                            continue;
                        }
                        entry.phase = SessionPhase::WaitingInput;
                        entry.rev = entry.rev.saturating_add(1);
                        ctx.elicitation_waiters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(req_id, responder);
                        let ev = meta
                            .toast_engine
                            .register_elicitation(elicitation.clone(), now);
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.emit(HubPayload::ElicitationRequested { elicitation });
                        if let Some(summary) = meta.to_summary_lite(&sid) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.idle_notify.notify_waiters();
                        Some(meta.toast_engine.inbox())
                    };
                    if let Some(inbox) = inbox_opt {
                        ctx.persist_inbox_snapshot(&inbox);
                    }
                }
                AcpWorkerEvent::Toast {
                    session_id,
                    severity,
                    title,
                    body,
                } => {
                    let inbox = {
                        let mut meta = ctx.meta_store.write();
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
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
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.idle_notify.notify_waiters();
                        meta.toast_engine.inbox()
                    };
                    ctx.persist_inbox_snapshot(&inbox);
                }
                AcpWorkerEvent::AuthRequired {
                    session_id,
                    message,
                    auth_methods,
                } => {
                    let inbox = {
                        let mut meta = ctx.meta_store.write();
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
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
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.idle_notify.notify_waiters();
                        meta.toast_engine.inbox()
                    };
                    ctx.persist_inbox_snapshot(&inbox);
                }
                AcpWorkerEvent::WorkerExited {
                    session_id,
                    pid,
                    unexpected,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    let replacement_live = ctx
                        .acp_manager()
                        .handle(&session_id)
                        .is_some_and(|h| !h.is_dead() && (pid == 0 || h.pid() != pid));
                    let prompt_driver_active = {
                        let rt_guard =
                            ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                        rt_guard
                            .get(&sid)
                            .and_then(|rt| rt.active_prompt_msg_id.as_ref())
                            .is_some()
                    };
                    let (persisted, inbox) = {
                        let mut meta = ctx.meta_store.write();
                        let had_active_turn = meta.sessions.get(&sid).is_some_and(|e| {
                            matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
                        });
                        let mut dirty = false;
                        if let Some(entry) = meta.sessions.get_mut(&sid)
                            && (pid == 0
                                || entry
                                    .active_worker_pid
                                    .is_some_and(|(cur_pid, _)| cur_pid == pid))
                            && entry.active_worker_pid.take().is_some()
                        {
                            dirty = true;
                        }
                        let should_fail_turn = unexpected
                            && had_active_turn
                            && !replacement_live
                            && !prompt_driver_active;
                        if should_fail_turn {
                            let next_seq = meta.seq.saturating_add(1);
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.phase = SessionPhase::Failed;
                                entry.busy_step = None;
                                entry.started_work_at_ms = None;
                                entry.last_completed_turn_seq = next_seq;
                                entry.rev = entry.rev.saturating_add(1);
                            }
                            cleanup_session_dialogs_and_elicitations(
                                &ctx,
                                &mut meta,
                                &session_id,
                                now,
                            );
                            let tid = meta.alloc_id("tst");
                            let tev = meta.toast_engine.upsert(ToastRecord {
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
                            meta.emit(HubPayload::Toast { event: tev });
                            if let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                                &mut meta,
                                &sid,
                                now,
                            );
                            dirty = true;
                        }
                        if unexpected
                            && !replacement_live
                            && let Some(entry) = meta.sessions.get_mut(&sid)
                            && !entry.bg_tasks.is_empty()
                        {
                            entry.bg_tasks.clear();
                            dirty = true;
                        }
                        if unexpected
                            && !replacement_live
                            && dirty
                            && !should_fail_turn
                            && let Some(summary) = meta.to_summary_lite(&sid)
                        {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.idle_notify.notify_waiters();
                        let persisted = dirty.then(|| {
                            meta.mark_dirty(true);
                            meta.to_persisted_meta_file()
                        });
                        let inbox = should_fail_turn.then(|| meta.toast_engine.inbox());
                        (persisted, inbox)
                    };
                    if let Some(p) = persisted {
                        ctx.persist_meta_snapshot(&p);
                    }
                    if let Some(inb) = inbox {
                        ctx.persist_inbox_snapshot(&inb);
                    }
                }
            }
        }
    });
}

fn spawn_gw_pump(ctx: AppContext, mut rx: mpsc::UnboundedReceiver<GwEvent>) {
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let now = now_ms();
            match ev {
                GwEvent::TurnDelta {
                    session_id,
                    message_id,
                    text_delta,
                    thought_delta,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let mut t_guard = t_arc.lock().await;
                    t_guard.apply_delta(&message_id, &text_delta, thought_delta.as_deref());
                    let removed = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            true
                        } else {
                            meta.emit(HubPayload::TurnDelta {
                                session_id,
                                message_id,
                                text_delta,
                                thought_delta,
                            });
                            false
                        }
                    };
                    drop(t_guard);
                    if removed {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                    }
                }
                GwEvent::StatusUpdated { session_id, status } => {
                    let sid = SessionId::from(session_id.as_str());
                    let mut meta = ctx.meta_store.write();
                    let mut updated = false;
                    if let Some(entry) = meta.sessions.get_mut(&sid) {
                        entry.gw_status = Some(status);
                        updated = true;
                    }
                    if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                GwEvent::BindingUpdated {
                    session_id,
                    binding,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    let snapshot = {
                        let mut guard =
                            ctx.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
                        guard.insert(session_id, binding);
                        guard.clone()
                    };
                    let _ = save_chat_bindings_0600(&ctx.state_dir, &snapshot);
                }
                GwEvent::AnchorUpdated { session_id, anchor } => {
                    let sid = SessionId::from(session_id.as_str());
                    let persisted = {
                        let mut meta = ctx.meta_store.write();
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.external_run_anchor = anchor;
                            meta.mark_dirty(true);
                            Some(meta.to_persisted_meta_file())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = persisted {
                        ctx.persist_meta_snapshot(&p);
                    }
                }
                GwEvent::MessageAppended {
                    session_id,
                    message,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let mut t_guard = t_arc.lock().await;
                    t_guard.fold_message(message.clone());
                    let msg_count = t_guard.messages.len();
                    let removed = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            true
                        } else {
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.message_count = msg_count;
                                if !message.text.is_empty() {
                                    entry.last_message_preview = Some(message.text.clone());
                                }
                            }
                            meta.emit(HubPayload::MessageAppended {
                                session_id,
                                message: message.clone(),
                            });
                            false
                        }
                    };
                    drop(t_guard);
                    if removed {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                    } else {
                        ctx.append_transcript_if_exists(&sid, &[message]).await;
                    }
                }
                GwEvent::TurnCompleted {
                    session_id,
                    message_id,
                    phase,
                    error,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await else {
                        continue;
                    };
                    let t_guard = t_arc.lock().await;
                    let final_msg = t_guard.find_message(&message_id).cloned();
                    let msg_count = t_guard.messages.len();
                    let last_preview = t_guard
                        .messages
                        .iter()
                        .rev()
                        .find(|m| !m.text.is_empty())
                        .map(|m| m.text.clone());

                    let persisted_opt = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            None
                        } else {
                            {
                                let mut rt_guard =
                                    ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(rt) = rt_guard.get_mut(&sid) {
                                    rt.gw_cancel_tx = None;
                                    rt.active_prompt_msg_id = None;
                                }
                            }
                            let next_seq = meta.seq.saturating_add(1);
                            let promoted = if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.phase = phase;
                                entry.started_work_at_ms = None;
                                entry.external_run_anchor = None;
                                entry.updated_at_ms = now;
                                entry.message_count = msg_count;
                                if last_preview.is_some() {
                                    entry.last_message_preview = last_preview;
                                }
                                if phase != SessionPhase::Aborted {
                                    entry.last_completed_turn_seq = next_seq;
                                }
                                entry.rev = entry.rev.saturating_add(1);
                                entry.queued_switch.take()
                            } else {
                                None
                            };
                            if let Some(q) = promoted {
                                apply_promoted_switch(&mut meta, &sid, q, now);
                            }
                            if let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            if phase == SessionPhase::Idle && error.is_none() {
                                let _ = TriageDag::settle_on_turn_completed(&mut meta, &sid, now);
                            } else {
                                let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                                    &mut meta,
                                    &sid,
                                    now,
                                );
                            }
                            meta.mark_dirty(true);
                            meta.idle_notify.notify_waiters();
                            Some(meta.to_persisted_meta_file())
                        }
                    };
                    drop(t_guard);

                    let Some(persisted) = persisted_opt else {
                        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
                        continue;
                    };
                    if let Some(msg) = final_msg {
                        ctx.append_transcript_if_exists(&sid, &[msg]).await;
                    }
                    ctx.persist_meta_snapshot(&persisted);
                    if phase == SessionPhase::Idle && error.is_none() {
                        ctx.dispatch_next_queued(session_id).await;
                    }
                }
                GwEvent::Toast {
                    session_id,
                    severity,
                    title,
                    body,
                } => {
                    let inbox = {
                        let mut meta = ctx.meta_store.write();
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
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
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.idle_notify.notify_waiters();
                        meta.toast_engine.inbox()
                    };
                    ctx.persist_inbox_snapshot(&inbox);
                }
            }
        }
    });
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
    ctx.run_boot_recovery().await;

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
        let cfg = { gw_refresh_ctx.meta_store.read().runtime_config.gemini_web.clone() };
        if cfg.server_url.trim().is_empty() {
            return;
        }
        if let Ok(Ok(fetched)) = tokio::time::timeout(
            Duration::from_secs(2),
            providers::gemini_web::fetch_tasks_models(&cfg),
        )
        .await
            && !fetched.is_empty()
        {
            let mut meta = gw_refresh_ctx.meta_store.write();
            meta.catalog_slices.gemini_web = fetched;
            meta.models = meta
                .catalog_slices
                .merge_sorted(&meta.runtime_config.model_effort);
            let (models, pinned_model_ids) = (meta.models.clone(), meta.pinned_model_ids.clone());
            meta.emit(HubPayload::CatalogUpdated {
                models,
                pinned_model_ids,
            });
        }
    });

    let mut _lock: Option<InstanceLock> = None;
    let mut hub_listeners: Vec<PeerCredUnixListener> = Vec::new();
    let mut peers_listeners: Vec<PeerCredUnixListener> = Vec::new();
    let mut tcp_listeners: Vec<TailscaleWhoisTcpListener> = Vec::new();

    if systemd_managed {
        for std_unix in inherited.unix {
            match classify_systemd_unix_listener(&std_unix)? {
                SystemdUnixKind::OperatorHub => {
                    hub_listeners.push(PeerCredUnixListener::from_std(std_unix)?);
                }
                SystemdUnixKind::AgentPeers => {
                    peers_listeners.push(PeerCredUnixListener::from_std(std_unix)?);
                }
            }
        }
        for std_tcp in inherited.tcp {
            tcp_listeners.push(TailscaleWhoisTcpListener::from_std(std_tcp)?);
        }
    } else {
        let standalone = bind_standalone_uds(&paths)?;
        _lock = Some(standalone.lock);
        hub_listeners.push(PeerCredUnixListener::from_std(standalone.hub_listener)?);
        peers_listeners.push(PeerCredUnixListener::from_std(standalone.peers_listener)?);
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
            let tokio_tcp = TcpListener::bind(parsed).await?;
            tcp_listeners.push(TailscaleWhoisTcpListener::from_tokio(tokio_tcp));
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
    for listener in hub_listeners {
        let app = build_operator_unix_router(ctx.clone());
        let mut rx = ctx.shutdown_tx.subscribe();
        handles.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
        }));
    }
    for listener in peers_listeners {
        let app = build_agent_peers_router(ctx.clone());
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
        let app = build_remote_tcp_router(ctx.clone());
        let mut rx = ctx.shutdown_tx.subscribe();
        handles.push(tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<TailscalePeerInfo>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
        }));
    }

    shutdown_servers_and_flush(&ctx, handles).await;
    Ok(())
}

pub async fn shutdown_servers_and_flush(
    ctx: &AppContext,
    mut handles: Vec<tokio::task::JoinHandle<()>>,
) {
    let join_res = tokio::time::timeout(Duration::from_secs(2), async {
        for h in &mut handles {
            let _ = h.await;
        }
    })
    .await;
    if join_res.is_err() {
        for h in &handles {
            h.abort();
        }
    }
    ctx.acp_manager().close_all().await;
    let persisted = { ctx.meta_store.read().to_persisted_meta_file() };
    ctx.persist_meta_snapshot(&persisted);
    maybe_unlink_sockets(&ctx.sock_path, &ctx.peers_sock_path, ctx.systemd_managed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{
        BtwTab, EffortLevel, ElicitationRequest, PermissionMode, SessionDetailEnvelope,
        SessionSummaryLite,
    };
    use agy_protocol::triage::TriageBucket;
    use agy_protocol::wire::{
        BootstrapResponse, BtwActionRequest, LaunchCwdAction, PeerSessionView,
    };
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct MockTailscale {
        login: Option<String>,
        whois_override: std::sync::RwLock<Option<Result<String, String>>>,
    }

    impl MockTailscale {
        fn new(login: Option<&str>) -> Self {
            Self {
                login: login.map(str::to_string),
                whois_override: std::sync::RwLock::new(None),
            }
        }
    }

    impl TailscaleStatusProvider for MockTailscale {
        fn fetch_self_login(
            &self,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
            let login = self.login.clone();
            Box::pin(async move { login.ok_or_else(|| "tailscale unavailable".into()) })
        }

        fn whois_login(
            &self,
            _peer_addr: SocketAddr,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
            let ov = self.whois_override.read().unwrap().clone();
            let login = self.login.clone();
            Box::pin(async move {
                match ov {
                    Some(res) => res,
                    None => login.ok_or_else(|| "whois unavailable".into()),
                }
            })
        }
    }

    fn temp_paths(tag: &str) -> AgyHubPaths {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "agy-hub-test-{tag}-{}-{}-{seq}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&root);
        let runtime_dir = root.join("rt");
        let state_dir = root.join("st");
        let _ = fs::create_dir_all(&runtime_dir);
        let _ = fs::create_dir_all(&state_dir);
        AgyHubPaths {
            sock_path: runtime_dir.join("hub.sock"),
            peers_sock_path: runtime_dir.join("peers.sock"),
            lock_path: state_dir.join("hub.lock"),
            meta_path: state_dir.join("hub_meta.json"),
            inbox_path: state_dir.join("toast_inbox.jsonl"),
            peer_hmac_key_path: state_dir.join("peer-hmac.key"),
            worktrees_dir: state_dir.join("worktrees"),
            runtime_dir,
            state_dir,
        }
    }

    async fn http_req_tcp(
        addr: SocketAddr,
        method: &str,
        path: &str,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, String) {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body_str = body.unwrap_or("");
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
        if body.is_some() {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body_str.len()
            ));
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        req.push_str(body_str);
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        let raw = String::from_utf8_lossy(&resp).into_owned();
        let (head, body_part) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let code = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, body_part.to_string())
    }

    async fn http_req_uds(
        sock_path: &Path,
        method: &str,
        path: &str,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, String) {
        let mut s = UnixStream::connect(sock_path).await.unwrap();
        let body_str = body.unwrap_or("");
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
        if body.is_some() {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body_str.len()
            ));
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        req.push_str(body_str);
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        let raw = String::from_utf8_lossy(&resp).into_owned();
        let (head, body_part) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let code = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, body_part.to_string())
    }

    async fn spawn_remote_tcp(ctx: AppContext) -> SocketAddr {
        let std_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_l.local_addr().unwrap();
        let listener = TailscaleWhoisTcpListener::from_std(std_l).unwrap();
        let app = build_remote_tcp_router(ctx);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<TailscalePeerInfo>(),
            )
            .await;
        });
        addr
    }

    async fn spawn_operator_tcp(ctx: AppContext) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_operator_unix_router(ctx);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    #[tokio::test]
    async fn uds_200_and_tcp_auth_matrix() {
        let paths = temp_paths("auth");
        let standalone = bind_standalone_uds(&paths).unwrap();
        let hub_listener = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
        let peers_listener = PeerCredUnixListener::from_std(standalone.peers_listener).unwrap();
        let ctx_ok = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let hub_app = build_operator_unix_router(ctx_ok.clone());
        let peers_app = build_agent_peers_router(ctx_ok.clone());
        tokio::spawn(async move {
            let _ = axum::serve(hub_listener, hub_app).await;
        });
        tokio::spawn(async move {
            let _ = axum::serve(peers_listener, peers_app).await;
        });

        let (ucode, _) = http_req_uds(&paths.sock_path, "GET", "/v1/health", None, &[]).await;
        assert_eq!(ucode, 200);

        // Agent peers socket rejects missing token (401), allows valid token (200).
        let (pcode_no_tok, _) =
            http_req_uds(&paths.peers_sock_path, "GET", "/v1/health", None, &[]).await;
        assert_eq!(pcode_no_tok, 401);

        let tok = ctx_ok
            .peer_signer
            .mint(&PeerTokenClaims {
                sid: SessionId::from("operator-cli"),
                acp_sid: None,
                scope: PeerScope::PeerRead,
                iat_ms: now_ms(),
            })
            .unwrap();
        let auth_hdr = format!("Bearer {tok}");
        let (pcode_ok, _) = http_req_uds(
            &paths.peers_sock_path,
            "GET",
            "/v1/health",
            None,
            &[("Authorization", &auth_hdr)],
        )
        .await;
        assert_eq!(pcode_ok, 200);

        let addr = spawn_remote_tcp(ctx_ok).await;
        assert_eq!(http_req_tcp(addr, "GET", "/v1/health", None, &[]).await.0, 403);
        assert_eq!(
            http_req_tcp(
                addr,
                "GET",
                "/v1/health",
                None,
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
            http_req_tcp(
                addr,
                "GET",
                "/v1/health",
                None,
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
            http_req_tcp(
                addr,
                "GET",
                "/v1/health",
                None,
                &[("Tailscale-User-Login", "evil@example.com")],
            )
            .await
            .0,
            403
        );
        assert_eq!(
            http_req_tcp(
                addr,
                "GET",
                "/v1/health",
                None,
                &[("Tailscale-User-Login", "owner@example.com")],
            )
            .await
            .0,
            200
        );

        let paths_503 = temp_paths("auth503");
        let ctx_503 = AppContext::new(
            &paths_503,
            Arc::new(MockTailscale::new(None)),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr_503 = spawn_remote_tcp(ctx_503).await;
        assert_eq!(
            http_req_tcp(
                addr_503,
                "GET",
                "/v1/health",
                None,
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_remote_tcp(ctx.clone()).await;
        let epoch = ctx.meta_store.read().hub_epoch;

        {
            let mut meta = ctx.meta_store.write();
            for i in 1..=3 {
                meta.emit(HubPayload::SessionRemoved {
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
            let mut meta = ctx.meta_store.write();
            for i in 0..(store::meta_store::MAX_REPLAY_EVENTS + 44) {
                meta.emit(HubPayload::SessionRemoved {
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_remote_tcp(ctx.clone()).await;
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
            http_req_tcp(addr, "POST", &d_path, Some(r#"{"choice":"approve"}"#), &hdrs),
            http_req_tcp(addr, "POST", &t_path, Some(r#"{"action_id":"opt_1"}"#), &hdrs),
        );
        let mut codes = [r1.0, r2.0];
        codes.sort();
        assert_eq!(codes, [200, 409]);

        let (_, body) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(r#"{"cwd":"/tmp","title":"S1"}"#),
            &hdrs,
        )
        .await;
        let created: SessionSummaryLite = serde_json::from_str(&body).unwrap();
        let (acode, abody) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/archive", created.id),
            Some("{}"),
            &hdrs,
        )
        .await;
        assert_eq!(acode, 200);
        let archived: SessionSummaryLite = serde_json::from_str(&abody).unwrap();
        assert!(archived.lifecycle.is_archived());
        assert_eq!(archived.lifecycle.slot_number(), None);

        let (_, boot_json) = http_req_tcp(addr, "GET", "/v1/bootstrap", None, &hdrs).await;
        let boot: BootstrapResponse = serde_json::from_str(&boot_json).unwrap();
        let undo_toast = boot
            .active_toasts
            .iter()
            .find(|t| t.id.starts_with("undo:"))
            .unwrap();
        let tok = undo_toast.actions[0].undo_token.as_deref().unwrap();
        let (ucode, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/toasts/{}/action", undo_toast.id),
            Some(&format!(r#"{{"action_id":"undo","undo_token":"{tok}"}}"#)),
            &hdrs,
        )
        .await;
        assert_eq!(ucode, 200);
        assert!(
            ctx.meta_store.read().sessions[&created.id]
                .lifecycle
                .is_active()
        );
    }

    #[tokio::test]
    async fn model_force_interrupt_cas_queued_promotion_and_cas_delete() {
        let paths = temp_paths("model");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(PathBuf::new());
        let addr = spawn_remote_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
        let empty_s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
        let (_, b2) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
        let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

        // POST /v1/sessions/{id}/activate is removed (R3) -> 404.
        let (act_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/activate", s2.id),
            Some("{}"),
            &hdrs,
        )
        .await;
        assert_eq!(act_code, 404);
        assert!(ctx.meta_store.read().sessions.contains_key(&empty_s1.id));

        // CAS DELETE with wrong expected_rev -> 409; right expected_rev & only_if_empty -> 200.
        let (stale_del, _) = http_req_tcp(
            addr,
            "DELETE",
            &format!("/v1/sessions/{}?expected_rev=999&only_if_empty=true", empty_s1.id),
            None,
            &hdrs,
        )
        .await;
        assert_eq!(stale_del, 409);

        let (ok_del, _) = http_req_tcp(
            addr,
            "DELETE",
            &format!(
                "/v1/sessions/{}?expected_rev={}&only_if_empty=true",
                empty_s1.id, empty_s1.rev
            ),
            None,
            &hdrs,
        )
        .await;
        assert_eq!(ok_del, 200);

        let (p_code, p_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", s2.id),
            Some(r#"{"text":"hi"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 202);
        let p_val: serde_json::Value = serde_json::from_str(&p_body).unwrap();
        let cur_seq = p_val["seq"].as_u64().unwrap();

        // DELETE with only_if_empty=true on non-empty/working s2 -> 409.
        let (non_empty_del, _) = http_req_tcp(
            addr,
            "DELETE",
            &format!("/v1/sessions/{}?only_if_empty=true", s2.id),
            None,
            &hdrs,
        )
        .await;
        assert_eq!(non_empty_del, 409);

        let (q_code, q_body) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", s2.id),
            Some(r#"{"model_id":"gemini-helium","desired_effort":"high"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(q_code, 200);
        assert!(
            serde_json::from_str::<SessionSummaryLite>(&q_body)
                .unwrap()
                .queued_switch
                .is_some()
        );

        let (stale_code, _) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", s2.id),
            Some(&format!(
                r#"{{"model_id":"gemini-helium","desired_effort":"low","force_interrupt_expected_seq":{}}}"#,
                cur_seq.saturating_sub(1)
            )),
            &hdrs,
        )
        .await;
        assert_eq!(stale_code, 409);

        tokio::time::sleep(Duration::from_millis(160)).await;
        {
            let meta = ctx.meta_store.read();
            let after = &meta.sessions[&s2.id];
            assert_eq!(after.phase, SessionPhase::Idle);
            assert_eq!(after.model_id, "gemini-helium");
            assert!(after.queued_switch.is_none());
        }

        let (p2_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", s2.id),
            Some(r#"{"text":"second"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(p2_code, 202);
        let latest_seq = ctx.meta_store.read().seq;
        let (f_code, f_body) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", s2.id),
            Some(&format!(
                r#"{{"model_id":"gemini-pro-orchestrator-neon","desired_effort":"medium","force_interrupt_expected_seq":{latest_seq}}}"#
            )),
            &hdrs,
        )
        .await;
        assert_eq!(f_code, 200);
        let f_sess: SessionSummaryLite = serde_json::from_str(&f_body).unwrap();
        assert_eq!(f_sess.phase, SessionPhase::Aborted);
        assert_eq!(f_sess.model_id, "gemini-pro-orchestrator-neon");

        // Image-only prompt with empty text labels both title and user message.
        let (_, b3) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
        let s3: SessionSummaryLite = serde_json::from_str(&b3).unwrap();
        let (img_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", s3.id),
            Some(r#"{"text":"","attachments":[{"filename":"shot.png","mime_type":"image/png","base64_data":"iVBORw0KGgo="}]}"#),
            &hdrs,
        )
        .await;
        assert_eq!(img_code, 202);
        {
            let meta = ctx.meta_store.read();
            assert_eq!(meta.sessions[&s3.id].title, "[attached: shot.png]");
        }
        let msgs = ctx.transcript_store.snapshot_messages(&s3.id).await.unwrap();
        assert_eq!(msgs[0].text, "[attached: shot.png]");
    }

    #[tokio::test]
    async fn idle_drain_blocked_by_undo_and_sse_then_preserves_systemd_socket() {
        let paths = temp_paths("idle");
        fs::write(&paths.sock_path, b"placeholder").unwrap();
        fs::write(&paths.peers_sock_path, b"placeholder").unwrap();
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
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
            let mut meta = ctx.meta_store.write();
            assert_eq!(
                meta.toast_engine
                    .resolve_toast_action(&toast_id, "undo", Some(&undo_token), now_ms())
                    .0,
                agy_protocol::session::CasOutcome::Applied
            );
            meta.idle_notify.notify_waiters();
        }
        tokio::time::sleep(Duration::from_millis(140)).await;
        assert!(!drained.load(Ordering::SeqCst));

        ctx.active_sse_clients.fetch_sub(1, Ordering::SeqCst);
        ctx.meta_store.read().idle_notify.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .unwrap()
            .unwrap();
        assert!(drained.load(Ordering::SeqCst));

        maybe_unlink_sockets(&ctx.sock_path, &ctx.peers_sock_path, ctx.systemd_managed);
        assert!(ctx.sock_path.exists());
        assert!(ctx.peers_sock_path.exists());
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_remote_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let (_, s_body) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&format!(r#"{{"cwd":"{}"}}"#, ws.display())),
            &hdrs,
        )
        .await;
        let created: SessionSummaryLite = serde_json::from_str(&s_body).unwrap();

        let (p_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", created.id),
            Some(r#"{"text":"audit files"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 202);

        let mut perm_toast_id = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let meta = ctx.meta_store.read();
            if let Some(t) = meta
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

        let (acode, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/toasts/{tid}/action"),
            Some(r#"{"action_id":"opt_0"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(acode, 200);

        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if ctx.meta_store.read().sessions[&created.id].phase == SessionPhase::Idle {
                break;
            }
        }
        let (d_code, d_raw) =
            http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", created.id), None, &hdrs).await;
        assert_eq!(d_code, 200);
        let detail: SessionDetailEnvelope = serde_json::from_str(&d_raw).unwrap();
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        let addr = spawn_remote_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut raw_req = b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nTailscale-User-Login: owner@example.com\r\nTailscale-User-Login: ".to_vec();
        raw_req.extend_from_slice(&[0xff, 0xfe]);
        raw_req.extend_from_slice(b"\r\n\r\n");
        s.write_all(&raw_req).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 403"));

        let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
        let sess: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
        let (l_code, l_body) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", sess.id),
            Some(r#"{"locked":true}"#),
            &hdrs,
        )
        .await;
        assert_eq!(l_code, 200, "lock body: {l_body}");
        let locked_sess: SessionSummaryLite = serde_json::from_str(&l_body).unwrap();
        assert_eq!(locked_sess.model_locked_by.as_deref(), Some("user"));

        let (b_code, _) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", sess.id),
            Some(r#"{"model_id":"gemini-pro-orchestrator-neon"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(b_code, 409);

        let _dlg = ctx
            .seed_dialog(
                sess.id.as_str(),
                "Perm",
                "Run?",
                vec!["Allow".into(), "Deny".into()],
            )
            .await;
        assert_eq!(ctx.meta_store.read().toast_engine.pending_dialogs_count(), 1);
        let (c_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/cancel", sess.id),
            Some("{}"),
            &hdrs,
        )
        .await;
        assert_eq!(c_code, 200);
        assert_eq!(ctx.meta_store.read().toast_engine.pending_dialogs_count(), 0);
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(mock_py);
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (st_c, body_c) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c, 201);
        let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
        let sid = created.id.clone();

        let (st_p1, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/prompt"),
            Some(r#"{"text":"first turn"}"#),
            &[],
        )
        .await;
        assert_eq!(st_p1, 202);

        let mut req_id = None;
        for _ in 0..60 {
            let elics = ctx.meta_store.read().toast_engine.pending_elicitations();
            if let Some(e) = elics.first() {
                req_id = Some(e.request_id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let req_id = req_id.expect("elicitation/create should arrive");

        let (st_p2, body_p2) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/prompt"),
            Some(r#"{"text":"second turn","delivery":"immediate_or_queue"}"#),
            &[],
        )
        .await;
        assert_eq!(st_p2, 202);
        let p2_val: serde_json::Value = serde_json::from_str(&body_p2).unwrap();
        assert_eq!(p2_val["queued"], true);

        let (st_bad, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(r#"{"action":"accept","values":{}}"#),
            &[],
        )
        .await;
        assert_eq!(st_bad, 400);

        let (st_ok, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(r#"{"action":"accept","values":{"name":"alice"}}"#),
            &[],
        )
        .await;
        assert_eq!(st_ok, 200);
        let (st_dup, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/elicitations/{req_id}/reply"),
            Some(r#"{"action":"decline","values":{}}"#),
            &[],
        )
        .await;
        assert_eq!(st_dup, 409);

        let mut t1 = String::new();
        let mut t2 = String::new();
        for _ in 0..80 {
            let msgs = ctx.transcript_store.snapshot_messages(&sid).await.unwrap();
            for m in msgs {
                if m.text.contains("t1-pid=") {
                    t1 = m.text.clone();
                }
                if m.text.contains("t2-pid=") {
                    t2 = m.text;
                }
            }
            if !t1.is_empty() && !t2.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(t1.contains("ans=accept"), "got t1={t1}");
        let pid1 = t1.split("t1-pid=").nth(1).unwrap().split('-').next().unwrap();
        let pid2 = t2.split("t2-pid=").nth(1).unwrap();
        assert_eq!(pid1, pid2, "Turn 2 must run on same persistent PID");
        ctx.acp_manager().close_all().await;
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn single_writer_config_btw_promote_rename_delete_and_workspaces() {
        let paths = temp_paths("w3-cfg");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx).await;

        let (st_cfg, _) = http_req_tcp(addr, "GET", "/v1/config", None, &[]).await;
        assert_eq!(st_cfg, 200);

        let (st_c, body_c) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "old" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c, 201);
        let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
        let sid = created.id.clone();

        let (st_r, body_r) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/rename"),
            Some(r#"{"title":"renamed"}"#),
            &[],
        )
        .await;
        assert_eq!(st_r, 200);
        let renamed: SessionSummaryLite = serde_json::from_str(&body_r).unwrap();
        assert_eq!(renamed.title, "renamed");

        let (st_btw, body_btw) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/btw"),
            Some(r#"{"action":"promote_tab","tab_id":"btw-1"}"#),
            &[],
        )
        .await;
        assert_eq!(st_btw, 200);
        let btw_val: serde_json::Value = serde_json::from_str(&body_btw).unwrap();
        let child_id = btw_val["promoted_session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(btw_val["promoted_session"]["parent_id"], sid.as_str());
        assert_eq!(btw_val["promoted_session"]["touched"], true);

        let (st_ws, body_ws) = http_req_tcp(
            addr,
            "POST",
            "/v1/workspaces",
            Some(r#"{"action":"save","name":"main"}"#),
            &[],
        )
        .await;
        assert_eq!(st_ws, 200);
        let ws_val: serde_json::Value = serde_json::from_str(&body_ws).unwrap();
        assert!(ws_val["saved_sessions"].as_u64().unwrap() >= 2);

        let (st_d, _) = http_req_tcp(addr, "DELETE", &format!("/v1/sessions/{child_id}"), None, &[]).await;
        assert_eq!(st_d, 200);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn df14_update_config_rejects_non_loopback_url_with_400() {
        let paths = temp_paths("df14");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx).await;

        let mut cfg = PiAgyConfig::default();
        cfg.gemini_web.server_url = "http://100.64.0.9:8787".into();
        let (st, _) = http_req_tcp(
            addr,
            "POST",
            "/v1/config",
            Some(&serde_json::to_string(&cfg).unwrap()),
            &[],
        )
        .await;
        assert_eq!(st, 400);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn df10_failed_or_aborted_session_halts_queued_prompt_drain() {
        let paths = temp_paths("df10");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (st_c, body_c) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c, 201);
        let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
        let sid = created.id.clone();

        {
            let mut rt_guard = ctx.session_runtime.lock().unwrap();
            rt_guard.entry(sid.clone()).or_default().queued_prompts.push_back(AcpPromptJob {
                message_id: "m-queued".into(),
                text: "should stay queued".into(),
                attachments: Vec::new(),
                is_compact: false,
            });
        }
        {
            let mut meta = ctx.meta_store.write();
            meta.sessions.get_mut(&sid).unwrap().phase = SessionPhase::Failed;
        }
        ctx.dispatch_next_queued(sid.0.clone()).await;
        assert_eq!(
            ctx.session_runtime.lock().unwrap()[&sid].queued_prompts.len(),
            1
        );

        {
            let mut meta = ctx.meta_store.write();
            meta.sessions.get_mut(&sid).unwrap().phase = SessionPhase::Aborted;
        }
        ctx.dispatch_next_queued(sid.0.clone()).await;
        assert_eq!(
            ctx.session_runtime.lock().unwrap()[&sid].queued_prompts.len(),
            1
        );
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn unarchive_restores_lifecycle_btw_abort_and_agy_commands() {
        let paths = temp_paths("b1");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (st_c, body_c) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c, 201);
        let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
        let sid = created.id.clone();

        let (st_arch, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/archive"),
            Some("{}"),
            &[],
        )
        .await;
        assert_eq!(st_arch, 200);
        assert!(ctx.meta_store.read().sessions[&sid].lifecycle.is_archived());

        let (st_un, body_un) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/unarchive"),
            Some("{}"),
            &[],
        )
        .await;
        assert_eq!(st_un, 200);
        let unarchived: SessionSummaryLite = serde_json::from_str(&body_un).unwrap();
        assert!(unarchived.lifecycle.is_active());
        assert!(unarchived.lifecycle.slot_number().is_some());

        let tab_id = "btw-1".to_string();
        {
            let mut meta = ctx.meta_store.write();
            let entry = meta.sessions.get_mut(&sid).unwrap();
            entry.btw_tabs[0].working = true;
            entry.btw_tabs[0].queued_prompts.push("queued-1".into());
        }
        let (st_b, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{sid}/btw"),
            Some(&serde_json::json!({ "action": "abort_tab", "tab_id": tab_id }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_b, 200);
        {
            let meta = ctx.meta_store.read();
            let tab = &meta.sessions[&sid].btw_tabs[0];
            assert!(!tab.working);
            assert!(tab.queued_prompts.is_empty());
        }

        for req in [
            agy_protocol::wire::AgyCommandRequest::GwReload,
            agy_protocol::wire::AgyCommandRequest::GwSave,
            agy_protocol::wire::AgyCommandRequest::MemoryStatus,
            agy_protocol::wire::AgyCommandRequest::MemorySync,
            agy_protocol::wire::AgyCommandRequest::RotatePeerKey,
            agy_protocol::wire::AgyCommandRequest::ReloadConfig,
        ] {
            let (st_cmd, body_cmd) = http_req_tcp(
                addr,
                "POST",
                "/v1/agy/command",
                Some(&serde_json::to_string(&req).unwrap()),
                &[],
            )
            .await;
            assert_eq!(st_cmd, 200, "cmd failed: {body_cmd}");
            let v: serde_json::Value = serde_json::from_str(&body_cmd).unwrap();
            assert!(v["message"].as_str().is_some_and(|m| !m.is_empty()));
        }
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn persistence_reloads_sessions_catalog_pins_resets_working_acp_to_failed_and_recovers_corrupt() {
        let paths = temp_paths("b1b-persist");
        ensure_dir_0700(&paths.state_dir).unwrap();
        fs::write(paths.state_dir.join("sessions-meta.json"), "{not-valid-json").unwrap();
        fs::write(paths.state_dir.join("catalog.json"), "{broken").unwrap();
        fs::write(paths.state_dir.join("pinned_models.json"), "not-an-array").unwrap();

        let ctx_rec = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        {
            let meta = ctx_rec.meta_store.read();
            assert!(meta.sessions.is_empty());
            assert!(meta.pinned_model_ids.is_empty());
            assert!(!meta.models.is_empty());
        }
        drop(ctx_rec);

        let ctx1 = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr1 = spawn_operator_tcp(ctx1.clone()).await;

        let cwd = paths.state_dir.display().to_string();
        let (st_c, created) = http_req_tcp(
            addr1,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd, "title": "Persisted Chat" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c, 201);
        let s1: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        let (st_pin, _) = http_req_tcp(
            addr1,
            "PUT",
            "/v1/catalog/pins/claude-opus-4.6",
            Some("{}"),
            &[],
        )
        .await;
        assert_eq!(st_pin, 200);

        let msg = ChatMessage {
            id: "msg-kept".into(),
            role: MessageRole::User,
            text: "survive restart".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: Vec::new(),
            is_recovered: false,
        };
        ctx1.transcript_store
            .append_messages(&s1.id, &[msg])
            .await
            .unwrap();

        let persisted = {
            let mut meta = ctx1.meta_store.write();
            let custom_model = ModelEntry {
                id: "acp-persisted-model".into(),
                name: "ACP Persisted".into(),
                provider: ProviderKind::AntigravityAcp,
                ..Default::default()
            };
            meta.catalog_slices.antigravity.push(custom_model);
            let agy_snap = meta.catalog_slices.antigravity.clone();
            let entry = meta.sessions.get_mut(&s1.id).unwrap();
            entry.phase = SessionPhase::Working;
            entry.queued_switch = Some(QueuedModelSwitch {
                model_id: "claude-opus-4.6".into(),
                desired_effort: EffortLevel::High,
                effective_effort: EffortLevel::High,
                expected_seq: 1,
            });
            entry.message_count = 1;
            entry.touched = true;
            let p = meta.to_persisted_meta_file();
            drop(meta);
            ctx1.persist_catalog_snapshot(&agy_snap);
            p
        };
        ctx1.persist_meta_snapshot(&persisted);

        #[cfg(unix)]
        {
            for name in ["sessions-meta.json", "catalog.json", "pinned_models.json"] {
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
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr2 = spawn_operator_tcp(ctx2.clone()).await;
        {
            let meta = ctx2.meta_store.read();
            assert_eq!(meta.pinned_model_ids, vec!["claude-opus-4.6".to_string()]);
            assert!(meta.models.iter().any(|m| m.id == "acp-persisted-model"));
            let entry = meta.sessions.get(&s1.id).expect("session reloaded");
            assert_eq!(entry.phase, SessionPhase::Failed);
            assert!(entry.last_completed_turn_seq > entry.last_read_seq);
            assert!(entry.queued_switch.is_none());
        }
        let msgs = ctx2.transcript_store.snapshot_messages(&s1.id).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "survive restart");

        let (st_c2, created2) = http_req_tcp(
            addr2,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd, "title": "Next Chat" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_c2, 201);
        let s2: SessionSummaryLite = serde_json::from_str(&created2).unwrap();
        assert_ne!(s2.id, s1.id);
        assert!(s2.lifecycle.slot_number() > s1.lifecycle.slot_number());
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn acp_send_prompt_error_transitions_to_failed_and_aborts_pending_inputs() {
        let paths = temp_paths("b1b-acp-err");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();
        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd }).to_string()),
            &[],
        )
        .await;
        let s: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        let dialog = ctx
            .seed_dialog(
                s.id.as_str(),
                "Confirm",
                "Proceed?",
                vec!["Allow".into(), "Deny".into()],
            )
            .await;
        let elic_id = "elic-b1b".to_string();
        let (etx, _erx) = oneshot::channel();
        ctx.elicitation_waiters
            .lock()
            .unwrap()
            .insert(elic_id.clone(), etx);
        {
            let mut meta = ctx.meta_store.write();
            meta.toast_engine.register_elicitation(
                ElicitationRequest {
                    request_id: elic_id.clone(),
                    session_id: s.id.0.clone(),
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
            let entry = meta.sessions.get_mut(&s.id).unwrap();
            entry.phase = SessionPhase::Working;
        }
        ctx.session_runtime
            .lock()
            .unwrap()
            .entry(s.id.clone())
            .or_default()
            .active_prompt_msg_id = Some("asst-err-1".into());
        ctx.transcript_store
            .append_messages(
                &s.id,
                &[ChatMessage {
                    id: "asst-err-1".into(),
                    role: MessageRole::Assistant,
                    text: String::new(),
                    thought: None,
                    created_at_ms: now_ms(),
                    tool_calls: Vec::new(),
                    is_recovered: false,
                }],
            )
            .await
            .unwrap();

        handle_acp_send_prompt_error(
            ctx.clone(),
            s.id.clone(),
            "asst-stale".into(),
            "stale error".into(),
        )
        .await;

        {
            let meta = ctx.meta_store.read();
            assert_eq!(meta.sessions[&s.id].phase, SessionPhase::Working);
            assert!(ctx.elicitation_waiters.lock().unwrap().contains_key(&elic_id));
            assert_eq!(meta.toast_engine.pending_dialogs_count(), 1);
            assert_eq!(meta.toast_engine.pending_elicitations_count(), 1);
        }

        handle_acp_send_prompt_error(
            ctx.clone(),
            s.id.clone(),
            "asst-err-1".into(),
            "binary exited 127".into(),
        )
        .await;

        {
            let meta = ctx.meta_store.read();
            assert_eq!(meta.sessions[&s.id].phase, SessionPhase::Failed);
            assert!(!ctx.dialog_waiters.lock().unwrap().contains_key(&dialog.request_id));
            assert!(!ctx.elicitation_waiters.lock().unwrap().contains_key(&elic_id));
            assert_eq!(meta.toast_engine.pending_dialogs_count(), 0);
            assert_eq!(meta.toast_engine.pending_elicitations_count(), 0);
            assert!(
                meta.toast_engine
                    .inbox()
                    .iter()
                    .any(|t| t.severity == ToastSeverity::Error
                        && t.body.contains("binary exited 127"))
            );
        }
        let msgs = ctx.transcript_store.snapshot_messages(&s.id).await.unwrap();
        let msg = msgs.iter().find(|m| m.id == "asst-err-1").unwrap();
        assert_eq!(msg.text, "ACP worker error: binary exited 127");
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn warn_missing_acp_bin_emits_diagnostic_and_warning_toast_only_when_enabled() {
        let paths = temp_paths("b1b-warn-bin");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        assert!(!ctx.warn_missing_acp_bin);
        ctx.warn_missing_acp_bin = true;
        ctx.acp_bin_override = Some(PathBuf::new());

        let addr = spawn_operator_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();
        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd }).to_string()),
            &[],
        )
        .await;
        let s: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        let (st_p, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", s.id),
            Some(r#"{"text":"hello"}"#),
            &[],
        )
        .await;
        assert_eq!(st_p, 202);

        let msgs = ctx.transcript_store.snapshot_messages(&s.id).await.unwrap();
        assert!(msgs.iter().any(|m| {
            m.role == MessageRole::Assistant
                && m.text == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy."
        }));
        assert!(
            ctx.meta_store
                .read()
                .toast_engine
                .inbox()
                .iter()
                .any(|t| t.severity == ToastSeverity::Warning
                    && t.body
                        == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy.")
        );
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn create_session_fork_validates_parent_and_clones_state_with_fresh_btw() {
        let paths = temp_paths("b1b-fork");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let addr = spawn_operator_tcp(ctx.clone()).await;
        let cwd = paths.state_dir.display().to_string();

        let (st_missing, _) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd, "parent_id": "sess-does-not-exist" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_missing, 404);

        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd, "title": "Origin", "model_id": "gemini-helium" }).to_string()),
            &[],
        )
        .await;
        let parent: SessionSummaryLite = serde_json::from_str(&created).unwrap();
        {
            let mut meta = ctx.meta_store.write();
            let entry = meta.sessions.get_mut(&parent.id).unwrap();
            entry.desired_effort = EffortLevel::High;
            entry.effective_effort = EffortLevel::High;
            entry.mode = PermissionMode::Auto;
            entry.message_count = 1;
            entry.touched = true;
            entry.btw_tabs.push(BtwTab {
                id: "btw-2".into(),
                index: 2,
                model_name: "Claude Opus 4.6".into(),
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            });
        }
        ctx.transcript_store
            .append_messages(
                &parent.id,
                &[ChatMessage {
                    id: "m1".into(),
                    role: MessageRole::User,
                    text: "seed prompt".into(),
                    thought: None,
                    created_at_ms: 10,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                }],
            )
            .await
            .unwrap();

        let (st_fork, fork_body) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": cwd, "parent_id": parent.id }).to_string()),
            &[],
        )
        .await;
        assert_eq!(st_fork, 201);
        let fork: SessionSummaryLite = serde_json::from_str(&fork_body).unwrap();
        assert_eq!(fork.title, "Origin (fork)");
        assert_eq!(fork.model_id, "gemini-helium");
        assert_eq!(fork.desired_effort, EffortLevel::High);
        assert_eq!(fork.effective_effort, EffortLevel::High);
        assert_eq!(fork.mode, PermissionMode::Auto);
        assert_eq!(fork.message_count, 1);
        assert!(fork.touched);

        let fmsgs = ctx.transcript_store.snapshot_messages(&fork.id).await.unwrap();
        assert_eq!(fmsgs.len(), 1);
        assert_eq!(fmsgs[0].text, "seed prompt");
        let meta = ctx.meta_store.read();
        assert_eq!(meta.sessions[&fork.id].btw_tabs.len(), 1);
        assert_eq!(meta.sessions[&fork.id].btw_tabs[0].id, "btw-1");
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn corrupt_reload_preserves_last_good_slices_and_redacts_secrets() {
        let paths = temp_paths("rf1");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let models_path = agent.join("models.json");
        fs::write(
            &models_path,
            r#"{"providers":{"opencode-free":{"apiKey":"sk-super-secret-rf1","models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true}]}}}"#,
        )
        .unwrap();
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.agent_dir = agent;
        assert!(ctx.reload_disk_slices_into_meta().0);
        assert!(
            ctx.meta_store
                .read()
                .models
                .iter()
                .any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free")
        );

        fs::write(&models_path, r#"{"providers": "sk-super-secret-rf1-broken""#).unwrap();
        ctx.disk_cache.invalidate_all();
        let _ = ctx.reload_disk_slices_into_meta();
        let meta = ctx.meta_store.read();
        assert!(
            meta.models
                .iter()
                .any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free")
        );
        assert!(!format!("{:?}", meta.models).contains("sk-super-secret-rf1"));
        assert!(!format!("{:?}", meta.toast_engine).contains("sk-super-secret-rf1"));
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn catalog_slices_isolate_refreshes_and_do_not_resurrect_deleted_external_providers() {
        let paths = temp_paths("rf2");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let models_path = agent.join("models.json");
        fs::write(
            &models_path,
            r#"{"providers":{"opencode-free":{"models":[{"id":"ds-1","name":"DS1"}]}}}"#,
        )
        .unwrap();
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.agent_dir = agent;
        assert!(ctx.reload_disk_slices_into_meta().0);

        let agy_snap = {
            let mut meta = ctx.meta_store.write();
            meta.catalog_slices.antigravity.push(ModelEntry {
                id: "acp-fresh".into(),
                name: "ACP Fresh".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::High],
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            });
            meta.models = meta
                .catalog_slices
                .merge_sorted(&meta.runtime_config.model_effort);
            assert!(meta.models.iter().any(|m| m.canonical_key() == "opencode-free/ds-1"));
            assert!(meta.models.iter().any(|m| m.id == "acp-fresh"));
            meta.catalog_slices.antigravity.clone()
        };
        ctx.persist_catalog_snapshot(&agy_snap);

        fs::remove_file(&models_path).unwrap();
        ctx.disk_cache.invalidate_all();
        assert!(ctx.reload_disk_slices_into_meta().0);
        {
            let meta = ctx.meta_store.read();
            assert!(!meta.models.iter().any(|m| m.provider_slug() == "opencode-free"));
            assert!(meta.models.iter().any(|m| m.id == "acp-fresh"));
        }
        let persisted = fs::read_to_string(paths.state_dir.join("catalog.json")).unwrap();
        assert!(!persisted.contains("opencode-free"));
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn external_provider_selection_persists_slug_skips_acp_config_and_blocks_prompt_cleanly() {
        let paths = temp_paths("rf3");
        let agent = paths.state_dir.join("agent");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("models.json"),
            r#"{"providers":{"opencode-free":{"models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true},{"id":"gemini-helium","name":"Helium External","reasoning":true}]}}}"#,
        )
        .unwrap();
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.agent_dir = agent;
        let _ = ctx.reload_disk_slices_into_meta();

        let addr = spawn_operator_tcp(ctx.clone()).await;
        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Ext" }).to_string()),
            &[],
        )
        .await;
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
        let (m_code, m_body) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", sess.id),
            Some(r#"{"model_id":"opencode-free/deepseek-v4.1-flash-1214-free","desired_effort":"high"}"#),
            &[],
        )
        .await;
        assert_eq!(m_code, 200, "model body: {m_body}");
        let updated: SessionSummaryLite = serde_json::from_str(&m_body).unwrap();
        assert_eq!(updated.provider, ProviderKind::External);
        assert_eq!(updated.provider_slug.as_deref(), Some("opencode-free"));

        let (p_code, p_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"text":"hello external"}"#),
            &[],
        )
        .await;
        assert_eq!(p_code, 400, "prompt body: {p_body}");
        assert!(p_body.contains("external_provider_unsupported"));

        let (c_code, _) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", sess.id),
            Some(r#"{"model_id":"opencode-free/gemini-helium","desired_effort":"high"}"#),
            &[],
        )
        .await;
        assert_eq!(c_code, 200);
        let (e_code, e_body) = http_req_tcp(
            addr,
            "PATCH",
            &format!("/v1/sessions/{}/model", sess.id),
            Some(r#"{"desired_effort":"low"}"#),
            &[],
        )
        .await;
        assert_eq!(e_code, 200);
        let eff_updated: SessionSummaryLite = serde_json::from_str(&e_body).unwrap();
        assert_eq!(eff_updated.provider, ProviderKind::External);
        assert_eq!(eff_updated.provider_slug.as_deref(), Some("opencode-free"));

        let (cp_code, cp_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"text":"hello colliding external"}"#),
            &[],
        )
        .await;
        assert_eq!(cp_code, 400, "collide prompt body: {cp_body}");
        assert!(cp_body.contains("external_provider_unsupported"));
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn dispatch_next_queued_emits_assistant_placeholder_message() {
        let paths = temp_paths("queued-placeholder");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(paths.state_dir.join("nonexistent-agy"));
        let addr = spawn_operator_tcp(ctx.clone()).await;
        let (code, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Q" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(code, 201, "create body: {created}");
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
        ctx.session_runtime
            .lock()
            .unwrap()
            .entry(sess.id.clone())
            .or_default()
            .queued_prompts
            .push_back(AcpPromptJob {
                message_id: "asst-q1".into(),
                text: "run queued".into(),
                attachments: Vec::new(),
                is_compact: false,
            });

        ctx.dispatch_next_queued(sess.id.0.clone()).await;
        let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, MessageRole::User);
        assert_eq!(msgs[1].role, MessageRole::Assistant);
        assert_eq!(msgs[1].id, "asst-q1");
        let appended_asst = ctx.meta_store.read().replay.iter().any(|env| {
            matches!(
                &env.payload,
                HubPayload::MessageAppended { session_id, message }
                    if session_id == sess.id.as_str()
                        && message.id == "asst-q1"
                        && message.role == MessageRole::Assistant
            )
        });
        assert!(appended_asst);
        let _ = ctx.shutdown_tx.send(true);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn idle_reaper_fires_with_idle_acp_worker_and_reaps_children() {
        let paths = temp_paths("idle-reap-worker");
        let script = paths.state_dir.join("idle_worker.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-idle-1"}}), flush=True)
    elif meth == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"done"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_millis(80),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        let (pcode, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"text":"quick turn"}"#),
            &[],
        )
        .await;
        assert_eq!(pcode, 202);

        for _ in 0..80 {
            if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
        // Live idle acp_worker child MUST NOT block AppContext::is_idle().
        assert_eq!(ctx.acp_manager().active_worker_count(), 1);
        assert!(ctx.is_idle().await);

        let rx = ctx.shutdown_tx.subscribe();
        let watch_ctx = ctx.clone();
        let watcher = tokio::spawn(async move {
            watch_ctx.run_idle_watcher().await;
        });
        tokio::time::timeout(Duration::from_secs(4), watcher)
            .await
            .unwrap()
            .unwrap();
        assert!(*rx.borrow());
        assert_eq!(ctx.acp_manager().active_worker_count(), 0);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn per_device_focus_never_suppresses_remote_unread_or_unarchives() {
        let paths = temp_paths("focus-unread");
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(PathBuf::new());
        let addr = spawn_remote_tcp(ctx.clone()).await;
        let hdrs = [("Tailscale-User-Login", "owner@example.com")];

        let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp","title":"S1"}"#), &hdrs).await;
        let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
        let (_, b2) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp","title":"S2"}"#), &hdrs).await;
        let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

        let (arch_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/archive", s1.id),
            Some("{}"),
            &hdrs,
        )
        .await;
        assert_eq!(arch_code, 200);

        // Remote GET on archived S1 must NOT unarchive it.
        let (get_s1_code, get_s1_body) =
            http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s1.id), None, &hdrs).await;
        assert_eq!(get_s1_code, 200);
        let s1_env: SessionDetailEnvelope = serde_json::from_str(&get_s1_body).unwrap();
        assert!(s1_env.summary.lifecycle.is_archived());

        // Remote client opens S2 AND S2 completes a turn -> unread_done MUST become true!
        let (get_s2_code, _) =
            http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s2.id), None, &hdrs).await;
        assert_eq!(get_s2_code, 200);

        let (p_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", s2.id),
            Some(r#"{"text":"work"}"#),
            &hdrs,
        )
        .await;
        assert_eq!(p_code, 202);
        tokio::time::sleep(Duration::from_millis(160)).await;

        let (_, after_s2_body) =
            http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s2.id), None, &hdrs).await;
        let s2_env: SessionDetailEnvelope = serde_json::from_str(&after_s2_body).unwrap();
        assert!(s2_env.summary.unread_done);
        assert_eq!(s2_env.summary.bucket, Some(TriageBucket::NeedsDecision));

        // Explicit POST /v1/sessions/{id}/read clears unread_done.
        let (read_code, read_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/read", s2.id),
            Some(&format!(r#"{{"up_to_seq":{}}}"#, s2_env.summary.last_completed_turn_seq)),
            &hdrs,
        )
        .await;
        assert_eq!(read_code, 200);
        let s2_read: SessionSummaryLite = serde_json::from_str(&read_body).unwrap();
        assert!(!s2_read.unread_done);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn per_connection_tailscale_whois_and_standalone_dual_uds() {
        let paths = temp_paths("whois-dual-uds");
        let standalone = bind_standalone_uds(&paths).unwrap();
        assert!(paths.sock_path.exists());
        assert!(paths.peers_sock_path.exists());
        assert_eq!(
            classify_systemd_unix_listener(&standalone.hub_listener).unwrap(),
            SystemdUnixKind::OperatorHub
        );
        assert_eq!(
            classify_systemd_unix_listener(&standalone.peers_listener).unwrap(),
            SystemdUnixKind::AgentPeers
        );

        let unknown_sock_path = paths.runtime_dir.join("evil.sock");
        let unknown_listener = StdUnixListener::bind(&unknown_sock_path).unwrap();
        assert!(classify_systemd_unix_listener(&unknown_listener).is_err());

        let ts_provider = Arc::new(MockTailscale::new(Some("owner@example.com")));
        let ctx = AppContext::new(
            &paths,
            ts_provider.clone(),
            Duration::from_secs(60),
            false,
        )
        .unwrap();

        let hub_l = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
        let peers_l = PeerCredUnixListener::from_std(standalone.peers_listener).unwrap();
        let hub_app = build_operator_unix_router(ctx.clone());
        let peers_app = build_agent_peers_router(ctx.clone());
        tokio::spawn(async move {
            let _ = axum::serve(hub_l, hub_app).await;
        });
        tokio::spawn(async move {
            let _ = axum::serve(peers_l, peers_app).await;
        });
        let tcp_addr = spawn_remote_tcp(ctx.clone()).await;

        let hdrs = [("Tailscale-User-Login", "owner@example.com")];
        // Remote :8788 forbids organizer_triage: true (403) and omits /v1/config & /v1/peers (404).
        let (org_remote_code, _) = http_req_tcp(
            tcp_addr,
            "POST",
            "/v1/sessions",
            Some(r#"{"cwd":"/tmp","organizer_triage":true}"#),
            &hdrs,
        )
        .await;
        assert_eq!(org_remote_code, 403);
        assert_eq!(
            http_req_tcp(tcp_addr, "GET", "/v1/config", None, &hdrs).await.0,
            404
        );
        assert_eq!(
            http_req_tcp(tcp_addr, "GET", "/v1/peers", None, &hdrs).await.0,
            404
        );

        // Spoofed local TCP socket where tailscale whois returns mismatch -> 403.
        *ts_provider.whois_override.write().unwrap() = Some(Ok("other@example.com".into()));
        assert_eq!(
            http_req_tcp(tcp_addr, "GET", "/v1/health", None, &hdrs).await.0,
            403
        );
        *ts_provider.whois_override.write().unwrap() = None;

        // Operator hub.sock allows organizer_triage: true and creates session.
        let (op_c, op_body) = http_req_uds(
            &paths.sock_path,
            "POST",
            "/v1/sessions",
            Some(r#"{"cwd":"/tmp","title":"Target","organizer_triage":true}"#),
            &[],
        )
        .await;
        assert_eq!(op_c, 201);
        let created: SessionSummaryLite = serde_json::from_str(&op_body).unwrap();
        assert!(created.organizer_triage);

        // peers.sock enforces Bearer token scopes: PeerRead -> 403 on PATCH triage, OrganizerTriage -> 200.
        let read_tok = ctx
            .peer_signer
            .mint(&PeerTokenClaims {
                sid: SessionId::from("cli-other"),
                acp_sid: None,
                scope: PeerScope::PeerRead,
                iat_ms: now_ms(),
            })
            .unwrap();
        let org_tok = ctx
            .peer_signer
            .mint(&PeerTokenClaims {
                sid: created.id.clone(),
                acp_sid: None,
                scope: PeerScope::OrganizerTriage,
                iat_ms: now_ms(),
            })
            .unwrap();

        let (pr_triage, _) = http_req_uds(
            &paths.peers_sock_path,
            "PATCH",
            &format!("/v1/sessions/{}/triage", created.id),
            Some(r#"{"expected_triage_rev":1,"parked":true}"#),
            &[("Authorization", &format!("Bearer {read_tok}"))],
        )
        .await;
        assert_eq!(pr_triage, 403);

        let (pr_prompt, _) = http_req_uds(
            &paths.peers_sock_path,
            "POST",
            &format!("/v1/sessions/{}/prompt", created.id),
            Some(r#"{"text":"hi"}"#),
            &[("Authorization", &format!("Bearer {org_tok}"))],
        )
        .await;
        assert_eq!(pr_prompt, 404);

        let (org_triage, _) = http_req_uds(
            &paths.peers_sock_path,
            "PATCH",
            &format!("/v1/sessions/{}/triage", created.id),
            Some(r#"{"expected_triage_rev":1,"parked":true,"cluster":"ops"}"#),
            &[("Authorization", &format!("Bearer {org_tok}"))],
        )
        .await;
        assert_eq!(org_triage, 200);

        let (peers_list_code, peers_list_body) = http_req_uds(
            &paths.peers_sock_path,
            "GET",
            "/v1/peers?cluster=ops",
            None,
            &[("Authorization", &format!("Bearer {read_tok}"))],
        )
        .await;
        assert_eq!(peers_list_code, 200);
        let peers: Vec<PeerSessionView> = serde_json::from_str(&peers_list_body).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].cluster.as_deref(), Some("ops"));
        assert!(peers[0].parked);

        // Standalone shutdown unlinks BOTH hub.sock and peers.sock.
        drop(standalone.lock);
        maybe_unlink_sockets(&paths.sock_path, &paths.peers_sock_path, false);
        assert!(!paths.sock_path.exists());
        assert!(!paths.peers_sock_path.exists());
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn btw_prompt_route_and_folders_and_client_msg_id_dedup() {
        let paths = temp_paths("btw-dedup");
        let proj = paths.state_dir.join("my-proj");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("Cargo.toml"), "[package]").unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(PathBuf::new());
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": proj.display().to_string(), "title": "Main" }).to_string()),
            &[],
        )
        .await;
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        // /btw prompt action appends messages and emits BtwUpdated.
        let btw_prompt = BtwActionRequest::Prompt {
            tab_id: "btw-1".into(),
            text: "side question".into(),
            attachments: Vec::new(),
        };
        let (btw_code, btw_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/btw", sess.id),
            Some(&serde_json::to_string(&btw_prompt).unwrap()),
            &[],
        )
        .await;
        assert_eq!(btw_code, 200);
        let btw_resp: agy_protocol::wire::BtwActionResponse =
            serde_json::from_str(&btw_body).unwrap();
        assert_eq!(btw_resp.tabs[0].messages.len(), 2);
        assert_eq!(btw_resp.tabs[0].messages[0].text, "side question");
        assert_eq!(btw_resp.tabs[0].messages[1].text, "[/btw] side question");

        // client_msg_id deduplicates retries; empty client_msg_id skips dedup.
        let (p1, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"client_msg_id":"cid-1","text":"once"}"#),
            &[],
        )
        .await;
        assert_eq!(p1, 202);
        let (p1_dup, p1_dup_body) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"client_msg_id":"cid-1","text":"once"}"#),
            &[],
        )
        .await;
        assert_eq!(p1_dup, 202);
        assert!(p1_dup_body.contains("\"deduplicated\":true"));

        // Folders routes work via Hub.
        let (f_code, f_body) = http_req_tcp(addr, "GET", "/v1/folders", None, &[]).await;
        assert_eq!(f_code, 200);
        assert!(f_body.contains("my-proj"));

        let (rl_code, rl_body) = http_req_tcp(
            addr,
            "POST",
            "/v1/folders/resolve-launch",
            Some(&serde_json::json!({ "cwd": proj.display().to_string() }).to_string()),
            &[],
        )
        .await;
        assert_eq!(rl_code, 200);
        let action: LaunchCwdAction = serde_json::from_str(&rl_body).unwrap();
        assert_eq!(action, LaunchCwdAction::ActivateExisting(sess.id.0));
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn boot_recovery_reaps_orphan_pid_and_reconciles_gw_anchor() {
        use crate::store::meta_store::SessionMetaEntry;
        use axum::routing::get;
        use axum::{Json, Router};

        let paths = temp_paths("boot-rec");
        let app = Router::new().route(
            "/v1/chats/cid-boot",
            get(|| async {
                Json(serde_json::json!({
                    "id": "cid-boot",
                    "messages": [
                        { "id": "u1", "role": "user", "content": "ask" },
                        { "id": "a1", "role": "assistant", "content": "boot recovered answer" }
                    ]
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = PiAgyConfig::default();
        cfg.gemini_web.server_url = format!("http://{gw_addr}");

        // Spawn a real dummy child process to simulate an orphaned worker PID.
        let mut orphan_child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let orphan_pid = orphan_child.id();
        let orphan_ticks = providers::acp::read_proc_start_ticks(orphan_pid).unwrap();

        {
            let ctx1 = AppContext::new(
                &paths,
                Arc::new(MockTailscale::new(Some("owner@example.com"))),
                Duration::from_secs(60),
                false,
            )
            .unwrap();
            ctx1.persist_config_snapshot(&cfg);
            let persisted = {
                let mut meta = ctx1.meta_store.write();
                meta.insert_session(SessionMetaEntry {
                    id: SessionId::from("sess-acp"),
                    title: "Stuck ACP".into(),
                    cwd: paths.state_dir.display().to_string(),
                    phase: SessionPhase::Working,
                    provider: ProviderKind::AntigravityAcp,
                    active_worker_pid: Some((orphan_pid, orphan_ticks)),
                    ..Default::default()
                });
                meta.insert_session(SessionMetaEntry {
                    id: SessionId::from("sess-gw"),
                    title: "Stuck GW".into(),
                    cwd: paths.state_dir.display().to_string(),
                    phase: SessionPhase::Working,
                    provider: ProviderKind::GeminiWebTasks,
                    external_run_anchor: Some(ExternalRunAnchor {
                        version: 1,
                        provider_chat_id: "cid-boot".into(),
                        request_id: None,
                        turn_index: 1,
                        started_at_ms: now_ms().saturating_sub(5_000),
                    }),
                    ..Default::default()
                });
                meta.to_persisted_meta_file()
            };
            ctx1.persist_meta_snapshot(&persisted);
        }

        let ctx2 = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        // Wait for orphan wait thread to reap zombie after SIGTERM.
        let reap_waiter = std::thread::spawn(move || orphan_child.wait());
        ctx2.run_boot_recovery().await;
        let wait_status = reap_waiter.join().unwrap().unwrap();
        assert!(!wait_status.success());

        {
            let meta = ctx2.meta_store.read();
            let acp = &meta.sessions[&SessionId::from("sess-acp")];
            assert_eq!(acp.phase, SessionPhase::Failed);
            assert!(acp.last_completed_turn_seq > acp.last_read_seq);
            assert!(acp.active_worker_pid.is_none());

            let gw = &meta.sessions[&SessionId::from("sess-gw")];
            assert_eq!(gw.phase, SessionPhase::Idle);
            assert!(gw.external_run_anchor.is_none());
        }
        let gw_msgs = ctx2
            .transcript_store
            .snapshot_messages(&SessionId::from("sess-gw"))
            .await
            .unwrap();
        assert_eq!(gw_msgs.len(), 1);
        assert_eq!(gw_msgs[0].text, "boot recovered answer");
        assert!(gw_msgs[0].is_recovered);

        srv.abort();
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn idle_reaper_wakes_when_undo_ttl_expires_without_extra_events() {
        let paths = temp_paths("idle-undo-ttl");
        let ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_millis(50),
            false,
        )
        .unwrap();

        // Seed short-lived undo toast and do NOT send any extra idle_notify afterward.
        let _ = ctx.seed_undo_toast("s-1", 60).await;
        assert!(!ctx.is_idle().await);

        let rx = ctx.shutdown_tx.subscribe();
        let watch_ctx = ctx.clone();
        let watcher = tokio::spawn(async move {
            watch_ctx.run_idle_watcher().await;
        });

        tokio::time::timeout(Duration::from_secs(2), watcher)
            .await
            .expect("idle watcher must wake after undo TTL expires")
            .unwrap();
        assert!(*rx.borrow());
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn idle_reaper_wakes_when_managed_terminal_exits() {
        let paths = temp_paths("idle-managed-term");
        let script = paths.state_dir.join("term_worker.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-term-1"}}), flush=True)
    elif meth == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","id":701,"method":"terminal/create","params":{"command":"sh","args":["-c","sleep 0.15"]}}), flush=True)
        _ = sys.stdin.readline()
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"spawned"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_millis(50),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        let (pcode, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"text":"spawn terminal"}"#),
            &[],
        )
        .await;
        assert_eq!(pcode, 202);

        for _ in 0..80 {
            if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
        // Terminal is still running -> is_idle() must be false!
        assert!(ctx.acp_manager().has_running_terminals());
        assert!(!ctx.is_idle().await);

        let rx = ctx.shutdown_tx.subscribe();
        let watch_ctx = ctx.clone();
        let watcher = tokio::spawn(async move {
            watch_ctx.run_idle_watcher().await;
        });

        // No SSE/RPC traffic occurs; terminal exit notifies idle_notify and watcher shuts down.
        tokio::time::timeout(Duration::from_secs(3), watcher)
            .await
            .expect("idle watcher must wake when managed terminal exits")
            .unwrap();
        assert!(*rx.borrow());
        assert_eq!(ctx.acp_manager().active_worker_count(), 0);
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn steer_interrupt_cancels_inflight_acp_turn_without_clobbering_new_turn() {
        let paths = temp_paths("steer-acp");
        let script = paths.state_dir.join("steer_worker.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys, threading, time

cancelled = threading.Event()
active_prompt_id = None
lock = threading.Lock()

def handle_prompt(mid, text):
    global active_prompt_id
    if text == "slow":
        cancelled.wait(timeout=3.0)
        with lock:
            active_prompt_id = None
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"cancelled"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"steered:" + text}}}}), flush=True)
        with lock:
            active_prompt_id = None
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)

for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-steer-1"}}), flush=True)
    elif meth == "session/prompt":
        txt = m["params"]["prompt"][0]["text"]
        cancelled.clear()
        with lock:
            active_prompt_id = mid
        threading.Thread(target=handle_prompt, args=(mid, txt), daemon=True).start()
    elif meth == "session/cancel":
        cancelled.set()
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (_, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        // Start slow turn
        let (p1, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"client_msg_id":"c1","text":"slow"}"#),
            &[],
        )
        .await;
        assert_eq!(p1, 202);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let pid_before = ctx.acp_manager().handle(sess.id.as_str()).unwrap().pid();

        // Steer-interrupt while slow turn is active!
        let (p2, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"client_msg_id":"c2","text":"fast","delivery":"steer_interrupt"}"#),
            &[],
        )
        .await;
        assert_eq!(p2, 202);

        for _ in 0..80 {
            if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
        let pid_after = ctx.acp_manager().handle(sess.id.as_str()).unwrap().pid();
        assert_eq!(pid_after, pid_before, "steered prompt must reuse worker without 5s SIGKILL");

        let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
        assert!(msgs.iter().any(|m| m.text == "steered:fast"));

        ctx.acp_manager().close_all().await;
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn auto_compact_single_user_msg_non_looping_and_abort_clears_deferred() {
        let paths = temp_paths("autocompact");
        let script = paths.state_dir.join("mock-cmp.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-cmp"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][0]["text"]
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":f"ok:{txt}"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut ctx = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(300),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = Some(script);
        let addr = spawn_operator_tcp(ctx.clone()).await;

        let (code, created) = http_req_tcp(
            addr,
            "POST",
            "/v1/sessions",
            Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
            &[],
        )
        .await;
        assert_eq!(code, 201);
        let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

        // Force context_tokens above threshold so first prompt triggers /compact.
        let threshold = {
            let mut meta = ctx.meta_store.write();
            meta.runtime_config.auto_compact.enabled = true;
            let thr = meta.runtime_config.auto_compact.threshold_tokens;
            meta.sessions.get_mut(&sess.id).unwrap().context_tokens = thr + 5_000;
            thr
        };

        let (p_code, _) = http_req_tcp(
            addr,
            "POST",
            &format!("/v1/sessions/{}/prompt", sess.id),
            Some(r#"{"text":"ship it"}"#),
            &[],
        )
        .await;
        assert_eq!(p_code, 202);

        // Wait until /compact AND deferred "ship it" both finish.
        for _ in 0..100 {
            let done = {
                let meta = ctx.meta_store.read();
                let s = &meta.sessions[&sess.id];
                s.phase == SessionPhase::Idle && s.message_count >= 4
            };
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
        let user_texts: Vec<&str> = msgs
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(
            user_texts,
            vec!["/compact", "ship it"],
            "original prompt text must appear exactly once after /compact"
        );
        assert!(
            ctx.meta_store.read().sessions[&sess.id].context_tokens < threshold,
            "context_tokens must be reset on compact completion to prevent loop"
        );

        // Verify abort_session_runtime clears deferred_post_compact.
        {
            let mut rt_guard = ctx.session_runtime.lock().unwrap();
            let rt = rt_guard.entry(sess.id.clone()).or_default();
            rt.compact_gate.deferred_post_compact = Some(AcpPromptJob {
                message_id: "m-def".into(),
                text: "stale".into(),
                attachments: vec![],
                is_compact: false,
            });
        }
        let _ = abort_session_runtime(&ctx, &sess.id);
        assert!(
            ctx.session_runtime.lock().unwrap()[&sess.id]
                .compact_gate
                .deferred_post_compact
                .is_none()
        );

        ctx.acp_manager().close_all().await;
        let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
    }
}

