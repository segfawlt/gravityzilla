pub mod app;
pub mod client;
pub mod commands;
pub mod render;
pub mod terminal_io;
pub mod theme;

#[cfg(test)]
mod tests {
    use super::app::{ActiveOverlay, App, FocusPane, RightDockMode};
    use super::client::{HubClient, find_sse_event_boundary, parse_sse_envelope};
    use super::render;
    use agy_core::types::{
        BtwTab, ChatMessage, DiagAlert, EffortLevel, GitSummary, HubEnvelope, HubPayload,
        MarginOutcome, MarginSummary, MarginTake, MessageRole, ModelEntry, PermissionMode,
        PlanStep, QuotaBucket, QuotaGroup, QuotaSnapshot, SessionDetail, SessionPhase,
        SessionSummary, ToastAction, ToastRecord, ToastSeverity, UsedCategory, UsedItem,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeMap;

    fn buffer_to_string(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn sample_session(
        id: &str,
        slot: usize,
        title: &str,
        phase: SessionPhase,
        started_work_at_ms: Option<u64>,
    ) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            slot_number: slot,
            title: title.to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/gravityzilla".to_string(),
            parent_id: None,
            phase,
            started_work_at_ms,
            updated_at_ms: 100_000,
            message_count: 2,
            touched: true,
            archived: false,
            model_id: "orchestrator-carbon".to_string(),
            model_name: "Orchestrator (Carbon)".to_string(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::High,
            mode: PermissionMode::Default,
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 4200,
            max_context_tokens: 350_000,
            git: GitSummary {
                branch: Some("feat/layer2-rust".to_string()),
                ..Default::default()
            },
            margin: MarginSummary {
                topic: Some("Rust Layer 2".to_string()),
                ask: Some("Fix Ghostty bugs".to_string()),
                diag_ok: true,
                watchdog_ok: true,
                ..Default::default()
            },
            last_message_preview: Some("Latest prose line".to_string()),
            ..Default::default()
        }
    }

    fn sample_quota() -> QuotaSnapshot {
        QuotaSnapshot {
            groups: vec![
                QuotaGroup {
                    key: "gemini".to_string(),
                    name: "Gemini".to_string(),
                    short_name: "Gemini".to_string(),
                    buckets: vec![QuotaBucket {
                        id: "wk".to_string(),
                        window: "weekly".to_string(),
                        remaining_pct: 18,
                        reset_at_ms: Some(1_000_000 + 7_200_000),
                    }],
                },
                QuotaGroup {
                    key: "claude".to_string(),
                    name: "Claude".to_string(),
                    short_name: "Claude".to_string(),
                    buckets: vec![QuotaBucket {
                        id: "wk".to_string(),
                        window: "weekly".to_string(),
                        remaining_pct: 64,
                        reset_at_ms: Some(1_000_000 + 86_400_000),
                    }],
                },
            ],
            fetched_at_ms: 1_000_000,
        }
    }

    #[test]
    fn scroll_pill_occupies_dedicated_gutter_without_overwriting_prose() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        let messages: Vec<ChatMessage> = (0..18)
            .map(|i| ChatMessage {
                id: format!("m{i}"),
                role: MessageRole::Assistant,
                text: format!("UNIQUE_TRANSCRIPT_LINE_{i}"),
                thought: None,
                created_at_ms: 1_000,
                tool_calls: Vec::new(),
                is_recovered: false,
            })
            .collect();
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages,
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        app.scroll_offset_from_bottom = 2;

        let mut term = Terminal::new(TestBackend::new(120, 22)).unwrap();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let screen = buffer_to_string(&term);

        assert!(screen.contains("Jump to latest message"));
        assert!(!screen.contains("Ctrl+"));
        assert!(screen.contains("UNIQUE_TRANSCRIPT_LINE_15"));
        let pill_line = screen
            .lines()
            .find(|l| l.contains("Jump to latest message"))
            .unwrap();
        assert!(!pill_line.contains("UNIQUE_TRANSCRIPT_LINE_"));

        app.leader_pinned = true;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let leader_screen = buffer_to_string(&term);
        assert!(leader_screen.contains("Ctrl+End"));
    }

    #[test]
    fn right_hud_attributes_background_worker_slot_against_aborted_active_session() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let active_aborted = sample_session("s1", 1, "Aborted chat", SessionPhase::Aborted, None);
        let bg_worker = sample_session(
            "s6",
            6,
            "Background compile",
            SessionPhase::Working,
            Some(1_000_000 - 110_000),
        );
        app.sessions = vec![active_aborted.clone(), bg_worker];
        app.quota = sample_quota();
        app.apply_session_detail(SessionDetail {
            summary: active_aborted,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let screen = buffer_to_string(&term);

        assert!(screen.contains("× aborted"));
        assert!(screen.contains("#6 working · 1m 50s · d✓ · w✓"));
        assert!(!screen.contains("#1 working"));
    }

    #[test]
    fn quota_hud_stays_pinned_across_margin_btw_and_fullscreen_btw() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        app.sessions = vec![s1.clone()];
        app.quota = sample_quota();
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: vec![BtwTab {
                id: "btw-1".into(),
                index: 1,
                model_name: "Orchestrator".into(),
                messages: vec![ChatMessage {
                    id: "b1".into(),
                    role: MessageRole::Assistant,
                    text: "Side chat answer".into(),
                    thought: None,
                    created_at_ms: 1_000,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                }],
                working: false,
                queued_prompts: Vec::new(),
            }],
            active_btw_tab: Some("btw-1".into()),
        });

        app.right_dock_mode = RightDockMode::Btw;
        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let dock_screen = buffer_to_string(&term);
        assert!(dock_screen.contains("Side chat answer"));
        assert!(dock_screen.contains("Gemini wk  18% 2h"));
        assert!(dock_screen.contains("Claude wk  64% 1d"));

        app.fullscreen_btw = true;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let full_screen = buffer_to_string(&term);
        assert!(full_screen.contains("/BTW FULLSCREEN"));
        assert!(full_screen.contains("Gemini wk  18% 2h"));
        assert!(full_screen.contains("Claude wk  64% 1d"));
    }

    #[test]
    fn responsive_toast_collapse_overlays_and_client_guards() {
        assert!(HubClient::from_url("https://arch.tail.ts.net:9443").is_err());
        assert!(HubClient::from_url("http://127.0.0.1:9753").is_ok());

        let env = HubEnvelope {
            hub_epoch: 3,
            seq: 9,
            payload: HubPayload::SessionRemoved {
                session_id: "s9".into(),
            },
        };
        let wire = format!(
            ": keepalive\r\nid: 3:9\r\ndata: {}\r\n\r\ntrailing",
            serde_json::to_string(&env).unwrap()
        );
        let (end, dlen) = find_sse_event_boundary(wire.as_bytes()).unwrap();
        assert_eq!(dlen, 4);
        assert_eq!(parse_sse_envelope(&wire[..end]), Some(env));

        let mut app = App::new("/tmp/gravityzilla".to_string());
        let s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        app.sessions = vec![s1.clone()];
        app.quota = sample_quota();
        app.models = vec![ModelEntry {
            id: "orchestrator-carbon".into(),
            name: "Orchestrator (Carbon)".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Medium, EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            ..Default::default()
        }];
        app.active_toasts.push(ToastRecord {
            id: "t1".into(),
            dedupe_key: None,
            session_id: None,
            severity: ToastSeverity::ActionRequired,
            title: "Permission needed".into(),
            body: "Allow fs write".into(),
            progress_pct: None,
            repeat_count: 2,
            actions: Vec::new(),
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            expires_at_ms: None,
            resolved: false,
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut short_term = Terminal::new(TestBackend::new(90, 14)).unwrap();
        short_term
            .draw(|f| render::render(f, &app, 1_000_000))
            .unwrap();
        let short_screen = buffer_to_string(&short_term);
        assert!(short_screen.contains("[1 alerts]"));
        assert!(!short_screen.contains("Alt+I"));

        app.open_switcher("", 1_000_000);
        assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);
        let mut wide_term = Terminal::new(TestBackend::new(125, 28)).unwrap();
        wide_term
            .draw(|f| render::render(f, &app, 1_000_000))
            .unwrap();
        assert!(buffer_to_string(&wide_term).contains("Switch session"));

        app.open_model_picker();
        assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
        wide_term
            .draw(|f| render::render(f, &app, 1_000_000))
            .unwrap();
        let picker_screen = buffer_to_string(&wide_term);
        assert!(picker_screen.contains("ACTIVE · Gemini"));
        assert!(picker_screen.contains("[█░░░░░░░░░]  18%"));
    }

    #[test]
    fn default_workspace_screen_has_zero_visible_shortcuts_until_leader_or_focus() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let mut s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        let mut used_details = BTreeMap::new();
        used_details.insert(
            "skills".to_string(),
            UsedCategory {
                count: 2,
                agent_count: 1,
                items: vec![
                    UsedItem {
                        name: "rust".to_string(),
                        paste_path: Some("/skills/rust".to_string()),
                    },
                    UsedItem {
                        name: "tui".to_string(),
                        paste_path: None,
                    },
                ],
            },
        );
        used_details.insert(
            "files".to_string(),
            UsedCategory {
                count: 3,
                agent_count: 0,
                items: vec![UsedItem {
                    name: "render.rs".to_string(),
                    paste_path: None,
                }],
            },
        );
        s1.margin.used_details = used_details;
        app.sessions = vec![s1.clone()];
        app.quota = sample_quota();
        app.active_toasts.push(ToastRecord {
            id: "toast-1".into(),
            dedupe_key: None,
            session_id: Some("s1".into()),
            severity: ToastSeverity::ActionRequired,
            title: "Approval needed".into(),
            body: "Run tests".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![
                ToastAction {
                    id: "allow".into(),
                    label: "Allow".into(),
                    hotkey_hint: Some("a".into()),
                    dialog_request_id: None,
                    undo_token: None,
                },
                ToastAction {
                    id: "deny".into(),
                    label: "Deny".into(),
                    hotkey_hint: Some("d".into()),
                    dialog_request_id: None,
                    undo_token: None,
                },
            ],
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            expires_at_ms: None,
            resolved: false,
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        app.scroll_offset_from_bottom = 1;

        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let default_screen = buffer_to_string(&term);

        assert!(!default_screen.contains("Alt+"));
        assert!(!default_screen.contains("Ctrl+"));
        for n in 1..=7 {
            assert!(
                !default_screen.contains(&format!("[{n}]")),
                "unexpected [{n}] badge on default screen"
            );
        }
        assert!(default_screen.contains("[Allow]"));
        assert!(default_screen.contains("[Deny]"));
        assert!(!default_screen.contains("[Allow:a]"));
        assert!(!default_screen.contains("[Deny:d]"));

        // Empty session screen also stays shortcut-free.
        let empty_app = App::new("/tmp/gravityzilla".to_string());
        term.draw(|f| render::render(f, &empty_app, 1_000_000))
            .unwrap();
        let empty_screen = buffer_to_string(&term);
        assert!(empty_screen.contains("No active session"));
        assert!(!empty_screen.contains("Alt+"));
        assert!(!empty_screen.contains("Ctrl+"));

        // Focusing RightDock Margin reveals [1]..[N] prefixes on USED rows.
        app.focus = FocusPane::RightDock;
        app.right_dock_mode = RightDockMode::Margin;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let focused_margin_screen = buffer_to_string(&term);
        assert!(focused_margin_screen.contains("[1]"));
        assert!(!focused_margin_screen.contains("Alt+"));

        // Pinning leader reveals key hints on header, scroll pill, and toast actions.
        app.focus = FocusPane::CenterComposer;
        app.leader_pinned = true;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let leader_screen = buffer_to_string(&term);
        assert!(leader_screen.contains("Alt+S"));
        assert!(leader_screen.contains("Ctrl+End"));
        assert!(leader_screen.contains("[Allow:a]"));
    }

    #[test]
    fn margin_overview_slack_allocation_take_icons_and_new_modals() {
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let mut s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        let mut used_details = BTreeMap::new();
        used_details.insert(
            "files".to_string(),
            UsedCategory {
                count: 1,
                agent_count: 1,
                items: vec![UsedItem {
                    name: "rust".to_string(),
                    paste_path: Some("/skills/rust".to_string()),
                }],
            },
        );
        s1.margin = MarginSummary {
            topic: Some("Primary topic".to_string()),
            topics: vec![
                "Primary topic".to_string(),
                "Secondary topic".to_string(),
                "Third topic".to_string(),
            ],
            ask: Some("Audit margin layout".to_string()),
            wants: Some("Zero shortcuts by default".to_string()),
            take: Some(MarginTake {
                stance: "pushback".to_string(),
                label: "Keep strict caps".to_string(),
                why: Some("Prevents clipping".to_string()),
            }),
            steps: vec![
                PlanStep {
                    text: "Inspect spec".to_string(),
                    status: "done".to_string(),
                },
                PlanStep {
                    text: "Render overview".to_string(),
                    status: "doing".to_string(),
                },
                PlanStep {
                    text: "Verify tests".to_string(),
                    status: "pending".to_string(),
                },
            ],
            outcome: Some(MarginOutcome {
                kind: "done".to_string(),
                mark: "✓".to_string(),
                label: "Verified".to_string(),
                summary: Some("All checks green".to_string()),
                has_follow_up_pause: false,
            }),
            used_details,
            diag_enabled: true,
            diag_ok: false,
            diag_errors: 1,
            diag_items: vec![DiagAlert {
                file: "render.rs".to_string(),
                summary: "unused var".to_string(),
            }],
            watchdog_enabled: true,
            watchdog_ok: false,
            watchdog_status: Some("stalled".to_string()),
            watchdog_alert: Some("idle > 60s".to_string()),
            elapsed_ms: Some(12_000),
            ..Default::default()
        };
        app.sessions = vec![s1.clone()];
        app.quota = sample_quota();
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let screen = buffer_to_string(&term);

        // Slack-allocated Margin labels & TAKE pushback icon.
        assert!(screen.contains("TOPIC"));
        assert!(screen.contains("ASK"));
        assert!(screen.contains("TAKE"));
        assert!(screen.contains("PLAN"));
        assert!(screen.contains("RES"));
        assert!(screen.contains("USED"));
        assert!(screen.contains("show all"));
        assert!(screen.contains("!") || screen.contains("Keep strict caps"));
        assert!(screen.contains("Inspect spec"));
        assert!(screen.contains("All checks green"));
        assert!(screen.contains("render.rs"));

        // Verify TopicsModal renders cleanly.
        app.overlay = ActiveOverlay::TopicsModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let topics_screen = buffer_to_string(&term);
        assert!(topics_screen.contains("Secondary topic"));

        // Verify UsedModal renders cleanly.
        app.overlay = ActiveOverlay::UsedModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let used_screen = buffer_to_string(&term);
        assert!(used_screen.contains("rust"));

        // Verify RenameModal renders cleanly.
        app.overlay = ActiveOverlay::RenameModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let rename_screen = buffer_to_string(&term);
        assert!(rename_screen.to_lowercase().contains("rename"));

        // Verify ConfirmDeleteSession renders cleanly.
        app.overlay = ActiveOverlay::ConfirmDeleteSession;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let del_screen = buffer_to_string(&term);
        assert!(del_screen.to_lowercase().contains("delete"));
    }
}
