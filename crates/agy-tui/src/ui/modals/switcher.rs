use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use agy_protocol::session::SessionPhase;
use agy_protocol::wire::format_display_path;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::markdown::{format_relative_age, pad_line_full_width, strip_ansi_clean};
use crate::queries::sessions::{
    active_summary, build_switcher_items, is_active_cwd_home, normalize_clean_path_for_mode,
    switcher_section_label,
};
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, DisplaySwitcherItem, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, render_horizontal_rule, render_modal_divider,
    render_rounded_modal_frame, render_vertical_rule, trunc_to_width, truncate_chars,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::switcher_state::{SwitcherMode, parse_switcher_query};

use super::scroll_window_with_headers;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_switcher_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    search_mode: bool,
    notice: Option<&str>,
    web_chat_target_cwd: Option<&str>,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 86, 78, 46, 12);
    let inner = render_rounded_modal_frame(frame, modal, "Switch session", th, true);
    if inner.height < 4 || inner.width < 12 {
        return;
    }

    let tall = inner.height >= 10;
    let v_chunks = if tall {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(2),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(inner)
    };

    let mode = parse_switcher_query(&view.switcher.query);
    let is_web_mode = matches!(mode, SwitcherMode::WebChats { .. });
    let left_title = if is_web_mode {
        "Gemini Web Chats"
    } else if view.switcher.show_archived {
        "Archived Sessions"
    } else {
        "Sessions"
    };

    let live_count = replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active())
        .count();
    let arch_count = replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_archived())
        .count();
    let right_meta = if is_web_mode {
        let tgt = web_chat_target_cwd
            .or_else(|| active_summary(replica, view).map(|s| s.cwd.as_str()))
            .unwrap_or(view.default_cwd.as_str());
        let base = format_display_path(tgt, view.home_dir.as_deref());
        format!("[folder: {base}] · {} chats", replica.web_chats.len())
    } else {
        let mut s = format!("{live_count} opened");
        if arch_count > 0 {
            s.push_str(&format!(" · {arch_count} archived"));
        }
        if view.switcher.has_pending_updates() {
            s.push_str(" · ↻ ^R");
        }
        s
    };

    let home_warn = if is_active_cwd_home(replica, view) {
        "⚠ in ~ · "
    } else {
        ""
    };
    let right_total_w = home_warn.width() + right_meta.width();
    let title_disp = truncate_chars(
        left_title,
        (v_chunks[0].width as usize).saturating_sub(right_total_w + 1),
    );
    let gap_w = (v_chunks[0].width as usize).saturating_sub(title_disp.width() + right_total_w);
    let mut hdr_spans = vec![
        Span::styled(title_disp, th.modal_heading_style()),
        Span::raw(" ".repeat(gap_w)),
    ];
    if !home_warn.is_empty() {
        hdr_spans.push(Span::styled(
            home_warn,
            Style::default()
                .fg(to_ratatui_color(p.alert_amber))
                .add_modifier(Modifier::BOLD),
        ));
    }
    hdr_spans.push(Span::styled(right_meta, th.modal_muted_style()));
    frame.render_widget(
        Paragraph::new(Line::from(hdr_spans)).style(th.modal_style()),
        v_chunks[0],
    );

    let active_query = view.switcher.query.as_str();
    let display_filter = if is_web_mode {
        active_query.strip_prefix('@').unwrap_or(active_query)
    } else {
        active_query
    };
    if let Some(notice_txt) = notice {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc_to_width(&strip_ansi_clean(notice_txt), v_chunks[1].width as usize),
                Style::default()
                    .fg(to_ratatui_color(p.alert_amber))
                    .add_modifier(Modifier::BOLD),
            )))
            .style(th.modal_style()),
            v_chunks[1],
        );
    } else if search_mode {
        let search_line = Line::from(vec![
            Span::styled("/ ", th.active_bar_style()),
            Span::raw(active_query.to_string()),
            Span::styled("_", th.active_bar_style()),
        ]);
        frame.render_widget(
            Paragraph::new(search_line).style(th.modal_style()),
            v_chunks[1],
        );
        let cx = v_chunks[1].x
            + 2
            + (active_query.width() as u16).min(v_chunks[1].width.saturating_sub(3));
        frame.set_cursor_position((cx, v_chunks[1].y));
    } else if !display_filter.is_empty() {
        let filter_spans = vec![
            Span::styled("Filter: ", th.modal_muted_style()),
            Span::raw(display_filter.to_string()),
            Span::styled("  (/ edit · Esc clear)", th.modal_muted_style()),
        ];
        frame.render_widget(
            Paragraph::new(Line::from(filter_spans)).style(th.modal_style()),
            v_chunks[1],
        );
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Search: press / to filter",
                th.modal_muted_style(),
            )))
            .style(th.modal_style()),
            v_chunks[1],
        );
    }

    let body_rect = if tall {
        render_modal_divider(frame, modal, v_chunks[2].y, th);
        render_modal_divider(frame, modal, v_chunks[4].y, th);
        v_chunks[3]
    } else {
        v_chunks[2]
    };
    let footer_rect = *v_chunks.last().unwrap();

    let items = build_switcher_items(replica, view);
    let sel_idx = view
        .switcher
        .selected_idx
        .min(items.len().saturating_sub(1));
    if inner.width >= 86 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(52),
                Constraint::Length(1),
                Constraint::Percentage(48),
            ])
            .split(body_rect);
        let left_col = Rect {
            width: cols[0].width.saturating_sub(1),
            ..cols[0]
        };
        let right_col = Rect {
            x: cols[2].x.saturating_add(1),
            width: cols[2].width.saturating_sub(1),
            ..cols[2]
        };
        render_switcher_list(
            frame,
            left_col,
            replica,
            view,
            &items,
            sel_idx,
            th,
            now_ms,
            hit_map,
        );
        render_vertical_rule(frame, cols[1], th.modal_rule_style());
        render_switcher_preview(
            frame,
            right_col,
            &items,
            sel_idx,
            view,
            web_chat_target_cwd,
            th,
            now_ms,
        );
    } else if inner.width >= 72 && body_rect.height >= 8 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(56),
                Constraint::Length(1),
                Constraint::Percentage(44),
            ])
            .split(body_rect);
        render_switcher_list(
            frame,
            rows[0],
            replica,
            view,
            &items,
            sel_idx,
            th,
            now_ms,
            hit_map,
        );
        render_horizontal_rule(frame, rows[1], th.modal_rule_style());
        render_switcher_preview(
            frame,
            rows[2],
            &items,
            sel_idx,
            view,
            web_chat_target_cwd,
            th,
            now_ms,
        );
    } else if view.switcher.preview_expanded_narrow {
        render_switcher_preview(
            frame,
            body_rect,
            &items,
            sel_idx,
            view,
            web_chat_target_cwd,
            th,
            now_ms,
        );
    } else {
        render_switcher_list(
            frame,
            body_rect,
            replica,
            view,
            &items,
            sel_idx,
            th,
            now_ms,
            hit_map,
        );
    }

    let footer_raw = if is_web_mode {
        "j/k move  / search  o folder  r reload  Enter import  Esc back"
    } else if view.visual_select.is_active() {
        "j/k extend  ^A all  x/a archive  d delete  v/Esc clear"
    } else if view.switcher.show_archived {
        "j/k move  / search  Enter/u restore  d delete  A active  Esc back"
    } else {
        "j/k move  Tab section  / search  v select  t triage  n new  o folder  w web  r rename  x close  a archive  d delete  Enter switch  Esc/q close"
    };
    let footer_fit = truncate_chars(footer_raw, footer_rect.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer_fit, th.modal_muted_style())))
            .style(th.modal_style()),
        footer_rect,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_switcher_list(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    items: &[DisplaySwitcherItem],
    selected_idx: usize,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = &th.palette;
    let list_w = area.width as usize;

    let mut vis_set = BTreeSet::new();
    if let Some(anchor) = view.visual_select.anchor_key() {
        let keys: Vec<String> = items
            .iter()
            .map(|it| match it {
                DisplaySwitcherItem::Session { row, .. } => row.session_id.clone(),
                _ => String::new(),
            })
            .collect();
        if let Some(a_idx) = keys.iter().position(|k| !k.is_empty() && k == anchor) {
            let clamped = selected_idx.min(keys.len().saturating_sub(1));
            let (lo, hi) = if a_idx <= clamped {
                (a_idx, clamped)
            } else {
                (clamped, a_idx)
            };
            for (k, key) in keys.iter().enumerate().take(hi + 1).skip(lo) {
                if !key.is_empty() {
                    vis_set.insert(k);
                }
            }
        }
    }

    let grouped_default = matches!(
        parse_switcher_query(&view.switcher.query),
        SwitcherMode::Sessions { ref query } if query.trim().is_empty()
    ) && !view.switcher.show_archived;

    let active_cwd_norm = normalize_clean_path_for_mode(
        Path::new(
            active_summary(replica, view)
                .map(|s| s.cwd.as_str())
                .unwrap_or(view.default_cwd.as_str()),
        ),
        view.is_remote,
    );

    let distinct_web_accounts: BTreeSet<Option<u32>> =
        replica.web_chats.iter().map(|w| w.account).collect();
    let multi_web_accounts =
        distinct_web_accounts.len() > 1 || replica.web_chats.iter().any(|w| w.account.unwrap_or(0) > 0);

    let mut group_counts: HashMap<String, usize> = HashMap::new();
    if grouped_default {
        for it in items {
            if let DisplaySwitcherItem::Session {
                summary: Some(s), ..
            } = it
            {
                *group_counts
                    .entry(switcher_section_label(replica, view, s))
                    .or_insert(0) += 1;
            }
        }
    }

    let mut display_rows: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut last_group: Option<String> = None;
    let mut last_hdr_idx: Option<usize> = None;
    let mut first_under_hdr = false;
    let mut sel_line_idx = 0usize;
    let mut scroll_top_idx = 0usize;

    for (idx, item) in items.iter().enumerate() {
        if grouped_default
            && let DisplaySwitcherItem::Session {
                summary: Some(s), ..
            } = item
        {
            let grp = switcher_section_label(replica, view, s);
            if last_group.as_deref() != Some(grp.as_str()) {
                let cnt = group_counts.get(&grp).copied().unwrap_or(1);
                let is_cur_folder = grp != "Opened"
                    && normalize_clean_path_for_mode(Path::new(&s.cwd), view.is_remote)
                        == active_cwd_norm;
                let mut h_spans = vec![Span::styled(
                    format!("{grp} ({cnt})"),
                    th.modal_heading_style(),
                )];
                if is_cur_folder {
                    h_spans.push(Span::styled(" · current folder", th.modal_muted_style()));
                }
                last_hdr_idx = Some(display_rows.len());
                first_under_hdr = true;
                display_rows.push((Line::from(h_spans), None));
                last_group = Some(grp);
            }
        }

        let is_cursor = idx == selected_idx;
        let is_selected = is_cursor || vis_set.contains(&idx);
        let st = if is_selected {
            th.selected_style()
        } else {
            th.modal_style()
        };
        if is_cursor {
            sel_line_idx = display_rows.len();
            scroll_top_idx = if first_under_hdr {
                last_hdr_idx.unwrap_or(sel_line_idx)
            } else {
                sel_line_idx
            };
        }
        first_under_hdr = false;

        let raw_line = match item {
            DisplaySwitcherItem::Session { row, summary } => {
                if row.tombstoned || summary.is_none() {
                    let bar = if is_cursor {
                        Span::styled("› ", th.active_bar_style())
                    } else {
                        Span::raw("  ")
                    };
                    Line::from(vec![
                        bar,
                        Span::styled(
                            format!("{} (archived)", strip_ansi_and_controls(&row.session_id)),
                            th.modal_muted_style(),
                        ),
                    ])
                } else if let Some(s) = summary {
                    let is_active = view.viewed_session_id() == Some(&s.id);
                    let in_folder_grp =
                        grouped_default && switcher_section_label(replica, view, s) != "Opened";
                    let pfx = if is_cursor && is_active {
                        Span::styled("›● ", th.active_bar_style())
                    } else if is_cursor {
                        Span::styled(
                            if in_folder_grp { "›  " } else { "› " },
                            th.active_bar_style(),
                        )
                    } else if is_active {
                        Span::styled(" ● ", th.active_bar_style())
                    } else if in_folder_grp {
                        Span::raw("   ")
                    } else {
                        Span::raw("  ")
                    };
                    let pfx_w = pfx.content.width();
                    let fork = if row.indent_fork { "└ " } else { "" };
                    let raw_title = strip_ansi_and_controls(&s.title);
                    let title_base = if raw_title.trim().is_empty() {
                        "(empty session)".to_string()
                    } else {
                        raw_title
                    };
                    let arch_tag = if s.lifecycle.is_archived() {
                        " [archived]"
                    } else {
                        ""
                    };
                    let full_title = format!("{fork}{title_base}{arch_tag}");

                    let right_spans: Vec<Span<'static>> = if is_active {
                        vec![Span::styled(
                            "current",
                            Style::default()
                                .fg(to_ratatui_color(p.accent_primary))
                                .add_modifier(Modifier::BOLD),
                        )]
                    } else {
                        let age = format_relative_age(s.updated_at_ms, now_ms);
                        let status_opt: Option<(String, Style)> = match s.phase {
                            SessionPhase::Aborted => Some((
                                "aborted".to_string(),
                                Style::default().fg(to_ratatui_color(p.alert_red)),
                            )),
                            SessionPhase::Failed => Some((
                                "failed".to_string(),
                                Style::default().fg(to_ratatui_color(p.alert_red)),
                            )),
                            SessionPhase::Working => Some((
                                format!("{} work", spinner_frame(now_ms)),
                                Style::default().fg(to_ratatui_color(p.accent_primary)),
                            )),
                            SessionPhase::WaitingInput => Some((
                                "input".to_string(),
                                Style::default().fg(to_ratatui_color(p.accent_secondary)),
                            )),
                            SessionPhase::Idle if s.margin_preview.steps_total > 0 => Some((
                                format!(
                                    "{}/{}",
                                    s.margin_preview.steps_done, s.margin_preview.steps_total
                                ),
                                Style::default().fg(to_ratatui_color(p.alert_green)),
                            )),
                            _ => None,
                        };
                        let mut rs = Vec::new();
                        if let Some((txt, col)) = status_opt {
                            rs.push(Span::styled(txt, col));
                            if !age.is_empty() {
                                rs.push(Span::styled(" · ", th.modal_muted_style()));
                            }
                        }
                        if !age.is_empty() {
                            rs.push(Span::styled(age, th.modal_muted_style()));
                        }
                        rs
                    };
                    let right_w: usize = right_spans.iter().map(|sp| sp.content.width()).sum();
                    let title_budget = list_w.saturating_sub(pfx_w + right_w + 2).max(4);
                    let title_fit = truncate_chars(&full_title, title_budget);
                    let gap = list_w.saturating_sub(pfx_w + title_fit.width() + right_w);
                    let title_st = if is_active {
                        Style::default()
                            .fg(to_ratatui_color(p.accent_primary))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        th.modal_style()
                    };
                    let mut sp = vec![
                        pfx,
                        Span::styled(title_fit, title_st),
                        Span::raw(" ".repeat(gap)),
                    ];
                    sp.extend(right_spans);
                    Line::from(sp)
                } else {
                    Line::from("")
                }
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                let pfx = if is_cursor {
                    Span::styled("› ", th.active_bar_style())
                } else {
                    Span::raw("  ")
                };
                let wt = slug
                    .as_ref()
                    .map(|s| format!(" [worktree: {}]", strip_ansi_and_controls(s)))
                    .unwrap_or_default();
                let disp = format_display_path(cwd, view.home_dir.as_deref());
                Line::from(vec![
                    pfx,
                    Span::raw(format!("+ Open {}{wt}", strip_ansi_and_controls(&disp))),
                ])
            }
            DisplaySwitcherItem::WebChat(w) => {
                let pfx = if is_cursor {
                    Span::styled("› ", th.active_bar_style())
                } else {
                    Span::raw("  ")
                };
                let marker = if w.is_pinned {
                    Span::styled(
                        "@ ★ ",
                        Style::default()
                            .fg(to_ratatui_color(p.accent_primary))
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled("@ ", th.modal_muted_style())
                };
                let mut meta_parts: Vec<String> = Vec::new();
                if multi_web_accounts
                    && let Some(acct) = w.account
                {
                    meta_parts.push(format!("/u/{acct}"));
                }
                if w.updated_at_ms > 0 {
                    let age = format_relative_age(w.updated_at_ms, now_ms);
                    if !age.is_empty() {
                        meta_parts.push(age);
                    }
                }
                let right_txt = meta_parts.join(" · ");
                let pfx_w = pfx.content.width();
                let marker_w = marker.content.width();
                let right_w = right_txt.width();
                let title_budget = list_w.saturating_sub(pfx_w + marker_w + right_w + 2).max(4);
                let title_fit = truncate_chars(&strip_ansi_and_controls(&w.title), title_budget);
                let gap = list_w.saturating_sub(pfx_w + marker_w + title_fit.width() + right_w);
                let mut sp = vec![pfx, marker, Span::raw(title_fit)];
                if !right_txt.is_empty() {
                    sp.push(Span::raw(" ".repeat(gap)));
                    sp.push(Span::styled(right_txt, th.modal_muted_style()));
                }
                Line::from(sp)
            }
            DisplaySwitcherItem::ActionCmd { label, .. } => {
                let pfx = if is_cursor {
                    Span::styled("› ", th.active_bar_style())
                } else {
                    Span::raw("  ")
                };
                Line::from(vec![pfx, Span::raw(format!("> {label}"))])
            }
            DisplaySwitcherItem::HiddenEmptyToggle { count, expanded } => {
                let pfx = if is_cursor {
                    Span::styled("› ", th.active_bar_style())
                } else {
                    Span::raw("  ")
                };
                let arrow = if *expanded { "▾" } else { "▸" };
                Line::from(vec![
                    pfx,
                    Span::styled(
                        format!("{arrow} {count} empty hidden (^E)"),
                        th.modal_muted_style(),
                    ),
                ])
            }
        };

        let (padded, _) = pad_line_full_width(raw_line, list_w, st, p.no_bg, true);
        display_rows.push((padded, Some(idx)));
    }

    if display_rows.is_empty() {
        let is_web_mode = matches!(
            parse_switcher_query(&view.switcher.query),
            SwitcherMode::WebChats { .. }
        );
        let empty_msg = if is_web_mode {
            if view.web_chats_loading {
                "Loading Gemini Web chats..."
            } else {
                "No matching Gemini Web chats (press r to reload)"
            }
        } else {
            "No matching sessions"
        };
        display_rows.push((Line::from(Span::styled(empty_msg, th.modal_muted_style())), None));
    }

    let (start, end) = scroll_window_with_headers(
        display_rows.len(),
        sel_line_idx,
        scroll_top_idx,
        area.height as usize,
    );
    let mut visible_lines = Vec::with_capacity(end.saturating_sub(start));
    let mut hits = Vec::new();
    for (rel_y, (ln, item_idx)) in display_rows[start..end].iter().enumerate() {
        if let Some(i) = item_idx {
            hits.push((
                Rect {
                    x: area.x,
                    y: area.y + rel_y as u16,
                    width: area.width,
                    height: 1,
                },
                *i,
            ));
        }
        visible_lines.push(ln.clone());
    }
    hit_map.switcher_row_hitboxes = hits;
    frame.render_widget(Paragraph::new(visible_lines).style(th.modal_style()), area);
}

#[allow(clippy::too_many_arguments)]
fn render_switcher_preview(
    frame: &mut Frame,
    area: Rect,
    items: &[DisplaySwitcherItem],
    selected_idx: usize,
    view: &ClientViewState,
    web_chat_target_cwd: Option<&str>,
    th: &ThemeStyles,
    now_ms: u64,
) {
    let p = &th.palette;
    let mut lines = Vec::new();

    if view.visual_select.is_active() {
        let keys: Vec<String> = items
            .iter()
            .map(|it| match it {
                DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                    row.session_id.clone()
                }
                _ => String::new(),
            })
            .collect();
        let indices = view.visual_select.clone().resolve_indices(&keys, selected_idx);
        if indices.len() >= 2 {
            lines.push(Line::from(Span::styled(
                format!("Visual Selection ({} sessions)", indices.len()),
                th.modal_heading_style(),
            )));
            lines.push(Line::from(""));
            for i in indices.iter().take(10) {
                if let Some(DisplaySwitcherItem::Session {
                    summary: Some(s), ..
                }) = items.get(*i)
                {
                    let t = strip_ansi_and_controls(&s.title);
                    let t = if t.trim().is_empty() {
                        "(empty session)"
                    } else {
                        t.as_str()
                    };
                    lines.push(Line::from(format!("• {t}")));
                }
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "x/a archive · d delete · Esc clear selection",
                th.modal_muted_style(),
            )));
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .style(th.modal_style()),
                area,
            );
            return;
        }
    }

    match items.get(selected_idx) {
        Some(DisplaySwitcherItem::Session {
            summary: Some(s), ..
        }) => {
            let raw_title = strip_ansi_and_controls(&s.title);
            let title_disp = if raw_title.trim().is_empty() {
                "(empty session)".to_string()
            } else {
                raw_title
            };
            lines.push(Line::from(Span::styled(
                title_disp.clone(),
                th.modal_heading_style(),
            )));

            let is_active = view.viewed_session_id() == Some(&s.id);
            let (st_lbl, st_col) = if is_active {
                ("Current", to_ratatui_color(p.accent_primary))
            } else {
                match s.phase {
                    SessionPhase::Working => ("◐ Working", to_ratatui_color(p.accent_primary)),
                    SessionPhase::WaitingInput => {
                        ("◆ Waiting", to_ratatui_color(p.accent_secondary))
                    }
                    SessionPhase::Aborted => ("✗ Aborted", to_ratatui_color(p.alert_red)),
                    SessionPhase::Failed => ("! Failed", to_ratatui_color(p.alert_red)),
                    SessionPhase::Idle => ("○ Idle", to_ratatui_color(p.text_muted)),
                }
            };
            let dp = format_display_path(&s.cwd, view.home_dir.as_deref());
            let age = if is_active && s.message_count == 0 {
                "now".to_string()
            } else {
                let a = format_relative_age(s.updated_at_ms, now_ms);
                if a.is_empty() {
                    "now".to_string()
                } else {
                    a
                }
            };
            lines.push(Line::from(vec![
                Span::styled(st_lbl, Style::default().fg(st_col)),
                Span::styled(
                    format!(" · {} · {age}", strip_ansi_and_controls(&dp)),
                    th.modal_muted_style(),
                ),
            ]));
            if let Some(ref cluster) = s.triage.cluster {
                lines.push(Line::from(Span::styled(
                    format!("Cluster: {}", strip_ansi_and_controls(cluster)),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                )));
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("Goal", th.modal_heading_style())));
            let non_blank = |opt: Option<&str>| {
                opt.map(strip_ansi_and_controls)
                    .filter(|g| !g.trim().is_empty())
            };
            let goal = non_blank(s.margin_preview.goal.as_deref())
                .or_else(|| non_blank(s.last_message_preview.as_deref()))
                .unwrap_or(title_disp);
            lines.push(Line::from(goal));

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("Triage & Plan", th.modal_heading_style())));
            if s.margin_preview.steps_total > 0 {
                lines.push(Line::from(format!(
                    "Plan: {}/{} steps",
                    s.margin_preview.steps_done, s.margin_preview.steps_total
                )));
            }
            if let Some(ref outcome) = s.margin_preview.outcome_label {
                lines.push(Line::from(format!(
                    "Outcome: {}",
                    strip_ansi_and_controls(outcome)
                )));
            }
            if !s.triage.waiting_on.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("Waiting on {} session(s)", s.triage.waiting_on.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                )));
            }
        }
        Some(DisplaySwitcherItem::CreateWorktree { cwd, slug }) => {
            lines.push(Line::from(Span::styled(
                "New Folder / Worktree Session",
                th.modal_heading_style(),
            )));
            lines.push(Line::from(format!("Base folder: {cwd}")));
            if let Some(sl) = slug {
                lines.push(Line::from(format!("Auto git worktree branch: {sl}")));
            } else {
                lines.push(Line::from(Span::styled(
                    "Tip: append ' -w <slug>' to create an isolated git worktree",
                    th.modal_muted_style(),
                )));
            }
        }
        Some(DisplaySwitcherItem::WebChat(w)) => {
            lines.push(Line::from(Span::styled(
                strip_ansi_and_controls(&w.title),
                th.modal_heading_style(),
            )));
            let mut meta_spans: Vec<Span<'static>> = if w.is_pinned {
                vec![Span::styled(
                    "★ Pinned",
                    Style::default()
                        .fg(to_ratatui_color(p.accent_primary))
                        .add_modifier(Modifier::BOLD),
                )]
            } else {
                vec![Span::styled("Gemini Web", th.modal_muted_style())]
            };
            if let Some(acct) = w.account {
                meta_spans.push(Span::styled(format!(" · /u/{acct}"), th.modal_muted_style()));
            }
            if w.updated_at_ms > 0 {
                let age = format_relative_age(w.updated_at_ms, now_ms);
                if !age.is_empty() {
                    meta_spans.push(Span::styled(format!(" · {age}"), th.modal_muted_style()));
                }
            }
            lines.push(Line::from(meta_spans));
            lines.push(Line::from(Span::styled(
                format!("ID: {}", strip_ansi_and_controls(&w.id)),
                th.modal_muted_style(),
            )));
            let tgt = web_chat_target_cwd.unwrap_or(view.default_cwd.as_str());
            lines.push(Line::from(Span::styled(
                format!(
                    "Import into: {}",
                    format_display_path(tgt, view.home_dir.as_deref())
                ),
                th.modal_muted_style(),
            )));
        }
        _ => {
            lines.push(Line::from(Span::styled(
                "Select an item to preview",
                th.modal_muted_style(),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(th.modal_style()),
        area,
    );
}
