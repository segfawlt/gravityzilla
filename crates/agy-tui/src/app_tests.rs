use std::collections::BTreeMap;

use agy_protocol::session::{
    ElicitFieldKind, PermissionMode, SessionPhase,
};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{HubEnvelope, PatchTriageRequest};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::commands::SlashCommand;
use crate::state::modal::{AppModal, TriageEditorField};
use crate::state::view::{FocusPane, RightDockMode};

use super::*;
use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::session::{
    BtwTab, ChatMessage, DialogRequest, GitSummary, LifecycleState, MarginPreview,
    MarginSummary, MessageRole, QuotaSnapshot,
};
use std::collections::BTreeSet;
use agy_protocol::triage::TriageMeta;
use agy_protocol::wire::HubPayload;
use crossterm::event::ModifierKeyCode;

fn sample_session(id: &str, slot: u16, title: &str) -> SessionSummaryLite {
    SessionSummaryLite {
        id: SessionId::from(id),
        rev: 7,
        lifecycle: LifecycleState::Active {
            slot_number: Some(slot),
            parked: false,
        },
        title: title.to_string(),
        repo_group: "gravityzilla".to_string(),
        cwd: "/tmp/repo".to_string(),
        parent_id: None,
        phase: SessionPhase::Idle,
        triage: TriageMeta::default(),
        bucket: Some(TriageBucket::Idle),
        started_work_at_ms: None,
        updated_at_ms: 100,
        message_count: 2,
        touched: true,
        model_id: "m1".to_string(),
        model_name: "Model 1".to_string(),
        desired_effort: EffortLevel::High,
        effective_effort: EffortLevel::Medium,
        mode: PermissionMode::Default,
        model_locked_by: None,
        queued_switch: None,
        context_tokens: 100,
        max_context_tokens: 100_000,
        git: GitSummary {
            branch: Some("main".to_string()),
            ..Default::default()
        },
        margin_preview: MarginPreview::default(),
        last_message_preview: None,
        ..Default::default()
    }
}

fn seed_app(sessions: Vec<SessionSummaryLite>) -> App {
    let mut app = App::new("/tmp/repo".to_string());
    let first_id = sessions.first().map(|s| s.id.clone());
    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: sessions.clone(),
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    if let Some(s) = sessions.into_iter().next() {
        let _ = app.apply_session_detail(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 1,
                summary: s,
                messages: Vec::new(),
                btw_tabs: vec![BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name: "M1".into(),
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                    conversation_id: None,
                }],
                active_btw_tab: Some("btw-1".into()),
                full_margin: MarginSummary::default(),
                has_older: false,
                total_messages: 0,
                reverted_prompts: Vec::new(),
                compacted_through_msg_id: None,
            },
            100,
        );
    }
    assert_eq!(app.view.viewed_session_id(), first_id.as_ref());
    app
}

#[test]
fn switching_viewed_session_never_deletes_blank_sessions_and_explicit_close_uses_cas() {
    let mut blank = sample_session("s-blank", 1, "(empty session)");
    blank.message_count = 0;
    blank.touched = false;
    blank.rev = 3;
    let pop = sample_session("s-pop", 2, "Existing");
    let mut app = seed_app(vec![blank.clone(), pop.clone()]);

    // Switch away to s-pop: MUST only load detail, NEVER delete s-blank or call /activate.
    let switch_cmds = app.select_viewed_session(&pop.id, 200);
    assert!(matches!(
        switch_cmds.as_slice(),
        [HubCommand::LoadSessionDetail(id)] if id == &pop.id
    ));
    assert!(app.replica.sessions.contains_key(&blank.id));

    // Switch back to s-blank, then press Alt+X -> CAS DELETE ?expected_rev=3&only_if_empty=true!
    let _ = app.select_viewed_session(&blank.id, 210);
    let close_cmds =
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), 220);
    assert!(matches!(
        close_cmds.as_slice(),
        [HubCommand::DeleteSessionCas {
            session_id,
            expected_rev: Some(3),
            only_if_empty: true,
        }] if session_id == &blank.id
    ));

    // Explicit Alt+X on non-empty session soft-archives; Alt+D opens ConfirmDelete with rev.
    let _ = app.select_viewed_session(&pop.id, 230);
    let archive_cmds =
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), 240);
    assert!(matches!(
        archive_cmds.as_slice(),
        [HubCommand::ArchiveSession(id)] if id == &pop.id
    ));

    let del_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 250);
    assert!(del_cmds.is_empty());
    assert!(matches!(
        app.modal,
        AppModal::ConfirmDelete { ref targets }
        if targets == &vec![(pop.id.clone(), "Existing".to_string(), 7)]
    ));
    let confirmed =
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 260);
    assert!(matches!(
        confirmed.as_slice(),
        [HubCommand::DeleteSessionCas {
            session_id,
            expected_rev: Some(7),
            only_if_empty: false,
        }] if session_id == &pop.id
    ));
}

#[test]
fn btw_submission_emits_btw_action_prompt_and_send_prompt_sets_client_msg_id() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);

    // Composer submit sets unique non-empty client_msg_id.
    app.view.composer_editor.set_text("hello world".to_string());
    let cmds1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);
    app.view.composer_editor.set_text("second msg".to_string());
    let cmds2 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);

    let id1 = match cmds1.as_slice() {
        [HubCommand::SendPrompt { req, .. }] => req.client_msg_id.clone(),
        other => panic!("expected SendPrompt, got {other:?}"),
    };
    let id2 = match cmds2.as_slice() {
        [HubCommand::SendPrompt { req, .. }] => req.client_msg_id.clone(),
        other => panic!("expected SendPrompt, got {other:?}"),
    };
    assert!(!id1.is_empty());
    assert!(!id2.is_empty());
    assert_ne!(id1, id2);

    // /btw <question> slash command emits BtwActionRequest::Prompt.
    app.view.composer_editor.set_text("/btw check auth".to_string());
    let btw_slash = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 110);
    assert!(matches!(
        btw_slash.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, text, attachments },
        }] if session_id == &SessionId::from("s1")
            && tab_id == "btw-1"
            && text == "check auth"
            && attachments.is_empty()
    ));

    // Btw pane Enter emits BtwActionRequest::Prompt.
    app.set_focus(FocusPane::RightDock);
    app.view.right_dock_mode = RightDockMode::Btw;
    app.view.btw_editor.set_text("side note".to_string());
    let btw_pane = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 120);
    assert!(matches!(
        btw_pane.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, text, .. },
        }] if session_id == &SessionId::from("s1")
            && tab_id == "btw-1"
            && text == "side note"
    ));
}

#[test]
fn switching_session_isolates_attachment_drafts_and_empty_caption_enter_sends() {
    let s1 = sample_session("s1", 1, "One");
    let s2 = sample_session("s2", 2, "Two");
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    app.view.queued_attachments.push(AttachmentPayload {
        filename: "shot.png".into(),
        mime_type: "image/png".into(),
        base64_data: "iVBORw0KGgo=".into(),
    });
    let _ = app.select_viewed_session(&s2.id, 100);
    assert!(app.view.queued_attachments.is_empty());
    assert_eq!(app.view.attachment_drafts.get(&s1.id).map(Vec::len), Some(1));

    let _ = app.select_viewed_session(&s1.id, 110);
    assert_eq!(app.view.queued_attachments.len(), 1);
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 120);
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::SendPrompt { session_id, req }]
        if session_id == &s1.id && req.text.is_empty() && req.attachments.len() == 1
    ));
    assert!(app.view.queued_attachments.is_empty());
}

#[test]
fn triage_editor_submits_patch_triage_cas() {
    let s1 = sample_session("s1", 1, "Main");
    let mut s2 = sample_session("s2", 2, "Blocker");
    s2.phase = SessionPhase::Working;
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    app.open_triage_editor(s1.id.clone());
    assert!(matches!(app.modal, AppModal::TriageEditor(_)));

    // Toggle parked on Parked field
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 10);
    // Tab -> Cluster, type "auth"
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20);
    for ch in "auth".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 21);
    }
    // Tab -> WaitingOn, toggle s2
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 30);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 31);
    // Enter -> PatchTriage
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 40);
    assert_eq!(app.modal, AppModal::None);
    match cmds.as_slice() {
        [HubCommand::PatchTriage { session_id, req }] => {
            assert_eq!(session_id, &s1.id);
            assert_eq!(req.expected_triage_rev, 1);
            assert_eq!(req.parked, Some(true));
            assert_eq!(req.cluster, Some(Some("auth".to_string())));
            assert_eq!(req.waiting_on, Some(BTreeSet::from([s2.id.clone()])));
        }
        other => panic!("expected PatchTriage, got {other:?}"),
    }
}

#[test]
fn bare_alt_toggles_leader_and_release_filtered() {
    let mut app = App::new("/tmp".to_string());
    let press_alt = KeyEvent::new_with_kind(
        KeyCode::Modifier(ModifierKeyCode::LeftAlt),
        KeyModifiers::ALT,
        KeyEventKind::Press,
    );
    let release_alt = KeyEvent::new_with_kind(
        KeyCode::Modifier(ModifierKeyCode::LeftAlt),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    let _ = app.handle_key(press_alt, 1_000);
    assert_eq!(app.modal, AppModal::None);
    let _ = app.handle_key(release_alt, 1_200);
    assert!(app.modal.is_leader());

    let release_x =
        KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Release);
    let _ = app.handle_key(release_x, 1_210);
    assert!(app.modal.is_leader());
}

#[test]
fn unread_session_emits_mark_read_when_hydrated() {
    let mut s1 = sample_session("s1", 1, "Unread");
    s1.unread_done = true;
    s1.last_completed_turn_seq = 15;
    s1.last_read_seq = 5;

    let mut app = App::new("/tmp/repo".into());
    app.replica.begin_hydration(s1.id.clone());
    let cmds = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 16,
            summary: s1.clone(),
            messages: vec![ChatMessage {
                id: "m1".into(),
                role: MessageRole::Assistant,
                text: "done".into(),
                thought: None,
                created_at_ms: 100,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        200,
    );
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 16,
        }] if session_id == &s1.id
    ));
}

#[test]
fn model_picker_pin_emits_pin_or_unpin_and_alt_d_denies_dialog() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    app.replica.models = vec![ModelEntry {
        id: "m1".into(),
        name: "Model 1".into(),
        family: "Gemini".into(),
        supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
        ..Default::default()
    }];
    app.open_model_picker();
    let pin_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 10);
    assert!(matches!(
        pin_cmds.as_slice(),
        [HubCommand::PinModel(k)] if k == "antigravity/m1"
    ));
    app.replica.pinned_model_ids.push("antigravity/m1".into());
    let unpin_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 20);
    assert!(matches!(
        unpin_cmds.as_slice(),
        [HubCommand::UnpinModel(k)] if k == "antigravity/m1"
    ));

    app.modal = AppModal::None;
    app.replica.pending_dialogs.push(DialogRequest {
        request_id: "dlg1".into(),
        session_id: "s1".into(),
        toast_id: "t1".into(),
        title: "Allow?".into(),
        prompt: "Run?".into(),
        options: vec!["Allow".into(), "Deny".into()],
        created_at_ms: 1,
    });
    let del = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 30);
    assert!(del.is_empty());
    assert!(matches!(app.modal, AppModal::ConfirmDelete { .. }));
}

#[test]
fn apply_envelope_resyncs_on_epoch_mismatch_and_prunes_deleted_modal_target() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1.clone()]);
    app.open_confirm_delete(s1.id.clone(), s1.title.clone(), s1.rev);

    let resync = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 99,
            seq: 1,
            payload: HubPayload::SessionRemoved {
                session_id: "s1".into(),
            },
        },
        10,
    );
    assert!(matches!(resync.as_slice(), [HubCommand::RequestBootstrap]));

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 5,
            payload: HubPayload::SessionRemoved {
                session_id: "s1".into(),
            },
        },
        20,
    );
    assert_eq!(app.modal, AppModal::None);
    assert!(!app.replica.sessions.contains_key(&s1.id));
}

#[test]
fn archive_during_freeze_keeps_tombstone_and_blocks_digit_jump() {
    let s1 = sample_session("s1", 1, "First");
    let s2 = sample_session("s2", 2, "Second");
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    // Focus left sidebar at t=1_000 -> freezes FrozenSlotMap for 1,500ms.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    assert!(app.view.frozen_slots.is_frozen(1_000));
    assert_eq!(app.sidebar_sessions(1_000).len(), 2);

    // Archive s1 via SSE SessionUpsert at t=1_200 (during freeze window).
    let mut s1_arch = s1.clone();
    s1_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 1_200,
        parked_before_archive: false,
    };
    s1_arch.bucket = None;
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionUpsert { session: s1_arch },
        },
        1_200,
    );

    // During freeze window (t=1_200): s1 remains as a tombstone in sidebar_sessions so s2
    // does not shift up into row 0.
    let frozen_sidebar = app.sidebar_sessions(1_200);
    assert_eq!(frozen_sidebar.len(), 2);
    assert_eq!(frozen_sidebar[0].id, s1.id);
    assert_eq!(frozen_sidebar[1].id, s2.id);
    assert!(app.view.frozen_slots.is_tombstoned(&s1.id));

    // Pressing '1' in sidebar MUST NOT jump to tombstoned s1 (nor shift '1' to s2)!
    let jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_250);
    assert!(jump1.is_empty());
    assert_ne!(app.view.viewed_session_id(), Some(&s1.id));

    // Pressing '1' in switcher MUST ALSO block jumping to tombstoned s1!
    app.open_switcher("", 1_300);
    let sw_jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_310);
    assert!(sw_jump1.is_empty());
    assert!(app.modal.is_switcher());

    // Pressing '2' in switcher jumps cleanly to active s2!
    let sw_jump2 = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 1_320);
    assert!(matches!(
        sw_jump2.as_slice(),
        [HubCommand::LoadSessionDetail(id)] if id == &s2.id
    ));
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));

    // Once freeze expires (t=3_000), flushing drops tombstoned s1 from sidebar_sessions.
    app.flush_expired_freezes(3_000);
    let post_sidebar = app.sidebar_sessions(3_000);
    assert_eq!(post_sidebar.len(), 1);
    assert_eq!(post_sidebar[0].id, s2.id);
}

#[test]
fn left_sidebar_direct_triage_hotkeys_and_filters_preserve_slots_without_false_tombstones() {
    let mut s1 = sample_session("s1", 1, "Auth");
    s1.triage.cluster = Some("auth".into());
    s1.triage.rev = 2;
    s1.bucket = Some(TriageBucket::Idle);

    let mut s2 = sample_session("s2", 2, "Runner");
    s2.triage.cluster = Some("infra".into());
    s2.phase = SessionPhase::Working;
    s2.bucket = Some(TriageBucket::Running);

    let mut app = seed_app(vec![s1.clone(), s2.clone()]);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);

    // Both sessions share /tmp/repo, so stable slot order puts s1 (slot 1, Idle) at row 0
    // and s2 (slot 2, Running) at row 1. Press 'p' on row 0 -> direct park toggle CAS for s1.
    let park_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 1_020);
    assert!(matches!(
        park_cmds.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
        if session_id == &s1.id
            && req.expected_triage_rev == 2
            && req.parked == Some(true)
            && req.cluster.is_none()
            && req.waiting_on.is_none()
    ));

    // Direct 'c' opens TriageEditor on Cluster field; 'w' opens on WaitingOn field.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), 1_030);
    assert!(matches!(
        app.modal,
        AppModal::TriageEditor(ref te)
        if te.session_id == s1.id && te.active_field == TriageEditorField::Cluster
    ));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_035);

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE), 1_040);
    assert!(matches!(
        app.modal,
        AppModal::TriageEditor(ref te)
        if te.session_id == s1.id && te.active_field == TriageEditorField::WaitingOn
    ));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_045);

    // Pressing 'C' filters immediately to first sorted cluster ("auth" -> only s1),
    // and s2 MUST NOT linger as a false tombstone!
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT), 1_050);
    assert_eq!(app.view.cluster_filter.as_deref(), Some("auth"));
    let auth_rows = app.sidebar_sessions(1_050);
    assert_eq!(auth_rows.len(), 1);
    assert_eq!(auth_rows[0].id, s1.id);
    assert!(!app.view.frozen_slots.is_tombstoned(&s2.id));

    // Pressing 'C' again cycles to "infra" (hiding s1 in slot 1, showing only s2 in slot 2).
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT), 1_060);
    assert_eq!(app.view.cluster_filter.as_deref(), Some("infra"));
    let infra_rows = app.sidebar_sessions(1_060);
    assert_eq!(infra_rows.len(), 1);
    assert_eq!(infra_rows[0].id, s2.id);

    // Pressing '1' while filtered to "infra" MUST still jump to slot-1 session s1 (not s2)!
    let jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_070);
    assert!(matches!(
        jump1.as_slice(),
        [HubCommand::LoadSessionDetail(id)] if id == &s1.id
    ));

    // Refocus sidebar and press '0' -> clears filters immediately.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_080);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE), 1_090);
    assert_eq!(app.view.cluster_filter, None);
    assert_eq!(app.view.triage_bucket_filter, None);
    assert_eq!(app.sidebar_sessions(1_090).len(), 2);
}

#[test]
fn triage_editor_includes_failed_existing_blocker_and_reopens_on_cas_conflict() {
    let mut s1 = sample_session("s1", 1, "Dependent");
    let mut s2 = sample_session("s2", 2, "Failed Blocker");
    s2.phase = SessionPhase::Failed;
    s1.triage.rev = 3;
    s1.triage.waiting_on = BTreeSet::from([s2.id.clone()]);

    let mut app = seed_app(vec![s1.clone(), s2.clone()]);
    app.open_triage_editor(s1.id.clone());
    match &app.modal {
        AppModal::TriageEditor(te) => {
            assert!(
                te.candidate_sessions.iter().any(|(id, _)| id == &s2.id),
                "existing failed blocker in waiting_on must remain visible so user can uncheck it"
            );
        }
        other => panic!("expected TriageEditor, got {other:?}"),
    }

    // Submit editor, then simulate 409 CAS conflict returning latest rev=8.
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);
    let req = match cmds.as_slice() {
        [HubCommand::PatchTriage { req, .. }] => req.clone(),
        other => panic!("expected PatchTriage, got {other:?}"),
    };
    assert_eq!(app.modal, AppModal::None);

    let mut latest = s1.clone();
    latest.triage.rev = 8;
    app.on_patch_triage_error(
        &s1.id,
        &req,
        Some(latest),
        "patch_triage conflict (409 Conflict): stale triage_rev (latest rev=8)".into(),
        120,
    );
    assert_eq!(app.replica.sessions[&s1.id].triage.rev, 8);
    match &app.modal {
        AppModal::TriageEditor(te) => {
            assert_eq!(te.expected_triage_rev, 8);
            assert!(
                te.error_notice
                    .as_deref()
                    .is_some_and(|e| e.contains("latest rev=8"))
            );
        }
        other => panic!("expected reopened TriageEditor with refreshed rev, got {other:?}"),
    }
}

#[test]
fn concurrent_second_elicitation_preserves_in_progress_form_input() {
    let s1 = sample_session("s1", 1, "One");
    let mut app = seed_app(vec![s1]);

    let mk_elicit = |id: &str| agy_protocol::session::ElicitationRequest {
        request_id: id.into(),
        session_id: "s1".into(),
        toast_id: format!("t-{id}"),
        title: "Input".into(),
        message: "Branch?".into(),
        url: None,
        is_url: false,
        fields: vec![agy_protocol::session::ElicitField {
            name: "branch".into(),
            label: "Branch".into(),
            required: true,
            kind: ElicitFieldKind::Text {
                max_len: None,
                pattern: None,
            },
        }],
        created_at_ms: 10,
    };

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::ElicitationRequested {
                elicitation: mk_elicit("el-1"),
            },
        },
        20,
    );
    for ch in "feat/wip".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 30);
    }

    // Second elicitation arrives while user is typing in el-1: MUST NOT wipe el-1's editor!
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 3,
            payload: HubPayload::ElicitationRequested {
                elicitation: mk_elicit("el-2"),
            },
        },
        40,
    );
    match &app.modal {
        AppModal::Elicitation {
            request_id,
            text_editor,
            ..
        } => {
            assert_eq!(request_id, "el-1");
            assert_eq!(text_editor.text, "feat/wip");
        }
        other => panic!("expected el-1 Elicitation modal preserved, got {other:?}"),
    }
}

#[test]
fn mark_read_auto_emits_on_viewed_sse_upsert_dedups_on_switch_and_skips_archived() {
    let s1 = sample_session("s1", 1, "Viewed");
    let mut s2 = sample_session("s2", 2, "Unread Switch");
    s2.unread_done = true;
    s2.last_completed_turn_seq = 12;
    s2.last_read_seq = 4;

    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    // 1. Live SSE SessionUpsert marking viewed active session unread auto-emits MarkRead.
    let mut s1_done = s1.clone();
    s1_done.unread_done = true;
    s1_done.last_completed_turn_seq = 5;
    let cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 5,
            payload: HubPayload::SessionUpsert {
                session: s1_done.clone(),
            },
        },
        200,
    );
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 5,
        }] if session_id == &s1.id
    ));

    // Unrelated update with same unread state must not spam MarkRead.
    let mut s1_title = s1_done;
    s1_title.title = "Renamed".into();
    let spam_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 6,
            payload: HubPayload::SessionUpsert { session: s1_title },
        },
        210,
    );
    assert!(spam_cmds.is_empty());

    // 2. Switching to unread s2 emits ONLY LoadSessionDetail; apply_session_detail emits MarkRead once.
    let switch_cmds = app.select_viewed_session(&s2.id, 220);
    assert!(matches!(
        switch_cmds.as_slice(),
        [HubCommand::LoadSessionDetail(id)] if id == &s2.id
    ));
    let detail_cmds = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 12,
            summary: s2.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        230,
    );
    assert!(matches!(
        detail_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 12,
        }] if session_id == &s2.id
    ));

    // 3. coalesce_batch_commands keeps only one MarkRead per session with max up_to_seq.
    let coalesced = coalesce_batch_commands(vec![
        HubCommand::MarkRead {
            session_id: s2.id.clone(),
            up_to_seq: 10,
        },
        HubCommand::MarkRead {
            session_id: s2.id.clone(),
            up_to_seq: 14,
        },
    ]);
    assert!(matches!(
        coalesced.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 14,
        }] if session_id == &s2.id
    ));

    // 4. Archived session emits zero MarkRead on apply_session_detail and apply_envelope.
    let mut s_arch = sample_session("s-arch", 3, "Archived");
    s_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 240,
        parked_before_archive: false,
    };
    s_arch.unread_done = true;
    s_arch.last_completed_turn_seq = 20;
    app.replica.begin_hydration(s_arch.id.clone());
    let arch_det_cmds = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 20,
            summary: s_arch.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        250,
    );
    assert!(arch_det_cmds.is_empty());

    let arch_sse_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 21,
            payload: HubPayload::SessionUpsert { session: s_arch },
        },
        260,
    );
    assert!(
        !arch_sse_cmds
            .iter()
            .any(|c| matches!(c, HubCommand::MarkRead { .. })),
        "archived session must never emit MarkRead, got {arch_sse_cmds:?}"
    );
}

#[test]
fn bootstrap_prunes_deleted_drafts_and_restore_failed_prompt_ignores_deleted_session() {
    let s1 = sample_session("s1", 1, "Alive");
    let ghost = SessionId::from("ghost");
    let mut app = seed_app(vec![s1.clone()]);
    app.view
        .session_drafts
        .insert(ghost.clone(), ("old draft".into(), 3));
    app.view.btw_drafts.insert(ghost.clone(), ("old btw".into(), 2));
    app.view.attachment_drafts.insert(
        ghost.clone(),
        vec![AttachmentPayload {
            filename: "a.png".into(),
            mime_type: "image/png".into(),
            base64_data: "AAAA".into(),
        }],
    );
    app.view.home_guard_approved_sessions.insert(ghost.clone());

    app.restore_failed_prompt(
        &ghost,
        "should drop".into(),
        vec![AttachmentPayload {
            filename: "b.png".into(),
            mime_type: "image/png".into(),
            base64_data: "BBBB".into(),
        }],
    );
    assert_eq!(
        app.view.session_drafts.get(&ghost).map(|(t, _)| t.as_str()),
        Some("old draft")
    );

    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 2,
        snapshot_seq: 1,
        sessions: vec![s1],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert!(!app.view.session_drafts.contains_key(&ghost));
    assert!(!app.view.btw_drafts.contains_key(&ghost));
    assert!(!app.view.attachment_drafts.contains_key(&ghost));
    assert!(!app.view.home_guard_approved_sessions.contains(&ghost));

    app.restore_failed_prompt(&ghost, "dropped".into(), Vec::new());
    assert!(!app.view.session_drafts.contains_key(&ghost));
}

#[test]
fn viewed_archive_and_removal_without_fallback_cancels_hydration_and_resets_scroll() {
    let s1 = sample_session("s1", 1, "Only");
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.begin_hydration(s1.id.clone());
    app.view.scroll_offset_from_bottom = 9;
    app.view.margin_scroll = 7;
    app.view.btw_scroll = 5;

    let mut s1_arch = s1.clone();
    s1_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 50,
        parked_before_archive: false,
    };
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionUpsert { session: s1_arch },
        },
        50,
    );
    assert!(app.view.is_draft());
    assert!(!app.replica.is_hydrating(&s1.id));
    assert_eq!(app.view.scroll_offset_from_bottom, 0);
    assert_eq!(app.view.margin_scroll, 0);
    assert_eq!(app.view.btw_scroll, 0);
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("closed"))
    );

    let mut app2 = seed_app(vec![s1.clone()]);
    app2.replica.begin_hydration(s1.id.clone());
    app2.view.scroll_offset_from_bottom = 4;
    app2.view.margin_scroll = 6;
    app2.view.btw_scroll = 3;
    let _ = app2.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionRemoved {
                session_id: s1.id.0.clone(),
            },
        },
        60,
    );
    assert!(app2.view.is_draft());
    assert!(!app2.replica.is_hydrating(&s1.id));
    assert_eq!(app2.view.scroll_offset_from_bottom, 0);
    assert_eq!(app2.view.margin_scroll, 0);
    assert_eq!(app2.view.btw_scroll, 0);
}

#[test]
fn margin_dock_g_then_k_scrolls_up_immediately_after_render() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.full_margin.sess_summary = Some("Long overview".into());
        det.full_margin.diag_ok = false;
        det.full_margin.diag_errors = 4;
        det.full_margin.diag_items = (0..4)
            .map(|i| agy_protocol::session::DiagAlert {
                file: format!("file{i}.rs"),
                summary: "error".into(),
            })
            .collect();
        det.full_margin.watchdog_ok = false;
        det.full_margin.watchdog_alert = Some("watch alert".into());
    }
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 12)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &theme,
            100,
        ));
    })
    .unwrap();
    let frame_out = out.unwrap();
    let expected_max = frame_out.margin_max_scroll.expect("margin rendered");
    assert!(expected_max > 0);
    app.apply_frame_output(frame_out);

    app.set_focus(FocusPane::RightDock);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), 110);
    assert_eq!(app.view.margin_scroll, expected_max);

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 120);
    assert_eq!(app.view.margin_scroll, expected_max - 1);
}

#[test]
fn left_cursor_clamps_on_shrink_and_triage_editor_prunes_archived_and_preserves_focus_on_409() {
    let mut s1 = sample_session("s1", 1, "Main");
    s1.triage.rev = 2;
    let mut s2 = sample_session("s2", 2, "Blocker");
    s2.bucket = Some(TriageBucket::Running);
    s2.phase = SessionPhase::Working;
    let mut s3 = sample_session("s3", 3, "Other");
    s3.bucket = Some(TriageBucket::Idle);

    let mut app = seed_app(vec![s1.clone(), s2.clone(), s3.clone()]);
    app.view.left_cursor_idx = 2;

    // Archive s3 -> sidebar shrinks to 2 items, left_cursor_idx clamps to 1.
    let mut s3_arch = s3.clone();
    s3_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 10,
        parked_before_archive: false,
    };
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionUpsert {
                session: s3_arch.clone(),
            },
        },
        10,
    );
    app.flush_expired_freezes(2_000);
    assert_eq!(app.view.left_cursor_idx, 1);

    // Open TriageEditor on WaitingOn field with s2 selected in waiting_on.
    app.open_triage_editor_with_field(s1.id.clone(), TriageEditorField::WaitingOn);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 2_010);

    // Archive s2 via SSE -> removed from both candidate_sessions and waiting_on.
    let mut s2_arch = s2.clone();
    s2_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 2_020,
        parked_before_archive: false,
    };
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 3,
            payload: HubPayload::SessionUpsert { session: s2_arch },
        },
        2_020,
    );
    match &app.modal {
        AppModal::TriageEditor(te) => {
            assert!(!te.candidate_sessions.iter().any(|(id, _)| id == &s2.id));
            assert!(!te.waiting_on.contains(&s2.id));
        }
        other => panic!("expected TriageEditor, got {other:?}"),
    }

    // Submit from WaitingOn field and simulate 409 conflict -> preserves active_field.
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2_030);
    let req = match cmds.as_slice() {
        [HubCommand::PatchTriage { req, .. }] => req.clone(),
        other => panic!("expected PatchTriage, got {other:?}"),
    };
    let mut latest = s1.clone();
    latest.triage.rev = 9;
    app.on_patch_triage_error(&s1.id, &req, Some(latest), "stale rev".into(), 2_040);
    match &app.modal {
        AppModal::TriageEditor(te) => {
            assert_eq!(te.active_field, TriageEditorField::WaitingOn);
            assert_eq!(te.expected_triage_rev, 9);
        }
        other => panic!("expected reopened TriageEditor, got {other:?}"),
    }

    // Sidebar 'p' quick-park 409 surfaces status_banner.
    app.modal = AppModal::None;
    let park_req = PatchTriageRequest {
        expected_triage_rev: 2,
        parked: Some(true),
        cluster: None,
        waiting_on: None,
        heavy_next: None,
        disposition: None,
    };
    app.on_patch_triage_error(
        &s1.id,
        &park_req,
        None,
        "patch_triage conflict (409 Conflict)".into(),
        2_050,
    );
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("409 Conflict"))
    );
}

#[test]
fn orchestrator_preview_effort_returns_none_and_effort_commands_guard_capabilities() {
    let orch = ModelEntry {
        id: "gemini-pro-orchestrator-neon".into(),
        name: "Orchestrator (Neon)".into(),
        family: "Antigravity".into(),
        supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
        default_effort: Some(EffortLevel::High),
        ..Default::default()
    };
    let limited = ModelEntry {
        id: "m-limited".into(),
        name: "Limited".into(),
        family: "Antigravity".into(),
        supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium],
        default_effort: Some(EffortLevel::Medium),
        ..Default::default()
    };
    let mut s1 = sample_session("s1", 1, "Main");
    s1.model_id = "m-missing".into();
    s1.model_name = "Missing Caps".into();

    let mut app = seed_app(vec![s1.clone()]);
    assert_eq!(app.preview_effort_opt(&orch, EffortLevel::High), None);
    assert_eq!(
        crate::ui::preview_effort_opt(&app.view, &orch, EffortLevel::High),
        None
    );

    // Missing model capabilities: cycle_active_effort must be a safe no-op with notice.
    let cycle_cmds = app.cycle_active_effort();
    assert!(cycle_cmds.is_empty());
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("unavailable"))
    );

    // SlashCommand::Effort(Some(Max)) clamps to Medium with notice.
    app.replica.models = vec![limited];
    if let Some(s) = app.replica.sessions.get_mut(&s1.id) {
        s.model_id = "m-limited".into();
        s.model_name = "Limited".into();
    }
    let clamp_cmds = app.dispatch_slash_command(SlashCommand::Effort(Some(EffortLevel::Max)), 10);
    assert!(matches!(
        clamp_cmds.as_slice(),
        [HubCommand::PatchModel { req, .. }] if req.desired_effort == Some(EffortLevel::Medium)
    ));
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("using medium"))
    );
}

#[test]
fn collapsed_hud_shows_weekly_only_while_model_picker_shows_both_and_disabled_is_off() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    app.replica.quota = QuotaSnapshot {
        fetched_at_ms: 1_000_000,
        groups: vec![
            QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "GEM".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gem-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 80,
                        reset_at_ms: Some(1_000_000 + 3_600_000),
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "gem-wk".into(),
                        window: "wk".into(),
                        remaining_pct: 64,
                        reset_at_ms: Some(1_000_000 + 86_400_000),
                        disabled: false,
                    },
                ],
            },
            QuotaGroup {
                key: "claude".into(),
                name: "Claude".into(),
                short_name: "CLD".into(),
                buckets: vec![QuotaBucket {
                    id: "cld-wk".into(),
                    window: "wk".into(),
                    remaining_pct: 0,
                    reset_at_ms: None,
                    disabled: true,
                }],
            },
        ],
    };
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut hit_map = crate::state::view::UiHitMap::default();
    let mut term = Terminal::new(TestBackend::new(36, 3)).unwrap();
    term.draw(|f| {
        crate::ui::margin_dock::render_pinned_quota_hud(
            f,
            Rect::new(0, 0, 36, 3),
            &app.replica,
            &app.view,
            &th,
            1_000_000,
            &mut hit_map,
        );
    })
    .unwrap();
    let buf = term.backend().buffer();
    let mut hud_txt = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            hud_txt.push_str(buf[(x, y)].symbol());
        }
        hud_txt.push('\n');
    }
    assert!(hud_txt.contains("64%"), "expected weekly pct in HUD: {hud_txt}");
    assert!(hud_txt.contains("off"), "expected disabled bucket as off: {hud_txt}");
    assert!(!hud_txt.contains("5h"), "HUD must not show 5h: {hud_txt}");
    assert!(!hud_txt.contains("1h"), "HUD must not show reset timer: {hud_txt}");
    assert!(!hud_txt.contains("1d"), "HUD must not show reset timer: {hud_txt}");
    assert_eq!(hit_map.usage_hud_rect, Some(Rect::new(0, 0, 36, 3)));

    let picker_line = crate::ui::margin_dock::quota_hud_line(
        &app.replica,
        &th,
        "gemini",
        "Gemini",
        60,
        1_000_000,
    );
    let picker_txt: String = picker_line
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(picker_txt.contains("5h"), "model picker line must keep 5h: {picker_txt}");
    assert!(picker_txt.contains("wk"), "model picker line must keep wk: {picker_txt}");
}

#[test]
fn usage_modal_lifecycle_hud_click_shadowing_refresh_and_outside_click() {
    use agy_protocol::wire::AgyCommandRequest;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    assert_eq!(app.replica.quota.fetched_at_ms, 0);

    let cmds = app.dispatch_slash_command(SlashCommand::Usage, 1_000);
    assert!(matches!(app.modal, AppModal::Usage(_)));
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
    ));
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.refresh_started_at_ms, Some(1_000));
    }

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();
    let mut frame_out = None;
    term.draw(|f| {
        frame_out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_500,
        ));
    })
    .unwrap();
    app.apply_frame_output(frame_out.unwrap());
    let modal_rect = app.view.hit_map.usage_modal_rect.expect("usage_modal_rect");
    let outside_col = modal_rect.x.saturating_sub(1);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: outside_col,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        1_600,
    );
    assert_eq!(app.modal, AppModal::None);

    let mut frame_out2 = None;
    term.draw(|f| {
        frame_out2 = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            2_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(frame_out2.unwrap());
    let hud_rect = app.view.hit_map.usage_hud_rect.expect("usage_hud_rect");
    app.modal = AppModal::KeymapHelp;
    let shadowed = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hud_rect.x,
            row: hud_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        2_100,
    );
    assert!(shadowed.is_empty());
    assert_eq!(app.modal, AppModal::KeymapHelp);

    app.modal = AppModal::None;
    let hud_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hud_rect.x,
            row: hud_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        2_200,
    );
    assert!(matches!(app.modal, AppModal::Usage(_)));
    assert!(matches!(
        hud_cmds.as_slice(),
        [HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
    ));

    let env = HubEnvelope {
        hub_epoch: 1,
        seq: 2,
        payload: HubPayload::QuotaUpdated {
            quota: QuotaSnapshot {
                fetched_at_ms: 2_300,
                groups: Vec::new(),
            },
        },
    };
    let _ = app.apply_envelope(env, 2_300);
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.refresh_started_at_ms, None);
    } else {
        panic!("expected Usage modal to remain open");
    }

    let r_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 5_000);
    assert!(matches!(
        r_cmds.as_slice(),
        [HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
    ));
    app.flush_expired_freezes(20_000);
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.refresh_started_at_ms, None);
    }
}

#[test]
fn env_thresholds_dynamically_shift_ctx_and_quota_rendering() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut s1 = sample_session("s1", 1, "Main");
    s1.context_tokens = 120_000;
    s1.max_context_tokens = 350_000;
    let mut app = seed_app(vec![s1]);
    app.replica.quota = QuotaSnapshot {
        fetched_at_ms: 1_000,
        groups: vec![QuotaGroup {
            key: "gemini".into(),
            name: "Gemini".into(),
            short_name: "GEM".into(),
            buckets: vec![QuotaBucket {
                id: "gem-wk".into(),
                window: "wk".into(),
                remaining_pct: 40,
                reset_at_ms: None,
                disabled: false,
            }],
        }],
    };
    app.view.env_thresholds = crate::queries::telemetry::EnvThresholdOverrides {
        ctx_threshold_tokens: Some(150_000),
        ctx_warn_pct: Some(50),
        ctx_crit_pct: Some(75),
        quota_warn_pct: Some(80),
        quota_crit_pct: Some(45),
    };
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let mut txt = String::new();
    let mut ctx_fg = None;
    let mut gem_pct_fg = None;
    for y in 0..buf.area.height {
        let mut row = String::new();
        for x in 0..buf.area.width {
            row.push_str(buf[(x, y)].symbol());
        }
        if let Some(byte_idx) = row.find("120k/150k (80%)") {
            let col = row[..byte_idx].chars().count() as u16;
            ctx_fg = Some(buf[(col, y)].fg);
        }
        if let Some(byte_idx) = row.find("40%") {
            let col = row[..byte_idx].chars().count() as u16;
            gem_pct_fg = Some(buf[(col, y)].fg);
        }
        txt.push_str(&row);
        txt.push('\n');
    }
    assert!(txt.contains("120k/150k (80%)"), "expected env ctx denom: {txt}");
    let red = crate::theme::to_ratatui_color(th.palette.alert_red);
    assert_eq!(ctx_fg, Some(red));
    assert_eq!(gem_pct_fg, Some(red));
}

#[test]
fn divider_drag_resizes_sidebars_clamping_center_and_double_click_resets() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            100,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());
    let left_rule = app.view.hit_map.left_rule_rect.expect("left_rule");

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: left_rule.x,
            row: left_rule.y,
            modifiers: KeyModifiers::NONE,
        },
        1_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 90,
            row: left_rule.y,
            modifiers: KeyModifiers::NONE,
        },
        1_050,
    );
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 90,
            row: left_rule.y,
            modifiers: KeyModifiers::NONE,
        },
        1_100,
    );
    assert!(matches!(up_cmds.as_slice(), [HubCommand::PostConfig(_)]));
    let slots = crate::ui::split_workspace_v6_with_widths(
        ratatui::layout::Rect::new(0, 0, 120, 30),
        true,
        true,
        RightDockMode::Margin,
        false,
        app.view.ui_config.session_mux.sidebar_width,
        app.view.ui_config.margin_overview.sidebar_width,
    );
    assert!(slots.center.width >= 36);

    let mut out2 = None;
    term.draw(|f| {
        out2 = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_200,
        ));
    })
    .unwrap();
    app.apply_frame_output(out2.unwrap());
    let lr2 = app.view.hit_map.left_rule_rect.expect("left_rule 2");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        2_000,
    );
    let dbl_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        2_200,
    );
    assert_eq!(app.view.ui_config.session_mux.sidebar_width, None);
    assert!(matches!(dbl_cmds.as_slice(), [HubCommand::PostConfig(_)]));
}

#[test]
fn elicitation_closes_on_reply_empty_enum_ignores_chars_and_f10_uses_active_cwd() {
    use agy_protocol::session::{ElicitField, ElicitationRequest};
    use agy_protocol::wire::AgyCommandRequest;

    let mut s1 = sample_session("s1", 1, "Main");
    s1.cwd = "/tmp/active-project".into();
    let mut app = seed_app(vec![s1]);
    app.view.default_cwd = "/tmp/default-cwd".into();
    app.view.home_dir = Some("/home/tester".into());

    let req = ElicitationRequest {
        request_id: "e1".into(),
        session_id: "s1".into(),
        toast_id: "t1".into(),
        is_url: false,
        title: "Choose".into(),
        message: "msg".into(),
        url: None,
        fields: vec![ElicitField {
            name: "choice".into(),
            label: "Choice".into(),
            kind: ElicitFieldKind::Enum {
                options: Vec::new(),
                multi: true,
            },
            required: false,
        }],
        created_at_ms: 10,
    };
    app.replica.pending_elicitations = vec![req.clone()];
    crate::reduce::action::open_elicitation_modal(&mut app, &req);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 10);
    if let AppModal::Elicitation { text_editor, .. } = &app.modal {
        assert!(text_editor.text.is_empty());
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
    assert_eq!(app.modal, AppModal::None);

    crate::reduce::action::open_elicitation_modal(&mut app, &req);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 30);
    assert_eq!(app.modal, AppModal::None);

    crate::reduce::action::open_elicitation_modal(&mut app, &req);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 40);
    assert_eq!(app.modal, AppModal::None);

    let sess_cmds = app.dispatch_slash_command(
        SlashCommand::Agy(crate::commands::AgyCmdAction::Sessions),
        50,
    );
    assert!(matches!(
        sess_cmds.as_slice(),
        [HubCommand::AgyCommand(AgyCommandRequest::ListSavedSessions { cwd })]
            if cwd == "/tmp/active-project"
    ));
    let gw_cmds = app.dispatch_slash_command(
        SlashCommand::Gw(crate::commands::GwCmdAction::Open("cid-1".into())),
        60,
    );
    assert!(matches!(
        gw_cmds.as_slice(),
        [HubCommand::OpenWebChat(r)] if r.cwd == "/tmp/active-project"
    ));
}

#[test]
fn right_divider_drag_tracks_1_to_1_in_margin_and_btw_and_clamps_center() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();

    for mode in [RightDockMode::Margin, RightDockMode::Btw] {
        let s1 = sample_session("s1", 1, "Main");
        let mut app = seed_app(vec![s1]);
        app.view.show_left_sidebar = true;
        app.view.show_right_dock = true;
        app.view.right_dock_mode = mode;

        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                100,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
        let rr = app.view.hit_map.right_rule_rect.expect("right_rule");
        let target_x = 96u16;

        let _ = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rr.x,
                row: rr.y,
                modifiers: KeyModifiers::NONE,
            },
            1_000,
        );
        let _ = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: target_x,
                row: rr.y,
                modifiers: KeyModifiers::NONE,
            },
            1_050,
        );
        let mut out_target = None;
        term.draw(|f| {
            out_target = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_060,
            ));
        })
        .unwrap();
        app.apply_frame_output(out_target.unwrap());
        assert_eq!(
            app.view.hit_map.right_rule_rect.expect("rr target").x,
            target_x,
            "mode={mode:?} should track 1:1"
        );
        assert!(app.view.hit_map.slot_center.width >= 36);

        for extreme_x in [0u16, 999u16] {
            let _ = app.handle_mouse_at(
                MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: extreme_x,
                    row: rr.y,
                    modifiers: KeyModifiers::NONE,
                },
                1_070,
            );
            let mut out_ext = None;
            term.draw(|f| {
                out_ext = Some(crate::ui::render(
                    f,
                    &app.replica,
                    &app.view,
                    &app.modal,
                    &th,
                    1_080,
                ));
            })
            .unwrap();
            app.apply_frame_output(out_ext.unwrap());
            assert!(
                app.view.hit_map.slot_center.width >= 36,
                "mode={mode:?} extreme_x={extreme_x} center={}",
                app.view.hit_map.slot_center.width
            );
        }
        let up_cmds = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: target_x,
                row: rr.y,
                modifiers: KeyModifiers::NONE,
            },
            1_100,
        );
        assert!(
            up_cmds
                .iter()
                .any(|c| matches!(c, HubCommand::PostConfig(_))),
            "mode={mode:?} should persist PostConfig on mouse-up"
        );
    }
}

#[test]
fn modal_open_mid_drag_tears_down_divider_drag_without_post_config() {
    use agy_protocol::session::ElicitationRequest;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            100,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());
    let lr = app.view.hit_map.left_rule_rect.expect("left_rule");

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr.x,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 4,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_010,
    );
    assert!(app.view.divider_drag.is_some());
    assert!(app.view.divider_width_dirty);

    let _ = app.dispatch_slash_command(SlashCommand::Usage, 1_020);
    assert!(matches!(app.modal, AppModal::Usage(_)));
    assert_eq!(app.view.divider_drag, None);
    assert!(!app.view.divider_width_dirty);
    let drag_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 10,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_030,
    );
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: lr.x + 10,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_040,
    );
    assert!(drag_cmds.is_empty());
    assert!(up_cmds.is_empty());

    app.modal = AppModal::None;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr.x,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        2_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 5,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        2_010,
    );
    assert!(app.view.divider_drag.is_some());
    assert!(app.view.divider_width_dirty);

    let req = ElicitationRequest {
        request_id: "e-mid".into(),
        session_id: "s1".into(),
        toast_id: "t-mid".into(),
        is_url: false,
        title: "Mid Drag".into(),
        message: "Confirm".into(),
        url: None,
        fields: Vec::new(),
        created_at_ms: 2_020,
    };
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::ElicitationRequested { elicitation: req },
        },
        2_020,
    );
    assert!(matches!(app.modal, AppModal::Elicitation { .. }));
    assert_eq!(app.view.divider_drag, None);
    assert!(!app.view.divider_width_dirty);
    let drag2 = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 12,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        2_030,
    );
    let up2 = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: lr.x + 12,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        2_040,
    );
    assert!(drag2.is_empty());
    assert!(up2.is_empty());

    app.modal = AppModal::None;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr.x,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        3_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 3,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        3_010,
    );
    assert!(app.view.divider_drag.is_some());
    assert!(app.view.divider_width_dirty);
    app.view.ui_config.keymaps.leader_mode = "alt+space".into();
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 3_020);
    assert!(app.modal.is_leader());
    assert_eq!(app.view.divider_drag, None);
    assert!(!app.view.divider_width_dirty);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 3_025);
    assert!(!app.modal.is_open());
    let up3 = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: lr.x + 6,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        3_030,
    );
    assert!(up3.is_empty(), "keyboard-opened and closed modal must not leak stale PostConfig");
}

#[test]
fn usage_modal_row_click_updates_cursor_and_r_shows_refreshing_until_quota_updated() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup};
    use agy_protocol::wire::AgyCommandRequest;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let snap = QuotaSnapshot {
        fetched_at_ms: 1_000,
        groups: vec![QuotaGroup {
            key: "gemini".into(),
            name: "Gemini".into(),
            short_name: "GEM".into(),
            buckets: vec![
                QuotaBucket {
                    id: "gem-5h".into(),
                    window: "5h".into(),
                    remaining_pct: 80,
                    reset_at_ms: Some(2_000_000),
                    disabled: false,
                },
                QuotaBucket {
                    id: "gem-wk".into(),
                    window: "wk".into(),
                    remaining_pct: 64,
                    reset_at_ms: Some(3_000_000),
                    disabled: false,
                },
            ],
        }],
    };
    app.replica.quota = snap.clone();
    let _ = app.dispatch_slash_command(SlashCommand::Usage, 1_100);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();

    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_100,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());
    let (row_rect, row_idx) = app
        .view
        .hit_map
        .usage_row_hitboxes
        .iter()
        .copied()
        .find(|(_, idx)| *idx == 2)
        .expect("bucket row hitbox");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: row_rect.x + 1,
            row: row_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_150,
    );
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.cursor_idx, row_idx);
    } else {
        panic!("expected Usage modal");
    }

    let r_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 1_200);
    assert!(matches!(
        r_cmds.as_slice(),
        [HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)]
    ));
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_250);
    })
    .unwrap();
    let buf_text = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    };
    assert!(buf_text(&term).contains("refreshing"));

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::QuotaUpdated { quota: snap },
        },
        1_300,
    );
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_350);
    })
    .unwrap();
    assert!(!buf_text(&term).contains("refreshing"));
}

#[test]
fn rf1_divider_drag_invalidates_double_click_and_noop_double_click_skips_post_config() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let render_once = |t: &mut Terminal<TestBackend>, a: &mut App, now: u64| {
        let mut out = None;
        t.draw(|f| {
            out = Some(crate::ui::render(f, &a.replica, &a.view, &a.modal, &th, now));
        })
        .unwrap();
        a.apply_frame_output(out.unwrap());
    };

    render_once(&mut term, &mut app, 100);
    let lr = app.view.hit_map.left_rule_rect.expect("left_rule");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr.x,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr.x + 4,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_050,
    );
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: lr.x + 4,
            row: lr.y,
            modifiers: KeyModifiers::NONE,
        },
        1_100,
    );
    assert!(matches!(up_cmds.as_slice(), [HubCommand::PostConfig(_)]));
    let dragged_width = app.view.ui_config.session_mux.sidebar_width;
    assert!(dragged_width.is_some());

    render_once(&mut term, &mut app, 1_150);
    let lr2 = app.view.hit_map.left_rule_rect.expect("left_rule 2");
    let click_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        1_200,
    );
    assert!(click_cmds.is_empty());
    assert_eq!(app.view.ui_config.session_mux.sidebar_width, dragged_width);

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        2_000,
    );
    let dbl_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        2_200,
    );
    assert_eq!(app.view.ui_config.session_mux.sidebar_width, None);
    assert!(matches!(dbl_cmds.as_slice(), [HubCommand::PostConfig(_)]));

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        3_000,
    );
    let noop_dbl_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr2.x,
            row: lr2.y,
            modifiers: KeyModifiers::NONE,
        },
        3_200,
    );
    assert!(noop_dbl_cmds.is_empty());
    assert_eq!(app.view.ui_config.session_mux.sidebar_width, None);

    // Round-trip drag (+4 then back to origin) skips PostConfig while clearing last_divider_click.
    render_once(&mut term, &mut app, 3_500);
    let lr3 = app.view.hit_map.left_rule_rect.expect("left_rule 3");
    app.view.ui_config.session_mux.sidebar_width = Some(lr3.x);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr3.x,
            row: lr3.y,
            modifiers: KeyModifiers::NONE,
        },
        4_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr3.x + 4,
            row: lr3.y,
            modifiers: KeyModifiers::NONE,
        },
        4_050,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: lr3.x,
            row: lr3.y,
            modifiers: KeyModifiers::NONE,
        },
        4_075,
    );
    let roundtrip_up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: lr3.x,
            row: lr3.y,
            modifiers: KeyModifiers::NONE,
        },
        4_100,
    );
    assert!(roundtrip_up_cmds.is_empty());
    assert!(app.view.last_divider_click.is_none());

    // Single divider click followed by open_model_picker cancels drag and clears last_divider_click.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: lr3.x,
            row: lr3.y,
            modifiers: KeyModifiers::NONE,
        },
        5_000,
    );
    assert!(app.view.last_divider_click.is_some());
    crate::reduce::action::open_model_picker(&mut app);
    assert!(app.view.divider_drag.is_none());
    assert!(app.view.divider_drag_origin.is_none());
    assert!(app.view.last_divider_click.is_none());
}

#[test]
fn rf3_usage_modal_clamps_on_session_remove_archive_and_supports_page_keys() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup, QuotaSnapshot};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let s1_id = s1.id.clone();
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.hub_epoch = 1;
    app.replica.last_seq = 1;
    app.replica.quota = QuotaSnapshot {
        groups: vec![QuotaGroup {
            key: "gemini".to_string(),
            name: "Gemini".to_string(),
            short_name: "GEM".to_string(),
            buckets: vec![
                QuotaBucket {
                    id: "gem-5h".to_string(),
                    window: "5h".to_string(),
                    remaining_pct: 80,
                    reset_at_ms: None,
                    disabled: false,
                },
                QuotaBucket {
                    id: "gem-wk".to_string(),
                    window: "weekly".to_string(),
                    remaining_pct: 40,
                    reset_at_ms: None,
                    disabled: false,
                },
            ],
        }],
        fetched_at_ms: 1_000,
    };

    let _ = crate::reduce::action::open_usage_modal(&mut app, 1_100);
    if let AppModal::Usage(ref mut us) = app.modal {
        us.cursor_idx = 2;
    } else {
        panic!("expected Usage modal");
    }

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionRemoved {
                session_id: s1_id.to_string(),
            },
        },
        1_200,
    );
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.cursor_idx, 1);
    } else {
        panic!("expected Usage modal");
    }

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_250);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let mut screen = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            screen.push_str(buf[(x, y)].symbol());
        }
        screen.push('\n');
    }
    assert!(screen.contains("› wk"));

    let mut archived = s1;
    archived.lifecycle = LifecycleState::Archived {
        archived_at_ms: 1_300,
        parked_before_archive: false,
    };
    app.replica.sessions.insert(s1_id.clone(), archived.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1_id);
    if let AppModal::Usage(ref mut us) = app.modal {
        us.cursor_idx = 2;
    }
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 3,
            payload: HubPayload::SessionUpsert { session: archived },
        },
        1_300,
    );
    if let AppModal::Usage(ref us) = app.modal {
        assert_eq!(us.cursor_idx, 1);
    } else {
        panic!("expected Usage modal");
    }

    let extra_buckets: Vec<QuotaBucket> = (0..8)
        .map(|i| QuotaBucket {
            id: format!("gem-{i}"),
            window: "5h".to_string(),
            remaining_pct: 70,
            reset_at_ms: None,
            disabled: false,
        })
        .collect();
    app.replica.quota.groups[0].buckets = extra_buckets;
    if let AppModal::Usage(ref mut us) = app.modal {
        us.cursor_idx = 0;
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), 1_400);
    assert!(matches!(app.modal, AppModal::Usage(ref us) if us.cursor_idx == 5));
    let _ = app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), 1_450);
    assert!(matches!(app.modal, AppModal::Usage(ref us) if us.cursor_idx == 7));
    let _ = app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), 1_500);
    assert!(matches!(app.modal, AppModal::Usage(ref us) if us.cursor_idx == 2));
    let _ = app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), 1_550);
    assert!(matches!(app.modal, AppModal::Usage(ref us) if us.cursor_idx == 0));
}

#[test]
fn rf4_non_pane_click_and_modal_open_clear_pane_drag_selection() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 100));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    let center = app.view.hit_map.pane_rects[1];
    let left_rule = app.view.hit_map.left_rule_rect.expect("left_rule");
    let hud = app.view.hit_map.usage_hud_rect.expect("usage_hud");

    let begin_drag = |a: &mut App| {
        let _ = a.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: center.x + 1,
                row: center.y + 1,
                modifiers: KeyModifiers::NONE,
            },
            1_000,
        );
        assert!(a.view.drag_selection.active);
    };

    begin_drag(&mut app);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: left_rule.x,
            row: left_rule.y,
            modifiers: KeyModifiers::NONE,
        },
        1_050,
    );
    assert!(!app.view.drag_selection.active);
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: center.x + 5,
            row: center.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        1_060,
    );
    assert!(!up_cmds.iter().any(|c| matches!(c, HubCommand::CopyOsc52(_))));

    begin_drag(&mut app);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hud.x + 1,
            row: hud.y,
            modifiers: KeyModifiers::NONE,
        },
        1_100,
    );
    assert!(!app.view.drag_selection.active);
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: center.x + 5,
            row: center.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        1_110,
    );
    assert!(!up_cmds.iter().any(|c| matches!(c, HubCommand::CopyOsc52(_))));
    app.modal = AppModal::None;

    begin_drag(&mut app);
    let _ = crate::reduce::action::open_usage_modal(&mut app, 1_200);
    assert!(!app.view.drag_selection.active);
    let up_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: center.x + 5,
            row: center.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        1_210,
    );
    assert!(!up_cmds.iter().any(|c| matches!(c, HubCommand::CopyOsc52(_))));
    app.modal = AppModal::None;

    begin_drag(&mut app);
    crate::reduce::action::open_model_picker(&mut app);
    assert!(!app.view.drag_selection.active);
    app.modal = AppModal::None;

    begin_drag(&mut app);
    app.open_switcher("", 1_300);
    assert!(!app.view.drag_selection.active);
}

#[test]
fn rf5_coalesce_fetch_ui_config_and_preserve_active_divider_drag() {
    use agy_protocol::config_dto::PiAgyConfig;

    let deduped = coalesce_batch_commands(vec![
        HubCommand::FetchUiConfig,
        HubCommand::FetchUiConfig,
    ]);
    assert_eq!(deduped, vec![HubCommand::FetchUiConfig]);

    let suppressed = coalesce_batch_commands(vec![
        HubCommand::FetchUiConfig,
        HubCommand::RequestBootstrap,
        HubCommand::FetchUiConfig,
    ]);
    assert_eq!(suppressed, vec![HubCommand::RequestBootstrap]);

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    app.view.divider_drag = Some(crate::state::view::DividerDragSide::Left);
    app.view.ui_config.session_mux.sidebar_width = Some(28);
    app.view.ui_config.margin_overview.sidebar_width = Some(30);

    let mut incoming = PiAgyConfig::default();
    incoming.session_mux.sidebar_width = Some(40);
    incoming.margin_overview.sidebar_width = Some(42);
    incoming.auto_compact.warn_pct = Some(73);

    app.view.apply_incoming_ui_config(incoming);
    assert_eq!(app.view.ui_config.session_mux.sidebar_width, Some(28));
    assert_eq!(app.view.ui_config.margin_overview.sidebar_width, Some(42));
    assert_eq!(app.view.ui_config.auto_compact.warn_pct, Some(73));
}

#[test]
fn fixes_6_7_8a_badge_width_no_bg_bold_and_narrow_quota_hud() {
    use agy_protocol::session::{MarginPreview, QuotaBucket, QuotaGroup, QuotaSnapshot};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;
    use unicode_width::UnicodeWidthStr;

    let mut app = seed_app(vec![sample_session("s1", 1, "Main")]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(true),
    );
    let mut s_narrow = sample_session("s2", 2, "Narrow");
    s_narrow.margin_preview = MarginPreview {
        outcome_label: Some("caveats".to_string()),
        outcome_kind: Some("caveats".to_string()),
        diag_ok: true,
        diag_errors: 0,
        watchdog_ok: false,
        ..Default::default()
    };
    let mut term = Terminal::new(TestBackend::new(16, 12)).unwrap();
    app.replica.sessions.clear();
    app.replica
        .sessions
        .insert(s_narrow.id.clone(), s_narrow.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s_narrow.id.clone());
    app.sync_frozen_slots(100);
    term.draw(|f| {
        let mut hm = crate::state::view::UiHitMap::default();
        let _ = crate::ui::triage_sidebar::render_triage_sidebar(
            f,
            f.area(),
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            100,
            &mut hm,
        );
    })
    .unwrap();
    let buf = term.backend().buffer();
    let mut narrow_screen = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            narrow_screen.push_str(buf[(x, y)].symbol());
        }
        narrow_screen.push('\n');
    }
    assert!(
        narrow_screen.contains("!watch") && narrow_screen.contains("…"),
        "expected '!watch' and clamped overflow indicator in narrow 12-col info slot, got:\n{narrow_screen}"
    );

    let mut s_bold = sample_session("s3", 3, "Bold");
    s_bold.margin_preview = MarginPreview {
        diag_ok: false,
        diag_errors: 0,
        watchdog_ok: false,
        ..Default::default()
    };
    app.replica.sessions.clear();
    app.replica.sessions.insert(s_bold.id.clone(), s_bold);
    app.sync_frozen_slots(100);
    let mut term_wide = Terminal::new(TestBackend::new(40, 12)).unwrap();
    term_wide
        .draw(|f| {
            let mut hm = crate::state::view::UiHitMap::default();
            let _ = crate::ui::triage_sidebar::render_triage_sidebar(
                f,
                f.area(),
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                100,
                &mut hm,
            );
        })
        .unwrap();
    let wb = term_wide.backend().buffer();
    let mut diag_bold = false;
    let mut watch_bold = false;
    for y in 0..wb.area.height {
        let row: String = (0..wb.area.width).map(|x| wb[(x, y)].symbol()).collect();
        if let Some(byte_idx) = row.find("diag ✗") {
            let x = row[..byte_idx].width() as u16;
            diag_bold = wb[(x, y)].modifier.contains(Modifier::BOLD);
        }
        if let Some(byte_idx) = row.find("!watch") {
            let x = row[..byte_idx].width() as u16;
            watch_bold = wb[(x, y)].modifier.contains(Modifier::BOLD);
        }
    }
    assert!(diag_bold, "diag ✗ should be BOLD when no_bg = true");
    assert!(watch_bold, "!watch should be BOLD when no_bg = true");

    app.replica.quota = QuotaSnapshot {
        groups: vec![QuotaGroup {
            key: "claude".to_string(),
            name: "Claude".to_string(),
            short_name: "CLD".to_string(),
            buckets: vec![QuotaBucket {
                id: "cld-wk".to_string(),
                window: "weekly".to_string(),
                remaining_pct: 40,
                reset_at_ms: None,
                disabled: false,
            }],
        }],
        fetched_at_ms: 1_000,
    };
    let _ = crate::reduce::action::open_usage_modal(&mut app, 1_100);
    let mut term_usage = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term_usage
        .draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_100);
        })
        .unwrap();
    let ub = term_usage.backend().buffer();
    let mut pct_bold = false;
    for y in 0..ub.area.height {
        let row: String = (0..ub.area.width).map(|x| ub[(x, y)].symbol()).collect();
        if let Some(byte_idx) = row.find("40%") {
            let x = row[..byte_idx].width() as u16;
            pct_bold = ub[(x, y)].modifier.contains(Modifier::BOLD);
        }
    }
    assert!(pct_bold, "WarningAmber quota pct should be BOLD when no_bg = true");

    let missing_12 = crate::ui::margin_dock::quota_weekly_hud_line(
        &app.replica,
        &app.view,
        &th,
        "gemini",
        "Gemini",
        12,
    );
    let missing_12_text: String = missing_12.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(missing_12_text, "Gem --%");
    assert!(missing_12_text.width() <= 12);

    let trunc_5 = crate::ui::margin_dock::quota_weekly_hud_line(
        &app.replica,
        &app.view,
        &th,
        "gemini",
        "Gemini",
        5,
    );
    let trunc_5_text: String = trunc_5.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(trunc_5_text, "Gem -");
    assert!(trunc_5_text.width() <= 5);

    for w in 1u16..=25 {
        app.replica.quota.groups[0].buckets[0].remaining_pct = 100;
        app.replica.quota.groups[0].buckets[0].disabled = false;
        let enabled_line = crate::ui::margin_dock::quota_weekly_hud_line(
            &app.replica,
            &app.view,
            &th,
            "claude",
            "Claude",
            w,
        );
        let enabled_text: String = enabled_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            enabled_text.width() <= w as usize,
            "enabled overflow at w={w}: {enabled_text:?}"
        );

        app.replica.quota.groups[0].buckets[0].disabled = true;
        let disabled_line = crate::ui::margin_dock::quota_weekly_hud_line(
            &app.replica,
            &app.view,
            &th,
            "claude",
            "Claude",
            w,
        );
        let disabled_text: String = disabled_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            disabled_text.width() <= w as usize,
            "disabled overflow at w={w}: {disabled_text:?}"
        );

        let missing_line = crate::ui::margin_dock::quota_weekly_hud_line(
            &app.replica,
            &app.view,
            &th,
            "gemini",
            "Gemini",
            w,
        );
        let missing_text: String = missing_line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            missing_text.width() <= w as usize,
            "missing overflow at w={w}: {missing_text:?}"
        );
    }

    let off_12 = crate::ui::margin_dock::quota_weekly_hud_line(
        &app.replica,
        &app.view,
        &th,
        "claude",
        "Claude",
        12,
    );
    let off_12_text: String = off_12.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(off_12_text, "Cld off");
    assert!(off_12_text.width() <= 12);
}

#[test]
fn remote_mode_adopts_host_home_and_skips_local_dir_checks_for_cd_and_folder_picker() {
    let mut app = App::with_home_dir(String::new(), None);
    app.view.is_remote = true;
    let runtime_cfg = PublicRuntimeConfig {
        auto_compact_enabled: false,
        hidden_providers: vec!["gemini-web".into()],
        ..Default::default()
    };
    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: Vec::new(),
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: runtime_cfg,
        host_home_dir: Some("/home/remoteuser".into()),
        host_name: Some("archlinux".into()),
    });

    assert_eq!(
        app.view.home_dir.as_deref(),
        Some(std::path::Path::new("/home/remoteuser"))
    );
    assert_eq!(app.view.default_cwd, "/home/remoteuser");
    assert!(app.view.switcher.is_remote);
    assert!(!app.view.ui_config.auto_compact.enabled);
    assert_eq!(
        app.view.ui_config.model_effort.hidden_providers,
        vec!["gemini-web".to_string()]
    );

    let remote_rel = "~/remote-only-dir-not-on-this-machine";
    let expected = "/home/remoteuser/remote-only-dir-not-on-this-machine";

    let cd_cmds = app.dispatch_slash_command(
        SlashCommand::OpenFolder {
            path: Some(remote_rel.into()),
            worktree_slug: None,
        },
        10,
    );
    assert!(cd_cmds.is_empty());
    assert_eq!(app.view.draft().map(|d| d.cwd.as_str()), Some(expected));

    app.modal = AppModal::FolderPicker(Box::new(crate::state::modal::FolderPickerState {
        tab: crate::state::modal::FolderPickerTab::Projects,
        search_mode: true,
        query: remote_rel.into(),
        started_in_folder_mode: true,
        preserve_draft: true,
        ..Default::default()
    }));
    let fp_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
    assert!(fp_cmds.is_empty());
    assert_eq!(app.view.draft().map(|d| d.cwd.as_str()), Some(expected));

    let updated_cfg = PublicRuntimeConfig {
        auto_compact_enabled: true,
        hidden_providers: vec!["external".into()],
        ..Default::default()
    };
    let cfg_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::ConfigUpdated {
                config: updated_cfg,
            },
        },
        30,
    );
    assert!(app.view.ui_config.auto_compact.enabled);
    assert_eq!(
        app.view.ui_config.model_effort.hidden_providers,
        vec!["external".to_string()]
    );
    assert!(cfg_cmds.contains(&HubCommand::FetchUiConfig));

    let gw_cmds = app.dispatch_slash_command(
        SlashCommand::GeminiWebConfig(crate::commands::GeminiWebConfigAction::Url(
            "http://127.0.0.1:9999".into(),
        )),
        40,
    );
    assert!(gw_cmds.is_empty());
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("local operator socket"))
    );

    let sym_base = std::env::temp_dir().join(format!(
        "agy-tui-remote-draft-sym-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&sym_base);
    let real_dir = sym_base.join("real");
    let link_dir = sym_base.join("link");
    std::fs::create_dir_all(&real_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
    let link_str = link_dir.display().to_string();
    app.view.composer_editor.set_text("keep remote draft");
    let _ = app.open_draft_session_in_cwd(link_str.clone(), None, true);
    assert_eq!(app.view.composer_editor.text, "keep remote draft");
    assert_eq!(
        app.view.draft().map(|d| d.cwd.as_str()),
        Some(link_str.as_str())
    );
    let _ = std::fs::remove_dir_all(&sym_base);
}

#[test]
fn center_pane_drops_top_bar_and_shifts_copy_hitboxes_to_row_zero() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "```rust\nfn main() {}\n```".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    assert_eq!(app.view.hit_map.pane_rects[1].y, 0);
    let (copy_rect, payload) = app
        .view
        .hit_map
        .code_copy_hitboxes
        .first()
        .cloned()
        .expect("code copy hitbox");
    assert!(payload.contains("fn main() {}"));
    let cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: copy_rect.x,
            row: copy_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_100,
    );
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::CopyOsc52(p)] if p == &payload
    ));
}

#[test]
fn footer_and_quota_hud_drop_noise_show_remote_on_and_guard_compact_leading_pipe() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut s1 = sample_session("s1", 1, "Main");
    s1.margin_preview = MarginPreview {
        diag_ok: false,
        diag_errors: 2,
        watchdog_ok: false,
        ..Default::default()
    };
    let mut app = seed_app(vec![s1]);
    app.replica.quota = QuotaSnapshot {
        fetched_at_ms: 3_600_000,
        groups: vec![QuotaGroup {
            key: "gemini".into(),
            name: "Gemini".into(),
            short_name: "GEM".into(),
            buckets: vec![QuotaBucket {
                id: "gem-wk".into(),
                window: "wk".into(),
                remaining_pct: 80,
                reset_at_ms: None,
                disabled: false,
            }],
        }],
    };
    let clock_str = crate::widgets::quota_fmt::format_local_hhmm(3_600_000);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let render_panes = |app: &App, w: u16, h: u16| -> (String, String) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                3_600_000,
            ));
        })
        .unwrap();
        let center_x = out.unwrap().hit_map.slot_center.x;
        let buf = term.backend().buffer();
        let mut left_out = String::new();
        let mut main_out = String::new();
        for y in 0..buf.area.height {
            for x in 0..center_x.min(buf.area.width) {
                left_out.push_str(buf[(x, y)].symbol());
            }
            left_out.push('\n');
            for x in center_x.min(buf.area.width)..buf.area.width {
                main_out.push_str(buf[(x, y)].symbol());
            }
            main_out.push('\n');
        }
        (left_out, main_out)
    };

    let (local_left, local_screen) = render_panes(&app, 120, 30);
    assert!(local_left.contains("diag ✗2"));
    assert!(local_left.contains("!watch"));
    for forbidden in ["? for shortcuts", "diag:", "watch:", "d✓", "d✗", "w✓", "w!"] {
        assert!(
            !local_screen.contains(forbidden),
            "unexpected {forbidden:?} in:\n{local_screen}"
        );
    }
    assert!(
        !local_screen.contains(&clock_str),
        "unexpected HUD clock {clock_str:?} in:\n{local_screen}"
    );
    assert!(!local_screen.contains("remote: ON"));

    let (_, compact_screen) = render_panes(&app, 80, 10);
    let compact_footer = compact_screen.lines().last().unwrap_or("");
    assert!(
        !compact_footer.trim_start().starts_with('│'),
        "compact local footer must not start with pipe: {compact_footer:?}"
    );

    app.view.is_remote = true;
    let (_, remote_active) = render_panes(&app, 120, 30);
    assert!(
        remote_active.contains("remote: ON"),
        "expected remote: ON with active session:\n{remote_active}"
    );

    let mut empty_remote = seed_app(Vec::new());
    empty_remote.view.is_remote = true;
    let (_, remote_empty) = render_panes(&empty_remote, 120, 30);
    assert!(
        remote_empty.contains("remote: ON"),
        "expected remote: ON with no active session:\n{remote_empty}"
    );
}

#[test]
fn chat_footer_is_single_line_with_model_left_and_context_right() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let render_center_rows = |app: &App, w: u16, h: u16| -> (String, String) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                3_600_000,
            ));
        })
        .unwrap();
        let center = out.unwrap().hit_map.slot_center;
        let buf = term.backend().buffer();
        let rule_y = center.y + center.height - 2;
        let footer_y = center.y + center.height - 1;
        let rule: String = (center.x..center.x + center.width)
            .map(|x| buf[(x, rule_y)].symbol())
            .collect();
        let footer: String = (center.x..center.x + center.width)
            .map(|x| buf[(x, footer_y)].symbol())
            .collect();
        (rule, footer)
    };

    // Active session: single line below rule, model left, pw + ctx right, no repo/branch/git noise.
    let mut s1 = sample_session("s1", 1, "Main");
    s1.cwd = "/tmp/gravityzilla".to_string();
    s1.mode = PermissionMode::Auto;
    s1.model_name = "Gemini Neon".to_string();
    s1.context_tokens = 24_000;
    s1.max_context_tokens = 200_000;
    s1.git = GitSummary {
        branch: Some("main".to_string()),
        added: 2,
        modified: 3,
        ..Default::default()
    };
    let mut app = seed_app(vec![s1.clone()]);
    app.view.ui_config.auto_compact.enabled = false;
    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1.clone(),
        messages: Vec::new(),
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary {
            playwright_enabled: true,
            ..Default::default()
        },
        has_older: false,
        total_messages: 0,
        reverted_prompts: Vec::new(),
        compacted_through_msg_id: None,
    });
    let (active_rule, active_footer) = render_center_rows(&app, 120, 30);
    assert!(
        active_rule.chars().all(|c| c == '─'),
        "expected rule directly above single-line footer: {active_rule:?}"
    );
    let model_pos = active_footer
        .find("auto · Gemini Neon")
        .unwrap_or_else(|| panic!("expected model on left in footer: {active_footer:?}"));
    let pw_pos = active_footer
        .find("pw: ON │ ")
        .unwrap_or_else(|| panic!("expected pw badge before ctx: {active_footer:?}"));
    let ctx_pos = active_footer
        .find("ctx: 24k/200k (12%)")
        .unwrap_or_else(|| panic!("expected ctx on right in footer: {active_footer:?}"));
    assert!(
        model_pos < pw_pos && pw_pos < ctx_pos,
        "bad footer order: {active_footer:?}"
    );
    for forbidden in ["gravityzilla", "(main)", "+2", "~3", "draft", "no session"] {
        assert!(
            !active_footer.contains(forbidden),
            "unexpected {forbidden:?} in footer: {active_footer:?}"
        );
    }

    // Draft session (idle and submitting): model left, ctx: 0% right, no draft/starting/folder noise.
    let mut draft_app = seed_app(Vec::new());
    draft_app.open_draft_session_in_cwd("/tmp/gravityzilla".to_string(), None, false);
    if let Some(d) = draft_app.view.draft_mut() {
        d.mode = PermissionMode::Auto;
        d.model_id = Some("gemini-neon".to_string());
    }
    for submitting in [false, true] {
        if let Some(d) = draft_app.view.draft_mut() {
            d.submission_id = submitting.then_some(7);
        }
        let (draft_rule, draft_footer) = render_center_rows(&draft_app, 120, 30);
        assert!(
            draft_rule.chars().all(|c| c == '─'),
            "expected rule directly above draft footer: {draft_rule:?}"
        );
        let d_model_pos = draft_footer
            .find("auto · gemini-neon")
            .unwrap_or_else(|| panic!("expected draft model on left: {draft_footer:?}"));
        let d_ctx_pos = draft_footer
            .find("ctx: 0%")
            .unwrap_or_else(|| panic!("expected draft ctx on right: {draft_footer:?}"));
        assert!(
            d_model_pos < d_ctx_pos,
            "bad draft footer order: {draft_footer:?}"
        );
        for forbidden in ["draft", "starting…", "gravityzilla"] {
            assert!(
                !draft_footer.contains(forbidden),
                "unexpected {forbidden:?} in draft footer: {draft_footer:?}"
            );
        }
    }

    // No session: idle left, ctx: 0% right, no "no session".
    let mut empty_app = seed_app(Vec::new());
    empty_app.view.viewed_chat = crate::state::view::ViewedChat::None;
    let (empty_rule, empty_footer) = render_center_rows(&empty_app, 120, 30);
    assert!(
        empty_rule.chars().all(|c| c == '─'),
        "expected rule directly above empty footer: {empty_rule:?}"
    );
    let idle_pos = empty_footer
        .find("idle")
        .unwrap_or_else(|| panic!("expected idle on left: {empty_footer:?}"));
    let e_ctx_pos = empty_footer
        .find("ctx: 0%")
        .unwrap_or_else(|| panic!("expected ctx on right: {empty_footer:?}"));
    assert!(
        idle_pos < e_ctx_pos,
        "bad empty footer order: {empty_footer:?}"
    );
    assert!(
        !empty_footer.contains("no session"),
        "unexpected no session in footer: {empty_footer:?}"
    );

    // Narrow width: preserve full ctx readout on the right while clipping long left model label.
    let mut s_long = s1;
    s_long.model_name = "Super Long Model Name For Narrow Pane".to_string();
    let mut narrow_app = seed_app(vec![s_long]);
    narrow_app.view.ui_config.auto_compact.enabled = false;
    narrow_app.view.show_right_dock = false;
    let (narrow_rule, narrow_footer) = render_center_rows(&narrow_app, 42, 20);
    assert!(
        narrow_rule.chars().all(|c| c == '─'),
        "expected rule directly above narrow footer: {narrow_rule:?}"
    );
    assert!(
        narrow_footer.trim_end().ends_with("ctx: 24k/200k (12%)"),
        "expected full ctx intact on narrow footer: {narrow_footer:?}"
    );
    assert!(
        narrow_footer.trim_start().starts_with("auto ·"),
        "expected left model prefix clipped cleanly: {narrow_footer:?}"
    );
}

#[test]
fn local_copy_toast_coalesces_survives_bootstrap_and_expires() {
    use agy_protocol::session::ToastEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );

    app.view.push_copy_toast("hello\nworld", 1_000);
    assert_eq!(app.view.status_banner, None);
    assert!(app.replica.toast_inbox.is_empty());
    assert_eq!(app.view.local_toasts.len(), 1);

    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut toast_out = None;
    term.draw(|f| {
        toast_out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(toast_out.unwrap());
    assert!(!app.view.hit_map.toast_rects.is_empty());
    let buf = term.backend().buffer();
    let top_rows: String = (0..3)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(top_rows.contains("Copied to clipboard"), "got: {top_rows}");
    assert!(top_rows.contains("2 lines · 11 chars"), "got: {top_rows}");

    app.view.push_copy_toast("again", 1_500);
    assert_eq!(app.view.local_toasts.len(), 1);
    assert_eq!(app.view.local_toasts[0].repeat_count, 2);

    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_500);
    })
    .unwrap();
    let buf2 = term.backend().buffer();
    let top_rows2: String = (0..3)
        .flat_map(|y| (0..buf2.area.width).map(move |x| buf2[(x, y)].symbol()))
        .collect();
    assert!(top_rows2.contains("×2"), "expected ×2 badge in: {top_rows2}");

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::Toast {
                event: ToastEvent::Snapshot {
                    active: Vec::new(),
                    inbox: Vec::new(),
                },
            },
        },
        1_600,
    );
    assert_eq!(app.view.local_toasts.len(), 1);

    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 3,
        sessions: Vec::new(),
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert_eq!(app.view.local_toasts.len(), 1);

    app.flush_expired_freezes(4_499);
    assert_eq!(app.view.local_toasts.len(), 1);
    // Copying after expiry but before a tick must start a fresh toast, not revive ×3.
    app.view.push_copy_toast("fresh", 4_550);
    assert_eq!(app.view.local_toasts.len(), 1);
    assert_eq!(app.view.local_toasts[0].repeat_count, 1);
    app.flush_expired_freezes(7_600);
    assert!(app.view.local_toasts.is_empty());

    // Clicking inside an active toast must not trigger occluded code-copy hitboxes.
    let mut occluded = seed_app(vec![sample_session("s-occ", 1, "Main")]);
    if let Some(ref mut det) = occluded.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "```rust\nfn main() {}\n```".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    occluded.view.push_copy_toast("fn main() {}", 5_000);
    let mut occ_out = None;
    term.draw(|f| {
        occ_out = Some(crate::ui::render(
            f,
            &occluded.replica,
            &occluded.view,
            &occluded.modal,
            &th,
            5_000,
        ));
    })
    .unwrap();
    occluded.apply_frame_output(occ_out.unwrap());
    let (copy_rect, _) = occluded.view.hit_map.code_copy_hitboxes[0].clone();
    let click_cmds = occluded.handle_mouse_at(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: copy_rect.x,
            row: copy_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        5_050,
    );
    assert!(click_cmds.is_empty(), "toast must block click-through: {click_cmds:?}");
    assert!(!occluded.view.drag_selection.active);
}

#[test]
fn usage_modal_fits_content_on_large_and_clamps_on_tiny_terminals() {
    use agy_protocol::session::{QuotaBucket, QuotaGroup};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut s1 = sample_session("s1", 1, "Main");
    s1.context_tokens = 180_000;
    s1.max_context_tokens = 300_000;
    let mut app = seed_app(vec![s1]);
    app.view.env_thresholds.ctx_warn_pct = Some(50);
    app.view.env_thresholds.ctx_crit_pct = Some(90);
    app.replica.quota = QuotaSnapshot {
        fetched_at_ms: 1_000,
        groups: vec![
            QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "GEM".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gem-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 90,
                        reset_at_ms: None,
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "gem-wk".into(),
                        window: "wk".into(),
                        remaining_pct: 70,
                        reset_at_ms: None,
                        disabled: false,
                    },
                ],
            },
            QuotaGroup {
                key: "claude".into(),
                name: "Claude".into(),
                short_name: "CLD".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "cld-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 100,
                        reset_at_ms: None,
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "cld-wk".into(),
                        window: "wk".into(),
                        remaining_pct: 100,
                        reset_at_ms: None,
                        disabled: false,
                    },
                ],
            },
        ],
    };
    let _ = crate::reduce::action::open_usage_modal(&mut app, 1_100);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );

    let mut term_lg = Terminal::new(TestBackend::new(160, 48)).unwrap();
    let mut out_lg = None;
    term_lg
        .draw(|f| {
            out_lg = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_100,
            ));
        })
        .unwrap();
    app.apply_frame_output(out_lg.unwrap());
    let rect_lg = app.view.hit_map.usage_modal_rect.expect("large usage rect");
    assert_eq!(rect_lg.width, 62);
    assert_eq!(rect_lg.height, 16);
    let lg_buf = term_lg.backend().buffer();
    let lg_text: String = (0..lg_buf.area.height)
        .flat_map(|y| (0..lg_buf.area.width).map(move |x| lg_buf[(x, y)].symbol()))
        .collect();
    assert!(
        lg_text.contains("near threshold"),
        "expected unclipped 'near threshold' in usage modal"
    );

    let mut term_sm = Terminal::new(TestBackend::new(80, 12)).unwrap();
    let mut out_sm = None;
    term_sm
        .draw(|f| {
            out_sm = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_100,
            ));
        })
        .unwrap();
    app.apply_frame_output(out_sm.unwrap());
    let rect_sm = app.view.hit_map.usage_modal_rect.expect("tiny usage rect");
    assert!(rect_sm.height <= 10, "tiny height={}", rect_sm.height);
    assert!(!app.view.hit_map.usage_row_hitboxes.is_empty());
}

#[test]
fn board_two_app_instances_have_distinct_client_ids() {
    let a = App::with_home_dir("/tmp/proj".into(), None);
    let b = App::with_home_dir("/tmp/proj".into(), None);
    assert!(!a.view.client_id.is_empty());
    assert!(!b.view.client_id.is_empty());
    assert_ne!(a.view.client_id, b.view.client_id);
}

#[test]
fn board_rf3_margin_cache_isolation_does_not_mutate_viewed_session() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s_a = sample_session("s-a", 1, "Alpha");
    let s_b = sample_session("s-b", 2, "Beta");
    app.replica.hub_epoch = 1;
    app.replica.sessions.insert(s_a.id.clone(), s_a.clone());
    app.replica.sessions.insert(s_b.id.clone(), s_b.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s_a.id.clone());
    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s_a.clone(),
        messages: Vec::new(),
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary {
            topic: Some("Alpha goal".into()),
            ..Default::default()
        },
        has_older: false,
        total_messages: 0,
        reverted_prompts: Vec::new(),
        compacted_through_msg_id: None,
    });

    app.view.fullscreen_board = true;
    app.view.board_margin_peek_open = false;
    app.view.board_cursor_id = Some(s_b.id.clone());
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE), 1_000);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(cmds, vec![HubCommand::LoadSessionMargin(s_b.id.clone())]);

    let margin_b = MarginSummary {
        topic: Some("Beta goal".into()),
        ..Default::default()
    };
    app.replica.update_margin(&s_b.id, margin_b.clone());

    assert_eq!(
        app.replica.margin_cache.get(&s_b.id),
        Some(&(s_b.rev, margin_b))
    );
    assert_eq!(app.view.viewed_session_id(), Some(&s_a.id));
    let active_det = app.replica.active_detail.as_ref().unwrap();
    assert_eq!(active_det.summary.id, s_a.id);
    assert_eq!(active_det.full_margin.topic.as_deref(), Some("Alpha goal"));

    // Pressing m again closes peek without changing viewed_session_id.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE), 1_010);
    assert!(!app.view.board_margin_peek_open);
    assert_eq!(app.view.viewed_session_id(), Some(&s_a.id));
}

#[test]
fn board_rf4_alt_a_dialog_first_and_toggle_roundtrip() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s1 = sample_session("s-1", 1, "One");
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    app.view.composer_editor.enter_insert_mode();

    // 1. Alt+A toggles Session Board even when pending_dialogs is non-empty.
    app.replica.pending_dialogs.push(DialogRequest {
        request_id: "dlg-1".into(),
        toast_id: "toast-1".into(),
        session_id: s1.id.to_string(),
        title: "Permission".into(),
        prompt: "Allow bash?".into(),
        options: vec!["Allow".into(), "Deny".into()],
        created_at_ms: 1_000,
    });
    let open_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_000);
    assert_eq!(open_cmds, vec![HubCommand::LoadSessionMargin(s1.id.clone())]);
    assert!(app.view.fullscreen_board);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s1.id));
    assert!(app.view.composer_editor.text.is_empty());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_008);
    assert!(!app.view.fullscreen_board);

    // 2. With no pending dialogs (even while composer is in Insert mode), Alt+A opens board cleanly.
    app.replica.pending_dialogs.clear();
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_010);
    assert!(app.view.fullscreen_board);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s1.id));
    assert!(app.view.composer_editor.text.is_empty());

    // 3. Pressing Alt+A again returns to CenterComposer and closes board.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_020);
    assert!(!app.view.fullscreen_board);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
}

#[test]
fn board_focus_session_echo_suppression_and_cross_monitor() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s1 = sample_session("s-1", 1, "One");
    let s2 = sample_session("s-2", 2, "Two");
    app.replica.hub_epoch = 1;
    app.replica.last_seq = 1;
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.replica.sessions.insert(s2.id.clone(), s2.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    app.view.fullscreen_board = true;

    let self_client = app.view.client_id.clone();

    // Self-echo must be ignored.
    let cmds_self = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::FocusSession {
                session_id: s2.id.clone(),
                origin_client_id: self_client,
                focus_seq: 1,
                focus_composer: true,
            },
        },
        1_000,
    );
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
    assert!(app.view.fullscreen_board);
    assert!(!cmds_self.iter().any(|c| matches!(c, HubCommand::LoadSessionDetail(id) if id == &s2.id)));

    // Valid foreign FocusSession switches Monitor-1, closes board, and focuses CenterComposer.
    let cmds_foreign = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 3,
            payload: HubPayload::FocusSession {
                session_id: s2.id.clone(),
                origin_client_id: "monitor-2-board".into(),
                focus_seq: 5,
                focus_composer: true,
            },
        },
        1_010,
    );
    assert_eq!(app.view.last_applied_focus_seq, 5);
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));
    assert!(!app.view.fullscreen_board);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(cmds_foreign.iter().any(|c| matches!(c, HubCommand::LoadSessionDetail(id) if id == &s2.id)));

    // Stale focus_seq <= last_applied_focus_seq must be ignored.
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 4,
            payload: HubPayload::FocusSession {
                session_id: s1.id.clone(),
                origin_client_id: "monitor-2-board".into(),
                focus_seq: 5,
                focus_composer: true,
            },
        },
        1_020,
    );
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));

    // board_only (--board) instance ignores incoming FocusSession completely.
    let mut board_app = App::with_home_dir("/tmp/proj".into(), None);
    board_app.view.board_only = true;
    board_app.view.fullscreen_board = true;
    board_app.replica.hub_epoch = 1;
    board_app.replica.sessions.insert(s1.id.clone(), s1.clone());
    board_app.replica.sessions.insert(s2.id.clone(), s2.clone());
    board_app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    let _ = board_app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 10,
            payload: HubPayload::FocusSession {
                session_id: s2.id.clone(),
                origin_client_id: "other-client".into(),
                focus_seq: 99,
                focus_composer: true,
            },
        },
        1_030,
    );
    assert_eq!(board_app.view.viewed_session_id(), Some(&s1.id));
    assert!(board_app.view.fullscreen_board);
}

#[test]
fn board_vim_keymap_filter_isolation_retired_keys_and_close_vs_delete() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let mut blank = sample_session("s-blank", 1, "Blank");
    blank.message_count = 0;
    blank.touched = false;
    blank.phase = SessionPhase::Idle;
    let mut done_s = sample_session("s-done", 2, "Finished");
    done_s.phase = SessionPhase::Idle;
    done_s.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Done);
    app.replica.sessions.insert(blank.id.clone(), blank.clone());
    app.replica.sessions.insert(done_s.id.clone(), done_s.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(blank.id.clone());

    // Retired keys o, J, K, n must be no-ops.
    for ch in ['o', 'J', 'K', 'n'] {
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_000);
        assert!(cmds.is_empty(), "retired key '{ch}' should emit no commands");
        assert!(!app.modal.is_open());
        assert_eq!(app.view.board_cursor_id.as_ref(), Some(&blank.id));
    }

    // Inline /filter isolates x, d, f, p from board hotkeys.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1_010);
    assert!(app.view.board_filter_open);
    for ch in ['x', 'd', 'f', 'p'] {
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_020);
        assert!(cmds.is_empty());
        assert!(!app.modal.is_open());
    }
    assert_eq!(app.view.board_filter_editor.text, "xdfp");
    // Esc clears filter text and exits filter input.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_030);
    assert!(!app.view.board_filter_open);
    assert!(app.view.board_filter_editor.text.is_empty());

    // x on a blank session MUST emit ArchiveSession (NEVER DeleteSessionCas!), plus Margin refresh for next cursor.
    app.view.board_cursor_id = Some(blank.id.clone());
    let close_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 1_040);
    assert_eq!(
        close_cmds,
        vec![
            HubCommand::ArchiveSession(blank.id.clone()),
            HubCommand::LoadSessionMargin(done_s.id.clone()),
        ]
    );

    // u pops board_close_undo and emits UnarchiveSession.
    let undo_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 1_050);
    assert_eq!(undo_cmds, vec![HubCommand::UnarchiveSession(blank.id.clone())]);

    // X closes all Done sessions.
    let done_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT), 1_060);
    assert_eq!(
        done_cmds,
        vec![
            HubCommand::ArchiveSession(done_s.id.clone()),
            HubCommand::LoadSessionMargin(blank.id.clone()),
        ]
    );

    // d opens AppModal::ConfirmDelete (never deletes directly).
    app.view.board_cursor_id = Some(blank.id.clone());
    let del_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), 1_070);
    assert!(del_cmds.is_empty());
    assert!(matches!(app.modal, AppModal::ConfirmDelete { .. }));
}

#[test]
fn board_hierarchy_sort_pairing_and_perf() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);

    let mut root_heavy = sample_session("r-heavy", 5, "Heavy root");
    root_heavy.repo_group = "alpha".into();
    root_heavy.phase = SessionPhase::Working;
    root_heavy.triage.heavy_next = true;

    let mut root_high_dep = sample_session("r-dep", 3, "Blocker root");
    root_high_dep.repo_group = "alpha".into();
    root_high_dep.phase = SessionPhase::Working;

    let mut waiter1 = sample_session("w-1", 4, "Waiter 1");
    waiter1.repo_group = "alpha".into();
    waiter1.phase = SessionPhase::Idle;
    waiter1.triage.waiting_on.insert(root_high_dep.id.clone());

    let mut waiter2 = sample_session("w-2", 6, "Waiter 2");
    waiter2.repo_group = "alpha".into();
    waiter2.phase = SessionPhase::Idle;
    waiter2.triage.waiting_on.insert(waiter1.id.clone());

    app.replica.sessions.insert(root_heavy.id.clone(), root_heavy.clone());
    app.replica.sessions.insert(root_high_dep.id.clone(), root_high_dep.clone());
    app.replica.sessions.insert(waiter1.id.clone(), waiter1.clone());
    app.replica.sessions.insert(waiter2.id.clone(), waiter2.clone());

    let hier = crate::queries::sessions::build_board_hierarchy(&app.replica, &app.view, 1_000);
    let alpha = &hier.repos[0];
    assert_eq!(alpha.repo_key, "alpha");
    assert_eq!(hier.transitive_dependents.get(&root_high_dep.id).copied(), Some(2));
    // First subrow holds the blocker root and its primary waiter on the same row.
    assert_eq!(alpha.subrows[0].cells[1].as_ref(), Some(&root_high_dep.id));
    assert_eq!(alpha.subrows[0].cells[2].as_ref(), Some(&waiter1.id));
    assert!(alpha.connectors.iter().any(|c| matches!(
        c,
        crate::queries::sessions::BoardConnector::Horizontal { from_col: 1, to_col: 2, subrow: 0 }
    )));
    // Heavy root appears first in L-Tree order despite higher slot number.
    assert_eq!(hier.ltree_order.first(), Some(&root_heavy.id));

    // Perf check: 50 sessions + 20 DAG edges completes well under 5ms.
    let mut perf_app = App::with_home_dir("/tmp/proj".into(), None);
    for i in 0..50u16 {
        let mut s = sample_session(&format!("p-{i:02}"), i + 1, &format!("Task {i}"));
        s.repo_group = format!("repo-{}", i % 5);
        s.phase = if i % 3 == 0 {
            SessionPhase::Working
        } else {
            SessionPhase::Idle
        };
        if (10..30).contains(&i) {
            s.triage.waiting_on.insert(SessionId::from(format!("p-{:02}", i - 10)));
        }
        if i == 40 {
            s.triage.heavy_next = true;
        }
        perf_app.replica.sessions.insert(s.id.clone(), s);
    }
    let started = std::time::Instant::now();
    let perf_hier =
        crate::queries::sessions::build_board_hierarchy(&perf_app.replica, &perf_app.view, 1_000);
    let elapsed = started.elapsed();
    assert_eq!(perf_hier.repos.len(), 5);
    assert!(
        elapsed.as_millis() < 5,
        "build_board_hierarchy took {:?} (limit < 5ms)",
        elapsed
    );
}

#[test]
fn board_margin_peek_blocks_click_through_dismisses_outside_and_click_opens_chat() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let mut sa = sample_session("s-a", 1, "Alpha");
    sa.repo_group = "repo".into();
    sa.phase = SessionPhase::Idle;
    sa.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);

    let mut sb = sample_session("s-b", 2, "Beta");
    sb.repo_group = "repo".into();
    sb.phase = SessionPhase::Idle;
    // Waiting (col 2, center) ensures card B sits beneath the centered Margin Overview overlay.
    sb.triage.waiting_on.insert(sa.id.clone());

    app.replica.sessions.insert(sa.id.clone(), sa.clone());
    app.replica.sessions.insert(sb.id.clone(), sb.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(sa.id.clone());

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();

    // Default-ON Margin renders as narrow modal overlay at 108x30 with both card rects and peek rect.
    assert!(app.view.board_margin_peek_open);

    let mut hit_map = crate::state::view::UiHitMap::default();
    terminal
        .draw(|frame| {
            crate::ui::session_board::render_session_board(
                frame,
                frame.area(),
                &app.replica,
                &app.view,
                &theme,
                500,
                &mut hit_map,
            );
        })
        .unwrap();
    app.view.hit_map = hit_map;

    let peek_rect = app
        .view
        .hit_map
        .board_margin_peek_rect
        .expect("board_margin_peek_rect should be populated when peek is open");
    let b_rect = app
        .view
        .hit_map
        .board_cards
        .iter()
        .find(|(_, _, sid)| sid == &sb.id)
        .map(|(r, _, _)| *r)
        .expect("card B should be rendered");

    // Pick a point inside both peek_rect and card B if overlapping, else inside peek_rect.
    let inside_col = b_rect.x.max(peek_rect.x);
    let inside_row = b_rect.y.max(peek_rect.y);
    let overlap_x = inside_col < peek_rect.x + peek_rect.width
        && inside_col < b_rect.x + b_rect.width;
    let overlap_y = inside_row < peek_rect.y + peek_rect.height
        && inside_row < b_rect.y + b_rect.height;
    let (click_in_col, click_in_row) = if overlap_x && overlap_y {
        (inside_col, inside_row)
    } else {
        (peek_rect.x + peek_rect.width / 2, peek_rect.y + peek_rect.height / 2)
    };

    let left_down = |column: u16, row: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 1. Click inside peek overlay must NOT click through onto card B or dismiss peek.
    let cmds_inside = app.handle_mouse_at(left_down(click_in_col, click_in_row), 600);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&sa.id));
    assert!(
        !cmds_inside
            .iter()
            .any(|c| matches!(c, HubCommand::FocusSession { .. }))
    );

    // 2. Click outside peek overlay (0, 0) dismisses peek without selecting cards underneath.
    let cmds_outside = app.handle_mouse_at(left_down(0, 0), 700);
    assert!(!app.view.board_margin_peek_open);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&sa.id));
    assert!(
        !cmds_outside
            .iter()
            .any(|c| matches!(c, HubCommand::FocusSession { .. }))
    );

    // 3. Single left-click on card B opens chat immediately with focus_composer=true.
    let cmds_click = app.handle_mouse_at(left_down(b_rect.x, b_rect.y), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&sb.id));
    assert!(!app.view.fullscreen_board);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(cmds_click.iter().any(|c| matches!(
        c,
        HubCommand::FocusSession {
            session_id,
            focus_composer: true,
        } if session_id == &sb.id
    )));
    assert!(cmds_click.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(id) if id == &sb.id
    )));
}

#[test]
fn board_exit_via_alt_a_enter_or_foreign_focus_clears_margin_peek_state() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s1 = sample_session("s-1", 1, "One");
    let s2 = sample_session("s-2", 2, "Two");
    app.replica.hub_epoch = 1;
    app.replica.last_seq = 1;
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.replica.sessions.insert(s2.id.clone(), s2.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());

    // (a) Alt+Shift+B board exit preserves Margin sidebar toggle preference and resets scroll.
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_margin_peek_open = true;
    app.view.board_margin_scroll = 4;
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
        1_000,
    );
    assert!(!app.view.fullscreen_board);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_margin_scroll, 0);

    // (b) Enter open-in-chat exit preserves Margin preference and resets scroll.
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s2.id.clone());
    app.view.board_margin_peek_open = true;
    app.view.board_margin_scroll = 3;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_200);
    assert!(!app.view.fullscreen_board);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_margin_scroll, 0);

    // (c) Incoming foreign FocusSession { focus_composer: true } preserves Margin preference and resets scroll.
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_margin_peek_open = true;
    app.view.board_margin_scroll = 5;
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::FocusSession {
                session_id: s2.id.clone(),
                origin_client_id: "monitor-2-board".into(),
                focus_seq: 10,
                focus_composer: true,
            },
        },
        1_400,
    );
    assert!(!app.view.fullscreen_board);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_margin_scroll, 0);
}


#[test]
fn board_single_click_opens_unread_done_card_and_marks_read_after_exit() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s_open = sample_session("s-open", 1, "Open");
    let mut s_gamma = sample_session("s-gamma", 2, "Gamma Unread");
    s_gamma.unread_done = true;
    s_gamma.last_completed_turn_seq = 5;
    app.replica.hub_epoch = 1;
    app.replica.last_seq = 1;
    app.replica.sessions.insert(s_open.id.clone(), s_open.clone());
    app.replica.sessions.insert(s_gamma.id.clone(), s_gamma.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s_open.id.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s_open.id.clone());

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(160, 42)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();

    let gamma_rect = app
        .view
        .hit_map
        .board_cards
        .iter()
        .find(|(_, _, id)| id == &s_gamma.id)
        .map(|(r, _, _)| *r)
        .expect("gamma rendered in NeedsDecision");

    let left_down = |col: u16, row: u16| crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: col,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };

    let cmds = app.handle_mouse_at(left_down(gamma_rect.x + 1, gamma_rect.y + 1), 1_000);
    assert!(!app.view.fullscreen_board);
    assert_eq!(app.view.viewed_session_id(), Some(&s_gamma.id));
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(cmds.iter().any(|c| matches!(
        c,
        HubCommand::FocusSession {
            session_id,
            focus_composer: true,
        } if session_id == &s_gamma.id
    )));
    assert!(cmds.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(id) if id == &s_gamma.id
    )));
    assert!(!cmds.iter().any(|c| matches!(c, HubCommand::MarkRead { .. })));

    let detail_cmds = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 5,
            summary: s_gamma.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        1_040,
    );
    assert!(matches!(
        detail_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 5,
        }] if session_id == &s_gamma.id
    ));
}

#[test]
fn board_hidden_chat_suppresses_mark_read_until_board_exits() {
    use agy_protocol::triage::{BoardColumn, derive_board_column};

    let mut s1 = sample_session("s1", 1, "Unread One");
    s1.unread_done = true;
    s1.last_completed_turn_seq = 5;
    s1.last_read_seq = 0;

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    app.replica.hub_epoch = 1;
    app.replica.last_seq = 1;
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());

    // Space syncs hidden chat while keeping fullscreen_board open; detail hydration must NOT MarkRead.
    let space_cmds = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 1_000);
    assert!(app.view.fullscreen_board);
    assert!(space_cmds.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(id) if id == &s1.id
    )));
    let detail_cmds = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 5,
            summary: s1.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        1_020,
    );
    assert!(
        !detail_cmds.iter().any(|c| matches!(c, HubCommand::MarkRead { .. })),
        "hidden board must not mark read on detail hydration, got {detail_cmds:?}"
    );
    assert!(app.replica.sessions.get(&s1.id).unwrap().unread_done);
    assert_eq!(
        derive_board_column(app.replica.sessions.get(&s1.id).unwrap()),
        Some(BoardColumn::NeedsDecision)
    );

    // Live SSE SessionUpsert marking the background viewed session unread while on board emits zero MarkRead.
    let mut s1_turn2 = s1.clone();
    s1_turn2.last_completed_turn_seq = 9;
    s1_turn2.unread_done = true;
    let sse_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 9,
            payload: HubPayload::SessionUpsert { session: s1_turn2 },
        },
        1_050,
    );
    assert!(
        !sse_cmds.iter().any(|c| matches!(c, HubCommand::MarkRead { .. })),
        "hidden board must not mark read on live SSE upsert, got {sse_cmds:?}"
    );

    // Dismissing narrow board margin modal via Esc or q keeps fullscreen_board open and emits zero MarkRead.
    app.view.board_margin_peek_open = true;
    app.view.hit_map.board_margin_docked = false;
    app.view.hit_map.board_margin_peek_rect = Some(ratatui::layout::Rect::new(10, 4, 60, 14));
    let peek_esc = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_070);
    assert!(app.view.fullscreen_board);
    assert!(!app.view.board_margin_peek_open);
    assert!(peek_esc.is_empty());

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE), 1_080);
    assert!(app.view.board_margin_peek_open);
    let peek_q = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), 1_090);
    assert!(app.view.fullscreen_board);
    assert!(!app.view.board_margin_peek_open);
    assert!(peek_q.is_empty());

    // Exiting via Alt+A emits MarkRead once for the hydrated unread session.
    let alt_a_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_100);
    assert!(!app.view.fullscreen_board);
    assert!(matches!(
        alt_a_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    // Reopen and exit via Esc -> emits MarkRead once.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_110);
    assert!(app.view.fullscreen_board);
    let esc_cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_120);
    assert!(!app.view.fullscreen_board);
    assert!(matches!(
        esc_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    // Reopen and exit via q -> emits MarkRead once.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_130);
    assert!(app.view.fullscreen_board);
    let q_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), 1_140);
    assert!(!app.view.fullscreen_board);
    assert!(matches!(
        q_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    // Alt+A -> Alt+F (fullscreen_btw covers chat) emits zero MarkRead; exiting fullscreen_btw
    // via Alt+F, Esc, or Ctrl+C reveals chat and emits MarkRead once.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_142);
    let btw_open = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_143);
    assert!(!app.view.fullscreen_board);
    assert!(app.view.fullscreen_btw);
    assert!(btw_open.is_empty());
    let btw_close_alt_f = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_144);
    assert!(!app.view.fullscreen_btw);
    assert!(matches!(
        btw_close_alt_f.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_145);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_146);
    app.set_focus(FocusPane::RightDock);
    app.view.btw_editor.enter_normal_mode();
    let btw_close_esc = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_147);
    assert!(!app.view.fullscreen_btw);
    assert!(matches!(
        btw_close_esc.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_148);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_149);
    let btw_close_ctrl_c =
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_149);
    assert!(!app.view.fullscreen_btw);
    assert!(matches!(
        btw_close_ctrl_c.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 9,
        }] if session_id == &s1.id
    ));

    // Reopen and exit via foreign FocusSession { focus_composer: true } onto already-hydrated session.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_150);
    assert!(app.view.fullscreen_board);
    let focus_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 10,
            payload: HubPayload::FocusSession {
                session_id: s1.id.clone(),
                origin_client_id: "monitor-2-board".into(),
                focus_seq: 10,
                focus_composer: true,
            },
        },
        1_160,
    );
    assert!(!app.view.fullscreen_board);
    assert!(
        !focus_cmds.iter().any(|c| matches!(c, HubCommand::LoadSessionDetail(_))),
        "already-hydrated session should not re-hydrate on FocusSession, got {focus_cmds:?}"
    );
    assert!(matches!(
        focus_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 10,
        }] if session_id == &s1.id
    ));

    // Once marked read, reopening and exiting Alt+A emits zero MarkRead.
    let s1_mut = app.replica.sessions.get_mut(&s1.id).unwrap();
    s1_mut.unread_done = false;
    s1_mut.last_read_seq = 10;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_170);
    let already_read_exit =
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 1_180);
    assert!(!app.view.fullscreen_board);
    assert!(already_read_exit.is_empty());
}

#[test]
fn board_only_single_click_syncs_focus_without_hydrating_or_marking_read() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut s1 = sample_session("s1", 1, "Unread Board Only");
    s1.unread_done = true;
    s1.last_completed_turn_seq = 5;
    s1.last_read_seq = 0;

    let mut board_app = App::with_home_dir("/tmp/proj".into(), None);
    board_app.view.board_only = true;
    board_app.view.fullscreen_board = true;
    board_app.replica.hub_epoch = 1;
    board_app.replica.last_seq = 1;
    board_app.replica.sessions.insert(s1.id.clone(), s1.clone());
    board_app.view.board_cursor_id = Some(s1.id.clone());

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(160, 42)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(
            f,
            &board_app.replica,
            &board_app.view,
            &board_app.modal,
            &theme,
            1_000,
        );
        board_app.view.hit_map = out.hit_map;
    })
    .unwrap();

    let s1_rect = board_app
        .view
        .hit_map
        .board_cards
        .iter()
        .find(|(_, _, id)| id == &s1.id)
        .map(|(r, _, _)| *r)
        .expect("s1 card rendered");

    let click_cmds = board_app.handle_mouse_at(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: s1_rect.x + 1,
            row: s1_rect.y + 1,
            modifiers: crossterm::event::KeyModifiers::NONE,
        },
        1_000,
    );
    assert!(board_app.view.fullscreen_board);
    assert!(matches!(
        click_cmds.as_slice(),
        [HubCommand::FocusSession {
            session_id,
            focus_composer: true,
        }] if session_id == &s1.id
    ));

    // Subsequent SSE updates and reconnect bootstrap on --board never hydrate or MarkRead.
    let mut s1_turn2 = s1.clone();
    s1_turn2.last_completed_turn_seq = 8;
    let sse_cmds = board_app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 8,
            payload: HubPayload::SessionUpsert { session: s1_turn2.clone() },
        },
        1_050,
    );
    assert!(!sse_cmds.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(_) | HubCommand::MarkRead { .. }
    )));

    let boot_cmds = board_app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 9,
        sessions: vec![s1_turn2],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert!(!boot_cmds.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(_) | HubCommand::MarkRead { .. }
    )));

    // Paired non-board chat window receiving FocusSession closes board, hydrates, and marks read.
    let mut chat_app = App::with_home_dir("/tmp/proj".into(), None);
    chat_app.view.fullscreen_board = true;
    chat_app.replica.hub_epoch = 1;
    chat_app.replica.last_seq = 1;
    chat_app.replica.sessions.insert(s1.id.clone(), s1.clone());
    let focus_cmds = chat_app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::FocusSession {
                session_id: s1.id.clone(),
                origin_client_id: board_app.view.client_id.clone(),
                focus_seq: 1,
                focus_composer: true,
            },
        },
        1_100,
    );
    assert!(!chat_app.view.fullscreen_board);
    assert!(focus_cmds.iter().any(|c| matches!(
        c,
        HubCommand::LoadSessionDetail(id) if id == &s1.id
    )));
    let detail_cmds = chat_app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 5,
            summary: s1.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        1_120,
    );
    assert!(matches!(
        detail_cmds.as_slice(),
        [HubCommand::MarkRead {
            session_id,
            up_to_seq: 5,
        }] if session_id == &s1.id
    ));
}

#[test]
fn board_visual_selection_lock_paired_and_ltree() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let mut s1 = sample_session("s1", 1, "Later 1");
    s1.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);
    let mut s2 = sample_session("s2", 2, "Later 2");
    s2.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);
    let mut s3 = sample_session("s3", 3, "Later 3");
    s3.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);
    let mut p1 = sample_session("p1", 4, "Parked 1");
    p1.lifecycle = agy_protocol::session::LifecycleState::Active {
        slot_number: Some(4),
        parked: true,
    };
    let mut p2 = sample_session("p2", 5, "Parked 2");
    p2.lifecycle = agy_protocol::session::LifecycleState::Active {
        slot_number: Some(5),
        parked: true,
    };
    let mut r1 = sample_session("r1", 6, "Running 1");
    r1.phase = agy_protocol::session::SessionPhase::Working;

    for s in [&s1, &s2, &s3, &p1, &p2, &r1] {
        app.replica.sessions.insert(s.id.clone(), s.clone());
    }
    app.view.fullscreen_board = true;
    app.view.board_show_parked = false;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_visual.toggle(s1.id.0.clone());
    app.view.board_cursor_id = Some(s3.id.clone());

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(160, 42)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();

    fn bar_fg(term: &Terminal<TestBackend>, hit_map: &crate::state::view::UiHitMap, id: &SessionId) -> ratatui::style::Color {
        let rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, cid)| cid == id)
            .map(|(r, _, _)| *r)
            .expect("card rendered");
        term.backend().buffer()[(rect.x, rect.y)].fg
    }

    fn bar_bg(term: &Terminal<TestBackend>, hit_map: &crate::state::view::UiHitMap, id: &SessionId) -> ratatui::style::Color {
        let rect = hit_map
            .board_cards
            .iter()
            .find(|(_, _, cid)| cid == id)
            .map(|(r, _, _)| *r)
            .expect("card rendered");
        term.backend().buffer()[(rect.x, rect.y)].bg
    }

    // PairedColumns (Active only): s1..=s3 selected in Later; s2 gets visual accent, r1 stays calm Spotlight, parked hidden.
    assert_eq!(
        bar_fg(&term, &app.view.hit_map, &s2.id),
        theme.tone_color(crate::theme::SemanticTone::AccentSecondary)
    );
    assert_eq!(
        bar_fg(&term, &app.view.hit_map, &r1.id),
        crate::theme::to_ratatui_color(theme.palette.rule_fg)
    );
    assert!(
        !app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, cid)| cid == &p1.id)
    );

    // Parked-only Grid range selection when board_show_parked is true.
    app.view.board_show_parked = true;
    app.view.board_visual.clear();
    app.view.board_cursor_id = Some(p1.id.clone());
    app.view.board_visual.toggle(p1.id.0.clone());
    app.view.board_cursor_id = Some(p2.id.clone());
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    assert_eq!(
        bar_fg(&term, &app.view.hit_map, &p1.id),
        theme.tone_color(crate::theme::SemanticTone::AccentSecondary)
    );
    assert_eq!(
        bar_bg(&term, &app.view.hit_map, &p2.id),
        theme.tone_color(crate::theme::SemanticTone::AccentPrimary)
    );
    assert!(
        !app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, cid)| cid == &s1.id)
    );

    // LTree mode (Active): visual selection walks ltree_order across all visible cards.
    app.view.board_show_parked = false;
    app.view.board_view_mode = crate::state::view::BoardViewMode::LTree;
    app.view.board_visual.clear();
    let hier = crate::queries::sessions::build_board_hierarchy(&app.replica, &app.view, 1_000);
    let first = hier.ltree_order.first().unwrap().clone();
    let mid = hier.ltree_order[1].clone();
    let last = hier.ltree_order.last().unwrap().clone();
    app.view.board_cursor_id = Some(first.clone());
    app.view.board_visual.toggle(first.0.clone());
    app.view.board_cursor_id = Some(last.clone());
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    assert_eq!(
        bar_fg(&term, &app.view.hit_map, &mid),
        theme.tone_color(crate::theme::SemanticTone::AccentSecondary)
    );
}

#[test]
fn board_rf1_unclipped_keyboard_nav_g_and_visual_batch() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    for i in 1..=10u16 {
        let mut later = sample_session(&format!("l{i}"), i, &format!("Later {i}"));
        later.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);
        app.replica.sessions.insert(later.id.clone(), later);

        let mut running = sample_session(&format!("r{i}"), 10 + i, &format!("Running {i}"));
        running.phase = agy_protocol::session::SessionPhase::Working;
        app.replica.sessions.insert(running.id.clone(), running);
    }
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(SessionId::from("l1"));

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(140, 16)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
            app.view.hit_map = out.hit_map;
        })
        .unwrap();
    };

    render_once(&mut term, &mut app);
    // Short 140x16 viewport cannot fit all 10 stacked cards.
    assert!(
        !app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, id)| id.as_str() == "l10"),
        "l10 should start off-screen below viewport bottom"
    );

    // Pressing j 9 times navigates past viewport bottom all the way to l10.
    for _ in 0..9 {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_000);
    }
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("l10"));
    render_once(&mut term, &mut app);
    assert!(
        app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, id)| id.as_str() == "l10"),
        "rendering after j to l10 must auto-scroll l10 into viewport"
    );

    // h from off-screen l10 moves to off-screen neighbor r10.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("r10"));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("l10"));

    // g jumps to l1; G jumps directly from l1 to off-screen l10.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("l1"));
    render_once(&mut term, &mut app);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("l10"));

    // Visual range from l1 to off-screen l8 batch-patches all 8 cards identically.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 1_000);
    render_once(&mut term, &mut app);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), 1_000);
    for _ in 0..7 {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_000);
    }
    assert_eq!(app.view.board_cursor_id.as_ref().map(|s| s.as_str()), Some("l8"));
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT), 1_000);
    let patched: Vec<String> = cmds
        .into_iter()
        .filter_map(|c| match c {
            HubCommand::PatchTriage { session_id, .. } => Some(session_id.0),
            _ => None,
        })
        .collect();
    assert_eq!(
        patched,
        vec!["l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8"]
    );
}

#[test]
fn board_rf2_fullscreen_btw_mutual_exclusion_and_board_only() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s1 = sample_session("s1", 1, "One");
    let s2 = sample_session("s2", 2, "Two");
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.replica.sessions.insert(s2.id.clone(), s2.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_margin_peek_open = true;
    app.view.board_margin_scroll = 5;
    app.view.board_filter_open = true;
    app.view.board_visual.toggle(s1.id.0.clone());

    // Trigger fullscreen_btw via Alt+F (Board Leader 'f' now toggles [1ST]).
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_050);
    assert!(app.view.fullscreen_btw);
    assert!(!app.view.fullscreen_board);
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_margin_scroll, 0);
    assert!(!app.view.board_filter_open);
    assert!(!app.view.board_visual.is_active());

    // Pressing j/x while fullscreen_btw is open must NOT drive the hidden board.
    let cursor_before = app.view.board_cursor_id.clone();
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_080);
    assert_eq!(app.view.board_cursor_id, cursor_before);
    let cmds_x = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 1_100);
    assert!(!cmds_x.iter().any(|c| matches!(c, HubCommand::ArchiveSession(_))));

    // Pressing Alt+A while fullscreen_btw is true clears fullscreen_btw and opens Board.
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
        1_150,
    );
    assert!(app.view.fullscreen_board);
    assert!(!app.view.fullscreen_btw);

    // Exiting Board with Esc must also clear board_margin_scroll.
    app.view.board_margin_scroll = 5;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_170);
    assert!(!app.view.fullscreen_board);
    assert_eq!(app.view.board_margin_scroll, 0);

    // Re-open Board and check board_only ignores fullscreen_btw toggle.
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
        1_200,
    );
    app.view.board_only = true;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT), 1_250);
    assert!(!app.view.fullscreen_btw);
    assert!(app.view.fullscreen_board);
}

#[test]
fn board_rf2_mouse_wheel_detaches_scroll_follow_until_keyboard_move() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    for i in 1..=10u16 {
        let mut s = sample_session(&format!("l{i}"), i, &format!("Later {i}"));
        s.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);
        app.replica.sessions.insert(s.id.clone(), s);
    }
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(SessionId::from("l1"));

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(140, 16)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
            app.view.hit_map = out.hit_map;
        })
        .unwrap();
    };

    // Pressing g must reset scroll_y to 0 even when top card l1 is already in viewport.
    app.view.board_scroll_y = 1;
    app.view.board_scroll_follow_cursor = false;
    render_once(&mut term, &mut app);
    assert_eq!(app.view.hit_map.board_rendered_scroll_y, 1);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 990);
    render_once(&mut term, &mut app);
    assert_eq!(
        app.view.hit_map.board_rendered_scroll_y, 0,
        "g must reset scroll_y to 0 to reveal top repo header"
    );
    assert!(app.view.board_scroll_follow_cursor);

    let scroll_down = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 20,
        row: 8,
        modifiers: KeyModifiers::NONE,
    };
    for _ in 0..4 {
        let _ = app.handle_mouse_at(scroll_down, 1_000);
    }
    assert!(!app.view.board_scroll_follow_cursor);
    assert!(app.view.board_scroll_y > 0);
    let scrolled_y = app.view.board_scroll_y;

    // Re-rendering keeps l1 scrolled out of view while detached.
    render_once(&mut term, &mut app);
    assert_eq!(app.view.board_scroll_y, scrolled_y);
    assert!(
        !app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, id)| id.as_str() == "l1"),
        "mouse-scrolled board must not snap back to off-screen cursor l1"
    );

    // Keyboard cursor move re-enables scroll follow and snaps cursor into view.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_050);
    assert!(app.view.board_scroll_follow_cursor);
    render_once(&mut term, &mut app);
    assert!(
        app.view
            .hit_map
            .board_cards
            .iter()
            .any(|(_, _, id)| id.as_str() == "l2"),
        "keyboard move must snap cursor l2 back into viewport"
    );

    // Jumping to bottom with G and scrolling UP 1 notch must step from rendered scroll, not 0.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), 1_100);
    render_once(&mut term, &mut app);
    let bottom_scroll = app.view.hit_map.board_rendered_scroll_y;
    assert!(bottom_scroll > 6, "expected bottom_scroll > 6, got {bottom_scroll}");
    let scroll_up = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: 20,
        row: 8,
        modifiers: KeyModifiers::NONE,
    };
    let _ = app.handle_mouse_at(scroll_up, 1_150);
    render_once(&mut term, &mut app);
    assert_eq!(
        app.view.hit_map.board_rendered_scroll_y,
        bottom_scroll - 3,
        "ScrollUp after G must step by 3 from rendered viewport instead of jumping to 0"
    );
}

#[test]
fn board_rf4c_bootstrap_epoch_resets_focus_seq_and_margin_cache() {
    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let mut s1 = sample_session("s1", 1, "One");
    s1.rev = 1;
    let mut s2 = sample_session("s2", 2, "Two");
    s2.rev = 2;
    let mut s3 = sample_session("s3", 3, "Three");
    s3.rev = 1;

    let make_boot = |hub_epoch: u64, sessions: Vec<SessionSummaryLite>| BootstrapResponse {
        hub_epoch,
        snapshot_seq: 10,
        sessions,
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    };

    let _ = app.apply_bootstrap(make_boot(1, vec![s1.clone(), s2.clone(), s3.clone()]));
    app.view.last_applied_focus_seq = 5;
    app.replica
        .margin_cache
        .insert(s1.id.clone(), (1, agy_protocol::session::MarginSummary::default()));
    app.replica
        .margin_cache
        .insert(s2.id.clone(), (2, agy_protocol::session::MarginSummary::default()));
    app.replica
        .margin_cache
        .insert(s3.id.clone(), (1, agy_protocol::session::MarginSummary::default()));

    // Same epoch: keeps s1 (same rev), drops s2 (stale rev 2 -> 3) and s3 (deleted).
    let mut s2_new = s2.clone();
    s2_new.rev = 3;
    let _ = app.apply_bootstrap(make_boot(1, vec![s1.clone(), s2_new]));
    assert_eq!(app.view.last_applied_focus_seq, 5);
    assert!(app.replica.margin_cache.contains_key(&s1.id));
    assert!(!app.replica.margin_cache.contains_key(&s2.id));
    assert!(!app.replica.margin_cache.contains_key(&s3.id));

    // New epoch: resets last_applied_focus_seq to 0 and clears margin_cache.
    let _ = app.apply_bootstrap(make_boot(2, vec![s1.clone()]));
    assert_eq!(app.view.last_applied_focus_seq, 0);
    assert!(app.replica.margin_cache.is_empty());

    // Post-restart FocusSession { focus_seq: 1 } is now applied.
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 2,
            seq: 11,
            payload: HubPayload::FocusSession {
                session_id: s1.id.clone(),
                origin_client_id: "other-monitor".to_string(),
                focus_composer: true,
                focus_seq: 1,
            },
        },
        2_000,
    );
    assert_eq!(app.view.last_applied_focus_seq, 1);
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
}

#[test]
fn board_rf5_session_removed_cleanup_and_ansi_sanitization() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::with_home_dir("/tmp/proj".into(), None);
    let s1 = sample_session("s1", 1, "Only");
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_margin_peek_open = true;
    app.view.board_visual.toggle(s1.id.0.clone());
    app.view.board_close_undo.push(vec![s1.id.clone()]);

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: app.replica.hub_epoch,
            seq: app.replica.last_seq + 1,
            payload: HubPayload::SessionRemoved {
                session_id: s1.id.to_string(),
            },
        },
        1_500,
    );
    assert!(app.view.board_close_undo.is_empty());
    assert!(!app.view.board_visual.is_active());
    assert!(app.view.board_margin_peek_open);
    assert_eq!(app.view.board_margin_scroll, 0);

    // ANSI sanitization for repo_group, fallback blocker ID, and fallback cursor ID.
    let mut dirty = sample_session("\x1b[31mid", 2, "Dirty");
    dirty.repo_group = "\x1b]52;c;evil\x07repo".to_string();
    dirty.cwd = String::new();
    dirty.triage.waiting_on.insert(SessionId::from("\x1b[31mblk"));
    app.replica.sessions.insert(dirty.id.clone(), dirty.clone());
    app.view.board_cursor_id = Some(SessionId::from("\x1b[31mcur"));
    app.view.board_margin_peek_open = true;

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    for mode in [
        crate::state::view::BoardViewMode::PairedColumns,
        crate::state::view::BoardViewMode::LTree,
    ] {
        app.view.board_view_mode = mode;
        let width = if mode == crate::state::view::BoardViewMode::LTree { 84 } else { 140 };
        let mut term = Terminal::new(TestBackend::new(width, 30)).unwrap();
        term.draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 2_000);
        })
        .unwrap();
        for y in 0..term.backend().buffer().area.height {
            for x in 0..term.backend().buffer().area.width {
                let sym = term.backend().buffer()[(x, y)].symbol();
                assert!(
                    !sym.contains('\x1b') && !sym.contains('\x07'),
                    "control byte leaked in {mode:?} at ({x},{y}): {sym:?}"
                );
            }
        }
    }
}

#[test]
fn esc_is_strictly_vim_only_while_alt_c_leader_and_slash_cancel_task() {
    use crate::widgets::word_edit::VimMode;
    use ratatui::{Terminal, backend::TestBackend};

    let mut s1 = sample_session("s1", 1, "Working");
    s1.phase = SessionPhase::Working;
    let mut app = seed_app(vec![s1.clone()]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.btw_tabs[0].working = true;
    }

    // 1. Esc in composer Insert (empty & non-empty) and Normal never emits CancelTurn.
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Insert);
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_000);
    assert!(cmds.is_empty(), "empty Insert Esc must not cancel turn: {cmds:?}");
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);

    let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_010);
    assert!(cmds.is_empty(), "empty Normal Esc must not cancel turn: {cmds:?}");

    app.view.composer_editor.enter_insert_mode();
    app.view.composer_editor.set_text("draft reply");
    app.view.composer_editor.cursor = 5;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_020);
    assert!(cmds.is_empty(), "non-empty Insert Esc must not cancel turn: {cmds:?}");
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text, "draft reply");

    // 2. Esc in /btw Insert and Normal on a working /btw tab never emits AbortTab.
    app.view.show_right_dock = true;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Btw;
    app.view.focus = FocusPane::RightDock;
    app.view.btw_editor.enter_insert_mode();
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_030);
    assert!(cmds.is_empty(), "/btw Insert Esc must not abort tab: {cmds:?}");
    assert_eq!(app.view.btw_editor.vim_mode(), VimMode::Normal);
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_040);
    assert!(cmds.is_empty(), "/btw Normal Esc must not abort tab: {cmds:?}");
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // 3. Alt+C on Working and WaitingInput preserves draft, cursor, and Vim mode (Insert & Normal).
    app.view.focus = FocusPane::CenterComposer;
    app.view.composer_editor.set_text("keep my draft");
    app.view.composer_editor.cursor = 4;
    app.view.composer_editor.enter_normal_mode();
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_050);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())]);
    assert_eq!(app.view.composer_editor.text, "keep my draft");
    assert_eq!(app.view.composer_editor.cursor, 4);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.status_banner.as_deref(), Some("Stopping task..."));

    app.replica.sessions.get_mut(&s1.id).unwrap().phase = SessionPhase::WaitingInput;
    app.view.composer_editor.enter_insert_mode();
    app.view.composer_editor.cursor = 7;
    app.view.status_banner = None;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_060);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())]);
    assert_eq!(app.view.composer_editor.text, "keep my draft");
    assert_eq!(app.view.composer_editor.cursor, 7);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Insert);
    assert_eq!(app.view.status_banner.as_deref(), Some("Stopping task..."));

    // 4. Alt+C on Idle with queued prompts cancels; truly idle shows banner with no command.
    app.replica.sessions.get_mut(&s1.id).unwrap().phase = SessionPhase::Idle;
    app.replica.sessions.get_mut(&s1.id).unwrap().queued_prompts = vec!["queued-1".into()];
    app.view.status_banner = None;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_070);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())]);
    assert_eq!(app.view.status_banner.as_deref(), Some("Stopping task..."));

    app.replica.sessions.get_mut(&s1.id).unwrap().queued_prompts.clear();
    app.view.status_banner = None;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_080);
    assert!(cmds.is_empty());
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("No running task to stop.")
    );

    // 5. Alt+C in /btw (dock & fullscreen) aborts working /btw tab; falls through when /btw is idle.
    app.replica.sessions.get_mut(&s1.id).unwrap().phase = SessionPhase::Working;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Btw;
    app.view.focus = FocusPane::RightDock;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_090);
    assert_eq!(
        cmds,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::AbortTab {
                tab_id: "btw-1".into(),
            },
        }]
    );
    assert_eq!(app.view.status_banner.as_deref(), Some("Stopping /btw..."));

    app.view.focus = FocusPane::CenterComposer;
    app.view.fullscreen_btw = true;
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_100);
    assert_eq!(
        cmds,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::AbortTab {
                tab_id: "btw-1".into(),
            },
        }]
    );

    if let Some(ref mut det) = app.replica.active_detail {
        det.btw_tabs[0].working = false;
    }
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_110);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())]);
    app.view.fullscreen_btw = false;

    // 6. Alt+C works from LeftSessions and RightDock (Margin); suppressed on fullscreen board and modals.
    app.view.focus = FocusPane::LeftSessions;
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_120),
        vec![HubCommand::CancelTurn(s1.id.clone())]
    );
    app.view.focus = FocusPane::RightDock;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Margin;
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_130),
        vec![HubCommand::CancelTurn(s1.id.clone())]
    );
    app.view.focus = FocusPane::CenterComposer;
    app.view.fullscreen_board = true;
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_140)
            .is_empty()
    );
    app.view.fullscreen_board = false;

    app.modal = AppModal::KeymapHelp;
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_150)
            .is_empty()
    );

    // 7. Rebinding cancel_turn fires on new chord and ignores Alt+C.
    app.modal = AppModal::None;
    app.view.ui_config.keymaps.cancel_turn = "ctrl+x".into();
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), 1_160)
            .is_empty()
    );
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL), 1_170),
        vec![HubCommand::CancelTurn(s1.id.clone())]
    );
    app.view.ui_config.keymaps.cancel_turn = "alt+c".into();

    // 8. Leader Alt+Space -> c cancels task, suppressed on fullscreen board.
    app.modal = AppModal::Leader { group_filter: None };
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), 1_180);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())]);

    app.view.fullscreen_board = true;
    app.modal = AppModal::Leader { group_filter: None };
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), 1_190)
            .is_empty()
    );
    app.view.fullscreen_board = false;

    // 9. Far-right leader rail (120x30), centered Leader overlay (100x30), and KeymapHelp render without clipping.
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    app.modal = AppModal::Leader { group_filter: None };
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_200);
    })
    .unwrap();
    let leader_buf = term.backend().buffer();
    let leader_screen: String = (0..leader_buf.area.height)
        .flat_map(|y| (0..leader_buf.area.width).map(move |x| leader_buf[(x, y)].symbol()))
        .collect();
    assert!(leader_screen.contains("Stop task"), "Far-right leader rail missing Stop task");

    let mut narrow_term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    narrow_term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_205);
    })
    .unwrap();
    let narrow_buf = narrow_term.backend().buffer();
    let narrow_screen: String = (0..narrow_buf.area.height)
        .flat_map(|y| (0..narrow_buf.area.width).map(move |x| narrow_buf[(x, y)].symbol()))
        .collect();
    assert!(narrow_screen.contains("Stop task"), "Centered leader overlay missing Stop task");
    assert!(narrow_screen.contains("View media"), "Centered leader overlay clipped last line");

    app.modal = AppModal::KeymapHelp;
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_210);
    })
    .unwrap();
    let help_buf = term.backend().buffer();
    let help_screen: String = (0..help_buf.area.height)
        .flat_map(|y| (0..help_buf.area.width).map(move |x| help_buf[(x, y)].symbol()))
        .collect();
    assert!(help_screen.contains("Stop task:"), "KeymapHelp missing Stop task label");
    assert!(help_screen.contains("alt+c (/stop)"), "KeymapHelp missing alt+c (/stop)");
    assert!(help_screen.contains("Esc close"), "KeymapHelp clipped Esc close footer");

    // 10. /stop and /cancel slash commands dispatch CancelTurn when running and banner when idle.
    app.modal = AppModal::None;
    for raw in ["/stop", "/cancel"] {
        app.view.status_banner = None;
        app.replica.sessions.get_mut(&s1.id).unwrap().phase = SessionPhase::Working;
        app.view.composer_editor.set_text(raw);
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_220);
        assert_eq!(cmds, vec![HubCommand::CancelTurn(s1.id.clone())], "{raw} failed while Working");
        assert_eq!(app.view.status_banner.as_deref(), Some("Stopping task..."));

        app.view.status_banner = None;
        app.replica.sessions.get_mut(&s1.id).unwrap().phase = SessionPhase::Idle;
        app.view.composer_editor.set_text(raw);
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_230);
        assert!(cmds.is_empty(), "{raw} must not cancel when Idle");
        assert_eq!(
            app.view.status_banner.as_deref(),
            Some("No running task to stop.")
        );
    }
}

#[test]
fn leader_always_opens_centered_popup_in_chat_and_board() {
    use ratatui::{Terminal, backend::TestBackend};

    let s1 = sample_session("s1", 1, "Alpha");
    let mut app = seed_app(vec![s1.clone()]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(160, 40)).unwrap();
    let render_screen = |term: &mut Terminal<TestBackend>, app: &mut App| -> String {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
        let buf = term.backend().buffer();
        let mut txt = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                txt.push_str(buf[(x, y)].symbol());
            }
            txt.push('\n');
        }
        txt
    };

    app.view.leader_pinned = true;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_000);
    assert!(app.modal.is_leader());
    let chat_txt = render_screen(&mut term, &mut app);
    let chat_rect = app.view.hit_map.leader_modal_rect.expect("chat leader rect");
    assert!(chat_rect.width <= 60, "width={}", chat_rect.width);
    assert!(chat_rect.height <= 26, "height={}", chat_rect.height);
    assert!(chat_txt.contains("Triage"), "left sidebar should stay visible");
    assert!(chat_txt.contains("Session board"));
    assert!(chat_txt.contains("Toggle left"));
    assert!(chat_txt.contains("Full /btw"));
    assert!(chat_txt.contains("Toggle right"));

    // Outside click dismisses centered Leader popup.
    let _ = app.handle_mouse_at(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        1_005,
    );
    assert!(!app.modal.is_leader());

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_010);
    let _ = render_screen(&mut term, &mut app);
    let board_hit = app
        .view
        .hit_map
        .leader_hitboxes
        .iter()
        .find(|(_, ev)| ev.code == KeyCode::Char('B'))
        .map(|(r, _)| *r)
        .expect("Session board hitbox");
    let _ = app.handle_mouse_at(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: board_hit.x,
            row: board_hit.y,
            modifiers: KeyModifiers::NONE,
        },
        1_020,
    );
    assert!(app.view.fullscreen_board);
    assert!(!app.modal.is_leader());

    let board_txt = render_screen(&mut term, &mut app);
    assert!(!board_txt.contains("Alt+A chat"));
    assert!(!board_txt.contains("h/j/k/l move"));
    assert!(board_txt.contains("Alt+Space keys"));

    // Pressing 'q' in Board Leader dismisses modal without quitting TUI.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_025);
    let q_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), 1_026);
    assert!(q_cmds.is_empty());
    assert!(!app.should_quit);
    assert!(!app.modal.is_leader());

    // Active board_filter_open must not hijack Board Leader action keys.
    app.view.board_filter_open = true;
    app.view.board_filter_editor.clear();
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_030);
    let b_leader_txt = render_screen(&mut term, &mut app);
    let b_rect = app.view.hit_map.leader_modal_rect.expect("board leader rect");
    assert!(b_rect.width <= 60, "width={}", b_rect.width);
    assert!(b_rect.height <= 26, "height={}", b_rect.height);
    assert!(b_leader_txt.contains("Keys · Session Board"));
    assert!(b_leader_txt.contains("Toggle [1ST]"));

    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 1_040);
    assert!(!app.modal.is_leader());
    assert!(!app.view.board_filter_open);
    assert!(app.view.board_filter_editor.text.is_empty());
    assert!(cmds.iter().any(|c| matches!(
        c,
        HubCommand::PatchTriage { session_id, req }
            if session_id == &s1.id && req.heavy_next == Some(true)
    )));
}

#[test]
fn board_margin_peek_fits_content_uses_modal_rule_bg_and_dedupes_prompt() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut s1 = sample_session("s1", 1, "Explain content-fitted modals");
    s1.rev = 2;
    let prompt = "Reply with 3 short bullets on why content-fitted modals beat…";
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.margin_cache.insert(
        s1.id.clone(),
        (
            2,
            MarginSummary {
                topic: Some(prompt.into()),
                sess_summary: Some(prompt.into()),
                ask: Some(prompt.into()),
                ..Default::default()
            },
        ),
    );
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.board_margin_peek_open = true;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(108, 36)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    let rect = app
        .view
        .hit_map
        .board_margin_peek_rect
        .expect("peek rect");
    assert!(rect.width <= 72, "width={}", rect.width);
    assert!(rect.height <= 12, "height={}", rect.height);
    let buf = term.backend().buffer();
    let mut modal_txt = String::new();
    let mut found_rule = false;
    let modal_bg = crate::theme::to_ratatui_color(th.palette.modal_bg);
    for y in (rect.y + 1)..(rect.y + rect.height - 1) {
        for x in (rect.x + 1)..(rect.x + rect.width - 1) {
            let cell = &buf[(x, y)];
            modal_txt.push_str(cell.symbol());
            if cell.symbol() == "─" && y < rect.y + rect.height - 3 {
                found_rule = true;
                assert_eq!(cell.bg, modal_bg, "divider at ({x},{y}) must use modal_bg");
            }
        }
        modal_txt.push('\n');
    }
    assert!(found_rule, "expected internal divider rule");
    assert!(modal_txt.contains("Explain content-fitted modals"));
    assert_eq!(
        modal_txt.matches(prompt).count(),
        1,
        "repeated prompt should appear once:\n{modal_txt}"
    );

    // Empty margin telemetry stays compact (<= 56 x <= 12).
    app.replica.margin_cache.clear();
    app.replica.active_detail = None;
    let mut out2 = None;
    term.draw(|f| {
        out2 = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    let empty_rect = out2
        .unwrap()
        .hit_map
        .board_margin_peek_rect
        .expect("empty peek rect");
    assert!(empty_rect.width <= 56, "empty width={}", empty_rect.width);
    assert!(empty_rect.height <= 12, "empty height={}", empty_rect.height);
}

#[test]
fn board_syncs_cursor_on_open_pads_cards_styles_1st_and_trims_ltree_tag() {
    use ratatui::{Terminal, backend::TestBackend};

    let s1 = sample_session("s1", 1, "First session");
    let mut s2 = sample_session(
        "s2",
        2,
        "A very long descriptive session title for right padding check",
    );
    s2.triage.heavy_next = true;
    s2.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Later);

    let mut app = seed_app(vec![s1.clone(), s2.clone()]);
    app.view.board_cursor_id = Some(s1.id.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s2.id.clone());
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
        1_000,
    );
    assert!(app.view.fullscreen_board);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s2.id));

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());
    let s2_rect = app
        .view
        .hit_map
        .board_cards
        .iter()
        .find(|(_, _, id)| id == &s2.id)
        .map(|(r, _, _)| *r)
        .expect("s2 card rendered");
    let buf = term.backend().buffer();
    let right_x = s2_rect.x + s2_rect.width - 1;
    for y in s2_rect.y..(s2_rect.y + s2_rect.height) {
        assert_eq!(buf[(right_x, y)].symbol(), " ", "missing 1-col right pad at row {y}");
    }
    let row0: String = (s2_rect.x..s2_rect.x + s2_rect.width)
        .map(|x| buf[(x, s2_rect.y)].symbol())
        .collect();
    let byte_off = row0.find("[1ST]").expect("[1ST] rendered on open card");
    let first_off = unicode_width::UnicodeWidthStr::width(&row0[..byte_off]) as u16;
    let first_cell = &buf[(s2_rect.x + first_off, s2_rect.y)];
    assert_eq!(first_cell.symbol(), "[");
    assert_eq!(
        first_cell.bg,
        th.tone_color(crate::theme::SemanticTone::AccentPrimary)
    );
    assert_ne!(
        first_cell.bg,
        crate::theme::to_ratatui_color(th.palette.canvas_bg)
    );

    app.view.board_view_mode = crate::state::view::BoardViewMode::LTree;
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
    })
    .unwrap();
    let ltree_buf = term.backend().buffer();
    let ltree_txt: String = (0..ltree_buf.area.height)
        .flat_map(|y| (0..ltree_buf.area.width).map(move |x| ltree_buf[(x, y)].symbol()))
        .collect();
    assert!(ltree_txt.contains("[LATER]"));
    assert!(!ltree_txt.contains("[LATER   ]"));
}

#[test]
fn board_alt_a_prioritizes_actionable_1st_and_needs_decision_over_open_chat() {
    use agy_protocol::triage::BoardDisposition;

    let alt_a = || KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);

    // 1. NeedsDecision (WaitingInput) beats open chat in Running.
    let mut running = sample_session("run-1", 1, "Running chat");
    running.phase = SessionPhase::Working;
    let mut needs_wait = sample_session("nd-wait", 2, "Needs input");
    needs_wait.phase = SessionPhase::WaitingInput;
    let mut app = seed_app(vec![running.clone(), needs_wait.clone()]);
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(running.id.clone());
    let _ = app.handle_key(alt_a(), 1_000);
    assert!(app.view.fullscreen_board);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&needs_wait.id));

    // Close and verify unread_done NeedsDecision also beats open chat in Running.
    let _ = app.handle_key(alt_a(), 1_010);
    let mut needs_unread = sample_session("nd-unread", 3, "Unread done");
    needs_unread.unread_done = true;
    app.replica.sessions.remove(&needs_wait.id);
    app.replica
        .sessions
        .insert(needs_unread.id.clone(), needs_unread.clone());
    let _ = app.handle_key(alt_a(), 1_020);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&needs_unread.id));

    // 2. Option A: [1ST] in Later beats non-[1ST] in NeedsDecision.
    let _ = app.handle_key(alt_a(), 1_030);
    let mut later_heavy = sample_session("later-1st", 4, "Long running later");
    later_heavy.triage.disposition = Some(BoardDisposition::Later);
    later_heavy.triage.heavy_next = true;
    app.replica
        .sessions
        .insert(later_heavy.id.clone(), later_heavy.clone());
    let _ = app.handle_key(alt_a(), 1_040);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&later_heavy.id));

    // 3. [1ST] in NeedsDecision beats [1ST] in Later.
    let _ = app.handle_key(alt_a(), 1_050);
    let mut needs_heavy = sample_session("nd-1st", 5, "Heavy needs decision");
    needs_heavy.phase = SessionPhase::WaitingInput;
    needs_heavy.triage.heavy_next = true;
    app.replica
        .sessions
        .insert(needs_heavy.id.clone(), needs_heavy.clone());
    let _ = app.handle_key(alt_a(), 1_060);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&needs_heavy.id));

    // 4. Unactionable [1ST] in Running, Waiting, and Done never steal focus.
    let mut run_heavy = sample_session("run-1st", 1, "Running heavy");
    run_heavy.phase = SessionPhase::Working;
    run_heavy.triage.heavy_next = true;
    let mut wait_heavy = sample_session("wait-1st", 2, "Waiting heavy");
    wait_heavy.triage.waiting_on.insert(run_heavy.id.clone());
    wait_heavy.triage.heavy_next = true;
    let mut done_heavy = sample_session("done-1st", 3, "Done heavy");
    done_heavy.triage.disposition = Some(BoardDisposition::Done);
    done_heavy.triage.heavy_next = true;
    let mut plain_open = sample_session("later-open", 4, "Open later");
    plain_open.triage.disposition = Some(BoardDisposition::Later);
    let mut plain_nd = sample_session("nd-plain", 5, "Plain needs decision");
    plain_nd.phase = SessionPhase::WaitingInput;

    let mut unact_app = seed_app(vec![
        run_heavy,
        wait_heavy,
        done_heavy,
        plain_open.clone(),
        plain_nd.clone(),
    ]);
    unact_app.view.viewed_chat = crate::state::view::ViewedChat::Session(plain_open.id.clone());
    let _ = unact_app.handle_key(alt_a(), 2_000);
    assert_eq!(unact_app.view.board_cursor_id.as_ref(), Some(&plain_nd.id));

    let _ = unact_app.handle_key(alt_a(), 2_010);
    unact_app.replica.sessions.remove(&plain_nd.id);
    let _ = unact_app.handle_key(alt_a(), 2_020);
    assert_eq!(
        unact_app.view.board_cursor_id.as_ref(),
        Some(&plain_open.id)
    );

    // 5. Folded repo hides its [1ST] Later card so visible NeedsDecision wins.
    let mut folded_heavy = sample_session("folded-1st", 1, "Folded heavy");
    folded_heavy.repo_group = "zz-folded".into();
    folded_heavy.triage.disposition = Some(BoardDisposition::Later);
    folded_heavy.triage.heavy_next = true;
    let mut visible_nd = sample_session("vis-nd", 2, "Visible needs");
    visible_nd.repo_group = "aa-open".into();
    visible_nd.phase = SessionPhase::WaitingInput;
    let mut fold_app = seed_app(vec![folded_heavy, visible_nd.clone()]);
    fold_app
        .view
        .board_folded_repos
        .insert("zz-folded".to_string());
    let _ = fold_app.handle_key(alt_a(), 3_000);
    assert_eq!(fold_app.view.board_cursor_id.as_ref(), Some(&visible_nd.id));
}

#[test]
fn board_alt_a_empty_queue_fallbacks_ltree_and_scroll_reset() {
    use agy_protocol::triage::BoardDisposition;
    use ratatui::{Terminal, backend::TestBackend};

    let alt_a = || KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);

    // 1. Empty NeedsDecision and no [1ST]: open visible chat wins.
    let mut alpha_done = sample_session("a-done", 1, "Alpha done");
    alpha_done.repo_group = "alpha".into();
    alpha_done.triage.disposition = Some(BoardDisposition::Done);
    let mut beta_run = sample_session("b-run", 2, "Beta running");
    beta_run.repo_group = "beta".into();
    beta_run.phase = SessionPhase::Working;
    let mut app = seed_app(vec![alpha_done.clone(), beta_run.clone()]);
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(alpha_done.id.clone());
    let _ = app.handle_key(alt_a(), 1_000);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&alpha_done.id));

    // 2. Viewed chat is a Draft: leftmost non-empty column (Running in beta) beats Done in alpha.
    let _ = app.handle_key(alt_a(), 1_010);
    let _ = app.open_draft_session_in_cwd("/tmp/repo".into(), None, false);
    assert!(matches!(
        app.view.viewed_chat,
        crate::state::view::ViewedChat::Draft(_)
    ));
    let _ = app.handle_key(alt_a(), 1_020);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&beta_run.id));

    // 3. Alt+Shift+B always opens on Active view; pressing Alt+P switches to Parked-only grid and focuses first parked card.
    let mut parked = sample_session("p-1", 1, "Parked one");
    parked.repo_group = "park-repo".into();
    parked.lifecycle = LifecycleState::Active {
        slot_number: Some(1),
        parked: true,
    };
    let mut parked_app = seed_app(vec![parked.clone()]);
    parked_app.view.viewed_chat = crate::state::view::ViewedChat::None;
    let _ = parked_app.handle_key(alt_a(), 2_000);
    assert!(!parked_app.view.board_show_parked);
    let _ = parked_app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 2_005);
    assert!(parked_app.view.board_show_parked);
    assert_eq!(parked_app.view.board_cursor_id.as_ref(), Some(&parked.id));
    let _ = parked_app.handle_key(alt_a(), 2_010);
    parked_app
        .view
        .board_folded_repos
        .insert("park-repo".to_string());
    let _ = parked_app.handle_key(alt_a(), 2_020);
    let _ = parked_app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 2_025);
    assert_eq!(parked_app.view.board_cursor_id, None);

    // 4. L-Tree mode helper parity (--board / Tab view): [1ST] ND > [1ST] Later > ND.
    let mut nd_plain = sample_session("lt-nd", 1, "ND plain");
    nd_plain.phase = SessionPhase::WaitingInput;
    let mut later_heavy = sample_session("lt-later-1st", 2, "Later heavy");
    later_heavy.triage.disposition = Some(BoardDisposition::Later);
    later_heavy.triage.heavy_next = true;
    let mut nd_heavy = sample_session("lt-nd-1st", 3, "ND heavy");
    nd_heavy.phase = SessionPhase::WaitingInput;
    nd_heavy.triage.heavy_next = true;
    let mut ltree_app = seed_app(vec![nd_plain.clone(), later_heavy.clone(), nd_heavy.clone()]);
    ltree_app.view.board_view_mode = crate::state::view::BoardViewMode::LTree;
    let hier = crate::queries::sessions::build_board_hierarchy(
        &ltree_app.replica,
        &ltree_app.view,
        3_000,
    );
    assert_eq!(
        crate::queries::sessions::initial_board_focus_id(
            &ltree_app.replica,
            &ltree_app.view,
            &hier
        ),
        Some(nd_heavy.id.clone())
    );
    ltree_app.replica.sessions.remove(&nd_heavy.id);
    let hier = crate::queries::sessions::build_board_hierarchy(
        &ltree_app.replica,
        &ltree_app.view,
        3_010,
    );
    assert_eq!(
        crate::queries::sessions::initial_board_focus_id(
            &ltree_app.replica,
            &ltree_app.view,
            &hier
        ),
        Some(later_heavy.id.clone())
    );
    ltree_app.replica.sessions.remove(&later_heavy.id);
    let hier = crate::queries::sessions::build_board_hierarchy(
        &ltree_app.replica,
        &ltree_app.view,
        3_020,
    );
    assert_eq!(
        crate::queries::sessions::initial_board_focus_id(
            &ltree_app.replica,
            &ltree_app.view,
            &hier
        ),
        Some(nd_plain.id.clone())
    );

    // 5. Stale board_scroll_y resets to 0 on Alt+A so top repo header stays visible.
    let mut scroll_sessions = Vec::new();
    for i in 1..=8u16 {
        let mut s = sample_session(&format!("sc-{i}"), i, &format!("Task {i}"));
        s.repo_group = "top-repo".into();
        if i == 1 {
            s.phase = SessionPhase::WaitingInput;
        } else {
            s.triage.disposition = Some(BoardDisposition::Later);
        }
        scroll_sessions.push(s);
    }
    let nd_top_id = scroll_sessions[0].id.clone();
    let mut scroll_app = seed_app(scroll_sessions);
    scroll_app.view.board_scroll_y = 6;
    let _ = scroll_app.handle_key(alt_a(), 4_000);
    assert_eq!(scroll_app.view.board_scroll_y, 0);
    assert_eq!(scroll_app.view.board_cursor_id.as_ref(), Some(&nd_top_id));

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &scroll_app.replica,
            &scroll_app.view,
            &scroll_app.modal,
            &th,
            4_000,
        ));
    })
    .unwrap();
    scroll_app.apply_frame_output(out.unwrap());
    let buf = term.backend().buffer();
    let header_row: String = (0..buf.area.width)
        .map(|x| buf[(x, 3)].symbol())
        .collect();
    assert!(
        header_row.contains("▾ top-repo/"),
        "expected top repo header at y=3, got: {header_row:?}"
    );
    let card_rect = scroll_app
        .view
        .hit_map
        .board_cards
        .iter()
        .find(|(_, _, id)| id == &nd_top_id)
        .map(|(r, _, _)| *r)
        .expect("focused NeedsDecision card rendered");
    assert_eq!(
        buf[(card_rect.x + 2, card_rect.y)].bg,
        th.tone_color(crate::theme::SemanticTone::AccentPrimary)
    );
}

#[test]
fn alt_u_undo_redo_leader_and_reverted_chip_behave_like_opencode() {
    use agy_protocol::session::AttachmentPayload;
    use agy_protocol::wire::{AgyCommandRequest, SavedAcpSessionEntry, TurnRevertResponse};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // Default keymap omits revertTurn so ~/.pi/agent/pi-agy.json stays byte-identical.
    let cfg = agy_protocol::config_dto::PiAgyConfig::default();
    assert_eq!(cfg.keymaps.revert_turn, "alt+u");
    let json = serde_json::to_string(&cfg.keymaps).unwrap();
    assert!(!json.contains("revertTurn"), "default revertTurn should be skipped: {json}");

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1.clone()]);

    // Alt+U in workspace emits RevertTurn.
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT), 1_000);
    assert_eq!(cmds, vec![HubCommand::RevertTurn(s1.id.clone())]);

    // Alt+Space u in workspace leader emits RevertTurn.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_010);
    let cmds_leader = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 1_020);
    assert_eq!(cmds_leader, vec![HubCommand::RevertTurn(s1.id.clone())]);

    // /undo and /redo dispatch RevertTurn / RedoTurn.
    assert_eq!(
        app.dispatch_slash_command(SlashCommand::UndoTurn, 1_030),
        vec![HubCommand::RevertTurn(s1.id.clone())]
    );
    assert_eq!(
        app.dispatch_slash_command(SlashCommand::RedoTurn, 1_040),
        vec![HubCommand::RedoTurn(s1.id.clone())]
    );
    assert_eq!(
        crate::commands::parse_slash_command("/redo", &[]),
        Some(Ok(SlashCommand::RedoTurn))
    );
    assert_eq!(
        crate::commands::parse_slash_command("/undo", &[]),
        Some(Ok(SlashCommand::UndoTurn))
    );

    // Alt+U does NOT hijack btw pane, focused RightDockMode::Btw, or fullscreen board.
    app.view.fullscreen_btw = true;
    assert!(!matches!(
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT), 1_050).as_slice(),
        [HubCommand::RevertTurn(_)]
    ));
    app.view.fullscreen_btw = false;
    app.view.focus = FocusPane::RightDock;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Btw;
    assert!(!matches!(
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT), 1_052).as_slice(),
        [HubCommand::RevertTurn(_)]
    ));
    app.view.focus = FocusPane::CenterComposer;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Margin;
    app.view.fullscreen_board = true;
    assert!(!matches!(
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT), 1_060).as_slice(),
        [HubCommand::RevertTurn(_)]
    ));
    app.view.fullscreen_board = false;

    // apply_turn_revert_response restores prompt text + attachments in Insert mode and renders chip.
    let mut updated = s1.clone();
    updated.reverted_turn_count = 1;
    let att = AttachmentPayload {
        filename: "shot.png".into(),
        mime_type: "image/png".into(),
        base64_data: "AAAA".into(),
    };
    app.apply_turn_revert_response(
        &s1.id,
        TurnRevertResponse {
            session: updated,
            messages: Vec::new(),
            restored_text: Some("fix this query".into()),
            restored_attachments: vec![att.clone()],
            reverted_turns_remaining: 1,
            files_restored: 2,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
            banner: "Reverted turn · 2 files restored (/redo to restore)".into(),
        },
    );
    assert_eq!(app.view.composer_editor.text, "[Image 1] fix this query");
    assert_eq!(
        app.view.composer_editor.cursor,
        "[Image 1] fix this query".len()
    );
    assert_eq!(app.view.composer_editor.history_idx, None);
    assert_eq!(
        app.view.composer_editor.vim_mode(),
        crate::widgets::word_edit::VimMode::Insert
    );
    assert_eq!(app.view.queued_attachments, vec![att]);
    if let Some(ref det) = app.replica.active_detail {
        assert!(!det.has_older);
        assert_eq!(det.total_messages, det.messages.len());
    }

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_070);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(screen.contains("1 reverted · /redo"), "expected reverted chip in rendered screen");

    // SavedAcpSessions modal forwards title to LoadSavedSession.
    app.modal = AppModal::SavedAcpSessions {
        entries: vec![SavedAcpSessionEntry {
            acp_session_id: "pi-1".into(),
            title: "Pi Saved Thread".into(),
            cwd: "/tmp/proj".into(),
            updated_at: None,
        }],
        cursor_idx: 0,
    };
    let load_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_080);
    assert_eq!(
        load_cmds,
        vec![HubCommand::AgyCommand(AgyCommandRequest::LoadSavedSession {
            acp_session_id: "pi-1".into(),
            cwd: "/tmp/proj".into(),
            title: Some("Pi Saved Thread".into()),
        })]
    );
}

#[test]
fn partial_slash_unique_match_executes_or_expands_and_ambiguous_errors() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);

    app.view.composer_editor.set_text("/us");
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000);
    assert!(matches!(app.modal, AppModal::Usage(_)), "expected /us to open Usage");
    assert!(app.view.composer_editor.is_empty());
    assert!(cmds.is_empty() || matches!(cmds.as_slice(), [HubCommand::AgyCommand(_)]));

    app.modal = AppModal::None;
    app.view.composer_editor.set_text("/rel");
    let rel_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_100);
    assert_eq!(rel_cmds, vec![HubCommand::ReloadConfig]);
    assert!(app.view.composer_editor.is_empty());

    // Required-argument slash command expands in place without clearing or erroring.
    app.view.status_banner = None;
    app.view.composer_editor.set_text("/swar");
    let sw_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_200);
    assert!(sw_cmds.is_empty());
    assert_eq!(app.view.composer_editor.text, "/swarm ");
    assert!(app.view.status_banner.is_none());

    // Ambiguous prefix (/sw -> /switch, /swarm) keeps error behavior.
    app.view.composer_editor.set_text("/sw");
    let amb_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_300);
    assert!(amb_cmds.is_empty());
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("Unknown command '/sw'"))
    );
}

#[test]
fn model_picker_and_switcher_search_enter_selects_unique_result() {
    let mut s1 = sample_session("s1", 1, "Alpha Auth");
    s1.model_id = "gemini-helium".into();
    s1.model_name = "Gemini Helium".into();
    let s2 = sample_session("s2", 2, "Beta Docs");
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);
    app.replica.models = vec![
        ModelEntry {
            id: "gemini-helium".into(),
            name: "Gemini Helium".into(),
            family: "Gemini".into(),
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            ..Default::default()
        },
        ModelEntry {
            id: "claude-sonnet".into(),
            name: "Claude Sonnet".into(),
            family: "Claude".into(),
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            ..Default::default()
        },
    ];

    app.open_model_picker();
    if let AppModal::ModelPicker(ref mut mp) = app.modal {
        mp.search_mode = true;
        mp.query = "sonnet".into();
    }
    let pick_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000);
    assert!(matches!(app.modal, AppModal::None));
    assert!(matches!(
        pick_cmds.as_slice(),
        [HubCommand::PatchModel { req, .. }]
            if req.model_id.as_deref() == Some("antigravity/claude-sonnet")
    ));

    // Switcher search_mode: single actionable match activates immediately on Enter.
    app.open_switcher("Beta", 1_100);
    let sw_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_110);
    assert!(matches!(app.modal, AppModal::None));
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));
    assert!(matches!(
        sw_cmds.as_slice(),
        [HubCommand::LoadSessionDetail(id)] if id == &s2.id
    ));
}

#[test]
fn ctrl_backspace_encodings_delete_word_across_all_editors() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    app.set_kitty_enhanced(false);

    let encodings = [
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('\x08'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL),
    ];

    for key in encodings {
        // Composer
        app.modal = AppModal::None;
        app.view.fullscreen_board = false;
        app.set_focus(FocusPane::CenterComposer);
        app.view.composer_editor.set_text("hello world");
        app.view.composer_editor.enter_insert_mode();
        let _ = app.handle_key(key, 1_000);
        assert_eq!(app.view.composer_editor.text, "hello ", "composer failed for {key:?}");

        // /btw editor
        app.view.show_right_dock = true;
        app.view.right_dock_mode = RightDockMode::Btw;
        app.set_focus(FocusPane::RightDock);
        app.view.btw_editor.set_text("ask more");
        app.view.btw_editor.enter_insert_mode();
        let _ = app.handle_key(key, 1_010);
        assert_eq!(app.view.btw_editor.text, "ask ", "btw failed for {key:?}");

        // ModelPicker search
        app.open_model_picker();
        if let AppModal::ModelPicker(ref mut mp) = app.modal {
            mp.search_mode = true;
            mp.query = "gemini pro".into();
        }
        let _ = app.handle_key(key, 1_020);
        assert!(
            matches!(&app.modal, AppModal::ModelPicker(mp) if mp.query == "gemini "),
            "model picker failed for {key:?}"
        );

        // SessionSwitcher search
        app.open_switcher("alpha beta", 1_030);
        let _ = app.handle_key(key, 1_040);
        assert_eq!(app.view.switcher.query, "alpha ", "switcher failed for {key:?}");

        // FolderPicker
        let _ = app.open_folder_picker(true, false, 1_050);
        if let AppModal::FolderPicker(ref mut fp) = app.modal {
            fp.search_mode = true;
            fp.query = "proj sub".into();
        }
        let _ = app.handle_key(key, 1_060);
        assert!(
            matches!(&app.modal, AppModal::FolderPicker(fp) if fp.query == "proj "),
            "folder picker failed for {key:?}"
        );

        // Board filter
        app.modal = AppModal::None;
        app.view.fullscreen_board = true;
        app.view.board_filter_open = true;
        app.view.board_filter_editor.set_text("repo fix");
        app.view.board_filter_editor.enter_insert_mode();
        let _ = app.handle_key(key, 1_070);
        assert_eq!(
            app.view.board_filter_editor.text, "repo ",
            "board filter failed for {key:?}"
        );
    }
}

#[test]
fn toast_and_status_banner_fade_with_3s_timer_bar_and_expire() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    app.replica.active_toasts.push(agy_protocol::session::ToastRecord {
        id: "t-fade".into(),
        dedupe_key: None,
        session_id: None,
        severity: agy_protocol::session::ToastSeverity::Info,
        title: "Saved".into(),
        body: "Done".into(),
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        expires_at_ms: Some(4_000),
        resolved: false,
    });
    app.view.set_status_banner("Reloaded config", 1_000);
    assert!(app.has_active_timed_notifications(1_000));

    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let sample_at = |term: &mut Terminal<TestBackend>, app: &App, now: u64| {
        term.draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, now);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let bottom_row_idx = (0..buf.area.height)
            .find(|&y| (0..buf.area.width).any(|x| buf[(x, y)].symbol() == "╰"))
            .expect("toast bottom border row present");
        let bottom_row: String = (0..buf.area.width)
            .map(|x| buf[(x, bottom_row_idx)].symbol())
            .collect();
        let filled = bottom_row.chars().filter(|&c| c == '━').count();
        let fg_cell = (0..buf.area.width)
            .find(|&x| buf[(x, bottom_row_idx)].symbol() == "━")
            .map(|x| buf[(x, bottom_row_idx)].fg);
        let screen: String = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
            .collect();
        (filled, fg_cell, screen)
    };

    let (filled_early, fg_early, scr_early) = sample_at(&mut term, &app, 1_100);
    let (filled_mid, fg_mid, _) = sample_at(&mut term, &app, 2_500);
    let (filled_late, fg_late, _) = sample_at(&mut term, &app, 3_800);

    assert!(scr_early.contains("Saved") && scr_early.contains("Reloaded config"));
    assert!(filled_early > filled_mid && filled_mid > filled_late && filled_late >= 1);
    assert_ne!(fg_early, fg_mid);
    assert_ne!(fg_mid, fg_late);

    app.flush_expired_freezes(4_000);
    assert!(app.replica.active_toasts.is_empty());
    assert!(app.view.status_banner.is_none());
    assert!(!app.has_active_timed_notifications(4_000));
}

#[test]
fn draft_chat_stays_local_across_sse_and_bootstrap_and_supports_pre_send_controls() {
    use agy_protocol::session::EffortLevel;

    let s1 = sample_session("s1", 1, "Existing");
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.models = vec![
        ModelEntry {
            id: "gemini-4-neon".into(),
            name: "Gemini 4 Neon".into(),
            family: "gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
            quota_group_key: None,
            leaving_soon: false,
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_protocol::session::ProviderSourceKind::Extension,
            default_effort: Some(EffortLevel::Medium),
        },
        ModelEntry {
            id: "gemini-pro-orchestrator-neon".into(),
            name: "Orchestrator (Neon)".into(),
            family: "gemini".into(),
            supported_efforts: Vec::new(),
            quota_group_key: None,
            leaving_soon: false,
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_protocol::session::ProviderSourceKind::Extension,
            default_effort: None,
        },
    ];

    // Alt+N opens the compact New Chat popup; Enter confirms into a local draft with zero hub commands.
    let popup_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::ALT), 1_000);
    assert!(popup_cmds.is_empty());
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 0 });
    let new_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_001);
    assert!(new_cmds.is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());
    assert_eq!(app.view.viewed_session_id(), None);

    // Background SSE SessionUpsert and Bootstrap must NOT yank user out of Draft.
    let s2 = sample_session("s2", 2, "Background");
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionUpsert { session: s2 },
        },
        1_010,
    );
    assert!(app.view.is_draft());
    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 3,
        sessions: vec![s1.clone()],
        models: app.replica.models.clone(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: Default::default(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert!(app.view.is_draft());

    // Pre-send controls: /effort, /mode, Leader mode 2, ModelPicker normal + single-result search, worktree.
    assert!(app.dispatch_slash_command(SlashCommand::Effort(Some(EffortLevel::High)), 1_020).is_empty());
    assert_eq!(app.view.draft().unwrap().desired_effort, Some(EffortLevel::High));
    assert!(app.dispatch_slash_command(SlashCommand::Mode(crate::commands::ModeCmdAction::Set(PermissionMode::Auto)), 1_025).is_empty());
    assert_eq!(app.view.draft().unwrap().mode, PermissionMode::Auto);
    app.modal = AppModal::Leader { group_filter: None };
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 1_030).is_empty());
    assert_eq!(app.view.draft().unwrap().mode, PermissionMode::Plan);

    // Single-result ModelPicker search Enter picks non-reasoning Orchestrator and clears desired_effort.
    app.open_model_picker();
    if let AppModal::ModelPicker(ref mut mp) = app.modal {
        mp.search_mode = true;
        mp.query = "orchestrator".into();
    }
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_040).is_empty());
    assert_eq!(
        app.view.draft().unwrap().model_id.as_deref(),
        Some("antigravity/gemini-pro-orchestrator-neon")
    );
    assert_eq!(app.view.draft().unwrap().desired_effort, None);

    // Normal ModelPicker Enter picks Neon back (picker opened highlighting Orchestrator).
    app.open_model_picker();
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 1_045).is_empty());
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_050).is_empty());
    assert_eq!(
        app.view.draft().unwrap().model_id.as_deref(),
        Some("antigravity/gemini-4-neon")
    );
    assert_eq!(app.view.draft().unwrap().desired_effort, Some(EffortLevel::High));

    // Switcher CreateWorktree keeps composer text and stages auto_worktree_slug in draft.
    app.view.composer_editor.set_text("hello worktree");
    app.view.queued_attachments.push(AttachmentPayload {
        mime_type: "image/png".into(),
        filename: "pic.png".into(),
        base64_data: "AAAA".into(),
    });
    app.open_switcher("/tmp/proj -w feat-x", 1_060);
    let wt_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_065);
    assert!(wt_cmds.is_empty());
    assert_eq!(app.view.composer_editor.text, "hello worktree");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(
        app.view.draft().unwrap().auto_worktree_slug.as_deref(),
        Some("feat-x")
    );

    // Verify draft transcript shows staged worktree and footer shows draft settings.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    let mut frame_out = None;
    term.draw(|f| {
        frame_out = Some(crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_070));
    })
    .unwrap();
    let center = frame_out.unwrap().hit_map.slot_center;
    let buf = term.backend().buffer();
    let screen: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(screen.contains("WT    ⎇ feat-x"));
    assert!(screen.contains("SESS  new chat"));
    assert!(!screen.contains("(worktree feat-x)"));
    let footer: String = (center.x..center.x + center.width)
        .map(|x| buf[(x, center.y + center.height - 1)].symbol())
        .collect();
    let plan_pos = footer.find("plan").expect("plan in footer");
    let ctx_pos = footer.find("ctx: 0%").expect("ctx: 0% in footer");
    assert!(
        plan_pos < ctx_pos,
        "expected model before ctx in footer: {footer:?}"
    );
    assert!(footer.contains("high"), "expected effort in footer: {footer:?}");
    assert!(
        !footer.contains("draft"),
        "unexpected draft in footer: {footer:?}"
    );
    assert!(
        !footer.contains("proj"),
        "unexpected folder in footer: {footer:?}"
    );

    // Send emits atomic CreateSessionAndSend; double-Enter while submitting is ignored.
    let send_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_080);
    assert_eq!(send_cmds.len(), 1);
    let (req, snap) = match &send_cmds[0] {
        HubCommand::CreateSessionAndSend { req, draft_snapshot } => (req.clone(), draft_snapshot.clone()),
        other => panic!("expected CreateSessionAndSend, got {other:?}"),
    };
    assert_eq!(req.auto_worktree_slug.as_deref(), Some("feat-x"));
    assert_eq!(req.desired_effort, Some(EffortLevel::High));
    assert_eq!(req.mode, Some(PermissionMode::Plan));
    assert_eq!(req.initial_prompt.as_ref().unwrap().text, "hello worktree");
    assert_eq!(req.initial_prompt.as_ref().unwrap().attachments.len(), 1);
    assert!(app.view.draft().unwrap().is_submitting());
    app.view.composer_editor.set_text("duplicate");
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_090).is_empty());

    // Stale failure with non-matching submission_id must NOT clobber current draft.
    let mut stale_snap = (*snap).clone();
    stale_snap.submission_id = Some(999_999);
    app.restore_failed_draft_send(stale_snap, "stale".into(), Vec::new());
    assert!(app.view.draft().unwrap().is_submitting());
    assert_eq!(app.view.composer_editor.text, "duplicate");

    // Failure restores draft snapshot, prompt text, and attachments.
    app.view.composer_editor.clear();
    let p = req.initial_prompt.unwrap();
    app.restore_failed_draft_send(*snap, p.text, p.attachments);
    assert!(!app.view.draft().unwrap().is_submitting());
    assert_eq!(app.view.composer_editor.text, "[Image 1] hello worktree");
    assert_eq!(app.view.queued_attachments.len(), 1);

    // Slash prompt senders (/attach send, /swarm) work from Draft too.
    app.view.composer_editor.clear();
    let att_cmds = app.dispatch_slash_command(
        SlashCommand::Attach(crate::commands::AttachCmd::Send {
            caption: Some("caption".into()),
        }),
        1_100,
    );
    assert!(matches!(att_cmds.as_slice(), [HubCommand::CreateSessionAndSend { .. }]));
    if let HubCommand::CreateSessionAndSend { draft_snapshot, .. } = att_cmds.into_iter().next().unwrap() {
        app.restore_failed_draft_send(*draft_snapshot, String::new(), Vec::new());
    }
    let swarm_cmds = app.dispatch_slash_command(
        SlashCommand::Orchestrator {
            kind: crate::commands::OrchestratorKind::Swarm,
            task: "ship it".into(),
        },
        1_110,
    );
    assert!(matches!(swarm_cmds.as_slice(), [HubCommand::CreateSessionAndSend { .. }]));
}

#[test]
fn draft_home_dir_guard_all_choices_and_close_and_board_only_isolation() {
    let home = std::env::temp_dir().join(format!("agy-draft-home-{}", std::process::id()));
    let proj = std::env::temp_dir().join(format!("agy-draft-proj-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&proj);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    let mut s1 = sample_session("s1", 1, "Project Chat");
    s1.cwd = proj.display().to_string();
    let mut app = App::with_home_dir(home.display().to_string(), Some(home.clone()));
    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: vec![s1.clone()],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: Default::default(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    let _ = app.open_draft_session_in_cwd(home.display().to_string(), None, false);
    app.view.composer_editor.set_text("fix auth");
    app.view.queued_attachments.push(AttachmentPayload {
        mime_type: "image/png".into(),
        filename: "err.png".into(),
        base64_data: "BBBB".into(),
    });

    // Submitting in ~ opens HomeDirGuard.
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000).is_empty());
    assert!(matches!(app.modal, AppModal::HomeDirGuard { .. }));

    // Choice 1: FolderPicker updates draft.cwd while keeping text + attachment.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_010);
    assert!(matches!(app.modal, AppModal::FolderPicker(_)));
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.query = proj.display().to_string();
        fp.filtered.clear();
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_020);
    assert_eq!(app.view.draft().unwrap().cwd, proj.display().to_string());
    assert_eq!(app.view.composer_editor.text, "fix auth");
    assert_eq!(app.view.queued_attachments.len(), 1);

    // Move draft back to ~, trigger guard, test Choice 3 (continue in ~ transfers approval).
    let _ = app.open_draft_session_in_cwd(home.display().to_string(), None, true);
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_030).is_empty());
    assert!(matches!(app.modal, AppModal::HomeDirGuard { .. }));
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE), 1_040);
    assert_eq!(cmds.len(), 1);
    let snap = match &cmds[0] {
        HubCommand::CreateSessionAndSend { draft_snapshot, .. } => draft_snapshot.clone(),
        other => panic!("expected CreateSessionAndSend, got {other:?}"),
    };
    assert!(snap.home_guard_approved);
    let mut created = sample_session("s-home-ok", 2, "fix auth");
    created.cwd = home.display().to_string();
    app.complete_draft_submission(
        created.clone(),
        snap.submission_id,
        snap.home_guard_approved,
        1_050,
    );
    assert!(app.view.home_guard_approved_sessions.contains(&created.id));
    assert_eq!(app.view.viewed_session_id(), Some(&created.id));

    // Choice 2: Switcher carries unsent draft text to existing session.
    let _ = app.open_draft_session_in_cwd(home.display().to_string(), None, false);
    app.view.composer_editor.set_text("carry me");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_060);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 1_070);
    assert!(app.modal.is_switcher());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_080);
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
    assert_eq!(app.view.composer_editor.text, "carry me");

    // /close from draft returns to last_viewed_session_id with zero hub commands.
    let _ = app.open_draft_session_in_cwd(proj.display().to_string(), None, false);
    assert!(app.view.is_draft());
    let close_cmds = app.dispatch_slash_command(SlashCommand::CloseActive, 1_090);
    assert!(matches!(close_cmds.as_slice(), [HubCommand::LoadSessionDetail(id)] if id == &s1.id));
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));

    // Closing or deleting via keybinds on a draft also closes the draft cleanly.
    let _ = app.open_draft_session_in_cwd(proj.display().to_string(), None, false);
    let close_key = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), 1_092);
    assert!(matches!(close_key.as_slice(), [HubCommand::LoadSessionDetail(id)] if id == &s1.id));
    let _ = app.open_draft_session_in_cwd(proj.display().to_string(), None, false);
    // In-flight LoadSessionDetail for previous session must NOT hijack the open draft.
    app.replica.begin_hydration(s1.id.clone());
    let _ = app.open_draft_session_in_cwd(proj.display().to_string(), None, false);
    let late_detail = SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 99,
        summary: s1.clone(),
        messages: Vec::new(),
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 0,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    };
    assert!(app.apply_session_detail(late_detail, 1_094).is_empty());
    assert!(app.view.is_draft());
    // Fork ('f') in sidebar or switcher with 0 sessions must NOT emit CreateSession { parent_id: None }.
    app.replica.sessions.clear();
    app.view.focus = FocusPane::LeftSessions;
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 1_095).is_empty());
    app.open_switcher("", 1_096);
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 1_097).is_empty());
    assert!(app.view.is_draft());

    // 0-session startup opens ready draft unless board_only.
    let mut empty_app = App::new(proj.display().to_string());
    let _ = empty_app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: Vec::new(),
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: Default::default(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert!(empty_app.view.is_draft());

    let mut board_app = App::new(proj.display().to_string());
    board_app.view.board_only = true;
    board_app.view.fullscreen_board = true;
    let _ = board_app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: Vec::new(),
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: Default::default(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    assert!(matches!(board_app.view.viewed_chat, crate::state::view::ViewedChat::None));
    assert!(board_app.open_draft_session_in_cwd(proj.display().to_string(), None, false).is_empty());
    assert!(matches!(board_app.view.viewed_chat, crate::state::view::ViewedChat::None));

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn history_dock_narrow_widths_empty_dividers_jump_reuse_and_mouse_precedence() {
    use agy_protocol::session::RevertedPromptSummary;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let render_screen = |term: &mut Terminal<TestBackend>, app: &mut App, now: u64| {
        let mut out_opt = None;
        term.draw(|f| {
            out_opt = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                now,
            ));
        })
        .unwrap();
        let out = out_opt.unwrap();
        app.apply_frame_output(out);
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // 1. Empty session hides action header, shows empty note, ignores Enter/r/u cleanly.
    let s1 = sample_session("s-hist", 1, "Hist");
    let mut app = seed_app(vec![s1.clone()]);
    // History shortcut was removed; open History dock directly.
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::History;
    app.set_focus(FocusPane::RightDock);
    assert_eq!(app.view.right_dock_mode, RightDockMode::History);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    let mut term120 = Terminal::new(TestBackend::new(120, 32)).unwrap();
    let scr_empty = render_screen(&mut term120, &mut app, 1_798_600_000_000);
    assert!(scr_empty.contains("No prompts yet"));
    assert!(!scr_empty.contains("⟲ revert"));
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_020).is_empty());
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 1_025).is_empty());
    assert!(app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 1_030).is_empty());

    // 2. Populated session with Compacted + Live + Rewound + long wrapped turns.
    let now_ms = 1_798_600_000_000u64;
    let long_reply = (0..18)
        .map(|i| format!("detail line {i} explaining history scroll alignment"))
        .collect::<Vec<_>>()
        .join("\n");
    let messages = vec![
        ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "pre-compact alpha".into(),
            thought: None,
            created_at_ms: now_ms - 180_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: format!("alpha reply\n{long_reply}"),
            thought: Some("internal thinking trace".into()),
            created_at_ms: now_ms - 170_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "u-cmp".into(),
            role: MessageRole::User,
            text: "/compact keep state".into(),
            thought: None,
            created_at_ms: now_ms - 120_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "a-cmp".into(),
            role: MessageRole::Assistant,
            text: "compacted summary".into(),
            thought: None,
            created_at_ms: now_ms - 110_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "u2".into(),
            role: MessageRole::User,
            text: "post-compact beta\nwith wrapped second line".into(),
            thought: None,
            created_at_ms: now_ms - 60_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "a2".into(),
            role: MessageRole::Assistant,
            text: format!("beta reply\n<details><summary>more</summary>\n{long_reply}\n</details>"),
            thought: None,
            created_at_ms: now_ms - 50_000,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
    ];
    let mut s_upd = s1.clone();
    s_upd.reverted_turn_count = 1;
    s_upd.compacted_through_msg_id = Some("u-cmp".into());
    app.replica.sessions.insert(s1.id.clone(), s_upd.clone());
    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 10,
        summary: s_upd,
        messages,
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 6,
        reverted_prompts: vec![RevertedPromptSummary {
            id: "u3".into(),
            text: "rewound gamma".into(),
            raw_text: "rewound gamma raw".into(),
            created_at_ms: now_ms - 30_000,
        }],
        compacted_through_msg_id: Some("u-cmp".into()),
    });

    let scr = render_screen(&mut term120, &mut app, now_ms);
    let hist_pane = app.view.hit_map.pane_lines[2].join("\n");
    assert!(scr.contains("History"));
    assert!(hist_pane.contains("Today"));
    assert!(hist_pane.contains("Rewound"));
    assert!(hist_pane.contains("Compacted"));
    assert!(hist_pane.contains("rewound gamma"));
    assert!(hist_pane.contains("post-compact beta"));
    assert!(hist_pane.contains("pre-compact alpha"));
    assert!(hist_pane.contains("↻"));
    assert!(
        !hist_pane.contains("/compact keep state"),
        "History dock must exclude /compact rows:\n{hist_pane}"
    );

    // Narrow right dock width (22 cols) renders compact tabs and header with zero overlapping hitboxes.
    app.view.ui_config.margin_overview.sidebar_width = Some(22);
    let _ = render_screen(&mut term120, &mut app, now_ms);
    for pair in app.view.hit_map.dock_tab_hitboxes.windows(2) {
        assert!(
            pair[0].0.x + pair[0].0.width <= pair[1].0.x,
            "dock tabs must not overlap at 22 cols: {pair:?}"
        );
    }
    assert!(app.view.hit_map.dock_tab_hitboxes.iter().any(|(_, h)| *h == crate::state::view::RightDockTabHit::History));
    assert!(app.view.hit_map.dock_tab_hitboxes.iter().any(|(_, h)| *h == crate::state::view::RightDockTabHit::NewBtwTab));
    let rev_box = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Revert)
        .unwrap()
        .0;
    let redo_box = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Redo)
        .unwrap()
        .0;
    let latest_box = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Latest)
        .unwrap()
        .0;
    assert!(rev_box.x + rev_box.width <= redo_box.x);
    assert!(redo_box.x + redo_box.width <= latest_box.x);

    // Restore normal width for click/jump/reuse checks.
    app.view.ui_config.margin_overview.sidebar_width = Some(36);
    let _ = render_screen(&mut term120, &mut app, now_ms);

    // Clicking a Rewound jump row shows banner without starting drag selection.
    let rw_jump_rect = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Jump(0))
        .unwrap()
        .0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rw_jump_rect.x + 1,
            row: rw_jump_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        now_ms,
    );
    assert!(!app.view.drag_selection.active);
    assert!(
        app.view
            .status_banner
            .as_deref()
            .is_some_and(|b| b.contains("rewound out of chat"))
    );

    // Clicking ↻ on Rewound row refills composer with raw_text and preserves undo.
    app.view.composer_editor.set_text("existing draft");
    let rw_reuse_rect = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Reuse(0))
        .unwrap()
        .0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rw_reuse_rect.x,
            row: rw_reuse_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        now_ms + 10,
    );
    assert!(!app.view.drag_selection.active);
    assert_eq!(app.view.composer_editor.text, "rewound gamma raw");
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(app.view.composer_editor.undo());
    assert_eq!(app.view.composer_editor.text, "existing draft");

    // Clicking Jump on pre-compact alpha aligns u1 to viewport top and pins it; manual PageDown unpins.
    let alpha_jump_rect = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Jump(2))
        .unwrap()
        .0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: alpha_jump_rect.x + 1,
            row: alpha_jump_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        now_ms + 20,
    );
    assert_eq!(app.view.history_pinned_msg_id.as_deref(), Some("u1"));
    assert!(app.view.scroll_offset_from_bottom > 0);
    let _ = render_screen(&mut term120, &mut app, now_ms + 25);
    assert_eq!(app.view.hit_map.chat_visible_start, 0);

    // Clicking ⤓ latest resets scroll_offset_from_bottom and unpins.
    let latest_rect = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::Latest)
        .unwrap()
        .0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: latest_rect.x,
            row: latest_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        now_ms + 30,
    );
    assert_eq!(app.view.scroll_offset_from_bottom, 0);
    assert_eq!(app.view.history_pinned_msg_id, None);

    // When only Compacted prompts remain (no live turn), pressing 'u' blocks with compaction error banner.
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages.retain(|m| m.id != "u2" && m.id != "a2");
        det.reverted_prompts.clear();
        det.summary.reverted_turn_count = 0;
    }
    app.set_focus(FocusPane::RightDock);
    app.view.right_dock_mode = RightDockMode::History;
    let blocked_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), now_ms + 40);
    assert!(blocked_cmds.is_empty());
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Error: Cannot revert compacted turns")
    );

    // Default 120-col (rw=31 -> tab_inner=29) and rw=30 (tab_inner=28) keep full tabs + '+' visible without overlap.
    for rw in [30u16, 31u16] {
        app.view.ui_config.margin_overview.sidebar_width = Some(rw);
        let scr_w = render_screen(&mut term120, &mut app, now_ms + 50);
        let first_line = scr_w.lines().next().unwrap_or("");
        assert!(
            first_line.contains("Overview")
                && first_line.contains("History")
                && first_line.contains("BTW")
                && first_line.contains('+'),
            "rw={rw} tab bar clipped:\n{first_line}"
        );
        for pair in app.view.hit_map.dock_tab_hitboxes.windows(2) {
            assert!(pair[0].0.x + pair[0].0.width <= pair[1].0.x);
        }
    }

    // Live SSE SessionUpsert clears stale reverted_prompts and advances compacted_through_msg_id.
    if let Some(ref mut det) = app.replica.active_detail {
        det.reverted_prompts.push(RevertedPromptSummary {
            id: "stale-rv".into(),
            text: "stale rewound".into(),
            raw_text: "stale rewound".into(),
            created_at_ms: now_ms,
        });
        det.compacted_through_msg_id = Some("u-cmp".into());
    }
    let mut live_upsert = s1.clone();
    live_upsert.reverted_turn_count = 0;
    live_upsert.compacted_through_msg_id = Some("u-cmp-2".into());
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 50,
            payload: HubPayload::SessionUpsert {
                session: live_upsert.clone(),
            },
        },
        now_ms + 60,
    );
    let det_live = app.replica.active_detail.as_ref().unwrap();
    assert!(det_live.reverted_prompts.is_empty());
    assert_eq!(det_live.compacted_through_msg_id.as_deref(), Some("u-cmp-2"));

    // Same-epoch apply_bootstrap reconnect also clears stale reverted_prompts and advances floor.
    if let Some(ref mut det) = app.replica.active_detail {
        det.reverted_prompts.push(RevertedPromptSummary {
            id: "stale-boot-rv".into(),
            text: "stale boot rewound".into(),
            raw_text: "stale boot rewound".into(),
            created_at_ms: now_ms,
        });
        det.compacted_through_msg_id = Some("u-cmp".into());
    }
    app.replica.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 60,
        sessions: vec![live_upsert],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: std::collections::BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });
    let det_boot = app.replica.active_detail.as_ref().unwrap();
    assert!(det_boot.reverted_prompts.is_empty());
    assert_eq!(det_boot.compacted_through_msg_id.as_deref(), Some("u-cmp-2"));

    // Leader l exits fullscreen_btw cleanly, and toggle_btw maps History -> Btw.
    app.view.fullscreen_btw = false;
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::History;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT), now_ms + 80);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    app.view.fullscreen_btw = true;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), now_ms + 85);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), now_ms + 90);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);

    // Shell '!cmd' renders '! cmd', and scroll cues render + CueUp pages upward instead of jumping straight to 0.
    let many_msgs: Vec<ChatMessage> = (0..40)
        .flat_map(|i| {
            vec![
                ChatMessage {
                    id: format!("mu-{i}"),
                    role: MessageRole::User,
                    text: if i == 39 { "!echo hi".into() } else { format!("prompt {i}") },
                    thought: None,
                    created_at_ms: now_ms + (i as u64) * 1_000,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                },
                ChatMessage {
                    id: format!("ma-{i}"),
                    role: MessageRole::Assistant,
                    text: format!("ok {i}"),
                    thought: None,
                    created_at_ms: now_ms + (i as u64) * 1_000 + 500,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                },
            ]
        })
        .collect();
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = many_msgs;
        det.compacted_through_msg_id = None;
        det.summary.compacted_through_msg_id = None;
    }
    app.view.right_dock_mode = RightDockMode::History;
    app.view.history_scroll = 15;
    app.view.ui_config.margin_overview.sidebar_width = Some(36);
    let _ = render_screen(&mut term120, &mut app, now_ms + 50_000);
    let hist_scrolled = app.view.hit_map.pane_lines[2].join("\n");
    assert!(hist_scrolled.contains("↑ ") && hist_scrolled.contains(" more"));
    let cue_up_rect = app
        .view
        .hit_map
        .history_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::HistoryHit::CueUp)
        .unwrap()
        .0;
    let before_up = app.view.history_scroll;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: cue_up_rect.x + 1,
            row: cue_up_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        now_ms + 50_010,
    );
    assert!(app.view.history_scroll < before_up, "CueUp should page upward");
    assert!(app.view.history_scroll == 0 || before_up - app.view.history_scroll > 0);
    app.view.history_scroll = 0;
    let _ = render_screen(&mut term120, &mut app, now_ms + 50_020);
    assert!(
        app.view.hit_map.pane_lines[2].join("\n").contains("! echo hi"),
        "expected '!cmd' formatted as '! cmd'"
    );
}
#[test]
fn pane_click_and_drag_copy_only_after_moving() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let mut app = seed_app(vec![sample_session("s1", 1, "Main")]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "hello world selection".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    app.set_focus(FocusPane::LeftSessions);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                100,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let reversed_cells = |term: &Terminal<TestBackend>, rect: ratatui::layout::Rect| {
        let buf = term.backend().buffer();
        let mut cells = Vec::new();
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                if buf[(x, y)].modifier.contains(Modifier::REVERSED) {
                    cells.push((x, y));
                }
            }
        }
        cells
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    assert!(center.x > 0, "expected left sidebar offset for edge clamp check");
    let (rel_row, rel_col) = app.view.hit_map.pane_lines[1]
        .iter()
        .enumerate()
        .find_map(|(r, line)| line.find("hello").map(|c| (r as u16, c as u16)))
        .expect("rendered center line containing 'hello'");
    let col = center.x + rel_col;
    let row = center.y + rel_row;

    // 1. Plain click does not highlight or copy, but still focuses the pane.
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_000);
    assert!(app.view.drag_selection.active);
    render_once(&mut term, &mut app);
    assert!(
        reversed_cells(&term, center).is_empty(),
        "plain click Down must not highlight a single cell"
    );
    let up_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col, row), 1_010);
    assert!(up_cmds.is_empty(), "plain click Up must not copy: {up_cmds:?}");
    assert!(!app.view.drag_selection.active);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // 2. Same-cell drag jitter does not highlight or copy.
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_020);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), col, row), 1_025);
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let jitter_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col, row), 1_030);
    assert!(jitter_cmds.is_empty(), "same-cell drag must not copy: {jitter_cmds:?}");

    // 3. Drag out then back to anchor highlights while out, clears on return, and skips copy.
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_040);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), col + 4, row), 1_045);
    render_once(&mut term, &mut app);
    let expected_cells: Vec<(u16, u16)> = (col..=col + 4).map(|x| (x, row)).collect();
    assert_eq!(reversed_cells(&term, center), expected_cells);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), col, row), 1_050);
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let back_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col, row), 1_055);
    assert!(back_cmds.is_empty(), "drag returned to anchor must not copy: {back_cmds:?}");

    // 4. Real horizontal drag highlights during drag and copies exact text on Up.
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_060);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), col + 4, row), 1_065);
    render_once(&mut term, &mut app);
    assert_eq!(reversed_cells(&term, center), expected_cells);
    let drag_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col + 4, row), 1_070);
    assert_eq!(drag_cmds, vec![HubCommand::CopyOsc52("hello".into())]);
    assert!(!app.view.drag_selection.active);

    // 5. Bare Down -> Up across cells without Drag or Scroll must not copy.
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_080);
    let fast_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col + 4, row), 1_090);
    assert!(fast_cmds.is_empty(), "bare Down->Up without Drag must not copy: {fast_cmds:?}");
    assert!(!app.view.drag_selection.active);

    // 6. Edge outward drag clamped back to anchor does not highlight or copy.
    let edge_x = center.x;
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), edge_x, row), 1_100);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), edge_x - 1, row), 1_105);
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let edge_cmds = app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), edge_x - 1, row), 1_110);
    assert!(edge_cmds.is_empty(), "clamped edge drag back to anchor must not copy: {edge_cmds:?}");
}
#[test]
fn left_sidebar_focus_syncs_cursor_and_nav_switches_viewed_session_live() {
    let mut s1 = sample_session("s1", 1, "First");
    s1.bucket = Some(TriageBucket::Running);
    s1.phase = SessionPhase::Working;
    s1.triage.cluster = Some("alpha".into());

    let mut s2 = sample_session("s2", 2, "Second");
    s2.bucket = Some(TriageBucket::Idle);
    s2.triage.cluster = Some("beta".into());

    let mut s3 = sample_session("s3", 3, "Third");
    s3.bucket = Some(TriageBucket::Idle);
    s3.triage.cluster = Some("beta".into());

    let mut app = seed_app(vec![s1.clone(), s2.clone(), s3.clone()]);
    app.view.switch_session_draft(Some(&s3.id));
    app.view.left_cursor_idx = 0;

    // 1. Alt+H syncs cursor to viewed_session_id (s3 at index 2).
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    assert_eq!(app.view.left_cursor_idx, 2);

    // Leader h also syncs cursor when returning from CenterComposer.
    app.set_focus(FocusPane::CenterComposer);
    app.view.left_cursor_idx = 0;
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE), 1_010);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    assert_eq!(app.view.left_cursor_idx, 2);

    // 2. Boundary press at bottom emits no duplicate load; moving up/down switches live and keeps focus.
    let cmds_edge = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_020);
    assert!(cmds_edge.is_empty());
    assert_eq!(app.view.viewed_session_id(), Some(&s3.id));

    let cmds_k = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 1_030);
    assert_eq!(cmds_k, vec![HubCommand::LoadSessionDetail(s2.id.clone())]);
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));
    assert_eq!(app.view.left_cursor_idx, 1);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);

    let cmds_up = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_040);
    assert_eq!(cmds_up, vec![HubCommand::LoadSessionDetail(s1.id.clone())]);
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
    assert_eq!(app.view.left_cursor_idx, 0);

    let cmds_down = app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 1_050);
    assert_eq!(cmds_down, vec![HubCommand::LoadSessionDetail(s2.id.clone())]);
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));
    assert_eq!(app.view.left_cursor_idx, 1);

    let cmds_g = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 1_060);
    assert_eq!(cmds_g, vec![HubCommand::LoadSessionDetail(s1.id.clone())]);
    assert_eq!(app.view.left_cursor_idx, 0);

    let cmds_big_g = app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), 1_070);
    assert_eq!(cmds_big_g, vec![HubCommand::LoadSessionDetail(s3.id.clone())]);
    assert_eq!(app.view.left_cursor_idx, 2);

    // 3. Enter while s3 is already hydrating moves focus without duplicate LoadSessionDetail.
    assert!(app.replica.is_hydrating(&s3.id));
    let cmds_enter_hydrating = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_080);
    assert!(cmds_enter_hydrating.is_empty());
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // 'l' when viewed == cursor but detail missing and not hydrating DOES load detail.
    app.set_focus(FocusPane::LeftSessions);
    app.replica.hydrating_session = None;
    app.replica.active_detail = None;
    let cmds_l_reload = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_090);
    assert_eq!(cmds_l_reload, vec![HubCommand::LoadSessionDetail(s3.id.clone())]);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // 4. Filtered-out viewed_session_id clamps cursor safely on focus entry.
    app.view.cluster_filter = Some("alpha".into());
    app.view.left_cursor_idx = 5;
    app.force_refresh_frozen_slots(1_100);
    app.view.left_cursor_idx = 5;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_110);
    assert_eq!(app.view.left_cursor_idx, 0);
    app.view.cluster_filter = None;
    app.force_refresh_frozen_slots(1_120);

    // 5. Visual mode ('v') extends range without switching viewed_session_id.
    app.view.switch_session_draft(Some(&s1.id));
    app.view.left_cursor_idx = 0;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), 1_130);
    let cmds_vis_j = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_140);
    assert!(cmds_vis_j.is_empty());
    assert_eq!(app.view.left_cursor_idx, 1);
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_150);

    // 6. Moving onto a tombstoned row during freeze does not switch viewed_session_id to it.
    app.view.switch_session_draft(Some(&s1.id));
    app.view.left_cursor_idx = 0;
    app.view.frozen_slots.freeze(1_200);
    let mut s2_arch = s2.clone();
    s2_arch.lifecycle = LifecycleState::Archived {
        archived_at_ms: 1_210,
        parked_before_archive: false,
    };
    s2_arch.bucket = None;
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::SessionUpsert { session: s2_arch },
        },
        1_210,
    );
    assert!(app.view.frozen_slots.is_tombstoned(&s2.id));
    let cmds_tomb = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_220);
    assert!(cmds_tomb.is_empty());
    assert_eq!(app.view.left_cursor_idx, 1);
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));

    // 7. Leaving LeftSessions clears visual_select so returning resumes live navigation.
    app.flush_expired_freezes(3_000);
    app.view.switch_session_draft(Some(&s1.id));
    app.view.left_cursor_idx = 0;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), 3_010);
    assert!(app.view.visual_select.is_active());
    app.set_focus(FocusPane::CenterComposer);
    assert!(!app.view.visual_select.is_active());

    // 8. Selecting another session via SessionSwitcher while LeftSessions is focused syncs left_cursor_idx.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 3_020);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    assert_eq!(app.view.left_cursor_idx, 0);
    app.open_switcher("", 3_030);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE), 3_040);
    assert_eq!(app.view.viewed_session_id(), Some(&s3.id));
    assert_eq!(app.view.left_cursor_idx, 1); // s2 was archived; live order is [s1, s3]
}
fn buffer_row_text(term: &ratatui::Terminal<ratatui::backend::TestBackend>, y: u16) -> String {
    let buf = term.backend().buffer();
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<Vec<_>>()
        .join("")
}

fn slice_row_text(
    term: &ratatui::Terminal<ratatui::backend::TestBackend>,
    rect: ratatui::layout::Rect,
    y: u16,
) -> String {
    let buf = term.backend().buffer();
    (rect.x..rect.x + rect.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<Vec<_>>()
        .join("")
}

#[test]
fn btw_docked_composer_expands_caps_and_tracks_cursor() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );

    let draw = |app: &mut App, w: u16, h: u16| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &theme,
                100,
            ));
        })
        .unwrap();
        let cursor = ratatui::backend::Backend::get_cursor_position(term.backend_mut()).ok();
        let frame_out = out.unwrap();
        app.apply_frame_output(frame_out);
        (term, cursor)
    };

    // Short 1-line text uses 1 row flush at y=23 (bottom rule and 3-row HUD hidden in /btw mode).
    app.view.btw_editor.set_text("hi".to_string());
    let (term1, cur1) = draw(&mut app, 120, 24);
    let right1 = app.view.hit_map.slot_right.expect("right dock rendered");
    let r1_line23 = slice_row_text(&term1, right1, 23);
    assert!(slice_row_text(&term1, right1, 22).contains('─'));
    assert!(r1_line23.contains("› hi"));
    let lead1_x = right1.x + r1_line23.find("› ").expect("lead prefix") as u16;
    assert_eq!(cur1.map(|p| (p.x, p.y)), Some((lead1_x + 2 + 2, 23)));

    // Explicit 3-line text expands docked composer to 3 rows and moves cursor to bottom row.
    app.view.btw_editor.set_text("one\ntwo\nthree".to_string());
    let (term3, cur3) = draw(&mut app, 120, 24);
    let right3 = app.view.hit_map.slot_right.expect("right dock rendered");
    let r3_line21 = slice_row_text(&term3, right3, 21);
    assert!(slice_row_text(&term3, right3, 20).contains('─'));
    assert!(r3_line21.contains("› one"));
    assert!(slice_row_text(&term3, right3, 22).contains("two"));
    assert!(slice_row_text(&term3, right3, 23).contains("three"));
    let lead3_x = right3.x + r3_line21.find("› ").expect("lead prefix") as u16;
    assert_eq!(cur3.map(|p| (p.x, p.y)), Some((lead3_x + 2 + 5, 23)));

    // Long single-line text wraps across multiple rows instead of staying clipped to 1 row.
    let long_line = "abcdefghij ".repeat(9);
    app.view.btw_editor.set_text(long_line);
    let (term_wrap, cur_wrap) = draw(&mut app, 120, 24);
    let right_wrap = app.view.hit_map.slot_right.expect("right dock rendered");
    assert!(slice_row_text(&term_wrap, right_wrap, 20).contains('─'));
    assert!(slice_row_text(&term_wrap, right_wrap, 21).contains("› abcdefghij"));
    assert!(slice_row_text(&term_wrap, right_wrap, 23).contains("abcdefghij"));
    assert_eq!(cur_wrap.map(|p| p.y), Some(23));

    // >4 explicit lines cap at 4 rows (rows 20..=23) and scroll to the cursor row.
    app.view
        .btw_editor
        .set_text("L1\nL2\nL3\nL4\nL5\nL6".to_string());
    let (term_cap, cur_cap) = draw(&mut app, 120, 24);
    let right_cap = app.view.hit_map.slot_right.expect("right dock rendered");
    assert!(slice_row_text(&term_cap, right_cap, 19).contains('─'));
    assert!(slice_row_text(&term_cap, right_cap, 20).contains("L3"));
    assert!(slice_row_text(&term_cap, right_cap, 23).contains("L6"));
    assert_eq!(cur_cap.map(|p| p.y), Some(23));

    // Short terminal height (<14) caps composer at 2 rows.
    let (term_short, cur_short) = draw(&mut app, 120, 12);
    let right_short = app.view.hit_map.slot_right.expect("right dock rendered");
    assert!(slice_row_text(&term_short, right_short, 9).contains('─'));
    assert!(slice_row_text(&term_short, right_short, 10).contains("L5"));
    assert!(slice_row_text(&term_short, right_short, 11).contains("L6"));
    assert_eq!(cur_short.map(|p| p.y), Some(11));

    // Minimum body height (height=5 -> body_inner.height=3) clamps composer to 1 row so body stays visible.
    let (term_min, cur_min) = draw(&mut app, 120, 5);
    let right_min = app.view.hit_map.slot_right.expect("right dock rendered");
    assert!(slice_row_text(&term_min, right_min, 2).contains("Side-chat ready"));
    assert!(slice_row_text(&term_min, right_min, 3).contains('─'));
    assert!(slice_row_text(&term_min, right_min, 4).contains("L6"));
    assert_eq!(cur_min.map(|p| p.y), Some(4));
}

#[test]
fn btw_fullscreen_composer_expands_and_keeps_70_line_messages() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let seventy_lines = (1..=70)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.btw_tabs[0].messages.push(ChatMessage {
            id: "bm-1".into(),
            role: MessageRole::Assistant,
            text: seventy_lines,
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        });
    }
    app.view.fullscreen_btw = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);
    app.view.btw_editor.set_text("alpha\nbeta\ngamma".to_string());
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 100);
        app.apply_frame_output(out);
    })
    .unwrap();
    let cursor = ratatui::backend::Backend::get_cursor_position(term.backend_mut()).ok();

    assert!(buffer_row_text(&term, 19).contains("line-70"));
    assert!(buffer_row_text(&term, 20).contains('─'));
    let row21 = buffer_row_text(&term, 21);
    let row22 = buffer_row_text(&term, 22);
    let row23 = buffer_row_text(&term, 23);
    assert!(row21.contains("/btw › alpha"), "row21={row21:?}");
    let lead_col = row21.find("/btw › ").expect("lead prefix") as u16;
    assert!(row22.contains("       beta"), "row22={row22:?}");
    assert!(row23.contains("       gamma"), "row23={row23:?}");
    assert_eq!(cursor.map(|p| (p.x, p.y)), Some((lead_col + 7 + 5, 23)));
}

#[test]
fn alt_h_and_alt_l_move_focus_directionally_across_visible_panes() {
    let s1 = sample_session("s1", 1, "One");
    let s2 = sample_session("s2", 2, "Two");
    let mut app = seed_app(vec![s1, s2]);
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let render_at = |app: &mut App, w: u16, h: u16| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
            app.apply_frame_output(out);
        })
        .unwrap();
    };
    let alt = |ch: char| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);

    // All 3 panes visible at 120x24: clamp on edges, traverse Center <-> Left / Right.
    app.view.left_cursor_idx = 99;
    render_at(&mut app, 120, 24);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('h'), 1_000);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    assert!(app.view.frozen_slots.is_frozen(1_000));
    assert_eq!(app.view.left_cursor_idx, 0);
    let _ = app.handle_key(alt('h'), 1_010);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    let _ = app.handle_key(alt('l'), 1_020);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('l'), 1_030);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(alt('l'), 1_040);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(alt('h'), 1_050);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('h'), 1_060);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);

    // Hidden left sidebar is skipped (never reopened by Alt+H).
    app.view.show_left_sidebar = false;
    app.set_focus(FocusPane::RightDock);
    let _ = app.handle_key(alt('h'), 1_070);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('h'), 1_080);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(!app.view.show_left_sidebar);

    // Toggle left sidebar on via Alt+, and immediately press Alt+H without intermediate render.
    render_at(&mut app, 120, 24);
    let _ = app.handle_key(alt(','), 1_090);
    assert!(app.view.show_left_sidebar);
    let _ = app.handle_key(alt('h'), 1_095);
    assert_eq!(app.view.focus, FocusPane::LeftSessions);

    // Hidden right dock is skipped (never reopened by Alt+L).
    app.view.show_right_dock = false;
    let _ = app.handle_key(alt('l'), 1_100);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('l'), 1_110);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(!app.view.show_right_dock);

    // Toggle right dock on via Alt+. and immediately press Alt+L without intermediate render.
    render_at(&mut app, 120, 24);
    let _ = app.handle_key(alt('.'), 1_112);
    assert!(app.view.show_right_dock);
    let _ = app.handle_key(alt('l'), 1_114);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    // Pinned leader rail suppresses left sidebar when right dock is visible.
    app.view.show_left_sidebar = true;
    app.view.show_right_dock = true;
    app.view.leader_pinned = true;
    app.set_focus(FocusPane::CenterComposer);
    render_at(&mut app, 120, 24);
    let _ = app.handle_key(alt('h'), 1_116);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    app.view.leader_pinned = false;

    // Narrow breakpoints: 90x24 hides left only; 70x24 hides both.
    app.view.show_left_sidebar = true;
    app.view.show_right_dock = true;
    app.set_focus(FocusPane::CenterComposer);
    render_at(&mut app, 90, 24);
    let _ = app.handle_key(alt('h'), 1_120);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('l'), 1_130);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(alt('h'), 1_140);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    render_at(&mut app, 70, 24);
    let _ = app.handle_key(alt('h'), 1_150);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    let _ = app.handle_key(alt('l'), 1_160);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // Fullscreen BTW and board ignore Alt+H / Alt+L.
    render_at(&mut app, 120, 24);
    app.view.fullscreen_btw = true;
    app.set_focus(FocusPane::RightDock);
    let _ = app.handle_key(alt('h'), 1_170);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    app.view.fullscreen_btw = false;

    app.view.fullscreen_board = true;
    app.set_focus(FocusPane::CenterComposer);
    let _ = app.handle_key(alt('l'), 1_180);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    app.view.fullscreen_board = false;

    // Leader h / l use the same directional movement.
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_190);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE), 1_200);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
}

#[test]
fn alt_b_and_slash_btw_auto_focus_and_toggle_semantics() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let alt = |ch: char| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let render_at = |app: &mut App, w: u16, h: u16| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
            app.apply_frame_output(out);
        })
        .unwrap();
    };

    render_at(&mut app, 120, 24);
    app.view.btw_editor.enter_normal_mode();
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // Alt+B from Margin opens /btw, focuses RightDock, and accepts Insert typing immediately.
    let _ = app.handle_key(alt('b'), 1_010);
    assert!(app.view.show_right_dock);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 1_012);
    assert_eq!(app.view.btw_editor.text, "x");
    app.view.btw_editor.clear();

    // Move focus away via Alt+H; Alt+B focuses /btw again without closing it.
    let _ = app.handle_key(alt('h'), 1_020);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    let _ = app.handle_key(alt('b'), 1_030);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    // Resize 120 -> 70 while /btw is focused: Alt+B opens fullscreen_btw (not closing to Margin).
    render_at(&mut app, 70, 24);
    let _ = app.handle_key(alt('b'), 1_035);
    assert!(app.view.fullscreen_btw);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    // Exiting fullscreen_btw on <80 cols via Esc, Ctrl+C, and Alt+F re-homes focus to CenterComposer.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_036);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    let _ = app.handle_key(alt('b'), 1_037);
    assert!(app.view.fullscreen_btw);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_038);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    let _ = app.handle_key(alt('b'), 1_039);
    assert!(app.view.fullscreen_btw);
    let _ = app.handle_key(alt('f'), 1_039);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // Back at 120 cols: Alt+B while /btw is focused toggles back to Margin + CenterComposer.
    render_at(&mut app, 120, 24);
    let _ = app.handle_key(alt('b'), 1_039);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(alt('b'), 1_040);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // Alt+B from RightDock in Margin mode switches to Btw and keeps focus in RightDock.
    app.set_focus(FocusPane::RightDock);
    let _ = app.handle_key(alt('b'), 1_042);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    // Right dock hidden while mode is already Btw: Alt+B shows dock and focuses it.
    app.view.show_right_dock = false;
    let _ = app.handle_key(alt('b'), 1_050);
    assert!(app.view.show_right_dock);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);

    // Narrow terminal (<80 cols): Alt+B opens fullscreen_btw; second Alt+B exits to Margin + Center.
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Margin;
    app.set_focus(FocusPane::CenterComposer);
    render_at(&mut app, 70, 24);
    let _ = app.handle_key(alt('b'), 1_060);
    assert!(app.view.fullscreen_btw);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(alt('b'), 1_070);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // Fullscreen board ignores Alt+B.
    app.view.fullscreen_board = true;
    let _ = app.handle_key(alt('b'), 1_075);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    app.view.fullscreen_board = false;

    // /btw slash command focuses RightDock in Insert mode (with and without question).
    render_at(&mut app, 120, 24);
    app.view.btw_editor.enter_normal_mode();
    let _ = crate::input::slash::dispatch_slash_command(
        &mut app,
        SlashCommand::Btw { question: None },
        1_080,
    );
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 1_082);
    assert_eq!(app.view.btw_editor.text, "y");
    app.view.btw_editor.clear();

    app.set_focus(FocusPane::CenterComposer);
    app.view.btw_editor.enter_normal_mode();
    let cmds = crate::input::slash::dispatch_slash_command(
        &mut app,
        SlashCommand::Btw {
            question: Some("check".into()),
        },
        1_090,
    );
    assert_eq!(cmds.len(), 1);
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE), 1_092);
    assert_eq!(app.view.btw_editor.text, "z");
    app.view.btw_editor.clear();

    // Leader b toggles /btw off and back on with focus.
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE), 1_100);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE), 1_110);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Btw);
    assert_eq!(app.view.focus, FocusPane::RightDock);
}
#[test]
fn chat_and_details_render_markdown_tables_copy_and_selection_parity() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Markdown");
    let mut app = seed_app(vec![s1]);
    let reply = "\
# Overview

Here is **bold text wrapping cleanly** and [lib.rs](file:///repo/lib.rs#L12-L34).

| Col A | Col B |
| --- | ---: |
| `x\\|y` | 42 |

````md
```rust
let outer = 1;
```
````

<details open>
<summary>Nested</summary>
Inside **details** with `</details>` literal.

```rust
fn inside_details() {}
```
</details>";

    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: reply.into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }

    for no_bg in [false, true] {
        let th = crate::theme::ThemeStyles::from_palette(
            crate::widgets::dms_theme::default_ghostty_fallback_palette(no_bg),
        );
        let mut term = Terminal::new(TestBackend::new(100, 48)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());

        let buf = term.backend().buffer();
        let pane = app.view.hit_map.pane_rects[1];
        let mut lines_str = Vec::new();
        for y in pane.y..pane.y + pane.height {
            let mut row = String::new();
            for x in pane.x..pane.x + pane.width {
                row.push_str(buf[(x, y)].symbol());
            }
            lines_str.push(row.trim_end().to_string());
        }
        let joined = lines_str.join("\n");
        assert!(joined.contains("lib.rs:12-34"), "no_bg={no_bg}: {joined}");
        assert!(!joined.contains("file://"), "no_bg={no_bg}: {joined}");
        assert!(joined.contains("┌"), "missing table box border: {joined}");
        assert!(joined.contains("x|y"), "escaped pipe broken: {joined}");
        assert!(joined.contains("let outer = 1;"), "4-tick fence broken: {joined}");
        assert!(joined.contains("fn inside_details() {}"), "details fence missing: {joined}");
        assert!(joined.contains("`</details>`") || joined.contains("</details>"), "details literal dropped: {joined}");
        assert!(
            app.view
                .hit_map
                .code_copy_hitboxes
                .iter()
                .any(|(_, p)| p == "fn inside_details() {}"),
            "missing clickable [copy] inside expanded <details>"
        );
        // Drag-selection extract_text matches screen row text 1:1.
        for (i, plain) in app.view.hit_map.pane_lines[1].iter().enumerate() {
            assert_eq!(plain, &lines_str[i], "pane_lines[{i}] mismatch vs buffer");
        }
    }
}

#[test]
fn btw_dock_and_fullscreen_render_markdown_beyond_64_lines_with_hitboxes() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "BTW MD");
    let mut app = seed_app(vec![s1]);
    let long_items: String = (1..=70).map(|i| format!("- Item {i}\n")).collect();
    let asst_md = format!(
        "## Side\n\n{long_items}\n```rs\nfn side() {{}}\n```\n\n<details open>\n<summary>Side Det</summary>\nInner **bold**\n</details>"
    );
    if let Some(ref mut det) = app.replica.active_detail {
        det.active_btw_tab = Some("tab-1".into());
        det.btw_tabs = vec![BtwTab {
            id: "tab-1".into(),
            index: 1,
            model_name: "M1".into(),
            conversation_id: None,
            messages: vec![
                ChatMessage {
                    id: "u1".into(),
                    role: MessageRole::User,
                    text: "Check **this**".into(),
                    thought: None,
                    created_at_ms: 100,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                },
                ChatMessage {
                    id: "a1".into(),
                    role: MessageRole::Assistant,
                    text: asst_md,
                    thought: None,
                    created_at_ms: 110,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                    telemetry: None,
                },
            ],
            working: false,
            queued_prompts: Vec::new(),
        }];
    }
    app.view.show_right_dock = true;
    app.view.right_dock_mode = crate::state::view::RightDockMode::Btw;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    for fullscreen in [false, true] {
        app.view.fullscreen_btw = fullscreen;
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        let fo = out.unwrap();
        app.apply_frame_output(fo);
        let btw_text = app.view.hit_map.pane_lines[2].join("\n");
        assert!(btw_text.contains("Item 70"), "fullscreen={fullscreen} truncated <64 lines: {btw_text}");
        assert!(btw_text.contains("fn side() {}"), "fullscreen={fullscreen} missing code: {btw_text}");
        assert!(btw_text.contains("Side Det"), "fullscreen={fullscreen} missing details: {btw_text}");
        assert!(
            app.view
                .hit_map
                .code_copy_hitboxes
                .iter()
                .any(|(_, p)| p == "fn side() {}"),
            "fullscreen={fullscreen} missing btw copy hitbox"
        );
        assert!(
            app.view
                .hit_map
                .details_hitboxes
                .iter()
                .any(|(_, k, _)| k.contains("btw:tab-1:")),
            "fullscreen={fullscreen} missing btw details hitbox"
        );
    }
}
fn render_chat_lines_with_buf(
    app: &mut App,
    width: u16,
    height: u16,
    now_ms: u64,
) -> (Vec<String>, ratatui::buffer::Buffer) {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut frame_out = None;
    term.draw(|f| {
        frame_out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &theme,
            now_ms,
        ));
    })
    .unwrap();
    app.apply_frame_output(frame_out.unwrap());
    let buf = term.backend().buffer().clone();
    let lines = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (lines, buf)
}

fn find_cell_x(buf: &ratatui::buffer::Buffer, y: u16, needle: &str) -> Option<u16> {
    let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    let byte_idx = row.find(needle)?;
    Some(unicode_width::UnicodeWidthStr::width(&row[..byte_idx]) as u16)
}

fn make_tool(
    id: &str,
    kind: &str,
    verb_done: &str,
    verb_active: &str,
    target: &str,
    status: &str,
) -> agy_protocol::session::ToolCallView {
    agy_protocol::session::ToolCallView {
        id: id.into(),
        kind: kind.into(),
        verb_done: verb_done.into(),
        verb_active: verb_active.into(),
        badge_glyph: "RS".into(),
        badge_role: "rust".into(),
        target: target.into(),
        line_range: None,
        added: 0,
        removed: 0,
        status: status.into(),
        error_preview: None,
        raw_output: None,
        expanded: false,
    }
}

#[test]
fn explore_group_dims_and_expands_without_dumping_raw_read_body() {
    let s1 = sample_session("s1", 1, "Explore tools");
    let mut app = App::new("/tmp/repo".into());
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.switch_session_draft(Some(&s1.id));

    let mut r1 = make_tool("r1", "read", "Analyzed", "Analyzing", "/tmp/repo/crates/a.rs", "completed");
    r1.line_range = Some("L1-40".into());
    r1.raw_output = Some("RAW_SECRET_FILE_BODY".into());
    let r2 = make_tool("r2", "read", "Read", "Reading", "/tmp/repo/crates/b.rs", "completed");
    let r3 = make_tool("r3", "read", "Read", "Reading", "/tmp/repo/crates/c.rs", "completed");
    let g1 = make_tool("g1", "search", "Searched", "Searching", "ToolCallView", "completed");
    let g2 = make_tool("g2", "search", "Searched", "Searching", "details_hitboxes", "completed");

    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1,
        messages: vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: "Done.".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: vec![r1, r2, r3, g1, g2],
            is_recovered: false,
            telemetry: None,
        }],
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 1,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    });

    let (lines, buf) = render_chat_lines_with_buf(&mut app, 120, 24, 1_000);
    let screen = lines.join("\n");
    let rollup_y = lines
        .iter()
        .position(|l| l.contains("· 5 tools ▸"))
        .unwrap_or_else(|| panic!("missing compact rollup row:\n{screen}")) as u16;
    assert!(!screen.contains("Read 3 files"), "tool groups must start folded under turn rollup:\n{screen}");
    assert!(!screen.contains("RAW_SECRET_FILE_BODY"), "read body leaked:\n{screen}");
    let dot_x = find_cell_x(&buf, rollup_y, "·").unwrap();
    assert!(buf[(dot_x, rollup_y)].modifier.contains(ratatui::style::Modifier::DIM));

    // Click the compact turn rollup row to reveal grouped tools.
    let (turn_rect, _, _) = app
        .view
        .hit_map
        .details_hitboxes
        .iter()
        .find(|(_, key, _)| key.starts_with("turn:"))
        .cloned()
        .expect("missing turn rollup hitbox");
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: turn_rect.x + 2,
        row: turn_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    let (mid_lines, mid_buf) = render_chat_lines_with_buf(&mut app, 120, 24, 1_050);
    let mid_screen = mid_lines.join("\n");
    let row_y = mid_lines
        .iter()
        .position(|l| l.contains("Read 3 files, searched 2 patterns"))
        .unwrap_or_else(|| panic!("missing grouped explore row:\n{mid_screen}")) as u16;
    assert!(mid_lines[row_y as usize].contains("▸"), "expected collapsed arrow: {}", mid_lines[row_y as usize]);
    assert!(!mid_screen.contains("[RS]"), "badge should be removed:\n{mid_screen}");
    assert!(!mid_screen.contains("##L"), "double hash must not appear:\n{mid_screen}");
    assert!(!mid_screen.contains("RAW_SECRET_FILE_BODY"), "read body leaked:\n{mid_screen}");

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let text_x = find_cell_x(&mid_buf, row_y, "Read 3 files").unwrap();
    let cell = &mid_buf[(text_x, row_y)];
    assert!(cell.modifier.contains(ratatui::style::Modifier::DIM), "group row must be dimmed");
    assert_ne!(
        cell.fg,
        crate::theme::to_ratatui_color(theme.palette.text_primary),
        "group row must not use bright primary foreground"
    );

    // Click the grouped header row hitbox to expand.
    let (rect, _, _) = app
        .view
        .hit_map
        .details_hitboxes
        .iter()
        .find(|(_, key, _)| key.starts_with("toolgrp:"))
        .cloned()
        .expect("missing toolgrp hitbox");
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: rect.x + 2,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
    let (expanded_lines, _) = render_chat_lines_with_buf(&mut app, 120, 24, 1_100);
    let exp_screen = expanded_lines.join("\n");
    assert!(exp_screen.contains("▾"), "expected expanded arrow:\n{exp_screen}");
    assert!(exp_screen.contains("⎿  Read crates/a.rs#L1-40"), "missing relative path + #L range:\n{exp_screen}");
    assert!(exp_screen.contains("⎿  Searched ToolCallView"), "missing search child:\n{exp_screen}");
    assert!(!exp_screen.contains("RAW_SECRET_FILE_BODY"), "expanded read must not dump raw body:\n{exp_screen}");
}

#[test]
fn edit_group_summarizes_counts_and_expands_compact_diff() {
    let s1 = sample_session("s1", 1, "Edit tools");
    let mut app = App::new("/tmp/repo".into());
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.switch_session_draft(Some(&s1.id));

    let mut e1 = make_tool("e1", "edit", "Edited", "Editing", "/tmp/repo/src/a.rs", "completed");
    e1.added = 3;
    e1.removed = 1;
    e1.raw_output = Some("- old_line\n+ new_line".into());
    let mut e2 = make_tool("e2", "edit", "Edited", "Editing", "/tmp/repo/src/b.rs", "completed");
    e2.added = 2;
    e2.removed = 4;
    e2.raw_output = Some("- bye\n+ hello".into());

    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1,
        messages: vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: "Updated.".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: vec![e1, e2],
            is_recovered: false,
            telemetry: None,
        }],
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 1,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    });

    let (collapsed, _) = render_chat_lines_with_buf(&mut app, 120, 24, 1_000);
    let col_screen = collapsed.join("\n");
    assert!(col_screen.contains("· 2 tools · 2 files +5 -5 ▸"), "unexpected compact edit rollup:\n{col_screen}");
    assert!(!col_screen.contains("- old_line"), "diff should start collapsed:\n{col_screen}");

    // Ctrl+O toggles verbose mode open.
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL), 1_050);
    let (expanded, _) = render_chat_lines_with_buf(&mut app, 120, 24, 1_100);
    let exp_screen = expanded.join("\n");
    assert!(exp_screen.contains("Edited 2 files (a.rs, b.rs) +5 -5 ▾"), "missing expanded edit header:\n{exp_screen}");
    assert!(exp_screen.contains("⎿  Edited src/a.rs +3 -1"), "missing child edit header:\n{exp_screen}");
    assert!(exp_screen.contains("- old_line"), "missing removed diff preview:\n{exp_screen}");
    assert!(exp_screen.contains("+ new_line"), "missing added diff preview:\n{exp_screen}");
}

#[test]
fn failed_tool_splits_group_and_renders_expanded_in_red() {
    let s1 = sample_session("s1", 1, "Error hoist");
    let mut app = App::new("/tmp/repo".into());
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.switch_session_draft(Some(&s1.id));

    let r1 = make_tool("r1", "read", "Read", "Reading", "/tmp/repo/a.rs", "completed");
    let r2 = make_tool("r2", "read", "Read", "Reading", "/tmp/repo/b.rs", "completed");
    let mut fail = make_tool("r3", "read", "Read", "Reading", "/tmp/repo/missing.rs", "failed");
    fail.error_preview = Some("file does not exist".into());
    let r4 = make_tool("r4", "read", "Read", "Reading", "/tmp/repo/c.rs", "completed");

    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1,
        messages: vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: 100,
            tool_calls: vec![r1, r2, fail, r4],
            is_recovered: false,
            telemetry: None,
        }],
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 1,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    });

    let (lines, buf) = render_chat_lines_with_buf(&mut app, 120, 24, 1_000);
    let screen = lines.join("\n");
    let rollup_y = lines
        .iter()
        .position(|l| l.contains("· 4 tools · ✗ 1 failed ▸"))
        .unwrap_or_else(|| panic!("expected compact failed rollup:\n{screen}")) as u16;
    assert!(!screen.contains("file does not exist"), "error preview must fold under compact rollup:\n{screen}");
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let fail_x = find_cell_x(&buf, rollup_y, "✗").unwrap();
    assert_eq!(buf[(fail_x, rollup_y)].fg, crate::theme::to_ratatui_color(theme.palette.alert_red));

    // Clicking the compact rollup expands the grouped tools and hoisted red failure.
    let (turn_rect, _, _) = app
        .view
        .hit_map
        .details_hitboxes
        .iter()
        .find(|(_, key, _)| key.starts_with("turn:"))
        .cloned()
        .expect("missing turn rollup hitbox");
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: turn_rect.x + 2,
        row: turn_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    let (exp_lines, exp_buf) = render_chat_lines_with_buf(&mut app, 120, 24, 1_050);
    let exp_screen = exp_lines.join("\n");
    assert!(exp_screen.contains("Read 2 files (a.rs, b.rs) ▸"), "expected leading read group:\n{exp_screen}");
    let fail_y = exp_lines
        .iter()
        .position(|l| l.contains("✗ Read missing.rs ▾"))
        .unwrap_or_else(|| panic!("expected hoisted failed read:\n{exp_screen}")) as u16;
    assert!(exp_screen.contains("⎿  file does not exist"), "error preview must render expanded:\n{exp_screen}");
    assert!(exp_screen.contains("· Read c.rs"), "expected trailing single read:\n{exp_screen}");
    let x_col = find_cell_x(&exp_buf, fail_y, "✗").unwrap();
    assert_eq!(exp_buf[(x_col, fail_y)].fg, crate::theme::to_ratatui_color(theme.palette.alert_red));
}

#[test]
fn streaming_tool_group_shows_spinner_then_settles_dimmed() {
    let mut s1 = sample_session("s1", 1, "Live stream");
    s1.phase = SessionPhase::Working;
    s1.started_work_at_ms = Some(200);
    let mut app = App::new("/tmp/repo".into());
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.switch_session_draft(Some(&s1.id));

    let r1 = make_tool("r1", "read", "Read", "Reading", "/tmp/repo/a.rs", "completed");
    let r2 = make_tool("r2", "read", "Read", "Reading", "/tmp/repo/b.rs", "running");

    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1,
        messages: vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: String::new(),
            thought: None,
            created_at_ms: 100,
            tool_calls: vec![r1, r2],
            is_recovered: false,
            telemetry: None,
        }],
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 1,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    });

    let now_ms = 2_200;
    let spinner = crate::app::spinner_frame(now_ms);
    let (live_lines, live_buf) = render_chat_lines_with_buf(&mut app, 120, 24, now_ms);
    let live_screen = live_lines.join("\n");
    assert!(
        live_screen.contains(&format!("{spinner} Reading b.rs · 2 tools ▸")),
        "expected 2-line live rollup header:\n{live_screen}"
    );
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let time_y = live_lines
        .iter()
        .position(|l| l.contains("     2s"))
        .unwrap_or_else(|| panic!("expected white live elapsed row:\n{live_screen}")) as u16;
    let time_x = find_cell_x(&live_buf, time_y, "2s").unwrap();
    assert_eq!(live_buf[(time_x, time_y)].fg, crate::theme::to_ratatui_color(theme.palette.text_primary));
    assert!(!live_buf[(time_x, time_y)].modifier.contains(ratatui::style::Modifier::DIM));

    // Complete second read and settle session Idle.
    let det = app.replica.active_detail.as_mut().unwrap();
    det.messages[0].tool_calls[1].status = "completed".into();
    det.summary.phase = SessionPhase::Idle;
    det.summary.started_work_at_ms = None;
    let (done_lines, done_buf) = render_chat_lines_with_buf(&mut app, 120, 24, now_ms + 500);
    let done_screen = done_lines.join("\n");
    let done_y = done_lines
        .iter()
        .position(|l| l.contains("· 2 tools ▸"))
        .unwrap_or_else(|| panic!("expected settled compact rollup:\n{done_screen}")) as u16;
    let dot_x = find_cell_x(&done_buf, done_y, "·").unwrap();
    assert!(done_buf[(dot_x, done_y)].modifier.contains(ratatui::style::Modifier::DIM));

    // Ctrl+O expands the underlying settled read group.
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL), now_ms + 520);
    let (verb_lines, verb_buf) = render_chat_lines_with_buf(&mut app, 120, 24, now_ms + 550);
    let verb_screen = verb_lines.join("\n");
    let grp_y = verb_lines
        .iter()
        .position(|l| l.contains("· Read 2 files (a.rs, b.rs) ▾"))
        .unwrap_or_else(|| panic!("expected settled group row in verbose mode:\n{verb_screen}")) as u16;
    let grp_dot_x = find_cell_x(&verb_buf, grp_y, "·").unwrap();
    assert!(verb_buf[(grp_dot_x, grp_y)].modifier.contains(ratatui::style::Modifier::DIM));
}

#[test]
fn leader_l_and_h_exit_fullscreen_btw_and_focus_center_when_narrow() {
    let s1 = sample_session("s1", 1, "Narrow");
    let mut app = seed_app(vec![s1]);
    app.view.hit_map.frame_width = 70;
    app.view.fullscreen_btw = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);

    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_000);
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
}

#[test]
fn question_dock_collapse_expand_preserves_draft_and_ignores_sse_churn() {
    use agy_protocol::session::{ElicitField, ElicitationRequest, ToastRecord, ToastSeverity};
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Chat");
    let mut app = seed_app(vec![s1]);
    app.replica.active_detail.as_mut().unwrap().messages.push(ChatMessage {
        id: "m1".into(),
        role: MessageRole::Assistant,
        text: "TRANSCRIPT_STAYS_VISIBLE".into(),
        thought: None,
        tool_calls: Vec::new(),
        created_at_ms: 10,
        is_recovered: false,
        telemetry: None,
    });

    let req = ElicitationRequest {
        request_id: "eq-1".into(),
        session_id: "s1".into(),
        toast_id: "t-eq-1".into(),
        is_url: false,
        title: "Setup".into(),
        message: "Pick settings".into(),
        url: None,
        fields: vec![
            ElicitField {
                name: "mode".into(),
                label: "Mode".into(),
                required: true,
                kind: ElicitFieldKind::Enum {
                    options: vec!["Fast".into(), "Safe".into()],
                    multi: false,
                },
            },
            ElicitField {
                name: "note".into(),
                label: "Note".into(),
                required: false,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            },
        ],
        created_at_ms: 10,
    };
    app.replica.active_toasts.push(ToastRecord {
        id: "t-eq-1".into(),
        dedupe_key: Some("elicit:eq-1".into()),
        session_id: Some("s1".into()),
        severity: ToastSeverity::ActionRequired,
        title: "Setup".into(),
        body: "DUPLICATE_TOAST_SHOULD_HIDE".into(),
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: 10,
        updated_at_ms: 10,
        expires_at_ms: None,
        resolved: false,
    });

    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 2,
            payload: HubPayload::ElicitationRequested {
                elicitation: req.clone(),
            },
        },
        20,
    );
    assert!(matches!(app.modal, AppModal::Elicitation { .. }));

    // Pick option 2 ("Safe") -> advances to tab 1 ("Note"), type partial text.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 30);
    for ch in "keep-me".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 40);
    }

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 28)).unwrap();
    let render_frame = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut screen = String::new();
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 50);
            app.view.hit_map = out.hit_map;
        })
        .unwrap();
        let buf = term.backend().buffer();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                screen.push_str(buf[(x, y)].symbol());
            }
            screen.push('\n');
        }
        screen
    };

    let expanded = render_frame(&mut term, &mut app);
    assert!(expanded.contains("TRANSCRIPT_STAYS_VISIBLE"));
    assert!(!expanded.contains("DUPLICATE_TOAST_SHOULD_HIDE"));
    assert!(expanded.contains("▾ Hide"));
    assert!(expanded.contains("keep-me"));

    // Click [ ▾ Hide ] to collapse.
    let hide_rect = app
        .view
        .hit_map
        .elicitation_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::ElicitationHit::ToggleCollapse)
        .map(|(r, _)| *r)
        .expect("ToggleCollapse hitbox missing");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hide_rect.x,
            row: hide_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        60,
    );
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.collapsed_elicitations.contains_key("eq-1"));

    // Another elicitation event on pending list must NOT auto-reopen collapsed eq-1.
    let mut req2 = req.clone();
    req2.request_id = "eq-2".into();
    req2.toast_id = "t-eq-2".into();
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 3,
            payload: HubPayload::ElicitationRequested { elicitation: req2 },
        },
        70,
    );
    assert!(matches!(
        &app.modal,
        AppModal::Elicitation { request_id, .. } if request_id == "eq-2"
    ));
    // Resolve eq-2: eq-1 is collapsed so modal must stay closed (None).
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 4,
            payload: HubPayload::ElicitationResolved {
                request_id: "eq-2".into(),
                action: agy_protocol::session::ElicitationReplyAction::Cancel,
            },
        },
        80,
    );
    assert_eq!(app.modal, AppModal::None);

    let collapsed = render_frame(&mut term, &mut app);
    assert!(collapsed.contains("Setup · 2/2 answered"));
    assert!(collapsed.contains("▸ Expand"));
    assert!(!collapsed.contains("DUPLICATE_TOAST_SHOULD_HIDE"));

    // Wheel scroll outside dock works while collapsed (scrolls chat transcript), and clicking collapsed bar re-expands with draft intact.
    let prev_scroll = app.view.scroll_offset_from_bottom;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
        85,
    );
    assert!(app.view.scroll_offset_from_bottom >= prev_scroll);
    let exp_rect = app
        .view
        .hit_map
        .elicitation_collapsed_rect
        .expect("collapsed bar rect missing");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: exp_rect.x + exp_rect.width.saturating_sub(2),
            row: exp_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        90,
    );
    match &app.modal {
        AppModal::Elicitation {
            request_id,
            values,
            text_editor,
            ui,
            ..
        } => {
            assert_eq!(request_id, "eq-1");
            assert_eq!(ui.active_tab, 1);
            assert_eq!(
                values.get("mode").and_then(|v| v.as_str()),
                Some("Safe")
            );
            assert_eq!(text_editor.text, "keep-me");
        }
        other => panic!("expected restored Elicitation modal, got {other:?}"),
    }
}

#[test]
fn question_dock_mouse_validation_other_inline_and_fullscreen_overlay() {
    use agy_protocol::session::{
        ElicitField, ElicitationReplyAction, ElicitationRequest,
    };
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Chat");
    let mut app = seed_app(vec![s1]);
    let req = ElicitationRequest {
        request_id: "eq-v".into(),
        session_id: "s1".into(),
        toast_id: "t-eq-v".into(),
        is_url: false,
        title: "Details".into(),
        message: "Provide details".into(),
        url: None,
        fields: vec![
            ElicitField {
                name: "color".into(),
                label: "Color".into(),
                required: false,
                kind: ElicitFieldKind::Enum {
                    options: vec!["Red".into(), "Blue".into()],
                    multi: false,
                },
            },
            ElicitField {
                name: "other".into(),
                label: "Other".into(),
                required: false,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            },
            ElicitField {
                name: "branch".into(),
                label: "Branch".into(),
                required: true,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            },
        ],
        created_at_ms: 10,
    };
    app.replica.pending_elicitations = vec![req.clone()];
    crate::reduce::action::open_elicitation_modal(&mut app, &req);

    // Move to paired virtual "Type your own answer" (index 2), press Enter to edit, type, Esc exits edit only.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 10);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 11);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 12);
    for ch in "Teal".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 13);
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 14);
    match &app.modal {
        AppModal::Elicitation { values, ui, .. } => {
            assert!(!ui.custom_editing);
            assert_eq!(values.get("other").and_then(|v| v.as_str()), Some("Teal"));
        }
        other => panic!("Esc from custom edit should stay open, got {other:?}"),
    }

    // Jump to Confirm tab (index 2) and click Submit with required "branch" empty -> jumps to tab 1 with error.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(110, 26)).unwrap();
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 15);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 16);
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 17);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    let submit_rect = app
        .view
        .hit_map
        .elicitation_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::ElicitationHit::Submit)
        .map(|(r, _)| *r)
        .expect("Submit hitbox missing on Confirm tab");
    let blocked = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: submit_rect.x,
            row: submit_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        18,
    );
    assert!(blocked.is_empty());
    match &app.modal {
        AppModal::Elicitation { ui, .. } => {
            assert_eq!(ui.active_tab, 1);
            assert!(ui.validation_error.as_deref().unwrap_or("").contains("required"));
        }
        other => panic!("expected validation error keeping modal open, got {other:?}"),
    }

    // Fill required branch in fullscreen_btw overlay mode and verify overlay renders & submits cleanly.
    app.view.fullscreen_btw = true;
    for ch in "main".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 19);
    }
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 20);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    assert!(app.view.hit_map.elicitation_dock_rect.is_some());

    // Advance to Confirm and hit Enter -> emits Accept with both custom other and branch.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 21);
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 22);
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::ReplyElicitation { request_id, req }]
            if request_id == "eq-v"
                && req.action == ElicitationReplyAction::Accept
                && req.values.get("other").and_then(|v| v.as_str()) == Some("Teal")
                && req.values.get("branch").and_then(|v| v.as_str()) == Some("main")
    ));
    assert_eq!(app.modal, AppModal::None);
}

#[test]
fn question_dock_wheel_scrolls_dock_inside_and_chat_outside() {
    use agy_protocol::session::{ElicitField, ElicitationRequest};
    use crossterm::event::{MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Chat");
    let mut app = seed_app(vec![s1]);
    let msgs = &mut app.replica.active_detail.as_mut().unwrap().messages;
    for i in 0..40 {
        msgs.push(ChatMessage {
            id: format!("m-{i}"),
            role: MessageRole::Assistant,
            text: format!("Line {i}"),
            thought: None,
            tool_calls: Vec::new(),
            created_at_ms: i as u64,
            is_recovered: false,
            telemetry: None,
        });
    }
    let req = ElicitationRequest {
        request_id: "eq-scroll".into(),
        session_id: "s1".into(),
        toast_id: "t-eq-scroll".into(),
        is_url: false,
        title: "Long".into(),
        message: "Pick one".into(),
        url: None,
        fields: vec![ElicitField {
            name: "choice".into(),
            label: "Choice".into(),
            required: false,
            kind: ElicitFieldKind::Enum {
                options: (1..=15).map(|n| format!("Option {n}")).collect(),
                multi: false,
            },
        }],
        created_at_ms: 1,
    };
    app.replica.pending_elicitations = vec![req.clone()];
    crate::reduce::action::open_elicitation_modal(&mut app, &req);

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(110, 22)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 5);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    let dock = app.view.hit_map.elicitation_dock_rect.expect("dock rect missing");

    // Scroll inside dock updates ui.list_scroll AND stays scrolled on re-render (no snap-back to focused option).
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: dock.x + 2,
            row: dock.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        10,
    );
    match &app.modal {
        AppModal::Elicitation { ui, .. } => {
            assert!(ui.list_scroll > 0);
            assert!(!ui.follow_focus);
        }
        other => panic!("expected Elicitation modal, got {other:?}"),
    }
    let mut scrolled_screen = String::new();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 10);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    let buf = term.backend().buffer();
    for y in dock.y..dock.y + dock.height {
        for x in dock.x..dock.x + dock.width {
            scrolled_screen.push_str(buf[(x, y)].symbol());
        }
        scrolled_screen.push('\n');
    }
    assert!(
        !scrolled_screen.contains("1. Option 1"),
        "expected wheel scroll to move past Option 1:\n{scrolled_screen}"
    );
    assert_eq!(app.view.scroll_offset_from_bottom, 0);

    // Extreme scroll down clamps to exact max_scroll instead of drifting to 1024.
    for t in 0..20u64 {
        let _ = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: dock.x + 2,
                row: dock.y + 1,
                modifiers: KeyModifiers::NONE,
            },
            10 + t,
        );
    }
    match &app.modal {
        AppModal::Elicitation { ui, .. } => assert!(ui.list_scroll <= 20),
        other => panic!("expected Elicitation modal, got {other:?}"),
    }

    // Scroll above dock updates transcript scroll_offset_from_bottom.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: dock.x + 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        40,
    );
    assert!(app.view.scroll_offset_from_bottom > 0);
}

#[test]
fn question_dock_review_fixes_pattern_inline_other_ctrld_bare_alt_and_epoch() {
    use agy_protocol::session::{ElicitField, ElicitationRequest};
    use crossterm::event::{KeyEventKind, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // 1. Multi-select inline "Other": Space-toggle off & backspace-clear prune "Other", clicking another option exits custom_editing.
    let s1 = sample_session("s1", 1, "Chat");
    let mut app = seed_app(vec![s1]);
    let req = ElicitationRequest {
        request_id: "eq-inline".into(),
        session_id: "s1".into(),
        toast_id: "t-inline".into(),
        is_url: false,
        title: "Tools".into(),
        message: "Pick tools".into(),
        url: None,
        fields: vec![
            ElicitField {
                name: "tools".into(),
                label: "Tools".into(),
                required: false,
                kind: ElicitFieldKind::Enum {
                    options: vec!["Git".into(), "Other".into()],
                    multi: true,
                },
            },
            ElicitField {
                name: "other".into(),
                label: "Other".into(),
                required: false,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: Some("^[a-zA-Z0-9_-]+$".into()),
                },
            },
        ],
        created_at_ms: 1,
    };
    app.replica.pending_elicitations = vec![req.clone()];
    crate::reduce::action::open_elicitation_modal(&mut app, &req);

    // Toggle Git (0), enter Other (1), type "Bazel", test Ctrl+D forward-delete while typing!
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 2);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 3);
    for ch in "Bazel".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 4);
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), 5);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 6);
    match &app.modal {
        AppModal::Elicitation { text_editor, .. } => {
            assert_eq!(text_editor.text, "Baze");
        }
        other => panic!("Ctrl+D while typing must delete char, not decline: {other:?}"),
    }

    // Mouse-clicking "1. Git" clears custom_editing cleanly.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 7);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    let opt0 = app
        .view
        .hit_map
        .elicitation_hitboxes
        .iter()
        .find(|(_, h)| *h == crate::state::view::ElicitationHit::Option(0))
        .map(|(r, _)| *r)
        .expect("Option(0) hitbox missing");
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: opt0.x,
            row: opt0.y,
            modifiers: KeyModifiers::NONE,
        },
        8,
    );
    match &app.modal {
        AppModal::Elicitation { ui, .. } => assert!(!ui.custom_editing),
        other => panic!("expected Elicitation open, got {other:?}"),
    }

    // Focus Other (1) and press Space to toggle off -> both "other" and sentinel "Other" removed!
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 9);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 10);
    match &app.modal {
        AppModal::Elicitation { values, .. } => {
            assert!(!values.contains_key("other"));
            let tools = values
                .get("tools")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            assert!(!tools.iter().any(|v| v.as_str() == Some("Other")));
        }
        other => panic!("expected Elicitation open, got {other:?}"),
    }

    // Pattern mismatch blocks submit inline without wiping draft.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 11);
    for ch in "bad val!".chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 12);
    }
    let blocked = crate::input::modals::handle_elicitation_click(
        &mut app,
        crate::state::view::ElicitationHit::Submit,
    );
    assert!(blocked.is_empty());
    match &app.modal {
        AppModal::Elicitation { ui, .. } => {
            assert!(ui.validation_error.as_deref().unwrap_or("").contains("does not match"));
        }
        other => panic!("pattern failure must keep dock open, got {other:?}"),
    }

    // Bare Alt Leader collapses active elicitation preserving draft!
    let _ = app.handle_key(
        KeyEvent {
            code: KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            modifiers: KeyModifiers::ALT,
            kind: KeyEventKind::Press,
            state: crossterm::event::KeyEventState::NONE,
        },
        20,
    );
    let _ = app.handle_key(
        KeyEvent {
            code: KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: crossterm::event::KeyEventState::NONE,
        },
        50,
    );
    assert!(app.modal.is_leader());
    assert!(app.view.collapsed_elicitations.contains_key("eq-inline"));

    // Hub epoch change clears collapsed_elicitations to prevent reused request_id inheriting stale draft.
    let boot = BootstrapResponse {
        hub_epoch: 99,
        snapshot_seq: 1,
        sessions: vec![sample_session("s1", 1, "Chat")],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: vec![req],
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: BTreeMap::new(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    };
    let _ = app.apply_bootstrap(boot);
    assert!(app.view.collapsed_elicitations.is_empty());
}

#[test]
fn question_dock_does_not_pair_other_notes_or_fallback_on_mismatched_id() {
    use agy_protocol::session::{ElicitField, ElicitationRequest};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let req = ElicitationRequest {
        request_id: "eq-notes".into(),
        session_id: "s1".into(),
        toast_id: "t-notes".into(),
        is_url: false,
        title: "Form".into(),
        message: "Fill form".into(),
        url: None,
        fields: vec![
            ElicitField {
                name: "color".into(),
                label: "Color".into(),
                required: false,
                kind: ElicitFieldKind::Enum {
                    options: vec!["Red".into(), "Blue".into()],
                    multi: false,
                },
            },
            ElicitField {
                name: "other_notes".into(),
                label: "Other notes".into(),
                required: false,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            },
        ],
        created_at_ms: 1,
    };
    let steps = crate::ui::question_dock::build_elicit_steps(&req.fields);
    assert_eq!(steps.len(), 2, "Other notes must stay its own step");

    // Mismatched request_id renders "No pending question" instead of falling back to first pending request.
    let s1 = sample_session("s1", 1, "Chat");
    let mut app = seed_app(vec![s1]);
    app.replica.pending_elicitations = vec![req];
    app.modal = AppModal::Elicitation {
        request_id: "stale-id".into(),
        field_idx: 0,
        values: std::collections::BTreeMap::new(),
        text_editor: crate::widgets::word_edit::TextEditor::new(),
        ui: crate::state::modal::ElicitationUiState::default(),
    };
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(100, 22)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 5);
    })
    .unwrap();
    let mut txt = String::new();
    let buf = term.backend().buffer();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            txt.push_str(buf[(x, y)].symbol());
        }
        txt.push('\n');
    }
    assert!(txt.contains("No pending question"));
    assert!(!txt.contains("Fill form"));

}

#[test]
fn vim_normal_composer_j_k_and_arrows_recall_prompt_history() {
    use crate::widgets::word_edit::VimMode;

    let s1 = sample_session("s1", 1, "History");
    let mut app = seed_app(vec![s1]);

    app.view.composer_editor.set_text("alpha".to_string());
    let cmds1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);
    assert!(matches!(cmds1.as_slice(), [HubCommand::SendPrompt { .. }]));

    app.view.composer_editor.set_text("beta".to_string());
    let cmds2 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 110);
    assert!(matches!(cmds2.as_slice(), [HubCommand::SendPrompt { .. }]));

    // Enter Vim Normal mode on empty composer and cycle via k/j and Up/Down.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 120);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);

    app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 130);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "beta");
    assert_eq!(app.view.composer_editor.cursor(), 3);

    app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 140);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "alpha");
    assert_eq!(app.view.composer_editor.cursor(), 4);

    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 150);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "beta");
    assert_eq!(app.view.composer_editor.cursor(), 3);

    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 160);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "");
    assert_eq!(app.view.composer_editor.cursor(), 0);

    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 170);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "beta");
    assert_eq!(app.view.composer_editor.cursor(), 3);

    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 180);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "alpha");
    assert_eq!(app.view.composer_editor.cursor(), 4);

    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 190);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 200);
    assert_eq!(app.view.composer_editor.vim_mode(), VimMode::Normal);
    assert_eq!(app.view.composer_editor.text(), "");
}

#[test]
fn copy_toast_restyles_to_content_fit_neutral_bg_and_countdown() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Toast");
    let mut app = seed_app(vec![s1]);
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    app.view.push_copy_toast("hello\nworld", 1_000);

    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    let rect = app.view.hit_map.toast_rects[0];
    assert!(rect.width < 36, "expected content-fit width, got {}", rect.width);
    assert_eq!(rect.height, 3);
    let buf = term.backend().buffer();
    let top: String = (rect.x..rect.x + rect.width)
        .map(|x| buf[(x, rect.y)].symbol())
        .collect();
    let bot: String = (rect.x..rect.x + rect.width)
        .map(|x| buf[(x, rect.y + 2)].symbol())
        .collect();
    assert!(top.contains("╭─") && top.contains("✓ Copied to clipboard") && top.contains("─╮"), "top={top:?}");
    assert!(bot.starts_with('╰') && bot.contains('━') && bot.ends_with('╯'), "bot={bot:?}");
    assert_eq!(
        buf[(rect.x, rect.y)].bg,
        crate::theme::to_ratatui_color(th.palette.canvas_bg)
    );
    assert_ne!(buf[(rect.x, rect.y)].bg, crate::theme::TOAST_BG);
}

#[test]
fn fenced_code_blocks_border_chat_and_btw_without_polluting_copy_payload() {
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Code border");
    let mut app = seed_app(vec![s1]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "```rust\nfn chat_fn() {}\n```".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
        det.active_btw_tab = Some("tab-1".into());
        det.btw_tabs = vec![BtwTab {
            id: "tab-1".into(),
            index: 1,
            model_name: "M1".into(),
            conversation_id: None,
            messages: vec![ChatMessage {
                id: "b1".into(),
                role: MessageRole::Assistant,
                text: "```rust\nfn btw_fn() {}\n```".into(),
                thought: None,
                created_at_ms: 110,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
            working: false,
            queued_prompts: Vec::new(),
        }];
    }
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    let buf = term.backend().buffer();
    let pane = app.view.hit_map.pane_rects[1];
    let mut chat_rows = Vec::new();
    for y in pane.y..pane.y + pane.height {
        let row: String = (pane.x..pane.x + pane.width)
            .map(|x| buf[(x, y)].symbol())
            .collect();
        chat_rows.push(row.trim_end().to_string());
    }
    let chat_joined = chat_rows.join("\n");
    assert!(chat_joined.contains("╭─ rust") && chat_joined.contains("╰"), "chat:\n{chat_joined}");
    assert!(chat_rows.iter().any(|r| r.contains("│ fn chat_fn() {}") && r.ends_with('│')));
    for (i, plain) in app.view.hit_map.pane_lines[1].iter().enumerate() {
        assert_eq!(plain, &chat_rows[i], "pane_lines[{i}] diverged");
    }

    let btw_joined = app.view.hit_map.pane_lines[2].join("\n");
    assert!(
        btw_joined.contains("╭─ rust")
            && btw_joined.contains("│ fn btw_fn() {}")
            && btw_joined.contains('╰'),
        "btw:\n{btw_joined}"
    );

    let chat_hit = app
        .view
        .hit_map
        .code_copy_hitboxes
        .iter()
        .find(|(_, p)| p == "fn chat_fn() {}")
        .cloned()
        .expect("missing chat copy hitbox");
    let btw_hit = app
        .view
        .hit_map
        .code_copy_hitboxes
        .iter()
        .find(|(_, p)| p == "fn btw_fn() {}")
        .cloned()
        .expect("missing btw copy hitbox");

    for (rect, expected) in [(chat_hit.0, "fn chat_fn() {}"), (btw_hit.0, "fn btw_fn() {}")] {
        let cmds = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            },
            1_100,
        );
        assert!(matches!(cmds.as_slice(), [HubCommand::CopyOsc52(p)] if p == expected));
        assert!(!expected.contains('│'));
    }
}

#[test]
fn selection_copy_tooltip_anchors_near_drag_coalesces_occludes_and_expires() {
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Tooltip");
    let mut app = seed_app(vec![s1]);
    let body = (1..=12)
        .map(|i| format!("Line {i}: alpha beta gamma"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: body,
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());

    let pane = app.view.hit_map.pane_rects[1];
    let drag_row = pane.y + 8;
    let start_col = pane.x + 3;
    let end_col = pane.x + 12;

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: start_col,
            row: drag_row,
            modifiers: KeyModifiers::NONE,
        },
        1_000,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: end_col,
            row: drag_row,
            modifiers: KeyModifiers::NONE,
        },
        1_010,
    );
    let cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: end_col,
            row: drag_row,
            modifiers: KeyModifiers::NONE,
        },
        1_020,
    );
    let copied = match cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => txt.clone(),
        other => panic!("expected CopyOsc52, got {other:?}"),
    };
    assert!(app.view.pending_copy_anchor.is_some());
    app.view.record_clipboard_copy(&copied, 1_020);
    assert!(app.view.local_toasts.is_empty());
    assert!(app.view.copy_tooltip.is_some());
    assert!(app.has_active_timed_notifications(1_020));

    let mut out2 = None;
    term.draw(|f| {
        out2 = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_020,
        ));
    })
    .unwrap();
    app.apply_frame_output(out2.unwrap());

    let tip_rect = app.view.hit_map.toast_rects[0];
    assert_eq!(tip_rect.height, 3);
    assert!(tip_rect.x + tip_rect.width < 110, "tooltip should not sit top-right: {tip_rect:?}");
    assert!(
        drag_row < tip_rect.y || drag_row >= tip_rect.y + tip_rect.height,
        "tooltip {tip_rect:?} covered selected row {drag_row}"
    );
    let buf = term.backend().buffer();
    let tip_text: String = (tip_rect.y..tip_rect.y + tip_rect.height)
        .flat_map(|y| (tip_rect.x..tip_rect.x + tip_rect.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(
        tip_text.contains('╭')
            && tip_text.contains("✓ Copied")
            && tip_text.contains('╰')
            && tip_text.contains('━')
            && tip_text.contains('╯'),
        "tip={tip_text:?}"
    );

    // Coalesce a second rapid selection copy into ×2.
    app.view.pending_copy_anchor = Some((end_col, drag_row, pane));
    app.view.record_clipboard_copy("second", 1_500);
    assert_eq!(app.view.copy_tooltip.as_ref().unwrap().repeat_count, 2);
    let mut out3 = None;
    term.draw(|f| {
        out3 = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_500,
        ));
    })
    .unwrap();
    app.apply_frame_output(out3.unwrap());
    let tip_rect2 = app.view.hit_map.toast_rects[0];
    let buf2 = term.backend().buffer();
    let tip_text2: String = (tip_rect2.y..tip_rect2.y + tip_rect2.height)
        .flat_map(|y| (tip_rect2.x..tip_rect2.x + tip_rect2.width).map(move |x| buf2[(x, y)].symbol()))
        .collect();
    assert!(tip_text2.contains("×2"), "expected ×2 in {tip_text2:?}");

    // Clicking inside the tooltip rect is occluded, even over divider/usage/leader hitboxes.
    app.view.hit_map.usage_hud_rect = Some(tip_rect2);
    app.view.hit_map.right_rule_rect = Some(tip_rect2);
    let occ_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tip_rect2.x + 1,
            row: tip_rect2.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        1_510,
    );
    assert!(occ_cmds.is_empty());
    assert!(matches!(app.modal, AppModal::None));
    assert!(app.view.divider_drag.is_none());

    // Plain left-down clears any stale pending_copy_anchor.
    app.view.pending_copy_anchor = Some((start_col, drag_row, pane));
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pane.x,
            row: pane.y,
            modifiers: KeyModifiers::NONE,
        },
        1_520,
    );
    assert!(app.view.pending_copy_anchor.is_none());

    app.flush_expired_freezes(4_600);
    assert!(app.view.copy_tooltip.is_none());
    assert!(!app.has_active_timed_notifications(4_600));
}

#[test]
fn copy_toast_and_tooltip_keep_borders_in_short_panes_and_no_bg_mode() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    let s1 = sample_session("s1", 1, "Edge");
    let mut app = seed_app(vec![s1]);
    app.view.show_right_dock = false;
    app.view.push_copy_toast("abc", 1_000);

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut short_term = Terminal::new(TestBackend::new(80, 14)).unwrap();
    let mut short_out = None;
    short_term
        .draw(|f| {
            short_out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
    app.apply_frame_output(short_out.unwrap());
    assert!(app.view.hit_map.pane_rects[1].height < 12);
    let sbuf = short_term.backend().buffer();
    let sscreen: String = (0..sbuf.area.height)
        .flat_map(|y| (0..sbuf.area.width).map(move |x| sbuf[(x, y)].symbol()))
        .collect();
    assert!(sscreen.contains('╭') && sscreen.contains('╰'), "short screen:\n{sscreen}");
    assert!(!sscreen.contains("[1 alerts]"), "borderless chip fallback used");

    // Multi-alert summary inside height 3..6 also retains rounded border.
    app.replica.active_toasts.push(agy_protocol::session::ToastRecord {
        id: "t-short-2".into(),
        dedupe_key: None,
        session_id: None,
        severity: agy_protocol::session::ToastSeverity::Warning,
        title: "Heads up".into(),
        body: "Check status".into(),
        progress_pct: None,
        repeat_count: 1,
        actions: Vec::new(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        expires_at_ms: Some(4_000),
        resolved: false,
    });
    let mut tiny_term = Terminal::new(TestBackend::new(80, 10)).unwrap();
    let mut tiny_out = None;
    tiny_term
        .draw(|f| {
            tiny_out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
    app.apply_frame_output(tiny_out.unwrap());
    assert!(app.view.hit_map.pane_rects[1].height < 6);
    let tbuf = tiny_term.backend().buffer();
    let tscreen: String = (0..tbuf.area.height)
        .flat_map(|y| (0..tbuf.area.width).map(move |x| tbuf[(x, y)].symbol()))
        .collect();
    assert!(
        tscreen.contains('╭') && tscreen.contains("2 alerts") && tscreen.contains('╰'),
        "tiny multi-alert screen:\n{tscreen}"
    );

    // no_bg mode keeps crisp borders without Modifier::REVERSED for both toast and tooltip.
    let th_nobg = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(true),
    );
    app.replica.active_toasts.clear();
    let mut nobg_term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    nobg_term
        .draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th_nobg, 1_000);
        })
        .unwrap();
    let nbuf = nobg_term.backend().buffer();
    let mut found_toast_border = false;
    for y in 0..nbuf.area.height {
        for x in 0..nbuf.area.width {
            let cell = &nbuf[(x, y)];
            if matches!(cell.symbol(), "╭" | "─" | "╮" | "│" | "╰" | "╯") {
                found_toast_border = true;
                assert!(
                    !cell.modifier.contains(ratatui::style::Modifier::REVERSED),
                    "toast border at ({x},{y}) used REVERSED in no_bg"
                );
            }
        }
    }
    assert!(found_toast_border);

    app.view.push_selection_copy_tooltip(
        20,
        10,
        Rect::new(0, 0, 100, 20),
        "hello",
        1_100,
    );
    nobg_term
        .draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th_nobg, 1_100);
        })
        .unwrap();
    let nbuf2 = nobg_term.backend().buffer();
    let mut found_tip_border = false;
    for y in 0..nbuf2.area.height {
        for x in 0..nbuf2.area.width {
            let cell = &nbuf2[(x, y)];
            if matches!(cell.symbol(), "╭" | "─" | "╮" | "│" | "╰" | "╯") {
                found_tip_border = true;
                assert!(
                    !cell.modifier.contains(ratatui::style::Modifier::REVERSED),
                    "tooltip border at ({x},{y}) used REVERSED in no_bg"
                );
            }
        }
    }
    assert!(found_tip_border);

    // Ultra-short (< 3 rows) renders a 1-row rounded pill with no REVERSED fill in no_bg.
    app.view.push_copy_toast("abc", 1_100);
    let mut pill_term = Terminal::new(TestBackend::new(24, 2)).unwrap();
    let mut pill_hit = crate::state::view::UiHitMap::default();
    pill_term
        .draw(|f| {
            crate::ui::render_toasts(
                f,
                Rect::new(0, 0, 24, 2),
                &app.replica,
                &app.view,
                &app.modal,
                &th_nobg,
                1_100,
                &mut pill_hit,
            );
        })
        .unwrap();
    let pbuf = pill_term.backend().buffer();
    let prow: String = (0..pbuf.area.width).map(|x| pbuf[(x, 0)].symbol()).collect();
    assert!(prow.contains("╭ ✓ Copied ╮"), "pill row={prow:?}");
    assert!(!pill_hit.toast_rects.is_empty());
    for x in 0..pbuf.area.width {
        if matches!(pbuf[(x, 0)].symbol(), "╭" | "╮") {
            assert!(!pbuf[(x, 0)].modifier.contains(ratatui::style::Modifier::REVERSED));
        }
    }
}

#[test]
fn clicking_bash_code_copy_swaps_only_that_button_to_copied_until_expiry() {
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    let s1 = sample_session("s1", 1, "Bash copy");
    let mut app = seed_app(vec![s1]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "```bash\necho hi\n```\n\n```bash\necho hi\n```".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
        det.active_btw_tab = Some("tab-1".into());
        det.btw_tabs = vec![BtwTab {
            id: "tab-1".into(),
            index: 1,
            model_name: "M1".into(),
            conversation_id: None,
            messages: vec![ChatMessage {
                id: "b1".into(),
                role: MessageRole::Assistant,
                text: "```bash\necho hi\n```".into(),
                thought: None,
                created_at_ms: 110,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
            working: false,
            queued_prompts: Vec::new(),
        }];
    }
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let draw = |app: &mut App, term: &mut Terminal<TestBackend>, now: u64| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                now,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };

    draw(&mut app, &mut term, 1_000);
    assert_eq!(
        app.view.hit_map.code_copy_hitboxes.len(),
        app.view.hit_map.code_copy_block_ids.len()
    );
    let chat_ids: Vec<(usize, Rect, String)> = app
        .view
        .hit_map
        .code_copy_hitboxes
        .iter()
        .enumerate()
        .filter_map(|(i, (r, p))| {
            let id = &app.view.hit_map.code_copy_block_ids[i];
            id.starts_with("chat:").then(|| (i, *r, p.clone()))
        })
        .collect();
    assert_eq!(chat_ids.len(), 2, "expected 2 chat bash copy buttons");
    let (_, second_rect, second_payload) = chat_ids[1].clone();

    let cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: second_rect.x,
            row: second_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_000,
    );
    assert!(matches!(cmds.as_slice(), [HubCommand::CopyOsc52(p)] if p == &second_payload));
    app.view.record_clipboard_copy(&second_payload, 1_000);
    assert!(app.view.local_toasts.is_empty());
    assert!(app.has_active_timed_notifications(1_000));

    draw(&mut app, &mut term, 1_050);
    let pane = app.view.hit_map.pane_rects[1];
    let buf = term.backend().buffer();
    let mut chat_rows = Vec::new();
    for y in pane.y..pane.y + pane.height {
        let row: String = (pane.x..pane.x + pane.width)
            .map(|x| buf[(x, y)].symbol())
            .collect();
        chat_rows.push(row.trim_end().to_string());
    }
    let copied_rows: Vec<&String> = chat_rows
        .iter()
        .filter(|r| r.contains("[copied]"))
        .collect();
    let copy_rows: Vec<&String> = chat_rows
        .iter()
        .filter(|r| r.contains("[copy]"))
        .collect();
    assert_eq!(copied_rows.len(), 1, "expected only 1 [copied] in:\n{}", chat_rows.join("\n"));
    assert_eq!(copy_rows.len(), 1, "expected first chat block still [copy]");
    assert!(chat_rows[usize::from(second_rect.y.saturating_sub(pane.y))].contains("[copied]"));
    let btn_x = find_cell_x(buf, second_rect.y, "[copied]").expect("[copied] cell");
    assert_eq!(
        buf[(btn_x, second_rect.y)].fg,
        crate::theme::to_ratatui_color(th.palette.alert_green)
    );
    for (i, plain) in app.view.hit_map.pane_lines[1].iter().enumerate() {
        assert_eq!(plain, &chat_rows[i], "pane_lines[{i}] diverged");
    }
    let btw_txt = app.view.hit_map.pane_lines[2].join("\n");
    assert!(btw_txt.contains("[copy]") && !btw_txt.contains("[copied]"));

    app.flush_expired_freezes(4_100);
    assert!(!app.has_active_timed_notifications(4_100));
    draw(&mut app, &mut term, 4_100);
    let chat_after = app.view.hit_map.pane_lines[1].join("\n");
    assert!(!chat_after.contains("[copied]"));
    assert_eq!(chat_after.matches("[copy]").count(), 2);
}

#[test]
fn poteto_mode_slash_commands_and_alt_enter_lock_preserve_steer() {
    use agy_protocol::session::PromptDelivery;

    let s1 = sample_session("s1", 1, "Chat");
    let s1_id = s1.id.clone();
    let mut app = seed_app(vec![s1]);

    // Autocomplete includes /poteto-mode and /pstack.
    let ac = crate::commands::autocomplete_composer_slash_commands("/pot", &[]);
    assert!(ac.iter().any(|(u, _)| u.starts_with("/poteto-mode")));
    let ac_ps = crate::commands::autocomplete_composer_slash_commands("/pst", &[]);
    assert!(ac_ps.iter().any(|(u, _)| u.starts_with("/pstack")));

    // Normal prompt Alt+Enter still dispatches SteerInterrupt.
    app.view.composer_editor.set_text("interrupt now");
    let steer = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 10);
    assert!(matches!(
        steer.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text == "interrupt now" && req.delivery == PromptDelivery::SteerInterrupt
    ));

    // Plain Enter on /poteto-mode <task> runs one-shot without locking poteto_mode and forwards attachments.
    app.view
        .queued_attachments
        .push(agy_protocol::session::AttachmentPayload {
            filename: "ctx.txt".into(),
            mime_type: "text/plain".into(),
            base64_data: "aGk=".into(),
        });
    app.view.composer_editor.set_text("/poteto-mode fix parser");
    let one = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
    assert!(!app.replica.sessions[&s1_id].poteto_mode);
    assert!(app.view.queued_attachments.is_empty());
    assert!(matches!(
        one.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text == "/poteto-mode fix parser"
                && req.delivery == PromptDelivery::ImmediateOrQueue
                && req.attachments.len() == 1
    ));

    // Alt+Enter on /poteto-mode <task> locks poteto_mode ON and sends task.
    app.view.composer_editor.set_text("/poteto-mode fix parser");
    let locked = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 30);
    assert!(app.replica.sessions[&s1_id].poteto_mode);
    assert!(matches!(
        locked.as_slice(),
        [
            HubCommand::PatchModel { req: preq, .. },
            HubCommand::SendPrompt { req: sreq, .. }
        ] if preq.poteto_mode == Some(true)
            && preq.expected_rev.is_none()
            && sreq.text == "/poteto-mode fix parser"
            && sreq.delivery == PromptDelivery::ImmediateOrQueue
    ));

    // /poteto-mode off clears optimistic state and emits PatchModel(false).
    app.view.composer_editor.set_text("/poteto-mode off");
    let off = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 40);
    assert!(!app.replica.sessions[&s1_id].poteto_mode);
    assert!(matches!(
        off.as_slice(),
        [HubCommand::PatchModel { req, .. }] if req.poteto_mode == Some(false)
    ));

    // /pstack session on maps to PatchModel(true) and updates optimistic state; /poteto-mode help/clear & /pstack clear/status forward via DynamicAcp.
    app.replica.margin_cache.insert(
        s1_id.clone(),
        (
            0,
            agy_protocol::session::MarginSummary {
                pstack_mode: Some("session".into()),
                pstack_playbook: Some("bug-fix".into()),
                ..Default::default()
            },
        ),
    );
    app.view.composer_editor.set_text("/pstack session on");
    let ps_on = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 50);
    assert!(app.replica.sessions[&s1_id].poteto_mode);
    assert!(matches!(
        ps_on.as_slice(),
        [HubCommand::PatchModel { req, .. }] if req.poteto_mode == Some(true)
    ));
    app.view.composer_editor.set_text("/poteto-mode off");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 55);
    assert_eq!(app.replica.margin_cache[&s1_id].1.pstack_mode, None);
    assert_eq!(app.replica.margin_cache[&s1_id].1.pstack_playbook, None);

    app.view.composer_editor.set_text("/poteto-mode help");
    let pm_help = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 56);
    assert!(!app.replica.sessions[&s1_id].poteto_mode);
    assert!(matches!(
        pm_help.as_slice(),
        [HubCommand::SendPrompt { req, .. }] if req.text == "/poteto-mode help"
    ));

    app.view.composer_editor.set_text("/poteto-mode clear");
    let pm_clr = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 57);
    assert!(matches!(
        pm_clr.as_slice(),
        [HubCommand::SendPrompt { req, .. }] if req.text == "/poteto-mode clear"
    ));
    app.view.composer_editor.set_text("/pstack session clear");
    let ps_clr = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 58);
    assert!(matches!(
        ps_clr.as_slice(),
        [HubCommand::SendPrompt { req, .. }] if req.text == "/pstack session clear"
    ));

    app.view.composer_editor.set_text("/pstack status");
    let ps_st = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 60);
    assert!(matches!(
        ps_st.as_slice(),
        [HubCommand::SendPrompt { req, .. }] if req.text == "/pstack status"
    ));

    // Draft tab bare /poteto-mode toggles ON, LockAndRunTask drains queued attachments and respects is_submitting.
    let _ = crate::reduce::action::open_draft_session_in_cwd(&mut app, "/tmp/proj".into(), None, false);
    app.view.draft_mut().unwrap().submission_id = Some(99);
    app.view.composer_editor.set_text("/poteto-mode fix now");
    let blocked = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 65);
    assert!(blocked.is_empty());
    assert!(!app.view.draft().unwrap().poteto_mode);
    app.view.draft_mut().unwrap().submission_id = None;

    app.view
        .queued_attachments
        .push(agy_protocol::session::AttachmentPayload {
            filename: "draft-note.txt".into(),
            mime_type: "text/plain".into(),
            base64_data: "aGk=".into(),
        });
    app.view.composer_editor.set_text("/poteto-mode check draft");
    let draft_one = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 66);
    assert!(app.view.queued_attachments.is_empty());
    assert!(!app.view.draft().unwrap().poteto_mode);
    assert!(matches!(
        draft_one.as_slice(),
        [HubCommand::CreateSessionAndSend { req, .. }]
            if !req.poteto_mode
                && req.initial_prompt.as_ref().is_some_and(|p| p.attachments.len() == 1)
    ));
    let _ = crate::reduce::action::open_draft_session_in_cwd(&mut app, "/tmp/proj".into(), None, false);

    app.view.queued_attachments.push(agy_protocol::session::AttachmentPayload {
        filename: "note.txt".into(),
        mime_type: "text/plain".into(),
        base64_data: "aGk=".into(),
    });
    app.view.composer_editor.set_text("/poteto-mode fix now");
    let lock_sent = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 68);
    assert!(app.view.queued_attachments.is_empty());
    assert!(matches!(
        lock_sent.as_slice(),
        [HubCommand::CreateSessionAndSend { req, .. }]
            if req.poteto_mode
                && req.initial_prompt.as_ref().is_some_and(|p| p.attachments.len() == 1)
    ));

    let _ = crate::reduce::action::open_draft_session_in_cwd(&mut app, "/tmp/proj".into(), None, false);
    app.view.composer_editor.set_text("/poteto-mode");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 70);
    assert!(app.view.draft().unwrap().poteto_mode);
    app.view.composer_editor.set_text("hello world");
    let sent = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 80);
    assert!(matches!(
        sent.as_slice(),
        [HubCommand::CreateSessionAndSend { req, .. }] if req.poteto_mode
    ));
}

#[test]
fn quota_wait_cancel_and_board_column() {
    let s1 = sample_session("s1", 1, "Quota parked");
    let mut s1_waiting = s1.clone();
    s1_waiting.phase = SessionPhase::Idle;
    s1_waiting.unread_done = false;
    s1_waiting.quota_resume_at_ms = Some(10_000_000);
    assert_eq!(
        agy_protocol::triage::derive_board_column(&s1_waiting),
        Some(agy_protocol::triage::BoardColumn::Waiting)
    );
    assert!(!crate::queries::sessions::is_blank_untitled(&s1_waiting));
    assert!(!crate::widgets::switcher_state::should_auto_reap_on_switch_away(
        &s1_waiting
    ));

    let mut app = seed_app(vec![s1_waiting.clone()]);
    app.view.composer_editor.clear();

    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_000);
    assert_eq!(cmds, vec![HubCommand::CancelTurn(s1_waiting.id.clone())]);
    assert!(!app.should_quit);

    let cancel_cmds = crate::reduce::action::cancel_active_session_turn(&mut app);
    assert_eq!(cancel_cmds, vec![HubCommand::CancelTurn(s1_waiting.id)]);
}

#[test]
fn alt_digits_switch_btw_tabs_by_position_and_guard_stray_chars() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);
    let det = app.replica.active_detail.as_mut().unwrap();
    det.btw_tabs.push(BtwTab {
        id: "btw-3".into(),
        index: 3,
        model_name: "M1".into(),
        messages: Vec::new(),
        working: false,
        queued_prompts: Vec::new(),
        conversation_id: None,
    });
    det.active_btw_tab = Some("btw-1".into());

    // Closed /btw (Margin mode): Alt+2 does not open /btw, emit SelectTab, or insert "2".
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Margin;
    app.set_focus(FocusPane::CenterComposer);
    let closed_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT), 100);
    assert!(closed_cmds.is_empty());
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert_eq!(app.view.composer_editor.text, "");

    // Open /btw split while center composer is focused: Alt+2 selects 2nd tab (btw-3) and focuses RightDock.
    app.view.right_dock_mode = RightDockMode::Btw;
    let jump_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT), 110);
    assert!(matches!(
        jump_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::SelectTab { tab_id },
        }] if session_id == &SessionId::from("s1") && tab_id == "btw-3"
    ));
    assert_eq!(app.view.focus, FocusPane::RightDock);
    assert_eq!(app.view.composer_editor.text, "");

    // Alt+1 on already-active btw-1 focuses RightDock without a redundant SelectTab.
    app.set_focus(FocusPane::CenterComposer);
    let same_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT), 120);
    assert!(same_cmds.is_empty());
    assert_eq!(app.view.focus, FocusPane::RightDock);
    assert_eq!(app.view.btw_editor.text, "");

    // Out-of-range Alt+5 while /btw is open emits nothing and inserts no digit into either editor.
    let oor_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::ALT), 130);
    assert!(oor_cmds.is_empty());
    assert_eq!(app.view.btw_editor.text, "");
    assert_eq!(app.view.composer_editor.text, "");

    // Fullscreen /btw with show_right_dock=false: Alt+2 selects btw-3 without clobbering show_right_dock.
    app.view.show_right_dock = false;
    app.view.fullscreen_btw = true;
    app.set_focus(FocusPane::CenterComposer);
    let fs_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT), 140);
    assert!(matches!(
        fs_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::SelectTab { tab_id },
        }] if session_id == &SessionId::from("s1") && tab_id == "btw-3"
    ));
    assert!(app.view.fullscreen_btw);
    assert!(!app.view.show_right_dock);
    assert_eq!(app.view.btw_editor.text, "");

    // Resized below 80 cols with split /btw hidden: Alt+2 must NOT pop /btw into fullscreen.
    app.view.fullscreen_btw = false;
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.view.hit_map.frame_width = 70;
    app.set_focus(FocusPane::CenterComposer);
    let narrow_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT), 145);
    assert!(narrow_cmds.is_empty());
    assert!(!app.view.fullscreen_btw);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert_eq!(app.view.composer_editor.text, "");
    app.view.hit_map.frame_width = 0;

    // Bare digits in left sidebar and Margin dock stay ignored when ALT is held.
    app.view.fullscreen_btw = false;
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Margin;
    app.view.show_left_sidebar = true;
    app.set_focus(FocusPane::LeftSessions);
    let left_alt = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT), 150);
    assert!(left_alt.is_empty());
    assert_eq!(app.view.focus, FocusPane::LeftSessions);
    app.set_focus(FocusPane::RightDock);
    let margin_alt = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT), 160);
    assert!(margin_alt.is_empty());
    assert!(!app.modal.is_open());
}

#[test]
fn alt_shift_h_and_l_toggle_side_panels_including_legacy_and_fullscreen_btw() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);

    // Left panel: CSI-u Alt+Shift+h hides focused left panel and clears visual selection.
    app.view.show_left_sidebar = true;
    app.set_focus(FocusPane::LeftSessions);
    app.view.visual_select.toggle("s1");
    let hide_l = app.handle_key(
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        100,
    );
    assert!(hide_l.is_empty());
    assert!(!app.view.show_left_sidebar);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert!(!app.view.visual_select.is_active());
    assert_eq!(app.view.composer_editor.text, "");

    // Legacy Alt+H re-opens left panel without inserting 'H'.
    let show_l = app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::ALT), 110);
    assert!(show_l.is_empty());
    assert!(app.view.show_left_sidebar);
    assert_eq!(app.view.composer_editor.text, "");

    // Right panel: CSI-u Alt+Shift+l hides focused right panel.
    app.view.show_right_dock = true;
    app.set_focus(FocusPane::RightDock);
    let hide_r = app.handle_key(
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        120,
    );
    assert!(hide_r.is_empty());
    assert!(!app.view.show_right_dock);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert_eq!(app.view.composer_editor.text, "");

    // Legacy Alt+L re-opens right panel without inserting 'L'.
    let show_r = app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::ALT), 130);
    assert!(show_r.is_empty());
    assert!(app.view.show_right_dock);
    assert_eq!(app.view.composer_editor.text, "");

    // Fullscreen /btw with show_right_dock=false: single Alt+Shift+L exits fullscreen AND hides dock.
    app.view.show_right_dock = false;
    app.view.fullscreen_btw = true;
    app.set_focus(FocusPane::RightDock);
    let hide_fs = app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::ALT), 140);
    assert!(hide_fs.is_empty());
    assert!(!app.view.fullscreen_btw);
    assert!(!app.view.show_right_dock);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);
    assert_eq!(app.view.btw_editor.text, "");
}

#[test]
fn board_triage_shift_initials_retired_keys_and_filter_isolation() {
    use agy_protocol::triage::BoardDisposition;

    let s1 = sample_session("s1", 1, "Alpha");
    let mut app = seed_app(vec![s1.clone()]);
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());

    // Shift+L -> Later, Shift+D -> Done, a -> Active (None), 1 & f -> toggle heavy_next.
    let later = app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::SHIFT), 1_000);
    assert!(matches!(
        later.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.disposition == Some(Some(BoardDisposition::Later))
    ));
    let done = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT), 1_001);
    assert!(matches!(
        done.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.disposition == Some(Some(BoardDisposition::Done))
    ));
    let active = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 1_002);
    assert!(matches!(
        active.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.disposition == Some(None)
    ));
    let first_1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_003);
    assert!(matches!(
        first_1.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.heavy_next == Some(true)
    ));
    app.replica.sessions.get_mut(&s1.id).unwrap().triage.heavy_next = true;
    let first_f = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 1_004);
    assert!(matches!(
        first_f.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.heavy_next == Some(false)
    ));

    // Retired r and e are no-ops both directly and through Board Leader.
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 1_005)
            .is_empty()
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE), 1_006)
            .is_empty()
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_007);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 1_008)
            .is_empty()
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_009);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE), 1_010)
            .is_empty()
    );

    // Filter mode captures L, D, 1, r, e literally without emitting commands.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1_011);
    assert!(app.view.board_filter_open);
    for (ch, mods) in [
        ('L', KeyModifiers::SHIFT),
        ('D', KeyModifiers::SHIFT),
        ('1', KeyModifiers::NONE),
        ('r', KeyModifiers::NONE),
        ('e', KeyModifiers::NONE),
    ] {
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char(ch), mods), 1_012);
        assert!(cmds.is_empty(), "filter mode leaked command for {ch}");
    }
    assert_eq!(app.view.board_filter_editor.text, "LD1re");
}

#[test]
fn board_leader_dynamic_back_to_chat_and_triage_hitboxes() {
    use agy_protocol::triage::BoardDisposition;
    use ratatui::{Terminal, backend::TestBackend};

    let s1 = sample_session("s1", 1, "Alpha");
    let mut app = seed_app(vec![s1.clone()]);
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s1.id.clone());

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 35)).unwrap();
    let render_screen = |term: &mut Terminal<TestBackend>, app: &mut App| -> String {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &theme,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
        let buf = term.backend().buffer();
        let mut txt = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                txt.push_str(buf[(x, y)].symbol());
            }
            txt.push('\n');
        }
        txt
    };
    let click = |app: &mut App, r: ratatui::layout::Rect, t: u64| {
        app.handle_mouse_at(
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            },
            t,
        )
    };

    // Default toggle_session_board renders Alt+A and clicking exits board.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_000);
    let txt = render_screen(&mut term, &mut app);
    assert!(txt.contains("Alt+A Back to chat"), "got: {txt}");
    let later_hit = app
        .view
        .hit_map
        .leader_hitboxes
        .iter()
        .find(|(_, ev)| ev.code == KeyCode::Char('L'))
        .map(|(r, _)| *r)
        .expect("L hitbox");
    let later_cmds = click(&mut app, later_hit, 1_005);
    assert!(matches!(
        later_cmds.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.disposition == Some(Some(BoardDisposition::Later))
    ));

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_010);
    let _ = render_screen(&mut term, &mut app);
    let done_hit = app
        .view
        .hit_map
        .leader_hitboxes
        .iter()
        .find(|(_, ev)| ev.code == KeyCode::Char('D'))
        .map(|(r, _)| *r)
        .expect("D hitbox");
    let done_cmds = click(&mut app, done_hit, 1_015);
    assert!(matches!(
        done_cmds.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id && req.disposition == Some(Some(BoardDisposition::Done))
    ));

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_020);
    let _ = render_screen(&mut term, &mut app);
    let back_hit = app
        .view
        .hit_map
        .leader_hitboxes
        .iter()
        .find(|(_, ev)| {
            ev.code == KeyCode::Char('a') && ev.modifiers == KeyModifiers::ALT
        })
        .map(|(r, _)| *r)
        .expect("Alt+A hitbox");
    let _ = click(&mut app, back_hit, 1_025);
    assert!(!app.view.fullscreen_board);

    // Custom toggle_session_board renders Ctrl+B and clicking exits board.
    app.view.ui_config.keymaps.toggle_session_board = "ctrl+b".into();
    app.view.fullscreen_board = true;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT), 1_030);
    let custom_txt = render_screen(&mut term, &mut app);
    assert!(custom_txt.contains("Ctrl+B Back to chat"), "got: {custom_txt}");
    let custom_hit = app
        .view
        .hit_map
        .leader_hitboxes
        .iter()
        .find(|(_, ev)| ev.code == KeyCode::Char('b') && ev.modifiers == KeyModifiers::CONTROL)
        .map(|(r, _)| *r)
        .expect("Ctrl+B hitbox");
    let _ = click(&mut app, custom_hit, 1_035);
    assert!(!app.view.fullscreen_board);
}

#[test]
fn global_alt_shift_conflict_chords_and_delete_bypass() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1.clone()]);
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());

    // Alt+Shift+K opens and closes AppModal::KeymapHelp.
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('K'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        1_020,
    );
    assert_eq!(app.modal, AppModal::KeymapHelp);
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('K'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        1_025,
    );
    assert_eq!(app.modal, AppModal::None);

    // With pending_dialogs active, Alt+D directly opens ConfirmDelete (no dialog hijack).
    app.replica.pending_dialogs.push(DialogRequest {
        request_id: "dlg-d".into(),
        toast_id: "toast-d".into(),
        session_id: s1.id.to_string(),
        title: "Confirm".into(),
        prompt: "Proceed?".into(),
        options: vec!["Allow".into(), "Deny".into()],
        created_at_ms: 1_030,
    });
    let alt_d_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 1_035);
    assert!(alt_d_cmds.is_empty());
    assert!(matches!(
        app.modal,
        AppModal::ConfirmDelete { ref targets } if targets == &vec![(s1.id.clone(), "Main".to_string(), s1.rev)]
    ));
    app.modal = AppModal::None;

    let del_cmds = app.handle_key(
        KeyEvent::new(KeyCode::Char('D'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        1_040,
    );
    assert!(del_cmds.is_empty());
    assert!(matches!(
        app.modal,
        AppModal::ConfirmDelete { ref targets } if targets == &vec![(s1.id.clone(), "Main".to_string(), s1.rev)]
    ));

    // Kitty REPORT_ALTERNATE_KEYS sends uppercase 'D' with ALT only (SHIFT cleared).
    app.modal = AppModal::None;
    let kitty_del_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::ALT), 1_045);
    assert!(kitty_del_cmds.is_empty());
    assert!(matches!(
        app.modal,
        AppModal::ConfirmDelete { ref targets } if targets == &vec![(s1.id.clone(), "Main".to_string(), s1.rev)]
    ));

    // Alt+Shift+K and Alt+Shift+H inside ModelPicker config mode must not reorder or toggle hidden providers.
    let mp_state = crate::state::modal::ModelPickerState {
        config_mode: true,
        config_tab: crate::widgets::picker_state::PickerConfigTab::Providers,
        provider_cursor_idx: 1,
        ..Default::default()
    };
    let initial_show_hidden = mp_state.show_hidden_providers;
    app.replica.models = vec![
        agy_protocol::session::ModelEntry {
            id: "m1".into(),
            name: "Model 1".into(),
            family: "Gemini".into(),
            supported_efforts: vec![],
            quota_group_key: None,
            leaving_soon: false,
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: agy_protocol::session::ProviderSourceKind::Extension,
            default_effort: None,
        },
        agy_protocol::session::ModelEntry {
            id: "m2".into(),
            name: "Model 2".into(),
            family: "Claude".into(),
            supported_efforts: vec![],
            quota_group_key: None,
            leaving_soon: false,
            provider: agy_protocol::session::ProviderKind::AntigravityAcp,
            provider_slug: Some("anthropic".into()),
            provider_source: agy_protocol::session::ProviderSourceKind::Extension,
            default_effort: None,
        },
    ];
    app.modal = AppModal::ModelPicker(mp_state);
    let k_cmds = app.handle_key(
        KeyEvent::new(KeyCode::Char('K'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        1_050,
    );
    assert!(k_cmds.is_empty(), "Alt+Shift+K leaked into ModelPicker reorder: {k_cmds:?}");
    let h_cmds = app.handle_key(
        KeyEvent::new(KeyCode::Char('H'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        1_055,
    );
    assert!(h_cmds.is_empty());
    assert!(matches!(
        app.modal,
        AppModal::ModelPicker(ref mp) if mp.show_hidden_providers == initial_show_hidden
    ));
}

#[test]
fn new_chat_modal_choices_draft_isolation_relative_paths_mouse_and_board_only() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("agy-new-chat-modal-{}-{uniq}", std::process::id()));
    let home = base.join("home");
    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    let unrelated = base.join("unrelated-default");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    std::fs::create_dir_all(&unrelated).unwrap();

    let mut s1 = sample_session("s1", 1, "Alpha");
    s1.cwd = repo_a.display().to_string();
    let mut app = App::with_home_dir(unrelated.display().to_string(), Some(home.clone()));
    let _ = app.apply_bootstrap(BootstrapResponse {
        hub_epoch: 1,
        snapshot_seq: 1,
        sessions: vec![s1.clone()],
        models: Vec::new(),
        pinned_model_ids: Vec::new(),
        quota: QuotaSnapshot::default(),
        active_toasts: Vec::new(),
        toast_inbox: Vec::new(),
        pending_dialogs: Vec::new(),
        pending_elicitations: Vec::new(),
        web_chats: Vec::new(),
        available_commands: Vec::new(),
        saved_model_efforts: Default::default(),
        runtime_config: PublicRuntimeConfig::default(),
        host_home_dir: None,
        host_name: None,
    });

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let modal_bg = crate::theme::to_ratatui_color(th.palette.modal_bg);
    let selected_bg = crate::theme::to_ratatui_color(th.palette.selected_bg);
    let alt = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let render_at = |app: &mut App, w: u16, h: u16| -> (String, ratatui::buffer::Buffer) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
            app.apply_frame_output(out);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut txt = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                txt.push_str(buf[(x, y)].symbol());
            }
            txt.push('\n');
        }
        (txt, buf)
    };

    // 1. Alt+N opens popup defaulted to New chat here; render checks bg integrity, left-truncation, and hitboxes.
    assert!(app.handle_key(alt('n'), 1_000).is_empty());
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 0 });
    let (screen, buf) = render_at(&mut app, 100, 28);
    assert!(screen.contains("New Chat"));
    assert!(
        screen.contains("repo-a"),
        "expected leaf folder name to stay visible:\n{screen}"
    );
    assert!(screen.contains("[1] New chat here"));
    assert!(screen.contains("[2] Choose folder"));
    assert!(screen.contains("[3] New chat in ~"));
    let modal_rect = app.view.hit_map.new_chat_modal_rect.expect("new_chat_modal_rect");
    assert_eq!(app.view.hit_map.new_chat_hitboxes.len(), 3);
    for y in modal_rect.y..modal_rect.y + modal_rect.height {
        for x in modal_rect.x..modal_rect.x + modal_rect.width {
            let bg = buf[(x, y)].bg;
            assert!(
                bg == modal_bg || bg == selected_bg,
                "modal cell ({x},{y}) leaked bg {bg:?}"
            );
        }
    }

    // Narrow render (30x6), mouse wheel navigation (0..=2), and no_bg render stay safe.
    let (narrow_screen, _) = render_at(&mut app, 30, 6);
    assert!(narrow_screen.contains("[1] New chat here"));
    assert!(narrow_screen.contains("[3] New chat in ~"));
    assert_eq!(app.view.hit_map.new_chat_hitboxes.len(), 3);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
        1_002,
    );
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 1 });
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
        1_003,
    );
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 2 });
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
        1_003,
    );
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 2 });
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
        1_004,
    );
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 1 });
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
        1_004,
    );
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 0 });
    let mut no_bg_pal = th.palette.clone();
    no_bg_pal.no_bg = true;
    let no_bg_th = crate::theme::ThemeStyles::from_palette(no_bg_pal);
    let mut no_bg_term = Terminal::new(TestBackend::new(100, 28)).unwrap();
    no_bg_term
        .draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &no_bg_th, 1_005);
            app.apply_frame_output(out);
        })
        .unwrap();
    let r0_nobg = app.view.hit_map.new_chat_hitboxes[0].0;
    assert!(
        no_bg_term.backend().buffer()[(r0_nobg.x, r0_nobg.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );

    // Dismissals: Esc, q, repeat Alt+N, and outside click.
    assert!(app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_010).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.handle_key(alt('n'), 1_020).is_empty());
    assert!(app.handle_key(plain('q'), 1_025).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.handle_key(alt('n'), 1_030).is_empty());
    assert!(app.handle_key(alt('n'), 1_035).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.handle_key(alt('n'), 1_040).is_empty());
    let _ = render_at(&mut app, 100, 28);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        1_045,
    );
    assert_eq!(app.modal, AppModal::None);

    // Home-formatted folder display and immediate shortcuts: Enter, 1, n.
    let _ = app.open_draft_session_in_cwd(home.display().to_string(), None, false);
    assert!(app.handle_key(alt('n'), 1_050).is_empty());
    let (home_screen, _) = render_at(&mut app, 100, 28);
    assert!(home_screen.contains("Folder  ~"));
    for confirm_key in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        plain('1'),
        plain('n'),
    ] {
        assert!(app.handle_key(alt('n'), 1_060).is_empty());
        assert!(app.handle_key(confirm_key, 1_065).is_empty());
        assert_eq!(app.modal, AppModal::None);
        assert!(app.view.is_draft());
        assert_eq!(app.view.draft().unwrap().cwd, home.display().to_string());
    }

    // 2. Choice 2 shortcuts (2, o, Alt+O) open FolderPicker with preserve_draft == false.
    for key in [plain('2'), plain('o'), alt('o')] {
        assert!(app.handle_key(alt('n'), 1_070).is_empty());
        let cmds = app.handle_key(key, 1_075);
        assert!(
            matches!(
                cmds.as_slice(),
                [HubCommand::BrowseFolders { .. }, HubCommand::FetchFolders { .. }]
            ),
            "expected BrowseFolders + FetchFolders, got {cmds:?}"
        );
        assert!(matches!(
            &app.modal,
            AppModal::FolderPicker(fp)
                if !fp.preserve_draft
                    && fp.started_in_folder_mode
                    && fp.tab == crate::state::modal::FolderPickerTab::Browse
                    && !fp.search_mode
        ));
        app.modal = AppModal::None;
    }

    // Choice 3 shortcuts (3, ~, and click) open blank draft in ~ with home_guard_approved = true.
    for confirm_home in [plain('3'), plain('~')] {
        let _ = app.open_draft_session_in_cwd(repo_a.display().to_string(), None, false);
        app.view.composer_editor.set_text("drop me");
        assert!(app.handle_key(alt('n'), 1_076).is_empty());
        assert!(app.handle_key(confirm_home, 1_077).is_empty());
        assert_eq!(app.modal, AppModal::None);
        assert_eq!(app.view.draft().unwrap().cwd, home.display().to_string());
        assert!(app.view.draft().unwrap().home_guard_approved);
        assert_eq!(app.view.composer_editor.text, "");
        // Sending Turn 1 skips HomeDirGuard because user chose New chat in ~ intentionally.
        app.view.composer_editor.set_text("quick home question");
        app.view.composer_editor.enter_insert_mode();
        let send_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_078);
        assert!(matches!(send_cmds.as_slice(), [HubCommand::CreateSessionAndSend { .. }]));
    }

    // Worktree creation via FolderPicker -w <slug> opens blank draft.
    assert!(app.handle_key(alt('n'), 1_080).is_empty());
    let _ = app.handle_key(plain('2'), 1_082);
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.search_mode = true;
        fp.query = format!("{} -w my-wt", repo_b.display());
        fp.filtered.clear();
    }
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_084).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(app.view.draft().unwrap().cwd, repo_b.display().to_string());
    assert_eq!(
        app.view.draft().unwrap().auto_worktree_slug.as_deref(),
        Some("my-wt")
    );

    // 3. Draft isolation catch: Alt+N -> Choose folder starts blank (even from ~),
    // cancelling preserves old text, and direct Alt+O preserves old draft text.
    for start_dir in [&repo_a, &home] {
        let _ = app.open_draft_session_in_cwd(start_dir.display().to_string(), None, false);
        app.view.composer_editor.set_text("old unsent text");
        app.view.queued_attachments.push(AttachmentPayload {
            mime_type: "text/plain".into(),
            filename: "note.txt".into(),
            base64_data: "aGk=".into(),
        });

        // Cancel Alt+N keeps draft intact.
        assert!(app.handle_key(alt('n'), 1_100).is_empty());
        assert!(app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_102).is_empty());
        assert_eq!(app.view.composer_editor.text, "old unsent text");
        assert_eq!(app.view.queued_attachments.len(), 1);

        // Cancel FolderPicker opened from Alt+N keeps draft intact.
        assert!(app.handle_key(alt('n'), 1_104).is_empty());
        let _ = app.handle_key(plain('2'), 1_106);
        assert!(app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_108).is_empty());
        assert_eq!(app.view.composer_editor.text, "old unsent text");
        assert_eq!(app.view.queued_attachments.len(), 1);

        // Confirming FolderPicker opened from Alt+N starts blank.
        assert!(app.handle_key(alt('n'), 1_110).is_empty());
        let _ = app.handle_key(plain('2'), 1_112);
        if let AppModal::FolderPicker(ref mut fp) = app.modal {
            fp.query = repo_b.display().to_string();
            fp.filtered.clear();
        }
        assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_114).is_empty());
        assert_eq!(app.view.draft().unwrap().cwd, repo_b.display().to_string());
        assert_eq!(app.view.composer_editor.text, "");
        assert!(app.view.queued_attachments.is_empty());
    }

    // Direct Alt+O on draft still preserves unsent text + attachment.
    let _ = app.open_draft_session_in_cwd(repo_a.display().to_string(), None, false);
    app.view.composer_editor.set_text("keep me");
    app.view.queued_attachments.push(AttachmentPayload {
        mime_type: "text/plain".into(),
        filename: "keep.txt".into(),
        base64_data: "aGk=".into(),
    });
    let alt_o_cmds = app.handle_key(alt('o'), 1_120);
    assert!(matches!(
        alt_o_cmds.as_slice(),
        [HubCommand::BrowseFolders { .. }, HubCommand::FetchFolders { cwd: Some(c), .. }] if c == &repo_a.display().to_string()
    ));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.preserve_draft
    ));
    // 4. Draft path catch: switch to Projects tab, enter search mode, Tab completion, and relative path resolve against repo-a.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 1_120);
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.search_mode = true;
        fp.filtered = vec![agy_protocol::wire::FolderCandidateDto {
            cwd: repo_a.display().to_string(),
            display_path: repo_a.display().to_string(),
            name: "repo-a".into(),
            source: agy_protocol::wire::FolderSourceDto::Current,
            session_count: 1,
            last_modified_ms: 0,
            recent_titles: Vec::new(),
            markers: Vec::new(),
        }];
        fp.selected_idx = 0;
    }
    let tab_cmds = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 1_120);
    assert!(matches!(
        tab_cmds.as_slice(),
        [HubCommand::FetchFolders { cwd: Some(c), .. }] if c == &repo_a.display().to_string()
    ));
    let type_cmds = app.handle_key(plain('/'), 1_121);
    assert!(matches!(
        type_cmds.as_slice(),
        [HubCommand::FetchFolders { cwd: Some(c), .. }] if c == &repo_a.display().to_string()
    ));
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.query = "../repo-b".into();
        fp.filtered.clear();
    }
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_122).is_empty());
    assert_eq!(
        app.view.draft().unwrap().cwd,
        repo_a.join("../repo-b").display().to_string()
    );
    assert_eq!(app.view.composer_editor.text, "keep me");
    assert_eq!(app.view.queued_attachments.len(), 1);

    // 5. Single-click rows confirm immediately (including row 2 -> ~ with home_guard_approved).
    let _ = app.open_draft_session_in_cwd(repo_a.display().to_string(), None, false);
    app.view.composer_editor.set_text("click test");
    assert!(app.handle_key(alt('n'), 1_130).is_empty());
    let _ = render_at(&mut app, 100, 28);
    let r0 = app.view.hit_map.new_chat_hitboxes[0].0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r0.x,
            row: r0.y,
            modifiers: KeyModifiers::NONE,
        },
        1_132,
    );
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());
    assert_eq!(app.view.composer_editor.text, "");

    assert!(app.handle_key(alt('n'), 1_134).is_empty());
    let _ = render_at(&mut app, 100, 28);
    let r1 = app.view.hit_map.new_chat_hitboxes[1].0;
    let click1_cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r1.x,
            row: r1.y,
            modifiers: KeyModifiers::NONE,
        },
        1_136,
    );
    assert!(matches!(
        click1_cmds.as_slice(),
        [HubCommand::BrowseFolders { .. }, HubCommand::FetchFolders { .. }]
    ));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if !fp.preserve_draft
    ));
    app.modal = AppModal::None;

    assert!(app.handle_key(alt('n'), 1_137).is_empty());
    let _ = render_at(&mut app, 100, 28);
    let r2 = app.view.hit_map.new_chat_hitboxes[2].0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r2.x,
            row: r2.y,
            modifiers: KeyModifiers::NONE,
        },
        1_138,
    );
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(app.view.draft().unwrap().cwd, home.display().to_string());
    assert!(app.view.draft().unwrap().home_guard_approved);

    // Leader n (chat and non-board_only Board) opens NewChat modal.
    app.modal = AppModal::Leader { group_filter: None };
    assert!(app.handle_key(plain('n'), 1_140).is_empty());
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 0 });
    app.modal = AppModal::None;

    app.view.fullscreen_board = true;
    app.modal = AppModal::Leader { group_filter: None };
    assert!(app.handle_key(plain('n'), 1_142).is_empty());
    assert_eq!(app.modal, AppModal::NewChat { selected_idx: 0 });
    app.modal = AppModal::None;
    app.view.fullscreen_board = false;

    // Direct shortcuts stay direct: /new, LeftSessions n, SessionSwitcher n.
    assert!(
        app.dispatch_slash_command(
            SlashCommand::NewSession {
                path: None,
                worktree_slug: None,
            },
            1_150,
        )
        .is_empty()
    );
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());

    app.set_focus(FocusPane::LeftSessions);
    assert!(app.handle_key(plain('n'), 1_152).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());

    app.open_switcher("", 1_154);
    assert!(app.handle_key(plain('n'), 1_156).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());

    app.open_switcher(">new", 1_157);
    assert!(app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_158).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert!(app.view.is_draft());

    // board_only mode blocks Alt+N and Board Leader n with existing status notice.
    app.view.fullscreen_board = true;
    app.view.board_only = true;
    app.view.status_banner = None;
    assert!(app.handle_key(alt('n'), 1_160).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Cannot open a draft chat in board-only mode.")
    );
    app.view.status_banner = None;
    app.modal = AppModal::Leader { group_filter: None };
    assert!(app.handle_key(plain('n'), 1_162).is_empty());
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Cannot open a draft chat in board-only mode.")
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn drag_selection_scroll_mid_drag_extends_across_offscreen_lines_up_and_down() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let s1 = sample_session("s1", 1, "ScrollSel");
    let mut app = seed_app(vec![s1]);
    let body = (1..=40)
        .map(|i| format!("Line {i:02}: item {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: body,
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let reversed_rows = |term: &Terminal<TestBackend>, rect: ratatui::layout::Rect| -> Vec<u16> {
        let buf = term.backend().buffer();
        (rect.y..rect.y + rect.height)
            .filter(|&y| {
                (rect.x..rect.x + rect.width)
                    .any(|x| buf[(x, y)].modifier.contains(Modifier::REVERSED))
            })
            .collect()
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    assert!(center.height >= 10, "unexpected center height: {center:?}");

    // 1. Scroll up so early lines are visible, drag down across a wheel ScrollDown that pushes the anchor off-screen.
    for t in 0..10u64 {
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::ScrollUp, center.x + 4, center.y + 2),
            1_000 + t,
        );
    }
    render_once(&mut term, &mut app);
    let anchor_row = center.y + 2;
    let anchor_line = app.view.hit_map.pane_lines[1][2].clone();
    let start_col = center.x + anchor_line.find("Line").expect("Line marker") as u16;
    let release_row = center.y + center.height - 2;
    let end_col = center.x + 25;

    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), start_col, anchor_row),
        1_100,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), end_col, release_row),
        1_110,
    );
    for t in 0..5u64 {
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::ScrollDown, end_col, release_row),
            1_120 + t,
        );
    }
    render_once(&mut term, &mut app);
    let rev_rows = reversed_rows(&term, center);
    assert!(
        rev_rows.contains(&center.y) && rev_rows.contains(&release_row),
        "expected highlight pinned from top edge {} through release row {}, got {rev_rows:?}",
        center.y,
        release_row
    );
    let down_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), end_col, release_row),
        1_140,
    );
    let down_copied = match down_cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => txt.clone(),
        other => panic!("expected CopyOsc52 after scroll-down drag, got {other:?}"),
    };
    let expected_end_line = app.view.hit_map.pane_lines[1][(release_row - center.y) as usize].clone();
    let anchor_tag: String = anchor_line.trim().chars().take(7).collect();
    let end_tag: String = expected_end_line.trim().chars().take(7).collect();
    assert!(
        down_copied.contains(&anchor_tag) && down_copied.contains(&end_tag),
        "expected copied text to span off-screen anchor {anchor_tag:?} through {end_tag:?}, got {down_copied:?}"
    );
    assert!(
        down_copied.lines().count() > usize::from(center.height),
        "expected copied lines ({}) to exceed viewport height ({}): {down_copied:?}",
        down_copied.lines().count(),
        center.height
    );

    // 2. Reverse drag (bottom-to-top) with wheel ScrollUp pushes bottom anchor off-screen.
    render_once(&mut term, &mut app);
    let rev_anchor_row = center.y + center.height - 2;
    let rev_anchor_line =
        app.view.hit_map.pane_lines[1][(rev_anchor_row - center.y) as usize].clone();
    let rev_end_row = center.y + 1;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), end_col, rev_anchor_row),
        1_200,
    );
    for t in 0..5u64 {
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::ScrollUp, start_col, rev_end_row),
            1_210 + t,
        );
    }
    render_once(&mut term, &mut app);
    let up_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), start_col, rev_end_row),
        1_230,
    );
    let up_copied = match up_cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => txt.clone(),
        other => panic!("expected CopyOsc52 after scroll-up drag, got {other:?}"),
    };
    let rev_anchor_tag: String = rev_anchor_line.trim().chars().take(7).collect();
    let rev_end_line = app.view.hit_map.pane_lines[1][(rev_end_row - center.y) as usize].clone();
    let rev_end_tag: String = rev_end_line.trim().chars().take(7).collect();
    assert!(
        up_copied.contains(&rev_anchor_tag) && up_copied.contains(&rev_end_tag),
        "expected reverse drag to span {rev_end_tag:?}..={rev_anchor_tag:?}, got {up_copied:?}"
    );
    assert!(
        up_copied.lines().count() > usize::from(center.height),
        "expected reverse copied lines ({}) > viewport ({}): {up_copied:?}",
        up_copied.lines().count(),
        center.height
    );

    // 3. Out-of-bounds vertical Drag below pane_rects[1] auto-scrolls by 1 line per event.
    let before_offset = app.view.scroll_offset_from_bottom;
    assert!(before_offset >= 2, "expected scrolled-up offset before edge drag");
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), start_col, center.y + 3),
        1_300,
    );
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            start_col + 5,
            center.y + center.height,
        ),
        1_310,
    );
    assert_eq!(
        app.view.scroll_offset_from_bottom,
        before_offset - 1,
        "dragging strictly below pane should auto-scroll down 1 line"
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), start_col + 5, center.y + center.height),
        1_320,
    );
}

#[test]
fn drag_selection_scroll_mid_drag_works_in_btw_and_margin_docks() {
    use agy_protocol::session::BtwTab;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "BtwScroll");
    let mut app = seed_app(vec![s1]);
    let btw_body = (1..=35)
        .map(|i| format!("Btw {i:02}: note {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.active_btw_tab = Some("btw-1".into());
        det.btw_tabs = vec![BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: "test-model".into(),
            messages: vec![ChatMessage {
                id: "bm1".into(),
                role: MessageRole::Assistant,
                text: btw_body,
                thought: None,
                created_at_ms: 100,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
            working: false,
            queued_prompts: Vec::new(),
            conversation_id: None,
        }];
    }
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let right = app.view.hit_map.pane_rects[2];
    assert!(right.height >= 6, "unexpected /btw rect: {right:?}");

    // Wheel ScrollUp in bottom-anchored /btw must increase btw_scroll toward older lines.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::ScrollUp, right.x + 2, right.y + 2),
        1_010,
    );
    assert!(
        app.view.btw_scroll > 0,
        "ScrollUp in /btw should increase btw_scroll, got {}",
        app.view.btw_scroll
    );
    let after_up = app.view.btw_scroll;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::ScrollDown, right.x + 2, right.y + 2),
        1_020,
    );
    assert!(
        app.view.btw_scroll < after_up,
        "ScrollDown in /btw should decrease btw_scroll from {after_up}, got {}",
        app.view.btw_scroll
    );

    // Mid-selection scroll up in /btw copies across off-screen anchor + newly visible line.
    render_once(&mut term, &mut app);
    let anchor_row = right.y + right.height - 2;
    let anchor_line = app.view.hit_map.pane_lines[2][(anchor_row - right.y) as usize].clone();
    let end_row = right.y + 1;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), right.x + 12, anchor_row),
        1_030,
    );
    for t in 0..5u64 {
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::ScrollUp, right.x + 1, end_row),
            1_040 + t,
        );
    }
    render_once(&mut term, &mut app);
    let cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), right.x, end_row),
        1_060,
    );
    let copied = match cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => txt.clone(),
        other => panic!("expected CopyOsc52 from /btw scroll-drag, got {other:?}"),
    };
    let anchor_tag: String = anchor_line.trim().chars().take(6).collect();
    let end_line = app.view.hit_map.pane_lines[2][(end_row - right.y) as usize].clone();
    let end_tag: String = end_line.trim().chars().take(6).collect();
    assert!(
        copied.contains(&anchor_tag) && copied.contains(&end_tag),
        "expected /btw drag to span {end_tag:?}..={anchor_tag:?}, got {copied:?}"
    );
    assert!(copied.lines().count() > usize::from(right.height));

    // Margin dock mid-drag wheel scroll down copies off-screen top anchor through newly visible row.
    app.view.right_dock_mode = RightDockMode::Margin;
    app.view.margin_scroll = 0;
    if let Some(ref mut det) = app.replica.active_detail {
        det.full_margin.sess_summary = Some("Long margin overview".into());
        det.full_margin.diag_ok = false;
        det.full_margin.diag_errors = 4;
        det.full_margin.diag_items = (1..=4)
            .map(|i| agy_protocol::session::DiagAlert {
                file: format!("src/m{i:02}.rs"),
                summary: format!(
                    "Margin item {i:02} {}",
                    "overflow detail wrapping line ".repeat(6)
                ),
            })
            .collect();
    }
    render_once(&mut term, &mut app);
    let m_rect = app.view.hit_map.pane_rects[2];
    let m_anchor_line = app.view.hit_map.pane_lines[2][1].clone();
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), m_rect.x, m_rect.y + 1),
        1_100,
    );
    for t in 0..4u64 {
        let _ = app.handle_mouse_at(
            mouse(
                MouseEventKind::ScrollDown,
                m_rect.x + 1,
                m_rect.y + m_rect.height - 1,
            ),
            1_110 + t,
        );
    }
    render_once(&mut term, &mut app);
    let m_end_line =
        app.view.hit_map.pane_lines[2][usize::from(m_rect.height.saturating_sub(1))].clone();
    let m_cmds = app.handle_mouse_at(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            m_rect.x + 10,
            m_rect.y + m_rect.height - 1,
        ),
        1_130,
    );
    let m_copied = match m_cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => txt.clone(),
        other => panic!("expected CopyOsc52 from Margin scroll-drag, got {other:?}"),
    };
    let m_anchor_tag: String = m_anchor_line.trim().chars().take(6).collect();
    let m_end_tag: String = m_end_line.trim().chars().take(6).collect();
    assert!(
        m_copied.contains(&m_anchor_tag) && m_copied.contains(&m_end_tag),
        "expected Margin drag to span {m_anchor_tag:?}..={m_end_tag:?}, got {m_copied:?}"
    );
    assert!(m_copied.lines().count() > usize::from(m_rect.height));

    // Wheel scroll while dragging History or LeftSessions cancels drag instead of drifting.
    app.view.right_dock_mode = RightDockMode::History;
    render_once(&mut term, &mut app);
    let h_rect = app.view.hit_map.pane_rects[2];
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), h_rect.x, h_rect.y),
        1_140,
    );
    assert!(app.view.drag_selection.active);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::ScrollDown, h_rect.x, h_rect.y),
        1_145,
    );
    assert!(!app.view.drag_selection.active);

    let l_rect = app.view.hit_map.pane_rects[0];
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), l_rect.x, l_rect.y + l_rect.height - 1),
        1_150,
    );
    if app.view.drag_selection.active {
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::ScrollDown, l_rect.x, l_rect.y),
            1_155,
        );
        assert!(!app.view.drag_selection.active);
    }
}

#[test]
fn copy_tooltip_dismisses_on_scroll_and_pointer_drags_clear_on_cancel_or_esc() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "CancelCopy");
    let mut app = seed_app(vec![s1]);
    let body = (1..=30)
        .map(|i| format!("Row {i:02}: alpha beta gamma"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: body,
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(crate::ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(out.unwrap());
    let center = app.view.hit_map.pane_rects[1];
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 1. Copy tooltip is dismissed when scrolling.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_000,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), center.x + 12, center.y + 2),
        1_005,
    );
    let cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), center.x + 12, center.y + 2),
        1_010,
    );
    if let [HubCommand::CopyOsc52(txt)] = cmds.as_slice() {
        app.view.record_clipboard_copy(txt, 1_010);
    } else {
        panic!("expected CopyOsc52, got {cmds:?}");
    }
    assert!(app.view.copy_tooltip.is_some());
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::ScrollUp, center.x + 2, center.y + 2),
        1_020,
    );
    assert!(
        app.view.copy_tooltip.is_none(),
        "copy_tooltip should clear on scroll"
    );

    // 2. Esc cancels a visible drag and preserves composer vim_mode without falling through.
    assert_eq!(
        app.view.composer_editor.vim_mode(),
        crate::widgets::word_edit::VimMode::Insert
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_030,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), center.x + 10, center.y + 2),
        1_032,
    );
    assert!(app.view.drag_selection.is_dragged());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_035);
    assert!(
        !app.view.drag_selection.active,
        "Esc should clear active drag_selection"
    );
    assert_eq!(
        app.view.composer_editor.vim_mode(),
        crate::widgets::word_edit::VimMode::Insert,
        "Esc cancelling a visible drag must not fall through to Vim Normal mode"
    );
    let up_after_esc = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), center.x + 12, center.y + 2),
        1_040,
    );
    assert!(up_after_esc.is_empty());

    // 3. Right and Middle clicks clear active drag selection.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_050,
    );
    assert!(app.view.drag_selection.active);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Right), center.x + 2, center.y + 2),
        1_055,
    );
    assert!(
        !app.view.drag_selection.active,
        "Right click should clear active drag_selection"
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_056,
    );
    assert!(app.view.drag_selection.active);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Middle), center.x + 2, center.y + 2),
        1_057,
    );
    assert!(
        !app.view.drag_selection.active,
        "Middle click should clear active drag_selection"
    );

    // 4. Layout/session switches clear active drag selection.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_060,
    );
    assert!(app.view.drag_selection.active);
    crate::reduce::action::toggle_btw_dock(&mut app);
    assert!(
        !app.view.drag_selection.active,
        "toggle_btw_dock should clear active drag_selection"
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_062,
    );
    assert!(app.view.drag_selection.active);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT), 1_063);
    assert!(
        !app.view.drag_selection.active,
        "toggle_margin_sidebar should clear active drag_selection"
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT), 1_064);

    // 5. cancel_pointer_drags clears active drag selection (used by FocusLost/Resize).
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, center.y + 2),
        1_070,
    );
    assert!(app.view.drag_selection.active);
    app.cancel_pointer_drags();
    assert!(
        !app.view.drag_selection.active,
        "cancel_pointer_drags should clear active drag_selection"
    );

    // 6. Modal wheel scroll preserves copy_tooltip; mid-drag vertical shrink syncs bounds without bleeding highlight.
    app.view.push_selection_copy_tooltip(center.x + 4, center.y + 4, center, "hi", 1_080);
    app.modal = AppModal::Topics { cursor_idx: 0 };
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::ScrollDown, center.x + 4, center.y + 4),
        1_085,
    );
    assert!(
        app.view.copy_tooltip.is_some(),
        "modal wheel scroll should not wipe hidden copy_tooltip"
    );
    app.modal = AppModal::None;

    let mut out_full = None;
    term.draw(|f| {
        out_full = Some(crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_090));
    })
    .unwrap();
    app.apply_frame_output(out_full.unwrap());
    let full_center = app.view.hit_map.pane_rects[1];
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), full_center.x + 1, full_center.y + 1),
        1_092,
    );
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            full_center.x + 8,
            full_center.y + full_center.height - 1,
        ),
        1_094,
    );
    // Banner appears mid-drag, shrinking transcript_rect by 1 row.
    app.view.set_status_banner("Notice", 1_095);
    let mut out_shrunk = None;
    term.draw(|f| {
        out_shrunk = Some(crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_095));
    })
    .unwrap();
    let shrunk_rect = out_shrunk.as_ref().unwrap().hit_map.pane_rects[1];
    assert!(shrunk_rect.height < full_center.height);
    let bleed_row = shrunk_rect.y + shrunk_rect.height;
    let buf = term.backend().buffer();
    assert!(
        !(shrunk_rect.x..shrunk_rect.x + shrunk_rect.width)
            .any(|x| buf[(x, bleed_row)].modifier.contains(ratatui::style::Modifier::REVERSED)),
        "drag highlight must not bleed onto row {bleed_row} after transcript shrunk"
    );
    app.apply_frame_output(out_shrunk.unwrap());
    assert_eq!(app.view.drag_selection.bounds, shrunk_rect);
    let _ = crate::reduce::server::select_viewed_session(&mut app, &SessionId::from("s1"), 1_099);
    assert!(
        !app.view.drag_selection.active,
        "select_viewed_session should clear active drag_selection"
    );

    // Leader l and open_draft_chat also clear drag and copy_tooltip.
    app.view.drag_selection.active = true;
    app.view.push_selection_copy_tooltip(shrunk_rect.x + 2, shrunk_rect.y + 2, shrunk_rect, "ok", 1_100);
    let _ = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        1_101,
    );
    assert!(!app.view.drag_selection.active);
    assert!(app.view.copy_tooltip.is_none());

    app.view.drag_selection.active = true;
    app.view.push_selection_copy_tooltip(shrunk_rect.x + 2, shrunk_rect.y + 2, shrunk_rect, "ok", 1_102);
    let _ = crate::reduce::action::open_draft_session_in_cwd(&mut app, "/tmp/demo".into(), None, false);
    assert!(!app.view.drag_selection.active);
    assert!(app.view.copy_tooltip.is_none());
}

#[test]
fn file_links_hover_copy_click_drag_remote_tools_btw_and_used_modal() {
    use agy_protocol::session::{ToolCallView, UsedCategory, UsedItem};
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let draw_app = |term: &mut Terminal<TestBackend>, app: &mut App, now_ms: u64| -> String {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                now_ms,
            ));
        })
        .unwrap();
        if let Some(fo) = out {
            app.apply_frame_output(fo);
        }
        let buf = term.backend().buffer();
        let mut lines = Vec::new();
        for y in 0..buf.area.height {
            let mut row = String::new();
            for x in 0..buf.area.width {
                row.push_str(buf[(x, y)].symbol());
            }
            lines.push(row);
        }
        lines.join("\n")
    };

    let s1 = sample_session("s1", 1, "Links");
    let mut app = seed_app(vec![s1.clone()]);
    app.view.home_dir = Some(std::path::PathBuf::from("/home/u"));

    // Seed unique vs colliding Used basenames, plus relative/abs alias and search query noise.
    let mut used_details = BTreeMap::new();
    used_details.insert(
        "files".to_string(),
        UsedCategory {
            count: 4,
            agent_count: 0,
            items: vec![
                UsedItem {
                    name: "unique.rs".into(),
                    paste_path: Some("/tmp/repo/src/unique.rs".into()),
                },
                UsedItem {
                    name: "alias.rs".into(),
                    paste_path: Some("/tmp/repo/src/alias.rs".into()),
                },
                UsedItem {
                    name: "alias.rs".into(),
                    paste_path: Some("src/alias.rs".into()),
                },
                UsedItem {
                    name: "dup.rs".into(),
                    paste_path: Some("/tmp/repo/a/dup.rs".into()),
                },
                UsedItem {
                    name: "dup.rs".into(),
                    paste_path: Some("/tmp/repo/b/dup.rs".into()),
                },
            ],
        },
    );
    used_details.insert(
        "search".to_string(),
        UsedCategory {
            count: 1,
            agent_count: 0,
            items: vec![UsedItem {
                name: "/tmp/other/unique.rs".into(),
                paste_path: Some("/tmp/other/unique.rs".into()),
            }],
        },
    );
    used_details.insert(
        "web".to_string(),
        UsedCategory {
            count: 1,
            agent_count: 0,
            items: vec![UsedItem {
                name: "docs".into(),
                paste_path: Some("https://example.com/guide".into()),
            }],
        },
    );
    used_details.insert(
        "shell".to_string(),
        UsedCategory {
            count: 1,
            agent_count: 0,
            items: vec![UsedItem {
                name: "cargo test".into(),
                paste_path: Some("cargo test".into()),
            }],
        },
    );
    let unique_map = {
        let det = app.replica.active_detail.as_mut().unwrap();
        det.full_margin.used_details = used_details;
        crate::queries::used::unique_used_files_by_basename(&app.replica, &app.view)
    };
    assert_eq!(
        unique_map.get("unique.rs").map(String::as_str),
        Some("/tmp/repo/src/unique.rs")
    );
    assert_eq!(
        unique_map.get("alias.rs").map(String::as_str),
        Some("/tmp/repo/src/alias.rs")
    );
    assert!(!unique_map.contains_key("dup.rs"));

    // Seed chat messages (markdown link, backtick unique basename, bare URL, read tool, edit tool with diff).
    let det = app.replica.active_detail.as_mut().unwrap();
    det.messages = vec![
        ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "check files".into(),
            thought: None,
            tool_calls: Vec::new(),
            created_at_ms: 100,
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: "Open [app.rs](file:///tmp/repo/src/app.rs#L10-L20), `unique.rs:5`, `dup.rs`, and https://example.com.".into(),
            thought: None,
            tool_calls: vec![
                ToolCallView {
                    id: "tc-read".into(),
                    kind: "read".into(),
                    verb_active: "Reading".into(),
                    verb_done: "Read".into(),
                    badge_glyph: "·".into(),
                    badge_role: "read".into(),
                    target: "/tmp/repo/src/lib.rs".into(),
                    status: "completed".into(),
                    line_range: Some("L3-L9".into()),
                    added: 0,
                    removed: 0,
                    error_preview: None,
                    raw_output: None,
                    expanded: false,
                },
                ToolCallView {
                    id: "tc-edit".into(),
                    kind: "edit".into(),
                    verb_active: "Editing".into(),
                    verb_done: "Edited".into(),
                    badge_glyph: "·".into(),
                    badge_role: "edit".into(),
                    target: "/tmp/repo/src/edit.rs".into(),
                    status: "completed".into(),
                    line_range: None,
                    added: 1,
                    removed: 1,
                    error_preview: None,
                    raw_output: Some("-old\n+new".into()),
                    expanded: false,
                },
                ToolCallView {
                    id: "tc-r1".into(),
                    kind: "read".into(),
                    verb_active: "Reading".into(),
                    verb_done: "Read".into(),
                    badge_glyph: "·".into(),
                    badge_role: "read".into(),
                    target: "/tmp/repo/src/g1.rs".into(),
                    status: "completed".into(),
                    line_range: None,
                    added: 0,
                    removed: 0,
                    error_preview: None,
                    raw_output: None,
                    expanded: false,
                },
                ToolCallView {
                    id: "tc-r2".into(),
                    kind: "read".into(),
                    verb_active: "Reading".into(),
                    verb_done: "Read".into(),
                    badge_glyph: "·".into(),
                    badge_role: "read".into(),
                    target: "/tmp/repo/src/g2.rs".into(),
                    status: "completed".into(),
                    line_range: None,
                    added: 0,
                    removed: 0,
                    error_preview: None,
                    raw_output: None,
                    expanded: false,
                },
            ],
            created_at_ms: 101,
            is_recovered: false,
            telemetry: None,
        },
    ];
    det.btw_tabs[0].messages = vec![ChatMessage {
        id: "b1".into(),
        role: MessageRole::Assistant,
        text: "Side [side.rs](file:///tmp/repo/src/side.rs#L7)".into(),
        thought: None,
        tool_calls: Vec::new(),
        created_at_ms: 102,
        is_recovered: false,
        telemetry: None,
    }];
    app.view.details_overrides.insert("turn:1:a1".into(), true);
    app.view.details_overrides.insert("toolgrp:1:2:tc-r1".into(), true);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    app.view.right_dock_mode = RightDockMode::Btw;
    let _ = draw_app(&mut term, &mut app, 1_000);

    // Find hitboxes for each link kind.
    let find_hit = |app: &App, pred: &dyn Fn(&crate::state::view::LinkHitbox) -> bool| {
        app.view
            .hit_map
            .link_hitboxes
            .iter()
            .find(|h| pred(h))
            .cloned()
            .expect("expected link hitbox")
    };
    let app_hit = find_hit(&app, &|h| {
        h.pane == crate::state::view::PaneId::CenterChat
            && matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(10), line_end: Some(20) } if raw_path == "/tmp/repo/src/app.rs")
    });
    let _unique_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(5), .. } if raw_path == "/tmp/repo/src/unique.rs")
    });
    assert!(
        !app.view
            .hit_map
            .link_hitboxes
            .iter()
            .any(|h| matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, .. } if raw_path.ends_with("dup.rs")))
    );

    // 1. Hover renders floating path pill.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_010,
    );
    assert!(app.view.hovered_link.is_some());
    let hovered_screen = draw_app(&mut term, &mut app, 1_010);
    assert!(hovered_screen.contains("src/app.rs:10-20"), "{hovered_screen}");

    // 2. Right-click copies relative path and copy_tooltip suppresses hover pill.
    let rclick = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_020,
    );
    assert_eq!(rclick, vec![HubCommand::CopyOsc52("src/app.rs:10-20".into())]);
    app.view.record_clipboard_copy("src/app.rs:10-20", 1_020);
    let after_copy_screen = draw_app(&mut term, &mut app, 1_025);
    assert!(after_copy_screen.contains("✓ Copied"));
    assert!(!after_copy_screen.contains("r-click copy"));

    // Expire copy tooltip and redraw so hitboxes are uncovered before click tests.
    let _ = draw_app(&mut term, &mut app, 5_000);
    let app_hit = find_hit(&app, &|h| {
        h.pane == crate::state::view::PaneId::CenterChat
            && matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(10), line_end: Some(20) } if raw_path == "/tmp/repo/src/app.rs")
    });
    let read_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(3), line_end: Some(9) } if raw_path == "/tmp/repo/src/lib.rs")
    });
    let edit_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, .. } if raw_path == "/tmp/repo/src/edit.rs")
    });

    // 3. Stationary left-click opens file; drag copies without opening (even dragged back to anchor).
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_100,
    );
    let up_open = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_110,
    );
    assert!(matches!(
        up_open.as_slice(),
        [HubCommand::OpenLink { target, is_remote: false, .. }] if target == &app_hit.target
    ));

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_200,
    );
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: app_hit.rect.x + 4,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_210,
    );
    let drag_back_up = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_220,
    );
    assert!(!drag_back_up.iter().any(|c| matches!(c, HubCommand::OpenLink { .. })));

    // 4. Single Read tool row opens on click; collapsible Edit tool row toggles inline diff on Down(Left).
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: read_hit.rect.x,
            row: read_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_300,
    );
    let read_open = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: read_hit.rect.x,
            row: read_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_310,
    );
    assert!(matches!(
        read_open.as_slice(),
        [HubCommand::OpenLink { target, .. }] if target == &read_hit.target
    ));

    let edit_down = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: edit_hit.rect.x,
            row: edit_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_320,
    );
    let edit_up = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: edit_hit.rect.x,
            row: edit_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_330,
    );
    assert!(edit_down.is_empty() && edit_up.is_empty());
    assert!(app.is_detail_open("tool:1:1:tc-edit", false));
    assert!(!edit_hit.can_open);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: edit_hit.rect.x,
            row: edit_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        5_010,
    );
    let edit_hover_screen = draw_app(&mut term, &mut app, 5_010);
    assert!(edit_hover_screen.contains("toggle · r-click copy"), "{edit_hover_screen}");

    // Re-query hitboxes after tc-edit expanded above g1.rs/app.rs.
    let app_hit = find_hit(&app, &|h| {
        h.pane == crate::state::view::PaneId::CenterChat
            && matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(10), line_end: Some(20) } if raw_path == "/tmp/repo/src/app.rs")
    });
    let url_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::Url(u) if u == "https://example.com")
    });
    let g1_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, .. } if raw_path == "/tmp/repo/src/g1.rs")
    });
    let btw_hit = find_hit(&app, &|h| {
        h.pane == crate::state::view::PaneId::BtwPane
            && matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, line_start: Some(7), .. } if raw_path == "/tmp/repo/src/side.rs")
    });

    // Toast occlusion suppresses hover pill & hovered_link.
    app.view.hit_map.toast_rects.push(app_hit.rect);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        5_020,
    );
    assert!(app.view.hovered_link.is_none());
    app.view.hit_map.toast_rects.clear();

    // Expanded group child row opens on stationary left-click.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: g1_hit.rect.x,
            row: g1_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_332,
    );
    let g1_open = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: g1_hit.rect.x,
            row: g1_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_336,
    );
    assert!(matches!(
        g1_open.as_slice(),
        [HubCommand::OpenLink { target, .. }] if target == &g1_hit.target
    ));

    // 5. /btw link click opens target.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: btw_hit.rect.x,
            row: btw_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_340,
    );
    let btw_open = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: btw_hit.rect.x,
            row: btw_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_350,
    );
    assert!(matches!(
        btw_open.as_slice(),
        [HubCommand::OpenLink { target, .. }] if target == &btw_hit.target
    ));

    // 6. Remote mode copies host path for files, still opens https:// URLs.
    app.view.is_remote = true;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_400,
    );
    let remote_file = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: app_hit.rect.x,
            row: app_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_410,
    );
    assert_eq!(remote_file, vec![HubCommand::CopyOsc52("src/app.rs:10-20".into())]);
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Remote session — copied host path")
    );

    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: url_hit.rect.x,
            row: url_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_420,
    );
    let remote_url = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: url_hit.rect.x,
            row: url_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_430,
    );
    assert!(matches!(
        remote_url.as_slice(),
        [HubCommand::OpenLink { target, is_remote: true, .. }] if target == &url_hit.target
    ));

    // 7. Used modal 'o' opens files locally, copies host path in remote mode, opens web URLs, ignores shell names.
    app.view.is_remote = false;
    app.modal = AppModal::Used {
        cursor_idx: 0,
        item_cursor_idx: 0,
    };
    let used_open = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE), 1_500);
    assert!(!app.modal.is_open());
    assert!(matches!(
        used_open.as_slice(),
        [HubCommand::OpenLink {
            target: crate::markdown::LinkTarget::File { raw_path, .. },
            is_remote: false,
            ..
        }] if raw_path == "/tmp/repo/src/unique.rs"
    ));

    app.view.is_remote = true;
    app.modal = AppModal::Used {
        cursor_idx: 0,
        item_cursor_idx: 0,
    };
    let used_remote = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE), 1_510);
    assert!(!app.modal.is_open());
    assert_eq!(used_remote, vec![HubCommand::CopyOsc52("src/unique.rs".into())]);
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Remote session — copied host path")
    );

    app.modal = AppModal::Used {
        cursor_idx: 5, // "web"
        item_cursor_idx: 0,
    };
    let used_web = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE), 1_520);
    assert!(matches!(
        used_web.as_slice(),
        [HubCommand::OpenLink {
            target: crate::markdown::LinkTarget::Url(u),
            is_remote: true,
            ..
        }] if u == "https://example.com/guide"
    ));

    app.view.is_remote = false;
    app.modal = AppModal::Used {
        cursor_idx: 4, // "shell"
        item_cursor_idx: 0,
    };
    let shell_screen = draw_app(&mut term, &mut app, 5_050);
    assert!(!shell_screen.contains("o open"));
    let used_shell = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE), 1_530);
    assert!(used_shell.is_empty());
    assert!(app.modal.is_open());
    app.modal = AppModal::None;

    // 8. Hover clears on scroll and stays cleared after redraw when link shifts away.
    {
        let det = app.replica.active_detail.as_mut().unwrap();
        for idx in 0..30 {
            det.messages.push(ChatMessage {
                id: format!("pad-{idx}"),
                role: MessageRole::Assistant,
                text: format!("filler line {idx}"),
                thought: None,
                tool_calls: Vec::new(),
                created_at_ms: 200 + idx,
                is_recovered: false,
                telemetry: None,
            });
        }
        det.messages.push(ChatMessage {
            id: "tail-link".into(),
            role: MessageRole::Assistant,
            text: "Tail [tail.rs](file:///tmp/repo/src/tail.rs#L1)".into(),
            thought: None,
            tool_calls: Vec::new(),
            created_at_ms: 300,
            is_recovered: false,
            telemetry: None,
        });
    }
    let _ = draw_app(&mut term, &mut app, 5_060);
    let tail_hit = find_hit(&app, &|h| {
        matches!(&h.target, crate::markdown::LinkTarget::File { raw_path, .. } if raw_path == "/tmp/repo/src/tail.rs")
    });
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: tail_hit.rect.x,
            row: tail_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        5_065,
    );
    assert!(app.view.hovered_link.is_some());
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: tail_hit.rect.x,
            row: tail_hit.rect.y,
            modifiers: KeyModifiers::NONE,
        },
        5_070,
    );
    assert!(app.view.hovered_link.is_none());
    let _ = draw_app(&mut term, &mut app, 5_075);
    assert!(app.view.hovered_link.is_none());
}

#[test]
fn web_mode_fetches_sorts_renders_pin_and_forwards_account() {
    use agy_protocol::session::WebChatImportEntry;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1]);

    // Alt+W enters web mode in navigation mode and emits FetchWebChats on local operator client.
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT), 100);
    assert_eq!(cmds, vec![HubCommand::FetchWebChats]);
    assert_eq!(app.view.switcher.query, "@");
    assert!(matches!(
        app.modal,
        AppModal::SessionSwitcher {
            search_mode: false,
            ..
        }
    ));

    // /gw chats also emits FetchWebChats.
    app.modal = AppModal::None;
    let slash_cmds = app.dispatch_slash_command(
        SlashCommand::Gw(crate::commands::GwCmdAction::Chats),
        120,
    );
    assert_eq!(slash_cmds, vec![HubCommand::FetchWebChats]);

    // Remote clients never emit FetchWebChats.
    app.view.is_remote = true;
    app.modal = AppModal::None;
    let remote_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT), 140);
    assert!(remote_cmds.is_empty());
    app.view.is_remote = false;

    // Older pinned chat sorts first; remaining rows sort newest updated_at_ms first.
    let now_ms = 1_700_010_000_000u64;
    app.replica.web_chats = vec![
        WebChatImportEntry {
            id: "c_old".into(),
            title: "Older Chat".into(),
            model_hint: None,
            updated_at_ms: now_ms - 86_400_000,
            is_pinned: false,
            account: Some(0),
        },
        WebChatImportEntry {
            id: "c_new".into(),
            title: "Newest Chat".into(),
            model_hint: None,
            updated_at_ms: now_ms - 3_600_000,
            is_pinned: false,
            account: Some(1),
        },
        WebChatImportEntry {
            id: "c_pin".into(),
            title: "Pinned Thread".into(),
            model_hint: None,
            updated_at_ms: now_ms - 172_800_000,
            is_pinned: true,
            account: Some(1),
        },
    ];
    app.open_switcher("@", now_ms);
    let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
    let ids: Vec<&str> = items
        .iter()
        .filter_map(|it| match it {
            crate::state::view::DisplaySwitcherItem::WebChat(w) => Some(w.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec!["c_pin", "c_new", "c_old"]);

    // Rendered modal shows pin badge, account tag, clean search prompt, and relative age.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(110, 24)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, now_ms);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let rendered: String = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("★"), "expected pin star in:\n{rendered}");
    assert!(rendered.contains("/u/1"), "expected /u/1 badge in:\n{rendered}");
    assert!(rendered.contains("3 chats"), "expected 3 chats count in:\n{rendered}");
    assert!(
        rendered.contains("Search: press / to filter"),
        "expected clean search prompt in:\n{rendered}"
    );

    // Navigation shortcuts work directly in web mode without leaving search_mode first.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), now_ms);
    assert_eq!(app.view.switcher.selected_idx, 1);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), now_ms);
    assert_eq!(app.view.switcher.selected_idx, 0);
    let reload_cmds =
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), now_ms);
    assert_eq!(
        reload_cmds,
        vec![HubCommand::AgyCommand(AgyCommandRequest::GwReload)]
    );

    // '/' enters search mode, Esc clears filter back to "@" without leaving web mode, second Esc closes.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), now_ms);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE), now_ms);
    assert_eq!(app.view.switcher.query, "@z");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), now_ms);
    assert_eq!(app.view.switcher.query, "@");
    assert!(matches!(
        app.modal,
        AppModal::SessionSwitcher {
            search_mode: false,
            ..
        }
    ));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), now_ms);
    assert_eq!(app.modal, AppModal::None);

    // Re-open and press Enter to emit OpenWebChatRequest with account: Some(1).
    app.open_switcher("@", now_ms);
    let open_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now_ms);
    assert!(matches!(
        open_cmds.as_slice(),
        [HubCommand::OpenWebChat(r)] if r.cid == "c_pin" && r.account == Some(1)
    ));
}

#[test]
fn compact_turn_rollup_opencode_spacing_white_metrics_housekeeping_and_model_pin() {
    let mut s1 = sample_session("s1", 1, "Rollup");
    s1.mode = agy_protocol::session::PermissionMode::Auto;
    s1.model_name = "Model B".into();
    let mut app = App::new("/tmp/repo".into());
    app.replica.sessions.insert(s1.id.clone(), s1.clone());
    app.view.switch_session_draft(Some(&s1.id));

    let hk1 = make_tool("h1", "mcp", "Used", "Using", "MCP Tool margin_intent", "completed");
    let hk2 = make_tool("h2", "other", "Updated", "Updating", "update_steps", "completed");
    let mut e1 = make_tool("e1", "edit", "Edited", "Editing", "/tmp/repo/src/lib.rs", "completed");
    e1.added = 12;
    e1.removed = 3;

    app.replica.active_detail = Some(SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1.clone(),
        messages: vec![
            ChatMessage {
                id: "u1".into(),
                role: MessageRole::User,
                text: "Ship rollup".into(),
                thought: None,
                created_at_ms: 100,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                text: "All set.".into(),
                thought: Some("Check pacing".into()),
                created_at_ms: 200,
                tool_calls: vec![hk1, hk2, e1],
                is_recovered: false,
                telemetry: Some(agy_protocol::session::TurnTelemetry {
                    duration_ms: Some(18_400),
                    output_tokens: Some(2_100),
                    model_name: Some("Model A".into()),
                }),
            },
        ],
        btw_tabs: Vec::new(),
        active_btw_tab: None,
        full_margin: MarginSummary::default(),
        has_older: false,
        total_messages: 2,
        compacted_through_msg_id: None,
        reverted_prompts: Vec::new(),
    });

    let (lines, buf) = render_chat_lines_with_buf(&mut app, 120, 28, 1_000);
    let screen = lines.join("\n");
    assert!(
        screen.contains("· 1 tool · 1 file +12 -3 ▸"),
        "housekeeping calls must be excluded:\n{screen}"
    );
    let reply_y = lines.iter().position(|l| l.contains("All set.")).unwrap();
    let footer_y = lines
        .iter()
        .position(|l| l.contains("▣ Model A · 18s · ↓ 2.1k tok"))
        .unwrap_or_else(|| panic!("expected pinned Model A footer with stats:\n{screen}"));
    assert_eq!(footer_y, reply_y + 2, "expected OpenCode blank line above footer:\n{screen}");
    let sep_center = lines[reply_y + 1].split('│').nth(1).unwrap_or("");
    assert!(
        sep_center.trim().is_empty(),
        "separator row in chat pane must be blank: {sep_center:?}\n{screen}"
    );
    assert!(!lines[footer_y].contains("Auto ·"), "mode prefix must be omitted");
    assert!(!lines[footer_y].contains("Model B"), "must keep historical turn model_name");

    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let fy = footer_y as u16;
    let time_x = find_cell_x(&buf, fy, "18s").unwrap();
    let tok_x = find_cell_x(&buf, fy, "↓ 2.1k tok").unwrap();
    let white = crate::theme::to_ratatui_color(theme.palette.text_primary);
    assert_eq!(buf[(time_x, fy)].fg, white);
    assert!(!buf[(time_x, fy)].modifier.contains(ratatui::style::Modifier::DIM));
    assert_eq!(buf[(tok_x, fy)].fg, white);
    assert!(!buf[(tok_x, fy)].modifier.contains(ratatui::style::Modifier::DIM));

    // Paused WaitingInput timer stays frozen at accumulated_work_ms.
    let s1_ref = app.replica.sessions.get_mut(&s1.id).unwrap();
    s1_ref.phase = SessionPhase::WaitingInput;
    s1_ref.accumulated_work_ms = 7_000;
    s1_ref.started_work_at_ms = None;
    let det = app.replica.active_detail.as_mut().unwrap();
    det.summary.phase = SessionPhase::WaitingInput;
    det.summary.accumulated_work_ms = 7_000;
    det.summary.started_work_at_ms = None;
    det.messages.push(ChatMessage {
        id: "u2".into(),
        role: MessageRole::User,
        text: "Wait check".into(),
        thought: None,
        created_at_ms: 2_000,
        tool_calls: Vec::new(),
        is_recovered: false,
        telemetry: None,
    });
    det.messages.push(ChatMessage {
        id: "a2".into(),
        role: MessageRole::Assistant,
        text: String::new(),
        thought: None,
        created_at_ms: 2_100,
        tool_calls: vec![make_tool(
            "h3",
            "mcp",
            "Used",
            "Using",
            "MCP Tool margin_intent",
            "running",
        )],
        is_recovered: false,
        telemetry: None,
    });
    let (wait_lines, _) = render_chat_lines_with_buf(&mut app, 120, 28, 99_000);
    let wait_screen = wait_lines.join("\n");
    assert!(wait_screen.contains("     7s"), "paused timer must hold at 7s:\n{wait_screen}");
    assert!(!wait_screen.contains("margin_intent"), "housekeeping running call must not show as activity:\n{wait_screen}");

    // Pressing Ctrl+O twice (expand -> compact) must not hide hoisted failed-tool stderr
    // when the user subsequently opens a turn rollup.
    let mut f1 = make_tool("f1", "run", "Ran", "Running", "cargo test", "failed");
    f1.error_preview = Some("boom stderr".into());
    let det = app.replica.active_detail.as_mut().unwrap();
    det.messages[1].tool_calls.push(f1);
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL), 99_100);
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL), 99_150);
    assert!(!app.view.details_expanded);
    assert!(!app.view.details_force_collapsed);
    app.view.details_overrides.insert("turn:1:a1".into(), true);
    let (reopen_lines, _) = render_chat_lines_with_buf(&mut app, 120, 32, 99_200);
    let reopen_screen = reopen_lines.join("\n");
    assert!(
        reopen_screen.contains("boom stderr"),
        "failed tool stderr must stay expanded inside clicked turn rollup:\n{reopen_screen}"
    );
}

#[test]
fn retire_archive_switcher_sidebar_and_trash_modal_behavior() {
    let s1 = sample_session("s1", 1, "Open Alpha");
    let mut s2 = sample_session("s2", 2, "Closed Beta");
    s2.lifecycle = LifecycleState::Archived {
        archived_at_ms: 500,
        parked_before_archive: false,
    };
    s2.bucket = None;
    let mut s3 = sample_session("s3", 3, "Done Board");
    s3.triage.disposition = Some(agy_protocol::triage::BoardDisposition::Done);

    let mut app = seed_app(vec![s1.clone(), s2.clone(), s3.clone()]);

    // Left Sidebar: 'a' and 'A' are no-ops (never archive).
    app.view.focus = FocusPane::LeftSessions;
    app.view.left_cursor_idx = 0;
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 1_000)
            .is_empty()
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT), 1_005)
            .is_empty()
    );

    // Board: 'a' still marks active (clears disposition/parked).
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s3.id.clone());
    let board_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 1_010);
    assert!(matches!(
        board_cmds.as_slice(),
        [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s3.id && req.disposition == Some(None)
    ));
    app.view.fullscreen_board = false;

    // Unified Switcher: closed s2 is immediately visible; 'a'/'A' are no-ops; 'x' on closed sets notice.
    app.open_switcher("", 1_020);
    assert!(
        app.view
            .switcher
            .visible_rows()
            .0
            .iter()
            .any(|r| r.session_id == s2.id.as_str())
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 1_025)
            .is_empty()
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT), 1_030)
            .is_empty()
    );
    while let Some(idx) = app
        .view
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s2.id.as_str())
        && app.view.switcher.selected_idx != idx
    {
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_035);
    }
    let close_closed = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 1_040);
    assert!(close_closed.is_empty());
    assert!(matches!(
        &app.modal,
        AppModal::SessionSwitcher { notice: Some(msg), .. }
            if msg == "Already closed — press d to move to trash."
    ));
    // Entering search clears the stuck notice so search input is visible.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1_042);
    assert!(matches!(
        &app.modal,
        AppModal::SessionSwitcher {
            search_mode: true,
            notice: None,
            ..
        }
    ));
    // Reopening closed s2 shields it from SSE kick until UnarchiveSession completes.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_044);
    let reopen_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_046);
    assert!(reopen_cmds.contains(&HubCommand::UnarchiveSession(s2.id.clone())));
    assert_eq!(app.view.pending_unarchive_id.as_ref(), Some(&s2.id));
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 5,
            payload: HubPayload::SessionUpsert { session: s2.clone() },
        },
        1_048,
    );
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));
    let mut s2_open = s2.clone();
    s2_open.lifecycle = LifecycleState::Active {
        slot_number: Some(2),
        parked: false,
    };
    let _ = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 6,
            payload: HubPayload::SessionUpsert { session: s2_open },
        },
        1_049,
    );
    assert_eq!(app.view.pending_unarchive_id, None);

    // ConfirmDelete modal copy references trash + 7 days.
    app.modal = AppModal::ConfirmDelete {
        targets: vec![(s1.id.clone(), s1.title.clone(), s1.rev)],
    };
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 2_000);
    })
    .unwrap();
    let del_txt = (0..24)
        .map(|y| buffer_row_text(&term, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(del_txt.contains("Move to Trash"));
    assert!(del_txt.contains("kept 7 days"));

    // /trash slash command fetches ListTrash.
    app.modal = AppModal::None;
    let trash_cmds = app.dispatch_slash_command(SlashCommand::Trash, 2_010);
    assert_eq!(
        trash_cmds,
        vec![HubCommand::AgyCommand(
            agy_protocol::wire::AgyCommandRequest::ListTrash
        )]
    );

    // TrashSessions modal key handling + 2-step EmptyTrash confirmation.
    let e1 = agy_protocol::wire::TrashedSessionEntry {
        session_id: SessionId::from("t1"),
        title: "First Trashed".into(),
        cwd: "/tmp/repo".into(),
        repo_group: "repo".into(),
        deleted_at_ms: 1_000,
        expires_at_ms: 1_000 + 7 * 24 * 60 * 60 * 1000,
        message_count: 2,
    };
    let e2 = agy_protocol::wire::TrashedSessionEntry {
        session_id: SessionId::from("t2"),
        title: "Second Trashed".into(),
        cwd: "/tmp/repo".into(),
        repo_group: "repo".into(),
        deleted_at_ms: 900,
        expires_at_ms: 900 + 7 * 24 * 60 * 60 * 1000,
        message_count: 4,
    };
    let reset_trash = |app: &mut App| {
        app.modal = AppModal::TrashSessions {
            entries: vec![e1.clone(), e2.clone()],
            cursor_idx: 0,
            confirm_empty: false,
        };
    };

    reset_trash(&mut app);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 2_018)
            .is_empty(),
        "Ctrl+D must not permanently delete in Trash modal"
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 2_019)
            .is_empty(),
        "Alt+D must not permanently delete in Trash modal"
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 2_020);
    let del_t2 = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), 2_025);
    assert_eq!(
        del_t2,
        vec![HubCommand::AgyCommand(
            agy_protocol::wire::AgyCommandRequest::DeleteTrash {
                session_id: "t2".into()
            }
        )]
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 2_030);
    let rest_t1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2_035);
    assert_eq!(
        rest_t1,
        vec![HubCommand::AgyCommand(
            agy_protocol::wire::AgyCommandRequest::RestoreTrash {
                session_id: "t1".into()
            }
        )]
    );
    assert!(!app.modal.is_open());

    reset_trash(&mut app);
    let rest_r = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 2_040);
    assert_eq!(
        rest_r,
        vec![HubCommand::AgyCommand(
            agy_protocol::wire::AgyCommandRequest::RestoreTrash {
                session_id: "t1".into()
            }
        )]
    );

    reset_trash(&mut app);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT), 2_050)
            .is_empty()
    );
    assert!(matches!(
        app.modal,
        AppModal::TrashSessions {
            confirm_empty: true,
            ..
        }
    ));
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 2_055);
    })
    .unwrap();
    let confirm_txt = (0..24)
        .map(|y| buffer_row_text(&term, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(confirm_txt.contains("Empty 2 trashed session(s) permanently?"));

    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 2_060)
            .is_empty()
    );
    assert!(matches!(
        app.modal,
        AppModal::TrashSessions {
            confirm_empty: false,
            ..
        }
    ));
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT), 2_065)
            .is_empty()
    );
    let empty_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 2_070);
    assert_eq!(
        empty_cmds,
        vec![HubCommand::AgyCommand(
            agy_protocol::wire::AgyCommandRequest::EmptyTrash
        )]
    );
    assert!(!app.modal.is_open());

    reset_trash(&mut app);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), 2_080);
    assert!(!app.modal.is_open());

    // trigger_newest_undo picks newest updated_at_ms even when bootstrapped newest-first [B, A].
    let undo_toast = |id: &str, tok: &str, ts: u64| agy_protocol::session::ToastRecord {
        id: id.into(),
        dedupe_key: None,
        session_id: None,
        severity: agy_protocol::session::ToastSeverity::Info,
        title: "Moved to trash".into(),
        body: id.into(),
        progress_pct: None,
        repeat_count: 1,
        created_at_ms: ts,
        updated_at_ms: ts,
        expires_at_ms: Some(ts + 8_000),
        actions: vec![agy_protocol::session::ToastAction {
            id: "undo".into(),
            label: "Undo".into(),
            undo_token: Some(tok.into()),
            dialog_request_id: None,
            hotkey_hint: None,
        }],
        resolved: false,
    };
    app.replica.active_toasts = vec![
        undo_toast("undo:b", "tok-b", 200),
        undo_toast("undo:a", "tok-a", 100),
    ];
    let newest = crate::reduce::action::trigger_newest_undo(&app);
    assert_eq!(newest.len(), 1);
    assert!(matches!(
        &newest[0],
        HubCommand::ReplyToastAction { toast_id, .. } if toast_id == "undo:b"
    ));
}

#[test]
fn leader_dot_exits_fullscreen_btw_and_command_palette_omits_lock() {
    let mut app = seed_app(vec![sample_session("s1", 1, "Main")]);
    app.view.show_right_dock = false;
    app.view.fullscreen_btw = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);

    let _ = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
        1_000,
    );
    assert!(!app.view.fullscreen_btw);
    assert!(!app.view.show_right_dock);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    app.open_switcher(">", 1_010);
    let items = crate::queries::sessions::build_switcher_items(&app.replica, &app.view);
    assert!(
        !items.iter().any(|item| matches!(
            item,
            crate::state::view::DisplaySwitcherItem::ActionCmd { id, label }
                if *id == "lock" || label.to_ascii_lowercase().contains("lock")
        )),
        "command palette must not expose removed model lock"
    );
}

#[test]
fn chat_composer_word_wraps_and_preserves_visual_selection() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    let mut app = seed_app(vec![sample_session("s1", 1, "Wrap")]);
    app.set_focus(FocusPane::CenterComposer);
    app.view.composer_editor.set_text("when I reach the end");
    app.view.composer_editor.enter_insert_mode();

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut hit_map = crate::state::view::UiHitMap::default();
    let area = Rect::new(0, 0, 23, 16); // inner_w = 21, wrap_w = 18
    let mut term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    term.draw(|frame| {
        let _ = crate::ui::chat_pane::render_center_chat(
            frame,
            area,
            &app.replica,
            &app.view,
            &app.modal,
            &th,
            1_000,
            false,
            true,
            &mut hit_map,
        );
    })
    .unwrap();

    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let row0_idx = rows
        .iter()
        .position(|r| r.starts_with(" › when I reach"))
        .expect("composer first line missing");
    assert_eq!(rows[row0_idx].trim_end(), " › when I reach the");
    assert_eq!(rows[row0_idx + 1].trim_end(), "   end");
    let cur = term.get_cursor_position().unwrap();
    assert_eq!((cur.x, cur.y), (6, row0_idx as u16 + 1));

    // VisualChar spanning across an absorbed break space keeps selected style on the space.
    let mut vis_ed = crate::widgets::word_edit::TextEditor::with_text("1234567890 abc");
    vis_ed.vim_mode = crate::widgets::word_edit::VimMode::VisualChar;
    vis_ed.visual_anchor = Some(8); // '9'
    vis_ed.cursor = 12; // 'b'
    let (vis_lines, vis_row, vis_col) = crate::ui::render_editor_lines_with_visual(
        &vis_ed,
        10,
        4,
        "› ",
        "  ",
        "Ask …",
        &th,
    );
    let plain0: String = vis_lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
    let plain1: String = vis_lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(plain0, "› 1234567890 ");
    assert_eq!(plain1, "  abc");
    assert_eq!((vis_row, vis_col), (1, 1));
    let last_span_row0 = vis_lines[0].spans.last().unwrap();
    assert_eq!(last_span_row0.content.as_ref(), " ");
    assert_eq!(last_span_row0.style, th.selected_style());

    // VisualChar spanning across a normal word-wrapped boundary keeps trailing space and next word selected.
    let mut vis_ed2 = crate::widgets::word_edit::TextEditor::with_text("when I reach the end");
    vis_ed2.vim_mode = crate::widgets::word_edit::VimMode::VisualChar;
    vis_ed2.visual_anchor = Some(13); // 't' in "the"
    vis_ed2.cursor = 18; // 'n' in "end"
    let (vis_lines2, vis_row2, vis_col2) = crate::ui::render_editor_lines_with_visual(
        &vis_ed2,
        18,
        4,
        "› ",
        "  ",
        "Ask …",
        &th,
    );
    let plain2_0: String = vis_lines2[0].spans.iter().map(|s| s.content.as_ref()).collect();
    let plain2_1: String = vis_lines2[1].spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(plain2_0, "› when I reach the ");
    assert_eq!(plain2_1, "  end");
    assert_eq!((vis_row2, vis_col2), (1, 1));
    assert!(vis_lines2[0].spans.iter().any(|s| s.content == "the " && s.style == th.selected_style()));
    assert!(vis_lines2[1].spans.iter().any(|s| s.content == "en" && s.style == th.selected_style()));
}

#[test]
fn blank_area_clicks_and_jitter_never_highlight_or_copy_across_panes() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let mut app = seed_app(vec![sample_session("s1", 1, "Short")]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            text: "short line".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    app.view.show_left_sidebar = true;
    app.view.show_right_dock = true;
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let reversed_cells = |term: &Terminal<TestBackend>, rect: ratatui::layout::Rect| {
        let buf = term.backend().buffer();
        let mut cells = Vec::new();
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                if buf[(x, y)].modifier.contains(Modifier::REVERSED) {
                    cells.push((x, y));
                }
            }
        }
        cells
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    let assert_blank_click_inert = |term: &mut Terminal<TestBackend>,
                                    app: &mut App,
                                    pane_idx: usize,
                                    label: &str| {
        render_once(term, app);
        let rect = app.view.hit_map.pane_rects[pane_idx];
        let doc_len = app.view.hit_map.pane_doc_lines[pane_idx].len();
        assert!(
            doc_len < usize::from(rect.height),
            "{label}: expected blank rows below doc_len={doc_len} in rect={rect:?}"
        );
        let blank_row = rect.y + (doc_len as u16) + 1;
        assert!(blank_row < rect.y + rect.height, "{label}: blank_row out of bounds");
        let blank_col = rect.x + 2;

        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::Down(MouseButton::Left), blank_col, blank_row),
            1_000,
        );
        render_once(term, app);
        assert!(
            reversed_cells(term, rect).is_empty(),
            "{label}: Down on blank row highlighted cells"
        );
        let up_cmds = app.handle_mouse_at(
            mouse(MouseEventKind::Up(MouseButton::Left), blank_col, blank_row),
            1_010,
        );
        assert!(
            up_cmds.is_empty(),
            "{label}: plain blank click emitted cmds: {up_cmds:?}"
        );
        assert!(app.view.copy_tooltip.is_none(), "{label}: unexpected copy_tooltip");

        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::Down(MouseButton::Left), blank_col, blank_row),
            1_020,
        );
        let _ = app.handle_mouse_at(
            mouse(MouseEventKind::Drag(MouseButton::Left), blank_col, blank_row),
            1_025,
        );
        render_once(term, app);
        assert!(
            reversed_cells(term, rect).is_empty(),
            "{label}: same-cell jitter on blank row highlighted cells"
        );
        let jitter_cmds = app.handle_mouse_at(
            mouse(MouseEventKind::Up(MouseButton::Left), blank_col, blank_row),
            1_030,
        );
        assert!(
            jitter_cmds.is_empty(),
            "{label}: same-cell blank jitter emitted cmds: {jitter_cmds:?}"
        );
        assert!(app.view.copy_tooltip.is_none(), "{label}: unexpected copy_tooltip");
    };

    assert_blank_click_inert(&mut term, &mut app, 0, "LeftSessions");
    assert_blank_click_inert(&mut term, &mut app, 1, "CenterChat");

    app.view.right_dock_mode = RightDockMode::Margin;
    assert_blank_click_inert(&mut term, &mut app, 2, "RightMargin");

    app.view.right_dock_mode = RightDockMode::History;
    assert_blank_click_inert(&mut term, &mut app, 2, "History");

    app.view.right_dock_mode = RightDockMode::Btw;
    assert_blank_click_inert(&mut term, &mut app, 2, "Btw");
}

#[test]
fn whitespace_only_and_blank_separator_drags_never_highlight_or_copy() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let mut app = seed_app(vec![sample_session("s1", 1, "Whitespace")]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![
            ChatMessage {
                id: "u1".into(),
                role: MessageRole::User,
                text: "hi".into(),
                thought: None,
                created_at_ms: 100,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                text: "ok".into(),
                thought: None,
                created_at_ms: 101,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
        ];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let reversed_cells = |term: &Terminal<TestBackend>, rect: ratatui::layout::Rect| {
        let buf = term.backend().buffer();
        let mut cells = Vec::new();
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                if buf[(x, y)].modifier.contains(Modifier::REVERSED) {
                    cells.push((x, y));
                }
            }
        }
        cells
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    let doc_lines = app.view.hit_map.pane_doc_lines[1].clone();
    assert!(doc_lines.len() + 2 < usize::from(center.height));

    // 1. Drag entirely in blank rows >= doc_len.
    let below_y = center.y + (doc_lines.len() as u16);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, below_y),
        1_000,
    );
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            center.x + 12,
            below_y + 1,
        ),
        1_005,
    );
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let below_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), center.x + 12, below_y + 1),
        1_010,
    );
    assert!(below_cmds.is_empty(), "blank drag copied: {below_cmds:?}");

    // 2. Drag horizontally in trailing blank space right of short text.
    let ok_rel_y = doc_lines
        .iter()
        .position(|l| l.contains("ok"))
        .expect("row with 'ok'");
    let ok_y = center.y + ok_rel_y as u16;
    let right_col = center.x + (doc_lines[ok_rel_y].len() as u16) + 5;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), right_col, ok_y),
        1_020,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), right_col + 10, ok_y),
        1_025,
    );
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let trail_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), right_col + 10, ok_y),
        1_030,
    );
    assert!(trail_cmds.is_empty(), "trailing space drag copied: {trail_cmds:?}");

    // 3. Drag across blank separator row between user and assistant messages.
    let blank_rel_y = doc_lines
        .iter()
        .position(|l| l.trim().is_empty())
        .expect("blank separator row");
    let blank_y = center.y + blank_rel_y as u16;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), center.x + 2, blank_y),
        1_040,
    );
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            center.x + 12,
            blank_y,
        ),
        1_045,
    );
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let sep_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), center.x + 12, blank_y),
        1_050,
    );
    assert!(sep_cmds.is_empty(), "blank separator drag copied: {sep_cmds:?}");

    // 4. Multi-row drag starting in trailing blank space on last content row down past doc_len.
    let last_rel_y = doc_lines.len() - 1;
    let last_y = center.y + last_rel_y as u16;
    let last_right_col = center.x + (doc_lines[last_rel_y].len() as u16) + 5;
    assert!(last_right_col + 4 < center.x + center.width);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), last_right_col, last_y),
        1_060,
    );
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            last_right_col + 4,
            below_y,
        ),
        1_065,
    );
    render_once(&mut term, &mut app);
    assert!(reversed_cells(&term, center).is_empty());
    let trail_multi_cmds = app.handle_mouse_at(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            last_right_col + 4,
            below_y,
        ),
        1_070,
    );
    assert!(
        trail_multi_cmds.is_empty(),
        "trailing-to-below blank drag copied: {trail_multi_cmds:?}"
    );
}

#[test]
fn pane_shrink_and_boundary_edge_jitter_never_copy() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut app = seed_app(vec![sample_session("s1", 1, "Shrink")]);
    let body = (1..=35)
        .map(|i| format!("Line {i:02}: content payload"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: body,
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 1. Composer growth shrinking CenterChat cancels un-moved drag anchored on old bottom row.
    app.view.scroll_offset_from_bottom = 2;
    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    let bottom_row = center.y + center.height - 1;
    let col = center.x + 4;
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), col, bottom_row),
        1_000,
    );
    app.view.composer_editor.set_text("line1\nline2\nline3");
    render_once(&mut term, &mut app);
    assert!(app.view.hit_map.pane_rects[1].height < center.height);
    assert!(!app.view.drag_selection.active);
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), col, bottom_row),
        1_010,
    );
    let shrink_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), col, bottom_row),
        1_020,
    );
    assert!(shrink_cmds.is_empty(), "pane shrink click copied: {shrink_cmds:?}");

    // 2. Edge jitter below bottom row at scroll_offset_from_bottom=0 across SSE append never copies.
    app.view.composer_editor.set_text("");
    app.view.scroll_offset_from_bottom = 0;
    render_once(&mut term, &mut app);
    let center2 = app.view.hit_map.pane_rects[1];
    let bottom2 = center2.y + center2.height - 1;
    let vis_before = app.view.hit_map.pane_visible_start[1];
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), col, bottom2),
        1_030,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), col, bottom2 + 1),
        1_035,
    );
    assert!(!app.view.drag_selection.has_dragged);
    app.replica.active_detail.as_mut().unwrap().messages[0]
        .text
        .push_str("\nAppended line 1\nAppended line 2");
    render_once(&mut term, &mut app);
    assert!(app.view.hit_map.pane_visible_start[1] > vis_before);
    let edge_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), col, bottom2 + 1),
        1_040,
    );
    assert!(edge_cmds.is_empty(), "no-op edge jitter copied: {edge_cmds:?}");
}

#[test]
fn stationary_click_and_jitter_survive_sse_scroll_shift() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut app = seed_app(vec![sample_session("s1", 1, "Stream")]);
    app.replica.active_detail.as_mut().unwrap().summary.cwd = "/tmp/repo".into();
    let initial = (1..=35)
        .map(|i| format!("Line {i:02}: stream content"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: format!("{initial}\nSee [app.rs](file:///tmp/repo/src/app.rs#L10)"),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    let start_before = app.view.hit_map.pane_visible_start[1];
    assert!(start_before > 0, "expected scrolled transcript");

    // 1. Bare Down -> Up across SSE line append shifting pane_visible_start does not copy.
    let col = center.x + 4;
    let row = center.y + 3;
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_000);
    app.replica.active_detail.as_mut().unwrap().messages[0]
        .text
        .push_str("\nNew streamed line 1\nNew streamed line 2");
    render_once(&mut term, &mut app);
    assert!(app.view.hit_map.pane_visible_start[1] > start_before);
    let bare_cmds =
        app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col, row), 1_020);
    assert!(bare_cmds.is_empty(), "bare click across SSE shift copied: {bare_cmds:?}");

    // 2. Down -> same-cell Drag jitter -> Up across SSE line append does not copy.
    let start_mid = app.view.hit_map.pane_visible_start[1];
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Down(MouseButton::Left), col, row), 1_030);
    app.replica.active_detail.as_mut().unwrap().messages[0]
        .text
        .push_str("\nNew streamed line 3\nNew streamed line 4");
    render_once(&mut term, &mut app);
    assert!(app.view.hit_map.pane_visible_start[1] > start_mid);
    let _ = app.handle_mouse_at(mouse(MouseEventKind::Drag(MouseButton::Left), col, row), 1_040);
    let jitter_cmds =
        app.handle_mouse_at(mouse(MouseEventKind::Up(MouseButton::Left), col, row), 1_050);
    assert!(
        jitter_cmds.is_empty(),
        "same-cell jitter across SSE shift copied: {jitter_cmds:?}"
    );

    // 3. Clicking a link across an SSE shift still opens the link instead of copying.
    let link_hit = app
        .view
        .hit_map
        .link_hitboxes
        .iter()
        .find(|h| h.pane == crate::state::view::PaneId::CenterChat)
        .cloned()
        .expect("expected chat link hitbox");
    let _ = app.handle_mouse_at(
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            link_hit.rect.x,
            link_hit.rect.y,
        ),
        1_060,
    );
    app.replica.active_detail.as_mut().unwrap().messages[0]
        .text
        .push_str("\nNew streamed line 5");
    render_once(&mut term, &mut app);
    let link_cmds = app.handle_mouse_at(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            link_hit.rect.x,
            link_hit.rect.y,
        ),
        1_070,
    );
    assert!(
        matches!(link_cmds.as_slice(), [HubCommand::OpenLink { .. }]),
        "expected OpenLink across SSE shift, got {link_cmds:?}"
    );
}

#[test]
fn drag_crossing_doc_end_highlights_only_content_and_copies_last_line() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let mut app = seed_app(vec![sample_session("s1", 1, "DocEnd")]);
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages = vec![ChatMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: "alpha line\nomega line".into(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }];
    }
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let render_once = |term: &mut Terminal<TestBackend>, app: &mut App| {
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &th,
                1_000,
            ));
        })
        .unwrap();
        app.apply_frame_output(out.unwrap());
    };
    let reversed_rows = |term: &Terminal<TestBackend>, rect: ratatui::layout::Rect| {
        let buf = term.backend().buffer();
        let mut rows = Vec::new();
        for y in rect.y..rect.y.saturating_add(rect.height) {
            if (rect.x..rect.x.saturating_add(rect.width))
                .any(|x| buf[(x, y)].modifier.contains(Modifier::REVERSED))
            {
                rows.push(y);
            }
        }
        rows
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    render_once(&mut term, &mut app);
    let center = app.view.hit_map.pane_rects[1];
    let doc_lines = app.view.hit_map.pane_doc_lines[1].clone();
    let doc_len = doc_lines.len();
    assert!(doc_len + 3 < usize::from(center.height));
    let alpha_rel = doc_lines
        .iter()
        .position(|l| l.contains("alpha line"))
        .expect("alpha row");
    let start_col = center.x + doc_lines[alpha_rel].find("alpha").expect("alpha col") as u16;
    let start_row = center.y + alpha_rel as u16;
    let below_row = center.y + doc_len as u16 + 2;

    // 1. Drag from text down into blank rows >= doc_len.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), start_col, start_row),
        1_000,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), start_col + 5, below_row),
        1_010,
    );
    render_once(&mut term, &mut app);
    let max_content_y = center.y + doc_len as u16 - 1;
    let rev = reversed_rows(&term, center);
    assert!(!rev.is_empty());
    assert!(
        rev.iter().all(|&y| y <= max_content_y),
        "highlighted rows past doc_len ({max_content_y}): {rev:?}"
    );
    let down_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), start_col + 5, below_row),
        1_020,
    );
    match down_cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => {
            assert!(
                txt.contains("alpha line") && txt.contains("omega line"),
                "expected through last text line, got {txt:?}"
            );
        }
        other => panic!("expected CopyOsc52, got {other:?}"),
    }

    // 2. Drag from blank rows >= doc_len upward into text.
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Down(MouseButton::Left), start_col + 5, below_row),
        1_030,
    );
    let _ = app.handle_mouse_at(
        mouse(MouseEventKind::Drag(MouseButton::Left), start_col, start_row),
        1_040,
    );
    render_once(&mut term, &mut app);
    let rev_up = reversed_rows(&term, center);
    assert!(!rev_up.is_empty());
    assert!(
        rev_up.iter().all(|&y| y <= max_content_y),
        "reverse drag highlighted rows past doc_len ({max_content_y}): {rev_up:?}"
    );
    let up_cmds = app.handle_mouse_at(
        mouse(MouseEventKind::Up(MouseButton::Left), start_col, start_row),
        1_050,
    );
    match up_cmds.as_slice() {
        [HubCommand::CopyOsc52(txt)] => {
            assert!(
                txt.contains("alpha line") && txt.contains("omega line"),
                "expected upward drag through last text line, got {txt:?}"
            );
        }
        other => panic!("expected CopyOsc52 on upward drag, got {other:?}"),
    }
}

#[test]
fn btw_tab_resolution_scopes_to_viewed_session_falls_back_and_restores_failed_prompt() {
    let s1 = sample_session("s1", 1, "One");
    let s2 = sample_session("s2", 2, "Two");
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    // active_detail belongs to s1 with active tab "btw-3".
    app.replica.begin_hydration(s1.id.clone());
    let _ = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 2,
            summary: s1.clone(),
            messages: Vec::new(),
            btw_tabs: vec![BtwTab {
                id: "btw-3".into(),
                index: 3,
                model_name: "M1".into(),
                messages: Vec::new(),
                working: true,
                queued_prompts: Vec::new(),
                conversation_id: None,
            }],
            active_btw_tab: Some("btw-3".into()),
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        100,
    );

    // Switch viewed session to s2 before hydration: must NOT leak s1's "btw-3".
    assert_eq!(
        app.replica.active_detail.as_ref().map(|d| d.summary.id.as_str()),
        Some(s1.id.as_str())
    );
    let _ = app.select_viewed_session(&s2.id, 110);
    assert_eq!(app.resolved_active_btw_tab_id(&s2.id), None);

    app.set_focus(FocusPane::RightDock);
    app.view.right_dock_mode = RightDockMode::Btw;
    app.view.btw_editor.set_text("hello s2");
    let pre_hydrate_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 120);
    assert!(matches!(
        pre_hydrate_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, text, .. },
        }] if session_id == &s2.id && tab_id == "btw-1" && text == "hello s2"
    ));

    app.set_focus(FocusPane::CenterComposer);
    app.view.composer_editor.set_text("/btw slash s2");
    let slash_pre = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 125);
    assert!(matches!(
        slash_pre.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, text, .. },
        }] if session_id == &s2.id && tab_id == "btw-1" && text == "slash s2"
    ));

    // Hydrate s2 with only "btw-2" and stale active_btw_tab "btw-1".
    let _ = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 3,
            summary: s2.clone(),
            messages: Vec::new(),
            btw_tabs: vec![BtwTab {
                id: "btw-2".into(),
                index: 2,
                model_name: "M1".into(),
                messages: Vec::new(),
                working: true,
                queued_prompts: Vec::new(),
                conversation_id: None,
            }],
            active_btw_tab: Some("btw-1".into()),
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        130,
    );
    assert_eq!(app.resolved_active_btw_tab_id(&s2.id).as_deref(), Some("btw-2"));

    // Enter, /btw, and Ctrl+C all resolve to fallback "btw-2".
    app.set_focus(FocusPane::RightDock);
    app.view.right_dock_mode = RightDockMode::Btw;
    app.view.btw_editor.set_text("msg");
    let enter_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 140);
    assert!(matches!(
        enter_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, .. },
        }] if session_id == &s2.id && tab_id == "btw-2"
    ));
    let abort_cmds = crate::reduce::action::cancel_active_task(&mut app);
    assert!(matches!(
        abort_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::AbortTab { tab_id },
        }] if session_id == &s2.id && tab_id == "btw-2"
    ));
    app.set_focus(FocusPane::CenterComposer);
    app.view.composer_editor.set_text("/btw q");
    let slash_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 145);
    assert!(matches!(
        slash_cmds.as_slice(),
        [HubCommand::BtwAction {
            session_id,
            req: BtwActionRequest::Prompt { tab_id, .. },
        }] if session_id == &s2.id && tab_id == "btw-2"
    ));

    // Hydrate s2 with zero tabs: Ctrl+W exits /btw cleanly, Ctrl+P sets banner without 404 command.
    app.replica.begin_hydration(s2.id.clone());
    let _ = app.apply_session_detail(
        SessionDetailEnvelope {
            hub_epoch: 1,
            snapshot_seq: 4,
            summary: s2.clone(),
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            full_margin: MarginSummary::default(),
            has_older: false,
            total_messages: 0,
            reverted_prompts: Vec::new(),
            compacted_through_msg_id: None,
        },
        150,
    );
    app.set_focus(FocusPane::RightDock);
    app.view.right_dock_mode = RightDockMode::Btw;
    let prom_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL), 155);
    assert!(prom_cmds.is_empty());
    assert_eq!(app.view.status_banner.as_deref(), Some("No /btw tab to promote."));
    let close_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), 160);
    assert!(close_cmds.is_empty());
    assert_eq!(app.view.right_dock_mode, RightDockMode::Margin);
    assert_eq!(app.view.focus, FocusPane::CenterComposer);

    // restore_failed_btw_prompt prepends above newer typed text (with undo) and restores inactive drafts.
    app.view.btw_editor.set_text("typed next");
    app.restore_failed_btw_prompt(&s2.id, "failed first".into());
    assert_eq!(app.view.btw_editor.text, "failed first\ntyped next");
    assert_eq!(app.view.btw_editor.cursor, "failed first".len());
    app.view.btw_editor.undo();
    assert_eq!(app.view.btw_editor.text, "typed next");

    app.restore_failed_btw_prompt(&s1.id, "other session failed".into());
    assert_eq!(
        app.view.btw_drafts.get(&s1.id).map(|(t, _)| t.as_str()),
        Some("other session failed")
    );
}

#[test]
fn queue_up_leader_slash_btw_merge_and_preview_chips() {
    use agy_protocol::session::AttachmentPayload;
    use agy_protocol::wire::{BtwActionResponse, QueueActionRequest, QueueActionResponse};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut s1 = sample_session("s1", 1, "Main");
    s1.phase = SessionPhase::Working;
    s1.queued_prompts = vec!["first task".into(), "second task\nline two".into()];
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.active_detail = Some(agy_protocol::session::SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 1,
        summary: s1.clone(),
        messages: Vec::new(),
        total_messages: 0,
        has_older: false,
        full_margin: agy_protocol::session::MarginSummary::default(),
        btw_tabs: vec![agy_protocol::session::BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: "Neon".into(),
            messages: Vec::new(),
            working: true,
            queued_prompts: vec!["btw queued item".into()],
            conversation_id: None,
        }],
        active_btw_tab: Some("btw-1".into()),
        reverted_prompts: Vec::new(),
        compacted_through_msg_id: None,
    });

    // Empty composer + Insert mode Up pops queued prompt.
    app.view.composer_editor.enter_insert_mode();
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_000);
    assert_eq!(
        cmds,
        vec![HubCommand::QueueAction {
            session_id: s1.id.clone(),
            req: QueueActionRequest::PopLast,
        }]
    );

    // Vim Normal mode Up does NOT pop.
    app.view.composer_editor.enter_normal_mode();
    let cmds_norm = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_010);
    assert!(cmds_norm.is_empty());

    // Non-empty composer Up does NOT pop.
    app.view.composer_editor.enter_insert_mode();
    app.view.composer_editor.set_text("draft text");
    let cmds_draft = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_020);
    assert!(cmds_draft.is_empty());

    // history_idx.is_some() Up does NOT pop even if text happens to be empty.
    app.view.composer_editor.set_text("");
    app.view.composer_editor.history_idx = Some(0);
    let cmds_hist = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_030);
    assert!(cmds_hist.is_empty());
    app.view.composer_editor.history_idx = None;

    // Applying QueueActionResponse merges non-empty draft + attachments and preserves undo.
    let existing_att = AttachmentPayload {
        mime_type: "image/png".into(),
        filename: "draft.png".into(),
        base64_data: "BBBB".into(),
    };
    let popped_att = AttachmentPayload {
        mime_type: "image/png".into(),
        filename: "queued.png".into(),
        base64_data: "AAAA".into(),
    };
    app.view.composer_editor.set_text("my draft");
    app.view.queued_attachments = vec![existing_att.clone()];
    let mut updated = s1.clone();
    updated.queued_prompts = vec!["first task".into()];
    app.apply_queue_action_response(
        &s1.id,
        QueueActionResponse {
            session: updated,
            popped_text: Some("popped text".into()),
            popped_attachments: vec![popped_att.clone()],
            dropped_count: 1,
            banner: "Popped queued prompt to composer".into(),
        },
    );
    assert_eq!(
        app.view.composer_editor.text,
        "[Image 2] popped text\n[Image 1] my draft"
    );
    assert_eq!(
        app.view.composer_editor.cursor,
        "[Image 2] popped text".len()
    );
    assert_eq!(app.view.queued_attachments.len(), 2);
    assert_eq!(app.view.queued_attachments[0].filename, "queued.png");
    assert_eq!(app.view.queued_attachments[1].filename, "draft.png");
    assert!(app.view.composer_editor.undo());
    assert_eq!(app.view.composer_editor.text, "my draft");

    // Ctrl+C clears both text and restored attachments before escalating to CancelTurn.
    app.view.composer_editor.set_text("popped text");
    let c1 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_040);
    assert!(c1.is_empty());
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());
    let c2 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_050);
    assert_eq!(c2, vec![HubCommand::CancelTurn(s1.id.clone())]);

    // Leader e / E emit QueueAction PopLast / DropLast on ACP session.
    app.replica.sessions.get_mut(&s1.id).unwrap().queued_prompts =
        vec!["first task".into(), "second task\nline two".into()];
    let le = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        1_060,
    );
    assert_eq!(
        le,
        vec![HubCommand::QueueAction {
            session_id: s1.id.clone(),
            req: QueueActionRequest::PopLast,
        }]
    );
    let l_drop = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT),
        1_070,
    );
    assert_eq!(
        l_drop,
        vec![HubCommand::QueueAction {
            session_id: s1.id.clone(),
            req: QueueActionRequest::DropLast,
        }]
    );

    // /queue commands dispatch expected QueueAction variants.
    for (raw, expected) in [
        ("/queue", QueueActionRequest::PopLast),
        ("/queue edit", QueueActionRequest::PopLast),
        ("/queue drop", QueueActionRequest::DropLast),
        ("/queue clear", QueueActionRequest::ClearAll),
    ] {
        app.view.composer_editor.set_text(raw);
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_080);
        assert_eq!(
            cmds,
            vec![HubCommand::QueueAction {
                session_id: s1.id.clone(),
                req: expected,
            }],
            "{raw} mismatch"
        );
    }

    // Leader e on Gemini Web session still dispatches Gw(Save).
    let mut gw = sample_session("gw1", 2, "Web");
    gw.provider = agy_protocol::session::ProviderKind::GeminiWebTasks;
    app.replica.sessions.insert(gw.id.clone(), gw.clone());
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(gw.id.clone());
    let gw_e = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        1_090,
    );
    assert_eq!(
        gw_e,
        vec![HubCommand::AgyCommand(agy_protocol::wire::AgyCommandRequest::GwSave)]
    );

    // Switch back to s1 and verify /btw Up, merge, Ctrl+C, and Leader e/E.
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);
    app.view.btw_editor.enter_insert_mode();
    let btw_up = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_100);
    assert_eq!(
        btw_up,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::PopQueued {
                tab_id: "btw-1".into(),
            },
        }]
    );
    app.view.btw_editor.set_text("side draft");
    app.apply_btw_action_response(
        &s1.id,
        BtwActionResponse {
            tabs: vec![agy_protocol::session::BtwTab {
                id: "btw-1".into(),
                index: 1,
                model_name: "Neon".into(),
                messages: Vec::new(),
                working: true,
                queued_prompts: vec!["btw preview check".into()],
                conversation_id: None,
            }],
            active_tab: Some("btw-1".into()),
            promoted_session: None,
            summary_text: None,
            popped_text: Some("btw popped".into()),
            banner: Some("Popped queued /btw prompt".into()),
        },
    );
    assert_eq!(app.view.btw_editor.text, "btw popped\nside draft");
    let btw_cc = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 1_110);
    assert!(btw_cc.is_empty());
    assert!(app.view.btw_editor.is_empty());
    assert_eq!(app.view.focus, FocusPane::RightDock);
    let btw_le = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        1_120,
    );
    assert_eq!(
        btw_le,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::PopQueued {
                tab_id: "btw-1".into(),
            },
        }]
    );

    // Render checks: chat queued preview chip, /btw queued preview chip, and 100x30 Leader modal.
    app.view.status_banner = None;
    app.set_focus(FocusPane::CenterComposer);
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &AppModal::None, &theme, 1_200);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(screen.contains("[2 queued]"), "missing chat [2 queued] chip");
    assert!(screen.contains("second task line two"), "missing chat queued preview");
    assert!(screen.contains("↑ edit"), "missing chat ↑ edit hint");
    assert!(screen.contains("btw preview check"), "missing /btw queued preview");

    let mut narrow_term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let leader_modal = AppModal::Leader { group_filter: None };
    narrow_term
        .draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &leader_modal, &theme, 1_210);
        })
        .unwrap();
    let nbuf = narrow_term.backend().buffer();
    let nscreen: String = (0..nbuf.area.height)
        .flat_map(|y| (0..nbuf.area.width).map(move |x| nbuf[(x, y)].symbol()))
        .collect();
    assert!(nscreen.contains("Stop task"), "Leader missing Stop task");
    assert!(nscreen.contains("Edit queued"), "Leader missing Edit queued");
    assert!(nscreen.contains("Drop queued"), "Leader missing Drop queued");
    assert!(nscreen.contains("View media"), "Leader clipped View media at 100x30");
}

#[test]
fn toast_inbox_jk_navigates_permission_actions_and_leader_ad_not_hijacked() {
    use agy_protocol::session::{ToastAction, ToastRecord, ToastSeverity};
    use agy_protocol::wire::ActionReplyRequest;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1.clone()]);
    app.replica.pending_dialogs.push(DialogRequest {
        request_id: "dlg-perm".into(),
        toast_id: "toast-perm".into(),
        session_id: s1.id.to_string(),
        title: "Tool permission required".into(),
        prompt: "Run rm?".into(),
        options: vec!["Allow".into(), "Deny".into()],
        created_at_ms: 100,
    });
    app.replica.toast_inbox.push(ToastRecord {
        id: "toast-perm".into(),
        dedupe_key: Some("dialog:dlg-perm".into()),
        session_id: Some(s1.id.to_string()),
        severity: ToastSeverity::ActionRequired,
        title: "Tool permission required".into(),
        body: "Run rm?".into(),
        progress_pct: None,
        repeat_count: 1,
        created_at_ms: 100,
        updated_at_ms: 100,
        expires_at_ms: None,
        actions: vec![
            ToastAction {
                id: "opt_0".into(),
                label: "Allow".into(),
                hotkey_hint: None,
                dialog_request_id: Some("dlg-perm".into()),
                undo_token: None,
            },
            ToastAction {
                id: "opt_1".into(),
                label: "Deny".into(),
                hotkey_hint: None,
                dialog_request_id: Some("dlg-perm".into()),
                undo_token: None,
            },
        ],
        resolved: false,
    });

    // Open Toast Inbox via Alt+I -> starts at (0, 0).
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), 1_000);
    assert!(matches!(
        app.modal,
        AppModal::ToastInbox {
            selected_idx: 0,
            action_idx: 0
        }
    ));

    // Render check shows both Allow and Deny plus j/k hint.
    let theme = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_005);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(screen.contains("Allow"), "inbox missing Allow: {screen}");
    assert!(screen.contains("Deny"), "inbox missing Deny: {screen}");
    assert!(
        screen.contains("j/k move · Enter run action · Esc close"),
        "inbox missing j/k footer: {screen}"
    );

    // Enter triggers opt_0 (Allow) and auto-closes Toast Inbox.
    let c0 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_010);
    assert_eq!(
        c0,
        vec![HubCommand::ReplyToastAction {
            toast_id: "toast-perm".into(),
            req: ActionReplyRequest {
                action_id: "opt_0".into(),
                undo_token: None,
            },
        }]
    );
    assert_eq!(app.modal, AppModal::None);

    // Reopen, j moves to Deny (action_idx: 1), Enter triggers opt_1 and closes modal.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), 1_012);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_015);
    let c1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_020);
    assert_eq!(
        c1,
        vec![HubCommand::ReplyToastAction {
            toast_id: "toast-perm".into(),
            req: ActionReplyRequest {
                action_id: "opt_1".into(),
                undo_token: None,
            },
        }]
    );
    assert_eq!(app.modal, AppModal::None);

    // Reopen, j -> k -> l -> h moves between actions.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), 1_022);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_023);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 1_025);
    assert!(matches!(
        app.modal,
        AppModal::ToastInbox {
            selected_idx: 0,
            action_idx: 0
        }
    ));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_030);
    assert!(matches!(
        app.modal,
        AppModal::ToastInbox {
            selected_idx: 0,
            action_idx: 1
        }
    ));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE), 1_035);
    assert!(matches!(
        app.modal,
        AppModal::ToastInbox {
            selected_idx: 0,
            action_idx: 0
        }
    ));

    // Close inbox; Leader a attaches and Leader d opens ConfirmDelete despite pending_dialogs.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_040);
    assert_eq!(app.modal, AppModal::None);
    let la = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        1_045,
    );
    assert!(la.is_empty());
    assert_eq!(app.view.composer_editor.text, "/attach ");
    let ld = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        1_050,
    );
    assert!(ld.is_empty());
    assert!(matches!(app.modal, AppModal::ConfirmDelete { .. }));
}

#[test]
fn atomic_attachment_tokens_summary_bar_undo_submit_slash_and_view_delete() {
    let s1 = sample_session("s1", 1, "Main");
    let s2 = sample_session("s2", 2, "Other");
    let mut app = seed_app(vec![s1.clone(), s2.clone()]);

    let img = |name: &str, data: &str| AttachmentPayload {
        filename: name.into(),
        mime_type: "image/png".into(),
        base64_data: data.into(),
    };
    let pdf = |name: &str, data: &str| AttachmentPayload {
        filename: name.into(),
        mime_type: "application/pdf".into(),
        base64_data: data.into(),
    };

    // 1. Insert 2 attachments via paste queueing; verify inline tokens + rendered summary chip.
    crate::input::paste::queue_media_attachments(
        &mut app,
        vec![img("shot.png", "AAAA"), pdf("spec.pdf", "BBBB")],
    );
    assert_eq!(app.view.composer_editor.text, "[Image 1] [PDF 2]");
    assert_eq!(app.view.queued_attachments.len(), 2);
    assert_eq!(
        app.view.composer_editor.cursor,
        app.view.composer_editor.text.len()
    );

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| buf[(x, y)].symbol()))
        .collect();
    assert!(screen.contains("[Image 1] [PDF 2]"), "expected inline tokens");
    assert!(
        screen.contains("[2 attached · 1: shot.png, 2: spec.pdf]"),
        "expected filename summary bar, got:\n{screen}"
    );

    // 2. Single Backspace immediately after paste deletes the entire [PDF 2] token and syncs summary.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE), 1_010);
    assert_eq!(app.view.composer_editor.text, "[Image 1] ");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.queued_attachments[0].filename, "shot.png");

    // 3. Undo via Vim Normal 'u' restores [PDF 2] and its payload; Ctrl+R re-deletes it.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_020);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 1_030);
    assert_eq!(app.view.composer_editor.text, "[Image 1] [PDF 2]");
    assert_eq!(app.view.queued_attachments.len(), 2);
    let _ = app.handle_key(
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        1_040,
    );
    assert_eq!(app.view.composer_editor.text, "[Image 1] ");
    assert_eq!(app.view.queued_attachments.len(), 1);

    // Restore [PDF 2] and delete #1; verify #2 keeps label #2 and 4-item cap counts active only.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 1_050);
    assert_eq!(app.view.queued_attachments.len(), 2);
    let _ = app.view.remove_active_attachment_at(0);
    assert_eq!(app.view.composer_editor.text, "[PDF 2]");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.queued_attachments[0].filename, "spec.pdf");
    crate::input::paste::queue_media_attachments(
        &mut app,
        vec![
            img("a.png", "1"),
            img("b.png", "2"),
            img("c.png", "3"),
        ],
    );
    assert_eq!(app.view.queued_attachments.len(), 4);
    assert_eq!(app.view.composer_editor.text, "[PDF 2] [Image 3] [Image 4] [Image 5]");
    crate::input::paste::queue_media_attachments(&mut app, vec![img("extra.png", "4")]);
    assert_eq!(app.view.queued_attachments.len(), 4);
    assert_eq!(
        app.view.status_banner.as_deref(),
        Some("Error: Maximum 4 attachments queued.")
    );

    // 4. Token-only Enter submits text == "" and leading-token Enter strips prefix.
    app.view.clear_composer_attachments();
    crate::input::paste::queue_media_attachments(&mut app, vec![img("only.png", "AA")]);
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_100);
    assert!(matches!(
        cmds.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text.is_empty() && req.attachments.len() == 1 && req.attachments[0].filename == "only.png"
    ));

    crate::input::paste::queue_media_attachments(&mut app, vec![img("lead.png", "BB")]);
    app.view.composer_editor.insert_str(" explain this");
    let cmds2 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_110);
    assert!(matches!(
        cmds2.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text == "explain this" && req.attachments.len() == 1
    ));

    // 5. Mid-sentence tokens renumber to 1..=N in payload order.
    crate::input::paste::queue_media_attachments(
        &mut app,
        vec![img("one.png", "1"), img("two.png", "2"), img("three.png", "3")],
    );
    let _ = app.view.remove_active_attachment_at(0);
    app.view.composer_editor.set_text("compare [Image 2] and [Image 3]");
    app.view.sync_attachments_from_composer();
    let cmds3 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_120);
    assert!(matches!(
        cmds3.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text == "compare [Image 1] and [Image 2]"
                && req.attachments.len() == 2
                && req.attachments[0].filename == "two.png"
                && req.attachments[1].filename == "three.png"
    ));

    // 6. Leading token + /view opens AttachmentPreview without losing token; 'd' removes it.
    crate::input::paste::queue_media_attachments(
        &mut app,
        vec![img("view1.png", "1"), pdf("view2.pdf", "2")],
    );
    app.view.composer_editor.insert_str(" /view");
    let view_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_130);
    assert!(view_cmds.is_empty());
    assert!(matches!(app.modal, AppModal::AttachmentPreview { idx: 1 }));
    assert_eq!(app.view.composer_editor.text, "[Image 1] [PDF 2] ");
    assert_eq!(app.view.queued_attachments.len(), 2);

    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), 1_140);
    assert!(matches!(app.modal, AppModal::AttachmentPreview { idx: 0 }));
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.queued_attachments[0].filename, "view1.png");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE), 1_150);
    assert!(!app.modal.is_open());
    assert!(app.view.queued_attachments.is_empty());
    assert_eq!(app.view.composer_editor.text.trim(), "");

    // 7. Leading token + /attach send sends attachments cleanly (doesn't wipe before reading).
    crate::input::paste::queue_media_attachments(&mut app, vec![img("send.png", "SS")]);
    app.view.composer_editor.insert_str(" /attach send ship it");
    let send_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_160);
    assert!(matches!(
        send_cmds.as_slice(),
        [HubCommand::SendPrompt { req, .. }]
            if req.text == "ship it"
                && req.attachments.len() == 1
                && req.attachments[0].filename == "send.png"
    ));
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());

    // 8. Session switching isolates both tokens and attachment_pool_drafts.
    crate::input::paste::queue_media_attachments(&mut app, vec![img("s1.png", "S1")]);
    app.view.composer_editor.insert_str(" note");
    let _ = app.select_viewed_session(&s2.id, 1_170);
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());
    assert!(app.view.attachment_pool.entries.is_empty());
    let _ = app.select_viewed_session(&s1.id, 1_180);
    assert_eq!(app.view.composer_editor.text, "[Image 1] note");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.queued_attachments[0].filename, "s1.png");
    assert_eq!(app.view.attachment_pool.entries.len(), 1);
}

#[test]
fn atomic_attachment_review_regressions_undo_clear_submitting_draft_id_and_mods() {
    let s1 = sample_session("s1", 1, "Main");
    let mut app = seed_app(vec![s1.clone()]);
    let img = |name: &str, data: &str| AttachmentPayload {
        filename: name.into(),
        mime_type: "image/png".into(),
        base64_data: data.into(),
    };

    // Ctrl+C clears tokens/summary, and Vim u restores both token text and payloads.
    crate::input::paste::queue_media_attachments(&mut app, vec![img("a.png", "A"), img("b.png", "B")]);
    app.view.composer_editor.insert_str(" keep");
    assert_eq!(app.view.composer_editor.text, "[Image 1] [Image 2] keep");
    let c = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 100);
    assert!(c.is_empty());
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 110);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 120);
    assert_eq!(app.view.composer_editor.text, "[Image 1] [Image 2] keep");
    assert_eq!(app.view.queued_attachments.len(), 2);

    // /attach clear also retains pool for Vim undo.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT), 130);
    app.view.composer_editor.set_text("[Image 1] [Image 2] /attach clear");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 140);
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 150);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 160);
    assert_eq!(app.view.composer_editor.text, "[Image 1] [Image 2] /attach clear");
    assert_eq!(app.view.queued_attachments.len(), 2);

    // Literal "[Image 2]" typed in prose does not collide when minting next attachment ID.
    app.view.reset_composer_attachments();
    app.view.composer_editor.set_text("");
    app.view.composer_editor.enter_insert_mode();
    crate::input::paste::queue_media_attachments(&mut app, vec![img("one.png", "1")]);
    app.view.composer_editor.insert_str(" literal [Image 2] ");
    crate::input::paste::queue_media_attachments(&mut app, vec![img("two.png", "2")]);
    assert!(
        app.view.composer_editor.text.contains("[Image 3]"),
        "expected non-colliding [Image 3], got {:?}",
        app.view.composer_editor.text
    );
    assert_eq!(app.view.queued_attachments.len(), 2);

    // Ctrl+Backspace / Alt+d inside /view do not delete previewed attachment.
    app.modal = AppModal::AttachmentPreview { idx: 0 };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL), 170);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 180);
    assert_eq!(app.view.queued_attachments.len(), 2);
    assert!(matches!(app.modal, AppModal::AttachmentPreview { idx: 0 }));
    app.modal = AppModal::None;

    // Leader 'a' preserves active attachment tokens instead of wiping them.
    app.view.reset_composer_attachments();
    app.view.composer_editor.set_text("");
    app.view.composer_editor.enter_insert_mode();
    crate::input::paste::queue_media_attachments(&mut app, vec![img("keep.png", "K")]);
    app.modal = AppModal::Leader { group_filter: None };
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 190);
    assert_eq!(app.view.composer_editor.text, "[Image 1] /attach ");
    assert_eq!(app.view.queued_attachments.len(), 1);

    // History reuse clears attachment_pool so literal "[Image 1]" cannot bind old payload.
    if let Some(ref mut det) = app.replica.active_detail {
        det.messages.push(agy_protocol::session::ChatMessage {
            id: "u1".into(),
            role: agy_protocol::session::MessageRole::User,
            text: "old [Image 1] prompt".into(),
            thought: None,
            created_at_ms: 10,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        });
    }
    crate::ui::history_dock::history_reuse_prompt(&mut app, 0);
    assert_eq!(app.view.composer_editor.text, "old [Image 1] prompt");
    assert!(app.view.attachment_pool.entries.is_empty());
    assert!(app.view.queued_attachments.is_empty());

    // Alt+Enter on [Image 1] /poteto-mode fix while Draft::is_submitting() keeps composer intact.
    let _ = app.open_draft_session_in_cwd("/tmp/proj".into(), None, false);
    if let Some(d) = app.view.draft_mut() {
        d.submission_id = Some(42);
    }
    crate::input::paste::queue_media_attachments(&mut app, vec![img("draft.png", "D")]);
    app.view.composer_editor.insert_str(" /poteto-mode fix");
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 200);
    assert!(cmds.is_empty());
    assert_eq!(app.view.composer_editor.text, "[Image 1] /poteto-mode fix");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.status_banner.as_deref(), Some("Starting chat..."));
}

#[test]
fn board_alt_p_parked_grid_override_and_docked_margin_routing() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    let s_act = sample_session("a1", 1, "Active One");
    let mut p1 = sample_session("p1", 2, "Parked One");
    p1.repo_group = "alpha".into();
    p1.lifecycle = LifecycleState::Active {
        slot_number: Some(2),
        parked: true,
    };
    let mut p2 = sample_session("p2", 3, "Parked Two");
    p2.repo_group = "alpha".into();
    p2.lifecycle = LifecycleState::Active {
        slot_number: Some(3),
        parked: true,
    };
    let mut p3 = sample_session("p3", 4, "Parked Three");
    p3.repo_group = "alpha".into();
    p3.lifecycle = LifecycleState::Active {
        slot_number: Some(4),
        parked: true,
    };
    let mut p4 = sample_session("p4", 5, "Parked Four");
    p4.repo_group = "alpha".into();
    p4.lifecycle = LifecycleState::Active {
        slot_number: Some(5),
        parked: true,
    };

    let mut app = seed_app(vec![s_act.clone(), p1.clone(), p2.clone(), p3.clone(), p4.clone()]);
    app.view.ui_config.keymaps.model_picker = "alt+p".to_string();

    // Outside Alt+A board, Alt+P still opens Model Picker.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 1_000);
    assert!(matches!(app.modal, AppModal::ModelPicker(_)));
    app.modal = AppModal::None;

    // Inside Alt+A board, Alt+P overrides Model Picker and enters Parked-Only Grid saving active cursor.
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s_act.id.clone());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 1_010);
    assert!(!matches!(app.modal, AppModal::ModelPicker(_)));
    assert!(app.view.board_show_parked);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&p1.id));
    assert_eq!(app.view.board_prev_active_cursor_id.as_ref(), Some(&s_act.id));

    // Render at 160x38 so Margin docks on right and board_parked_per_row is populated.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let mut term = Terminal::new(TestBackend::new(160, 38)).unwrap();
    term.draw(|f| {
        let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_020);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    assert!(app.view.hit_map.board_margin_docked);
    let margin_rect = app.view.hit_map.board_margin_rect.expect("docked margin rect");
    assert_eq!(app.view.hit_map.board_parked_per_row, 3);

    // 2D Parked Grid navigation: l -> p2, j -> p4 (nearest row below in row 1).
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), 1_030);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&p2.id));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_040);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&p4.id));

    // Click inside docked Margin absorbs click without closing sidebar or leaving board.
    let cmds = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: margin_rect.x + 2,
            row: margin_rect.y + 4,
            modifiers: KeyModifiers::NONE,
        },
        1_050,
    );
    assert!(cmds.is_empty());
    assert!(app.view.board_margin_peek_open);
    assert!(app.view.fullscreen_board);

    // Wheel inside docked Margin scrolls board_margin_scroll; outside scrolls board_scroll_y.
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: margin_rect.x + 2,
            row: margin_rect.y + 4,
            modifiers: KeyModifiers::NONE,
        },
        1_060,
    );
    assert_eq!(app.view.board_margin_scroll, 3);
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
        1_070,
    );
    assert_eq!(app.view.board_margin_scroll, 3);
    assert!(!app.view.board_scroll_follow_cursor);

    // Esc leaves Parked-Only Grid first and restores saved active cursor without closing board.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_080);
    assert!(app.view.fullscreen_board);
    assert!(!app.view.board_show_parked);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s_act.id));

    // Unparking the sole parked session auto-returns to Active restoring active cursor.
    app.replica.sessions.remove(&p2.id);
    app.replica.sessions.remove(&p3.id);
    app.replica.sessions.remove(&p4.id);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 1_090);
    assert!(app.view.board_show_parked);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&p1.id));
    let unpark_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 1_100);
    assert!(unpark_cmds.iter().any(|c| matches!(
        c,
        HubCommand::PatchTriage { session_id, req }
            if session_id == &p1.id && req.parked == Some(false)
    )));
    assert!(!app.view.board_show_parked);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s_act.id));
}

#[test]
fn board_review_fixes_auto_ltree_filter_margin_and_dot_worktree_parity() {
    use agy_protocol::triage::BoardDisposition;
    use agy_protocol::wire::{HubEnvelope, HubPayload};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use crate::theme::ThemeStyles;
    use crate::ui;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;

    let mut app = App::with_home_dir("/work".into(), None);
    let mut s_needs = sample_session("s-needs", 1, "Needs item");
    s_needs.repo_group = "alpha".into();
    s_needs.cwd = "/work/alpha".into();
    s_needs.phase = SessionPhase::WaitingInput;
    s_needs.has_pending_prompt = true;

    let mut s_run = sample_session("s-run", 2, "Run item");
    s_run.repo_group = "alpha".into();
    s_run.cwd = "/work/alpha".into();
    s_run.phase = SessionPhase::Working;

    let mut s_wait = sample_session("s-wait", 3, "Wait item");
    s_wait.repo_group = "alpha".into();
    s_wait.cwd = "/work/alpha".into();
    s_wait.triage.waiting_on.insert(s_run.id.clone());

    let mut s_later = sample_session("s-later", 4, "Later item");
    s_later.repo_group = "alpha".into();
    s_later.cwd = "/work/alpha".into();
    s_later.triage.disposition = Some(BoardDisposition::Later);

    let mut s_done = sample_session("s-done", 5, "Done item");
    s_done.repo_group = "alpha".into();
    s_done.cwd = "/work/alpha".into();
    s_done.triage.disposition = Some(BoardDisposition::Done);

    let mut p_alpha = sample_session("p-alpha", 6, "Alpha parked");
    p_alpha.repo_group = "alpha".into();
    p_alpha.cwd = "/work/alpha".into();
    p_alpha.lifecycle = LifecycleState::Active {
        slot_number: Some(6),
        parked: true,
    };

    let mut p_beta = sample_session("p-beta", 7, "Beta parked");
    p_beta.repo_group = "beta".into();
    p_beta.cwd = "/work/beta".into();
    p_beta.lifecycle = LifecycleState::Active {
        slot_number: Some(7),
        parked: true,
    };

    for s in [
        &s_needs, &s_run, &s_wait, &s_later, &s_done, &p_alpha, &p_beta,
    ] {
        app.replica.sessions.insert(s.id.clone(), s.clone());
    }
    app.view.fullscreen_board = true;
    app.view.board_cursor_id = Some(s_needs.id.clone());

    // 1. At 140x40 with 5 active columns + default-ON docked Margin, board auto-falls back to L-Tree.
    let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();
    let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
    term.draw(|f| {
        let out = ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
        app.view.hit_map = out.hit_map;
    })
    .unwrap();
    assert!(app.view.hit_map.board_effective_ltree);

    // j moves in L-Tree order (s_needs -> s_later, since s_run has 1 dependent ahead of s_needs)
    // and v -> j -> D targets BOTH [s_needs, s_later].
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), 1_010);
    let mv_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_020);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s_later.id));
    assert!(mv_cmds.contains(&HubCommand::LoadSessionMargin(s_later.id.clone())));
    let d_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT), 1_030);
    assert!(d_cmds.iter().any(|c| matches!(
        c,
        HubCommand::PatchTriage { session_id, req }
            if session_id == &s_needs.id && req.disposition == Some(Some(BoardDisposition::Done))
    )));
    assert!(d_cmds.iter().any(|c| matches!(
        c,
        HubCommand::PatchTriage { session_id, req }
            if session_id == &s_later.id && req.disposition == Some(Some(BoardDisposition::Done))
    )));

    // 2. Typing a filter that changes cursor emits LoadSessionMargin; SSE SessionRemoved does too.
    app.view.board_cursor_id = Some(s_needs.id.clone());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1_040);
    let mut filter_margin_cmds = Vec::new();
    for ch in ['D', 'o', 'n', 'e'] {
        filter_margin_cmds.extend(
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_050),
        );
    }
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&s_done.id));
    assert!(filter_margin_cmds.contains(&HubCommand::LoadSessionMargin(s_done.id.clone())));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_060);

    app.view.board_cursor_id = Some(s_done.id.clone());
    let env_cmds = app.apply_envelope(
        HubEnvelope {
            hub_epoch: 1,
            seq: 1,
            payload: HubPayload::SessionRemoved {
                session_id: s_done.id.to_string(),
            },
        },
        1_070,
    );
    assert_ne!(app.view.board_cursor_id.as_ref(), Some(&s_done.id));
    assert!(env_cmds.iter().any(|c| matches!(c, HubCommand::LoadSessionMargin(_))));

    // 3. Unparking the sole filtered parked item keeps Parked-Only when hidden parked items exist.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 1_080);
    assert!(app.view.board_show_parked);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 1_090);
    for ch in ['a', 'l', 'p', 'h', 'a'] {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_100);
    }
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_110);
    assert_eq!(app.view.board_cursor_id.as_ref(), Some(&p_alpha.id));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 1_120);
    assert!(app.view.board_show_parked);

    // 4. Relative ./.worktrees/<slug> matches normalized lexical path (no "." repo_root).
    let mut rel_wt = sample_session("rel-wt", 8, "Relative");
    rel_wt.repo_group = String::new();
    rel_wt.cwd = "./.worktrees/auth-fix".into();
    assert_eq!(
        crate::queries::sessions::board_folder_and_worktree(&rel_wt),
        ("auth-fix".to_string(), None)
    );
}

#[test]
fn yazi_folder_picker_browse_cursor_memory_stale_seq_render_mouse_and_home_guard() {
    use agy_protocol::wire::{
        BrowseDirEntryDto, BrowseDirPreviewDto, BrowseFoldersResponse, FolderCandidateDto,
        FolderSourceDto,
    };
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("agy-yazi-fp-{}-{uniq}", std::process::id()));
    let home = base.join("home");
    let projects = home.join("Projects");
    let alpha = projects.join("alpha");
    let alpha_crates = alpha.join("crates");
    let beta = projects.join("beta");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&alpha_crates).unwrap();
    std::fs::create_dir_all(&beta).unwrap();

    let mut app = App::with_home_dir(alpha.display().to_string(), Some(home.clone()));
    let plain = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);

    let mk_entry = |p: &std::path::Path, name: &str, disp: &str, markers: Vec<&str>| {
        BrowseDirEntryDto {
            path: p.display().to_string(),
            display_path: disp.to_string(),
            name: name.to_string(),
            is_symlink: false,
            session_count: 0,
            last_modified_ms: 0,
            recent_titles: Vec::new(),
            markers: markers.into_iter().map(String::from).collect(),
        }
    };
    let mk_preview = |p: &std::path::Path, name: &str, disp: &str, kids: Vec<&str>| {
        BrowseDirPreviewDto {
            path: p.display().to_string(),
            display_path: disp.to_string(),
            name: name.to_string(),
            readable: true,
            error: None,
            child_dirs: kids.into_iter().map(String::from).collect(),
            child_total: 0,
            truncated: false,
            session_count: 0,
            last_modified_ms: 0,
            recent_titles: Vec::new(),
            markers: vec!["Cargo.toml".into()],
        }
    };

    // 1. Opening FolderPicker starts in parent (Projects) with active repo (alpha) pending selection.
    let open_cmds = app.open_folder_picker(true, false, 1_000);
    let open_seq = match &open_cmds[0] {
        HubCommand::BrowseFolders { seq, path, .. } => {
            assert_eq!(path.as_deref(), Some(projects.display().to_string().as_str()));
            *seq
        }
        other => panic!("expected BrowseFolders, got {other:?}"),
    };
    assert!(matches!(open_cmds[1], HubCommand::FetchFolders { .. }));

    let projects_resp = BrowseFoldersResponse {
        current_dir: projects.display().to_string(),
        display_path: "~/Projects".into(),
        parent_dir: Some(home.display().to_string()),
        readable: true,
        error: None,
        truncated: false,
        parent_entries: vec![mk_entry(&projects, "Projects", "~/Projects", vec![])],
        entries: vec![
            mk_entry(&alpha, "alpha", "~/Projects/alpha", vec!["Cargo.toml"]),
            mk_entry(&beta, "beta", "~/Projects/beta", vec![]),
        ],
        preview: Some(BrowseDirPreviewDto {
            child_total: 1,
            ..mk_preview(&alpha, "alpha", "~/Projects/alpha", vec!["crates"])
        }),
    };
    let follow = app.apply_browse_folders_result(open_seq, false, Ok(projects_resp.clone()));
    assert!(follow.is_empty());

    // 2. Render 3 widths (110x30, 76x22, 52x16), verify dynamic footer & modal bg integrity + no_bg parity.
    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );
    let modal_bg = crate::theme::to_ratatui_color(th.palette.modal_bg);
    let selected_bg = crate::theme::to_ratatui_color(th.palette.selected_bg);
    let render_at = |app: &mut App, w: u16, h: u16| -> (String, ratatui::buffer::Buffer) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
            app.apply_frame_output(out);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut txt = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                txt.push_str(buf[(x, y)].symbol());
            }
            txt.push('\n');
        }
        (txt, buf)
    };
    let (wide, wide_buf) = render_at(&mut app, 110, 30);
    assert!(wide.contains("[Browse]") && wide.contains("Projects"), "{wide}");
    assert!(wide.contains("Enter open alpha/ · Space open Projects/"), "{wide}");
    let mrect = app.view.hit_map.folder_modal_rect.expect("folder_modal_rect");
    for y in mrect.y..mrect.y + mrect.height {
        for x in mrect.x..mrect.x + mrect.width {
            let bg = wide_buf[(x, y)].bg;
            assert!(
                bg == modal_bg || bg == selected_bg,
                "folder modal leaked bg {bg:?} at ({x},{y})"
            );
        }
    }
    let (mid, _) = render_at(&mut app, 76, 22);
    assert!(mid.contains("Subfolders"), "{mid}");
    let (narrow, _) = render_at(&mut app, 52, 16);
    assert!(narrow.contains("alpha/"), "{narrow}");

    let mut no_bg_pal = th.palette.clone();
    no_bg_pal.no_bg = true;
    let no_bg_th = crate::theme::ThemeStyles::from_palette(no_bg_pal);
    let mut no_bg_term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    no_bg_term
        .draw(|f| {
            let out = crate::ui::render(f, &app.replica, &app.view, &app.modal, &no_bg_th, 1_000);
            app.apply_frame_output(out);
        })
        .unwrap();
    let row0 = app.view.hit_map.folder_row_hitboxes[0].0;
    assert!(
        no_bg_term.backend().buffer()[(row0.x, row0.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );

    // 3. Stale browse_seq and preview_seq responses are ignored.
    let j_cmds = app.handle_key(plain('j'), 1_010);
    let beta_pseq = match j_cmds.as_slice() {
        [HubCommand::BrowseFolders { seq, path, preview_only: true, .. }] => {
            assert_eq!(path.as_deref(), Some(beta.display().to_string().as_str()));
            *seq
        }
        other => panic!("expected preview_only fetch for beta, got {other:?}"),
    };
    let stale_browse = BrowseFoldersResponse {
        current_dir: "/stale".into(),
        display_path: "/stale".into(),
        parent_dir: None,
        readable: true,
        error: None,
        truncated: false,
        parent_entries: Vec::new(),
        entries: Vec::new(),
        preview: None,
    };
    let _ = app.apply_browse_folders_result(open_seq.saturating_sub(1), false, Ok(stale_browse));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.browse_dir == projects.display().to_string()
    ));
    let stale_pv = BrowseFoldersResponse {
        preview: Some(mk_preview(&alpha, "WRONG", "WRONG", vec![])),
        current_dir: alpha.display().to_string(),
        display_path: "~/Projects/alpha".into(),
        parent_dir: None,
        readable: true,
        error: None,
        truncated: false,
        parent_entries: Vec::new(),
        entries: Vec::new(),
    };
    let _ = app.apply_browse_folders_result(beta_pseq.saturating_sub(1), true, Ok(stale_pv));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.active_preview.is_none()
    ));
    let good_pv = BrowseFoldersResponse {
        preview: Some(mk_preview(&beta, "beta", "~/Projects/beta", vec![])),
        current_dir: beta.display().to_string(),
        display_path: "~/Projects/beta".into(),
        parent_dir: None,
        readable: true,
        error: None,
        truncated: false,
        parent_entries: Vec::new(),
        entries: Vec::new(),
    };
    let _ = app.apply_browse_folders_result(beta_pseq, true, Ok(good_pv));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp)
            if fp.active_preview.as_ref().map(|p| p.name.as_str()) == Some("beta")
    ));

    // 4. l steps into beta (leaf dir), footer switches to Enter open beta/, h steps back restoring beta cursor!
    let l_cmds = app.handle_key(plain('l'), 1_020);
    let beta_bseq = match l_cmds.as_slice() {
        [HubCommand::BrowseFolders { seq, path, preview_only: false, .. }] => {
            assert_eq!(path.as_deref(), Some(beta.display().to_string().as_str()));
            *seq
        }
        other => panic!("expected BrowseFolders for beta, got {other:?}"),
    };
    let beta_resp = BrowseFoldersResponse {
        current_dir: beta.display().to_string(),
        display_path: "~/Projects/beta".into(),
        parent_dir: Some(projects.display().to_string()),
        readable: true,
        error: None,
        truncated: false,
        parent_entries: projects_resp.entries.clone(),
        entries: Vec::new(),
        preview: Some(mk_preview(&beta, "beta", "~/Projects/beta", vec![])),
    };
    let _ = app.apply_browse_folders_result(beta_bseq, false, Ok(beta_resp));
    let (leaf_screen, _) = render_at(&mut app, 110, 30);
    assert!(leaf_screen.contains("Enter open beta/ · h parent"), "{leaf_screen}");

    // Dotfile toggle (.) keeps browse_dir and flips show_hidden.
    let dot_cmds = app.handle_key(plain('.'), 1_025);
    assert!(matches!(
        dot_cmds.as_slice(),
        [HubCommand::BrowseFolders { show_hidden: true, .. }]
    ));

    // h steps back to Projects with beta remembered.
    let h_cmds = app.handle_key(plain('h'), 1_030);
    let back_seq = match h_cmds.as_slice() {
        [HubCommand::BrowseFolders { seq, path, .. }] => {
            assert_eq!(path.as_deref(), Some(projects.display().to_string().as_str()));
            *seq
        }
        other => panic!("expected BrowseFolders back to Projects, got {other:?}"),
    };
    let _ = app.apply_browse_folders_result(back_seq, false, Ok(projects_resp));
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.browse_selected_idx == 1
    ));

    // Option A: Space opens current dir (Projects), Enter opens highlighted dir (beta).
    let _ = app.handle_key(plain(' '), 1_035);
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(app.view.draft().unwrap().cwd, projects.display().to_string());

    let _ = app.open_folder_picker(true, false, 1_040);
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.browse_dir = projects.display().to_string();
        fp.browse_entries = vec![
            mk_entry(&alpha, "alpha", "~/Projects/alpha", vec![]),
            mk_entry(&beta, "beta", "~/Projects/beta", vec![]),
        ];
        fp.browse_selected_idx = 1;
    }
    let _ = app.handle_key(enter, 1_045);
    assert_eq!(app.modal, AppModal::None);
    assert_eq!(app.view.draft().unwrap().cwd, beta.display().to_string());

    // 5. Projects tab: Esc clearing query restores original discovered candidates; l jumps to Browse.
    let _ = app.open_folder_picker(true, false, 1_050);
    let orig = vec![
        FolderCandidateDto {
            cwd: alpha.display().to_string(),
            display_path: "~/Projects/alpha".into(),
            name: "alpha".into(),
            source: FolderSourceDto::ProjectRoot,
            session_count: 1,
            last_modified_ms: 10,
            recent_titles: Vec::new(),
            markers: vec!["Cargo.toml".into()],
        },
        FolderCandidateDto {
            cwd: beta.display().to_string(),
            display_path: "~/Projects/beta".into(),
            name: "beta".into(),
            source: FolderSourceDto::ProjectRoot,
            session_count: 0,
            last_modified_ms: 0,
            recent_titles: Vec::new(),
            markers: Vec::new(),
        },
    ];
    app.apply_folders_result_for_query(None, orig.clone());
    let _ = app.handle_key(tab, 1_052);
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.tab == crate::state::modal::FolderPickerTab::Projects
    ));
    let _ = app.handle_key(plain('/'), 1_054);
    let _ = app.handle_key(plain('a'), 1_056);
    app.apply_folders_result_for_query(Some("a"), vec![orig[0].clone()]);
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.filtered.len() == 1 && fp.candidates.len() == 2
    ));
    let _ = app.handle_key(esc, 1_058);
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if !fp.search_mode && fp.query.is_empty() && fp.filtered.len() == 2
    ));
    let jump_cmds = app.handle_key(plain('l'), 1_060);
    assert!(matches!(
        jump_cmds.as_slice(),
        [HubCommand::BrowseFolders { path: Some(p), .. }] if p == &alpha.display().to_string()
    ));

    // 6. Mouse click on tab pill, row double-click, and outside click close.
    let _ = render_at(&mut app, 110, 30);
    let proj_tab_rect = app.view.hit_map.folder_tab_hitboxes[1].0;
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: proj_tab_rect.x,
            row: proj_tab_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        1_062,
    );
    assert!(matches!(
        &app.modal,
        AppModal::FolderPicker(fp) if fp.tab == crate::state::modal::FolderPickerTab::Projects
    ));
    let _ = app.handle_mouse_at(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        1_064,
    );
    assert_eq!(app.modal, AppModal::None);

    // 7. Explicit ~ pick approves home guard; accidental default ~ still triggers HomeDirGuard; home_dir=None degrades cleanly.
    let _ = app.open_folder_picker(true, false, 1_070);
    if let AppModal::FolderPicker(ref mut fp) = app.modal {
        fp.browse_dir = home.display().to_string();
        fp.browse_entries.clear();
    }
    let _ = app.handle_key(enter, 1_072);
    assert_eq!(app.view.draft().unwrap().cwd, home.display().to_string());
    assert!(app.view.draft().unwrap().home_guard_approved);

    let _ = app.open_draft_session_in_cwd(home.display().to_string(), None, false);
    assert!(!app.view.draft().unwrap().home_guard_approved);
    app.view.composer_editor.set_text("accidental home");
    app.view.composer_editor.enter_insert_mode();
    assert!(app.handle_key(enter, 1_074).is_empty());
    assert!(matches!(app.modal, AppModal::HomeDirGuard { .. }));

    let mut no_home_app = App::with_home_dir(alpha.display().to_string(), None);
    no_home_app.modal = AppModal::NewChat { selected_idx: 2 };
    assert!(no_home_app.handle_key(enter, 1_080).is_empty());
    assert_eq!(no_home_app.modal, AppModal::None);
    assert_eq!(
        no_home_app.view.status_banner.as_deref(),
        Some("Home directory unavailable.")
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn semantic_pairs_wrap_tokens_queue_undo_worktree_board_btw_and_folders() {
    use agy_protocol::session::{AttachmentPayload, BtwTab};
    use agy_protocol::wire::{BtwActionRequest, QueueActionRequest, QueueActionResponse};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let th = crate::theme::ThemeStyles::from_palette(
        crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
    );

    // Pair 1: word-wrapping never splits atomic attachment tokens across visual rows.
    let mut ed = crate::widgets::word_edit::TextEditor::with_text(
        "inspect [Image 1] and [PDF 12] now",
    );
    ed.set_atomic_tokens_enabled(true);
    for w in [10usize, 12, 14, 15, 16, 18, 22] {
        let (lines, _, _) = ed.wrapped_lines(w, 10);
        let joined_check = lines.join("\n");
        assert!(
            lines.iter().any(|l| l.contains("[Image 1]")),
            "width {w} split [Image 1]: {joined_check:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("[PDF 12]")),
            "width {w} split [PDF 12]: {joined_check:?}"
        );
    }
    let (rendered_lines, _, _) =
        crate::ui::render_editor_lines_with_visual(&ed, 14, 8, "› ", "  ", "Ask …", &th);
    let tok_fg = crate::theme::to_ratatui_color(th.palette.accent_secondary);
    assert!(
        rendered_lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|sp| sp.content.contains("[Image 1]") && sp.style.fg == Some(tok_fg)),
        "expected wrapped [Image 1] span styled with secondary accent"
    );

    // Pair 2: queue pop onto non-empty attachment draft keeps 1-step undo & Ctrl+C pool recovery.
    let mut s1 = sample_session("s1", 1, "Main");
    s1.phase = SessionPhase::Working;
    s1.queued_prompts = vec!["queued".into()];
    let mut app = seed_app(vec![s1.clone()]);
    let img = |name: &str, data: &str| AttachmentPayload {
        filename: name.into(),
        mime_type: "image/png".into(),
        base64_data: data.into(),
    };
    crate::input::paste::queue_media_attachments(&mut app, vec![img("draft.png", "DDD")]);
    app.view.composer_editor.insert_str(" draft");
    assert_eq!(app.view.composer_editor.text, "[Image 1] draft");

    let mut s1_after_pop = s1.clone();
    s1_after_pop.queued_prompts.clear();
    app.apply_queue_action_response(
        &s1.id,
        QueueActionResponse {
            session: s1_after_pop,
            popped_text: Some("queued".into()),
            popped_attachments: vec![img("queued.png", "QQQ")],
            dropped_count: 1,
            banner: "Popped queued prompt to composer".into(),
        },
    );
    assert_eq!(
        app.view.composer_editor.text,
        "[Image 2] queued\n[Image 1] draft"
    );
    assert_eq!(app.view.queued_attachments.len(), 2);
    assert_eq!(app.view.queued_attachments[0].filename, "queued.png");
    assert_eq!(app.view.queued_attachments[1].filename, "draft.png");

    // Esc -> u reverts the entire queue prepend in one undo step, and Ctrl+R redoes it.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 100);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 110);
    assert_eq!(app.view.composer_editor.text, "[Image 1] draft");
    assert_eq!(app.view.queued_attachments.len(), 1);
    assert_eq!(app.view.queued_attachments[0].filename, "draft.png");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL), 120);
    assert_eq!(
        app.view.composer_editor.text,
        "[Image 2] queued\n[Image 1] draft"
    );
    assert_eq!(app.view.queued_attachments.len(), 2);

    // First Ctrl+C clears text & active attachments while retaining pool for Esc -> u; second Ctrl+C cancels turn.
    app.view.composer_editor.enter_insert_mode();
    let cc1 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 130);
    assert!(cc1.is_empty());
    assert!(app.view.composer_editor.is_empty());
    assert!(app.view.queued_attachments.is_empty());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 140);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE), 150);
    assert_eq!(
        app.view.composer_editor.text,
        "[Image 2] queued\n[Image 1] draft"
    );
    assert_eq!(app.view.queued_attachments.len(), 2);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 160);
    let cc2 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 170);
    assert_eq!(cc2, vec![HubCommand::CancelTurn(s1.id.clone())]);

    // Mid-sentence inline [Image 1] in popped queued prompt remaps without duplicate token prefix.
    app.view.reset_composer_attachments();
    crate::input::paste::queue_media_attachments(&mut app, vec![img("draft2.png", "D2")]);
    app.view.composer_editor.insert_str(" base");
    let mut s1_inline = s1.clone();
    s1_inline.queued_prompts.clear();
    app.apply_queue_action_response(
        &s1.id,
        QueueActionResponse {
            session: s1_inline,
            popped_text: Some("compare [Image 1] carefully".into()),
            popped_attachments: vec![img("inline.png", "INL")],
            dropped_count: 1,
            banner: "Popped queued prompt to composer".into(),
        },
    );
    assert_eq!(
        app.view.composer_editor.text,
        "compare [Image 2] carefully\n[Image 1] base"
    );
    assert_eq!(app.view.queued_attachments.len(), 2);
    assert_eq!(app.view.queued_attachments[0].filename, "inline.png");
    assert_eq!(app.view.queued_attachments[1].filename, "draft2.png");
    app.view.composer_editor.clear();
    app.view.reset_composer_attachments();

    // Pair 3: external linked worktree groups under parent repo & renders PROJ/WT in docked Board Margin.
    let mut ext_wt = sample_session("s-ext", 2, "External Worktree");
    ext_wt.cwd = "/work/parent-repo-wt-feat".into();
    ext_wt.repo_group = "parent-repo-wt-feat".into();
    ext_wt.git.primary_repo_path = Some("/work/parent-repo".into());
    ext_wt.git.worktree_name = Some("parent-repo-wt-feat".into());
    ext_wt.git.branch = Some("feat/ext".into());
    assert_eq!(
        crate::queries::sessions::board_folder_and_worktree(&ext_wt),
        (
            "parent-repo".to_string(),
            Some("parent-repo-wt-feat".to_string())
        )
    );
    app.replica.sessions.insert(ext_wt.id.clone(), ext_wt.clone());
    app.view.fullscreen_board = true;
    app.view.board_margin_peek_open = true;
    app.view.board_cursor_id = Some(ext_wt.id.clone());
    let mut board_term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    board_term
        .draw(|f| {
            let _ = crate::ui::render(f, &app.replica, &app.view, &app.modal, &th, 1_000);
        })
        .unwrap();
    let board_screen: String = (0..36)
        .map(|y| {
            (0..140)
                .map(|x| board_term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        board_screen.contains("PROJ") && board_screen.contains("/work/parent-repo"),
        "expected PROJ in docked board Margin:\n{board_screen}"
    );
    assert!(
        board_screen.contains("WT") && board_screen.contains("parent-repo-wt-feat"),
        "expected WT in docked board Margin:\n{board_screen}"
    );
    app.view.fullscreen_board = false;

    // Pair 4: /btw queue pop & Leader e resolve stale active_btw_tab via resolved_active_btw_tab_id.
    app.replica.active_detail = Some(agy_protocol::session::SessionDetailEnvelope {
        hub_epoch: 1,
        snapshot_seq: 2,
        summary: s1.clone(),
        messages: Vec::new(),
        total_messages: 0,
        has_older: false,
        full_margin: agy_protocol::session::MarginSummary::default(),
        btw_tabs: vec![BtwTab {
            id: "btw-3".into(),
            index: 3,
            model_name: "Neon".into(),
            messages: Vec::new(),
            working: true,
            queued_prompts: vec!["btw queued".into()],
            conversation_id: None,
        }],
        active_btw_tab: Some("btw-1".into()),
        reverted_prompts: Vec::new(),
        compacted_through_msg_id: None,
    });
    app.view.viewed_chat = crate::state::view::ViewedChat::Session(s1.id.clone());
    app.view.show_right_dock = true;
    app.view.right_dock_mode = RightDockMode::Btw;
    app.set_focus(FocusPane::RightDock);
    app.view.btw_editor.clear();
    app.view.btw_editor.enter_insert_mode();
    let btw_up = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 200);
    assert_eq!(
        btw_up,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::PopQueued {
                tab_id: "btw-3".into(),
            },
        }]
    );
    let btw_leader_e = crate::input::modals::handle_leader_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        210,
    );
    assert_eq!(
        btw_leader_e,
        vec![HubCommand::BtwAction {
            session_id: s1.id.clone(),
            req: BtwActionRequest::PopQueued {
                tab_id: "btw-3".into(),
            },
        }]
    );

    // Pair 5: FolderPicker modal intercepts Up without popping session queue, and Esc restores composer Up pop.
    app.set_focus(FocusPane::CenterComposer);
    app.replica.sessions.get_mut(&s1.id).unwrap().queued_prompts = vec!["still queued".into()];
    let _ = crate::reduce::action::open_folder_picker(&mut app, true, false, 215);
    assert!(matches!(app.modal, AppModal::FolderPicker(_)));
    let modal_up = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 220);
    assert!(
        !modal_up
            .iter()
            .any(|c| matches!(c, HubCommand::QueueAction { .. })),
        "FolderPicker Up must never leak to composer queue pop"
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 230);
    assert_eq!(app.modal, AppModal::None);
    app.view.composer_editor.clear();
    app.view.composer_editor.enter_insert_mode();
    let comp_up = app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 240);
    assert_eq!(
        comp_up,
        vec![HubCommand::QueueAction {
            session_id: s1.id.clone(),
            req: QueueActionRequest::PopLast,
        }]
    );
}
