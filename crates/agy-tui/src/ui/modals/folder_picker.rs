use agy_protocol::wire::parse_folder_input;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::markdown::{format_relative_age, pad_line_full_width, strip_ansi_clean};
use crate::queries::sessions::is_active_cwd_home;
use crate::state::modal::FolderPickerState;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, render_modal_divider, render_rounded_modal_frame,
    render_vertical_rule, slice_visible_window, truncate_chars,
};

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
