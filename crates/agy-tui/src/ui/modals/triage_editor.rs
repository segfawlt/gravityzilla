use agy_protocol::session::SessionPhase;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::markdown::{pad_line_full_width, strip_ansi_clean};
use crate::state::modal::{TriageEditorField, TriageEditorState};
use crate::state::replica::ReplicaStore;
use crate::state::view::{TriageEditorHit, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::{
    centered_rect, render_rounded_modal_frame,
    slice_visible_window, trunc_to_width, truncate_chars,
};
use crate::widgets::details_parser::strip_ansi_and_controls;
use crate::widgets::word_edit::clamp_char_boundary;

pub(super) fn render_triage_editor_modal(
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
