use std::path::PathBuf;

use agy_protocol::config_dto::PiAgyConfig;
use agy_protocol::session::{
    AttachmentPayload, EffortLevel, ElicitationReplyRequest, ModelEntry, SessionDetailEnvelope,
    SessionId, SessionSummaryLite, WebChatImportEntry,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, BootstrapResponse, BtwActionRequest,
    BtwActionResponse, CreateSessionRequest, FolderCandidateDto, HubEnvelope, OpenWebChatRequest,
    PatchSessionModelRequest, PatchTriageRequest, QueueActionRequest, QueueActionResponse,
    SendPromptRequest, TurnRevertResponse, WorkspaceActionRequest,
};
use crossterm::event::{KeyEvent, MouseEvent};

pub use crate::queries::catalog::{
    model_supports_reasoning, resolve_preview_effort, resolve_session_supports_reasoning,
};
pub use crate::reduce::action::coalesce_batch_commands;
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::replica::ReplicaStore;
use crate::state::view::{
    ClientViewState, DisplaySwitcherItem, DraftSession, FocusPane, FrameOutput, PickerRow,
};

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_frame(now_ms: u64) -> &'static str {
    SPINNER_FRAMES[((now_ms / 80) as usize) % SPINNER_FRAMES.len()]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPaste {
    Media(Vec<AttachmentPayload>),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOutcome {
    MediaAttachments(Vec<AttachmentPayload>),
    Rejected(String),
    PlainText(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCommand {
    RequestBootstrap,
    LoadSessionDetail(SessionId),
    LoadSessionMargin(SessionId),
    MarkRead {
        session_id: SessionId,
        up_to_seq: u64,
    },
    CreateSession(CreateSessionRequest),
    CreateSessionAndSend {
        req: Box<CreateSessionRequest>,
        draft_snapshot: Box<DraftSession>,
    },
    ArchiveSession(SessionId),
    UnarchiveSession(SessionId),
    DeleteSessionCas {
        session_id: SessionId,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    },
    RenameSession {
        session_id: SessionId,
        title: String,
    },
    SendPrompt {
        session_id: SessionId,
        req: SendPromptRequest,
    },
    CancelTurn(SessionId),
    RevertTurn(SessionId),
    RedoTurn(SessionId),
    QueueAction {
        session_id: SessionId,
        req: QueueActionRequest,
    },
    PatchModel {
        session_id: SessionId,
        req: PatchSessionModelRequest,
    },
    PatchTriage {
        session_id: SessionId,
        req: PatchTriageRequest,
    },
    FocusSession {
        session_id: SessionId,
        focus_composer: bool,
    },
    PinModel(String),
    UnpinModel(String),
    FetchFolders {
        query: Option<String>,
        cwd: Option<String>,
    },
    FetchWebChats,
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
    PostConfig(Box<PiAgyConfig>),
    BtwAction {
        session_id: SessionId,
        req: BtwActionRequest,
    },
    OpenWebChat(OpenWebChatRequest),
    WorkspaceAction(WorkspaceActionRequest),
    AgyCommand(AgyCommandRequest),
    CopyOsc52(String),
    OpenLink {
        target: crate::markdown::LinkTarget,
        cwd: Option<PathBuf>,
        is_remote: bool,
    },
    ReadClipboard {
        cwd: Option<PathBuf>,
        into_btw: bool,
        media_only: bool,
    },
    FetchUiConfig,
    ReloadConfig,
    Quit,
}

pub struct App {
    pub replica: ReplicaStore,
    pub view: ClientViewState,
    pub modal: AppModal,
    pub should_quit: bool,
    pub(crate) next_client_msg_seq: u64,
    pub(crate) next_draft_submission_seq: u64,
    pub(crate) last_triage_editor_focus: Option<(SessionId, TriageEditorField, usize)>,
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
        Self::with_home_dir(default_cwd, None)
    }

    pub fn with_home_dir(default_cwd: String, home_dir: Option<PathBuf>) -> Self {
        Self {
            replica: ReplicaStore::new(),
            view: ClientViewState::new(default_cwd, home_dir),
            modal: AppModal::None,
            should_quit: false,
            next_client_msg_seq: 1,
            next_draft_submission_seq: 1,
            last_triage_editor_focus: None,
        }
    }

    pub fn spinner_frame(now_ms: u64) -> &'static str {
        spinner_frame(now_ms)
    }

    pub fn set_kitty_enhanced(&mut self, enabled: bool) {
        self.view.kitty_enhanced = enabled;
    }

    pub fn apply_frame_output(&mut self, output: FrameOutput) {
        crate::reduce::action::apply_frame_output(self, output);
    }

    pub fn next_client_msg_id(&mut self, now_ms: u64) -> String {
        let seq = self.next_client_msg_seq;
        self.next_client_msg_seq = self.next_client_msg_seq.saturating_add(1);
        format!("cli-{seq}-{now_ms}")
    }

    pub fn set_focus(&mut self, next: FocusPane) {
        crate::reduce::action::set_focus(self, next);
    }

    pub fn shortcuts_visible(&self) -> bool {
        crate::queries::sessions::shortcuts_visible(&self.view, &self.modal)
    }

    pub fn is_detail_open(&self, key: &str, default_open: bool) -> bool {
        crate::queries::sessions::is_detail_open(&self.view, key, default_open)
    }

    pub fn toggle_detail(&mut self, key: &str, default_open: bool) {
        crate::reduce::action::toggle_detail(self, key, default_open);
    }

    pub fn active_summary(&self) -> Option<&SessionSummaryLite> {
        crate::queries::sessions::active_summary(&self.replica, &self.view)
    }

    pub fn active_messages(&self) -> &[agy_protocol::session::ChatMessage] {
        crate::queries::sessions::active_messages(&self.replica, &self.view)
    }

    pub fn triage_ordered_active_ids(&self) -> Vec<SessionId> {
        crate::queries::sessions::triage_ordered_active_ids(&self.replica, &self.view)
    }

    pub fn sync_frozen_slots(&mut self, now_ms: u64) {
        crate::reduce::action::sync_frozen_slots(self, now_ms);
    }

    pub fn force_refresh_frozen_slots(&mut self, now_ms: u64) {
        crate::reduce::action::force_refresh_frozen_slots(self, now_ms);
    }

    pub fn has_active_timed_notifications(&self, now_ms: u64) -> bool {
        self.replica
            .active_toasts
            .iter()
            .chain(self.view.local_toasts.iter())
            .any(|t| !t.resolved && t.expires_at_ms.is_some_and(|exp| now_ms < exp))
            || self
                .view
                .status_banner_timer
                .as_ref()
                .is_some_and(|t| now_ms < t.expires_at_ms)
            || self
                .view
                .copy_tooltip
                .as_ref()
                .is_some_and(|t| now_ms < t.expires_at_ms)
            || self
                .view
                .copied_code_block
                .as_ref()
                .is_some_and(|(_, exp)| now_ms < *exp)
    }

    pub fn flush_expired_freezes(&mut self, now_ms: u64) {
        crate::reduce::action::flush_expired_freezes(self, now_ms);
    }

    pub fn sidebar_sessions(&self, now_ms: u64) -> Vec<&SessionSummaryLite> {
        crate::queries::sessions::sidebar_sessions(&self.replica, &self.view, now_ms)
    }

    pub fn is_active_cwd_home(&self) -> bool {
        crate::queries::sessions::is_active_cwd_home(&self.replica, &self.view)
    }

    pub fn is_active_session_gw(&self) -> bool {
        crate::queries::sessions::is_active_session_gw(&self.replica, &self.view)
    }

    pub fn restore_failed_prompt(
        &mut self,
        session_id: &SessionId,
        text: String,
        attachments: Vec<AttachmentPayload>,
    ) {
        crate::reduce::action::restore_failed_prompt(self, session_id, text, attachments);
    }

    pub fn dismiss_stale_elicitation(&mut self, request_id: &str) {
        crate::reduce::server::dismiss_stale_elicitation(self, request_id);
    }

    pub fn collapse_elicitation_modal(&mut self) {
        crate::reduce::action::collapse_elicitation_modal(self);
    }

    pub fn open_draft_session_in_cwd(
        &mut self,
        cwd: String,
        auto_worktree_slug: Option<String>,
        preserve_composer_if_draft: bool,
    ) -> Vec<HubCommand> {
        crate::reduce::action::open_draft_session_in_cwd(
            self,
            cwd,
            auto_worktree_slug,
            preserve_composer_if_draft,
        )
    }

    pub fn next_draft_submission_id(&mut self) -> u64 {
        let seq = self.next_draft_submission_seq;
        self.next_draft_submission_seq = self.next_draft_submission_seq.saturating_add(1);
        seq
    }

    pub fn complete_draft_submission(
        &mut self,
        summary: SessionSummaryLite,
        submission_id: Option<u64>,
        home_guard_approved: bool,
        now_ms: u64,
    ) {
        crate::reduce::action::complete_draft_submission(
            self,
            summary,
            submission_id,
            home_guard_approved,
            now_ms,
        );
    }

    pub fn restore_failed_draft_send(
        &mut self,
        draft_snapshot: DraftSession,
        text: String,
        attachments: Vec<AttachmentPayload>,
    ) {
        crate::reduce::action::restore_failed_draft_send(self, draft_snapshot, text, attachments);
    }

    pub fn select_viewed_session(
        &mut self,
        session_id: &SessionId,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        crate::reduce::server::select_viewed_session(self, session_id, now_ms)
    }

    pub fn apply_bootstrap(&mut self, boot: BootstrapResponse) -> Vec<HubCommand> {
        crate::reduce::server::apply_bootstrap(self, boot)
    }

    pub fn apply_session_detail(
        &mut self,
        detail: SessionDetailEnvelope,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        crate::reduce::server::apply_session_detail(self, detail, now_ms)
    }

    pub fn apply_envelope(&mut self, env: HubEnvelope, now_ms: u64) -> Vec<HubCommand> {
        crate::reduce::server::apply_envelope(self, env, now_ms)
    }

    pub fn apply_folders_result(&mut self, candidates: Vec<FolderCandidateDto>) {
        crate::reduce::server::apply_folders_result(self, candidates);
    }

    pub fn is_model_pinned(&self, m: &ModelEntry) -> bool {
        crate::queries::catalog::is_model_pinned(&self.replica, m)
    }

    pub fn is_model_explicitly_hidden(&self, m: &ModelEntry) -> bool {
        crate::queries::catalog::is_model_explicitly_hidden(&self.view, m)
    }

    pub fn is_model_explicitly_shown(&self, m: &ModelEntry) -> bool {
        crate::queries::catalog::is_model_explicitly_shown(&self.view, m)
    }

    pub fn is_model_provider_hidden(&self, m: &ModelEntry) -> bool {
        crate::queries::catalog::is_model_provider_hidden(&self.view, m)
    }

    pub fn is_provider_hidden(&self, slug: &str) -> bool {
        crate::queries::catalog::is_provider_hidden(&self.replica, &self.view, slug)
    }

    pub fn visible_providers(&self) -> Vec<(String, usize, bool)> {
        crate::queries::catalog::visible_providers(&self.replica, &self.view, &self.modal)
    }

    pub fn visible_models(&self) -> Vec<PickerRow> {
        crate::queries::catalog::visible_models(&self.replica, &self.view, &self.modal)
    }

    pub fn visible_models_with(&self, query: &str, config_mode: bool) -> Vec<PickerRow> {
        crate::queries::catalog::visible_models_with(&self.replica, &self.view, query, config_mode)
    }

    pub fn canonical_used_row_summary(&self, idx: usize) -> (&'static str, u32, u32, Vec<String>) {
        crate::queries::used::canonical_used_row_summary(&self.replica, &self.view, idx)
    }

    pub fn visible_used_indices(&self) -> Vec<usize> {
        crate::queries::used::visible_used_indices(&self.replica, &self.view)
    }

    pub fn active_used_items(&self, cat_idx: usize) -> Vec<(String, String)> {
        crate::queries::used::active_used_items(&self.replica, &self.view, cat_idx)
    }

    pub fn build_switcher_items(&self) -> Vec<DisplaySwitcherItem> {
        crate::queries::sessions::build_switcher_items(&self.replica, &self.view)
    }

    pub fn open_switcher(&mut self, seed: &str, now_ms: u64) {
        crate::reduce::action::open_switcher(self, seed, now_ms);
    }

    pub fn open_folder_picker(
        &mut self,
        started_in_folder_mode: bool,
        return_to_web_chat: bool,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        crate::reduce::action::open_folder_picker(
            self,
            started_in_folder_mode,
            return_to_web_chat,
            now_ms,
        )
    }

    pub fn open_model_picker(&mut self) {
        crate::reduce::action::open_model_picker(self);
    }

    pub fn open_triage_editor(&mut self, session_id: SessionId) {
        crate::reduce::action::open_triage_editor(self, session_id);
    }

    pub fn open_triage_editor_with_field(
        &mut self,
        session_id: SessionId,
        active_field: TriageEditorField,
    ) {
        crate::reduce::action::open_triage_editor_with_field(self, session_id, active_field);
    }

    pub fn clear_triage_editor_focus(&mut self, session_id: &SessionId) {
        crate::reduce::action::clear_triage_editor_focus(self, session_id);
    }

    pub fn on_patch_triage_error(
        &mut self,
        session_id: &SessionId,
        req: &PatchTriageRequest,
        latest: Option<SessionSummaryLite>,
        error_message: String,
        now_ms: u64,
    ) {
        crate::reduce::server::on_patch_triage_error(
            self,
            session_id,
            req,
            latest,
            error_message,
            now_ms,
        );
    }

    pub fn apply_turn_revert_response(
        &mut self,
        session_id: &SessionId,
        resp: TurnRevertResponse,
    ) {
        self.replica.update_summary(resp.session);
        if let Some(ref mut det) = self.replica.active_detail
            && &det.summary.id == session_id
        {
            det.total_messages = resp.messages.len();
            det.has_older = false;
            det.messages = resp.messages;
            det.reverted_prompts = resp.reverted_prompts;
            det.compacted_through_msg_id = resp.compacted_through_msg_id;
            self.replica.live_thinking_msg_id = None;
        }
        if self.view.viewed_session_id() == Some(session_id) {
            if let Some(text) = resp.restored_text {
                self.view.composer_editor.push_undo();
                self.view.composer_editor.set_text(text);
                self.view.composer_editor.cursor = self.view.composer_editor.text.len();
                self.view.composer_editor.history_idx = None;
                self.view.composer_editor.enter_insert_mode();
                self.view.queued_attachments = resp.restored_attachments;
                self.set_focus(FocusPane::CenterComposer);
                self.view.scroll_offset_from_bottom = 0;
                self.view.history_pinned_msg_id = None;
            }
        } else if let Some(text) = resp.restored_text {
            if text.is_empty() {
                self.view.session_drafts.remove(session_id);
            } else {
                let len = text.len();
                self.view.session_drafts.insert(session_id.clone(), (text, len));
            }
            if resp.restored_attachments.is_empty() {
                self.view.attachment_drafts.remove(session_id);
            } else {
                self.view
                    .attachment_drafts
                    .insert(session_id.clone(), resp.restored_attachments);
            }
        }
        self.view.status_banner = Some(resp.banner);
    }

    pub fn resolved_active_btw_tab_id(&self, session_id: &SessionId) -> Option<String> {
        crate::queries::sessions::resolved_active_btw_tab_id(&self.replica, session_id)
    }

    pub fn apply_queue_action_response(
        &mut self,
        session_id: &SessionId,
        resp: QueueActionResponse,
    ) {
        self.replica.update_summary(resp.session);
        if let Some(text) = resp.popped_text {
            if self.view.viewed_session_id() == Some(session_id) {
                self.view.composer_editor.push_undo();
                if self.view.composer_editor.text.is_empty() {
                    self.view.composer_editor.set_text(text);
                    self.view.composer_editor.cursor = self.view.composer_editor.text.len();
                } else if !text.is_empty() {
                    let cursor_pos = text.len();
                    let merged = format!("{text}\n{}", self.view.composer_editor.text);
                    self.view.composer_editor.set_text(merged);
                    self.view.composer_editor.cursor = cursor_pos;
                }
                self.view.composer_editor.history_idx = None;
                self.view.composer_editor.enter_insert_mode();
                if !resp.popped_attachments.is_empty() {
                    let existing = std::mem::take(&mut self.view.queued_attachments);
                    self.view.queued_attachments = resp.popped_attachments;
                    self.view.queued_attachments.extend(existing);
                }
                self.set_focus(FocusPane::CenterComposer);
                self.view.scroll_offset_from_bottom = 0;
                self.view.history_pinned_msg_id = None;
            } else {
                if !text.is_empty() {
                    let cursor_pos = text.len();
                    match self.view.session_drafts.get_mut(session_id) {
                        Some((existing, cursor)) if !existing.is_empty() => {
                            *existing = format!("{text}\n{existing}");
                            *cursor = cursor_pos;
                        }
                        _ => {
                            self.view
                                .session_drafts
                                .insert(session_id.clone(), (text, cursor_pos));
                        }
                    }
                }
                if !resp.popped_attachments.is_empty() {
                    let mut merged = resp.popped_attachments;
                    if let Some(existing) = self.view.attachment_drafts.remove(session_id) {
                        merged.extend(existing);
                    }
                    self.view
                        .attachment_drafts
                        .insert(session_id.clone(), merged);
                }
            }
        }
        self.view.status_banner = Some(resp.banner);
    }

    pub fn apply_btw_action_response(
        &mut self,
        session_id: &SessionId,
        resp: BtwActionResponse,
    ) {
        if let Some(ref mut det) = self.replica.active_detail
            && &det.summary.id == session_id
        {
            det.btw_tabs = resp.tabs;
            det.active_btw_tab = resp.active_tab;
        }
        if let Some(promoted) = resp.promoted_session {
            self.replica.update_summary(promoted);
        }
        if let Some(text) = resp.popped_text
            && self.view.viewed_session_id() == Some(session_id)
        {
            self.view.btw_editor.push_undo();
            if self.view.btw_editor.text.is_empty() {
                self.view.btw_editor.set_text(text);
                self.view.btw_editor.cursor = self.view.btw_editor.text.len();
            } else if !text.is_empty() {
                let cursor_pos = text.len();
                let merged = format!("{text}\n{}", self.view.btw_editor.text);
                self.view.btw_editor.set_text(merged);
                self.view.btw_editor.cursor = cursor_pos;
            }
            self.view.btw_editor.history_idx = None;
            self.view.btw_editor.enter_insert_mode();
        }
        if let Some(banner) = resp.banner {
            self.view.status_banner = Some(banner);
        }
    }

    pub fn restore_failed_btw_prompt(&mut self, session_id: &SessionId, text: String) {
        crate::reduce::action::restore_failed_btw_prompt(self, session_id, text);
    }

    pub fn session_supports_reasoning(&self, s: &SessionSummaryLite) -> bool {
        crate::queries::catalog::session_supports_reasoning(&self.replica, s)
    }

    pub fn apply_clipboard_result(
        &mut self,
        into_btw: bool,
        media_only: bool,
        res: Result<ClipboardPaste, String>,
    ) {
        crate::input::paste::apply_clipboard_result(self, into_btw, media_only, res);
    }

    pub fn handle_paste(&mut self, raw: &str) {
        crate::input::paste::handle_paste(self, raw);
    }

    pub fn scroll_by(&mut self, delta: isize, col: u16, row: u16) {
        crate::reduce::action::scroll_by(self, delta, col, row);
    }

    pub fn cancel_pointer_drags(&mut self) {
        self.view.cancel_divider_drag();
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<HubCommand> {
        crate::input::mouse::handle_mouse(self, mouse)
    }

    pub fn handle_mouse_at(&mut self, mouse: MouseEvent, now_ms: u64) -> Vec<HubCommand> {
        crate::input::mouse::handle_mouse_at(self, mouse, now_ms)
    }

    pub fn handle_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        crate::input::keymap::handle_key(self, key, now_ms)
    }

    pub fn apply_web_chats_result(&mut self, res: Result<Vec<WebChatImportEntry>, String>) {
        self.view.web_chats_loading = false;
        match res {
            Ok(list) => {
                self.replica.web_chats = list;
            }
            Err(err) => {
                self.view.status_banner = Some(format!("Error: {err}"));
            }
        }
    }

    pub fn preview_effort_opt(
        &self,
        model: &ModelEntry,
        preview_effort: EffortLevel,
    ) -> Option<EffortLevel> {
        crate::queries::catalog::preview_effort_opt(&self.view, model, preview_effort)
    }

    #[cfg(test)]
    pub(crate) fn open_confirm_delete(&mut self, session_id: SessionId, title: String, rev: u64) {
        crate::reduce::action::open_confirm_delete(self, session_id, title, rev);
    }

    #[cfg(test)]
    pub(crate) fn cycle_active_effort(&mut self) -> Vec<HubCommand> {
        crate::reduce::action::cycle_active_effort(self)
    }

    #[cfg(test)]
    pub(crate) fn dispatch_slash_command(
        &mut self,
        cmd: crate::commands::SlashCommand,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        crate::input::slash::dispatch_slash_command(self, cmd, now_ms)
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod app_tests;
