use agy_core::details_parser::{MessageSegment, parse_details_blocks, strip_ansi_and_controls};
use agy_core::quota::{
    format_quota_reset, primary_remaining_pct, quota_severity, render_quota_bar_10,
};
use agy_core::toast_state::MAX_VISIBLE_TOASTS;
use agy_core::types::{
    EffortLevel, ElicitFieldKind, MessageRole, ProviderKind, SessionPhase, SessionSummary,
    ToastRecord, ToastSeverity, ToolCallView,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::app::{ActiveOverlay, App, DisplaySwitcherItem, FocusPane, PickerRow, RightDockMode};
use crate::theme::{ThemeStyles, to_ratatui_color};

const USED_KEYS: [&str; 7] = ["files", "edits", "shell", "search", "web", "mcp", "agents"];
const LABEL_COL: usize = 6;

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
            constraints.push(Constraint::Length(32));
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
                Constraint::Length(30),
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
    let th = &app.theme;
    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects = [Rect::default(); 3];
        cache.pane_lines = [Vec::new(), Vec::new(), Vec::new()];
        cache.code_copy_hitboxes.clear();
        cache.scroll_pill_rect = None;
    }

    frame.render_widget(Paragraph::new("").style(th.canvas_style()), area);

    if app.fullscreen_btw {
        render_fullscreen_btw(frame, area, app, now_ms);
    } else {
        let slots = split_workspace(area, app.show_left_sidebar, app.show_right_dock);
        {
            let mut cache = app.ui_cache.borrow_mut();
            cache.pane_rects[0] = slots.left.unwrap_or_default();
            cache.pane_rects[2] = slots.right.unwrap_or_default();
        }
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
            render_center_chat(frame, slots.center, app, now_ms, true);
        }
    }

    if app.drag_selection.active {
        apply_drag_highlight(frame, &app.drag_selection);
    }

    match app.overlay {
        ActiveOverlay::None => {}
        ActiveOverlay::Leader => render_leader_overlay(frame, area, app),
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
                let cell = &mut buf[(x, y)];
                cell.modifier.insert(Modifier::REVERSED);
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

fn line_plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|sp| sp.content.as_ref()).collect()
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
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_hhmm(now_ms: u64) -> String {
    let total_mins = (now_ms / 60_000) % (24 * 60);
    format!("{:02}:{:02}", total_mins / 60, total_mins % 60)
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
            format!("● {}", format_elapsed(s.started_work_at_ms, now_ms)),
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

fn wrap_chars(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let w = width.max(4);
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if cur.chars().count() >= w {
            out.push(cur);
            if out.len() >= max_lines {
                return out;
            }
            cur = String::new();
        }
        cur.push(ch);
    }
    if !cur.is_empty() && out.len() < max_lines {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn render_left_sessions(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height == 0 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let show_keys = app.shortcuts_visible();
    let mut lines: Vec<Line> = Vec::new();

    if show_keys {
        lines.push(Line::from(vec![
            Span::styled(" SESSIONS · ", th.heading_style()),
            Span::styled("Alt+S", th.muted_style()),
        ]));
    }

    let visible: Vec<&SessionSummary> = app.sessions.iter().filter(|s| !s.archived).collect();
    let vis_sel = visual_selected_set(app, &visible);
    let left_focused = app.focus == FocusPane::LeftSessions;
    let mut last_repo = String::new();

    for (idx, s) in visible.iter().enumerate() {
        if s.repo_group != last_repo {
            last_repo = s.repo_group.clone();
            lines.push(Line::from(Span::styled(
                format!(" ▾ {}", s.repo_group),
                th.repo_header_style(),
            )));
        }
        let is_active = app.active_session_id.as_deref() == Some(s.id.as_str());
        let is_cursor = left_focused && idx == app.left_cursor_idx;
        let is_vis = vis_sel.contains(&idx);
        let bar = if is_active || is_cursor {
            Span::styled("▌", th.active_bar_style())
        } else {
            Span::raw(" ")
        };
        let row_style = if is_cursor || is_vis || is_active {
            th.selected_style()
        } else {
            let tint = match s.phase {
                SessionPhase::WaitingInput => Some(ToastSeverity::Warning),
                SessionPhase::Failed => Some(ToastSeverity::Error),
                SessionPhase::Idle if s.unread_done => Some(ToastSeverity::Success),
                _ => None,
            };
            th.card_tint_style(tint)
        };
        let indent = if s.parent_id.is_some() { "└ " } else { "" };
        let prefix_len = 5 + s.slot_number.to_string().len() + indent.chars().count();
        let title_budget = (area.width as usize).saturating_sub(prefix_len).max(6);
        let wrapped = wrap_chars(&s.title, title_budget, 2);

        lines.push(
            Line::from(vec![
                bar.clone(),
                Span::styled(format!("#{} ", s.slot_number), th.muted_style()),
                Span::raw(format!("{indent}{}", wrapped[0])),
            ])
            .style(row_style),
        );
        if let Some(second) = wrapped.get(1) {
            lines.push(
                Line::from(vec![bar.clone(), Span::raw(format!("   {second}"))]).style(row_style),
            );
        }

        let mut meta_spans = vec![bar.clone(), Span::raw("  "), phase_badge(th, s, now_ms)];
        if !s.bg_tasks.is_empty() {
            meta_spans.push(Span::styled(
                format!(" · {} bg", s.bg_tasks.len()),
                Style::default().fg(to_ratatui_color(p.accent_tertiary)),
            ));
        }
        lines.push(Line::from(meta_spans).style(row_style));

        if let Some(ref step) = s.busy_step
            && !step.trim().is_empty()
        {
            let step_budget = (area.width as usize).saturating_sub(5).max(4);
            let short_step: String = step.trim().chars().take(step_budget).collect();
            lines.push(
                Line::from(vec![
                    bar,
                    Span::styled(format!("  ▸ {short_step}"), th.muted_style()),
                ])
                .style(row_style),
            );
        }
    }

    let plain: Vec<String> = lines.iter().map(line_plain_text).collect();
    app.ui_cache.borrow_mut().pane_lines[0] = plain;

    frame.render_widget(Paragraph::new(lines).style(th.canvas_style()), area);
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
    let lr = tc
        .line_range
        .as_deref()
        .map(|r| format!("#{r}"))
        .unwrap_or_default();
    let mut spans = vec![
        Span::styled(format!("  {icon} "), Style::default().fg(icon_color)),
        Span::styled(verb.to_string(), th.heading_style()),
        Span::styled(badge, Style::default().fg(to_ratatui_color(p.accent_secondary))),
        Span::raw(format!(" {}{lr}", tc.target)),
    ];
    if tc.added > 0 {
        spans.push(Span::styled(
            format!(" +{}", tc.added),
            Style::default().fg(to_ratatui_color(p.alert_green)),
        ));
    }
    if tc.removed > 0 {
        spans.push(Span::styled(
            format!(" -{}", tc.removed),
            Style::default().fg(to_ratatui_color(p.alert_red)),
        ));
    }
    Line::from(spans)
}

#[derive(Clone)]
struct RenderedTranscriptRow {
    line: Line<'static>,
    copy_code_payload: Option<String>,
}

fn push_prose_with_fences(
    out: &mut Vec<RenderedTranscriptRow>,
    prose: &str,
    prefix: &str,
    prefix_style: Style,
    th: &ThemeStyles,
    is_first_block: &mut bool,
) {
    let p = &th.palette;
    let mut in_fence = false;
    let mut fence_buf: Vec<String> = Vec::new();
    let mut fence_header_idx: Option<usize> = None;

    for raw in prose.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            if !in_fence {
                in_fence = true;
                let fence_lang = trimmed.trim_start_matches('`').trim();
                fence_buf.clear();
                let label = if fence_lang.is_empty() {
                    "code"
                } else {
                    fence_lang
                };
                fence_header_idx = Some(out.len());
                out.push(RenderedTranscriptRow {
                    line: Line::from(vec![
                        Span::styled(format!("       ┌─ {label} "), th.muted_style()),
                        Span::styled(
                            "[copy]",
                            Style::default()
                                .fg(to_ratatui_color(p.accent_primary))
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    copy_code_payload: None,
                });
            } else {
                in_fence = false;
                if let Some(hidx) = fence_header_idx.take() {
                    out[hidx].copy_code_payload = Some(fence_buf.join("\n"));
                }
                out.push(RenderedTranscriptRow {
                    line: Line::from(Span::styled("       └─", th.muted_style())),
                    copy_code_payload: None,
                });
            }
            continue;
        }
        if in_fence {
            fence_buf.push(raw.to_string());
            out.push(RenderedTranscriptRow {
                line: Line::from(vec![
                    Span::styled("       │ ", th.muted_style()),
                    Span::raw(raw.to_string()),
                ]),
                copy_code_payload: None,
            });
            continue;
        }

        let clean = strip_ansi_and_controls(raw);
        if *is_first_block {
            *is_first_block = false;
            out.push(RenderedTranscriptRow {
                line: Line::from(vec![
                    Span::styled(format!(" {prefix}"), prefix_style),
                    Span::raw(clean),
                ]),
                copy_code_payload: None,
            });
        } else {
            out.push(RenderedTranscriptRow {
                line: Line::from(format!("       {clean}")),
                copy_code_payload: None,
            });
        }
    }
    if in_fence
        && let Some(hidx) = fence_header_idx.take()
    {
        out[hidx].copy_code_payload = Some(fence_buf.join("\n"));
    }
}

fn render_center_chat(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    now_ms: u64,
    include_inline_quota_footer: bool,
) {
    if area.height < 6 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let show_keys = app.shortcuts_visible();

    let status_chips_h = u16::from(
        app.status_banner.is_some()
            || !app.queued_attachments.is_empty()
            || app
                .active_summary()
                .is_some_and(|s| !s.queued_prompts.is_empty() || s.gw_status.is_some()),
    );
    let max_editor_lines = 4usize;
    let (ed_lines, ed_cur_row, ed_cur_col) = app
        .editor
        .wrapped_lines((area.width as usize).saturating_sub(4).max(8), max_editor_lines);
    let composer_h = (ed_lines.len() as u16).clamp(1, 4);
    let inline_quota_h = if include_inline_quota_footer { 4 } else { 0 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),              // 0: header
            Constraint::Length(1),              // 1: rule
            Constraint::Min(1),                 // 2: transcript
            Constraint::Length(1),              // 3: dedicated scroll pill gutter
            Constraint::Length(1),              // 4: rule
            Constraint::Length(status_chips_h), // 5: optional chips / status banner
            Constraint::Length(composer_h),     // 6: multiline editor
            Constraint::Length(1),              // 7: 1-line footer.ts bar
            Constraint::Length(inline_quota_h), // 8: inline quota HUD when right dock hidden
        ])
        .split(area);

    let header_line = if let Some(s) = app.active_summary() {
        let branch = s.git.branch.as_deref().unwrap_or("main");
        let lock_tag = if s.model_locked_by.is_some() { " [LOCK]" } else { "" };
        let queue_tag = s
            .queued_switch
            .as_ref()
            .map(|q| format!(" -> next:{}", q.model_id))
            .unwrap_or_default();
        Line::from(vec![
            Span::styled(format!(" #{} {} ", s.slot_number, s.title), th.heading_style()),
            phase_badge(th, s, now_ms),
            Span::styled(
                format!(
                    " · {} · {}{} ({}){}",
                    branch,
                    s.model_name,
                    lock_tag,
                    s.effective_effort.as_str(),
                    queue_tag
                ),
                th.muted_style(),
            ),
        ])
    } else if show_keys {
        Line::from(Span::styled(" No active session · Alt+N", th.muted_style()))
    } else {
        Line::from(Span::styled(" No active session", th.muted_style()))
    };
    frame.render_widget(Paragraph::new(header_line).style(th.canvas_style()), chunks[0]);
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let transcript_rect = chunks[2];
    let mut rows: Vec<RenderedTranscriptRow> = Vec::new();
    for m in app.active_messages() {
        let (prefix, pstyle) = match m.role {
            MessageRole::User => (
                "you › ",
                Style::default()
                    .fg(to_ratatui_color(p.accent_primary))
                    .add_modifier(Modifier::BOLD),
            ),
            MessageRole::Assistant => (
                "agy › ",
                Style::default()
                    .fg(to_ratatui_color(p.accent_secondary))
                    .add_modifier(Modifier::BOLD),
            ),
            MessageRole::Tool => ("tool › ", th.muted_style()),
            MessageRole::System => ("sys › ", th.muted_style()),
        };
        if let Some(ref thought) = m.thought
            && !thought.trim().is_empty()
        {
            let first = thought.lines().next().unwrap_or("");
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(format!("  ∴ {first}"), th.muted_style())),
                copy_code_payload: None,
            });
        }
        for tc in &m.tool_calls {
            rows.push(RenderedTranscriptRow {
                line: tool_call_line(th, tc),
                copy_code_payload: None,
            });
        }
        let mut first_block = true;
        let segments = parse_details_blocks(&m.text);
        if segments.is_empty() {
            rows.push(RenderedTranscriptRow {
                line: Line::from(vec![
                    Span::styled(format!(" {prefix}"), pstyle),
                    Span::styled("…", th.muted_style()),
                ]),
                copy_code_payload: None,
            });
        } else {
            for seg in segments {
                match seg {
                    MessageSegment::Prose(text) => {
                        push_prose_with_fences(&mut rows, &text, prefix, pstyle, th, &mut first_block);
                    }
                    MessageSegment::Details {
                        summary,
                        body,
                        default_open,
                        ..
                    } => {
                        let expanded = app.details_expanded || default_open;
                        let arrow = if expanded { "▾" } else { "▸" };
                        rows.push(RenderedTranscriptRow {
                            line: Line::from(Span::styled(
                                format!("       {arrow} {summary}"),
                                Style::default()
                                    .fg(to_ratatui_color(p.accent_secondary))
                                    .add_modifier(Modifier::BOLD),
                            )),
                            copy_code_payload: None,
                        });
                        first_block = false;
                        if expanded {
                            for bl in body.lines() {
                                rows.push(RenderedTranscriptRow {
                                    line: Line::from(Span::styled(
                                        format!("         {}", strip_ansi_and_controls(bl)),
                                        th.muted_style(),
                                    )),
                                    copy_code_payload: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let visible_h = transcript_rect.height as usize;
    let total_lines = rows.len();
    let max_offset = total_lines.saturating_sub(visible_h);
    let clamped_offset = app.scroll_offset_from_bottom.min(max_offset);
    let start_line = total_lines
        .saturating_sub(visible_h)
        .saturating_sub(clamped_offset);
    let end_line = (start_line + visible_h).min(total_lines);

    let mut slice_lines = Vec::with_capacity(end_line.saturating_sub(start_line));
    let mut copy_hitboxes = Vec::new();
    let mut plain_lines = Vec::with_capacity(end_line.saturating_sub(start_line));

    for (rel_y, row) in rows[start_line..end_line].iter().enumerate() {
        plain_lines.push(line_plain_text(&row.line));
        if let Some(ref payload) = row.copy_code_payload {
            let line_str = plain_lines.last().map(String::as_str).unwrap_or("");
            if let Some(byte_pos) = line_str.find("[copy]") {
                let col_off = line_str[..byte_pos].chars().count() as u16;
                copy_hitboxes.push((
                    Rect {
                        x: transcript_rect.x + col_off,
                        y: transcript_rect.y + rel_y as u16,
                        width: 6,
                        height: 1,
                    },
                    payload.clone(),
                ));
            }
        }
        slice_lines.push(row.line.clone());
    }

    {
        let mut cache = app.ui_cache.borrow_mut();
        cache.pane_rects[1] = transcript_rect;
        cache.pane_lines[1] = plain_lines;
        cache.code_copy_hitboxes = copy_hitboxes;
    }

    frame.render_widget(Paragraph::new(slice_lines).style(th.canvas_style()), transcript_rect);
    render_toasts(frame, transcript_rect, app);

    let gutter_rect = chunks[3];
    if app.scroll_offset_from_bottom > 0 {
        let label = if show_keys {
            " ↓ Jump to latest message · Ctrl+End "
        } else {
            " ↓ Jump to latest message "
        };
        let pill_w = (label.chars().count() as u16).min(gutter_rect.width);
        let pill_rect = Rect {
            x: gutter_rect.x + 1,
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

    render_horizontal_rule(frame, chunks[4], th.rule_style(app.focus == FocusPane::CenterComposer));

    if status_chips_h > 0 {
        let mut chip_spans = Vec::new();
        if let Some(s) = app.active_summary() {
            if let Some(ref gw) = s.gw_status {
                chip_spans.push(Span::styled(
                    format!(" [gw: {} {}/{}] ", gw.phase, gw.subagents_running, gw.subagents_total),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            }
            if !s.queued_prompts.is_empty() {
                chip_spans.push(Span::styled(
                    format!(" [{} queued] ", s.queued_prompts.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
        }
        if !app.queued_attachments.is_empty() {
            chip_spans.push(Span::styled(
                format!(" [{} attached] ", app.queued_attachments.len()),
                Style::default().fg(to_ratatui_color(p.accent_secondary)),
            ));
        }
        if let Some(ref banner) = app.status_banner {
            chip_spans.push(Span::styled(format!(" {banner}"), th.muted_style()));
        }
        frame.render_widget(
            Paragraph::new(Line::from(chip_spans)).style(th.canvas_style()),
            chunks[5],
        );
    }

    let comp_lines: Vec<Line> = ed_lines
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let lead = if i == 0 { " › " } else { "   " };
            let body = if i == 0 && app.editor.is_empty() {
                Span::styled("Ask agy or type /btw …", th.muted_style())
            } else {
                Span::raw(text.clone())
            };
            Line::from(vec![Span::styled(lead, th.active_bar_style()), body])
        })
        .collect();
    frame.render_widget(Paragraph::new(comp_lines).style(th.canvas_style()), chunks[6]);
    if app.overlay == ActiveOverlay::None && app.focus == FocusPane::CenterComposer {
        let cx = chunks[6].x + 3 + (ed_cur_col as u16).min(chunks[6].width.saturating_sub(4));
        let cy = chunks[6].y + (ed_cur_row as u16).min(chunks[6].height.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }

    render_footer_bar(frame, chunks[7], app);

    if include_inline_quota_footer && chunks[8].height >= 4 {
        let f_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(3)])
            .split(chunks[8]);
        render_horizontal_rule(frame, f_chunks[0], th.rule_style(false));
        render_pinned_quota_hud(frame, f_chunks[1], app, now_ms);
    }
}

fn render_footer_bar(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let (left, mid, right) = if let Some(s) = app.active_summary() {
        let branch = s.git.branch.as_deref().unwrap_or("main");
        let dir = std::path::Path::new(&s.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&s.cwd);
        let l = format!(" {dir} ({branch}) +{} ~{} ", s.git.added, s.git.modified);
        let prov = match s.provider {
            ProviderKind::AntigravityAcp => "ACP",
            ProviderKind::GeminiWebTasks => "GW",
        };
        let lock = if s.model_locked_by.is_some() { " · [LOCK]" } else { "" };
        let m = format!(
            " {prov}/{} · {}{} · [{}] ",
            s.model_name,
            s.effective_effort.as_str(),
            lock,
            s.mode.as_str().to_ascii_uppercase()
        );
        let pct = if s.max_context_tokens > 0 {
            ((s.context_tokens as u128 * 100) / s.max_context_tokens as u128).min(100)
        } else {
            0
        };
        let r = format!(" ctx {pct}% / {}k ", app.config.auto_compact.threshold_tokens / 1000);
        (l, m, r)
    } else {
        (" no session ".into(), " idle ".into(), " ctx 0% ".into())
    };
    let line = Line::from(vec![
        Span::styled(left, th.muted_style()),
        Span::styled("│", th.rule_style(false)),
        Span::styled(mid, Style::default().fg(to_ratatui_color(p.text_primary))),
        Span::styled("│", th.rule_style(false)),
        Span::styled(right, th.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(line).style(th.canvas_style()), area);
}

fn render_fullscreen_btw(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 6 {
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

    let mut hdr = vec![Span::styled(" /BTW FULLSCREEN ", th.repo_header_style())];
    if show_keys {
        hdr.push(Span::styled("Alt+F or Esc to exit", th.muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(hdr)).style(th.canvas_style()), chunks[0]);
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    render_btw_body(frame, chunks[2], app);
    render_toasts(frame, chunks[2], app);
    render_horizontal_rule(frame, chunks[3], th.rule_style(false));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" /btw › ", th.repo_header_style()),
            Span::raw(app.btw_editor.text().to_string()),
        ]))
        .style(th.canvas_style()),
        chunks[4],
    );
    render_horizontal_rule(frame, chunks[5], th.rule_style(false));
    render_pinned_quota_hud(frame, chunks[6], app, now_ms);
}

fn render_right_dock(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 5 {
        return;
    }
    let th = &app.theme;
    let show_keys = app.shortcuts_visible();
    let has_btw_header = app.right_dock_mode == RightDockMode::Btw || show_keys;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(has_btw_header)),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(area);

    if has_btw_header {
        let line = match app.right_dock_mode {
            RightDockMode::Margin => Line::from(vec![
                Span::styled(" MARGIN ", th.heading_style()),
                Span::styled("· Alt+B /btw", th.muted_style()),
            ]),
            RightDockMode::Btw => {
                let mut spans = vec![Span::styled(" ‹ ", th.muted_style())];
                if let Some(ref det) = app.active_detail {
                    for tab in &det.btw_tabs {
                        let active = det.active_btw_tab.as_deref() == Some(tab.id.as_str());
                        let st = if active {
                            th.selected_style()
                        } else {
                            th.muted_style()
                        };
                        spans.push(Span::styled(format!(" {} ", tab.index), st));
                    }
                } else {
                    spans.push(Span::styled(" 1 ", th.selected_style()));
                }
                spans.push(Span::styled("›", th.muted_style()));
                if show_keys {
                    spans.push(Span::styled(" · Alt+F full · Alt+B", th.muted_style()));
                }
                Line::from(spans)
            }
        };
        frame.render_widget(Paragraph::new(line).style(th.canvas_style()), chunks[0]);
    }

    match app.right_dock_mode {
        RightDockMode::Margin => render_margin_body(frame, chunks[1], app),
        RightDockMode::Btw => render_btw_body(frame, chunks[1], app),
    }

    render_horizontal_rule(frame, chunks[2], th.rule_style(false));
    render_pinned_quota_hud(frame, chunks[3], app, now_ms);
}

fn margin_label_row(label: &str, value: Span<'static>, th: &ThemeStyles) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<LABEL_COL$}"), th.muted_style()),
        value,
    ])
}

fn render_margin_body(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let show_used_nums = (app.focus == FocusPane::RightDock
        && app.right_dock_mode == RightDockMode::Margin)
        || app.shortcuts_visible();

    let mut lines: Vec<Line> = Vec::new();
    let indent_rule = format!(
        "{}{}",
        " ".repeat(LABEL_COL),
        "─".repeat((area.width as usize).saturating_sub(LABEL_COL))
    );

    if let Some(s) = app.active_summary() {
        let m = &s.margin;
        let bg_tag = if s.bg_tasks.is_empty() {
            String::new()
        } else {
            format!(" · {} bg", s.bg_tasks.len())
        };
        let phase_txt = match s.phase {
            SessionPhase::Working => "working",
            SessionPhase::WaitingInput => "input",
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::Idle => "idle",
        };
        lines.push(margin_label_row(
            "SESS",
            Span::raw(format!("#{} {phase_txt}{bg_tag}", s.slot_number)),
            th,
        ));

        let topic_txt = m.topic.as_deref().unwrap_or("—");
        if m.topics.len() >= 2 {
            lines.push(Line::from(vec![
                Span::styled(format!("{:<LABEL_COL$}", "TOPIC"), th.muted_style()),
                Span::raw(format!("{topic_txt} ")),
                Span::styled("show all", Style::default().fg(to_ratatui_color(p.accent_primary))),
            ]));
        } else {
            lines.push(margin_label_row("TOPIC", Span::raw(topic_txt.to_string()), th));
        }

        lines.push(Line::from(Span::styled(indent_rule.clone(), th.rule_style(false))));
        lines.push(margin_label_row(
            "ASK",
            Span::raw(m.ask.as_deref().unwrap_or("—").to_string()),
            th,
        ));

        let (take_icon, take_color, take_txt) = if let Some(ref tk) = m.take {
            let (ic, col) = match tk.stance.to_ascii_lowercase().as_str() {
                "fine" | "ok" | "agree" => ("✓", to_ratatui_color(p.alert_green)),
                "concern" | "warn" => ("!", to_ratatui_color(p.alert_amber)),
                "against" | "block" => ("✗", to_ratatui_color(p.alert_red)),
                _ => ("?", to_ratatui_color(p.text_muted)),
            };
            (ic, col, tk.label.as_str())
        } else if let Some(ref lbl) = m.take_label {
            if m.take_ok {
                ("✓", to_ratatui_color(p.alert_green), lbl.as_str())
            } else {
                ("!", to_ratatui_color(p.alert_amber), lbl.as_str())
            }
        } else {
            ("·", to_ratatui_color(p.text_muted), "—")
        };
        lines.push(margin_label_row(
            "TAKE",
            Span::styled(format!("{take_icon} {take_txt}"), Style::default().fg(take_color)),
            th,
        ));

        lines.push(Line::from(Span::styled(indent_rule, th.rule_style(false))));

        // Reserve rows for USED + alerts; allocate remaining slack to PLAN then RES.
        let used_rows = USED_KEYS
            .iter()
            .filter(|k| {
                m.used_details.get(**k).is_some_and(|c| c.count > 0)
                    || m.used_counts.get(**k).is_some_and(|&c| c > 0)
            })
            .count();
        let alert_rows = usize::from(!m.diag_ok) + usize::from(!m.watchdog_ok);
        let reserved = used_rows + alert_rows + usize::from(alert_rows > 0 || used_rows > 0);
        let slack = (area.height as usize).saturating_sub(lines.len() + reserved);
        let plan_cap = if m.outcome.is_some() || m.outcome_label.is_some() {
            slack.saturating_sub(1)
        } else {
            slack
        };

        for (i, step) in m.steps.iter().take(plan_cap).enumerate() {
            let lbl = if i == 0 { "PLAN" } else { "" };
            let (mark, col) = match step.status.to_ascii_lowercase().as_str() {
                "done" | "completed" => ("✓", to_ratatui_color(p.alert_green)),
                "active" | "in_progress" | "running" => ("▸", to_ratatui_color(p.accent_primary)),
                _ => ("·", to_ratatui_color(p.text_muted)),
            };
            lines.push(margin_label_row(
                lbl,
                Span::styled(format!("{mark} {}", step.text), Style::default().fg(col)),
                th,
            ));
        }

        if let Some(ref out) = m.outcome {
            let sum = out.summary.as_deref().unwrap_or(&out.label);
            lines.push(margin_label_row("RES", Span::raw(format!("{} {sum}", out.mark)), th));
        } else if let Some(ref lbl) = m.outcome_label {
            lines.push(margin_label_row("RES", Span::raw(lbl.clone()), th));
        }

        let mut first_used = true;
        for (i, key) in USED_KEYS.iter().enumerate() {
            let cnt = m
                .used_details
                .get(*key)
                .map(|c| c.count)
                .or_else(|| m.used_counts.get(*key).copied())
                .unwrap_or(0);
            if cnt == 0 {
                continue;
            }
            let lbl = if first_used { "USED" } else { "" };
            first_used = false;
            let row_txt = if show_used_nums {
                format!("[{}] {key:<7} {cnt}", i + 1)
            } else {
                format!("{key:<7} {cnt}")
            };
            let st = if app.focus == FocusPane::RightDock
                && app.right_dock_mode == RightDockMode::Margin
                && i == app.used_cursor_idx
            {
                th.selected_style()
            } else {
                th.canvas_style()
            };
            lines.push(margin_label_row(lbl, Span::styled(row_txt, st), th));
        }

        if !m.diag_ok || !m.watchdog_ok {
            lines.push(Line::from(Span::styled(
                "─".repeat(area.width as usize),
                th.rule_style(false),
            )));
            if !m.diag_ok {
                lines.push(Line::from(Span::styled(
                    format!("! diag ({})", m.diag_errors),
                    Style::default().fg(to_ratatui_color(p.alert_red)),
                )));
                for item in m.diag_items.iter().take(4) {
                    lines.push(Line::from(Span::styled(
                        format!("  {} {}", item.file, item.summary),
                        th.muted_style(),
                    )));
                }
            }
            if !m.watchdog_ok {
                let alert = m.watchdog_alert.as_deref().unwrap_or("watchdog alert");
                lines.push(Line::from(Span::styled(
                    format!("! {alert}"),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                )));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(" No margin telemetry", th.muted_style())));
    }

    let scroll = app.margin_scroll.min(lines.len().saturating_sub(area.height as usize));
    let visible: Vec<Line> = lines.into_iter().skip(scroll).collect();
    app.ui_cache.borrow_mut().pane_lines[2] = visible.iter().map(line_plain_text).collect();

    frame.render_widget(
        Paragraph::new(visible)
            .wrap(Wrap { trim: false })
            .style(th.canvas_style()),
        area,
    );
}

fn render_btw_body(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let mut lines = Vec::new();
    let active_tab = app.active_detail.as_ref().and_then(|det| {
        det.active_btw_tab
            .as_deref()
            .and_then(|id| det.btw_tabs.iter().find(|t| t.id == id))
            .or_else(|| det.btw_tabs.first())
    });

    if let Some(tab) = active_tab {
        if tab.messages.is_empty() {
            lines.push(Line::from(Span::styled(
                " Side-chat ready (/btw <msg>)",
                th.muted_style(),
            )));
        } else {
            for m in &tab.messages {
                let tag = match m.role {
                    MessageRole::User => "you: ",
                    _ => "btw: ",
                };
                lines.push(Line::from(format!(" {tag}{}", strip_ansi_and_controls(&m.text))));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(
            " Side-chat ready (/btw <msg>)",
            th.muted_style(),
        )));
    }
    app.ui_cache.borrow_mut().pane_lines[2] = lines.iter().map(line_plain_text).collect();
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(th.canvas_style()),
        area,
    );
}

fn quota_hud_line(app: &App, group_key: &str, label: &str, now_ms: u64) -> Line<'static> {
    let th = &app.theme;
    if let Some((pct, reset_ms)) = primary_remaining_pct(&app.quota, group_key) {
        let sev = quota_severity(pct);
        let reset = format_quota_reset(reset_ms, pct, now_ms, true);
        let reset_suffix = if reset.is_empty() {
            String::new()
        } else {
            format!(" {reset}")
        };
        let bar = render_quota_bar_10(pct);
        Line::from(vec![
            Span::styled(format!(" {label:<6} wk "), th.muted_style()),
            Span::styled(
                format!("{pct:>3}%"),
                Style::default()
                    .fg(th.quota_color(sev))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(reset_suffix, th.muted_style()),
            Span::styled(format!(" {bar}"), Style::default().fg(th.quota_color(sev))),
        ])
    } else {
        Line::from(Span::styled(format!(" {label:<6} wk  --%"), th.muted_style()))
    }
}

fn render_pinned_quota_hud(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    if area.height < 3 {
        return;
    }
    let th = &app.theme;
    let p = &th.palette;
    let gemini_line = quota_hud_line(app, "gemini", "Gemini", now_ms);
    let claude_line = quota_hud_line(app, "claude", "Claude", now_ms);

    let (diag_ok, watch_ok, done_steps, total_steps) = app
        .active_summary()
        .map(|s| {
            let done = s
                .margin
                .steps
                .iter()
                .filter(|st| matches!(st.status.as_str(), "done" | "completed"))
                .count();
            (s.margin.diag_ok, s.margin.watchdog_ok, done, s.margin.steps.len())
        })
        .unwrap_or((true, true, 0, 0));
    let d_flag = if diag_ok { "d✓" } else { "d·" };
    let w_flag = if watch_ok { "w✓" } else { "w·" };
    let step_tag = if total_steps > 0 {
        format!(" {done_steps}/{total_steps}")
    } else {
        String::new()
    };
    let clock = format_hhmm(now_ms);

    let status_line = if let Some(worker) = app.attributed_working_session() {
        let elapsed = format_elapsed(worker.started_work_at_ms, now_ms);
        Line::from(vec![
            Span::styled(
                format!(" #{} working · {}", worker.slot_number, elapsed),
                Style::default()
                    .fg(to_ratatui_color(p.accent_primary))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {d_flag} · {w_flag}{step_tag} {clock}"), th.muted_style()),
        ])
    } else if let Some(active) = app.active_summary() {
        let state_txt = match active.phase {
            SessionPhase::Aborted => "aborted",
            SessionPhase::Failed => "failed",
            SessionPhase::WaitingInput => "waiting",
            _ => "idle",
        };
        Line::from(Span::styled(
            format!(
                " #{} {} · {} · {}{step_tag} {clock}",
                active.slot_number, state_txt, d_flag, w_flag
            ),
            th.muted_style(),
        ))
    } else {
        Line::from(Span::styled(
            format!(" idle · {d_flag} · {w_flag} {clock}"),
            th.muted_style(),
        ))
    };

    frame.render_widget(
        Paragraph::new(vec![gemini_line, claude_line, status_line]).style(th.canvas_style()),
        area,
    );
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
                toast_surface_style(th, to_ratatui_color(p.accent_secondary))
                    .add_modifier(Modifier::BOLD),
            ))),
            rect,
        );
        return;
    }

    let raw_w = ((transcript_area.width as u32 * 44) / 100) as u16;
    let strip_w = raw_w.clamp(22, 48).min(transcript_area.width);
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
        let bar_color = th.toast_color(toast.severity);
        let repeat = if toast.repeat_count > 1 {
            format!(" ×{}", toast.repeat_count)
        } else {
            String::new()
        };
        let prog = toast.progress_pct.map(|pct| format!(" {pct}%")).unwrap_or_default();
        let hints = toast
            .actions
            .iter()
            .map(|a| {
                if show_keys
                    && let Some(ref h) = a.hotkey_hint
                {
                    format!("[{}:{h}]", a.label)
                } else {
                    format!("[{}]", a.label)
                }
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

        let bg_style = toast_surface_style(th, to_ratatui_color(p.text_primary));
        let lines = vec![
            Line::from(vec![
                Span::styled("▎", toast_surface_style(th, bar_color)),
                Span::styled(
                    format!(" {}{}{}", toast.title, prog, repeat),
                    toast_surface_style(th, to_ratatui_color(p.text_primary))
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("▎", toast_surface_style(th, bar_color)),
                Span::styled(
                    format!(" {body_text}"),
                    toast_surface_style(th, to_ratatui_color(p.text_muted)),
                ),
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
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(th.modal_style()), modal);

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

    let mode_badge = if app.switcher_search_mode {
        Span::styled(" / SEARCH ", th.selected_style())
    } else {
        Span::styled(" NORMAL ", th.repo_header_style())
    };
    let pending_badge = if app.switcher.has_pending_updates() {
        " · ↻ updates (^R)"
    } else {
        ""
    };
    let prompt_line = Line::from(vec![
        mode_badge,
        Span::styled(" ⌕ ", th.repo_header_style()),
        Span::raw(if app.switcher.query.is_empty() {
            "Switch session, /folder -w slug, @web, #status, >cmd…".to_string()
        } else {
            app.switcher.query.clone()
        }),
        Span::styled(pending_badge.to_string(), th.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(prompt_line).style(th.modal_style()), v_chunks[0]);
    render_horizontal_rule(frame, v_chunks[1], th.modal_rule_style());

    let items = app.build_switcher_items();
    let sel_idx = app.switcher.selected_idx.min(items.len().saturating_sub(1));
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
        render_switcher_list(frame, cols[0], app, &items, sel_idx, now_ms);
        render_vertical_rule(frame, cols[1], th.modal_rule_style());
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
        render_switcher_list(frame, rows[0], app, &items, sel_idx, now_ms);
        render_horizontal_rule(frame, rows[1], th.modal_rule_style());
        render_switcher_preview(frame, rows[2], items.get(sel_idx), app);
    } else if app.switcher.preview_expanded_narrow {
        render_switcher_preview(frame, body, items.get(sel_idx), app);
    } else {
        render_switcher_list(frame, body, app, &items, sel_idx, now_ms);
    }

    let hint = if modal.width < 80 {
        " Enter open · / search · ^W archive · ^E empty · Esc"
    } else {
        " Enter open · 1-9 slot · / search · ^W archive (8s Undo) · ^E empty · /worktree · @web · #tag"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, th.muted_style()))).style(th.modal_style()),
        v_chunks[3],
    );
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
    let mut lines = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let selected = idx == selected_idx;
        let st = if selected { th.selected_style() } else { th.modal_style() };
        let bar = if selected { Span::styled("▎", th.active_bar_style()) } else { Span::raw(" ") };
        match item {
            DisplaySwitcherItem::Session { row, summary } => {
                if row.tombstoned || summary.is_none() {
                    lines.push(
                        Line::from(vec![
                            bar,
                            Span::styled(format!(" {} (archived)", row.session_id), th.muted_style()),
                        ])
                        .style(st),
                    );
                } else if let Some(s) = summary {
                    let fork = if row.indent_fork { "└ " } else { "" };
                    lines.push(
                        Line::from(vec![
                            bar,
                            Span::styled(format!(" #{} ", s.slot_number), th.muted_style()),
                            Span::raw(format!("{fork}{} ", s.title)),
                            phase_badge(th, s, now_ms),
                        ])
                        .style(st),
                    );
                }
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                let wt = slug.as_ref().map(|s| format!(" [worktree: {s}]")).unwrap_or_default();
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
                        Span::styled(format!(" {arrow} {count} empty hidden (^E)"), th.muted_style()),
                    ])
                    .style(st),
                );
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("  No matching sessions", th.muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
}

fn render_switcher_preview(
    frame: &mut Frame,
    area: Rect,
    selected: Option<&DisplaySwitcherItem>,
    app: &App,
) {
    let th = &app.theme;
    let mut lines = Vec::new();
    match selected {
        Some(DisplaySwitcherItem::Session { summary: Some(s), .. }) => {
            lines.push(Line::from(Span::styled(
                format!(" #{} {}", s.slot_number, s.title),
                th.heading_style(),
            )));
            lines.push(Line::from(Span::styled(
                format!(" cwd: {} · model: {} ({})", s.cwd, s.model_name, s.effective_effort.as_str()),
                th.muted_style(),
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
            lines.push(Line::from(Span::styled(" New Folder / Worktree Session", th.heading_style())));
            lines.push(Line::from(format!(" Base folder: {cwd}")));
            if let Some(sl) = slug {
                lines.push(Line::from(format!(" Auto git worktree branch: {sl}")));
            } else {
                lines.push(Line::from(Span::styled(
                    " Tip: append ' -w <slug>' to create an isolated git worktree",
                    th.muted_style(),
                )));
            }
        }
        _ => {
            lines.push(Line::from(Span::styled(" Select an item to preview", th.muted_style())));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(th.modal_style()),
        area,
    );
}

fn render_model_picker_modal(frame: &mut Frame, area: Rect, app: &App, now_ms: u64) {
    let th = &app.theme;
    let p = &th.palette;
    let modal = centered_rect(area, 74, 72, 48, 12);
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(th.modal_style()), modal);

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

    let mut top_spans = vec![
        Span::styled(" Mode: ", th.muted_style()),
        Span::styled(format!("[{mode_str}]"), th.repo_header_style()),
        Span::styled(" (^M) · Lock: ", th.muted_style()),
        Span::styled(lock_str, th.heading_style()),
        Span::styled(format!(" (l/Alt+K) · [{effort_strip}]"), th.muted_style()),
    ];
    if app.picker_config_mode {
        top_spans.push(Span::styled(
            " · [CONFIG MODE]",
            Style::default()
                .fg(to_ratatui_color(p.alert_amber))
                .add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(top_spans)).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ⌕ ", th.active_bar_style()),
            Span::raw(if app.picker.query.is_empty() {
                "Filter models…".to_string()
            } else {
                app.picker.query.clone()
            }),
        ]))
        .style(th.modal_style()),
        chunks[1],
    );
    render_horizontal_rule(frame, chunks[2], th.modal_rule_style());

    let rows = app.visible_models();
    let sel_idx = app.picker.selected_idx.min(rows.len().saturating_sub(1));
    let mut lines = Vec::new();
    let mut last_section = String::new();

    for (idx, row) in rows.iter().enumerate() {
        let selected = idx == sel_idx;
        let st = if selected { th.selected_style() } else { th.modal_style() };
        match row {
            PickerRow::Model { model, section, pinned } => {
                if *section != last_section {
                    last_section = section.clone();
                    lines.push(Line::from(Span::styled(format!(" {section}"), th.repo_header_style())));
                }
                let pin_mark = if *pinned { "★ " } else { "  " };
                let hidden_tag = if app.is_model_hidden(&model.id) { " [hidden]" } else { "" };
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
                            Style::default().fg(th.quota_color(sev)),
                        ),
                        Span::styled(
                            if rst.is_empty() { String::new() } else { format!(" {rst}") },
                            th.muted_style(),
                        ),
                    ]
                } else {
                    vec![Span::styled(" [--]", th.muted_style())]
                };
                let mut line_spans = vec![
                    if selected { Span::styled("▎", th.active_bar_style()) } else { Span::raw(" ") },
                    Span::raw(format!("{pin_mark}{:<22}", model.name)),
                    Span::styled(hidden_tag.to_string(), Style::default().fg(to_ratatui_color(p.alert_amber))),
                    Span::styled(format!(" ({})", clamped.as_str()), th.muted_style()),
                ];
                line_spans.extend(quota_spans);
                lines.push(Line::from(line_spans).style(st));
            }
            PickerRow::LeavingSoonToggle { count, expanded } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                lines.push(
                    Line::from(Span::styled(format!(" {arrow} Leaving soon ({count}) (^L)"), th.muted_style()))
                        .style(st),
                );
            }
        }
    }

    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[3]);
    let footer = if app.picker_config_mode {
        " CONFIG: h hide/show · Enter done · Esc exit config"
    } else if is_working {
        " Working: Enter queue next turn · Shift+Enter stop & apply · ←/→ effort · c config · f pin"
    } else {
        " Enter apply · ←/→ effort · f pin · l lock · c config · ^M mode · ^L leaving soon"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, th.muted_style()))).style(th.modal_style()),
        chunks[4],
    );
}

fn render_inbox_overlay(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 68, 66, 42, 10);
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new("").style(th.modal_style()), modal);

    if modal.height < 4 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)])
        .split(modal);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" TOAST INBOX ", th.heading_style()),
            Span::styled(
                format!("({} items) · Enter run action · Esc close", app.toast_inbox.len()),
                th.muted_style(),
            ),
        ]))
        .style(th.modal_style()),
        chunks[0],
    );
    render_horizontal_rule(frame, chunks[1], th.modal_rule_style());

    let mut lines = Vec::new();
    let sel = app.inbox_selected_idx.min(app.toast_inbox.len().saturating_sub(1));
    for (idx, rec) in app.toast_inbox.iter().enumerate() {
        let st = if idx == sel { th.selected_style() } else { th.modal_style() };
        let status = if rec.resolved { "✓" } else { "●" };
        lines.push(
            Line::from(vec![
                Span::styled("▎", Style::default().fg(th.toast_color(rec.severity))),
                Span::raw(format!(" {status} {} — {}", rec.title, rec.body)),
            ])
            .style(st),
        );
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("  Inbox empty", th.muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[2]);
}

fn render_leader_overlay(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 58, 56, 44, 12);
    frame.render_widget(Clear, modal);
    let pin_badge = if app.leader_pinned { " [PINNED]" } else { "" };
    let filter_tag = app
        .leader_group_filter
        .map(|g| format!(" · group {g}"))
        .unwrap_or_default();

    let mut lines = vec![
        Line::from(Span::styled(
            format!(" LEADER (Alt+Space){pin_badge}{filter_tag}"),
            th.heading_style(),
        )),
        Line::from(Span::styled(" 1 Sessions · 2 Panes · 3 Actions · ? Pin", th.muted_style())),
        Line::from(""),
    ];
    let g = app.leader_group_filter;
    if g.is_none() || g == Some(1) {
        lines.push(Line::from(Span::styled(" [1] SESSIONS", th.repo_header_style())));
        lines.push(Line::from("  s  Session Switcher (Alt+S)   n  New Session (Alt+N)"));
        lines.push(Line::from("  w  Web Chats (Alt+W)          j/k Cycle (Alt+J/K)"));
    }
    if g.is_none() || g == Some(2) {
        lines.push(Line::from(Span::styled(" [2] PANES", th.repo_header_style())));
        lines.push(Line::from("  h  Focus Left (Alt+H)         l  Focus Margin (Alt+L)"));
        lines.push(Line::from("  b  Toggle /btw (Alt+B)        f  Fullscreen /btw (Alt+F)"));
    }
    if g.is_none() || g == Some(3) {
        lines.push(Line::from(Span::styled(" [3] ACTIONS & WEB TASK", th.repo_header_style())));
        lines.push(Line::from("  p  Model Picker (Alt+P)       i  Toast Inbox (Alt+I)"));
        lines.push(Line::from("  a  Allow (Alt+A)   d  Deny/Del (Alt+D)   z  Undo (Alt+Z)"));
    }
    if g.is_none() {
        lines.push(Line::from(Span::styled(" [4] HELP", th.repo_header_style())));
        lines.push(Line::from("  ?  Pin/Unpin hints            K  Keymap Reference   q Quit"));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_keymap_help_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 64, 62, 44, 12);
    frame.render_widget(Clear, modal);
    let km = &app.config.keymaps;
    let lines = vec![
        Line::from(Span::styled(" KEYMAP REFERENCE ", th.heading_style())),
        Line::from(format!("  Leader:       {}", km.leader_mode)),
        Line::from(format!("  Switcher:     {}", km.switch_sessions)),
        Line::from(format!("  Model picker: {}", km.model_picker)),
        Line::from(format!("  New session:  {}", km.new_session)),
        Line::from(format!("  Web chats:    {}", km.web_chats)),
        Line::from(format!("  Toast inbox:  {}", km.toast_inbox)),
        Line::from(format!("  Focus left:   {}", km.focus_sessions_sidebar)),
        Line::from(format!("  Focus right:  {}", km.focus_margin_sidebar)),
        Line::from(format!("  Toggle /btw:  {}", km.toggle_btw)),
        Line::from(format!("  Full /btw:    {}", km.fullscreen_btw)),
        Line::from(Span::styled(" Esc close", th.muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_elicitation_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let p = &th.palette;
    let modal = centered_rect(area, 68, 62, 44, 12);
    frame.render_widget(Clear, modal);
    let mut lines = Vec::new();
    if let Some(req) = app.pending_elicitations.first() {
        lines.push(Line::from(Span::styled(
            format!(" {} ", req.title),
            th.heading_style(),
        )));
        lines.push(Line::from(Span::styled(
            format!(" {}", req.message),
            th.muted_style(),
        )));
        if let Some(ref url) = req.url {
            lines.push(Line::from(Span::styled(
                format!(" URL: {url}"),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            )));
        }
        lines.push(Line::from(""));
        for (idx, field) in req.fields.iter().enumerate() {
            let active = idx == app.elic_field_idx;
            let st = if active { th.selected_style() } else { th.modal_style() };
            let req_mark = if field.required { "*" } else { "" };
            let val_str = match &field.kind {
                ElicitFieldKind::Boolean => {
                    let b = app
                        .elic_values
                        .get(&field.name)
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if b { "[x] true".into() } else { "[ ] false".into() }
                }
                ElicitFieldKind::Enum { options, .. } => {
                    let cur = app
                        .elic_values
                        .get(&field.name)
                        .and_then(|v| v.as_str())
                        .unwrap_or_else(|| options.first().map(String::as_str).unwrap_or(""));
                    format!("< {cur} >")
                }
                _ => {
                    if active && !app.elic_text_editor.is_empty() {
                        app.elic_text_editor.text().to_string()
                    } else {
                        app.elic_values
                            .get(&field.name)
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string()
                    }
                }
            };
            lines.push(
                Line::from(format!(
                    " {}{} ({}): {val_str}",
                    field.label, req_mark, field.name
                ))
                .style(st),
            );
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Tab/↑↓ field · Space toggle · Enter submit · Esc cancel",
            th.muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(" No pending elicitation", th.muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_topics_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 60, 56, 40, 10);
    frame.render_widget(Clear, modal);
    let mut lines = vec![Line::from(Span::styled(" SESSION TOPICS ", th.heading_style()))];
    let topics = app
        .active_summary()
        .map(|s| s.margin.topics.as_slice())
        .unwrap_or(&[]);
    if topics.is_empty() {
        lines.push(Line::from(Span::styled("  No topics recorded", th.muted_style())));
    } else {
        let sel = app.topics_cursor_idx.min(topics.len().saturating_sub(1));
        for (i, t) in topics.iter().enumerate() {
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            lines.push(Line::from(format!("  {} {t}", if i == sel { "▸" } else { " " })).style(st));
        }
    }
    lines.push(Line::from(Span::styled(" Esc close", th.muted_style())));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_used_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 64, 60, 42, 10);
    frame.render_widget(Clear, modal);
    let key = USED_KEYS.get(app.used_cursor_idx).copied().unwrap_or("files");
    let mut lines = vec![Line::from(Span::styled(
        format!(" USED · {key} "),
        th.heading_style(),
    ))];
    let items = app.active_used_items();
    if items.is_empty() {
        lines.push(Line::from(Span::styled("  No recorded items", th.muted_style())));
    } else {
        for (name, path) in items {
            lines.push(Line::from(format!("  • {name}  ({path})")));
        }
    }
    lines.push(Line::from(Span::styled(
        " @ insert path · y copy path · Esc close",
        th.muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_confirm_delete_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 48, 28, 36, 7);
    frame.render_widget(Clear, modal);
    let title = app
        .confirm_delete_target
        .as_ref()
        .map(|(_, t)| t.as_str())
        .unwrap_or("session");
    let lines = vec![
        Line::from(Span::styled(" CONFIRM DELETE ", th.heading_style())),
        Line::from(""),
        Line::from(format!("  Delete \"{title}\"?")),
        Line::from(""),
        Line::from(Span::styled("  [y] Delete   [n/Esc] Cancel", th.muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_rename_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 52, 26, 36, 6);
    frame.render_widget(Clear, modal);
    let lines = vec![
        Line::from(Span::styled(" RENAME SESSION ", th.heading_style())),
        Line::from(""),
        Line::from(format!("  › {}", app.rename_editor.text())),
        Line::from(""),
        Line::from(Span::styled("  Enter save · Esc cancel", th.muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_attachment_preview_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 60, 48, 40, 9);
    frame.render_widget(Clear, modal);
    let mut lines = vec![Line::from(Span::styled(" ATTACHMENT PREVIEW ", th.heading_style()))];
    if let Some(att) = app.queued_attachments.get(app.preview_attachment_idx) {
        lines.push(Line::from(format!("  File: {}", att.filename)));
        lines.push(Line::from(format!("  MIME: {}", att.mime_type)));
        lines.push(Line::from(format!("  Size: {} b64 bytes", att.base64_data.len())));
    } else {
        lines.push(Line::from(Span::styled("  No attachment selected", th.muted_style())));
    }
    lines.push(Line::from(Span::styled(" Esc close", th.muted_style())));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}

fn render_saved_acp_sessions_modal(frame: &mut Frame, area: Rect, app: &App) {
    let th = &app.theme;
    let modal = centered_rect(area, 68, 56, 44, 10);
    frame.render_widget(Clear, modal);
    let mut lines = vec![Line::from(Span::styled(" SAVED ACP SESSIONS ", th.heading_style()))];
    if app.saved_acp_sessions.is_empty() {
        lines.push(Line::from(Span::styled("  No saved ACP sessions", th.muted_style())));
    } else {
        let sel = app
            .saved_sessions_cursor_idx
            .min(app.saved_acp_sessions.len().saturating_sub(1));
        for (i, entry) in app.saved_acp_sessions.iter().enumerate() {
            let st = if i == sel { th.selected_style() } else { th.modal_style() };
            lines.push(
                Line::from(format!("  {} {} ({})", if i == sel { "▸" } else { " " }, entry.title, entry.cwd))
                    .style(st),
            );
        }
    }
    lines.push(Line::from(Span::styled(" Enter load · Esc close", th.muted_style())));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), modal);
}
