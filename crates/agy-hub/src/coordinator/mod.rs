pub mod idle;
pub mod lifecycle;
pub mod pumps;
pub mod recovery;
pub mod turns;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agy_core::model_catalog::is_non_reasoning_orchestrator_id;
use agy_protocol::session::{
    AttachmentPayload, BgTaskInfo, CasOutcome, ChatMessage, ElicitationReplyAction,
    ElicitationReplyRequest, MarginSummary, MessageRole, ProviderKind, QueuedModelSwitch,
    SessionId, SessionPhase, ToastRecord, ToastSeverity, TurnTelemetry,
};
use agy_protocol::wire::{ExternalRunAnchor, HubPayload};
use http::StatusCode;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;

use crate::domain::auth::{PeerScope, PeerTokenClaims};
use crate::domain::toast_engine::ToastSideEffect;
use crate::domain::triage::TriageDag;
use crate::providers::acp_worker::{
    AcpPromptJob, AcpSessionInit, AcpWorkerEvent, AcpWorkerHandle, AcpWorkerManager,
    AutoCompactGate, PeerAuthTag,
};
use crate::providers::gemini_web::{
    GeminiWebEngine, GwChatBinding, GwEvent, save_chat_bindings_0600,
};
use crate::store::meta_store::MetaState;
use crate::{AppContext, now_ms};

#[derive(Debug)]
pub(crate) enum CoordinatorErr {
    Empty(StatusCode),
    Json(StatusCode, serde_json::Value),
}

impl CoordinatorErr {
    pub(crate) fn json(status: StatusCode, msg: impl Into<String>) -> Self {
        Self::Json(status, serde_json::json!({ "error": msg.into() }))
    }

    pub(crate) fn not_found() -> Self {
        Self::json(StatusCode::NOT_FOUND, "not found")
    }
}

pub(crate) struct ActiveTurn {
    pub(crate) abort_handle: AbortHandle,
    pub(crate) child_pid: Option<u32>,
}

pub(crate) struct ActiveBtwTask {
    pub(crate) abort_handle: Option<AbortHandle>,
    pub(crate) aborted: Arc<AtomicBool>,
    pub(crate) turn_gen: u64,
    pub(crate) child_pid: Option<u32>,
}

#[derive(Default)]
pub(crate) struct SessionRuntime {
    pub(crate) active_turn: Option<ActiveTurn>,
    pub(crate) active_prompt_msg_id: Option<String>,
    pub(crate) gw_cancel_tx: Option<watch::Sender<bool>>,
    pub(crate) queued_prompts: VecDeque<AcpPromptJob>,
    pub(crate) compact_gate: AutoCompactGate,
    pub(crate) active_quota_timer_gen: Option<u64>,
    pub(crate) quota_timer_abort: Option<AbortHandle>,
    pub(crate) next_quota_timer_gen: u64,
    pub(crate) next_btw_idx: u32,
    pub(crate) next_btw_turn_gen: u64,
    pub(crate) btw_tasks: BTreeMap<String, ActiveBtwTask>,
    pub(crate) last_margin_emitted: Option<MarginSummary>,
    pub(crate) last_margin_sync_ms: u64,
    pub(crate) turn_active_since: Option<Instant>,
    pub(crate) turn_accumulated_ms: u64,
    pub(crate) turn_model_name: Option<String>,
    pub(crate) active_turn_prev_user_step: Option<u64>,
    pub(crate) last_seen_turn_user_step: Option<u64>,
    pub(crate) watermark_seeded_cid: Option<String>,
    pub(crate) watermark_floor: Option<u64>,
    pub(crate) unflushed_completed_turns: usize,
    pub(crate) active_turn_need_steps: usize,
    pub(crate) last_turn_assistant_msg_id: Option<String>,
}

pub(super) fn count_steps_after(margin: &MarginSummary, floor: Option<u64>) -> usize {
    if !margin.recent_user_steps.is_empty() {
        margin
            .recent_user_steps
            .iter()
            .filter(|&&s| floor.is_none_or(|f| s > f))
            .count()
    } else {
        usize::from(margin.turn_user_step.is_some_and(|s| floor.is_none_or(|f| s > f)))
    }
}

pub(super) fn start_turn_timer(
    rt: &mut SessionRuntime,
    model_name: String,
    reset_watermark: bool,
) {
    if reset_watermark {
        rt.watermark_seeded_cid = None;
        rt.last_seen_turn_user_step = None;
        rt.watermark_floor = None;
        rt.unflushed_completed_turns = 0;
    }
    if rt.unflushed_completed_turns == 0 {
        rt.watermark_floor = rt.last_seen_turn_user_step;
    }
    rt.turn_active_since = Some(Instant::now());
    rt.turn_accumulated_ms = 0;
    rt.turn_model_name = (!model_name.trim().is_empty()).then_some(model_name);
    rt.active_turn_prev_user_step = rt.watermark_floor;
    rt.active_turn_need_steps = rt.unflushed_completed_turns.saturating_add(1);
    rt.last_turn_assistant_msg_id = None;
}

pub(super) fn pause_turn_timer(rt: &mut SessionRuntime) -> u64 {
    if let Some(since) = rt.turn_active_since.take() {
        rt.turn_accumulated_ms = rt
            .turn_accumulated_ms
            .saturating_add(since.elapsed().as_millis() as u64);
    }
    rt.turn_accumulated_ms
}

pub(super) fn resume_turn_timer(rt: &mut SessionRuntime) -> u64 {
    if rt.turn_active_since.is_none() {
        rt.turn_active_since = Some(Instant::now());
    }
    rt.turn_accumulated_ms
}

pub(super) fn clear_turn_timer(rt: &mut SessionRuntime) {
    rt.turn_active_since = None;
    rt.turn_accumulated_ms = 0;
    rt.turn_model_name = None;
    rt.active_turn_prev_user_step = None;
    rt.active_turn_need_steps = 0;
}

pub(super) fn finish_turn_timer(
    rt: &mut SessionRuntime,
    fallback_accum_ms: u64,
    fallback_started_ms: Option<u64>,
    now_ms: u64,
    finished_msg_id: Option<&str>,
) -> (u64, Option<String>, Option<u64>, usize) {
    let had_monotonic = rt.turn_active_since.is_some() || rt.turn_accumulated_ms > 0;
    let duration_ms = if had_monotonic {
        rt.turn_accumulated_ms.saturating_add(
            rt.turn_active_since
                .take()
                .map_or(0, |s| s.elapsed().as_millis() as u64),
        )
    } else {
        fallback_accum_ms
            .saturating_add(fallback_started_ms.map_or(0, |st| now_ms.saturating_sub(st)))
    };
    let model_name = rt.turn_model_name.take();
    let prev_user_step = rt.active_turn_prev_user_step.take();
    let need_steps = rt.active_turn_need_steps.max(1);
    rt.active_turn_need_steps = 0;
    rt.turn_accumulated_ms = 0;
    rt.last_turn_assistant_msg_id = finished_msg_id.filter(|s| !s.is_empty()).map(str::to_string);
    (duration_ms, model_name, prev_user_step, need_steps)
}

/// Encapsulates mutable per-session runtime state, interactive waiters, worker
/// channels, and boot recovery queues so routers cannot touch them directly.
///
/// Lock ordering: acquire `SessionTranscript` async `Mutex` BEFORE `MetaStore`
/// sync `RwLock`, and acquire `MetaStore` BEFORE any mutex inside this struct.
/// Never hold a `std::sync::Mutex` across `.await`.
pub(crate) struct SessionCoordinator {
    session_runtime: std::sync::Mutex<BTreeMap<SessionId, SessionRuntime>>,
    dialog_waiters: std::sync::Mutex<BTreeMap<String, oneshot::Sender<String>>>,
    elicitation_waiters:
        std::sync::Mutex<BTreeMap<String, oneshot::Sender<ElicitationReplyRequest>>>,
    chat_bindings: std::sync::Mutex<BTreeMap<String, GwChatBinding>>,
    gw_bindings_persist_lock: std::sync::Mutex<()>,
    acp_mgr: std::sync::Mutex<Option<Arc<AcpWorkerManager>>>,
    acp_tx: mpsc::UnboundedSender<AcpWorkerEvent>,
    acp_rx: std::sync::Mutex<Option<mpsc::UnboundedReceiver<AcpWorkerEvent>>>,
    gw_tx: mpsc::UnboundedSender<GwEvent>,
    gw_rx: std::sync::Mutex<Option<mpsc::UnboundedReceiver<GwEvent>>>,
    pumps_started: AtomicBool,
    pending_orphan_pids: std::sync::Mutex<Vec<(u32, u64)>>,
    pending_gw_anchors: std::sync::Mutex<Vec<(SessionId, ExternalRunAnchor)>>,
}

impl SessionCoordinator {
    pub(crate) fn new(
        runtime_map: BTreeMap<SessionId, SessionRuntime>,
        chat_bindings: BTreeMap<String, GwChatBinding>,
        pending_orphan_pids: Vec<(u32, u64)>,
        pending_gw_anchors: Vec<(SessionId, ExternalRunAnchor)>,
    ) -> Self {
        let (acp_tx, acp_rx) = mpsc::unbounded_channel();
        let (gw_tx, gw_rx) = mpsc::unbounded_channel();
        Self {
            session_runtime: std::sync::Mutex::new(runtime_map),
            dialog_waiters: std::sync::Mutex::new(BTreeMap::new()),
            elicitation_waiters: std::sync::Mutex::new(BTreeMap::new()),
            chat_bindings: std::sync::Mutex::new(chat_bindings),
            gw_bindings_persist_lock: std::sync::Mutex::new(()),
            acp_mgr: std::sync::Mutex::new(None),
            acp_tx,
            acp_rx: std::sync::Mutex::new(Some(acp_rx)),
            gw_tx,
            gw_rx: std::sync::Mutex::new(Some(gw_rx)),
            pumps_started: AtomicBool::new(false),
            pending_orphan_pids: std::sync::Mutex::new(pending_orphan_pids),
            pending_gw_anchors: std::sync::Mutex::new(pending_gw_anchors),
        }
    }

    pub(super) fn with_runtime<R>(
        &self,
        f: impl FnOnce(&BTreeMap<SessionId, SessionRuntime>) -> R,
    ) -> R {
        let guard = self
            .session_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub(super) fn with_runtime_mut<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<SessionId, SessionRuntime>) -> R,
    ) -> R {
        let mut guard = self
            .session_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    pub(super) fn reserve_btw_task(
        &self,
        sid: &SessionId,
        tab_id: String,
    ) -> (u64, Arc<AtomicBool>, Option<u32>) {
        self.with_runtime_mut(|rt_map| {
            let rt = rt_map.entry(sid.clone()).or_default();
            rt.next_btw_turn_gen = rt.next_btw_turn_gen.saturating_add(1).max(1);
            let turn_gen = rt.next_btw_turn_gen;
            let aborted = Arc::new(AtomicBool::new(false));
            let prev = rt.btw_tasks.insert(
                tab_id,
                ActiveBtwTask {
                    abort_handle: None,
                    aborted: aborted.clone(),
                    turn_gen,
                    child_pid: None,
                },
            );
            let prev_pid = prev.and_then(|t| {
                t.aborted.store(true, Ordering::Release);
                if let Some(h) = t.abort_handle {
                    h.abort();
                }
                t.child_pid
            });
            (turn_gen, aborted, prev_pid)
        })
    }

    pub(super) fn attach_btw_abort_handle(
        &self,
        sid: &SessionId,
        tab_id: &str,
        turn_gen: u64,
        handle: AbortHandle,
    ) -> bool {
        self.with_runtime_mut(|rt_map| {
            let Some(task) = rt_map.get_mut(sid).and_then(|rt| rt.btw_tasks.get_mut(tab_id)) else {
                return false;
            };
            if task.turn_gen != turn_gen || task.aborted.load(Ordering::Acquire) {
                return false;
            }
            task.abort_handle = Some(handle);
            true
        })
    }

    pub(super) fn is_btw_task_owner(&self, sid: &SessionId, tab_id: &str, turn_gen: u64) -> bool {
        self.with_runtime(|rt_map| {
            rt_map
                .get(sid)
                .and_then(|rt| rt.btw_tasks.get(tab_id))
                .is_some_and(|t| t.turn_gen == turn_gen && !t.aborted.load(Ordering::Acquire))
        })
    }

    pub(super) fn set_btw_child_pid(
        &self,
        sid: &SessionId,
        tab_id: &str,
        turn_gen: u64,
        pid: Option<u32>,
    ) -> bool {
        self.with_runtime_mut(|rt_map| {
            let Some(task) = rt_map.get_mut(sid).and_then(|rt| rt.btw_tasks.get_mut(tab_id)) else {
                return pid.is_none();
            };
            if task.turn_gen != turn_gen || task.aborted.load(Ordering::Acquire) {
                return pid.is_none();
            }
            task.child_pid = pid;
            true
        })
    }

    pub(super) fn clear_btw_task_if_gen(&self, sid: &SessionId, tab_id: &str, turn_gen: u64) {
        self.with_runtime_mut(|rt_map| {
            let should_remove = rt_map
                .get(sid)
                .and_then(|rt| rt.btw_tasks.get(tab_id))
                .is_some_and(|t| t.turn_gen == turn_gen);
            if should_remove && let Some(rt) = rt_map.get_mut(sid) {
                rt.btw_tasks.remove(tab_id);
            }
        });
    }

    pub(super) fn abort_btw_tab(&self, sid: &SessionId, tab_id: &str) -> Option<u32> {
        self.with_runtime_mut(|rt_map| {
            let task = rt_map.get_mut(sid)?.btw_tasks.remove(tab_id)?;
            task.aborted.store(true, Ordering::Release);
            if let Some(h) = task.abort_handle {
                h.abort();
            }
            task.child_pid
        })
    }

    pub(super) fn abort_all_btw_tabs(&self, sid: &SessionId) -> Vec<u32> {
        self.with_runtime_mut(|rt_map| {
            let Some(rt) = rt_map.get_mut(sid) else {
                return Vec::new();
            };
            std::mem::take(&mut rt.btw_tasks)
                .into_values()
                .filter_map(|task| {
                    task.aborted.store(true, Ordering::Release);
                    if let Some(h) = task.abort_handle {
                        h.abort();
                    }
                    task.child_pid
                })
                .collect()
        })
    }

    pub(super) fn abort_all_btw_across_sessions(&self) -> Vec<u32> {
        self.with_runtime_mut(|rt_map| {
            let mut pids = Vec::new();
            for rt in rt_map.values_mut() {
                for task in std::mem::take(&mut rt.btw_tasks).into_values() {
                    task.aborted.store(true, Ordering::Release);
                    if let Some(h) = task.abort_handle {
                        h.abort();
                    }
                    if let Some(pid) = task.child_pid {
                        pids.push(pid);
                    }
                }
            }
            pids
        })
    }

    pub(super) fn has_active_btw_turns(&self) -> bool {
        self.with_runtime(|rt_map| rt_map.values().any(|rt| !rt.btw_tasks.is_empty()))
    }

    pub(super) fn remove_runtime(&self, sid: &SessionId) {
        self.with_runtime_mut(|rt| {
            if let Some(mut removed) = rt.remove(sid) {
                removed.active_quota_timer_gen = None;
                if let Some(h) = removed.quota_timer_abort.take() {
                    h.abort();
                }
            }
        });
    }

    pub(crate) fn abort_quota_timer(&self, sid: &SessionId) {
        self.with_runtime_mut(|rt_map| {
            if let Some(rt) = rt_map.get_mut(sid) {
                rt.active_quota_timer_gen = None;
                if let Some(h) = rt.quota_timer_abort.take() {
                    h.abort();
                }
            }
        });
    }

    pub(crate) fn clear_quota_timer_slot(&self, sid: &SessionId, timer_gen: u64) {
        self.with_runtime_mut(|rt_map| {
            if let Some(rt) = rt_map.get_mut(sid)
                && rt.active_quota_timer_gen == Some(timer_gen)
            {
                rt.active_quota_timer_gen = None;
                rt.quota_timer_abort = None;
            }
        });
    }

    pub(crate) fn reserve_quota_timer_gen(&self, sid: &SessionId) -> u64 {
        self.with_runtime_mut(|rt_map| {
            let rt = rt_map.entry(sid.clone()).or_default();
            if let Some(old) = rt.quota_timer_abort.take() {
                old.abort();
            }
            rt.next_quota_timer_gen = rt.next_quota_timer_gen.saturating_add(1).max(1);
            rt.active_quota_timer_gen = Some(rt.next_quota_timer_gen);
            rt.next_quota_timer_gen
        })
    }

    pub(crate) fn attach_quota_timer_if_gen(
        &self,
        sid: &SessionId,
        timer_gen: u64,
        handle: AbortHandle,
    ) {
        let stale = self.with_runtime_mut(|rt_map| {
            if let Some(rt) = rt_map.get_mut(sid)
                && rt.active_quota_timer_gen == Some(timer_gen)
            {
                rt.quota_timer_abort = Some(handle);
                None
            } else {
                Some(handle)
            }
        });
        if let Some(h) = stale {
            h.abort();
        }
    }

    pub(super) fn insert_dialog_waiter(&self, req_id: String, tx: oneshot::Sender<String>) {
        self.dialog_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, tx);
    }

    pub(super) fn take_dialog_waiter(&self, req_id: &str) -> Option<oneshot::Sender<String>> {
        self.dialog_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(req_id)
    }

    pub(super) fn insert_elicitation_waiter(
        &self,
        req_id: String,
        tx: oneshot::Sender<ElicitationReplyRequest>,
    ) {
        self.elicitation_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, tx);
    }

    pub(super) fn take_elicitation_waiter(
        &self,
        req_id: &str,
    ) -> Option<oneshot::Sender<ElicitationReplyRequest>> {
        self.elicitation_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(req_id)
    }

    pub(super) fn with_chat_bindings<R>(
        &self,
        f: impl FnOnce(&BTreeMap<String, GwChatBinding>) -> R,
    ) -> R {
        let guard = self.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub(super) fn with_chat_bindings_mut<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, GwChatBinding>) -> R,
    ) -> R {
        let mut guard = self.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    pub(super) fn take_pending_orphan_pids(&self) -> Vec<(u32, u64)> {
        let mut guard = self
            .pending_orphan_pids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    pub(super) fn take_pending_gw_anchors(&self) -> Vec<(SessionId, ExternalRunAnchor)> {
        let mut guard = self
            .pending_gw_anchors
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    pub(super) fn claim_pumps_start(&self) -> bool {
        !self.pumps_started.swap(true, Ordering::SeqCst)
    }

    pub(super) fn take_acp_rx(&self) -> Option<mpsc::UnboundedReceiver<AcpWorkerEvent>> {
        self.acp_rx.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(super) fn take_gw_rx(&self) -> Option<mpsc::UnboundedReceiver<GwEvent>> {
        self.gw_rx.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(super) fn acp_tx_clone(&self) -> mpsc::UnboundedSender<AcpWorkerEvent> {
        self.acp_tx.clone()
    }

    pub(super) fn gw_tx_clone(&self) -> mpsc::UnboundedSender<GwEvent> {
        self.gw_tx.clone()
    }

    pub(super) fn get_or_init_acp_manager(
        &self,
        override_cmd: Option<(PathBuf, Vec<String>)>,
        idle_notify: Arc<tokio::sync::Notify>,
    ) -> Arc<AcpWorkerManager> {
        let mut guard = self.acp_mgr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mgr) = *guard {
            return mgr.clone();
        }
        let mgr = Arc::new(
            AcpWorkerManager::new(override_cmd, self.acp_tx_clone()).with_idle_notify(idle_notify),
        );
        *guard = Some(mgr.clone());
        mgr
    }

    #[cfg(test)]
    pub(crate) fn test_acp_tx(&self) -> mpsc::UnboundedSender<AcpWorkerEvent> {
        self.acp_tx.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_push_queued_prompt(&self, sid: &SessionId, job: AcpPromptJob) {
        self.with_runtime_mut(|rt_map| {
            rt_map.entry(sid.clone()).or_default().queued_prompts.push_back(job);
        });
    }

    #[cfg(test)]
    pub(crate) fn test_queued_len(&self, sid: &SessionId) -> usize {
        self.with_runtime(|rt_map| rt_map[sid].queued_prompts.len())
    }

    #[cfg(test)]
    pub(crate) fn test_set_active_prompt(&self, sid: &SessionId, msg_id: Option<String>) {
        self.with_runtime_mut(|rt_map| {
            rt_map.entry(sid.clone()).or_default().active_prompt_msg_id = msg_id;
        });
    }

    #[cfg(test)]
    pub(crate) fn test_set_deferred_post_compact(&self, sid: &SessionId, job: Option<AcpPromptJob>) {
        self.with_runtime_mut(|rt_map| {
            rt_map
                .entry(sid.clone())
                .or_default()
                .compact_gate
                .deferred_post_compact = job;
        });
    }

    #[cfg(test)]
    pub(crate) fn test_has_deferred_post_compact(&self, sid: &SessionId) -> bool {
        self.with_runtime(|rt_map| {
            rt_map[sid].compact_gate.deferred_post_compact.is_some()
        })
    }

    #[cfg(test)]
    pub(crate) fn test_insert_elicitation_waiter(
        &self,
        req_id: String,
        tx: oneshot::Sender<ElicitationReplyRequest>,
    ) {
        self.insert_elicitation_waiter(req_id, tx);
    }

    #[cfg(test)]
    pub(crate) fn test_has_dialog_waiter(&self, req_id: &str) -> bool {
        self.dialog_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(req_id)
    }

    #[cfg(test)]
    pub(crate) fn test_has_elicitation_waiter(&self, req_id: &str) -> bool {
        self.elicitation_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(req_id)
    }
}

pub(crate) fn abort_session_runtime(
    ctx: &AppContext,
    sid: &SessionId,
) -> (Option<u32>, Option<watch::Sender<bool>>) {
    ctx.coordinator.with_runtime_mut(|rt_map| {
        let Some(rt) = rt_map.get_mut(sid) else {
            return (None, None);
        };
        let child_pid = if let Some(turn) = rt.active_turn.take() {
            turn.abort_handle.abort();
            turn.child_pid
        } else {
            None
        };
        rt.active_prompt_msg_id = None;
        clear_turn_timer(rt);
        let gw_cancel_tx = rt.gw_cancel_tx.take();
        rt.queued_prompts.clear();
        rt.compact_gate.deferred_post_compact = None;
        rt.active_quota_timer_gen = None;
        if let Some(h) = rt.quota_timer_abort.take() {
            h.abort();
        }
        (child_pid, gw_cancel_tx)
    })
}

pub(crate) fn cleanup_session_dialogs_and_elicitations(
    ctx: &AppContext,
    meta: &mut MetaState,
    session_id: &str,
    now: u64,
) {
    for (req_id, toast_ev) in meta.toast_engine.abort_session_dialogs(session_id, now) {
        let _ = ctx.coordinator.take_dialog_waiter(&req_id);
        meta.emit(HubPayload::Toast { event: toast_ev });
        meta.emit(HubPayload::DialogResolved {
            request_id: req_id,
            choice: "cancelled".into(),
        });
    }
    for (eid, ev) in meta.toast_engine.abort_session_elicitations(session_id, now) {
        let _ = ctx.coordinator.take_elicitation_waiter(&eid);
        meta.emit(HubPayload::ElicitationResolved {
            request_id: eid,
            action: ElicitationReplyAction::Cancel,
        });
        meta.emit(HubPayload::Toast { event: ev });
    }
}

pub(crate) fn maybe_resume_working(
    coordinator: &SessionCoordinator,
    meta: &mut MetaState,
    session_id: &str,
) {
    let sid = SessionId::from(session_id);
    if !meta.toast_engine.has_pending_prompt(session_id)
        && let Some(entry) = meta.sessions.get_mut(&sid)
        && entry.phase == SessionPhase::WaitingInput
    {
        let accum_ms = coordinator.with_runtime_mut(|rt_map| {
            let rt = rt_map.entry(sid.clone()).or_default();
            resume_turn_timer(rt)
        });
        let now = now_ms();
        entry.phase = SessionPhase::Working;
        entry.accumulated_work_ms = accum_ms;
        entry.started_work_at_ms = Some(now);
        entry.updated_at_ms = now;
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
        expires_at_ms: Some(now + 3_000),
        resolved: false,
    });
    meta.emit(HubPayload::Toast { event: ev });
}

pub(crate) async fn complete_mock_turn_with_compact(
    ctx: AppContext,
    sid: SessionId,
    seal_compact: bool,
) {
    let now = now_ms();
    let t_guard_opt = if seal_compact {
        match ctx.transcript_store.get_or_load(&sid).await {
            Ok(t_arc) => Some(t_arc.lock_owned().await),
            Err(_) => None,
        }
    } else {
        None
    };
    let mut t_guard_opt = t_guard_opt;
    let (persisted, inbox, sealed_state) = {
        let mut meta = ctx.meta_store.write();
        let Some(entry) = meta.sessions.get(&sid) else {
            return;
        };
        if !matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
            return;
        }
        ctx.coordinator.with_runtime_mut(|rt_map| {
            if let Some(rt) = rt_map.get_mut(&sid) {
                rt.active_turn = None;
                rt.active_prompt_msg_id = None;
                clear_turn_timer(rt);
            }
        });
        let sealed_state = if let Some(t_guard) = t_guard_opt.as_mut()
            && let Some(floor_uid) = t_guard
                .messages
                .iter()
                .rev()
                .find(|m| {
                    m.role == MessageRole::User
                        && agy_protocol::session::is_compact_prompt_text(&m.text)
                })
                .map(|m| m.id.clone())
        {
            t_guard.seal_compaction_floor(floor_uid);
            Some((
                t_guard.compacted_through_msg_id.clone(),
                t_guard.to_persisted_turn_state(),
            ))
        } else {
            None
        };
        let next_seq = meta.seq.saturating_add(1);
        let promoted = {
            let entry = meta.sessions.get_mut(&sid).unwrap();
            if let Some((ref floor_id, _)) = sealed_state {
                entry.compacted_through_msg_id = floor_id.clone();
                entry.reverted_turn_count = 0;
                entry.context_tokens = 0;
            }
            entry.phase = SessionPhase::Idle;
            entry.started_work_at_ms = None;
            entry.accumulated_work_ms = 0;
            entry.live_turn_output_tokens = None;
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
        (
            meta.to_persisted_meta_file(),
            meta.toast_engine.inbox(),
            sealed_state.map(|(_, st)| st),
        )
    };
    if let Some(state) = sealed_state {
        let _ = ctx
            .transcript_store
            .save_turn_state_async(&sid, state)
            .await;
    }
    drop(t_guard_opt);
    ctx.persist_meta_snapshot(&persisted);
    ctx.persist_inbox_snapshot(&inbox);
}

pub(crate) const QUOTA_RESUME_PREFIX: &str =
    "Continue from where execution stopped when quota ran out.";
const QUOTA_RESUME_ORIGINAL_MARKER: &str = " Original request: ";

pub(crate) fn extract_original_user_prompt(msgs: &[ChatMessage]) -> Option<String> {
    for m in msgs.iter().rev() {
        if m.role != MessageRole::User {
            continue;
        }
        let trimmed = m.text.trim();
        if trimmed.is_empty() || agy_protocol::session::is_compact_prompt_text(trimmed) {
            continue;
        }
        let mut cur = trimmed;
        let mut unwrapped_wrapper = false;
        while let Some(rest) = cur.strip_prefix(QUOTA_RESUME_PREFIX) {
            unwrapped_wrapper = true;
            if let Some(orig) = rest.strip_prefix(QUOTA_RESUME_ORIGINAL_MARKER) {
                cur = orig.trim();
            } else {
                cur = "";
                break;
            }
        }
        if !cur.is_empty() {
            return Some(cur.to_string());
        }
        if unwrapped_wrapper {
            continue;
        }
        return Some(trimmed.to_string());
    }
    None
}

pub(crate) fn format_quota_wait_notice(resume_at_ms: u64, now: u64) -> (String, String, String) {
    let hhmm = agy_core::quota::format_local_hhmm(resume_at_ms);
    let countdown = agy_core::quota::format_quota_reset(Some(resume_at_ms), 0, now, false);
    let notice = if countdown.is_empty() || countdown == "now" {
        format!("[Quota exhausted (0%) — paused; auto-resuming at {hhmm}]")
    } else {
        format!("[Quota exhausted (0%) — paused; auto-resuming at {hhmm} (in {countdown})]")
    };
    (hhmm, countdown, notice)
}

pub(crate) fn append_assistant_text_to_transcript(
    t_guard: &mut crate::store::transcript_store::SessionTranscript,
    session_id: &str,
    message_id: &str,
    text: &str,
    now: u64,
) -> (Option<HubPayload>, Option<ChatMessage>) {
    if let Some(existing) = t_guard.find_message(message_id).cloned() {
        if existing.text.contains(text) {
            return (None, Some(existing));
        }
        let delta = if existing.text.is_empty() {
            text.to_string()
        } else {
            format!("\n{text}")
        };
        t_guard.apply_delta(message_id, &delta, None);
        let updated = t_guard.find_message(message_id).cloned();
        let ev = Some(HubPayload::TurnDelta {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            text_delta: delta,
            thought_delta: None,
        });
        (ev, updated)
    } else {
        let msg = ChatMessage {
            id: message_id.to_string(),
            role: MessageRole::Assistant,
            text: text.to_string(),
            thought: None,
            created_at_ms: now,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        };
        t_guard.fold_message(msg.clone());
        let ev = Some(HubPayload::MessageAppended {
            session_id: session_id.to_string(),
            message: msg.clone(),
        });
        (ev, Some(msg))
    }
}

pub(crate) fn resolve_quota_wait_promoted_switch(
    ctx: &AppContext,
    meta: &mut MetaState,
    sid: &SessionId,
    mut wait: crate::store::meta_store::PersistedQuotaWait,
    now: u64,
) -> crate::store::meta_store::PersistedQuotaWait {
    let promoted = meta.sessions.get_mut(sid).and_then(|e| e.queued_switch.take());
    if let Some(q) = promoted {
        apply_promoted_switch(meta, sid, q, now);
        let promoted_gk = meta.sessions.get(sid).and_then(|entry| {
            let key = format!(
                "{}/{}",
                entry.effective_provider_slug(),
                entry.model_id
            );
            meta.find_model(&key)
                .or_else(|| meta.find_model(&entry.model_id))
                .and_then(|m| m.quota_group_key)
        });
        match promoted_gk {
            Some(new_gk) => {
                wait.quota_group_key = new_gk.clone();
                if agy_core::quota::quota_group_restored(&meta.quota, &new_gk, 1) {
                    wait.resume_at_ms = now;
                } else {
                    wait.resume_at_ms = agy_core::quota::quota_exhausted_reset_at_ms(
                        &meta.quota,
                        &new_gk,
                        false,
                        now,
                        ctx.quota_resume_buffer_ms,
                        ctx.quota_stale_backoff_ms[1],
                    )
                    .unwrap_or(now);
                }
            }
            None => {
                wait.quota_group_key.clear();
                wait.resume_at_ms = now;
            }
        }
    }
    wait
}

pub(crate) fn reconcile_acp_bg_tasks(
    provider: ProviderKind,
    phase: SessionPhase,
    has_quota_wait: bool,
    has_live_worker: bool,
    worker_tasks: Vec<BgTaskInfo>,
    disk_tasks: Vec<BgTaskInfo>,
    existing_bg: &[BgTaskInfo],
) -> Vec<BgTaskInfo> {
    let is_busy = matches!(phase, SessionPhase::Working | SessionPhase::WaitingInput);
    if provider == ProviderKind::AntigravityAcp {
        let mut merged = if !matches!(phase, SessionPhase::Aborted | SessionPhase::Failed)
            && !has_quota_wait
        {
            worker_tasks
        } else {
            Vec::new()
        };
        if is_busy && has_live_worker {
            for disk_task in disk_tasks {
                if !merged.iter().any(|t| t.id == disk_task.id) {
                    merged.push(disk_task);
                }
            }
        }
        merged
    } else if is_busy {
        let mut merged = disk_tasks;
        for existing in existing_bg {
            if !merged.iter().any(|t| t.id == existing.id) {
                merged.push(existing.clone());
            }
        }
        merged
    } else {
        existing_bg.to_vec()
    }
}

pub(crate) fn apply_quota_wait_park_in_meta(
    ctx: &AppContext,
    meta: &mut MetaState,
    sid: &SessionId,
    wait: crate::store::meta_store::PersistedQuotaWait,
    msg_count: usize,
    last_preview: Option<String>,
    now: u64,
) -> crate::store::meta_store::PersistedQuotaWait {
    ctx.coordinator.with_runtime_mut(|rt_map| {
        if let Some(rt) = rt_map.get_mut(sid) {
            rt.active_turn = None;
            rt.active_prompt_msg_id = None;
            rt.gw_cancel_tx = None;
            clear_turn_timer(rt);
        }
    });
    if let Some(entry) = meta.sessions.get_mut(sid) {
        entry.phase = SessionPhase::Idle;
        entry.quota_wait = Some(wait.clone());
        entry.busy_step = None;
        entry.bg_tasks.clear();
        entry.started_work_at_ms = None;
        entry.accumulated_work_ms = 0;
        entry.live_turn_output_tokens = None;
        entry.external_run_anchor = None;
        entry.updated_at_ms = now;
        entry.message_count = msg_count;
        if last_preview.is_some() {
            entry.last_message_preview = last_preview;
        }
        entry.rev = entry.rev.saturating_add(1);
    }
    cleanup_session_dialogs_and_elicitations(ctx, meta, sid.as_str(), now);
    let (hhmm, countdown, _) = format_quota_wait_notice(wait.resume_at_ms, now);
    let body = if countdown.is_empty() || countdown == "now" {
        format!("Auto-resumes at {hhmm} · Ctrl+C to cancel")
    } else {
        format!("Auto-resumes at {hhmm} ({countdown}) · Ctrl+C to cancel")
    };
    let tid = meta.alloc_id("tst");
    let tev = meta.toast_engine.upsert(ToastRecord {
        id: tid,
        dedupe_key: Some(format!("quota-wait:{}", sid.0)),
        session_id: Some(sid.0.clone()),
        severity: ToastSeverity::Warning,
        title: "Quota exhausted — waiting for reset".into(),
        body,
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: now,
        updated_at_ms: now,
        expires_at_ms: Some(now + 5_000),
        resolved: false,
    });
    meta.emit(HubPayload::Toast { event: tev });
    if let Some(summary) = meta.to_summary_lite(sid) {
        meta.emit(HubPayload::SessionUpsert { session: summary });
    }
    meta.mark_dirty(true);
    meta.idle_notify.notify_waiters();
    wait
}

fn truncate_chars_boundary(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

pub(crate) async fn handle_acp_send_prompt_error(
    ctx: AppContext,
    sid: SessionId,
    assistant_msg_id: String,
    err: String,
) {
    let last_user_prompt = {
        if !ctx.meta_store.read().sessions.contains_key(&sid) {
            return;
        }
        let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(_) => return,
        };
        let t_guard = t_arc.lock().await;
        if !ctx.is_prompt_still_active(&sid, &assistant_msg_id) {
            return;
        }
        extract_original_user_prompt(&t_guard.messages)
    };
    let quota_wait_opt = ctx
        .probe_quota_wait_for_failure(&sid, Some(&err), false, last_user_prompt)
        .await;

    let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
        Ok(a) => a,
        Err(_) => return,
    };
    let mut t_guard = t_arc.lock().await;
    let err_text = format!("ACP worker error: {err}");
    let now = now_ms();

    let (msg_to_persist, persisted, inbox, armed_wait) = {
        let mut meta = ctx.meta_store.write();
        let still_active = meta.sessions.get(&sid).is_some_and(|e| {
            e.lifecycle.is_active()
                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        }) && ctx.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(&sid)
                .is_some_and(|rt| rt.active_prompt_msg_id.as_deref() == Some(&assistant_msg_id))
        });
        if !still_active {
            return;
        }

        if let Some(wait) = quota_wait_opt {
            let resolved_wait =
                resolve_quota_wait_promoted_switch(&ctx, &mut meta, &sid, wait, now);
            let (_, _, notice) = format_quota_wait_notice(resolved_wait.resume_at_ms, now);
            let combined = format!("{err_text}\n{notice}");
            let (ev, msg_to_persist) = append_assistant_text_to_transcript(
                &mut t_guard,
                &sid.0,
                &assistant_msg_id,
                &combined,
                now,
            );
            let msg_count = t_guard.messages.len();
            let last_preview = t_guard
                .messages
                .iter()
                .rev()
                .find(|m| !m.text.is_empty())
                .map(|m| m.text.clone());
            let final_wait = apply_quota_wait_park_in_meta(
                &ctx,
                &mut meta,
                &sid,
                resolved_wait,
                msg_count,
                last_preview,
                now,
            );
            if let Some(ev) = ev {
                meta.emit(ev);
            }
            (
                msg_to_persist,
                meta.to_persisted_meta_file(),
                meta.toast_engine.inbox(),
                Some(final_wait),
            )
        } else {
            let (ev, msg_to_persist) = append_assistant_text_to_transcript(
                &mut t_guard,
                &sid.0,
                &assistant_msg_id,
                &err_text,
                now,
            );
            let msg_count = t_guard.messages.len();
            let (duration_ms, rt_model, _, _) = ctx.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.entry(sid.clone()).or_default();
                let res = finish_turn_timer(
                    rt,
                    meta.sessions.get(&sid).map_or(0, |e| e.accumulated_work_ms),
                    meta.sessions.get(&sid).and_then(|e| e.started_work_at_ms),
                    now,
                    Some(&assistant_msg_id),
                );
                rt.active_turn = None;
                rt.active_prompt_msg_id = None;
                res
            });
            let (live_tok, turn_model) = match meta.sessions.get(&sid) {
                Some(e) => (
                    e.live_turn_output_tokens,
                    rt_model.or_else(|| Some(e.model_name.clone())),
                ),
                None => (None, rt_model),
            };
            let tel_msg = t_guard.merge_turn_telemetry(
                &assistant_msg_id,
                TurnTelemetry {
                    duration_ms: Some(duration_ms),
                    output_tokens: live_tok,
                    model_name: turn_model,
                },
            );
            let msg_to_persist = tel_msg.or(msg_to_persist);
            let next_seq = meta.seq.saturating_add(1);
            if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.phase = SessionPhase::Failed;
                entry.started_work_at_ms = None;
                entry.accumulated_work_ms = 0;
                entry.live_turn_output_tokens = None;
                entry.busy_step = None;
                entry.bg_tasks.clear();
                entry.updated_at_ms = now;
                entry.message_count = msg_count;
                entry.last_message_preview = Some(err_text.clone());
                entry.last_completed_turn_seq = next_seq;
                entry.rev = entry.rev.saturating_add(1);
            }
            cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, sid.as_str(), now);
            if let Some(ev) = ev {
                meta.emit(ev);
            }
            if let Some(ref updated) = msg_to_persist {
                meta.emit(HubPayload::MessageAppended {
                    session_id: sid.0.clone(),
                    message: updated.clone(),
                });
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
                expires_at_ms: Some(now + 3_000),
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
                None,
            )
        }
    };
    if let Some(msg) = msg_to_persist {
        let _ = ctx
            .transcript_store
            .append_messages_locked(&sid, &mut t_guard, &[msg]);
    }
    drop(t_guard);

    ctx.persist_meta_snapshot(&persisted);
    ctx.persist_inbox_snapshot(&inbox);
    if let Some(wait) = armed_wait {
        ctx.arm_quota_resume_timer_if_current(sid, wait);
    }
}

impl AppContext {
    pub(crate) async fn probe_quota_wait_for_failure(
        &self,
        sid: &SessionId,
        err_raw: Option<&str>,
        was_compact: bool,
        last_user_prompt: Option<String>,
    ) -> Option<crate::store::meta_store::PersistedQuotaWait> {
        if err_raw.is_some_and(|e| e.contains("authentication required") || e.contains("-32000")) {
            return None;
        }
        let (cwd, gk) = {
            let meta = self.meta_store.read();
            let entry = meta.sessions.get(sid)?;
            if !entry.lifecycle.is_active() {
                return None;
            }
            let key = format!("{}/{}", entry.effective_provider_slug(), entry.model_id);
            let gk = meta
                .find_model(&key)
                .or_else(|| meta.find_model(&entry.model_id))
                .and_then(|m| m.quota_group_key)?;
            (entry.cwd.clone(), gk)
        };
        let wake_max_age_ms = self
            .quota_resume_buffer_ms
            .min(self.quota_stale_backoff_ms[0])
            .min(2_000);
        let quota = self.refresh_quota_blocking(wake_max_age_ms).await;
        let err_quota = err_raw.is_some_and(agy_core::quota::looks_like_quota_error);
        let resume_at_ms = agy_core::quota::quota_exhausted_reset_at_ms(
            &quota,
            &gk,
            err_quota,
            now_ms(),
            self.quota_resume_buffer_ms,
            self.quota_stale_backoff_ms[1],
        )?;
        let parked_tree_oid = self.snapshot_store.capture_tree(std::path::Path::new(&cwd)).await;
        Some(crate::store::meta_store::PersistedQuotaWait {
            resume_at_ms,
            quota_group_key: gk,
            parked_tree_oid,
            retry_count: 0,
            was_compact,
            last_user_prompt,
        })
    }

    pub(crate) fn notify_quota_restored_waiters(&self, snap: &agy_protocol::session::QuotaSnapshot) {
        let now = now_ms();
        let (wakes, persisted) = {
            let mut meta = self.meta_store.write();
            let mut wakes = Vec::new();
            let mut changed = false;
            for (sid, entry) in &mut meta.sessions {
                if !entry.lifecycle.is_active() || entry.phase != SessionPhase::Idle {
                    continue;
                }
                if let Some(ref mut wait) = entry.quota_wait
                    && wait.resume_at_ms > now.saturating_add(1_000)
                    && agy_core::quota::quota_group_restored(snap, &wait.quota_group_key, 2)
                {
                    wait.resume_at_ms = now;
                    entry.rev = entry.rev.saturating_add(1);
                    wakes.push((sid.clone(), wait.clone()));
                    changed = true;
                }
            }
            if changed {
                for (sid, _) in &wakes {
                    if let Some(summary) = meta.to_summary_lite(sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                meta.mark_dirty(true);
                (wakes, Some(meta.to_persisted_meta_file()))
            } else {
                (wakes, None)
            }
        };
        if let Some(p) = persisted {
            self.persist_meta_snapshot(&p);
        }
        for (sid, wait) in wakes {
            self.arm_quota_resume_timer_if_current(sid, wait);
        }
    }

    pub(crate) fn arm_quota_resume_timer_if_current(
        &self,
        sid: SessionId,
        expected_wait: crate::store::meta_store::PersistedQuotaWait,
    ) {
        let timer_gen = {
            let meta = self.meta_store.read();
            let still_matches = meta.sessions.get(&sid).is_some_and(|e| {
                e.lifecycle.is_active()
                    && e.phase == SessionPhase::Idle
                    && e.quota_wait.as_ref() == Some(&expected_wait)
            });
            if !still_matches {
                return;
            }
            self.coordinator.reserve_quota_timer_gen(&sid)
        };
        let wait = expected_wait;
        let ctx = self.clone();
        let sid_task = sid.clone();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let task = tokio::spawn(async move {
            if *shutdown_rx.borrow() {
                ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                return;
            }
            let sleep_ms = wait.resume_at_ms.saturating_sub(now_ms());
            if sleep_ms > 0 {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
                    _ = shutdown_rx.changed() => {
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        return;
                    }
                }
            }
            if *shutdown_rx.borrow() {
                ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                return;
            }
            let cwd_opt = {
                let meta = ctx.meta_store.read();
                let timer_ok = ctx.coordinator.with_runtime(|rt_map| {
                    rt_map
                        .get(&sid_task)
                        .is_some_and(|rt| rt.active_quota_timer_gen == Some(timer_gen))
                });
                if !timer_ok {
                    return;
                }
                let Some(entry) = meta.sessions.get(&sid_task) else {
                    ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                    return;
                };
                if !entry.lifecycle.is_active() || entry.phase != SessionPhase::Idle {
                    ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                    return;
                }
                let Some(cur_wait) = entry.quota_wait.clone() else {
                    ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                    return;
                };
                Some((entry.cwd.clone(), cur_wait))
            };
            let Some((cwd, mut cur_wait)) = cwd_opt else {
                return;
            };

            let wake_max_age_ms = ctx
                .quota_resume_buffer_ms
                .min(ctx.quota_stale_backoff_ms[0])
                .min(5_000);
            let quota = ctx.refresh_quota_blocking(wake_max_age_ms).await;
            if *shutdown_rx.borrow() {
                ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                return;
            }
            let now = now_ms();
            if let Some((next_reset_ms, has_future_provider_reset)) =
                agy_core::quota::quota_exhausted_reset_detail(
                    &quota,
                    &cur_wait.quota_group_key,
                    false,
                    now,
                    ctx.quota_resume_buffer_ms,
                    ctx.quota_stale_backoff_ms[1],
                )
            {
                let (rearm, persisted, inbox) = {
                    let mut meta = ctx.meta_store.write();
                    let still_valid = ctx.coordinator.with_runtime(|rt_map| {
                        rt_map
                            .get(&sid_task)
                            .is_some_and(|rt| rt.active_quota_timer_gen == Some(timer_gen))
                    }) && meta.sessions.get(&sid_task).is_some_and(|e| {
                        e.lifecycle.is_active()
                            && e.phase == SessionPhase::Idle
                            && e.quota_wait.is_some()
                    });
                    if !still_valid {
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        return;
                    }
                    if has_future_provider_reset
                        && next_reset_ms > cur_wait.resume_at_ms.saturating_add(60_000)
                    {
                        cur_wait.resume_at_ms = next_reset_ms;
                        cur_wait.retry_count = 0;
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        if let Some(entry) = meta.sessions.get_mut(&sid_task) {
                            entry.quota_wait = Some(cur_wait.clone());
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        if let Some(summary) = meta.to_summary_lite(&sid_task) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.mark_dirty(true);
                        (Some(cur_wait), meta.to_persisted_meta_file(), None)
                    } else if cur_wait.retry_count >= 5 {
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        if let Some(entry) = meta.sessions.get_mut(&sid_task) {
                            entry.quota_wait = None;
                            entry.phase = SessionPhase::Failed;
                            entry.updated_at_ms = now;
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        let tid = meta.alloc_id("tst");
                        let tev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("quota-wait-fail:{}", sid_task.0)),
                            session_id: Some(sid_task.0.clone()),
                            severity: ToastSeverity::Error,
                            title: "Quota still 0% after reset window".into(),
                            body: "Auto-resume stopped. Retry when quota recovers.".into(),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: Some(now + 5_000),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: tev });
                        if let Some(summary) = meta.to_summary_lite(&sid_task) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                            &mut meta,
                            &sid_task,
                            now,
                        );
                        meta.mark_dirty(true);
                        meta.idle_notify.notify_waiters();
                        (
                            None,
                            meta.to_persisted_meta_file(),
                            Some(meta.toast_engine.inbox()),
                        )
                    } else {
                        let idx = usize::from(cur_wait.retry_count).min(4);
                        cur_wait.retry_count = cur_wait.retry_count.saturating_add(1);
                        cur_wait.resume_at_ms =
                            now.saturating_add(ctx.quota_stale_backoff_ms[idx]);
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        if let Some(entry) = meta.sessions.get_mut(&sid_task) {
                            entry.quota_wait = Some(cur_wait.clone());
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        if let Some(summary) = meta.to_summary_lite(&sid_task) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.mark_dirty(true);
                        (Some(cur_wait), meta.to_persisted_meta_file(), None)
                    }
                };
                ctx.persist_meta_snapshot(&persisted);
                if let Some(inb) = inbox {
                    ctx.persist_inbox_snapshot(&inb);
                }
                if let Some(next_wait) = rearm {
                    ctx.arm_quota_resume_timer_if_current(sid_task, next_wait);
                }
                return;
            }

            if let Some(ref parked_oid) = cur_wait.parked_tree_oid {
                let cur_oid = ctx
                    .snapshot_store
                    .capture_tree(std::path::Path::new(&cwd))
                    .await;
                if let Some(ref cur) = cur_oid
                    && cur != parked_oid
                {
                    let (persisted, inbox) = {
                        let mut meta = ctx.meta_store.write();
                        let still_valid = ctx.coordinator.with_runtime(|rt_map| {
                            rt_map
                                .get(&sid_task)
                                .is_some_and(|rt| rt.active_quota_timer_gen == Some(timer_gen))
                        }) && meta.sessions.get(&sid_task).is_some_and(|e| {
                            e.lifecycle.is_active()
                                && e.phase == SessionPhase::Idle
                                && e.quota_wait.is_some()
                        });
                        if !still_valid {
                            ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                            return;
                        }
                        ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
                        if let Some(entry) = meta.sessions.get_mut(&sid_task) {
                            entry.quota_wait = None;
                            entry.updated_at_ms = now_ms();
                            entry.rev = entry.rev.saturating_add(1);
                        }
                        let tid = meta.alloc_id("tst");
                        let tev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("quota-drift:{}", sid_task.0)),
                            session_id: Some(sid_task.0.clone()),
                            severity: ToastSeverity::Warning,
                            title: "Quota restored — auto-resume paused".into(),
                            body: "Workspace files changed while parked; review before resuming.".into(),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now_ms(),
                            updated_at_ms: now_ms(),
                            expires_at_ms: Some(now_ms() + 5_000),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: tev });
                        if let Some(summary) = meta.to_summary_lite(&sid_task) {
                            meta.emit(HubPayload::SessionUpsert { session: summary });
                        }
                        meta.mark_dirty(true);
                        meta.idle_notify.notify_waiters();
                        (meta.to_persisted_meta_file(), meta.toast_engine.inbox())
                    };
                    ctx.persist_meta_snapshot(&persisted);
                    ctx.persist_inbox_snapshot(&inbox);
                    return;
                }
            }

            let prompt_text = if cur_wait.was_compact {
                "/compact".to_string()
            } else if let Some(ref orig) = cur_wait.last_user_prompt {
                let trimmed = truncate_chars_boundary(orig.trim(), 1_000);
                format!("{QUOTA_RESUME_PREFIX}{QUOTA_RESUME_ORIGINAL_MARKER}{trimmed}")
            } else {
                QUOTA_RESUME_PREFIX.to_string()
            };
            ctx.resume_session_from_quota_wait(sid_task.clone(), timer_gen, prompt_text)
                .await;
            ctx.coordinator.clear_quota_timer_slot(&sid_task, timer_gen);
        });
        self.coordinator
            .attach_quota_timer_if_gen(&sid, timer_gen, task.abort_handle());
    }
}

impl AppContext {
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
        let override_cmd = self
            .acp_bin_override
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| (p.clone(), vec!["acp".to_string()]));
        let idle_notify = self.meta_store.read().idle_notify.clone();
        self.coordinator
            .get_or_init_acp_manager(override_cmd, idle_notify)
    }

    pub fn is_prompt_still_active(&self, sid: &SessionId, message_id: &str) -> bool {
        let session_active = self.meta_store.read().sessions.get(sid).is_some_and(|e| {
            e.lifecycle.is_active()
                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        });
        if !session_active {
            return false;
        }
        self.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(sid)
                .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                == Some(message_id)
        })
    }

    pub(crate) fn sync_session_margin_from_disk(
        &self,
        sid: &SessionId,
        invalidate_cache: bool,
    ) -> Option<MarginSummary> {
        let (acp_cid, snap_rev) = {
            let meta = self.meta_store.read();
            let entry = meta.sessions.get(sid)?;
            (entry.acp_session_id.clone()?, entry.rev)
        };
        let worker_handle = self
            .acp_manager()
            .handle(sid.as_str())
            .filter(|h| !h.is_dead());
        let has_live_worker = worker_handle.is_some();
        let worker_tasks = worker_handle
            .as_ref()
            .map(AcpWorkerHandle::bg_tasks)
            .unwrap_or_default();
        if invalidate_cache {
            self.disk_cache.invalidate_session(&acp_cid);
        }
        let (full_margin, tasks, _) = self.load_margin_and_tasks_for_session(Some(&acp_cid));
        let now = now_ms();
        let (summary_changed, persisted) = {
            let mut meta = self.meta_store.write();
            if !meta
                .sessions
                .get(sid)
                .is_some_and(|e| e.acp_session_id.as_deref() == Some(acp_cid.as_str()))
            {
                return None;
            }
            let (margin_changed, prev_user_step, need_steps) = self.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.entry(sid.clone()).or_default();
                rt.last_margin_sync_ms = now;
                rt.watermark_seeded_cid = Some(acp_cid.clone());
                if let Some(step) = full_margin.turn_user_step {
                    rt.last_seen_turn_user_step =
                        Some(rt.last_seen_turn_user_step.map_or(step, |cur| cur.max(step)));
                }
                let ch = rt.last_margin_emitted.as_ref() != Some(&full_margin);
                if ch {
                    rt.last_margin_emitted = Some(full_margin.clone());
                }
                (ch, rt.active_turn_prev_user_step, rt.active_turn_need_steps.max(1))
            });
            let mut changed = false;
            if let Some(entry) = meta.sessions.get_mut(sid) {
                let mut preview = full_margin.to_preview();
                let is_busy = matches!(
                    entry.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                );
                if is_busy {
                    preview.outcome_label = None;
                    preview.outcome_kind = None;
                    if preview.steps_total == 0 && entry.margin_preview.steps_total > 0 {
                        preview.steps_done = entry.margin_preview.steps_done;
                        preview.steps_total = entry.margin_preview.steps_total;
                    }
                    let token_from_this_turn =
                        count_steps_after(&full_margin, prev_user_step) >= need_steps;
                    if token_from_this_turn
                        && let Some(tok) = full_margin.turn_output_tokens.filter(|&t| t > 0)
                        && entry.live_turn_output_tokens != Some(tok)
                    {
                        entry.live_turn_output_tokens = Some(tok);
                        entry.rev = entry.rev.saturating_add(1);
                        changed = true;
                    }
                }
                let bg_changed = if entry.rev == snap_rev {
                    let merged = reconcile_acp_bg_tasks(
                        entry.provider,
                        entry.phase,
                        entry.quota_wait.is_some(),
                        has_live_worker,
                        worker_tasks,
                        tasks,
                        &entry.bg_tasks,
                    );
                    if entry.bg_tasks != merged {
                        entry.bg_tasks = merged;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if entry.margin_preview != preview || bg_changed {
                    entry.margin_preview = preview;
                    entry.rev = entry.rev.saturating_add(1);
                    changed = true;
                }
                if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                    let pstack_dir = self.effective_pstack_home(&home);
                    let disk_on = agy_core::pstack::read_session_poteto_mode_at(
                        &home,
                        &pstack_dir,
                        &acp_cid,
                    ) == Some(true);
                    if entry.poteto_mode != disk_on {
                        entry.poteto_mode = disk_on;
                        entry.rev = entry.rev.saturating_add(1);
                        changed = true;
                    }
                }
            }
            if changed && let Some(summary) = meta.to_summary_lite(sid) {
                meta.mark_dirty(false);
                meta.emit(HubPayload::SessionUpsert { session: summary });
            }
            if margin_changed {
                meta.emit(HubPayload::MarginUpdated {
                    session_id: sid.clone(),
                    margin: full_margin.clone(),
                });
            }
            (changed, changed.then(|| meta.to_persisted_meta_file()))
        };
        if let Some(p) = persisted {
            if invalidate_cache {
                self.persist_meta_snapshot(&p);
            } else {
                self.schedule_debounced_meta_persist();
            }
        }
        let _ = summary_changed;
        Some(full_margin)
    }

    pub(crate) fn ensure_turn_watermark_seeded(&self, sid: &SessionId) {
        let acp_cid = self
            .meta_store
            .read()
            .sessions
            .get(sid)
            .and_then(|e| e.acp_session_id.clone());
        let Some(cid) = acp_cid else {
            return;
        };
        let already_seeded = self.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(sid)
                .is_some_and(|rt| rt.watermark_seeded_cid.as_deref() == Some(cid.as_str()))
        });
        if !already_seeded {
            let _ = self.sync_session_margin_from_disk(sid, true);
            self.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.entry(sid.clone()).or_default();
                if rt.watermark_seeded_cid.is_none() {
                    rt.watermark_seeded_cid = Some(cid);
                }
            });
        }
    }

    pub(crate) async fn settle_turn_tokens_in_transcript(
        &self,
        sid: &SessionId,
        msg_id: &str,
        prev_user_step: Option<u64>,
        need_steps: usize,
        margin: &MarginSummary,
    ) {
        if msg_id.is_empty() {
            return;
        }
        let step_flushed = count_steps_after(margin, prev_user_step) >= need_steps.max(1);
        if !step_flushed {
            return;
        }
        self.coordinator.with_runtime_mut(|rt_map| {
            if let Some(rt) = rt_map.get_mut(sid)
                && rt.last_turn_assistant_msg_id.as_deref() == Some(msg_id)
            {
                rt.unflushed_completed_turns = 0;
                rt.watermark_floor = rt.last_seen_turn_user_step;
            }
        });
        let Some(tok) = margin.turn_output_tokens.filter(|&t| t > 0) else {
            return;
        };
        let Ok(t_arc) = self.transcript_store.get_or_load(sid).await else {
            return;
        };
        let mut t_guard = t_arc.lock().await;
        let still_target = self.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(sid)
                .and_then(|rt| rt.last_turn_assistant_msg_id.as_deref())
                == Some(msg_id)
        });
        if !still_target {
            return;
        }
        let Some(updated_msg) = t_guard.merge_turn_telemetry(
            msg_id,
            TurnTelemetry {
                duration_ms: None,
                output_tokens: Some(tok),
                model_name: None,
            },
        ) else {
            return;
        };
        {
            let mut meta = self.meta_store.write();
            if !meta.sessions.contains_key(sid) {
                return;
            }
            meta.emit(HubPayload::MessageAppended {
                session_id: sid.0.clone(),
                message: updated_msg.clone(),
            });
        }
        let _ = self
            .transcript_store
            .append_messages_locked(sid, &mut t_guard, &[updated_msg]);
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
        self.coordinator.with_runtime_mut(|rt_map| {
            let rt = rt_map
                .entry(SessionId::from(session_id.as_str()))
                .or_default();
            rt.gw_cancel_tx = Some(c_tx);
        });
        let gw_cfg = self.meta_store.read().runtime_config.gemini_web.clone();
        let state_dir = self.state_dir.clone();
        let tx = self.coordinator.gw_tx_clone();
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
        self.spawn_mock_turn_with_compact(session_id, false);
    }

    pub fn spawn_mock_turn_with_compact(&self, session_id: String, seal_compact: bool) {
        let ctx = self.clone();
        let sid = SessionId::from(session_id.as_str());
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            complete_mock_turn_with_compact(ctx, sid, seal_compact).await;
        });
        self.coordinator.with_runtime_mut(|rt_map| {
            let rt = rt_map
                .entry(SessionId::from(session_id.as_str()))
                .or_default();
            rt.active_turn = Some(ActiveTurn {
                abort_handle: task.abort_handle(),
                child_pid: None,
            });
        });
    }

    pub(crate) fn resolve_dialog_op(
        &self,
        request_id: String,
        choice: String,
    ) -> Result<CasOutcome, CoordinatorErr> {
        let (outcome, waiter_opt, inbox_opt) = {
            let mut meta = self.meta_store.write();
            if meta
                .toast_engine
                .pending_dialogs()
                .iter()
                .any(|d| d.request_id == request_id)
                && !meta.toast_engine.dialog_has_option(&request_id, &choice)
            {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "invalid dialog option",
                ));
            }
            let dlg_sid = meta
                .toast_engine
                .pending_dialogs()
                .into_iter()
                .find(|d| d.request_id == request_id)
                .map(|d| d.session_id);
            let (outcome, toast_ev) = meta
                .toast_engine
                .resolve_dialog(&request_id, &choice, now_ms());
            match outcome {
                CasOutcome::Applied => {
                    if let Some(ev) = toast_ev {
                        meta.emit(HubPayload::Toast { event: ev });
                    }
                    let waiter = self.coordinator.take_dialog_waiter(&request_id);
                    meta.emit(HubPayload::DialogResolved {
                        request_id,
                        choice: choice.clone(),
                    });
                    if let Some(sid) = dlg_sid {
                        maybe_resume_working(&self.coordinator, &mut meta, &sid);
                    }
                    meta.idle_notify.notify_waiters();
                    (outcome, waiter, Some(meta.toast_engine.inbox()))
                }
                other => (other, None, None),
            }
        };

        if outcome == CasOutcome::Applied {
            if let Some(tx) = waiter_opt {
                let _ = tx.send(choice);
            }
            if let Some(inb) = inbox_opt {
                self.persist_inbox_snapshot(&inb);
            }
        }
        Ok(outcome)
    }

    pub(crate) fn resolve_elicitation_op(
        &self,
        request_id: String,
        req: ElicitationReplyRequest,
    ) -> Result<CasOutcome, CoordinatorErr> {
        let (outcome, waiter_opt, inbox_opt) = {
            let mut meta = self.meta_store.write();
            let elic_sid = meta
                .toast_engine
                .pending_elicitations()
                .into_iter()
                .find(|e| e.request_id == request_id)
                .map(|e| e.session_id);
            if elic_sid.is_some()
                && let Err(msg) = meta.toast_engine.validate_elicitation_reply(&request_id, &req)
            {
                return Err(CoordinatorErr::json(StatusCode::BAD_REQUEST, msg));
            }
            let (outcome, toast_ev) =
                meta.toast_engine
                    .resolve_elicitation(&request_id, &req, now_ms());
            if let Some(ev) = toast_ev {
                meta.emit(HubPayload::Toast { event: ev });
            }
            match outcome {
                CasOutcome::Applied => {
                    let waiter = self.coordinator.take_elicitation_waiter(&request_id);
                    meta.emit(HubPayload::ElicitationResolved {
                        request_id,
                        action: req.action,
                    });
                    if let Some(sid) = elic_sid {
                        maybe_resume_working(&self.coordinator, &mut meta, &sid);
                    }
                    meta.idle_notify.notify_waiters();
                    (outcome, waiter, Some(meta.toast_engine.inbox()))
                }
                other => (other, None, None),
            }
        };

        if outcome == CasOutcome::Applied {
            if let Some(tx) = waiter_opt {
                let _ = tx.send(req);
            }
            if let Some(inb) = inbox_opt {
                self.persist_inbox_snapshot(&inb);
            }
        }
        Ok(outcome)
    }

    pub(crate) async fn resolve_toast_action_op(
        &self,
        toast_id: &str,
        action_id: &str,
        undo_token: Option<&str>,
    ) -> CasOutcome {
        let now = now_ms();
        enum SidePost {
            Dialog {
                tx: Option<oneshot::Sender<String>>,
                choice: String,
            },
            Elicit {
                tx: Option<oneshot::Sender<ElicitationReplyRequest>>,
                action: ElicitationReplyAction,
            },
            UndoDelete {
                session_id: String,
            },
            None,
        }

        let (outcome, post, persisted_opt, inbox_opt) = {
            let mut meta = self.meta_store.write();
            let (outcome, toast_ev, side_effect) = meta
                .toast_engine
                .resolve_toast_action(toast_id, action_id, undo_token, now);
            let has_toast_ev = toast_ev.is_some();
            if let Some(ev) = toast_ev {
                meta.emit(HubPayload::Toast { event: ev });
            }
            match outcome {
                CasOutcome::Applied => {
                    let mut persisted_opt = None;
                    let post = match side_effect {
                        Some(ToastSideEffect::UndoArchive { session_id }) => {
                            let sid = SessionId::from(session_id.as_str());
                            if meta.unarchive_session(&sid, now).is_some() {
                                persisted_opt = Some(meta.to_persisted_meta_file());
                            }
                            SidePost::None
                        }
                        Some(ToastSideEffect::UndoDelete { session_id }) => {
                            SidePost::UndoDelete { session_id }
                        }
                        Some(ToastSideEffect::DialogReply { request_id, choice }) => {
                            let sid = meta
                                .toast_engine
                                .inbox()
                                .into_iter()
                                .find(|t| t.id == toast_id)
                                .and_then(|t| t.session_id);
                            let tx = self.coordinator.take_dialog_waiter(&request_id);
                            meta.emit(HubPayload::DialogResolved {
                                request_id,
                                choice: choice.clone(),
                            });
                            if let Some(s) = sid {
                                maybe_resume_working(&self.coordinator, &mut meta, &s);
                            }
                            SidePost::Dialog { tx, choice }
                        }
                        Some(ToastSideEffect::ElicitationReply { request_id, action }) => {
                            let sid = meta
                                .toast_engine
                                .inbox()
                                .into_iter()
                                .find(|t| t.id == toast_id)
                                .and_then(|t| t.session_id);
                            let tx = self.coordinator.take_elicitation_waiter(&request_id);
                            meta.emit(HubPayload::ElicitationResolved { request_id, action });
                            if let Some(s) = sid {
                                maybe_resume_working(&self.coordinator, &mut meta, &s);
                            }
                            SidePost::Elicit { tx, action }
                        }
                        None => SidePost::None,
                    };
                    meta.idle_notify.notify_waiters();
                    let inbox_opt = has_toast_ev.then(|| meta.toast_engine.inbox());
                    (outcome, post, persisted_opt, inbox_opt)
                }
                other => (
                    other,
                    SidePost::None,
                    None,
                    has_toast_ev.then(|| meta.toast_engine.inbox()),
                ),
            }
        };

        if let Some(inb) = inbox_opt {
            self.persist_inbox_snapshot(&inb);
        }
        if let Some(p) = persisted_opt {
            self.persist_meta_snapshot(&p);
        }
        match post {
            SidePost::Dialog { tx: Some(tx), choice } => {
                let _ = tx.send(choice);
            }
            SidePost::Elicit {
                tx: Some(tx),
                action,
            } => {
                let _ = tx.send(ElicitationReplyRequest {
                    action,
                    values: BTreeMap::new(),
                });
            }
            SidePost::UndoDelete { session_id } => {
                if let Err(err) = self.restore_trashed_session_op(&session_id).await {
                    let body = match err {
                        CoordinatorErr::Empty(st) => format!("HTTP {st}"),
                        CoordinatorErr::Json(_, val) => val
                            .get("error")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| val.to_string()),
                    };
                    let err_now = now_ms();
                    let err_inbox = {
                        let mut meta = self.meta_store.write();
                        let tid = meta.alloc_id("restore-err");
                        let ev = meta.toast_engine.upsert(agy_protocol::session::ToastRecord {
                            id: tid.clone(),
                            dedupe_key: Some(tid),
                            session_id: Some(session_id),
                            severity: agy_protocol::session::ToastSeverity::Error,
                            title: "Restore failed".into(),
                            body,
                            progress_pct: None,
                            repeat_count: 1,
                            created_at_ms: err_now,
                            updated_at_ms: err_now,
                            expires_at_ms: Some(err_now.saturating_add(8_000)),
                            actions: Vec::new(),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.toast_engine.inbox()
                    };
                    self.persist_inbox_snapshot(&err_inbox);
                }
            }
            _ => {}
        }
        outcome
    }

    pub(crate) fn save_gw_bindings(&self) -> Result<usize, std::io::Error> {
        let _persist_guard = self
            .coordinator
            .gw_bindings_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let bindings = self.coordinator.with_chat_bindings(Clone::clone);
        save_chat_bindings_0600(&self.state_dir, &bindings)?;
        Ok(bindings.len())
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
