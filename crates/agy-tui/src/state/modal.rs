use std::collections::{BTreeMap, BTreeSet};

use agy_protocol::session::{EffortLevel, SessionId};
use agy_protocol::wire::{FolderCandidateDto, SavedAcpSessionEntry, TrashedSessionEntry};

use crate::widgets::picker_state::PickerConfigTab;
use crate::widgets::word_edit::TextEditor;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPickerState {
    pub candidates: Vec<FolderCandidateDto>,
    pub filtered: Vec<FolderCandidateDto>,
    pub query: String,
    pub selected_idx: usize,
    pub started_in_folder_mode: bool,
    pub return_to_web_chat: bool,
    pub preserve_draft: bool,
    pub last_click: Option<(usize, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPickerState {
    pub query: String,
    pub selected_idx: usize,
    pub leaving_soon_expanded: bool,
    pub preview_effort: EffortLevel,
    pub search_mode: bool,
    pub config_mode: bool,
    pub config_tab: PickerConfigTab,
    pub provider_cursor_idx: usize,
    pub show_hidden_providers: bool,
    pub last_click: Option<(usize, u64)>,
}

impl Default for ModelPickerState {
    fn default() -> Self {
        Self {
            query: String::new(),
            selected_idx: 0,
            leaving_soon_expanded: false,
            preview_effort: EffortLevel::Medium,
            search_mode: false,
            config_mode: false,
            config_tab: PickerConfigTab::Models,
            provider_cursor_idx: 0,
            show_hidden_providers: false,
            last_click: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriageEditorField {
    #[default]
    Parked,
    Cluster,
    WaitingOn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageEditorState {
    pub session_id: SessionId,
    pub expected_triage_rev: u64,
    pub parked: bool,
    pub cluster_editor: TextEditor,
    pub waiting_on: BTreeSet<SessionId>,
    pub candidate_sessions: Vec<(SessionId, String)>,
    pub waiting_cursor_idx: usize,
    pub active_field: TriageEditorField,
    pub error_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElicitationUiState {
    pub active_tab: usize,
    pub option_cursor: usize,
    pub custom_editing: bool,
    pub validation_error: Option<String>,
    pub list_scroll: usize,
    pub follow_focus: bool,
}

impl Default for ElicitationUiState {
    fn default() -> Self {
        Self {
            active_tab: 0,
            option_cursor: 0,
            custom_editing: false,
            validation_error: None,
            list_scroll: 0,
            follow_focus: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElicitationDraft {
    pub field_idx: usize,
    pub values: BTreeMap<String, serde_json::Value>,
    pub text_editor: TextEditor,
    pub ui: ElicitationUiState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppModal {
    #[default]
    None,
    Leader {
        group_filter: Option<u8>,
    },
    SessionSwitcher {
        search_mode: bool,
        notice: Option<String>,
        entered_web_from_sessions: bool,
        web_chat_target_cwd: Option<String>,
        last_click: Option<(usize, u64)>,
    },
    FolderPicker(FolderPickerState),
    ModelPicker(ModelPickerState),
    TriageEditor(TriageEditorState),
    ToastInbox {
        selected_idx: usize,
        action_idx: usize,
    },
    KeymapHelp,
    Elicitation {
        request_id: String,
        field_idx: usize,
        values: BTreeMap<String, serde_json::Value>,
        text_editor: TextEditor,
        ui: ElicitationUiState,
    },
    Topics {
        cursor_idx: usize,
    },
    Used {
        cursor_idx: usize,
        item_cursor_idx: usize,
    },
    ConfirmDelete {
        /// `(session_id, title, expected_rev)` for CAS delete.
        targets: Vec<(SessionId, String, u64)>,
    },
    Rename {
        session_id: SessionId,
        editor: TextEditor,
    },
    AttachmentPreview {
        idx: usize,
    },
    SavedAcpSessions {
        entries: Vec<SavedAcpSessionEntry>,
        cursor_idx: usize,
    },
    TrashSessions {
        entries: Vec<TrashedSessionEntry>,
        cursor_idx: usize,
        confirm_empty: bool,
    },
    HomeDirGuard {
        selected_idx: usize,
    },
    NewChat {
        selected_idx: usize,
    },
    Usage(UsageModalState),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageModalState {
    pub cursor_idx: usize,
    pub refresh_started_at_ms: Option<u64>,
}

impl AppModal {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn is_leader(&self) -> bool {
        matches!(self, Self::Leader { .. })
    }

    pub fn is_switcher(&self) -> bool {
        matches!(self, Self::SessionSwitcher { .. })
    }
}
