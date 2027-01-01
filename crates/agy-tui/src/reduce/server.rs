use std::collections::BTreeSet;

use agy_protocol::session::{SessionDetailEnvelope, SessionId, SessionPhase, SessionSummaryLite};
use agy_protocol::wire::{
    BootstrapResponse, BrowseFoldersResponse, FolderCandidateDto, HubEnvelope, HubPayload,
    PatchTriageRequest,
};

use crate::app::{App, HubCommand};
use crate::state::modal::{AppModal, TriageEditorField, TriageEditorState};
use crate::state::replica::ReplicaEffect;
use crate::state::view::FocusPane;
use crate::widgets::word_edit::TextEditor;

fn prune_collapsed_elicitations(app: &mut App) {
    app.view.collapsed_elicitations.retain(|id, _| {
        app.replica
            .pending_elicitations
            .iter()
            .any(|e| &e.request_id == id)
    });
}

fn first_uncollapsed_elicitation(
    app: &App,
) -> Option<agy_protocol::session::ElicitationRequest> {
    app.replica
        .pending_elicitations
        .iter()
        .find(|e| !app.view.collapsed_elicitations.contains_key(&e.request_id))
        .cloned()
}

pub(crate) fn dismiss_stale_elicitation(app: &mut App, request_id: &str) {
    app.replica
        .pending_elicitations
        .retain(|e| e.request_id != request_id);
    app.view.collapsed_elicitations.remove(request_id);
    prune_collapsed_elicitations(app);
    if matches!(
        &app.modal,
        AppModal::Elicitation {
            request_id: cur_id,
            ..
        } if cur_id == request_id
    ) {
        if let Some(next_elic) = first_uncollapsed_elicitation(app) {
            crate::reduce::action::open_elicitation_modal(app, &next_elic);
        } else {
            app.modal = AppModal::None;
        }
    }
}

pub(crate) fn select_viewed_session(app: &mut App,
    session_id: &SessionId,
    now_ms: u64,
) -> Vec<HubCommand> {
    if let Some(pos) = app
        .sidebar_sessions(now_ms)
        .iter()
        .position(|s| &s.id == session_id)
    {
        app.view.left_cursor_idx = pos;
    }
    // R3: Switching viewed session NEVER deletes blank sessions (`!touched && message_count == 0`).
    app.view.clear_drag_and_tooltip();
    app.view.switch_session_draft(Some(session_id));
    app.view.scroll_offset_from_bottom = 0;
    app.view.margin_scroll = 0;
    app.view.history_scroll = 0;
    app.view.history_cursor_idx = 0;
    app.view.history_pinned_msg_id = None;
    app.view.btw_scroll = 0;
    app.replica.begin_hydration(session_id.clone());
    vec![HubCommand::LoadSessionDetail(session_id.clone())]
}

pub(crate) fn clamp_board_cursor(app: &mut App, now_ms: u64) {
    let mut hier = crate::queries::sessions::build_board_hierarchy(&app.replica, &app.view, now_ms);
    if app.view.board_show_parked
        && hier.parked_count == 0
        && app.view.board_filter_editor.text.trim().is_empty()
    {
        app.view.board_show_parked = false;
        hier = crate::queries::sessions::build_board_hierarchy(&app.replica, &app.view, now_ms);
        let next = app
            .view
            .board_prev_active_cursor_id
            .take()
            .filter(|id| hier.visible_ids.contains(id))
            .or_else(|| {
                crate::queries::sessions::initial_board_focus_id(&app.replica, &app.view, &hier)
            });
        if app.view.board_cursor_id != next {
            app.view.board_cursor_id = next;
            app.view.board_margin_scroll = 0;
        }
        return;
    }
    let valid = app
        .view
        .board_cursor_id
        .as_ref()
        .is_some_and(|id| hier.visible_ids.contains(id));
    if valid {
        return;
    }
    let next = hier
        .visible_ids
        .first()
        .cloned()
        .or_else(|| {
            if app.view.board_show_parked {
                None
            } else {
                app.view.viewed_session_id().cloned().filter(|id| {
                    app.replica
                        .sessions
                        .get(id)
                        .is_some_and(|s| s.lifecycle.is_active())
                })
            }
        });
    if app.view.board_cursor_id != next {
        app.view.board_cursor_id = next;
        app.view.board_margin_scroll = 0;
    }
}

pub(crate) fn apply_bootstrap(app: &mut App, boot: BootstrapResponse) -> Vec<HubCommand> {
    let remote_home = boot.host_home_dir.clone();
    let prev_epoch = app.replica.hub_epoch;
    app.replica.apply_bootstrap(boot);
    if app.replica.hub_epoch != prev_epoch {
        app.view.last_applied_focus_seq = 0;
        app.view.collapsed_elicitations.clear();
    }
    app.view.switcher.is_remote = app.view.is_remote;
    if app.view.is_remote {
        if let Some(home) = remote_home
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            app.view.home_dir = Some(std::path::PathBuf::from(home));
            if app.view.default_cwd.is_empty() {
                app.view.default_cwd = home.to_string();
            }
        }
        app.view.ui_config.auto_compact.enabled = app.replica.runtime_config.auto_compact_enabled;
        app.view.ui_config.model_effort.hidden_providers =
            app.replica.runtime_config.hidden_providers.clone();
    }
    app.view
        .session_drafts
        .retain(|id, _| app.replica.sessions.contains_key(id));
    app.view
        .attachment_drafts
        .retain(|id, _| app.replica.sessions.contains_key(id));
    app.view
        .attachment_pool_drafts
        .retain(|id, _| app.replica.sessions.contains_key(id));
    app.view
        .btw_drafts
        .retain(|id, _| app.replica.sessions.contains_key(id));
    app.view
        .home_guard_approved_sessions
        .retain(|id| app.replica.sessions.contains_key(id));
    for (k, v) in &app.replica.saved_model_efforts {
        app.view.model_efforts.entry(k.clone()).or_insert(*v);
    }
    for m in &app.replica.models {
        if let Some(def) = m.default_effort {
            app.view
                .model_efforts
                .entry(m.canonical_key())
                .or_insert(def);
        }
    }
    let ordered = crate::queries::sessions::triage_ordered_active_ids(&app.replica, &app.view);
    app.view
        .frozen_slots
        .force_refresh(&app.replica.sessions, ordered);
    crate::reduce::action::clamp_left_cursor(app, 0);

    if !app.view.is_draft() {
        let keep_viewed = app
            .view
            .viewed_session_id()
            .filter(|id| {
                app.replica
                    .sessions
                    .get(*id)
                    .is_some_and(|s| s.lifecycle.is_active())
            })
            .cloned();
        let next_viewed = keep_viewed.or_else(|| {
            app.replica
                .active_sessions_sorted()
                .first()
                .map(|s| s.id.clone())
        });
        let changed_viewed = app.view.viewed_session_id() != next_viewed.as_ref();
        app.view.switch_session_draft(next_viewed.as_ref());
        if next_viewed.is_none() && !app.view.board_only {
            let draft = crate::reduce::action::build_draft_session(
                app,
                app.view.default_cwd.clone(),
                None,
            );
            app.view.open_draft_chat(draft, false);
        } else if changed_viewed && next_viewed.is_none() {
            app.view.scroll_offset_from_bottom = 0;
            app.view.margin_scroll = 0;
            app.view.history_scroll = 0;
            app.view.history_cursor_idx = 0;
            app.view.history_pinned_msg_id = None;
            app.view.btw_scroll = 0;
        }
    }

    if app.modal.is_switcher() {
        let all = app.replica.all_sessions_sorted();
        app.view.switcher.force_refresh(&all);
    }
    match &mut app.modal {
        AppModal::ConfirmDelete { targets } => {
            targets.retain(|(id, _, _)| app.replica.sessions.contains_key(id));
            for (id, title, rev) in targets.iter_mut() {
                if let Some(fresh) = app.replica.sessions.get(id) {
                    *title = fresh.title.clone();
                    *rev = fresh.rev;
                }
            }
            if targets.is_empty() {
                app.modal = AppModal::None;
            }
        }
        AppModal::Rename { session_id, .. } => {
            if !app.replica.sessions.contains_key(session_id) {
                app.modal = AppModal::None;
            }
        }
        AppModal::TriageEditor(state) => {
            if let Some(fresh) = app
                .replica
                .sessions
                .get(&state.session_id)
                .filter(|s| s.lifecycle.is_active())
            {
                let fresh_rev = fresh.triage.rev;
                let target_sid = state.session_id.clone();
                let kept_waiting: BTreeSet<SessionId> = state
                    .waiting_on
                    .iter()
                    .filter(|id| {
                        app.replica
                            .sessions
                            .get(*id)
                            .is_some_and(|s| s.lifecycle.is_active())
                    })
                    .cloned()
                    .collect();
                let candidates = app
                    .replica
                    .sessions
                    .values()
                    .filter(|s| {
                        s.id != target_sid
                            && (kept_waiting.contains(&s.id)
                                || (s.lifecycle.is_active()
                                    && !matches!(
                                        s.phase,
                                        SessionPhase::Failed | SessionPhase::Aborted
                                    )))
                    })
                    .map(|s| (s.id.clone(), s.title.clone()))
                    .collect::<Vec<_>>();
                if let AppModal::TriageEditor(ref mut st) = app.modal {
                    st.expected_triage_rev = fresh_rev;
                    st.waiting_on = kept_waiting;
                    st.candidate_sessions = candidates;
                    if st.candidate_sessions.is_empty() {
                        st.waiting_cursor_idx = 0;
                    } else if st.waiting_cursor_idx >= st.candidate_sessions.len() {
                        st.waiting_cursor_idx = st.candidate_sessions.len() - 1;
                    }
                }
            } else {
                app.modal = AppModal::None;
            }
        }
        AppModal::Elicitation { request_id, .. } => {
            let still_pending = app
                .replica
                .pending_elicitations
                .iter()
                .any(|e| &e.request_id == request_id);
            if !still_pending {
                if let Some(next_elic) = first_uncollapsed_elicitation(app) {
                    crate::reduce::action::open_elicitation_modal(app, &next_elic);
                } else {
                    app.modal = AppModal::None;
                }
            }
        }
        AppModal::Usage(us) => {
            us.refresh_started_at_ms = None;
            let len = crate::reduce::action::usage_navigable_row_count(&app.replica, &app.view);
            us.cursor_idx = us.cursor_idx.min(len.saturating_sub(1));
        }
        _ => {}
    }
    prune_collapsed_elicitations(app);
    if let Some(first_elic) = first_uncollapsed_elicitation(app)
        && !app.modal.is_open()
    {
        crate::reduce::action::open_elicitation_modal(app, &first_elic);
    }
    if app.modal.is_open() {
        app.view.cancel_divider_drag();
    }

    if !app.view.board_only
        && let Some(vid) = app.view.viewed_session_id().cloned()
    {
        app.replica.begin_hydration(vid.clone());
        vec![HubCommand::LoadSessionDetail(vid)]
    } else {
        Vec::new()
    }
}

pub(crate) fn chat_is_hidden_by_overlay(view: &crate::state::view::ClientViewState) -> bool {
    view.fullscreen_board || view.fullscreen_btw || view.board_only
}

pub(crate) fn maybe_append_revealed_mark_read(
    app: &App,
    was_hidden: bool,
    cmds: &mut Vec<HubCommand>,
) {
    if !was_hidden || chat_is_hidden_by_overlay(&app.view) {
        return;
    }
    if cmds
        .iter()
        .any(|c| matches!(c, HubCommand::LoadSessionDetail(_) | HubCommand::MarkRead { .. }))
    {
        return;
    }
    if let Some(cmd) = mark_viewed_session_read_if_visible(app) {
        cmds.push(cmd);
    }
}

pub(crate) fn mark_viewed_session_read_if_visible(app: &App) -> Option<HubCommand> {
    if chat_is_hidden_by_overlay(&app.view) || app.view.is_draft() {
        return None;
    }
    let sid = app.view.viewed_session_id()?;
    if app.replica.is_hydrating(sid) {
        return None;
    }
    let detail = app.replica.active_detail.as_ref()?;
    if &detail.summary.id != sid {
        return None;
    }
    if app.replica.hub_epoch != 0 && detail.hub_epoch != app.replica.hub_epoch {
        return None;
    }
    let s = app.replica.sessions.get(sid)?;
    if s.lifecycle.is_archived() {
        return None;
    }
    if !s.unread_done && s.last_completed_turn_seq <= s.last_read_seq {
        return None;
    }
    let up_to_seq = s
        .last_completed_turn_seq
        .max(detail.snapshot_seq)
        .max(app.replica.last_seq);
    Some(HubCommand::MarkRead {
        session_id: sid.clone(),
        up_to_seq,
    })
}

pub(crate) fn apply_session_detail(app: &mut App,
    detail: SessionDetailEnvelope,
    now_ms: u64,
) -> Vec<HubCommand> {
    if app.view.is_draft() {
        return Vec::new();
    }
    let switched = app.view.viewed_session_id() != Some(&detail.summary.id);
    let summary_clone = detail.summary.clone();
    if !app.replica.finish_hydration(detail, now_ms) {
        return Vec::new();
    }
    app.view.switch_session_draft(Some(&summary_clone.id));
    if switched {
        app.view.scroll_offset_from_bottom = 0;
        app.view.margin_scroll = 0;
        app.view.history_scroll = 0;
        app.view.history_cursor_idx = 0;
        app.view.history_pinned_msg_id = None;
        app.view.btw_scroll = 0;
    }
    crate::reduce::action::sync_frozen_slots(app, now_ms);
    mark_viewed_session_read_if_visible(app).into_iter().collect()
}

pub(crate) fn apply_envelope(app: &mut App, env: HubEnvelope, now_ms: u64) -> Vec<HubCommand> {
    let was_hidden = chat_is_hidden_by_overlay(&app.view);
    let env_epoch = env.hub_epoch;
    let env_seq = env.seq;
    let prev_epoch = app.replica.hub_epoch;
    let prev_seq = app.replica.last_seq;
    let is_quota_updated = matches!(&env.payload, HubPayload::QuotaUpdated { .. });
    let is_config_updated = matches!(&env.payload, HubPayload::ConfigUpdated { .. });
    let is_web_chats_updated = matches!(&env.payload, HubPayload::WebChatsUpdated { .. });
    let envelope_accepted = prev_epoch == 0 || (env_epoch == prev_epoch && env_seq > prev_seq);
    let upsert_prev = match &env.payload {
        HubPayload::SessionUpsert { session } => {
            let prev = app.replica.sessions.get(&session.id);
            Some((
                session.id.clone(),
                prev.is_some_and(|s| s.unread_done),
                prev.map(|s| s.last_completed_turn_seq).unwrap_or(0),
            ))
        }
        _ => None,
    };
    let removed_cwd_hint = match &env.payload {
        HubPayload::SessionRemoved { session_id } => app
            .replica
            .sessions
            .get(&SessionId::from(session_id.as_str()))
            .map(|s| s.cwd.clone()),
        _ => None,
    };
    let effect = app.replica.apply_envelope(env, now_ms);
    let mut cmds = Vec::new();
    if envelope_accepted
        && is_quota_updated
        && let AppModal::Usage(us) = &mut app.modal
    {
        us.refresh_started_at_ms = None;
        let len = crate::reduce::action::usage_navigable_row_count(&app.replica, &app.view);
        us.cursor_idx = us.cursor_idx.min(len.saturating_sub(1));
    }
    if envelope_accepted && is_web_chats_updated {
        app.view.web_chats_loading = false;
    }
    if envelope_accepted && is_config_updated {
        app.view.ui_config.auto_compact.enabled = app.replica.runtime_config.auto_compact_enabled;
        app.view.ui_config.model_effort.hidden_providers =
            app.replica.runtime_config.hidden_providers.clone();
        cmds.push(HubCommand::FetchUiConfig);
    }

    match effect {
        ReplicaEffect::ResyncBootstrap => {
            return vec![HubCommand::RequestBootstrap];
        }
        ReplicaEffect::SessionRemoved(removed_id) => {
            app.view.remove_session_drafts(&removed_id);
            for batch in &mut app.view.board_close_undo {
                batch.retain(|id| id != &removed_id);
            }
            app.view.board_close_undo.retain(|batch| !batch.is_empty());
            if app.view.board_visual.anchor_key() == Some(removed_id.as_str()) {
                app.view.board_visual.clear();
            }
            if !app
                .replica
                .sessions
                .values()
                .any(|s| agy_protocol::triage::derive_board_column(s).is_some())
            {
                app.view.board_margin_scroll = 0;
            }
            if let AppModal::ConfirmDelete { ref mut targets } = app.modal {
                targets.retain(|(id, _, _)| id != &removed_id);
                if targets.is_empty() {
                    app.modal = AppModal::None;
                }
            }
            if let AppModal::Rename { ref session_id, .. } = app.modal
                && session_id == &removed_id
            {
                app.modal = AppModal::None;
            }
            if let AppModal::TriageEditor(ref mut state) = app.modal {
                if state.session_id == removed_id {
                    app.modal = AppModal::None;
                } else {
                    state.waiting_on.remove(&removed_id);
                    state.candidate_sessions.retain(|(cid, _)| cid != &removed_id);
                    if state.candidate_sessions.is_empty() {
                        state.waiting_cursor_idx = 0;
                    } else if state.waiting_cursor_idx >= state.candidate_sessions.len() {
                        state.waiting_cursor_idx = state.candidate_sessions.len() - 1;
                    }
                }
            }
            if app.view.viewed_session_id() == Some(&removed_id) {
                let removed_cwd = removed_cwd_hint
                    .or_else(|| {
                        app.replica
                            .active_detail
                            .as_ref()
                            .filter(|d| d.summary.id == removed_id)
                            .map(|d| d.summary.cwd.clone())
                    })
                    .unwrap_or_else(|| app.view.default_cwd.clone());
                app.replica.cancel_hydration_if(&removed_id);
                app.view.viewed_chat = crate::state::view::ViewedChat::None;
                app.view.composer_editor.clear();
                app.view.btw_editor.clear();
                app.view.reset_composer_attachments();
                app.view.scroll_offset_from_bottom = 0;
                app.view.margin_scroll = 0;
                app.view.history_scroll = 0;
                app.view.history_cursor_idx = 0;
                app.view.history_pinned_msg_id = None;
                app.view.btw_scroll = 0;
                let next = app
                    .replica
                    .active_sessions_sorted()
                    .first()
                    .map(|s| s.id.clone());
                if let Some(nid) = next {
                    cmds.extend(select_viewed_session(app, &nid, now_ms));
                } else {
                    app.replica.active_detail = None;
                    app.replica.live_thinking_msg_id = None;
                    if !app.view.board_only {
                        let draft =
                            crate::reduce::action::build_draft_session(app, removed_cwd, None);
                        app.view.open_draft_chat(draft, false);
                    } else {
                        app.view.switch_session_draft(None);
                    }
                }
            }
        }
        ReplicaEffect::ElicitationChanged => {
            prune_collapsed_elicitations(app);
            if app.replica.pending_elicitations.is_empty() {
                if matches!(app.modal, AppModal::Elicitation { .. }) {
                    app.modal = AppModal::None;
                }
            } else {
                let should_open = match &app.modal {
                    AppModal::None => true,
                    AppModal::Elicitation { request_id, .. } => !app
                        .replica
                        .pending_elicitations
                        .iter()
                        .any(|r| &r.request_id == request_id),
                    _ => false,
                };
                if should_open {
                    if let Some(first) = first_uncollapsed_elicitation(app) {
                        crate::reduce::action::open_elicitation_modal(app, &first);
                    } else if matches!(app.modal, AppModal::Elicitation { .. }) {
                        app.modal = AppModal::None;
                    }
                }
            }
        }
        ReplicaEffect::FocusSession {
            session_id,
            origin_client_id,
            focus_seq,
            focus_composer,
        } => {
            let is_active = app
                .replica
                .sessions
                .get(&session_id)
                .is_some_and(|s| s.lifecycle.is_active());
            if !app.view.board_only
                && origin_client_id != app.view.client_id
                && focus_seq > app.view.last_applied_focus_seq
                && is_active
            {
                app.view.last_applied_focus_seq = focus_seq;
                app.view.board_cursor_id = Some(session_id.clone());
                let detail_matches = app
                    .replica
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.summary.id == session_id);
                if app.view.viewed_session_id() != Some(&session_id) || !detail_matches {
                    cmds.extend(select_viewed_session(app, &session_id, now_ms));
                }
                if focus_composer {
                    crate::reduce::action::collapse_elicitation_modal(app);
                    crate::input::board::close_fullscreen_board(app);
                    app.view.fullscreen_btw = false;
                    app.modal = AppModal::None;
                    app.set_focus(FocusPane::CenterComposer);
                }
            }
        }
        ReplicaEffect::None | ReplicaEffect::ToastUpdated | ReplicaEffect::DialogChanged => {}
    }

    if let Some(pid) = app.view.pending_unarchive_id.as_ref()
        && app
            .replica
            .sessions
            .get(pid)
            .is_some_and(|s| s.lifecycle.is_active())
    {
        app.view.pending_unarchive_id = None;
    }
    if matches!(app.view.viewed_chat, crate::state::view::ViewedChat::None)
        && !app.view.board_only
        && let Some(first) = app.replica.active_sessions_sorted().first()
    {
        let fid = first.id.clone();
        cmds.extend(select_viewed_session(app, &fid, now_ms));
    } else if let Some(ref vid) = app.view.viewed_session_id().cloned() {
        if let Some(s) = app.replica.sessions.get(vid)
            && s.lifecycle.is_archived()
            && app.view.pending_unarchive_id.as_ref() != Some(vid)
        {
            let archived_title = s.title.clone();
            let archived_cwd = s.cwd.clone();
            app.replica.cancel_hydration_if(vid);
            let next = app
                .replica
                .active_sessions_sorted()
                .first()
                .map(|n| n.id.clone());
            if let Some(nid) = next {
                cmds.extend(select_viewed_session(app, &nid, now_ms));
            } else {
                app.view.scroll_offset_from_bottom = 0;
                app.view.margin_scroll = 0;
                app.view.history_scroll = 0;
                app.view.history_cursor_idx = 0;
                app.view.history_pinned_msg_id = None;
                app.view.btw_scroll = 0;
                app.replica.active_detail = None;
                app.replica.live_thinking_msg_id = None;
                if !app.view.board_only {
                    let draft =
                        crate::reduce::action::build_draft_session(app, archived_cwd, None);
                    app.view.open_draft_chat(draft, false);
                } else {
                    app.view.switch_session_draft(None);
                }
            }
            app.view.status_banner = Some(format!(
                "Viewed session \"{archived_title}\" was closed."
            ));
        } else if !app.view.board_only
            && app
                .replica
                .active_detail
                .as_ref()
                .is_none_or(|d| &d.summary.id != vid)
            && !app.replica.is_hydrating(vid)
        {
            app.replica.begin_hydration(vid.clone());
            cmds.push(HubCommand::LoadSessionDetail(vid.clone()));
        }
    }

    if let Some((upsert_sid, prev_unread, prev_completed)) = upsert_prev
        && (prev_epoch == 0 || (env_epoch == prev_epoch && env_seq > prev_seq))
        && !chat_is_hidden_by_overlay(&app.view)
        && app.view.viewed_session_id() == Some(&upsert_sid)
        && !app.replica.is_hydrating(&upsert_sid)
        && app
            .replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.summary.id == upsert_sid && d.hub_epoch == env_epoch)
        && let Some(s) = app.replica.sessions.get(&upsert_sid)
        && !s.lifecycle.is_archived()
    {
        let became_unread = s.unread_done && !prev_unread;
        let advanced_turn = s.last_completed_turn_seq > prev_completed.max(s.last_read_seq);
        if became_unread || advanced_turn {
            let up_to_seq = s.last_completed_turn_seq.max(env_seq);
            cmds.push(HubCommand::MarkRead {
                session_id: upsert_sid,
                up_to_seq,
            });
        }
    }
    maybe_append_revealed_mark_read(app, was_hidden, &mut cmds);

    if let AppModal::TriageEditor(ref mut state) = app.modal {
        if app
            .replica
            .sessions
            .get(&state.session_id)
            .is_none_or(|s| !s.lifecycle.is_active())
        {
            app.modal = AppModal::None;
        } else {
            state.candidate_sessions.retain(|(cid, _)| {
                app.replica
                    .sessions
                    .get(cid)
                    .is_some_and(|s| s.lifecycle.is_active())
            });
            state.waiting_on.retain(|cid| {
                app.replica
                    .sessions
                    .get(cid)
                    .is_some_and(|s| s.lifecycle.is_active())
            });
            if state.candidate_sessions.is_empty() {
                state.waiting_cursor_idx = 0;
            } else if state.waiting_cursor_idx >= state.candidate_sessions.len() {
                state.waiting_cursor_idx = state.candidate_sessions.len() - 1;
            }
        }
    }

    crate::reduce::action::sync_frozen_slots(app, now_ms);
    let prev_board_cursor = app.view.board_cursor_id.clone();
    clamp_board_cursor(app, now_ms);
    if app.view.fullscreen_board
        && app.view.board_cursor_id != prev_board_cursor
        && let Some(mcmd) = crate::input::board::maybe_load_cursor_margin(app)
    {
        cmds.push(mcmd);
    }
    if app.modal.is_switcher() {
        let all = app.replica.all_sessions_sorted();
        app.view.switcher.ingest_live_sessions(all, now_ms);
    }
    if let AppModal::Usage(ref mut us) = app.modal {
        let len = crate::reduce::action::usage_navigable_row_count(&app.replica, &app.view);
        us.cursor_idx = us.cursor_idx.min(len.saturating_sub(1));
    }
    if app.modal.is_open() {
        app.view.cancel_divider_drag();
        app.view.drag_selection.active = false;
    }
    app.view.sync_status_banner_timer(now_ms);
    cmds
}

pub(crate) fn apply_folders_result_for_query(
    app: &mut App,
    query: Option<&str>,
    candidates: Vec<FolderCandidateDto>,
) {
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        let is_empty_query = query.is_none_or(|q| q.trim().is_empty());
        if is_empty_query || fp.candidates.is_empty() {
            fp.candidates = candidates;
            fp.filtered =
                crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
        } else {
            fp.filtered = candidates;
        }
        if fp.filtered.is_empty() {
            fp.selected_idx = 0;
        } else if fp.selected_idx >= fp.filtered.len() {
            fp.selected_idx = fp.filtered.len() - 1;
        }
    }
}

pub(crate) fn apply_browse_folders_result(
    app: &mut App,
    seq: u64,
    preview_only: bool,
    res: Result<BrowseFoldersResponse, String>,
) -> Vec<HubCommand> {
    if preview_only {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        if seq < fp.preview_seq {
            return Vec::new();
        }
        if let Ok(resp) = res
            && let Some(pv) = resp.preview
        {
            let show_hidden = fp.show_hidden;
            fp.preview_cache
                .insert((pv.path.clone(), show_hidden), pv.clone());
            if seq == fp.preview_seq {
                fp.active_preview = Some(pv);
            }
        }
        return Vec::new();
    }

    let (need_preview_target, show_hidden) = {
        let AppModal::FolderPicker(ref mut fp) = app.modal else {
            return Vec::new();
        };
        if seq < fp.browse_seq {
            return Vec::new();
        }
        fp.browse_loading = false;
        let resp = match res {
            Ok(r) => r,
            Err(err) => {
                fp.browse_readable = false;
                fp.browse_error = Some(err);
                return Vec::new();
            }
        };
        let show_hidden = fp.show_hidden;
        fp.browse_dir = resp.current_dir.clone();
        fp.browse_display_path = resp.display_path.clone();
        fp.parent_dir = resp.parent_dir.clone();
        fp.browse_readable = resp.readable;
        fp.browse_error = resp.error.clone();
        fp.browse_truncated = resp.truncated;
        fp.parent_entries = resp.parent_entries.clone();
        fp.browse_entries = resp.entries.clone();
        fp.browse_cache
            .insert((resp.current_dir.clone(), show_hidden), resp.clone());
        if let Some(ref pv) = resp.preview {
            fp.preview_cache
                .insert((pv.path.clone(), show_hidden), pv.clone());
        }

        let desired_name = fp
            .pending_select_name
            .take()
            .or_else(|| fp.cursor_memory.get(&fp.browse_dir).cloned());
        let (next_sel, target_path, cached_pv) = {
            let visible = crate::input::modals::visible_browse_entries(fp);
            let next_sel = if visible.is_empty() {
                0
            } else if let Some(ref name) = desired_name
                && let Some(idx) = visible.iter().position(|e| e.name == *name)
            {
                idx
            } else {
                fp.browse_selected_idx.min(visible.len() - 1)
            };
            let target_path = visible
                .get(next_sel)
                .map(|e| e.path.clone())
                .unwrap_or_else(|| fp.browse_dir.clone());
            let cached_pv = resp
                .preview
                .filter(|pv| pv.path == target_path)
                .or_else(|| {
                    fp.preview_cache
                        .get(&(target_path.clone(), show_hidden))
                        .cloned()
                });
            (next_sel, target_path, cached_pv)
        };
        fp.browse_selected_idx = next_sel;
        if let Some(pv) = cached_pv {
            fp.active_preview = Some(pv);
            (None, show_hidden)
        } else {
            fp.active_preview = None;
            (Some(target_path), show_hidden)
        }
    };

    let pseq = app.next_folder_browse_seq();
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.preview_seq = pseq;
    }
    if let Some(target_path) = need_preview_target {
        vec![HubCommand::BrowseFolders {
            seq: pseq,
            path: Some(target_path),
            show_hidden,
            preview: None,
            preview_only: true,
        }]
    } else {
        Vec::new()
    }
}

pub(crate) fn on_patch_triage_error(app: &mut App,
    session_id: &SessionId,
    req: &PatchTriageRequest,
    latest: Option<SessionSummaryLite>,
    error_message: String,
    now_ms: u64,
) {
    let saved_focus = app
        .last_triage_editor_focus
        .take()
        .filter(|(id, _, _)| id == session_id)
        .map(|(_, field, cursor)| (field, cursor));
    if let Some(summary) = latest {
        app.replica.update_summary(summary);
        crate::reduce::action::sync_frozen_slots(app, now_ms);
    }
    let is_full_editor_submit =
        req.parked.is_some() && req.cluster.is_some() && req.waiting_on.is_some();
    if is_full_editor_submit
        && !app.modal.is_open()
        && let Some(summary) = app
            .replica
            .sessions
            .get(session_id)
            .filter(|s| s.lifecycle.is_active())
            .cloned()
    {
        let draft_waiting = req
            .waiting_on
            .clone()
            .unwrap_or_else(|| summary.triage.waiting_on.clone());
        let candidates = crate::queries::sessions::triage_editor_candidates(&app.replica, session_id, &draft_waiting);
        let cluster_text = match &req.cluster {
            Some(Some(c)) => c.clone(),
            Some(None) => String::new(),
            None => summary.triage.cluster.clone().unwrap_or_default(),
        };
        let (active_field, raw_cursor) =
            saved_focus.unwrap_or((TriageEditorField::Parked, 0));
        let waiting_cursor_idx = if candidates.is_empty() {
            0
        } else {
            raw_cursor.min(candidates.len() - 1)
        };
        app.view.cancel_divider_drag();
        crate::reduce::action::collapse_elicitation_modal(app);
        app.modal = AppModal::TriageEditor(TriageEditorState {
            session_id: session_id.clone(),
            expected_triage_rev: summary.triage.rev,
            parked: req.parked.unwrap_or_else(|| summary.lifecycle.is_parked()),
            cluster_editor: TextEditor::with_text(cluster_text),
            waiting_on: draft_waiting,
            candidate_sessions: candidates,
            waiting_cursor_idx,
            active_field,
            error_notice: Some(error_message),
        });
        return;
    }
    app.view.status_banner = Some(format!("Error: {error_message}"));
}
