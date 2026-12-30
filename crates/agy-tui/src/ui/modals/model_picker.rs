use std::collections::{BTreeMap, BTreeSet};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::markdown::pad_line_full_width;
use crate::queries::catalog::{
    is_model_effectively_hidden, is_model_explicitly_hidden, is_model_provider_hidden,
    is_provider_hidden, preview_effort_opt, visible_models, visible_providers,
};
use crate::queries::sessions::active_summary;
use crate::state::modal::{AppModal, ModelPickerState};
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, PickerRow, UiHitMap};
use crate::theme::{ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::quota_hud_line;
use crate::ui::{
    format_quota_clock, render_modal_divider, render_rounded_modal_frame, truncate_chars,
};
use crate::widgets::picker_state::{PickerConfigTab, clean_model_name};

use super::scroll_window_with_headers;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_model_picker_modal(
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
        let draft_model_entry = active_summary_ref
            .is_none()
            .then(|| view.draft())
            .flatten()
            .and_then(|d| {
                crate::reduce::action::find_draft_model(&replica.models, d.model_id.as_deref())
            });
        let active_model_id = active_summary_ref
            .map(|s| s.model_id.as_str())
            .or_else(|| draft_model_entry.map(|m| m.id.as_str()))
            .unwrap_or("");
        let active_provider_slug = active_summary_ref
            .map(|s| s.effective_provider_slug())
            .or_else(|| draft_model_entry.map(|m| m.provider_slug()))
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
