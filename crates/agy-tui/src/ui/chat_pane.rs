use std::path::Path;

use agy_protocol::session::{MessageRole, PermissionMode, SessionPhase, ToolCallView};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::commands::autocomplete_composer_slash_commands;
use crate::markdown::{
    FormattedBlock, extract_thought_summary, format_markdown_blocks,
    format_markdown_blocks_with_prefix, pad_line_full_width, strip_ansi_clean, tool_call_glyph,
    wrap_inline_markdown,
};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ChatTurnSpan, ClientViewState, FocusPane, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::render_pinned_quota_hud;
use crate::queries::catalog::session_supports_reasoning;
use crate::queries::sessions::{
    active_messages, active_summary, is_active_cwd_home, is_detail_open, shortcuts_visible,
};
use crate::ui::{
    inner_h_margin, line_plain_text, notification_fade_and_ratio,
    render_editor_lines_with_visual, render_horizontal_rule, render_toasts, trunc_to_width,
};
use crate::widgets::details_parser::{MessageSegment, parse_details_blocks, strip_ansi_and_controls};
use crate::widgets::word_edit::VimMode;

#[derive(Clone)]
struct RenderedTranscriptRow {
    line: Line<'static>,
    plain: String,
    copy_code_payload: Option<String>,
    copy_col_start: u16,
    copy_width: u16,
    details_toggle: Option<(String, bool)>,
}

fn tool_call_line(
    th: &ThemeStyles,
    tc: &ToolCallView,
    gutter: &str,
    now_ms: u64,
    suffix: Option<&str>,
) -> Line<'static> {
    let p = &th.palette;
    let (glyph, g_style) = tool_call_glyph(tc, spinner_frame(now_ms), th);
    let is_running = matches!(tc.status.as_str(), "running" | "pending" | "in_progress");
    let verb = if is_running {
        if tc.verb_active.is_empty() {
            "Running"
        } else {
            &tc.verb_active
        }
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
        Span::raw(gutter.to_string()),
        Span::styled(format!("{glyph} "), g_style),
        Span::styled(verb.to_string(), th.heading_style()),
        Span::styled(
            badge,
            Style::default().fg(to_ratatui_color(p.accent_secondary)),
        ),
        Span::raw(format!(" {}{lr}", strip_ansi_clean(&tc.target))),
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
    if let Some(sfx) = suffix {
        spans.push(Span::styled(sfx.to_string(), th.muted_style()));
    }
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
pub fn render_center_chat(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    include_inline_quota_footer: bool,
    hit_map: &mut UiHitMap,
) {
    if area.height < 6 || area.width < 4 {
        return;
    }
    let p = &th.palette;
    let show_keys = shortcuts_visible(view, modal);
    let short_mode = area.height < 14;
    let summary = active_summary(replica, view);

    let slash_hints = if view.focus == FocusPane::CenterComposer
        && view.composer_editor.vim_mode() == VimMode::Insert
    {
        let trimmed = view.composer_editor.text.trim_start();
        if trimmed.starts_with('/')
            && !trimmed.contains(char::is_whitespace)
            && !trimmed[1..].contains('/')
        {
            autocomplete_composer_slash_commands(trimmed, &replica.available_commands)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let visible_banner = view.status_banner.as_deref().filter(|banner| {
        !view
            .status_banner_timer
            .as_ref()
            .is_some_and(|t| t.text == *banner && now_ms >= t.expires_at_ms)
    });
    let is_draft_submitting = view.draft().is_some_and(|d| d.is_submitting());
    let status_chips_h = u16::from(
        visible_banner.is_some()
            || !view.queued_attachments.is_empty()
            || !slash_hints.is_empty()
            || is_draft_submitting
            || summary.is_some_and(|s| {
                !s.queued_prompts.is_empty()
                    || s.gw_status.is_some()
                    || s.reverted_turn_count > 0
            }),
    );
    let max_editor_lines = if short_mode { 2usize } else { 4usize };
    let inner_w = inner_h_margin(area).width as usize;
    let (comp_lines, ed_cur_row, ed_cur_col) = render_editor_lines_with_visual(
        &view.composer_editor,
        inner_w.saturating_sub(3).max(6),
        max_editor_lines,
        "› ",
        "  ",
        "Ask agy or type /btw …",
        th,
    );
    let composer_h = (comp_lines.len() as u16).clamp(1, max_editor_lines as u16);
    let statusline_h = if short_mode { 1u16 } else { 2u16 };
    let inline_quota_h = if include_inline_quota_footer { 4u16 } else { 0u16 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(status_chips_h),
            Constraint::Length(composer_h),
            Constraint::Length(1),
            Constraint::Length(statusline_h),
            Constraint::Length(inline_quota_h),
        ])
        .split(area);

    let transcript_rect = inner_h_margin(chunks[0]);
    let t_w = transcript_rect.width as usize;
    let gutter = if t_w < 20 { " " } else { "   " };
    let user_pad_y = usize::from(area.height >= 16 && !p.no_bg);
    let active_mode = summary.map(|s| s.mode);
    let active_is_working = summary.is_some_and(|s| {
        matches!(
            s.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        )
    });
    let mut rows: Vec<RenderedTranscriptRow> = Vec::new();
    let mut turn_starts: Vec<(String, usize)> = Vec::new();
    let mut last_detail: Option<(String, bool)> = None;
    let msgs = active_messages(replica, view);

    let is_hydrating_active = view
        .viewed_session_id()
        .is_some_and(|id| replica.is_hydrating(id))
        && replica
            .active_detail
            .as_ref()
            .is_none_or(|d| Some(&d.summary.id) != view.viewed_session_id());

    if is_hydrating_active {
        let pl = format!("{gutter}{} Loading session…", spinner_frame(now_ms));
        rows.push(RenderedTranscriptRow {
            line: Line::from(Span::styled(pl.clone(), th.muted_style())),
            plain: pl,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            details_toggle: None,
        });
    } else if msgs.is_empty() && is_active_cwd_home(replica, view) {
        let hint = if show_keys {
            "   Working in ~ (no project rules loaded) · Press Alt+O or type /folder to pick a project folder"
        } else {
            "   Working in ~ (no project rules loaded) · Type /folder to pick a project folder"
        };
        let clipped = trunc_to_width(hint, t_w);
        rows.push(RenderedTranscriptRow {
            line: Line::from(Span::styled(clipped.clone(), th.muted_style())),
            plain: clipped,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            details_toggle: None,
        });
    } else if let Some(draft) = view.draft() {
        let folder = agy_protocol::wire::format_display_path(
            &draft.cwd,
            view.home_dir.as_deref(),
        );
        let hint = if let Some(ref slug) = draft.auto_worktree_slug {
            format!("   New chat in {folder} (worktree {slug}) · Send a message to start")
        } else {
            format!("   New chat in {folder} · Send a message to start")
        };
        let clipped = trunc_to_width(&strip_ansi_and_controls(&hint), t_w);
        rows.push(RenderedTranscriptRow {
            line: Line::from(Span::styled(clipped.clone(), th.muted_style())),
            plain: clipped,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            details_toggle: None,
        });
    }

    for (msg_idx, m) in msgs.iter().enumerate() {
        if msg_idx > 0
            && (m.role == MessageRole::User || msgs[msg_idx - 1].role == MessageRole::User)
        {
            rows.push(RenderedTranscriptRow {
                line: Line::from(""),
                plain: String::new(),
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                details_toggle: None,
            });
        }

        if m.role == MessageRole::User {
            turn_starts.push((m.id.clone(), rows.len()));
            let bar_st = th.user_bar_style(active_mode, m.is_recovered);
            let card_st = th.user_msg_style();
            let h_pad = if t_w < 30 { " " } else { "  " };
            let body_w = t_w.saturating_sub(1 + h_pad.len() + 1).max(4);
            if user_pad_y > 0 {
                let (ln, pl) = pad_line_full_width(
                    Line::from(vec![Span::styled("┃", bar_st)]),
                    t_w,
                    card_st,
                    p.no_bg,
                    false,
                );
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    details_toggle: None,
                });
            }
            let cleaned_user = strip_ansi_clean(&m.text);
            let raw_lines: Vec<&str> = if cleaned_user.is_empty() {
                vec![""]
            } else {
                cleaned_user.lines().collect()
            };
            for raw_ln in raw_lines {
                for wrapped_spans in wrap_inline_markdown(raw_ln, body_w, card_st, th) {
                    let mut sp = vec![Span::styled("┃", bar_st), Span::styled(h_pad, card_st)];
                    sp.extend(wrapped_spans);
                    let (ln, pl) =
                        pad_line_full_width(Line::from(sp), t_w, card_st, p.no_bg, false);
                    rows.push(RenderedTranscriptRow {
                        line: ln,
                        plain: pl,
                        copy_code_payload: None,
                        copy_col_start: 0,
                        copy_width: 0,
                        details_toggle: None,
                    });
                }
            }
            if user_pad_y > 0 {
                let (ln, pl) = pad_line_full_width(
                    Line::from(vec![Span::styled("┃", bar_st)]),
                    t_w,
                    card_st,
                    p.no_bg,
                    false,
                );
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    details_toggle: None,
                });
            }
            continue;
        }

        if let Some(ref thought) = m.thought
            && !thought.trim().is_empty()
        {
            let key = format!("thought:{msg_idx}");
            let is_thinking_live = msg_idx + 1 == msgs.len()
                && active_is_working
                && (m.text.trim().is_empty()
                    || replica.live_thinking_msg_id.as_deref() == Some(m.id.as_str()));
            let expanded = is_detail_open(view, &key, is_thinking_live);
            last_detail = Some((key.clone(), is_thinking_live));
            let hdr_txt = if expanded {
                format!("{gutter}- Thought")
            } else {
                let sum = extract_thought_summary(
                    thought,
                    t_w.saturating_sub(gutter.len() + 14).max(8),
                );
                format!("{gutter}+ Thought: {sum}")
            };
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(
                    hdr_txt.clone(),
                    th.thought_header_style(is_thinking_live),
                )),
                plain: hdr_txt,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                details_toggle: Some((key, is_thinking_live)),
            });
            if expanded {
                let body_st = th.muted_style().add_modifier(Modifier::ITALIC);
                let thought_prefix = [
                    Span::styled(gutter.to_string(), th.canvas_style()),
                    Span::styled("┃ ", th.quote_bar_style()),
                ];
                for blk in format_markdown_blocks_with_prefix(
                    thought,
                    &thought_prefix,
                    t_w,
                    Some(body_st),
                    th,
                ) {
                    match blk {
                        FormattedBlock::Line(line, plain) => {
                            rows.push(RenderedTranscriptRow {
                                line,
                                plain,
                                copy_code_payload: None,
                                copy_col_start: 0,
                                copy_width: 0,
                                details_toggle: None,
                            });
                        }
                        FormattedBlock::CodeHeader {
                            line,
                            plain,
                            copy_payload,
                            copy_col_start,
                            copy_width,
                        } => {
                            rows.push(RenderedTranscriptRow {
                                line,
                                plain,
                                copy_code_payload: Some(copy_payload),
                                copy_col_start,
                                copy_width,
                                details_toggle: None,
                            });
                        }
                    }
                }
            }
        }

        for (tc_idx, tc) in m.tool_calls.iter().enumerate() {
            let payload = tc
                .error_preview
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| tc.raw_output.as_deref().filter(|s| !s.trim().is_empty()));
            if let Some(out_txt) = payload {
                let is_err = matches!(tc.status.as_str(), "failed" | "error");
                let default_open = is_err || tc.expanded;
                let tkey = format!("tool:{msg_idx}:{tc_idx}:{}", tc.id);
                let open = is_detail_open(view, &tkey, default_open);
                last_detail = Some((tkey.clone(), default_open));
                let sfx = if open { " [-]" } else { " [+]" };
                let ln = tool_call_line(th, tc, gutter, now_ms, Some(sfx));
                let pl = line_plain_text(&ln).trim_end().to_string();
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    details_toggle: Some((tkey, default_open)),
                });
                if open {
                    let all_lns: Vec<String> = strip_ansi_clean(out_txt)
                        .lines()
                        .map(str::to_string)
                        .collect();
                    let st = if is_err {
                        Style::default().fg(to_ratatui_color(p.alert_red))
                    } else {
                        th.muted_style()
                    };
                    let bw = t_w.saturating_sub(gutter.len() + 4).max(4);
                    for bl in all_lns.iter().take(16) {
                        let clipped = trunc_to_width(bl, bw);
                        let pl = format!("{gutter}  ┃ {clipped}");
                        rows.push(RenderedTranscriptRow {
                            line: Line::from(vec![
                                Span::raw(format!("{gutter}  ")),
                                Span::styled("┃ ", th.quote_bar_style()),
                                Span::styled(clipped, st),
                            ]),
                            plain: pl,
                            copy_code_payload: None,
                            copy_col_start: 0,
                            copy_width: 0,
                            details_toggle: None,
                        });
                    }
                    if all_lns.len() > 16 {
                        let extra =
                            format!("{gutter}  ┃ … ({} more lines)", all_lns.len() - 16);
                        rows.push(RenderedTranscriptRow {
                            line: Line::from(Span::styled(extra.clone(), th.muted_style())),
                            plain: extra,
                            copy_code_payload: None,
                            copy_col_start: 0,
                            copy_width: 0,
                            details_toggle: None,
                        });
                    }
                }
            } else {
                let ln = tool_call_line(th, tc, gutter, now_ms, None);
                let pl = line_plain_text(&ln).trim_end().to_string();
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    details_toggle: None,
                });
            }
        }

        let segments = parse_details_blocks(&m.text);
        if segments.is_empty() && m.thought.is_none() && m.tool_calls.is_empty() {
            let pl = format!("{gutter}…");
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(pl.clone(), th.muted_style())),
                plain: pl,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                details_toggle: None,
            });
        } else {
            for (seg_idx, seg) in segments.into_iter().enumerate() {
                match seg {
                    MessageSegment::Prose(text) => {
                        for blk in format_markdown_blocks(&text, gutter, t_w, th) {
                            match blk {
                                FormattedBlock::Line(line, plain) => {
                                    rows.push(RenderedTranscriptRow {
                                        line,
                                        plain,
                                        copy_code_payload: None,
                                        copy_col_start: 0,
                                        copy_width: 0,
                                        details_toggle: None,
                                    });
                                }
                                FormattedBlock::CodeHeader {
                                    line,
                                    plain,
                                    copy_payload,
                                    copy_col_start,
                                    copy_width,
                                } => {
                                    rows.push(RenderedTranscriptRow {
                                        line,
                                        plain,
                                        copy_code_payload: Some(copy_payload),
                                        copy_col_start,
                                        copy_width,
                                        details_toggle: None,
                                    });
                                }
                            }
                        }
                    }
                    MessageSegment::Details {
                        summary,
                        body,
                        default_open,
                        ..
                    } => {
                        let summary_clean = strip_ansi_and_controls(&summary);
                        let key = format!("{msg_idx}:{seg_idx}:{summary_clean}");
                        let expanded = is_detail_open(view, &key, default_open);
                        last_detail = Some((key.clone(), default_open));
                        let arrow = if expanded { "▾" } else { "▸" };
                        let hdr = format!("{gutter}{arrow} {summary_clean}");
                        rows.push(RenderedTranscriptRow {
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
                            details_toggle: Some((key, default_open)),
                        });
                        if expanded {
                            let detail_prefix = [
                                Span::styled(gutter.to_string(), th.canvas_style()),
                                Span::styled("┃ ", th.quote_bar_style()),
                            ];
                            for blk in format_markdown_blocks_with_prefix(
                                &body,
                                &detail_prefix,
                                t_w,
                                None,
                                th,
                            ) {
                                match blk {
                                    FormattedBlock::Line(line, plain) => {
                                        rows.push(RenderedTranscriptRow {
                                            line,
                                            plain,
                                            copy_code_payload: None,
                                            copy_col_start: 0,
                                            copy_width: 0,
                                            details_toggle: None,
                                        });
                                    }
                                    FormattedBlock::CodeHeader {
                                        line,
                                        plain,
                                        copy_payload,
                                        copy_col_start,
                                        copy_width,
                                    } => {
                                        rows.push(RenderedTranscriptRow {
                                            line,
                                            plain,
                                            copy_code_payload: Some(copy_payload),
                                            copy_col_start,
                                            copy_width,
                                            details_toggle: None,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if m.role == MessageRole::Assistant && area.height >= 16 {
            let next_is_user_or_end = msgs
                .get(msg_idx + 1)
                .is_none_or(|nm| nm.role == MessageRole::User);
            let is_final_streaming = msg_idx + 1 == msgs.len() && active_is_working;
            if next_is_user_or_end
                && !is_final_streaming
                && let Some(s) = summary
            {
                let mode_title = match s.mode {
                    PermissionMode::Auto => "Auto",
                    PermissionMode::Plan => "Plan",
                    PermissionMode::Default => "Default",
                };
                let bar_fg = th
                    .user_bar_style(Some(s.mode), m.is_recovered)
                    .fg
                    .unwrap_or(Color::Reset);
                let model_clean = strip_ansi_and_controls(&s.model_name);
                let pl = format!("{gutter}▣ {mode_title} · {model_clean}");
                rows.push(RenderedTranscriptRow {
                    line: Line::from(vec![
                        Span::raw(gutter.to_string()),
                        Span::styled("▣ ", Style::default().fg(bar_fg)),
                        Span::styled(format!("{mode_title} · {model_clean}"), th.muted_style()),
                    ]),
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    details_toggle: None,
                });
            }
        }
    }

    if active_is_working {
        let last_has_live = msgs.last().is_some_and(|m| {
            m.role == MessageRole::Assistant
                && (!m.text.trim().is_empty() || !m.tool_calls.is_empty())
        });
        if !last_has_live {
            let pl = format!("{gutter}{} Thinking…", spinner_frame(now_ms));
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(
                    pl.clone(),
                    Style::default()
                        .fg(to_ratatui_color(p.accent_primary))
                        .add_modifier(Modifier::BOLD),
                )),
                plain: pl,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                details_toggle: None,
            });
        }
    }
    hit_map.last_detail_key = last_detail;

    let visible_h = transcript_rect.height as usize;
    let total_lines = rows.len();
    let max_offset = total_lines.saturating_sub(visible_h);
    let clamped_offset = view.scroll_offset_from_bottom.min(max_offset);
    let start_line = total_lines
        .saturating_sub(visible_h)
        .saturating_sub(clamped_offset);
    let end_line = (start_line + visible_h).min(total_lines);

    let mut slice_lines = Vec::with_capacity(end_line.saturating_sub(start_line));
    let mut copy_hitboxes = Vec::new();
    let mut details_hitboxes = Vec::new();
    let mut plain_lines = Vec::with_capacity(end_line.saturating_sub(start_line));

    for (rel_y, row) in rows[start_line..end_line].iter().enumerate() {
        if let Some(ref payload) = row.copy_code_payload
            && row.copy_width > 0
            && row.copy_col_start < transcript_rect.width
        {
            copy_hitboxes.push((
                Rect {
                    x: transcript_rect.x + row.copy_col_start,
                    y: transcript_rect.y + rel_y as u16,
                    width: row
                        .copy_width
                        .min(transcript_rect.width.saturating_sub(row.copy_col_start)),
                    height: 1,
                },
                payload.clone(),
            ));
        }
        if let Some((ref key, def_open)) = row.details_toggle {
            details_hitboxes.push((
                Rect {
                    x: transcript_rect.x,
                    y: transcript_rect.y + rel_y as u16,
                    width: transcript_rect.width,
                    height: 1,
                },
                key.clone(),
                def_open,
            ));
        }
        plain_lines.push(row.plain.clone());
        slice_lines.push(row.line.clone());
    }

    hit_map.pane_rects[1] = transcript_rect;
    hit_map.pane_lines[1] = plain_lines;
    hit_map.code_copy_hitboxes.extend(copy_hitboxes);
    hit_map.details_hitboxes.extend(details_hitboxes);
    hit_map.chat_total_rows = total_lines;
    hit_map.chat_visible_rows = visible_h;
    hit_map.chat_visible_start = start_line;
    hit_map.chat_visible_end = end_line;
    hit_map.chat_turn_spans = turn_starts
        .iter()
        .enumerate()
        .map(|(i, (uid, start_row))| {
            let end_row = turn_starts
                .get(i + 1)
                .map(|(_, next_start)| next_start.saturating_sub(1).max(start_row + 1))
                .unwrap_or_else(|| total_lines.max(start_row + 1));
            ChatTurnSpan {
                user_msg_id: uid.clone(),
                start_row: *start_row,
                end_row,
            }
        })
        .collect();

    frame.render_widget(
        Paragraph::new(slice_lines).style(th.canvas_style()),
        transcript_rect,
    );
    render_toasts(frame, chunks[0], replica, view, modal, th, now_ms, hit_map);

    let gutter_rect = inner_h_margin(chunks[1]);
    if view.scroll_offset_from_bottom > 0 && gutter_rect.width > 0 {
        let label = if show_keys {
            " ↓ Jump to latest message · Ctrl+End "
        } else {
            " ↓ Jump to latest message "
        };
        let pill_w = (label.width() as u16).min(gutter_rect.width);
        let pill_rect = Rect {
            x: gutter_rect.x,
            y: gutter_rect.y,
            width: pill_w,
            height: 1,
        };
        hit_map.scroll_pill_rect = Some(pill_rect);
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
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(label, pill_style))),
            pill_rect,
        );
    }

    let comp_focused = view.focus == FocusPane::CenterComposer;
    render_horizontal_rule(frame, chunks[2], th.rule_style(comp_focused));

    if status_chips_h > 0 {
        let chips_inner = inner_h_margin(chunks[3]);
        let mut chip_spans = Vec::new();
        if let Some(s) = summary {
            if let Some(ref gw) = s.gw_status {
                chip_spans.push(Span::styled(
                    format!(
                        "[gw: {} {}/{}] ",
                        gw.phase, gw.subagents_running, gw.subagents_total
                    ),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            }
            if !s.queued_prompts.is_empty() {
                chip_spans.push(Span::styled(
                    format!("[{} queued] ", s.queued_prompts.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
            if s.reverted_turn_count > 0 {
                chip_spans.push(Span::styled(
                    format!("[↶ {} reverted · /redo] ", s.reverted_turn_count),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
        }
        if is_draft_submitting {
            chip_spans.push(Span::styled(
                format!("[{} starting chat…] ", spinner_frame(now_ms)),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ));
        }
        if !view.queued_attachments.is_empty() {
            chip_spans.push(Span::styled(
                format!("[{} attached] ", view.queued_attachments.len()),
                Style::default().fg(to_ratatui_color(p.accent_secondary)),
            ));
        }
        if let Some(banner) = visible_banner {
            let clean = strip_ansi_and_controls(banner);
            let is_err = clean.starts_with("Error:");
            let base_fg = if is_err {
                p.alert_red
            } else {
                p.text_muted
            };
            let accent_fg = if is_err {
                p.alert_red
            } else {
                p.accent_primary
            };
            if let Some(timer) = view
                .status_banner_timer
                .as_ref()
                .filter(|t| t.text == banner)
            {
                let (bar_ratio, fade_alpha) =
                    notification_fade_and_ratio(timer.started_at_ms, timer.expires_at_ms, now_ms);
                let rem_ms = timer.expires_at_ms.saturating_sub(now_ms);
                let bar_cells = 6usize;
                let filled = ((bar_ratio * bar_cells as f64).ceil() as usize)
                    .clamp(usize::from(rem_ms > 0), bar_cells);
                let empty = bar_cells.saturating_sub(filled);
                let (bar_st, track_st, txt_st) = if p.no_bg {
                    let dim = if fade_alpha < 0.74 {
                        Modifier::DIM
                    } else {
                        Modifier::empty()
                    };
                    (
                        Style::default()
                            .fg(to_ratatui_color(accent_fg))
                            .add_modifier(Modifier::BOLD | dim),
                        th.muted_style().add_modifier(dim),
                        Style::default()
                            .fg(to_ratatui_color(base_fg))
                            .add_modifier(dim),
                    )
                } else {
                    (
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(accent_fg, fade_alpha)))
                            .add_modifier(Modifier::BOLD),
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(p.rule_fg, fade_alpha))),
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(base_fg, fade_alpha))),
                    )
                };
                chip_spans.push(Span::styled("━".repeat(filled), bar_st));
                chip_spans.push(Span::styled("─".repeat(empty), track_st));
                chip_spans.push(Span::raw(" "));
                chip_spans.push(Span::styled(clean, txt_st));
            } else {
                let st = if is_err {
                    Style::default().fg(to_ratatui_color(p.alert_red))
                } else {
                    th.muted_style()
                };
                chip_spans.push(Span::styled(clean, st));
            }
            if !slash_hints.is_empty() {
                chip_spans.push(Span::raw("  "));
            }
        }
        if !slash_hints.is_empty() {
            let preview: Vec<String> = slash_hints
                .iter()
                .take(4)
                .map(|(cmd, hint)| {
                    if hint.is_empty() {
                        cmd.clone()
                    } else {
                        format!("{cmd} {hint}")
                    }
                })
                .collect();
            chip_spans.push(Span::styled(
                preview.join(" · "),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(chip_spans)).style(th.canvas_style()),
            chips_inner,
        );
    }

    let comp_inner = inner_h_margin(chunks[4]);
    frame.render_widget(
        Paragraph::new(comp_lines).style(th.canvas_style()),
        comp_inner,
    );
    if !modal.is_open() && comp_focused && comp_inner.width > 2 {
        let cx = comp_inner.x + 2 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(3));
        let cy = comp_inner.y + (ed_cur_row as u16).min(comp_inner.height.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }

    render_horizontal_rule(frame, chunks[5], th.rule_style(comp_focused));
    render_footer_bar(
        frame,
        inner_h_margin(chunks[6]),
        replica,
        view,
        th,
        short_mode,
    );

    if include_inline_quota_footer && chunks[7].height >= 4 {
        let f_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(3)])
            .split(chunks[7]);
        render_horizontal_rule(frame, f_chunks[0], th.rule_style(false));
        render_pinned_quota_hud(
            frame,
            inner_h_margin(f_chunks[1]),
            replica,
            view,
            th,
            now_ms,
            hit_map,
        );
    }
}

fn render_footer_bar(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    compact: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = &th.palette;
    let vim_badge = match view.composer_editor.vim_mode() {
        VimMode::Insert => None,
        _ => view.composer_editor.vim_mode_badge(),
    };
    let w = area.width as usize;
    let summary = active_summary(replica, view);
    let detail_margin = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| &d.full_margin);

    let mut l1_spans: Vec<Span<'static>> = Vec::new();
    let mut r1_spans: Vec<Span<'static>> = Vec::new();
    let mut l2_spans: Vec<Span<'static>> = Vec::new();
    let mut r2_spans: Vec<Span<'static>> = Vec::new();

    if let Some(b) = vim_badge {
        l1_spans.push(Span::styled(
            format!("[{b}] "),
            th.tone_style(SemanticTone::AccentPrimary, true),
        ));
    }
    if view.is_remote {
        l1_spans.push(Span::styled("remote: ", th.muted_style()));
        l1_spans.push(Span::styled(
            "ON",
            th.tone_style(SemanticTone::HealthyGreen, true),
        ));
    }

    if let Some(s) = summary {
        let branch = strip_ansi_and_controls(s.git.branch.as_deref().unwrap_or("main"));
        let dir_raw = Path::new(&s.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&s.cwd);
        let dir = strip_ansi_and_controls(dir_raw);
        let model_clean = strip_ansi_and_controls(&s.model_name);
        let mode_tone = match s.mode {
            PermissionMode::Auto => SemanticTone::AccentPrimary,
            PermissionMode::Plan => SemanticTone::WarningAmber,
            PermissionMode::Default => SemanticTone::AccentSecondary,
        };
        r1_spans.push(Span::styled(
            s.mode.as_str().to_string(),
            th.tone_style(mode_tone, false),
        ));
        r1_spans.push(Span::styled(" · ", th.muted_style()));
        r1_spans.push(Span::styled(
            model_clean,
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ));
        if session_supports_reasoning(replica, s) {
            r1_spans.push(Span::styled(" · ", th.muted_style()));
            r1_spans.push(Span::styled(
                s.effective_effort.as_str().to_string(),
                th.tone_style(SemanticTone::AccentPrimary, false),
            ));
        }
        if s.model_locked_by.is_some() {
            r1_spans.push(Span::styled(
                " [LOCK]",
                th.tone_style(SemanticTone::WarningAmber, false),
            ));
        }
        if let Some(ref sw) = s.queued_switch {
            r1_spans.push(Span::styled(
                format!(" -> next:{}", strip_ansi_and_controls(&sw.model_id)),
                th.muted_style(),
            ));
        }

        let ctx = crate::queries::telemetry::context_telemetry(
            s,
            &view.ui_config.auto_compact,
            &view.env_thresholds,
        );
        let health = crate::queries::telemetry::health_telemetry(Some(s), detail_margin);

        l2_spans.push(Span::styled("ctx: ", th.muted_style()));
        l2_spans.push(Span::styled(
            format!("{}k/{}k ({}%)", ctx.used_k, ctx.denom_k, ctx.pct),
            th.tone_style(ctx.tone, ctx.tone == SemanticTone::CriticalRed),
        ));
        if health.pw_on {
            l2_spans.push(Span::styled(" │ ", th.muted_style()));
            l2_spans.push(Span::styled(
                "pw: ON",
                th.tone_style(SemanticTone::AccentSecondary, false),
            ));
        }

        r2_spans.push(Span::styled(format!("{dir} ({branch})"), th.muted_style()));
        if s.git.added > 0 {
            r2_spans.push(Span::styled(
                format!(" +{}", s.git.added),
                th.tone_style(SemanticTone::HealthyGreen, false),
            ));
        }
        if s.git.modified > 0 {
            r2_spans.push(Span::styled(
                format!(" ~{}", s.git.modified),
                th.tone_style(SemanticTone::WarningAmber, false),
            ));
        }
    } else if let Some(draft) = view.draft() {
        let dir_raw = Path::new(&draft.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&draft.cwd);
        let dir = strip_ansi_and_controls(dir_raw);
        let resolved_model =
            crate::reduce::action::find_draft_model(&replica.models, draft.model_id.as_deref());
        let model_clean = resolved_model
            .map(|m| strip_ansi_and_controls(&m.name))
            .or_else(|| draft.model_id.as_deref().map(strip_ansi_and_controls))
            .unwrap_or_else(|| "default".to_string());
        let mode_tone = match draft.mode {
            PermissionMode::Auto => SemanticTone::AccentPrimary,
            PermissionMode::Plan => SemanticTone::WarningAmber,
            PermissionMode::Default => SemanticTone::AccentSecondary,
        };
        r1_spans.push(Span::styled(
            draft.mode.as_str().to_string(),
            th.tone_style(mode_tone, false),
        ));
        r1_spans.push(Span::styled(" · ", th.muted_style()));
        r1_spans.push(Span::styled(
            model_clean,
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ));
        let supports_reasoning = resolved_model
            .is_some_and(crate::queries::catalog::model_supports_reasoning);
        if supports_reasoning && let Some(eff) = draft.desired_effort {
            r1_spans.push(Span::styled(" · ", th.muted_style()));
            r1_spans.push(Span::styled(
                eff.as_str().to_string(),
                th.tone_style(SemanticTone::AccentPrimary, false),
            ));
        }
        l2_spans.push(Span::styled(
            if draft.is_submitting() {
                "starting…"
            } else {
                "draft"
            },
            th.muted_style(),
        ));
        if let Some(ref slug) = draft.auto_worktree_slug {
            r2_spans.push(Span::styled(
                format!("{dir} (⎇ {})", strip_ansi_and_controls(slug)),
                th.muted_style(),
            ));
        } else {
            r2_spans.push(Span::styled(dir, th.muted_style()));
        }
    } else {
        r1_spans.push(Span::styled("idle", th.muted_style()));
        l2_spans.push(Span::styled("ctx: 0%", th.muted_style()));
        r2_spans.push(Span::styled("no session", th.muted_style()));
    }

    if compact || area.height == 1 {
        let mut merged_spans = Vec::new();
        if !l1_spans.is_empty() {
            merged_spans.extend(l1_spans);
            merged_spans.push(Span::styled(" │ ", th.muted_style()));
        }
        merged_spans.extend(r1_spans);
        merged_spans.push(Span::styled(" │ ", th.muted_style()));
        merged_spans.extend(l2_spans);
        let clipped = clip_spans_to_width(merged_spans, w);
        frame.render_widget(
            Paragraph::new(Line::from(clipped)).style(th.canvas_style()),
            area,
        );
        return;
    }

    let l1_w: usize = l1_spans.iter().map(|s| s.content.width()).sum();
    let min_gap1 = usize::from(l1_w > 0);
    let r1_clipped = clip_spans_to_width(r1_spans, w.saturating_sub(l1_w + min_gap1));
    let r1_w: usize = r1_clipped.iter().map(|s| s.content.width()).sum();
    let gap1 = w.saturating_sub(l1_w + r1_w).max(min_gap1);
    if gap1 > 0 {
        l1_spans.push(Span::raw(" ".repeat(gap1)));
    }
    l1_spans.extend(r1_clipped);

    let l2_w: usize = l2_spans.iter().map(|s| s.content.width()).sum();
    let r2_clipped = clip_spans_to_width(r2_spans, w.saturating_sub(l2_w + 1));
    let r2_w: usize = r2_clipped.iter().map(|s| s.content.width()).sum();
    let gap2 = w.saturating_sub(l2_w + r2_w).max(1);
    l2_spans.push(Span::raw(" ".repeat(gap2)));
    l2_spans.extend(r2_clipped);

    frame.render_widget(
        Paragraph::new(vec![Line::from(l1_spans), Line::from(l2_spans)]).style(th.canvas_style()),
        area,
    );
}

fn clip_spans_to_width(spans: Vec<Span<'static>>, max_w: usize) -> Vec<Span<'static>> {
    let mut rem = max_w;
    let mut out = Vec::with_capacity(spans.len());
    for sp in spans {
        if rem == 0 {
            break;
        }
        let sw = sp.content.width();
        if sw <= rem {
            out.push(sp);
            rem -= sw;
        } else {
            let cut = trunc_to_width(&sp.content, rem);
            if !cut.is_empty() {
                out.push(Span::styled(cut, sp.style));
            }
            break;
        }
    }
    out
}
