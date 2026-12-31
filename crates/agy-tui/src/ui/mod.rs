pub mod chat_pane;
pub mod history_dock;
pub mod margin_dock;
pub mod modals;
pub mod question_dock;
pub mod session_board;
pub mod triage_sidebar;

use agy_protocol::session::{MAX_VISIBLE_TOASTS, ToastRecord, ToastSeverity};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[cfg(test)]
pub(crate) use crate::queries::catalog::preview_effort_opt;
use crate::queries::sessions::shortcuts_visible;
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{
    ClientViewState, FocusPane, FrameOutput, NOTIFICATION_TTL_MS, PaneDragSelection, RightDockMode,
    UiHitMap,
};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::quota_fmt::format_local_hhmm;
use crate::widgets::word_edit::{TextEditor, clamp_char_boundary};

pub const LABEL_COL: usize = 6;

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
    split_workspace_v6_with_widths(area, show_left, show_right, right_mode, leader_rail, None, None)
}

pub fn split_workspace_v6_with_widths(
    area: Rect,
    show_left: bool,
    show_right: bool,
    right_mode: RightDockMode,
    leader_rail: bool,
    custom_left_w: Option<u16>,
    custom_right_w: Option<u16>,
) -> WorkspaceSlotsV6 {
    let cols = area.width as u32;
    let min_center = 36u16;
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
                let mut lw = if effective_left {
                    custom_left_w
                        .map(|w| w.clamp(18, 80))
                        .unwrap_or(compact_w)
                } else {
                    0
                };
                let lrw = u16::from(effective_left);
                let mut rw = if let Some(crw) = custom_right_w {
                    crw.clamp(22, 90)
                } else {
                    let rem = avail_after_far.saturating_sub(lw + lrw + 1);
                    let cw = rem / 2;
                    rem.saturating_sub(cw)
                };
                let rrw = 1u16;
                let mut used = lw + lrw + rw + rrw;
                if avail_after_far < used + min_center {
                    let mut deficit = (used + min_center).saturating_sub(avail_after_far);
                    if rw > 22 {
                        let cut = deficit.min(rw - 22);
                        rw -= cut;
                        deficit -= cut;
                    }
                    if deficit > 0 && lw > 18 {
                        let cut = deficit.min(lw - 18);
                        lw -= cut;
                    }
                    used = lw + lrw + rw + rrw;
                }
                let cw = avail_after_far.saturating_sub(used);
                (lw, lrw, cw, rrw, rw)
            } else {
                let both = effective_left && show_right;
                let mut lw = if effective_left {
                    custom_left_w.map(|w| w.clamp(18, 80)).unwrap_or_else(|| {
                        if both {
                            ((cols * 23) / 100).clamp(26, 34) as u16
                        } else {
                            ((cols * 24) / 100).clamp(26, 36) as u16
                        }
                    })
                } else {
                    0
                };
                let mut rw = if show_right {
                    custom_right_w.map(|w| w.clamp(22, 90)).unwrap_or_else(|| {
                        if both {
                            ((cols * 23) / 100).clamp(31, 36) as u16
                        } else {
                            ((cols * 26) / 100).clamp(31, 44) as u16
                        }
                    })
                } else {
                    0
                };
                let lrw = u16::from(effective_left);
                let rrw = u16::from(show_right);
                let mut used = lw + lrw + rw + rrw;
                if avail_after_far < used + min_center {
                    let mut deficit = (used + min_center).saturating_sub(avail_after_far);
                    if rw > 22 {
                        let cut = deficit.min(rw - 22);
                        rw -= cut;
                        deficit -= cut;
                    }
                    if deficit > 0 && lw > 18 {
                        let cut = deficit.min(lw - 18);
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
        let default_rw = ((cols * 28) / 100).clamp(28, 34) as u16;
        let max_rw = area.width.saturating_sub(min_center + 1);
        let right_w = custom_right_w
            .map(|w| w.clamp(22, 90))
            .unwrap_or(default_rw)
            .min(max_rw);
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

pub fn render(
    frame: &mut Frame,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    theme: &ThemeStyles,
    now_ms: u64,
) -> FrameOutput {
    let mut hit_map = UiHitMap::default();
    let mut chat_max_scroll = None;
    let mut margin_max_scroll = None;
    let mut history_max_scroll = None;
    let mut history_prompt_count = None;
    let mut btw_max_scroll = None;
    let mut left_max_scroll = None;
    let mut left_row_count = None;
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return FrameOutput {
            hit_map,
            chat_max_scroll,
            margin_max_scroll,
            history_max_scroll,
            history_prompt_count,
            btw_max_scroll,
            left_max_scroll,
            left_row_count,
        };
    }
    hit_map.frame_width = area.width;

    frame.render_widget(Paragraph::new("").style(theme.canvas_style()), area);

    let leader_rail_visible = view.leader_pinned
        && !modal.is_leader()
        && area.width >= 106
        && !view.fullscreen_btw
        && !view.fullscreen_board;

    if view.fullscreen_board {
        session_board::render_session_board(
            frame,
            area,
            replica,
            view,
            theme,
            now_ms,
            &mut hit_map,
        );
    } else if view.fullscreen_btw {
        btw_max_scroll = Some(margin_dock::render_fullscreen_btw(
            frame,
            area,
            replica,
            view,
            modal,
            theme,
            now_ms,
            &mut hit_map,
        ));
    } else {
        let slots = split_workspace_v6_with_widths(
            area,
            view.show_left_sidebar,
            view.show_right_dock,
            view.right_dock_mode,
            leader_rail_visible,
            view.ui_config.session_mux.sidebar_width,
            view.ui_config.margin_overview.sidebar_width,
        );
        hit_map.slot_left = slots.left;
        hit_map.slot_center = slots.center;
        hit_map.slot_right = slots.right;
        hit_map.left_rule_rect = slots.left_rule;
        hit_map.right_rule_rect = slots.right_rule;
        if let Some(left) = slots.left {
            let (max_sc, rows) = triage_sidebar::render_triage_sidebar(
                frame,
                left,
                replica,
                view,
                modal,
                theme,
                now_ms,
                &mut hit_map,
            );
            left_max_scroll = Some(max_sc);
            left_row_count = Some(rows);
        }
        if let Some(lr) = slots.left_rule {
            let active = view.focus == FocusPane::LeftSessions
                || (!modal.is_open()
                    && view.divider_drag == Some(crate::state::view::DividerDragSide::Left));
            render_vertical_rule(frame, lr, theme.rule_style(active));
        }
        if let Some(rr) = slots.right_rule {
            let active = view.focus == FocusPane::RightDock
                || (!modal.is_open()
                    && view.divider_drag == Some(crate::state::view::DividerDragSide::Right));
            render_vertical_rule(frame, rr, theme.rule_style(active));
        }
        if let Some(right) = slots.right {
            // Render center chat before right dock so History reads same-frame turn spans.
            chat_max_scroll = chat_pane::render_center_chat(
                frame,
                slots.center,
                replica,
                view,
                modal,
                theme,
                now_ms,
                false,
                &mut hit_map,
            );
            let metrics = margin_dock::render_right_dock(
                frame,
                right,
                replica,
                view,
                modal,
                theme,
                now_ms,
                &mut hit_map,
            );
            margin_max_scroll = metrics.margin_max_scroll;
            history_max_scroll = metrics.history_max_scroll;
            history_prompt_count = metrics.history_prompt_count;
            btw_max_scroll = metrics.btw_max_scroll;
        } else {
            let inline_quota = view.show_right_dock && area.height >= 16;
            chat_max_scroll = chat_pane::render_center_chat(
                frame,
                slots.center,
                replica,
                view,
                modal,
                theme,
                now_ms,
                inline_quota,
                &mut hit_map,
            );
        }
        if let Some(frr) = slots.far_right_rule {
            render_vertical_rule(frame, frr, theme.rule_style(false));
        }
        if let Some(fr) = slots.far_right {
            modals::render_far_right_leader_rail(
                frame,
                fr,
                replica,
                view,
                modal,
                theme,
                &mut hit_map,
            );
        }
    }

    if view.drag_selection.is_dragged() {
        apply_drag_highlight(frame, &view.drag_selection, &hit_map);
    }

    if !modal.is_open() && !view.fullscreen_board {
        if let Some(ref hov) = view.hovered_link {
            apply_hovered_link_highlight(frame, hov, theme);
        }
        render_link_hover_tooltip(frame, area, replica, view, theme, now_ms);
    }

    if !modal.is_open() {
        render_copy_tooltip(frame, area, view, theme, now_ms, &mut hit_map);
    }

    modals::render_modal(
        frame,
        area,
        replica,
        view,
        modal,
        theme,
        now_ms,
        leader_rail_visible,
        &mut hit_map,
    );

    FrameOutput {
        hit_map,
        chat_max_scroll,
        margin_max_scroll,
        history_max_scroll,
        history_prompt_count,
        btw_max_scroll,
        left_max_scroll,
        left_row_count,
    }
}

fn apply_drag_highlight(frame: &mut Frame, sel: &PaneDragSelection, hit_map: &UiHitMap) {
    let pane_idx = ClientViewState::pane_index(sel.pane);
    let rect = hit_map.pane_rects[pane_idx];
    if rect.width == 0
        || rect.height == 0
        || rect.x != sel.bounds.x
        || rect.width != sel.bounds.width
    {
        return;
    }
    let vis_start = hit_map.pane_visible_start[pane_idx];
    let buf = frame.buffer_mut();
    let max_x = rect.x.saturating_add(rect.width).min(buf.area.width);
    let max_y = rect.y.saturating_add(rect.height).min(buf.area.height);
    for y in rect.y..max_y {
        for x in rect.x..max_x {
            if sel.contains_cell_at_in(rect, x, y, vis_start) {
                buf[(x, y)].modifier.insert(Modifier::REVERSED);
            }
        }
    }
}

pub(crate) fn inner_h_margin(area: Rect) -> Rect {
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

pub(crate) fn trunc_to_width(s: &str, max_w: usize) -> String {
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

pub(crate) fn truncate_chars(s: &str, max_w: usize) -> String {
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

pub(crate) fn slice_visible_window<T>(
    items: &[T],
    selected_idx: usize,
    viewport_h: usize,
) -> (usize, &[T]) {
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

pub(crate) fn render_rounded_modal_frame(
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

pub(crate) fn render_modal_divider(frame: &mut Frame, modal: Rect, y: u16, th: &ThemeStyles) {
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

pub(crate) fn line_plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|sp| sp.content.as_ref()).collect()
}

pub(crate) fn render_vertical_rule(frame: &mut Frame, area: Rect, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines: Vec<Line> = (0..area.height).map(|_| Line::from("│")).collect();
    frame.render_widget(Paragraph::new(lines).style(style), area);
}

pub(crate) fn render_horizontal_rule(frame: &mut Frame, area: Rect, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rule = "─".repeat(area.width as usize);
    frame.render_widget(Paragraph::new(rule).style(style), area);
}

pub(crate) fn centered_rect(area: Rect, pct_w: u16, pct_h: u16, min_w: u16, min_h: u16) -> Rect {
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

pub(crate) fn active_work_elapsed_ms(
    s: &agy_protocol::session::SessionSummaryLite,
    now_ms: u64,
) -> u64 {
    s.accumulated_work_ms
        .saturating_add(s.started_work_at_ms.map_or(0, |st| now_ms.saturating_sub(st)))
}

pub(crate) fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

pub(crate) fn format_token_count(tok: u64) -> String {
    if tok < 1_000 {
        format!("{tok}")
    } else if tok < 100_000 {
        format!("{:.1}k", tok as f64 / 1_000.0)
    } else {
        format!("{}k", (tok + 500) / 1_000)
    }
}

pub(crate) fn format_elapsed(started_ms: Option<u64>, now_ms: u64) -> String {
    let Some(st) = started_ms else {
        return "0s".to_string();
    };
    format_duration_ms(now_ms.saturating_sub(st))
}

pub(crate) fn format_quota_clock(replica: &ReplicaStore, now_ms: u64) -> String {
    let ts = if replica.quota.fetched_at_ms > 0 {
        replica.quota.fetched_at_ms
    } else {
        now_ms
    };
    format_local_hhmm(ts)
}

pub(crate) fn wrap_display_width(text: &str, width: usize, max_lines: usize) -> Vec<String> {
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

pub(crate) fn render_editor_lines_with_visual(
    editor: &TextEditor,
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
    let cur = clamp_char_boundary(&editor.text, editor.cursor);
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
                    let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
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

pub(crate) fn notification_fade_and_ratio(
    start_ms: u64,
    expires_at_ms: u64,
    now_ms: u64,
) -> (f64, f64) {
    let rem_ms = expires_at_ms.saturating_sub(now_ms);
    let total_ms = expires_at_ms.saturating_sub(start_ms).max(1);
    let bar_ratio = (rem_ms as f64 / total_ms as f64).clamp(0.0, 1.0);
    let fade_linear = if rem_ms >= NOTIFICATION_TTL_MS {
        1.0
    } else {
        (rem_ms as f64 / NOTIFICATION_TTL_MS as f64).clamp(0.0, 1.0)
    };
    let fade_alpha = fade_linear.sqrt();
    (bar_ratio, fade_alpha)
}

fn toast_surface_style_faded(
    th: &ThemeStyles,
    fg: crate::widgets::dms_theme::RgbColor,
    fade_alpha: f64,
) -> Style {
    if th.palette.no_bg {
        let mut s = Style::default().fg(to_ratatui_color(fg));
        if fade_alpha < 0.74 {
            s = s.add_modifier(Modifier::DIM);
        }
        s
    } else {
        let canvas = th.palette.canvas_bg;
        Style::default()
            .fg(to_ratatui_color(canvas.mix(fg, fade_alpha)))
            .bg(to_ratatui_color(canvas))
    }
}

fn toast_severity_rgb(
    th: &ThemeStyles,
    severity: ToastSeverity,
) -> crate::widgets::dms_theme::RgbColor {
    match severity {
        ToastSeverity::Info => th.palette.accent_primary,
        ToastSeverity::Success => th.palette.alert_green,
        ToastSeverity::Warning => th.palette.alert_amber,
        ToastSeverity::ActionRequired => th.palette.accent_secondary,
        ToastSeverity::Error => th.palette.alert_red,
    }
}

fn render_toast_bottom_line(
    th: &ThemeStyles,
    inner_w: usize,
    bstyle: Style,
    fade_alpha: f64,
    timer_bar_opt: Option<(usize, usize)>,
) -> Line<'static> {
    if let Some((filled, empty)) = timer_bar_opt {
        let track_style = toast_surface_style_faded(th, th.palette.rule_fg, fade_alpha);
        Line::from(vec![
            Span::styled("╰", bstyle),
            Span::styled("━".repeat(filled), bstyle.add_modifier(Modifier::BOLD)),
            Span::styled("─".repeat(empty), track_style),
            Span::styled("╯", bstyle),
        ])
    } else {
        Line::from(vec![
            Span::styled("╰", bstyle),
            Span::styled("─".repeat(inner_w), bstyle),
            Span::styled("╯", bstyle),
        ])
    }
}

fn toast_timer_bar(
    start_ms: u64,
    expires_at_ms: u64,
    now_ms: u64,
    inner_w: usize,
) -> (usize, usize, f64) {
    let (ratio, alpha) = notification_fade_and_ratio(start_ms, expires_at_ms, now_ms);
    let rem_ms = expires_at_ms.saturating_sub(now_ms);
    let filled = if inner_w == 0 {
        0
    } else {
        ((ratio * inner_w as f64).ceil() as usize).clamp(usize::from(rem_ms > 0), inner_w)
    };
    (filled, inner_w.saturating_sub(filled), alpha)
}

fn newest_timed_toast_bar(
    unresolved: &[&ToastRecord],
    now_ms: u64,
    inner_w: usize,
) -> (Option<(usize, usize)>, f64) {
    if !unresolved.iter().all(|t| t.expires_at_ms.is_some()) {
        return (None, 1.0);
    }
    let Some(newest) = unresolved
        .iter()
        .max_by_key(|t| t.expires_at_ms.unwrap_or(0))
    else {
        return (None, 1.0);
    };
    let exp = newest.expires_at_ms.unwrap();
    let raw_start = newest.updated_at_ms.max(newest.created_at_ms);
    let start = if raw_start < exp {
        raw_start
    } else {
        exp.saturating_sub(NOTIFICATION_TTL_MS)
    };
    let (filled, empty, alpha) = toast_timer_bar(start, exp, now_ms, inner_w);
    (Some((filled, empty)), alpha)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_toasts(
    frame: &mut Frame,
    transcript_area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let show_keys = shortcuts_visible(view, modal);
    let suppress_elicit_toasts = matches!(modal, AppModal::Elicitation { .. })
        || (!view.fullscreen_btw
            && !view.fullscreen_board
            && question_dock::active_collapsed_elicitation(replica, view).is_some());
    let unresolved: Vec<&ToastRecord> = replica
        .active_toasts
        .iter()
        .chain(view.local_toasts.iter())
        .filter(|t| {
            !t.resolved
                && t.expires_at_ms.is_none_or(|exp| now_ms < exp)
                && !(suppress_elicit_toasts
                    && t.dedupe_key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("elicit:")))
        })
        .collect();
    if unresolved.is_empty() || transcript_area.width < 10 || transcript_area.height == 0 {
        return;
    }

    if transcript_area.height < 3 {
        let is_single_copy = unresolved.len() == 1
            && unresolved[0].severity == ToastSeverity::Success
            && unresolved[0].dedupe_key.as_deref() == Some("clipboard_copy");
        let raw_label = if is_single_copy {
            " ✓ Copied ".to_string()
        } else {
            format!(" {} alerts ", unresolved.len())
        };
        let label_fit = trunc_to_width(&raw_label, transcript_area.width.saturating_sub(2) as usize);
        let pill = format!("╭{label_fit}╮");
        let w = (pill.width() as u16).min(transcript_area.width);
        let (_, alpha) = newest_timed_toast_bar(&unresolved, now_ms, 0);
        let pill_rgb = if is_single_copy {
            p.alert_green
        } else {
            p.accent_secondary
        };
        let bstyle = toast_surface_style_faded(th, pill_rgb, alpha);
        let txt_style = toast_surface_style_faded(th, p.text_primary, alpha)
            .add_modifier(Modifier::BOLD);
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(w),
            y: transcript_area.y,
            width: w,
            height: 1,
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("╭", bstyle),
                Span::styled(label_fit, txt_style),
                Span::styled("╮", bstyle),
            ])),
            rect,
        );
        hit_map.toast_rects.push(rect);
        return;
    }

    if transcript_area.height < 6 && unresolved.len() > 1 {
        let title_raw = format!(" ● {} alerts ", unresolved.len());
        let body_raw = if show_keys {
            "Alt+I inbox"
        } else {
            "Active notices"
        };
        let right_margin = u16::from(transcript_area.width > 14);
        let max_w = 44u16
            .min(transcript_area.width.saturating_sub(right_margin * 2))
            .max(10)
            .min(transcript_area.width);
        let min_w = 18u16.min(max_w);
        let natural_w = (2 + title_raw.width() + 2).max(2 + body_raw.width() + 2);
        let strip_w = (natural_w as u16).clamp(min_w, max_w);
        let inner_w = strip_w.saturating_sub(2) as usize;
        let (timer_bar_opt, fade_alpha) = newest_timed_toast_bar(&unresolved, now_ms, inner_w);
        let bstyle = toast_surface_style_faded(th, p.accent_secondary, fade_alpha);
        let bg_style = toast_surface_style_faded(th, p.text_primary, fade_alpha);
        let body_style = toast_surface_style_faded(th, p.text_muted, fade_alpha);
        let max_title_w = inner_w.saturating_sub(1);
        let title_str = trunc_to_width(&title_raw, max_title_w);
        let dashes = inner_w.saturating_sub(1 + title_str.width());
        let body_fit = trunc_to_width(body_raw, inner_w.saturating_sub(2));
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
                Span::styled(format!(" {body_fit}{} ", " ".repeat(pad)), body_style),
                Span::styled("│", bstyle),
            ]),
            render_toast_bottom_line(th, inner_w, bstyle, fade_alpha, timer_bar_opt),
        ];
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(strip_w + right_margin),
            y: transcript_area.y,
            width: strip_w,
            height: 3,
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).style(bg_style), rect);
        hit_map.toast_rects.push(rect);
        return;
    }

    let mut y = if transcript_area.y == 0 || transcript_area.height < 7 {
        transcript_area.y
    } else {
        transcript_area.y + 1
    };
    let right_margin = u16::from(transcript_area.width > 14);
    let max_w = 44u16
        .min(transcript_area.width.saturating_sub(right_margin * 2))
        .max(10)
        .min(transcript_area.width);
    let min_w = 18u16.min(max_w);

    for toast in unresolved.iter().rev().take(MAX_VISIBLE_TOASTS) {
        if y + 3 > transcript_area.y + transcript_area.height {
            break;
        }
        let repeat = if toast.repeat_count > 1 {
            format!(" ×{}", toast.repeat_count)
        } else {
            String::new()
        };
        let prog = toast
            .progress_pct
            .map(|pct| format!(" {pct}%"))
            .unwrap_or_default();
        let clean_title = strip_ansi_and_controls(&toast.title);
        let clean_body = strip_ansi_and_controls(&toast.body);
        let prefix = if toast.severity == ToastSeverity::Success {
            " ✓ "
        } else {
            " ● "
        };
        let suffix = format!("{prog}{repeat} ");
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
        let natural_title_w = 2 + prefix.width() + clean_title.width() + suffix.width() + 2;
        let natural_body_w = 2 + body_raw.width() + 2;
        let strip_w = (natural_title_w.max(natural_body_w) as u16).clamp(min_w, max_w);
        let inner_w = strip_w.saturating_sub(2) as usize;
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(strip_w + right_margin),
            y,
            width: strip_w,
            height: 3,
        };
        let sev_rgb = toast_severity_rgb(th, toast.severity);
        let (timer_bar_opt, fade_alpha) = if let Some(exp) = toast.expires_at_ms {
            let raw_start = toast.updated_at_ms.max(toast.created_at_ms);
            let start = if raw_start < exp {
                raw_start
            } else {
                exp.saturating_sub(NOTIFICATION_TTL_MS)
            };
            let (filled, empty, alpha) = toast_timer_bar(start, exp, now_ms, inner_w);
            (Some((filled, empty)), alpha)
        } else {
            (None, 1.0)
        };
        let bstyle = toast_surface_style_faded(th, sev_rgb, fade_alpha);
        let bg_style = toast_surface_style_faded(th, p.text_primary, fade_alpha);
        let body_style = toast_surface_style_faded(th, p.text_muted, fade_alpha);
        let max_title_w = inner_w.saturating_sub(1);
        let avail_title = max_title_w.saturating_sub(prefix.width() + suffix.width());
        let title_str = trunc_to_width(
            &format!("{prefix}{}{suffix}", trunc_to_width(&clean_title, avail_title)),
            max_title_w,
        );
        let dashes = inner_w.saturating_sub(1 + title_str.width());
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
                Span::styled(format!(" {body_fit}{} ", " ".repeat(pad)), body_style),
                Span::styled("│", bstyle),
            ]),
            render_toast_bottom_line(th, inner_w, bstyle, fade_alpha, timer_bar_opt),
        ];
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).style(bg_style), rect);
        hit_map.toast_rects.push(rect);
        y += 3;
    }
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
    for ch in rev_chars {
        out.push(ch);
    }
    out
}

pub fn format_link_hover_text(
    target: &crate::markdown::LinkTarget,
    cwd: &str,
    home: Option<&std::path::Path>,
) -> String {
    crate::terminal_io::format_link_display_text(target, cwd, home)
}

fn apply_hovered_link_highlight(
    frame: &mut Frame,
    hov: &crate::state::view::HoveredLink,
    th: &ThemeStyles,
) {
    let buf = frame.buffer_mut();
    let min_x = hov.rect.x.max(hov.bounds.x).max(buf.area.x);
    let min_y = hov.rect.y.max(hov.bounds.y).max(buf.area.y);
    let max_x = hov
        .rect
        .x
        .saturating_add(hov.rect.width)
        .min(hov.bounds.x.saturating_add(hov.bounds.width))
        .min(buf.area.x.saturating_add(buf.area.width));
    let max_y = hov
        .rect
        .y
        .saturating_add(hov.rect.height)
        .min(hov.bounds.y.saturating_add(hov.bounds.height))
        .min(buf.area.y.saturating_add(buf.area.height));
    let sel_bg = to_ratatui_color(th.palette.selected_bg);
    for y in min_y..max_y {
        for x in min_x..max_x {
            let cell = &mut buf[(x, y)];
            cell.modifier.insert(Modifier::UNDERLINED);
            if th.palette.no_bg {
                cell.modifier.insert(Modifier::REVERSED);
            } else {
                cell.bg = sel_bg;
            }
        }
    }
}

fn render_link_hover_tooltip(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
) {
    let Some(ref hov) = view.hovered_link else {
        return;
    };
    if view
        .copy_tooltip
        .as_ref()
        .is_some_and(|t| now_ms < t.expires_at_ms)
        || view.drag_selection.is_dragged()
        || area.width < 12
        || area.height == 0
    {
        return;
    }
    let cwd = crate::queries::sessions::active_cwd(replica, view);
    let raw_path = strip_ansi_and_controls(&format_link_hover_text(
        &hov.target,
        cwd,
        view.home_dir.as_deref(),
    ))
    .replace(['\n', '\r', '\t'], " ");
    if raw_path.is_empty() {
        return;
    }
    let bstyle = th.border_style(true, true);
    let mstyle = th.modal_style();
    let path_style = mstyle;
    let hint_style = th.modal_muted_style();

    let (dom_x, dom_w) = if hov.bounds.width >= 12
        && hov.bounds.x >= area.x
        && hov.bounds.x.saturating_add(hov.bounds.width) <= area.x.saturating_add(area.width)
    {
        (hov.bounds.x, hov.bounds.width)
    } else {
        (area.x, area.width)
    };
    let (dom_y, dom_h) = if hov.bounds.height >= 1
        && hov.bounds.y >= area.y
        && hov.bounds.y.saturating_add(hov.bounds.height) <= area.y.saturating_add(area.height)
    {
        (hov.bounds.y, hov.bounds.height)
    } else {
        (area.y, area.height)
    };

    if area.height < 3 {
        let max_inner = dom_w.saturating_sub(2) as usize;
        let path_fit = truncate_path_left(&format!(" {raw_path} "), max_inner);
        let box_w = (path_fit.width() as u16 + 2).min(dom_w);
        let x = hov
            .rect
            .x
            .clamp(dom_x, dom_x + dom_w.saturating_sub(box_w));
        let y = hov
            .rect
            .y
            .clamp(dom_y, dom_y + dom_h.saturating_sub(1));
        let rect = Rect {
            x,
            y,
            width: box_w,
            height: 1,
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("╭", bstyle),
                Span::styled(path_fit, path_style),
                Span::styled("╮", bstyle),
            ]))
            .style(mstyle),
            rect,
        );
        return;
    }

    let hint_text = if hov.can_open {
        " · open · r-click copy"
    } else {
        " · toggle · r-click copy"
    };
    let max_box_w = dom_w.clamp(12, 96);
    let max_content_w = max_box_w.saturating_sub(4) as usize;
    let show_hint = raw_path.width() + hint_text.width() <= max_content_w;
    let natural_content_w = if show_hint {
        raw_path.width() + hint_text.width()
    } else {
        raw_path.width()
    };
    let box_w = ((natural_content_w + 4) as u16).clamp(12.min(dom_w), max_box_w);
    let inner_w = box_w.saturating_sub(2) as usize;
    let content_w = inner_w.saturating_sub(2);
    let path_fit = if show_hint {
        raw_path
    } else {
        truncate_path_left(&raw_path, content_w)
    };
    let used_w = path_fit.width() + if show_hint { hint_text.width() } else { 0 };
    let pad = content_w.saturating_sub(used_w);

    let x = hov
        .rect
        .x
        .clamp(dom_x, dom_x + dom_w.saturating_sub(box_w));
    let y = if hov.rect.y >= dom_y.saturating_add(3) {
        hov.rect.y.saturating_sub(3)
    } else if hov.rect.y.saturating_add(4) <= dom_y.saturating_add(dom_h) {
        hov.rect.y.saturating_add(1)
    } else {
        hov.rect
            .y
            .clamp(dom_y, dom_y + dom_h.saturating_sub(3))
    };

    let mut mid_spans = vec![
        Span::styled("│", bstyle),
        Span::styled(" ", mstyle),
        Span::styled(path_fit, path_style),
    ];
    if show_hint {
        mid_spans.push(Span::styled(hint_text, hint_style));
    }
    mid_spans.push(Span::styled(format!("{} ", " ".repeat(pad)), mstyle));
    mid_spans.push(Span::styled("│", bstyle));

    let lines = vec![
        Line::from(vec![
            Span::styled("╭", bstyle),
            Span::styled("─".repeat(inner_w), bstyle),
            Span::styled("╮", bstyle),
        ]),
        Line::from(mid_spans),
        Line::from(vec![
            Span::styled("╰", bstyle),
            Span::styled("─".repeat(inner_w), bstyle),
            Span::styled("╯", bstyle),
        ]),
    ];
    let rect = Rect {
        x,
        y,
        width: box_w,
        height: 3,
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).style(mstyle), rect);
}

fn render_copy_tooltip(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let Some(ref tip) = view.copy_tooltip else {
        return;
    };
    if now_ms >= tip.expires_at_ms || area.width < 10 || area.height == 0 {
        return;
    }
    let p = &th.palette;
    let (_, _, fade_alpha) = toast_timer_bar(tip.started_at_ms, tip.expires_at_ms, now_ms, 0);
    let bstyle = toast_surface_style_faded(th, p.alert_green, fade_alpha);
    let head_style = toast_surface_style_faded(th, p.text_primary, fade_alpha)
        .add_modifier(Modifier::BOLD);
    let meta_style = toast_surface_style_faded(th, p.text_muted, fade_alpha);

    if area.height < 3 {
        let label_fit = trunc_to_width(" ✓ Copied ", area.width.saturating_sub(2) as usize);
        let box_w = (label_fit.width() as u16 + 2).min(area.width);
        let x = tip
            .anchor_col
            .saturating_sub(1)
            .clamp(area.x, area.x + area.width.saturating_sub(box_w));
        let y = tip
            .anchor_row
            .clamp(area.y, area.y + area.height.saturating_sub(1));
        let rect = Rect {
            x,
            y,
            width: box_w,
            height: 1,
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("╭", bstyle),
                Span::styled(label_fit, head_style),
                Span::styled("╮", bstyle),
            ])),
            rect,
        );
        hit_map.toast_rects.push(rect);
        return;
    }

    let head_raw = "✓ Copied";
    let clean_summary = strip_ansi_and_controls(&tip.summary);
    let repeat_suffix = if tip.repeat_count > 1 {
        format!(" ×{}", tip.repeat_count)
    } else {
        String::new()
    };
    let detail_raw = if clean_summary.is_empty() {
        repeat_suffix
    } else {
        format!(" · {clean_summary}{repeat_suffix}")
    };
    let full_w = head_raw.width() + detail_raw.width();
    let box_w = ((full_w + 4) as u16).clamp(14.min(area.width), 38.min(area.width));
    let inner_w = box_w.saturating_sub(2) as usize;

    let (dom_x, dom_w) = if tip.bounds.width >= box_w
        && tip.bounds.x >= area.x
        && tip.bounds.x.saturating_add(tip.bounds.width) <= area.x.saturating_add(area.width)
    {
        (tip.bounds.x, tip.bounds.width)
    } else {
        (area.x, area.width)
    };
    let x = tip
        .anchor_col
        .saturating_sub(1)
        .clamp(dom_x, dom_x + dom_w.saturating_sub(box_w));

    let (dom_y, dom_h) = if tip.bounds.height >= 3
        && tip.bounds.y >= area.y
        && tip.bounds.y.saturating_add(tip.bounds.height) <= area.y.saturating_add(area.height)
    {
        (tip.bounds.y, tip.bounds.height)
    } else {
        (area.y, area.height)
    };
    let y = if tip.anchor_row >= dom_y.saturating_add(3) {
        tip.anchor_row.saturating_sub(3)
    } else if tip.anchor_row.saturating_add(4) <= dom_y.saturating_add(dom_h) {
        tip.anchor_row.saturating_add(1)
    } else {
        tip.anchor_row
            .clamp(dom_y, dom_y + dom_h.saturating_sub(3))
    };

    let (filled, empty, _) = toast_timer_bar(tip.started_at_ms, tip.expires_at_ms, now_ms, inner_w);
    let content_w = inner_w.saturating_sub(2);
    let head_fit = trunc_to_width(head_raw, content_w);
    let detail_fit = trunc_to_width(&detail_raw, content_w.saturating_sub(head_fit.width()));
    let pad = content_w.saturating_sub(head_fit.width() + detail_fit.width());
    let lines = vec![
        Line::from(vec![
            Span::styled("╭", bstyle),
            Span::styled("─".repeat(inner_w), bstyle),
            Span::styled("╮", bstyle),
        ]),
        Line::from(vec![
            Span::styled("│", bstyle),
            Span::styled(" ", meta_style),
            Span::styled(head_fit, head_style),
            Span::styled(detail_fit, meta_style),
            Span::styled(format!("{} ", " ".repeat(pad)), meta_style),
            Span::styled("│", bstyle),
        ]),
        render_toast_bottom_line(th, inner_w, bstyle, fade_alpha, Some((filled, empty))),
    ];
    let rect = Rect {
        x,
        y,
        width: box_w,
        height: 3,
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).style(meta_style), rect);
    hit_map.toast_rects.push(rect);
}
