use crate::triage::{TriageBucket, TriageMeta};
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;

pub const MAX_VISIBLE_TOASTS: usize = 3;
pub const CANONICAL_USED_CATEGORIES: [&str; 7] = [
    "files",
    "memory",
    "learnings",
    "skills",
    "shell",
    "web",
    "agents",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl SessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for SessionId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl From<String> for SessionId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SessionId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LifecycleState {
    Active {
        #[serde(default)]
        slot_number: Option<u16>,
        #[serde(default)]
        parked: bool,
    },
    Archived {
        archived_at_ms: u64,
        #[serde(default)]
        parked_before_archive: bool,
    },
}

impl Default for LifecycleState {
    fn default() -> Self {
        Self::Active {
            slot_number: None,
            parked: false,
        }
    }
}

impl LifecycleState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn is_archived(&self) -> bool {
        matches!(self, Self::Archived { .. })
    }

    pub fn slot_number(&self) -> Option<u16> {
        match self {
            Self::Active { slot_number, .. } => *slot_number,
            Self::Archived { .. } => None,
        }
    }

    pub fn is_parked(&self) -> bool {
        match self {
            Self::Active { parked, .. } => *parked,
            Self::Archived { .. } => false,
        }
    }
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_name: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pstack_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pstack_playbook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_user_step: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_user_steps: Vec<u64>,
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
            pstack_mode: None,
            pstack_playbook: None,
            turn_output_tokens: None,
            turn_user_step: None,
            recent_user_steps: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginPreview {
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub stance: Option<String>,
    #[serde(default)]
    pub take_label: Option<String>,
    #[serde(default = "default_true")]
    pub take_ok: bool,
    #[serde(default)]
    pub outcome_label: Option<String>,
    #[serde(default)]
    pub outcome_kind: Option<String>,
    #[serde(default)]
    pub steps_done: u16,
    #[serde(default)]
    pub steps_total: u16,
    #[serde(default = "default_true")]
    pub diag_ok: bool,
    #[serde(default)]
    pub diag_errors: u32,
    #[serde(default = "default_true")]
    pub watchdog_ok: bool,
}

impl Default for MarginPreview {
    fn default() -> Self {
        Self {
            goal: None,
            stance: None,
            take_label: None,
            take_ok: true,
            outcome_label: None,
            outcome_kind: None,
            steps_done: 0,
            steps_total: 0,
            diag_ok: true,
            diag_errors: 0,
            watchdog_ok: true,
        }
    }
}

fn non_empty_trimmed(opt: &Option<String>) -> Option<String> {
    opt.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl MarginSummary {
    pub fn to_preview(&self) -> MarginPreview {
        let goal = non_empty_trimmed(&self.wants)
            .or_else(|| non_empty_trimmed(&self.ask))
            .or_else(|| non_empty_trimmed(&self.topic));
        let stance = self
            .take
            .as_ref()
            .map(|t| t.stance.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let take_label = non_empty_trimmed(&self.take_label).or_else(|| {
            self.take
                .as_ref()
                .map(|t| t.label.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let outcome_label = non_empty_trimmed(&self.outcome_label).or_else(|| {
            self.outcome
                .as_ref()
                .map(|o| o.label.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let outcome_kind = self
            .outcome
            .as_ref()
            .map(|o| o.kind.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let steps_total = u16::try_from(self.steps.len()).unwrap_or(u16::MAX);
        let steps_done = u16::try_from(
            self.steps
                .iter()
                .filter(|st| {
                    st.status.eq_ignore_ascii_case("done")
                        || st.status.eq_ignore_ascii_case("completed")
                })
                .count(),
        )
        .unwrap_or(u16::MAX);
        let item_errors = u32::try_from(self.diag_items.len()).unwrap_or(u32::MAX);
        let diag_errors = self.diag_errors.max(item_errors);

        MarginPreview {
            goal,
            stance,
            take_label,
            take_ok: self.take_ok,
            outcome_label,
            outcome_kind,
            steps_done,
            steps_total,
            diag_ok: self.diag_ok && diag_errors == 0,
            diag_errors,
            watchdog_ok: self.watchdog_ok,
        }
    }
}

impl From<&MarginSummary> for MarginPreview {
    fn from(summary: &MarginSummary) -> Self {
        summary.to_preview()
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

impl ToolCallView {
    pub fn with_fallbacks(mut self) -> Self {
        if self.kind.is_empty() {
            self.kind = "run".into();
        }
        if self.verb_done.is_empty() {
            self.verb_done = "Ran".into();
        }
        if self.verb_active.is_empty() {
            self.verb_active = "Running".into();
        }
        if self.badge_glyph.is_empty() {
            self.badge_glyph = "·".into();
        }
        if self.badge_role.is_empty() {
            self.badge_role = "cmd".into();
        }
        self
    }

    pub fn merge_update(&mut self, patch: ToolCallView) {
        let patch_lacks_identity = patch.kind.is_empty()
            || (patch.target.is_empty()
                && matches!(patch.kind.as_str(), "run" | "execute")
                && !self.target.is_empty());
        if !patch_lacks_identity {
            if !patch.kind.is_empty() {
                self.kind = patch.kind;
            }
            if !patch.verb_done.is_empty() {
                self.verb_done = patch.verb_done;
            }
            if !patch.verb_active.is_empty() {
                self.verb_active = patch.verb_active;
            }
        }
        if !patch.badge_glyph.is_empty()
            && (self.badge_glyph.is_empty() || self.badge_glyph == "·" || patch.badge_glyph != "·")
        {
            self.badge_glyph = patch.badge_glyph;
            self.badge_role = patch.badge_role;
        }
        if !patch.target.is_empty() {
            self.target = patch.target;
        }
        if patch.line_range.is_some() {
            self.line_range = patch.line_range;
        }
        if patch.added > 0 || patch.removed > 0 {
            self.added = patch.added;
            self.removed = patch.removed;
        }
        if !patch.status.is_empty() {
            self.status = patch.status;
        }
        if patch.error_preview.is_some() {
            self.error_preview = patch.error_preview;
        }
        let is_err = self.status.eq_ignore_ascii_case("failed")
            || self.status.eq_ignore_ascii_case("error");
        let is_read = self.kind.eq_ignore_ascii_case("read");
        if patch.raw_output.is_some() && (!is_read || is_err) {
            self.raw_output = patch.raw_output;
        }
        self.expanded |= patch.expanded;
    }

    pub fn is_housekeeping(&self) -> bool {
        let target_lc = self.target.trim().to_ascii_lowercase();
        let stripped_target = target_lc
            .strip_prefix("mcp tool ")
            .unwrap_or(target_lc.as_str())
            .trim();
        let kind_lc = self.kind.trim().to_ascii_lowercase();
        let is_file_mutation = matches!(kind_lc.as_str(), "read" | "edit" | "delete" | "move");
        let is_margin_name = |name: &str| {
            name.starts_with("margin")
                || name.contains("margin_intent")
                || name.contains("margin_overview")
        };
        let is_exact_coord_tool = |name: &str| {
            matches!(
                name,
                "update_steps" | "update_focus" | "swarm_wait" | "read_board" | "post_message"
            )
        };
        is_margin_name(stripped_target)
            || is_margin_name(&kind_lc)
            || (!is_file_mutation
                && (is_exact_coord_tool(stripped_target) || is_exact_coord_tool(&kind_lc)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TurnTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
}

impl TurnTelemetry {
    pub fn is_empty(&self) -> bool {
        self.duration_ms.is_none() && self.output_tokens.is_none() && self.model_name.is_none()
    }

    pub fn merge_from(&mut self, incoming: TurnTelemetry) {
        if incoming.duration_ms.is_some() {
            self.duration_ms = incoming.duration_ms;
        }
        match (self.output_tokens, incoming.output_tokens) {
            (Some(cur), Some(inc)) => self.output_tokens = Some(cur.max(inc)),
            (None, Some(inc)) => self.output_tokens = Some(inc),
            _ => {}
        }
        if incoming
            .model_name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            self.model_name = incoming.model_name;
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TurnTelemetry>,
}

pub fn is_compact_prompt_text(raw: &str) -> bool {
    let t = raw.trim();
    t == "/compact"
        || t.strip_prefix("/compact")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertedPromptSummary {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub raw_text: String,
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
    #[serde(default)]
    pub queued_prompts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionSummaryLite {
    pub id: SessionId,
    #[serde(default)]
    pub rev: u64,
    pub title: String,
    pub repo_group: String,
    pub cwd: String,
    #[serde(default)]
    pub parent_id: Option<SessionId>,
    #[serde(default)]
    pub lifecycle: LifecycleState,
    #[serde(default)]
    pub phase: SessionPhase,
    #[serde(default)]
    pub triage: TriageMeta,
    #[serde(default)]
    pub bucket: Option<TriageBucket>,
    #[serde(default)]
    pub organizer_triage: bool,
    #[serde(default)]
    pub started_work_at_ms: Option<u64>,
    #[serde(default)]
    pub accumulated_work_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_turn_output_tokens: Option<u64>,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub touched: bool,
    #[serde(default)]
    pub last_completed_turn_seq: u64,
    #[serde(default)]
    pub last_read_seq: u64,
    #[serde(default)]
    pub unread_done: bool,
    #[serde(default)]
    pub has_pending_prompt: bool,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub desired_effort: EffortLevel,
    #[serde(default)]
    pub effective_effort: EffortLevel,
    #[serde(default)]
    pub mode: PermissionMode,
    #[serde(default)]
    pub model_locked_by: Option<String>,
    #[serde(default)]
    pub queued_switch: Option<QueuedModelSwitch>,
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default)]
    pub max_context_tokens: u64,
    #[serde(default)]
    pub git: GitSummary,
    #[serde(default)]
    pub margin_preview: MarginPreview,
    #[serde(default)]
    pub last_message_preview: Option<String>,
    #[serde(default)]
    pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_slug: Option<String>,
    #[serde(default)]
    pub acp_session_id: Option<String>,
    #[serde(default)]
    pub bg_tasks: Vec<BgTaskInfo>,
    #[serde(default)]
    pub queued_prompts: Vec<String>,
    #[serde(default)]
    pub post_compact_stale: bool,
    #[serde(default)]
    pub gw_status: Option<GeminiWebStatus>,
    #[serde(default)]
    pub busy_step: Option<String>,
    #[serde(default)]
    pub reverted_turn_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_through_msg_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_resume_at_ms: Option<u64>,
    #[serde(default)]
    pub poteto_mode: bool,
}

impl SessionSummaryLite {
    pub fn effective_provider_slug(&self) -> &str {
        self.provider_slug
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.provider.slug())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetailEnvelope {
    pub hub_epoch: u64,
    pub snapshot_seq: u64,
    pub summary: SessionSummaryLite,
    pub messages: Vec<ChatMessage>,
    pub btw_tabs: Vec<BtwTab>,
    pub active_btw_tab: Option<String>,
    #[serde(default)]
    pub full_margin: MarginSummary,
    #[serde(default)]
    pub has_older: bool,
    #[serde(default)]
    pub total_messages: usize,
    #[serde(default)]
    pub reverted_prompts: Vec<RevertedPromptSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_through_msg_id: Option<String>,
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
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<u32>,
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

pub fn matches_simple_pattern(input: &str, pattern: &str) -> bool {
    match pattern {
        "^[0-9]+$" | r"^\d+$" => !input.is_empty() && input.chars().all(|c| c.is_ascii_digit()),
        "^[a-zA-Z0-9_-]+$" => {
            !input.is_empty()
                && input
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }
        "^[a-zA-Z0-9_.-]+$" => {
            !input.is_empty()
                && input
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        }
        _ => !input.chars().any(char::is_control),
    }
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

    #[test]
    fn margin_summary_to_preview_projects_fields() {
        let m = MarginSummary {
            topic: Some("fallback topic".into()),
            ask: Some("ask text".into()),
            wants: Some("ship protocol".into()),
            take: Some(MarginTake {
                stance: "concern".into(),
                label: "check lock".into(),
                why: Some("mutex order".into()),
            }),
            take_ok: false,
            outcome: Some(MarginOutcome {
                kind: "done".into(),
                mark: "✓".into(),
                label: "verified".into(),
                summary: None,
                has_follow_up_pause: false,
            }),
            steps: vec![
                PlanStep {
                    text: "a".into(),
                    status: "done".into(),
                },
                PlanStep {
                    text: "b".into(),
                    status: "completed".into(),
                },
                PlanStep {
                    text: "c".into(),
                    status: "pending".into(),
                },
            ],
            diag_items: vec![DiagAlert {
                file: "lib.rs".into(),
                summary: "err".into(),
            }],
            watchdog_ok: false,
            ..Default::default()
        };

        let preview = m.to_preview();
        assert_eq!(preview.goal.as_deref(), Some("ship protocol"));
        assert_eq!(preview.stance.as_deref(), Some("concern"));
        assert_eq!(preview.take_label.as_deref(), Some("check lock"));
        assert!(!preview.take_ok);
        assert_eq!(preview.outcome_label.as_deref(), Some("verified"));
        assert_eq!(preview.outcome_kind.as_deref(), Some("done"));
        assert_eq!(preview.steps_done, 2);
        assert_eq!(preview.steps_total, 3);
        assert!(!preview.diag_ok);
        assert_eq!(preview.diag_errors, 1);
        assert!(!preview.watchdog_ok);
        assert_eq!(MarginPreview::from(&m), preview);
        assert_eq!(MarginSummary::default().to_preview(), MarginPreview::default());

        let diag_failed_only = MarginSummary {
            diag_ok: false,
            diag_errors: 0,
            diag_items: Vec::new(),
            ..Default::default()
        };
        let diag_failed_preview = diag_failed_only.to_preview();
        assert!(!diag_failed_preview.diag_ok);
        assert_eq!(diag_failed_preview.diag_errors, 0);

        let blank_kind = MarginSummary {
            outcome: Some(MarginOutcome {
                kind: "   ".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(blank_kind.to_preview().outcome_kind, None);

        let legacy_json = r#"{"goal":"g","take_ok":true,"steps_done":0,"steps_total":0,"diag_errors":0,"watchdog_ok":true}"#;
        let legacy: MarginPreview = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.outcome_kind, None);
        assert!(legacy.diag_ok);

        let ms_default = MarginSummary::default();
        assert_eq!(ms_default.pstack_mode, None);
        assert_eq!(ms_default.pstack_playbook, None);
        let ms_json = serde_json::to_string(&ms_default).unwrap();
        assert!(!ms_json.contains("pstack_mode"));
        assert!(!ms_json.contains("pstack_playbook"));
        let ms_pstack = MarginSummary {
            pstack_mode: Some("session".into()),
            pstack_playbook: Some("bug-fix".into()),
            ..Default::default()
        };
        let ms_pstack_json = serde_json::to_string(&ms_pstack).unwrap();
        assert_eq!(
            serde_json::from_str::<MarginSummary>(&ms_pstack_json).unwrap(),
            ms_pstack
        );
    }

    #[test]
    fn lifecycle_state_serde_tag_and_helpers() {
        let active = LifecycleState::Active {
            slot_number: Some(4),
            parked: true,
        };
        assert!(active.is_active());
        assert!(!active.is_archived());
        assert_eq!(active.slot_number(), Some(4));
        assert!(active.is_parked());
        let json = serde_json::to_string(&active).unwrap();
        assert!(json.contains(r#""kind":"active""#));
        assert_eq!(serde_json::from_str::<LifecycleState>(&json).unwrap(), active);

        let archived = LifecycleState::Archived {
            archived_at_ms: 9_000,
            parked_before_archive: true,
        };
        assert!(!archived.is_active());
        assert!(archived.is_archived());
        assert_eq!(archived.slot_number(), None);
        assert!(!archived.is_parked());
    }

    #[test]
    fn turn_telemetry_serde_compat_merge_and_housekeeping() {
        let legacy_json = r#"{"id":"m1","role":"assistant","text":"ok","thought":null,"created_at_ms":42}"#;
        let legacy: ChatMessage = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.telemetry, None);
        let re_json = serde_json::to_string(&legacy).unwrap();
        assert!(!re_json.contains("telemetry"));

        let mut base = TurnTelemetry {
            duration_ms: Some(1_200),
            output_tokens: Some(400),
            model_name: Some("Model A".into()),
        };
        base.merge_from(TurnTelemetry {
            duration_ms: None,
            output_tokens: Some(250),
            model_name: Some("  ".into()),
        });
        assert_eq!(base.duration_ms, Some(1_200));
        assert_eq!(base.output_tokens, Some(400));
        assert_eq!(base.model_name.as_deref(), Some("Model A"));

        base.merge_from(TurnTelemetry {
            duration_ms: Some(1_800),
            output_tokens: Some(650),
            model_name: Some("Model B".into()),
        });
        assert_eq!(base.duration_ms, Some(1_800));
        assert_eq!(base.output_tokens, Some(650));
        assert_eq!(base.model_name.as_deref(), Some("Model B"));

        let hk_mcp = ToolCallView {
            kind: "mcp".into(),
            target: "MCP Tool margin_intent".into(),
            ..Default::default()
        };
        assert!(hk_mcp.is_housekeeping());
        let hk_steps = ToolCallView {
            kind: "other".into(),
            target: "update_steps".into(),
            ..Default::default()
        };
        assert!(hk_steps.is_housekeeping());
        let real_tool = ToolCallView {
            kind: "read".into(),
            target: "crates/agy-tui/src/ui/chat_pane.rs".into(),
            ..Default::default()
        };
        assert!(!real_tool.is_housekeeping());
    }
}
