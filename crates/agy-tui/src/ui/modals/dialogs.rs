use agy_protocol::wire::{SavedAcpSessionEntry, TrashedSessionEntry};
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
use crate::theme::ThemeStyles;
use crate::ui::{
    centered_rect, render_rounded_modal_frame, slice_visible_window, trunc_to_width, truncate_chars,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::word_edit::TextEditor;

pub(super) fn render_inbox_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    selected_idx: usize,
    action_idx: usize,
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
    let row_w = chunks[0].width as usize;
    let mut all_lines = Vec::new();
    let mut focused_row = 0usize;
    for (idx, rec) in replica.toast_inbox.iter().enumerate() {
        let has_actions = !rec.resolved && !rec.actions.is_empty();
        let header_selected = idx == sel && !has_actions;
        if header_selected {
            focused_row = all_lines.len();
        }
        let st = if header_selected {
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
        let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, header_selected);
        all_lines.push(padded);

        if has_actions {
            let clamped_action = action_idx.min(rec.actions.len() - 1);
            for (a_idx, act) in rec.actions.iter().enumerate() {
                let is_focused = idx == sel && a_idx == clamped_action;
                if is_focused {
                    focused_row = all_lines.len();
                }
                let marker = if is_focused { "   ▸ " } else { "     " };
                let label = trunc_to_width(
                    &format!("{marker}{}", strip_ansi_and_controls(&act.label)),
                    row_w,
                );
                let act_st = if is_focused {
                    th.selected_style()
                } else {
                    th.modal_style()
                };
                let (act_line, _) =
                    pad_line_full_width(Line::from(label), row_w, act_st, p.no_bg, is_focused);
                all_lines.push(act_line);
            }
        }
    }
    let (_, slice) = slice_visible_window(&all_lines, focused_row, chunks[0].height as usize);
    let lines = if slice.is_empty() {
        vec![Line::from(Span::styled(
            "Inbox empty",
            th.modal_muted_style(),
        ))]
    } else {
        slice.to_vec()
    };
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "j/k move · Enter run action · Esc close",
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
        Line::from(format!("Focus left:   {} (Alt+Shift+H toggle)", km.focus_sessions_sidebar)),
        Line::from(format!("Focus right:  {} (Alt+Shift+L toggle)", km.focus_margin_sidebar)),
        Line::from(format!("Toggle /btw:  {} (Alt+1-9 tabs)", km.toggle_btw)),
        Line::from(format!("Full /btw:    {}", km.fullscreen_btw)),
        Line::from(format!("Stop task:    {} (/stop)", km.cancel_turn)),
        Line::from(format!("Revert turn:  {} (/redo) · Up /queue", km.revert_turn)),
        Line::from(""),
        Line::from(Span::styled(
            format!("Session Board ({} / --board)", km.toggle_session_board),
            th.modal_heading_style(),
        )),
        Line::from("  h/j/k/l       Move cursor · {/} prev/next repo · g/G top/bottom"),
        Line::from("  Enter / Space Open+focus chat / peek sync"),
        Line::from("  f,1 / m       Toggle [1ST] priority / Margin sidebar (Ctrl+d/u scroll)"),
        Line::from("  w / W         Edit wait DAG / clear waiting_on"),
        Line::from("  L / D / a     Mark Later / Done / Active"),
        Line::from("  p / Alt+P,P   Toggle parked / Parked-only grid"),
        Line::from("  v / z / Tab   Visual range / fold repo / toggle L-Tree"),
        Line::from("  x / X / u / d Close / close Done / undo / Move to Trash (/trash)"),
        Line::from("  / / ?         Filter sessions / Keymap help"),
        Line::from(Span::styled("Esc close", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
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

pub(super) fn render_new_chat_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    selected_idx: usize,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let raw_cwd = crate::queries::sessions::active_cwd(replica, view);
    let disp_cwd = strip_ansi_and_controls(&agy_protocol::wire::format_display_path(
        raw_cwd,
        view.home_dir.as_deref(),
    ));
    let folder_disp = if disp_cwd.is_empty() {
        "(none)".to_string()
    } else {
        disp_cwd
    };
    let footer = "1/n here · 2/o folder · 3/~ home · Esc close";
    let folder_line_w = "Folder  ".width() + folder_disp.width();
    let desired_w = folder_line_w.max(footer.width()).max(38);
    let max_avail_w = if area.width > 4 {
        area.width.saturating_sub(2)
    } else {
        area.width
    };
    let modal_w = (desired_w.min(u16::MAX as usize) as u16)
        .saturating_add(4)
        .clamp(48, 66)
        .min(max_avail_w.max(1));
    let modal_h = 9u16.min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(modal_w) / 2,
        y: area.y + area.height.saturating_sub(modal_h) / 2,
        width: modal_w,
        height: modal_h,
    };
    hit_map.new_chat_modal_rect = Some(modal);
    hit_map.new_chat_hitboxes.clear();

    let inner = render_rounded_modal_frame(frame, modal, "New Chat", th, true);
    if inner.height < 3 || inner.width < 8 {
        return;
    }

    let row_w = inner.width as usize;
    let sel = selected_idx.min(2);
    let choices = [
        ("[1] New chat here", "Enter · n"),
        ("[2] Choose folder…", "Alt+O · o"),
        ("[3] New chat in ~", "~ · 3"),
    ];
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut hits = Vec::new();

    let push_choice = |lines: &mut Vec<Line<'static>>,
                       hits: &mut Vec<(Rect, usize)>,
                       idx: usize,
                       label: &str,
                       hint: &str| {
        let is_sel = idx == sel;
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
        let raw = if row_w >= label.width() + hint.width() + 5 {
            let gap = row_w - 2 - label.width() - hint.width();
            Line::from(vec![
                pfx,
                Span::raw(label.to_string()),
                Span::raw(" ".repeat(gap)),
                Span::styled(hint.to_string(), th.modal_muted_style()),
            ])
        } else {
            Line::from(vec![
                pfx,
                Span::raw(trunc_to_width(label, row_w.saturating_sub(2))),
            ])
        };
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
    };

    let folder_line = Line::from(vec![
        Span::styled("Folder  ", th.modal_muted_style()),
        Span::styled(
            truncate_path_left(&folder_disp, row_w.saturating_sub(8)),
            th.modal_heading_style(),
        ),
    ]);

    if inner.height >= 7 {
        lines.push(folder_line);
        lines.push(Line::from(""));
        for (idx, (label, hint)) in choices.iter().enumerate() {
            push_choice(&mut lines, &mut hits, idx, label, hint);
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            truncate_chars(footer, row_w),
            th.modal_muted_style(),
        )));
    } else {
        if inner.height >= 4 {
            lines.push(folder_line);
        }
        for (idx, (label, hint)) in choices.iter().enumerate() {
            push_choice(&mut lines, &mut hits, idx, label, hint);
        }
        if lines.len() < inner.height as usize {
            lines.push(Line::from(Span::styled(
                truncate_chars(footer, row_w),
                th.modal_muted_style(),
            )));
        }
    }

    hit_map.new_chat_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn truncate_path_left(s: &str, max_w: usize) -> String {
    if s.width() <= max_w {
        return s.to_string();
    }
    if max_w == 0 {
        return String::new();
    }
    if max_w == 1 {
        return "…".to_string();
    }
    let limit = max_w - 1;
    let mut rev_chars = Vec::new();
    let mut used = 0usize;
    for ch in s.chars().rev() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > limit {
            break;
        }
        rev_chars.push(ch);
        used += cw;
    }
    rev_chars.reverse();
    let mut out = String::with_capacity(limit + 3);
    out.push('…');
    out.extend(rev_chars);
    out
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
    let footer_hint = if !matches!(cat, "shell" | "agents") {
        "@ insert path · y copy path · o open · Esc close"
    } else {
        "@ insert path · y copy path · Esc close"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer_hint, th.modal_muted_style())))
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
    let modal = centered_rect(area, 64, 30, 44, 7);
    let inner = render_rounded_modal_frame(frame, modal, "Move to Trash", th, true);
    let prompt = if targets.len() > 1 {
        format!(
            "Move {} selected sessions to trash? (kept 7 days)",
            targets.len()
        )
    } else {
        let title = targets
            .first()
            .map(|(_, t, _)| t.as_str())
            .unwrap_or("session");
        format!(
            "Move \"{}\" to trash? (kept 7 days)",
            strip_ansi_and_controls(title)
        )
    };
    let mut lines = vec![Line::from("")];
    for wl in wrap_words_by_width(&prompt, inner.width as usize) {
        lines.push(Line::from(wl));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        trunc_to_width(
            "[y/Enter] Trash · [n/Esc] Cancel",
            inner.width as usize,
        ),
        th.modal_muted_style(),
    )));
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
    let active = view.active_token_attachments();
    if let Some(&(id, att)) = active.get(idx) {
        lines.push(Line::from(format!(
            "#{id} {} ({}/{})",
            strip_ansi_and_controls(&att.filename),
            idx + 1,
            active.len()
        )));
        lines.push(Line::from(format!(
            "MIME: {}",
            strip_ansi_and_controls(&att.mime_type)
        )));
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
        "j/k switch · d/Bksp remove · Esc close",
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

fn format_trash_remaining(expires_at_ms: u64, now_ms: u64) -> String {
    let rem_ms = expires_at_ms.saturating_sub(now_ms);
    let rem_hours = rem_ms / (60 * 60 * 1000);
    if rem_hours >= 24 {
        format!("{}d", rem_hours / 24)
    } else if rem_hours >= 1 {
        format!("{rem_hours}h")
    } else {
        "<1h".to_string()
    }
}

pub(super) fn render_trash_sessions_modal(
    frame: &mut Frame,
    area: Rect,
    entries: &[TrashedSessionEntry],
    cursor_idx: usize,
    confirm_empty: bool,
    now_ms: u64,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 72, 58, 48, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Trash · Deleted Sessions (7d)", th, true);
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
            "Trash is empty (deleted sessions stay here for 7 days)",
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
            let title_clean = strip_ansi_and_controls(&entry.title);
            let title_disp = if title_clean.trim().is_empty() {
                entry.session_id.as_str()
            } else {
                title_clean.as_str()
            };
            let group = strip_ansi_and_controls(&entry.repo_group);
            let rem = format_trash_remaining(entry.expires_at_ms, now_ms);
            let raw = Line::from(trunc_to_width(
                &format!(
                    "{} {} ({group} · {rem} left)",
                    if i == sel { "▸" } else { " " },
                    title_disp,
                ),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    let footer = if confirm_empty {
        format!(
            "Empty {} trashed session(s) permanently? [y/Enter] confirm · [n/Esc] cancel",
            entries.len()
        )
    } else {
        "Enter/r restore · d delete · E empty · Esc close".to_string()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            trunc_to_width(&footer, row_w),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}
