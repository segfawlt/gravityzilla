use std::collections::HashSet;

use agy_protocol::session::{SessionId, SessionPhase, SessionSummaryLite};
use agy_protocol::triage::{BoardColumn, BoardDisposition, TriageAlert};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::queries::sessions::{
    BOARD_MAIN_COLUMNS, BoardConnector, BoardHierarchy, BoardRepoSection,
    board_folder_and_worktree, board_worktree_tag, build_board_hierarchy,
};
use crate::state::replica::ReplicaStore;
use crate::state::view::{BoardViewMode, ClientViewState, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::{
    MarginRenderOpts, build_margin_summary_lines, meaningful_session_title,
};
use crate::ui::{
    active_work_elapsed_ms, format_duration_ms, format_elapsed, line_plain_text,
    render_modal_divider, render_rounded_modal_frame, trunc_to_width, truncate_chars,
    wrap_display_width,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::dms_theme::ThemeMode;

const INTER_COL_GAP: u16 = 3;
const CARD_HEIGHT: u16 = 2;
const SUBROW_STRIDE: u16 = 3; // 2 card lines + 1 blank spacer row
const FOLDER_HDR_STRIDE: u16 = 2; // 1 full-width swimlane row + 1 blank breathing row
const MARGIN_DOCK_MIN_COLS: u16 = 120;
const MIN_ACTIVE_COL_WIDTH: u16 = 22;

struct BoardRenderCtx<'a> {
    replica: &'a ReplicaStore,
    view: &'a ClientViewState,
    visual_ids: &'a HashSet<SessionId>,
    th: &'a ThemeStyles,
    now_ms: u64,
}

fn pad_board_line(
    line: Line<'static>,
    width: usize,
    row_style: Style,
    no_bg: bool,
    propagate_reverse: bool,
) -> Line<'static> {
    let mut used_w = 0usize;
    let mut spans: Vec<Span<'static>> = line
        .spans
        .into_iter()
        .map(|mut span| {
            used_w += UnicodeWidthStr::width(span.content.as_ref());
            if !no_bg
                && let Some(bg) = row_style.bg
            {
                span.style = span.style.bg(bg);
            }
            if no_bg && propagate_reverse && row_style.add_modifier.contains(Modifier::REVERSED) {
                span.style = span.style.add_modifier(Modifier::REVERSED);
            }
            span
        })
        .collect();
    if used_w < width {
        spans.push(Span::styled(" ".repeat(width - used_w), row_style));
    }
    Line::from(spans).style(row_style)
}

fn display_session_context(s: &SessionSummaryLite) -> String {
    let (repo_key, wt_opt) = board_folder_and_worktree(s);
    let folder = strip_ansi_and_controls(&repo_key);
    if let Some(wt) = wt_opt {
        format!("{folder}/ · @{}", strip_ansi_and_controls(&wt))
    } else {
        format!("{folder}/")
    }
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

fn active_lane_rule_color(th: &ThemeStyles) -> Color {
    to_ratatui_color(th.palette.rule_fg.mix(th.palette.accent_primary, 0.60))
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

fn heavy_badge_style(base_style: Style, th: &ThemeStyles) -> Style {
    let mut st = base_style
        .fg(th.tone_color(SemanticTone::WarningAmber))
        .add_modifier(Modifier::BOLD);
    if !th.palette.no_bg {
        st = st.bg(to_ratatui_color(th.palette.tint_warning_bg));
    }
    st
}

fn cursor_board_column(hier: &BoardHierarchy, cursor_id: Option<&SessionId>) -> Option<BoardColumn> {
    let cid = cursor_id?;
    if hier.effective_show_parked {
        return Some(BoardColumn::Parked);
    }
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
    None
}

fn cursor_repo_key<'a>(hier: &'a BoardHierarchy, cursor_id: Option<&SessionId>) -> Option<&'a str> {
    let cid = cursor_id?;
    for repo in &hier.repos {
        if hier.effective_show_parked {
            if repo.parked_cards.iter().any(|pid| pid == cid) {
                return Some(repo.repo_key.as_str());
            }
        } else if repo
            .subrows
            .iter()
            .any(|sr| sr.cells.iter().flatten().any(|id| id == cid))
            || repo.ltree_nodes.iter().any(|n| &n.session_id == cid)
        {
            return Some(repo.repo_key.as_str());
        }
    }
    None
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
        BoardColumn::Waiting => to_ratatui_color(th.palette.accent_tertiary),
        BoardColumn::Later => to_ratatui_color(th.palette.text_primary),
        BoardColumn::Done => th.tone_color(SemanticTone::HealthyGreen),
        BoardColumn::Parked => th.tone_color(SemanticTone::NeutralMuted),
    }
}

fn card_phase_badge(s: &SessionSummaryLite, now_ms: u64, th: &ThemeStyles) -> (String, Style) {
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
            Style::default().fg(to_ratatui_color(th.palette.accent_tertiary)),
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
    let order =
        crate::queries::sessions::board_selection_order(replica, hier, is_ltree, Some(cursor_id));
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

fn compute_visible_columns_and_rects(
    area: Rect,
    hier: &BoardHierarchy,
    right_pad: u16,
) -> (Vec<(usize, BoardColumn)>, Vec<Rect>) {
    let visible: Vec<(usize, BoardColumn)> = BOARD_MAIN_COLUMNS
        .iter()
        .enumerate()
        .filter(|(i, _)| hier.counts[*i] > 0)
        .map(|(i, &col)| (i, col))
        .collect();
    if visible.is_empty() || area.width == 0 {
        return (visible, Vec::new());
    }
    let usable_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width.saturating_sub(right_pad).max(1),
        height: area.height,
    };
    let mut constraints = Vec::with_capacity(visible.len().saturating_mul(2));
    for i in 0..visible.len() {
        if i > 0 {
            constraints.push(Constraint::Length(INTER_COL_GAP));
        }
        constraints.push(Constraint::Fill(1));
    }
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(usable_area);
    let rects = (0..visible.len()).map(|i| chunks[i * 2]).collect();
    (visible, rects)
}

fn compute_grid_card_rects(area: Rect, per_row: usize, right_pad: u16) -> Vec<Rect> {
    if per_row == 0 || area.width == 0 {
        return Vec::new();
    }
    let usable_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width.saturating_sub(right_pad).max(1),
        height: area.height,
    };
    let mut constraints = Vec::with_capacity(per_row.saturating_mul(2));
    for i in 0..per_row {
        if i > 0 {
            constraints.push(Constraint::Length(INTER_COL_GAP));
        }
        constraints.push(Constraint::Fill(1));
    }
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(usable_area);
    (0..per_row).map(|i| chunks[i * 2]).collect()
}

fn render_top_chrome(
    frame: &mut Frame,
    area: Rect,
    ctx: &BoardRenderCtx<'_>,
    hier: &BoardHierarchy,
    is_ltree: bool,
    hit_map: &mut UiHitMap,
) {
    let BoardRenderCtx {
        replica, view, th, ..
    } = *ctx;
    let active_total: usize = hier.counts.iter().sum();
    let mut left_spans = vec![Span::styled(
        " SESSION BOARD ",
        Style::default()
            .fg(to_ratatui_color(th.palette.accent_primary))
            .add_modifier(Modifier::BOLD),
    )];
    if view.board_only {
        left_spans.push(Span::styled(
            "--board ",
            th.tone_style(SemanticTone::AccentSecondary, true),
        ));
    }
    if hier.effective_show_parked {
        left_spans.push(Span::styled(
            format!("[PARKED ONLY · {}]", hier.parked_count),
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_tertiary))
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        let mode_pill = if is_ltree { "[L-Tree]" } else { "[Active]" };
        left_spans.push(Span::styled(
            format!("{active_total} active · "),
            th.muted_style(),
        ));
        left_spans.push(Span::styled(mode_pill, th.muted_style()));
    }

    if let Some(open_id) = view.viewed_session_id()
        && let Some(open_s) = replica.sessions.get(open_id)
    {
        let (repo_key, wt_opt) = board_folder_and_worktree(open_s);
        let slug = wt_opt.unwrap_or(repo_key);
        left_spans.push(Span::styled(
            format!(" · @{}", strip_ansi_and_controls(&slug)),
            th.tone_style(SemanticTone::HealthyGreen, false),
        ));
    }

    if view.board_filter_open || !view.board_filter_editor.text().is_empty() {
        let ftxt = format!("  /filter: {}", view.board_filter_editor.text());
        let fstyle = if view.board_filter_open {
            th.selected_style()
        } else {
            th.muted_style()
        };
        left_spans.push(Span::styled(ftxt, fstyle));
    }

    let toggle_txt = if hier.effective_show_parked {
        format!(" Active ({active_total}) [Alt+P] ")
    } else {
        format!(" Parked ({}) [Alt+P] ", hier.parked_count)
    };
    let toggle_st = if hier.effective_show_parked {
        if th.palette.no_bg {
            th.muted_style()
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.text_muted))
                .bg(to_ratatui_color(th.palette.modal_bg))
        }
    } else if hier.parked_count > 0 {
        if th.palette.no_bg {
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_tertiary))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_tertiary))
                .bg(to_ratatui_color(th.palette.modal_bg))
                .add_modifier(Modifier::BOLD)
        }
    } else {
        th.faint_style()
    };

    let m_txt = if view.board_margin_peek_open {
        " Margin ON [m] "
    } else {
        " Margin OFF [m] "
    };
    let m_st = if view.board_margin_peek_open {
        if th.palette.no_bg {
            th.tone_style(SemanticTone::AccentPrimary, true)
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_primary))
                .bg(to_ratatui_color(th.palette.modal_bg))
                .add_modifier(Modifier::BOLD)
        }
    } else if th.palette.no_bg {
        th.faint_style()
    } else {
        Style::default()
            .fg(to_ratatui_color(th.palette.text_faint))
            .bg(to_ratatui_color(th.palette.modal_bg))
    };

    let total_w = area.width as usize;
    let right_w = toggle_txt.width() + 1 + m_txt.width();
    let buf = frame.buffer_mut();
    buf.set_style(area, th.canvas_style());

    if total_w > right_w + 16 {
        let mut final_spans: Vec<Span<'static>> = Vec::new();
        let left_budget = total_w.saturating_sub(right_w + 1);
        let mut used_left = 0usize;
        for sp in left_spans {
            if used_left >= left_budget {
                break;
            }
            let sw = sp.content.width();
            if used_left + sw <= left_budget {
                used_left += sw;
                final_spans.push(sp);
            } else {
                let cut = trunc_to_width(sp.content.as_ref(), left_budget.saturating_sub(used_left));
                used_left += cut.width();
                final_spans.push(Span::styled(cut, sp.style));
                break;
            }
        }
        if used_left > 0 {
            Line::from(final_spans).render(
                Rect {
                    x: area.x,
                    y: area.y,
                    width: used_left.min(total_w) as u16,
                    height: 1,
                },
                buf,
            );
        }
        let toggle_x = area.right().saturating_sub(right_w as u16);
        let toggle_w = toggle_txt.width() as u16;
        Span::styled(toggle_txt, toggle_st).render(
            Rect {
                x: toggle_x,
                y: area.y,
                width: toggle_w,
                height: 1,
            },
            buf,
        );
        Span::styled(m_txt, m_st).render(
            Rect {
                x: toggle_x.saturating_add(toggle_w + 1),
                y: area.y,
                width: m_txt.width() as u16,
                height: 1,
            },
            buf,
        );
        if hier.parked_count > 0 || hier.effective_show_parked {
            hit_map.board_parked_toggle = Some(Rect {
                x: toggle_x,
                y: area.y,
                width: toggle_w,
                height: 1,
            });
        }
    } else {
        Line::from(left_spans).render(area, buf);
    }
}

fn render_winged_column_headers(
    frame: &mut Frame,
    header_y: u16,
    visible_cols: &[(usize, BoardColumn)],
    col_rects: &[Rect],
    hier: &BoardHierarchy,
    active_col: Option<BoardColumn>,
    th: &ThemeStyles,
) {
    let inactive_wing_style = th.rule_style(false);
    let canvas_st = th.canvas_style();
    let buf = frame.buffer_mut();
    for (idx, &(orig_ci, col)) in visible_cols.iter().enumerate() {
        let r = col_rects[idx];
        if r.width == 0 {
            continue;
        }
        let is_active = active_col == Some(col);
        let count = hier.counts[orig_ci];
        let w = r.width as usize;
        let col_fg = col_accent_color(col, th);
        let (label, wing_ch, wing_style, title_style) = if is_active {
            let lbl = if w <= 16 {
                format!(" ❯ {} ({}) ", col_slim_label(col), count)
            } else {
                format!(" ❯ {} ({}) ", col_full_label(col), count)
            };
            let mut st = Style::default().fg(col_fg).add_modifier(Modifier::BOLD);
            if !th.palette.no_bg {
                st = st.bg(to_ratatui_color(th.palette.canvas_bg));
            }
            (lbl, "━", st, st)
        } else {
            let lbl = if w <= 14 {
                format!(" {} ({}) ", col_slim_label(col), count)
            } else {
                format!(" {} ({}) ", col_full_label(col), count)
            };
            let tst = Style::default().fg(col_fg).add_modifier(Modifier::BOLD);
            (lbl, "─", inactive_wing_style, tst)
        };
        let label_cut = trunc_to_width(&label, w);
        let lw = label_cut.width();
        let rem = w.saturating_sub(lw);
        let left_wing = rem / 2;
        let row_rect = Rect {
            x: r.x,
            y: header_y,
            width: r.width,
            height: 1,
        };
        buf.set_style(row_rect, canvas_st);
        let label_x = r.x.saturating_add(left_wing as u16);
        let right_x = label_x.saturating_add(lw as u16);
        if left_wing > 0 {
            stamp_hline(buf, r.x, label_x, header_y, wing_ch, wing_style);
        }
        if lw > 0 {
            Span::styled(label_cut, title_style).render(
                Rect {
                    x: label_x,
                    y: header_y,
                    width: lw.min(w) as u16,
                    height: 1,
                },
                buf,
            );
        }
        if right_x < r.right() {
            stamp_hline(buf, right_x, r.right(), header_y, wing_ch, wing_style);
        }
    }
}

struct SwimlaneStyle {
    folded: bool,
    folded_count: usize,
    is_active: bool,
    pinned: bool,
    count_suffix: Option<usize>,
}

fn render_folder_swimlane(
    frame: &mut Frame,
    rect: Rect,
    repo_key: &str,
    opts: SwimlaneStyle,
    th: &ThemeStyles,
) {
    let SwimlaneStyle {
        folded,
        folded_count,
        is_active,
        pinned,
        count_suffix,
    } = opts;
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let clean_key = strip_ansi_and_controls(repo_key);
    let label = if folded {
        format!("▸ {clean_key}/ ({folded_count} folded)")
    } else if pinned {
        if let Some(n) = count_suffix {
            format!("▾ {clean_key}/ ({n}) (pinned)")
        } else {
            format!("▾ {clean_key}/ (pinned)")
        }
    } else if let Some(n) = count_suffix {
        format!("▾ {clean_key}/ ({n})")
    } else {
        format!("▾ {clean_key}/")
    };
    let w = rect.width as usize;
    let label_cut = trunc_to_width(&label, w);
    let lw = label_cut.width();
    let (lbl_st, rule_ch, rule_st) = if is_active {
        (
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_primary))
                .add_modifier(Modifier::BOLD),
            "━",
            Style::default().fg(active_lane_rule_color(th)),
        )
    } else {
        (
            Style::default()
                .fg(to_ratatui_color(th.palette.accent_tertiary))
                .add_modifier(Modifier::BOLD),
            "─",
            th.rule_style(false),
        )
    };
    let buf = frame.buffer_mut();
    buf.set_style(rect, th.canvas_style());
    if lw > 0 {
        Span::styled(label_cut, lbl_st).render(
            Rect {
                x: rect.x,
                y: rect.y,
                width: lw.min(w) as u16,
                height: 1,
            },
            buf,
        );
    }
    let rule_x = rect.x.saturating_add(lw as u16).saturating_add(1);
    if rule_x < rect.right() {
        stamp_hline(buf, rule_x, rect.right(), rect.y, rule_ch, rule_st);
    }
}

fn card_line_2_text(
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
            let btitle = replica
                .sessions
                .get(first_blocker)
                .map(|bs| {
                    board_worktree_tag(bs)
                        .map(|wt| strip_ansi_and_controls(&wt))
                        .unwrap_or_else(|| board_card_title(bs))
                })
                .unwrap_or_else(|| strip_ansi_and_controls(first_blocker.as_str()));
            Some(format!("waits on {btitle}"))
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
    show_folder_tag: bool,
    ctx: &BoardRenderCtx<'_>,
) {
    let BoardRenderCtx {
        replica,
        view,
        visual_ids,
        th,
        now_ms,
    } = *ctx;
    if rect.width < 6 || rect.height < 1 {
        return;
    }
    let is_cursor = view.board_cursor_id.as_ref() == Some(&s.id);
    let is_visual = visual_ids.contains(&s.id);
    let urgent = card_is_urgent(s);
    let w = rect.width as usize;
    let inner_w = w.saturating_sub(3);
    let title_src = board_card_title(s);
    let (badge_txt, badge_style) = card_phase_badge(s, now_ms, th);
    let (repo_key, wt_opt) = board_folder_and_worktree(s);
    let wt_tag = wt_opt.map(|wt| format!("@{}", strip_ansi_and_controls(&wt)));

    let (base_style, bar_ch, bar_fg) = if is_cursor {
        let st = if th.palette.no_bg {
            th.selected_style()
        } else {
            Style::default()
                .fg(to_ratatui_color(th.palette.text_primary))
                .bg(focus_body_bg(th))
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

    let buf = frame.buffer_mut();
    let l1_rect = Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: 1,
    };

    // Line 1: uniform solid ribbon on cursor (no dark inset cutout box), title + badge.
    if is_cursor {
        let l1_base = ribbon_style(th);
        buf.set_style(l1_rect, l1_base);
        let heavy_txt = if s.triage.heavy_next { "[1ST] " } else { "" };
        let heavy_w = heavy_txt.width();
        let badge_w = badge_txt.width();
        let show_badge = inner_w > heavy_w + badge_w + 5;
        let title_budget = inner_w
            .saturating_sub(heavy_w + if show_badge { badge_w + 1 } else { 0 });
        let title_cut = truncate_chars(&title_src, title_budget);
        let mut l1_spans = vec![Span::styled("❯ ", l1_base)];
        if s.triage.heavy_next {
            l1_spans.push(Span::styled(heavy_txt, l1_base));
        }
        l1_spans.push(Span::styled(title_cut, l1_base));
        Line::from(l1_spans).render(l1_rect, buf);
        if show_badge {
            let bx = rect.x.saturating_add(2 + inner_w.saturating_sub(badge_w) as u16);
            Span::styled(badge_txt, l1_base).render(
                Rect {
                    x: bx,
                    y: rect.y,
                    width: (badge_w as u16).min(rect.right().saturating_sub(bx)),
                    height: 1,
                },
                buf,
            );
        }
    } else {
        buf.set_style(l1_rect, base_style);
        let heavy_w = if s.triage.heavy_next { 6 } else { 0 };
        let badge_w = badge_txt.width();
        let show_badge = inner_w > heavy_w + badge_w + 5;
        let title_budget = inner_w
            .saturating_sub(heavy_w + if show_badge { badge_w + 1 } else { 0 });
        let title_cut = truncate_chars(&title_src, title_budget);
        let title_style = if is_visual || urgent {
            base_style.add_modifier(Modifier::BOLD)
        } else {
            base_style.fg(to_ratatui_color(th.palette.text_muted))
        };
        let mut l1_spans = vec![bar.clone(), Span::styled(" ", base_style)];
        if s.triage.heavy_next {
            l1_spans.push(Span::styled("[1ST]", heavy_badge_style(base_style, th)));
            l1_spans.push(Span::styled(" ", base_style));
        }
        l1_spans.push(Span::styled(title_cut, title_style));
        Line::from(l1_spans).render(l1_rect, buf);
        if show_badge {
            let mut bs = if let Some(bg) = base_style.bg {
                badge_style.bg(bg)
            } else {
                badge_style
            };
            if is_visual && th.palette.no_bg {
                bs = bs.add_modifier(Modifier::REVERSED);
            }
            let bx = rect.x.saturating_add(2 + inner_w.saturating_sub(badge_w) as u16);
            Span::styled(badge_txt, bs).render(
                Rect {
                    x: bx,
                    y: rect.y,
                    width: (badge_w as u16).min(rect.right().saturating_sub(bx)),
                    height: 1,
                },
                buf,
            );
        }
    }

    if rect.height < 2 {
        return;
    }

    // Line 2: optional @worktree + diag:{N} + tasks/detail (+ right-aligned repo/ when room permits).
    let (l2_main, diag_opt) = card_line_2_text(s, col, replica);
    let wt_len = wt_tag
        .as_ref()
        .map_or(0, |wt| wt.width() + if diag_opt.is_some() || !l2_main.is_empty() { 3 } else { 0 });
    let diag_len = diag_opt
        .as_ref()
        .map_or(0, |d| d.width() + if !l2_main.is_empty() { 3 } else { 0 });
    let left_natural_w = wt_len + diag_len + l2_main.width();
    let folder_tag = (is_cursor && show_folder_tag && inner_w >= 26)
        .then(|| {
            let rk = strip_ansi_and_controls(&repo_key);
            let candidate = trunc_to_width(&format!("{rk}/"), (inner_w / 2).max(6));
            (left_natural_w + candidate.width() + 2 <= inner_w).then_some(candidate)
        })
        .flatten();
    let tag_reserve = folder_tag.as_ref().map_or(0, |t| t.width() + 2);
    let mut rem = inner_w.saturating_sub(tag_reserve);
    let mut l2_spans = vec![bar, Span::styled(" ", base_style)];

    if let Some(wt) = wt_tag
        && rem > 1
    {
        let wt_cut = trunc_to_width(&wt, rem);
        let ww = wt_cut.width();
        rem = rem.saturating_sub(ww);
        let wt_st = if is_cursor && th.palette.no_bg {
            base_style
        } else {
            base_style.fg(to_ratatui_color(th.palette.accent_tertiary))
        };
        l2_spans.push(Span::styled(wt_cut, wt_st));
        if (diag_opt.is_some() || !l2_main.is_empty()) && rem > 3 {
            let sep_st = if is_cursor {
                base_style.fg(to_ratatui_color(th.palette.text_muted))
            } else {
                base_style.fg(to_ratatui_color(th.palette.text_faint))
            };
            l2_spans.push(Span::styled(" · ", sep_st));
            rem = rem.saturating_sub(3);
        }
    }
    if let Some(diag) = diag_opt
        && rem > 0
    {
        let d_cut = trunc_to_width(&diag, rem);
        let dw = d_cut.width();
        rem = rem.saturating_sub(dw);
        let ds = base_style
            .fg(th.tone_color(SemanticTone::CriticalRed))
            .add_modifier(Modifier::BOLD);
        l2_spans.push(Span::styled(d_cut, ds));
        if !l2_main.is_empty() && rem > 3 {
            let sep_st = if is_cursor {
                base_style
            } else {
                base_style.fg(to_ratatui_color(th.palette.text_muted))
            };
            l2_spans.push(Span::styled(" · ", sep_st));
            rem = rem.saturating_sub(3);
        }
    }
    if !l2_main.is_empty() && rem > 0 {
        let m_cut = truncate_chars(&l2_main, rem);
        let ms = if is_cursor {
            base_style
        } else if is_visual {
            base_style.fg(to_ratatui_color(th.palette.text_muted))
        } else {
            base_style
                .fg(to_ratatui_color(th.palette.text_faint))
                .add_modifier(Modifier::DIM)
        };
        l2_spans.push(Span::styled(m_cut, ms));
    }
    let l2_rect = Rect {
        x: rect.x,
        y: rect.y + 1,
        width: rect.width,
        height: 1,
    };
    buf.set_style(l2_rect, base_style);
    Line::from(l2_spans).render(l2_rect, buf);
    if let Some(ftag) = folder_tag {
        let fw = ftag.width();
        let mut fst = base_style
            .fg(to_ratatui_color(th.palette.accent_tertiary))
            .add_modifier(Modifier::BOLD);
        if is_cursor && th.palette.no_bg {
            fst = fst.add_modifier(Modifier::REVERSED);
        }
        let fx = rect.x.saturating_add(2 + inner_w.saturating_sub(fw) as u16);
        Span::styled(ftag, fst).render(
            Rect {
                x: fx,
                y: l2_rect.y,
                width: (fw as u16).min(rect.right().saturating_sub(fx)),
                height: 1,
            },
            buf,
        );
    }
}

fn cell_is_free(x: u16, y: u16, bounds: Rect, card_rects: &[Rect]) -> bool {
    if x < bounds.x
        || x >= bounds.x.saturating_add(bounds.width)
        || y < bounds.y
        || y >= bounds.y.saturating_add(bounds.height)
    {
        return false;
    }
    !card_rects.iter().any(|r| {
        x >= r.x
            && x < r.x.saturating_add(r.width)
            && y >= r.y
            && y < r.y.saturating_add(r.height)
    })
}

fn stamp_symbol(buf: &mut Buffer, x: u16, y: u16, sym: &str, style: Style) {
    if x < buf.area.width && y < buf.area.height {
        let cell = &mut buf[(x, y)];
        cell.set_symbol(sym);
        cell.set_style(style);
    }
}

fn stamp_hline(buf: &mut Buffer, x_start: u16, x_end: u16, y: u16, sym: &str, style: Style) {
    if y >= buf.area.height {
        return;
    }
    let end = x_end.min(buf.area.width);
    for x in x_start..end {
        let cell = &mut buf[(x, y)];
        cell.set_symbol(sym);
        cell.set_style(style);
    }
}

struct ConnectorGrid<'a> {
    card_bounds: Rect,
    visible_cols: &'a [(usize, BoardColumn)],
    col_rects: &'a [Rect],
    card_rects: &'a [Rect],
    arrow_fg: Color,
}

fn stamp_repo_connectors(
    frame: &mut Frame,
    grid: &ConnectorGrid<'_>,
    repo: &BoardRepoSection,
    repo_first_subrow_y: i32,
) {
    let ConnectorGrid {
        card_bounds,
        visible_cols,
        col_rects,
        card_rects,
        arrow_fg,
    } = *grid;
    let mut orig_to_vis = [None::<usize>; 5];
    for (vis_idx, &(orig_ci, _)) in visible_cols.iter().enumerate() {
        if orig_ci < 5 {
            orig_to_vis[orig_ci] = Some(vis_idx);
        }
    }
    let arrow_style = Style::default().fg(arrow_fg);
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
                let (Some(v_from), Some(v_to)) = (orig_to_vis[from_col], orig_to_vis[to_col]) else {
                    continue;
                };
                if v_from >= v_to {
                    continue;
                }
                let arrow_y_i = repo_first_subrow_y + (subrow as i32) * i32::from(SUBROW_STRIDE);
                if arrow_y_i < i32::from(card_bounds.top())
                    || arrow_y_i >= i32::from(card_bounds.bottom())
                {
                    continue;
                }
                let ay = arrow_y_i as u16;
                let x_start = col_rects[v_from].right();
                let x_end = col_rects[v_to].left();
                if x_end <= x_start {
                    continue;
                }
                let tip_x = x_end.saturating_sub(1);
                for x in x_start..tip_x {
                    if cell_is_free(x, ay, card_bounds, card_rects) {
                        stamp_symbol(buf, x, ay, "─", arrow_style);
                    }
                }
                if cell_is_free(tip_x, ay, card_bounds, card_rects) {
                    stamp_symbol(buf, tip_x, ay, "▸", arrow_style.add_modifier(Modifier::BOLD));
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
                let Some(v_to) = orig_to_vis[to_col] else {
                    continue;
                };
                let from_y_i =
                    repo_first_subrow_y + (from_subrow as i32) * i32::from(SUBROW_STRIDE);
                let to_y_i = repo_first_subrow_y + (to_subrow as i32) * i32::from(SUBROW_STRIDE);
                let tip_x = col_rects[v_to].left().saturating_sub(1);
                let gutter_x = col_rects[v_to].left().saturating_sub(2);
                if to_y_i > from_y_i {
                    for y_i in (from_y_i + 1)..to_y_i {
                        if y_i >= i32::from(card_bounds.top())
                            && y_i < i32::from(card_bounds.bottom())
                        {
                            let y = y_i as u16;
                            if cell_is_free(gutter_x, y, card_bounds, card_rects) {
                                stamp_symbol(buf, gutter_x, y, "│", arrow_style);
                            }
                        }
                    }
                    if to_y_i >= i32::from(card_bounds.top())
                        && to_y_i < i32::from(card_bounds.bottom())
                    {
                        let ty = to_y_i as u16;
                        if gutter_x < tip_x
                            && cell_is_free(gutter_x, ty, card_bounds, card_rects)
                        {
                            stamp_symbol(buf, gutter_x, ty, "╰", arrow_style);
                        }
                        if cell_is_free(tip_x, ty, card_bounds, card_rects) {
                            stamp_symbol(
                                buf,
                                tip_x,
                                ty,
                                "▸",
                                arrow_style.add_modifier(Modifier::BOLD),
                            );
                        }
                    }
                } else if to_y_i >= i32::from(card_bounds.top())
                    && to_y_i < i32::from(card_bounds.bottom())
                {
                    let ty = to_y_i as u16;
                    if cell_is_free(tip_x, ty, card_bounds, card_rects) {
                        stamp_symbol(
                            buf,
                            tip_x,
                            ty,
                            "▸",
                            arrow_style.add_modifier(Modifier::BOLD),
                        );
                    }
                }
            }
        }
    }
}

fn find_cursor_virtual_paired(
    hier: &BoardHierarchy,
    cursor_id: Option<&SessionId>,
) -> (Option<(u16, u16)>, Option<u16>) {
    let Some(cid) = cursor_id else {
        return (None, None);
    };
    let mut y = 0u16;
    for repo in &hier.repos {
        let hdr_y = y;
        y = y.saturating_add(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });
        if !repo.folded {
            for sr in &repo.subrows {
                if sr.cells.iter().any(|c| c.as_ref() == Some(cid)) {
                    return (Some((y, CARD_HEIGHT)), Some(hdr_y));
                }
                y = y.saturating_add(SUBROW_STRIDE);
            }
        }
    }
    (None, None)
}

fn find_cursor_virtual_parked(
    hier: &BoardHierarchy,
    cursor_id: Option<&SessionId>,
    per_row: usize,
) -> (Option<(u16, u16)>, Option<u16>) {
    let Some(cid) = cursor_id else {
        return (None, None);
    };
    let stride = per_row.max(1);
    let mut y = 0u16;
    for repo in &hier.repos {
        let hdr_y = y;
        y = y.saturating_add(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });
        if !repo.folded {
            for chunk in repo.parked_cards.chunks(stride) {
                if chunk.iter().any(|pid| pid == cid) {
                    return (Some((y, CARD_HEIGHT)), Some(hdr_y));
                }
                y = y.saturating_add(SUBROW_STRIDE);
            }
        }
    }
    (None, None)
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
    hdr_top: Option<u16>,
    viewport_h: u16,
) -> u16 {
    let Some((top, h)) = cursor_range else {
        return requested_scroll;
    };
    let bottom = top.saturating_add(h);
    let want_top = match hdr_top {
        Some(hy) if bottom.saturating_sub(hy) <= viewport_h => hy,
        _ => top,
    };
    let mut scroll = requested_scroll;
    if want_top < scroll {
        scroll = want_top;
    } else if bottom > scroll.saturating_add(viewport_h) {
        scroll = bottom.saturating_sub(viewport_h);
    }
    scroll
}

fn paired_total_virtual_height(hier: &BoardHierarchy) -> u16 {
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });
        if !repo.folded {
            y = y.saturating_add((repo.subrows.len() as u16).saturating_mul(SUBROW_STRIDE));
        }
    }
    y
}

fn parked_total_virtual_height(hier: &BoardHierarchy, per_row: usize) -> u16 {
    let stride = per_row.max(1);
    let mut y = 0u16;
    for repo in &hier.repos {
        y = y.saturating_add(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });
        if !repo.folded {
            let rows = repo.parked_cards.chunks(stride).len() as u16;
            y = y.saturating_add(rows.saturating_mul(SUBROW_STRIDE));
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
    visible_cols: &[(usize, BoardColumn)],
    col_rects: &[Rect],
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
    let right_pad = if hit_map.board_margin_docked { 1 } else { 0 };
    if visible_cols.is_empty() {
        let msg = if hier.parked_count > 0 {
            "No active sessions — press Alt+P to view parked"
        } else {
            "No active sessions"
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc_to_width(msg, body_area.width as usize),
                th.muted_style(),
            )))
            .style(th.canvas_style()),
            body_area,
        );
        return;
    }

    let lane_w = body_area.width.saturating_sub(right_pad).max(1);
    let total_h = paired_total_virtual_height(hier);
    let max_scroll = total_h.saturating_sub(body_area.height);
    let (cursor_range, cursor_hdr_vy) =
        find_cursor_virtual_paired(hier, view.board_cursor_id.as_ref());
    let mut scroll_y = if view.board_scroll_follow_cursor {
        effective_scroll_for_cursor(
            view.board_scroll_y,
            cursor_range,
            cursor_hdr_vy,
            body_area.height,
        )
        .min(max_scroll)
    } else {
        view.board_scroll_y.min(max_scroll)
    };

    let active_repo_key = cursor_repo_key(hier, view.board_cursor_id.as_ref());
    let mut sticky = body_area.height >= 3
        && active_repo_key.is_some()
        && cursor_hdr_vy.is_some_and(|hy| hy < scroll_y);
    if sticky {
        let eff_h = body_area.height.saturating_sub(1);
        let eff_max = total_h.saturating_sub(eff_h);
        if view.board_scroll_follow_cursor {
            scroll_y = effective_scroll_for_cursor(scroll_y, cursor_range, None, eff_h).min(eff_max);
        } else {
            scroll_y = scroll_y.min(eff_max);
        }
        sticky = cursor_hdr_vy.is_some_and(|hy| hy < scroll_y);
        hit_map.board_max_scroll_y = eff_max;
    } else {
        hit_map.board_max_scroll_y = max_scroll;
    }
    hit_map.board_rendered_scroll_y = scroll_y;

    let card_top = if sticky {
        body_area.top().saturating_add(1)
    } else {
        body_area.top()
    };
    let card_bounds = Rect {
        x: body_area.x,
        y: card_top,
        width: lane_w,
        height: body_area.bottom().saturating_sub(card_top),
    };

    if sticky && let Some(ark) = active_repo_key {
        let pin_rect = Rect {
            x: body_area.x,
            y: body_area.top(),
            width: lane_w,
            height: 1,
        };
        render_folder_swimlane(
            frame,
            pin_rect,
            ark,
            SwimlaneStyle {
                folded: false,
                folded_count: 0,
                is_active: true,
                pinned: true,
                count_suffix: None,
            },
            th,
        );
        hit_map.board_repos.push((pin_rect, ark.to_string()));
    }

    let mut orig_to_vis = [None::<usize>; 5];
    for (vis_idx, &(orig_ci, _)) in visible_cols.iter().enumerate() {
        if orig_ci < 5 {
            orig_to_vis[orig_ci] = Some(vis_idx);
        }
    }

    let mut pending_connectors: Vec<(&BoardRepoSection, i32)> = Vec::new();
    let mut v_y = 0i32;
    let body_top_i = i32::from(card_top);
    let body_bot_i = i32::from(body_area.bottom());

    for repo in &hier.repos {
        let header_sy = body_top_i + v_y - i32::from(scroll_y);
        if header_sy >= body_top_i && header_sy < body_bot_i {
            let gy = header_sy as u16;
            let hidden_n = repo
                .subrows
                .iter()
                .flat_map(|r| r.cells.iter().flatten())
                .count();
            let hdr_rect = Rect {
                x: body_area.x,
                y: gy,
                width: lane_w,
                height: 1,
            };
            let is_active_repo = active_repo_key == Some(repo.repo_key.as_str());
            render_folder_swimlane(
                frame,
                hdr_rect,
                &repo.repo_key,
                SwimlaneStyle {
                    folded: repo.folded,
                    folded_count: hidden_n,
                    is_active: is_active_repo,
                    pinned: false,
                    count_suffix: None,
                },
                th,
            );
            hit_map.board_repos.push((hdr_rect, repo.repo_key.clone()));
        }
        v_y += i32::from(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });

        if !repo.folded {
            let repo_first_subrow_sy = body_top_i + v_y - i32::from(scroll_y);
            if !repo.connectors.is_empty() {
                pending_connectors.push((repo, repo_first_subrow_sy));
            }
            for sr in &repo.subrows {
                let sy = body_top_i + v_y - i32::from(scroll_y);
                if sy >= body_top_i && sy + i32::from(CARD_HEIGHT) <= body_bot_i {
                    for (orig_ci, cell) in sr.cells.iter().enumerate() {
                        let Some(sid) = cell.as_ref() else {
                            continue;
                        };
                        let Some(vis_ci) = orig_to_vis[orig_ci] else {
                            continue;
                        };
                        let Some(s) = replica.sessions.get(sid) else {
                            continue;
                        };
                        let card_rect = Rect {
                            x: col_rects[vis_ci].x,
                            y: sy as u16,
                            width: col_rects[vis_ci].width,
                            height: CARD_HEIGHT,
                        };
                        render_board_card(
                            frame,
                            card_rect,
                            s,
                            BOARD_MAIN_COLUMNS[orig_ci],
                            true,
                            ctx,
                        );
                        hit_map
                            .board_cards
                            .push((card_rect, BOARD_MAIN_COLUMNS[orig_ci], sid.clone()));
                    }
                }
                v_y += i32::from(SUBROW_STRIDE);
            }
        }
    }

    let card_rects: Vec<Rect> = hit_map.board_cards.iter().map(|(r, _, _)| *r).collect();
    let grid = ConnectorGrid {
        card_bounds,
        visible_cols,
        col_rects,
        card_rects: &card_rects,
        arrow_fg: to_ratatui_color(th.palette.accent_tertiary),
    };
    for (repo, first_sy) in pending_connectors {
        stamp_repo_connectors(frame, &grid, repo, first_sy);
    }
}

fn render_parked_grid_body(
    frame: &mut Frame,
    body_area: Rect,
    hier: &BoardHierarchy,
    right_pad: u16,
    ctx: &BoardRenderCtx<'_>,
    hit_map: &mut UiHitMap,
) {
    let BoardRenderCtx {
        replica,
        view,
        th,
        ..
    } = *ctx;
    let lane_w = body_area.width.saturating_sub(right_pad).max(1);
    let per_row = ((lane_w as usize) / 34).clamp(1, 3);
    hit_map.board_parked_per_row = per_row;

    if hier.repos.is_empty() || hier.parked_count == 0 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc_to_width("No parked sessions", lane_w as usize),
                th.muted_style(),
            )))
            .style(th.canvas_style()),
            body_area,
        );
        return;
    }

    let card_col_rects = compute_grid_card_rects(body_area, per_row, right_pad);
    let total_h = parked_total_virtual_height(hier, per_row);
    let max_scroll = total_h.saturating_sub(body_area.height);
    let (cursor_range, cursor_hdr_vy) =
        find_cursor_virtual_parked(hier, view.board_cursor_id.as_ref(), per_row);
    let mut scroll_y = if view.board_scroll_follow_cursor {
        effective_scroll_for_cursor(
            view.board_scroll_y,
            cursor_range,
            cursor_hdr_vy,
            body_area.height,
        )
        .min(max_scroll)
    } else {
        view.board_scroll_y.min(max_scroll)
    };

    let active_repo_key = cursor_repo_key(hier, view.board_cursor_id.as_ref());
    let mut sticky = body_area.height >= 3
        && active_repo_key.is_some()
        && cursor_hdr_vy.is_some_and(|hy| hy < scroll_y);
    if sticky {
        let eff_h = body_area.height.saturating_sub(1);
        let eff_max = total_h.saturating_sub(eff_h);
        if view.board_scroll_follow_cursor {
            scroll_y = effective_scroll_for_cursor(scroll_y, cursor_range, None, eff_h).min(eff_max);
        } else {
            scroll_y = scroll_y.min(eff_max);
        }
        sticky = cursor_hdr_vy.is_some_and(|hy| hy < scroll_y);
        hit_map.board_max_scroll_y = eff_max;
    } else {
        hit_map.board_max_scroll_y = max_scroll;
    }
    hit_map.board_rendered_scroll_y = scroll_y;

    let card_top = if sticky {
        body_area.top().saturating_add(1)
    } else {
        body_area.top()
    };

    if sticky && let Some(ark) = active_repo_key {
        let count = hier
            .repos
            .iter()
            .find(|r| r.repo_key == ark)
            .map(|r| r.parked_cards.len());
        let pin_rect = Rect {
            x: body_area.x,
            y: body_area.top(),
            width: lane_w,
            height: 1,
        };
        render_folder_swimlane(
            frame,
            pin_rect,
            ark,
            SwimlaneStyle {
                folded: false,
                folded_count: 0,
                is_active: true,
                pinned: true,
                count_suffix: count,
            },
            th,
        );
        hit_map.board_repos.push((pin_rect, ark.to_string()));
    }

    let mut v_y = 0i32;
    let body_top_i = i32::from(card_top);
    let body_bot_i = i32::from(body_area.bottom());

    for repo in &hier.repos {
        let header_sy = body_top_i + v_y - i32::from(scroll_y);
        if header_sy >= body_top_i && header_sy < body_bot_i {
            let hdr_rect = Rect {
                x: body_area.x,
                y: header_sy as u16,
                width: lane_w,
                height: 1,
            };
            let is_active_repo = active_repo_key == Some(repo.repo_key.as_str());
            render_folder_swimlane(
                frame,
                hdr_rect,
                &repo.repo_key,
                SwimlaneStyle {
                    folded: repo.folded,
                    folded_count: repo.parked_cards.len(),
                    is_active: is_active_repo,
                    pinned: false,
                    count_suffix: Some(repo.parked_cards.len()),
                },
                th,
            );
            hit_map.board_repos.push((hdr_rect, repo.repo_key.clone()));
        }
        v_y += i32::from(if repo.folded { 1 } else { FOLDER_HDR_STRIDE });

        if !repo.folded {
            for chunk in repo.parked_cards.chunks(per_row) {
                let sy = body_top_i + v_y - i32::from(scroll_y);
                if sy >= body_top_i && sy + i32::from(CARD_HEIGHT) <= body_bot_i {
                    for (ci, pid) in chunk.iter().enumerate() {
                        let Some(s) = replica.sessions.get(pid) else {
                            continue;
                        };
                        let card_rect = Rect {
                            x: card_col_rects[ci].x,
                            y: sy as u16,
                            width: card_col_rects[ci].width,
                            height: CARD_HEIGHT,
                        };
                        render_board_card(frame, card_rect, s, BoardColumn::Parked, false, ctx);
                        hit_map
                            .board_cards
                            .push((card_rect, BoardColumn::Parked, pid.clone()));
                    }
                }
                v_y += i32::from(SUBROW_STRIDE);
            }
        }
    }
}

fn render_ltree_body(
    frame: &mut Frame,
    body_area: Rect,
    hier: &BoardHierarchy,
    right_pad: u16,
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
    let lane_w = body_area.width.saturating_sub(right_pad).max(1);
    let total_h = ltree_total_virtual_height(hier);
    let max_scroll = total_h.saturating_sub(body_area.height);
    let scroll_y = if view.board_scroll_follow_cursor {
        let cursor_range = find_cursor_virtual_y_ltree(hier, view.board_cursor_id.as_ref());
        effective_scroll_for_cursor(view.board_scroll_y, cursor_range, None, body_area.height)
            .min(max_scroll)
    } else {
        view.board_scroll_y.min(max_scroll)
    };
    hit_map.board_rendered_scroll_y = scroll_y;
    hit_map.board_max_scroll_y = max_scroll;
    let active_repo_key = cursor_repo_key(hier, view.board_cursor_id.as_ref());
    let body_top = i32::from(body_area.top());
    let body_bot = i32::from(body_area.bottom());
    let mut v_y = 0i32;

    for repo in &hier.repos {
        let h_sy = body_top + v_y - i32::from(scroll_y);
        if h_sy >= body_top && h_sy < body_bot {
            let hdr_rect = Rect {
                x: body_area.x,
                y: h_sy as u16,
                width: lane_w,
                height: 1,
            };
            let is_active_repo = active_repo_key == Some(repo.repo_key.as_str());
            render_folder_swimlane(
                frame,
                hdr_rect,
                &repo.repo_key,
                SwimlaneStyle {
                    folded: repo.folded,
                    folded_count: repo.ltree_nodes.len(),
                    is_active: is_active_repo,
                    pinned: false,
                    count_suffix: None,
                },
                th,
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
                    width: lane_w,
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
                let tag = col_ltree_tag(node.col);
                let (badge_txt, badge_style) = card_phase_badge(s, now_ms, th);
                let tasks_txt = if s.margin_preview.steps_total > 0 {
                    format!(" · {} tasks", s.margin_preview.steps_total)
                } else {
                    String::new()
                };
                let wt_suffix =
                    board_worktree_tag(s).map(|wt| format!(" · @{}", strip_ansi_and_controls(&wt)));
                let goal_src = board_card_title(s);
                let w = row_rect.width as usize;
                let lead_style = match lead_fg {
                    Some(fg) if is_visual => base_style.fg(fg).add_modifier(Modifier::BOLD),
                    Some(fg) => base_style.fg(fg),
                    None => base_style,
                };
                let mut spans = if is_cursor {
                    vec![
                        Span::styled(lead_ch, lead_style),
                        Span::styled(indent, base_style),
                        Span::styled(format!("{tag} "), base_style),
                    ]
                } else {
                    vec![
                        Span::styled(lead_ch, lead_style),
                        Span::styled(
                            indent,
                            base_style.fg(to_ratatui_color(th.palette.accent_tertiary)),
                        ),
                        Span::styled(
                            format!("{tag} "),
                            base_style.fg(col_accent_color(node.col, th)),
                        ),
                    ]
                };
                if s.triage.heavy_next {
                    if is_cursor {
                        spans.push(Span::styled("[1ST] ", base_style));
                    } else {
                        spans.push(Span::styled("[1ST]", heavy_badge_style(base_style, th)));
                        spans.push(Span::styled(" ", base_style));
                    }
                }
                let used: usize = spans.iter().map(|sp| sp.content.width()).sum();
                let right_reserve = badge_txt.width() + tasks_txt.width() + 2;
                let goal_w = w.saturating_sub(used + right_reserve + 1);
                if goal_w > 3 {
                    let gc = truncate_chars(&goal_src, goal_w);
                    let goal_st = if is_cursor || is_visual || urgent {
                        base_style
                    } else {
                        base_style.fg(to_ratatui_color(th.palette.text_muted))
                    };
                    spans.push(Span::styled(gc, goal_st));
                }
                if let Some(wt_txt) = wt_suffix {
                    let used_wt: usize = spans.iter().map(|sp| sp.content.width()).sum();
                    if used_wt + wt_txt.width() + right_reserve < w {
                        let wt_st = if is_cursor {
                            base_style
                        } else {
                            base_style.fg(to_ratatui_color(th.palette.accent_tertiary))
                        };
                        spans.push(Span::styled(wt_txt, wt_st));
                    }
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
                if w > used_now + badge_txt.width() + 1 {
                    let pad = w.saturating_sub(used_now + badge_txt.width() + 1);
                    if pad > 0 {
                        spans.push(Span::styled(" ".repeat(pad), base_style));
                    }
                    let bs = if is_cursor {
                        base_style
                    } else if let Some(bg) = base_style.bg {
                        badge_style.bg(bg)
                    } else {
                        badge_style
                    };
                    spans.push(Span::styled(badge_txt, bs));
                }
                let mut padded =
                    pad_board_line(Line::from(spans), w, base_style, th.palette.no_bg, true);
                if !is_cursor && s.triage.heavy_next {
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

fn render_margin_dock_sidebar(
    frame: &mut Frame,
    div_rect: Rect,
    margin_area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
) {
    let buf = frame.buffer_mut();
    let rule_st = th.rule_style(false);
    for y in div_rect.y..div_rect.bottom() {
        stamp_symbol(buf, div_rect.x, y, "│", rule_st);
    }
    if margin_area.height < 4 || margin_area.width < 12 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(margin_area);

    // Body uses 1-col left pad after divider and 0-col right pad so text uses full space to right edge.
    let body_rect = Rect {
        x: chunks[2].x.saturating_add(1),
        y: chunks[2].y,
        width: chunks[2].width.saturating_sub(1),
        height: chunks[2].height,
    };
    let inner_w = body_rect.width as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(cursor_id) = view.board_cursor_id.as_ref() {
        let session = replica.sessions.get(cursor_id);
        let session_title = session.map(|s| s.title.as_str());
        let cursor_poteto_mode = session.is_some_and(|s| s.poteto_mode);
        if let Some(s) = session {
            let ctx_txt = display_session_context(s);
            lines.push(Line::from(Span::styled(
                trunc_to_width(&ctx_txt, inner_w),
                Style::default()
                    .fg(to_ratatui_color(th.palette.accent_tertiary))
                    .add_modifier(Modifier::BOLD),
            )));
            let model_txt = strip_ansi_and_controls(&s.model_name);
            if !model_txt.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    trunc_to_width(&model_txt, inner_w),
                    th.faint_style(),
                )));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                th.rule_style(false),
            )));
        }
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
        let workspace = session.map(|s| {
            crate::queries::sessions::resolve_workspace_display_for_session(
                s,
                view.home_dir.as_deref(),
                view.is_remote,
            )
        });
        lines.extend(build_margin_summary_lines(
            cached_margin,
            MarginRenderOpts {
                inner_width: inner_w.max(8),
                plan_cap: None,
                in_modal: false,
                session_title,
                poteto_mode: cursor_poteto_mode,
                workspace: workspace.as_ref(),
            },
            Vec::new(),
            None,
            th,
        ));
    } else {
        lines.push(Line::from(Span::styled("No selection", th.muted_style())));
    }

    let wrap_w = inner_w.max(1);
    let mut needs_wrap = false;
    let wrapped_rows: usize = lines
        .iter()
        .map(|line| {
            if line.width() <= wrap_w {
                1
            } else {
                needs_wrap = true;
                wrap_display_width(&line_plain_text(line), wrap_w, usize::MAX)
                    .len()
                    .max(1)
            }
        })
        .sum();
    let max_scroll = wrapped_rows.saturating_sub(body_rect.height as usize);
    let scroll = (view.board_margin_scroll as usize).min(max_scroll);

    let hint = if max_scroll > 0 {
        "↕ ^d/^u m hide"
    } else {
        "m hide"
    };
    let hdr_w = chunks[0].width as usize;
    let title_txt = " Margin";
    let buf = frame.buffer_mut();
    let canvas_st = th.canvas_style();
    buf.set_style(chunks[0], canvas_st);
    Span::styled(
        title_txt,
        Style::default()
            .fg(to_ratatui_color(th.palette.accent_primary))
            .add_modifier(Modifier::BOLD),
    )
    .render(
        Rect {
            x: chunks[0].x,
            y: chunks[0].y,
            width: title_txt.width().min(hdr_w) as u16,
            height: 1,
        },
        buf,
    );
    if hdr_w > title_txt.width() + hint.width() {
        let hw = hint.width() as u16;
        Span::styled(hint, th.muted_style()).render(
            Rect {
                x: chunks[0].right().saturating_sub(hw),
                y: chunks[0].y,
                width: hw,
                height: 1,
            },
            buf,
        );
    }
    buf.set_style(chunks[1], canvas_st);
    stamp_hline(
        buf,
        chunks[1].x,
        chunks[1].right(),
        chunks[1].y,
        "─",
        th.rule_style(false),
    );
    let para = Paragraph::new(lines)
        .scroll((scroll as u16, 0))
        .style(canvas_st);
    if needs_wrap {
        frame.render_widget(para.wrap(Wrap { trim: false }), body_rect);
    } else {
        frame.render_widget(para, body_rect);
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
    let ctx_slug = session
        .map(display_session_context)
        .unwrap_or_else(|| strip_ansi_and_controls(cursor_id.as_str()));
    let title = format!("Margin Overview · {ctx_slug}");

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

    let cursor_poteto_mode = replica
        .sessions
        .get(cursor_id)
        .is_some_and(|s| s.poteto_mode);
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
    let wrap_w = inner_w.max(1);
    let wrapped_rows: usize = lines
        .iter()
        .map(|line| {
            if line.width() <= wrap_w {
                1
            } else {
                wrap_display_width(&line_plain_text(line), wrap_w, usize::MAX)
                    .len()
                    .max(1)
            }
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
    if hier.effective_show_parked {
        parts.push("Alt+P/Esc active".to_string());
    } else if hier.parked_count > 0 {
        parts.push(format!("Alt+P parked ({})", hier.parked_count));
    }
    parts.push(if view.board_margin_peek_open {
        "m hide margin".to_string()
    } else {
        "m show margin".to_string()
    });
    let left_txt = format!(" {}", parts.join(" · "));
    let hint = format!(
        "{} keys ",
        format_leader_hint(&view.ui_config.keymaps.leader_mode)
    );
    let total_w = area.width as usize;
    let left_cut = trunc_to_width(&left_txt, total_w);
    let left_w = left_cut.width();
    let rem = total_w.saturating_sub(left_w);
    let buf = frame.buffer_mut();
    buf.set_style(area, th.canvas_style());
    if rem >= hint.width() + 2 {
        if left_w > 0 {
            Span::styled(left_cut, th.muted_style()).render(
                Rect {
                    x: area.x,
                    y: area.y,
                    width: left_w.min(total_w) as u16,
                    height: 1,
                },
                buf,
            );
        }
        let hw = hint.width() as u16;
        Span::styled(hint, th.muted_style()).render(
            Rect {
                x: area.right().saturating_sub(hw),
                y: area.y,
                width: hw,
                height: 1,
            },
            buf,
        );
    } else {
        let joined = format!("{left_txt} · {}", hint.trim());
        Span::styled(trunc_to_width(&joined, total_w), th.muted_style()).render(area, buf);
    }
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
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // top chrome
            Constraint::Min(1),    // main body (+ optional docked Margin)
            Constraint::Length(1), // footer
        ])
        .split(area);

    let docked_margin = view.board_margin_peek_open && area.width >= MARGIN_DOCK_MIN_COLS;
    let modal_margin = view.board_margin_peek_open && !docked_margin;

    let (board_area, div_and_margin, right_pad) = if docked_margin {
        let margin_w = ((area.width as usize * 24) / 100).clamp(30, 38) as u16;
        let hchunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(20),
                Constraint::Length(1),
                Constraint::Length(margin_w),
            ])
            .split(outer[1]);
        hit_map.board_margin_docked = true;
        hit_map.board_margin_rect = Some(hchunks[2]);
        (hchunks[0], Some((hchunks[1], hchunks[2])), 1u16)
    } else {
        (outer[1], None, 0u16)
    };

    let (visible_cols, col_rects) =
        compute_visible_columns_and_rects(board_area, &hier, right_pad);
    let min_cols_w = visible_cols.len().saturating_mul(MIN_ACTIVE_COL_WIDTH as usize)
        + visible_cols
            .len()
            .saturating_sub(1)
            .saturating_mul(INTER_COL_GAP as usize);
    let is_ltree = !hier.effective_show_parked
        && (view.board_view_mode == BoardViewMode::LTree
            || (!visible_cols.is_empty()
                && (board_area.width.saturating_sub(right_pad) as usize) < min_cols_w));
    hit_map.board_effective_ltree = is_ltree;

    let visual_ids = compute_visual_selected_ids(replica, view, &hier, is_ltree);
    let ctx = BoardRenderCtx {
        replica,
        view,
        visual_ids: &visual_ids,
        th,
        now_ms,
    };

    render_top_chrome(frame, outer[0], &ctx, &hier, is_ltree, hit_map);

    if hier.effective_show_parked {
        render_parked_grid_body(frame, board_area, &hier, right_pad, &ctx, hit_map);
    } else if is_ltree {
        render_ltree_body(frame, board_area, &hier, right_pad, &ctx, hit_map);
    } else if board_area.height >= 3 {
        let mid = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // sticky winged headers + 1-row separation
                Constraint::Min(1),    // scrollable body band
            ])
            .split(board_area);
        let active_col = cursor_board_column(&hier, view.board_cursor_id.as_ref());
        render_winged_column_headers(
            frame,
            mid[0].y,
            &visible_cols,
            &col_rects,
            &hier,
            active_col,
            th,
        );
        render_paired_columns_body(frame, mid[1], &visible_cols, &col_rects, &hier, &ctx, hit_map);
    }

    if let Some((div_rect, margin_area)) = div_and_margin {
        render_margin_dock_sidebar(frame, div_rect, margin_area, replica, view, th);
    }

    render_footer(frame, outer[2], view, &hier, th);

    if modal_margin {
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
    fn rf5_180x45_visible_columns_cards_arrows_and_anti_goals() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;

        let mut s_blocker = make_session("s1", "alpha", "auth-fix", 1, SessionPhase::WaitingInput);
        s_blocker.has_pending_prompt = true;
        s_blocker.triage.heavy_next = true;
        s_blocker.title = "Fix OAuth redirect".into();
        s_blocker.margin_preview.steps_done = 2;
        s_blocker.margin_preview.steps_total = 4;

        let mut s_wait1 = make_session("s2", "alpha", "api-client", 2, SessionPhase::Idle);
        s_wait1.triage.waiting_on.insert(SessionId::from("s1"));
        s_wait1.title = "Wire new OAuth client".into();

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
        let buf = term.backend().buffer();
        let text = buffer_text(buf);
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

        for hdr in ["NEEDS DECISION", "RUNNING", "WAITING", "LATER", "DONE"] {
            assert!(text.contains(hdr), "missing column header {hdr}");
        }
        assert!(hit_map.board_margin_docked, "Margin sidebar should default docked at 180 cols");
        assert!(text.contains("[1ST]"), "missing [1ST] badge");
        assert!(text.contains("4 tasks"), "missing task count '4 tasks'");
        assert!(!text.contains("2/4"), "forbidden fraction '2/4' rendered");
        assert!(!text.contains("[chat]"), "forbidden '[chat]' tag rendered");
        assert!(!text.contains("1-shot"), "forbidden '1-shot' tag rendered");
        assert!(text.contains("Parked (1) [Alt+P]"), "missing parked counter chip");
        assert!(text.contains('▸'), "missing horizontal arrow tip");

        let open_rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s4"))
            .unwrap()
            .0;
        let open_cell = &buf[(open_rect.x, open_rect.y)];
        assert_eq!(open_cell.symbol(), "│");
        assert_eq!(open_cell.fg, to_ratatui_color(theme.palette.rule_fg));
        assert_eq!(open_cell.bg, theme.canvas_style().bg.unwrap());

        let cur_rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s1"))
            .unwrap()
            .0;
        let accent = theme.tone_color(SemanticTone::AccentPrimary);
        let canvas_bg = to_ratatui_color(theme.palette.canvas_bg);
        for x in cur_rect.x..(cur_rect.x + cur_rect.width) {
            let cell = &buf[(x, cur_rect.y)];
            assert_eq!(cell.bg, accent, "focused Line 1 cutout at col {x}");
            assert_ne!(cell.bg, canvas_bg);
        }
        assert_eq!(buf[(cur_rect.x, cur_rect.y)].symbol(), "❯");
        assert_eq!(buf[(cur_rect.x, cur_rect.y)].fg, ribbon_contrast_fg(&theme));

        let cur_body_cell = &buf[(cur_rect.x, cur_rect.y + 1)];
        assert_eq!(cur_body_cell.symbol(), "▌");
        assert_eq!(cur_body_cell.fg, accent);
        assert_eq!(cur_body_cell.bg, focus_body_bg(&theme));

        // O1 Line 2 shows right-aligned repo tag when card width leaves room after detail text.
        view.board_margin_peek_open = false;
        let (wide_term, wide_hit) = render_board(180, 45, &replica, &view);
        let wide_cur = wide_hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s1"))
            .unwrap()
            .0;
        let line2: String = (wide_cur.x..wide_cur.x + wide_cur.width)
            .map(|x| wide_term.backend().buffer()[(x, wide_cur.y + 1)].symbol())
            .collect();
        assert!(line2.contains("alpha/"), "missing O1 repo tag on focused Line 2: {line2:?}");
        view.board_margin_peek_open = true;

        // Header row keeps column's own color (Amber for NeedsDecision) on focus.
        let hdr_row: String = (0..180).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(hdr_row.contains("❯ NEEDS DECISION"), "missing active column crosshair");
        let nd_x = hdr_row[..hdr_row.find("NEEDS DECISION").unwrap()].width() as u16;
        assert_eq!(buf[(nd_x, 1)].fg, col_accent_color(BoardColumn::NeedsDecision, &theme));
        assert!(!hdr_row.contains('▸'), "arrow leaked into header row");
    }

    #[test]
    fn board_hides_empty_columns_and_preserves_distinct_header_colors() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_margin_peek_open = false;

        let mut s_blocker = make_session("s1", "alpha", "auth-fix", 1, SessionPhase::WaitingInput);
        s_blocker.has_pending_prompt = true;
        let mut s_wait = make_session("s2", "alpha", "wait-wt", 2, SessionPhase::Idle);
        s_wait.triage.waiting_on.insert(SessionId::from("s1"));
        let mut s_later = make_session("s3", "alpha", "later-wt", 3, SessionPhase::Idle);
        s_later.triage.disposition = Some(BoardDisposition::Later);

        replica.sessions.insert(s_blocker.id.clone(), s_blocker);
        replica.sessions.insert(s_wait.id.clone(), s_wait);
        replica.sessions.insert(s_later.id.clone(), s_later);

        // Focus WAITING (distinct tertiary lavender color, never overwritten to AccentPrimary).
        view.board_cursor_id = Some(SessionId::from("s2"));
        let (term, hit_map) = render_board(140, 32, &replica, &view);
        let buf = term.backend().buffer();
        let text = buffer_text(buf);
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

        assert!(!text.contains("RUNNING (0)"), "empty RUNNING column must be hidden");
        assert!(!text.contains("DONE (0)"), "empty DONE column must be hidden");
        assert!(!text.contains("RUN (0)"), "empty slim RUN stub must be hidden");
        assert!(text.contains("WAITING (1)"), "WAITING should be visible");
        assert!(text.contains('▸'), "horizontal arrow must bridge hidden RUNNING column");

        let hdr_row: String = (0..140).map(|x| buf[(x, 1)].symbol()).collect();
        let wait_x = hdr_row[..hdr_row.find("WAITING").unwrap()].width() as u16;
        let later_x = hdr_row[..hdr_row.find("LATER").unwrap()].width() as u16;
        assert_eq!(buf[(wait_x, 1)].fg, to_ratatui_color(theme.palette.accent_tertiary));
        assert_eq!(buf[(later_x, 1)].fg, to_ratatui_color(theme.palette.text_primary));
        assert_ne!(
            col_accent_color(BoardColumn::Running, &theme),
            col_accent_color(BoardColumn::Waiting, &theme)
        );
        assert_ne!(
            col_accent_color(BoardColumn::Later, &theme),
            col_accent_color(BoardColumn::Parked, &theme)
        );
        assert_eq!(hit_map.board_cards.len(), 3);
    }

    #[test]
    fn board_suppresses_duplicate_folder_and_groups_dot_worktrees() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_margin_peek_open = false;

        let mut s_main = make_session("s1", "dux-shell", "dux-shell", 1, SessionPhase::WaitingInput);
        s_main.cwd = "/home/u/Projects/dux-shell".into();
        s_main.repo_group = "dux-shell".into();
        s_main.title = "Change dux shell niri layout".into();
        s_main.has_pending_prompt = true;

        let mut s_wt = make_session("s2", "wt-focus", "wt-focus", 2, SessionPhase::Working);
        s_wt.cwd = "/home/u/Projects/dux-shell/.worktrees/wt-focus".into();
        s_wt.repo_group = "wt-focus".into();
        s_wt.title = "Sync focus dot".into();

        replica.sessions.insert(s_main.id.clone(), s_main);
        replica.sessions.insert(s_wt.id.clone(), s_wt);
        view.board_cursor_id = Some(SessionId::from("s1"));

        let (term, hit_map) = render_board(140, 30, &replica, &view);
        let text = buffer_text(term.backend().buffer());

        assert!(text.contains("▾ dux-shell/"), "expected single parent repo swimlane");
        assert!(!text.contains("@dux-shell"), "duplicate @dux-shell must be omitted");
        assert!(text.contains("@wt-focus"), "distinct .worktrees slug must render on Line 2");
        assert_eq!(hit_map.board_repos.len(), 1, "worktree must group under parent repo");
    }

    #[test]
    fn board_highlights_only_cursor_when_matching_open_ltree_and_no_bg() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_margin_peek_open = false;

        let s1 = make_session("s1", "alpha", "first-wt", 1, SessionPhase::Working);
        let s2 = make_session("s2", "alpha", "second-wt", 2, SessionPhase::Idle);
        replica.sessions.insert(s1.id.clone(), s1.clone());
        replica.sessions.insert(s2.id.clone(), s2.clone());
        view.switch_session_draft(Some(&s1.id));
        view.board_cursor_id = Some(s1.id.clone());

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));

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

        // L-Tree mode: cursor row fills uniformly with ribbon bg (no dark cutout).
        view.board_view_mode = BoardViewMode::LTree;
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
        assert_eq!(lt_buf[(lt_s1.x, lt_s1.y)].bg, theme.canvas_style().bg.unwrap());
        let accent = theme.tone_color(SemanticTone::AccentPrimary);
        for x in lt_s2.x..(lt_s2.x + lt_s2.width) {
            assert_eq!(lt_buf[(x, lt_s2.y)].bg, accent, "ltree cursor cutout at col {x}");
        }

        // no_bg mode: only cursor card uses REVERSED | BOLD + Reset bg.
        view.board_view_mode = BoardViewMode::PairedColumns;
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

        // L-Tree no_bg visual range marks non-cursor row with "▌" + REVERSED.
        view.board_view_mode = BoardViewMode::LTree;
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
    fn rf5_parked_grid_shows_only_parked_grouped_by_folder() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_show_parked = true;
        view.board_margin_peek_open = false;

        let s_act = make_session("a1", "alpha", "active-wt", 1, SessionPhase::Working);
        let mut p1 = make_session("p1", "alpha", "p1", 2, SessionPhase::Idle);
        p1.lifecycle = LifecycleState::Active { slot_number: Some(2), parked: true };
        p1.title = "Parked alpha one".into();
        let mut p2 = make_session("p2", "alpha", "p2", 3, SessionPhase::Idle);
        p2.lifecycle = LifecycleState::Active { slot_number: Some(3), parked: true };
        p2.title = "Parked alpha two".into();
        let mut p3 = make_session("p3", "beta", "p3", 4, SessionPhase::Idle);
        p3.lifecycle = LifecycleState::Active { slot_number: Some(4), parked: true };
        p3.title = "Parked beta one".into();

        for s in [s_act, p1, p2, p3] {
            replica.sessions.insert(s.id.clone(), s);
        }
        view.board_cursor_id = Some(SessionId::from("p1"));

        let (term, hit_map) = render_board(140, 32, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(text.contains("PARKED ONLY · 3"));
        assert!(text.contains("▾ alpha/ (2)"));
        assert!(text.contains("▾ beta/ (1)"));
        assert!(!text.contains("Title for active-wt"), "active card leaked into parked grid");
        assert_eq!(hit_map.board_cards.len(), 3);
        assert!(hit_map.board_parked_per_row >= 2);
    }

    #[test]
    fn rf5_docked_margin_at_160_and_modal_fallback_at_108() {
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
                        text: "Verify margin dock".into(),
                        status: "active".into(),
                    }],
                    ..MarginSummary::default()
                },
            ),
        );
        view.viewed_chat = crate::state::view::ViewedChat::Session(SessionId::from("a"));
        view.board_cursor_id = Some(SessionId::from("b"));

        // Docked at 160x40.
        let (term, hit_map) = render_board(160, 40, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(hit_map.board_margin_docked);
        assert!(hit_map.board_margin_rect.is_some());
        assert!(hit_map.board_margin_peek_rect.is_none());
        assert!(text.contains("Board Renderer Refactor"));
        assert!(text.contains("Verify margin dock"));
        assert_eq!(view.viewed_session_id(), Some(&SessionId::from("a")));

        // Narrow fallback modal at 108x30.
        let (term_narrow, hit_narrow) = render_board(108, 30, &replica, &view);
        let text_narrow = buffer_text(term_narrow.backend().buffer());
        assert!(!hit_narrow.board_margin_docked);
        assert!(hit_narrow.board_margin_peek_rect.is_some());
        assert!(text_narrow.contains("Margin Overview · alpha/"));
    }

    #[test]
    fn rf5_sticky_folder_header_pins_when_scrolled_deep_into_folder() {
        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_margin_peek_open = false;

        for i in 0..6u16 {
            let mut s = make_session(&format!("s{i}"), "tall-repo", &format!("wt-{i}"), i + 1, SessionPhase::Working);
            s.title = format!("Working item {i}");
            replica.sessions.insert(s.id.clone(), s);
        }
        view.board_cursor_id = Some(SessionId::from("s5"));

        let (term, hit_map) = render_board(100, 12, &replica, &view);
        let text = buffer_text(term.backend().buffer());
        assert!(text.contains("tall-repo/ (pinned)"), "expected sticky pinned header when scrolled deep:\n{text}");
        let cur_rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("s5"))
            .expect("focused deep card should stay visible")
            .0;
        assert!(cur_rect.y >= 4, "focused card must not collide with pinned header at y=3");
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
            s.title = format!("Task objective for session {i}");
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
    fn spotlight_ribbon_uniform_light_contrast_and_narrow_pad() {
        use crate::widgets::dms_theme::{DmsPaletteInput, RgbColor, palette_from_dms};

        let mut replica = ReplicaStore::default();
        let mut view = ClientViewState::new("/work".into(), None);
        view.fullscreen_board = true;
        view.board_margin_peek_open = false;

        let mut s_cur = make_session("cur", "alpha", "auth-fix", 1, SessionPhase::WaitingInput);
        s_cur.has_pending_prompt = true;
        s_cur.triage.heavy_next = true;
        let mut s_urg = make_session("urg", "alpha", "fail-wt", 2, SessionPhase::Failed);
        s_urg.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("cur"),
        });
        let s_calm = make_session("calm", "alpha", "run-wt", 3, SessionPhase::Working);
        for s in [s_cur, s_urg, s_calm] {
            replica.sessions.insert(s.id.clone(), s);
        }
        view.board_cursor_id = Some(SessionId::from("cur"));

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let accent = theme.tone_color(SemanticTone::AccentPrimary);

        let (term, hit) = render_board(160, 40, &replica, &view);
        let buf = term.backend().buffer();
        let cur_rect = hit
            .board_cards
            .iter()
            .find(|(_, _, id)| id == &SessionId::from("cur"))
            .unwrap()
            .0;
        for x in cur_rect.x..(cur_rect.x + cur_rect.width) {
            assert_eq!(buf[(x, cur_rect.y)].bg, accent, "uniform ribbon bg broken at x={x}");
        }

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
        assert_eq!(
            buf[(urg_rect.x, urg_rect.y)].fg,
            col_accent_color(BoardColumn::NeedsDecision, &theme)
        );
        assert_eq!(
            buf[(calm_rect.x, calm_rect.y)].fg,
            to_ratatui_color(theme.palette.rule_fg)
        );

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
        let l_accent = light_th.tone_color(SemanticTone::AccentPrimary);
        for x in l_cur.x..(l_cur.x + l_cur.width) {
            assert_eq!(l_term.backend().buffer()[(x, l_cur.y)].bg, l_accent);
        }
        assert_eq!(ribbon_contrast_fg(&light_th), Color::Rgb(0xf6, 0xf6, 0xfb));
    }
}
