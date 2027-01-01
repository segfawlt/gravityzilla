use std::path::PathBuf;

use agy_protocol::wire::BtwActionRequest;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::{App, HubCommand};
use crate::markdown::LinkTarget;
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{
    ClientViewState, FocusPane, HistoryHit, HoveredLink, PaneDragSelection, PaneId, RightDockMode,
    RightDockTabHit, TriageEditorHit,
};
use crate::widgets::picker_state::PickerConfigTab;

pub(crate) fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

pub fn handle_mouse(app: &mut App, mouse: MouseEvent) -> Vec<HubCommand> {
    app.handle_mouse_at(mouse, 0)
}

pub fn handle_mouse_at(app: &mut App, mouse: MouseEvent, now_ms: u64) -> Vec<HubCommand> {
    let was_hidden = crate::reduce::server::chat_is_hidden_by_overlay(&app.view);
    let mut cmds = handle_mouse_at_inner(app, mouse, now_ms);
    crate::reduce::server::maybe_append_revealed_mark_read(app, was_hidden, &mut cmds);
    app.view.sync_status_banner_timer(now_ms);
    cmds
}

fn handle_mouse_at_inner(app: &mut App, mouse: MouseEvent, now_ms: u64) -> Vec<HubCommand> {
    let col = mouse.column;
    let row = mouse.row;
    match mouse.kind {
        MouseEventKind::Moved => {
            app.view.last_mouse_pos = Some((col, row));
            let over_toast = app
                .view
                .hit_map
                .toast_rects
                .iter()
                .any(|r| rect_contains(*r, col, row));
            if app.modal.is_open()
                || app.view.fullscreen_board
                || app.view.drag_selection.active
                || app.view.divider_drag.is_some()
                || over_toast
            {
                app.view.hovered_link = None;
            } else {
                app.view.hovered_link = app
                    .view
                    .hit_map
                    .link_hitboxes
                    .iter()
                    .find(|h| rect_contains(h.rect, col, row))
                    .map(|h| HoveredLink {
                        rect: h.rect,
                        pane: h.pane,
                        bounds: h.bounds,
                        target: h.target.clone(),
                        can_open: h.can_open,
                    });
            }
            Vec::new()
        }
        MouseEventKind::Down(MouseButton::Right) => {
            app.view.drag_selection.active = false;
            app.view.cancel_divider_drag();
            if app.modal.is_open()
                || app.view.fullscreen_board
                || app
                    .view
                    .hit_map
                    .toast_rects
                    .iter()
                    .any(|r| rect_contains(*r, col, row))
            {
                return Vec::new();
            }
            if let Some(hit) = app
                .view
                .hit_map
                .link_hitboxes
                .iter()
                .find(|h| rect_contains(h.rect, col, row))
                .cloned()
            {
                let active_cwd =
                    crate::queries::sessions::active_cwd(&app.replica, &app.view);
                let copy_text = crate::terminal_io::format_link_copy_text(
                    &hit.target,
                    active_cwd,
                    app.view.home_dir.as_deref(),
                );
                app.view.pending_copy_anchor = Some((col, row, hit.bounds));
                app.view.pending_copied_code_block = None;
                app.view.pending_link_click = None;
                return vec![HubCommand::CopyOsc52(copy_text)];
            }
            Vec::new()
        }
        MouseEventKind::Down(MouseButton::Left) => {
            app.view.drag_selection.active = false;
            app.view.pending_copy_anchor = None;
            app.view.pending_copied_code_block = None;
            app.view.pending_link_click = None;
            if app.modal.is_open() {
                app.view.cancel_divider_drag();
                match &mut app.modal {
                    AppModal::Leader { .. } => {
                        if app
                            .view
                            .hit_map
                            .leader_modal_rect
                            .is_some_and(|r| !rect_contains(r, col, row))
                        {
                            app.modal = AppModal::None;
                            return Vec::new();
                        }
                        let hit = app
                            .view
                            .hit_map
                            .leader_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, ev)| *ev);
                        if let Some(ev) = hit {
                            return crate::input::modals::handle_leader_key(app, ev, now_ms);
                        }
                    }
                    AppModal::HomeDirGuard { selected_idx } => {
                        let hit = app
                            .view
                            .hit_map
                            .home_guard_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            *selected_idx = idx;
                            return crate::input::modals::confirm_home_dir_guard_choice(app, idx, now_ms);
                        }
                    }
                    AppModal::NewChat { selected_idx } => {
                        if app
                            .view
                            .hit_map
                            .new_chat_modal_rect
                            .is_some_and(|r| !rect_contains(r, col, row))
                        {
                            app.modal = AppModal::None;
                            return Vec::new();
                        }
                        let hit = app
                            .view
                            .hit_map
                            .new_chat_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            *selected_idx = idx;
                            return crate::input::modals::confirm_new_chat_choice(app, idx, now_ms);
                        }
                    }
                    AppModal::FolderPicker(_) => {
                        if app
                            .view
                            .hit_map
                            .folder_modal_rect
                            .is_some_and(|r| !rect_contains(r, col, row))
                        {
                            return crate::input::modals::close_folder_picker(app, now_ms);
                        }
                        if let Some(to_browse) = app
                            .view
                            .hit_map
                            .folder_tab_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, b)| *b)
                        {
                            return crate::input::modals::toggle_folder_picker_tab(
                                app,
                                Some(to_browse),
                            );
                        }
                        if let Some(pidx) = app
                            .view
                            .hit_map
                            .folder_parent_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx)
                        {
                            let target = match &app.modal {
                                AppModal::FolderPicker(fp) => fp
                                    .parent_entries
                                    .get(pidx)
                                    .map(|e| (e.path.clone(), e.name.clone())),
                                _ => None,
                            };
                            if let Some((path, _)) = target {
                                return crate::input::modals::navigate_browse_dir(
                                    app, path, None, None,
                                );
                            }
                            return Vec::new();
                        }
                        let hit = app
                            .view
                            .hit_map
                            .folder_row_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            let (is_dbl, is_browse) = match &mut app.modal {
                                AppModal::FolderPicker(fp) => {
                                    let is_dbl = fp.last_click.is_some_and(|(pi, pt)| {
                                        pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                    });
                                    let is_browse =
                                        fp.tab == crate::state::modal::FolderPickerTab::Browse;
                                    if is_browse {
                                        fp.browse_selected_idx = idx;
                                    } else {
                                        fp.selected_idx = idx;
                                    }
                                    fp.last_click = Some((idx, now_ms));
                                    (is_dbl, is_browse)
                                }
                                _ => return Vec::new(),
                            };
                            if is_dbl {
                                return crate::input::modals::confirm_selected_folder_picker(
                                    app, now_ms,
                                );
                            }
                            if is_browse {
                                return crate::input::modals::sync_or_fetch_browse_preview(app);
                            }
                        }
                    }
                    AppModal::SessionSwitcher { last_click, .. } => {
                        let hit = app
                            .view
                            .hit_map
                            .switcher_row_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            let is_dbl = last_click.is_some_and(|(pi, pt)| {
                                pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                            });
                            app.view.switcher.selected_idx = idx;
                            *last_click = Some((idx, now_ms));
                            if is_dbl {
                                let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
                                return crate::input::modals::activate_selected_switcher_item(app, &items, now_ms);
                            }
                        }
                    }
                    AppModal::ModelPicker(mp) => {
                        let hit = app
                            .view
                            .hit_map
                            .picker_row_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            let is_dbl = mp.last_click.is_some_and(|(pi, pt)| {
                                pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                            });
                            mp.last_click = Some((idx, now_ms));
                            if mp.config_mode && mp.config_tab == PickerConfigTab::Providers {
                                mp.provider_cursor_idx = idx;
                            } else {
                                mp.selected_idx = idx;
                                let cm = mp.config_mode;
                                if is_dbl && !cm {
                                    return crate::input::modals::handle_picker_key(app, KeyEvent::new(
                                        KeyCode::Enter,
                                        KeyModifiers::NONE,
                                    ));
                                }
                            }
                        }
                    }
                    AppModal::TriageEditor(te) => {
                        let hit = app
                            .view
                            .hit_map
                            .triage_editor_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, h)| *h);
                        match hit {
                            Some(TriageEditorHit::Parked) => {
                                te.active_field = TriageEditorField::Parked;
                                te.parked = !te.parked;
                                te.error_notice = None;
                            }
                            Some(TriageEditorHit::Cluster) => {
                                te.active_field = TriageEditorField::Cluster;
                            }
                            Some(TriageEditorHit::WaitingRow(idx)) => {
                                te.active_field = TriageEditorField::WaitingOn;
                                if let Some((cid, _)) = te.candidate_sessions.get(idx) {
                                    te.waiting_cursor_idx = idx;
                                    if te.waiting_on.contains(cid) {
                                        te.waiting_on.remove(cid);
                                    } else {
                                        te.waiting_on.insert(cid.clone());
                                    }
                                    te.error_notice = None;
                                }
                            }
                            None => {}
                        }
                    }
                    AppModal::Usage(us) => {
                        let in_modal = app
                            .view
                            .hit_map
                            .usage_modal_rect
                            .is_some_and(|r| rect_contains(r, col, row));
                        if !in_modal {
                            app.modal = AppModal::None;
                            return Vec::new();
                        }
                        if let Some((_, idx)) = app
                            .view
                            .hit_map
                            .usage_row_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                        {
                            us.cursor_idx = *idx;
                        }
                    }
                    AppModal::Elicitation { .. } => {
                        let hit = app
                            .view
                            .hit_map
                            .elicitation_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, h)| *h);
                        if let Some(h) = hit {
                            return crate::input::modals::handle_elicitation_click(app, h);
                        }
                    }
                    _ => {}
                }
                return Vec::new();
            }

            if app
                .view
                .hit_map
                .toast_rects
                .iter()
                .any(|r| rect_contains(*r, col, row))
            {
                return Vec::new();
            }

            if app.view.leader_pinned {
                let rail_hit = app
                    .view
                    .hit_map
                    .leader_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .map(|(_, ev)| *ev);
                if let Some(ev) = rail_hit {
                    return crate::input::modals::handle_leader_key(app, ev, now_ms);
                }
            }

            let rule_hit = [
                (
                    crate::state::view::DividerDragSide::Left,
                    app.view.hit_map.left_rule_rect,
                ),
                (
                    crate::state::view::DividerDragSide::Right,
                    app.view.hit_map.right_rule_rect,
                ),
            ]
            .into_iter()
            .find_map(|(side, opt)| opt.filter(|r| rect_contains(*r, col, row)).map(|_| side));
            if let Some(side) = rule_hit {
                let is_dbl = app.view.last_divider_click.is_some_and(|(ps, pt)| {
                    ps == side && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                });
                if is_dbl {
                    let changed = match side {
                        crate::state::view::DividerDragSide::Left => app
                            .view
                            .ui_config
                            .session_mux
                            .sidebar_width
                            .take()
                            .is_some(),
                        crate::state::view::DividerDragSide::Right => app
                            .view
                            .ui_config
                            .margin_overview
                            .sidebar_width
                            .take()
                            .is_some(),
                    };
                    app.view.divider_drag = None;
                    app.view.divider_drag_origin = None;
                    app.view.divider_width_dirty = false;
                    app.view.last_divider_click = None;
                    if changed {
                        app.view.ui_config.normalize();
                        return vec![HubCommand::PostConfig(Box::new(
                            app.view.ui_config.clone(),
                        ))];
                    }
                    return Vec::new();
                }
                let origin = match side {
                    crate::state::view::DividerDragSide::Left => {
                        app.view.ui_config.session_mux.sidebar_width
                    }
                    crate::state::view::DividerDragSide::Right => {
                        app.view.ui_config.margin_overview.sidebar_width
                    }
                };
                app.view.divider_drag = Some(side);
                app.view.divider_drag_origin = Some(origin);
                app.view.divider_width_dirty = false;
                app.view.last_divider_click = Some((side, now_ms));
                return Vec::new();
            }

            if app
                .view
                .hit_map
                .elicitation_collapsed_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                if let Some(req) =
                    crate::ui::question_dock::active_collapsed_elicitation(&app.replica, &app.view)
                        .cloned()
                {
                    crate::reduce::action::expand_elicitation_modal(app, &req);
                }
                return Vec::new();
            }

            if app
                .view
                .hit_map
                .usage_hud_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                return crate::reduce::action::open_usage_modal(app, now_ms);
            }
            if app
                .view
                .hit_map
                .scroll_pill_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                app.view.scroll_offset_from_bottom = 0;
                app.view.history_pinned_msg_id = None;
                return Vec::new();
            }
            if let Some((idx, (_, code))) = app
                .view
                .hit_map
                .code_copy_hitboxes
                .iter()
                .enumerate()
                .find(|(_, (r, _))| rect_contains(*r, col, row))
            {
                app.view.pending_copied_code_block = app
                    .view
                    .hit_map
                    .code_copy_block_ids
                    .get(idx)
                    .filter(|id| !id.is_empty())
                    .cloned();
                return vec![HubCommand::CopyOsc52(code.clone())];
            }
            if let Some((_, key, def_open)) = app
                .view
                .hit_map
                .details_hitboxes
                .iter()
                .find(|(r, _, _)| rect_contains(*r, col, row))
                .cloned()
            {
                app.toggle_detail(&key, def_open);
                return Vec::new();
            }
            if let Some((_, hit)) = app
                .view
                .hit_map
                .dock_tab_hitboxes
                .iter()
                .find(|(r, _)| rect_contains(*r, col, row))
                .cloned()
            {
                return match hit {
                    RightDockTabHit::Overview => {
                        app.view.right_dock_mode = RightDockMode::Margin;
                        app.set_focus(FocusPane::RightDock);
                        Vec::new()
                    }
                    RightDockTabHit::History => {
                        app.view.right_dock_mode = RightDockMode::History;
                        app.set_focus(FocusPane::RightDock);
                        Vec::new()
                    }
                    RightDockTabHit::Btw => {
                        app.view.right_dock_mode = RightDockMode::Btw;
                        app.set_focus(FocusPane::RightDock);
                        Vec::new()
                    }
                    RightDockTabHit::SelectBtwTab(ti) => {
                        app.view.right_dock_mode = RightDockMode::Btw;
                        app.set_focus(FocusPane::RightDock);
                        if let Some(sid) = app.view.viewed_session_id().cloned()
                            && let Some(tab) = app
                                .replica
                                .active_detail
                                .as_ref()
                                .filter(|d| d.summary.id == sid)
                                .and_then(|d| d.btw_tabs.get(ti))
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
                        app.view.right_dock_mode = RightDockMode::Btw;
                        app.set_focus(FocusPane::RightDock);
                        app.view
                            .viewed_session_id()
                            .cloned()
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
            if !app.view.fullscreen_board
                && !app.view.fullscreen_btw
                && app.view.right_dock_mode == RightDockMode::History
                && let Some((_, hhit)) = app
                    .view
                    .hit_map
                    .history_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .copied()
            {
                app.set_focus(FocusPane::RightDock);
                return match hhit {
                    HistoryHit::Revert => {
                        crate::ui::history_dock::history_trigger_revert(app, now_ms)
                    }
                    HistoryHit::Redo => {
                        crate::ui::history_dock::history_trigger_redo(app, now_ms)
                    }
                    HistoryHit::Latest => {
                        crate::ui::history_dock::history_jump_latest(app);
                        Vec::new()
                    }
                    HistoryHit::CueUp => {
                        let step = app
                            .view
                            .hit_map
                            .pane_rects[2]
                            .height
                            .saturating_sub(3)
                            .max(1) as usize;
                        app.view.history_scroll = app.view.history_scroll.saturating_sub(step);
                        Vec::new()
                    }
                    HistoryHit::CueDown(next_top) => {
                        app.view.history_scroll = next_top;
                        Vec::new()
                    }
                    HistoryHit::Reuse(idx) => {
                        app.view.history_cursor_idx = idx;
                        crate::ui::history_dock::history_reuse_prompt(app, idx);
                        Vec::new()
                    }
                    HistoryHit::Jump(idx) => {
                        app.view.history_cursor_idx = idx;
                        crate::ui::history_dock::history_jump_to_prompt(app, idx, now_ms);
                        Vec::new()
                    }
                };
            }
            if app.view.fullscreen_board {
                if app.view.board_margin_peek_open
                    && app.view.hit_map.board_margin_peek_rect.is_some()
                {
                    if app
                        .view
                        .hit_map
                        .board_margin_peek_rect
                        .is_some_and(|r| rect_contains(r, col, row))
                    {
                        return Vec::new();
                    }
                    app.view.board_margin_peek_open = false;
                    app.view.board_margin_scroll = 0;
                    return Vec::new();
                }
                if app.view.board_margin_peek_open
                    && app.view.hit_map.board_margin_docked
                    && app
                        .view
                        .hit_map
                        .board_margin_rect
                        .is_some_and(|r| rect_contains(r, col, row))
                {
                    return Vec::new();
                }
                if let Some(toggle_rect) = app.view.hit_map.board_parked_toggle
                    && rect_contains(toggle_rect, col, row)
                {
                    return crate::input::board::toggle_board_parked_view(app, now_ms);
                }
                if let Some(repo_key) = app
                    .view
                    .hit_map
                    .board_repos
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .map(|(_, rk)| rk.clone())
                {
                    if !app.view.board_folded_repos.remove(&repo_key) {
                        app.view.board_folded_repos.insert(repo_key);
                    }
                    return Vec::new();
                }
                if let Some(target_sid) = app
                    .view
                    .hit_map
                    .board_cards
                    .iter()
                    .find(|(r, _, _)| rect_contains(*r, col, row))
                    .map(|(_, _, sid)| sid.clone())
                {
                    if app
                        .replica
                        .sessions
                        .get(&target_sid)
                        .is_some_and(|s| s.lifecycle.is_active())
                    {
                        app.view.board_cursor_id = Some(target_sid.clone());
                        return crate::input::board::open_board_session(
                            app,
                            &target_sid,
                            true,
                            now_ms,
                        );
                    }
                    return Vec::new();
                }
                return Vec::new();
            }

            if let Some(target_sid) = app
                .view
                .hit_map
                .left_close_hitboxes
                .iter()
                .find(|(r, _)| rect_contains(*r, col, row))
                .map(|(_, sid)| sid.clone())
            {
                let Some(s) = app
                    .replica
                    .sessions
                    .get(&target_sid)
                    .filter(|s| {
                        s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                    })
                    .cloned()
                else {
                    return Vec::new();
                };
                if let Some(idx) = app
                    .sidebar_sessions(now_ms)
                    .iter()
                    .position(|sess| sess.id == target_sid)
                {
                    app.view.left_cursor_idx = idx;
                }
                app.view.visual_select.clear();
                app.view.frozen_slots.freeze(now_ms);
                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                    crate::reduce::action::open_confirm_delete(
                        app,
                        s.id.clone(),
                        s.title.clone(),
                        s.rev,
                    );
                    return Vec::new();
                }
                return crate::reduce::action::explicit_close_targets(app, vec![s]);
            }

            if let Some(target_sid) = app
                .view
                .hit_map
                .left_card_hitboxes
                .iter()
                .find(|(r, _)| rect_contains(*r, col, row))
                .map(|(_, sid)| sid.clone())
            {
                if let Some(idx) = app
                    .sidebar_sessions(now_ms)
                    .iter()
                    .position(|s| s.id == target_sid)
                {
                    app.view.left_cursor_idx = idx;
                }
                app.view.visual_select.clear();
                app.set_focus(FocusPane::LeftSessions);
                if app.replica.sessions.get(&target_sid).is_some_and(|s| {
                    s.lifecycle.is_active() && !app.view.frozen_slots.is_tombstoned(&s.id)
                }) {
                    return crate::reduce::server::select_viewed_session(app, &target_sid, now_ms);
                }
                return Vec::new();
            }

            let pane_info = [
                (0usize, PaneId::LeftSessions, FocusPane::LeftSessions),
                (1usize, PaneId::CenterChat, FocusPane::CenterComposer),
                (2usize, PaneId::RightMargin, FocusPane::RightDock),
            ]
            .into_iter()
            .find_map(|(i, id, fp)| {
                let r = app.view.hit_map.pane_rects[i];
                rect_contains(r, col, row).then_some((id, r, fp))
            });
            if let Some((pane_id, rect, fp)) = pane_info {
                if fp == FocusPane::LeftSessions && app.view.focus != FocusPane::LeftSessions {
                    crate::reduce::action::focus_left_sidebar(app, now_ms);
                } else {
                    app.set_focus(fp);
                }
                let pane_idx = ClientViewState::pane_index(pane_id);
                let vis_start = app.view.hit_map.pane_visible_start[pane_idx];
                if let Some(sel) = PaneDragSelection::begin_at(pane_id, rect, col, row, vis_start) {
                    app.view.drag_selection = sel;
                }
                app.view.pending_link_click = app
                    .view
                    .hit_map
                    .link_hitboxes
                    .iter()
                    .find(|h| rect_contains(h.rect, col, row))
                    .cloned();
            }
            Vec::new()
        }
        MouseEventKind::Down(MouseButton::Middle) => {
            app.view.drag_selection.active = false;
            app.view.cancel_divider_drag();
            Vec::new()
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if app.modal.is_open() {
                app.view.cancel_divider_drag();
                app.view.drag_selection.active = false;
                return Vec::new();
            }
            if let Some(side) = app.view.divider_drag {
                let min_center = 36u16;
                match side {
                    crate::state::view::DividerDragSide::Left => {
                        let (Some(left_slot), Some(_)) = (
                            app.view.hit_map.slot_left,
                            app.view.hit_map.left_rule_rect,
                        ) else {
                            app.view.cancel_divider_drag();
                            return Vec::new();
                        };
                        let center_slot = app.view.hit_map.slot_center;
                        let span = (center_slot.x + center_slot.width).saturating_sub(left_slot.x);
                        let max_allowed = span.saturating_sub(min_center + 1).clamp(
                            agy_protocol::config_dto::SIDEBAR_LEFT_MIN_WIDTH,
                            agy_protocol::config_dto::SIDEBAR_LEFT_MAX_WIDTH,
                        );
                        let new_w = col.saturating_sub(left_slot.x).clamp(
                            agy_protocol::config_dto::SIDEBAR_LEFT_MIN_WIDTH,
                            max_allowed,
                        );
                        if app.view.ui_config.session_mux.sidebar_width != Some(new_w) {
                            app.view.ui_config.session_mux.sidebar_width = Some(new_w);
                            app.view.divider_width_dirty = true;
                            app.view.last_divider_click = None;
                        }
                    }
                    crate::state::view::DividerDragSide::Right => {
                        let (Some(right_slot), Some(_)) = (
                            app.view.hit_map.slot_right,
                            app.view.hit_map.right_rule_rect,
                        ) else {
                            app.view.cancel_divider_drag();
                            return Vec::new();
                        };
                        let center_slot = app.view.hit_map.slot_center;
                        let right_outer_edge = right_slot.x + right_slot.width;
                        let span = right_outer_edge.saturating_sub(center_slot.x);
                        let max_allowed = span.saturating_sub(min_center + 1).clamp(
                            agy_protocol::config_dto::SIDEBAR_RIGHT_MIN_WIDTH,
                            agy_protocol::config_dto::SIDEBAR_RIGHT_MAX_WIDTH,
                        );
                        let raw_w = right_outer_edge.saturating_sub(col.saturating_add(1));
                        let new_w = raw_w.clamp(
                            agy_protocol::config_dto::SIDEBAR_RIGHT_MIN_WIDTH,
                            max_allowed,
                        );
                        if app.view.ui_config.margin_overview.sidebar_width != Some(new_w) {
                            app.view.ui_config.margin_overview.sidebar_width = Some(new_w);
                            app.view.divider_width_dirty = true;
                            app.view.last_divider_click = None;
                        }
                    }
                }
                return Vec::new();
            }
            if app.view.drag_selection.active {
                let pane = app.view.drag_selection.pane;
                let pane_idx = ClientViewState::pane_index(pane);
                let live_bounds = app.view.hit_map.pane_rects[pane_idx];
                let bounds = if live_bounds.width > 0
                    && live_bounds.height > 0
                    && live_bounds.x == app.view.drag_selection.bounds.x
                    && live_bounds.width == app.view.drag_selection.bounds.width
                {
                    app.view.drag_selection.bounds = live_bounds;
                    live_bounds
                } else {
                    app.view.drag_selection.active = false;
                    return Vec::new();
                };
                let max_col = bounds.x.saturating_add(bounds.width.saturating_sub(1));
                let max_row = bounds.y.saturating_add(bounds.height.saturating_sub(1));
                let clamped_col = col.clamp(bounds.x, max_col);
                let clamped_row = row.clamp(bounds.y, max_row);
                let edge = if row < bounds.y {
                    -1isize
                } else if row > max_row {
                    1isize
                } else {
                    0isize
                };
                let no_scroll_drag = pane == PaneId::LeftSessions
                    || (pane == PaneId::RightMargin
                        && app.view.right_dock_mode == RightDockMode::History);
                let will_edge_scroll = edge != 0 && !no_scroll_drag;
                if !app.view.drag_selection.has_dragged
                    && !will_edge_scroll
                    && clamped_col == app.view.drag_selection.anchor_col
                    && clamped_row == app.view.drag_selection.anchor_row
                {
                    return Vec::new();
                }
                if will_edge_scroll {
                    crate::reduce::action::scroll_by(app, edge, bounds.x, bounds.y);
                }
                let vis_start = app.view.projected_pane_visible_start(pane);
                let doc_len = app.view.hit_map.pane_doc_lines[pane_idx].len();
                let _ = app
                    .view
                    .drag_selection
                    .update_drag_at(col, row, vis_start, doc_len);
                if app.view.drag_selection.is_dragged() {
                    app.view.pending_link_click = None;
                    app.view.hovered_link = None;
                }
            }
            Vec::new()
        }
        MouseEventKind::Up(MouseButton::Left) => {
            let pending_link = app.view.pending_link_click.take();
            if app.modal.is_open() {
                app.view.cancel_divider_drag();
                app.view.drag_selection.active = false;
                return Vec::new();
            }
            if let Some(side) = app.view.divider_drag.take() {
                let origin = app.view.divider_drag_origin.take();
                if app.view.divider_width_dirty {
                    app.view.divider_width_dirty = false;
                    app.view.last_divider_click = None;
                    let current = match side {
                        crate::state::view::DividerDragSide::Left => {
                            app.view.ui_config.session_mux.sidebar_width
                        }
                        crate::state::view::DividerDragSide::Right => {
                            app.view.ui_config.margin_overview.sidebar_width
                        }
                    };
                    if Some(current) != origin {
                        app.view.ui_config.normalize();
                        return vec![HubCommand::PostConfig(Box::new(
                            app.view.ui_config.clone(),
                        ))];
                    }
                }
                return Vec::new();
            }
            let was_dragged = app.view.drag_selection.is_dragged();
            if app.view.drag_selection.active {
                let pane = app.view.drag_selection.pane;
                let pane_idx = ClientViewState::pane_index(pane);
                let sel_bounds = app.view.drag_selection.bounds;
                let (release_col, release_row, selected) = if app.view.drag_selection.has_dragged {
                    let vis_start = app.view.projected_pane_visible_start(pane);
                    let doc_len = app.view.hit_map.pane_doc_lines[pane_idx].len();
                    let _ = app
                        .view
                        .drag_selection
                        .update_drag_at(col, row, vis_start, doc_len);
                    let selected = if app.view.drag_selection.is_dragged() {
                        let source = if app.view.hit_map.pane_doc_lines[pane_idx].is_empty() {
                            &app.view.hit_map.pane_lines[pane_idx]
                        } else {
                            &app.view.hit_map.pane_doc_lines[pane_idx]
                        };
                        app.view.drag_selection.extract_text(source)
                    } else {
                        String::new()
                    };
                    (
                        app.view.drag_selection.head_col,
                        app.view.drag_selection.head_row,
                        selected,
                    )
                } else {
                    (
                        app.view.drag_selection.head_col,
                        app.view.drag_selection.head_row,
                        String::new(),
                    )
                };
                app.view.drag_selection.active = false;
                if selected.chars().any(|c| !c.is_whitespace()) {
                    app.view.pending_copy_anchor = Some((release_col, release_row, sel_bounds));
                    return vec![HubCommand::CopyOsc52(selected)];
                }
            }
            if !was_dragged
                && !app.view.fullscreen_board
                && let Some(hit) = pending_link
                && rect_contains(hit.rect, col, row)
            {
                let raw_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view);
                let active_cwd = if raw_cwd.is_empty() {
                    app.view.default_cwd.clone()
                } else {
                    raw_cwd.to_string()
                };
                if app.view.is_remote && matches!(hit.target, LinkTarget::File { .. }) {
                    let copy_text = crate::terminal_io::format_link_copy_text(
                        &hit.target,
                        &active_cwd,
                        app.view.home_dir.as_deref(),
                    );
                    app.view.pending_copy_anchor = Some((col, row, hit.bounds));
                    app.view
                        .set_status_banner("Remote session — copied host path", now_ms);
                    return vec![HubCommand::CopyOsc52(copy_text)];
                }
                return vec![HubCommand::OpenLink {
                    target: hit.target,
                    cwd: (!active_cwd.is_empty()).then(|| PathBuf::from(active_cwd)),
                    is_remote: app.view.is_remote,
                }];
            }
            Vec::new()
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            app.view.pending_link_click = None;
            app.view.hovered_link = None;
            let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                -3isize
            } else {
                3isize
            };
            if app.view.fullscreen_board && !app.modal.is_open() {
                app.view.copy_tooltip = None;
                let scroll_margin = app.view.board_margin_peek_open
                    && (app.view.hit_map.board_margin_peek_rect.is_some()
                        || (app.view.hit_map.board_margin_docked
                            && app
                                .view
                                .hit_map
                                .board_margin_rect
                                .is_some_and(|r| rect_contains(r, col, row))));
                if scroll_margin {
                    app.view.board_margin_scroll = if delta < 0 {
                        app.view.board_margin_scroll.saturating_sub(3)
                    } else {
                        app.view.board_margin_scroll.saturating_add(3)
                    };
                } else {
                    let base = app.view.hit_map.board_rendered_scroll_y;
                    app.view.board_scroll_follow_cursor = false;
                    app.view.board_scroll_y = if delta < 0 {
                        base.saturating_sub(3)
                    } else {
                        base.saturating_add(3).min(app.view.hit_map.board_max_scroll_y)
                    };
                }
            } else if app.view.drag_selection.active && !app.modal.is_open() {
                app.view.copy_tooltip = None;
                let pane = app.view.drag_selection.pane;
                let pane_idx = ClientViewState::pane_index(pane);
                let b = app.view.hit_map.pane_rects[pane_idx];
                if b.width == 0
                    || b.height == 0
                    || b.x != app.view.drag_selection.bounds.x
                    || b.width != app.view.drag_selection.bounds.width
                {
                    app.view.drag_selection.active = false;
                    crate::reduce::action::scroll_by(app, delta, col, row);
                } else if pane == PaneId::LeftSessions
                    || (pane == PaneId::RightMargin
                        && app.view.right_dock_mode == RightDockMode::History)
                {
                    app.view.drag_selection.active = false;
                    crate::reduce::action::scroll_by(app, delta, b.x, b.y);
                } else {
                    app.view.drag_selection.bounds = b;
                    let prev_vis_start = app.view.projected_pane_visible_start(pane);
                    crate::reduce::action::scroll_by(app, delta, b.x, b.y);
                    let vis_start = app.view.projected_pane_visible_start(pane);
                    let doc_len = app.view.hit_map.pane_doc_lines[pane_idx].len();
                    if vis_start != prev_vis_start {
                        app.view.drag_selection.has_dragged = true;
                    }
                    let _ = app
                        .view
                        .drag_selection
                        .update_drag_at(col, row, vis_start, doc_len);
                }
            } else {
                crate::reduce::action::scroll_by(app, delta, col, row);
            }
            if matches!(
                &app.modal,
                AppModal::FolderPicker(fp)
                    if fp.tab == crate::state::modal::FolderPickerTab::Browse
            ) {
                return crate::input::modals::sync_or_fetch_browse_preview(app);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}
