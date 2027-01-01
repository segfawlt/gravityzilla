use crate::domain::auth::PeerScope;
use crate::providers::acp::{
    MAX_CHILD_PIPE_BYTES, apply_clean_worker_env, apply_terminal_env_overrides,
    configure_child_safety, kill_process_group, read_pipe_draining, read_proc_start_ticks,
    resolve_agy_agent_command, terminate_process_group,
};
use agy_core::model_catalog::{
    clean_antigravity_model_name, is_non_reasoning_orchestrator_id, sanitize_antigravity_models,
    split_antigravity_effort_variant,
};
use agy_core::security::{read_regular_file_nofollow, write_regular_file_nofollow};
use agy_core::server_config::AutoCompactConfig;
use agy_protocol::session::*;
use agy_protocol::wire::*;
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde_json::{self as sj, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering as O},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot, watch},
};

pub const MAX_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TERMINAL_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_QUEUED_PROMPTS: usize = 16;
pub const STEER_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

fn je(code: i64, m: impl Into<String>) -> JsonRpcError {
    JsonRpcError {
        code,
        message: m.into(),
        data: None,
    }
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn so(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(Into::into)
}

fn req_s<'a>(v: &'a Value, k: &str) -> Result<&'a str, JsonRpcError> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| je(-32602, format!("missing {k}")))
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug)]
pub enum AcpWorkerEvent {
    CatalogDiscovered {
        models: Vec<ModelEntry>,
    },
    CommandsUpdated {
        session_id: String,
        commands: Vec<String>,
    },
    AcpSessionBound {
        session_id: String,
        acp_session_id: String,
        reloaded: bool,
        replayed_user_turns: Option<usize>,
        originating_turn_msg_id: Option<String>,
        fallback_triggered: bool,
    },
    FallbackContextDelivered {
        session_id: String,
    },
    SessionInfoUpdated {
        session_id: String,
        title: Option<String>,
    },
    ConfigSynced {
        session_id: String,
        model_id: Option<String>,
        effort: Option<EffortLevel>,
        mode: Option<PermissionMode>,
    },
    PlanUpdated {
        session_id: String,
        steps: Vec<PlanStep>,
    },
    UsageUpdated {
        session_id: String,
        context_tokens: u64,
        max_context_tokens: Option<u64>,
    },
    TurnStarted {
        session_id: String,
        message_id: String,
        is_compact: bool,
    },
    TurnDelta {
        session_id: String,
        message_id: String,
        text_delta: String,
        thought_delta: Option<String>,
    },
    ToolCallUpsert {
        session_id: String,
        message_id: String,
        tool_call: ToolCallView,
    },
    BgTasksChanged {
        session_id: String,
        bg_tasks: Vec<BgTaskInfo>,
    },
    TurnCompleted {
        session_id: String,
        message_id: String,
        phase: SessionPhase,
        error: Option<String>,
        is_compact: bool,
    },
    PermissionRequested {
        dialog: DialogRequest,
        turn_message_id: Option<String>,
        responder: oneshot::Sender<String>,
    },
    ElicitationRequested {
        elicitation: ElicitationRequest,
        turn_message_id: Option<String>,
        responder: oneshot::Sender<ElicitationReplyRequest>,
    },
    Toast {
        session_id: Option<String>,
        severity: ToastSeverity,
        title: String,
        body: String,
    },
    AuthRequired {
        session_id: String,
        message: String,
        auth_methods: Vec<String>,
    },
    WorkerStarted {
        session_id: String,
        pid: u32,
        start_ticks: u64,
    },
    WorkerExited {
        session_id: String,
        pid: u32,
        unexpected: bool,
    },
}

use AcpWorkerEvent as E;

pub type PeerAuthTag = (Option<PathBuf>, PeerScope, u64);

#[derive(Debug, Clone, Default)]
pub struct AcpSessionInit {
    pub session_id: String,
    pub cwd: PathBuf,
    pub existing_acp_session_id: Option<String>,
    pub expected_user_turns: usize,
    pub min_expected_user_turns: Option<usize>,
    pub allow_missing_failed_turn: bool,
    pub force_fresh_session: bool,
    pub originating_turn_msg_id: Option<String>,
    pub needs_fallback_context: bool,
    pub suppress_fallback_toast: bool,
    pub model_id: String,
    pub effort: EffortLevel,
    pub mode: PermissionMode,
    pub peers_sock_path: Option<PathBuf>,
    pub peer_token: Option<String>,
    pub peer_auth_tag: PeerAuthTag,
    pub poteto_mode: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AcpPromptJob {
    pub message_id: String,
    pub text: String,
    pub attachments: Vec<AttachmentPayload>,
    pub is_compact: bool,
    pub context_prefix: Option<String>,
    pub fallback_context_prefix: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadedAcpSessionSnapshot {
    pub messages: Vec<ChatMessage>,
    pub title: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<EffortLevel>,
    pub mode: Option<PermissionMode>,
    pub context_tokens: Option<u64>,
    pub max_context_tokens: Option<u64>,
    pub discovered_models: Vec<ModelEntry>,
    pub replayed_user_turns: usize,
}

struct ReplayCapture {
    base_ms: u64,
    turn_seq: u64,
    replay_tc_seq: u64,
    messages: Vec<ChatMessage>,
    open_asst_idx: Option<usize>,
    title: Option<String>,
    model_id: Option<String>,
    effort: Option<EffortLevel>,
    mode: Option<PermissionMode>,
    context_tokens: Option<u64>,
    max_context_tokens: Option<u64>,
}

impl ReplayCapture {
    fn new(base_ms: u64) -> Self {
        Self {
            base_ms,
            turn_seq: 0,
            replay_tc_seq: 0,
            messages: Vec::new(),
            open_asst_idx: None,
            title: None,
            model_id: None,
            effort: None,
            mode: None,
            context_tokens: None,
            max_context_tokens: None,
        }
    }

    fn ensure_open_asst(&mut self) -> &mut ChatMessage {
        if let Some(idx) = self.open_asst_idx
            && idx < self.messages.len()
        {
            return &mut self.messages[idx];
        }
        let idx = self.messages.len();
        self.messages.push(ChatMessage {
            id: format!("rep-a-{}", self.turn_seq),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: self.base_ms,
            tool_calls: Vec::new(),
            is_recovered: true,
            telemetry: None,
        });
        self.open_asst_idx = Some(idx);
        &mut self.messages[idx]
    }
}

#[derive(Debug, Default, Clone)]
pub struct AutoCompactGate {
    pub post_compact_stale: bool,
    pub deferred_post_compact: Option<AcpPromptJob>,
}

impl AutoCompactGate {
    pub fn intercept_prompt(
        &mut self,
        job: AcpPromptJob,
        cfg: &AutoCompactConfig,
        prov: ProviderKind,
        tok: u64,
        cid: String,
    ) -> (AcpPromptJob, bool) {
        if cfg.enabled
            && prov == ProviderKind::AntigravityAcp
            && tok >= cfg.threshold_tokens
            && !self.post_compact_stale
            && !agy_protocol::session::is_compact_prompt_text(&job.text)
            && !job.is_compact
        {
            self.deferred_post_compact = Some(job);
            self.post_compact_stale = true;
            return (
                AcpPromptJob {
                    message_id: cid,
                    text: "/compact".into(),
                    attachments: vec![],
                    is_compact: true,
                    context_prefix: None,
                    fallback_context_prefix: None,
                },
                true,
            );
        }
        (job, false)
    }

    pub fn on_usage_update(&mut self, tok: u64, thr: u64) {
        if tok < thr {
            self.post_compact_stale = false;
        }
    }

    pub fn on_turn_finished(
        &mut self,
        is_compact: bool,
        ok: bool,
    ) -> Result<Option<AcpPromptJob>, String> {
        if !is_compact {
            self.post_compact_stale = false;
            return Ok(None);
        }
        if ok {
            Ok(self.deferred_post_compact.take())
        } else {
            self.deferred_post_compact = None;
            Err("Auto-compact failed or was cancelled; deferred prompt cleared".into())
        }
    }
}

#[derive(Default)]
struct TermBuf {
    out: Vec<u8>,
    trunc: bool,
}

struct ManagedTerm {
    pid: u32,
    buf: Arc<Mutex<TermBuf>>,
    exit_rx: watch::Receiver<Option<i32>>,
}

type PendingMap = Arc<Mutex<BTreeMap<u64, oneshot::Sender<Result<Value, JsonRpcError>>>>>;
type TermMap = Arc<Mutex<BTreeMap<String, ManagedTerm>>>;
type BgMap = Arc<Mutex<BTreeMap<String, BgTaskInfo>>>;
type WorkerMap = Arc<Mutex<BTreeMap<String, AcpWorkerHandle>>>;
type SpawnLockMap = Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>>;
type TurnCoordMap = Arc<Mutex<BTreeMap<String, Arc<SessionTurnCoord>>>>;

struct SessionTurnCoord {
    prompt_lock: tokio::sync::Mutex<()>,
    cancel_lock: tokio::sync::Mutex<()>,
}

impl SessionTurnCoord {
    fn new() -> Self {
        Self {
            prompt_lock: tokio::sync::Mutex::new(()),
            cancel_lock: tokio::sync::Mutex::new(()),
        }
    }
}

/// Updates the running count (clamped to 2) of trailing `\n` bytes across streamed text chunks.
pub(crate) fn count_trailing_nl(prev: u8, chunk: &str) -> u8 {
    let mut trail = 0usize;
    let mut all_nl = true;
    for b in chunk.bytes().rev() {
        if b == b'\n' {
            trail += 1;
            if trail >= 2 {
                return 2;
            }
        } else {
            all_nl = false;
            break;
        }
    }
    if all_nl {
        prev.saturating_add(trail as u8).min(2)
    } else {
        trail as u8
    }
}

/// Returns `""`, `"\n"`, or `"\n\n"` so `existing_trailing_nl + sep.len() + incoming_leading_nl >= 2`.
pub(crate) fn step_separator_newlines(existing_trailing_nl: u8, incoming: &str) -> &'static str {
    if incoming.is_empty() {
        return "";
    }
    let lead = incoming.bytes().take_while(|&b| b == b'\n').take(2).count() as u8;
    let total = existing_trailing_nl.saturating_add(lead);
    if total >= 2 {
        ""
    } else if total == 1 {
        "\n"
    } else {
        "\n\n"
    }
}

struct WorkerShared {
    session_id: String,
    cwd: PathBuf,
    stdin_tx: mpsc::Sender<Value>,
    pending: PendingMap,
    next_id: AtomicU64,
    terminals: TermMap,
    bg_tasks: BgMap,
    active_msg_id: Mutex<Option<String>>,
    has_emitted_text_in_turn: AtomicBool,
    saw_tool_since_text: AtomicBool,
    last_text_trailing_nl: AtomicU8,
    replaying: AtomicBool,
    in_replay_user_chunk: AtomicBool,
    last_replay_user_was_compact: AtomicBool,
    needs_fallback_context: AtomicBool,
    fell_back_from_load: AtomicBool,
    replayed_user_turns: AtomicU64,
    replay_capture: Mutex<Option<ReplayCapture>>,
    accepts_embedded_context: AtomicBool,
    acp_session_id: Mutex<Option<String>>,
    dead: AtomicBool,
    closing: AtomicBool,
    pid: u32,
    start_ticks: Option<u64>,
    peers_sock_path: Option<PathBuf>,
    peer_token: Option<String>,
    peer_auth_tag: PeerAuthTag,
    exit_notify: Arc<tokio::sync::Notify>,
    idle_notify: Option<Arc<tokio::sync::Notify>>,
    event_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
}

impl WorkerShared {
    async fn call(&self, method: &str, params: Value) -> Result<Value, JsonRpcError> {
        if self.dead.load(O::Acquire) {
            return Err(je(-32099, "worker closed"));
        }
        let id = self.next_id.fetch_add(1, O::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if self.stdin_tx.send(msg).await.is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(je(-32099, "stdin closed"));
        }
        rx.await.unwrap_or_else(|_| Err(je(-32099, "rpc dropped")))
    }

    async fn notify(&self, method: &str, params: Value) {
        let _ = self
            .stdin_tx
            .send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    fn emit(&self, ev: AcpWorkerEvent) {
        let _ = self.event_tx.send(ev);
    }

    fn terminate_all(&self) {
        let pids: Vec<u32> = self
            .terminals
            .lock()
            .unwrap()
            .values()
            .map(|t| t.pid)
            .collect();
        for p in pids {
            terminate_process_group(p);
        }
        terminate_process_group(self.pid);
    }

    fn notify_idle(&self) {
        if let Some(ref notify) = self.idle_notify {
            notify.notify_one();
        }
    }

    fn kill_all(&self) {
        let pids: Vec<u32> = self
            .terminals
            .lock()
            .unwrap()
            .values()
            .map(|t| t.pid)
            .collect();
        for p in pids {
            kill_process_group(p);
        }
        let had_terms = {
            let mut guard = self.terminals.lock().unwrap();
            let non_empty = !guard.is_empty();
            guard.clear();
            non_empty
        };
        if had_terms {
            self.notify_idle();
        }
        kill_process_group(self.pid);
    }

    async fn graceful_close(&self) {
        self.closing.store(true, O::Release);
        let acp_sid = self.acp_session_id.lock().unwrap().clone();
        if let Some(a) = acp_sid
            && !self.dead.load(O::Acquire)
        {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                self.call("session/close", json!({"sessionId": a})),
            )
            .await;
        }
        if !self.dead.load(O::Acquire) {
            self.terminate_all();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while !self.dead.load(O::Acquire) {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let _ = tokio::time::timeout(
                    deadline.saturating_duration_since(now),
                    self.exit_notify.notified(),
                )
                .await;
            }
        }
        self.kill_all();
    }

    fn emit_bg(&self) {
        let bg_tasks = self.bg_tasks.lock().unwrap().values().cloned().collect();
        self.emit(E::BgTasksChanged {
            session_id: self.session_id.clone(),
            bg_tasks,
        });
    }

    fn clear_bg_if_non_empty(&self) {
        let had_bg = {
            let mut m = self.bg_tasks.lock().unwrap();
            let had = !m.is_empty();
            m.clear();
            had
        };
        if had_bg {
            self.emit_bg();
        }
    }

    fn acp_sid(&self) -> String {
        self.acp_session_id
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct AcpWorkerHandle {
    shared: Arc<WorkerShared>,
}

impl AcpWorkerHandle {
    pub fn pid(&self) -> u32 {
        self.shared.pid
    }

    pub fn proc_start_ticks(&self) -> Option<u64> {
        self.shared.start_ticks
    }

    pub fn is_dead(&self) -> bool {
        self.shared.dead.load(O::Acquire)
    }

    pub fn is_idle(&self) -> bool {
        !self.is_dead()
            && self.shared.active_msg_id.lock().unwrap().is_none()
            && !self.has_running_terminals()
    }

    pub fn peer_auth_tag(&self) -> &PeerAuthTag {
        &self.shared.peer_auth_tag
    }

    pub fn has_running_terminals(&self) -> bool {
        let guard = self.shared.terminals.lock().unwrap();
        guard.values().any(|t| t.exit_rx.borrow().is_none())
    }

    pub fn acp_session_id(&self) -> Option<String> {
        self.shared.acp_session_id.lock().unwrap().clone()
    }

    pub fn bg_tasks(&self) -> Vec<BgTaskInfo> {
        self.shared
            .bg_tasks
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    pub fn reap_stale_bg_tasks(&self, max_age: Duration) {
        let cut = now_ms().saturating_sub(max_age.as_millis() as u64);
        let mut m = self.shared.bg_tasks.lock().unwrap();
        let n = m.len();
        m.retain(|_, t| t.updated_at_ms >= cut);
        let changed = m.len() != n;
        drop(m);
        if changed {
            self.shared.emit_bg();
        }
    }
}

#[derive(Clone)]
pub struct AcpWorkerManager {
    agent_override: Option<(PathBuf, Vec<String>)>,
    event_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    idle_notify: Option<Arc<tokio::sync::Notify>>,
    workers: WorkerMap,
    spawn_locks: SpawnLockMap,
    turn_coords: TurnCoordMap,
}

impl AcpWorkerManager {
    pub fn new(
        agent_override: Option<(PathBuf, Vec<String>)>,
        event_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    ) -> Self {
        Self {
            agent_override,
            event_tx,
            idle_notify: None,
            workers: Arc::new(Mutex::new(BTreeMap::new())),
            spawn_locks: Arc::new(Mutex::new(BTreeMap::new())),
            turn_coords: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn with_idle_notify(mut self, notify: Arc<tokio::sync::Notify>) -> Self {
        self.idle_notify = Some(notify);
        self
    }

    pub fn handle(&self, sid: &str) -> Option<AcpWorkerHandle> {
        self.workers.lock().unwrap().get(sid).cloned()
    }

    pub fn active_worker_count(&self) -> usize {
        self.workers
            .lock()
            .unwrap()
            .values()
            .filter(|h| !h.is_dead())
            .count()
    }

    pub fn has_running_terminals(&self) -> bool {
        let handles: Vec<AcpWorkerHandle> =
            self.workers.lock().unwrap().values().cloned().collect();
        handles
            .into_iter()
            .any(|h| !h.is_dead() && h.has_running_terminals())
    }

    pub fn reap_stale_bg_tasks(&self, max_age: Duration) {
        let handles: Vec<AcpWorkerHandle> =
            self.workers.lock().unwrap().values().cloned().collect();
        for h in handles {
            h.reap_stale_bg_tasks(max_age);
        }
    }

    fn session_spawn_lock(&self, sid: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.spawn_locks
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn session_turn_coord(&self, sid: &str) -> Arc<SessionTurnCoord> {
        self.turn_coords
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_insert_with(|| Arc::new(SessionTurnCoord::new()))
            .clone()
    }

    pub async fn ensure_worker(&self, init: &AcpSessionInit) -> Result<AcpWorkerHandle, String> {
        let spawn_lock = self.session_spawn_lock(&init.session_id);
        let _spawn_guard = spawn_lock.lock().await;

        let mut prev_acp_sid = None;
        if let Some(h) = self.handle(&init.session_id) {
            if init.force_fresh_session {
                let stale = {
                    let mut guard = self.workers.lock().unwrap();
                    if guard
                        .get(&init.session_id)
                        .is_some_and(|existing| Arc::ptr_eq(&existing.shared, &h.shared))
                    {
                        guard.remove(&init.session_id)
                    } else {
                        None
                    }
                };
                if let Some(old_h) = stale {
                    old_h.shared.graceful_close().await;
                }
            } else {
                prev_acp_sid = h.acp_session_id();
                if !h.is_dead() {
                    if h.peer_auth_tag() == &init.peer_auth_tag {
                        return Ok(h);
                    }
                    self.close_session(&init.session_id).await;
                }
            }
        }
        let mut effective_init = init.clone();
        if !effective_init.force_fresh_session && effective_init.existing_acp_session_id.is_none()
        {
            effective_init.existing_acp_session_id = prev_acp_sid;
        }
        let h = spawn_and_handshake(
            self.agent_override.clone(),
            &effective_init,
            self.event_tx.clone(),
            self.idle_notify.clone(),
            self.workers.clone(),
        )
        .await?;
        self.workers
            .lock()
            .unwrap()
            .insert(init.session_id.clone(), h.clone());
        Ok(h)
    }

    pub async fn send_prompt(
        &self,
        init: AcpSessionInit,
        job: AcpPromptJob,
    ) -> Result<(), String> {
        self.send_prompt_if_active(init, job, || true).await
    }

    pub async fn send_prompt_if_active<F>(
        &self,
        init: AcpSessionInit,
        job: AcpPromptJob,
        is_still_active: F,
    ) -> Result<(), String>
    where
        F: Fn() -> bool,
    {
        if !is_still_active() {
            return Ok(());
        }
        let coord = self.session_turn_coord(&init.session_id);
        let _prompt_guard = coord.prompt_lock.lock().await;
        if !is_still_active() {
            return Ok(());
        }
        let (mut h, mut retried) = (self.ensure_worker(&init).await?, false);
        if !is_still_active() {
            return Ok(());
        }
        let _ = self.event_tx.send(E::TurnStarted {
            session_id: init.session_id.clone(),
            message_id: job.message_id.clone(),
            is_compact: job.is_compact,
        });
        loop {
            if !is_still_active() {
                return Ok(());
            }
            {
                let mut active = h.shared.active_msg_id.lock().unwrap();
                if !is_still_active() {
                    return Ok(());
                }
                *active = Some(job.message_id.clone());
                h.shared.has_emitted_text_in_turn.store(false, O::Release);
                h.shared.saw_tool_since_text.store(false, O::Release);
                h.shared.last_text_trailing_nl.store(0, O::Release);
            }
            let mut prompt = Vec::with_capacity(job.attachments.len() + 2);
            let inject_fallback = !job.is_compact
                && job.context_prefix.is_none()
                && h.shared.needs_fallback_context.load(O::Acquire);
            let effective_ctx = job
                .context_prefix
                .as_deref()
                .or(if inject_fallback {
                    job.fallback_context_prefix.as_deref()
                } else {
                    None
                })
                .filter(|s| !s.is_empty());
            if let Some(ctx_md) = effective_ctx {
                if h.shared.accepts_embedded_context.load(O::Acquire) {
                    prompt.push(json!({
                        "type": "resource",
                        "resource": {
                            "uri": "context://conversation-so-far",
                            "mimeType": "text/markdown",
                            "text": ctx_md
                        }
                    }));
                } else {
                    prompt.push(json!({"type": "text", "text": ctx_md}));
                }
            }
            if !job.text.is_empty() || job.attachments.is_empty() {
                prompt.push(json!({"type": "text", "text": job.text}));
            }
            for a in &job.attachments {
                prompt.push(if a.mime_type.starts_with("image/") {
                    json!({"type": "image", "mimeType": a.mime_type, "data": a.base64_data})
                } else {
                    json!({
                        "type": "resource",
                        "resource": {
                            "uri": format!("attachment://{}", a.filename),
                            "mimeType": a.mime_type,
                            "blob": a.base64_data
                        }
                    })
                });
            }
            let res = h
                .shared
                .call(
                    "session/prompt",
                    json!({"sessionId": h.shared.acp_sid(), "prompt": prompt}),
                )
                .await;
            *h.shared.active_msg_id.lock().unwrap() = None;
            h.shared.has_emitted_text_in_turn.store(false, O::Release);
            h.shared.saw_tool_since_text.store(false, O::Release);
            h.shared.last_text_trailing_nl.store(0, O::Release);
            match res {
                Ok(v) => {
                    let phase = if s(&v, "stopReason") == "cancelled" {
                        h.shared.clear_bg_if_non_empty();
                        SessionPhase::Aborted
                    } else {
                        SessionPhase::Idle
                    };
                    if !job.is_compact
                        && phase == SessionPhase::Idle
                        && h.shared.needs_fallback_context.swap(false, O::AcqRel)
                    {
                        h.shared.emit(E::FallbackContextDelivered {
                            session_id: init.session_id.clone(),
                        });
                    }
                    h.shared.emit(E::TurnCompleted {
                        session_id: init.session_id,
                        message_id: job.message_id,
                        phase,
                        error: None,
                        is_compact: job.is_compact,
                    });
                    return Ok(());
                }
                Err(e) if e.code == -32099 && !retried && !h.shared.closing.load(O::Acquire) => {
                    if !is_still_active() {
                        return Ok(());
                    }
                    retried = true;
                    let retry_needs_fallback = h.shared.needs_fallback_context.load(O::Acquire);
                    let retry_after_load_fallback = h.shared.fell_back_from_load.load(O::Acquire);
                    {
                        let mut guard = self.workers.lock().unwrap();
                        if guard
                            .get(&init.session_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur.shared, &h.shared))
                        {
                            guard.remove(&init.session_id);
                        }
                    }
                    let mut retry_init = init.clone();
                    if retry_needs_fallback {
                        retry_init.needs_fallback_context = true;
                    }
                    if retry_after_load_fallback {
                        retry_init.existing_acp_session_id = None;
                        retry_init.force_fresh_session = true;
                        retry_init.suppress_fallback_toast = true;
                    }
                    match self.ensure_worker(&retry_init).await {
                        Ok(next_h) => h = next_h,
                        Err(spawn_err) => {
                            let _ = self.event_tx.send(E::TurnCompleted {
                                session_id: init.session_id,
                                message_id: job.message_id,
                                phase: SessionPhase::Failed,
                                error: Some(spawn_err.clone()),
                                is_compact: job.is_compact,
                            });
                            return Err(spawn_err);
                        }
                    }
                }
                Err(e) => {
                    h.shared.clear_bg_if_non_empty();
                    if e.code == -32000 {
                        h.shared.emit(E::AuthRequired {
                            session_id: init.session_id.clone(),
                            message: e.message.clone(),
                            auth_methods: vec![],
                        });
                    }
                    h.shared.emit(E::TurnCompleted {
                        session_id: init.session_id,
                        message_id: job.message_id,
                        phase: SessionPhase::Failed,
                        error: Some(e.message.clone()),
                        is_compact: job.is_compact,
                    });
                    return Err(e.message);
                }
            }
        }
    }

    pub async fn cancel_or_steer(&self, sid: &str) {
        self.cancel_or_steer_if(sid, |_| true).await;
    }

    pub async fn cancel_or_steer_if<F>(&self, sid: &str, should_cancel: F)
    where
        F: Fn(Option<&str>) -> bool,
    {
        let coord = self.session_turn_coord(sid);
        let _cancel_guard = coord.cancel_lock.lock().await;
        let dl = tokio::time::Instant::now() + STEER_CANCEL_TIMEOUT;
        let mut last_cancelled_msg: Option<String> = None;
        let mut cancelled_handle: Option<AcpWorkerHandle> = None;

        loop {
            if let Ok(prompt_guard) = coord.prompt_lock.try_lock() {
                drop(prompt_guard);
                return;
            }
            if let Some(h) = self.handle(sid) {
                if h.is_dead() {
                    return;
                }
                let active_id = h.shared.active_msg_id.lock().unwrap().clone();
                if let Some(ref cur) = active_id {
                    if !should_cancel(Some(cur.as_str())) {
                        return;
                    }
                    if last_cancelled_msg.as_deref() != Some(cur.as_str()) {
                        h.shared
                            .notify("session/cancel", json!({"sessionId": h.shared.acp_sid()}))
                            .await;
                        last_cancelled_msg = Some(cur.clone());
                        cancelled_handle = Some(h.clone());
                    }
                } else if !should_cancel(None) {
                    return;
                }
            }
            if tokio::time::Instant::now() >= dl {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        if let Some(h) = cancelled_handle.or_else(|| self.handle(sid)) {
            let cur_id = h.shared.active_msg_id.lock().unwrap().clone();
            if should_cancel(cur_id.as_deref()) {
                h.shared.closing.store(true, O::Release);
                h.shared.kill_all();
                let mut workers = self.workers.lock().unwrap();
                if workers
                    .get(sid)
                    .is_some_and(|existing| Arc::ptr_eq(&existing.shared, &h.shared))
                {
                    workers.remove(sid);
                }
            }
        }
    }

    pub async fn set_config_option(
        &self,
        sid: &str,
        cfg_id: &str,
        val: &str,
    ) -> Result<(), String> {
        let h = self.handle(sid).ok_or("worker not running")?;
        h.shared
            .call(
                "session/set_config_option",
                json!({"sessionId": h.shared.acp_sid(), "configId": cfg_id, "value": val}),
            )
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }

    pub async fn close_session(&self, sid: &str) {
        self.spawn_locks.lock().unwrap().remove(sid);
        self.turn_coords.lock().unwrap().remove(sid);
        let Some(h) = self.workers.lock().unwrap().remove(sid) else {
            return;
        };
        h.shared.graceful_close().await;
    }

    pub async fn close_idle_session(&self, sid: &str) {
        let handle_opt = {
            let mut guard = self.workers.lock().unwrap();
            if guard.get(sid).is_some_and(AcpWorkerHandle::is_idle) {
                guard.remove(sid)
            } else {
                None
            }
        };
        if let Some(h) = handle_opt {
            h.shared.graceful_close().await;
        }
    }

    pub async fn close_all_idle(&self) {
        let handles: Vec<AcpWorkerHandle> = {
            let mut guard = self.workers.lock().unwrap();
            let idle_keys: Vec<String> = guard
                .iter()
                .filter(|(_, h)| h.is_idle())
                .map(|(k, _)| k.clone())
                .collect();
            idle_keys
                .into_iter()
                .filter_map(|k| guard.remove(&k))
                .collect()
        };
        futures_util::future::join_all(handles.into_iter().map(|h| async move {
            h.shared.graceful_close().await;
        }))
        .await;
    }

    pub async fn close_all(&self) {
        let handles: Vec<AcpWorkerHandle> = {
            let mut guard = self.workers.lock().unwrap();
            let keys: Vec<String> = guard.keys().cloned().collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        futures_util::future::join_all(handles.into_iter().map(|h| async move {
            h.shared.graceful_close().await;
        }))
        .await;
    }

    pub async fn run_agy_command(&self, req: &AgyCommandRequest) -> Result<AgyCommandResponse, String> {
        let (tx, _rx) = mpsc::unbounded_channel();
        match req {
            AgyCommandRequest::Logout => {
                let (bin, _) = self
                    .agent_override
                    .clone()
                    .or_else(resolve_agy_agent_command)
                    .ok_or_else(|| "agy agent binary not found".to_string())?;
                let mut cmd = Command::new(bin);
                apply_clean_worker_env(&mut cmd, None, None);
                cmd.arg("logout")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                configure_child_safety(&mut cmd);
                let out = cmd.output().await.map_err(|e| format!("logout failed: {e}"))?;
                Ok(AgyCommandResponse {
                    message: if out.status.success() {
                        "Logged out of Antigravity CLI".into()
                    } else {
                        String::from_utf8_lossy(&out.stderr).trim().to_string()
                    },
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                })
            }
            AgyCommandRequest::AuthStatus => {
                let cwd = std::env::temp_dir();
                let (sh, mut child) = spawn_child_io(
                    self.agent_override.clone(),
                    "oneshot-auth".into(),
                    cwd,
                    true,
                    tx,
                    None,
                    None,
                    None,
                    None,
                    Default::default(),
                )?;
                let iv = sh
                    .call("initialize", json!({"protocolVersion": 1}))
                    .await
                    .map_err(|e| e.message);
                sh.kill_all();
                let _ = child.wait().await;
                let iv = iv?;
                let auth_methods = parse_auth(&iv);
                Ok(AgyCommandResponse {
                    message: format!("ACP ready ({} auth methods)", auth_methods.len()),
                    auth_methods,
                    saved_sessions: vec![],
                    loaded_session: None,
                })
            }
            AgyCommandRequest::ListSavedSessions { cwd } => {
                const MAX_LIST_PAGES: usize = 5;
                let p = PathBuf::from(cwd);
                let run_cwd = if p.is_dir() { p } else { std::env::temp_dir() };
                let (sh, mut child) = spawn_child_io(
                    self.agent_override.clone(),
                    "oneshot-list".into(),
                    run_cwd,
                    true,
                    tx,
                    None,
                    None,
                    None,
                    None,
                    Default::default(),
                )?;
                let _ = tokio::time::timeout(
                    Duration::from_secs(15),
                    sh.call("initialize", json!({"protocolVersion": 1})),
                )
                .await;
                let mut saved_sessions = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut cursor: Option<String> = None;
                let mut last_err: Option<String> = None;
                for _ in 0..MAX_LIST_PAGES {
                    let params = match cursor.as_deref() {
                        Some(cur) => json!({"cwd": cwd, "cursor": cur}),
                        None => json!({"cwd": cwd}),
                    };
                    let rpc_res = match tokio::time::timeout(
                        Duration::from_secs(15),
                        sh.call("session/list", params),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err(je(-32099, "session/list timed out")),
                    };
                    match rpc_res {
                        Ok(v) => {
                            for item in arr(&v, "sessions") {
                                let Some(acp_session_id) = item
                                    .get("sessionId")
                                    .or_else(|| item.get("id"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                else {
                                    continue;
                                };
                                if !seen.insert(acp_session_id.clone()) {
                                    continue;
                                }
                                saved_sessions.push(SavedAcpSessionEntry {
                                    title: item
                                        .get("title")
                                        .and_then(Value::as_str)
                                        .unwrap_or(&acp_session_id)
                                        .to_string(),
                                    acp_session_id,
                                    cwd: item
                                        .get("cwd")
                                        .and_then(Value::as_str)
                                        .unwrap_or(cwd.as_str())
                                        .to_string(),
                                    updated_at: so(item, "updatedAt"),
                                });
                            }
                            cursor = so(&v, "nextCursor").filter(|c| !c.trim().is_empty());
                            if cursor.is_none() {
                                break;
                            }
                        }
                        Err(e) => {
                            if saved_sessions.is_empty() {
                                last_err = Some(e.message);
                            }
                            break;
                        }
                    }
                }
                sh.kill_all();
                let _ = child.wait().await;
                if let Some(err) = last_err {
                    return Err(err);
                }
                Ok(AgyCommandResponse {
                    message: format!("Found {} saved ACP sessions", saved_sessions.len()),
                    auth_methods: vec![],
                    saved_sessions,
                    loaded_session: None,
                })
            }
            AgyCommandRequest::LoadSavedSession { acp_session_id, .. } => Ok(AgyCommandResponse {
                message: format!("Requested load of {acp_session_id}"),
                auth_methods: vec![],
                saved_sessions: vec![],
                loaded_session: None,
            }),
            AgyCommandRequest::GwReload
            | AgyCommandRequest::GwSave
            | AgyCommandRequest::RefreshQuota
            | AgyCommandRequest::RotatePeerKey
            | AgyCommandRequest::ReloadConfig => Ok(AgyCommandResponse {
                message: "Handled by hub".to_string(),
                auth_methods: vec![],
                saved_sessions: vec![],
                loaded_session: None,
            }),
        }
    }

    pub async fn load_saved_session_snapshot(
        &self,
        acp_session_id: &str,
        cwd: &Path,
    ) -> Result<LoadedAcpSessionSnapshot, String> {
        let (tx, _rx) = mpsc::unbounded_channel();
        let run_cwd = if cwd.is_dir() {
            cwd.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        let (sh, mut child) = spawn_child_io(
            self.agent_override.clone(),
            "oneshot-load".into(),
            run_cwd,
            true,
            tx,
            None,
            None,
            None,
            None,
            Default::default(),
        )?;
        let iv = match tokio::time::timeout(
            Duration::from_secs(15),
            sh.call("initialize", json!({"protocolVersion": 1})),
        )
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                sh.kill_all();
                let _ = child.wait().await;
                return Err(e.message);
            }
            Err(_) => {
                sh.kill_all();
                let _ = child.wait().await;
                return Err("initialize timed out".into());
            }
        };
        let can_load = iv
            .pointer("/agentCapabilities/loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !can_load {
            sh.kill_all();
            let _ = child.wait().await;
            return Err("Antigravity agent does not support session/load".into());
        }
        *sh.replay_capture.lock().unwrap() = Some(ReplayCapture::new(now_ms()));
        sh.replayed_user_turns.store(0, O::Release);
        sh.in_replay_user_chunk.store(false, O::Release);
        sh.last_replay_user_was_compact.store(false, O::Release);
        sh.replaying.store(true, O::Release);
        let lr = match tokio::time::timeout(
            Duration::from_secs(15),
            sh.call(
                "session/load",
                json!({"sessionId": acp_session_id, "cwd": cwd.to_string_lossy()}),
            ),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err(je(-32099, "session/load timed out")),
        };
        sh.replaying.store(false, O::Release);
        let rep = sh.replayed_user_turns.load(O::Acquire) as usize;
        let cap = sh.replay_capture.lock().unwrap().take();
        let sv = match lr {
            Ok(v) => v,
            Err(e) => {
                sh.kill_all();
                let _ = child.wait().await;
                return Err(e.message);
            }
        };
        let _ = tokio::time::timeout(
            Duration::from_millis(300),
            sh.call("session/close", json!({"sessionId": acp_session_id})),
        )
        .await;
        sh.kill_all();
        let _ = child.wait().await;

        let cap = cap.unwrap_or_else(|| ReplayCapture::new(now_ms()));
        let mut model_id = cap.model_id;
        let mut effort = cap.effort;
        let mut mode = cap.mode;
        if let Some(config_options) = sv.get("configOptions").and_then(Value::as_array) {
            if model_id.is_none()
                && let Some(opt) = find_config_option(config_options, "model")
            {
                let v = s(opt, "currentValue");
                if !v.is_empty() {
                    model_id = Some(v.into());
                }
            }
            if effort.is_none()
                && let Some(opt) = find_config_option(config_options, "thought_level")
            {
                effort = parse_effort(s(opt, "currentValue"));
            }
            if mode.is_none()
                && let Some(opt) = find_config_option(config_options, "mode")
            {
                mode = parse_mode(s(opt, "currentValue"));
            }
        }
        if model_id
            .as_deref()
            .is_some_and(is_non_reasoning_orchestrator_id)
        {
            effort = None;
        }
        let title = cap
            .title
            .or_else(|| so(&sv, "title").filter(|s| !s.trim().is_empty()));
        let discovered_models = parse_models(&sv);
        Ok(LoadedAcpSessionSnapshot {
            messages: cap.messages,
            title,
            model_id,
            effort,
            mode,
            context_tokens: cap.context_tokens,
            max_context_tokens: cap.max_context_tokens,
            discovered_models,
            replayed_user_turns: rep,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_child_io(
    ov: Option<(PathBuf, Vec<String>)>,
    sid: String,
    cwd: PathBuf,
    closing: bool,
    event_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    idle_notify: Option<Arc<tokio::sync::Notify>>,
    workers: Option<WorkerMap>,
    peers_sock_path: Option<&Path>,
    peer_token: Option<&str>,
    peer_auth_tag: PeerAuthTag,
) -> Result<(Arc<WorkerShared>, Child), String> {
    let (bin, args) = match ov {
        Some(p) => p,
        None => resolve_agy_agent_command().ok_or_else(|| "agy agent binary not found".to_string())?,
    };
    let mut cmd = Command::new(bin);
    apply_clean_worker_env(&mut cmd, peers_sock_path, peer_token);
    cmd.args(&args)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_safety(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("spawn: {e}"))?;
    let pid = child.id().unwrap_or(0);
    let start_ticks = read_proc_start_ticks(pid);
    let (mut sin, sout, serr) = (
        child.stdin.take().ok_or("no stdin")?,
        child.stdout.take().ok_or("no stdout")?,
        child.stderr.take().ok_or("no stderr")?,
    );
    let (stdin_tx, mut srx) = mpsc::channel::<Value>(128);
    tokio::spawn(async move {
        while let Some(v) = srx.recv().await {
            if let Ok(l) = sj::to_string(&v)
                && (sin.write_all(l.as_bytes()).await.is_err()
                    || sin.write_all(b"\n").await.is_err()
                    || sin.flush().await.is_err())
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        let _ = read_pipe_draining(serr, MAX_CHILD_PIPE_BYTES).await;
    });
    let sh = Arc::new(WorkerShared {
        session_id: sid,
        cwd,
        stdin_tx,
        pending: Default::default(),
        next_id: AtomicU64::new(1),
        terminals: Default::default(),
        bg_tasks: Default::default(),
        active_msg_id: Mutex::new(None),
        has_emitted_text_in_turn: AtomicBool::new(false),
        saw_tool_since_text: AtomicBool::new(false),
        last_text_trailing_nl: AtomicU8::new(0),
        replaying: AtomicBool::new(false),
        in_replay_user_chunk: AtomicBool::new(false),
        last_replay_user_was_compact: AtomicBool::new(false),
        needs_fallback_context: AtomicBool::new(false),
        fell_back_from_load: AtomicBool::new(false),
        replayed_user_turns: AtomicU64::new(0),
        replay_capture: Mutex::new(None),
        accepts_embedded_context: AtomicBool::new(false),
        acp_session_id: Mutex::new(None),
        dead: AtomicBool::new(false),
        closing: AtomicBool::new(closing),
        pid,
        start_ticks,
        peers_sock_path: peers_sock_path.map(Path::to_path_buf),
        peer_token: peer_token.map(str::to_string),
        peer_auth_tag,
        exit_notify: Arc::new(tokio::sync::Notify::new()),
        idle_notify,
        event_tx,
    });
    let rs = sh.clone();
    tokio::spawn(async move {
        let (mut r, mut buf) = (BufReader::new(sout), Vec::with_capacity(4096));
        while let Ok(Some(l)) = read_bounded_line(&mut r, &mut buf, MAX_NDJSON_LINE_BYTES).await {
            if let Ok(m) = sj::from_slice::<Value>(&l) {
                handle_incoming(rs.clone(), m, Some(&l));
            }
        }
        rs.dead.store(true, O::Release);
        rs.exit_notify.notify_waiters();
        let unexpected = !rs.closing.load(O::Acquire);
        for (_, tx) in std::mem::take(&mut *rs.pending.lock().unwrap()) {
            let _ = tx.send(Err(je(-32099, "acp stdout EOF")));
        }
        rs.kill_all();
        rs.bg_tasks.lock().unwrap().clear();
        if let Some(ws) = workers {
            let was_current = {
                let mut guard = ws.lock().unwrap();
                let matches_self = guard
                    .get(&rs.session_id)
                    .is_some_and(|existing| Arc::ptr_eq(&existing.shared, &rs));
                if unexpected && matches_self {
                    guard.remove(&rs.session_id);
                }
                matches_self
            };
            if was_current {
                rs.emit_bg();
            }
            rs.emit(E::WorkerExited {
                session_id: rs.session_id.clone(),
                pid: rs.pid,
                unexpected,
            });
        }
    });
    Ok((sh, child))
}

async fn spawn_and_handshake(
    ov: Option<(PathBuf, Vec<String>)>,
    init: &AcpSessionInit,
    tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    idle_notify: Option<Arc<tokio::sync::Notify>>,
    workers: WorkerMap,
) -> Result<AcpWorkerHandle, String> {
    let (sh, mut child) = spawn_child_io(
        ov,
        init.session_id.clone(),
        init.cwd.clone(),
        false,
        tx,
        idle_notify,
        Some(workers),
        init.peers_sock_path.as_deref(),
        init.peer_token.as_deref(),
        init.peer_auth_tag.clone(),
    )?;
    if sh.pid > 0 {
        sh.emit(E::WorkerStarted {
            session_id: init.session_id.clone(),
            pid: sh.pid,
            start_ticks: sh.start_ticks.unwrap_or(0),
        });
    }
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    let iv = match sh
        .call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": true, "writeTextFile": true},
                    "terminal": true,
                    "elicitation": {"form": true, "url": true}
                }
            }),
        )
        .await
    {
        Ok(v) => v,
        Err(e) => {
            if e.code == -32000 {
                sh.emit(E::AuthRequired {
                    session_id: init.session_id.clone(),
                    message: e.message.clone(),
                    auth_methods: vec![],
                });
            }
            sh.closing.store(true, O::Release);
            sh.kill_all();
            return Err(e.message);
        }
    };
    let auth_methods = parse_auth(&iv);
    let accepts_ctx = iv
        .pointer("/agentCapabilities/promptCapabilities/embeddedContext")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    sh.accepts_embedded_context.store(accepts_ctx, O::Release);
    let can_load = iv
        .pointer("/agentCapabilities/loadSession")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    sh.needs_fallback_context
        .store(init.needs_fallback_context, O::Release);
    sh.fell_back_from_load.store(false, O::Release);
    let cwd_s = init.cwd.to_string_lossy();
    let (acp_sid, sv, reloaded, replayed_opt, fallback_triggered) = if let Some(saved) =
        &init.existing_acp_session_id
        && can_load
    {
        sh.replayed_user_turns.store(0, O::Release);
        sh.in_replay_user_chunk.store(false, O::Release);
        sh.last_replay_user_was_compact.store(false, O::Release);
        sh.replaying.store(true, O::Release);
        let lr = sh
            .call("session/load", json!({"sessionId": saved, "cwd": cwd_s}))
            .await;
        sh.replaying.store(false, O::Release);
        let rep = sh.replayed_user_turns.load(O::Acquire) as usize;
        let base_min = init
            .min_expected_user_turns
            .unwrap_or(init.expected_user_turns)
            .min(init.expected_user_turns);
        let effective_min =
            if init.allow_missing_failed_turn && init.min_expected_user_turns.is_none() {
                base_min.saturating_sub(1)
            } else {
                base_min
            };
        let div = rep < effective_min || rep > init.expected_user_turns;
        match lr {
            Ok(v) if !div => (saved.clone(), v, true, Some(rep), false),
            Err(e) if e.code == -32000 => {
                sh.emit(E::AuthRequired {
                    session_id: init.session_id.clone(),
                    message: e.message.clone(),
                    auth_methods,
                });
                sh.closing.store(true, O::Release);
                sh.kill_all();
                return Err(e.message);
            }
            other => {
                let _ = sh.call("session/close", json!({"sessionId": saved})).await;
                let fresh = sh
                    .call("session/new", json!({"cwd": cwd_s}))
                    .await
                    .map_err(|e| e.message)?;
                sh.needs_fallback_context.store(true, O::Release);
                sh.fell_back_from_load.store(true, O::Release);
                if !init.suppress_fallback_toast {
                    let (title, body) = match other {
                        Ok(_) => (
                            "Reopened fresh ACP session (saved state diverged)".into(),
                            format!(
                                "Saved {saved} replayed {rep} user turns; expected {effective_min}..={} — forwarding chat history",
                                init.expected_user_turns
                            ),
                        ),
                        Err(e) => (
                            "Reopened fresh ACP session (saved session unavailable)".into(),
                            format!(
                                "Saved {saved} could not be loaded ({}) — forwarding chat history",
                                e.message
                            ),
                        ),
                    };
                    sh.emit(E::Toast {
                        session_id: Some(init.session_id.clone()),
                        severity: ToastSeverity::Warning,
                        title,
                        body,
                    });
                }
                (s(&fresh, "sessionId").into(), fresh, false, None, true)
            }
        }
    } else {
        let fresh = sh
            .call("session/new", json!({"cwd": cwd_s}))
            .await
            .map_err(|e| e.message)?;
        (
            s(&fresh, "sessionId").into(),
            fresh,
            false,
            None,
            init.needs_fallback_context,
        )
    };
    *sh.acp_session_id.lock().unwrap() = Some(acp_sid.clone());
    if init.poteto_mode
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
    {
        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        if let Err(e) = agy_core::pstack::set_session_poteto_mode(&home, &acp_sid, true, now_sec) {
            eprintln!("agy-hub: failed to pre-seed poteto_mode for {acp_sid}: {e}");
        }
    }
    let models = parse_models(&sv);
    let target_model_efforts: Option<Vec<EffortLevel>> = models
        .iter()
        .find(|m| m.id == init.model_id)
        .map(|m| m.supported_efforts.clone());
    if !models.is_empty() {
        sh.emit(E::CatalogDiscovered { models });
    }
    sh.emit(E::AcpSessionBound {
        session_id: init.session_id.clone(),
        acp_session_id: acp_sid.clone(),
        reloaded,
        replayed_user_turns: replayed_opt,
        originating_turn_msg_id: init.originating_turn_msg_id.clone(),
        fallback_triggered,
    });
    if let Some(config_options) = sv.get("configOptions").and_then(Value::as_array) {
        if !init.model_id.is_empty() {
            let _ = sh
                .call(
                    "session/set_config_option",
                    json!({"sessionId": acp_sid, "configId": "model", "value": init.model_id}),
                )
                .await;
        }
        let target_allows_effort = match target_model_efforts.as_deref() {
            Some(effs) => effs.contains(&init.effort),
            None => find_config_option(config_options, "model")
                .is_some_and(|o| s(o, "currentValue") == init.model_id),
        };
        if !is_non_reasoning_orchestrator_id(&init.model_id)
            && target_allows_effort
            && let Some(thought_opt) = find_config_option(config_options, "thought_level")
        {
            let eff = init.effort.as_str();
            let choices = flatten_config_choices(arr(thought_opt, "options"));
            let allowed = choices.is_empty()
                || choices.iter().any(|item| {
                    item.get("value")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        == Some(eff)
                });
            if !eff.is_empty() && allowed {
                let cfg_id = {
                    let id = s(thought_opt, "id");
                    if id.is_empty() { "thought_level" } else { id }
                };
                let _ = sh
                    .call(
                        "session/set_config_option",
                        json!({"sessionId": acp_sid, "configId": cfg_id, "value": eff}),
                    )
                    .await;
            }
        }
        if !init.mode.as_str().is_empty() {
            let _ = sh
                .call(
                    "session/set_config_option",
                    json!({"sessionId": acp_sid, "configId": "mode", "value": init.mode.as_str()}),
                )
                .await;
        }
    }
    Ok(AcpWorkerHandle { shared: sh })
}

pub(crate) async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    buf.clear();
    let mut over = false;
    loop {
        let a = r.fill_buf().await?;
        if a.is_empty() {
            return Ok((!buf.is_empty() && !over).then(|| std::mem::take(buf)));
        }
        if let Some(p) = a.iter().position(|&b| b == b'\n') {
            if !over && buf.len() + p <= max {
                buf.extend_from_slice(&a[..p]);
            } else {
                over = true;
            }
            r.consume(p + 1);
            if over {
                buf.clear();
                over = false;
                continue;
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(std::mem::take(buf)));
        }
        let n = a.len();
        if !over && buf.len() + n <= max {
            buf.extend_from_slice(a);
        } else {
            over = true;
            buf.clear();
        }
        r.consume(n);
    }
}

struct OrderedKeys(Vec<String>);

impl<'de> Deserialize<'de> for OrderedKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KeysVisitor;
        impl<'de> Visitor<'de> for KeysVisitor {
            type Value = OrderedKeys;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some((k, _)) = map.next_entry::<String, IgnoredAny>()? {
                    keys.push(k);
                }
                Ok(OrderedKeys(keys))
            }
        }
        deserializer.deserialize_map(KeysVisitor)
    }
}

#[derive(Deserialize, Default)]
struct RawElicitSchema {
    #[serde(default)]
    properties: Option<OrderedKeys>,
}

#[derive(Deserialize, Default)]
struct RawElicitParams {
    #[serde(default, rename = "requestedSchema")]
    requested_schema: Option<RawElicitSchema>,
}

#[derive(Deserialize, Default)]
struct RawElicitLine {
    #[serde(default)]
    params: Option<RawElicitParams>,
}

fn extract_elicit_property_order(raw_line: &[u8]) -> Option<Vec<String>> {
    let parsed: RawElicitLine = sj::from_slice(raw_line).ok()?;
    let keys = parsed.params?.requested_schema?.properties?.0;
    if keys.is_empty() {
        None
    } else {
        Some(keys)
    }
}

fn handle_incoming(sh: Arc<WorkerShared>, m: Value, raw_line: Option<&[u8]>) {
    let method = m.get("method").and_then(Value::as_str);
    let raw_id = m.get("id").filter(|v| v.is_number() || v.is_string()).cloned();
    match (method, raw_id) {
        (None, Some(id_val)) => {
            if let Some(id) = id_val.as_u64()
                && let Some(tx) = sh.pending.lock().unwrap().remove(&id)
            {
                let r = m.get("error").map_or_else(
                    || Ok(m.get("result").cloned().unwrap_or(Value::Null)),
                    |e| {
                        Err(JsonRpcError {
                            code: e.get("code").and_then(Value::as_i64).unwrap_or(-32000),
                            message: s(e, "message").into(),
                            data: e.get("data").cloned(),
                        })
                    },
                );
                let _ = tx.send(r);
            }
        }
        (Some("session/update"), None) => handle_update(&sh, m.get("params").unwrap_or(&Value::Null)),
        (Some(meth), Some(id_val)) => {
            let prop_order = if meth == "elicitation/create" {
                raw_line.and_then(extract_elicit_property_order)
            } else {
                None
            };
            let (p, meth) = (
                m.get("params").cloned().unwrap_or(Value::Null),
                meth.to_string(),
            );
            tokio::spawn(async move {
                let r = match handle_agent_req_with_order(&sh, &meth, p, prop_order.as_deref()).await {
                    Ok(v) => json!({"jsonrpc": "2.0", "id": id_val, "result": v}),
                    Err(e) => {
                        json!({"jsonrpc": "2.0", "id": id_val, "error": {"code": e.code, "message": e.message}})
                    }
                };
                let _ = sh.stdin_tx.send(r).await;
            });
        }
        _ => {}
    }
}

fn extract_replay_text(u: &Value) -> String {
    if let Some(t) = u
        .pointer("/content/text")
        .or_else(|| u.get("text"))
        .and_then(Value::as_str)
    {
        return t.to_string();
    }
    if let Some(blocks) = u.get("content").and_then(Value::as_array) {
        return blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

fn handle_update(sh: &WorkerShared, params: &Value) {
    let u = params.get("update").unwrap_or(params);
    let kind = s(u, "sessionUpdate");
    if sh.replaying.load(O::Acquire) {
        match kind {
            "user_message" => {
                sh.in_replay_user_chunk.store(false, O::Relaxed);
                sh.last_replay_user_was_compact.store(false, O::Relaxed);
                sh.replayed_user_turns.fetch_add(1, O::Relaxed);
                if let Some(cap) = sh.replay_capture.lock().unwrap().as_mut() {
                    cap.turn_seq += 1;
                    cap.open_asst_idx = None;
                    cap.messages.push(ChatMessage {
                        id: format!("rep-u-{}", cap.turn_seq),
                        role: MessageRole::User,
                        text: extract_replay_text(u),
                        thought: None,
                        created_at_ms: cap.base_ms,
                        tool_calls: Vec::new(),
                        is_recovered: true,
                        telemetry: None,
                    });
                }
            }
            "user_message_chunk" => {
                let txt = extract_replay_text(u);
                let is_compact_chunk = agy_protocol::session::is_compact_prompt_text(&txt);
                let was_in_user = sh.in_replay_user_chunk.swap(true, O::Relaxed);
                let prev_was_compact = sh.last_replay_user_was_compact.load(O::Relaxed);
                let starts_new_turn = !was_in_user
                    || (prev_was_compact
                        && !txt.is_empty()
                        && !txt.starts_with(char::is_whitespace));
                if !txt.is_empty() {
                    sh.last_replay_user_was_compact
                        .store(is_compact_chunk, O::Relaxed);
                }
                if starts_new_turn {
                    sh.replayed_user_turns.fetch_add(1, O::Relaxed);
                }
                if let Some(cap) = sh.replay_capture.lock().unwrap().as_mut() {
                    if starts_new_turn {
                        cap.turn_seq += 1;
                        cap.open_asst_idx = None;
                        cap.messages.push(ChatMessage {
                            id: format!("rep-u-{}", cap.turn_seq),
                            role: MessageRole::User,
                            text: String::new(),
                            thought: None,
                            created_at_ms: cap.base_ms,
                            tool_calls: Vec::new(),
                            is_recovered: true,
                            telemetry: None,
                        });
                    }
                    if !txt.is_empty()
                        && let Some(msg) = cap
                            .messages
                            .last_mut()
                            .filter(|m| m.role == MessageRole::User)
                    {
                        msg.text.push_str(&txt);
                    }
                }
            }
            other => {
                sh.in_replay_user_chunk.store(false, O::Relaxed);
                sh.last_replay_user_was_compact.store(false, O::Relaxed);
                if let Some(cap) = sh.replay_capture.lock().unwrap().as_mut() {
                    match other {
                        "agent_message_chunk" => {
                            let txt = extract_replay_text(u);
                            if !txt.is_empty() {
                                cap.ensure_open_asst().text.push_str(&txt);
                            }
                        }
                        "agent_thought_chunk" => {
                            let txt = extract_replay_text(u);
                            if !txt.is_empty() {
                                cap.ensure_open_asst()
                                    .thought
                                    .get_or_insert_with(String::new)
                                    .push_str(&txt);
                            }
                        }
                        "tool_call" | "tool_call_update" => {
                            let tid = u
                                .get("toolCallId")
                                .or_else(|| u.get("id"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    cap.replay_tc_seq += 1;
                                    format!("tc-{}", cap.replay_tc_seq)
                                });
                            let (tc, _) = classify_tool_call(&tid, u);
                            let msg = cap.ensure_open_asst();
                            if let Some(pos) = msg.tool_calls.iter().position(|t| t.id == tc.id) {
                                msg.tool_calls[pos].merge_update(tc);
                            } else {
                                msg.tool_calls.push(tc.with_fallbacks());
                            }
                        }
                        "session_info_update" => {
                            if let Some(t) = so(u, "title").filter(|s| !s.trim().is_empty()) {
                                cap.title = Some(t);
                            }
                        }
                        "config_option_update" => {
                            for o in arr(u, "configOptions") {
                                let key = {
                                    let cat = s(o, "category");
                                    if cat.is_empty() { s(o, "id") } else { cat }
                                };
                                match key {
                                    "model" => {
                                        let v = s(o, "currentValue");
                                        if !v.is_empty() {
                                            cap.model_id = Some(v.into());
                                        }
                                    }
                                    "thought_level" | "effort" => {
                                        if let Some(eff) = parse_effort(s(o, "currentValue")) {
                                            cap.effort = Some(eff);
                                        }
                                    }
                                    "mode" => {
                                        if let Some(m) = parse_mode(s(o, "currentValue")) {
                                            cap.mode = Some(m);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if cap
                                .model_id
                                .as_deref()
                                .is_some_and(is_non_reasoning_orchestrator_id)
                            {
                                cap.effort = None;
                            }
                        }
                        "current_mode_update" => {
                            if let Some(m) = parse_mode(s(u, "currentModeId")) {
                                cap.mode = Some(m);
                            }
                        }
                        "usage_update" => {
                            if let Some(used) = u
                                .get("used")
                                .or_else(|| u.get("contextTokens"))
                                .and_then(Value::as_u64)
                            {
                                cap.context_tokens = Some(used);
                            }
                            if let Some(size) = u
                                .get("size")
                                .or_else(|| u.get("maxContextTokens"))
                                .and_then(Value::as_u64)
                            {
                                cap.max_context_tokens = Some(size);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        return;
    }
    let sid = sh.session_id.clone();
    let msg_id = sh.active_msg_id.lock().unwrap().clone().unwrap_or_default();
    let ev = match kind {
        "agent_message_chunk" | "agent_thought_chunk" => {
            let t = u
                .pointer("/content/text")
                .or_else(|| u.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if t.is_empty() {
                return;
            }
            let (text_delta, thought_delta) = if kind == "agent_thought_chunk" {
                (String::new(), Some(t.into()))
            } else {
                let has_prev = sh.has_emitted_text_in_turn.load(O::Acquire);
                let prev_nl = if has_prev {
                    sh.last_text_trailing_nl.load(O::Acquire)
                } else {
                    0
                };
                let mut delta = String::new();
                if sh.saw_tool_since_text.swap(false, O::AcqRel) && has_prev {
                    delta.push_str(step_separator_newlines(prev_nl, t));
                }
                delta.push_str(t);
                sh.last_text_trailing_nl
                    .store(count_trailing_nl(prev_nl, &delta), O::Release);
                sh.has_emitted_text_in_turn.store(true, O::Release);
                (delta, None)
            };
            E::TurnDelta {
                session_id: sid,
                message_id: msg_id,
                text_delta,
                thought_delta,
            }
        }
        "tool_call" | "tool_call_update" => {
            let tid = u
                .get("toolCallId")
                .or_else(|| u.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("tc");
            let (tc, bg) = classify_tool_call(tid, u);
            if let Some(t) = bg {
                sh.bg_tasks.lock().unwrap().insert(t.id.clone(), t);
                sh.emit_bg();
            } else if matches!(tc.status.as_str(), "completed" | "failed" | "error")
                && sh.bg_tasks.lock().unwrap().remove(tid).is_some()
            {
                sh.emit_bg();
            }
            if sh.has_emitted_text_in_turn.load(O::Acquire) {
                sh.saw_tool_since_text.store(true, O::Release);
            }
            E::ToolCallUpsert {
                session_id: sid,
                message_id: msg_id,
                tool_call: tc,
            }
        }
        "config_option_update" => {
            let (mut model_id, mut effort, mut mode) = (None, None, None);
            for o in arr(u, "configOptions") {
                let key = {
                    let cat = s(o, "category");
                    if cat.is_empty() { s(o, "id") } else { cat }
                };
                match key {
                    "model" => model_id = Some(s(o, "currentValue").into()),
                    "thought_level" | "effort" => effort = parse_effort(s(o, "currentValue")),
                    "mode" => mode = parse_mode(s(o, "currentValue")),
                    _ => {}
                }
            }
            if model_id
                .as_deref()
                .is_some_and(is_non_reasoning_orchestrator_id)
            {
                effort = None;
            }
            E::ConfigSynced {
                session_id: sid,
                model_id,
                effort,
                mode,
            }
        }
        "current_mode_update" => E::ConfigSynced {
            session_id: sid,
            model_id: None,
            effort: None,
            mode: parse_mode(s(u, "currentModeId")),
        },
        "available_commands_update" => E::CommandsUpdated {
            session_id: sid,
            commands: arr(u, "availableCommands")
                .iter()
                .filter_map(|v| so(v, "name"))
                .collect(),
        },
        "session_info_update" => E::SessionInfoUpdated {
            session_id: sid,
            title: so(u, "title"),
        },
        "plan" => E::PlanUpdated {
            session_id: sid,
            steps: arr(u, "entries")
                .iter()
                .map(|v| PlanStep {
                    text: v
                        .get("content")
                        .or_else(|| v.get("title"))
                        .or_else(|| v.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    status: v
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending")
                        .into(),
                })
                .collect(),
        },
        "usage_update" => E::UsageUpdated {
            session_id: sid,
            context_tokens: u
                .get("used")
                .or_else(|| u.get("contextTokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            max_context_tokens: u
                .get("size")
                .or_else(|| u.get("maxContextTokens"))
                .and_then(Value::as_u64),
        },
        _ => return,
    };
    sh.emit(ev);
}

#[cfg(test)]
async fn handle_agent_req(
    sh: &Arc<WorkerShared>,
    meth: &str,
    p: Value,
) -> Result<Value, JsonRpcError> {
    handle_agent_req_with_order(sh, meth, p, None).await
}

async fn handle_agent_req_with_order(
    sh: &Arc<WorkerShared>,
    meth: &str,
    p: Value,
    prop_order: Option<&[String]>,
) -> Result<Value, JsonRpcError> {
    let allowed = std::slice::from_ref(&sh.cwd);
    match meth {
        "fs/read_text_file" => {
            let raw_p = Path::new(req_s(&p, "path")?);
            let full = if raw_p.is_absolute() { raw_p.to_path_buf() } else { sh.cwd.join(raw_p) };
            let content = read_regular_file_nofollow(&full, allowed, 16 * 1024 * 1024)
                .map_err(|e| je(-32602, e))?;
            Ok(json!({"content": content}))
        }
        "fs/write_text_file" => {
            let raw_p = Path::new(req_s(&p, "path")?);
            let full = if raw_p.is_absolute() { raw_p.to_path_buf() } else { sh.cwd.join(raw_p) };
            write_regular_file_nofollow(&full, req_s(&p, "content")?.as_bytes(), allowed)
                .map_err(|e| je(-32602, e))?;
            Ok(json!({}))
        }
        "terminal/create" => {
            let cwd = validate_terminal_cwd(&sh.cwd, p.get("cwd").and_then(Value::as_str))
                .map_err(|e| je(-32602, e))?;
            let mut cmd = Command::new(req_s(&p, "command")?);
            let extra_env = arr(&p, "env").iter().filter_map(|item| {
                Some((
                    item.get("name").and_then(Value::as_str)?,
                    item.get("value").and_then(Value::as_str)?,
                ))
            });
            apply_terminal_env_overrides(
                &mut cmd,
                std::env::vars_os(),
                extra_env,
                sh.peers_sock_path.as_deref(),
                sh.peer_token.as_deref(),
            );
            cmd.args(arr(&p, "args").iter().filter_map(Value::as_str))
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            configure_child_safety(&mut cmd);
            let mut ch = cmd.spawn().map_err(|e| je(-32001, e.to_string()))?;
            let (pid, buf) = (ch.id().unwrap_or(0), Arc::new(Mutex::new(TermBuf::default())));
            let tid = format!("term-{pid}-{}", now_ms());
            let (etx, exit_rx) = watch::channel(None);
            if let Some(o) = ch.stdout.take() {
                tokio::spawn(drain_term(o, buf.clone()));
            }
            if let Some(e) = ch.stderr.take() {
                tokio::spawn(drain_term(e, buf.clone()));
            }
            let sh_term = sh.clone();
            tokio::spawn(async move {
                let _ = etx.send(ch.wait().await.ok().and_then(|st| st.code()));
                sh_term.notify_idle();
            });
            sh.terminals
                .lock()
                .unwrap()
                .insert(tid.clone(), ManagedTerm { pid, buf, exit_rx });
            Ok(json!({"terminalId": tid}))
        }
        "terminal/output" => {
            let tid = req_s(&p, "terminalId")?;
            let m = sh.terminals.lock().unwrap();
            let t = m
                .get(tid)
                .ok_or_else(|| je(-32602, "unknown terminalId"))?;
            let b = t.buf.lock().unwrap();
            Ok(json!({
                "output": String::from_utf8_lossy(&b.out),
                "truncated": b.trunc,
                "exitStatus": (*t.exit_rx.borrow()).map(|c| json!({"exitCode": c}))
            }))
        }
        "terminal/wait_for_exit" => {
            let tid = req_s(&p, "terminalId")?;
            let mut rx = sh
                .terminals
                .lock()
                .unwrap()
                .get(tid)
                .ok_or_else(|| je(-32602, "unknown terminalId"))?
                .exit_rx
                .clone();
            while rx.borrow().is_none() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
            Ok(json!({"exitCode": *rx.borrow()}))
        }
        "terminal/kill" => {
            let tid = req_s(&p, "terminalId")?;
            let pid = sh.terminals.lock().unwrap().get(tid).map(|t| t.pid);
            if let Some(pid) = pid {
                kill_process_group(pid);
            }
            Ok(json!({}))
        }
        "terminal/release" => {
            if let Some(t) = sh.terminals.lock().unwrap().remove(req_s(&p, "terminalId")?) {
                kill_process_group(t.pid);
                sh.notify_idle();
            }
            Ok(json!({}))
        }
        "session/request_permission" => {
            let id = format!("perm-{}-{}", sh.session_id, sh.next_id.fetch_add(1, O::Relaxed));
            let tc_title = p
                .pointer("/toolCall/title")
                .and_then(Value::as_str)
                .unwrap_or("Approve tool execution?")
                .to_string();
            let opts = arr(&p, "options");
            let mut option_map: Vec<(String, String)> = Vec::new();
            for o in opts {
                if let Some(oid) = o.get("optionId").and_then(Value::as_str) {
                    let label = o
                        .get("name")
                        .or_else(|| o.get("kind"))
                        .and_then(Value::as_str)
                        .unwrap_or(oid);
                    option_map.push((label.to_string(), oid.to_string()));
                }
            }
            if option_map.is_empty() {
                option_map.push(("Allow".into(), "allow_once".into()));
                option_map.push(("Deny".into(), "reject_once".into()));
            }
            let options: Vec<String> = option_map.iter().map(|(l, _)| l.clone()).collect();
            let turn_message_id = sh.active_msg_id.lock().unwrap().clone();
            let (tx, rx) = oneshot::channel();
            sh.emit(E::PermissionRequested {
                dialog: DialogRequest {
                    request_id: id.clone(),
                    session_id: sh.session_id.clone(),
                    toast_id: format!("toast-{id}"),
                    title: "Tool permission required".into(),
                    prompt: tc_title,
                    options,
                    created_at_ms: now_ms(),
                },
                turn_message_id,
                responder: tx,
            });
            Ok(match rx.await {
                Ok(chosen) if !chosen.is_empty() && !chosen.eq_ignore_ascii_case("cancelled") => {
                    let oid = option_map
                        .iter()
                        .find(|(l, oid)| {
                            l.eq_ignore_ascii_case(chosen.trim())
                                || oid.eq_ignore_ascii_case(chosen.trim())
                        })
                        .map(|(_, oid)| oid.clone())
                        .unwrap_or(chosen);
                    json!({"outcome": {"outcome": "selected", "optionId": oid}})
                }
                _ => json!({"outcome": {"outcome": "cancelled"}}),
            })
        }
        "elicitation/create" => {
            let id = format!("elicit-{}-{}", sh.session_id, sh.next_id.fetch_add(1, O::Relaxed));
            let mode = p.get("mode").and_then(Value::as_str).unwrap_or("form");
            let turn_message_id = sh.active_msg_id.lock().unwrap().clone();
            let (tx, rx) = oneshot::channel();
            sh.emit(E::ElicitationRequested {
                elicitation: ElicitationRequest {
                    request_id: id.clone(),
                    session_id: sh.session_id.clone(),
                    toast_id: format!("toast-{id}"),
                    is_url: mode.eq_ignore_ascii_case("url"),
                    title: p
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Input required")
                        .into(),
                    message: s(&p, "message").into(),
                    url: so(&p, "url"),
                    fields: parse_elicit_fields_with_order(p.get("requestedSchema"), prop_order),
                    created_at_ms: now_ms(),
                },
                turn_message_id,
                responder: tx,
            });
            Ok(match rx.await {
                Ok(r) => json!({
                    "action": match r.action {
                        ElicitationReplyAction::Accept => "accept",
                        ElicitationReplyAction::Decline => "decline",
                        ElicitationReplyAction::Cancel => "cancel",
                    },
                    "content": r.values
                }),
                Err(_) => json!({"action": "cancel"}),
            })
        }
        _ => Err(je(-32601, format!("unsupported {meth}"))),
    }
}

async fn drain_term<R: tokio::io::AsyncRead + Unpin>(mut r: R, buf: Arc<Mutex<TermBuf>>) {
    let mut tmp = [0u8; 4096];
    while let Ok(n @ 1..) = r.read(&mut tmp).await {
        let mut b = buf.lock().unwrap();
        let take = MAX_TERMINAL_OUTPUT_BYTES
            .saturating_sub(b.out.len())
            .min(n);
        if take > 0 {
            b.out.extend_from_slice(&tmp[..take]);
        }
        if take < n {
            b.trunc = true;
        }
    }
}

pub fn validate_terminal_cwd(session_cwd: &Path, requested: Option<&str>) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(session_cwd).map_err(|e| format!("bad cwd: {e}"))?;
    let Some(req) = requested.filter(|x| !x.is_empty()) else {
        return Ok(root);
    };
    let req_path = Path::new(req);
    let rel = if req_path.is_absolute() {
        req_path
            .strip_prefix(&root)
            .or_else(|_| req_path.strip_prefix(session_cwd))
            .map_err(|_| "cwd escapes session_cwd")?
    } else {
        req_path
    };
    let cr = CString::new(root.as_os_str().as_bytes()).map_err(|_| "nul")?;
    let mut fd = unsafe { libc::open(cr.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err("open cwd failed".into());
    }
    let mut out = root;
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                unsafe {
                    libc::close(fd);
                }
                return Err("traversal rejected".into());
            }
            Component::Normal(seg) => {
                let cs = CString::new(seg.as_bytes()).map_err(|_| {
                    unsafe {
                        libc::close(fd);
                    }
                    "nul"
                })?;
                let nx = unsafe {
                    libc::openat(
                        fd,
                        cs.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                unsafe {
                    libc::close(fd);
                }
                if nx < 0 {
                    return Err("symlink or missing directory in cwd".into());
                }
                fd = nx;
                out.push(seg);
            }
        }
    }
    unsafe {
        libc::close(fd);
    }
    Ok(out)
}

fn non_empty_ptr<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
}

fn positive_u64_ptr(v: &Value, ptr: &str) -> Option<u64> {
    v.pointer(ptr).and_then(Value::as_u64).filter(|&n| n > 0)
}

fn classify_kind_and_verbs(
    kind_raw: &str,
    title_raw: &str,
    tool_name_raw: &str,
    has_diff_content: bool,
) -> (&'static str, &'static str, &'static str) {
    let match_kw = |hay: &str| -> Option<(&'static str, &'static str, &'static str)> {
        [
            ("read", "read", "Read", "Reading"),
            ("view", "read", "Read", "Reading"),
            ("edit", "edit", "Edited", "Editing"),
            ("write", "edit", "Edited", "Editing"),
            ("patch", "edit", "Edited", "Editing"),
            ("delete", "delete", "Deleted", "Deleting"),
            ("remove", "delete", "Deleted", "Deleting"),
            ("move", "move", "Moved", "Moving"),
            ("rename", "move", "Moved", "Moving"),
            ("search", "search", "Searched", "Searching"),
            ("grep", "search", "Searched", "Searching"),
            ("find", "search", "Searched", "Searching"),
            ("glob", "search", "Searched", "Searching"),
            ("fetch", "fetch", "Fetched", "Fetching"),
            ("web", "fetch", "Fetched", "Fetching"),
            ("browse", "fetch", "Fetched", "Fetching"),
            ("invoke_subagent", "subagent", "Delegated", "Delegating"),
            ("subagent", "subagent", "Delegated", "Delegating"),
            ("think", "think", "Thought", "Thinking"),
            ("switch", "switch", "Switched", "Switching"),
            ("mode", "switch", "Switched", "Switching"),
        ]
        .into_iter()
        .find(|(kw, _, _, _)| hay.contains(kw))
        .map(|(_, k, done, active)| (k, done, active))
    };

    let kind_lc = kind_raw.trim().to_ascii_lowercase();
    if !kind_lc.is_empty()
        && kind_lc != "other"
        && let Some(matched) = match_kw(&kind_lc)
    {
        return matched;
    }
    if has_diff_content {
        return ("edit", "Edited", "Editing");
    }
    if title_raw.starts_with("MCP Tool ") || !tool_name_raw.is_empty() {
        return ("mcp", "Used", "Using");
    }
    if (kind_lc.is_empty() || kind_lc == "other")
        && let Some(matched) = match_kw(&title_raw.to_ascii_lowercase())
    {
        return matched;
    }
    ("execute", "Ran", "Running")
}

fn compute_text_diff_stats_and_preview(
    old_text: &str,
    new_text: &str,
    max_preview_lines: usize,
) -> (u32, u32, String) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return (0, 0, String::new());
    }

    let mut added = 0u32;
    let mut removed = 0u32;
    let mut preview: Vec<String> = Vec::new();
    let mut total_diff_lines = 0usize;

    let mut push_diff = |sign: char, line: &str| {
        total_diff_lines += 1;
        if preview.len() < max_preview_lines {
            preview.push(format!("{sign} {line}"));
        }
    };

    if old_mid.len() + new_mid.len() <= 400 {
        let m = old_mid.len();
        let n = new_mid.len();
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                removed += 1;
                push_diff('-', old_mid[i]);
                i += 1;
            } else {
                added += 1;
                push_diff('+', new_mid[j]);
                j += 1;
            }
        }
        while i < m {
            removed += 1;
            push_diff('-', old_mid[i]);
            i += 1;
        }
        while j < n {
            added += 1;
            push_diff('+', new_mid[j]);
            j += 1;
        }
    } else {
        removed = old_mid.len() as u32;
        added = new_mid.len() as u32;
        for line in old_mid {
            push_diff('-', line);
        }
        for line in new_mid {
            push_diff('+', line);
        }
    }

    if total_diff_lines > max_preview_lines {
        preview.push(format!(
            "… (+{} more diff lines)",
            total_diff_lines - max_preview_lines
        ));
    }
    (added, removed, preview.join("\n"))
}

pub fn classify_tool_call(id: &str, raw: &Value) -> (ToolCallView, Option<BgTaskInfo>) {
    let status = raw
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("running")
        .to_ascii_lowercase();
    let done = matches!(status.as_str(), "completed" | "failed" | "error");

    let kind_raw = raw.get("kind").and_then(Value::as_str).unwrap_or("");
    let title_raw = raw.get("title").and_then(Value::as_str).unwrap_or("");
    let tool_name_raw = non_empty_ptr(raw, "/rawInput/ToolName").unwrap_or("");
    let content_arr = raw
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let diff_items: Vec<&Value> = content_arr
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("diff"))
        .collect();
    let has_diff_content = !diff_items.is_empty();
    let has_any_diff = has_diff_content
        || raw.get("diff").is_some()
        || raw.get("oldText").is_some()
        || raw.get("newText").is_some();
    let kind_is_specific =
        !kind_raw.trim().is_empty() && !kind_raw.trim().eq_ignore_ascii_case("other");
    let has_identity = kind_is_specific
        || !title_raw.trim().is_empty()
        || non_empty_ptr(raw, "/locations/0/path").is_some()
        || raw.get("rawInput")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
        || has_any_diff;

    let (kind, verb_done, verb_active) = if has_identity {
        let (k, d, a) =
            classify_kind_and_verbs(kind_raw, title_raw, tool_name_raw, has_any_diff);
        (k.to_string(), d.to_string(), a.to_string())
    } else {
        (String::new(), String::new(), String::new())
    };

    let target = if !has_identity {
        String::new()
    } else {
        let first_diff_path = diff_items
            .iter()
            .find_map(|item| item.get("path").and_then(Value::as_str))
            .map(str::trim)
            .filter(|x| !x.is_empty());
        let picked = match kind.as_str() {
            "read" | "edit" | "delete" | "move" => non_empty_ptr(raw, "/locations/0/path")
                .or(first_diff_path)
                .or_else(|| non_empty_ptr(raw, "/rawInput/Path"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/TargetFile"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/AbsolutePath"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/DirectoryPath"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/path"))
                .or_else(|| {
                    let t = title_raw.trim();
                    let stripped = t.strip_prefix("File ").unwrap_or(t).trim();
                    (!stripped.is_empty()).then_some(stripped)
                }),
            "search" => non_empty_ptr(raw, "/rawInput/Query")
                .or_else(|| non_empty_ptr(raw, "/rawInput/query"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/Pattern"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/pattern"))
                .or_else(|| non_empty_ptr(raw, "/locations/0/path"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/SearchPath"))
                .or_else(|| {
                    let t = title_raw.trim();
                    (!t.is_empty()).then_some(t)
                }),
            "subagent" => non_empty_ptr(raw, "/rawInput/Role")
                .or_else(|| non_empty_ptr(raw, "/rawInput/role"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/TypeName"))
                .or_else(|| {
                    let t = title_raw.trim();
                    (!t.is_empty()).then_some(t)
                }),
            "mcp" => {
                let from_title = title_raw.trim();
                let stripped = from_title.strip_prefix("MCP Tool ").unwrap_or(from_title).trim();
                (!tool_name_raw.is_empty())
                    .then_some(tool_name_raw)
                    .or((!stripped.is_empty()).then_some(stripped))
            }
            _ => non_empty_ptr(raw, "/rawInput/toolSummary")
                .or_else(|| non_empty_ptr(raw, "/rawInput/CommandLine"))
                .or_else(|| non_empty_ptr(raw, "/rawInput/command"))
                .or_else(|| {
                    let t = title_raw.trim();
                    (!t.is_empty()).then_some(t)
                }),
        };
        picked.unwrap_or("").to_string()
    };

    let (badge_glyph, badge_role) = if !has_identity {
        (String::new(), String::new())
    } else {
        let (g, r) = match Path::new(&target)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
        {
            "rs" => ("RS", "rust"),
            "ts" | "tsx" => ("TS", "ts"),
            "js" | "mjs" => ("JS", "js"),
            "py" => ("PY", "py"),
            "md" => ("M↓", "md"),
            "json" => ("{}", "json"),
            "sh" => ("SH", "shell"),
            "toml" | "yml" | "yaml" => ("CFG", "cfg"),
            "html" => ("<>", "html"),
            "css" => ("#", "css"),
            _ => ("·", "cmd"),
        };
        (g.to_string(), r.to_string())
    };

    let start_line = positive_u64_ptr(raw, "/locations/0/line")
        .or_else(|| positive_u64_ptr(raw, "/rawInput/StartLine"))
        .or_else(|| positive_u64_ptr(raw, "/rawInput/startLine"))
        .or_else(|| positive_u64_ptr(raw, "/startLine"))
        .or_else(|| positive_u64_ptr(raw, "/line"));
    let end_line = positive_u64_ptr(raw, "/rawInput/EndLine")
        .or_else(|| positive_u64_ptr(raw, "/rawInput/endLine"))
        .or_else(|| positive_u64_ptr(raw, "/endLine"));
    let line_range = start_line.map(|st| match end_line {
        Some(e) if e > st => format!("L{st}-{e}"),
        _ => format!("L{st}"),
    });

    const MAX_DIFF_PREVIEW_LINES: usize = 24;
    let (added, removed, diff_preview) = if !diff_items.is_empty() {
        let mut total_add = 0u32;
        let mut total_rem = 0u32;
        let mut previews = Vec::new();
        for item in &diff_items {
            let old_t = item.get("oldText").and_then(Value::as_str).unwrap_or("");
            let new_t = item.get("newText").and_then(Value::as_str).unwrap_or("");
            let (a, r, prev) =
                compute_text_diff_stats_and_preview(old_t, new_t, MAX_DIFF_PREVIEW_LINES);
            total_add = total_add.saturating_add(a);
            total_rem = total_rem.saturating_add(r);
            if !prev.is_empty() {
                previews.push(prev);
            }
        }
        (total_add, total_rem, previews.join("\n"))
    } else if let Some(d) = raw.get("diff").and_then(Value::as_str) {
        let a = d
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count() as u32;
        let r = d
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count() as u32;
        let prev_lines: Vec<&str> = d
            .lines()
            .filter(|l| {
                (l.starts_with('+') && !l.starts_with("+++"))
                    || (l.starts_with('-') && !l.starts_with("---"))
            })
            .take(MAX_DIFF_PREVIEW_LINES)
            .collect();
        (a, r, prev_lines.join("\n"))
    } else if raw.get("oldText").is_some() || raw.get("newText").is_some() {
        let old_t = raw.get("oldText").and_then(Value::as_str).unwrap_or("");
        let new_t = raw.get("newText").and_then(Value::as_str).unwrap_or("");
        compute_text_diff_stats_and_preview(old_t, new_t, MAX_DIFF_PREVIEW_LINES)
    } else {
        (0, 0, String::new())
    };

    let explicit_output = non_empty_ptr(raw, "/rawOutput/output")
        .or_else(|| non_empty_ptr(raw, "/output"))
        .or_else(|| {
            content_arr
                .iter()
                .find_map(|item| non_empty_ptr(item, "/content/text"))
        });

    let is_err = matches!(status.as_str(), "failed" | "error");
    let raw_output = if kind == "read" && !is_err {
        None
    } else if kind == "edit" && !diff_preview.is_empty() && explicit_output.is_none() {
        Some(diff_preview)
    } else {
        explicit_output.map(|x| x.chars().take(2048).collect::<String>())
    };

    let error_preview = if is_err {
        raw.get("error")
            .and_then(Value::as_str)
            .map(|x| x.chars().take(200).collect())
            .or_else(|| explicit_output.map(|x| x.chars().take(200).collect()))
    } else {
        None
    };

    let is_bg = raw.get("background").and_then(Value::as_bool).unwrap_or(false)
        || explicit_output
            .is_some_and(|x| x.contains("Tool is running as a background task"));
    let bg = (is_bg && !done).then(|| BgTaskInfo {
        id: id.into(),
        description: if target.is_empty() {
            "background task".into()
        } else {
            target.clone()
        },
        running: true,
        updated_at_ms: now_ms(),
    });

    (
        ToolCallView {
            id: id.into(),
            kind,
            verb_done,
            verb_active,
            badge_glyph,
            badge_role,
            target,
            line_range,
            added,
            removed,
            status,
            error_preview,
            raw_output,
            expanded: false,
        },
        bg,
    )
}

fn parse_auth(iv: &Value) -> Vec<String> {
    arr(iv, "authMethods")
        .iter()
        .filter_map(|v| {
            v.get("name")
                .or_else(|| v.get("id"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect()
}

fn parse_effort(raw: &str) -> Option<EffortLevel> {
    EffortLevel::parse_lossy(raw)
}

fn parse_mode(raw: &str) -> Option<PermissionMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(PermissionMode::Auto),
        "plan" => Some(PermissionMode::Plan),
        "default" => Some(PermissionMode::Default),
        _ => None,
    }
}

fn classify_model_family(id: &str, name: &str) -> (String, Option<String>) {
    let lower = format!("{id} {name}").to_ascii_lowercase();
    if lower.contains("claude") {
        ("Claude".into(), Some("claude".into()))
    } else if lower.contains("gpt") || lower.contains("3p") || lower.contains("third") {
        ("OpenAI".into(), Some("claude".into()))
    } else {
        ("Gemini".into(), Some("gemini".into()))
    }
}

fn parse_effort_array(items: &[Value]) -> Vec<EffortLevel> {
    let mut out = Vec::new();
    for item in items {
        let raw = item
            .as_str()
            .or_else(|| item.get("value").and_then(Value::as_str))
            .or_else(|| item.get("id").and_then(Value::as_str));
        if let Some(level) = raw.and_then(parse_effort)
            && !out.contains(&level)
        {
            out.push(level);
        }
    }
    out
}

fn flatten_config_choices(items: &[Value]) -> Vec<&Value> {
    let mut out = Vec::new();
    for item in items {
        if let Some(nested) = item.get("options").and_then(Value::as_array) {
            out.extend(nested.iter());
        } else {
            out.push(item);
        }
    }
    out
}

fn find_config_option<'a>(config_options: &'a [Value], category: &str) -> Option<&'a Value> {
    config_options.iter().find(|o| {
        let cat = s(o, "category");
        let id = s(o, "id");
        cat == category || id == category || (category == "thought_level" && id == "effort")
    })
}

fn levels_by_model_from_variants(
    variants: &[String],
) -> std::collections::BTreeMap<String, Vec<EffortLevel>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<EffortLevel>> =
        std::collections::BTreeMap::new();
    for variant in variants {
        if let Some((base, level)) = split_antigravity_effort_variant(variant) {
            let list = grouped.entry(base.to_string()).or_default();
            if !list.contains(&level) {
                list.push(level);
            }
        }
    }
    for list in grouped.values_mut() {
        list.sort();
    }
    grouped
}

fn parse_models(sv: &Value) -> Vec<ModelEntry> {
    let config_options = arr(sv, "configOptions");
    let default_efforts = find_config_option(config_options, "thought_level")
        .map(|o| {
            let choices: Vec<Value> = flatten_config_choices(arr(o, "options"))
                .into_iter()
                .cloned()
                .collect();
            parse_effort_array(&choices)
        })
        .filter(|e| !e.is_empty())
        .unwrap_or_default();

    let list = sv
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut variant_ids: Vec<String> = Vec::new();
    let mut avail_explicit_efforts: BTreeMap<String, Vec<EffortLevel>> = BTreeMap::new();
    let mut avail_leaving_soon: BTreeMap<String, bool> = BTreeMap::new();
    for m in list {
        let Some(id) = m
            .get("modelId")
            .or_else(|| m.get("id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        variant_ids.push(id.to_owned());
        if let Some(arr_e) = m
            .get("supportedEfforts")
            .or_else(|| m.get("efforts"))
            .and_then(Value::as_array)
        {
            avail_explicit_efforts.insert(id.to_owned(), parse_effort_array(arr_e));
        }
        if let Some(leaving) = m.get("leavingSoon").and_then(Value::as_bool) {
            avail_leaving_soon.insert(id.to_owned(), leaving);
        }
    }
    let listed_levels = levels_by_model_from_variants(&variant_ids);
    let model_opt = find_config_option(config_options, "model");
    let current_model = model_opt
        .map(|o| s(o, "currentValue"))
        .filter(|v| !v.is_empty());

    let resolve_efforts = |id: &str, explicit: Option<&Vec<EffortLevel>>| -> Vec<EffortLevel> {
        if is_non_reasoning_orchestrator_id(id) {
            return Vec::new();
        }
        if let Some(effs) = explicit.or_else(|| avail_explicit_efforts.get(id)) {
            return effs.clone();
        }
        if let Some(levels) = listed_levels.get(id) {
            return levels.clone();
        }
        if current_model == Some(id) && !default_efforts.is_empty() {
            return default_efforts.clone();
        }
        if !listed_levels.is_empty() {
            Vec::new()
        } else {
            default_efforts.clone()
        }
    };

    let model_choices: Vec<&Value> = model_opt
        .map(|o| flatten_config_choices(arr(o, "options")))
        .unwrap_or_default();

    let mut out: Vec<ModelEntry> = Vec::new();
    if !model_choices.is_empty() {
        for item in model_choices {
            let Some(id) = item
                .get("value")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if out.iter().any(|existing| existing.id == id) {
                continue;
            }
            let raw_name = item
                .get("name")
                .or_else(|| item.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            let name = clean_antigravity_model_name(id, raw_name);
            let explicit = item
                .get("supportedEfforts")
                .or_else(|| item.get("efforts"))
                .and_then(Value::as_array)
                .map(|a| parse_effort_array(a));
            let supported_efforts = resolve_efforts(id, explicit.as_ref());
            let (family, quota_group_key) = classify_model_family(id, &name);
            let leaving_soon = item
                .get("leavingSoon")
                .and_then(Value::as_bool)
                .or_else(|| avail_leaving_soon.get(id).copied())
                .unwrap_or(false);
            out.push(ModelEntry {
                id: id.into(),
                name,
                family,
                supported_efforts,
                quota_group_key,
                leaving_soon,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".to_string()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            });
        }
        return sanitize_antigravity_models(out);
    }

    for m in list {
        let Some(id) = m
            .get("modelId")
            .or_else(|| m.get("id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let raw_name = m.get("name").and_then(Value::as_str).unwrap_or(id);
        let name = clean_antigravity_model_name(id, raw_name);
        let explicit = m
            .get("supportedEfforts")
            .or_else(|| m.get("efforts"))
            .and_then(Value::as_array)
            .map(|a| parse_effort_array(a));
        let supported_efforts = resolve_efforts(id, explicit.as_ref());
        let (family, quota_group_key) = classify_model_family(id, &name);
        out.push(ModelEntry {
            id: id.into(),
            name,
            family,
            supported_efforts,
            quota_group_key,
            leaving_soon: m
                .get("leavingSoon")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".to_string()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        });
    }
    sanitize_antigravity_models(out)
}

fn extract_schema_options(obj: &Value) -> Option<Vec<String>> {
    if let Some(opts) = obj.get("enum").and_then(Value::as_array) {
        return Some(
            opts.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
        );
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(opts) = obj.get(key).and_then(Value::as_array) {
            let vals: Vec<String> = opts
                .iter()
                .filter_map(|item| item.get("const").and_then(Value::as_str))
                .map(String::from)
                .collect();
            if !vals.is_empty() && vals.len() == opts.len() {
                return Some(vals);
            }
        }
    }
    None
}

#[cfg(test)]
fn parse_elicit_fields(schema: Option<&Value>) -> Vec<ElicitField> {
    parse_elicit_fields_with_order(schema, None)
}

fn parse_elicit_fields_with_order(
    schema: Option<&Value>,
    key_order: Option<&[String]>,
) -> Vec<ElicitField> {
    let Some(props) = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let req_set: Vec<&str> = schema
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut ordered_entries: Vec<(&String, &Value)> = Vec::with_capacity(props.len());
    if let Some(order) = key_order {
        let mut seen: HashSet<&str> = HashSet::with_capacity(props.len());
        for k in order {
            if seen.insert(k.as_str())
                && let Some((key_ref, prop)) = props.get_key_value(k)
            {
                ordered_entries.push((key_ref, prop));
            }
        }
        for (k, prop) in props {
            if seen.insert(k.as_str()) {
                ordered_entries.push((k, prop));
            }
        }
    } else {
        ordered_entries.extend(props.iter());
    }

    ordered_entries
        .into_iter()
        .map(|(name, prop)| {
            let label = prop
                .get("title")
                .or_else(|| prop.get("description"))
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_string();
            let required = req_set.contains(&name.as_str());
            let ty = prop.get("type").and_then(Value::as_str).unwrap_or("string");
            let kind = if let Some(options) = extract_schema_options(prop) {
                ElicitFieldKind::Enum {
                    options,
                    multi: false,
                }
            } else if ty == "array"
                && let Some(items) = prop.get("items")
                && let Some(options) = extract_schema_options(items)
            {
                ElicitFieldKind::Enum {
                    options,
                    multi: true,
                }
            } else if ty == "boolean" {
                ElicitFieldKind::Boolean
            } else if ty == "number" || ty == "integer" {
                ElicitFieldKind::Number
            } else {
                ElicitFieldKind::Text {
                    max_len: prop
                        .get("maxLength")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize),
                    pattern: so(prop, "pattern"),
                }
            };
            ElicitField {
                name: name.clone(),
                label,
                required,
                kind,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn unique_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "agy-acp-w-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[tokio::test]
    async fn persistent_pid_survives_across_turns_with_bg_task_and_nonblocking_io() {
        let dir = unique_dir("persist");
        fs::write(dir.join("hello.txt"), "WORLD").unwrap();
        let script = write_script(
            &dir,
            "mock-agy.py",
            r#"#!/usr/bin/env python3
import json, os, sys
turn = 0
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-1"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        turn += 1
        if turn == 1:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"bg-1","kind":"run_command","title":"server","status":"running","output":"Tool is running as a background task"}}}) + "\n")
            big = "X" * 8192
            for _ in range(32):
                sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":big}}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":9001,"method":"fs/read_text_file","params":{"path":os.path.join(os.getcwd(), "hello.txt")}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":9002,"method":"session/request_permission","params":{"toolCall":{"title":"Run cmd","kind":"bash"},"options":[{"optionId":"allow"},{"optionId":"deny"}]}}) + "\n")
            sys.stdout.flush()
            got = 0
            while got < 2:
                rline = sys.stdin.readline()
                if not rline:
                    break
                rmsg = json.loads(rline)
                if rmsg.get("id") in (9001, 9002):
                    got += 1
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":f"pid={os.getpid()}"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
"#,
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "s1".into(),
            cwd: dir.clone(),
            existing_acp_session_id: None,
            expected_user_turns: 0,
            model_id: "orchestrator-carbon".into(),
            effort: EffortLevel::High,
            mode: PermissionMode::Default,
            ..Default::default()
        };

        let mgr_c = mgr.clone();
        let init_c = init.clone();
        let t1 = tokio::spawn(async move {
            mgr_c
                .send_prompt(
                    init_c,
                    AcpPromptJob {
                        message_id: "m1".into(),
                        text: "hi".into(),
                        attachments: vec![],
                        is_compact: false,
                        ..Default::default()
                    },
                )
                .await
        });

        let mut total_bytes = 0usize;
        while let Some(ev) = rx.recv().await {
            match ev {
                E::PermissionRequested { responder, .. } => {
                    let _ = responder.send("allow".into());
                }
                E::TurnDelta { text_delta, .. } => {
                    total_bytes += text_delta.len();
                }
                E::TurnCompleted { phase, .. } => {
                    assert_eq!(phase, SessionPhase::Idle);
                    break;
                }
                _ => {}
            }
        }
        t1.await.unwrap().unwrap();
        assert!(total_bytes >= 256 * 1024);

        let h1 = mgr.handle("s1").expect("persistent handle");
        let pid1 = h1.pid();
        assert_eq!(h1.bg_tasks().len(), 1);

        mgr.send_prompt(
            init.clone(),
            AcpPromptJob {
                message_id: "m2".into(),
                text: "turn2".into(),
                attachments: vec![],
                is_compact: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let h2 = mgr.handle("s1").expect("same handle");
        assert_eq!(h2.pid(), pid1, "must reuse exact same persistent child PID");
        mgr.close_session("s1").await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn crash_eof_cleans_up_and_autocompact_prevents_stale_loop() {
        let mut gate = AutoCompactGate::default();
        let cfg = AutoCompactConfig {
            enabled: true,
            threshold_tokens: 300_000,
            ..Default::default()
        };
        let user_job = AcpPromptJob {
            message_id: "u1".into(),
            text: "ship it".into(),
            attachments: vec![],
            is_compact: false,
            ..Default::default()
        };
        let (first, intercepted) = gate.intercept_prompt(
            user_job,
            &cfg,
            ProviderKind::AntigravityAcp,
            310_000,
            "c1".into(),
        );
        assert!(intercepted);
        assert_eq!(first.text, "/compact");
        assert!(first.is_compact);

        let deferred = gate
            .on_turn_finished(true, true)
            .unwrap()
            .expect("deferred user prompt");
        assert_eq!(deferred.text, "ship it");
        let (second, intercepted_again) = gate.intercept_prompt(
            deferred,
            &cfg,
            ProviderKind::AntigravityAcp,
            305_000,
            "c2".into(),
        );
        assert!(
            !intercepted_again,
            "post_compact_stale must prevent infinite /compact loop"
        );
        assert_eq!(second.text, "ship it");

        let dir = unique_dir("crash");
        let script = write_script(
            &dir,
            "crash-agy.py",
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
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-c"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":77,"method":"session/request_permission","params":{}}) + "\n")
        sys.stdout.flush()
        sys.exit(1)
"#,
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "sc".into(),
            cwd: dir.clone(),
            existing_acp_session_id: None,
            expected_user_turns: 0,
            model_id: "m1".into(),
            effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            ..Default::default()
        };
        let res = mgr
            .send_prompt(
                init,
                AcpPromptJob {
                    message_id: "mc".into(),
                    text: "boom".into(),
                    attachments: vec![],
                    is_compact: false,
                    ..Default::default()
                },
            )
            .await;
        assert!(res.is_err());
        let mut saw_unexpected_exit = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, E::WorkerExited { unexpected: true, .. }) {
                saw_unexpected_exit = true;
            }
        }
        assert!(saw_unexpected_exit);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn session_load_divergence_falls_back_and_terminal_cwd_rejects_escape() {
        let dir = unique_dir("load");
        let outside = unique_dir("outside");
        assert!(validate_terminal_cwd(&dir, Some("../outside")).is_err());
        assert!(validate_terminal_cwd(&dir, outside.to_str()).is_err());
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        assert!(validate_terminal_cwd(&dir, Some("sub")).is_ok());

        let script = write_script(
            &dir,
            "div-agy.py",
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/load":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"text":"only1"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"fresh-99"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
"#,
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "sd".into(),
            cwd: dir.clone(),
            existing_acp_session_id: Some("old-1".into()),
            expected_user_turns: 3,
            model_id: "m1".into(),
            effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            ..Default::default()
        };
        let h = mgr.ensure_worker(&init).await.unwrap();
        assert_eq!(h.acp_session_id().as_deref(), Some("fresh-99"));
        let mut saw_warn = false;
        while let Ok(ev) = rx.try_recv() {
            if let E::Toast { title, .. } = ev
                && title.contains("Reopened fresh ACP session")
            {
                saw_warn = true;
            }
        }
        assert!(saw_warn);
        mgr.close_session("sd").await;
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn df15_multichunk_replay_counts_single_user_turn() {
        let (tx, _rx) = mpsc::channel(4);
        let (event_tx, _ev_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(WorkerShared {
            session_id: "s-replay".into(),
            cwd: PathBuf::from("/tmp"),
            stdin_tx: tx,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: AtomicU64::new(1),
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
            active_msg_id: Mutex::new(None),
            has_emitted_text_in_turn: AtomicBool::new(false),
            saw_tool_since_text: AtomicBool::new(false),
            last_text_trailing_nl: AtomicU8::new(0),
            replaying: AtomicBool::new(true),
            in_replay_user_chunk: AtomicBool::new(false),
            last_replay_user_was_compact: AtomicBool::new(false),
            needs_fallback_context: AtomicBool::new(false),
            fell_back_from_load: AtomicBool::new(false),
            replayed_user_turns: AtomicU64::new(0),
            replay_capture: Mutex::new(None),
            accepts_embedded_context: AtomicBool::new(false),
            acp_session_id: Mutex::new(None),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: 0,
            start_ticks: None,
            peers_sock_path: None,
            peer_token: None,
            peer_auth_tag: Default::default(),
            exit_notify: Arc::new(tokio::sync::Notify::new()),
            idle_notify: None,
            event_tx,
        });
        handle_update(&sh, &json!({"update": {"sessionUpdate": "user_message_chunk"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "user_message_chunk"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "user_message_chunk"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "user_message_chunk"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "user_message"}}));
        assert_eq!(sh.replayed_user_turns.load(O::Acquire), 3);
    }

    #[test]
    fn replay_splits_compact_turn_from_following_user_turn_while_merging_multiblock() {
        let (tx, _rx) = mpsc::channel(4);
        let (event_tx, _ev_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(WorkerShared {
            session_id: "s-compact-replay".into(),
            cwd: PathBuf::from("/tmp"),
            stdin_tx: tx,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: AtomicU64::new(1),
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
            active_msg_id: Mutex::new(None),
            has_emitted_text_in_turn: AtomicBool::new(false),
            saw_tool_since_text: AtomicBool::new(false),
            last_text_trailing_nl: AtomicU8::new(0),
            replaying: AtomicBool::new(true),
            in_replay_user_chunk: AtomicBool::new(false),
            last_replay_user_was_compact: AtomicBool::new(false),
            needs_fallback_context: AtomicBool::new(false),
            fell_back_from_load: AtomicBool::new(false),
            replayed_user_turns: AtomicU64::new(0),
            replay_capture: Mutex::new(Some(ReplayCapture::new(1_000))),
            accepts_embedded_context: AtomicBool::new(false),
            acp_session_id: Mutex::new(None),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: 0,
            start_ticks: None,
            peers_sock_path: None,
            peer_token: None,
            peer_auth_tag: Default::default(),
            exit_notify: Arc::new(tokio::sync::Notify::new()),
            idle_notify: None,
            event_tx,
        });
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "Content of context://conversation-so-far:\nprior"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "first ask"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "reply 1"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "/compact"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "commit"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "committed"}}}),
        );
        assert_eq!(sh.replayed_user_turns.load(O::Acquire), 3);
        let cap = sh.replay_capture.lock().unwrap().take().unwrap();
        let user_texts: Vec<&str> = cap
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(
            user_texts,
            vec![
                "Content of context://conversation-so-far:\npriorfirst ask",
                "/compact",
                "commit",
            ]
        );

        // Trailing empty chunk and whitespace-prefixed focus arg stay merged onto /compact.
        sh.in_replay_user_chunk.store(false, O::Relaxed);
        sh.last_replay_user_was_compact.store(false, O::Relaxed);
        sh.replayed_user_turns.store(0, O::Relaxed);
        *sh.replay_capture.lock().unwrap() = Some(ReplayCapture::new(2_000));
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "/compact"}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": ""}}}),
        );
        handle_update(
            &sh,
            &json!({"update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": " focus auth"}}}),
        );
        assert_eq!(sh.replayed_user_turns.load(O::Acquire), 1);
        let cap2 = sh.replay_capture.lock().unwrap().take().unwrap();
        assert_eq!(cap2.messages[0].text, "/compact focus auth");
    }

    #[tokio::test]
    async fn allow_missing_failed_turn_does_not_double_subtract_min_expected_bounds() {
        let dir = unique_dir("no-double-sub");
        let script = write_script(
            &dir,
            "zero-replay.py",
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
    elif meth == "session/load":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"fresh-zero"}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    sys.stdout.flush()
"#,
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "s-ds".into(),
            cwd: dir.clone(),
            existing_acp_session_id: Some("old-ds".into()),
            expected_user_turns: 2,
            min_expected_user_turns: Some(1),
            allow_missing_failed_turn: true,
            model_id: "m1".into(),
            effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            ..Default::default()
        };
        let h = mgr.ensure_worker(&init).await.unwrap();
        assert_eq!(h.acp_session_id().as_deref(), Some("fresh-zero"));
        assert!(h.shared.needs_fallback_context.load(O::Acquire));
        let mut saw_warn = false;
        while let Ok(ev) = rx.try_recv() {
            if let E::Toast { title, .. } = ev
                && title.contains("Reopened fresh ACP session")
            {
                saw_warn = true;
            }
        }
        assert!(saw_warn);
        mgr.close_session("s-ds").await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn df15_terminal_kill_keeps_output_until_release() {
        let (tx, _rx) = mpsc::channel(4);
        let (event_tx, _ev_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(WorkerShared {
            session_id: "s-term".into(),
            cwd: PathBuf::from("/tmp"),
            stdin_tx: tx,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: AtomicU64::new(1),
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
            active_msg_id: Mutex::new(None),
            has_emitted_text_in_turn: AtomicBool::new(false),
            saw_tool_since_text: AtomicBool::new(false),
            last_text_trailing_nl: AtomicU8::new(0),
            replaying: AtomicBool::new(false),
            in_replay_user_chunk: AtomicBool::new(false),
            last_replay_user_was_compact: AtomicBool::new(false),
            needs_fallback_context: AtomicBool::new(false),
            fell_back_from_load: AtomicBool::new(false),
            replayed_user_turns: AtomicU64::new(0),
            replay_capture: Mutex::new(None),
            accepts_embedded_context: AtomicBool::new(false),
            acp_session_id: Mutex::new(None),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: 0,
            start_ticks: None,
            peers_sock_path: None,
            peer_token: None,
            peer_auth_tag: Default::default(),
            exit_notify: Arc::new(tokio::sync::Notify::new()),
            idle_notify: None,
            event_tx,
        });
        let (etx, erx) = watch::channel(None);
        sh.terminals.lock().unwrap().insert(
            "t-1".into(),
            ManagedTerm {
                pid: 0,
                buf: Arc::new(Mutex::new(TermBuf {
                    out: b"hello".to_vec(),
                    trunc: false,
                })),
                exit_rx: erx,
            },
        );
        let h_term = AcpWorkerHandle { shared: sh.clone() };
        assert!(h_term.has_running_terminals());
        let _ = etx.send(Some(0));
        assert!(!h_term.has_running_terminals());
        handle_agent_req(&sh, "terminal/kill", json!({"terminalId": "t-1"}))
            .await
            .unwrap();
        let out = handle_agent_req(&sh, "terminal/output", json!({"terminalId": "t-1"}))
            .await
            .unwrap();
        assert_eq!(out["output"], "hello");
        handle_agent_req(&sh, "terminal/release", json!({"terminalId": "t-1"}))
            .await
            .unwrap();
        assert!(
            handle_agent_req(&sh, "terminal/output", json!({"terminalId": "t-1"}))
                .await
                .is_err()
        );
    }

    #[test]
    fn parse_models_reads_config_options_and_classifies_3p() {
        let sv = json!({
            "models": {
                "availableModels": [
                    { "modelId": "claude-opus-4-6", "name": "Claude Opus 4.6" },
                    { "modelId": "gpt-oss-120b", "name": "GPT-OSS 120B", "efforts": ["low", "high"] }
                ]
            },
            "configOptions": [
                {
                    "id": "thought_level",
                    "options": [
                        { "value": "off" },
                        { "value": "low" },
                        { "value": "medium" },
                        { "value": "high" }
                    ]
                }
            ]
        });

        let fallback_models = parse_models(&sv);
        assert_eq!(fallback_models.len(), 2);
        assert_eq!(fallback_models[0].id, "claude-opus-4-6");
        assert_eq!(fallback_models[0].family, "Claude");
        assert_eq!(fallback_models[0].quota_group_key.as_deref(), Some("claude"));
        assert_eq!(
            fallback_models[0].supported_efforts,
            vec![
                EffortLevel::Off,
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High
            ]
        );
        assert_eq!(fallback_models[1].id, "gpt-oss-120b");
        assert_eq!(fallback_models[1].family, "OpenAI");
        assert_eq!(fallback_models[1].quota_group_key.as_deref(), Some("claude"));
        assert_eq!(
            fallback_models[1].supported_efforts,
            vec![EffortLevel::Low, EffortLevel::High]
        );

        let sv_live = json!({
            "models": {
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)" },
                    { "modelId": "gemini-4-neon-xhigh", "name": "Gemini Neon (XHigh)" },
                    { "modelId": "gemini-4-neon-medium", "name": "Gemini Neon (Medium)" },
                    { "modelId": "gemini-4-neon-low", "name": "Gemini Neon (Low)" },
                    { "modelId": "claude-opus-5-5-low", "name": "Claude Opus 5.5 (Low)" },
                    { "modelId": "claude-opus-5-5-medium", "name": "Claude Opus 5.5 (Medium)" },
                    { "modelId": "gemini-pro-orchestrator", "name": "Orchestrator (Carbon)" }
                ]
            },
            "configOptions": [
                {
                    "id": "thought_level",
                    "options": [
                        { "value": "low" },
                        { "value": "medium" },
                        { "value": "high" }
                    ]
                },
                {
                    "id": "model",
                    "currentValue": "gemini-pro-orchestrator",
                    "options": [
                        { "value": "gemini-pro-orchestrator", "name": "Orchestrator (Carbon)" },
                        {
                            "group": "Gemini",
                            "options": [
                                { "value": "gemini-4-neon", "label": "Gemini Neon" },
                                { "value": "claude-opus-5-5", "name": "Claude Opus 5.5" }
                            ]
                        }
                    ]
                }
            ]
        });

        let models = parse_models(&sv_live);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-pro-orchestrator");
        assert!(models[0].supported_efforts.is_empty());
        assert_eq!(models[1].id, "gemini-4-neon");
        assert_eq!(models[1].name, "Gemini 4 Neon");
        assert_eq!(
            models[1].supported_efforts,
            vec![
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
                EffortLevel::Xhigh
            ]
        );
        assert_eq!(models[2].id, "claude-opus-5-5");
        assert_eq!(
            models[2].supported_efforts,
            vec![EffortLevel::Low, EffortLevel::Medium]
        );
    }

    #[tokio::test]
    async fn terminal_create_injects_peer_env_and_blocks_disallowed_overrides() {
        let (tx, _rx) = mpsc::channel(4);
        let (event_tx, _ev_rx) = mpsc::unbounded_channel();
        let sh = Arc::new(WorkerShared {
            session_id: "s-peer-term".into(),
            cwd: PathBuf::from("/tmp"),
            stdin_tx: tx,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: AtomicU64::new(1),
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
            active_msg_id: Mutex::new(None),
            has_emitted_text_in_turn: AtomicBool::new(false),
            saw_tool_since_text: AtomicBool::new(false),
            last_text_trailing_nl: AtomicU8::new(0),
            replaying: AtomicBool::new(false),
            in_replay_user_chunk: AtomicBool::new(false),
            last_replay_user_was_compact: AtomicBool::new(false),
            needs_fallback_context: AtomicBool::new(false),
            fell_back_from_load: AtomicBool::new(false),
            replayed_user_turns: AtomicU64::new(0),
            replay_capture: Mutex::new(None),
            accepts_embedded_context: AtomicBool::new(false),
            acp_session_id: Mutex::new(None),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: 0,
            start_ticks: None,
            peers_sock_path: Some(PathBuf::from("/run/user/1000/agy/peers.sock")),
            peer_token: Some("v1.test.sig".into()),
            peer_auth_tag: (
                Some(PathBuf::from("/run/user/1000/agy/peers.sock")),
                PeerScope::PeerRead,
                1,
            ),
            exit_notify: Arc::new(tokio::sync::Notify::new()),
            idle_notify: None,
            event_tx,
        });

        let created = handle_agent_req(
            &sh,
            "terminal/create",
            json!({
                "command": "/bin/sh",
                "args": [
                    "-c",
                    "printf '%s|%s|%s|%s' \"$AGY_PEERS_SOCK\" \"$AGY_PEER_TOKEN\" \"$AGY_HUB_SOCK\" \"$GIT_AUTHOR_NAME\""
                ],
                "env": [
                    {"name": "AGY_PEER_TOKEN", "value": "forged"},
                    {"name": "AGY_HUB_SOCK", "value": "/tmp/pwn.sock"},
                    {"name": "GIT_AUTHOR_NAME", "value": "AllowedGit"}
                ]
            }),
        )
        .await
        .unwrap();
        let tid = created["terminalId"].as_str().unwrap();
        let _ = handle_agent_req(&sh, "terminal/wait_for_exit", json!({"terminalId": tid}))
            .await
            .unwrap();
        let out = handle_agent_req(&sh, "terminal/output", json!({"terminalId": tid}))
            .await
            .unwrap();
        assert_eq!(
            out["output"].as_str().unwrap(),
            "/run/user/1000/agy/peers.sock|v1.test.sig||AllowedGit"
        );
        handle_agent_req(&sh, "terminal/release", json!({"terminalId": tid}))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn ensure_worker_respawns_when_peer_auth_tag_changes() {
        let dir = unique_dir("auth_tag");
        let script = write_script(
            &dir,
            "tag-agy.py",
            r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-tag-1"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/load":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
"#,
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let mut init = AcpSessionInit {
            session_id: "s-tag".into(),
            cwd: dir.clone(),
            model_id: "m1".into(),
            effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            peer_auth_tag: (Some(dir.join("peers.sock")), PeerScope::PeerRead, 1),
            ..Default::default()
        };
        let h1 = mgr.ensure_worker(&init).await.unwrap();
        let pid1 = h1.pid();

        // Same tag -> reuses exact same PID.
        let h_same = mgr.ensure_worker(&init).await.unwrap();
        assert_eq!(h_same.pid(), pid1);

        // Capability or key generation change -> closes old worker and spawns fresh PID.
        init.existing_acp_session_id = Some("acp-tag-1".into());
        init.peer_auth_tag = (Some(dir.join("peers.sock")), PeerScope::OrganizerTriage, 1);
        let h2 = mgr.ensure_worker(&init).await.unwrap();
        assert_ne!(h2.pid(), pid1);

        mgr.close_session("s-tag").await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn steer_interrupt_completes_cancel_before_new_prompt_starts() {
        let dir = unique_dir("steer_order");
        let log_path = dir.join("rpc_order.log");
        let script = write_script(
            &dir,
            "steer-order.py",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys, threading
log = open({:?}, "a", buffering=1)
cur_turn_id = None
lock = threading.Lock()
cancel_seen = threading.Event()
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"acp-steer"}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][0]["text"]
        log.write(f"prompt:{{txt}}\n")
        if txt == "turn1":
            with lock:
                cur_turn_id = mid
            def finish_on_cancel(tid):
                cancel_seen.wait(timeout=4.0)
                log.write("cancelled:turn1\n")
                sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":tid,"result":{{"stopReason":"cancelled"}}}}) + "\n")
                sys.stdout.flush()
            threading.Thread(target=finish_on_cancel, args=(mid,), daemon=True).start()
        else:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
            sys.stdout.flush()
    elif meth == "session/cancel":
        log.write("cancel_rpc\n")
        cancel_seen.set()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
        sys.stdout.flush()
        break
"#,
                log_path.display().to_string()
            ),
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "s-steer".into(),
            cwd: dir.clone(),
            model_id: "m1".into(),
            effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            ..Default::default()
        };

        let active_id = Arc::new(Mutex::new("m1".to_string()));
        let active_1 = active_id.clone();
        let mgr_1 = mgr.clone();
        let init_1 = init.clone();
        let t1 = tokio::spawn(async move {
            mgr_1
                .send_prompt_if_active(
                    init_1,
                    AcpPromptJob {
                        message_id: "m1".into(),
                        text: "turn1".into(),
                        attachments: vec![],
                        is_compact: false,
                        ..Default::default()
                    },
                    move || active_1.lock().unwrap().as_str() == "m1",
                )
                .await
        });

        // Wait until turn1 is actually in flight on the worker.
        while let Some(ev) = rx.recv().await {
            if matches!(ev, E::TurnStarted { ref message_id, .. } if message_id == "m1") {
                tokio::time::sleep(Duration::from_millis(60)).await;
                break;
            }
        }

        *active_id.lock().unwrap() = "m2".to_string();
        mgr.cancel_or_steer_if("s-steer", |cur| cur != Some("m2"))
            .await;
        let active_2 = active_id.clone();
        mgr.send_prompt_if_active(
            init,
            AcpPromptJob {
                message_id: "m2".into(),
                text: "turn2".into(),
                attachments: vec![],
                is_compact: false,
                ..Default::default()
            },
            move || active_2.lock().unwrap().as_str() == "m2",
        )
        .await
        .unwrap();
        t1.await.unwrap().unwrap();

        let lines: Vec<String> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            lines,
            vec!["prompt:turn1", "cancel_rpc", "cancelled:turn1", "prompt:turn2"]
        );

        mgr.close_session("s-steer").await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_updates_insert_step_break_newlines_only_when_needed() {
        let make_worker = || {
            let (tx, _rx) = mpsc::channel(4);
            let (event_tx, ev_rx) = mpsc::unbounded_channel();
            let sh = Arc::new(WorkerShared {
                session_id: "s-sep".into(),
                cwd: PathBuf::from("/tmp"),
                stdin_tx: tx,
                pending: Arc::new(Mutex::new(BTreeMap::new())),
                next_id: AtomicU64::new(1),
                terminals: Arc::new(Mutex::new(BTreeMap::new())),
                bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
                active_msg_id: Mutex::new(Some("m1".into())),
                has_emitted_text_in_turn: AtomicBool::new(false),
                saw_tool_since_text: AtomicBool::new(false),
                last_text_trailing_nl: AtomicU8::new(0),
                replaying: AtomicBool::new(false),
                in_replay_user_chunk: AtomicBool::new(false),
                last_replay_user_was_compact: AtomicBool::new(false),
                needs_fallback_context: AtomicBool::new(false),
                fell_back_from_load: AtomicBool::new(false),
                replayed_user_turns: AtomicU64::new(0),
                replay_capture: Mutex::new(None),
                accepts_embedded_context: AtomicBool::new(false),
                acp_session_id: Mutex::new(None),
                dead: AtomicBool::new(false),
                closing: AtomicBool::new(false),
                pid: 0,
                start_ticks: None,
                peers_sock_path: None,
                peer_token: None,
                peer_auth_tag: Default::default(),
                exit_notify: Arc::new(tokio::sync::Notify::new()),
                idle_notify: None,
                event_tx,
            });
            (sh, ev_rx)
        };
        let collect_text = |mut rx: mpsc::UnboundedReceiver<AcpWorkerEvent>| {
            let mut out = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let E::TurnDelta { text_delta, .. } = ev {
                    out.push_str(&text_delta);
                }
            }
            out
        };

        // Text -> tool -> text adds "\n\n".
        let (sh, rx) = make_worker();
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Checking."}}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "status": "completed"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "## Done"}}}));
        assert_eq!(collect_text(rx), "Checking.\n\n## Done");

        // Already-separated text adds nothing extra.
        let (sh, rx) = make_worker();
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Checking.\n\n"}}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "status": "completed"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "## Done"}}}));
        assert_eq!(collect_text(rx), "Checking.\n\n## Done");

        let (sh, rx) = make_worker();
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Checking."}}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "status": "completed"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "\n\n## Done"}}}));
        assert_eq!(collect_text(rx), "Checking.\n\n## Done");

        // Tool-first turn adds no leading newlines.
        let (sh, rx) = make_worker();
        handle_update(&sh, &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "status": "running"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "## Done"}}}));
        assert_eq!(collect_text(rx), "## Done");

        // Single trailing newline before tool gets exactly one extra newline.
        let (sh, rx) = make_worker();
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Checking.\n"}}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "status": "completed"}}));
        handle_update(&sh, &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "## Done"}}}));
        assert_eq!(collect_text(rx), "Checking.\n\n## Done");
    }


    #[test]
    fn classify_tool_call_extracts_pascalcase_inputs_exact_diffs_and_skips_read_body() {
        // 1. Read with PascalCase rawInput produces L-range without '#' and omits raw body.
        let read_raw = json!({
            "kind": "read",
            "title": "File src/lib.rs",
            "status": "completed",
            "rawInput": {
                "Path": "/repo/src/lib.rs",
                "StartLine": 1,
                "EndLine": 80
            },
            "content": [{ "type": "content", "content": { "text": "fn secret_body() {}" } }]
        });
        let (read_tc, _) = classify_tool_call("r-1", &read_raw);
        assert_eq!(read_tc.kind, "read");
        assert_eq!(read_tc.verb_done, "Read");
        assert_eq!(read_tc.target, "/repo/src/lib.rs");
        assert_eq!(read_tc.line_range.as_deref(), Some("L1-80"));
        assert_eq!(read_tc.raw_output, None);

        // 2. Shell command prefers toolSummary over CommandLine and MCP extracts ToolName.
        let cmd_raw = json!({
            "kind": "execute",
            "title": "cargo test",
            "status": "completed",
            "rawInput": {
                "toolSummary": "Run workspace tests",
                "CommandLine": "cargo test --workspace"
            }
        });
        let (cmd_tc, _) = classify_tool_call("c-1", &cmd_raw);
        assert_eq!(cmd_tc.kind, "execute");
        assert_eq!(cmd_tc.verb_done, "Ran");
        assert_eq!(cmd_tc.target, "Run workspace tests");

        let mcp_raw = json!({
            "kind": "execute",
            "title": "MCP Tool margin_intent",
            "status": "completed",
            "rawInput": { "ToolName": "margin_intent" }
        });
        let (mcp_tc, _) = classify_tool_call("m-1", &mcp_raw);
        assert_eq!(mcp_tc.kind, "mcp");
        assert_eq!(mcp_tc.verb_done, "Used");
        assert_eq!(mcp_tc.target, "margin_intent");

        // 3. ACP content[] diff counts exact LCS edits instead of full file lengths.
        let edit_raw = json!({
            "kind": "edit",
            "status": "completed",
            "content": [{
                "type": "diff",
                "path": "/repo/a.rs",
                "oldText": "a\nb\nc\n",
                "newText": "a\nB\nc\nd\n"
            }]
        });
        let (edit_tc, _) = classify_tool_call("e-1", &edit_raw);
        assert_eq!(edit_tc.kind, "edit");
        assert_eq!(edit_tc.target, "/repo/a.rs");
        assert_eq!(edit_tc.added, 2);
        assert_eq!(edit_tc.removed, 1);
        let preview = edit_tc.raw_output.expect("edit diff preview");
        assert!(preview.contains("- b"), "preview={preview}");
        assert!(preview.contains("+ B"), "preview={preview}");
        assert!(preview.contains("+ d"), "preview={preview}");

        // 4. Partial status-only update leaves identity fields empty for merge_update.
        let partial_raw = json!({ "status": "completed" });
        let (partial_tc, _) = classify_tool_call("r-1", &partial_raw);
        assert!(partial_tc.kind.is_empty());
        assert!(partial_tc.target.is_empty());
        assert_eq!(partial_tc.status, "completed");

        // 5. Failed read preserves error_preview.
        let fail_read_raw = json!({
            "kind": "read",
            "status": "failed",
            "rawInput": { "Path": "/repo/missing.rs" },
            "error": "file does not exist"
        });
        let (fail_tc, _) = classify_tool_call("r-2", &fail_read_raw);
        assert_eq!(fail_tc.error_preview.as_deref(), Some("file does not exist"));

        // 6. Top-level diff/oldText/newText without kind classifies as edit and keeps preview.
        let top_diff_raw = json!({
            "status": "completed",
            "oldText": "alpha\nbeta\n",
            "newText": "alpha\ngamma\n"
        });
        let (top_diff_tc, _) = classify_tool_call("e-2", &top_diff_raw);
        assert_eq!(top_diff_tc.kind, "edit");
        assert_eq!(top_diff_tc.added, 1);
        assert_eq!(top_diff_tc.removed, 1);
        assert!(top_diff_tc.raw_output.as_deref().unwrap_or("").contains("+ gamma"));

        // 7. kind="other" with no title/target/diff stays identity-less.
        let other_update = json!({ "kind": "other", "status": "completed" });
        let (other_tc, _) = classify_tool_call("r-1", &other_update);
        assert!(other_tc.kind.is_empty());

        // 8. MCP tool named read_* stays mcp and retains output.
        let mcp_read_raw = json!({
            "kind": "other",
            "status": "completed",
            "rawInput": { "ToolName": "read_resource" },
            "output": "resource payload"
        });
        let (mcp_read_tc, _) = classify_tool_call("m-2", &mcp_read_raw);
        assert_eq!(mcp_read_tc.kind, "mcp");
        assert_eq!(mcp_read_tc.target, "read_resource");
        assert_eq!(mcp_read_tc.raw_output.as_deref(), Some("resource payload"));
    }

    #[test]
    fn replay_capture_merges_partial_tool_call_update_and_suppresses_read_body() {
        let (tx, _rx) = mpsc::channel(4);
        let (event_tx, _ev_rx) = mpsc::unbounded_channel();
        let sh = WorkerShared {
            session_id: "s-rep".into(),
            cwd: PathBuf::from("/tmp"),
            stdin_tx: tx,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: AtomicU64::new(1),
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            bg_tasks: Arc::new(Mutex::new(BTreeMap::new())),
            active_msg_id: Mutex::new(None),
            has_emitted_text_in_turn: AtomicBool::new(false),
            saw_tool_since_text: AtomicBool::new(false),
            last_text_trailing_nl: AtomicU8::new(0),
            replaying: AtomicBool::new(true),
            in_replay_user_chunk: AtomicBool::new(false),
            last_replay_user_was_compact: AtomicBool::new(false),
            needs_fallback_context: AtomicBool::new(false),
            fell_back_from_load: AtomicBool::new(false),
            replayed_user_turns: AtomicU64::new(0),
            replay_capture: Mutex::new(Some(ReplayCapture::new(1_000))),
            accepts_embedded_context: AtomicBool::new(false),
            acp_session_id: Mutex::new(None),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: 0,
            start_ticks: None,
            peers_sock_path: None,
            peer_token: None,
            peer_auth_tag: Default::default(),
            exit_notify: Arc::new(tokio::sync::Notify::new()),
            idle_notify: None,
            event_tx,
        };
        handle_update(
            &sh,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "r-1",
                    "kind": "read",
                    "title": "File src/lib.rs",
                    "status": "running",
                    "rawInput": { "Path": "/repo/src/lib.rs", "StartLine": 1, "EndLine": 40 }
                }
            }),
        );
        handle_update(
            &sh,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "r-1",
                    "status": "completed",
                    "content": [{ "type": "content", "content": { "text": "secret body" } }]
                }
            }),
        );
        handle_update(
            &sh,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "u-1",
                    "status": "completed"
                }
            }),
        );
        let cap = sh.replay_capture.lock().unwrap().take().unwrap();
        let tcs = &cap.messages[0].tool_calls;
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0].kind, "read");
        assert_eq!(tcs[0].verb_done, "Read");
        assert_eq!(tcs[0].target, "/repo/src/lib.rs");
        assert_eq!(tcs[0].line_range.as_deref(), Some("L1-40"));
        assert_eq!(tcs[0].status, "completed");
        assert_eq!(tcs[0].raw_output, None);
        assert_eq!(tcs[1].verb_done, "Ran");
    }

    #[test]
    fn parse_elicit_fields_supports_one_of_and_any_of_choices() {
        let schema = json!({
            "type": "object",
            "properties": {
                "color": {
                    "type": "string",
                    "title": "Color",
                    "oneOf": [
                        { "const": "red", "title": "Red" },
                        { "const": "blue", "title": "Blue" }
                    ]
                },
                "tags": {
                    "type": "array",
                    "items": {
                        "anyOf": [
                            { "const": "a", "title": "Alpha" },
                            { "const": "b", "title": "Beta" }
                        ]
                    }
                },
                "untyped": {
                    "type": "string",
                    "oneOf": [{ "type": "string" }]
                },
                "mixed": {
                    "type": "string",
                    "anyOf": [{ "const": "main" }, { "type": "string" }]
                }
            },
            "required": ["color"]
        });
        let fields = parse_elicit_fields(Some(&schema));
        let by_name = |n: &str| fields.iter().find(|f| f.name == n).unwrap();
        assert!(by_name("color").required);
        assert_eq!(
            by_name("color").kind,
            ElicitFieldKind::Enum {
                options: vec!["red".into(), "blue".into()],
                multi: false
            }
        );
        assert_eq!(
            by_name("tags").kind,
            ElicitFieldKind::Enum {
                options: vec!["a".into(), "b".into()],
                multi: true
            }
        );
        assert!(matches!(by_name("untyped").kind, ElicitFieldKind::Text { .. }));
        assert!(matches!(by_name("mixed").kind, ElicitFieldKind::Text { .. }));
    }

    #[tokio::test]
    async fn bg_task_cleared_on_error_status_abort_and_rpc_failure() {
        let dir = std::env::temp_dir().join(format!(
            "agy-acp-bg-clear-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = write_script(
            &dir,
            "mock-bg-clear.py",
            r#"#!/usr/bin/env python3
import json, sys
turn = 0
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-bg-clear"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        turn += 1
        if turn == 1:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"bg-err-status","kind":"run_command","title":"build","status":"running","output":"Tool is running as a background task"}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"bg-err-status","status":"error"}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        elif turn == 2:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"bg-cancel","kind":"run_command","title":"watch","status":"running","output":"Tool is running as a background task"}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"cancelled"}}) + "\n")
        else:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"bg-rpc-fail","kind":"run_command","title":"deploy","status":"running","output":"Tool is running as a background task"}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"error":{"code":-32001,"message":"boom"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
"#,
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mgr = AcpWorkerManager::new(Some((script, vec![])), tx);
        let init = AcpSessionInit {
            session_id: "s-bg".into(),
            cwd: dir.clone(),
            existing_acp_session_id: None,
            expected_user_turns: 0,
            model_id: "orchestrator-carbon".into(),
            effort: EffortLevel::High,
            mode: PermissionMode::Default,
            ..Default::default()
        };

        async fn next_turn_expecting_bg(
            rx: &mut mpsc::UnboundedReceiver<AcpWorkerEvent>,
            expected_id: &str,
        ) -> SessionPhase {
            let mut saw_bg = false;
            while let Some(ev) = rx.recv().await {
                match ev {
                    E::BgTasksChanged { bg_tasks, .. }
                        if bg_tasks.iter().any(|t| t.id == expected_id) =>
                    {
                        saw_bg = true;
                    }
                    E::TurnCompleted { phase, .. } => {
                        assert!(saw_bg, "expected {expected_id} to be recorded before TurnCompleted");
                        return phase;
                    }
                    _ => {}
                }
            }
            panic!("channel closed before TurnCompleted");
        }

        mgr.send_prompt(
            init.clone(),
            AcpPromptJob {
                message_id: "m1".into(),
                text: "t1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            next_turn_expecting_bg(&mut rx, "bg-err-status").await,
            SessionPhase::Idle
        );
        assert!(
            mgr.handle("s-bg").unwrap().bg_tasks().is_empty(),
            "tool_call_update status=error must remove bg task"
        );

        mgr.send_prompt(
            init.clone(),
            AcpPromptJob {
                message_id: "m2".into(),
                text: "t2".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            next_turn_expecting_bg(&mut rx, "bg-cancel").await,
            SessionPhase::Aborted
        );
        assert!(
            mgr.handle("s-bg").unwrap().bg_tasks().is_empty(),
            "cancelled turn must clear bg tasks"
        );

        let err = mgr
            .send_prompt(
                init,
                AcpPromptJob {
                    message_id: "m3".into(),
                    text: "t3".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("boom"));
        assert_eq!(
            next_turn_expecting_bg(&mut rx, "bg-rpc-fail").await,
            SessionPhase::Failed
        );
        assert!(
            mgr.handle("s-bg").unwrap().bg_tasks().is_empty(),
            "failed turn must clear bg tasks"
        );

        mgr.close_session("s-bg").await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_elicit_fields_preserves_wire_property_order() {
        let names_from_raw = |raw: &str| {
            let v: Value = sj::from_str(raw).unwrap();
            let order = extract_elicit_property_order(raw.as_bytes());
            parse_elicit_fields_with_order(v.pointer("/params/requestedSchema"), order.as_deref())
                .into_iter()
                .map(|f| f.name)
                .collect::<Vec<_>>()
        };

        let topic_raw = r#"{"jsonrpc":"2.0","id":1,"method":"elicitation/create","params":{"message":"Pick","requestedSchema":{"type":"object","properties":{"topic":{"type":"string","enum":["A","B"]},"other":{"type":"string"}}}}}"#;
        assert_eq!(names_from_raw(topic_raw), vec!["topic", "other"]);

        let numbered_raw = r#"{"jsonrpc":"2.0","id":2,"method":"elicitation/create","params":{"message":"Survey","requestedSchema":{"type":"object","properties":{"q1":{"type":"string","enum":["x"]},"q1_other":{"type":"string"},"q2":{"type":"string","enum":["y"]},"q10":{"type":"string","enum":["z"]}}}}}"#;
        assert_eq!(names_from_raw(numbered_raw), vec!["q1", "q1_other", "q2", "q10"]);

        let semantic_raw = r#"{"jsonrpc":"2.0","id":3,"method":"elicitation/create","params":{"message":"Setup","requestedSchema":{"type":"object","properties":{"framework":{"type":"string","enum":["Next"]},"auth":{"type":"string","enum":["JWT"]},"deploy":{"type":"string","enum":["Fly"]}}}}}"#;
        assert_eq!(
            names_from_raw(semantic_raw),
            vec!["framework", "auth", "deploy"]
        );

        let escaped_dup_raw = r#"{"jsonrpc":"2.0","id":4,"method":"elicitation/create","params":{"extra":{"nested":{"z":1,"a":"{\"k\":2}"}},"requestedSchema":{"type":"object","properties":{"z\"key":{"type":"string","description":"brace } inside string"},"alpha":{"type":"string"},"z\"key":{"type":"string"}}}}}"#;
        assert_eq!(names_from_raw(escaped_dup_raw), vec!["z\"key", "alpha"]);

        let missing_raw = r#"{"jsonrpc":"2.0","id":5,"method":"elicitation/create","params":{"message":"Confirm"}}"#;
        assert!(extract_elicit_property_order(missing_raw.as_bytes()).is_none());
        assert!(names_from_raw(missing_raw).is_empty());

        let non_obj_raw = r#"{"jsonrpc":"2.0","id":6,"method":"elicitation/create","params":{"requestedSchema":{"type":"object","properties":"bad"}}}"#;
        assert!(extract_elicit_property_order(non_obj_raw.as_bytes()).is_none());
        assert!(names_from_raw(non_obj_raw).is_empty());
    }
}
