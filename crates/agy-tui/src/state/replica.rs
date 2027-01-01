use std::collections::{BTreeMap, HashMap, HashSet};

use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::session::{
    ChatMessage, DialogRequest, EffortLevel, ElicitationRequest, MarginSummary,
    MessageRole, ModelEntry, QuotaSnapshot, SessionDetailEnvelope, SessionId, SessionPhase,
    SessionSummaryLite, ToastEvent, ToastRecord, ToastSeverity, WebChatImportEntry,
};
use agy_protocol::triage::derive_triage_bucket_with_outcome;
use agy_protocol::wire::{BootstrapResponse, HubEnvelope, HubPayload};

const MARGIN_CACHE_MAX: usize = 64;
const DEFAULT_TOAST_TTL_MS: u64 = 3_000;

fn ensure_toast_default_expiry(rec: &mut ToastRecord, now_ms: u64) {
    if rec.resolved {
        return;
    }
    if let Some(exp) = rec.expires_at_ms {
        // Re-anchor remote/skewed host timestamps (>1.5s drift) to client clock so
        // remote toasts neither vanish immediately nor linger past their intended TTL.
        if rec.updated_at_ms > 0
            && exp > rec.updated_at_ms
            && now_ms.abs_diff(rec.updated_at_ms) > 1_500
        {
            let ttl = exp.saturating_sub(rec.updated_at_ms);
            rec.updated_at_ms = now_ms;
            rec.expires_at_ms = Some(now_ms.saturating_add(ttl));
        }
        return;
    }
    if rec.actions.is_empty() && rec.severity != ToastSeverity::ActionRequired {
        rec.expires_at_ms = Some(now_ms.saturating_add(DEFAULT_TOAST_TTL_MS));
    }
}

fn apply_margin_preview_to_summary(s: &mut SessionSummaryLite, margin: &MarginSummary) {
    let mut preview = margin.to_preview();
    if matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
        preview.outcome_label = None;
        preview.outcome_kind = None;
        if preview.steps_total == 0 && s.margin_preview.steps_total > 0 {
            preview.steps_done = s.margin_preview.steps_done;
            preview.steps_total = s.margin_preview.steps_total;
        }
    }
    s.margin_preview = preview;
    let has_bg = s.bg_tasks.iter().any(|t| t.running);
    s.bucket = derive_triage_bucket_with_outcome(
        &s.lifecycle,
        s.phase,
        s.has_pending_prompt,
        s.unread_done,
        has_bg,
        s.triage.alert.as_ref(),
        s.margin_preview.outcome_kind.as_deref(),
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplicaEffect {
    None,
    ResyncBootstrap,
    SessionRemoved(SessionId),
    ToastUpdated,
    DialogChanged,
    ElicitationChanged,
    FocusSession {
        session_id: SessionId,
        origin_client_id: String,
        focus_seq: u64,
        focus_composer: bool,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ReplicaStore {
    pub hub_epoch: u64,
    pub last_seq: u64,
    pub sessions: BTreeMap<SessionId, SessionSummaryLite>,
    pub margin_cache: HashMap<SessionId, (u64, MarginSummary)>,
    pub active_detail: Option<SessionDetailEnvelope>,
    pub hydrating_session: Option<(SessionId, Vec<HubEnvelope>)>,
    pub live_thinking_msg_id: Option<String>,
    pub models: Vec<ModelEntry>,
    pub pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub active_toasts: Vec<ToastRecord>,
    pub toast_inbox: Vec<ToastRecord>,
    pub pending_dialogs: Vec<DialogRequest>,
    pub pending_elicitations: Vec<ElicitationRequest>,
    pub web_chats: Vec<WebChatImportEntry>,
    pub available_commands: Vec<String>,
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
    pub runtime_config: PublicRuntimeConfig,
}

impl ReplicaStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_bootstrap(&mut self, boot: BootstrapResponse) {
        let epoch_changed = self.hub_epoch != boot.hub_epoch;
        self.hub_epoch = boot.hub_epoch;
        self.last_seq = boot.snapshot_seq;
        self.sessions.clear();
        for s in boot.sessions {
            self.sessions.insert(s.id.clone(), s);
        }
        if epoch_changed {
            self.margin_cache.clear();
        } else {
            self.margin_cache.retain(|id, (cached_rev, _)| {
                self.sessions
                    .get(id)
                    .is_some_and(|s| s.rev == *cached_rev)
            });
        }
        self.hydrating_session = None;
        let mut clear_detail = false;
        if let Some(ref mut det) = self.active_detail {
            if det.hub_epoch != boot.hub_epoch {
                clear_detail = true;
            } else if let Some(fresh) = self.sessions.get(&det.summary.id) {
                if fresh.phase != SessionPhase::Working {
                    self.live_thinking_msg_id = None;
                }
                sync_detail_history_from_summary(det, fresh);
                det.summary = fresh.clone();
            } else {
                clear_detail = true;
            }
        }
        if clear_detail {
            self.active_detail = None;
            self.live_thinking_msg_id = None;
        }
        self.models = boot.models;
        self.pinned_model_ids = boot.pinned_model_ids;
        self.quota = boot.quota;
        self.active_toasts = boot.active_toasts;
        self.toast_inbox = boot.toast_inbox;
        self.pending_dialogs = boot.pending_dialogs;
        self.pending_elicitations = boot.pending_elicitations;
        self.web_chats = boot.web_chats;
        self.available_commands = boot.available_commands;
        self.saved_model_efforts = boot.saved_model_efforts;
        self.runtime_config = boot.runtime_config;
    }

    pub fn begin_hydration(&mut self, session_id: SessionId) {
        self.hydrating_session = Some((session_id, Vec::new()));
    }

    pub fn cancel_hydration_if(&mut self, session_id: &SessionId) {
        if self
            .hydrating_session
            .as_ref()
            .is_some_and(|(id, _)| id == session_id)
        {
            self.hydrating_session = None;
        }
    }

    pub fn cancel_hydration(&mut self) {
        self.hydrating_session = None;
    }

    pub fn is_hydrating(&self, session_id: &SessionId) -> bool {
        self.hydrating_session
            .as_ref()
            .is_some_and(|(id, _)| id == session_id)
    }

    pub fn finish_hydration(&mut self, envelope: SessionDetailEnvelope, now_ms: u64) -> bool {
        if self.hub_epoch != 0 && envelope.hub_epoch != self.hub_epoch {
            return false;
        }
        let target_id = envelope.summary.id.clone();
        let Some((hydrating_id, buffered)) = self.hydrating_session.take() else {
            return false;
        };
        if hydrating_id != target_id {
            // User switched away while fetch was in flight; restore hydration state
            // for the newer session and drop the stale detail payload.
            self.hydrating_session = Some((hydrating_id, buffered));
            return false;
        }

        let snapshot_seq = envelope.snapshot_seq;
        let envelope_epoch = envelope.hub_epoch;

        let mut envelope = envelope;
        if envelope.full_margin != MarginSummary::default() {
            apply_margin_preview_to_summary(&mut envelope.summary, &envelope.full_margin);
        }
        self.sessions
            .insert(target_id.clone(), envelope.summary.clone());
        if self.hub_epoch == 0 || self.hub_epoch == envelope_epoch {
            self.hub_epoch = envelope_epoch;
            self.last_seq = self.last_seq.max(snapshot_seq);
        }
        if envelope.summary.phase != SessionPhase::Working {
            self.live_thinking_msg_id = None;
        }
        self.active_detail = Some(envelope);

        let mut newer: Vec<HubEnvelope> = buffered
            .into_iter()
            .filter(|env| env.hub_epoch == envelope_epoch && env.seq > snapshot_seq)
            .collect();
        newer.sort_by_key(|env| env.seq);
        for env in newer {
            self.apply_detail_payload(env.hub_epoch, env.seq, env.payload, now_ms);
        }
        if let Some(ref det) = self.active_detail {
            self.sessions
                .insert(det.summary.id.clone(), det.summary.clone());
        }
        true
    }

    pub fn apply_envelope(&mut self, env: HubEnvelope, now_ms: u64) -> ReplicaEffect {
        let is_snapshot_required = matches!(env.payload, HubPayload::SnapshotRequired { .. });
        if self.hub_epoch != 0 && env.hub_epoch != self.hub_epoch {
            return ReplicaEffect::ResyncBootstrap;
        }
        if self.hub_epoch != 0
            && env.hub_epoch == self.hub_epoch
            && env.seq <= self.last_seq
            && !is_snapshot_required
        {
            return ReplicaEffect::None;
        }
        self.hub_epoch = env.hub_epoch;
        if !is_snapshot_required && env.seq > self.last_seq {
            self.last_seq = env.seq;
        }

        if let Some(target_sid) = payload_session_id(&env.payload)
            && self
                .hydrating_session
                .as_ref()
                .is_some_and(|(h, _)| h.as_str() == target_sid)
        {
            match &env.payload {
                HubPayload::SessionUpsert { session } => {
                    self.sessions.insert(session.id.clone(), session.clone());
                    if let Some((_, ref mut buf)) = self.hydrating_session {
                        buf.push(env);
                    }
                    return ReplicaEffect::None;
                }
                HubPayload::MarginUpdated { session_id, margin } => {
                    let sid = session_id.clone();
                    let m = margin.clone();
                    self.insert_margin_cache(sid.clone(), m.clone());
                    if let Some(s) = self.sessions.get_mut(&sid) {
                        apply_margin_preview_to_summary(s, &m);
                    }
                    if let Some((_, ref mut buf)) = self.hydrating_session {
                        buf.push(env);
                    }
                    return ReplicaEffect::None;
                }
                HubPayload::MessageAppended { .. }
                | HubPayload::TranscriptReplaced { .. }
                | HubPayload::TurnDelta { .. }
                | HubPayload::BtwUpdated { .. }
                | HubPayload::BtwDelta { .. } => {
                    if let Some((_, ref mut buf)) = self.hydrating_session {
                        buf.push(env);
                    }
                    return ReplicaEffect::None;
                }
                HubPayload::SessionRemoved { .. } => {
                    self.hydrating_session = None;
                }
                _ => {}
            }
        }

        match env.payload {
            HubPayload::SnapshotRequired { .. } => ReplicaEffect::ResyncBootstrap,
            HubPayload::SessionUpsert { session } => {
                let sid = session.id.clone();
                self.sessions.insert(sid.clone(), session.clone());
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == sid
                    && !is_stale_for_detail(det, env.hub_epoch, env.seq)
                {
                    if session.phase != SessionPhase::Working {
                        self.live_thinking_msg_id = None;
                    }
                    sync_detail_history_from_summary(det, &session);
                    det.summary = session;
                }
                ReplicaEffect::None
            }
            HubPayload::SessionRemoved { session_id } => {
                let sid = SessionId::from(session_id.as_str());
                self.sessions.remove(&sid);
                self.margin_cache.remove(&sid);
                if self
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.summary.id == sid)
                {
                    self.active_detail = None;
                    self.live_thinking_msg_id = None;
                }
                ReplicaEffect::SessionRemoved(sid)
            }
            HubPayload::MarginUpdated { session_id, margin } => {
                self.insert_margin_cache(session_id.clone(), margin.clone());
                if let Some(s) = self.sessions.get_mut(&session_id) {
                    apply_margin_preview_to_summary(s, &margin);
                }
                let detail_matches = self
                    .active_detail
                    .as_ref()
                    .is_some_and(|det| det.summary.id == session_id);
                if detail_matches {
                    self.apply_detail_payload(
                        env.hub_epoch,
                        env.seq,
                        HubPayload::MarginUpdated { session_id, margin },
                        now_ms,
                    );
                }
                ReplicaEffect::None
            }
            HubPayload::MessageAppended { .. }
            | HubPayload::TranscriptReplaced { .. }
            | HubPayload::TurnDelta { .. }
            | HubPayload::BtwUpdated { .. }
            | HubPayload::BtwDelta { .. } => {
                self.apply_detail_payload(env.hub_epoch, env.seq, env.payload, now_ms);
                ReplicaEffect::None
            }
            HubPayload::Toast { event } => {
                match event {
                    ToastEvent::Upsert { mut record } => {
                        ensure_toast_default_expiry(&mut record, now_ms);
                        let expired = record.expires_at_ms.is_some_and(|exp| now_ms >= exp);
                        if record.resolved || expired {
                            self.active_toasts.retain(|t| t.id != record.id);
                        } else if let Some(pos) = self.active_toasts.iter().position(|t| {
                            t.id == record.id
                                || (record.dedupe_key.is_some()
                                    && t.dedupe_key == record.dedupe_key)
                        }) {
                            self.active_toasts[pos] = record.clone();
                        } else {
                            self.active_toasts.push(record.clone());
                        }
                        if let Some(ipos) =
                            self.toast_inbox.iter().position(|t| t.id == record.id)
                        {
                            self.toast_inbox[ipos] = record;
                        } else {
                            self.toast_inbox.insert(0, record);
                            self.toast_inbox.truncate(200);
                        }
                    }
                    ToastEvent::Resolve { toast_id, .. } => {
                        self.active_toasts.retain(|t| t.id != toast_id);
                        if let Some(rec) = self.toast_inbox.iter_mut().find(|t| t.id == toast_id) {
                            rec.resolved = true;
                        }
                    }
                    ToastEvent::Snapshot { mut active, inbox } => {
                        for rec in &mut active {
                            ensure_toast_default_expiry(rec, now_ms);
                        }
                        active.retain(|t| !t.resolved && t.expires_at_ms.is_none_or(|exp| now_ms < exp));
                        self.active_toasts = active;
                        self.toast_inbox = inbox;
                    }
                }
                ReplicaEffect::ToastUpdated
            }
            HubPayload::DialogRequested { dialog } => {
                if !self
                    .pending_dialogs
                    .iter()
                    .any(|d| d.request_id == dialog.request_id)
                {
                    self.pending_dialogs.push(dialog);
                }
                ReplicaEffect::DialogChanged
            }
            HubPayload::DialogResolved { request_id, .. } => {
                self.pending_dialogs.retain(|d| d.request_id != request_id);
                ReplicaEffect::DialogChanged
            }
            HubPayload::ElicitationRequested { elicitation } => {
                if !self
                    .pending_elicitations
                    .iter()
                    .any(|e| e.request_id == elicitation.request_id)
                {
                    self.pending_elicitations.push(elicitation);
                }
                ReplicaEffect::ElicitationChanged
            }
            HubPayload::ElicitationResolved { request_id, .. } => {
                self.pending_elicitations
                    .retain(|e| e.request_id != request_id);
                ReplicaEffect::ElicitationChanged
            }
            HubPayload::QuotaUpdated { quota } => {
                self.quota = quota;
                ReplicaEffect::None
            }
            HubPayload::CatalogUpdated {
                models,
                pinned_model_ids,
            } => {
                self.models = models;
                self.pinned_model_ids = pinned_model_ids;
                ReplicaEffect::None
            }
            HubPayload::ConfigUpdated { config } => {
                self.runtime_config = config;
                ReplicaEffect::None
            }
            HubPayload::CommandsUpdated { commands } => {
                self.available_commands = commands;
                ReplicaEffect::None
            }
            HubPayload::WebChatsUpdated { web_chats } => {
                self.web_chats = web_chats;
                ReplicaEffect::None
            }
            HubPayload::FocusSession {
                session_id,
                origin_client_id,
                focus_seq,
                focus_composer,
            } => ReplicaEffect::FocusSession {
                session_id,
                origin_client_id,
                focus_seq,
                focus_composer,
            },
        }
    }

    fn apply_detail_payload(
        &mut self,
        hub_epoch: u64,
        seq: u64,
        payload: HubPayload,
        now_ms: u64,
    ) {
        let Some(ref mut det) = self.active_detail else {
            return;
        };
        if is_stale_for_detail(det, hub_epoch, seq) {
            return;
        }
        match payload {
            HubPayload::SessionUpsert { session } if det.summary.id == session.id => {
                if session.phase != SessionPhase::Working {
                    self.live_thinking_msg_id = None;
                }
                sync_detail_history_from_summary(det, &session);
                self.sessions.insert(session.id.clone(), session.clone());
                det.summary = session;
            }
            HubPayload::MessageAppended {
                session_id,
                message,
            } if det.summary.id.as_str() == session_id => {
                if let Some(existing) = det.messages.iter_mut().find(|m| m.id == message.id) {
                    if message.text.len() >= existing.text.len() {
                        existing.text = message.text;
                    }
                    match (existing.thought.as_mut(), message.thought) {
                        (Some(cur), Some(inc)) => {
                            if inc.len() >= cur.len() {
                                *cur = inc;
                            }
                        }
                        (None, Some(inc)) => existing.thought = Some(inc),
                        _ => {}
                    }
                    existing.tool_calls = message.tool_calls;
                    existing.is_recovered = message.is_recovered;
                    match (existing.telemetry.as_mut(), message.telemetry) {
                        (Some(cur), Some(inc)) => cur.merge_from(inc),
                        (None, Some(inc)) => existing.telemetry = Some(inc),
                        _ => {}
                    }
                } else {
                    det.messages.push(message);
                }
            }
            HubPayload::TranscriptReplaced {
                session_id,
                messages,
                reverted_prompts,
                compacted_through_msg_id,
            } if det.summary.id.as_str() == session_id => {
                det.total_messages = messages.len();
                det.has_older = false;
                det.messages = messages;
                det.reverted_prompts = reverted_prompts;
                det.compacted_through_msg_id = compacted_through_msg_id;
                self.live_thinking_msg_id = None;
            }
            HubPayload::TurnDelta {
                session_id,
                message_id,
                text_delta,
                thought_delta,
            } if det.summary.id.as_str() == session_id => {
                if thought_delta.as_deref().is_some_and(|t| !t.is_empty())
                    && text_delta.is_empty()
                {
                    self.live_thinking_msg_id = Some(message_id.clone());
                } else if !text_delta.is_empty()
                    && self.live_thinking_msg_id.as_deref() == Some(message_id.as_str())
                {
                    self.live_thinking_msg_id = None;
                }
                if let Some(msg) = det.messages.iter_mut().find(|m| m.id == message_id) {
                    msg.text.push_str(&text_delta);
                    if let Some(td) = thought_delta {
                        msg.thought.get_or_insert_with(String::new).push_str(&td);
                    }
                } else {
                    det.messages.push(ChatMessage {
                        id: message_id,
                        role: MessageRole::Assistant,
                        text: text_delta,
                        thought: thought_delta,
                        created_at_ms: now_ms,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                        telemetry: None,
                    });
                }
            }
            HubPayload::BtwUpdated {
                session_id,
                tabs,
                active_tab,
            } if det.summary.id.as_str() == session_id => {
                det.btw_tabs = tabs;
                det.active_btw_tab = active_tab;
            }
            HubPayload::BtwDelta {
                session_id,
                tab_id,
                message_id,
                text_delta,
                thought_delta,
                tool_call,
                done,
            } if det.summary.id.as_str() == session_id => {
                if let Some(tab) = det.btw_tabs.iter_mut().find(|t| t.id == tab_id) {
                    let has_update = !text_delta.is_empty()
                        || thought_delta.as_deref().is_some_and(|s| !s.is_empty())
                        || tool_call.is_some();
                    if let Some(msg) = tab.messages.iter_mut().find(|m| m.id == message_id) {
                        msg.text.push_str(&text_delta);
                        if let Some(td) = thought_delta {
                            msg.thought.get_or_insert_with(String::new).push_str(&td);
                        }
                        if let Some(tc) = tool_call {
                            if let Some(pos) = msg.tool_calls.iter().position(|t| t.id == tc.id) {
                                msg.tool_calls[pos].merge_update(tc);
                            } else {
                                msg.tool_calls.push(tc.with_fallbacks());
                            }
                        }
                    } else if has_update {
                        tab.messages.push(ChatMessage {
                            id: message_id,
                            role: MessageRole::Assistant,
                            text: text_delta,
                            thought: thought_delta,
                            created_at_ms: now_ms,
                            tool_calls: tool_call.map(|tc| tc.with_fallbacks()).into_iter().collect(),
                            is_recovered: false,
                            telemetry: None,
                        });
                    }
                    if done {
                        tab.working = false;
                    }
                }
            }
            HubPayload::MarginUpdated { session_id, margin } if det.summary.id == session_id => {
                apply_margin_preview_to_summary(&mut det.summary, &margin);
                det.full_margin = margin.clone();
                if let Some(s) = self.sessions.get_mut(&session_id) {
                    apply_margin_preview_to_summary(s, &margin);
                }
            }
            _ => {}
        }
    }

    pub fn prepend_older_page(&mut self, page: SessionDetailEnvelope) -> usize {
        if self.hub_epoch != 0 && page.hub_epoch != self.hub_epoch {
            return 0;
        }
        let Some(ref mut det) = self.active_detail else {
            return 0;
        };
        if det.hub_epoch != page.hub_epoch || det.summary.id != page.summary.id {
            return 0;
        }
        let mut seen: HashSet<String> = det.messages.iter().map(|m| m.id.clone()).collect();
        let mut prepended = Vec::new();
        for msg in page.messages {
            if seen.insert(msg.id.clone()) {
                prepended.push(msg);
            }
        }
        let added = prepended.len();
        if added > 0 {
            let existing = std::mem::take(&mut det.messages);
            prepended.extend(existing);
            det.messages = prepended;
        }
        det.has_older = page.has_older;
        det.total_messages = det.total_messages.max(page.total_messages);
        added
    }

    pub fn update_summary(&mut self, summary: SessionSummaryLite) {
        let sid = summary.id.clone();
        if let Some(existing) = self.sessions.get(&sid)
            && summary.rev < existing.rev
        {
            return;
        }
        self.sessions.insert(sid.clone(), summary.clone());
        if let Some(ref mut det) = self.active_detail
            && det.summary.id == sid
        {
            det.summary = summary;
        }
    }

    pub fn insert_margin_cache(&mut self, session_id: SessionId, margin: MarginSummary) {
        let rev = self.sessions.get(&session_id).map(|s| s.rev).unwrap_or(0);
        if !self.margin_cache.contains_key(&session_id) && self.margin_cache.len() >= MARGIN_CACHE_MAX
            && let Some(evict_id) = self
                .margin_cache
                .iter()
                .min_by_key(|(id, (r, _))| (*r, (*id).clone()))
                .map(|(id, _)| id.clone())
        {
            self.margin_cache.remove(&evict_id);
        }
        self.margin_cache.insert(session_id, (rev, margin));
    }

    pub fn update_margin(&mut self, session_id: &SessionId, margin: MarginSummary) {
        self.insert_margin_cache(session_id.clone(), margin.clone());
        if let Some(s) = self.sessions.get_mut(session_id) {
            apply_margin_preview_to_summary(s, &margin);
        }
        if let Some(ref mut det) = self.active_detail
            && &det.summary.id == session_id
        {
            apply_margin_preview_to_summary(&mut det.summary, &margin);
            det.full_margin = margin;
        }
    }

    pub fn stamp_default_toast_expiries(&mut self, now_ms: u64) {
        for rec in &mut self.active_toasts {
            ensure_toast_default_expiry(rec, now_ms);
        }
        self.prune_expired_toasts(now_ms);
    }

    pub fn prune_expired_toasts(&mut self, now_ms: u64) {
        self.active_toasts
            .retain(|t| !t.resolved && t.expires_at_ms.is_none_or(|exp| now_ms < exp));
    }

    pub fn active_sessions_sorted(&self) -> Vec<&SessionSummaryLite> {
        let mut out: Vec<&SessionSummaryLite> = self
            .sessions
            .values()
            .filter(|s| s.lifecycle.is_active())
            .collect();
        out.sort_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), &s.id));
        out
    }

    pub fn all_sessions_sorted(&self) -> Vec<SessionSummaryLite> {
        let mut out: Vec<SessionSummaryLite> = self.sessions.values().cloned().collect();
        out.sort_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), s.id.clone()));
        out
    }

    pub fn session_summary(&self, id: &SessionId) -> Option<&SessionSummaryLite> {
        self.sessions.get(id).or_else(|| {
            self.active_detail
                .as_ref()
                .map(|d| &d.summary)
                .filter(|s| &s.id == id)
        })
    }
}

fn sync_detail_history_from_summary(
    det: &mut SessionDetailEnvelope,
    summary: &SessionSummaryLite,
) {
    if summary.reverted_turn_count == 0 {
        det.reverted_prompts.clear();
    }
    if summary.compacted_through_msg_id.is_some() {
        det.compacted_through_msg_id = summary.compacted_through_msg_id.clone();
    }
}

fn is_stale_for_detail(det: &SessionDetailEnvelope, hub_epoch: u64, seq: u64) -> bool {
    det.hub_epoch != hub_epoch || seq <= det.snapshot_seq
}

fn payload_session_id(payload: &HubPayload) -> Option<&str> {
    match payload {
        HubPayload::SessionUpsert { session } => Some(session.id.as_str()),
        HubPayload::SessionRemoved { session_id }
        | HubPayload::MessageAppended { session_id, .. }
        | HubPayload::TranscriptReplaced { session_id, .. }
        | HubPayload::TurnDelta { session_id, .. }
        | HubPayload::BtwUpdated { session_id, .. }
        | HubPayload::BtwDelta { session_id, .. } => Some(session_id.as_str()),
        HubPayload::MarginUpdated { session_id, .. } => Some(session_id.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::LifecycleState;

    fn sample_summary(id: &str, slot: u16, phase: SessionPhase) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: false,
            },
            title: format!("Session {id}"),
            cwd: "/tmp/proj".into(),
            repo_group: "proj".into(),
            phase,
            message_count: 1,
            touched: true,
            ..Default::default()
        }
    }

    #[test]
    fn detail_hydration_buffers_newer_sse_and_drops_older_seq() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Working);
        store.hub_epoch = 4;
        store.last_seq = 10;
        store.sessions.insert(s1.id.clone(), s1.clone());

        store.begin_hydration(SessionId::from("s1"));
        assert!(store.is_hydrating(&SessionId::from("s1")));

        // SSE seq=11 (older than snapshot_seq=12) and seq=13 (newer than snapshot_seq=12)
        // arrive while GET /v1/sessions/s1 is in flight.
        let eff_old = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 4,
                seq: 11,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "msg-1".into(),
                    text_delta: "STALE_DELTA ".into(),
                    thought_delta: None,
                },
            },
            1_000,
        );
        assert_eq!(eff_old, ReplicaEffect::None);
        assert!(store.active_detail.is_none());

        let eff_new = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 4,
                seq: 13,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "msg-1".into(),
                    text_delta: " NEW_TAIL".into(),
                    thought_delta: None,
                },
            },
            1_010,
        );
        assert_eq!(eff_new, ReplicaEffect::None);
        assert!(store.active_detail.is_none());

        let applied = store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 4,
                snapshot_seq: 12,
                summary: s1,
                messages: vec![ChatMessage {
                    id: "msg-1".into(),
                    role: MessageRole::Assistant,
                    text: "SNAPSHOT_BASE".into(),
                    thought: None,
                    created_at_ms: 900,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                }],
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            1_020,
        );
        assert!(applied);
        assert!(!store.is_hydrating(&SessionId::from("s1")));
        let detail = store.active_detail.as_ref().unwrap();
        assert_eq!(detail.messages.len(), 1);
        assert_eq!(detail.messages[0].text, "SNAPSHOT_BASE NEW_TAIL");
        assert!(!detail.messages[0].text.contains("STALE_DELTA"));
        assert_eq!(store.last_seq, 13);
    }

    #[test]
    fn hydration_discards_stale_response_if_user_switched_session() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Idle);
        let s2 = sample_summary("s2", 2, SessionPhase::Idle);
        store.begin_hydration(SessionId::from("s1"));
        store.begin_hydration(SessionId::from("s2"));

        let applied_s1 = store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 5,
                summary: s1,
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            100,
        );
        assert!(!applied_s1);
        assert!(store.is_hydrating(&SessionId::from("s2")));
        assert!(store.active_detail.is_none());

        let applied_s2 = store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 6,
                summary: s2,
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            110,
        );
        assert!(applied_s2);
        assert_eq!(
            store.active_detail.as_ref().unwrap().summary.id,
            SessionId::from("s2")
        );
    }

    #[test]
    fn finish_hydration_rejects_stale_epoch_and_post_remove_race() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Idle);
        store.hub_epoch = 5;
        store.last_seq = 20;
        store.sessions.insert(s1.id.clone(), s1.clone());

        // 1. Stale hub_epoch must be rejected without clearing active hydrating_session.
        store.begin_hydration(s1.id.clone());
        let stale_epoch_res = store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 4,
                snapshot_seq: 25,
                summary: s1.clone(),
                messages: vec![ChatMessage {
                    id: "m-stale".into(),
                    role: MessageRole::Assistant,
                    text: "stale epoch".into(),
                    thought: None,
                    created_at_ms: 100,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                }],
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            100,
        );
        assert!(!stale_epoch_res);
        assert!(store.is_hydrating(&s1.id));
        assert!(store.active_detail.is_none());

        // 2. Post-SessionRemoved resurrection: SessionRemoved clears hydrating_session, so
        // an in-flight SessionDetailEnvelope arriving afterwards must NOT resurrect s1.
        let eff = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 5,
                seq: 21,
                payload: HubPayload::SessionRemoved {
                    session_id: "s1".into(),
                },
            },
            110,
        );
        assert_eq!(eff, ReplicaEffect::SessionRemoved(s1.id.clone()));
        assert!(!store.is_hydrating(&s1.id));
        assert!(!store.sessions.contains_key(&s1.id));

        let post_remove_res = store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 5,
                snapshot_seq: 19,
                summary: s1.clone(),
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            120,
        );
        assert!(!post_remove_res);
        assert!(!store.sessions.contains_key(&s1.id));
        assert!(store.active_detail.is_none());

        // 3. Calling finish_hydration when hydration was never started also returns false.
        let mut fresh = ReplicaStore::new();
        assert!(!fresh.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 1,
                summary: s1,
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            130,
        ));
        assert!(fresh.active_detail.is_none());
    }

    #[test]
    fn non_viewed_margin_updated_refreshes_sidebar_preview() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Working);
        let s2 = sample_summary("s2", 2, SessionPhase::Idle);
        store.hub_epoch = 2;
        store.last_seq = 5;
        store.sessions.insert(s1.id.clone(), s1.clone());
        store.sessions.insert(s2.id.clone(), s2.clone());
        store.active_detail = Some(SessionDetailEnvelope {
            hub_epoch: 2,
            snapshot_seq: 5,
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        });

        let margin = MarginSummary {
            wants: Some("Audit auth".into()),
            ..Default::default()
        };
        let eff = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 2,
                seq: 6,
                payload: HubPayload::MarginUpdated {
                    session_id: s2.id.clone(),
                    margin,
                },
            },
            500,
        );
        assert_eq!(eff, ReplicaEffect::None);
        assert_eq!(
            store.sessions[&s2.id].margin_preview.goal.as_deref(),
            Some("Audit auth")
        );
        assert_eq!(
            store.active_detail.as_ref().unwrap().summary.margin_preview.goal,
            None
        );
    }

    #[test]
    fn finish_hydration_syncs_post_buffer_summary_and_stale_detail_rejects_epoch_mismatch() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Working);
        let mut s1_post = s1.clone();
        s1_post.phase = SessionPhase::Idle;
        s1_post.title = "Updated Title".into();

        store.hub_epoch = 3;
        store.last_seq = 10;
        store.sessions.insert(s1.id.clone(), s1.clone());
        store.begin_hydration(s1.id.clone());

        let _ = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 3,
                seq: 13,
                payload: HubPayload::SessionUpsert {
                    session: s1_post.clone(),
                },
            },
            1_010,
        );
        assert!(store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 3,
                snapshot_seq: 12,
                summary: s1,
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            1_020,
        ));
        assert_eq!(
            store.active_detail.as_ref().unwrap().summary.title,
            "Updated Title"
        );
        assert_eq!(store.sessions[&SessionId::from("s1")].title, "Updated Title");
        assert_eq!(
            store.sessions[&SessionId::from("s1")].phase,
            SessionPhase::Idle
        );

        let det = store.active_detail.as_ref().unwrap();
        assert!(is_stale_for_detail(det, 99, 999));
        assert!(is_stale_for_detail(det, 3, 12));
        assert!(!is_stale_for_detail(det, 3, 13));
    }

    #[test]
    fn prepend_older_page_deduplicates_preserves_order_and_updates_counts() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Idle);
        let mk = |id: &str, text: &str| ChatMessage {
            id: id.into(),
            role: MessageRole::User,
            text: text.into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        };
        store.hub_epoch = 7;
        store.active_detail = Some(SessionDetailEnvelope {
            hub_epoch: 7,
            snapshot_seq: 10,
            summary: s1.clone(),
            messages: vec![mk("m4", "four"), mk("m5", "five")],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: true,
            total_messages: 5,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        });

        let added = store.prepend_older_page(SessionDetailEnvelope {
            hub_epoch: 7,
            snapshot_seq: 9,
            summary: s1.clone(),
            messages: vec![mk("m2", "two"), mk("m3", "three"), mk("m4", "dup-four")],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: true,
            total_messages: 6,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        });
        assert_eq!(added, 2);
        let det = store.active_detail.as_ref().unwrap();
        let ids: Vec<&str> = det.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["m2", "m3", "m4", "m5"]);
        assert_eq!(det.messages[2].text, "four");
        assert!(det.has_older);
        assert_eq!(det.total_messages, 6);

        let wrong_epoch = store.prepend_older_page(SessionDetailEnvelope {
            hub_epoch: 8,
            snapshot_seq: 11,
            summary: s1,
            messages: vec![mk("m1", "wrong-epoch")],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 99,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        });
        assert_eq!(wrong_epoch, 0);
        assert_eq!(store.active_detail.as_ref().unwrap().messages.len(), 4);
    }

    #[test]
    fn btw_delta_streams_replays_after_hydration_upserts_tool_call_and_finishes() {
        let mut store = ReplicaStore::new();
        let s1 = sample_summary("s1", 1, SessionPhase::Idle);
        store.hub_epoch = 2;
        store.last_seq = 10;
        store.sessions.insert(s1.id.clone(), s1.clone());
        store.begin_hydration(s1.id.clone());

        let tool_running = agy_protocol::session::ToolCallView {
            id: "btw-step-1".into(),
            kind: "read".into(),
            verb_done: "Analyzed".into(),
            verb_active: "Analyzing".into(),
            badge_glyph: "R".into(),
            badge_role: "read".into(),
            target: "lib.rs".into(),
            line_range: Some("L1-10".into()),
            added: 0,
            removed: 0,
            status: "running".into(),
            error_preview: None,
            raw_output: None,
            expanded: false,
        };
        let mut tool_done = tool_running.clone();
        tool_done.status = "done".into();

        // Buffer a tool step and text delta while hydrating.
        let _ = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 2,
                seq: 12,
                payload: HubPayload::BtwDelta {
                    session_id: "s1".into(),
                    tab_id: "btw-1".into(),
                    message_id: "bmsg-2".into(),
                    text_delta: String::new(),
                    thought_delta: Some("thinking".into()),
                    tool_call: Some(tool_running),
                    done: false,
                },
            },
            200,
        );
        let _ = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 2,
                seq: 13,
                payload: HubPayload::BtwDelta {
                    session_id: "s1".into(),
                    tab_id: "btw-1".into(),
                    message_id: "bmsg-2".into(),
                    text_delta: "hello ".into(),
                    thought_delta: None,
                    tool_call: Some(tool_done),
                    done: false,
                },
            },
            210,
        );

        assert!(store.finish_hydration(
            SessionDetailEnvelope {
                hub_epoch: 2,
                snapshot_seq: 11,
                summary: s1,
                messages: Vec::new(),
                btw_tabs: vec![agy_protocol::session::BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name: "Gemini".into(),
                    messages: vec![ChatMessage {
                        id: "bmsg-2".into(),
                        role: MessageRole::Assistant,
                        text: String::new(),
                        thought: None,
                        created_at_ms: 190,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                        telemetry: None,
                    }],
                    working: true,
                    queued_prompts: Vec::new(),
                    conversation_id: None,
                }],
                active_btw_tab: Some("btw-1".into()),
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            220,
        ));

        let _ = store.apply_envelope(
            HubEnvelope {
                hub_epoch: 2,
                seq: 14,
                payload: HubPayload::BtwDelta {
                    session_id: "s1".into(),
                    tab_id: "btw-1".into(),
                    message_id: "bmsg-2".into(),
                    text_delta: "world".into(),
                    thought_delta: None,
                    tool_call: None,
                    done: true,
                },
            },
            230,
        );

        let tab = &store.active_detail.as_ref().unwrap().btw_tabs[0];
        assert!(!tab.working);
        assert_eq!(tab.messages[0].text, "hello world");
        assert_eq!(tab.messages[0].thought.as_deref(), Some("thinking"));
        assert_eq!(tab.messages[0].tool_calls.len(), 1);
        assert_eq!(tab.messages[0].tool_calls[0].status, "done");
    }
}
