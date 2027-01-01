use std::borrow::Cow;

use agy_protocol::session::PermissionMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::queries::sessions::{active_summary, is_active_session_gw};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{BoardViewMode, ClientViewState, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    inner_h_margin, line_plain_text, render_horizontal_rule, render_modal_divider,
    render_rounded_modal_frame, trunc_to_width,
};
use crate::widgets::client_keymap::{ChordKey, KeyChord};

type LeaderEntry = (KeyEvent, &'static str, &'static str);
type DynLeaderEntry = (KeyEvent, Cow<'static, str>, &'static str);

fn format_keymap_label(spec: &str) -> String {
    spec.split('+')
        .map(|part| {
            let mut chars = part.trim().chars();
            match chars.next() {
                Some(first) => {
                    let rest: String = chars.collect();
                    format!("{}{rest}", first.to_ascii_uppercase())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn keymap_entry(spec: &str, desc: &'static str) -> DynLeaderEntry {
    let Some(chord) = KeyChord::parse(spec) else {
        return (
            special_key(KeyCode::Char('a'), KeyModifiers::ALT),
            Cow::Borrowed("Alt+A"),
            desc,
        );
    };
    let mut mods = KeyModifiers::NONE;
    if chord.alt {
        mods |= KeyModifiers::ALT;
    }
    if chord.ctrl {
        mods |= KeyModifiers::CONTROL;
    }
    if chord.shift {
        mods |= KeyModifiers::SHIFT;
    }
    let code = match chord.key {
        ChordKey::Char(c) if chord.shift && c.is_ascii_alphabetic() => {
            KeyCode::Char(c.to_ascii_uppercase())
        }
        ChordKey::Char(c) => KeyCode::Char(c),
        ChordKey::Space => KeyCode::Char(' '),
        ChordKey::Enter => KeyCode::Enter,
        ChordKey::Esc => KeyCode::Esc,
        ChordKey::Backspace => KeyCode::Backspace,
        ChordKey::Delete => KeyCode::Delete,
        ChordKey::Tab if chord.shift => KeyCode::BackTab,
        ChordKey::Tab => KeyCode::Tab,
        ChordKey::Up => KeyCode::Up,
        ChordKey::Down => KeyCode::Down,
        ChordKey::Left => KeyCode::Left,
        ChordKey::Right => KeyCode::Right,
        ChordKey::Home => KeyCode::Home,
        ChordKey::End => KeyCode::End,
        ChordKey::PageUp => KeyCode::PageUp,
        ChordKey::PageDown => KeyCode::PageDown,
    };
    (KeyEvent::new(code, mods), Cow::Owned(format_keymap_label(spec)), desc)
}

fn plain_key(ch: char) -> KeyEvent {
    let mods = if ch.is_ascii_uppercase() {
        KeyModifiers::SHIFT
    } else {
        KeyModifiers::NONE
    };
    KeyEvent::new(KeyCode::Char(ch), mods)
}

fn special_key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

fn leader_styles(th: &ThemeStyles, in_modal: bool) -> (Style, Style, Style, Style) {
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
    let heading_st = if in_modal {
        th.modal_heading_style()
    } else {
        th.repo_header_style()
    };
    let mut key_st = Style::default()
        .fg(to_ratatui_color(p.accent_primary))
        .add_modifier(Modifier::BOLD);
    if !p.no_bg
        && let Some(bg) = text_st.bg
    {
        key_st = key_st.bg(bg);
    }
    (text_st, sep_st, heading_st, key_st)
}

fn push_entry_pair(
    lines: &mut Vec<Line<'static>>,
    hitboxes: &mut Vec<(Rect, KeyEvent)>,
    body_area: Rect,
    in_modal: bool,
    styles: (Style, Style, Style, Style),
    left: LeaderEntry,
    right: Option<LeaderEntry>,
) {
    push_dyn_entry_pair(
        lines,
        hitboxes,
        body_area,
        in_modal,
        styles,
        (left.0, Cow::Borrowed(left.1), left.2),
        right.map(|(k, l, d)| (k, Cow::Borrowed(l), d)),
    );
}

fn push_dyn_entry_pair(
    lines: &mut Vec<Line<'static>>,
    hitboxes: &mut Vec<(Rect, KeyEvent)>,
    body_area: Rect,
    in_modal: bool,
    styles: (Style, Style, Style, Style),
    left: DynLeaderEntry,
    right: Option<DynLeaderEntry>,
) {
    let (text_st, sep_st, _, key_st) = styles;
    let max_y = body_area.height as usize;
    let row_idx = lines.len();
    let left_label = format!(" {}", left.2);
    let left_w = left.1.width() + left_label.width();
    let mut sp = vec![
        Span::styled(left.1, key_st),
        Span::styled(left_label, text_st),
    ];

    let align_cols = in_modal && body_area.width >= 44;
    let col_pad = 22usize;

    if row_idx < max_y {
        let hit_w = if right.is_some() {
            if align_cols {
                (left_w.max(col_pad) as u16).min(body_area.width)
            } else {
                (left_w as u16).min(body_area.width)
            }
        } else {
            body_area.width
        };
        hitboxes.push((
            Rect {
                x: body_area.x,
                y: body_area.y + row_idx as u16,
                width: hit_w,
                height: 1,
            },
            left.0,
        ));
    }

    if let Some(r) = right {
        let x2 = if align_cols {
            let pad = col_pad.saturating_sub(left_w).max(2);
            sp.push(Span::styled(" ".repeat(pad), text_st));
            body_area.x.saturating_add((left_w + pad) as u16)
        } else {
            let sep = " · ";
            sp.push(Span::styled(sep, sep_st));
            body_area
                .x
                .saturating_add((left_w + sep.width()) as u16)
        };
        sp.push(Span::styled(r.1, key_st));
        sp.push(Span::styled(format!(" {}", r.2), text_st));
        if row_idx < max_y && x2 < body_area.x + body_area.width {
            hitboxes.push((
                Rect {
                    x: x2,
                    y: body_area.y + row_idx as u16,
                    width: (body_area.x + body_area.width).saturating_sub(x2),
                    height: 1,
                },
                r.0,
            ));
        }
    }
    lines.push(Line::from(sp));
}

fn build_chat_leader_lines(
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
    g: Option<u8>,
    body_area: Rect,
    in_modal: bool,
    hitboxes: &mut Vec<(Rect, KeyEvent)>,
) -> Vec<Line<'static>> {
    let p = &th.palette;
    let styles = leader_styles(th, in_modal);
    let (text_st, sep_st, heading_st, key_st) = styles;
    let active_mode = active_summary(replica, view)
        .map(|s| s.mode)
        .or_else(|| view.draft().map(|d| d.mode));
    let is_gw = is_active_session_gw(replica, view);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_y = body_area.height as usize;

    if g.is_none() || g == Some(1) {
        lines.push(Line::from(Span::styled("Sessions", heading_st)));
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('s'), "s", "Switch"),
            Some((plain_key('n'), "n", "New")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('B'), "B", "Session board"),
            (!is_gw).then_some((plain_key('o'), "o", "Open folder")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('x'), "x", "Close"),
            Some((plain_key('d'), "d", "Delete")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('j'), "j", "Next"),
            Some((plain_key('k'), "k", "Prev")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('t'), "t", "Triage"),
            Some((plain_key(','), ",", "Toggle left")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('h'), "h", "Focus left"),
            (!is_gw).then_some((plain_key('w'), "w", "Web chats")),
        );
        lines.push(Line::from(""));
    }

    if g.is_none() || g == Some(2) {
        if !is_gw {
            lines.push(Line::from(Span::styled("Model & mode", heading_st)));
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('p'), "p", "Model picker"),
                Some((plain_key('m'), "m", "Cycle effort")),
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('c'), "c", "Stop task"),
                None,
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('e'), "e", "Edit queued"),
                Some((plain_key('E'), "E", "Drop queued")),
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('['), "[", "Prev model"),
                Some((plain_key(']'), "]", "Next model")),
            );
            let row_idx = lines.len();
            let mut mode_spans: Vec<Span<'static>> = Vec::new();
            let mut x_off = 0u16;
            for (idx, (ch, pm, lbl)) in [
                ('2', PermissionMode::Plan, "plan"),
                ('3', PermissionMode::Default, "default"),
            ]
            .into_iter()
            .enumerate()
            {
                if idx > 0 {
                    let sep = " · ";
                    mode_spans.push(Span::styled(sep, sep_st));
                    x_off = x_off.saturating_add(sep.width() as u16);
                }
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
                let seg_w = (1 + l_txt.width()) as u16;
                if row_idx < max_y && x_off < body_area.width {
                    hitboxes.push((
                        Rect {
                            x: body_area.x.saturating_add(x_off),
                            y: body_area.y + row_idx as u16,
                            width: seg_w.min(body_area.width.saturating_sub(x_off)),
                            height: 1,
                        },
                        plain_key(ch),
                    ));
                }
                mode_spans.push(Span::styled(ch.to_string(), key_st));
                mode_spans.push(Span::styled(l_txt, l_st));
                x_off = x_off.saturating_add(seg_w);
            }
            lines.push(Line::from(mode_spans));
        } else {
            lines.push(Line::from(Span::styled("Model", heading_st)));
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('p'), "p", "Model picker"),
                None,
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('c'), "c", "Stop task"),
                None,
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('['), "[", "Prev model"),
                Some((plain_key(']'), "]", "Next model")),
            );
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("Web task", heading_st)));
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('r'), "r", "Reload"),
                Some((plain_key('t'), "t", "Status")),
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('w'), "w", "Chats"),
                Some((plain_key('o'), "o", "Open")),
            );
            push_entry_pair(
                &mut lines,
                hitboxes,
                body_area,
                in_modal,
                styles,
                (plain_key('e'), "e", "Save"),
                Some((plain_key('g'), "g", "Config")),
            );
        }
        lines.push(Line::from(""));
    }

    if g.is_none() || g == Some(3) {
        lines.push(Line::from(Span::styled("Panels", heading_st)));
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('b'), "b", "/btw chat"),
            Some((plain_key('f'), "f", "Full /btw")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('l'), "l", "Overview"),
            Some((plain_key('H'), "H", "History")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('y'), "y", "Copy reply"),
            Some((plain_key('a'), "a", "Attach")),
        );
        let pin_lbl = if view.leader_pinned {
            "Unpin rail"
        } else {
            "Pin rail"
        };
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('v'), "v", "View media"),
            Some((plain_key('u'), "u", "Revert turn")),
        );
        push_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            in_modal,
            styles,
            (plain_key('.'), ".", "Toggle right"),
            Some((plain_key('?'), "?", pin_lbl)),
        );
    }

    if !in_modal && g.is_none() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled("K Map · ? Unpin · q", sep_st)));
    }

    lines
}

fn build_board_leader_lines(
    view: &ClientViewState,
    is_ltree: bool,
    th: &ThemeStyles,
    body_area: Rect,
    hitboxes: &mut Vec<(Rect, KeyEvent)>,
) -> Vec<Line<'static>> {
    let styles = leader_styles(th, true);
    let (_, sep_st, heading_st, _) = styles;
    let mut lines: Vec<Line<'static>> = Vec::new();

    lines.push(Line::from(Span::styled("Navigate & open", heading_st)));
    lines.push(Line::from(Span::styled(
        "h/j/k/l Move · { / } Repo · g / G Top/bottom",
        sep_st,
    )));
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (special_key(KeyCode::Enter, KeyModifiers::NONE), "Enter", "Open chat"),
        Some((special_key(KeyCode::Char(' '), KeyModifiers::NONE), "Space", "Sync focus")),
    );
    let tab_lbl = if is_ltree {
        "Column view"
    } else {
        "L-Tree view"
    };
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('/'), "/", "Filter"),
        Some((special_key(KeyCode::Tab, KeyModifiers::NONE), "Tab", tab_lbl)),
    );
    let margin_lbl = if view.board_margin_peek_open {
        "Hide margin"
    } else {
        "Show margin"
    };
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('m'), "m", margin_lbl),
        Some((plain_key('z'), "z", "Fold repo")),
    );
    if !view.board_only {
        push_dyn_entry_pair(
            &mut lines,
            hitboxes,
            body_area,
            true,
            styles,
            keymap_entry(&view.ui_config.keymaps.toggle_session_board, "Back to chat"),
            None,
        );
    }
    lines.push(Line::from(""));

    lines.push(Line::from(Span::styled("Triage", heading_st)));
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('f'), "f / 1", "Toggle [1ST]"),
        Some((plain_key('a'), "a", "Mark Active")),
    );
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('L'), "L", "Mark Later"),
        Some((plain_key('D'), "D", "Mark Done")),
    );
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('w'), "w", "Edit wait DAG"),
        Some((plain_key('W'), "W", "Clear wait")),
    );
    let parked_lbl = if view.board_show_parked {
        "Active board"
    } else {
        "Parked only"
    };
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('p'), "p", "Park / unpark"),
        Some((plain_key('P'), "Alt+P / P", parked_lbl)),
    );
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('v'), "v", "Visual range"),
        None,
    );
    lines.push(Line::from(""));

    lines.push(Line::from(Span::styled("Manage", heading_st)));
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('x'), "x", "Close session"),
        Some((plain_key('X'), "X", "Close all Done")),
    );
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('u'), "u", "Undo close"),
        Some((plain_key('d'), "d", "Delete")),
    );
    push_entry_pair(
        &mut lines,
        hitboxes,
        body_area,
        true,
        styles,
        (plain_key('s'), "s", "Switcher"),
        Some((plain_key('n'), "n", "New session")),
    );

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
        "Keys · Leader [pin]"
    } else {
        "Keys · Leader"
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
    let lines = build_chat_leader_lines(replica, view, th, group_filter, body_rect, false, &mut hits);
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
    let is_board = view.fullscreen_board;
    let is_ltree = area.width < 100 || view.board_view_mode == BoardViewMode::LTree;
    let (title, subtitle) = if is_board {
        let t = if view.board_only {
            "Keys · Session Board".to_string()
        } else {
            "Keys · Session Board (Alt+Space)".to_string()
        };
        (t, "Press key to run · K Full map · Esc close")
    } else {
        let pin_badge = if view.leader_pinned { " [pinned]" } else { "" };
        let filter_tag = group_filter
            .map(|g| format!(" · group {g}"))
            .unwrap_or_default();
        (
            format!("Keys · Leader (Alt+Space){pin_badge}{filter_tag}"),
            "Tab Group · 0 All · K Full map · q Quit",
        )
    };

    let probe_rect = Rect::new(0, 0, 56, 40);
    let mut probe_hits = Vec::new();
    let probe_lines = if is_board {
        build_board_leader_lines(view, is_ltree, th, probe_rect, &mut probe_hits)
    } else {
        build_chat_leader_lines(replica, view, th, group_filter, probe_rect, true, &mut probe_hits)
    };
    let max_content_w = probe_lines
        .iter()
        .map(|l| line_plain_text(l).width())
        .max()
        .unwrap_or(0)
        .max(subtitle.width())
        .max(title.width().saturating_add(4));
    let max_avail_w = area.width.saturating_sub(2).max(1);
    let modal_w = (max_content_w as u16)
        .saturating_add(4)
        .clamp(48, 60)
        .min(max_avail_w);
    let max_avail_h = area.height.saturating_sub(2).max(1);
    let desired_h = (probe_lines.len() as u16).saturating_add(5).max(8);
    let modal_h = desired_h.min(max_avail_h).min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(modal_w) / 2,
        y: area.y + area.height.saturating_sub(modal_h) / 2,
        width: modal_w,
        height: modal_h,
    };
    hit_map.leader_modal_rect = Some(modal);
    hit_map.leader_hitboxes.clear();

    let inner = render_rounded_modal_frame(frame, modal, &title, th, true);
    if inner.height < 4 || inner.width < 8 {
        return;
    }
    let sub_rect = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            trunc_to_width(subtitle, inner.width as usize),
            th.modal_muted_style(),
        )))
        .style(th.modal_style()),
        sub_rect,
    );
    render_modal_divider(frame, modal, modal.y + 2, th);
    let body_rect = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: inner.height.saturating_sub(2),
    };
    let mut hits = Vec::new();
    let lines = if is_board {
        build_board_leader_lines(view, is_ltree, th, body_rect, &mut hits)
    } else {
        build_chat_leader_lines(replica, view, th, group_filter, body_rect, true, &mut hits)
    };
    hit_map.leader_hitboxes = hits;
    frame.render_widget(Paragraph::new(lines).style(th.modal_style()), body_rect);
}
