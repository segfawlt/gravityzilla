use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agy_protocol::session::{SessionId, WebChatImportEntry};
use agy_protocol::wire::{
    AgyCommandRequest, BrowseFoldersResponse, BtwActionRequest, DialogReplyRequest,
    FocusSessionRequest, HubEnvelope, HubPayload, LaunchCwdAction, PatchSessionModelRequest,
    RenameSessionRequest,
};
use agy_tui::app::{App, ClipboardPaste, HubCommand, coalesce_batch_commands};
use agy_tui::client::{HubClient, TuiCliAction, parse_tui_cli_args};
use agy_tui::state::AppModal;
use agy_tui::terminal_io::{
    ClipboardPaste as IoClipboardPaste, OpenLinkOutcome, TerminalGuard, format_link_copy_text,
    open_link_detached, probe_system_clipboard, write_osc52_to,
};
use agy_tui::theme::ThemeStyles;
use agy_tui::ui;
use agy_tui::widgets::dms_theme::live_theme_fingerprint;
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn set_error(app: &mut App, err: impl std::fmt::Display) {
    app.view.set_status_banner(format!("Error: {err}"), now_ms());
}

fn map_clipboard_paste(res: Result<IoClipboardPaste, String>) -> Result<ClipboardPaste, String> {
    res.map(|p| match p {
        IoClipboardPaste::Media(atts) => ClipboardPaste::Media(atts),
        IoClipboardPaste::Text(t) => ClipboardPaste::Text(t),
    })
}

async fn fetch_and_apply_detail(
    client: &HubClient,
    app: &mut App,
    session_id: &SessionId,
    sse_cursor: &Arc<Mutex<Option<(u64, u64)>>>,
) {
    app.replica.begin_hydration(session_id.clone());
    match client.get_session_detail(session_id.as_str()).await {
        Ok(det) => {
            let follow_ups = app.apply_session_detail(det, now_ms());
            if let Ok(mut cur) = sse_cursor.lock()
                && app.replica.hub_epoch != 0
            {
                *cur = Some((app.replica.hub_epoch, app.replica.last_seq));
            }
            for cmd in follow_ups {
                if let HubCommand::MarkRead {
                    session_id: rsid,
                    up_to_seq,
                } = cmd
                    && let Ok(summary) = client.mark_read(rsid.as_str(), up_to_seq).await
                {
                    app.replica.update_summary(summary);
                }
            }
        }
        Err(err) => {
            app.replica.cancel_hydration_if(session_id);
            set_error(app, err);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_hub_command(
    client: &HubClient,
    cmd: HubCommand,
    app: &mut App,
    sse_cursor: &Arc<Mutex<Option<(u64, u64)>>>,
    clip_tx: &mpsc::UnboundedSender<(bool, bool, Result<ClipboardPaste, String>)>,
    open_tx: &mpsc::UnboundedSender<Result<OpenLinkOutcome, String>>,
    web_chats_tx: &mpsc::UnboundedSender<Result<Vec<WebChatImportEntry>, String>>,
    browse_tx: &mpsc::UnboundedSender<(u64, bool, Result<BrowseFoldersResponse, String>)>,
) -> bool {
    match cmd {
        HubCommand::Quit => return true,
        HubCommand::RequestBootstrap | HubCommand::ReloadConfig => {
            let is_reload = matches!(cmd, HubCommand::ReloadConfig);
            if is_reload && let Err(err) = client.reload_config().await {
                set_error(app, err);
                return false;
            }
            match client.bootstrap().await {
                Ok(boot) => {
                    if let Ok(mut cur) = sse_cursor.lock() {
                        *cur = Some((boot.hub_epoch, boot.snapshot_seq));
                    }
                    let follow_ups = app.apply_bootstrap(boot);
                    app.replica.stamp_default_toast_expiries(now_ms());
                    match client.get_config().await {
                        Ok(cfg) => app.view.apply_incoming_ui_config(cfg),
                        Err(err) => {
                            if app.view.is_remote {
                                app.view.ui_config_loaded = false;
                            }
                            set_error(app, err);
                        }
                    }
                    for follow in follow_ups {
                        if let HubCommand::LoadSessionDetail(id) = follow {
                            fetch_and_apply_detail(client, app, &id, sse_cursor).await;
                        }
                    }
                    if is_reload
                        && !app
                            .view
                            .status_banner
                            .as_deref()
                            .is_some_and(|b| b.starts_with("Error:"))
                    {
                        app.view.set_status_banner("Configuration reloaded.", now_ms());
                    }
                }
                Err(err) => set_error(app, err),
            }
        }
        HubCommand::LoadSessionDetail(id) => {
            fetch_and_apply_detail(client, app, &id, sse_cursor).await;
        }
        HubCommand::LoadSessionMargin(id) => match client.get_session_margin(id.as_str()).await {
            Ok(margin) => app.replica.update_margin(&id, margin),
            Err(err) => set_error(app, err),
        },
        HubCommand::MarkRead {
            session_id,
            up_to_seq,
        } => match client.mark_read(session_id.as_str(), up_to_seq).await {
            Ok(summary) => app.replica.update_summary(summary),
            Err(err) => set_error(app, err),
        },
        HubCommand::CreateSession(req) => match client.create_session(&req).await {
            Ok(summary) => {
                let sid = summary.id.clone();
                app.replica.update_summary(summary);
                let _ = app.select_viewed_session(&sid, now_ms());
                fetch_and_apply_detail(client, app, &sid, sse_cursor).await;
            }
            Err(err) => {
                set_error(app, err);
            }
        },
        HubCommand::CreateSessionAndSend {
            req,
            draft_snapshot,
        } => match client.create_session(&req).await {
            Ok(summary) => {
                let sid = summary.id.clone();
                let mut final_summary = summary;
                // Older running agy-hub daemons ignore unknown initial_prompt fields.
                if let Some(ref prompt_req) = req.initial_prompt
                    && final_summary.message_count == 0
                    && !final_summary.touched
                {
                    if (req.desired_effort.is_some() || req.mode.is_some())
                        && let Err(err) = client
                            .patch_model_cas(
                                sid.as_str(),
                                &PatchSessionModelRequest {
                                    desired_effort: req.desired_effort,
                                    mode: req.mode,
                                    ..Default::default()
                                },
                            )
                            .await
                    {
                        let cleanup_note = match client
                            .delete_session_cas_sync(sid.as_str(), None, true)
                            .await
                        {
                            Ok(()) => String::new(),
                            Err(del_err) => {
                                format!(" (cleanup failed: {})", del_err.message)
                            }
                        };
                        let prompt = req.initial_prompt.unwrap_or_default();
                        app.restore_failed_draft_send(
                            *draft_snapshot,
                            prompt.text,
                            prompt.attachments,
                        );
                        set_error(app, format!("{}{cleanup_note}", err.message));
                        return false;
                    }
                    if let Err(err) = client.send_prompt(sid.as_str(), prompt_req).await {
                        let cleanup_note = match client
                            .delete_session_cas_sync(sid.as_str(), None, true)
                            .await
                        {
                            Ok(()) => String::new(),
                            Err(del_err) => {
                                format!(" (cleanup failed: {})", del_err.message)
                            }
                        };
                        let prompt = req.initial_prompt.unwrap_or_default();
                        app.restore_failed_draft_send(
                            *draft_snapshot,
                            prompt.text,
                            prompt.attachments,
                        );
                        set_error(app, format!("{err}{cleanup_note}"));
                        return false;
                    }
                    if let Ok(detail) = client.get_session_detail(sid.as_str()).await {
                        final_summary = detail.summary.clone();
                    }
                }
                app.complete_draft_submission(
                    final_summary,
                    draft_snapshot.submission_id,
                    draft_snapshot.home_guard_approved,
                    now_ms(),
                );
                if app.view.viewed_session_id() == Some(&sid) {
                    fetch_and_apply_detail(client, app, &sid, sse_cursor).await;
                }
            }
            Err(err) => {
                let prompt = req.initial_prompt.unwrap_or_default();
                app.restore_failed_draft_send(*draft_snapshot, prompt.text, prompt.attachments);
                set_error(app, err);
            }
        },
        HubCommand::ArchiveSession(id) => {
            if let Err(err) = client.archive_session(id.as_str()).await {
                set_error(app, err);
            }
        }
        HubCommand::UnarchiveSession(id) => match client.unarchive_session(id.as_str()).await {
            Ok(summary) => {
                if app.view.pending_unarchive_id.as_ref() == Some(&id) {
                    app.view.pending_unarchive_id = None;
                }
                app.replica.update_summary(summary);
                app.sync_frozen_slots(now_ms());
            }
            Err(err) => {
                if app.view.pending_unarchive_id.as_ref() == Some(&id) {
                    app.view.pending_unarchive_id = None;
                }
                set_error(app, err);
            }
        },
        HubCommand::DeleteSessionCas {
            session_id,
            expected_rev,
            only_if_empty,
        } => {
            if let Err(err) = client
                .delete_session_cas_sync(session_id.as_str(), expected_rev, only_if_empty)
                .await
            {
                if let Some(latest) = err.latest {
                    app.replica.update_summary(*latest);
                    app.sync_frozen_slots(now_ms());
                }
                set_error(app, err.message);
            }
        }
        HubCommand::RenameSession { session_id, title } => {
            if let Err(err) = client
                .rename_session(session_id.as_str(), &RenameSessionRequest { title })
                .await
            {
                set_error(app, err);
            }
        }
        HubCommand::SendPrompt { session_id, req } => {
            if let Err(err) = client.send_prompt(session_id.as_str(), &req).await {
                app.restore_failed_prompt(&session_id, req.text, req.attachments);
                set_error(app, err);
            }
        }
        HubCommand::CancelTurn(id) => match client.cancel_turn(id.as_str()).await {
            Ok(summary) => {
                app.replica.update_summary(summary);
                app.sync_frozen_slots(now_ms());
                if app.view.status_banner.as_deref() == Some("Stopping task...") {
                    app.view.status_banner = None;
                    app.view.status_banner_timer = None;
                }
            }
            Err(err) => set_error(app, err),
        },
        HubCommand::RevertTurn(id) => match client.revert_turn(id.as_str()).await {
            Ok(resp) => app.apply_turn_revert_response(&id, resp),
            Err(err) => set_error(app, err),
        },
        HubCommand::RedoTurn(id) => match client.redo_turn(id.as_str()).await {
            Ok(resp) => app.apply_turn_revert_response(&id, resp),
            Err(err) => set_error(app, err),
        },
        HubCommand::QueueAction { session_id, req } => {
            match client.queue_action(session_id.as_str(), &req).await {
                Ok(resp) => app.apply_queue_action_response(&session_id, resp),
                Err(err) => set_error(app, err),
            }
        }
        HubCommand::PatchModel { session_id, req } => {
            let (seen_latest, res) = client
                .patch_model_cas_with_retry(session_id.as_str(), &req)
                .await;
            let saw_latest = !seen_latest.is_empty();
            for latest in seen_latest {
                app.replica.update_summary(latest);
            }
            if saw_latest {
                app.sync_frozen_slots(now_ms());
            }
            match res {
                Ok(summary) => {
                    app.replica.update_summary(summary);
                    if saw_latest {
                        app.sync_frozen_slots(now_ms());
                    }
                }
                Err(err) => {
                    set_error(app, err.message);
                }
            }
        }
        HubCommand::PatchTriage { session_id, req } => {
            match client.patch_triage_cas(session_id.as_str(), &req).await {
                Ok(summary) => {
                    app.clear_triage_editor_focus(&session_id);
                    app.replica.update_summary(summary);
                    app.sync_frozen_slots(now_ms());
                }
                Err(err) => {
                    app.on_patch_triage_error(
                        &session_id,
                        &req,
                        err.latest.map(|b| *b),
                        err.message,
                        now_ms(),
                    );
                }
            }
        }
        HubCommand::FocusSession {
            session_id,
            focus_composer,
        } => {
            if let Err(err) = client
                .focus_session(
                    session_id.as_str(),
                    &FocusSessionRequest {
                        origin_client_id: app.view.client_id.clone(),
                        focus_composer,
                    },
                )
                .await
            {
                set_error(app, err);
            }
        }
        HubCommand::PinModel(model_id) => match client.pin_model(&model_id).await {
            Ok(pins) => app.replica.pinned_model_ids = pins,
            Err(err) => set_error(app, err),
        },
        HubCommand::UnpinModel(model_id) => match client.unpin_model(&model_id).await {
            Ok(pins) => app.replica.pinned_model_ids = pins,
            Err(err) => set_error(app, err),
        },
        HubCommand::FetchFolders { query, cwd } => {
            match client.get_folders(query.as_deref(), cwd.as_deref()).await {
                Ok(candidates) => app.apply_folders_result_for_query(query.as_deref(), candidates),
                Err(err) => set_error(app, err),
            }
        }
        HubCommand::BrowseFolders {
            seq,
            path,
            show_hidden,
            preview,
            preview_only,
        } => {
            let br_client = client.clone();
            let tx = browse_tx.clone();
            tokio::spawn(async move {
                let res = br_client
                    .browse_folders(
                        path.as_deref(),
                        show_hidden,
                        preview.as_deref(),
                        preview_only,
                    )
                    .await;
                let _ = tx.send((seq, preview_only, res));
            });
        }
        HubCommand::FetchWebChats => {
            if !app.view.is_remote && !app.view.web_chats_loading {
                app.view.web_chats_loading = true;
                let wc_client = client.clone();
                let tx = web_chats_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(wc_client.list_web_chats().await);
                });
            }
        }
        HubCommand::ReplyDialog { request_id, choice } => {
            match client
                .reply_dialog(&request_id, &DialogReplyRequest { choice })
                .await
            {
                Ok(status) if !status.is_success() => {
                    set_error(app, format!("Dialog reply failed ({status})"));
                }
                Err(err) => set_error(app, err),
                Ok(_) => {}
            }
        }
        HubCommand::ReplyElicitation { request_id, req } => {
            match client.reply_elicitation_detail(&request_id, &req).await {
                Ok((status, detail)) if !status.is_success() => {
                    if matches!(
                        status.as_u16(),
                        404 | 409 | 410
                    ) {
                        app.dismiss_stale_elicitation(&request_id);
                    }
                    let msg = match detail {
                        Some(d) => format!("Elicitation reply failed ({status}): {d}"),
                        None => format!("Elicitation reply failed ({status})"),
                    };
                    set_error(app, msg);
                }
                Err(err) => set_error(app, err),
                Ok(_) => {}
            }
        }
        HubCommand::ReplyToastAction { toast_id, req } => {
            match client.reply_action(&toast_id, &req).await {
                Ok(status) if !status.is_success() => {
                    set_error(app, format!("Toast action failed ({status})"));
                }
                Err(err) => set_error(app, err),
                Ok(_) => {}
            }
        }
        HubCommand::PostConfig(cfg) => {
            if app.view.is_remote && !app.view.ui_config_loaded {
                match client.get_config().await {
                    Ok(fresh) => {
                        app.view.apply_incoming_ui_config(fresh);
                        app.view.status_banner =
                            Some("Host config loaded; please retry change.".to_string());
                    }
                    Err(err) => set_error(app, err),
                }
            } else {
                match client.post_config(&cfg).await {
                    Ok(saved) => app.view.apply_incoming_ui_config(saved),
                    Err(err) => set_error(app, err),
                }
            }
        }
        HubCommand::FetchUiConfig => match client.get_config().await {
            Ok(cfg) => app.view.apply_incoming_ui_config(cfg),
            Err(err) => {
                if !app.view.is_remote || app.view.ui_config_loaded {
                    set_error(app, err);
                }
            }
        },
        HubCommand::BtwAction { session_id, req } => match req {
            BtwActionRequest::Prompt {
                tab_id,
                text,
                attachments,
            } => {
                let outcome = client
                    .btw_prompt_with_recovery(session_id.as_str(), tab_id, text.clone(), attachments)
                    .await;
                if let Some(det) = outcome.refreshed_detail {
                    if app.view.viewed_session_id() == Some(&session_id) {
                        app.replica.begin_hydration(session_id.clone());
                        let follow_ups = app.apply_session_detail(det, now_ms());
                        if let Ok(mut cur) = sse_cursor.lock()
                            && app.replica.hub_epoch != 0
                        {
                            *cur = Some((app.replica.hub_epoch, app.replica.last_seq));
                        }
                        for cmd in follow_ups {
                            if let HubCommand::MarkRead {
                                session_id: rsid,
                                up_to_seq,
                            } = cmd
                                && let Ok(summary) =
                                    client.mark_read(rsid.as_str(), up_to_seq).await
                            {
                                app.replica.update_summary(summary);
                            }
                        }
                    } else {
                        app.replica.update_summary(det.summary);
                    }
                }
                if let Some(created) = outcome.created_tab {
                    app.apply_btw_action_response(&session_id, created);
                }
                match outcome.result {
                    Ok(resp) => {
                        app.apply_btw_action_response(&session_id, resp);
                    }
                    Err((_, err)) => {
                        app.restore_failed_btw_prompt(&session_id, text);
                        set_error(app, err);
                    }
                }
            }
            other_req => match client.btw_action_with_status(session_id.as_str(), &other_req).await
            {
                Ok(resp) => {
                    if matches!(other_req, BtwActionRequest::AbortTab { .. })
                        && app.view.status_banner.as_deref() == Some("Stopping /btw...")
                    {
                        app.view.status_banner = None;
                        app.view.status_banner_timer = None;
                    }
                    app.apply_btw_action_response(&session_id, resp);
                }
                Err((status, err)) => {
                    if status.is_some_and(|s| s.as_u16() == 404) {
                        app.view.status_banner =
                            Some("BTW tab no longer exists; refreshing session.".to_string());
                        if app.view.viewed_session_id() == Some(&session_id) {
                            fetch_and_apply_detail(client, app, &session_id, sse_cursor).await;
                        }
                    } else {
                        set_error(app, err);
                    }
                }
            },
        },
        HubCommand::OpenWebChat(req) => match client.open_web_chat(&req).await {
            Ok(summary) => {
                let sid = summary.id.clone();
                app.replica.update_summary(summary);
                let _ = app.select_viewed_session(&sid, now_ms());
                fetch_and_apply_detail(client, app, &sid, sse_cursor).await;
            }
            Err(err) => set_error(app, err),
        },
        HubCommand::WorkspaceAction(req) => {
            if let Err(err) = client.workspace_action(&req).await {
                set_error(app, err);
            }
        }
        HubCommand::AgyCommand(req) => {
            let is_delete_trash = matches!(req, AgyCommandRequest::DeleteTrash { .. });
            let is_trash_list = matches!(
                req,
                AgyCommandRequest::ListTrash | AgyCommandRequest::DeleteTrash { .. }
            );
            match client.agy_command(&req).await {
                Ok(resp) => {
                    app.view.status_banner = Some(resp.message);
                    if is_trash_list {
                        let should_update = if is_delete_trash {
                            matches!(app.modal, AppModal::TrashSessions { .. })
                        } else {
                            matches!(
                                app.modal,
                                AppModal::None
                                    | AppModal::TrashSessions { .. }
                                    | AppModal::SessionSwitcher { .. }
                            )
                        };
                        if should_update {
                            let prev_cursor = match app.modal {
                                AppModal::TrashSessions { cursor_idx, .. } => cursor_idx,
                                _ => 0,
                            };
                            let cursor_idx =
                                prev_cursor.min(resp.trashed_sessions.len().saturating_sub(1));
                            app.collapse_elicitation_modal();
                            app.view.cancel_divider_drag();
                            app.modal = AppModal::TrashSessions {
                                entries: resp.trashed_sessions,
                                cursor_idx,
                                confirm_empty: false,
                            };
                        }
                    } else if !resp.saved_sessions.is_empty() {
                        app.collapse_elicitation_modal();
                        app.view.cancel_divider_drag();
                        app.modal = AppModal::SavedAcpSessions {
                            entries: resp.saved_sessions,
                            cursor_idx: 0,
                        };
                    }
                    if let Some(s) = resp.loaded_session {
                        let sid = s.id.clone();
                        app.replica.update_summary(s);
                        let _ = app.select_viewed_session(&sid, now_ms());
                        fetch_and_apply_detail(client, app, &sid, sse_cursor).await;
                    }
                }
                Err(err) => set_error(app, err),
            }
        }
        HubCommand::CopyOsc52(text) => {
            let mut stdout = io::stdout();
            if let Err(err) = write_osc52_to(&mut stdout, &text) {
                app.view.pending_copy_anchor = None;
                app.view.pending_copied_code_block = None;
                set_error(app, err);
            } else {
                app.view.record_clipboard_copy(&text, now_ms());
            }
        }
        HubCommand::OpenLink {
            target,
            cwd,
            is_remote,
        } => {
            if is_remote && matches!(target, agy_tui::markdown::LinkTarget::File { .. }) {
                let cwd_str = cwd
                    .as_deref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let copy_text =
                    format_link_copy_text(&target, &cwd_str, app.view.home_dir.as_deref());
                let mut stdout = io::stdout();
                if let Err(err) = write_osc52_to(&mut stdout, &copy_text) {
                    set_error(app, err);
                } else {
                    app.view
                        .set_status_banner("Remote session — copied host path", now_ms());
                }
            } else {
                let tx = open_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.send(open_link_detached(&target, cwd.as_deref()));
                });
            }
        }
        HubCommand::ReadClipboard {
            cwd,
            into_btw,
            media_only,
        } => {
            let tx = clip_tx.clone();
            tokio::task::spawn_blocking(move || {
                let res = map_clipboard_paste(probe_system_clipboard(cwd.as_deref()));
                let _ = tx.send((into_btw, media_only, res));
            });
        }
    }
    app.view.sync_status_banner_timer(now_ms());
    false
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (remote_target, board_only) = match parse_tui_cli_args(&args) {
        Ok(TuiCliAction::Help) => {
            println!("usage: agy-tui [--board] [-r|--remote <tailscale-host-or-https-url>]");
            return Ok(());
        }
        Ok(TuiCliAction::Run {
            remote_target,
            board_only,
        }) => (remote_target, board_only),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };

    let client =
        HubClient::resolve_with_cli_remote(remote_target.as_deref()).map_err(io::Error::other)?;
    client.ensure_hub_running().await.map_err(io::Error::other)?;

    let sse_cursor: Arc<Mutex<Option<(u64, u64)>>>;
    let mut app = if client.is_remote() {
        let mut app = App::with_home_dir(String::new(), None);
        app.view.is_remote = true;
        app.view.switcher.is_remote = true;
        app.view.ui_config_loaded = false;

        let boot = client.bootstrap().await.map_err(io::Error::other)?;
        sse_cursor = Arc::new(Mutex::new(Some((boot.hub_epoch, boot.snapshot_seq))));
        let _ = app.apply_bootstrap(boot);
        app.replica.stamp_default_toast_expiries(now_ms());

        if let Ok(cfg) = client.get_config().await {
            app.view.apply_incoming_ui_config(cfg);
        }

        if app.view.default_cwd.is_empty() {
            app.view.default_cwd = app
                .active_summary()
                .map(|s| s.cwd.clone())
                .unwrap_or_else(|| "/tmp".to_string());
        }
        app
    } else {
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/tmp".to_string());
        let home_dir = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        let mut app = App::with_home_dir(cwd.clone(), home_dir);
        if board_only {
            app.view.board_only = true;
            app.view.fullscreen_board = true;
        }

        let boot = client.bootstrap().await.map_err(io::Error::other)?;
        sse_cursor = Arc::new(Mutex::new(Some((boot.hub_epoch, boot.snapshot_seq))));
        let _ = app.apply_bootstrap(boot);
        app.replica.stamp_default_toast_expiries(now_ms());

        if let Ok(cfg) = client.get_config().await {
            app.view.apply_incoming_ui_config(cfg);
        }

        if !board_only {
            match client.resolve_launch_cwd(&cwd).await {
                Ok(LaunchCwdAction::KeepBootstrap) | Err(_) => {}
                Ok(LaunchCwdAction::ActivateExisting(id)) => {
                    let sid = SessionId::from(id.as_str());
                    let _ = app.select_viewed_session(&sid, now_ms());
                }
                Ok(LaunchCwdAction::CreateIn {
                    cwd: target_cwd,
                    archive_idle_home_id,
                }) => {
                    let _ = app.open_draft_session_in_cwd(target_cwd, None, false);
                    if let Some(idle_id) = archive_idle_home_id {
                        let _ = client.archive_session(&idle_id).await;
                    }
                }
            }
        }
        if app.view.board_cursor_id.is_none() {
            let hier = agy_tui::queries::sessions::build_board_hierarchy(
                &app.replica,
                &app.view,
                now_ms(),
            );
            app.view.board_cursor_id = agy_tui::queries::sessions::initial_board_focus_id(
                &app.replica,
                &app.view,
                &hier,
            )
            .or_else(|| app.view.viewed_session_id().cloned())
            .or_else(|| {
                app.replica
                    .active_sessions_sorted()
                    .first()
                    .map(|s| s.id.clone())
            });
        }
        app
    };

    if let Some(viewed_id) = app.view.viewed_session_id().cloned() {
        fetch_and_apply_detail(&client, &mut app, &viewed_id, &sse_cursor).await;
    }
    if app.view.fullscreen_board
        && app.view.board_margin_peek_open
        && let Some(cid) = app.view.board_cursor_id.clone()
        && Some(&cid) != app.view.viewed_session_id()
        && let Ok(margin) = client.get_session_margin(cid.as_str()).await
    {
        app.replica.update_margin(&cid, margin);
    }

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<HubEnvelope>();
    let (sse_status_tx, mut sse_status_rx) = mpsc::unbounded_channel::<Option<String>>();
    let sse_client = client.clone();
    let sse_cursor_task = sse_cursor.clone();
    tokio::spawn(async move {
        const MAX_SPAWN_FAILURES: u32 = 5;
        const STABLE_STREAM_RESET: Duration = Duration::from_secs(5);
        const MAX_BACKOFF_MS: u64 = 2_000;
        let mut backoff_ms: u64 = 250;
        let mut spawn_failures: u32 = 0;
        loop {
            let since = sse_cursor_task.lock().ok().and_then(|g| *g);
            let started = Instant::now();
            let stream_res = sse_client.stream_events(since, sse_tx.clone()).await;
            if sse_tx.is_closed() {
                break;
            }
            if started.elapsed() >= STABLE_STREAM_RESET {
                backoff_ms = 250;
                spawn_failures = 0;
            }
            let err_msg = match stream_res {
                Ok(()) => "SSE stream disconnected; reconnecting...".to_string(),
                Err(e) => format!("SSE disconnected ({e}); reconnecting..."),
            };
            let _ = sse_status_tx.send(Some(err_msg));

            if spawn_failures < MAX_SPAWN_FAILURES {
                if sse_client.ensure_hub_running().await.is_err() {
                    spawn_failures = spawn_failures.saturating_add(1);
                }
            } else {
                let _ = sse_client.bootstrap().await;
            }
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
        }
    });

    let guard = TerminalGuard::enter()?;
    app.set_kitty_enhanced(guard.caps.kitty_keyboard);

    let (term_tx, mut term_rx) = mpsc::unbounded_channel::<Event>();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if term_tx.send(ev).is_err() {
                break;
            }
        }
    });
    let (clip_tx, mut clip_rx) =
        mpsc::unbounded_channel::<(bool, bool, Result<ClipboardPaste, String>)>();
    let (open_tx, mut open_rx) = mpsc::unbounded_channel::<Result<OpenLinkOutcome, String>>();
    let (web_chats_tx, mut web_chats_rx) =
        mpsc::unbounded_channel::<Result<Vec<WebChatImportEntry>, String>>();
    let (browse_tx, mut browse_rx) =
        mpsc::unbounded_channel::<(u64, bool, Result<BrowseFoldersResponse, String>)>();
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    let (mut theme, follow_disk_theme) = ThemeStyles::load_initial_live(guard.caps.terminal_palette);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut theme_tick = tokio::time::interval(Duration::from_secs(2));
    let mut last_theme_fp = live_theme_fingerprint();
    let _guard_ref = &guard;

    loop {
        app.view.sync_status_banner_timer(now_ms());
        let mut frame_out = None;
        terminal.draw(|f| {
            frame_out = Some(ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &theme,
                now_ms(),
            ));
        })?;
        if let Some(out) = frame_out {
            app.apply_frame_output(out);
        }

        tokio::select! {
            _ = tick.tick() => {
                app.flush_expired_freezes(now_ms());
            }
            _ = tokio::time::sleep(Duration::from_millis(60)), if app.has_active_timed_notifications(now_ms()) => {
                app.flush_expired_freezes(now_ms());
            }
            _ = theme_tick.tick() => {
                let next_fp = live_theme_fingerprint();
                if next_fp != last_theme_fp {
                    last_theme_fp = next_fp;
                    if follow_disk_theme {
                        theme = ThemeStyles::load_live();
                    }
                }
            }
            Some((into_btw, media_only, res)) = clip_rx.recv() => {
                app.apply_clipboard_result(into_btw, media_only, res);
            }
            Some(res) = open_rx.recv() => {
                match res {
                    Ok(OpenLinkOutcome::Opened(msg)) => {
                        app.view.set_status_banner(msg, now_ms());
                    }
                    Ok(OpenLinkOutcome::HeadlessCopyFallback { copy_text, notice }) => {
                        let mut stdout = io::stdout();
                        if let Err(err) = write_osc52_to(&mut stdout, &copy_text) {
                            set_error(&mut app, err);
                        } else {
                            app.view.set_status_banner(notice, now_ms());
                        }
                    }
                    Err(err) => set_error(&mut app, err),
                }
            }
            Some(res) = web_chats_rx.recv() => {
                app.apply_web_chats_result(res);
            }
            Some((seq, preview_only, res)) = browse_rx.recv() => {
                let follow_cmds = app.apply_browse_folders_result(seq, preview_only, res);
                for cmd in follow_cmds {
                    if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx, &open_tx, &web_chats_tx, &browse_tx).await {
                        return Ok(());
                    }
                }
            }
            Some(ev) = term_rx.recv() => {
                match ev {
                    Event::Key(key)
                        if matches!(
                            key.kind,
                            KeyEventKind::Press | KeyEventKind::Repeat | KeyEventKind::Release
                        ) =>
                    {
                        let cmds = app.handle_key(key, now_ms());
                        for cmd in cmds {
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx, &open_tx, &web_chats_tx, &browse_tx).await {
                                return Ok(());
                            }
                        }
                    }
                    Event::Paste(raw) => {
                        app.handle_paste(&raw);
                    }
                    Event::Mouse(mouse) => {
                        let cmds = app.handle_mouse_at(mouse, now_ms());
                        for cmd in cmds {
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx, &open_tx, &web_chats_tx, &browse_tx).await {
                                return Ok(());
                            }
                        }
                    }
                    Event::FocusLost | Event::Resize(_, _) => {
                        app.cancel_pointer_drags();
                    }
                    _ => {}
                }
            }
            Some(status_opt) = sse_status_rx.recv() => {
                match status_opt {
                    Some(msg) => app.view.status_banner = Some(msg),
                    None if app
                        .view
                        .status_banner
                        .as_deref()
                        .is_some_and(|b| b.starts_with("SSE ")) =>
                    {
                        app.view.status_banner = None;
                    }
                    None => {}
                }
            }
            Some(first_env) = sse_rx.recv() => {
                if app
                    .view
                    .status_banner
                    .as_deref()
                    .is_some_and(|b| b.starts_with("SSE disconnected"))
                {
                    app.view.status_banner = None;
                }
                let now = now_ms();
                let mut batch_cmds = Vec::new();
                let mut cur_env = Some(first_env);
                let mut drained = 0usize;
                while let Some(env) = cur_env.take() {
                    let is_snap_req = matches!(env.payload, HubPayload::SnapshotRequired { .. });
                    let env_ep = env.hub_epoch;
                    let env_seq = env.seq;
                    let epoch_mismatch = app.replica.hub_epoch != 0 && env_ep != app.replica.hub_epoch;
                    batch_cmds.extend(app.apply_envelope(env, now));
                    if is_snap_req || epoch_mismatch {
                        break;
                    }
                    if app.replica.hub_epoch != 0
                        && env_ep == app.replica.hub_epoch
                        && env_seq == app.replica.last_seq
                        && let Ok(mut cur) = sse_cursor.lock()
                    {
                        *cur = Some((app.replica.hub_epoch, app.replica.last_seq));
                    }
                    drained += 1;
                    if drained >= 512 {
                        break;
                    }
                    cur_env = sse_rx.try_recv().ok();
                }
                for cmd in coalesce_batch_commands(batch_cmds) {
                    if let HubCommand::LoadSessionDetail(ref id) = cmd
                        && app.view.viewed_session_id() != Some(id)
                    {
                        app.replica.cancel_hydration_if(id);
                        continue;
                    }
                    if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx, &open_tx, &web_chats_tx, &browse_tx).await {
                        return Ok(());
                    }
                }
            }
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}
