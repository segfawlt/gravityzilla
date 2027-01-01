use std::collections::HashSet;
use std::path::Path;

use agy_protocol::session::{SessionId, SessionPhase, SessionSummaryLite};
use agy_protocol::triage::{BoardColumn, BoardDisposition, TriageAlert};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::markdown::pad_line_full_width;
use crate::queries::sessions::{
    BOARD_MAIN_COLUMNS, BoardConnector, BoardHierarchy, BoardRepoSection, build_board_hierarchy,
};
use crate::state::replica::ReplicaStore;
use crate::state::view::{BoardViewMode, ClientViewState, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::{
    MarginRenderOpts, build_margin_summary_lines, meaningful_session_title,
};
use crate::ui::{
    active_work_elapsed_ms, format_duration_ms, format_elapsed, line_plain_text,
    render_modal_divider, render_rounded_modal_frame,
    trunc_to_width, truncate_chars, wrap_display_width,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::dms_theme::ThemeMode;

const INTER_COL_GAP: u16 = 2;
const SLIM_COL_WIDTH: u16 = 12;
const CARD_HEIGHT: u16 = 3;
const SUBROW_STRIDE: u16 = 4; // 3 card lines + 1 spacer line

struct BoardRenderCtx<'a> {
    replica: &'a ReplicaStore,
    view: &'a ClientViewState,
    visual_ids: &'a HashSet<SessionId>,
    th: &'a ThemeStyles,
    now_ms: u64,
}

fn worktree_slug(s: &SessionSummaryLite) -> String {
    let base = Path::new(&s.cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            if !s.repo_group.trim().is_empty() {
                s.repo_group.trim()
            } else {
                s.id.as_str()
            }
        });
    strip_ansi_and_controls(base)
}

fn col_full_label(col: BoardColumn) -> &'static str {
    match col {
        BoardColumn::NeedsDecision => "NEEDS DECISION",
        BoardColumn::Running => "RUNNING",
        BoardColumn::Waiting => "WAITING",
        BoardColumn::Later => "LATER",
        BoardColumn::Done => "DONE",
        BoardColumn::Parked => "PARKED",
    }
}

fn col_slim_label(col: BoardColumn) -> &'static str {
    match col {
        BoardColumn::NeedsDecision => "NEED",
        BoardColumn::Running => "RUN",
        BoardColumn::Waiting => "WAIT",
        BoardColumn::Later => "LATR",
        BoardColumn::Done => "DONE",
        BoardColumn::Parked => "PARK",
    }
}

fn col_ltree_tag(col: BoardColumn) -> &'static str {
    match col {
        BoardColumn::NeedsDecision => "[NEEDS]  ",
        BoardColumn::Running => "[RUNNING]",
        BoardColumn::Waiting => "[WAITING]",
        BoardColumn::Later => "[LATER]  ",
        BoardColumn::Done => "[DONE]   ",
        BoardColumn::Parked => "[PARKED] ",
    }
}

fn board_card_title(s: &SessionSummaryLite) -> String {
    let cleaned = strip_ansi_and_controls(&s.title);
    if let Some(t) = meaningful_session_title(&cleaned) {
        return t.to_string();
    }
    if let Some(g) = s
        .margin_preview
        .goal
        .as_deref()
        .map(strip_ansi_and_controls)
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
    {
        return g;
    }
    cleaned
}

fn restore_heavy_badge_style(line: &mut Line<'static>, base_style: Style, th: &ThemeStyles) {
    let badge_st = heavy_badge_style(base_style, th);
    for span in &mut line.spans {
        if span.content.as_ref() == "[1ST]" {
            span.style = badge_st;
        }
    }
}

fn restore_span_styles(line: &mut Line<'static>, targets: &[(String, Style)]) {
    for span in &mut line.spans {
        for (needle, st) in targets {
            if span.content.as_ref() == needle.as_str() {
                span.style = *st;
                break;
            }
        }
    }
}

fn card_is_urgent(s: &SessionSummaryLite) -> bool {
    s.has_pending_prompt
        || s.phase == SessionPhase::WaitingInput
        || s.phase == SessionPhase::Failed
        || matches!(s.triage.alert, Some(TriageAlert::BlockerFailed { .. }))
}

fn focus_body_bg(th: &ThemeStyles) -> Color {
    let w = if th.palette.mode == ThemeMode::Dark {
        0.16
    } else {
        0.14
    };
    to_ratatui_color(th.palette.modal_bg.mix(th.palette.accent_primary, w))
}

fn visual_card_bg(th: &ThemeStyles) -> Color {
    to_ratatui_color(th.palette.modal_bg.mix(th.palette.accent_secondary, 0.12))
}

fn ribbon_contrast_fg(th: &ThemeStyles) -> Color {
    let accent_l = th.palette.accent_primary.luminance();
    let canvas_diff = (th.palette.canvas_bg.luminance() - accent_l).abs();
    let text_diff = (th.palette.text_primary.luminance() - accent_l).abs();
    let (best_rgb, best_diff) = if canvas_diff >= text_diff {
        (th.palette.canvas_bg, canvas_diff)
    } else {
        (th.palette.text_primary, text_diff)
    };
    if best_diff >= 80.0 {
        to_ratatui_color(best_rgb)
    } else if accent_l >= 128.0 {
        Color::Rgb(12, 14, 18)
    } else {
        Color::Rgb(248, 250, 252)
    }
}

fn ribbon_style(th: &ThemeStyles) -> Style {
    if th.palette.no_bg {
        th.selected_style()
    } else {
        Style::default()
            .bg(th.tone_color(SemanticTone::AccentPrimary))
            .fg(ribbon_contrast_fg(th))
            .add_modifier(Modifier::BOLD)
    }
}

fn inset_pill_style(fg: Color, th: &ThemeStyles) -> Style {
    if th.palette.no_bg {
        th.selected_style().fg(fg)
    } else {
        Style::default()
            .fg(fg)
            .bg(to_ratatui_color(th.palette.canvas_bg))
            .add_modifier(Modifier::BOLD)
    }
}

fn cursor_board_column(hier: &BoardHierarchy, cursor_id: Option<&SessionId>) -> Option<BoardColumn> {
    let cid = cursor_id?;
    for repo in &hier.repos {
        if repo.folded {
            continue;
        }
        for sr in &repo.subrows {
            for (ci, cell) in sr.cells.iter().enumerate() {
                if cell.as_ref() == Some(cid) {
                    return BOARD_MAIN_COLUMNS.get(ci).copied();
                }
            }
        }
    }
    if hier.effective_show_parked {
        for repo in &hier.repos {
            if repo.folded {
                continue;
            }
            if repo.parked_cards.iter().any(|pid| pid == cid) {
                return Some(BoardColumn::Later);
            }
        }
    }
    None
}

fn heavy_badge_style(base_style: Style, th: &ThemeStyles) -> Style {
    let mut st = base_style
        .fg(th.tone_color(SemanticTone::WarningAmber))
        .add_modifier(Modifier::BOLD);
    if !th.palette.no_bg {
        st = st.bg(to_ratatui_color(th.palette.tint_warning_bg));
    }
    st
}

fn format_leader_hint(spec: &str) -> String {
    spec.split('+')
        .map(|part| {
            let mut chars = part.trim().chars();
            match chars.next() {
                Some(first) => {
                    let rest: String = chars.collect();
                    format!("{}{rest}", first.to_ascii_uppercase())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn col_accent_color(col: BoardColumn, th: &ThemeStyles) -> Color {
    match col {
        BoardColumn::NeedsDecision => th.tone_color(SemanticTone::WarningAmber),
        BoardColumn::Running => th.tone_color(SemanticTone::AccentPrimary),
        BoardColumn::Waiting => th.tone_color(SemanticTone::AccentSecondary),
        BoardColumn::Later => th.tone_color(SemanticTone::NeutralMuted),
        BoardColumn::Done => th.tone_color(SemanticTone::HealthyGreen),
        BoardColumn::Parked => th.tone_color(SemanticTone::NeutralMuted),
    }
}

fn card_phase_badge(
    s: &SessionSummaryLite,
    now_ms: u64,
    th: &ThemeStyles,
) -> (String, Style) {
    if s.has_pending_prompt || s.phase == SessionPhase::WaitingInput {
        return (
            "◆ input".to_string(),
            th.tone_style(SemanticTone::WarningAmber, true),
        );
    }
    if matches!(s.triage.alert, Some(TriageAlert::BlockerFailed { .. }))
        || s.phase == SessionPhase::Failed
    {
        return (
            "! failed".to_string(),
            th.tone_style(SemanticTone::CriticalRed, true),
        );
    }
    if s.phase == SessionPhase::Working || s.bg_tasks.iter().any(|t| t.running) {
        let spin = spinner_frame(now_ms);
        let elapsed = if s.started_work_at_ms.is_some() || s.accumulated_work_ms > 0 {
            format_duration_ms(active_work_elapsed_ms(s, now_ms))
        } else if s.updated_at_ms > 0 && now_ms >= s.updated_at_ms {
            format_elapsed(Some(s.updated_at_ms), now_ms)
        } else {
            "work".to_string()
        };
        return (
            format!("{spin} {elapsed}"),
            th.tone_style(SemanticTone::AccentPrimary, false),
        );
    }
    if s.phase == SessionPhase::Idle
        && let Some(resume_ms) = s.quota_resume_at_ms
    {
        let cd = crate::widgets::quota_fmt::format_quota_reset(Some(resume_ms), 0, now_ms, true);
        return (
            format!("◷ quota {cd}"),
            th.tone_style(SemanticTone::WarningAmber, true),
        );
    }
    if !s.triage.waiting_on.is_empty() {
        return (
            "… wait".to_string(),
            th.tone_style(SemanticTone::AccentSecondary, false),
        );
    }
    if s.triage.disposition == Some(BoardDisposition::Done) || s.unread_done {
        return (
            "✓ done".to_string(),
            th.tone_style(SemanticTone::HealthyGreen, false),
        );
    }
    if s.lifecycle.is_parked() {
        return (
            "⏸ parked".to_string(),
            th.tone_style(SemanticTone::NeutralMuted, false),
        );
    }
    ("· idle".to_string(), th.muted_style())
}

fn compute_visual_selected_ids(
    replica: &ReplicaStore,
    view: &ClientViewState,
    hier: &BoardHierarchy,
    is_ltree: bool,
) -> HashSet<SessionId> {
    let mut set = HashSet::new();
    if !view.board_visual.is_active() {
        return set;
    }
    let Some(cursor_id) = view.board_cursor_id.as_ref() else {
        return set;
    };
    let order = crate::queries::sessions::board_selection_order(
        replica,
        hier,
        is_ltree,
        Some(cursor_id),
    );
    if order.is_empty() {
        return set;
    }
    let Some(anchor_key) = view.board_visual.anchor_key() else {
        return set;
    };
    let Some(anchor_idx) = order.iter().position(|id| id.as_str() == anchor_key) else {
        return set;
    };
    let cur_idx = order.iter().position(|id| id == cursor_id).unwrap_or(0);
    let (lo, hi) = if anchor_idx <= cur_idx {
        (anchor_idx, cur_idx)
    } else {
        (cur_idx, anchor_idx)
    };
    for idx in lo..=hi {
        if let Some(id) = order.get(idx) {
            set.insert(id.clone());
        }
    }
    set
}

fn compute_column_rects(area: Rect, hier: &BoardHierarchy) -> [Rect; 5] {
    let is_slim_band = area.width < 150;
    let empties: [bool; 5] = [
        hier.counts[0] == 0,
        hier.counts[1] == 0,
        hier.counts[2] == 0,
        hier.counts[3] == 0 && (!hier.effective_show_parked || hier.parked_count == 0),
        hier.counts[4] == 0,
    ];
    let all_empty = empties.iter().all(|&e| e);
    let mut constraints = Vec::with_capacity(9);
    for (i, &is_empty) in empties.iter().enumerate() {
        if i > 0 {
            constraints.push(Constraint::Length(INTER_COL_GAP));
        }
        if is_slim_band && !all_empty && is_empty {
            constraints.push(Constraint::Length(SLIM_COL_WIDTH));
        } else {
            constraints.push(Constraint::Fill(1));
        }
    }
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(area);
    [chunks[0], chunks[2], chunks[4], chunks[6], chunks[8]]
}

fn render_top_chrome(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    hier: &BoardHierarchy,
    is_ltree: bool,
    th: &ThemeStyles,
) {
    let total_active: usize = hier.counts.iter().sum::<usize>() + hier.parked_count;
    let mode_pill = if is_ltree {
        "[No-Col: L-Tree]"
    } else {
        "[Paired Columns]"
    };
    let mut left_spans = vec![
        Span::styled(
            " SESSION BOARD ",
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_primary))
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if view.board_only {
        left_spans.push(Span::styled(
            "--board ",
            th.tone_style(SemanticTone::AccentSecondary, true),
        ));
    }
    left_spans.push(Span::styled(
        format!("{total_active} active · "),
        th.muted_style(),
    ));
    left_spans.push(Span::styled(mode_pill, th.muted_style()));

    if let Some(open_id) = view.viewed_session_id()
        && let Some(open_s) = replica.sessions.get(open_id)
    {
        left_spans.push(Span::styled(
            format!(" · @{}", worktree_slug(open_s)),
            th.tone_style(SemanticTone::HealthyGreen, false),
        ));
    }

    let right_txt = if view.board_filter_open || !view.board_filter_editor.text().is_empty() {
        format!("/filter: {}", view.board_filter_editor.text())
    } else {
        String::new()
    };
    let left_w: usize = left_spans.iter().map(|s| s.content.width()).sum();
    let total_w = area.width as usize;
    let avail_right = total_w.saturating_sub(left_w + 2);
    if !right_txt.is_empty() && avail_right > 4 {
        let right_cut = trunc_to_width(&right_txt, avail_right);
        let pad = total_w.saturating_sub(left_w + right_cut.width());
        left_spans.push(Span::raw(" ".repeat(pad)));
        let rstyle = if view.board_filter_open {
            th.selected_style()
        } else {
            th.muted_style()
        };
        left_spans.push(Span::styled(right_cut, rstyle));
    }
    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(th.canvas_style()),
        area,
    );
}

fn render_winged_column_headers(
    frame: &mut Frame,
    header_y: u16,
    col_rects: &[Rect; 5],
    hier: &BoardHierarchy,
    active_col: Option<BoardColumn>,
    th: &ThemeStyles,
) {
    let inactive_wing_style = th.rule_style(false);
    let mut active_style = th.tone_style(SemanticTone::AccentPrimary, true);
    if !th.palette.no_bg {
        active_style = active_style.bg(to_ratatui_color(th.palette.canvas_bg));
    }
    for (i, &col) in BOARD_MAIN_COLUMNS.iter().enumerate() {
        let r = col_rects[i];
        if r.width == 0 {
            continue;
        }
        let is_active = active_col == Some(col);
        let count = hier.counts[i];
        let w = r.width as usize;
        let (label, wing_ch, wing_style, title_style) = if is_active {
            let lbl = if w <= 16 {
                format!(" ❯ {} ({}) ", col_slim_label(col), count)
            } else {
                format!(" ❯ {} ({}) ", col_full_label(col), count)
            };
            (lbl, "━", active_style, active_style)
        } else {
            let lbl = if w <= 14 {
                format!(" {} ({}) ", col_slim_label(col), count)
            } else {
                format!(" {} ({}) ", col_full_label(col), count)
            };
            let tst = Style::default()
                .fg(col_accent_color(col, th))
                .add_modifier(Modifier::BOLD);
            (lbl, "─", inactive_wing_style, tst)
        };
        let label_cut = trunc_to_width(&label, w);
        let lw = label_cut.width();
        let rem = w.saturating_sub(lw);
        let left_wing = rem / 2;
        let right_wing = rem.saturating_sub(left_wing);
        let mut line_spans = Vec::with_capacity(3);
        if left_wing > 0 {
            line_spans.push(Span::styled(wing_ch.repeat(left_wing), wing_style));
        }
        line_spans.push(Span::styled(label_cut, title_style));
        if right_wing > 0 {
            line_spans.push(Span::styled(wing_ch.repeat(right_wing), wing_style));
        }
        frame.render_widget(
            Paragraph::new(Line::from(line_spans)).style(th.canvas_style()),
            Rect {
                x: r.x,
                y: header_y,
                width: r.width,
                height: 1,
            },
        );
    }
}

fn card_line_3_text(
    s: &SessionSummaryLite,
    col: BoardColumn,
    replica: &ReplicaStore,
) -> (String, Option<String>) {
    let mut parts = Vec::new();
    let mp = &s.margin_preview;
    if mp.steps_total > 0 {
        parts.push(format!("{} tasks", mp.steps_total));
    }
    let diag_str = if mp.diag_errors > 0 {
        Some(format!("diag:{}", mp.diag_errors))
    } else {
        None
    };
    let detail = if col == BoardColumn::Waiting {
        if let Some(first_blocker) = s.triage.waiting_on.iter().next() {
            let bslug = replica
                .sessions
                .get(first_blocker)
                .map(worktree_slug)
                .unwrap_or_else(|| strip_ansi_and_controls(first_blocker.as_str()));
            Some(format!("waits on @{bslug}"))
        } else {
            s.busy_step
                .as_deref()
                .map(strip_ansi_and_controls)
                .filter(|x| !x.trim().is_empty())
        }
    } else {
        s.busy_step
            .as_deref()
            .map(strip_ansi_and_controls)
            .filter(|x| !x.trim().is_empty())
            .or_else(|| {
                mp.outcome_label
                    .as_deref()
                    .map(strip_ansi_and_controls)
                    .filter(|x| !x.trim().is_empty())
            })
    };
    if let Some(d) = detail {
        parts.push(d);
    }
    (parts.join(" · "), diag_str)
}

fn render_board_card(
    frame: &mut Frame,
    rect: Rect,
    s: &SessionSummaryLite,
    col: BoardColumn,
    ctx: &BoardRenderCtx<'_>,
) {
    let BoardRenderCtx {
        replica,
        view,
        visual_ids,
        th,
        now_ms,
    } = *ctx;
    if rect.width < 4 || rect.height < 1 {
        return;
    }
    let is_cursor = view.board_cursor_id.as_ref() == Some(&s.id);
    let is_visual = visual_ids.contains(&s.id);
    let urgent = card_is_urgent(s);
    let w = rect.width as usize;
    let inner_w = if w >= 6 { w - 3 } else { w.saturating_sub(2) };
    let slug = format!("@{}", worktree_slug(s));
    let (badge_txt, badge_style) = card_phase_badge(s, now_ms, th);

    let (base_style, bar_ch, bar_fg) = if is_cursor {
        let st = if th.palette.no_bg {
            th.selected_style()
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.text_primary))
                .bg(focus_body_bg(th))
                .add_modifier(Modifier::BOLD)
        };
        (st, "▌", th.tone_color(SemanticTone::AccentPrimary))
    } else if is_visual {
        let st = if th.palette.no_bg {
            th.active_card_style().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.text_primary))
                .bg(visual_card_bg(th))
        };
        (st, "▌", th.tone_color(SemanticTone::AccentSecondary))
    } else {
        let bfg = if urgent {
            col_accent_color(col, th)
        } else {
            to_ratatui_color(th.palette.rule_fg)
        };
        (th.canvas_style(), "│", bfg)
    };

    let bar_style = if is_cursor || is_visual {
        base_style.fg(bar_fg).add_modifier(Modifier::BOLD)
    } else {
        base_style.fg(bar_fg)
    };
    let bar = Span::styled(bar_ch, bar_style);

    let l1 = if is_cursor {
        let l1_base = ribbon_style(th);
        let pill_heavy = !th.palette.no_bg && inner_w >= 14;
        let heavy_txt = if s.triage.heavy_next {
            if pill_heavy { " [1ST] " } else { "[1ST]" }
        } else {
            ""
        };
        let heavy_w = if s.triage.heavy_next {
            heavy_txt.width() + 1
        } else {
            0
        };
        let badge_pill_txt = format!(" {badge_txt} ");
        let use_badge_pill = !th.palette.no_bg && inner_w > badge_pill_txt.width() + 6;
        let badge_draw_txt = if use_badge_pill {
            badge_pill_txt.as_str()
        } else {
            badge_txt.as_str()
        };
        let badge_w = badge_draw_txt.width();
        let slug_budget = inner_w
            .saturating_sub(heavy_w + if inner_w > badge_w + 5 { badge_w + 1 } else { 0 });
        let slug_cut = truncate_chars(&slug, slug_budget);
        let used_left = slug_cut.width() + heavy_w;
        let mut l1_spans = vec![
            Span::styled("❯", l1_base),
            Span::styled(" ", l1_base),
            Span::styled(slug_cut, l1_base),
        ];
        let mut pill_restores: Vec<(String, Style)> = Vec::new();
        if s.triage.heavy_next {
            let h_st = inset_pill_style(th.tone_color(SemanticTone::WarningAmber), th);
            l1_spans.push(Span::styled(" ", l1_base));
            l1_spans.push(Span::styled(heavy_txt.to_string(), h_st));
            pill_restores.push((heavy_txt.to_string(), h_st));
        }
        if use_badge_pill && inner_w > used_left + badge_pill_txt.width() {
            let gap = inner_w.saturating_sub(used_left + badge_pill_txt.width());
            let b_fg = badge_style
                .fg
                .unwrap_or_else(|| to_ratatui_color(th.palette.text_primary));
            let b_st = inset_pill_style(b_fg, th);
            l1_spans.push(Span::styled(" ".repeat(gap), l1_base));
            l1_spans.push(Span::styled(badge_pill_txt.clone(), b_st));
            pill_restores.push((badge_pill_txt, b_st));
        } else if inner_w > used_left + badge_txt.width() {
            let gap = inner_w.saturating_sub(used_left + badge_txt.width());
            l1_spans.push(Span::styled(" ".repeat(gap), l1_base));
            l1_spans.push(Span::styled(badge_txt, l1_base));
        }
        let (mut padded, _) =
            pad_line_full_width(Line::from(l1_spans), w, l1_base, th.palette.no_bg, true);
        if !pill_restores.is_empty() {
            restore_span_styles(&mut padded, &pill_restores);
        }
        padded
    } else {
        // Line 1: bar @worktree [1ST]   phase_badge
        let heavy_txt = if s.triage.heavy_next { " [1ST]" } else { "" };
        let heavy_w = heavy_txt.width();
        let badge_w = badge_txt.width();
        let slug_budget = inner_w
            .saturating_sub(heavy_w + if inner_w > badge_w + 5 { badge_w + 1 } else { 0 });
        let slug_cut = truncate_chars(&slug, slug_budget);
        let used_left = slug_cut.width() + heavy_w;
        let slug_style = if is_visual || urgent {
            base_style.add_modifier(Modifier::BOLD)
        } else {
            base_style.fg(to_ratatui_color(th.palette.text_muted))
        };
        let mut l1_spans = vec![
            bar.clone(),
            Span::styled(" ", base_style),
            Span::styled(slug_cut, slug_style),
        ];
        if s.triage.heavy_next {
            l1_spans.push(Span::styled(" ", base_style));
            l1_spans.push(Span::styled("[1ST]", heavy_badge_style(base_style, th)));
        }
        if inner_w > used_left + badge_w {
            let gap = inner_w.saturating_sub(used_left + badge_w);
            l1_spans.push(Span::styled(" ".repeat(gap), base_style));
            let bs = if let Some(bg) = base_style.bg {
                badge_style.bg(bg)
            } else {
                badge_style
            };
            l1_spans.push(Span::styled(badge_txt, bs));
        }
        let (mut padded, _) =
            pad_line_full_width(Line::from(l1_spans), w, base_style, th.palette.no_bg, true);
        if s.triage.heavy_next {
            restore_heavy_badge_style(&mut padded, base_style, th);
        }
        padded
    };

    let goal_clean = truncate_chars(&board_card_title(s), inner_w);
    let l2_style = if is_cursor || is_visual {
        base_style
    } else {
        base_style.fg(to_ratatui_color(th.palette.text_muted))
    };
    let l2_raw = Line::from(vec![
        bar.clone(),
        Span::styled(" ", base_style),
        Span::styled(goal_clean, l2_style),
    ]);
    let (l2, _) = pad_line_full_width(l2_raw, w, base_style, th.palette.no_bg, true);

    // Line 3: "{steps_total} tasks" + optional diag:{N} + live detail
    let (l3_main, diag_opt) = card_line_3_text(s, col, replica);
    let mut l3_spans = vec![bar, Span::styled(" ", base_style)];
    let mut rem = inner_w;
    if let Some(diag) = diag_opt {
        let d_cut = trunc_to_width(&diag, rem);
        rem = rem.saturating_sub(d_cut.width());
        let ds = base_style
            .fg(th.tone_color(SemanticTone::CriticalRed))
            .add_modifier(Modifier::BOLD);
        l3_spans.push(Span::styled(d_cut, ds));
        if !l3_main.is_empty() && rem > 3 {
            let sep_st = if is_cursor {
                base_style
            } else {
                base_style.fg(to_ratatui_color(th.palette.text_muted))
            };
            l3_spans.push(Span::styled(" · ", sep_st));
            rem = rem.saturating_sub(3);
        }
    }
    if !l3_main.is_empty() && rem > 0 {
        let m_cut = truncate_chars(&l3_main, rem);
        let ms = if is_cursor {
            base_style
        } else if is_visual {
            base_style.fg(to_ratatui_color(th.palette.text_muted))
        } else {
            base_style
                .fg(to_ratatui_color(th.palette.text_faint))
                .add_modifier(Modifier::DIM)
        };
        l3_spans.push(Span::styled(m_cut, ms));
    }
    let (l3, _) = pad_line_full_width(Line::from(l3_spans), w, base_style, th.palette.no_bg, true);

    let mut lines = Vec::with_capacity(rect.height as usize);
    lines.push(l1);
    if rect.height >= 2 {
        lines.push(l2);
    }
    if rect.height >= 3 {
        lines.push(l3);
    }
    frame.render_widget(Paragraph::new(lines).style(base_style), rect);
}

fn cell_is_free(x: u16, y: u16, bounds: Rect, card_rects: &[Rect]) -> bool {
    if x < bounds.x
        || x >= bounds.x.saturating_add(bounds.width)
        || y < bounds.y
        || y >= bounds.y.saturating_add(bounds.height)
    {
        return false;
    }
    !card_rects
        .iter()
        .any(|r| x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height))
}

fn stamp_symbol(buf: &mut Buffer, x: u16, y: u16, sym: &str, style: Style) {
    if x < buf.area.width && y < buf.area.height {
        let cell = &mut buf[(x, y)];
        cell.set_symbol(sym);
        cell.set_style(style);
    }
}

fn stamp_repo_connectors(
    frame: &mut Frame,
    body_area: Rect,
    col_rects: &[Rect; 5],
    repo: &BoardRepoSection,
    repo_first_subrow_y: i32,
    card_rects: &[Rect],
    th: &ThemeStyles,
) {
    let arrow_style = th.tone_style(SemanticTone::AccentSecondary, false);
    let buf = frame.buffer_mut();
    for conn in &repo.connectors {
        match *conn {
            BoardConnector::Horizontal {
                from_col,
                to_col,
                subrow,
            } => {
                if from_col >= 5 || to_col >= 5 || from_col >= to_col {
                    continue;
                }
                let mid_y_i = repo_first_subrow_y + (subrow as i32) * i32::from(SUBROW_STRIDE) + 1;
                if mid_y_i < i32::from(body_area.top()) || mid_y_i >= i32::from(body_area.bottom())
                {
                    continue;
                }
                let mid_y = mid_y_i as u16;
                let x_start = col_rects[from_col].right();
                let x_end = col_rects[to_col].left();
                if x_end <= x_start {
                    continue;
                }
                let tip_x = x_end.saturating_sub(1);
                for x in x_start..tip_x {
                    if cell_is_free(x, mid_y, body_area, card_rects) {
                        stamp_symbol(buf, x, mid_y, "─", arrow_style);
                    }
                }
                if cell_is_free(tip_x, mid_y, body_area, card_rects) {
                    stamp_symbol(buf, tip_x, mid_y, "▸", arrow_style);
                }
            }
            BoardConnector::BranchDown {
                from_subrow,
                to_subrow,
                to_col,
            } => {
                if to_col >= 5 {
                    continue;
                }
                let from_y_i =
                    repo_first_subrow_y + (from_subrow as i32) * i32::from(SUBROW_STRIDE) + 1;
                let to_y_i =
                    repo_first_subrow_y + (to_subrow as i32) * i32::from(SUBROW_STRIDE) + 1;
                let tip_x = col_rects[to_col].left().saturating_sub(1);
                let gutter_x = col_rects[to_col].left().saturating_sub(2);
                if to_y_i > from_y_i {
                    for y_i in (from_y_i + 1)..to_y_i {
                        if y_i >= i32::from(body_area.top()) && y_i < i32::from(body_area.bottom())
                        {
                            let y = y_i as u16;
                            if cell_is_free(gutter_x, y, body_area, card_rects) {
                                stamp_symbol(buf, gutter_x, y, "│", arrow_style);
                            }
                        }
                    }
                    if to_y_i >= i32::from(body_area.top())
                        && to_y_i < i32::from(body_area.bottom())
                    {
                        let ty = to_y_i as u16;
                        if gutter_x < tip_x && cell_is_free(gutter_x, ty, body_area, card_rects) {
                            stamp_symbol(buf, gutter_x, ty, "╰", arrow_style);
                        }
                        if cell_is_free(tip_x, ty, body_area, card_rects) {
                            stamp_symbol(buf, tip_x, ty, "▸", arrow_style);
                        }
                    }
                } else if to_y_i >= i32::from(body_area.top())
                    && to_y_i < i32::from(body_area.bottom())
                {
                    let ty = to_y_i as u16;
                    if cell_is_free(tip_x, ty, body_area, card_rects) {
                        stamp_symbol(buf, tip_x, ty, "▸", arrow_style);
                    }
                }
            }
        }
    }
}

fn find_cursor_virtual_y_paired(
    hier: &BoardHierarchy,
    cursor_id: Option<&SessionId>,
) -> Option<(u16, u16)> {
    let cid = cursor_id?;
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(1); // repo header
        if !repo.folded {
            for sr in &repo.subrows {
                if sr.cells.iter().any(|c| c.as_ref() == Some(cid)) {
                    return Some((y, CARD_HEIGHT));
                }
                y = y.saturating_add(SUBROW_STRIDE);
            }
        }
    }
    if hier.parked_count > 0 && hier.effective_show_parked {
        y = y.saturating_add(1); // parked drawer toggle header
        for repo in &hier.repos {
            if repo.folded {
                continue;
            }
            for pid in &repo.parked_cards {
                if pid == cid {
                    return Some((y, CARD_HEIGHT));
                }
                y = y.saturating_add(SUBROW_STRIDE);
            }
        }
    }
    None
}

fn find_cursor_virtual_y_ltree(
    hier: &BoardHierarchy,
    cursor_id: Option<&SessionId>,
) -> Option<(u16, u16)> {
    let cid = cursor_id?;
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(1);
        if !repo.folded {
            for node in &repo.ltree_nodes {
                if &node.session_id == cid {
                    return Some((y, 1));
                }
                y = y.saturating_add(1);
            }
        }
    }
    None
}

fn effective_scroll_for_cursor(
    requested_scroll: u16,
    cursor_range: Option<(u16, u16)>,
    viewport_h: u16,
) -> u16 {
    let Some((top, h)) = cursor_range else {
        return requested_scroll;
    };
    let bottom = top.saturating_add(h);
    let mut scroll = requested_scroll;
    if top < scroll {
        scroll = top;
    } else if bottom > scroll.saturating_add(viewport_h) {
        scroll = bottom.saturating_sub(viewport_h);
    }
    scroll
}

fn paired_total_virtual_height(hier: &BoardHierarchy) -> u16 {
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(1);
        if !repo.folded {
            y = y.saturating_add((repo.subrows.len() as u16).saturating_mul(SUBROW_STRIDE));
        }
    }
    if hier.parked_count > 0 {
        y = y.saturating_add(1);
        if hier.effective_show_parked {
            for repo in &hier.repos {
                if !repo.folded {
                    y = y.saturating_add(
                        (repo.parked_cards.len() as u16).saturating_mul(SUBROW_STRIDE),
                    );
                }
            }
        }
    }
    y
}

fn ltree_total_virtual_height(hier: &BoardHierarchy) -> u16 {
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(1);
        if !repo.folded {
            y = y.saturating_add(repo.ltree_nodes.len() as u16);
        }
    }
    y
}

fn render_paired_columns_body(
    frame: &mut Frame,
    body_area: Rect,
    col_rects: &[Rect; 5],
    hier: &BoardHierarchy,
    ctx: &BoardRenderCtx<'_>,
    hit_map: &mut UiHitMap,
) {
    let BoardRenderCtx {
        replica,
        view,
        th,
        ..
    } = *ctx;
    let total_h = paired_total_virtual_height(hier);
    let max_scroll = total_h.saturating_sub(body_area.height);
    let scroll_y = if view.board_scroll_follow_cursor {
        let cursor_range = find_cursor_virtual_y_paired(hier, view.board_cursor_id.as_ref());
        effective_scroll_for_cursor(view.board_scroll_y, cursor_range, body_area.height)
            .min(max_scroll)
    } else {
        view.board_scroll_y.min(max_scroll)
    };
    hit_map.board_rendered_scroll_y = scroll_y;
    hit_map.board_max_scroll_y = max_scroll;

    let mut pending_connectors: Vec<(&BoardRepoSection, i32)> = Vec::new();
    let mut v_y = 0i32;
    let body_top = i32::from(body_area.top());
    let body_bot = i32::from(body_area.bottom());

    for repo in &hier.repos {
        let header_sy = body_top + v_y - i32::from(scroll_y);
        if header_sy >= body_top && header_sy < body_bot {
            let gy = header_sy as u16;
            let repo_label = strip_ansi_and_controls(&repo.repo_key);
            let label = if repo.folded {
                let hidden_n = repo
                    .subrows
                    .iter()
                    .flat_map(|r| r.cells.iter().flatten())
                    .count()
                    + repo.parked_cards.len();
                format!("▸ {repo_label}/  ({hidden_n} folded)")
            } else {
                format!("▾ {repo_label}/")
            };
            let hdr_rect = Rect {
                x: body_area.x,
                y: gy,
                width: body_area.width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    trunc_to_width(&label, body_area.width as usize),
                    th.repo_header_style(),
                )))
                .style(th.canvas_style()),
                hdr_rect,
            );
            hit_map.board_repos.push((hdr_rect, repo.repo_key.clone()));
        }
        v_y += 1;

        if !repo.folded {
            let repo_first_subrow_sy = body_top + v_y - i32::from(scroll_y);
            if !repo.connectors.is_empty() {
                pending_connectors.push((repo, repo_first_subrow_sy));
            }
            for sr in &repo.subrows {
                let sy = body_top + v_y - i32::from(scroll_y);
                for (ci, cell) in sr.cells.iter().enumerate() {
                    let Some(sid) = cell.as_ref() else {
                        continue;
                    };
                    let Some(s) = replica.sessions.get(sid) else {
                        continue;
                    };
                    if sy >= body_top && sy + i32::from(CARD_HEIGHT) <= body_bot {
                        let card_rect = Rect {
                            x: col_rects[ci].x,
                            y: sy as u16,
                            width: col_rects[ci].width,
                            height: CARD_HEIGHT,
                        };
                        render_board_card(
                            frame,
                            card_rect,
                            s,
                            BOARD_MAIN_COLUMNS[ci],
                            ctx,
                        );
                        hit_map
                            .board_cards
                            .push((card_rect, BOARD_MAIN_COLUMNS[ci], sid.clone()));
                    }
                }
                v_y += i32::from(SUBROW_STRIDE);
            }
        }
    }

    // Folded/expanded Parked drawer at the bottom of the Later column (col 3).
    if hier.parked_count > 0 {
        let later_rect = col_rects[3];
        let toggle_sy = body_top + v_y - i32::from(scroll_y);
        if toggle_sy >= body_top && toggle_sy < body_bot && later_rect.width >= 6 {
            let glyph = if hier.effective_show_parked {
                "▾"
            } else {
                "▸"
            };
            let lbl = trunc_to_width(
                &format!("{glyph} PARKED ({}) [P]", hier.parked_count),
                later_rect.width as usize,
            );
            let t_rect = Rect {
                x: later_rect.x,
                y: toggle_sy as u16,
                width: later_rect.width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(lbl, th.muted_style())))
                    .style(th.canvas_style()),
                t_rect,
            );
            hit_map.board_parked_toggle = Some(t_rect);
        }
        v_y += 1;

        if hier.effective_show_parked {
            for repo in &hier.repos {
                if repo.folded {
                    continue;
                }
                for pid in &repo.parked_cards {
                    let Some(s) = replica.sessions.get(pid) else {
                        continue;
                    };
                    let sy = body_top + v_y - i32::from(scroll_y);
                    if sy >= body_top && sy + i32::from(CARD_HEIGHT) <= body_bot {
                        let card_rect = Rect {
                            x: later_rect.x,
                            y: sy as u16,
                            width: later_rect.width,
                            height: CARD_HEIGHT,
                        };
                        render_board_card(
                            frame,
                            card_rect,
                            s,
                            BoardColumn::Parked,
                            ctx,
                        );
                        hit_map
                            .board_cards
                            .push((card_rect, BoardColumn::Parked, pid.clone()));
                    }
                    v_y += i32::from(SUBROW_STRIDE);
                }
            }
        }
    }

    // Second pass: stamp character-cell arrows strictly into non-card body cells.
    let card_rects: Vec<Rect> = hit_map.board_cards.iter().map(|(r, _, _)| *r).collect();
    for (repo, first_sy) in pending_connectors {
        stamp_repo_connectors(frame, body_area, col_rects, repo, first_sy, &card_rects, th);
    }
}

fn render_ltree_body(
    frame: &mut Frame,
    body_area: Rect,
    hier: &BoardHierarchy,
    ctx: &BoardRenderCtx<'_>,
    hit_map: &mut UiHitMap,
) {
    let BoardRenderCtx {
        replica,
        view,
        visual_ids,
        th,
        now_ms,
    } = *ctx;
    let total_h = ltree_total_virtual_height(hier);
    let max_scroll = total_h.saturating_sub(body_area.height);
    let scroll_y = if view.board_scroll_follow_cursor {
        let cursor_range = find_cursor_virtual_y_ltree(hier, view.board_cursor_id.as_ref());
        effective_scroll_for_cursor(view.board_scroll_y, cursor_range, body_area.height)
            .min(max_scroll)
    } else {
        view.board_scroll_y.min(max_scroll)
    };
    hit_map.board_rendered_scroll_y = scroll_y;
    hit_map.board_max_scroll_y = max_scroll;
    let body_top = i32::from(body_area.top());
    let body_bot = i32::from(body_area.bottom());
    let mut v_y = 0i32;

    for repo in &hier.repos {
        let h_sy = body_top + v_y - i32::from(scroll_y);
        if h_sy >= body_top && h_sy < body_bot {
            let repo_label = strip_ansi_and_controls(&repo.repo_key);
            let label = if repo.folded {
                format!("▸ {repo_label}/  ({} folded)", repo.ltree_nodes.len())
            } else {
                format!("▾ {repo_label}/")
            };
            let hdr_rect = Rect {
                x: body_area.x,
                y: h_sy as u16,
                width: body_area.width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    trunc_to_width(&label, body_area.width as usize),
                    th.repo_header_style(),
                )))
                .style(th.canvas_style()),
                hdr_rect,
            );
            hit_map.board_repos.push((hdr_rect, repo.repo_key.clone()));
        }
        v_y += 1;
        if repo.folded {
            continue;
        }
        for node in &repo.ltree_nodes {
            let r_sy = body_top + v_y - i32::from(scroll_y);
            if r_sy >= body_top
                && r_sy < body_bot
                && let Some(s) = replica.sessions.get(&node.session_id)
            {
                let row_rect = Rect {
                    x: body_area.x,
                    y: r_sy as u16,
                    width: body_area.width,
                    height: 1,
                };
                let is_cursor = view.board_cursor_id.as_ref() == Some(&s.id);
                let is_visual = visual_ids.contains(&s.id);
                let urgent = card_is_urgent(s);
                let (base_style, lead_ch, lead_fg) = if is_cursor {
                    (ribbon_style(th), "❯ ", None)
                } else if is_visual {
                    let st = if th.palette.no_bg {
                        th.active_card_style().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::default()
                            .fg(to_ratatui_color(th.palette.text_primary))
                            .bg(visual_card_bg(th))
                    };
                    (st, "▌ ", Some(th.tone_color(SemanticTone::AccentSecondary)))
                } else {
                    let fg = if urgent {
                        col_accent_color(node.col, th)
                    } else {
                        to_ratatui_color(th.palette.rule_fg)
                    };
                    (th.canvas_style(), "│ ", Some(fg))
                };

                let indent = if node.depth == 0 {
                    String::new()
                } else {
                    let branch = if node.is_last_sibling {
                        "╰─▸ "
                    } else {
                        "├─▸ "
                    };
                    format!("{}{branch}", "  ".repeat(node.depth.saturating_sub(1)))
                };
                let slug = format!("@{}", worktree_slug(s));
                let tag = col_ltree_tag(node.col);
                let (badge_txt, badge_style) = card_phase_badge(s, now_ms, th);
                let tasks_txt = if s.margin_preview.steps_total > 0 {
                    format!(" · {} tasks", s.margin_preview.steps_total)
                } else {
                    String::new()
                };
                let goal_src = board_card_title(s);
                let w = row_rect.width as usize;
                let lead_style = match lead_fg {
                    Some(fg) if is_visual => base_style.fg(fg).add_modifier(Modifier::BOLD),
                    Some(fg) => base_style.fg(fg),
                    None => base_style,
                };
                let mut pill_restores: Vec<(String, Style)> = Vec::new();
                let mut spans = if is_cursor {
                    vec![
                        Span::styled(lead_ch, lead_style),
                        Span::styled(indent, base_style),
                        Span::styled(format!("{tag} "), base_style),
                        Span::styled(slug, base_style),
                    ]
                } else {
                    let slug_st = if is_visual || urgent {
                        base_style.add_modifier(Modifier::BOLD)
                    } else {
                        base_style.fg(to_ratatui_color(th.palette.text_muted))
                    };
                    vec![
                        Span::styled(lead_ch, lead_style),
                        Span::styled(
                            indent,
                            base_style.fg(th.tone_color(SemanticTone::AccentSecondary)),
                        ),
                        Span::styled(
                            format!("{tag} "),
                            base_style.fg(col_accent_color(node.col, th)),
                        ),
                        Span::styled(slug, slug_st),
                    ]
                };
                if s.triage.heavy_next {
                    spans.push(Span::styled(" ", base_style));
                    if is_cursor {
                        let h_txt = if th.palette.no_bg { "[1ST]" } else { " [1ST] " };
                        let h_st = inset_pill_style(th.tone_color(SemanticTone::WarningAmber), th);
                        spans.push(Span::styled(h_txt.to_string(), h_st));
                        pill_restores.push((h_txt.to_string(), h_st));
                    } else {
                        spans.push(Span::styled("[1ST]", heavy_badge_style(base_style, th)));
                    }
                }
                let badge_pill_txt = format!(" {badge_txt} ");
                let use_badge_pill = is_cursor && !th.palette.no_bg;
                let badge_reserve = if use_badge_pill {
                    badge_pill_txt.width()
                } else {
                    badge_txt.width()
                };
                let used: usize = spans.iter().map(|sp| sp.content.width()).sum();
                let right_reserve = badge_reserve + tasks_txt.width() + 2;
                let goal_w = w.saturating_sub(used + right_reserve + 1);
                if goal_w > 3 {
                    let gc = truncate_chars(&goal_src, goal_w);
                    let goal_st = if is_cursor || is_visual || urgent {
                        base_style
                    } else {
                        base_style.fg(to_ratatui_color(th.palette.text_muted))
                    };
                    spans.push(Span::styled(format!(" {gc}"), goal_st));
                }
                if !tasks_txt.is_empty() {
                    let tasks_st = if is_cursor {
                        base_style
                    } else if is_visual {
                        base_style.fg(to_ratatui_color(th.palette.text_muted))
                    } else {
                        base_style
                            .fg(to_ratatui_color(th.palette.text_faint))
                            .add_modifier(Modifier::DIM)
                    };
                    spans.push(Span::styled(tasks_txt, tasks_st));
                }
                let used_now: usize = spans.iter().map(|sp| sp.content.width()).sum();
                if use_badge_pill && w > used_now + badge_pill_txt.width() + 1 {
                    let pad = w.saturating_sub(used_now + badge_pill_txt.width());
                    let b_fg = badge_style
                        .fg
                        .unwrap_or_else(|| to_ratatui_color(th.palette.text_primary));
                    let b_st = inset_pill_style(b_fg, th);
                    spans.push(Span::styled(" ".repeat(pad), base_style));
                    spans.push(Span::styled(badge_pill_txt.clone(), b_st));
                    pill_restores.push((badge_pill_txt, b_st));
                } else if w > used_now + badge_txt.width() + 1 {
                    let pad = w.saturating_sub(used_now + badge_txt.width());
                    spans.push(Span::styled(" ".repeat(pad), base_style));
                    let bs = if is_cursor {
                        base_style
                    } else if let Some(bg) = base_style.bg {
                        badge_style.bg(bg)
                    } else {
                        badge_style
                    };
                    spans.push(Span::styled(badge_txt, bs));
                }
                let (mut padded, _) =
                    pad_line_full_width(Line::from(spans), w, base_style, th.palette.no_bg, true);
                if is_cursor {
                    if !pill_restores.is_empty() {
                        restore_span_styles(&mut padded, &pill_restores);
                    }
                } else if s.triage.heavy_next {
                    restore_heavy_badge_style(&mut padded, base_style, th);
                }
                frame.render_widget(Paragraph::new(padded).style(base_style), row_rect);
                hit_map
                    .board_cards
                    .push((row_rect, node.col, node.session_id.clone()));
            }
            v_y += 1;
        }
    }
}

fn render_margin_peek_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let Some(cursor_id) = view.board_cursor_id.as_ref() else {
        return;
    };
    let session = replica.sessions.get(cursor_id);
    let session_title = session.map(|s| s.title.as_str());
    let slug = session
        .map(worktree_slug)
        .unwrap_or_else(|| strip_ansi_and_controls(cursor_id.as_str()));
    let title = format!("Margin Overview · @{slug}");

    let cached_margin = replica
        .margin_cache
        .get(cursor_id)
        .map(|(_, m)| m)
        .or_else(|| {
            replica
                .active_detail
                .as_ref()
                .filter(|d| &d.summary.id == cursor_id)
                .map(|d| &d.full_margin)
        });

    let cursor_poteto_mode = replica.sessions.get(cursor_id).is_some_and(|s| s.poteto_mode);
    let workspace = session.map(|s| {
        crate::queries::sessions::resolve_workspace_display_for_session(
            s,
            view.home_dir.as_deref(),
            view.is_remote,
        )
    });
    let probe_lines = build_margin_summary_lines(
        cached_margin,
        MarginRenderOpts {
            inner_width: 68,
            plan_cap: None,
            in_modal: true,
            session_title,
            poteto_mode: cursor_poteto_mode,
            workspace: workspace.as_ref(),
        },
        Vec::new(),
        None,
        th,
    );
    let max_content_w = probe_lines
        .iter()
        .map(line_plain_text)
        .filter(|plain| {
            let trimmed = plain.trim();
            !trimmed.is_empty() && !trimmed.chars().all(|c| c == '─')
        })
        .map(|plain| plain.width())
        .max()
        .unwrap_or(0);
    let max_avail_w = area.width.saturating_sub(4).max(area.width.min(20));
    let natural_w = max_content_w.max(title.width() + 4).max(28) + 4;
    let modal_w = (natural_w as u16).clamp(44, 72).min(max_avail_w);
    let pad = if modal_w >= 6 { 2u16 } else { 1u16 };
    let inner_w = modal_w.saturating_sub(pad * 2) as usize;

    let lines = build_margin_summary_lines(
        cached_margin,
        MarginRenderOpts {
            inner_width: inner_w,
            plan_cap: None,
            in_modal: true,
            session_title,
            poteto_mode: cursor_poteto_mode,
            workspace: workspace.as_ref(),
        },
        Vec::new(),
        None,
        th,
    );
    let wrapped_rows: usize = lines
        .iter()
        .map(|line| {
            wrap_display_width(&line_plain_text(line), inner_w.max(1), usize::MAX)
                .len()
                .max(1)
        })
        .sum();
    let desired_h = (wrapped_rows as u16).saturating_add(4).max(7);
    let max_avail_h = area.height.saturating_sub(4).max(area.height.min(7));
    let modal_h = desired_h.min(max_avail_h).min(area.height);
    let modal_rect = Rect {
        x: area.x + area.width.saturating_sub(modal_w) / 2,
        y: area.y + area.height.saturating_sub(modal_h) / 2,
        width: modal_w,
        height: modal_h,
    };
    hit_map.board_margin_peek_rect = Some(modal_rect);

    let inner = render_rounded_modal_frame(frame, modal_rect, &title, th, true);
    if inner.height < 3 || inner.width < 8 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let max_scroll = wrapped_rows.saturating_sub(chunks[0].height as usize);
    let scroll = (view.board_margin_scroll as usize).min(max_scroll);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll as u16, 0))
            .style(th.modal_style()),
        chunks[0],
    );
    render_modal_divider(frame, modal_rect, chunks[1].y, th);
    let footer_txt = if wrapped_rows > chunks[0].height as usize {
        "m/Esc close · Ctrl+d/u scroll"
    } else {
        "m/Esc close"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            trunc_to_width(footer_txt, chunks[2].width as usize),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[2],
    );
}

fn render_footer(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    hier: &BoardHierarchy,
    th: &ThemeStyles,
) {
    let mut parts = Vec::new();
    if view.board_visual.is_active() {
        parts.push("VISUAL".to_string());
    }
    if !view.board_close_undo.is_empty() {
        parts.push(format!("[u] undo close ({})", view.board_close_undo.len()));
    }
    if hier.parked_count > 0 {
        parts.push(format!(
            "[P] {} parked ({})",
            if hier.effective_show_parked {
                "hide"
            } else {
                "show"
            },
            hier.parked_count
        ));
    }
    let left_txt = if parts.is_empty() {
        String::new()
    } else {
        format!(" {}", parts.join(" · "))
    };
    let hint = format!(
        "{} keys ",
        format_leader_hint(&view.ui_config.keymaps.leader_mode)
    );
    let total_w = area.width as usize;
    let left_cut = trunc_to_width(&left_txt, total_w);
    let rem = total_w.saturating_sub(left_cut.width());
    let line = if rem >= hint.width() + 2 {
        let gap = rem.saturating_sub(hint.width());
        Line::from(vec![
            Span::styled(left_cut, th.muted_style()),
            Span::styled(" ".repeat(gap), th.canvas_style()),
            Span::styled(hint, th.muted_style()),
        ])
    } else {
        let joined = if left_txt.is_empty() {
            format!(" {}", hint.trim())
        } else {
            format!("{left_txt} · {}", hint.trim())
        };
        Line::from(Span::styled(trunc_to_width(&joined, total_w), th.muted_style()))
    };
    frame.render_widget(Paragraph::new(line).style(th.canvas_style()), area);
}

pub fn render_session_board(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    hit_map.clear_board();
    if area.width < 12 || area.height < 5 {
        return;
    }

    let hier = build_board_hierarchy(replica, view, now_ms);
    let is_ltree = area.width < 100 || view.board_view_mode == BoardViewMode::LTree;
    let visual_ids = compute_visual_selected_ids(replica, view, &hier, is_ltree);
    let ctx = BoardRenderCtx {
        replica,
        view,
        visual_ids: &visual_ids,
        th,
        now_ms,
    };

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // top chrome
            Constraint::Min(1),    // headers + body
            Constraint::Length(1), // footer
        ])
        .split(area);

    render_top_chrome(frame, outer[0], replica, view, &hier, is_ltree, th);

    if is_ltree {
        render_ltree_body(frame, outer[1], &hier, &ctx, hit_map);
    } else if outer[1].height >= 3 {
        let mid = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // sticky winged headers + 1-row separation
                Constraint::Min(1),    // scrollable body band
            ])
            .split(outer[1]);
        let col_rects = compute_column_rects(mid[0], &hier);
        let active_col = cursor_board_column(&hier, view.board_cursor_id.as_ref());
        render_winged_column_headers(frame, mid[0].y, &col_rects, &hier, active_col, th);
        render_paired_columns_body(frame, mid[1], &col_rects, &hier, &ctx, hit_map);
    }

    render_footer(frame, outer[2], view, &hier, th);

    if view.board_margin_peek_open {
        render_margin_peek_overlay(frame, area, replica, view, th, hit_map);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{
        EffortLevel, GitSummary, LifecycleState, MarginPreview, MarginSummary, PermissionMode,
        PlanStep, ProviderKind,
    };
    use agy_protocol::triage::TriageMeta;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Instant;

    use crate::widgets::dms_theme::default_ghostty_fallback_palette;

    fn make_session(
        id: &str,
        repo: &str,
        wt: &str,
        slot: u16,
        phase: SessionPhase,
    ) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            title: format!("Title for {wt}"),
            repo_group: repo.to_string(),
            cwd: format!("/work/{repo}/{wt}"),
            parent_id: None,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: false,
            },
            phase,
            triage: TriageMeta::default(),
            bucket: None,
            organizer_triage: false,
            started_work_at_ms: None,
            accumulated_work_ms: 0,
            live_turn_output_tokens: None,
            updated_at_ms: 2000,
            message_count: 2,
            touched: true,
            last_completed_turn_seq: 0,
            last_read_seq: 0,
            unread_done: false,
            has_pending_prompt: false,
            model_id: "claude-sonnet".to_string(),
            model_name: "Claude Sonnet".to_string(),
            desired_effort: EffortLevel::default(),
            effective_effort: EffortLevel::default(),
            mode: PermissionMode::default(),
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 0,
            max_context_tokens: 0,
            git: GitSummary::default(),
            margin_preview: MarginPreview::default(),
            last_message_preview: None,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: None,
            acp_session_id: None,
            bg_tasks: Vec::new(),
            queued_prompts: Vec::new(),
            busy_step: None,
            gw_status: None,
            post_compact_stale: false,
            reverted_turn_count: 0,
            compacted_through_msg_id: None,
            quota_resume_at_ms: None,
            poteto_mode: false,
        }
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn render_board(
        width: u16,
        height: u16,
        replica: &ReplicaStore,
        view: &ClientViewState,
    ) -> (Terminal<TestBackend>, UiHitMap) {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut hit_map = UiHitMap::default();
        terminal
            .draw(|frame| {
                render_session_board(
                    frame,
                    frame.area(),
                    replica,
                    view,
                    &theme,
                    5000,
                    &mut hit_map,
                );
            })
            .unwrap();
        (terminal, hit_map)
    }

    #[test]
    fn rf5_180x45_five_columns_cards_arrows_and_anti_goals() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        // Blocker in NeedsDecision -> waiter in Waiting (pass-through across Running)
        let mut s_blocker = make_session("s1", "alpha", "auth-fix", 1, SessionPhase::WaitingInput);
        s_blocker.has_pending_prompt = true;
        s_blocker.triage.heavy_next = true;
        s_blocker.margin_preview.goal = Some("Fix OAuth redirect".into());
        s_blocker.margin_preview.steps_done = 2;
        s_blocker.margin_preview.steps_total = 4;

        let mut s_wait1 = make_session("s2", "alpha", "api-client", 2, SessionPhase::Idle);
        s_wait1.triage.waiting_on.insert(SessionId::from("s1"));
        s_wait1.margin_preview.goal = Some("Wire new OAuth client".into());

        // Branched 2nd waiter
        let mut s_wait2 = make_session("s3", "alpha", "docs-sync", 3, SessionPhase::Idle);
        s_wait2.triage.waiting_on.insert(SessionId::from("s1"));

        let s_run = make_session("s4", "alpha", "runner-wt", 4, SessionPhase::Working);
        let mut s_later = make_session("s5", "beta", "later-wt", 5, SessionPhase::Idle);
        s_later.triage.disposition = Some(BoardDisposition::Later);
        let mut s_done = make_session("s6", "beta", "done-wt", 6, SessionPhase::Idle);
        s_done.triage.disposition = Some(BoardDisposition::Done);
        let mut s_parked = make_session("s7", "beta", "parked-wt", 7, SessionPhase::Idle);
        s_parked.lifecycle = LifecycleState::Active {
            slot_number: Some(7),
            parked: true,
        };

        for s in [s_blocker, s_wait1, s_wait2, s_run, s_later, s_done, s_parked] {
            replica.sessions.insert(s.id.clone(), s);
        }
        view.viewed_chat = crate::state::view::ViewedChat::Session(SessionId::from("s4"));
        view.board_cursor_id = Some(SessionId::from("s1"));

        let (term, hit_map) = render_board(180, 45, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

        for hdr in ["NEEDS DECISION", "RUNNING", "WAITING", "LATER", "DONE"] {
            assert!(text.contains(hdr), "missing column header {hdr}");
        }
        assert!(text.contains("[1ST]"), "missing [1ST] badge");
        assert!(text.contains("4 tasks"), "missing task count '4 tasks'");
        assert!(!text.contains("2/4"), "forbidden fraction '2/4' rendered");
        assert!(!text.contains("[chat]"), "forbidden '[chat]' tag rendered");
        assert!(!text.contains("1-shot"), "forbidden '1-shot' tag rendered");
        assert!(text.contains("PARKED (1)"), "missing parked drawer");
        assert!(text.contains('▸'), "missing horizontal arrow tip");

        // Only cursor card (s1) is highlighted; previously opened card (s4, non-urgent) stays calm Spotlight.
        let open_rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s4"))
            .unwrap()
            .0;
        let open_cell = &term.backend().buffer()[(open_rect.x, open_rect.y)];
        assert_eq!(open_cell.symbol(), "│");
        assert_eq!(open_cell.fg, to_ratatui_color(theme.palette.rule_fg));
        assert_eq!(open_cell.bg, theme.canvas_style().bg.unwrap());

        let cur_rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s1"))
            .unwrap()
            .0;
        let cur_cell = &term.backend().buffer()[(cur_rect.x, cur_rect.y)];
        assert_eq!(cur_cell.symbol(), "❯");
        assert_eq!(cur_cell.fg, ribbon_contrast_fg(&theme));
        assert_eq!(cur_cell.bg, theme.tone_color(SemanticTone::AccentPrimary));
        assert_ne!(cur_cell.bg, open_cell.bg);

        let cur_body_cell = &term.backend().buffer()[(cur_rect.x, cur_rect.y + 1)];
        assert_eq!(cur_body_cell.symbol(), "▌");
        assert_eq!(cur_body_cell.fg, theme.tone_color(SemanticTone::AccentPrimary));
        assert_eq!(cur_body_cell.bg, focus_body_bg(&theme));

        // Header row (y = 1) highlights the active column crosshair and contains no arrow tips.
        let hdr_row: String = (0..180)
            .map(|x| term.backend().buffer()[(x, 1)].symbol())
            .collect();
        assert!(hdr_row.contains("❯ NEEDS DECISION"), "missing active column crosshair");
        assert!(hdr_row.contains('━'), "missing bold active column wings");
        assert!(!hdr_row.contains('▸'), "arrow leaked into header row");
    }

    #[test]
    fn board_highlights_only_cursor_when_matching_open_ltree_and_no_bg() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let s1 = make_session("s1", "alpha", "first-wt", 1, SessionPhase::Working);
        let s2 = make_session("s2", "alpha", "second-wt", 2, SessionPhase::Idle);
        replica.sessions.insert(s1.id.clone(), s1.clone());
        replica.sessions.insert(s2.id.clone(), s2.clone());
        view.switch_session_draft(Some(&s1.id));
        view.board_cursor_id = Some(s1.id.clone());

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

        // 1. Paired columns: cursor == open chat uses ribbon + arrow styling (no underline).
        let (term_same, hit_same) = render_board(140, 36, &replica, &view);
        let same_rect = hit_same
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s1.id)
            .unwrap()
            .0;
        let same_cell = &term_same.backend().buffer()[(same_rect.x, same_rect.y)];
        assert_eq!(same_cell.symbol(), "❯");
        assert_eq!(same_cell.fg, ribbon_contrast_fg(&theme));
        assert_eq!(same_cell.bg, theme.tone_color(SemanticTone::AccentPrimary));
        assert!(!same_cell.modifier.contains(Modifier::UNDERLINED));

        // 2. L-Tree mode (84x36): cursor (s2) gets ribbon styling; open chat (s1) stays calm canvas styling.
        view.board_cursor_id = Some(s2.id.clone());
        let (term_lt, hit_lt) = render_board(84, 36, &replica, &view);
        let lt_s1 = hit_lt
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s1.id)
            .unwrap()
            .0;
        let lt_s2 = hit_lt
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s2.id)
            .unwrap()
            .0;
        let lt_buf = term_lt.backend().buffer();
        assert_eq!(lt_buf[(lt_s1.x, lt_s1.y)].symbol(), "│");
        assert_eq!(lt_buf[(lt_s1.x, lt_s1.y)].fg, to_ratatui_color(theme.palette.rule_fg));
        assert_eq!(lt_buf[(lt_s1.x, lt_s1.y)].bg, theme.canvas_style().bg.unwrap());
        assert_eq!(lt_buf[(lt_s2.x, lt_s2.y)].symbol(), "❯");
        assert_eq!(lt_buf[(lt_s2.x, lt_s2.y)].fg, ribbon_contrast_fg(&theme));
        assert_eq!(lt_buf[(lt_s2.x, lt_s2.y)].bg, theme.tone_color(SemanticTone::AccentPrimary));

        // 3. no_bg mode: only cursor card (s2) uses "❯" + REVERSED | BOLD + bg None; open chat (s1) stays calm.
        let no_bg_theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(true));
        let mut nb_term = Terminal::new(TestBackend::new(140, 36)).unwrap();
        let mut nb_hit = UiHitMap::default();
        nb_term
            .draw(|frame| {
                render_session_board(
                    frame,
                    frame.area(),
                    &replica,
                    &view,
                    &no_bg_theme,
                    5000,
                    &mut nb_hit,
                );
            })
            .unwrap();
        let nb_s1 = nb_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s1.id)
            .unwrap()
            .0;
        let nb_s2 = nb_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s2.id)
            .unwrap()
            .0;
        let nb_buf = nb_term.backend().buffer();
        assert_eq!(nb_buf[(nb_s1.x, nb_s1.y)].symbol(), "│");
        assert!(!nb_buf[(nb_s1.x, nb_s1.y)].modifier.contains(Modifier::REVERSED));
        assert_eq!(nb_buf[(nb_s2.x, nb_s2.y)].symbol(), "❯");
        assert_eq!(nb_buf[(nb_s2.x, nb_s2.y)].bg, Color::Reset);
        assert!(nb_buf[(nb_s2.x, nb_s2.y)].modifier.contains(Modifier::REVERSED));
        assert!(nb_buf[(nb_s2.x, nb_s2.y)].modifier.contains(Modifier::BOLD));

        // 4. L-Tree no_bg visual range marks non-cursor visual row (s1) with "▌" + REVERSED.
        view.board_visual.toggle(s1.id.0.clone());
        let mut nb_lt_term = Terminal::new(TestBackend::new(84, 36)).unwrap();
        let mut nb_lt_hit = UiHitMap::default();
        nb_lt_term
            .draw(|frame| {
                render_session_board(
                    frame,
                    frame.area(),
                    &replica,
                    &view,
                    &no_bg_theme,
                    5000,
                    &mut nb_lt_hit,
                );
            })
            .unwrap();
        let nblt_s1 = nb_lt_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &s1.id)
            .unwrap()
            .0;
        let nblt_buf = nb_lt_term.backend().buffer();
        assert_eq!(nblt_buf[(nblt_s1.x, nblt_s1.y)].symbol(), "▌");
        assert!(nblt_buf[(nblt_s1.x, nblt_s1.y)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn rf5_128x40_auto_slim_stubs_and_passthrough_arrow_preserve_headers() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let mut s1 = make_session("s1", "alpha", "blocker", 1, SessionPhase::WaitingInput);
        s1.has_pending_prompt = true;
        let mut s2 = make_session("s2", "alpha", "waiter", 2, SessionPhase::Idle);
        s2.triage.waiting_on.insert(SessionId::from("s1"));
        let mut s3 = make_session("s3", "alpha", "later", 3, SessionPhase::Idle);
        s3.triage.disposition = Some(BoardDisposition::Later);
        replica.sessions.insert(s1.id.clone(), s1);
        replica.sessions.insert(s2.id.clone(), s2);
        replica.sessions.insert(s3.id.clone(), s3);

        let hier = build_board_hierarchy(&replica, &view, 5000);
        let col_rects = compute_column_rects(Rect::new(0, 0, 128, 40), &hier);
        assert_eq!(col_rects[1].width, SLIM_COL_WIDTH);
        assert_eq!(col_rects[4].width, SLIM_COL_WIDTH);
        assert!(col_rects[0].width > SLIM_COL_WIDTH);
        assert!(col_rects[2].width > SLIM_COL_WIDTH);

        let (term, hit_map) = render_board(128, 40, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(text.contains("RUN (0)"));
        assert!(text.contains("DONE (0)"));
        assert!(text.contains('▸'));
        assert_eq!(hit_map.board_cards.len(), 3);
        let hdr_row: String = (0..128)
            .map(|x| term.backend().buffer()[(x, 1)].symbol())
            .collect();
        assert!(hdr_row.contains("RUN (0)"));
        assert!(!hdr_row.contains('▸'));
    }

    #[test]
    fn rf5_84x36_falls_back_to_ltree_mode() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let mut s1 = make_session("s1", "alpha", "root-wt", 1, SessionPhase::WaitingInput);
        s1.has_pending_prompt = true;
        let mut s2 = make_session("s2", "alpha", "child-wt", 2, SessionPhase::Idle);
        s2.triage.waiting_on.insert(SessionId::from("s1"));
        replica.sessions.insert(s1.id.clone(), s1);
        replica.sessions.insert(s2.id.clone(), s2);

        let (term, hit_map) = render_board(84, 36, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(text.contains("No-Col: L-Tree"));
        assert!(text.contains("╰─▸"));
        assert_eq!(hit_map.board_cards.len(), 2);
    }

    #[test]
    fn rf5_margin_peek_modal_uses_shared_renderer_without_clobbering_open_session() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let s_a = make_session("a", "alpha", "open-wt", 1, SessionPhase::Working);
        let mut s_b = make_session("b", "alpha", "peek-wt", 2, SessionPhase::Idle);
        s_b.rev = 3;
        replica.sessions.insert(s_a.id.clone(), s_a);
        replica.sessions.insert(s_b.id.clone(), s_b);
        replica.margin_cache.insert(
            SessionId::from("b"),
            (
                3,
                MarginSummary {
                    topic: Some("Board Renderer Refactor".into()),
                    steps: vec![PlanStep {
                        text: "Verify margin peek overlay".into(),
                        status: "active".into(),
                    }],
                    ..MarginSummary::default()
                },
            ),
        );
        view.viewed_chat = crate::state::view::ViewedChat::Session(SessionId::from("a"));
        view.board_cursor_id = Some(SessionId::from("b"));
        view.board_margin_peek_open = true;

        let (term, _) = render_board(140, 40, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(text.contains("Margin Overview · @peek-wt"));
        assert!(text.contains("TOPIC"));
        assert!(text.contains("Board Renderer Refactor"));
        assert!(text.contains("PLAN"));
        assert!(text.contains("Verify margin peek overlay"));
        assert_eq!(view.viewed_session_id(), Some(&SessionId::from("a")));

        // Empty cache renders "No margin telemetry".
        replica.margin_cache.clear();
        let (term2, _) = render_board(140, 40, &replica, &view);
        let text2 = buffer_text(term2.backend().buffer());
        assert!(text2.contains("No margin telemetry"));
    }

    #[test]
    fn rf5_perf_180x50_24_sessions_100_frames() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let repos = ["repo-a", "repo-b", "repo-c", "repo-d"];
        for i in 0..24u16 {
            let repo = repos[(i as usize) % repos.len()];
            let id = format!("s{i}");
            let phase = match i % 5 {
                0 => SessionPhase::WaitingInput,
                1 => SessionPhase::Working,
                _ => SessionPhase::Idle,
            };
            let mut s = make_session(&id, repo, &format!("wt-{i}"), i + 1, phase);
            if i % 5 == 0 {
                s.has_pending_prompt = true;
            }
            if i % 5 == 2 && i >= 2 {
                s.triage.waiting_on.insert(SessionId::from(format!("s{}", i - 2)));
            }
            if i % 5 == 3 {
                s.triage.disposition = Some(BoardDisposition::Later);
            }
            if i % 5 == 4 {
                s.triage.disposition = Some(BoardDisposition::Done);
            }
            s.margin_preview.goal = Some(format!("Task objective for session {i}"));
            s.margin_preview.steps_total = 4;
            replica.sessions.insert(s.id.clone(), s);
        }
        view.board_cursor_id = Some(SessionId::from("s0"));
        view.viewed_chat = crate::state::view::ViewedChat::Session(SessionId::from("s1"));

        let backend = TestBackend::new(180, 50);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

        let start = Instant::now();
        for _ in 0..100 {
            let mut hit_map = UiHitMap::default();
            terminal
                .draw(|frame| {
                    render_session_board(
                        frame,
                        frame.area(),
                        &replica,
                        &view,
                        &theme,
                        5000,
                        &mut hit_map,
                    );
                })
                .unwrap();
        }
        let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / 100.0;
        eprintln!("session_board 180x50 24-session avg={avg_ms:.3}ms/frame");
        let limit_ms = if cfg!(debug_assertions) { 15.0 } else { 1.5 };
        assert!(
            avg_ms < limit_ms,
            "avg frame time {avg_ms:.3}ms exceeded limit {limit_ms:.1}ms"
        );
    }

    #[test]
    fn spotlight_ribbon_restores_pills_light_contrast_parked_hdr_urgent_and_narrow() {
        use crate::widgets::dms_theme::{DmsPaletteInput, RgbColor, palette_from_dms};

        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_show_parked = true;

        let mut s_cur = make_session("cur", "alpha", "auth-fix", 1, SessionPhase::WaitingInput);
        s_cur.has_pending_prompt = true;
        s_cur.triage.heavy_next = true;
        let mut s_urg = make_session("urg", "alpha", "fail-wt", 2, SessionPhase::Failed);
        s_urg.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("cur"),
        });
        let s_calm = make_session("calm", "alpha", "run-wt", 3, SessionPhase::Working);
        let mut s_wait = make_session("wait", "alpha", "wait-wt", 4, SessionPhase::Idle);
        s_wait.triage.waiting_on.insert(SessionId::from("cur"));
        let mut s_later = make_session("later", "alpha", "later-wt", 5, SessionPhase::Idle);
        s_later.triage.disposition = Some(BoardDisposition::Later);
        let mut s_done = make_session("done", "alpha", "done-wt", 6, SessionPhase::Idle);
        s_done.triage.disposition = Some(BoardDisposition::Done);
        let mut s_park = make_session("park", "alpha", "park-wt", 7, SessionPhase::Idle);
        s_park.lifecycle = LifecycleState::Active {
            slot_number: Some(7),
            parked: true,
        };
        for s in [s_cur, s_urg, s_calm, s_wait, s_later, s_done, s_park] {
            replica.sessions.insert(s.id.clone(), s);
        }
        view.board_cursor_id = Some(SessionId::from("cur"));

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let canvas_bg = to_ratatui_color(theme.palette.canvas_bg);
        let accent = theme.tone_color(SemanticTone::AccentPrimary);

        // 1. Inset pills restored after pad_line_full_width (Paired Columns + L-Tree).
        let (term, hit) = render_board(180, 40, &replica, &view);
        let buf = term.backend().buffer();
        let cur_rect = hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("cur"))
            .unwrap()
            .0;
        let row0: String = (cur_rect.x..cur_rect.x + cur_rect.width)
            .map(|x| buf[(x, cur_rect.y)].symbol())
            .collect();
        let off_1st = row0[..row0.find("[1ST]").expect("missing [1ST] pill")].width() as u16;
        let cell_1st = &buf[(cur_rect.x + off_1st, cur_rect.y)];
        assert_eq!(cell_1st.fg, theme.tone_color(SemanticTone::WarningAmber));
        assert_eq!(cell_1st.bg, canvas_bg);
        assert_ne!(cell_1st.bg, accent);
        let off_badge = row0[..row0.find("◆ input").expect("missing badge pill")].width() as u16;
        let cell_badge = &buf[(cur_rect.x + off_badge, cur_rect.y)];
        assert_eq!(cell_badge.fg, theme.tone_color(SemanticTone::WarningAmber));
        assert_eq!(cell_badge.bg, canvas_bg);

        // Urgent vs calm unfocused Spotlight bars.
        let urg_rect = hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("urg"))
            .unwrap()
            .0;
        let calm_rect = hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("calm"))
            .unwrap()
            .0;
        assert_eq!(buf[(urg_rect.x, urg_rect.y)].symbol(), "│");
        assert_eq!(buf[(urg_rect.x, urg_rect.y)].fg, col_accent_color(BoardColumn::NeedsDecision, &theme));
        assert_eq!(buf[(calm_rect.x, calm_rect.y)].symbol(), "│");
        assert_eq!(buf[(calm_rect.x, calm_rect.y)].fg, to_ratatui_color(theme.palette.rule_fg));

        // L-Tree cursor pill restoration.
        let (lt_term, lt_hit) = render_board(90, 30, &replica, &view);
        let lt_buf = lt_term.backend().buffer();
        let lt_cur = lt_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("cur"))
            .unwrap()
            .0;
        let lt_row: String = (lt_cur.x..lt_cur.x + lt_cur.width)
            .map(|x| lt_buf[(x, lt_cur.y)].symbol())
            .collect();
        let lt_1st_off = lt_row[..lt_row.find("[1ST]").expect("ltree [1ST]")].width() as u16;
        assert_eq!(lt_buf[(lt_cur.x + lt_1st_off, lt_cur.y)].bg, canvas_bg);
        let lt_badge_off = lt_row[..lt_row.find("◆ input").expect("ltree badge")].width() as u16;
        assert_eq!(lt_buf[(lt_cur.x + lt_badge_off, lt_cur.y)].bg, canvas_bg);

        // 2. Light DMS theme contrast picks light surface text on dark blue accent.
        let light_input = DmsPaletteInput {
            mode: ThemeMode::Light,
            surface: RgbColor::from_hex("#f6f6fb").unwrap(),
            surface_container_low: RgbColor::from_hex("#f0f0f6").unwrap(),
            surface_container: RgbColor::from_hex("#e7e8ee").unwrap(),
            surface_container_high: RgbColor::from_hex("#e1e2e9").unwrap(),
            surface_container_highest: RgbColor::from_hex("#dcdce4").unwrap(),
            on_surface: RgbColor::from_hex("#2a2b30").unwrap(),
            on_surface_variant: RgbColor::from_hex("#535459").unwrap(),
            outline: RgbColor::from_hex("#6f7075").unwrap(),
            outline_variant: RgbColor::from_hex("#9d9da2").unwrap(),
            primary: RgbColor::from_hex("#2e558d").unwrap(),
            secondary: RgbColor::from_hex("#405579").unwrap(),
            tertiary: RgbColor::from_hex("#6b4c9a").unwrap(),
            error: RgbColor::from_hex("#a9121f").unwrap(),
            color0: RgbColor::from_hex("#f6f6fb").unwrap(),
            color1: RgbColor::from_hex("#851938").unwrap(),
            color2: RgbColor::from_hex("#0d691a").unwrap(),
            color3: RgbColor::from_hex("#736f00").unwrap(),
            color4: RgbColor::from_hex("#2b5694").unwrap(),
            color5: RgbColor::from_hex("#486ea7").unwrap(),
            color6: RgbColor::from_hex("#2e558d").unwrap(),
            color7: RgbColor::from_hex("#252627").unwrap(),
        };
        let light_th = ThemeStyles::from_palette(palette_from_dms(&light_input, None, false));
        assert_eq!(ribbon_contrast_fg(&light_th), Color::Rgb(0xf6, 0xf6, 0xfb));
        assert!(
            (light_input.surface.luminance() - light_input.primary.luminance()).abs() >= 80.0
        );
        let mut l_term = Terminal::new(TestBackend::new(160, 40)).unwrap();
        let mut l_hit = UiHitMap::default();
        l_term
            .draw(|f| render_session_board(f, f.area(), &replica, &view, &light_th, 5000, &mut l_hit))
            .unwrap();
        let l_cur = l_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("cur"))
            .unwrap()
            .0;
        let l_row0: String = (l_cur.x..l_cur.x + l_cur.width)
            .map(|x| l_term.backend().buffer()[(x, l_cur.y)].symbol())
            .collect();
        let l_1st = l_row0[..l_row0.find("[1ST]").unwrap()].width() as u16;
        assert_eq!(
            l_term.backend().buffer()[(l_cur.x + l_1st, l_cur.y)].bg,
            to_ratatui_color(light_th.palette.canvas_bg)
        );

        // 3. Expanded parked card highlights LATER column header.
        view.board_cursor_id = Some(SessionId::from("park"));
        let (p_term, _) = render_board(160, 40, &replica, &view);
        let p_hdr: String = (0..160)
            .map(|x| p_term.backend().buffer()[(x, 1)].symbol())
            .collect();
        assert!(p_hdr.contains("❯ LATER"), "expected parked cursor to highlight LATER header");

        // 4. Narrow 100x30 with all 5 columns populated preserves 1-col right pad without panicking.
        view.board_cursor_id = Some(SessionId::from("cur"));
        let (n_term, n_hit) = render_board(100, 30, &replica, &view);
        let n_buf = n_term.backend().buffer();
        for (rect, _, _) in &n_hit.board_cards {
            let rx = rect.x + rect.width - 1;
            for y in rect.y..(rect.y + rect.height) {
                assert_eq!(n_buf[(rx, y)].symbol(), " ", "missing 1-col right pad at narrow width");
            }
        }
    }
}
