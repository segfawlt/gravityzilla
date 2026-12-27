use agy_protocol::wire::BtwActionRequest;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::{App, HubCommand};
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{FocusPane, PaneDragSelection, PaneId, RightDockMode, RightDockTabHit, TriageEditorHit};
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
    let col = mouse.column;
    let row = mouse.row;
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if app.modal.is_open() {
                match &mut app.modal {
                    AppModal::Leader { .. } => {
                        let hit = app
                            .view
                            .hit_map
                            .leader_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, ch)| *ch);
                        if let Some(ch) = hit {
                            return crate::input::modals::handle_leader_key(app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                                now_ms,);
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
                    AppModal::FolderPicker(fp) => {
                        let hit = app
                            .view
                            .hit_map
                            .switcher_row_hitboxes
                            .iter()
                            .find(|(r, _)| rect_contains(*r, col, row))
                            .map(|(_, idx)| *idx);
                        if let Some(idx) = hit {
                            let is_dbl = fp.last_click.is_some_and(|(pi, pt)| {
                                pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                            });
                            fp.selected_idx = idx;
                            fp.last_click = Some((idx, now_ms));
                            if is_dbl {
                                return crate::input::modals::confirm_selected_folder_picker(app, now_ms);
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
                    _ => {}
                }
                return Vec::new();
            }

            if app.view.leader_pinned {
                let rail_hit = app
                    .view
                    .hit_map
                    .leader_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .map(|(_, ch)| *ch);
                if let Some(ch) = rail_hit {
                    return crate::input::modals::handle_leader_key(app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                        now_ms,);
                }
            }

            if app
                .view
                .hit_map
                .scroll_pill_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                app.view.scroll_offset_from_bottom = 0;
                return Vec::new();
            }
            if let Some((_, code)) = app
                .view
                .hit_map
                .code_copy_hitboxes
                .iter()
                .find(|(r, _)| rect_contains(*r, col, row))
            {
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
                    RightDockTabHit::Btw => {
                        app.view.right_dock_mode = RightDockMode::Btw;
                        app.set_focus(FocusPane::RightDock);
                        Vec::new()
                    }
                    RightDockTabHit::SelectBtwTab(ti) => {
                        app.view.right_dock_mode = RightDockMode::Btw;
                        app.set_focus(FocusPane::RightDock);
                        if let Some(tab) = app
                            .replica
                            .active_detail
                            .as_ref()
                            .and_then(|d| d.btw_tabs.get(ti))
                            && let Some(sid) = app.view.viewed_session_id.clone()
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
                            .viewed_session_id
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
                app.set_focus(fp);
                if let Some(sel) = PaneDragSelection::begin(pane_id, rect, col, row) {
                    app.view.drag_selection = sel;
                }
            }
            Vec::new()
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if app.modal.is_open() {
                return Vec::new();
            }
            if app.view.drag_selection.active {
                let _ = app.view.drag_selection.update_drag(col, row);
            }
            Vec::new()
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if app.view.drag_selection.active {
                let _ = app.view.drag_selection.update_drag(col, row);
                let pane_idx = match app.view.drag_selection.pane {
                    PaneId::LeftSessions => 0,
                    PaneId::CenterChat | PaneId::ModalPreview => 1,
                    PaneId::RightMargin | PaneId::BtwPane => 2,
                };
                let selected = app
                    .view
                    .drag_selection
                    .extract_text(&app.view.hit_map.pane_lines[pane_idx]);
                app.view.drag_selection.active = false;
                if !selected.is_empty() {
                    return vec![HubCommand::CopyOsc52(selected)];
                }
            }
            Vec::new()
        }
        MouseEventKind::ScrollUp => {
            crate::reduce::action::scroll_by(app, -3, col, row);
            Vec::new()
        }
        MouseEventKind::ScrollDown => {
            crate::reduce::action::scroll_by(app, 3, col, row);
            Vec::new()
        }
        _ => Vec::new(),
    }
}
