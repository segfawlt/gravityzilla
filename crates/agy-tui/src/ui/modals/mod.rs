mod dialogs;
mod folder_picker;
mod leader;
mod model_picker;
mod switcher;
mod triage_editor;
mod usage;

pub use leader::render_far_right_leader_rail;

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, UiHitMap};
use crate::theme::ThemeStyles;

use dialogs::{
    render_attachment_preview_modal, render_confirm_delete_modal, render_home_dir_guard_modal,
    render_inbox_overlay, render_keymap_help_modal, render_new_chat_modal, render_rename_modal,
    render_saved_acp_sessions_modal, render_topics_modal, render_trash_sessions_modal,
    render_used_modal,
};
use folder_picker::render_folder_picker_modal;
use leader::render_leader_overlay;
use model_picker::render_model_picker_modal;
use switcher::render_switcher_modal;
use triage_editor::render_triage_editor_modal;
use usage::render_usage_modal;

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
        AppModal::ToastInbox {
            selected_idx,
            action_idx,
        } => render_inbox_overlay(frame, area, replica, *selected_idx, *action_idx, th),
        AppModal::KeymapHelp => render_keymap_help_modal(frame, area, view, th),
        AppModal::Elicitation { .. } => {
            if view.fullscreen_board || view.fullscreen_btw {
                crate::ui::question_dock::render_question_dock_overlay(
                    frame, area, replica, view, modal, th, hit_map,
                );
            }
        }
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
        AppModal::TrashSessions {
            entries,
            cursor_idx,
            confirm_empty,
        } => render_trash_sessions_modal(
            frame,
            area,
            entries,
            *cursor_idx,
            *confirm_empty,
            now_ms,
            th,
        ),
        AppModal::HomeDirGuard { selected_idx } => {
            render_home_dir_guard_modal(frame, area, *selected_idx, th, hit_map)
        }
        AppModal::NewChat { selected_idx } => {
            render_new_chat_modal(frame, area, replica, view, *selected_idx, th, hit_map)
        }
        AppModal::Usage(us) => {
            render_usage_modal(frame, area, replica, view, us, th, now_ms, hit_map)
        }
    }
}

pub(super) fn scroll_window_with_headers(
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use crate::state::modal::{TriageEditorField, TriageEditorState};
    use crate::state::view::TriageEditorHit;
    use crate::widgets::word_edit::TextEditor;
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
            triage_editor::render_triage_editor_modal(f, f.area(), &replica, &te, &th, &mut hit_map);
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
