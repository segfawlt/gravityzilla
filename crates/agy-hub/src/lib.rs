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
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agy_core::acp::{
    MAX_CHILD_PIPE_BYTES, configure_child_safety, kill_process_group, read_pipe_draining,
    resolve_agy_agent_command,
};
use agy_core::config::{AgyHubPaths, resolve_hub_paths};
use agy_core::margin::{find_brain_dir, read_margin_summary};
use agy_core::picker_state::{SwitchDecision, evaluate_model_switch};
use agy_core::quota::{parse_agy_usage_json, primary_remaining_pct};
use agy_core::security::{
    read_regular_file_nofollow, validate_worktree_slug, verify_tailscale_http_auth,
    write_regular_file_nofollow,
};
use agy_core::switcher_state::should_auto_reap_on_switch_away;
use agy_core::toast_state::{ToastEngine, ToastSideEffect};
use agy_core::types::{
    ActionReplyRequest, BootstrapResponse, BtwTab, CasOutcome, ChatMessage, CreateSessionRequest,
    DialogReplyRequest, DialogRequest, EffortLevel, GitSummary, HubEnvelope, HubPayload,
    MarginSummary, MessageRole, ModelEntry, PermissionMode, QuotaSnapshot, SendPromptRequest,
    SessionDetail, SessionPhase, SessionSummary, ToastAction, ToastEvent, ToastRecord,
    ToastSeverity, UpdateModelRequest, WebChatImportEntry,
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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{Mutex, broadcast, oneshot, watch};
use tokio::task::AbortHandle;

pub const MAX_REPLAY_EVENTS: usize = 256;
pub const MAX_TOAST_INBOX: usize = 200;
pub const UNDO_ARCHIVE_TTL_MS: u64 = 8_000;
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_TAILSCALE_CACHE_SECS: u64 = 60;
pub const SSE_KEEPALIVE_SECS: u64 = 15;

pub fn now_ms() -> u64 {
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
    next_slot: usize,
    next_id: u64,
    tx: broadcast::Sender<HubEnvelope>,
    inbox_path: PathBuf,
    idle_notify: Arc<tokio::sync::Notify>,
}

pub fn default_models() -> Vec<ModelEntry> {
    vec![
        ModelEntry {
            id: "orchestrator-carbon".into(),
            name: "Orchestrator (Carbon)".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Medium, EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
        },
        ModelEntry {
            id: "gemini-2.5-pro".into(),
            name: "Gemini 2.5 Pro".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
        },
        ModelEntry {
            id: "claude-opus-4.6".into(),
            name: "Claude Opus 4.6".into(),
            family: "Claude".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
            quota_group_key: Some("claude".into()),
            leaving_soon: false,
        },
        ModelEntry {
            id: "claude-sonnet-4".into(),
            name: "Claude Sonnet 4".into(),
            family: "Claude".into(),
            supported_efforts: vec![
                EffortLevel::Off,
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
            ],
            quota_group_key: Some("claude".into()),
            leaving_soon: false,
        },
    ]
}

impl HubState {
    pub fn new(paths: &AgyHubPaths) -> io::Result<Self> {
        fs::create_dir_all(&paths.state_dir)?;
        let hub_epoch = load_and_bump_epoch(&paths.meta_path)?;
        let (tx, _rx) = broadcast::channel(MAX_REPLAY_EVENTS);
        let mut toast_engine = ToastEngine::new();
        toast_engine.restore_persisted_inbox(load_toast_inbox(&paths.inbox_path));
        Ok(Self {
            hub_epoch,
            seq: 0,
            replay: VecDeque::with_capacity(MAX_REPLAY_EVENTS),
            sessions: BTreeMap::new(),
            active_session_id: None,
            models: default_models(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot {
                groups: Vec::new(),
                fetched_at_ms: now_ms(),
            },
            toast_engine,
            web_chats: Vec::new(),
            worktrees_dir: paths.worktrees_dir.clone(),
            dialog_waiters: BTreeMap::new(),
            next_slot: 1,
            next_id: 1,
            tx,
            inbox_path: paths.inbox_path.clone(),
            idle_notify: Arc::new(tokio::sync::Notify::new()),
        })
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
        self.models.iter().find(|m| m.id == model_id).cloned()
    }

    fn resolve_model(&self, model_id: &str) -> ModelEntry {
        self.find_model(model_id)
            .unwrap_or_else(|| self.models[0].clone())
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
    pub shutdown_tx: watch::Sender<bool>,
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
            shutdown_tx,
        })
    }

    pub async fn refresh_quota_from_cli(&self) {
        let Some((bin, _)) = resolve_agy_agent_command() else {
            return;
        };
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(["usage", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_child_safety(&mut cmd);
        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            return;
        };
        let Ok(out) = read_pipe_draining(stdout, MAX_CHILD_PIPE_BYTES).await else {
            return;
        };
        let _ = child.wait().await;
        if let Ok(raw) = String::from_utf8(out.bytes)
            && let Some(snap) = parse_agy_usage_json(&raw, now_ms())
        {
            let mut st = self.state.lock().await;
            st.quota = snap.clone();
            st.emit(HubPayload::QuotaUpdated { quota: snap });
        }
    }

    pub async fn is_idle(&self) -> bool {
        let st = self.state.lock().await;
        st.active_turns_count() == 0
            && self.active_sse_clients.load(Ordering::SeqCst) == 0
            && st.pending_dialogs_count() == 0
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
        "pending_undos": st.pending_undos_count(now),
    }))
}

async fn bootstrap(State(ctx): State<AppContext>) -> Json<BootstrapResponse> {
    let st = ctx.state.lock().await;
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
    let id = st.alloc_id("sess");
    let slot = st.next_slot;
    st.next_slot += 1;
    let model_id = req.model_id.unwrap_or_else(|| st.models[0].id.clone());
    let model = st.resolve_model(&model_id);
    let now = now_ms();
    let repo_group = Path::new(&final_cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("default")
        .to_string();
    let summary = SessionSummary {
        id: id.clone(),
        slot_number: slot,
        title: req.title.unwrap_or_else(|| "(empty session)".to_string()),
        repo_group,
        cwd: final_cwd,
        parent_id: req.parent_id,
        phase: SessionPhase::Idle,
        started_work_at_ms: None,
        updated_at_ms: now,
        message_count: 0,
        touched: false,
        archived: false,
        model_id: model.id,
        model_name: model.name,
        desired_effort: EffortLevel::Medium,
        effective_effort: EffortLevel::Medium,
        mode: PermissionMode::Default,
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
        last_message_preview: None,
    };
    let detail = SessionDetail {
        summary: summary.clone(),
        messages: Vec::new(),
        btw_tabs: vec![BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: summary.model_name.clone(),
            messages: Vec::new(),
            working: false,
        }],
        active_btw_tab: Some("btw-1".into()),
    };
    st.sessions.insert(
        id.clone(),
        SessionRecord {
            detail,
            active_turn: None,
        },
    );
    if st.active_session_id.is_none() {
        st.active_session_id = Some(id);
    }
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    (StatusCode::CREATED, Json(summary)).into_response()
}

async fn get_session(State(ctx): State<AppContext>, AxumPath(id): AxumPath<String>) -> Response {
    let st = ctx.state.lock().await;
    match st.sessions.get(&id) {
        Some(rec) => (StatusCode::OK, Json(rec.detail.clone())).into_response(),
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
    if let Some(prev_id) = st.active_session_id.clone()
        && prev_id != id
    {
        let reap = st
            .sessions
            .get(&prev_id)
            .map(|r| should_auto_reap_on_switch_away(&r.detail.summary))
            .unwrap_or(false);
        if reap {
            st.sessions.remove(&prev_id);
            st.emit(HubPayload::SessionRemoved {
                session_id: prev_id,
            });
        }
    }
    st.active_session_id = Some(id.clone());
    let summary = st.sessions[&id].detail.summary.clone();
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
    let Some(cur_model_id) = st.sessions.get(&id).map(|r| r.detail.summary.model_id.clone()) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    let model = st.resolve_model(&cur_model_id);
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
            });
            tab.messages.push(ChatMessage {
                id: reply_id,
                role: MessageRole::Assistant,
                text: format!("[/btw] {}", req.text),
                thought: None,
                created_at_ms: now,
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

    let msg_id = st.alloc_id("msg");
    let assistant_msg_id = st.alloc_id("msg");
    let rec = st.sessions.get_mut(&id).unwrap();
    if matches!(
        rec.detail.summary.phase,
        SessionPhase::Working | SessionPhase::WaitingInput
    ) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "turn already active" })),
        )
            .into_response();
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
    let user_msg = ChatMessage {
        id: msg_id,
        role: MessageRole::User,
        text: req.text.clone(),
        thought: None,
        created_at_ms: now,
    };
    if !rec.detail.summary.touched {
        rec.detail.summary.title = req.text.chars().take(48).collect();
    }
    rec.detail.messages.push(user_msg.clone());
    rec.detail.summary.message_count += 1;
    rec.detail.summary.touched = true;
    rec.detail.summary.phase = SessionPhase::Working;
    rec.detail.summary.started_work_at_ms = Some(now);
    rec.detail.summary.updated_at_ms = now;
    rec.detail.summary.last_message_preview = Some(req.text);

    let session_id = id.clone();
    let prompt_text = rec
        .detail
        .summary
        .last_message_preview
        .clone()
        .unwrap_or_default();
    let session_cwd = rec.detail.summary.cwd.clone();
    let turn_model_id = rec.detail.summary.model_id.clone();
    let turn_effort = rec.detail.summary.effective_effort;
    let turn_mode = rec.detail.summary.mode;
    let state_clone = ctx.state.clone();
    let bin_override = ctx.acp_bin_override.clone();
    let task = tokio::spawn(async move {
        run_session_turn(
            state_clone,
            bin_override,
            session_id,
            assistant_msg_id,
            session_cwd,
            turn_model_id,
            turn_effort,
            turn_mode,
            prior_history,
            prompt_text,
        )
        .await;
    });
    rec.active_turn = Some(ActiveTurn {
        abort_handle: task.abort_handle(),
        child_pid: None,
    });
    let summary = rec.detail.summary.clone();
    st.emit(HubPayload::MessageAppended {
        session_id: id,
        message: user_msg,
    });
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    st.idle_notify.notify_waiters();
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "session": summary, "seq": st.seq })),
    )
        .into_response()
}

const MAX_ACP_FS_BYTES: usize = 16 * 1024 * 1024;
const MAX_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;

async fn write_rpc_line<W: tokio::io::AsyncWrite + Unpin>(
    stdin: &mut W,
    val: &serde_json::Value,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(val).map_err(io::Error::other)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_len: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !exceeded {
                return Ok(None);
            }
            break;
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            if !exceeded {
                if buf.len() + nl_pos <= max_len {
                    buf.extend_from_slice(&available[..nl_pos]);
                } else {
                    exceeded = true;
                }
            }
            reader.consume(nl_pos + 1);
            break;
        }
        let len = available.len();
        if !exceeded {
            if buf.len() + len <= max_len {
                buf.extend_from_slice(available);
            } else {
                exceeded = true;
            }
        }
        reader.consume(len);
    }
    if exceeded {
        return Ok(Some(String::new()));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

fn resolve_session_fs_path(session_cwd: &str, raw_path: &str) -> PathBuf {
    let p = Path::new(raw_path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(session_cwd).join(p)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_session_turn(
    state: Arc<Mutex<HubState>>,
    bin_override: Option<PathBuf>,
    session_id: String,
    assistant_msg_id: String,
    session_cwd: String,
    model_id: String,
    effective_effort: EffortLevel,
    mode: PermissionMode,
    prior_history: Vec<(String, String)>,
    prompt_text: String,
) {
    let resolved = bin_override
        .map(|p| (p, vec!["acp".to_string()]))
        .or_else(resolve_agy_agent_command);
    let Some((bin, args)) = resolved else {
        tokio::time::sleep(Duration::from_millis(80)).await;
        complete_turn(state, session_id).await;
        return;
    };

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(&args)
        .current_dir(if Path::new(&session_cwd).is_dir() {
            Path::new(&session_cwd)
        } else {
            Path::new("/tmp")
        })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child_safety(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            fail_turn(state, session_id, format!("failed to spawn agy acp: {e}")).await;
            return;
        }
    };

    let child_pid = child.id();
    {
        let mut st = state.lock().await;
        if let Some(rec) = st.sessions.get_mut(&session_id)
            && let Some(ref mut turn) = rec.active_turn
        {
            turn.child_pid = child_pid;
        }
    }

    let Some(mut child_stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        fail_turn(state, session_id, "missing child stdin".into()).await;
        return;
    };
    let Some(child_stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        fail_turn(state, session_id, "missing child stdout".into()).await;
        return;
    };
    let mut reader = BufReader::new(child_stdout);

    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientInfo": { "name": "agy-hub", "title": "Gravityzilla Hub", "version": "0.1.0" },
            "clientCapabilities": {
                "fs": { "readTextFile": true, "writeTextFile": true }
            }
        }
    });
    if let Err(e) = write_rpc_line(&mut child_stdin, &init_req).await {
        let _ = child.kill().await;
        fail_turn(state, session_id, format!("acp initialize write failed: {e}")).await;
        return;
    }

    let full_prompt = if prior_history.is_empty() {
        prompt_text
    } else {
        let mut ctx_buf = String::from("[Conversation history]\n");
        for (role, text) in &prior_history {
            ctx_buf.push_str(role);
            ctx_buf.push_str(": ");
            ctx_buf.push_str(text);
            ctx_buf.push('\n');
        }
        ctx_buf.push_str("\n[Current request]\n");
        ctx_buf.push_str(&prompt_text);
        ctx_buf
    };

    let mut acp_session_id: Option<String> = None;
    let mut assistant_started = false;
    let allowed_roots = vec![PathBuf::from(&session_cwd)];

    while let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_NDJSON_LINE_BYTES).await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };

        if msg.get("method").is_none()
            && let Some(id_num) = msg.get("id").and_then(|v| v.as_u64())
        {
            if id_num == 1 {
                let new_req = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "session/new",
                    "params": {
                        "cwd": session_cwd,
                        "modelId": model_id,
                        "effort": effective_effort.as_str(),
                        "mode": mode.as_str(),
                        "mcpServers": []
                    }
                });
                let _ = write_rpc_line(&mut child_stdin, &new_req).await;
            } else if id_num == 2 {
                let sid = msg
                    .get("result")
                    .and_then(|r| r.get("sessionId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("acp-1")
                    .to_string();
                acp_session_id = Some(sid.clone());
                let prompt_req = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/prompt",
                    "params": {
                        "sessionId": sid,
                        "modelId": model_id,
                        "effort": effective_effort.as_str(),
                        "mode": mode.as_str(),
                        "prompt": [{ "type": "text", "text": full_prompt }]
                    }
                });
                let _ = write_rpc_line(&mut child_stdin, &prompt_req).await;
            } else if id_num == 3 {
                break;
            }
            continue;
        }

        let Some(method) = msg.get("method").and_then(|m| m.as_str()) else {
            continue;
        };

        match method {
            "session/update" => {
                let Some(upd) = msg.get("params").and_then(|p| p.get("update")) else {
                    continue;
                };
                let kind = upd
                    .get("sessionUpdate")
                    .and_then(|k| k.as_str())
                    .unwrap_or("");
                if kind == "agent_message_chunk" || kind == "agent_thought_chunk" {
                    let text = upd
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    if text.is_empty() {
                        continue;
                    }
                    let mut st = state.lock().await;
                    if !assistant_started {
                        assistant_started = true;
                        let init_msg = ChatMessage {
                            id: assistant_msg_id.clone(),
                            role: MessageRole::Assistant,
                            text: if kind == "agent_message_chunk" {
                                text.to_string()
                            } else {
                                String::new()
                            },
                            thought: if kind == "agent_thought_chunk" {
                                Some(text.to_string())
                            } else {
                                None
                            },
                            created_at_ms: now_ms(),
                        };
                        if let Some(rec) = st.sessions.get_mut(&session_id) {
                            rec.detail.messages.push(init_msg.clone());
                            rec.detail.summary.message_count += 1;
                            if kind == "agent_message_chunk" {
                                rec.detail.summary.last_message_preview = Some(text.to_string());
                            }
                        }
                        st.emit(HubPayload::MessageAppended {
                            session_id: session_id.clone(),
                            message: init_msg,
                        });
                    } else {
                        if let Some(rec) = st.sessions.get_mut(&session_id)
                            && let Some(m) = rec
                                .detail
                                .messages
                                .iter_mut()
                                .find(|m| m.id == assistant_msg_id)
                        {
                            if kind == "agent_message_chunk" {
                                m.text.push_str(text);
                                rec.detail.summary.last_message_preview =
                                    Some(m.text.chars().take(120).collect());
                            } else {
                                m.thought.get_or_insert_with(String::new).push_str(text);
                            }
                        }
                        st.emit(HubPayload::TurnDelta {
                            session_id: session_id.clone(),
                            message_id: assistant_msg_id.clone(),
                            text_delta: if kind == "agent_message_chunk" {
                                text.to_string()
                            } else {
                                String::new()
                            },
                            thought_delta: if kind == "agent_thought_chunk" {
                                Some(text.to_string())
                            } else {
                                None
                            },
                        });
                    }
                } else if kind == "usage_update" {
                    let used = upd.get("used").and_then(|u| u.as_u64()).unwrap_or(0);
                    let size = upd.get("size").and_then(|s| s.as_u64()).unwrap_or(350_000);
                    let mut st = state.lock().await;
                    if let Some(rec) = st.sessions.get_mut(&session_id) {
                        rec.detail.summary.context_tokens = used;
                        rec.detail.summary.max_context_tokens = size.max(1);
                    }
                }
            }
            "fs/read_text_file" => {
                let req_id = msg.get("id").cloned().unwrap_or(serde_json::Value::Null);
                let path_str = msg
                    .get("params")
                    .and_then(|p| p.get("path"))
                    .and_then(|p| p.as_str())
                    .unwrap_or("");
                let target_path = resolve_session_fs_path(&session_cwd, path_str);
                let reply = match read_regular_file_nofollow(
                    &target_path,
                    &allowed_roots,
                    MAX_ACP_FS_BYTES,
                ) {
                    Ok(content) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "content": content }
                    }),
                    Err(err) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32602, "message": err }
                    }),
                };
                let _ = write_rpc_line(&mut child_stdin, &reply).await;
            }
            "fs/write_text_file" => {
                let req_id = msg.get("id").cloned().unwrap_or(serde_json::Value::Null);
                let path_str = msg
                    .get("params")
                    .and_then(|p| p.get("path"))
                    .and_then(|p| p.as_str())
                    .unwrap_or("");
                let content = msg
                    .get("params")
                    .and_then(|p| p.get("content"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                let target_path = resolve_session_fs_path(&session_cwd, path_str);
                let reply = match write_regular_file_nofollow(
                    &target_path,
                    content.as_bytes(),
                    &allowed_roots,
                ) {
                    Ok(()) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {}
                    }),
                    Err(err) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32602, "message": err }
                    }),
                };
                let _ = write_rpc_line(&mut child_stdin, &reply).await;
            }
            "session/request_permission" => {
                let rpc_id = msg.get("id").cloned().unwrap_or(serde_json::Value::Null);
                let title = msg
                    .get("params")
                    .and_then(|p| p.get("toolCall"))
                    .and_then(|tc| tc.get("title"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("Approve tool execution?")
                    .to_string();
                let raw_opts = msg
                    .get("params")
                    .and_then(|p| p.get("options"))
                    .and_then(|o| o.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut option_map: Vec<(String, String)> = Vec::new();
                for o in &raw_opts {
                    if let Some(oid) = o.get("optionId").and_then(|v| v.as_str()) {
                        let label = o
                            .get("name")
                            .or_else(|| o.get("kind"))
                            .and_then(|v| v.as_str())
                            .unwrap_or(oid);
                        option_map.push((label.to_string(), oid.to_string()));
                    }
                }
                if option_map.is_empty() {
                    option_map.push(("Allow".into(), "allow_once".into()));
                    option_map.push(("Deny".into(), "reject_once".into()));
                }
                let labels: Vec<String> = option_map.iter().map(|(l, _)| l.clone()).collect();
                let (tx, rx) = oneshot::channel::<String>();
                {
                    let mut st = state.lock().await;
                    let req_id = st.alloc_id("dlg");
                    let toast_id = st.alloc_id("tst");
                    let now = now_ms();
                    let dialog = DialogRequest {
                        request_id: req_id.clone(),
                        session_id: session_id.clone(),
                        toast_id,
                        title: "Tool permission required".into(),
                        prompt: title,
                        options: labels,
                        created_at_ms: now,
                    };
                    st.dialog_waiters.insert(req_id, tx);
                    let ev = st.toast_engine.register_dialog(dialog.clone(), now);
                    st.emit_toast_event(ev);
                    st.emit(HubPayload::DialogRequested { dialog });
                    if let Some(rec) = st.sessions.get_mut(&session_id) {
                        rec.detail.summary.phase = SessionPhase::WaitingInput;
                        let summary = rec.detail.summary.clone();
                        st.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                let reply_val = match rx.await {
                    Ok(chosen_label) => match option_map
                        .iter()
                        .find(|(l, _)| l.eq_ignore_ascii_case(chosen_label.trim()))
                        .map(|(_, id)| id.clone())
                    {
                        Some(oid) => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": rpc_id,
                            "result": { "outcome": { "outcome": "selected", "optionId": oid } }
                        }),
                        None => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": rpc_id,
                            "result": { "outcome": { "outcome": "cancelled" } }
                        }),
                    },
                    Err(_) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "result": { "outcome": { "outcome": "cancelled" } }
                    }),
                };
                {
                    let mut st = state.lock().await;
                    if let Some(rec) = st.sessions.get_mut(&session_id)
                        && rec.detail.summary.phase == SessionPhase::WaitingInput
                    {
                        rec.detail.summary.phase = SessionPhase::Working;
                        let summary = rec.detail.summary.clone();
                        st.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                let _ = write_rpc_line(&mut child_stdin, &reply_val).await;
            }
            _ => {}
        }
    }

    drop(child_stdin);
    let drain_res = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = read_pipe_draining(reader, MAX_CHILD_PIPE_BYTES).await;
        let _ = child.wait().await;
    })
    .await;
    if drain_res.is_err()
        && let Some(pid) = child_pid
    {
        kill_process_group(pid);
    }

    if let Some(cid) = acp_session_id
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Some(brain_dir) = find_brain_dir(&home, &cid)
    {
        let margin = read_margin_summary(&brain_dir);
        let mut st = state.lock().await;
        if let Some(rec) = st.sessions.get_mut(&session_id) {
            rec.detail.summary.margin = margin;
        }
    }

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

async fn fail_turn(state: Arc<Mutex<HubState>>, session_id: String, reason: String) {
    let mut st = state.lock().await;
    let now = now_ms();
    {
        let Some(rec) = st.sessions.get_mut(&session_id) else {
            return;
        };
        rec.active_turn = None;
        rec.detail.summary.phase = SessionPhase::Failed;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.updated_at_ms = now;
    }
    cleanup_session_dialogs(&mut st, &session_id, now);
    let tid = st.alloc_id("tst");
    st.emit_toast(ToastRecord {
        id: tid,
        dedupe_key: Some(format!("turn-fail:{session_id}")),
        session_id: Some(session_id.clone()),
        severity: ToastSeverity::Error,
        title: "ACP turn failed".into(),
        body: reason,
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: now,
        updated_at_ms: now,
        expires_at_ms: Some(now + 6_000),
        resolved: false,
    });
    if let Some(summary) = st.sessions.get(&session_id).map(|r| r.detail.summary.clone()) {
        st.emit(HubPayload::SessionUpsert { session: summary });
    }
    st.idle_notify.notify_waiters();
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
        rec.detail.summary.phase = SessionPhase::Idle;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.updated_at_ms = now;
        rec.detail.summary.queued_switch.take()
    };
    cleanup_session_dialogs(&mut st, &session_id, now);

    if let Some(q) = promoted {
        let model = st.resolve_model(&q.model_id);
        if let Some(rec) = st.sessions.get_mut(&session_id) {
            rec.detail.summary.model_id = model.id.clone();
            rec.detail.summary.model_name = model.name.clone();
            rec.detail.summary.desired_effort = q.desired_effort;
            rec.detail.summary.effective_effort = q.effective_effort;
        }
        let tid = st.alloc_id("tst");
        st.emit_toast(ToastRecord {
            id: tid,
            dedupe_key: Some(format!("model-switch:{session_id}")),
            session_id: Some(session_id.clone()),
            severity: ToastSeverity::Info,
            title: format!("Switched to {}", model.name),
            body: format!("Queued model applied (effort: {})", q.effective_effort.as_str()),
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms: Some(now + 4_000),
            resolved: false,
        });
    }

    if let Some(summary) = st.sessions.get(&session_id).map(|r| r.detail.summary.clone()) {
        st.emit(HubPayload::SessionUpsert { session: summary });
    }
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
        rec.detail.summary.phase = SessionPhase::Aborted;
        rec.detail.summary.started_work_at_ms = None;
        rec.detail.summary.updated_at_ms = now;
    }
    cleanup_session_dialogs(st, session_id, now);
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
    rec.detail.summary.archived = true;
    rec.detail.summary.updated_at_ms = now;
    let summary = rec.detail.summary.clone();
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

    let wants_model_change = req
        .model_id
        .as_deref()
        .is_some_and(|mid| mid != cur_summary.model_id);
    let wants_effort_change = req
        .desired_effort
        .is_some_and(|eff| eff != cur_summary.desired_effort);
    let needs_switch_eval =
        wants_model_change || wants_effort_change || req.force_interrupt_expected_seq.is_some();

    if needs_switch_eval {
        let mut eval_summary = cur_summary.clone();
        if req.toggle_lock {
            eval_summary.model_locked_by = None;
        }
        let target_id = req
            .model_id
            .clone()
            .unwrap_or_else(|| cur_summary.model_id.clone());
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
            SwitchDecision::QueuedNextTurn(queued) => {
                let rec = st.sessions.get_mut(&id).unwrap();
                rec.detail.summary.desired_effort = desired_effort;
                rec.detail.summary.queued_switch = Some(queued);
            }
            SwitchDecision::AppliedImmediate {
                model_id,
                effective_effort,
            } => {
                if req.force_interrupt_expected_seq.is_some()
                    && matches!(
                        st.sessions[&id].detail.summary.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    )
                {
                    abort_session_turn(&mut st, &id);
                }
                let rec = st.sessions.get_mut(&id).unwrap();
                rec.detail.summary.model_id = model_id;
                rec.detail.summary.model_name = target_model.name;
                rec.detail.summary.desired_effort = desired_effort;
                rec.detail.summary.effective_effort = effective_effort;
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
    st.emit(HubPayload::SessionUpsert {
        session: summary.clone(),
    });
    st.idle_notify.notify_waiters();
    (StatusCode::OK, Json(summary)).into_response()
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
                        st.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                Some(ToastSideEffect::DialogReply { request_id, choice }) => {
                    if let Some(tx) = st.dialog_waiters.remove(&request_id) {
                        let _ = tx.send(choice.clone());
                    }
                    st.emit(HubPayload::DialogResolved { request_id, choice });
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

pub fn build_api_router(ctx: AppContext) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/bootstrap", get(bootstrap))
        .route("/v1/events", get(events_sse))
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/{id}", get(get_session))
        .route("/v1/sessions/{id}/activate", post(activate_session))
        .route("/v1/sessions/{id}/prompt", post(send_prompt))
        .route("/v1/sessions/{id}/cancel", post(cancel_turn))
        .route("/v1/sessions/{id}/archive", post(archive_session))
        .route("/v1/sessions/{id}/model", post(update_model))
        .route("/v1/dialogs/{request_id}/reply", post(reply_dialog))
        .route("/v1/toasts/{toast_id}/action", post(toast_action))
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

    let ctx = AppContext::new(
        &paths,
        Arc::new(SystemTailscaleProvider),
        Duration::from_millis(idle_ms),
        systemd_managed,
    )?;

    let quota_ctx = ctx.clone();
    tokio::spawn(async move {
        quota_ctx.refresh_quota_from_cli().await;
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
            for i in 0..300 {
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

        let (_, b1) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let empty_s1: SessionSummary = serde_json::from_str(&b1).unwrap();
        let (_, b2) = raw_http_post(addr, "/v1/sessions", r#"{"cwd":"/tmp"}"#, &hdrs).await;
        let s2: SessionSummary = serde_json::from_str(&b2).unwrap();

        let (act_code, _) =
            raw_http_post(addr, &format!("/v1/sessions/{}/activate", s2.id), "{}", &hdrs).await;
        assert_eq!(act_code, 200);
        assert!(!ctx.state.lock().await.sessions.contains_key(&empty_s1.id));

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
            r#"{"model_id":"claude-sonnet-4","desired_effort":"high","toggle_lock":false}"#,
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
                r#"{{"model_id":"claude-sonnet-4","desired_effort":"low","toggle_lock":false,"force_interrupt_expected_seq":{}}}"#,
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
            assert_eq!(after.model_id, "claude-sonnet-4");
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
                r#"{{"model_id":"gemini-2.5-pro","desired_effort":"medium","toggle_lock":false,"force_interrupt_expected_seq":{latest_seq}}}"#
            ),
            &hdrs,
        )
        .await;
        assert_eq!(f_code, 200);
        let f_sess: SessionSummary = serde_json::from_str(&f_body).unwrap();
        assert_eq!(f_sess.phase, SessionPhase::Aborted);
        assert_eq!(f_sess.model_id, "gemini-2.5-pro");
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
            r#"{"model_id":"claude-sonnet-4","toggle_lock":false}"#,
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
}
