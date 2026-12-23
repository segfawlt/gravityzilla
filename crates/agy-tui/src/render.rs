use agy_core::quota::{
    format_quota_reset, primary_remaining_pct, quota_severity, render_quota_bar_10,
};
use agy_core::toast_state::MAX_VISIBLE_TOASTS;
use agy_core::types::{
    EffortLevel, MessageRole, SessionPhase, SessionSummary, ToastRecord,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::app::{ActiveOverlay, App, DisplaySwitcherItem, PickerRow, RightDockMode};
use crate::theme;

pub struct WorkspaceSlots {
    pub left: Option<Rect>,
    pub left_rule: Option<Rect>,
    pub center: Rect,
    pub right_rule: Option<Rect>,
    pub right: Option<Rect>,
}

pub fn split_workspace(area: Rect, show_left: bool, show_right: bool) -> WorkspaceSlots {
    if area.width >= 106 {
        let mut constraints = Vec::new();
        if show_left {
            constraints.push(Constraint::Length(24));
            constraints.push(Constraint::Length(1));
        }
        constraints.push(Constraint::Min(36));
        if show_right {
            constraints.push(Constraint::Length(1));
            constraints.push(Constraint::Length(30));
        }
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(area);
        let mut idx = 0;
        let (left, left_rule) = if show_left {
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
            (Some(chunks[idx]), Some(chunks[idx + 1]))
        } else {
            (None, None)
        };
        WorkspaceSlots {
            left,
            left_rule,
            center,
            right_rule,
            right,
        }
    } else if area.width >= 80 && show_right {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(40),
                Constraint::Length(1),
                Constraint::Length(28),
            ])
            .split(area);
        WorkspaceSlots {
            left: None,
            left_rule: None,
            center: chunks[0],
            right_rule: Some(chunks[1]),
            right: Some(chunks[2]),
        }
    } else {
        WorkspaceSlots {
            left: None,
            left_rule: None,
            center: area,
            right_rule: None,
            right: None,
        }
    }
}

pub fn render(frame: &mut Frame, app: &App, now_ms: u64) {
    let area = frame.area();
    frame.render_widget(
        Paragraph::new("").style(theme::canvas_style()),
        area,
    );

    if app.fullscreen_btw {
        render_fullscreen_btw(frame, area, app, now_ms);
    } else {
        let slots = split_workspace(area, app.show_left_sidebar, app.show_right_dock);
        if let Some(left) = slots.left {
            render_left_sessions(frame, left, app, now_ms);
        }
        if let Some(lr) = slots.left_rule {
            render_vertical_rule(frame, lr, theme::rule_style());
        }
        if let Some(rr) = slots.right_rule {
            render_vertical_rule(frame, rr, theme::rule_style());
        }
        if let Some(right) = slots.right {
            render_right_dock(frame, right, app, now_ms);
            render_center_chat(frame, slots.center, app, now_ms, false);
        } else {
            render_center_chat(frame, slots.center, app, now_ms, true);
        }
    }

    match app.overlay {
        ActiveOverlay::None => {}
        ActiveOverlay::Leader => render_leader_overlay(frame, area),
        ActiveOverlay::SessionSwitcher => render_switcher_modal(frame, area, app, now_ms),
        ActiveOverlay::ModelPicker => render_model_picker_modal(frame, area, app, now_ms),
        ActiveOverlay::ToastInbox => render_inbox_overlay(frame, area, app),
    }
}

fn render_vertical_rule(frame: &mut Frame, area: Rect, style: Style) {
    let lines: Vec<Line> = (0..area.height).map(|_| Line::from("│")).collect();
    frame.render_widget(Paragraph::new(lines).style(style), area);
}

fn render_horizontal_rule(frame: &mut Frame, area: Rect, style: Style) {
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
        let mins = secs / 60;
        let rem = secs % 60;
        format!("{mins}m {rem}s")
    }
}

fn phase_badge(s: &SessionSummary, now_ms: u64) -> Span<'static> {
    match s.phase {
        SessionPhase::Idle => Span::styled("· idle", theme::muted_style()),
        SessionPhase::Working => Span::styled(
            format!("● {}", format_elapsed(s.started_work_at_ms, now_ms)),
            Style::default()
                .fg(theme::ACCENT_BLUE)
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::WaitingInput => Span::styled(
            "◆ input",
            Style::default()
                .fg(theme::ACCENT_LAVENDER)
                .add_modifier(Modifier::BOLD),
        ),
        SessionPhase::Aborted => Span::styled("× aborted", Style::default().fg(theme::ALERT_RED)),
        SessionPhase::Failed => Span::styled("! failed", Style::default().fg(theme::ALERT_RED)),
    }
}

fn render_left_sessions(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height == 0 {
        return;
    }
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" SESSIONS ", theme::heading_style()),
        Span::styled("Alt+S", theme::muted_style()),
    ]));

    let mut last_repo = String::new();
    for s in app.sessions.iter().filter(|s| !s.archived) {
        if s.repo_group != last_repo {
            last_repo = s.repo_group.clone();
            lines.push(Line::from(Span::styled(
                format!(" ▾ {}", s.repo_group),
                theme::repo_header_style(),
            )));
        }
        let is_active = app.active_session_id.as_deref() == Some(s.id.as_str());
        let bar = if is_active {
            Span::styled("▎", theme::active_bar_style())
        } else {
            Span::raw(" ")
        };
        let row_style = if is_active {
            theme::selected_style()
        } else {
            theme::canvas_style()
        };
        let indent = if s.parent_id.is_some() { "└ " } else { "" };
        let title_budget = (area.width as usize).saturating_sub(8 + indent.chars().count());
        let short_title: String = s.title.chars().take(title_budget.max(4)).collect();
        lines.push(
            Line::from(vec![
                bar,
                Span::styled(format!("#{} ", s.slot_number), theme::muted_style()),
                Span::raw(format!("{indent}{short_title}")),
            ])
            .style(row_style),
        );
        lines.push(
            Line::from(vec![Span::raw("   "), phase_badge(s, now_ms)]).style(row_style),
        );
    }

    frame.render_widget(Paragraph::new(lines).style(theme::canvas_style()), area);
}

fn render_center_chat(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    now_ms: u64,
    include_inline_quota_footer: bool,
) {
    if area.height < 4 {
        return;
    }
    let footer_h = if include_inline_quota_footer { 4 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(footer_h),
        ])
        .split(area);

    let header_line = if let Some(s) = app.active_summary() {
        let branch = s.git.branch.as_deref().unwrap_or("main");
        let lock_tag = if s.model_locked_by.is_some() {
            " [LOCK]"
        } else {
            ""
        };
        let queue_tag = if let Some(ref q) = s.queued_switch {
            format!(" -> next:{}", q.model_id)
        } else {
            String::new()
        };
        Line::from(vec![
            Span::styled(format!(" #{} {} ", s.slot_number, s.title), theme::heading_style()),
            phase_badge(s, now_ms),
            Span::styled(
                format!(
                    " · {} · {}{} ({}){}",
                    branch,
                    s.model_name,
                    lock_tag,
                    s.effective_effort.as_str(),
                    queue_tag
                ),
                theme::muted_style(),
            ),
        ])
    } else {
        Line::from(Span::styled(" No active session (Alt+N to create)", theme::muted_style()))
    };
    frame.render_widget(Paragraph::new(header_line).style(theme::canvas_style()), chunks[0]);
    render_horizontal_rule(frame, chunks[1], theme::rule_style());

    let transcript_rect = chunks[2];
    let mut msg_lines: Vec<Line> = Vec::new();
    for m in app.active_messages() {
        let (prefix, pstyle) = match m.role {
            MessageRole::User => (
                "you › ",
                Style::default()
                    .fg(theme::ACCENT_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            MessageRole::Assistant => (
                "agy › ",
                Style::default()
                    .fg(theme::ACCENT_LAVENDER)
                    .add_modifier(Modifier::BOLD),
            ),
            MessageRole::Tool => ("tool › ", theme::muted_style()),
            MessageRole::System => ("sys › ", theme::muted_style()),
        };
        if let Some(ref thought) = m.thought
            && !thought.trim().is_empty()
        {
            let first_thought = thought.lines().next().unwrap_or("");
            msg_lines.push(Line::from(Span::styled(
                format!("  ∴ {first_thought}"),
                theme::muted_style(),
            )));
        }
        for (idx, raw_line) in m.text.lines().enumerate() {
            if idx == 0 {
                msg_lines.push(Line::from(vec![
                    Span::styled(format!(" {prefix}"), pstyle),
                    Span::raw(raw_line.to_string()),
                ]));
            } else {
                msg_lines.push(Line::from(format!("       {raw_line}")));
            }
        }
        if m.text.is_empty() {
            msg_lines.push(Line::from(vec![
                Span::styled(format!(" {prefix}"), pstyle),
                Span::styled("…", theme::muted_style()),
            ]));
        }
    }

    let visible_h = transcript_rect.height as usize;
    let total_lines = msg_lines.len();
    let max_offset = total_lines.saturating_sub(visible_h);
    let clamped_offset = app.scroll_offset_from_bottom.min(max_offset);
    let start_line = total_lines
        .saturating_sub(visible_h)
        .saturating_sub(clamped_offset);
    let end_line = (start_line + visible_h).min(total_lines);
    let slice: Vec<Line> = msg_lines[start_line..end_line].to_vec();
    frame.render_widget(
        Paragraph::new(slice).style(theme::canvas_style()),
        transcript_rect,
    );

    render_toasts(frame, transcript_rect, &app.active_toasts);

    let gutter_rect = chunks[3];
    if app.scroll_offset_from_bottom > 0 {
        let pill = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "↓ Jump to latest message · Ctrl+End",
                Style::default()
                    .bg(theme::SELECTED_BG)
                    .fg(theme::ACCENT_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        frame.render_widget(Paragraph::new(pill).style(theme::canvas_style()), gutter_rect);
    }

    render_horizontal_rule(frame, chunks[4], theme::rule_style());

    let mode_label = app
        .active_summary()
        .map(|s| s.mode.as_str())
        .unwrap_or("default");
    let composer_lines = vec![
        Line::from(vec![
            Span::styled(" › ", theme::active_bar_style()),
            Span::raw(if app.composer.is_empty() {
                "Ask agy or type /btw …".to_string()
            } else {
                app.composer.clone()
            }),
        ]),
        Line::from(Span::styled(
            format!("   mode:{mode_label} · Alt+S sessions · Alt+P model · Alt+I alerts"),
            theme::muted_style(),
        )),
    ];
    frame.render_widget(
        Paragraph::new(composer_lines).style(theme::canvas_style()),
        chunks[5],
    );

    if include_inline_quota_footer && chunks[6].height >= 4 {
        let f_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(3)])
            .split(chunks[6]);
        render_horizontal_rule(frame, f_chunks[0], theme::rule_style());
        render_pinned_quota_hud(frame, f_chunks[1], app, now_ms);
    }
}

fn render_fullscreen_btw(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 6 {
        return;
    }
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

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" /BTW FULLSCREEN ", theme::repo_header_style()),
            Span::styled("Alt+F or Esc to exit", theme::muted_style()),
        ]))
        .style(theme::canvas_style()),
        chunks[0],
    );
    render_horizontal_rule(frame, chunks[1], theme::rule_style());
    render_btw_body(frame, chunks[2], app);
    render_toasts(frame, chunks[2], &app.active_toasts);
    render_horizontal_rule(frame, chunks[3], theme::rule_style());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" /btw › ", theme::repo_header_style()),
            Span::raw(app.composer.clone()),
        ]))
        .style(theme::canvas_style()),
        chunks[4],
    );
    render_horizontal_rule(frame, chunks[5], theme::rule_style());
    render_pinned_quota_hud(frame, chunks[6], app, now_ms);
}

fn render_right_dock(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 6 {
        return;
    }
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

    let title = match app.right_dock_mode {
        RightDockMode::Margin => Line::from(vec![
            Span::styled(" MARGIN ", theme::heading_style()),
            Span::styled("· Alt+B /btw", theme::muted_style()),
        ]),
        RightDockMode::Btw => Line::from(vec![
            Span::styled(" /BTW ", theme::repo_header_style()),
            Span::styled("· Alt+F full · Alt+B margin", theme::muted_style()),
        ]),
    };
    frame.render_widget(Paragraph::new(title).style(theme::canvas_style()), chunks[0]);
    render_horizontal_rule(frame, chunks[1], theme::rule_style());

    match app.right_dock_mode {
        RightDockMode::Margin => render_margin_body(frame, chunks[2], app),
        RightDockMode::Btw => render_btw_body(frame, chunks[2], app),
    }

    render_horizontal_rule(frame, chunks[3], theme::rule_style());
    render_pinned_quota_hud(frame, chunks[4], app, now_ms);
}

fn render_margin_body(frame: &mut Frame, area: Rect, app: &App) {
    let mut lines = Vec::new();
    if let Some(s) = app.active_summary() {
        let m = &s.margin;
        lines.push(Line::from(vec![
            Span::styled(" Topic: ", theme::muted_style()),
            Span::raw(m.topic.as_deref().unwrap_or("—").to_string()),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" Ask:   ", theme::muted_style()),
            Span::raw(m.ask.as_deref().unwrap_or("—").to_string()),
        ]));
        if let Some(ref take) = m.take_label {
            let color = if m.take_ok {
                theme::ALERT_GREEN
            } else {
                theme::ALERT_AMBER
            };
            lines.push(Line::from(vec![
                Span::styled(" Take:  ", theme::muted_style()),
                Span::styled(take.clone(), Style::default().fg(color)),
            ]));
        }
        if let Some(ref out) = m.outcome_label {
            lines.push(Line::from(vec![
                Span::styled(" Out:   ", theme::muted_style()),
                Span::raw(out.clone()),
            ]));
        }
        if !m.used_counts.is_empty() {
            let summary = m
                .used_counts
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(Line::from(vec![
                Span::styled(" Tools: ", theme::muted_style()),
                Span::raw(summary),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(" No margin telemetry", theme::muted_style())));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(theme::canvas_style()),
        area,
    );
}

fn render_btw_body(frame: &mut Frame, area: Rect, app: &App) {
    let mut lines = Vec::new();
    if let Some(ref det) = app.active_detail
        && let Some(tab) = det.btw_tabs.first()
    {
        if tab.messages.is_empty() {
            lines.push(Line::from(Span::styled(
                " Side-chat ready (/btw <msg>)",
                theme::muted_style(),
            )));
        } else {
            for m in &tab.messages {
                let tag = match m.role {
                    MessageRole::User => "you: ",
                    _ => "btw: ",
                };
                lines.push(Line::from(format!(" {tag}{}", m.text)));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(
            " Side-chat ready (/btw <msg>)",
            theme::muted_style(),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(theme::canvas_style()),
        area,
    );
}

fn quota_hud_line(app: &App, group_key: &str, label: &str, now_ms: u64) -> Line<'static> {
    if let Some((pct, reset_ms)) = primary_remaining_pct(&app.quota, group_key) {
        let sev = quota_severity(pct);
        let reset = format_quota_reset(reset_ms, pct, now_ms, true);
        let reset_suffix = if reset.is_empty() {
            String::new()
        } else {
            format!(" {reset}")
        };
        Line::from(vec![
            Span::styled(format!(" {label:<6} wk "), theme::muted_style()),
            Span::styled(
                format!("{pct:>3}%"),
                Style::default()
                    .fg(theme::quota_color(sev))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(reset_suffix, theme::muted_style()),
        ])
    } else {
        Line::from(Span::styled(
            format!(" {label:<6} wk  --%"),
            theme::muted_style(),
        ))
    }
}

fn render_pinned_quota_hud(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 3 {
        return;
    }
    let gemini_line = quota_hud_line(app, "gemini", "Gemini", now_ms);
    let claude_line = quota_hud_line(app, "claude", "Claude", now_ms);

    let (diag_ok, watch_ok) = app
        .active_summary()
        .map(|s| (s.margin.diag_ok, s.margin.watchdog_ok))
        .unwrap_or((true, true));
    let d_flag = if diag_ok { "d✓" } else { "d·" };
    let w_flag = if watch_ok { "w✓" } else { "w·" };

    let status_line = if let Some(worker) = app.attributed_working_session() {
        let elapsed = format_elapsed(worker.started_work_at_ms, now_ms);
        Line::from(vec![
            Span::styled(
                format!(" #{} working · {}", worker.slot_number, elapsed),
                Style::default()
                    .fg(theme::ACCENT_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {d_flag} · {w_flag}"), theme::muted_style()),
        ])
    } else if let Some(active) = app.active_summary() {
        let state_txt = match active.phase {
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::WaitingInput => "waiting",
            _ => "idle",
        };
        Line::from(Span::styled(
            format!(" #{} {} · {} · {}", active.slot_number, state_txt, d_flag, w_flag),
            theme::muted_style(),
        ))
    } else {
        Line::from(Span::styled(
            format!(" idle · {d_flag} · {w_flag}"),
            theme::muted_style(),
        ))
    };

    frame.render_widget(
        Paragraph::new(vec![gemini_line, claude_line, status_line]).style(theme::canvas_style()),
        area,
    );
}

fn render_toasts(frame: &mut Frame, transcript_area: Rect, active_toasts: &[ToastRecord]) {
    let unresolved: Vec<&ToastRecord> = active_toasts.iter().filter(|t| !t.resolved).collect();
    if unresolved.is_empty() || transcript_area.width < 16 || transcript_area.height < 2 {
        return;
    }

    if transcript_area.height < 12 {
        let chip = format!(" [{} alerts · Alt+I] ", unresolved.len());
        let w = (chip.chars().count() as u16).min(transcript_area.width);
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
                Style::default()
                    .bg(theme::TOAST_BG)
                    .fg(theme::ACCENT_LAVENDER)
                    .add_modifier(Modifier::BOLD),
            ))),
            rect,
        );
        return;
    }

    let raw_w = ((transcript_area.width as u32 * 42) / 100) as u16;
    let strip_w = raw_w.clamp(20, 46).min(transcript_area.width);
    let mut y = transcript_area.y;

    for toast in unresolved.iter().rev().take(MAX_VISIBLE_TOASTS) {
        if y + 2 > transcript_area.y + transcript_area.height {
            break;
        }
        let rect = Rect {
            x: transcript_area.x + transcript_area.width.saturating_sub(strip_w),
            y,
            width: strip_w,
            height: 2,
        };
        let bar_color = theme::toast_color(toast.severity);
        let repeat = if toast.repeat_count > 1 {
            format!(" ×{}", toast.repeat_count)
        } else {
            String::new()
        };
        let prog = toast
            .progress_pct
            .map(|p| format!(" {p}%"))
            .unwrap_or_default();
        let hints = toast
            .actions
            .iter()
            .filter_map(|a| {
                a.hotkey_hint
                    .as_ref()
                    .map(|h| format!("[{}:{h}]", a.label))
            })
            .collect::<Vec<_>>()
            .join(" ");
        let body_text = if hints.is_empty() {
            toast.body.clone()
        } else if toast.body.is_empty() {
            hints
        } else {
            format!("{} {}", toast.body, hints)
        };

        let lines = vec![
            Line::from(vec![
                Span::styled("▎", Style::default().fg(bar_color).bg(theme::TOAST_BG)),
                Span::styled(
                    format!(" {}{}{}", toast.title, prog, repeat),
                    Style::default()
                        .bg(theme::TOAST_BG)
                        .fg(theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("▎", Style::default().fg(bar_color).bg(theme::TOAST_BG)),
                Span::styled(
                    format!(" {body_text}"),
                    Style::default().bg(theme::TOAST_BG).fg(theme::TEXT_MUTED),
                ),
            ]),
        ];
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().bg(theme::TOAST_BG)),
            rect,
        );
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
    let modal = centered_rect(area, 82, 74, 44, 12);
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(theme::modal_style()), modal);

    if modal.height < 5 {
        return;
    }
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .split(modal);

    let pending_badge = if app.switcher.has_pending_updates() {
        " · ↻ updates (^R)"
    } else {
        ""
    };
    let prompt_line = Line::from(vec![
        Span::styled(" ⌕ ", theme::repo_header_style()),
        Span::raw(if app.switcher.query.is_empty() {
            "Switch session, /folder -w slug, @web, #status, >cmd…".to_string()
        } else {
            app.switcher.query.clone()
        }),
        Span::styled(pending_badge.to_string(), theme::muted_style()),
    ]);
    frame.render_widget(
        Paragraph::new(prompt_line).style(theme::modal_style()),
        v_chunks[0],
    );
    render_horizontal_rule(frame, v_chunks[1], theme::modal_rule_style());

    let items = app.build_switcher_items();
    let sel_idx = app
        .switcher
        .selected_idx
        .min(items.len().saturating_sub(1));

    let body = v_chunks[2];
    if modal.width >= 96 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(48),
                Constraint::Length(1),
                Constraint::Percentage(52),
            ])
            .split(body);
        render_switcher_list(frame, cols[0], &items, sel_idx, now_ms);
        render_vertical_rule(frame, cols[1], theme::modal_rule_style());
        render_switcher_preview(frame, cols[2], items.get(sel_idx), app);
    } else if modal.width >= 80 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(55),
                Constraint::Length(1),
                Constraint::Percentage(45),
            ])
            .split(body);
        render_switcher_list(frame, rows[0], &items, sel_idx, now_ms);
        render_horizontal_rule(frame, rows[1], theme::modal_rule_style());
        render_switcher_preview(frame, rows[2], items.get(sel_idx), app);
    } else if app.switcher.preview_expanded_narrow {
        render_switcher_preview(frame, body, items.get(sel_idx), app);
    } else {
        render_switcher_list(frame, body, &items, sel_idx, now_ms);
    }

    let hint = if modal.width < 80 {
        " Enter open · ^W archive (8s Undo) · ^E empty · p preview · Esc"
    } else {
        " Enter open · 1-9 slot · ^W archive (8s Undo) · ^E empty · /worktree · @web · #tag"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, theme::muted_style())))
            .style(theme::modal_style()),
        v_chunks[3],
    );
}

fn render_switcher_list(
    frame: &mut Frame,
    area: Rect,
    items: &[DisplaySwitcherItem],
    selected_idx: usize,
    now_ms: u64,
) {
    let mut lines = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let selected = idx == selected_idx;
        let st = if selected {
            theme::selected_style()
        } else {
            theme::modal_style()
        };
        let bar = if selected {
            Span::styled("▎", theme::active_bar_style())
        } else {
            Span::raw(" ")
        };
        match item {
            DisplaySwitcherItem::Session { row, summary } => {
                if row.tombstoned || summary.is_none() {
                    lines.push(
                        Line::from(vec![
                            bar,
                            Span::styled(
                                format!(" {} (archived)", row.session_id),
                                theme::muted_style(),
                            ),
                        ])
                        .style(st),
                    );
                } else if let Some(s) = summary {
                    let fork = if row.indent_fork { "└ " } else { "" };
                    lines.push(
                        Line::from(vec![
                            bar,
                            Span::styled(format!(" #{} ", s.slot_number), theme::muted_style()),
                            Span::raw(format!("{fork}{} ", s.title)),
                            phase_badge(s, now_ms),
                        ])
                        .style(st),
                    );
                }
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                let wt = slug
                    .as_ref()
                    .map(|s| format!(" [worktree: {s}]"))
                    .unwrap_or_default();
                lines.push(Line::from(vec![bar, Span::raw(format!(" + Create in {cwd}{wt}"))]).style(st));
            }
            DisplaySwitcherItem::WebChat(w) => {
                lines.push(Line::from(vec![bar, Span::raw(format!(" @ {}", w.title))]).style(st));
            }
            DisplaySwitcherItem::ActionCmd { label, .. } => {
                lines.push(Line::from(vec![bar, Span::raw(format!(" > {label}"))]).style(st));
            }
            DisplaySwitcherItem::HiddenEmptyToggle { count, expanded } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                lines.push(
                    Line::from(vec![
                        bar,
                        Span::styled(
                            format!(" {arrow} {count} empty hidden (^E)"),
                            theme::muted_style(),
                        ),
                    ])
                    .style(st),
                );
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("  No matching sessions", theme::muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(theme::modal_style()), area);
}

fn render_switcher_preview(
    frame: &mut Frame,
    area: Rect,
    selected: Option<&DisplaySwitcherItem>,
    app: &App,
) {
    let mut lines = Vec::new();
    match selected {
        Some(DisplaySwitcherItem::Session {
            summary: Some(s), ..
        }) => {
            lines.push(Line::from(Span::styled(
                format!(" #{} {}", s.slot_number, s.title),
                theme::heading_style(),
            )));
            lines.push(Line::from(Span::styled(
                format!(
                    " cwd: {} · model: {} ({})",
                    s.cwd,
                    s.model_name,
                    s.effective_effort.as_str()
                ),
                theme::muted_style(),
            )));
            if let Some(ref topic) = s.margin.topic {
                lines.push(Line::from(format!(" topic: {topic}")));
            }
            if let Some(ref prev) = s.last_message_preview {
                lines.push(Line::from(""));
                lines.push(Line::from(format!(" › {prev}")));
            } else if Some(s.id.as_str()) == app.active_session_id.as_deref() {
                for m in app.active_messages().iter().rev().take(4).rev() {
                    lines.push(Line::from(format!(" › {}", m.text)));
                }
            }
        }
        Some(DisplaySwitcherItem::CreateWorktree { cwd, slug }) => {
            lines.push(Line::from(Span::styled(
                " New Folder / Worktree Session",
                theme::heading_style(),
            )));
            lines.push(Line::from(format!(" Base folder: {cwd}")));
            if let Some(sl) = slug {
                lines.push(Line::from(format!(" Auto git worktree branch: {sl}")));
            } else {
                lines.push(Line::from(Span::styled(
                    " Tip: append ' -w <slug>' to create an isolated git worktree",
                    theme::muted_style(),
                )));
            }
        }
        _ => {
            lines.push(Line::from(Span::styled(
                " Select an item to preview",
                theme::muted_style(),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(theme::modal_style()),
        area,
    );
}

fn render_model_picker_modal(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    let modal = centered_rect(area, 72, 70, 48, 12);
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(theme::modal_style()), modal);

    if modal.height < 6 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .split(modal);

    let (mode_str, lock_str, is_working) = if let Some(s) = app.active_summary() {
        let l = match s.model_locked_by.as_deref() {
            Some(who) => format!("LOCKED({who})"),
            None => "unlocked".to_string(),
        };
        (s.mode.as_str(), l, s.phase == SessionPhase::Working)
    } else {
        ("default", "unlocked".to_string(), false)
    };

    let effort_strip = EffortLevel::ALL
        .iter()
        .map(|e| e.short_label(*e == app.picker.preview_effort))
        .collect::<Vec<_>>()
        .join(" · ");

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Mode: ", theme::muted_style()),
            Span::styled(format!("[{mode_str}]"), theme::repo_header_style()),
            Span::styled(" (^M) · Lock: ", theme::muted_style()),
            Span::styled(lock_str, theme::heading_style()),
            Span::styled(format!(" (l/Alt+K) · [{effort_strip}]"), theme::muted_style()),
        ]))
        .style(theme::modal_style()),
        chunks[0],
    );

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ⌕ ", theme::active_bar_style()),
            Span::raw(if app.picker.query.is_empty() {
                "Filter models…".to_string()
            } else {
                app.picker.query.clone()
            }),
        ]))
        .style(theme::modal_style()),
        chunks[1],
    );
    render_horizontal_rule(frame, chunks[2], theme::modal_rule_style());

    let rows = app.visible_models();
    let sel_idx = app
        .picker
        .selected_idx
        .min(rows.len().saturating_sub(1));
    let mut lines = Vec::new();
    let mut last_section = String::new();

    for (idx, row) in rows.iter().enumerate() {
        let selected = idx == sel_idx;
        let st = if selected {
            theme::selected_style()
        } else {
            theme::modal_style()
        };
        match row {
            PickerRow::Model {
                model,
                section,
                pinned,
            } => {
                if *section != last_section {
                    last_section = section.clone();
                    lines.push(Line::from(Span::styled(
                        format!(" {section}"),
                        theme::repo_header_style(),
                    )));
                }
                let pin_mark = if *pinned { "★ " } else { "  " };
                let clamped = app.preview_clamped_effort(model);
                let quota_spans = if let Some(ref gk) = model.quota_group_key
                    && let Some((pct, reset_ms)) = primary_remaining_pct(&app.quota, gk)
                {
                    let bar = render_quota_bar_10(pct);
                    let sev = quota_severity(pct);
                    let rst = format_quota_reset(reset_ms, pct, now_ms, true);
                    vec![
                        Span::styled(
                            format!(" {bar} {pct:>3}%"),
                            Style::default().fg(theme::quota_color(sev)),
                        ),
                        Span::styled(
                            if rst.is_empty() {
                                String::new()
                            } else {
                                format!(" {rst}")
                            },
                            theme::muted_style(),
                        ),
                    ]
                } else {
                    vec![Span::styled(" [--]", theme::muted_style())]
                };
                let mut line_spans = vec![
                    if selected {
                        Span::styled("▎", theme::active_bar_style())
                    } else {
                        Span::raw(" ")
                    },
                    Span::raw(format!("{pin_mark}{:<22}", model.name)),
                    Span::styled(format!(" ({})", clamped.as_str()), theme::muted_style()),
                ];
                line_spans.extend(quota_spans);
                lines.push(Line::from(line_spans).style(st));
            }
            PickerRow::LeavingSoonToggle { count, expanded } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                lines.push(
                    Line::from(Span::styled(
                        format!(" {arrow} Leaving soon ({count}) (^L)"),
                        theme::muted_style(),
                    ))
                    .style(st),
                );
            }
        }
    }

    frame.render_widget(
        Paragraph::new(lines).style(theme::modal_style()),
        chunks[3],
    );

    let footer = if is_working {
        " Working: Enter queue next turn · Shift+Enter stop & apply · ←/→ effort · f pin"
    } else {
        " Enter apply · ←/→ effort · f pin · l lock · ^M mode · ^L leaving soon"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, theme::muted_style())))
            .style(theme::modal_style()),
        chunks[4],
    );
}

fn render_inbox_overlay(frame: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(area, 68, 66, 42, 10);
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(theme::modal_style()), modal);

    if modal.height < 4 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(modal);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" TOAST INBOX ", theme::heading_style()),
            Span::styled(
                format!("({} items) · Enter run action · Esc close", app.toast_inbox.len()),
                theme::muted_style(),
            ),
        ]))
        .style(theme::modal_style()),
        chunks[0],
    );
    render_horizontal_rule(frame, chunks[1], theme::modal_rule_style());

    let mut lines = Vec::new();
    let sel = app
        .inbox_selected_idx
        .min(app.toast_inbox.len().saturating_sub(1));
    for (idx, rec) in app.toast_inbox.iter().enumerate() {
        let st = if idx == sel {
            theme::selected_style()
        } else {
            theme::modal_style()
        };
        let status = if rec.resolved { "✓" } else { "●" };
        lines.push(
            Line::from(vec![
                Span::styled(
                    "▎",
                    Style::default().fg(theme::toast_color(rec.severity)),
                ),
                Span::raw(format!(" {status} {} — {}", rec.title, rec.body)),
            ])
            .style(st),
        );
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("  Inbox empty", theme::muted_style())));
    }
    frame.render_widget(
        Paragraph::new(lines).style(theme::modal_style()),
        chunks[2],
    );
}

fn render_leader_overlay(frame: &mut Frame, area: Rect) {
    let modal = centered_rect(area, 44, 38, 34, 8);
    frame.render_widget(Clear, modal);
    let lines = vec![
        Line::from(Span::styled(" LEADER (Alt+Space)", theme::heading_style())),
        Line::from(" s  Session Switcher (Alt+S)"),
        Line::from(" n  New Folder/Worktree (Alt+N)"),
        Line::from(" w  Import Web Chat (Alt+W)"),
        Line::from(" p  Model & Quota Picker (Alt+P)"),
        Line::from(" i  Toast Inbox (Alt+I)"),
        Line::from(" b  Toggle /btw Dock (Alt+B)"),
        Line::from(" q  Quit agy-tui"),
    ];
    frame.render_widget(Paragraph::new(lines).style(theme::modal_style()), modal);
}
