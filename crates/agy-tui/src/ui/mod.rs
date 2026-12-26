pub mod chat_pane;
pub mod margin_dock;
pub mod modals;
pub mod triage_sidebar;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agy_protocol::session::{
    CANONICAL_USED_CATEGORIES, ChatMessage, EffortLevel, MAX_VISIBLE_TOASTS, ModelEntry,
    ProviderKind, SessionId, SessionPhase, SessionSummaryLite, ToastRecord, ToastSeverity,
};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{
    FolderCandidateDto, FolderSourceDto, expand_folder_query_path, format_display_path,
    normalize_lexical_path, parse_folder_input,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{
    resolve_preview_effort, resolve_session_supports_reasoning, spinner_frame,
};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{
    ClientViewState, DisplaySwitcherItem, FocusPane, FrameOutput, PaneDragSelection, PickerRow,
    RightDockMode, UiHitMap,
};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::picker_state::{group_models_by_provider, matches_model_query};
use crate::widgets::quota_fmt::format_local_hhmm;
use crate::widgets::switcher_state::{
    SwitcherMode, parse_switcher_query, should_auto_reap_on_switch_away,
};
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

pub fn render(
    frame: &mut Frame,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    theme: &ThemeStyles,
    now_ms: u64,
) -> FrameOutput {
    let mut hit_map = UiHitMap::default();
    let mut margin_max_scroll = None;
    let mut btw_max_scroll = None;
    let mut left_max_scroll = None;
    let mut left_row_count = None;
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return FrameOutput {
            hit_map,
            margin_max_scroll,
            btw_max_scroll,
            left_max_scroll,
            left_row_count,
        };
    }

    frame.render_widget(Paragraph::new("").style(theme.canvas_style()), area);

    let leader_rail_visible =
        (modal.is_leader() || view.leader_pinned) && area.width >= 106 && !view.fullscreen_btw;

    if view.fullscreen_btw {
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
        let slots = split_workspace_v6(
            area,
            view.show_left_sidebar,
            view.show_right_dock,
            view.right_dock_mode,
            leader_rail_visible,
        );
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
            render_vertical_rule(frame, lr, theme.rule_style(view.focus == FocusPane::LeftSessions));
        }
        if let Some(rr) = slots.right_rule {
            render_vertical_rule(frame, rr, theme.rule_style(view.focus == FocusPane::RightDock));
        }
        if let Some(right) = slots.right {
            let (mm, bm) = margin_dock::render_right_dock(
                frame,
                right,
                replica,
                view,
                modal,
                theme,
                now_ms,
                &mut hit_map,
            );
            margin_max_scroll = mm;
            btw_max_scroll = bm;
            chat_pane::render_center_chat(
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
        } else {
            let inline_quota = view.show_right_dock && area.height >= 16;
            chat_pane::render_center_chat(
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

    if view.drag_selection.active {
        apply_drag_highlight(frame, &view.drag_selection);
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
        margin_max_scroll,
        btw_max_scroll,
        left_max_scroll,
        left_row_count,
    }
}

fn apply_drag_highlight(frame: &mut Frame, sel: &PaneDragSelection) {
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

pub(crate) fn format_elapsed(started_ms: Option<u64>, now_ms: u64) -> String {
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

pub(crate) fn shortcuts_visible(view: &ClientViewState, modal: &AppModal) -> bool {
    modal.is_leader() || view.leader_pinned
}

pub(crate) fn is_detail_open(view: &ClientViewState, key: &str, default_open: bool) -> bool {
    view.details_overrides.get(key).copied().unwrap_or(
        !view.details_force_collapsed && (view.details_expanded || default_open),
    )
}

pub(crate) fn active_summary<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> Option<&'a SessionSummaryLite> {
    let id = view.viewed_session_id.as_ref()?;
    replica
        .sessions
        .get(id)
        .filter(|s| s.lifecycle.is_active())
        .or_else(|| {
            replica
                .active_detail
                .as_ref()
                .map(|d| &d.summary)
                .filter(|s| &s.id == id)
        })
}

pub(crate) fn active_messages<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> &'a [ChatMessage] {
    replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
        .map(|d| d.messages.as_slice())
        .unwrap_or(&[])
}

pub(crate) fn attributed_working_session<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> Option<&'a SessionSummaryLite> {
    if let Some(active) = active_summary(replica, view)
        && active.phase == SessionPhase::Working
    {
        return Some(active);
    }
    replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active() && s.phase == SessionPhase::Working)
        .min_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), &s.id))
}

pub(crate) fn session_supports_reasoning(
    replica: &ReplicaStore,
    s: &SessionSummaryLite,
) -> bool {
    resolve_session_supports_reasoning(&replica.models, &s.model_id, s.effective_provider_slug())
}

pub(crate) fn is_active_session_gw(replica: &ReplicaStore, view: &ClientViewState) -> bool {
    let Some(active) = active_summary(replica, view) else {
        return false;
    };
    active.provider == ProviderKind::GeminiWebTasks
        || active.model_id.starts_with("gemini-web/")
        || replica
            .models
            .iter()
            .find(|m| m.canonical_key() == active.model_id || m.id == active.model_id)
            .is_some_and(|m| m.provider_slug() == "gemini-web")
}

pub(crate) fn normalize_clean_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    normalize_lexical_path(path)
}

pub(crate) fn is_home_dir(path: &Path, home: Option<&Path>) -> bool {
    let Some(h) = home else {
        return false;
    };
    if path.as_os_str().is_empty() || h.as_os_str().is_empty() {
        return false;
    }
    normalize_clean_path(path) == normalize_clean_path(h)
}

pub(crate) fn is_active_cwd_home(replica: &ReplicaStore, view: &ClientViewState) -> bool {
    let cwd = active_summary(replica, view)
        .map(|s| s.cwd.as_str())
        .unwrap_or(view.default_cwd.as_str());
    is_home_dir(Path::new(cwd), view.home_dir.as_deref())
}

pub(crate) fn triage_bucket_rank(bucket: Option<TriageBucket>) -> u8 {
    match bucket {
        Some(TriageBucket::NeedsDecision) => 0,
        Some(TriageBucket::Running) => 1,
        Some(TriageBucket::Parked) => 2,
        Some(TriageBucket::Idle) | None => 3,
    }
}

pub(crate) fn sidebar_sessions<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
    now_ms: u64,
) -> Vec<&'a SessionSummaryLite> {
    let ordered = view.frozen_slots.row_order();
    if !ordered.is_empty() {
        let frozen = view.frozen_slots.is_frozen(now_ms);
        let mut out = Vec::with_capacity(ordered.len());
        for id in ordered {
            if let Some(s) = replica.sessions.get(id)
                && (s.lifecycle.is_active() || (frozen && view.frozen_slots.is_tombstoned(id)))
            {
                out.push(s);
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    let mut active: Vec<&SessionSummaryLite> = replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active())
        .filter(|s| view.triage_bucket_filter.is_none_or(|b| s.bucket == Some(b)))
        .filter(|s| {
            view.cluster_filter
                .as_deref()
                .is_none_or(|c| s.triage.cluster.as_deref() == Some(c))
        })
        .collect();
    active.sort_by_key(|s| {
        (
            triage_bucket_rank(s.bucket),
            s.lifecycle.slot_number().unwrap_or(u16::MAX),
            &s.id,
        )
    });
    active
}

pub(crate) fn phase_badge(
    th: &ThemeStyles,
    phase: SessionPhase,
    unread_done: bool,
    started_work_at_ms: Option<u64>,
    now_ms: u64,
) -> Span<'static> {
    let p = &th.palette;
    match phase {
        SessionPhase::Idle if unread_done => Span::styled(
            "✓ done",
            Style::default()
                .fg(to_ratatui_color(p.alert_green))
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::Idle => Span::styled("· idle", th.muted_style()),
        SessionPhase::Working => Span::styled(
            format!(
                "{} {}",
                spinner_frame(now_ms),
                format_elapsed(started_work_at_ms, now_ms)
            ),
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

fn toast_surface_style(th: &ThemeStyles, fg: Color) -> Style {
    let s = Style::default().fg(fg);
    if th.palette.no_bg {
        s.add_modifier(Modifier::REVERSED)
    } else {
        s.bg(to_ratatui_color(th.palette.toast_bg))
    }
}

pub(crate) fn render_toasts(
    frame: &mut Frame,
    transcript_area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let show_keys = shortcuts_visible(view, modal);
    let unresolved: Vec<&ToastRecord> = replica
        .active_toasts
        .iter()
        .filter(|t| !t.resolved)
        .collect();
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
                toast_surface_style(th, to_ratatui_color(p.accent_secondary))
                    .add_modifier(Modifier::BOLD),
            ))),
            rect,
        );
        return;
    }

    let raw_w = ((transcript_area.width as u32 * 44) / 100) as u16;
    let strip_w = raw_w
        .clamp(24, 48)
        .min(transcript_area.width.saturating_sub(2));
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
        let title_str = trunc_to_width(
            &format!(" ● {clean_title}{prog}{repeat} "),
            inner_w.saturating_sub(2),
        );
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
                Span::styled(
                    format!(" {body_fit}{} ", " ".repeat(pad)),
                    toast_surface_style(th, to_ratatui_color(p.text_muted)),
                ),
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

fn canonical_used_source_keys(cat: &'static str) -> &'static [&'static str] {
    match cat {
        "files" => &["files", "edits", "search"],
        "web" => &["web", "mcp"],
        "memory" => &["memory"],
        "learnings" => &["learnings"],
        "skills" => &["skills"],
        "shell" => &["shell"],
        "agents" => &["agents"],
        _ => &["files"],
    }
}

pub(crate) fn canonical_used_row_summary(
    replica: &ReplicaStore,
    view: &ClientViewState,
    idx: usize,
) -> (&'static str, u32, u32, Vec<String>) {
    let cat = CANONICAL_USED_CATEGORIES
        .get(idx)
        .copied()
        .unwrap_or("files");
    let Some(detail) = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
    else {
        return (cat, 0, 0, Vec::new());
    };
    let margin = &detail.full_margin;
    let mut count = 0u32;
    let mut agent_count = 0u32;
    let mut new_items = Vec::new();
    for key in canonical_used_source_keys(cat) {
        let det_cnt = margin.used_details.get(*key).map(|d| d.count).unwrap_or(0);
        let raw_cnt = margin.used_counts.get(*key).copied().unwrap_or(0);
        count = count.saturating_add(det_cnt.max(raw_cnt));
        if let Some(det) = margin.used_details.get(*key) {
            agent_count = agent_count.saturating_add(det.agent_count);
        }
        if let Some(items) = margin.used_new_items.get(*key) {
            for it in items {
                if !new_items.contains(it) {
                    new_items.push(it.clone());
                }
            }
        }
    }
    (cat, count, agent_count, new_items)
}

pub(crate) fn active_used_items(
    replica: &ReplicaStore,
    view: &ClientViewState,
    cat_idx: usize,
) -> Vec<(String, String)> {
    let Some(detail) = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
    else {
        return Vec::new();
    };
    let cat = CANONICAL_USED_CATEGORIES
        .get(cat_idx)
        .copied()
        .unwrap_or("files");
    let mut out = Vec::new();
    for key in canonical_used_source_keys(cat) {
        if let Some(ud) = detail.full_margin.used_details.get(*key) {
            for it in &ud.items {
                let path = it.paste_path.clone().unwrap_or_else(|| it.name.clone());
                let pair = (it.name.clone(), path);
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
        }
    }
    out
}

pub(crate) fn fallback_folder_candidates(
    current_cwd: &str,
    sessions: &BTreeMap<SessionId, SessionSummaryLite>,
    home: Option<&Path>,
) -> Vec<FolderCandidateDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_dir = |cwd: &str, source: FolderSourceDto| {
        let trimmed = cwd.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            return;
        }
        let name = Path::new(trimmed)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed)
            .to_string();
        out.push(FolderCandidateDto {
            cwd: trimmed.to_string(),
            display_path: format_display_path(trimmed, home),
            name,
            source,
            session_count: sessions
                .values()
                .filter(|s| s.lifecycle.is_active() && s.cwd == trimmed)
                .count(),
            last_modified_ms: sessions
                .values()
                .filter(|s| s.cwd == trimmed)
                .map(|s| s.updated_at_ms)
                .max()
                .unwrap_or(0),
            recent_titles: Vec::new(),
            markers: Vec::new(),
        });
    };
    if !current_cwd.is_empty() {
        push_dir(current_cwd, FolderSourceDto::Current);
    }
    for s in sessions.values() {
        if s.lifecycle.is_active() {
            push_dir(&s.cwd, FolderSourceDto::Session);
        }
    }
    out
}

pub(crate) fn filter_folder_candidates_local(
    candidates: &[FolderCandidateDto],
    raw_query: &str,
) -> Vec<FolderCandidateDto> {
    let parsed = parse_folder_input(raw_query);
    let q = parsed.path_query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return candidates.to_vec();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    candidates
        .iter()
        .filter(|c| {
            let hay = format!("{} {} {}", c.name, c.display_path, c.cwd).to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .cloned()
        .collect()
}

pub(crate) fn build_switcher_items(
    replica: &ReplicaStore,
    view: &ClientViewState,
) -> Vec<DisplaySwitcherItem> {
    let mode = parse_switcher_query(&view.switcher.query);
    match mode {
        SwitcherMode::FolderWorktree { path_query } => {
            let parsed = parse_folder_input(&path_query);
            let base_cwd = active_summary(replica, view)
                .map(|s| s.cwd.as_str())
                .unwrap_or(view.default_cwd.as_str());
            let candidates =
                fallback_folder_candidates(base_cwd, &replica.sessions, view.home_dir.as_deref());
            let filtered = filter_folder_candidates_local(&candidates, &path_query);
            let mut out: Vec<DisplaySwitcherItem> = filtered
                .into_iter()
                .map(|c| DisplaySwitcherItem::CreateWorktree {
                    cwd: c.cwd,
                    slug: parsed.worktree_slug.clone(),
                })
                .collect();
            if out.is_empty() {
                let cwd = expand_folder_query_path(
                    parsed.path_query.trim(),
                    base_cwd,
                    view.home_dir.as_deref(),
                )
                .display()
                .to_string();
                out.push(DisplaySwitcherItem::CreateWorktree {
                    cwd,
                    slug: parsed.worktree_slug,
                });
            }
            out
        }
        SwitcherMode::WebChats { query } => {
            let needle = query.trim().to_ascii_lowercase();
            replica
                .web_chats
                .iter()
                .filter(|w| needle.is_empty() || w.title.to_ascii_lowercase().contains(&needle))
                .cloned()
                .map(DisplaySwitcherItem::WebChat)
                .collect()
        }
        SwitcherMode::ActionCommand { cmd } => {
            let needle = cmd.trim().to_ascii_lowercase();
            let actions = [
                ("new", "New session in current folder"),
                ("folder", "Pick a project folder for a new session"),
                ("btw", "Toggle /btw side-chat dock"),
                ("model", "Open quota-aware Model Picker"),
                ("triage", "Open Triage DAG editor"),
                ("inbox", "Open persistent Toast Inbox"),
                ("keys", "Open keymap help overlay"),
                ("lock", "Toggle session model lock"),
                ("archive", "Soft-archive active session (8s Undo)"),
                ("quit", "Quit agy-tui client"),
            ];
            actions
                .into_iter()
                .filter(|(id, label)| {
                    needle.is_empty()
                        || id.contains(&needle)
                        || label.to_ascii_lowercase().contains(&needle)
                })
                .map(|(id, label)| DisplaySwitcherItem::ActionCmd { id, label })
                .collect()
        }
        SwitcherMode::Sessions { .. } | SwitcherMode::StatusFilter { .. } => {
            let (rows, hidden_empty) = view.switcher.visible_rows();
            let mut out: Vec<DisplaySwitcherItem> = rows
                .iter()
                .map(|r| {
                    let sid = SessionId::from(r.session_id.as_str());
                    DisplaySwitcherItem::Session {
                        row: r.clone(),
                        summary: replica.sessions.get(&sid).cloned().map(Box::new),
                    }
                })
                .collect();
            let has_inactive_empty = replica.sessions.values().any(|s| {
                s.lifecycle.is_active()
                    && view.viewed_session_id.as_ref() != Some(&s.id)
                    && should_auto_reap_on_switch_away(s)
            });
            if hidden_empty > 0 || (view.switcher.empty_expanded && has_inactive_empty) {
                out.push(DisplaySwitcherItem::HiddenEmptyToggle {
                    count: hidden_empty,
                    expanded: view.switcher.empty_expanded,
                });
            }
            out
        }
    }
}

pub(crate) fn switcher_section_label(
    replica: &ReplicaStore,
    view: &ClientViewState,
    s: &SessionSummaryLite,
) -> String {
    let is_active = view.viewed_session_id.as_ref() == Some(&s.id);
    if is_active || matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
        return "Opened".to_string();
    }
    let active_cwd = active_summary(replica, view)
        .map(|a| normalize_clean_path(Path::new(&a.cwd)))
        .unwrap_or_else(|| normalize_clean_path(Path::new(&view.default_cwd)));
    if normalize_clean_path(Path::new(&s.cwd)) == active_cwd {
        let name = Path::new(&s.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&s.repo_group);
        return name.to_string();
    }
    s.repo_group.clone()
}

pub(crate) fn model_matches_token(m: &ModelEntry, token: &str) -> bool {
    token == m.canonical_key() || token == m.id
}

pub(crate) fn provider_matches_token(m: &ModelEntry, token: &str) -> bool {
    token.eq_ignore_ascii_case(m.provider_slug()) || token.eq_ignore_ascii_case(&m.family)
}

pub(crate) fn is_model_pinned(replica: &ReplicaStore, m: &ModelEntry) -> bool {
    replica
        .pinned_model_ids
        .iter()
        .any(|pid| model_matches_token(m, pid))
}

pub(crate) fn is_model_explicitly_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    view.ui_config
        .model_effort
        .hidden_models
        .iter()
        .any(|h| model_matches_token(m, h))
}

pub(crate) fn is_model_explicitly_shown(view: &ClientViewState, m: &ModelEntry) -> bool {
    view.ui_config
        .model_effort
        .shown_models
        .iter()
        .any(|s| model_matches_token(m, s))
}

pub(crate) fn is_model_provider_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    if view
        .ui_config
        .model_effort
        .hidden_providers
        .iter()
        .any(|p| provider_matches_token(m, p))
    {
        return true;
    }
    if let Some(ref enabled) = view.ui_config.model_effort.enabled_providers
        && !enabled.iter().any(|p| provider_matches_token(m, p))
    {
        return true;
    }
    false
}

pub(crate) fn is_model_effectively_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    if is_model_explicitly_hidden(view, m) {
        return true;
    }
    if is_model_explicitly_shown(view, m) {
        return false;
    }
    is_model_provider_hidden(view, m)
}

pub(crate) fn is_provider_hidden(
    replica: &ReplicaStore,
    view: &ClientViewState,
    slug: &str,
) -> bool {
    let prov_models: Vec<&ModelEntry> = replica
        .models
        .iter()
        .filter(|m| m.provider_slug().eq_ignore_ascii_case(slug))
        .collect();
    if !prov_models.is_empty() {
        return prov_models
            .iter()
            .all(|m| is_model_provider_hidden(view, m));
    }
    if view
        .ui_config
        .model_effort
        .hidden_providers
        .iter()
        .any(|p| p.eq_ignore_ascii_case(slug))
    {
        return true;
    }
    if let Some(ref enabled) = view.ui_config.model_effort.enabled_providers
        && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
    {
        return true;
    }
    false
}

pub(crate) fn visible_providers(
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
) -> Vec<(String, usize, bool)> {
    let (query, show_hidden_providers) = match modal {
        AppModal::ModelPicker(mp) => (
            mp.query.as_str(),
            mp.config_mode || mp.show_hidden_providers,
        ),
        _ => ("", false),
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut ranks: BTreeMap<String, u8> = BTreeMap::new();
    for m in &replica.models {
        let slug = m.provider_slug().to_string();
        *counts.entry(slug.clone()).or_insert(0) += 1;
        let r = m.provider_source.rank();
        ranks
            .entry(slug)
            .and_modify(|cur| *cur = (*cur).min(r))
            .or_insert(r);
    }
    let q_tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let mut entries: Vec<(String, usize, bool)> = counts
        .into_iter()
        .filter_map(|(slug, count)| {
            let hidden = is_provider_hidden(replica, view, &slug);
            if hidden && !show_hidden_providers {
                return None;
            }
            if !q_tokens.is_empty() {
                let slug_lc = slug.to_ascii_lowercase();
                let matches_all = q_tokens.iter().all(|tok| {
                    slug_lc.contains(tok.as_str())
                        || replica.models.iter().any(|m| {
                            m.provider_slug() == slug
                                && m.family.to_ascii_lowercase().contains(tok.as_str())
                        })
                });
                if !matches_all {
                    return None;
                }
            }
            Some((slug, count, hidden))
        })
        .collect();
    let prov_order = view.ui_config.model_effort.provider_order.as_deref();
    entries.sort_by(|(a, _, _), (b, _, _)| {
        if let Some(order) = prov_order {
            let ia = order
                .iter()
                .position(|token| token.eq_ignore_ascii_case(a))
                .unwrap_or(usize::MAX);
            let ib = order
                .iter()
                .position(|token| token.eq_ignore_ascii_case(b))
                .unwrap_or(usize::MAX);
            if ia != ib {
                return ia.cmp(&ib);
            }
        }
        match (a == "antigravity", b == "antigravity") {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => {
                let ra = ranks.get(a).copied().unwrap_or(5);
                let rb = ranks.get(b).copied().unwrap_or(5);
                ra.cmp(&rb).then_with(|| a.cmp(b))
            }
        }
    });
    entries
}

pub(crate) fn visible_models(
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
) -> Vec<PickerRow> {
    let (query, config_mode) = match modal {
        AppModal::ModelPicker(mp) => (mp.query.as_str(), mp.config_mode),
        _ => ("", false),
    };
    let filtered: Vec<ModelEntry> = replica
        .models
        .iter()
        .filter(|m| matches_model_query(m, query))
        .cloned()
        .collect();
    let groups = group_models_by_provider(&filtered, &view.ui_config.model_effort, config_mode);
    let mut rows = Vec::new();
    for g in groups {
        for m in g.models {
            let pinned = is_model_pinned(replica, &m);
            rows.push(PickerRow::Model {
                model: m,
                section: g.provider.clone(),
                pinned,
            });
        }
    }
    rows
}

pub(crate) fn preview_effort_opt(
    view: &ClientViewState,
    model: &ModelEntry,
    preview_effort: EffortLevel,
) -> Option<EffortLevel> {
    resolve_preview_effort(&view.model_efforts, model, preview_effort)
}

pub(crate) fn card_tint_for_bucket(
    th: &ThemeStyles,
    bucket: Option<TriageBucket>,
    phase: SessionPhase,
    unread_done: bool,
) -> Style {
    match bucket {
        Some(TriageBucket::NeedsDecision) => {
            if phase == SessionPhase::Failed {
                th.card_tint_style(Some(ToastSeverity::Error))
            } else if phase == SessionPhase::WaitingInput {
                th.card_tint_style(Some(ToastSeverity::Warning))
            } else if unread_done {
                th.card_tint_style(Some(ToastSeverity::Success))
            } else {
                th.card_tint_style(Some(ToastSeverity::ActionRequired))
            }
        }
        Some(TriageBucket::Running) => th.canvas_style(),
        Some(TriageBucket::Parked) => th.canvas_style(),
        Some(TriageBucket::Idle) | None => {
            if phase == SessionPhase::Failed {
                th.card_tint_style(Some(ToastSeverity::Error))
            } else if unread_done {
                th.card_tint_style(Some(ToastSeverity::Success))
            } else {
                th.canvas_style()
            }
        }
    }
}
