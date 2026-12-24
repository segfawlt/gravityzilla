use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agy_core::config::resolve_hub_paths;
use agy_core::dms_theme::live_theme_fingerprint;
use agy_core::types::{
    CreateSessionRequest, DialogReplyRequest, HubEnvelope, RenameSessionRequest,
};
use agy_tui::app::{ActiveOverlay, App, HubCommand};
use agy_tui::client::HubClient;
use agy_tui::render;
use agy_tui::terminal_io::{TerminalGuard, write_osc52_to};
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

async fn execute_hub_command(
    client: &HubClient,
    cmd: HubCommand,
    app: &mut App,
    sse_cursor: &Arc<Mutex<Option<(u64, u64)>>>,
) -> bool {
    match cmd {
        HubCommand::Quit => return true,
        HubCommand::RequestBootstrap => {
            if let Ok(boot) = client.bootstrap().await {
                if let Ok(mut cur) = sse_cursor.lock() {
                    *cur = Some((boot.hub_epoch, boot.snapshot_seq));
                }
                app.apply_bootstrap(boot);
                if let Some(active_id) = app.active_session_id.clone()
                    && let Ok(det) = client.get_session(&active_id).await
                {
                    app.apply_session_detail(det);
                }
            }
        }
        HubCommand::LoadSessionDetail(id) => {
            if let Ok(det) = client.get_session(&id).await {
                app.apply_session_detail(det);
            }
        }
        HubCommand::ActivateSession(id) => {
            let _ = client.activate_session(&id).await;
        }
        HubCommand::CreateSession(req) => {
            if let Ok(summary) = client.create_session(&req).await {
                let _ = client.activate_session(&summary.id).await;
                if let Ok(det) = client.get_session(&summary.id).await {
                    app.apply_session_detail(det);
                }
            }
        }
        HubCommand::ArchiveSession(id) => {
            let _ = client.archive_session(&id).await;
        }
        HubCommand::DeleteSession(id) => {
            let _ = client.delete_session(&id).await;
        }
        HubCommand::RenameSession { session_id, title } => {
            let _ = client
                .rename_session(&session_id, &RenameSessionRequest { title })
                .await;
        }
        HubCommand::SendPrompt { session_id, req } => {
            let _ = client.send_prompt(&session_id, &req).await;
        }
        HubCommand::CancelTurn(id) => {
            let _ = client.cancel_turn(&id).await;
        }
        HubCommand::UpdateModel { session_id, req } => {
            let _ = client.update_model(&session_id, &req).await;
        }
        HubCommand::ReplyDialog { request_id, choice } => {
            let _ = client
                .reply_dialog(&request_id, &DialogReplyRequest { choice })
                .await;
        }
        HubCommand::ReplyElicitation { request_id, req } => {
            let _ = client.reply_elicitation(&request_id, &req).await;
        }
        HubCommand::ReplyToastAction { toast_id, req } => {
            let _ = client.reply_action(&toast_id, &req).await;
        }
        HubCommand::UpdateConfig(cfg) => {
            if let Ok(saved) = client.update_config(&cfg).await {
                app.config = saved;
            }
        }
        HubCommand::BtwAction { session_id, req } => {
            let _ = client.btw_action(&session_id, &req).await;
        }
        HubCommand::OpenWebChat(req) => {
            if let Ok(summary) = client.open_web_chat(&req).await {
                let _ = client.activate_session(&summary.id).await;
                if let Ok(det) = client.get_session(&summary.id).await {
                    app.apply_session_detail(det);
                }
            }
        }
        HubCommand::WorkspaceAction(req) => {
            let _ = client.workspace_action(&req).await;
        }
        HubCommand::AgyCommand(req) => {
            if let Ok(resp) = client.agy_command(&req).await {
                app.status_banner = Some(resp.message);
                if !resp.saved_sessions.is_empty() {
                    app.saved_acp_sessions = resp.saved_sessions;
                    app.saved_sessions_cursor_idx = 0;
                    app.overlay = ActiveOverlay::SavedAcpSessions;
                }
                if let Some(s) = resp.loaded_session {
                    let _ = client.activate_session(&s.id).await;
                    if let Ok(det) = client.get_session(&s.id).await {
                        app.apply_session_detail(det);
                    }
                }
            }
        }
        HubCommand::CopyOsc52(text) => {
            let mut stdout = io::stdout();
            let _ = write_osc52_to(&mut stdout, &text);
            app.status_banner = Some("Copied to clipboard via OSC 52.".to_string());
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
    let mut app = App::new(cwd.clone());

    let boot = client.bootstrap().await.map_err(io::Error::other)?;
    let sse_cursor: Arc<Mutex<Option<(u64, u64)>>> =
        Arc::new(Mutex::new(Some((boot.hub_epoch, boot.snapshot_seq))));
    app.apply_bootstrap(boot);

    if app.sessions.iter().all(|s| s.archived)
        && let Ok(created) = client
            .create_session(&CreateSessionRequest {
                cwd,
                title: None,
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
            })
            .await
    {
        app.active_session_id = Some(created.id);
    }

    if let Some(active_id) = app.active_session_id.clone()
        && let Ok(det) = client.get_session(&active_id).await
    {
        app.apply_session_detail(det);
    }

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<HubEnvelope>();
    let sse_client = client.clone();
    let sse_cursor_task = sse_cursor.clone();
    tokio::spawn(async move {
        loop {
            let since = sse_cursor_task.lock().ok().and_then(|g| *g);
            let _ = sse_client.stream_events(since, sse_tx.clone()).await;
            if sse_tx.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    let (term_tx, mut term_rx) = mpsc::unbounded_channel::<Event>();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if term_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let guard = TerminalGuard::enter()?;
    app.set_kitty_enhanced(guard.caps.kitty_keyboard);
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
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor).await {
                                return Ok(());
                            }
                        }
                    }
                    Event::Paste(raw) => {
                        app.handle_paste(&raw);
                    }
                    Event::Mouse(mouse) => {
                        let cmds = app.handle_mouse(mouse);
                        for cmd in cmds {
                            if execute_hub_command(&client, cmd, &mut app, &sse_cursor).await {
                                return Ok(());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(env) = sse_rx.recv() => {
                if let Ok(mut cur) = sse_cursor.lock() {
                    *cur = Some((env.hub_epoch, env.seq));
                }
                let cmds = app.apply_envelope(env, now_ms());
                for cmd in cmds {
                    if execute_hub_command(&client, cmd, &mut app, &sse_cursor).await {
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
