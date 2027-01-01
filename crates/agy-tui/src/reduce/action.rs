use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use agy_protocol::session::{
    AttachmentPayload, EffortLevel, ElicitFieldKind, ModelEntry, PermissionMode, PromptDelivery,
    SessionId, SessionPhase, SessionSummaryLite,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, BtwActionRequest, CreateSessionRequest,
    PatchSessionModelRequest, QueueActionRequest, SendPromptRequest,
};

use crate::app::{App, HubCommand};
use crate::state::modal::{
    AppModal, FolderPickerState, FolderPickerTab, ModelPickerState, TriageEditorField,
    TriageEditorState, UsageModalState,
};
use crate::state::view::{
    DraftSession, FocusPane, FrameOutput, PickerRow, RightDockMode, ViewedChat,
};
use crate::widgets::picker_state::{
    PickerConfigTab, group_models_by_provider, move_within_group_order,
};
use crate::widgets::word_edit::TextEditor;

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
    let mut emitted_fetch_ui_config = false;
    let mut seen_details: HashSet<SessionId> = HashSet::new();
    let mut max_mark_read: HashMap<SessionId, u64> = HashMap::new();
    for cmd in &truncated {
        if let HubCommand::MarkRead {
            session_id,
            up_to_seq,
        } = cmd
        {
            max_mark_read
                .entry(session_id.clone())
                .and_modify(|cur| *cur = (*cur).max(*up_to_seq))
                .or_insert(*up_to_seq);
        }
    }
    let mut emitted_mark_read: HashSet<SessionId> = HashSet::new();
    let mut out = Vec::with_capacity(truncated.len());
    for cmd in truncated {
        match cmd {
            HubCommand::RequestBootstrap => {
                if !emitted_bootstrap {
                    emitted_bootstrap = true;
                    out.push(cmd);
                }
            }
            HubCommand::FetchUiConfig => {
                if !has_bootstrap && !emitted_fetch_ui_config {
                    emitted_fetch_ui_config = true;
                    out.push(cmd);
                }
            }
            HubCommand::LoadSessionDetail(ref id) => {
                if !has_bootstrap && seen_details.insert(id.clone()) {
                    out.push(cmd);
                }
            }
            HubCommand::MarkRead {
                session_id,
                up_to_seq,
            } => {
                if emitted_mark_read.insert(session_id.clone()) {
                    let best = max_mark_read
                        .get(&session_id)
                        .copied()
                        .unwrap_or(up_to_seq);
                    out.push(HubCommand::MarkRead {
                        session_id,
                        up_to_seq: best,
                    });
                }
            }
            _ => out.push(cmd),
        }
    }
    out
}

pub(crate) fn apply_frame_output(app: &mut App, output: FrameOutput) {
    app.view.last_detail_key = output.hit_map.last_detail_key.clone();
    app.view.hit_map = output.hit_map;
    if let Some(max) = output.chat_max_scroll {
        app.view.scroll_offset_from_bottom = app.view.scroll_offset_from_bottom.min(max);
    }
    if app.view.drag_selection.active {
        let idx = crate::state::view::ClientViewState::pane_index(app.view.drag_selection.pane);
        let live = app.view.hit_map.pane_rects[idx];
        let old = app.view.drag_selection.bounds;
        if live.width == 0 || live.height == 0 || live.x != old.x || live.width != old.width {
            app.view.drag_selection.active = false;
        } else if live != old {
            app.view.drag_selection.bounds = live;
            let max_row = live.y.saturating_add(live.height - 1);
            if !app.view.drag_selection.has_dragged
                && (app.view.drag_selection.anchor_row < live.y
                    || app.view.drag_selection.anchor_row > max_row)
            {
                app.view.drag_selection.active = false;
            } else {
                app.view.drag_selection.head_row =
                    app.view.drag_selection.head_row.clamp(live.y, max_row);
            }
        }
    }
    if let Some(max) = output.margin_max_scroll {
        app.view.last_margin_max_scroll = Some(max);
        app.view.margin_scroll = app.view.margin_scroll.min(max);
    }
    if let Some(max) = output.history_max_scroll {
        app.view.last_history_max_scroll = Some(max);
        app.view.history_scroll = app.view.history_scroll.min(max);
    }
    if let Some(count) = output.history_prompt_count {
        app.view.history_cursor_idx = if count == 0 {
            0
        } else {
            app.view.history_cursor_idx.min(count - 1)
        };
    }
    if let Some(max) = output.btw_max_scroll {
        app.view.last_btw_max_scroll = Some(max);
        app.view.btw_scroll = app.view.btw_scroll.min(max);
    }
    if let Some(max) = output.left_max_scroll {
        app.view.last_left_max_scroll = Some(max);
        app.view.left_scroll = app.view.left_scroll.min(max);
    }
    if let Some(rows) = output.left_row_count {
        clamp_left_cursor_len(app, rows);
    }
    if app.modal.is_open()
        || app.view.fullscreen_board
        || app.view.drag_selection.active
        || app.view.divider_drag.is_some()
    {
        app.view.hovered_link = None;
    } else if let Some((col, row)) = app.view.last_mouse_pos {
        let over_toast = app
            .view
            .hit_map
            .toast_rects
            .iter()
            .any(|r| crate::input::mouse::rect_contains(*r, col, row));
        app.view.hovered_link = if over_toast {
            None
        } else {
            app.view
                .hit_map
                .link_hitboxes
                .iter()
                .find(|h| crate::input::mouse::rect_contains(h.rect, col, row))
                .map(|h| crate::state::view::HoveredLink {
                    rect: h.rect,
                    pane: h.pane,
                    bounds: h.bounds,
                    target: h.target.clone(),
                    can_open: h.can_open,
                })
        };
    } else {
        app.view.hovered_link = None;
    }
}

pub(crate) fn clamp_left_cursor_len(app: &mut App, len: usize) {
    if len == 0 {
        app.view.left_cursor_idx = 0;
    } else if app.view.left_cursor_idx >= len {
        app.view.left_cursor_idx = len - 1;
    }
}

pub(crate) fn clamp_left_cursor(app: &mut App, now_ms: u64) {
    let len = crate::queries::sessions::sidebar_sessions(&app.replica, &app.view, now_ms).len();
    clamp_left_cursor_len(app, len);
}

pub(crate) fn focus_left_sidebar(app: &mut App, now_ms: u64) {
    app.view.show_left_sidebar = true;
    app.set_focus(FocusPane::LeftSessions);
    app.view.frozen_slots.freeze(now_ms);
    let live = crate::queries::sessions::sidebar_sessions(&app.replica, &app.view, now_ms);
    if live.is_empty() {
        app.view.left_cursor_idx = 0;
    } else if let Some(pos) = app.view.viewed_session_id().and_then(|vid| {
        live.iter().position(|s| {
            &s.id == vid
                && s.lifecycle.is_active()
                && !app.view.frozen_slots.is_tombstoned(&s.id)
        })
    }) {
        app.view.left_cursor_idx = pos;
    } else if app.view.left_cursor_idx >= live.len() {
        app.view.left_cursor_idx = live.len() - 1;
    }
}

pub(crate) fn set_focus(app: &mut App, next: FocusPane) {
    if app.view.focus != next {
        if app.view.focus == FocusPane::LeftSessions {
            app.view.visual_select.clear();
        }
        if app.view.focus == FocusPane::CenterComposer {
            app.view.composer_editor.reset_transient_vim_state();
        }
        if app.view.focus == FocusPane::RightDock {
            app.view.btw_editor.reset_transient_vim_state();
        }
        app.view.focus = next;
    }
}

fn pane_is_visible(app: &App, pane: FocusPane) -> bool {
    match pane {
        FocusPane::CenterComposer => true,
        FocusPane::LeftSessions => {
            app.view.show_left_sidebar
                && !(app.view.leader_pinned && app.view.show_right_dock)
                && (app.view.hit_map.frame_width == 0 || app.view.hit_map.frame_width >= 106)
        }
        FocusPane::RightDock => {
            app.view.show_right_dock
                && (app.view.hit_map.frame_width == 0 || app.view.hit_map.frame_width >= 80)
        }
    }
}

pub(crate) fn move_focus_horizontal(app: &mut App, dir: isize, now_ms: u64) {
    if app.view.fullscreen_btw || app.view.fullscreen_board {
        return;
    }
    const ORDER: [FocusPane; 3] = [
        FocusPane::LeftSessions,
        FocusPane::CenterComposer,
        FocusPane::RightDock,
    ];
    let cur_pos = ORDER
        .iter()
        .position(|&p| p == app.view.focus)
        .unwrap_or(1);
    let next = if dir < 0 {
        ORDER[..cur_pos]
            .iter()
            .rev()
            .copied()
            .find(|&p| pane_is_visible(app, p))
    } else {
        ORDER[cur_pos + 1..]
            .iter()
            .copied()
            .find(|&p| pane_is_visible(app, p))
    };
    let Some(target) = next else {
        return;
    };
    if target == FocusPane::LeftSessions {
        focus_left_sidebar(app, now_ms);
    } else {
        app.set_focus(target);
    }
}

pub(crate) fn focus_btw_dock(app: &mut App) {
    if app.view.fullscreen_board || app.view.board_only {
        return;
    }
    app.view.clear_drag_and_tooltip();
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    if app.view.hit_map.frame_width > 0 && app.view.hit_map.frame_width < 80 {
        app.view.fullscreen_btw = true;
    }
    app.set_focus(FocusPane::RightDock);
    app.view.btw_editor.enter_insert_mode();
}

pub(crate) fn open_delete_active_or_close_draft(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    if app.view.is_draft() {
        return close_active_draft(app, now_ms);
    }
    if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned()
    {
        open_confirm_delete(app, active.id, active.title, active.rev);
    }
    Vec::new()
}

pub(crate) fn exit_fullscreen_btw(app: &mut App) {
    app.view.clear_drag_and_tooltip();
    app.view.fullscreen_btw = false;
    if app.view.focus == FocusPane::RightDock && !pane_is_visible(app, FocusPane::RightDock) {
        app.set_focus(FocusPane::CenterComposer);
    }
}

pub(crate) fn toggle_btw_dock(app: &mut App) {
    if app.view.fullscreen_board || app.view.board_only {
        return;
    }
    app.view.clear_drag_and_tooltip();
    if app.view.fullscreen_btw {
        app.view.fullscreen_btw = false;
        app.view.right_dock_mode = RightDockMode::Margin;
        app.set_focus(FocusPane::CenterComposer);
        return;
    }
    let btw_visible =
        pane_is_visible(app, FocusPane::RightDock) && app.view.right_dock_mode == RightDockMode::Btw;
    if !btw_visible || app.view.focus != FocusPane::RightDock {
        focus_btw_dock(app);
        return;
    }
    app.view.right_dock_mode = RightDockMode::Margin;
    app.set_focus(FocusPane::CenterComposer);
}

pub(crate) fn toggle_detail(app: &mut App, key: &str, default_open: bool) {
    let next = !app.is_detail_open(key, default_open);
    app.view.details_overrides.insert(key.to_string(), next);
}

pub(crate) fn sync_frozen_slots(app: &mut App, now_ms: u64) {
    let ordered = crate::queries::sessions::triage_ordered_active_ids(&app.replica, &app.view);
    app.view
        .frozen_slots
        .sync_from_sessions(&app.replica.sessions, ordered, now_ms);
    clamp_left_cursor(app, now_ms);
}

pub(crate) fn force_refresh_frozen_slots(app: &mut App, now_ms: u64) {
    let ordered = crate::queries::sessions::triage_ordered_active_ids(&app.replica, &app.view);
    app.view
        .frozen_slots
        .force_refresh(&app.replica.sessions, ordered);
    app.view.frozen_slots.freeze(now_ms);
    clamp_left_cursor(app, now_ms);
}

pub(crate) fn flush_expired_freezes(app: &mut App, now_ms: u64) {
    let ordered = crate::queries::sessions::triage_ordered_active_ids(&app.replica, &app.view);
    app.view
        .frozen_slots
        .flush_if_expired(&app.replica.sessions, ordered, now_ms);
    clamp_left_cursor(app, now_ms);
    if app.modal.is_switcher()
        && !app.view.switcher.is_frozen(now_ms)
        && app.view.switcher.has_pending_updates()
    {
        app.view.switcher.flush_pending(now_ms);
    }
    if let AppModal::Usage(us) = &mut app.modal
        && let Some(started) = us.refresh_started_at_ms
        && now_ms.saturating_sub(started) >= 15_000
    {
        us.refresh_started_at_ms = None;
    }
    app.replica.prune_expired_toasts(now_ms);
    app.view.prune_expired_local_toasts(now_ms);
    app.view.sync_status_banner_timer(now_ms);
    app.view.prune_expired_status_banner(now_ms);
}

pub(crate) fn take_unsent_home_draft_if_any(app: &mut App) -> Option<(String, Vec<AttachmentPayload>)> {
    let is_home_empty = app
        .active_summary()
        .is_some_and(|s| crate::queries::sessions::is_untouched_home_session(&app.view, s))
        || app.view.draft().is_some_and(|d| {
            crate::queries::sessions::is_home_dir_for_mode(
                Path::new(&d.cwd),
                app.view.home_dir.as_deref(),
                app.view.is_remote,
            ) && !d.home_guard_approved
        });
    if !is_home_empty {
        return None;
    }
    app.view.sync_attachments_from_composer();
    if app.view.composer_editor.text.is_empty() && app.view.queued_attachments.is_empty() {
        return None;
    }
    if let Some(old_id) = app.view.viewed_session_id().cloned() {
        app.view.session_drafts.remove(&old_id);
        app.view.attachment_drafts.remove(&old_id);
        app.view.attachment_pool_drafts.remove(&old_id);
    }
    let (text, attachments) = app.view.preview_prompt_submission();
    app.view.finish_prompt_submission();
    Some((text, attachments))
}

pub(crate) fn restore_carried_draft(app: &mut App, carried: Option<(String, Vec<AttachmentPayload>)>) {
    let Some((text, atts)) = carried else {
        return;
    };
    if app.view.composer_editor.text.is_empty() {
        app.view.restore_composer_text_and_attachments(text, atts);
    } else if !atts.is_empty() {
        let _ = app.view.prepend_composer_attachments(atts);
    }
}

pub(crate) fn restore_failed_prompt(app: &mut App,
    session_id: &SessionId,
    text: String,
    attachments: Vec<AttachmentPayload>,
) {
    if !app.replica.sessions.contains_key(session_id) {
        return;
    }
    if app.view.viewed_session_id() == Some(session_id) {
        if app.view.composer_editor.text.is_empty() {
            app.view
                .restore_composer_text_and_attachments(text, attachments);
        } else if !attachments.is_empty() {
            let _ = app.view.prepend_composer_attachments(attachments);
        }
    } else {
        app.view
            .store_background_restored_draft(session_id, text, attachments, true);
    }
}

pub(crate) fn restore_failed_btw_prompt(
    app: &mut App,
    session_id: &SessionId,
    text: String,
) {
    if !app.replica.sessions.contains_key(session_id) || text.is_empty() {
        return;
    }
    if app.view.viewed_session_id() == Some(session_id) {
        app.view.btw_editor.push_undo();
        if app.view.btw_editor.text.is_empty() {
            app.view.btw_editor.set_text(text);
            app.view.btw_editor.cursor = app.view.btw_editor.text.len();
        } else {
            let cursor_pos = text.len();
            let merged = format!("{text}\n{}", app.view.btw_editor.text);
            app.view.btw_editor.set_text(merged);
            app.view.btw_editor.cursor = cursor_pos;
        }
        app.view.btw_editor.history_idx = None;
        app.view.btw_editor.enter_insert_mode();
    } else {
        let cursor_pos = text.len();
        match app.view.btw_drafts.get_mut(session_id) {
            Some((existing, cursor)) if !existing.is_empty() => {
                *existing = format!("{text}\n{existing}");
                *cursor = cursor_pos;
            }
            _ => {
                app.view
                    .btw_drafts
                    .insert(session_id.clone(), (text, cursor_pos));
            }
        }
    }
}

pub(crate) fn maybe_fetch_web_chats(app: &App) -> Vec<HubCommand> {
    if app.view.is_remote {
        Vec::new()
    } else {
        vec![HubCommand::FetchWebChats]
    }
}

pub(crate) fn open_switcher(app: &mut App, seed: &str, now_ms: u64) {
    app.view.cancel_divider_drag();
    app.view.visual_select.clear();
    app.view.switcher.active_session_id = app.view.viewed_session_id().map(|id| id.0.clone());
    let all = app.replica.all_sessions_sorted();
    app.view.switcher.open_with_seed(seed, &all, now_ms);
    app.view.frozen_slots.freeze(now_ms);
    collapse_elicitation_modal(app);
    app.modal = AppModal::SessionSwitcher {
        search_mode: !seed.is_empty() && seed != "@",
        notice: None,
        entered_web_from_sessions: false,
        web_chat_target_cwd: None,
        last_click: None,
    };
}

pub(crate) fn open_new_chat_modal(app: &mut App) -> Vec<HubCommand> {
    if app.view.board_only {
        app.view.status_banner = Some("Cannot open a draft chat in board-only mode.".to_string());
        return Vec::new();
    }
    app.view.cancel_divider_drag();
    app.view.drag_selection.active = false;
    app.view.visual_select.clear();
    collapse_elicitation_modal(app);
    app.modal = AppModal::NewChat { selected_idx: 0 };
    Vec::new()
}

pub(crate) fn open_folder_picker(
    app: &mut App,
    started_in_folder_mode: bool,
    return_to_web_chat: bool,
    now_ms: u64,
) -> Vec<HubCommand> {
    open_folder_picker_with_draft_mode(
        app,
        started_in_folder_mode,
        return_to_web_chat,
        true,
        now_ms,
    )
}

pub(crate) fn initial_folder_browse_target(
    cur_cwd: &str,
    home: Option<&Path>,
    is_remote: bool,
) -> (String, Option<String>) {
    let trimmed = cur_cwd.trim();
    if trimmed.is_empty() {
        let fallback = home
            .map(|p| p.display().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/".to_string());
        return (fallback, None);
    }
    let (repo_root, _) = crate::queries::sessions::split_dot_worktree(Path::new(trimmed));
    let target = agy_protocol::wire::normalize_lexical_path(&repo_root);
    if crate::queries::sessions::is_home_dir_for_mode(&target, home, is_remote)
        || target == Path::new("/")
    {
        return (target.display().to_string(), None);
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        let select_name = target
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return (parent.display().to_string(), select_name);
    }
    (target.display().to_string(), None)
}

pub(crate) fn open_folder_picker_with_draft_mode(
    app: &mut App,
    started_in_folder_mode: bool,
    return_to_web_chat: bool,
    preserve_draft: bool,
    _now_ms: u64,
) -> Vec<HubCommand> {
    app.view.cancel_divider_drag();
    app.view.visual_select.clear();
    let cur_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
    let home = app.view.home_dir.as_deref();
    let candidates = crate::queries::sessions::fallback_folder_candidates(
        &cur_cwd,
        &app.replica.sessions,
        home,
    );
    let (start_dir, pending_select_name) =
        initial_folder_browse_target(&cur_cwd, home, app.view.is_remote);
    let browse_display_path = agy_protocol::wire::format_display_path(&start_dir, home);
    let seq = app.next_folder_browse_seq();
    collapse_elicitation_modal(app);
    app.modal = AppModal::FolderPicker(Box::new(FolderPickerState {
        tab: FolderPickerTab::Browse,
        search_mode: false,
        filtered: candidates.clone(),
        candidates,
        query: String::new(),
        selected_idx: 0,
        browse_dir: start_dir.clone(),
        browse_display_path,
        browse_loading: true,
        browse_seq: seq,
        pending_select_name,
        started_in_folder_mode,
        return_to_web_chat,
        preserve_draft,
        ..FolderPickerState::default()
    }));
    vec![
        HubCommand::BrowseFolders {
            seq,
            path: Some(start_dir),
            show_hidden: false,
            preview: None,
            preview_only: false,
        },
        HubCommand::FetchFolders {
            query: None,
            cwd: Some(cur_cwd),
        },
    ]
}

pub(crate) fn find_draft_model<'a>(
    models: &'a [ModelEntry],
    model_id: Option<&str>,
) -> Option<&'a ModelEntry> {
    if let Some(mid) = model_id
        && let Some(m) = models
            .iter()
            .find(|m| m.canonical_key() == mid || m.id == mid)
    {
        return Some(m);
    }
    models.first()
}

pub(crate) fn open_model_picker(app: &mut App) {
    app.view.cancel_divider_drag();
    app.view.visual_select.clear();
    let mut mp = ModelPickerState::default();
    let active_target = app
        .active_summary()
        .map(|a| {
            (
                Some(a.desired_effort),
                Some(format!("{}/{}", a.effective_provider_slug(), a.model_id)),
                Some(a.model_id.clone()),
            )
        })
        .or_else(|| {
            app.view
                .draft()
                .map(|d| (d.desired_effort, d.model_id.clone(), d.model_id.clone()))
        });
    if let Some((desired_opt, canonical_opt, raw_id_opt)) = active_target {
        if let Some(desired) = desired_opt {
            mp.preview_effort = desired;
        }
        if let Some(active_canonical) = canonical_opt {
            let rows =
                crate::queries::catalog::visible_models_with(&app.replica, &app.view, "", false);
            if let Some(idx) = rows
                .iter()
                .position(|r| {
                    matches!(r, PickerRow::Model { model, .. } if model.canonical_key() == active_canonical)
                })
                .or_else(|| {
                    raw_id_opt.as_deref().and_then(|raw_id| {
                        rows.iter().position(|r| {
                            matches!(r, PickerRow::Model { model, .. } if model.id == raw_id || model.canonical_key() == raw_id)
                        })
                    })
                })
            {
                mp.selected_idx = idx;
            }
        }
    }
    collapse_elicitation_modal(app);
    app.modal = AppModal::ModelPicker(mp);
}

pub(crate) fn usage_navigable_row_count(
    replica: &crate::state::replica::ReplicaStore,
    view: &crate::state::view::ClientViewState,
) -> usize {
    let ctx_row = usize::from(crate::queries::sessions::active_summary(replica, view).is_some());
    let bucket_rows: usize = replica.quota.groups.iter().map(|g| g.buckets.len()).sum();
    (ctx_row + bucket_rows).max(1)
}

pub(crate) fn open_usage_modal(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    app.view.cancel_divider_drag();
    app.view.drag_selection.active = false;
    app.view.visual_select.clear();
    let needs_refresh = app.replica.quota.fetched_at_ms == 0;
    collapse_elicitation_modal(app);
    app.modal = AppModal::Usage(UsageModalState {
        cursor_idx: 0,
        refresh_started_at_ms: needs_refresh.then_some(now_ms),
    });
    if needs_refresh {
        vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
    } else {
        Vec::new()
    }
}

pub(crate) fn open_triage_editor(app: &mut App, session_id: SessionId) {
    open_triage_editor_with_field(app, session_id, TriageEditorField::Parked);
}

pub(crate) fn open_triage_editor_with_field(app: &mut App,
    session_id: SessionId,
    active_field: TriageEditorField,
) {
    app.last_triage_editor_focus = None;
    let Some(summary) = app
        .replica
        .sessions
        .get(&session_id)
        .filter(|s| s.lifecycle.is_active())
        .cloned()
    else {
        return;
    };
    app.view.cancel_divider_drag();
    let candidates = crate::queries::sessions::triage_editor_candidates(&app.replica, &session_id, &summary.triage.waiting_on);
    let cluster_editor =
        TextEditor::with_text(summary.triage.cluster.clone().unwrap_or_default());
    collapse_elicitation_modal(app);
    app.modal = AppModal::TriageEditor(TriageEditorState {
        session_id,
        expected_triage_rev: summary.triage.rev,
        parked: summary.lifecycle.is_parked(),
        cluster_editor,
        waiting_on: summary.triage.waiting_on.clone(),
        candidate_sessions: candidates,
        waiting_cursor_idx: 0,
        active_field,
        error_notice: None,
    });
}

pub(crate) fn clear_triage_editor_focus(app: &mut App, session_id: &SessionId) {
    if app
        .last_triage_editor_focus
        .as_ref()
        .is_some_and(|(id, _, _)| id == session_id)
    {
        app.last_triage_editor_focus = None;
    }
}

pub(crate) fn open_elicitation_modal(app: &mut App, req: &agy_protocol::session::ElicitationRequest) {
    app.view.cancel_divider_drag();
    if let Some(draft) = app.view.collapsed_elicitations.remove(&req.request_id) {
        app.modal = AppModal::Elicitation {
            request_id: req.request_id.clone(),
            field_idx: draft.field_idx,
            values: draft.values,
            text_editor: draft.text_editor,
            ui: draft.ui,
        };
        return;
    }
    let mut values = BTreeMap::new();
    for field in &req.fields {
        match &field.kind {
            ElicitFieldKind::Enum { multi: true, .. } => {
                values.insert(field.name.clone(), serde_json::Value::Array(Vec::new()));
            }
            ElicitFieldKind::Text { .. } => {
                values.insert(
                    field.name.clone(),
                    serde_json::Value::String(String::new()),
                );
            }
            ElicitFieldKind::Boolean | ElicitFieldKind::Enum { multi: false, .. } | ElicitFieldKind::Number => {}
        }
    }
    let steps = crate::ui::question_dock::build_elicit_steps(&req.fields);
    let field_idx = steps.first().map(|s| s.field_idx()).unwrap_or(0);
    let mut text_editor = TextEditor::new();
    if let Some(first_field) = req.fields.get(field_idx)
        && matches!(
            first_field.kind,
            ElicitFieldKind::Text { .. } | ElicitFieldKind::Number
        )
        && let Some(serde_json::Value::String(s)) = values.get(&first_field.name)
    {
        text_editor.set_text(s.clone());
    }
    app.modal = AppModal::Elicitation {
        request_id: req.request_id.clone(),
        field_idx,
        values,
        text_editor,
        ui: crate::state::modal::ElicitationUiState::default(),
    };
}

pub(crate) fn collapse_elicitation_modal(app: &mut App) {
    crate::input::modals::commit_current_elicitation_editor(app);
    let AppModal::Elicitation {
        request_id,
        field_idx,
        values,
        text_editor,
        ui,
    } = std::mem::replace(&mut app.modal, AppModal::None)
    else {
        return;
    };
    app.view.collapsed_elicitations.insert(
        request_id,
        crate::state::modal::ElicitationDraft {
            field_idx,
            values,
            text_editor,
            ui,
        },
    );
}

pub(crate) fn expand_elicitation_modal(app: &mut App, req: &agy_protocol::session::ElicitationRequest) {
    open_elicitation_modal(app, req);
}

pub(crate) fn open_rename_modal(app: &mut App, session_id: SessionId, current_title: String) {
    collapse_elicitation_modal(app);
    app.view.cancel_divider_drag();
    app.modal = AppModal::Rename {
        session_id,
        editor: TextEditor::with_text(current_title),
    };
}

pub(crate) fn open_confirm_delete(app: &mut App, session_id: SessionId, title: String, rev: u64) {
    collapse_elicitation_modal(app);
    app.view.cancel_divider_drag();
    app.modal = AppModal::ConfirmDelete {
        targets: vec![(session_id, title, rev)],
    };
}

pub(crate) fn open_confirm_delete_many(app: &mut App, targets: Vec<(SessionId, String, u64)>) {
    if targets.is_empty() {
        return;
    }
    collapse_elicitation_modal(app);
    app.view.cancel_divider_drag();
    app.modal = AppModal::ConfirmDelete { targets };
}

pub(crate) fn explicit_close_targets(_app: &App, targets: Vec<SessionSummaryLite>) -> Vec<HubCommand> {
    let mut cmds = Vec::new();
    for s in targets {
        if crate::queries::sessions::is_blank_untitled(&s) {
            cmds.push(HubCommand::DeleteSessionCas {
                session_id: s.id,
                expected_rev: Some(s.rev),
                only_if_empty: true,
            });
        } else {
            cmds.push(HubCommand::ArchiveSession(s.id));
        }
    }
    cmds
}

pub(crate) fn build_draft_session(
    app: &App,
    cwd: String,
    auto_worktree_slug: Option<String>,
) -> DraftSession {
    let (model_id, desired_effort, mode) =
        if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view) {
            let eff = crate::queries::catalog::session_supports_reasoning(&app.replica, active)
                .then_some(active.desired_effort);
            let canonical = format!("{}/{}", active.effective_provider_slug(), active.model_id);
            (Some(canonical), eff, PermissionMode::Default)
        } else if let Some(d) = app.view.draft() {
            (d.model_id.clone(), d.desired_effort, d.mode)
        } else if let Some(first_model) = app.replica.models.first() {
            let eff = crate::queries::catalog::resolve_preview_effort(
                &app.view.model_efforts,
                first_model,
                EffortLevel::Medium,
            );
            (Some(first_model.canonical_key()), eff, PermissionMode::Default)
        } else {
            (None, None, PermissionMode::Default)
        };
    DraftSession {
        cwd,
        auto_worktree_slug,
        model_id,
        desired_effort,
        mode,
        poteto_mode: false,
        home_guard_approved: false,
        submission_id: None,
    }
}

pub(crate) fn open_draft_session_in_cwd(
    app: &mut App,
    cwd: String,
    auto_worktree_slug: Option<String>,
    preserve_composer_if_draft: bool,
) -> Vec<HubCommand> {
    open_draft_session_in_cwd_approved(
        app,
        cwd,
        auto_worktree_slug,
        preserve_composer_if_draft,
        false,
    )
}

pub(crate) fn open_draft_session_in_cwd_approved(
    app: &mut App,
    cwd: String,
    auto_worktree_slug: Option<String>,
    preserve_composer_if_draft: bool,
    approve_home_guard: bool,
) -> Vec<HubCommand> {
    if app.view.board_only {
        app.view.status_banner = Some("Cannot open a draft chat in board-only mode.".to_string());
        return Vec::new();
    }
    app.replica.cancel_hydration();
    app.view.fullscreen_board = false;
    collapse_elicitation_modal(app);
    app.modal = AppModal::None;
    app.view.status_banner = None;
    if preserve_composer_if_draft && let ViewedChat::Draft(ref mut existing) = app.view.viewed_chat {
        if existing.cwd != cwd {
            existing.home_guard_approved = approve_home_guard;
        } else if approve_home_guard {
            existing.home_guard_approved = true;
        }
        existing.cwd = cwd;
        existing.auto_worktree_slug = auto_worktree_slug;
        existing.submission_id = None;
        app.set_focus(FocusPane::CenterComposer);
        app.view.composer_editor.enter_insert_mode();
        return Vec::new();
    }

    let mut draft = build_draft_session(app, cwd, auto_worktree_slug);
    draft.home_guard_approved = approve_home_guard;
    let carried = if preserve_composer_if_draft {
        take_unsent_home_draft_if_any(app)
    } else {
        None
    };
    app.view.open_draft_chat(draft, false);
    restore_carried_draft(app, carried);
    app.set_focus(FocusPane::CenterComposer);
    app.view.composer_editor.enter_insert_mode();
    Vec::new()
}

pub(crate) fn close_active_draft(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let target = app
        .view
        .last_viewed_session_id
        .as_ref()
        .filter(|id| {
            app.replica
                .sessions
                .get(*id)
                .is_some_and(|s| s.lifecycle.is_active())
        })
        .cloned()
        .or_else(|| {
            app.replica
                .active_sessions_sorted()
                .first()
                .map(|s| s.id.clone())
        });
    if let Some(tid) = target {
        return crate::reduce::server::select_viewed_session(app, &tid, now_ms);
    }
    app.view.composer_editor.clear();
    app.view.composer_editor.enter_insert_mode();
    app.view.btw_editor.clear();
    app.view.reset_composer_attachments();
    if let Some(d) = app.view.draft_mut() {
        d.home_guard_approved = false;
        d.submission_id = None;
    }
    Vec::new()
}

pub(crate) fn submit_draft_prompt(
    app: &mut App,
    text: String,
    delivery: PromptDelivery,
    attachments: Vec<AttachmentPayload>,
    clear_composer_on_send: bool,
    now_ms: u64,
) -> Vec<HubCommand> {
    let Some(draft_check) = app.view.draft().cloned() else {
        return Vec::new();
    };
    if draft_check.is_submitting() {
        if !clear_composer_on_send {
            if app.view.composer_editor.text.is_empty() {
                app.view
                    .restore_composer_text_and_attachments(text, attachments);
            } else if !attachments.is_empty() {
                let _ = app.view.prepend_composer_attachments(attachments);
            }
        }
        app.view.set_status_banner("Starting chat...", now_ms);
        return Vec::new();
    }
    if !text.starts_with('/')
        && !text.starts_with('!')
        && crate::queries::sessions::is_home_dir_for_mode(
            Path::new(&draft_check.cwd),
            app.view.home_dir.as_deref(),
            app.view.is_remote,
        )
        && !draft_check.home_guard_approved
    {
        if !clear_composer_on_send {
            if app.view.composer_editor.text.is_empty() {
                app.view
                    .restore_composer_text_and_attachments(text, attachments);
            } else if !attachments.is_empty() {
                let _ = app.view.prepend_composer_attachments(attachments);
            }
        }
        collapse_elicitation_modal(app);
        app.modal = AppModal::HomeDirGuard { selected_idx: 0 };
        return Vec::new();
    }
    let final_attachments = if clear_composer_on_send {
        let atts = app.view.preview_prompt_submission().1;
        app.view.finish_prompt_submission();
        atts
    } else {
        attachments
    };
    app.view.scroll_offset_from_bottom = 0;
    let client_msg_id = app.next_client_msg_id(now_ms);
    let sub_id = app.next_draft_submission_id();
    let mut draft_snapshot = draft_check;
    draft_snapshot.submission_id = Some(sub_id);
    if let Some(d) = app.view.draft_mut() {
        d.submission_id = Some(sub_id);
    }
    vec![HubCommand::CreateSessionAndSend {
        req: Box::new(CreateSessionRequest {
            cwd: draft_snapshot.cwd.clone(),
            title: None,
            auto_worktree_slug: draft_snapshot.auto_worktree_slug.clone(),
            parent_id: None,
            model_id: draft_snapshot.model_id.clone(),
            organizer_triage: false,
            desired_effort: draft_snapshot.desired_effort,
            mode: Some(draft_snapshot.mode),
            poteto_mode: draft_snapshot.poteto_mode,
            initial_prompt: Some(SendPromptRequest {
                client_msg_id,
                text,
                delivery,
                attachments: final_attachments,
            }),
        }),
        draft_snapshot: Box::new(draft_snapshot),
    }]
}

pub(crate) fn complete_draft_submission(
    app: &mut App,
    summary: SessionSummaryLite,
    submission_id: Option<u64>,
    home_guard_approved: bool,
    now_ms: u64,
) {
    let sid = summary.id.clone();
    app.replica.update_summary(summary);
    if home_guard_approved {
        app.view.home_guard_approved_sessions.insert(sid.clone());
    }
    let matches_active_draft = submission_id.is_some()
        && matches!(app.view.viewed_chat, ViewedChat::Draft(ref d) if d.submission_id == submission_id);
    if matches_active_draft {
        app.view.viewed_chat = ViewedChat::Session(sid.clone());
        app.view.last_viewed_session_id = Some(sid.clone());
        app.view.switcher.active_session_id = Some(sid.0.clone());
        if app
            .replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.summary.id != sid)
        {
            app.replica.active_detail = None;
            app.replica.live_thinking_msg_id = None;
        }
        app.replica.begin_hydration(sid);
    }
    sync_frozen_slots(app, now_ms);
}

pub(crate) fn restore_failed_draft_send(
    app: &mut App,
    mut draft_snapshot: DraftSession,
    text: String,
    attachments: Vec<AttachmentPayload>,
) {
    let matches_active_draft = draft_snapshot.submission_id.is_some()
        && matches!(
            app.view.viewed_chat,
            ViewedChat::Draft(ref d) if d.submission_id == draft_snapshot.submission_id
        );
    if !matches_active_draft {
        // User already moved to another session or started a newer draft; never clobber it.
        return;
    }
    draft_snapshot.submission_id = None;
    app.view.viewed_chat = ViewedChat::Draft(draft_snapshot);
    if app.view.composer_editor.text.is_empty() {
        app.view
            .restore_composer_text_and_attachments(text, attachments);
    } else if !attachments.is_empty() {
        let _ = app.view.prepend_composer_attachments(attachments);
    }
    app.set_focus(FocusPane::CenterComposer);
}

pub(crate) fn apply_draft_model_selection(
    app: &mut App,
    model: &ModelEntry,
    preview_effort: EffortLevel,
) {
    let eff = crate::queries::catalog::preview_effort_opt(&app.view, model, preview_effort);
    let key = model.canonical_key();
    if let Some(d) = app.view.draft_mut() {
        d.model_id = Some(key);
        d.desired_effort = eff;
    }
}

pub(crate) fn scroll_by(app: &mut App, delta: isize, col: u16, row: u16) {
    app.view.pending_link_click = None;
    app.view.hovered_link = None;
    if let AppModal::ModelPicker(ref mp) = app.modal {
        let on_provs = mp.config_mode && mp.config_tab == PickerConfigTab::Providers;
        let len = if on_provs {
            crate::queries::catalog::visible_providers(&app.replica, &app.view, &app.modal).len()
        } else {
            crate::queries::catalog::visible_models(&app.replica, &app.view, &app.modal).len()
        };
        if len > 0
            && let AppModal::ModelPicker(ref mut mp_mut) = app.modal
        {
            if on_provs {
                mp_mut.provider_cursor_idx = (mp_mut.provider_cursor_idx as isize + delta)
                    .clamp(0, (len - 1) as isize)
                    as usize;
            } else {
                mp_mut.selected_idx = (mp_mut.selected_idx as isize + delta)
                    .clamp(0, (len - 1) as isize)
                    as usize;
            }
        }
        return;
    }
    if let AppModal::Used { cursor_idx, .. } = app.modal {
        let len = crate::queries::used::active_used_items(&app.replica, &app.view, cursor_idx).len();
        if len > 0
            && let AppModal::Used {
                ref mut item_cursor_idx,
                ..
            } = app.modal
        {
            *item_cursor_idx =
                (*item_cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        }
        return;
    }
    if matches!(app.modal, AppModal::Usage(_)) {
        let len = usage_navigable_row_count(&app.replica, &app.view);
        if len > 0
            && let AppModal::Usage(ref mut us) = app.modal
        {
            us.cursor_idx = (us.cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        }
        return;
    }

    match &mut app.modal {
        AppModal::NewChat { selected_idx } => {
            let step = delta.signum();
            *selected_idx = (*selected_idx as isize + step).clamp(0, 2) as usize;
        }
        AppModal::FolderPicker(fp) => {
            if fp.tab == FolderPickerTab::Browse {
                let len = crate::input::modals::visible_browse_entries(fp).len();
                if len > 0 {
                    fp.browse_selected_idx = (fp.browse_selected_idx as isize + delta)
                        .clamp(0, (len - 1) as isize)
                        as usize;
                }
            } else {
                let len = fp.filtered.len();
                if len > 0 {
                    fp.selected_idx =
                        (fp.selected_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                }
            }
        }
        AppModal::SessionSwitcher { .. } => {
            let len = crate::queries::sessions::build_switcher_items(&app.replica, &app.view).len();
            if len > 0 {
                app.view.switcher.selected_idx = (app.view.switcher.selected_idx as isize
                    + delta)
                    .clamp(0, (len - 1) as isize)
                    as usize;
            }
        }
        AppModal::Topics { cursor_idx } => {
            let len = app
                .replica
                .active_detail
                .as_ref()
                .filter(|d| Some(&d.summary.id) == app.view.viewed_session_id())
                .map(|d| d.full_margin.topics.len())
                .unwrap_or(0);
            if len > 0 {
                *cursor_idx =
                    (*cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
        }
        AppModal::ToastInbox {
            selected_idx,
            action_idx,
        } => {
            let len = app.replica.toast_inbox.len();
            if len > 0 {
                *selected_idx =
                    (*selected_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                *action_idx = 0;
            }
        }
        AppModal::SavedAcpSessions {
            entries,
            cursor_idx,
        } => {
            let len = entries.len();
            if len > 0 {
                *cursor_idx =
                    (*cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
        }
        AppModal::TrashSessions {
            entries,
            cursor_idx,
            confirm_empty: false,
        } => {
            let len = entries.len();
            if len > 0 {
                *cursor_idx =
                    (*cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
        }
        AppModal::Elicitation {
            request_id,
            values,
            ui,
            ..
        } if app
            .view
            .hit_map
            .elicitation_dock_rect
            .is_some_and(|r| crate::input::mouse::rect_contains(r, col, row)) =>
        {
            let dock_rect = app.view.hit_map.elicitation_dock_rect.unwrap();
            let th = crate::theme::ThemeStyles::from_palette(
                crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
            );
            let max_s = crate::ui::question_dock::dock_max_scroll(
                &app.replica,
                request_id,
                values,
                ui,
                dock_rect,
                &th,
            );
            ui.follow_focus = false;
            if delta < 0 {
                ui.list_scroll = ui.list_scroll.min(max_s).saturating_sub(delta.unsigned_abs());
            } else {
                ui.list_scroll = ui
                    .list_scroll
                    .saturating_add(delta.unsigned_abs())
                    .min(max_s);
            }
        }
        _ => {
            app.view.copy_tooltip = None;
            let over_left = crate::input::mouse::rect_contains(app.view.hit_map.pane_rects[0], col, row);
            let over_right = crate::input::mouse::rect_contains(app.view.hit_map.pane_rects[2], col, row);
            if app.view.fullscreen_btw
                || (over_right && app.view.right_dock_mode == RightDockMode::Btw)
            {
                if delta < 0 {
                    let next = app.view.btw_scroll.saturating_add(delta.unsigned_abs());
                    app.view.btw_scroll = match app.view.last_btw_max_scroll {
                        Some(max) => next.min(max),
                        None => next,
                    };
                } else {
                    app.view.btw_scroll = app.view.btw_scroll.saturating_sub(delta as usize);
                }
            } else if over_left {
                if delta < 0 {
                    app.view.left_scroll =
                        app.view.left_scroll.saturating_sub(delta.unsigned_abs());
                } else {
                    let next = app.view.left_scroll.saturating_add(delta as usize);
                    app.view.left_scroll = match app.view.last_left_max_scroll {
                        Some(max) => next.min(max),
                        None => next,
                    };
                }
            } else if over_right {
                let (target, max_opt) = match app.view.right_dock_mode {
                    RightDockMode::History => (
                        &mut app.view.history_scroll,
                        app.view.last_history_max_scroll,
                    ),
                    RightDockMode::Margin | RightDockMode::Btw => (
                        &mut app.view.margin_scroll,
                        app.view.last_margin_max_scroll,
                    ),
                };
                if delta < 0 {
                    *target = target.saturating_sub(delta.unsigned_abs());
                } else {
                    let next = target.saturating_add(delta as usize);
                    *target = match max_opt {
                        Some(max) => next.min(max),
                        None => next,
                    };
                }
            } else if delta < 0 {
                app.view.history_pinned_msg_id = None;
                app.view.scroll_offset_from_bottom = app
                    .view
                    .scroll_offset_from_bottom
                    .saturating_add(delta.unsigned_abs());
            } else {
                app.view.history_pinned_msg_id = None;
                app.view.scroll_offset_from_bottom = app
                    .view
                    .scroll_offset_from_bottom
                    .saturating_sub(delta as usize);
            }
        }
    }
}

pub(crate) fn toggle_model_visibility_in_config(app: &mut App, model: &ModelEntry) {
    let was_hidden = crate::queries::catalog::is_model_explicitly_hidden(&app.view, model);
    let was_provider_hidden = crate::queries::catalog::is_model_provider_hidden(&app.view, model);
    if was_hidden {
        app.view
            .ui_config
            .model_effort
            .hidden_models
            .retain(|k| !crate::queries::catalog::model_matches_token(model, k));
    } else if was_provider_hidden && !crate::queries::catalog::is_model_explicitly_shown(&app.view, model) {
        app.view
            .ui_config
            .model_effort
            .shown_models
            .push(model.canonical_key());
    } else if was_provider_hidden && crate::queries::catalog::is_model_explicitly_shown(&app.view, model) {
        app.view
            .ui_config
            .model_effort
            .shown_models
            .retain(|k| !crate::queries::catalog::model_matches_token(model, k));
    } else {
        app.view
            .ui_config
            .model_effort
            .shown_models
            .retain(|k| !crate::queries::catalog::model_matches_token(model, k));
        app.view
            .ui_config
            .model_effort
            .hidden_models
            .push(model.canonical_key());
    }
}

pub(crate) fn toggle_provider_visibility_in_config(app: &mut App, slug: &str) {
    if crate::queries::catalog::is_provider_hidden(&app.replica, &app.view, slug) {
        app.view
            .ui_config
            .model_effort
            .hidden_providers
            .retain(|p| !p.eq_ignore_ascii_case(slug));
        if let Some(ref mut enabled) = app.view.ui_config.model_effort.enabled_providers
            && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
        {
            enabled.push(slug.to_string());
        }
    } else {
        app.view
            .ui_config
            .model_effort
            .hidden_providers
            .push(slug.to_string());
    }
}

pub(crate) fn reorder_models_in_picker(app: &mut App,
    rows: &[PickerRow],
    idx: usize,
    delta: isize,
) -> Vec<HubCommand> {
    let Some(PickerRow::Model { model, .. }) = rows.get(idx) else {
        return Vec::new();
    };
    let slug = model.provider_slug().to_string();
    let config_mode = matches!(
        app.modal,
        AppModal::ModelPicker(ModelPickerState {
            config_mode: true,
            ..
        })
    );
    let groups = group_models_by_provider(
        &app.replica.models,
        &app.view.ui_config.model_effort,
        config_mode,
    );
    let prov_keys: Vec<String> = groups
        .into_iter()
        .find(|g| g.provider.eq_ignore_ascii_case(&slug))
        .map(|g| g.models.into_iter().map(|m| m.canonical_key()).collect())
        .unwrap_or_default();

    let targets: Vec<String> = if config_mode && app.view.visual_select.is_active() {
        let row_keys: Vec<String> = rows
            .iter()
            .map(|r| {
                let PickerRow::Model { model: m, .. } = r;
                m.canonical_key()
            })
            .collect();
        let mut sel: Vec<String> = app
            .view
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
    let order = app
        .view
        .ui_config
        .model_effort
        .model_order
        .get_or_insert_with(Vec::new);
    for m in &app.replica.models {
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
        if let Some(new_idx) = crate::queries::catalog::visible_models(&app.replica, &app.view, &app.modal).iter().position(|r| {
            matches!(r, PickerRow::Model { model: m, .. } if m.canonical_key() == cursor_key)
        }) && let AppModal::ModelPicker(ref mut mp) = app.modal
        {
            mp.selected_idx = new_idx;
        }
        return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
    }
    Vec::new()
}

pub(crate) fn cycle_session(app: &mut App, delta: isize, now_ms: u64) -> Vec<HubCommand> {
    let live: Vec<SessionId> = app
        .sidebar_sessions(now_ms)
        .into_iter()
        .filter(|s| s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id))
        .map(|s| s.id.clone())
        .collect();
    if live.is_empty() {
        return Vec::new();
    }
    let cur_idx = app
        .view
        .viewed_session_id()
        .and_then(|id| live.iter().position(|x| x == id))
        .unwrap_or(0);
    let next_idx = if app.view.is_draft() {
        if delta >= 0 { 0 } else { live.len() - 1 }
    } else {
        (cur_idx as isize + delta).rem_euclid(live.len() as isize) as usize
    };
    let target = live[next_idx].clone();
    crate::reduce::server::select_viewed_session(app, &target, now_ms)
}

pub(crate) fn cycle_model(app: &mut App, delta: isize) -> Vec<HubCommand> {
    let active_opt = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned();
    let cur_model_id = active_opt
        .as_ref()
        .map(|a| a.model_id.clone())
        .or_else(|| app.view.draft().and_then(|d| d.model_id.clone()));
    let Some(cur_model_id) = cur_model_id else {
        if let Some(d) = app.view.draft()
            && !app.replica.models.is_empty()
        {
            let pick = if delta < 0 {
                app.replica.models.len() - 1
            } else {
                1 % app.replica.models.len()
            };
            let chosen = app.replica.models[pick].clone();
            let prev = d.desired_effort.unwrap_or(EffortLevel::Medium);
            apply_draft_model_selection(app, &chosen, prev);
        }
        return Vec::new();
    };
    let mut candidates: Vec<ModelEntry> = app
        .visible_models_with("", false)
        .into_iter()
        .filter_map(|row| match row {
            PickerRow::Model { model, .. }
                if !model.leaving_soon
                    || model.id == cur_model_id
                    || model.canonical_key() == cur_model_id =>
            {
                Some(model)
            }
            _ => None,
        })
        .collect();
    if !candidates
        .iter()
        .any(|m| m.id == cur_model_id || m.canonical_key() == cur_model_id)
        && let Some(cur_model) = app
            .replica
            .models
            .iter()
            .find(|m| m.id == cur_model_id || m.canonical_key() == cur_model_id)
    {
        candidates.insert(0, cur_model.clone());
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let cur = candidates
        .iter()
        .position(|m| m.id == cur_model_id || m.canonical_key() == cur_model_id)
        .unwrap_or(0);
    let next = (cur as isize + delta).rem_euclid(candidates.len() as isize) as usize;
    let chosen = candidates[next].clone();
    if let Some(active) = active_opt {
        vec![HubCommand::PatchModel {
            session_id: active.id,
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: Some(chosen.canonical_key()),
                desired_effort: None,
                mode: None,
                locked: None,
                force_interrupt_expected_seq: None,
                poteto_mode: None,
            },
        }]
    } else if let Some(d) = app.view.draft() {
        let prev = d.desired_effort.unwrap_or(EffortLevel::Medium);
        apply_draft_model_selection(app, &chosen, prev);
        Vec::new()
    } else {
        Vec::new()
    }
}

pub(crate) fn cycle_active_effort(app: &mut App) -> Vec<HubCommand> {
    if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() {
        if !crate::queries::catalog::session_supports_reasoning(&app.replica, &active) {
            app.view.status_banner = Some(format!(
                "{} does not support reasoning effort.",
                active.model_name
            ));
            return Vec::new();
        }
        let Some(supported) = crate::queries::catalog::active_model_entry(&app.replica, &active)
            .map(|m| m.supported_efforts.as_slice())
            .filter(|s| !s.is_empty())
        else {
            app.view.status_banner = Some(format!(
                "Reasoning effort levels unavailable for {}.",
                active.model_name
            ));
            return Vec::new();
        };
        let idx = supported
            .iter()
            .position(|e| *e == active.desired_effort)
            .unwrap_or(0);
        let next = supported[(idx + 1) % supported.len()];
        return vec![HubCommand::PatchModel {
            session_id: active.id,
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: None,
                desired_effort: Some(next),
                mode: None,
                locked: None,
                force_interrupt_expected_seq: None,
                poteto_mode: None,
            },
        }];
    }
    if let Some(draft) = app.view.draft().cloned() {
        let Some(model) = find_draft_model(&app.replica.models, draft.model_id.as_deref()).cloned()
        else {
            return Vec::new();
        };
        if !crate::queries::catalog::model_supports_reasoning(&model) {
            app.view.status_banner = Some(format!(
                "{} does not support reasoning effort.",
                model.name
            ));
            return Vec::new();
        }
        if model.supported_efforts.is_empty() {
            app.view.status_banner = Some(format!(
                "Reasoning effort levels unavailable for {}.",
                model.name
            ));
            return Vec::new();
        }
        let cur = draft.desired_effort.unwrap_or(EffortLevel::Medium);
        let idx = model
            .supported_efforts
            .iter()
            .position(|e| *e == cur)
            .unwrap_or(0);
        let next = model.supported_efforts[(idx + 1) % model.supported_efforts.len()];
        app.view.model_efforts.insert(model.canonical_key(), next);
        if let Some(d) = app.view.draft_mut() {
            d.desired_effort = Some(next);
        }
    }
    Vec::new()
}

pub(crate) fn cycle_active_mode(app: &mut App) -> Vec<HubCommand> {
    if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view) {
        let next: PermissionMode = active.mode.cycle_next();
        return vec![HubCommand::PatchModel {
            session_id: active.id.clone(),
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: None,
                desired_effort: None,
                mode: Some(next),
                locked: None,
                force_interrupt_expected_seq: None,
                poteto_mode: None,
            },
        }];
    }
    if let Some(d) = app.view.draft_mut() {
        d.mode = d.mode.cycle_next();
    }
    Vec::new()
}

pub(crate) fn trigger_newest_undo(app: &App) -> Vec<HubCommand> {
    let newest = app
        .replica
        .active_toasts
        .iter()
        .filter(|t| !t.resolved && t.actions.iter().any(|a| a.undo_token.is_some()))
        .max_by_key(|t| (t.updated_at_ms, t.id.as_str()));
    if let Some(toast) = newest
        && let Some(act) = toast.actions.iter().find(|a| a.undo_token.is_some())
    {
        return vec![HubCommand::ReplyToastAction {
            toast_id: toast.id.clone(),
            req: ActionReplyRequest {
                action_id: act.id.clone(),
                undo_token: act.undo_token.clone(),
            },
        }];
    }
    Vec::new()
}

pub(crate) fn cancel_active_session_turn(app: &mut App) -> Vec<HubCommand> {
    let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned()
    else {
        let msg = if app.view.is_draft() {
            "No running task to stop."
        } else {
            "Error: No active session. Press Alt+N or type /new."
        };
        app.view.status_banner = Some(msg.to_string());
        return Vec::new();
    };
    let is_cancellable = matches!(
        active.phase,
        SessionPhase::Working | SessionPhase::WaitingInput
    ) || !active.queued_prompts.is_empty()
        || active.quota_resume_at_ms.is_some();
    if is_cancellable {
        app.view.status_banner = Some("Stopping task...".to_string());
        vec![HubCommand::CancelTurn(active.id)]
    } else {
        app.view.status_banner = Some("No running task to stop.".to_string());
        Vec::new()
    }
}

pub(crate) fn cancel_active_task(app: &mut App) -> Vec<HubCommand> {
    let in_btw = app.view.fullscreen_btw
        || (app.view.focus == FocusPane::RightDock
            && app.view.right_dock_mode == RightDockMode::Btw);
    if in_btw
        && let Some(sid) = app.view.viewed_session_id().cloned()
        && let Some(active_tab) =
            crate::queries::sessions::resolved_active_btw_tab_id(&app.replica, &sid)
        && let Some(detail) = app
            .replica
            .active_detail
            .as_ref()
            .filter(|d| d.summary.id == sid)
        && detail
            .btw_tabs
            .iter()
            .find(|t| t.id == active_tab)
            .is_some_and(|t| t.working)
    {
        app.view.status_banner = Some("Stopping /btw...".to_string());
        return vec![HubCommand::BtwAction {
            session_id: sid,
            req: BtwActionRequest::AbortTab { tab_id: active_tab },
        }];
    }
    cancel_active_session_turn(app)
}

pub(crate) fn revert_active_turn(app: &mut App) -> Vec<HubCommand> {
    let Some(sid) = app.view.viewed_session_id().cloned() else {
        let msg = if app.view.is_draft() {
            "Send a message first to undo."
        } else {
            "Error: No active session. Press Alt+N or type /new."
        };
        app.view.status_banner = Some(msg.to_string());
        return Vec::new();
    };
    vec![HubCommand::RevertTurn(sid)]
}

pub(crate) fn redo_active_turn(app: &mut App) -> Vec<HubCommand> {
    let Some(sid) = app.view.viewed_session_id().cloned() else {
        let msg = if app.view.is_draft() {
            "Send a message first to redo."
        } else {
            "Error: No active session. Press Alt+N or type /new."
        };
        app.view.status_banner = Some(msg.to_string());
        return Vec::new();
    };
    vec![HubCommand::RedoTurn(sid)]
}

pub(crate) fn queue_action_active(app: &mut App, req: QueueActionRequest) -> Vec<HubCommand> {
    let in_btw = app.view.fullscreen_btw
        || (app.view.focus == FocusPane::RightDock
            && app.view.right_dock_mode == RightDockMode::Btw);
    let Some(sid) = app.view.viewed_session_id().cloned() else {
        let msg = if app.view.is_draft() {
            "Send a message first to manage queued prompts."
        } else {
            "Error: No active session. Press Alt+N or type /new."
        };
        app.view.status_banner = Some(msg.to_string());
        return Vec::new();
    };
    if in_btw {
        let tab_id = app
            .resolved_active_btw_tab_id(&sid)
            .unwrap_or_else(|| "btw-1".to_string());
        let btw_req = match req {
            QueueActionRequest::PopLast => BtwActionRequest::PopQueued { tab_id },
            QueueActionRequest::DropLast => BtwActionRequest::DropQueued { tab_id },
            QueueActionRequest::ClearAll => BtwActionRequest::ClearQueued { tab_id },
        };
        return vec![HubCommand::BtwAction {
            session_id: sid,
            req: btw_req,
        }];
    }
    vec![HubCommand::QueueAction {
        session_id: sid,
        req,
    }]
}
