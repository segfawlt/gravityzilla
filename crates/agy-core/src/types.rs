use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Idle,
    Working,
    WaitingInput,
    Aborted,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    Default,
    Auto,
    Plan,
}

impl PermissionMode {
    pub fn cycle_next(self) -> Self {
        match self {
            Self::Default => Self::Auto,
            Self::Auto => Self::Plan,
            Self::Plan => Self::Default,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Auto => "auto",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EffortLevel {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl EffortLevel {
    pub const ALL: [Self; 4] = [Self::Off, Self::Low, Self::Medium, Self::High];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn short_label(self, active: bool) -> &'static str {
        match (self, active) {
            (Self::Off, true) => "OFF",
            (Self::Off, false) => "off",
            (Self::Low, true) => "LOW",
            (Self::Low, false) => "low",
            (Self::Medium, true) => "MED",
            (Self::Medium, false) => "med",
            (Self::High, true) => "HIGH",
            (Self::High, false) => "high",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub family: String,
    pub supported_efforts: Vec<EffortLevel>,
    pub quota_group_key: Option<String>,
    pub leaving_soon: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedModelSwitch {
    pub model_id: String,
    pub desired_effort: EffortLevel,
    pub effective_effort: EffortLevel,
    pub expected_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GitSummary {
    pub branch: Option<String>,
    pub added: u32,
    pub modified: u32,
    pub is_auto_worktree: bool,
    pub worktree_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MarginSummary {
    pub topic: Option<String>,
    pub ask: Option<String>,
    pub take_label: Option<String>,
    pub take_ok: bool,
    pub outcome_label: Option<String>,
    pub diag_ok: bool,
    pub watchdog_ok: bool,
    pub used_counts: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: MessageRole,
    pub text: String,
    pub thought: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    Tool,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwTab {
    pub id: String,
    pub index: u32,
    pub model_name: String,
    pub messages: Vec<ChatMessage>,
    pub working: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub slot_number: usize,
    pub title: String,
    pub repo_group: String,
    pub cwd: String,
    pub parent_id: Option<String>,
    pub phase: SessionPhase,
    pub started_work_at_ms: Option<u64>,
    pub updated_at_ms: u64,
    pub message_count: usize,
    pub touched: bool,
    pub archived: bool,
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
    pub margin: MarginSummary,
    pub last_message_preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub messages: Vec<ChatMessage>,
    pub btw_tabs: Vec<BtwTab>,
    pub active_btw_tab: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSeverity {
    CriticalRed,
    WarningAmber,
    HealthyBlue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub window: String,
    pub remaining_pct: u8,
    pub reset_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub key: String,
    pub name: String,
    pub short_name: String,
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct QuotaSnapshot {
    pub groups: Vec<QuotaGroup>,
    pub fetched_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastSeverity {
    Info,
    Success,
    Warning,
    Error,
    ActionRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastAction {
    pub id: String,
    pub label: String,
    pub hotkey_hint: Option<String>,
    pub dialog_request_id: Option<String>,
    pub undo_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastRecord {
    pub id: String,
    pub dedupe_key: Option<String>,
    pub session_id: Option<String>,
    pub severity: ToastSeverity,
    pub title: String,
    pub body: String,
    pub progress_pct: Option<u8>,
    pub repeat_count: u32,
    pub actions: Vec<ToastAction>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToastEvent {
    Upsert { record: ToastRecord },
    Resolve { toast_id: String, by_action: Option<String> },
    Snapshot { active: Vec<ToastRecord>, inbox: Vec<ToastRecord> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogRequest {
    pub request_id: String,
    pub session_id: String,
    pub toast_id: String,
    pub title: String,
    pub prompt: String,
    pub options: Vec<String>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CasOutcome {
    Applied,
    Conflict,
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebChatImportEntry {
    pub id: String,
    pub title: String,
    pub model_hint: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum HubPayload {
    SessionUpsert { session: SessionSummary },
    SessionRemoved { session_id: String },
    MessageAppended { session_id: String, message: ChatMessage },
    TurnDelta { session_id: String, message_id: String, text_delta: String, thought_delta: Option<String> },
    BtwUpdated { session_id: String, tabs: Vec<BtwTab>, active_tab: Option<String> },
    Toast { event: ToastEvent },
    DialogRequested { dialog: DialogRequest },
    DialogResolved { request_id: String, choice: String },
    QuotaUpdated { quota: QuotaSnapshot },
    CatalogUpdated { models: Vec<ModelEntry>, pinned_model_ids: Vec<String> },
    SnapshotRequired { hub_epoch: u64, latest_seq: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubEnvelope {
    pub hub_epoch: u64,
    pub seq: u64,
    pub payload: HubPayload,
}

impl HubEnvelope {
    pub fn sse_id(&self) -> String {
        format!("{}:{}", self.hub_epoch, self.seq)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub hub_epoch: u64,
    pub snapshot_seq: u64,
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub models: Vec<ModelEntry>,
    pub pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub active_toasts: Vec<ToastRecord>,
    pub toast_inbox: Vec<ToastRecord>,
    pub pending_dialogs: Vec<DialogRequest>,
    pub web_chats: Vec<WebChatImportEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub cwd: String,
    pub title: Option<String>,
    pub auto_worktree_slug: Option<String>,
    pub parent_id: Option<String>,
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendPromptRequest {
    pub text: String,
    pub btw_tab_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateModelRequest {
    pub model_id: Option<String>,
    pub desired_effort: Option<EffortLevel>,
    pub mode: Option<PermissionMode>,
    pub toggle_lock: bool,
    pub toggle_pin_model_id: Option<String>,
    pub force_interrupt_expected_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionReplyRequest {
    pub action_id: String,
    pub undo_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogReplyRequest {
    pub choice: String,
}
