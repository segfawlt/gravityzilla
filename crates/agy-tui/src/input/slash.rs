use agy_protocol::session::{PromptDelivery, ProviderKind};
use agy_protocol::wire::{
    AgyCommandRequest, BtwActionRequest, CreateSessionRequest, OpenWebChatRequest,
    PatchSessionModelRequest, QueueActionRequest, SendPromptRequest, expand_folder_query_path,
};

use crate::app::{App, HubCommand};
use crate::commands::{
    AgyCmdAction, AttachCmd, AutoCompactCmdAction, ClipTarget, DetailsCmdAction,
    GeminiWebConfigAction, GwCmdAction, KeysCmdAction, MarginCmdAction,
    ModeCmdAction, PotetoModeCmdAction, QueueCmdAction, SlashCommand, command_drains_attachments,
    expand_orchestrator_prompt,
};
use crate::state::modal::AppModal;
use crate::state::view::{FocusPane, RightDockMode};
use crate::widgets::picker_state::clamp_effort;

pub(crate) fn dispatch_slash_command(app: &mut App, cmd: SlashCommand, now_ms: u64) -> Vec<HubCommand> {
    let drains = command_drains_attachments(&cmd);
    let cmds = match cmd {
        SlashCommand::Agy(action) => match action {
            AgyCmdAction::Status => vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)],
            AgyCmdAction::Sessions => {
                crate::reduce::action::open_switcher(app, "", now_ms);
                let cwd = active_non_home_cwd(app);
                vec![HubCommand::AgyCommand(AgyCommandRequest::ListSavedSessions {
                    cwd,
                })]
            }
            AgyCmdAction::Login => {
                app.view.status_banner = Some("Checking Antigravity auth status...".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)]
            }
            AgyCmdAction::Logout => vec![HubCommand::AgyCommand(AgyCommandRequest::Logout)],
            AgyCmdAction::Mode(m) => {
                if let Some(d) = app.view.draft_mut() {
                    d.mode = m;
                    return Vec::new();
                }
                let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() else {
                    app.view.status_banner = Some(
                        "Error: No active session. Press Alt+N or type /new.".to_string(),
                    );
                    return Vec::new();
                };
                vec![HubCommand::PatchModel {
                    session_id: active.id,
                    req: PatchSessionModelRequest {
                        expected_rev: Some(active.rev),
                        model_id: None,
                        desired_effort: None,
                        mode: Some(m),
                        locked: None,
                        force_interrupt_expected_seq: None,
                        poteto_mode: None,
                    },
                }]
            }
        },
        SlashCommand::Sessions(Some(ws_req)) => vec![HubCommand::WorkspaceAction(ws_req)],
        SlashCommand::Sessions(None) => {
            crate::reduce::action::open_switcher(app, "", now_ms);
            Vec::new()
        }
        SlashCommand::Switch { query } => {
            crate::reduce::action::open_switcher(app, &query, now_ms);
            if matches!(
                crate::widgets::switcher_state::parse_switcher_query(&query),
                crate::widgets::switcher_state::SwitcherMode::WebChats { .. }
            ) {
                crate::reduce::action::maybe_fetch_web_chats(app)
            } else {
                Vec::new()
            }
        }
        SlashCommand::Models { query } => {
            crate::reduce::action::open_model_picker(app);
            if let AppModal::ModelPicker(ref mut mp) = app.modal {
                mp.query = query;
            }
            Vec::new()
        }
        SlashCommand::Usage => crate::reduce::action::open_usage_modal(app, now_ms),
        SlashCommand::OpenFolder {
            path,
            worktree_slug,
        } => {
            let Some(raw) = path else {
                return crate::reduce::action::open_folder_picker(app, true, false, now_ms);
            };
            let base_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
            let expanded =
                expand_folder_query_path(raw.trim(), &base_cwd, app.view.home_dir.as_deref());
            if app.view.is_remote || expanded.is_dir() {
                let target_str = expanded.display().to_string();
                crate::reduce::action::open_draft_session_in_cwd(
                    app,
                    target_str,
                    worktree_slug,
                    true,
                )
            } else {
                let mut cmds = crate::reduce::action::open_folder_picker(app, true, false, now_ms);
                if let AppModal::FolderPicker(ref mut fp) = app.modal {
                    fp.search_mode = true;
                    fp.query = raw.clone();
                    fp.filtered = crate::queries::sessions::filter_folder_candidates_local(&fp.candidates, &fp.query);
                }
                app.view.status_banner = Some(format!("Folder not found: {raw}"));
                cmds.push(HubCommand::FetchFolders {
                    query: Some(raw),
                    cwd: Some(base_cwd),
                });
                cmds
            }
        }
        SlashCommand::NewSession {
            path,
            worktree_slug,
        } => {
            let base_cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
            let cwd = match path {
                Some(raw) => expand_folder_query_path(
                    raw.trim(),
                    &base_cwd,
                    app.view.home_dir.as_deref(),
                )
                .display()
                .to_string(),
                None => base_cwd,
            };
            crate::reduce::action::open_draft_session_in_cwd(app, cwd, worktree_slug, false)
        }
        SlashCommand::ClearSession => {
            app.view.scroll_offset_from_bottom = 0;
            app.view.margin_scroll = 0;
            app.view.history_scroll = 0;
            app.view.history_cursor_idx = 0;
            app.view.history_pinned_msg_id = None;
            app.view.btw_scroll = 0;
            let cwd = crate::queries::sessions::active_cwd(&app.replica, &app.view).to_string();
            crate::reduce::action::open_draft_session_in_cwd(app, cwd, None, false)
        }
        SlashCommand::Quit => {
            app.should_quit = true;
            vec![HubCommand::Quit]
        }
        SlashCommand::Rename { title } => {
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                let msg = if app.view.is_draft() {
                    "Send a message first to rename this chat."
                } else {
                    "Error: No active session. Press Alt+N or type /new."
                };
                app.view.status_banner = Some(msg.to_string());
                return Vec::new();
            };
            match title {
                Some(t) if !t.trim().is_empty() => {
                    vec![HubCommand::RenameSession {
                        session_id: sid,
                        title: t.trim().to_string(),
                    }]
                }
                _ => {
                    let cur_title = app
                        .active_summary()
                        .map(|s| s.title.clone())
                        .unwrap_or_default();
                    crate::reduce::action::open_rename_modal(app, sid, cur_title);
                    Vec::new()
                }
            }
        }
        SlashCommand::CloseActive => {
            if app.view.is_draft() {
                return crate::reduce::action::close_active_draft(app, now_ms);
            }
            let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() else {
                app.view.status_banner =
                    Some("Error: No active session. Press Alt+N or type /new.".to_string());
                return Vec::new();
            };
            crate::reduce::action::explicit_close_targets(app, vec![active])
        }
        SlashCommand::Trash => vec![HubCommand::AgyCommand(AgyCommandRequest::ListTrash)],
        SlashCommand::DeleteActive => {
            if app.view.is_draft() {
                return crate::reduce::action::close_active_draft(app, now_ms);
            }
            let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() else {
                app.view.status_banner =
                    Some("Error: No active session. Press Alt+N or type /new.".to_string());
                return Vec::new();
            };
            crate::reduce::action::open_confirm_delete(app, active.id, active.title, active.rev);
            Vec::new()
        }
        SlashCommand::ForkActive => {
            let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() else {
                let msg = if app.view.is_draft() {
                    "Send a message first to fork this chat."
                } else {
                    "Error: No active session. Press Alt+N or type /new."
                };
                app.view.status_banner = Some(msg.to_string());
                return Vec::new();
            };
            vec![HubCommand::CreateSession(CreateSessionRequest {
                cwd: active.cwd,
                title: None,
                auto_worktree_slug: None,
                parent_id: Some(active.id.0),
                model_id: Some(active.model_id),
                organizer_triage: false,
                ..Default::default()
            })]
        }
        SlashCommand::Reload => {
            app.view.refresh_env_thresholds();
            app.view.status_banner = Some("Reloading configuration...".to_string());
            vec![HubCommand::ReloadConfig]
        }
        SlashCommand::Effort(Some(effort)) => {
            if let Some(draft) = app.view.draft().cloned() {
                let Some(model) =
                    crate::reduce::action::find_draft_model(&app.replica.models, draft.model_id.as_deref())
                        .cloned()
                else {
                    if let Some(d) = app.view.draft_mut() {
                        d.desired_effort = Some(effort);
                    }
                    return Vec::new();
                };
                if !crate::queries::catalog::model_supports_reasoning(&model) {
                    app.view.status_banner = Some(format!(
                        "{} does not support reasoning effort.",
                        model.name
                    ));
                    return Vec::new();
                }
                let effective = if !model.supported_efforts.is_empty() {
                    let clamped = clamp_effort(effort, &model.supported_efforts);
                    if clamped != effort {
                        app.view.status_banner = Some(format!(
                            "{} does not support {} effort; using {}.",
                            model.name,
                            effort.as_str(),
                            clamped.as_str()
                        ));
                    }
                    clamped
                } else {
                    effort
                };
                app.view
                    .model_efforts
                    .insert(model.canonical_key(), effective);
                if let Some(d) = app.view.draft_mut() {
                    d.desired_effort = Some(effective);
                }
                return Vec::new();
            }
            let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view).cloned() else {
                return Vec::new();
            };
            if !crate::queries::catalog::session_supports_reasoning(&app.replica, &active) {
                app.view.status_banner = Some(format!(
                    "{} does not support reasoning effort.",
                    active.model_name
                ));
                return Vec::new();
            }
            let effective = match crate::queries::catalog::active_model_entry(&app.replica, &active) {
                Some(model) if !model.supported_efforts.is_empty() => {
                    let clamped = clamp_effort(effort, &model.supported_efforts);
                    if clamped != effort {
                        app.view.status_banner = Some(format!(
                            "{} does not support {} effort; using {}.",
                            active.model_name,
                            effort.as_str(),
                            clamped.as_str()
                        ));
                    }
                    clamped
                }
                _ => effort,
            };
            vec![HubCommand::PatchModel {
                session_id: active.id,
                req: PatchSessionModelRequest {
                    expected_rev: Some(active.rev),
                    model_id: None,
                    desired_effort: Some(effective),
                    mode: None,
                    locked: None,
                    force_interrupt_expected_seq: None,
                    poteto_mode: None,
                },
            }]
        }
        SlashCommand::Effort(None) => crate::reduce::action::cycle_active_effort(app),
        SlashCommand::Margin(action) => {
            match action {
                MarginCmdAction::Toggle => {
                    app.view.show_right_dock = !app.view.show_right_dock;
                    if !app.view.show_right_dock
                        && (app.view.focus == FocusPane::RightDock
                            || app.view.fullscreen_btw)
                    {
                        app.set_focus(FocusPane::CenterComposer);
                        app.view.fullscreen_btw = false;
                    }
                }
                MarginCmdAction::Focus => {
                    app.view.show_right_dock = true;
                    app.view.right_dock_mode = RightDockMode::Margin;
                    app.set_focus(FocusPane::RightDock);
                }
                MarginCmdAction::Show => {
                    app.view.show_right_dock = true;
                    app.view.right_dock_mode = RightDockMode::Margin;
                }
                MarginCmdAction::Hide => {
                    app.view.show_right_dock = false;
                    if app.view.focus == FocusPane::RightDock || app.view.fullscreen_btw {
                        app.set_focus(FocusPane::CenterComposer);
                        app.view.fullscreen_btw = false;
                    }
                }
                MarginCmdAction::Refresh => {
                    let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
                    if let Some(sid) = app.view.viewed_session_id().cloned() {
                        cmds.push(HubCommand::LoadSessionMargin(sid));
                    }
                    return cmds;
                }
            }
            Vec::new()
        }
        SlashCommand::Keys(KeysCmdAction::Open) => {
            app.modal = AppModal::KeymapHelp;
            Vec::new()
        }
        SlashCommand::Keys(KeysCmdAction::Pin) => {
            app.view.leader_pinned = !app.view.leader_pinned;
            if matches!(app.modal, AppModal::KeymapHelp) {
                app.modal = AppModal::None;
            }
            Vec::new()
        }
        SlashCommand::Keys(KeysCmdAction::Close) => {
            app.view.leader_pinned = false;
            app.modal = AppModal::None;
            Vec::new()
        }
        SlashCommand::Btw { question } => {
            if app.view.is_draft() {
                if question.is_some() {
                    app.view.status_banner =
                        Some("Send a message first to use /btw.".to_string());
                    return Vec::new();
                }
                crate::reduce::action::focus_btw_dock(app);
                return Vec::new();
            }
            crate::reduce::action::focus_btw_dock(app);
            if let Some(q) = question
                && let Some(sid) = app.view.viewed_session_id().cloned()
            {
                let btw_tab =
                    crate::queries::sessions::resolved_active_btw_tab_id(&app.replica, &sid)
                        .unwrap_or_else(|| "btw-1".to_string());
                return vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::Prompt {
                        tab_id: btw_tab,
                        text: q,
                        attachments: Vec::new(),
                    },
                }];
            }
            Vec::new()
        }
        SlashCommand::Mode(action) => match action {
            ModeCmdAction::Status => {
                let msg = app
                    .active_summary()
                    .map(|s| format!("Mode: {:?}", s.mode))
                    .or_else(|| app.view.draft().map(|d| format!("Mode: {:?}", d.mode)))
                    .unwrap_or_else(|| "No active session".to_string());
                app.view.status_banner = Some(msg);
                Vec::new()
            }
            ModeCmdAction::Set(mode) => {
                if let Some(d) = app.view.draft_mut() {
                    d.mode = mode;
                    return Vec::new();
                }
                app.active_summary()
                    .cloned()
                    .map(|active| {
                        vec![HubCommand::PatchModel {
                            session_id: active.id,
                            req: PatchSessionModelRequest {
                                expected_rev: Some(active.rev),
                                model_id: None,
                                desired_effort: None,
                                mode: Some(mode),
                                locked: None,
                                force_interrupt_expected_seq: None,
                                poteto_mode: None,
                            },
                        }]
                    })
                    .unwrap_or_default()
            }
        },
        SlashCommand::AutoCompact(action) => match action {
            AutoCompactCmdAction::Status => {
                app.view.status_banner = Some(format!(
                    "AutoCompact: enabled={} threshold={}",
                    app.view.ui_config.auto_compact.enabled,
                    app.view.ui_config.auto_compact.threshold_tokens
                ));
                Vec::new()
            }
            AutoCompactCmdAction::SetEnabled(enabled) => {
                app.view.ui_config.auto_compact.enabled = enabled;
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            AutoCompactCmdAction::SetThreshold(tokens) => {
                app.view.ui_config.auto_compact.threshold_tokens = tokens;
                app.view.ui_config.normalize();
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
        },
        SlashCommand::Compact => {
            if app.view.is_draft() {
                app.view.status_banner = Some("Nothing to compact yet.".to_string());
                return Vec::new();
            }
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                return Vec::new();
            };
            let client_msg_id = app.next_client_msg_id(now_ms);
            vec![HubCommand::SendPrompt {
                session_id: sid,
                req: SendPromptRequest {
                    client_msg_id,
                    text: "/compact".to_string(),
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                },
            }]
        }
        SlashCommand::CancelTurn => crate::reduce::action::cancel_active_session_turn(app),
        SlashCommand::Orchestrator { kind, task } => {
            let expanded = expand_orchestrator_prompt(kind, &task);
            if app.view.is_draft() {
                return crate::reduce::action::submit_draft_prompt(
                    app,
                    expanded,
                    PromptDelivery::ImmediateOrQueue,
                    Vec::new(),
                    false,
                    now_ms,
                );
            }
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                return Vec::new();
            };
            let client_msg_id = app.next_client_msg_id(now_ms);
            vec![HubCommand::SendPrompt {
                session_id: sid,
                req: SendPromptRequest {
                    client_msg_id,
                    text: expanded,
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                },
            }]
        }
        SlashCommand::Details(action) => {
            app.view.details_overrides.clear();
            app.view.details_expanded = match action {
                DetailsCmdAction::Toggle => !app.view.details_expanded,
                DetailsCmdAction::ExpandAll => true,
                DetailsCmdAction::CollapseAll => false,
            };
            app.view.details_force_collapsed = matches!(action, DetailsCmdAction::CollapseAll);
            Vec::new()
        }
        SlashCommand::Attach(attach) => match attach {
            AttachCmd::List => {
                app.view.sync_attachments_from_composer();
                let active = app.view.active_token_attachments();
                let msg = if active.is_empty() {
                    "Queued attachments: 0".to_string()
                } else {
                    let list = active
                        .iter()
                        .map(|(id, a)| format!("{id}: {}", a.filename))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("Queued attachments ({}): {list}", active.len())
                };
                app.view.status_banner = Some(msg);
                Vec::new()
            }
            AttachCmd::Clipboard => crate::input::paste::read_clipboard_cmd(app, false, true),
            AttachCmd::QueuePath(path) => {
                let cwd = crate::queries::sessions::active_attachment_cwd(&app.replica, &app.view);
                let home = app.view.home_dir.clone();
                match crate::input::paste::load_attachment_from_path_str(&path, cwd.as_deref(), home.as_deref()) {
                    Ok(att) => crate::input::paste::queue_media_attachments(app, vec![att]),
                    Err(e) => app.view.status_banner = Some(format!("Error: {e}")),
                }
                Vec::new()
            }
            AttachCmd::Clear => {
                app.view.clear_composer_attachments();
                app.view.status_banner = Some("Cleared queued attachments.".to_string());
                Vec::new()
            }
            AttachCmd::Remove(idx) => {
                app.view.sync_attachments_from_composer();
                if !app.view.queued_attachments.is_empty() {
                    let i = idx
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or(app.view.queued_attachments.len() - 1)
                        .min(app.view.queued_attachments.len() - 1);
                    if let Some((_, removed)) = app.view.remove_active_attachment_at(i) {
                        app.view.status_banner = Some(format!("Removed {}.", removed.filename));
                    }
                }
                Vec::new()
            }
            AttachCmd::Send { caption } => {
                let attachments = if drains {
                    let taken = std::mem::take(&mut app.view.queued_attachments);
                    app.view.reset_composer_attachments();
                    taken
                } else {
                    Vec::new()
                };
                if attachments.is_empty() {
                    app.view.status_banner = Some("No queued attachments to send.".to_string());
                    return Vec::new();
                }
                if app.view.is_draft() {
                    return crate::reduce::action::submit_draft_prompt(
                        app,
                        caption.unwrap_or_default(),
                        PromptDelivery::ImmediateOrQueue,
                        attachments,
                        false,
                        now_ms,
                    );
                }
                let Some(sid) = app.view.viewed_session_id().cloned() else {
                    return Vec::new();
                };
                let client_msg_id = app.next_client_msg_id(now_ms);
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        client_msg_id,
                        text: caption.unwrap_or_default(),
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments,
                    },
                }]
            }
        },
        SlashCommand::Clip(target) => {
            let text = app
                .active_messages()
                .iter()
                .rev()
                .find(|m| matches!(m.role, agy_protocol::session::MessageRole::Assistant));
            let Some(msg) = text else {
                return Vec::new();
            };
            let payload = match target {
                ClipTarget::LastReply => msg.text.clone(),
                ClipTarget::CodeBlock(idx) => {
                    let blocks: Vec<&str> = msg.text.split("```").skip(1).step_by(2).collect();
                    let pick = idx
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or_else(|| blocks.len().saturating_sub(1));
                    blocks
                        .get(pick)
                        .copied()
                        .unwrap_or(msg.text.as_str())
                        .to_string()
                }
            };
            vec![HubCommand::CopyOsc52(payload)]
        }
        SlashCommand::View(idx) => {
            app.view.sync_attachments_from_composer();
            let count = app.view.queued_attachments.len();
            if count == 0 {
                app.view.status_banner = Some("No queued attachments.".to_string());
            } else {
                let i = idx
                    .map(|n| n.saturating_sub(1))
                    .unwrap_or(count - 1)
                    .min(count - 1);
                app.modal = AppModal::AttachmentPreview { idx: i };
            }
            Vec::new()
        }
        SlashCommand::Gw(action) => match action {
            GwCmdAction::Reload => {
                app.view.status_banner = Some("Gemini Web reload requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::GwReload)]
            }
            GwCmdAction::Status => {
                app.view.status_banner = Some(format!(
                    "Gemini Web URL: {} ({} chats)",
                    app.view.ui_config.gemini_web.effective_server_url(),
                    app.replica.web_chats.len()
                ));
                Vec::new()
            }
            GwCmdAction::Chats => {
                crate::reduce::action::open_switcher(app, "@", now_ms);
                crate::reduce::action::maybe_fetch_web_chats(app)
            }
            GwCmdAction::Open(cid) => {
                let account = app
                    .replica
                    .web_chats
                    .iter()
                    .find(|w| w.id == cid)
                    .and_then(|w| w.account);
                vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid,
                    cwd: active_non_home_cwd(app),
                    account,
                })]
            }
            GwCmdAction::OpenActive => {
                if let Some(cid) = crate::queries::sessions::active_summary(&app.replica, &app.view).and_then(|s| {
                    (s.provider == ProviderKind::GeminiWebTasks)
                        .then(|| s.acp_session_id.clone())
                        .flatten()
                }) {
                    let account = app
                        .replica
                        .web_chats
                        .iter()
                        .find(|w| w.id == cid)
                        .and_then(|w| w.account);
                    vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                        cid,
                        cwd: active_non_home_cwd(app),
                        account,
                    })]
                } else {
                    crate::reduce::action::open_switcher(app, "@", now_ms);
                    crate::reduce::action::maybe_fetch_web_chats(app)
                }
            }
            GwCmdAction::Save => {
                app.view.status_banner = Some("Gemini Web save requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::GwSave)]
            }
            GwCmdAction::Config => {
                app.view.status_banner = Some(format!(
                    "Gemini Web URL: {}",
                    app.view.ui_config.gemini_web.effective_server_url()
                ));
                Vec::new()
            }
        },
        SlashCommand::GeminiWebConfig(action) => {
            if app.view.is_remote && !matches!(action, GeminiWebConfigAction::Show) {
                app.view.status_banner =
                    Some("Gemini Web config requires local operator socket.".to_string());
                return Vec::new();
            }
            match action {
            GeminiWebConfigAction::Show => {
                app.view.status_banner = Some(format!(
                    "GW url={} timeout={}ms",
                    app.view.ui_config.gemini_web.effective_server_url(),
                    app.view.ui_config.gemini_web.timeout_ms
                ));
                Vec::new()
            }
            GeminiWebConfigAction::Url(u) => {
                app.view.ui_config.gemini_web.server_url = u;
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            GeminiWebConfigAction::System(v) => {
                app.view.ui_config.gemini_web.include_system_prompt = v;
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            GeminiWebConfigAction::Project(v) => {
                app.view.ui_config.gemini_web.include_project_context = v;
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            GeminiWebConfigAction::Custom(text) => {
                app.view.ui_config.gemini_web.custom_prompt = text;
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            GeminiWebConfigAction::TimeoutMs(ms) => {
                app.view.ui_config.gemini_web.timeout_ms = ms;
                app.view.ui_config.normalize();
                vec![HubCommand::PostConfig(Box::new(app.view.ui_config.clone()))]
            }
            }
        }
        SlashCommand::GeminiWebStatus => {
            app.view.status_banner = Some(format!(
                "Gemini Web URL: {} ({} chats)",
                app.view.ui_config.gemini_web.effective_server_url(),
                app.replica.web_chats.len()
            ));
            Vec::new()
        }
        SlashCommand::UndoTurn => crate::reduce::action::revert_active_turn(app),
        SlashCommand::RedoTurn => crate::reduce::action::redo_active_turn(app),
        SlashCommand::Queue(action) => {
            let req = match action {
                QueueCmdAction::Edit => QueueActionRequest::PopLast,
                QueueCmdAction::Drop => QueueActionRequest::DropLast,
                QueueCmdAction::Clear => QueueActionRequest::ClearAll,
            };
            crate::reduce::action::queue_action_active(app, req)
        }
        SlashCommand::PotetoMode(action) => dispatch_poteto_mode(app, action, now_ms),
        SlashCommand::DynamicAcp { raw } => {
            if app.view.is_draft() {
                return crate::reduce::action::submit_draft_prompt(
                    app,
                    raw,
                    PromptDelivery::ImmediateOrQueue,
                    Vec::new(),
                    false,
                    now_ms,
                );
            }
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                return Vec::new();
            };
            let client_msg_id = app.next_client_msg_id(now_ms);
            vec![HubCommand::SendPrompt {
                session_id: sid,
                req: SendPromptRequest {
                    client_msg_id,
                    text: raw,
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                },
            }]
        }
    };
    if app.modal.is_open() {
        app.view.cancel_divider_drag();
    }
    cmds
}

fn set_active_poteto_mode(app: &mut App, next: bool, now_ms: u64) -> Vec<HubCommand> {
    let banner = if next {
        "Poteto mode: ON (locked for this chat)"
    } else {
        "Poteto mode: OFF"
    };
    if let Some(d) = app.view.draft_mut() {
        d.poteto_mode = next;
        app.view.set_status_banner(banner, now_ms);
        return Vec::new();
    }
    let Some(active) = app.active_summary().cloned() else {
        app.view.set_status_banner(
            "Error: No active session. Press Alt+N or type /new.",
            now_ms,
        );
        return Vec::new();
    };
    app.view.set_status_banner(banner, now_ms);
    if let Some(s) = app.replica.sessions.get_mut(&active.id) {
        s.poteto_mode = next;
    }
    if !next {
        if let Some(det) = app
            .replica
            .active_detail
            .as_mut()
            .filter(|d| d.summary.id == active.id)
        {
            det.summary.poteto_mode = false;
            det.full_margin.pstack_mode = None;
            det.full_margin.pstack_playbook = None;
        }
        if let Some(cached) = app.replica.margin_cache.get_mut(&active.id) {
            cached.1.pstack_mode = None;
            cached.1.pstack_playbook = None;
        }
    }
    vec![HubCommand::PatchModel {
        session_id: active.id,
        req: PatchSessionModelRequest {
            expected_rev: None,
            poteto_mode: Some(next),
            ..Default::default()
        },
    }]
}

fn dispatch_poteto_mode(app: &mut App, action: PotetoModeCmdAction, now_ms: u64) -> Vec<HubCommand> {
    match action {
        PotetoModeCmdAction::ToggleSession => {
            let cur = app
                .view
                .draft()
                .map(|d| d.poteto_mode)
                .or_else(|| app.active_summary().map(|s| s.poteto_mode))
                .unwrap_or(false);
            set_active_poteto_mode(app, !cur, now_ms)
        }
        PotetoModeCmdAction::SetSession(next) => set_active_poteto_mode(app, next, now_ms),
        PotetoModeCmdAction::Status => {
            let on = app
                .view
                .draft()
                .map(|d| d.poteto_mode)
                .or_else(|| app.active_summary().map(|s| s.poteto_mode))
                .unwrap_or(false);
            let msg = if on {
                "Poteto mode: ON (session)"
            } else {
                "Poteto mode: OFF (use /poteto-mode <task> or Alt+Enter to lock)"
            };
            app.view.set_status_banner(msg, now_ms);
            Vec::new()
        }
        PotetoModeCmdAction::RunTask { task } => {
            let text = format!("/poteto-mode {task}");
            if app.view.is_draft() {
                let attachments = std::mem::take(&mut app.view.queued_attachments);
                app.view.reset_composer_attachments();
                return crate::reduce::action::submit_draft_prompt(
                    app,
                    text,
                    PromptDelivery::ImmediateOrQueue,
                    attachments,
                    false,
                    now_ms,
                );
            }
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                return Vec::new();
            };
            let attachments = std::mem::take(&mut app.view.queued_attachments);
            app.view.reset_composer_attachments();
            let client_msg_id = app.next_client_msg_id(now_ms);
            vec![HubCommand::SendPrompt {
                session_id: sid,
                req: SendPromptRequest {
                    client_msg_id,
                    text,
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments,
                },
            }]
        }
        PotetoModeCmdAction::LockAndRunTask { task } => {
            let text = format!("/poteto-mode {task}");
            if app.view.is_draft() {
                if app.view.draft().is_some_and(|d| d.is_submitting()) {
                    app.view.set_status_banner("Starting chat...", now_ms);
                    return Vec::new();
                }
                let attachments = std::mem::take(&mut app.view.queued_attachments);
                app.view.reset_composer_attachments();
                let mut cmds = set_active_poteto_mode(app, true, now_ms);
                cmds.extend(crate::reduce::action::submit_draft_prompt(
                    app,
                    text,
                    PromptDelivery::ImmediateOrQueue,
                    attachments,
                    false,
                    now_ms,
                ));
                return cmds;
            }
            let Some(sid) = app.view.viewed_session_id().cloned() else {
                return Vec::new();
            };
            let mut cmds = set_active_poteto_mode(app, true, now_ms);
            let attachments = std::mem::take(&mut app.view.queued_attachments);
            app.view.reset_composer_attachments();
            let client_msg_id = app.next_client_msg_id(now_ms);
            cmds.push(HubCommand::SendPrompt {
                session_id: sid,
                req: SendPromptRequest {
                    client_msg_id,
                    text,
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments,
                },
            });
            cmds
        }
    }
}

fn active_non_home_cwd(app: &App) -> String {
    if let Some(active) = crate::queries::sessions::active_summary(&app.replica, &app.view)
        && !crate::queries::sessions::is_active_cwd_home(&app.replica, &app.view)
    {
        return active.cwd.clone();
    }
    app.view.default_cwd.clone()
}
