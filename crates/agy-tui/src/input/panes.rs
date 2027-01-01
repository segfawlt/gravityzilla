use agy_protocol::session::{PromptDelivery, SessionId, SessionSummaryLite};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{
    AgyCommandRequest, BtwActionRequest, CreateSessionRequest, PatchTriageRequest,
    QueueActionRequest, SendPromptRequest,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, HubCommand};
use crate::commands::{
    AttachCmd, SlashCommand, autocomplete_composer_slash_commands, command_drains_attachments,
    parse_slash_command,
};
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{FocusPane, RightDockMode};
use crate::widgets::word_edit::VimMode;

fn move_left_cursor(
    app: &mut App,
    live: &[SessionSummaryLite],
    next_idx: usize,
    now_ms: u64,
) -> Vec<HubCommand> {
    if live.is_empty() {
        app.view.left_cursor_idx = 0;
        return Vec::new();
    }
    let idx = next_idx.min(live.len() - 1);
    app.view.left_cursor_idx = idx;
    if app.view.visual_select.is_active() {
        return Vec::new();
    }
    let target = &live[idx];
    if target.lifecycle.is_active()
        && !app.view.frozen_slots.is_tombstoned(&target.id)
        && app.view.viewed_session_id() != Some(&target.id)
    {
        return crate::reduce::server::select_viewed_session(app, &target.id, now_ms);
    }
    Vec::new()
}

pub(crate) fn handle_left_sidebar_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    app.view.frozen_slots.freeze(now_ms);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let live: Vec<SessionSummaryLite> =
        crate::queries::sessions::sidebar_sessions(&app.replica, &app.view, now_ms).into_iter().cloned().collect();
    let len = live.len();
    let clamped = if len == 0 {
        0
    } else {
        app.view.left_cursor_idx.min(len - 1)
    };
    if ctrl {
        match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(first) = live.first() {
                    app.view.visual_select.select_all(first.id.0.clone());
                    app.view.left_cursor_idx = len - 1;
                }
                return Vec::new();
            }
            KeyCode::Char('j' | 'J') => {
                return move_left_cursor(app, &live, clamped + 1, now_ms);
            }
            KeyCode::Char('k' | 'K') => {
                return move_left_cursor(app, &live, clamped.saturating_sub(1), now_ms);
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            move_left_cursor(app, &live, clamped + 1, now_ms)
        }
        KeyCode::Char('k') | KeyCode::Up => {
            move_left_cursor(app, &live, clamped.saturating_sub(1), now_ms)
        }
        KeyCode::PageDown => {
            move_left_cursor(app, &live, clamped + 6, now_ms)
        }
        KeyCode::PageUp => {
            move_left_cursor(app, &live, clamped.saturating_sub(6), now_ms)
        }
        KeyCode::Char('g') => {
            move_left_cursor(app, &live, 0, now_ms)
        }
        KeyCode::Char('G') => {
            move_left_cursor(app, &live, len.saturating_sub(1), now_ms)
        }
        KeyCode::Char('v') => {
            if let Some(s) = live.get(clamped) {
                app.view.visual_select.toggle(s.id.0.clone());
            }
            Vec::new()
        }
        KeyCode::Char(ch @ '1'..='9') if !key.modifiers.contains(KeyModifiers::ALT) => {
            let slot = (ch as u8 - b'0') as u16;
            app.view.visual_select.clear();
            let target_id = if !app.view.frozen_slots.slot_map().is_empty() {
                app.view.frozen_slots.resolve_slot(slot).cloned()
            } else {
                live.get(usize::from(slot - 1)).map(|s| s.id.clone())
            };
            if let Some(target_id) = target_id
                && app.replica.sessions.get(&target_id).is_some_and(|s| {
                    s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                })
            {
                app.set_focus(FocusPane::CenterComposer);
                if let Some(pos) = live.iter().position(|s| s.id == target_id) {
                    app.view.left_cursor_idx = pos;
                }
                return crate::reduce::server::select_viewed_session(app, &target_id, now_ms);
            }
            Vec::new()
        }
        KeyCode::Enter | KeyCode::Char('l') => {
            app.view.visual_select.clear();
            if let Some(s) = live.get(clamped)
                && s.lifecycle.is_active()
                && !app.view.frozen_slots.is_tombstoned(&s.id)
            {
                app.set_focus(FocusPane::CenterComposer);
                let needs_load = app.view.viewed_session_id() != Some(&s.id)
                    || (app
                        .replica
                        .active_detail
                        .as_ref()
                        .is_none_or(|d| d.summary.id != s.id)
                        && !app.replica.is_hydrating(&s.id));
                if needs_load {
                    return crate::reduce::server::select_viewed_session(app, &s.id, now_ms);
                }
            }
            Vec::new()
        }
        KeyCode::Char('t') => {
            if let Some(s) = live.get(clamped)
                && s.lifecycle.is_active()
                && !app.view.frozen_slots.is_tombstoned(&s.id)
            {
                crate::reduce::action::open_triage_editor(app, s.id.clone());
            }
            Vec::new()
        }
        KeyCode::Char('p' | 'P') => {
            let targets: Vec<SessionSummaryLite> = if app.view.visual_select.is_active() {
                let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                let out = app
                    .view
                    .visual_select
                    .resolve_indices(&keys, clamped)
                    .into_iter()
                    .filter_map(|i| live.get(i).cloned())
                    .filter(|s| {
                        s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                    })
                    .collect();
                app.view.visual_select.clear();
                out
            } else {
                live.get(clamped)
                    .filter(|s| {
                        s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                    })
                    .cloned()
                    .into_iter()
                    .collect()
            };
            targets
                .into_iter()
                .map(|s| HubCommand::PatchTriage {
                    session_id: s.id.clone(),
                    req: PatchTriageRequest {
                        expected_triage_rev: s.triage.rev,
                        parked: Some(!s.lifecycle.is_parked()),
                        cluster: None,
                        waiting_on: None,
                        heavy_next: None,
                        disposition: None,
                    },
                })
                .collect()
        }
        KeyCode::Char('c') => {
            if let Some(s) = live.get(clamped)
                && s.lifecycle.is_active()
                && !app.view.frozen_slots.is_tombstoned(&s.id)
            {
                crate::reduce::action::open_triage_editor_with_field(app, s.id.clone(), TriageEditorField::Cluster);
            }
            Vec::new()
        }
        KeyCode::Char('w' | 'W') => {
            if let Some(s) = live.get(clamped)
                && s.lifecycle.is_active()
                && !app.view.frozen_slots.is_tombstoned(&s.id)
            {
                crate::reduce::action::open_triage_editor_with_field(app, s.id.clone(), TriageEditorField::WaitingOn);
            }
            Vec::new()
        }
        KeyCode::Char('b') => {
            app.view.triage_bucket_filter = match app.view.triage_bucket_filter {
                None => Some(TriageBucket::NeedsDecision),
                Some(TriageBucket::NeedsDecision) => Some(TriageBucket::Running),
                Some(TriageBucket::Running) => Some(TriageBucket::Parked),
                Some(TriageBucket::Parked) => Some(TriageBucket::Idle),
                Some(TriageBucket::Idle) => None,
            };
            app.view.visual_select.clear();
            app.view.left_cursor_idx = 0;
            crate::reduce::action::force_refresh_frozen_slots(app, now_ms);
            Vec::new()
        }
        KeyCode::Char('B') => {
            app.view.triage_bucket_filter = None;
            app.view.visual_select.clear();
            app.view.left_cursor_idx = 0;
            crate::reduce::action::force_refresh_frozen_slots(app, now_ms);
            Vec::new()
        }
        KeyCode::Char('C') => {
            let clusters = crate::queries::sessions::distinct_active_clusters(&app.replica);
            app.view.cluster_filter = if clusters.is_empty() {
                None
            } else {
                match app.view.cluster_filter.as_ref() {
                    None => Some(clusters[0].clone()),
                    Some(cur) => match clusters.iter().position(|c| c == cur) {
                        Some(idx) if idx + 1 < clusters.len() => Some(clusters[idx + 1].clone()),
                        _ => None,
                    },
                }
            };
            app.view.visual_select.clear();
            app.view.left_cursor_idx = 0;
            crate::reduce::action::force_refresh_frozen_slots(app, now_ms);
            Vec::new()
        }
        KeyCode::Char('0') => {
            app.view.triage_bucket_filter = None;
            app.view.cluster_filter = None;
            app.view.visual_select.clear();
            app.view.left_cursor_idx = 0;
            crate::reduce::action::force_refresh_frozen_slots(app, now_ms);
            Vec::new()
        }
        KeyCode::Char('x' | 'X') => {
            if app.view.visual_select.is_active() {
                let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                let targets: Vec<SessionSummaryLite> = app
                    .view
                    .visual_select
                    .resolve_indices(&keys, clamped)
                    .into_iter()
                    .filter_map(|i| live.get(i).cloned())
                    .filter(|s| {
                        s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                    })
                    .collect();
                app.view.visual_select.clear();
                return crate::reduce::action::explicit_close_targets(app, targets);
            }
            live.get(clamped)
                .filter(|s| {
                    s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                })
                .cloned()
                .map(|s| crate::reduce::action::explicit_close_targets(app, vec![s]))
                .unwrap_or_default()
        }
        KeyCode::Char('d' | 'D') => {
            if app.view.visual_select.is_active() {
                let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                let targets: Vec<(SessionId, String, u64)> = app
                    .view
                    .visual_select
                    .resolve_indices(&keys, clamped)
                    .into_iter()
                    .filter_map(|i| live.get(i).map(|s| (s.id.clone(), s.title.clone(), s.rev)))
                    .collect();
                app.view.visual_select.clear();
                crate::reduce::action::open_confirm_delete_many(app, targets);
                return Vec::new();
            }
            if let Some(s) = live.get(clamped) {
                crate::reduce::action::open_confirm_delete(app, s.id.clone(), s.title.clone(), s.rev);
            }
            Vec::new()
        }
        KeyCode::Char('r' | 'R') => {
            if let Some(s) = live.get(clamped) {
                crate::reduce::action::open_rename_modal(app, s.id.clone(), s.title.clone());
            }
            Vec::new()
        }
        KeyCode::Char('n' | 'N') => {
            let cwd = live
                .get(clamped)
                .map(|s| s.cwd.clone())
                .unwrap_or_else(|| {
                    crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string()
                });
            crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
        }
        KeyCode::Char('s' | 'S') => {
            app.view.visual_select.clear();
            app.set_focus(FocusPane::CenterComposer);
            crate::reduce::action::open_switcher(app, "", now_ms);
            Vec::new()
        }
        KeyCode::Char('o' | 'O') => {
            app.view.visual_select.clear();
            app.set_focus(FocusPane::CenterComposer);
            crate::reduce::action::open_folder_picker(app, true, false, now_ms)
        }
        KeyCode::Char('f') => {
            let Some((parent_id, cwd)) = live
                .get(clamped)
                .map(|s| (s.id.0.clone(), s.cwd.clone()))
                .or_else(|| {
                    app.active_summary()
                        .map(|s| (s.id.0.clone(), s.cwd.clone()))
                })
            else {
                app.view.status_banner =
                    Some("Send a message first to fork this chat.".to_string());
                return Vec::new();
            };
            vec![HubCommand::CreateSession(CreateSessionRequest {
                cwd,
                title: None,
                auto_worktree_slug: None,
                parent_id: Some(parent_id),
                model_id: crate::queries::sessions::active_summary(&app.replica, &app.view)
                    .map(|s| s.model_id.clone()),
                organizer_triage: false,
                ..Default::default()
            })]
        }
        KeyCode::Esc | KeyCode::Char('q') => {
            if app.view.visual_select.is_active() {
                app.view.visual_select.clear();
            } else {
                app.set_focus(FocusPane::CenterComposer);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_right_dock_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    if app.view.right_dock_mode == RightDockMode::Btw || app.view.fullscreen_btw {
        return handle_btw_key(app, key);
    }
    if app.view.right_dock_mode == RightDockMode::History {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            return match key.code {
                KeyCode::Char('d' | 'D') => {
                    app.view.copy_tooltip = None;
                    let next = app.view.history_cursor_idx.saturating_add(6);
                    crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                    Vec::new()
                }
                KeyCode::Char('u' | 'U') => {
                    app.view.copy_tooltip = None;
                    let next = app.view.history_cursor_idx.saturating_sub(6);
                    crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                    Vec::new()
                }
                _ => Vec::new(),
            };
        }
        return match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                app.view.copy_tooltip = None;
                let next = app.view.history_cursor_idx.saturating_add(1);
                crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.view.copy_tooltip = None;
                let next = app.view.history_cursor_idx.saturating_sub(1);
                crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                Vec::new()
            }
            KeyCode::PageDown => {
                app.view.copy_tooltip = None;
                let next = app.view.history_cursor_idx.saturating_add(6);
                crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                Vec::new()
            }
            KeyCode::PageUp => {
                app.view.copy_tooltip = None;
                let next = app.view.history_cursor_idx.saturating_sub(6);
                crate::ui::history_dock::history_move_cursor(app, next, now_ms);
                Vec::new()
            }
            KeyCode::Char('g') | KeyCode::Home => {
                app.view.copy_tooltip = None;
                crate::ui::history_dock::history_move_cursor(app, 0, now_ms);
                Vec::new()
            }
            KeyCode::Char('G') | KeyCode::End => {
                app.view.copy_tooltip = None;
                crate::ui::history_dock::history_move_cursor(app, usize::MAX, now_ms);
                Vec::new()
            }
            KeyCode::Enter => {
                let model = crate::ui::history_dock::build_history_model(&app.replica, &app.view);
                if !model.prompts.is_empty() {
                    let cur = app.view.history_cursor_idx.min(model.prompts.len() - 1);
                    crate::ui::history_dock::history_jump_to_prompt(app, cur, now_ms);
                }
                Vec::new()
            }
            KeyCode::Char('r' | 'y') => {
                let model = crate::ui::history_dock::build_history_model(&app.replica, &app.view);
                if !model.prompts.is_empty() {
                    let cur = app.view.history_cursor_idx.min(model.prompts.len() - 1);
                    crate::ui::history_dock::history_reuse_prompt(app, cur);
                }
                Vec::new()
            }
            KeyCode::Char('u') => crate::ui::history_dock::history_trigger_revert(app, now_ms),
            KeyCode::Char('U' | 'R') => {
                crate::ui::history_dock::history_trigger_redo(app, now_ms)
            }
            KeyCode::Char('e') => {
                crate::ui::history_dock::history_jump_latest(app);
                Vec::new()
            }
            KeyCode::Tab | KeyCode::Char(']') => {
                app.view.clear_drag_and_tooltip();
                app.view.right_dock_mode = RightDockMode::Btw;
                Vec::new()
            }
            KeyCode::BackTab | KeyCode::Char('[') => {
                app.view.clear_drag_and_tooltip();
                app.view.right_dock_mode = RightDockMode::Margin;
                Vec::new()
            }
            KeyCode::Esc | KeyCode::Char('h' | 'q') => {
                app.set_focus(FocusPane::CenterComposer);
                Vec::new()
            }
            _ => Vec::new(),
        };
    }
    match key.code {
        KeyCode::Tab | KeyCode::Char(']') => {
            app.view.clear_drag_and_tooltip();
            app.view.right_dock_mode = RightDockMode::History;
            Vec::new()
        }
        KeyCode::BackTab | KeyCode::Char('[') => {
            app.view.clear_drag_and_tooltip();
            app.view.right_dock_mode = RightDockMode::Btw;
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            app.view.copy_tooltip = None;
            let next = app.view.margin_scroll.saturating_add(1);
            app.view.margin_scroll = match app.view.last_margin_max_scroll {
                Some(max) => next.min(max),
                None => next,
            };
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.view.copy_tooltip = None;
            app.view.margin_scroll = app.view.margin_scroll.saturating_sub(1);
            Vec::new()
        }
        KeyCode::PageUp => {
            app.view.copy_tooltip = None;
            app.view.margin_scroll = app.view.margin_scroll.saturating_sub(8);
            Vec::new()
        }
        KeyCode::PageDown => {
            app.view.copy_tooltip = None;
            let next = app.view.margin_scroll.saturating_add(8);
            app.view.margin_scroll = match app.view.last_margin_max_scroll {
                Some(max) => next.min(max),
                None => next,
            };
            Vec::new()
        }
        KeyCode::Char('g') => {
            app.view.copy_tooltip = None;
            app.view.margin_scroll = 0;
            Vec::new()
        }
        KeyCode::Char('G') => {
            app.view.copy_tooltip = None;
            app.view.margin_scroll = app
                .view
                .last_margin_max_scroll
                .unwrap_or(usize::MAX / 2);
            Vec::new()
        }
        KeyCode::Char('t') => {
            app.modal = AppModal::Topics { cursor_idx: 0 };
            Vec::new()
        }
        KeyCode::Char(ch @ '1'..='7') if !key.modifiers.contains(KeyModifiers::ALT) => {
            let target = (ch as u8 - b'1') as usize;
            if crate::queries::used::canonical_used_row_summary(&app.replica, &app.view, target).1 > 0 {
                app.modal = AppModal::Used {
                    cursor_idx: target,
                    item_cursor_idx: 0,
                };
            }
            Vec::new()
        }
        KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
            let visible = crate::queries::used::visible_used_indices(&app.replica, &app.view);
            if let Some(&first) = visible.first() {
                app.modal = AppModal::Used {
                    cursor_idx: first,
                    item_cursor_idx: 0,
                };
            }
            Vec::new()
        }
        KeyCode::Char('r' | 'R') => {
            let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
            if let Some(id) = app.view.viewed_session_id().cloned() {
                cmds.push(HubCommand::LoadSessionMargin(id));
            }
            cmds
        }
        KeyCode::Esc | KeyCode::Char('h') | KeyCode::Char('q') => {
            app.set_focus(FocusPane::CenterComposer);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_btw_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let Some(sid) = app.view.viewed_session_id().cloned() else {
        return Vec::new();
    };
    let resolved_tab = crate::queries::sessions::resolved_active_btw_tab_id(&app.replica, &sid);
    let detail_empty = app
        .replica
        .active_detail
        .as_ref()
        .is_some_and(|d| d.summary.id == sid && d.btw_tabs.is_empty());

    if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
        if let Some(tabs) = app
            .replica
            .active_detail
            .as_ref()
            .filter(|d| d.summary.id == sid)
            .map(|d| &d.btw_tabs)
            && !tabs.is_empty()
        {
            let cur = resolved_tab
                .as_deref()
                .and_then(|id| tabs.iter().position(|t| t.id == id))
                .unwrap_or(0);
            let delta = if key.code == KeyCode::Tab {
                1
            } else {
                tabs.len() - 1
            };
            let next_id = tabs[(cur + delta) % tabs.len()].id.clone();
            app.view.clear_drag_and_tooltip();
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
                app.view.btw_editor.push_undo();
                app.view.btw_editor.clear();
                app.view.btw_editor.enter_insert_mode();
                return Vec::new();
            }
            KeyCode::Char('x') | KeyCode::Char('X') => {
                if let Some(tab_id) = resolved_tab.as_deref()
                    && let Some(reply) = app
                        .replica
                        .active_detail
                        .as_ref()
                        .filter(|d| d.summary.id == sid)
                        .and_then(|d| d.btw_tabs.iter().find(|t| t.id == tab_id))
                        .and_then(|t| {
                            t.messages
                                .iter()
                                .rev()
                                .find(|m| {
                                    matches!(m.role, agy_protocol::session::MessageRole::Assistant)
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
                if app.view.btw_editor.vim_mode() == VimMode::Insert
                    && !app.view.btw_editor.text.is_empty()
                {
                    app.view.btw_editor.delete_word_back();
                    return Vec::new();
                }
                if let Some(tab_id) = resolved_tab {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::CloseTab { tab_id },
                    }];
                }
                if detail_empty {
                    if app.view.fullscreen_btw {
                        crate::reduce::action::exit_fullscreen_btw(app);
                    }
                    app.view.right_dock_mode = crate::state::view::RightDockMode::Margin;
                    app.set_focus(FocusPane::CenterComposer);
                    return Vec::new();
                }
                return vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::CloseTab {
                        tab_id: "btw-1".to_string(),
                    },
                }];
            }
            KeyCode::Char('t') | KeyCode::Char('T') => {
                return vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::NewTab { model_id: None },
                }];
            }
            KeyCode::Char('p') | KeyCode::Char('P') | KeyCode::Char('s') | KeyCode::Char('S') => {
                if let Some(tab_id) = resolved_tab {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::PromoteTab { tab_id },
                    }];
                }
                if detail_empty {
                    app.view.status_banner = Some("No /btw tab to promote.".to_string());
                    return Vec::new();
                }
                return vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::PromoteTab {
                        tab_id: "btw-1".to_string(),
                    },
                }];
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                if let Some(tabs) = app
                    .replica
                    .active_detail
                    .as_ref()
                    .filter(|d| d.summary.id == sid)
                    .map(|d| &d.btw_tabs)
                    && !tabs.is_empty()
                {
                    let cur = resolved_tab
                        .as_deref()
                        .and_then(|id| tabs.iter().position(|t| t.id == id))
                        .unwrap_or(0);
                    let delta = if key.code == KeyCode::PageDown {
                        1
                    } else {
                        tabs.len() - 1
                    };
                    let next_id = tabs[(cur + delta) % tabs.len()].id.clone();
                    app.view.clear_drag_and_tooltip();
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

    match app.view.btw_editor.vim_mode() {
        VimMode::Insert => match key.code {
            KeyCode::Esc => {
                if app.view.btw_editor.is_empty() && app.view.fullscreen_btw {
                    crate::reduce::action::exit_fullscreen_btw(app);
                    return Vec::new();
                }
                app.view.btw_editor.enter_normal_mode();
                Vec::new()
            }
            KeyCode::Char('v') | KeyCode::Char('V')
                if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                crate::input::paste::read_clipboard_cmd(app, true, false)
            }
            KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                app.view.btw_editor.insert_newline();
                Vec::new()
            }
            KeyCode::Enter if shift => {
                app.view.btw_editor.insert_newline();
                Vec::new()
            }
            KeyCode::Enter => {
                let Some(text) = app.view.btw_editor.take_submitted() else {
                    return Vec::new();
                };
                app.view.btw_editor.enter_insert_mode();
                let tab_id = resolved_tab.unwrap_or_else(|| "btw-1".to_string());
                vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::Prompt {
                        tab_id,
                        text,
                        attachments: Vec::new(),
                    },
                }]
            }
            KeyCode::Up
                if !ctrl
                    && !shift
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && app.view.btw_editor.is_empty()
                    && app.view.btw_editor.history_idx.is_none()
                    && resolved_tab.as_deref().is_some_and(|tid| {
                        app.replica
                            .active_detail
                            .as_ref()
                            .filter(|d| d.summary.id == sid)
                            .and_then(|d| d.btw_tabs.iter().find(|t| t.id == tid))
                            .is_some_and(|t| !t.queued_prompts.is_empty())
                    }) =>
            {
                vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::PopQueued {
                        tab_id: resolved_tab.unwrap(),
                    },
                }]
            }
            _ => {
                if !crate::input::keymap::apply_readline_key(&mut app.view.btw_editor, key, app.view.kitty_enhanced)
                    && let KeyCode::Char(ch) = key.code
                    && !ctrl
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && !ch.is_control()
                {
                    app.view.btw_editor.insert_char(ch);
                }
                Vec::new()
            }
        },
        VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
            if ctrl {
                return match key.code {
                    KeyCode::Char('r') | KeyCode::Char('R') => {
                        app.view.btw_editor.redo();
                        Vec::new()
                    }
                    KeyCode::Char('u') | KeyCode::Char('U') => {
                        app.view.copy_tooltip = None;
                        let next = app.view.btw_scroll.saturating_add(8);
                        app.view.btw_scroll = match app.view.last_btw_max_scroll {
                            Some(max) => next.min(max),
                            None => next,
                        };
                        Vec::new()
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') => {
                        app.view.copy_tooltip = None;
                        app.view.btw_scroll = app.view.btw_scroll.saturating_sub(8);
                        Vec::new()
                    }
                    _ => Vec::new(),
                };
            }
            match key.code {
                KeyCode::Esc => {
                    if matches!(
                        app.view.btw_editor.vim_mode(),
                        VimMode::VisualChar | VimMode::VisualLine
                    ) {
                        app.view.btw_editor.enter_normal_mode();
                    } else if app.view.fullscreen_btw {
                        crate::reduce::action::exit_fullscreen_btw(app);
                    } else {
                        app.set_focus(FocusPane::CenterComposer);
                    }
                    Vec::new()
                }
                KeyCode::Enter => {
                    let Some(text) = app.view.btw_editor.take_submitted() else {
                        return Vec::new();
                    };
                    app.view.btw_editor.enter_insert_mode();
                    let tab_id = resolved_tab.unwrap_or_else(|| "btw-1".to_string());
                    vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::Prompt {
                            tab_id,
                            text,
                            attachments: Vec::new(),
                        },
                    }]
                }
                KeyCode::Left => {
                    let _ = app.view.btw_editor.handle_vim_key('h');
                    Vec::new()
                }
                KeyCode::Right => {
                    let _ = app.view.btw_editor.handle_vim_key('l');
                    Vec::new()
                }
                KeyCode::Up => {
                    let _ = app.view.btw_editor.handle_vim_key('k');
                    Vec::new()
                }
                KeyCode::Down => {
                    let _ = app.view.btw_editor.handle_vim_key('j');
                    Vec::new()
                }
                KeyCode::Char('q')
                    if app.view.btw_editor.vim_mode() == VimMode::Normal
                        && app.view.btw_editor.pending_op.is_none()
                        && app.view.btw_editor.is_empty() =>
                {
                    if app.view.fullscreen_btw {
                        crate::reduce::action::exit_fullscreen_btw(app);
                    } else {
                        app.set_focus(FocusPane::CenterComposer);
                    }
                    Vec::new()
                }
                KeyCode::Char(ch) => app
                    .view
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

pub(crate) fn submit_composer(app: &mut App, delivery: PromptDelivery, now_ms: u64) -> Vec<HubCommand> {
    app.view.sync_attachments_from_composer();
    let leading_slash = app.view.split_leading_tokens_for_slash();
    let raw_trimmed = app.view.composer_editor.text.trim().to_string();
    let (slash_prefix, slash_candidate) = match leading_slash {
        Some((prefix, slash)) => (Some(prefix), slash),
        None => (None, raw_trimmed.clone()),
    };
    if raw_trimmed.is_empty() && app.view.queued_attachments.is_empty() {
        return Vec::new();
    }
    if !slash_candidate.is_empty()
        && let Some(parsed) = parse_slash_command(&slash_candidate, &app.replica.available_commands)
    {
        let apply_post_slash = |app: &mut App, cmd: &SlashCommand, prefix: &Option<String>| {
            if let Some(pref) = prefix {
                if command_drains_attachments(cmd)
                    || matches!(
                        cmd,
                        SlashCommand::Attach(AttachCmd::Clear)
                            | SlashCommand::PotetoMode(
                                crate::commands::PotetoModeCmdAction::RunTask { .. }
                            )
                    )
                {
                    if matches!(cmd, SlashCommand::Attach(AttachCmd::Clear)) {
                        app.view.composer_editor.push_undo();
                    }
                    let _ = app.view.composer_editor.take_submitted();
                    app.view.composer_editor.enter_insert_mode();
                } else {
                    app.view.composer_editor.set_text(pref.clone());
                    app.view.composer_editor.cursor = app.view.composer_editor.text.len();
                    app.view.composer_editor.enter_insert_mode();
                    app.view.sync_attachments_from_composer();
                }
            } else {
                let _ = app.view.composer_editor.take_submitted();
                app.view.composer_editor.enter_insert_mode();
                if let Some(sid) = app.view.viewed_session_id().cloned() {
                    app.view.session_drafts.remove(&sid);
                }
            }
            app.view.scroll_offset_from_bottom = 0;
            app.view.history_pinned_msg_id = None;
        };
        let is_draft_send_cmd = |cmd: &SlashCommand| {
            matches!(
                cmd,
                SlashCommand::Attach(AttachCmd::Send { .. })
                    | SlashCommand::PotetoMode(
                        crate::commands::PotetoModeCmdAction::RunTask { .. }
                            | crate::commands::PotetoModeCmdAction::LockAndRunTask { .. }
                    )
            )
        };
        match parsed {
            Ok(cmd) => {
                let cmd = if delivery == PromptDelivery::SteerInterrupt {
                    match cmd {
                        crate::commands::SlashCommand::PotetoMode(
                            crate::commands::PotetoModeCmdAction::RunTask { task },
                        ) => crate::commands::SlashCommand::PotetoMode(
                            crate::commands::PotetoModeCmdAction::LockAndRunTask { task },
                        ),
                        other => other,
                    }
                } else {
                    cmd
                };
                if app.view.draft().is_some_and(|d| d.is_submitting()) && is_draft_send_cmd(&cmd) {
                    app.view.set_status_banner("Starting chat...", now_ms);
                    return Vec::new();
                }
                apply_post_slash(app, &cmd, &slash_prefix);
                return crate::input::slash::dispatch_slash_command(app, cmd, now_ms);
            }
            Err(err) => {
                if !slash_candidate.contains(char::is_whitespace)
                    && !slash_candidate[1..].contains('/')
                {
                    let matches = autocomplete_composer_slash_commands(
                        &slash_candidate,
                        &app.replica.available_commands,
                    );
                    if matches.len() == 1 {
                        let cmd_token = matches[0]
                            .0
                            .split_whitespace()
                            .next()
                            .unwrap_or(matches[0].0.as_str())
                            .to_string();
                        if let Some(resolved) =
                            parse_slash_command(&cmd_token, &app.replica.available_commands)
                        {
                            return match resolved {
                                Ok(cmd) => {
                                    if app.view.draft().is_some_and(|d| d.is_submitting())
                                        && is_draft_send_cmd(&cmd)
                                    {
                                        app.view.set_status_banner("Starting chat...", now_ms);
                                        return Vec::new();
                                    }
                                    apply_post_slash(app, &cmd, &slash_prefix);
                                    crate::input::slash::dispatch_slash_command(app, cmd, now_ms)
                                }
                                Err(_) => {
                                    app.view.composer_editor.push_undo();
                                    let next = match &slash_prefix {
                                        Some(pref) => format!("{pref}{cmd_token} "),
                                        None => format!("{cmd_token} "),
                                    };
                                    app.view.composer_editor.set_text(next);
                                    app.view.composer_editor.enter_insert_mode();
                                    app.view.sync_attachments_from_composer();
                                    Vec::new()
                                }
                            };
                        }
                    }
                }
                if let Some(pref) = slash_prefix {
                    app.view.composer_editor.set_text(pref);
                    app.view.composer_editor.cursor = app.view.composer_editor.text.len();
                    app.view.composer_editor.enter_insert_mode();
                    app.view.sync_attachments_from_composer();
                } else {
                    let _ = app.view.composer_editor.take_submitted();
                    app.view.composer_editor.enter_insert_mode();
                    if let Some(sid) = app.view.viewed_session_id().cloned() {
                        app.view.session_drafts.remove(&sid);
                    }
                }
                app.view.scroll_offset_from_bottom = 0;
                app.view.history_pinned_msg_id = None;
                let msg = if err.starts_with("Error:") {
                    err
                } else {
                    format!("Error: {err}")
                };
                app.view.set_status_banner(msg, now_ms);
                return Vec::new();
            }
        }
    }
    let (text, attachments) = app.view.preview_prompt_submission();
    if app.view.is_draft() {
        return crate::reduce::action::submit_draft_prompt(
            app,
            text,
            delivery,
            attachments,
            true,
            now_ms,
        );
    }
    let Some(sid) = app.view.viewed_session_id().cloned() else {
        app.view.set_status_banner(
            "Error: No active session. Press Alt+N or type /new.",
            now_ms,
        );
        return Vec::new();
    };
    if !text.starts_with('/')
        && !text.starts_with('!')
        && app
            .active_summary()
            .is_some_and(|s| crate::queries::sessions::is_untouched_home_session(&app.view, s))
    {
        app.modal = AppModal::HomeDirGuard { selected_idx: 0 };
        return Vec::new();
    }
    app.view.finish_prompt_submission();
    app.view.session_drafts.remove(&sid);
    app.view.attachment_drafts.remove(&sid);
    app.view.attachment_pool_drafts.remove(&sid);
    app.view.scroll_offset_from_bottom = 0;
    app.view.history_scroll = 0;
    app.view.history_cursor_idx = 0;
    app.view.history_pinned_msg_id = None;
    let client_msg_id = app.next_client_msg_id(now_ms);
    vec![HubCommand::SendPrompt {
        session_id: sid,
        req: SendPromptRequest {
            client_msg_id,
            text,
            delivery,
            attachments,
        },
    }]
}

pub(crate) fn handle_workspace_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    if app.view.fullscreen_btw {
        return handle_btw_key(app, key);
    }
    match app.view.focus {
        FocusPane::LeftSessions => {
            let cmds = handle_left_sidebar_key(app, key, now_ms);
            if app.modal.is_open() {
                app.view.cancel_divider_drag();
            }
            return cmds;
        }
        FocusPane::RightDock => {
            let cmds = handle_right_dock_key(app, key, now_ms);
            if app.modal.is_open() {
                app.view.cancel_divider_drag();
            }
            return cmds;
        }
        FocusPane::CenterComposer => {}
    }

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    match key.code {
        KeyCode::BackTab => return crate::reduce::action::cycle_active_mode(app),
        KeyCode::End if ctrl => {
            app.view.copy_tooltip = None;
            app.view.scroll_offset_from_bottom = 0;
            app.view.history_pinned_msg_id = None;
            return Vec::new();
        }
        KeyCode::PageUp => {
            app.view.copy_tooltip = None;
            app.view.history_pinned_msg_id = None;
            app.view.scroll_offset_from_bottom =
                app.view.scroll_offset_from_bottom.saturating_add(5);
            return Vec::new();
        }
        KeyCode::PageDown => {
            app.view.copy_tooltip = None;
            app.view.history_pinned_msg_id = None;
            app.view.scroll_offset_from_bottom =
                app.view.scroll_offset_from_bottom.saturating_sub(5);
            return Vec::new();
        }
        _ => {}
    }

    match app.view.composer_editor.vim_mode() {
        VimMode::Insert => match key.code {
            KeyCode::Esc => {
                if app.view.visual_select.is_active() {
                    app.view.visual_select.clear();
                    return Vec::new();
                }
                app.view.composer_editor.enter_normal_mode();
                Vec::new()
            }
            KeyCode::Char('v') | KeyCode::Char('V')
                if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                crate::input::paste::read_clipboard_cmd(app, false, false)
            }
            KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                app.view.composer_editor.insert_newline();
                Vec::new()
            }
            KeyCode::Enter if shift => {
                app.view.composer_editor.insert_newline();
                Vec::new()
            }
            KeyCode::Tab => {
                let (prefix, slash_candidate) = match app.view.split_leading_tokens_for_slash() {
                    Some((pref, slash)) => (Some(pref), slash),
                    None => (
                        None,
                        app.view.composer_editor.text.trim_start().to_string(),
                    ),
                };
                if slash_candidate.starts_with('/')
                    && !slash_candidate.contains(char::is_whitespace)
                    && !slash_candidate[1..].contains('/')
                {
                    let matches = autocomplete_composer_slash_commands(
                        &slash_candidate,
                        &app.replica.available_commands,
                    );
                    if let Some((usage, _)) = matches.first() {
                        let cmd_name =
                            usage.split_whitespace().next().unwrap_or(usage.as_str());
                        let next = match prefix {
                            Some(pref) => format!("{pref}{cmd_name} "),
                            None => format!("{cmd_name} "),
                        };
                        app.view.composer_editor.set_text(next);
                        app.view.composer_editor.enter_insert_mode();
                        app.view.sync_attachments_from_composer();
                    }
                }
                Vec::new()
            }
            KeyCode::Enter => submit_composer(app, PromptDelivery::ImmediateOrQueue, now_ms),
            KeyCode::Up
                if !ctrl
                    && !shift
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && app.view.composer_editor.is_empty()
                    && app.view.composer_editor.history_idx.is_none()
                    && app
                        .active_summary()
                        .is_some_and(|s| !s.queued_prompts.is_empty()) =>
            {
                crate::reduce::action::queue_action_active(app, QueueActionRequest::PopLast)
            }
            _ => {
                if !crate::input::keymap::apply_readline_key(
                    &mut app.view.composer_editor,
                    key,
                    app.view.kitty_enhanced,
                ) && let KeyCode::Char(ch) = key.code
                    && !ctrl
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && !ch.is_control()
                {
                    app.view.composer_editor.insert_char(ch);
                }
                app.view.sync_attachments_from_composer();
                Vec::new()
            }
        },
        VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
            if ctrl {
                return match key.code {
                    KeyCode::Char('r') | KeyCode::Char('R') => {
                        app.view.composer_editor.redo();
                        app.view.sync_attachments_from_composer();
                        Vec::new()
                    }
                    KeyCode::Char('u') | KeyCode::Char('U') => {
                        app.view.copy_tooltip = None;
                        app.view.history_pinned_msg_id = None;
                        app.view.scroll_offset_from_bottom =
                            app.view.scroll_offset_from_bottom.saturating_add(10);
                        Vec::new()
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') => {
                        app.view.copy_tooltip = None;
                        app.view.history_pinned_msg_id = None;
                        app.view.scroll_offset_from_bottom =
                            app.view.scroll_offset_from_bottom.saturating_sub(10);
                        Vec::new()
                    }
                    KeyCode::Char('b') | KeyCode::Char('B') => {
                        app.view.copy_tooltip = None;
                        app.view.history_pinned_msg_id = None;
                        app.view.scroll_offset_from_bottom =
                            app.view.scroll_offset_from_bottom.saturating_add(20);
                        Vec::new()
                    }
                    KeyCode::Char('f') | KeyCode::Char('F') => {
                        app.view.copy_tooltip = None;
                        app.view.history_pinned_msg_id = None;
                        app.view.scroll_offset_from_bottom =
                            app.view.scroll_offset_from_bottom.saturating_sub(20);
                        Vec::new()
                    }
                    _ => Vec::new(),
                };
            }
            match key.code {
                KeyCode::Esc => {
                    if matches!(
                        app.view.composer_editor.vim_mode(),
                        VimMode::VisualChar | VimMode::VisualLine
                    ) {
                        app.view.composer_editor.enter_normal_mode();
                    } else {
                        app.view.composer_editor.reset_transient_vim_state();
                    }
                    Vec::new()
                }
                KeyCode::Enter => {
                    submit_composer(app, PromptDelivery::ImmediateOrQueue, now_ms)
                }
                KeyCode::Left => {
                    let _ = app.view.composer_editor.handle_vim_key('h');
                    Vec::new()
                }
                KeyCode::Right => {
                    let _ = app.view.composer_editor.handle_vim_key('l');
                    Vec::new()
                }
                KeyCode::Up => {
                    let _ = app.view.composer_editor.handle_vim_key('k');
                    Vec::new()
                }
                KeyCode::Down => {
                    let _ = app.view.composer_editor.handle_vim_key('j');
                    Vec::new()
                }
                KeyCode::Char(ch) => {
                    let out = app.view.composer_editor.handle_vim_key(ch);
                    app.view.sync_attachments_from_composer();
                    if out.center_transcript_bottom {
                        app.view.copy_tooltip = None;
                        app.view.scroll_offset_from_bottom = 0;
                        app.view.history_pinned_msg_id = None;
                    }
                    if out.toggle_details {
                        if let Some((key, def_open)) = app.view.last_detail_key.clone() {
                            app.toggle_detail(&key, def_open);
                        } else {
                            app.view.details_expanded = !app.view.details_expanded;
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
