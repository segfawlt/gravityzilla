use agy_protocol::session::{MessageRole, is_compact_prompt_text};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, HubCommand};
use crate::queries::sessions::active_summary;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, FocusPane, HistoryHit, RightDockMode, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{line_plain_text, trunc_to_width};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::quota_fmt::{format_local_day_label, format_local_hhmm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPromptKind {
    Rewound,
    Live,
    Compacted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPrompt {
    pub id: String,
    pub display_text: String,
    pub reuse_text: String,
    pub created_at_ms: u64,
    pub kind: HistoryPromptKind,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryModel {
    pub prompts: Vec<HistoryPrompt>,
    pub can_revert: bool,
    pub has_compacted: bool,
    pub can_redo: bool,
    pub live_count: usize,
    pub rewound_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEntry {
    DayDivider(String),
    RewoundDivider,
    CompactedDivider,
    Prompt(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryWindow {
    pub top: usize,
    pub shown: usize,
    pub above: usize,
    pub below: usize,
    pub max_scroll: usize,
}

pub fn build_history_model(replica: &ReplicaStore, view: &ClientViewState) -> HistoryModel {
    let summary = active_summary(replica, view);
    let Some(detail) = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
    else {
        return HistoryModel::default();
    };

    let mut prompts = Vec::new();
    let mut rewound_count = 0usize;
    for rv in &detail.reverted_prompts {
        let reuse = if rv.raw_text.trim().is_empty() {
            rv.text.clone()
        } else {
            rv.raw_text.clone()
        };
        prompts.push(HistoryPrompt {
            id: rv.id.clone(),
            display_text: rv.text.clone(),
            reuse_text: reuse,
            created_at_ms: rv.created_at_ms,
            kind: HistoryPromptKind::Rewound,
        });
        rewound_count += 1;
    }

    let floor_id = summary
        .and_then(|s| s.compacted_through_msg_id.as_ref())
        .or(detail.compacted_through_msg_id.as_ref());
    let compaction_floor_idx = floor_id
        .and_then(|cid| detail.messages.iter().position(|m| &m.id == cid));

    let mut live_count = 0usize;
    let mut has_compacted_prompt = false;
    for (msg_idx, m) in detail.messages.iter().enumerate().rev() {
        if m.role != MessageRole::User || is_compact_prompt_text(&m.text) {
            continue;
        }
        let kind = if compaction_floor_idx.is_some_and(|floor| msg_idx <= floor) {
            has_compacted_prompt = true;
            HistoryPromptKind::Compacted
        } else {
            HistoryPromptKind::Live
        };
        live_count += 1;
        prompts.push(HistoryPrompt {
            id: m.id.clone(),
            display_text: m.text.clone(),
            reuse_text: m.text.clone(),
            created_at_ms: m.created_at_ms,
            kind,
        });
    }

    let can_revert = prompts.iter().any(|p| p.kind == HistoryPromptKind::Live)
        || summary.is_some_and(|s| !s.queued_prompts.is_empty());
    let has_compacted = compaction_floor_idx.is_some() || has_compacted_prompt;
    let can_redo = summary.is_some_and(|s| s.reverted_turn_count > 0) || rewound_count > 0;

    HistoryModel {
        prompts,
        can_revert,
        has_compacted,
        can_redo,
        live_count,
        rewound_count,
    }
}

pub fn build_history_entries(
    prompts: &[HistoryPrompt],
    now_ms: u64,
) -> (Vec<HistoryEntry>, Vec<usize>) {
    let mut entries = Vec::with_capacity(prompts.len() + 3);
    let mut prompt_entry_indices = Vec::with_capacity(prompts.len());
    let mut prev_day: Option<String> = None;
    let mut prev_kind: Option<HistoryPromptKind> = None;

    for (i, p) in prompts.iter().enumerate() {
        let day = format_local_day_label(p.created_at_ms, now_ms);
        if prev_day.as_deref() != Some(day.as_str()) {
            entries.push(HistoryEntry::DayDivider(day.clone()));
            prev_day = Some(day);
        }
        if p.kind == HistoryPromptKind::Rewound && prev_kind != Some(HistoryPromptKind::Rewound) {
            entries.push(HistoryEntry::RewoundDivider);
        } else if p.kind == HistoryPromptKind::Compacted
            && prev_kind != Some(HistoryPromptKind::Compacted)
        {
            entries.push(HistoryEntry::CompactedDivider);
        }
        prompt_entry_indices.push(entries.len());
        entries.push(HistoryEntry::Prompt(i));
        prev_kind = Some(p.kind);
    }

    (entries, prompt_entry_indices)
}

pub fn history_window(total: usize, raw_top: usize, list_h: usize) -> HistoryWindow {
    if list_h == 0 || total == 0 {
        return HistoryWindow {
            top: 0,
            shown: 0,
            above: 0,
            below: 0,
            max_scroll: 0,
        };
    }
    if total <= list_h {
        return HistoryWindow {
            top: 0,
            shown: total,
            above: 0,
            below: 0,
            max_scroll: 0,
        };
    }
    let max_scroll = total.saturating_sub(list_h.saturating_sub(1).max(1));
    let top = raw_top.min(max_scroll);
    let show_up = top > 0 && list_h >= 2;
    let avail_after_up = list_h.saturating_sub(usize::from(show_up));
    let fits_to_end = top.saturating_add(avail_after_up) >= total;
    let show_down = !fits_to_end && avail_after_up >= 2;
    let shown = avail_after_up
        .saturating_sub(usize::from(show_down))
        .min(total.saturating_sub(top));
    let below = total.saturating_sub(top.saturating_add(shown));
    HistoryWindow {
        top,
        shown,
        above: top,
        below,
        max_scroll,
    }
}

pub fn ensure_history_cursor_visible(
    entries_len: usize,
    prompt_entry_indices: &[usize],
    cursor_idx: usize,
    cur_scroll: usize,
    list_h: usize,
) -> usize {
    if entries_len <= list_h || list_h == 0 || cursor_idx == 0 {
        return 0;
    }
    let Some(&entry_idx) = prompt_entry_indices.get(cursor_idx) else {
        return 0;
    };
    let mut win = history_window(entries_len, cur_scroll, list_h);
    if entry_idx < win.top {
        return entry_idx.min(win.max_scroll);
    }
    if entry_idx >= win.top.saturating_add(win.shown) {
        let mut next = entry_idx
            .saturating_add(1)
            .saturating_sub(list_h.saturating_sub(2).max(1))
            .min(win.max_scroll);
        for _ in 0..4 {
            win = history_window(entries_len, next, list_h);
            if entry_idx < win.top.saturating_add(win.shown) {
                break;
            }
            if next >= win.max_scroll {
                break;
            }
            next = next.saturating_add(1);
        }
        return next.min(win.max_scroll);
    }
    win.top
}

pub fn resolve_lit_prompt_idx(
    prompts: &[HistoryPrompt],
    view: &ClientViewState,
    hit_map: &UiHitMap,
) -> Option<usize> {
    if let Some(ref pin_id) = view.history_pinned_msg_id
        && let Some(idx) = prompts
            .iter()
            .position(|p| p.kind != HistoryPromptKind::Rewound && &p.id == pin_id)
    {
        return Some(idx);
    }
    let vis_start = hit_map.chat_visible_start;
    let vis_end = hit_map.chat_visible_end;
    if vis_end > vis_start {
        for (i, p) in prompts.iter().enumerate() {
            if p.kind == HistoryPromptKind::Rewound {
                continue;
            }
            if let Some(span) = hit_map
                .chat_turn_spans
                .iter()
                .find(|s| s.user_msg_id == p.id)
                && span.start_row < vis_end
                && span.end_row > vis_start
            {
                return Some(i);
            }
        }
    }
    prompts
        .iter()
        .position(|p| p.kind != HistoryPromptKind::Rewound)
}

fn flatten_prompt_text(raw: &str) -> (String, bool) {
    let cleaned = strip_ansi_and_controls(raw);
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(rest) = collapsed.strip_prefix('!')
        && !rest.trim().is_empty()
    {
        (format!("! {}", rest.trim_start()), true)
    } else {
        (collapsed, false)
    }
}

fn centered_divider(
    label: &str,
    fill_ch: char,
    label_style: Style,
    line_style: Style,
    width: usize,
) -> Line<'static> {
    if width == 0 {
        return Line::from("");
    }
    let clipped_label = trunc_to_width(label, width);
    let lw = clipped_label.width();
    if width <= lw + 2 {
        return Line::from(Span::styled(clipped_label, label_style));
    }
    let fill = width.saturating_sub(lw + 2);
    let left_n = fill / 2;
    let right_n = fill - left_n;
    let left_s: String = std::iter::repeat_n(fill_ch, left_n).collect();
    let right_s: String = std::iter::repeat_n(fill_ch, right_n).collect();
    Line::from(vec![
        Span::styled(left_s, line_style),
        Span::styled(format!(" {clipped_label} "), label_style),
        Span::styled(right_s, line_style),
    ])
}

#[allow(clippy::too_many_arguments)]
pub fn render_history_body(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) -> (usize, usize) {
    hit_map.pane_rects[2] = area;
    hit_map.history_hitboxes.clear();

    if area.width == 0 || area.height == 0 {
        hit_map.pane_lines[2].clear();
        hit_map.pane_doc_lines[2].clear();
        hit_map.pane_visible_start[2] = 0;
        return (0, 0);
    }

    let p = &th.palette;
    let is_hydrating_active = view
        .viewed_session_id()
        .is_some_and(|id| replica.is_hydrating(id))
        && replica
            .active_detail
            .as_ref()
            .is_none_or(|d| Some(&d.summary.id) != view.viewed_session_id());

    let model = build_history_model(replica, view);
    if model.prompts.is_empty() {
        let lines = if is_hydrating_active {
            vec![Line::from(Span::styled("Loading history…", th.muted_style()))]
        } else {
            let mut out = Vec::new();
            let top_pad = area.height.saturating_sub(4) / 3;
            for _ in 0..top_pad {
                out.push(Line::from(""));
            }
            out.push(Line::from(Span::styled(
                trunc_to_width("No prompts yet", area.width as usize),
                th.heading_style(),
            )));
            out.push(Line::from(Span::styled(
                trunc_to_width("Your prompts in this session.", area.width as usize),
                th.muted_style(),
            )));
            out.push(Line::from(vec![
                Span::styled("Click or Enter to jump, ", th.muted_style()),
                Span::styled(
                    "↻",
                    Style::default().fg(to_ratatui_color(p.accent_secondary)),
                ),
                Span::styled(" to reuse.", th.muted_style()),
            ]));
            out
        };
        hit_map.pane_visible_start[2] = 0;
        hit_map.pane_lines[2] = lines
            .iter()
            .map(|l| line_plain_text(l).trim_end().to_string())
            .collect();
        hit_map.pane_doc_lines[2] = hit_map.pane_lines[2].clone();
        frame.render_widget(Paragraph::new(lines).style(th.canvas_style()), area);
        return (0, 0);
    }

    let total_w = area.width as usize;
    let right_edge = area.x.saturating_add(area.width);
    let mut header_spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;
    let compact_hdr = total_w < 27 && model.can_redo;
    let gap = if compact_hdr { " " } else { "  " };

    let push_btn = |header_spans: &mut Vec<Span<'static>>,
                        x: &mut u16,
                        hitboxes: &mut Vec<(Rect, HistoryHit)>,
                        label: &str,
                        style: Style,
                        hit: HistoryHit| {
        if *x >= right_edge {
            return;
        }
        let rem = (right_edge - *x) as usize;
        let shown = trunc_to_width(label, rem);
        let w = shown.width() as u16;
        if w == 0 {
            return;
        }
        hitboxes.push((
            Rect {
                x: *x,
                y: area.y,
                width: w,
                height: 1,
            },
            hit,
        ));
        header_spans.push(Span::styled(shown, style));
        *x = x.saturating_add(w);
    };

    let rev_lbl = if compact_hdr { "⟲ rev" } else { "⟲ revert" };
    let rev_st = if model.can_revert {
        Style::default().fg(to_ratatui_color(p.alert_green))
    } else {
        th.faint_style()
    };
    push_btn(
        &mut header_spans,
        &mut x,
        &mut hit_map.history_hitboxes,
        rev_lbl,
        rev_st,
        HistoryHit::Revert,
    );

    if model.can_redo && x < right_edge {
        let g = trunc_to_width(gap, (right_edge - x) as usize);
        let gw = g.width() as u16;
        header_spans.push(Span::raw(g));
        x = x.saturating_add(gw);
        push_btn(
            &mut header_spans,
            &mut x,
            &mut hit_map.history_hitboxes,
            "↷ redo",
            Style::default().fg(to_ratatui_color(p.accent_secondary)),
            HistoryHit::Redo,
        );
    }

    if x < right_edge {
        let g = trunc_to_width(gap, (right_edge - x) as usize);
        let gw = g.width() as u16;
        header_spans.push(Span::raw(g));
        x = x.saturating_add(gw);
        let latest_lbl = if compact_hdr { "⤓ end" } else { "⤓ latest" };
        push_btn(
            &mut header_spans,
            &mut x,
            &mut hit_map.history_hitboxes,
            latest_lbl,
            Style::default().fg(to_ratatui_color(p.alert_amber)),
            HistoryHit::Latest,
        );
    }

    let avail_for_count = right_edge.saturating_sub(x).saturating_sub(1) as usize;
    let noun = if model.prompts.len() == 1 {
        "prompt"
    } else {
        "prompts"
    };
    let base_count = if model.rewound_count > 0 {
        format!("{}+ {noun}", model.live_count)
    } else {
        format!("{} {noun}", model.live_count)
    };
    let count_text = [format!("{base_count} this session"), base_count]
        .into_iter()
        .find(|cand| cand.width() <= avail_for_count);
    if let Some(cnt) = count_text {
        let pad = right_edge
            .saturating_sub(x)
            .saturating_sub(cnt.width() as u16) as usize;
        if pad > 0 {
            header_spans.push(Span::raw(" ".repeat(pad)));
        }
        header_spans.push(Span::styled(cnt, th.faint_style()));
    }

    let mut rendered_lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);
    rendered_lines.push(Line::from(header_spans));

    let (entries, _) = build_history_entries(&model.prompts, now_ms);
    let list_h = area.height.saturating_sub(1) as usize;
    let win = history_window(entries.len(), view.history_scroll, list_h);
    let lit_idx = resolve_lit_prompt_idx(&model.prompts, view, hit_map);
    let show_cursor =
        view.focus == FocusPane::RightDock && view.right_dock_mode == RightDockMode::History;
    let clamped_cursor = view
        .history_cursor_idx
        .min(model.prompts.len().saturating_sub(1));

    let rewound_line_st = if p.no_bg {
        th.faint_style()
    } else {
        Style::default().fg(to_ratatui_color(p.canvas_bg.mix(p.alert_green, 0.45)))
    };
    let rewound_lbl_st = Style::default().fg(to_ratatui_color(p.alert_green));
    let cue_lbl_st = Style::default().fg(to_ratatui_color(p.text_muted));

    let mut y = area.y.saturating_add(1);
    if win.above > 0 && y < area.y.saturating_add(area.height) {
        let cue = centered_divider(
            &format!("↑ {} more", win.above),
            '─',
            cue_lbl_st,
            th.rule_style(false),
            total_w,
        );
        hit_map.history_hitboxes.push((
            Rect {
                x: area.x,
                y,
                width: area.width,
                height: 1,
            },
            HistoryHit::CueUp,
        ));
        rendered_lines.push(cue);
        y = y.saturating_add(1);
    }

    let end_idx = win.top.saturating_add(win.shown).min(entries.len());
    for entry in &entries[win.top..end_idx] {
        if y >= area.y.saturating_add(area.height) {
            break;
        }
        match entry {
            HistoryEntry::DayDivider(day) => {
                rendered_lines.push(centered_divider(
                    day,
                    '─',
                    th.muted_style(),
                    th.rule_style(false),
                    total_w,
                ));
            }
            HistoryEntry::RewoundDivider => {
                rendered_lines.push(centered_divider(
                    "Rewound",
                    '~',
                    rewound_lbl_st,
                    rewound_line_st,
                    total_w,
                ));
            }
            HistoryEntry::CompactedDivider => {
                rendered_lines.push(centered_divider(
                    "Compacted",
                    '=',
                    th.muted_style(),
                    th.rule_style(false),
                    total_w,
                ));
            }
            HistoryEntry::Prompt(idx) => {
                let prompt = &model.prompts[*idx];
                let is_cursor = show_cursor && *idx == clamped_cursor;
                let is_lit = lit_idx == Some(*idx);
                let is_dim = prompt.kind != HistoryPromptKind::Live;
                let reuse_st = if is_dim {
                    th.muted_style()
                } else {
                    Style::default().fg(to_ratatui_color(p.accent_secondary))
                };
                let clock_txt = if prompt.created_at_ms > 0 {
                    format!("{}  ", format_local_hhmm(prompt.created_at_ms))
                } else {
                    "--:--  ".to_string()
                };
                let prefix_w = 2 + clock_txt.width();
                let room = total_w.saturating_sub(prefix_w);
                let (flat_txt, is_shell) = flatten_prompt_text(&prompt.display_text);
                let fitted = trunc_to_width(&flat_txt, room);
                let pad_n = room.saturating_sub(fitted.width());

                let text_st = if is_lit {
                    Style::default()
                        .fg(to_ratatui_color(p.accent_primary))
                        .add_modifier(Modifier::BOLD)
                } else if is_dim {
                    th.faint_style()
                } else {
                    th.canvas_style()
                };

                let mut spans = vec![
                    Span::styled("↻ ", reuse_st),
                    Span::styled(clock_txt, th.faint_style()),
                ];
                if is_shell && !fitted.is_empty() {
                    let bang_st = if is_lit {
                        text_st
                    } else if is_dim {
                        th.faint_style()
                    } else {
                        Style::default().fg(to_ratatui_color(p.alert_amber))
                    };
                    spans.push(Span::styled("!", bang_st));
                    spans.push(Span::styled(fitted[1..].to_string(), text_st));
                } else {
                    spans.push(Span::styled(fitted, text_st));
                }
                if pad_n > 0 {
                    spans.push(Span::styled(" ".repeat(pad_n), text_st));
                }

                if is_cursor {
                    spans = spans
                        .into_iter()
                        .map(|sp| {
                            let st = if p.no_bg {
                                sp.style.add_modifier(Modifier::REVERSED)
                            } else {
                                sp.style.bg(to_ratatui_color(p.selected_bg))
                            };
                            Span::styled(sp.content, st)
                        })
                        .collect();
                }

                let reuse_w = 2u16.min(area.width);
                hit_map.history_hitboxes.push((
                    Rect {
                        x: area.x,
                        y,
                        width: reuse_w,
                        height: 1,
                    },
                    HistoryHit::Reuse(*idx),
                ));
                if area.width > reuse_w {
                    hit_map.history_hitboxes.push((
                        Rect {
                            x: area.x.saturating_add(reuse_w),
                            y,
                            width: area.width.saturating_sub(reuse_w),
                            height: 1,
                        },
                        HistoryHit::Jump(*idx),
                    ));
                }
                rendered_lines.push(Line::from(spans));
            }
        }
        y = y.saturating_add(1);
    }

    if win.below > 0 && y < area.y.saturating_add(area.height) {
        let next_top = win.top.saturating_add(win.shown).min(win.max_scroll);
        let cue = centered_divider(
            &format!("↓ {} more", win.below),
            '─',
            cue_lbl_st,
            th.rule_style(false),
            total_w,
        );
        hit_map.history_hitboxes.push((
            Rect {
                x: area.x,
                y,
                width: area.width,
                height: 1,
            },
            HistoryHit::CueDown(next_top),
        ));
        rendered_lines.push(cue);
    }

    hit_map.pane_visible_start[2] = 0;
    hit_map.pane_lines[2] = rendered_lines
        .iter()
        .map(|l| line_plain_text(l).trim_end().to_string())
        .collect();
    hit_map.pane_doc_lines[2] = hit_map.pane_lines[2].clone();
    frame.render_widget(Paragraph::new(rendered_lines).style(th.canvas_style()), area);
    (win.max_scroll, model.prompts.len())
}

pub fn history_jump_to_prompt(app: &mut App, prompt_idx: usize, now_ms: u64) {
    let model = build_history_model(&app.replica, &app.view);
    let Some(prompt) = model.prompts.get(prompt_idx) else {
        return;
    };
    if prompt.kind == HistoryPromptKind::Rewound {
        app.view
            .set_status_banner("Can't jump: rewound out of chat. ↻ reuses it.", now_ms);
        return;
    }
    let Some(span) = app
        .view
        .hit_map
        .chat_turn_spans
        .iter()
        .find(|s| s.user_msg_id == prompt.id)
    else {
        app.view.set_status_banner(
            "Can't jump: prompt not found in chat. ↻ reuses it.",
            now_ms,
        );
        return;
    };
    let total = app.view.hit_map.chat_total_rows;
    let vis = app.view.hit_map.chat_visible_rows;
    let offset = if total <= vis {
        0
    } else {
        let max_off = total - vis;
        let desired_top = span.start_row.min(max_off);
        max_off.saturating_sub(desired_top)
    };
    app.view.scroll_offset_from_bottom = offset;
    app.view.history_pinned_msg_id = Some(prompt.id.clone());
}

pub fn history_reuse_prompt(app: &mut App, prompt_idx: usize) {
    let model = build_history_model(&app.replica, &app.view);
    let Some(prompt) = model.prompts.get(prompt_idx) else {
        return;
    };
    let text = prompt.reuse_text.trim().to_string();
    app.view.composer_editor.push_undo();
    app.view.reset_composer_attachments();
    app.view.composer_editor.set_text(text);
    app.view.composer_editor.cursor = app.view.composer_editor.text.len();
    app.view.composer_editor.history_idx = None;
    app.view.composer_editor.enter_insert_mode();
    app.set_focus(FocusPane::CenterComposer);
}

pub fn history_trigger_revert(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let model = build_history_model(&app.replica, &app.view);
    if model.prompts.is_empty() && !model.can_revert {
        return Vec::new();
    }
    if !model.can_revert {
        let msg = if model.has_compacted {
            "Error: Cannot revert compacted turns"
        } else {
            "Error: No question to revert"
        };
        app.view.set_status_banner(msg, now_ms);
        return Vec::new();
    }
    crate::reduce::action::revert_active_turn(app)
}

pub fn history_trigger_redo(app: &mut App, now_ms: u64) -> Vec<HubCommand> {
    let model = build_history_model(&app.replica, &app.view);
    if !model.can_redo {
        app.view.set_status_banner("Nothing to redo", now_ms);
        return Vec::new();
    }
    crate::reduce::action::redo_active_turn(app)
}

pub fn history_jump_latest(app: &mut App) {
    app.view.scroll_offset_from_bottom = 0;
    app.view.history_pinned_msg_id = None;
}

pub fn history_move_cursor(app: &mut App, target_idx: usize, now_ms: u64) {
    let model = build_history_model(&app.replica, &app.view);
    if model.prompts.is_empty() {
        app.view.history_cursor_idx = 0;
        app.view.history_scroll = 0;
        return;
    }
    let clamped = target_idx.min(model.prompts.len() - 1);
    app.view.history_cursor_idx = clamped;
    let list_h = app.view.hit_map.pane_rects[2].height.saturating_sub(1) as usize;
    if list_h > 0 {
        let (entries, prompt_entry_indices) = build_history_entries(&model.prompts, now_ms);
        app.view.history_scroll = ensure_history_cursor_visible(
            entries.len(),
            &prompt_entry_indices,
            clamped,
            app.view.history_scroll,
            list_h,
        );
    }
}
