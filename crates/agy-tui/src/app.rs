use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use agy_core::folders::{
    FolderCandidate, discover_project_folders, expand_folder_query_path,
    filter_and_augment_folders, format_display_path, is_home_dir, normalize_clean_path,
    parse_folder_input,
};
use agy_core::margin::CANONICAL_USED_CATEGORIES;
use agy_core::pi_config::{ChordKey, PiAgyConfig, matches_keymap_str};
use agy_core::picker_state::{
    PickerConfigTab, clamp_effort, group_models_by_provider, is_non_reasoning_orchestrator_id,
    matches_model_query, move_item_in_order, move_within_group_order, snap_effort, step_effort_opt,
};
use agy_core::switcher_state::{
    SwitcherMode, SwitcherRow, SwitcherState, parse_switcher_query, should_auto_reap_on_switch_away,
};
use agy_core::types::{
    ActionReplyRequest, AgyCommandRequest, AttachmentPayload, BootstrapResponse, BtwActionRequest,
    ChatMessage, CreateSessionRequest, DialogRequest, EffortLevel, ElicitFieldKind,
    ElicitationReplyAction, ElicitationReplyRequest, ElicitationRequest, HubEnvelope, HubPayload,
    ModelEntry, OpenWebChatRequest, PermissionMode, PromptDelivery, ProviderKind, QuotaSnapshot,
    SavedAcpSessionEntry, SendPromptRequest, SessionDetail, SessionPhase, SessionSummary,
    ToastEvent, ToastRecord, UpdateModelRequest, WebChatImportEntry, WorkspaceActionRequest,
};
use agy_core::visual_select::VisualRangeSelection;
use agy_core::word_edit::{TextEditor, VimMode};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::commands::{
    AgyCmdAction, AttachCmd, AutoCompactCmdAction, ClipTarget, DetailsCmdAction,
    GeminiWebConfigAction, GwCmdAction, KeysCmdAction, MarginCmdAction, MemoryCmdAction,
    ModeCmdAction, SlashCommand, autocomplete_composer_slash_commands, command_drains_attachments,
    expand_orchestrator_prompt, parse_slash_command,
};
use crate::terminal_io::{
    BareAltDetector, ClipboardPaste, PaneDragSelection, PaneId, PasteOutcome,
    classify_bracketed_paste_in_cwd, load_attachment_from_path_str,
};
use crate::theme::ThemeStyles;

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_frame(now_ms: u64) -> &'static str {
    SPINNER_FRAMES[((now_ms / 80) as usize) % SPINNER_FRAMES.len()]
}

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
    HomeDirGuard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPickerState {
    pub candidates: Vec<FolderCandidate>,
    pub filtered: Vec<FolderCandidate>,
    pub query: String,
    pub selected_idx: usize,
    pub started_in_folder_mode: bool,
    pub return_to_web_chat: bool,
    pub last_click: Option<(usize, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFolderDraft {
    pub target_cwd: PathBuf,
    pub text: String,
    pub attachments: Vec<AttachmentPayload>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightDockTabHit {
    Overview,
    Btw,
    NewBtwTab,
    SelectBtwTab(usize),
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
}

#[derive(Debug, Clone)]
pub struct ModelPickerUiState {
    pub query: String,
    pub selected_idx: usize,
    pub leaving_soon_expanded: bool,
    pub preview_effort: EffortLevel,
    pub search_mode: bool,
    pub config_tab: PickerConfigTab,
    pub provider_cursor_idx: usize,
    pub show_hidden_providers: bool,
    pub model_efforts: BTreeMap<String, EffortLevel>,
}

impl Default for ModelPickerUiState {
    fn default() -> Self {
        Self {
            query: String::new(),
            selected_idx: 0,
            leaving_soon_expanded: false,
            preview_effort: EffortLevel::Medium,
            search_mode: false,
            config_tab: PickerConfigTab::Models,
            provider_cursor_idx: 0,
            show_hidden_providers: false,
            model_efforts: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UiHitCache {
    pub pane_rects: [Rect; 3],
    pub pane_lines: [Vec<String>; 3],
    pub code_copy_hitboxes: Vec<(Rect, String)>,
    pub scroll_pill_rect: Option<Rect>,
    pub details_hitboxes: Vec<(Rect, String, bool)>,
    pub left_card_hitboxes: Vec<(Rect, usize)>,
    pub dock_tab_hitboxes: Vec<(Rect, RightDockTabHit)>,
    pub leader_hitboxes: Vec<(Rect, char)>,
    pub switcher_row_hitboxes: Vec<(Rect, usize)>,
    pub picker_row_hitboxes: Vec<(Rect, usize)>,
    pub home_guard_hitboxes: Vec<(Rect, usize)>,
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
    ReadClipboard {
        cwd: Option<PathBuf>,
        into_btw: bool,
        media_only: bool,
    },
    ReloadConfig,
    Quit,
}

pub fn coalesce_batch_commands(cmds: Vec<HubCommand>) -> Vec<HubCommand> {
    let mut has_bootstrap = false;
    let mut truncated = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let is_quit = matches!(cmd, HubCommand::Quit);
        if matches!(cmd, HubCommand::RequestBootstrap) {
            has_bootstrap = true;
        }
        truncated.push(cmd);
        if is_quit {
            break;
        }
    }
    let mut emitted_bootstrap = false;
    let mut seen_details = HashSet::new();
    let mut out = Vec::with_capacity(truncated.len());
    for cmd in truncated {
        match cmd {
            HubCommand::RequestBootstrap => {
                if !emitted_bootstrap {
                    emitted_bootstrap = true;
                    out.push(cmd);
                }
            }
            HubCommand::LoadSessionDetail(ref id) => {
                if !has_bootstrap && seen_details.insert(id.clone()) {
                    out.push(cmd);
                }
            }
            _ => out.push(cmd),
        }
    }
    out
}

pub struct App {
    pub hub_epoch: u64,
    pub last_seq: u64,
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub pending_detail_session_id: Option<String>,
    pub active_detail: Option<SessionDetail>,
    pub active_detail_snapshot_seq: Option<(u64, u64)>,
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
    pub details_overrides: HashMap<String, bool>,
    pub last_detail_key: RefCell<Option<(String, bool)>>,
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
    pub left_scroll: usize,
    pub margin_scroll: usize,
    pub btw_scroll: usize,
    pub topics_cursor_idx: usize,
    pub used_cursor_idx: usize,
    pub used_item_cursor_idx: usize,
    pub preview_attachment_idx: usize,
    pub saved_sessions_cursor_idx: usize,
    pub saved_acp_sessions: Vec<SavedAcpSessionEntry>,
    pub confirm_delete_target: Option<(String, String)>,
    pub confirm_delete_targets: Vec<(String, String)>,
    pub rename_target_id: Option<String>,
    pub rename_editor: TextEditor,
    pub elic_field_idx: usize,
    pub elic_values: BTreeMap<String, serde_json::Value>,
    pub elic_text_editor: TextEditor,
    pub ui_cache: RefCell<UiHitCache>,
    pub drag_selection: PaneDragSelection,
    pub inbox_selected_idx: usize,
    pub session_drafts: HashMap<String, (String, usize)>,
    pub session_attachment_drafts: HashMap<String, Vec<AttachmentPayload>>,
    pub kitty_enhanced: bool,
    pub default_cwd: String,
    pub home_dir: Option<PathBuf>,
    pub folder_picker: Option<FolderPickerState>,
    pub home_guard_selected_idx: usize,
    pub home_guard_approved_sessions: HashSet<String>,
    pub pending_folder_draft: Option<PendingFolderDraft>,
    pub web_chat_target_cwd: Option<String>,
    pub switcher_notice: Option<String>,
    pub entered_web_from_sessions: bool,
    pub details_force_collapsed: bool,
    pub last_switcher_click: Option<(usize, u64)>,
    pub last_picker_click: Option<(usize, u64)>,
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
    let trimmed_cwd = cwd.trim_end_matches('/');
    if !trimmed_cwd.is_empty()
        && let Some(rest) = raw.strip_prefix(trimmed_cwd)
        && let Some(rel) = rest.strip_prefix('/')
        && !rel.is_empty()
    {
        return rel.to_string();
    }
    raw.to_string()
}

fn key_matches(key: &KeyEvent, spec: &str) -> bool {
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let mut shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let chord_key = match key.code {
        KeyCode::Char(' ') => ChordKey::Space,
        KeyCode::Char(c) => {
            if c.is_ascii_uppercase() {
                shift = true;
            }
            ChordKey::Char(c.to_ascii_lowercase())
        }
        KeyCode::Enter => ChordKey::Enter,
        KeyCode::Esc => ChordKey::Esc,
        KeyCode::Backspace => ChordKey::Backspace,
        KeyCode::Delete => ChordKey::Delete,
        KeyCode::Tab => ChordKey::Tab,
        KeyCode::BackTab => {
            shift = true;
            ChordKey::Tab
        }
        KeyCode::Up => ChordKey::Up,
        KeyCode::Down => ChordKey::Down,
        KeyCode::Left => ChordKey::Left,
        KeyCode::Right => ChordKey::Right,
        KeyCode::Home => ChordKey::Home,
        KeyCode::End => ChordKey::End,
        KeyCode::PageUp => ChordKey::PageUp,
        KeyCode::PageDown => ChordKey::PageDown,
        _ => return false,
    };
    matches_keymap_str(spec, alt, ctrl, shift, chord_key)
}

fn apply_readline_key(editor: &mut TextEditor, key: KeyEvent, kitty_enhanced: bool) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl {
        return match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') => {
                editor.move_line_start();
                true
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                editor.move_line_end();
                true
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                editor.delete_to_line_start();
                true
            }
            KeyCode::Char('k') | KeyCode::Char('K') => {
                editor.delete_to_line_end();
                true
            }
            KeyCode::Char('w') | KeyCode::Char('W') | KeyCode::Backspace => {
                editor.delete_word_back();
                true
            }
            KeyCode::Char('h') | KeyCode::Char('H') => {
                if kitty_enhanced {
                    editor.delete_word_back();
                } else {
                    editor.backspace();
                }
                true
            }
            KeyCode::Delete => {
                editor.delete_word_fwd();
                true
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                editor.delete_forward();
                true
            }
            KeyCode::Left => {
                editor.move_word_left();
                true
            }
            KeyCode::Right => {
                editor.move_word_right();
                true
            }
            _ => false,
        };
    }

    if alt {
        return match key.code {
            KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Left => {
                editor.move_word_left();
                true
            }
            KeyCode::Char('f') | KeyCode::Char('F') | KeyCode::Right => {
                editor.move_word_right();
                true
            }
            KeyCode::Backspace => {
                editor.delete_word_back();
                true
            }
            KeyCode::Delete => {
                editor.delete_word_fwd();
                true
            }
            _ => false,
        };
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

fn canonical_used_source_keys(cat: &'static str) -> &'static [&'static str] {
    match cat {
        "files" => &["files", "edits", "search"],
        "web" => &["web", "mcp"],
        "memory" => &["memory"],
        "learnings" => &["learnings"],
        "skills" => &["skills"],
        "shell" => &["shell"],
        "agents" => &["agents"],
        _ => &["files"],
    }
}

impl App {
    pub fn new(default_cwd: String) -> Self {
        Self::with_home_dir(default_cwd, None)
    }

    pub fn with_home_dir(default_cwd: String, home_dir: Option<PathBuf>) -> Self {
        Self {
            hub_epoch: 0,
            last_seq: 0,
            sessions: Vec::new(),
            active_session_id: None,
            pending_detail_session_id: None,
            active_detail: None,
            active_detail_snapshot_seq: None,
            live_thinking_msg_id: None,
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
            details_overrides: HashMap::new(),
            last_detail_key: RefCell::new(None),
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
            left_scroll: 0,
            margin_scroll: 0,
            btw_scroll: 0,
            topics_cursor_idx: 0,
            used_cursor_idx: 0,
            used_item_cursor_idx: 0,
            preview_attachment_idx: 0,
            saved_sessions_cursor_idx: 0,
            saved_acp_sessions: Vec::new(),
            confirm_delete_target: None,
            confirm_delete_targets: Vec::new(),
            rename_target_id: None,
            rename_editor: TextEditor::new(),
            elic_field_idx: 0,
            elic_values: BTreeMap::new(),
            elic_text_editor: TextEditor::new(),
            ui_cache: RefCell::new(UiHitCache::default()),
            drag_selection: empty_drag_selection(),
            inbox_selected_idx: 0,
            session_drafts: HashMap::new(),
            session_attachment_drafts: HashMap::new(),
            kitty_enhanced: false,
            default_cwd,
            home_dir,
            folder_picker: None,
            home_guard_selected_idx: 0,
            home_guard_approved_sessions: HashSet::new(),
            pending_folder_draft: None,
            web_chat_target_cwd: None,
            switcher_notice: None,
            entered_web_from_sessions: false,
            details_force_collapsed: false,
            last_switcher_click: None,
            last_picker_click: None,
            should_quit: false,
        }
    }

    pub fn spinner_frame(now_ms: u64) -> &'static str {
        spinner_frame(now_ms)
    }

    pub fn set_kitty_enhanced(&mut self, enabled: bool) {
        self.kitty_enhanced = enabled;
    }

    pub fn set_focus(&mut self, next: FocusPane) {
        if self.focus != next {
            if self.focus == FocusPane::CenterComposer {
                self.editor.reset_transient_vim_state();
            }
            if self.focus == FocusPane::RightDock {
                self.btw_editor.reset_transient_vim_state();
            }
            self.focus = next;
        }
    }

    pub fn shortcuts_visible(&self) -> bool {
        self.overlay == ActiveOverlay::Leader || self.leader_pinned
    }

    pub fn is_detail_open(&self, key: &str, default_open: bool) -> bool {
        self.details_overrides.get(key).copied().unwrap_or(!self.details_force_collapsed && (self.details_expanded || default_open))
    }

    pub fn is_active_cwd_home(&self) -> bool {
        let cwd = self
            .active_summary()
            .map(|s| s.cwd.as_str())
            .unwrap_or(self.default_cwd.as_str());
        is_home_dir(Path::new(cwd), self.home_dir.as_deref())
    }

    pub fn is_active_session_gw(&self) -> bool {
        let Some(active) = self.active_summary() else {
            return false;
        };
        active.provider == ProviderKind::GeminiWebTasks
            || active.model_id.starts_with("gemini-web/")
            || self
                .models
                .iter()
                .find(|m| m.canonical_key() == active.model_id || m.id == active.model_id)
                .is_some_and(|m| m.provider_slug() == "gemini-web")
    }

    pub fn switcher_section_label(&self, s: &SessionSummary) -> String {
        if self.active_session_id.as_deref() == Some(s.id.as_str())
            || matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        {
            return "Opened".to_string();
        }
        let dp = format_display_path(&s.cwd, self.home_dir.as_deref());
        if dp.is_empty() {
            s.repo_group.clone()
        } else {
            dp
        }
    }

    pub fn jump_switcher_display_section(&mut self, delta: isize, now_ms: u64) {
        let items = self.build_switcher_items();
        let mut starts: Vec<usize> = Vec::new();
        let mut prev: Option<String> = None;
        for (i, it) in items.iter().enumerate() {
            let DisplaySwitcherItem::Session {
                summary: Some(s), ..
            } = it
            else {
                continue;
            };
            let lbl = self.switcher_section_label(s);
            if prev.as_deref() != Some(lbl.as_str()) {
                starts.push(i);
                prev = Some(lbl);
            }
        }
        if starts.len() <= 1 {
            self.switcher.jump_repo_section(delta, &self.sessions, now_ms);
            return;
        }
        let cur = self.switcher.selected_idx;
        let target = if delta >= 0 {
            starts
                .iter()
                .copied()
                .find(|&i| i > cur)
                .unwrap_or(starts[0])
        } else {
            starts
                .iter()
                .rev()
                .copied()
                .find(|&i| i < cur)
                .unwrap_or(*starts.last().unwrap_or(&0))
        };
        self.switcher.touch_interaction(now_ms);
        self.switcher.selected_idx = target;
    }

    pub fn open_folder_picker(
        &mut self,
        started_in_folder_mode: bool,
        return_to_web_chat: bool,
        _now_ms: u64,
    ) {
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.as_str())
            .unwrap_or(self.default_cwd.as_str());
        let candidates =
            discover_project_folders(cur_cwd, &self.sessions, self.home_dir.as_deref());
        self.overlay = ActiveOverlay::SessionSwitcher;
        self.visual_select.clear();
        self.switcher_notice = None;
        self.switcher_search_mode = false;
        self.folder_picker = Some(FolderPickerState {
            filtered: candidates.clone(),
            candidates,
            query: String::new(),
            selected_idx: 0,
            started_in_folder_mode,
            return_to_web_chat,
            last_click: None,
        });
    }

    pub fn restore_pending_folder_draft_on_error(&mut self) {
        let Some(pending) = self.pending_folder_draft.take() else {
            return;
        };
        self.restore_carried_draft(Some((pending.text, pending.attachments)));
        self.status_banner = Some("Folder create failed; draft restored.".to_string());
    }

    fn take_pending_draft_for_session(&mut self, summary: &SessionSummary) {
        if summary.message_count > 0 {
            return;
        }
        let matches = self
            .pending_folder_draft
            .as_ref()
            .is_some_and(|p| normalize_clean_path(Path::new(&summary.cwd)) == p.target_cwd);
        if matches && let Some(pending) = self.pending_folder_draft.take() {
            self.restore_carried_draft(Some((pending.text, pending.attachments)));
        }
    }

    fn restore_carried_draft(&mut self, carried: Option<(String, Vec<AttachmentPayload>)>) {
        let Some((text, atts)) = carried else {
            return;
        };
        if self.editor.text.is_empty() && !text.is_empty() {
            self.editor.set_text(text);
            self.editor.cursor = self.editor.text.len();
            self.editor.enter_insert_mode();
            self.sync_composer_from_editor();
        }
        if !atts.is_empty() {
            self.queued_attachments.extend(atts);
        }
    }

    fn stage_pending_folder_draft(&mut self, target_cwd: PathBuf) {
        if let Some((text, attachments)) = self.take_unsent_home_draft_if_any() {
            if let Some(ref mut existing) = self.pending_folder_draft {
                existing.target_cwd = target_cwd;
                if existing.text.is_empty() {
                    existing.text = text;
                }
                existing.attachments.extend(attachments);
            } else {
                self.pending_folder_draft = Some(PendingFolderDraft {
                    target_cwd,
                    text,
                    attachments,
                });
            }
        } else if let Some(ref mut existing) = self.pending_folder_draft {
            existing.target_cwd = target_cwd;
        }
    }

    fn is_untouched_home_session(&self, s: &SessionSummary) -> bool {
        is_home_dir(Path::new(&s.cwd), self.home_dir.as_deref())
            && s.message_count == 0
            && !s.touched
            && !self.home_guard_approved_sessions.contains(&s.id)
    }

    fn take_unsent_home_draft_if_any(&mut self) -> Option<(String, Vec<AttachmentPayload>)> {
        let is_home_empty = self
            .active_summary()
            .is_some_and(|s| self.is_untouched_home_session(s));
        if !is_home_empty {
            return None;
        }
        self.sync_editor_from_composer();
        if self.editor.text.is_empty() && self.queued_attachments.is_empty() {
            return None;
        }
        if let Some(old_id) = self.active_session_id.clone() {
            self.session_drafts.remove(&old_id);
        }
        let text = self.editor.text.clone();
        self.editor.clear();
        self.editor.enter_insert_mode();
        self.composer.clear();
        let attachments = std::mem::take(&mut self.queued_attachments);
        Some((text, attachments))
    }

    pub fn toggle_detail(&mut self, key: &str, default_open: bool) {
        let next = !self.is_detail_open(key, default_open);
        self.details_overrides.insert(key.to_string(), next);
    }

    fn model_matches_token(m: &ModelEntry, token: &str) -> bool {
        token == m.canonical_key() || token == m.id
    }

    fn provider_matches_token(m: &ModelEntry, token: &str) -> bool {
        token.eq_ignore_ascii_case(m.provider_slug()) || token.eq_ignore_ascii_case(&m.family)
    }

    pub fn is_model_pinned(&self, m: &ModelEntry) -> bool {
        self.pinned_model_ids
            .iter()
            .any(|pid| Self::model_matches_token(m, pid))
    }

    pub fn is_model_hidden(&self, id: &str) -> bool {
        if let Some(m) = self.models.iter().find(|m| m.id == id || m.canonical_key() == id) {
            return self
                .config
                .model_effort
                .hidden_models
                .iter()
                .any(|h| Self::model_matches_token(m, h));
        }
        self.config.model_effort.hidden_models.iter().any(|h| h == id)
    }

    pub fn is_model_explicitly_hidden(&self, m: &ModelEntry) -> bool {
        self.config
            .model_effort
            .hidden_models
            .iter()
            .any(|h| Self::model_matches_token(m, h))
    }

    pub fn is_model_explicitly_shown(&self, m: &ModelEntry) -> bool {
        self.config
            .model_effort
            .shown_models
            .iter()
            .any(|s| Self::model_matches_token(m, s))
    }

    pub fn is_model_provider_hidden(&self, m: &ModelEntry) -> bool {
        if self
            .config
            .model_effort
            .hidden_providers
            .iter()
            .any(|p| Self::provider_matches_token(m, p))
        {
            return true;
        }
        if let Some(ref enabled) = self.config.model_effort.enabled_providers
            && !enabled
                .iter()
                .any(|p| Self::provider_matches_token(m, p))
        {
            return true;
        }
        false
    }

    pub fn is_model_effectively_hidden(&self, m: &ModelEntry) -> bool {
        if self.is_model_explicitly_hidden(m) {
            return true;
        }
        if self.is_model_explicitly_shown(m) {
            return false;
        }
        self.is_model_provider_hidden(m)
    }

    pub fn is_provider_hidden(&self, slug: &str) -> bool {
        let prov_models: Vec<&ModelEntry> = self
            .models
            .iter()
            .filter(|m| m.provider_slug().eq_ignore_ascii_case(slug))
            .collect();
        if !prov_models.is_empty() {
            return prov_models.iter().all(|m| self.is_model_provider_hidden(m));
        }
        if self
            .config
            .model_effort
            .hidden_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(slug))
        {
            return true;
        }
        if let Some(ref enabled) = self.config.model_effort.enabled_providers
            && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
        {
            return true;
        }
        false
    }

    fn provider_order_index(&self, order: &[String], slug: &str) -> usize {
        order
            .iter()
            .position(|token| token.eq_ignore_ascii_case(slug))
            .unwrap_or(usize::MAX)
    }

    pub fn visible_providers(&self) -> Vec<(String, usize, bool)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut ranks: BTreeMap<String, u8> = BTreeMap::new();
        for m in &self.models {
            let slug = m.provider_slug().to_string();
            *counts.entry(slug.clone()).or_insert(0) += 1;
            let r = m.provider_source.rank();
            ranks
                .entry(slug)
                .and_modify(|cur| *cur = (*cur).min(r))
                .or_insert(r);
        }
        let show_hidden = self.picker_config_mode || self.picker.show_hidden_providers;
        let q_tokens: Vec<String> = self
            .picker
            .query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let mut entries: Vec<(String, usize, bool)> = counts
            .into_iter()
            .filter_map(|(slug, count)| {
                let hidden = self.is_provider_hidden(&slug);
                if hidden && !show_hidden {
                    return None;
                }
                if !q_tokens.is_empty() {
                    let slug_lc = slug.to_ascii_lowercase();
                    let matches_all = q_tokens.iter().all(|tok| {
                        slug_lc.contains(tok.as_str())
                            || self.models.iter().any(|m| {
                                m.provider_slug() == slug
                                    && m.family.to_ascii_lowercase().contains(tok.as_str())
                            })
                    });
                    if !matches_all {
                        return None;
                    }
                }
                Some((slug, count, hidden))
            })
            .collect();
        let prov_order = self.config.model_effort.provider_order.as_deref();
        entries.sort_by(|(a, _, _), (b, _, _)| {
            if let Some(order) = prov_order {
                let ia = self.provider_order_index(order, a);
                let ib = self.provider_order_index(order, b);
                if ia != ib {
                    return ia.cmp(&ib);
                }
            }
            match (a == "antigravity", b == "antigravity") {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => {
                    let ra = ranks.get(a).copied().unwrap_or(5);
                    let rb = ranks.get(b).copied().unwrap_or(5);
                    ra.cmp(&rb).then_with(|| a.cmp(b))
                }
            }
        });
        entries
    }

    pub fn sync_composer_from_editor(&mut self) {
        self.composer = self.editor.text.clone();
    }

    pub fn sync_editor_from_composer(&mut self) {
        if self.editor.text != self.composer {
            self.editor.set_text(self.composer.clone());
        }
    }

    pub fn switch_session_draft(&mut self, next_id: Option<&str>) {
        self.sync_editor_from_composer();
        if self.active_session_id.as_deref() == next_id {
            return;
        }
        if let Some(prev_id) = self.active_session_id.clone() {
            if self.editor.text.is_empty() {
                self.session_drafts.remove(&prev_id);
            } else {
                self.session_drafts
                    .insert(prev_id.clone(), (self.editor.text.clone(), self.editor.cursor));
            }
            if self.queued_attachments.is_empty() {
                self.session_attachment_drafts.remove(&prev_id);
            } else {
                self.session_attachment_drafts
                    .insert(prev_id, std::mem::take(&mut self.queued_attachments));
            }
        }
        self.editor.reset_transient_vim_state();
        self.btw_editor.reset_transient_vim_state();
        if let Some(nid) = next_id
            && let Some((txt, cur)) = self.session_drafts.get(nid).cloned()
        {
            self.editor.set_text(txt);
            self.editor.cursor = cur.min(self.editor.text.len());
        } else {
            self.editor.clear();
        }
        self.queued_attachments = next_id
            .and_then(|nid| self.session_attachment_drafts.remove(nid))
            .unwrap_or_default();
        self.editor.enter_insert_mode();
        self.sync_composer_from_editor();
        self.active_session_id = next_id.map(str::to_string);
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

    pub fn canonical_used_row_summary(
        &self,
        idx: usize,
    ) -> (&'static str, u32, u32, Vec<String>) {
        let cat = CANONICAL_USED_CATEGORIES
            .get(idx)
            .copied()
            .unwrap_or("files");
        let Some(summary) = self.active_summary() else {
            return (cat, 0, 0, Vec::new());
        };
        let mut count = 0u32;
        let mut agent_count = 0u32;
        let mut new_items = Vec::new();
        for key in canonical_used_source_keys(cat) {
            let det_cnt = summary
                .margin
                .used_details
                .get(*key)
                .map(|d| d.count)
                .unwrap_or(0);
            let raw_cnt = summary.margin.used_counts.get(*key).copied().unwrap_or(0);
            count = count.saturating_add(det_cnt.max(raw_cnt));
            if let Some(det) = summary.margin.used_details.get(*key) {
                agent_count = agent_count.saturating_add(det.agent_count);
            }
            if let Some(items) = summary.margin.used_new_items.get(*key) {
                for it in items {
                    if !new_items.contains(it) {
                        new_items.push(it.clone());
                    }
                }
            }
        }
        (cat, count, agent_count, new_items)
    }

    pub fn visible_used_indices(&self) -> Vec<usize> {
        (0..CANONICAL_USED_CATEGORIES.len())
            .filter(|&idx| self.canonical_used_row_summary(idx).1 > 0)
            .collect()
    }

    pub fn active_used_items(&self) -> Vec<(String, String)> {
        let Some(summary) = self.active_summary() else {
            return Vec::new();
        };
        let cat = CANONICAL_USED_CATEGORIES
            .get(self.used_cursor_idx)
            .copied()
            .unwrap_or("files");
        let mut out = Vec::new();
        for key in canonical_used_source_keys(cat) {
            if let Some(detail) = summary.margin.used_details.get(*key) {
                for it in &detail.items {
                    let path = it.paste_path.clone().unwrap_or_else(|| it.name.clone());
                    let pair = (it.name.clone(), path);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
        }
        out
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
        let next_active = boot
            .active_session_id
            .filter(|id| self.sessions.iter().any(|s| &s.id == id && !s.archived))
            .or_else(|| {
                self.sessions
                    .iter()
                    .find(|s| !s.archived)
                    .map(|s| s.id.clone())
            });
        self.pending_detail_session_id = None;
        self.active_detail_snapshot_seq = None;
        self.switch_session_draft(next_active.as_deref());
        self.models = boot.models;
        for (k, v) in boot.saved_model_efforts {
            self.picker.model_efforts.entry(k).or_insert(v);
        }
        for m in &self.models {
            if let Some(def) = m.default_effort {
                self.picker
                    .model_efforts
                    .entry(m.canonical_key())
                    .or_insert(def);
            }
        }
        self.pinned_model_ids = boot.pinned_model_ids;
        self.quota = boot.quota;
        self.active_toasts = boot.active_toasts;
        self.toast_inbox = boot.toast_inbox;
        self.pending_dialogs = boot.pending_dialogs;
        self.pending_elicitations = boot.pending_elicitations;
        self.web_chats = boot.web_chats;
        self.available_commands = boot.available_commands;
        self.config = boot.config;
        self.switcher.active_session_id = self.active_session_id.clone();
        if self.overlay == ActiveOverlay::SessionSwitcher {
            self.switcher.force_refresh(&self.sessions);
        }
        if !self.pending_elicitations.is_empty() && self.overlay == ActiveOverlay::None {
            self.overlay = ActiveOverlay::ElicitationModal;
            self.init_elicitation_state();
        }
    }

    fn ensure_active_detail_loaded(&mut self, session_id: &str, cmds: &mut Vec<HubCommand>) {
        if self.active_session_id.as_deref() == Some(session_id)
            && self
                .active_detail
                .as_ref()
                .is_none_or(|d| d.summary.id != session_id)
            && self.pending_detail_session_id.as_deref() != Some(session_id)
        {
            self.pending_detail_session_id = Some(session_id.to_string());
            cmds.push(HubCommand::LoadSessionDetail(session_id.to_string()));
        }
    }

    pub fn apply_session_detail(&mut self, detail: SessionDetail) {
        self.apply_session_detail_at(detail, None);
    }

    pub fn apply_session_detail_at(
        &mut self,
        detail: SessionDetail,
        snapshot_seq: Option<(u64, u64)>,
    ) {
        if let Some(ref pending) = self.pending_detail_session_id {
            if pending != &detail.summary.id {
                return;
            }
            self.pending_detail_session_id = None;
        }
        let switched = self.active_session_id.as_deref() != Some(detail.summary.id.as_str());
        self.switch_session_draft(Some(&detail.summary.id));
        self.take_pending_draft_for_session(&detail.summary);
        if switched {
            self.scroll_offset_from_bottom = 0;
            self.margin_scroll = 0;
            self.btw_scroll = 0;
        }
        if switched || detail.summary.phase != SessionPhase::Working {
            self.live_thinking_msg_id = None;
        }
        if let Some(pos) = self.sessions.iter().position(|s| s.id == detail.summary.id) {
            self.sessions[pos] = detail.summary.clone();
        } else {
            self.sessions.push(detail.summary.clone());
            self.sessions.sort_by_key(|s| s.slot_number);
        }
        self.picker.preview_effort = detail.summary.desired_effort;
        self.active_detail_snapshot_seq = snapshot_seq;
        self.active_detail = Some(detail);
    }

    pub fn apply_envelope(&mut self, env: HubEnvelope, now_ms: u64) -> Vec<HubCommand> {
        let is_snapshot_required = matches!(env.payload, HubPayload::SnapshotRequired { .. });
        if self.hub_epoch != 0 && env.hub_epoch != self.hub_epoch {
            return vec![HubCommand::RequestBootstrap];
        }
        if self.hub_epoch != 0
            && env.hub_epoch == self.hub_epoch
            && env.seq <= self.last_seq
            && !is_snapshot_required
        {
            return Vec::new();
        }
        self.hub_epoch = env.hub_epoch;
        if !is_snapshot_required && env.seq > self.last_seq {
            self.last_seq = env.seq;
        }
        let mut cmds = Vec::new();

        match env.payload {
            HubPayload::SnapshotRequired { .. } => {
                cmds.push(HubCommand::RequestBootstrap);
            }
            HubPayload::SessionUpsert { session } => {
                let is_stale_active = self
                    .active_detail
                    .as_ref()
                    .is_some_and(|det| det.summary.id == session.id)
                    && self.is_stale_detail_event(env.hub_epoch, env.seq);
                if !is_stale_active {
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
                }
                if !is_stale_active
                    && self.active_session_id.as_deref() == Some(session.id.as_str())
                    && session.phase != SessionPhase::Working
                {
                    self.live_thinking_msg_id = None;
                }
                if self.active_session_id.is_none() && !session.archived {
                    self.switch_session_draft(Some(&session.id));
                    self.take_pending_draft_for_session(&session);
                    cmds.push(HubCommand::LoadSessionDetail(session.id.clone()));
                } else if !is_stale_active
                    && self.active_session_id.as_deref() == Some(session.id.as_str())
                    && session.archived
                {
                    if self.pending_detail_session_id.as_deref() == Some(session.id.as_str()) {
                        self.pending_detail_session_id = None;
                    }
                    self.active_detail_snapshot_seq = None;
                    let next = self
                        .sessions
                        .iter()
                        .find(|s| !s.archived)
                        .map(|s| s.id.clone());
                    self.switch_session_draft(next.as_deref());
                    if let Some(nid) = next {
                        cmds.push(HubCommand::LoadSessionDetail(nid));
                    } else {
                        self.active_detail = None;
                    }
                } else if !session.archived {
                    self.ensure_active_detail_loaded(&session.id, &mut cmds);
                }
                self.switcher.active_session_id = self.active_session_id.clone();
                if self.overlay == ActiveOverlay::SessionSwitcher {
                    self.switcher
                        .ingest_live_sessions(self.sessions.clone(), now_ms);
                }
            }
            HubPayload::SessionRemoved { session_id } => {
                self.session_drafts.remove(&session_id);
                self.session_attachment_drafts.remove(&session_id);
                self.confirm_delete_targets
                    .retain(|(id, _)| id != &session_id);
                if self
                    .confirm_delete_target
                    .as_ref()
                    .is_some_and(|(id, _)| id == &session_id)
                {
                    self.confirm_delete_target = self.confirm_delete_targets.first().cloned();
                }
                self.sessions.retain(|s| s.id != session_id);
                if self.pending_detail_session_id.as_deref() == Some(session_id.as_str()) {
                    self.pending_detail_session_id = None;
                }
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    self.active_detail_snapshot_seq = None;
                    let next = self
                        .sessions
                        .iter()
                        .find(|s| !s.archived)
                        .map(|s| s.id.clone());
                    self.active_session_id = None;
                    self.editor.clear();
                    self.composer.clear();
                    self.queued_attachments.clear();
                    self.switch_session_draft(next.as_deref());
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
                let is_stale = self.is_stale_detail_event(env.hub_epoch, env.seq);
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                {
                    if is_stale {
                        return cmds;
                    }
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
                    } else {
                        det.messages.push(message);
                        if self.scroll_offset_from_bottom > 0 {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_add(1);
                        }
                    }
                } else {
                    self.ensure_active_detail_loaded(&session_id, &mut cmds);
                }
            }
            HubPayload::TurnDelta {
                session_id,
                message_id,
                text_delta,
                thought_delta,
            } => {
                let is_stale = self.is_stale_detail_event(env.hub_epoch, env.seq);
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                {
                    if is_stale {
                        return cmds;
                    }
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
                } else {
                    self.ensure_active_detail_loaded(&session_id, &mut cmds);
                }
            }
            HubPayload::BtwUpdated {
                session_id,
                tabs,
                active_tab,
            } => {
                let is_stale = self.is_stale_detail_event(env.hub_epoch, env.seq);
                if let Some(ref mut det) = self.active_detail
                    && det.summary.id == session_id
                {
                    if is_stale {
                        return cmds;
                    }
                    det.btw_tabs = tabs;
                    det.active_btw_tab = active_tab;
                } else {
                    self.ensure_active_detail_loaded(&session_id, &mut cmds);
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

    fn resolve_folder_path(base_cwd: &str, raw_path: &str) -> String {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return base_cwd.to_string();
        }
        if trimmed == "~" {
            return std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_else(|| base_cwd.to_string());
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            let home = std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_else(|| base_cwd.to_string());
            return Path::new(&home).join(rest).to_string_lossy().into_owned();
        }
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            let rel = trimmed.strip_prefix("./").unwrap_or(trimmed);
            Path::new(base_cwd)
                .join(rel)
                .to_string_lossy()
                .into_owned()
        }
    }

    pub fn build_switcher_items(&self) -> Vec<DisplaySwitcherItem> {
        let mode = parse_switcher_query(&self.switcher.query);
        match mode {
            SwitcherMode::FolderWorktree { path_query } => {
                let parsed = parse_folder_input(&path_query);
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.as_str())
                    .unwrap_or(self.default_cwd.as_str());
                let candidates =
                    discover_project_folders(base_cwd, &self.sessions, self.home_dir.as_deref());
                let filtered = filter_and_augment_folders(
                    &candidates,
                    &path_query,
                    base_cwd,
                    self.home_dir.as_deref(),
                );
                let mut out: Vec<DisplaySwitcherItem> = filtered
                    .into_iter()
                    .map(|c| DisplaySwitcherItem::CreateWorktree {
                        cwd: c.cwd,
                        slug: parsed.worktree_slug.clone(),
                    })
                    .collect();
                if out.is_empty() {
                    let cwd = expand_folder_query_path(
                        parsed.path_query.trim(),
                        base_cwd,
                        self.home_dir.as_deref(),
                    )
                    .display()
                    .to_string();
                    out.push(DisplaySwitcherItem::CreateWorktree {
                        cwd,
                        slug: parsed.worktree_slug,
                    });
                }
                out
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
                    ("folder", "Pick a project folder for a new session"),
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
                let has_inactive_empty = self.sessions.iter().any(|s| {
                    !s.archived
                        && self.active_session_id.as_deref() != Some(s.id.as_str())
                        && should_auto_reap_on_switch_away(s)
                });
                if hidden_empty > 0 || (self.switcher.empty_expanded && has_inactive_empty) {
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
        self.visible_models_with(&self.picker.query, self.picker_config_mode)
    }

    pub fn visible_models_with(&self, query: &str, config_mode: bool) -> Vec<PickerRow> {
        let filtered: Vec<ModelEntry> = self
            .models
            .iter()
            .filter(|m| matches_model_query(m, query))
            .cloned()
            .collect();
        let groups = group_models_by_provider(&filtered, &self.config.model_effort, config_mode);
        let mut rows = Vec::new();
        for g in groups {
            for m in g.models {
                let pinned = self.is_model_pinned(&m);
                rows.push(PickerRow::Model {
                    model: m,
                    section: g.provider.clone(),
                    pinned,
                });
            }
        }
        rows
    }

    pub fn open_switcher(&mut self, seed: &str, now_ms: u64) {
        self.overlay = ActiveOverlay::SessionSwitcher;
        self.folder_picker = None;
        self.switcher_notice = None;
        self.entered_web_from_sessions = false;
        self.last_switcher_click = None;
        self.switcher_search_mode = !seed.is_empty();
        self.visual_select.clear();
        self.switcher.active_session_id = self.active_session_id.clone();
        self.switcher.open_with_seed(seed, &self.sessions, now_ms);
    }

    pub fn open_model_picker(&mut self) {
        self.overlay = ActiveOverlay::ModelPicker;
        self.picker_config_mode = false;
        self.picker.search_mode = false;
        self.picker.config_tab = PickerConfigTab::Models;
        self.picker.provider_cursor_idx = 0;
        self.picker.query.clear();
        self.picker.selected_idx = 0;
        self.last_picker_click = None;
        self.visual_select.clear();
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

    fn create_new_session_in_cwd(
        &mut self,
        cwd: String,
        auto_worktree_slug: Option<String>,
    ) -> Vec<HubCommand> {
        let model_id = self.active_summary().map(|s| s.model_id.clone());
        self.overlay = ActiveOverlay::None;
        self.set_focus(FocusPane::CenterComposer);
        self.editor.enter_insert_mode();
        self.status_banner = None;
        vec![HubCommand::CreateSession(CreateSessionRequest {
            cwd,
            title: None,
            auto_worktree_slug,
            parent_id: None,
            model_id,
        })]
    }

    fn toggle_model_visibility_in_config(&mut self, model: &ModelEntry) {
        let was_hidden = self.is_model_explicitly_hidden(model);
        let was_provider_hidden = self.is_model_provider_hidden(model);
        if was_hidden {
            self.config
                .model_effort
                .hidden_models
                .retain(|k| !Self::model_matches_token(model, k));
        } else if was_provider_hidden && !self.is_model_explicitly_shown(model) {
            self.config.model_effort.shown_models.push(model.canonical_key());
        } else if was_provider_hidden && self.is_model_explicitly_shown(model) {
            self.config
                .model_effort
                .shown_models
                .retain(|k| !Self::model_matches_token(model, k));
        } else {
            self.config
                .model_effort
                .shown_models
                .retain(|k| !Self::model_matches_token(model, k));
            self.config
                .model_effort
                .hidden_models
                .push(model.canonical_key());
        }
    }

    fn toggle_provider_visibility_in_config(&mut self, slug: &str) {
        if self.is_provider_hidden(slug) {
            self.config
                .model_effort
                .hidden_providers
                .retain(|p| !p.eq_ignore_ascii_case(slug));
            if let Some(ref mut enabled) = self.config.model_effort.enabled_providers
                && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
            {
                enabled.push(slug.to_string());
            }
        } else {
            self.config
                .model_effort
                .hidden_providers
                .push(slug.to_string());
        }
    }

    fn open_rename_modal(&mut self, session_id: String, current_title: String) {
        self.rename_target_id = Some(session_id);
        self.rename_editor.set_text(current_title);
        self.overlay = ActiveOverlay::RenameModal;
    }

    fn open_confirm_delete(&mut self, session_id: String, title: String) {
        self.confirm_delete_targets = vec![(session_id.clone(), title.clone())];
        self.confirm_delete_target = Some((session_id, title));
        self.overlay = ActiveOverlay::ConfirmDeleteSession;
    }

    fn open_confirm_delete_many(&mut self, targets: Vec<(String, String)>) {
        if targets.is_empty() {
            return;
        }
        self.confirm_delete_target = targets.first().cloned();
        self.confirm_delete_targets = targets;
        self.overlay = ActiveOverlay::ConfirmDeleteSession;
    }

    fn active_attachment_cwd(&self) -> Option<PathBuf> {
        self.active_summary()
            .map(|s| PathBuf::from(&s.cwd))
            .or_else(|| (!self.default_cwd.is_empty()).then(|| PathBuf::from(&self.default_cwd)))
    }

    pub fn session_supports_reasoning(&self, s: &SessionSummary) -> bool {
        if is_non_reasoning_orchestrator_id(&s.model_id) {
            return false;
        }
        self.models
            .iter()
            .find(|m| m.id == s.model_id && m.provider_slug() == s.effective_provider_slug())
            .or_else(|| self.models.iter().find(|m| m.id == s.model_id))
            .is_none_or(|m| m.has_reasoning())
    }

    fn queue_media_attachments(&mut self, incoming: Vec<AttachmentPayload>) {
        if incoming.is_empty() {
            return;
        }
        const MAX_COUNT: usize = 4;
        const MAX_TOTAL_B64: usize = 14_000_000;
        let mut total_b64: usize = self
            .queued_attachments
            .iter()
            .map(|a| a.base64_data.len())
            .sum();
        let mut queued_any = false;
        let mut last_name = String::new();
        for att in incoming {
            if self.queued_attachments.len() >= MAX_COUNT {
                self.status_banner = Some("Error: Maximum 4 attachments queued.".to_string());
                return;
            }
            if total_b64.saturating_add(att.base64_data.len()) > MAX_TOTAL_B64 {
                self.status_banner = Some("Error: Attachments exceed 14MB limit.".to_string());
                return;
            }
            total_b64 += att.base64_data.len();
            last_name = att.filename.clone();
            self.queued_attachments.push(att);
            queued_any = true;
        }
        if queued_any {
            self.status_banner = Some(format!(
                "Attached {last_name} ({} queued) · Press Enter to send.",
                self.queued_attachments.len()
            ));
        }
    }

    fn is_stale_detail_event(&self, hub_epoch: u64, seq: u64) -> bool {
        self.active_detail_snapshot_seq
            .is_some_and(|(ep, sq)| hub_epoch == ep && seq <= sq)
    }

    pub fn apply_clipboard_result(
        &mut self,
        into_btw: bool,
        media_only: bool,
        res: Result<ClipboardPaste, String>,
    ) {
        match res {
            Ok(ClipboardPaste::Media(atts)) => {
                self.queue_media_attachments(atts);
                if into_btw {
                    self.status_banner = Some(format!(
                        "{} (queued on main composer).",
                        self.status_banner.as_deref().unwrap_or("Attached media")
                    ));
                }
            }
            Ok(ClipboardPaste::Text(_)) if media_only => {
                self.status_banner =
                    Some("Error: No image found on system clipboard.".to_string());
            }
            Ok(ClipboardPaste::Text(text)) => {
                if into_btw {
                    self.btw_editor.push_undo();
                    self.btw_editor.insert_str(&text);
                } else {
                    self.sync_editor_from_composer();
                    self.editor.push_undo();
                    self.editor.insert_str(&text);
                    self.sync_composer_from_editor();
                }
            }
            Err(err) => {
                self.status_banner = Some(format!("Error: {err}"));
            }
        }
    }

    fn read_clipboard_cmd(&self, into_btw: bool, media_only: bool) -> Vec<HubCommand> {
        vec![HubCommand::ReadClipboard {
            cwd: self.active_attachment_cwd(),
            into_btw,
            media_only,
        }]
    }

    pub fn handle_paste(&mut self, raw: &str) {
        let cwd = self.active_attachment_cwd();
        match classify_bracketed_paste_in_cwd(raw, cwd.as_deref()) {
            PasteOutcome::MediaAttachments(atts) => {
                self.queue_media_attachments(atts);
            }
            PasteOutcome::Rejected(err) => {
                self.status_banner = Some(format!("Error: {err}"));
            }
            PasteOutcome::PlainText(text) => {
                if self.fullscreen_btw
                    || (self.focus == FocusPane::RightDock
                        && self.right_dock_mode == RightDockMode::Btw)
                {
                    self.btw_editor.push_undo();
                    self.btw_editor.insert_str(&text);
                } else {
                    self.sync_editor_from_composer();
                    self.editor.push_undo();
                    self.editor.insert_str(&text);
                    self.sync_composer_from_editor();
                }
            }
        }
    }

    pub fn scroll_by(&mut self, delta: isize, col: u16, row: u16) {
        match self.overlay {
            ActiveOverlay::ModelPicker => {
                if self.picker_config_mode && self.picker.config_tab == PickerConfigTab::Providers {
                    let len = self.visible_providers().len();
                    if len > 0 {
                        let next = (self.picker.provider_cursor_idx as isize + delta)
                            .clamp(0, (len - 1) as isize);
                        self.picker.provider_cursor_idx = next as usize;
                    }
                } else {
                    let len = self.visible_models().len();
                    if len > 0 {
                        let next = (self.picker.selected_idx as isize + delta)
                            .clamp(0, (len - 1) as isize);
                        self.picker.selected_idx = next as usize;
                    }
                }
            }
            ActiveOverlay::SessionSwitcher => {
                if let Some(ref mut fp) = self.folder_picker {
                    let len = fp.filtered.len();
                    if len > 0 {
                        let next =
                            (fp.selected_idx as isize + delta).clamp(0, (len - 1) as isize);
                        fp.selected_idx = next as usize;
                    }
                } else {
                    let len = self.build_switcher_items().len();
                    if len > 0 {
                        let next = (self.switcher.selected_idx as isize + delta)
                            .clamp(0, (len - 1) as isize);
                        self.switcher.selected_idx = next as usize;
                    }
                }
            }
            ActiveOverlay::TopicsModal => {
                let len = self
                    .active_summary()
                    .map(|s| s.margin.topics.len())
                    .unwrap_or(0);
                if len > 0 {
                    let next =
                        (self.topics_cursor_idx as isize + delta).clamp(0, (len - 1) as isize);
                    self.topics_cursor_idx = next as usize;
                }
            }
            ActiveOverlay::UsedModal => {
                let len = self.active_used_items().len();
                if len > 0 {
                    let next =
                        (self.used_item_cursor_idx as isize + delta).clamp(0, (len - 1) as isize);
                    self.used_item_cursor_idx = next as usize;
                }
            }
            ActiveOverlay::ToastInbox => {
                let len = self.toast_inbox.len();
                if len > 0 {
                    let next =
                        (self.inbox_selected_idx as isize + delta).clamp(0, (len - 1) as isize);
                    self.inbox_selected_idx = next as usize;
                }
            }
            ActiveOverlay::SavedAcpSessions => {
                let len = self.saved_acp_sessions.len();
                if len > 0 {
                    let next = (self.saved_sessions_cursor_idx as isize + delta)
                        .clamp(0, (len - 1) as isize);
                    self.saved_sessions_cursor_idx = next as usize;
                }
            }
            _ => {
                let (over_left, over_right) = {
                    let cache = self.ui_cache.borrow();
                    (
                        rect_contains(cache.pane_rects[0], col, row),
                        rect_contains(cache.pane_rects[2], col, row),
                    )
                };
                if over_left {
                    if delta < 0 {
                        self.left_scroll = self.left_scroll.saturating_sub(delta.unsigned_abs());
                    } else {
                        self.left_scroll = self.left_scroll.saturating_add(delta as usize);
                    }
                } else if over_right {
                    let target = if self.right_dock_mode == RightDockMode::Btw {
                        &mut self.btw_scroll
                    } else {
                        &mut self.margin_scroll
                    };
                    if delta < 0 {
                        *target = target.saturating_sub(delta.unsigned_abs());
                    } else {
                        *target = target.saturating_add(delta as usize);
                    }
                } else if delta < 0 {
                    self.scroll_offset_from_bottom = self
                        .scroll_offset_from_bottom
                        .saturating_add(delta.unsigned_abs());
                } else {
                    self.scroll_offset_from_bottom = self
                        .scroll_offset_from_bottom
                        .saturating_sub(delta as usize);
                }
            }
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<HubCommand> {
        self.handle_mouse_at(mouse, 0)
    }

    pub fn handle_mouse_at(&mut self, mouse: MouseEvent, now_ms: u64) -> Vec<HubCommand> {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.overlay != ActiveOverlay::None {
                    match self.overlay {
                        ActiveOverlay::Leader => {
                            let hit = self
                                .ui_cache
                                .borrow()
                                .leader_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, ch)| *ch);
                            if let Some(ch) = hit {
                                return self.handle_leader_key(
                                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                                    now_ms,
                                );
                            }
                        }
                        ActiveOverlay::HomeDirGuard => {
                            let hit = self
                                .ui_cache
                                .borrow()
                                .home_guard_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                self.home_guard_selected_idx = idx;
                                return self.confirm_home_dir_guard_choice(idx, now_ms);
                            }
                        }
                        ActiveOverlay::SessionSwitcher => {
                            let hit = self
                                .ui_cache
                                .borrow()
                                .switcher_row_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                if let Some(ref mut fp) = self.folder_picker {
                                    let is_dbl = fp.last_click.is_some_and(|(pi, pt)| {
                                        pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                    });
                                    fp.selected_idx = idx;
                                    fp.last_click = Some((idx, now_ms));
                                    if is_dbl {
                                        return self.confirm_selected_folder_picker(now_ms);
                                    }
                                } else {
                                    let is_dbl =
                                        self.last_switcher_click.is_some_and(|(pi, pt)| {
                                            pi == idx
                                                && now_ms > 0
                                                && now_ms.saturating_sub(pt) <= 450
                                        });
                                    self.switcher.selected_idx = idx;
                                    self.last_switcher_click = Some((idx, now_ms));
                                    if is_dbl {
                                        let items = self.build_switcher_items();
                                        return self.activate_selected_switcher_item(&items);
                                    }
                                }
                            }
                        }
                        ActiveOverlay::ModelPicker => {
                            let hit = self
                                .ui_cache
                                .borrow()
                                .picker_row_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                let is_dbl = self.last_picker_click.is_some_and(|(pi, pt)| {
                                    pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                });
                                self.last_picker_click = Some((idx, now_ms));
                                if self.picker_config_mode
                                    && self.picker.config_tab == PickerConfigTab::Providers
                                {
                                    self.picker.provider_cursor_idx = idx;
                                } else {
                                    self.picker.selected_idx = idx;
                                    if is_dbl && !self.picker_config_mode {
                                        return self.handle_picker_key(KeyEvent::new(
                                            KeyCode::Enter,
                                            KeyModifiers::NONE,
                                        ));
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    return Vec::new();
                }

                if self.leader_pinned {
                    let rail_hit = self
                        .ui_cache
                        .borrow()
                        .leader_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, ch)| *ch);
                    if let Some(ch) = rail_hit {
                        return self.handle_leader_key(
                            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                            now_ms,
                        );
                    }
                }
                let (pill, code_hit, detail_hit, dock_hit, left_hit, pane_info) = {
                    let cache = self.ui_cache.borrow();
                    let pill = cache
                        .scroll_pill_rect
                        .is_some_and(|r| rect_contains(r, col, row));
                    let code_hit = cache
                        .code_copy_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, text)| text.clone());
                    let detail_hit = cache
                        .details_hitboxes
                        .iter()
                        .find(|(r, _, _)| rect_contains(*r, col, row))
                        .map(|(_, key, def_open)| (key.clone(), *def_open));
                    let dock_hit = cache
                        .dock_tab_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, h)| h.clone());
                    let left_hit = cache
                        .left_card_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, idx)| *idx);
                    let pane_info = [
                        (0usize, PaneId::LeftSessions, FocusPane::LeftSessions),
                        (1usize, PaneId::CenterChat, FocusPane::CenterComposer),
                        (2usize, PaneId::RightMargin, FocusPane::RightDock),
                    ]
                    .into_iter()
                    .find_map(|(i, id, fp)| {
                        let r = cache.pane_rects[i];
                        rect_contains(r, col, row).then_some((id, r, fp))
                    });
                    (pill, code_hit, detail_hit, dock_hit, left_hit, pane_info)
                };
                if pill {
                    self.scroll_offset_from_bottom = 0;
                    return Vec::new();
                }
                if let Some(code) = code_hit {
                    return vec![HubCommand::CopyOsc52(code)];
                }
                if let Some((key, def_open)) = detail_hit {
                    self.toggle_detail(&key, def_open);
                    return Vec::new();
                }
                if let Some(hit) = dock_hit {
                    return match hit {
                        RightDockTabHit::Overview => {
                            self.right_dock_mode = RightDockMode::Margin;
                            self.set_focus(FocusPane::RightDock);
                            Vec::new()
                        }
                        RightDockTabHit::Btw => {
                            self.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            Vec::new()
                        }
                        RightDockTabHit::SelectBtwTab(ti) => {
                            self.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            if let Some(tab) = self
                                .active_detail
                                .as_ref()
                                .and_then(|d| d.btw_tabs.get(ti))
                                && let Some(sid) = self.active_session_id.clone()
                            {
                                return vec![HubCommand::BtwAction {
                                    session_id: sid,
                                    req: BtwActionRequest::SelectTab {
                                        tab_id: tab.id.clone(),
                                    },
                                }];
                            }
                            Vec::new()
                        }
                        RightDockTabHit::NewBtwTab => {
                            self.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            self.active_session_id
                                .clone()
                                .map(|sid| {
                                    vec![HubCommand::BtwAction {
                                        session_id: sid,
                                        req: BtwActionRequest::NewTab { model_id: None },
                                    }]
                                })
                                .unwrap_or_default()
                        }
                    };
                }
                if let Some(idx) = left_hit {
                    self.left_cursor_idx = idx;
                    self.set_focus(FocusPane::LeftSessions);
                    let target_id = self.unarchived_sessions().get(idx).map(|s| s.id.clone());
                    if let Some(id) = target_id {
                        self.switch_session_draft(Some(&id));
                        self.scroll_offset_from_bottom = 0;
                        return vec![
                            HubCommand::ActivateSession(id.clone()),
                            HubCommand::LoadSessionDetail(id),
                        ];
                    }
                    return Vec::new();
                }
                if let Some((pane_id, rect, fp)) = pane_info {
                    self.set_focus(fp);
                    if let Some(sel) = PaneDragSelection::begin(pane_id, rect, col, row) {
                        self.drag_selection = sel;
                    }
                }
                Vec::new()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.overlay != ActiveOverlay::None {
                    return Vec::new();
                }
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
                self.scroll_by(-3, col, row);
                Vec::new()
            }
            MouseEventKind::ScrollDown => {
                self.scroll_by(3, col, row);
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

        if ctrl && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')) {
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            if self.overlay != ActiveOverlay::None {
                let was_elic = self.overlay == ActiveOverlay::ElicitationModal;
                self.overlay = ActiveOverlay::None;
                self.folder_picker = None;
                self.switcher_notice = None;
                self.visual_select.clear();
                self.confirm_delete_targets.clear();
                self.confirm_delete_target = None;
                self.rename_target_id = None;
                if was_elic
                    && let Some(req) = self.pending_elicitations.first()
                {
                    return vec![HubCommand::ReplyElicitation {
                        request_id: req.request_id.clone(),
                        req: ElicitationReplyRequest {
                            action: ElicitationReplyAction::Cancel,
                            values: BTreeMap::new(),
                        },
                    }];
                }
                return Vec::new();
            }
            if self.fullscreen_btw {
                self.fullscreen_btw = false;
                return Vec::new();
            }
            if self.focus != FocusPane::CenterComposer {
                self.set_focus(FocusPane::CenterComposer);
                return Vec::new();
            }
            self.sync_editor_from_composer();
            if matches!(
                self.editor.vim_mode(),
                VimMode::VisualChar | VimMode::VisualLine
            ) {
                self.editor.enter_normal_mode();
                return Vec::new();
            }
            if !self.editor.is_empty() {
                self.editor.push_undo();
                self.editor.clear();
                self.editor.enter_insert_mode();
                self.sync_composer_from_editor();
                return Vec::new();
            }
            if let Some(active) = self.active_summary()
                && matches!(
                    active.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                )
            {
                return vec![HubCommand::CancelTurn(active.id.clone())];
            }
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }

        let km = self.config.keymaps.clone();
        if self.overlay != ActiveOverlay::None {
            if key_matches(&key, &km.leader_mode) && self.overlay == ActiveOverlay::Leader {
                self.overlay = ActiveOverlay::None;
                return Vec::new();
            }
            return match self.overlay {
                ActiveOverlay::ModelPicker => {
                    if key_matches(&key, &km.model_picker) {
                        self.overlay = ActiveOverlay::None;
                        return Vec::new();
                    }
                    if key_matches(&key, &km.model_lock)
                        || (alt && shift && matches!(key.code, KeyCode::Char('k' | 'K')))
                    {
                        return self.toggle_active_lock();
                    }
                    if key_matches(&key, &km.toast_allow) && !self.pending_dialogs.is_empty() {
                        return self.reply_newest_dialog(0);
                    }
                    if key_matches(&key, &km.toast_deny) && !self.pending_dialogs.is_empty() {
                        return self.reply_newest_dialog(1);
                    }
                    if key_matches(&key, &km.toast_undo) {
                        return self.trigger_newest_undo();
                    }
                    self.handle_picker_key(key)
                }
                ActiveOverlay::SessionSwitcher => {
                    if key_matches(&key, &km.switch_sessions) {
                        self.folder_picker = None;
                        self.overlay = ActiveOverlay::None;
                        return Vec::new();
                    }
                    if key_matches(&key, &km.open_folder) {
                        if self.folder_picker.is_some() {
                            self.folder_picker = None;
                            self.overlay = ActiveOverlay::None;
                        } else {
                            let from_web = matches!(
                                parse_switcher_query(&self.switcher.query),
                                SwitcherMode::WebChats { .. }
                            );
                            self.open_folder_picker(false, from_web, now_ms);
                        }
                        return Vec::new();
                    }
                    if key_matches(&key, &km.web_chats) {
                        if self.folder_picker.is_none()
                            && matches!(
                                parse_switcher_query(&self.switcher.query),
                                SwitcherMode::WebChats { .. }
                            )
                        {
                            self.overlay = ActiveOverlay::None;
                        } else {
                            self.open_switcher("@", now_ms);
                        }
                        return Vec::new();
                    }
                    if key_matches(&key, &km.new_session) {
                        let items = self.build_switcher_items();
                        let cwd = self
                            .selected_switcher_session(&items)
                            .and_then(|(id, _)| self.sessions.iter().find(|s| s.id == id))
                            .map(|s| s.cwd.clone())
                            .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                            .unwrap_or_else(|| self.default_cwd.clone());
                        self.folder_picker = None;
                        return self.create_new_session_in_cwd(cwd, None);
                    }
                    if key_matches(&key, &km.close_session) && self.folder_picker.is_none() {
                        return self.archive_selected_switcher_session();
                    }
                    self.handle_switcher_key(key, now_ms)
                }
                ActiveOverlay::ToastInbox => {
                    if key_matches(&key, &km.toast_inbox) {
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
                ActiveOverlay::HomeDirGuard => self.handle_home_dir_guard_key(key, now_ms),
                ActiveOverlay::None => unreachable!(),
            };
        }

        if alt && matches!(key.code, KeyCode::Enter) && self.focus == FocusPane::CenterComposer {
            return self.submit_composer(PromptDelivery::SteerInterrupt, now_ms);
        }
        if ctrl
            && matches!(key.code, KeyCode::Char('l' | 'L'))
            && !(self.fullscreen_btw
                || (self.focus == FocusPane::RightDock
                    && self.right_dock_mode == RightDockMode::Btw))
        {
            self.open_model_picker();
            return Vec::new();
        }
        if ctrl && matches!(key.code, KeyCode::Char('o' | 'O')) {
            self.details_expanded = !self.details_expanded;
            self.details_force_collapsed = !self.details_expanded;
            self.details_overrides.clear();
            return Vec::new();
        }
        if ctrl
            && matches!(key.code, KeyCode::Char('d' | 'D'))
            && !self.fullscreen_btw
            && self.focus == FocusPane::CenterComposer
            && self.editor.vim_mode() == VimMode::Insert
        {
            self.sync_editor_from_composer();
            if self.editor.is_empty() {
                self.should_quit = true;
                return vec![HubCommand::Quit];
            }
        }
        if key_matches(&key, &km.leader_mode) {
            self.overlay = ActiveOverlay::Leader;
            return Vec::new();
        }
        if key_matches(&key, &km.switch_sessions) {
            self.open_switcher("", now_ms);
            return Vec::new();
        }
        if key_matches(&key, &km.new_session) {
            let cwd = self
                .active_summary()
                .map(|s| s.cwd.clone())
                .unwrap_or_else(|| self.default_cwd.clone());
            return self.create_new_session_in_cwd(cwd, None);
        }
        if key_matches(&key, &km.web_chats) {
            self.open_switcher("@", now_ms);
            return Vec::new();
        }
        if key_matches(&key, &km.model_picker) {
            self.open_model_picker();
            return Vec::new();
        }
        if key_matches(&key, &km.toast_inbox) {
            self.inbox_selected_idx = 0;
            self.overlay = ActiveOverlay::ToastInbox;
            return Vec::new();
        }
        if key_matches(&key, &km.open_folder) {
            self.open_folder_picker(true, false, now_ms);
            return Vec::new();
        }
        if key_matches(&key, &km.gw_action_bar) {
            if self.is_active_session_gw() {
                return self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms);
            }
            self.overlay = ActiveOverlay::KeymapHelp;
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_sessions_sidebar) {
            self.show_left_sidebar = !self.show_left_sidebar;
            if !self.show_left_sidebar && self.focus == FocusPane::LeftSessions {
                self.set_focus(FocusPane::CenterComposer);
                self.visual_select.clear();
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_margin_sidebar) {
            self.show_right_dock = !self.show_right_dock;
            if !self.show_right_dock
                && (self.focus == FocusPane::RightDock || self.fullscreen_btw)
            {
                self.set_focus(FocusPane::CenterComposer);
                self.fullscreen_btw = false;
            }
            return Vec::new();
        }
        if key_matches(&key, &km.focus_sessions_sidebar) {
            if self.show_left_sidebar && self.focus == FocusPane::LeftSessions {
                self.set_focus(FocusPane::CenterComposer);
            } else {
                self.show_left_sidebar = true;
                self.set_focus(FocusPane::LeftSessions);
                let live_len = self.unarchived_sessions().len();
                if live_len > 0 && self.left_cursor_idx >= live_len {
                    self.left_cursor_idx = live_len - 1;
                }
            }
            return Vec::new();
        }
        if key_matches(&key, &km.focus_margin_sidebar) {
            if self.show_right_dock && self.focus == FocusPane::RightDock {
                self.set_focus(FocusPane::CenterComposer);
            } else {
                self.show_right_dock = true;
                self.set_focus(FocusPane::RightDock);
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_btw) {
            self.show_right_dock = true;
            self.right_dock_mode = match self.right_dock_mode {
                RightDockMode::Margin => RightDockMode::Btw,
                RightDockMode::Btw => RightDockMode::Margin,
            };
            return Vec::new();
        }
        if key_matches(&key, &km.fullscreen_btw) {
            self.fullscreen_btw = !self.fullscreen_btw;
            if self.fullscreen_btw {
                self.right_dock_mode = RightDockMode::Btw;
            }
            return Vec::new();
        }
        if alt && shift && matches!(key.code, KeyCode::Char('k' | 'K')) {
            return self.toggle_active_lock();
        }
        if km.model_lock != km.prev_session && key_matches(&key, &km.model_lock) {
            return self.toggle_active_lock();
        }
        if key_matches(&key, &km.next_session) || (alt && matches!(key.code, KeyCode::Down)) {
            return self.cycle_session(1);
        }
        if key_matches(&key, &km.prev_session) || (alt && matches!(key.code, KeyCode::Up)) {
            return self.cycle_session(-1);
        }
        if key_matches(&key, &km.next_model) {
            return self.cycle_model(1);
        }
        if key_matches(&key, &km.prev_model) {
            return self.cycle_model(-1);
        }
        if key_matches(&key, &km.cycle_effort) {
            return self.cycle_active_effort();
        }
        if key_matches(&key, &km.close_session) {
            return self
                .active_session_id
                .clone()
                .map(|id| vec![HubCommand::ArchiveSession(id)])
                .unwrap_or_default();
        }
        if key_matches(&key, &km.toast_allow) && !self.pending_dialogs.is_empty() {
            return self.reply_newest_dialog(0);
        }
        if key_matches(&key, &km.toast_deny) && !self.pending_dialogs.is_empty() {
            return self.reply_newest_dialog(1);
        }
        if key_matches(&key, &km.delete_session) {
            if !self.pending_dialogs.is_empty() && km.delete_session == km.toast_deny {
                return self.reply_newest_dialog(1);
            }
            if let Some(active) = self.active_summary().cloned() {
                self.open_confirm_delete(active.id, active.title);
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toast_undo) {
            return self.trigger_newest_undo();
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
                if apply_readline_key(&mut self.elic_text_editor, key, self.kitty_enhanced) {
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
            KeyCode::Char('g') => {
                self.topics_cursor_idx = 0;
            }
            KeyCode::Char('G') => {
                self.topics_cursor_idx = len.saturating_sub(1);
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
                    self.used_item_cursor_idx = (self.used_item_cursor_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.used_item_cursor_idx = self.used_item_cursor_idx.saturating_sub(1);
            }
            KeyCode::Char('g') => {
                self.used_item_cursor_idx = 0;
            }
            KeyCode::Char('G') => {
                self.used_item_cursor_idx = len.saturating_sub(1);
            }
            KeyCode::Char('y') => {
                let idx = self.used_item_cursor_idx.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx) {
                    let cwd = self
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .unwrap_or(self.default_cwd.as_str());
                    return vec![HubCommand::CopyOsc52(format_paste_path(raw_path, cwd))];
                }
            }
            KeyCode::Char('@') | KeyCode::Enter => {
                let idx = self.used_item_cursor_idx.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx) {
                    let cwd = self
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .unwrap_or(self.default_cwd.as_str());
                    let rel = format_paste_path(raw_path, cwd);
                    self.sync_editor_from_composer();
                    self.editor.push_undo();
                    self.editor.insert_str(&format!("@{rel} "));
                    self.sync_composer_from_editor();
                }
                self.overlay = ActiveOverlay::None;
                self.set_focus(FocusPane::CenterComposer);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_confirm_delete_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.overlay = ActiveOverlay::None;
                let mut targets = std::mem::take(&mut self.confirm_delete_targets);
                if targets.is_empty()
                    && let Some(single) = self.confirm_delete_target.take()
                {
                    targets.push(single);
                } else {
                    self.confirm_delete_target = None;
                }
                let active = self.active_session_id.clone();
                let mut rest = Vec::new();
                let mut last_active = Vec::new();
                for (sid, _) in targets {
                    if self.sessions.iter().any(|s| s.id == sid) {
                        if active.as_deref() == Some(sid.as_str()) {
                            last_active.push(HubCommand::DeleteSession(sid));
                        } else {
                            rest.push(HubCommand::DeleteSession(sid));
                        }
                    }
                }
                rest.extend(last_active);
                rest
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.confirm_delete_targets.clear();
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
                if !apply_readline_key(&mut self.rename_editor, key, self.kitty_enhanced)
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

    fn handle_home_dir_guard_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Char('j' | 'J') if ctrl => {
                self.home_guard_selected_idx = (self.home_guard_selected_idx + 1).min(2);
                Vec::new()
            }
            KeyCode::Char('k' | 'K') if ctrl => {
                self.home_guard_selected_idx = self.home_guard_selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.home_guard_selected_idx = (self.home_guard_selected_idx + 1).min(2);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.home_guard_selected_idx = self.home_guard_selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('1') => {
                self.home_guard_selected_idx = 0;
                self.confirm_home_dir_guard_choice(0, now_ms)
            }
            KeyCode::Char('2') => {
                self.home_guard_selected_idx = 1;
                self.confirm_home_dir_guard_choice(1, now_ms)
            }
            KeyCode::Char('3') => {
                self.home_guard_selected_idx = 2;
                self.confirm_home_dir_guard_choice(2, now_ms)
            }
            KeyCode::Enter => self.confirm_home_dir_guard_choice(self.home_guard_selected_idx, now_ms),
            _ => Vec::new(),
        }
    }

    fn confirm_home_dir_guard_choice(&mut self, choice: usize, now_ms: u64) -> Vec<HubCommand> {
        match choice {
            0 => {
                self.open_folder_picker(true, false, now_ms);
                Vec::new()
            }
            1 => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            _ => {
                if let Some(sid) = self.active_session_id.clone() {
                    self.home_guard_approved_sessions.insert(sid);
                }
                self.overlay = ActiveOverlay::None;
                self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms)
            }
        }
    }

    fn handle_leader_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        match key.code {
            KeyCode::Char('?') => {
                self.leader_pinned = !self.leader_pinned;
                self.overlay = ActiveOverlay::None;
                return Vec::new();
            }
            KeyCode::Tab => {
                self.leader_group_filter = match self.leader_group_filter {
                    None => Some(1),
                    Some(1) => Some(2),
                    Some(2) => Some(3),
                    _ => None,
                };
                return Vec::new();
            }
            KeyCode::BackTab => {
                self.leader_group_filter = match self.leader_group_filter {
                    None => Some(3),
                    Some(3) => Some(2),
                    Some(2) => Some(1),
                    _ => None,
                };
                return Vec::new();
            }
            KeyCode::Char('0') => {
                self.leader_group_filter = None;
                return Vec::new();
            }
            _ => {}
        }

        let is_gw = self.is_active_session_gw();
        self.overlay = ActiveOverlay::None;
        match key.code {
            KeyCode::Char('1') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Auto)),
                now_ms,
            ),
            KeyCode::Char('2') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Plan)),
                now_ms,
            ),
            KeyCode::Char('3') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Default)),
                now_ms,
            ),
            KeyCode::Char('s') => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            KeyCode::Char('n') => {
                let cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            KeyCode::Char('r') if is_gw => {
                self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms)
            }
            KeyCode::Char('t') if is_gw => {
                self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Status), now_ms)
            }
            KeyCode::Char('e') if is_gw => {
                self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Save), now_ms)
            }
            KeyCode::Char('w') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Chats), now_ms)
                } else {
                    self.open_switcher("@", now_ms);
                    Vec::new()
                }
            }
            KeyCode::Char('o') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::OpenActive), now_ms)
                } else {
                    self.open_folder_picker(true, false, now_ms);
                    Vec::new()
                }
            }
            KeyCode::Char('g') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Config), now_ms)
                } else {
                    self.overlay = ActiveOverlay::KeymapHelp;
                    Vec::new()
                }
            }
            KeyCode::Char('p') => {
                self.open_model_picker();
                Vec::new()
            }
            KeyCode::Char('i') => {
                self.inbox_selected_idx = 0;
                self.overlay = ActiveOverlay::ToastInbox;
                Vec::new()
            }
            KeyCode::Char('j') => self.cycle_session(1),
            KeyCode::Char('k') => self.cycle_session(-1),
            KeyCode::Char('K') => {
                self.overlay = ActiveOverlay::KeymapHelp;
                Vec::new()
            }
            KeyCode::Char('L') => self.toggle_active_lock(),
            KeyCode::Char(']') => self.cycle_model(1),
            KeyCode::Char('[') => self.cycle_model(-1),
            KeyCode::Char('m') => self.cycle_active_effort(),
            KeyCode::Char(',') => {
                self.show_left_sidebar = !self.show_left_sidebar;
                if !self.show_left_sidebar && self.focus == FocusPane::LeftSessions {
                    self.set_focus(FocusPane::CenterComposer);
                    self.visual_select.clear();
                }
                Vec::new()
            }
            KeyCode::Char('.') => {
                self.show_right_dock = !self.show_right_dock;
                if !self.show_right_dock
                    && (self.focus == FocusPane::RightDock || self.fullscreen_btw)
                {
                    self.set_focus(FocusPane::CenterComposer);
                    self.fullscreen_btw = false;
                }
                Vec::new()
            }
            KeyCode::Char('h') => {
                self.show_left_sidebar = true;
                self.set_focus(FocusPane::LeftSessions);
                Vec::new()
            }
            KeyCode::Char('l') => {
                self.show_right_dock = true;
                self.set_focus(FocusPane::RightDock);
                Vec::new()
            }
            KeyCode::Char('b') => {
                self.show_right_dock = true;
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
            KeyCode::Char('x') => self
                .active_session_id
                .clone()
                .map(|id| vec![HubCommand::ArchiveSession(id)])
                .unwrap_or_default(),
            KeyCode::Char('y') => {
                self.dispatch_slash_command(SlashCommand::Clip(ClipTarget::LastReply), now_ms)
            }
            KeyCode::Char('v') => self.dispatch_slash_command(SlashCommand::View(None), now_ms),
            KeyCode::Char('a') => {
                if !self.pending_dialogs.is_empty() {
                    self.reply_newest_dialog(0)
                } else {
                    self.set_focus(FocusPane::CenterComposer);
                    self.editor.set_text("/attach ".to_string());
                    self.editor.cursor = self.editor.text.len();
                    self.editor.enter_insert_mode();
                    self.sync_composer_from_editor();
                    Vec::new()
                }
            }
            KeyCode::Char('d') => {
                if !self.pending_dialogs.is_empty() {
                    return self.reply_newest_dialog(1);
                }
                if let Some(active) = self.active_summary().cloned() {
                    self.open_confirm_delete(active.id, active.title);
                }
                Vec::new()
            }
            KeyCode::Char('z') => self.trigger_newest_undo(),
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

    fn selected_switcher_targets(&mut self, items: &[DisplaySwitcherItem]) -> Vec<(String, String)> {
        let idx = self
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        if self.visual_select.is_active() {
            let keys: Vec<String> = items
                .iter()
                .map(|it| match it {
                    DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                        row.session_id.clone()
                    }
                    _ => String::new(),
                })
                .collect();
            let indices = self.visual_select.resolve_indices(&keys, idx);
            let mut out = Vec::new();
            for i in indices {
                if let Some(DisplaySwitcherItem::Session { row, summary }) = items.get(i)
                    && !row.tombstoned
                {
                    let title = summary
                        .as_ref()
                        .map(|s| s.title.clone())
                        .unwrap_or_default();
                    out.push((row.session_id.clone(), title));
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.selected_switcher_session(items).into_iter().collect()
    }

    fn refilter_folder_picker(&mut self) {
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        let home = self.home_dir.clone();
        if let Some(ref mut fp) = self.folder_picker {
            fp.filtered = filter_and_augment_folders(&fp.candidates, &fp.query, &cur_cwd, home.as_deref());
            if fp.filtered.is_empty() {
                fp.selected_idx = 0;
            } else if fp.selected_idx >= fp.filtered.len() {
                fp.selected_idx = fp.filtered.len() - 1;
            }
        }
    }

    fn exit_folder_picker(&mut self, now_ms: u64) {
        let (return_to_web, started_in_folder) = self
            .folder_picker
            .as_ref()
            .map(|fp| (fp.return_to_web_chat, fp.started_in_folder_mode))
            .unwrap_or((false, true));
        self.folder_picker = None;
        self.switcher_notice = None;
        self.switcher_search_mode = false;
        if return_to_web {
            self.switcher.set_query("@".to_string(), &self.sessions, now_ms);
        } else if started_in_folder {
            self.overlay = ActiveOverlay::None;
        }
    }

    fn confirm_selected_folder_picker(&mut self, now_ms: u64) -> Vec<HubCommand> {
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        let Some((query, sel_cand, return_to_web)) = self.folder_picker.as_ref().map(|fp| {
            (
                fp.query.clone(),
                fp.filtered.get(fp.selected_idx).cloned(),
                fp.return_to_web_chat,
            )
        }) else {
            return Vec::new();
        };
        let parsed = parse_folder_input(&query);
        let raw_trimmed = parsed.path_query.trim();
        let exact_typed = if raw_trimmed.is_empty() {
            None
        } else {
            let exp = expand_folder_query_path(raw_trimmed, &cur_cwd, self.home_dir.as_deref());
            exp.is_dir().then(|| exp.display().to_string())
        };
        let resolved_cwd = sel_cand
            .map(|c| c.cwd)
            .or(exact_typed)
            .unwrap_or_else(|| {
                if raw_trimmed.is_empty() {
                    String::new()
                } else {
                    expand_folder_query_path(raw_trimmed, &cur_cwd, self.home_dir.as_deref())
                        .display()
                        .to_string()
                }
            });

        if resolved_cwd.is_empty() || !Path::new(&resolved_cwd).is_dir() {
            let shown = if raw_trimmed.is_empty() {
                resolved_cwd.as_str()
            } else {
                raw_trimmed
            };
            self.switcher_notice = Some(format!("Folder not found: {shown}"));
            return Vec::new();
        }

        self.folder_picker = None;
        self.switcher_notice = None;
        self.switcher_search_mode = false;
        if return_to_web {
            self.web_chat_target_cwd = Some(resolved_cwd);
            self.switcher
                .set_query("@".to_string(), &self.sessions, now_ms);
            return Vec::new();
        }

        self.stage_pending_folder_draft(normalize_clean_path(Path::new(&resolved_cwd)));
        self.create_new_session_in_cwd(resolved_cwd, parsed.worktree_slug)
    }

    fn handle_folder_picker_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let flen = self.folder_picker.as_ref().map(|fp| fp.filtered.len()).unwrap_or(0);

        match key.code {
            KeyCode::Up => {
                if let Some(ref mut fp) = self.folder_picker {
                    fp.selected_idx = fp.selected_idx.saturating_sub(1);
                }
                return Vec::new();
            }
            KeyCode::Down => {
                if let Some(ref mut fp) = self.folder_picker
                    && flen > 0
                {
                    fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
                }
                return Vec::new();
            }
            KeyCode::Char('k' | 'K') if ctrl => {
                if let Some(ref mut fp) = self.folder_picker {
                    fp.selected_idx = fp.selected_idx.saturating_sub(1);
                }
                return Vec::new();
            }
            KeyCode::Char('j' | 'J') if ctrl => {
                if let Some(ref mut fp) = self.folder_picker
                    && flen > 0
                {
                    fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
                }
                return Vec::new();
            }
            KeyCode::PageUp => {
                if let Some(ref mut fp) = self.folder_picker {
                    fp.selected_idx = fp.selected_idx.saturating_sub(6);
                }
                return Vec::new();
            }
            KeyCode::PageDown => {
                if let Some(ref mut fp) = self.folder_picker
                    && flen > 0
                {
                    fp.selected_idx = (fp.selected_idx + 6).min(flen - 1);
                }
                return Vec::new();
            }
            KeyCode::Tab => {
                let drill = self
                    .folder_picker
                    .as_ref()
                    .and_then(|fp| fp.filtered.get(fp.selected_idx))
                    .map(|c| format!("{}/", c.display_path.trim_end_matches('/')));
                if let Some(q) = drill {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.query = q;
                        fp.selected_idx = 0;
                    }
                    self.switcher_search_mode = true;
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                }
                return Vec::new();
            }
            _ => {}
        }

        if self.switcher_search_mode {
            match key.code {
                KeyCode::Esc => {
                    self.switcher_search_mode = false;
                    let had_query = self
                        .folder_picker
                        .as_ref()
                        .is_some_and(|fp| !fp.query.is_empty());
                    if had_query {
                        if let Some(ref mut fp) = self.folder_picker {
                            fp.query.clear();
                            fp.selected_idx = 0;
                        }
                        self.refilter_folder_picker();
                    }
                    self.switcher_notice = None;
                    Vec::new()
                }
                KeyCode::Enter => {
                    let cur_cwd = self
                        .active_summary()
                        .map(|s| s.cwd.clone())
                        .unwrap_or_else(|| self.default_cwd.clone());
                    let q = self
                        .folder_picker
                        .as_ref()
                        .map(|fp| fp.query.clone())
                        .unwrap_or_default();
                    let parsed = parse_folder_input(&q);
                    let raw_trimmed = parsed.path_query.trim();
                    let exact = !raw_trimmed.is_empty()
                        && expand_folder_query_path(raw_trimmed, &cur_cwd, self.home_dir.as_deref())
                            .is_dir();
                    if flen == 1 || exact {
                        self.confirm_selected_folder_picker(now_ms)
                    } else {
                        self.switcher_search_mode = false;
                        Vec::new()
                    }
                }
                KeyCode::Char('u' | 'U') if ctrl => {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.query.clear();
                        fp.selected_idx = 0;
                    }
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                    Vec::new()
                }
                KeyCode::Char('w' | 'W') if ctrl => {
                    if let Some(ref mut fp) = self.folder_picker {
                        let mut ed = TextEditor::with_text(fp.query.clone());
                        ed.delete_word_back();
                        fp.query = ed.text;
                        fp.selected_idx = 0;
                    }
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                    Vec::new()
                }
                KeyCode::Char('h' | 'H') if ctrl => {
                    if let Some(ref mut fp) = self.folder_picker {
                        if self.kitty_enhanced {
                            let mut ed = TextEditor::with_text(fp.query.clone());
                            ed.delete_word_back();
                            fp.query = ed.text;
                        } else {
                            fp.query.pop();
                        }
                        fp.selected_idx = 0;
                    }
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                    Vec::new()
                }
                KeyCode::Backspace => {
                    if let Some(ref mut fp) = self.folder_picker {
                        if ctrl || alt {
                            let mut ed = TextEditor::with_text(fp.query.clone());
                            ed.delete_word_back();
                            fp.query = ed.text;
                        } else {
                            fp.query.pop();
                        }
                        fp.selected_idx = 0;
                    }
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                    Vec::new()
                }
                KeyCode::Char(ch) if !ctrl && !alt => {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.query.push(ch);
                        fp.selected_idx = 0;
                    }
                    self.switcher_notice = None;
                    self.refilter_folder_picker();
                    Vec::new()
                }
                _ => Vec::new(),
            }
        } else {
            match key.code {
                KeyCode::Char('/') => {
                    self.switcher_search_mode = true;
                    self.switcher_notice = None;
                    Vec::new()
                }
                KeyCode::Char('j') => {
                    if let Some(ref mut fp) = self.folder_picker
                        && flen > 0
                    {
                        fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
                    }
                    Vec::new()
                }
                KeyCode::Char('k') => {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.selected_idx = fp.selected_idx.saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.selected_idx = 0;
                    }
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.selected_idx = flen.saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Char('o' | 'O') => {
                    self.exit_folder_picker(now_ms);
                    Vec::new()
                }
                KeyCode::Char('q') => {
                    self.folder_picker = None;
                    self.switcher_notice = None;
                    self.overlay = ActiveOverlay::None;
                    Vec::new()
                }
                KeyCode::Esc => {
                    let had_query = self
                        .folder_picker
                        .as_ref()
                        .is_some_and(|fp| !fp.query.is_empty());
                    if had_query {
                        if let Some(ref mut fp) = self.folder_picker {
                            fp.query.clear();
                            fp.selected_idx = 0;
                        }
                        self.switcher_notice = None;
                        self.refilter_folder_picker();
                    } else {
                        self.exit_folder_picker(now_ms);
                    }
                    Vec::new()
                }
                KeyCode::Enter => self.confirm_selected_folder_picker(now_ms),
                _ => Vec::new(),
            }
        }
    }

    fn handle_switcher_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        if self.folder_picker.is_some() {
            return self.handle_folder_picker_key(key, now_ms);
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let items = self.build_switcher_items();
        let item_len = items.len();

        if matches!(key.code, KeyCode::Tab) {
            self.jump_switcher_display_section(1, now_ms);
            return Vec::new();
        }
        if matches!(key.code, KeyCode::BackTab) {
            self.jump_switcher_display_section(-1, now_ms);
            return Vec::new();
        }

        if ctrl {
            match key.code {
                KeyCode::Char('j' | 'J') => {
                    self.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('k' | 'K') => {
                    self.switcher.touch_interaction(now_ms);
                    self.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
                    return Vec::new();
                }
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
                KeyCode::Char('h') | KeyCode::Char('H') if self.switcher_search_mode => {
                    let mut q = self.switcher.query.clone();
                    if self.kitty_enhanced {
                        let mut ed = TextEditor::with_text(q);
                        ed.delete_word_back();
                        q = ed.text;
                    } else {
                        q.pop();
                    }
                    self.switcher.set_query(q, &self.sessions, now_ms);
                    return Vec::new();
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    if self.switcher_search_mode {
                        self.switcher
                            .set_query(String::new(), &self.sessions, now_ms);
                    } else {
                        self.switcher.selected_idx =
                            self.switcher.selected_idx.saturating_sub(10);
                    }
                    return Vec::new();
                }
                KeyCode::Char('d') | KeyCode::Char('D') if !self.switcher_search_mode => {
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 10).min(item_len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('a') | KeyCode::Char('A') if !self.switcher_search_mode => {
                    let session_rows: Vec<(usize, String)> = items
                        .iter()
                        .enumerate()
                        .filter_map(|(i, it)| match it {
                            DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                                Some((i, row.session_id.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    if let (Some((_, first_id)), Some((last_idx, _))) =
                        (session_rows.first(), session_rows.last())
                    {
                        self.visual_select.select_all(first_id.clone());
                        self.switcher.selected_idx = *last_idx;
                    }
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
                    self.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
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
                KeyCode::PageUp => {
                    self.switcher.selected_idx = self.switcher.selected_idx.saturating_sub(6);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 6).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    let mut q = self.switcher.query.clone();
                    if ctrl || alt {
                        let mut ed = TextEditor::with_text(q);
                        ed.delete_word_back();
                        q = ed.text;
                    } else {
                        q.pop();
                    }
                    self.switcher.set_query(q, &self.sessions, now_ms);
                    Vec::new()
                }
                KeyCode::Enter => {
                    let mode = parse_switcher_query(&self.switcher.query);
                    let lock_filter = match mode {
                        SwitcherMode::Sessions { ref query } => !query.trim().is_empty(),
                        SwitcherMode::StatusFilter { .. } => true,
                        _ => false,
                    };
                    if lock_filter {
                        self.switcher_search_mode = false;
                        Vec::new()
                    } else {
                        self.activate_selected_switcher_item(&items)
                    }
                }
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
                KeyCode::Esc => {
                    if self.visual_select.is_active() {
                        self.visual_select.clear();
                        self.switcher_notice = None;
                    } else if self.entered_web_from_sessions
                        && matches!(
                            parse_switcher_query(&self.switcher.query),
                            SwitcherMode::WebChats { .. }
                        )
                    {
                        self.entered_web_from_sessions = false;
                        self.switcher
                            .set_query(String::new(), &self.sessions, now_ms);
                    } else if !self.switcher.query.is_empty() {
                        self.switcher
                            .set_query(String::new(), &self.sessions, now_ms);
                    } else if self.switcher.show_archived {
                        self.switcher.toggle_show_archived(&self.sessions);
                    } else {
                        self.overlay = ActiveOverlay::None;
                    }
                    Vec::new()
                }
                KeyCode::Char('q') => {
                    self.visual_select.clear();
                    self.overlay = ActiveOverlay::None;
                    Vec::new()
                }
                KeyCode::Char('/') => {
                    self.switcher_search_mode = true;
                    Vec::new()
                }
                KeyCode::Char('A') => {
                    self.visual_select.clear();
                    self.switcher.toggle_show_archived(&self.sessions);
                    Vec::new()
                }
                KeyCode::Char('v') => {
                    if let Some((sid, _)) = self.selected_switcher_session(&items) {
                        self.visual_select.toggle(sid);
                    }
                    Vec::new()
                }
                KeyCode::Char('u') => self.activate_selected_switcher_item(&items),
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
                    self.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if item_len > 0 {
                        self.switcher.selected_idx =
                            (self.switcher.selected_idx + 6).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.switcher.selected_idx = self.switcher.selected_idx.saturating_sub(6);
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
                KeyCode::Char('o' | 'O') => {
                    let from_web = matches!(
                        parse_switcher_query(&self.switcher.query),
                        SwitcherMode::WebChats { .. }
                    );
                    self.open_folder_picker(false, from_web, now_ms);
                    Vec::new()
                }
                KeyCode::Char('w' | 'W') => {
                    self.visual_select.clear();
                    self.switcher_notice = None;
                    self.entered_web_from_sessions = true;
                    self.switcher
                        .set_query("@".to_string(), &self.sessions, now_ms);
                    Vec::new()
                }
                KeyCode::Char('n' | 'N') => {
                    let cwd = self
                        .selected_switcher_session(&items)
                        .and_then(|(id, _)| self.sessions.iter().find(|s| s.id == id))
                        .map(|s| s.cwd.clone())
                        .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                        .unwrap_or_else(|| self.default_cwd.clone());
                    self.create_new_session_in_cwd(cwd, None)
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
                KeyCode::Char('r' | 'R') => {
                    if matches!(
                        parse_switcher_query(&self.switcher.query),
                        SwitcherMode::WebChats { .. }
                    ) {
                        return self
                            .dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms);
                    }
                    if let Some((sid, title)) = self.selected_switcher_session(&items) {
                        self.open_rename_modal(sid, title);
                    }
                    Vec::new()
                }
                KeyCode::Char('x' | 'X') => self.archive_selected_switcher_session(),
                KeyCode::Char('a') => {
                    if self.switcher.show_archived {
                        self.activate_selected_switcher_item(&items)
                    } else {
                        self.archive_selected_switcher_session()
                    }
                }
                KeyCode::Char('d' | 'D') => {
                    let targets = self.selected_switcher_targets(&items);
                    self.visual_select.clear();
                    self.open_confirm_delete_many(targets);
                    Vec::new()
                }
                KeyCode::Enter => self.activate_selected_switcher_item(&items),
                KeyCode::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
                    if let Some(target_id) = self.switcher.try_digit_jump(ch, &self.sessions) {
                        let carried = self.take_unsent_home_draft_if_any();
                        self.visual_select.clear();
                        self.overlay = ActiveOverlay::None;
                        self.switch_session_draft(Some(&target_id));
                        self.restore_carried_draft(carried);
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
                let carried = if self.active_session_id.as_deref() != Some(row.session_id.as_str())
                {
                    self.take_unsent_home_draft_if_any()
                } else {
                    None
                };
                self.visual_select.clear();
                self.overlay = ActiveOverlay::None;
                self.switch_session_draft(Some(&row.session_id));
                self.restore_carried_draft(carried);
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
                let cwd = self
                    .web_chat_target_cwd
                    .clone()
                    .or_else(|| {
                        self.active_summary()
                            .filter(|s| !is_home_dir(Path::new(&s.cwd), self.home_dir.as_deref()))
                            .map(|s| s.cwd.clone())
                    })
                    .unwrap_or_else(|| self.default_cwd.clone());
                vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid: entry.id.clone(),
                    cwd,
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
                    "folder" => {
                        self.open_folder_picker(true, false, 0);
                        Vec::new()
                    }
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
        let targets = self.selected_switcher_targets(&items);
        self.visual_select.clear();
        targets
            .into_iter()
            .map(|(sid, _)| HubCommand::ArchiveSession(sid))
            .collect()
    }

    fn reorder_models_in_picker(&mut self, rows: &[PickerRow], idx: usize, delta: isize) -> Vec<HubCommand> {
        let Some(PickerRow::Model { model, .. }) = rows.get(idx) else {
            return Vec::new();
        };
        let slug = model.provider_slug().to_string();
        let groups = group_models_by_provider(
            &self.models,
            &self.config.model_effort,
            self.picker_config_mode,
        );
        let prov_keys: Vec<String> = groups
            .into_iter()
            .find(|g| g.provider.eq_ignore_ascii_case(&slug))
            .map(|g| g.models.into_iter().map(|m| m.canonical_key()).collect())
            .unwrap_or_default();

        let targets: Vec<String> = if self.picker_config_mode && self.visual_select.is_active() {
            let row_keys: Vec<String> = rows
                .iter()
                .map(|r| {
                    let PickerRow::Model { model: m, .. } = r;
                    m.canonical_key()
                })
                .collect();
            let mut sel: Vec<String> = self
                .visual_select
                .resolve_indices(&row_keys, idx)
                .into_iter()
                .filter_map(|i| rows.get(i))
                .filter_map(|r| {
                    let PickerRow::Model { model: m, .. } = r;
                    m.provider_slug()
                        .eq_ignore_ascii_case(&slug)
                        .then(|| m.canonical_key())
                })
                .collect();
            if delta > 0 {
                sel.reverse();
            }
            if sel.is_empty() {
                vec![model.canonical_key()]
            } else {
                sel
            }
        } else {
            vec![model.canonical_key()]
        };

        let cursor_key = model.canonical_key();
        let order = self
            .config
            .model_effort
            .model_order
            .get_or_insert_with(Vec::new);
        for m in &self.models {
            let ck = m.canonical_key();
            if ck != m.id
                && let Some(pos) = order.iter().position(|t| t == &m.id)
            {
                order[pos] = ck;
            }
        }
        let mut moved = false;
        for t in &targets {
            if move_within_group_order(order, &prov_keys, t, delta) {
                moved = true;
            }
        }
        if moved {
            if let Some(new_idx) = self.visible_models().iter().position(|r| {
                matches!(r, PickerRow::Model { model: m, .. } if m.canonical_key() == cursor_key)
            }) {
                self.picker.selected_idx = new_idx;
            }
            return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
        }
        Vec::new()
    }

    fn handle_picker_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let rows = self.visible_models();
        let row_len = rows.len();
        let idx = self.picker.selected_idx.min(row_len.saturating_sub(1));

        if self.picker.search_mode {
            let on_provs =
                self.picker_config_mode && self.picker.config_tab == PickerConfigTab::Providers;
            let plen = if on_provs {
                self.visible_providers().len()
            } else {
                row_len
            };
            let cur = if on_provs {
                self.picker.provider_cursor_idx.min(plen.saturating_sub(1))
            } else {
                idx
            };
            return match key.code {
                KeyCode::Esc => {
                    self.picker.search_mode = false;
                    if !self.picker.query.is_empty() {
                        self.picker.query.clear();
                        self.picker.selected_idx = 0;
                        self.picker.provider_cursor_idx = 0;
                    }
                    Vec::new()
                }
                KeyCode::Enter => {
                    self.picker.search_mode = false;
                    Vec::new()
                }
                KeyCode::Up => {
                    if plen > 0 {
                        let next = (cur + plen - 1) % plen;
                        if on_provs {
                            self.picker.provider_cursor_idx = next;
                        } else {
                            self.picker.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Down => {
                    if plen > 0 {
                        let next = (cur + 1) % plen;
                        if on_provs {
                            self.picker.provider_cursor_idx = next;
                        } else {
                            self.picker.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char('k' | 'K') if ctrl => {
                    if plen > 0 {
                        let next = (cur + plen - 1) % plen;
                        if on_provs {
                            self.picker.provider_cursor_idx = next;
                        } else {
                            self.picker.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char('j' | 'J') if ctrl => {
                    if plen > 0 {
                        let next = (cur + 1) % plen;
                        if on_provs {
                            self.picker.provider_cursor_idx = next;
                        } else {
                            self.picker.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    let next = cur.saturating_sub(6);
                    if on_provs {
                        self.picker.provider_cursor_idx = next;
                    } else {
                        self.picker.selected_idx = next;
                    }
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if plen > 0 {
                        let next = (cur + 6).min(plen - 1);
                        if on_provs {
                            self.picker.provider_cursor_idx = next;
                        } else {
                            self.picker.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    if ctrl || alt {
                        let mut ed = TextEditor::with_text(self.picker.query.clone());
                        ed.delete_word_back();
                        self.picker.query = ed.text;
                    } else {
                        self.picker.query.pop();
                    }
                    self.picker.selected_idx = 0;
                    self.picker.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('h' | 'H') if ctrl => {
                    if self.kitty_enhanced {
                        let mut ed = TextEditor::with_text(self.picker.query.clone());
                        ed.delete_word_back();
                        self.picker.query = ed.text;
                    } else {
                        self.picker.query.pop();
                    }
                    self.picker.selected_idx = 0;
                    self.picker.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('w' | 'W') if ctrl => {
                    let mut ed = TextEditor::with_text(self.picker.query.clone());
                    ed.delete_word_back();
                    self.picker.query = ed.text;
                    self.picker.selected_idx = 0;
                    self.picker.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('u' | 'U') if ctrl => {
                    self.picker.query.clear();
                    self.picker.selected_idx = 0;
                    self.picker.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char(ch) if !ctrl && !alt => {
                    self.picker.query.push(ch);
                    self.picker.selected_idx = 0;
                    self.picker.provider_cursor_idx = 0;
                    Vec::new()
                }
                _ => Vec::new(),
            };
        }

        let reorder_delta: Option<isize> = if key.code == KeyCode::Char('J')
            || ((shift || alt) && key.code == KeyCode::Down)
        {
            Some(1)
        } else if key.code == KeyCode::Char('K')
            || ((shift || alt) && key.code == KeyCode::Up)
        {
            Some(-1)
        } else {
            None
        };

        let is_nav_down = (ctrl && matches!(key.code, KeyCode::Char('j' | 'J')))
            || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('j') | KeyCode::Down));
        let is_nav_up = (ctrl && matches!(key.code, KeyCode::Char('k' | 'K')))
            || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('k') | KeyCode::Up));

        if self.picker_config_mode {
            match key.code {
                KeyCode::Esc => {
                    if self.visual_select.is_active() {
                        self.visual_select.clear();
                        return Vec::new();
                    }
                    if !self.picker.query.is_empty() {
                        self.picker.query.clear();
                        self.picker.selected_idx = 0;
                        self.picker.provider_cursor_idx = 0;
                        return Vec::new();
                    }
                    self.picker_config_mode = false;
                    return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                }
                KeyCode::Char('q') if !ctrl => {
                    self.visual_select.clear();
                    self.picker_config_mode = false;
                    self.overlay = ActiveOverlay::None;
                    return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                }
                KeyCode::Char('/') => {
                    self.visual_select.clear();
                    self.picker.search_mode = true;
                    return Vec::new();
                }
                KeyCode::Enter | KeyCode::Char('c') if !ctrl => {
                    self.visual_select.clear();
                    self.picker_config_mode = false;
                    return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                }
                KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char('h')
                | KeyCode::Char('l')
                    if !ctrl =>
                {
                    self.visual_select.clear();
                    self.picker.config_tab = match self.picker.config_tab {
                        PickerConfigTab::Models => PickerConfigTab::Providers,
                        PickerConfigTab::Providers => PickerConfigTab::Models,
                    };
                    return Vec::new();
                }
                KeyCode::Char('H') => {
                    self.picker.show_hidden_providers = !self.picker.show_hidden_providers;
                    return Vec::new();
                }
                _ => {}
            }

            if self.picker.config_tab == PickerConfigTab::Providers {
                let provs = self.visible_providers();
                let plen = provs.len();
                let pidx = self
                    .picker
                    .provider_cursor_idx
                    .min(plen.saturating_sub(1));
                if let Some(delta) = reorder_delta {
                    if let Some((cursor_fam, _, _)) = provs.get(pidx).cloned() {
                        let all_fams: Vec<String> =
                            provs.iter().map(|(f, _, _)| f.clone()).collect();
                        let mut targets: Vec<String> = if self.visual_select.is_active() {
                            self.visual_select
                                .resolve_indices(&all_fams, pidx)
                                .into_iter()
                                .filter_map(|i| all_fams.get(i).cloned())
                                .collect()
                        } else {
                            vec![cursor_fam.clone()]
                        };
                        if delta > 0 {
                            targets.reverse();
                        }
                        let order = self
                            .config
                            .model_effort
                            .provider_order
                            .get_or_insert_with(Vec::new);
                        let mut moved = false;
                        for fam in &targets {
                            if move_item_in_order(order, &all_fams, fam, delta) {
                                moved = true;
                            }
                        }
                        if moved
                            && let Some(npos) = self
                                .visible_providers()
                                .iter()
                                .position(|(f, _, _)| f == &cursor_fam)
                        {
                            self.picker.provider_cursor_idx = npos;
                        }
                        return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                    }
                    return Vec::new();
                }
                if is_nav_down {
                    if plen > 0 {
                        self.picker.provider_cursor_idx = if self.visual_select.is_active() {
                            (pidx + 1).min(plen - 1)
                        } else {
                            (pidx + 1) % plen
                        };
                    }
                    return Vec::new();
                }
                if is_nav_up {
                    if plen > 0 {
                        self.picker.provider_cursor_idx = if self.visual_select.is_active() {
                            pidx.saturating_sub(1)
                        } else {
                            (pidx + plen - 1) % plen
                        };
                    }
                    return Vec::new();
                }
                return match key.code {
                    KeyCode::PageDown => {
                        if plen > 0 {
                            self.picker.provider_cursor_idx = (pidx + 6).min(plen - 1);
                        }
                        Vec::new()
                    }
                    KeyCode::PageUp => {
                        self.picker.provider_cursor_idx = pidx.saturating_sub(6);
                        Vec::new()
                    }
                    KeyCode::Char('g') => {
                        self.picker.provider_cursor_idx = 0;
                        Vec::new()
                    }
                    KeyCode::Char('G') => {
                        self.picker.provider_cursor_idx = plen.saturating_sub(1);
                        Vec::new()
                    }
                    KeyCode::Char('v') => {
                        if let Some((fam, _, _)) = provs.get(pidx) {
                            self.visual_select.toggle(fam.clone());
                        }
                        Vec::new()
                    }
                    KeyCode::Char('a' | 'A') if ctrl => {
                        if let Some((first_fam, _, _)) = provs.first() {
                            self.visual_select.select_all(first_fam.clone());
                            self.picker.provider_cursor_idx = plen.saturating_sub(1);
                        }
                        Vec::new()
                    }
                    KeyCode::Char(' ') | KeyCode::Char('p') => {
                        if self.visual_select.is_active() {
                            let keys: Vec<String> =
                                provs.iter().map(|(f, _, _)| f.clone()).collect();
                            for i in self.visual_select.resolve_indices(&keys, pidx) {
                                if let Some(fam) = keys.get(i) {
                                    self.toggle_provider_visibility_in_config(fam);
                                }
                            }
                            self.visual_select.clear();
                            return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                        }
                        if let Some((fam, _, _)) = provs.get(pidx) {
                            let fam = fam.clone();
                            self.toggle_provider_visibility_in_config(&fam);
                            return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                        }
                        Vec::new()
                    }
                    KeyCode::Char('R') => {
                        self.config.model_effort.provider_order = None;
                        vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                    }
                    _ => Vec::new(),
                };
            }

            if let Some(delta) = reorder_delta {
                return self.reorder_models_in_picker(&rows, idx, delta);
            }
            if is_nav_down {
                if row_len > 0 {
                    self.picker.selected_idx = if self.visual_select.is_active() {
                        (idx + 1).min(row_len - 1)
                    } else {
                        (idx + 1) % row_len
                    };
                }
                return Vec::new();
            }
            if is_nav_up {
                if row_len > 0 {
                    self.picker.selected_idx = if self.visual_select.is_active() {
                        idx.saturating_sub(1)
                    } else {
                        (idx + row_len - 1) % row_len
                    };
                }
                return Vec::new();
            }

            return match key.code {
                KeyCode::PageDown => {
                    if row_len > 0 {
                        self.picker.selected_idx = (idx + 6).min(row_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.picker.selected_idx = idx.saturating_sub(6);
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    self.picker.selected_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    self.picker.selected_idx = row_len.saturating_sub(1);
                    Vec::new()
                }
                KeyCode::Char('v') => {
                    if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                        self.visual_select.toggle(model.canonical_key());
                    }
                    Vec::new()
                }
                KeyCode::Char('a') | KeyCode::Char('A') if ctrl => {
                    let model_rows: Vec<(usize, String)> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, r)| {
                            let PickerRow::Model { model, .. } = r;
                            (i, model.canonical_key())
                        })
                        .collect();
                    if let (Some((_, first_id)), Some((last_idx, _))) =
                        (model_rows.first(), model_rows.last())
                    {
                        self.visual_select.select_all(first_id.clone());
                        self.picker.selected_idx = *last_idx;
                    }
                    Vec::new()
                }
                KeyCode::Char(' ') => {
                    if self.visual_select.is_active() {
                        let keys: Vec<String> = rows
                            .iter()
                            .map(|r| {
                                let PickerRow::Model { model, .. } = r;
                                model.canonical_key()
                            })
                            .collect();
                        for i in self.visual_select.resolve_indices(&keys, idx) {
                            if let Some(PickerRow::Model { model, .. }) = rows.get(i) {
                                let model = model.clone();
                                self.toggle_model_visibility_in_config(&model);
                            }
                        }
                        self.visual_select.clear();
                        return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                    }
                    if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                        let model = model.clone();
                        self.toggle_model_visibility_in_config(&model);
                        return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                    }
                    Vec::new()
                }
                KeyCode::Char('p') => {
                    if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                        let slug = model.provider_slug().to_string();
                        self.toggle_provider_visibility_in_config(&slug);
                        return vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))];
                    }
                    Vec::new()
                }
                KeyCode::Char('R') => {
                    let Some(PickerRow::Model { model, .. }) = rows.get(idx) else {
                        return Vec::new();
                    };
                    let slug = model.provider_slug().to_string();
                    if let Some(ref mut order) = self.config.model_effort.model_order {
                        order.retain(|tok| {
                            !self.models.iter().any(|m| {
                                m.provider_slug() == slug && Self::model_matches_token(m, tok)
                            })
                        });
                        if order.is_empty() {
                            self.config.model_effort.model_order = None;
                        }
                    }
                    vec![HubCommand::UpdateConfig(Box::new(self.config.clone()))]
                }
                _ => Vec::new(),
            };
        }

        if let Some(delta) = reorder_delta {
            return self.reorder_models_in_picker(&rows, idx, delta);
        }
        if is_nav_down {
            if row_len > 0 {
                self.picker.selected_idx = if self.visual_select.is_active() {
                    (idx + 1).min(row_len - 1)
                } else {
                    (idx + 1) % row_len
                };
            }
            return Vec::new();
        }
        if is_nav_up {
            if row_len > 0 {
                self.picker.selected_idx = if self.visual_select.is_active() {
                    idx.saturating_sub(1)
                } else {
                    (idx + row_len - 1) % row_len
                };
            }
            return Vec::new();
        }

        if ctrl {
            match key.code {
                KeyCode::Char('m') | KeyCode::Char('M') => return self.cycle_active_mode(),
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.picker.leaving_soon_expanded = !self.picker.leaving_soon_expanded;
                    return Vec::new();
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    self.picker.selected_idx = idx.saturating_sub(10);
                    return Vec::new();
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    if row_len > 0 {
                        self.picker.selected_idx = (idx + 10).min(row_len - 1);
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => {
                if self.visual_select.is_active() {
                    self.visual_select.clear();
                } else if !self.picker.query.is_empty() {
                    self.picker.query.clear();
                    self.picker.selected_idx = 0;
                } else {
                    self.overlay = ActiveOverlay::None;
                }
                Vec::new()
            }
            KeyCode::Char('q') => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Char('/') => {
                self.picker.search_mode = true;
                Vec::new()
            }
            KeyCode::Char('c') => {
                self.picker_config_mode = true;
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.picker.selected_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.picker.selected_idx = row_len.saturating_sub(1);
                Vec::new()
            }
            KeyCode::PageDown => {
                if row_len > 0 {
                    self.picker.selected_idx = (idx + 6).min(row_len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                self.picker.selected_idx = idx.saturating_sub(6);
                Vec::new()
            }
            KeyCode::Char('L') => self.toggle_active_lock(),
            KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Char('[')
            | KeyCode::Char(']')
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab => {
                let delta = if matches!(
                    key.code,
                    KeyCode::Char('h') | KeyCode::Char('[') | KeyCode::Left | KeyCode::BackTab
                ) {
                    -1
                } else {
                    1
                };
                if let Some(PickerRow::Model { model, .. }) = rows.get(idx) {
                    if !model.has_reasoning() {
                        return Vec::new();
                    }
                    let ck = model.canonical_key();
                    let cur = self
                        .picker
                        .model_efforts
                        .get(&ck)
                        .or_else(|| self.picker.model_efforts.get(&model.id))
                        .copied()
                        .or(model.default_effort)
                        .or(Some(self.picker.preview_effort));
                    if let Some(next) = step_effort_opt(cur, &model.supported_efforts, delta) {
                        self.picker.model_efforts.insert(ck, next);
                        self.picker.preview_effort = next;
                    }
                } else if let Some(next) =
                    step_effort_opt(Some(self.picker.preview_effort), &EffortLevel::ALL, delta)
                {
                    self.picker.preview_effort = next;
                }
                Vec::new()
            }
            KeyCode::Char('f') => {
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
                            toggle_pin_model_id: Some(model.canonical_key()),
                            force_interrupt_expected_seq: None,
                        },
                    }];
                }
                Vec::new()
            }
            KeyCode::Enter => {
                let Some(row) = rows.get(idx) else {
                    return Vec::new();
                };
                match row {
                    PickerRow::Model { model, .. } => {
                        let Some(sid) = self.active_session_id.clone() else {
                            return Vec::new();
                        };
                        let eff = self.preview_effort_opt(model);
                        let force_seq = shift.then_some(self.last_seq);
                        self.overlay = ActiveOverlay::None;
                        vec![HubCommand::UpdateModel {
                            session_id: sid,
                            req: UpdateModelRequest {
                                model_id: Some(model.canonical_key()),
                                desired_effort: eff,
                                mode: None,
                                toggle_lock: false,
                                toggle_pin_model_id: None,
                                force_interrupt_expected_seq: force_seq,
                            },
                        }]
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn handle_inbox_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.toast_inbox.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = ActiveOverlay::None;
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if len > 0 {
                    self.inbox_selected_idx =
                        self.inbox_selected_idx.min(len - 1).saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.inbox_selected_idx = (self.inbox_selected_idx + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.inbox_selected_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.inbox_selected_idx = len.saturating_sub(1);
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
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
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
        if ctrl {
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    if let (Some((first_id, _, _)), Some(_)) = (live.first(), live.last()) {
                        self.visual_select.select_all(first_id.clone());
                        self.left_cursor_idx = len - 1;
                    }
                    return Vec::new();
                }
                KeyCode::Char('j' | 'J') => {
                    if len > 0 {
                        self.left_cursor_idx = (clamped + 1).min(len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('k' | 'K') => {
                    self.left_cursor_idx = clamped.saturating_sub(1);
                    return Vec::new();
                }
                _ => {}
            }
        }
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
            KeyCode::PageDown => {
                if len > 0 {
                    self.left_cursor_idx = (clamped + 6).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                self.left_cursor_idx = clamped.saturating_sub(6);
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
            KeyCode::Char(ch @ '1'..='9') => {
                let target_idx = (ch as usize) - ('1' as usize);
                self.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                if let Some((id, _, _)) = live.get(target_idx) {
                    self.left_cursor_idx = target_idx;
                    self.switch_session_draft(Some(id));
                    self.scroll_offset_from_bottom = 0;
                    return vec![
                        HubCommand::ActivateSession(id.clone()),
                        HubCommand::LoadSessionDetail(id.clone()),
                    ];
                }
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('l') => {
                self.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                if let Some((id, _, _)) = live.get(clamped) {
                    self.switch_session_draft(Some(id));
                    self.scroll_offset_from_bottom = 0;
                    return vec![
                        HubCommand::ActivateSession(id.clone()),
                        HubCommand::LoadSessionDetail(id.clone()),
                    ];
                }
                Vec::new()
            }
            KeyCode::Char('x' | 'X' | 'a') => {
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
            KeyCode::Char('d' | 'D') => {
                if self.visual_select.is_active() {
                    let keys: Vec<String> = live.iter().map(|(id, _, _)| id.clone()).collect();
                    let targets: Vec<(String, String)> = self
                        .visual_select
                        .resolve_indices(&keys, clamped)
                        .into_iter()
                        .filter_map(|i| live.get(i).map(|(id, t, _)| (id.clone(), t.clone())))
                        .collect();
                    self.visual_select.clear();
                    self.open_confirm_delete_many(targets);
                    return Vec::new();
                }
                if let Some((id, title, _)) = live.get(clamped) {
                    self.open_confirm_delete(id.clone(), title.clone());
                }
                Vec::new()
            }
            KeyCode::Char('r' | 'R') => {
                if let Some((id, title, _)) = live.get(clamped) {
                    self.open_rename_modal(id.clone(), title.clone());
                }
                Vec::new()
            }
            KeyCode::Char('n' | 'N') => {
                let cwd = live
                    .get(clamped)
                    .map(|(_, _, cwd)| cwd.clone())
                    .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                    .unwrap_or_else(|| self.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            KeyCode::Char('s' | 'S') => {
                self.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                self.open_switcher("", now_ms);
                Vec::new()
            }
            KeyCode::Char('o' | 'O') => {
                self.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                self.open_folder_picker(true, false, now_ms);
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
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.visual_select.is_active() {
                    self.visual_select.clear();
                } else {
                    self.set_focus(FocusPane::CenterComposer);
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
                let visible = self.visible_used_indices();
                if let Some(&next) = visible.iter().find(|&&i| i > self.used_cursor_idx) {
                    self.used_cursor_idx = next;
                } else if !visible.is_empty() && !visible.contains(&self.used_cursor_idx) {
                    self.used_cursor_idx = visible[0];
                } else {
                    self.margin_scroll = self.margin_scroll.saturating_add(1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.margin_scroll > 0 {
                    self.margin_scroll = self.margin_scroll.saturating_sub(1);
                } else {
                    let visible = self.visible_used_indices();
                    if let Some(&prev) = visible.iter().rev().find(|&&i| i < self.used_cursor_idx) {
                        self.used_cursor_idx = prev;
                    }
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                self.margin_scroll = self.margin_scroll.saturating_sub(8);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.margin_scroll = self.margin_scroll.saturating_add(8);
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.margin_scroll = 0;
                if let Some(&first) = self.visible_used_indices().first() {
                    self.used_cursor_idx = first;
                } else {
                    self.used_cursor_idx = 0;
                }
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.margin_scroll = usize::MAX / 2;
                if let Some(&last) = self.visible_used_indices().last() {
                    self.used_cursor_idx = last;
                } else {
                    self.used_cursor_idx = CANONICAL_USED_CATEGORIES.len() - 1;
                }
                Vec::new()
            }
            KeyCode::Char('t') => {
                self.topics_cursor_idx = 0;
                self.overlay = ActiveOverlay::TopicsModal;
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='7') => {
                let target = (ch as u8 - b'1') as usize;
                if self.canonical_used_row_summary(target).1 > 0 {
                    self.used_cursor_idx = target;
                    self.used_item_cursor_idx = 0;
                    self.overlay = ActiveOverlay::UsedModal;
                }
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                let visible = self.visible_used_indices();
                if !visible.is_empty() {
                    if !visible.contains(&self.used_cursor_idx) {
                        self.used_cursor_idx = visible[0];
                    }
                    self.used_item_cursor_idx = 0;
                    self.overlay = ActiveOverlay::UsedModal;
                }
                Vec::new()
            }
            KeyCode::Char('r' | 'R') => {
                let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
                if let Some(id) = self.active_session_id.clone() {
                    cmds.push(HubCommand::LoadSessionDetail(id));
                }
                cmds
            }
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Char('q') => {
                self.set_focus(FocusPane::CenterComposer);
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
        let tab_working = self
            .active_detail
            .as_ref()
            .and_then(|d| d.btw_tabs.iter().find(|t| t.id == active_tab))
            .is_some_and(|t| t.working);

        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            if let Some(tabs) = self.active_detail.as_ref().map(|d| &d.btw_tabs)
                && !tabs.is_empty()
            {
                let cur = tabs.iter().position(|t| t.id == active_tab).unwrap_or(0);
                let delta = if key.code == KeyCode::Tab {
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

        if ctrl {
            match key.code {
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.btw_editor.push_undo();
                    self.btw_editor.clear();
                    self.btw_editor.enter_insert_mode();
                    return Vec::new();
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some(reply) = self
                        .active_detail
                        .as_ref()
                        .and_then(|d| d.btw_tabs.iter().find(|t| t.id == active_tab))
                        .and_then(|t| {
                            t.messages
                                .iter()
                                .rev()
                                .find(|m| {
                                    matches!(m.role, agy_core::types::MessageRole::Assistant)
                                        && !m.text.trim().is_empty()
                                })
                        })
                        .map(|m| m.text.trim().to_string())
                    {
                        return vec![HubCommand::CopyOsc52(reply)];
                    }
                    return Vec::new();
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    if self.btw_editor.vim_mode() == VimMode::Insert
                        && !self.btw_editor.text.is_empty()
                    {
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
                KeyCode::Char('p') | KeyCode::Char('P') | KeyCode::Char('s') | KeyCode::Char('S') => {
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

        match self.btw_editor.vim_mode() {
            VimMode::Insert => match key.code {
                KeyCode::Esc => {
                    if self.btw_editor.is_empty() {
                        if tab_working {
                            return vec![HubCommand::BtwAction {
                                session_id: sid,
                                req: BtwActionRequest::AbortTab { tab_id: active_tab },
                            }];
                        }
                        if self.fullscreen_btw {
                            self.fullscreen_btw = false;
                            return Vec::new();
                        }
                    }
                    self.btw_editor.enter_normal_mode();
                    Vec::new()
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.read_clipboard_cmd(true, false)
                }
                KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                    self.btw_editor.insert_newline();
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
                    self.btw_editor.enter_insert_mode();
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
                    if !apply_readline_key(&mut self.btw_editor, key, self.kitty_enhanced)
                        && let KeyCode::Char(ch) = key.code
                        && !ctrl
                    {
                        self.btw_editor.insert_char(ch);
                    }
                    Vec::new()
                }
            },
            VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
                if ctrl {
                    return match key.code {
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            self.btw_editor.redo();
                            Vec::new()
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            self.btw_scroll = self.btw_scroll.saturating_add(8);
                            Vec::new()
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') => {
                            self.btw_scroll = self.btw_scroll.saturating_sub(8);
                            Vec::new()
                        }
                        _ => Vec::new(),
                    };
                }
                match key.code {
                    KeyCode::Esc => {
                        if matches!(
                            self.btw_editor.vim_mode(),
                            VimMode::VisualChar | VimMode::VisualLine
                        ) {
                            self.btw_editor.enter_normal_mode();
                        } else if tab_working {
                            return vec![HubCommand::BtwAction {
                                session_id: sid,
                                req: BtwActionRequest::AbortTab { tab_id: active_tab },
                            }];
                        } else if self.fullscreen_btw {
                            self.fullscreen_btw = false;
                        } else {
                            self.set_focus(FocusPane::CenterComposer);
                        }
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        let Some(text) = self.btw_editor.take_submitted() else {
                            return Vec::new();
                        };
                        self.btw_editor.enter_insert_mode();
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
                    KeyCode::Left => {
                        let _ = self.btw_editor.handle_vim_key('h');
                        Vec::new()
                    }
                    KeyCode::Right => {
                        let _ = self.btw_editor.handle_vim_key('l');
                        Vec::new()
                    }
                    KeyCode::Up => {
                        let _ = self.btw_editor.handle_vim_key('k');
                        Vec::new()
                    }
                    KeyCode::Down => {
                        let _ = self.btw_editor.handle_vim_key('j');
                        Vec::new()
                    }
                    KeyCode::Char('q')
                        if self.btw_editor.vim_mode() == VimMode::Normal
                            && self.btw_editor.pending_op.is_none()
                            && self.btw_editor.is_empty() =>
                    {
                        if self.fullscreen_btw {
                            self.fullscreen_btw = false;
                        } else {
                            self.set_focus(FocusPane::CenterComposer);
                        }
                        Vec::new()
                    }
                    KeyCode::Char(ch) => self
                        .btw_editor
                        .handle_vim_key(ch)
                        .yanked_osc52
                        .map(|y| vec![HubCommand::CopyOsc52(y)])
                        .unwrap_or_default(),
                    _ => Vec::new(),
                }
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
                AgyCmdAction::Mode(m) => {
                    let Some(sid) = self.active_session_id.clone() else {
                        self.status_banner = Some(
                            "Error: No active session. Press Alt+N or type /new.".to_string(),
                        );
                        return Vec::new();
                    };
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
                }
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
            SlashCommand::OpenFolder {
                path,
                worktree_slug,
            } => {
                let Some(raw) = path else {
                    self.open_folder_picker(true, false, now_ms);
                    return Vec::new();
                };
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.default_cwd.clone());
                let expanded =
                    expand_folder_query_path(raw.trim(), &base_cwd, self.home_dir.as_deref());
                if expanded.is_dir() {
                    let target_str = expanded.display().to_string();
                    self.stage_pending_folder_draft(normalize_clean_path(&expanded));
                    self.create_new_session_in_cwd(target_str, worktree_slug)
                } else {
                    self.open_folder_picker(true, false, now_ms);
                    if let Some(ref mut fp) = self.folder_picker {
                        fp.query = raw.clone();
                    }
                    self.refilter_folder_picker();
                    self.switcher_notice = Some(format!("Folder not found: {raw}"));
                    Vec::new()
                }
            }
            SlashCommand::NewSession {
                path,
                worktree_slug,
            } => {
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.default_cwd.clone());
                let cwd = match path {
                    Some(raw) => Self::resolve_folder_path(&base_cwd, &raw),
                    None => base_cwd,
                };
                self.create_new_session_in_cwd(cwd, worktree_slug)
            }
            SlashCommand::ClearSession => {
                self.scroll_offset_from_bottom = 0;
                self.margin_scroll = 0;
                self.btw_scroll = 0;
                let cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            SlashCommand::Quit => {
                self.should_quit = true;
                vec![HubCommand::Quit]
            }
            SlashCommand::Rename { title } => {
                let Some(sid) = self.active_session_id.clone() else {
                    self.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                match title {
                    Some(t) if !t.trim().is_empty() => {
                        vec![HubCommand::RenameSession {
                            session_id: sid,
                            title: t.trim().to_string(),
                        }]
                    }
                    _ => {
                        let cur_title = self
                            .active_summary()
                            .map(|s| s.title.clone())
                            .unwrap_or_default();
                        self.open_rename_modal(sid, cur_title);
                        Vec::new()
                    }
                }
            }
            SlashCommand::ArchiveActive => {
                let Some(sid) = self.active_session_id.clone() else {
                    self.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                vec![HubCommand::ArchiveSession(sid)]
            }
            SlashCommand::DeleteActive => {
                let Some(sid) = self.active_session_id.clone() else {
                    self.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                let title = self
                    .active_summary()
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| sid.clone());
                self.open_confirm_delete(sid, title);
                Vec::new()
            }
            SlashCommand::ForkActive => {
                let Some(active) = self.active_summary().cloned() else {
                    self.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd: active.cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id: Some(active.id),
                    model_id: Some(active.model_id),
                })]
            }
            SlashCommand::Reload => {
                self.status_banner = Some("Reloading configuration...".to_string());
                vec![HubCommand::ReloadConfig]
            }
            SlashCommand::Effort(Some(effort)) => {
                let Some(active) = self.active_summary().cloned() else {
                    return Vec::new();
                };
                if !self.session_supports_reasoning(&active) {
                    self.status_banner = Some(format!(
                        "{} does not support reasoning effort.",
                        active.model_name
                    ));
                    return Vec::new();
                }
                vec![HubCommand::UpdateModel {
                    session_id: active.id,
                    req: UpdateModelRequest {
                        model_id: None,
                        desired_effort: Some(effort),
                        mode: None,
                        toggle_lock: false,
                        toggle_pin_model_id: None,
                        force_interrupt_expected_seq: None,
                    },
                }]
            }
            SlashCommand::Effort(None) => self.cycle_active_effort(),
            SlashCommand::Margin(action) => {
                match action {
                    MarginCmdAction::Toggle => {
                        self.show_right_dock = !self.show_right_dock;
                        if !self.show_right_dock
                            && (self.focus == FocusPane::RightDock || self.fullscreen_btw)
                        {
                            self.set_focus(FocusPane::CenterComposer);
                            self.fullscreen_btw = false;
                        }
                    }
                    MarginCmdAction::Focus => {
                        self.show_right_dock = true;
                        self.right_dock_mode = RightDockMode::Margin;
                        self.set_focus(FocusPane::RightDock);
                    }
                    MarginCmdAction::Show => {
                        self.show_right_dock = true;
                        self.right_dock_mode = RightDockMode::Margin;
                    }
                    MarginCmdAction::Hide => {
                        self.show_right_dock = false;
                        if self.focus == FocusPane::RightDock || self.fullscreen_btw {
                            self.set_focus(FocusPane::CenterComposer);
                            self.fullscreen_btw = false;
                        }
                    }
                    MarginCmdAction::Refresh => {
                        let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
                        if let Some(sid) = self.active_session_id.clone() {
                            cmds.push(HubCommand::LoadSessionDetail(sid));
                        }
                        return cmds;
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
                    if self
                        .active_summary()
                        .is_some_and(|s| s.model_locked_by.is_none())
                    {
                        self.toggle_active_lock()
                    } else {
                        self.status_banner = Some("Model is already locked.".to_string());
                        Vec::new()
                    }
                }
                ModeCmdAction::Unlock => {
                    if self
                        .active_summary()
                        .is_some_and(|s| s.model_locked_by.is_some())
                    {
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
                self.details_overrides.clear();
                self.details_expanded = match action {
                    DetailsCmdAction::Toggle => !self.details_expanded,
                    DetailsCmdAction::ExpandAll => true,
                    DetailsCmdAction::CollapseAll => false,
                };
                self.details_force_collapsed = !self.details_expanded;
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
                AttachCmd::Clipboard => self.read_clipboard_cmd(false, true),
                AttachCmd::QueuePath(path) => {
                    let cwd = self.active_attachment_cwd();
                    match load_attachment_from_path_str(&path, cwd.as_deref()) {
                        Ok(att) => self.queue_media_attachments(vec![att]),
                        Err(e) => self.status_banner = Some(format!("Error: {e}")),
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
                    vec![HubCommand::AgyCommand(AgyCommandRequest::GwReload)]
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
                GwCmdAction::OpenActive => {
                    if let Some(cid) = self.active_summary().and_then(|s| {
                        (s.provider == agy_core::types::ProviderKind::GeminiWebTasks)
                            .then(|| s.acp_session_id.clone())
                            .flatten()
                    }) {
                        vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                            cid,
                            cwd: self.default_cwd.clone(),
                        })]
                    } else {
                        self.open_switcher("@", now_ms);
                        Vec::new()
                    }
                }
                GwCmdAction::Save => {
                    self.status_banner = Some("Gemini Web save requested.".to_string());
                    vec![HubCommand::AgyCommand(AgyCommandRequest::GwSave)]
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
                self.status_banner = Some("Memory status requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::MemoryStatus)]
            }
            SlashCommand::Memory(MemoryCmdAction::Sync) => {
                self.status_banner = Some("Memory sync requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::MemorySync)]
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
        if text.is_empty() && self.queued_attachments.is_empty() {
            return Vec::new();
        }
        if !text.is_empty()
            && let Some(parsed) = parse_slash_command(&text, &self.available_commands)
        {
            let _ = self.editor.take_submitted();
            self.editor.enter_insert_mode();
            self.composer.clear();
            if let Some(sid) = self.active_session_id.as_ref() {
                self.session_drafts.remove(sid);
            }
            self.scroll_offset_from_bottom = 0;
            return match parsed {
                Ok(cmd) => self.dispatch_slash_command(cmd, now_ms),
                Err(err) => {
                    let msg = if err.starts_with("Error:") {
                        err
                    } else {
                        format!("Error: {err}")
                    };
                    self.status_banner = Some(msg);
                    Vec::new()
                }
            };
        }
        let Some(sid) = self.active_session_id.clone() else {
            self.status_banner =
                Some("Error: No active session. Press Alt+N or type /new.".to_string());
            return Vec::new();
        };
        if !text.starts_with('/')
            && !text.starts_with('!')
            && self
                .active_summary()
                .is_some_and(|s| self.is_untouched_home_session(s))
        {
            self.home_guard_selected_idx = 0;
            self.overlay = ActiveOverlay::HomeDirGuard;
            return Vec::new();
        }
        let _ = self.editor.take_submitted();
        self.editor.enter_insert_mode();
        self.composer.clear();
        self.session_drafts.remove(&sid);
        self.scroll_offset_from_bottom = 0;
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

        self.sync_editor_from_composer();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::BackTab => return self.cycle_active_mode(),
            KeyCode::End if ctrl => {
                self.scroll_offset_from_bottom = 0;
                return Vec::new();
            }
            KeyCode::PageUp => {
                self.scroll_offset_from_bottom = self.scroll_offset_from_bottom.saturating_add(5);
                return Vec::new();
            }
            KeyCode::PageDown => {
                self.scroll_offset_from_bottom = self.scroll_offset_from_bottom.saturating_sub(5);
                return Vec::new();
            }
            _ => {}
        }

        match self.editor.vim_mode() {
            VimMode::Insert => match key.code {
                KeyCode::Esc => {
                    if self.visual_select.is_active() {
                        self.visual_select.clear();
                        return Vec::new();
                    }
                    let cancel_id = if self.editor.is_empty() {
                        self.active_summary().and_then(|active| {
                            matches!(
                                active.phase,
                                SessionPhase::Working | SessionPhase::WaitingInput
                            )
                            .then(|| active.id.clone())
                        })
                    } else {
                        None
                    };
                    self.editor.enter_normal_mode();
                    cancel_id
                        .map(|id| vec![HubCommand::CancelTurn(id)])
                        .unwrap_or_default()
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.read_clipboard_cmd(false, false)
                }
                KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                    self.editor.insert_newline();
                    self.sync_composer_from_editor();
                    Vec::new()
                }
                KeyCode::Enter if shift => {
                    self.editor.insert_newline();
                    self.sync_composer_from_editor();
                    Vec::new()
                }
                KeyCode::Tab => {
                    let trimmed = self.composer.trim_start();
                    if trimmed.starts_with('/')
                        && !trimmed.contains(char::is_whitespace)
                        && !trimmed[1..].contains('/')
                    {
                        let matches = autocomplete_composer_slash_commands(
                            trimmed,
                            &self.available_commands,
                        );
                        if let Some((usage, _)) = matches.first() {
                            let cmd_name = usage.split_whitespace().next().unwrap_or(usage.as_str());
                            self.composer = format!("{cmd_name} ");
                            self.editor.set_text(self.composer.clone());
                            self.editor.enter_insert_mode();
                        }
                    }
                    Vec::new()
                }
                KeyCode::Enter => self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms),
                _ => {
                    if apply_readline_key(&mut self.editor, key, self.kitty_enhanced) {
                        self.sync_composer_from_editor();
                    } else if let KeyCode::Char(ch) = key.code
                        && !ctrl
                    {
                        self.editor.insert_char(ch);
                        self.sync_composer_from_editor();
                    }
                    Vec::new()
                }
            },
            VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
                if ctrl {
                    return match key.code {
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            self.editor.redo();
                            self.sync_composer_from_editor();
                            Vec::new()
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_add(10);
                            Vec::new()
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') => {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_sub(10);
                            Vec::new()
                        }
                        KeyCode::Char('b') | KeyCode::Char('B') => {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_add(20);
                            Vec::new()
                        }
                        KeyCode::Char('f') | KeyCode::Char('F') => {
                            self.scroll_offset_from_bottom =
                                self.scroll_offset_from_bottom.saturating_sub(20);
                            Vec::new()
                        }
                        _ => Vec::new(),
                    };
                }
                match key.code {
                    KeyCode::Esc => {
                        if matches!(
                            self.editor.vim_mode(),
                            VimMode::VisualChar | VimMode::VisualLine
                        ) {
                            self.editor.enter_normal_mode();
                        } else {
                            self.editor.reset_transient_vim_state();
                            if self.editor.is_empty()
                                && let Some(active) = self.active_summary()
                                && matches!(
                                    active.phase,
                                    SessionPhase::Working | SessionPhase::WaitingInput
                                )
                            {
                                return vec![HubCommand::CancelTurn(active.id.clone())];
                            }
                        }
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms)
                    }
                    KeyCode::Left => {
                        let _ = self.editor.handle_vim_key('h');
                        Vec::new()
                    }
                    KeyCode::Right => {
                        let _ = self.editor.handle_vim_key('l');
                        Vec::new()
                    }
                    KeyCode::Up => {
                        let _ = self.editor.handle_vim_key('k');
                        Vec::new()
                    }
                    KeyCode::Down => {
                        let _ = self.editor.handle_vim_key('j');
                        Vec::new()
                    }
                    KeyCode::Char(ch) => {
                        let out = self.editor.handle_vim_key(ch);
                        self.sync_composer_from_editor();
                        if out.center_transcript_bottom {
                            self.scroll_offset_from_bottom = 0;
                        }
                        if out.toggle_details {
                            let last_det = self.last_detail_key.borrow().clone();
                            if let Some((key, def_open)) = last_det {
                                self.toggle_detail(&key, def_open);
                            } else {
                                self.details_expanded = !self.details_expanded;
                            }
                        }
                        out.yanked_osc52
                            .map(|y| vec![HubCommand::CopyOsc52(y)])
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                }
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
        self.switch_session_draft(Some(&target));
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
        let mut candidates: Vec<ModelEntry> = self
            .visible_models_with("", false)
            .into_iter()
            .filter_map(|row| match row {
                PickerRow::Model { model, .. }
                    if !model.leaving_soon || model.id == active.model_id =>
                {
                    Some(model)
                }
                _ => None,
            })
            .collect();
        if !candidates.iter().any(|m| m.id == active.model_id)
            && let Some(cur_model) = self.models.iter().find(|m| m.id == active.model_id)
        {
            candidates.insert(0, cur_model.clone());
        }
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

    fn cycle_active_effort(&mut self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary().cloned() else {
            return Vec::new();
        };
        if !self.session_supports_reasoning(&active) {
            self.status_banner = Some(format!(
                "{} does not support reasoning effort.",
                active.model_name
            ));
            return Vec::new();
        }
        let active_model = self
            .models
            .iter()
            .find(|m| m.id == active.model_id && m.provider_slug() == active.effective_provider_slug())
            .or_else(|| self.models.iter().find(|m| m.id == active.model_id));
        let supported: &[EffortLevel] = active_model
            .map(|m| m.supported_efforts.as_slice())
            .filter(|s| !s.is_empty())
            .unwrap_or(&EffortLevel::ALL);
        let idx = supported
            .iter()
            .position(|e| *e == active.desired_effort)
            .unwrap_or(0);
        let next = supported[(idx + 1) % supported.len()];
        vec![HubCommand::UpdateModel {
            session_id: active.id,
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

    pub fn preview_effort_opt(&self, model: &ModelEntry) -> Option<EffortLevel> {
        if !model.has_reasoning() {
            return None;
        }
        let ck = model.canonical_key();
        let desired = self
            .picker
            .model_efforts
            .get(&ck)
            .or_else(|| self.picker.model_efforts.get(&model.id))
            .copied()
            .or(model.default_effort)
            .or(Some(self.picker.preview_effort));
        snap_effort(desired, &model.supported_efforts)
    }

    pub fn preview_clamped_effort(&self, model: &ModelEntry) -> EffortLevel {
        let ck = model.canonical_key();
        let desired = self
            .picker
            .model_efforts
            .get(&ck)
            .or_else(|| self.picker.model_efforts.get(&model.id))
            .copied()
            .or(model.default_effort)
            .unwrap_or(self.picker.preview_effort);
        clamp_effort(desired, &model.supported_efforts)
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
        let PickerRow::Model {
            model,
            section,
            pinned,
        } = &rows[0];
        assert_eq!(model.id, "m-b");
        assert_eq!(section, "antigravity");
        assert!(!pinned);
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
        assert_eq!(
            app.confirm_delete_target,
            Some(("s1".to_string(), "Main".to_string()))
        );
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

    #[test]
    fn ctrl_h_respects_kitty_enhanced_flag() {
        let mut ed = TextEditor::with_text("hello world");
        assert!(apply_readline_key(
            &mut ed,
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL),
            false
        ));
        assert_eq!(ed.text, "hello worl");
        assert!(apply_readline_key(
            &mut ed,
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL),
            true
        ));
        assert_eq!(ed.text, "hello ");
    }

    #[test]
    fn leader_pin_closes_overlay_and_sidebar_hide_resets_focus() {
        let mut app = App::new("/tmp".into());
        app.overlay = ActiveOverlay::Leader;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE), 1);
        assert!(app.leader_pinned);
        assert_eq!(app.overlay, ActiveOverlay::None);
        app.focus = FocusPane::LeftSessions;
        app.show_left_sidebar = true;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT), 2);
        assert_eq!(app.focus, FocusPane::CenterComposer);
    }

    #[test]
    fn model_picker_search_mode_and_bulk_delete_active_last() {
        let mut app = App::new("/tmp".into());
        app.open_model_picker();
        assert!(!app.picker.search_mode);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1);
        assert!(app.picker.search_mode);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2);
        assert!(!app.picker.search_mode);
        assert_eq!(app.overlay, ActiveOverlay::ModelPicker);

        app.active_session_id = Some("s1".into());
        app.sessions.push(sample_session("s1", 1, "A"));
        app.sessions.push(sample_session("s2", 2, "B"));
        app.confirm_delete_targets = vec![
            ("s1".into(), "A".into()),
            ("s2".into(), "B".into()),
            ("gone".into(), "G".into()),
        ];
        app.overlay = ActiveOverlay::ConfirmDeleteSession;
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 3);
        assert_eq!(cmds.len(), 2);
        assert!(matches!(&cmds[0], HubCommand::DeleteSession(id) if id == "s2"));
        assert!(matches!(&cmds[1], HubCommand::DeleteSession(id) if id == "s1"));
    }

    #[test]
    fn session_removed_evicts_draft_and_prunes_delete_targets() {
        let mut app = App::new("/tmp".into());
        app.session_drafts.insert("s1".into(), ("draft".into(), 5));
        app.confirm_delete_targets = vec![("s1".into(), "A".into())];
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 1,
                payload: HubPayload::SessionRemoved {
                    session_id: "s1".into(),
                },
            },
            10,
        );
        assert!(!app.session_drafts.contains_key("s1"));
        assert!(app.confirm_delete_targets.is_empty());
    }

    #[test]
    fn composer_and_btw_yy_p_and_shift_p_paste_linewise_without_splicing_word() {
        let mut app = App::new("/tmp".to_string());
        app.sessions.push(sample_session("s1", 1, "one"));
        app.active_session_id = Some("s1".to_string());
        app.composer = "alpha\nbeta".to_string();
        app.sync_editor_from_composer();
        app.editor.cursor = 2;
        app.editor.enter_normal_mode();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 1);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 2);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 3);
        assert_eq!(app.composer, "alpha\nalpha\nbeta");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT), 4);
        assert_eq!(app.composer, "alpha\nalpha\nalpha\nbeta");

        app.right_dock_mode = RightDockMode::Btw;
        app.set_focus(FocusPane::RightDock);
        app.btw_editor.set_text("foo\nbar");
        app.btw_editor.cursor = 1;
        app.btw_editor.enter_normal_mode();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 5);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 6);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 7);
        assert_eq!(app.btw_editor.text, "foo\nfoo\nbar");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT), 8);
        assert_eq!(app.btw_editor.text, "foo\nfoo\nfoo\nbar");
    }

    #[test]
    fn right_dock_margin_nav_skips_zero_count_used_categories() {
        let mut app = App::new("/tmp".to_string());
        let mut s = sample_session("s1", 1, "one");
        s.margin.used_counts.insert("files".to_string(), 2);
        s.margin.used_counts.insert("shell".to_string(), 1);
        app.sessions.push(s);
        app.active_session_id = Some("s1".to_string());
        app.right_dock_mode = RightDockMode::Margin;
        app.set_focus(FocusPane::RightDock);
        let visible = app.visible_used_indices();
        assert_eq!(visible, vec![0, 4]);
        app.used_cursor_idx = visible[0];
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1);
        assert_eq!(app.used_cursor_idx, visible[1]);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 2);
        assert_eq!(app.used_cursor_idx, visible[0]);
    }

    #[test]
    fn model_picker_mouse_scroll_moves_provider_cursor_on_providers_tab() {
        let mut app = App::new("/tmp".to_string());
        app.models = vec![
            ModelEntry {
                id: "m-1".into(),
                name: "Claude".into(),
                family: "Claude".into(),
                provider_slug: Some("antigravity".into()),
                ..Default::default()
            },
            ModelEntry {
                id: "m-2".into(),
                name: "Gemini".into(),
                family: "Gemini".into(),
                provider_slug: Some("gemini-web".into()),
                ..Default::default()
            },
        ];
        app.overlay = ActiveOverlay::ModelPicker;
        app.picker_config_mode = true;
        app.picker.config_tab = PickerConfigTab::Providers;
        assert_eq!(app.visible_providers().len(), 2);
        app.picker.provider_cursor_idx = 0;
        app.scroll_by(1, 0, 0);
        assert_eq!(app.picker.provider_cursor_idx, 1);
        assert_eq!(app.picker.selected_idx, 0);
        app.scroll_by(-1, 0, 0);
        assert_eq!(app.picker.provider_cursor_idx, 0);
    }

    #[test]
    fn pi_agy_config_visibility_fallback_and_family_scoped_provider_toggle() {
        let mut app = App::new("/tmp".to_string());
        app.models = vec![
            ModelEntry {
                id: "gem-pro".into(),
                name: "Gemini Pro".into(),
                family: "Gemini".into(),
                provider: agy_core::types::ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
                ..Default::default()
            },
            ModelEntry {
                id: "claude-s".into(),
                name: "Claude Sonnet".into(),
                family: "Claude".into(),
                provider: agy_core::types::ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                supported_efforts: vec![EffortLevel::Medium],
                ..Default::default()
            },
        ];

        app.config.model_effort.hidden_providers = vec!["antigravity".into()];
        let fallback_rows = app.visible_models_with("", false);
        assert_eq!(
            fallback_rows
                .iter()
                .filter(|r| matches!(r, PickerRow::Model { .. }))
                .count(),
            2
        );

        app.config.model_effort.shown_models = vec!["antigravity/claude-s".into()];
        let visible_rows = app.visible_models_with("", false);
        let ids: Vec<String> = visible_rows
            .into_iter()
            .map(|r| {
                let PickerRow::Model { model, .. } = r;
                model.id
            })
            .collect();
        assert_eq!(ids, vec!["claude-s".to_string()]);

        app.overlay = ActiveOverlay::ModelPicker;
        app.picker_config_mode = true;
        app.picker.config_tab = PickerConfigTab::Providers;
        let provs = app.visible_providers();
        assert_eq!(provs.len(), 1);
        assert!(provs.iter().all(|(_, _, hidden)| *hidden));
        assert_eq!(provs[0].0, "antigravity");

        app.picker.provider_cursor_idx = 0;
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 10);
        assert!(matches!(cmds.as_slice(), [HubCommand::UpdateConfig(_)]));
        assert!(!app.is_provider_hidden("antigravity"));
    }

    #[test]
    fn detail_race_guard_scroll_reset_sessionless_slash_and_ctrl_d_modes() {
        let mut app = App::new("/tmp/base".to_string());
        let s1 = sample_session("s1", 1, "One");
        let s2 = sample_session("s2", 2, "Two");
        app.sessions = vec![s1.clone(), s2.clone()];
        app.active_session_id = Some("s1".to_string());
        app.pending_detail_session_id = Some("s2".to_string());
        app.scroll_offset_from_bottom = 9;
        app.margin_scroll = 4;
        app.btw_scroll = 3;

        app.apply_session_detail(SessionDetail {
            summary: s1.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        assert_eq!(app.active_session_id.as_deref(), Some("s1"));
        assert_eq!(app.scroll_offset_from_bottom, 9);

        app.apply_session_detail(SessionDetail {
            summary: s2.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        assert_eq!(app.active_session_id.as_deref(), Some("s2"));
        assert_eq!(app.pending_detail_session_id, None);
        assert_eq!(app.scroll_offset_from_bottom, 0);
        assert_eq!(app.margin_scroll, 0);
        assert_eq!(app.btw_scroll, 0);

        app.active_session_id = None;
        app.composer = "/new ./sub -w feat".to_string();
        let new_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
        assert!(matches!(
            new_cmds.as_slice(),
            [HubCommand::CreateSession(req)]
                if req.cwd.ends_with("/tmp/base/sub")
                    && req.auto_worktree_slug.as_deref() == Some("feat")
        ));

        app.composer = "/mod".to_string();
        app.editor.set_text("/mod".to_string());
        app.editor.enter_insert_mode();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 25);
        assert_eq!(app.composer, "/model ");

        app.composer = "/model".to_string();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 30);
        assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
        app.overlay = ActiveOverlay::None;

        app.focus = FocusPane::CenterComposer;
        app.composer = "hello".to_string();
        app.editor.set_text("hello".to_string());
        app.editor.enter_normal_mode();
        app.scroll_offset_from_bottom = 25;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 40);
        assert_eq!(app.scroll_offset_from_bottom, 15);
        assert!(!app.should_quit);

        app.composer.clear();
        app.editor.set_text(String::new());
        app.editor.enter_insert_mode();
        let quit_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 50);
        assert!(matches!(quit_cmds.as_slice(), [HubCommand::Quit]) || app.should_quit);
    }

    #[test]
    fn rf4_picker_hl_jk_and_enter_respect_canonical_keys_and_non_reasoning_noop() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        app.models = vec![
            ModelEntry {
                id: "shared-id".into(),
                name: "Shared Agy".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: agy_core::types::ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: agy_core::types::ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "shared-id".into(),
                name: "Shared Ext".into(),
                family: "opencode-free".into(),
                supported_efforts: Vec::new(),
                quota_group_key: None,
                leaving_soon: false,
                provider: agy_core::types::ProviderKind::External,
                provider_slug: Some("opencode-free".into()),
                provider_source: agy_core::types::ProviderSourceKind::ModelsJson,
                default_effort: None,
            },
        ];
        app.config.model_effort.model_order = Some(vec![
            "antigravity/shared-id".into(),
            "opencode-free/shared-id".into(),
        ]);
        app.sessions.push(sample_session("s-1", 1, "Main"));
        app.active_session_id = Some("s-1".into());
        app.picker.model_efforts.insert("antigravity/shared-id".into(), EffortLevel::Low);
        app.picker.model_efforts.insert("opencode-free/shared-id".into(), EffortLevel::High);

        app.open_model_picker();
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 10);
        assert_eq!(
            app.picker.model_efforts.get("antigravity/shared-id"),
            Some(&EffortLevel::High)
        );
        assert_eq!(
            app.picker.model_efforts.get("opencode-free/shared-id"),
            Some(&EffortLevel::High)
        );

        let boundary_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT), 15);
        assert!(boundary_cmds.is_empty());
        assert_eq!(
            app.config.model_effort.model_order.as_deref(),
            Some(
                [
                    "antigravity/shared-id".to_string(),
                    "opencode-free/shared-id".to_string(),
                ]
                .as_slice()
            )
        );

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 20);
        let noop_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 30);
        assert!(noop_cmds.is_empty());
        assert_eq!(app.picker.model_efforts.get("opencode-free/shared-id"), Some(&EffortLevel::High));

        let enter_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 40);
        assert!(matches!(
            enter_cmds.as_slice(),
            [HubCommand::UpdateModel { req, .. }]
            if req.model_id.as_deref() == Some("opencode-free/shared-id")
                && req.desired_effort.is_none()
                && !req.toggle_lock
        ));
    }

    #[test]
    fn rf1_app_new_ignores_tmp_home_unless_explicitly_injected() {
        let mut default_app = App::new("/tmp".to_string());
        let mut s = sample_session("s1", 1, "(empty session)");
        s.cwd = "/tmp".to_string();
        s.message_count = 0;
        s.touched = false;
        default_app.sessions = vec![s.clone()];
        default_app.active_session_id = Some("s1".to_string());
        assert!(!default_app.is_active_cwd_home());
        default_app.composer = "hello world".to_string();
        let cmds = default_app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 10);
        assert_eq!(default_app.overlay, ActiveOverlay::None);
        assert!(matches!(cmds.as_slice(), [HubCommand::SendPrompt { .. }]));

        let mut home_app = App::with_home_dir("/tmp".to_string(), Some(PathBuf::from("/tmp")));
        home_app.sessions = vec![s];
        home_app.active_session_id = Some("s1".to_string());
        assert!(home_app.is_active_cwd_home());
        home_app.composer = "hello world".to_string();
        let blocked = home_app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
        assert!(blocked.is_empty());
        assert_eq!(home_app.overlay, ActiveOverlay::HomeDirGuard);
    }

    #[test]
    fn rf2_keys_leader_and_model_picker_full_use_case_parity() {
        let mut app = App::new("/tmp".to_string());
        let mut s1 = sample_session("s1", 1, "Alpha");
        let s2 = sample_session("s2", 2, "Beta");
        s1.mode = PermissionMode::Default;
        app.sessions = vec![s1, s2];
        app.active_session_id = Some("s1".to_string());
        app.models = vec![
            ModelEntry {
                id: "m-1".into(),
                name: "Carbon".into(),
                family: "Gemini".into(),
                supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
                provider_slug: Some("antigravity".into()),
                ..Default::default()
            },
            ModelEntry {
                id: "m-2".into(),
                name: "Sonnet".into(),
                family: "Claude".into(),
                supported_efforts: vec![EffortLevel::Medium],
                provider_slug: Some("antigravity".into()),
                ..Default::default()
            },
            ModelEntry {
                id: "gw-1".into(),
                name: "GW Carbon".into(),
                family: "Gemini".into(),
                provider: ProviderKind::GeminiWebTasks,
                provider_slug: Some("gemini-web".into()),
                ..Default::default()
            },
        ];

        // Legacy pi-agy.json with modelLock = "alt+k" must NOT steal Alt+K prev_session
        app.config.keymaps.model_lock = "alt+k".to_string();
        let prev_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT), 10);
        assert!(matches!(
            prev_cmds.as_slice(),
            [HubCommand::ActivateSession(id), HubCommand::LoadSessionDetail(_)] if id == "s2"
        ));
        let lock_cmds = app.handle_key(
            KeyEvent::new(KeyCode::Char('K'), KeyModifiers::ALT | KeyModifiers::SHIFT),
            12,
        );
        assert!(matches!(lock_cmds.as_slice(), [HubCommand::UpdateModel { req, .. }] if req.toggle_lock));

        // KEYS Leader: Tab cycles group filter, 1/2/3 set ACP PermissionMode, a pre-fills /attach
        app.overlay = ActiveOverlay::Leader;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20);
        assert_eq!(app.leader_group_filter, Some(1));
        assert_eq!(app.overlay, ActiveOverlay::Leader);
        let mode_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 21);
        assert_eq!(app.overlay, ActiveOverlay::None);
        assert!(matches!(
            mode_cmds.as_slice(),
            [HubCommand::UpdateModel { req, .. }] if req.mode == Some(PermissionMode::Auto)
        ));

        app.overlay = ActiveOverlay::Leader;
        let attach_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 22);
        assert!(attach_cmds.is_empty());
        assert_eq!(app.composer, "/attach ");
        assert_eq!(app.editor.vim_mode(), VimMode::Insert);

        app.open_model_picker();
        app.picker.selected_idx = 0;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 30);
        assert_eq!(app.picker.selected_idx, 2);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL), 31);
        assert_eq!(app.picker.selected_idx, 0);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), 32);
        assert_eq!(
            app.config.model_effort.model_order.as_ref().map(|v| v[0].as_str()),
            Some("antigravity/m-2")
        );

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 33);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 34);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE), 35);
        assert!(app.picker.search_mode);
        assert_eq!(app.picker.query, "gw");
        // Single Esc clears query AND exits search_mode
        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 36);
        assert!(!app.picker.search_mode);
        assert!(app.picker.query.is_empty());

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), 37);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 38);
        assert_eq!(app.picker.config_tab, PickerConfigTab::Providers);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 39);
        for ch in ['w', 'e', 'b'] {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 40);
        }
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 41);
        let filtered_provs = app.visible_providers();
        assert_eq!(filtered_provs.len(), 1);
        assert_eq!(filtered_provs[0].0, "gemini-web");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), 42);
        assert!(app.visual_select.is_active());
    }

    #[test]
    fn rf3_sessions_active_empty_visible_search_lock_and_esc_unwind() {
        let mut app = App::new("/tmp/proj".to_string());
        let mut empty_active = sample_session("s-empty", 1, "(empty session)");
        empty_active.cwd = "/tmp/proj".to_string();
        empty_active.message_count = 0;
        empty_active.touched = false;
        let mut other_empty = sample_session("s-empty-2", 2, "(empty 2)");
        other_empty.cwd = "/tmp/proj".to_string();
        other_empty.message_count = 0;
        other_empty.touched = false;
        let mut populated = sample_session("s-pop", 3, "Design sandbox");
        populated.cwd = "/tmp/proj".to_string();
        populated.message_count = 4;

        app.sessions = vec![empty_active, other_empty, populated];
        app.active_session_id = Some("s-empty".to_string());

        app.open_switcher("", 100);
        let items = app.build_switcher_items();
        assert!(matches!(
            items.first(),
            Some(DisplaySwitcherItem::Session { row, .. }) if row.session_id == "s-empty"
        ));
        assert!(items.iter().any(|it| matches!(
            it,
            DisplaySwitcherItem::Session { row, .. } if row.session_id == "s-empty-2"
        )));
        assert!(items.iter().any(|it| matches!(
            it,
            DisplaySwitcherItem::HiddenEmptyToggle {
                count: 0,
                expanded: true
            }
        )));
        app.switcher.toggle_empty_expanded(&app.sessions);
        let collapsed_items = app.build_switcher_items();
        assert!(collapsed_items.iter().any(|it| matches!(
            it,
            DisplaySwitcherItem::HiddenEmptyToggle {
                count: 1,
                expanded: false
            }
        )));
        assert!(!collapsed_items.iter().any(|it| matches!(
            it,
            DisplaySwitcherItem::Session { row, .. } if row.session_id == "s-empty-2"
        )));
        app.switcher.toggle_empty_expanded(&app.sessions);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 110);
        for ch in "Design".chars() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 111);
        }
        let lock_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 112);
        assert!(lock_cmds.is_empty());
        assert!(!app.switcher_search_mode);
        assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);
        assert_eq!(app.switcher.query, "Design");

        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 113);
        assert!(app.switcher.query.is_empty());
        assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE), 114);
        assert_eq!(app.switcher.query, "@");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 115);
        assert!(app.switcher.query.is_empty());
        assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 116);
        assert_eq!(app.overlay, ActiveOverlay::None);
    }

    #[test]
    fn rf3_home_dir_guard_and_pick_folder_preserve_draft_and_attachments() {
        let tmp = std::env::temp_dir().join(format!(
            "agy-rf3-home-guard-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = tmp.join("home");
        let proj = home.join("Projects").join("demo-app");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let mut app = App::with_home_dir(home.display().to_string(), Some(home.clone()));
        let mut s_home = sample_session("s-home", 1, "(empty session)");
        s_home.cwd = home.display().to_string();
        s_home.message_count = 0;
        s_home.touched = false;
        app.sessions = vec![s_home];
        app.active_session_id = Some("s-home".to_string());

        app.editor.set_text("fix bug in main.rs".to_string());
        app.sync_composer_from_editor();
        app.queued_attachments.push(AttachmentPayload {
            filename: "shot.png".to_string(),
            mime_type: "image/png".to_string(),
            base64_data: "AAAA".to_string(),
        });

        // First Enter in ~ triggers HomeDirGuard without losing draft or attachment
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 10);
        assert!(cmds.is_empty());
        assert_eq!(app.overlay, ActiveOverlay::HomeDirGuard);
        assert_eq!(app.composer, "fix bug in main.rs");
        assert_eq!(app.queued_attachments.len(), 1);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 20);
        assert!(app.folder_picker.is_some());
        assert_eq!(app.composer, "fix bug in main.rs");

        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 22);
        assert!(app.folder_picker.is_none());
        assert_eq!(app.overlay, ActiveOverlay::None);
        assert_eq!(app.composer, "fix bug in main.rs");
        assert_eq!(app.queued_attachments.len(), 1);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT), 25);
        assert!(app.folder_picker.is_some());
        let create_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 30);
        assert!(matches!(
            create_cmds.as_slice(),
            [HubCommand::CreateSession(req)] if Path::new(&req.cwd) == proj
        ));
        assert!(app.pending_folder_draft.is_some());

        let mut s_new = sample_session("s-new", 2, "(empty session)");
        s_new.cwd = proj.display().to_string();
        s_new.message_count = 0;
        app.apply_session_detail(SessionDetail {
            summary: s_new,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        assert_eq!(app.active_session_id.as_deref(), Some("s-new"));
        assert_eq!(app.composer, "fix bug in main.rs");
        assert_eq!(app.queued_attachments.len(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rf5_modal_mouse_guard_blocks_click_through_and_handles_rail() {
        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s1", 1, "One");
        let s2 = sample_session("s2", 2, "Two");
        app.sessions = vec![s1, s2];
        app.active_session_id = Some("s1".to_string());
        {
            let mut cache = app.ui_cache.borrow_mut();
            cache.left_card_hitboxes.push((Rect::new(0, 2, 20, 2), 1));
            cache.switcher_row_hitboxes.push((Rect::new(30, 5, 40, 1), 1));
            cache.leader_hitboxes.push((Rect::new(100, 4, 12, 1), 'p'));
        }

        // While SessionSwitcher modal is open, clicking left sidebar coordinates MUST NOT leak through!
        app.open_switcher("", 100);
        let leak_cmds = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            110,
        );
        assert!(leak_cmds.is_empty());
        assert_eq!(app.active_session_id.as_deref(), Some("s1"));
        assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);

        // Single click selects row 1, second click within 450ms activates it!
        let c1 = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 35,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            200,
        );
        assert!(c1.is_empty());
        assert_eq!(app.switcher.selected_idx, 1);
        let c2 = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 35,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            400,
        );
        assert!(matches!(c2.as_slice(), [HubCommand::ActivateSession(id), HubCommand::LoadSessionDetail(_)] if id == "s2"));
        assert_eq!(app.overlay, ActiveOverlay::None);

        // When pinned KEYS rail is visible (overlay == None), clicking 'p' opens ModelPicker!
        app.leader_pinned = true;
        let rail_cmds = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 102,
                row: 4,
                modifiers: KeyModifiers::NONE,
            },
            500,
        );
        assert!(rail_cmds.is_empty());
        assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
    }

    #[test]
    fn empty_caption_enter_sends_attachments_and_orchestrator_blocks_effort() {
        let mut app = App::new("/tmp/proj".to_string());
        app.models = vec![
            ModelEntry {
                id: "gemini-pro-orchestrator".into(),
                name: "Orchestrator (Carbon)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: agy_core::types::ProviderSourceKind::Extension,
                default_effort: None,
            },
        ];
        app.sessions = vec![SessionSummary {
            id: "s-orch".into(),
            slot_number: 1,
            title: "Orch chat".into(),
            cwd: "/tmp/proj".into(),
            model_id: "gemini-pro-orchestrator".into(),
            model_name: "Orchestrator (Carbon)".into(),
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            desired_effort: EffortLevel::Medium,
            effective_effort: EffortLevel::Medium,
            touched: true,
            message_count: 1,
            ..Default::default()
        }];
        app.active_session_id = Some("s-orch".into());

        // /effort high and Alt+M refuse cleanly on Orchestrator.
        let slash_cmds = app.dispatch_slash_command(
            SlashCommand::Effort(Some(EffortLevel::High)),
            100,
        );
        assert!(slash_cmds.is_empty());
        assert!(
            app.status_banner
                .as_deref()
                .is_some_and(|b| b.contains("does not support reasoning effort"))
        );
        app.status_banner = None;
        let alt_m_cmds = app.handle_key(
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT),
            200,
        );
        assert!(alt_m_cmds.is_empty());
        assert!(
            app.status_banner
                .as_deref()
                .is_some_and(|b| b.contains("does not support reasoning effort"))
        );

        // Pressing Enter with empty composer + 1 queued image sends SendPrompt directly.
        app.queued_attachments.push(AttachmentPayload {
            filename: "shot.png".into(),
            mime_type: "image/png".into(),
            base64_data: "iVBORw0KGgo=".into(),
        });
        // Switching sessions isolates queued attachments instead of leaking them.
        app.switch_session_draft(Some("s-other"));
        assert!(app.queued_attachments.is_empty());
        app.switch_session_draft(Some("s-orch"));
        assert_eq!(app.queued_attachments.len(), 1);
        let send_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 300);
        assert_eq!(send_cmds.len(), 1);
        match &send_cmds[0] {
            HubCommand::SendPrompt { session_id, req } => {
                assert_eq!(session_id, "s-orch");
                assert!(req.text.is_empty());
                assert_eq!(req.attachments.len(), 1);
                assert_eq!(req.attachments[0].filename, "shot.png");
            }
            other => panic!("expected SendPrompt, got {other:?}"),
        }
        assert!(app.queued_attachments.is_empty());
    }
}
