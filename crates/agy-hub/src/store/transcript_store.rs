use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agy_protocol::session::{
    AttachmentPayload, BgTaskInfo, BtwTab, ChatMessage, EffortLevel, GeminiWebStatus, GitSummary,
    LifecycleState, MarginSummary, MessageRole, PermissionMode, ProviderKind, QueuedModelSwitch,
    RevertedPromptSummary, SessionId, SessionPhase, SessionSummaryLite, ToolCallView,
    TurnTelemetry, is_compact_prompt_text,
};
use agy_protocol::triage::TriageMeta;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::store::meta_store::{
    MAX_SLOT_NUMBER, PersistedMetaFile, PersistedSessionMeta, SESSIONS_META_VERSION,
};
use crate::store::{atomic_write_0600, ensure_dir_0700};

pub fn is_valid_session_filename(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptPage {
    pub messages: Vec<ChatMessage>,
    pub has_older: bool,
    pub total_messages: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptPageError {
    UnknownBeforeId,
}

pub const MAX_TURN_CHECKPOINTS: usize = 50;
pub const MAX_REVERTED_TURNS: usize = 20;
pub const PENDING_ACP_EPOCH_SENTINEL: &str = "__pending_acp_epoch__";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    pub user_message_id: String,
    pub raw_text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentPayload>,
    #[serde(default)]
    pub pre_tree: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertedTurnEntry {
    pub checkpoint: TurnCheckpoint,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub redo_tree: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedTurnState {
    #[serde(default)]
    pub checkpoints: Vec<TurnCheckpoint>,
    #[serde(default)]
    pub reverted_turns: Vec<RevertedTurnEntry>,
    #[serde(default)]
    pub needs_backend_branch: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_fallback_context: bool,
    #[serde(default)]
    pub acp_expected_user_turns: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_epoch_msg_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_through_msg_id: Option<String>,
}

impl PersistedTurnState {
    pub fn is_empty(&self) -> bool {
        self.checkpoints.is_empty()
            && self.reverted_turns.is_empty()
            && !self.needs_backend_branch
            && !self.needs_fallback_context
            && self.acp_expected_user_turns.is_none()
            && self.acp_epoch_msg_id.is_none()
            && self.compacted_through_msg_id.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct SessionTranscript {
    pub session_id: SessionId,
    pub messages: Vec<ChatMessage>,
    id_index: HashMap<String, usize>,
    pub checkpoints: Vec<TurnCheckpoint>,
    pub reverted_turns: Vec<RevertedTurnEntry>,
    pub needs_backend_branch: bool,
    pub needs_fallback_context: bool,
    pub acp_expected_user_turns: Option<usize>,
    pub acp_epoch_msg_id: Option<String>,
    pub compacted_through_msg_id: Option<String>,
}

impl SessionTranscript {
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            messages: Vec::new(),
            id_index: HashMap::new(),
            checkpoints: Vec::new(),
            reverted_turns: Vec::new(),
            needs_backend_branch: false,
            needs_fallback_context: false,
            acp_expected_user_turns: None,
            acp_epoch_msg_id: None,
            compacted_through_msg_id: None,
        }
    }

    pub fn from_messages(session_id: SessionId, messages: Vec<ChatMessage>) -> Self {
        let mut out = Self::new(session_id);
        for msg in messages {
            out.fold_message(msg);
        }
        out
    }

    pub fn replace_messages(&mut self, messages: Vec<ChatMessage>) {
        self.messages.clear();
        self.id_index.clear();
        for msg in messages {
            self.fold_message(msg);
        }
    }

    pub fn push_checkpoint(&mut self, cp: TurnCheckpoint) {
        self.checkpoints.push(cp);
        if self.checkpoints.len() > MAX_TURN_CHECKPOINTS {
            let overflow = self.checkpoints.len() - MAX_TURN_CHECKPOINTS;
            self.checkpoints.drain(0..overflow);
        }
    }

    pub fn push_reverted_turn(&mut self, entry: RevertedTurnEntry) {
        self.reverted_turns.push(entry);
        if self.reverted_turns.len() > MAX_REVERTED_TURNS {
            let overflow = self.reverted_turns.len() - MAX_REVERTED_TURNS;
            self.reverted_turns.drain(0..overflow);
        }
    }

    fn is_terminal_failure_text(text: &str) -> bool {
        text.trim() == "[compact cancelled]"
            || text.contains("ACP worker error:")
            || text.contains("Gemini Web error:")
            || text.contains("[Quota exhausted (0%) — paused;")
    }

    pub fn message_index(&self, id: &str) -> Option<usize> {
        self.id_index.get(id).copied()
    }

    pub fn turn_bounds_for_slice(slice: &[ChatMessage]) -> (usize, usize) {
        let mut max_turns = 0usize;
        let mut definite_turns = 0usize;
        let mut saw_any_real_activity = false;
        let mut i = 0usize;
        while i < slice.len() {
            if slice[i].role != MessageRole::User {
                i += 1;
                continue;
            }
            max_turns += 1;
            let is_compact = is_compact_prompt_text(&slice[i].text);
            let mut has_completed_real_text = false;
            let mut has_real_activity = false;
            i += 1;
            while i < slice.len() && slice[i].role != MessageRole::User {
                let msg = &slice[i];
                if msg.role == MessageRole::Assistant {
                    let failed_or_cancelled = Self::is_terminal_failure_text(&msg.text);
                    if !msg.text.trim().is_empty() && !failed_or_cancelled {
                        has_completed_real_text = true;
                        has_real_activity = true;
                    }
                    if !failed_or_cancelled
                        && (msg
                            .thought
                            .as_deref()
                            .is_some_and(|t| !t.trim().is_empty())
                            || !msg.tool_calls.is_empty())
                    {
                        has_real_activity = true;
                    }
                }
                i += 1;
            }
            if !is_compact && has_completed_real_text {
                definite_turns += 1;
            }
            if !is_compact && has_real_activity {
                saw_any_real_activity = true;
            }
        }
        let min_turns = if definite_turns == 0 && saw_any_real_activity {
            1
        } else {
            definite_turns
        };
        (min_turns, max_turns)
    }

    pub fn expected_acp_user_turn_bounds(&self) -> (usize, usize) {
        if let Some(ref epoch_id) = self.acp_epoch_msg_id {
            if epoch_id == PENDING_ACP_EPOCH_SENTINEL {
                return (0, 0);
            }
            if let Some(&start_idx) = self.id_index.get(epoch_id) {
                return Self::turn_bounds_for_slice(&self.messages[start_idx..]);
            }
            return (0, 0);
        }
        if let Some(legacy_k) = self.acp_expected_user_turns {
            if legacy_k == 0 {
                return (0, 0);
            }
            let mut seen_non_compact = 0usize;
            let mut start_idx = 0usize;
            for (idx, msg) in self.messages.iter().enumerate().rev() {
                if msg.role == MessageRole::User && !is_compact_prompt_text(&msg.text) {
                    seen_non_compact += 1;
                    if seen_non_compact == legacy_k {
                        start_idx = idx;
                        break;
                    }
                }
            }
            let (min_s, max_s) = Self::turn_bounds_for_slice(&self.messages[start_idx..]);
            return (min_s.min(legacy_k), max_s.max(legacy_k));
        }
        Self::turn_bounds_for_slice(&self.messages)
    }

    pub fn expected_acp_user_turns(&self) -> usize {
        self.expected_acp_user_turn_bounds().1
    }

    pub fn reverted_prompt_summaries(&self) -> Vec<RevertedPromptSummary> {
        // Forward order: revert_turn_op pops newest-first and pushes onto reverted_turns,
        // so index 0 is already chronologically newest.
        self.reverted_turns
            .iter()
            .map(|entry| {
                if let Some(user_msg) = entry.messages.first() {
                    RevertedPromptSummary {
                        id: user_msg.id.clone(),
                        text: user_msg.text.clone(),
                        raw_text: entry.checkpoint.raw_text.clone(),
                        created_at_ms: user_msg.created_at_ms,
                    }
                } else {
                    RevertedPromptSummary {
                        id: entry.checkpoint.user_message_id.clone(),
                        text: entry.checkpoint.raw_text.clone(),
                        raw_text: entry.checkpoint.raw_text.clone(),
                        created_at_ms: 0,
                    }
                }
            })
            .collect()
    }

    pub fn effective_compacted_through_msg_id(&self) -> Option<String> {
        if let Some(ref id) = self.compacted_through_msg_id
            && self.id_index.contains_key(id)
        {
            return Some(id.clone());
        }
        // Legacy fallback for transcripts compacted before compacted_through_msg_id existed.
        self.messages
            .iter()
            .enumerate()
            .rev()
            .find(|(idx, m)| {
                m.role == MessageRole::User
                    && is_compact_prompt_text(&m.text)
                    && self.messages.get(idx + 1).is_some_and(|after| {
                        after.role == MessageRole::Assistant
                            && !after.text.trim().is_empty()
                            && !Self::is_terminal_failure_text(&after.text)
                            && !after.text.contains("[compact cancelled]")
                    })
            })
            .map(|(_, m)| m.id.clone())
    }

    pub fn compaction_floor_index(&self) -> Option<usize> {
        self.effective_compacted_through_msg_id()
            .and_then(|id| self.id_index.get(&id).copied())
    }

    pub fn seal_compaction_floor(&mut self, floor_msg_id: String) {
        self.compacted_through_msg_id = Some(floor_msg_id);
        self.reverted_turns.clear();
        if let Some(floor_idx) = self.compaction_floor_index() {
            self.checkpoints.retain(|cp| {
                self.id_index
                    .get(&cp.user_message_id)
                    .is_some_and(|&idx| idx > floor_idx)
            });
        }
    }

    pub fn to_persisted_turn_state(&self) -> PersistedTurnState {
        let cp_start = self.checkpoints.len().saturating_sub(MAX_TURN_CHECKPOINTS);
        let rv_start = self.reverted_turns.len().saturating_sub(MAX_REVERTED_TURNS);
        PersistedTurnState {
            checkpoints: self.checkpoints[cp_start..].to_vec(),
            reverted_turns: self.reverted_turns[rv_start..].to_vec(),
            needs_backend_branch: self.needs_backend_branch,
            needs_fallback_context: self.needs_fallback_context,
            acp_expected_user_turns: self.acp_expected_user_turns,
            acp_epoch_msg_id: self.acp_epoch_msg_id.clone(),
            compacted_through_msg_id: self.compacted_through_msg_id.clone(),
        }
    }

    pub fn apply_persisted_turn_state(&mut self, state: PersistedTurnState) {
        self.checkpoints = state.checkpoints;
        self.reverted_turns = state.reverted_turns;
        self.needs_backend_branch = state.needs_backend_branch;
        self.needs_fallback_context = state.needs_fallback_context;
        self.acp_expected_user_turns = state.acp_expected_user_turns;
        self.acp_epoch_msg_id = state.acp_epoch_msg_id;
        self.compacted_through_msg_id = state.compacted_through_msg_id;
    }

    /// Last-write-wins by `ChatMessage.id` preserving first-seen insertion order
    /// and merging `TurnTelemetry` so partial upserts never drop recorded stats.
    pub fn fold_message(&mut self, mut msg: ChatMessage) {
        if let Some(&idx) = self.id_index.get(&msg.id) {
            if let Some(mut prev_tel) = self.messages[idx].telemetry.clone() {
                if let Some(inc) = msg.telemetry {
                    prev_tel.merge_from(inc);
                }
                msg.telemetry = Some(prev_tel);
            }
            self.messages[idx] = msg;
        } else {
            let idx = self.messages.len();
            self.id_index.insert(msg.id.clone(), idx);
            self.messages.push(msg);
        }
    }

    pub fn merge_turn_telemetry(
        &mut self,
        message_id: &str,
        patch: TurnTelemetry,
    ) -> Option<ChatMessage> {
        if patch.is_empty() {
            return None;
        }
        let &idx = self.id_index.get(message_id)?;
        let msg = &mut self.messages[idx];
        if msg.role != MessageRole::Assistant {
            return None;
        }
        let before = msg.telemetry.clone();
        match msg.telemetry.as_mut() {
            Some(cur) => cur.merge_from(patch),
            None => msg.telemetry = Some(patch),
        }
        (msg.telemetry != before).then(|| msg.clone())
    }

    pub fn apply_delta(
        &mut self,
        message_id: &str,
        text_delta: &str,
        thought_delta: Option<&str>,
    ) -> Option<&ChatMessage> {
        let &idx = self.id_index.get(message_id)?;
        let msg = &mut self.messages[idx];
        msg.text.push_str(text_delta);
        if let Some(th) = thought_delta {
            msg.thought.get_or_insert_with(String::new).push_str(th);
        }
        Some(msg)
    }

    pub fn upsert_tool_call(
        &mut self,
        message_id: &str,
        tool_call: ToolCallView,
        now_ms: u64,
    ) -> ChatMessage {
        if let Some(&idx) = self.id_index.get(message_id) {
            let msg = &mut self.messages[idx];
            if let Some(pos) = msg.tool_calls.iter().position(|t| t.id == tool_call.id) {
                msg.tool_calls[pos].merge_update(tool_call);
            } else {
                msg.tool_calls.push(tool_call.with_fallbacks());
            }
            return msg.clone();
        }
        let msg = ChatMessage {
            id: message_id.to_string(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: now_ms,
            tool_calls: vec![tool_call.with_fallbacks()],
            is_recovered: false,
            telemetry: None,
        };
        self.fold_message(msg.clone());
        msg
    }

    pub fn find_message(&self, message_id: &str) -> Option<&ChatMessage> {
        self.id_index
            .get(message_id)
            .and_then(|&idx| self.messages.get(idx))
    }

    pub fn snapshot_messages(&self) -> Vec<ChatMessage> {
        self.messages.clone()
    }

    pub fn snapshot_page(
        &self,
        limit: Option<usize>,
        before_id: Option<&str>,
    ) -> Result<TranscriptPage, TranscriptPageError> {
        let end_idx = match before_id.filter(|s| !s.is_empty()) {
            Some(id) => *self
                .id_index
                .get(id)
                .ok_or(TranscriptPageError::UnknownBeforeId)?,
            None => self.messages.len(),
        };
        let start_idx = match limit {
            Some(lim) => end_idx.saturating_sub(lim),
            None => 0,
        };
        Ok(TranscriptPage {
            messages: self.messages[start_idx..end_idx].to_vec(),
            has_older: start_idx > 0,
            total_messages: self.messages.len(),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
struct LegacySessionSummary {
    id: String,
    slot_number: usize,
    title: String,
    repo_group: String,
    cwd: String,
    parent_id: Option<String>,
    phase: SessionPhase,
    started_work_at_ms: Option<u64>,
    updated_at_ms: u64,
    message_count: usize,
    touched: bool,
    archived: bool,
    model_id: String,
    model_name: String,
    desired_effort: EffortLevel,
    effective_effort: EffortLevel,
    mode: PermissionMode,
    model_locked_by: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    queued_switch: Option<QueuedModelSwitch>,
    context_tokens: u64,
    max_context_tokens: u64,
    #[serde(default)]
    git: GitSummary,
    #[serde(default)]
    margin: MarginSummary,
    last_message_preview: Option<String>,
    #[serde(default)]
    provider: ProviderKind,
    #[serde(default)]
    acp_session_id: Option<String>,
    #[serde(default)]
    bg_tasks: Vec<BgTaskInfo>,
    #[serde(default)]
    unread_done: bool,
    #[serde(default)]
    post_compact_stale: bool,
    #[serde(default)]
    gw_status: Option<GeminiWebStatus>,
    #[serde(default)]
    provider_slug: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacySessionDetail {
    summary: LegacySessionSummary,
    #[serde(default)]
    messages: Vec<ChatMessage>,
    #[serde(default)]
    btw_tabs: Vec<BtwTab>,
    #[serde(default)]
    active_btw_tab: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyPersistedSessionsFile {
    #[allow(dead_code)]
    active_session_id: Option<String>,
    #[allow(dead_code)]
    next_slot: usize,
    next_id: u64,
    sessions: Vec<LegacySessionDetail>,
}

pub struct TranscriptStore {
    state_dir: PathBuf,
    transcripts_dir: PathBuf,
    sessions: RwLock<BTreeMap<SessionId, Arc<Mutex<SessionTranscript>>>>,
}

impl TranscriptStore {
    pub fn new(state_dir: PathBuf) -> Self {
        let transcripts_dir = state_dir.join("transcripts");
        Self {
            state_dir,
            transcripts_dir,
            sessions: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn meta_path(&self) -> PathBuf {
        self.state_dir.join("sessions-meta.json")
    }

    pub fn legacy_sessions_path(&self) -> PathBuf {
        self.state_dir.join("sessions.json")
    }

    pub fn transcript_path(&self, id: &SessionId) -> io::Result<PathBuf> {
        if !is_valid_session_filename(id.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid session id for transcript path: {}", id.as_str()),
            ));
        }
        Ok(self.transcripts_dir.join(format!("{}.jsonl", id.as_str())))
    }

    pub fn turn_state_path(&self, id: &SessionId) -> io::Result<PathBuf> {
        if !is_valid_session_filename(id.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid session id for turn state path: {}", id.as_str()),
            ));
        }
        Ok(self
            .transcripts_dir
            .join(format!("{}.turns.json", id.as_str())))
    }

    pub fn init(&self) -> io::Result<PersistedMetaFile> {
        ensure_dir_0700(&self.state_dir)?;
        ensure_dir_0700(&self.transcripts_dir)?;

        let meta_path = self.meta_path();
        if meta_path.exists() {
            let raw = fs::read_to_string(&meta_path)?;
            let mut parsed: PersistedMetaFile =
                serde_json::from_str(&raw).map_err(io::Error::other)?;
            if parsed.version == 0 {
                parsed.version = SESSIONS_META_VERSION;
            }
            return Ok(parsed);
        }

        let legacy_path = self.legacy_sessions_path();
        if legacy_path.exists() {
            return self.migrate_legacy_sessions(&legacy_path, &meta_path);
        }

        Ok(PersistedMetaFile::default())
    }

    fn migrate_legacy_sessions(
        &self,
        legacy_path: &Path,
        meta_path: &Path,
    ) -> io::Result<PersistedMetaFile> {
        let raw = fs::read_to_string(legacy_path)?;
        let legacy: LegacyPersistedSessionsFile =
            serde_json::from_str(&raw).map_err(io::Error::other)?;

        let mut used_slots = [false; (MAX_SLOT_NUMBER as usize) + 1];
        let mut sessions = Vec::with_capacity(legacy.sessions.len());
        let mut max_id = legacy.next_id.saturating_sub(1);

        for detail in legacy.sessions {
            let s = detail.summary;
            let sid = SessionId::from(s.id.as_str());
            if let Some(n) = s.id.strip_prefix("sess-").and_then(|v| v.parse::<u64>().ok()) {
                max_id = max_id.max(n);
            }

            let lifecycle = if s.archived {
                LifecycleState::Archived {
                    archived_at_ms: s.updated_at_ms,
                    parked_before_archive: false,
                }
            } else {
                let preferred_slot = u16::try_from(s.slot_number)
                    .ok()
                    .filter(|&n| (1..=MAX_SLOT_NUMBER).contains(&n) && !used_slots[n as usize]);
                let slot = preferred_slot.or_else(|| {
                    (1..=MAX_SLOT_NUMBER).find(|&n| !used_slots[n as usize])
                });
                if let Some(n) = slot {
                    used_slots[n as usize] = true;
                }
                LifecycleState::Active {
                    slot_number: slot,
                    parked: false,
                }
            };

            let phase = if matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
                SessionPhase::Idle
            } else {
                s.phase
            };
            let started_work_at_ms = if phase == SessionPhase::Idle {
                None
            } else {
                s.started_work_at_ms
            };
            let (last_completed_turn_seq, last_read_seq) = if s.unread_done {
                (1, 0)
            } else {
                (0, 0)
            };

            // Write transcripts/<id>.jsonl (0600)
            let t_path = self.transcript_path(&sid)?;
            let mut buf = Vec::new();
            for msg in &detail.messages {
                serde_json::to_writer(&mut buf, msg).map_err(io::Error::other)?;
                buf.push(b'\n');
            }
            atomic_write_0600(&t_path, &buf)?;

            let mut folded = SessionTranscript::new(sid.clone());
            for msg in detail.messages {
                folded.fold_message(msg);
            }
            let message_count = folded.messages.len().max(s.message_count);

            {
                let mut map = self.sessions.write().unwrap_or_else(|e| e.into_inner());
                map.insert(sid.clone(), Arc::new(Mutex::new(folded)));
            }

            let summary = SessionSummaryLite {
                id: sid,
                rev: 1,
                title: s.title,
                repo_group: s.repo_group,
                cwd: s.cwd,
                parent_id: s.parent_id.map(SessionId::from),
                lifecycle,
                phase,
                triage: TriageMeta::default(),
                bucket: None,
                organizer_triage: false,
                started_work_at_ms,
                accumulated_work_ms: 0,
                live_turn_output_tokens: None,
                updated_at_ms: s.updated_at_ms,
                message_count,
                touched: s.touched,
                last_completed_turn_seq,
                last_read_seq,
                unread_done: s.unread_done,
                has_pending_prompt: false,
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
                margin_preview: s.margin.to_preview(),
                last_message_preview: s.last_message_preview,
                provider: s.provider,
                provider_slug: s.provider_slug,
                acp_session_id: s.acp_session_id,
                bg_tasks: s.bg_tasks,
                queued_prompts: Vec::new(),
                post_compact_stale: s.post_compact_stale,
                gw_status: s.gw_status,
                busy_step: None,
                reverted_turn_count: 0,
                compacted_through_msg_id: None,
                quota_resume_at_ms: None,
                poteto_mode: false,
            };

            sessions.push(PersistedSessionMeta {
                summary,
                btw_tabs: detail.btw_tabs,
                active_btw_tab: detail.active_btw_tab,
                external_run_anchor: None,
                active_worker_pid: None,
                quota_wait: None,
            });
        }

        let meta_file = PersistedMetaFile {
            version: SESSIONS_META_VERSION,
            next_id: max_id.saturating_add(1).max(1),
            sessions,
        };
        let bytes = serde_json::to_vec(&meta_file).map_err(io::Error::other)?;
        atomic_write_0600(meta_path, &bytes)?;

        let migrated_path = self.state_dir.join("sessions.json.migrated.v1");
        fs::rename(legacy_path, migrated_path)?;
        Ok(meta_file)
    }

    pub fn save_meta(&self, meta: &PersistedMetaFile) -> io::Result<()> {
        let bytes = serde_json::to_vec(meta).map_err(io::Error::other)?;
        atomic_write_0600(&self.meta_path(), &bytes)
    }

    fn load_transcript_from_disk(&self, id: &SessionId) -> io::Result<SessionTranscript> {
        let path = self.transcript_path(id)?;
        let mut transcript = SessionTranscript::new(id.clone());
        if let Ok(state_path) = self.turn_state_path(id)
            && let Ok(state_raw) = fs::read(&state_path)
            && let Ok(state) = serde_json::from_slice::<PersistedTurnState>(&state_raw)
        {
            transcript.apply_persisted_turn_state(state);
        }
        let raw = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(transcript);
            }
            Err(e) => return Err(e),
        };
        let mut valid_end_offset: usize = 0;
        let mut truncate_needed = false;
        let mut pos: usize = 0;

        while pos < raw.len() {
            let Some(rel_nl) = raw[pos..].iter().position(|&b| b == b'\n') else {
                // Incomplete final tail line lacking '\n' -> truncate to last valid '\n' offset.
                eprintln!(
                    "warn: truncating incomplete tail line without trailing newline in {} at offset {}",
                    path.display(),
                    valid_end_offset
                );
                truncate_needed = true;
                break;
            };
            let line_end = pos + rel_nl;
            let next_pos = line_end + 1;
            let mut slice = &raw[pos..line_end];
            if slice.ends_with(b"\r") {
                slice = &slice[..slice.len() - 1];
            }
            if slice.iter().all(|b| b.is_ascii_whitespace()) {
                valid_end_offset = next_pos;
                pos = next_pos;
                continue;
            }
            match serde_json::from_slice::<ChatMessage>(slice) {
                Ok(msg) => {
                    transcript.fold_message(msg);
                    valid_end_offset = next_pos;
                    pos = next_pos;
                }
                Err(err) => {
                    let rest_only_whitespace = raw[next_pos..]
                        .iter()
                        .all(|b| b.is_ascii_whitespace());
                    if rest_only_whitespace {
                        eprintln!(
                            "warn: truncating corrupt JSON tail line in {} at offset {}: {}",
                            path.display(),
                            valid_end_offset,
                            err
                        );
                        truncate_needed = true;
                        break;
                    }
                    // Interior corrupt line: warn and skip without losing later valid lines.
                    eprintln!(
                        "warn: skipping corrupt interior JSONL line in {} at offset {}: {}",
                        path.display(),
                        pos,
                        err
                    );
                    valid_end_offset = next_pos;
                    pos = next_pos;
                }
            }
        }

        if truncate_needed {
            let file = OpenOptions::new().write(true).open(&path)?;
            file.set_len(valid_end_offset as u64)?;
            file.sync_all()?;
        }

        Ok(transcript)
    }

    pub async fn get_or_load(&self, id: &SessionId) -> io::Result<Arc<Mutex<SessionTranscript>>> {
        {
            let map = self.sessions.read().unwrap_or_else(|e| e.into_inner());
            if let Some(arc) = map.get(id) {
                return Ok(arc.clone());
            }
        }
        let loaded = self.load_transcript_from_disk(id)?;
        let mut map = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        let arc = map
            .entry(id.clone())
            .or_insert_with(|| Arc::new(Mutex::new(loaded)))
            .clone();
        Ok(arc)
    }

    pub async fn snapshot_messages(&self, id: &SessionId) -> io::Result<Vec<ChatMessage>> {
        let arc = self.get_or_load(id).await?;
        let guard = arc.lock().await;
        Ok(guard.snapshot_messages())
    }

    pub async fn append_messages(&self, id: &SessionId, msgs: &[ChatMessage]) -> io::Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }
        ensure_dir_0700(&self.transcripts_dir)?;
        let path = self.transcript_path(id)?;
        let arc = self.get_or_load(id).await?;
        let mut guard = arc.lock().await;

        let mut buf = Vec::new();
        for msg in msgs {
            serde_json::to_writer(&mut buf, msg).map_err(io::Error::other)?;
            buf.push(b'\n');
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(&buf)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;

        for msg in msgs {
            guard.fold_message(msg.clone());
        }
        Ok(())
    }

    pub fn append_messages_locked(
        &self,
        id: &SessionId,
        guard: &mut SessionTranscript,
        msgs: &[ChatMessage],
    ) -> io::Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }
        ensure_dir_0700(&self.transcripts_dir)?;
        let path = self.transcript_path(id)?;
        let mut buf = Vec::new();
        for msg in msgs {
            serde_json::to_writer(&mut buf, msg).map_err(io::Error::other)?;
            buf.push(b'\n');
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(&buf)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        for msg in msgs {
            guard.fold_message(msg.clone());
        }
        Ok(())
    }

    pub fn save_turn_state(&self, id: &SessionId, state: &PersistedTurnState) -> io::Result<()> {
        let path = self.turn_state_path(id)?;
        if state.is_empty() {
            return match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            };
        }
        ensure_dir_0700(&self.transcripts_dir)?;
        let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;
        atomic_write_0600(&path, &bytes)
    }

    pub async fn save_turn_state_async(
        &self,
        id: &SessionId,
        state: PersistedTurnState,
    ) -> io::Result<()> {
        let path = self.turn_state_path(id)?;
        let dir = self.transcripts_dir.clone();
        tokio::task::spawn_blocking(move || {
            if state.is_empty() {
                return match fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                };
            }
            ensure_dir_0700(&dir)?;
            let bytes = serde_json::to_vec(&state).map_err(io::Error::other)?;
            atomic_write_0600(&path, &bytes)
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn rewrite_transcript_locked(
        &self,
        id: &SessionId,
        guard: &mut SessionTranscript,
    ) -> io::Result<()> {
        let path = self.transcript_path(id)?;
        let turn_path = self.turn_state_path(id)?;
        let dir = self.transcripts_dir.clone();
        let state = guard.to_persisted_turn_state();
        let messages = guard.messages.clone();
        // Persist turn metadata before rewriting transcript JSONL so a failed metadata write leaves .jsonl intact.
        tokio::task::spawn_blocking(move || {
            ensure_dir_0700(&dir)?;
            if state.is_empty() {
                match fs::remove_file(&turn_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                let bytes = serde_json::to_vec(&state).map_err(io::Error::other)?;
                atomic_write_0600(&turn_path, &bytes)?;
            }
            if messages.is_empty() {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                let mut buf = Vec::new();
                for msg in &messages {
                    serde_json::to_writer(&mut buf, msg).map_err(io::Error::other)?;
                    buf.push(b'\n');
                }
                atomic_write_0600(&path, &buf)?;
            }
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }

    pub fn evict_cached(&self, id: &SessionId) {
        let mut map = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        map.remove(id);
    }

    pub async fn evict_locked(&self, id: &SessionId) {
        let arc_opt = self
            .sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
        if let Some(arc) = arc_opt {
            let _guard = arc.lock().await;
            let mut map = self.sessions.write().unwrap_or_else(|e| e.into_inner());
            map.remove(id);
        } else {
            self.evict_cached(id);
        }
    }

    pub async fn remove_session_transcript(&self, id: &SessionId) -> io::Result<()> {
        {
            let mut map = self.sessions.write().unwrap_or_else(|e| e.into_inner());
            map.remove(id);
        }
        if let Ok(state_path) = self.turn_state_path(id) {
            match fs::remove_file(&state_path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let path = self.transcript_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agy_transcript_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn msg(id: &str, role: MessageRole, text: &str, tools: Vec<ToolCallView>) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            role,
            text: text.to_string(),
            thought: None,
            created_at_ms: 1_000,
            tool_calls: tools,
            is_recovered: false,
            telemetry: None,
        }
    }

    #[tokio::test]
    async fn snapshot_isolation_and_jsonl_last_write_wins_folding() {
        let dir = unique_dir("fold");
        let store = TranscriptStore::new(dir.clone());
        let meta = store.init().unwrap();
        assert_eq!(meta.version, 2);

        let sid = SessionId::from("sess-1");
        let tc_running = ToolCallView {
            id: "tc-1".into(),
            status: "running".into(),
            target: "main.rs".into(),
            ..Default::default()
        };
        let tc_done = ToolCallView {
            id: "tc-1".into(),
            status: "done".into(),
            target: "main.rs".into(),
            ..Default::default()
        };

        // Append initial messages, then update a-1 in-place via append_messages, and insert u-2.
        store
            .append_messages(
                &sid,
                &[
                    msg("u-1", MessageRole::User, "hello", vec![]),
                    msg("a-1", MessageRole::Assistant, "working", vec![tc_running]),
                    msg("u-2", MessageRole::User, "next", vec![]),
                ],
            )
            .await
            .unwrap();
        store
            .append_messages(
                &sid,
                &[msg("a-1", MessageRole::Assistant, "finished", vec![tc_done])],
            )
            .await
            .unwrap();

        let t_path = store.transcript_path(&sid).unwrap();
        assert_eq!(fs::metadata(&t_path).unwrap().mode() & 0o777, 0o600);

        // Verify append-only: 4 JSONL lines on disk, folded to 3 messages preserving first-seen order.
        let raw_lines: Vec<String> = fs::read_to_string(&t_path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(raw_lines.len(), 4);

        let snap = store.snapshot_messages(&sid).await.unwrap();
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].id, "u-1");
        assert_eq!(snap[1].id, "a-1");
        assert_eq!(snap[1].text, "finished");
        assert_eq!(snap[1].tool_calls[0].status, "done");
        assert_eq!(snap[2].id, "u-2");

        // Fresh TranscriptStore reloads from disk and folds identically.
        let store2 = TranscriptStore::new(dir.clone());
        let reloaded = store2.snapshot_messages(&sid).await.unwrap();
        assert_eq!(reloaded, snap);

        // Append corrupt/incomplete tail without trailing newline and verify truncation + clean load.
        let valid_len = fs::metadata(&t_path).unwrap().len();
        {
            let mut f = OpenOptions::new().append(true).open(&t_path).unwrap();
            f.write_all(b"{\"id\":\"a-2\",\"role\":\"assistant\"").unwrap();
        }
        let store3 = TranscriptStore::new(dir.clone());
        let after_trunc = store3.snapshot_messages(&sid).await.unwrap();
        assert_eq!(after_trunc, snap);
        assert_eq!(fs::metadata(&t_path).unwrap().len(), valid_len);

        // Append corrupt JSON line WITH trailing newline and verify truncation too.
        {
            let mut f = OpenOptions::new().append(true).open(&t_path).unwrap();
            f.write_all(b"{corrupt json line\n").unwrap();
        }
        let store4 = TranscriptStore::new(dir.clone());
        let after_trunc2 = store4.snapshot_messages(&sid).await.unwrap();
        assert_eq!(after_trunc2, snap);
        assert_eq!(fs::metadata(&t_path).unwrap().len(), valid_len);

        // Triage / metadata persistence must NOT touch transcripts/<id>.jsonl mtime!
        let mtime_before = (
            fs::metadata(&t_path).unwrap().mtime(),
            fs::metadata(&t_path).unwrap().mtime_nsec(),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        store
            .save_meta(&PersistedMetaFile {
                version: 2,
                next_id: 2,
                sessions: vec![],
            })
            .unwrap();
        let mtime_after = (
            fs::metadata(&t_path).unwrap().mtime(),
            fs::metadata(&t_path).unwrap().mtime_nsec(),
        );
        assert_eq!(mtime_before, mtime_after);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn migrates_legacy_sessions_json_once_to_v2_and_jsonl() {
        let dir = unique_dir("migrate");
        let legacy_json = serde_json::json!({
            "active_session_id": "sess-1",
            "next_slot": 3,
            "next_id": 5,
            "sessions": [
                {
                    "summary": {
                        "id": "sess-1",
                        "slot_number": 1,
                        "title": "Work",
                        "repo_group": "repo",
                        "cwd": "/tmp/repo",
                        "parent_id": null,
                        "phase": "working",
                        "started_work_at_ms": 500,
                        "updated_at_ms": 1000,
                        "message_count": 2,
                        "touched": true,
                        "archived": false,
                        "model_id": "gemini-helium",
                        "model_name": "Gemini Helium",
                        "desired_effort": "medium",
                        "effective_effort": "medium",
                        "mode": "default",
                        "model_locked_by": null,
                        "queued_switch": null,
                        "context_tokens": 10,
                        "max_context_tokens": 1000,
                        "git": { "branch": "main", "added": 0, "modified": 0, "is_auto_worktree": false, "worktree_path": null },
                        "margin": { "wants": "ship v2", "take_ok": true, "diag_ok": true, "watchdog_ok": true },
                        "last_message_preview": "ok",
                        "unread_done": true
                    },
                    "messages": [
                        { "id": "m-1", "role": "user", "text": "hi", "thought": null, "created_at_ms": 100 },
                        { "id": "m-2", "role": "assistant", "text": "ok", "thought": null, "created_at_ms": 200 }
                    ],
                    "btw_tabs": [],
                    "active_btw_tab": null
                },
                {
                    "summary": {
                        "id": "sess-2",
                        "slot_number": 2,
                        "title": "Old",
                        "repo_group": "repo",
                        "cwd": "/tmp/repo",
                        "parent_id": null,
                        "phase": "idle",
                        "started_work_at_ms": null,
                        "updated_at_ms": 800,
                        "message_count": 0,
                        "touched": false,
                        "archived": true,
                        "model_id": "gemini-helium",
                        "model_name": "Gemini Helium",
                        "desired_effort": "medium",
                        "effective_effort": "medium",
                        "mode": "default",
                        "model_locked_by": null,
                        "queued_switch": null,
                        "context_tokens": 0,
                        "max_context_tokens": 1000,
                        "git": { "branch": null, "added": 0, "modified": 0, "is_auto_worktree": false, "worktree_path": null },
                        "margin": { "take_ok": true, "diag_ok": true, "watchdog_ok": true },
                        "last_message_preview": null
                    },
                    "messages": [],
                    "btw_tabs": [],
                    "active_btw_tab": null
                }
            ]
        });
        fs::write(
            dir.join("sessions.json"),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();

        let store = TranscriptStore::new(dir.clone());
        let migrated = store.init().unwrap();
        assert_eq!(migrated.version, 2);
        assert_eq!(migrated.next_id, 5);
        assert_eq!(migrated.sessions.len(), 2);

        assert!(!dir.join("sessions.json").exists());
        assert!(dir.join("sessions.json.migrated.v1").exists());
        assert!(dir.join("sessions-meta.json").exists());
        assert_eq!(
            fs::metadata(dir.join("sessions-meta.json")).unwrap().mode() & 0o777,
            0o600
        );
        let meta_raw = fs::read_to_string(dir.join("sessions-meta.json")).unwrap();
        assert!(!meta_raw.contains("active_session_id"));

        let s1 = &migrated.sessions[0].summary;
        assert_eq!(s1.phase, SessionPhase::Idle);
        assert_eq!(s1.lifecycle.slot_number(), Some(1));
        assert!(s1.unread_done);
        assert_eq!(s1.margin_preview.goal.as_deref(), Some("ship v2"));

        let s2 = &migrated.sessions[1].summary;
        assert!(s2.lifecycle.is_archived());
        assert_eq!(s2.lifecycle.slot_number(), None);

        let msgs = store.snapshot_messages(&SessionId::from("sess-1")).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text, "hi");
        assert_eq!(msgs[1].text, "ok");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn session_transcript_to_meta_store_lock_order_produces_atomic_cut() {
        use crate::store::meta_store::{MetaState, MetaStore, SessionMetaEntry};
        use agy_core::server_config::PiAgyConfig;
        use agy_protocol::wire::HubPayload;

        let dir = unique_dir("lock_order");
        let t_store = TranscriptStore::new(dir.clone());
        t_store.init().unwrap();

        let sid = SessionId::from("sess-1");
        let mut meta_state = MetaState::new(3, PiAgyConfig::default(), 1_000);
        meta_state.insert_session(SessionMetaEntry {
            id: sid.clone(),
            rev: 1,
            title: "Cut test".into(),
            repo_group: "repo".into(),
            cwd: "/tmp/repo".into(),
            ..Default::default()
        });
        let meta_store = MetaStore::new(meta_state);

        t_store
            .append_messages(&sid, &[msg("u-1", MessageRole::User, "hi", vec![])])
            .await
            .unwrap();

        // SessionTranscript -> MetaStore lock order:
        let transcript_arc = t_store.get_or_load(&sid).await.unwrap();
        let (messages_cut, snapshot_seq, hub_epoch) = {
            let mut t_guard = transcript_arc.lock().await;
            let asst = msg("a-1", MessageRole::Assistant, "hello", vec![]);
            t_guard.fold_message(asst.clone());
            let msgs = t_guard.snapshot_messages();
            let (seq, epoch) = meta_store.with_write(|m| {
                let env = m.emit(HubPayload::MessageAppended {
                    session_id: sid.0.clone(),
                    message: asst,
                });
                if let Some(entry) = m.sessions.get_mut(&sid) {
                    entry.message_count = msgs.len();
                }
                (env.seq, env.hub_epoch)
            });
            (msgs, seq, epoch)
        };

        assert_eq!(hub_epoch, 3);
        assert_eq!(snapshot_seq, 1);
        assert_eq!(messages_cut.len(), 2);
        assert_eq!(
            meta_store.with_read(|m| m.sessions[&sid].message_count),
            2
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_tool_call_merges_partial_update_without_losing_metadata() {
        let mut tr = SessionTranscript::new(SessionId::from("sess-tc"));
        let initial = ToolCallView {
            id: "tc-1".into(),
            kind: "read".into(),
            verb_done: "Read".into(),
            verb_active: "Reading".into(),
            badge_glyph: "RS".into(),
            badge_role: "rust".into(),
            target: "/repo/src/lib.rs".into(),
            line_range: Some("L10-50".into()),
            added: 0,
            removed: 0,
            status: "running".into(),
            error_preview: None,
            raw_output: None,
            expanded: false,
        };
        tr.upsert_tool_call("a-1", initial, 100);

        let partial = ToolCallView {
            id: "tc-1".into(),
            status: "completed".into(),
            ..Default::default()
        };
        let merged = tr.upsert_tool_call("a-1", partial, 200);
        let tc = &merged.tool_calls[0];
        assert_eq!(tc.kind, "read");
        assert_eq!(tc.verb_done, "Read");
        assert_eq!(tc.verb_active, "Reading");
        assert_eq!(tc.badge_glyph, "RS");
        assert_eq!(tc.badge_role, "rust");
        assert_eq!(tc.target, "/repo/src/lib.rs");
        assert_eq!(tc.line_range.as_deref(), Some("L10-50"));
        assert_eq!(tc.status, "completed");

        // Partial 2-step read completion carrying raw_output must not leak file body.
        let partial_read_out = ToolCallView {
            id: "tc-1".into(),
            status: "completed".into(),
            raw_output: Some("SECRET_READ_CONTENT".into()),
            ..Default::default()
        };
        let merged_read_out = tr.upsert_tool_call("a-1", partial_read_out, 250);
        assert_eq!(merged_read_out.tool_calls[0].raw_output, None);

        // Fallback "execute" update with empty target also preserves initial identity.
        let fallback_exec = ToolCallView {
            id: "tc-1".into(),
            kind: "execute".into(),
            verb_done: "Ran".into(),
            verb_active: "Running".into(),
            badge_glyph: "·".into(),
            badge_role: "cmd".into(),
            status: "completed".into(),
            ..Default::default()
        };
        let merged_exec = tr.upsert_tool_call("a-1", fallback_exec, 260);
        assert_eq!(merged_exec.tool_calls[0].kind, "read");
        assert_eq!(merged_exec.tool_calls[0].verb_done, "Read");

        // Fallback run update with empty target also preserves initial identity.
        let fallback_patch = ToolCallView {
            id: "tc-1".into(),
            kind: "run".into(),
            verb_done: "Ran".into(),
            verb_active: "Running".into(),
            badge_glyph: "·".into(),
            badge_role: "cmd".into(),
            status: "failed".into(),
            error_preview: Some("permission denied".into()),
            ..Default::default()
        };
        let merged2 = tr.upsert_tool_call("a-1", fallback_patch, 300);
        let tc2 = &merged2.tool_calls[0];
        assert_eq!(tc2.kind, "read");
        assert_eq!(tc2.target, "/repo/src/lib.rs");
        assert_eq!(tc2.line_range.as_deref(), Some("L10-50"));
        assert_eq!(tc2.status, "failed");
        assert_eq!(tc2.error_preview.as_deref(), Some("permission denied"));

        // Fresh insert with empty fields receives fallback labels.
        let fresh = tr.upsert_tool_call(
            "a-1",
            ToolCallView {
                id: "tc-2".into(),
                status: "running".into(),
                ..Default::default()
            },
            350,
        );
        assert_eq!(fresh.tool_calls[1].kind, "run");
        assert_eq!(fresh.tool_calls[1].verb_done, "Ran");
        assert_eq!(fresh.tool_calls[1].verb_active, "Running");
    }

    #[test]
    fn turn_bounds_tolerate_compact_steered_and_error_turns_and_respect_epoch() {
        let mk_user = |id: &str, text: &str| ChatMessage {
            id: id.into(),
            role: MessageRole::User,
            text: text.into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        };
        let mk_asst = |id: &str, text: &str, thought: Option<&str>, with_tc: bool| ChatMessage {
            id: id.into(),
            role: MessageRole::Assistant,
            text: text.into(),
            thought: thought.map(str::to_string),
            created_at_ms: 2,
            tool_calls: if with_tc {
                vec![ToolCallView {
                    id: format!("tc-{id}"),
                    kind: "read".into(),
                    status: "completed".into(),
                    ..Default::default()
                }]
            } else {
                Vec::new()
            },
            is_recovered: false,
            telemetry: None,
        };

        // 3 completed turns -> (3, 3)
        let tr3 = SessionTranscript::from_messages(
            SessionId::from("s3"),
            vec![
                mk_user("u1", "one"),
                mk_asst("a1", "r1", None, false),
                mk_user("u2", "two"),
                mk_asst("a2", "r2", None, false),
                mk_user("u3", "three"),
                mk_asst("a3", "r3", None, false),
            ],
        );
        assert_eq!(tr3.expected_acp_user_turn_bounds(), (3, 3));

        // sess-292 pattern: empty steered, thought+tool steered, /compact, 3 completed -> (3, 7)
        let mut tr_292 = SessionTranscript::from_messages(
            SessionId::from("s292"),
            vec![
                mk_user("u1", "ask1"),
                mk_asst("a1", "", None, false),
                mk_user("u2", "ask2"),
                mk_asst("a2", "", Some("thinking"), true),
                mk_user("u3", "ask3"),
                mk_asst("a3", "", Some("thinking"), true),
                mk_user("u4", "what is this?"),
                mk_asst("a4", "answer 4", None, false),
                mk_user("u5", "continue"),
                mk_asst("a5", "answer 5", None, false),
                mk_user("u6", "/compact"),
                mk_asst("a6", "", None, false),
                mk_user("u7", "commit"),
                mk_asst("a7", "committed", None, false),
            ],
        );
        assert_eq!(tr_292.expected_acp_user_turn_bounds(), (3, 7));

        // Failed worker errors and quota pauses are excluded from min.
        let tr_err = SessionTranscript::from_messages(
            SessionId::from("serr"),
            vec![
                mk_user("u1", "ok"),
                mk_asst("a1", "done", None, false),
                mk_user("u2", "boom"),
                mk_asst("a2", "ACP worker error: timeout", Some("partial"), true),
                mk_user("u3", "paused"),
                mk_asst(
                    "a3",
                    "[Quota exhausted (0%) — paused; auto-resuming at 03:00]",
                    None,
                    false,
                ),
            ],
        );
        assert_eq!(tr_err.expected_acp_user_turn_bounds(), (1, 3));

        // Only thought/tool real activity yields min = 1 (not 0).
        let tr_act = SessionTranscript::from_messages(
            SessionId::from("sact"),
            vec![
                mk_user("u1", "started"),
                mk_asst("a1", "", Some("thinking"), true),
            ],
        );
        assert_eq!(tr_act.expected_acp_user_turn_bounds(), (1, 1));

        // Epoch anchor slices from fallback message forward, and is_empty() stays false.
        tr_292.acp_epoch_msg_id = Some("u6".into());
        assert!(!tr_292.to_persisted_turn_state().is_empty());
        assert_eq!(tr_292.expected_acp_user_turn_bounds(), (1, 2));

        tr_292.acp_epoch_msg_id = Some(PENDING_ACP_EPOCH_SENTINEL.into());
        assert_eq!(tr_292.expected_acp_user_turn_bounds(), (0, 0));

        tr_292.acp_epoch_msg_id = Some("missing-popped".into());
        assert_eq!(tr_292.expected_acp_user_turn_bounds(), (0, 0));

        // Compact-only slice with summary text must stay (0, 1), never (1, 1).
        let tr_compact_only = SessionTranscript::from_messages(
            SessionId::from("scomp"),
            vec![
                mk_user("u1", "/compact"),
                mk_asst("a1", "Summary text", Some("thinking"), true),
            ],
        );
        assert_eq!(tr_compact_only.expected_acp_user_turn_bounds(), (0, 1));

        // Legacy acp_expected_user_turns skips /compact backward and keeps min <= legacy_k <= max.
        let mut tr_legacy = tr_292.clone();
        tr_legacy.acp_epoch_msg_id = None;
        tr_legacy.acp_expected_user_turns = Some(2);
        assert_eq!(tr_legacy.expected_acp_user_turn_bounds(), (2, 3));

        // needs_fallback_context alone marks PersistedTurnState non-empty.
        let mut st_fb = PersistedTurnState::default();
        assert!(st_fb.is_empty());
        st_fb.needs_fallback_context = true;
        assert!(!st_fb.is_empty());
    }
}
