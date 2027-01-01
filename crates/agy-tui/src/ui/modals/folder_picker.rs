use std::path::Path;

use agy_protocol::wire::parse_folder_input;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::input::modals::visible_browse_entries;
use crate::markdown::{format_relative_age, pad_line_full_width, strip_ansi_clean};
use crate::queries::sessions::is_active_cwd_home;
use crate::state::modal::{FolderPickerState, FolderPickerTab};
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, render_modal_divider, render_rounded_modal_frame, render_vertical_rule,
    slice_visible_window, truncate_chars,
};

fn dir_leaf_label(path: &str) -> String {
    if path.trim().is_empty() {
        return "here".to_string();
    }
    if path == "/" {
        return "/".to_string();
    }
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_folder_picker_modal(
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
    let modal = centered_rect(area, 88, 80, 48, 12);
    hit_map.folder_modal_rect = Some(modal);
    hit_map.folder_tab_hitboxes.clear();
    hit_map.folder_parent_hitboxes.clear();
    hit_map.folder_row_hitboxes.clear();

    let title = match fp.tab {
        FolderPickerTab::Browse => "Project Folder · Browse",
        FolderPickerTab::Projects => "Project Folder · Projects",
    };
    let inner = render_rounded_modal_frame(frame, modal, title, th, true);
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

    let browse_lbl = if fp.tab == FolderPickerTab::Browse {
        "[Browse]"
    } else {
        " Browse "
    };
    let proj_lbl = if fp.tab == FolderPickerTab::Projects {
        "[Projects]"
    } else {
        " Projects "
    };
    let browse_st = if fp.tab == FolderPickerTab::Browse {
        Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::BOLD)
    } else {
        th.modal_muted_style()
    };
    let proj_st = if fp.tab == FolderPickerTab::Projects {
        Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::BOLD)
    } else {
        th.modal_muted_style()
    };
    let tab_sep = "  ";
    let tabs_w = browse_lbl.width() + tab_sep.width() + proj_lbl.width();
    hit_map.folder_tab_hitboxes.push((
        Rect {
            x: v_chunks[0].x,
            y: v_chunks[0].y,
            width: browse_lbl.width() as u16,
            height: 1,
        },
        true,
    ));
    hit_map.folder_tab_hitboxes.push((
        Rect {
            x: v_chunks[0].x + (browse_lbl.width() + tab_sep.width()) as u16,
            y: v_chunks[0].y,
            width: proj_lbl.width() as u16,
            height: 1,
        },
        false,
    ));

    let right_meta = match fp.tab {
        FolderPickerTab::Browse => {
            let vis = visible_browse_entries(fp).len();
            let hidden_tag = if fp.show_hidden { " [.*]" } else { "" };
            let spin = if fp.browse_loading {
                format!(" {}", spinner_frame(now_ms))
            } else {
                String::new()
            };
            let trunc = if fp.browse_truncated { "+" } else { "" };
            let path_budget = (v_chunks[0].width as usize).saturating_sub(tabs_w + 14).max(6);
            let disp = truncate_chars(&strip_ansi_clean(&fp.browse_display_path), path_budget);
            format!("{disp} ({vis}{trunc}){hidden_tag}{spin}")
        }
        FolderPickerTab::Projects => {
            format!("{}/{} folders", fp.filtered.len(), fp.candidates.len())
        }
    };
    let home_warn = if is_active_cwd_home(replica, view) {
        "⚠ in ~ · "
    } else {
        ""
    };
    let right_avail = (v_chunks[0].width as usize).saturating_sub(tabs_w + 1);
    let warn_shown = if home_warn.width() <= right_avail {
        home_warn
    } else {
        ""
    };
    let meta_shown = truncate_chars(&right_meta, right_avail.saturating_sub(warn_shown.width()));
    let right_total_w = warn_shown.width() + meta_shown.width();
    let gap_w = (v_chunks[0].width as usize).saturating_sub(tabs_w + right_total_w);
    let mut hdr_spans = vec![
        Span::styled(browse_lbl, browse_st),
        Span::raw(tab_sep),
        Span::styled(proj_lbl, proj_st),
        Span::raw(" ".repeat(gap_w)),
    ];
    if !warn_shown.is_empty() {
        hdr_spans.push(Span::styled(
            warn_shown,
            Style::default()
                .fg(to_ratatui_color(p.alert_amber))
                .add_modifier(Modifier::BOLD),
        ));
    }
    hdr_spans.push(Span::styled(meta_shown, th.modal_muted_style()));
    frame.render_widget(
        Paragraph::new(Line::from(hdr_spans)).style(th.modal_style()),
        v_chunks[0],
    );

    let mut query_spans = vec![
        Span::styled(
            "/ ",
            if fp.search_mode {
                th.active_bar_style()
            } else {
                th.modal_muted_style()
            },
        ),
        Span::raw(strip_ansi_clean(&fp.query)),
    ];
    if let Some(slug) = parse_folder_input(&fp.query).worktree_slug {
        query_spans.push(Span::styled(
            format!(" [worktree: {slug}]"),
            Style::default().fg(to_ratatui_color(p.accent_primary)),
        ));
    } else if fp.query.is_empty() {
        let hint = if fp.search_mode {
            "Type filter, path, or -w <slug> (Esc done)"
        } else if fp.tab == FolderPickerTab::Browse {
            "Press / to filter, type path, or append -w <slug>"
        } else {
            "Press / to filter projects or type path (-w slug)"
        };
        query_spans.push(Span::styled(hint, th.modal_muted_style()));
    }
    frame.render_widget(
        Paragraph::new(Line::from(query_spans)).style(th.modal_style()),
        v_chunks[1],
    );
    if fp.search_mode {
        let cx = v_chunks[1].x + 2 + (fp.query.width() as u16).min(v_chunks[1].width.saturating_sub(3));
        frame.set_cursor_position((cx, v_chunks[1].y));
    }

    let body_rect = if tall {
        render_modal_divider(frame, modal, v_chunks[2].y, th);
        render_modal_divider(frame, modal, v_chunks[4].y, th);
        v_chunks[3]
    } else {
        v_chunks[2]
    };
    let footer_rect = *v_chunks.last().unwrap();

    match fp.tab {
        FolderPickerTab::Browse => {
            render_browse_body(frame, body_rect, fp, th, now_ms, hit_map);
        }
        FolderPickerTab::Projects => {
            render_projects_body(frame, body_rect, fp, th, now_ms, hit_map);
        }
    }

    let footer_txt = if fp.search_mode {
        if fp.tab == FolderPickerTab::Browse {
            "Enter open · Tab step in · type filter/path (-w slug) · Esc normal".to_string()
        } else {
            "Enter create · Tab open dir · type path (-w slug) · Esc normal".to_string()
        }
    } else if fp.tab == FolderPickerTab::Browse {
        let cur_lbl = dir_leaf_label(&fp.browse_display_path);
        let cur_tail = if cur_lbl == "/" || cur_lbl == "here" {
            cur_lbl
        } else {
            format!("{cur_lbl}/")
        };
        let visible = visible_browse_entries(fp);
        if let Some(hl) = visible.get(fp.browse_selected_idx) {
            let hl_name = strip_ansi_clean(&hl.name);
            format!(
                "Enter open {hl_name}/ · Space open {cur_tail} · h/j/k/l nav · / search · . dot · ~ home · Tab projects"
            )
        } else {
            format!(
                "Enter open {cur_tail} · h parent · / search · . dot · ~ home · Tab projects"
            )
        }
    } else {
        "j/k move · l browse · Enter open · / search · Tab browse · ~ home · Esc close".to_string()
    };
    let footer_fit = truncate_chars(&footer_txt, footer_rect.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer_fit, th.modal_muted_style())))
            .style(th.modal_style()),
        footer_rect,
    );
}

fn render_browse_body(
    frame: &mut Frame,
    area: Rect,
    fp: &FolderPickerState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let (parent_rect, rule1, cur_rect, rule2, prev_rect) = if area.width >= 90 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(24),
                Constraint::Length(1),
                Constraint::Percentage(42),
                Constraint::Length(1),
                Constraint::Percentage(34),
            ])
            .split(area);
        (
            Some(cols[0]),
            Some(cols[1]),
            cols[2],
            Some(cols[3]),
            Some(cols[4]),
        )
    } else if area.width >= 60 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(54),
                Constraint::Length(1),
                Constraint::Percentage(46),
            ])
            .split(area);
        (None, None, cols[0], Some(cols[1]), Some(cols[2]))
    } else {
        (None, None, area, None, None)
    };

    if let Some(pr) = parent_rect {
        render_parent_column(frame, pr, fp, th, hit_map);
    }
    if let Some(r1) = rule1 {
        render_vertical_rule(frame, r1, th.modal_rule_style());
    }
    render_current_column(frame, cur_rect, fp, th, now_ms, hit_map);
    if let Some(r2) = rule2 {
        render_vertical_rule(frame, r2, th.modal_rule_style());
    }
    if let Some(pvr) = prev_rect {
        let pad_rect = Rect {
            x: pvr.x.saturating_add(1),
            width: pvr.width.saturating_sub(1),
            ..pvr
        };
        render_browse_preview(frame, pad_rect, fp, th);
    }
}

fn render_parent_column(
    frame: &mut Frame,
    area: Rect,
    fp: &FolderPickerState,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let w = area.width as usize;
    if fp.parent_dir.is_none() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled("  (root /)", th.modal_muted_style())))
                .style(th.modal_style()),
            area,
        );
        return;
    }
    if fp.parent_entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled("  (empty)", th.modal_muted_style())))
                .style(th.modal_style()),
            area,
        );
        return;
    }
    let cur_name = Path::new(&fp.browse_dir)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let sel = fp
        .parent_entries
        .iter()
        .position(|e| e.name == cur_name)
        .unwrap_or(0);
    let (start, slice) = slice_visible_window(&fp.parent_entries, sel, area.height as usize);
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    for (off, entry) in slice.iter().enumerate() {
        let idx = start + off;
        let is_cur = entry.name == cur_name;
        let st = if is_cur {
            th.selected_style()
        } else {
            th.modal_style()
        };
        let sfx = if entry.is_symlink { "@" } else { "/" };
        let raw_name = format!(" {}{}", strip_ansi_clean(&entry.name), sfx);
        let disp = truncate_chars(&raw_name, w);
        let fg_st = if is_cur { st } else { th.modal_muted_style() };
        let (padded, _) = pad_line_full_width(Line::from(Span::styled(disp, fg_st)), w, st, p.no_bg, true);
        hits.push((
            Rect {
                x: area.x,
                y: area.y + off as u16,
                width: area.width,
                height: 1,
            },
            idx,
        ));
        lines.push(padded);
    }
    hit_map.folder_parent_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
}

fn render_current_column(
    frame: &mut Frame,
    area: Rect,
    fp: &FolderPickerState,
    th: &ThemeStyles,
    now_ms: u64,
    hit_map: &mut UiHitMap,
) {
    let p = &th.palette;
    let w = area.width as usize;
    let visible = visible_browse_entries(fp);
    if !fp.browse_readable {
        let msg = fp
            .browse_error
            .as_deref()
            .unwrap_or("unreadable directory");
        let lines = vec![Line::from(Span::styled(
            truncate_chars(&format!("  ({})", strip_ansi_clean(msg)), w),
            th.modal_muted_style(),
        ))];
        frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
        return;
    }
    if visible.is_empty() {
        let msg = if fp.browse_loading && fp.browse_entries.is_empty() {
            format!("  {} Loading…", spinner_frame(now_ms))
        } else if !fp.query.trim().is_empty() {
            let parsed = parse_folder_input(&fp.query);
            format!(
                "  Enter to open {}",
                strip_ansi_clean(parsed.path_query.trim())
            )
        } else {
            "  (leaf directory — Enter opens here)".to_string()
        };
        let lines = vec![Line::from(Span::styled(
            truncate_chars(&msg, w),
            th.modal_muted_style(),
        ))];
        frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
        return;
    }

    let sel = fp.browse_selected_idx.min(visible.len().saturating_sub(1));
    let (start, slice) = slice_visible_window(&visible, sel, area.height as usize);
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    for (off, entry) in slice.iter().enumerate() {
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
        let badge = if entry.session_count > 0 {
            let age = format_relative_age(entry.last_modified_ms, now_ms);
            if age.is_empty() {
                format!("{}s", entry.session_count)
            } else {
                format!("{}s·{age}", entry.session_count)
            }
        } else if let Some(first_marker) = entry.markers.first() {
            first_marker.clone()
        } else {
            String::new()
        };
        let sfx = if entry.is_symlink { "@" } else { "/" };
        let name_budget = w.saturating_sub(2 + badge.width() + 2).max(4);
        let disp = truncate_chars(&format!("{}{}", strip_ansi_clean(&entry.name), sfx), name_budget);
        let gap = w.saturating_sub(2 + disp.width() + badge.width());
        let raw_line = Line::from(vec![
            pfx,
            Span::raw(disp),
            Span::raw(" ".repeat(gap)),
            Span::styled(badge, th.modal_muted_style()),
        ]);
        let (padded, _) = pad_line_full_width(raw_line, w, st, p.no_bg, true);
        hits.push((
            Rect {
                x: area.x,
                y: area.y + off as u16,
                width: area.width,
                height: 1,
            },
            idx,
        ));
        lines.push(padded);
    }
    hit_map.folder_row_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), area);
}

fn render_browse_preview(
    frame: &mut Frame,
    area: Rect,
    fp: &FolderPickerState,
    th: &ThemeStyles,
) {
    if area.width < 6 || area.height == 0 {
        return;
    }
    let p = &th.palette;
    let mut plines = Vec::new();
    let Some(ref pv) = fp.active_preview else {
        let msg = if fp.browse_loading {
            "Loading preview…"
        } else {
            "No preview available."
        };
        plines.push(Line::from(Span::styled(msg, th.modal_muted_style())));
        frame.render_widget(Paragraph::new(plines).style(th.modal_style()), area);
        return;
    };

    plines.push(Line::from(Span::styled(
        strip_ansi_clean(&pv.name),
        th.modal_heading_style(),
    )));
    plines.push(Line::from(Span::styled(
        strip_ansi_clean(&pv.display_path),
        th.modal_muted_style(),
    )));

    if !pv.markers.is_empty() {
        plines.push(Line::from(""));
        plines.push(Line::from(vec![
            Span::styled("Markers  ", th.modal_muted_style()),
            Span::styled(
                pv.markers.join(", "),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ),
        ]));
    }

    plines.push(Line::from(""));
    plines.push(Line::from(Span::styled("Subfolders", th.modal_heading_style())));
    if !pv.readable {
        let err = pv.error.as_deref().unwrap_or("unreadable");
        plines.push(Line::from(Span::styled(
            format!("({})", strip_ansi_clean(err)),
            th.modal_muted_style(),
        )));
    } else if pv.child_dirs.is_empty() {
        plines.push(Line::from(Span::styled(
            "(leaf directory)",
            th.modal_muted_style(),
        )));
    } else {
        let max_children = (area.height as usize)
            .saturating_sub(plines.len() + 3 + pv.recent_titles.len().min(3))
            .max(2);
        for d in pv.child_dirs.iter().take(max_children) {
            plines.push(Line::from(format!("  {}/", strip_ansi_clean(d))));
        }
        let shown = pv.child_dirs.len().min(max_children);
        let remaining = pv.child_total.saturating_sub(shown);
        if remaining > 0 {
            plines.push(Line::from(Span::styled(
                format!("  (+{remaining} more)"),
                th.modal_muted_style(),
            )));
        } else if pv.truncated {
            plines.push(Line::from(Span::styled(
                "  (truncated)",
                th.modal_muted_style(),
            )));
        }
    }

    if !pv.recent_titles.is_empty() {
        plines.push(Line::from(""));
        plines.push(Line::from(Span::styled(
            "Recent Sessions",
            th.modal_heading_style(),
        )));
        for t in &pv.recent_titles {
            plines.push(Line::from(format!("• {}", strip_ansi_clean(t))));
        }
    }

    frame.render_widget(
        Paragraph::new(plines)
            .wrap(Wrap { trim: false })
            .style(th.modal_style()),
        area,
    );
}

fn render_projects_body(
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
    hit_map.folder_row_hitboxes = hits;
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
