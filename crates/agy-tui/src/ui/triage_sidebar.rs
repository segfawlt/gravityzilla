use std::collections::BTreeSet;

use agy_protocol::session::{SessionId, SessionPhase, SessionSummaryLite};
use agy_protocol::triage::{TriageAlert, TriageBucket};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::markdown::pad_line_full_width;
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, FocusPane, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::queries::sessions::{resolve_sidebar_folders, shortcuts_visible, sidebar_sessions};
use crate::ui::{
    card_tint_for_bucket, inner_h_margin, line_plain_text, phase_badge, render_horizontal_rule,
    trunc_to_width, truncate_chars, wrap_display_width,
};
use crate::widgets::details_parser::strip_ansi_and_controls;

fn bucket_short_label(bucket: TriageBucket) -> &'static str {
    match bucket {
        TriageBucket::NeedsDecision => "needs",
        TriageBucket::Running => "run",
        TriageBucket::Parked => "parked",
        TriageBucket::Idle => "idle",
    }
}

fn visual_selected_set(
    view: &ClientViewState,
    visible: &[&SessionSummaryLite],
) -> BTreeSet<usize> {
    let mut set = BTreeSet::new();
    let Some(anchor_key) = view.visual_select.anchor_key() else {
        return set;
    };
    let Some(anchor_idx) = visible.iter().position(|s| s.id.as_str() == anchor_key) else {
        return set;
    };
    let cur = view
        .left_cursor_idx
        .min(visible.len().saturating_sub(1));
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

fn resolve_display_slot(view: &ClientViewState, s: &SessionSummaryLite) -> Option<u16> {
    if let Some((&slot, _)) = view
        .frozen_slots
        .slot_map()
        .iter()
        .find(|(_, sid)| *sid == &s.id)
    {
        return Some(slot);
    }
    s.lifecycle
        .slot_number()
        .filter(|slot| !view.frozen_slots.slot_map().contains_key(slot))
}

fn margin_preview_lines(
    s: &SessionSummaryLite,
    th: &ThemeStyles,
    bar: &Span<'static>,
    row_style: Style,
    inner_w: usize,
) -> Vec<Line<'static>> {
    let p = &th.palette;
    let mp = &s.margin_preview;
    let budget = inner_w.saturating_sub(3).max(4);
    let mut out = Vec::with_capacity(2);

    // Line 1: Margin goal + stance/take_label
    let stance_tag = mp.stance.as_deref().or(mp.take_label.as_deref()).map(|raw| {
        let clean = strip_ansi_and_controls(raw);
        let (glyph, col) = if !mp.take_ok
            || matches!(
                mp.stance.as_deref().map(str::to_ascii_lowercase).as_deref(),
                Some("against" | "block")
            ) {
            ("✗", to_ratatui_color(p.alert_red))
        } else if matches!(
            mp.stance.as_deref().map(str::to_ascii_lowercase).as_deref(),
            Some("concern" | "warn" | "pushback")
        ) {
            ("!", to_ratatui_color(p.alert_amber))
        } else {
            ("✓", to_ratatui_color(p.alert_green))
        };
        (format!("{glyph} {clean}"), col)
    });

    let goal_from_margin = mp
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(strip_ansi_and_controls);
    let busy_step_clean = s
        .busy_step
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(strip_ansi_and_controls);
    let used_busy_as_goal = goal_from_margin.is_none() && busy_step_clean.is_some();
    let goal_clean = goal_from_margin.or_else(|| busy_step_clean.clone());

    if goal_clean.is_some() || stance_tag.is_some() {
        let mut spans = vec![bar.clone(), Span::raw(" ")];
        let tag_w = stance_tag
            .as_ref()
            .map(|(t, _)| t.width() + 1)
            .unwrap_or(0);
        if let Some(goal) = goal_clean {
            let g_fit = trunc_to_width(&goal, budget.saturating_sub(tag_w).max(4));
            spans.push(Span::styled(g_fit, th.muted_style()));
            if stance_tag.is_some() {
                spans.push(Span::raw(" "));
            }
        }
        if let Some((tag, col)) = stance_tag {
            let t_fit = trunc_to_width(&tag, budget);
            spans.push(Span::styled(t_fit, Style::default().fg(col)));
        }
        out.push(Line::from(spans).style(row_style));
    }

    // Line 2: steps_done/steps_total + outcome_label + diag/watchdog indicators
    let mut parts: Vec<(String, Style)> = Vec::new();
    if mp.steps_total > 0 {
        let col = if mp.steps_done == mp.steps_total {
            to_ratatui_color(p.alert_green)
        } else {
            to_ratatui_color(p.accent_primary)
        };
        parts.push((
            format!("{}/{}", mp.steps_done, mp.steps_total),
            Style::default().fg(col),
        ));
    }
    if let Some(ref outcome) = mp.outcome_label
        && !outcome.trim().is_empty()
    {
        let st = if mp.outcome_kind.is_some() {
            th.tone_style(
                crate::queries::telemetry::outcome_tone(mp.outcome_kind.as_deref(), None),
                false,
            )
        } else {
            th.muted_style()
        };
        parts.push((strip_ansi_and_controls(outcome.trim()), st));
    } else if matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput)
        && !used_busy_as_goal
        && let Some(ref step) = busy_step_clean
    {
        parts.push((step.clone(), th.muted_style()));
    }
    if !mp.diag_ok || mp.diag_errors > 0 {
        let label = if mp.diag_errors > 0 {
            format!("diag:{}", mp.diag_errors)
        } else {
            "!diag".to_string()
        };
        parts.push((
            label,
            th.tone_style(crate::theme::SemanticTone::CriticalRed, false),
        ));
    }
    if !mp.watchdog_ok {
        parts.push((
            "!watch".to_string(),
            th.tone_style(crate::theme::SemanticTone::WarningAmber, false),
        ));
    }
    if !parts.is_empty() {
        let mut spans = vec![bar.clone(), Span::raw(" ")];
        let mut used = 0usize;
        for (idx, (txt, st)) in parts.into_iter().enumerate() {
            let sep = if idx > 0 { " · " } else { "" };
            let rem = budget.saturating_sub(used + sep.width());
            if rem == 0 {
                break;
            }
            if !sep.is_empty() {
                spans.push(Span::styled(sep, th.muted_style()));
                used += sep.width();
            }
            let fit = trunc_to_width(&txt, rem);
            used += fit.width();
            spans.push(Span::styled(fit, st));
        }
        out.push(Line::from(spans).style(row_style));
    }

    out
}

#[allow(clippy::too_many_arguments)]
pub fn render_triage_sidebar(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) -> (usize, usize) {
    if area.height < 2 || area.width < 4 {
        return (0, 0);
    }
    let p = &th.palette;
    let show_keys = shortcuts_visible(view, modal);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(area);

    let visible = sidebar_sessions(replica, view, now_ms);
    let visible_count = visible
        .iter()
        .filter(|s| !view.frozen_slots.is_tombstoned(&s.id) && !s.lifecycle.is_archived())
        .count();

    let hdr_inner = inner_h_margin(chunks[0]);
    let mut hdr_spans = vec![Span::styled("Sessions", th.heading_style())];
    if let Some(bucket) = view.triage_bucket_filter {
        hdr_spans.push(Span::styled(
            format!(" [{}]", bucket_short_label(bucket)),
            Style::default().fg(to_ratatui_color(p.accent_primary)),
        ));
    }
    if let Some(ref cluster) = view.cluster_filter {
        hdr_spans.push(Span::styled(
            format!(" [{}]", strip_ansi_and_controls(cluster)),
            Style::default().fg(to_ratatui_color(p.accent_tertiary)),
        ));
    }
    if view.frozen_slots.has_pending_updates() {
        hdr_spans.push(Span::styled(
            " ↻",
            Style::default().fg(to_ratatui_color(p.alert_amber)),
        ));
    }
    if show_keys {
        hdr_spans.push(Span::styled(" · Alt+S", th.muted_style()));
    }
    if visible_count > 0 {
        let count_str = visible_count.to_string();
        let left_w: usize = hdr_spans.iter().map(|sp| sp.content.width()).sum();
        let right_w = count_str.width();
        let hdr_w = hdr_inner.width as usize;
        if left_w + 1 + right_w <= hdr_w {
            hdr_spans.push(Span::raw(" ".repeat(hdr_w - left_w - right_w)));
            hdr_spans.push(Span::styled(count_str, th.muted_style()));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(hdr_spans)).style(th.canvas_style()),
        hdr_inner,
    );
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));

    let body_inner = inner_h_margin(chunks[2]);
    if body_inner.height == 0 || body_inner.width == 0 {
        return (0, 0);
    }

    let folder_map = resolve_sidebar_folders(&visible, view);
    let clamped_cursor = if visible.is_empty() {
        0
    } else {
        view.left_cursor_idx.min(visible.len() - 1)
    };
    let vis_sel = visual_selected_set(view, &visible);
    let left_focused = view.focus == FocusPane::LeftSessions;
    let inner_w = body_inner.width as usize;
    let spacer = visible.len() * 4 < body_inner.height as usize;

    let mut rows: Vec<(Line<'static>, Option<(SessionId, bool)>)> = Vec::new();
    let mut last_folder_key: Option<&str> = None;
    let mut header_row_idx = 0usize;
    let mut cursor_min_top = 0usize;
    let mut cursor_row_start = 0usize;
    let mut cursor_row_end = 0usize;

    for (idx, s) in visible.iter().enumerate() {
        let (eff_phase, eff_bucket) = view
            .frozen_slots
            .badge_for(&s.id)
            .unwrap_or((s.phase, s.bucket));
        let tombstoned = view.frozen_slots.is_tombstoned(&s.id) || s.lifecycle.is_archived();
        let clickable = !tombstoned;

        let folder = folder_map.get(&s.id);
        let folder_key = folder.map(|f| f.key.as_str()).unwrap_or("");
        let folder_label = folder
            .map(|f| f.label.as_str())
            .unwrap_or("(unknown folder)");
        let folder_wt = folder.and_then(|f| f.worktree.as_deref());

        let first_in_folder = if last_folder_key != Some(folder_key) {
            if last_folder_key.is_some()
                && rows.last().is_some_and(|(line, _)| !line.spans.is_empty())
            {
                rows.push((Line::from(""), None));
            }
            header_row_idx = rows.len();
            let hdr_txt = truncate_chars(&strip_ansi_and_controls(folder_label), inner_w);
            rows.push((
                Line::from(Span::styled(hdr_txt, th.repo_header_style())),
                None,
            ));
            last_folder_key = Some(folder_key);
            true
        } else {
            false
        };

        let row_start = rows.len();
        let card_min_top = if first_in_folder {
            header_row_idx
        } else {
            row_start
        };
        let is_active = !tombstoned && view.viewed_session_id() == Some(&s.id);
        let is_cursor = !tombstoned && left_focused && idx == clamped_cursor;
        let is_tombstone_cursor = tombstoned && left_focused && idx == clamped_cursor;
        let is_vis = !tombstoned && left_focused && vis_sel.contains(&idx);
        let show_active = is_active && !left_focused;
        let bar = if is_cursor || show_active {
            Span::styled("▌", th.active_bar_style())
        } else if is_tombstone_cursor {
            Span::styled("▌", th.muted_style())
        } else {
            Span::raw(" ")
        };
        let row_style = if is_tombstone_cursor {
            th.muted_style().add_modifier(Modifier::REVERSED)
        } else if tombstoned {
            th.muted_style()
        } else if is_cursor || is_vis {
            th.selected_style()
        } else if show_active {
            th.active_card_style()
        } else {
            card_tint_for_bucket(th, eff_bucket, eff_phase, s.unread_done)
        };

        let slot_badge = resolve_display_slot(view, s)
            .map(|n| format!("[{n}] "))
            .unwrap_or_else(|| "[·] ".to_string());
        let slot_style = if tombstoned {
            th.muted_style()
        } else {
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD)
        };
        let indent = if s.parent_id.is_some() { "└ " } else { "" };
        let cluster_pill = s
            .triage
            .cluster
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(|c| format!(" [{}]", strip_ansi_and_controls(c)));
        let pill_w = cluster_pill.as_ref().map(|c| c.width()).unwrap_or(0);

        let prefix_w = 1 + slot_badge.width() + indent.width();
        let title_budget = inner_w.saturating_sub(prefix_w + pill_w).max(4);
        let title_raw = strip_ansi_and_controls(&s.title);
        let title_disp = if title_raw.trim().is_empty() {
            "(untitled)".to_string()
        } else {
            title_raw
        };
        let wrapped = wrap_display_width(&title_disp, title_budget, 2);

        let mut line1_spans = vec![
            bar.clone(),
            Span::styled(slot_badge, slot_style),
            Span::raw(format!("{indent}{}", wrapped[0])),
        ];
        if let Some(ref pill) = cluster_pill {
            let pill_st = if tombstoned {
                th.muted_style()
            } else {
                Style::default().fg(to_ratatui_color(p.accent_tertiary))
            };
            line1_spans.push(Span::styled(pill.clone(), pill_st));
        }
        rows.push((
            Line::from(line1_spans).style(row_style),
            Some((s.id.clone(), clickable)),
        ));

        if let Some(second) = wrapped.get(1) {
            rows.push((
                Line::from(vec![bar.clone(), Span::raw(format!("  {second}"))]).style(row_style),
                Some((s.id.clone(), clickable)),
            ));
        }

        // Status + waiting_on dependency count + optional worktree slug
        let mut meta_spans = vec![bar.clone(), Span::raw(" ")];
        if tombstoned {
            meta_spans.push(Span::styled("· archived", th.muted_style()));
        } else {
            if eff_bucket == Some(TriageBucket::Parked)
                && eff_phase == SessionPhase::Idle
                && !s.unread_done
            {
                meta_spans.push(Span::styled(
                    "⏸ parked",
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            } else if eff_bucket == Some(TriageBucket::NeedsDecision)
                && eff_phase == SessionPhase::Idle
                && !s.unread_done
            {
                if s.has_pending_prompt {
                    meta_spans.push(Span::styled(
                        "◆ input",
                        Style::default()
                            .fg(to_ratatui_color(p.accent_secondary))
                            .add_modifier(Modifier::BOLD),
                    ));
                } else {
                    meta_spans.push(Span::styled(
                        "◆ needs",
                        Style::default()
                            .fg(to_ratatui_color(p.alert_amber))
                            .add_modifier(Modifier::BOLD),
                    ));
                }
            } else {
                meta_spans.push(phase_badge(
                    th,
                    eff_phase,
                    s.unread_done,
                    s.started_work_at_ms,
                    now_ms,
                ));
                if eff_bucket == Some(TriageBucket::Parked) {
                    meta_spans.push(Span::styled(
                        " · parked",
                        Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                    ));
                }
            }
            let running_bg = s.bg_tasks.iter().filter(|t| t.running).count();
            if running_bg > 0 {
                meta_spans.push(Span::styled(
                    format!(" · {running_bg} bg"),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            }
            if !s.triage.waiting_on.is_empty() {
                meta_spans.push(Span::styled(
                    format!(" · wait:{}", s.triage.waiting_on.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
            if let Some(wt) = folder_wt {
                let wt_clean = strip_ansi_and_controls(wt);
                if !wt_clean.is_empty() {
                    let used_w: usize = meta_spans.iter().map(|sp| sp.content.width()).sum();
                    let rem = inner_w.saturating_sub(used_w);
                    if rem > 5 {
                        let wt_disp = format!(
                            " · ⎇ {}",
                            truncate_chars(&wt_clean, rem.saturating_sub(5))
                        );
                        meta_spans.push(Span::styled(wt_disp, th.muted_style()));
                    }
                }
            }
        }
        rows.push((
            Line::from(meta_spans).style(row_style),
            Some((s.id.clone(), clickable)),
        ));

        if let Some(ref alert) = s.triage.alert {
            let alert_span = match alert {
                TriageAlert::UnblockedBy { .. } => Span::styled(
                    " ✓ unblocked",
                    Style::default()
                        .fg(to_ratatui_color(p.alert_green))
                        .add_modifier(Modifier::BOLD),
                ),
                TriageAlert::BlockerFailed { .. } => Span::styled(
                    " ! blocker failed",
                    Style::default()
                        .fg(to_ratatui_color(p.alert_red))
                        .add_modifier(Modifier::BOLD),
                ),
            };
            rows.push((
                Line::from(vec![bar.clone(), alert_span]).style(row_style),
                Some((s.id.clone(), clickable)),
            ));
        }

        // 2-line Margin preview
        for mline in margin_preview_lines(s, th, &bar, row_style, inner_w) {
            rows.push((mline, Some((s.id.clone(), clickable))));
        }

        if idx == clamped_cursor {
            cursor_min_top = card_min_top;
            cursor_row_start = row_start;
            cursor_row_end = rows.len();
        }
        if spacer && idx + 1 < visible.len() {
            rows.push((Line::from(""), None));
        }
    }

    if rows.is_empty() {
        let empty_msg = if view.triage_bucket_filter.is_some() || view.cluster_filter.is_some() {
            "No matching sessions"
        } else {
            "No active sessions"
        };
        rows.push((
            Line::from(Span::styled(empty_msg, th.muted_style())),
            None,
        ));
    }

    let view_h = body_inner.height as usize;
    let max_scroll = rows.len().saturating_sub(view_h);
    let mut scroll = view.left_scroll.min(max_scroll);
    if !visible.is_empty() {
        let want_top = if cursor_row_end.saturating_sub(cursor_min_top) <= view_h {
            cursor_min_top
        } else {
            cursor_row_start
        };
        if want_top < scroll {
            scroll = want_top;
        } else if cursor_row_end > scroll + view_h {
            scroll = cursor_row_end.saturating_sub(view_h);
        }
    }
    let end = (scroll + view_h).min(rows.len());

    let mut out_lines = Vec::with_capacity(end.saturating_sub(scroll));
    let mut plain = Vec::with_capacity(end.saturating_sub(scroll));
    let mut hitboxes = Vec::new();
    for (rel_y, (line, sess_meta)) in rows[scroll..end].iter().enumerate() {
        if let Some((sid, is_clickable)) = sess_meta {
            let (padded, clean) =
                pad_line_full_width(line.clone(), inner_w, line.style, p.no_bg, true);
            plain.push(clean);
            if *is_clickable {
                hitboxes.push((
                    Rect {
                        x: body_inner.x,
                        y: body_inner.y + rel_y as u16,
                        width: body_inner.width,
                        height: 1,
                    },
                    sid.clone(),
                ));
            }
            out_lines.push(padded);
        } else {
            plain.push(line_plain_text(line).trim_end().to_string());
            out_lines.push(line.clone());
        }
    }

    hit_map.pane_rects[0] = body_inner;
    hit_map.pane_lines[0] = plain;
    hit_map.left_card_hitboxes = hitboxes;

    frame.render_widget(Paragraph::new(out_lines).style(th.canvas_style()), body_inner);
    (max_scroll, visible.len())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use agy_protocol::session::{LifecycleState, MarginPreview, SessionId, SessionPhase};
    use agy_protocol::triage::{TriageAlert, TriageBucket, TriageMeta};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::state::modal::AppModal;
    use crate::state::replica::ReplicaStore;
    use crate::state::view::{ClientViewState, FocusPane};
    use crate::theme::ThemeStyles;
    use crate::ui::render;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;

    fn make_session(
        id: &str,
        slot: u16,
        title: &str,
        bucket: TriageBucket,
        phase: SessionPhase,
    ) -> agy_protocol::session::SessionSummaryLite {
        agy_protocol::session::SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: bucket == TriageBucket::Parked,
            },
            title: title.to_string(),
            repo_group: "repo".to_string(),
            cwd: "/tmp/repo".to_string(),
            phase,
            bucket: Some(bucket),
            message_count: 1,
            touched: true,
            ..Default::default()
        }
    }

    fn screen_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_orca_t3_buckets_badges_alerts_and_margin_preview() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session(
            "s1",
            1,
            "Auth Fix",
            TriageBucket::NeedsDecision,
            SessionPhase::WaitingInput,
        );
        s1.cwd = "/tmp/alpha".to_string();
        s1.triage = TriageMeta {
            rev: 2,
            cluster: Some("auth".into()),
            waiting_on: BTreeSet::from([SessionId::from("s2")]),
            alert: Some(TriageAlert::UnblockedBy {
                session_id: SessionId::from("s2"),
            }),
            ..Default::default()
        };
        s1.margin_preview = MarginPreview {
            goal: Some("Rotate HMAC key".into()),
            stance: Some("fine".into()),
            take_label: Some("clean".into()),
            take_ok: true,
            outcome_label: Some("ready".into()),
            outcome_kind: None,
            steps_done: 2,
            steps_total: 4,
            diag_ok: true,
            diag_errors: 0,
            watchdog_ok: true,
        };

        let mut s2 = make_session("s2", 2, "Tests", TriageBucket::Running, SessionPhase::Working);
        s2.cwd = "/tmp/alpha".to_string();
        s2.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("s3"),
        });
        let mut s3 = make_session("s3", 3, "Docs", TriageBucket::Parked, SessionPhase::Idle);
        s3.cwd = "/tmp/beta".to_string();
        let mut s4 = make_session("s4", 4, "Scratch", TriageBucket::Idle, SessionPhase::Idle);
        s4.cwd = "/tmp/beta".to_string();

        for s in [&s1, &s2, &s3, &s4] {
            replica.sessions.insert(s.id.clone(), s.clone());
        }

        let mut view = ClientViewState::new("/tmp/alpha".into(), None);
        view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
        view.frozen_slots.sync_from_sessions(
            &replica.sessions,
            vec![s1.id.clone(), s2.id.clone(), s3.id.clone(), s4.id.clone()],
            1_000,
        );

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 42)).unwrap();
        let mut frame_out = None;
        term.draw(|f| {
            frame_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();

        let txt = screen_text(&term);
        assert!(txt.contains("Sessions"));
        assert!(txt.contains("alpha"));
        assert!(txt.contains("beta"));
        assert!(txt.contains("◆ input"));
        assert!(txt.contains("⏸ parked"));
        assert!(txt.contains("· idle"));
        assert!(txt.contains("[1] Auth Fix"));
        assert!(txt.contains("[auth]"));
        assert!(txt.contains("wait:1"));
        assert!(txt.contains("✓ unblocked"));
        assert!(txt.contains("Rotate HMAC key"));
        assert!(txt.contains("2/4"));
        assert!(txt.contains("ready"));
        assert!(txt.contains("! blocker failed"));

        let out = frame_out.unwrap();
        let buf = term.backend().buffer();
        let find_header_y = |needle: &str| {
            (0..buf.area.height)
                .find(|&y| {
                    let row: String = (0..34).map(|x| buf[(x, y)].symbol()).collect();
                    row.contains(needle) && !row.contains("[1]") && !row.contains("[3]")
                })
                .expect("folder header row present")
        };
        let alpha_y = find_header_y("alpha");
        let beta_y = find_header_y("beta");
        assert!(
            !out.hit_map
                .left_card_hitboxes
                .iter()
                .any(|(r, _)| r.y == alpha_y || r.y == beta_y),
            "folder header rows must not be clickable card hitboxes"
        );
        assert!(out.hit_map.left_card_hitboxes.iter().any(|(_, id)| id == &s1.id));
        assert!(out.hit_map.left_card_hitboxes.iter().any(|(_, id)| id == &s2.id));
    }

    #[test]
    fn groups_sessions_by_folder_in_stable_slot_order_with_blank_separators() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session("s1", 1, "Alpha Idle", TriageBucket::Idle, SessionPhase::Idle);
        s1.cwd = "/tmp/alpha".to_string();
        let mut s2 = make_session("s2", 2, "Beta Run", TriageBucket::Running, SessionPhase::Working);
        s2.cwd = "/tmp/beta".to_string();
        let mut s3 = make_session("s3", 3, "Alpha Run", TriageBucket::Running, SessionPhase::Working);
        s3.cwd = "/tmp/alpha".to_string();
        let mut s4 = make_session("s4", 4, "Beta Idle", TriageBucket::Idle, SessionPhase::Idle);
        s4.cwd = "/tmp/beta".to_string();

        for s in [&s1, &s2, &s3, &s4] {
            replica.sessions.insert(s.id.clone(), s.clone());
        }

        let view = ClientViewState::new("/tmp/alpha".into(), None);
        let ordered = crate::queries::sessions::triage_ordered_active_ids(&replica, &view);
        assert_eq!(ordered, vec![s1.id.clone(), s3.id.clone(), s2.id.clone(), s4.id.clone()]);

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        // Height 18 -> body height 16 == visible.len() * 4, so `spacer` is false.
        let mut term = Terminal::new(TestBackend::new(140, 18)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();

        let buf = term.backend().buffer();
        let sidebar_lines: Vec<String> = (0..buf.area.height)
            .map(|y| (0..32).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        let alpha_hdr = sidebar_lines.iter().position(|l| l.trim() == "alpha").unwrap();
        let s3_line = sidebar_lines.iter().position(|l| l.contains("[3] Alpha Run")).unwrap();
        let beta_hdr = sidebar_lines.iter().position(|l| l.trim() == "beta").unwrap();
        let s4_line = sidebar_lines.iter().position(|l| l.contains("[4] Beta Idle")).unwrap();
        assert!(alpha_hdr < s3_line && s3_line < beta_hdr && beta_hdr < s4_line);
        assert!(
            sidebar_lines[beta_hdr - 1].trim().is_empty(),
            "distinct folder groups must keep a blank separator line even when spacer is false"
        );
    }

    #[test]
    fn disambiguates_duplicate_folder_basenames_and_merges_dot_worktrees() {
        let mut view = ClientViewState::new(
            "/home/u/Projects/repo".into(),
            Some(std::path::PathBuf::from("/home/u")),
        );
        view.is_remote = true;

        let mut app1 = make_session("a1", 1, "App1", TriageBucket::Idle, SessionPhase::Idle);
        app1.cwd = "/home/u/Projects/app".to_string();
        let mut app2 = make_session("a2", 2, "App2", TriageBucket::Idle, SessionPhase::Idle);
        app2.cwd = "/home/u/Work/app".to_string();
        let mut dup1 = make_session("d1", 3, "Dup1", TriageBucket::Idle, SessionPhase::Idle);
        dup1.cwd = "/home/u/a/x/dup".to_string();
        let mut dup2 = make_session("d2", 4, "Dup2", TriageBucket::Idle, SessionPhase::Idle);
        dup2.cwd = "/home/u/b/x/dup".to_string();
        let mut home = make_session("h1", 5, "Home", TriageBucket::Idle, SessionPhase::Idle);
        home.cwd = "/home/u".to_string();
        let mut repo_main = make_session("r1", 6, "Main", TriageBucket::Idle, SessionPhase::Idle);
        repo_main.cwd = "/home/u/Projects/repo".to_string();
        let mut repo_wt = make_session("r2", 7, "WT", TriageBucket::Idle, SessionPhase::Idle);
        repo_wt.cwd = "/home/u/Projects/repo/.worktrees/feat-a".to_string();
        let mut empty_with_repo =
            make_session("e1", 8, "EmptyRepo", TriageBucket::Idle, SessionPhase::Idle);
        empty_with_repo.cwd = String::new();
        empty_with_repo.repo_group = "fallback-grp".to_string();
        let mut empty_unknown =
            make_session("e2", 9, "EmptyUnk", TriageBucket::Idle, SessionPhase::Idle);
        empty_unknown.cwd = String::new();
        empty_unknown.repo_group = String::new();

        let all = [
            &app1,
            &app2,
            &dup1,
            &dup2,
            &home,
            &repo_main,
            &repo_wt,
            &empty_with_repo,
            &empty_unknown,
        ];
        let map = crate::queries::sessions::resolve_sidebar_folders(&all, &view);
        assert_eq!(map[&app1.id].label, "Projects/app");
        assert_eq!(map[&app2.id].label, "Work/app");
        assert_eq!(map[&dup1.id].label, "~/a/x/dup");
        assert_eq!(map[&dup2.id].label, "~/b/x/dup");
        assert_eq!(map[&home.id].label, "~");
        assert_eq!(map[&repo_main.id].label, "repo");
        assert_eq!(map[&repo_wt.id].label, "repo");
        assert_eq!(map[&repo_main.id].key, map[&repo_wt.id].key);
        assert_eq!(map[&repo_main.id].worktree, None);
        assert_eq!(map[&repo_wt.id].worktree.as_deref(), Some("feat-a"));
        assert_eq!(map[&empty_with_repo.id].label, "fallback-grp");
        assert_eq!(map[&empty_unknown.id].label, "(unknown folder)");

        let mut replica = ReplicaStore::new();
        replica.sessions.insert(repo_main.id.clone(), repo_main.clone());
        replica.sessions.insert(repo_wt.id.clone(), repo_wt.clone());
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();
        let txt = screen_text(&term);
        assert!(txt.contains("repo"));
        assert!(!txt.contains("Projects/repo"));
        assert!(txt.contains("⎇ feat-a"));
    }

    #[test]
    fn scrolling_up_to_first_card_in_folder_keeps_folder_header_visible() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session("s1", 1, "Alpha 1", TriageBucket::Idle, SessionPhase::Idle);
        s1.cwd = "/tmp/alpha".to_string();
        let mut s2 = make_session("s2", 2, "Alpha 2", TriageBucket::Idle, SessionPhase::Idle);
        s2.cwd = "/tmp/alpha".to_string();
        let mut s3 = make_session("s3", 3, "Beta 1", TriageBucket::Idle, SessionPhase::Idle);
        s3.cwd = "/tmp/beta".to_string();
        let mut s4 = make_session("s4", 4, "Beta 2", TriageBucket::Idle, SessionPhase::Idle);
        s4.cwd = "/tmp/beta".to_string();
        for s in [&s1, &s2, &s3, &s4] {
            replica.sessions.insert(s.id.clone(), s.clone());
        }

        let mut view = ClientViewState::new("/tmp/alpha".into(), None);
        view.focus = FocusPane::LeftSessions;
        view.left_cursor_idx = 2; // first card in beta
        view.left_scroll = 99;

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 9)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();
        let txt = screen_text(&term);
        assert!(txt.contains("beta"), "beta folder header must stay visible above its first card");
        assert!(txt.contains("[3] Beta 1"));
    }

    #[test]
    fn remote_mode_groups_folders_lexically_without_local_fs() {
        let mut view = ClientViewState::new("/remote/work/proj".into(), None);
        view.is_remote = true;

        let mut s1 = make_session("s1", 1, "Root", TriageBucket::Idle, SessionPhase::Idle);
        s1.cwd = "/remote/work/proj".to_string();
        let mut s2 = make_session("s2", 2, "WT", TriageBucket::Idle, SessionPhase::Idle);
        s2.cwd = "/remote/work/proj/.worktrees/wt1".to_string();
        let mut s3 = make_session("s3", 3, "DotDot", TriageBucket::Idle, SessionPhase::Idle);
        s3.cwd = "/remote/work/proj/../proj".to_string();

        let map = crate::queries::sessions::resolve_sidebar_folders(&[&s1, &s2, &s3], &view);
        assert_eq!(map[&s1.id].key, "/remote/work/proj");
        assert_eq!(map[&s2.id].key, "/remote/work/proj");
        assert_eq!(map[&s3.id].key, "/remote/work/proj");
        assert_eq!(map[&s1.id].label, "proj");
        assert_eq!(map[&s2.id].worktree.as_deref(), Some("wt1"));
        assert_eq!(map[&s3.id].worktree, None);
    }

    #[test]
    fn frozen_slot_order_holds_card_positions_when_bucket_updates() {
        let mut sessions = BTreeMap::new();
        let s1 = make_session("s1", 1, "Worker", TriageBucket::Running, SessionPhase::Working);
        let s2 = make_session("s2", 2, "Waiter", TriageBucket::NeedsDecision, SessionPhase::Idle);
        sessions.insert(s1.id.clone(), s1.clone());
        sessions.insert(s2.id.clone(), s2.clone());

        let mut replica = ReplicaStore::new();
        replica.sessions = sessions.clone();

        let mut view = ClientViewState::new("/tmp/repo".into(), None);
        view.frozen_slots
            .sync_from_sessions(&replica.sessions, vec![s2.id.clone(), s1.id.clone()], 1_000);
        view.frozen_slots.freeze(1_100);

        let mut s1_updated = s1.clone();
        s1_updated.bucket = Some(TriageBucket::NeedsDecision);
        s1_updated.phase = SessionPhase::Idle;
        replica.sessions.insert(s1_updated.id.clone(), s1_updated);
        view.frozen_slots
            .sync_from_sessions(&replica.sessions, vec![s1.id.clone(), s2.id.clone()], 1_200);

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_200));
        })
        .unwrap();

        let hitboxes = &out.unwrap().hit_map.left_card_hitboxes;
        let y_s2 = hitboxes
            .iter()
            .find(|(_, id)| id == &s2.id)
            .map(|(r, _)| r.y)
            .unwrap();
        let y_s1 = hitboxes
            .iter()
            .find(|(_, id)| id == &s1.id)
            .map(|(r, _)| r.y)
            .unwrap();
        assert!(y_s2 < y_s1, "s2 must stay above s1 during freeze window");
    }

    #[test]
    fn tombstoned_archived_card_holds_position_during_freeze_window_until_expiry() {
        let s1 = make_session("s1", 1, "Worker", TriageBucket::Running, SessionPhase::Working);
        let s2 = make_session("s2", 2, "Second", TriageBucket::Idle, SessionPhase::Idle);

        let mut replica = ReplicaStore::new();
        replica.sessions.insert(s1.id.clone(), s1.clone());
        replica.sessions.insert(s2.id.clone(), s2.clone());

        let mut view = ClientViewState::new("/tmp/repo".into(), None);
        view.frozen_slots
            .sync_from_sessions(&replica.sessions, vec![s1.id.clone(), s2.id.clone()], 1_000);

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();

        let mut before_out = None;
        term.draw(|f| {
            before_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();
        let y_s2_before = before_out
            .unwrap()
            .hit_map
            .left_card_hitboxes
            .iter()
            .find(|(_, id)| id == &s2.id)
            .map(|(r, _)| r.y)
            .unwrap();

        // Freeze at t=1_100 (window expires at t=2_600), then archive s1 at t=1_200.
        view.frozen_slots.freeze(1_100);
        let mut s1_archived = s1.clone();
        s1_archived.lifecycle = LifecycleState::Archived {
            archived_at_ms: 1_200,
            parked_before_archive: false,
        };
        s1_archived.bucket = None;
        replica.sessions.insert(s1_archived.id.clone(), s1_archived);
        view.frozen_slots
            .sync_from_sessions(&replica.sessions, vec![s2.id.clone()], 1_200);
        assert!(view.frozen_slots.is_tombstoned(&s1.id));

        let mut frozen_out = None;
        term.draw(|f| {
            frozen_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_500));
        })
        .unwrap();
        let frozen_txt = screen_text(&term);
        assert!(frozen_txt.contains("Worker"));
        assert!(frozen_txt.contains("· archived"));

        let frozen_hitboxes = &frozen_out.unwrap().hit_map.left_card_hitboxes;
        assert!(
            !frozen_hitboxes.iter().any(|(_, id)| id == &s1.id),
            "tombstoned archived row must not expose clickable hitbox"
        );
        let y_s2_frozen = frozen_hitboxes
            .iter()
            .find(|(_, id)| id == &s2.id)
            .map(|(r, _)| r.y)
            .unwrap();
        assert_eq!(
            y_s2_frozen, y_s2_before,
            "s2 must not shift up while s1 is tombstoned in the 1,500ms freeze window"
        );

        // Once 1,500ms elapses (t=2_600), s1 disappears and s2 shifts up cleanly.
        view.frozen_slots
            .flush_if_expired(&replica.sessions, vec![s2.id.clone()], 2_600);
        let mut after_out = None;
        term.draw(|f| {
            after_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 2_600));
        })
        .unwrap();
        let after_txt = screen_text(&term);
        assert!(!after_txt.contains("Worker"));
        let y_s2_after = after_out
            .unwrap()
            .hit_map
            .left_card_hitboxes
            .iter()
            .find(|(_, id)| id == &s2.id)
            .map(|(r, _)| r.y)
            .unwrap();
        assert!(y_s2_after < y_s2_before);
    }

    #[test]
    fn sidebar_highlights_only_active_when_unfocused_and_only_cursor_when_focused() {
        let s1 = make_session("s1", 1, "First", TriageBucket::Idle, SessionPhase::Idle);
        let s2 = make_session("s2", 2, "Second", TriageBucket::Idle, SessionPhase::Idle);

        let mut replica = ReplicaStore::new();
        replica.sessions.insert(s1.id.clone(), s1.clone());
        replica.sessions.insert(s2.id.clone(), s2.clone());

        let mut view = ClientViewState::new("/tmp/repo".into(), None);
        view.viewed_session_id = Some(s1.id.clone());
        view.focus = FocusPane::CenterComposer;
        view.left_cursor_idx = 1;
        view.frozen_slots.sync_from_sessions(
            &replica.sessions,
            vec![s1.id.clone(), s2.id.clone()],
            1_000,
        );

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();

        // Unfocused: only viewed_session_id (s1) shows bar and active_card_style bg.
        let mut unfocused_out = None;
        term.draw(|f| {
            unfocused_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();
        let hitboxes = &unfocused_out.unwrap().hit_map.left_card_hitboxes;
        let s1_rect = hitboxes.iter().find(|(_, id)| id == &s1.id).unwrap().0;
        let s2_rect = hitboxes.iter().find(|(_, id)| id == &s2.id).unwrap().0;
        let buf = term.backend().buffer();
        assert_eq!(buf[(s1_rect.x, s1_rect.y)].symbol(), "▌");
        assert_eq!(buf[(s1_rect.x, s1_rect.y)].bg, theme.active_card_style().bg.unwrap());
        assert_eq!(buf[(s2_rect.x, s2_rect.y)].symbol(), " ");
        assert_ne!(buf[(s2_rect.x, s2_rect.y)].bg, theme.active_card_style().bg.unwrap());
        assert_ne!(buf[(s2_rect.x, s2_rect.y)].bg, theme.selected_style().bg.unwrap());

        // Focused with cursor on s2 while viewed_session_id is still s1:
        // only s2 shows bar and selected_style bg; s1 drops bar and active/selected bg.
        view.focus = FocusPane::LeftSessions;
        let mut focused_out = None;
        term.draw(|f| {
            focused_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();
        let fhit = &focused_out.unwrap().hit_map.left_card_hitboxes;
        let fs1_rect = fhit.iter().find(|(_, id)| id == &s1.id).unwrap().0;
        let fs2_rect = fhit.iter().find(|(_, id)| id == &s2.id).unwrap().0;
        let fbuf = term.backend().buffer();
        assert_eq!(fbuf[(fs2_rect.x, fs2_rect.y)].symbol(), "▌");
        assert_eq!(fbuf[(fs2_rect.x, fs2_rect.y)].bg, theme.selected_style().bg.unwrap());
        assert_eq!(fbuf[(fs1_rect.x, fs1_rect.y)].symbol(), " ");
        assert_ne!(fbuf[(fs1_rect.x, fs1_rect.y)].bg, theme.active_card_style().bg.unwrap());
        assert_ne!(fbuf[(fs1_rect.x, fs1_rect.y)].bg, theme.selected_style().bg.unwrap());

        // Unfocused with stale visual_select still highlights only viewed_session_id (s1).
        view.focus = FocusPane::CenterComposer;
        view.visual_select.toggle(s2.id.0.clone());
        let mut vis_unfocused_out = None;
        term.draw(|f| {
            vis_unfocused_out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();
        let vhit = &vis_unfocused_out.unwrap().hit_map.left_card_hitboxes;
        let vs1_rect = vhit.iter().find(|(_, id)| id == &s1.id).unwrap().0;
        let vs2_rect = vhit.iter().find(|(_, id)| id == &s2.id).unwrap().0;
        let vbuf = term.backend().buffer();
        assert_eq!(vbuf[(vs1_rect.x, vs1_rect.y)].symbol(), "▌");
        assert_eq!(vbuf[(vs1_rect.x, vs1_rect.y)].bg, theme.active_card_style().bg.unwrap());
        assert_eq!(vbuf[(vs2_rect.x, vs2_rect.y)].symbol(), " ");
        assert_ne!(vbuf[(vs2_rect.x, vs2_rect.y)].bg, theme.selected_style().bg.unwrap());
    }
}
