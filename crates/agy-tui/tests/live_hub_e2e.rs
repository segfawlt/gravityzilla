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
use agy_tui::app::{ActiveOverlay, App, HubCommand};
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

#[tokio::test]
async fn full_stack_persistent_acp_pid_mid_turn_queue_elicitation_and_zero_default_shortcuts() {
    let base = PathBuf::from(format!("/tmp/agy-e2e-pid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();

    let workspace_dir = base.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();

    let mock_agy = base.join("mock_agy_persist.py");
    let script = r#"#!/usr/bin/env python3
import json, os, sys

turn = 0
pid = os.getpid()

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
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "cid-persist"}}) + "\n")
        sys.stdout.flush()
    elif method == "session/prompt":
        turn += 1
        if turn == 1:
            sys.stdout.write(json.dumps({
                "jsonrpc": "2.0",
                "id": "elicit-1",
                "method": "elicitation/create",
                "params": {
                    "mode": "form",
                    "message": "Enter target branch",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "branch": {"type": "string", "title": "Branch"}
                        },
                        "required": ["branch"]
                    }
                }
            }) + "\n")
            sys.stdout.flush()
            elicit_reply = json.loads(sys.stdin.readline().strip())
            result = elicit_reply.get("result", {})
            action = result.get("action", "unknown")
            content = result.get("content", {}) or {}
            branch = content.get("branch", "")
            sys.stdout.write(json.dumps({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"TURN1_PID={pid}:ACTION={action}:BRANCH={branch}"}
                    }
                }
            }) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}}) + "\n")
            sys.stdout.flush()
        else:
            sys.stdout.write(json.dumps({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"TURN2_PID={pid}"}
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
            title: Some("Persist E2E".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();
    let det = client.get_session(&summary.id).await.unwrap();
    app.apply_session_detail(det);

    let mut term = Terminal::new(TestBackend::new(130, 30)).unwrap();
    term.draw(|f| render::render(f, &app, 1_000)).unwrap();
    let initial_screen = screen_text(&term);
    assert!(!initial_screen.contains("Alt+"));
    assert!(!initial_screen.contains("Ctrl+"));

    for ch in "start turn 1".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_000);
    }
    for cmd in app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000) {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(&session_id, &req).await.unwrap();
        }
    }

    let elicit_deadline = Instant::now() + Duration::from_secs(5);
    while app.pending_elicitations.is_empty() {
        assert!(
            Instant::now() < elicit_deadline,
            "timed out waiting for elicitation/create over SSE"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            app.apply_envelope(env, 2_000);
        }
    }
    assert_eq!(app.overlay, ActiveOverlay::ElicitationModal);

    let turn2_req = agy_core::types::SendPromptRequest {
        text: "queued turn 2".to_string(),
        btw_tab_id: None,
        delivery: agy_core::types::PromptDelivery::ImmediateOrQueue,
        attachments: Vec::new(),
    };
    client.send_prompt(&summary.id, &turn2_req).await.unwrap();

    term.draw(|f| render::render(f, &app, 2_000)).unwrap();
    let modal_screen = screen_text(&term);
    assert!(modal_screen.contains("Enter target branch"));

    for ch in "main".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 2_200);
    }
    let submit_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2_300);
    let reply_cmd = submit_cmds
        .into_iter()
        .find_map(|c| match c {
            HubCommand::ReplyElicitation { request_id, req } => Some((request_id, req)),
            _ => None,
        })
        .expect("expected ReplyElicitation command");
    let status = client
        .reply_elicitation(&reply_cmd.0, &reply_cmd.1)
        .await
        .unwrap();
    assert_eq!(status.as_u16(), 200);

    let done_deadline = Instant::now() + Duration::from_secs(6);
    let (mut pid1, mut pid2) = (None, None);
    loop {
        for m in app.active_messages() {
            if let Some(rest) = m.text.split("TURN1_PID=").nth(1) {
                pid1 = rest.split(':').next().map(|s| s.to_string());
            }
            if let Some(rest) = m.text.split("TURN2_PID=").nth(1) {
                pid2 = rest
                    .split_whitespace()
                    .next()
                    .map(|s| s.to_string());
            }
        }
        if pid1.is_some() && pid2.is_some() {
            break;
        }
        assert!(
            Instant::now() < done_deadline,
            "timed out waiting for TURN1_PID and TURN2_PID (got pid1={pid1:?}, pid2={pid2:?})"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            app.apply_envelope(env, 3_000);
        }
    }

    assert_eq!(pid1, pid2, "Turn 2 must reuse the same persistent ACP child PID");
    assert!(
        app.active_messages()
            .iter()
            .any(|m| m.text.contains("ACTION=accept:BRANCH=main"))
    );

    sse_task.abort();
    server_task.abort();
    let _ = fs::remove_dir_all(&base);
}

#[tokio::test]
async fn full_stack_uds_vim_composer_picker_search_lock_and_switcher_unarchive() {
    let root: PathBuf = std::env::temp_dir().join(format!(
        "agy-vim-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();

    let mock_py = root.join("mock_acp.py");
    fs::write(
        &mock_py,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    meth = msg.get("method", "")
    if meth == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {}}}
    elif meth == "session/new":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-mock-1"}}
    elif meth == "session/prompt":
        prompt = msg.get("params", {}).get("prompt", [])
        text = "".join(p.get("text", "") for p in prompt if isinstance(p, dict))
        notif = {
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-mock-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"ECHO:{text}"}
                }
            }
        }
        sys.stdout.write(json.dumps(notif) + "\n")
        sys.stdout.flush()
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}
    else:
        resp = {"jsonrpc": "2.0", "id": mid, "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&mock_py, fs::Permissions::from_mode(0o755)).unwrap();

    let paths = resolve_hub_paths_from_env(
        Some(&root.join("run")),
        Some(&root.join("state")),
        Some(&root.join("data")),
        &root,
    );
    let (_lock, std_unix) = bind_standalone_uds(&paths).unwrap();
    let uds_listener = PeerCredUnixListener::from_std(std_unix).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(StaticTailscaleProvider),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(mock_py);

    let router = build_api_router(ctx);
    let srv = tokio::spawn(async move {
        let _ = axum::serve(uds_listener, router).await;
    });

    let client = HubClient::from_unix(&paths.sock_path);
    let health_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if client.health().await.is_ok() {
            break;
        }
        assert!(Instant::now() < health_deadline, "hub UDS health timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let mut app = App::new(root.to_string_lossy().into_owned());
    app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<agy_core::types::HubEnvelope>();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let s1 = client
        .create_session(&CreateSessionRequest {
            cwd: root.to_string_lossy().into_owned(),
            title: Some("Alpha".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();
    client
        .rename_session(
            &s1.id,
            &agy_core::types::RenameSessionRequest {
                title: "Alpha".to_string(),
            },
        )
        .await
        .unwrap();
    let s2 = client
        .create_session(&CreateSessionRequest {
            cwd: root.to_string_lossy().into_owned(),
            title: Some("Beta".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();

    async fn drain_until(
        app: &mut App,
        rx: &mut mpsc::UnboundedReceiver<agy_core::types::HubEnvelope>,
        pred: impl Fn(&App) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(app) {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for SSE predicate");
            let env = tokio::time::timeout(rem, rx.recv())
                .await
                .expect("SSE timeout")
                .expect("SSE closed");
            let _ = app.apply_envelope(env, 1000);
        }
    }

    drain_until(&mut app, &mut sse_rx, |a| {
        a.sessions.iter().any(|s| s.id == s1.id) && a.sessions.iter().any(|s| s.id == s2.id)
    })
    .await;

    client.archive_session(&s2.id).await.unwrap();
    drain_until(&mut app, &mut sse_rx, |a| {
        a.sessions.iter().any(|s| s.id == s2.id && s.archived)
    })
    .await;

    let key = |code, mods| KeyEvent::new(code, mods);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::ALT), 1000);
    assert_eq!(app.overlay, ActiveOverlay::SessionSwitcher);
    assert!(!app.switcher_search_mode);

    app.handle_key(key(KeyCode::Char('A'), KeyModifiers::SHIFT), 1010);
    while let Some(idx) = app
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s2.id)
        && app.switcher.selected_idx != idx
    {
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1020);
    }
    let cmds = app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE), 1030);
    for cmd in cmds {
        match cmd {
            HubCommand::ActivateSession(id) => {
                let _ = client.activate_session(&id).await.unwrap();
            }
            HubCommand::LoadSessionDetail(id) => {
                let detail = client.get_session(&id).await.unwrap();
                app.apply_session_detail(detail);
            }
            _ => {}
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.sessions
            .iter()
            .any(|s| s.id == s2.id && !s.archived && !s.unread_done)
    })
    .await;
    assert_eq!(app.active_session_id.as_deref(), Some(s2.id.as_str()));

    for ch in "draft beta wrong".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), 1100);
    }
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), 1110);
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE), 1120);
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE), 1130);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::NONE), 1140);
    assert_eq!(app.editor.text().trim_end(), "draft beta");

    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE), 1150);
    assert_eq!(app.editor.text(), "draft beta wrong");

    app.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL), 1160);
    assert_eq!(app.editor.text().trim_end(), "draft beta");

    app.open_switcher("", 1170);
    assert!(app.switcher.visible_rows().0.iter().any(|r| r.session_id == s1.id));
    while let Some(idx) = app
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s1.id)
        && app.switcher.selected_idx != idx
    {
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1180);
    }
    for cmd in app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1190) {
        match cmd {
            HubCommand::ActivateSession(id) => {
                let _ = client.activate_session(&id).await.unwrap();
            }
            HubCommand::LoadSessionDetail(id) => {
                let detail = client.get_session(&id).await.unwrap();
                app.apply_session_detail(detail);
            }
            _ => {}
        }
    }
    assert!(app.editor.text().is_empty());

    app.open_switcher("", 1200);
    while let Some(idx) = app
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s2.id)
        && app.switcher.selected_idx != idx
    {
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1210);
    }
    for cmd in app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1220) {
        match cmd {
            HubCommand::ActivateSession(id) => {
                let _ = client.activate_session(&id).await.unwrap();
            }
            HubCommand::LoadSessionDetail(id) => {
                let detail = client.get_session(&id).await.unwrap();
                app.apply_session_detail(detail);
            }
            _ => {}
        }
    }
    assert_eq!(app.editor.text().trim_end(), "draft beta");

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), 1225);
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE), 1228);
    app.handle_key(key(KeyCode::Char('A'), KeyModifiers::SHIFT), 1230);
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE), 1240);
    let send_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1250);
    for cmd in send_cmds {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(&session_id, &req).await.unwrap();
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.active_messages()
            .iter()
            .any(|m| m.text.contains("ECHO:draft beta!"))
    })
    .await;

    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::ALT), 1300);
    assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
    app.handle_key(key(KeyCode::Char('/'), KeyModifiers::NONE), 1310);
    assert!(app.picker.search_mode);
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), 1320);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1330);
    assert_eq!(app.overlay, ActiveOverlay::ModelPicker);
    assert!(!app.picker.search_mode);

    let effort_cmds = app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE), 1335);
    assert!(effort_cmds.is_empty());
    let lock_cmds = app.handle_key(key(KeyCode::Char('L'), KeyModifiers::SHIFT), 1340);
    assert!(!lock_cmds.is_empty());
    let picker_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1350);
    assert_eq!(app.overlay, ActiveOverlay::None);
    for cmd in picker_cmds {
        if let HubCommand::UpdateModel { session_id, req } = cmd {
            client.update_model(&session_id, &req).await.unwrap();
        }
    }

    // Creating a new blank session and switching back must NOT delete the blank session.
    let blank = client
        .create_session(&CreateSessionRequest {
            cwd: root.to_string_lossy().to_string(),
            title: None,
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();
    let _ = client.activate_session(&blank.id).await.unwrap();
    app.apply_session_detail(client.get_session(&blank.id).await.unwrap());
    let _ = client.activate_session(&s1.id).await.unwrap();
    app.apply_session_detail(client.get_session(&s1.id).await.unwrap());
    drain_until(&mut app, &mut sse_rx, |a| {
        a.sessions.iter().any(|s| s.id == blank.id)
    })
    .await;
    // Also confirm the server bootstrap itself still lists the blank session.
    let boot_after = client.bootstrap().await.unwrap();
    assert!(boot_after.sessions.iter().any(|s| s.id == blank.id));
    assert_eq!(boot_after.active_session_id.as_deref(), Some(s1.id.as_str()));
    assert!(app.sessions.iter().any(|s| s.id == blank.id));
    assert_eq!(app.active_session_id.as_deref(), Some(s1.id.as_str()));
    app.open_switcher("", 1400);
    assert!(
        app.switcher
            .visible_rows()
            .0
            .iter()
            .any(|r| r.session_id == blank.id),
        "new blank chat disappeared from switcher after switching back to old chat"
    );

    sse_task.abort();
    srv.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn sse_burst_over_1000_turn_deltas_delivers_in_order_without_lag() {
    use agy_core::types::{ChatMessage, HubPayload, MessageRole};

    let base = PathBuf::from(format!("/tmp/agy-e2e-burst-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();

    let paths = resolve_hub_paths_from_env(
        Some(&base.join("run")),
        Some(&base.join("state")),
        Some(&base.join("data")),
        &base,
    );
    let (_lock, std_unix) = bind_standalone_uds(&paths).unwrap();
    let uds_listener = PeerCredUnixListener::from_std(std_unix).unwrap();
    let ctx = AppContext::new(
        &paths,
        Arc::new(StaticTailscaleProvider),
        Duration::from_secs(30),
        false,
    )
    .unwrap();
    let router = build_api_router(ctx.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(uds_listener, router).await;
    });

    let client = HubClient::from_unix(&paths.sock_path);
    let deadline = Instant::now() + Duration::from_secs(3);
    while client.health().await.is_err() {
        assert!(Instant::now() < deadline, "hub UDS health timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let mut app = App::new(base.display().to_string());
    app.apply_bootstrap(boot);

    let summary = client
        .create_session(&CreateSessionRequest {
            cwd: base.display().to_string(),
            title: Some("Burst".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
        })
        .await
        .unwrap();
    let det = client.get_session(&summary.id).await.unwrap();
    app.apply_session_detail(det);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    // Wait briefly so the SSE subscription attaches before emitting 1,200 events.
    tokio::time::sleep(Duration::from_millis(50)).await;
    {
        let mut st = ctx.state.lock().await;
        st.emit(HubPayload::MessageAppended {
            session_id: summary.id.clone(),
            message: ChatMessage {
                id: "burst-m1".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: 1_000,
                tool_calls: Vec::new(),
                is_recovered: false,
            },
        });
        for i in 0..1_200u32 {
            st.emit(HubPayload::TurnDelta {
                session_id: summary.id.clone(),
                message_id: "burst-m1".into(),
                text_delta: format!("{i},"),
                thought_delta: None,
            });
        }
    }

    let mut received_deltas = 0usize;
    let mut saw_snapshot_required = false;
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while received_deltas < 1_200 {
        assert!(
            Instant::now() < wait_deadline,
            "timed out after {received_deltas}/1200 deltas (snapshot_required={saw_snapshot_required})"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            if matches!(env.payload, HubPayload::SnapshotRequired { .. }) {
                saw_snapshot_required = true;
            }
            if matches!(env.payload, HubPayload::TurnDelta { .. }) {
                received_deltas += 1;
            }
            let _ = app.apply_envelope(env, 2_000);
        }
    }

    assert!(!saw_snapshot_required, "unexpected SnapshotRequired lag event");
    let expected: String = (0..1_200u32).map(|i| format!("{i},")).collect();
    let msg = app
        .active_messages()
        .iter()
        .find(|m| m.id == "burst-m1")
        .expect("missing burst-m1");
    assert_eq!(msg.text, expected);

    sse_task.abort();
    server_task.abort();
    let _ = fs::remove_dir_all(&base);
}
