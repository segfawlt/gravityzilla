use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use agy_protocol::session::{ElicitFieldKind, PermissionMode, SessionPhase};
use agy_protocol::wire::{SavedAcpSessionEntry, format_display_path, parse_folder_input};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::markdown::{
    format_relative_age, pad_line_full_width, strip_ansi_clean, wrap_words_by_width,
};
use crate::state::modal::{
    AppModal, FolderPickerState, ModelPickerState, TriageEditorField, TriageEditorState,
};
use crate::state::replica::ReplicaStore;
use crate::state::view::{
    ClientViewState, DisplaySwitcherItem, PickerRow, TriageEditorHit, UiHitMap,
};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::quota_hud_line;
use crate::ui::{
    active_summary, active_used_items, build_switcher_items, canonical_used_row_summary,
    centered_rect, format_quota_clock, inner_h_margin, is_active_cwd_home, is_active_session_gw,
    is_model_effectively_hidden, is_model_explicitly_hidden, is_model_provider_hidden,
    is_provider_hidden, normalize_clean_path, preview_effort_opt, render_horizontal_rule,
    render_modal_divider, render_rounded_modal_frame, render_vertical_rule, slice_visible_window,
    switcher_section_label, trunc_to_width, truncate_chars, visible_models, visible_providers,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::picker_state::{PickerConfigTab, clean_model_name};
use crate::widgets::switcher_state::{SwitcherMode, parse_switcher_query};
use crate::widgets::word_edit::{TextEditor, clamp_char_boundary};

#[allow(clippy::too_many_arguments)]
pub fn render_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    leader_rail_visible: bool,
    hit_map: &mut UiHitMap,
) {
    match modal {
        AppModal::None => {}
        AppModal::Leader { group_filter } => {
            if !leader_rail_visible {
                render_leader_overlay(
                    frame,
                    area,
                    replica,
                    view,
                    *group_filter,
                    th,
                    hit_map,
                );
            }
        }
        AppModal::SessionSwitcher {
            search_mode,
            notice,
            entered_web_from_sessions: _,
            web_chat_target_cwd,
            last_click: _,
        } => render_switcher_modal(
            frame,
            area,
            replica,
            view,
            *search_mode,
            notice.as_deref(),
            web_chat_target_cwd.as_deref(),
            th,
            now_ms,
            hit_map,
        ),
        AppModal::FolderPicker(fp) => {
            render_folder_picker_modal(frame, area, replica, view, fp, th, now_ms, hit_map)
        }
        AppModal::ModelPicker(mp) => {
            render_model_picker_modal(frame, area, replica, view, modal, mp, th, now_ms, hit_map)
        }
        AppModal::TriageEditor(te) => {
            render_triage_editor_modal(frame, area, replica, te, th, hit_map)
        }
        AppModal::ToastInbox { selected_idx } => {
            render_inbox_overlay(frame, area, replica, *selected_idx, th)
        }
        AppModal::KeymapHelp => render_keymap_help_modal(frame, area, view, th),
        AppModal::Elicitation {
            request_id,
            field_idx,
            values,
            text_editor,
        } => render_elicitation_modal(
            frame,
            area,
            replica,
            request_id,
            *field_idx,
            values,
            text_editor,
            th,
        ),
        AppModal::Topics { cursor_idx } => {
            render_topics_modal(frame, area, replica, view, *cursor_idx, th)
        }
        AppModal::Used {
            cursor_idx,
            item_cursor_idx,
        } => render_used_modal(frame, area, replica, view, *cursor_idx, *item_cursor_idx, th),
        AppModal::ConfirmDelete { targets } => {
            render_confirm_delete_modal(frame, area, targets, th)
        }
        AppModal::Rename {
            session_id: _,
            editor,
        } => render_rename_modal(frame, area, editor, th),
        AppModal::AttachmentPreview { idx } => {
            render_attachment_preview_modal(frame, area, view, *idx, th)
        }
        AppModal::SavedAcpSessions {
            entries,
            cursor_idx,
        } => render_saved_acp_sessions_modal(frame, area, entries, *cursor_idx, th),
        AppModal::HomeDirGuard { selected_idx } => {
            render_home_dir_guard_modal(frame, area, *selected_idx, th, hit_map)
        }
    }
}

fn build_leader_lines(
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    g: Option<u8>,
    body_area: Rect,
    in_modal: bool,
    hitboxes: &mut Vec<(Rect, char)>,
) -> Vec<Line<'static>> {
    let p = &th.palette;
    let text_st = if in_modal {
        th.modal_style()
    } else {
        th.canvas_style()
    };
    let sep_st = if in_modal {
        th.modal_muted_style()
    } else {
        th.muted_style()
    };
    let mut key_st = Style::default()
        .fg(to_ratatui_color(p.accent_primary))
        .add_modifier(Modifier::BOLD);
    if !p.no_bg
        && let Some(bg) = text_st.bg
    {
        key_st = key_st.bg(bg);
    }
    let active_mode = active_summary(replica, view).map(|s| s.mode);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_y = body_area.height as usize;

    let push_pair = |lines: &mut Vec<Line<'static>>,
                     hitboxes: &mut Vec<(Rect, char)>,
                     k1: char,
                     l1: &str,
                     k2: Option<(char, &str)>| {
        let row_idx = lines.len();
        let left_txt = format!(" {l1}");
        let left_w = (1 + left_txt.width()) as u16;
        let mut sp = vec![
            Span::styled(k1.to_string(), key_st),
            Span::styled(left_txt, text_st),
        ];
        if row_idx < max_y {
            let w1 = if k2.is_some() {
                left_w.min(body_area.width)
            } else {
                body_area.width
            };
            hitboxes.push((
                Rect {
                    x: body_area.x,
                    y: body_area.y + row_idx as u16,
                    width: w1,
                    height: 1,
                },
                k1,
            ));
        }
        if let Some((k, l)) = k2 {
            let sep = " · ";
            let x2 = body_area
                .x
                .saturating_add(left_w)
                .saturating_add(sep.width() as u16);
            sp.push(Span::styled(sep, sep_st));
            sp.push(Span::styled(k.to_string(), key_st));
            sp.push(Span::styled(format!(" {l}"), text_st));
            if row_idx < max_y && x2 < body_area.x + body_area.width {
                hitboxes.push((
                    Rect {
                        x: x2,
                        y: body_area.y + row_idx as u16,
                        width: (body_area.x + body_area.width).saturating_sub(x2),
                        height: 1,
                    },
                    k,
                ));
            }
        }
        lines.push(Line::from(sp));
    };

    if g.is_none() || g == Some(1) {
        lines.push(Line::from(Span::styled("SESSIONS", th.repo_header_style())));
        push_pair(&mut lines, hitboxes, 's', "Switch", Some(('n', "New")));
        push_pair(&mut lines, hitboxes, 'x', "Close", Some(('d', "Delete")));
        push_pair(&mut lines, hitboxes, 'j', "Next", Some(('k', "Prev")));
        push_pair(&mut lines, hitboxes, 't', "Triage", Some((',', "Toggle left")));
        push_pair(&mut lines, hitboxes, 'h', "Focus left sidebar", None);
        lines.push(Line::from(""));
    }

    if g.is_none() || g == Some(2) {
        if !is_active_session_gw(replica, view) {
            lines.push(Line::from(Span::styled(
                "ACP & MODEL",
                th.repo_header_style(),
            )));
            push_pair(&mut lines, hitboxes, 'p', "Model picker", None);
            push_pair(&mut lines, hitboxes, 'm', "Cycle effort", None);
            push_pair(&mut lines, hitboxes, '[', "Prev", Some((']', "Next model")));
            for (ch, pm, lbl) in [
                ('1', PermissionMode::Auto, "auto"),
                ('2', PermissionMode::Plan, "plan"),
                ('3', PermissionMode::Default, "default"),
            ] {
                let row_idx = lines.len();
                let is_cur = active_mode == Some(pm);
                let l_txt = if is_cur {
                    format!(" [{lbl}]")
                } else {
                    format!(" {lbl}")
                };
                let mut l_st = if is_cur {
                    Style::default()
                        .fg(to_ratatui_color(p.alert_green))
                        .add_modifier(Modifier::BOLD)
                } else {
                    text_st
                };
                if !p.no_bg
                    && let Some(bg) = text_st.bg
                {
                    l_st = l_st.bg(bg);
                }
                if row_idx < max_y {
                    hitboxes.push((
                        Rect {
                            x: body_area.x,
                            y: body_area.y + row_idx as u16,
                            width: body_area.width,
                            height: 1,
                        },
                        ch,
                    ));
                }
                lines.push(Line::from(vec![
                    Span::styled(ch.to_string(), key_st),
                    Span::styled(l_txt, l_st),
                ]));
            }
        } else {
            lines.push(Line::from(Span::styled("MODEL", th.repo_header_style())));
            push_pair(&mut lines, hitboxes, 'p', "Model picker", None);
            push_pair(&mut lines, hitboxes, '[', "Prev", Some((']', "Next model")));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("WEB TASK", th.repo_header_style())));
            push_pair(&mut lines, hitboxes, 'r', "Reload", Some(('t', "Status")));
            push_pair(&mut lines, hitboxes, 'w', "Chats", Some(('o', "Open")));
            push_pair(&mut lines, hitboxes, 'e', "Save", Some(('g', "Config")));
        }
        lines.push(Line::from(""));
    }

    if g.is_none() || g == Some(3) {
        lines.push(Line::from(Span::styled("PANELS", th.repo_header_style())));
        push_pair(&mut lines, hitboxes, 'b', "/btw chat", Some(('f', "Zoom /btw")));
        push_pair(&mut lines, hitboxes, 'l', "Overview", Some(('.', "Hide right")));
        push_pair(&mut lines, hitboxes, 'y', "Copy/Clip", Some(('a', "Attach")));
        let pin_lbl = if view.leader_pinned { "Unpin" } else { "Pin" };
        push_pair(&mut lines, hitboxes, 'v', "View media", Some(('?', pin_lbl)));
    }
    if !in_modal && g.is_none() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled("Alt+S · K Map · q", sep_st)));
    }

    lines
}

pub fn render_far_right_leader_rail(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    if area.width < 4 || area.height < 4 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);
    let hdr = if view.leader_pinned {
        "KEYS · LEADER [PIN]"
    } else {
        "KEYS · LEADER"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hdr, th.heading_style()))).style(th.canvas_style()),
        inner_h_margin(chunks[0]),
    );
    render_horizontal_rule(frame, chunks[1], th.rule_style(false));
    let body_rect = inner_h_margin(chunks[2]);
    let group_filter = match modal {
        AppModal::Leader { group_filter } => *group_filter,
        _ => None,
    };
    let mut hits = Vec::new();
    let lines = build_leader_lines(replica, view, th, group_filter, body_rect, false, &mut hits);
    hit_map.leader_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.canvas_style()), body_rect);
}

fn render_leader_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    group_filter: Option<u8>,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let modal = centered_rect(area, 58, 72, 46, 16);
    let pin_badge = if view.leader_pinned { " [PINNED]" } else { "" };
    let filter_tag = group_filter
        .map(|g| format!(" · group {g}"))
        .unwrap_or_default();
    let inner = render_rounded_modal_frame(
        frame,
        modal,
        &format!("KEYS · Leader (Alt+Space){pin_badge}{filter_tag}"),
        th,
        true,
    );
    if inner.height < 3 || inner.width < 8 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Tab Filter group · 0 All · K Full map · q Quit",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[0],
    );
    let mut hits = Vec::new();
    let lines = build_leader_lines(replica, view, th, group_filter, chunks[2], true, &mut hits);
    hit_map.leader_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[2]);
}

#[allow(clippy::too_many_arguments)]
fn render_switcher_modal(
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
    } else if !active_query.is_empty() {
        let filter_spans = vec![
            Span::styled("Filter: ", th.modal_muted_style()),
            Span::raw(active_query.to_string()),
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
fn render_folder_picker_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    fp: &FolderPickerState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 86, 78, 46, 12);
    let inner = render_rounded_modal_frame(
        frame,
        modal,
        "Project Folder · Switch session",
        th,
        true,
    );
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

    let right_meta = format!("{}/{} folders", fp.filtered.len(), fp.candidates.len());
    let home_warn = if is_active_cwd_home(replica, view) {
        "⚠ in ~ · "
    } else {
        ""
    };
    let right_total_w = home_warn.width() + right_meta.width();
    let title_disp = truncate_chars(
        "New Session · Project Folder",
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

    let mut query_spans = vec![
        Span::styled("/ ", th.active_bar_style()),
        Span::raw(fp.query.clone()),
    ];
    if let Some(slug) = parse_folder_input(&fp.query).worktree_slug {
        query_spans.push(Span::styled(
            format!(" [worktree: {slug}]"),
            Style::default().fg(to_ratatui_color(p.accent_primary)),
        ));
    } else if fp.query.is_empty() {
        query_spans.push(Span::styled(
            "Type path or filter (append -w <slug>)",
            th.modal_muted_style(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(query_spans)).style(th.modal_style()),
        v_chunks[1],
    );
    let cx = v_chunks[1].x + 2 + (fp.query.width() as u16).min(v_chunks[1].width.saturating_sub(3));
    frame.set_cursor_position((cx, v_chunks[1].y));

    let body_rect = if tall {
        render_modal_divider(frame, modal, v_chunks[2].y, th);
        render_modal_divider(frame, modal, v_chunks[4].y, th);
        v_chunks[3]
    } else {
        v_chunks[2]
    };
    let footer_rect = *v_chunks.last().unwrap();

    render_folder_picker_body(frame, body_rect, fp, th, now_ms, hit_map);

    let footer_fit = truncate_chars(
        "j/k move  Tab open dir  type path (-w slug)  Enter create  Esc close",
        footer_rect.width as usize,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer_fit, th.modal_muted_style())))
            .style(th.modal_style()),
        footer_rect,
    );
}

fn render_folder_picker_body(
    frame: &mut Frame,
    area: Rect,
    fp: &FolderPickerState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let (list_rect, rule_rect, prev_rect) = if area.width >= 84 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(52),
                Constraint::Length(1),
                Constraint::Percentage(48),
            ])
            .split(area);
        (
            Rect {
                width: cols[0].width.saturating_sub(1),
                ..cols[0]
            },
            Some(cols[1]),
            Some(Rect {
                x: cols[2].x.saturating_add(1),
                width: cols[2].width.saturating_sub(1),
                ..cols[2]
            }),
        )
    } else {
        (area, None, None)
    };

    let sel = fp.selected_idx.min(fp.filtered.len().saturating_sub(1));
    let (start, slice) = slice_visible_window(&fp.filtered, sel, list_rect.height as usize);
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    let list_w = list_rect.width as usize;

    for (off, cand) in slice.iter().enumerate() {
        let idx = start + off;
        let is_sel = idx == sel;
        let st = if is_sel {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let pfx = if is_sel {
            Span::styled("› ", th.active_bar_style())
        } else {
            Span::raw("  ")
        };
        let badge = if cand.session_count > 0 {
            let age = format_relative_age(cand.last_modified_ms, now_ms);
            if age.is_empty() {
                format!("{}s", cand.session_count)
            } else {
                format!("{}s · {age}", cand.session_count)
            }
        } else if !cand.markers.is_empty() {
            cand.markers
                .iter()
                .take(2)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            String::new()
        };
        let path_budget = list_w.saturating_sub(2 + badge.width() + 2).max(6);
        let disp = truncate_chars(&strip_ansi_clean(&cand.display_path), path_budget);
        let gap = list_w.saturating_sub(2 + disp.width() + badge.width());
        let raw_line = Line::from(vec![
            pfx,
            Span::raw(disp),
            Span::raw(" ".repeat(gap)),
            Span::styled(badge, th.modal_muted_style()),
        ]);
        let (padded, _) = pad_line_full_width(raw_line, list_w, st, p.no_bg, true);
        hits.push((
            Rect {
                x: list_rect.x,
                y: list_rect.y + off as u16,
                width: list_rect.width,
                height: 1,
            },
            idx,
        ));
        lines.push(padded);
    }
    if lines.is_empty() {
        let parsed = parse_folder_input(&fp.query);
        let msg = if !parsed.path_query.trim().is_empty() {
            format!(
                "  Press Enter to open {}",
                strip_ansi_clean(parsed.path_query.trim())
            )
        } else {
            "  No project folders discovered (type a path)".to_string()
        };
        lines.push(Line::from(Span::styled(msg, th.modal_muted_style())));
    }
    hit_map.switcher_row_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), list_rect);

    if let Some(rr) = rule_rect {
        render_vertical_rule(frame, rr, th.modal_rule_style());
    }
    if let Some(pr) = prev_rect {
        let mut plines = Vec::new();
        if let Some(c) = fp.filtered.get(sel) {
            plines.push(Line::from(Span::styled(
                strip_ansi_clean(&c.name),
                th.modal_heading_style(),
            )));
            plines.push(Line::from(Span::styled(
                strip_ansi_clean(&c.display_path),
                th.modal_muted_style(),
            )));
            if !c.markers.is_empty() {
                plines.push(Line::from(""));
                plines.push(Line::from(vec![
                    Span::styled("Markers  ", th.modal_muted_style()),
                    Span::styled(
                        c.markers.join(", "),
                        Style::default().fg(to_ratatui_color(p.accent_primary)),
                    ),
                ]));
            }
            plines.push(Line::from(""));
            plines.push(Line::from(Span::styled(
                "Recent Sessions",
                th.modal_heading_style(),
            )));
            if c.recent_titles.is_empty() {
                plines.push(Line::from(Span::styled(
                    "No prior sessions in this folder.",
                    th.modal_muted_style(),
                )));
            } else {
                for t in &c.recent_titles {
                    plines.push(Line::from(format!("• {}", strip_ansi_clean(t))));
                }
            }
            plines.push(Line::from(""));
            plines.push(Line::from(Span::styled(
                "Tip: append ' -w <slug>' to create a git worktree.",
                th.modal_muted_style(),
            )));
        } else {
            plines.push(Line::from(Span::styled(
                "Type a folder path and press Enter.",
                th.modal_muted_style(),
            )));
        }
        frame.render_widget(
            Paragraph::new(plines)
                .wrap(Wrap { trim: false })
                .style(th.modal_style()),
            pr,
        );
    }
}

fn scroll_window_with_headers(
    total_lines: usize,
    sel_line_idx: usize,
    scroll_top_idx: usize,
    viewport_h: usize,
) -> (usize, usize) {
    if viewport_h == 0 || total_lines == 0 {
        return (0, 0);
    }
    if total_lines <= viewport_h {
        return (0, total_lines);
    }
    let mut start = if scroll_top_idx < sel_line_idx {
        scroll_top_idx
    } else {
        sel_line_idx
    };
    if sel_line_idx >= start + viewport_h {
        start = sel_line_idx + 1 - viewport_h;
    }
    if start + viewport_h > total_lines {
        start = total_lines - viewport_h;
    }
    (start, start + viewport_h)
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

    let active_cwd_norm = normalize_clean_path(Path::new(
        active_summary(replica, view)
            .map(|s| s.cwd.as_str())
            .unwrap_or(view.default_cwd.as_str()),
    ));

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
                let is_cur_folder =
                    grp != "Opened" && normalize_clean_path(Path::new(&s.cwd)) == active_cwd_norm;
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
                    let is_active = view.viewed_session_id.as_ref() == Some(&s.id);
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
                Line::from(vec![
                    pfx,
                    Span::raw(format!("@ {}", strip_ansi_and_controls(&w.title))),
                ])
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
        display_rows.push((
            Line::from(Span::styled(
                "No matching sessions",
                th.modal_muted_style(),
            )),
            None,
        ));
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

            let is_active = view.viewed_session_id.as_ref() == Some(&s.id);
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

#[allow(clippy::too_many_arguments)]
fn render_model_picker_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal_enum: &AppModal,
    mp: &ModelPickerState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let usage_h = if area.height >= 24 {
        5u16
    } else if area.height >= 16 {
        2u16
    } else {
        0u16
    };
    let modal_w = ((area.width as usize * 76) / 100)
        .clamp(52, 74)
        .min(area.width as usize) as u16;
    let max_picker_h = area.height.saturating_sub(usage_h).max(10);
    let picker_h = ((area.height as usize * 68) / 100)
        .max(11)
        .min(max_picker_h as usize) as u16;
    let total_h = (picker_h + usage_h).min(area.height);
    let x = area.x + area.width.saturating_sub(modal_w) / 2;
    let y = area.y + area.height.saturating_sub(total_h) / 2;
    let modal = Rect::new(x, y, modal_w, picker_h.min(area.height));
    let usage_rect = if usage_h > 0 && modal.bottom() < area.bottom() {
        Some(Rect::new(
            x,
            modal.bottom(),
            modal_w,
            usage_h.min(area.bottom() - modal.bottom()),
        ))
    } else {
        None
    };

    let inner = render_rounded_modal_frame(frame, modal, "", th, true);
    if inner.height < 6 || inner.width < 12 {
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

    let on_provs = mp.config_mode && mp.config_tab == PickerConfigTab::Providers;
    let rows = if on_provs {
        Vec::new()
    } else {
        visible_models(replica, view, modal_enum)
    };
    let provs = if on_provs {
        visible_providers(replica, view, modal_enum)
    } else {
        Vec::new()
    };
    let filtered_count = if on_provs { provs.len() } else { rows.len() };
    let total_count = if on_provs {
        let mut s = BTreeSet::new();
        for m in &replica.models {
            s.insert(m.provider_slug().to_string());
        }
        s.len().max(filtered_count)
    } else {
        replica.models.len()
    };

    let title_base = if mp.config_mode {
        let tab_label = match mp.config_tab {
            PickerConfigTab::Models => "Models",
            PickerConfigTab::Providers => "Providers",
        };
        format!("Model & Reasoning Effort · CONFIG:{tab_label}")
    } else {
        "Model & Reasoning Effort".to_string()
    };
    let count_str = format!("{filtered_count}/{total_count}");
    let avail_title_w = (chunks[0].width as usize).saturating_sub(count_str.width() + 1);
    let title_disp = truncate_chars(&title_base, avail_title_w);
    let gap_w = (chunks[0].width as usize).saturating_sub(title_disp.width() + count_str.width());
    let header_line = Line::from(vec![
        Span::styled(title_disp, th.modal_heading_style()),
        Span::raw(" ".repeat(gap_w)),
        Span::styled(count_str, th.modal_muted_style()),
    ]);
    frame.render_widget(Paragraph::new(header_line).style(th.modal_style()), chunks[0]);

    let search_line = if mp.search_mode {
        Line::from(vec![
            Span::styled("/ ", th.active_bar_style()),
            Span::raw(mp.query.clone()),
            Span::styled("_", th.active_bar_style()),
        ])
    } else if !mp.query.is_empty() {
        Line::from(vec![
            Span::styled("Filter: ", th.modal_muted_style()),
            Span::raw(mp.query.clone()),
            Span::styled("  (/ edit · Esc clear)", th.modal_muted_style()),
        ])
    } else {
        Line::from(Span::styled(
            "Search: press / to filter",
            th.modal_muted_style(),
        ))
    };
    frame.render_widget(Paragraph::new(search_line).style(th.modal_style()), chunks[1]);
    render_modal_divider(frame, modal, chunks[2].y, th);

    let inner_w = chunks[3].width as usize;
    let compact_pills = inner_w < 74;
    let mut display_rows: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut sel_line_idx = 0usize;
    let mut scroll_top_idx = 0usize;

    if on_provs {
        let sel = mp.provider_cursor_idx.min(provs.len().saturating_sub(1));
        let mut vis_provs = BTreeSet::new();
        if view.visual_select.is_active() {
            let keys: Vec<String> = provs.iter().map(|(f, _, _)| f.clone()).collect();
            for vi in view.visual_select.clone().resolve_indices(&keys, sel) {
                vis_provs.insert(vi);
            }
        }
        sel_line_idx = sel;
        scroll_top_idx = sel;
        for (i, (slug, count, hidden)) in provs.iter().enumerate() {
            let is_sel = i == sel || vis_provs.contains(&i);
            let st = if is_sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let prefix = if i == sel {
                Span::styled("› ", th.active_bar_style())
            } else {
                Span::raw("  ")
            };
            let tag = if *hidden || is_provider_hidden(replica, view, slug) {
                " [hidden]"
            } else {
                ""
            };
            let raw = Line::from(vec![
                prefix,
                Span::raw(format!("{slug} ({count})")),
                Span::styled(tag, Style::default().fg(to_ratatui_color(p.alert_amber))),
            ]);
            let (padded, _) = pad_line_full_width(raw, inner_w, st, p.no_bg, true);
            display_rows.push((padded, Some(i)));
        }
    } else {
        let sel_idx = mp.selected_idx.min(rows.len().saturating_sub(1));
        let mut vis_models = BTreeSet::new();
        if mp.config_mode && view.visual_select.is_active() {
            let keys: Vec<String> = rows
                .iter()
                .map(|r| {
                    let PickerRow::Model { model, .. } = r;
                    model.canonical_key()
                })
                .collect();
            for vi in view.visual_select.clone().resolve_indices(&keys, sel_idx) {
                vis_models.insert(vi);
            }
        }
        let active_summary_ref = active_summary(replica, view);
        let active_model_id = active_summary_ref
            .map(|s| s.model_id.as_str())
            .unwrap_or("");
        let active_provider_slug = active_summary_ref
            .map(|s| s.effective_provider_slug())
            .unwrap_or("");

        let mut provider_totals: BTreeMap<String, usize> = BTreeMap::new();
        for m in &replica.models {
            *provider_totals
                .entry(m.provider_slug().to_string())
                .or_insert(0) += 1;
        }
        let mut provider_shown: BTreeMap<String, usize> = BTreeMap::new();
        for r in &rows {
            let PickerRow::Model { model, .. } = r;
            *provider_shown
                .entry(model.provider_slug().to_string())
                .or_insert(0) += 1;
        }

        let mut last_section = String::new();
        let mut last_header_line: Option<usize> = None;
        let mut is_first_under_header = false;
        for (idx, row) in rows.iter().enumerate() {
            let is_cursor = idx == sel_idx;
            let selected = is_cursor || vis_models.contains(&idx);
            let st = if selected {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let PickerRow::Model {
                model,
                section,
                pinned,
            } = row;
            if *section != last_section {
                last_section = section.clone();
                let slug = model.provider_slug();
                let shown = provider_shown.get(slug).copied().unwrap_or(0);
                let total = provider_totals.get(slug).copied().unwrap_or(shown);
                let header_text = if mp.config_mode {
                    format!("{slug} ({shown}/{total})")
                } else {
                    format!("{slug} ({shown})")
                };
                last_header_line = Some(display_rows.len());
                is_first_under_header = true;
                display_rows.push((
                    Line::from(Span::styled(header_text, th.repo_header_style())),
                    None,
                ));
            }
            if is_cursor {
                sel_line_idx = display_rows.len();
                scroll_top_idx = if is_first_under_header {
                    last_header_line.unwrap_or(sel_line_idx)
                } else {
                    sel_line_idx
                };
            }
            is_first_under_header = false;

            let is_active = model.id == active_model_id
                && (active_provider_slug.is_empty()
                    || model
                        .provider_slug()
                        .eq_ignore_ascii_case(active_provider_slug));
            let prefix_span = if is_cursor {
                Span::styled("› ", th.active_bar_style())
            } else if is_active {
                Span::styled("▌ ", th.active_bar_style())
            } else if *pinned {
                Span::styled("● ", th.active_bar_style())
            } else {
                Span::raw("  ")
            };

            let is_hidden = if mp.config_mode {
                is_model_effectively_hidden(view, model)
            } else {
                is_model_explicitly_hidden(view, model) || is_model_provider_hidden(view, model)
            };
            let hidden_tag = if is_hidden { " [hidden]" } else { "" };
            let effort_opt = preview_effort_opt(view, model, mp.preview_effort);

            let right_spans: Vec<Span<'static>> = if let Some(eff) = effort_opt {
                if is_cursor {
                    let padded_w: usize = model
                        .supported_efforts
                        .iter()
                        .enumerate()
                        .map(|(ei, e)| {
                            (if ei > 0 { 1 } else { 0 }) + e.pill_label(compact_pills).width() + 2
                        })
                        .sum();
                    let use_padded = model.supported_efforts.len() <= 4
                        || inner_w.saturating_sub(2 + hidden_tag.width() + padded_w + 2) >= 16;
                    let mut spans = Vec::new();
                    for (ei, e) in model.supported_efforts.iter().enumerate() {
                        if ei > 0 {
                            spans.push(Span::raw(" "));
                        }
                        let lbl = e.pill_label(compact_pills);
                        let chip = if use_padded {
                            format!(" {lbl} ")
                        } else {
                            lbl.to_string()
                        };
                        if *e == eff {
                            spans.push(Span::styled(
                                chip,
                                th.active_bar_style()
                                    .add_modifier(Modifier::REVERSED | Modifier::BOLD),
                            ));
                        } else {
                            spans.push(Span::styled(chip, th.modal_muted_style()));
                        }
                    }
                    spans
                } else {
                    vec![Span::styled(
                        format!("[{}]", eff.as_str()),
                        th.modal_muted_style(),
                    )]
                }
            } else {
                vec![Span::styled("—", th.modal_muted_style())]
            };
            let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
            let label_budget = inner_w.saturating_sub(2 + hidden_tag.width() + right_w + 2);
            let model_label = truncate_chars(&clean_model_name(model), label_budget);
            let used_w = 2 + model_label.width() + hidden_tag.width() + right_w;
            let pad_w = inner_w.saturating_sub(used_w);

            let mut line_spans = vec![
                prefix_span,
                Span::raw(model_label),
                Span::styled(
                    hidden_tag.to_string(),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ),
                Span::raw(" ".repeat(pad_w)),
            ];
            line_spans.extend(right_spans);
            let (padded, _) =
                pad_line_full_width(Line::from(line_spans), inner_w, st, p.no_bg, true);
            display_rows.push((padded, Some(idx)));
        }
    }

    if display_rows.is_empty() {
        let diag = if replica.models.is_empty() {
            "  No models loaded from hub."
        } else if !mp.query.is_empty() {
            "  No models match current filter."
        } else {
            "  No visible entries (press c to configure)."
        };
        display_rows.push((Line::from(Span::styled(diag, th.modal_muted_style())), None));
    }

    let (start, end) = scroll_window_with_headers(
        display_rows.len(),
        sel_line_idx,
        scroll_top_idx,
        chunks[3].height as usize,
    );
    let mut visible_lines = Vec::with_capacity(end.saturating_sub(start));
    let mut picker_hits = Vec::new();
    for (rel_y, (ln, item_idx)) in display_rows[start..end].iter().enumerate() {
        if let Some(i) = item_idx {
            picker_hits.push((
                Rect {
                    x: chunks[3].x,
                    y: chunks[3].y + rel_y as u16,
                    width: chunks[3].width,
                    height: 1,
                },
                *i,
            ));
        }
        visible_lines.push(ln.clone());
    }
    hit_map.picker_row_hitboxes = picker_hits;

    frame.render_widget(
        Paragraph::new(visible_lines).style(th.modal_style()),
        chunks[3],
    );

    render_modal_divider(frame, modal, chunks[4].y, th);

    let footer_raw = if mp.config_mode {
        "CONFIG: Tab/h/l models/providers · v/^A select · Space hide/show · J/K move · / find · Enter/q"
    } else {
        "j/k nav  J/K order  h/l effort  f pin  / find  c cfg  Enter  q"
    };
    let footer = truncate_chars(footer_raw, chunks[5].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, th.modal_muted_style())))
            .style(th.modal_style()),
        chunks[5],
    );

    if let Some(u_rect) = usage_rect {
        let avail_w = if u_rect.height >= 5 {
            u_rect
                .width
                .saturating_sub(if u_rect.width >= 6 { 4 } else { 2 })
        } else {
            u_rect.width
        };
        let gemini_line = quota_hud_line(replica, th, "gemini", "Gemini", avail_w, now_ms);
        let claude_line = quota_hud_line(replica, th, "claude", "Claude", avail_w, now_ms);
        if u_rect.height >= 5 {
            let u_inner = render_rounded_modal_frame(frame, u_rect, "Usage", th, false);
            let clock = format_quota_clock(replica, now_ms);
            let status_line = Line::from(vec![
                Span::styled("Status ", th.modal_muted_style()),
                Span::styled(
                    format!("{} session(s) · {clock}", replica.sessions.len()),
                    th.modal_muted_style(),
                ),
            ]);
            frame.render_widget(
                Paragraph::new(vec![gemini_line, claude_line, status_line])
                    .style(th.modal_style()),
                u_inner,
            );
        } else if u_rect.height >= 2 {
            frame.render_widget(Clear, u_rect);
            frame.render_widget(
                Paragraph::new(vec![gemini_line, claude_line]).style(th.modal_style()),
                u_rect,
            );
        }
    }
}

fn render_triage_editor_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    te: &TriageEditorState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 64, 64, 44, 14);
    let session_title = replica
        .sessions
        .get(&te.session_id)
        .map(|s| strip_ansi_and_controls(&s.title))
        .unwrap_or_else(|| te.session_id.0.clone());
    let inner = render_rounded_modal_frame(
        frame,
        modal,
        &format!("Triage DAG · {session_title} (rev {})", te.expected_triage_rev),
        th,
        true,
    );
    if inner.height < 6 || inner.width < 12 {
        return;
    }

    let has_err = te.error_notice.is_some();
    let chunks = if has_err {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(2),
                Constraint::Length(1),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(2),
                Constraint::Length(1),
            ])
            .split(inner)
    };
    let (wait_hdr_rect, list_rect, footer_rect, err_rect) = if has_err {
        (chunks[3], chunks[4], chunks[5], Some(chunks[2]))
    } else {
        (chunks[2], chunks[3], chunks[4], None)
    };

    let row_w = inner.width as usize;
    let mut te_hits = Vec::new();

    // 1. Parked toggle
    let parked_active = te.active_field == TriageEditorField::Parked;
    let parked_st = if parked_active {
        th.selected_style()
    } else {
        th.modal_style()
    };
    let parked_lbl = if te.parked {
        "[x] Parked (deferred from NeedsDecision)"
    } else {
        "[ ] Parked (active triage)"
    };
    let (parked_padded, _) = pad_line_full_width(
        Line::from(vec![
            Span::styled(
                if parked_active { "› " } else { "  " },
                th.active_bar_style(),
            ),
            Span::raw(trunc_to_width(parked_lbl, row_w.saturating_sub(2))),
        ]),
        row_w,
        parked_st,
        p.no_bg,
        true,
    );
    frame.render_widget(
        Paragraph::new(parked_padded).style(th.modal_style()),
        chunks[0],
    );
    te_hits.push((chunks[0], TriageEditorHit::Parked));

    // 2. Cluster editor
    let cluster_active = te.active_field == TriageEditorField::Cluster;
    let cluster_st = if cluster_active {
        th.selected_style()
    } else {
        th.modal_style()
    };
    let cluster_val = if te.cluster_editor.is_empty() && !cluster_active {
        "(none)".to_string()
    } else {
        te.cluster_editor.text.clone()
    };
    let (cluster_padded, _) = pad_line_full_width(
        Line::from(vec![
            Span::styled(
                if cluster_active { "› " } else { "  " },
                th.active_bar_style(),
            ),
            Span::styled("Cluster: ", th.modal_muted_style()),
            Span::raw(trunc_to_width(&cluster_val, row_w.saturating_sub(11))),
        ]),
        row_w,
        cluster_st,
        p.no_bg,
        true,
    );
    frame.render_widget(
        Paragraph::new(cluster_padded).style(th.modal_style()),
        chunks[1],
    );
    te_hits.push((chunks[1], TriageEditorHit::Cluster));
    if cluster_active && chunks[1].width > 12 {
        let cur = clamp_char_boundary(&te.cluster_editor.text, te.cluster_editor.cursor);
        let cx = chunks[1].x
            + 11
            + (te.cluster_editor.text[..cur].width() as u16)
                .min(chunks[1].width.saturating_sub(12));
        frame.set_cursor_position((cx, chunks[1].y));
    }

    // 3. Optional error notice (separate row so Waiting On header stays visible)
    if let (Some(rect), Some(err)) = (err_rect, te.error_notice.as_deref()) {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc_to_width(&strip_ansi_clean(err), row_w),
                Style::default()
                    .fg(to_ratatui_color(p.alert_red))
                    .add_modifier(Modifier::BOLD),
            )))
            .style(th.modal_style()),
            rect,
        );
    }

    // 4. WaitingOn header
    let wait_active = te.active_field == TriageEditorField::WaitingOn;
    let hdr_st = if wait_active {
        th.modal_heading_style()
    } else {
        th.modal_muted_style()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("Waiting On ({} selected):", te.waiting_on.len()),
            hdr_st,
        )))
        .style(th.modal_style()),
        wait_hdr_rect,
    );

    // 5. Candidate sessions list
    let mut wlines = Vec::new();
    if te.candidate_sessions.is_empty() {
        wlines.push(Line::from(Span::styled(
            "  No eligible active blockers",
            th.modal_muted_style(),
        )));
    } else {
        let sel = te
            .waiting_cursor_idx
            .min(te.candidate_sessions.len().saturating_sub(1));
        let (start, slice) =
            slice_visible_window(&te.candidate_sessions, sel, list_rect.height as usize);
        for (off, (cid, title)) in slice.iter().enumerate() {
            let idx = start + off;
            let is_cur = wait_active && idx == sel;
            let checked = te.waiting_on.contains(cid);
            let st = if is_cur {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let check = if checked { "[x]" } else { "[ ]" };
            let phase_tag = match replica.sessions.get(cid) {
                Some(cs) if cs.lifecycle.is_archived() => " [archived]",
                Some(cs) if cs.phase == SessionPhase::Failed => " [failed]",
                Some(cs) if cs.phase == SessionPhase::Aborted => " [aborted]",
                _ => "",
            };
            let raw = Line::from(vec![
                Span::styled(if is_cur { "› " } else { "  " }, th.active_bar_style()),
                Span::raw(trunc_to_width(
                    &format!(
                        "{check} {} ({}){phase_tag}",
                        strip_ansi_and_controls(title),
                        cid.as_str()
                    ),
                    row_w.saturating_sub(2),
                )),
            ]);
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            wlines.push(padded);
            te_hits.push((
                Rect {
                    x: list_rect.x,
                    y: list_rect.y + off as u16,
                    width: list_rect.width,
                    height: 1,
                },
                TriageEditorHit::WaitingRow(idx),
            ));
        }
    }
    frame.render_widget(Paragraph::new(wlines).style(th.modal_style()), list_rect);
    hit_map.triage_editor_hitboxes = te_hits;

    // 6. Footer
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(
                "Tab field · j/k move · Space toggle · Enter save · Esc cancel",
                row_w,
            ),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        footer_rect,
    );
}

fn render_inbox_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    selected_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 66, 42, 10);
    let inner = render_rounded_modal_frame(
        frame,
        modal,
        &format!("Toast Inbox ({})", replica.toast_inbox.len()),
        th,
        true,
    );
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let sel = selected_idx.min(replica.toast_inbox.len().saturating_sub(1));
    let (start, slice) = slice_visible_window(&replica.toast_inbox, sel, chunks[0].height as usize);
    let row_w = chunks[0].width as usize;
    let mut lines = Vec::new();
    for (off, rec) in slice.iter().enumerate() {
        let idx = start + off;
        let st = if idx == sel {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let status = if rec.resolved { "✓" } else { "●" };
        let body_txt = trunc_to_width(
            &format!(
                " {status} {} — {}",
                strip_ansi_and_controls(&rec.title),
                strip_ansi_and_controls(&rec.body)
            ),
            row_w.saturating_sub(1),
        );
        let raw = Line::from(vec![
            Span::styled("▎", Style::default().fg(th.toast_color(rec.severity))),
            Span::raw(body_txt),
        ]);
        let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
        lines.push(padded);
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "Inbox empty",
            th.modal_muted_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter run action · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

fn render_keymap_help_modal(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 64, 66, 46, 13);
    let inner = render_rounded_modal_frame(frame, modal, "Keymap Reference", th, true);
    let km = &view.ui_config.keymaps;
    let lines = vec![
        Line::from(format!("Leader:       {}", km.leader_mode)),
        Line::from(format!("Switcher:     {}", km.switch_sessions)),
        Line::from(format!("Open folder:  {}", km.open_folder)),
        Line::from(format!("Model picker: {}", km.model_picker)),
        Line::from(format!("New session:  {}", km.new_session)),
        Line::from(format!("Web chats:    {}", km.web_chats)),
        Line::from(format!("GW action:    {}", km.gw_action_bar)),
        Line::from(format!("Toast inbox:  {}", km.toast_inbox)),
        Line::from(format!("Focus left:   {}", km.focus_sessions_sidebar)),
        Line::from(format!("Focus right:  {}", km.focus_margin_sidebar)),
        Line::from(format!("Toggle /btw:  {}", km.toggle_btw)),
        Line::from(format!("Full /btw:    {}", km.fullscreen_btw)),
        Line::from(Span::styled("Esc close", th.modal_muted_style())),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

#[allow(clippy::too_many_arguments)]
fn render_elicitation_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    request_id: &str,
    field_idx: usize,
    values: &BTreeMap<String, serde_json::Value>,
    text_editor: &TextEditor,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 62, 44, 12);
    let req_opt = replica
        .pending_elicitations
        .iter()
        .find(|r| r.request_id == request_id)
        .or_else(|| replica.pending_elicitations.first());
    let title = req_opt.map(|r| r.title.as_str()).unwrap_or("Elicitation");
    let inner = render_rounded_modal_frame(frame, modal, title, th, true);
    let row_w = inner.width as usize;
    let mut lines = Vec::new();
    let mut active_cursor: Option<(u16, u16)> = None;
    if let Some(req) = req_opt {
        lines.push(Line::from(Span::styled(
            req.message.clone(),
            th.modal_muted_style(),
        )));
        if let Some(ref url) = req.url {
            lines.push(Line::from(Span::styled(
                format!("URL: {url}"),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            )));
        }
        lines.push(Line::from(""));
        for (idx, field) in req.fields.iter().enumerate() {
            let active = idx == field_idx;
            let st = if active {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let req_mark = if field.required { "*" } else { "" };
            let val_str = match &field.kind {
                ElicitFieldKind::Boolean => {
                    let b = values
                        .get(&field.name)
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if b {
                        "[x] true".into()
                    } else {
                        "[ ] false".into()
                    }
                }
                ElicitFieldKind::Enum { options, multi } => {
                    if *multi {
                        let selected: BTreeSet<&str> = values
                            .get(&field.name)
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                            .unwrap_or_default();
                        let opt_focus = if options.is_empty() {
                            0
                        } else {
                            text_editor.cursor % options.len()
                        };
                        options
                            .iter()
                            .enumerate()
                            .map(|(oi, opt)| {
                                let mark = if selected.contains(opt.as_str()) {
                                    "[x]"
                                } else {
                                    "[ ]"
                                };
                                if active && oi == opt_focus {
                                    format!(">{mark} {opt}<")
                                } else {
                                    format!("{mark} {opt}")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        let cur = values
                            .get(&field.name)
                            .and_then(|v| v.as_str())
                            .unwrap_or_else(|| options.first().map(String::as_str).unwrap_or(""));
                        format!("< {cur} >")
                    }
                }
                _ => {
                    let shown = if active {
                        text_editor.text().to_string()
                    } else {
                        match values.get(&field.name) {
                            Some(serde_json::Value::String(s)) => s.clone(),
                            Some(serde_json::Value::Number(n)) => n.to_string(),
                            _ => String::new(),
                        }
                    };
                    if active {
                        let label_part = format!("{}{} ({}): ", field.label, req_mark, field.name);
                        let row_y = inner.y + lines.len() as u16;
                        let cur_byte = clamp_char_boundary(shown.as_str(), text_editor.cursor);
                        let col_x = inner.x
                            + (label_part.width() + shown[..cur_byte].width()) as u16;
                        active_cursor =
                            Some((col_x.min(inner.x + inner.width.saturating_sub(1)), row_y));
                    }
                    shown
                }
            };
            let raw = Line::from(trunc_to_width(
                &format!("{}{} ({}): {val_str}", field.label, req_mark, field.name),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Tab/↑↓ field · Space toggle · Enter submit · Esc cancel",
            th.modal_muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "No pending elicitation",
            th.modal_muted_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if let Some((cx, cy)) = active_cursor
        && cy < inner.y + inner.height
    {
        frame.set_cursor_position((cx, cy));
    }
}

fn render_home_dir_guard_modal(
    frame: &mut Frame,
    area: Rect,
    selected_idx: usize,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 66, 44, 48, 11);
    let inner =
        render_rounded_modal_frame(frame, modal, "Working in Home Directory (~)", th, true);
    if inner.height < 6 || inner.width < 12 {
        return;
    }
    let row_w = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for wl in wrap_words_by_width(
        "Current session is in ~ without project rules or git context. Your unsent prompt and attachments will be preserved.",
        row_w,
    ) {
        lines.push(Line::from(Span::styled(wl, th.modal_muted_style())));
    }
    lines.push(Line::from(""));

    let choices = [
        "[1] Pick a project folder — recommended",
        "[2] Switch to an existing session",
        "[3] Continue in ~ for this session",
    ];
    let mut hits = Vec::new();
    for (idx, label) in choices.iter().enumerate() {
        let is_sel = idx == selected_idx;
        let st = if is_sel {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let pfx = if is_sel {
            Span::styled("› ", th.active_bar_style())
        } else {
            Span::raw("  ")
        };
        let raw = Line::from(vec![
            pfx,
            Span::raw(trunc_to_width(label, row_w.saturating_sub(2))),
        ]);
        let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
        if lines.len() < inner.height as usize {
            hits.push((
                Rect {
                    x: inner.x,
                    y: inner.y + lines.len() as u16,
                    width: inner.width,
                    height: 1,
                },
                idx,
            ));
        }
        lines.push(padded);
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        trunc_to_width(
            "j/k move · 1-3 choose · Enter confirm · Esc edit draft",
            row_w,
        ),
        th.modal_muted_style(),
    )));
    hit_map.home_guard_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_topics_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 60, 56, 40, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Session Topics", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let topics = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
        .map(|d| d.full_margin.topics.as_slice())
        .unwrap_or(&[]);
    let mut lines = Vec::new();
    if topics.is_empty() {
        lines.push(Line::from(Span::styled(
            "No topics recorded",
            th.modal_muted_style(),
        )));
    } else {
        let sel = cursor_idx.min(topics.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(topics, sel, chunks[0].height as usize);
        for (off, t) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let raw = Line::from(trunc_to_width(
                &format!(
                    "{} {}",
                    if i == sel { "▸" } else { " " },
                    strip_ansi_and_controls(t)
                ),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled("Esc close", th.modal_muted_style())))
            .style(th.modal_style()),
        chunks[1],
    );
}

fn render_used_modal(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    cursor_idx: usize,
    item_cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 64, 60, 42, 10);
    let (cat, _cnt, _ag, _new) = canonical_used_row_summary(replica, view, cursor_idx);
    let inner = render_rounded_modal_frame(frame, modal, &format!("Used · {cat}"), th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let items = active_used_items(replica, view, cursor_idx);
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push(Line::from(Span::styled(
            "No recorded items",
            th.modal_muted_style(),
        )));
    } else {
        let sel = item_cursor_idx.min(items.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(&items, sel, chunks[0].height as usize);
        for (off, (name, path)) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let mark = if i == sel { "▸" } else { " " };
            let raw = Line::from(trunc_to_width(&format!("{mark} {name}  ({path})"), row_w));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "@ insert path · y copy path · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

fn render_confirm_delete_modal(
    frame: &mut Frame,
    area: Rect,
    targets: &[(agy_protocol::session::SessionId, String, u64)],
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 48, 28, 36, 7);
    let inner = render_rounded_modal_frame(frame, modal, "Confirm Delete", th, true);
    let prompt = if targets.len() > 1 {
        format!("Delete {} selected sessions?", targets.len())
    } else {
        let title = targets
            .first()
            .map(|(_, t, _)| t.as_str())
            .unwrap_or("session");
        format!("Delete \"{}\"?", strip_ansi_and_controls(title))
    };
    let lines = vec![
        Line::from(""),
        Line::from(prompt),
        Line::from(""),
        Line::from(Span::styled(
            "[y] Delete   [n/Esc] Cancel",
            th.modal_muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_rename_modal(frame: &mut Frame, area: Rect, editor: &TextEditor, th: &ThemeStyles) {
    let modal = centered_rect(area, 52, 26, 36, 6);
    let inner = render_rounded_modal_frame(frame, modal, "Rename Session", th, true);
    let (ed_lines, _, ed_cur_col) =
        editor.wrapped_lines((inner.width as usize).saturating_sub(2).max(4), 1);
    let shown = ed_lines.first().cloned().unwrap_or_default();
    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("› ", th.active_bar_style()),
            Span::raw(shown),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Enter save · Esc cancel",
            th.modal_muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
    if inner.height >= 2 && inner.width > 3 {
        let cx = inner.x + 2 + (ed_cur_col as u16).min(inner.width.saturating_sub(3));
        frame.set_cursor_position((cx, inner.y + 1));
    }
}

fn render_attachment_preview_modal(
    frame: &mut Frame,
    area: Rect,
    view: &ClientViewState,
    idx: usize,
    th: &ThemeStyles,
) {
    let modal = centered_rect(area, 60, 48, 40, 9);
    let inner = render_rounded_modal_frame(frame, modal, "Attachment Preview", th, true);
    let mut lines = Vec::new();
    if let Some(att) = view.queued_attachments.get(idx) {
        lines.push(Line::from(format!("File: {}", att.filename)));
        lines.push(Line::from(format!("MIME: {}", att.mime_type)));
        lines.push(Line::from(format!(
            "Size: {} b64 bytes",
            att.base64_data.len()
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "No attachment selected",
            th.modal_muted_style(),
        )));
    }
    lines.push(Line::from(Span::styled(
        "Esc close",
        th.modal_muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), inner);
}

fn render_saved_acp_sessions_modal(
    frame: &mut Frame,
    area: Rect,
    entries: &[SavedAcpSessionEntry],
    cursor_idx: usize,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let modal = centered_rect(area, 68, 56, 44, 10);
    let inner = render_rounded_modal_frame(frame, modal, "Saved ACP Sessions", th, true);
    if inner.height < 2 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let row_w = chunks[0].width as usize;
    let mut lines = Vec::new();
    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "No saved ACP sessions",
            th.modal_muted_style(),
        )));
    } else {
        let sel = cursor_idx.min(entries.len().saturating_sub(1));
        let (start, slice) = slice_visible_window(entries, sel, chunks[0].height as usize);
        for (off, entry) in slice.iter().enumerate() {
            let i = start + off;
            let st = if i == sel {
                th.selected_style()
            } else {
                th.modal_style()
            };
            let raw = Line::from(trunc_to_width(
                &format!(
                    "{} {} ({})",
                    if i == sel { "▸" } else { " " },
                    strip_ansi_and_controls(&entry.title),
                    strip_ansi_and_controls(&entry.cwd)
                ),
                row_w,
            ));
            let (padded, _) = pad_line_full_width(raw, row_w, st, p.no_bg, true);
            lines.push(padded);
        }
    }
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter load · Esc close",
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        chunks[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{LifecycleState, SessionId, SessionSummaryLite};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn triage_editor_error_notice_preserves_waiting_on_header_and_populates_hitboxes() {
        let mut replica = ReplicaStore::new();
        let s1 = SessionSummaryLite {
            id: SessionId::from("s1"),
            title: "Main".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(1),
                parked: false,
            },
            ..Default::default()
        };
        let s2 = SessionSummaryLite {
            id: SessionId::from("s2"),
            title: "Blocker".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(2),
                parked: false,
            },
            ..Default::default()
        };
        replica.sessions.insert(s1.id.clone(), s1);
        replica.sessions.insert(s2.id.clone(), s2.clone());

        let te = TriageEditorState {
            session_id: SessionId::from("s1"),
            expected_triage_rev: 4,
            parked: false,
            cluster_editor: TextEditor::new(),
            waiting_on: BTreeSet::new(),
            candidate_sessions: vec![(s2.id, s2.title)],
            waiting_cursor_idx: 0,
            active_field: TriageEditorField::WaitingOn,
            error_notice: Some("patch_triage conflict (409)".into()),
        };
        let th = ThemeStyles::from_palette(
            crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
        );
        let mut hit_map = UiHitMap::default();
        let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
        term.draw(|f| {
            render_triage_editor_modal(f, f.area(), &replica, &te, &th, &mut hit_map);
        })
        .unwrap();

        let buf = term.backend().buffer();
        let mut txt = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                txt.push_str(buf[(x, y)].symbol());
            }
            txt.push('\n');
        }
        assert!(txt.contains("patch_triage conflict (409)"));
        assert!(txt.contains("Waiting On (0 selected):"));
        assert!(
            hit_map
                .triage_editor_hitboxes
                .iter()
                .any(|(_, h)| *h == TriageEditorHit::Parked)
        );
        assert!(
            hit_map
                .triage_editor_hitboxes
                .iter()
                .any(|(_, h)| *h == TriageEditorHit::Cluster)
        );
        assert!(
            hit_map
                .triage_editor_hitboxes
                .iter()
                .any(|(_, h)| *h == TriageEditorHit::WaitingRow(0))
        );
    }
}
