use crate::config_dto::PublicRuntimeConfig;
use crate::session::{
    AttachmentPayload, BtwTab, ChatMessage, DialogRequest, EffortLevel, ElicitationReplyAction,
    ElicitationRequest, MarginSummary, ModelEntry, PermissionMode, PlanStep, PromptDelivery,
    QuotaSnapshot, RevertedPromptSummary, SessionId, SessionPhase, SessionSummaryLite, ToastEvent,
    ToastRecord, ToolCallView, WebChatImportEntry,
};
use crate::triage::{BoardDisposition, TriageBucket};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSessionView {
    pub id: SessionId,
    pub acp_session_id: Option<String>,
    pub is_self: bool,
    pub title: String,
    pub repo_group: String,
    pub cwd: String,
    pub phase: SessionPhase,
    pub bucket: Option<TriageBucket>,
    pub triage_rev: u64,
    pub parked: bool,
    pub cluster: Option<String>,
    #[serde(default)]
    pub waiting_on: BTreeSet<SessionId>,
    #[serde(default)]
    pub heavy_next: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<BoardDisposition>,
    pub git_branch: Option<String>,
    #[serde(default)]
    pub dirty_files: Vec<String>,
    pub margin_goal: Option<String>,
    pub margin_stance: Option<String>,
    pub margin_take_why: Option<String>,
    #[serde(default)]
    pub margin_steps: Vec<PlanStep>,
    pub margin_outcome: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalRunAnchor {
    pub version: u8,
    pub provider_chat_id: String,
    pub request_id: Option<String>,
    pub turn_index: u32,
    pub started_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderSourceDto {
    Current,
    Session,
    ProjectRoot,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderCandidateDto {
    pub cwd: String,
    pub display_path: String,
    pub name: String,
    pub source: FolderSourceDto,
    pub session_count: usize,
    pub last_modified_ms: u64,
    #[serde(default)]
    pub recent_titles: Vec<String>,
    #[serde(default)]
    pub markers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseDirEntryDto {
    pub path: String,
    pub display_path: String,
    pub name: String,
    #[serde(default)]
    pub is_symlink: bool,
    #[serde(default)]
    pub session_count: usize,
    #[serde(default)]
    pub last_modified_ms: u64,
    #[serde(default)]
    pub recent_titles: Vec<String>,
    #[serde(default)]
    pub markers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseDirPreviewDto {
    pub path: String,
    pub display_path: String,
    pub name: String,
    pub readable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub child_dirs: Vec<String>,
    #[serde(default)]
    pub child_total: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub session_count: usize,
    #[serde(default)]
    pub last_modified_ms: u64,
    #[serde(default)]
    pub recent_titles: Vec<String>,
    #[serde(default)]
    pub markers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseFoldersResponse {
    pub current_dir: String,
    pub display_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_dir: Option<String>,
    pub readable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub parent_entries: Vec<BrowseDirEntryDto>,
    #[serde(default)]
    pub entries: Vec<BrowseDirEntryDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<BrowseDirPreviewDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFolderInput {
    pub path_query: String,
    pub worktree_slug: Option<String>,
}

pub fn is_valid_worktree_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.chars().any(|c| c.is_whitespace() || c.is_control())
        && !slug.contains('/')
        && !slug.contains('\\')
        && !slug.contains("..")
}

pub fn parse_folder_input(raw: &str) -> ParsedFolderInput {
    let trimmed_end = raw.trim_end();
    if let Some((before_last, last_tok)) = trimmed_end.rsplit_once(char::is_whitespace) {
        if let Some(slug) = last_tok.strip_prefix('@')
            && is_valid_worktree_slug(slug)
        {
            return ParsedFolderInput {
                path_query: before_last.trim().to_string(),
                worktree_slug: Some(slug.to_string()),
            };
        }

        let before_trimmed = before_last.trim_end();
        if is_valid_worktree_slug(last_tok)
            && let Some((path_part, flag)) = before_trimmed.rsplit_once(char::is_whitespace)
            && flag == "-w"
        {
            return ParsedFolderInput {
                path_query: path_part.trim().to_string(),
                worktree_slug: Some(last_tok.to_string()),
            };
        }
    }

    ParsedFolderInput {
        path_query: raw.trim().to_string(),
        worktree_slug: None,
    }
}

pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp),
            },
            other => out.push(other),
        }
    }

    if out.as_os_str().is_empty() && !path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn format_display_path(cwd: &str, home: Option<&Path>) -> String {
    let Some(h) = home else {
        return cwd.to_string();
    };
    if cwd.is_empty() || h.as_os_str().is_empty() {
        return cwd.to_string();
    }

    let p = Path::new(cwd);
    if let Ok(rel) = p.strip_prefix(h) {
        return if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        };
    }

    let norm_p = normalize_lexical_path(p);
    let norm_h = normalize_lexical_path(h);
    if let Ok(rel) = norm_p.strip_prefix(&norm_h) {
        return if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        };
    }

    cwd.to_string()
}

pub fn expand_folder_query_path(
    path_query: &str,
    current_cwd: &str,
    home: Option<&Path>,
) -> PathBuf {
    if path_query == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(current_cwd));
    }
    if let Some(rest) = path_query.strip_prefix("~/") {
        return match home {
            Some(h) => h.join(rest),
            None => Path::new(current_cwd).join(path_query),
        };
    }
    let p = Path::new(path_query);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(current_cwd).join(path_query)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLaunchCwdRequest {
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchCwdAction {
    KeepBootstrap,
    ActivateExisting(String),
    CreateIn {
        cwd: String,
        archive_idle_home_id: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub cwd: String,
    pub title: Option<String>,
    pub auto_worktree_slug: Option<String>,
    pub parent_id: Option<String>,
    pub model_id: Option<String>,
    #[serde(default)]
    pub organizer_triage: bool,
    #[serde(default)]
    pub desired_effort: Option<EffortLevel>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub initial_prompt: Option<SendPromptRequest>,
    #[serde(default)]
    pub poteto_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameSessionRequest {
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkReadRequest {
    pub up_to_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SendPromptRequest {
    #[serde(default)]
    pub client_msg_id: String,
    pub text: String,
    #[serde(default)]
    pub delivery: PromptDelivery,
    #[serde(default)]
    pub attachments: Vec<AttachmentPayload>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PatchSessionModelRequest {
    #[serde(default)]
    pub expected_rev: Option<u64>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub desired_effort: Option<EffortLevel>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub locked: Option<bool>,
    #[serde(default)]
    pub force_interrupt_expected_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poteto_mode: Option<bool>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchTriageRequest {
    pub expected_triage_rev: u64,
    #[serde(default)]
    pub parked: Option<bool>,
    /// None = unchanged; Some(None) = clear cluster; Some(Some(slug)) = set cluster.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub cluster: Option<Option<String>>,
    #[serde(default)]
    pub waiting_on: Option<BTreeSet<SessionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_next: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub disposition: Option<Option<BoardDisposition>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusSessionRequest {
    pub origin_client_id: String,
    #[serde(default)]
    pub focus_composer: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetCapabilitiesRequest {
    pub organizer_triage: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BtwActionRequest {
    NewTab {
        model_id: Option<String>,
    },
    CloseTab {
        tab_id: String,
    },
    SelectTab {
        tab_id: String,
    },
    ClearTab {
        tab_id: String,
    },
    PromoteTab {
        tab_id: String,
    },
    SummarizeTab {
        tab_id: String,
    },
    AbortTab {
        tab_id: String,
    },
    Prompt {
        tab_id: String,
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentPayload>,
    },
    PopQueued {
        tab_id: String,
    },
    DropQueued {
        tab_id: String,
    },
    ClearQueued {
        tab_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwActionResponse {
    pub tabs: Vec<BtwTab>,
    pub active_tab: Option<String>,
    pub promoted_session: Option<SessionSummaryLite>,
    pub summary_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popped_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AgyCommandRequest {
    ListSavedSessions { cwd: String },
    LoadSavedSession {
        acp_session_id: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    AuthStatus,
    Logout,
    GwReload,
    GwSave,
    RefreshQuota,
    RotatePeerKey,
    ReloadConfig,
    ListTrash,
    RestoreTrash { session_id: String },
    DeleteTrash { session_id: String },
    EmptyTrash,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashedSessionEntry {
    pub session_id: SessionId,
    pub title: String,
    pub cwd: String,
    pub repo_group: String,
    pub deleted_at_ms: u64,
    pub expires_at_ms: u64,
    pub message_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAcpSessionEntry {
    pub acp_session_id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyCommandResponse {
    pub message: String,
    pub auth_methods: Vec<String>,
    pub saved_sessions: Vec<SavedAcpSessionEntry>,
    pub loaded_session: Option<SessionSummaryLite>,
    #[serde(default)]
    pub trashed_sessions: Vec<TrashedSessionEntry>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRevertResponse {
    pub session: SessionSummaryLite,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub restored_text: Option<String>,
    #[serde(default)]
    pub restored_attachments: Vec<AttachmentPayload>,
    #[serde(default)]
    pub reverted_turns_remaining: usize,
    #[serde(default)]
    pub files_restored: usize,
    #[serde(default)]
    pub reverted_prompts: Vec<RevertedPromptSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_through_msg_id: Option<String>,
    pub banner: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum QueueActionRequest {
    PopLast,
    DropLast,
    ClearAll,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueActionResponse {
    pub session: SessionSummaryLite,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popped_text: Option<String>,
    #[serde(default)]
    pub popped_attachments: Vec<AttachmentPayload>,
    #[serde(default)]
    pub dropped_count: usize,
    pub banner: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubPayload {
    SessionUpsert {
        session: SessionSummaryLite,
    },
    SessionRemoved {
        session_id: String,
    },
    MessageAppended {
        session_id: String,
        message: ChatMessage,
    },
    TranscriptReplaced {
        session_id: String,
        messages: Vec<ChatMessage>,
        #[serde(default)]
        reverted_prompts: Vec<RevertedPromptSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compacted_through_msg_id: Option<String>,
    },
    TurnDelta {
        session_id: String,
        message_id: String,
        text_delta: String,
        thought_delta: Option<String>,
    },
    BtwUpdated {
        session_id: String,
        tabs: Vec<BtwTab>,
        active_tab: Option<String>,
    },
    BtwDelta {
        session_id: String,
        tab_id: String,
        message_id: String,
        #[serde(default)]
        text_delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought_delta: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call: Option<ToolCallView>,
        #[serde(default)]
        done: bool,
    },
    Toast {
        event: ToastEvent,
    },
    DialogRequested {
        dialog: DialogRequest,
    },
    DialogResolved {
        request_id: String,
        choice: String,
    },
    QuotaUpdated {
        quota: QuotaSnapshot,
    },
    CatalogUpdated {
        models: Vec<ModelEntry>,
        pinned_model_ids: Vec<String>,
    },
    SnapshotRequired {
        hub_epoch: u64,
        latest_seq: u64,
    },
    ConfigUpdated {
        config: PublicRuntimeConfig,
    },
    ElicitationRequested {
        elicitation: ElicitationRequest,
    },
    ElicitationResolved {
        request_id: String,
        action: ElicitationReplyAction,
    },
    CommandsUpdated {
        commands: Vec<String>,
    },
    WebChatsUpdated {
        web_chats: Vec<WebChatImportEntry>,
    },
    MarginUpdated {
        session_id: SessionId,
        margin: MarginSummary,
    },
    FocusSession {
        session_id: SessionId,
        origin_client_id: String,
        focus_seq: u64,
        focus_composer: bool,
    },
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
    pub sessions: Vec<SessionSummaryLite>,
    pub models: Vec<ModelEntry>,
    pub pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub active_toasts: Vec<ToastRecord>,
    pub toast_inbox: Vec<ToastRecord>,
    pub pending_dialogs: Vec<DialogRequest>,
    #[serde(default)]
    pub pending_elicitations: Vec<ElicitationRequest>,
    pub web_chats: Vec<WebChatImportEntry>,
    #[serde(default)]
    pub available_commands: Vec<String>,
    #[serde(default)]
    pub saved_model_efforts: BTreeMap<String, EffortLevel>,
    #[serde(default)]
    pub runtime_config: PublicRuntimeConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_home_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_triage_request_distinguishes_absent_null_and_some_cluster() {
        let absent: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1}"#).unwrap();
        assert_eq!(absent.cluster, None);

        let cleared: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1,"cluster":null}"#).unwrap();
        assert_eq!(cleared.cluster, Some(None));

        let set: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1,"cluster":"auth"}"#).unwrap();
        assert_eq!(set.cluster, Some(Some("auth".to_string())));

        let re_absent = serde_json::to_string(&absent).unwrap();
        assert!(!re_absent.contains("cluster"));
        let re_cleared = serde_json::to_string(&cleared).unwrap();
        assert!(re_cleared.contains(r#""cluster":null"#));
        let re_set = serde_json::to_string(&set).unwrap();
        assert!(re_set.contains(r#""cluster":"auth""#));
    }

    #[test]
    fn patch_triage_request_distinguishes_absent_null_and_some_disposition() {
        let absent: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1}"#).unwrap();
        assert_eq!(absent.disposition, None);
        assert_eq!(absent.heavy_next, None);

        let cleared: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1,"disposition":null}"#).unwrap();
        assert_eq!(cleared.disposition, Some(None));

        let set: PatchTriageRequest =
            serde_json::from_str(r#"{"expected_triage_rev":1,"disposition":"done","heavy_next":true}"#)
                .unwrap();
        assert_eq!(set.disposition, Some(Some(BoardDisposition::Done)));
        assert_eq!(set.heavy_next, Some(true));

        let re_absent = serde_json::to_string(&absent).unwrap();
        assert!(!re_absent.contains("disposition"));
        assert!(!re_absent.contains("heavy_next"));
        let re_cleared = serde_json::to_string(&cleared).unwrap();
        assert!(re_cleared.contains(r#""disposition":null"#));
        let re_set = serde_json::to_string(&set).unwrap();
        assert!(re_set.contains(r#""disposition":"done""#));
        assert!(re_set.contains(r#""heavy_next":true"#));

        let req = FocusSessionRequest {
            origin_client_id: "tui-1".into(),
            focus_composer: true,
        };
        let req_json = serde_json::to_string(&req).unwrap();
        assert_eq!(
            serde_json::from_str::<FocusSessionRequest>(&req_json).unwrap(),
            req
        );
        let focus_ev = HubPayload::FocusSession {
            session_id: SessionId::from("sess-7"),
            origin_client_id: "tui-1".into(),
            focus_seq: 9,
            focus_composer: true,
        };
        let focus_json = serde_json::to_string(&focus_ev).unwrap();
        assert!(focus_json.contains(r#""type":"focus_session""#));
        assert_eq!(
            serde_json::from_str::<HubPayload>(&focus_json).unwrap(),
            focus_ev
        );
    }

    #[test]
    fn launch_cwd_action_and_folder_helpers_roundtrip() {
        for action in [
            LaunchCwdAction::KeepBootstrap,
            LaunchCwdAction::ActivateExisting("sess-2".into()),
            LaunchCwdAction::CreateIn {
                cwd: "/tmp/proj".into(),
                archive_idle_home_id: Some("sess-1".into()),
            },
        ] {
            let json = serde_json::to_string(&action).unwrap();
            let decoded: LaunchCwdAction = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, action);
        }

        let scoped = parse_folder_input("/tmp/node_modules/@scope/pkg");
        assert_eq!(scoped.path_query, "/tmp/node_modules/@scope/pkg");
        assert_eq!(scoped.worktree_slug, None);

        let wt = parse_folder_input("~/code/app @feat-1");
        assert_eq!(wt.path_query, "~/code/app");
        assert_eq!(wt.worktree_slug.as_deref(), Some("feat-1"));

        let flag_wt = parse_folder_input("~/code/app -w feat-2");
        assert_eq!(flag_wt.path_query, "~/code/app");
        assert_eq!(flag_wt.worktree_slug.as_deref(), Some("feat-2"));

        assert_eq!(
            normalize_lexical_path(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(
            format_display_path("/home/u/code/app", Some(Path::new("/home/u"))),
            "~/code/app"
        );
        assert_eq!(
            format_display_path("/home/u", Some(Path::new("/home/u"))),
            "~"
        );
    }

    #[test]
    fn new_protocol_requests_and_payloads_roundtrip() {
        let btw = BtwActionRequest::Prompt {
            tab_id: "btw-1".into(),
            text: "check this".into(),
            attachments: vec![],
        };
        let btw_json = serde_json::to_string(&btw).unwrap();
        assert!(btw_json.contains(r#""action":"prompt""#));
        assert_eq!(serde_json::from_str::<BtwActionRequest>(&btw_json).unwrap(), btw);

        let cmd = AgyCommandRequest::RotatePeerKey;
        let cmd_json = serde_json::to_string(&cmd).unwrap();
        assert!(cmd_json.contains(r#""command":"rotate_peer_key""#));
        assert_eq!(
            serde_json::from_str::<AgyCommandRequest>(&cmd_json).unwrap(),
            cmd
        );

        let margin_ev = HubPayload::MarginUpdated {
            session_id: SessionId::from("sess-7"),
            margin: MarginSummary::default(),
        };
        let margin_json = serde_json::to_string(&margin_ev).unwrap();
        assert!(margin_json.contains(r#""type":"margin_updated""#));
        assert_eq!(
            serde_json::from_str::<HubPayload>(&margin_json).unwrap(),
            margin_ev
        );

        let boot = BootstrapResponse {
            hub_epoch: 7,
            snapshot_seq: 42,
            sessions: vec![SessionSummaryLite::default()],
            models: vec![],
            pinned_model_ids: vec![],
            quota: QuotaSnapshot::default(),
            active_toasts: vec![],
            toast_inbox: vec![],
            pending_dialogs: vec![],
            pending_elicitations: vec![],
            web_chats: vec![],
            available_commands: vec![],
            saved_model_efforts: BTreeMap::new(),
            runtime_config: PublicRuntimeConfig::default(),
            host_home_dir: None,
            host_name: None,
        };
        let boot_json = serde_json::to_string(&boot).unwrap();
        assert!(!boot_json.contains("active_session_id"));
        assert!(boot_json.contains("runtime_config"));
        assert!(!boot_json.contains("host_home_dir"));
        assert!(!boot_json.contains("host_name"));
        assert_eq!(
            serde_json::from_str::<BootstrapResponse>(&boot_json).unwrap(),
            boot
        );

        let boot_with_host = BootstrapResponse {
            host_home_dir: Some("/home/remote".into()),
            host_name: Some("archlinux".into()),
            ..boot
        };
        let host_json = serde_json::to_string(&boot_with_host).unwrap();
        assert!(host_json.contains(r#""host_home_dir":"/home/remote""#));
        assert!(host_json.contains(r#""host_name":"archlinux""#));
        assert_eq!(
            serde_json::from_str::<BootstrapResponse>(&host_json).unwrap(),
            boot_with_host
        );

        let mut legacy_val: serde_json::Value = serde_json::from_str(&host_json).unwrap();
        legacy_val.as_object_mut().unwrap().remove("host_home_dir");
        legacy_val.as_object_mut().unwrap().remove("host_name");
        let legacy: BootstrapResponse = serde_json::from_value(legacy_val).unwrap();
        assert_eq!(legacy.host_home_dir, None);
        assert_eq!(legacy.host_name, None);

        let legacy_create_json =
            r#"{"cwd":"/tmp/proj","title":null,"auto_worktree_slug":null,"parent_id":null,"model_id":null}"#;
        let legacy_create: CreateSessionRequest =
            serde_json::from_str(legacy_create_json).unwrap();
        assert_eq!(legacy_create.cwd, "/tmp/proj");
        assert_eq!(legacy_create.desired_effort, None);
        assert_eq!(legacy_create.mode, None);
        assert_eq!(legacy_create.initial_prompt, None);
        assert!(!legacy_create.poteto_mode);

        let full_create = CreateSessionRequest {
            cwd: "/tmp/proj".into(),
            desired_effort: Some(EffortLevel::High),
            mode: Some(PermissionMode::Auto),
            initial_prompt: Some(SendPromptRequest {
                client_msg_id: "cli-1".into(),
                text: "hello".into(),
                ..Default::default()
            }),
            poteto_mode: true,
            ..Default::default()
        };
        let full_create_json = serde_json::to_string(&full_create).unwrap();
        assert_eq!(
            serde_json::from_str::<CreateSessionRequest>(&full_create_json).unwrap(),
            full_create
        );

        let legacy_patch: PatchSessionModelRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(legacy_patch.poteto_mode, None);
        let patch_on = PatchSessionModelRequest {
            poteto_mode: Some(true),
            ..Default::default()
        };
        let patch_on_json = serde_json::to_string(&patch_on).unwrap();
        assert!(patch_on_json.contains(r#""poteto_mode":true"#));
        assert_eq!(
            serde_json::from_str::<PatchSessionModelRequest>(&patch_on_json).unwrap(),
            patch_on
        );

        for (req, expected_tag) in [
            (QueueActionRequest::PopLast, r#""action":"pop_last""#),
            (QueueActionRequest::DropLast, r#""action":"drop_last""#),
            (QueueActionRequest::ClearAll, r#""action":"clear_all""#),
        ] {
            let json = serde_json::to_string(&req).unwrap();
            assert!(json.contains(expected_tag), "unexpected json: {json}");
            assert_eq!(
                serde_json::from_str::<QueueActionRequest>(&json).unwrap(),
                req
            );
        }

        let qresp = QueueActionResponse {
            session: SessionSummaryLite::default(),
            popped_text: Some("follow up".into()),
            popped_attachments: vec![],
            dropped_count: 1,
            banner: "Popped queued prompt to composer".into(),
        };
        let qresp_json = serde_json::to_string(&qresp).unwrap();
        assert_eq!(
            serde_json::from_str::<QueueActionResponse>(&qresp_json).unwrap(),
            qresp
        );
        let qresp_empty: QueueActionResponse =
            serde_json::from_str(r#"{"session":{"id":"","title":"","repo_group":"","cwd":""},"banner":"Queue is empty"}"#).unwrap();
        assert_eq!(qresp_empty.popped_text, None);
        assert!(qresp_empty.popped_attachments.is_empty());
        assert_eq!(qresp_empty.dropped_count, 0);

        for req in [
            BtwActionRequest::PopQueued { tab_id: "btw-1".into() },
            BtwActionRequest::DropQueued { tab_id: "btw-1".into() },
            BtwActionRequest::ClearQueued { tab_id: "btw-1".into() },
        ] {
            let json = serde_json::to_string(&req).unwrap();
            assert_eq!(
                serde_json::from_str::<BtwActionRequest>(&json).unwrap(),
                req
            );
        }

        let legacy_btw_resp: BtwActionResponse =
            serde_json::from_str(r#"{"tabs":[],"active_tab":null,"promoted_session":null,"summary_text":null}"#).unwrap();
        assert_eq!(legacy_btw_resp.popped_text, None);
        assert_eq!(legacy_btw_resp.banner, None);
    }

    #[test]
    fn browse_folders_dtos_round_trip_and_omit_empty_options() {
        let entry = BrowseDirEntryDto {
            path: "/home/u/Projects/app".into(),
            display_path: "~/Projects/app".into(),
            name: "app".into(),
            is_symlink: true,
            session_count: 2,
            last_modified_ms: 1234,
            recent_titles: vec!["Fix bug".into()],
            markers: vec!["Cargo.toml".into()],
        };
        let preview = BrowseDirPreviewDto {
            path: "/home/u/Projects/app".into(),
            display_path: "~/Projects/app".into(),
            name: "app".into(),
            readable: true,
            error: None,
            child_dirs: vec!["crates".into(), "docs".into()],
            child_total: 2,
            truncated: false,
            session_count: 2,
            last_modified_ms: 1234,
            recent_titles: vec!["Fix bug".into()],
            markers: vec!["Cargo.toml".into()],
        };
        let resp = BrowseFoldersResponse {
            current_dir: "/home/u/Projects".into(),
            display_path: "~/Projects".into(),
            parent_dir: Some("/home/u".into()),
            readable: true,
            error: None,
            truncated: false,
            parent_entries: vec![],
            entries: vec![entry],
            preview: Some(preview),
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(!json.contains(r#""error""#));
        assert_eq!(
            serde_json::from_str::<BrowseFoldersResponse>(&json).unwrap(),
            resp
        );

        let minimal: BrowseFoldersResponse = serde_json::from_str(
            r#"{"current_dir":"/","display_path":"/","readable":true}"#,
        )
        .unwrap();
        assert_eq!(minimal.parent_dir, None);
        assert_eq!(minimal.error, None);
        assert!(!minimal.truncated);
        assert!(minimal.parent_entries.is_empty());
        assert!(minimal.entries.is_empty());
        assert_eq!(minimal.preview, None);
    }
}
