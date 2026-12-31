pub(crate) mod coordinator;
pub mod domain;
pub mod providers;
pub mod routers;
pub mod store;

use std::collections::BTreeMap;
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use agy_core::config::{AgyHubPaths, resolve_hub_paths, resolve_hub_paths_from_env};
use agy_core::margin::{BG_TASK_STALE_MS, find_brain_dir};
use agy_core::model_catalog::sanitize_antigravity_models;
use agy_core::quota::parse_agy_usage_json;
use agy_core::server_config::{
    PiAgyConfig, load_antigravity_catalog_strict, load_models_json_strict,
    load_pi_agy_config_from_path, load_pi_agy_config_strict, load_saved_model_efforts_strict,
    resolve_pi_agent_dir, resolve_pi_agy_config_path,
};
use agy_protocol::session::{
    AttachmentPayload, BgTaskInfo, ChatMessage, MarginSummary, ModelEntry, ProviderKind,
    ProviderSourceKind, SessionId, SessionPhase, ToastRecord,
};
use agy_protocol::wire::HubPayload;
pub use coordinator::idle::shutdown_servers_and_flush;
use coordinator::{SessionCoordinator, SessionRuntime};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, watch};

pub use domain::auth::{
    CachedTailscaleAuth, PeerCredUnixListener, PeerScope, PeerTokenClaims, PeerTokenSigner,
    SystemTailscaleProvider, TailscalePeerInfo, TailscaleStatusProvider,
    TailscaleWhoisTcpListener,
};
use domain::triage::TriageDag;
use providers::acp::{
    MAX_CHILD_PIPE_BYTES, apply_clean_worker_env, configure_child_safety, kill_process_group,
    read_pipe_draining, resolve_agy_agent_command,
};
use providers::acp_worker::AutoCompactGate;
use providers::gemini_web::{fallback_tasks_models, load_chat_bindings};
pub use routers::agent_peers::build_agent_peers_router;
pub use routers::operator_unix::build_operator_unix_router;
pub use routers::remote_tcp::build_remote_tcp_router;
use store::disk_cache::DiskCache;
use store::meta_store::{CatalogSlices, MetaState, MetaStore, PersistedMetaFile};
use store::snapshot_store::SnapshotStore;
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

pub fn systemd_listen_contains_socket(listen_output: &str, sock_path: &Path) -> bool {
    listen_output
        .split_whitespace()
        .any(|tok| Path::new(tok) == sock_path)
}

pub fn systemd_manages_any_unix_socket(sock_paths: &[&Path]) -> bool {
    let active = std::process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "agy-hub.socket"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !matches!(active, Ok(s) if s.success()) {
        return false;
    }
    let Ok(out) = std::process::Command::new("systemctl")
        .args(["--user", "show", "-p", "Listen", "--value", "agy-hub.socket"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let listen = String::from_utf8_lossy(&out.stdout);
    sock_paths
        .iter()
        .any(|path| systemd_listen_contains_socket(&listen, path))
}

pub fn bind_standalone_uds(paths: &AgyHubPaths) -> io::Result<StandaloneUdsListeners> {
    if systemd_manages_any_unix_socket(&[&paths.sock_path, &paths.peers_sock_path]) {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "agy-hub.socket is active in systemd --user; refusing standalone unlink of systemd socket",
        ));
    }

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
    if paths.state_dir.starts_with(std::env::temp_dir())
        && (cfg!(test) || std::env::var_os("PI_CODING_AGENT_DIR").is_none())
    {
        paths.state_dir.clone()
    } else {
        resolve_pi_agent_dir()
    }
}

#[derive(Clone)]
pub struct AppContext {
    pub meta_store: Arc<MetaStore>,
    pub transcript_store: Arc<TranscriptStore>,
    pub snapshot_store: Arc<SnapshotStore>,
    pub disk_cache: Arc<DiskCache>,
    pub peer_signer: Arc<PeerTokenSigner>,
    pub tailscale_auth: Arc<CachedTailscaleAuth>,
    pub active_sse_clients: Arc<AtomicUsize>,
    pub idle_timeout: Duration,
    pub systemd_managed: bool,
    pub sock_path: PathBuf,
    pub peers_sock_path: PathBuf,
    pub acp_bin_override: Option<PathBuf>,
    pub btw_bin_override: Option<PathBuf>,
    pub pstack_home: Option<PathBuf>,
    pub warn_missing_acp_bin: bool,
    pub quota_resume_buffer_ms: u64,
    pub quota_stale_backoff_ms: [u64; 5],
    pub shutdown_tx: watch::Sender<bool>,
    pub state_dir: PathBuf,
    pub cfg_path: PathBuf,
    pub agent_dir: PathBuf,
    pub inbox_path: PathBuf,
    pub worktrees_dir: PathBuf,
    pub workspaces_path: PathBuf,
    pub(crate) coordinator: Arc<SessionCoordinator>,
    meta_persist_lock: Arc<std::sync::Mutex<()>>,
    meta_persist_scheduled: Arc<AtomicBool>,
    aux_persist_lock: Arc<std::sync::Mutex<()>>,
    quota_refresh_lock: Arc<Mutex<()>>,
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
        meta_state
            .toast_engine
            .restore_persisted_inbox(load_toast_inbox(&paths.inbox_path));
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

        let home_boot = std::env::var_os("HOME").map(PathBuf::from);
        let mut reset_seq = meta_state.seq;
        for entry in meta_state.sessions.values_mut() {
            if entry.provider == ProviderKind::AntigravityAcp {
                if !entry.bg_tasks.is_empty() {
                    entry.bg_tasks.clear();
                    entry.rev = entry.rev.saturating_add(1);
                    boot_meta_dirty = true;
                }
            } else {
                let prev_bg_len = entry.bg_tasks.len();
                entry
                    .bg_tasks
                    .retain(|t| now.saturating_sub(t.updated_at_ms) <= BG_TASK_STALE_MS);
                if entry.bg_tasks.len() != prev_bg_len {
                    entry.rev = entry.rev.saturating_add(1);
                    boot_meta_dirty = true;
                }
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
                    entry.accumulated_work_ms = 0;
                    entry.live_turn_output_tokens = None;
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
            if entry.lifecycle.is_active()
                && let Some(ref cid) = entry.acp_session_id
                && let Some(ref home) = home_boot
                && let Some(brain) = find_brain_dir(home, cid)
            {
                let (m, _, _) = disk_cache.get_or_load_margin(cid, &brain, home, now);
                let mut preview = m.to_preview();
                if matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
                    preview.outcome_label = None;
                    preview.outcome_kind = None;
                }
                if entry.margin_preview != preview {
                    entry.margin_preview = preview;
                    boot_meta_dirty = true;
                }
            }
            let next_btw_idx = entry
                .btw_tabs
                .iter()
                .map(|t| t.index)
                .max()
                .unwrap_or(0)
                .saturating_add(1)
                .max(1);
            for tab in &mut entry.btw_tabs {
                if tab.working || !tab.queued_prompts.is_empty() {
                    tab.working = false;
                    tab.queued_prompts.clear();
                    boot_meta_dirty = true;
                }
            }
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
        let chat_bindings = load_chat_bindings(&paths.state_dir);
        let coordinator = Arc::new(SessionCoordinator::new(
            runtime_map,
            chat_bindings,
            orphan_pids,
            gw_anchors,
        ));

        Ok(Self {
            meta_store,
            transcript_store,
            snapshot_store: Arc::new(SnapshotStore::new(paths.state_dir.clone())),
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
            btw_bin_override: None,
            pstack_home: None,
            warn_missing_acp_bin: false,
            quota_resume_buffer_ms: 5_000,
            quota_stale_backoff_ms: [15_000, 30_000, 60_000, 120_000, 120_000],
            shutdown_tx,
            state_dir: paths.state_dir.clone(),
            cfg_path,
            agent_dir,
            inbox_path: paths.inbox_path.clone(),
            worktrees_dir: paths.worktrees_dir.clone(),
            workspaces_path: paths.state_dir.join("workspaces.json"),
            coordinator,
            meta_persist_lock: Arc::new(std::sync::Mutex::new(())),
            meta_persist_scheduled: Arc::new(AtomicBool::new(false)),
            aux_persist_lock: Arc::new(std::sync::Mutex::new(())),
            quota_refresh_lock: Arc::new(Mutex::new(())),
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

    pub(crate) fn effective_pstack_home(&self, home: &Path) -> PathBuf {
        self.pstack_home
            .clone()
            .unwrap_or_else(|| agy_core::pstack::resolve_pstack_config_dir(home))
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
        let pstack_home = self.effective_pstack_home(&home);
        self.disk_cache
            .get_or_load_margin_with_pstack_home(cid, &brain, &home, &pstack_home, now_ms())
    }

    pub fn load_margin_for_session(&self, acp_session_id: Option<&str>) -> MarginSummary {
        self.load_margin_and_tasks_for_session(acp_session_id).0
    }

    async fn run_quota_cli_once(&self) -> Option<agy_protocol::session::QuotaSnapshot> {
        let bin = match &self.acp_bin_override {
            Some(p) if !p.as_os_str().is_empty() => p.clone(),
            Some(_) => return None,
            None => resolve_agy_agent_command()?.0,
        };
        let mut cmd = tokio::process::Command::new(bin);
        apply_clean_worker_env(&mut cmd, None, None);
        cmd.args(["usage", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_child_safety(&mut cmd);
        let mut child = cmd.spawn().ok()?;
        let child_pid = child.id();
        let Some(stdout) = child.stdout.take() else {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return None;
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
            return None;
        };
        if !status.success() {
            return None;
        }
        let raw = String::from_utf8(out.bytes).ok()?;
        let snap = parse_agy_usage_json(&raw, now_ms())?;
        self.disk_cache.set_quota(snap.clone());
        {
            let mut meta = self.meta_store.write();
            meta.quota = snap.clone();
            meta.emit(HubPayload::QuotaUpdated { quota: snap.clone() });
        }
        Some(snap)
    }

    pub async fn refresh_quota_from_cli(&self) -> bool {
        let Ok(_refresh_guard) = self.quota_refresh_lock.try_lock() else {
            return false;
        };
        let Some(snap) = self.run_quota_cli_once().await else {
            return false;
        };
        self.notify_quota_restored_waiters(&snap);
        true
    }

    pub async fn refresh_quota_blocking(&self, max_age_ms: u64) -> agy_protocol::session::QuotaSnapshot {
        let _refresh_guard = self.quota_refresh_lock.lock().await;
        let current = { self.meta_store.read().quota.clone() };
        if !current.groups.is_empty()
            && max_age_ms > 0
            && now_ms().saturating_sub(current.fetched_at_ms) <= max_age_ms
        {
            return current;
        }
        self.run_quota_cli_once().await.unwrap_or(current)
    }
}

pub async fn wait_for_shutdown(shutdown_tx: &watch::Sender<bool>) {
    let mut rx = shutdown_tx.subscribe();
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

pub async fn run_daemon() -> io::Result<()> {
    let inherited = take_systemd_listen_fds()?;
    let systemd_managed = inherited.is_systemd_managed();
    let paths = resolve_hub_paths();
    let idle_ms = std::env::var("AGY_HUB_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_TIMEOUT_MS);

    let mut _lock: Option<InstanceLock> = None;
    let mut hub_listeners: Vec<PeerCredUnixListener> = Vec::new();
    let mut peers_listeners: Vec<PeerCredUnixListener> = Vec::new();
    let mut tcp_listeners: Vec<TailscaleWhoisTcpListener> = Vec::new();

    if systemd_managed {
        _lock = Some(acquire_instance_lock(&paths.lock_path)?);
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

    let recovery_ctx = ctx.clone();
    tokio::spawn(async move {
        recovery_ctx.run_boot_recovery().await;
    });

    wait_for_shutdown(&ctx.shutdown_tx).await;
    shutdown_servers_and_flush(&ctx, handles).await;
    Ok(())
}

#[cfg(test)]
mod tests;
