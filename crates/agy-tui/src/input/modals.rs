use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agy_protocol::session::{
    EffortLevel, ElicitFieldKind, ElicitationReplyAction, ElicitationReplyRequest,
    PermissionMode, PromptDelivery, SessionId, SessionSummaryLite,
};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, BrowseDirEntryDto, CreateSessionRequest,
    OpenWebChatRequest, PatchSessionModelRequest, PatchTriageRequest, QueueActionRequest,
    expand_folder_query_path, format_display_path, parse_folder_input,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, HubCommand};
use crate::commands::{ClipTarget, GwCmdAction, ModeCmdAction, SlashCommand};
use crate::state::modal::{
    AppModal, ElicitationUiState, FolderPickerState, FolderPickerTab, TriageEditorField,
};
use crate::state::view::{DisplaySwitcherItem, ElicitationHit, FocusPane, PickerRow, RightDockMode};
use crate::ui::question_dock::{
    ElicitStep, build_elicit_steps, is_confirm_tab, is_other_option, step_option_count,
    total_tabs, validate_elicitation_values,
};
use crate::widgets::picker_state::{PickerConfigTab, move_item_in_order, step_effort_opt};
use crate::widgets::switcher_state::{SwitcherMode, parse_switcher_query};
use crate::widgets::word_edit::TextEditor;

fn remove_inline_other_option(
    req: &agy_protocol::session::ElicitationRequest,
    step: ElicitStep,
    vals: &mut BTreeMap<String, serde_json::Value>,
) {
    if let ElicitStep::Choice {
        field_idx,
        other_inline_option_idx: Some(oi),
        ..
    } = step
        && let Some(choice_field) = req.fields.get(field_idx)
        && let ElicitFieldKind::Enum { options, multi } = &choice_field.kind
        && let Some(other_lbl) = options.get(oi)
    {
        if *multi {
            if let Some(serde_json::Value::Array(arr)) = vals.get_mut(&choice_field.name) {
                arr.retain(|v| v.as_str() != Some(other_lbl.as_str()));
            }
        } else if vals.get(&choice_field.name).and_then(serde_json::Value::as_str)
            == Some(other_lbl.as_str())
        {
            vals.remove(&choice_field.name);
        }
    }
}

fn commit_elicit_editor_for_step(
    req: &agy_protocol::session::ElicitationRequest,
    step: ElicitStep,
    custom_editing: bool,
    vals: &mut BTreeMap<String, serde_json::Value>,
    ed: &TextEditor,
) {
    if custom_editing {
        if let Some(other_idx) = step.other_field_idx()
            && let Some(other_field) = req.fields.get(other_idx)
        {
            let trimmed = ed.text.trim();
            if trimmed.is_empty() {
                vals.remove(&other_field.name);
                remove_inline_other_option(req, step, vals);
            } else {
                vals.insert(
                    other_field.name.clone(),
                    serde_json::Value::String(ed.text.clone()),
                );
                if let ElicitStep::Choice {
                    field_idx,
                    other_inline_option_idx,
                    ..
                } = step
                    && let Some(choice_field) = req.fields.get(field_idx)
                    && let ElicitFieldKind::Enum { options, multi } = &choice_field.kind
                {
                    if let Some(oi) = other_inline_option_idx
                        && let Some(other_lbl) = options.get(oi)
                    {
                        if *multi {
                            let mut set: BTreeSet<String> = vals
                                .get(&choice_field.name)
                                .and_then(serde_json::Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(serde_json::Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default();
                            set.insert(other_lbl.clone());
                            let ordered: Vec<serde_json::Value> = options
                                .iter()
                                .filter(|o| set.contains(o.as_str()))
                                .cloned()
                                .map(serde_json::Value::String)
                                .collect();
                            vals.insert(
                                choice_field.name.clone(),
                                serde_json::Value::Array(ordered),
                            );
                        } else {
                            vals.insert(
                                choice_field.name.clone(),
                                serde_json::Value::String(other_lbl.clone()),
                            );
                        }
                    } else if !*multi {
                        vals.remove(&choice_field.name);
                    }
                }
            }
        }
        return;
    }
    let Some(field) = req.fields.get(step.field_idx()) else {
        return;
    };
    match field.kind {
        ElicitFieldKind::Text { .. } => {
            if ed.text.is_empty() {
                vals.remove(&field.name);
            } else {
                vals.insert(
                    field.name.clone(),
                    serde_json::Value::String(ed.text.clone()),
                );
            }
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
}

fn load_elicit_editor_for_step(
    req: &agy_protocol::session::ElicitationRequest,
    step: ElicitStep,
    custom_editing: bool,
    vals: &BTreeMap<String, serde_json::Value>,
    ed: &mut TextEditor,
) {
    let target_idx = if custom_editing {
        step.other_field_idx()
    } else {
        matches!(step, ElicitStep::Text { .. } | ElicitStep::Number { .. })
            .then_some(step.field_idx())
    };
    let Some(field) = target_idx.and_then(|idx| req.fields.get(idx)) else {
        ed.clear();
        return;
    };
    let text = match vals.get(&field.name) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    ed.set_text(text);
}

fn switch_elicit_tab(
    req: Option<&agy_protocol::session::ElicitationRequest>,
    steps: &[ElicitStep],
    target_tab: usize,
    field_idx: &mut usize,
    vals: &mut BTreeMap<String, serde_json::Value>,
    ed: &mut TextEditor,
    ui: &mut ElicitationUiState,
) {
    if let Some(r) = req
        && !is_confirm_tab(steps, ui.active_tab)
        && let Some(cur_step) = steps.get(ui.active_tab).copied()
    {
        commit_elicit_editor_for_step(r, cur_step, ui.custom_editing, vals, ed);
    }
    let count = total_tabs(steps);
    let next = target_tab.min(count.saturating_sub(1));
    ui.active_tab = next;
    ui.custom_editing = false;
    ui.option_cursor = 0;
    ui.list_scroll = 0;
    ui.follow_focus = true;
    ui.validation_error = None;
    if let Some(r) = req
        && !is_confirm_tab(steps, next)
        && let Some(next_step) = steps.get(next).copied()
    {
        *field_idx = next_step.field_idx();
        load_elicit_editor_for_step(r, next_step, false, vals, ed);
    } else {
        ed.clear();
    }
}

fn toggle_multi_option(
    field_name: &str,
    options: &[String],
    opt_idx: usize,
    vals: &mut BTreeMap<String, serde_json::Value>,
) {
    let Some(target_opt) = options.get(opt_idx) else {
        return;
    };
    let mut selected: BTreeSet<String> = vals
        .get(field_name)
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
    vals.insert(field_name.to_string(), serde_json::Value::Array(ordered));
}

fn pick_single_choice(
    req: &agy_protocol::session::ElicitationRequest,
    step: ElicitStep,
    opt_idx: usize,
    vals: &mut BTreeMap<String, serde_json::Value>,
) {
    let Some(field) = req.fields.get(step.field_idx()) else {
        return;
    };
    if let ElicitFieldKind::Enum { options, multi: false } = &field.kind
        && let Some(chosen) = options.get(opt_idx)
    {
        vals.insert(field.name.clone(), serde_json::Value::String(chosen.clone()));
        if !is_other_option(req, step, opt_idx)
            && let Some(other_idx) = step.other_field_idx()
            && let Some(other_field) = req.fields.get(other_idx)
        {
            vals.remove(&other_field.name);
        }
    }
}

fn try_submit_elicitation(app: &mut App) -> Vec<HubCommand> {
    let AppModal::Elicitation {
        request_id,
        field_idx,
        values,
        text_editor,
        ui,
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
    if let Some(ref req) = req_opt {
        let steps = build_elicit_steps(&req.fields);
        if !is_confirm_tab(&steps, ui.active_tab)
            && let Some(cur_step) = steps.get(ui.active_tab).copied()
        {
            commit_elicit_editor_for_step(req, cur_step, ui.custom_editing, values, text_editor);
        }
        if let Err((fail_step, msg)) = validate_elicitation_values(req, values) {
            if fail_step != ui.active_tab {
                switch_elicit_tab(Some(req), &steps, fail_step, field_idx, values, text_editor, ui);
            }
            ui.validation_error = Some(msg);
            return Vec::new();
        }
    }
    let accepted_values = values.clone();
    app.view.collapsed_elicitations.remove(&req_id);
    app.modal = AppModal::None;
    vec![HubCommand::ReplyElicitation {
        request_id: req_id,
        req: ElicitationReplyRequest {
            action: ElicitationReplyAction::Accept,
            values: accepted_values,
        },
    }]
}

pub(crate) fn commit_current_elicitation_editor(app: &mut App) {
    let AppModal::Elicitation {
        request_id,
        values,
        text_editor,
        ui,
        ..
    } = &mut app.modal
    else {
        return;
    };
    let Some(req) = app
        .replica
        .pending_elicitations
        .iter()
        .find(|r| r.request_id == *request_id)
        .cloned()
    else {
        return;
    };
    let steps = build_elicit_steps(&req.fields);
    if !is_confirm_tab(&steps, ui.active_tab)
        && let Some(step) = steps.get(ui.active_tab).copied()
    {
        commit_elicit_editor_for_step(&req, step, ui.custom_editing, values, text_editor);
    }
}

fn select_elicitation_option(app: &mut App, opt_idx: usize, auto_advance: bool) -> Vec<HubCommand> {
    let should_submit = {
        let AppModal::Elicitation {
            request_id,
            field_idx,
            values,
            text_editor,
            ui,
        } = &mut app.modal
        else {
            return Vec::new();
        };
        let Some(req) = app
            .replica
            .pending_elicitations
            .iter()
            .find(|r| r.request_id == *request_id)
            .cloned()
        else {
            return Vec::new();
        };
        let steps = build_elicit_steps(&req.fields);
        if is_confirm_tab(&steps, ui.active_tab) {
            return Vec::new();
        }
        let Some(step) = steps.get(ui.active_tab).copied() else {
            return Vec::new();
        };
        let opt_count = step_option_count(&req, step);
        if opt_idx >= opt_count {
            return Vec::new();
        }
        ui.option_cursor = opt_idx;
        ui.follow_focus = true;
        ui.validation_error = None;
        match step {
            ElicitStep::Choice {
                field_idx: fidx,
                other_field_idx,
                ..
            } => {
                let Some(field) = req.fields.get(fidx) else {
                    return Vec::new();
                };
                let ElicitFieldKind::Enum { options, multi } = &field.kind else {
                    return Vec::new();
                };
                if is_other_option(&req, step, opt_idx) {
                    if *multi
                        && let Some(oi) = other_field_idx
                        && let Some(other_field) = req.fields.get(oi)
                        && let Some(serde_json::Value::String(existing)) =
                            values.get(&other_field.name)
                        && !existing.trim().is_empty()
                        && !auto_advance
                    {
                        values.remove(&other_field.name);
                        remove_inline_other_option(&req, step, values);
                        return Vec::new();
                    }
                    ui.custom_editing = true;
                    load_elicit_editor_for_step(&req, step, true, values, text_editor);
                    return Vec::new();
                }
                if ui.custom_editing {
                    commit_elicit_editor_for_step(&req, step, true, values, text_editor);
                    ui.custom_editing = false;
                }
                if *multi {
                    toggle_multi_option(&field.name, options, opt_idx, values);
                    false
                } else {
                    pick_single_choice(&req, step, opt_idx, values);
                    if auto_advance {
                        if steps.len() == 1 {
                            true
                        } else {
                            let next_tab = ui.active_tab + 1;
                            switch_elicit_tab(
                                Some(&req),
                                &steps,
                                next_tab,
                                field_idx,
                                values,
                                text_editor,
                                ui,
                            );
                            false
                        }
                    } else {
                        false
                    }
                }
            }
            ElicitStep::Boolean { field_idx: fidx } => {
                let Some(field) = req.fields.get(fidx) else {
                    return Vec::new();
                };
                values.insert(field.name.clone(), serde_json::Value::Bool(opt_idx == 0));
                if auto_advance {
                    if steps.len() == 1 {
                        true
                    } else {
                        let next_tab = ui.active_tab + 1;
                        switch_elicit_tab(
                            Some(&req),
                            &steps,
                            next_tab,
                            field_idx,
                            values,
                            text_editor,
                            ui,
                        );
                        false
                    }
                } else {
                    false
                }
            }
            _ => false,
        }
    };
    if should_submit {
        try_submit_elicitation(app)
    } else {
        Vec::new()
    }
}

pub(crate) fn handle_elicitation_click(app: &mut App, hit: ElicitationHit) -> Vec<HubCommand> {
    match hit {
        ElicitationHit::ToggleCollapse => {
            crate::reduce::action::collapse_elicitation_modal(app);
            Vec::new()
        }
        ElicitationHit::Dismiss => {
            let AppModal::Elicitation { request_id, .. } =
                std::mem::replace(&mut app.modal, AppModal::None)
            else {
                return Vec::new();
            };
            app.view.collapsed_elicitations.remove(&request_id);
            vec![HubCommand::ReplyElicitation {
                request_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Cancel,
                    values: BTreeMap::new(),
                },
            }]
        }
        ElicitationHit::Submit => try_submit_elicitation(app),
        ElicitationHit::Tab(idx) => {
            let AppModal::Elicitation {
                request_id,
                field_idx,
                values,
                text_editor,
                ui,
            } = &mut app.modal
            else {
                return Vec::new();
            };
            let req = app
                .replica
                .pending_elicitations
                .iter()
                .find(|r| r.request_id == *request_id)
                .cloned();
            let steps = req
                .as_ref()
                .map(|r| build_elicit_steps(&r.fields))
                .unwrap_or_default();
            switch_elicit_tab(req.as_ref(), &steps, idx, field_idx, values, text_editor, ui);
            Vec::new()
        }
        ElicitationHit::PrevTab | ElicitationHit::NextTab => {
            let AppModal::Elicitation {
                request_id,
                field_idx,
                values,
                text_editor,
                ui,
            } = &mut app.modal
            else {
                return Vec::new();
            };
            let req = app
                .replica
                .pending_elicitations
                .iter()
                .find(|r| r.request_id == *request_id)
                .cloned();
            let steps = req
                .as_ref()
                .map(|r| build_elicit_steps(&r.fields))
                .unwrap_or_default();
            let cnt = total_tabs(&steps);
            let target = if hit == ElicitationHit::NextTab {
                (ui.active_tab + 1) % cnt
            } else {
                (ui.active_tab + cnt - 1) % cnt
            };
            switch_elicit_tab(req.as_ref(), &steps, target, field_idx, values, text_editor, ui);
            Vec::new()
        }
        ElicitationHit::Option(oi) => select_elicitation_option(app, oi, true),
        ElicitationHit::CustomInput => {
            let AppModal::Elicitation {
                request_id,
                values,
                text_editor,
                ui,
                ..
            } = &mut app.modal
            else {
                return Vec::new();
            };
            let Some(req) = app
                .replica
                .pending_elicitations
                .iter()
                .find(|r| r.request_id == *request_id)
                .cloned()
            else {
                return Vec::new();
            };
            let steps = build_elicit_steps(&req.fields);
            if let Some(step) = steps.get(ui.active_tab).copied()
                && let ElicitStep::Choice {
                    field_idx: fidx,
                    other_field_idx: Some(_),
                    other_inline_option_idx,
                } = step
            {
                let opt_pos = other_inline_option_idx.unwrap_or_else(|| {
                    req.fields
                        .get(fidx)
                        .and_then(|f| match &f.kind {
                            ElicitFieldKind::Enum { options, .. } => Some(options.len()),
                            _ => None,
                        })
                        .unwrap_or(0)
                });
                ui.option_cursor = opt_pos;
                ui.custom_editing = true;
                ui.follow_focus = true;
                load_elicit_editor_for_step(&req, step, true, values, text_editor);
            }
            Vec::new()
        }
    }
}

pub(crate) fn handle_elicitation_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let (req_id, req_opt, steps, active_tab, custom_editing) = {
        let AppModal::Elicitation { request_id, ui, .. } = &app.modal else {
            return Vec::new();
        };
        let req_opt = app
            .replica
            .pending_elicitations
            .iter()
            .find(|r| r.request_id == *request_id)
            .cloned();
        let steps = req_opt
            .as_ref()
            .map(|r| build_elicit_steps(&r.fields))
            .unwrap_or_default();
        (
            request_id.clone(),
            req_opt,
            steps,
            ui.active_tab,
            ui.custom_editing,
        )
    };

    let confirm = is_confirm_tab(&steps, active_tab);
    let active_step = if confirm {
        None
    } else {
        steps.get(active_tab).copied()
    };
    let is_typing = custom_editing
        || matches!(
            active_step,
            Some(ElicitStep::Text { .. } | ElicitStep::Number { .. })
        );
    let opt_count = match (&req_opt, active_step) {
        (Some(req), Some(step)) => step_option_count(req, step),
        _ => 0,
    };

    if ctrl && !is_typing && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
        app.view.collapsed_elicitations.remove(&req_id);
        app.modal = AppModal::None;
        return vec![HubCommand::ReplyElicitation {
            request_id: req_id,
            req: ElicitationReplyRequest {
                action: ElicitationReplyAction::Decline,
                values: BTreeMap::new(),
            },
        }];
    }

    match key.code {
        KeyCode::Esc => {
            if custom_editing {
                if let AppModal::Elicitation {
                    values,
                    text_editor,
                    ui,
                    ..
                } = &mut app.modal
                {
                    if let (Some(req), Some(step)) = (&req_opt, active_step) {
                        commit_elicit_editor_for_step(req, step, true, values, text_editor);
                    }
                    ui.custom_editing = false;
                }
                return Vec::new();
            }
            app.view.collapsed_elicitations.remove(&req_id);
            app.modal = AppModal::None;
            vec![HubCommand::ReplyElicitation {
                request_id: req_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Cancel,
                    values: BTreeMap::new(),
                },
            }]
        }
        KeyCode::Tab => {
            if steps.len() > 1
                && let AppModal::Elicitation {
                    field_idx,
                    values,
                    text_editor,
                    ui,
                    ..
                } = &mut app.modal
            {
                let cnt = total_tabs(&steps);
                switch_elicit_tab(
                    req_opt.as_ref(),
                    &steps,
                    (ui.active_tab + 1) % cnt,
                    field_idx,
                    values,
                    text_editor,
                    ui,
                );
            }
            Vec::new()
        }
        KeyCode::BackTab => {
            if steps.len() > 1
                && let AppModal::Elicitation {
                    field_idx,
                    values,
                    text_editor,
                    ui,
                    ..
                } = &mut app.modal
            {
                let cnt = total_tabs(&steps);
                switch_elicit_tab(
                    req_opt.as_ref(),
                    &steps,
                    (ui.active_tab + cnt - 1) % cnt,
                    field_idx,
                    values,
                    text_editor,
                    ui,
                );
            }
            Vec::new()
        }
        KeyCode::Left | KeyCode::Char('h') if !is_typing && !ctrl => {
            if let AppModal::Elicitation {
                field_idx,
                values,
                text_editor,
                ui,
                ..
            } = &mut app.modal
            {
                if steps.len() > 1 {
                    let cnt = total_tabs(&steps);
                    switch_elicit_tab(
                        req_opt.as_ref(),
                        &steps,
                        (ui.active_tab + cnt - 1) % cnt,
                        field_idx,
                        values,
                        text_editor,
                        ui,
                    );
                } else if opt_count > 0 {
                    ui.option_cursor = (ui.option_cursor + opt_count - 1) % opt_count;
                    ui.follow_focus = true;
                }
            }
            Vec::new()
        }
        KeyCode::Right | KeyCode::Char('l') if !is_typing && !ctrl => {
            if let AppModal::Elicitation {
                field_idx,
                values,
                text_editor,
                ui,
                ..
            } = &mut app.modal
            {
                if steps.len() > 1 {
                    let cnt = total_tabs(&steps);
                    switch_elicit_tab(
                        req_opt.as_ref(),
                        &steps,
                        (ui.active_tab + 1) % cnt,
                        field_idx,
                        values,
                        text_editor,
                        ui,
                    );
                } else if opt_count > 0 {
                    ui.option_cursor = (ui.option_cursor + 1) % opt_count;
                    ui.follow_focus = true;
                }
            }
            Vec::new()
        }
        KeyCode::Up if custom_editing => {
            if let AppModal::Elicitation {
                values,
                text_editor,
                ui,
                ..
            } = &mut app.modal
            {
                if let (Some(req), Some(step)) = (&req_opt, active_step) {
                    commit_elicit_editor_for_step(req, step, true, values, text_editor);
                }
                ui.custom_editing = false;
                ui.follow_focus = true;
                if opt_count > 0 {
                    ui.option_cursor = ui.option_cursor.saturating_sub(1);
                }
            }
            Vec::new()
        }
        KeyCode::Up | KeyCode::Char('k') if !is_typing && !ctrl => {
            if let AppModal::Elicitation {
                request_id,
                values,
                ui,
                ..
            } = &mut app.modal
            {
                if confirm {
                    let max_s = app
                        .view
                        .hit_map
                        .elicitation_dock_rect
                        .map(|rect| {
                            let th = crate::theme::ThemeStyles::from_palette(
                                crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
                            );
                            crate::ui::question_dock::dock_max_scroll(
                                &app.replica,
                                request_id,
                                values,
                                ui,
                                rect,
                                &th,
                            )
                        })
                        .unwrap_or(1024);
                    ui.follow_focus = false;
                    ui.list_scroll = ui.list_scroll.min(max_s).saturating_sub(1);
                } else if opt_count > 0 {
                    ui.option_cursor = (ui.option_cursor + opt_count - 1) % opt_count;
                    ui.follow_focus = true;
                }
            }
            Vec::new()
        }
        KeyCode::Down | KeyCode::Char('j') if !is_typing && !ctrl => {
            if let AppModal::Elicitation {
                request_id,
                values,
                ui,
                ..
            } = &mut app.modal
            {
                if confirm {
                    let max_s = app
                        .view
                        .hit_map
                        .elicitation_dock_rect
                        .map(|rect| {
                            let th = crate::theme::ThemeStyles::from_palette(
                                crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
                            );
                            crate::ui::question_dock::dock_max_scroll(
                                &app.replica,
                                request_id,
                                values,
                                ui,
                                rect,
                                &th,
                            )
                        })
                        .unwrap_or(1024);
                    ui.follow_focus = false;
                    ui.list_scroll = ui.list_scroll.saturating_add(1).min(max_s);
                } else if opt_count > 0 {
                    ui.option_cursor = (ui.option_cursor + 1) % opt_count;
                    ui.follow_focus = true;
                }
            }
            Vec::new()
        }
        KeyCode::Char(ch @ '1'..='9') if !ctrl && !is_typing && !confirm => {
            let idx = usize::from((ch as u8) - b'1');
            if idx < opt_count {
                return select_elicitation_option(app, idx, true);
            }
            Vec::new()
        }
        KeyCode::Char(' ') if !is_typing && !confirm => {
            let cur_opt = match &app.modal {
                AppModal::Elicitation { ui, .. } => ui.option_cursor,
                _ => 0,
            };
            if opt_count > 0 {
                return select_elicitation_option(app, cur_opt.min(opt_count - 1), false);
            }
            Vec::new()
        }
        KeyCode::Enter => {
            if confirm || steps.is_empty() {
                return try_submit_elicitation(app);
            }
            let Some(step) = active_step else {
                return try_submit_elicitation(app);
            };
            if custom_editing {
                let should_submit = {
                    let AppModal::Elicitation {
                        field_idx,
                        values,
                        text_editor,
                        ui,
                        ..
                    } = &mut app.modal
                    else {
                        return Vec::new();
                    };
                    let trimmed_non_empty = !text_editor.text.trim().is_empty();
                    let is_multi = req_opt
                        .as_ref()
                        .and_then(|r| r.fields.get(step.field_idx()))
                        .is_some_and(|f| {
                            matches!(f.kind, ElicitFieldKind::Enum { multi: true, .. })
                        });
                    if let Some(ref req) = req_opt {
                        commit_elicit_editor_for_step(req, step, true, values, text_editor);
                    }
                    ui.custom_editing = false;
                    ui.follow_focus = true;
                    ui.validation_error = None;
                    if !is_multi && trimmed_non_empty {
                        if steps.len() == 1 {
                            true
                        } else {
                            switch_elicit_tab(
                                req_opt.as_ref(),
                                &steps,
                                ui.active_tab + 1,
                                field_idx,
                                values,
                                text_editor,
                                ui,
                            );
                            false
                        }
                    } else {
                        false
                    }
                };
                if should_submit {
                    return try_submit_elicitation(app);
                }
                return Vec::new();
            }
            match step {
                ElicitStep::Choice { field_idx: fidx, .. } => {
                    let is_multi = req_opt
                        .as_ref()
                        .and_then(|r| r.fields.get(fidx))
                        .is_some_and(|f| {
                            matches!(f.kind, ElicitFieldKind::Enum { multi: true, .. })
                        });
                    let cur_opt = match &app.modal {
                        AppModal::Elicitation { ui, .. } => ui.option_cursor,
                        _ => 0,
                    };
                    let on_other = req_opt
                        .as_ref()
                        .is_some_and(|r| is_other_option(r, step, cur_opt));
                    if on_other {
                        return select_elicitation_option(app, cur_opt, true);
                    }
                    if is_multi {
                        if steps.len() == 1 || opt_count == 0 {
                            return try_submit_elicitation(app);
                        }
                        if let AppModal::Elicitation {
                            field_idx,
                            values,
                            text_editor,
                            ui,
                            ..
                        } = &mut app.modal
                        {
                            switch_elicit_tab(
                                req_opt.as_ref(),
                                &steps,
                                ui.active_tab + 1,
                                field_idx,
                                values,
                                text_editor,
                                ui,
                            );
                        }
                        Vec::new()
                    } else if opt_count > 0 {
                        select_elicitation_option(app, cur_opt.min(opt_count - 1), true)
                    } else {
                        try_submit_elicitation(app)
                    }
                }
                ElicitStep::Boolean { .. } => {
                    let cur_opt = match &app.modal {
                        AppModal::Elicitation { ui, .. } => ui.option_cursor,
                        _ => 0,
                    };
                    select_elicitation_option(app, cur_opt.min(1), true)
                }
                ElicitStep::Text { .. } | ElicitStep::Number { .. } => {
                    if steps.len() == 1 {
                        return try_submit_elicitation(app);
                    }
                    if let AppModal::Elicitation {
                        field_idx,
                        values,
                        text_editor,
                        ui,
                        ..
                    } = &mut app.modal
                    {
                        switch_elicit_tab(
                            req_opt.as_ref(),
                            &steps,
                            ui.active_tab + 1,
                            field_idx,
                            values,
                            text_editor,
                            ui,
                        );
                    }
                    Vec::new()
                }
            }
        }
        _ => {
            if !is_typing {
                return Vec::new();
            }
            let AppModal::Elicitation {
                values,
                text_editor,
                ui,
                ..
            } = &mut app.modal
            else {
                return Vec::new();
            };
            let changed =
                crate::input::keymap::apply_readline_key(text_editor, key, app.view.kitty_enhanced)
                    || match key.code {
                        KeyCode::Char(ch) if !ctrl && !ch.is_control() => {
                            text_editor.insert_char(ch);
                            true
                        }
                        _ => false,
                    };
            if changed {
                ui.follow_focus = true;
                ui.validation_error = None;
                if let (Some(req), Some(step)) = (&req_opt, active_step) {
                    commit_elicit_editor_for_step(req, step, ui.custom_editing, values, text_editor);
                }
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
        KeyCode::Char('o') => {
            if let AppModal::Used {
                cursor_idx,
                item_cursor_idx,
            } = app.modal
            {
                let idx = item_cursor_idx.min(len.saturating_sub(1));
                if let Some((_, raw_path)) = items.get(idx).cloned() {
                    let cat = agy_protocol::session::CANONICAL_USED_CATEGORIES
                        .get(cursor_idx)
                        .copied()
                        .unwrap_or("files");
                    let is_http_url =
                        raw_path.starts_with("https://") || raw_path.starts_with("http://");
                    if matches!(cat, "shell" | "agents") && !is_http_url {
                        return Vec::new();
                    }
                    let target = if is_http_url {
                        let Some(t) = crate::markdown::parse_markdown_link_target(&raw_path) else {
                            return Vec::new();
                        };
                        t
                    } else {
                        crate::markdown::LinkTarget::File {
                            raw_path,
                            line_start: None,
                            line_end: None,
                        }
                    };
                    let raw_cwd = app
                        .active_summary()
                        .map(|s| s.cwd.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(app.view.default_cwd.as_str());
                    let cwd = raw_cwd.to_string();
                    app.modal = AppModal::None;
                    if app.view.is_remote && matches!(target, crate::markdown::LinkTarget::File { .. }) {
                        let copy_text = crate::terminal_io::format_link_copy_text(
                            &target,
                            &cwd,
                            app.view.home_dir.as_deref(),
                        );
                        app.view.status_banner_timer = None;
                        app.view.status_banner =
                            Some("Remote session — copied host path".to_string());
                        return vec![HubCommand::CopyOsc52(copy_text)];
                    }
                    return vec![HubCommand::OpenLink {
                        target,
                        cwd: (!cwd.is_empty()).then(|| std::path::PathBuf::from(cwd)),
                        is_remote: app.view.is_remote,
                    }];
                }
            }
            app.modal = AppModal::None;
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
    app.view.sync_attachments_from_composer();
    let len = app.view.queued_attachments.len();
    let cur_idx = match app.modal {
        AppModal::AttachmentPreview { idx } => idx,
        _ => return Vec::new(),
    };
    let no_mod = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Esc | KeyCode::Enter => {
            app.modal = AppModal::None;
        }
        KeyCode::Char('q') if no_mod => {
            app.modal = AppModal::None;
        }
        KeyCode::Backspace | KeyCode::Delete if no_mod => {
            remove_previewed_attachment(app, cur_idx, len);
        }
        KeyCode::Char('d' | 'x') if no_mod => {
            remove_previewed_attachment(app, cur_idx, len);
        }
        KeyCode::Down | KeyCode::Right => {
            if len > 0 {
                app.modal = AppModal::AttachmentPreview {
                    idx: (cur_idx + 1).min(len - 1),
                };
            }
        }
        KeyCode::Char('j') if no_mod => {
            if len > 0 {
                app.modal = AppModal::AttachmentPreview {
                    idx: (cur_idx + 1).min(len - 1),
                };
            }
        }
        KeyCode::Up | KeyCode::Left => {
            app.modal = AppModal::AttachmentPreview {
                idx: cur_idx.saturating_sub(1),
            };
        }
        KeyCode::Char('k') if no_mod => {
            app.modal = AppModal::AttachmentPreview {
                idx: cur_idx.saturating_sub(1),
            };
        }
        _ => {}
    }
    Vec::new()
}

fn remove_previewed_attachment(app: &mut App, cur_idx: usize, len: usize) {
    if len == 0 {
        app.modal = AppModal::None;
        return;
    }
    let target = cur_idx.min(len - 1);
    if let Some((_, removed)) = app.view.remove_active_attachment_at(target) {
        app.view.status_banner = Some(format!("Removed {}.", removed.filename));
    }
    let next_len = app.view.queued_attachments.len();
    app.modal = if next_len == 0 {
        AppModal::None
    } else {
        AppModal::AttachmentPreview {
            idx: target.min(next_len - 1),
        }
    };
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

pub(crate) fn handle_trash_sessions_key(app: &mut App, key: KeyEvent) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let AppModal::TrashSessions {
        entries,
        cursor_idx,
        confirm_empty,
    } = &mut app.modal
    else {
        return Vec::new();
    };
    if *confirm_empty {
        return match key.code {
            KeyCode::Char('y' | 'Y') if !ctrl && !alt => {
                app.modal = AppModal::None;
                vec![HubCommand::AgyCommand(AgyCommandRequest::EmptyTrash)]
            }
            KeyCode::Enter if !ctrl && !alt => {
                app.modal = AppModal::None;
                vec![HubCommand::AgyCommand(AgyCommandRequest::EmptyTrash)]
            }
            KeyCode::Esc => {
                *confirm_empty = false;
                Vec::new()
            }
            KeyCode::Char('n' | 'N' | 'q') if !ctrl && !alt => {
                *confirm_empty = false;
                Vec::new()
            }
            _ => Vec::new(),
        };
    }
    let len = entries.len();
    match key.code {
        KeyCode::Esc => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('q') if !ctrl && !alt => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('j') if !ctrl && !alt => {
            if len > 0 {
                *cursor_idx = (*cursor_idx + 1).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::Down => {
            if len > 0 {
                *cursor_idx = (*cursor_idx + 1).min(len - 1);
            }
            Vec::new()
        }
        KeyCode::Char('k') if !ctrl && !alt => {
            *cursor_idx = cursor_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Up => {
            *cursor_idx = cursor_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('g') if !ctrl && !alt => {
            *cursor_idx = 0;
            Vec::new()
        }
        KeyCode::Home => {
            *cursor_idx = 0;
            Vec::new()
        }
        KeyCode::Char('G') if !ctrl && !alt => {
            *cursor_idx = len.saturating_sub(1);
            Vec::new()
        }
        KeyCode::End => {
            *cursor_idx = len.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Enter if !ctrl && !alt => {
            if len == 0 {
                return Vec::new();
            }
            let idx = (*cursor_idx).min(len - 1);
            let session_id = entries[idx].session_id.0.clone();
            app.modal = AppModal::None;
            vec![HubCommand::AgyCommand(AgyCommandRequest::RestoreTrash {
                session_id,
            })]
        }
        KeyCode::Char('r') if !ctrl && !alt => {
            if len == 0 {
                return Vec::new();
            }
            let idx = (*cursor_idx).min(len - 1);
            let session_id = entries[idx].session_id.0.clone();
            app.modal = AppModal::None;
            vec![HubCommand::AgyCommand(AgyCommandRequest::RestoreTrash {
                session_id,
            })]
        }
        KeyCode::Char('d') if !ctrl && !alt => {
            if len == 0 {
                return Vec::new();
            }
            let idx = (*cursor_idx).min(len - 1);
            let session_id = entries[idx].session_id.0.clone();
            vec![HubCommand::AgyCommand(AgyCommandRequest::DeleteTrash {
                session_id,
            })]
        }
        KeyCode::Char('E') if !ctrl && !alt => {
            if len > 0 {
                *confirm_empty = true;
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

pub(crate) fn handle_new_chat_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let AppModal::NewChat { selected_idx } = &mut app.modal else {
        return Vec::new();
    };
    if alt && !ctrl && matches!(key.code, KeyCode::Char('o' | 'O')) {
        *selected_idx = 1;
        return confirm_new_chat_choice(app, 1, now_ms);
    }
    if alt {
        return Vec::new();
    }
    match key.code {
        KeyCode::Esc => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('q' | 'Q') if !ctrl => {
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
        KeyCode::Char('j') | KeyCode::Down if !ctrl => {
            *selected_idx = (*selected_idx + 1).min(2);
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up if !ctrl => {
            *selected_idx = selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Tab if !ctrl => {
            *selected_idx = (*selected_idx + 1) % 3;
            Vec::new()
        }
        KeyCode::BackTab if !ctrl => {
            *selected_idx = (*selected_idx + 2) % 3;
            Vec::new()
        }
        KeyCode::Char('1' | 'n' | 'N') if !ctrl => {
            *selected_idx = 0;
            confirm_new_chat_choice(app, 0, now_ms)
        }
        KeyCode::Char('2' | 'o' | 'O') if !ctrl => {
            *selected_idx = 1;
            confirm_new_chat_choice(app, 1, now_ms)
        }
        KeyCode::Char('3' | '~') if !ctrl => {
            *selected_idx = 2;
            confirm_new_chat_choice(app, 2, now_ms)
        }
        KeyCode::Enter if !ctrl => {
            let c = *selected_idx;
            confirm_new_chat_choice(app, c, now_ms)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn confirm_new_chat_choice(app: &mut App, choice: usize, now_ms: u64) -> Vec<HubCommand> {
    match choice {
        0 => {
            let cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
            crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
        }
        1 => crate::reduce::action::open_folder_picker_with_draft_mode(
            app, true, false, false, now_ms,
        ),
        _ => {
            let Some(home_cwd) = app
                .view
                .home_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .filter(|s| !s.is_empty())
            else {
                app.modal = AppModal::None;
                app.view.set_status_banner("Home directory unavailable.", now_ms);
                return Vec::new();
            };
            crate::reduce::action::open_draft_session_in_cwd_approved(
                app, home_cwd, None, false, true,
            )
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
        if crate::input::keymap::key_matches(&key, &km.keymap_help) {
            app.modal = AppModal::KeymapHelp;
            return Vec::new();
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
            KeyCode::Char('n') => crate::reduce::action::open_new_chat_modal(app),
            KeyCode::Enter
            | KeyCode::Char(' ')
            | KeyCode::Tab
            | KeyCode::Char(
                '/' | 'm' | 'z' | 'f' | '1' | 'a' | 'L' | 'D' | 'w' | 'W' | 'p' | 'P' | 'v' | 'x'
                | 'X' | 'u' | 'd' | 'h' | 'j' | 'k' | 'l' | '{' | '}' | 'g' | 'G' | '?',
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
    if crate::input::keymap::key_matches(&key, &km.toggle_session_board) {
        return crate::input::board::toggle_session_board(app, now_ms);
    }
    if crate::input::keymap::key_matches(&key, &km.keymap_help) {
        app.modal = AppModal::KeymapHelp;
        return Vec::new();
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
        KeyCode::Char('n') => crate::reduce::action::open_new_chat_modal(app),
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
        KeyCode::Char('e') if !is_gw => {
            crate::reduce::action::queue_action_active(app, QueueActionRequest::PopLast)
        }
        KeyCode::Char('E') if !is_gw => {
            crate::reduce::action::queue_action_active(app, QueueActionRequest::DropLast)
        }
        KeyCode::Char('w') => {
            if is_gw {
                crate::input::slash::dispatch_slash_command(app, SlashCommand::Gw(GwCmdAction::Chats), now_ms)
            } else {
                crate::reduce::action::open_switcher(app, "@", now_ms);
                crate::reduce::action::maybe_fetch_web_chats(app)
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
            app.modal = AppModal::ToastInbox {
                selected_idx: 0,
                action_idx: 0,
            };
            Vec::new()
        }
        KeyCode::Char('j') => crate::reduce::action::cycle_session(app, 1, now_ms),
        KeyCode::Char('k') => crate::reduce::action::cycle_session(app, -1, now_ms),
        KeyCode::Char('K') => {
            app.modal = AppModal::KeymapHelp;
            Vec::new()
        }
        KeyCode::Char(']') => crate::reduce::action::cycle_model(app, 1),
        KeyCode::Char('[') => crate::reduce::action::cycle_model(app, -1),
        KeyCode::Char('m') => crate::reduce::action::cycle_active_effort(app),
        KeyCode::Char(',') => {
            app.view.clear_drag_and_tooltip();
            app.view.show_left_sidebar = !app.view.show_left_sidebar;
            if !app.view.show_left_sidebar && app.view.focus == FocusPane::LeftSessions {
                app.set_focus(FocusPane::CenterComposer);
                app.view.visual_select.clear();
            }
            Vec::new()
        }
        KeyCode::Char('.') => {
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
            Vec::new()
        }
        KeyCode::Char('h') => {
            crate::reduce::action::move_focus_horizontal(app, -1, now_ms);
            Vec::new()
        }
        KeyCode::Char('l') => {
            app.view.clear_drag_and_tooltip();
            app.view.fullscreen_btw = false;
            app.view.show_right_dock = true;
            app.view.right_dock_mode = RightDockMode::Margin;
            if app.view.hit_map.frame_width == 0 || app.view.hit_map.frame_width >= 80 {
                app.set_focus(FocusPane::RightDock);
            } else {
                app.set_focus(FocusPane::CenterComposer);
            }
            Vec::new()
        }
        KeyCode::Char('b') => {
            crate::reduce::action::toggle_btw_dock(app);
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
            app.set_focus(FocusPane::CenterComposer);
            app.view.sync_attachments_from_composer();
            let active_tokens: Vec<String> = if app.view.attachment_pool.entries.is_empty() {
                Vec::new()
            } else {
                app.view
                    .active_token_attachments()
                    .into_iter()
                    .map(|(id, att)| {
                        crate::widgets::word_edit::format_attachment_token(&att.mime_type, id)
                    })
                    .collect()
            };
            let next = if active_tokens.is_empty() {
                "/attach ".to_string()
            } else {
                format!("{} /attach ", active_tokens.join(" "))
            };
            app.view.composer_editor.push_undo();
            app.view.composer_editor.set_text(next);
            app.view.composer_editor.cursor = app.view.composer_editor.text.len();
            app.view.composer_editor.enter_insert_mode();
            app.view.sync_attachments_from_composer();
            Vec::new()
        }
        KeyCode::Char('d') => {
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
    let (open, closed): (Vec<SessionSummaryLite>, Vec<SessionSummaryLite>) = targets
        .into_iter()
        .filter_map(|(sid, _, _)| app.replica.sessions.get(&sid).cloned())
        .partition(|s| s.lifecycle.is_active());
    if open.is_empty() && !closed.is_empty() {
        if let AppModal::SessionSwitcher { ref mut notice, .. } = app.modal {
            *notice = Some("Already closed — press d to move to trash.".to_string());
        }
        return Vec::new();
    }
    crate::reduce::action::explicit_close_targets(app, open)
}

fn is_path_like_folder_query(q: &str) -> bool {
    q == "~"
        || q.starts_with("~/")
        || q.starts_with('/')
        || q.starts_with("./")
        || q.starts_with("../")
        || q.contains('/')
}

pub(crate) fn visible_browse_entries(fp: &FolderPickerState) -> Vec<&BrowseDirEntryDto> {
    let parsed = parse_folder_input(&fp.query);
    let q = parsed.path_query.trim().to_ascii_lowercase();
    if q.is_empty() || is_path_like_folder_query(&q) {
        return fp.browse_entries.iter().collect();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    fp.browse_entries
        .iter()
        .filter(|e| {
            let hay = e.name.to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .collect()
}

pub(crate) fn close_folder_picker(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let return_to_web = matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.return_to_web_chat
    );
    if return_to_web {
        crate::reduce::action::open_switcher(app, "@", now_ms);
        crate::reduce::action::maybe_fetch_web_chats(app)
    } else {
        app.modal = AppModal::None;
        Vec::new()
    }
}

fn finalize_folder_picker_cwd(
    app: &mut App,
    resolved_cwd: String,
    worktree_slug: Option<String>,
    raw_display: &str,
    now_ms: u64,
) -> Vec<HubCommand> {
    let (return_to_web, preserve_draft) = match &app.modal {
        AppModal::FolderPicker(fp) => (fp.return_to_web_chat, fp.preserve_draft),
        _ => return Vec::new(),
    };
    if resolved_cwd.is_empty() || (!app.view.is_remote && !Path::new(&resolved_cwd).is_dir()) {
        let shown = if raw_display.is_empty() {
            resolved_cwd.as_str()
        } else {
            raw_display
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
        return crate::reduce::action::maybe_fetch_web_chats(app);
    }
    let approve_home_guard = crate::queries::sessions::is_home_dir_for_mode(
        Path::new(&resolved_cwd),
        app.view.home_dir.as_deref(),
        app.view.is_remote,
    );
    crate::reduce::action::open_draft_session_in_cwd_approved(
        app,
        resolved_cwd,
        worktree_slug,
        preserve_draft,
        approve_home_guard,
    )
}

pub(crate) fn confirm_browse_current_dir(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let (browse_dir, query) = match &app.modal {
        AppModal::FolderPicker(fp) => (fp.browse_dir.clone(), fp.query.clone()),
        _ => return Vec::new(),
    };
    let parsed = parse_folder_input(&query);
    finalize_folder_picker_cwd(app, browse_dir.clone(), parsed.worktree_slug, &browse_dir, now_ms)
}

pub(crate) fn confirm_selected_folder_picker(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let cur_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
    let (tab, query, browse_dir, browse_sel_path, proj_sel_cwd) = {
        let AppModal::FolderPicker(ref fp) = app.modal else {
            return Vec::new();
        };
        let visible = visible_browse_entries(fp);
        let browse_sel_path = visible.get(fp.browse_selected_idx).map(|e| e.path.clone());
        let proj_sel_cwd = fp.filtered.get(fp.selected_idx).map(|c| c.cwd.clone());
        (
            fp.tab,
            fp.query.clone(),
            fp.browse_dir.clone(),
            browse_sel_path,
            proj_sel_cwd,
        )
    };

    let parsed = parse_folder_input(&query);
    let raw_trimmed = parsed.path_query.trim();
    if tab == FolderPickerTab::Browse {
        let base_cwd = if browse_dir.is_empty() {
            cur_cwd.as_str()
        } else {
            browse_dir.as_str()
        };
        let resolved_cwd = if !raw_trimmed.is_empty() && is_path_like_folder_query(raw_trimmed) {
            expand_folder_query_path(raw_trimmed, base_cwd, app.view.home_dir.as_deref())
                .display()
                .to_string()
        } else if let Some(sel_path) = browse_sel_path {
            sel_path
        } else if !raw_trimmed.is_empty() {
            expand_folder_query_path(raw_trimmed, base_cwd, app.view.home_dir.as_deref())
                .display()
                .to_string()
        } else {
            browse_dir
        };
        return finalize_folder_picker_cwd(
            app,
            resolved_cwd,
            parsed.worktree_slug,
            raw_trimmed,
            now_ms,
        );
    }

    let exact_typed = if raw_trimmed.is_empty() {
        None
    } else {
        let exp = expand_folder_query_path(raw_trimmed, &cur_cwd, app.view.home_dir.as_deref());
        (app.view.is_remote || exp.is_dir()).then(|| exp.display().to_string())
    };
    let resolved_cwd = proj_sel_cwd.or(exact_typed).unwrap_or_else(|| {
        if raw_trimmed.is_empty() {
            String::new()
        } else {
            expand_folder_query_path(raw_trimmed, &cur_cwd, app.view.home_dir.as_deref())
                .display()
                .to_string()
        }
    });
    finalize_folder_picker_cwd(app, resolved_cwd, parsed.worktree_slug, raw_trimmed, now_ms)
}

pub(crate) fn navigate_browse_dir(
    app: &mut App,
    target_dir: String,
    pending_select_name: Option<String>,
    show_hidden_override: Option<bool>,
) -> Vec<HubCommand> {
    let seq = app.next_folder_browse_seq();
    let pseq = app.next_folder_browse_seq();
    let home = app.view.home_dir.clone();
    let AppModal::FolderPicker(ref mut fp) = app.modal else {
        return Vec::new();
    };
    if fp.query.is_empty() && !fp.browse_dir.is_empty() {
        let cur_name = visible_browse_entries(fp)
            .get(fp.browse_selected_idx)
            .map(|e| e.name.clone());
        if let Some(name) = cur_name {
            fp.cursor_memory.insert(fp.browse_dir.clone(), name);
        }
    }
    fp.tab = FolderPickerTab::Browse;
    fp.query.clear();
    if let Some(sh) = show_hidden_override {
        fp.show_hidden = sh;
    }
    let show_hidden = fp.show_hidden;
    fp.browse_dir = target_dir.clone();
    fp.browse_display_path = format_display_path(&target_dir, home.as_deref());
    fp.pending_select_name = pending_select_name.clone();
    fp.browse_seq = seq;
    fp.preview_seq = pseq;
    fp.browse_loading = true;
    fp.browse_error = None;
    fp.browse_readable = true;

    if let Some(cached) = fp.browse_cache.get(&(target_dir.clone(), show_hidden)).cloned() {
        fp.parent_dir = cached.parent_dir;
        fp.parent_entries = cached.parent_entries;
        fp.browse_entries = cached.entries;
        fp.browse_readable = cached.readable;
        fp.browse_error = cached.error;
        fp.browse_truncated = cached.truncated;
        let desired = pending_select_name.or_else(|| fp.cursor_memory.get(&target_dir).cloned());
        if fp.browse_entries.is_empty() {
            fp.browse_selected_idx = 0;
        } else if let Some(ref name) = desired
            && let Some(idx) = fp.browse_entries.iter().position(|e| e.name == *name)
        {
            fp.browse_selected_idx = idx;
        } else {
            fp.browse_selected_idx = fp.browse_selected_idx.min(fp.browse_entries.len() - 1);
        }
        let target_pv = fp
            .browse_entries
            .get(fp.browse_selected_idx)
            .map(|e| e.path.clone())
            .unwrap_or_else(|| fp.browse_dir.clone());
        fp.active_preview = cached
            .preview
            .filter(|pv| pv.path == target_pv)
            .or_else(|| fp.preview_cache.get(&(target_pv, show_hidden)).cloned());
    } else {
        fp.active_preview = None;
    }

    vec![HubCommand::BrowseFolders {
        seq,
        path: Some(target_dir),
        show_hidden,
        preview: None,
        preview_only: false,
    }]
}

pub(crate) fn sync_or_fetch_browse_preview(app: &mut App) -> Vec<HubCommand> {
    let pseq = app.next_folder_browse_seq();
    let (target_path, show_hidden, needs_fetch) = {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        let (hl_name, target_path) = {
            let visible = visible_browse_entries(fp);
            if let Some(entry) = visible.get(fp.browse_selected_idx) {
                (Some(entry.name.clone()), entry.path.clone())
            } else {
                (None, fp.browse_dir.clone())
            }
        };
        if fp.query.is_empty()
            && !fp.browse_dir.is_empty()
            && let Some(name) = hl_name
        {
            fp.cursor_memory.insert(fp.browse_dir.clone(), name);
        }
        fp.preview_seq = pseq;
        let show_hidden = fp.show_hidden;
        if target_path.is_empty() {
            fp.active_preview = None;
            return Vec::new();
        }
        if let Some(pv) = fp
            .preview_cache
            .get(&(target_path.clone(), show_hidden))
            .cloned()
        {
            fp.active_preview = Some(pv);
            (target_path, show_hidden, false)
        } else {
            fp.active_preview = None;
            (target_path, show_hidden, true)
        }
    };
    if needs_fetch {
        vec![HubCommand::BrowseFolders {
            seq: pseq,
            path: Some(target_path),
            show_hidden,
            preview: None,
            preview_only: true,
        }]
    } else {
        Vec::new()
    }
}

pub(crate) fn toggle_folder_picker_tab(app: &mut App, to_browse: Option<bool>) -> Vec<HubCommand> {
    let cur_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
    let (next_tab, need_projects_fetch, browse_target) = {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        let target_tab = match to_browse {
            Some(true) => FolderPickerTab::Browse,
            Some(false) => FolderPickerTab::Projects,
            None => match fp.tab {
                FolderPickerTab::Browse => FolderPickerTab::Projects,
                FolderPickerTab::Projects => FolderPickerTab::Browse,
            },
        };
        fp.tab = target_tab;
        fp.search_mode = false;
        let need_projects = target_tab == FolderPickerTab::Projects && fp.candidates.is_empty();
        let need_browse = target_tab == FolderPickerTab::Browse
            && fp.browse_entries.is_empty()
            && !fp.browse_loading
            && fp.browse_error.is_none()
            && !fp.browse_dir.is_empty();
        (
            target_tab,
            need_projects,
            need_browse.then(|| fp.browse_dir.clone()),
        )
    };
    match next_tab {
        FolderPickerTab::Projects if need_projects_fetch => vec![HubCommand::FetchFolders {
            query: None,
            cwd: Some(cur_cwd),
        }],
        FolderPickerTab::Browse => {
            if let Some(dir) = browse_target {
                navigate_browse_dir(app, dir, None, None)
            } else {
                Vec::new()
            }
        }
        FolderPickerTab::Projects => Vec::new(),
    }
}

fn move_folder_picker_cursor(app: &mut App, delta: isize) -> Vec<HubCommand> {
    let tab = {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        if fp.tab == FolderPickerTab::Browse {
            let len = visible_browse_entries(fp).len();
            if len > 0 {
                fp.browse_selected_idx = (fp.browse_selected_idx as isize + delta)
                    .clamp(0, (len - 1) as isize) as usize;
            }
        } else {
            let len = fp.filtered.len();
            if len > 0 {
                fp.selected_idx =
                    (fp.selected_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
        }
        fp.tab
    };
    if tab == FolderPickerTab::Browse {
        sync_or_fetch_browse_preview(app)
    } else {
        Vec::new()
    }
}

fn jump_folder_picker_cursor_edge(app: &mut App, to_end: bool) -> Vec<HubCommand> {
    let tab = {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        if fp.tab == FolderPickerTab::Browse {
            fp.browse_selected_idx = if to_end {
                visible_browse_entries(fp).len().saturating_sub(1)
            } else {
                0
            };
        } else {
            fp.selected_idx = if to_end {
                fp.filtered.len().saturating_sub(1)
            } else {
                0
            };
        }
        fp.tab
    };
    if tab == FolderPickerTab::Browse {
        sync_or_fetch_browse_preview(app)
    } else {
        Vec::new()
    }
}

pub(crate) fn handle_folder_picker_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let cur_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
    let (tab, search_mode) = match &app.modal {
        AppModal::FolderPicker(fp) => (fp.tab, fp.search_mode),
        _ => return Vec::new(),
    };

    if search_mode {
        match key.code {
            KeyCode::Esc => {
                if let AppModal::FolderPicker(ref mut fp) = app.modal {
                    fp.search_mode = false;
                    if !fp.query.is_empty() {
                        fp.query.clear();
                        fp.selected_idx = 0;
                        fp.filtered = fp.candidates.clone();
                        let desired = fp.cursor_memory.get(&fp.browse_dir).cloned();
                        let vlen = fp.browse_entries.len();
                        if vlen == 0 {
                            fp.browse_selected_idx = 0;
                        } else if let Some(ref name) = desired
                            && let Some(idx) = fp.browse_entries.iter().position(|e| e.name == *name)
                        {
                            fp.browse_selected_idx = idx;
                        } else {
                            fp.browse_selected_idx = 0;
                        }
                    }
                }
                if tab == FolderPickerTab::Browse {
                    return sync_or_fetch_browse_preview(app);
                }
                Vec::new()
            }
            KeyCode::Enter => confirm_selected_folder_picker(app, now_ms),
            KeyCode::Up => move_folder_picker_cursor(app, -1),
            KeyCode::Down => move_folder_picker_cursor(app, 1),
            KeyCode::Char('k' | 'K') if ctrl => move_folder_picker_cursor(app, -1),
            KeyCode::Char('j' | 'J') if ctrl => move_folder_picker_cursor(app, 1),
            KeyCode::PageUp => move_folder_picker_cursor(app, -6),
            KeyCode::PageDown => move_folder_picker_cursor(app, 6),
            KeyCode::Tab => {
                if tab == FolderPickerTab::Browse {
                    let target = {
                        let AppModal::FolderPicker(ref mut fp) = app.modal else {
                            return Vec::new();
                        };
                        fp.search_mode = false;
                        visible_browse_entries(fp)
                            .get(fp.browse_selected_idx)
                            .map(|e| e.path.clone())
                    };
                    if let Some(dir) = target {
                        return navigate_browse_dir(app, dir, None, None);
                    }
                    return Vec::new();
                }
                let AppModal::FolderPicker(ref mut fp) = app.modal else {
                    return Vec::new();
                };
                if let Some(c) = fp.filtered.get(fp.selected_idx) {
                    let q = format!("{}/", c.display_path.trim_end_matches('/'));
                    fp.query = q.clone();
                    fp.selected_idx = 0;
                    fp.filtered = crate::queries::sessions::filter_folder_candidates_local(
                        &fp.candidates,
                        &fp.query,
                    );
                    return vec![HubCommand::FetchFolders {
                        query: Some(q),
                        cwd: Some(cur_cwd),
                    }];
                }
                Vec::new()
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                if let AppModal::FolderPicker(ref mut fp) = app.modal {
                    fp.query.clear();
                    fp.selected_idx = 0;
                    fp.browse_selected_idx = 0;
                    fp.filtered = fp.candidates.clone();
                }
                if tab == FolderPickerTab::Browse {
                    sync_or_fetch_browse_preview(app)
                } else {
                    Vec::new()
                }
            }
            _ if crate::input::keymap::is_word_backspace_key(&key) => {
                let need_fetch = {
                    let AppModal::FolderPicker(ref mut fp) = app.modal else {
                        return Vec::new();
                    };
                    let mut ed = TextEditor::with_text(fp.query.clone());
                    ed.delete_word_back();
                    fp.query = ed.text;
                    fp.selected_idx = 0;
                    fp.browse_selected_idx = 0;
                    fp.filtered = crate::queries::sessions::filter_folder_candidates_local(
                        &fp.candidates,
                        &fp.query,
                    );
                    fp.tab == FolderPickerTab::Projects || is_path_like_folder_query(&fp.query)
                };
                if need_fetch {
                    let q = match &app.modal {
                        AppModal::FolderPicker(fp) if !fp.query.is_empty() => {
                            Some(fp.query.clone())
                        }
                        _ => None,
                    };
                    vec![HubCommand::FetchFolders {
                        query: q,
                        cwd: Some(cur_cwd),
                    }]
                } else {
                    sync_or_fetch_browse_preview(app)
                }
            }
            _ if crate::input::keymap::is_plain_backspace_key(&key) => {
                let need_fetch = {
                    let AppModal::FolderPicker(ref mut fp) = app.modal else {
                        return Vec::new();
                    };
                    fp.query.pop();
                    fp.selected_idx = 0;
                    fp.browse_selected_idx = 0;
                    fp.filtered = crate::queries::sessions::filter_folder_candidates_local(
                        &fp.candidates,
                        &fp.query,
                    );
                    fp.tab == FolderPickerTab::Projects || is_path_like_folder_query(&fp.query)
                };
                if need_fetch {
                    let q = match &app.modal {
                        AppModal::FolderPicker(fp) if !fp.query.is_empty() => {
                            Some(fp.query.clone())
                        }
                        _ => None,
                    };
                    vec![HubCommand::FetchFolders {
                        query: q,
                        cwd: Some(cur_cwd),
                    }]
                } else {
                    sync_or_fetch_browse_preview(app)
                }
            }
            KeyCode::Char(ch) if !ctrl && !alt && !ch.is_control() => {
                let need_fetch = {
                    let AppModal::FolderPicker(ref mut fp) = app.modal else {
                        return Vec::new();
                    };
                    fp.query.push(ch);
                    fp.selected_idx = 0;
                    fp.browse_selected_idx = 0;
                    fp.filtered = crate::queries::sessions::filter_folder_candidates_local(
                        &fp.candidates,
                        &fp.query,
                    );
                    fp.tab == FolderPickerTab::Projects || is_path_like_folder_query(&fp.query)
                };
                if need_fetch {
                    let q = match &app.modal {
                        AppModal::FolderPicker(fp) => Some(fp.query.clone()),
                        _ => None,
                    };
                    vec![HubCommand::FetchFolders {
                        query: q,
                        cwd: Some(cur_cwd),
                    }]
                } else {
                    sync_or_fetch_browse_preview(app)
                }
            }
            _ => Vec::new(),
        }
    } else {
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => toggle_folder_picker_tab(app, None),
            KeyCode::Char('/') if !ctrl && !alt => {
                if let AppModal::FolderPicker(ref mut fp) = app.modal {
                    fp.search_mode = true;
                }
                Vec::new()
            }
            KeyCode::Esc => {
                let had_query = matches!(&app.modal, AppModal::FolderPicker(fp) if !fp.query.is_empty());
                if had_query {
                    if let AppModal::FolderPicker(ref mut fp) = app.modal {
                        fp.query.clear();
                        fp.selected_idx = 0;
                        fp.filtered = fp.candidates.clone();
                        let desired = fp.cursor_memory.get(&fp.browse_dir).cloned();
                        if fp.browse_entries.is_empty() {
                            fp.browse_selected_idx = 0;
                        } else if let Some(ref name) = desired
                            && let Some(idx) = fp.browse_entries.iter().position(|e| e.name == *name)
                        {
                            fp.browse_selected_idx = idx;
                        } else {
                            fp.browse_selected_idx = 0;
                        }
                    }
                    if tab == FolderPickerTab::Browse {
                        return sync_or_fetch_browse_preview(app);
                    }
                    return Vec::new();
                }
                close_folder_picker(app, now_ms)
            }
            KeyCode::Char('q') if !ctrl && !alt => close_folder_picker(app, now_ms),
            KeyCode::Down | KeyCode::Char('j') if !alt => move_folder_picker_cursor(app, 1),
            KeyCode::Char('J') if ctrl && !alt => move_folder_picker_cursor(app, 1),
            KeyCode::Up | KeyCode::Char('k') if !alt => move_folder_picker_cursor(app, -1),
            KeyCode::Char('K') if ctrl && !alt => move_folder_picker_cursor(app, -1),
            KeyCode::PageDown => move_folder_picker_cursor(app, 6),
            KeyCode::PageUp => move_folder_picker_cursor(app, -6),
            KeyCode::Char('d' | 'D') if ctrl => move_folder_picker_cursor(app, 6),
            KeyCode::Char('u' | 'U') if ctrl => move_folder_picker_cursor(app, -6),
            KeyCode::Home | KeyCode::Char('g') if !ctrl && !alt => {
                jump_folder_picker_cursor_edge(app, false)
            }
            KeyCode::End | KeyCode::Char('G') if !ctrl && !alt => {
                jump_folder_picker_cursor_edge(app, true)
            }
            KeyCode::Right | KeyCode::Char('l') if !ctrl && !alt => {
                let target = match &app.modal {
                    AppModal::FolderPicker(fp) if fp.tab == FolderPickerTab::Browse => {
                        visible_browse_entries(fp)
                            .get(fp.browse_selected_idx)
                            .map(|e| e.path.clone())
                    }
                    AppModal::FolderPicker(fp) => {
                        fp.filtered.get(fp.selected_idx).map(|c| c.cwd.clone())
                    }
                    _ => None,
                };
                if let Some(dir) = target {
                    navigate_browse_dir(app, dir, None, None)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Left | KeyCode::Char('h') if !ctrl && !alt && tab == FolderPickerTab::Browse => {
                let step = match &app.modal {
                    AppModal::FolderPicker(fp) => fp.parent_dir.clone().map(|p| {
                        let sel_name = Path::new(&fp.browse_dir)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        (p, sel_name)
                    }),
                    _ => None,
                };
                if let Some((parent, sel_name)) = step {
                    navigate_browse_dir(app, parent, sel_name, None)
                } else {
                    Vec::new()
                }
            }
            _ if !ctrl
                && !alt
                && tab == FolderPickerTab::Browse
                && crate::input::keymap::is_plain_backspace_key(&key) =>
            {
                let step = match &app.modal {
                    AppModal::FolderPicker(fp) => fp.parent_dir.clone().map(|p| {
                        let sel_name = Path::new(&fp.browse_dir)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        (p, sel_name)
                    }),
                    _ => None,
                };
                if let Some((parent, sel_name)) = step {
                    navigate_browse_dir(app, parent, sel_name, None)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char('.') if !ctrl && !alt && tab == FolderPickerTab::Browse => {
                let info = match &app.modal {
                    AppModal::FolderPicker(fp) if !fp.browse_dir.is_empty() => {
                        let keep_name = visible_browse_entries(fp)
                            .get(fp.browse_selected_idx)
                            .map(|e| e.name.clone());
                        Some((fp.browse_dir.clone(), keep_name, !fp.show_hidden))
                    }
                    _ => None,
                };
                if let Some((dir, keep_name, next_hidden)) = info {
                    navigate_browse_dir(app, dir, keep_name, Some(next_hidden))
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char('~') if !ctrl && !alt => {
                let Some(home_cwd) = app
                    .view
                    .home_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .filter(|s| !s.is_empty())
                else {
                    app.view
                        .set_status_banner("Home directory unavailable.", now_ms);
                    return Vec::new();
                };
                navigate_browse_dir(app, home_cwd, None, None)
            }
            KeyCode::Char(' ') if !ctrl && !alt => {
                if tab == FolderPickerTab::Browse {
                    confirm_browse_current_dir(app, now_ms)
                } else {
                    confirm_selected_folder_picker(app, now_ms)
                }
            }
            KeyCode::Enter if !ctrl && !alt => confirm_selected_folder_picker(app, now_ms),
            _ => Vec::new(),
        }
    }
}

pub(crate) fn handle_switcher_key(app: &mut App, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
    app.view.frozen_slots.freeze(now_ms);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    if !matches!(key.code, KeyCode::Char('x' | 'X'))
        && let AppModal::SessionSwitcher { ref mut notice, .. } = app.modal
    {
        *notice = None;
    }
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
                if matches!(
                    parse_switcher_query(&app.view.switcher.query),
                    SwitcherMode::WebChats { .. }
                ) {
                    app.view
                        .switcher
                        .set_query("@".to_string(), &all_sessions, now_ms);
                } else if !app.view.switcher.query.is_empty() {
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
                let was_web = matches!(
                    parse_switcher_query(&app.view.switcher.query),
                    SwitcherMode::WebChats { .. }
                );
                let mut q = app.view.switcher.query.clone();
                q.push(ch);
                app.view.switcher.set_query(q, &all_sessions, now_ms);
                let is_web = matches!(
                    parse_switcher_query(&app.view.switcher.query),
                    SwitcherMode::WebChats { .. }
                );
                if !was_web && is_web {
                    crate::reduce::action::maybe_fetch_web_chats(app)
                } else {
                    Vec::new()
                }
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
                } else if let SwitcherMode::WebChats { query } =
                    parse_switcher_query(&app.view.switcher.query)
                {
                    if !query.is_empty() {
                        app.view
                            .switcher
                            .set_query("@".to_string(), &all_sessions, now_ms);
                    } else if entered_web {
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
                    } else {
                        app.modal = AppModal::None;
                    }
                } else if !app.view.switcher.query.is_empty() {
                    app.view
                        .switcher
                        .set_query(String::new(), &all_sessions, now_ms);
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
            KeyCode::Char('v') => {
                if let Some((sid, _, _)) = selected_switcher_session(app, &items) {
                    app.view.visual_select.toggle(sid.0);
                }
                Vec::new()
            }
            KeyCode::Char('u') => crate::reduce::action::trigger_newest_undo(app),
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
                crate::reduce::action::maybe_fetch_web_chats(app)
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
            app.view.pending_unarchive_id = is_archived.then(|| sid.clone());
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
                account: entry.account,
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
                    crate::reduce::action::toggle_btw_dock(app);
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
                    app.modal = AppModal::ToastInbox {
                        selected_idx: 0,
                        action_idx: 0,
                    };
                    Vec::new()
                }
                "keys" => {
                    app.modal = AppModal::KeymapHelp;
                    Vec::new()
                }
                "close" => {
                    if app.view.is_draft() {
                        crate::reduce::action::close_active_draft(app, now_ms)
                    } else if let Some(active) =
                        crate::queries::sessions::active_summary(&app.replica, &app.view).cloned()
                    {
                        crate::reduce::action::explicit_close_targets(app, vec![active])
                    } else {
                        Vec::new()
                    }
                }
                "trash" => vec![HubCommand::AgyCommand(AgyCommandRequest::ListTrash)],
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
                        poteto_mode: None,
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
        } else if (!alt && !ctrl && key.code == KeyCode::Char('K'))
            || ((shift || alt) && key.code == KeyCode::Up)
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
            KeyCode::Char('H') if !alt && !ctrl => {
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
                                poteto_mode: None,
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
    let inbox = &app.replica.toast_inbox;
    let len = inbox.len();
    let AppModal::ToastInbox {
        selected_idx,
        action_idx,
    } = &mut app.modal
    else {
        return Vec::new();
    };
    let action_count = |rec: &agy_protocol::session::ToastRecord| -> usize {
        if !rec.resolved && !rec.actions.is_empty() {
            rec.actions.len()
        } else {
            1
        }
    };
    if len > 0 {
        *selected_idx = (*selected_idx).min(len - 1);
        let cur_n = action_count(&inbox[*selected_idx]);
        *action_idx = (*action_idx).min(cur_n - 1);
    } else {
        *selected_idx = 0;
        *action_idx = 0;
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.modal = AppModal::None;
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if len > 0 {
                if *action_idx > 0 {
                    *action_idx -= 1;
                } else if *selected_idx > 0 {
                    *selected_idx -= 1;
                    *action_idx = action_count(&inbox[*selected_idx]).saturating_sub(1);
                }
            }
            Vec::new()
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if len > 0 {
                let cur_n = action_count(&inbox[*selected_idx]);
                if *action_idx + 1 < cur_n {
                    *action_idx += 1;
                } else if *selected_idx + 1 < len {
                    *selected_idx += 1;
                    *action_idx = 0;
                }
            }
            Vec::new()
        }
        KeyCode::Char('l') | KeyCode::Right => {
            if len > 0 {
                let n = action_count(&inbox[*selected_idx]);
                if n >= 2 {
                    *action_idx = (*action_idx + 1).min(n - 1);
                }
            }
            Vec::new()
        }
        KeyCode::Tab => {
            if len > 0 {
                let n = action_count(&inbox[*selected_idx]);
                if n >= 2 {
                    *action_idx = (*action_idx + 1) % n;
                }
            }
            Vec::new()
        }
        KeyCode::Char('h') | KeyCode::Left => {
            if len > 0 && action_count(&inbox[*selected_idx]) >= 2 {
                *action_idx = action_idx.saturating_sub(1);
            }
            Vec::new()
        }
        KeyCode::BackTab => {
            if len > 0 {
                let n = action_count(&inbox[*selected_idx]);
                if n >= 2 {
                    *action_idx = (*action_idx + n - 1) % n;
                }
            }
            Vec::new()
        }
        KeyCode::Char('g') => {
            *selected_idx = 0;
            *action_idx = 0;
            Vec::new()
        }
        KeyCode::Char('G') => {
            *selected_idx = len.saturating_sub(1);
            *action_idx = 0;
            Vec::new()
        }
        KeyCode::Enter => {
            let reply = inbox
                .get(*selected_idx)
                .filter(|rec| !rec.resolved)
                .and_then(|rec| {
                    rec.actions.get(*action_idx).map(|act| {
                        HubCommand::ReplyToastAction {
                            toast_id: rec.id.clone(),
                            req: ActionReplyRequest {
                                action_id: act.id.clone(),
                                undo_token: act.undo_token.clone(),
                            },
                        }
                    })
                });
            if let Some(cmd) = reply {
                app.modal = AppModal::None;
                return vec![cmd];
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}
