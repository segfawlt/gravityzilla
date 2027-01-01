use std::collections::BTreeSet;

use agy_protocol::session::{SessionId, SessionSummaryLite};
use agy_protocol::triage::{BoardColumn, BoardDisposition, derive_board_column};
use agy_protocol::wire::PatchTriageRequest;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, HubCommand};
use crate::queries::sessions::{
    BoardHierarchy, board_repo_key, board_selection_order, build_board_hierarchy,
    initial_board_focus_id,
};
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{BoardViewMode, FocusPane};

const MAX_BOARD_CLOSE_UNDO: usize = 32;

pub(crate) fn maybe_load_cursor_margin(app: &App) -> Option<HubCommand> {
    if !app.view.board_margin_peek_open {
        return None;
    }
    let cid = app.view.board_cursor_id.as_ref()?;
    let summary = app.replica.sessions.get(cid)?;
    if app
        .replica
        .margin_cache
        .get(cid)
        .is_some_and(|(r, _)| *r == summary.rev)
    {
        return None;
    }
    if app
        .replica
        .active_detail
        .as_ref()
        .is_some_and(|d| &d.summary.id == cid && d.summary.rev == summary.rev)
    {
        return None;
    }
    Some(HubCommand::LoadSessionMargin(cid.clone()))
}

pub(crate) fn close_fullscreen_board(app: &mut App) {
    app.view.clear_drag_and_tooltip();
    app.view.fullscreen_board = false;
    app.view.board_visual.clear();
    app.view.board_filter_open = false;
    app.view.board_margin_scroll = 0;
    app.view.board_show_parked = false;
    app.view.board_prev_active_cursor_id = None;
}

fn resume_board_scroll_follow(app: &mut App) {
    app.view.board_scroll_follow_cursor = true;
    app.view.board_scroll_y = app.view.hit_map.board_rendered_scroll_y;
}

pub(crate) fn toggle_fullscreen_btw(app: &mut App) {
    if app.view.board_only {
        crate::reduce::action::exit_fullscreen_btw(app);
        return;
    }
    if app.view.fullscreen_btw {
        crate::reduce::action::exit_fullscreen_btw(app);
    } else {
        app.view.fullscreen_btw = true;
        app.view.right_dock_mode = crate::state::view::RightDockMode::Btw;
        close_fullscreen_board(app);
    }
}

pub(crate) fn toggle_session_board(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    if !app.view.fullscreen_board {
        app.view.clear_drag_and_tooltip();
        app.view.fullscreen_board = true;
        app.view.fullscreen_btw = false;
        app.view.board_scroll_follow_cursor = true;
        app.view.board_scroll_y = 0;
        app.view.board_show_parked = false;
        app.view.board_prev_active_cursor_id = None;
        app.view.board_margin_scroll = 0;
        app.view.frozen_slots.freeze(now_ms);
        let hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
        app.view.board_cursor_id = initial_board_focus_id(&app.replica, &app.view, &hier);
        maybe_load_cursor_margin(app).into_iter().collect()
    } else if !app.view.board_only {
        close_fullscreen_board(app);
        app.set_focus(FocusPane::CenterComposer);
        Vec::new()
    } else {
        app.view.board_visual.clear();
        app.view.board_filter_open = false;
        Vec::new()
    }
}

pub(crate) fn toggle_board_parked_view(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    if !app.view.board_show_parked {
        let active_hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
        if active_hier.parked_count == 0 {
            return Vec::new();
        }
        app.view.board_prev_active_cursor_id = app.view.board_cursor_id.clone();
        app.view.board_show_parked = true;
        app.view.board_visual.clear();
        app.view.board_scroll_y = 0;
        app.view.board_scroll_follow_cursor = true;
        app.view.board_margin_scroll = 0;
        let parked_hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
        app.view.board_cursor_id = initial_board_focus_id(&app.replica, &app.view, &parked_hier);
        maybe_load_cursor_margin(app).into_iter().collect()
    } else {
        app.view.board_show_parked = false;
        app.view.board_visual.clear();
        app.view.board_scroll_y = 0;
        app.view.board_scroll_follow_cursor = true;
        app.view.board_margin_scroll = 0;
        let active_hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
        let prev = app.view.board_prev_active_cursor_id.take();
        app.view.board_cursor_id = prev
            .filter(|id| active_hier.visible_ids.contains(id))
            .or_else(|| initial_board_focus_id(&app.replica, &app.view, &active_hier));
        maybe_load_cursor_margin(app).into_iter().collect()
    }
}

pub(crate) fn open_board_session(
    app: &mut App,
    session_id: &SessionId,
    focus_composer: bool,
    now_ms: u64,
) -> Vec<HubCommand> {
    let mut cmds = Vec::new();
    if !app.view.is_remote {
        cmds.push(HubCommand::FocusSession {
            session_id: session_id.clone(),
            focus_composer,
        });
    }
    if !app.view.board_only {
        cmds.extend(crate::reduce::server::select_viewed_session(
            app, session_id, now_ms,
        ));
        if focus_composer {
            close_fullscreen_board(app);
            app.set_focus(FocusPane::CenterComposer);
        }
    } else {
        app.view.viewed_chat = crate::state::view::ViewedChat::Session(session_id.clone());
    }
    cmds
}

fn push_close_undo(app: &mut App, batch: Vec<SessionId>) {
    if batch.is_empty() {
        return;
    }
    if app.view.board_close_undo.len() >= MAX_BOARD_CLOSE_UNDO {
        app.view.board_close_undo.remove(0);
    }
    app.view.board_close_undo.push(batch);
}

fn effective_ltree(app: &App) -> bool {
    !app.view.board_show_parked
        && (app.view.board_view_mode == BoardViewMode::LTree
            || app.view.hit_map.board_effective_ltree)
}

fn resolve_cursor_id(app: &mut App, hier: &BoardHierarchy) -> Option<SessionId> {
    if let Some(ref cid) = app.view.board_cursor_id
        && hier.visible_ids.contains(cid)
    {
        return Some(cid.clone());
    }
    let next = if effective_ltree(app) {
        hier.ltree_order.first().cloned()
    } else {
        hier.visible_ids.first().cloned()
    };
    app.view.board_cursor_id = next.clone();
    next
}

fn current_selection_order(app: &App, hier: &BoardHierarchy, cursor_id: &SessionId) -> Vec<SessionId> {
    let is_ltree = effective_ltree(app);
    let col_cards = board_selection_order(&app.replica, hier, is_ltree, Some(cursor_id));
    if col_cards.is_empty() && !is_ltree {
        hier.visible_ids.clone()
    } else {
        col_cards
    }
}

fn target_summaries(app: &mut App, hier: &BoardHierarchy) -> Vec<SessionSummaryLite> {
    let Some(cursor_id) = resolve_cursor_id(app, hier) else {
        return Vec::new();
    };
    if app.view.board_visual.is_active() {
        let order = current_selection_order(app, hier, &cursor_id);
        let keys: Vec<String> = order.iter().map(|id| id.0.clone()).collect();
        let cur_idx = order.iter().position(|id| id == &cursor_id).unwrap_or(0);
        let idxs = app.view.board_visual.resolve_indices(&keys, cur_idx);
        let out: Vec<SessionSummaryLite> = idxs
            .into_iter()
            .filter_map(|i| order.get(i))
            .filter_map(|id| app.replica.sessions.get(id).cloned())
            .filter(|s| s.lifecycle.is_active())
            .collect();
        if !out.is_empty() {
            return out;
        }
    }
    app.replica
        .sessions
        .get(&cursor_id)
        .filter(|s| s.lifecycle.is_active())
        .cloned()
        .into_iter()
        .collect()
}

fn move_spatial_hierarchy(
    hier: &BoardHierarchy,
    cur_id: &SessionId,
    dx: i32,
    dy: i32,
) -> Option<SessionId> {
    let mut grid: Vec<(usize, usize, SessionId)> = Vec::new();
    let mut global_row = 0usize;
    for repo in &hier.repos {
        if repo.folded {
            continue;
        }
        for sr in &repo.subrows {
            for (ci, cell) in sr.cells.iter().enumerate() {
                if let Some(id) = cell {
                    grid.push((global_row, ci, id.clone()));
                }
            }
            global_row += 1;
        }
    }
    let &(cur_row, cur_col, _) = grid.iter().find(|(_, _, id)| id == cur_id)?;
    if dy != 0 {
        let mut cands: Vec<&(usize, usize, SessionId)> = grid
            .iter()
            .filter(|(r, c, id)| {
                *c == cur_col && id != cur_id && if dy > 0 { *r > cur_row } else { *r < cur_row }
            })
            .collect();
        cands.sort_by_key(|(r, _, _)| (*r as i32 - cur_row as i32).abs());
        return cands.first().map(|(_, _, id)| id.clone());
    }
    if dx != 0 {
        let target_cols: Vec<usize> = grid
            .iter()
            .map(|(_, c, _)| *c)
            .filter(|c| if dx > 0 { *c > cur_col } else { *c < cur_col })
            .collect();
        let best_col = if dx > 0 {
            target_cols.into_iter().min()?
        } else {
            target_cols.into_iter().max()?
        };
        let mut best: Option<(i32, SessionId)> = None;
        for (r, c, id) in &grid {
            if *c == best_col {
                let dist = (*r as i32 - cur_row as i32).abs();
                if best.as_ref().is_none_or(|(bd, _)| dist < *bd) {
                    best = Some((dist, id.clone()));
                }
            }
        }
        return best.map(|(_, id)| id);
    }
    None
}

fn move_spatial_parked_grid(
    hier: &BoardHierarchy,
    cur_id: &SessionId,
    per_row: usize,
    dx: i32,
    dy: i32,
) -> Option<SessionId> {
    let stride = per_row.max(1);
    let mut grid: Vec<(usize, usize, SessionId)> = Vec::new();
    let mut global_row = 0usize;
    for repo in &hier.repos {
        if repo.folded {
            continue;
        }
        for chunk in repo.parked_cards.chunks(stride) {
            for (ci, pid) in chunk.iter().enumerate() {
                grid.push((global_row, ci, pid.clone()));
            }
            global_row += 1;
        }
    }
    let &(cur_row, cur_col, _) = grid.iter().find(|(_, _, id)| id == cur_id)?;
    if dy != 0 {
        let mut same_col: Vec<&(usize, usize, SessionId)> = grid
            .iter()
            .filter(|(r, c, id)| {
                *c == cur_col && id != cur_id && if dy > 0 { *r > cur_row } else { *r < cur_row }
            })
            .collect();
        if !same_col.is_empty() {
            same_col.sort_by_key(|(r, _, _)| (*r as i32 - cur_row as i32).abs());
            return same_col.first().map(|(_, _, id)| id.clone());
        }
        let mut any_col: Vec<&(usize, usize, SessionId)> = grid
            .iter()
            .filter(|(r, _, id)| id != cur_id && if dy > 0 { *r > cur_row } else { *r < cur_row })
            .collect();
        any_col.sort_by_key(|(r, c, _)| {
            (
                (*r as i32 - cur_row as i32).abs(),
                (*c as i32 - cur_col as i32).abs(),
            )
        });
        return any_col.first().map(|(_, _, id)| id.clone());
    }
    if dx != 0 {
        let target_cols: Vec<usize> = grid
            .iter()
            .map(|(_, c, _)| *c)
            .filter(|c| if dx > 0 { *c > cur_col } else { *c < cur_col })
            .collect();
        let best_col = if dx > 0 {
            target_cols.into_iter().min()?
        } else {
            target_cols.into_iter().max()?
        };
        let mut best: Option<(i32, SessionId)> = None;
        for (r, c, id) in &grid {
            if *c == best_col {
                let dist = (*r as i32 - cur_row as i32).abs();
                if best.as_ref().is_none_or(|(bd, _)| dist < *bd) {
                    best = Some((dist, id.clone()));
                }
            }
        }
        return best.map(|(_, id)| id);
    }
    None
}

fn move_ltree(hier: &BoardHierarchy, cur_id: &SessionId, delta: isize) -> Option<SessionId> {
    if hier.ltree_order.is_empty() {
        return None;
    }
    let cur_idx = hier.ltree_order.iter().position(|id| id == cur_id).unwrap_or(0);
    let next_idx = (cur_idx as isize + delta)
        .clamp(0, hier.ltree_order.len().saturating_sub(1) as isize) as usize;
    hier.ltree_order.get(next_idx).cloned()
}

fn jump_repo(hier: &BoardHierarchy, cur_id: &SessionId, delta: isize) -> Option<SessionId> {
    let mut repo_heads: Vec<SessionId> = Vec::new();
    let mut cur_repo_idx: Option<usize> = None;
    for repo in &hier.repos {
        if repo.folded {
            continue;
        }
        let first = repo
            .ltree_nodes
            .first()
            .map(|n| n.session_id.clone())
            .or_else(|| {
                repo.subrows
                    .iter()
                    .find_map(|r| r.cells.iter().flatten().next().cloned())
            })
            .or_else(|| {
                if hier.effective_show_parked {
                    repo.parked_cards.first().cloned()
                } else {
                    None
                }
            });
        let Some(head) = first else {
            continue;
        };
        let contains_cur = repo.ltree_nodes.iter().any(|n| &n.session_id == cur_id)
            || repo
                .subrows
                .iter()
                .any(|r| r.cells.iter().flatten().any(|id| id == cur_id))
            || repo.parked_cards.iter().any(|id| id == cur_id);
        if contains_cur {
            cur_repo_idx = Some(repo_heads.len());
        }
        repo_heads.push(head);
    }
    if repo_heads.is_empty() {
        return None;
    }
    let idx = cur_repo_idx.unwrap_or(0) as isize;
    let next = (idx + delta).clamp(0, repo_heads.len().saturating_sub(1) as isize) as usize;
    repo_heads.get(next).cloned()
}

fn set_cursor_and_maybe_load_margin(app: &mut App, next_id: SessionId) -> Vec<HubCommand> {
    let changed = app.view.board_cursor_id.as_ref() != Some(&next_id);
    app.view.board_cursor_id = Some(next_id);
    resume_board_scroll_follow(app);
    if changed && app.view.board_margin_peek_open {
        app.view.board_margin_scroll = 0;
        return maybe_load_cursor_margin(app).into_iter().collect();
    }
    Vec::new()
}

fn handle_filter_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let prev_cursor = app.view.board_cursor_id.clone();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Esc => {
            app.view.board_filter_editor.clear();
            app.view.board_filter_open = false;
            resume_board_scroll_follow(app);
            crate::reduce::server::clamp_board_cursor(app, now_ms);
        }
        KeyCode::Enter => {
            app.view.board_filter_open = false;
            resume_board_scroll_follow(app);
            crate::reduce::server::clamp_board_cursor(app, now_ms);
        }
        _ => {
            let prev = app.view.board_filter_editor.text.clone();
            if crate::input::keymap::apply_readline_key(
                &mut app.view.board_filter_editor,
                key,
                app.view.kitty_enhanced,
            ) {
                if app.view.board_filter_editor.text != prev {
                    resume_board_scroll_follow(app);
                    crate::reduce::server::clamp_board_cursor(app, now_ms);
                }
            } else if let KeyCode::Char(ch) = key.code
                && !ctrl
                && !alt
                && !ch.is_control()
            {
                app.view.board_filter_editor.insert_char(ch);
                resume_board_scroll_follow(app);
                let hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
                let _ = resolve_cursor_id(app, &hier);
            }
        }
    }
    if app.view.board_cursor_id != prev_cursor {
        app.view.board_margin_scroll = 0;
        maybe_load_cursor_margin(app).into_iter().collect()
    } else {
        Vec::new()
    }
}

pub fn handle_board_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    if app.view.board_filter_open {
        return handle_filter_key(app, key, now_ms);
    }

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let hier = build_board_hierarchy(&app.replica, &app.view, now_ms);

    if app.view.board_margin_peek_open {
        if (ctrl && matches!(key.code, KeyCode::Char('d' | 'D')))
            || matches!(key.code, KeyCode::PageDown)
        {
            app.view.board_margin_scroll = app.view.board_margin_scroll.saturating_add(8);
            return Vec::new();
        }
        if (ctrl && matches!(key.code, KeyCode::Char('u' | 'U')))
            || matches!(key.code, KeyCode::PageUp)
        {
            app.view.board_margin_scroll = app.view.board_margin_scroll.saturating_sub(8);
            return Vec::new();
        }
    }

    match key.code {
        // Retired keys MUST remain explicit no-ops in Board Normal Mode.
        KeyCode::Char('o' | 'J' | 'K' | 'n' | 'r' | 'e') if !ctrl && !alt => Vec::new(),

        KeyCode::Char('h') | KeyCode::Left if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            resume_board_scroll_follow(app);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            let next = if app.view.board_show_parked {
                let per_row = if app.view.hit_map.board_parked_per_row > 0 {
                    app.view.hit_map.board_parked_per_row
                } else {
                    3
                };
                move_spatial_parked_grid(&hier, &cur, per_row, -1, 0)
            } else if effective_ltree(app) {
                move_ltree(&hier, &cur, -1)
            } else {
                move_spatial_hierarchy(&hier, &cur, -1, 0)
            };
            if let Some(nid) = next {
                set_cursor_and_maybe_load_margin(app, nid)
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('l') | KeyCode::Right if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            resume_board_scroll_follow(app);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            let next = if app.view.board_show_parked {
                let per_row = if app.view.hit_map.board_parked_per_row > 0 {
                    app.view.hit_map.board_parked_per_row
                } else {
                    3
                };
                move_spatial_parked_grid(&hier, &cur, per_row, 1, 0)
            } else if effective_ltree(app) {
                move_ltree(&hier, &cur, 1)
            } else {
                move_spatial_hierarchy(&hier, &cur, 1, 0)
            };
            if let Some(nid) = next {
                set_cursor_and_maybe_load_margin(app, nid)
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('j') | KeyCode::Down if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            resume_board_scroll_follow(app);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            let next = if app.view.board_show_parked {
                let per_row = if app.view.hit_map.board_parked_per_row > 0 {
                    app.view.hit_map.board_parked_per_row
                } else {
                    3
                };
                move_spatial_parked_grid(&hier, &cur, per_row, 0, 1)
            } else if effective_ltree(app) {
                move_ltree(&hier, &cur, 1)
            } else {
                move_spatial_hierarchy(&hier, &cur, 0, 1)
            };
            if let Some(nid) = next {
                set_cursor_and_maybe_load_margin(app, nid)
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('k') | KeyCode::Up if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            resume_board_scroll_follow(app);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            let next = if app.view.board_show_parked {
                let per_row = if app.view.hit_map.board_parked_per_row > 0 {
                    app.view.hit_map.board_parked_per_row
                } else {
                    3
                };
                move_spatial_parked_grid(&hier, &cur, per_row, 0, -1)
            } else if effective_ltree(app) {
                move_ltree(&hier, &cur, -1)
            } else {
                move_spatial_hierarchy(&hier, &cur, 0, -1)
            };
            if let Some(nid) = next {
                set_cursor_and_maybe_load_margin(app, nid)
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('{') if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            jump_repo(&hier, &cur, -1)
                .map(|nid| set_cursor_and_maybe_load_margin(app, nid))
                .unwrap_or_default()
        }
        KeyCode::Char('}') if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            jump_repo(&hier, &cur, 1)
                .map(|nid| set_cursor_and_maybe_load_margin(app, nid))
                .unwrap_or_default()
        }
        KeyCode::Char('g') | KeyCode::Home if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            let cmds = current_selection_order(app, &hier, &cur)
                .first()
                .cloned()
                .map(|nid| set_cursor_and_maybe_load_margin(app, nid))
                .unwrap_or_default();
            app.view.board_scroll_follow_cursor = true;
            app.view.board_scroll_y = 0;
            cmds
        }
        KeyCode::Char('G') | KeyCode::End if !ctrl && !alt => {
            app.view.frozen_slots.freeze(now_ms);
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            current_selection_order(app, &hier, &cur)
                .last()
                .cloned()
                .map(|nid| set_cursor_and_maybe_load_margin(app, nid))
                .unwrap_or_default()
        }
        KeyCode::Char(' ') if !ctrl && !alt => {
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            open_board_session(app, &cur, false, now_ms)
        }
        KeyCode::Enter if !ctrl && !alt => {
            let Some(cur) = resolve_cursor_id(app, &hier) else {
                return Vec::new();
            };
            open_board_session(app, &cur, true, now_ms)
        }
        KeyCode::Char('v') if !ctrl && !alt => {
            if let Some(cur) = resolve_cursor_id(app, &hier) {
                app.view.board_visual.toggle(cur.0);
            }
            Vec::new()
        }
        KeyCode::Char('f' | '1') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            targets
                .into_iter()
                .map(|s| {
                    let new_heavy = !s.triage.heavy_next;
                    HubCommand::PatchTriage {
                        session_id: s.id,
                        req: PatchTriageRequest {
                            expected_triage_rev: s.triage.rev,
                            parked: new_heavy.then_some(false),
                            cluster: None,
                            waiting_on: None,
                            heavy_next: Some(new_heavy),
                            disposition: None,
                        },
                    }
                })
                .collect()
        }
        KeyCode::Char('m') if !ctrl && !alt => {
            app.view.board_margin_peek_open = !app.view.board_margin_peek_open;
            if app.view.board_margin_peek_open {
                app.view.board_margin_scroll = 0;
                let _ = resolve_cursor_id(app, &hier);
                maybe_load_cursor_margin(app).into_iter().collect()
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('w') if !ctrl && !alt => {
            if let Some(cur) = resolve_cursor_id(app, &hier) {
                app.view.board_visual.clear();
                crate::reduce::action::open_triage_editor_with_field(
                    app,
                    cur,
                    TriageEditorField::WaitingOn,
                );
            }
            Vec::new()
        }
        KeyCode::Char('W') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            targets
                .into_iter()
                .map(|s| HubCommand::PatchTriage {
                    session_id: s.id,
                    req: PatchTriageRequest {
                        expected_triage_rev: s.triage.rev,
                        parked: None,
                        cluster: None,
                        waiting_on: Some(BTreeSet::new()),
                        heavy_next: None,
                        disposition: None,
                    },
                })
                .collect()
        }
        KeyCode::Char('L') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            targets
                .into_iter()
                .map(|s| HubCommand::PatchTriage {
                    session_id: s.id,
                    req: PatchTriageRequest {
                        expected_triage_rev: s.triage.rev,
                        parked: Some(false),
                        cluster: None,
                        waiting_on: None,
                        heavy_next: None,
                        disposition: Some(Some(BoardDisposition::Later)),
                    },
                })
                .collect()
        }
        KeyCode::Char('D') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            targets
                .into_iter()
                .map(|s| HubCommand::PatchTriage {
                    session_id: s.id,
                    req: PatchTriageRequest {
                        expected_triage_rev: s.triage.rev,
                        parked: Some(false),
                        cluster: None,
                        waiting_on: None,
                        heavy_next: None,
                        disposition: Some(Some(BoardDisposition::Done)),
                    },
                })
                .collect()
        }
        KeyCode::Char('p' | 'P') if alt && !ctrl => toggle_board_parked_view(app, now_ms),
        KeyCode::Char('p') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            let target_ids: Vec<SessionId> = targets.iter().map(|s| s.id.clone()).collect();
            let mut cmds: Vec<HubCommand> = targets
                .into_iter()
                .map(|s| {
                    let next_parked = !s.lifecycle.is_parked();
                    HubCommand::PatchTriage {
                        session_id: s.id,
                        req: PatchTriageRequest {
                            expected_triage_rev: s.triage.rev,
                            parked: Some(next_parked),
                            cluster: None,
                            waiting_on: None,
                            heavy_next: next_parked.then_some(false),
                            disposition: None,
                        },
                    }
                })
                .collect();
            if !target_ids.is_empty() {
                app.view.board_margin_scroll = 0;
                if app.view.board_show_parked
                    && app.view.board_filter_editor.text.trim().is_empty()
                    && hier.parked_count <= target_ids.len()
                {
                    app.view.board_show_parked = false;
                    let active_hier = build_board_hierarchy(&app.replica, &app.view, now_ms);
                    app.view.board_cursor_id = app
                        .view
                        .board_prev_active_cursor_id
                        .take()
                        .filter(|id| active_hier.visible_ids.contains(id))
                        .or_else(|| initial_board_focus_id(&app.replica, &app.view, &active_hier));
                } else {
                    app.view.board_cursor_id = hier
                        .visible_ids
                        .iter()
                        .find(|id| !target_ids.contains(id))
                        .cloned();
                }
                if let Some(mcmd) = maybe_load_cursor_margin(app) {
                    cmds.push(mcmd);
                }
            }
            cmds
        }
        KeyCode::Char('P') if !ctrl && !alt => toggle_board_parked_view(app, now_ms),
        KeyCode::Char('a') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            targets
                .into_iter()
                .map(|s| HubCommand::PatchTriage {
                    session_id: s.id,
                    req: PatchTriageRequest {
                        expected_triage_rev: s.triage.rev,
                        parked: Some(false),
                        cluster: None,
                        waiting_on: None,
                        heavy_next: None,
                        disposition: Some(None),
                    },
                })
                .collect()
        }
        KeyCode::Char('x') if !ctrl && !alt => {
            let targets = target_summaries(app, &hier);
            app.view.board_visual.clear();
            if targets.is_empty() {
                return Vec::new();
            }
            let closed_ids: Vec<SessionId> = targets.iter().map(|s| s.id.clone()).collect();
            let next_cursor = hier
                .visible_ids
                .iter()
                .find(|id| !closed_ids.contains(id))
                .cloned();
            push_close_undo(app, closed_ids.clone());
            app.view.board_cursor_id = next_cursor;
            app.view.board_margin_scroll = 0;
            let mut cmds: Vec<HubCommand> =
                closed_ids.into_iter().map(HubCommand::ArchiveSession).collect();
            if let Some(mcmd) = maybe_load_cursor_margin(app) {
                cmds.push(mcmd);
            }
            cmds
        }
        KeyCode::Char('X') if !ctrl && !alt => {
            let done_ids: Vec<SessionId> = app
                .replica
                .sessions
                .values()
                .filter(|s| derive_board_column(s) == Some(BoardColumn::Done))
                .map(|s| s.id.clone())
                .collect();
            if done_ids.is_empty() {
                return Vec::new();
            }
            app.view.board_visual.clear();
            push_close_undo(app, done_ids.clone());
            if app
                .view
                .board_cursor_id
                .as_ref()
                .is_some_and(|cid| done_ids.contains(cid))
            {
                app.view.board_cursor_id = hier
                    .visible_ids
                    .iter()
                    .find(|id| !done_ids.contains(id))
                    .cloned();
                app.view.board_margin_scroll = 0;
            }
            let mut cmds: Vec<HubCommand> =
                done_ids.into_iter().map(HubCommand::ArchiveSession).collect();
            if let Some(mcmd) = maybe_load_cursor_margin(app) {
                cmds.push(mcmd);
            }
            cmds
        }
        KeyCode::Char('u') if !ctrl && !alt => {
            if let Some(batch) = app.view.board_close_undo.pop() {
                batch.into_iter().map(HubCommand::UnarchiveSession).collect()
            } else {
                crate::reduce::action::trigger_newest_undo(app)
            }
        }
        KeyCode::Char('d') if !ctrl && !alt => {
            let targets: Vec<(SessionId, String, u64)> = target_summaries(app, &hier)
                .into_iter()
                .map(|s| (s.id, s.title, s.rev))
                .collect();
            app.view.board_visual.clear();
            if !targets.is_empty() {
                crate::reduce::action::open_confirm_delete_many(app, targets);
            }
            Vec::new()
        }
        KeyCode::Char('z') if !ctrl && !alt => {
            if let Some(cur) = resolve_cursor_id(app, &hier)
                && let Some(s) = app.replica.sessions.get(&cur)
            {
                let rk = board_repo_key(s);
                if !app.view.board_folded_repos.remove(&rk) {
                    app.view.board_folded_repos.insert(rk);
                }
            }
            Vec::new()
        }
        KeyCode::Tab if !ctrl && !alt => {
            app.view.board_view_mode = match app.view.board_view_mode {
                BoardViewMode::PairedColumns => BoardViewMode::LTree,
                BoardViewMode::LTree => BoardViewMode::PairedColumns,
            };
            app.view.hit_map.board_effective_ltree =
                app.view.board_view_mode == BoardViewMode::LTree;
            resume_board_scroll_follow(app);
            app.view.board_visual.clear();
            Vec::new()
        }
        KeyCode::Char('/') if !ctrl && !alt => {
            app.view.board_filter_open = true;
            app.view.board_filter_editor.enter_insert_mode();
            Vec::new()
        }
        KeyCode::Char('?') if !ctrl && !alt => {
            app.modal = AppModal::KeymapHelp;
            Vec::new()
        }
        KeyCode::Esc => {
            if app.view.board_visual.is_active() {
                app.view.board_visual.clear();
                Vec::new()
            } else if app.view.board_margin_peek_open
                && !app.view.hit_map.board_margin_docked
                && app.view.hit_map.board_margin_peek_rect.is_some()
            {
                app.view.board_margin_peek_open = false;
                app.view.board_margin_scroll = 0;
                Vec::new()
            } else if app.view.board_show_parked {
                toggle_board_parked_view(app, now_ms)
            } else if !app.view.board_filter_editor.text.is_empty() {
                let prev_cursor = app.view.board_cursor_id.clone();
                app.view.board_filter_editor.clear();
                crate::reduce::server::clamp_board_cursor(app, now_ms);
                if app.view.board_cursor_id != prev_cursor {
                    maybe_load_cursor_margin(app).into_iter().collect()
                } else {
                    Vec::new()
                }
            } else if !app.view.board_only {
                close_fullscreen_board(app);
                app.set_focus(FocusPane::CenterComposer);
                Vec::new()
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('q') if !ctrl && !alt => {
            if app.view.board_visual.is_active() {
                app.view.board_visual.clear();
                Vec::new()
            } else if app.view.board_margin_peek_open
                && !app.view.hit_map.board_margin_docked
                && app.view.hit_map.board_margin_peek_rect.is_some()
            {
                app.view.board_margin_peek_open = false;
                app.view.board_margin_scroll = 0;
                Vec::new()
            } else if app.view.board_show_parked {
                toggle_board_parked_view(app, now_ms)
            } else if !app.view.board_filter_editor.text.is_empty() {
                let prev_cursor = app.view.board_cursor_id.clone();
                app.view.board_filter_editor.clear();
                crate::reduce::server::clamp_board_cursor(app, now_ms);
                if app.view.board_cursor_id != prev_cursor {
                    maybe_load_cursor_margin(app).into_iter().collect()
                } else {
                    Vec::new()
                }
            } else if app.view.board_only {
                app.should_quit = true;
                vec![HubCommand::Quit]
            } else {
                close_fullscreen_board(app);
                app.set_focus(FocusPane::CenterComposer);
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}
