use std::collections::BTreeMap;

use agy_protocol::session::{
    ElicitationReplyAction, ElicitationReplyRequest, PromptDelivery, SessionPhase,
};
use agy_protocol::wire::BtwActionRequest;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::app::{App, HubCommand};
use crate::commands::GwCmdAction;
use crate::commands::SlashCommand;
use crate::state::modal::AppModal;
use crate::state::view::{FocusPane, RightDockMode};
use crate::widgets::client_keymap::{ChordKey, matches_keymap_str};
use crate::widgets::switcher_state::{SwitcherMode, parse_switcher_query};
use crate::widgets::word_edit::{TextEditor, VimMode};

pub(crate) fn key_matches(key: &KeyEvent, spec: &str) -> bool {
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

pub(crate) fn is_word_backspace_key(key: &KeyEvent) -> bool {
    (key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(
            key.code,
            KeyCode::Backspace | KeyCode::Char('w' | 'W' | 'h' | 'H' | '\x08' | '\x7f')
        ))
        || (key.modifiers.contains(KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Backspace | KeyCode::Char('\x08' | '\x7f')))
}

pub(crate) fn is_plain_backspace_key(key: &KeyEvent) -> bool {
    !is_word_backspace_key(key)
        && matches!(key.code, KeyCode::Backspace | KeyCode::Char('\x08' | '\x7f'))
}

pub(crate) fn apply_readline_key(
    editor: &mut TextEditor,
    key: KeyEvent,
    _kitty_enhanced: bool,
) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if is_word_backspace_key(&key) {
        editor.delete_word_back();
        return true;
    }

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
        KeyCode::Backspace | KeyCode::Char('\x08' | '\x7f') => {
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

pub fn handle_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let was_hidden = crate::reduce::server::chat_is_hidden_by_overlay(&app.view);
    let mut cmds = handle_key_inner(app, key, now_ms);
    crate::reduce::server::maybe_append_revealed_mark_read(app, was_hidden, &mut cmds);
    if app.modal.is_open() {
        app.view.cancel_divider_drag();
    }
    app.view.sync_status_banner_timer(now_ms);
    cmds
}

fn handle_key_inner(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    if app.view.bare_alt.on_key_event(&key, now_ms) {
        app.modal = if app.modal.is_leader() {
            AppModal::None
        } else {
            crate::reduce::action::collapse_elicitation_modal(app);
            app.view.cancel_divider_drag();
            app.view.frozen_slots.freeze(now_ms);
            AppModal::Leader { group_filter: None }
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
        app.should_quit = true;
        return vec![HubCommand::Quit];
    }

    if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        if app.modal.is_open() {
            let elic_req_id = match &app.modal {
                AppModal::Elicitation { request_id, .. } => Some(request_id.clone()),
                _ => None,
            };
            app.modal = AppModal::None;
            app.view.visual_select.clear();
            if let Some(request_id) = elic_req_id {
                app.view.collapsed_elicitations.remove(&request_id);
                return vec![HubCommand::ReplyElicitation {
                    request_id,
                    req: ElicitationReplyRequest {
                        action: ElicitationReplyAction::Cancel,
                        values: BTreeMap::new(),
                    },
                }];
            }
            return Vec::new();
        }
        if app.view.fullscreen_btw {
            crate::reduce::action::exit_fullscreen_btw(app);
            return Vec::new();
        }
        if app.view.focus != FocusPane::CenterComposer {
            app.set_focus(FocusPane::CenterComposer);
            return Vec::new();
        }
        if matches!(
            app.view.composer_editor.vim_mode(),
            VimMode::VisualChar | VimMode::VisualLine
        ) {
            app.view.composer_editor.enter_normal_mode();
            return Vec::new();
        }
        if !app.view.composer_editor.is_empty() {
            app.view.composer_editor.push_undo();
            app.view.composer_editor.clear();
            app.view.composer_editor.enter_insert_mode();
            return Vec::new();
        }
        if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view)
            && (matches!(
                active.phase,
                SessionPhase::Working | SessionPhase::WaitingInput
            ) || active.quota_resume_at_ms.is_some())
        {
            return vec![HubCommand::CancelTurn(active.id.clone())];
        }
        app.should_quit = true;
        return vec![HubCommand::Quit];
    }

    let km = app.view.ui_config.keymaps.clone();
    if app.modal.is_open() {
        if key_matches(&key, &km.leader_mode) && app.modal.is_leader() {
            app.modal = AppModal::None;
            return Vec::new();
        }
        return match &app.modal {
            AppModal::ModelPicker(_) => {
                if key_matches(&key, &km.model_picker) {
                    app.modal = AppModal::None;
                    return Vec::new();
                }
                if key_matches(&key, &km.model_lock) {
                    return crate::reduce::action::toggle_active_lock(app);
                }
                if key_matches(&key, &km.toast_allow) && !app.replica.pending_dialogs.is_empty()
                {
                    return crate::reduce::action::reply_newest_dialog(app, 0);
                }
                if key_matches(&key, &km.toast_deny) && !app.replica.pending_dialogs.is_empty()
                {
                    return crate::reduce::action::reply_newest_dialog(app, 1);
                }
                if key_matches(&key, &km.toast_undo) {
                    return crate::reduce::action::trigger_newest_undo(app);
                }
                crate::input::modals::handle_picker_key(app, key)
            }
            AppModal::FolderPicker(_) => {
                if key_matches(&key, &km.switch_sessions) || key_matches(&key, &km.open_folder)
                {
                    app.modal = AppModal::None;
                    return Vec::new();
                }
                crate::input::modals::handle_folder_picker_key(app, key, now_ms)
            }
            AppModal::SessionSwitcher { .. } => {
                if key_matches(&key, &km.switch_sessions) {
                    app.modal = AppModal::None;
                    return Vec::new();
                }
                if key_matches(&key, &km.open_folder) {
                    let from_web = matches!(
                        parse_switcher_query(&app.view.switcher.query),
                        SwitcherMode::WebChats { .. }
                    );
                    return crate::reduce::action::open_folder_picker(app, false, from_web, now_ms);
                }
                if key_matches(&key, &km.web_chats) {
                    if matches!(
                        parse_switcher_query(&app.view.switcher.query),
                        SwitcherMode::WebChats { .. }
                    ) {
                        app.modal = AppModal::None;
                        return Vec::new();
                    }
                    crate::reduce::action::open_switcher(app, "@", now_ms);
                    return crate::reduce::action::maybe_fetch_web_chats(app);
                }
                if key_matches(&key, &km.new_session) {
                    let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
                    let cwd = crate::input::modals::selected_switcher_session(app, &items)
                        .and_then(|(id, _, _)| app.replica.sessions.get(&id))
                        .map(|s| s.cwd.clone())
                        .unwrap_or_else(|| {
                            crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string()
                        });
                    return crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false);
                }
                if key_matches(&key, &km.close_session) {
                    return crate::input::modals::close_selected_switcher_sessions(app);
                }
                crate::input::modals::handle_switcher_key(app, key, now_ms)
            }
            AppModal::TriageEditor(_) => crate::input::modals::handle_triage_editor_key(app, key),
            AppModal::ToastInbox { .. } => {
                if key_matches(&key, &km.toast_inbox) {
                    app.modal = AppModal::None;
                    return Vec::new();
                }
                crate::input::modals::handle_inbox_key(app, key)
            }
            AppModal::Leader { .. } => crate::input::modals::handle_leader_key(app, key, now_ms),
            AppModal::KeymapHelp => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter)
                    || key_matches(&key, &km.keymap_help)
                {
                    app.modal = AppModal::None;
                }
                Vec::new()
            }
            AppModal::Elicitation { .. } => crate::input::modals::handle_elicitation_key(app, key),
            AppModal::Topics { .. } => crate::input::modals::handle_topics_key(app, key),
            AppModal::Used { .. } => crate::input::modals::handle_used_key(app, key),
            AppModal::ConfirmDelete { .. } => crate::input::modals::handle_confirm_delete_key(app, key),
            AppModal::Rename { .. } => crate::input::modals::handle_rename_key(app, key),
            AppModal::AttachmentPreview { .. } => crate::input::modals::handle_attachment_preview_key(app, key),
            AppModal::SavedAcpSessions { .. } => crate::input::modals::handle_saved_sessions_key(app, key),
            AppModal::TrashSessions { .. } => crate::input::modals::handle_trash_sessions_key(app, key),
            AppModal::HomeDirGuard { .. } => crate::input::modals::handle_home_dir_guard_key(app, key, now_ms),
            AppModal::NewChat { .. } => {
                if key_matches(&key, &km.new_session) {
                    app.modal = AppModal::None;
                    return Vec::new();
                }
                if key_matches(&key, &km.open_folder) {
                    return crate::reduce::action::open_folder_picker_with_draft_mode(
                        app, true, false, false, now_ms,
                    );
                }
                crate::input::modals::handle_new_chat_key(app, key, now_ms)
            }
            AppModal::Usage(_) => crate::input::modals::handle_usage_key(app, key, now_ms),
            AppModal::None => unreachable!(),
        };
    }

    if key.code == KeyCode::Esc && app.view.drag_selection.active {
        let was_dragged = app.view.drag_selection.is_dragged();
        app.view.drag_selection.active = false;
        if was_dragged {
            return Vec::new();
        }
    }

    if alt
        && matches!(key.code, KeyCode::Enter)
        && app.view.focus == FocusPane::CenterComposer
    {
        return crate::input::panes::submit_composer(app, PromptDelivery::SteerInterrupt, now_ms);
    }
    if ctrl
        && matches!(key.code, KeyCode::Char('l' | 'L'))
        && !(app.view.fullscreen_btw
            || (app.view.focus == FocusPane::RightDock
                && app.view.right_dock_mode == RightDockMode::Btw))
    {
        crate::reduce::action::open_model_picker(app);
        return Vec::new();
    }
    if ctrl && matches!(key.code, KeyCode::Char('o' | 'O')) {
        app.view.details_expanded = !app.view.details_expanded;
        app.view.details_force_collapsed = false;
        app.view.details_overrides.clear();
        return Vec::new();
    }
    if ctrl
        && matches!(key.code, KeyCode::Char('d' | 'D'))
        && !app.view.fullscreen_btw
        && app.view.focus == FocusPane::CenterComposer
        && app.view.composer_editor.vim_mode() == VimMode::Insert
        && app.view.composer_editor.is_empty()
    {
        app.should_quit = true;
        return vec![HubCommand::Quit];
    }
    if key_matches(&key, &km.leader_mode) {
        app.view.frozen_slots.freeze(now_ms);
        app.modal = AppModal::Leader { group_filter: None };
        return Vec::new();
    }
    if key_matches(&key, &km.switch_sessions) {
        crate::reduce::action::open_switcher(app, "", now_ms);
        return Vec::new();
    }
    if key_matches(&key, &km.new_session) {
        return crate::reduce::action::open_new_chat_modal(app);
    }
    if key_matches(&key, &km.web_chats) {
        crate::reduce::action::open_switcher(app, "@", now_ms);
        return crate::reduce::action::maybe_fetch_web_chats(app);
    }
    if key_matches(&key, &km.model_picker) {
        crate::reduce::action::open_model_picker(app);
        return Vec::new();
    }
    if key_matches(&key, &km.toast_inbox) {
        app.modal = AppModal::ToastInbox { selected_idx: 0 };
        return Vec::new();
    }
    if key_matches(&key, &km.open_folder) {
        return crate::reduce::action::open_folder_picker(app, true, false, now_ms);
    }
    if key_matches(&key, &km.gw_action_bar) {
        if crate::queries::sessions::is_active_session_gw(&app.replica, &app.view) {
            return crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Reload), now_ms);
        }
        app.modal = AppModal::KeymapHelp;
        return Vec::new();
    }
    if key_matches(&key, &km.toggle_sessions_sidebar) || key_matches(&key, "alt+shift+h") {
        app.view.clear_drag_and_tooltip();
        app.view.show_left_sidebar = !app.view.show_left_sidebar;
        if !app.view.show_left_sidebar && app.view.focus == FocusPane::LeftSessions {
            app.set_focus(FocusPane::CenterComposer);
            app.view.visual_select.clear();
        }
        return Vec::new();
    }
    if key_matches(&key, &km.toggle_margin_sidebar) || key_matches(&key, "alt+shift+l") {
        app.view.clear_drag_and_tooltip();
        if app.view.fullscreen_btw {
            app.view.fullscreen_btw = false;
            app.view.show_right_dock = false;
            app.set_focus(FocusPane::CenterComposer);
            return Vec::new();
        }
        app.view.show_right_dock = !app.view.show_right_dock;
        if !app.view.show_right_dock && app.view.focus == FocusPane::RightDock {
            app.set_focus(FocusPane::CenterComposer);
        }
        return Vec::new();
    }
    if key_matches(&key, &km.focus_sessions_sidebar) {
        crate::reduce::action::move_focus_horizontal(app, -1, now_ms);
        return Vec::new();
    }
    if key_matches(&key, &km.focus_margin_sidebar) {
        crate::reduce::action::move_focus_horizontal(app, 1, now_ms);
        return Vec::new();
    }
    if key_matches(&key, &km.toggle_btw) {
        crate::reduce::action::toggle_btw_dock(app);
        return Vec::new();
    }
    if key_matches(&key, &km.fullscreen_btw) {
        crate::input::board::toggle_fullscreen_btw(app);
        return Vec::new();
    }
    let right_dock_visible = app.view.show_right_dock
        && (app.view.hit_map.frame_width == 0 || app.view.hit_map.frame_width >= 80);
    let btw_open = app.view.fullscreen_btw
        || (right_dock_visible && app.view.right_dock_mode == RightDockMode::Btw);
    if !app.view.fullscreen_board
        && btw_open
        && alt
        && !ctrl
        && !shift
        && let KeyCode::Char(ch @ '1'..='9') = key.code
    {
        let target_idx = (ch as u8 - b'1') as usize;
        if let Some(sid) = app.view.viewed_session_id().cloned()
            && let Some(tab_id) = app
                .replica
                .active_detail
                .as_ref()
                .filter(|d| d.summary.id == sid)
                .and_then(|d| d.btw_tabs.get(target_idx))
                .map(|t| t.id.clone())
        {
            if app.view.fullscreen_btw {
                app.set_focus(FocusPane::RightDock);
                app.view.btw_editor.enter_insert_mode();
            } else {
                crate::reduce::action::focus_btw_dock(app);
            }
            let already_active = app
                .replica
                .active_detail
                .as_ref()
                .and_then(|d| d.active_btw_tab.as_deref())
                == Some(tab_id.as_str());
            if already_active {
                return Vec::new();
            }
            return vec![HubCommand::BtwAction {
                session_id: sid,
                req: BtwActionRequest::SelectTab { tab_id },
            }];
        }
        return Vec::new();
    }
    if key_matches(&key, &km.keymap_help) {
        app.modal = AppModal::KeymapHelp;
        return Vec::new();
    }
    if !km.model_lock.trim().eq_ignore_ascii_case(km.prev_session.trim())
        && !km.model_lock.trim().eq_ignore_ascii_case(km.focus_margin_sidebar.trim())
        && !km.model_lock.trim().eq_ignore_ascii_case(km.keymap_help.trim())
        && key_matches(&key, &km.model_lock)
    {
        return crate::reduce::action::toggle_active_lock(app);
    }
    if key_matches(&key, &km.next_session) || (alt && matches!(key.code, KeyCode::Down)) {
        return crate::reduce::action::cycle_session(app, 1, now_ms);
    }
    if key_matches(&key, &km.prev_session) || (alt && matches!(key.code, KeyCode::Up)) {
        return crate::reduce::action::cycle_session(app, -1, now_ms);
    }
    if key_matches(&key, &km.next_model) {
        return crate::reduce::action::cycle_model(app, 1);
    }
    if key_matches(&key, &km.prev_model) {
        return crate::reduce::action::cycle_model(app, -1);
    }
    if key_matches(&key, &km.cycle_effort) {
        return crate::reduce::action::cycle_active_effort(app);
    }
    if key_matches(&key, &km.close_session) {
        if app.view.is_draft() {
            return crate::reduce::action::close_active_draft(app, now_ms);
        }
        if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() {
            return crate::reduce::action::explicit_close_targets(app, vec![active]);
        }
        return Vec::new();
    }
    if key_matches(&key, &km.toast_allow) && !app.replica.pending_dialogs.is_empty() {
        return crate::reduce::action::reply_newest_dialog(app, 0);
    }
    if key_matches(&key, &km.toast_deny) && !app.replica.pending_dialogs.is_empty() {
        return crate::reduce::action::reply_newest_dialog(app, 1);
    }
    if key_matches(&key, &km.toggle_session_board) {
        return crate::input::board::toggle_session_board(app, now_ms);
    }
    if key_matches(&key, "alt+shift+d")
        && km.delete_session.trim().eq_ignore_ascii_case("alt+d")
    {
        return crate::reduce::action::open_delete_active_or_close_draft(app, now_ms);
    }
    if key_matches(&key, &km.delete_session) {
        if !app.replica.pending_dialogs.is_empty()
            && km.delete_session.trim().eq_ignore_ascii_case(km.toast_deny.trim())
        {
            return crate::reduce::action::reply_newest_dialog(app, 1);
        }
        return crate::reduce::action::open_delete_active_or_close_draft(app, now_ms);
    }
    if key_matches(&key, &km.toast_undo) {
        return crate::reduce::action::trigger_newest_undo(app);
    }
    if !app.view.fullscreen_board && key_matches(&key, &km.cancel_turn) {
        return crate::reduce::action::cancel_active_task(app);
    }
    if !app.view.fullscreen_board
        && !app.view.fullscreen_btw
        && !(app.view.focus == FocusPane::RightDock
            && app.view.right_dock_mode == RightDockMode::Btw)
        && key_matches(&key, &km.revert_turn)
    {
        return crate::reduce::action::revert_active_turn(app);
    }
    if app.view.fullscreen_board {
        return crate::input::board::handle_board_key(app, key, now_ms);
    }

    crate::input::panes::handle_workspace_key(app, key, now_ms)
}
