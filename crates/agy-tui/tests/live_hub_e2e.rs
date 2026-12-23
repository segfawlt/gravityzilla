use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agy_core::config::resolve_hub_paths_from_env;
use agy_core::types::{CreateSessionRequest, DialogReplyRequest};
use agy_hub::{
    AppContext, PeerCredUnixListener, TailscaleStatusProvider, bind_standalone_uds,
    build_api_router,
};
use agy_tui::app::{App, HubCommand};
use agy_tui::client::HubClient;
use agy_tui::render;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

struct StaticTailscaleProvider;

impl TailscaleStatusProvider for StaticTailscaleProvider {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async { Ok("segfawlt@github".to_string()) })
    }
}

fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

#[tokio::test]
async fn full_stack_uds_hub_acp_permission_cas_and_tui_render() {
    let base = PathBuf::from(format!("/tmp/agy-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();

    let workspace_dir = base.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();

    let mock_agy = base.join("mock_agy.py");
    let script = r#"#!/usr/bin/env python3
import json, sys

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1}}) + "\n")
        sys.stdout.flush()
    elif method == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "cid-e2e"}}) + "\n")
        sys.stdout.flush()
    elif method == "session/prompt":
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": "perm-1",
            "method": "session/request_permission",
            "params": {
                "toolCall": {"title": "Write report.txt"},
                "options": [
                    {"optionId": "allow_once", "name": "Allow"},
                    {"optionId": "deny", "name": "Deny"}
                ]
            }
        }) + "\n")
        sys.stdout.flush()
        perm_reply = json.loads(sys.stdin.readline().strip())
        outcome = perm_reply.get("result", {}).get("outcome", {}).get("optionId", "none")
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"E2E_VERIFIED:{outcome}"}
                }
            }
        }) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}}) + "\n")
        sys.stdout.flush()
"#;
    fs::write(&mock_agy, script).unwrap();
    fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let paths = resolve_hub_paths_from_env(
        Some(&base.join("run")),
        Some(&base.join("state")),
        Some(&base.join("data")),
        &base,
    );
    let (_lock, std_unix) = bind_standalone_uds(&paths).unwrap();
    let uds_listener = PeerCredUnixListener::from_std(std_unix).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(StaticTailscaleProvider),
        Duration::from_secs(30),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(mock_agy);

    let router = build_api_router(ctx);
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(uds_listener, router).await;
    });

    let client = HubClient::from_unix(&paths.sock_path);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if client.health().await.is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "hub UDS health timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut app = App::new(workspace_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let summary = client
        .create_session(&CreateSessionRequest {
            cwd: workspace_dir.display().to_string(),
            title: Some("E2E Session".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();
    let det = client.get_session(&summary.id).await.unwrap();
    app.apply_session_detail(det);

    for ch in "run check".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_000);
    }
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000);
    for cmd in cmds {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(&session_id, &req).await.unwrap();
        }
    }

    let perm_deadline = Instant::now() + Duration::from_secs(5);
    while app.pending_dialogs.is_empty() {
        assert!(
            Instant::now() < perm_deadline,
            "timed out waiting for ACP permission dialog over SSE"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            app.apply_envelope(env, 2_000);
        }
    }

    let mut term = Terminal::new(TestBackend::new(120, 26)).unwrap();
    term.draw(|f| render::render(f, &app, 2_000)).unwrap();
    assert!(screen_text(&term).contains("Write report.txt"));

    let allow_cmds = app.handle_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
        2_500,
    );
    assert_eq!(allow_cmds.len(), 1);
    if let HubCommand::ReplyDialog { request_id, choice } = &allow_cmds[0] {
        let first_status = client
            .reply_dialog(
                request_id,
                &DialogReplyRequest {
                    choice: choice.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(first_status.as_u16(), 200);

        let dup_status = client
            .reply_dialog(
                request_id,
                &DialogReplyRequest {
                    choice: "Deny".to_string(),
                },
            )
            .await
            .unwrap();
        assert_eq!(dup_status.as_u16(), 409);
    } else {
        panic!("expected ReplyDialog command");
    }

    let turn_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let has_verified = app
            .active_messages()
            .iter()
            .any(|m| m.text.contains("E2E_VERIFIED:allow_once"));
        if has_verified && app.pending_dialogs.is_empty() {
            break;
        }
        assert!(
            Instant::now() < turn_deadline,
            "timed out waiting for E2E_VERIFIED assistant reply"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            app.apply_envelope(env, 3_000);
        }
    }

    term.draw(|f| render::render(f, &app, 3_000)).unwrap();
    let final_screen = screen_text(&term);
    assert!(final_screen.contains("E2E_VERIFIED:allow_once"));

    sse_task.abort();
    server_task.abort();
    let _ = fs::remove_dir_all(&base);
}
