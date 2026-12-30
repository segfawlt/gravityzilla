use std::collections::{BTreeMap, BTreeSet};

use agy_protocol::session::{
    ElicitField, ElicitFieldKind, ElicitationRequest, matches_simple_pattern,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::markdown::wrap_words_by_width;
use crate::state::modal::{AppModal, ElicitationUiState};
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, ElicitationHit, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{trunc_to_width, truncate_chars};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::word_edit::{TextEditor, clamp_char_boundary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElicitStep {
    Choice {
        field_idx: usize,
        other_field_idx: Option<usize>,
        other_inline_option_idx: Option<usize>,
    },
    Boolean {
        field_idx: usize,
    },
    Text {
        field_idx: usize,
    },
    Number {
        field_idx: usize,
    },
}

impl ElicitStep {
    pub(crate) fn field_idx(self) -> usize {
        match self {
            Self::Choice { field_idx, .. }
            | Self::Boolean { field_idx }
            | Self::Text { field_idx }
            | Self::Number { field_idx } => field_idx,
        }
    }

    pub(crate) fn other_field_idx(self) -> Option<usize> {
        match self {
            Self::Choice {
                other_field_idx, ..
            } => other_field_idx,
            _ => None,
        }
    }
}

pub(crate) fn is_other_option_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    lower == "other"
        || lower.starts_with("other ")
        || lower.starts_with("other:")
        || lower.starts_with("other(")
}

fn sanitize_single_line(s: &str) -> String {
    strip_ansi_and_controls(s)
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn is_other_companion(enum_name: &str, candidate: &ElicitField) -> bool {
    if candidate.required || !matches!(candidate.kind, ElicitFieldKind::Text { .. }) {
        return false;
    }
    let snake = format!("{enum_name}_other");
    let camel = format!("{enum_name}Other");
    let label_lower = candidate.label.trim().to_ascii_lowercase();
    candidate.name.eq_ignore_ascii_case("other")
        || candidate.name == snake
        || candidate.name == camel
        || label_lower == "other"
        || label_lower == "other:"
}

pub(crate) fn build_elicit_steps(fields: &[ElicitField]) -> Vec<ElicitStep> {
    let mut steps = Vec::new();
    let mut i = 0;
    while i < fields.len() {
        let field = &fields[i];
        match &field.kind {
            ElicitFieldKind::Enum { options, .. } => {
                let mut other_field_idx = None;
                let mut other_inline_option_idx = None;
                if !options.is_empty()
                    && let Some(next) = fields.get(i + 1)
                    && is_other_companion(&field.name, next)
                {
                    let inline_idx = options.iter().position(|o| is_other_option_label(o));
                    if inline_idx.is_some() {
                        other_field_idx = Some(i + 1);
                        other_inline_option_idx = inline_idx;
                    } else if !field.required {
                        other_field_idx = Some(i + 1);
                        other_inline_option_idx = None;
                    }
                }
                steps.push(ElicitStep::Choice {
                    field_idx: i,
                    other_field_idx,
                    other_inline_option_idx,
                });
                i += if other_field_idx.is_some() { 2 } else { 1 };
            }
            ElicitFieldKind::Boolean => {
                steps.push(ElicitStep::Boolean { field_idx: i });
                i += 1;
            }
            ElicitFieldKind::Number => {
                steps.push(ElicitStep::Number { field_idx: i });
                i += 1;
            }
            ElicitFieldKind::Text { .. } => {
                steps.push(ElicitStep::Text { field_idx: i });
                i += 1;
            }
        }
    }
    steps
}

pub(crate) fn show_tabs(steps: &[ElicitStep]) -> bool {
    steps.len() > 1
}

pub(crate) fn total_tabs(steps: &[ElicitStep]) -> usize {
    if show_tabs(steps) {
        steps.len() + 1
    } else {
        1
    }
}

pub(crate) fn is_confirm_tab(steps: &[ElicitStep], active_tab: usize) -> bool {
    show_tabs(steps) && active_tab >= steps.len()
}

pub(crate) fn has_virtual_other(step: ElicitStep) -> bool {
    matches!(
        step,
        ElicitStep::Choice {
            other_field_idx: Some(_),
            other_inline_option_idx: None,
            ..
        }
    )
}

pub(crate) fn step_option_count(req: &ElicitationRequest, step: ElicitStep) -> usize {
    match step {
        ElicitStep::Boolean { .. } => 2,
        ElicitStep::Choice { field_idx, .. } => match req.fields.get(field_idx).map(|f| &f.kind) {
            Some(ElicitFieldKind::Enum { options, .. }) => {
                options.len() + usize::from(has_virtual_other(step))
            }
            _ => 0,
        },
        ElicitStep::Text { .. } | ElicitStep::Number { .. } => 0,
    }
}

pub(crate) fn is_other_option(
    req: &ElicitationRequest,
    step: ElicitStep,
    opt_idx: usize,
) -> bool {
    match step {
        ElicitStep::Choice {
            field_idx,
            other_field_idx: Some(_),
            other_inline_option_idx,
        } => {
            if let Some(inline_idx) = other_inline_option_idx {
                opt_idx == inline_idx
            } else {
                match req.fields.get(field_idx).map(|f| &f.kind) {
                    Some(ElicitFieldKind::Enum { options, .. }) => opt_idx == options.len(),
                    _ => false,
                }
            }
        }
        _ => false,
    }
}

pub(crate) fn other_text_value<'a>(
    req: &ElicitationRequest,
    step: ElicitStep,
    values: &'a BTreeMap<String, Value>,
) -> &'a str {
    step.other_field_idx()
        .and_then(|oi| req.fields.get(oi))
        .and_then(|f| values.get(&f.name))
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub(crate) fn step_is_answered(
    req: &ElicitationRequest,
    step: ElicitStep,
    values: &BTreeMap<String, Value>,
) -> bool {
    let Some(field) = req.fields.get(step.field_idx()) else {
        return false;
    };
    match step {
        ElicitStep::Choice { .. } => {
            let has_choice = match values.get(&field.name) {
                Some(Value::String(s)) => !s.is_empty(),
                Some(Value::Array(arr)) => !arr.is_empty(),
                _ => false,
            };
            let has_other = !other_text_value(req, step, values).trim().is_empty();
            has_choice || has_other
        }
        ElicitStep::Boolean { .. } => matches!(values.get(&field.name), Some(Value::Bool(_))),
        ElicitStep::Text { .. } => matches!(values.get(&field.name), Some(Value::String(s)) if !s.trim().is_empty()),
        ElicitStep::Number { .. } => match values.get(&field.name) {
            Some(Value::Number(_)) => true,
            Some(Value::String(s)) => !s.trim().is_empty(),
            _ => false,
        },
    }
}

pub(crate) fn format_step_answer(
    req: &ElicitationRequest,
    step: ElicitStep,
    values: &BTreeMap<String, Value>,
) -> Option<String> {
    let field = req.fields.get(step.field_idx())?;
    match step {
        ElicitStep::Choice {
            other_inline_option_idx,
            ..
        } => {
            let other_clean = sanitize_single_line(other_text_value(req, step, values).trim());
            let mut parts: Vec<String> = Vec::new();
            match &field.kind {
                ElicitFieldKind::Enum { options, multi } => {
                    let inline_label = other_inline_option_idx
                        .and_then(|idx| options.get(idx))
                        .map(String::as_str);
                    if *multi {
                        if let Some(arr) = values.get(&field.name).and_then(Value::as_array) {
                            for v in arr {
                                if let Some(s) = v.as_str() {
                                    if inline_label == Some(s) && !other_clean.is_empty() {
                                        continue;
                                    }
                                    parts.push(sanitize_single_line(s));
                                }
                            }
                        }
                    } else if let Some(s) = values.get(&field.name).and_then(Value::as_str)
                        && !s.is_empty()
                        && !(inline_label == Some(s) && !other_clean.is_empty())
                    {
                        parts.push(sanitize_single_line(s));
                    }
                }
                _ => return None,
            }
            if !other_clean.is_empty() {
                parts.push(other_clean);
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(", "))
            }
        }
        ElicitStep::Boolean { .. } => values
            .get(&field.name)
            .and_then(Value::as_bool)
            .map(|b| if b { "Yes".to_string() } else { "No".to_string() }),
        ElicitStep::Text { .. } => values
            .get(&field.name)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(sanitize_single_line),
        ElicitStep::Number { .. } => match values.get(&field.name) {
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(Value::String(s)) if !s.trim().is_empty() => Some(sanitize_single_line(s)),
            _ => None,
        },
    }
}

pub(crate) fn validate_elicitation_values(
    req: &ElicitationRequest,
    values: &BTreeMap<String, Value>,
) -> Result<(), (usize, String)> {
    let steps = build_elicit_steps(&req.fields);
    for (step_idx, step) in steps.iter().copied().enumerate() {
        let Some(field) = req.fields.get(step.field_idx()) else {
            continue;
        };
        let label = sanitize_single_line(&field.label);
        let val = values.get(&field.name);
        match &field.kind {
            ElicitFieldKind::Text { max_len, pattern } => {
                let s = match val {
                    Some(Value::String(s)) => s.as_str(),
                    None | Some(Value::Null) => "",
                    Some(_) => {
                        return Err((step_idx, format!("'{label}' must be text")));
                    }
                };
                if s.is_empty() {
                    if field.required {
                        return Err((step_idx, format!("'{label}' is required")));
                    }
                } else {
                    if let Some(m) = max_len
                        && s.chars().count() > *m
                    {
                        return Err((step_idx, format!("'{label}' exceeds {m} characters")));
                    }
                    if let Some(pat) = pattern
                        && !pat.is_empty()
                        && !matches_simple_pattern(s, pat)
                    {
                        return Err((step_idx, format!("'{label}' does not match '{pat}'")));
                    }
                }
            }
            ElicitFieldKind::Number => match val {
                None | Some(Value::Null) => {
                    if field.required {
                        return Err((step_idx, format!("'{label}' is required")));
                    }
                }
                Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => {}
                _ => {
                    return Err((step_idx, format!("Enter a valid number for '{label}'")));
                }
            },
            ElicitFieldKind::Boolean => match val {
                None | Some(Value::Null) => {
                    if field.required {
                        return Err((step_idx, format!("Choose Yes or No for '{label}'")));
                    }
                }
                Some(Value::Bool(_)) => {}
                _ => {
                    return Err((step_idx, format!("'{label}' must be Yes or No")));
                }
            },
            ElicitFieldKind::Enum { options, multi } => {
                if *multi {
                    match val {
                        None | Some(Value::Null) => {
                            if field.required {
                                return Err((
                                    step_idx,
                                    format!("Select at least one option for '{label}'"),
                                ));
                            }
                        }
                        Some(Value::Array(arr)) => {
                            if field.required && arr.is_empty() {
                                return Err((
                                    step_idx,
                                    format!("Select at least one option for '{label}'"),
                                ));
                            }
                            for el in arr {
                                let Some(ch) = el.as_str() else {
                                    return Err((
                                        step_idx,
                                        format!("Invalid option for '{label}'"),
                                    ));
                                };
                                if !options.iter().any(|o| o == ch) {
                                    return Err((
                                        step_idx,
                                        format!("Invalid option for '{label}'"),
                                    ));
                                }
                            }
                        }
                        _ => {
                            return Err((step_idx, format!("Invalid selection for '{label}'")));
                        }
                    }
                } else {
                    match val {
                        None | Some(Value::Null) => {
                            if field.required {
                                return Err((
                                    step_idx,
                                    format!("Select an option for '{label}'"),
                                ));
                            }
                        }
                        Some(Value::String(ch)) if ch.is_empty() => {
                            if field.required {
                                return Err((
                                    step_idx,
                                    format!("Select an option for '{label}'"),
                                ));
                            }
                        }
                        Some(Value::String(ch)) => {
                            if !options.iter().any(|o| o == ch) {
                                return Err((step_idx, format!("Invalid option for '{label}'")));
                            }
                        }
                        _ => {
                            return Err((step_idx, format!("Select an option for '{label}'")));
                        }
                    }
                }
            }
        }
        if let Some(other_idx) = step.other_field_idx()
            && let Some(other_field) = req.fields.get(other_idx)
            && let ElicitFieldKind::Text { max_len, pattern } = &other_field.kind
            && let Some(Value::String(s)) = values.get(&other_field.name)
            && !s.is_empty()
        {
            let other_label = sanitize_single_line(&other_field.label);
            if let Some(m) = max_len
                && s.chars().count() > *m
            {
                return Err((step_idx, format!("'{other_label}' exceeds {m} characters")));
            }
            if let Some(pat) = pattern
                && !pat.is_empty()
                && !matches_simple_pattern(s, pat)
            {
                return Err((step_idx, format!("'{other_label}' does not match '{pat}'")));
            }
        }
    }
    Ok(())
}

pub(crate) fn active_collapsed_elicitation<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> Option<&'a ElicitationRequest> {
    if let Some(viewed) = view.viewed_session_id()
        && let Some(req) = replica
            .pending_elicitations
            .iter()
            .find(|r| r.session_id == viewed.as_str())
    {
        return Some(req);
    }
    replica.pending_elicitations.first()
}

fn find_request<'a>(replica: &'a ReplicaStore, request_id: &str) -> Option<&'a ElicitationRequest> {
    replica
        .pending_elicitations
        .iter()
        .find(|r| r.request_id == request_id)
}

fn accent_pill_style(th: &ThemeStyles) -> Style {
    let p = &th.palette;
    if p.no_bg {
        Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        let fg = if p.accent_primary.luminance() > 140.0 {
            Color::Rgb(15, 17, 23)
        } else {
            Color::Rgb(245, 247, 250)
        };
        Style::default()
            .bg(to_ratatui_color(p.accent_primary))
            .fg(fg)
            .add_modifier(Modifier::BOLD)
    }
}

fn subtle_pill_style(th: &ThemeStyles) -> Style {
    let p = &th.palette;
    if p.no_bg {
        Style::default()
            .fg(to_ratatui_color(p.text_primary))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .bg(to_ratatui_color(p.selected_bg))
            .fg(to_ratatui_color(p.text_primary))
            .add_modifier(Modifier::BOLD)
    }
}

fn selected_row_style(th: &ThemeStyles) -> Style {
    if th.palette.no_bg {
        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default()
            .bg(to_ratatui_color(th.palette.selected_bg))
            .fg(to_ratatui_color(th.palette.text_primary))
    }
}

fn accent_bar_style(th: &ThemeStyles) -> Style {
    let s = Style::default()
        .fg(to_ratatui_color(th.palette.accent_primary))
        .add_modifier(Modifier::BOLD);
    if th.palette.no_bg {
        s
    } else {
        s.bg(to_ratatui_color(th.palette.modal_bg))
    }
}

fn pad_dock_line(line: Line<'static>, width: usize, row_style: Style, no_bg: bool) -> Line<'static> {
    let mut used_w = 0usize;
    let mut spans = Vec::with_capacity(line.spans.len() + 1);
    for mut span in line.spans {
        if !no_bg
            && span.style.bg.is_none()
            && let Some(bg) = row_style.bg
        {
            span.style = span.style.bg(bg);
        }
        if no_bg && row_style.add_modifier.contains(Modifier::REVERSED) {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
        used_w += span.content.width();
        spans.push(span);
    }
    if used_w < width {
        spans.push(Span::styled(" ".repeat(width - used_w), row_style));
    }
    Line::from(spans)
}

fn window_input_for_cursor(
    text_editor: &TextEditor,
    avail_w: usize,
    start_x: u16,
    row_y: u16,
) -> (String, (u16, u16)) {
    let raw_text = text_editor.text();
    let cur_byte = clamp_char_boundary(raw_text, text_editor.cursor);
    let clean_before = sanitize_single_line(&raw_text[..cur_byte]);
    let clean_after = sanitize_single_line(&raw_text[cur_byte..]);
    let shown = format!("{clean_before}{clean_after}");
    let cur_clean_byte = clean_before.len();
    let mut cur_col = shown[..cur_clean_byte].width();
    if avail_w == 0 {
        return (trunc_to_width(&shown, 0), (start_x, row_y));
    }
    let max_cx = start_x.saturating_add(avail_w.saturating_sub(1) as u16);
    if cur_col >= avail_w {
        let target_w = avail_w.saturating_sub(1);
        let mut start_byte = 0;
        while start_byte < cur_clean_byte && cur_col > target_w {
            let Some(ch) = shown[start_byte..].chars().next() else {
                break;
            };
            cur_col = cur_col.saturating_sub(UnicodeWidthChar::width(ch).unwrap_or(0));
            start_byte += ch.len_utf8();
        }
        let sliced = trunc_to_width(&shown[start_byte..], avail_w);
        let cx = start_x.saturating_add(cur_col as u16).min(max_cx);
        (sliced, (cx, row_y))
    } else {
        let sliced = trunc_to_width(&shown, avail_w);
        let cx = start_x.saturating_add(cur_col as u16).min(max_cx);
        (sliced, (cx, row_y))
    }
}

fn should_show_message(req: &ElicitationRequest, steps: &[ElicitStep], active_tab: usize) -> bool {
    let msg = strip_ansi_and_controls(req.message.trim());
    if msg.is_empty() {
        return false;
    }
    if steps.len() == 1
        && !is_confirm_tab(steps, active_tab)
        && let Some(field) = req.fields.get(steps[0].field_idx())
        && strip_ansi_and_controls(field.label.trim()) == msg
    {
        return false;
    }
    true
}

fn pill_label(label: &str, no_bg: bool) -> String {
    if no_bg {
        format!("[{label}]")
    } else {
        format!(" {label} ")
    }
}

struct BodyRow {
    spans: Vec<Span<'static>>,
    row_style: Style,
    hit: Option<ElicitationHit>,
    is_custom_input: bool,
}

fn build_body_rows(
    req: &ElicitationRequest,
    steps: &[ElicitStep],
    values: &BTreeMap<String, Value>,
    ui: &ElicitationUiState,
    inner_w: usize,
    th: &ThemeStyles,
) -> (Vec<BodyRow>, Option<(usize, usize)>, Option<usize>) {
    let p = &th.palette;
    let base_st = th.modal_style();
    let muted_st = th.modal_muted_style();
    let sel_st = selected_row_style(th);
    let accent_st = Style::default()
        .fg(to_ratatui_color(p.accent_primary))
        .add_modifier(Modifier::BOLD);
    let green_st = Style::default()
        .fg(to_ratatui_color(p.alert_green))
        .add_modifier(Modifier::BOLD);
    let red_st = Style::default()
        .fg(to_ratatui_color(p.alert_red))
        .add_modifier(Modifier::BOLD);

    let mut rows: Vec<BodyRow> = Vec::new();
    let mut focus_range: Option<(usize, usize)> = None;
    let mut input_row_idx: Option<usize> = None;

    if should_show_message(req, steps, ui.active_tab) {
        let msg = sanitize_single_line(req.message.trim());
        for wl in wrap_words_by_width(&msg, inner_w.max(8)) {
            rows.push(BodyRow {
                spans: vec![Span::styled(wl, muted_st)],
                row_style: base_st,
                hit: None,
                is_custom_input: false,
            });
        }
    }
    if let Some(ref url) = req.url {
        let url_txt = format!("URL: {}", sanitize_single_line(url));
        for wl in wrap_words_by_width(&url_txt, inner_w.max(8)) {
            rows.push(BodyRow {
                spans: vec![Span::styled(
                    wl,
                    Style::default().fg(to_ratatui_color(p.accent_primary)),
                )],
                row_style: base_st,
                hit: None,
                is_custom_input: false,
            });
        }
    }

    if steps.is_empty() {
        rows.push(BodyRow {
            spans: vec![Span::styled(
                "Confirm to continue or dismiss to cancel.",
                muted_st,
            )],
            row_style: base_st,
            hit: None,
            is_custom_input: false,
        });
        return (rows, None, None);
    }

    if is_confirm_tab(steps, ui.active_tab) {
        rows.push(BodyRow {
            spans: vec![Span::styled("Review", th.modal_heading_style())],
            row_style: base_st,
            hit: None,
            is_custom_input: false,
        });
        for (si, step) in steps.iter().copied().enumerate() {
            let Some(field) = req.fields.get(step.field_idx()) else {
                continue;
            };
            let label = sanitize_single_line(&field.label);
            let label_disp = format!("{}: ", truncate_chars(&label, 28));
            let (val_disp, val_st) = match format_step_answer(req, step, values) {
                Some(ans) => (ans, th.modal_style()),
                None if field.required => ("(required)".to_string(), red_st),
                None => ("(not answered)".to_string(), muted_st),
            };
            let avail_val = inner_w.saturating_sub(label_disp.width()).max(4);
            let val_fit = truncate_chars(&val_disp, avail_val);
            rows.push(BodyRow {
                spans: vec![
                    Span::styled(label_disp, muted_st),
                    Span::styled(val_fit, val_st),
                ],
                row_style: base_st,
                hit: Some(ElicitationHit::Tab(si)),
                is_custom_input: false,
            });
        }
        return (rows, None, None);
    }

    let step_idx = ui.active_tab.min(steps.len() - 1);
    let step = steps[step_idx];
    let Some(field) = req.fields.get(step.field_idx()) else {
        return (rows, None, None);
    };
    let field_label = sanitize_single_line(&field.label);

    match step {
        ElicitStep::Choice {
            other_field_idx,
            other_inline_option_idx,
            ..
        } => {
            let ElicitFieldKind::Enum { options, multi } = &field.kind else {
                return (rows, None, None);
            };
            let mut prompt_txt = field_label.clone();
            if field.required {
                prompt_txt.push('*');
            }
            let multi_hint = if *multi
                && !field_label
                    .to_ascii_lowercase()
                    .contains("select all that apply")
            {
                " (select all that apply)"
            } else {
                ""
            };
            let wrapped_prompt = wrap_words_by_width(&prompt_txt, inner_w.max(8));
            for (wi, wl) in wrapped_prompt.iter().enumerate() {
                let mut sp = vec![Span::styled(wl.clone(), th.modal_heading_style())];
                if wi + 1 == wrapped_prompt.len() && !multi_hint.is_empty() {
                    sp.push(Span::styled(multi_hint, muted_st));
                }
                rows.push(BodyRow {
                    spans: sp,
                    row_style: base_st,
                    hit: None,
                    is_custom_input: false,
                });
            }

            let selected_multi: BTreeSet<&str> = if *multi {
                values
                    .get(&field.name)
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default()
            } else {
                BTreeSet::new()
            };
            let selected_single = if *multi {
                None
            } else {
                values
                    .get(&field.name)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            };
            let other_val = other_text_value(req, step, values);
            let other_clean = sanitize_single_line(other_val.trim());
            let opt_count = step_option_count(req, step);
            let opt_cursor = ui.option_cursor.min(opt_count.saturating_sub(1));

            for oi in 0..opt_count {
                let is_virtual_other = has_virtual_other(step) && oi == options.len();
                let is_other = other_field_idx.is_some()
                    && (is_virtual_other || other_inline_option_idx == Some(oi));
                let focused = !ui.custom_editing && oi == opt_cursor;
                let picked = if is_virtual_other {
                    !other_clean.is_empty()
                } else if let Some(opt) = options.get(oi) {
                    if *multi {
                        selected_multi.contains(opt.as_str())
                            || (is_other && !other_clean.is_empty())
                    } else {
                        selected_single == Some(opt.as_str())
                            || (is_other && !other_clean.is_empty() && selected_single.is_none())
                    }
                } else {
                    false
                };
                let row_st = if focused { sel_st } else { base_st };
                let num_prefix = format!("{}. ", oi + 1);
                let check_prefix = if *multi {
                    if picked { "[✓] " } else { "[ ] " }
                } else {
                    ""
                };
                let label_text = if is_virtual_other {
                    "Type your own answer".to_string()
                } else {
                    sanitize_single_line(options.get(oi).map(String::as_str).unwrap_or(""))
                };
                let check_suffix = if !*multi && picked { " ✓" } else { "" };
                let lead_w = num_prefix.width() + check_prefix.width();
                let cont_indent = " ".repeat(lead_w);
                let wrap_w = inner_w
                    .saturating_sub(lead_w + check_suffix.width())
                    .max(6);
                let wrapped = wrap_words_by_width(&label_text, wrap_w);
                let start_idx = rows.len();
                for (wi, wl) in wrapped.into_iter().enumerate() {
                    let mut sp = Vec::new();
                    if wi == 0 {
                        let num_st = if focused { accent_st } else { muted_st };
                        sp.push(Span::styled(num_prefix.clone(), num_st));
                        if *multi {
                            let chk_st = if focused {
                                accent_st
                            } else if picked {
                                green_st
                            } else {
                                muted_st
                            };
                            sp.push(Span::styled(check_prefix, chk_st));
                        }
                    } else {
                        sp.push(Span::raw(cont_indent.clone()));
                    }
                    let txt_st = if focused {
                        if p.no_bg {
                            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                        } else {
                            Style::default()
                                .fg(to_ratatui_color(p.text_primary))
                                .add_modifier(Modifier::BOLD)
                        }
                    } else if picked {
                        Style::default().fg(to_ratatui_color(p.text_primary))
                    } else {
                        th.modal_style()
                    };
                    sp.push(Span::styled(wl, txt_st));
                    if wi == 0 && !check_suffix.is_empty() {
                        sp.push(Span::styled(check_suffix, green_st));
                    }
                    rows.push(BodyRow {
                        spans: sp,
                        row_style: row_st,
                        hit: Some(ElicitationHit::Option(oi)),
                        is_custom_input: false,
                    });
                }
                if is_other {
                    if ui.custom_editing {
                        input_row_idx = Some(rows.len());
                        rows.push(BodyRow {
                            spans: vec![
                                Span::raw("   "),
                                Span::styled("› ", accent_st),
                            ],
                            row_style: sel_st,
                            hit: Some(ElicitationHit::CustomInput),
                            is_custom_input: true,
                        });
                    } else if !other_clean.is_empty() {
                        let preview = truncate_chars(&other_clean, inner_w.saturating_sub(3).max(4));
                        rows.push(BodyRow {
                            spans: vec![Span::raw("   "), Span::styled(preview, muted_st)],
                            row_style: base_st,
                            hit: Some(ElicitationHit::CustomInput),
                            is_custom_input: false,
                        });
                    }
                }
                if oi == opt_cursor {
                    focus_range = Some((start_idx, rows.len()));
                }
            }
            if options.is_empty() {
                rows.push(BodyRow {
                    spans: vec![Span::styled("No options provided.", muted_st)],
                    row_style: base_st,
                    hit: None,
                    is_custom_input: false,
                });
            }
        }
        ElicitStep::Boolean { .. } => {
            let mut prompt_txt = field_label;
            if field.required {
                prompt_txt.push('*');
            }
            for wl in wrap_words_by_width(&prompt_txt, inner_w.max(8)) {
                rows.push(BodyRow {
                    spans: vec![Span::styled(wl, th.modal_heading_style())],
                    row_style: base_st,
                    hit: None,
                    is_custom_input: false,
                });
            }
            let cur_bool = values.get(&field.name).and_then(Value::as_bool);
            let opt_cursor = ui.option_cursor.min(1);
            for (oi, (lbl, target_bool)) in [("Yes", true), ("No", false)].into_iter().enumerate() {
                let focused = oi == opt_cursor;
                let picked = cur_bool == Some(target_bool);
                let row_st = if focused { sel_st } else { base_st };
                let num_st = if focused { accent_st } else { muted_st };
                let txt_st = if focused {
                    if p.no_bg {
                        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                    } else {
                        Style::default()
                            .fg(to_ratatui_color(p.text_primary))
                            .add_modifier(Modifier::BOLD)
                    }
                } else {
                    th.modal_style()
                };
                let start_idx = rows.len();
                let mut sp = vec![
                    Span::styled(format!("{}. ", oi + 1), num_st),
                    Span::styled(lbl, txt_st),
                ];
                if picked {
                    sp.push(Span::styled(" ✓", green_st));
                }
                rows.push(BodyRow {
                    spans: sp,
                    row_style: row_st,
                    hit: Some(ElicitationHit::Option(oi)),
                    is_custom_input: false,
                });
                if focused {
                    focus_range = Some((start_idx, rows.len()));
                }
            }
        }
        ElicitStep::Text { .. } | ElicitStep::Number { .. } => {
            let mut prompt_txt = field_label;
            if field.required {
                prompt_txt.push('*');
            }
            for wl in wrap_words_by_width(&prompt_txt, inner_w.max(8)) {
                rows.push(BodyRow {
                    spans: vec![Span::styled(wl, th.modal_heading_style())],
                    row_style: base_st,
                    hit: None,
                    is_custom_input: false,
                });
            }
            input_row_idx = Some(rows.len());
            rows.push(BodyRow {
                spans: vec![Span::styled("› ", accent_st)],
                row_style: sel_st,
                hit: Some(ElicitationHit::CustomInput),
                is_custom_input: true,
            });
        }
    }

    (rows, focus_range, input_row_idx)
}

pub(crate) fn dock_max_scroll(
    replica: &ReplicaStore,
    request_id: &str,
    values: &BTreeMap<String, Value>,
    ui: &ElicitationUiState,
    dock_rect: Rect,
    th: &ThemeStyles,
) -> usize {
    let Some(req) = find_request(replica, request_id) else {
        return 0;
    };
    let steps = build_elicit_steps(&req.fields);
    let inner_w = (dock_rect.width as usize).saturating_sub(3).max(4);
    let (body_rows, _, _) = build_body_rows(req, &steps, values, ui, inner_w, th);
    let tabs_h = u16::from(show_tabs(&steps) && dock_rect.height >= 4);
    let body_top = dock_rect.y + 1 + tabs_h;
    let footer_y = dock_rect.y + dock_rect.height.saturating_sub(1);
    let err_h = u16::from(ui.validation_error.is_some() && footer_y > body_top);
    let body_h = footer_y.saturating_sub(err_h).saturating_sub(body_top) as usize;
    body_rows.len().saturating_sub(body_h)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn desired_dock_height(
    area_w: u16,
    area_h: u16,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
) -> u16 {
    let AppModal::Elicitation {
        request_id,
        values,
        ui,
        ..
    } = modal
    else {
        return u16::from(
            !view.fullscreen_btw
                && !view.fullscreen_board
                && active_collapsed_elicitation(replica, view).is_some(),
        );
    };
    let Some(req) = find_request(replica, request_id) else {
        return 4.min(area_h);
    };
    let steps = build_elicit_steps(&req.fields);
    let inner_w = area_w.saturating_sub(3).max(8) as usize;
    let (body_rows, _, _) = build_body_rows(req, &steps, values, ui, inner_w, th);
    let header_h = 1usize;
    let tabs_h = usize::from(show_tabs(&steps));
    let err_h = usize::from(ui.validation_error.is_some());
    let footer_h = 1usize;
    let raw_h = header_h + tabs_h + body_rows.len() + err_h + footer_h;
    let max_h = if area_h <= 8 {
        area_h.saturating_sub(2).max(1)
    } else {
        ((area_h as u32 * 55) / 100)
            .max(6)
            .min(area_h.saturating_sub(4) as u32) as u16
    };
    let min_h = 5.min(max_h);
    (raw_h as u16).clamp(min_h, max_h)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_question_dock_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let dock_w = area.width.min(96);
    let dock_x = area.x + (area.width.saturating_sub(dock_w)) / 2;
    let dock_h = desired_dock_height(dock_w, area.height, replica, view, modal, th);
    let rect = Rect {
        x: dock_x,
        y: area.y + area.height.saturating_sub(dock_h),
        width: dock_w,
        height: dock_h,
    };
    frame.render_widget(Clear, rect);
    let AppModal::Elicitation {
        request_id,
        values,
        text_editor,
        ui,
        ..
    } = modal
    else {
        return;
    };
    render_question_dock_expanded(
        frame,
        rect,
        replica,
        view,
        request_id,
        values,
        text_editor,
        ui,
        th,
        hit_map,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_question_dock_expanded(
    frame: &mut Frame,
    rect: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    request_id: &str,
    values: &BTreeMap<String, Value>,
    text_editor: &TextEditor,
    ui: &ElicitationUiState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    if rect.width < 4 || rect.height == 0 {
        return;
    }
    hit_map.elicitation_dock_rect = Some(rect);
    hit_map.elicitation_hitboxes.clear();

    let p = &th.palette;
    let base_st = th.modal_style();
    let muted_st = th.modal_muted_style();
    let bar_st = accent_bar_style(th);
    let accent_st = Style::default()
        .fg(to_ratatui_color(p.accent_primary))
        .add_modifier(Modifier::BOLD);
    let lead_w = 2usize; // "┃ "
    let inner_w = (rect.width as usize).saturating_sub(lead_w + 1).max(4);
    let inner_x = rect.x + lead_w as u16;
    let row_full_w = rect.width as usize;

    let Some(req) = find_request(replica, request_id) else {
        let line = pad_dock_line(
            Line::from(vec![
                Span::styled("┃ ", bar_st),
                Span::styled("No pending question", muted_st),
            ]),
            row_full_w,
            base_st,
            p.no_bg,
        );
        frame.render_widget(Paragraph::new(line).style(base_st), rect);
        return;
    };

    let steps = build_elicit_steps(&req.fields);
    let has_tabs = show_tabs(&steps);
    let confirm = is_confirm_tab(&steps, ui.active_tab);

    // 1. Header row (always pinned at rect.y)
    let hide_lbl = pill_label("▾ Hide", p.no_bg);
    let hide_w = hide_lbl.width();
    let raw_title = sanitize_single_line(req.title.trim());
    let title_txt = if raw_title.is_empty() {
        "Question".to_string()
    } else {
        raw_title
    };
    let queue_badge = if replica.pending_elicitations.len() > 1 {
        let pos = replica
            .pending_elicitations
            .iter()
            .position(|r| r.request_id == req.request_id)
            .map(|i| i + 1)
            .unwrap_or(1);
        format!(" ({pos} of {})", replica.pending_elicitations.len())
    } else {
        String::new()
    };
    let origin_badge = if view
        .viewed_session_id()
        .is_some_and(|sid| sid.as_str() != req.session_id)
    {
        replica
            .sessions
            .get(&agy_protocol::session::SessionId::from(req.session_id.as_str()))
            .map(|s| format!(" · {}", sanitize_single_line(&s.title)))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let left_budget = inner_w.saturating_sub(hide_w + 1).max(4);
    let icon = "◆ ";
    let title_fit = truncate_chars(&title_txt, left_budget.saturating_sub(icon.width()));
    let mut rem_hdr = left_budget.saturating_sub(icon.width() + title_fit.width());
    let q_fit = trunc_to_width(&queue_badge, rem_hdr);
    rem_hdr = rem_hdr.saturating_sub(q_fit.width());
    let origin_fit = if rem_hdr >= 4 && !origin_badge.is_empty() {
        truncate_chars(&origin_badge, rem_hdr)
    } else {
        String::new()
    };
    let left_used = icon.width() + title_fit.width() + q_fit.width() + origin_fit.width();
    let hdr_gap = inner_w.saturating_sub(left_used + hide_w).max(1);

    let mut hdr_spans = vec![
        Span::styled("┃ ", bar_st),
        Span::styled(icon, accent_st),
        Span::styled(title_fit, th.modal_heading_style()),
    ];
    if !q_fit.is_empty() {
        hdr_spans.push(Span::styled(q_fit, muted_st));
    }
    if !origin_fit.is_empty() {
        hdr_spans.push(Span::styled(origin_fit, muted_st));
    }
    hdr_spans.push(Span::raw(" ".repeat(hdr_gap)));
    let hide_col = inner_x + (left_used + hdr_gap) as u16;
    hdr_spans.push(Span::styled(hide_lbl, subtle_pill_style(th)));
    let hdr_line = pad_dock_line(Line::from(hdr_spans), row_full_w, base_st, p.no_bg);
    let hdr_rect = Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: 1,
    };
    frame.render_widget(Paragraph::new(hdr_line).style(base_st), hdr_rect);
    if hide_col < rect.x + rect.width {
        hit_map.elicitation_hitboxes.push((
            Rect {
                x: hide_col,
                y: rect.y,
                width: (hide_w as u16).min((rect.x + rect.width).saturating_sub(hide_col)),
                height: 1,
            },
            ElicitationHit::ToggleCollapse,
        ));
    }

    if rect.height == 1 {
        return;
    }

    // 2. Optional tab row
    let mut body_top = rect.y + 1;
    if has_tabs && rect.height >= 4 {
        let mut tab_labels: Vec<(usize, String, bool, bool)> = Vec::new();
        for (si, step) in steps.iter().copied().enumerate() {
            let lbl = req
                .fields
                .get(step.field_idx())
                .map(|f| sanitize_single_line(&f.label))
                .unwrap_or_else(|| format!("Q{}", si + 1));
            let answered = step_is_answered(req, step, values);
            let txt = if answered {
                format!("✓ {}", truncate_chars(&lbl, 20))
            } else {
                truncate_chars(&lbl, 22)
            };
            tab_labels.push((si, txt, ui.active_tab == si, answered));
        }
        tab_labels.push((steps.len(), "Confirm".to_string(), confirm, false));
        let full_tabs_w: usize = tab_labels
            .iter()
            .map(|(_, t, _, _)| pill_label(t, p.no_bg).width())
            .sum::<usize>()
            + tab_labels.len().saturating_sub(1);

        let mut tab_spans = vec![Span::styled("┃ ", bar_st)];
        if full_tabs_w <= inner_w {
            let mut cur_x = inner_x;
            for (ti, (idx, txt, is_act, is_ans)) in tab_labels.into_iter().enumerate() {
                if ti > 0 {
                    tab_spans.push(Span::raw(" "));
                    cur_x += 1;
                }
                let pill = pill_label(&txt, p.no_bg);
                let pw = pill.width();
                let st = if is_act {
                    accent_pill_style(th)
                } else if is_ans {
                    Style::default().fg(to_ratatui_color(p.text_primary))
                } else {
                    muted_st
                };
                tab_spans.push(Span::styled(pill, st));
                hit_map.elicitation_hitboxes.push((
                    Rect {
                        x: cur_x,
                        y: body_top,
                        width: (pw as u16).min((rect.x + rect.width).saturating_sub(cur_x)),
                        height: 1,
                    },
                    ElicitationHit::Tab(idx),
                ));
                cur_x += pw as u16;
            }
        } else {
            let answered_cnt = steps
                .iter()
                .copied()
                .filter(|s| step_is_answered(req, *s, values))
                .count();
            let prog = if confirm {
                format!("Review · {answered_cnt}/{} answered", steps.len())
            } else {
                format!(
                    "Question {} of {} · {answered_cnt}/{} answered",
                    ui.active_tab.min(steps.len() - 1) + 1,
                    steps.len(),
                    steps.len()
                )
            };
            let prev = "◂ ";
            let next = " ▸";
            let mid_fit = trunc_to_width(&prog, inner_w.saturating_sub(prev.width() + next.width()));
            hit_map.elicitation_hitboxes.push((
                Rect {
                    x: inner_x,
                    y: body_top,
                    width: prev.width() as u16,
                    height: 1,
                },
                ElicitationHit::PrevTab,
            ));
            let next_x = inner_x + (prev.width() + mid_fit.width()) as u16;
            hit_map.elicitation_hitboxes.push((
                Rect {
                    x: next_x,
                    y: body_top,
                    width: (next.width() as u16).min((rect.x + rect.width).saturating_sub(next_x)),
                    height: 1,
                },
                ElicitationHit::NextTab,
            ));
            tab_spans.push(Span::styled(prev, accent_st));
            tab_spans.push(Span::styled(mid_fit, muted_st));
            tab_spans.push(Span::styled(next, accent_st));
        }
        let tab_line = pad_dock_line(Line::from(tab_spans), row_full_w, base_st, p.no_bg);
        frame.render_widget(
            Paragraph::new(tab_line).style(base_st),
            Rect {
                x: rect.x,
                y: body_top,
                width: rect.width,
                height: 1,
            },
        );
        body_top += 1;
    }

    // 3. Pin footer at bottom and optional error row right above it
    let footer_y = rect.y + rect.height - 1;
    let err_row_y = if ui.validation_error.is_some() && footer_y > body_top {
        Some(footer_y - 1)
    } else {
        None
    };
    let body_bottom = err_row_y.unwrap_or(footer_y);
    let body_h = body_bottom.saturating_sub(body_top) as usize;

    // 4. Build and render scrollable body rows
    let mut cursor_pos: Option<(u16, u16)> = None;
    if body_h > 0 {
        let (mut body_rows, focus_range, input_row_idx) =
            build_body_rows(req, &steps, values, ui, inner_w, th);
        let total = body_rows.len();
        let max_scroll = total.saturating_sub(body_h);
        let mut start = ui.list_scroll.min(max_scroll);
        if ui.follow_focus {
            if let Some((f_lo, f_hi)) = focus_range {
                if f_lo < start {
                    start = f_lo;
                } else if f_hi > start + body_h {
                    start = f_hi.saturating_sub(body_h);
                }
            }
            if let Some(in_idx) = input_row_idx {
                if in_idx < start {
                    start = in_idx;
                } else if in_idx >= start + body_h {
                    start = in_idx + 1 - body_h;
                }
            }
        }
        let end = (start + body_h).min(total);
        let has_above = start > 0;
        let has_below = end < total;

        let mut render_lines = Vec::with_capacity(body_h);
        for (rel_y, b_idx) in (start..end).enumerate() {
            let abs_y = body_top + rel_y as u16;
            let row = &mut body_rows[b_idx];
            if has_above
                && rel_y == 0
                && body_h >= 3
                && !row.is_custom_input
                && (!ui.follow_focus || focus_range.is_none_or(|(lo, hi)| !(b_idx >= lo && b_idx < hi)))
            {
                let cue = pad_dock_line(
                    Line::from(vec![
                        Span::styled("┃ ", bar_st),
                        Span::styled("↑ more", muted_st),
                    ]),
                    row_full_w,
                    base_st,
                    p.no_bg,
                );
                render_lines.push(cue);
                continue;
            }
            if has_below
                && rel_y + 1 == body_h
                && body_h >= 3
                && !row.is_custom_input
                && (!ui.follow_focus || focus_range.is_none_or(|(lo, hi)| !(b_idx >= lo && b_idx < hi)))
            {
                let cue = pad_dock_line(
                    Line::from(vec![
                        Span::styled("┃ ", bar_st),
                        Span::styled("↓ more", muted_st),
                    ]),
                    row_full_w,
                    base_st,
                    p.no_bg,
                );
                render_lines.push(cue);
                continue;
            }
            let mut spans = vec![Span::styled("┃ ", bar_st)];
            spans.append(&mut row.spans);
            if row.is_custom_input {
                let prefix_w: usize = spans.iter().skip(1).map(|s| s.content.width()).sum();
                let inp_x = inner_x + prefix_w as u16;
                let avail_w = inner_w.saturating_sub(prefix_w);
                if text_editor.is_empty() {
                    let placeholder = if matches!(
                        steps.get(ui.active_tab),
                        Some(ElicitStep::Number { .. })
                    ) && !ui.custom_editing
                    {
                        "Enter a number…"
                    } else {
                        "Type your own answer…"
                    };
                    spans.push(Span::styled(
                        trunc_to_width(placeholder, avail_w),
                        muted_st,
                    ));
                    cursor_pos = Some((inp_x.min(rect.x + rect.width.saturating_sub(1)), abs_y));
                } else {
                    let (shown, cpos) = window_input_for_cursor(text_editor, avail_w, inp_x, abs_y);
                    let txt_st = if p.no_bg {
                        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                    } else {
                        Style::default().fg(to_ratatui_color(p.text_primary))
                    };
                    spans.push(Span::styled(shown, txt_st));
                    cursor_pos = Some((cpos.0.min(rect.x + rect.width.saturating_sub(1)), cpos.1));
                }
            }
            if let Some(hit) = row.hit {
                hit_map.elicitation_hitboxes.push((
                    Rect {
                        x: inner_x,
                        y: abs_y,
                        width: rect.width.saturating_sub(lead_w as u16),
                        height: 1,
                    },
                    hit,
                ));
            }
            render_lines.push(pad_dock_line(
                Line::from(spans),
                row_full_w,
                row.row_style,
                p.no_bg,
            ));
        }
        while render_lines.len() < body_h {
            render_lines.push(pad_dock_line(
                Line::from(vec![Span::styled("┃ ", bar_st)]),
                row_full_w,
                base_st,
                p.no_bg,
            ));
        }
        frame.render_widget(
            Paragraph::new(render_lines).style(base_st),
            Rect {
                x: rect.x,
                y: body_top,
                width: rect.width,
                height: body_h as u16,
            },
        );
    }

    // 5. Optional inline validation error
    if let (Some(ey), Some(err)) = (err_row_y, ui.validation_error.as_deref()) {
        let err_line = pad_dock_line(
            Line::from(vec![
                Span::styled("┃ ", bar_st),
                Span::styled(
                    trunc_to_width(&strip_ansi_and_controls(err), inner_w),
                    Style::default()
                        .fg(to_ratatui_color(p.alert_red))
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            row_full_w,
            base_st,
            p.no_bg,
        );
        frame.render_widget(
            Paragraph::new(err_line).style(base_st),
            Rect {
                x: rect.x,
                y: ey,
                width: rect.width,
                height: 1,
            },
        );
    }

    // 6. Footer bar (OpenCode hints on left, clickable pills on right)
    let active_step = if confirm {
        None
    } else {
        steps.get(ui.active_tab).copied()
    };
    let active_is_multi = active_step.is_some_and(|s| {
        matches!(
            req.fields.get(s.field_idx()).map(|f| &f.kind),
            Some(ElicitFieldKind::Enum { multi: true, .. })
        )
    });
    let show_submit_pill = confirm
        || steps.is_empty()
        || (steps.len() == 1
            && matches!(
                active_step,
                Some(ElicitStep::Text { .. } | ElicitStep::Number { .. })
            ))
        || active_is_multi;

    let submit_lbl = pill_label("Submit", p.no_bg);
    let dismiss_lbl = pill_label("Dismiss", p.no_bg);
    let right_w = if show_submit_pill {
        submit_lbl.width() + 1 + dismiss_lbl.width()
    } else {
        dismiss_lbl.width()
    };

    let enter_label = if confirm || steps.is_empty() {
        "submit"
    } else if ui.custom_editing {
        if steps.len() == 1 && !active_is_multi && !text_editor.text.trim().is_empty() {
            "submit"
        } else {
            "save"
        }
    } else if steps.len() == 1 {
        "submit"
    } else {
        "next"
    };
    let esc_label = if ui.custom_editing { "back" } else { "dismiss" };
    let mut hint_parts: Vec<(&str, &str)> = Vec::new();
    if has_tabs {
        hint_parts.push(("⇆", "tab"));
    }
    if matches!(
        active_step,
        Some(ElicitStep::Choice { .. } | ElicitStep::Boolean { .. })
    ) && !ui.custom_editing
    {
        hint_parts.push(("↑↓", "select"));
    }
    if active_is_multi && !ui.custom_editing {
        hint_parts.push(("space", "toggle"));
    }
    hint_parts.push(("enter", enter_label));
    hint_parts.push(("esc", esc_label));

    let hints_budget = inner_w.saturating_sub(right_w + 1);
    let mut f_spans = vec![Span::styled("┃ ", bar_st)];
    let mut hints_used = 0usize;
    for (hi, (k, v)) in hint_parts.into_iter().enumerate() {
        let sep_w = if hi > 0 { 2 } else { 0 };
        let pair_w = sep_w + k.width() + 1 + v.width();
        if hints_used + pair_w > hints_budget {
            break;
        }
        if hi > 0 {
            f_spans.push(Span::raw("  "));
        }
        f_spans.push(Span::styled(
            format!("{k} "),
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ));
        f_spans.push(Span::styled(v, muted_st));
        hints_used += pair_w;
    }

    let gap = inner_w.saturating_sub(hints_used + right_w).max(1);
    f_spans.push(Span::raw(" ".repeat(gap)));
    let mut btn_x = inner_x + (hints_used + gap) as u16;
    if show_submit_pill && btn_x < rect.x + rect.width {
        let sw = submit_lbl.width();
        f_spans.push(Span::styled(submit_lbl, accent_pill_style(th)));
        hit_map.elicitation_hitboxes.push((
            Rect {
                x: btn_x,
                y: footer_y,
                width: (sw as u16).min((rect.x + rect.width).saturating_sub(btn_x)),
                height: 1,
            },
            ElicitationHit::Submit,
        ));
        btn_x += sw as u16 + 1;
        f_spans.push(Span::raw(" "));
    }
    if btn_x < rect.x + rect.width {
        let dw = dismiss_lbl.width();
        f_spans.push(Span::styled(dismiss_lbl, subtle_pill_style(th)));
        hit_map.elicitation_hitboxes.push((
            Rect {
                x: btn_x,
                y: footer_y,
                width: (dw as u16).min((rect.x + rect.width).saturating_sub(btn_x)),
                height: 1,
            },
            ElicitationHit::Dismiss,
        ));
    }

    let footer_line = pad_dock_line(Line::from(f_spans), row_full_w, base_st, p.no_bg);
    frame.render_widget(
        Paragraph::new(footer_line).style(base_st),
        Rect {
            x: rect.x,
            y: footer_y,
            width: rect.width,
            height: 1,
        },
    );

    if let Some((cx, cy)) = cursor_pos
        && cy >= rect.y
        && cy < rect.y + rect.height
        && cx >= rect.x
        && cx < rect.x + rect.width
    {
        frame.set_cursor_position((cx, cy));
    }
}

pub(crate) fn render_question_dock_collapsed(
    frame: &mut Frame,
    rect: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    if rect.width < 4 || rect.height == 0 {
        return;
    }
    let Some(req) = active_collapsed_elicitation(replica, view) else {
        return;
    };
    let p = &th.palette;
    let base_st = th.modal_style();
    let muted_st = th.modal_muted_style();
    let bar_st = accent_bar_style(th);
    let accent_st = Style::default()
        .fg(to_ratatui_color(p.accent_primary))
        .add_modifier(Modifier::BOLD);
    let row_full_w = rect.width as usize;
    let inner_w = row_full_w.saturating_sub(3).max(4);
    let expand_lbl = pill_label("▸ Expand", p.no_bg);
    let expand_w = expand_lbl.width();
    let left_budget = inner_w.saturating_sub(expand_w + 1).max(4);

    let raw_title = sanitize_single_line(req.title.trim());
    let title_txt = if raw_title.is_empty() {
        "Question".to_string()
    } else {
        raw_title
    };
    let queue_badge = if replica.pending_elicitations.len() > 1 {
        let pos = replica
            .pending_elicitations
            .iter()
            .position(|r| r.request_id == req.request_id)
            .map(|i| i + 1)
            .unwrap_or(1);
        format!(" ({pos} of {})", replica.pending_elicitations.len())
    } else {
        String::new()
    };
    let steps = build_elicit_steps(&req.fields);
    let progress = if steps.len() > 1 {
        let draft_vals = view
            .collapsed_elicitations
            .get(&req.request_id)
            .map(|d| &d.values);
        let answered = draft_vals
            .map(|vals| {
                steps
                    .iter()
                    .copied()
                    .filter(|s| step_is_answered(req, *s, vals))
                    .count()
            })
            .unwrap_or(0);
        format!("{queue_badge} · {answered}/{} answered", steps.len())
    } else {
        format!("{queue_badge} · pending")
    };
    let preview_raw = sanitize_single_line(req.message.trim());
    let preview = if preview_raw.is_empty() {
        String::new()
    } else {
        format!(" — {preview_raw}")
    };

    let icon = "◆ ";
    let title_fit = truncate_chars(&title_txt, left_budget.saturating_sub(icon.width()));
    let mut rem = left_budget.saturating_sub(icon.width() + title_fit.width());
    let prog_fit = trunc_to_width(&progress, rem);
    rem = rem.saturating_sub(prog_fit.width());
    let prev_fit = if rem >= 6 {
        truncate_chars(&preview, rem)
    } else {
        String::new()
    };
    let left_used = icon.width() + title_fit.width() + prog_fit.width() + prev_fit.width();
    let gap = inner_w.saturating_sub(left_used + expand_w).max(1);

    let mut spans = vec![
        Span::styled("┃ ", bar_st),
        Span::styled(icon, accent_st),
        Span::styled(title_fit, th.modal_heading_style()),
    ];
    if !prog_fit.is_empty() {
        spans.push(Span::styled(prog_fit, muted_st));
    }
    if !prev_fit.is_empty() {
        spans.push(Span::styled(prev_fit, muted_st));
    }
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(expand_lbl, accent_pill_style(th)));

    let bar_rect = Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: 1,
    };
    hit_map.elicitation_collapsed_rect = Some(bar_rect);
    let line = pad_dock_line(Line::from(spans), row_full_w, base_st, p.no_bg);
    frame.render_widget(Paragraph::new(line).style(base_st), bar_rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::modal::ElicitationDraft;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn mk_color_with_other() -> ElicitationRequest {
        ElicitationRequest {
            request_id: "req-color".to_string(),
            session_id: "sess-1".to_string(),
            toast_id: "toast-color".to_string(),
            is_url: false,
            title: "Question".to_string(),
            message: "Pick a color".to_string(),
            url: None,
            fields: vec![
                ElicitField {
                    name: "color".to_string(),
                    label: "Which color?".to_string(),
                    required: false,
                    kind: ElicitFieldKind::Enum {
                        options: vec!["Red".to_string(), "Blue".to_string()],
                        multi: false,
                    },
                },
                ElicitField {
                    name: "other".to_string(),
                    label: "Other".to_string(),
                    required: false,
                    kind: ElicitFieldKind::Text {
                        max_len: None,
                        pattern: None,
                    },
                },
            ],
            created_at_ms: 0,
        }
    }

    #[test]
    fn build_elicit_steps_pairs_optional_other_and_protects_required_enum() {
        let req_opt = mk_color_with_other();
        let steps_opt = build_elicit_steps(&req_opt.fields);
        assert_eq!(steps_opt.len(), 1);
        assert_eq!(
            steps_opt[0],
            ElicitStep::Choice {
                field_idx: 0,
                other_field_idx: Some(1),
                other_inline_option_idx: None,
            }
        );
        assert_eq!(step_option_count(&req_opt, steps_opt[0]), 3);
        assert!(is_other_option(&req_opt, steps_opt[0], 2));

        let mut req_required = mk_color_with_other();
        req_required.fields[0].required = true;
        let steps_req = build_elicit_steps(&req_required.fields);
        assert_eq!(steps_req.len(), 2);

        let mut req_inline = mk_color_with_other();
        req_inline.fields[0].required = true;
        req_inline.fields[0].kind = ElicitFieldKind::Enum {
            options: vec!["Red".to_string(), "Other".to_string()],
            multi: false,
        };
        let steps_inline = build_elicit_steps(&req_inline.fields);
        assert_eq!(steps_inline.len(), 1);
        assert_eq!(
            steps_inline[0],
            ElicitStep::Choice {
                field_idx: 0,
                other_field_idx: Some(1),
                other_inline_option_idx: Some(1),
            }
        );
        assert_eq!(step_option_count(&req_inline, steps_inline[0]), 2);
        assert!(is_other_option(&req_inline, steps_inline[0], 1));
    }

    #[test]
    fn expanded_dock_sanitizes_ansi_and_windows_long_active_input() {
        let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut replica = ReplicaStore::new();
        let view = ClientViewState::new("/tmp".to_string(), None);
        let long_input = format!("{}TAIL_END", "a".repeat(80));
        replica.pending_elicitations.push(ElicitationRequest {
            request_id: "req-1".to_string(),
            session_id: "sess-1".to_string(),
            toast_id: "toast-1".to_string(),
            is_url: false,
            title: "\x1b[31mAuth\x1b[0m \x1b]0;spoof\x07Title".to_string(),
            message: "\x1bP1$r0m\x1b\\Enter secret\x1b_Gf=100;x\x1b\\:".to_string(),
            url: Some("https://example.com/\x1b[32mpath\x1b[0m".to_string()),
            fields: vec![
                ElicitField {
                    name: "tok\x1b[1m".to_string(),
                    label: "Token\x1b^hidden\x1b\\".to_string(),
                    required: true,
                    kind: ElicitFieldKind::Text {
                        max_len: None,
                        pattern: None,
                    },
                },
                ElicitField {
                    name: "env".to_string(),
                    label: "Env".to_string(),
                    required: false,
                    kind: ElicitFieldKind::Enum {
                        options: vec!["\x1b[33mprod\x1b[0m".to_string()],
                        multi: false,
                    },
                },
            ],
            created_at_ms: 0,
        });

        let mut editor = TextEditor::new();
        editor.set_text(long_input.clone());
        editor.cursor = long_input.len();
        let ui = ElicitationUiState::default();
        let values = BTreeMap::new();
        let rect = Rect::new(0, 6, 72, 10);
        let mut hit_map = UiHitMap::default();
        let mut terminal = Terminal::new(TestBackend::new(72, 18)).unwrap();
        terminal
            .draw(|f| {
                render_question_dock_expanded(
                    f,
                    rect,
                    &replica,
                    &view,
                    "req-1",
                    &values,
                    &editor,
                    &ui,
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();

        let full = screen_text(&terminal);
        assert!(!full.contains('\x1b'));
        assert!(!full.contains('\x07'));
        assert!(full.contains("Auth Title"));
        assert!(full.contains("Enter secret:"));
        assert!(full.contains("TAIL_END"));
        assert!(full.contains("▾ Hide"));
        assert!(full.contains("Confirm"));

        let cursor = terminal.get_cursor_position().unwrap();
        assert!(cursor.x >= rect.x && cursor.x < rect.x + rect.width);
        assert!(cursor.y >= rect.y && cursor.y < rect.y + rect.height);
    }

    #[test]
    fn expanded_dock_sanitizes_prefilled_text_and_handles_no_bg_mode() {
        let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(true));
        let mut replica = ReplicaStore::new();
        let view = ClientViewState::new("/tmp".to_string(), None);
        let dirty = "\x1b]52;c;evil\x07safe_val".to_string();
        replica.pending_elicitations.push(ElicitationRequest {
            request_id: "req-2".to_string(),
            session_id: "sess-1".to_string(),
            toast_id: "toast-2".to_string(),
            is_url: false,
            title: "Input".to_string(),
            message: "Msg".to_string(),
            url: None,
            fields: vec![
                ElicitField {
                    name: "f1".to_string(),
                    label: "Active".to_string(),
                    required: true,
                    kind: ElicitFieldKind::Text {
                        max_len: None,
                        pattern: None,
                    },
                },
                ElicitField {
                    name: "f2".to_string(),
                    label: "Inactive".to_string(),
                    required: false,
                    kind: ElicitFieldKind::Text {
                        max_len: None,
                        pattern: None,
                    },
                },
            ],
            created_at_ms: 0,
        });

        let mut editor = TextEditor::new();
        editor.set_text(dirty.clone());
        editor.cursor = dirty.len();
        let mut values = BTreeMap::new();
        values.insert("f2".to_string(), Value::String(dirty));
        let ui = ElicitationUiState {
            active_tab: 2, // Confirm tab shows sanitized inactive value too
            ..Default::default()
        };

        let rect = Rect::new(0, 4, 72, 10);
        let mut hit_map = UiHitMap::default();
        let mut terminal = Terminal::new(TestBackend::new(72, 16)).unwrap();
        terminal
            .draw(|f| {
                render_question_dock_expanded(
                    f,
                    rect,
                    &replica,
                    &view,
                    "req-2",
                    &values,
                    &editor,
                    &ui,
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();

        let full = screen_text(&terminal);
        assert!(!full.contains('\x1b'));
        assert!(!full.contains('\x07'));
        assert!(!full.contains("evil"));
        assert!(full.contains("safe_val"));
        assert!(full.contains("(required)"));
        assert!(full.contains("[▾ Hide]"));
        assert!(full.contains("[Submit]"));

        // Verify no_bg mode never sets any cell background inside dock
        let buf = terminal.backend().buffer();
        for y in rect.y..rect.y + rect.height {
            for x in rect.x..rect.x + rect.width {
                assert_eq!(buf[(x, y)].bg, Color::Reset, "unexpected bg at ({x},{y})");
            }
        }
    }

    #[test]
    fn snapshot_single_multi_confirm_and_collapsed_layouts() {
        let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut replica = ReplicaStore::new();
        let mut view = ClientViewState::new("/tmp".to_string(), None);

        // 1. Single-select + paired optional Other
        replica.pending_elicitations.push(mk_color_with_other());
        let mut hit_map = UiHitMap::default();
        let mut term = Terminal::new(TestBackend::new(78, 12)).unwrap();
        let rect = Rect::new(0, 2, 78, 8);
        term.draw(|f| {
            render_question_dock_expanded(
                f,
                rect,
                &replica,
                &view,
                "req-color",
                &BTreeMap::new(),
                &TextEditor::new(),
                &ElicitationUiState::default(),
                &th,
                &mut hit_map,
            );
        })
        .unwrap();
        let s1 = screen_text(&term);
        assert!(s1.contains("┃ ◆ Question"));
        assert!(s1.contains("▾ Hide"));
        assert!(s1.contains("1. Red"));
        assert!(s1.contains("2. Blue"));
        assert!(s1.contains("3. Type your own answer"));

        // 2. Multi-question tabbed + narrow fallback + confirm review
        replica.pending_elicitations.clear();
        replica.pending_elicitations.push(ElicitationRequest {
            request_id: "req-multi".to_string(),
            session_id: "sess-1".to_string(),
            toast_id: "toast-multi".to_string(),
            is_url: false,
            title: "Setup".to_string(),
            message: "Configure project".to_string(),
            url: None,
            fields: vec![
                ElicitField {
                    name: "lang".to_string(),
                    label: "Language".to_string(),
                    required: true,
                    kind: ElicitFieldKind::Enum {
                        options: vec!["Rust".to_string(), "TS".to_string()],
                        multi: false,
                    },
                },
                ElicitField {
                    name: "target".to_string(),
                    label: "Target Environment".to_string(),
                    required: false,
                    kind: ElicitFieldKind::Enum {
                        options: vec!["Dev".to_string(), "Prod".to_string()],
                        multi: true,
                    },
                },
            ],
            created_at_ms: 0,
        });
        let mut vals = BTreeMap::new();
        vals.insert("lang".to_string(), Value::String("Rust".to_string()));
        term.draw(|f| {
            render_question_dock_expanded(
                f,
                Rect::new(0, 1, 78, 9),
                &replica,
                &view,
                "req-multi",
                &vals,
                &TextEditor::new(),
                &ElicitationUiState {
                    active_tab: 1,
                    ..Default::default()
                },
                &th,
                &mut hit_map,
            );
        })
        .unwrap();
        let s2 = screen_text(&term);
        assert!(s2.contains("✓ Language"));
        assert!(s2.contains("Confirm"));
        assert!(s2.contains("(select all that apply)"));

        // Narrow fallback
        let mut narrow = Terminal::new(TestBackend::new(36, 10)).unwrap();
        narrow
            .draw(|f| {
                render_question_dock_expanded(
                    f,
                    Rect::new(0, 0, 36, 9),
                    &replica,
                    &view,
                    "req-multi",
                    &vals,
                    &TextEditor::new(),
                    &ElicitationUiState {
                        active_tab: 0,
                        ..Default::default()
                    },
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();
        let sn = screen_text(&narrow);
        assert!(sn.contains("Question 1 of 2"));
        assert!(hit_map.elicitation_hitboxes.iter().any(|(_, h)| *h == ElicitationHit::PrevTab));
        assert!(hit_map.elicitation_hitboxes.iter().any(|(_, h)| *h == ElicitationHit::NextTab));

        // Confirm tab
        term.draw(|f| {
            render_question_dock_expanded(
                f,
                Rect::new(0, 1, 78, 8),
                &replica,
                &view,
                "req-multi",
                &vals,
                &TextEditor::new(),
                &ElicitationUiState {
                    active_tab: 2,
                    ..Default::default()
                },
                &th,
                &mut hit_map,
            );
        })
        .unwrap();
        let s3 = screen_text(&term);
        assert!(s3.contains("Review"));
        assert!(s3.contains("Rust"));
        assert!(s3.contains("(not answered)"));
        assert!(s3.contains("Submit"));

        // 3. Collapsed 1-line bar
        view.collapsed_elicitations.insert(
            "req-multi".to_string(),
            ElicitationDraft {
                field_idx: 0,
                values: vals,
                text_editor: TextEditor::new(),
                ui: ElicitationUiState::default(),
            },
        );
        let mut collapsed_term = Terminal::new(TestBackend::new(78, 3)).unwrap();
        collapsed_term
            .draw(|f| {
                render_question_dock_collapsed(
                    f,
                    Rect::new(0, 1, 78, 1),
                    &replica,
                    &view,
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();
        let sc = screen_text(&collapsed_term);
        assert!(sc.contains("Setup · 1/2 answered"));
        assert!(sc.contains("▸ Expand"));
        assert!(hit_map.elicitation_collapsed_rect.is_some());
    }
}
