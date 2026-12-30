use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agy_protocol::session::{
    EffortLevel, ElicitFieldKind, ElicitationReplyAction, ElicitationReplyRequest,
    PermissionMode, PromptDelivery, SessionId, SessionSummaryLite,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, CreateSessionRequest, OpenWebChatRequest,
    PatchSessionModelRequest, PatchTriageRequest, expand_folder_query_path, parse_folder_input,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, HubCommand};
use crate::commands::{ClipTarget, GwCmdAction, ModeCmdAction, SlashCommand};
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{DisplaySwitcherItem, FocusPane, PickerRow, RightDockMode};
use crate::widgets::picker_state::{PickerConfigTab, move_item_in_order, step_effort_opt};
use crate::widgets::switcher_state::{SwitcherMode, parse_switcher_query};
use crate::widgets::word_edit::TextEditor;

pub(crate) fn handle_elicitation_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let AppModal::Elicitation {
        request_id,
        field_idx,
        values,
        text_editor,
    } = &mut app.modal
    else {
        return Vec::new();
    };
    let req_id = request_id.clone();
    let req_opt = app
        .replica
        .pending_elicitations
        .iter()
        .find(|r| r.request_id == req_id)
        .cloned();
    let field_count = req_opt.as_ref().map(|r| r.fields.len()).unwrap_or(0);

    if ctrl && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
        app.modal = AppModal::None;
        return vec![HubCommand::ReplyElicitation {
            request_id: req_id,
            req: ElicitationReplyRequest {
                action: ElicitationReplyAction::Decline,
                values: BTreeMap::new(),
            },
        }];
    }

    let commit_editor = |fidx: usize,
                         vals: &mut BTreeMap<String, serde_json::Value>,
                         ed: &TextEditor| {
        let Some(ref req) = req_opt else {
            return;
        };
        let Some(field) = req.fields.get(fidx) else {
            return;
        };
        match field.kind {
            ElicitFieldKind::Text { .. } => {
                vals.insert(
                    field.name.clone(),
                    serde_json::Value::String(ed.text.clone()),
                );
            }
            ElicitFieldKind::Number => {
                let raw = ed.text.trim();
                if raw.is_empty() {
                    vals.remove(&field.name);
                } else if let Ok(int_val) = raw.parse::<i64>() {
                    vals.insert(
                        field.name.clone(),
                        serde_json::Value::Number(serde_json::Number::from(int_val)),
                    );
                } else {
                    let val = raw
                        .parse::<f64>()
                        .ok()
                        .and_then(serde_json::Number::from_f64)
                        .map(serde_json::Value::Number)
                        .unwrap_or_else(|| serde_json::Value::String(raw.to_string()));
                    vals.insert(field.name.clone(), val);
                }
            }
            ElicitFieldKind::Boolean | ElicitFieldKind::Enum { .. } => {}
        }
    };

    let load_editor = |fidx: usize,
                       vals: &BTreeMap<String, serde_json::Value>,
                       ed: &mut TextEditor| {
        let Some(ref req) = req_opt else {
            ed.clear();
            return;
        };
        let Some(field) = req.fields.get(fidx) else {
            ed.clear();
            return;
        };
        let text = match vals.get(&field.name) {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        ed.set_text(text);
        if matches!(field.kind, ElicitFieldKind::Enum { multi: true, .. }) {
            ed.cursor = 0;
        }
    };

    match key.code {
        KeyCode::Esc => {
            app.modal = AppModal::None;
            vec![HubCommand::ReplyElicitation {
                request_id: req_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Cancel,
                    values: BTreeMap::new(),
                },
            }]
        }
        KeyCode::Tab | KeyCode::Down => {
            commit_editor(*field_idx, values, text_editor);
            if field_count > 0 {
                *field_idx = (*field_idx + 1) % field_count;
                load_editor(*field_idx, values, text_editor);
            }
            Vec::new()
        }
        KeyCode::BackTab | KeyCode::Up => {
            commit_editor(*field_idx, values, text_editor);
            if field_count > 0 {
                *field_idx = (*field_idx + field_count - 1) % field_count;
                load_editor(*field_idx, values, text_editor);
            }
            Vec::new()
        }
        KeyCode::Enter => {
            commit_editor(*field_idx, values, text_editor);
            let accepted_values = values.clone();
            app.modal = AppModal::None;
            vec![HubCommand::ReplyElicitation {
                request_id: req_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Accept,
                    values: accepted_values,
                },
            }]
        }
        KeyCode::Char(' ') => {
            if let Some(field) = req_opt.as_ref().and_then(|r| r.fields.get(*field_idx)) {
                match &field.kind {
                    ElicitFieldKind::Boolean => {
                        let cur = values
                            .get(&field.name)
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        values.insert(field.name.clone(), serde_json::Value::Bool(!cur));
                        return Vec::new();
                    }
                    ElicitFieldKind::Enum { options, multi } => {
                        if !options.is_empty() {
                            if *multi {
                                let opt_idx = text_editor.cursor % options.len();
                                let target_opt = &options[opt_idx];
                                let mut selected: BTreeSet<String> = values
                                    .get(&field.name)
                                    .and_then(serde_json::Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(serde_json::Value::as_str)
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if !selected.remove(target_opt) {
                                    selected.insert(target_opt.clone());
                                }
                                let ordered: Vec<serde_json::Value> = options
                                    .iter()
                                    .filter(|o| selected.contains(o.as_str()))
                                    .cloned()
                                    .map(serde_json::Value::String)
                                    .collect();
                                values
                                    .insert(field.name.clone(), serde_json::Value::Array(ordered));
                            } else {
                                let cur = values
                                    .get(&field.name)
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("");
                                let idx = options.iter().position(|o| o == cur).unwrap_or(0);
                                let next = options[(idx + 1) % options.len()].clone();
                                values.insert(field.name.clone(), serde_json::Value::String(next));
                            }
                        }
                        return Vec::new();
                    }
                    _ => {}
                }
            }
            text_editor.insert_char(' ');
            commit_editor(*field_idx, values, text_editor);
            Vec::new()
        }
        _ => {
            if let Some(kind) = req_opt
                .as_ref()
                .and_then(|r| r.fields.get(*field_idx))
                .map(|f| &f.kind)
            {
                match kind {
                    ElicitFieldKind::Boolean => return Vec::new(),
                    ElicitFieldKind::Enum { options, multi } => {
                        if *multi && !options.is_empty() {
                            let field_name = req_opt.as_ref().unwrap().fields[*field_idx].name.clone();
                            match key.code {
                                KeyCode::Left | KeyCode::Char('h') => {
                                    let cur = text_editor.cursor % options.len();
                                    text_editor.cursor = (cur + options.len() - 1) % options.len();
                                }
                                KeyCode::Right | KeyCode::Char('l') => {
                                    let cur = text_editor.cursor % options.len();
                                    text_editor.cursor = (cur + 1) % options.len();
                                }
                                KeyCode::Char(ch @ '1'..='9') if !ctrl => {
                                    let idx = usize::from((ch as u8) - b'1');
                                    if let Some(target_opt) = options.get(idx) {
                                        text_editor.cursor = idx;
                                        let mut selected: BTreeSet<String> = values
                                            .get(&field_name)
                                            .and_then(serde_json::Value::as_array)
                                            .map(|arr| {
                                                arr.iter()
                                                    .filter_map(serde_json::Value::as_str)
                                                    .map(str::to_string)
                                                    .collect()
                                            })
                                            .unwrap_or_default();
                                        if !selected.remove(target_opt) {
                                            selected.insert(target_opt.clone());
                                        }
                                        let ordered: Vec<serde_json::Value> = options
                                            .iter()
                                            .filter(|o| selected.contains(o.as_str()))
                                            .cloned()
                                            .map(serde_json::Value::String)
                                            .collect();
                                        values.insert(
                                            field_name,
                                            serde_json::Value::Array(ordered),
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                        return Vec::new();
                    }
                    _ => {}
                }
            }
            if crate::input::keymap::apply_readline_key(text_editor, key, app.view.kitty_enhanced) {
                commit_editor(*field_idx, values, text_editor);
                return Vec::new();
            }
            if let KeyCode::Char(ch) = key.code
                && !ctrl
                && !ch.is_control()
            {
                text_editor.insert_char(ch);
                commit_editor(*field_idx, values, text_editor);
            }
            Vec::new()
        }
    }
}

pub(crate) fn handle_usage_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let len = crate::reduce::action::usage_navigable_row_count(&app.replica, &app.view);
    let AppModal::Usage(us) = &mut app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') | KeyCode::Enter => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if len > 0 {
                us.cursor_idx = (us.cursor_idx + 1).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            us.cursor_idx = us.cursor_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::PageDown => {
            if len > 0 {
                us.cursor_idx = (us.cursor_idx + 5).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::PageUp => {
            us.cursor_idx = us.cursor_idx.saturating_sub(5);
            Vec::new()
        }
        KeyCode::Char('g') | KeyCode::Home => {
            us.cursor_idx = 0;
            Vec::new()
        }
        KeyCode::Char('G') | KeyCode::End => {
            us.cursor_idx = len.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('r' | 'R') => {
            us.refresh_started_at_ms = Some(now_ms);
            vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_topics_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let len = app
        .replica
        .active_detail
        .as_ref()
        .map(|d| d.full_margin.topics.len())
        .unwrap_or(0);
    let AppModal::Topics { cursor_idx } = &mut app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
            app.modal = AppModal::None;
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if len > 0 {
                *cursor_idx = (*cursor_idx + 1).min(len - 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            *cursor_idx = cursor_idx.saturating_sub(1);
        }
        KeyCode::Char('g') => {
            *cursor_idx = 0;
        }
        KeyCode::Char('G') => {
            *cursor_idx = len.saturating_sub(1);
        }
        _ => {}
    }
    Vec::new()
}

pub(crate) fn handle_used_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let cat_idx = match app.modal {
        AppModal::Used { cursor_idx, .. } => cursor_idx,
        _ => return Vec::new(),
    };
    let items = crate::queries::used::active_used_items(&app.replica, &app.view, cat_idx);
    let len = items.len();
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.modal = AppModal::None;
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = &mut app.modal
                && len > 0
            {
                *item_cursor_idx = (*item_cursor_idx + 1).min(len - 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = &mut app.modal
            {
                *item_cursor_idx = item_cursor_idx.saturating_sub(1);
            }
        }
        KeyCode::Char('g') => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = &mut app.modal
            {
                *item_cursor_idx = 0;
            }
        }
        KeyCode::Char('G') => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = &mut app.modal
            {
                *item_cursor_idx = len.saturating_sub(1);
            }
        }
        KeyCode::Char('y') => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = app.modal
            {
                let idx = item_cursor_idx.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx) {
                    let cwd = app
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .unwrap_or(app.view.default_cwd.as_str());
                    return vec![HubCommand::CopyOsc52(crate::queries::used::format_paste_path(raw_path, cwd))];
                }
            }
        }
        KeyCode::Char('@') | KeyCode::Enter => {
            if let AppModal::Used {
                item_cursor_idx, ..
            } = app.modal
            {
                let idx = item_cursor_idx.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx) {
                    let cwd = app
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .unwrap_or(app.view.default_cwd.as_str());
                    let rel = crate::queries::used::format_paste_path(raw_path, cwd);
                    app.view.composer_editor.push_undo();
                    app.view.composer_editor.insert_str(&format!("@{rel} "));
                }
            }
            app.modal = AppModal::None;
            app.set_focus(FocusPane::CenterComposer);
        }
        _ => {}
    }
    Vec::new()
}

pub(crate) fn handle_confirm_delete_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
            let targets = match std::mem::replace(&mut app.modal, AppModal::None) {
                AppModal::ConfirmDelete { targets } => targets,
                _ => Vec::new(),
            };
            let viewed = app.view.viewed_session_id().cloned();
            let mut rest = Vec::new();
            let mut last_viewed = Vec::new();
            for (sid, _, rev) in targets {
                if app.replica.sessions.contains_key(&sid) {
                    let cmd = HubCommand::DeleteSessionCas {
                        session_id: sid.clone(),
                        expected_rev: Some(rev),
                        only_if_empty: false,
                    };
                    if viewed.as_ref() == Some(&sid) {
                        last_viewed.push(cmd);
                    } else {
                        rest.push(cmd);
                    }
                }
            }
            rest.extend(last_viewed);
            rest
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            app.modal = AppModal::None;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_rename_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Enter => {
            let AppModal::Rename { session_id, editor } =
                std::mem::replace(&mut app.modal, AppModal::None)
            else {
                return Vec::new();
            };
            let title = editor.text.trim().to_string();
            if !title.is_empty() {
                return vec![HubCommand::RenameSession { session_id, title }];
            }
            Vec::new()
        }
        _ => {
            if let AppModal::Rename { editor, .. } = &mut app.modal
                && !crate::input::keymap::apply_readline_key(editor, key, app.view.kitty_enhanced)
                && let KeyCode::Char(ch) = key.code
                && !ctrl
                && !ch.is_control()
            {
                editor.insert_char(ch);
            }
            Vec::new()
        }
    }
}

pub(crate) fn handle_attachment_preview_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let len = app.view.queued_attachments.len();
    let AppModal::AttachmentPreview { idx } = &mut app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
            app.modal = AppModal::None;
        }
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Right => {
            if len > 0 {
                *idx = (*idx + 1).min(len - 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up | KeyCode::Left => {
            *idx = idx.saturating_sub(1);
        }
        _ => {}
    }
    Vec::new()
}

pub(crate) fn handle_saved_sessions_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let AppModal::SavedAcpSessions {
        entries,
        cursor_idx,
    } = &mut app.modal
    else {
        return Vec::new();
    };
    let len = entries.len();
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if len > 0 {
                *cursor_idx = (*cursor_idx + 1).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            *cursor_idx = cursor_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Enter => {
            let idx = (*cursor_idx).min(len.saturating_sub(1));
            let entry_opt = entries.get(idx).cloned();
            app.modal = AppModal::None;
            if let Some(entry) = entry_opt {
                return vec![HubCommand::AgyCommand(
                    AgyCommandRequest::LoadSavedSession {
                        acp_session_id: entry.acp_session_id,
                        cwd: entry.cwd,
                        title: Some(entry.title),
                    },
                )];
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_home_dir_guard_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let AppModal::HomeDirGuard { selected_idx } = &mut app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('j' | 'J') if ctrl => {
            *selected_idx = (*selected_idx + 1).min(2);
            Vec::new()
        }
        KeyCode::Char('k' | 'K') if ctrl => {
            *selected_idx = selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            *selected_idx = (*selected_idx + 1).min(2);
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            *selected_idx = selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('1') => {
            *selected_idx = 0;
            confirm_home_dir_guard_choice(app, 0, now_ms)
        }
        KeyCode::Char('2') => {
            *selected_idx = 1;
            confirm_home_dir_guard_choice(app, 1, now_ms)
        }
        KeyCode::Char('3') => {
            *selected_idx = 2;
            confirm_home_dir_guard_choice(app, 2, now_ms)
        }
        KeyCode::Enter => {
            let c = *selected_idx;
            confirm_home_dir_guard_choice(app, c, now_ms)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn confirm_home_dir_guard_choice(app: &mut App, choice: usize, now_ms: u64) -> Vec<HubCommand> {
    match choice {
        0 => crate::reduce::action::open_folder_picker(app, true, false, now_ms),
        1 => {
            crate::reduce::action::open_switcher(app, "", now_ms);
            Vec::new()
        }
        _ => {
            if let Some(d) = app.view.draft_mut() {
                d.home_guard_approved = true;
            } else if let Some(sid) = app.view.viewed_session_id().cloned() {
                app.view.home_guard_approved_sessions.insert(sid);
            }
            app.modal = AppModal::None;
            crate::input::panes::submit_composer(app, PromptDelivery::ImmediateOrQueue, now_ms)
        }
    }
}

pub(crate) fn handle_triage_editor_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let AppModal::TriageEditor(ref mut te) = app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc => {
            app.last_triage_editor_focus = None;
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Tab => {
            te.active_field = match te.active_field {
                TriageEditorField::Parked => TriageEditorField::Cluster,
                TriageEditorField::Cluster => TriageEditorField::WaitingOn,
                TriageEditorField::WaitingOn => TriageEditorField::Parked,
            };
            Vec::new()
        }
        KeyCode::BackTab => {
            te.active_field = match te.active_field {
                TriageEditorField::Parked => TriageEditorField::WaitingOn,
                TriageEditorField::Cluster => TriageEditorField::Parked,
                TriageEditorField::WaitingOn => TriageEditorField::Cluster,
            };
            Vec::new()
        }
        KeyCode::Enter => {
            let trimmed_cluster = te.cluster_editor.text.trim().to_string();
            let cluster_opt = if trimmed_cluster.is_empty() {
                Some(None)
            } else {
                Some(Some(trimmed_cluster))
            };
            let focus = (te.session_id.clone(), te.active_field, te.waiting_cursor_idx);
            let cmd = HubCommand::PatchTriage {
                session_id: te.session_id.clone(),
                req: PatchTriageRequest {
                    expected_triage_rev: te.expected_triage_rev,
                    parked: Some(te.parked),
                    cluster: cluster_opt,
                    waiting_on: Some(te.waiting_on.clone()),
                    heavy_next: None,
                    disposition: None,
                },
            };
            app.last_triage_editor_focus = Some(focus);
            app.modal = AppModal::None;
            vec![cmd]
        }
        _ => match te.active_field {
            TriageEditorField::Parked => {
                if matches!(key.code, KeyCode::Char(' ') | KeyCode::Char('p')) {
                    te.parked = !te.parked;
                    te.error_notice = None;
                }
                Vec::new()
            }
            TriageEditorField::Cluster => {
                let prev = te.cluster_editor.text.clone();
                if !crate::input::keymap::apply_readline_key(&mut te.cluster_editor, key, app.view.kitty_enhanced)
                    && let KeyCode::Char(ch) = key.code
                    && !ctrl
                    && !ch.is_control()
                {
                    te.cluster_editor.insert_char(ch);
                }
                if te.cluster_editor.text != prev {
                    te.error_notice = None;
                }
                Vec::new()
            }
            TriageEditorField::WaitingOn => {
                let len = te.candidate_sessions.len();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down if len > 0 => {
                        te.waiting_cursor_idx = (te.waiting_cursor_idx + 1).min(len - 1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        te.waiting_cursor_idx = te.waiting_cursor_idx.saturating_sub(1);
                    }
                    KeyCode::Char(' ') => {
                        if let Some((cid, _)) = te.candidate_sessions.get(te.waiting_cursor_idx) {
                            if te.waiting_on.contains(cid) {
                                te.waiting_on.remove(cid);
                            } else {
                                te.waiting_on.insert(cid.clone());
                            }
                            te.error_notice = None;
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
        },
    }
}

pub(crate) fn handle_leader_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    app.view.frozen_slots.freeze(now_ms);
    let km = app.view.ui_config.keymaps.clone();
    if app.view.fullscreen_board {
        app.modal = AppModal::None;
        if key.code == KeyCode::Esc || key.code == KeyCode::Char('q') {
            return Vec::new();
        }
        app.view.board_filter_open = false;
        if crate::input::keymap::key_matches(&key, &km.toggle_session_board) {
            return crate::input::board::toggle_session_board(app, now_ms);
        }
        if crate::input::keymap::key_matches(&key, &km.fullscreen_btw) {
            crate::input::board::toggle_fullscreen_btw(app);
            return Vec::new();
        }
        return match key.code {
            KeyCode::Char('K') => {
                app.modal = AppModal::KeymapHelp;
                Vec::new()
            }
            KeyCode::Char('s') => {
                crate::reduce::action::open_switcher(app, "", now_ms);
                Vec::new()
            }
            KeyCode::Char('n') => {
                let cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
                crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
            }
            KeyCode::Enter
            | KeyCode::Char(' ')
            | KeyCode::Tab
            | KeyCode::Char(
                '/' | 'm' | 'z' | 'f' | 'a' | 'r' | 'e' | 'w' | 'W' | 'p' | 'P' | 'v' | 'x' | 'X'
                | 'u' | 'd' | 'h' | 'j' | 'k' | 'l' | '{' | '}' | 'g' | 'G' | '?',
            )
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => crate::input::board::handle_board_key(app, key, now_ms),
            _ => Vec::new(),
        };
    }
    if let AppModal::Leader { group_filter } = &mut app.modal {
        match key.code {
            KeyCode::Char('?') => {
                app.view.leader_pinned = !app.view.leader_pinned;
                app.modal = AppModal::None;
                return Vec::new();
            }
            KeyCode::Tab => {
                *group_filter = match *group_filter {
                    None => Some(1),
                    Some(1) => Some(2),
                    Some(2) => Some(3),
                    _ => None,
                };
                return Vec::new();
            }
            KeyCode::BackTab => {
                *group_filter = match *group_filter {
                    None => Some(3),
                    Some(3) => Some(2),
                    Some(2) => Some(1),
                    _ => None,
                };
                return Vec::new();
            }
            KeyCode::Char('0') => {
                *group_filter = None;
                return Vec::new();
            }
            _ => {}
        }
    }

    let is_gw = crate::queries::sessions::is_active_session_gw(&app.replica, &app.view);
    app.modal = AppModal::None;
    if app.replica.pending_dialogs.is_empty()
        && crate::input::keymap::key_matches(&key, &km.toggle_session_board)
    {
        return crate::input::board::toggle_session_board(app, now_ms);
    }
    match key.code {
        KeyCode::Char('B') => crate::input::board::toggle_session_board(app, now_ms),
        KeyCode::Char('1') => crate::input::slash::dispatch_slash_command(app, SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Auto)),
            now_ms,),
        KeyCode::Char('2') => crate::input::slash::dispatch_slash_command(app, SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Plan)),
            now_ms,),
        KeyCode::Char('3') => crate::input::slash::dispatch_slash_command(app, SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Default)),
            now_ms,),
        KeyCode::Char('s') => {
            crate::reduce::action::open_switcher(app, "", now_ms);
            Vec::new()
        }
        KeyCode::Char('n') => {
            let cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
            crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
        }
        KeyCode::Char('r') if is_gw => {
            crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Reload), now_ms)
        }
        KeyCode::Char('t') => {
            if is_gw {
                crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Status), now_ms)
            } else if app.view.is_draft() {
                app.view.status_banner =
                    Some("Send a message first to tag or triage this chat.".to_string());
                Vec::new()
            } else {
                if let Some(sid) = app.view.viewed_session_id().cloned() {
                    crate::reduce::action::open_triage_editor(app, sid);
                }
                Vec::new()
            }
        }
        KeyCode::Char('e') if is_gw => {
            crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Save), now_ms)
        }
        KeyCode::Char('w') => {
            if is_gw {
                crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Chats), now_ms)
            } else {
                crate::reduce::action::open_switcher(app, "@", now_ms);
                Vec::new()
            }
        }
        KeyCode::Char('o') => {
            if is_gw {
                crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::OpenActive), now_ms)
            } else {
                crate::reduce::action::open_folder_picker(app, true, false, now_ms)
            }
        }
        KeyCode::Char('g') => {
            if is_gw {
                crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Config), now_ms)
            } else {
                app.modal = AppModal::KeymapHelp;
                Vec::new()
            }
        }
        KeyCode::Char('p') => {
            crate::reduce::action::open_model_picker(app);
            Vec::new()
        }
        KeyCode::Char('i') => {
            app.modal = AppModal::ToastInbox { selected_idx: 0 };
            Vec::new()
        }
        KeyCode::Char('j') => crate::reduce::action::cycle_session(app, 1, now_ms),
        KeyCode::Char('k') => crate::reduce::action::cycle_session(app, -1, now_ms),
        KeyCode::Char('K') => {
            app.modal = AppModal::KeymapHelp;
            Vec::new()
        }
        KeyCode::Char('L') => crate::reduce::action::toggle_active_lock(app),
        KeyCode::Char(']') => crate::reduce::action::cycle_model(app, 1),
        KeyCode::Char('[') => crate::reduce::action::cycle_model(app, -1),
        KeyCode::Char('m') => crate::reduce::action::cycle_active_effort(app),
        KeyCode::Char(',') => {
            app.view.show_left_sidebar = !app.view.show_left_sidebar;
            if !app.view.show_left_sidebar && app.view.focus == FocusPane::LeftSessions {
                app.set_focus(FocusPane::CenterComposer);
                app.view.visual_select.clear();
            }
            Vec::new()
        }
        KeyCode::Char('.') => {
            app.view.show_right_dock = !app.view.show_right_dock;
            if !app.view.show_right_dock
                && (app.view.focus == FocusPane::RightDock || app.view.fullscreen_btw)
            {
                app.set_focus(FocusPane::CenterComposer);
                app.view.fullscreen_btw = false;
            }
            Vec::new()
        }
        KeyCode::Char('h') => {
            app.view.show_left_sidebar = true;
            app.set_focus(FocusPane::LeftSessions);
            Vec::new()
        }
        KeyCode::Char('l') => {
            app.view.fullscreen_btw = false;
            app.view.show_right_dock = true;
            app.view.right_dock_mode = RightDockMode::Margin;
            app.set_focus(FocusPane::RightDock);
            Vec::new()
        }
        KeyCode::Char('H') => {
            app.view.fullscreen_btw = false;
            app.view.show_right_dock = true;
            app.view.right_dock_mode = RightDockMode::History;
            app.set_focus(FocusPane::RightDock);
            Vec::new()
        }
        KeyCode::Char('b') => {
            app.view.show_right_dock = true;
            app.view.right_dock_mode = match app.view.right_dock_mode {
                RightDockMode::Margin | RightDockMode::History => RightDockMode::Btw,
                RightDockMode::Btw => RightDockMode::Margin,
            };
            Vec::new()
        }
        KeyCode::Char('f') => {
            crate::input::board::toggle_fullscreen_btw(app);
            Vec::new()
        }
        KeyCode::Char('x') => {
            if app.view.is_draft() {
                crate::reduce::action::close_active_draft(app, now_ms)
            } else if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() {
                crate::reduce::action::explicit_close_targets(app, vec![active])
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('y') => {
            crate::input::slash::dispatch_slash_command(app, SlashCommand::Clip(ClipTarget::LastReply), now_ms)
        }
        KeyCode::Char('v') => crate::input::slash::dispatch_slash_command(app, SlashCommand::View(None), now_ms),
        KeyCode::Char('a') => {
            if !app.replica.pending_dialogs.is_empty() {
                crate::reduce::action::reply_newest_dialog(app, 0)
            } else {
                app.set_focus(FocusPane::CenterComposer);
                app.view.composer_editor.set_text("/attach ".to_string());
                app.view.composer_editor.cursor = app.view.composer_editor.text.len();
                app.view.composer_editor.enter_insert_mode();
                Vec::new()
            }
        }
        KeyCode::Char('d') => {
            if !app.replica.pending_dialogs.is_empty() {
                return crate::reduce::action::reply_newest_dialog(app, 1);
            }
            if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() {
                crate::reduce::action::open_confirm_delete(app, active.id, active.title, active.rev);
            }
            Vec::new()
        }
        KeyCode::Char('u')
            if !app.view.fullscreen_btw
                && !(app.view.focus == FocusPane::RightDock
                    && app.view.right_dock_mode == RightDockMode::Btw) =>
        {
            crate::reduce::action::revert_active_turn(app)
        }
        KeyCode::Char('z') => crate::reduce::action::trigger_newest_undo(app),
        KeyCode::Char('c') if !app.view.fullscreen_board => {
            crate::reduce::action::cancel_active_task(app)
        }
        KeyCode::Char('q') => {
            app.should_quit = true;
            vec![HubCommand::Quit]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn selected_switcher_session(app: &App,
    items: &[DisplaySwitcherItem],
) -> Option<(SessionId, String, u64)> {
    let idx = app
        .view
        .switcher
        .selected_idx
        .min(items.len().saturating_sub(1));
    match items.get(idx)? {
        DisplaySwitcherItem::Session { row, summary } if !row.tombstoned => {
            let sid = SessionId::from(row.session_id.as_str());
            let (title, rev) = summary
                .as_ref()
                .map(|s| (s.title.clone(), s.rev))
                .unwrap_or_default();
            Some((sid, title, rev))
        }
        _ => None,
    }
}

pub(crate) fn selected_switcher_targets(app: &mut App,
    items: &[DisplaySwitcherItem],
) -> Vec<(SessionId, String, u64)> {
    let idx = app
        .view
        .switcher
        .selected_idx
        .min(items.len().saturating_sub(1));
    if app.view.visual_select.is_active() {
        let keys: Vec<String> = items
            .iter()
            .map(|it| match it {
                DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                    row.session_id.clone()
                }
                _ => String::new(),
            })
            .collect();
        let indices = app.view.visual_select.resolve_indices(&keys, idx);
        let mut out = Vec::new();
        for i in indices {
            if let Some(DisplaySwitcherItem::Session { row, summary }) = items.get(i)
                && !row.tombstoned
            {
                let sid = SessionId::from(row.session_id.as_str());
                let (title, rev) = summary
                    .as_ref()
                    .map(|s| (s.title.clone(), s.rev))
                    .unwrap_or_default();
                out.push((sid, title, rev));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    selected_switcher_session(app, items).into_iter().collect()
}

pub(crate) fn close_selected_switcher_sessions(app: &mut App) -> Vec<HubCommand> {
    let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
    let targets = selected_switcher_targets(app, &items);
    app.view.visual_select.clear();
    let summaries: Vec<SessionSummaryLite> = targets
        .into_iter()
        .filter_map(|(sid, _, _)| app.replica.sessions.get(&sid).cloned())
        .collect();
    crate::reduce::action::explicit_close_targets(app, summaries)
}

pub(crate) fn confirm_selected_folder_picker(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let cur_cwd = app
        .active_summary()
        .map(|s| s.cwd.clone())
        .unwrap_or_else(|| app.view.default_cwd.clone());
    let AppModal::FolderPicker(ref fp) = app.modal else {
        return Vec::new();
    };
    let query = fp.query.clone();
    let sel_cand = fp.filtered.get(fp.selected_idx).cloned();
    let return_to_web = fp.return_to_web_chat;

    let parsed = parse_folder_input(&query);
    let raw_trimmed = parsed.path_query.trim();
    let exact_typed = if raw_trimmed.is_empty() {
        None
    } else {
        let exp =
            expand_folder_query_path(raw_trimmed, &cur_cwd, app.view.home_dir.as_deref());
        (app.view.is_remote || exp.is_dir()).then(|| exp.display().to_string())
    };
    let resolved_cwd = sel_cand
        .map(|c| c.cwd)
        .or(exact_typed)
        .unwrap_or_else(|| {
            if raw_trimmed.is_empty() {
                String::new()
            } else {
                expand_folder_query_path(raw_trimmed, &cur_cwd, app.view.home_dir.as_deref())
                    .display()
                    .to_string()
            }
        });

    if resolved_cwd.is_empty() || (!app.view.is_remote && !Path::new(&resolved_cwd).is_dir()) {
        let shown = if raw_trimmed.is_empty() {
            resolved_cwd.as_str()
        } else {
            raw_trimmed
        };
        app.view.status_banner = Some(format!("Folder not found: {shown}"));
        return Vec::new();
    }

    if return_to_web {
        crate::reduce::action::open_switcher(app, "@", now_ms);
        if let AppModal::SessionSwitcher {
            ref mut web_chat_target_cwd,
            ..
        } = app.modal
        {
            *web_chat_target_cwd = Some(resolved_cwd);
        }
        return Vec::new();
    }

    crate::reduce::action::open_draft_session_in_cwd(app, resolved_cwd, parsed.worktree_slug, true)
}

pub(crate) fn handle_folder_picker_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let cur_cwd = app
        .active_summary()
        .map(|s| s.cwd.clone())
        .unwrap_or_else(|| app.view.default_cwd.clone());
    let AppModal::FolderPicker(ref mut fp) = app.modal else {
        return Vec::new();
    };
    let flen = fp.filtered.len();

    match key.code {
        KeyCode::Up => {
            fp.selected_idx = fp.selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down if flen > 0 => {
            fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
            Vec::new()
        }
        KeyCode::Char('k' | 'K') if ctrl => {
            fp.selected_idx = fp.selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('j' | 'J') if ctrl && flen > 0 => {
            fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
            Vec::new()
        }
        KeyCode::PageUp => {
            fp.selected_idx = fp.selected_idx.saturating_sub(6);
            Vec::new()
        }
        KeyCode::PageDown if flen > 0 => {
            fp.selected_idx = (fp.selected_idx + 6).min(flen - 1);
            Vec::new()
        }
        KeyCode::Tab => {
            if let Some(c) = fp.filtered.get(fp.selected_idx) {
                let q = format!("{}/", c.display_path.trim_end_matches('/'));
                fp.query = q.clone();
                fp.selected_idx = 0;
                fp.filtered = crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
                return vec![HubCommand::FetchFolders {
                    query: Some(q),
                    cwd: Some(cur_cwd),
                }];
            }
            Vec::new()
        }
        KeyCode::Enter => confirm_selected_folder_picker(app, now_ms),
        KeyCode::Esc => {
            if !fp.query.is_empty() {
                fp.query.clear();
                fp.selected_idx = 0;
                fp.filtered = fp.candidates.clone();
                return Vec::new();
            }
            let return_to_web = fp.return_to_web_chat;
            if return_to_web {
                crate::reduce::action::open_switcher(app, "@", now_ms);
            } else {
                app.modal = AppModal::None;
            }
            Vec::new()
        }
        KeyCode::Char('u' | 'U') if ctrl => {
            fp.query.clear();
            fp.selected_idx = 0;
            fp.filtered = fp.candidates.clone();
            Vec::new()
        }
        _ if crate::input::keymap::is_word_backspace_key(&key) => {
            let mut ed = TextEditor::with_text(fp.query.clone());
            ed.delete_word_back();
            fp.query = ed.text;
            fp.selected_idx = 0;
            fp.filtered = crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
            vec![HubCommand::FetchFolders {
                query: (!fp.query.is_empty()).then(|| fp.query.clone()),
                cwd: Some(cur_cwd),
            }]
        }
        _ if crate::input::keymap::is_plain_backspace_key(&key) => {
            fp.query.pop();
            fp.selected_idx = 0;
            fp.filtered = crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
            vec![HubCommand::FetchFolders {
                query: (!fp.query.is_empty()).then(|| fp.query.clone()),
                cwd: Some(cur_cwd),
            }]
        }
        KeyCode::Char(ch) if !ctrl && !alt && !ch.is_control() => {
            fp.query.push(ch);
            fp.selected_idx = 0;
            fp.filtered = crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
            vec![HubCommand::FetchFolders {
                query: Some(fp.query.clone()),
                cwd: Some(cur_cwd),
            }]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_switcher_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    app.view.frozen_slots.freeze(now_ms);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
    let item_len = items.len();
    let all_sessions = app.replica.all_sessions_sorted();
    let search_mode = matches!(
        app.modal,
        AppModal::SessionSwitcher {
            search_mode: true,
            ..
        }
    );

    if matches!(key.code, KeyCode::Tab) {
        app.view.switcher.jump_repo_section(1, &all_sessions, now_ms);
        return Vec::new();
    }
    if matches!(key.code, KeyCode::BackTab) {
        app.view
            .switcher
            .jump_repo_section(-1, &all_sessions, now_ms);
        return Vec::new();
    }

    if ctrl {
        match key.code {
            KeyCode::Char('j' | 'J') => {
                app.view.switcher.touch_interaction(now_ms);
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 1).min(item_len - 1);
                }
                return Vec::new();
            }
            KeyCode::Char('k' | 'K') => {
                app.view.switcher.touch_interaction(now_ms);
                app.view.switcher.selected_idx = if item_len == 0 {
                    0
                } else {
                    app.view
                        .switcher
                        .selected_idx
                        .min(item_len - 1)
                        .saturating_sub(1)
                };
                return Vec::new();
            }
            KeyCode::Char('r' | 'R') => {
                app.view.switcher.flush_pending(now_ms);
                return Vec::new();
            }
            KeyCode::Char('e' | 'E') => {
                app.view.switcher.toggle_empty_expanded(&all_sessions);
                return Vec::new();
            }
            KeyCode::Char('w' | 'W') => {
                if search_mode {
                    let mut ed = TextEditor::with_text(app.view.switcher.query.clone());
                    ed.delete_word_back();
                    app.view.switcher.set_query(ed.text, &all_sessions, now_ms);
                    return Vec::new();
                }
                return close_selected_switcher_sessions(app);
            }
            _ if search_mode && crate::input::keymap::is_word_backspace_key(&key) => {
                let mut ed = TextEditor::with_text(app.view.switcher.query.clone());
                ed.delete_word_back();
                app.view.switcher.set_query(ed.text, &all_sessions, now_ms);
                return Vec::new();
            }
            KeyCode::Char('u' | 'U') => {
                if search_mode {
                    app.view
                        .switcher
                        .set_query(String::new(), &all_sessions, now_ms);
                } else {
                    app.view.switcher.selected_idx =
                        app.view.switcher.selected_idx.saturating_sub(10);
                }
                return Vec::new();
            }
            KeyCode::Char('d' | 'D') if !search_mode => {
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 10).min(item_len - 1);
                }
                return Vec::new();
            }
            KeyCode::Char('a' | 'A') if !search_mode => {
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
                    app.view.visual_select.select_all(first_id.clone());
                    app.view.switcher.selected_idx = *last_idx;
                }
                return Vec::new();
            }
            _ => {}
        }
    }

    if search_mode {
        match key.code {
            KeyCode::Esc => {
                if !app.view.switcher.query.is_empty() {
                    app.view
                        .switcher
                        .set_query(String::new(), &all_sessions, now_ms);
                }
                if let AppModal::SessionSwitcher {
                    ref mut search_mode,
                    ..
                } = app.modal
                {
                    *search_mode = false;
                }
                Vec::new()
            }
            KeyCode::Up => {
                app.view.switcher.touch_interaction(now_ms);
                app.view.switcher.selected_idx = if item_len == 0 {
                    0
                } else {
                    app.view
                        .switcher
                        .selected_idx
                        .min(item_len - 1)
                        .saturating_sub(1)
                };
                Vec::new()
            }
            KeyCode::Down => {
                app.view.switcher.touch_interaction(now_ms);
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 1).min(item_len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                app.view.switcher.selected_idx =
                    app.view.switcher.selected_idx.saturating_sub(6);
                Vec::new()
            }
            KeyCode::PageDown => {
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 6).min(item_len - 1);
                }
                Vec::new()
            }
            _ if crate::input::keymap::is_word_backspace_key(&key) => {
                let mut ed = TextEditor::with_text(app.view.switcher.query.clone());
                ed.delete_word_back();
                app.view.switcher.set_query(ed.text, &all_sessions, now_ms);
                Vec::new()
            }
            _ if crate::input::keymap::is_plain_backspace_key(&key) => {
                let mut q = app.view.switcher.query.clone();
                q.pop();
                app.view.switcher.set_query(q, &all_sessions, now_ms);
                Vec::new()
            }
            KeyCode::Enter => {
                let mode = parse_switcher_query(&app.view.switcher.query);
                let actionable_indices: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, it)| match it {
                        DisplaySwitcherItem::HiddenEmptyToggle { .. } => None,
                        DisplaySwitcherItem::Session { row, .. } if row.tombstoned => None,
                        _ => Some(i),
                    })
                    .collect();
                if !matches!(mode, SwitcherMode::StatusFilter { .. })
                    && !app.view.switcher.query.trim().is_empty()
                    && actionable_indices.len() == 1
                {
                    app.view.switcher.selected_idx = actionable_indices[0];
                    return activate_selected_switcher_item(app, &items, now_ms);
                }
                let lock_filter = match mode {
                    SwitcherMode::Sessions { ref query } => !query.trim().is_empty(),
                    SwitcherMode::StatusFilter { .. } => true,
                    _ => false,
                };
                if lock_filter {
                    if let AppModal::SessionSwitcher {
                        ref mut search_mode,
                        ..
                    } = app.modal
                    {
                        *search_mode = false;
                    }
                    Vec::new()
                } else {
                    activate_selected_switcher_item(app, &items, now_ms)
                }
            }
            KeyCode::Char(ch) if !ctrl && !alt && !ch.is_control() => {
                let mut q = app.view.switcher.query.clone();
                q.push(ch);
                app.view.switcher.set_query(q, &all_sessions, now_ms);
                Vec::new()
            }
            _ => Vec::new(),
        }
    } else {
        match key.code {
            KeyCode::Esc => {
                let entered_web = matches!(
                    app.modal,
                    AppModal::SessionSwitcher {
                        entered_web_from_sessions: true,
                        ..
                    }
                );
                if app.view.visual_select.is_active() {
                    app.view.visual_select.clear();
                } else if entered_web
                    && matches!(
                        parse_switcher_query(&app.view.switcher.query),
                        SwitcherMode::WebChats { .. }
                    )
                {
                    if let AppModal::SessionSwitcher {
                        ref mut entered_web_from_sessions,
                        ..
                    } = app.modal
                    {
                        *entered_web_from_sessions = false;
                    }
                    app.view
                        .switcher
                        .set_query(String::new(), &all_sessions, now_ms);
                } else if !app.view.switcher.query.is_empty() {
                    app.view
                        .switcher
                        .set_query(String::new(), &all_sessions, now_ms);
                } else if app.view.switcher.show_archived {
                    app.view.switcher.toggle_show_archived(&all_sessions);
                } else {
                    app.modal = AppModal::None;
                }
                Vec::new()
            }
            KeyCode::Char('q') => {
                app.view.visual_select.clear();
                app.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Char('/') => {
                if let AppModal::SessionSwitcher {
                    ref mut search_mode,
                    ..
                } = app.modal
                {
                    *search_mode = true;
                }
                Vec::new()
            }
            KeyCode::Char('A') => {
                app.view.visual_select.clear();
                app.view.switcher.toggle_show_archived(&all_sessions);
                Vec::new()
            }
            KeyCode::Char('v') => {
                if let Some((sid, _, _)) = selected_switcher_session(app, &items) {
                    app.view.visual_select.toggle(sid.0);
                }
                Vec::new()
            }
            KeyCode::Char('u') => {
                if let Some((sid, _, _)) = selected_switcher_session(app, &items)
                    && app
                        .replica
                        .sessions
                        .get(&sid)
                        .is_some_and(|s| s.lifecycle.is_archived())
                {
                    return vec![HubCommand::UnarchiveSession(sid)];
                }
                activate_selected_switcher_item(app, &items, now_ms)
            }
            KeyCode::Char('j') | KeyCode::Down => {
                app.view.switcher.touch_interaction(now_ms);
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 1).min(item_len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.view.switcher.touch_interaction(now_ms);
                app.view.switcher.selected_idx = if item_len == 0 {
                    0
                } else {
                    app.view
                        .switcher
                        .selected_idx
                        .min(item_len - 1)
                        .saturating_sub(1)
                };
                Vec::new()
            }
            KeyCode::PageDown => {
                if item_len > 0 {
                    app.view.switcher.selected_idx =
                        (app.view.switcher.selected_idx + 6).min(item_len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                app.view.switcher.selected_idx =
                    app.view.switcher.selected_idx.saturating_sub(6);
                Vec::new()
            }
            KeyCode::Char('g') => {
                app.view.switcher.selected_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                app.view.switcher.selected_idx = item_len.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('p') => {
                app.view.switcher.preview_expanded_narrow =
                    !app.view.switcher.preview_expanded_narrow;
                Vec::new()
            }
            KeyCode::Char('o' | 'O') => {
                let from_web = matches!(
                    parse_switcher_query(&app.view.switcher.query),
                    SwitcherMode::WebChats { .. }
                );
                crate::reduce::action::open_folder_picker(app, false, from_web, now_ms)
            }
            KeyCode::Char('w' | 'W') => {
                app.view.visual_select.clear();
                if let AppModal::SessionSwitcher {
                    ref mut entered_web_from_sessions,
                    ref mut notice,
                    ..
                } = app.modal
                {
                    *entered_web_from_sessions = true;
                    *notice = None;
                }
                app.view
                    .switcher
                    .set_query("@".to_string(), &all_sessions, now_ms);
                Vec::new()
            }
            KeyCode::Char('n' | 'N') => {
                let cwd = selected_switcher_session(app, &items)
                    .and_then(|(id, _, _)| app.replica.sessions.get(&id))
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| {
                        crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string()
                    });
                crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
            }
            KeyCode::Char('f') => {
                let Some(parent_id) = selected_switcher_session(app, &items)
                    .map(|(id, _, _)| id.0)
                    .or_else(|| app.view.viewed_session_id().map(|id| id.0.clone()))
                else {
                    app.modal = AppModal::None;
                    app.view.status_banner =
                        Some("Send a message first to fork this chat.".to_string());
                    return Vec::new();
                };
                let cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
                app.modal = AppModal::None;
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id: Some(parent_id),
                    model_id: crate::queries::sessions::active_summary(&app.replica, &app.view).map(|s| s.model_id.clone()),
                    organizer_triage: false,
                    ..Default::default()
                })]
            }
            KeyCode::Char('r' | 'R') => {
                if matches!(
                    parse_switcher_query(&app.view.switcher.query),
                    SwitcherMode::WebChats { .. }
                ) {
                    return crate::input::slash::dispatch_slash_command(
                        app,
                        SlashCommand::Gw(GwCmdAction::Reload),
                        now_ms,
                    );
                }
                if let Some((sid, title, _)) = selected_switcher_session(app, &items) {
                    crate::reduce::action::open_rename_modal(app, sid, title);
                }
                Vec::new()
            }
            KeyCode::Char('t') => {
                if let Some((sid, _, _)) = selected_switcher_session(app, &items) {
                    crate::reduce::action::open_triage_editor(app, sid);
                }
                Vec::new()
            }
            KeyCode::Char('x' | 'X') => close_selected_switcher_sessions(app),
            KeyCode::Char('a') => {
                if app.view.switcher.show_archived {
                    activate_selected_switcher_item(app, &items, now_ms)
                } else {
                    close_selected_switcher_sessions(app)
                }
            }
            KeyCode::Char('d' | 'D') => {
                let targets = selected_switcher_targets(app, &items);
                app.view.visual_select.clear();
                crate::reduce::action::open_confirm_delete_many(app, targets);
                Vec::new()
            }
            KeyCode::Enter => activate_selected_switcher_item(app, &items, now_ms),
            KeyCode::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
                if let Some(slot) = ch.to_digit(10).map(|d| d as u16) {
                    let target_id = if app.view.frozen_slots.slot_map().contains_key(&slot) {
                        app.view.frozen_slots.resolve_slot(slot).cloned()
                    } else {
                        app.view
                            .switcher
                            .try_digit_jump(ch, &all_sessions)
                            .map(SessionId::from)
                    };
                    if let Some(target_id) = target_id
                        && app.replica.sessions.get(&target_id).is_some_and(|s| {
                            s.lifecycle.is_active()
                                && !app.view.frozen_slots.is_tombstoned(&s.id)
                        })
                    {
                        let carried = crate::reduce::action::take_unsent_home_draft_if_any(app);
                        app.view.visual_select.clear();
                        app.modal = AppModal::None;
                        let cmds = crate::reduce::server::select_viewed_session(app, &target_id, now_ms);
                        crate::reduce::action::restore_carried_draft(app, carried);
                        return cmds;
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

pub(crate) fn activate_selected_switcher_item(app: &mut App,
    items: &[DisplaySwitcherItem],
    now_ms: u64,
) -> Vec<HubCommand> {
    let idx = app
        .view
        .switcher
        .selected_idx
        .min(items.len().saturating_sub(1));
    let Some(selected) = items.get(idx) else {
        return Vec::new();
    };
    let web_target_cwd = match &app.modal {
        AppModal::SessionSwitcher {
            web_chat_target_cwd,
            ..
        } => web_chat_target_cwd.clone(),
        _ => None,
    };
    match selected {
        DisplaySwitcherItem::Session { row, .. } => {
            if row.tombstoned {
                return Vec::new();
            }
            let sid = SessionId::from(row.session_id.as_str());
            let is_archived = app
                .replica
                .sessions
                .get(&sid)
                .is_some_and(|s| s.lifecycle.is_archived());
            let carried = if app.view.viewed_session_id() != Some(&sid) {
                crate::reduce::action::take_unsent_home_draft_if_any(app)
            } else {
                None
            };
            app.view.visual_select.clear();
            app.modal = AppModal::None;
            let mut cmds = Vec::new();
            if is_archived {
                cmds.push(HubCommand::UnarchiveSession(sid.clone()));
            }
            cmds.extend(crate::reduce::server::select_viewed_session(app, &sid, now_ms));
            crate::reduce::action::restore_carried_draft(app, carried);
            cmds
        }
        DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
            crate::reduce::action::open_draft_session_in_cwd(app, cwd.clone(), slug.clone(), true)
        }
        DisplaySwitcherItem::WebChat(entry) => {
            app.modal = AppModal::None;
            let cwd = web_target_cwd
                .or_else(|| {
                    crate::queries::sessions::active_summary(&app.replica, &app.view)
                        .filter(|s| {
                            !crate::queries::sessions::is_home_dir_for_mode(
                                Path::new(&s.cwd),
                                app.view.home_dir.as_deref(),
                                app.view.is_remote,
                            )
                        })
                        .map(|s| s.cwd.clone())
                })
                .unwrap_or_else(|| app.view.default_cwd.clone());
            vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                cid: entry.id.clone(),
                cwd,
            })]
        }
        DisplaySwitcherItem::ActionCmd { id, .. } => {
            app.modal = AppModal::None;
            match *id {
                "new" => crate::reduce::action::open_draft_session_in_cwd(
                    app,
                    crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string(),
                    None,
                    false,
                ),
                "folder" => crate::reduce::action::open_folder_picker(app, true, false, now_ms),
                "btw" => {
                    app.view.right_dock_mode = match app.view.right_dock_mode {
                        RightDockMode::Margin | RightDockMode::History => RightDockMode::Btw,
                        RightDockMode::Btw => RightDockMode::Margin,
                    };
                    Vec::new()
                }
                "model" => {
                    crate::reduce::action::open_model_picker(app);
                    Vec::new()
                }
                "triage" => {
                    if let Some(sid) = app.view.viewed_session_id().cloned() {
                        crate::reduce::action::open_triage_editor(app, sid);
                    }
                    Vec::new()
                }
                "inbox" => {
                    app.modal = AppModal::ToastInbox { selected_idx: 0 };
                    Vec::new()
                }
                "keys" => {
                    app.modal = AppModal::KeymapHelp;
                    Vec::new()
                }
                "lock" => crate::reduce::action::toggle_active_lock(app),
                "archive" => {
                    if app.view.is_draft() {
                        crate::reduce::action::close_active_draft(app, now_ms)
                    } else {
                        app.view
                            .viewed_session_id()
                            .cloned()
                            .map(|sid| vec![HubCommand::ArchiveSession(sid)])
                            .unwrap_or_default()
                    }
                }
                "quit" => {
                    app.should_quit = true;
                    vec![HubCommand::Quit]
                }
                _ => Vec::new(),
            }
        }
        DisplaySwitcherItem::HiddenEmptyToggle { .. } => {
            let all = app.replica.all_sessions_sorted();
            app.view.switcher.toggle_empty_expanded(&all);
            Vec::new()
        }
    }
}

pub(crate) fn handle_picker_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let rows = crate::queries::catalog::visible_models(&app.replica, &app.view, &app.modal);
    let row_len = rows.len();

    let (search_mode, config_mode, config_tab, sel_idx, prov_idx, preview_effort) =
        match &app.modal {
            AppModal::ModelPicker(mp) => (
                mp.search_mode,
                mp.config_mode,
                mp.config_tab,
                mp.selected_idx.min(row_len.saturating_sub(1)),
                mp.provider_cursor_idx,
                mp.preview_effort,
            ),
            _ => return Vec::new(),
        };

    if search_mode {
        let on_provs = config_mode && config_tab == PickerConfigTab::Providers;
        let plen = if on_provs {
            crate::queries::catalog::visible_providers(&app.replica, &app.view, &app.modal).len()
        } else {
            row_len
        };
        let cur = if on_provs {
            prov_idx.min(plen.saturating_sub(1))
        } else {
            sel_idx
        };
        let apply_single = key.code == KeyCode::Enter
            && !ctrl
            && !alt
            && !config_mode
            && row_len == 1
            && matches!(
                &app.modal,
                AppModal::ModelPicker(mp) if !mp.query.trim().is_empty()
            );
        if apply_single
            && let Some(PickerRow::Model { model, .. }) = rows.first()
        {
            if let Some(active) =
                crate::queries::sessions::active_summary(&app.replica, &app.view).cloned()
            {
                let eff =
                    crate::queries::catalog::preview_effort_opt(&app.view, model, preview_effort);
                let force_seq = shift.then_some(app.replica.last_seq);
                app.modal = AppModal::None;
                return vec![HubCommand::PatchModel {
                    session_id: active.id,
                    req: PatchSessionModelRequest {
                        expected_rev: Some(active.rev),
                        model_id: Some(model.canonical_key()),
                        desired_effort: eff,
                        mode: None,
                        locked: None,
                        force_interrupt_expected_seq: force_seq,
                    },
                }];
            } else if app.view.is_draft() {
                let model = model.clone();
                crate::reduce::action::apply_draft_model_selection(app, &model, preview_effort);
                app.modal = AppModal::None;
                return Vec::new();
            }
        }
        let AppModal::ModelPicker(ref mut mp) = app.modal else {
            return Vec::new();
        };
        return match key.code {
            KeyCode::Esc => {
                mp.search_mode = false;
                if !mp.query.is_empty() {
                    mp.query.clear();
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                }
                Vec::new()
            }
            KeyCode::Enter => {
                mp.search_mode = false;
                Vec::new()
            }
            KeyCode::Up => {
                if plen > 0 {
                    let next = (cur + plen - 1) % plen;
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                }
                Vec::new()
            }
            KeyCode::Down => {
                if plen > 0 {
                    let next = (cur + 1) % plen;
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                }
                Vec::new()
            }
            KeyCode::Char('k' | 'K') if ctrl => {
                if plen > 0 {
                    let next = (cur + plen - 1) % plen;
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                }
                Vec::new()
            }
            KeyCode::Char('j' | 'J') if ctrl => {
                if plen > 0 {
                    let next = (cur + 1) % plen;
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                let next = cur.saturating_sub(6);
                if on_provs {
                    mp.provider_cursor_idx = next;
                } else {
                    mp.selected_idx = next;
                }
                Vec::new()
            }
            KeyCode::PageDown => {
                if plen > 0 {
                    let next = (cur + 6).min(plen - 1);
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                }
                Vec::new()
            }
            _ if crate::input::keymap::is_word_backspace_key(&key) => {
                let mut ed = TextEditor::with_text(mp.query.clone());
                ed.delete_word_back();
                mp.query = ed.text;
                mp.selected_idx = 0;
                mp.provider_cursor_idx = 0;
                Vec::new()
            }
            _ if crate::input::keymap::is_plain_backspace_key(&key) => {
                mp.query.pop();
                mp.selected_idx = 0;
                mp.provider_cursor_idx = 0;
                Vec::new()
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                mp.query.clear();
                mp.selected_idx = 0;
                mp.provider_cursor_idx = 0;
                Vec::new()
            }
            KeyCode::Char(ch) if !ctrl && !alt && !ch.is_control() => {
                mp.query.push(ch);
                mp.selected_idx = 0;
                mp.provider_cursor_idx = 0;
                Vec::new()
            }
            _ => Vec::new(),
        };
    }

    let reorder_delta: Option<isize> =
        if key.code == KeyCode::Char('J') || ((shift || alt) && key.code == KeyCode::Down) {
            Some(1)
        } else if key.code == KeyCode::Char('K') || ((shift || alt) && key.code == KeyCode::Up)
        {
            Some(-1)
        } else {
            None
        };

    let is_nav_down = (ctrl && matches!(key.code, KeyCode::Char('j' | 'J')))
        || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('j') | KeyCode::Down));
    let is_nav_up = (ctrl && matches!(key.code, KeyCode::Char('k' | 'K')))
        || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('k') | KeyCode::Up));

    if config_mode {
        match key.code {
            KeyCode::Esc => {
                if app.view.visual_select.is_active() {
                    app.view.visual_select.clear();
                    return Vec::new();
                }
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    if !mp.query.is_empty() {
                        mp.query.clear();
                        mp.selected_idx = 0;
                        mp.provider_cursor_idx = 0;
                        return Vec::new();
                    }
                    mp.config_mode = false;
                }
                return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
            }
            KeyCode::Char('q') if !ctrl => {
                app.view.visual_select.clear();
                app.modal = AppModal::None;
                return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
            }
            KeyCode::Char('/') => {
                app.view.visual_select.clear();
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.search_mode = true;
                }
                return Vec::new();
            }
            KeyCode::Enter | KeyCode::Char('c') if !ctrl => {
                app.view.visual_select.clear();
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.config_mode = false;
                }
                return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
            }
            KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l')
                if !ctrl =>
            {
                app.view.visual_select.clear();
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.config_tab = match mp.config_tab {
                        PickerConfigTab::Models => PickerConfigTab::Providers,
                        PickerConfigTab::Providers => PickerConfigTab::Models,
                    };
                }
                return Vec::new();
            }
            KeyCode::Char('H') => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.show_hidden_providers = !mp.show_hidden_providers;
                }
                return Vec::new();
            }
            _ => {}
        }

        if config_tab == PickerConfigTab::Providers {
            let provs = crate::queries::catalog::visible_providers(&app.replica, &app.view, &app.modal);
            let plen = provs.len();
            let pidx = prov_idx.min(plen.saturating_sub(1));
            if let Some(delta) = reorder_delta {
                if let Some((cursor_fam, _, _)) = provs.get(pidx).cloned() {
                    let all_fams: Vec<String> =
                        provs.iter().map(|(f, _, _)| f.clone()).collect();
                    let mut targets: Vec<String> = if app.view.visual_select.is_active() {
                        app.view
                            .visual_select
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
                    let order = app
                        .view
                        .ui_config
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
                        && let Some(npos) = app
                            .visible_providers()
                            .iter()
                            .position(|(f, _, _)| f == &cursor_fam)
                        && let AppModal::ModelPicker(ref mut mp) = app.modal
                    {
                        mp.provider_cursor_idx = npos;
                    }
                    return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
                }
                return Vec::new();
            }
            if is_nav_down {
                if plen > 0
                    && let AppModal::ModelPicker(ref mut mp) = app.modal
                {
                    mp.provider_cursor_idx = if app.view.visual_select.is_active() {
                        (pidx + 1).min(plen - 1)
                    } else {
                        (pidx + 1) % plen
                    };
                }
                return Vec::new();
            }
            if is_nav_up {
                if plen > 0
                    && let AppModal::ModelPicker(ref mut mp) = app.modal
                {
                    mp.provider_cursor_idx = if app.view.visual_select.is_active() {
                        pidx.saturating_sub(1)
                    } else {
                        (pidx + plen - 1) % plen
                    };
                }
                return Vec::new();
            }
            return match key.code {
                KeyCode::PageDown => {
                    if plen > 0
                        && let AppModal::ModelPicker(ref mut mp) = app.modal
                    {
                        mp.provider_cursor_idx = (pidx + 6).min(plen - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    if let AppModal::ModelPicker(ref mut mp) = app.modal {
                        mp.provider_cursor_idx = pidx.saturating_sub(6);
                    }
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    if let AppModal::ModelPicker(ref mut mp) = app.modal {
                        mp.provider_cursor_idx = 0;
                    }
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    if let AppModal::ModelPicker(ref mut mp) = app.modal {
                        mp.provider_cursor_idx = plen.saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Char('v') => {
                    if let Some((fam, _, _)) = provs.get(pidx) {
                        app.view.visual_select.toggle(fam.clone());
                    }
                    Vec::new()
                }
                KeyCode::Char('a' | 'A') if ctrl => {
                    if let Some((first_fam, _, _)) = provs.first() {
                        app.view.visual_select.select_all(first_fam.clone());
                        if let AppModal::ModelPicker(ref mut mp) = app.modal {
                            mp.provider_cursor_idx = plen.saturating_sub(1);
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char(' ') | KeyCode::Char('p') => {
                    if app.view.visual_select.is_active() {
                        let keys: Vec<String> =
                            provs.iter().map(|(f, _, _)| f.clone()).collect();
                        for i in app.view.visual_select.resolve_indices(&keys, pidx) {
                            if let Some(fam) = keys.get(i) {
                                crate::reduce::action::toggle_provider_visibility_in_config(app, fam);
                            }
                        }
                        app.view.visual_select.clear();
                        return vec![HubCommand::PostConfig(Box::new(
                            app.view.ui_config.clone(),
                        ))];
                    }
                    if let Some((fam, _, _)) = provs.get(pidx) {
                        let fam = fam.clone();
                        crate::reduce::action::toggle_provider_visibility_in_config(app, &fam);
                        return vec![HubCommand::PostConfig(Box::new(
                            app.view.ui_config.clone(),
                        ))];
                    }
                    Vec::new()
                }
                KeyCode::Char('R') => {
                    app.view.ui_config.model_effort.provider_order = None;
                    vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
                }
                _ => Vec::new(),
            };
        }

        if let Some(delta) = reorder_delta {
            return crate::reduce::action::reorder_models_in_picker(app, &rows, sel_idx, delta);
        }
        if is_nav_down {
            if row_len > 0
                && let AppModal::ModelPicker(ref mut mp) = app.modal
            {
                mp.selected_idx = if app.view.visual_select.is_active() {
                    (sel_idx + 1).min(row_len - 1)
                } else {
                    (sel_idx + 1) % row_len
                };
            }
            return Vec::new();
        }
        if is_nav_up {
            if row_len > 0
                && let AppModal::ModelPicker(ref mut mp) = app.modal
            {
                mp.selected_idx = if app.view.visual_select.is_active() {
                    sel_idx.saturating_sub(1)
                } else {
                    (sel_idx + row_len - 1) % row_len
                };
            }
            return Vec::new();
        }

        return match key.code {
            KeyCode::PageDown => {
                if row_len > 0
                    && let AppModal::ModelPicker(ref mut mp) = app.modal
                {
                    mp.selected_idx = (sel_idx + 6).min(row_len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.selected_idx = sel_idx.saturating_sub(6);
                }
                Vec::new()
            }
            KeyCode::Char('g') => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.selected_idx = 0;
                }
                Vec::new()
            }
            KeyCode::Char('G') => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.selected_idx = row_len.saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Char('v') => {
                if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                    app.view.visual_select.toggle(model.canonical_key());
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
                    app.view.visual_select.select_all(first_id.clone());
                    if let AppModal::ModelPicker(ref mut mp) = app.modal {
                        mp.selected_idx = *last_idx;
                    }
                }
                Vec::new()
            }
            KeyCode::Char(' ') => {
                if app.view.visual_select.is_active() {
                    let keys: Vec<String> = rows
                        .iter()
                        .map(|r| {
                            let PickerRow::Model { model, .. } = r;
                            model.canonical_key()
                        })
                        .collect();
                    for i in app.view.visual_select.resolve_indices(&keys, sel_idx) {
                        if let Some(PickerRow::Model { model, .. }) = rows.get(i) {
                            crate::reduce::action::toggle_model_visibility_in_config(app, model);
                        }
                    }
                    app.view.visual_select.clear();
                    return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
                }
                if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                    crate::reduce::action::toggle_model_visibility_in_config(app, model);
                    return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
                }
                Vec::new()
            }
            KeyCode::Char('p') => {
                if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                    let slug = model.provider_slug().to_string();
                    crate::reduce::action::toggle_provider_visibility_in_config(app, &slug);
                    return vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))];
                }
                Vec::new()
            }
            KeyCode::Char('R') => {
                let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) else {
                    return Vec::new();
                };
                let slug = model.provider_slug().to_string();
                if let Some(ref mut order) = app.view.ui_config.model_effort.model_order {
                    order.retain(|tok| {
                        !app.replica.models.iter().any(|m| {
                            m.provider_slug() == slug && crate::queries::catalog::model_matches_token(m, tok)
                        })
                    });
                    if order.is_empty() {
                        app.view.ui_config.model_effort.model_order = None;
                    }
                }
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            _ => Vec::new(),
        };
    }

    if let Some(delta) = reorder_delta {
        return crate::reduce::action::reorder_models_in_picker(app, &rows, sel_idx, delta);
    }
    if is_nav_down {
        if row_len > 0
            && let AppModal::ModelPicker(ref mut mp) = app.modal
        {
            mp.selected_idx = if app.view.visual_select.is_active() {
                (sel_idx + 1).min(row_len - 1)
            } else {
                (sel_idx + 1) % row_len
            };
        }
        return Vec::new();
    }
    if is_nav_up {
        if row_len > 0
            && let AppModal::ModelPicker(ref mut mp) = app.modal
        {
            mp.selected_idx = if app.view.visual_select.is_active() {
                sel_idx.saturating_sub(1)
            } else {
                (sel_idx + row_len - 1) % row_len
            };
        }
        return Vec::new();
    }

    if ctrl {
        match key.code {
            KeyCode::Char('m') | KeyCode::Char('M') => return crate::reduce::action::cycle_active_mode(app),
            KeyCode::Char('l') | KeyCode::Char('L') => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.leaving_soon_expanded = !mp.leaving_soon_expanded;
                }
                return Vec::new();
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                if let AppModal::ModelPicker(ref mut mp) = app.modal {
                    mp.selected_idx = sel_idx.saturating_sub(10);
                }
                return Vec::new();
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                if row_len > 0
                    && let AppModal::ModelPicker(ref mut mp) = app.modal
                {
                    mp.selected_idx = (sel_idx + 10).min(row_len - 1);
                }
                return Vec::new();
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Esc => {
            if app.view.visual_select.is_active() {
                app.view.visual_select.clear();
            } else if let AppModal::ModelPicker(ref mut mp) = app.modal
                && !mp.query.is_empty()
            {
                mp.query.clear();
                mp.selected_idx = 0;
            } else {
                app.modal = AppModal::None;
            }
            Vec::new()
        }
        KeyCode::Char('q') => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('/') => {
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.search_mode = true;
            }
            Vec::new()
        }
        KeyCode::Char('c') => {
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.config_mode = true;
            }
            Vec::new()
        }
        KeyCode::Char('g') => {
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.selected_idx = 0;
            }
            Vec::new()
        }
        KeyCode::Char('G') => {
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.selected_idx = row_len.saturating_sub(1);
            }
            Vec::new()
        }
        KeyCode::PageDown => {
            if row_len > 0
                && let AppModal::ModelPicker(ref mut mp) = app.modal
            {
                mp.selected_idx = (sel_idx + 6).min(row_len - 1);
            }
            Vec::new()
        }
        KeyCode::PageUp => {
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.selected_idx = sel_idx.saturating_sub(6);
            }
            Vec::new()
        }
        KeyCode::Char('L') => crate::reduce::action::toggle_active_lock(app),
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
            if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                if !model.has_reasoning() {
                    return Vec::new();
                }
                let ck = model.canonical_key();
                let cur = app
                    .view
                    .model_efforts
                    .get(&ck)
                    .or_else(|| app.view.model_efforts.get(&model.id))
                    .copied()
                    .or(model.default_effort)
                    .or(Some(preview_effort));
                if let Some(next) = step_effort_opt(cur, &model.supported_efforts, delta) {
                    app.view.model_efforts.insert(ck, next);
                    if let AppModal::ModelPicker(ref mut mp) = app.modal {
                        mp.preview_effort = next;
                    }
                }
            } else if let Some(next) = step_effort_opt(Some(preview_effort), &EffortLevel::ALL, delta)
                && let AppModal::ModelPicker(ref mut mp) = app.modal
            {
                mp.preview_effort = next;
            }
            Vec::new()
        }
        KeyCode::Char('f') => {
            if let Some(PickerRow::Model { model, pinned, .. }) = rows.get(sel_idx) {
                let key = model.canonical_key();
                return if *pinned {
                    vec![HubCommand::UnpinModel(key)]
                } else {
                    vec![HubCommand::PinModel(key)]
                };
            }
            Vec::new()
        }
        KeyCode::Enter => {
            let Some(row) = rows.get(sel_idx) else {
                return Vec::new();
            };
            match row {
                PickerRow::Model { model, .. } => {
                    if let Some(active) =
                        crate::queries::sessions::active_summary(&app.replica, &app.view).cloned()
                    {
                        let eff = crate::queries::catalog::preview_effort_opt(
                            &app.view,
                            model,
                            preview_effort,
                        );
                        let force_seq = shift.then_some(app.replica.last_seq);
                        app.modal = AppModal::None;
                        vec![HubCommand::PatchModel {
                            session_id: active.id,
                            req: PatchSessionModelRequest {
                                expected_rev: Some(active.rev),
                                model_id: Some(model.canonical_key()),
                                desired_effort: eff,
                                mode: None,
                                locked: None,
                                force_interrupt_expected_seq: force_seq,
                            },
                        }]
                    } else if app.view.is_draft() {
                        let model = model.clone();
                        crate::reduce::action::apply_draft_model_selection(
                            app,
                            &model,
                            preview_effort,
                        );
                        app.modal = AppModal::None;
                        Vec::new()
                    } else {
                        Vec::new()
                    }
                }
            }
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_inbox_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let len = app.replica.toast_inbox.len();
    let AppModal::ToastInbox { selected_idx } = &mut app.modal else {
        return Vec::new();
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if len > 0 {
                *selected_idx = (*selected_idx).min(len - 1).saturating_sub(1);
            }
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if len > 0 {
                *selected_idx = (*selected_idx + 1).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::Char('g') => {
            *selected_idx = 0;
            Vec::new()
        }
        KeyCode::Char('G') => {
            *selected_idx = len.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Enter => {
            let idx = (*selected_idx).min(len.saturating_sub(1));
            if let Some(rec) = app.replica.toast_inbox.get(idx)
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
