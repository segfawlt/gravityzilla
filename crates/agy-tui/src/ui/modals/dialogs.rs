use std::collections::{BTreeMap, BTreeSet};

use agy_protocol::session::ElicitFieldKind;
use agy_protocol::wire::SavedAcpSessionEntry;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::markdown::{pad_line_full_width, wrap_words_by_width};
use crate::queries::used::{active_used_items, canonical_used_row_summary};
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, render_rounded_modal_frame,
    slice_visible_window, trunc_to_width,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::word_edit::{TextEditor, clamp_char_boundary};

pub(super) fn render_inbox_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    selected_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 66, 42, 10);
    let inner = render_rounded_modal_frame(
        frame,
        modal,
        &format!("Toast Inbox ({})", replica.toast_inbox.len()),
        th,
        true,
    );
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let sel = selected_idx.min(replica.toast_inbox.len().saturating_sub(1));
    let (start, slice) = slice_visible_window(&replica.toast_inbox, sel, chunks[0].height as usize);
    let row_w = chunks[0].width as usize;
    let mut lines = Vec::new();
    for (off, rec) in slice.iter().enumerate() {
        let idx = start + off;
        let st = if idx == sel {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let status = if rec.resolved { "✓" } else { "●" };
        let body_txt = trunc_to_width(
            &format!(
                " {status} {} — {}",
                strip_ansi_and_controls(&rec.title),
                strip_ansi_and_controls(&rec.body)
            ),
            row_w.saturating_sub(1),
        );
        let raw = Line::from(vec![
            Span::styled("▎", Style::default().fg(th.toast_color(rec.severity))),
            Span::raw(body_txt),
        ]);
        let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
        lines.push(padded);
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "Inbox empty",
            th.modal_muted_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter run action · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

pub(super) fn render_keymap_help_modal(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 68, 78, 52, 28);
    let inner = render_rounded_modal_frame(frame, modal, "Keymap Reference", th, true);
    let km = &view.ui_config.keymaps;
    let lines = vec![
        Line::from(format!("Leader:       {}", km.leader_mode)),
        Line::from(format!("Switcher:     {}", km.switch_sessions)),
        Line::from(format!("Open folder:  {}", km.open_folder)),
        Line::from(format!("Model picker: {}", km.model_picker)),
        Line::from(format!("New session:  {}", km.new_session)),
        Line::from(format!("Web chats:    {}", km.web_chats)),
        Line::from(format!("GW action:    {}", km.gw_action_bar)),
        Line::from(format!("Toast inbox:  {}", km.toast_inbox)),
        Line::from(format!("Focus left:   {}", km.focus_sessions_sidebar)),
        Line::from(format!("Focus right:  {}", km.focus_margin_sidebar)),
        Line::from(format!("Toggle /btw:  {}", km.toggle_btw)),
        Line::from(format!("Full /btw:    {}", km.fullscreen_btw)),
        Line::from(format!("Stop task:    {} (/stop)", km.cancel_turn)),
        Line::from(format!("Revert turn:  {} (/redo)", km.revert_turn)),
        Line::from(""),
        Line::from(Span::styled(
            format!("Session Board ({} / --board)", km.toggle_session_board),
            th.modal_heading_style(),
        )),
        Line::from("  h/j/k/l       Move cursor · {/} prev/next repo · g/G top/bottom"),
        Line::from("  Enter / Space Open+focus chat / peek sync"),
        Line::from("  f / m         Toggle [1ST] priority / Margin peek (Ctrl+d/u scroll)"),
        Line::from("  w / W         Edit wait DAG / clear waiting_on"),
        Line::from("  r / e / a     Mark Later / Done / Active"),
        Line::from("  p / P         Toggle parked / toggle Parked drawer"),
        Line::from("  v / z / Tab   Visual range / fold repo / toggle L-Tree"),
        Line::from("  x / X / u / d Close / close Done / undo close / Delete"),
        Line::from("  / / ?         Filter sessions / Keymap help"),
        Line::from(Span::styled("Esc close", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_elicitation_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    request_id: &str,
    field_idx: usize,
    values: &BTreeMap<String, serde_json::Value>,
    text_editor: &TextEditor,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 62, 44, 12);
    let req_opt = replica
        .pending_elicitations
        .iter()
        .find(|r| r.request_id == request_id)
        .or_else(|| replica.pending_elicitations.first());
    let title = req_opt
        .map(|r| strip_ansi_and_controls(&r.title))
        .unwrap_or_else(|| "Elicitation".to_string());
    let inner = render_rounded_modal_frame(frame, modal, &title, th, true);
    let row_w = inner.width as usize;
    let mut lines = Vec::new();
    let mut active_cursor: Option<(u16, u16)> = None;
    if let Some(req) = req_opt {
        lines.push(Line::from(Span::styled(
            strip_ansi_and_controls(&req.message),
            th.modal_muted_style(),
        )));
        if let Some(ref url) = req.url {
            lines.push(Line::from(Span::styled(
                format!("URL: {}", strip_ansi_and_controls(url)),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            )));
        }
        lines.push(Line::from(""));
        for (idx, field) in req.fields.iter().enumerate() {
            let active = idx == field_idx;
            let st = if active {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let req_mark = if field.required { "*" } else { "" };
            let label_clean = strip_ansi_and_controls(&field.label);
            let name_clean = strip_ansi_and_controls(&field.name);
            let label_part = format!("{label_clean}{req_mark} ({name_clean}): ");
            let val_str = match &field.kind {
                ElicitFieldKind::Boolean => {
                    let b = values
                        .get(&field.name)
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if b {
                        "[x] true".into()
                    } else {
                        "[ ] false".into()
                    }
                }
                ElicitFieldKind::Enum { options, multi } => {
                    if *multi {
                        let selected: BTreeSet<&str> = values
                            .get(&field.name)
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                            .unwrap_or_default();
                        let opt_focus = if options.is_empty() {
                            0
                        } else {
                            text_editor.cursor % options.len()
                        };
                        options
                            .iter()
                            .enumerate()
                            .map(|(oi, opt)| {
                                let mark = if selected.contains(opt.as_str()) {
                                    "[x]"
                                } else {
                                    "[ ]"
                                };
                                let opt_clean = strip_ansi_and_controls(opt);
                                if active && oi == opt_focus {
                                    format!(">{mark} {opt_clean}<")
                                } else {
                                    format!("{mark} {opt_clean}")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        let cur = values
                            .get(&field.name)
                            .and_then(|v| v.as_str())
                            .unwrap_or_else(|| options.first().map(String::as_str).unwrap_or(""));
                        format!("< {} >", strip_ansi_and_controls(cur))
                    }
                }
                _ => {
                    if active {
                        let raw_text = text_editor.text();
                        let cur_byte = clamp_char_boundary(raw_text, text_editor.cursor);
                        let clean_before = strip_ansi_and_controls(&raw_text[..cur_byte]);
                        let clean_after = strip_ansi_and_controls(&raw_text[cur_byte..]);
                        let shown = format!("{clean_before}{clean_after}");
                        let cur_byte = clean_before.len();
                        let row_y = inner.y + lines.len() as u16;
                        let label_w = label_part.width();
                        let mut cur_col_in_shown = shown[..cur_byte].width();
                        if label_w + cur_col_in_shown >= row_w {
                            let avail_w = row_w.saturating_sub(label_w);
                            if avail_w == 0 {
                                active_cursor =
                                    Some((inner.x + inner.width.saturating_sub(1), row_y));
                                shown
                            } else {
                                let target_w = avail_w.saturating_sub(1);
                                let mut start_byte = 0;
                                while start_byte < cur_byte && cur_col_in_shown > target_w {
                                    let Some(ch) = shown[start_byte..].chars().next() else {
                                        break;
                                    };
                                    cur_col_in_shown = cur_col_in_shown.saturating_sub(
                                        UnicodeWidthChar::width(ch).unwrap_or(0),
                                    );
                                    start_byte += ch.len_utf8();
                                }
                                let col_x = inner.x + (label_w + cur_col_in_shown) as u16;
                                active_cursor = Some((
                                    col_x.min(inner.x + inner.width.saturating_sub(1)),
                                    row_y,
                                ));
                                shown[start_byte..].to_string()
                            }
                        } else {
                            let col_x = inner.x + (label_w + cur_col_in_shown) as u16;
                            active_cursor = Some((
                                col_x.min(inner.x + inner.width.saturating_sub(1)),
                                row_y,
                            ));
                            shown
                        }
                    } else {
                        match values.get(&field.name) {
                            Some(serde_json::Value::String(s)) => strip_ansi_and_controls(s),
                            Some(serde_json::Value::Number(n)) => n.to_string(),
                            _ => String::new(),
                        }
                    }
                }
            };
            let raw = Line::from(trunc_to_width(&format!("{label_part}{val_str}"), row_w));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Tab/↑↓ field · Space toggle · Enter submit · Esc cancel",
            th.modal_muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "No pending elicitation",
            th.modal_muted_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if let Some((cx, cy)) = active_cursor
        && cy < inner.y + inner.height
    {
        frame.set_cursor_position((cx, cy));
    }
}

pub(super) fn render_home_dir_guard_modal(
    frame: &mut Frame,
    area: Rect,
    selected_idx: usize,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 66, 44, 48, 11);
    let inner =
        render_rounded_modal_frame(frame, modal, "Working in Home Directory (~)", th, true);
    if inner.height < 6 || inner.width < 12 {
        return;
    }
    let row_w = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for wl in wrap_words_by_width(
        "Current session is in ~ without project rules or git context. Your unsent prompt and attachments will be preserved.",
        row_w,
    ) {
        lines.push(Line::from(Span::styled(wl, th.modal_muted_style())));
    }
    lines.push(Line::from(""));

    let choices = [
        "[1] Pick a project folder — recommended",
        "[2] Switch to an existing session",
        "[3] Continue in ~ for this session",
    ];
    let mut hits = Vec::new();
    for (idx, label) in choices.iter().enumerate() {
        let is_sel = idx == selected_idx;
        let st = if is_sel {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let pfx = if is_sel {
            Span::styled("› ", th.active_bar_style())
        } else {
            Span::raw("  ")
        };
        let raw = Line::from(vec![
            pfx,
            Span::raw(trunc_to_width(label, row_w.saturating_sub(2))),
        ]);
        let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
        if lines.len() < inner.height as usize {
            hits.push((
                Rect {
                    x: inner.x,
                    y: inner.y + lines.len() as u16,
                    width: inner.width,
                    height: 1,
                },
                idx,
            ));
        }
        lines.push(padded);
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        trunc_to_width(
            "j/k move · 1-3 choose · Enter confirm · Esc edit draft",
            row_w,
        ),
        th.modal_muted_style(),
    )));
    hit_map.home_guard_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

pub(super) fn render_topics_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 60, 56, 40, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Session Topics", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let topics = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| d.full_margin.topics.as_slice())
        .unwrap_or(&[]);
    let mut lines = Vec::new();
    if topics.is_empty() {
        lines.push(Line::from(Span::styled(
            "No topics recorded",
            th.modal_muted_style(),
        )));
    } else {
        let sel = cursor_idx.min(topics.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(topics, sel, chunks[0].height as usize);
        for (off, t) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let raw = Line::from(trunc_to_width(
                &format!(
                    "{} {}",
                    if i == sel { "▸" } else { " " },
                    strip_ansi_and_controls(t)
                ),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled("Esc close", th.modal_muted_style())))
            .style(th.modal_style()),
        chunks[1],
    );
}

pub(super) fn render_used_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    cursor_idx: usize,
    item_cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 64, 60, 42, 10);
    let (cat, _cnt, _ag, _new) = canonical_used_row_summary(replica, view, cursor_idx);
    let inner = render_rounded_modal_frame(frame, modal, &format!("Used · {cat}"), th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let items = active_used_items(replica, view, cursor_idx);
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push(Line::from(Span::styled(
            "No recorded items",
            th.modal_muted_style(),
        )));
    } else {
        let sel = item_cursor_idx.min(items.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(&items, sel, chunks[0].height as usize);
        for (off, (name, path)) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let mark = if i == sel { "▸" } else { " " };
            let raw = Line::from(trunc_to_width(&format!("{mark} {name}  ({path})"), row_w));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "@ insert path · y copy path · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

pub(super) fn render_confirm_delete_modal(
    frame: &mut Frame,
    area: Rect,
    targets: &[(agy_protocol::session::SessionId, String, u64)],
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 48, 28, 36, 7);
    let inner = render_rounded_modal_frame(frame, modal, "Confirm Delete", th, true);
    let prompt = if targets.len() > 1 {
        format!("Delete {} selected sessions?", targets.len())
    } else {
        let title = targets
            .first()
            .map(|(_, t, _)| t.as_str())
            .unwrap_or("session");
        format!("Delete \"{}\"?", strip_ansi_and_controls(title))
    };
    let lines = vec![
        Line::from(""),
        Line::from(prompt),
        Line::from(""),
        Line::from(Span::styled(
            "[y] Delete   [n/Esc] Cancel",
            th.modal_muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

pub(super) fn render_rename_modal(frame: &mut Frame, area: Rect, editor: &TextEditor, th: &ThemeStyles) {
    let modal = centered_rect(area, 52, 26, 36, 6);
    let inner = render_rounded_modal_frame(frame, modal, "Rename Session", th, true);
    let (ed_lines, _, ed_cur_col) =
        editor.wrapped_lines((inner.width as usize).saturating_sub(2).max(4), 1);
    let shown = ed_lines.first().cloned().unwrap_or_default();
    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("› ", th.active_bar_style()),
            Span::raw(shown),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Enter save · Esc cancel",
            th.modal_muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if inner.height >= 2 && inner.width > 3 {
        let cx = inner.x + 2 + (ed_cur_col as u16).min(inner.width.saturating_sub(3));
        frame.set_cursor_position((cx, inner.y + 1));
    }
}

pub(super) fn render_attachment_preview_modal(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    idx: usize,
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 60, 48, 40, 9);
    let inner = render_rounded_modal_frame(frame, modal, "Attachment Preview", th, true);
    let mut lines = Vec::new();
    if let Some(att) = view.queued_attachments.get(idx) {
        lines.push(Line::from(format!("File: {}", att.filename)));
        lines.push(Line::from(format!("MIME: {}", att.mime_type)));
        lines.push(Line::from(format!(
            "Size: {} b64 bytes",
            att.base64_data.len()
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "No attachment selected",
            th.modal_muted_style(),
        )));
    }
    lines.push(Line::from(Span::styled(
        "Esc close",
        th.modal_muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

pub(super) fn render_saved_acp_sessions_modal(
    frame: &mut Frame,
    area: Rect,
    entries: &[SavedAcpSessionEntry],
    cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 56, 44, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Saved ACP Sessions", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let mut lines = Vec::new();
    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "No saved ACP sessions",
            th.modal_muted_style(),
        )));
    } else {
        let sel = cursor_idx.min(entries.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(entries, sel, chunks[0].height as usize);
        for (off, entry) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let raw = Line::from(trunc_to_width(
                &format!(
                    "{} {} ({})",
                    if i == sel { "▸" } else { " " },
                    strip_ansi_and_controls(&entry.title),
                    strip_ansi_and_controls(&entry.cwd)
                ),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter load · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;
    use agy_protocol::session::{ElicitField, ElicitationRequest};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn elicitation_modal_sanitizes_ansi_and_windows_long_active_input() {
        let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut replica = ReplicaStore::new();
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

        let area = Rect::new(0, 0, 72, 20);
        let modal = centered_rect(area, 68, 62, 44, 12);
        let inner = Rect::new(
            modal.x + 1,
            modal.y + 1,
            modal.width.saturating_sub(2),
            modal.height.saturating_sub(2),
        );

        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).unwrap();
        let values = BTreeMap::new();
        terminal
            .draw(|f| {
                render_elicitation_modal(f, area, &replica, "req-1", 0, &values, &editor, &th);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let mut full = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                full.push_str(buf[(x, y)].symbol());
            }
            full.push('\n');
        }
        assert!(!full.contains('\x1b'));
        assert!(!full.contains('\x07'));
        assert!(full.contains("Auth Title"));
        assert!(full.contains("Enter secret:"));
        assert!(full.contains("TAIL_END"));
        assert!(full.contains("< prod >"));

        let cursor = terminal.get_cursor_position().unwrap();
        assert!(cursor.x >= inner.x && cursor.x < inner.x + inner.width);
        assert!(cursor.y >= inner.y && cursor.y < inner.y + inner.height);
    }

    #[test]
    fn elicitation_modal_sanitizes_prefilled_text_field_and_bounds_cursor() {
        let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut replica = ReplicaStore::new();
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
        values.insert("f2".to_string(), serde_json::Value::String(dirty));

        let area = Rect::new(0, 0, 72, 20);
        let modal = centered_rect(area, 68, 62, 44, 12);
        let inner = Rect::new(
            modal.x + 1,
            modal.y + 1,
            modal.width.saturating_sub(2),
            modal.height.saturating_sub(2),
        );

        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|f| {
                render_elicitation_modal(f, area, &replica, "req-2", 0, &values, &editor, &th);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let mut full = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                full.push_str(buf[(x, y)].symbol());
            }
            full.push('\n');
        }
        assert!(!full.contains('\x1b'));
        assert!(!full.contains('\x07'));
        assert!(!full.contains("evil"));
        assert!(full.matches("safe_val").count() >= 2);

        let cursor = terminal.get_cursor_position().unwrap();
        assert!(cursor.x >= inner.x && cursor.x < inner.x + inner.width);
        assert!(cursor.y >= inner.y && cursor.y < inner.y + inner.height);
    }
}
