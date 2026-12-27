use std::path::PathBuf;

use agy_core::model_catalog::{
    SwitchDecision, evaluate_model_switch, is_non_reasoning_orchestrator_id,
};
use agy_core::quota::primary_remaining_pct;
use agy_protocol::session::{
    AttachmentPayload, BtwTab, ChatMessage, EffortLevel, LifecycleState, MessageRole,
    PermissionMode, PromptDelivery, ProviderKind, SessionId, SessionPhase, SessionSummaryLite,
    ToastAction, ToastRecord, ToastSeverity,
};
use agy_protocol::triage::TriageMeta;
use agy_protocol::wire::{
    BtwActionRequest, BtwActionResponse, HubPayload, PatchSessionModelRequest, SendPromptRequest,
};
use http::StatusCode;

use crate::coordinator::{
    CoordinatorErr, abort_session_runtime, cleanup_session_dialogs_and_elicitations,
};
use crate::domain::triage::TriageDag;
use crate::providers::acp::{kill_process_group, resolve_agy_agent_command};
use crate::providers::acp_worker::{AcpPromptJob, AcpSessionInit, MAX_QUEUED_PROMPTS};
use crate::providers::gemini_web::GwChatBinding;
use crate::store::meta_store::{PersistedMetaFile, SessionMetaEntry};
use crate::store::transcript_store::is_valid_session_filename;
use crate::{AppContext, format_prompt_display_text, now_ms};

impl AppContext {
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
            let now = now_ms();
            let Some((job, queued_display, user_msg, asst_msg)) =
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
                    rt.active_prompt_msg_id = Some(asst_msg_id);
                    Some((job, queued_display, user_msg, asst_msg))
                })
            else {
                return;
            };
            entry.queued_prompts = queued_display;

            let (is_gw, cwd, acp_sid, model_id, effort, mode, organizer_triage) = {
                let entry = meta.sessions.get_mut(&session_id).unwrap();
                entry.message_count = current_len + 2;
                entry.phase = SessionPhase::Working;
                entry.started_work_at_ms = Some(now);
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

        self.append_transcript_if_exists(&session_id, &new_msgs)
            .await;
        self.persist_meta_snapshot(&persisted);

        if is_gw {
            let binding = self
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
        if !self.meta_store.read().sessions.contains_key(&sid) {
            return Err(CoordinatorErr::not_found());
        }
        let has_acp = match &self.acp_bin_override {
            Some(p) => !p.as_os_str().is_empty(),
            None => resolve_agy_agent_command().is_some(),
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
        let mut t_guard = t_arc.lock().await;
        let current_msg_count = t_guard.messages.len();
        let expected_turns = t_guard
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count();

        enum PromptAction {
            Gw {
                summary: SessionSummaryLite,
                seq_now: u64,
                asst_msg_id: String,
                model_id: String,
                binding: GwChatBinding,
                hist: Vec<ChatMessage>,
                attachments: Vec<AttachmentPayload>,
                new_msgs: Vec<ChatMessage>,
                persisted: PersistedMetaFile,
            },
            Acp {
                summary: SessionSummaryLite,
                seq_now: u64,
                init: AcpSessionInit,
                job: AcpPromptJob,
                steer_cancel: bool,
                new_msgs: Vec<ChatMessage>,
                persisted: PersistedMetaFile,
                inbox: Option<Vec<ToastRecord>>,
            },
            Mock {
                summary: SessionSummaryLite,
                seq_now: u64,
                new_msgs: Vec<ChatMessage>,
                persisted: PersistedMetaFile,
                inbox: Option<Vec<ToastRecord>>,
            },
        }

        let action = {
            let now = now_ms();
            let mut meta = self.meta_store.write();
            let Some(cur_entry) = meta.sessions.get(&sid).cloned() else {
                return Err(CoordinatorErr::not_found());
            };

            if cur_entry.lifecycle.is_archived() {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    "session_archived",
                ));
            }

            // Idempotent retry check (empty client_msg_id skips dedup!).
            if !req.client_msg_id.trim().is_empty()
                && let Some(prev_seq) = meta.check_client_msg_dedup(&sid, &req.client_msg_id)
            {
                let summary = cur_entry.to_summary_lite(&meta.toast_engine);
                return Ok(serde_json::json!({
                    "session": summary,
                    "seq": prev_seq,
                    "deduplicated": true,
                }));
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
                let tid = meta.alloc_id("tst");
                let ev = meta.toast_engine.upsert(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("ext-unsupported:{slug}")),
                    session_id: Some(id.clone()),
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
                let inbox = meta.toast_engine.inbox();
                meta.emit(HubPayload::Toast { event: ev });
                meta.idle_notify.notify_waiters();
                drop(meta);
                self.persist_inbox_snapshot(&inbox);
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
                    expires_at_ms: None,
                    resolved: false,
                });
                let inbox = meta.toast_engine.inbox();
                meta.emit(HubPayload::Toast { event: ev });
                meta.idle_notify.notify_waiters();
                drop(meta);
                self.persist_inbox_snapshot(&inbox);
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
                                is_compact: false,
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
                            expires_at_ms: Some(now + 5_000),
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
                    return Ok(serde_json::json!({
                        "session": summary,
                        "queued": true,
                        "queue_depth": depth,
                        "seq": seq_now,
                    }));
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
            };

            let entry = meta.sessions.get_mut(&sid).unwrap();
            if !entry.touched {
                let title_src = if req.text.trim().is_empty() && !att_label.is_empty() {
                    att_label.as_str()
                } else {
                    req.text.as_str()
                };
                entry.title = title_src.chars().take(48).collect();
            }
            entry.touched = true;
            entry.phase = SessionPhase::Working;
            entry.started_work_at_ms = Some(now);
            entry.updated_at_ms = now;
            entry.last_message_preview = Some(display_text);
            entry.rev = entry.rev.saturating_add(1);
            if entry.triage.alert.take().is_some() {
                entry.triage.rev = entry.triage.rev.saturating_add(1);
                entry.triage.updated_at_ms = now;
            }

            let session_cwd = entry.cwd.clone();
            let turn_model_id = entry.model_id.clone();
            let turn_effort = entry.effective_effort;
            let turn_mode = entry.mode;
            let acp_sid = entry.acp_session_id.clone();
            let organizer_triage = entry.organizer_triage;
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
                };
                entry.message_count = current_msg_count + 2;
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: user_msg.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: asst_msg.clone(),
                });
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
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
                    rt.active_prompt_msg_id = Some(assistant_msg_id.clone());
                });
                let binding = self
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

                let mut hist = t_guard.snapshot_messages();
                hist.push(user_msg.clone());
                hist.push(asst_msg.clone());

                PromptAction::Gw {
                    summary,
                    seq_now,
                    asst_msg_id: assistant_msg_id,
                    model_id: turn_model_id,
                    binding,
                    hist,
                    attachments: req.attachments,
                    new_msgs: vec![user_msg, asst_msg],
                    persisted,
                }
            } else if use_acp_worker {
                let raw_job = AcpPromptJob {
                    message_id: assistant_msg_id.clone(),
                    text: req.text,
                    attachments: req.attachments,
                    is_compact: false,
                };
                let compact_msg_id = format!("cmp-{assistant_msg_id}");
                let (job, intercepted) = self.coordinator.with_runtime_mut(|rt_map| {
                    let rt = rt_map.entry(sid.clone()).or_default();
                    let (job, intercepted) = rt.compact_gate.intercept_prompt(
                        raw_job,
                        &auto_compact_cfg,
                        provider_kind,
                        context_tokens,
                        compact_msg_id,
                    );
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
                };
                entry.message_count = current_msg_count + 2;
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: emitted_user_msg.clone(),
                });
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: asst_msg.clone(),
                });
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                meta.idle_notify.notify_waiters();

                let (peers_sock_path, peer_token, peer_auth_tag) =
                    self.mint_worker_peer_env(&sid, acp_sid.clone(), organizer_triage);
                let init = AcpSessionInit {
                    session_id: id.clone(),
                    cwd: PathBuf::from(&session_cwd),
                    existing_acp_session_id: acp_sid,
                    expected_user_turns: expected_turns,
                    model_id: turn_model_id,
                    effort: turn_effort,
                    mode: turn_mode,
                    peers_sock_path,
                    peer_token,
                    peer_auth_tag,
                };
                PromptAction::Acp {
                    summary,
                    seq_now,
                    init,
                    job,
                    steer_cancel,
                    new_msgs: vec![emitted_user_msg, asst_msg],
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
                    };
                    entry.last_message_preview = Some(text.clone());
                    new_msgs.push(diag_msg.clone());
                    diag_msg_opt = Some(diag_msg);
                    diag_text_opt = Some(text);
                }
                entry.message_count = current_msg_count + new_msgs.len();
                let summary = meta.to_summary_lite(&sid).unwrap();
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
                        expires_at_ms: Some(now + 8_000),
                        resolved: false,
                    });
                    meta.emit(HubPayload::Toast { event: ev });
                    inbox_opt = Some(meta.toast_engine.inbox());
                }
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                meta.idle_notify.notify_waiters();
                PromptAction::Mock {
                    summary,
                    seq_now,
                    new_msgs,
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
                hist,
                attachments,
                new_msgs,
                persisted,
            } => {
                for m in &new_msgs {
                    t_guard.fold_message(m.clone());
                }
                drop(t_guard);
                self.append_transcript_if_exists(&sid, &new_msgs).await;
                self.persist_meta_snapshot(&persisted);
                self.spawn_gw_turn(id, asst_msg_id, model_id, binding, hist, attachments);
                Ok(serde_json::json!({ "session": summary, "seq": seq_now }))
            }
            PromptAction::Acp {
                summary,
                seq_now,
                init,
                job,
                steer_cancel,
                new_msgs,
                persisted,
                inbox,
            } => {
                for m in &new_msgs {
                    t_guard.fold_message(m.clone());
                }
                drop(t_guard);
                self.append_transcript_if_exists(&sid, &new_msgs).await;
                if let Some(inb) = inbox {
                    self.persist_inbox_snapshot(&inb);
                }
                self.persist_meta_snapshot(&persisted);
                self.spawn_acp_turn_with_steer(init, job, steer_cancel);
                Ok(serde_json::json!({ "session": summary, "seq": seq_now }))
            }
            PromptAction::Mock {
                summary,
                seq_now,
                new_msgs,
                persisted,
                inbox,
            } => {
                for m in &new_msgs {
                    t_guard.fold_message(m.clone());
                }
                drop(t_guard);
                self.append_transcript_if_exists(&sid, &new_msgs).await;
                self.persist_meta_snapshot(&persisted);
                if let Some(inb) = inbox {
                    self.persist_inbox_snapshot(&inb);
                }
                self.spawn_mock_turn(id);
                Ok(serde_json::json!({ "session": summary, "seq": seq_now }))
            }
        }
    }

    pub(crate) fn cancel_turn_op(&self, id: String) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();
        let (summary, child_pid, gw_cancel_tx, persisted, inbox) = {
            let mut meta = self.meta_store.write();
            let Some(existing) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            let has_runtime_work = self.coordinator.with_runtime(|rt_map| {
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
                entry.started_work_at_ms = None;
                entry.busy_step = None;
                entry.queued_prompts.clear();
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
            let next_lock = match req.locked {
                Some(true) => Some("user".to_string()),
                Some(false) => None,
                None => cur_summary.model_locked_by.clone(),
            };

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
                let mut eval_summary = cur_summary.clone();
                if req.locked == Some(false) {
                    eval_summary.model_locked_by = None;
                } else {
                    eval_summary.model_locked_by = next_lock.clone();
                }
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
                    &eval_summary,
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
                    SwitchDecision::BlockedLocked { locked_by } => {
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("lock-warn:{id}")),
                            session_id: Some(id.clone()),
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
                        let inbox = meta.toast_engine.inbox();
                        meta.emit(HubPayload::Toast { event: ev });
                        drop(meta);
                        self.persist_inbox_snapshot(&inbox);
                        return Err(CoordinatorErr::Json(
                            StatusCode::CONFLICT,
                            serde_json::json!({ "error": "model_locked", "locked_by": locked_by }),
                        ));
                    }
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
                            expires_at_ms: Some(now + 5_000),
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
                                entry.busy_step = None;
                                entry.queued_prompts.clear();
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
                entry.model_locked_by = next_lock;
                if let Some(mode) = req.mode {
                    entry.mode = mode;
                }
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
            }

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
                                ))
                            }
                        },
                    }
                };
                let (parent_cwd, parent_repo, model_id, model_name, provider, tab_msgs) =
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
                meta.emit(HubPayload::BtwUpdated {
                    session_id: id,
                    tabs: tabs.clone(),
                    active_tab: active_tab.clone(),
                });
                meta.mark_dirty(true);
                let persisted = meta.to_persisted_meta_file();
                Some((
                    BtwActionResponse {
                        tabs,
                        active_tab,
                        promoted_session: Some(child_summary),
                        summary_text: None,
                    },
                    tab_msgs,
                    persisted,
                ))
            })();
            let Some((resp_obj, tab_msgs, persisted)) = promote_res else {
                drop(child_t_guard);
                let _ = self
                    .transcript_store
                    .remove_session_transcript(&child_id)
                    .await;
                return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
            };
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

        let (resp_obj, persisted_opt) = {
            let mut meta = self.meta_store.write();
            if !meta.sessions.contains_key(&sid) {
                return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
            }
            let mut summary_text = None;
            let mut dirty = true;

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
                    });
                    entry.active_btw_tab = Some(tid);
                    entry.rev = entry.rev.saturating_add(1);
                }
                BtwActionRequest::CloseTab { tab_id } => {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    entry.btw_tabs.retain(|t| t.id != tab_id);
                    if entry.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                        entry.active_btw_tab = entry.btw_tabs.last().map(|t| t.id.clone());
                    }
                    entry.rev = entry.rev.saturating_add(1);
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
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    if let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.messages.clear();
                    }
                    entry.rev = entry.rev.saturating_add(1);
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
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    t.working = false;
                    t.queued_prompts.clear();
                    entry.rev = entry.rev.saturating_add(1);
                }
                BtwActionRequest::Prompt {
                    tab_id,
                    text,
                    attachments,
                } => {
                    let msg_id = meta.alloc_id("bmsg");
                    let reply_id = meta.alloc_id("bmsg");
                    let (_, display_text) = format_prompt_display_text(&text, &attachments);
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    let Some(tab) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                        return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                    };
                    tab.messages.push(ChatMessage {
                        id: msg_id,
                        role: MessageRole::User,
                        text: display_text.clone(),
                        thought: None,
                        created_at_ms: now,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                    });
                    tab.messages.push(ChatMessage {
                        id: reply_id,
                        role: MessageRole::Assistant,
                        text: format!("[/btw] {display_text}"),
                        thought: None,
                        created_at_ms: now,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                    });
                    entry.active_btw_tab = Some(tab_id);
                    entry.rev = entry.rev.saturating_add(1);
                    entry.updated_at_ms = now;
                }
                BtwActionRequest::PromoteTab { .. } => unreachable!(),
            }

            let entry = &meta.sessions[&sid];
            let tabs = entry.btw_tabs.clone();
            let active_tab = entry.active_btw_tab.clone();
            meta.emit(HubPayload::BtwUpdated {
                session_id: id,
                tabs: tabs.clone(),
                active_tab: active_tab.clone(),
            });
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
                },
                persisted,
            )
        };
        if let Some(p) = persisted_opt {
            self.persist_meta_snapshot(&p);
        }
        Ok(resp_obj)
    }
}
