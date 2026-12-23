use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;

use agy_core::picker_state::clamp_effort;
use agy_core::pi_config::PiAgyConfig;
use agy_core::switcher_state::{SwitcherMode, SwitcherRow, SwitcherState, parse_switcher_query};
use agy_core::types::{
    ActionReplyRequest, AgyCommandRequest, AttachmentPayload, BootstrapResponse, BtwActionRequest,
    ChatMessage, CreateSessionRequest, DialogRequest, EffortLevel, ElicitFieldKind,
    ElicitationReplyAction, ElicitationReplyRequest, ElicitationRequest, HubEnvelope, HubPayload,
    ModelEntry, OpenWebChatRequest, PermissionMode, PromptDelivery, QuotaSnapshot,
    SavedAcpSessionEntry, SendPromptRequest, SessionDetail, SessionPhase, SessionSummary,
    ToastEvent, ToastRecord, UpdateModelRequest, WebChatImportEntry, WorkspaceActionRequest,
};
use agy_core::visual_select::VisualRangeSelection;
use agy_core::word_edit::TextEditor;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::commands::{
    AgyCmdAction, AttachCmd, AutoCompactCmdAction, ClipTarget, DetailsCmdAction,
    GeminiWebConfigAction, GwCmdAction, KeysCmdAction, MarginCmdAction, MemoryCmdAction,
    ModeCmdAction, SlashCommand, command_drains_attachments, expand_orchestrator_prompt,
    parse_slash_command,
};
use crate::terminal_io::{
    BareAltDetector, PaneDragSelection, PaneId, PasteOutcome, classify_bracketed_paste,
    load_attachment_from_path,
};
use crate::theme::ThemeStyles;

const USED_CATEGORY_KEYS: [&str; 7] = ["files", "edits", "shell", "search", "web", "mcp", "agents"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightDockMode {
    Margin,
    Btw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    LeftSessions,
    CenterComposer,
    RightDock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOverlay {
    None,
    Leader,
    SessionSwitcher,
    ModelPicker,
    ToastInbox,
    KeymapHelp,
    ElicitationModal,
    TopicsModal,
    UsedModal,
    ConfirmDeleteSession,
    RenameModal,
    AttachmentPreview,
    SavedAcpSessions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplaySwitcherItem {
    Session {
        row: SwitcherRow,
        summary: Option<Box<SessionSummary>>,
    },
    CreateWorktree {
        cwd: String,
        slug: Option<String>,
    },
    WebChat(WebChatImportEntry),
    ActionCmd {
        id: &'static str,
        label: &'static str,
    },
    HiddenEmptyToggle {
        count: usize,
        expanded: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRow {
    Model {
        model: ModelEntry,
        section: String,
        pinned: bool,
    },
    LeavingSoonToggle {
        count: usize,
        expanded: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ModelPickerUiState {
    pub query: String,
    pub selected_idx: usize,
    pub leaving_soon_expanded: bool,
    pub preview_effort: EffortLevel,
}

impl Default for ModelPickerUiState {
    fn default() -> Self {
        Self {
            query: String::new(),
            selected_idx: 0,
            leaving_soon_expanded: false,
            preview_effort: EffortLevel::Medium,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UiHitCache {
    pub pane_rects: [Rect; 3],
    pub pane_lines: [Vec<String>; 3],
    pub code_copy_hitboxes: Vec<(Rect, String)>,
    pub scroll_pill_rect: Option<Rect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCommand {
    RequestBootstrap,
    LoadSessionDetail(String),
    ActivateSession(String),
    CreateSession(CreateSessionRequest),
    ArchiveSession(String),
    DeleteSession(String),
    RenameSession {
        session_id: String,
        title: String,
    },
    SendPrompt {
        session_id: String,
        req: SendPromptRequest,
    },
    CancelTurn(String),
    UpdateModel {
        session_id: String,
        req: UpdateModelRequest,
    },
    ReplyDialog {
        request_id: String,
        choice: String,
    },
    ReplyElicitation {
        request_id: String,
        req: ElicitationReplyRequest,
    },
    ReplyToastAction {
        toast_id: String,
        req: ActionReplyRequest,
    },
    UpdateConfig(Box<PiAgyConfig>),
    BtwAction {
        session_id: String,
        req: BtwActionRequest,
    },
    OpenWebChat(OpenWebChatRequest),
    WorkspaceAction(WorkspaceActionRequest),
    AgyCommand(AgyCommandRequest),
    CopyOsc52(String),
    Quit,
}

pub struct App {
    pub hub_epoch: u64,
    pub last_seq: u64,
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub active_detail: Option<SessionDetail>,
    pub models: Vec<ModelEntry>,
    pub pinned_model_ids: Vec<String>,
    pub quota: QuotaSnapshot,
    pub active_toasts: Vec<ToastRecord>,
    pub toast_inbox: Vec<ToastRecord>,
    pub pending_dialogs: Vec<DialogRequest>,
    pub pending_elicitations: Vec<ElicitationRequest>,
    pub web_chats: Vec<WebChatImportEntry>,
    pub available_commands: Vec<String>,
    pub config: PiAgyConfig,
    pub composer: String,
    pub editor: TextEditor,
    pub btw_editor: TextEditor,
    pub visual_select: VisualRangeSelection,
    pub queued_attachments: Vec<AttachmentPayload>,
    pub bare_alt: BareAltDetector,
    pub theme: ThemeStyles,
    pub status_banner: Option<String>,
    pub details_expanded: bool,
    pub scroll_offset_from_bottom: usize,
    pub show_left_sidebar: bool,
    pub show_right_dock: bool,
    pub right_dock_mode: RightDockMode,
    pub fullscreen_btw: bool,
    pub focus: FocusPane,
    pub overlay: ActiveOverlay,
    pub leader_pinned: bool,
    pub leader_group_filter: Option<u8>,
    pub switcher: SwitcherState,
    pub switcher_search_mode: bool,
    pub picker: ModelPickerUiState,
    pub picker_config_mode: bool,
    pub left_cursor_idx: usize,
    pub margin_scroll: usize,
    pub topics_cursor_idx: usize,
    pub used_cursor_idx: usize,
    pub preview_attachment_idx: usize,
    pub saved_sessions_cursor_idx: usize,
    pub saved_acp_sessions: Vec<SavedAcpSessionEntry>,
    pub confirm_delete_target: Option<(String, String)>,
    pub rename_target_id: Option<String>,
    pub rename_editor: TextEditor,
    pub elic_field_idx: usize,
    pub elic_values: BTreeMap<String, serde_json::Value>,
    pub elic_text_editor: TextEditor,
    pub ui_cache: RefCell<UiHitCache>,
    pub drag_selection: PaneDragSelection,
    pub inbox_selected_idx: usize,
    pub default_cwd: String,
    pub should_quit: bool,
}

impl Default for App {
    fn default() -> Self {
        let default_cwd = std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/tmp".to_string());
        Self::new(default_cwd)
    }
}

fn empty_drag_selection() -> PaneDragSelection {
    PaneDragSelection {
        pane: PaneId::CenterChat,
        bounds: Rect::default(),
        anchor_col: 0,
        anchor_row: 0,
        head_col: 0,
        head_row: 0,
        active: false,
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn format_paste_path(raw: &str, cwd: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('/')
        && let Some(rel) = trimmed.strip_prefix(cwd)
    {
        let rel = rel.trim_start_matches('/');
        if !rel.is_empty() {
            return rel.to_string();
        }
    }
    trimmed.to_string()
}

fn apply_readline_key(editor: &mut TextEditor, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    if ctrl {
        match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') => {
                editor.move_line_start();
                return true;
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                editor.move_line_end();
                return true;
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                editor.delete_to_line_start();
                return true;
            }
            KeyCode::Char('k') | KeyCode::Char('K') => {
                editor.delete_to_line_end();
                return true;
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                editor.delete_word_back();
                return true;
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                editor.delete_forward();
                return true;
            }
            KeyCode::Left => {
                editor.move_word_left();
                return true;
            }
            KeyCode::Right => {
                editor.move_word_right();
                return true;
            }
            _ => return false,
        }
    }
    if alt {
        match key.code {
            KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Left => {
                editor.move_word_left();
                return true;
            }
            KeyCode::Char('f') | KeyCode::Char('F') | KeyCode::Right => {
                editor.move_word_right();
                return true;
            }
            KeyCode::Backspace => {
                editor.delete_word_back();
                return true;
            }
            KeyCode::Delete => {
                editor.delete_word_fwd();
                return true;
            }
            _ => return false,
        }
    }
    match key.code {
        KeyCode::Left => {
            editor.move_left();
            true
        }
        KeyCode::Right => {
            editor.move_right();
            true
        }
        KeyCode::Up => {
            editor.move_up_or_history();
            true
        }
        KeyCode::Down => {
            editor.move_down_or_history();
            true
        }
        KeyCode::Home => {
            editor.move_line_start();
            true
        }
        KeyCode::End => {
            editor.move_line_end();
            true
        }
        KeyCode::Backspace => {
            editor.backspace();
            true
        }
        KeyCode::Delete => {
            editor.delete_forward();
            true
        }
        _ => false,
    }
}

impl App {
    pub fn new(default_cwd: String) -> Self {
        Self {
            hub_epoch: 0,
            last_seq: 0,
            sessions: Vec::new(),
            active_session_id: None,
            active_detail: None,
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: Vec::new(),
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            config: PiAgyConfig::default(),
            composer: String::new(),
            editor: TextEditor::new(),
            btw_editor: TextEditor::new(),
            visual_select: VisualRangeSelection::new(),
            queued_attachments: Vec::new(),
            bare_alt: BareAltDetector::new(),
            theme: ThemeStyles::load_live(),
            status_banner: None,
            details_expanded: false,
            scroll_offset_from_bottom: 0,
            show_left_sidebar: true,
            show_right_dock: true,
            right_dock_mode: RightDockMode::Margin,
            fullscreen_btw: false,
            focus: FocusPane::CenterComposer,
            overlay: ActiveOverlay::None,
            leader_pinned: false,
            leader_group_filter: None,
            switcher: SwitcherState::new(),
            switcher_search_mode: false,
            picker: ModelPickerUiState::default(),
            picker_config_mode: false,
            left_cursor_idx: 0,
            margin_scroll: 0,
            topics_cursor_idx: 0,
            used_cursor_idx: 0,
            preview_attachment_idx: 0,
            saved_sessions_cursor_idx: 0,
            saved_acp_sessions: Vec::new(),
            confirm_delete_target: None,
            rename_target_id: None,
            rename_editor: TextEditor::new(),
            elic_field_idx: 0,
            elic_values: BTreeMap::new(),
            elic_text_editor: TextEditor::new(),
            ui_cache: RefCell::new(UiHitCache::default()),
            drag_selection: empty_drag_selection(),
            inbox_selected_idx: 0,
            default_cwd,
            should_quit: false,
        }
    }

    pub fn shortcuts_visible(&self) -> bool {
        self.overlay == ActiveOverlay::Leader || self.leader_pinned
    }

    pub fn is_model_hidden(&self, id: &str) -> bool {
        self.config.model_effort.hidden_models.iter().any(|h| h == id)
    }

    pub fn sync_composer_from_editor(&mut self) {
        self.composer = self.editor.text.clone();
    }

    pub fn sync_editor_from_composer(&mut self) {
        if self.editor.text != self.composer {
            self.editor.set_text(self.composer.clone());
        }
    }

    pub fn active_summary(&self) -> Option<&SessionSummary> {
        let id = self.active_session_id.as_deref()?;
        self.sessions
            .iter()
            .find(|s| s.id == id && !s.archived)
            .or_else(|| {
                self.active_detail
                    .as_ref()
                    .map(|d| &d.summary)
                    .filter(|s| s.id == id)
            })
    }

    pub fn active_messages(&self) -> &[ChatMessage] {
        self.active_detail
            .as_ref()
            .filter(|d| Some(d.summary.id.as_str()) == self.active_session_id.as_deref())
            .map(|d| d.messages.as_slice())
            .unwrap_or(&[])
    }

    pub fn attributed_working_session(&self) -> Option<&SessionSummary> {
        if let Some(active) = self.active_summary()
            && active.phase == SessionPhase::Working
        {
            return Some(active);
        }
        self.sessions
            .iter()
            .filter(|s| !s.archived && s.phase == SessionPhase::Working)
            .min_by_key(|s| s.slot_number)
    }

    fn unarchived_sessions(&self) -> Vec<&SessionSummary> {
        self.sessions.iter().filter(|s| !s.archived).collect()
    }

    pub fn active_used_items(&self) -> Vec<(String, String)> {
        let Some(summary) = self.active_summary() else {
            return Vec::new();
        };
        let key = USED_CATEGORY_KEYS
            .get(self.used_cursor_idx)
            .copied()
            .unwrap_or("files");
        if let Some(cat) = summary.margin.used_details.get(key) {
            return cat
                .items
                .iter()
                .map(|it| {
                    let path = it.paste_path.clone().unwrap_or_else(|| it.name.clone());
                    (it.name.clone(), path)
                })
                .collect();
        }
        Vec::new()
    }

    pub fn init_elicitation_state(&mut self) {
        self.elic_field_idx = 0;
        self.elic_values.clear();
        self.elic_text_editor.clear();
        let Some(req) = self.pending_elicitations.first().cloned() else {
            return;
        };
        for field in &req.fields {
            let default_val = match &field.kind {
                ElicitFieldKind::Boolean => serde_json::Value::Bool(false),
                ElicitFieldKind::Enum { options, multi } => {
                    if *multi {
                        serde_json::Value::Array(Vec::new())
                    } else {
                        options
                            .first()
                            .cloned()
                            .map(serde_json::Value::String)
                            .unwrap_or(serde_json::Value::Null)
                    }
                }
                ElicitFieldKind::Text { .. } | ElicitFieldKind::Number => {
                    serde_json::Value::String(String::new())
                }
            };
            self.elic_values.insert(field.name.clone(), default_val);
        }
        self.load_current_elic_editor();
    }

    fn load_current_elic_editor(&mut self) {
        let Some(req) = self.pending_elicitations.first() else {
            self.elic_text_editor.clear();
            return;
        };
        let Some(field) = req.fields.get(self.elic_field_idx) else {
            self.elic_text_editor.clear();
            return;
        };
        let text = match self.elic_values.get(&field.name) {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        self.elic_text_editor.set_text(text);
    }

    fn commit_current_elic_editor(&mut self) {
        let Some(req) = self.pending_elicitations.first() else {
            return;
        };
        let Some(field) = req.fields.get(self.elic_field_idx) else {
            return;
        };
        match field.kind {
            ElicitFieldKind::Text { .. } => {
                self.elic_values.insert(
                    field.name.clone(),
                    serde_json::Value::String(self.elic_text_editor.text.clone()),
                );
            }
            ElicitFieldKind::Number => {
                let raw = self.elic_text_editor.text.trim();
                let val = raw
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(serde_json::Value::Number)
                    .unwrap_or_else(|| serde_json::Value::String(raw.to_string()));
                self.elic_values.insert(field.name.clone(), val);
            }
            ElicitFieldKind::Boolean | ElicitFieldKind::Enum { .. } => {}
        }
    }

    pub fn apply_bootstrap(&mut self, boot: BootstrapResponse) {
        self.hub_epoch = boot.hub_epoch;
        self.last_seq = boot.snapshot_seq;
        self.sessions = boot.sessions;
        self.sessions.sort_by_key(|s| s.slot_number);
        self.active_session_id = boot.active_session_id.or_else(|| {
            self.sessions
                .iter()
                .find(|s| !s.archived)
                .map(|s| s.id.clone())
        });
        self.models = boot.models;
        self.pinned_model_ids = boot.pinned_model_ids;
        self.quota = boot.quota;
        self.active_toasts = boot.active_toasts;
        self.toast_inbox = boot.toast_inbox;
        self.pending_dialogs = boot.pending_dialogs;
        self.pending_elicitations = boot.pending_elicitations;
        self.web_chats = boot.web_chats;
        self.available_commands = boot.available_commands;
        self.config = boot.config;
        if self.overlay == ActiveOverlay::SessionSwitcher {
            self.switcher.force_refresh(&self.sessions);
        }
        if !self.pending_elicitations.is_empty() && self.overlay == ActiveOverlay::None {
            self.overlay = ActiveOverlay::ElicitationModal;
            self.init_elicitation_state();
        }
    }

    pub fn apply_session_detail(&mut self, detail: SessionDetail) {
        if let Some(pos) = self.sessions.iter().position(|s| s.id == detail.summary.id) {
            self.sessions[pos] = detail.summary.clone();
        } else {
            self.sessions.push(detail.summary.clone());
            self.sessions.sort_by_key(|s| s.slot_number);
        }
        self.active_session_id = Some(detail.summary.id.clone());
        self.picker.preview_effort = detail.summary.desired_effort;
        self.active_detail = Some(detail);
    }

    pub fn apply_envelope(&mut self, env: HubEnvelope, now_ms: u64) -> Vec<HubCommand> {
        if self.hub_epoch != 0 && env.hub_epoch != self.hub_epoch {
            return vec![HubCommand::RequestBootstrap];
        }
        self.hub_epoch = env.hub_epoch;
        if env.seq > self.last_seq {
            self.last_seq = env.seq;
        }
        let mut cmds = Vec::new();

        match env.payload {
            HubPayload::SnapshotRequired { .. } => {
                cmds.push(HubCommand::RequestBootstrap);
            }
            HubPayload::SessionUpsert { session } => {
                if let Some(pos) = self.sessions.iter().position(|s| s.id == session.id) {
                    self.sessions[pos] = session.clone();
                } else {
                    self.sessions.push(session.clone());
                    self.sessions.sort_by_key(|s| s.slot_number);
                }
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session.id
                {
                    det.summary = session.clone();
                }
                if self.active_session_id.is_none() && !session.archived {
                    self.active_session_id = Some(session.id.clone());
                    cmds.push(HubCommand::LoadSessionDetail(session.id.clone()));
                } else if self.active_session_id.as_deref() == Some(session.id.as_str())
                    && session.archived
                {
                    let next = self
                        .sessions
                        .iter()
                        .find(|s| !s.archived)
                        .map(|s| s.id.clone());
                    self.active_session_id = next.clone();
                    if let Some(nid) = next {
                        cmds.push(HubCommand::LoadSessionDetail(nid));
                    } else {
                        self.active_detail = None;
                    }
                }
                if self.overlay == ActiveOverlay::SessionSwitcher {
                    self.switcher
                        .ingest_live_sessions(self.sessions.clone(), now_ms);
                }
            }
            HubPayload::SessionRemoved { session_id } => {
                self.sessions.retain(|s| s.id != session_id);
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    let next = self
                        .sessions
                        .iter()
                        .find(|s| !s.archived)
                        .map(|s| s.id.clone());
                    self.active_session_id = next.clone();
                    if let Some(nid) = next {
                        cmds.push(HubCommand::LoadSessionDetail(nid));
                    } else {
                        self.active_detail = None;
                    }
                }
                if self.overlay == ActiveOverlay::SessionSwitcher {
                    self.switcher
                        .ingest_live_sessions(self.sessions.clone(), now_ms);
                }
            }
            HubPayload::MessageAppended {
                session_id,
                message,
            } => {
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                    && !det.messages.iter().any(|m| m.id == message.id)
                {
                    det.messages.push(message);
                    if self.scroll_offset_from_bottom > 0 {
                        self.scroll_offset_from_bottom =
                            self.scroll_offset_from_bottom.saturating_add(1);
                    }
                }
            }
            HubPayload::TurnDelta {
                session_id,
                message_id,
                text_delta,
                thought_delta,
            } => {
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                {
                    if let Some(msg) = det.messages.iter_mut().find(|m| m.id == message_id) {
                        msg.text.push_str(&text_delta);
                        if let Some(td) = thought_delta {
                            msg.thought.get_or_insert_with(String::new).push_str(&td);
                        }
                    } else {
                        det.messages.push(ChatMessage {
                            id: message_id,
                            role: agy_core::types::MessageRole::Assistant,
                            text: text_delta,
                            thought: thought_delta,
                            created_at_ms: now_ms,
                            tool_calls: Vec::new(),
                            is_recovered: false,
                        });
                        if self.scroll_offset_from_bottom > 0 {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_add(1);
                        }
                    }
                }
            }
            HubPayload::BtwUpdated {
                session_id,
                tabs,
                active_tab,
            } => {
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                {
                    det.btw_tabs = tabs;
                    det.active_btw_tab = active_tab;
                }
            }
            HubPayload::Toast { event } => match event {
                ToastEvent::Upsert { record } => {
                    if record.resolved {
                        self.active_toasts.retain(|t| t.id != record.id);
                    } else if let Some(pos) = self.active_toasts.iter().position(|t| {
                        t.id == record.id
                            || (record.dedupe_key.is_some() && t.dedupe_key == record.dedupe_key)
                    }) {
                        self.active_toasts[pos] = record.clone();
                    } else {
                        self.active_toasts.push(record.clone());
                    }
                    if let Some(ipos) = self.toast_inbox.iter().position(|t| t.id == record.id) {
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
                ToastEvent::Snapshot { active, inbox } => {
                    self.active_toasts = active;
                    self.toast_inbox = inbox;
                }
            },
            HubPayload::DialogRequested { dialog } => {
                if !self
                    .pending_dialogs
                    .iter()
                    .any(|d| d.request_id == dialog.request_id)
                {
                    self.pending_dialogs.push(dialog);
                }
            }
            HubPayload::DialogResolved { request_id, .. } => {
                self.pending_dialogs.retain(|d| d.request_id != request_id);
            }
            HubPayload::ElicitationRequested { elicitation } => {
                if !self
                    .pending_elicitations
                    .iter()
                    .any(|e| e.request_id == elicitation.request_id)
                {
                    let was_empty = self.pending_elicitations.is_empty();
                    self.pending_elicitations.push(elicitation);
                    if was_empty && self.overlay == ActiveOverlay::None {
                        self.overlay = ActiveOverlay::ElicitationModal;
                        self.init_elicitation_state();
                    }
                }
            }
            HubPayload::ElicitationResolved { request_id, .. } => {
                self.pending_elicitations
                    .retain(|e| e.request_id != request_id);
                if self.pending_elicitations.is_empty() {
                    if self.overlay == ActiveOverlay::ElicitationModal {
                        self.overlay = ActiveOverlay::None;
                    }
                } else if self.overlay == ActiveOverlay::ElicitationModal {
                    self.init_elicitation_state();
                }
            }
            HubPayload::QuotaUpdated { quota } => {
                self.quota = quota;
            }
            HubPayload::CatalogUpdated {
                models,
                pinned_model_ids,
            } => {
                self.models = models;
                self.pinned_model_ids = pinned_model_ids;
            }
            HubPayload::ConfigUpdated { config } => {
                self.config = config;
            }
            HubPayload::CommandsUpdated { commands } => {
                self.available_commands = commands;
            }
            HubPayload::WebChatsUpdated { web_chats } => {
                self.web_chats = web_chats;
            }
        }
        cmds
    }

    pub fn build_switcher_items(&self) -> Vec<DisplaySwitcherItem> {
        let mode = parse_switcher_query(&self.switcher.query);
        match mode {
            SwitcherMode::FolderWorktree { path_query } => {
                let trimmed = path_query.trim();
                let (raw_path, slug) = if let Some((p, s)) = trimmed.split_once(" -w ") {
                    (p.trim(), Some(s.trim().to_string()).filter(|x| !x.is_empty()))
                } else if let Some((p, s)) = trimmed.split_once(" @") {
                    (p.trim(), Some(s.trim().to_string()).filter(|x| !x.is_empty()))
                } else {
                    (trimmed, None)
                };
                let cwd = if raw_path.is_empty() {
                    self.default_cwd.clone()
                } else if raw_path.starts_with('/') {
                    raw_path.to_string()
                } else {
                    format!("/{raw_path}")
                };
                vec![DisplaySwitcherItem::CreateWorktree { cwd, slug }]
            }
            SwitcherMode::WebChats { query } => {
                let needle = query.trim().to_ascii_lowercase();
                self.web_chats
                    .iter()
                    .filter(|w| needle.is_empty() || w.title.to_ascii_lowercase().contains(&needle))
                    .cloned()
                    .map(DisplaySwitcherItem::WebChat)
                    .collect()
            }
            SwitcherMode::ActionCommand { cmd } => {
                let needle = cmd.trim().to_ascii_lowercase();
                let actions = [
                    ("new", "New session in current folder"),
                    ("btw", "Toggle /btw side-chat dock"),
                    ("model", "Open quota-aware Model Picker"),
                    ("inbox", "Open persistent Toast Inbox"),
                    ("keys", "Open keymap help overlay"),
                    ("lock", "Toggle session model lock"),
                    ("archive", "Soft-archive active session (8s Undo)"),
                    ("quit", "Quit agy-tui client"),
                ];
                actions
                    .into_iter()
                    .filter(|(id, label)| {
                        needle.is_empty()
                            || id.contains(&needle)
                            || label.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|(id, label)| DisplaySwitcherItem::ActionCmd { id, label })
                    .collect()
            }
            SwitcherMode::Sessions { .. } | SwitcherMode::StatusFilter { .. } => {
                let (rows, hidden_empty) = self.switcher.visible_rows();
                let mut out: Vec<DisplaySwitcherItem> = rows
                    .iter()
                    .map(|r| DisplaySwitcherItem::Session {
                        row: r.clone(),
                        summary: self
                            .sessions
                            .iter()
                            .find(|s| s.id == r.session_id)
                            .cloned()
                            .map(Box::new),
                    })
                    .collect();
                if hidden_empty > 0 || self.switcher.empty_expanded {
                    out.push(DisplaySwitcherItem::HiddenEmptyToggle {
                        count: hidden_empty,
                        expanded: self.switcher.empty_expanded,
                    });
                }
                out
            }
        }
    }

    pub fn visible_models(&self) -> Vec<PickerRow> {
        let needle = self.picker.query.trim().to_ascii_lowercase();
        let matches_query = |m: &ModelEntry| {
            (self.picker_config_mode || !self.is_model_hidden(&m.id))
                && (needle.is_empty()
                    || m.name.to_ascii_lowercase().contains(&needle)
                    || m.id.to_ascii_lowercase().contains(&needle)
                    || m.family.to_ascii_lowercase().contains(&needle))
        };

        let mut rows = Vec::new();
        for pid in &self.pinned_model_ids {
            if let Some(m) = self.models.iter().find(|m| &m.id == pid)
                && matches_query(m)
            {
                rows.push(PickerRow::Model {
                    model: m.clone(),
                    section: "PINNED".to_string(),
                    pinned: true,
                });
            }
        }

        let mut by_family: BTreeMap<String, Vec<ModelEntry>> = BTreeMap::new();
        let mut leaving: Vec<ModelEntry> = Vec::new();
        for m in &self.models {
            if self.pinned_model_ids.contains(&m.id) || !matches_query(m) {
                continue;
            }
            if m.leaving_soon {
                leaving.push(m.clone());
            } else {
                by_family
                    .entry(m.family.clone())
                    .or_default()
                    .push(m.clone());
            }
        }

        let model_order = self.config.model_effort.model_order.as_deref();
        for (family, mut list) in by_family {
            if let Some(order) = model_order {
                list.sort_by_key(|m| {
                    order
                        .iter()
                        .position(|id| id == &m.id)
                        .unwrap_or(usize::MAX)
                });
            }
            for m in list {
                rows.push(PickerRow::Model {
                    model: m,
                    section: format!("ACTIVE · {family}"),
                    pinned: false,
                });
            }
        }

        if !leaving.is_empty() {
            rows.push(PickerRow::LeavingSoonToggle {
                count: leaving.len(),
                expanded: self.picker.leaving_soon_expanded,
            });
            if self.picker.leaving_soon_expanded {
                for m in leaving {
                    rows.push(PickerRow::Model {
                        model: m,
                        section: "LEAVING SOON".to_string(),
                        pinned: false,
                    });
                }
            }
        }

        rows
    }

    pub fn open_switcher(&mut self, seed: &str, now_ms: u64) {
        self.overlay = ActiveOverlay::SessionSwitcher;
        self.switcher_search_mode = !seed.is_empty();
        self.switcher.open_with_seed(seed, &self.sessions, now_ms);
    }

    pub fn open_model_picker(&mut self) {
        self.overlay = ActiveOverlay::ModelPicker;
        self.picker_config_mode = false;
        self.picker.query.clear();
        self.picker.selected_idx = 0;
        if let Some((desired, active_model_id)) = self
            .active_summary()
            .map(|a| (a.desired_effort, a.model_id.clone()))
        {
            self.picker.preview_effort = desired;
            let rows = self.visible_models();
            if let Some(idx) = rows.iter().position(|r| {
                matches!(r, PickerRow::Model { model, .. } if model.id == active_model_id)
            }) {
                self.picker.selected_idx = idx;
            }
        }
    }

    fn open_rename_modal(&mut self, session_id: String, current_title: String) {
        self.rename_target_id = Some(session_id);
        self.rename_editor.set_text(current_title);
        self.overlay = ActiveOverlay::RenameModal;
    }

    fn open_confirm_delete(&mut self, session_id: String, title: String) {
        self.confirm_delete_target = Some((session_id, title));
        self.overlay = ActiveOverlay::ConfirmDeleteSession;
    }

    pub fn handle_paste(&mut self, raw: &str) {
        match classify_bracketed_paste(raw) {
            PasteOutcome::MediaAttachment(att) => {
                self.queued_attachments.push(att);
                self.status_banner = Some(format!(
                    "Queued attachment ({} total). Use /attach send.",
                    self.queued_attachments.len()
                ));
            }
            PasteOutcome::PlainText(text) => {
                if self.fullscreen_btw
                    || (self.focus == FocusPane::RightDock
                        && self.right_dock_mode == RightDockMode::Btw)
                {
                    self.btw_editor.insert_str(&text);
                } else {
                    self.sync_editor_from_composer();
                    self.editor.insert_str(&text);
                    self.sync_composer_from_editor();
                }
            }
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<HubCommand> {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let (pill, code_hit, pane_info) = {
                    let cache = self.ui_cache.borrow();
                    let pill = cache
                        .scroll_pill_rect
                        .is_some_and(|r| rect_contains(r, col, row));
                    let code_hit = cache
                        .code_copy_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, text)| text.clone());
                    let pane_info = [
                        (0usize, PaneId::LeftSessions),
                        (1usize, PaneId::CenterChat),
                        (2usize, PaneId::RightMargin),
                    ]
                    .into_iter()
                    .find_map(|(i, id)| {
                        let r = cache.pane_rects[i];
                        rect_contains(r, col, row).then_some((id, r))
                    });
                    (pill, code_hit, pane_info)
                };
                if pill {
                    self.scroll_offset_from_bottom = 0;
                    return Vec::new();
                }
                if let Some(code) = code_hit {
                    return vec![HubCommand::CopyOsc52(code)];
                }
                if let Some((pane_id, rect)) = pane_info
                    && let Some(sel) = PaneDragSelection::begin(pane_id, rect, col, row)
                {
                    self.drag_selection = sel;
                }
                Vec::new()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.drag_selection.active {
                    let _ = self.drag_selection.update_drag(col, row);
                }
                Vec::new()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.drag_selection.active {
                    let _ = self.drag_selection.update_drag(col, row);
                    let pane_idx = match self.drag_selection.pane {
                        PaneId::LeftSessions => 0,
                        PaneId::CenterChat | PaneId::ModalPreview => 1,
                        PaneId::RightMargin | PaneId::BtwPane => 2,
                    };
                    let selected = {
                        let cache = self.ui_cache.borrow();
                        self.drag_selection.extract_text(&cache.pane_lines[pane_idx])
                    };
                    self.drag_selection.active = false;
                    if !selected.is_empty() {
                        return vec![HubCommand::CopyOsc52(selected)];
                    }
                }
                Vec::new()
            }
            MouseEventKind::ScrollUp => {
                let over_right = rect_contains(self.ui_cache.borrow().pane_rects[2], col, row);
                if over_right {
                    self.margin_scroll = self.margin_scroll.saturating_sub(3);
                } else {
                    self.scroll_offset_from_bottom =
                        self.scroll_offset_from_bottom.saturating_add(3);
                }
                Vec::new()
            }
            MouseEventKind::ScrollDown => {
                let over_right = rect_contains(self.ui_cache.borrow().pane_rects[2], col, row);
                if over_right {
                    self.margin_scroll = self.margin_scroll.saturating_add(3);
                } else {
                    self.scroll_offset_from_bottom =
                        self.scroll_offset_from_bottom.saturating_sub(3);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        if self.bare_alt.on_key_event(&key, now_ms) {
            self.overlay = if self.overlay == ActiveOverlay::Leader {
                ActiveOverlay::None
            } else {
                ActiveOverlay::Leader
            };
            return Vec::new();
        }
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }

        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q')) {
            if let Some(active) = self.active_summary()
                && matches!(
                    active.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                )
                && matches!(key.code, KeyCode::Char('c'))
            {
                return vec![HubCommand::CancelTurn(active.id.clone())];
            }
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }

        if self.overlay != ActiveOverlay::None {
            if alt && matches!(key.code, KeyCode::Char(' ')) && self.overlay == ActiveOverlay::Leader {
                self.overlay = ActiveOverlay::None;
                return Vec::new();
            }
            return match self.overlay {
                ActiveOverlay::ModelPicker => {
                    if alt {
                        match key.code {
                            KeyCode::Char('p') | KeyCode::Char('P') => {
                                self.overlay = ActiveOverlay::None;
                                return Vec::new();
                            }
                            KeyCode::Char('k') | KeyCode::Char('K') => {
                                return self.toggle_active_lock();
                            }
                            KeyCode::Char('a') | KeyCode::Char('A') => {
                                return self.reply_newest_dialog(0);
                            }
                            KeyCode::Char('d') | KeyCode::Char('D') => {
                                return self.reply_newest_dialog(1);
                            }
                            KeyCode::Char('z') | KeyCode::Char('Z') => {
                                return self.trigger_newest_undo();
                            }
                            _ => {}
                        }
                    }
                    self.handle_picker_key(key)
                }
                ActiveOverlay::SessionSwitcher => {
                    if alt {
                        match key.code {
                            KeyCode::Char('s') | KeyCode::Char('S') => {
                                self.overlay = ActiveOverlay::None;
                                return Vec::new();
                            }
                            KeyCode::Char('x') | KeyCode::Char('X') => {
                                return self.archive_selected_switcher_session();
                            }
                            _ => {}
                        }
                    }
                    self.handle_switcher_key(key, now_ms)
                }
                ActiveOverlay::ToastInbox => {
                    if alt && matches!(key.code, KeyCode::Char('i') | KeyCode::Char('I')) {
                        self.overlay = ActiveOverlay::None;
                        return Vec::new();
                    }
                    self.handle_inbox_key(key)
                }
                ActiveOverlay::Leader => self.handle_leader_key(key, now_ms),
                ActiveOverlay::KeymapHelp => {
                    if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter) {
                        self.overlay = ActiveOverlay::None;
                    }
                    Vec::new()
                }
                ActiveOverlay::ElicitationModal => self.handle_elicitation_key(key),
                ActiveOverlay::TopicsModal => self.handle_topics_key(key),
                ActiveOverlay::UsedModal => self.handle_used_key(key),
                ActiveOverlay::ConfirmDeleteSession => self.handle_confirm_delete_key(key),
                ActiveOverlay::RenameModal => self.handle_rename_key(key),
                ActiveOverlay::AttachmentPreview => self.handle_attachment_preview_key(key),
                ActiveOverlay::SavedAcpSessions => self.handle_saved_sessions_key(key),
                ActiveOverlay::None => unreachable!(),
            };
        }

        if alt {
            match key.code {
                KeyCode::Enter if self.focus == FocusPane::CenterComposer => {
                    return self.submit_composer(PromptDelivery::SteerInterrupt, now_ms);
                }
                KeyCode::Char(' ') => {
                    self.overlay = ActiveOverlay::Leader;
                    return Vec::new();
                }
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    self.open_switcher("", now_ms);
                    return Vec::new();
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.open_switcher("/", now_ms);
                    return Vec::new();
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    self.open_switcher("@", now_ms);
                    return Vec::new();
                }
                KeyCode::Char('p') | KeyCode::Char('P') => {
                    self.open_model_picker();
                    return Vec::new();
                }
                KeyCode::Char('i') | KeyCode::Char('I') => {
                    self.inbox_selected_idx = 0;
                    self.overlay = ActiveOverlay::ToastInbox;
                    return Vec::new();
                }
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    return self.cycle_active_mode();
                }
                KeyCode::Char(',') => {
                    self.show_left_sidebar = !self.show_left_sidebar;
                    return Vec::new();
                }
                KeyCode::Char('.') => {
                    self.show_right_dock = !self.show_right_dock;
                    return Vec::new();
                }
                KeyCode::Char('h') | KeyCode::Char('H') => {
                    self.show_left_sidebar = true;
                    self.focus = FocusPane::LeftSessions;
                    let live_len = self.unarchived_sessions().len();
                    if live_len > 0 && self.left_cursor_idx >= live_len {
                        self.left_cursor_idx = live_len - 1;
                    }
                    return Vec::new();
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.show_right_dock = true;
                    self.focus = FocusPane::RightDock;
                    return Vec::new();
                }
                KeyCode::Char('b') | KeyCode::Char('B') => {
                    if self.focus == FocusPane::CenterComposer
                        || (self.focus == FocusPane::RightDock
                            && self.right_dock_mode == RightDockMode::Btw)
                        || self.fullscreen_btw
                    {
                        self.show_right_dock = true;
                        self.right_dock_mode = match self.right_dock_mode {
                            RightDockMode::Margin => RightDockMode::Btw,
                            RightDockMode::Btw => RightDockMode::Margin,
                        };
                        return Vec::new();
                    }
                }
                KeyCode::Char('f') | KeyCode::Char('F') => {
                    self.fullscreen_btw = !self.fullscreen_btw;
                    if self.fullscreen_btw {
                        self.right_dock_mode = RightDockMode::Btw;
                    }
                    return Vec::new();
                }
                KeyCode::Char('j') | KeyCode::Char('J') | KeyCode::Down => {
                    return self.cycle_session(1);
                }
                KeyCode::Char('k') | KeyCode::Char('K') => {
                    if shift {
                        return self.toggle_active_lock();
                    }
                    return self.cycle_session(-1);
                }
                KeyCode::Up => {
                    return self.cycle_session(-1);
                }
                KeyCode::Char(']') => {
                    return self.cycle_model(1);
                }
                KeyCode::Char('[') => {
                    return self.cycle_model(-1);
                }
                KeyCode::Char('m') | KeyCode::Char('M') => {
                    return self.cycle_active_effort();
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some(id) = self.active_session_id.clone() {
                        return vec![HubCommand::ArchiveSession(id)];
                    }
                    return Vec::new();
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    return self.reply_newest_dialog(0);
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    if !self.pending_dialogs.is_empty() {
                        return self.reply_newest_dialog(1);
                    }
                    if let Some(active) = self.active_summary().cloned() {
                        self.confirm_delete_target = Some((active.id, active.title));
                        self.overlay = ActiveOverlay::ConfirmDeleteSession;
                    }
                    return Vec::new();
                }
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    return self.trigger_newest_undo();
                }
                _ => {}
            }
        }

        self.handle_workspace_key(key, now_ms)
    }

    fn handle_elicitation_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
            if let Some(req) = self.pending_elicitations.first() {
                return vec![HubCommand::ReplyElicitation {
                    request_id: req.request_id.clone(),
                    req: ElicitationReplyRequest {
                        action: ElicitationReplyAction::Decline,
                        values: BTreeMap::new(),
                    },
                }];
            }
            self.overlay = ActiveOverlay::None;
            return Vec::new();
        }
        let field_count = self
            .pending_elicitations
            .first()
            .map(|r| r.fields.len())
            .unwrap_or(0);
        match key.code {
            KeyCode::Esc => {
                if let Some(req) = self.pending_elicitations.first() {
                    return vec![HubCommand::ReplyElicitation {
                        request_id: req.request_id.clone(),
                        req: ElicitationReplyRequest {
                            action: ElicitationReplyAction::Cancel,
                            values: BTreeMap::new(),
                        },
                    }];
                }
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Tab | KeyCode::Down => {
                self.commit_current_elic_editor();
                if field_count > 0 {
                    self.elic_field_idx = (self.elic_field_idx + 1) % field_count;
                    self.load_current_elic_editor();
                }
                Vec::new()
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.commit_current_elic_editor();
                if field_count > 0 {
                    self.elic_field_idx = (self.elic_field_idx + field_count - 1) % field_count;
                    self.load_current_elic_editor();
                }
                Vec::new()
            }
            KeyCode::Enter => {
                self.commit_current_elic_editor();
                if let Some(req) = self.pending_elicitations.first() {
                    return vec![HubCommand::ReplyElicitation {
                        request_id: req.request_id.clone(),
                        req: ElicitationReplyRequest {
                            action: ElicitationReplyAction::Accept,
                            values: self.elic_values.clone(),
                        },
                    }];
                }
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Char(' ') => {
                if let Some(field) = self
                    .pending_elicitations
                    .first()
                    .and_then(|r| r.fields.get(self.elic_field_idx))
                    .cloned()
                {
                    match field.kind {
                        ElicitFieldKind::Boolean => {
                            let cur = self
                                .elic_values
                                .get(&field.name)
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false);
                            self.elic_values
                                .insert(field.name, serde_json::Value::Bool(!cur));
                            return Vec::new();
                        }
                        ElicitFieldKind::Enum { options, multi } if !options.is_empty() => {
                            if !multi {
                                let cur = self
                                    .elic_values
                                    .get(&field.name)
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("");
                                let idx = options.iter().position(|o| o == cur).unwrap_or(0);
                                let next = options[(idx + 1) % options.len()].clone();
                                self.elic_values
                                    .insert(field.name, serde_json::Value::String(next));
                            }
                            return Vec::new();
                        }
                        _ => {}
                    }
                }
                self.elic_text_editor.insert_char(' ');
                self.commit_current_elic_editor();
                Vec::new()
            }
            _ => {
                if apply_readline_key(&mut self.elic_text_editor, key) {
                    self.commit_current_elic_editor();
                    return Vec::new();
                }
                if let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    self.elic_text_editor.insert_char(ch);
                    self.commit_current_elic_editor();
                }
                Vec::new()
            }
        }
    }

    fn handle_topics_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self
            .active_summary()
            .map(|s| s.margin.topics.len())
            .unwrap_or(0);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.overlay = ActiveOverlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.topics_cursor_idx = (self.topics_cursor_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.topics_cursor_idx = self.topics_cursor_idx.saturating_sub(1);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_used_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let items = self.active_used_items();
        let len = items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = ActiveOverlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.margin_scroll = (self.margin_scroll + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.margin_scroll = self.margin_scroll.saturating_sub(1);
            }
            KeyCode::Char('@') | KeyCode::Char('y') | KeyCode::Enter => {
                let idx = self.margin_scroll.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx) {
                    let cwd = self
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .unwrap_or(self.default_cwd.as_str());
                    let rel = format_paste_path(raw_path, cwd);
                    self.sync_editor_from_composer();
                    self.editor.insert_str(&format!("@{rel} "));
                    self.sync_composer_from_editor();
                }
                self.overlay = ActiveOverlay::None;
                self.focus = FocusPane::CenterComposer;
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_confirm_delete_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.overlay = ActiveOverlay::None;
                if let Some((sid, _)) = self.confirm_delete_target.take() {
                    return vec![HubCommand::DeleteSession(sid)];
                }
                Vec::new()
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.confirm_delete_target = None;
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_rename_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.rename_target_id = None;
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Enter => {
                let title = self.rename_editor.text.trim().to_string();
                let target = self.rename_target_id.take();
                self.overlay = ActiveOverlay::None;
                if let Some(session_id) = target
                    && !title.is_empty()
                {
                    return vec![HubCommand::RenameSession { session_id, title }];
                }
                Vec::new()
            }
            _ => {
                if !apply_readline_key(&mut self.rename_editor, key)
                    && let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    self.rename_editor.insert_char(ch);
                }
                Vec::new()
            }
        }
    }

    fn handle_attachment_preview_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.queued_attachments.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.overlay = ActiveOverlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Right => {
                if len > 0 {
                    self.preview_attachment_idx = (self.preview_attachment_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up | KeyCode::Left => {
                self.preview_attachment_idx = self.preview_attachment_idx.saturating_sub(1);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_saved_sessions_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.saved_acp_sessions.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.saved_sessions_cursor_idx =
                        (self.saved_sessions_cursor_idx + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.saved_sessions_cursor_idx = self.saved_sessions_cursor_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Enter => {
                let idx = self.saved_sessions_cursor_idx.min(len.saturating_sub(1));
                self.overlay = ActiveOverlay::None;
                if let Some(entry) = self.saved_acp_sessions.get(idx) {
                    return vec![HubCommand::AgyCommand(
                        AgyCommandRequest::LoadSavedSession {
                            acp_session_id: entry.acp_session_id.clone(),
                            cwd: entry.cwd.clone(),
                        },
                    )];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_leader_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        match key.code {
            KeyCode::Char('?') => {
                self.leader_pinned = !self.leader_pinned;
                if !self.leader_pinned {
                    self.overlay = ActiveOverlay::None;
                }
                return Vec::new();
            }
            KeyCode::Char('1') => {
                self.leader_group_filter = if self.leader_group_filter == Some(1) {
                    None
                } else {
                    Some(1)
                };
                return Vec::new();
            }
            KeyCode::Char('2') => {
                self.leader_group_filter = if self.leader_group_filter == Some(2) {
                    None
                } else {
                    Some(2)
                };
                return Vec::new();
            }
            KeyCode::Char('3') => {
                self.leader_group_filter = if self.leader_group_filter == Some(3) {
                    None
                } else {
                    Some(3)
                };
                return Vec::new();
            }
            KeyCode::Char('0') => {
                self.leader_group_filter = None;
                return Vec::new();
            }
            _ => {}
        }

        self.overlay = ActiveOverlay::None;
        match key.code {
            KeyCode::Char('s') => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            KeyCode::Char('n') => {
                self.open_switcher("/", now_ms);
                Vec::new()
            }
            KeyCode::Char('w') => {
                self.open_switcher("@", now_ms);
                Vec::new()
            }
            KeyCode::Char('p') => {
                self.open_model_picker();
                Vec::new()
            }
            KeyCode::Char('i') => {
                self.overlay = ActiveOverlay::ToastInbox;
                Vec::new()
            }
            KeyCode::Char('k') => self.toggle_active_lock(),
            KeyCode::Char('b') => {
                self.right_dock_mode = match self.right_dock_mode {
                    RightDockMode::Margin => RightDockMode::Btw,
                    RightDockMode::Btw => RightDockMode::Margin,
                };
                Vec::new()
            }
            KeyCode::Char('f') => {
                self.fullscreen_btw = !self.fullscreen_btw;
                if self.fullscreen_btw {
                    self.right_dock_mode = RightDockMode::Btw;
                }
                Vec::new()
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                vec![HubCommand::Quit]
            }
            _ => Vec::new(),
        }
    }

    fn selected_switcher_session(&self, items: &[DisplaySwitcherItem]) -> Option<(String, String)> {
        let idx = self
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        match items.get(idx)? {
            DisplaySwitcherItem::Session { row, summary } if !row.tombstoned => {
                let title = summary
                    .as_ref()
                    .map(|s| s.title.clone())
                    .unwrap_or_default();
                Some((row.session_id.clone(), title))
            }
            _ => None,
        }
    }

    fn handle_switcher_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let items = self.build_switcher_items();
        let item_len = items.len();

        if ctrl {
            match key.code {
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    self.switcher.flush_pending(now_ms);
                    return Vec::new();
                }
                KeyCode::Char('e') | KeyCode::Char('E') => {
                    self.switcher.toggle_empty_expanded(&self.sessions);
                    return Vec::new();
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    if self.switcher_search_mode {
                        let mut ed = TextEditor::with_text(self.switcher.query.clone());
                        ed.delete_word_back();
                        self.switcher.set_query(ed.text, &self.sessions, now_ms);
                        return Vec::new();
                    }
                    return self.archive_selected_switcher_session();
                }
                KeyCode::Char('u') | KeyCode::Char('U') if self.switcher_search_mode => {
                    self.switcher
                        .set_query(String::new(), &self.sessions, now_ms);
                    return Vec::new();
                }
                _ => {}
            }
        }

        if self.switcher_search_mode {
            match key.code {
                KeyCode::Esc => {
                    if !self.switcher.query.is_empty() {
                        self.switcher
                            .set_query(String::new(), &self.sessions, now_ms);
                    }
                    self.switcher_search_mode = false;
                    Vec::new()
                }
                KeyCode::Up => {
                    self.switcher.touch_interaction(now_ms);
                    if item_len == 0 {
                        self.switcher.selected_idx = 0;
                    } else {
                        self.switcher.selected_idx =
                            self.switcher.selected_idx.min(item_len - 1).saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Down => {
                    self.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    let mut q = self.switcher.query.clone();
                    q.pop();
                    self.switcher.set_query(q, &self.sessions, now_ms);
                    Vec::new()
                }
                KeyCode::Enter => self.activate_selected_switcher_item(&items),
                KeyCode::Char(ch) if !ctrl => {
                    let mut q = self.switcher.query.clone();
                    q.push(ch);
                    self.switcher.set_query(q, &self.sessions, now_ms);
                    Vec::new()
                }
                _ => Vec::new(),
            }
        } else {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlay = ActiveOverlay::None;
                    Vec::new()
                }
                KeyCode::Char('/') => {
                    self.switcher_search_mode = true;
                    Vec::new()
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.switcher.touch_interaction(now_ms);
                    if item_len == 0 {
                        self.switcher.selected_idx = 0;
                    } else {
                        self.switcher.selected_idx =
                            self.switcher.selected_idx.min(item_len - 1).saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    self.switcher.selected_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    self.switcher.selected_idx = item_len.saturating_sub(1);
                    Vec::new()
                }
                KeyCode::Char('p') => {
                    self.switcher.preview_expanded_narrow = !self.switcher.preview_expanded_narrow;
                    Vec::new()
                }
                KeyCode::Char('n') => {
                    self.open_switcher("/", now_ms);
                    Vec::new()
                }
                KeyCode::Char('f') => {
                    let parent_id = self
                        .selected_switcher_session(&items)
                        .map(|(id, _)| id)
                        .or_else(|| self.active_session_id.clone());
                    let cwd = self
                        .active_summary()
                        .map(|s| s.cwd.clone())
                        .unwrap_or_else(|| self.default_cwd.clone());
                    self.overlay = ActiveOverlay::None;
                    vec![HubCommand::CreateSession(CreateSessionRequest {
                        cwd,
                        title: None,
                        auto_worktree_slug: None,
                        parent_id,
                        model_id: self.active_summary().map(|s| s.model_id.clone()),
                    })]
                }
                KeyCode::Char('r') => {
                    if let Some((sid, title)) = self.selected_switcher_session(&items) {
                        self.open_rename_modal(sid, title);
                    }
                    Vec::new()
                }
                KeyCode::Char('x') => self.archive_selected_switcher_session(),
                KeyCode::Char('D') if shift || key.code == KeyCode::Char('D') => {
                    if let Some((sid, title)) = self.selected_switcher_session(&items) {
                        self.open_confirm_delete(sid, title);
                    }
                    Vec::new()
                }
                KeyCode::Enter => self.activate_selected_switcher_item(&items),
                KeyCode::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
                    if let Some(target_id) = self.switcher.try_digit_jump(ch, &self.sessions) {
                        self.overlay = ActiveOverlay::None;
                        self.scroll_offset_from_bottom = 0;
                        return vec![
                            HubCommand::ActivateSession(target_id.clone()),
                            HubCommand::LoadSessionDetail(target_id),
                        ];
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
    }

    fn activate_selected_switcher_item(
        &mut self,
        items: &[DisplaySwitcherItem],
    ) -> Vec<HubCommand> {
        let idx = self
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        let Some(selected) = items.get(idx) else {
            return Vec::new();
        };
        match selected {
            DisplaySwitcherItem::Session { row, .. } => {
                if row.tombstoned {
                    return Vec::new();
                }
                self.overlay = ActiveOverlay::None;
                self.scroll_offset_from_bottom = 0;
                vec![
                    HubCommand::ActivateSession(row.session_id.clone()),
                    HubCommand::LoadSessionDetail(row.session_id.clone()),
                ]
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                self.overlay = ActiveOverlay::None;
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd: cwd.clone(),
                    title: None,
                    auto_worktree_slug: slug.clone(),
                    parent_id: None,
                    model_id: self.active_summary().map(|s| s.model_id.clone()),
                })]
            }
            DisplaySwitcherItem::WebChat(entry) => {
                self.overlay = ActiveOverlay::None;
                vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid: entry.id.clone(),
                    cwd: self.default_cwd.clone(),
                })]
            }
            DisplaySwitcherItem::ActionCmd { id, .. } => {
                self.overlay = ActiveOverlay::None;
                match *id {
                    "new" => vec![HubCommand::CreateSession(CreateSessionRequest {
                        cwd: self.default_cwd.clone(),
                        title: None,
                        auto_worktree_slug: None,
                        parent_id: None,
                        model_id: None,
                    })],
                    "btw" => {
                        self.right_dock_mode = match self.right_dock_mode {
                            RightDockMode::Margin => RightDockMode::Btw,
                            RightDockMode::Btw => RightDockMode::Margin,
                        };
                        Vec::new()
                    }
                    "model" => {
                        self.open_model_picker();
                        Vec::new()
                    }
                    "inbox" => {
                        self.overlay = ActiveOverlay::ToastInbox;
                        Vec::new()
                    }
                    "keys" => {
                        self.overlay = ActiveOverlay::KeymapHelp;
                        Vec::new()
                    }
                    "lock" => self.toggle_active_lock(),
                    "archive" => self
                        .active_session_id
                        .clone()
                        .map(|sid| vec![HubCommand::ArchiveSession(sid)])
                        .unwrap_or_default(),
                    "quit" => {
                        self.should_quit = true;
                        vec![HubCommand::Quit]
                    }
                    _ => Vec::new(),
                }
            }
            DisplaySwitcherItem::HiddenEmptyToggle { .. } => {
                self.switcher.toggle_empty_expanded(&self.sessions);
                Vec::new()
            }
        }
    }

    fn archive_selected_switcher_session(&mut self) -> Vec<HubCommand> {
        let items = self.build_switcher_items();
        let idx = self
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        if let Some(DisplaySwitcherItem::Session { row, .. }) = items.get(idx)
            && !row.tombstoned
        {
            return vec![HubCommand::ArchiveSession(row.session_id.clone())];
        }
        Vec::new()
    }

    fn handle_picker_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let rows = self.visible_models();
        let row_len = rows.len();

        if self.picker_config_mode {
            match key.code {
                KeyCode::Enter | KeyCode::Char('c') | KeyCode::Esc => {
                    self.picker_config_mode = false;
                    return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if row_len > 0 {
                        self.picker.selected_idx =
                            (self.picker.selected_idx + 1).min(row_len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if row_len > 0 {
                        self.picker.selected_idx = self
                            .picker
                            .selected_idx
                            .min(row_len - 1)
                            .saturating_sub(1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('h') | KeyCode::Char(' ') => {
                    let idx = self.picker.selected_idx.min(row_len.saturating_sub(1));
                    if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                        if let Some(pos) = self
                            .config
                            .model_effort
                            .hidden_models
                            .iter()
                            .position(|id| id == &model.id)
                        {
                            self.config.model_effort.hidden_models.remove(pos);
                        } else {
                            self.config
                                .model_effort
                                .hidden_models
                                .push(model.id.clone());
                        }
                    }
                    return Vec::new();
                }
                KeyCode::Char('J') | KeyCode::Char('K') => {
                    let idx = self.picker.selected_idx.min(row_len.saturating_sub(1));
                    if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                        let order = self
                            .config
                            .model_effort
                            .model_order
                            .get_or_insert_with(|| {
                                self.models.iter().map(|m| m.id.clone()).collect()
                            });
                        if let Some(pos) = order.iter().position(|id| id == &model.id) {
                            let target = if key.code == KeyCode::Char('J') {
                                (pos + 1).min(order.len().saturating_sub(1))
                            } else {
                                pos.saturating_sub(1)
                            };
                            order.swap(pos, target);
                        }
                    }
                    return Vec::new();
                }
                _ => return Vec::new(),
            }
        }

        if ctrl {
            match key.code {
                KeyCode::Char('m') | KeyCode::Char('M') => {
                    return self.cycle_active_mode();
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.picker.leaving_soon_expanded = !self.picker.leaving_soon_expanded;
                    return Vec::new();
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Up => {
                if row_len > 0 {
                    self.picker.selected_idx = self
                        .picker
                        .selected_idx
                        .min(row_len - 1)
                        .saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Down => {
                if row_len > 0 {
                    self.picker.selected_idx =
                        (self.picker.selected_idx + 1).min(row_len - 1);
                }
                Vec::new()
            }
            KeyCode::Left => {
                let idx = EffortLevel::ALL
                    .iter()
                    .position(|e| *e == self.picker.preview_effort)
                    .unwrap_or(2);
                self.picker.preview_effort = EffortLevel::ALL[idx.saturating_sub(1)];
                Vec::new()
            }
            KeyCode::Right => {
                let idx = EffortLevel::ALL
                    .iter()
                    .position(|e| *e == self.picker.preview_effort)
                    .unwrap_or(2);
                self.picker.preview_effort = EffortLevel::ALL[(idx + 1).min(3)];
                Vec::new()
            }
            KeyCode::Backspace => {
                self.picker.query.pop();
                self.picker.selected_idx = 0;
                Vec::new()
            }
            KeyCode::Enter => {
                let idx = self.picker.selected_idx.min(row_len.saturating_sub(1));
                let Some(row) = rows.get(idx) else {
                    return Vec::new();
                };
                match row {
                    PickerRow::LeavingSoonToggle { .. } => {
                        self.picker.leaving_soon_expanded = !self.picker.leaving_soon_expanded;
                        Vec::new()
                    }
                    PickerRow::Model { model, .. } => {
                        let Some(sid) = self.active_session_id.clone() else {
                            return Vec::new();
                        };
                        let force_seq = if shift { Some(self.last_seq) } else { None };
                        self.overlay = ActiveOverlay::None;
                        vec![HubCommand::UpdateModel {
                            session_id: sid,
                            req: UpdateModelRequest {
                                model_id: Some(model.id.clone()),
                                desired_effort: Some(self.picker.preview_effort),
                                mode: None,
                                toggle_lock: false,
                                toggle_pin_model_id: None,
                                force_interrupt_expected_seq: force_seq,
                            },
                        }]
                    }
                }
            }
            KeyCode::Char('c') if self.picker.query.is_empty() => {
                self.picker_config_mode = true;
                Vec::new()
            }
            KeyCode::Char('l') if self.picker.query.is_empty() => self.toggle_active_lock(),
            KeyCode::Char('f') if self.picker.query.is_empty() => {
                let idx = self.picker.selected_idx.min(row_len.saturating_sub(1));
                if let Some(PickerRow::Model { model, .. }) = rows.get(idx)
                    && let Some(sid) = self.active_session_id.clone()
                {
                    return vec![HubCommand::UpdateModel {
                        session_id: sid,
                        req: UpdateModelRequest {
                            model_id: None,
                            desired_effort: None,
                            mode: None,
                            toggle_lock: false,
                            toggle_pin_model_id: Some(model.id.clone()),
                            force_interrupt_expected_seq: None,
                        },
                    }];
                }
                Vec::new()
            }
            KeyCode::Char(ch) => {
                self.picker.query.push(ch);
                self.picker.selected_idx = 0;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_inbox_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.toast_inbox.len();
        match key.code {
            KeyCode::Esc => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Up => {
                if len > 0 {
                    self.inbox_selected_idx =
                        self.inbox_selected_idx.min(len - 1).saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Down => {
                if len > 0 {
                    self.inbox_selected_idx = (self.inbox_selected_idx + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Enter => {
                let idx = self.inbox_selected_idx.min(len.saturating_sub(1));
                if let Some(rec) = self.toast_inbox.get(idx)
                    && !rec.resolved
                    && let Some(act) = rec.actions.first()
                {
                    return vec![HubCommand::ReplyToastAction {
                        toast_id: rec.id.clone(),
                        req: ActionReplyRequest {
                            action_id: act.id.clone(),
                            undo_token: act.undo_token.clone(),
                        },
                    }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_left_sidebar_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let live: Vec<(String, String, String)> = self
            .sessions
            .iter()
            .filter(|s| !s.archived)
            .map(|s| (s.id.clone(), s.title.clone(), s.cwd.clone()))
            .collect();
        let len = live.len();
        let clamped = if len == 0 {
            0
        } else {
            self.left_cursor_idx.min(len - 1)
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.left_cursor_idx = (clamped + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.left_cursor_idx = clamped.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.left_cursor_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.left_cursor_idx = len.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('v') => {
                if let Some((id, _, _)) = live.get(clamped) {
                    self.visual_select.toggle(id.clone());
                }
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('l') => {
                self.focus = FocusPane::CenterComposer;
                if let Some((id, _, _)) = live.get(clamped) {
                    self.scroll_offset_from_bottom = 0;
                    return vec![
                        HubCommand::ActivateSession(id.clone()),
                        HubCommand::LoadSessionDetail(id.clone()),
                    ];
                }
                Vec::new()
            }
            KeyCode::Char('x') => {
                if self.visual_select.is_active() {
                    let keys: Vec<String> = live.iter().map(|(id, _, _)| id.clone()).collect();
                    let cmds: Vec<HubCommand> = self
                        .visual_select
                        .resolve_indices(&keys, clamped)
                        .into_iter()
                        .filter_map(|i| keys.get(i).cloned())
                        .map(HubCommand::ArchiveSession)
                        .collect();
                    self.visual_select.clear();
                    return cmds;
                }
                live.get(clamped)
                    .map(|(id, _, _)| vec![HubCommand::ArchiveSession(id.clone())])
                    .unwrap_or_default()
            }
            KeyCode::Char('D') => {
                if let Some((id, title, _)) = live.get(clamped) {
                    self.open_confirm_delete(id.clone(), title.clone());
                }
                Vec::new()
            }
            KeyCode::Char('r') => {
                if let Some((id, title, _)) = live.get(clamped) {
                    self.open_rename_modal(id.clone(), title.clone());
                }
                Vec::new()
            }
            KeyCode::Char('n') => {
                self.open_switcher("/", now_ms);
                Vec::new()
            }
            KeyCode::Char('f') => {
                let (parent_id, cwd) = live
                    .get(clamped)
                    .map(|(id, _, cwd)| (Some(id.clone()), cwd.clone()))
                    .unwrap_or_else(|| (self.active_session_id.clone(), self.default_cwd.clone()));
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id,
                    model_id: self.active_summary().map(|s| s.model_id.clone()),
                })]
            }
            KeyCode::Esc => {
                if self.visual_select.is_active() {
                    self.visual_select.clear();
                } else {
                    self.focus = FocusPane::CenterComposer;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_right_dock_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        if self.right_dock_mode == RightDockMode::Btw || self.fullscreen_btw {
            return self.handle_btw_key(key);
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.margin_scroll = self.margin_scroll.saturating_add(1);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.margin_scroll = self.margin_scroll.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.margin_scroll = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.margin_scroll = usize::MAX / 2;
                Vec::new()
            }
            KeyCode::Char('t') => {
                self.topics_cursor_idx = 0;
                self.overlay = ActiveOverlay::TopicsModal;
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='7') => {
                self.used_cursor_idx = (ch as u8 - b'1') as usize;
                self.margin_scroll = 0;
                self.overlay = ActiveOverlay::UsedModal;
                Vec::new()
            }
            KeyCode::Char('r') => self
                .active_session_id
                .clone()
                .map(|id| vec![HubCommand::LoadSessionDetail(id)])
                .unwrap_or_default(),
            KeyCode::Esc | KeyCode::Char('h') => {
                self.focus = FocusPane::CenterComposer;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_btw_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let Some(sid) = self.active_session_id.clone() else {
            return Vec::new();
        };
        let active_tab = self
            .active_detail
            .as_ref()
            .and_then(|d| d.active_btw_tab.clone())
            .unwrap_or_else(|| "btw-1".to_string());

        if ctrl {
            match key.code {
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    if !self.btw_editor.text.is_empty() {
                        self.btw_editor.delete_word_back();
                        return Vec::new();
                    }
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::CloseTab { tab_id: active_tab },
                    }];
                }
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::NewTab { model_id: None },
                    }];
                }
                KeyCode::Char('p') | KeyCode::Char('P') => {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::PromoteTab { tab_id: active_tab },
                    }];
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    if let Some(tabs) = self.active_detail.as_ref().map(|d| &d.btw_tabs)
                        && !tabs.is_empty()
                    {
                        let cur = tabs.iter().position(|t| t.id == active_tab).unwrap_or(0);
                        let delta = if key.code == KeyCode::PageDown {
                            1
                        } else {
                            tabs.len() - 1
                        };
                        let next_id = tabs[(cur + delta) % tabs.len()].id.clone();
                        return vec![HubCommand::BtwAction {
                            session_id: sid,
                            req: BtwActionRequest::SelectTab { tab_id: next_id },
                        }];
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => {
                if self.fullscreen_btw {
                    self.fullscreen_btw = false;
                } else {
                    self.focus = FocusPane::CenterComposer;
                }
                Vec::new()
            }
            KeyCode::Enter if shift => {
                self.btw_editor.insert_newline();
                Vec::new()
            }
            KeyCode::Enter => {
                let Some(text) = self.btw_editor.take_submitted() else {
                    return Vec::new();
                };
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        text,
                        btw_tab_id: Some(active_tab),
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
            _ => {
                if !apply_readline_key(&mut self.btw_editor, key)
                    && let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    self.btw_editor.insert_char(ch);
                }
                Vec::new()
            }
        }
    }

    fn dispatch_slash_command(&mut self, cmd: SlashCommand, now_ms: u64) -> Vec<HubCommand> {
        let drains = command_drains_attachments(&cmd);
        match cmd {
            SlashCommand::Agy(action) => match action {
                AgyCmdAction::Status => vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)],
                AgyCmdAction::Sessions => {
                    self.open_switcher("", now_ms);
                    vec![HubCommand::AgyCommand(AgyCommandRequest::ListSavedSessions {
                        cwd: self.default_cwd.clone(),
                    })]
                }
                AgyCmdAction::Login => {
                    self.status_banner = Some("Checking Antigravity auth status...".to_string());
                    vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)]
                }
                AgyCmdAction::Logout => vec![HubCommand::AgyCommand(AgyCommandRequest::Logout)],
                AgyCmdAction::Mode(m) => self
                    .active_session_id
                    .clone()
                    .map(|sid| {
                        vec![HubCommand::UpdateModel {
                            session_id: sid,
                            req: UpdateModelRequest {
                                model_id: None,
                                desired_effort: None,
                                mode: Some(m),
                                toggle_lock: false,
                                toggle_pin_model_id: None,
                                force_interrupt_expected_seq: None,
                            },
                        }]
                    })
                    .unwrap_or_default(),
            },
            SlashCommand::Sessions(Some(ws_req)) => vec![HubCommand::WorkspaceAction(ws_req)],
            SlashCommand::Sessions(None) => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            SlashCommand::Switch { query } => {
                self.open_switcher(&query, now_ms);
                Vec::new()
            }
            SlashCommand::Models { query } => {
                self.open_model_picker();
                self.picker.query = query;
                Vec::new()
            }
            SlashCommand::Effort(Some(effort)) => self
                .active_session_id
                .clone()
                .map(|sid| {
                    vec![HubCommand::UpdateModel {
                        session_id: sid,
                        req: UpdateModelRequest {
                            model_id: None,
                            desired_effort: Some(effort),
                            mode: None,
                            toggle_lock: false,
                            toggle_pin_model_id: None,
                            force_interrupt_expected_seq: None,
                        },
                    }]
                })
                .unwrap_or_default(),
            SlashCommand::Effort(None) => self.cycle_active_effort(),
            SlashCommand::Margin(action) => {
                match action {
                    MarginCmdAction::Toggle => self.show_right_dock = !self.show_right_dock,
                    MarginCmdAction::Focus => {
                        self.show_right_dock = true;
                        self.right_dock_mode = RightDockMode::Margin;
                        self.focus = FocusPane::RightDock;
                    }
                    MarginCmdAction::Show => {
                        self.show_right_dock = true;
                        self.right_dock_mode = RightDockMode::Margin;
                    }
                    MarginCmdAction::Hide => self.show_right_dock = false,
                    MarginCmdAction::Refresh => {
                        if let Some(sid) = self.active_session_id.clone() {
                            return vec![HubCommand::LoadSessionDetail(sid)];
                        }
                    }
                }
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Open) => {
                self.overlay = ActiveOverlay::KeymapHelp;
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Pin) => {
                self.leader_pinned = !self.leader_pinned;
                if self.overlay == ActiveOverlay::KeymapHelp {
                    self.overlay = ActiveOverlay::None;
                }
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Close) => {
                self.leader_pinned = false;
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            SlashCommand::Btw { question } => {
                self.show_right_dock = true;
                self.right_dock_mode = RightDockMode::Btw;
                if let Some(q) = question
                    && let Some(sid) = self.active_session_id.clone()
                {
                    let btw_tab = self
                        .active_detail
                        .as_ref()
                        .and_then(|d| d.active_btw_tab.clone())
                        .unwrap_or_else(|| "btw-1".to_string());
                    return vec![HubCommand::SendPrompt {
                        session_id: sid,
                        req: SendPromptRequest {
                            text: q,
                            btw_tab_id: Some(btw_tab),
                            delivery: PromptDelivery::ImmediateOrQueue,
                            attachments: Vec::new(),
                        },
                    }];
                }
                Vec::new()
            }
            SlashCommand::Mode(action) => match action {
                ModeCmdAction::Status => {
                    let msg = self
                        .active_summary()
                        .map(|s| format!("Mode: {:?}", s.mode))
                        .unwrap_or_else(|| "No active session".to_string());
                    self.status_banner = Some(msg);
                    Vec::new()
                }
                ModeCmdAction::Set(mode) => self
                    .active_session_id
                    .clone()
                    .map(|sid| {
                        vec![HubCommand::UpdateModel {
                            session_id: sid,
                            req: UpdateModelRequest {
                                model_id: None,
                                desired_effort: None,
                                mode: Some(mode),
                                toggle_lock: false,
                                toggle_pin_model_id: None,
                                force_interrupt_expected_seq: None,
                            },
                        }]
                    })
                    .unwrap_or_default(),
                ModeCmdAction::Lock => {
                    if self.active_summary().is_some_and(|s| s.model_locked_by.is_none()) {
                        self.toggle_active_lock()
                    } else {
                        self.status_banner = Some("Model is already locked.".to_string());
                        Vec::new()
                    }
                }
                ModeCmdAction::Unlock => {
                    if self.active_summary().is_some_and(|s| s.model_locked_by.is_some()) {
                        self.toggle_active_lock()
                    } else {
                        self.status_banner = Some("Model is already unlocked.".to_string());
                        Vec::new()
                    }
                }
            },
            SlashCommand::AutoCompact(action) => match action {
                AutoCompactCmdAction::Status => {
                    self.status_banner = Some(format!(
                        "AutoCompact: enabled={} threshold={}",
                        self.config.auto_compact.enabled, self.config.auto_compact.threshold_tokens
                    ));
                    Vec::new()
                }
                AutoCompactCmdAction::SetEnabled(enabled) => {
                    self.config.auto_compact.enabled = enabled;
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                AutoCompactCmdAction::SetThreshold(tokens) => {
                    self.config.auto_compact.threshold_tokens = tokens;
                    self.config.normalize();
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
            },
            SlashCommand::Compact => self
                .active_session_id
                .clone()
                .map(|sid| {
                    vec![HubCommand::SendPrompt {
                        session_id: sid,
                        req: SendPromptRequest {
                            text: "/compact".to_string(),
                            btw_tab_id: None,
                            delivery: PromptDelivery::ImmediateOrQueue,
                            attachments: Vec::new(),
                        },
                    }]
                })
                .unwrap_or_default(),
            SlashCommand::Orchestrator { kind, task } => {
                let Some(sid) = self.active_session_id.clone() else {
                    return Vec::new();
                };
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        text: expand_orchestrator_prompt(kind, &task),
                        btw_tab_id: None,
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
            SlashCommand::Details(action) => {
                self.details_expanded = match action {
                    DetailsCmdAction::Toggle => !self.details_expanded,
                    DetailsCmdAction::ExpandAll => true,
                    DetailsCmdAction::CollapseAll => false,
                };
                Vec::new()
            }
            SlashCommand::Attach(attach) => match attach {
                AttachCmd::List => {
                    self.status_banner = Some(format!(
                        "Queued attachments: {}",
                        self.queued_attachments.len()
                    ));
                    Vec::new()
                }
                AttachCmd::QueuePath(path) => {
                    match load_attachment_from_path(Path::new(&path)) {
                        Ok(att) => {
                            self.queued_attachments.push(att);
                            self.status_banner = Some(format!(
                                "Queued {path} ({} total).",
                                self.queued_attachments.len()
                            ));
                        }
                        Err(e) => self.status_banner = Some(e),
                    }
                    Vec::new()
                }
                AttachCmd::Clear => {
                    self.queued_attachments.clear();
                    self.status_banner = Some("Cleared queued attachments.".to_string());
                    Vec::new()
                }
                AttachCmd::Remove(idx) => {
                    if !self.queued_attachments.is_empty() {
                        let i = idx
                            .map(|n| n.saturating_sub(1))
                            .unwrap_or(self.queued_attachments.len() - 1)
                            .min(self.queued_attachments.len() - 1);
                        self.queued_attachments.remove(i);
                    }
                    Vec::new()
                }
                AttachCmd::Send { caption } => {
                    let Some(sid) = self.active_session_id.clone() else {
                        return Vec::new();
                    };
                    let attachments = if drains {
                        std::mem::take(&mut self.queued_attachments)
                    } else {
                        Vec::new()
                    };
                    if attachments.is_empty() {
                        self.status_banner = Some("No queued attachments to send.".to_string());
                        return Vec::new();
                    }
                    vec![HubCommand::SendPrompt {
                        session_id: sid,
                        req: SendPromptRequest {
                            text: caption.unwrap_or_default(),
                            btw_tab_id: None,
                            delivery: PromptDelivery::ImmediateOrQueue,
                            attachments,
                        },
                    }]
                }
            },
            SlashCommand::Clip(target) => {
                let text = self
                    .active_messages()
                    .iter()
                    .rev()
                    .find(|m| matches!(m.role, agy_core::types::MessageRole::Assistant));
                let Some(msg) = text else {
                    return Vec::new();
                };
                let payload = match target {
                    ClipTarget::LastReply => msg.text.clone(),
                    ClipTarget::CodeBlock(idx) => {
                        let blocks: Vec<&str> = msg.text.split("```").skip(1).step_by(2).collect();
                        let pick = idx
                            .map(|n| n.saturating_sub(1))
                            .unwrap_or_else(|| blocks.len().saturating_sub(1));
                        blocks
                            .get(pick)
                            .copied()
                            .unwrap_or(msg.text.as_str())
                            .to_string()
                    }
                };
                vec![HubCommand::CopyOsc52(payload)]
            }
            SlashCommand::View(idx) => {
                let count = self.queued_attachments.len();
                if count == 0 {
                    self.status_banner = Some("No queued attachments.".to_string());
                } else {
                    self.preview_attachment_idx = idx
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or(count - 1)
                        .min(count - 1);
                    self.overlay = ActiveOverlay::AttachmentPreview;
                }
                Vec::new()
            }
            SlashCommand::Gw(action) => match action {
                GwCmdAction::Reload => {
                    self.status_banner = Some("Gemini Web reload requested.".to_string());
                    Vec::new()
                }
                GwCmdAction::Status => {
                    self.status_banner = Some(format!(
                        "Gemini Web URL: {} ({} chats)",
                        self.config.gemini_web.effective_server_url(),
                        self.web_chats.len()
                    ));
                    Vec::new()
                }
                GwCmdAction::Chats => {
                    self.open_switcher("@", now_ms);
                    Vec::new()
                }
                GwCmdAction::Open(cid) => vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid,
                    cwd: self.default_cwd.clone(),
                })],
                GwCmdAction::Save => {
                    self.status_banner = Some("Gemini Web save requested.".to_string());
                    Vec::new()
                }
                GwCmdAction::Config => {
                    self.status_banner = Some(format!(
                        "Gemini Web URL: {}",
                        self.config.gemini_web.effective_server_url()
                    ));
                    Vec::new()
                }
            },
            SlashCommand::GeminiWebConfig(action) => match action {
                GeminiWebConfigAction::Show => {
                    self.status_banner = Some(format!(
                        "GW url={} timeout={}ms",
                        self.config.gemini_web.effective_server_url(),
                        self.config.gemini_web.timeout_ms
                    ));
                    Vec::new()
                }
                GeminiWebConfigAction::Url(u) => {
                    self.config.gemini_web.server_url = u;
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                GeminiWebConfigAction::System(v) => {
                    self.config.gemini_web.include_system_prompt = v;
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                GeminiWebConfigAction::Project(v) => {
                    self.config.gemini_web.include_project_context = v;
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                GeminiWebConfigAction::Custom(text) => {
                    self.config.gemini_web.custom_prompt = text;
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                GeminiWebConfigAction::TimeoutMs(ms) => {
                    self.config.gemini_web.timeout_ms = ms;
                    self.config.normalize();
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
            },
            SlashCommand::GeminiWebStatus => {
                self.status_banner = Some(format!(
                    "Gemini Web URL: {} ({} chats)",
                    self.config.gemini_web.effective_server_url(),
                    self.web_chats.len()
                ));
                Vec::new()
            }
            SlashCommand::Memory(MemoryCmdAction::Status) => {
                self.status_banner = Some("Memory status: synced with hub.".to_string());
                Vec::new()
            }
            SlashCommand::Memory(MemoryCmdAction::Sync) => {
                self.status_banner = Some("Memory sync requested.".to_string());
                Vec::new()
            }
            SlashCommand::DynamicAcp { raw } => {
                let Some(sid) = self.active_session_id.clone() else {
                    return Vec::new();
                };
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        text: raw,
                        btw_tab_id: None,
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
        }
    }

    fn submit_composer(&mut self, delivery: PromptDelivery, now_ms: u64) -> Vec<HubCommand> {
        self.sync_editor_from_composer();
        let text = self.composer.trim().to_string();
        if text.is_empty() {
            return Vec::new();
        }
        let Some(sid) = self.active_session_id.clone() else {
            return Vec::new();
        };
        let _ = self.editor.take_submitted();
        self.composer.clear();
        self.scroll_offset_from_bottom = 0;
        if let Some(parsed) = parse_slash_command(&text, &self.available_commands) {
            return match parsed {
                Ok(cmd) => self.dispatch_slash_command(cmd, now_ms),
                Err(err) => {
                    self.status_banner = Some(err);
                    Vec::new()
                }
            };
        }
        let attachments = std::mem::take(&mut self.queued_attachments);
        vec![HubCommand::SendPrompt {
            session_id: sid,
            req: SendPromptRequest {
                text,
                btw_tab_id: None,
                delivery,
                attachments,
            },
        }]
    }

    fn handle_workspace_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        if self.fullscreen_btw {
            return self.handle_btw_key(key);
        }
        match self.focus {
            FocusPane::LeftSessions => return self.handle_left_sidebar_key(key, now_ms),
            FocusPane::RightDock => return self.handle_right_dock_key(key),
            FocusPane::CenterComposer => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::BackTab => self.cycle_active_mode(),
            KeyCode::End if ctrl => {
                self.scroll_offset_from_bottom = 0;
                Vec::new()
            }
            KeyCode::PageUp => {
                self.scroll_offset_from_bottom = self.scroll_offset_from_bottom.saturating_add(5);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.scroll_offset_from_bottom = self.scroll_offset_from_bottom.saturating_sub(5);
                Vec::new()
            }
            KeyCode::Esc => {
                if self.visual_select.is_active() {
                    self.visual_select.clear();
                } else if self.fullscreen_btw {
                    self.fullscreen_btw = false;
                } else if let Some(active) = self.active_summary()
                    && matches!(
                        active.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    )
                {
                    return vec![HubCommand::CancelTurn(active.id.clone())];
                }
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                self.sync_editor_from_composer();
                self.editor.insert_newline();
                self.sync_composer_from_editor();
                Vec::new()
            }
            KeyCode::Enter if shift => {
                self.sync_editor_from_composer();
                self.editor.insert_newline();
                self.sync_composer_from_editor();
                Vec::new()
            }
            KeyCode::Enter => self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms),
            _ => {
                self.sync_editor_from_composer();
                if apply_readline_key(&mut self.editor, key) {
                    self.sync_composer_from_editor();
                    return Vec::new();
                }
                if let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    self.editor.insert_char(ch);
                    self.sync_composer_from_editor();
                }
                Vec::new()
            }
        }
    }

    fn cycle_session(&mut self, delta: isize) -> Vec<HubCommand> {
        let live: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| !s.archived)
            .map(|s| s.id.clone())
            .collect();
        if live.is_empty() {
            return Vec::new();
        }
        let cur_idx = self
            .active_session_id
            .as_ref()
            .and_then(|id| live.iter().position(|x| x == id))
            .unwrap_or(0);
        let next_idx = (cur_idx as isize + delta).rem_euclid(live.len() as isize) as usize;
        let target = live[next_idx].clone();
        self.scroll_offset_from_bottom = 0;
        vec![
            HubCommand::ActivateSession(target.clone()),
            HubCommand::LoadSessionDetail(target),
        ]
    }

    fn cycle_model(&self, delta: isize) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let candidates: Vec<&ModelEntry> = self
            .models
            .iter()
            .filter(|m| !m.leaving_soon || m.id == active.model_id)
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let cur = candidates
            .iter()
            .position(|m| m.id == active.model_id)
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(candidates.len() as isize) as usize;
        vec![HubCommand::UpdateModel {
            session_id: active.id.clone(),
            req: UpdateModelRequest {
                model_id: Some(candidates[next].id.clone()),
                desired_effort: None,
                mode: None,
                toggle_lock: false,
                toggle_pin_model_id: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn cycle_active_effort(&self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let idx = EffortLevel::ALL
            .iter()
            .position(|e| *e == active.desired_effort)
            .unwrap_or(2);
        let next = EffortLevel::ALL[(idx + 1) % EffortLevel::ALL.len()];
        vec![HubCommand::UpdateModel {
            session_id: active.id.clone(),
            req: UpdateModelRequest {
                model_id: None,
                desired_effort: Some(next),
                mode: None,
                toggle_lock: false,
                toggle_pin_model_id: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn cycle_active_mode(&self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let next: PermissionMode = active.mode.cycle_next();
        vec![HubCommand::UpdateModel {
            session_id: active.id.clone(),
            req: UpdateModelRequest {
                model_id: None,
                desired_effort: None,
                mode: Some(next),
                toggle_lock: false,
                toggle_pin_model_id: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn toggle_active_lock(&self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        vec![HubCommand::UpdateModel {
            session_id: active.id.clone(),
            req: UpdateModelRequest {
                model_id: None,
                desired_effort: None,
                mode: None,
                toggle_lock: true,
                toggle_pin_model_id: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn reply_newest_dialog(&self, option_index: usize) -> Vec<HubCommand> {
        let Some(dlg) = self.pending_dialogs.last() else {
            return Vec::new();
        };
        let Some(choice) = dlg.options.get(option_index) else {
            return Vec::new();
        };
        vec![HubCommand::ReplyDialog {
            request_id: dlg.request_id.clone(),
            choice: choice.clone(),
        }]
    }

    fn trigger_newest_undo(&self) -> Vec<HubCommand> {
        for toast in self.active_toasts.iter().rev() {
            if toast.resolved {
                continue;
            }
            for act in &toast.actions {
                if act.undo_token.is_some() {
                    return vec![HubCommand::ReplyToastAction {
                        toast_id: toast.id.clone(),
                        req: ActionReplyRequest {
                            action_id: act.id.clone(),
                            undo_token: act.undo_token.clone(),
                        },
                    }];
                }
            }
        }
        Vec::new()
    }

    pub fn preview_clamped_effort(&self, model: &ModelEntry) -> EffortLevel {
        clamp_effort(self.picker.preview_effort, &model.supported_efforts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::types::{BtwTab, GitSummary, MarginSummary, MessageRole};
    use crossterm::event::ModifierKeyCode;

    fn sample_session(id: &str, slot: usize, title: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            slot_number: slot,
            title: title.to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/repo".to_string(),
            parent_id: None,
            phase: SessionPhase::Idle,
            started_work_at_ms: None,
            updated_at_ms: 100,
            message_count: 2,
            touched: true,
            archived: false,
            model_id: "m1".to_string(),
            model_name: "Model 1".to_string(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 100,
            max_context_tokens: 100_000,
            git: GitSummary {
                branch: Some("main".to_string()),
                ..Default::default()
            },
            margin: MarginSummary::default(),
            last_message_preview: None,
            ..Default::default()
        }
    }

    #[test]
    fn bare_alt_toggles_leader_and_release_filtered() {
        let mut app = App::new("/tmp".to_string());
        let press_alt = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        );
        let release_alt = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        let _ = app.handle_key(press_alt, 1_000);
        assert_eq!(app.overlay, ActiveOverlay::None);
        let _ = app.handle_key(release_alt, 1_200);
        assert_eq!(app.overlay, ActiveOverlay::Leader);

        let release_x =
            KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Release);
        let _ = app.handle_key(release_x, 1_210);
        assert_eq!(app.overlay, ActiveOverlay::Leader);
    }

    #[test]
    fn slash_attach_send_drains_attachments_only_on_send() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Main");
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        app.queued_attachments.push(AttachmentPayload {
            filename: "a.png".to_string(),
            mime_type: "image/png".to_string(),
            base64_data: "AAAA".to_string(),
        });

        app.composer = "/attachments".to_string();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 10);
        assert_eq!(app.queued_attachments.len(), 1);

        app.composer = "/attach send hello".to_string();
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
        assert!(app.queued_attachments.is_empty());
        assert!(matches!(cmds.as_slice(), [HubCommand::SendPrompt { .. }]));
    }

    #[test]
    fn visible_models_respects_model_order_and_preview_clamp() {
        let mut app = App::new("/tmp".to_string());
        app.models = vec![
            ModelEntry {
                id: "m-a".into(),
                name: "Alpha".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium],
                quota_group_key: None,
                leaving_soon: false,
                ..Default::default()
            },
            ModelEntry {
                id: "m-b".into(),
                name: "Beta".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::High],
                quota_group_key: None,
                leaving_soon: false,
                ..Default::default()
            },
        ];
        app.config.model_effort.model_order = Some(vec!["m-b".into(), "m-a".into()]);
        app.picker.preview_effort = EffortLevel::High;

        let rows = app.visible_models();
        assert_eq!(rows.len(), 2);
        match &rows[0] {
            PickerRow::Model {
                model,
                section,
                pinned,
            } => {
                assert_eq!(model.id, "m-b");
                assert_eq!(section, "ACTIVE · Gemini");
                assert!(!pinned);
            }
            _ => panic!("expected model row"),
        }
        assert_eq!(
            app.preview_clamped_effort(&app.models[0]),
            EffortLevel::Medium
        );
    }

    #[test]
    fn apply_envelope_and_switcher_items_match_core_contracts() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Alpha");
        let cmds = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 1,
                payload: HubPayload::SessionUpsert { session: s1 },
            },
            500,
        );
        assert!(matches!(cmds.as_slice(), [HubCommand::LoadSessionDetail(id)] if id == "s1"));
        app.open_switcher("", 600);
        let items = app.build_switcher_items();
        assert!(matches!(
            items.first(),
            Some(DisplaySwitcherItem::Session { row, summary: Some(_) }) if row.session_id == "s1"
        ));
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::MessageAppended {
                    session_id: "s1".into(),
                    message: ChatMessage {
                        id: "m1".into(),
                        role: MessageRole::Assistant,
                        text: "ok".into(),
                        thought: None,
                        created_at_ms: 700,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                    },
                },
            },
            700,
        );
    }

    #[test]
    fn ctrl_w_context_sensitive_search_vs_normal_vs_btw() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Alpha");
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: vec![BtwTab {
                id: "btw-1".into(),
                index: 1,
                model_name: "M".into(),
                messages: Vec::new(),
                working: false,
                queued_prompts: Vec::new(),
            }],
            active_btw_tab: Some("btw-1".into()),
        });

        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);

        app.open_switcher("hello world", 100);
        assert!(app.switcher_search_mode);
        let cmds = app.handle_key(ctrl_w, 110);
        assert!(cmds.is_empty());
        assert_eq!(app.switcher.query, "hello ");

        app.open_switcher("", 120);
        assert!(!app.switcher_search_mode);
        let cmds = app.handle_key(ctrl_w, 130);
        assert!(matches!(cmds.as_slice(), [HubCommand::ArchiveSession(id)] if id == "s1"));

        app.overlay = ActiveOverlay::None;
        app.focus = FocusPane::RightDock;
        app.right_dock_mode = RightDockMode::Btw;
        app.btw_editor.set_text("foo bar");
        let cmds = app.handle_key(ctrl_w, 140);
        assert!(cmds.is_empty());
        assert_eq!(app.btw_editor.text, "foo ");

        app.btw_editor.clear();
        let cmds = app.handle_key(ctrl_w, 150);
        assert!(matches!(
            cmds.as_slice(),
            [HubCommand::BtwAction {
                session_id,
                req: BtwActionRequest::CloseTab { tab_id },
            }] if session_id == "s1" && tab_id == "btw-1"
        ));
    }

    #[test]
    fn alt_enter_sends_steer_interrupt_and_shortcuts_hidden_by_default() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Main");
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        assert!(!app.shortcuts_visible());
        app.overlay = ActiveOverlay::Leader;
        assert!(app.shortcuts_visible());
        app.overlay = ActiveOverlay::None;
        assert!(!app.shortcuts_visible());

        app.composer = "/keys pin".to_string();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 10);
        assert!(app.leader_pinned);
        assert!(app.shortcuts_visible());

        app.composer = "interrupt now".to_string();
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 20);
        assert!(matches!(
            cmds.as_slice(),
            [HubCommand::SendPrompt {
                session_id,
                req: SendPromptRequest {
                    text,
                    delivery: PromptDelivery::SteerInterrupt,
                    ..
                },
            }] if session_id == "s1" && text == "interrupt now"
        ));
    }

    #[test]
    fn mode_lock_and_unlock_are_idempotent() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Main");
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        app.composer = "/mode lock".to_string();
        let first_lock = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 10);
        assert!(matches!(first_lock.as_slice(), [HubCommand::UpdateModel { req, .. }] if req.toggle_lock));

        app.sessions[0].model_locked_by = Some("user".to_string());
        app.composer = "/mode lock".to_string();
        let second_lock = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
        assert!(second_lock.is_empty());

        app.composer = "/mode unlock".to_string();
        let first_unlock = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 30);
        assert!(matches!(first_unlock.as_slice(), [HubCommand::UpdateModel { req, .. }] if req.toggle_lock));

        app.sessions[0].model_locked_by = None;
        app.composer = "/mode unlock".to_string();
        let second_unlock = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 40);
        assert!(second_unlock.is_empty());
    }

    #[test]
    fn alt_d_denies_pending_dialog_or_opens_confirm_delete() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Main");
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        app.pending_dialogs.push(DialogRequest {
            request_id: "dlg1".to_string(),
            session_id: "s1".to_string(),
            toast_id: "t1".to_string(),
            title: "Allow?".to_string(),
            prompt: "Run cmd?".to_string(),
            options: vec!["Allow".to_string(), "Deny".to_string()],
            created_at_ms: 1,
        });

        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 10);
        assert!(matches!(cmds.as_slice(), [HubCommand::ReplyDialog { request_id, choice }] if request_id == "dlg1" && choice == "Deny"));
        assert_eq!(app.overlay, ActiveOverlay::None);

        app.pending_dialogs.clear();
        let cmds2 = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 20);
        assert!(cmds2.is_empty());
        assert_eq!(app.overlay, ActiveOverlay::ConfirmDeleteSession);
        assert_eq!(app.confirm_delete_target, Some(("s1".to_string(), "Main".to_string())));
    }

    #[test]
    fn blocking_modals_ignore_global_alt_navigation() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "Main");
        let s2 = sample_session("s2", 2, "Second");
        app.sessions = vec![s1.clone(), s2];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        app.overlay = ActiveOverlay::ElicitationModal;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT), 10);
        assert_eq!(app.overlay, ActiveOverlay::ElicitationModal);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT), 11);
        assert_eq!(app.overlay, ActiveOverlay::ElicitationModal);
        assert_eq!(app.active_session_id.as_deref(), Some("s1"));

        app.overlay = ActiveOverlay::ConfirmDeleteSession;
        app.confirm_delete_target = Some(("s1".to_string(), "Main".to_string()));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT), 20);
        assert_eq!(app.overlay, ActiveOverlay::ConfirmDeleteSession);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT), 21);
        assert_eq!(app.overlay, ActiveOverlay::ConfirmDeleteSession);
        assert_eq!(app.active_session_id.as_deref(), Some("s1"));
    }
}
