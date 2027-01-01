use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agy_core::model_catalog::{
    SwitchDecision, evaluate_model_switch, is_non_reasoning_orchestrator_id,
};
use agy_core::quota::primary_remaining_pct;
use agy_core::server_config::AutoCompactConfig;
use agy_protocol::session::{
    AttachmentPayload, BtwTab, ChatMessage, EffortLevel, LifecycleState, MessageRole, ModelEntry,
    PermissionMode, PromptDelivery, ProviderKind, SessionId, SessionPhase, SessionSummaryLite,
    ToastAction, ToastRecord, ToastSeverity,
};
use agy_protocol::triage::TriageMeta;
use agy_protocol::wire::{
    BtwActionRequest, BtwActionResponse, HubPayload, PatchSessionModelRequest, QueueActionRequest,
    QueueActionResponse, SendPromptRequest, TurnRevertResponse,
};
use http::StatusCode;

use crate::coordinator::{
    CoordinatorErr, abort_session_runtime, cleanup_session_dialogs_and_elicitations,
    start_turn_timer,
};
use crate::domain::triage::TriageDag;
use crate::providers::acp::{
    kill_process_group, resolve_agy_agent_command, resolve_agy_cli_binary,
};
use crate::providers::acp_worker::{AcpPromptJob, AcpSessionInit, MAX_QUEUED_PROMPTS};
use crate::providers::btw_runner::{
    BtwRunRequest, BtwStreamEvent, DEFAULT_BTW_MAX_CHARS, DEFAULT_BTW_MAX_TURNS,
    DEFAULT_BTW_TIMEOUT, MAX_BTW_OUTPUT_BYTES, build_main_context_snapshot,
    run_btw_turn_with_fallback, spawn_clean_btw_conversation,
};
use crate::providers::gemini_web::GwChatBinding;
use crate::store::meta_store::{PersistedMetaFile, SessionMetaEntry};
use crate::store::transcript_store::{
    RevertedTurnEntry, TurnCheckpoint, is_valid_session_filename,
};
use crate::{AppContext, format_prompt_display_text, now_ms};

const REWOUND_HISTORY_LIMIT_CHARS: usize = 24_000;

fn format_rewound_history_context(messages: &[ChatMessage]) -> Option<String> {
    let mut blocks = Vec::new();
    for m in messages {
        match m.role {
            MessageRole::User => {
                if !m.text.trim().is_empty() {
                    blocks.push(format!("User: {}", m.text.trim()));
                }
            }
            MessageRole::Assistant => {
                let mut parts = Vec::new();
                if !m.text.trim().is_empty() {
                    parts.push(m.text.trim().to_string());
                }
                for tc in &m.tool_calls {
                    let verb = if tc.verb_done.is_empty() {
                        &tc.kind
                    } else {
                        &tc.verb_done
                    };
                    if !tc.target.is_empty() {
                        parts.push(format!("[tool {verb}: {}]", tc.target));
                    }
                }
                if !parts.is_empty() {
                    blocks.push(format!("Assistant: {}", parts.join("\n")));
                }
            }
            _ => {}
        }
    }
    if blocks.is_empty() {
        return None;
    }
    let joined = blocks.join("\n\n");
    let char_count = joined.chars().count();
    let kept = if char_count > REWOUND_HISTORY_LIMIT_CHARS {
        let skip = char_count - REWOUND_HISTORY_LIMIT_CHARS;
        let tail: String = joined.chars().skip(skip).collect();
        format!("[earlier conversation omitted]\n{tail}")
    } else {
        joined
    };
    Some(format!(
        "Conversation so far, supplied by the client as context:\n\n{kept}"
    ))
}

#[derive(Clone)]
struct LiveBtwLaunch {
    bin: PathBuf,
    cwd: PathBuf,
    tab_id: String,
    question: String,
    asst_msg_id: String,
    prior_messages: Vec<ChatMessage>,
    conversation_id: Option<String>,
    model: Option<ModelEntry>,
    effort: Option<EffortLevel>,
}

impl AppContext {
    pub async fn dispatch_next_queued(&self, sid: String) {
        let session_id = SessionId::from(sid.as_str());
        let pre_cwd = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&session_id) else {
                return;
            };
            if entry.phase != SessionPhase::Idle
                || entry.lifecycle.is_archived()
                || entry.quota_wait.is_some()
            {
                return;
            }
            entry.cwd.clone()
        };
        let has_queued = self.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(&session_id)
                .is_some_and(|rt| !rt.queued_prompts.is_empty())
        });
        if !has_queued {
            return;
        }
        self.ensure_turn_watermark_seeded(&session_id);
        let pre_tree = self.snapshot_store.capture_tree(Path::new(&pre_cwd)).await;
        let t_arc = match self.transcript_store.get_or_load(&session_id).await {
            Ok(a) => a,
            Err(_) => return,
        };
        let mut t_guard = t_arc.lock().await;
        let current_len = t_guard.messages.len();
        let next_is_compact = self.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(&session_id)
                .and_then(|rt| rt.queued_prompts.front())
                .is_some_and(|j| j.is_compact)
        });
        let branching = !t_guard.reverted_turns.is_empty() || t_guard.needs_backend_branch;
        let need_fallback_ctx = t_guard.needs_fallback_context;
        let rewound_context = if branching && !next_is_compact {
            format_rewound_history_context(&t_guard.messages)
        } else {
            None
        };
        let (min_expected_turns, expected_turns) = if branching && !next_is_compact {
            (0, 0)
        } else {
            t_guard.expected_acp_user_turn_bounds()
        };

        let dispatch = {
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get_mut(&session_id) else {
                return;
            };
            if entry.phase != SessionPhase::Idle
                || entry.lifecycle.is_archived()
                || entry.quota_wait.is_some()
            {
                return;
            }
            let now = now_ms();
            let Some((mut job, queued_display, user_msg, asst_msg)) =
                self.coordinator.with_runtime_mut(|rt_map| {
                    let rt = rt_map.get_mut(&session_id)?;
                    let job = rt.queued_prompts.pop_front()?;
                    let queued_display: Vec<String> = rt
                        .queued_prompts
                        .iter()
                        .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                        .collect();
                    let user_msg_id = format!("u-{}-{now}", current_len + 1);
                    let (_, display_text) =
                        format_prompt_display_text(&job.text, &job.attachments);
                    let user_msg = ChatMessage {
                        id: user_msg_id,
                        role: MessageRole::User,
                        text: display_text,
                        thought: None,
                        created_at_ms: now,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                        telemetry: None,
                    };
                    let asst_msg_id = job.message_id.clone();
                    let model_name_for_turn = meta
                        .sessions
                        .get(&session_id)
                        .map(|e| e.model_name.clone())
                        .unwrap_or_default();
                    let asst_msg = ChatMessage {
                        id: asst_msg_id.clone(),
                        role: MessageRole::Assistant,
                        text: String::new(),
                        thought: None,
                        created_at_ms: now,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                        telemetry: Some(agy_protocol::session::TurnTelemetry {
                            duration_ms: None,
                            output_tokens: None,
                            model_name: (!model_name_for_turn.trim().is_empty())
                                .then_some(model_name_for_turn.clone()),
                        }),
                    };
                    start_turn_timer(rt, model_name_for_turn, branching && !job.is_compact);
                    rt.active_prompt_msg_id = Some(asst_msg_id);
                    Some((job, queued_display, user_msg, asst_msg))
                })
            else {
                return;
            };
            if branching && !job.is_compact {
                job.context_prefix = rewound_context;
                meta.bind_acp_session_id(&session_id, None);
            }
            let entry = meta.sessions.get_mut(&session_id).unwrap();
            entry.queued_prompts = queued_display;
            if branching && !job.is_compact {
                entry.reverted_turn_count = 0;
            }

            let (is_gw, cwd, acp_sid, model_id, effort, mode, organizer_triage, poteto_mode) = {
                let entry = meta.sessions.get_mut(&session_id).unwrap();
                entry.message_count = current_len + 2;
                entry.phase = SessionPhase::Working;
                entry.started_work_at_ms = Some(now);
                entry.accumulated_work_ms = 0;
                entry.live_turn_output_tokens = None;
                entry.busy_step = None;
                entry.gw_status = None;
                entry.margin_preview.outcome_label = None;
                entry.margin_preview.outcome_kind = None;
                entry.margin_preview.steps_done = 0;
                entry.margin_preview.steps_total = 0;
                entry.updated_at_ms = now;
                entry.last_message_preview = Some(user_msg.text.clone());
                entry.rev = entry.rev.saturating_add(1);
                (
                    entry.provider == ProviderKind::GeminiWebTasks,
                    entry.cwd.clone(),
                    entry.acp_session_id.clone(),
                    entry.model_id.clone(),
                    entry.effective_effort,
                    entry.mode,
                    entry.organizer_triage,
                    entry.poteto_mode,
                )
            };
            TriageDag::on_turn_started(&mut meta, &session_id, now);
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
                poteto_mode,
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
            poteto_mode,
            job,
            user_msg,
            asst_msg,
            persisted,
        ) = dispatch;

        let new_msgs = [user_msg.clone(), asst_msg];
        let mut anchored_pending_epoch = false;
        if !is_gw
            && t_guard.acp_epoch_msg_id.as_deref()
                == Some(crate::store::transcript_store::PENDING_ACP_EPOCH_SENTINEL)
        {
            t_guard.acp_epoch_msg_id = Some(user_msg.id.clone());
            t_guard.acp_expected_user_turns = None;
            anchored_pending_epoch = true;
        }
        if !job.is_compact {
            if branching {
                t_guard.reverted_turns.clear();
                if is_gw {
                    t_guard.needs_backend_branch = false;
                    t_guard.needs_fallback_context = false;
                    t_guard.acp_expected_user_turns = None;
                    t_guard.acp_epoch_msg_id = None;
                } else {
                    t_guard.needs_fallback_context = false;
                    t_guard.acp_epoch_msg_id = Some(user_msg.id.clone());
                    t_guard.acp_expected_user_turns = None;
                }
            } else if !is_gw
                && t_guard.acp_epoch_msg_id.is_none()
                && let Some(n) = t_guard.acp_expected_user_turns.as_mut()
            {
                *n = n.saturating_add(1);
            }
            t_guard.push_checkpoint(TurnCheckpoint {
                user_message_id: user_msg.id,
                raw_text: job.text.clone(),
                attachments: job.attachments.clone(),
                pre_tree,
            });
        }
        let turn_state =
            (!job.is_compact || anchored_pending_epoch).then(|| t_guard.to_persisted_turn_state());
        let fallback_context = if !is_gw
            && !job.is_compact
            && !branching
            && (acp_sid.is_some() || need_fallback_ctx)
        {
            format_rewound_history_context(&t_guard.messages)
        } else {
            None
        };
        if let Some(state) = turn_state {
            let _ = self
                .transcript_store
                .save_turn_state_async(&session_id, state)
                .await;
        }
        let _ = self
            .transcript_store
            .append_messages_locked(&session_id, &mut t_guard, &new_msgs);
        let hist = t_guard.snapshot_messages();
        drop(t_guard);
        self.persist_meta_snapshot(&persisted);

        if is_gw {
            let (binding, bindings_to_save) = if branching && !job.is_compact {
                let mut saved = None;
                let b = self.coordinator.with_chat_bindings_mut(|bindings| {
                    let b = GwChatBinding {
                        session_id: sid.clone(),
                        gw_session_id: format!("gw-{sid}"),
                        active_cid: None,
                        last_request_id: None,
                        synced_message_count: 0,
                        account: None,
                    };
                    bindings.insert(sid.clone(), b.clone());
                    saved = Some(bindings.clone());
                    b
                });
                (b, saved)
            } else {
                let b = self
                    .coordinator
                    .with_chat_bindings(|bindings| bindings.get(&sid).cloned())
                    .unwrap_or_else(|| GwChatBinding {
                        session_id: sid.clone(),
                        gw_session_id: format!("gw-{sid}"),
                        active_cid: None,
                        last_request_id: None,
                        synced_message_count: 0,
                        account: None,
                    });
                (b, None)
            };
            if bindings_to_save.is_some() {
                let _ = self.save_gw_bindings();
            }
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
            let mut job = job;
            if !job.is_compact && !branching {
                job.fallback_context_prefix = fallback_context;
            }
            let init = AcpSessionInit {
                session_id: sid,
                cwd: PathBuf::from(&cwd),
                existing_acp_session_id: acp_sid,
                expected_user_turns: expected_turns,
                min_expected_user_turns: Some(min_expected_turns),
                allow_missing_failed_turn: false,
                force_fresh_session: branching && !job.is_compact,
                originating_turn_msg_id: Some(job.message_id.clone()),
                needs_fallback_context: need_fallback_ctx && !(branching && !job.is_compact),
                suppress_fallback_toast: false,
                model_id,
                effort,
                mode,
                peers_sock_path,
                peer_token,
                peer_auth_tag,
                poteto_mode,
            };
            self.spawn_acp_turn(init, job);
        }
    }

    pub(crate) async fn send_prompt_op(
        &self,
        id: String,
        req: SendPromptRequest,
    ) -> Result<serde_json::Value, CoordinatorErr> {
        if !is_valid_session_filename(&id) {
            return Err(CoordinatorErr::not_found());
        }
        if req.attachments.len() > 4 {
            return Err(CoordinatorErr::json(
                StatusCode::BAD_REQUEST,
                "too many attachments (max 4)",
            ));
        }
        let total_att_bytes: usize = req.attachments.iter().map(|a| a.base64_data.len()).sum();
        if total_att_bytes > 14_000_000 {
            return Err(CoordinatorErr::json(
                StatusCode::BAD_REQUEST,
                "attachments exceed 14MB limit",
            ));
        }

        let sid = SessionId::from(id.as_str());
        let (pre_cwd, pre_busy) = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            (
                entry.cwd.clone(),
                matches!(
                    entry.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                ),
            )
        };
        let pre_tree = if !pre_busy || req.delivery == PromptDelivery::SteerInterrupt {
            self.snapshot_store.capture_tree(Path::new(&pre_cwd)).await
        } else {
            None
        };

        // Strict SessionTranscript -> MetaStore lock order.
        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let t_guard = t_arc.lock_owned().await;
        self.send_prompt_locked(id, req, pre_tree, t_guard, None)
            .await
            .map(|(_, payload)| payload)
    }

    pub(crate) fn fail_quota_resume_terminal(
        &self,
        sid: &SessionId,
        timer_gen: u64,
        reason: String,
    ) {
        let now = now_ms();
        let (persisted, inbox) = {
            let mut meta = self.meta_store.write();
            let rt_ok = self.coordinator.with_runtime(|rt_map| {
                rt_map
                    .get(sid)
                    .and_then(|rt| rt.active_quota_timer_gen)
                    .is_none_or(|g| g == timer_gen)
            });
            let valid = rt_ok
                && meta.sessions.get(sid).is_some_and(|e| {
                    e.lifecycle.is_active()
                        && e.phase == SessionPhase::Idle
                        && e.quota_wait.is_some()
                });
            if !valid {
                return;
            }
            self.coordinator.clear_quota_timer_slot(sid, timer_gen);
            if let Some(entry) = meta.sessions.get_mut(sid) {
                entry.quota_wait = None;
                entry.phase = SessionPhase::Failed;
                entry.updated_at_ms = now;
                entry.rev = entry.rev.saturating_add(1);
            }
            let tid = meta.alloc_id("tst");
            let tev = meta.toast_engine.upsert(ToastRecord {
                id: tid,
                dedupe_key: Some(format!("quota-wait-fail:{}", sid.0)),
                session_id: Some(sid.0.clone()),
                severity: ToastSeverity::Error,
                title: "Quota auto-resume failed".into(),
                body: reason,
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
            let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, sid, now);
            meta.mark_dirty(true);
            meta.idle_notify.notify_waiters();
            (meta.to_persisted_meta_file(), meta.toast_engine.inbox())
        };
        self.persist_meta_snapshot(&persisted);
        self.persist_inbox_snapshot(&inbox);
    }

    pub(crate) async fn resume_session_from_quota_wait(
        &self,
        sid: SessionId,
        timer_gen: u64,
        prompt_text: String,
    ) {
        let cwd = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&sid) else {
                return;
            };
            if !entry.lifecycle.is_active()
                || entry.phase != SessionPhase::Idle
                || entry.quota_wait.is_none()
            {
                return;
            }
            entry.cwd.clone()
        };
        let pre_tree = self.snapshot_store.capture_tree(Path::new(&cwd)).await;
        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                self.fail_quota_resume_terminal(
                    &sid,
                    timer_gen,
                    format!("Transcript load failed: {e}"),
                );
                return;
            }
        };
        let t_guard = t_arc.lock_owned().await;
        let req = SendPromptRequest {
            text: prompt_text,
            attachments: Vec::new(),
            delivery: PromptDelivery::ImmediateOrQueue,
            client_msg_id: String::new(),
        };
        let res = self
            .send_prompt_locked_inner(sid.0.clone(), req, pre_tree, t_guard, None, Some(timer_gen))
            .await;
        match res {
            Ok(_) => {}
            Err(CoordinatorErr::Json(StatusCode::CONFLICT, ref body))
                if body.get("error").and_then(|v| v.as_str()) == Some("quota_wait_cancelled") => {}
            Err(CoordinatorErr::Json(StatusCode::CONFLICT, ref body))
                if body.get("error").and_then(|v| v.as_str()) == Some("quota_exhausted") =>
            {
                let rearm = {
                    let mut meta = self.meta_store.write();
                    let rt_ok = self.coordinator.with_runtime(|rt_map| {
                        rt_map
                            .get(&sid)
                            .is_some_and(|rt| rt.active_quota_timer_gen == Some(timer_gen))
                    });
                    if !rt_ok {
                        return;
                    }
                    let Some((gk, mut cur_wait)) = meta.sessions.get(&sid).and_then(|e| {
                        if !e.lifecycle.is_active() || e.phase != SessionPhase::Idle {
                            return None;
                        }
                        let w = e.quota_wait.clone()?;
                        if w.retry_count >= 5 {
                            return None;
                        }
                        let key = format!("{}/{}", e.effective_provider_slug(), e.model_id);
                        let gk = meta
                            .find_model(&key)
                            .or_else(|| meta.find_model(&e.model_id))
                            .and_then(|m| m.quota_group_key)?;
                        Some((gk, w))
                    }) else {
                        drop(meta);
                        self.fail_quota_resume_terminal(
                            &sid,
                            timer_gen,
                            "Quota exhausted on resume after retries".into(),
                        );
                        return;
                    };
                    let now = now_ms();
                    let idx = usize::from(cur_wait.retry_count).min(4);
                    let backoff = self.quota_stale_backoff_ms[idx];
                    cur_wait.retry_count = cur_wait.retry_count.saturating_add(1);
                    cur_wait.quota_group_key = gk.clone();
                    cur_wait.resume_at_ms = agy_core::quota::quota_exhausted_reset_at_ms(
                        &meta.quota,
                        &gk,
                        false,
                        now,
                        self.quota_resume_buffer_ms,
                        backoff,
                    )
                    .unwrap_or_else(|| now.saturating_add(backoff));
                    self.coordinator.clear_quota_timer_slot(&sid, timer_gen);
                    if let Some(entry) = meta.sessions.get_mut(&sid) {
                        entry.quota_wait = Some(cur_wait.clone());
                        entry.rev = entry.rev.saturating_add(1);
                    }
                    if let Some(summary) = meta.to_summary_lite(&sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                    meta.mark_dirty(true);
                    (cur_wait, meta.to_persisted_meta_file())
                };
                self.persist_meta_snapshot(&rearm.1);
                self.arm_quota_resume_timer_if_current(sid, rearm.0);
            }
            Err(other) => {
                let reason = match other {
                    CoordinatorErr::Json(_, body) => body
                        .get("error")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| body.to_string()),
                    CoordinatorErr::Empty(code) => code.to_string(),
                };
                self.fail_quota_resume_terminal(&sid, timer_gen, reason);
            }
        }
    }

    pub(crate) async fn send_prompt_locked(
        &self,
        id: String,
        req: SendPromptRequest,
        pre_tree: Option<String>,
        t_guard: tokio::sync::OwnedMutexGuard<crate::store::transcript_store::SessionTranscript>,
        new_session_entry: Option<SessionMetaEntry>,
    ) -> Result<(SessionSummaryLite, serde_json::Value), CoordinatorErr> {
        self.send_prompt_locked_inner(id, req, pre_tree, t_guard, new_session_entry, None)
            .await
    }

    async fn send_prompt_locked_inner(
        &self,
        id: String,
        req: SendPromptRequest,
        pre_tree: Option<String>,
        mut t_guard: tokio::sync::OwnedMutexGuard<crate::store::transcript_store::SessionTranscript>,
        new_session_entry: Option<SessionMetaEntry>,
        quota_resume_timer_gen: Option<u64>,
    ) -> Result<(SessionSummaryLite, serde_json::Value), CoordinatorErr> {
        let allow_missing_failed_turn = quota_resume_timer_gen.is_some();
        let expected_quota_timer_gen = quota_resume_timer_gen;
        let sid = SessionId::from(id.as_str());
        if new_session_entry.is_none() {
            self.ensure_turn_watermark_seeded(&sid);
        }
        let has_acp = match &self.acp_bin_override {
            Some(p) => !p.as_os_str().is_empty(),
            None => resolve_agy_agent_command().is_some(),
        };
        let is_new_session = new_session_entry.is_some();
        let current_msg_count = t_guard.messages.len();
        let branching = !t_guard.reverted_turns.is_empty() || t_guard.needs_backend_branch;
        let need_fallback_ctx = t_guard.needs_fallback_context;
        let manual_compact = agy_protocol::session::is_compact_prompt_text(&req.text);
        if manual_compact && branching {
            return Err(CoordinatorErr::json(
                StatusCode::CONFLICT,
                "Send a prompt or /redo reverted turns before running /compact",
            ));
        }
        let rewound_context = if branching {
            format_rewound_history_context(&t_guard.messages)
        } else {
            None
        };
        let (min_expected_turns, expected_turns) = if branching {
            (0, 0)
        } else {
            t_guard.expected_acp_user_turn_bounds()
        };
        let raw_prompt_text = req.text.clone();
        let raw_prompt_attachments = req.attachments.clone();

        enum PromptAction {
            Gw {
                summary: SessionSummaryLite,
                seq_now: u64,
                asst_msg_id: String,
                model_id: String,
                binding: GwChatBinding,
                bindings_to_save: Option<std::collections::BTreeMap<String, GwChatBinding>>,
                hist: Vec<ChatMessage>,
                attachments: Vec<AttachmentPayload>,
                new_msgs: Vec<ChatMessage>,
                checkpoint: Option<TurnCheckpoint>,
                clear_branch: bool,
                persisted: PersistedMetaFile,
            },
            Acp {
                summary: SessionSummaryLite,
                seq_now: u64,
                init: AcpSessionInit,
                job: AcpPromptJob,
                steer_cancel: bool,
                new_msgs: Vec<ChatMessage>,
                checkpoint: Option<TurnCheckpoint>,
                clear_branch: bool,
                persisted: PersistedMetaFile,
                inbox: Option<Vec<ToastRecord>>,
            },
            Mock {
                summary: SessionSummaryLite,
                seq_now: u64,
                new_msgs: Vec<ChatMessage>,
                checkpoint: Option<TurnCheckpoint>,
                clear_branch: bool,
                seal_compact: bool,
                persisted: PersistedMetaFile,
                inbox: Option<Vec<ToastRecord>>,
            },
        }

        let action = {
            let now = now_ms();
            let mut meta = self.meta_store.write();
            let cur_entry = if let Some(ref pending) = new_session_entry {
                pending.clone()
            } else {
                let Some(existing) = meta.sessions.get(&sid).cloned() else {
                    return Err(CoordinatorErr::not_found());
                };
                existing
            };

            if cur_entry.lifecycle.is_archived() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "session_archived",
                ));
            }
            if let Some(expected_gen) = expected_quota_timer_gen {
                let timer_matches = self.coordinator.with_runtime(|rt_map| {
                    rt_map
                        .get(&sid)
                        .is_some_and(|rt| rt.active_quota_timer_gen == Some(expected_gen))
                });
                if !timer_matches
                    || cur_entry.quota_wait.is_none()
                    || cur_entry.phase != SessionPhase::Idle
                {
                    return Err(CoordinatorErr::json(
                        StatusCode::CONFLICT,
                        "quota_wait_cancelled",
                    ));
                }
            }

            // Idempotent retry check (empty client_msg_id skips dedup!).
            if !req.client_msg_id.trim().is_empty()
                && let Some(prev_seq) = meta.check_client_msg_dedup(&sid, &req.client_msg_id)
            {
                let summary = cur_entry.to_summary_lite(&meta.toast_engine);
                return Ok((
                    summary.clone(),
                    serde_json::json!({
                        "session": summary,
                        "seq": prev_seq,
                        "deduplicated": true,
                    }),
                ));
            }

            let cur_slug = cur_entry.effective_provider_slug().to_string();
            let cur_canonical = format!("{cur_slug}/{}", cur_entry.model_id);
            let model = if meta
                .models
                .iter()
                .any(|m| m.canonical_key().eq_ignore_ascii_case(&cur_canonical))
            {
                meta.resolve_model(&cur_canonical)
            } else {
                meta.resolve_model(&cur_entry.model_id)
            };

            if cur_entry.provider == ProviderKind::External || model.provider == ProviderKind::External
            {
                let slug = if cur_entry.provider == ProviderKind::External {
                    cur_slug
                } else {
                    model.provider_slug().to_string()
                };
                if !is_new_session {
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("ext-unsupported:{slug}")),
                        session_id: Some(id.clone()),
                        severity: ToastSeverity::Warning,
                        title: format!("Provider '{slug}' unsupported in agy-hub"),
                        body: "Switch to an Antigravity or Gemini Web model to send prompts."
                            .into(),
                        progress_pct: None,
                        repeat_count: 1,
                        actions: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                        expires_at_ms: Some(now + 3_000),
                        resolved: false,
                    });
                    let inbox = meta.toast_engine.inbox();
                    meta.emit(HubPayload::Toast { event: ev });
                    meta.idle_notify.notify_waiters();
                    drop(meta);
                    self.persist_inbox_snapshot(&inbox);
                }
                return Err(CoordinatorErr::Json(
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({
                        "error": "external_provider_unsupported",
                        "provider": slug,
                    }),
                ));
            }

            if let Some(ref gk) = model.quota_group_key
                && let Some((0, _)) = primary_remaining_pct(&meta.quota, gk)
            {
                if !is_new_session && expected_quota_timer_gen.is_none() {
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("quota-zero:{gk}")),
                        session_id: Some(id.clone()),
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
                        expires_at_ms: Some(now + 3_000),
                        resolved: false,
                    });
                    let inbox = meta.toast_engine.inbox();
                    meta.emit(HubPayload::Toast { event: ev });
                    meta.idle_notify.notify_waiters();
                    drop(meta);
                    self.persist_inbox_snapshot(&inbox);
                }
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "quota_exhausted",
                ));
            }

            let msg_id = meta.alloc_id("msg");
            let assistant_msg_id = meta.alloc_id("msg");
            let auto_compact_cfg = meta.runtime_config.auto_compact.clone();
            let is_gw = model.provider == ProviderKind::GeminiWebTasks;
            let use_acp_worker = !is_gw && has_acp;
            let is_busy = matches!(
                cur_entry.phase,
                SessionPhase::Working | SessionPhase::WaitingInput
            );

            let mut steer_cancel = false;
            let manual_compact = agy_protocol::session::is_compact_prompt_text(&req.text);
            if is_busy {
                if use_acp_worker && req.delivery == PromptDelivery::ImmediateOrQueue {
                    let (queued_list, depth_err) = self.coordinator.with_runtime_mut(|rt_map| {
                        let rt = rt_map.entry(sid.clone()).or_default();
                        if rt.queued_prompts.len() >= MAX_QUEUED_PROMPTS {
                            (Vec::new(), true)
                        } else {
                            rt.queued_prompts.push_back(AcpPromptJob {
                                message_id: assistant_msg_id,
                                text: req.text,
                                attachments: req.attachments,
                                is_compact: manual_compact,
                                context_prefix: None,
                                fallback_context_prefix: None,
                            });
                            let list = rt
                                .queued_prompts
                                .iter()
                                .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                                .collect();
                            (list, false)
                        }
                    });
                    if depth_err {
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("queue-full:{id}")),
                            session_id: Some(id.clone()),
                            severity: ToastSeverity::Warning,
                            title: "Prompt queue full (max 16)".into(),
                            body: "Wait for a running prompt to finish before queueing more."
                                .into(),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: Some(now + 3_000),
                            resolved: false,
                        });
                        let inbox = meta.toast_engine.inbox();
                        meta.emit(HubPayload::Toast { event: ev });
                        drop(meta);
                        self.persist_inbox_snapshot(&inbox);
                        return Err(CoordinatorErr::json(
                            StatusCode::TOO_MANY_REQUESTS,
                            "prompt queue full",
                        ));
                    }
                    {
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        entry.queued_prompts = queued_list;
                        entry.rev = entry.rev.saturating_add(1);
                    }
                    let summary = meta.to_summary_lite(&sid).unwrap();
                    meta.emit(HubPayload::SessionUpsert {
                        session: summary.clone(),
                    });
                    let seq_now = meta.seq;
                    if !req.client_msg_id.trim().is_empty() {
                        meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                    }
                    let depth = summary.queued_prompts.len();
                    return Ok((
                        summary.clone(),
                        serde_json::json!({
                            "session": summary,
                            "queued": true,
                            "queue_depth": depth,
                            "seq": seq_now,
                        }),
                    ));
                } else if use_acp_worker && req.delivery == PromptDelivery::SteerInterrupt {
                    steer_cancel = true;
                    self.coordinator.with_runtime_mut(|rt_map| {
                        if let Some(rt) = rt_map.get_mut(&sid) {
                            rt.queued_prompts.clear();
                            rt.compact_gate.deferred_post_compact = None;
                        }
                    });
                    if let Some(entry) = meta.sessions.get_mut(&sid) {
                        entry.queued_prompts.clear();
                    }
                    cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
                } else {
                    return Err(CoordinatorErr::json(
                        StatusCode::CONFLICT,
                        "turn already active",
                    ));
                }
            }

            let (att_label, display_text) = format_prompt_display_text(&req.text, &req.attachments);
            let user_msg = ChatMessage {
                id: msg_id,
                role: MessageRole::User,
                text: display_text.clone(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            };

            if let Some(mut fresh_entry) = new_session_entry {
                fresh_entry.lifecycle = LifecycleState::Active {
                    slot_number: meta.alloc_first_free_slot(),
                    parked: false,
                };
                meta.insert_session(fresh_entry);
            }
            let entry = meta.sessions.get_mut(&sid).unwrap();
            if !entry.touched
                && (entry.title.trim().is_empty() || entry.title == "(empty session)")
            {
                let title_src = if req.text.trim().is_empty() && !att_label.is_empty() {
                    att_label.as_str()
                } else {
                    req.text.as_str()
                };
                entry.title = title_src.chars().take(48).collect();
            }
            entry.touched = true;
            if entry.quota_wait.take().is_some() {
                match expected_quota_timer_gen {
                    Some(expected_gen) => {
                        self.coordinator.clear_quota_timer_slot(&sid, expected_gen);
                    }
                    None => self.coordinator.abort_quota_timer(&sid),
                }
            }
            entry.phase = SessionPhase::Working;
            entry.started_work_at_ms = Some(now);
            entry.accumulated_work_ms = 0;
            entry.live_turn_output_tokens = None;
            entry.busy_step = None;
            entry.gw_status = None;
            entry.margin_preview.outcome_label = None;
            entry.margin_preview.outcome_kind = None;
            entry.margin_preview.steps_done = 0;
            entry.margin_preview.steps_total = 0;
            entry.updated_at_ms = now;
            entry.last_message_preview = Some(display_text);
            entry.rev = entry.rev.saturating_add(1);
            if entry.triage.alert.take().is_some() {
                entry.triage.rev = entry.triage.rev.saturating_add(1);
                entry.triage.updated_at_ms = now;
            }
            TriageDag::on_turn_started(&mut meta, &sid, now);
            let entry = meta.sessions.get_mut(&sid).unwrap();

            let session_cwd = entry.cwd.clone();
            let turn_model_id = entry.model_id.clone();
            let turn_model_name = entry.model_name.clone();
            let turn_effort = entry.effective_effort;
            let turn_mode = entry.mode;
            let acp_sid = entry.acp_session_id.clone();
            let organizer_triage = entry.organizer_triage;
            let poteto_mode = entry.poteto_mode;
            let provider_kind = entry.provider;
            let context_tokens = entry.context_tokens;

            if is_gw {
                let asst_msg = ChatMessage {
                    id: assistant_msg_id.clone(),
                    role: MessageRole::Assistant,
                    text: String::new(),
                    thought: None,
                    created_at_ms: now,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: Some(agy_protocol::session::TurnTelemetry {
                        duration_ms: None,
                        output_tokens: None,
                        model_name: (!turn_model_name.trim().is_empty())
                            .then_some(turn_model_name.clone()),
                    }),
                };
                entry.message_count = current_msg_count + 2;
                if branching {
                    entry.reverted_turn_count = 0;
                }
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: user_msg.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: asst_msg.clone(),
                });
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                meta.idle_notify.notify_waiters();

                self.coordinator.with_runtime_mut(|rt_map| {
                    let rt = rt_map.entry(sid.clone()).or_default();
                    start_turn_timer(rt, turn_model_name.clone(), branching);
                    rt.active_prompt_msg_id = Some(assistant_msg_id.clone());
                });
                let (binding, bindings_to_save) = if branching {
                    let mut saved = None;
                    let b = self.coordinator.with_chat_bindings_mut(|bindings| {
                        let b = GwChatBinding {
                            session_id: id.clone(),
                            gw_session_id: format!("gw-{id}"),
                            active_cid: None,
                            last_request_id: None,
                            synced_message_count: 0,
                            account: None,
                        };
                        bindings.insert(id.clone(), b.clone());
                        saved = Some(bindings.clone());
                        b
                    });
                    (b, saved)
                } else {
                    let b = self
                        .coordinator
                        .with_chat_bindings(|bindings| bindings.get(&id).cloned())
                        .unwrap_or_else(|| GwChatBinding {
                            session_id: id.clone(),
                            gw_session_id: format!("gw-{id}"),
                            active_cid: None,
                            last_request_id: None,
                            synced_message_count: 0,
                            account: None,
                        });
                    (b, None)
                };
                let checkpoint = Some(TurnCheckpoint {
                    user_message_id: user_msg.id.clone(),
                    raw_text: raw_prompt_text,
                    attachments: raw_prompt_attachments,
                    pre_tree,
                });

                let mut hist = t_guard.snapshot_messages();
                hist.push(user_msg.clone());
                hist.push(asst_msg.clone());

                PromptAction::Gw {
                    summary,
                    seq_now,
                    asst_msg_id: assistant_msg_id,
                    model_id: turn_model_id,
                    binding,
                    bindings_to_save,
                    hist,
                    attachments: req.attachments,
                    new_msgs: vec![user_msg, asst_msg],
                    checkpoint,
                    clear_branch: branching,
                    persisted,
                }
            } else if use_acp_worker {
                let raw_job = AcpPromptJob {
                    message_id: assistant_msg_id.clone(),
                    text: req.text,
                    attachments: req.attachments,
                    is_compact: manual_compact,
                    context_prefix: (branching && !manual_compact)
                        .then_some(rewound_context)
                        .flatten(),
                    fallback_context_prefix: None,
                };
                let effective_compact_cfg = if branching {
                    AutoCompactConfig {
                        enabled: false,
                        ..auto_compact_cfg
                    }
                } else {
                    auto_compact_cfg
                };
                let compact_msg_id = format!("cmp-{assistant_msg_id}");
                let (job, intercepted) = self.coordinator.with_runtime_mut(|rt_map| {
                    let rt = rt_map.entry(sid.clone()).or_default();
                    let (job, intercepted) = rt.compact_gate.intercept_prompt(
                        raw_job,
                        &effective_compact_cfg,
                        provider_kind,
                        context_tokens,
                        compact_msg_id,
                    );
                    start_turn_timer(rt, turn_model_name.clone(), branching && !manual_compact);
                    rt.active_prompt_msg_id = Some(job.message_id.clone());
                    (job, intercepted)
                });
                let emitted_user_msg = if intercepted {
                    entry.last_message_preview = Some("/compact".to_string());
                    ChatMessage {
                        text: "/compact".to_string(),
                        ..user_msg
                    }
                } else {
                    user_msg
                };
                let active_asst_id = job.message_id.clone();
                let asst_msg = ChatMessage {
                    id: active_asst_id,
                    role: MessageRole::Assistant,
                    text: String::new(),
                    thought: None,
                    created_at_ms: now,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: Some(agy_protocol::session::TurnTelemetry {
                        duration_ms: None,
                        output_tokens: None,
                        model_name: (!turn_model_name.trim().is_empty())
                            .then_some(turn_model_name.clone()),
                    }),
                };
                entry.message_count = current_msg_count + 2;
                let clear_branch = branching && !intercepted && !manual_compact;
                let effective_acp_sid = if clear_branch {
                    entry.reverted_turn_count = 0;
                    meta.bind_acp_session_id(&sid, None);
                    None
                } else {
                    acp_sid
                };
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: emitted_user_msg.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: asst_msg.clone(),
                });
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                meta.idle_notify.notify_waiters();

                let (peers_sock_path, peer_token, peer_auth_tag) =
                    self.mint_worker_peer_env(&sid, effective_acp_sid.clone(), organizer_triage);
                let init = AcpSessionInit {
                    session_id: id.clone(),
                    cwd: PathBuf::from(&session_cwd),
                    existing_acp_session_id: effective_acp_sid,
                    expected_user_turns: expected_turns,
                    min_expected_user_turns: Some(min_expected_turns),
                    allow_missing_failed_turn,
                    force_fresh_session: clear_branch,
                    originating_turn_msg_id: Some(job.message_id.clone()),
                    needs_fallback_context: need_fallback_ctx && !clear_branch,
                    suppress_fallback_toast: false,
                    model_id: turn_model_id,
                    effort: turn_effort,
                    mode: turn_mode,
                    peers_sock_path,
                    peer_token,
                    peer_auth_tag,
                    poteto_mode,
                };
                let checkpoint = (!intercepted && !manual_compact).then(|| TurnCheckpoint {
                    user_message_id: emitted_user_msg.id.clone(),
                    raw_text: raw_prompt_text,
                    attachments: raw_prompt_attachments,
                    pre_tree,
                });
                PromptAction::Acp {
                    summary,
                    seq_now,
                    init,
                    job,
                    steer_cancel,
                    new_msgs: vec![emitted_user_msg, asst_msg],
                    checkpoint,
                    clear_branch,
                    persisted,
                    inbox: steer_cancel.then(|| meta.toast_engine.inbox()),
                }
            } else {
                let mut new_msgs = vec![user_msg.clone()];
                let mut diag_msg_opt = None;
                let mut diag_text_opt = None;
                if self.warn_missing_acp_bin {
                    let text =
                        "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy."
                            .to_string();
                    let diag_msg = ChatMessage {
                        id: assistant_msg_id,
                        role: MessageRole::Assistant,
                        text: text.clone(),
                        thought: None,
                        created_at_ms: now,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                        telemetry: None,
                    };
                    entry.last_message_preview = Some(text.clone());
                    new_msgs.push(diag_msg.clone());
                    diag_msg_opt = Some(diag_msg);
                    diag_text_opt = Some(text);
                }
                if branching && !manual_compact {
                    entry.reverted_turn_count = 0;
                    meta.bind_acp_session_id(&sid, None);
                }
                let checkpoint = (!manual_compact).then(|| TurnCheckpoint {
                    user_message_id: user_msg.id.clone(),
                    raw_text: raw_prompt_text,
                    attachments: raw_prompt_attachments,
                    pre_tree,
                });
                let entry = meta.sessions.get_mut(&sid).unwrap();
                entry.message_count = current_msg_count + new_msgs.len();
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: user_msg,
                });
                let mut inbox_opt = None;
                if let (Some(diag_msg), Some(text)) = (diag_msg_opt, diag_text_opt) {
                    meta.emit(HubPayload::MessageAppended {
                        session_id: id.clone(),
                        message: diag_msg,
                    });
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("missing-acp-bin:{id}")),
                        session_id: Some(id.clone()),
                        severity: ToastSeverity::Warning,
                        title: "Antigravity ACP binary not found".into(),
                        body: text,
                        progress_pct: None,
                        repeat_count: 1,
                        actions: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                        expires_at_ms: Some(now + 3_000),
                        resolved: false,
                    });
                    meta.emit(HubPayload::Toast { event: ev });
                    inbox_opt = Some(meta.toast_engine.inbox());
                }
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                meta.idle_notify.notify_waiters();
                let seal_compact = manual_compact && !self.warn_missing_acp_bin;
                PromptAction::Mock {
                    summary,
                    seq_now,
                    new_msgs,
                    checkpoint,
                    clear_branch: branching && !manual_compact,
                    seal_compact,
                    persisted,
                    inbox: inbox_opt,
                }
            }
        };

        match action {
            PromptAction::Gw {
                summary,
                seq_now,
                asst_msg_id,
                model_id,
                binding,
                bindings_to_save,
                hist,
                attachments,
                new_msgs,
                checkpoint,
                clear_branch,
                persisted,
            } => {
                if clear_branch {
                    t_guard.reverted_turns.clear();
                    t_guard.needs_backend_branch = false;
                    t_guard.needs_fallback_context = false;
                    t_guard.acp_expected_user_turns = None;
                    t_guard.acp_epoch_msg_id = None;
                }
                if let Some(cp) = checkpoint {
                    t_guard.push_checkpoint(cp);
                }
                let turn_state = t_guard.to_persisted_turn_state();
                let _ = self
                    .transcript_store
                    .save_turn_state_async(&sid, turn_state)
                    .await;
                let _ = self
                    .transcript_store
                    .append_messages_locked(&sid, &mut t_guard, &new_msgs);
                drop(t_guard);
                if bindings_to_save.is_some() {
                    let _ = self.save_gw_bindings();
                }
                self.persist_meta_snapshot(&persisted);
                self.spawn_gw_turn(id, asst_msg_id, model_id, binding, hist, attachments);
                Ok((
                    summary.clone(),
                    serde_json::json!({ "session": summary, "seq": seq_now }),
                ))
            }
            PromptAction::Acp {
                summary,
                seq_now,
                init,
                mut job,
                steer_cancel,
                new_msgs,
                checkpoint,
                clear_branch,
                persisted,
                inbox,
            } => {
                if !clear_branch
                    && !job.is_compact
                    && (init.existing_acp_session_id.is_some() || need_fallback_ctx)
                {
                    job.fallback_context_prefix = format_rewound_history_context(&t_guard.messages);
                }
                if clear_branch {
                    t_guard.reverted_turns.clear();
                    t_guard.needs_fallback_context = false;
                    t_guard.acp_epoch_msg_id = Some(new_msgs[0].id.clone());
                    t_guard.acp_expected_user_turns = None;
                } else if t_guard.acp_epoch_msg_id.as_deref()
                    == Some(crate::store::transcript_store::PENDING_ACP_EPOCH_SENTINEL)
                {
                    t_guard.acp_epoch_msg_id = Some(new_msgs[0].id.clone());
                    t_guard.acp_expected_user_turns = None;
                } else if checkpoint.is_some()
                    && t_guard.acp_epoch_msg_id.is_none()
                    && let Some(n) = t_guard.acp_expected_user_turns.as_mut()
                {
                    *n = n.saturating_add(1);
                }
                if let Some(cp) = checkpoint {
                    t_guard.push_checkpoint(cp);
                }
                let turn_state = t_guard.to_persisted_turn_state();
                let _ = self
                    .transcript_store
                    .save_turn_state_async(&sid, turn_state)
                    .await;
                let _ = self
                    .transcript_store
                    .append_messages_locked(&sid, &mut t_guard, &new_msgs);
                drop(t_guard);
                if let Some(inb) = inbox {
                    self.persist_inbox_snapshot(&inb);
                }
                self.persist_meta_snapshot(&persisted);
                self.spawn_acp_turn_with_steer(init, job, steer_cancel);
                Ok((
                    summary.clone(),
                    serde_json::json!({ "session": summary, "seq": seq_now }),
                ))
            }
            PromptAction::Mock {
                summary,
                seq_now,
                new_msgs,
                checkpoint,
                clear_branch,
                seal_compact,
                persisted,
                inbox,
            } => {
                if clear_branch {
                    t_guard.reverted_turns.clear();
                    t_guard.needs_backend_branch = false;
                    t_guard.needs_fallback_context = false;
                    t_guard.acp_expected_user_turns = None;
                    t_guard.acp_epoch_msg_id = None;
                }
                if let Some(cp) = checkpoint {
                    t_guard.push_checkpoint(cp);
                }
                let turn_state = t_guard.to_persisted_turn_state();
                let _ = self
                    .transcript_store
                    .save_turn_state_async(&sid, turn_state)
                    .await;
                let _ = self
                    .transcript_store
                    .append_messages_locked(&sid, &mut t_guard, &new_msgs);
                drop(t_guard);
                self.persist_meta_snapshot(&persisted);
                if let Some(inb) = inbox {
                    self.persist_inbox_snapshot(&inb);
                }
                self.spawn_mock_turn_with_compact(id, seal_compact);
                Ok((
                    summary.clone(),
                    serde_json::json!({ "session": summary, "seq": seq_now }),
                ))
            }
        }
    }

    pub(crate) fn queue_action_op(
        &self,
        id: String,
        req: QueueActionRequest,
    ) -> Result<QueueActionResponse, CoordinatorErr> {
        if !is_valid_session_filename(&id) {
            return Err(CoordinatorErr::not_found());
        }
        let sid = SessionId::from(id.as_str());
        let (resp, persisted) = {
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            if entry.lifecycle.is_archived() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "session_archived",
                ));
            }

            let mut popped_text = None;
            let mut popped_attachments = Vec::new();
            let mut dropped_count = 0usize;
            let updated_list = self.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.get_mut(&sid)?;
                let rebuild = |rt: &crate::coordinator::SessionRuntime| {
                    rt.queued_prompts
                        .iter()
                        .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                        .collect::<Vec<String>>()
                };
                match req {
                    QueueActionRequest::PopLast => {
                        let job = rt.queued_prompts.pop_back()?;
                        popped_text = Some(job.text);
                        popped_attachments = job.attachments;
                        dropped_count = 1;
                        Some(rebuild(rt))
                    }
                    QueueActionRequest::DropLast => {
                        rt.queued_prompts.pop_back()?;
                        dropped_count = 1;
                        Some(rebuild(rt))
                    }
                    QueueActionRequest::ClearAll => {
                        let count = rt.queued_prompts.len();
                        if count == 0 {
                            return None;
                        }
                        rt.queued_prompts.clear();
                        dropped_count = count;
                        Some(Vec::new())
                    }
                }
            });

            let (banner, persisted) = if let Some(list) = updated_list {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                entry.queued_prompts = list;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now_ms();
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                meta.mark_dirty(true);
                meta.idle_notify.notify_waiters();
                let banner = match req {
                    QueueActionRequest::PopLast => "Popped queued prompt to composer".to_string(),
                    QueueActionRequest::DropLast => "Dropped queued prompt".to_string(),
                    QueueActionRequest::ClearAll => format!(
                        "Cleared {dropped_count} queued prompt{}",
                        if dropped_count == 1 { "" } else { "s" }
                    ),
                };
                (banner, Some(meta.to_persisted_meta_file()))
            } else {
                let needs_stale_sync = !meta.sessions[&sid].queued_prompts.is_empty();
                let persisted = if needs_stale_sync {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    entry.queued_prompts.clear();
                    entry.rev = entry.rev.saturating_add(1);
                    entry.updated_at_ms = now_ms();
                    let summary = meta.to_summary_lite(&sid).unwrap();
                    meta.emit(HubPayload::SessionUpsert { session: summary });
                    meta.mark_dirty(true);
                    Some(meta.to_persisted_meta_file())
                } else {
                    None
                };
                ("Queue is empty".to_string(), persisted)
            };

            let summary = meta.to_summary_lite(&sid).unwrap();
            (
                QueueActionResponse {
                    session: summary,
                    popped_text,
                    popped_attachments,
                    dropped_count,
                    banner,
                },
                persisted,
            )
        };
        if let Some(p) = persisted {
            self.persist_meta_snapshot(&p);
        }
        Ok(resp)
    }

    pub(crate) async fn revert_turn_op(
        &self,
        id: String,
    ) -> Result<TurnRevertResponse, CoordinatorErr> {
        if !is_valid_session_filename(&id) {
            return Err(CoordinatorErr::not_found());
        }
        let sid = SessionId::from(id.as_str());
        let (session_cwd, is_busy) = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            if entry.lifecycle.is_archived() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "session_archived",
                ));
            }
            (
                entry.cwd.clone(),
                matches!(
                    entry.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                ),
            )
        };

        let popped_queued = {
            let mut meta = self.meta_store.write();
            let maybe_job = self.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.get_mut(&sid)?;
                let job = rt.queued_prompts.pop_back()?;
                let list: Vec<String> = rt
                    .queued_prompts
                    .iter()
                    .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                    .collect();
                Some((job, list))
            });
            if let Some((job, list)) = maybe_job
                && let Some(entry) = meta.sessions.get_mut(&sid)
            {
                entry.queued_prompts = list;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now_ms();
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                Some((job, summary, persisted))
            } else {
                None
            }
        };
        if let Some((job, summary, persisted)) = popped_queued {
            self.persist_meta_snapshot(&persisted);
            let (messages, reverted_prompts, compacted_through_msg_id) =
                match self.transcript_store.get_or_load(&sid).await {
                    Ok(t_arc) => {
                        let t_guard = t_arc.lock().await;
                        (
                            t_guard.snapshot_messages(),
                            t_guard.reverted_prompt_summaries(),
                            t_guard.effective_compacted_through_msg_id(),
                        )
                    }
                    Err(_) => (Vec::new(), Vec::new(), None),
                };
            return Ok(TurnRevertResponse {
                reverted_turns_remaining: summary.reverted_turn_count,
                session: summary,
                messages,
                restored_text: Some(job.text),
                restored_attachments: job.attachments,
                files_restored: 0,
                reverted_prompts,
                compacted_through_msg_id,
                banner: "Removed queued prompt back to composer".to_string(),
            });
        }

        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let mut t_guard = {
            let mut need_cancel = is_busy;
            let mut acquired = None;
            for _ in 0..3 {
                if need_cancel {
                    let _ = self.cancel_turn_op(id.clone())?;
                    self.acp_manager().cancel_or_steer(&id).await;
                }
                let guard = t_arc.lock().await;
                let still_busy = {
                    let meta = self.meta_store.read();
                    let Some(entry) = meta.sessions.get(&sid) else {
                        return Err(CoordinatorErr::not_found());
                    };
                    if entry.lifecycle.is_archived() {
                        return Err(CoordinatorErr::json(
                            StatusCode::CONFLICT,
                            "session_archived",
                        ));
                    }
                    matches!(
                        entry.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    ) || self.coordinator.with_runtime(|rt_map| {
                        rt_map.get(&sid).is_some_and(|rt| {
                            rt.active_turn.is_some()
                                || rt.active_prompt_msg_id.is_some()
                                || rt.gw_cancel_tx.is_some()
                        })
                    })
                };
                if still_busy {
                    drop(guard);
                    need_cancel = true;
                    continue;
                }
                acquired = Some(guard);
                break;
            }
            let Some(guard) = acquired else {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "Turn still cancelling; try Alt+U again",
                ));
            };
            guard
        };
        let floor_idx = t_guard.compaction_floor_index();
        let mut scan_end = t_guard.messages.len();
        while let Some(uidx) = t_guard.messages[..scan_end]
            .iter()
            .rposition(|m| m.role == MessageRole::User)
        {
            if floor_idx.is_some_and(|floor| uidx <= floor) {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "Cannot revert compacted turns",
                ));
            }
            if agy_protocol::session::is_compact_prompt_text(&t_guard.messages[uidx].text) {
                scan_end = uidx;
                continue;
            }
            break;
        }
        let Some(last_user_idx) = t_guard.messages[..scan_end]
            .iter()
            .rposition(|m| m.role == MessageRole::User)
        else {
            if floor_idx.is_some() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "Cannot revert compacted turns",
                ));
            }
            return Err(CoordinatorErr::json(
                StatusCode::CONFLICT,
                "No question to revert",
            ));
        };

        t_guard.messages.truncate(scan_end);
        let popped_msgs = t_guard.messages.split_off(last_user_idx);
        let surviving_msgs = t_guard.messages.clone();
        t_guard.replace_messages(surviving_msgs.clone());

        let target_user_id = popped_msgs[0].id.clone();
        let checkpoint = if let Some(pos) = t_guard
            .checkpoints
            .iter()
            .rposition(|cp| cp.user_message_id == target_user_id)
        {
            t_guard.checkpoints.remove(pos)
        } else {
            TurnCheckpoint {
                user_message_id: target_user_id,
                raw_text: popped_msgs[0].text.clone(),
                attachments: Vec::new(),
                pre_tree: None,
            }
        };

        let (redo_tree, files_restored, snapshot_warning) =
            if let Some(ref pre_tree) = checkpoint.pre_tree {
                let cur_tree = self
                    .snapshot_store
                    .capture_tree(Path::new(&session_cwd))
                    .await;
                let count = match cur_tree.as_deref() {
                    Some(cur) => {
                        self.snapshot_store
                            .restore_between_trees(Path::new(&session_cwd), cur, pre_tree)
                            .await
                    }
                    None => 0,
                };
                (cur_tree.clone(), count, cur_tree.is_none())
            } else {
                (None, 0, false)
            };

        let restored_text = checkpoint.raw_text.clone();
        let restored_attachments = checkpoint.attachments.clone();
        t_guard.push_reverted_turn(RevertedTurnEntry {
            checkpoint,
            messages: popped_msgs,
            redo_tree,
        });
        t_guard.needs_backend_branch = true;
        let persist_warning = if let Err(e) = self
            .transcript_store
            .rewrite_transcript_locked(&sid, &mut t_guard)
            .await
        {
            eprintln!("warn: failed saving reverted transcript for {}: {e}", sid.0);
            true
        } else {
            false
        };

        let reverted_turns_remaining = t_guard.reverted_turns.len();
        let reverted_prompts = t_guard.reverted_prompt_summaries();
        let compacted_through_msg_id = t_guard.effective_compacted_through_msg_id();
        let msg_count = surviving_msgs.len();
        let last_preview = surviving_msgs
            .iter()
            .rev()
            .find(|m| !m.text.trim().is_empty())
            .map(|m| m.text.clone());

        let (summary, persisted) = {
            let now = now_ms();
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get_mut(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            entry.message_count = msg_count;
            entry.reverted_turn_count = reverted_turns_remaining;
            entry.compacted_through_msg_id = compacted_through_msg_id.clone();
            if entry.quota_wait.take().is_some() {
                self.coordinator.abort_quota_timer(&sid);
            }
            entry.phase = SessionPhase::Idle;
            entry.started_work_at_ms = None;
            entry.accumulated_work_ms = 0;
            entry.live_turn_output_tokens = None;
            entry.busy_step = None;
            entry.last_message_preview = last_preview;
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now;
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.emit(HubPayload::TranscriptReplaced {
                session_id: id.clone(),
                messages: surviving_msgs.clone(),
                reverted_prompts: reverted_prompts.clone(),
                compacted_through_msg_id: compacted_through_msg_id.clone(),
            });
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            meta.mark_dirty(true);
            (summary, meta.to_persisted_meta_file())
        };
        drop(t_guard);
        self.persist_meta_snapshot(&persisted);

        let mut banner = if files_restored > 0 {
            format!(
                "Reverted turn · {files_restored} file{} restored (/redo to restore)",
                if files_restored == 1 { "" } else { "s" }
            )
        } else {
            "Reverted turn (/redo to restore)".to_string()
        };
        if snapshot_warning {
            banner.push_str(" (warning: file snapshot unavailable)");
        }
        if persist_warning {
            banner.push_str(" (warning: turn state save failed)");
        }

        Ok(TurnRevertResponse {
            session: summary,
            messages: surviving_msgs,
            restored_text: Some(restored_text),
            restored_attachments,
            reverted_turns_remaining,
            files_restored,
            reverted_prompts,
            compacted_through_msg_id,
            banner,
        })
    }

    pub(crate) async fn redo_turn_op(
        &self,
        id: String,
    ) -> Result<TurnRevertResponse, CoordinatorErr> {
        if !is_valid_session_filename(&id) {
            return Err(CoordinatorErr::not_found());
        }
        let sid = SessionId::from(id.as_str());
        let session_cwd = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            if entry.lifecycle.is_archived() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "session_archived",
                ));
            }
            if matches!(
                entry.phase,
                SessionPhase::Working | SessionPhase::WaitingInput
            ) {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "Cannot /redo while a turn is running",
                ));
            }
            entry.cwd.clone()
        };

        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let mut t_guard = t_arc.lock().await;
        let Some(reverted) = t_guard.reverted_turns.pop() else {
            return Err(CoordinatorErr::json(
                StatusCode::CONFLICT,
                "Nothing to redo",
            ));
        };

        let (files_restored, snapshot_warning) = if let Some(ref redo_tree) = reverted.redo_tree {
            let cur_tree = self
                .snapshot_store
                .capture_tree(Path::new(&session_cwd))
                .await;
            let count = match cur_tree.as_deref() {
                Some(cur) => {
                    self.snapshot_store
                        .restore_between_trees(Path::new(&session_cwd), cur, redo_tree)
                        .await
                }
                None => 0,
            };
            (count, cur_tree.is_none())
        } else {
            (0, false)
        };

        t_guard.push_checkpoint(reverted.checkpoint);
        for m in reverted.messages {
            t_guard.fold_message(m);
        }
        t_guard.needs_backend_branch = !t_guard.reverted_turns.is_empty();
        let persist_warning = if let Err(e) = self
            .transcript_store
            .rewrite_transcript_locked(&sid, &mut t_guard)
            .await
        {
            eprintln!("warn: failed saving redone transcript for {}: {e}", sid.0);
            true
        } else {
            false
        };

        let (restored_text, restored_attachments) = match t_guard.reverted_turns.last() {
            Some(still_undone) => (
                Some(still_undone.checkpoint.raw_text.clone()),
                still_undone.checkpoint.attachments.clone(),
            ),
            None => (Some(String::new()), Vec::new()),
        };
        let reverted_turns_remaining = t_guard.reverted_turns.len();
        let reverted_prompts = t_guard.reverted_prompt_summaries();
        let compacted_through_msg_id = t_guard.effective_compacted_through_msg_id();
        let next_msgs = t_guard.snapshot_messages();
        let msg_count = next_msgs.len();
        let last_preview = next_msgs
            .iter()
            .rev()
            .find(|m| !m.text.trim().is_empty())
            .map(|m| m.text.clone());

        let (summary, persisted) = {
            let now = now_ms();
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get_mut(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            entry.message_count = msg_count;
            entry.reverted_turn_count = reverted_turns_remaining;
            entry.compacted_through_msg_id = compacted_through_msg_id.clone();
            entry.last_message_preview = last_preview;
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now;
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.emit(HubPayload::TranscriptReplaced {
                session_id: id.clone(),
                messages: next_msgs.clone(),
                reverted_prompts: reverted_prompts.clone(),
                compacted_through_msg_id: compacted_through_msg_id.clone(),
            });
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            meta.mark_dirty(true);
            (summary, meta.to_persisted_meta_file())
        };
        drop(t_guard);
        self.persist_meta_snapshot(&persisted);

        let mut banner = if files_restored > 0 {
            format!(
                "Restored turn · {files_restored} file{} reapplied",
                if files_restored == 1 { "" } else { "s" }
            )
        } else {
            "Restored reverted turn".to_string()
        };
        if snapshot_warning {
            banner.push_str(" (warning: file snapshot unavailable)");
        }
        if persist_warning {
            banner.push_str(" (warning: turn state save failed)");
        }

        Ok(TurnRevertResponse {
            session: summary,
            messages: next_msgs,
            restored_text,
            restored_attachments,
            reverted_turns_remaining,
            files_restored,
            reverted_prompts,
            compacted_through_msg_id,
            banner,
        })
    }

    pub(crate) fn cancel_turn_op(&self, id: String) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();
        let (summary, child_pid, gw_cancel_tx, persisted, inbox) = {
            let mut meta = self.meta_store.write();
            let Some(existing) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            let has_runtime_work = existing.quota_wait.is_some()
                || self.coordinator.with_runtime(|rt_map| {
                    rt_map.get(&sid).is_some_and(|rt| {
                        rt.active_turn.is_some()
                            || rt.active_prompt_msg_id.is_some()
                            || rt.gw_cancel_tx.is_some()
                            || !rt.queued_prompts.is_empty()
                    })
                });
            let is_settled_or_archived = existing.lifecycle.is_archived()
                || matches!(
                    existing.phase,
                    SessionPhase::Idle | SessionPhase::Aborted | SessionPhase::Failed
                );
            if is_settled_or_archived && !has_runtime_work && existing.queued_prompts.is_empty() {
                let had_pending = meta.toast_engine.has_pending_prompt(&id);
                let summary = existing.to_summary_lite(&meta.toast_engine);
                let inbox_opt = if had_pending {
                    cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
                    meta.idle_notify.notify_waiters();
                    Some(meta.toast_engine.inbox())
                } else {
                    None
                };
                drop(meta);
                if let Some(inb) = inbox_opt {
                    self.persist_inbox_snapshot(&inb);
                }
                return Ok(summary);
            }
            let (child_pid, gw_cancel_tx) = abort_session_runtime(self, &sid);
            if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.phase = SessionPhase::Aborted;
                entry.quota_wait = None;
                entry.started_work_at_ms = None;
                entry.accumulated_work_ms = 0;
                entry.live_turn_output_tokens = None;
                entry.busy_step = None;
                entry.bg_tasks.clear();
                entry.queued_prompts.clear();
                entry.gw_status = None;
                entry.external_run_anchor = None;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
            }
            cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
            let summary = meta.sessions[&sid].to_summary_lite(&meta.toast_engine);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
            meta.mark_dirty(true);
            meta.idle_notify.notify_waiters();
            let persisted = meta.to_persisted_meta_file();
            let inbox = meta.toast_engine.inbox();
            (summary, child_pid, gw_cancel_tx, persisted, inbox)
        };
        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        if let Some(tx) = gw_cancel_tx {
            let _ = tx.send(true);
        }
        self.persist_inbox_snapshot(&inbox);
        self.persist_meta_snapshot(&persisted);
        let mgr = self.acp_manager();
        tokio::spawn(async move {
            mgr.cancel_or_steer(&id).await;
        });
        Ok(summary)
    }

    pub(crate) fn patch_model_op(
        &self,
        id: String,
        req: PatchSessionModelRequest,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();

        let result = {
            let mut meta = self.meta_store.write();
            let current_seq = meta.seq;
            let Some(cur_entry) = meta.sessions.get(&sid).cloned() else {
                return Err(CoordinatorErr::not_found());
            };

            if let Some(exp) = req.expected_rev
                && exp != cur_entry.rev
            {
                let latest = cur_entry.to_summary_lite(&meta.toast_engine);
                return Err(CoordinatorErr::Json(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "rev_mismatch",
                        "latest": latest,
                    }),
                ));
            }

            if let Some(ref mid) = req.model_id
                && meta.find_model(mid).is_none()
            {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "unknown model_id",
                ));
            }

            let cur_summary = cur_entry.to_summary_lite(&meta.toast_engine);

            let wants_model_change = req.model_id.as_deref().is_some_and(|mid| {
                if let Some(target) = meta.find_model(mid) {
                    target.id != cur_summary.model_id
                        || target.provider_slug() != cur_summary.effective_provider_slug()
                } else {
                    mid != cur_summary.model_id
                }
            });
            let wants_effort_change = req
                .desired_effort
                .is_some_and(|eff| eff != cur_summary.desired_effort);
            let needs_switch_eval = wants_model_change
                || wants_effort_change
                || req.force_interrupt_expected_seq.is_some();

            let mut push_model_and_effort = false;
            let mut force_aborted = false;
            let mut child_pid_to_kill = None;
            let mut gw_tx_to_cancel = None;

            if needs_switch_eval {
                let target_id = req.model_id.clone().unwrap_or_else(|| {
                    format!(
                        "{}/{}",
                        cur_summary.effective_provider_slug(),
                        cur_summary.model_id
                    )
                });
                let target_model = meta.resolve_model(&target_id);
                let desired_effort = req.desired_effort.unwrap_or(cur_summary.desired_effort);
                let quota_clone = meta.quota.clone();

                let decision = match evaluate_model_switch(
                    &cur_summary,
                    &target_model,
                    desired_effort,
                    &quota_clone,
                    current_seq,
                    req.force_interrupt_expected_seq,
                ) {
                    Ok(d) => d,
                    Err("stale_expected_seq") => {
                        return Err(CoordinatorErr::Json(
                            StatusCode::CONFLICT,
                            serde_json::json!({
                                "error": "stale_expected_seq",
                                "current_seq": current_seq,
                            }),
                        ));
                    }
                    Err(other) => {
                        return Err(CoordinatorErr::json(StatusCode::BAD_REQUEST, other));
                    }
                };

                match decision {
                    SwitchDecision::BlockedQuotaZero { model_id } => {
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("quota-zero:{model_id}")),
                            session_id: Some(id.clone()),
                            severity: ToastSeverity::Warning,
                            title: format!("{} quota exhausted (0%)", target_model.name),
                            body: "Pick another model with remaining capacity".into(),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: now,
                            updated_at_ms: now,
                            expires_at_ms: Some(now + 3_000),
                            resolved: false,
                        });
                        let inbox = meta.toast_engine.inbox();
                        meta.emit(HubPayload::Toast { event: ev });
                        drop(meta);
                        self.persist_inbox_snapshot(&inbox);
                        return Err(CoordinatorErr::Json(
                            StatusCode::CONFLICT,
                            serde_json::json!({ "error": "quota_zero", "model_id": model_id }),
                        ));
                    }
                    SwitchDecision::QueuedNextTurn(mut queued) => {
                        queued.model_id = target_model.canonical_key();
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        if target_model.has_reasoning()
                            && !is_non_reasoning_orchestrator_id(&target_model.id)
                        {
                            entry.desired_effort = desired_effort;
                        } else {
                            queued.desired_effort = entry.desired_effort;
                            queued.effective_effort = entry.effective_effort;
                        }
                        entry.queued_switch = Some(queued);
                    }
                    SwitchDecision::AppliedImmediate {
                        model_id,
                        effective_effort,
                    } => {
                        push_model_and_effort = true;
                        if req.force_interrupt_expected_seq.is_some()
                            && matches!(
                                meta.sessions[&sid].phase,
                                SessionPhase::Working | SessionPhase::WaitingInput
                            )
                        {
                            let (cpid, gtx) = abort_session_runtime(self, &sid);
                            child_pid_to_kill = cpid;
                            gw_tx_to_cancel = gtx;
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.phase = SessionPhase::Aborted;
                                entry.started_work_at_ms = None;
                                entry.accumulated_work_ms = 0;
                                entry.live_turn_output_tokens = None;
                                entry.busy_step = None;
                                entry.bg_tasks.clear();
                                entry.queued_prompts.clear();
                                entry.gw_status = None;
                                entry.external_run_anchor = None;
                            }
                            cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
                            let _ =
                                TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
                            force_aborted = true;
                        }
                        let target_provider_slug = target_model.provider_slug().to_string();
                        let target_has_reasoning = target_model.has_reasoning()
                            && !is_non_reasoning_orchestrator_id(&model_id);
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        if wants_model_change && entry.quota_wait.take().is_some() {
                            self.coordinator.abort_quota_timer(&sid);
                        }
                        if entry.provider != target_model.provider
                            && entry.provider == ProviderKind::AntigravityAcp
                        {
                            entry.bg_tasks.clear();
                        }
                        entry.model_id = model_id;
                        entry.model_name = target_model.name;
                        entry.provider = target_model.provider;
                        entry.provider_slug = Some(target_provider_slug);
                        if target_has_reasoning {
                            entry.desired_effort = desired_effort;
                            entry.effective_effort = effective_effort;
                        }
                        entry.queued_switch = None;
                    }
                }
            }

            {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                entry.model_locked_by = None;
                if let Some(mode) = req.mode {
                    entry.mode = mode;
                }
                if let Some(pm) = req.poteto_mode {
                    entry.poteto_mode = pm;
                }
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
            }
            let acp_cid_opt = meta.sessions[&sid].acp_session_id.clone();

            let summary = meta.sessions[&sid].to_summary_lite(&meta.toast_engine);
            let model_has_reasoning = !is_non_reasoning_orchestrator_id(&summary.model_id)
                && meta
                    .find_model(&format!(
                        "{}/{}",
                        summary.effective_provider_slug(),
                        summary.model_id
                    ))
                    .or_else(|| meta.find_model(&summary.model_id))
                    .is_some_and(|m| m.has_reasoning());
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            meta.idle_notify.notify_waiters();
            let persisted = meta.to_persisted_meta_file();
            (
                summary,
                model_has_reasoning,
                push_model_and_effort,
                force_aborted,
                child_pid_to_kill,
                gw_tx_to_cancel,
                acp_cid_opt,
                persisted,
            )
        };

        let (
            summary,
            model_has_reasoning,
            push_model_and_effort,
            force_aborted,
            child_pid,
            gw_cancel_tx,
            acp_cid_opt,
            persisted,
        ) = result;
        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        if let Some(tx) = gw_cancel_tx {
            let _ = tx.send(true);
        }
        if force_aborted {
            let mgr = self.acp_manager();
            let sid_c = id.clone();
            tokio::spawn(async move {
                mgr.cancel_or_steer(&sid_c).await;
            });
        }
        self.persist_meta_snapshot(&persisted);

        if let Some(pm) = req.poteto_mode
            && let Some(ref cid) = acp_cid_opt
            && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        {
            let pstack_dir = self.effective_pstack_home(&home);
            let now_sec = (now as f64) / 1000.0;
            if let Err(e) =
                agy_core::pstack::set_session_poteto_mode_at(&home, &pstack_dir, cid, pm, now_sec)
            {
                eprintln!("agy-hub: failed to persist poteto_mode for {cid}: {e}");
                let mut meta = self.meta_store.write();
                let tid = meta.alloc_id("tst");
                let ev = meta.toast_engine.upsert(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("pstack-write-err:{id}")),
                    session_id: Some(id.clone()),
                    severity: ToastSeverity::Warning,
                    title: "Poteto mode config write failed".into(),
                    body: e,
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 4_000),
                    resolved: false,
                });
                let inbox = meta.toast_engine.inbox();
                meta.emit(HubPayload::Toast { event: ev });
                drop(meta);
                self.persist_inbox_snapshot(&inbox);
            } else {
                if let Some(brain) = agy_core::margin::find_brain_dir(&home, cid) {
                    agy_core::pstack::clear_brain_pstack_state(&brain);
                }
                let _ = self.sync_session_margin_from_disk(&sid, true);
            }
        }

        let mgr = self.acp_manager();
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
        Ok(summary)
    }

    pub(crate) fn resolve_btw_binary(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.btw_bin_override {
            return (!p.as_os_str().is_empty()).then(|| p.clone());
        }
        if self.acp_bin_override.is_some() {
            return None;
        }
        resolve_agy_cli_binary()
    }

    fn find_session_model(
        meta: &crate::store::meta_store::MetaState,
        provider_slug: &str,
        model_id: &str,
    ) -> Option<agy_protocol::session::ModelEntry> {
        let canonical = format!("{provider_slug}/{model_id}");
        meta.find_model(&canonical)
            .or_else(|| meta.find_model(model_id))
    }

    fn spawn_live_btw_turn(
        &self,
        sid: SessionId,
        initial: LiveBtwLaunch,
        turn_gen: u64,
        aborted: Arc<AtomicBool>,
    ) {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let ctx = self.clone();
        let sid_for_reg = sid.clone();
        let tab_id_for_reg = initial.tab_id.clone();
        let aborted_for_task = aborted.clone();
        let handle = tokio::spawn(async move {
            if ready_rx.await.is_err() || aborted_for_task.load(Ordering::Acquire) {
                return;
            }
            let mut cur = initial;
            loop {
                if aborted_for_task.load(Ordering::Acquire) {
                    break;
                }
                let main_msgs = ctx
                    .transcript_store
                    .snapshot_messages(&sid)
                    .await
                    .unwrap_or_default();
                let snapshot = build_main_context_snapshot(
                    &main_msgs,
                    DEFAULT_BTW_MAX_TURNS,
                    DEFAULT_BTW_MAX_CHARS,
                );
                let run_req = BtwRunRequest {
                    bin: cur.bin.clone(),
                    cwd: cur.cwd.clone(),
                    question: cur.question.clone(),
                    snapshot,
                    prior_messages: cur.prior_messages.clone(),
                    conversation_id: cur.conversation_id.clone(),
                    model: cur.model.clone(),
                    effort: cur.effort,
                    timeout: DEFAULT_BTW_TIMEOUT,
                    max_output_bytes: MAX_BTW_OUTPUT_BYTES,
                    aborted: aborted_for_task.clone(),
                };
                let sid_pid = sid.clone();
                let tab_pid = cur.tab_id.clone();
                let ctx_pid = ctx.clone();
                let sid_ev = sid.clone();
                let tab_ev = cur.tab_id.clone();
                let msg_ev = cur.asst_msg_id.clone();
                let ctx_ev = ctx.clone();
                let aborted_ev = aborted_for_task.clone();

                let btw_step_state = std::sync::Arc::new(std::sync::Mutex::new((None::<i64>, false)));
                let btw_step_state_ev = btw_step_state.clone();
                let outcome = run_btw_turn_with_fallback(
                    &run_req,
                    move |pid| ctx_pid.coordinator.set_btw_child_pid(&sid_pid, &tab_pid, turn_gen, pid),
                    move |ev| {
                        let mut meta = ctx_ev.meta_store.write();
                        if aborted_ev.load(Ordering::Acquire)
                            || !ctx_ev.coordinator.is_btw_task_owner(&sid_ev, &tab_ev, turn_gen)
                        {
                            return;
                        }
                        let Some(entry) = meta.sessions.get_mut(&sid_ev) else {
                            return;
                        };
                        let Some(tab) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_ev) else {
                            return;
                        };
                        match ev {
                            BtwStreamEvent::Init { conversation_id } => {
                                if !conversation_id.is_empty() {
                                    tab.conversation_id = Some(conversation_id);
                                }
                            }
                            BtwStreamEvent::TextDelta { step_index, mut delta } => {
                                if delta.is_empty() {
                                    return;
                                }
                                let mut step_st = btw_step_state_ev
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                let (last_step, saw_tool) = *step_st;
                                if let Some(msg) = tab.messages.iter_mut().find(|m| m.id == msg_ev) {
                                    if !msg.text.is_empty()
                                        && (saw_tool
                                            || last_step.is_some_and(|prev| prev != step_index))
                                    {
                                        let sep = crate::providers::acp_worker::step_separator_newlines(
                                            crate::providers::acp_worker::count_trailing_nl(
                                                0,
                                                &msg.text,
                                            ),
                                            &delta,
                                        );
                                        if !sep.is_empty() {
                                            delta.insert_str(0, sep);
                                        }
                                    }
                                    msg.text.push_str(&delta);
                                } else {
                                    tab.messages.push(ChatMessage {
                                        id: msg_ev.clone(),
                                        role: MessageRole::Assistant,
                                        text: delta.clone(),
                                        thought: None,
                                        created_at_ms: now_ms(),
                                        tool_calls: Vec::new(),
                                        is_recovered: false,
                                        telemetry: None,
                                    });
                                }
                                *step_st = (Some(step_index), false);
                                meta.emit(HubPayload::BtwDelta {
                                    session_id: sid_ev.0.clone(),
                                    tab_id: tab_ev.clone(),
                                    message_id: msg_ev.clone(),
                                    text_delta: delta,
                                    thought_delta: None,
                                    tool_call: None,
                                    done: false,
                                });
                            }
                            BtwStreamEvent::ToolStep(tc) => {
                                {
                                    let mut step_st = btw_step_state_ev
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    step_st.1 = true;
                                }
                                if let Some(msg) = tab.messages.iter_mut().find(|m| m.id == msg_ev) {
                                    if let Some(pos) =
                                        msg.tool_calls.iter().position(|t| t.id == tc.id)
                                    {
                                        msg.tool_calls[pos] = tc.clone();
                                    } else {
                                        msg.tool_calls.push(tc.clone());
                                    }
                                } else {
                                    tab.messages.push(ChatMessage {
                                        id: msg_ev.clone(),
                                        role: MessageRole::Assistant,
                                        text: String::new(),
                                        thought: None,
                                        created_at_ms: now_ms(),
                                        tool_calls: vec![tc.clone()],
                                        is_recovered: false,
                                        telemetry: None,
                                    });
                                }
                                meta.emit(HubPayload::BtwDelta {
                                    session_id: sid_ev.0.clone(),
                                    tab_id: tab_ev.clone(),
                                    message_id: msg_ev.clone(),
                                    text_delta: String::new(),
                                    thought_delta: None,
                                    tool_call: Some(tc),
                                    done: false,
                                });
                            }
                            BtwStreamEvent::Result(_) | BtwStreamEvent::LegacyResult(_) => {}
                        }
                    },
                )
                .await;

                if aborted_for_task.load(Ordering::Acquire) {
                    break;
                }

                let now = now_ms();
                let (next_launch, persisted_opt) = {
                    let mut meta = ctx.meta_store.write();
                    let still_owner = ctx.coordinator.is_btw_task_owner(&sid, &cur.tab_id, turn_gen);
                    if !still_owner || !meta.sessions.contains_key(&sid) {
                        break;
                    }
                    let (next_q_opt, cwd, provider_slug, model_id, effort, updated_cid) = {
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        let Some(tab) = entry.btw_tabs.iter_mut().find(|t| t.id == cur.tab_id)
                        else {
                            ctx.coordinator
                                .clear_btw_task_if_gen(&sid, &cur.tab_id, turn_gen);
                            break;
                        };
                        match outcome.result {
                            Ok(ref res) => {
                                if !res.conversation_id.trim().is_empty() {
                                    tab.conversation_id =
                                        Some(res.conversation_id.trim().to_string());
                                }
                                if let Some(msg) =
                                    tab.messages.iter_mut().find(|m| m.id == cur.asst_msg_id)
                                {
                                    if !res.response.is_empty() {
                                        msg.text = res.response.clone();
                                    }
                                } else {
                                    tab.messages.push(ChatMessage {
                                        id: cur.asst_msg_id.clone(),
                                        role: MessageRole::Assistant,
                                        text: res.response.clone(),
                                        thought: None,
                                        created_at_ms: now,
                                        tool_calls: Vec::new(),
                                        is_recovered: false,
                                        telemetry: None,
                                    });
                                }
                            }
                            Err(ref err_msg) => {
                                tab.conversation_id = None;
                                let formatted = format!("Error: {err_msg}");
                                if let Some(msg) =
                                    tab.messages.iter_mut().find(|m| m.id == cur.asst_msg_id)
                                {
                                    if msg.text.is_empty() {
                                        msg.text = formatted;
                                    } else {
                                        msg.text.push('\n');
                                        msg.text.push_str(&formatted);
                                    }
                                } else {
                                    tab.messages.push(ChatMessage {
                                        id: cur.asst_msg_id.clone(),
                                        role: MessageRole::Assistant,
                                        text: formatted,
                                        thought: None,
                                        created_at_ms: now,
                                        tool_calls: Vec::new(),
                                        is_recovered: false,
                                        telemetry: None,
                                    });
                                }
                            }
                        }
                        let next_q = if !tab.queued_prompts.is_empty() {
                            Some(tab.queued_prompts.remove(0))
                        } else {
                            tab.working = false;
                            None
                        };
                        let updated_cid = tab.conversation_id.clone();
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                        (
                            next_q,
                            PathBuf::from(&entry.cwd),
                            entry.effective_provider_slug().to_string(),
                            entry.model_id.clone(),
                            entry.effective_effort,
                            updated_cid,
                        )
                    };

                    let model = Self::find_session_model(&meta, &provider_slug, &model_id);
                    let next_launch = if let Some(next_q) = next_q_opt {
                        let user_id = meta.alloc_id("bmsg");
                        let reply_id = meta.alloc_id("bmsg");
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        let prior_messages = if let Some(tab) =
                            entry.btw_tabs.iter_mut().find(|t| t.id == cur.tab_id)
                        {
                            let prior = tab.messages.clone();
                            tab.messages.push(ChatMessage {
                                id: user_id,
                                role: MessageRole::User,
                                text: next_q.clone(),
                                thought: None,
                                created_at_ms: now,
                                tool_calls: Vec::new(),
                                is_recovered: false,
                                telemetry: None,
                            });
                            tab.messages.push(ChatMessage {
                                id: reply_id.clone(),
                                role: MessageRole::Assistant,
                                text: String::new(),
                                thought: None,
                                created_at_ms: now,
                                tool_calls: Vec::new(),
                                is_recovered: false,
                                telemetry: None,
                            });
                            tab.working = true;
                            prior
                        } else {
                            Vec::new()
                        };
                        Some(LiveBtwLaunch {
                            bin: cur.bin.clone(),
                            cwd,
                            tab_id: cur.tab_id.clone(),
                            question: next_q,
                            asst_msg_id: reply_id,
                            prior_messages,
                            conversation_id: updated_cid,
                            model,
                            effort: Some(effort),
                        })
                    } else {
                        ctx.coordinator
                            .clear_btw_task_if_gen(&sid, &cur.tab_id, turn_gen);
                        None
                    };

                    let entry = &meta.sessions[&sid];
                    let tabs = entry.btw_tabs.clone();
                    let active_tab = entry.active_btw_tab.clone();
                    let parent_summary = entry.to_summary_lite(&meta.toast_engine);
                    // Emit done delta before BtwUpdated so clients applying snapshots keep tab.working accurate for queued follow-ups.
                    meta.emit(HubPayload::BtwDelta {
                        session_id: sid.0.clone(),
                        tab_id: cur.tab_id.clone(),
                        message_id: cur.asst_msg_id.clone(),
                        text_delta: String::new(),
                        thought_delta: None,
                        tool_call: None,
                        done: true,
                    });
                    meta.emit(HubPayload::BtwUpdated {
                        session_id: sid.0.clone(),
                        tabs,
                        active_tab,
                    });
                    meta.emit(HubPayload::SessionUpsert {
                        session: parent_summary,
                    });
                    meta.mark_dirty(true);
                    meta.idle_notify.notify_waiters();
                    (next_launch, Some(meta.to_persisted_meta_file()))
                };
                if let Some(p) = persisted_opt {
                    ctx.persist_meta_snapshot(&p);
                }
                match next_launch {
                    Some(next) => cur = next,
                    None => break,
                }
            }
        });

        let abort_handle = handle.abort_handle();
        if self
            .coordinator
            .attach_btw_abort_handle(&sid_for_reg, &tab_id_for_reg, turn_gen, abort_handle)
        {
            let _ = ready_tx.send(());
        } else {
            handle.abort();
        }
    }

    pub(crate) async fn btw_action_op(
        &self,
        id: String,
        req: BtwActionRequest,
    ) -> Result<BtwActionResponse, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();

        if let BtwActionRequest::PromoteTab { ref tab_id } = req {
            let child_id = {
                let mut meta = self.meta_store.write();
                let Some(entry) = meta.sessions.get(&sid) else {
                    return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                };
                if !entry.btw_tabs.iter().any(|t| &t.id == tab_id) {
                    return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                }
                SessionId::from(meta.alloc_id("sess"))
            };
            let child_t_arc = match self.transcript_store.get_or_load(&child_id).await {
                Ok(a) => a,
                Err(e) => {
                    return Err(CoordinatorErr::json(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        e.to_string(),
                    ));
                }
            };
            let mut child_t_guard = child_t_arc.lock().await;
            let promote_res = (|| {
                let mut meta = self.meta_store.write();
                let extracted = {
                    match meta.sessions.get_mut(&sid) {
                        None => None,
                        Some(entry) => match entry.btw_tabs.iter().position(|t| &t.id == tab_id) {
                            None => None,
                            Some(pos) => {
                                let btw_pid = self.coordinator.abort_btw_tab(&sid, tab_id);
                                let tab = entry.btw_tabs.remove(pos);
                                if entry.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                                    entry.active_btw_tab =
                                        entry.btw_tabs.last().map(|t| t.id.clone());
                                }
                                entry.rev = entry.rev.saturating_add(1);
                                Some((
                                    entry.cwd.clone(),
                                    entry.repo_group.clone(),
                                    entry.model_id.clone(),
                                    entry.model_name.clone(),
                                    entry.provider,
                                    tab.messages,
                                    btw_pid,
                                ))
                            }
                        },
                    }
                };
                let (parent_cwd, parent_repo, model_id, model_name, provider, tab_msgs, btw_pid) =
                    extracted?;
                let slot_number = meta.alloc_first_free_slot();
                let title = tab_msgs
                    .first()
                    .map(|m| m.text.chars().take(48).collect())
                    .unwrap_or_else(|| "Promoted /btw".into());
                let last_preview = tab_msgs
                    .iter()
                    .rev()
                    .find(|m| !m.text.is_empty())
                    .map(|m| m.text.clone());
                let child_entry = SessionMetaEntry {
                    id: child_id.clone(),
                    rev: 1,
                    title,
                    repo_group: parent_repo,
                    cwd: parent_cwd,
                    parent_id: Some(sid.clone()),
                    lifecycle: LifecycleState::Active {
                        slot_number,
                        parked: false,
                    },
                    phase: SessionPhase::Idle,
                    triage: TriageMeta {
                        rev: 1,
                        updated_at_ms: now,
                        ..Default::default()
                    },
                    started_work_at_ms: None,
                    updated_at_ms: now,
                    message_count: tab_msgs.len(),
                    touched: true,
                    model_id,
                    model_name: model_name.clone(),
                    desired_effort: EffortLevel::Medium,
                    effective_effort: EffortLevel::Medium,
                    mode: PermissionMode::Default,
                    last_message_preview: last_preview,
                    provider,
                    btw_tabs: vec![BtwTab {
                        id: "btw-1".into(),
                        index: 1,
                        model_name,
                        messages: Vec::new(),
                        working: false,
                        queued_prompts: Vec::new(),
                        conversation_id: None,
                    }],
                    active_btw_tab: Some("btw-1".into()),
                    ..Default::default()
                };
                let child_summary = child_entry.to_summary_lite(&meta.toast_engine);
                meta.insert_session(child_entry);
                meta.emit(HubPayload::SessionUpsert {
                    session: child_summary.clone(),
                });
                let parent_entry = &meta.sessions[&sid];
                let tabs = parent_entry.btw_tabs.clone();
                let active_tab = parent_entry.active_btw_tab.clone();
                let parent_summary = parent_entry.to_summary_lite(&meta.toast_engine);
                meta.emit(HubPayload::BtwUpdated {
                    session_id: id,
                    tabs: tabs.clone(),
                    active_tab: active_tab.clone(),
                });
                meta.emit(HubPayload::SessionUpsert {
                    session: parent_summary,
                });
                meta.mark_dirty(true);
                meta.idle_notify.notify_waiters();
                let persisted = meta.to_persisted_meta_file();
                Some((
                    BtwActionResponse {
                        tabs,
                        active_tab,
                        promoted_session: Some(child_summary),
                        summary_text: None,
                        popped_text: None,
                        banner: None,
                    },
                    tab_msgs,
                    persisted,
                    btw_pid,
                ))
            })();
            let Some((resp_obj, tab_msgs, persisted, btw_pid)) = promote_res else {
                drop(child_t_guard);
                let _ = self
                    .transcript_store
                    .remove_session_transcript(&child_id)
                    .await;
                return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
            };
            if let Some(pid) = btw_pid {
                kill_process_group(pid);
            }
            for m in &tab_msgs {
                child_t_guard.fold_message(m.clone());
            }
            drop(child_t_guard);
            if !tab_msgs.is_empty() {
                let _ = self
                    .transcript_store
                    .append_messages(&child_id, &tab_msgs)
                    .await;
            }
            self.persist_meta_snapshot(&persisted);
            return Ok(resp_obj);
        }

        if let BtwActionRequest::Prompt {
            ref attachments, ..
        } = req
        {
            if attachments.len() > 4 {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "too many attachments (max 4)",
                ));
            }
            let total_att_bytes: usize = attachments.iter().map(|a| a.base64_data.len()).sum();
            if total_att_bytes > 14_000_000 {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "attachments exceed 14MB limit",
                ));
            }
        }

        let btw_bin = self.resolve_btw_binary();
        let (resp_obj, persisted_opt, kill_pid, clean_cid, launch_opt) = {
            let mut meta = self.meta_store.write();
            if !meta.sessions.contains_key(&sid) {
                return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
            }
            let mut summary_text = None;
            let mut popped_text = None;
            let mut banner = None;
            let mut dirty = true;
            let mut kill_pid: Option<u32> = None;
            let mut clean_cid: Option<String> = None;
            let mut launch_opt: Option<(LiveBtwLaunch, u64, Arc<AtomicBool>)> = None;

            match req {
                BtwActionRequest::NewTab { model_id } => {
                    let mname = model_id.as_deref().map(|mid| meta.resolve_model(mid).name);
                    let idx = self.coordinator.with_runtime_mut(|rt_map| {
                        let rt = rt_map.entry(sid.clone()).or_default();
                        let next = rt.next_btw_idx.max(2);
                        rt.next_btw_idx = next + 1;
                        next
                    });
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let tid = format!("btw-{idx}");
                    entry.btw_tabs.push(BtwTab {
                        id: tid.clone(),
                        index: idx,
                        model_name: mname.unwrap_or_else(|| entry.model_name.clone()),
                        messages: Vec::new(),
                        working: false,
                        queued_prompts: Vec::new(),
                        conversation_id: None,
                    });
                    entry.active_btw_tab = Some(tid);
                    entry.rev = entry.rev.saturating_add(1);
                }
                BtwActionRequest::CloseTab { tab_id } => {
                    kill_pid = self.coordinator.abort_btw_tab(&sid, &tab_id);
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    if let Some(pos) = entry.btw_tabs.iter().position(|t| t.id == tab_id) {
                        let removed = entry.btw_tabs.remove(pos);
                        clean_cid = removed.conversation_id.filter(|c| !c.trim().is_empty());
                    }
                    if entry.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                        entry.active_btw_tab = entry.btw_tabs.last().map(|t| t.id.clone());
                    }
                    entry.rev = entry.rev.saturating_add(1);
                    meta.idle_notify.notify_waiters();
                }
                BtwActionRequest::SelectTab { tab_id } => {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    if !entry.btw_tabs.iter().any(|t| t.id == tab_id) {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    }
                    entry.active_btw_tab = Some(tab_id);
                    entry.rev = entry.rev.saturating_add(1);
                }
                BtwActionRequest::ClearTab { tab_id } => {
                    kill_pid = self.coordinator.abort_btw_tab(&sid, &tab_id);
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    if let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.messages.clear();
                        t.working = false;
                        t.queued_prompts.clear();
                        clean_cid = t.conversation_id.take().filter(|c| !c.trim().is_empty());
                    }
                    entry.rev = entry.rev.saturating_add(1);
                    meta.idle_notify.notify_waiters();
                }
                BtwActionRequest::SummarizeTab { tab_id } => {
                    dirty = false;
                    let entry = &meta.sessions[&sid];
                    let Some(t) = entry.btw_tabs.iter().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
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
                    kill_pid = self.coordinator.abort_btw_tab(&sid, &tab_id);
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    t.working = false;
                    t.queued_prompts.clear();
                    if kill_pid.is_some() {
                        t.conversation_id = None;
                    }
                    entry.rev = entry.rev.saturating_add(1);
                    meta.idle_notify.notify_waiters();
                }
                BtwActionRequest::Prompt {
                    tab_id,
                    text,
                    attachments,
                } => {
                    let (_, display_text) = format_prompt_display_text(&text, &attachments);
                    let resolved_tab_id = {
                        let existing = meta.sessions[&sid]
                            .btw_tabs
                            .iter()
                            .any(|t| t.id == tab_id);
                        if existing {
                            tab_id
                        } else if !meta.sessions[&sid].btw_tabs.is_empty() {
                            let entry = &meta.sessions[&sid];
                            entry
                                .active_btw_tab
                                .as_deref()
                                .filter(|act| entry.btw_tabs.iter().any(|t| t.id == *act))
                                .map(str::to_string)
                                .unwrap_or_else(|| entry.btw_tabs[0].id.clone())
                        } else {
                            let idx = self.coordinator.with_runtime_mut(|rt_map| {
                                let rt = rt_map.entry(sid.clone()).or_default();
                                let next = rt.next_btw_idx.max(1);
                                rt.next_btw_idx = next + 1;
                                next
                            });
                            let new_tid = format!("btw-{idx}");
                            let entry = meta.sessions.get_mut(&sid).unwrap();
                            entry.btw_tabs.push(BtwTab {
                                id: new_tid.clone(),
                                index: idx,
                                model_name: entry.model_name.clone(),
                                messages: Vec::new(),
                                working: false,
                                queued_prompts: Vec::new(),
                                conversation_id: None,
                            });
                            entry.active_btw_tab = Some(new_tid.clone());
                            new_tid
                        }
                    };
                    if let Some(bin) = btw_bin.clone() {
                        let (cwd, provider_slug, model_id, effort) = {
                            let entry = &meta.sessions[&sid];
                            (
                                PathBuf::from(&entry.cwd),
                                entry.effective_provider_slug().to_string(),
                                entry.model_id.clone(),
                                entry.effective_effort,
                            )
                        };
                        let model = Self::find_session_model(&meta, &provider_slug, &model_id);
                        let is_working = meta.sessions[&sid]
                            .btw_tabs
                            .iter()
                            .find(|t| t.id == resolved_tab_id)
                            .unwrap()
                            .working;
                        if is_working {
                            let entry = meta.sessions.get_mut(&sid).unwrap();
                            let tab = entry
                                .btw_tabs
                                .iter_mut()
                                .find(|t| t.id == resolved_tab_id)
                                .unwrap();
                            if tab.queued_prompts.len() >= MAX_QUEUED_PROMPTS {
                                return Err(CoordinatorErr::json(
                                    StatusCode::TOO_MANY_REQUESTS,
                                    "too many queued /btw prompts",
                                ));
                            }
                            tab.queued_prompts.push(display_text);
                            entry.active_btw_tab = Some(resolved_tab_id);
                            entry.rev = entry.rev.saturating_add(1);
                            entry.updated_at_ms = now;
                        } else {
                            let msg_id = meta.alloc_id("bmsg");
                            let reply_id = meta.alloc_id("bmsg");
                            let entry = meta.sessions.get_mut(&sid).unwrap();
                            let tab = entry
                                .btw_tabs
                                .iter_mut()
                                .find(|t| t.id == resolved_tab_id)
                                .unwrap();
                            let prior_messages = tab.messages.clone();
                            let conversation_id = tab.conversation_id.clone();
                            tab.messages.push(ChatMessage {
                                id: msg_id,
                                role: MessageRole::User,
                                text: display_text.clone(),
                                thought: None,
                                created_at_ms: now,
                                tool_calls: Vec::new(),
                                is_recovered: false,
                                telemetry: None,
                            });
                            tab.messages.push(ChatMessage {
                                id: reply_id.clone(),
                                role: MessageRole::Assistant,
                                text: String::new(),
                                thought: None,
                                created_at_ms: now,
                                tool_calls: Vec::new(),
                                is_recovered: false,
                                telemetry: None,
                            });
                            tab.working = true;
                            entry.active_btw_tab = Some(resolved_tab_id.clone());
                            entry.rev = entry.rev.saturating_add(1);
                            entry.updated_at_ms = now;
                            let (turn_gen, aborted, prev_pid) =
                                self.coordinator.reserve_btw_task(&sid, resolved_tab_id.clone());
                            kill_pid = prev_pid;
                            launch_opt = Some((
                                LiveBtwLaunch {
                                    bin,
                                    cwd,
                                    tab_id: resolved_tab_id,
                                    question: display_text,
                                    asst_msg_id: reply_id,
                                    prior_messages,
                                    conversation_id,
                                    model,
                                    effort: Some(effort),
                                },
                                turn_gen,
                                aborted,
                            ));
                        }
                        meta.idle_notify.notify_waiters();
                    } else {
                        let msg_id = meta.alloc_id("bmsg");
                        let reply_id = meta.alloc_id("bmsg");
                        let entry = meta.sessions.get_mut(&sid).unwrap();
                        let tab = entry
                            .btw_tabs
                            .iter_mut()
                            .find(|t| t.id == resolved_tab_id)
                            .unwrap();
                        tab.messages.push(ChatMessage {
                            id: msg_id,
                            role: MessageRole::User,
                            text: display_text.clone(),
                            thought: None,
                            created_at_ms: now,
                            tool_calls: Vec::new(),
                            is_recovered: false,
                            telemetry: None,
                        });
                        tab.messages.push(ChatMessage {
                            id: reply_id,
                            role: MessageRole::Assistant,
                            text: format!("[/btw] {display_text}"),
                            thought: None,
                            created_at_ms: now,
                            tool_calls: Vec::new(),
                            is_recovered: false,
                            telemetry: None,
                        });
                        entry.active_btw_tab = Some(resolved_tab_id);
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                    }
                }
                BtwActionRequest::PopQueued { tab_id } => {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    if let Some(txt) = t.queued_prompts.pop() {
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                        popped_text = Some(txt);
                        banner = Some("Popped queued /btw prompt".to_string());
                        meta.idle_notify.notify_waiters();
                    } else {
                        dirty = false;
                        banner = Some("/btw queue is empty".to_string());
                    }
                }
                BtwActionRequest::DropQueued { tab_id } => {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    if t.queued_prompts.pop().is_some() {
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                        banner = Some("Dropped queued /btw prompt".to_string());
                        meta.idle_notify.notify_waiters();
                    } else {
                        dirty = false;
                        banner = Some("/btw queue is empty".to_string());
                    }
                }
                BtwActionRequest::ClearQueued { tab_id } => {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    let n = t.queued_prompts.len();
                    if n > 0 {
                        t.queued_prompts.clear();
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                        banner = Some(format!(
                            "Cleared {n} queued /btw prompt{}",
                            if n == 1 { "" } else { "s" }
                        ));
                        meta.idle_notify.notify_waiters();
                    } else {
                        dirty = false;
                        banner = Some("/btw queue is empty".to_string());
                    }
                }
                BtwActionRequest::PromoteTab { .. } => unreachable!(),
            }

            let entry = &meta.sessions[&sid];
            let tabs = entry.btw_tabs.clone();
            let active_tab = entry.active_btw_tab.clone();
            let parent_summary = dirty.then(|| entry.to_summary_lite(&meta.toast_engine));
            meta.emit(HubPayload::BtwUpdated {
                session_id: id,
                tabs: tabs.clone(),
                active_tab: active_tab.clone(),
            });
            if let Some(session) = parent_summary {
                meta.emit(HubPayload::SessionUpsert { session });
            }
            let persisted = if dirty {
                meta.mark_dirty(true);
                Some(meta.to_persisted_meta_file())
            } else {
                None
            };
            (
                BtwActionResponse {
                    tabs,
                    active_tab,
                    promoted_session: None,
                    summary_text,
                    popped_text,
                    banner,
                },
                persisted,
                kill_pid,
                clean_cid,
                launch_opt,
            )
        };
        if let Some(pid) = kill_pid {
            kill_process_group(pid);
        }
        if let Some(cid) = clean_cid
            && let Some(bin) = btw_bin
        {
            spawn_clean_btw_conversation(bin, cid);
        }
        if let Some(p) = persisted_opt {
            self.persist_meta_snapshot(&p);
        }
        if let Some((launch, turn_gen, aborted)) = launch_opt {
            self.spawn_live_btw_turn(sid, launch, turn_gen, aborted);
        }
        Ok(resp_obj)
    }
}
