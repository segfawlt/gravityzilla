use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::path::PathBuf;

use agy_core::config::resolve_hub_paths;
use agy_core::folders::{LaunchCwdAction, resolve_launch_cwd};
use agy_core::dms_theme::live_theme_fingerprint;
use agy_core::types::{
    CreateSessionRequest, DialogReplyRequest, HubEnvelope, RenameSessionRequest,
};
use agy_tui::app::{ActiveOverlay, App, HubCommand};
use agy_tui::client::HubClient;
use agy_tui::render;
use agy_tui::terminal_io::{ClipboardPaste, TerminalGuard, probe_system_clipboard, write_osc52_to};
use agy_tui::theme::ThemeStyles;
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
    app.status_banner = Some(format!("Error: {err}"));
}

async fn fetch_and_apply_detail(client: &HubClient, app: &mut App, session_id: &str) {
    app.pending_detail_session_id = Some(session_id.to_string());
    match client.get_session_with_cursor(session_id).await {
        Ok((det, snap_seq)) => app.apply_session_detail_at(det, snap_seq),
        Err(err) => {
            if app.pending_detail_session_id.as_deref() == Some(session_id) {
                app.pending_detail_session_id = None;
            }
            set_error(app, err);
        }
    }
}

async fn execute_hub_command(
    client: &HubClient,
    cmd: HubCommand,
    app: &mut App,
    sse_cursor: &Arc<Mutex<Option<(u64, u64)>>>,
    clip_tx: &mpsc::UnboundedSender<(bool, bool, Result<ClipboardPaste, String>)>,
) -> bool {
    match cmd {
        HubCommand::Quit => return true,
        HubCommand::RequestBootstrap | HubCommand::ReloadConfig => {
            let is_reload = matches!(cmd, HubCommand::ReloadConfig);
            if is_reload {
                let cfg_path = agy_core::pi_config::resolve_pi_agy_config_path();
                match agy_core::pi_config::try_load_pi_agy_config_from_path(&cfg_path) {
                    Ok(disk_cfg) => {
                        if let Err(err) = client.update_config(&disk_cfg).await {
                            set_error(app, err);
                            return false;
                        }
                    }
                    Err(err) => {
                        set_error(app, err);
                        return false;
                    }
                }
            }
            match client.bootstrap().await {
                Ok(boot) => {
                    if let Ok(mut cur) = sse_cursor.lock() {
                        *cur = Some((boot.hub_epoch, boot.snapshot_seq));
                    }
                    app.apply_bootstrap(boot);
                    if let Some(active_id) = app.active_session_id.clone() {
                        fetch_and_apply_detail(client, app, &active_id).await;
                    }
                    if is_reload && !app.status_banner.as_deref().is_some_and(|b| b.starts_with("Error:")) {
                        app.status_banner = Some("Configuration reloaded.".to_string());
                    }
                }
                Err(err) => {
                    app.pending_detail_session_id = None;
                    set_error(app, err);
                }
            }
        }
        HubCommand::LoadSessionDetail(id) => {
            fetch_and_apply_detail(client, app, &id).await;
        }
        HubCommand::ActivateSession(id) => {
            if let Err(err) = client.activate_session(&id).await {
                set_error(app, err);
            }
        }
        HubCommand::CreateSession(req) => match client.create_session(&req).await {
            Ok(summary) => match client.activate_session(&summary.id).await {
                Ok(_) => fetch_and_apply_detail(client, app, &summary.id).await,
                Err(err) => {
                    app.restore_pending_folder_draft_on_error();
                    set_error(app, err);
                }
            },
            Err(err) => {
                app.restore_pending_folder_draft_on_error();
                set_error(app, err);
            }
        },
        HubCommand::ArchiveSession(id) => {
            if let Err(err) = client.archive_session(&id).await {
                set_error(app, err);
            }
        }
        HubCommand::DeleteSession(id) => {
            if let Err(err) = client.delete_session(&id).await {
                set_error(app, err);
            }
        }
        HubCommand::RenameSession { session_id, title } => {
            if let Err(err) = client
                .rename_session(&session_id, &RenameSessionRequest { title })
                .await
            {
                set_error(app, err);
            }
        }
        HubCommand::SendPrompt { session_id, req } => {
            if let Err(err) = client.send_prompt(&session_id, &req).await {
                set_error(app, err);
            }
        }
        HubCommand::CancelTurn(id) => {
            if let Err(err) = client.cancel_turn(&id).await {
                set_error(app, err);
            }
        }
        HubCommand::UpdateModel { session_id, req } => {
            if let Err(err) = client.update_model_strict(&session_id, &req).await {
                set_error(app, err);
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
            match client.reply_elicitation(&request_id, &req).await {
                Ok(status) if !status.is_success() => {
                    set_error(app, format!("Elicitation reply failed ({status})"));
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
        HubCommand::UpdateConfig(cfg) => match client.update_config(&cfg).await {
            Ok(saved) => app.config = saved,
            Err(err) => set_error(app, err),
        },
        HubCommand::BtwAction { session_id, req } => {
            if let Err(err) = client.btw_action(&session_id, &req).await {
                set_error(app, err);
            }
        }
        HubCommand::OpenWebChat(req) => match client.open_web_chat(&req).await {
            Ok(summary) => {
                if let Err(err) = client.activate_session(&summary.id).await {
                    set_error(app, err);
                }
                fetch_and_apply_detail(client, app, &summary.id).await;
            }
            Err(err) => set_error(app, err),
        },
        HubCommand::WorkspaceAction(req) => {
            if let Err(err) = client.workspace_action(&req).await {
                set_error(app, err);
            }
        }
        HubCommand::AgyCommand(req) => match client.agy_command(&req).await {
            Ok(resp) => {
                app.status_banner = Some(resp.message);
                if !resp.saved_sessions.is_empty() {
                    app.saved_acp_sessions = resp.saved_sessions;
                    app.saved_sessions_cursor_idx = 0;
                    app.overlay = ActiveOverlay::SavedAcpSessions;
                }
                if let Some(s) = resp.loaded_session {
                    if let Err(err) = client.activate_session(&s.id).await {
                        set_error(app, err);
                    }
                    fetch_and_apply_detail(client, app, &s.id).await;
                }
            }
            Err(err) => set_error(app, err),
        },
        HubCommand::CopyOsc52(text) => {
            let mut stdout = io::stdout();
            if let Err(err) = write_osc52_to(&mut stdout, &text) {
                set_error(app, err);
            } else {
                app.status_banner = Some("Copied to clipboard via OSC 52.".to_string());
            }
        }
        HubCommand::ReadClipboard {
            cwd,
            into_btw,
            media_only,
        } => {
            let tx = clip_tx.clone();
            tokio::task::spawn_blocking(move || {
                let res = probe_system_clipboard(cwd.as_deref());
                let _ = tx.send((into_btw, media_only, res));
            });
        }
    }
    false
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = resolve_hub_paths();
    let client = HubClient::from_paths(&paths).map_err(io::Error::other)?;
    client.ensure_hub_running().await.map_err(io::Error::other)?;

    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/tmp".to_string());
    let home_dir = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let mut app = App::with_home_dir(cwd.clone(), home_dir.clone());

    let boot = client.bootstrap().await.map_err(io::Error::other)?;
    let sse_cursor: Arc<Mutex<Option<(u64, u64)>>> =
        Arc::new(Mutex::new(Some((boot.hub_epoch, boot.snapshot_seq))));
    app.apply_bootstrap(boot);

    match resolve_launch_cwd(
        &cwd,
        home_dir.as_deref(),
        app.active_session_id.as_deref(),
        &app.sessions,
    ) {
        LaunchCwdAction::KeepBootstrap => {}
        LaunchCwdAction::ActivateExisting(id) => {
            if let Err(err) = client.activate_session(&id).await {
                set_error(&mut app, err);
            } else {
                app.switch_session_draft(Some(&id));
            }
        }
        LaunchCwdAction::CreateIn {
            cwd: target_cwd,
            archive_idle_home_id,
        } => {
            match client
                .create_session(&CreateSessionRequest {
                    cwd: target_cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id: None,
                    model_id: None,
                })
                .await
            {
                Ok(created) => {
                    if let Err(err) = client.activate_session(&created.id).await {
                        set_error(&mut app, err);
                    }
                    if !app.sessions.iter().any(|s| s.id == created.id) {
                        app.sessions.push(created.clone());
                        app.sessions.sort_by_key(|s| s.slot_number);
                    }
                    app.active_session_id = Some(created.id);
                    if let Some(idle_id) = archive_idle_home_id {
                        let _ = client.archive_session(&idle_id).await;
                    }
                }
                Err(err) => set_error(&mut app, err),
            }
        }
    }

    if let Some(active_id) = app.active_session_id.clone() {
        fetch_and_apply_detail(&client, &mut app, &active_id).await;
    }

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<HubEnvelope>();
    let sse_client = client.clone();
    let sse_cursor_task = sse_cursor.clone();
    tokio::spawn(async move {
        const MAX_SPAWN_FAILURES: u32 = 5;
        let mut backoff_ms: u64 = 250;
        let mut spawn_failures: u32 = 0;
        loop {
            let since = sse_cursor_task.lock().ok().and_then(|g| *g);
            let stream_res = sse_client.stream_events(since, sse_tx.clone()).await;
            if sse_tx.is_closed() {
                break;
            }
            if stream_res.is_ok() {
                backoff_ms = 250;
                spawn_failures = 0;
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            if spawn_failures < MAX_SPAWN_FAILURES {
                if sse_client.ensure_hub_running().await.is_ok() {
                    backoff_ms = 250;
                    spawn_failures = 0;
                } else {
                    spawn_failures = spawn_failures.saturating_add(1);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(5_000);
                }
            } else {
                if sse_client.bootstrap().await.is_ok() {
                    backoff_ms = 250;
                    spawn_failures = 0;
                } else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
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
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut theme_tick = tokio::time::interval(Duration::from_secs(2));
    let mut last_theme_fp = live_theme_fingerprint();

    loop {
        terminal.draw(|f| render::render(f, &app, now_ms()))?;

        tokio::select! {
            _ = tick.tick() => {
                if app.overlay == agy_tui::app::ActiveOverlay::SessionSwitcher
                    && !app.switcher.is_frozen(now_ms())
                    && app.switcher.has_pending_updates()
                {
                    app.switcher.flush_pending(now_ms());
                }
            }
            _ = theme_tick.tick() => {
                let next_fp = live_theme_fingerprint();
                if next_fp != last_theme_fp {
                    last_theme_fp = next_fp;
                    app.theme = ThemeStyles::load_live();
                }
            }
            Some((into_btw, media_only, res)) = clip_rx.recv() => {
                app.apply_clipboard_result(into_btw, media_only, res);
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
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx).await {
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
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx).await {
                                return Ok(());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(first_env) = sse_rx.recv() => {
                let now = now_ms();
                let mut batch_cmds = Vec::new();
                let mut cur_env = Some(first_env);
                let mut drained = 0usize;
                while let Some(env) = cur_env.take() {
                    let is_snap_req = matches!(
                        env.payload,
                        agy_core::types::HubPayload::SnapshotRequired { .. }
                    );
                    let env_ep = env.hub_epoch;
                    let env_seq = env.seq;
                    let epoch_mismatch = app.hub_epoch != 0 && env_ep != app.hub_epoch;
                    batch_cmds.extend(app.apply_envelope(env, now));
                    if is_snap_req || epoch_mismatch {
                        break;
                    }
                    if app.hub_epoch != 0
                        && env_ep == app.hub_epoch
                        && env_seq == app.last_seq
                        && let Ok(mut cur) = sse_cursor.lock()
                    {
                        *cur = Some((app.hub_epoch, app.last_seq));
                    }
                    drained += 1;
                    if drained >= 512 {
                        break;
                    }
                    cur_env = sse_rx.try_recv().ok();
                }
                for cmd in agy_tui::app::coalesce_batch_commands(batch_cmds) {
                    if let HubCommand::LoadSessionDetail(ref id) = cmd
                        && app.active_session_id.as_deref() != Some(id.as_str())
                    {
                        if app.pending_detail_session_id.as_deref() == Some(id.as_str()) {
                            app.pending_detail_session_id = None;
                        }
                        continue;
                    }
                    if execute_hub_command(&client, cmd, &mut app, &sse_cursor, &clip_tx).await {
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
