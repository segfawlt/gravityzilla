use agy_protocol::session::QuotaSeverity;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::markdown::pad_line_full_width;
use crate::queries::catalog::active_model_entry;
use crate::queries::sessions::active_summary;
use crate::queries::telemetry::{TelemetryThresholds, context_telemetry};
use crate::state::modal::UsageModalState;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::{
    format_quota_clock, render_modal_divider, render_rounded_modal_frame, trunc_to_width,
    truncate_chars,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::quota_fmt::{
    format_quota_reset, quota_severity_with, quota_window_label, render_quota_bar_n,
};

use super::scroll_window_with_headers;

struct UsageBodyLine {
    line: Line<'static>,
    nav_idx: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_usage_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    us: &UsageModalState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let max_avail_w = if area.width > 4 {
        area.width - 2
    } else {
        area.width
    };
    let modal_w = 62u16.min(max_avail_w);
    let pad = if modal_w >= 6 { 2u16 } else { 1u16 };
    let body_w = modal_w.saturating_sub(pad * 2) as usize;

    let summary = active_summary(replica, view);
    let thresholds = TelemetryThresholds::resolve(&view.ui_config.auto_compact, &view.env_thresholds);
    let total_nav = crate::reduce::action::usage_navigable_row_count(replica, view);
    let sel_clamped = us.cursor_idx.min(total_nav.saturating_sub(1));
    let mut body_lines: Vec<UsageBodyLine> = Vec::new();
    let mut next_nav = 0usize;
    let mut nav_to_line: Vec<usize> = Vec::new();

    let active_group_key = summary.and_then(|s| {
        active_model_entry(replica, s)
            .and_then(|m| m.quota_group_key.clone())
            .or_else(|| {
                let lower = s.model_id.to_ascii_lowercase();
                if lower.contains("gemini") {
                    Some("gemini".to_string())
                } else if lower.contains("claude") {
                    Some("claude".to_string())
                } else {
                    None
                }
            })
    });

    if let Some(s) = summary {
        let ctx = context_telemetry(s, &view.ui_config.auto_compact, &view.env_thresholds);
        let idx = next_nav;
        next_nav += 1;
        let selected = idx == sel_clamped;
        let status_note = if ctx.post_compact_stale {
            "post-compact"
        } else if ctx.pct >= thresholds.ctx_crit_pct {
            "at threshold"
        } else if ctx.pct >= thresholds.ctx_warn_pct {
            "near threshold"
        } else {
            "healthy"
        };
        let bar = render_quota_bar_n(ctx.pct, 12);
        let cursor = if selected { "› " } else { "  " };
        let pct_style = th.tone_style(ctx.tone, ctx.tone == SemanticTone::CriticalRed);
        let row_line = Line::from(vec![
            Span::styled(
                cursor,
                if selected {
                    th.active_bar_style()
                } else {
                    th.modal_muted_style()
                },
            ),
            Span::styled("Context ", th.modal_heading_style()),
            Span::styled(bar, pct_style),
            Span::styled(
                format!(" {}k/{}k ({:>3}%) ", ctx.used_k, ctx.denom_k, ctx.pct),
                pct_style,
            ),
            Span::styled(status_note, pct_style),
        ]);
        let line = if selected {
            pad_line_full_width(row_line, body_w, th.selected_style(), p.no_bg, true).0
        } else {
            row_line
        };
        nav_to_line.push(body_lines.len());
        body_lines.push(UsageBodyLine {
            line,
            nav_idx: Some(idx),
        });
        body_lines.push(UsageBodyLine {
            line: Line::from(""),
            nav_idx: None,
        });
    }

    if replica.quota.groups.is_empty() {
        let msg = "No quota data yet · press r to refresh";
        let idx = if nav_to_line.is_empty() {
            let i = next_nav;
            nav_to_line.push(body_lines.len());
            Some(i)
        } else {
            None
        };
        body_lines.push(UsageBodyLine {
            line: Line::from(Span::styled(
                trunc_to_width(msg, body_w),
                th.modal_muted_style(),
            )),
            nav_idx: idx,
        });
    } else {
        for (gi, group) in replica.quota.groups.iter().enumerate() {
            if gi > 0 {
                body_lines.push(UsageBodyLine {
                    line: Line::from(""),
                    nav_idx: None,
                });
            }
            let is_active_group = active_group_key
                .as_deref()
                .is_some_and(|k| group.key.eq_ignore_ascii_case(k));
            let marker = if is_active_group {
                Span::styled("▌ ", th.active_bar_style())
            } else {
                Span::styled("  ", th.modal_muted_style())
            };
            body_lines.push(UsageBodyLine {
                line: Line::from(vec![
                    marker,
                    Span::styled(
                        strip_ansi_and_controls(&group.name),
                        th.repo_header_style(),
                    ),
                ]),
                nav_idx: None,
            });
            for b in &group.buckets {
                let idx = next_nav;
                next_nav += 1;
                let selected = idx == sel_clamped;
                let cursor = if selected { "› " } else { "  " };
                let win_lbl = format!("{:<4}", quota_window_label(&b.window));
                let row_line = if b.disabled {
                    Line::from(vec![
                        Span::styled(
                            cursor,
                            if selected {
                                th.active_bar_style()
                            } else {
                                th.modal_muted_style()
                            },
                        ),
                        Span::styled(win_lbl, th.modal_muted_style()),
                        Span::styled(
                            "[░░░░░░░░░░░░]  off  disabled",
                            th.modal_muted_style(),
                        ),
                    ])
                } else {
                    let sev = quota_severity_with(
                        b.remaining_pct,
                        thresholds.quota_warn_pct,
                        thresholds.quota_crit_pct,
                    );
                    let tone = match sev {
                        QuotaSeverity::HealthyBlue => SemanticTone::AccentPrimary,
                        QuotaSeverity::WarningAmber => SemanticTone::WarningAmber,
                        QuotaSeverity::CriticalRed => SemanticTone::CriticalRed,
                    };
                    let bar_style = Style::default().fg(th.tone_color(tone));
                    let pct_style =
                        th.tone_style(tone, b.remaining_pct <= thresholds.quota_crit_pct);
                    let reset_raw =
                        format_quota_reset(b.reset_at_ms, b.remaining_pct, now_ms, false);
                    let reset_note = if b.remaining_pct >= 100 {
                        "full".to_string()
                    } else if reset_raw == "now" {
                        "resets now".to_string()
                    } else if reset_raw.is_empty() {
                        String::new()
                    } else {
                        format!("resets in {reset_raw}")
                    };
                    Line::from(vec![
                        Span::styled(
                            cursor,
                            if selected {
                                th.active_bar_style()
                            } else {
                                th.modal_muted_style()
                            },
                        ),
                        Span::styled(win_lbl, th.modal_style()),
                        Span::styled(render_quota_bar_n(b.remaining_pct, 12), bar_style),
                        Span::styled(format!(" {:>3}%  ", b.remaining_pct), pct_style),
                        Span::styled(reset_note, th.modal_muted_style()),
                    ])
                };
                let line = if selected {
                    pad_line_full_width(row_line, body_w, th.selected_style(), p.no_bg, true).0
                } else {
                    row_line
                };
                nav_to_line.push(body_lines.len());
                body_lines.push(UsageBodyLine {
                    line,
                    nav_idx: Some(idx),
                });
            }
        }
    }

    let desired_h = (body_lines.len() as u16).saturating_add(7).max(8);
    let max_avail_h = if area.height > 2 {
        area.height - 2
    } else {
        area.height
    };
    let modal_h = desired_h.min(max_avail_h).min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(modal_w) / 2,
        y: area.y + area.height.saturating_sub(modal_h) / 2,
        width: modal_w,
        height: modal_h,
    };
    hit_map.usage_modal_rect = Some(modal);
    hit_map.usage_row_hitboxes.clear();

    let inner = render_rounded_modal_frame(frame, modal, "", th, true);
    if inner.height < 6 || inner.width < 16 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let refreshing = us
        .refresh_started_at_ms
        .is_some_and(|st| now_ms.saturating_sub(st) < 15_000);
    let right_meta = if refreshing {
        format!("{} refreshing…", spinner_frame(now_ms))
    } else {
        format!("updated {}", format_quota_clock(replica, now_ms))
    };
    let title = "Usage & Context";
    let gap_w = (chunks[0].width as usize).saturating_sub(title.width() + right_meta.width());
    let right_style = if refreshing {
        Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::BOLD)
    } else {
        th.modal_muted_style()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(title, th.modal_heading_style()),
            Span::raw(" ".repeat(gap_w.max(1))),
            Span::styled(right_meta, right_style),
        ]))
        .style(th.modal_style()),
        chunks[0],
    );

    let subtitle = if let Some(s) = summary {
        let ctx = context_telemetry(s, &view.ui_config.auto_compact, &view.env_thresholds);
        let slot = s
            .lifecycle
            .slot_number()
            .map(|n| format!("#{n} "))
            .unwrap_or_default();
        let clean_title = strip_ansi_and_controls(&s.title);
        let denom_label = if thresholds.ctx_threshold_override.is_some() {
            format!("env threshold {}k", ctx.denom_k)
        } else if ctx.is_compact_target {
            format!("compact threshold {}k", ctx.denom_k)
        } else {
            format!("max window {}k", ctx.denom_k)
        };
        format!("{slot}{clean_title} · {denom_label}")
    } else {
        "No active session".to_string()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(&subtitle, chunks[1].width as usize),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );

    render_modal_divider(frame, modal, chunks[2].y, th);

    let sel_clamped = sel_clamped.min(nav_to_line.len().saturating_sub(1));
    let sel_line_idx = nav_to_line.get(sel_clamped).copied().unwrap_or(0);
    let viewport_h = chunks[3].height as usize;
    let (start, end) = scroll_window_with_headers(body_lines.len(), sel_line_idx, 0, viewport_h);

    let mut visible_lines: Vec<Line<'static>> = Vec::with_capacity(end.saturating_sub(start));
    for (rel_y, item) in body_lines[start..end].iter().enumerate() {
        if let Some(nav_idx) = item.nav_idx {
            hit_map.usage_row_hitboxes.push((
                Rect {
                    x: chunks[3].x,
                    y: chunks[3].y + rel_y as u16,
                    width: chunks[3].width,
                    height: 1,
                },
                nav_idx,
            ));
        }
        visible_lines.push(item.line.clone());
    }
    frame.render_widget(
        Paragraph::new(visible_lines).style(th.modal_style()),
        chunks[3],
    );

    render_modal_divider(frame, modal, chunks[4].y, th);
    let footer = "j/k scroll  r refresh quota  Enter/Esc/q close";
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            trunc_to_width(footer, chunks[5].width as usize),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[5],
    );
}
