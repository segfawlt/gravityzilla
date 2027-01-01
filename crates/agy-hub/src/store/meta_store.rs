use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use agy_core::model_catalog::group_models_by_provider;
use agy_core::server_config::{ModelEffortConfig, PiAgyConfig};
use agy_protocol::session::{
    BgTaskInfo, BtwTab, EffortLevel, GeminiWebStatus, GitSummary, LifecycleState, MarginPreview,
    ModelEntry, PermissionMode, ProviderKind, ProviderSourceKind, QueuedModelSwitch, QuotaSnapshot,
    SessionId, SessionPhase, SessionSummaryLite, WebChatImportEntry,
};
use agy_protocol::triage::{TriageMeta, derive_triage_bucket_with_outcome};
use agy_protocol::wire::{ExternalRunAnchor, HubEnvelope, HubPayload};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};

use crate::domain::toast_engine::ToastEngine;

pub const MAX_REPLAY_EVENTS: usize = 4096;
pub const CLIENT_MSG_DEDUP_CAPACITY: usize = 64;
pub const MAX_SLOT_NUMBER: u16 = 99;
pub const SESSIONS_META_VERSION: u32 = 2;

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
            provider_source: ProviderSourceKind::Extension,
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
            provider_source: ProviderSourceKind::Extension,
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
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        },
    ]
}

pub fn default_gemini_web_models() -> Vec<ModelEntry> {
    let mk = |id: &str, name: &str| ModelEntry {
        id: id.into(),
        name: name.into(),
        family: "gemini-web".into(),
        supported_efforts: Vec::new(),
        quota_group_key: Some("gemini".into()),
        leaving_soon: false,
        provider: ProviderKind::GeminiWebTasks,
        provider_slug: Some("gemini-web".into()),
        provider_source: ProviderSourceKind::Extension,
        default_effort: None,
    };
    vec![
        mk("carbon:tasks", "Gemini 4 Carbon (Tasks)"),
        mk("neon:tasks", "Gemini 4 Neon (Tasks)"),
        mk("helium:tasks", "Gemini Helium (Tasks)"),
    ]
}

pub fn default_fallback_model() -> ModelEntry {
    default_antigravity_models()
        .into_iter()
        .next()
        .unwrap_or_else(|| ModelEntry {
            id: "gemini-helium".into(),
            name: "Gemini Helium".into(),
            family: "Gemini".into(),
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: ProviderSourceKind::Extension,
            ..Default::default()
        })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogSlices {
    pub antigravity: Vec<ModelEntry>,
    pub gemini_web: Vec<ModelEntry>,
    pub custom_models_json: Vec<ModelEntry>,
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
    pub has_live_acp: bool,
}

impl CatalogSlices {
    pub fn merge_sorted(&self, cfg: &ModelEffortConfig) -> Vec<ModelEntry> {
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
            default_gemini_web_models()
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedQuotaWait {
    pub resume_at_ms: u64,
    pub quota_group_key: String,
    #[serde(default)]
    pub parked_tree_oid: Option<String>,
    #[serde(default)]
    pub retry_count: u8,
    #[serde(default)]
    pub was_compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSessionMeta {
    #[serde(flatten)]
    pub summary: SessionSummaryLite,
    #[serde(default)]
    pub btw_tabs: Vec<BtwTab>,
    #[serde(default)]
    pub active_btw_tab: Option<String>,
    #[serde(default)]
    pub external_run_anchor: Option<ExternalRunAnchor>,
    #[serde(default)]
    pub active_worker_pid: Option<(u32, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_wait: Option<PersistedQuotaWait>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedMetaFile {
    pub version: u32,
    pub next_id: u64,
    pub sessions: Vec<PersistedSessionMeta>,
}

impl Default for PersistedMetaFile {
    fn default() -> Self {
        Self {
            version: SESSIONS_META_VERSION,
            next_id: 1,
            sessions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMetaEntry {
    pub id: SessionId,
    pub rev: u64,
    pub title: String,
    pub repo_group: String,
    pub cwd: String,
    pub parent_id: Option<SessionId>,
    pub lifecycle: LifecycleState,
    pub phase: SessionPhase,
    pub triage: TriageMeta,
    pub organizer_triage: bool,
    pub started_work_at_ms: Option<u64>,
    pub accumulated_work_ms: u64,
    pub live_turn_output_tokens: Option<u64>,
    pub updated_at_ms: u64,
    pub message_count: usize,
    pub touched: bool,
    pub last_completed_turn_seq: u64,
    pub last_read_seq: u64,
    pub model_id: String,
    pub model_name: String,
    pub desired_effort: EffortLevel,
    pub effective_effort: EffortLevel,
    pub mode: PermissionMode,
    pub model_locked_by: Option<String>,
    pub queued_switch: Option<QueuedModelSwitch>,
    pub context_tokens: u64,
    pub max_context_tokens: u64,
    pub git: GitSummary,
    pub margin_preview: MarginPreview,
    pub last_message_preview: Option<String>,
    pub provider: ProviderKind,
    pub provider_slug: Option<String>,
    pub acp_session_id: Option<String>,
    pub bg_tasks: Vec<BgTaskInfo>,
    pub queued_prompts: Vec<String>,
    pub post_compact_stale: bool,
    pub gw_status: Option<GeminiWebStatus>,
    pub busy_step: Option<String>,
    pub reverted_turn_count: usize,
    pub compacted_through_msg_id: Option<String>,
    pub btw_tabs: Vec<BtwTab>,
    pub active_btw_tab: Option<String>,
    pub external_run_anchor: Option<ExternalRunAnchor>,
    pub active_worker_pid: Option<(u32, u64)>,
    pub quota_wait: Option<PersistedQuotaWait>,
    pub poteto_mode: bool,
}

impl Default for SessionMetaEntry {
    fn default() -> Self {
        Self {
            id: SessionId::default(),
            rev: 1,
            title: String::new(),
            repo_group: String::new(),
            cwd: String::new(),
            parent_id: None,
            lifecycle: LifecycleState::default(),
            phase: SessionPhase::Idle,
            triage: TriageMeta::default(),
            organizer_triage: false,
            started_work_at_ms: None,
            accumulated_work_ms: 0,
            live_turn_output_tokens: None,
            updated_at_ms: 0,
            message_count: 0,
            touched: false,
            last_completed_turn_seq: 0,
            last_read_seq: 0,
            model_id: String::new(),
            model_name: String::new(),
            desired_effort: EffortLevel::Medium,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 0,
            max_context_tokens: 350_000,
            git: GitSummary::default(),
            margin_preview: MarginPreview::default(),
            last_message_preview: None,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: None,
            acp_session_id: None,
            bg_tasks: Vec::new(),
            queued_prompts: Vec::new(),
            post_compact_stale: false,
            gw_status: None,
            busy_step: None,
            reverted_turn_count: 0,
            compacted_through_msg_id: None,
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            external_run_anchor: None,
            active_worker_pid: None,
            quota_wait: None,
            poteto_mode: false,
        }
    }
}

impl SessionMetaEntry {
    fn project_summary(&self, has_pending_prompt: bool) -> SessionSummaryLite {
        let unread_done = self.last_completed_turn_seq > self.last_read_seq;
        let has_bg_tasks = self.bg_tasks.iter().any(|t| t.running);
        let bucket = derive_triage_bucket_with_outcome(
            &self.lifecycle,
            self.phase,
            has_pending_prompt,
            unread_done,
            has_bg_tasks,
            self.triage.alert.as_ref(),
            self.margin_preview.outcome_kind.as_deref(),
        );
        SessionSummaryLite {
            id: self.id.clone(),
            rev: self.rev,
            title: self.title.clone(),
            repo_group: self.repo_group.clone(),
            cwd: self.cwd.clone(),
            parent_id: self.parent_id.clone(),
            lifecycle: self.lifecycle.clone(),
            phase: self.phase,
            triage: self.triage.clone(),
            bucket,
            organizer_triage: self.organizer_triage,
            started_work_at_ms: self.started_work_at_ms,
            accumulated_work_ms: self.accumulated_work_ms,
            live_turn_output_tokens: self.live_turn_output_tokens,
            updated_at_ms: self.updated_at_ms,
            message_count: self.message_count,
            touched: self.touched,
            last_completed_turn_seq: self.last_completed_turn_seq,
            last_read_seq: self.last_read_seq,
            unread_done,
            has_pending_prompt,
            model_id: self.model_id.clone(),
            model_name: self.model_name.clone(),
            desired_effort: self.desired_effort,
            effective_effort: self.effective_effort,
            mode: self.mode,
            model_locked_by: self.model_locked_by.clone(),
            queued_switch: self.queued_switch.clone(),
            context_tokens: self.context_tokens,
            max_context_tokens: self.max_context_tokens,
            git: self.git.clone(),
            margin_preview: self.margin_preview.clone(),
            last_message_preview: self.last_message_preview.clone(),
            provider: self.provider,
            provider_slug: self.provider_slug.clone(),
            acp_session_id: self.acp_session_id.clone(),
            bg_tasks: self.bg_tasks.clone(),
            queued_prompts: self.queued_prompts.clone(),
            post_compact_stale: self.post_compact_stale,
            gw_status: self.gw_status.clone(),
            busy_step: self.busy_step.clone(),
            reverted_turn_count: self.reverted_turn_count,
            compacted_through_msg_id: self.compacted_through_msg_id.clone(),
            quota_resume_at_ms: self.quota_wait.as_ref().map(|w| w.resume_at_ms),
            poteto_mode: self.poteto_mode,
        }
    }

    pub fn to_summary_lite(&self, toast_engine: &ToastEngine) -> SessionSummaryLite {
        let has_pending_prompt = toast_engine.has_pending_prompt(self.id.as_str());
        self.project_summary(has_pending_prompt)
    }

    pub fn to_persisted(&self) -> PersistedSessionMeta {
        PersistedSessionMeta {
            summary: self.project_summary(false),
            btw_tabs: self.btw_tabs.clone(),
            active_btw_tab: self.active_btw_tab.clone(),
            external_run_anchor: self.external_run_anchor.clone(),
            active_worker_pid: self.active_worker_pid,
            quota_wait: self.quota_wait.clone(),
        }
    }

    pub fn from_persisted(p: PersistedSessionMeta) -> Self {
        let s = p.summary;
        let mut triage = s.triage;
        if triage.rev == 0 {
            triage.rev = 1;
        }
        let quota_wait = if s.lifecycle.is_active() {
            p.quota_wait
        } else {
            None
        };
        let phase = if quota_wait.is_some() {
            SessionPhase::Idle
        } else {
            s.phase
        };
        Self {
            id: s.id,
            rev: s.rev.max(1),
            title: s.title,
            repo_group: s.repo_group,
            cwd: s.cwd,
            parent_id: s.parent_id,
            lifecycle: s.lifecycle,
            phase,
            triage,
            organizer_triage: s.organizer_triage,
            started_work_at_ms: s.started_work_at_ms,
            accumulated_work_ms: s.accumulated_work_ms,
            live_turn_output_tokens: s.live_turn_output_tokens,
            updated_at_ms: s.updated_at_ms,
            message_count: s.message_count,
            touched: s.touched,
            last_completed_turn_seq: s.last_completed_turn_seq,
            last_read_seq: s.last_read_seq,
            model_id: s.model_id,
            model_name: s.model_name,
            desired_effort: s.desired_effort,
            effective_effort: s.effective_effort,
            mode: s.mode,
            model_locked_by: s.model_locked_by,
            queued_switch: None,
            context_tokens: s.context_tokens,
            max_context_tokens: s.max_context_tokens,
            git: s.git,
            margin_preview: s.margin_preview,
            last_message_preview: s.last_message_preview,
            provider: s.provider,
            provider_slug: s.provider_slug,
            acp_session_id: s.acp_session_id,
            bg_tasks: s.bg_tasks,
            queued_prompts: Vec::new(),
            post_compact_stale: s.post_compact_stale,
            gw_status: s.gw_status,
            busy_step: None,
            reverted_turn_count: s.reverted_turn_count,
            compacted_through_msg_id: s.compacted_through_msg_id,
            btw_tabs: p.btw_tabs,
            active_btw_tab: p.active_btw_tab,
            external_run_anchor: p.external_run_anchor,
            active_worker_pid: p.active_worker_pid,
            quota_wait,
            poteto_mode: s.poteto_mode,
        }
    }

    pub fn effective_provider_slug(&self) -> &str {
        self.provider_slug
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.provider.slug())
    }
}

pub struct MetaState {
    pub hub_epoch: u64,
    pub seq: u64,
    pub next_id: u64,
    pub next_focus_seq: u64,
    pub replay: VecDeque<HubEnvelope>,
    pub sessions: BTreeMap<SessionId, SessionMetaEntry>,
    pub acp_to_session: HashMap<String, SessionId>,
    pub client_msg_dedup: HashMap<SessionId, VecDeque<(String, u64)>>,
    pub tx: broadcast::Sender<HubEnvelope>,
    pub persist_gen: u64,
    pub flush_pending: bool,
    pub immediate_persist: bool,
    pub models: Vec<ModelEntry>,
    pub pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub runtime_config: PiAgyConfig,
    pub web_chats: Vec<WebChatImportEntry>,
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
    pub available_commands: Vec<String>,
    pub toast_engine: ToastEngine,
    pub catalog_slices: CatalogSlices,
    pub idle_notify: Arc<Notify>,
}

impl MetaState {
    pub fn new(hub_epoch: u64, runtime_config: PiAgyConfig, now_ms: u64) -> Self {
        let (tx, _rx) = broadcast::channel(MAX_REPLAY_EVENTS);
        let catalog_slices = CatalogSlices {
            antigravity: Vec::new(),
            gemini_web: default_gemini_web_models(),
            custom_models_json: Vec::new(),
            saved_model_efforts: BTreeMap::new(),
            has_live_acp: false,
        };
        let models = catalog_slices.merge_sorted(&runtime_config.model_effort);
        Self {
            hub_epoch,
            seq: 0,
            next_id: 1,
            next_focus_seq: 0,
            replay: VecDeque::with_capacity(MAX_REPLAY_EVENTS),
            sessions: BTreeMap::new(),
            acp_to_session: HashMap::new(),
            client_msg_dedup: HashMap::new(),
            tx,
            persist_gen: 0,
            flush_pending: false,
            immediate_persist: false,
            models,
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot {
                groups: Vec::new(),
                fetched_at_ms: now_ms,
            },
            runtime_config,
            web_chats: Vec::new(),
            saved_model_efforts: BTreeMap::new(),
            available_commands: Vec::new(),
            toast_engine: ToastEngine::new(),
            catalog_slices,
            idle_notify: Arc::new(Notify::new()),
        }
    }

    pub fn from_persisted_file(
        hub_epoch: u64,
        file: PersistedMetaFile,
        runtime_config: PiAgyConfig,
        now_ms: u64,
    ) -> Self {
        let mut st = Self::new(hub_epoch, runtime_config, now_ms);
        let mut max_id = file.next_id.saturating_sub(1);
        for persisted in file.sessions {
            if let Some(n) = persisted
                .summary
                .id
                .as_str()
                .strip_prefix("sess-")
                .and_then(|s| s.parse::<u64>().ok())
            {
                max_id = max_id.max(n);
            }
            let mut entry = SessionMetaEntry::from_persisted(persisted);
            if !entry.cwd.is_empty()
                && entry.git.worktree_name.is_none()
                && entry.git.primary_repo_path.is_none()
            {
                let updated_git = agy_protocol::git::git_summary_for_cwd(
                    std::path::Path::new(&entry.cwd),
                    Some(&entry.git),
                );
                if updated_git != entry.git {
                    entry.git = updated_git;
                    st.mark_dirty(true);
                }
            }
            if entry.last_completed_turn_seq > entry.last_read_seq {
                entry.last_read_seq = 0;
                entry.last_completed_turn_seq = 1;
                st.seq = st.seq.max(1);
            } else {
                entry.last_read_seq = 0;
                entry.last_completed_turn_seq = 0;
            }
            st.insert_session(entry);
        }
        st.next_id = max_id.saturating_add(1).max(1);
        st
    }

    pub fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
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

    pub fn oldest_retained_seq(&self) -> Option<u64> {
        self.replay.front().map(|e| e.seq)
    }

    pub fn resolve_session_id(&self, id_or_acp: &str) -> Option<SessionId> {
        if self.sessions.contains_key(id_or_acp) {
            return Some(SessionId::from(id_or_acp));
        }
        self.acp_to_session.get(id_or_acp).cloned()
    }

    pub fn insert_session(&mut self, entry: SessionMetaEntry) {
        let sid = entry.id.clone();
        if let Some(old) = self.sessions.insert(sid.clone(), entry)
            && let Some(old_acp) = old.acp_session_id
            && self.acp_to_session.get(&old_acp) == Some(&sid)
        {
            self.acp_to_session.remove(&old_acp);
        }
        if let Some(ref acp) = self.sessions[&sid].acp_session_id
            && !acp.is_empty()
        {
            self.acp_to_session.insert(acp.clone(), sid);
        }
        self.persist_gen = self.persist_gen.saturating_add(1);
    }

    pub fn remove_session(&mut self, id: &SessionId) -> Option<SessionMetaEntry> {
        let removed = self.sessions.remove(id)?;
        if let Some(ref acp) = removed.acp_session_id
            && self.acp_to_session.get(acp) == Some(id)
        {
            self.acp_to_session.remove(acp);
        }
        self.client_msg_dedup.remove(id);
        self.persist_gen = self.persist_gen.saturating_add(1);
        self.flush_pending = true;
        self.immediate_persist = true;
        Some(removed)
    }

    pub fn bind_acp_session_id(
        &mut self,
        id: &SessionId,
        acp_session_id: Option<String>,
    ) -> bool {
        let Some(entry) = self.sessions.get_mut(id) else {
            return false;
        };
        let normalized = acp_session_id.filter(|s| !s.trim().is_empty());
        if entry.acp_session_id == normalized {
            return false;
        }
        if let Some(old_acp) = entry.acp_session_id.take()
            && self.acp_to_session.get(&old_acp) == Some(id)
        {
            self.acp_to_session.remove(&old_acp);
        }
        if let Some(ref acp) = normalized {
            self.acp_to_session.insert(acp.clone(), id.clone());
        }
        entry.acp_session_id = normalized;
        entry.rev = entry.rev.saturating_add(1);
        self.persist_gen = self.persist_gen.saturating_add(1);
        self.flush_pending = true;
        true
    }

    pub fn alloc_first_free_slot(&self) -> Option<u16> {
        let mut used = [false; (MAX_SLOT_NUMBER as usize) + 1];
        for entry in self.sessions.values() {
            if let LifecycleState::Active {
                slot_number: Some(slot),
                ..
            } = entry.lifecycle
                && (1..=MAX_SLOT_NUMBER).contains(&slot)
            {
                used[slot as usize] = true;
            }
        }
        (1..=MAX_SLOT_NUMBER).find(|&slot| !used[slot as usize])
    }

    pub fn archive_session(&mut self, id: &SessionId, now_ms: u64) -> Option<SessionSummaryLite> {
        let entry = self.sessions.get_mut(id)?;
        let parked_before_archive = match entry.lifecycle {
            LifecycleState::Active { parked, .. } => parked,
            LifecycleState::Archived { .. } => return Some(entry.to_summary_lite(&self.toast_engine)),
        };
        entry.lifecycle = LifecycleState::Archived {
            archived_at_ms: now_ms,
            parked_before_archive,
        };
        entry.touched = true;
        entry.rev = entry.rev.saturating_add(1);
        entry.updated_at_ms = now_ms;
        self.persist_gen = self.persist_gen.saturating_add(1);
        self.flush_pending = true;
        self.immediate_persist = true;
        let summary = entry.to_summary_lite(&self.toast_engine);
        self.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        Some(summary)
    }

    pub fn unarchive_session(
        &mut self,
        id: &SessionId,
        now_ms: u64,
    ) -> Option<SessionSummaryLite> {
        let mut parked_before = match self.sessions.get(id)?.lifecycle {
            LifecycleState::Archived {
                parked_before_archive,
                ..
            } => parked_before_archive,
            LifecycleState::Active { .. } => {
                return self
                    .sessions
                    .get(id)
                    .map(|e| e.to_summary_lite(&self.toast_engine));
            }
        };
        let active_valid_targets: std::collections::BTreeSet<SessionId> = self
            .sessions
            .get(id)?
            .triage
            .waiting_on
            .iter()
            .filter(|tid| {
                self.sessions.get(*tid).is_some_and(|t| {
                    t.lifecycle.is_active()
                        && !matches!(t.phase, SessionPhase::Failed | SessionPhase::Aborted)
                })
            })
            .cloned()
            .collect();
        let slot_number = self.alloc_first_free_slot();
        let entry = self.sessions.get_mut(id)?;
        let had_waiting = !entry.triage.waiting_on.is_empty();
        if entry.triage.waiting_on != active_valid_targets {
            let last_removed = entry
                .triage
                .waiting_on
                .difference(&active_valid_targets)
                .next()
                .cloned();
            entry.triage.waiting_on = active_valid_targets;
            entry.triage.rev = entry.triage.rev.saturating_add(1);
            entry.triage.updated_at_ms = now_ms;
            if had_waiting && entry.triage.waiting_on.is_empty() && parked_before {
                parked_before = false;
                if let Some(blocker_id) = last_removed {
                    entry.triage.alert = Some(agy_protocol::triage::TriageAlert::UnblockedBy {
                        session_id: blocker_id,
                    });
                }
            }
        }
        entry.lifecycle = LifecycleState::Active {
            slot_number,
            parked: parked_before,
        };
        entry.rev = entry.rev.saturating_add(1);
        entry.updated_at_ms = now_ms;
        self.persist_gen = self.persist_gen.saturating_add(1);
        self.flush_pending = true;
        self.immediate_persist = true;
        let summary = entry.to_summary_lite(&self.toast_engine);
        self.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        Some(summary)
    }

    pub fn check_client_msg_dedup(
        &mut self,
        session_id: &SessionId,
        client_msg_id: &str,
    ) -> Option<u64> {
        if client_msg_id.trim().is_empty() {
            return None;
        }
        let ring = self.client_msg_dedup.get_mut(session_id)?;
        let pos = ring.iter().position(|(cid, _)| cid == client_msg_id)?;
        let entry = ring.remove(pos)?;
        let seq = entry.1;
        ring.push_back(entry);
        Some(seq)
    }

    pub fn record_client_msg_dedup(
        &mut self,
        session_id: SessionId,
        client_msg_id: String,
        seq: u64,
    ) {
        if client_msg_id.trim().is_empty() {
            return;
        }
        let ring = self
            .client_msg_dedup
            .entry(session_id)
            .or_insert_with(|| VecDeque::with_capacity(CLIENT_MSG_DEDUP_CAPACITY));
        if let Some(pos) = ring.iter().position(|(cid, _)| cid == &client_msg_id) {
            ring.remove(pos);
        }
        while ring.len() >= CLIENT_MSG_DEDUP_CAPACITY {
            ring.pop_front();
        }
        ring.push_back((client_msg_id, seq));
    }

    pub fn mark_session_read(
        &mut self,
        id: &SessionId,
        up_to_seq: u64,
        now_ms: u64,
    ) -> Option<SessionSummaryLite> {
        let effective = up_to_seq.min(self.seq);
        let entry = self.sessions.get_mut(id)?;
        let mut changed = false;
        if effective > entry.last_read_seq {
            entry.last_read_seq = effective;
            changed = true;
        }
        if entry.triage.alert.take().is_some() {
            entry.triage.rev = entry.triage.rev.saturating_add(1);
            entry.triage.updated_at_ms = now_ms;
            changed = true;
        }
        if changed {
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now_ms;
            self.persist_gen = self.persist_gen.saturating_add(1);
            self.flush_pending = true;
        }
        let summary = entry.to_summary_lite(&self.toast_engine);
        if changed {
            self.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
        }
        Some(summary)
    }

    pub fn to_summary_lite(&self, id: &SessionId) -> Option<SessionSummaryLite> {
        self.sessions
            .get(id)
            .map(|e| e.to_summary_lite(&self.toast_engine))
    }

    pub fn all_summaries_lite(&self) -> Vec<SessionSummaryLite> {
        self.sessions
            .values()
            .map(|e| e.to_summary_lite(&self.toast_engine))
            .collect()
    }

    pub fn to_persisted_meta_file(&self) -> PersistedMetaFile {
        PersistedMetaFile {
            version: SESSIONS_META_VERSION,
            next_id: self.next_id,
            sessions: self.sessions.values().map(SessionMetaEntry::to_persisted).collect(),
        }
    }

    pub fn mark_dirty(&mut self, immediate: bool) {
        self.persist_gen = self.persist_gen.saturating_add(1);
        self.flush_pending = true;
        if immediate {
            self.immediate_persist = true;
        }
    }

    pub fn clear_flush_flags(&mut self) {
        self.flush_pending = false;
        self.immediate_persist = false;
    }

    pub fn clear_flush_flags_if_gen(&mut self, written_gen: u64) {
        if self.persist_gen <= written_gen {
            self.flush_pending = false;
            self.immediate_persist = false;
        }
    }

    pub fn active_turns_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|s| matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput))
            .count()
    }

    pub fn find_model(&self, model_id: &str) -> Option<ModelEntry> {
        self.models
            .iter()
            .find(|m| m.canonical_key() == model_id)
            .or_else(|| self.models.iter().find(|m| m.id == model_id))
            .cloned()
    }

    pub fn resolve_model(&self, model_id: &str) -> ModelEntry {
        self.find_model(model_id)
            .or_else(|| self.models.first().cloned())
            .unwrap_or_else(default_fallback_model)
    }
}

pub struct MetaStore {
    inner: RwLock<MetaState>,
}

impl MetaStore {
    pub fn new(state: MetaState) -> Self {
        Self {
            inner: RwLock::new(state),
        }
    }

    pub fn read(&self) -> RwLockReadGuard<'_, MetaState> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, MetaState> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn with_read<R>(&self, f: impl FnOnce(&MetaState) -> R) -> R {
        let guard = self.read();
        f(&guard)
    }

    pub fn with_write<R>(&self, f: impl FnOnce(&mut MetaState) -> R) -> R {
        let mut guard = self.write();
        f(&mut guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::DialogRequest;
    use agy_protocol::triage::{TriageAlert, TriageBucket};

    fn make_entry(id: &str, slot: Option<u16>) -> SessionMetaEntry {
        SessionMetaEntry {
            id: SessionId::from(id),
            rev: 1,
            title: format!("Title {id}"),
            repo_group: "repo".into(),
            cwd: "/tmp/repo".into(),
            lifecycle: LifecycleState::Active {
                slot_number: slot,
                parked: false,
            },
            phase: SessionPhase::Idle,
            model_id: "gemini-helium".into(),
            model_name: "Gemini Helium".into(),
            ..Default::default()
        }
    }

    #[test]
    fn acp_bimap_and_resolve_session_id() {
        let mut st = MetaState::new(1, PiAgyConfig::default(), 1_000);
        let s1 = SessionId::from("sess-1");
        let s2 = SessionId::from("sess-2");
        st.insert_session(make_entry("sess-1", Some(1)));
        st.insert_session(make_entry("sess-2", Some(2)));

        assert!(st.bind_acp_session_id(&s1, Some("uuid-aaa".into())));
        assert_eq!(st.resolve_session_id("sess-1"), Some(s1.clone()));
        assert_eq!(st.resolve_session_id("uuid-aaa"), Some(s1.clone()));
        assert_eq!(st.resolve_session_id("missing"), None);

        // Rebinding removes old ACP mapping.
        assert!(st.bind_acp_session_id(&s1, Some("uuid-bbb".into())));
        assert_eq!(st.resolve_session_id("uuid-aaa"), None);
        assert_eq!(st.resolve_session_id("uuid-bbb"), Some(s1.clone()));

        // Removing session cleans ACP mapping.
        st.remove_session(&s1);
        assert_eq!(st.resolve_session_id("sess-1"), None);
        assert_eq!(st.resolve_session_id("uuid-bbb"), None);
        assert_eq!(st.resolve_session_id("sess-2"), Some(s2));
    }

    #[test]
    fn slot_allocator_is_first_free_1_to_99_and_immutable_while_active() {
        let mut st = MetaState::new(1, PiAgyConfig::default(), 1_000);
        for i in 1..=99u16 {
            let slot = st.alloc_first_free_slot();
            assert_eq!(slot, Some(i));
            st.insert_session(make_entry(&format!("sess-{i}"), slot));
        }
        // 100th active session receives None.
        assert_eq!(st.alloc_first_free_slot(), None);
        st.insert_session(make_entry("sess-100", None));

        // Archiving slot 3 frees slot 3; unarchiving slot 3 re-allocates first-free (3).
        let archived = st.archive_session(&SessionId::from("sess-3"), 2_000).unwrap();
        assert!(archived.lifecycle.is_archived());
        assert_eq!(archived.lifecycle.slot_number(), None);
        assert_eq!(archived.bucket, None);
        assert_eq!(st.alloc_first_free_slot(), Some(3));

        // Deleting slot 2 frees slot 2, which is lower than 3.
        st.remove_session(&SessionId::from("sess-2"));
        assert_eq!(st.alloc_first_free_slot(), Some(2));

        // Unarchiving sess-3 now takes first-free slot 2.
        let unarchived = st
            .unarchive_session(&SessionId::from("sess-3"), 3_000)
            .unwrap();
        assert_eq!(unarchived.lifecycle.slot_number(), Some(2));
        assert_eq!(st.alloc_first_free_slot(), Some(3));
    }

    #[test]
    fn client_msg_dedup_64_entry_lru_and_skips_blank() {
        let mut st = MetaState::new(1, PiAgyConfig::default(), 1_000);
        let s1 = SessionId::from("sess-1");
        let s2 = SessionId::from("sess-2");
        st.insert_session(make_entry("sess-1", Some(1)));
        st.insert_session(make_entry("sess-2", Some(2)));

        // Blank / whitespace client_msg_id skips dedup completely.
        st.record_client_msg_dedup(s1.clone(), "".into(), 1);
        st.record_client_msg_dedup(s1.clone(), "   \t ".into(), 2);
        assert_eq!(st.check_client_msg_dedup(&s1, ""), None);
        assert_eq!(st.check_client_msg_dedup(&s1, "   \t "), None);
        assert!(st.client_msg_dedup.is_empty());

        for i in 0..64u64 {
            st.record_client_msg_dedup(s1.clone(), format!("m-{i}"), 100 + i);
        }
        assert_eq!(st.client_msg_dedup[&s1].len(), 64);

        // Touch m-0 so it moves to MRU; m-1 becomes LRU and gets evicted on m-64.
        assert_eq!(st.check_client_msg_dedup(&s1, "m-0"), Some(100));
        st.record_client_msg_dedup(s1.clone(), "m-64".into(), 164);
        assert_eq!(st.client_msg_dedup[&s1].len(), 64);
        assert_eq!(st.check_client_msg_dedup(&s1, "m-1"), None);
        assert_eq!(st.check_client_msg_dedup(&s1, "m-0"), Some(100));
        assert_eq!(st.check_client_msg_dedup(&s1, "m-64"), Some(164));

        // Second session has an independent 64-entry ring and does not evict s1 entries.
        for i in 0..64u64 {
            st.record_client_msg_dedup(s2.clone(), format!("m-{i}"), 200 + i);
        }
        assert_eq!(st.check_client_msg_dedup(&s1, "m-0"), Some(100));
        assert_eq!(st.check_client_msg_dedup(&s2, "m-0"), Some(200));

        // Removing s1 cleans up its dedup ring while preserving s2.
        st.remove_session(&s1);
        assert!(!st.client_msg_dedup.contains_key(&s1));
        assert_eq!(st.check_client_msg_dedup(&s2, "m-0"), Some(200));
    }

    #[test]
    fn projection_derives_bucket_unread_done_pending_prompt_and_persisted() {
        let mut st = MetaState::new(7, PiAgyConfig::default(), 1_000);
        st.seq = 12;
        let s1 = SessionId::from("sess-1");
        let mut entry = make_entry("sess-1", Some(1));
        entry.last_completed_turn_seq = 12;
        entry.last_read_seq = 10;
        entry.external_run_anchor = Some(ExternalRunAnchor {
            version: 1,
            provider_chat_id: "chat-1".into(),
            request_id: Some("req-1".into()),
            turn_index: 2,
            started_at_ms: 900,
        });
        entry.active_worker_pid = Some((12345, 987654321));
        entry.btw_tabs = vec![BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: "Gemini Helium".into(),
            messages: Vec::new(),
            working: false,
            queued_prompts: Vec::new(),
            conversation_id: None,
        }];
        entry.active_btw_tab = Some("btw-1".into());
        st.insert_session(entry);

        let lit = st.to_summary_lite(&s1).unwrap();
        assert!(lit.unread_done);
        assert!(!lit.has_pending_prompt);
        assert_eq!(lit.bucket, Some(TriageBucket::NeedsDecision));

        // Registering dialog sets has_pending_prompt = true.
        st.toast_engine.register_dialog(
            DialogRequest {
                request_id: "dlg-1".into(),
                session_id: "sess-1".into(),
                toast_id: "tst-1".into(),
                title: "Approve".into(),
                prompt: "Run?".into(),
                options: vec!["Allow".into()],
                created_at_ms: 1_100,
            },
            1_100,
        );
        let lit2 = st.to_summary_lite(&s1).unwrap();
        assert!(lit2.has_pending_prompt);
        assert_eq!(lit2.bucket, Some(TriageBucket::NeedsDecision));

        // mark_session_read clears unread_done and triage.alert without unarchiving.
        st.sessions.get_mut(&s1).unwrap().triage.alert = Some(TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-9"),
        });
        let read_lit = st.mark_session_read(&s1, 12, 1_200).unwrap();
        assert!(!read_lit.unread_done);
        assert_eq!(read_lit.triage.alert, None);

        let persisted = st.sessions[&s1].to_persisted();
        assert_eq!(persisted.btw_tabs.len(), 1);
        assert_eq!(persisted.active_btw_tab.as_deref(), Some("btw-1"));
        assert_eq!(
            persisted
                .external_run_anchor
                .as_ref()
                .map(|a| a.provider_chat_id.as_str()),
            Some("chat-1")
        );
        assert_eq!(persisted.active_worker_pid, Some((12345, 987654321)));

        let roundtrip = SessionMetaEntry::from_persisted(persisted);
        assert_eq!(roundtrip.active_worker_pid, Some((12345, 987654321)));
        assert_eq!(roundtrip.btw_tabs.len(), 1);
    }

    #[test]
    fn unread_done_and_mark_read_work_across_hub_epoch_restart() {
        let mut epoch1 = MetaState::new(1, PiAgyConfig::default(), 1_000);
        let s1 = SessionId::from("sess-1");
        let s2 = SessionId::from("sess-2");

        let mut e1 = make_entry("sess-1", Some(1));
        e1.last_completed_turn_seq = 20;
        e1.last_read_seq = 21;
        epoch1.insert_session(e1);

        let mut e2 = make_entry("sess-2", Some(2));
        e2.last_completed_turn_seq = 20;
        e2.last_read_seq = 15;
        epoch1.insert_session(e2);

        let persisted = epoch1.to_persisted_meta_file();

        let mut epoch2 =
            MetaState::from_persisted_file(2, persisted, PiAgyConfig::default(), 2_000);
        assert!(epoch2.seq >= 1);

        let sum1 = epoch2.to_summary_lite(&s1).unwrap();
        assert!(!sum1.unread_done);
        assert_eq!(sum1.bucket, Some(TriageBucket::Idle));

        let sum2 = epoch2.to_summary_lite(&s2).unwrap();
        assert!(sum2.unread_done);
        assert_eq!(sum2.bucket, Some(TriageBucket::NeedsDecision));

        // Epoch-2 read clears sess-2 unread_done.
        let snapshot_seq = epoch2.seq;
        let cleared2 = epoch2.mark_session_read(&s2, snapshot_seq, 2_100).unwrap();
        assert!(!cleared2.unread_done);
        assert_eq!(cleared2.bucket, Some(TriageBucket::Idle));

        // Stale Epoch-1 up_to_seq is clamped to Epoch-2's current seq so it cannot poison future turns.
        let pre_seq = epoch2.seq;
        let stale_read1 = epoch2.mark_session_read(&s1, 99, 2_150).unwrap();
        assert_eq!(stale_read1.last_read_seq, pre_seq);
        assert!(stale_read1.last_read_seq < 99);

        // New Epoch-2 turn completes on sess-1 -> unread_done == true & bucket == NeedsDecision.
        let env = epoch2.emit(HubPayload::SessionUpsert {
            session: stale_read1,
        });
        assert!(env.seq > pre_seq);
        epoch2.sessions.get_mut(&s1).unwrap().last_completed_turn_seq = env.seq;
        let sum1_after = epoch2.to_summary_lite(&s1).unwrap();
        assert!(sum1_after.unread_done);
        assert_eq!(sum1_after.bucket, Some(TriageBucket::NeedsDecision));
    }

    #[test]
    fn margin_outcome_kind_bridges_read_idle_sessions_to_needs_decision() {
        let mut st = MetaState::new(3, PiAgyConfig::default(), 1_000);
        st.seq = 10;
        let s_needs = SessionId::from("sess-needs");
        let s_parked = SessionId::from("sess-parked");
        let s_done = SessionId::from("sess-done");

        let mut e_needs = make_entry("sess-needs", Some(1));
        e_needs.last_completed_turn_seq = 5;
        e_needs.last_read_seq = 5;
        e_needs.margin_preview.outcome_kind = Some("needs_input".into());
        st.insert_session(e_needs);

        let mut e_parked = make_entry("sess-parked", Some(2));
        e_parked.lifecycle = LifecycleState::Active {
            slot_number: Some(2),
            parked: true,
        };
        e_parked.margin_preview.outcome_kind = Some("blocked".into());
        st.insert_session(e_parked);

        let mut e_done = make_entry("sess-done", Some(3));
        e_done.margin_preview.outcome_kind = Some("done".into());
        st.insert_session(e_done);

        let sum_needs = st.to_summary_lite(&s_needs).unwrap();
        assert!(!sum_needs.unread_done);
        assert_eq!(sum_needs.bucket, Some(TriageBucket::NeedsDecision));

        let read_after = st.mark_session_read(&s_needs, 10, 1_100).unwrap();
        assert_eq!(read_after.bucket, Some(TriageBucket::NeedsDecision));

        assert_eq!(
            st.to_summary_lite(&s_parked).unwrap().bucket,
            Some(TriageBucket::Parked)
        );
        assert_eq!(
            st.to_summary_lite(&s_done).unwrap().bucket,
            Some(TriageBucket::Idle)
        );
    }
}
