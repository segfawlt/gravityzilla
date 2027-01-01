use std::path::PathBuf;

use agy_core::model_catalog::is_non_reasoning_orchestrator_id;
use agy_protocol::session::{
    ChatMessage, MessageRole, SessionId, SessionPhase, ToastRecord, ToastSeverity,
};
use agy_protocol::wire::HubPayload;
use tokio::sync::mpsc;

use crate::coordinator::{
    append_assistant_text_to_transcript, apply_promoted_switch, apply_quota_wait_park_in_meta,
    cleanup_session_dialogs_and_elicitations, clear_turn_timer, extract_original_user_prompt,
    count_steps_after, finish_turn_timer, format_quota_wait_notice, pause_turn_timer,
    resolve_quota_wait_promoted_switch, start_turn_timer,
};
use crate::domain::triage::TriageDag;
use crate::providers::acp_worker::AcpWorkerEvent;
use crate::providers::gemini_web::GwEvent;
use crate::{AppContext, format_prompt_display_text, now_ms};

impl AppContext {
    pub fn ensure_pumps_started(&self) {
        if !self.coordinator.claim_pumps_start() {
            return;
        }
        let _ = self.acp_manager();
        if let Some(rx) = self.coordinator.take_acp_rx() {
            spawn_acp_pump(self.clone(), rx);
        }
        if let Some(rx) = self.coordinator.take_gw_rx() {
            spawn_gw_pump(self.clone(), rx);
        }
    }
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
                    reloaded,
                    replayed_user_turns,
                    originating_turn_msg_id,
                    fallback_triggered,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if ctx.meta_store.read().sessions.contains_key(&sid)
                        && let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await
                    {
                        let mut t_guard = t_arc.lock().await;
                        let mut dirty_turns = false;
                        if fallback_triggered && !t_guard.needs_fallback_context {
                            t_guard.needs_fallback_context = true;
                            dirty_turns = true;
                        }
                        if !reloaded {
                            if t_guard.needs_backend_branch {
                                t_guard.needs_backend_branch = false;
                                dirty_turns = true;
                            }
                            if let Some(ref orig_asst_id) = originating_turn_msg_id {
                                let epoch_uid = t_guard
                                    .messages
                                    .iter()
                                    .rposition(|m| m.id == *orig_asst_id)
                                    .and_then(|pos| {
                                        t_guard.messages[..pos]
                                            .iter()
                                            .rev()
                                            .find(|m| m.role == MessageRole::User)
                                            .map(|m| m.id.clone())
                                    });
                                let first_id = t_guard.messages.first().map(|m| m.id.as_str());
                                if let Some(uid) = epoch_uid {
                                    let is_very_first_msg = first_id == Some(uid.as_str());
                                    let cur_epoch_is_newer = t_guard
                                        .acp_epoch_msg_id
                                        .as_deref()
                                        .filter(|id| {
                                            *id != crate::store::transcript_store::PENDING_ACP_EPOCH_SENTINEL
                                        })
                                        .and_then(|cur| t_guard.message_index(cur))
                                        .zip(t_guard.message_index(&uid))
                                        .is_some_and(|(cur_idx, new_idx)| cur_idx > new_idx);
                                    if is_very_first_msg {
                                        if t_guard.acp_expected_user_turns.is_some() {
                                            t_guard.acp_expected_user_turns = None;
                                            dirty_turns = true;
                                        }
                                    } else if !cur_epoch_is_newer
                                        && (t_guard.acp_epoch_msg_id.as_deref()
                                            != Some(uid.as_str())
                                            || t_guard.acp_expected_user_turns.is_some())
                                    {
                                        t_guard.acp_epoch_msg_id = Some(uid);
                                        t_guard.acp_expected_user_turns = None;
                                        dirty_turns = true;
                                    }
                                }
                            } else if !t_guard.messages.is_empty()
                                && t_guard.acp_epoch_msg_id.is_none()
                            {
                                t_guard.acp_epoch_msg_id = Some(
                                    crate::store::transcript_store::PENDING_ACP_EPOCH_SENTINEL
                                        .to_string(),
                                );
                                t_guard.acp_expected_user_turns = None;
                                dirty_turns = true;
                            }
                        } else if t_guard.acp_epoch_msg_id.is_none()
                            && let Some(rep) = replayed_user_turns
                            && originating_turn_msg_id.is_some()
                            && t_guard.expected_acp_user_turn_bounds().0 > rep.saturating_add(1)
                        {
                            t_guard.acp_expected_user_turns = Some(rep.saturating_add(1));
                            dirty_turns = true;
                        }
                        if dirty_turns {
                            if !ctx.meta_store.read().sessions.contains_key(&sid) {
                                drop(t_guard);
                                ctx.transcript_store.evict_cached(&sid);
                            } else {
                                let state = t_guard.to_persisted_turn_state();
                                let _ = ctx.transcript_store.save_turn_state_async(&sid, state).await;
                                drop(t_guard);
                            }
                        } else {
                            drop(t_guard);
                        }
                    }
                    let (persisted, sync_poteto_target) = {
                        let mut meta = ctx.meta_store.write();
                        let prev_cid = meta
                            .sessions
                            .get(&sid)
                            .and_then(|e| e.acp_session_id.clone());
                        let bound = meta.bind_acp_session_id(&sid, Some(acp_session_id.clone()));
                        if bound && prev_cid.as_deref() != Some(acp_session_id.as_str()) {
                            ctx.coordinator.with_runtime_mut(|rt_map| {
                                if let Some(rt) = rt_map.get_mut(&sid) {
                                    rt.watermark_seeded_cid = None;
                                    rt.last_seen_turn_user_step = None;
                                    rt.watermark_floor = None;
                                    rt.active_turn_prev_user_step = None;
                                    rt.unflushed_completed_turns = 0;
                                    rt.active_turn_need_steps = 1;
                                }
                            });
                        }
                        let mut poteto_changed = false;
                        let mut sync_target: Option<bool> = None;
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                                let pstack_dir = ctx.effective_pstack_home(&home);
                                let disk_mode = agy_core::pstack::read_session_poteto_mode_at(
                                    &home,
                                    &pstack_dir,
                                    &acp_session_id,
                                );
                                if !reloaded {
                                    // Fresh session: meta_store is authoritative over stale init.poteto_mode.
                                    if entry.poteto_mode && disk_mode != Some(true) {
                                        sync_target = Some(true);
                                    } else if !entry.poteto_mode && disk_mode == Some(true) {
                                        sync_target = Some(false);
                                    }
                                } else if !entry.poteto_mode && disk_mode == Some(true) {
                                    entry.poteto_mode = true;
                                    entry.rev = entry.rev.saturating_add(1);
                                    poteto_changed = true;
                                }
                            } else if entry.poteto_mode {
                                sync_target = Some(true);
                            }
                        }
                        if bound || poteto_changed {
                            if let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            (Some(meta.to_persisted_meta_file()), sync_target)
                        } else {
                            (None, sync_target)
                        }
                    };
                    if let Some(target_on) = sync_poteto_target
                        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
                    {
                        let pstack_dir = ctx.effective_pstack_home(&home);
                        let now_sec = (now as f64) / 1000.0;
                        if let Err(e) = agy_core::pstack::set_session_poteto_mode_at(
                            &home,
                            &pstack_dir,
                            &acp_session_id,
                            target_on,
                            now_sec,
                        ) {
                            eprintln!("agy-hub: failed to sync poteto_mode for {acp_session_id}: {e}");
                        }
                    }
                    if let Some(p) = persisted {
                        ctx.persist_meta_snapshot(&p);
                    }
                }
                AcpWorkerEvent::FallbackContextDelivered { session_id } => {
                    let sid = SessionId::from(session_id.as_str());
                    if ctx.meta_store.read().sessions.contains_key(&sid)
                        && let Ok(t_arc) = ctx.transcript_store.get_or_load(&sid).await
                    {
                        let mut t_guard = t_arc.lock().await;
                        if t_guard.needs_fallback_context {
                            if !ctx.meta_store.read().sessions.contains_key(&sid) {
                                drop(t_guard);
                                ctx.transcript_store.evict_cached(&sid);
                            } else {
                                t_guard.needs_fallback_context = false;
                                let state = t_guard.to_persisted_turn_state();
                                let _ = ctx.transcript_store.save_turn_state_async(&sid, state).await;
                            }
                        }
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
                            let guard_active = entry.queued_switch.is_some();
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
                            let post_stale = ctx.coordinator.with_runtime_mut(|rt_map| {
                                let rt = rt_map.entry(sid.clone()).or_default();
                                rt.compact_gate.on_usage_update(context_tokens, thr);
                                rt.compact_gate.post_compact_stale
                            });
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
                        let model_name = entry.model_name.clone();
                        ctx.coordinator.with_runtime_mut(|rt_map| {
                            let rt = rt_map.entry(sid.clone()).or_default();
                            if rt.turn_active_since.is_none() && rt.turn_accumulated_ms == 0 {
                                start_turn_timer(rt, model_name, false);
                            }
                        });
                        entry.phase = SessionPhase::Working;
                        if entry.started_work_at_ms.is_none() {
                            entry.started_work_at_ms = Some(now);
                        }
                        entry.busy_step = None;
                        entry.margin_preview.outcome_label = None;
                        entry.margin_preview.outcome_kind = None;
                        entry.margin_preview.steps_done = 0;
                        entry.margin_preview.steps_total = 0;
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
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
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
                            telemetry: None,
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
                        ctx.transcript_store.evict_cached(&sid);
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
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let tool_finished = !matches!(
                        tool_call.status.as_str(),
                        "running" | "pending" | "in_progress"
                    );
                    let is_housekeeping = tool_call.is_housekeeping();
                    let busy_opt = (!is_housekeeping)
                        .then(|| format!("{} {}", tool_call.verb_active, tool_call.target))
                        .filter(|b| !b.trim().is_empty());
                    let updated_msg = t_guard.upsert_tool_call(&message_id, tool_call, now);
                    let msg_count = t_guard.messages.len();
                    let (removed, should_sync_margin) = {
                        let mut meta = ctx.meta_store.write();
                        if !meta.sessions.contains_key(&sid) {
                            (true, false)
                        } else {
                            let mut updated = false;
                            if let Some(entry) = meta.sessions.get_mut(&sid) {
                                if let Some(b) = busy_opt {
                                    entry.busy_step = Some(b);
                                }
                                entry.message_count = msg_count;
                                updated = true;
                            }
                            let last_sync = ctx.coordinator.with_runtime(|rt_map| {
                                rt_map
                                    .get(&sid)
                                    .map(|rt| rt.last_margin_sync_ms)
                                    .unwrap_or(0)
                            });
                            if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                                meta.emit(HubPayload::MessageAppended {
                                    session_id: session_id.clone(),
                                    message: updated_msg.clone(),
                                });
                                meta.emit(HubPayload::SessionUpsert { session: summary });
                            }
                            (false, tool_finished || now.saturating_sub(last_sync) >= 400)
                        }
                    };
                    if removed {
                        drop(t_guard);
                        ctx.transcript_store.evict_cached(&sid);
                    } else {
                        let _ = ctx
                            .transcript_store
                            .append_messages_locked(&sid, &mut t_guard, &[updated_msg]);
                        drop(t_guard);
                        if should_sync_margin {
                            ctx.sync_session_margin_from_disk(&sid, false);
                        }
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
                            let next = if matches!(
                                entry.phase,
                                SessionPhase::Aborted | SessionPhase::Failed
                            ) || entry.quota_wait.is_some()
                            {
                                Vec::new()
                            } else {
                                bg_tasks
                            };
                            if entry.bg_tasks != next {
                                entry.bg_tasks = next;
                                entry.rev = entry.rev.saturating_add(1);
                                updated = true;
                            }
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
                    let is_active_turn = ctx.coordinator.with_runtime(|rt_map| {
                        rt_map
                            .get(&sid)
                            .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                            == Some(message_id.as_str())
                    });
                    if !is_active_turn {
                        drop(t_guard);
                        continue;
                    }

                    let turn_ok = phase == SessionPhase::Idle && error.is_none();
                    let compact_ok = is_compact && turn_ok;
                    let is_failure = phase != SessionPhase::Aborted
                        && (phase == SessionPhase::Failed || error.is_some());
                    if is_failure {
                        ctx.coordinator.with_runtime_mut(|rt_map| {
                            if let Some(rt) = rt_map.get_mut(&sid) {
                                pause_turn_timer(rt);
                            }
                        });
                        let last_user_prompt = extract_original_user_prompt(&t_guard.messages);
                        drop(t_guard);
                        let ctx_fail = ctx.clone();
                        tokio::spawn(async move {
                            let quota_wait_opt = ctx_fail
                                .probe_quota_wait_for_failure(
                                    &sid,
                                    error.as_deref(),
                                    is_compact,
                                    last_user_prompt,
                                )
                                .await;
                            let Ok(t_arc) = ctx_fail.transcript_store.get_or_load(&sid).await else {
                                return;
                            };
                            let mut t_guard = t_arc.lock().await;
                            finalize_acp_failure_locked(
                                &ctx_fail,
                                FailureTurnInfo {
                                    sid,
                                    session_id,
                                    message_id,
                                    phase,
                                    error,
                                    is_compact,
                                    now,
                                },
                                quota_wait_opt,
                                &mut t_guard,
                            )
                            .await;
                        });
                        continue;
                    }

                    let worker_bg_tasks = ctx
                        .acp_manager()
                        .handle(&session_id)
                        .filter(|h| !h.is_dead())
                        .map(|h| h.bg_tasks())
                        .unwrap_or_default();
                    let outcome_opt = {
                        let mut meta = ctx.meta_store.write();
                        let still_active = meta.sessions.get(&sid).is_some_and(|e| {
                            e.lifecycle.is_active()
                                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
                        }) && ctx.coordinator.with_runtime(|rt_map| {
                            rt_map
                                .get(&sid)
                                .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                == Some(message_id.as_str())
                        });
                        if !still_active {
                            None
                        } else {
                            let mut err_delta_ev = None;
                            let mut err_appended_ev = None;
                            if is_compact && !turn_ok && error.is_none() {
                                let cancel_mark = "[compact cancelled]";
                                let (ev, _) = append_assistant_text_to_transcript(
                                    &mut t_guard,
                                    &session_id,
                                    &message_id,
                                    cancel_mark,
                                    now,
                                );
                                match ev {
                                    Some(HubPayload::TurnDelta { .. }) => err_delta_ev = ev,
                                    Some(HubPayload::MessageAppended { .. }) => {
                                        err_appended_ev = ev
                                    }
                                    _ => {}
                                }
                            }
                            let final_msg = t_guard.find_message(&message_id).cloned();
                            let msg_count = t_guard.messages.len();
                            let last_preview = t_guard
                                .messages
                                .iter()
                                .rev()
                                .find(|m| !m.text.is_empty())
                                .map(|m| m.text.clone());

                            if compact_ok {
                                let asst_pos = t_guard
                                    .messages
                                    .iter()
                                    .position(|m| m.id == message_id)
                                    .unwrap_or(t_guard.messages.len());
                                let floor_uid = t_guard.messages[..asst_pos]
                                    .iter()
                                    .rev()
                                    .find(|m| m.role == MessageRole::User)
                                    .map(|m| m.id.clone())
                                    .unwrap_or_else(|| message_id.clone());
                                t_guard.seal_compaction_floor(floor_uid);
                            }

                            let fallback_accum = meta
                                .sessions
                                .get(&sid)
                                .map_or(0, |e| e.accumulated_work_ms);
                            let fallback_started = meta
                                .sessions
                                .get(&sid)
                                .and_then(|e| e.started_work_at_ms);
                            let live_tok = meta
                                .sessions
                                .get(&sid)
                                .and_then(|e| e.live_turn_output_tokens);
                            let has_acp_cid = meta
                                .sessions
                                .get(&sid)
                                .is_some_and(|e| e.acp_session_id.is_some());
                            let (
                                post_stale,
                                queued_list,
                                duration_ms,
                                rt_model,
                                prev_user_step,
                                need_steps,
                            ) =
                                ctx.coordinator.with_runtime_mut(|rt_map| {
                                    let rt = rt_map.entry(sid.clone()).or_default();
                                    let (dur, mod_name, prev_step, need) = finish_turn_timer(
                                        rt,
                                        fallback_accum,
                                        fallback_started,
                                        now,
                                        Some(&message_id),
                                    );
                                    if turn_ok && has_acp_cid {
                                        rt.unflushed_completed_turns = need;
                                        rt.watermark_floor = prev_step;
                                    }
                                    rt.active_prompt_msg_id = None;
                                    if let Ok(Some(job)) = rt
                                        .compact_gate
                                        .on_turn_finished(is_compact, turn_ok)
                                    {
                                        rt.queued_prompts.push_front(job);
                                    }
                                    let list: Vec<String> = rt
                                        .queued_prompts
                                        .iter()
                                        .map(|j| {
                                            format_prompt_display_text(&j.text, &j.attachments).1
                                        })
                                        .collect();
                                    (
                                        rt.compact_gate.post_compact_stale,
                                        list,
                                        dur,
                                        mod_name,
                                        prev_step,
                                        need,
                                    )
                                });
                            let turn_model = rt_model.or_else(|| {
                                meta.sessions.get(&sid).map(|e| e.model_name.clone())
                            });
                            let final_msg = t_guard
                                .merge_turn_telemetry(
                                    &message_id,
                                    agy_protocol::session::TurnTelemetry {
                                        duration_ms: Some(duration_ms),
                                        output_tokens: live_tok,
                                        model_name: turn_model,
                                    },
                                )
                                .or(final_msg);

                            let next_seq = meta.seq.saturating_add(1);
                            let (promoted, acp_cid) =
                                if let Some(entry) = meta.sessions.get_mut(&sid) {
                                    entry.phase = phase;
                                    entry.busy_step = None;
                                    entry.bg_tasks = if phase == SessionPhase::Idle {
                                        worker_bg_tasks
                                    } else {
                                        Vec::new()
                                    };
                                    entry.started_work_at_ms = None;
                                    entry.accumulated_work_ms = 0;
                                    entry.live_turn_output_tokens = None;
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
                                        entry.compacted_through_msg_id =
                                            t_guard.compacted_through_msg_id.clone();
                                        entry.reverted_turn_count = 0;
                                    }
                                    entry.post_compact_stale = post_stale;
                                    entry.queued_prompts = queued_list;
                                    entry.rev = entry.rev.saturating_add(1);
                                    (entry.queued_switch.take(), entry.acp_session_id.clone())
                                } else {
                                    (None, None)
                                };

                            cleanup_session_dialogs_and_elicitations(
                                &ctx,
                                &mut meta,
                                &session_id,
                                now,
                            );
                            if let Some(ev) = err_delta_ev {
                                meta.emit(ev);
                            }
                            if let Some(ev) = err_appended_ev {
                                meta.emit(ev);
                            }
                            if let Some(ref msg) = final_msg {
                                meta.emit(HubPayload::MessageAppended {
                                    session_id: session_id.clone(),
                                    message: msg.clone(),
                                });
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
                                let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                                    &mut meta,
                                    &sid,
                                    now,
                                );
                            }
                            meta.mark_dirty(true);
                            meta.idle_notify.notify_waiters();
                            Some((
                                final_msg,
                                acp_cid,
                                prev_user_step,
                                need_steps,
                                meta.to_persisted_meta_file(),
                                meta.toast_engine.inbox(),
                            ))
                        }
                    };
                    if let Some((Some(ref msg), _, _, _, _, _)) = outcome_opt {
                        let _ = ctx
                            .transcript_store
                            .append_messages_locked(&sid, &mut t_guard, std::slice::from_ref(msg));
                    }
                    if compact_ok && outcome_opt.is_some() {
                        let _ = ctx
                            .transcript_store
                            .save_turn_state_async(&sid, t_guard.to_persisted_turn_state())
                            .await;
                    }
                    drop(t_guard);
                    let Some((_, acp_cid, prev_user_step, need_steps, persisted, inbox)) =
                        outcome_opt
                    else {
                        if !ctx.meta_store.read().sessions.contains_key(&sid) {
                            ctx.transcript_store.evict_cached(&sid);
                        }
                        continue;
                    };

                    ctx.persist_meta_snapshot(&persisted);
                    ctx.persist_inbox_snapshot(&inbox);

                    if acp_cid.is_some() {
                        let mut step_flushed = false;
                        if let Some(margin) = ctx.sync_session_margin_from_disk(&sid, true) {
                            step_flushed = count_steps_after(&margin, prev_user_step) >= need_steps;
                            ctx.settle_turn_tokens_in_transcript(
                                &sid,
                                &message_id,
                                prev_user_step,
                                need_steps,
                                &margin,
                            )
                            .await;
                        }
                        if step_flushed {
                            ctx.coordinator.with_runtime_mut(|rt_map| {
                                if let Some(rt) = rt_map.get_mut(&sid)
                                    && rt.last_turn_assistant_msg_id.as_deref()
                                        == Some(message_id.as_str())
                                {
                                    rt.unflushed_completed_turns = 0;
                                    rt.watermark_floor = rt.last_seen_turn_user_step;
                                }
                            });
                        }
                        let settle_ctx = ctx.clone();
                        let settle_sid = sid.clone();
                        let settle_msg_id = message_id.clone();
                        let mut shutdown_rx = ctx.shutdown_tx.subscribe();
                        tokio::spawn(async move {
                            for delay_ms in [150u64, 450u64, 1_400u64] {
                                tokio::select! {
                                    _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                                    _ = shutdown_rx.changed() => break,
                                }
                                let still_idle = settle_ctx
                                    .meta_store
                                    .read()
                                    .sessions
                                    .get(&settle_sid)
                                    .is_some_and(|e| {
                                        e.lifecycle.is_active()
                                            && !matches!(
                                                e.phase,
                                                SessionPhase::Working | SessionPhase::WaitingInput
                                            )
                                    });
                                if !still_idle {
                                    break;
                                }
                                if let Some(margin) =
                                    settle_ctx.sync_session_margin_from_disk(&settle_sid, false)
                                {
                                    settle_ctx
                                        .settle_turn_tokens_in_transcript(
                                            &settle_sid,
                                            &settle_msg_id,
                                            prev_user_step,
                                            need_steps,
                                            &margin,
                                        )
                                        .await;
                                }
                            }
                        });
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
                        let rt_matches = ctx.coordinator.with_runtime(|rt_map| {
                            match turn_message_id.as_deref() {
                                Some(mid) if !mid.is_empty() => {
                                    rt_map
                                        .get(&sid)
                                        .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                        == Some(mid)
                                }
                                _ => true,
                            }
                        });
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
                        let accum_ms = ctx.coordinator.with_runtime_mut(|rt_map| {
                            let rt = rt_map.entry(sid.clone()).or_default();
                            pause_turn_timer(rt)
                        });
                        entry.phase = SessionPhase::WaitingInput;
                        entry.accumulated_work_ms = accum_ms;
                        entry.started_work_at_ms = None;
                        entry.rev = entry.rev.saturating_add(1);
                        ctx.coordinator.insert_dialog_waiter(req_id, responder);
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
                        let rt_matches = ctx.coordinator.with_runtime(|rt_map| {
                            match turn_message_id.as_deref() {
                                Some(mid) if !mid.is_empty() => {
                                    rt_map
                                        .get(&sid)
                                        .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                        == Some(mid)
                                }
                                _ => true,
                            }
                        });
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
                        let accum_ms = ctx.coordinator.with_runtime_mut(|rt_map| {
                            let rt = rt_map.entry(sid.clone()).or_default();
                            pause_turn_timer(rt)
                        });
                        entry.phase = SessionPhase::WaitingInput;
                        entry.accumulated_work_ms = accum_ms;
                        entry.started_work_at_ms = None;
                        entry.rev = entry.rev.saturating_add(1);
                        ctx.coordinator.insert_elicitation_waiter(req_id, responder);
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
                            expires_at_ms: Some(now + 3_000),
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
                            expires_at_ms: Some(now + 3_000),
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
                    let prompt_driver_active = ctx.coordinator.with_runtime(|rt_map| {
                        rt_guard_active(rt_map.get(&sid))
                    });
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
                                entry.accumulated_work_ms = 0;
                                entry.live_turn_output_tokens = None;
                                entry.last_completed_turn_seq = next_seq;
                                entry.rev = entry.rev.saturating_add(1);
                            }
                            ctx.coordinator.with_runtime_mut(|rt_map| {
                                if let Some(rt) = rt_map.get_mut(&sid) {
                                    clear_turn_timer(rt);
                                }
                            });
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
                                expires_at_ms: Some(now + 3_000),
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
                            entry.rev = entry.rev.saturating_add(1);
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

fn rt_guard_active(rt: Option<&crate::coordinator::SessionRuntime>) -> bool {
    rt.and_then(|r| r.active_prompt_msg_id.as_ref()).is_some()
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
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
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
                        ctx.transcript_store.evict_cached(&sid);
                    }
                }
                GwEvent::StatusUpdated {
                    session_id,
                    message_id,
                    status,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let mut meta = ctx.meta_store.write();
                    let mut updated = false;
                    if let Some(entry) = meta.sessions.get_mut(&sid)
                        && entry.lifecycle.is_active()
                        && matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput)
                    {
                        entry.gw_status = Some(status);
                        updated = true;
                    }
                    if updated && let Some(summary) = meta.to_summary_lite(&sid) {
                        meta.emit(HubPayload::SessionUpsert { session: summary });
                    }
                }
                GwEvent::BindingUpdated {
                    session_id,
                    message_id,
                    binding,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    if !ctx.meta_store.read().sessions.contains_key(&sid) {
                        continue;
                    }
                    ctx.coordinator.with_chat_bindings_mut(|guard| {
                        guard.insert(session_id, binding);
                    });
                    let _ = ctx.save_gw_bindings();
                }
                GwEvent::AnchorUpdated {
                    session_id,
                    message_id,
                    anchor,
                } => {
                    let sid = SessionId::from(session_id.as_str());
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let persisted = {
                        let mut meta = ctx.meta_store.write();
                        if let Some(entry) = meta.sessions.get_mut(&sid)
                            && (anchor.is_none()
                                || (entry.lifecycle.is_active()
                                    && matches!(
                                        entry.phase,
                                        SessionPhase::Working | SessionPhase::WaitingInput
                                    )))
                        {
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
                    if !ctx
                        .coordinator
                        .with_runtime(|rt_map| rt_guard_active(rt_map.get(&sid)))
                    {
                        continue;
                    }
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
                    if removed {
                        drop(t_guard);
                        ctx.transcript_store.evict_cached(&sid);
                    } else {
                        let _ = ctx
                            .transcript_store
                            .append_messages_locked(&sid, &mut t_guard, &[message]);
                        drop(t_guard);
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
                    let mut t_guard = t_arc.lock().await;
                    if !message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id) {
                        continue;
                    }
                    let is_failure = phase != SessionPhase::Aborted
                        && (phase == SessionPhase::Failed || error.is_some());
                    if is_failure {
                        ctx.coordinator.with_runtime_mut(|rt_map| {
                            if let Some(rt) = rt_map.get_mut(&sid) {
                                pause_turn_timer(rt);
                            }
                        });
                        let last_user_prompt = extract_original_user_prompt(&t_guard.messages);
                        let expected_active_id = if message_id.is_empty() {
                            ctx.coordinator.with_runtime(|rt_map| {
                                rt_map
                                    .get(&sid)
                                    .and_then(|rt| rt.active_prompt_msg_id.clone())
                            })
                        } else {
                            Some(message_id.clone())
                        };
                        drop(t_guard);
                        let Some(expected_active_id) = expected_active_id else {
                            continue;
                        };
                        let ctx_fail = ctx.clone();
                        tokio::spawn(async move {
                            let quota_wait_opt = ctx_fail
                                .probe_quota_wait_for_failure(
                                    &sid,
                                    error.as_deref(),
                                    false,
                                    last_user_prompt,
                                )
                                .await;
                            let Ok(t_arc) = ctx_fail.transcript_store.get_or_load(&sid).await else {
                                return;
                            };
                            let mut t_guard = t_arc.lock().await;
                            finalize_gw_failure_locked(
                                &ctx_fail,
                                FailureTurnInfo {
                                    sid,
                                    session_id,
                                    message_id: if message_id.is_empty() {
                                        expected_active_id
                                    } else {
                                        message_id
                                    },
                                    phase,
                                    error,
                                    is_compact: false,
                                    now,
                                },
                                quota_wait_opt,
                                &mut t_guard,
                            );
                        });
                        continue;
                    }

                    let persisted_opt = {
                        let mut meta = ctx.meta_store.write();
                        let still_active = meta.sessions.get(&sid).is_some_and(|e| {
                            e.lifecycle.is_active()
                                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
                        }) && (message_id.is_empty()
                            || ctx.coordinator.with_runtime(|rt_map| {
                                rt_map
                                    .get(&sid)
                                    .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                                    == Some(message_id.as_str())
                            }));
                        if !still_active {
                            None
                        } else {
                            let final_msg = t_guard.find_message(&message_id).cloned();
                            let msg_count = t_guard.messages.len();
                            let last_preview = t_guard
                                .messages
                                .iter()
                                .rev()
                                .find(|m| !m.text.is_empty())
                                .map(|m| m.text.clone());
                            let (duration_ms, rt_model) =
                                ctx.coordinator.with_runtime_mut(|rt_map| {
                                    if let Some(rt) = rt_map.get_mut(&sid) {
                                        let (dur, mod_name, _, _) = finish_turn_timer(
                                            rt,
                                            meta.sessions
                                                .get(&sid)
                                                .map_or(0, |e| e.accumulated_work_ms),
                                            meta.sessions
                                                .get(&sid)
                                                .and_then(|e| e.started_work_at_ms),
                                            now,
                                            (!message_id.is_empty()).then_some(message_id.as_str()),
                                        );
                                        rt.gw_cancel_tx = None;
                                        rt.active_prompt_msg_id = None;
                                        (dur, mod_name)
                                    } else {
                                        let fallback_dur = meta.sessions.get(&sid).map_or(0, |e| {
                                            e.accumulated_work_ms.saturating_add(
                                                e.started_work_at_ms
                                                    .map_or(0, |st| now.saturating_sub(st)),
                                            )
                                        });
                                        (fallback_dur, None)
                                    }
                                });
                            let turn_model = rt_model.or_else(|| {
                                meta.sessions.get(&sid).map(|e| e.model_name.clone())
                            });
                            let final_msg = t_guard
                                .merge_turn_telemetry(
                                    &message_id,
                                    agy_protocol::session::TurnTelemetry {
                                        duration_ms: Some(duration_ms),
                                        output_tokens: None,
                                        model_name: turn_model,
                                    },
                                )
                                .or(final_msg);
                            let next_seq = meta.seq.saturating_add(1);
                            let promoted = if let Some(entry) = meta.sessions.get_mut(&sid) {
                                entry.phase = phase;
                                entry.started_work_at_ms = None;
                                entry.accumulated_work_ms = 0;
                                entry.live_turn_output_tokens = None;
                                entry.external_run_anchor = None;
                                entry.gw_status = None;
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
                            if let Some(ref msg) = final_msg {
                                meta.emit(HubPayload::MessageAppended {
                                    session_id: session_id.clone(),
                                    message: msg.clone(),
                                });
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
                                let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                                    &mut meta,
                                    &sid,
                                    now,
                                );
                            }
                            meta.mark_dirty(true);
                            meta.idle_notify.notify_waiters();
                            Some((final_msg, meta.to_persisted_meta_file()))
                        }
                    };
                    if let Some((Some(ref msg), _)) = persisted_opt {
                        let _ = ctx
                            .transcript_store
                            .append_messages_locked(&sid, &mut t_guard, std::slice::from_ref(msg));
                    }
                    drop(t_guard);

                    let Some((_, persisted)) = persisted_opt else {
                        if !ctx.meta_store.read().sessions.contains_key(&sid) {
                            ctx.transcript_store.evict_cached(&sid);
                        }
                        continue;
                    };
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
                            expires_at_ms: Some(now + 3_000),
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

struct FailureTurnInfo {
    sid: SessionId,
    session_id: String,
    message_id: String,
    phase: SessionPhase,
    error: Option<String>,
    is_compact: bool,
    now: u64,
}

async fn finalize_acp_failure_locked(
    ctx: &AppContext,
    info: FailureTurnInfo,
    quota_wait_opt: Option<crate::store::meta_store::PersistedQuotaWait>,
    t_guard: &mut crate::store::transcript_store::SessionTranscript,
) {
    let FailureTurnInfo {
        sid,
        session_id,
        message_id,
        phase,
        error,
        is_compact,
        now,
    } = info;
    let outcome_opt = {
        let mut meta = ctx.meta_store.write();
        let still_active = meta.sessions.get(&sid).is_some_and(|e| {
            e.lifecycle.is_active()
                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        }) && ctx.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(&sid)
                .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                == Some(message_id.as_str())
        });
        if !still_active {
            None
        } else if let Some(wait) = quota_wait_opt {
            let resolved_wait = resolve_quota_wait_promoted_switch(ctx, &mut meta, &sid, wait, now);
            let (_, _, notice) = format_quota_wait_notice(resolved_wait.resume_at_ms, now);
            let combined = match &error {
                Some(err_raw) => format!("ACP worker error: {err_raw}\n{notice}"),
                None => notice,
            };
            let (ev, final_msg) = append_assistant_text_to_transcript(
                t_guard,
                &session_id,
                &message_id,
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
            let acp_cid = meta
                .sessions
                .get(&sid)
                .and_then(|e| e.acp_session_id.clone());
            let final_wait = apply_quota_wait_park_in_meta(
                ctx,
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
            Some((
                final_msg,
                acp_cid,
                None,
                1,
                meta.to_persisted_meta_file(),
                meta.toast_engine.inbox(),
                Some(final_wait),
            ))
        } else {
            let mut err_delta_ev = None;
            let mut err_appended_ev = None;
            let mut err_toast_text = None;
            if let Some(ref err_raw) = error {
                let err_text = format!("ACP worker error: {err_raw}");
                let (ev, _) = append_assistant_text_to_transcript(
                    t_guard,
                    &session_id,
                    &message_id,
                    &err_text,
                    now,
                );
                match ev {
                    Some(HubPayload::TurnDelta { .. }) => err_delta_ev = ev,
                    Some(HubPayload::MessageAppended { .. }) => err_appended_ev = ev,
                    _ => {}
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
            let fallback_accum = meta
                .sessions
                .get(&sid)
                .map_or(0, |e| e.accumulated_work_ms);
            let fallback_started = meta
                .sessions
                .get(&sid)
                .and_then(|e| e.started_work_at_ms);
            let live_tok = meta
                .sessions
                .get(&sid)
                .and_then(|e| e.live_turn_output_tokens);
            let (post_stale, queued_list, duration_ms, rt_model, prev_user_step, need_steps) =
                ctx.coordinator.with_runtime_mut(|rt_map| {
                    let rt = rt_map.entry(sid.clone()).or_default();
                    let (dur, mod_name, prev_step, need) = finish_turn_timer(
                        rt,
                        fallback_accum,
                        fallback_started,
                        now,
                        Some(&message_id),
                    );
                    rt.active_prompt_msg_id = None;
                    if let Ok(Some(job)) = rt.compact_gate.on_turn_finished(is_compact, false) {
                        rt.queued_prompts.push_front(job);
                    }
                    let list: Vec<String> = rt
                        .queued_prompts
                        .iter()
                        .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                        .collect();
                    (
                        rt.compact_gate.post_compact_stale,
                        list,
                        dur,
                        mod_name,
                        prev_step,
                        need,
                    )
                });
            let turn_model = rt_model.or_else(|| {
                meta.sessions.get(&sid).map(|e| e.model_name.clone())
            });
            let final_msg = t_guard
                .merge_turn_telemetry(
                    &message_id,
                    agy_protocol::session::TurnTelemetry {
                        duration_ms: Some(duration_ms),
                        output_tokens: live_tok,
                        model_name: turn_model,
                    },
                )
                .or(final_msg);
            let next_seq = meta.seq.saturating_add(1);
            let (promoted, acp_cid) = if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.phase = phase;
                entry.busy_step = None;
                entry.bg_tasks.clear();
                entry.started_work_at_ms = None;
                entry.accumulated_work_ms = 0;
                entry.live_turn_output_tokens = None;
                entry.updated_at_ms = now;
                entry.message_count = msg_count;
                if last_preview.is_some() {
                    entry.last_message_preview = last_preview;
                }
                entry.last_completed_turn_seq = next_seq;
                entry.post_compact_stale = post_stale;
                entry.queued_prompts = queued_list;
                entry.rev = entry.rev.saturating_add(1);
                (entry.queued_switch.take(), entry.acp_session_id.clone())
            } else {
                (None, None)
            };
            cleanup_session_dialogs_and_elicitations(ctx, &mut meta, &session_id, now);
            if let Some(ev) = err_delta_ev {
                meta.emit(ev);
            }
            if let Some(ev) = err_appended_ev {
                meta.emit(ev);
            }
            if let Some(ref msg) = final_msg {
                meta.emit(HubPayload::MessageAppended {
                    session_id: session_id.clone(),
                    message: msg.clone(),
                });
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
                    expires_at_ms: Some(now + 3_000),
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
            let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
            meta.mark_dirty(true);
            meta.idle_notify.notify_waiters();
            Some((
                final_msg,
                acp_cid,
                prev_user_step,
                need_steps,
                meta.to_persisted_meta_file(),
                meta.toast_engine.inbox(),
                None,
            ))
        }
    };
    let Some((final_msg, acp_cid, prev_user_step, need_steps, persisted, inbox, armed_wait)) =
        outcome_opt
    else {
        if !ctx.meta_store.read().sessions.contains_key(&sid) {
            ctx.transcript_store.evict_cached(&sid);
        }
        return;
    };
    if let Some(ref msg) = final_msg {
        let _ = ctx
            .transcript_store
            .append_messages_locked(&sid, t_guard, std::slice::from_ref(msg));
    }
    ctx.persist_meta_snapshot(&persisted);
    ctx.persist_inbox_snapshot(&inbox);
    if let Some(wait) = armed_wait {
        ctx.arm_quota_resume_timer_if_current(sid, wait);
        return;
    }
    if acp_cid.is_some()
        && let Some(margin) = ctx.sync_session_margin_from_disk(&sid, true)
    {
        ctx.settle_turn_tokens_in_transcript(
            &sid,
            &message_id,
            prev_user_step,
            need_steps,
            &margin,
        )
        .await;
    }
}

fn finalize_gw_failure_locked(
    ctx: &AppContext,
    info: FailureTurnInfo,
    quota_wait_opt: Option<crate::store::meta_store::PersistedQuotaWait>,
    t_guard: &mut crate::store::transcript_store::SessionTranscript,
) {
    let FailureTurnInfo {
        sid,
        session_id,
        message_id,
        phase,
        error,
        now,
        ..
    } = info;
    let persisted_opt = {
        let mut meta = ctx.meta_store.write();
        let still_active = meta.sessions.get(&sid).is_some_and(|e| {
            e.lifecycle.is_active()
                && matches!(e.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        }) && ctx.coordinator.with_runtime(|rt_map| {
            rt_map
                .get(&sid)
                .and_then(|rt| rt.active_prompt_msg_id.as_deref())
                == Some(message_id.as_str())
        });
        if !still_active {
            None
        } else if let Some(wait) = quota_wait_opt {
            let eff_msg_id = if message_id.is_empty() {
                format!("gw-err-{now}")
            } else {
                message_id.clone()
            };
            let resolved_wait = resolve_quota_wait_promoted_switch(ctx, &mut meta, &sid, wait, now);
            let (_, _, notice) = format_quota_wait_notice(resolved_wait.resume_at_ms, now);
            let combined = match &error {
                Some(err_raw) => format!("{err_raw}\n{notice}"),
                None => notice,
            };
            let (ev, final_msg) = append_assistant_text_to_transcript(
                t_guard,
                &session_id,
                &eff_msg_id,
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
            if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.gw_status = None;
                entry.external_run_anchor = None;
            }
            let final_wait = apply_quota_wait_park_in_meta(
                ctx,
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
            Some((
                final_msg,
                meta.to_persisted_meta_file(),
                Some(meta.toast_engine.inbox()),
                Some(final_wait),
            ))
        } else {
            let mut err_delta_ev = None;
            let mut err_appended_ev = None;
            let mut err_toast_text = None;
            if let Some(ref err_raw) = error {
                let err_text = format!("Gemini Web error: {err_raw}");
                let (ev, _) = append_assistant_text_to_transcript(
                    t_guard,
                    &session_id,
                    &message_id,
                    &err_text,
                    now,
                );
                match ev {
                    Some(HubPayload::TurnDelta { .. }) => err_delta_ev = ev,
                    Some(HubPayload::MessageAppended { .. }) => err_appended_ev = ev,
                    _ => {}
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
            let (duration_ms, rt_model) = ctx.coordinator.with_runtime_mut(|rt_map| {
                if let Some(rt) = rt_map.get_mut(&sid) {
                    let (dur, mod_name, _, _) = finish_turn_timer(
                        rt,
                        meta.sessions.get(&sid).map_or(0, |e| e.accumulated_work_ms),
                        meta.sessions.get(&sid).and_then(|e| e.started_work_at_ms),
                        now,
                        (!message_id.is_empty()).then_some(message_id.as_str()),
                    );
                    rt.gw_cancel_tx = None;
                    rt.active_prompt_msg_id = None;
                    (dur, mod_name)
                } else {
                    let fallback_dur = meta.sessions.get(&sid).map_or(0, |e| {
                        e.accumulated_work_ms.saturating_add(
                            e.started_work_at_ms
                                .map_or(0, |st| now.saturating_sub(st)),
                        )
                    });
                    (fallback_dur, None)
                }
            });
            let turn_model = rt_model.or_else(|| {
                meta.sessions.get(&sid).map(|e| e.model_name.clone())
            });
            let final_msg = t_guard
                .merge_turn_telemetry(
                    &message_id,
                    agy_protocol::session::TurnTelemetry {
                        duration_ms: Some(duration_ms),
                        output_tokens: None,
                        model_name: turn_model,
                    },
                )
                .or(final_msg);
            let next_seq = meta.seq.saturating_add(1);
            let promoted = if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.phase = phase;
                entry.started_work_at_ms = None;
                entry.accumulated_work_ms = 0;
                entry.live_turn_output_tokens = None;
                entry.external_run_anchor = None;
                entry.gw_status = None;
                entry.updated_at_ms = now;
                entry.message_count = msg_count;
                if last_preview.is_some() {
                    entry.last_message_preview = last_preview;
                }
                entry.last_completed_turn_seq = next_seq;
                entry.rev = entry.rev.saturating_add(1);
                entry.queued_switch.take()
            } else {
                None
            };
            if let Some(ev) = err_delta_ev {
                meta.emit(ev);
            }
            if let Some(ev) = err_appended_ev {
                meta.emit(ev);
            }
            if let Some(ref msg) = final_msg {
                meta.emit(HubPayload::MessageAppended {
                    session_id: session_id.clone(),
                    message: msg.clone(),
                });
            }
            let inbox_opt = err_toast_text.map(|err_body| {
                let tid = meta.alloc_id("tst");
                let tev = meta.toast_engine.upsert(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("gw-send-err:{}", sid.0)),
                    session_id: Some(sid.0.clone()),
                    severity: ToastSeverity::Error,
                    title: "Gemini Web error".into(),
                    body: err_body,
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 3_000),
                    resolved: false,
                });
                meta.emit(HubPayload::Toast { event: tev });
                meta.toast_engine.inbox()
            });
            if let Some(q) = promoted {
                apply_promoted_switch(&mut meta, &sid, q, now);
            }
            if let Some(summary) = meta.to_summary_lite(&sid) {
                meta.emit(HubPayload::SessionUpsert { session: summary });
            }
            let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
            meta.mark_dirty(true);
            meta.idle_notify.notify_waiters();
            Some((final_msg, meta.to_persisted_meta_file(), inbox_opt, None))
        }
    };
    let Some((final_msg, persisted, inbox_opt, armed_wait)) = persisted_opt else {
        return;
    };
    if let Some(ref msg) = final_msg {
        let _ = ctx
            .transcript_store
            .append_messages_locked(&sid, t_guard, std::slice::from_ref(msg));
    }
    ctx.persist_meta_snapshot(&persisted);
    if let Some(inb) = inbox_opt {
        ctx.persist_inbox_snapshot(&inb);
    }
    if let Some(wait) = armed_wait {
        ctx.arm_quota_resume_timer_if_current(sid, wait);
    }
}
