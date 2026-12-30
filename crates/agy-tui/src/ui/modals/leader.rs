use agy_protocol::session::PermissionMode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::queries::sessions::{active_summary, is_active_session_gw};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, inner_h_margin, render_horizontal_rule,
    render_rounded_modal_frame,
};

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
            push_pair(&mut lines, hitboxes, 'c', "Stop task", None);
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
            push_pair(&mut lines, hitboxes, 'c', "Stop task", None);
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

pub(super) fn render_leader_overlay(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    group_filter: Option<u8>,
    th: &ThemeStyles,
    hit_map: &mut UiHitMap,
) {
    let modal = centered_rect(area, 58, 72, 46, 25);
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
