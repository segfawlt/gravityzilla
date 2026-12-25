pub mod app;
pub mod client;
pub mod commands;
pub mod markdown;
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
                        disabled: false,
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
                        disabled: false,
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
        assert!(picker_screen.contains("Model & Reasoning Effort"));
        assert!(picker_screen.contains("Usage"));
        assert!(picker_screen.contains("18%"));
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

        let empty_app = App::new("/tmp/gravityzilla".to_string());
        term.draw(|f| render::render(f, &empty_app, 1_000_000))
            .unwrap();
        let empty_screen = buffer_to_string(&term);
        assert!(empty_screen.contains("No active session"));
        assert!(!empty_screen.contains("Alt+"));
        assert!(!empty_screen.contains("Ctrl+"));

        app.focus = FocusPane::RightDock;
        app.right_dock_mode = RightDockMode::Margin;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let focused_margin_screen = buffer_to_string(&term);
        assert!(focused_margin_screen.contains("[1]"));
        assert!(!focused_margin_screen.contains("Alt+"));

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

        app.overlay = ActiveOverlay::TopicsModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let topics_screen = buffer_to_string(&term);
        assert!(topics_screen.contains("Secondary topic"));

        app.overlay = ActiveOverlay::UsedModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let used_screen = buffer_to_string(&term);
        assert!(used_screen.contains("rust"));

        app.overlay = ActiveOverlay::RenameModal;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let rename_screen = buffer_to_string(&term);
        assert!(rename_screen.to_lowercase().contains("rename"));

        app.overlay = ActiveOverlay::ConfirmDeleteSession;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let del_screen = buffer_to_string(&term);
        assert!(del_screen.to_lowercase().contains("delete"));
    }

    fn render_to_string(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            if y + 1 < buf.area.height {
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn rounded_modal_and_toast_borders_composer_frame_and_two_line_statusline() {
        use agy_core::types::BootstrapResponse;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let key_ev = |code, modifiers| KeyEvent::new(code, modifiers);
        let mut app = App::new("/tmp".to_string());
        let mut s1 = sample_session("s-1", 1, "Alpha", SessionPhase::Idle, None);
        s1.margin.playwright_enabled = true;
        s1.model_locked_by = Some("user".to_string());

        let toast = ToastRecord {
            id: "t-1".to_string(),
            dedupe_key: None,
            session_id: Some("s-1".to_string()),
            severity: ToastSeverity::Info,
            title: "Build ready".to_string(),
            body: "All checks green".to_string(),
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: 100,
            updated_at_ms: 100,
            expires_at_ms: None,
            resolved: false,
        };

        app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 1,
            snapshot_seq: 1,
            sessions: vec![s1.clone()],
            active_session_id: Some("s-1".to_string()),
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: vec![toast],
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            config: agy_core::pi_config::PiAgyConfig::default(),
            saved_model_efforts: Default::default(),
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let backend = TestBackend::new(120, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render::render(f, &app, 150)).unwrap();

        let screen = render_to_string(&terminal);
        assert!(screen.contains("╭─"), "expected rounded toast top border");
        assert!(screen.contains('╰'), "expected rounded toast bottom-left corner");
        assert!(screen.contains('╯'), "expected rounded toast bottom-right corner");

        let buf = terminal.backend().buffer();
        let transcript_y = app.ui_cache.borrow().pane_rects[1].y;
        let toast_title_y = (0..buf.area.height)
            .find(|&y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .contains("Build ready")
            })
            .expect("toast title must be rendered");
        assert!(
            toast_title_y > transcript_y,
            "toast must be inset below transcript top edge"
        );

        let rows: Vec<String> = screen.lines().map(str::to_string).collect();
        let status_tail = rows[rows.len() - 2..].join("\n");
        assert!(status_tail.contains("? for shortcuts"));
        assert!(status_tail.contains("│ pw: ON"));
        assert!(!status_tail.contains("Alt+"));
        assert!(!status_tail.contains("Ctrl+"));
        assert!(
            rows.iter().filter(|r| r.contains("────")).count() >= 2,
            "expected top and bottom composer rules"
        );

        for ch in "hello world".chars() {
            app.handle_key(key_ev(KeyCode::Char(ch), KeyModifiers::NONE), 200);
        }
        app.handle_key(key_ev(KeyCode::Esc, KeyModifiers::NONE), 210);
        terminal.draw(|f| render::render(f, &app, 210)).unwrap();
        assert!(render_to_string(&terminal).contains("[NORMAL]"));

        app.handle_key(key_ev(KeyCode::Char('v'), KeyModifiers::NONE), 220);
        terminal.draw(|f| render::render(f, &app, 220)).unwrap();
        assert!(render_to_string(&terminal).contains("[VISUAL]"));

        app.open_model_picker();
        terminal.draw(|f| render::render(f, &app, 230)).unwrap();
        let picker_screen = render_to_string(&terminal);
        assert!(picker_screen.contains("Model & Reasoning Effort"));
        assert!(picker_screen.contains("Search: press / to filter"));
        assert!(picker_screen.contains('╭'));
        assert!(picker_screen.contains('├'));
        assert!(picker_screen.contains('┤'));
        assert!(picker_screen.contains('╰'));
        assert!(picker_screen.contains('╯'));

        let mut small_term = Terminal::new(TestBackend::new(90, 12)).unwrap();
        small_term.draw(|f| render::render(f, &app, 240)).unwrap();
        assert!(render_to_string(&small_term).contains("Search: press / to filter"));

        app.handle_key(key_ev(KeyCode::Esc, KeyModifiers::NONE), 250);
        let mut short_term = Terminal::new(TestBackend::new(100, 12)).unwrap();
        short_term.draw(|f| render::render(f, &app, 250)).unwrap();
        let short_rows: Vec<String> = render_to_string(&short_term)
            .lines()
            .map(str::to_string)
            .collect();
        assert!(short_rows.last().unwrap().contains("? for shortcuts"));
    }

    #[test]
    fn inner_margins_keep_sgr_drag_copy_code_copy_details_and_dock_tabs_aligned() {
        use super::app::{HubCommand, RightDockTabHit};
        use agy_core::types::{BootstrapResponse, BtwActionRequest};
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut app = App::new("/tmp".to_string());
        let s1 = sample_session("s-1", 1, "Alpha", SessionPhase::Idle, None);
        let msg = ChatMessage {
            id: "m-1".to_string(),
            role: MessageRole::Assistant,
            text: "Intro\n```rust\nlet x = 42;\n```\n<details><summary>Trace log</summary>\nhidden detail payload\n</details>".to_string(),
            thought: None,
            created_at_ms: 100,
            tool_calls: Vec::new(),
            is_recovered: false,
        };
        app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 1,
            snapshot_seq: 1,
            sessions: vec![s1.clone()],
            active_session_id: Some("s-1".to_string()),
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: Vec::new(),
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            config: agy_core::pi_config::PiAgyConfig::default(),
            saved_model_efforts: Default::default(),
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: vec![msg],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut terminal = Terminal::new(TestBackend::new(130, 30)).unwrap();
        terminal.draw(|f| render::render(f, &app, 200)).unwrap();

        let slots = render::split_workspace_v6(
            ratatui::layout::Rect::new(0, 0, 130, 30),
            app.show_left_sidebar,
            app.show_right_dock,
            app.right_dock_mode,
            false,
        );
        let cache = app.ui_cache.borrow().clone();
        assert_eq!(cache.pane_rects[0].x, 1);
        assert_eq!(cache.pane_rects[1].x, slots.center.x + 1);
        assert_eq!(cache.pane_rects[2].x, slots.right.unwrap().x + 1);

        let (code_hb, _) = cache.code_copy_hitboxes[0].clone();
        let copy_cmds = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: code_hb.x,
            row: code_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            copy_cmds,
            vec![HubCommand::CopyOsc52("let x = 42;".to_string())]
        );

        let (det_hb, _, _) = cache.details_hitboxes[0].clone();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: det_hb.x,
            row: det_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        terminal.draw(|f| render::render(f, &app, 210)).unwrap();
        assert!(render_to_string(&terminal).contains("hidden detail payload"));

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: det_hb.x,
            row: det_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        terminal.draw(|f| render::render(f, &app, 220)).unwrap();
        assert!(!render_to_string(&terminal).contains("hidden detail payload"));

        let center = app.ui_cache.borrow().pane_rects[1];
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: center.x,
            row: center.y,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: center.x + 10,
            row: center.y,
            modifiers: KeyModifiers::NONE,
        });
        let drag_cmds = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: center.x + 10,
            row: center.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(
            matches!(drag_cmds.as_slice(), [HubCommand::CopyOsc52(s)] if !s.is_empty() && !s.contains('│'))
        );

        let dock_hits = app.ui_cache.borrow().dock_tab_hitboxes.clone();
        assert!(dock_hits
            .iter()
            .any(|(_, h)| matches!(h, RightDockTabHit::Overview)));
        assert!(dock_hits
            .iter()
            .any(|(_, h)| matches!(h, RightDockTabHit::Btw)));
        let (new_tab_hb, _) = dock_hits
            .iter()
            .find(|(_, h)| matches!(h, RightDockTabHit::NewBtwTab))
            .expect("missing [+] NewBtwTab hitbox")
            .clone();
        let tab_cmds = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: new_tab_hb.x,
            row: new_tab_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.right_dock_mode, RightDockMode::Btw);
        assert!(tab_cmds.iter().any(|c| matches!(
            c,
            HubCommand::BtwAction {
                req: BtwActionRequest::NewTab { model_id: None },
                ..
            }
        )));
    }

    #[test]
    fn responsive_v6_layout_leader_rail_btw_equal_split_inline_quota_and_card_tints() {
        use agy_core::types::BootstrapResponse;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::layout::Rect;

        let key_ev = |code, modifiers| KeyEvent::new(code, modifiers);
        let base_area = Rect::new(0, 0, 120, 28);
        let legacy = render::split_workspace(base_area, true, true);
        let v6 = render::split_workspace_v6(base_area, true, true, RightDockMode::Margin, false);
        assert_eq!(legacy.left, v6.left);
        assert_eq!(legacy.left_rule, v6.left_rule);
        assert_eq!(legacy.center, v6.center);
        assert_eq!(legacy.right_rule, v6.right_rule);
        assert_eq!(legacy.right, v6.right);

        let btw_slots = render::split_workspace_v6(
            Rect::new(0, 0, 140, 28),
            true,
            true,
            RightDockMode::Btw,
            false,
        );
        assert!(
            (btw_slots.center.width as i16 - btw_slots.right.unwrap().width as i16).abs() <= 1
        );

        let mut app = App::new("/tmp".to_string());
        let mut s_active = sample_session("s-1", 1, "Active", SessionPhase::Idle, None);
        s_active.unread_done = true;
        s_active.margin.used_details.insert(
            "edits".to_string(),
            UsedCategory {
                count: 3,
                agent_count: 0,
                items: vec![UsedItem {
                    name: "main.rs".to_string(),
                    paste_path: Some("main.rs".to_string()),
                }],
            },
        );
        let mut s_inactive = sample_session("s-2", 2, "DoneBg", SessionPhase::Idle, None);
        s_inactive.unread_done = true;

        app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 1,
            snapshot_seq: 1,
            sessions: vec![s_active.clone(), s_inactive],
            active_session_id: Some("s-1".to_string()),
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: sample_quota(),
            active_toasts: Vec::new(),
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            config: agy_core::pi_config::PiAgyConfig::default(),
            saved_model_efforts: Default::default(),
        });
        app.apply_session_detail(SessionDetail {
            summary: s_active,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let (cat, count, _, _) = app.canonical_used_row_summary(0);
        assert_eq!(cat, "files");
        assert!(count >= 3);

        let mut wide_term = Terminal::new(TestBackend::new(140, 28)).unwrap();
        wide_term.draw(|f| render::render(f, &app, 200)).unwrap();
        let active_hb = app
            .ui_cache
            .borrow()
            .left_card_hitboxes
            .iter()
            .find(|(_, idx)| *idx == 0)
            .unwrap()
            .0;
        let inactive_hb = app
            .ui_cache
            .borrow()
            .left_card_hitboxes
            .iter()
            .find(|(_, idx)| *idx == 1)
            .unwrap()
            .0;
        assert_eq!(
            wide_term.backend().buffer()[(active_hb.x, active_hb.y)].bg,
            app.theme.active_card_style().bg.unwrap()
        );
        assert_eq!(
            wide_term.backend().buffer()[(inactive_hb.x, inactive_hb.y)].bg,
            app.theme
                .card_tint_style(Some(ToastSeverity::Success))
                .bg
                .unwrap()
        );

        app.handle_key(key_ev(KeyCode::Char(' '), KeyModifiers::ALT), 210);
        assert_eq!(app.overlay, ActiveOverlay::Leader);
        let leader_slots = render::split_workspace_v6(
            Rect::new(0, 0, 140, 28),
            true,
            true,
            app.right_dock_mode,
            true,
        );
        assert!(leader_slots.far_right.is_some());
        assert!(app.show_left_sidebar);
        wide_term.draw(|f| render::render(f, &app, 210)).unwrap();
        assert!(render_to_string(&wide_term).contains("LEADER"));

        let mut narrow_leader = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let narrow_slots = render::split_workspace_v6(
            Rect::new(0, 0, 90, 24),
            true,
            true,
            app.right_dock_mode,
            true,
        );
        assert!(narrow_slots.far_right.is_none());
        narrow_leader.draw(|f| render::render(f, &app, 220)).unwrap();
        assert!(render_to_string(&narrow_leader).contains("Leader (Alt+Space)"));

        app.handle_key(key_ev(KeyCode::Char('?'), KeyModifiers::NONE), 230);
        assert!(app.leader_pinned);
        assert_eq!(app.overlay, ActiveOverlay::None);
        for ch in ['s', 'p', '1'] {
            app.handle_key(key_ev(KeyCode::Char(ch), KeyModifiers::NONE), 240);
        }
        assert_eq!(app.editor.text(), "sp1");

        let mut quota_tall = Terminal::new(TestBackend::new(72, 20)).unwrap();
        quota_tall.draw(|f| render::render(f, &app, 250)).unwrap();
        assert!(render_to_string(&quota_tall).contains("18%"));

        let mut quota_short = Terminal::new(TestBackend::new(72, 14)).unwrap();
        quota_short.draw(|f| render::render(f, &app, 250)).unwrap();
        assert!(!render_to_string(&quota_short).contains("18%"));
    }

    #[test]
    fn strips_ansi_in_titles_and_toasts_fits_center_header_and_aligns_leader_rule() {
        use agy_core::types::BootstrapResponse;
        use ratatui::layout::Rect;

        let mut app = App::new("/tmp".to_string());
        let long_title = format!(
            "\x1b[31m\x1b]0;INJECTED_OSC\x07{}\x1b[0m",
            "VeryLongSessionTitleSegment".repeat(4)
        );
        let mut s1 = sample_session("s-1", 1, &long_title, SessionPhase::Idle, None);
        s1.model_id = "gemini-helium".to_string();
        s1.model_name = "Gemini Helium".to_string();
        s1.margin.topic = Some("\x1b[32mCleanTopic\x1b[0m".to_string());
        let toast = ToastRecord {
            id: "t-ansi".to_string(),
            dedupe_key: None,
            session_id: Some("s-1".to_string()),
            severity: ToastSeverity::Warning,
            title: "\x1b[33mAlertTitle\x1b[0m".to_string(),
            body: "\x1b[2JBodyPayload".to_string(),
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: 100,
            updated_at_ms: 100,
            expires_at_ms: None,
            resolved: false,
        };
        app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 1,
            snapshot_seq: 1,
            sessions: vec![s1.clone()],
            active_session_id: Some("s-1".to_string()),
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: vec![toast],
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            config: agy_core::pi_config::PiAgyConfig::default(),
            saved_model_efforts: Default::default(),
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });
        app.leader_pinned = true;

        let mut term = Terminal::new(TestBackend::new(140, 28)).unwrap();
        term.draw(|f| render::render(f, &app, 300)).unwrap();
        let screen = render_to_string(&term);
        assert!(!screen.contains('\x1b'));
        assert!(!screen.contains("INJECTED_OSC"));
        assert!(screen.contains("CleanTopic"));
        assert!(screen.contains("AlertTitle"));
        assert!(screen.contains("BodyPayload"));

        let slots = render::split_workspace_v6(
            Rect::new(0, 0, 140, 28),
            app.show_left_sidebar,
            app.show_right_dock,
            app.right_dock_mode,
            true,
        );
        let buf = term.backend().buffer();
        let center_header: String = (slots.center.x..slots.center.x + slots.center.width)
            .map(|x| buf[(x, 0)].symbol())
            .collect();
        assert!(
            center_header.contains("(high)"),
            "center header clipped effort suffix: {center_header}"
        );

        let fr_rule = slots.far_right_rule.expect("expected far_right_rule");
        let fr = slots.far_right.expect("expected far_right");
        assert_eq!(buf[(fr_rule.x, 1)].symbol(), "│");
        assert_eq!(buf[(fr.x, 1)].symbol(), "─");
        assert_eq!(buf[(fr.x + fr.width - 1, 1)].symbol(), "─");
    }

    #[test]
    fn rf5_model_picker_pi_parity_and_3_tier_below_picker_usage_across_viewports() {
        use agy_core::types::{ProviderKind, ProviderSourceKind};
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let mut s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        s1.model_id = "gemini-helium".into();
        s1.provider_slug = Some("antigravity".into());
        s1.desired_effort = EffortLevel::High;
        s1.effective_effort = EffortLevel::High;
        app.sessions.push(s1);
        app.active_session_id = Some("s1".into());
        app.quota = sample_quota();
        app.models = vec![
            ModelEntry {
                id: "gemini-helium".into(),
                name: "Gemini Helium".into(),
                family: "Gemini".into(),
                supported_efforts: vec![
                    EffortLevel::Low,
                    EffortLevel::Medium,
                    EffortLevel::High,
                    EffortLevel::Xhigh,
                ],
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "gemini-pro-orchestrator-neon".into(),
                name: "Orchestrator (Neon)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "gemini-pro-orchestrator".into(),
                name: "Orchestrator (Carbon)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: Some("gemini".into()),
                leaving_soon: false,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "gemini-4-carbon".into(),
                name: "Gemini 4 Carbon (Tasks)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: None,
                leaving_soon: false,
                provider: ProviderKind::GeminiWebTasks,
                provider_slug: Some("gemini-web".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "gemini-4-neon".into(),
                name: "Gemini 4 Neon (Tasks)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: None,
                leaving_soon: false,
                provider: ProviderKind::GeminiWebTasks,
                provider_slug: Some("gemini-web".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "gemini-helium".into(),
                name: "Gemini Helium (Tasks)".into(),
                family: "Gemini".into(),
                supported_efforts: Vec::new(),
                quota_group_key: None,
                leaving_soon: false,
                provider: ProviderKind::GeminiWebTasks,
                provider_slug: Some("gemini-web".into()),
                provider_source: ProviderSourceKind::Extension,
                default_effort: None,
            },
            ModelEntry {
                id: "deepseek-v4.1-flash-1214-free".into(),
                name: "DeepSeek V4.1 Flash 1214 Free".into(),
                family: "opencode-free".into(),
                supported_efforts: vec![
                    EffortLevel::Minimal,
                    EffortLevel::Low,
                    EffortLevel::Medium,
                    EffortLevel::High,
                ],
                quota_group_key: None,
                leaving_soon: false,
                provider: ProviderKind::External,
                provider_slug: Some("opencode-free".into()),
                provider_source: ProviderSourceKind::ModelsJson,
                default_effort: Some(EffortLevel::Minimal),
            },
        ];
        app.picker
            .model_efforts
            .insert("antigravity/gemini-helium".into(), EffortLevel::High);
        app.picker.model_efforts.insert(
            "opencode-free/deepseek-v4.1-flash-1214-free".into(),
            EffortLevel::Minimal,
        );
        app.open_model_picker();

        let render_at = |w: u16, h: u16| -> String {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
            buffer_to_string(&t)
        };

        let s_120x36 = render_at(120, 36);
        assert!(s_120x36.contains("Model & Reasoning Effort"));
        assert!(s_120x36.contains("7/7"));
        assert!(s_120x36.contains("Search: press / to filter"));
        assert!(s_120x36.contains("antigravity (3)"));
        assert!(s_120x36.contains("gemini-web (3)"));
        assert!(s_120x36.contains("opencode-free (1)"));
        assert!(s_120x36.contains("low"));
        assert!(s_120x36.contains("med"));
        assert!(!s_120x36.contains("medium"));
        assert!(s_120x36.contains("high"));
        assert!(s_120x36.contains("xhigh"));
        assert!(s_120x36.contains("—"));
        assert!(s_120x36.contains("[minimal]"));
        assert!(s_120x36.contains("j/k nav  J/K order  h/l effort  / find  c cfg  Enter  q"));
        assert!(s_120x36.contains("Usage"));
        assert!(s_120x36.contains("18%"));
        assert!(
            !s_120x36
                .lines()
                .filter(|l| l.contains("Orchestrator") || l.contains("DeepSeek"))
                .any(|l| l.contains("18%") || l.contains("100%")),
            "per-row quota text leaked into picker rows"
        );

        let s_80x24 = render_at(80, 24);
        assert!(s_80x24.contains("Usage"));
        assert!(s_80x24.contains("18%"));

        let s_80x18 = render_at(80, 18);
        assert!(!s_80x18.contains("╭Usage") && !s_80x18.contains("╭─ Usage"));
        assert!(s_80x18.contains("18%"));

        let s_50x24 = render_at(50, 24);
        assert!(s_50x24.contains('…'));

        let s_90x12 = render_at(90, 12);
        assert!(!s_90x12.contains("Usage"));
        assert!(!s_90x12.contains("18%"));
    }

    #[test]
    fn rf4_all_nine_surfaces_fill_right_edge_without_copy_spaces() {
        use agy_core::picker_state::PickerConfigTab;
        use agy_core::types::{ElicitField, ElicitFieldKind, ElicitationRequest, SavedAcpSessionEntry};

        let mut app = App::with_home_dir("/tmp".to_string(), Some(std::path::PathBuf::from("/tmp")));
        let mut s1 = sample_session("s1", 1, "Short", SessionPhase::Idle, None);
        s1.cwd = "/tmp".to_string();
        s1.margin.topics = vec!["Topic A".into(), "Topic B".into()];
        s1.margin.used_details.insert(
            "files".to_string(),
            UsedCategory {
                count: 2,
                agent_count: 0,
                items: vec![UsedItem {
                    name: "app.rs".into(),
                    paste_path: Some("crates/agy-tui/src/app.rs".into()),
                }],
            },
        );
        app.sessions = vec![s1.clone()];
        app.active_session_id = Some("s1".into());
        app.models = vec![ModelEntry {
            id: "m1".into(),
            name: "Carbon".into(),
            family: "Gemini".into(),
            provider_slug: Some("antigravity".into()),
            ..Default::default()
        }];
        app.toast_inbox.push(ToastRecord {
            id: "ti1".into(),
            dedupe_key: None,
            session_id: Some("s1".into()),
            severity: ToastSeverity::Info,
            title: "Toast".into(),
            body: "Body".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: 100,
            updated_at_ms: 100,
            expires_at_ms: None,
            resolved: false,
        });
        app.pending_elicitations.push(ElicitationRequest {
            request_id: "el1".into(),
            session_id: "s1".into(),
            toast_id: "t-el1".into(),
            title: "Input".into(),
            message: "Provide name".into(),
            is_url: false,
            url: None,
            fields: vec![ElicitField {
                name: "user".into(),
                label: "User".into(),
                required: true,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            }],
            created_at_ms: 100,
        });
        app.saved_acp_sessions.push(SavedAcpSessionEntry {
            acp_session_id: "acp1".into(),
            title: "Saved".into(),
            cwd: "/tmp/proj".into(),
            updated_at: Some("now".into()),
        });
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let sel_bg = app.theme.selected_style().bg.unwrap();
        let mut term = Terminal::new(TestBackend::new(130, 34)).unwrap();

        // 1. LeftSessions + 4. Margin USED row
        app.focus = FocusPane::LeftSessions;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        {
            let cache = app.ui_cache.borrow();
            assert!(
                cache.pane_lines[0].iter().all(|s| !s.ends_with(' ')),
                "left pane_lines leaked trailing spaces"
            );
            let hb = cache.left_card_hitboxes[0].0;
            assert_eq!(term.backend().buffer()[(hb.x + hb.width - 1, hb.y)].bg, sel_bg);
        }

        app.focus = FocusPane::RightDock;
        app.right_dock_mode = RightDockMode::Margin;
        app.used_cursor_idx = 0;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        {
            let cache = app.ui_cache.borrow();
            assert!(
                cache.pane_lines[2].iter().all(|s| !s.ends_with(' ')),
                "margin pane_lines leaked trailing spaces"
            );
            let r_rect = cache.pane_rects[2];
            let used_y = (r_rect.y..r_rect.y + r_rect.height)
                .find(|&y| {
                    (r_rect.x..r_rect.x + r_rect.width)
                        .map(|x| term.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                        .contains("USED")
                })
                .expect("expected USED row");
            assert_eq!(
                term.backend().buffer()[(r_rect.x + r_rect.width - 1, used_y)].bg,
                sel_bg
            );
        }

        // 2. SessionSwitcher & PickFolder
        app.open_switcher("", 1_000_000);
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let sw_hb = app.ui_cache.borrow().switcher_row_hitboxes[0].0;
        assert_eq!(term.backend().buffer()[(sw_hb.x + sw_hb.width - 1, sw_hb.y)].bg, sel_bg);

        // 3. ModelPicker (Models & Providers tabs)
        app.open_model_picker();
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let mp_hb = app.ui_cache.borrow().picker_row_hitboxes[0].0;
        assert_eq!(term.backend().buffer()[(mp_hb.x + mp_hb.width - 1, mp_hb.y)].bg, sel_bg);

        app.picker_config_mode = true;
        app.picker.config_tab = PickerConfigTab::Providers;
        term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
        let pv_hb = app.ui_cache.borrow().picker_row_hitboxes[0].0;
        assert_eq!(term.backend().buffer()[(pv_hb.x + pv_hb.width - 1, pv_hb.y)].bg, sel_bg);

        // 5..9: ToastInbox, ElicitationModal + HomeDirGuard, TopicsModal, UsedModal, SavedAcpSessions
        for ov in [
            ActiveOverlay::ToastInbox,
            ActiveOverlay::ElicitationModal,
            ActiveOverlay::HomeDirGuard,
            ActiveOverlay::TopicsModal,
            ActiveOverlay::UsedModal,
            ActiveOverlay::SavedAcpSessions,
        ] {
            app.overlay = ov;
            term.draw(|f| render::render(f, &app, 1_000_000)).unwrap();
            let buf = term.backend().buffer();
            let has_full_sel = (0..buf.area.height).any(|y| {
                let sel_cols = (0..buf.area.width).filter(|&x| buf[(x, y)].bg == sel_bg).count();
                sel_cols >= 32
            });
            assert!(has_full_sel, "overlay {ov:?} did not render full-width selected row");
        }
    }

    #[test]
    fn rf5_opencode_chat_and_modals_render_parity() {
        use super::app::HubCommand;
        use agy_core::types::ToolCallView;
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut app = App::with_home_dir(
            "/tmp/home".to_string(),
            Some(std::path::PathBuf::from("/tmp/home")),
        );
        let mut s_empty = sample_session("s-cur", 1, "", SessionPhase::Idle, None);
        s_empty.cwd = "/tmp/home".to_string();
        s_empty.message_count = 0;
        s_empty.touched = false;

        let mut s_done = sample_session("s-done", 2, "Design sandboxed agent", SessionPhase::Idle, None);
        s_done.cwd = "/tmp/home".to_string();
        s_done.updated_at_ms = 10_000_000 - 30 * 60_000;
        s_done.margin.steps = (0..6)
            .map(|i| PlanStep {
                text: format!("Step {i}"),
                status: "done".into(),
            })
            .collect();

        let mut s_abort = sample_session("s-ab", 3, "/q", SessionPhase::Aborted, None);
        s_abort.cwd = "/tmp/home".to_string();
        s_abort.updated_at_ms = 10_000_000 - 3_600_000;

        app.sessions = vec![s_empty.clone(), s_done, s_abort];
        app.active_session_id = Some("s-cur".into());
        app.apply_session_detail(SessionDetail {
            summary: s_empty.clone(),
            messages: vec![
                ChatMessage {
                    id: "u1".into(),
                    role: MessageRole::User,
                    text: "Refactor **TUI** chat".into(),
                    thought: None,
                    created_at_ms: 900_000,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                },
                ChatMessage {
                    id: "a1".into(),
                    role: MessageRole::Assistant,
                    text: "## Plan
- First bullet
```日本語
let ok = true;
```".into(),
                    thought: Some("**Inspecting layout**
Checking margins.".into()),
                    created_at_ms: 910_000,
                    tool_calls: vec![ToolCallView {
                        id: "tc1".into(),
                        kind: "bash".into(),
                        verb_done: "Ran".into(),
                        verb_active: "Running".into(),
                        badge_glyph: "sh".into(),
                        badge_role: String::new(),
                        target: "cargo test".into(),
                        line_range: None,
                        added: 4,
                        removed: 1,
                        status: "failed".into(),
                        error_preview: Some("compile failed on line 9".into()),
                        raw_output: None,
                        expanded: false,
                    }],
                    is_recovered: false,
                },
            ],
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        app.leader_pinned = true;
        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
        term.draw(|f| render::render(f, &app, 10_000_000)).unwrap();
        let screen = buffer_to_string(&term);

        // OpenCode chat elements + KEYS wide rail
        assert!(screen.contains("┃"));
        assert!(screen.contains("+ Thought: Inspecting layout"));
        assert!(screen.contains("✗ Ran [sh] cargo test"));
        assert!(screen.contains("compile failed on line 9"));
        assert!(screen.contains("▣ Default · Orchestrator (Carbon)"));
        assert!(!screen.contains("Orchestrator (Carbon) (medium)"));
        assert!(!screen.contains("Orchestrator (Carbon) · medium"));
        assert!(screen.contains("KEYS · LEADER [PIN]"));
        assert!(screen.contains("ACP & MODEL"));
        assert!(screen.contains("y Copy/Clip"));
        assert!(screen.contains("v View media"));
        let p_hb = app
            .ui_cache
            .borrow()
            .leader_hitboxes
            .iter()
            .find(|(_, ch)| *ch == 'p')
            .expect("missing 'p' hitbox in rendered KEYS rail")
            .0;
        let _ = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: p_hb.x,
            row: p_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
        app.overlay = ActiveOverlay::None;

        // CJK code fence [copy] click copies exact payload
        let copy_hb = app.ui_cache.borrow().code_copy_hitboxes[0].0;
        let cmds = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: copy_hb.x + 1,
            row: copy_hb.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(cmds, vec![HubCommand::CopyOsc52("let ok = true;".into())]);

        // 14-row compact viewport uses 0-row User padding without clipping
        let mut short_term = Terminal::new(TestBackend::new(90, 14)).unwrap();
        short_term.draw(|f| render::render(f, &app, 10_000_000)).unwrap();
        assert!(buffer_to_string(&short_term).contains("? for shortcuts"));

        app.open_switcher("", 10_000_000);
        term.draw(|f| render::render(f, &app, 10_000_000)).unwrap();
        let sw_screen = buffer_to_string(&term);
        assert!(sw_screen.contains("Sessions"));
        assert!(sw_screen.contains("⚠ in ~"));
        assert!(sw_screen.contains("Search: press / to filter"));
        assert!(sw_screen.contains("Opened (1)"));
        assert!(sw_screen.contains("(empty session)"));
        assert!(sw_screen.contains("current"));
        assert!(sw_screen.contains("current folder"));
        assert!(sw_screen.contains("6/6"));
        assert!(sw_screen.contains("30m"));
        assert!(sw_screen.contains("aborted"));
        assert!(sw_screen.contains("Goal"));
        assert!(sw_screen.contains("Tasks"));
        assert!(sw_screen.contains("No Antigravity task data."));
        assert!(sw_screen.contains("o folder"));
    }

    #[test]
    fn multi_window_quota_hud_shows_5h_wk_and_disabled_without_mislabeling() {
        use agy_core::quota::parse_agy_usage_json;

        let now = 1_798_228_066_000u64;
        let raw = r#"{
            "status":"SUCCESS",
            "command":{"data":{"groups":[
                {"name":"Gemini Models","buckets":[
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.851587176322937,"reset_time":"2026-12-27T04:59:59Z"},
                    {"id":"gemini-5h","window":"5h","remaining_fraction":0.7928107380867004,"reset_time":"2026-12-25T22:29:26Z"}
                ]},
                {"name":"Claude and GPT models","buckets":[
                    {"id":"3p-weekly","window":"weekly","remaining_fraction":0,"reset_time":"2026-12-28T21:41:59Z"},
                    {"id":"3p-5h","window":"5h","disabled":true,"remaining_fraction":1}
                ]}
            ]}}
        }"#;
        let mut app = App::new("/tmp/gravityzilla".to_string());
        let s1 = sample_session("s1", 1, "Main", SessionPhase::Idle, None);
        app.sessions = vec![s1.clone()];
        app.quota = parse_agy_usage_json(raw, now).unwrap();
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut wide = Terminal::new(TestBackend::new(160, 26)).unwrap();
        wide.draw(|f| render::render(f, &app, now)).unwrap();
        let wide_screen = buffer_to_string(&wide);
        assert!(wide_screen.contains("5h 79% 2h41m"), "wide:\n{wide_screen}");
        assert!(wide_screen.contains("wk 85% 1d9h"), "wide:\n{wide_screen}");
        assert!(wide_screen.contains("5h off"), "wide:\n{wide_screen}");
        assert!(wide_screen.contains("wk 0% 3d1h"), "wide:\n{wide_screen}");
        assert!(!wide_screen.contains("Gemini wk  79%"));
        assert!(!wide_screen.contains("Claude wk 100%"));
        assert!(!wide_screen.contains("Claude wk  100%"));

        let mut narrow = Terminal::new(TestBackend::new(120, 24)).unwrap();
        narrow.draw(|f| render::render(f, &app, now)).unwrap();
        let narrow_screen = buffer_to_string(&narrow);
        assert!(narrow_screen.contains("5h 79% 2h41m"), "narrow:\n{narrow_screen}");
        assert!(narrow_screen.contains("wk 85% 1d9h"), "narrow:\n{narrow_screen}");
        assert!(narrow_screen.contains("5h off"), "narrow:\n{narrow_screen}");
        assert!(narrow_screen.contains("wk 0% 3d1h"), "narrow:\n{narrow_screen}");

        let mut ultra_narrow = Terminal::new(TestBackend::new(84, 24)).unwrap();
        ultra_narrow.draw(|f| render::render(f, &app, now)).unwrap();
        let ultra_screen = buffer_to_string(&ultra_narrow);
        assert!(ultra_screen.contains("5h 79% 2h"), "ultra:\n{ultra_screen}");
        assert!(ultra_screen.contains("wk 85% 1d"), "ultra:\n{ultra_screen}");
        assert!(ultra_screen.contains("5h off"), "ultra:\n{ultra_screen}");
        assert!(!ultra_screen.contains("Claude wk 100%"), "ultra:\n{ultra_screen}");
    }

    #[test]
    fn live_stream_upserts_tool_calls_reexpands_multi_step_thoughts_and_self_heals() {
        use agy_core::types::ToolCallView;
        use crate::app::{HubCommand, coalesce_batch_commands};

        let mut app = App::new("/tmp/gravityzilla".to_string());
        app.hub_epoch = 1;
        let s1 = sample_session("s1", 1, "Main", SessionPhase::Working, None);
        app.sessions = vec![s1.clone()];
        app.apply_session_detail(SessionDetail {
            summary: s1,
            messages: Vec::new(),
            btw_tabs: Vec::new(),
            active_btw_tab: None,
        });

        let mut term = Terminal::new(TestBackend::new(120, 26)).unwrap();
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 1,
                payload: HubPayload::MessageAppended {
                    session_id: "s1".into(),
                    message: ChatMessage {
                        id: "m1".into(),
                        role: MessageRole::Assistant,
                        text: String::new(),
                        thought: None,
                        created_at_ms: 1_000,
                        tool_calls: Vec::new(),
                        is_recovered: false,
                    },
                },
            },
            1_000,
        );
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: String::new(),
                    thought_delta: Some("Step 1 thinking".into()),
                },
            },
            1_100,
        );
        term.draw(|f| render::render(f, &app, 1_100)).unwrap();
        let s_step1 = buffer_to_string(&term);
        assert!(s_step1.contains("- Thought"), "step1:\n{s_step1}");
        assert!(s_step1.contains("Step 1 thinking"), "step1:\n{s_step1}");

        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 3,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: "Checking files.".into(),
                    thought_delta: None,
                },
            },
            1_200,
        );
        term.draw(|f| render::render(f, &app, 1_200)).unwrap();
        let s_text = buffer_to_string(&term);
        assert!(s_text.contains("+ Thought:"), "text:\n{s_text}");
        assert!(s_text.contains("Checking files."), "text:\n{s_text}");

        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 4,
                payload: HubPayload::MessageAppended {
                    session_id: "s1".into(),
                    message: ChatMessage {
                        id: "m1".into(),
                        role: MessageRole::Assistant,
                        text: "Checking files.".into(),
                        thought: Some("Step 1 thinking".into()),
                        created_at_ms: 1_000,
                        tool_calls: vec![ToolCallView {
                            id: "tc-1".into(),
                            kind: "read".into(),
                            verb_done: "Read".into(),
                            verb_active: "Reading".into(),
                            badge_glyph: "R".into(),
                            badge_role: "info".into(),
                            target: "src/quota.rs".into(),
                            line_range: None,
                            added: 0,
                            removed: 0,
                            status: "in_progress".into(),
                            error_preview: None,
                            raw_output: Some("fn parse_live".into()),
                            expanded: true,
                        }],
                        is_recovered: false,
                    },
                },
            },
            1_300,
        );
        term.draw(|f| render::render(f, &app, 1_300)).unwrap();
        let s_tool = buffer_to_string(&term);
        assert!(s_tool.contains("src/quota.rs"), "tool:\n{s_tool}");
        assert!(s_tool.contains("fn parse_live"), "tool:\n{s_tool}");

        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 5,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: String::new(),
                    thought_delta: Some("\nStep 2 thinking".into()),
                },
            },
            1_400,
        );
        term.draw(|f| render::render(f, &app, 1_400)).unwrap();
        let s_step2 = buffer_to_string(&term);
        assert!(s_step2.contains("- Thought"), "step2:\n{s_step2}");
        assert!(s_step2.contains("Step 2 thinking"), "step2:\n{s_step2}");

        // Self-heal missing active_detail once across burst of deltas
        app.active_session_id = Some("s2".into());
        app.pending_detail_session_id = None;
        let mut cmds = Vec::new();
        for i in 0..10u64 {
            cmds.extend(app.apply_envelope(
                HubEnvelope {
                    hub_epoch: 1,
                    seq: 10 + i,
                    payload: HubPayload::TurnDelta {
                        session_id: "s2".into(),
                        message_id: "m2".into(),
                        text_delta: "x".into(),
                        thought_delta: None,
                    },
                },
                2_000 + i,
            ));
        }
        assert_eq!(cmds, vec![HubCommand::LoadSessionDetail("s2".into())]);

        let coalesced = coalesce_batch_commands(vec![
            HubCommand::LoadSessionDetail("s2".into()),
            HubCommand::LoadSessionDetail("s2".into()),
            HubCommand::RequestBootstrap,
            HubCommand::RequestBootstrap,
            HubCommand::LoadSessionDetail("s3".into()),
        ]);
        assert_eq!(coalesced, vec![HubCommand::RequestBootstrap]);

        let detail_dedup = coalesce_batch_commands(vec![
            HubCommand::LoadSessionDetail("s2".into()),
            HubCommand::LoadSessionDetail("s2".into()),
            HubCommand::LoadSessionDetail("s3".into()),
        ]);
        assert_eq!(
            detail_dedup,
            vec![
                HubCommand::LoadSessionDetail("s2".into()),
                HubCommand::LoadSessionDetail("s3".into()),
            ]
        );

        let quit_trunc = coalesce_batch_commands(vec![
            HubCommand::LoadSessionDetail("s2".into()),
            HubCommand::Quit,
            HubCommand::RequestBootstrap,
        ]);
        assert_eq!(
            quit_trunc,
            vec![HubCommand::LoadSessionDetail("s2".into()), HubCommand::Quit]
        );

        // Stale seq dedup + session snapshot seq prevents duplicate TurnDelta without blocking other payloads
        let mut snap_app = App::new("/tmp/gravityzilla".to_string());
        snap_app.hub_epoch = 1;
        snap_app.last_seq = 5;
        let s_snap = sample_session("s1", 1, "Main", SessionPhase::Working, None);
        snap_app.sessions = vec![s_snap.clone()];
        snap_app.apply_session_detail_at(
            SessionDetail {
                summary: s_snap,
                messages: vec![ChatMessage {
                    id: "m1".into(),
                    role: MessageRole::Assistant,
                    text: "AB".into(),
                    thought: None,
                    created_at_ms: 1_000,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                }],
                btw_tabs: Vec::new(),
                active_btw_tab: None,
            },
            Some((1, 10)),
        );
        let _ = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 5,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: "STALE".into(),
                    thought_delta: None,
                },
            },
            3_000,
        );
        let _ = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 8,
                payload: HubPayload::QuotaUpdated {
                    quota: sample_quota(),
                },
            },
            3_001,
        );
        assert_eq!(snap_app.quota.fetched_at_ms, 1_000_000);
        let _ = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 10,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: "DUP".into(),
                    thought_delta: None,
                },
            },
            3_002,
        );
        let _ = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 11,
                payload: HubPayload::TurnDelta {
                    session_id: "s1".into(),
                    message_id: "m1".into(),
                    text_delta: "C".into(),
                    thought_delta: None,
                },
            },
            3_003,
        );
        assert_eq!(snap_app.active_messages()[0].text, "ABC");
        let snap_cmds = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 11,
                payload: HubPayload::SnapshotRequired {
                    hub_epoch: 1,
                    latest_seq: 11,
                },
            },
            3_004,
        );
        assert_eq!(snap_cmds, vec![HubCommand::RequestBootstrap]);

        // Removing a pending detail session clears pending_detail_session_id
        snap_app.pending_detail_session_id = Some("s-gone".into());
        let _ = snap_app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 12,
                payload: HubPayload::SessionRemoved {
                    session_id: "s-gone".into(),
                },
            },
            3_005,
        );
        assert_eq!(snap_app.pending_detail_session_id, None);
    }
}
