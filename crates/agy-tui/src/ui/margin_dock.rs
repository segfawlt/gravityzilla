use agy_protocol::session::{MarginSummary, MessageRole, SessionPhase};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, FocusPane, RightDockMode, RightDockTabHit, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::queries::sessions::{active_summary, attributed_working_session, shortcuts_visible};
use crate::queries::telemetry::{
    TelemetryThresholds, health_telemetry, outcome_tone, select_weekly_bucket, session_phase_tone,
};
use crate::queries::used::canonical_used_row_summary;
use crate::ui::{
    LABEL_COL, format_elapsed, inner_h_margin, line_plain_text,
    render_editor_lines_with_visual, render_horizontal_rule, render_toasts, trunc_to_width,
    wrap_display_width,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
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
    if area.height < 6 || area.width < 4 {
        return 0;
    }
    let show_keys = shortcuts_visible(view, modal);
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
    frame.render_widget(
        Paragraph::new(Line::from(hdr)).style(th.canvas_style()),
        inner_h_margin(chunks[0]),
    );
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    let btw_max_scroll =
        render_btw_body(frame, inner_h_margin(chunks[2]), replica, view, th, hit_map);
    render_toasts(frame, chunks[2], replica, view, modal, th, now_ms, hit_map);
    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    let comp_inner = inner_h_margin(chunks[4]);
    let (ed_lines, _, ed_cur_col) = view
        .btw_editor
        .wrapped_lines((comp_inner.width as usize).saturating_sub(7).max(4), 1);
    let shown = ed_lines.first().cloned().unwrap_or_default();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("/btw › ", th.repo_header_style()),
            Span::raw(shown),
        ]))
        .style(th.canvas_style()),
        comp_inner,
    );
    if !modal.is_open() && comp_inner.width > 8 {
        let cx = comp_inner.x + 7 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(8));
        frame.set_cursor_position((cx, comp_inner.y));
    }
    render_horizontal_rule(frame, chunks[5], th.rule_style(false));
    render_pinned_quota_hud(
        frame,
        inner_h_margin(chunks[6]),
        replica,
        view,
        th,
        now_ms,
        hit_map,
    );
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
    if area.height < 6 || area.width < 4 {
        return RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: None,
        };
    }
    let is_btw = view.right_dock_mode == RightDockMode::Btw;
    let is_history = view.right_dock_mode == RightDockMode::History;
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
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let body_inner = inner_h_margin(chunks[2]);
    let metrics = if is_btw && body_inner.height >= 3 {
        let btw_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(body_inner);
        let max_btw = render_btw_body(frame, btw_chunks[0], replica, view, th, hit_map);
        render_horizontal_rule(
            frame,
            Rect {
                x: chunks[2].x,
                y: btw_chunks[1].y,
                width: chunks[2].width,
                height: 1,
            },
            th.rule_style(view.focus == FocusPane::RightDock),
        );
        let (btw_comp_lines, _, ed_cur_col) = render_editor_lines_with_visual(
            &view.btw_editor,
            (btw_chunks[2].width as usize).saturating_sub(2).max(4),
            1,
            "› ",
            "  ",
            "Ask /btw …",
            th,
        );
        frame.render_widget(
            Paragraph::new(btw_comp_lines).style(th.canvas_style()),
            btw_chunks[2],
        );
        if !modal.is_open() && view.focus == FocusPane::RightDock && btw_chunks[2].width > 3 {
            let cx =
                btw_chunks[2].x + 2 + (ed_cur_col as u16).min(btw_chunks[2].width.saturating_sub(3));
            frame.set_cursor_position((cx, btw_chunks[2].y));
        }
        RightDockFrameMetrics {
            margin_max_scroll: None,
            history_max_scroll: None,
            history_prompt_count: None,
            btw_max_scroll: Some(max_btw),
        }
    } else if is_btw {
        let max_btw = render_btw_body(frame, body_inner, replica, view, th, hit_map);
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

    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    render_pinned_quota_hud(
        frame,
        inner_h_margin(chunks[4]),
        replica,
        view,
        th,
        now_ms,
        hit_map,
    );
    metrics
}

fn margin_label_row(label: &str, value: Span<'static>, th: &ThemeStyles) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<LABEL_COL$}"), th.muted_style()),
        value,
    ])
}

pub(crate) struct MarginRenderOpts<'a> {
    pub inner_width: usize,
    pub plan_cap: Option<usize>,
    pub in_modal: bool,
    pub session_title: Option<&'a str>,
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

fn margin_label_row_styled(
    label: &str,
    value: Span<'static>,
    muted_st: Style,
) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<LABEL_COL$}"), muted_st),
        value,
    ])
}

pub(crate) fn build_margin_summary_lines(
    margin: Option<&MarginSummary>,
    opts: MarginRenderOpts<'_>,
    used_lines: Vec<Line<'static>>,
    watch_alert: Option<&str>,
    th: &ThemeStyles,
) -> Vec<Line<'static>> {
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

    let Some(m) = margin else {
        return vec![Line::from(Span::styled("No margin telemetry", muted_st))];
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    let indent_rule = format!(
        "{}{}",
        " ".repeat(LABEL_COL),
        "─".repeat(opts.inner_width.saturating_sub(LABEL_COL))
    );

    let (topic_txt, sess_summary, ask_txt) = resolve_margin_header_texts(m, opts.session_title);
    if m.topics.len() >= 2 {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<LABEL_COL$}", "TOPIC"), muted_st),
            Span::styled(format!("{topic_txt} "), text_st),
            Span::styled(
                "show all",
                with_surface_bg(
                    Style::default().fg(to_ratatui_color(p.accent_primary)),
                    surface_bg,
                ),
            ),
        ]));
    } else {
        lines.push(margin_label_row_styled(
            "TOPIC",
            Span::styled(topic_txt, text_st),
            muted_st,
        ));
    }
    if let Some(ss) = sess_summary {
        lines.push(margin_label_row_styled(
            "",
            Span::styled(ss, muted_st),
            muted_st,
        ));
    }
    lines.push(Line::from(Span::styled(indent_rule.clone(), rule_st)));
    lines.push(margin_label_row_styled(
        "ASK",
        Span::styled(ask_txt, text_st),
        muted_st,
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
    lines.push(margin_label_row_styled(
        "TAKE",
        Span::styled(
            format!("{take_icon} {take_txt}"),
            with_surface_bg(Style::default().fg(take_color), surface_bg),
        ),
        muted_st,
    ));
    lines.push(Line::from(Span::styled(indent_rule, rule_st)));

    let cap = opts.plan_cap.unwrap_or(m.steps.len());
    for (i, step) in m.steps.iter().take(cap).enumerate() {
        let lbl = if i == 0 { "PLAN" } else { "" };
        let (mark, col) = match step.status.to_ascii_lowercase().as_str() {
            "done" | "completed" => ("✓", to_ratatui_color(p.alert_green)),
            "active" | "in_progress" | "running" | "doing" => {
                ("▸", to_ratatui_color(p.accent_primary))
            }
            _ => ("·", to_ratatui_color(p.text_muted)),
        };
        let step_clean = strip_ansi_and_controls(&step.text);
        lines.push(margin_label_row_styled(
            lbl,
            Span::styled(
                format!("{mark} {step_clean}"),
                with_surface_bg(Style::default().fg(col), surface_bg),
            ),
            muted_st,
        ));
    }
    if let Some(ref out) = m.outcome {
        let sum = strip_ansi_and_controls(out.summary.as_deref().unwrap_or(&out.label));
        let mark = strip_ansi_and_controls(&out.mark);
        let tone = outcome_tone(Some(&out.kind), Some(&mark));
        lines.push(margin_label_row_styled(
            "RES",
            Span::styled(
                format!("{mark} {sum}"),
                with_surface_bg(th.tone_style(tone, false), surface_bg),
            ),
            muted_st,
        ));
    } else if let Some(ref lbl) = m.outcome_label {
        let clean = strip_ansi_and_controls(lbl);
        let tone = outcome_tone(None, clean.chars().next().map(|c| c.to_string()).as_deref());
        lines.push(margin_label_row_styled(
            "RES",
            Span::styled(clean, with_surface_bg(th.tone_style(tone, false), surface_bg)),
            muted_st,
        ));
    }

    lines.extend(used_lines);

    let diag_err_count = m.diag_errors;
    let has_diag = diag_err_count > 0 || !m.diag_items.is_empty();
    let has_watch = watch_alert.is_some();
    if has_diag || has_watch {
        lines.push(Line::from(Span::styled(
            "─".repeat(opts.inner_width),
            rule_st,
        )));
        if has_diag {
            let shown_cnt = if diag_err_count > 0 {
                diag_err_count
            } else {
                m.diag_items.len() as u32
            };
            lines.push(Line::from(Span::styled(
                format!("! diag ({shown_cnt})"),
                with_surface_bg(th.tone_style(SemanticTone::CriticalRed, true), surface_bg),
            )));
            for item in m.diag_items.iter().take(4) {
                let f_clean = strip_ansi_and_controls(&item.file);
                let s_clean = strip_ansi_and_controls(&item.summary);
                lines.push(Line::from(Span::styled(
                    format!("  {f_clean} {s_clean}"),
                    muted_st,
                )));
            }
        }
        if let Some(alert) = watch_alert {
            let clean = strip_ansi_and_controls(alert);
            lines.push(Line::from(Span::styled(
                format!("! {clean}"),
                with_surface_bg(th.tone_style(SemanticTone::WarningAmber, false), surface_bg),
            )));
        }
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
        let phase_txt = match s.phase {
            SessionPhase::Working => "working",
            SessionPhase::WaitingInput => "input",
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::Idle => "idle",
        };
        let slot_str = s
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        let phase_tone = session_phase_tone(s.phase, s.unread_done);
        let mut sess_spans = vec![
            Span::styled(format!("{:<LABEL_COL$}", "SESS"), th.muted_style()),
            Span::styled(
                format!("{slot_str}{phase_txt}"),
                th.tone_style(
                    phase_tone,
                    matches!(
                        s.phase,
                        SessionPhase::Working | SessionPhase::WaitingInput
                    ),
                ),
            ),
        ];
        if !s.bg_tasks.is_empty() {
            sess_spans.push(Span::styled(
                format!(" · {} bg", s.bg_tasks.len()),
                th.tone_style(SemanticTone::AccentSecondary, false),
            ));
        }
        lines.push(Line::from(sess_spans));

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
                let val_w = (area.width as usize).saturating_sub(LABEL_COL);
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
            let used_rows = used_lines.len();
            let alert_rows = usize::from(!health.diag_ok) + usize::from(!health.watch_ok);
            let reserved = used_rows + alert_rows + usize::from(alert_rows > 0 || used_rows > 0);
            let (_, dedup_ss, _) = resolve_margin_header_texts(m, Some(&s.title));
            let header_est = 5 + usize::from(dedup_ss.is_some());
            let slack = (area.height as usize).saturating_sub(lines.len() + header_est + reserved);
            let plan_cap = if m.outcome.is_some() || m.outcome_label.is_some() {
                slack.saturating_sub(1)
            } else {
                slack
            };
            let watch_alert = if !health.watch_ok {
                Some(health.watch_alert.as_deref().unwrap_or("watchdog alert"))
            } else {
                None
            };
            lines.extend(build_margin_summary_lines(
                Some(m),
                MarginRenderOpts {
                    inner_width: area.width as usize,
                    plan_cap: Some(plan_cap),
                    in_modal: false,
                    session_title: Some(&s.title),
                },
                used_lines,
                watch_alert,
                th,
            ));
        } else {
            let mp = &s.margin_preview;
            lines.push(margin_label_row(
                "ASK",
                Span::raw(strip_ansi_and_controls(mp.goal.as_deref().unwrap_or("—"))),
                th,
            ));
            if let Some(ref lbl) = mp.take_label {
                let col = if mp.take_ok {
                    to_ratatui_color(p.alert_green)
                } else {
                    to_ratatui_color(p.alert_amber)
                };
                let glyph = if mp.take_ok { "✓" } else { "!" };
                lines.push(margin_label_row(
                    "TAKE",
                    Span::styled(
                        format!("{glyph} {}", strip_ansi_and_controls(lbl)),
                        Style::default().fg(col),
                    ),
                    th,
                ));
            }
            if mp.steps_total > 0 {
                lines.push(margin_label_row(
                    "PLAN",
                    Span::raw(format!("{}/{} steps", mp.steps_done, mp.steps_total)),
                    th,
                ));
            }
        }
    } else if view.is_draft() {
        lines.push(Line::from(Span::styled(
            "Send a message to start",
            th.muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "No margin telemetry",
            th.muted_style(),
        )));
    }

    let max_scroll = lines.len().saturating_sub(area.height as usize);
    let scroll = view.margin_scroll.min(max_scroll);
    let visible: Vec<Line> = lines.into_iter().skip(scroll).collect();
    hit_map.pane_rects[2] = area;
    hit_map.pane_lines[2] = visible
        .iter()
        .map(|l| line_plain_text(l).trim_end().to_string())
        .collect();
    frame.render_widget(
        Paragraph::new(visible)
            .wrap(Wrap { trim: false })
            .style(th.canvas_style()),
        area,
    );
    max_scroll
}

fn render_btw_body(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) -> usize {
    let p = &th.palette;
    let mut lines = Vec::new();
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
            lines.push(Line::from(Span::styled(
                "Side-chat ready (/btw <msg>)",
                th.muted_style(),
            )));
        } else {
            for m in &tab.messages {
                let (tag, style) = match m.role {
                    MessageRole::User => ("you: ", th.user_msg_style()),
                    _ => (
                        "btw: ",
                        Style::default().fg(to_ratatui_color(p.text_primary)),
                    ),
                };
                let clean = strip_ansi_and_controls(&m.text);
                for wl in wrap_display_width(&format!("{tag}{clean}"), w, 64) {
                    lines.push(Line::from(Span::styled(wl, style)));
                }
            }
        }
        if tab.working {
            lines.push(Line::from(Span::styled(
                "… side-chat thinking",
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            )));
        }
        if !tab.queued_prompts.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("[{} queued]", tab.queued_prompts.len()),
                Style::default().fg(to_ratatui_color(p.alert_amber)),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "Side-chat ready (/btw <msg>)",
            th.muted_style(),
        )));
    }
    let view_h = area.height as usize;
    let max_off = lines.len().saturating_sub(view_h);
    let clamped = view.btw_scroll.min(max_off);
    let start = lines.len().saturating_sub(view_h).saturating_sub(clamped);
    let end = (start + view_h).min(lines.len());
    let slice = lines[start..end].to_vec();
    hit_map.pane_rects[2] = area;
    hit_map.pane_lines[2] = slice.iter().map(line_plain_text).collect();
    frame.render_widget(Paragraph::new(slice).style(th.canvas_style()), area);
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
    if let Some(worker) = attributed_working_session(replica, view) {
        let elapsed = format_elapsed(worker.started_work_at_ms, now_ms);
        let slot = worker
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        status_spans.push(Span::styled(
            format!("{slot}working · {elapsed}"),
            th.tone_style(SemanticTone::AccentPrimary, true),
        ));
    } else if let Some(active) = summary {
        let slot = active
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        let (state_txt, st_style) = match active.phase {
            SessionPhase::Aborted => ("aborted", th.tone_style(SemanticTone::CriticalRed, true)),
            SessionPhase::Failed => ("failed", th.tone_style(SemanticTone::CriticalRed, true)),
            SessionPhase::WaitingInput => {
                ("waiting", th.tone_style(SemanticTone::WarningAmber, true))
            }
            _ => ("idle", th.muted_style()),
        };
        status_spans.push(Span::styled(format!("{slot}{state_txt}"), st_style));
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
