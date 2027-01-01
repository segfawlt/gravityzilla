use agy_protocol::session::{MarginSummary, MessageRole, SessionPhase};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::markdown::{
    FormattedBlock, LineLinkSpan, MarkdownLinkCtx, format_markdown_blocks_with_ctx,
    format_markdown_blocks_with_prefix_and_ctx, strip_ansi_clean, wrap_inline_markdown_with_links,
};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{
    ClientViewState, FocusPane, LinkHitbox, PaneId, RightDockMode, RightDockTabHit, UiHitMap,
};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::queries::sessions::{
    WorkspaceDisplayInfo, active_summary, is_detail_open, resolve_active_workspace_display,
    resolve_workspace_display_for_session, shortcuts_visible,
};
use crate::queries::telemetry::{
    TelemetryThresholds, health_telemetry, outcome_tone, select_weekly_bucket, session_phase_tone,
};
use crate::queries::used::{canonical_used_row_summary, unique_used_files_by_basename};
use crate::ui::{
    LABEL_COL, active_work_elapsed_ms, format_duration_ms, inner_h_margin, line_plain_text,
    render_editor_lines_with_visual, render_horizontal_rule, render_toasts, trunc_to_width, wrap_display_width,
};
use crate::widgets::details_parser::{
    MessageSegment, parse_details_blocks, strip_ansi_and_controls,
};
use crate::widgets::quota_fmt::{
    format_quota_reset, quota_severity, quota_severity_with, quota_window_label,
    render_quota_bar_10, render_quota_bar_n,
};

#[allow(clippy::too_many_arguments)]
pub fn render_fullscreen_btw(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) -> usize {
    if area.height < 5 || area.width < 4 {
        return 0;
    }
    let show_keys = shortcuts_visible(view, modal);
    let short_mode = area.height < 14;
    let avail_for_editor = (area.height as usize).saturating_sub(4).max(1);
    let max_editor_lines = if short_mode { 2usize } else { 4usize }
        .min(avail_for_editor)
        .max(1);
    let comp_inner_w = inner_h_margin(area).width as usize;
    let (ed_lines, ed_cur_row, ed_cur_col) = render_editor_lines_with_visual(
        &view.btw_editor,
        comp_inner_w.saturating_sub(8).max(4),
        max_editor_lines,
        "/btw › ",
        "       ",
        "Ask /btw …",
        th,
    );
    let comp_h = (ed_lines.len() as u16).clamp(1, max_editor_lines as u16);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(comp_h),
        ])
        .split(area);

    let mut hdr = vec![Span::styled("/BTW FULLSCREEN ", th.repo_header_style())];
    if show_keys {
        hdr.push(Span::styled("Alt+F or Esc to exit", th.muted_style()));
    }
    frame.render_widget(
        Paragraph::new(Line::from(hdr)).style(th.canvas_style()),
        inner_h_margin(chunks[0]),
    );
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    let btw_max_scroll =
        render_btw_body(frame, inner_h_margin(chunks[2]), replica, view, th, now_ms, hit_map);
    render_toasts(frame, chunks[2], replica, view, modal, th, now_ms, hit_map);
    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    let comp_inner = inner_h_margin(chunks[4]);
    frame.render_widget(
        Paragraph::new(ed_lines).style(th.canvas_style()),
        comp_inner,
    );
    if !modal.is_open() && comp_inner.width > 7 && comp_inner.height > 0 {
        let cx = comp_inner.x + 7 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(8));
        let cy = comp_inner.y + (ed_cur_row as u16).min(comp_inner.height.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }
    btw_max_scroll
}

pub struct RightDockFrameMetrics {
    pub margin_max_scroll: Option<usize>,
    pub history_max_scroll: Option<usize>,
    pub history_prompt_count: Option<usize>,
    pub btw_max_scroll: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_right_dock(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) -> RightDockFrameMetrics {
    let is_btw = view.right_dock_mode == RightDockMode::Btw;
    let is_history = view.right_dock_mode == RightDockMode::History;
    let min_height = if is_btw { 3 } else { 6 };
    if area.height < min_height || area.width < 4 {
        return RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: None,
        };
    }
    let (tab_area, top_rule_area, body_area, bottom_hud) = if is_btw {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(area);
        (chunks[0], chunks[1], chunks[2], None)
    } else {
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
        (chunks[0], chunks[1], chunks[2], Some((chunks[3], chunks[4])))
    };

    let tab_inner = inner_h_margin(tab_area);
    let tab_right = tab_inner.x.saturating_add(tab_inner.width);
    let detail = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id());
    let btw_extra = if is_btw {
        detail.map_or(0, |d| d.btw_tabs.len() * 3)
    } else {
        0
    };
    let use_spaces = (tab_inner.width as usize) >= 30 + btw_extra;
    let compact_tabs = (tab_inner.width as usize) < 27 + btw_extra;
    let mut tab_spans = Vec::new();
    let mut hits = Vec::new();
    let mut x = tab_inner.x;
    let push_tab = |tab_spans: &mut Vec<Span<'static>>,
                    hits: &mut Vec<(Rect, RightDockTabHit)>,
                    x: &mut u16,
                    label: String,
                    style: Style,
                    hit: RightDockTabHit| {
        let w = label.width() as u16;
        if *x < tab_right {
            hits.push((
                Rect {
                    x: *x,
                    y: tab_inner.y,
                    width: w.min(tab_right.saturating_sub(*x)),
                    height: 1,
                },
                hit,
            ));
        }
        tab_spans.push(Span::styled(label, style));
        *x = x.saturating_add(w);
    };

    let ov_lbl = if compact_tabs { " Ov " } else { " Overview " };
    let ov_st = if view.right_dock_mode == RightDockMode::Margin {
        th.selected_style()
    } else {
        th.muted_style()
    };
    push_tab(
        &mut tab_spans,
        &mut hits,
        &mut x,
        ov_lbl.to_string(),
        ov_st,
        RightDockTabHit::Overview,
    );
    if use_spaces {
        tab_spans.push(Span::raw(" "));
        x = x.saturating_add(1);
    }

    let hist_lbl = if compact_tabs { " Hist " } else { " History " };
    let hist_st = if is_history {
        th.selected_style()
    } else {
        th.muted_style()
    };
    push_tab(
        &mut tab_spans,
        &mut hits,
        &mut x,
        hist_lbl.to_string(),
        hist_st,
        RightDockTabHit::History,
    );
    if use_spaces {
        tab_spans.push(Span::raw(" "));
        x = x.saturating_add(1);
    }

    let btw_st = if is_btw {
        th.selected_style()
    } else {
        th.muted_style()
    };
    push_tab(
        &mut tab_spans,
        &mut hits,
        &mut x,
        " BTW ".to_string(),
        btw_st,
        RightDockTabHit::Btw,
    );

    if is_btw && let Some(det) = detail {
        for (ti, tab) in det.btw_tabs.iter().enumerate() {
            let active = det.active_btw_tab.as_deref() == Some(tab.id.as_str());
            push_tab(
                &mut tab_spans,
                &mut hits,
                &mut x,
                format!(" {} ", tab.index),
                if active {
                    th.selected_style()
                } else {
                    th.muted_style()
                },
                RightDockTabHit::SelectBtwTab(ti),
            );
        }
    }
    if use_spaces {
        tab_spans.push(Span::raw(" "));
        x = x.saturating_add(1);
    }
    push_tab(
        &mut tab_spans,
        &mut hits,
        &mut x,
        " + ".to_string(),
        th.muted_style(),
        RightDockTabHit::NewBtwTab,
    );
    hit_map.dock_tab_hitboxes = hits;
    frame.render_widget(
        Paragraph::new(Line::from(tab_spans)).style(th.canvas_style()),
        tab_inner,
    );
    render_horizontal_rule(frame, top_rule_area, th.rule_style(false));

    let body_inner = inner_h_margin(body_area);
    let metrics = if is_btw && body_inner.height >= 3 {
        let avail_for_editor = (body_inner.height as usize).saturating_sub(2);
        let max_editor_lines = if area.height < 14 { 2usize } else { 4usize }
            .min(avail_for_editor)
            .max(1);
        let (btw_comp_lines, ed_cur_row, ed_cur_col) = render_editor_lines_with_visual(
            &view.btw_editor,
            (body_inner.width as usize).saturating_sub(3).max(4),
            max_editor_lines,
            "› ",
            "  ",
            "Ask /btw …",
            th,
        );
        let btw_comp_h = (btw_comp_lines.len() as u16).clamp(1, max_editor_lines as u16);
        let btw_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(btw_comp_h),
            ])
            .split(body_inner);
        let max_btw = render_btw_body(frame, btw_chunks[0], replica, view, th, now_ms, hit_map);
        render_horizontal_rule(
            frame,
            Rect {
                x: body_area.x,
                y: btw_chunks[1].y,
                width: body_area.width,
                height: 1,
            },
            th.rule_style(view.focus == FocusPane::RightDock),
        );
        frame.render_widget(
            Paragraph::new(btw_comp_lines).style(th.canvas_style()),
            btw_chunks[2],
        );
        if !modal.is_open() && view.focus == FocusPane::RightDock && btw_chunks[2].width > 2 {
            let cx = btw_chunks[2].x
                + 2
                + (ed_cur_col as u16).min(btw_chunks[2].width.saturating_sub(3));
            let cy = btw_chunks[2].y
                + (ed_cur_row as u16).min(btw_chunks[2].height.saturating_sub(1));
            frame.set_cursor_position((cx, cy));
        }
        RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: Some(max_btw),
        }
    } else if is_btw {
        let max_btw = render_btw_body(frame, body_inner, replica, view, th, now_ms, hit_map);
        RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: Some(max_btw),
        }
    } else if is_history {
        let (max_hist, prompt_count) = crate::ui::history_dock::render_history_body(
            frame, body_inner, replica, view, th, now_ms, hit_map,
        );
        RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: Some(max_hist),
            history_prompt_count: Some(prompt_count),
            btw_max_scroll: None,
        }
    } else {
        let max_margin = render_margin_body(frame, body_inner, replica, view, modal, th, hit_map);
        RightDockFrameMetrics {
            margin_max_scroll: Some(max_margin),
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: None,
        }
    };

    if let Some((hud_rule_area, hud_area)) = bottom_hud {
        render_horizontal_rule(frame, hud_rule_area, th.rule_style(false));
        render_pinned_quota_hud(
            frame,
            inner_h_margin(hud_area),
            replica,
            view,
            th,
            now_ms,
            hit_map,
        );
    }
    metrics
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct MarginSpacing {
    top_pad: usize,
    rule_before: usize,
    rule_after: usize,
    pair_gap: usize,
    plan_step_gap: usize,
    used_row_gap: usize,
    alert_group_gap: usize,
}

pub(crate) struct MarginRenderOpts<'a> {
    pub inner_width: usize,
    pub plan_cap: Option<usize>,
    pub in_modal: bool,
    pub session_title: Option<&'a str>,
    pub poteto_mode: bool,
    pub workspace: Option<&'a WorkspaceDisplayInfo>,
}

fn build_canvas_workspace_rows(
    ws: &WorkspaceDisplayInfo,
    inner_width: usize,
    th: &ThemeStyles,
) -> Vec<Line<'static>> {
    build_workspace_rows(
        Some(ws),
        inner_width,
        th.canvas_style(),
        th.muted_style(),
        th.tone_style(SemanticTone::AccentSecondary, false),
        th.tone_style(SemanticTone::WarningAmber, false),
    )
}

fn build_workspace_rows(
    workspace: Option<&WorkspaceDisplayInfo>,
    inner_width: usize,
    text_st: Style,
    muted_st: Style,
    wt_st: Style,
    warn_st: Style,
) -> Vec<Line<'static>> {
    let Some(ws) = workspace else {
        return Vec::new();
    };
    let val_w = inner_width.saturating_sub(LABEL_COL).max(1);
    let mut rows = Vec::new();
    if let Some(proj) = ws.project_path.as_deref() {
        let (disp, val_st) = if ws.is_home && ws.is_new_chat {
            let msg = if val_w >= "~ (no project rules)".width() {
                "~ (no project rules)".to_string()
            } else {
                trunc_to_width("~ (no rules)", val_w)
            };
            (msg, warn_st)
        } else {
            (crate::ui::truncate_path_left(proj, val_w), text_st)
        };
        rows.push(Line::from(vec![
            Span::styled(format!("{:<LABEL_COL$}", "PROJ"), muted_st),
            Span::styled(disp, val_st),
        ]));
    }
    if let Some(wt) = ws.worktree.as_deref() {
        let mut spans = vec![Span::styled(format!("{:<LABEL_COL$}", "WT"), muted_st)];
        if val_w >= 3 {
            spans.push(Span::styled("⎇ ".to_string(), wt_st));
            spans.push(Span::styled(trunc_to_width(wt, val_w - 2), wt_st));
        } else {
            spans.push(Span::styled(trunc_to_width(wt, val_w), wt_st));
        }
        rows.push(Line::from(spans));
    }
    rows
}

pub(crate) fn resolve_poteto_mode_label(
    session_poteto_mode: bool,
    margin: Option<&MarginSummary>,
) -> Option<String> {
    let playbook = margin
        .and_then(|m| m.pstack_playbook.as_deref())
        .map(strip_ansi_and_controls)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let m_mode = margin.and_then(|m| m.pstack_mode.as_deref());
    if session_poteto_mode || m_mode == Some("session") {
        Some(match playbook {
            Some(pb) => format!("poteto · {pb}"),
            None => "poteto".to_string(),
        })
    } else if m_mode == Some("one-shot") {
        Some(match playbook {
            Some(pb) => format!("poteto (1-shot) · {pb}"),
            None => "poteto (1-shot)".to_string(),
        })
    } else {
        None
    }
}

pub(crate) fn meaningful_session_title(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("(empty session)")
        || trimmed.eq_ignore_ascii_case("new session")
    {
        return None;
    }
    Some(trimmed)
}

fn with_surface_bg(style: Style, bg: Option<ratatui::style::Color>) -> Style {
    match bg {
        Some(color) => style.bg(color),
        None => style,
    }
}

fn resolve_margin_header_texts(
    m: &agy_protocol::session::MarginSummary,
    session_title: Option<&str>,
) -> (String, Option<String>, String) {
    let ask_raw = m
        .ask
        .as_deref()
        .or(m.wants.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ask_txt = strip_ansi_and_controls(ask_raw.unwrap_or("—"))
        .trim()
        .to_string();
    let clean_title = session_title
        .map(strip_ansi_and_controls)
        .and_then(|s| meaningful_session_title(&s).map(str::to_string));
    let raw_topic = m
        .topic
        .as_deref()
        .map(strip_ansi_and_controls)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let topic_txt = match raw_topic {
        None => clean_title.unwrap_or_else(|| "—".to_string()),
        Some(rt) if m.topics.len() < 2 && ask_raw.is_some() && rt == ask_txt => {
            clean_title.filter(|t| t != &ask_txt).unwrap_or(rt)
        }
        Some(rt) => rt,
    };
    let sess_summary = m
        .sess_summary
        .as_deref()
        .map(strip_ansi_and_controls)
        .map(|s| s.trim().to_string())
        .filter(|ss| !ss.is_empty() && ss != &topic_txt && ss != &ask_txt);
    (topic_txt, sess_summary, ask_txt)
}

fn compute_margin_spacing(
    avail_h: usize,
    compact_rows: usize,
    rule_count: usize,
    pair_slots: usize,
    plan_gap_slots: usize,
    used_gap_slots: usize,
    alert_gap_slots: usize,
) -> MarginSpacing {
    let mut sp = MarginSpacing::default();
    let mut rem = avail_h.saturating_sub(compact_rows);

    if rule_count > 0 && rem >= rule_count {
        sp.rule_after = 1;
        rem -= rule_count;
    }
    if rem >= 1 {
        sp.top_pad = 1;
        rem -= 1;
    }
    if rule_count > 0 && rem >= rule_count {
        sp.rule_before = 1;
        rem -= rule_count;
    }
    if pair_slots > 0 && rem >= pair_slots {
        sp.pair_gap = 1;
        rem -= pair_slots;
    }
    if plan_gap_slots > 0 && rem >= plan_gap_slots {
        sp.plan_step_gap = 1;
        rem -= plan_gap_slots;
    }
    if alert_gap_slots > 0 && rem >= alert_gap_slots {
        sp.alert_group_gap = 1;
        rem -= alert_gap_slots;
    }
    if used_gap_slots > 0 && rem >= used_gap_slots {
        sp.used_row_gap = 1;
        rem -= used_gap_slots;
    }
    if rule_count > 0 && rem >= 2 * rule_count + 6 {
        sp.rule_before = 2;
        sp.rule_after = 2;
    }
    sp
}

fn push_blanks(lines: &mut Vec<Line<'static>>, count: usize) {
    for _ in 0..count {
        lines.push(Line::raw(""));
    }
}

fn wrap_to_width(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let wrapped = wrap_display_width(text, width, usize::MAX);
    if width < 4 {
        wrapped
            .into_iter()
            .map(|chunk| trunc_to_width(&chunk, width))
            .collect()
    } else {
        wrapped
    }
}

fn wrap_labelled_lines(
    label: &str,
    text: &str,
    value_style: Style,
    label_style: Style,
    inner_width: usize,
) -> Vec<Line<'static>> {
    let val_w = inner_width.saturating_sub(LABEL_COL).max(1);
    let cont_pad = " ".repeat(LABEL_COL);
    wrap_to_width(text, val_w)
        .into_iter()
        .enumerate()
        .map(|(idx, chunk)| {
            let lead = if idx == 0 {
                format!("{label:<LABEL_COL$}")
            } else {
                cont_pad.clone()
            };
            Line::from(vec![
                Span::styled(lead, label_style),
                Span::styled(chunk, value_style),
            ])
        })
        .collect()
}

fn wrap_prefixed_labelled_lines(
    label: &str,
    icon_prefix: &str,
    icon_style: Style,
    text: &str,
    text_style: Style,
    label_style: Style,
    inner_width: usize,
) -> Vec<Line<'static>> {
    let prefix_w = icon_prefix.width();
    let text_w = inner_width.saturating_sub(LABEL_COL + prefix_w).max(1);
    let cont_pad = " ".repeat(LABEL_COL + prefix_w);
    wrap_to_width(text, text_w)
        .into_iter()
        .enumerate()
        .map(|(idx, chunk)| {
            if idx == 0 {
                Line::from(vec![
                    Span::styled(format!("{label:<LABEL_COL$}"), label_style),
                    Span::styled(icon_prefix.to_string(), icon_style),
                    Span::styled(chunk, text_style),
                ])
            } else {
                Line::from(vec![
                    Span::styled(cont_pad.clone(), label_style),
                    Span::styled(chunk, text_style),
                ])
            }
        })
        .collect()
}

fn wrap_topic_lines(
    topic_txt: &str,
    show_all: bool,
    inner_width: usize,
    text_st: Style,
    muted_st: Style,
    accent_st: Style,
) -> Vec<Line<'static>> {
    let val_w = inner_width.saturating_sub(LABEL_COL).max(1);
    let cont_pad = " ".repeat(LABEL_COL);
    let chunks = wrap_to_width(topic_txt, val_w);
    let last_idx = chunks.len().saturating_sub(1);
    let mut out = Vec::with_capacity(chunks.len() + usize::from(show_all));
    let mut appended_inline = false;

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let lead = if idx == 0 {
            format!("{:<LABEL_COL$}", "TOPIC")
        } else {
            cont_pad.clone()
        };
        let mut spans = vec![
            Span::styled(lead, muted_st),
            Span::styled(chunk.clone(), text_st),
        ];
        if show_all && idx == last_idx && chunk.width() + 9 <= val_w {
            spans.push(Span::raw(" "));
            spans.push(Span::styled("show all", accent_st));
            appended_inline = true;
        }
        out.push(Line::from(spans));
    }
    if show_all && !appended_inline {
        out.push(Line::from(vec![
            Span::styled(cont_pad, muted_st),
            Span::styled(trunc_to_width("show all", val_w), accent_st),
        ]));
    }
    out
}

fn indent_rule_line(inner_width: usize, rule_st: Style) -> Line<'static> {
    let text = if inner_width > LABEL_COL {
        format!(
            "{}{}",
            " ".repeat(LABEL_COL),
            "─".repeat(inner_width - LABEL_COL)
        )
    } else {
        "─".repeat(inner_width)
    };
    Line::from(Span::styled(text, rule_st))
}

fn full_rule_line(inner_width: usize, rule_st: Style) -> Line<'static> {
    Line::from(Span::styled("─".repeat(inner_width), rule_st))
}

fn push_rule_block(
    lines: &mut Vec<Line<'static>>,
    rule: Line<'static>,
    spacing: MarginSpacing,
) {
    push_blanks(lines, spacing.rule_before);
    lines.push(rule);
    push_blanks(lines, spacing.rule_after);
}

pub(crate) fn build_margin_summary_lines(
    margin: Option<&MarginSummary>,
    opts: MarginRenderOpts<'_>,
    used_lines: Vec<Line<'static>>,
    watch_alert: Option<&str>,
    th: &ThemeStyles,
) -> Vec<Line<'static>> {
    build_margin_summary_lines_with_layout(
        margin,
        opts,
        None,
        None,
        false,
        used_lines,
        watch_alert,
        th,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_margin_summary_lines_with_layout(
    margin: Option<&MarginSummary>,
    opts: MarginRenderOpts<'_>,
    available_height: Option<usize>,
    sess_line: Option<Line<'static>>,
    fit_plan_to_height: bool,
    used_lines: Vec<Line<'static>>,
    watch_alert: Option<&str>,
    th: &ThemeStyles,
) -> Vec<Line<'static>> {
    let inner_width = opts.inner_width;
    let plan_cap = opts.plan_cap;
    let p = &th.palette;
    let text_st = if opts.in_modal {
        th.modal_style()
    } else {
        th.canvas_style()
    };
    let muted_st = if opts.in_modal {
        th.modal_muted_style()
    } else {
        th.muted_style()
    };
    let rule_st = if opts.in_modal {
        th.modal_rule_style()
    } else {
        th.rule_style(false)
    };
    let surface_bg = (!p.no_bg).then_some(text_st.bg).flatten();

    let accent_st = with_surface_bg(
        Style::default().fg(to_ratatui_color(p.accent_primary)),
        surface_bg,
    );
    let wt_st = with_surface_bg(
        th.tone_style(SemanticTone::AccentSecondary, false),
        surface_bg,
    );
    let warn_st = with_surface_bg(
        th.tone_style(SemanticTone::WarningAmber, false),
        surface_bg,
    );
    let workspace_rows = build_workspace_rows(
        opts.workspace,
        inner_width,
        text_st,
        muted_st,
        wt_st,
        warn_st,
    );
    let Some(m) = margin else {
        let mut lines = Vec::new();
        if let Some(sl) = sess_line {
            lines.push(sl);
        } else if available_height.is_some_and(|h| h >= 3) {
            push_blanks(&mut lines, 1);
        }
        lines.extend(workspace_rows);
        if let Some(mode_txt) = resolve_poteto_mode_label(opts.poteto_mode, None) {
            lines.extend(wrap_labelled_lines(
                "MODE",
                &mode_txt,
                accent_st,
                muted_st,
                inner_width,
            ));
        }
        lines.push(Line::from(Span::styled("No margin telemetry", muted_st)));
        return lines;
    };

    let sess_rows: Vec<Line<'static>> = sess_line.into_iter().collect();
    let mode_rows: Vec<Line<'static>> = resolve_poteto_mode_label(opts.poteto_mode, Some(m))
        .map(|mode_txt| wrap_labelled_lines("MODE", &mode_txt, accent_st, muted_st, inner_width))
        .unwrap_or_default();
    let (topic_txt, sess_summary, ask_txt) = resolve_margin_header_texts(m, opts.session_title);
    let topic_rows = wrap_topic_lines(
        &topic_txt,
        m.topics.len() >= 2,
        inner_width,
        text_st,
        muted_st,
        accent_st,
    );
    let sess_summary_rows = if let Some(ss) = sess_summary {
        wrap_labelled_lines("", &ss, muted_st, muted_st, inner_width)
    } else {
        Vec::new()
    };
    let ask_rows = wrap_labelled_lines("ASK", &ask_txt, text_st, muted_st, inner_width);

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
    let take_style = with_surface_bg(Style::default().fg(take_color), surface_bg);
    let take_rows = wrap_prefixed_labelled_lines(
        "TAKE",
        &format!("{take_icon} "),
        take_style,
        &take_txt,
        take_style,
        muted_st,
        inner_width,
    );

    let all_plan_items: Vec<Vec<Line<'static>>> = m
        .steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let lbl = if i == 0 { "PLAN" } else { "" };
            let (mark, col) = match step.status.to_ascii_lowercase().as_str() {
                "done" | "completed" => ("✓", to_ratatui_color(p.alert_green)),
                "active" | "in_progress" | "running" | "doing" => {
                    ("▸", to_ratatui_color(p.accent_primary))
                }
                _ => ("·", to_ratatui_color(p.text_muted)),
            };
            let st = with_surface_bg(Style::default().fg(col), surface_bg);
            let step_clean = strip_ansi_and_controls(&step.text);
            wrap_prefixed_labelled_lines(
                lbl,
                &format!("{mark} "),
                st,
                &step_clean,
                st,
                muted_st,
                inner_width,
            )
        })
        .collect();

    let res_rows = if let Some(ref out) = m.outcome {
        let sum = strip_ansi_and_controls(out.summary.as_deref().unwrap_or(&out.label));
        let mark = strip_ansi_and_controls(&out.mark);
        let tone = outcome_tone(Some(&out.kind), Some(&mark));
        let st = with_surface_bg(th.tone_style(tone, false), surface_bg);
        wrap_prefixed_labelled_lines(
            "RES",
            &format!("{mark} "),
            st,
            &sum,
            st,
            muted_st,
            inner_width,
        )
    } else if let Some(ref lbl) = m.outcome_label {
        let clean = strip_ansi_and_controls(lbl);
        let tone = outcome_tone(None, clean.chars().next().map(|c| c.to_string()).as_deref());
        wrap_labelled_lines(
            "RES",
            &clean,
            with_surface_bg(th.tone_style(tone, false), surface_bg),
            muted_st,
            inner_width,
        )
    } else {
        Vec::new()
    };

    let diag_err_count = m.diag_errors;
    let has_diag = diag_err_count > 0 || !m.diag_items.is_empty();
    let mut diag_rows: Vec<Line<'static>> = Vec::new();
    if has_diag {
        let shown_cnt = if diag_err_count > 0 {
            diag_err_count
        } else {
            m.diag_items.len() as u32
        };
        let hdr = trunc_to_width(&format!("! diag ({shown_cnt})"), inner_width);
        diag_rows.push(Line::from(Span::styled(
            hdr,
            with_surface_bg(th.tone_style(SemanticTone::CriticalRed, true), surface_bg),
        )));
        let item_w = inner_width.saturating_sub(2).max(1);
        for item in m.diag_items.iter().take(4) {
            let f_clean = strip_ansi_and_controls(&item.file);
            let s_clean = strip_ansi_and_controls(&item.summary);
            for chunk in wrap_to_width(&format!("{f_clean} {s_clean}"), item_w) {
                diag_rows.push(Line::from(Span::styled(
                    format!("  {chunk}"),
                    muted_st,
                )));
            }
        }
    }

    let mut watch_rows: Vec<Line<'static>> = Vec::new();
    if let Some(alert) = watch_alert {
        let clean = strip_ansi_and_controls(alert);
        let alert_w = inner_width.saturating_sub(2).max(1);
        let alert_st = with_surface_bg(th.tone_style(SemanticTone::WarningAmber, false), surface_bg);
        for (idx, chunk) in wrap_to_width(&clean, alert_w).into_iter().enumerate() {
            let lead = if idx == 0 { "! " } else { "  " };
            watch_rows.push(Line::from(Span::styled(format!("{lead}{chunk}"), alert_st)));
        }
    }

    let has_used = !used_lines.is_empty();
    let has_alerts = !diag_rows.is_empty() || !watch_rows.is_empty();
    let base_non_plan_rows = sess_rows.len()
        + workspace_rows.len()
        + mode_rows.len()
        + topic_rows.len()
        + sess_summary_rows.len()
        + ask_rows.len()
        + take_rows.len()
        + res_rows.len()
        + used_lines.len()
        + diag_rows.len()
        + watch_rows.len();

    let visible_plan_count = if fit_plan_to_height
        && let Some(avail_h) = available_height
        && plan_cap.is_none()
    {
        let est_has_exec = !all_plan_items.is_empty() || !res_rows.is_empty();
        let est_rules = 1
            + usize::from(est_has_exec || has_used)
            + usize::from(est_has_exec && has_used)
            + usize::from(has_alerts);
        let compact_non_plan = base_non_plan_rows + est_rules;
        let all_plan_rows: usize = all_plan_items.iter().map(Vec::len).sum();
        if compact_non_plan + all_plan_rows <= avail_h {
            all_plan_items.len()
        } else {
            let budget = avail_h.saturating_sub(compact_non_plan);
            let mut used = 0usize;
            let mut fit = 0usize;
            for item in &all_plan_items {
                if used + item.len() > budget {
                    break;
                }
                used += item.len();
                fit += 1;
            }
            fit
        }
    } else {
        plan_cap.unwrap_or(all_plan_items.len()).min(all_plan_items.len())
    };
    let visible_plan_items: Vec<Vec<Line<'static>>> =
        all_plan_items.into_iter().take(visible_plan_count).collect();
    let visible_plan_rows: usize = visible_plan_items.iter().map(Vec::len).sum();
    let has_plan = !visible_plan_items.is_empty();
    let has_exec = has_plan || !res_rows.is_empty();

    let rule_count = 1
        + usize::from(has_exec || has_used)
        + usize::from(has_exec && has_used)
        + usize::from(has_alerts);
    let pair_slots =
        usize::from(!sess_rows.is_empty() || !workspace_rows.is_empty() || !mode_rows.is_empty())
            + 1
            + usize::from(has_plan && !res_rows.is_empty());
    let plan_gap_slots = visible_plan_items.len().saturating_sub(1);
    let used_gap_slots = used_lines.len().saturating_sub(1);
    let alert_gap_slots = usize::from(!diag_rows.is_empty() && !watch_rows.is_empty());
    let compact_rows = base_non_plan_rows + visible_plan_rows + rule_count;
    let spacing = available_height
        .map(|h| {
            compute_margin_spacing(
                h,
                compact_rows,
                rule_count,
                pair_slots,
                plan_gap_slots,
                used_gap_slots,
                alert_gap_slots,
            )
        })
        .unwrap_or_default();

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(available_height.unwrap_or(compact_rows));
    push_blanks(&mut lines, spacing.top_pad);

    if !sess_rows.is_empty() || !workspace_rows.is_empty() || !mode_rows.is_empty() {
        lines.extend(sess_rows);
        lines.extend(workspace_rows);
        lines.extend(mode_rows);
        push_blanks(&mut lines, spacing.pair_gap);
    }
    lines.extend(topic_rows);
    lines.extend(sess_summary_rows);

    push_rule_block(&mut lines, indent_rule_line(inner_width, rule_st), spacing);

    lines.extend(ask_rows);
    push_blanks(&mut lines, spacing.pair_gap);
    lines.extend(take_rows);

    if has_exec || has_used {
        push_rule_block(&mut lines, indent_rule_line(inner_width, rule_st), spacing);
    }
    if has_exec {
        for (i, step_lines) in visible_plan_items.into_iter().enumerate() {
            if i > 0 {
                push_blanks(&mut lines, spacing.plan_step_gap);
            }
            lines.extend(step_lines);
        }
        if has_plan && !res_rows.is_empty() {
            push_blanks(&mut lines, spacing.pair_gap);
        }
        lines.extend(res_rows);
    }
    if has_exec && has_used {
        push_rule_block(&mut lines, indent_rule_line(inner_width, rule_st), spacing);
    }
    if has_used {
        for (i, used_line) in used_lines.into_iter().enumerate() {
            if i > 0 {
                push_blanks(&mut lines, spacing.used_row_gap);
            }
            lines.push(used_line);
        }
    }
    if has_alerts {
        push_rule_block(&mut lines, full_rule_line(inner_width, rule_st), spacing);
        lines.extend(diag_rows);
        if alert_gap_slots > 0 {
            push_blanks(&mut lines, spacing.alert_group_gap);
        }
        lines.extend(watch_rows);
    }

    lines
}

fn render_margin_body(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) -> usize {
    let p = &th.palette;
    let inner_w = area.width as usize;
    let avail_h = area.height as usize;
    let show_used_nums = (view.focus == FocusPane::RightDock
        && view.right_dock_mode == RightDockMode::Margin)
        || shortcuts_visible(view, modal);
    let mut lines: Vec<Line> = Vec::new();

    let summary = active_summary(replica, view);
    let detail_margin = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| &d.full_margin);
    let health = health_telemetry(summary, detail_margin);

    if let Some(s) = summary {
        let ws = resolve_workspace_display_for_session(s, view.home_dir.as_deref(), view.is_remote);
        let phase_txt = if ws.is_new_chat {
            "new chat"
        } else {
            match s.phase {
                SessionPhase::Working => "working",
                SessionPhase::WaitingInput => "input",
                SessionPhase::Aborted => "aborted",
                SessionPhase::Failed => "failed",
                SessionPhase::Idle => "idle",
            }
        };
        let slot_str = s
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        let phase_tone = if ws.is_new_chat {
            SemanticTone::AccentPrimary
        } else {
            session_phase_tone(s.phase, s.unread_done)
        };
        let sess_val_w = inner_w.saturating_sub(LABEL_COL);
        let phase_raw = format!("{slot_str}{phase_txt}");
        let phase_cut = trunc_to_width(&phase_raw, sess_val_w);
        let mut sess_rem = sess_val_w.saturating_sub(phase_cut.width());
        let mut sess_spans = vec![
            Span::styled(format!("{:<LABEL_COL$}", "SESS"), th.muted_style()),
            Span::styled(
                phase_cut,
                th.tone_style(
                    phase_tone,
                    matches!(
                        s.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    ),
                ),
            ),
        ];
        if !s.bg_tasks.is_empty() && sess_rem > 0 {
            let bg_cut = trunc_to_width(&format!(" · {} bg", s.bg_tasks.len()), sess_rem);
            sess_rem = sess_rem.saturating_sub(bg_cut.width());
            let _ = sess_rem;
            sess_spans.push(Span::styled(
                bg_cut,
                th.tone_style(SemanticTone::AccentSecondary, false),
            ));
        }
        let sess_line = Line::from(sess_spans);

        if let Some(m) = detail_margin {
            let mut used_lines = Vec::new();
            let mut first_used = true;
            for i in 0..7 {
                let (cat, cnt, agent_cnt, new_items) =
                    canonical_used_row_summary(replica, view, i);
                if cnt == 0 {
                    continue;
                }
                let lbl = if first_used { "USED" } else { "" };
                first_used = false;
                let val_w = inner_w.saturating_sub(LABEL_COL);
                let base_txt = if show_used_nums {
                    format!("[{}] {cat:<9} {cnt}", i + 1)
                } else {
                    format!("{cat:<9} {cnt}")
                };
                let mut rem = val_w;
                let mut row_spans =
                    vec![Span::styled(format!("{lbl:<LABEL_COL$}"), th.muted_style())];
                let base_cut = trunc_to_width(&base_txt, rem);
                rem = rem.saturating_sub(base_cut.width());
                row_spans.push(Span::styled(base_cut, th.canvas_style()));
                if agent_cnt > 0 && rem > 0 {
                    let sub_cut = trunc_to_width(&format!(" ({agent_cnt} sub)"), rem);
                    rem = rem.saturating_sub(sub_cut.width());
                    row_spans.push(Span::styled(
                        sub_cut,
                        th.tone_style(SemanticTone::AccentPrimary, false),
                    ));
                }
                if let Some(first_new) = new_items.first()
                    && rem > 0
                {
                    let new_cut =
                        trunc_to_width(&format!(" +{}", strip_ansi_and_controls(first_new)), rem);
                    row_spans.push(Span::styled(
                        new_cut,
                        th.tone_style(SemanticTone::HealthyGreen, false),
                    ));
                }
                used_lines.push(Line::from(row_spans));
            }
            let watch_alert = if !health.watch_ok {
                Some(health.watch_alert.as_deref().unwrap_or("watchdog alert"))
            } else {
                None
            };
            lines = build_margin_summary_lines_with_layout(
                Some(m),
                MarginRenderOpts {
                    inner_width: inner_w,
                    plan_cap: None,
                    in_modal: false,
                    session_title: Some(&s.title),
                    poteto_mode: s.poteto_mode,
                    workspace: Some(&ws),
                },
                Some(avail_h),
                Some(sess_line),
                true,
                used_lines,
                watch_alert,
                th,
            );
        } else {
            let mp = &s.margin_preview;
            let ask_txt = strip_ansi_and_controls(mp.goal.as_deref().unwrap_or("—"));
            let ask_rows = wrap_labelled_lines(
                "ASK",
                &ask_txt,
                th.canvas_style(),
                th.muted_style(),
                inner_w,
            );
            let take_rows = if let Some(ref lbl) = mp.take_label {
                let col = if mp.take_ok {
                    to_ratatui_color(p.alert_green)
                } else {
                    to_ratatui_color(p.alert_amber)
                };
                let glyph = if mp.take_ok { "✓" } else { "!" };
                let take_st = Style::default().fg(col);
                wrap_prefixed_labelled_lines(
                    "TAKE",
                    &format!("{glyph} "),
                    take_st,
                    &strip_ansi_and_controls(lbl),
                    take_st,
                    th.muted_style(),
                    inner_w,
                )
            } else {
                Vec::new()
            };
            let plan_rows = if mp.steps_total > 0 {
                wrap_labelled_lines(
                    "PLAN",
                    &format!("{}/{} steps", mp.steps_done, mp.steps_total),
                    th.canvas_style(),
                    th.muted_style(),
                    inner_w,
                )
            } else {
                Vec::new()
            };
            let mode_rows: Vec<Line<'static>> = resolve_poteto_mode_label(s.poteto_mode, None)
                .map(|mode_txt| {
                    wrap_labelled_lines(
                        "MODE",
                        &mode_txt,
                        th.tone_style(SemanticTone::AccentPrimary, false),
                        th.muted_style(),
                        inner_w,
                    )
                })
                .unwrap_or_default();
            let workspace_rows = build_canvas_workspace_rows(&ws, inner_w, th);
            let rule_count = 1 + usize::from(!plan_rows.is_empty());
            let pair_slots = usize::from(!take_rows.is_empty());
            let compact_rows = 1
                + workspace_rows.len()
                + mode_rows.len()
                + ask_rows.len()
                + take_rows.len()
                + plan_rows.len()
                + rule_count;
            let spacing = compute_margin_spacing(
                avail_h,
                compact_rows,
                rule_count,
                pair_slots,
                0,
                0,
                0,
            );
            push_blanks(&mut lines, spacing.top_pad);
            lines.push(sess_line);
            lines.extend(workspace_rows);
            lines.extend(mode_rows);
            push_rule_block(&mut lines, indent_rule_line(inner_w, th.rule_style(false)), spacing);
            lines.extend(ask_rows);
            if !take_rows.is_empty() {
                push_blanks(&mut lines, spacing.pair_gap);
                lines.extend(take_rows);
            }
            if !plan_rows.is_empty() {
                push_rule_block(&mut lines, indent_rule_line(inner_w, th.rule_style(false)), spacing);
                lines.extend(plan_rows);
            }
        }
    } else if view.is_draft() {
        let ws = resolve_active_workspace_display(replica, view);
        let show_keys = shortcuts_visible(view, modal);
        let sess_line = Line::from(vec![
            Span::styled(format!("{:<LABEL_COL$}", "SESS"), th.muted_style()),
            Span::styled(
                "new chat",
                th.tone_style(SemanticTone::AccentPrimary, false),
            ),
        ]);
        let workspace_rows = build_canvas_workspace_rows(&ws, inner_w, th);
        let mode_rows: Vec<Line<'static>> = if view.draft().is_some_and(|d| d.poteto_mode) {
            wrap_labelled_lines(
                "MODE",
                "poteto",
                th.tone_style(SemanticTone::AccentPrimary, false),
                th.muted_style(),
                inner_w,
            )
        } else {
            Vec::new()
        };
        let (hint_text, hint_st) = if ws.is_home {
            let msg = if show_keys {
                "No project rules · Press Alt+O or /folder"
            } else {
                "No project rules · /folder"
            };
            (msg, th.tone_style(SemanticTone::WarningAmber, false))
        } else {
            ("Send a message to start", th.muted_style())
        };
        let hint_rows: Vec<Line<'static>> = wrap_to_width(hint_text, inner_w.max(1))
            .into_iter()
            .map(|chunk| Line::from(Span::styled(chunk, hint_st)))
            .collect();
        let compact_rows = 1 + workspace_rows.len() + mode_rows.len() + 1 + hint_rows.len();
        let spacing = compute_margin_spacing(avail_h, compact_rows, 1, 0, 0, 0, 0);
        push_blanks(&mut lines, spacing.top_pad);
        lines.push(sess_line);
        lines.extend(workspace_rows);
        lines.extend(mode_rows);
        push_rule_block(
            &mut lines,
            indent_rule_line(inner_w, th.rule_style(false)),
            spacing,
        );
        lines.extend(hint_rows);
    } else {
        if avail_h >= 3 {
            push_blanks(&mut lines, 1);
        }
        lines.push(Line::from(Span::styled(
            "No margin telemetry",
            th.muted_style(),
        )));
    }

    let max_scroll = lines.len().saturating_sub(avail_h);
    let scroll = view.margin_scroll.min(max_scroll);
    let doc_plain: Vec<String> = lines
        .iter()
        .map(|l| line_plain_text(l).trim_end().to_string())
        .collect();
    let visible: Vec<Line> = lines.into_iter().skip(scroll).collect();
    hit_map.pane_rects[2] = area;
    hit_map.pane_visible_start[2] = scroll;
    hit_map.pane_lines[2] = doc_plain[scroll..].to_vec();
    hit_map.pane_doc_lines[2] = doc_plain;
    frame.render_widget(Paragraph::new(visible).style(th.canvas_style()), area);
    max_scroll
}

struct RenderedBtwRow {
    line: Line<'static>,
    plain: String,
    copy_code_payload: Option<String>,
    copy_col_start: u16,
    copy_width: u16,
    copy_block_id: String,
    details_toggle: Option<(String, bool)>,
    links: Vec<LineLinkSpan>,
}

fn push_btw_simple(rows: &mut Vec<RenderedBtwRow>, line: Line<'static>, plain: String) {
    rows.push(RenderedBtwRow {
        line,
        plain,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle: None,
        links: Vec::new(),
    });
}

fn push_btw_simple_with_links(
    rows: &mut Vec<RenderedBtwRow>,
    line: Line<'static>,
    plain: String,
    links: Vec<LineLinkSpan>,
) {
    rows.push(RenderedBtwRow {
        line,
        plain,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle: None,
        links,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_btw_formatted_block(
    rows: &mut Vec<RenderedBtwRow>,
    blk: FormattedBlock,
    block_id_prefix: &str,
    fence_idx: &mut usize,
    view: &ClientViewState,
    now_ms: u64,
    th: &ThemeStyles,
) {
    match blk {
        FormattedBlock::Line { line, plain, links } => {
            push_btw_simple_with_links(rows, line, plain, links)
        }
        FormattedBlock::CodeHeader {
            line,
            plain,
            copy_payload,
            copy_col_start,
            copy_width,
            spec,
        } => {
            let block_id = format!("{block_id_prefix}:{}", *fence_idx);
            *fence_idx += 1;
            let (line, plain, copy_col_start, copy_width) =
                if view.is_code_block_copied(&block_id, now_ms) {
                    crate::markdown::build_code_header_row(
                        &spec.prefix_spans,
                        &spec.lang,
                        spec.body_w,
                        true,
                        th,
                    )
                } else {
                    (line, plain, copy_col_start, copy_width)
                };
            rows.push(RenderedBtwRow {
                line,
                plain,
                copy_code_payload: Some(copy_payload),
                copy_col_start,
                copy_width,
                copy_block_id: block_id,
                details_toggle: None,
                links: Vec::new(),
            });
        }
    }
}

fn render_btw_body(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) -> usize {
    let p = &th.palette;
    let used_basenames = unique_used_files_by_basename(replica, view);
    let link_ctx = MarkdownLinkCtx {
        unique_used_by_basename: Some(&used_basenames),
    };
    let mut rows: Vec<RenderedBtwRow> = Vec::new();
    let w = area.width as usize;
    let active_tab = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .and_then(|det| {
            det.active_btw_tab
                .as_deref()
                .and_then(|id| det.btw_tabs.iter().find(|t| t.id == id))
                .or_else(|| det.btw_tabs.first())
        });

    if let Some(tab) = active_tab {
        if tab.messages.is_empty() {
            let txt = "Side-chat ready (/btw <msg>)";
            push_btw_simple(&mut rows, Line::from(Span::styled(txt, th.muted_style())), txt.to_string());
        } else {
            for (msg_idx, m) in tab.messages.iter().enumerate() {
                if msg_idx > 0 {
                    push_btw_simple(&mut rows, Line::from(""), String::new());
                }
                if m.role == MessageRole::User {
                    let tag = "you: ";
                    let cont = "     ";
                    let tag_st = th.active_bar_style();
                    let body_st = th.user_msg_style();
                    let body_w = w.saturating_sub(tag.len()).max(4);
                    let cleaned = strip_ansi_clean(&m.text);
                    let raw_lines: Vec<&str> = if cleaned.is_empty() {
                        vec![""]
                    } else {
                        cleaned.lines().collect()
                    };
                    let mut first_row = true;
                    for raw_ln in raw_lines {
                        for (wrapped, mut wrapped_links) in
                            wrap_inline_markdown_with_links(raw_ln, body_w, body_st, th, &link_ctx)
                        {
                            let lead_txt = if first_row { tag } else { cont };
                            let lead_st = if first_row { tag_st } else { body_st };
                            let lead_cols = lead_txt.width() as u16;
                            for lk in &mut wrapped_links {
                                lk.col_start = lk.col_start.saturating_add(lead_cols);
                            }
                            first_row = false;
                            let mut spans = vec![Span::styled(lead_txt.to_string(), lead_st)];
                            spans.extend(wrapped);
                            let plain = line_plain_text(&Line::from(spans.clone()))
                                .trim_end()
                                .to_string();
                            push_btw_simple_with_links(
                                &mut rows,
                                Line::from(spans),
                                plain,
                                wrapped_links,
                            );
                        }
                    }
                    continue;
                }

                let segments = parse_details_blocks(&m.text);
                if segments.is_empty() {
                    push_btw_simple(&mut rows, Line::from(Span::styled("…", th.muted_style())), "…".to_string());
                    continue;
                }
                let sid = view
                    .viewed_session_id()
                    .map(|s| s.as_str())
                    .unwrap_or("draft");
                let mut fence_idx = 0usize;
                let block_id_prefix = format!("btw:{sid}:{}:{msg_idx}:{}", tab.id, m.id);
                for (seg_idx, seg) in segments.into_iter().enumerate() {
                    match seg {
                        MessageSegment::Prose(text) => {
                            for blk in format_markdown_blocks_with_ctx(&text, "", w, th, &link_ctx) {
                                push_btw_formatted_block(
                                    &mut rows,
                                    blk,
                                    &block_id_prefix,
                                    &mut fence_idx,
                                    view,
                                    now_ms,
                                    th,
                                );
                            }
                        }
                        MessageSegment::Details {
                            summary,
                            body,
                            default_open,
                            ..
                        } => {
                            let summary_clean = strip_ansi_and_controls(&summary);
                            let key = format!("btw:{}:{msg_idx}:{seg_idx}:{summary_clean}", tab.id);
                            let expanded = is_detail_open(view, &key, default_open);
                            let arrow = if expanded { "▾" } else { "▸" };
                            let hdr = format!("{arrow} {summary_clean}");
                            rows.push(RenderedBtwRow {
                                line: Line::from(Span::styled(
                                    hdr.clone(),
                                    Style::default()
                                        .fg(to_ratatui_color(p.accent_secondary))
                                        .add_modifier(Modifier::BOLD),
                                )),
                                plain: hdr,
                                copy_code_payload: None,
                                copy_col_start: 0,
                                copy_width: 0,
                                copy_block_id: String::new(),
                                details_toggle: Some((key, default_open)),
                                links: Vec::new(),
                            });
                            if expanded {
                                let detail_prefix = [Span::styled("┃ ", th.quote_bar_style())];
                                for blk in format_markdown_blocks_with_prefix_and_ctx(
                                    &body,
                                    &detail_prefix,
                                    w,
                                    None,
                                    th,
                                    &link_ctx,
                                ) {
                                    push_btw_formatted_block(
                                        &mut rows,
                                        blk,
                                        &block_id_prefix,
                                        &mut fence_idx,
                                        view,
                                        now_ms,
                                        th,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        if tab.working {
            let txt = "… side-chat thinking";
            push_btw_simple(
                &mut rows,
                Line::from(Span::styled(
                    txt,
                    Style::default().fg(to_ratatui_color(p.accent_primary)),
                )),
                txt.to_string(),
            );
        }
        if !tab.queued_prompts.is_empty() {
            let prefix = format!("[{} queued]", tab.queued_prompts.len());
            if area.width >= 22
                && let Some(last) = tab.queued_prompts.last()
            {
                let clean = strip_ansi_and_controls(last)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let suffix = " · ↑ edit";
                let avail = (area.width as usize)
                    .saturating_sub(prefix.width() + suffix.width() + 3);
                if avail >= 6 {
                    let preview = trunc_to_width(&clean, avail);
                    let rest = format!(" \"{preview}\"{suffix}");
                    let plain = format!("{prefix}{rest}");
                    push_btw_simple(
                        &mut rows,
                        Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::default().fg(to_ratatui_color(p.alert_amber)),
                            ),
                            Span::styled(rest, th.muted_style()),
                        ]),
                        plain,
                    );
                } else {
                    push_btw_simple(
                        &mut rows,
                        Line::from(Span::styled(
                            prefix.clone(),
                            Style::default().fg(to_ratatui_color(p.alert_amber)),
                        )),
                        prefix,
                    );
                }
            } else {
                push_btw_simple(
                    &mut rows,
                    Line::from(Span::styled(
                        prefix.clone(),
                        Style::default().fg(to_ratatui_color(p.alert_amber)),
                    )),
                    prefix,
                );
            }
        }
    } else {
        let txt = "Side-chat ready (/btw <msg>)";
        push_btw_simple(&mut rows, Line::from(Span::styled(txt, th.muted_style())), txt.to_string());
    }
    let view_h = area.height as usize;
    let max_off = rows.len().saturating_sub(view_h);
    let clamped = view.btw_scroll.min(max_off);
    let start = rows.len().saturating_sub(view_h).saturating_sub(clamped);
    let end = (start + view_h).min(rows.len());

    let mut slice_lines = Vec::with_capacity(end.saturating_sub(start));
    let mut plain_lines = Vec::with_capacity(end.saturating_sub(start));
    for (rel_y, row) in rows[start..end].iter().enumerate() {
        if let Some(ref payload) = row.copy_code_payload
            && row.copy_width > 0
            && row.copy_col_start < area.width
        {
            hit_map.code_copy_hitboxes.push((
                Rect {
                    x: area.x + row.copy_col_start,
                    y: area.y + rel_y as u16,
                    width: row
                        .copy_width
                        .min(area.width.saturating_sub(row.copy_col_start)),
                    height: 1,
                },
                payload.clone(),
            ));
            hit_map.code_copy_block_ids.push(row.copy_block_id.clone());
        }
        if let Some((ref key, def_open)) = row.details_toggle {
            hit_map.details_hitboxes.push((
                Rect {
                    x: area.x,
                    y: area.y + rel_y as u16,
                    width: area.width,
                    height: 1,
                },
                key.clone(),
                def_open,
            ));
        }
        for lk in &row.links {
            if lk.col_width > 0 && lk.col_start < area.width {
                let width = lk.col_width.min(area.width.saturating_sub(lk.col_start));
                if width > 0 {
                    hit_map.link_hitboxes.push(LinkHitbox {
                        rect: Rect {
                            x: area.x + lk.col_start,
                            y: area.y + rel_y as u16,
                            width,
                            height: 1,
                        },
                        pane: PaneId::BtwPane,
                        bounds: area,
                        target: lk.target.clone(),
                        can_open: lk.can_open,
                    });
                }
            }
        }
        plain_lines.push(row.plain.clone());
        slice_lines.push(row.line.clone());
    }
    hit_map.pane_rects[2] = area;
    hit_map.pane_visible_start[2] = start;
    hit_map.pane_lines[2] = plain_lines;
    hit_map.pane_doc_lines[2] = rows.into_iter().map(|r| r.plain).collect();
    frame.render_widget(Paragraph::new(slice_lines).style(th.canvas_style()), area);
    max_off
}

pub(crate) fn quota_hud_line(
    replica: &ReplicaStore,
    th: &ThemeStyles,
    group_key: &str,
    label: &str,
    avail_width: u16,
    now_ms: u64,
) -> Line<'static> {
    let Some(g) = replica
        .quota
        .groups
        .iter()
        .find(|g| g.key.eq_ignore_ascii_case(group_key))
    else {
        return Line::from(Span::styled(format!("{label:<6} --%"), th.muted_style()));
    };
    if g.buckets.is_empty() {
        return Line::from(Span::styled(format!("{label:<6} --%"), th.muted_style()));
    }
    if g.buckets.len() == 1 {
        let b = &g.buckets[0];
        let win = quota_window_label(&b.window);
        if b.disabled {
            return Line::from(vec![
                Span::styled(format!("{label:<6} {win} "), th.muted_style()),
                Span::styled("off", th.muted_style()),
            ]);
        }
        let sev = quota_severity(b.remaining_pct);
        let compact_reset = avail_width > 0 && (avail_width as usize) < 18;
        let reset = format_quota_reset(b.reset_at_ms, b.remaining_pct, now_ms, compact_reset);
        let reset_suffix = if reset.is_empty() {
            String::new()
        } else {
            format!(" {reset}")
        };
        let mut spans = vec![
            Span::styled(format!("{label:<6} {win} "), th.muted_style()),
            Span::styled(
                format!("{:>3}%", b.remaining_pct),
                Style::default()
                    .fg(th.quota_color(sev))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(reset_suffix, th.muted_style()),
        ];
        let prefix_w: usize = spans.iter().map(|s| s.content.width()).sum();
        if avail_width == 0 || prefix_w + 1 + 12 <= avail_width as usize {
            let bar = render_quota_bar_10(b.remaining_pct);
            spans.push(Span::styled(
                format!(" {bar}"),
                Style::default().fg(th.quota_color(sev)),
            ));
        }
        return Line::from(spans);
    }

    let short_label = if group_key.eq_ignore_ascii_case("gemini") {
        "Gem".to_string()
    } else if group_key.eq_ignore_ascii_case("claude") {
        "Cld".to_string()
    } else {
        trunc_to_width(label, 3)
    };
    let build_multi =
        |prefix_label: &str, pad_width: usize, compact_reset: bool, sep: &str| -> (Line<'static>, usize) {
            let mut spans = vec![Span::styled(
                format!("{prefix_label:<pad_width$} "),
                th.muted_style(),
            )];
            for (idx, b) in g.buckets.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(sep.to_string(), th.muted_style()));
                }
                let win = quota_window_label(&b.window);
                if b.disabled {
                    spans.push(Span::styled(format!("{win} off"), th.muted_style()));
                } else {
                    let sev = quota_severity(b.remaining_pct);
                    let reset =
                        format_quota_reset(b.reset_at_ms, b.remaining_pct, now_ms, compact_reset);
                    spans.push(Span::styled(format!("{win} "), th.muted_style()));
                    spans.push(Span::styled(
                        format!("{}%", b.remaining_pct),
                        Style::default()
                            .fg(th.quota_color(sev))
                            .add_modifier(Modifier::BOLD),
                    ));
                    if !reset.is_empty() {
                        spans.push(Span::styled(format!(" {reset}"), th.muted_style()));
                    }
                }
            }
            let width = spans.iter().map(|s| s.content.width()).sum();
            (Line::from(spans), width)
        };
    let (full_sep, full_sep_w) = build_multi(label, 6, false, " · ");
    if avail_width == 0 || full_sep_w <= avail_width as usize {
        return full_sep;
    }
    let (full_tight, full_tight_w) = build_multi(label, 6, false, " ");
    if full_tight_w <= avail_width as usize {
        return full_tight;
    }
    let (short_sep, short_sep_w) = build_multi(&short_label, 3, false, " · ");
    if short_sep_w <= avail_width as usize {
        return short_sep;
    }
    let (short_tight, short_tight_w) = build_multi(&short_label, 3, false, " ");
    if short_tight_w <= avail_width as usize {
        return short_tight;
    }
    let (compact_line, _) = build_multi(&short_label, 3, true, " ");
    compact_line
}

pub(crate) fn quota_weekly_hud_line(
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    group_key: &str,
    label: &str,
    avail_width: u16,
) -> Line<'static> {
    let short_label = if group_key.eq_ignore_ascii_case("gemini") {
        "Gem".to_string()
    } else if group_key.eq_ignore_ascii_case("claude") {
        "Cld".to_string()
    } else {
        trunc_to_width(label, 3)
    };
    let format_placeholder = |suffix: &str| {
        let w = avail_width as usize;
        let text = if w == 0 || w >= 16 {
            format!("{label:<6} {suffix}")
        } else {
            trunc_to_width(&format!("{short_label:<3} {suffix}"), w)
        };
        Line::from(Span::styled(text, th.muted_style()))
    };
    let Some(g) = replica
        .quota
        .groups
        .iter()
        .find(|g| g.key.eq_ignore_ascii_case(group_key))
    else {
        return format_placeholder("--%");
    };
    let Some(b) = select_weekly_bucket(g) else {
        return format_placeholder("--%");
    };
    if b.disabled {
        return format_placeholder("off");
    }
    let thresholds = TelemetryThresholds::resolve(&view.ui_config.auto_compact, &view.env_thresholds);
    let sev = quota_severity_with(
        b.remaining_pct,
        thresholds.quota_warn_pct,
        thresholds.quota_crit_pct,
    );
    let bar_style = Style::default().fg(th.quota_color(sev));
    let pct_style = Style::default()
        .fg(th.quota_color(sev))
        .add_modifier(Modifier::BOLD);
    let w = avail_width as usize;
    if w == 0 || w >= 24 {
        Line::from(vec![
            Span::styled(format!("{label:<6} "), th.muted_style()),
            Span::styled(render_quota_bar_10(b.remaining_pct), bar_style),
            Span::styled(format!(" {:>3}%", b.remaining_pct), pct_style),
        ])
    } else if w >= 21 {
        Line::from(vec![
            Span::styled(format!("{short_label:<3} "), th.muted_style()),
            Span::styled(render_quota_bar_10(b.remaining_pct), bar_style),
            Span::styled(format!(" {:>3}%", b.remaining_pct), pct_style),
        ])
    } else if w >= 17 {
        Line::from(vec![
            Span::styled(format!("{short_label:<3} "), th.muted_style()),
            Span::styled(render_quota_bar_n(b.remaining_pct, 6), bar_style),
            Span::styled(format!(" {:>3}%", b.remaining_pct), pct_style),
        ])
    } else {
        let pct_txt = format!("{}%", b.remaining_pct);
        if w >= 4 + pct_txt.width() {
            Line::from(vec![
                Span::styled(format!("{short_label:<3} "), th.muted_style()),
                Span::styled(pct_txt, pct_style),
            ])
        } else {
            Line::from(Span::styled(
                trunc_to_width(&format!("{short_label:<3} {pct_txt}"), w),
                pct_style,
            ))
        }
    }
}

pub(crate) fn render_pinned_quota_hud(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    if area.height < 3 || area.width == 0 {
        return;
    }
    hit_map.usage_hud_rect = Some(area);
    let gemini_line = quota_weekly_hud_line(replica, view, th, "gemini", "Gemini", area.width);
    let claude_line = quota_weekly_hud_line(replica, view, th, "claude", "Claude", area.width);
    let summary = active_summary(replica, view);
    let detail_margin = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| &d.full_margin);
    let health = health_telemetry(summary, detail_margin);

    let mut status_spans: Vec<Span<'static>> = Vec::new();
    if let Some(active) = summary {
        let slot = active
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        match active.phase {
            SessionPhase::Working => {
                let elapsed = format_duration_ms(active_work_elapsed_ms(active, now_ms));
                status_spans.push(Span::styled(
                    format!("{slot}working · {elapsed}"),
                    th.tone_style(SemanticTone::AccentPrimary, true),
                ));
            }
            SessionPhase::Aborted => {
                status_spans.push(Span::styled(
                    format!("{slot}aborted"),
                    th.tone_style(SemanticTone::CriticalRed, true),
                ));
            }
            SessionPhase::Failed => {
                status_spans.push(Span::styled(
                    format!("{slot}failed"),
                    th.tone_style(SemanticTone::CriticalRed, true),
                ));
            }
            SessionPhase::WaitingInput => {
                let label = if active.accumulated_work_ms > 0 || active.started_work_at_ms.is_some()
                {
                    format!(
                        "{slot}waiting · {}",
                        format_duration_ms(active_work_elapsed_ms(active, now_ms))
                    )
                } else {
                    format!("{slot}waiting")
                };
                status_spans.push(Span::styled(
                    label,
                    th.tone_style(SemanticTone::WarningAmber, true),
                ));
            }
            SessionPhase::Idle => {
                status_spans.push(Span::styled(format!("{slot}idle"), th.muted_style()));
            }
        }
    } else {
        status_spans.push(Span::styled("idle", th.muted_style()));
    }
    if health.steps_total > 0 {
        status_spans.push(Span::styled(" · ", th.muted_style()));
        status_spans.push(Span::styled(
            format!("{}/{}", health.steps_done, health.steps_total),
            th.tone_style(health.steps_tone, false),
        ));
    }

    frame.render_widget(
        Paragraph::new(vec![gemini_line, claude_line, Line::from(status_spans)])
            .style(th.canvas_style()),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;
    use agy_protocol::session::{
        DiagAlert, LifecycleState, MarginOutcome, MarginPreview, MarginTake, PlanStep,
        SessionDetailEnvelope, SessionId, SessionSummaryLite,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn test_theme() -> ThemeStyles {
        ThemeStyles::from_palette(default_ghostty_fallback_palette(false))
    }

    fn make_session(id: &str, phase: SessionPhase) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            lifecycle: LifecycleState::Active {
                slot_number: Some(1),
                parked: false,
            },
            title: "Margin test".to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/repo".to_string(),
            phase,
            ..Default::default()
        }
    }

    fn seed_replica_with_margin(
        summary: SessionSummaryLite,
        margin: Option<MarginSummary>,
    ) -> (ReplicaStore, ClientViewState) {
        let mut replica = ReplicaStore::default();
        let id = summary.id.clone();
        replica.sessions.insert(id.clone(), summary.clone());
        if let Some(full_margin) = margin {
            replica.active_detail = Some(SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 1,
                summary,
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin,
                has_older: false,
                total_messages: 0,
                compacted_through_msg_id: None,
                reverted_prompts: Vec::new(),
            });
        }
        let mut view = ClientViewState::new("/tmp/repo".into(), None);
        view.switch_session_draft(Some(&id));
        (replica, view)
    }

    fn render_dock(
        width: u16,
        height: u16,
        replica: &ReplicaStore,
        view: &ClientViewState,
    ) -> (Vec<String>, usize) {
        let th = test_theme();
        let modal = AppModal::None;
        let mut hit_map = UiHitMap::default();
        let mut max_scroll = 0usize;
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| {
            let metrics = render_right_dock(
                frame,
                frame.area(),
                replica,
                view,
                &modal,
                &th,
                1000,
                &mut hit_map,
            );
            max_scroll = metrics.margin_max_scroll.unwrap_or(0);
        })
        .unwrap();
        let body = hit_map.pane_rects[2];
        let buf = term.backend().buffer();
        let mut lines = Vec::with_capacity(body.height as usize);
        for y in body.y..body.y + body.height {
            let mut row = String::new();
            let mut x = body.x;
            while x < body.x + body.width {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            lines.push(row.trim_end().to_string());
        }
        (lines, max_scroll)
    }

    fn is_rule_line(line: &str) -> bool {
        let trimmed = line.trim();
        !trimmed.is_empty() && trimmed.chars().all(|c| c == '─')
    }

    fn content_end(lines: &[String]) -> usize {
        lines
            .iter()
            .rposition(|l| !l.is_empty())
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    #[test]
    fn sparse_margin_overview_expands_vertical_spacing() {
        let mut margin = MarginSummary {
            topic: Some("Sparse topic".into()),
            ask: Some("Space out overview".into()),
            take: Some(MarginTake {
                stance: "fine".into(),
                label: "clear".into(),
                why: Some("slack funded".into()),
            }),
            ..Default::default()
        };
        margin.used_counts.insert("files".into(), 3);

        let (replica, view) = seed_replica_with_margin(
            make_session("s1", SessionPhase::Working),
            Some(margin.clone()),
        );
        let (lines, max_scroll) = render_dock(36, 40, &replica, &view);
        println!("=== SPARSE (with 1 USED, 36x40) ===");
        for (i, l) in lines[..content_end(&lines)].iter().enumerate() {
            println!("{i:02}: |{l}|");
        }
        assert_eq!(max_scroll, 0);
        let end = content_end(&lines);
        assert!(lines[0].is_empty(), "expected top blank row");
        assert!(lines.iter().any(|l| l.starts_with("SESS")));
        assert!(lines.iter().any(|l| l.starts_with("TOPIC")));
        assert!(lines.iter().any(|l| l.starts_with("USED")));
        let sess_idx = lines.iter().position(|l| l.starts_with("SESS")).unwrap();
        let topic_idx = lines.iter().position(|l| l.starts_with("TOPIC")).unwrap();
        let ask_idx = lines.iter().position(|l| l.starts_with("ASK")).unwrap();
        let take_idx = lines.iter().position(|l| l.starts_with("TAKE")).unwrap();
        let used_idx = lines.iter().position(|l| l.starts_with("USED")).unwrap();
        assert!(topic_idx > sess_idx + 1, "expected blank between SESS and TOPIC");
        assert!(take_idx > ask_idx + 1, "expected blank between ASK and TAKE");
        let rules: Vec<usize> = lines[..end]
            .iter()
            .enumerate()
            .filter_map(|(i, l)| is_rule_line(l).then_some(i))
            .collect();
        assert_eq!(rules.len(), 2, "expected rules after TOPIC and before USED");
        assert!(rules[0] > topic_idx + 1 && rules[0] + 1 < ask_idx);
        assert!(rules[1] > take_idx + 1 && rules[1] + 1 < used_idx);
        for &r in &rules {
            assert!(lines[r - 1].is_empty(), "expected blank before rule {r}");
            assert!(lines[r + 1].is_empty(), "expected blank after rule {r}");
        }

        // Case B: no PLAN, no RES, no USED -> no dangling trailing rule.
        margin.used_counts.clear();
        let (replica_empty, view_empty) =
            seed_replica_with_margin(make_session("s1", SessionPhase::Idle), Some(margin));
        let (empty_lines, empty_max) = render_dock(36, 40, &replica_empty, &view_empty);
        assert_eq!(empty_max, 0);
        let empty_end = content_end(&empty_lines);
        let empty_rules: Vec<usize> = empty_lines[..empty_end]
            .iter()
            .enumerate()
            .filter_map(|(i, l)| is_rule_line(l).then_some(i))
            .collect();
        assert_eq!(empty_rules.len(), 1, "expected no trailing rule when exec/used empty");
        assert!(empty_lines[0].is_empty(), "expected top blank row");
        assert!(!is_rule_line(&empty_lines[empty_end - 1]));
    }

    #[test]
    fn medium_margin_overview_spaces_plan_steps_and_res() {
        let mut margin = MarginSummary {
            topic: Some("Adaptive layout".into()),
            ask: Some("Space plan rows".into()),
            take: Some(MarginTake {
                stance: "fine".into(),
                label: "ready".into(),
                why: None,
            }),
            steps: vec![
                PlanStep {
                    text: "Create worktree".into(),
                    status: "done".into(),
                },
                PlanStep {
                    text: "Edit margin dock".into(),
                    status: "active".into(),
                },
                PlanStep {
                    text: "Run tests".into(),
                    status: "pending".into(),
                },
            ],
            outcome: Some(MarginOutcome {
                kind: "clear".into(),
                mark: "✓".into(),
                label: "clear".into(),
                summary: Some("All checks green".into()),
                has_follow_up_pause: false,
            }),
            ..Default::default()
        };
        margin.used_counts.insert("files".into(), 2);
        margin.used_counts.insert("shell".into(), 1);

        let (replica, view) =
            seed_replica_with_margin(make_session("s1", SessionPhase::Working), Some(margin));
        let (lines, max_scroll) = render_dock(36, 42, &replica, &view);
        println!("=== MEDIUM (3 steps + RES + 2 USED, 36x42) ===");
        for (i, l) in lines[..content_end(&lines)].iter().enumerate() {
            println!("{i:02}: |{l}|");
        }
        assert_eq!(max_scroll, 0);
        let plan_label_count = lines.iter().filter(|l| l.starts_with("PLAN")).count();
        assert_eq!(plan_label_count, 1, "PLAN label should appear only once");
        let s1 = lines.iter().position(|l| l.contains("Create worktree")).unwrap();
        let s2 = lines.iter().position(|l| l.contains("Edit margin dock")).unwrap();
        let s3 = lines.iter().position(|l| l.contains("Run tests")).unwrap();
        let res_idx = lines.iter().position(|l| l.starts_with("RES")).unwrap();
        let used_idx = lines.iter().position(|l| l.starts_with("USED")).unwrap();
        assert!(s2 > s1 + 1, "expected blank between plan steps 1 and 2");
        assert!(s3 > s2 + 1, "expected blank between plan steps 2 and 3");
        assert!(res_idx > s3 + 1, "expected blank between plan and RES");
        let rule_before_used = (res_idx..used_idx).any(|i| is_rule_line(&lines[i]));
        assert!(rule_before_used, "expected rule separating RES and USED");
    }

    #[test]
    fn dense_and_short_margin_overview_collapses_spacing() {
        let mut margin = MarginSummary {
            topic: Some("Dense session".into()),
            sess_summary: Some("Many fields and alerts".into()),
            ask: Some("Keep content visible".into()),
            take: Some(MarginTake {
                stance: "concern".into(),
                label: "tight".into(),
                why: Some("no slack".into()),
            }),
            steps: vec![
                PlanStep {
                    text: "Step one".into(),
                    status: "done".into(),
                },
                PlanStep {
                    text: "Step two".into(),
                    status: "active".into(),
                },
            ],
            outcome: Some(MarginOutcome {
                kind: "caveats".into(),
                mark: "!".into(),
                label: "caveats".into(),
                summary: Some("Check height".into()),
                has_follow_up_pause: false,
            }),
            diag_ok: false,
            diag_errors: 4,
            diag_items: (0..4)
                .map(|i| DiagAlert {
                    file: format!("file{i}.rs"),
                    summary: "err".into(),
                })
                .collect(),
            watchdog_ok: false,
            watchdog_alert: Some("watch alert".into()),
            ..Default::default()
        };
        margin.used_counts.insert("files".into(), 5);
        margin.used_counts.insert("shell".into(), 3);

        let (replica, view) =
            seed_replica_with_margin(make_session("s1", SessionPhase::Working), Some(margin));
        let (lines, _) = render_dock(36, 14, &replica, &view);
        println!("=== DENSE (36x14) ===");
        for (i, l) in lines.iter().enumerate() {
            println!("{i:02}: |{l}|");
        }
        let end = content_end(&lines);
        assert!(
            lines[..end].iter().all(|l| !l.is_empty()),
            "dense render should add zero optional blanks"
        );
        assert!(lines.iter().any(|l| l.starts_with("SESS")));
        assert!(lines.iter().any(|l| l.starts_with("ASK")));
        assert!(lines.iter().any(|l| l.starts_with("TAKE")));

        let (short_lines, short_max) = render_dock(120, 12, &replica, &view);
        assert!(short_max > 0, "short render with alerts must remain scrollable");
        assert!(
            short_lines.iter().all(|l| !l.is_empty()),
            "short render should add zero optional blanks"
        );
    }

    #[test]
    fn wrapped_margin_values_keep_hanging_indent_and_exact_width() {
        let margin = MarginSummary {
            topic: Some("Long wrapping topic 日本語テスト across narrow pane".into()),
            topics: vec!["one".into(), "two".into()],
            ask: Some("Verify every wrapped line respects CJK 幅 and stays indented".into()),
            take: Some(MarginTake {
                stance: "fine".into(),
                label: "aligned".into(),
                why: Some("continuation aligns cleanly under take value".into()),
            }),
            steps: vec![PlanStep {
                text: "First plan step wraps cleanly with 日本語 content".into(),
                status: "active".into(),
            }],
            outcome: Some(MarginOutcome {
                kind: "clear".into(),
                mark: "✓".into(),
                label: "clear".into(),
                summary: Some("Wrapped outcome stays aligned under value".into()),
                has_follow_up_pause: false,
            }),
            ..Default::default()
        };
        let (replica, view) =
            seed_replica_with_margin(make_session("s1", SessionPhase::Working), Some(margin));
        let inner_w = 22usize; // width 24 minus 2 horizontal margin cols
        let (lines, _) = render_dock(24, 34, &replica, &view);

        for (i, line) in lines.iter().enumerate() {
            assert!(
                line.width() <= inner_w,
                "row {i} exceeded inner width {inner_w}: {line:?} (w={})",
                line.width()
            );
        }
        let topic_idx = lines.iter().position(|l| l.starts_with("TOPIC")).unwrap();
        assert!(
            lines[topic_idx + 1].starts_with(&" ".repeat(LABEL_COL)),
            "TOPIC continuation missing {LABEL_COL}-space indent: {:?}",
            lines[topic_idx + 1]
        );
        let ask_idx = lines.iter().position(|l| l.starts_with("ASK")).unwrap();
        assert!(
            lines[ask_idx + 1].starts_with(&" ".repeat(LABEL_COL)),
            "ASK continuation missing {LABEL_COL}-space indent: {:?}",
            lines[ask_idx + 1]
        );
        let take_idx = lines.iter().position(|l| l.starts_with("TAKE")).unwrap();
        assert!(
            lines[take_idx + 1].starts_with(&" ".repeat(LABEL_COL + 2)),
            "TAKE continuation missing {}-space indent: {:?}",
            LABEL_COL + 2,
            lines[take_idx + 1]
        );
        assert_eq!(lines.iter().filter(|l| l.starts_with("PLAN")).count(), 1);
        let plan_idx = lines.iter().position(|l| l.starts_with("PLAN")).unwrap();
        assert!(
            lines[plan_idx + 1].starts_with(&" ".repeat(LABEL_COL + 2)),
            "PLAN continuation missing {}-space indent: {:?}",
            LABEL_COL + 2,
            lines[plan_idx + 1]
        );
        let res_idx = lines.iter().position(|l| l.starts_with("RES")).unwrap();
        assert!(
            lines[res_idx + 1].starts_with(&" ".repeat(LABEL_COL + 2)),
            "RES continuation missing {}-space indent: {:?}",
            LABEL_COL + 2,
            lines[res_idx + 1]
        );
    }

    #[test]
    fn preview_fallback_spaces_out_when_sparse_and_collapses_when_tight() {
        let mut s = make_session("s1", SessionPhase::Working);
        s.margin_preview = MarginPreview {
            goal: Some("Preview goal".into()),
            take_label: Some("ok".into()),
            take_ok: true,
            steps_done: 1,
            steps_total: 3,
            ..Default::default()
        };
        let (replica, view) = seed_replica_with_margin(s, None);

        let (airy, airy_max) = render_dock(36, 36, &replica, &view);
        assert_eq!(airy_max, 0);
        assert!(airy[0].is_empty(), "expected top blank row in airy preview");
        let ask_idx = airy.iter().position(|l| l.starts_with("ASK")).unwrap();
        let take_idx = airy.iter().position(|l| l.starts_with("TAKE")).unwrap();
        let plan_idx = airy.iter().position(|l| l.starts_with("PLAN")).unwrap();
        assert!(take_idx > ask_idx + 1, "expected blank between ASK and TAKE");
        let rules: Vec<usize> = airy[..content_end(&airy)]
            .iter()
            .enumerate()
            .filter_map(|(i, l)| is_rule_line(l).then_some(i))
            .collect();
        assert_eq!(rules.len(), 2);
        assert!(rules[1] > take_idx + 1 && rules[1] + 1 < plan_idx);

        let (tight, _) = render_dock(36, 10, &replica, &view);
        let tight_end = content_end(&tight);
        assert!(
            tight[..tight_end].iter().all(|l| !l.is_empty()),
            "tight preview should add zero optional blanks"
        );
    }

    #[test]
    fn pinned_quota_hud_scopes_working_timer_to_viewed_session() {
        let mut s1 = make_session("s1", SessionPhase::Working);
        s1.started_work_at_ms = Some(1_000);
        let s1_id = s1.id.clone();

        let mut s2 = make_session("s2", SessionPhase::Idle);
        s2.lifecycle = LifecycleState::Active {
            slot_number: Some(2),
            parked: false,
        };
        s2.margin_preview = MarginPreview {
            steps_done: 2,
            steps_total: 3,
            ..Default::default()
        };
        let s2_id = s2.id.clone();

        let mut s3 = make_session("s3", SessionPhase::WaitingInput);
        s3.lifecycle = LifecycleState::Active {
            slot_number: Some(3),
            parked: false,
        };
        let s3_id = s3.id.clone();

        let mut replica = ReplicaStore::default();
        replica.sessions.insert(s1_id.clone(), s1);
        replica.sessions.insert(s2_id.clone(), s2);
        replica.sessions.insert(s3_id.clone(), s3);

        let th = test_theme();
        let render_status_row = |view: &ClientViewState| -> String {
            let mut hit_map = UiHitMap::default();
            let mut term = Terminal::new(TestBackend::new(36, 3)).unwrap();
            term.draw(|frame| {
                render_pinned_quota_hud(
                    frame,
                    Rect::new(0, 0, 36, 3),
                    &replica,
                    view,
                    &th,
                    15_000,
                    &mut hit_map,
                );
            })
            .unwrap();
            let buf = term.backend().buffer();
            let mut row = String::new();
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, 2)].symbol();
                row.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            row.trim_end().to_string()
        };

        let mut view = ClientViewState::new("/tmp/repo".into(), None);

        view.switch_session_draft(Some(&s1_id));
        let row1 = render_status_row(&view);
        assert!(row1.contains("#1 working · 14s"), "unexpected s1 row: {row1:?}");

        view.switch_session_draft(Some(&s2_id));
        let row2 = render_status_row(&view);
        assert!(row2.contains("#2 idle · 2/3"), "unexpected s2 row: {row2:?}");
        assert!(
            !row2.contains("working") && !row2.contains("14s") && !row2.contains("#1"),
            "s2 leaked s1 timer: {row2:?}"
        );

        view.switch_session_draft(Some(&s3_id));
        let row3 = render_status_row(&view);
        assert!(row3.contains("#3 waiting"), "unexpected s3 row: {row3:?}");
        assert!(
            !row3.contains("working") && !row3.contains("#1"),
            "s3 leaked s1 timer: {row3:?}"
        );

        view.switch_session_draft(None);
        let row_draft = render_status_row(&view);
        assert_eq!(row_draft, "idle", "unexpected draft row: {row_draft:?}");
        assert!(
            !row_draft.contains("working") && !row_draft.contains("#1"),
            "draft leaked s1 timer: {row_draft:?}"
        );
    }

    fn seed_replica_with_quota_and_working_session() -> (ReplicaStore, ClientViewState) {
        use agy_protocol::session::{QuotaBucket, QuotaGroup, QuotaSnapshot};

        let mut s = make_session("s1", SessionPhase::Working);
        s.started_work_at_ms = Some(1_000);
        let (mut replica, view) = seed_replica_with_margin(s, Some(MarginSummary::default()));
        replica.quota = QuotaSnapshot {
            fetched_at_ms: 10_000,
            groups: vec![
                QuotaGroup {
                    key: "gemini".into(),
                    name: "Gemini".into(),
                    short_name: "GEM".into(),
                    buckets: vec![QuotaBucket {
                        id: "gem-wk".into(),
                        window: "wk".into(),
                        remaining_pct: 72,
                        reset_at_ms: Some(90_000),
                        disabled: false,
                    }],
                },
                QuotaGroup {
                    key: "claude".into(),
                    name: "Claude".into(),
                    short_name: "CLD".into(),
                    buckets: vec![QuotaBucket {
                        id: "cld-wk".into(),
                        window: "wk".into(),
                        remaining_pct: 55,
                        reset_at_ms: Some(90_000),
                        disabled: false,
                    }],
                },
            ],
        };
        (replica, view)
    }

    fn buffer_rows(term: &Terminal<TestBackend>) -> Vec<String> {
        let buf = term.backend().buffer();
        let mut out = Vec::with_capacity(buf.area.height as usize);
        for y in 0..buf.area.height {
            let mut row = String::new();
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            out.push(row.trim_end().to_string());
        }
        out
    }

    #[test]
    fn docked_btw_hides_bottom_usage_hud_and_restores_on_other_tabs() {
        let th = test_theme();
        let modal = AppModal::None;
        let (replica, mut view) = seed_replica_with_quota_and_working_session();

        let draw_dock = |width: u16, height: u16, v: &ClientViewState| -> (Vec<String>, UiHitMap) {
            let mut hit_map = UiHitMap::default();
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|frame| {
                let _ = render_right_dock(
                    frame,
                    frame.area(),
                    &replica,
                    v,
                    &modal,
                    &th,
                    15_000,
                    &mut hit_map,
                );
            })
            .unwrap();
            (buffer_rows(&term), hit_map)
        };

        view.right_dock_mode = RightDockMode::Btw;
        let (btw_rows, btw_hits) = draw_dock(40, 20, &view);
        println!("=== DOCKED BTW (40x20) ===");
        for (i, r) in btw_rows.iter().enumerate() {
            println!("{i:02}: |{r}|");
        }
        assert!(btw_hits.usage_hud_rect.is_none());
        assert!(
            btw_rows[19].contains("› Ask /btw"),
            "expected composer on last row, got {:?}",
            btw_rows[19]
        );
        assert!(
            is_rule_line(&btw_rows[18]),
            "expected rule above composer, got {:?}",
            btw_rows[18]
        );
        let btw_text = btw_rows.join("\n");
        assert!(!btw_text.contains("Gemini"));
        assert!(!btw_text.contains("Claude"));
        assert!(!btw_text.contains("working"));
        assert_eq!(btw_hits.pane_rects[2].height, 16);

        let (compact_3_rows, compact_3_hits) = draw_dock(40, 3, &view);
        assert!(compact_3_hits.usage_hud_rect.is_none());
        assert!(is_rule_line(&compact_3_rows[1]));

        let (compact_4_rows, compact_4_hits) = draw_dock(40, 4, &view);
        assert!(compact_4_hits.usage_hud_rect.is_none());
        assert!(is_rule_line(&compact_4_rows[1]));

        let (compact_5_rows, compact_5_hits) = draw_dock(40, 5, &view);
        assert!(compact_5_hits.usage_hud_rect.is_none());
        assert!(is_rule_line(&compact_5_rows[3]));
        assert!(compact_5_rows[4].contains("› Ask /btw"));

        view.right_dock_mode = RightDockMode::Margin;
        let (margin_rows, margin_hits) = draw_dock(40, 20, &view);
        assert!(margin_hits.usage_hud_rect.is_some());
        let margin_hud = margin_rows[17..20].join("\n");
        assert!(margin_hud.contains("Gemini"));
        assert!(margin_hud.contains("Claude"));
        assert!(margin_hud.contains("#1 working"));

        view.right_dock_mode = RightDockMode::History;
        let (hist_rows, hist_hits) = draw_dock(40, 20, &view);
        assert!(hist_hits.usage_hud_rect.is_some());
        let hist_hud = hist_rows[17..20].join("\n");
        assert!(hist_hud.contains("Gemini"));
        assert!(hist_hud.contains("Claude"));
    }

    #[test]
    fn fullscreen_btw_hides_bottom_usage_hud_and_handles_multiline_and_compact_height() {
        let th = test_theme();
        let modal = AppModal::None;
        let (replica, mut view) = seed_replica_with_quota_and_working_session();
        view.fullscreen_btw = true;

        let draw_full = |width: u16, height: u16, v: &ClientViewState| -> (Vec<String>, UiHitMap) {
            let mut hit_map = UiHitMap::default();
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|frame| {
                let out = crate::ui::render(frame, &replica, v, &modal, &th, 15_000);
                hit_map = out.hit_map;
            })
            .unwrap();
            (buffer_rows(&term), hit_map)
        };

        let (rows, hits) = draw_full(80, 20, &view);
        println!("=== FULLSCREEN BTW (80x20) ===");
        for (i, r) in rows.iter().enumerate() {
            println!("{i:02}: |{r}|");
        }
        assert!(hits.usage_hud_rect.is_none());
        assert!(
            rows[19].contains("/btw › Ask /btw"),
            "expected fullscreen composer on last row, got {:?}",
            rows[19]
        );
        assert!(
            is_rule_line(&rows[18]),
            "expected rule above composer, got {:?}",
            rows[18]
        );
        let full_text = rows.join("\n");
        assert!(!full_text.contains("Gemini"));
        assert!(!full_text.contains("Claude"));
        assert!(!full_text.contains("#1 working"));

        view.btw_editor.set_text("line 1\nline 2");
        let (ml_rows, ml_hits) = draw_full(80, 20, &view);
        assert!(ml_hits.usage_hud_rect.is_none());
        assert!(
            is_rule_line(&ml_rows[17]),
            "expected rule above 2-line composer, got {:?}",
            ml_rows[17]
        );
        assert!(ml_rows[18].contains("line 1"), "got {:?}", ml_rows[18]);
        assert!(ml_rows[19].contains("line 2"), "got {:?}", ml_rows[19]);

        view.btw_editor.set_text("");
        let mut compact_hits = UiHitMap::default();
        let mut compact_term = Terminal::new(TestBackend::new(40, 5)).unwrap();
        compact_term
            .draw(|frame| {
                let _ = render_fullscreen_btw(
                    frame,
                    frame.area(),
                    &replica,
                    &view,
                    &modal,
                    &th,
                    15_000,
                    &mut compact_hits,
                );
            })
            .unwrap();
        let compact_rows = buffer_rows(&compact_term);
        assert!(compact_hits.usage_hud_rect.is_none());
        assert!(
            compact_rows[0].contains("/BTW FULLSCREEN"),
            "got {:?}",
            compact_rows[0]
        );
        assert!(compact_rows[4].contains("/btw ›"), "got {:?}", compact_rows[4]);
    }

    #[test]
    fn margin_overview_and_peek_render_poteto_mode_and_omit_when_off() {
        let th = test_theme();
        let plain_lines = |lines: &[Line]| -> Vec<String> {
            lines.iter().map(|l| line_plain_text(l)).collect()
        };

        // 1. Off: MODE row omitted cleanly.
        let m_off = MarginSummary {
            topic: Some("fix parser".into()),
            ask: Some("debug".into()),
            ..Default::default()
        };
        let off_txt = plain_lines(&build_margin_summary_lines(
            Some(&m_off),
            MarginRenderOpts {
                inner_width: 40,
                plan_cap: None,
                in_modal: false,
                session_title: Some("Fix"),
                poteto_mode: false,
                workspace: None,
            },
            Vec::new(),
            None,
            &th,
        ));
        assert!(!off_txt.iter().any(|l| l.contains("MODE")));

        // 2. Session mode with playbook renders MODE poteto · bug-fix.
        let m_sess = MarginSummary {
            pstack_mode: Some("session".into()),
            pstack_playbook: Some("bug-fix".into()),
            ..m_off.clone()
        };
        let sess_lines = build_margin_summary_lines(
            Some(&m_sess),
            MarginRenderOpts {
                inner_width: 40,
                plan_cap: None,
                in_modal: true,
                session_title: Some("Fix"),
                poteto_mode: true,
                workspace: None,
            },
            Vec::new(),
            None,
            &th,
        );
        let sess_txt = plain_lines(&sess_lines);
        assert!(sess_txt.iter().any(|l| l.contains("MODE") && l.contains("poteto · bug-fix")));

        // Modal surface background preserved on MODE row cells.
        let mut term = Terminal::new(TestBackend::new(40, 10)).unwrap();
        term.draw(|f| {
            f.render_widget(
                Paragraph::new(sess_lines.clone()).style(th.modal_style()),
                Rect::new(0, 0, 40, 10),
            );
        })
        .unwrap();
        let mode_row_idx = sess_txt.iter().position(|l| l.contains("MODE")).unwrap() as u16;
        let expected_bg = th.modal_style().bg.unwrap();
        assert_eq!(term.backend().buffer()[(10, mode_row_idx)].bg, expected_bg);

        // 3. One-shot mode shows (1-shot).
        let m_one = MarginSummary {
            pstack_mode: Some("one-shot".into()),
            pstack_playbook: Some("refactoring".into()),
            ..m_off
        };
        let one_txt = plain_lines(&build_margin_summary_lines(
            Some(&m_one),
            MarginRenderOpts {
                inner_width: 44,
                plan_cap: None,
                in_modal: false,
                session_title: Some("Fix"),
                poteto_mode: false,
                workspace: None,
            },
            Vec::new(),
            None,
            &th,
        ));
        assert!(
            one_txt
                .iter()
                .any(|l| l.contains("MODE") && l.contains("poteto (1-shot) · refactoring"))
        );

        // 4. Draft tab displays MODE poteto only when enabled.
        let replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/tmp/repo".into(), None);
        view.open_draft_chat(
            crate::state::view::DraftSession {
                cwd: "/tmp/repo".into(),
                auto_worktree_slug: None,
                model_id: None,
                desired_effort: None,
                mode: agy_protocol::session::PermissionMode::Default,
                poteto_mode: false,
                home_guard_approved: false,
                submission_id: None,
            },
            false,
        );
        let render_draft = |v: &ClientViewState| -> String {
            let mut hit_map = UiHitMap::default();
            let mut t = Terminal::new(TestBackend::new(36, 8)).unwrap();
            t.draw(|f| {
                let _ = render_margin_body(
                    f,
                    Rect::new(0, 0, 36, 8),
                    &replica,
                    v,
                    &AppModal::None,
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();
            (0..8)
                .map(|y| {
                    (0..36)
                        .map(|x| t.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(!render_draft(&view).contains("MODE"));
        view.draft_mut().unwrap().poteto_mode = true;
        assert!(render_draft(&view).contains("poteto"));
    }

    #[test]
    fn overview_workspace_rows_normal_dot_wt_and_remote_no_disk_stat() {
        use agy_protocol::session::{GitSummary, LifecycleState, SessionId, SessionPhase, SessionSummaryLite};
        use std::fs;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        let th = test_theme();
        let home = PathBuf::from("/home/u");
        let draw_full = |w: u16, h: u16, rep: &ReplicaStore, v: &ClientViewState| -> String {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| {
                let _ = crate::ui::render(f, rep, v, &AppModal::None, &th, 1_000);
            })
            .unwrap();
            buffer_rows(&t).join("\n")
        };

        let mut replica = ReplicaStore::default();
        let s_norm = SessionSummaryLite {
            id: SessionId::from("s-norm"),
            title: "Normal".into(),
            cwd: "/home/u/Projects/app".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(1),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 1,
            touched: true,
            ..Default::default()
        };
        replica.sessions.insert(s_norm.id.clone(), s_norm.clone());
        let mut view = ClientViewState::new("/home/u/Projects/app".into(), Some(home.clone()));
        view.viewed_chat = crate::state::view::ViewedChat::Session(s_norm.id.clone());
        view.show_right_dock = true;
        view.right_dock_mode = RightDockMode::Margin;

        let norm_screen = draw_full(120, 24, &replica, &view);
        assert!(norm_screen.contains("PROJ  ~/Projects/app"));
        assert!(!norm_screen.contains("WT    "));

        let s_wt = SessionSummaryLite {
            id: SessionId::from("s-wt"),
            title: "Dot WT".into(),
            cwd: "/home/u/Projects/repo/.worktrees/feat-a".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(2),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 1,
            touched: true,
            ..Default::default()
        };
        replica.sessions.insert(s_wt.id.clone(), s_wt.clone());
        view.viewed_chat = crate::state::view::ViewedChat::Session(s_wt.id.clone());
        let wt_screen = draw_full(120, 24, &replica, &view);
        assert!(wt_screen.contains("PROJ  ~/Projects/repo"));
        assert!(wt_screen.contains("WT    ⎇ feat-a"));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_root = std::env::temp_dir().join(format!("agy-remote-nostat-{}-{nanos}", std::process::id()));
        let real_repo = tmp_root.join("real-repo");
        let ext_wt = tmp_root.join("ext-linked-wt");
        let wt_git = real_repo.join(".git/worktrees/ext-linked-wt");
        fs::create_dir_all(&ext_wt).unwrap();
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(ext_wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(wt_git.join("gitdir"), format!("{}\n", ext_wt.join(".git").display())).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/feat/local-only\n").unwrap();

        let s_remote_empty_git = SessionSummaryLite {
            id: SessionId::from("s-rem-empty"),
            title: "Remote Empty Git".into(),
            cwd: ext_wt.display().to_string(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(3),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 1,
            touched: true,
            git: GitSummary::default(),
            ..Default::default()
        };
        let mut r_rep = ReplicaStore::default();
        r_rep.sessions.insert(s_remote_empty_git.id.clone(), s_remote_empty_git.clone());
        let mut r_view = ClientViewState::new(ext_wt.display().to_string(), Some(tmp_root.clone()));
        r_view.is_remote = true;
        r_view.show_right_dock = true;
        r_view.right_dock_mode = RightDockMode::Margin;
        r_view.viewed_chat = crate::state::view::ViewedChat::Session(s_remote_empty_git.id.clone());
        let rem_empty_screen = draw_full(120, 24, &r_rep, &r_view);
        assert!(rem_empty_screen.contains("PROJ  ~/ext-linked-wt"));
        assert!(!rem_empty_screen.contains("WT    ⎇ ext-linked-wt"));
        let _ = fs::remove_dir_all(&tmp_root);

        let s_remote = SessionSummaryLite {
            id: SessionId::from("s-remote"),
            title: "Remote WT".into(),
            cwd: "/nonexistent/remote-worktrees/repo-rem".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(4),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 0,
            touched: false,
            git: GitSummary {
                primary_repo_path: Some("/remote-home/u/repo".into()),
                worktree_name: Some("rem-slug".into()),
                is_auto_worktree: true,
                ..Default::default()
            },
            ..Default::default()
        };
        r_rep.sessions.insert(s_remote.id.clone(), s_remote.clone());
        r_view.home_dir = Some(PathBuf::from("/remote-home/u"));
        r_view.viewed_chat = crate::state::view::ViewedChat::Session(s_remote.id.clone());
        let rem_screen = draw_full(120, 24, &r_rep, &r_view);
        assert!(rem_screen.contains("new chat"));
        assert!(rem_screen.contains("PROJ  ~/repo"));
        assert!(rem_screen.contains("WT    ⎇ rem-slug"));
    }

    #[test]
    fn overview_narrow_proj_truncation_and_tiny_wt_width() {
        use agy_protocol::session::{LifecycleState, PlanStep, SessionDetailEnvelope, SessionId, SessionPhase, SessionSummaryLite};
        use std::path::PathBuf;

        let th = test_theme();
        let home = PathBuf::from("/home/u");
        let long_proj = "/home/u/very/deep/nested/workspace/my-project-name";
        let s_long = SessionSummaryLite {
            id: SessionId::from("s-long"),
            title: "Long".into(),
            cwd: long_proj.into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(1),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 1,
            touched: true,
            ..Default::default()
        };
        let mut long_rep = ReplicaStore::default();
        long_rep.sessions.insert(s_long.id.clone(), s_long.clone());
        long_rep.active_detail = Some(SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 1,
            summary: s_long.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary {
                topic: Some("refactor".into()),
                ask: Some("trim path".into()),
                steps: vec![PlanStep {
                    text: "Check plan fits".into(),
                    status: "active".into(),
                }],
                ..Default::default()
            },
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        });
        let mut long_view = ClientViewState::new(long_proj.into(), Some(home));
        long_view.viewed_chat = crate::state::view::ViewedChat::Session(s_long.id.clone());
        let mut hit_map = UiHitMap::default();
        let mut narrow_term = Terminal::new(TestBackend::new(32, 18)).unwrap();
        narrow_term
            .draw(|f| {
                let _ = render_margin_body(
                    f,
                    Rect::new(0, 0, 32, 18),
                    &long_rep,
                    &long_view,
                    &AppModal::None,
                    &th,
                    &mut hit_map,
                );
            })
            .unwrap();
        let narrow_rows = buffer_rows(&narrow_term);
        let proj_rows: Vec<&String> = narrow_rows.iter().filter(|l| l.starts_with("PROJ")).collect();
        assert_eq!(proj_rows.len(), 1);
        assert!(proj_rows[0].contains('…') && proj_rows[0].contains("my-project-name"));
        assert!(narrow_rows.iter().any(|l| l.contains("Check plan fits")));

        let tiny_ws = WorkspaceDisplayInfo {
            project_path: Some("~/very-long-repo".into()),
            worktree: Some("feat-tiny".into()),
            is_home: false,
            is_new_chat: false,
        };
        let tiny_rows = build_canvas_workspace_rows(&tiny_ws, 7, &th);
        for row in &tiny_rows {
            assert!(line_plain_text(row).width() <= 7);
        }
        let wt_line = line_plain_text(&tiny_rows[1]);
        assert!(!wt_line.contains('⎇'));
    }

    #[test]
    fn overview_draft_and_hidden_fallback() {
        use agy_protocol::session::PermissionMode;
        use std::path::PathBuf;

        let th = test_theme();
        let home = PathBuf::from("/home/u");
        let empty_rep = ReplicaStore::default();
        let mut d_view = ClientViewState::new("/home/u".into(), Some(home.clone()));
        d_view.show_right_dock = true;
        d_view.right_dock_mode = RightDockMode::Margin;

        let draw_full = |w: u16, h: u16, v: &ClientViewState| -> String {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| {
                let _ = crate::ui::render(f, &empty_rep, v, &AppModal::None, &th, 1_000);
            })
            .unwrap();
            buffer_rows(&t).join("\n")
        };

        assert!(draw_full(120, 24, &d_view).contains("Working in ~"));

        let open_draft = |v: &mut ClientViewState, cwd: &str, slug: Option<&str>| {
            v.open_draft_chat(
                crate::state::view::DraftSession {
                    cwd: cwd.into(),
                    auto_worktree_slug: slug.map(str::to_string),
                    model_id: None,
                    desired_effort: None,
                    mode: PermissionMode::Default,
                    poteto_mode: false,
                    home_guard_approved: false,
                    submission_id: None,
                },
                false,
            );
        };

        open_draft(&mut d_view, "/home/u/repo", None);
        let d_plain = draw_full(120, 24, &d_view);
        assert!(d_plain.contains("SESS  new chat"));
        assert!(d_plain.contains("PROJ  ~/repo"));
        assert!(!d_plain.contains("New chat ·"));

        open_draft(&mut d_view, "/home/u/repo", Some("feat-new"));
        let d_slug = draw_full(120, 24, &d_view);
        assert!(d_slug.contains("SESS  new chat"));
        assert!(d_slug.contains("PROJ  ~/repo"));
        assert!(d_slug.contains("WT    ⎇ feat-new"));
        assert!(!d_slug.contains("New chat ·"));

        open_draft(&mut d_view, "/home/u/repo/.worktrees/in-wt", None);
        let d_in_wt = draw_full(120, 24, &d_view);
        assert!(d_in_wt.contains("PROJ  ~/repo"));
        assert!(d_in_wt.contains("WT    ⎇ in-wt"));

        open_draft(&mut d_view, "/home/u", None);
        let d_home = draw_full(120, 24, &d_view);
        assert!(d_home.contains("SESS  new chat"));
        assert!(d_home.contains("~ (no project rules)"));
        assert!(!d_home.contains("Working in ~"));

        open_draft(&mut d_view, "/home/u/repo", Some("feat-new"));
        assert!(draw_full(120, 7, &d_view).contains("New chat · ~/repo  ⎇ feat-new"));

        d_view.show_right_dock = false;
        assert!(draw_full(120, 24, &d_view).contains("New chat · ~/repo  ⎇ feat-new"));

        d_view.show_right_dock = true;
        d_view.right_dock_mode = RightDockMode::History;
        assert!(draw_full(120, 24, &d_view).contains("New chat · ~/repo  ⎇ feat-new"));

        d_view.right_dock_mode = RightDockMode::Btw;
        assert!(draw_full(120, 24, &d_view).contains("New chat · ~/repo  ⎇ feat-new"));

        d_view.right_dock_mode = RightDockMode::Margin;
        assert!(draw_full(76, 24, &d_view).contains("New chat · ~/repo  ⎇ feat-new"));

        open_draft(&mut d_view, "/home/u", None);
        d_view.show_right_dock = false;
        assert!(draw_full(120, 24, &d_view).contains("Working in ~"));
    }

    #[test]
    fn board_margin_peek_renders_workspace_with_modal_bg() {
        use agy_protocol::session::{GitSummary, LifecycleState, SessionId, SessionPhase, SessionSummaryLite};
        use std::path::PathBuf;

        let th = test_theme();
        let s = SessionSummaryLite {
            id: SessionId::from("s-peek"),
            title: "Peek".into(),
            cwd: "/home/u/repo/.worktrees/feat-modal".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(1),
                parked: false,
            },
            phase: SessionPhase::Idle,
            message_count: 1,
            touched: true,
            git: GitSummary {
                primary_repo_path: Some("/home/u/repo".into()),
                worktree_name: Some("feat-modal".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut replica = ReplicaStore::default();
        replica.sessions.insert(s.id.clone(), s.clone());
        replica.margin_cache.insert(
            s.id.clone(),
            (
                1,
                MarginSummary {
                    topic: Some("peek".into()),
                    ask: Some("check bg".into()),
                    ..Default::default()
                },
            ),
        );
        let mut view = ClientViewState::new("/home/u/repo".into(), Some(PathBuf::from("/home/u")));
        view.is_remote = true;
        view.fullscreen_board = true;
        view.board_margin_peek_open = true;
        view.board_cursor_id = Some(s.id.clone());

        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        term.draw(|f| {
            let _ = crate::ui::render(f, &replica, &view, &AppModal::None, &th, 1_000);
        })
        .unwrap();
        let rows = buffer_rows(&term);
        let expected_bg = th.modal_style().bg.unwrap();
        let buf = term.backend().buffer();
        for needle in ["PROJ  ~/repo", "WT    ⎇ feat-modal"] {
            let y = rows.iter().position(|r| r.contains(needle)).unwrap() as u16;
            let row_start = rows[y as usize].find(needle).unwrap();
            let col_x = rows[y as usize][..row_start].width() as u16;
            assert_eq!(buf[(col_x, y)].bg, expected_bg);
            assert_eq!(buf[(col_x + 6, y)].bg, expected_bg);
        }
    }
}
