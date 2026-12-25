use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    #[default]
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

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum EffortLevel {
    Off,
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

impl EffortLevel {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse_lossy(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "minimal" | "min" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "xh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn short_label(self, active: bool) -> &'static str {
        match (self, active) {
            (Self::Off, true) => "OFF",
            (Self::Off, false) => "off",
            (Self::Minimal, true) => "MIN",
            (Self::Minimal, false) => "min",
            (Self::Low, true) => "LOW",
            (Self::Low, false) => "low",
            (Self::Medium, true) => "MED",
            (Self::Medium, false) => "med",
            (Self::High, true) => "HIGH",
            (Self::High, false) => "high",
            (Self::Xhigh, true) => "XHIGH",
            (Self::Xhigh, false) => "xhigh",
            (Self::Max, true) => "MAX",
            (Self::Max, false) => "max",
        }
    }

    pub fn pill_label(self, compact: bool) -> &'static str {
        if !compact {
            return self.as_str();
        }
        match self {
            Self::Off => "off",
            Self::Minimal => "min",
            Self::Low => "low",
            Self::Medium => "med",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum ProviderSourceKind {
    #[serde(rename = "extension")]
    Extension,
    #[serde(rename = "models.json")]
    ModelsJson,
    #[serde(rename = "auth")]
    Auth,
    #[serde(rename = "env")]
    Env,
    #[serde(rename = "runtime")]
    Runtime,
    #[default]
    #[serde(rename = "built-in")]
    BuiltIn,
}

impl ProviderSourceKind {
    pub fn rank(self) -> u8 {
        match self {
            Self::Extension => 0,
            Self::ModelsJson => 1,
            Self::Auth => 2,
            Self::Env => 3,
            Self::Runtime => 4,
            Self::BuiltIn => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    AntigravityAcp,
    GeminiWebTasks,
    #[serde(other)]
    External,
}

impl ProviderKind {
    pub fn slug(self) -> &'static str {
        match self {
            Self::AntigravityAcp => "antigravity",
            Self::GeminiWebTasks => "gemini-web",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    #[default]
    ImmediateOrQueue,
    SteerInterrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentPayload {
    pub filename: String,
    pub mime_type: String,
    pub base64_data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub family: String,
    #[serde(default)]
    pub supported_efforts: Vec<EffortLevel>,
    pub quota_group_key: Option<String>,
    #[serde(default)]
    pub leaving_soon: bool,
    #[serde(default)]
    pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_slug: Option<String>,
    #[serde(default)]
    pub provider_source: ProviderSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<EffortLevel>,
}

impl ModelEntry {
    pub fn provider_slug(&self) -> &str {
        self.provider_slug
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.provider.slug())
    }

    pub fn canonical_key(&self) -> String {
        format!("{}/{}", self.provider_slug(), self.id)
    }

    pub fn has_reasoning(&self) -> bool {
        !self.supported_efforts.is_empty()
    }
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
pub struct PlanStep {
    pub text: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MarginTake {
    pub stance: String,
    pub label: String,
    pub why: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MarginOutcome {
    pub kind: String,
    pub mark: String,
    pub label: String,
    pub summary: Option<String>,
    pub has_follow_up_pause: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UsedItem {
    pub name: String,
    pub paste_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UsedCategory {
    pub count: u32,
    pub agent_count: u32,
    pub items: Vec<UsedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DiagAlert {
    pub file: String,
    pub summary: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginSummary {
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub take_label: Option<String>,
    #[serde(default = "default_true")]
    pub take_ok: bool,
    #[serde(default)]
    pub outcome_label: Option<String>,
    #[serde(default = "default_true")]
    pub diag_ok: bool,
    #[serde(default = "default_true")]
    pub watchdog_ok: bool,
    #[serde(default)]
    pub used_counts: BTreeMap<String, u32>,
    #[serde(default)]
    pub sess_summary: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub wants: Option<String>,
    #[serde(default)]
    pub take: Option<MarginTake>,
    #[serde(default)]
    pub steps: Vec<PlanStep>,
    #[serde(default)]
    pub outcome: Option<MarginOutcome>,
    #[serde(default)]
    pub used_details: BTreeMap<String, UsedCategory>,
    #[serde(default)]
    pub diag_enabled: bool,
    #[serde(default)]
    pub diag_errors: u32,
    #[serde(default)]
    pub diag_items: Vec<DiagAlert>,
    #[serde(default)]
    pub watchdog_enabled: bool,
    #[serde(default)]
    pub watchdog_status: Option<String>,
    #[serde(default)]
    pub watchdog_alert: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub last_step_at_ms: Option<u64>,
    #[serde(default)]
    pub playwright_enabled: bool,
    #[serde(default)]
    pub used_new_items: BTreeMap<String, Vec<String>>,
}

impl Default for MarginSummary {
    fn default() -> Self {
        Self {
            topic: None,
            ask: None,
            take_label: None,
            take_ok: true,
            outcome_label: None,
            diag_ok: true,
            watchdog_ok: true,
            used_counts: BTreeMap::new(),
            sess_summary: None,
            topics: Vec::new(),
            wants: None,
            take: None,
            steps: Vec::new(),
            outcome: None,
            used_details: BTreeMap::new(),
            diag_enabled: false,
            diag_errors: 0,
            diag_items: Vec::new(),
            watchdog_enabled: false,
            watchdog_status: None,
            watchdog_alert: None,
            elapsed_ms: None,
            last_step_at_ms: None,
            playwright_enabled: false,
            used_new_items: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolCallView {
    pub id: String,
    pub kind: String,
    pub verb_done: String,
    pub verb_active: String,
    pub badge_glyph: String,
    pub badge_role: String,
    pub target: String,
    pub line_range: Option<String>,
    pub added: u32,
    pub removed: u32,
    pub status: String,
    pub error_preview: Option<String>,
    pub raw_output: Option<String>,
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: MessageRole,
    pub text: String,
    pub thought: Option<String>,
    pub created_at_ms: u64,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallView>,
    #[serde(default)]
    pub is_recovered: bool,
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
    #[serde(default)]
    pub queued_prompts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BgTaskInfo {
    pub id: String,
    pub description: String,
    pub running: bool,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SubagentStatus {
    pub cid: String,
    pub title: String,
    pub running: bool,
    pub done: bool,
    pub steps_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GeminiWebStatus {
    pub phase: String,
    pub subagents_running: u32,
    pub subagents_total: u32,
    pub steps_count: u32,
    pub subagents: Vec<SubagentStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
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
    #[serde(default)]
    pub provider: ProviderKind,
    #[serde(default)]
    pub acp_session_id: Option<String>,
    #[serde(default)]
    pub bg_tasks: Vec<BgTaskInfo>,
    #[serde(default)]
    pub queued_prompts: Vec<String>,
    #[serde(default)]
    pub unread_done: bool,
    #[serde(default)]
    pub post_compact_stale: bool,
    #[serde(default)]
    pub gw_status: Option<GeminiWebStatus>,
    #[serde(default)]
    pub busy_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_slug: Option<String>,
}

impl SessionSummary {
    pub fn effective_provider_slug(&self) -> &str {
        self.provider_slug
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.provider.slug())
    }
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
    #[serde(default)]
    pub disabled: bool,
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
pub enum ElicitFieldKind {
    Text {
        max_len: Option<usize>,
        pattern: Option<String>,
    },
    Number,
    Boolean,
    Enum {
        options: Vec<String>,
        multi: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitField {
    pub name: String,
    pub label: String,
    pub required: bool,
    pub kind: ElicitFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationRequest {
    pub request_id: String,
    pub session_id: String,
    pub toast_id: String,
    pub is_url: bool,
    pub title: String,
    pub message: String,
    pub url: Option<String>,
    pub fields: Vec<ElicitField>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationReplyAction {
    Accept,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationReplyRequest {
    pub action: ElicitationReplyAction,
    #[serde(default)]
    pub values: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameSessionRequest {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BtwActionRequest {
    NewTab { model_id: Option<String> },
    CloseTab { tab_id: String },
    SelectTab { tab_id: String },
    ClearTab { tab_id: String },
    PromoteTab { tab_id: String },
    SummarizeTab { tab_id: String },
    AbortTab { tab_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwActionResponse {
    pub tabs: Vec<BtwTab>,
    pub active_tab: Option<String>,
    pub promoted_session: Option<SessionSummary>,
    pub summary_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorkspaceActionRequest {
    Save { name: Option<String> },
    Restore { name: Option<String> },
    Clear,
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceActionResponse {
    pub saved_sessions: usize,
    pub active_name: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWebChatRequest {
    pub cid: String,
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AgyCommandRequest {
    ListSavedSessions { cwd: String },
    LoadSavedSession { acp_session_id: String, cwd: String },
    AuthStatus,
    Logout,
    GwReload,
    GwSave,
    MemoryStatus,
    MemorySync,
    RefreshQuota,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAcpSessionEntry {
    pub acp_session_id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyCommandResponse {
    pub message: String,
    pub auth_methods: Vec<String>,
    pub saved_sessions: Vec<SavedAcpSessionEntry>,
    pub loaded_session: Option<SessionSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "snake_case")]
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
    ConfigUpdated { config: crate::pi_config::PiAgyConfig },
    ElicitationRequested { elicitation: ElicitationRequest },
    ElicitationResolved { request_id: String, action: ElicitationReplyAction },
    CommandsUpdated { commands: Vec<String> },
    WebChatsUpdated { web_chats: Vec<WebChatImportEntry> },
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
    #[serde(default)]
    pub config: crate::pi_config::PiAgyConfig,
    #[serde(default)]
    pub pending_elicitations: Vec<ElicitationRequest>,
    #[serde(default)]
    pub available_commands: Vec<String>,
    #[serde(default)]
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub cwd: String,
    pub title: Option<String>,
    pub auto_worktree_slug: Option<String>,
    pub parent_id: Option<String>,
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SendPromptRequest {
    pub text: String,
    #[serde(default)]
    pub btw_tab_id: Option<String>,
    #[serde(default)]
    pub delivery: PromptDelivery,
    #[serde(default)]
    pub attachments: Vec<AttachmentPayload>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_slug_and_canonical_key() {
        let acp = ModelEntry {
            id: "gemini-2.5-pro".to_string(),
            provider: ProviderKind::AntigravityAcp,
            ..Default::default()
        };
        assert_eq!(acp.provider_slug(), "antigravity");
        assert_eq!(acp.canonical_key(), "antigravity/gemini-2.5-pro");

        let gw = ModelEntry {
            id: "carbon:tasks".to_string(),
            provider: ProviderKind::GeminiWebTasks,
            ..Default::default()
        };
        assert_eq!(gw.provider_slug(), "gemini-web");
        assert_eq!(gw.canonical_key(), "gemini-web/carbon:tasks");
    }
}
