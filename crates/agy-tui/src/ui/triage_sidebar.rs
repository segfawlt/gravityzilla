use std::collections::BTreeSet;

use agy_protocol::session::{SessionId, SessionPhase, SessionSummaryLite, ToastSeverity};
use agy_protocol::triage::{TriageAlert, TriageBucket};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::spinner_frame;
use crate::markdown::pad_line_full_width;
use crate::queries::sessions::{resolve_sidebar_folders, shortcuts_visible, sidebar_sessions};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, FocusPane, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::{line_plain_text, render_horizontal_rule, truncate_chars};
use crate::widgets::details_parser::strip_ansi_and_controls;

const MIN_CLOSE_GAP: usize = 2;
const MIN_INFO_GAP: usize = 2;

struct SidebarRow {
    line: Line<'static>,
    hit: Option<(SessionId, bool, bool)>,
}

fn sidebar_inner_rect(area: Rect) -> Rect {
    if area.width > 2 {
        Rect {
            x: area.x,
            y: area.y,
            width: area.width - 1,
            height: area.height,
        }
    } else {
        area
    }
}

fn bucket_short_label(bucket: TriageBucket) -> &'static str {
    match bucket {
        TriageBucket::NeedsDecision => "needs",
        TriageBucket::Running => "run",
        TriageBucket::Parked => "parked",
        TriageBucket::Idle => "idle",
    }
}

fn to_single_line_text(raw: &str) -> String {
    strip_ansi_and_controls(raw)
        .chars()
        .map(|c| {
            if c.is_control() || c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_card_title(
    raw_title: &str,
    line1_max_w: usize,
    line2_max_w: usize,
) -> (String, Option<String>) {
    let cleaned = to_single_line_text(raw_title);
    let clean = if cleaned.is_empty() {
        "(untitled)".to_string()
    } else {
        cleaned
    };
    let max1 = line1_max_w.max(1);
    let max2 = line2_max_w.max(1);
    if clean.width() <= max1 {
        return (clean, None);
    }

    let mut cur_w = 0usize;
    let mut last_space: Option<usize> = None;
    let mut split_at: Option<usize> = None;
    for (idx, ch) in clean.char_indices() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cur_w + cw > max1 {
            if ch == ' ' {
                split_at = Some(idx);
            } else if let Some(sp) = last_space {
                split_at = Some(sp);
            } else if idx > 0 {
                split_at = Some(idx);
            } else {
                split_at = Some(ch.len_utf8());
            }
            break;
        }
        if ch == ' ' {
            last_space = Some(idx);
        }
        cur_w += cw;
    }

    let byte_idx = split_at.unwrap_or(clean.len());
    let line1 = clean[..byte_idx].trim_end().to_string();
    let rest = clean[byte_idx..].trim_start();
    if line1.is_empty() {
        return (truncate_chars(&clean, max1), None);
    }
    if rest.is_empty() {
        return (line1, None);
    }
    let line2 = if rest.width() <= max2 {
        rest.to_string()
    } else {
        truncate_chars(rest, max2)
    };
    (line1, Some(line2))
}

fn finish_truncated_spans(
    mut out: Vec<Span<'static>>,
    mut used: usize,
    fallback_style: Style,
) -> (Vec<Span<'static>>, usize) {
    while let Some(last) = out.last_mut() {
        let trimmed = last.content.trim_end();
        if trimmed.len() == last.content.len() {
            break;
        }
        let dropped = last.content.width().saturating_sub(trimmed.width());
        used = used.saturating_sub(dropped);
        if trimmed.is_empty() {
            out.pop();
        } else {
            last.content = std::borrow::Cow::Owned(trimmed.to_string());
            break;
        }
    }
    let ellipsis_style = out.last().map(|sp| sp.style).unwrap_or(fallback_style);
    out.push(Span::styled("…".to_string(), ellipsis_style));
    (out, used + 1)
}

fn clamp_styled_parts(parts: Vec<(String, Style)>, max_w: usize) -> (Vec<Span<'static>>, usize) {
    if max_w == 0 || parts.is_empty() {
        return (Vec::new(), 0);
    }
    let total_w: usize = parts.iter().map(|(s, _)| s.width()).sum();
    if total_w <= max_w {
        let spans = parts
            .into_iter()
            .map(|(s, st)| Span::styled(s, st))
            .collect();
        return (spans, total_w);
    }
    let fallback_style = parts[0].1;
    if max_w == 1 {
        return (vec![Span::styled("…".to_string(), fallback_style)], 1);
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    let limit = max_w - 1;
    let mut remaining_non_empty = false;
    for (idx, (s, st)) in parts.iter().enumerate() {
        if used >= limit {
            remaining_non_empty = parts[idx..].iter().any(|(rem, _)| !rem.is_empty());
            break;
        }
        let mut buf = String::new();
        for ch in s.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > limit {
                if !buf.is_empty() {
                    out.push(Span::styled(buf, *st));
                }
                return finish_truncated_spans(out, used, fallback_style);
            }
            buf.push(ch);
            used += cw;
        }
        if !buf.is_empty() {
            out.push(Span::styled(buf, *st));
        }
    }
    if remaining_non_empty {
        return finish_truncated_spans(out, used, fallback_style);
    }
    (out, used)
}

fn join_styled_parts(parts: Vec<(String, Style)>) -> Vec<(String, Style)> {
    let mut joined = Vec::with_capacity(parts.len().saturating_mul(2));
    for (idx, (txt, st)) in parts.into_iter().enumerate() {
        if idx > 0 {
            joined.push((" ".to_string(), Style::default()));
        }
        joined.push((txt, st));
    }
    joined
}

fn format_info_row(
    bar: &Span<'static>,
    num_width: usize,
    info_left: Option<Vec<(String, Style)>>,
    status_right: Vec<(String, Style)>,
    inner_w: usize,
    row_style: Style,
) -> Line<'static> {
    let sub_indent_w = 1 + num_width + 1;
    let avail = inner_w.saturating_sub(sub_indent_w);
    let mut spans = vec![bar.clone(), Span::raw(" ".repeat(num_width + 1))];

    if status_right.is_empty() {
        if let Some(left_parts) = info_left {
            let (left_spans, _) = clamp_styled_parts(left_parts, avail);
            spans.extend(left_spans);
        }
        return Line::from(spans).style(row_style);
    }

    let (right_spans, right_w) = clamp_styled_parts(join_styled_parts(status_right), avail);
    if let Some(left_parts) = info_left {
        let min_gap = if avail.saturating_sub(right_w) > MIN_INFO_GAP {
            MIN_INFO_GAP
        } else {
            1
        };
        let left_max = avail.saturating_sub(right_w + min_gap);
        let (left_spans, left_w) = clamp_styled_parts(left_parts, left_max);
        let gap = avail.saturating_sub(left_w + right_w);
        spans.extend(left_spans);
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
        spans.extend(right_spans);
    } else {
        let gap = avail.saturating_sub(right_w);
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
        spans.extend(right_spans);
    }
    Line::from(spans).style(row_style)
}

fn visual_selected_set(view: &ClientViewState, visible: &[&SessionSummaryLite]) -> BTreeSet<usize> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardPrimaryStatus {
    Working,
    Aborted,
    Failed,
    BlockerFailed,
    NeedsInput,
    Blocked,
    Unblocked,
    NextStep,
    Caveats { unverified: bool },
    UnreadFinished,
    WaitingOrParked,
    None,
}

fn classify_card_primary_status(
    s: &SessionSummaryLite,
    eff_phase: SessionPhase,
    eff_bucket: Option<TriageBucket>,
    outcome_kind_norm: Option<&str>,
) -> CardPrimaryStatus {
    if eff_phase == SessionPhase::Working {
        CardPrimaryStatus::Working
    } else if eff_phase == SessionPhase::Aborted {
        CardPrimaryStatus::Aborted
    } else if eff_phase == SessionPhase::Failed {
        CardPrimaryStatus::Failed
    } else if matches!(s.triage.alert, Some(TriageAlert::BlockerFailed { .. })) {
        CardPrimaryStatus::BlockerFailed
    } else if eff_phase == SessionPhase::WaitingInput
        || s.has_pending_prompt
        || matches!(outcome_kind_norm, Some("needs_input"))
        || (eff_bucket == Some(TriageBucket::NeedsDecision)
            && !s.unread_done
            && outcome_kind_norm.is_none()
            && s.triage.alert.is_none())
    {
        CardPrimaryStatus::NeedsInput
    } else if s.quota_resume_at_ms.is_some() {
        CardPrimaryStatus::WaitingOrParked
    } else if matches!(outcome_kind_norm, Some("blocked" | "fail" | "error")) {
        CardPrimaryStatus::Blocked
    } else if matches!(s.triage.alert, Some(TriageAlert::UnblockedBy { .. })) {
        CardPrimaryStatus::Unblocked
    } else if matches!(outcome_kind_norm, Some("next_step")) {
        CardPrimaryStatus::NextStep
    } else if matches!(
        outcome_kind_norm,
        Some("caveats" | "warn" | "pause" | "partial")
    ) {
        let unverified = s
            .margin_preview
            .outcome_label
            .as_deref()
            .is_some_and(|l| l.trim().eq_ignore_ascii_case("unverified"));
        CardPrimaryStatus::Caveats { unverified }
    } else if s.unread_done {
        CardPrimaryStatus::UnreadFinished
    } else if !s.triage.waiting_on.is_empty() || eff_bucket == Some(TriageBucket::Parked) {
        CardPrimaryStatus::WaitingOrParked
    } else {
        CardPrimaryStatus::None
    }
}

fn resolve_card_accent(
    primary: CardPrimaryStatus,
    unread_done: bool,
    tombstoned: bool,
    is_active: bool,
    is_busy: bool,
) -> Option<ToastSeverity> {
    if tombstoned || is_active || is_busy || !unread_done {
        return None;
    }
    match primary {
        CardPrimaryStatus::Aborted
        | CardPrimaryStatus::Failed
        | CardPrimaryStatus::BlockerFailed
        | CardPrimaryStatus::Blocked => Some(ToastSeverity::Error),
        CardPrimaryStatus::NeedsInput | CardPrimaryStatus::Caveats { .. } => {
            Some(ToastSeverity::Warning)
        }
        CardPrimaryStatus::Unblocked
        | CardPrimaryStatus::NextStep
        | CardPrimaryStatus::UnreadFinished
        | CardPrimaryStatus::WaitingOrParked
        | CardPrimaryStatus::None
        | CardPrimaryStatus::Working => Some(ToastSeverity::Success),
    }
}

fn build_status_right_parts(
    s: &SessionSummaryLite,
    eff_bucket: Option<TriageBucket>,
    primary: CardPrimaryStatus,
    tombstoned: bool,
    th: &ThemeStyles,
    now_ms: u64,
) -> Vec<(String, Style)> {
    if tombstoned {
        return vec![("· archived".to_string(), th.muted_style())];
    }
    let is_busy = primary == CardPrimaryStatus::Working;
    let mp = &s.margin_preview;
    let pill_opt = (mp.steps_total > 0).then(|| {
        let pill_tone = if is_busy || mp.steps_done < mp.steps_total {
            SemanticTone::AccentPrimary
        } else if s.unread_done
            && matches!(
                primary,
                CardPrimaryStatus::Unblocked
                    | CardPrimaryStatus::NextStep
                    | CardPrimaryStatus::UnreadFinished
            )
        {
            SemanticTone::HealthyGreen
        } else {
            SemanticTone::NeutralMuted
        };
        (
            format!("{}/{}", mp.steps_done, mp.steps_total),
            th.tone_style(pill_tone, false),
        )
    });

    if is_busy {
        let spin = spinner_frame(now_ms);
        return if let Some(pill) = pill_opt {
            vec![
                pill,
                (
                    spin.to_string(),
                    th.tone_style(SemanticTone::AccentPrimary, false),
                ),
            ]
        } else {
            vec![(
                format!("{spin} working"),
                th.tone_style(SemanticTone::AccentPrimary, false),
            )]
        };
    }

    let mut parts = Vec::new();
    if !mp.diag_ok || mp.diag_errors > 0 {
        let lbl = if mp.diag_errors > 0 {
            format!("diag ✗{}", mp.diag_errors)
        } else {
            "diag ✗".to_string()
        };
        parts.push((lbl, th.tone_style(SemanticTone::CriticalRed, false)));
    }
    if !mp.watchdog_ok {
        parts.push((
            "!watch".to_string(),
            th.tone_style(SemanticTone::WarningAmber, false),
        ));
    }
    if let Some(pill) = pill_opt {
        parts.push(pill);
    }

    match primary {
        CardPrimaryStatus::Working => {}
        CardPrimaryStatus::Aborted => {
            parts.push((
                "✗ aborted".to_string(),
                th.tone_style(SemanticTone::CriticalRed, false),
            ));
        }
        CardPrimaryStatus::Failed => {
            parts.push((
                "✗ failed".to_string(),
                th.tone_style(SemanticTone::CriticalRed, false),
            ));
        }
        CardPrimaryStatus::BlockerFailed => {
            parts.push((
                "! blocker failed".to_string(),
                th.tone_style(SemanticTone::CriticalRed, false),
            ));
        }
        CardPrimaryStatus::NeedsInput => {
            parts.push((
                "? need input".to_string(),
                th.tone_style(SemanticTone::WarningAmber, false),
            ));
        }
        CardPrimaryStatus::Blocked => {
            parts.push((
                "✗ blocked".to_string(),
                th.tone_style(SemanticTone::CriticalRed, false),
            ));
        }
        CardPrimaryStatus::Unblocked => {
            parts.push((
                "✓ unblocked".to_string(),
                th.tone_style(SemanticTone::HealthyGreen, false),
            ));
        }
        CardPrimaryStatus::NextStep => {
            let tone = if s.unread_done {
                SemanticTone::HealthyGreen
            } else {
                SemanticTone::NeutralMuted
            };
            parts.push(("→ next step".to_string(), th.tone_style(tone, false)));
        }
        CardPrimaryStatus::Caveats { unverified } => {
            let label = if unverified {
                "! unverified"
            } else {
                "! caveats"
            };
            parts.push((
                label.to_string(),
                th.tone_style(SemanticTone::WarningAmber, false),
            ));
        }
        CardPrimaryStatus::UnreadFinished => {
            parts.push((
                "✓ finished".to_string(),
                th.tone_style(SemanticTone::HealthyGreen, false),
            ));
        }
        CardPrimaryStatus::WaitingOrParked => {
            if let Some(resume_ms) = s.quota_resume_at_ms {
                let cd = crate::widgets::quota_fmt::format_quota_reset(
                    Some(resume_ms),
                    0,
                    now_ms,
                    false,
                );
                parts.push((
                    format!("◷ quota {cd}"),
                    th.tone_style(SemanticTone::WarningAmber, false),
                ));
            }
            if !s.triage.waiting_on.is_empty() {
                parts.push((
                    format!("wait:{}", s.triage.waiting_on.len()),
                    th.tone_style(SemanticTone::WarningAmber, false),
                ));
            }
            if eff_bucket == Some(TriageBucket::Parked) {
                parts.push((
                    "⏸ parked".to_string(),
                    Style::default().fg(to_ratatui_color(th.palette.accent_tertiary)),
                ));
            }
        }
        CardPrimaryStatus::None => {}
    }
    parts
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
    let visible = sidebar_sessions(replica, view, now_ms);
    let visible_count = visible
        .iter()
        .filter(|s| !view.frozen_slots.is_tombstoned(&s.id) && !s.lifecycle.is_archived())
        .count();
    let left_focused = view.focus == FocusPane::LeftSessions;
    let vis_sel = visual_selected_set(view, &visible);
    let active_vis_count = vis_sel
        .iter()
        .filter(|&&i| {
            visible.get(i).is_some_and(|s| {
                !view.frozen_slots.is_tombstoned(&s.id) && !s.lifecycle.is_archived()
            })
        })
        .count();
    let show_visual_footer =
        left_focused && view.visual_select.is_active() && active_vis_count > 0 && area.height >= 6;

    let constraints = if show_visual_footer {
        vec![
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ]
    } else {
        vec![
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ]
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    let hdr_inner = sidebar_inner_rect(chunks[0]);
    let mut hdr_spans = vec![Span::styled(
        "Sessions",
        Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(bucket) = view.triage_bucket_filter {
        hdr_spans.push(Span::styled(
            format!(" [{}]", bucket_short_label(bucket)),
            Style::default().fg(to_ratatui_color(p.accent_primary)),
        ));
    }
    if let Some(ref cluster) = view.cluster_filter {
        hdr_spans.push(Span::styled(
            format!(" [{}]", to_single_line_text(cluster)),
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
    render_horizontal_rule(frame, sidebar_inner_rect(chunks[1]), th.rule_style(false));

    if show_visual_footer {
        render_horizontal_rule(frame, sidebar_inner_rect(chunks[3]), th.rule_style(false));
        let footer_line = Line::from(Span::styled(
            format!("VISUAL ({active_vis_count})"),
            th.muted_style(),
        ));
        frame.render_widget(
            Paragraph::new(footer_line).style(th.canvas_style()),
            sidebar_inner_rect(chunks[4]),
        );
    }

    let body_inner = sidebar_inner_rect(chunks[2]);
    if body_inner.height == 0 || body_inner.width == 0 {
        return (0, 0);
    }

    let folder_map = resolve_sidebar_folders(&visible, view);
    let clamped_cursor = if visible.is_empty() {
        0
    } else {
        view.left_cursor_idx.min(visible.len() - 1)
    };
    let slot_strs: Vec<String> = visible
        .iter()
        .map(|s| {
            resolve_display_slot(view, s)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "·".to_string())
        })
        .collect();
    let num_width = slot_strs.iter().map(|st| st.width()).max().unwrap_or(1).max(1);
    let inner_w = body_inner.width as usize;

    let mut rows: Vec<SidebarRow> = Vec::new();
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

        let first_in_folder = if last_folder_key != Some(folder_key) {
            if last_folder_key.is_some() {
                rows.push(SidebarRow {
                    line: Line::from(""),
                    hit: None,
                });
            }
            header_row_idx = rows.len();
            let hdr_txt = truncate_chars(&to_single_line_text(folder_label), inner_w);
            rows.push(SidebarRow {
                line: Line::from(Span::styled(hdr_txt, th.sidebar_repo_label_style())),
                hit: None,
            });
            last_folder_key = Some(folder_key);
            true
        } else {
            false
        };

        if !first_in_folder {
            rows.push(SidebarRow {
                line: Line::from(""),
                hit: None,
            });
        }

        let row_start = rows.len();
        let card_min_top = if first_in_folder {
            header_row_idx
        } else {
            row_start
        };

        let is_busy = !tombstoned && eff_phase == SessionPhase::Working;
        let is_active = !tombstoned && view.viewed_session_id() == Some(&s.id);
        let is_cursor = !tombstoned && left_focused && idx == clamped_cursor;
        let is_tombstone_cursor = tombstoned && left_focused && idx == clamped_cursor;
        let is_vis = !tombstoned && left_focused && vis_sel.contains(&idx);
        let highlight_row = if left_focused {
            is_cursor || is_vis
        } else {
            is_active
        };
        let outcome_kind_norm = s
            .margin_preview
            .outcome_kind
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty());
        let primary = classify_card_primary_status(
            s,
            eff_phase,
            eff_bucket,
            outcome_kind_norm.as_deref(),
        );
        let card_accent =
            resolve_card_accent(primary, s.unread_done, tombstoned, is_active, is_busy);

        let bar = if highlight_row {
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
        } else if highlight_row {
            th.selected_style()
        } else if let Some(sev) = card_accent {
            th.card_tint_style(Some(sev))
        } else {
            th.canvas_style()
        };

        let num_str = format!("{:>width$}", slot_strs[idx], width = num_width);
        let num_style = if tombstoned {
            th.muted_style()
        } else if is_active || highlight_row {
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD)
        } else if let Some(sev) = card_accent {
            Style::default()
                .fg(th.toast_color(sev))
                .add_modifier(Modifier::BOLD)
        } else {
            th.muted_style()
        };
        let title_style = if tombstoned {
            th.muted_style()
        } else if is_active {
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD)
        } else if highlight_row || card_accent.is_some() {
            Style::default()
                .fg(to_ratatui_color(p.text_primary))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(to_ratatui_color(p.text_primary))
        };

        let sub_indent_w = 1 + num_width + 1;
        let can_try_close = !tombstoned && inner_w >= sub_indent_w + 3;
        let close_w = usize::from(can_try_close);
        let close_gap = if close_w == 0 {
            0
        } else if inner_w.saturating_sub(sub_indent_w + close_w) > MIN_CLOSE_GAP {
            MIN_CLOSE_GAP
        } else {
            1
        };
        let line1_max_w = inner_w.saturating_sub(sub_indent_w + close_w + close_gap).max(1);
        let line2_max_w = inner_w.saturating_sub(sub_indent_w).max(1);
        let (title_l1, title_l2) = split_card_title(&s.title, line1_max_w, line2_max_w);
        let show_close = can_try_close && sub_indent_w + title_l1.width() + 1 < inner_w;

        let mut line1_spans = vec![
            bar.clone(),
            Span::styled(num_str, num_style),
            Span::raw(" "),
            Span::styled(title_l1.clone(), title_style),
        ];
        if show_close {
            let close_style = if highlight_row || card_accent.is_some() {
                th.muted_style()
            } else {
                th.faint_style()
            };
            let gap = inner_w.saturating_sub(sub_indent_w + title_l1.width() + close_w);
            if gap > 0 {
                line1_spans.push(Span::raw(" ".repeat(gap)));
            }
            line1_spans.push(Span::styled("×", close_style));
        }
        rows.push(SidebarRow {
            line: Line::from(line1_spans).style(row_style),
            hit: Some((s.id.clone(), clickable, show_close)),
        });

        if let Some(second) = title_l2 {
            rows.push(SidebarRow {
                line: Line::from(vec![
                    bar.clone(),
                    Span::raw(" ".repeat(num_width + 1)),
                    Span::styled(second, title_style),
                ])
                .style(row_style),
                hit: Some((s.id.clone(), clickable, false)),
            });
        }

        let info_left = if is_busy {
            s.busy_step
                .as_deref()
                .map(to_single_line_text)
                .filter(|t| !t.is_empty())
                .map(|step| {
                    vec![
                        (
                            "▸ ".to_string(),
                            Style::default().fg(to_ratatui_color(p.accent_primary)),
                        ),
                        (step, Style::default().fg(to_ratatui_color(p.text_primary))),
                    ]
                })
        } else if !tombstoned {
            s.triage
                .cluster
                .as_deref()
                .map(to_single_line_text)
                .filter(|c| !c.is_empty())
                .map(|cluster| {
                    vec![(
                        format!("[{cluster}]"),
                        Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                    )]
                })
        } else {
            None
        };

        let status_right =
            build_status_right_parts(s, eff_bucket, primary, tombstoned, th, now_ms);

        if info_left.is_some() || !status_right.is_empty() {
            rows.push(SidebarRow {
                line: format_info_row(&bar, num_width, info_left, status_right, inner_w, row_style),
                hit: Some((s.id.clone(), clickable, false)),
            });
        }

        if idx == clamped_cursor {
            cursor_min_top = card_min_top;
            cursor_row_start = row_start;
            cursor_row_end = rows.len();
        }
    }

    if rows.is_empty() {
        let empty_msg = if view.triage_bucket_filter.is_some() || view.cluster_filter.is_some() {
            "No matching sessions"
        } else {
            "No active sessions"
        };
        rows.push(SidebarRow {
            line: Line::from(Span::styled(empty_msg, th.muted_style())),
            hit: None,
        });
    }

    let view_h = body_inner.height as usize;
    let max_scroll = rows.len().saturating_sub(view_h);
    let mut scroll = view.left_scroll.min(max_scroll);
    if !visible.is_empty() {
        let card_h = cursor_row_end.saturating_sub(cursor_row_start);
        if view_h >= card_h {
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
        } else {
            scroll = cursor_row_start;
        }
    }
    let end = (scroll + view_h).min(rows.len());

    let mut doc_plain = Vec::with_capacity(rows.len());
    let mut out_lines = Vec::with_capacity(end.saturating_sub(scroll));
    let mut plain = Vec::with_capacity(end.saturating_sub(scroll));
    let mut hitboxes = Vec::new();
    let mut close_hitboxes = Vec::new();
    for (abs_y, row) in rows.iter().enumerate() {
        if abs_y >= scroll && abs_y < end {
            let rel_y = abs_y - scroll;
            if let Some((sid, is_clickable, has_close)) = &row.hit {
                let (padded, clean) =
                    pad_line_full_width(row.line.clone(), inner_w, row.line.style, p.no_bg, true);
                doc_plain.push(clean.clone());
                plain.push(clean);
                if *is_clickable {
                    let row_y = body_inner.y + rel_y as u16;
                    hitboxes.push((
                        Rect {
                            x: body_inner.x,
                            y: row_y,
                            width: body_inner.width,
                            height: 1,
                        },
                        sid.clone(),
                    ));
                    if *has_close && inner_w >= 1 {
                        close_hitboxes.push((
                            Rect {
                                x: body_inner.x + (inner_w - 1) as u16,
                                y: row_y,
                                width: 1,
                                height: 1,
                            },
                            sid.clone(),
                        ));
                    }
                }
                out_lines.push(padded);
            } else {
                let clean = line_plain_text(&row.line).trim_end().to_string();
                doc_plain.push(clean.clone());
                plain.push(clean);
                out_lines.push(row.line.clone());
            }
        } else {
            doc_plain.push(line_plain_text(&row.line).trim_end().to_string());
        }
    }

    hit_map.pane_rects[0] = body_inner;
    hit_map.pane_visible_start[0] = scroll;
    hit_map.pane_lines[0] = plain;
    hit_map.pane_doc_lines[0] = doc_plain;
    hit_map.left_card_hitboxes = hitboxes;
    hit_map.left_close_hitboxes = close_hitboxes;

    frame.render_widget(Paragraph::new(out_lines).style(th.canvas_style()), body_inner);
    (max_scroll, visible.len())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use agy_protocol::session::{
        LifecycleState, MarginPreview, SessionId, SessionPhase, ToastSeverity,
    };
    use agy_protocol::triage::{TriageAlert, TriageBucket, TriageMeta};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;
    use unicode_width::UnicodeWidthStr;

    use crate::app::{App, HubCommand};
    use crate::input::mouse::handle_mouse_at;
    use crate::reduce::action::apply_frame_output;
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

    fn left_click(col: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers,
        }
    }

    #[test]
    fn renders_pi_style_cards_badges_close_glyph_and_tints() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session(
            "s1",
            1,
            "Auth Fix",
            TriageBucket::NeedsDecision,
            SessionPhase::WaitingInput,
        );
        s1.cwd = "/tmp/alpha".to_string();
        s1.unread_done = true;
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
        s2.busy_step = Some("Inspect protocol, hub".into());
        s2.margin_preview.steps_done = 0;
        s2.margin_preview.steps_total = 6;

        let mut s3 = make_session("s3", 3, "Docs", TriageBucket::Parked, SessionPhase::Idle);
        s3.cwd = "/tmp/beta".to_string();

        let mut s4 = make_session("s4", 4, "Scratch", TriageBucket::Idle, SessionPhase::Idle);
        s4.cwd = "/tmp/beta".to_string();

        let mut s5 = make_session("s5", 5, "Done", TriageBucket::Idle, SessionPhase::Idle);
        s5.cwd = "/tmp/beta".to_string();
        s5.unread_done = true;
        s5.margin_preview.outcome_kind = Some("next_step".into());

        let mut s6 = make_session("s6", 6, "Broken", TriageBucket::Idle, SessionPhase::Idle);
        s6.cwd = "/tmp/beta".to_string();
        s6.unread_done = true;
        s6.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("s3"),
        });

        for s in [&s1, &s2, &s3, &s4, &s5, &s6] {
            replica.sessions.insert(s.id.clone(), s.clone());
        }

        let mut view = ClientViewState::new("/tmp/alpha".into(), None);
        view.viewed_chat = crate::state::view::ViewedChat::Session(s4.id.clone());
        view.frozen_slots.sync_from_sessions(
            &replica.sessions,
            vec![
                s1.id.clone(),
                s2.id.clone(),
                s3.id.clone(),
                s4.id.clone(),
                s5.id.clone(),
                s6.id.clone(),
            ],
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
        assert!(txt.contains("1 Auth Fix"));
        assert!(!txt.contains("[1] Auth Fix"));
        assert!(txt.contains("[auth]"));
        assert!(txt.contains("2/4"));
        assert!(txt.contains("? need input"));
        assert!(txt.contains("▸ Inspect protocol"));
        assert!(txt.contains("0/6"));
        assert!(txt.contains("⏸ parked"));
        assert!(txt.contains("→ next step"));
        assert!(txt.contains("! blocker failed"));
        assert!(!txt.contains("Rotate HMAC key"));
        assert!(!txt.contains("· idle"));

        let out = frame_out.unwrap();
        let buf = term.backend().buffer();
        let find_row = |needle: &str| {
            (0..buf.area.height)
                .find(|&y| {
                    let row: String = (0..34).map(|x| buf[(x, y)].symbol()).collect();
                    row.contains(needle)
                })
                .unwrap_or_else(|| panic!("row containing '{needle}' not found:\n{txt}"))
        };

        let alpha_y = find_row("alpha");
        let beta_y = find_row("beta");
        assert_eq!(buf[(0, alpha_y)].symbol(), "a");
        assert!(!buf[(0, alpha_y)].modifier.contains(Modifier::BOLD));
        assert_eq!(
            buf[(0, alpha_y)].fg,
            theme.sidebar_repo_label_style().fg.unwrap()
        );
        assert!(
            !out.hit_map
                .left_card_hitboxes
                .iter()
                .any(|(r, _)| r.y == alpha_y || r.y == beta_y),
            "folder header rows must not be clickable card hitboxes"
        );

        let s1_y = find_row("1 Auth Fix");
        let s4_y = find_row("4 Scratch");
        let s5_y = find_row("5 Done");
        let s6_y = find_row("6 Broken");
        assert_eq!(
            buf[(0, s1_y)].bg,
            theme.card_tint_style(Some(ToastSeverity::Warning)).bg.unwrap()
        );
        assert_eq!(
            buf[(0, s5_y)].bg,
            theme.card_tint_style(Some(ToastSeverity::Success)).bg.unwrap()
        );
        assert_eq!(
            buf[(0, s6_y)].bg,
            theme.card_tint_style(Some(ToastSeverity::Error)).bg.unwrap()
        );
        assert_eq!(buf[(0, s4_y)].symbol(), "▌");
        assert_eq!(buf[(0, s4_y)].bg, theme.selected_style().bg.unwrap());

        let s1_close = out
            .hit_map
            .left_close_hitboxes
            .iter()
            .find(|(_, id)| id == &s1.id)
            .expect("Line-1 close hitbox present for s1")
            .0;
        assert_eq!(s1_close.y, s1_y);
        assert_eq!(s1_close.width, 1, "close hitbox covers only the 1-col × glyph");
        assert_eq!(
            buf[(s1_close.x, s1_y)].symbol(),
            "×",
            "close glyph should render flush right on Line 1"
        );
        assert!(
            out.hit_map
                .left_close_hitboxes
                .iter()
                .filter(|(_, id)| id == &s1.id)
                .all(|(r, _)| r.y == s1_y),
            "close hitbox must exist only on Line 1"
        );
    }

    #[test]
    fn groups_sessions_by_folder_in_stable_slot_order_with_always_on_spacers() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session("s1", 1, "Alpha One", TriageBucket::Idle, SessionPhase::Idle);
        s1.cwd = "/tmp/alpha".to_string();
        let mut s2 = make_session("s2", 2, "Beta Run", TriageBucket::Running, SessionPhase::Working);
        s2.cwd = "/tmp/beta".to_string();
        let mut s3 = make_session("s3", 3, "Alpha Two", TriageBucket::Idle, SessionPhase::Idle);
        s3.cwd = "/tmp/alpha".to_string();
        let mut s4 = make_session("s4", 4, "Beta Idle", TriageBucket::Idle, SessionPhase::Idle);
        s4.cwd = "/tmp/beta".to_string();

        for s in [&s1, &s2, &s3, &s4] {
            replica.sessions.insert(s.id.clone(), s.clone());
        }

        let view = ClientViewState::new("/tmp/alpha".into(), None);
        let ordered = crate::queries::sessions::triage_ordered_active_ids(&replica, &view);
        assert_eq!(
            ordered,
            vec![s1.id.clone(), s3.id.clone(), s2.id.clone(), s4.id.clone()]
        );

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 14)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();

        let buf = term.backend().buffer();
        let sidebar_lines: Vec<String> = (0..buf.area.height)
            .map(|y| (0..32).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        let alpha_hdr = sidebar_lines.iter().position(|l| l.trim() == "alpha").unwrap();
        let s1_line = sidebar_lines.iter().position(|l| l.contains("1 Alpha One")).unwrap();
        let s3_line = sidebar_lines.iter().position(|l| l.contains("3 Alpha Two")).unwrap();
        let beta_hdr = sidebar_lines.iter().position(|l| l.trim() == "beta").unwrap();
        assert_eq!(s3_line, s1_line + 2, "always keep a blank spacer line between cards");
        assert!(sidebar_lines[s1_line + 1].trim().is_empty());
        assert!(sidebar_lines[beta_hdr - 1].trim().is_empty());
        assert!(
            !out.unwrap()
                .hit_map
                .left_card_hitboxes
                .iter()
                .any(|(r, _)| r.y == (s1_line + 1) as u16)
        );
        assert!(alpha_hdr < s1_line && s1_line < s3_line && s3_line < beta_hdr);
    }

    #[test]
    fn sanitizes_multiline_titles_and_busy_steps_without_shifting_hitboxes() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session(
            "s1",
            1,
            "Line1\nLine2\tTail",
            TriageBucket::Running,
            SessionPhase::Working,
        );
        s1.cwd = "/tmp/alpha".to_string();
        s1.busy_step = Some("Run\nAll\tNow".into());
        let mut s2 = make_session("s2", 2, "Second", TriageBucket::Idle, SessionPhase::Idle);
        s2.cwd = "/tmp/alpha".to_string();
        replica.sessions.insert(s1.id.clone(), s1.clone());
        replica.sessions.insert(s2.id.clone(), s2.clone());

        let view = ClientViewState::new("/tmp/alpha".into(), None);
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 20)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(render(f, &replica, &view, &AppModal::None, &theme, 1_000));
        })
        .unwrap();

        let out = out.unwrap();
        let s1_rows: Vec<u16> = out
            .hit_map
            .left_card_hitboxes
            .iter()
            .filter(|(_, id)| id == &s1.id)
            .map(|(r, _)| r.y)
            .collect();
        let s2_rows: Vec<u16> = out
            .hit_map
            .left_card_hitboxes
            .iter()
            .filter(|(_, id)| id == &s2.id)
            .map(|(r, _)| r.y)
            .collect();
        assert_eq!(s1_rows.len(), 2, "sanitized single-line title + single-line busy step");
        assert_eq!(s2_rows[0], s1_rows[1] + 2, "blank spacer sits directly below s1");
        let txt = screen_text(&term);
        assert!(txt.contains("Line1 Line2 Tail"));
        assert!(txt.contains("▸ Run All Now"));
    }

    #[test]
    fn mouse_close_hitbox_is_line1_only_shift_deletes_and_spacer_is_inert() {
        let mut s1 = make_session(
            "s1",
            1,
            "A very long session title that wraps cleanly onto two rows",
            TriageBucket::Running,
            SessionPhase::Working,
        );
        s1.cwd = "/tmp/alpha".to_string();
        s1.busy_step = Some("Working now".into());
        let mut s2 = make_session("s2", 2, "Second", TriageBucket::Idle, SessionPhase::Idle);
        s2.cwd = "/tmp/alpha".to_string();

        let mut app = App::new("/tmp/alpha".into());
        app.replica.sessions.insert(s1.id.clone(), s1.clone());
        app.replica.sessions.insert(s2.id.clone(), s2.clone());
        app.view.viewed_chat = crate::state::view::ViewedChat::Session(s2.id.clone());
        app.sync_frozen_slots(1_000);

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
        let mut frame_out = None;
        term.draw(|f| {
            frame_out = Some(render(f, &app.replica, &app.view, &app.modal, &theme, 1_000));
        })
        .unwrap();
        apply_frame_output(&mut app, frame_out.unwrap());

        let s1_rows: Vec<_> = app
            .view
            .hit_map
            .left_card_hitboxes
            .iter()
            .filter(|(_, id)| id == &s1.id)
            .map(|(r, _)| *r)
            .collect();
        assert_eq!(s1_rows.len(), 3, "2 wrapped title rows + 1 busy status row");
        let s1_close = app
            .view
            .hit_map
            .left_close_hitboxes
            .iter()
            .find(|(_, id)| id == &s1.id)
            .unwrap()
            .0;

        // Clicking blank spacer row does not switch away from s2.
        let spacer_y = s1_rows[2].y + 1;
        let cmds_spacer = handle_mouse_at(&mut app, left_click(2, spacer_y, KeyModifiers::NONE), 1_000);
        assert!(cmds_spacer.is_empty());
        assert_eq!(app.view.viewed_session_id(), Some(&s2.id));

        // Clicking the blank gap immediately left of × switches instead of closing and clears visual selection.
        app.view.visual_select.toggle(s2.id.0.clone());
        let cmds_gap = handle_mouse_at(
            &mut app,
            left_click(s1_close.x - 1, s1_close.y, KeyModifiers::NONE),
            1_000,
        );
        assert!(
            !cmds_gap
                .iter()
                .any(|c| matches!(c, HubCommand::ArchiveSession(_) | HubCommand::DeleteSessionCas { .. }))
        );
        assert!(!app.view.visual_select.is_active());
        assert_eq!(app.view.viewed_session_id(), Some(&s1.id));

        // Reset viewed session back to s2 before testing Line 2/3 right-edge clicks.
        app.view.viewed_chat = crate::state::view::ViewedChat::Session(s2.id.clone());

        // Clicking right edge of Line 2 or Line 3 switches to s1 instead of closing.
        let cmds_line2 = handle_mouse_at(
            &mut app,
            left_click(s1_close.x, s1_rows[1].y, KeyModifiers::NONE),
            1_000,
        );
        assert!(
            !cmds_line2
                .iter()
                .any(|c| matches!(c, HubCommand::ArchiveSession(_) | HubCommand::DeleteSessionCas { .. }))
        );
        assert_eq!(app.view.viewed_session_id(), Some(&s1.id));

        let cmds_line3 = handle_mouse_at(
            &mut app,
            left_click(s1_close.x, s1_rows[2].y, KeyModifiers::NONE),
            1_000,
        );
        assert!(
            !cmds_line3
                .iter()
                .any(|c| matches!(c, HubCommand::ArchiveSession(_) | HubCommand::DeleteSessionCas { .. }))
        );

        // Plain click on Line-1 × archives s1.
        let cmds_close = handle_mouse_at(
            &mut app,
            left_click(s1_close.x, s1_close.y, KeyModifiers::NONE),
            1_000,
        );
        assert!(matches!(
            cmds_close.as_slice(),
            [HubCommand::ArchiveSession(id)] if id == &s1.id
        ));

        // Shift+Click on Line-1 × opens force-delete confirmation modal.
        let cmds_shift = handle_mouse_at(
            &mut app,
            left_click(s1_close.x, s1_close.y, KeyModifiers::SHIFT),
            1_000,
        );
        assert!(cmds_shift.is_empty());
        assert!(matches!(
            &app.modal,
            AppModal::ConfirmDelete { targets } if targets.len() == 1 && targets[0].0 == s1.id
        ));
    }

    #[test]
    fn unifies_card_status_precedence_and_clamps_span_boundaries_with_ellipsis() {
        let mut replica = ReplicaStore::new();
        let mut s_blk = make_session("s_blk", 1, "Blocked", TriageBucket::Idle, SessionPhase::Idle);
        s_blk.cwd = "/tmp/alpha".to_string();
        s_blk.unread_done = true;
        s_blk.has_pending_prompt = true;
        s_blk.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("s0"),
        });

        let mut s_warn = make_session("s_warn", 2, "Warned", TriageBucket::Idle, SessionPhase::Idle);
        s_warn.cwd = "/tmp/alpha".to_string();
        s_warn.unread_done = true;
        s_warn.margin_preview.outcome_kind = Some("warn".into());
        s_warn.margin_preview.steps_done = 3;
        s_warn.margin_preview.steps_total = 3;

        replica.sessions.insert(s_blk.id.clone(), s_blk.clone());
        replica.sessions.insert(s_warn.id.clone(), s_warn.clone());

        let view = ClientViewState::new("/tmp/alpha".into(), None);
        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 20)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();
        let txt = screen_text(&term);
        let buf = term.backend().buffer();
        let find_row = |needle: &str| {
            (0..buf.area.height)
                .find(|&y| {
                    let row: String = (0..34).map(|x| buf[(x, y)].symbol()).collect();
                    row.contains(needle)
                })
                .unwrap_or_else(|| panic!("row containing '{needle}' not found:\n{txt}"))
        };
        let blk_y = find_row("1 Blocked");
        let warn_y = find_row("2 Warned");
        let warn_info_y = find_row("! caveats");
        assert!(txt.contains("! blocker failed"));
        assert!(!txt.contains("? need input"));
        assert_eq!(
            buf[(0, blk_y)].bg,
            theme.card_tint_style(Some(ToastSeverity::Error)).bg.unwrap()
        );
        assert_eq!(
            buf[(0, warn_y)].bg,
            theme.card_tint_style(Some(ToastSeverity::Warning)).bg.unwrap()
        );
        let warn_row: String = (0..34).map(|x| buf[(x, warn_info_y)].symbol()).collect();
        let pill_x = warn_row[..warn_row.find("3/3").unwrap()].width() as u16;
        assert_eq!(buf[(pill_x, warn_info_y)].fg, theme.muted_style().fg.unwrap());

        let parts = vec![
            ("diag ✗".to_string(), theme.tone_style(crate::theme::SemanticTone::CriticalRed, false)),
            (" ".to_string(), ratatui::style::Style::default()),
            ("!watch".to_string(), theme.tone_style(crate::theme::SemanticTone::WarningAmber, false)),
        ];
        let (clamped, used_w) = super::clamp_styled_parts(parts, 8);
        let rendered: String = clamped.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(rendered, "diag ✗…");
        assert!(used_w <= 8);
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
        replica
            .sessions
            .insert(repo_main.id.clone(), repo_main.clone());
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
        assert!(txt.contains("6 Main"));
        assert!(txt.contains("7 WT"));
    }

    #[test]
    fn tight_viewport_drops_folder_header_instead_of_clipping_selected_card() {
        let mut replica = ReplicaStore::new();
        let mut s1 = make_session(
            "s1",
            1,
            "Wrapped title that occupies two full lines inside sidebar",
            TriageBucket::Running,
            SessionPhase::Working,
        );
        s1.cwd = "/tmp/beta".to_string();
        s1.busy_step = Some("Compiling crate".into());
        replica.sessions.insert(s1.id.clone(), s1.clone());

        let mut view = ClientViewState::new("/tmp/beta".into(), None);
        view.focus = FocusPane::LeftSessions;
        view.left_cursor_idx = 0;

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        // Height 5 -> body height 3 == card height (2 wrapped title rows + 1 busy row).
        let mut term = Terminal::new(TestBackend::new(140, 5)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();
        let txt = screen_text(&term);
        assert!(!txt.contains("beta\n"), "tight viewport must drop header to avoid clipping card");
        assert!(txt.contains("1 Wrapped title"));
        assert!(txt.contains("▸ Compiling crate"));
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
        view.left_cursor_idx = 2;
        view.left_scroll = 99;

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 9)).unwrap();
        term.draw(|f| {
            let _ = render(f, &replica, &view, &AppModal::None, &theme, 1_000);
        })
        .unwrap();
        let txt = screen_text(&term);
        assert!(
            txt.contains("beta"),
            "beta folder header must stay visible above its first card"
        );
        assert!(txt.contains("3 Beta 1"));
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
        let s2 = make_session(
            "s2",
            2,
            "Waiter",
            TriageBucket::NeedsDecision,
            SessionPhase::Idle,
        );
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
        view.switch_session_draft(Some(&s1.id));
        view.focus = FocusPane::CenterComposer;
        view.left_cursor_idx = 1;
        view.frozen_slots.sync_from_sessions(
            &replica.sessions,
            vec![s1.id.clone(), s2.id.clone()],
            1_000,
        );

        let theme = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();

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
        assert_eq!(buf[(s1_rect.x, s1_rect.y)].bg, theme.selected_style().bg.unwrap());
        let s1_title_row: String = (0..32).map(|x| buf[(x, s1_rect.y)].symbol()).collect();
        let s1_title_x = s1_title_row[..s1_title_row.find("First").unwrap()].width() as u16;
        assert_eq!(
            buf[(s1_title_x, s1_rect.y)].fg,
            theme.active_bar_style().fg.unwrap()
        );
        assert_eq!(buf[(s2_rect.x, s2_rect.y)].symbol(), " ");
        assert_ne!(buf[(s2_rect.x, s2_rect.y)].bg, theme.selected_style().bg.unwrap());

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
        assert_ne!(fbuf[(fs1_rect.x, fs1_rect.y)].bg, theme.selected_style().bg.unwrap());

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
        assert_eq!(vbuf[(vs1_rect.x, vs1_rect.y)].bg, theme.selected_style().bg.unwrap());
        assert_eq!(vbuf[(vs2_rect.x, vs2_rect.y)].symbol(), " ");
        assert_ne!(vbuf[(vs2_rect.x, vs2_rect.y)].bg, theme.selected_style().bg.unwrap());
    }
}
