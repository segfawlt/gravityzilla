use std::collections::BTreeMap;

use agy_core::picker_state::clamp_effort;
use agy_core::switcher_state::{SwitcherMode, SwitcherRow, SwitcherState, parse_switcher_query};
use agy_core::types::{
    ActionReplyRequest, BootstrapResponse, ChatMessage, CreateSessionRequest,
    DialogRequest, EffortLevel, HubEnvelope, HubPayload, ModelEntry, PermissionMode, QuotaSnapshot,
    SendPromptRequest, SessionDetail, SessionPhase, SessionSummary, ToastEvent, ToastRecord,
    UpdateModelRequest, WebChatImportEntry,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCommand {
    RequestBootstrap,
    LoadSessionDetail(String),
    ActivateSession(String),
    CreateSession(CreateSessionRequest),
    ArchiveSession(String),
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
    ReplyToastAction {
        toast_id: String,
        req: ActionReplyRequest,
    },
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
    pub web_chats: Vec<WebChatImportEntry>,
    pub composer: String,
    pub scroll_offset_from_bottom: usize,
    pub show_left_sidebar: bool,
    pub show_right_dock: bool,
    pub right_dock_mode: RightDockMode,
    pub fullscreen_btw: bool,
    pub focus: FocusPane,
    pub overlay: ActiveOverlay,
    pub switcher: SwitcherState,
    pub picker: ModelPickerUiState,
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
            web_chats: Vec::new(),
            composer: String::new(),
            scroll_offset_from_bottom: 0,
            show_left_sidebar: true,
            show_right_dock: true,
            right_dock_mode: RightDockMode::Margin,
            fullscreen_btw: false,
            focus: FocusPane::CenterComposer,
            overlay: ActiveOverlay::None,
            switcher: SwitcherState::new(),
            picker: ModelPickerUiState::default(),
            inbox_selected_idx: 0,
            default_cwd,
            should_quit: false,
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
        self.web_chats = boot.web_chats;
        if self.overlay == ActiveOverlay::SessionSwitcher {
            self.switcher.force_refresh(&self.sessions);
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
                    format!("/{}", raw_path)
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
            needle.is_empty()
                || m.name.to_ascii_lowercase().contains(&needle)
                || m.id.to_ascii_lowercase().contains(&needle)
                || m.family.to_ascii_lowercase().contains(&needle)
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

        for (family, list) in by_family {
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
        self.switcher
            .open_with_seed(seed, &self.sessions, now_ms);
    }

    pub fn open_model_picker(&mut self) {
        self.overlay = ActiveOverlay::ModelPicker;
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

    pub fn handle_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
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

        if alt {
            match key.code {
                KeyCode::Char(' ') => {
                    self.overlay = if self.overlay == ActiveOverlay::Leader {
                        ActiveOverlay::None
                    } else {
                        ActiveOverlay::Leader
                    };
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
                    if self.overlay == ActiveOverlay::ModelPicker {
                        self.overlay = ActiveOverlay::None;
                    } else {
                        self.open_model_picker();
                    }
                    return Vec::new();
                }
                KeyCode::Char('i') | KeyCode::Char('I') => {
                    self.overlay = if self.overlay == ActiveOverlay::ToastInbox {
                        ActiveOverlay::None
                    } else {
                        self.inbox_selected_idx = 0;
                        ActiveOverlay::ToastInbox
                    };
                    return Vec::new();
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
                    return Vec::new();
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.show_right_dock = true;
                    self.focus = FocusPane::RightDock;
                    return Vec::new();
                }
                KeyCode::Char('b') | KeyCode::Char('B') => {
                    self.show_right_dock = true;
                    self.right_dock_mode = match self.right_dock_mode {
                        RightDockMode::Margin => RightDockMode::Btw,
                        RightDockMode::Btw => RightDockMode::Margin,
                    };
                    return Vec::new();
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
                    if self.overlay == ActiveOverlay::ModelPicker || shift {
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
                    if self.overlay == ActiveOverlay::SessionSwitcher {
                        return self.archive_selected_switcher_session();
                    }
                    if let Some(id) = self.active_session_id.clone() {
                        return vec![HubCommand::ArchiveSession(id)];
                    }
                    return Vec::new();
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

        match self.overlay {
            ActiveOverlay::Leader => self.handle_leader_key(key, now_ms),
            ActiveOverlay::SessionSwitcher => self.handle_switcher_key(key, now_ms),
            ActiveOverlay::ModelPicker => self.handle_picker_key(key),
            ActiveOverlay::ToastInbox => self.handle_inbox_key(key),
            ActiveOverlay::None => self.handle_workspace_key(key),
        }
    }

    fn handle_leader_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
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

    fn handle_switcher_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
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
                    return self.archive_selected_switcher_session();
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
                self.switcher.touch_interaction(now_ms);
                if item_len == 0 {
                    self.switcher.selected_idx = 0;
                } else {
                    self.switcher.selected_idx = self
                        .switcher
                        .selected_idx
                        .min(item_len - 1)
                        .saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Down => {
                self.switcher.touch_interaction(now_ms);
                if item_len == 0 {
                    self.switcher.selected_idx = 0;
                } else {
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
            KeyCode::Enter => {
                let idx = self.switcher.selected_idx.min(item_len.saturating_sub(1));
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
                        vec![HubCommand::CreateSession(CreateSessionRequest {
                            cwd: self.default_cwd.clone(),
                            title: Some(format!("@ {}", entry.title)),
                            auto_worktree_slug: None,
                            parent_id: None,
                            model_id: entry.model_hint.clone(),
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
            KeyCode::Char(ch) => {
                if self.switcher.query.is_empty() && ch == 'p' {
                    self.switcher.preview_expanded_narrow = !self.switcher.preview_expanded_narrow;
                    return Vec::new();
                }
                if let Some(target_id) = self.switcher.try_digit_jump(ch, &self.sessions) {
                    self.overlay = ActiveOverlay::None;
                    self.scroll_offset_from_bottom = 0;
                    return vec![
                        HubCommand::ActivateSession(target_id.clone()),
                        HubCommand::LoadSessionDetail(target_id),
                    ];
                }
                let mut q = self.switcher.query.clone();
                q.push(ch);
                self.switcher.set_query(q, &self.sessions, now_ms);
                Vec::new()
            }
            _ => Vec::new(),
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

    fn handle_workspace_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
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
                if self.fullscreen_btw {
                    self.fullscreen_btw = false;
                } else if self.focus != FocusPane::CenterComposer {
                    self.focus = FocusPane::CenterComposer;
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
            KeyCode::Backspace => {
                self.composer.pop();
                Vec::new()
            }
            KeyCode::Enter => {
                let text = self.composer.trim().to_string();
                if text.is_empty() {
                    return Vec::new();
                }
                let Some(sid) = self.active_session_id.clone() else {
                    return Vec::new();
                };
                self.composer.clear();
                self.scroll_offset_from_bottom = 0;
                if let Some(rest) = text.strip_prefix("/btw ") {
                    let btw_tab = self
                        .active_detail
                        .as_ref()
                        .and_then(|d| d.active_btw_tab.clone())
                        .unwrap_or_else(|| "btw-1".to_string());
                    self.right_dock_mode = RightDockMode::Btw;
                    return vec![HubCommand::SendPrompt {
                        session_id: sid,
                        req: SendPromptRequest {
                            text: rest.trim().to_string(),
                            btw_tab_id: Some(btw_tab),
                        },
                    }];
                }
                let btw_tab_id = if self.fullscreen_btw
                    || (self.focus == FocusPane::RightDock
                        && self.right_dock_mode == RightDockMode::Btw)
                {
                    Some(
                        self.active_detail
                            .as_ref()
                            .and_then(|d| d.active_btw_tab.clone())
                            .unwrap_or_else(|| "btw-1".to_string()),
                    )
                } else {
                    None
                };
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest { text, btw_tab_id },
                }]
            }
            KeyCode::Char(ch) if !ctrl => {
                self.composer.push(ch);
                Vec::new()
            }
            _ => Vec::new(),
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

