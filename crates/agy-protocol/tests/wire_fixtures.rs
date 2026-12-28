use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::session::{
    AttachmentPayload, BgTaskInfo, BtwTab, CasOutcome, ChatMessage, DiagAlert, DialogRequest,
    EffortLevel, ElicitField, ElicitFieldKind, ElicitationReplyAction, ElicitationReplyRequest,
    ElicitationRequest, GeminiWebStatus, GitSummary, LifecycleState, MarginOutcome, MarginSummary,
    MarginTake, MessageRole, ModelEntry, PermissionMode, PlanStep, PromptDelivery, ProviderKind,
    ProviderSourceKind, QueuedModelSwitch, QuotaBucket, QuotaGroup, QuotaSnapshot,
    SessionDetailEnvelope, SessionId, SessionPhase, SessionSummaryLite, SubagentStatus,
    ToastAction, ToastEvent, ToastRecord, ToastSeverity, ToolCallView, UsedCategory, UsedItem,
};
use agy_protocol::triage::{TriageActor, TriageAlert, TriageBucket, TriageMeta};
use agy_protocol::wire::{
    ActionReplyRequest, BtwActionRequest, BtwActionResponse, DialogReplyRequest,
    FolderCandidateDto, FolderSourceDto, HubEnvelope, HubPayload, LaunchCwdAction,
    PatchTriageRequest, SendPromptRequest,
};
use serde::Serialize;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../shared/wire-fixtures")
}

fn assert_or_write_fixture<T: Serialize>(filename: &str, value: &T) {
    let dir = fixtures_dir();
    let path = dir.join(filename);
    let mut rendered = serde_json::to_string_pretty(value).expect("serialize fixture");
    rendered.push('\n');

    if env::var("AGY_UPDATE_WIRE_FIXTURES").ok().as_deref() == Some("1") {
        fs::create_dir_all(&dir).expect("create shared/wire-fixtures");
        fs::write(&path, &rendered).expect("write fixture");
        return;
    }

    let existing = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "missing fixture {} ({err}); run with AGY_UPDATE_WIRE_FIXTURES=1",
            path.display()
        )
    });
    assert_eq!(
        existing,
        rendered,
        "wire fixture drift in {}; re-generate with AGY_UPDATE_WIRE_FIXTURES=1",
        path.display()
    );
}

fn sample_margin_summary() -> MarginSummary {
    MarginSummary {
        topic: Some("android remote client".into()),
        ask: Some("build android client over tailscale".into()),
        take_label: Some("hydrate safely".into()),
        take_ok: true,
        outcome_label: Some("verified".into()),
        diag_ok: false,
        watchdog_ok: true,
        used_counts: BTreeMap::from([
            ("files".into(), 3),
            ("shell".into(), 2),
            ("agents".into(), 1),
        ]),
        sess_summary: Some("Streaming SSE and CAS endpoints verified.".into()),
        topics: vec!["tailscale".into(), "sse".into()],
        wants: Some("ship mobile session control".into()),
        take: Some(MarginTake {
            stance: "aligned".into(),
            label: "hydrate safely".into(),
            why: Some("x-agy-snapshot-seq avoids duplicate deltas".into()),
        }),
        steps: vec![
            PlanStep {
                text: "export golden wire fixtures".into(),
                status: "done".into(),
            },
            PlanStep {
                text: "verify replica hydration buffer".into(),
                status: "in_progress".into(),
            },
        ],
        outcome: Some(MarginOutcome {
            kind: "needs_input".into(),
            mark: "?".into(),
            label: "verified".into(),
            summary: Some("Awaiting approval on shell action".into()),
            has_follow_up_pause: true,
        }),
        used_details: BTreeMap::from([(
            "files".into(),
            UsedCategory {
                count: 3,
                agent_count: 1,
                items: vec![UsedItem {
                    name: "crates/agy-protocol/src/wire.rs".into(),
                    paste_path: Some("crates/agy-protocol/src/wire.rs:394".into()),
                }],
            },
        )]),
        diag_enabled: true,
        diag_errors: 1,
        diag_items: vec![DiagAlert {
            file: "src/main.rs".into(),
            summary: "unused import".into(),
        }],
        watchdog_enabled: true,
        watchdog_status: Some("healthy".into()),
        watchdog_alert: None,
        elapsed_ms: Some(14_200),
        last_step_at_ms: Some(1_767_000_050_000),
        playwright_enabled: false,
        used_new_items: BTreeMap::from([("files".into(), vec!["wire.rs".into()])]),
    }
}

fn sample_active_session() -> SessionSummaryLite {
    let margin = sample_margin_summary();
    SessionSummaryLite {
        id: SessionId::from("sess-1"),
        rev: 7,
        title: "Refactor remote TCP router".into(),
        repo_group: "gravityzilla".into(),
        cwd: "/home/segfawlt/Projects/gravityzilla".into(),
        parent_id: None,
        lifecycle: LifecycleState::Active {
            slot_number: Some(1),
            parked: false,
        },
        phase: SessionPhase::Working,
        triage: TriageMeta {
            rev: 4,
            cluster: Some("mobile".into()),
            waiting_on: BTreeSet::from([SessionId::from("sess-2")]),
            alert: Some(TriageAlert::UnblockedBy {
                session_id: SessionId::from("sess-0"),
            }),
            updated_by: TriageActor::RemoteClient,
            updated_at_ms: 1_767_000_010_000,
        },
        bucket: Some(TriageBucket::Running),
        organizer_triage: false,
        started_work_at_ms: Some(1_767_000_012_000),
        updated_at_ms: 1_767_000_050_000,
        message_count: 4,
        touched: true,
        last_completed_turn_seq: 18,
        last_read_seq: 15,
        unread_done: true,
        has_pending_prompt: false,
        model_id: "gemini-2.5-pro".into(),
        model_name: "Gemini 2.5 Pro".into(),
        desired_effort: EffortLevel::High,
        effective_effort: EffortLevel::High,
        mode: PermissionMode::Auto,
        model_locked_by: None,
        queued_switch: Some(QueuedModelSwitch {
            model_id: "carbon:tasks".into(),
            desired_effort: EffortLevel::Max,
            effective_effort: EffortLevel::Xhigh,
            expected_seq: 20,
        }),
        context_tokens: 48_500,
        max_context_tokens: 1_000_000,
        git: GitSummary {
            branch: Some("feat/android-client".into()),
            added: 142,
            modified: 19,
            is_auto_worktree: true,
            worktree_path: Some("/home/segfawlt/Projects/gravityzilla/.worktrees/android".into()),
        },
        margin_preview: margin.to_preview(),
        last_message_preview: Some("Verifying SSE hydration sequence...".into()),
        provider: ProviderKind::AntigravityAcp,
        provider_slug: Some("antigravity".into()),
        acp_session_id: Some("acp-9901".into()),
        bg_tasks: vec![BgTaskInfo {
            id: "bg-1".into(),
            description: "cargo test --workspace".into(),
            running: true,
            updated_at_ms: 1_767_000_045_000,
        }],
        queued_prompts: vec!["Run clippy after tests finish".into()],
        post_compact_stale: false,
        gw_status: Some(GeminiWebStatus {
            phase: "delegating".into(),
            subagents_running: 1,
            subagents_total: 2,
            steps_count: 6,
            subagents: vec![SubagentStatus {
                cid: "c_worker1".into(),
                title: "Wire Auditor".into(),
                running: true,
                done: false,
                steps_count: 3,
            }],
        }),
        busy_step: Some("Running cargo test".into()),
    }
}

fn sample_parked_session() -> SessionSummaryLite {
    SessionSummaryLite {
        id: SessionId::from("sess-2"),
        rev: 2,
        title: "Investigate Tailscale keep-alive".into(),
        repo_group: "gravityzilla".into(),
        cwd: "/home/segfawlt/Projects/gravityzilla".into(),
        lifecycle: LifecycleState::Active {
            slot_number: Some(2),
            parked: true,
        },
        phase: SessionPhase::Idle,
        bucket: Some(TriageBucket::Parked),
        updated_at_ms: 1_767_000_005_000,
        message_count: 2,
        touched: true,
        model_id: "carbon:tasks".into(),
        model_name: "Gemini Carbon Tasks".into(),
        provider: ProviderKind::GeminiWebTasks,
        ..Default::default()
    }
}

fn sample_archived_session() -> SessionSummaryLite {
    SessionSummaryLite {
        id: SessionId::from("sess-3"),
        rev: 3,
        title: "Old spike".into(),
        repo_group: "scratch".into(),
        cwd: "/tmp/scratch".into(),
        lifecycle: LifecycleState::Archived {
            archived_at_ms: 1_766_999_000_000,
            parked_before_archive: true,
        },
        phase: SessionPhase::Aborted,
        bucket: None,
        updated_at_ms: 1_766_999_000_000,
        ..Default::default()
    }
}

fn sample_dialog() -> DialogRequest {
    DialogRequest {
        request_id: "dlg-1".into(),
        session_id: "sess-1".into(),
        toast_id: "toast-1".into(),
        title: "Allow shell command?".into(),
        prompt: "cargo test --workspace --locked".into(),
        options: vec!["allow_once".into(), "allow_session".into(), "deny".into()],
        created_at_ms: 1_767_000_048_000,
    }
}

fn sample_elicitation() -> ElicitationRequest {
    ElicitationRequest {
        request_id: "elic-1".into(),
        session_id: "sess-1".into(),
        toast_id: "toast-2".into(),
        is_url: false,
        title: "Select deployment options".into(),
        message: "Provide target parameters before continuing.".into(),
        url: None,
        fields: vec![
            ElicitField {
                name: "host".into(),
                label: "Tailscale Host".into(),
                required: true,
                kind: ElicitFieldKind::Text {
                    max_len: Some(128),
                    pattern: Some("^[a-z0-9.-]+$".into()),
                },
            },
            ElicitField {
                name: "port".into(),
                label: "HTTPS Port".into(),
                required: true,
                kind: ElicitFieldKind::Number,
            },
            ElicitField {
                name: "verify_tls".into(),
                label: "Verify Let's Encrypt TLS".into(),
                required: false,
                kind: ElicitFieldKind::Boolean,
            },
            ElicitField {
                name: "abis".into(),
                label: "Target ABIs".into(),
                required: true,
                kind: ElicitFieldKind::Enum {
                    options: vec!["arm64-v8a".into(), "x86_64".into()],
                    multi: true,
                },
            },
        ],
        created_at_ms: 1_767_000_049_000,
    }
}

fn sample_toast() -> ToastRecord {
    ToastRecord {
        id: "toast-1".into(),
        dedupe_key: Some("perm:dlg-1".into()),
        session_id: Some("sess-1".into()),
        severity: ToastSeverity::ActionRequired,
        title: "Permission required".into(),
        body: "Run cargo test --workspace".into(),
        progress_pct: None,
        repeat_count: 1,
        actions: vec![
            ToastAction {
                id: "allow_once".into(),
                label: "Allow".into(),
                hotkey_hint: Some("Alt+A".into()),
                dialog_request_id: Some("dlg-1".into()),
                undo_token: None,
            },
            ToastAction {
                id: "deny".into(),
                label: "Deny".into(),
                hotkey_hint: Some("Alt+D".into()),
                dialog_request_id: Some("dlg-1".into()),
                undo_token: None,
            },
        ],
        created_at_ms: 1_767_000_048_000,
        updated_at_ms: 1_767_000_048_000,
        expires_at_ms: None,
        resolved: false,
    }
}

fn sample_quota() -> QuotaSnapshot {
    QuotaSnapshot {
        groups: vec![QuotaGroup {
            key: "pro".into(),
            name: "Gemini Pro".into(),
            short_name: "Pro".into(),
            buckets: vec![QuotaBucket {
                id: "5h".into(),
                window: "5h".into(),
                remaining_pct: 74,
                reset_at_ms: Some(1_767_018_000_000),
                disabled: false,
            }],
        }],
        fetched_at_ms: 1_767_000_040_000,
    }
}

fn sample_models() -> Vec<ModelEntry> {
    vec![
        ModelEntry {
            id: "gemini-2.5-pro".into(),
            name: "Gemini 2.5 Pro".into(),
            family: "gemini-2.5".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
            quota_group_key: Some("pro".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: None,
            provider_source: ProviderSourceKind::BuiltIn,
            default_effort: Some(EffortLevel::High),
        },
        ModelEntry {
            id: "carbon:tasks".into(),
            name: "Gemini Carbon Tasks".into(),
            family: "gemini-4".into(),
            supported_efforts: vec![EffortLevel::Medium, EffortLevel::High, EffortLevel::Xhigh],
            quota_group_key: None,
            leaving_soon: false,
            provider: ProviderKind::GeminiWebTasks,
            provider_slug: Some("gemini-web".into()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: Some(EffortLevel::High),
        },
    ]
}

#[test]
fn golden_wire_fixtures_stay_in_sync() {
    let margin = sample_margin_summary();
    assert_or_write_fixture("margin_summary.json", &margin);

    let bootstrap = agy_protocol::wire::BootstrapResponse {
        hub_epoch: 9,
        snapshot_seq: 20,
        sessions: vec![
            sample_active_session(),
            sample_parked_session(),
            sample_archived_session(),
        ],
        models: sample_models(),
        pinned_model_ids: vec!["antigravity/gemini-2.5-pro".into()],
        quota: sample_quota(),
        active_toasts: vec![sample_toast()],
        toast_inbox: vec![sample_toast()],
        pending_dialogs: vec![sample_dialog()],
        pending_elicitations: vec![sample_elicitation()],
        web_chats: Vec::new(),
        available_commands: vec!["/btw".into(), "/compact".into(), "/stats".into()],
        saved_model_efforts: BTreeMap::from([(
            "antigravity/gemini-2.5-pro".into(),
            EffortLevel::High,
        )]),
        runtime_config: PublicRuntimeConfig::default(),
    };
    assert_or_write_fixture("bootstrap.json", &bootstrap);

    let detail = SessionDetailEnvelope {
        hub_epoch: 9,
        snapshot_seq: 22,
        summary: sample_active_session(),
        messages: vec![
            ChatMessage {
                id: "u-1".into(),
                role: MessageRole::User,
                text: "Inspect remote_tcp.rs and run tests.".into(),
                thought: None,
                created_at_ms: 1_767_000_020_000,
                tool_calls: Vec::new(),
                is_recovered: false,
            },
            ChatMessage {
                id: "a-1".into(),
                role: MessageRole::Assistant,
                text: "Checking router handlers now.".into(),
                thought: Some("First inspect routes in remote_tcp.rs.".into()),
                created_at_ms: 1_767_000_021_000,
                tool_calls: vec![ToolCallView {
                    id: "tc-1".into(),
                    kind: "read".into(),
                    verb_done: "Read".into(),
                    verb_active: "Reading".into(),
                    badge_glyph: "R".into(),
                    badge_role: "read".into(),
                    target: "crates/agy-hub/src/routers/remote_tcp.rs".into(),
                    line_range: Some("1-45".into()),
                    added: 0,
                    removed: 0,
                    status: "done".into(),
                    error_preview: None,
                    raw_output: Some("pub fn build_remote_tcp_router(...)".into()),
                    expanded: false,
                }],
                is_recovered: false,
            },
        ],
        btw_tabs: vec![BtwTab {
            id: "btw-1".into(),
            index: 1,
            model_name: "Gemini 2.5 Pro".into(),
            messages: vec![ChatMessage {
                id: "btw-u1".into(),
                role: MessageRole::User,
                text: "Does remote filter web_chats?".into(),
                thought: None,
                created_at_ms: 1_767_000_030_000,
                tool_calls: Vec::new(),
                is_recovered: false,
            }],
            working: true,
            queued_prompts: Vec::new(),
            conversation_id: Some("conv-btw-1".into()),
        }],
        active_btw_tab: Some("btw-1".into()),
        full_margin: margin.clone(),
        has_older: true,
        total_messages: 6,
    };
    assert_or_write_fixture("session_detail.json", &detail);

    let sse_trace = vec![
        HubEnvelope {
            hub_epoch: 9,
            seq: 21,
            payload: HubPayload::TurnDelta {
                session_id: "sess-1".into(),
                message_id: "a-1".into(),
                text_delta: " STALE_SHOULD_DROP".into(),
                thought_delta: None,
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 23,
            payload: HubPayload::TurnDelta {
                session_id: "sess-1".into(),
                message_id: "a-1".into(),
                text_delta: String::new(),
                thought_delta: Some(" Next edit wire_fixtures.rs.".into()),
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 24,
            payload: HubPayload::MessageAppended {
                session_id: "sess-1".into(),
                message: ChatMessage {
                    id: "a-1".into(),
                    role: MessageRole::Assistant,
                    text: "Checking router handlers now.".into(),
                    thought: Some(
                        "First inspect routes in remote_tcp.rs. Next edit wire_fixtures.rs.".into(),
                    ),
                    created_at_ms: 1_767_000_021_000,
                    tool_calls: vec![
                        ToolCallView {
                            id: "tc-1".into(),
                            kind: "read".into(),
                            verb_done: "Read".into(),
                            verb_active: "Reading".into(),
                            badge_glyph: "R".into(),
                            badge_role: "read".into(),
                            target: "crates/agy-hub/src/routers/remote_tcp.rs".into(),
                            line_range: Some("1-45".into()),
                            added: 0,
                            removed: 0,
                            status: "done".into(),
                            error_preview: None,
                            raw_output: Some("pub fn build_remote_tcp_router(...)".into()),
                            expanded: false,
                        },
                        ToolCallView {
                            id: "tc-2".into(),
                            kind: "edit".into(),
                            verb_done: "Edited".into(),
                            verb_active: "Editing".into(),
                            badge_glyph: "E".into(),
                            badge_role: "edit".into(),
                            target: "crates/agy-protocol/tests/wire_fixtures.rs".into(),
                            line_range: Some("1-80".into()),
                            added: 80,
                            removed: 0,
                            status: "done".into(),
                            error_preview: None,
                            raw_output: Some("@@ -0,0 +1,80 @@\n+use agy_protocol...".into()),
                            expanded: true,
                        },
                    ],
                    is_recovered: false,
                },
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 25,
            payload: HubPayload::TurnDelta {
                session_id: "sess-1".into(),
                message_id: "a-1".into(),
                text_delta: " All checks passed.".into(),
                thought_delta: None,
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 26,
            payload: HubPayload::Toast {
                event: ToastEvent::Resolve {
                    toast_id: "toast-1".into(),
                    by_action: Some("allow_once".into()),
                },
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 27,
            payload: HubPayload::DialogResolved {
                request_id: "dlg-1".into(),
                choice: "allow_once".into(),
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 28,
            payload: HubPayload::MarginUpdated {
                session_id: SessionId::from("sess-1"),
                margin,
            },
        },
        HubEnvelope {
            hub_epoch: 9,
            seq: 29,
            payload: HubPayload::SnapshotRequired {
                hub_epoch: 9,
                latest_seq: 99,
            },
        },
    ];
    assert_or_write_fixture("sse_hydration_trace.json", &sse_trace);

    let triage_variants = vec![
        PatchTriageRequest {
            expected_triage_rev: 4,
            parked: Some(true),
            cluster: None,
            waiting_on: None,
        },
        PatchTriageRequest {
            expected_triage_rev: 5,
            parked: None,
            cluster: Some(None),
            waiting_on: None,
        },
        PatchTriageRequest {
            expected_triage_rev: 6,
            parked: Some(false),
            cluster: Some(Some("mobile".into())),
            waiting_on: Some(BTreeSet::from([SessionId::from("sess-2")])),
        },
    ];
    assert_or_write_fixture("triage_patch_variants.json", &triage_variants);

    let cas_outcomes = serde_json::json!({
        "applied": { "outcome": CasOutcome::Applied },
        "conflict": { "outcome": CasOutcome::Conflict },
        "gone": { "outcome": CasOutcome::Gone },
    });
    assert_or_write_fixture("cas_outcomes.json", &cas_outcomes);

    let btw_trace = serde_json::json!({
        "requests": [
            BtwActionRequest::NewTab { model_id: Some("antigravity/gemini-2.5-pro".into()) },
            BtwActionRequest::SelectTab { tab_id: "btw-1".into() },
            BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "Verify remote filtering.".into(),
                attachments: vec![AttachmentPayload {
                    filename: "note.txt".into(),
                    mime_type: "text/plain".into(),
                    base64_data: "aGVsbG8=".into(),
                }],
            },
            BtwActionRequest::AbortTab { tab_id: "btw-1".into() },
            BtwActionRequest::SummarizeTab { tab_id: "btw-1".into() },
            BtwActionRequest::PromoteTab { tab_id: "btw-1".into() },
            BtwActionRequest::ClearTab { tab_id: "btw-1".into() },
            BtwActionRequest::CloseTab { tab_id: "btw-1".into() },
        ],
        "response": BtwActionResponse {
            tabs: detail.btw_tabs.clone(),
            active_tab: Some("btw-1".into()),
            promoted_session: None,
            summary_text: Some("Remote bootstrap strips web_chats.".into()),
        },
        "delta": HubEnvelope {
            hub_epoch: 9,
            seq: 30,
            payload: HubPayload::BtwDelta {
                session_id: "sess-1".into(),
                tab_id: "btw-1".into(),
                message_id: "btw-a1".into(),
                text_delta: "Yes, bootstrap_remote passes include_web_chats=false.".into(),
                thought_delta: Some("Checking sse.rs:97.".into()),
                tool_call: None,
                done: true,
            },
        },
    });
    assert_or_write_fixture("btw_trace.json", &btw_trace);

    let dialogs_elicitations = serde_json::json!({
        "send_prompt": SendPromptRequest {
            client_msg_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            text: "Ship it".into(),
            delivery: PromptDelivery::SteerInterrupt,
            attachments: Vec::new(),
        },
        "dialog_reply": DialogReplyRequest { choice: "allow_once".into() },
        "toast_reply": ActionReplyRequest {
            action_id: "undo".into(),
            undo_token: Some("undo-tok-7".into()),
        },
        "elicitation_request": sample_elicitation(),
        "elicitation_replies": [
            ElicitationReplyRequest {
                action: ElicitationReplyAction::Accept,
                values: BTreeMap::from([
                    ("host".into(), serde_json::json!("archlinux.tail2deb33.ts.net")),
                    ("port".into(), serde_json::json!(9443)),
                    ("verify_tls".into(), serde_json::json!(true)),
                    ("abis".into(), serde_json::json!(["arm64-v8a"])),
                ]),
            },
            ElicitationReplyRequest {
                action: ElicitationReplyAction::Decline,
                values: BTreeMap::new(),
            },
            ElicitationReplyRequest {
                action: ElicitationReplyAction::Cancel,
                values: BTreeMap::new(),
            },
        ],
        "folders": [
            FolderCandidateDto {
                cwd: "/home/segfawlt/Projects/gravityzilla".into(),
                display_path: "~/Projects/gravityzilla".into(),
                name: "gravityzilla".into(),
                source: FolderSourceDto::ProjectRoot,
                session_count: 2,
                last_modified_ms: 1_767_000_050_000,
                recent_titles: vec!["Refactor remote TCP router".into()],
                markers: vec![".git".into(), "Cargo.toml".into()],
            }
        ],
        "launch_actions": [
            LaunchCwdAction::KeepBootstrap,
            LaunchCwdAction::ActivateExisting("sess-1".into()),
            LaunchCwdAction::CreateIn {
                cwd: "/home/segfawlt/Projects/gravityzilla".into(),
                archive_idle_home_id: Some("sess-0".into()),
            },
        ],
    });
    assert_or_write_fixture("dialogs_elicitations.json", &dialogs_elicitations);
}
