use agy_core::details_parser::{MessageSegment, parse_details_blocks, strip_ansi_and_controls};
use agy_core::picker_state::{PickerConfigTab, clean_model_name};
use agy_core::quota::{
    format_quota_reset, primary_remaining_pct, quota_severity, render_quota_bar_10,
};
use agy_core::toast_state::MAX_VISIBLE_TOASTS;
use agy_core::types::{
    ElicitFieldKind, MessageRole, SessionPhase, SessionSummary,
    ToastRecord, ToastSeverity, ToolCallView,
};
use agy_core::word_edit::VimMode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{
    ActiveOverlay, App, DisplaySwitcherItem, FocusPane, PickerRow, RightDockMode, RightDockTabHit,
};
use crate::commands::autocomplete_composer_slash_commands;
use crate::theme::{ThemeStyles, to_ratatui_color};

const LABEL_COL: usize = 6;

pub struct WorkspaceSlots {
    pub left: Option<Rect>,
    pub left_rule: Option<Rect>,
    pub center: Rect,
    pub right_rule: Option<Rect>,
    pub right: Option<Rect>,
}

pub struct WorkspaceSlotsV6 {
    pub left: Option<Rect>,
    pub left_rule: Option<Rect>,
    pub center: Rect,
    pub right_rule: Option<Rect>,
    pub right: Option<Rect>,
    pub far_right_rule: Option<Rect>,
    pub far_right: Option<Rect>,
}

pub fn split_workspace(area: Rect, show_left: bool, show_right: bool) -> WorkspaceSlots {
    let v6 = split_workspace_v6(area, show_left, show_right, RightDockMode::Margin, false);
    WorkspaceSlots {
        left: v6.left,
        left_rule: v6.left_rule,
        center: v6.center,
        right_rule: v6.right_rule,
        right: v6.right,
    }
}

pub fn split_workspace_v6(
    area: Rect,
    show_left: bool,
    show_right: bool,
    right_mode: RightDockMode,
    leader_rail: bool,
) -> WorkspaceSlotsV6 {
    let cols = area.width as u32;
    if area.width >= 106 {
        let compact_w = ((cols * 16) / 100).clamp(22, 25) as u16;
        let effective_left = if leader_rail && show_right {
            false
        } else {
            show_left
        };
        let far_right_w = if leader_rail { compact_w } else { 0 };
        let far_rule_w = u16::from(leader_rail);
        let avail_after_far = area.width.saturating_sub(far_right_w + far_rule_w);

        let (left_w, left_rule_w, center_w, right_rule_w, right_w) =
            if show_right && right_mode == RightDockMode::Btw {
                let lw = if effective_left { compact_w } else { 0 };
                let lrw = u16::from(effective_left);
                let rem = avail_after_far.saturating_sub(lw + lrw + 1);
                let cw = rem / 2;
                let rw = rem.saturating_sub(cw);
                (lw, lrw, cw, 1, rw)
            } else {
                let both = effective_left && show_right;
                let mut lw = if effective_left {
                    if both {
                        ((cols * 23) / 100).clamp(26, 34) as u16
                    } else {
                        ((cols * 24) / 100).clamp(26, 36) as u16
                    }
                } else {
                    0
                };
                let mut rw = if show_right {
                    if both {
                        ((cols * 23) / 100).clamp(31, 36) as u16
                    } else {
                        ((cols * 26) / 100).clamp(31, 44) as u16
                    }
                } else {
                    0
                };
                let lrw = u16::from(effective_left);
                let rrw = u16::from(show_right);
                let min_center = 36u16;
                let mut used = lw + lrw + rw + rrw;
                if avail_after_far < used + min_center {
                    let mut deficit = (used + min_center).saturating_sub(avail_after_far);
                    if rw > 22 {
                        let cut = deficit.min(rw - 22);
                        rw -= cut;
                        deficit -= cut;
                    }
                    if deficit > 0 && lw > 20 {
                        let cut = deficit.min(lw - 20);
                        lw -= cut;
                    }
                    used = lw + lrw + rw + rrw;
                }
                let cw = avail_after_far.saturating_sub(used);
                (lw, lrw, cw, rrw, rw)
            };

        let mut constraints = Vec::new();
        if effective_left {
            constraints.push(Constraint::Length(left_w));
            constraints.push(Constraint::Length(left_rule_w));
        }
        constraints.push(Constraint::Length(center_w));
        if show_right {
            constraints.push(Constraint::Length(right_rule_w));
            constraints.push(Constraint::Length(right_w));
        }
        if leader_rail {
            constraints.push(Constraint::Length(far_rule_w));
            constraints.push(Constraint::Length(far_right_w));
        }
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(area);
        let mut idx = 0;
        let (left, left_rule) = if effective_left {
            let l = chunks[idx];
            let lr = chunks[idx + 1];
            idx += 2;
            (Some(l), Some(lr))
        } else {
            (None, None)
        };
        let center = chunks[idx];
        idx += 1;
        let (right_rule, right) = if show_right {
            let rr = chunks[idx];
            let r = chunks[idx + 1];
            idx += 2;
            (Some(rr), Some(r))
        } else {
            (None, None)
        };
        let (far_right_rule, far_right) = if leader_rail {
            (Some(chunks[idx]), Some(chunks[idx + 1]))
        } else {
            (None, None)
        };
        WorkspaceSlotsV6 {
            left,
            left_rule,
            center,
            right_rule,
            right,
            far_right_rule,
            far_right,
        }
    } else if area.width >= 80 && show_right {
        let right_w = ((cols * 28) / 100).clamp(28, 34) as u16;
        let right_w = right_w.min(area.width.saturating_sub(41));
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(right_w),
            ])
            .split(area);
        WorkspaceSlotsV6 {
            left: None,
            left_rule: None,
            center: chunks[0],
            right_rule: Some(chunks[1]),
            right: Some(chunks[2]),
            far_right_rule: None,
            far_right: None,
        }
    } else {
        WorkspaceSlotsV6 {
            left: None,
            left_rule: None,
            center: area,
            right_rule: None,
            right: None,
            far_right_rule: None,
            far_right: None,
        }
    }
}

fn inner_h_margin(area: Rect) -> Rect {
    if area.width > 4 {
        Rect {
            x: area.x + 1,
            y: area.y,
            width: area.width - 2,
            height: area.height,
        }
    } else {
        area
    }
}

fn trunc_to_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > max_w {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}

fn slice_visible_window<T>(items: &[T], selected_idx: usize, viewport_h: usize) -> (usize, &[T]) {
    if items.is_empty() || viewport_h == 0 {
        return (0, &[]);
    }
    let sel = selected_idx.min(items.len() - 1);
    let max_start = items.len().saturating_sub(viewport_h);
    let start = if sel >= viewport_h {
        (sel + 1 - viewport_h).min(max_start)
    } else {
        0
    };
    let end = (start + viewport_h).min(items.len());
    (start, &items[start..end])
}

fn render_rounded_modal_frame(
    frame: &mut Frame,
    modal: Rect,
    title: &str,
    th: &ThemeStyles,
    focused: bool,
) -> Rect {
    frame.render_widget(Clear, modal);
    if modal.width < 4 || modal.height < 3 {
        frame.render_widget(Paragraph::new("").style(th.modal_style()), modal);
        return modal;
    }
    let inner_w = modal.width.saturating_sub(2) as usize;
    let bstyle = th.border_style(focused, true);
    let mstyle = th.modal_style();
    let title_disp = if title.is_empty() {
        String::new()
    } else {
        format!(" {} ", trunc_to_width(title, inner_w.saturating_sub(3)))
    };
    let title_w = title_disp.width();
    let top_dashes = inner_w.saturating_sub(1 + title_w);
    let mut top_spans = vec![Span::styled("╭─", bstyle)];
    if !title_disp.is_empty() {
        top_spans.push(Span::styled(title_disp, th.modal_heading_style()));
    }
    top_spans.push(Span::styled("─".repeat(top_dashes), bstyle));
    top_spans.push(Span::styled("╮", bstyle));

    let mut frame_lines = Vec::with_capacity(modal.height as usize);
    frame_lines.push(Line::from(top_spans));
    let mid_fill = " ".repeat(inner_w);
    for _ in 1..modal.height.saturating_sub(1) {
        frame_lines.push(Line::from(vec![
            Span::styled("│", bstyle),
            Span::styled(mid_fill.clone(), mstyle),
            Span::styled("│", bstyle),
        ]));
    }
    frame_lines.push(Line::from(vec![
        Span::styled("╰", bstyle),
        Span::styled("─".repeat(inner_w), bstyle),
        Span::styled("╯", bstyle),
    ]));
    frame.render_widget(Paragraph::new(frame_lines).style(mstyle), modal);

    let pad = if modal.width >= 6 { 2 } else { 1 };
    Rect {
        x: modal.x + pad,
        y: modal.y + 1,
        width: modal.width.saturating_sub(pad * 2),
        height: modal.height.saturating_sub(2),
    }
}

fn render_modal_divider(frame: &mut Frame, modal: Rect, y: u16, th: &ThemeStyles) {
    if modal.width < 2 || y <= modal.y || y >= modal.y + modal.height.saturating_sub(1) {
        return;
    }
    let bstyle = th.border_style(false, true);
    let dstyle = th.divider_style(true);
    let line = Line::from(vec![
        Span::styled("├", bstyle),
        Span::styled("─".repeat(modal.width.saturating_sub(2) as usize), dstyle),
        Span::styled("┤", bstyle),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(th.modal_style()),
        Rect {
            x: modal.x,
            y,
            width: modal.width,
            height: 1,
        },
    );
}

fn line_plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|sp| sp.content.as_ref()).collect()
}

fn render_vertical_rule(frame: &mut Frame, area: Rect, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines: Vec<Line> = (0..area.height).map(|_| Line::from("│")).collect();
    frame.render_widget(Paragraph::new(lines).style(style), area);
}

fn render_horizontal_rule(frame: &mut Frame, area: Rect, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rule = "─".repeat(area.width as usize);
    frame.render_widget(Paragraph::new(rule).style(style), area);
}

fn format_elapsed(started_ms: Option<u64>, now_ms: u64) -> String {
    let Some(st) = started_ms else {
        return "0s".to_string();
    };
    let secs = now_ms.saturating_sub(st) / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_hhmm(now_ms: u64) -> String {
    let total_mins = (now_ms / 60_000) % (24 * 60);
    format!("{:02}:{:02}", total_mins / 60, total_mins % 60)
}

fn wrap_display_width(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let w = width.max(4);
    let max_l = max_lines.max(1);
    let mut out = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push(String::new());
            if out.len() >= max_l {
                return out;
            }
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in raw.split_inclusive(' ') {
            let ww = word.width();
            if cur_w > 0 && cur_w + ww > w {
                out.push(cur.trim_end().to_string());
                if out.len() >= max_l {
                    return out;
                }
                cur = String::new();
                cur_w = 0;
            }
            if ww <= w {
                cur.push_str(word);
                cur_w += ww;
            } else {
                for ch in word.chars() {
                    let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if cur_w > 0 && cur_w + cw > w {
                        out.push(cur);
                        if out.len() >= max_l {
                            return out;
                        }
                        cur = String::new();
                        cur_w = 0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
            }
        }
        if !cur.is_empty() || out.is_empty() {
            out.push(cur.trim_end().to_string());
            if out.len() >= max_l {
                return out;
            }
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn wrap_styled_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Line<'static>> {
    let w = width.max(4);
    let mut lines = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;

    for sp in spans {
        let style = sp.style;
        let text = sp.content.into_owned();
        let mut buf = String::new();
        for ch in text.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if cur_w > 0 && cur_w + cw > w {
                if !buf.is_empty() {
                    cur_spans.push(Span::styled(std::mem::take(&mut buf), style));
                }
                lines.push(Line::from(std::mem::take(&mut cur_spans)));
                cur_w = 0;
            }
            buf.push(ch);
            cur_w += cw;
        }
        if !buf.is_empty() {
            cur_spans.push(Span::styled(buf, style));
        }
    }
    if !cur_spans.is_empty() || lines.is_empty() {
        lines.push(Line::from(cur_spans));
    }
    lines
}

fn parse_inline_md(text: &str, base: Style, th: &ThemeStyles) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next_code = rest.find('`');
        let next_bold = rest.find("**");
        if let Some(ci) = next_code
            && next_bold.is_none_or(|b| ci < b)
        {
            if ci > 0 {
                out.push(Span::styled(rest[..ci].to_string(), base));
            }
            let after = &rest[ci + 1..];
            if let Some(end) = after.find('`') {
                out.push(Span::styled(after[..end].to_string(), th.inline_code_style()));
                rest = &after[end + 1..];
            } else {
                out.push(Span::styled(rest[ci..].to_string(), base));
                break;
            }
        } else if let Some(bi) = next_bold {
            if bi > 0 {
                out.push(Span::styled(rest[..bi].to_string(), base));
            }
            let after = &rest[bi + 2..];
            if let Some(end) = after.find("**") {
                out.push(Span::styled(after[..end].to_string(), th.heading_style()));
                rest = &after[end + 2..];
            } else {
                out.push(Span::styled(rest[bi..].to_string(), base));
                break;
            }
        } else {
            out.push(Span::styled(rest.to_string(), base));
            break;
        }
    }
    out
}

pub fn render(frame: &mut Frame, app: &App, now_ms: u64) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let th = &app.theme;
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects = [Rect::default(); 3];
        cache.pane_lines = [Vec::new(), Vec::new(), Vec::new()];
        cache.code_copy_hitboxes.clear();
        cache.scroll_pill_rect = None;
        cache.details_hitboxes.clear();
        cache.left_card_hitboxes.clear();
        cache.dock_tab_hitboxes.clear();
    }

    frame.render_widget(Paragraph::new("").style(th.canvas_style()), area);

    let leader_rail_visible =
        (app.overlay == ActiveOverlay::Leader || app.leader_pinned) && area.width >= 106 && !app.fullscreen_btw;

    if app.fullscreen_btw {
        render_fullscreen_btw(frame, area, app, now_ms);
    } else {
        let slots = split_workspace_v6(
            area,
            app.show_left_sidebar,
            app.show_right_dock,
            app.right_dock_mode,
            leader_rail_visible,
        );
        if let Some(left) = slots.left {
            render_left_sessions(frame, left, app, now_ms);
        }
        if let Some(lr) = slots.left_rule {
            render_vertical_rule(frame, lr, th.rule_style(app.focus == FocusPane::LeftSessions));
        }
        if let Some(rr) = slots.right_rule {
            render_vertical_rule(frame, rr, th.rule_style(app.focus == FocusPane::RightDock));
        }
        if let Some(right) = slots.right {
            render_right_dock(frame, right, app, now_ms);
            render_center_chat(frame, slots.center, app, now_ms, false);
        } else {
            let inline_quota = app.show_right_dock && area.height >= 16;
            render_center_chat(frame, slots.center, app, now_ms, inline_quota);
        }
        if let Some(frr) = slots.far_right_rule {
            render_vertical_rule(frame, frr, th.rule_style(false));
        }
        if let Some(fr) = slots.far_right {
            render_far_right_leader_rail(frame, fr, app);
        }
    }

    if app.drag_selection.active {
        apply_drag_highlight(frame, &app.drag_selection);
    }

    match app.overlay {
        ActiveOverlay::None => {}
        ActiveOverlay::Leader => {
            if !leader_rail_visible {
                render_leader_overlay(frame, area, app);
            }
        }
        ActiveOverlay::SessionSwitcher => render_switcher_modal(frame, area, app, now_ms),
        ActiveOverlay::ModelPicker => render_model_picker_modal(frame, area, app, now_ms),
        ActiveOverlay::ToastInbox => render_inbox_overlay(frame, area, app),
        ActiveOverlay::KeymapHelp => render_keymap_help_modal(frame, area, app),
        ActiveOverlay::ElicitationModal => render_elicitation_modal(frame, area, app),
        ActiveOverlay::TopicsModal => render_topics_modal(frame, area, app),
        ActiveOverlay::UsedModal => render_used_modal(frame, area, app),
        ActiveOverlay::ConfirmDeleteSession => render_confirm_delete_modal(frame, area, app),
        ActiveOverlay::RenameModal => render_rename_modal(frame, area, app),
        ActiveOverlay::AttachmentPreview => render_attachment_preview_modal(frame, area, app),
        ActiveOverlay::SavedAcpSessions => render_saved_acp_sessions_modal(frame, area, app),
    }
}

fn apply_drag_highlight(frame: &mut Frame, sel: &crate::terminal_io::PaneDragSelection) {
    let buf = frame.buffer_mut();
    let max_x = sel.bounds.x.saturating_add(sel.bounds.width).min(buf.area.width);
    let max_y = sel.bounds.y.saturating_add(sel.bounds.height).min(buf.area.height);
    for y in sel.bounds.y..max_y {
        for x in sel.bounds.x..max_x {
            if sel.contains_cell(x, y) {
                buf[(x, y)].modifier.insert(Modifier::REVERSED);
            }
        }
    }
}

fn toast_surface_style(th: &ThemeStyles, fg: Color) -> Style {
    let s = Style::default().fg(fg);
    if th.palette.no_bg {
        s.add_modifier(Modifier::REVERSED)
    } else {
        s.bg(to_ratatui_color(th.palette.toast_bg))
    }
}

fn phase_badge(th: &ThemeStyles, s: &SessionSummary, now_ms: u64) -> Span<'static> {
    let p = &th.palette;
    match s.phase {
        SessionPhase::Idle if s.unread_done => Span::styled(
            "✓ done",
            Style::default()
                .fg(to_ratatui_color(p.alert_green))
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::Idle => Span::styled("· idle", th.muted_style()),
        SessionPhase::Working => Span::styled(
            format!("{} {}", App::spinner_frame(now_ms), format_elapsed(s.started_work_at_ms, now_ms)),
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::WaitingInput => Span::styled(
            "◆ input",
            Style::default()
                .fg(to_ratatui_color(p.accent_secondary))
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::Aborted => {
            Span::styled("× aborted", Style::default().fg(to_ratatui_color(p.alert_red)))
        }
        SessionPhase::Failed => {
            Span::styled("! failed", Style::default().fg(to_ratatui_color(p.alert_red)))
        }
    }
}

fn visual_selected_set(app: &App, visible: &[&SessionSummary]) -> std::collections::BTreeSet<usize> {
    let mut set = std::collections::BTreeSet::new();
    let Some(anchor_key) = app.visual_select.anchor_key() else {
        return set;
    };
    let Some(anchor_idx) = visible.iter().position(|s| s.id == anchor_key) else {
        return set;
    };
    let cur = app.left_cursor_idx.min(visible.len().saturating_sub(1));
    let (lo, hi) = if anchor_idx <= cur {
        (anchor_idx, cur)
    } else {
        (cur, anchor_idx)
    };
    for i in lo..=hi {
        set.insert(i);
    }
    set
}

fn render_left_sessions(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let show_keys = app.shortcuts_visible();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)])
        .split(area);

    let hdr_inner = inner_h_margin(chunks[0]);
    let mut hdr_spans = vec![Span::styled("Sessions", th.heading_style())];
    if show_keys {
        hdr_spans.push(Span::styled(" · Alt+S", th.muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(hdr_spans)).style(th.canvas_style()), hdr_inner);
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let body_inner = inner_h_margin(chunks[2]);
    if body_inner.height == 0 || body_inner.width == 0 {
        return;
    }

    let visible: Vec<&SessionSummary> = app.sessions.iter().filter(|s| !s.archived).collect();
    let vis_sel = visual_selected_set(app, &visible);
    let left_focused = app.focus == FocusPane::LeftSessions;
    let mut last_repo = String::new();
    let mut rows: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut cursor_row_start = 0usize;
    let mut cursor_row_end = 0usize;
    let inner_w = body_inner.width as usize;
    let spacer = visible.len() * 3 < body_inner.height as usize;

    for (idx, s) in visible.iter().enumerate() {
        let repo_clean = strip_ansi_and_controls(&s.repo_group);
        if repo_clean != last_repo {
            last_repo = repo_clean.clone();
            rows.push((
                Line::from(Span::styled(format!("▾ {repo_clean}"), th.repo_header_style())),
                None,
            ));
        }
        let row_start = rows.len();
        let is_active = app.active_session_id.as_deref() == Some(s.id.as_str());
        let is_cursor = left_focused && idx == app.left_cursor_idx;
        let is_vis = vis_sel.contains(&idx);
        let bar = if is_active || is_cursor {
            Span::styled("▌", th.active_bar_style())
        } else {
            Span::raw(" ")
        };
        let row_style = if is_cursor || is_vis {
            th.selected_style()
        } else if is_active {
            th.active_card_style()
        } else if s.phase == SessionPhase::WaitingInput {
            th.card_tint_style(Some(ToastSeverity::Warning))
        } else if s.phase == SessionPhase::Failed {
            th.card_tint_style(Some(ToastSeverity::Error))
        } else if s.phase == SessionPhase::Idle && s.unread_done {
            th.card_tint_style(Some(ToastSeverity::Success))
        } else {
            th.canvas_style()
        };
        let indent = if s.parent_id.is_some() { "└ " } else { "" };
        let prefix_w = 2 + s.slot_number.to_string().len() + 1 + indent.width();
        let title_budget = inner_w.saturating_sub(prefix_w).max(4);
        let title_clean = strip_ansi_and_controls(&s.title);
        let wrapped = wrap_display_width(&title_clean, title_budget, 2);
        rows.push((
            Line::from(vec![
                bar.clone(),
                Span::styled(format!("#{} ", s.slot_number), th.muted_style()),
                Span::raw(format!("{indent}{}", wrapped[0])),
            ])
            .style(row_style),
            Some(idx),
        ));
        if let Some(second) = wrapped.get(1) {
            rows.push((
                Line::from(vec![bar.clone(), Span::raw(format!("  {second}"))]).style(row_style),
                Some(idx),
            ));
        }
        let mut meta_spans = vec![bar.clone(), Span::raw(" "), phase_badge(th, s, now_ms)];
        if !s.bg_tasks.is_empty() {
            meta_spans.push(Span::styled(
                format!(" · {} bg", s.bg_tasks.len()),
                Style::default().fg(to_ratatui_color(p.accent_tertiary)),
            ));
        }
        rows.push((Line::from(meta_spans).style(row_style), Some(idx)));
        if let Some(ref step) = s.busy_step
            && !step.trim().is_empty()
        {
            let step_clean = strip_ansi_and_controls(step.trim());
            let short = trunc_to_width(&step_clean, inner_w.saturating_sub(4));
            rows.push((
                Line::from(vec![bar, Span::styled(format!(" ▸ {short}"), th.muted_style())])
                    .style(row_style),
                Some(idx),
            ));
        }
        if idx == app.left_cursor_idx {
            cursor_row_start = row_start;
            cursor_row_end = rows.len();
        }
        if spacer {
            rows.push((Line::from(""), None));
        }
    }

    let view_h = body_inner.height as usize;
    let max_scroll = rows.len().saturating_sub(view_h);
    let mut scroll = app.left_scroll.min(max_scroll);
    if cursor_row_start < scroll {
        scroll = cursor_row_start;
    } else if cursor_row_end > scroll + view_h {
        scroll = cursor_row_end.saturating_sub(view_h);
    }
    let end = (scroll + view_h).min(rows.len());
    let mut out_lines = Vec::with_capacity(end.saturating_sub(scroll));
    let mut plain = Vec::with_capacity(end.saturating_sub(scroll));
    let mut hitboxes = Vec::new();
    for (rel_y, (line, sess_idx)) in rows[scroll..end].iter().enumerate() {
        plain.push(line_plain_text(line));
        if let Some(si) = sess_idx {
            hitboxes.push((
                Rect {
                    x: body_inner.x,
                    y: body_inner.y + rel_y as u16,
                    width: body_inner.width,
                    height: 1,
                },
                *si,
            ));
        }
        out_lines.push(line.clone());
    }
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects[0] = body_inner;
        cache.pane_lines[0] = plain;
        cache.left_card_hitboxes = hitboxes;
    }
    frame.render_widget(Paragraph::new(out_lines).style(th.canvas_style()), body_inner);
}

fn tool_call_line(th: &ThemeStyles, tc: &ToolCallView) -> Line<'static> {
    let p = &th.palette;
    let is_running = tc.status == "running" || tc.status == "pending" || tc.status == "in_progress";
    let is_err = tc.status == "failed" || tc.status == "error";
    let (icon, icon_color) = if is_err {
        ("✗", to_ratatui_color(p.alert_red))
    } else if is_running {
        ("▸", to_ratatui_color(p.accent_primary))
    } else {
        ("✓", to_ratatui_color(p.alert_green))
    };
    let verb = if is_running {
        if tc.verb_active.is_empty() { "Running" } else { &tc.verb_active }
    } else if tc.verb_done.is_empty() {
        "Ran"
    } else {
        &tc.verb_done
    };
    let badge = if tc.badge_glyph.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tc.badge_glyph)
    };
    let lr = tc.line_range.as_deref().map(|r| format!("#{r}")).unwrap_or_default();
    let mut spans = vec![
        Span::styled(format!(" {icon} "), Style::default().fg(icon_color)),
        Span::styled(verb.to_string(), th.heading_style()),
        Span::styled(badge, Style::default().fg(to_ratatui_color(p.accent_secondary))),
        Span::raw(format!(" {}{lr}", tc.target)),
    ];
    if tc.added > 0 {
        spans.push(Span::styled(format!(" +{}", tc.added), Style::default().fg(to_ratatui_color(p.alert_green))));
    }
    if tc.removed > 0 {
        spans.push(Span::styled(format!(" -{}", tc.removed), Style::default().fg(to_ratatui_color(p.alert_red))));
    }
    Line::from(spans)
}

#[derive(Clone)]
struct RenderedTranscriptRow {
    line: Line<'static>,
    copy_code_payload: Option<String>,
    details_toggle: Option<(String, bool)>,
}

struct ProseBlockStyle<'a> {
    prefix: &'a str,
    prefix_style: Style,
    body_style: Style,
}

fn push_prose_with_fences(
    out: &mut Vec<RenderedTranscriptRow>,
    prose: &str,
    blk: ProseBlockStyle<'_>,
    th: &ThemeStyles,
    max_w: usize,
    is_first_block: &mut bool,
) {
    let ProseBlockStyle {
        prefix,
        prefix_style,
        body_style,
    } = blk;
    let p = &th.palette;
    let code_style = th.code_block_style();
    let mut in_fence = false;
    let mut fence_buf: Vec<String> = Vec::new();
    let mut fence_header_idx: Option<usize> = None;
    let box_inner_w = max_w.saturating_sub(6).max(12);

    for raw in prose.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            if !in_fence {
                in_fence = true;
                let fence_lang = trimmed.trim_start_matches('`').trim();
                fence_buf.clear();
                let label = if fence_lang.is_empty() { "code" } else { fence_lang };
                let head = format!("╭─ {label} ");
                let copy_txt = "[copy]";
                let dashes = box_inner_w.saturating_sub(head.width() + copy_txt.width() + 2);
                fence_header_idx = Some(out.len());
                out.push(RenderedTranscriptRow {
                    line: Line::from(vec![
                        Span::styled(format!("  {head}"), code_style),
                        Span::styled("─".repeat(dashes), code_style),
                        Span::styled(" ", code_style),
                        Span::styled(
                            copy_txt,
                            Style::default()
                                .fg(to_ratatui_color(p.accent_primary))
                                .bg(code_style.bg.unwrap_or(Color::Reset))
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" ─╮", code_style),
                    ]),
                    copy_code_payload: None,
                    details_toggle: None,
                });
            } else {
                in_fence = false;
                if let Some(hidx) = fence_header_idx.take() {
                    out[hidx].copy_code_payload = Some(fence_buf.join("\n"));
                }
                let bot_dashes = box_inner_w.saturating_sub(1);
                out.push(RenderedTranscriptRow {
                    line: Line::from(Span::styled(format!("  ╰{}╯", "─".repeat(bot_dashes)), code_style)),
                    copy_code_payload: None,
                    details_toggle: None,
                });
            }
            continue;
        }
        if in_fence {
            fence_buf.push(raw.to_string());
            let clean = strip_ansi_and_controls(raw);
            let content_w = box_inner_w.saturating_sub(3);
            let clipped = trunc_to_width(&clean, content_w);
            let pad = content_w.saturating_sub(clipped.width());
            out.push(RenderedTranscriptRow {
                line: Line::from(vec![
                    Span::styled("  │ ", code_style),
                    Span::styled(format!("{clipped}{}", " ".repeat(pad)), code_style),
                    Span::styled(" │", code_style),
                ]),
                copy_code_payload: None,
                details_toggle: None,
            });
            continue;
        }

        let clean = strip_ansi_and_controls(raw);
        let lead_str = if *is_first_block {
            *is_first_block = false;
            prefix.to_string()
        } else {
            " ".repeat(prefix.width())
        };
        let mut spans = vec![Span::styled(lead_str.clone(), prefix_style)];
        spans.extend(parse_inline_md(&clean, body_style, th));
        for wrapped in wrap_styled_spans(spans, max_w) {
            out.push(RenderedTranscriptRow {
                line: wrapped.style(body_style),
                copy_code_payload: None,
                details_toggle: None,
            });
        }
    }
    if in_fence && let Some(hidx) = fence_header_idx.take() {
        out[hidx].copy_code_payload = Some(fence_buf.join("\n"));
    }
}

fn render_editor_lines_with_visual(
    editor: &agy_core::word_edit::TextEditor,
    wrap_w: usize,
    max_lines: usize,
    lead_first: &'static str,
    lead_rest: &'static str,
    placeholder: &'static str,
    th: &ThemeStyles,
) -> (Vec<Line<'static>>, usize, usize) {
    let w = wrap_w.max(4);
    let max_rows = max_lines.max(1);
    if editor.is_empty() {
        return (
            vec![Line::from(vec![
                Span::styled(lead_first, th.active_bar_style()),
                Span::styled(placeholder, th.muted_style()),
            ])],
            0,
            0,
        );
    }
    let vis_range = editor.visual_byte_range();
    let cur = agy_core::word_edit::clamp_char_boundary(&editor.text, editor.cursor);
    let mut chunks_meta: Vec<(usize, String)> = Vec::new();
    let mut cur_row = 0usize;
    let mut cur_col = 0usize;
    let mut line_start = 0usize;

    loop {
        let line_end = editor.text[line_start..]
            .find('\n')
            .map(|off| line_start + off)
            .unwrap_or(editor.text.len());
        let line_slice = &editor.text[line_start..line_end];
        let cursor_in_line = cur >= line_start && cur <= line_end;
        let cursor_disp_col = if cursor_in_line {
            editor.text[line_start..cur].width()
        } else {
            0
        };
        if line_slice.is_empty() {
            if cursor_in_line {
                cur_row = chunks_meta.len();
                cur_col = 0;
            }
            chunks_meta.push((line_start, String::new()));
        } else {
            let mut col_consumed = 0usize;
            let mut chars = line_slice.char_indices().peekable();
            let mut placed_cursor = false;
            while let Some(&(first_off, _)) = chars.peek() {
                let chunk_byte_start = line_start + first_off;
                let mut chunk = String::new();
                let mut chunk_width = 0usize;
                while let Some(&(_, ch)) = chars.peek() {
                    let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    if chunk_width > 0 && chunk_width + ch_w > w {
                        break;
                    }
                    chars.next();
                    chunk.push(ch);
                    chunk_width += ch_w;
                }
                if cursor_in_line && !placed_cursor {
                    let rel = cursor_disp_col.saturating_sub(col_consumed);
                    let is_last_chunk = chars.peek().is_none();
                    if rel < chunk_width || (rel == chunk_width && is_last_chunk) {
                        cur_row = chunks_meta.len();
                        cur_col = rel;
                        placed_cursor = true;
                    }
                }
                chunks_meta.push((chunk_byte_start, chunk));
                col_consumed += chunk_width;
            }
            if cursor_in_line && !placed_cursor {
                cur_row = chunks_meta.len().saturating_sub(1);
                cur_col = chunks_meta.last().map(|(_, l)| l.width()).unwrap_or(0);
            }
        }
        if line_end == editor.text.len() {
            break;
        }
        line_start = line_end + 1;
    }

    let scroll_start = if cur_row >= max_rows {
        cur_row + 1 - max_rows
    } else {
        0
    };
    let scroll_end = (scroll_start + max_rows).min(chunks_meta.len());
    let mut out = Vec::with_capacity(scroll_end.saturating_sub(scroll_start));
    for (i, (byte_base, text)) in chunks_meta[scroll_start..scroll_end].iter().enumerate() {
        let lead = if i == 0 { lead_first } else { lead_rest };
        let mut spans = vec![Span::styled(lead, th.active_bar_style())];
        if let Some((v_lo, v_hi)) = vis_range
            && v_lo < v_hi
        {
            if text.is_empty() && *byte_base >= v_lo && *byte_base < v_hi {
                spans.push(Span::styled(" ", th.selected_style()));
            } else {
                let mut normal_buf = String::new();
                let mut sel_buf = String::new();
                for (off, ch) in text.char_indices() {
                    let abs = *byte_base + off;
                    let in_sel = abs >= v_lo && abs < v_hi;
                    if in_sel {
                        if !normal_buf.is_empty() {
                            spans.push(Span::raw(std::mem::take(&mut normal_buf)));
                        }
                        sel_buf.push(ch);
                    } else {
                        if !sel_buf.is_empty() {
                            spans.push(Span::styled(std::mem::take(&mut sel_buf), th.selected_style()));
                        }
                        normal_buf.push(ch);
                    }
                }
                if !normal_buf.is_empty() {
                    spans.push(Span::raw(normal_buf));
                }
                if !sel_buf.is_empty() {
                    spans.push(Span::styled(sel_buf, th.selected_style()));
                }
            }
        } else {
            spans.push(Span::raw(text.clone()));
        }
        out.push(Line::from(spans));
    }
    (out, cur_row - scroll_start, cur_col)
}

fn render_center_chat(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    now_ms: u64,
    include_inline_quota_footer: bool,
) {
    if area.height < 6 || area.width < 4 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let show_keys = app.shortcuts_visible();
    let short_mode = area.height < 14;

    let slash_hints = if app.focus == FocusPane::CenterComposer
        && app.editor.vim_mode() == VimMode::Insert
    {
        let trimmed = app.composer.trim_start();
        if trimmed.starts_with('/')
            && !trimmed.contains(char::is_whitespace)
            && !trimmed[1..].contains('/')
        {
            autocomplete_composer_slash_commands(trimmed, &app.available_commands)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let status_chips_h = u16::from(
        app.status_banner.is_some()
            || !app.queued_attachments.is_empty()
            || !slash_hints.is_empty()
            || app
                .active_summary()
                .is_some_and(|s| !s.queued_prompts.is_empty() || s.gw_status.is_some()),
    );
    let max_editor_lines = if short_mode { 2usize } else { 4usize };
    let inner_w = inner_h_margin(area).width as usize;
    let (comp_lines, ed_cur_row, ed_cur_col) = render_editor_lines_with_visual(
        &app.editor,
        inner_w.saturating_sub(3).max(6),
        max_editor_lines,
        "› ",
        "  ",
        "Ask agy or type /btw …",
        th,
    );
    let composer_h = (comp_lines.len() as u16).clamp(1, max_editor_lines as u16);
    let statusline_h = if short_mode { 1u16 } else { 2u16 };
    let inline_quota_h = if include_inline_quota_footer { 4u16 } else { 0u16 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(status_chips_h),
            Constraint::Length(composer_h),
            Constraint::Length(1),
            Constraint::Length(statusline_h),
            Constraint::Length(inline_quota_h),
        ])
        .split(area);

    let header_inner = inner_h_margin(chunks[0]);
    let header_line = if let Some(s) = app.active_summary() {
        let total_w = header_inner.width as usize;
        let title_clean = strip_ansi_and_controls(&s.title);
        let branch = strip_ansi_and_controls(s.git.branch.as_deref().unwrap_or("main"));
        let model_name = strip_ansi_and_controls(&s.model_name);
        let lock_tag = if s.model_locked_by.is_some() { " [LOCK]" } else { "" };
        let queue_tag = s
            .queued_switch
            .as_ref()
            .map(|q| format!(" -> next:{}", strip_ansi_and_controls(&q.model_id)))
            .unwrap_or_default();
        let badge = phase_badge(th, s, now_ms);
        let badge_w = badge.content.width();
        let slot_prefix = format!("#{} ", s.slot_number);
        let tail = format!("{lock_tag} ({}){queue_tag}", s.effective_effort.as_str());
        let rem_for_var =
            total_w.saturating_sub(slot_prefix.width() + 1 + badge_w + tail.width());
        let max_title = ((rem_for_var * 2) / 5).max(rem_for_var.min(8));
        let title_trunc = trunc_to_width(&title_clean, max_title);
        let title_part = format!("{slot_prefix}{title_trunc} ");
        let after_badge = total_w.saturating_sub(title_part.width() + badge_w);
        let tail_fit = trunc_to_width(&tail, after_badge);
        let mid_budget = after_badge.saturating_sub(tail_fit.width());
        let mid_full = format!(" · {branch} · {model_name}");
        let mid = if mid_full.width() <= mid_budget {
            mid_full
        } else if mid_budget >= 8 {
            let avail = mid_budget - 6;
            let b_t = trunc_to_width(&branch, (avail / 2).max(1));
            let m_t = trunc_to_width(&model_name, avail.saturating_sub(b_t.width()).max(1));
            format!(" · {b_t} · {m_t}")
        } else {
            String::new()
        };
        Line::from(vec![
            Span::styled(title_part, th.heading_style()),
            badge,
            Span::styled(format!("{mid}{tail_fit}"), th.muted_style()),
        ])
    } else if show_keys {
        Line::from(Span::styled("No active session · Alt+N", th.muted_style()))
    } else {
        Line::from(Span::styled("No active session", th.muted_style()))
    };
    frame.render_widget(Paragraph::new(header_line).style(th.canvas_style()), header_inner);
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let transcript_rect = inner_h_margin(chunks[2]);
    let t_w = transcript_rect.width as usize;
    let mut rows: Vec<RenderedTranscriptRow> = Vec::new();
    let mut last_detail: Option<(String, bool)> = None;

    for (msg_idx, m) in app.active_messages().iter().enumerate() {
        let (prefix, pstyle, bstyle) = match m.role {
            MessageRole::User => ("you › ", th.user_msg_style().add_modifier(Modifier::BOLD), th.user_msg_style()),
            MessageRole::Assistant => (
                "agy › ",
                Style::default().fg(to_ratatui_color(p.accent_secondary)).add_modifier(Modifier::BOLD),
                th.canvas_style(),
            ),
            MessageRole::Tool => ("tool › ", th.muted_style(), th.canvas_style()),
            MessageRole::System => ("sys › ", th.muted_style(), th.canvas_style()),
        };
        if let Some(ref thought) = m.thought && !thought.trim().is_empty() {
            let first = strip_ansi_and_controls(thought.lines().next().unwrap_or(""));
            for wl in wrap_styled_spans(vec![Span::styled(format!(" ∴ {first}"), th.muted_style())], t_w) {
                rows.push(RenderedTranscriptRow {
                    line: wl,
                    copy_code_payload: None,
                    details_toggle: None,
                });
            }
        }
        for tc in &m.tool_calls {
            rows.push(RenderedTranscriptRow {
                line: tool_call_line(th, tc),
                copy_code_payload: None,
                details_toggle: None,
            });
        }
        let mut first_block = true;
        let segments = parse_details_blocks(&m.text);
        if segments.is_empty() {
            rows.push(RenderedTranscriptRow {
                line: Line::from(vec![
                    Span::styled(prefix, pstyle),
                    Span::styled("…", th.muted_style()),
                ])
                .style(bstyle),
                copy_code_payload: None,
                details_toggle: None,
            });
        } else {
            for (seg_idx, seg) in segments.into_iter().enumerate() {
                match seg {
                    MessageSegment::Prose(text) => {
                        push_prose_with_fences(&mut rows, &text, ProseBlockStyle { prefix, prefix_style: pstyle, body_style: bstyle }, th, t_w, &mut first_block);
                    }
                    MessageSegment::Details {
                        summary,
                        body,
                        default_open,
                        ..
                    } => {
                        let summary = strip_ansi_and_controls(&summary);
                        let key = format!("{msg_idx}:{seg_idx}:{summary}");
                        let expanded = app.is_detail_open(&key, default_open);
                        last_detail = Some((key.clone(), default_open));
                        let arrow = if expanded { "▾" } else { "▸" };
                        rows.push(RenderedTranscriptRow {
                            line: Line::from(Span::styled(
                                format!("  {arrow} {summary}"),
                                Style::default()
                                    .fg(to_ratatui_color(p.accent_secondary))
                                    .add_modifier(Modifier::BOLD),
                            )),
                            copy_code_payload: None,
                            details_toggle: Some((key, default_open)),
                        });
                        first_block = false;
                        if expanded {
                            for bl in body.lines() {
                                let clean = strip_ansi_and_controls(bl);
                                for wl in wrap_styled_spans(vec![Span::styled(format!("    {clean}"), th.muted_style())], t_w) {
                                    rows.push(RenderedTranscriptRow {
                                        line: wl,
                                        copy_code_payload: None,
                                        details_toggle: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    *app.last_detail_key.borrow_mut() = last_detail;

    let visible_h = transcript_rect.height as usize;
    let total_lines = rows.len();
    let max_offset = total_lines.saturating_sub(visible_h);
    let clamped_offset = app.scroll_offset_from_bottom.min(max_offset);
    let start_line = total_lines.saturating_sub(visible_h).saturating_sub(clamped_offset);
    let end_line = (start_line + visible_h).min(total_lines);

    let mut slice_lines = Vec::with_capacity(end_line.saturating_sub(start_line));
    let mut copy_hitboxes = Vec::new();
    let mut details_hitboxes = Vec::new();
    let mut plain_lines = Vec::with_capacity(end_line.saturating_sub(start_line));

    for (rel_y, row) in rows[start_line..end_line].iter().enumerate() {
        let plain = line_plain_text(&row.line);
        if let Some(ref payload) = row.copy_code_payload
            && let Some(byte_pos) = plain.find("[copy]")
        {
            let col_off = plain[..byte_pos].width() as u16;
            if col_off < transcript_rect.width {
                copy_hitboxes.push((
                    Rect {
                        x: transcript_rect.x + col_off,
                        y: transcript_rect.y + rel_y as u16,
                        width: 6u16.min(transcript_rect.width.saturating_sub(col_off)),
                        height: 1,
                    },
                    payload.clone(),
                ));
            }
        }
        if let Some((ref key, def_open)) = row.details_toggle {
            details_hitboxes.push((
                Rect {
                    x: transcript_rect.x,
                    y: transcript_rect.y + rel_y as u16,
                    width: transcript_rect.width,
                    height: 1,
                },
                key.clone(),
                def_open,
            ));
        }
        plain_lines.push(plain);
        slice_lines.push(row.line.clone());
    }
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects[1] = transcript_rect;
        cache.pane_lines[1] = plain_lines;
        cache.code_copy_hitboxes = copy_hitboxes;
        cache.details_hitboxes = details_hitboxes;
    }

    frame.render_widget(Paragraph::new(slice_lines).style(th.canvas_style()), transcript_rect);
    render_toasts(frame, chunks[2], app);

    let gutter_rect = inner_h_margin(chunks[3]);
    if app.scroll_offset_from_bottom > 0 && gutter_rect.width > 0 {
        let label = if show_keys {
            " ↓ Jump to latest message · Ctrl+End "
        } else {
            " ↓ Jump to latest message "
        };
        let pill_w = (label.width() as u16).min(gutter_rect.width);
        let pill_rect = Rect {
            x: gutter_rect.x,
            y: gutter_rect.y,
            width: pill_w,
            height: 1,
        };
        app.ui_cache.borrow_mut().scroll_pill_rect = Some(pill_rect);
        let pill_style = if p.no_bg {
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .bg(to_ratatui_color(p.selected_bg))
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(Line::from(Span::styled(label, pill_style))), pill_rect);
    }

    let comp_focused = app.focus == FocusPane::CenterComposer;
    render_horizontal_rule(frame, chunks[4], th.rule_style(comp_focused));

    if status_chips_h > 0 {
        let chips_inner = inner_h_margin(chunks[5]);
        let mut chip_spans = Vec::new();
        if let Some(s) = app.active_summary() {
            if let Some(ref gw) = s.gw_status {
                chip_spans.push(Span::styled(
                    format!("[gw: {} {}/{}] ", gw.phase, gw.subagents_running, gw.subagents_total),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            }
            if !s.queued_prompts.is_empty() {
                chip_spans.push(Span::styled(
                    format!("[{} queued] ", s.queued_prompts.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
        }
        if !app.queued_attachments.is_empty() {
            chip_spans.push(Span::styled(
                format!("[{} attached] ", app.queued_attachments.len()),
                Style::default().fg(to_ratatui_color(p.accent_secondary)),
            ));
        }
        if let Some(ref banner) = app.status_banner {
            let clean = strip_ansi_and_controls(banner);
            let st = if clean.starts_with("Error:") {
                Style::default().fg(to_ratatui_color(p.alert_red))
            } else {
                th.muted_style()
            };
            chip_spans.push(Span::styled(clean, st));
            if !slash_hints.is_empty() {
                chip_spans.push(Span::raw("  "));
            }
        }
        if !slash_hints.is_empty() {
            let preview: Vec<String> = slash_hints
                .iter()
                .take(4)
                .map(|(cmd, hint)| {
                    if hint.is_empty() {
                        cmd.clone()
                    } else {
                        format!("{cmd} {hint}")
                    }
                })
                .collect();
            chip_spans.push(Span::styled(
                preview.join(" · "),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(chip_spans)).style(th.canvas_style()), chips_inner);
    }

    let comp_inner = inner_h_margin(chunks[6]);
    frame.render_widget(Paragraph::new(comp_lines).style(th.canvas_style()), comp_inner);
    if app.overlay == ActiveOverlay::None && comp_focused && comp_inner.width > 2 {
        let cx = comp_inner.x + 2 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(3));
        let cy = comp_inner.y + (ed_cur_row as u16).min(comp_inner.height.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }

    render_horizontal_rule(frame, chunks[7], th.rule_style(comp_focused));
    render_footer_bar(frame, inner_h_margin(chunks[8]), app, short_mode);

    if include_inline_quota_footer && chunks[9].height >= 4 {
        let f_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(3)])
            .split(chunks[9]);
        render_horizontal_rule(frame, f_chunks[0], th.rule_style(false));
        render_pinned_quota_hud(frame, inner_h_margin(f_chunks[1]), app, now_ms);
    }
}

fn render_footer_bar(frame: &mut Frame, area: Rect, app: &App, compact: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let vim_badge = match app.editor.vim_mode() {
        VimMode::Insert => None,
        _ => app.editor.vim_mode_badge(),
    };
    let w = area.width as usize;
    let (r1_left, r1_right, r2_left, r2_right) = if let Some(s) = app.active_summary() {
        let branch = strip_ansi_and_controls(s.git.branch.as_deref().unwrap_or("main"));
        let dir_raw = std::path::Path::new(&s.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&s.cwd);
        let dir = strip_ansi_and_controls(dir_raw);
        let model_clean = strip_ansi_and_controls(&s.model_name);
        let lock = if s.model_locked_by.is_some() { " [LOCK]" } else { "" };
        let q = s
            .queued_switch
            .as_ref()
            .map(|sw| format!(" -> next:{}", strip_ansi_and_controls(&sw.model_id)))
            .unwrap_or_default();
        let pct = if s.max_context_tokens > 0 {
            ((s.context_tokens as u128 * 100) / s.max_context_tokens as u128).min(100)
        } else {
            0
        };
        let d_flag = if s.margin.diag_ok {
            "✓".to_string()
        } else {
            format!("✗{}", s.margin.diag_errors)
        };
        let w_flag = if s.margin.watchdog_ok {
            "✓".to_string()
        } else {
            "!alert".to_string()
        };
        let pw_flag = if s.margin.playwright_enabled {
            " │ pw: ON"
        } else {
            ""
        };
        let mut l1 = String::new();
        if let Some(b) = vim_badge {
            l1.push_str(&format!("[{b}] "));
        }
        l1.push_str("? for shortcuts");
        let r1_full = format!(
            "{} · {} · {}{}{q}",
            s.mode.as_str(),
            model_clean,
            s.effective_effort.as_str(),
            lock
        );
        let r1 = trunc_to_width(&r1_full, w.saturating_sub(l1.width() + 1));
        let used_k = s.context_tokens / 1000;
        let max_k = app.config.auto_compact.threshold_tokens / 1000;
        let l2 = format!("ctx: {used_k}k/{max_k}k ({pct}%) │ diag: {d_flag} │ watch: {w_flag}{pw_flag}");
        let r2_full = format!("{dir} ({branch})");
        let r2 = trunc_to_width(&r2_full, w.saturating_sub(l2.width() + 1));
        (l1, r1, l2, r2)
    } else {
        let mut l1 = String::new();
        if let Some(b) = vim_badge {
            l1.push_str(&format!("[{b}] "));
        }
        l1.push_str("? for shortcuts");
        (l1, "idle".into(), "ctx: 0%".into(), "no session".into())
    };

    if compact || area.height == 1 {
        let merged = format!("{r1_left} │ {r1_right} │ {r2_left}");
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(trunc_to_width(&merged, area.width as usize), th.muted_style())))
                .style(th.canvas_style()),
            area,
        );
        return;
    }

    let gap1 = w.saturating_sub(r1_left.width() + r1_right.width()).max(1);
    let gap2 = w.saturating_sub(r2_left.width() + r2_right.width()).max(1);
    let line1 = Line::from(vec![
        Span::styled(r1_left, th.muted_style()),
        Span::raw(" ".repeat(gap1)),
        Span::styled(r1_right, Style::default().fg(to_ratatui_color(p.text_primary))),
    ]);
    let line2 = Line::from(vec![
        Span::styled(r2_left, th.muted_style()),
        Span::raw(" ".repeat(gap2)),
        Span::styled(r2_right, th.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(vec![line1, line2]).style(th.canvas_style()), area);
}

fn render_far_right_leader_rail(frame: &mut Frame, area: Rect, app: &App) {
    if area.width < 4 || area.height < 4 {
        return;
    }
    let th = &app.theme;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);
    let pin = if app.leader_pinned { " [PIN]" } else { "" };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("LEADER{pin}"),
            th.heading_style(),
        )))
        .style(th.canvas_style()),
        inner_h_margin(chunks[0]),
    );
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    let lines = vec![
        Line::from(Span::styled("[1] SESSIONS", th.repo_header_style())),
        Line::from("s Switcher  Alt+S"),
        Line::from("n New       Alt+N"),
        Line::from("w Web Chats Alt+W"),
        Line::from("j/k Cycle   Alt+J/K"),
        Line::from(""),
        Line::from(Span::styled("[2] PANES", th.repo_header_style())),
        Line::from("h Left      Alt+H"),
        Line::from("l Margin    Alt+L"),
        Line::from("b /btw      Alt+B"),
        Line::from("f Full /btw Alt+F"),
        Line::from(""),
        Line::from(Span::styled("[3] ACTIONS", th.repo_header_style())),
        Line::from("p Models    Alt+P"),
        Line::from("i Inbox     Alt+I"),
        Line::from("a Allow     Alt+A"),
        Line::from("d Deny/Del  Alt+D"),
        Line::from("z Undo      Alt+Z"),
        Line::from(""),
        Line::from(Span::styled("? Pin · K Map · q Quit", th.muted_style())),
    ];
    frame.render_widget(
        Paragraph::new(lines).style(th.canvas_style()),
        inner_h_margin(chunks[2]),
    );
}

fn render_fullscreen_btw(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 6 || area.width < 4 {
        return;
    }
    let th = &app.theme;
    let show_keys = app.shortcuts_visible();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(area);

    let mut hdr = vec![Span::styled("/BTW FULLSCREEN ", th.repo_header_style())];
    if show_keys {
        hdr.push(Span::styled("Alt+F or Esc to exit", th.muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(hdr)).style(th.canvas_style()), inner_h_margin(chunks[0]));
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    render_btw_body(frame, inner_h_margin(chunks[2]), app);
    render_toasts(frame, chunks[2], app);
    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    let comp_inner = inner_h_margin(chunks[4]);
    let (ed_lines, _, ed_cur_col) = app.btw_editor.wrapped_lines((comp_inner.width as usize).saturating_sub(7).max(4), 1);
    let shown = ed_lines.first().cloned().unwrap_or_default();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("/btw › ", th.repo_header_style()),
            Span::raw(shown),
        ]))
        .style(th.canvas_style()),
        comp_inner,
    );
    if app.overlay == ActiveOverlay::None && comp_inner.width > 8 {
        let cx = comp_inner.x + 7 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(8));
        frame.set_cursor_position((cx, comp_inner.y));
    }
    render_horizontal_rule(frame, chunks[5], th.rule_style(false));
    render_pinned_quota_hud(frame, inner_h_margin(chunks[6]), app, now_ms);
}

fn render_right_dock(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 6 || area.width < 4 {
        return;
    }
    let th = &app.theme;
    let is_btw = app.right_dock_mode == RightDockMode::Btw;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(area);

    let tab_inner = inner_h_margin(chunks[0]);
    let mut tab_spans = Vec::new();
    let mut hits = Vec::new();
    let mut x = tab_inner.x;
    let ov_lbl = " Overview ";
    let ov_st = if !is_btw { th.selected_style() } else { th.muted_style() };
    let ov_w = ov_lbl.width() as u16;
    hits.push((Rect { x, y: tab_inner.y, width: ov_w.min(tab_inner.width), height: 1 }, RightDockTabHit::Overview));
    tab_spans.push(Span::styled(ov_lbl, ov_st));
    x = x.saturating_add(ov_w);
    tab_spans.push(Span::raw(" "));
    x = x.saturating_add(1);

    let btw_lbl = " BTW ";
    let btw_st = if is_btw { th.selected_style() } else { th.muted_style() };
    let btw_w = btw_lbl.width() as u16;
    if x < tab_inner.x + tab_inner.width {
        hits.push((Rect { x, y: tab_inner.y, width: btw_w.min((tab_inner.x + tab_inner.width).saturating_sub(x)), height: 1 }, RightDockTabHit::Btw));
    }
    tab_spans.push(Span::styled(btw_lbl, btw_st));
    x = x.saturating_add(btw_w);

    if is_btw && let Some(ref det) = app.active_detail {
        for (ti, tab) in det.btw_tabs.iter().enumerate() {
            let active = det.active_btw_tab.as_deref() == Some(tab.id.as_str());
            let lbl = format!(" {} ", tab.index);
            let lw = lbl.width() as u16;
            if x < tab_inner.x + tab_inner.width {
                hits.push((Rect { x, y: tab_inner.y, width: lw.min((tab_inner.x + tab_inner.width).saturating_sub(x)), height: 1 }, RightDockTabHit::SelectBtwTab(ti)));
            }
            tab_spans.push(Span::styled(lbl, if active { th.selected_style() } else { th.muted_style() }));
            x = x.saturating_add(lw);
        }
    }
    tab_spans.push(Span::raw(" "));
    x = x.saturating_add(1);
    let plus_lbl = " + ";
    let pw = plus_lbl.width() as u16;
    if x < tab_inner.x + tab_inner.width {
        hits.push((Rect { x, y: tab_inner.y, width: pw.min((tab_inner.x + tab_inner.width).saturating_sub(x)), height: 1 }, RightDockTabHit::NewBtwTab));
    }
    tab_spans.push(Span::styled(plus_lbl, th.muted_style()));
    app.ui_cache.borrow_mut().dock_tab_hitboxes = hits;
    frame.render_widget(Paragraph::new(Line::from(tab_spans)).style(th.canvas_style()), tab_inner);
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let body_inner = inner_h_margin(chunks[2]);
    if is_btw && body_inner.height >= 3 {
        let btw_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)])
            .split(body_inner);
        render_btw_body(frame, btw_chunks[0], app);
        render_horizontal_rule(frame, Rect { x: chunks[2].x, y: btw_chunks[1].y, width: chunks[2].width, height: 1 }, th.rule_style(app.focus == FocusPane::RightDock));
        let (btw_comp_lines, _, ed_cur_col) = render_editor_lines_with_visual(
            &app.btw_editor,
            (btw_chunks[2].width as usize).saturating_sub(2).max(4),
            1,
            "› ",
            "  ",
            "Ask /btw …",
            th,
        );
        frame.render_widget(Paragraph::new(btw_comp_lines).style(th.canvas_style()), btw_chunks[2]);
        if app.overlay == ActiveOverlay::None && app.focus == FocusPane::RightDock && btw_chunks[2].width > 3 {
            let cx = btw_chunks[2].x + 2 + (ed_cur_col as u16).min(btw_chunks[2].width.saturating_sub(3));
            frame.set_cursor_position((cx, btw_chunks[2].y));
        }
    } else if is_btw {
        render_btw_body(frame, body_inner, app);
    } else {
        render_margin_body(frame, body_inner, app);
    }

    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    render_pinned_quota_hud(frame, inner_h_margin(chunks[4]), app, now_ms);
}

fn margin_label_row(label: &str, value: Span<'static>, th: &ThemeStyles) -> Line<'static> {
    Line::from(vec![Span::styled(format!("{label:<LABEL_COL$}"), th.muted_style()), value])
}

fn render_margin_body(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let show_used_nums = (app.focus == FocusPane::RightDock && app.right_dock_mode == RightDockMode::Margin) || app.shortcuts_visible();
    let mut lines: Vec<Line> = Vec::new();
    let indent_rule = format!("{}{}", " ".repeat(LABEL_COL), "─".repeat((area.width as usize).saturating_sub(LABEL_COL)));

    if let Some(s) = app.active_summary() {
        let m = &s.margin;
        let bg_tag = if s.bg_tasks.is_empty() { String::new() } else { format!(" · {} bg", s.bg_tasks.len()) };
        let phase_txt = match s.phase {
            SessionPhase::Working => "working",
            SessionPhase::WaitingInput => "input",
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::Idle => "idle",
        };
        let sess_val = format!("#{} {phase_txt}{bg_tag}", s.slot_number);
        lines.push(margin_label_row("SESS", Span::raw(sess_val), th));

        let topic_txt = strip_ansi_and_controls(m.topic.as_deref().unwrap_or("—"));
        if m.topics.len() >= 2 {
            lines.push(Line::from(vec![
                Span::styled(format!("{:<LABEL_COL$}", "TOPIC"), th.muted_style()),
                Span::raw(format!("{topic_txt} ")),
                Span::styled("show all", Style::default().fg(to_ratatui_color(p.accent_primary))),
            ]));
        } else {
            lines.push(margin_label_row("TOPIC", Span::raw(topic_txt), th));
        }
        if let Some(ref ss) = m.sess_summary
            && !ss.trim().is_empty()
        {
            lines.push(margin_label_row(
                "",
                Span::styled(strip_ansi_and_controls(ss), th.muted_style()),
                th,
            ));
        }
        lines.push(Line::from(Span::styled(indent_rule.clone(), th.rule_style(false))));
        lines.push(margin_label_row(
            "ASK",
            Span::raw(strip_ansi_and_controls(m.ask.as_deref().unwrap_or("—"))),
            th,
        ));

        let (take_icon, take_color, take_txt) = if let Some(ref tk) = m.take {
            let (ic, col) = match tk.stance.to_ascii_lowercase().as_str() {
                "fine" | "ok" | "agree" => ("✓", to_ratatui_color(p.alert_green)),
                "concern" | "warn" | "pushback" => ("!", to_ratatui_color(p.alert_amber)),
                "against" | "block" => ("✗", to_ratatui_color(p.alert_red)),
                _ => ("?", to_ratatui_color(p.text_muted)),
            };
            let base_lbl = strip_ansi_and_controls(&tk.label);
            let combined = if let Some(ref why) = tk.why
                && !why.trim().is_empty()
            {
                format!("{base_lbl} · {}", strip_ansi_and_controls(why))
            } else {
                base_lbl
            };
            (ic, col, combined)
        } else if let Some(ref lbl) = m.take_label {
            let clean_lbl = strip_ansi_and_controls(lbl);
            if m.take_ok {
                ("✓", to_ratatui_color(p.alert_green), clean_lbl)
            } else {
                ("!", to_ratatui_color(p.alert_amber), clean_lbl)
            }
        } else {
            ("·", to_ratatui_color(p.text_muted), "—".to_string())
        };
        lines.push(margin_label_row(
            "TAKE",
            Span::styled(format!("{take_icon} {take_txt}"), Style::default().fg(take_color)),
            th,
        ));
        lines.push(Line::from(Span::styled(indent_rule, th.rule_style(false))));

        let used_rows = (0..7).filter(|&i| app.canonical_used_row_summary(i).1 > 0).count();
        let alert_rows = usize::from(!m.diag_ok) + usize::from(!m.watchdog_ok);
        let reserved = used_rows + alert_rows + usize::from(alert_rows > 0 || used_rows > 0);
        let slack = (area.height as usize).saturating_sub(lines.len() + reserved);
        let plan_cap = if m.outcome.is_some() || m.outcome_label.is_some() { slack.saturating_sub(1) } else { slack };
        for (i, step) in m.steps.iter().take(plan_cap).enumerate() {
            let lbl = if i == 0 { "PLAN" } else { "" };
            let (mark, col) = match step.status.to_ascii_lowercase().as_str() {
                "done" | "completed" | "doing" if step.status.eq_ignore_ascii_case("done") || step.status.eq_ignore_ascii_case("completed") => ("✓", to_ratatui_color(p.alert_green)),
                "active" | "in_progress" | "running" | "doing" => ("▸", to_ratatui_color(p.accent_primary)),
                _ => ("·", to_ratatui_color(p.text_muted)),
            };
            let step_clean = strip_ansi_and_controls(&step.text);
            lines.push(margin_label_row(lbl, Span::styled(format!("{mark} {step_clean}"), Style::default().fg(col)), th));
        }
        if let Some(ref out) = m.outcome {
            let sum = strip_ansi_and_controls(out.summary.as_deref().unwrap_or(&out.label));
            let mark = strip_ansi_and_controls(&out.mark);
            lines.push(margin_label_row("RES", Span::raw(format!("{mark} {sum}")), th));
        } else if let Some(ref lbl) = m.outcome_label {
            lines.push(margin_label_row("RES", Span::raw(strip_ansi_and_controls(lbl)), th));
        }

        let mut first_used = true;
        for i in 0..7 {
            let (cat, cnt, agent_cnt, new_items) = app.canonical_used_row_summary(i);
            if cnt == 0 {
                continue;
            }
            let lbl = if first_used { "USED" } else { "" };
            first_used = false;
            let sub_tag = if agent_cnt > 0 { format!(" ({agent_cnt} sub)") } else { String::new() };
            let new_tag = if let Some(first_new) = new_items.first() {
                format!(" +{}", strip_ansi_and_controls(first_new))
            } else {
                String::new()
            };
            let row_txt = if show_used_nums {
                format!("[{}] {cat:<9} {cnt}{sub_tag}{new_tag}", i + 1)
            } else {
                format!("{cat:<9} {cnt}{sub_tag}{new_tag}")
            };
            let st = if app.focus == FocusPane::RightDock && app.right_dock_mode == RightDockMode::Margin && i == app.used_cursor_idx {
                th.selected_style()
            } else {
                th.canvas_style()
            };
            lines.push(margin_label_row(lbl, Span::styled(row_txt, st), th));
        }

        if !m.diag_ok || !m.watchdog_ok {
            lines.push(Line::from(Span::styled("─".repeat(area.width as usize), th.rule_style(false))));
            if !m.diag_ok {
                lines.push(Line::from(Span::styled(format!("! diag ({})", m.diag_errors), Style::default().fg(to_ratatui_color(p.alert_red)))));
                for item in m.diag_items.iter().take(4) {
                    let f_clean = strip_ansi_and_controls(&item.file);
                    let s_clean = strip_ansi_and_controls(&item.summary);
                    lines.push(Line::from(Span::styled(format!("  {f_clean} {s_clean}"), th.muted_style())));
                }
            }
            if !m.watchdog_ok {
                let alert = strip_ansi_and_controls(m.watchdog_alert.as_deref().unwrap_or("watchdog alert"));
                lines.push(Line::from(Span::styled(format!("! {alert}"), Style::default().fg(to_ratatui_color(p.alert_amber)))));
            }
        }
    } else {
        lines.push(Line::from(Span::styled("No margin telemetry", th.muted_style())));
    }

    let scroll = app.margin_scroll.min(lines.len().saturating_sub(area.height as usize));
    let visible: Vec<Line> = lines.into_iter().skip(scroll).collect();
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects[2] = area;
        cache.pane_lines[2] = visible.iter().map(line_plain_text).collect();
    }
    frame.render_widget(Paragraph::new(visible).wrap(Wrap { trim: false }).style(th.canvas_style()), area);
}

fn render_btw_body(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let mut lines = Vec::new();
    let w = area.width as usize;
    let active_tab = app.active_detail.as_ref().and_then(|det| {
        det.active_btw_tab
            .as_deref()
            .and_then(|id| det.btw_tabs.iter().find(|t| t.id == id))
            .or_else(|| det.btw_tabs.first())
    });

    if let Some(tab) = active_tab {
        if tab.messages.is_empty() {
            lines.push(Line::from(Span::styled("Side-chat ready (/btw <msg>)", th.muted_style())));
        } else {
            for m in &tab.messages {
                let (tag, style) = match m.role {
                    MessageRole::User => ("you: ", th.user_msg_style()),
                    _ => ("btw: ", Style::default().fg(to_ratatui_color(p.text_primary))),
                };
                let clean = strip_ansi_and_controls(&m.text);
                for wl in wrap_display_width(&format!("{tag}{clean}"), w, 64) {
                    lines.push(Line::from(Span::styled(wl, style)));
                }
            }
        }
    } else {
        lines.push(Line::from(Span::styled("Side-chat ready (/btw <msg>)", th.muted_style())));
    }
    let view_h = area.height as usize;
    let max_off = lines.len().saturating_sub(view_h);
    let clamped = app.btw_scroll.min(max_off);
    let start = lines.len().saturating_sub(view_h).saturating_sub(clamped);
    let end = (start + view_h).min(lines.len());
    let slice = lines[start..end].to_vec();
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects[2] = area;
        cache.pane_lines[2] = slice.iter().map(line_plain_text).collect();
    }
    frame.render_widget(Paragraph::new(slice).style(th.canvas_style()), area);
}

fn quota_hud_line(app: &App, group_key: &str, label: &str, now_ms: u64) -> Line<'static> {
    let th = &app.theme;
    if let Some((pct, reset_ms)) = primary_remaining_pct(&app.quota, group_key) {
        let sev = quota_severity(pct);
        let reset = format_quota_reset(reset_ms, pct, now_ms, true);
        let reset_suffix = if reset.is_empty() { String::new() } else { format!(" {reset}") };
        let bar = render_quota_bar_10(pct);
        Line::from(vec![
            Span::styled(format!("{label:<6} wk "), th.muted_style()),
            Span::styled(format!("{pct:>3}%"), Style::default().fg(th.quota_color(sev)).add_modifier(Modifier::BOLD)),
            Span::styled(reset_suffix, th.muted_style()),
            Span::styled(format!(" {bar}"), Style::default().fg(th.quota_color(sev))),
        ])
    } else {
        Line::from(Span::styled(format!("{label:<6} wk  --%"), th.muted_style()))
    }
}

fn render_pinned_quota_hud(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 3 || area.width == 0 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let gemini_line = quota_hud_line(app, "gemini", "Gemini", now_ms);
    let claude_line = quota_hud_line(app, "claude", "Claude", now_ms);
    let (diag_ok, watch_ok, done_steps, total_steps) = app
        .active_summary()
        .map(|s| {
            let done = s.margin.steps.iter().filter(|st| matches!(st.status.as_str(), "done" | "completed")).count();
            (s.margin.diag_ok, s.margin.watchdog_ok, done, s.margin.steps.len())
        })
        .unwrap_or((true, true, 0, 0));
    let d_flag = if diag_ok { "d✓" } else { "d·" };
    let w_flag = if watch_ok { "w✓" } else { "w·" };
    let step_tag = if total_steps > 0 { format!(" {done_steps}/{total_steps}") } else { String::new() };
    let clock = format_hhmm(now_ms);
    let status_line = if let Some(worker) = app.attributed_working_session() {
        let elapsed = format_elapsed(worker.started_work_at_ms, now_ms);
        Line::from(vec![
            Span::styled(format!("#{} working · {}", worker.slot_number, elapsed), Style::default().fg(to_ratatui_color(p.accent_primary)).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" · {d_flag} · {w_flag}{step_tag} {clock}"), th.muted_style()),
        ])
    } else if let Some(active) = app.active_summary() {
        let state_txt = match active.phase {
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::WaitingInput => "waiting",
            _ => "idle",
        };
        Line::from(Span::styled(format!("#{} {} · {} · {}{step_tag} {clock}", active.slot_number, state_txt, d_flag, w_flag), th.muted_style()))
    } else {
        Line::from(Span::styled(format!("idle · {d_flag} · {w_flag} {clock}"), th.muted_style()))
    };
    frame.render_widget(Paragraph::new(vec![gemini_line, claude_line, status_line]).style(th.canvas_style()), area);
}

fn render_toasts(frame: &mut Frame, transcript_area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let show_keys = app.shortcuts_visible();
    let unresolved: Vec<&ToastRecord> = app.active_toasts.iter().filter(|t| !t.resolved).collect();
    if unresolved.is_empty() || transcript_area.width < 16 || transcript_area.height < 2 {
        return;
    }

    if transcript_area.height < 12 {
        let chip = if show_keys {
            format!(" [{} alerts · Alt+I] ", unresolved.len())
        } else {
            format!(" [{} alerts] ", unresolved.len())
        };
        let w = (chip.width() as u16).min(transcript_area.width);
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(w),
            y: transcript_area.y,
            width: w,
            height: 1,
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                chip,
                toast_surface_style(th, to_ratatui_color(p.accent_secondary)).add_modifier(Modifier::BOLD),
            ))),
            rect,
        );
        return;
    }

    let raw_w = ((transcript_area.width as u32 * 44) / 100) as u16;
    let strip_w = raw_w.clamp(24, 48).min(transcript_area.width.saturating_sub(2));
    let inner_w = strip_w.saturating_sub(2) as usize;
    let mut y = transcript_area.y + 1;

    for toast in unresolved.iter().rev().take(MAX_VISIBLE_TOASTS) {
        if y + 3 > transcript_area.y + transcript_area.height {
            break;
        }
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(strip_w + 1),
            y,
            width: strip_w,
            height: 3,
        };
        let bstyle = th.toast_border_style(toast.severity);
        let bg_style = toast_surface_style(th, to_ratatui_color(p.text_primary));
        let repeat = if toast.repeat_count > 1 { format!(" ×{}", toast.repeat_count) } else { String::new() };
        let prog = toast.progress_pct.map(|pct| format!(" {pct}%")).unwrap_or_default();
        let clean_title = strip_ansi_and_controls(&toast.title);
        let clean_body = strip_ansi_and_controls(&toast.body);
        let title_str = trunc_to_width(&format!(" ● {clean_title}{prog}{repeat} "), inner_w.saturating_sub(2));
        let dashes = inner_w.saturating_sub(1 + title_str.width());
        let hints = toast
            .actions
            .iter()
            .map(|a| {
                let lbl = strip_ansi_and_controls(&a.label);
                if show_keys && let Some(ref h) = a.hotkey_hint {
                    format!("[{lbl}:{}]", strip_ansi_and_controls(h))
                } else {
                    format!("[{lbl}]")
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let body_raw = if hints.is_empty() {
            clean_body
        } else if clean_body.is_empty() {
            hints
        } else {
            format!("{clean_body} {hints}")
        };
        let body_fit = trunc_to_width(&body_raw, inner_w.saturating_sub(2));
        let pad = inner_w.saturating_sub(2 + body_fit.width());
        let lines = vec![
            Line::from(vec![
                Span::styled("╭─", bstyle),
                Span::styled(title_str, bg_style.add_modifier(Modifier::BOLD)),
                Span::styled("─".repeat(dashes), bstyle),
                Span::styled("╮", bstyle),
            ]),
            Line::from(vec![
                Span::styled("│", bstyle),
                Span::styled(format!(" {body_fit}{} ", " ".repeat(pad)), toast_surface_style(th, to_ratatui_color(p.text_muted))),
                Span::styled("│", bstyle),
            ]),
            Line::from(vec![
                Span::styled("╰", bstyle),
                Span::styled("─".repeat(inner_w), bstyle),
                Span::styled("╯", bstyle),
            ]),
        ];
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).style(bg_style), rect);
        y += 3;
    }
}

fn centered_rect(area: Rect, pct_w: u16, pct_h: u16, min_w: u16, min_h: u16) -> Rect {
    let w = ((area.width as u32 * pct_w as u32) / 100) as u16;
    let h = ((area.height as u32 * pct_h as u32) / 100) as u16;
    let width = w.max(min_w).min(area.width);
    let height = h.max(min_h).min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

fn render_switcher_modal(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    let th = &app.theme;
    let modal = centered_rect(area, 82, 74, 44, 12);
    let inner = render_rounded_modal_frame(frame, modal, "Switch session", th, true);
    if inner.height < 4 || inner.width < 10 {
        return;
    }
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(2), Constraint::Length(1)])
        .split(inner);

    let mode_badge = if app.switcher_search_mode {
        Span::styled(" / SEARCH ", th.selected_style())
    } else {
        Span::styled(" NORMAL ", th.repo_header_style())
    };
    let pending_badge = if app.switcher.has_pending_updates() { " · ↻ updates (^R)" } else { "" };
    let archived_badge = if app.switcher.show_archived { " · [archived]" } else { "" };
    let prompt_text = if app.switcher.query.is_empty() {
        "Switch session, /folder -w slug, @web, #status, >cmd…".to_string()
    } else {
        app.switcher.query.clone()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            mode_badge,
            Span::styled(" ⌕ ", th.repo_header_style()),
            Span::raw(prompt_text.clone()),
            Span::styled(format!("{pending_badge}{archived_badge}"), th.modal_muted_style()),
        ]))
        .style(th.modal_style()),
        v_chunks[0],
    );
    if app.switcher_search_mode {
        let prefix_w = 13u16;
        let cx = v_chunks[0].x + prefix_w + (app.switcher.query.width() as u16).min(v_chunks[0].width.saturating_sub(prefix_w + 1));
        frame.set_cursor_position((cx, v_chunks[0].y));
    }
    render_modal_divider(frame, modal, v_chunks[1].y, th);

    let items = app.build_switcher_items();
    let sel_idx = app.switcher.selected_idx.min(items.len().saturating_sub(1));
    let body = v_chunks[2];
    if inner.width >= 90 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Length(1), Constraint::Percentage(52)])
            .split(body);
        let left_col = Rect {
            width: cols[0].width.saturating_sub(1),
            ..cols[0]
        };
        let right_col = Rect {
            x: cols[2].x.saturating_add(1),
            width: cols[2].width.saturating_sub(1),
            ..cols[2]
        };
        render_switcher_list(frame, left_col, app, &items, sel_idx, now_ms);
        render_vertical_rule(frame, cols[1], th.modal_rule_style());
        render_switcher_preview(frame, right_col, items.get(sel_idx), app);
    } else if inner.width >= 72 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(55), Constraint::Length(1), Constraint::Percentage(45)])
            .split(body);
        render_switcher_list(frame, rows[0], app, &items, sel_idx, now_ms);
        render_horizontal_rule(frame, rows[1], th.modal_rule_style());
        render_switcher_preview(frame, rows[2], items.get(sel_idx), app);
    } else if app.switcher.preview_expanded_narrow {
        render_switcher_preview(frame, body, items.get(sel_idx), app);
    } else {
        render_switcher_list(frame, body, app, &items, sel_idx, now_ms);
    }

    let hint = if inner.width < 72 {
        "Enter open · / search · ^W archive · ^E empty · Esc"
    } else {
        "Enter open · 1-9 slot · / search · ^W archive · ^E empty · /worktree · @web"
    };
    frame.render_widget(Paragraph::new(Line::from(Span::styled(hint, th.modal_muted_style()))).style(th.modal_style()), v_chunks[3]);
}

fn render_switcher_list(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    items: &[DisplaySwitcherItem],
    selected_idx: usize,
    now_ms: u64,
) {
    let th = &app.theme;
    let mut vis_set = std::collections::BTreeSet::new();
    if let Some(anchor) = app.visual_select.anchor_key() {
        let keys: Vec<String> = items
            .iter()
            .map(|it| match it {
                DisplaySwitcherItem::Session { row, .. } => row.session_id.clone(),
                _ => String::new(),
            })
            .collect();
        if let Some(a_idx) = keys.iter().position(|k| !k.is_empty() && k == anchor) {
            let clamped = selected_idx.min(keys.len().saturating_sub(1));
            let (lo, hi) = if a_idx <= clamped { (a_idx, clamped) } else { (clamped, a_idx) };
            for (k, key) in keys.iter().enumerate().take(hi + 1).skip(lo) {
                if !key.is_empty() {
                    vis_set.insert(k);
                }
            }
        }
    }
    let (start, slice) = slice_visible_window(items, selected_idx, area.height as usize);
    let mut lines = Vec::new();
    for (offset, item) in slice.iter().enumerate() {
        let idx = start + offset;
        let selected = idx == selected_idx || vis_set.contains(&idx);
        let st = if selected { th.selected_style() } else { th.modal_style() };
        let bar = if idx == selected_idx { Span::styled("▎", th.active_bar_style()) } else { Span::raw(" ") };
        match item {
            DisplaySwitcherItem::Session { row, summary } => {
                if row.tombstoned || summary.is_none() {
                    lines.push(Line::from(vec![bar, Span::styled(format!(" {} (archived)", strip_ansi_and_controls(&row.session_id)), th.modal_muted_style())]).style(st));
                } else if let Some(s) = summary {
                    let fork = if row.indent_fork { "└ " } else { "" };
                    let arch_tag = if s.archived { " [archived]" } else { "" };
                    let clean_title = strip_ansi_and_controls(&s.title);
                    lines.push(Line::from(vec![bar, Span::styled(format!(" #{} [{}] ", s.slot_number, strip_ansi_and_controls(&s.repo_group)), th.modal_muted_style()), Span::raw(format!("{fork}{clean_title}{arch_tag} ")), phase_badge(th, s, now_ms)]).style(st));
                }
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                let wt = slug.as_ref().map(|s| format!(" [worktree: {}]", strip_ansi_and_controls(s))).unwrap_or_default();
                lines.push(Line::from(vec![bar, Span::raw(format!(" + Create in {}{wt}", strip_ansi_and_controls(cwd)))]).style(st));
            }
            DisplaySwitcherItem::WebChat(w) => {
                lines.push(Line::from(vec![bar, Span::raw(format!(" @ {}", strip_ansi_and_controls(&w.title)))]).style(st));
            }
            DisplaySwitcherItem::ActionCmd { label, .. } => {
                lines.push(Line::from(vec![bar, Span::raw(format!(" > {label}"))]).style(st));
            }
            DisplaySwitcherItem::HiddenEmptyToggle { count, expanded } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                lines.push(Line::from(vec![bar, Span::styled(format!(" {arrow} {count} empty hidden (^E)"), th.modal_muted_style())]).style(st));
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("No matching sessions", th.modal_muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
}

fn render_switcher_preview(frame: &mut Frame, area: Rect, selected: Option<&DisplaySwitcherItem>, app: &App) {
    let th = &app.theme;
    let mut lines = Vec::new();
    match selected {
        Some(DisplaySwitcherItem::Session { summary: Some(s), .. }) => {
            lines.push(Line::from(Span::styled(format!("#{} {}", s.slot_number, strip_ansi_and_controls(&s.title)), th.modal_heading_style())));
            lines.push(Line::from(Span::styled(
                format!(
                    "cwd: {} · model: {} ({})",
                    strip_ansi_and_controls(&s.cwd),
                    strip_ansi_and_controls(&s.model_name),
                    s.effective_effort.as_str()
                ),
                th.modal_muted_style(),
            )));
            if let Some(ref topic) = s.margin.topic {
                lines.push(Line::from(format!(
                    "topic: {}",
                    strip_ansi_and_controls(topic)
                )));
            }
            if let Some(ref prev) = s.last_message_preview {
                lines.push(Line::from(""));
                lines.push(Line::from(format!("› {}", strip_ansi_and_controls(prev))));
            } else if Some(s.id.as_str()) == app.active_session_id.as_deref() {
                for m in app.active_messages().iter().rev().take(4).rev() {
                    lines.push(Line::from(format!(
                        "› {}",
                        strip_ansi_and_controls(&m.text)
                    )));
                }
            }
        }
        Some(DisplaySwitcherItem::CreateWorktree { cwd, slug }) => {
            lines.push(Line::from(Span::styled("New Folder / Worktree Session", th.modal_heading_style())));
            lines.push(Line::from(format!("Base folder: {cwd}")));
            if let Some(sl) = slug {
                lines.push(Line::from(format!("Auto git worktree branch: {sl}")));
            } else {
                lines.push(Line::from(Span::styled("Tip: append ' -w <slug>' to create an isolated git worktree", th.modal_muted_style())));
            }
        }
        _ => {
            lines.push(Line::from(Span::styled("Select an item to preview", th.modal_muted_style())));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).style(th.modal_style()), area);
}

fn truncate_chars(s: &str, max_w: usize) -> String {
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
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

fn picker_model_scroll_slice<'a>(
    lines: &'a [Line<'static>],
    sel_line_idx: usize,
    scroll_top_idx: usize,
    viewport_h: usize,
) -> &'a [Line<'static>] {
    if viewport_h == 0 || lines.is_empty() {
        return &[];
    }
    if lines.len() <= viewport_h {
        return lines;
    }
    let mut start = if scroll_top_idx < sel_line_idx {
        scroll_top_idx
    } else {
        sel_line_idx
    };
    if sel_line_idx >= start + viewport_h {
        start = sel_line_idx + 1 - viewport_h;
    }
    if start + viewport_h > lines.len() {
        start = lines.len() - viewport_h;
    }
    &lines[start..start + viewport_h]
}

fn render_model_picker_modal(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    let th = &app.theme;
    let p = &th.palette;
    let usage_h = if area.height >= 24 {
        5u16
    } else if area.height >= 16 {
        2u16
    } else {
        0u16
    };
    let modal_w = ((area.width as usize * 76) / 100)
        .clamp(52, 74)
        .min(area.width as usize) as u16;
    let max_picker_h = area.height.saturating_sub(usage_h).max(10);
    let picker_h = ((area.height as usize * 68) / 100)
        .max(11)
        .min(max_picker_h as usize) as u16;
    let total_h = (picker_h + usage_h).min(area.height);
    let x = area.x + area.width.saturating_sub(modal_w) / 2;
    let y = area.y + area.height.saturating_sub(total_h) / 2;
    let modal = Rect::new(x, y, modal_w, picker_h.min(area.height));
    let usage_rect = if usage_h > 0 && modal.bottom() < area.bottom() {
        Some(Rect::new(
            x,
            modal.bottom(),
            modal_w,
            usage_h.min(area.bottom() - modal.bottom()),
        ))
    } else {
        None
    };

    let inner = render_rounded_modal_frame(frame, modal, "", th, true);
    if inner.height < 6 || inner.width < 12 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let rows = if app.picker_config_mode && app.picker.config_tab == PickerConfigTab::Providers {
        Vec::new()
    } else {
        app.visible_models()
    };
    let filtered_count = if app.picker_config_mode && app.picker.config_tab == PickerConfigTab::Providers {
        app.visible_providers().len()
    } else {
        rows.iter()
            .filter(|r| matches!(r, PickerRow::Model { .. }))
            .count()
    };
    let total_count = if app.picker_config_mode && app.picker.config_tab == PickerConfigTab::Providers {
        app.visible_providers().len()
    } else {
        app.models.len()
    };

    let title_base = if app.picker_config_mode {
        let tab_label = match app.picker.config_tab {
            PickerConfigTab::Models => "Models",
            PickerConfigTab::Providers => "Providers",
        };
        format!("Model & Reasoning Effort · CONFIG:{tab_label}")
    } else {
        "Model & Reasoning Effort".to_string()
    };
    let count_str = format!("{filtered_count}/{total_count}");
    let avail_title_w = (chunks[0].width as usize).saturating_sub(count_str.width() + 1);
    let title_disp = truncate_chars(&title_base, avail_title_w);
    let gap_w = (chunks[0].width as usize).saturating_sub(title_disp.width() + count_str.width());
    let header_line = Line::from(vec![
        Span::styled(title_disp, th.modal_heading_style()),
        Span::raw(" ".repeat(gap_w)),
        Span::styled(count_str, th.modal_muted_style()),
    ]);
    frame.render_widget(Paragraph::new(header_line).style(th.modal_style()), chunks[0]);

    let search_line = if app.picker.search_mode {
        Line::from(vec![
            Span::styled("/ ", th.active_bar_style()),
            Span::raw(app.picker.query.clone()),
            Span::styled("_", th.active_bar_style()),
        ])
    } else if !app.picker.query.is_empty() {
        Line::from(vec![
            Span::styled("Filter: ", th.modal_muted_style()),
            Span::raw(app.picker.query.clone()),
            Span::styled("  (/ edit · Esc clear)", th.modal_muted_style()),
        ])
    } else {
        Line::from(Span::styled(
            "Search: press / to filter",
            th.modal_muted_style(),
        ))
    };
    frame.render_widget(Paragraph::new(search_line).style(th.modal_style()), chunks[1]);
    render_modal_divider(frame, modal, chunks[2].y, th);

    let inner_w = chunks[3].width as usize;
    let compact_pills = inner_w < 74;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut sel_line_idx = 0usize;
    let mut scroll_top_idx = 0usize;

    if app.picker_config_mode && app.picker.config_tab == PickerConfigTab::Providers {
        let provs = app.visible_providers();
        let sel = app.picker.provider_cursor_idx.min(provs.len().saturating_sub(1));
        sel_line_idx = sel;
        scroll_top_idx = sel;
        for (i, (slug, count, hidden)) in provs.iter().enumerate() {
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            let prefix = if i == sel {
                Span::styled("› ", th.active_bar_style())
            } else {
                Span::raw("  ")
            };
            let tag = if *hidden || app.is_provider_hidden(slug) {
                " [hidden]"
            } else {
                ""
            };
            lines.push(
                Line::from(vec![
                    prefix,
                    Span::raw(format!("{slug} ({count})")),
                    Span::styled(
                        tag,
                        Style::default().fg(to_ratatui_color(p.alert_amber)),
                    ),
                ])
                .style(st),
            );
        }
    } else {
        let sel_idx = app.picker.selected_idx.min(rows.len().saturating_sub(1));
        let active_model_id = app
            .active_summary()
            .map(|s| s.model_id.as_str())
            .unwrap_or("");
        let active_provider_slug = app
            .active_summary()
            .map(|s| s.effective_provider_slug())
            .unwrap_or("");

        let mut provider_totals: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for m in &app.models {
            *provider_totals
                .entry(m.provider_slug().to_string())
                .or_insert(0) += 1;
        }
        let mut provider_shown: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for r in &rows {
            let PickerRow::Model { model, .. } = r;
            *provider_shown
                .entry(model.provider_slug().to_string())
                .or_insert(0) += 1;
        }

        let mut last_section = String::new();
        let mut last_header_line: Option<usize> = None;
        let mut is_first_under_header = false;
        for (idx, row) in rows.iter().enumerate() {
            let selected = idx == sel_idx;
            let st = if selected { th.selected_style() } else { th.modal_style() };
            match row {
                PickerRow::Model { model, section, pinned } => {
                    if *section != last_section {
                        last_section = section.clone();
                        let slug = model.provider_slug();
                        let shown = provider_shown.get(slug).copied().unwrap_or(0);
                        let total = provider_totals.get(slug).copied().unwrap_or(shown);
                        let header_text = if app.picker_config_mode {
                            format!("{slug} ({shown}/{total})")
                        } else {
                            format!("{slug} ({shown})")
                        };
                        last_header_line = Some(lines.len());
                        is_first_under_header = true;
                        lines.push(Line::from(Span::styled(header_text, th.repo_header_style())));
                    }
                    if selected {
                        sel_line_idx = lines.len();
                        scroll_top_idx = if is_first_under_header {
                            last_header_line.unwrap_or(sel_line_idx)
                        } else {
                            sel_line_idx
                        };
                    }
                    is_first_under_header = false;

                    let is_active = model.id == active_model_id
                        && (active_provider_slug.is_empty()
                            || model.provider_slug().eq_ignore_ascii_case(active_provider_slug));
                    let prefix_span = if selected {
                        Span::styled("› ", th.active_bar_style())
                    } else if is_active {
                        Span::styled("▌ ", th.active_bar_style())
                    } else if *pinned {
                        Span::styled("● ", th.active_bar_style())
                    } else {
                        Span::raw("  ")
                    };

                    let is_hidden = if app.picker_config_mode {
                        app.is_model_effectively_hidden(model)
                    } else {
                        app.is_model_hidden(&model.canonical_key())
                    };
                    let hidden_tag = if is_hidden { " [hidden]" } else { "" };
                    let effort_opt = app.preview_effort_opt(model);

                    let right_spans: Vec<Span<'static>> = if let Some(eff) = effort_opt {
                        if selected {
                            let padded_w: usize = model
                                .supported_efforts
                                .iter()
                                .enumerate()
                                .map(|(ei, e)| {
                                    (if ei > 0 { 1 } else { 0 })
                                        + e.pill_label(compact_pills).width()
                                        + 2
                                })
                                .sum();
                            let use_padded = model.supported_efforts.len() <= 4
                                || inner_w.saturating_sub(2 + hidden_tag.width() + padded_w + 2)
                                    >= 16;
                            let mut spans = Vec::new();
                            for (ei, e) in model.supported_efforts.iter().enumerate() {
                                if ei > 0 {
                                    spans.push(Span::raw(" "));
                                }
                                let lbl = e.pill_label(compact_pills);
                                let chip = if use_padded {
                                    format!(" {lbl} ")
                                } else {
                                    lbl.to_string()
                                };
                                if *e == eff {
                                    spans.push(Span::styled(
                                        chip,
                                        th.active_bar_style()
                                            .add_modifier(Modifier::REVERSED | Modifier::BOLD),
                                    ));
                                } else {
                                    spans.push(Span::styled(chip, th.modal_muted_style()));
                                }
                            }
                            spans
                        } else {
                            vec![Span::styled(
                                format!("[{}]", eff.as_str()),
                                th.modal_muted_style(),
                            )]
                        }
                    } else {
                        vec![Span::styled("—", th.modal_muted_style())]
                    };
                    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
                    let label_budget = inner_w
                        .saturating_sub(2 + hidden_tag.width() + right_w + 2);
                    let model_label = truncate_chars(&clean_model_name(model), label_budget);
                    let used_w = 2 + model_label.width() + hidden_tag.width() + right_w;
                    let pad_w = inner_w.saturating_sub(used_w);

                    let mut line_spans = vec![
                        prefix_span,
                        Span::raw(model_label),
                        Span::styled(
                            hidden_tag.to_string(),
                            Style::default().fg(to_ratatui_color(p.alert_amber)),
                        ),
                        Span::raw(" ".repeat(pad_w)),
                    ];
                    line_spans.extend(right_spans);
                    lines.push(Line::from(line_spans).style(st));
                }
            }
        }
    }

    if lines.is_empty() {
        let diag = if app.models.is_empty() {
            "  No models loaded from hub."
        } else if !app.picker.query.is_empty() {
            "  No models match current filter."
        } else {
            "  No visible entries (press c to configure)."
        };
        lines.push(Line::from(Span::styled(diag, th.modal_muted_style())));
    }

    let visible_slice = picker_model_scroll_slice(
        &lines,
        sel_line_idx,
        scroll_top_idx,
        chunks[3].height as usize,
    );
    frame.render_widget(
        Paragraph::new(visible_slice.to_vec()).style(th.modal_style()),
        chunks[3],
    );

    render_modal_divider(frame, modal, chunks[4].y, th);

    let footer_raw = if app.picker_config_mode {
        "CONFIG: Tab/h/l models/providers · Space hide/show · J/K move · R reset · Enter done"
    } else {
        "j/k nav  J/K order  h/l effort  / find  c cfg  Enter  q"
    };
    let footer = truncate_chars(footer_raw, chunks[5].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, th.modal_muted_style())))
            .style(th.modal_style()),
        chunks[5],
    );

    if let Some(u_rect) = usage_rect {
        let gemini_line = quota_hud_line(app, "gemini", "Gemini", now_ms);
        let claude_line = quota_hud_line(app, "claude", "Claude", now_ms);
        if u_rect.height >= 5 {
            let u_inner = render_rounded_modal_frame(frame, u_rect, "Usage", th, false);
            let clock = format_hhmm(now_ms);
            let status_line = Line::from(vec![
                Span::styled("Status ", th.modal_muted_style()),
                Span::styled(
                    format!("{} session(s) · {clock}", app.sessions.len()),
                    th.modal_muted_style(),
                ),
            ]);
            frame.render_widget(
                Paragraph::new(vec![gemini_line, claude_line, status_line]).style(th.modal_style()),
                u_inner,
            );
        } else if u_rect.height >= 2 {
            frame.render_widget(ratatui::widgets::Clear, u_rect);
            frame.render_widget(
                Paragraph::new(vec![gemini_line, claude_line]).style(th.modal_style()),
                u_rect,
            );
        }
    }
}

fn render_inbox_overlay(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 68, 66, 42, 10);
    let inner = render_rounded_modal_frame(frame, modal, &format!("Toast Inbox ({})", app.toast_inbox.len()), th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let sel = app.inbox_selected_idx.min(app.toast_inbox.len().saturating_sub(1));
    let (start, slice) = slice_visible_window(&app.toast_inbox, sel, chunks[0].height as usize);
    let mut lines = Vec::new();
    for (off, rec) in slice.iter().enumerate() {
        let idx = start + off;
        let st = if idx == sel { th.selected_style() } else { th.modal_style() };
        let status = if rec.resolved { "✓" } else { "●" };
        lines.push(Line::from(vec![Span::styled("▎", Style::default().fg(th.toast_color(rec.severity))), Span::raw(format!(" {status} {} — {}", strip_ansi_and_controls(&rec.title), strip_ansi_and_controls(&rec.body)))]).style(st));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("Inbox empty", th.modal_muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(Paragraph::new(Line::from(Span::styled("Enter run action · Esc close", th.modal_muted_style()))).style(th.modal_style()), chunks[1]);
}

fn render_leader_overlay(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 58, 56, 44, 12);
    let pin_badge = if app.leader_pinned { " [PINNED]" } else { "" };
    let filter_tag = app.leader_group_filter.map(|g| format!(" · group {g}")).unwrap_or_default();
    let inner = render_rounded_modal_frame(frame, modal, &format!("Leader (Alt+Space){pin_badge}{filter_tag}"), th, true);
    let mut lines = vec![Line::from(Span::styled("1 Sessions · 2 Panes · 3 Actions · ? Pin", th.modal_muted_style())), Line::from("")];
    let g = app.leader_group_filter;
    if g.is_none() || g == Some(1) {
        lines.push(Line::from(Span::styled("[1] SESSIONS", th.repo_header_style())));
        lines.push(Line::from(" s  Session Switcher (Alt+S)   n  New Session (Alt+N)"));
        lines.push(Line::from(" w  Web Chats (Alt+W)          j/k Cycle (Alt+J/K)"));
    }
    if g.is_none() || g == Some(2) {
        lines.push(Line::from(Span::styled("[2] PANES", th.repo_header_style())));
        lines.push(Line::from(" h  Focus Left (Alt+H)         l  Focus Margin (Alt+L)"));
        lines.push(Line::from(" b  Toggle /btw (Alt+B)        f  Fullscreen /btw (Alt+F)"));
    }
    if g.is_none() || g == Some(3) {
        lines.push(Line::from(Span::styled("[3] ACTIONS & WEB TASK", th.repo_header_style())));
        lines.push(Line::from(" p  Model Picker (Alt+P)       i  Toast Inbox (Alt+I)"));
        lines.push(Line::from(" a  Allow (Alt+A)   d  Deny/Del (Alt+D)   z  Undo (Alt+Z)"));
    }
    if g.is_none() {
        lines.push(Line::from(Span::styled("[4] HELP", th.repo_header_style())));
        lines.push(Line::from(" ?  Pin/Unpin hints            K  Keymap Reference   q Quit"));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_keymap_help_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 64, 62, 44, 12);
    let inner = render_rounded_modal_frame(frame, modal, "Keymap Reference", th, true);
    let km = &app.config.keymaps;
    let lines = vec![
        Line::from(format!("Leader:       {}", km.leader_mode)),
        Line::from(format!("Switcher:     {}", km.switch_sessions)),
        Line::from(format!("Model picker: {}", km.model_picker)),
        Line::from(format!("New session:  {}", km.new_session)),
        Line::from(format!("Web chats:    {}", km.web_chats)),
        Line::from(format!("Toast inbox:  {}", km.toast_inbox)),
        Line::from(format!("Focus left:   {}", km.focus_sessions_sidebar)),
        Line::from(format!("Focus right:  {}", km.focus_margin_sidebar)),
        Line::from(format!("Toggle /btw:  {}", km.toggle_btw)),
        Line::from(format!("Full /btw:    {}", km.fullscreen_btw)),
        Line::from(Span::styled("Esc close", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_elicitation_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let modal = centered_rect(area, 68, 62, 44, 12);
    let title = app.pending_elicitations.first().map(|r| r.title.as_str()).unwrap_or("Elicitation");
    let inner = render_rounded_modal_frame(frame, modal, title, th, true);
    let mut lines = Vec::new();
    let mut active_cursor: Option<(u16, u16)> = None;
    if let Some(req) = app.pending_elicitations.first() {
        lines.push(Line::from(Span::styled(req.message.clone(), th.modal_muted_style())));
        if let Some(ref url) = req.url {
            lines.push(Line::from(Span::styled(format!("URL: {url}"), Style::default().fg(to_ratatui_color(p.accent_primary)))));
        }
        lines.push(Line::from(""));
        for (idx, field) in req.fields.iter().enumerate() {
            let active = idx == app.elic_field_idx;
            let st = if active { th.selected_style() } else { th.modal_style() };
            let req_mark = if field.required { "*" } else { "" };
            let val_str = match &field.kind {
                ElicitFieldKind::Boolean => {
                    let b = app.elic_values.get(&field.name).and_then(|v| v.as_bool()).unwrap_or(false);
                    if b { "[x] true".into() } else { "[ ] false".into() }
                }
                ElicitFieldKind::Enum { options, .. } => {
                    let cur = app.elic_values.get(&field.name).and_then(|v| v.as_str()).unwrap_or_else(|| options.first().map(String::as_str).unwrap_or(""));
                    format!("< {cur} >")
                }
                _ => {
                    let shown = if active && !app.elic_text_editor.is_empty() {
                        app.elic_text_editor.text().to_string()
                    } else {
                        app.elic_values.get(&field.name).and_then(|v| v.as_str()).unwrap_or("").to_string()
                    };
                    if active {
                        let label_part = format!("{}{} ({}): ", field.label, req_mark, field.name);
                        let row_y = inner.y + lines.len() as u16;
                        let col_x = inner.x + (label_part.width() + shown.width()) as u16;
                        active_cursor = Some((col_x.min(inner.x + inner.width.saturating_sub(1)), row_y));
                    }
                    shown
                }
            };
            lines.push(Line::from(format!("{}{} ({}): {val_str}", field.label, req_mark, field.name)).style(st));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled("Tab/↑↓ field · Space toggle · Enter submit · Esc cancel", th.modal_muted_style())));
    } else {
        lines.push(Line::from(Span::styled("No pending elicitation", th.modal_muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if let Some((cx, cy)) = active_cursor && cy < inner.y + inner.height {
        frame.set_cursor_position((cx, cy));
    }
}

fn render_topics_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 60, 56, 40, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Session Topics", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default().direction(Direction::Vertical).constraints([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let topics = app.active_summary().map(|s| s.margin.topics.as_slice()).unwrap_or(&[]);
    let mut lines = Vec::new();
    if topics.is_empty() {
        lines.push(Line::from(Span::styled("No topics recorded", th.modal_muted_style())));
    } else {
        let sel = app.topics_cursor_idx.min(topics.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(topics, sel, chunks[0].height as usize);
        for (off, t) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            lines.push(Line::from(format!("{} {t}", if i == sel { "▸" } else { " " })).style(st));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(Paragraph::new(Line::from(Span::styled("Esc close", th.modal_muted_style()))).style(th.modal_style()), chunks[1]);
}

fn render_used_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 64, 60, 42, 10);
    let (cat, _cnt, _ag, _new) = app.canonical_used_row_summary(app.used_cursor_idx);
    let inner = render_rounded_modal_frame(frame, modal, &format!("Used · {cat}"), th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default().direction(Direction::Vertical).constraints([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let items = app.active_used_items();
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push(Line::from(Span::styled("No recorded items", th.modal_muted_style())));
    } else {
        let sel = app.used_item_cursor_idx.min(items.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(&items, sel, chunks[0].height as usize);
        for (off, (name, path)) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            let mark = if i == sel { "▸" } else { " " };
            lines.push(Line::from(format!("{mark} {name}  ({path})")).style(st));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(Paragraph::new(Line::from(Span::styled("@ insert path · y copy path · Esc close", th.modal_muted_style()))).style(th.modal_style()), chunks[1]);
}

fn render_confirm_delete_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 48, 28, 36, 7);
    let inner = render_rounded_modal_frame(frame, modal, "Confirm Delete", th, true);
    let prompt = if app.confirm_delete_targets.len() > 1 {
        format!("Delete {} selected sessions?", app.confirm_delete_targets.len())
    } else {
        let title = app
            .confirm_delete_targets
            .first()
            .or(app.confirm_delete_target.as_ref())
            .map(|(_, t)| t.as_str())
            .unwrap_or("session");
        format!("Delete \"{}\"?", strip_ansi_and_controls(title))
    };
    let lines = vec![
        Line::from(""),
        Line::from(prompt),
        Line::from(""),
        Line::from(Span::styled("[y] Delete   [n/Esc] Cancel", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_rename_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 52, 26, 36, 6);
    let inner = render_rounded_modal_frame(frame, modal, "Rename Session", th, true);
    let (ed_lines, _, ed_cur_col) = app.rename_editor.wrapped_lines((inner.width as usize).saturating_sub(2).max(4), 1);
    let shown = ed_lines.first().cloned().unwrap_or_default();
    let lines = vec![
        Line::from(""),
        Line::from(vec![Span::styled("› ", th.active_bar_style()), Span::raw(shown)]),
        Line::from(""),
        Line::from(Span::styled("Enter save · Esc cancel", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if inner.height >= 2 && inner.width > 3 {
        let cx = inner.x + 2 + (ed_cur_col as u16).min(inner.width.saturating_sub(3));
        frame.set_cursor_position((cx, inner.y + 1));
    }
}

fn render_attachment_preview_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 60, 48, 40, 9);
    let inner = render_rounded_modal_frame(frame, modal, "Attachment Preview", th, true);
    let mut lines = Vec::new();
    if let Some(att) = app.queued_attachments.get(app.preview_attachment_idx) {
        lines.push(Line::from(format!("File: {}", att.filename)));
        lines.push(Line::from(format!("MIME: {}", att.mime_type)));
        lines.push(Line::from(format!("Size: {} b64 bytes", att.base64_data.len())));
    } else {
        lines.push(Line::from(Span::styled("No attachment selected", th.modal_muted_style())));
    }
    lines.push(Line::from(Span::styled("Esc close", th.modal_muted_style())));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_saved_acp_sessions_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 68, 56, 44, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Saved ACP Sessions", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default().direction(Direction::Vertical).constraints([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let mut lines = Vec::new();
    if app.saved_acp_sessions.is_empty() {
        lines.push(Line::from(Span::styled("No saved ACP sessions", th.modal_muted_style())));
    } else {
        let sel = app.saved_sessions_cursor_idx.min(app.saved_acp_sessions.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(&app.saved_acp_sessions, sel, chunks[0].height as usize);
        for (off, entry) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            lines.push(Line::from(format!("{} {} ({})", if i == sel { "▸" } else { " " }, entry.title, entry.cwd)).style(st));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(Paragraph::new(Line::from(Span::styled("Enter load · Esc close", th.modal_muted_style()))).style(th.modal_style()), chunks[1]);
}
