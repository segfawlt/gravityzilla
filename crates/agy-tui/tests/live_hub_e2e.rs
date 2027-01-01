use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agy_hub::{
    AgyHubPaths, AppContext, InstanceLock, PeerCredUnixListener, TailscalePeerInfo,
    TailscaleStatusProvider, TailscaleWhoisTcpListener, bind_standalone_uds,
    build_agent_peers_router, build_operator_unix_router, build_remote_tcp_router,
    maybe_unlink_sockets, resolve_hub_paths_from_env,
};
use agy_protocol::session::{
    ChatMessage, LifecycleState, MessageRole, ModelEntry, PromptDelivery, SessionDetailEnvelope,
    SessionId, SessionPhase,
};
use agy_protocol::wire::{
    BootstrapResponse, CreateSessionRequest, HubEnvelope, HubPayload,
    MarkReadRequest, RenameSessionRequest, SendPromptRequest,
};
use agy_tui::app::{App, HubCommand};
use agy_tui::client::HubClient;
use agy_tui::state::AppModal;
use agy_tui::theme::ThemeStyles;
use agy_tui::ui;
use agy_tui::widgets::dms_theme::default_ghostty_fallback_palette;
use bytes::Bytes;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct StaticTailscaleProvider;

impl TailscaleStatusProvider for StaticTailscaleProvider {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async { Ok("segfawlt@github".to_string()) })
    }

    fn whois_login(
        &self,
        _peer_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async { Ok("segfawlt@github".to_string()) })
    }
}

struct TempBase(PathBuf);

impl TempBase {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "agy-tui-e2e-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        Self(base)
    }

    fn paths(&self) -> AgyHubPaths {
        resolve_hub_paths_from_env(
            Some(&self.0.join("run")),
            Some(&self.0.join("state")),
            Some(&self.0.join("data")),
            &self.0,
        )
    }
}

impl Drop for TempBase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct TestHubServer {
    ctx: AppContext,
    paths: AgyHubPaths,
    remote_addr: SocketAddr,
    lock: Option<InstanceLock>,
    tasks: Vec<JoinHandle<()>>,
}

impl TestHubServer {
    async fn start(base: &TempBase, acp_bin_override: Option<PathBuf>) -> Self {
        let paths = base.paths();
        let standalone = bind_standalone_uds(&paths).unwrap();
        let mut ctx = AppContext::new(
            &paths,
            Arc::new(StaticTailscaleProvider),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx.acp_bin_override = acp_bin_override;
        ctx.agent_dir = paths.state_dir.join("agent-isolated");
        ctx.cfg_path = paths.state_dir.join("pi-agy.json");
        fs::create_dir_all(&ctx.agent_dir).unwrap();

        let hub_listener = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
        let peers_listener = PeerCredUnixListener::from_std(standalone.peers_listener).unwrap();
        let std_tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_addr = std_tcp.local_addr().unwrap();
        let tcp_listener = TailscaleWhoisTcpListener::from_std(std_tcp).unwrap();

        let mut tasks = Vec::new();
        {
            let router = build_operator_unix_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(hub_listener, router)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            }));
        }
        {
            let router = build_agent_peers_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(peers_listener, router)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            }));
        }
        {
            let router = build_remote_tcp_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(
                    tcp_listener,
                    router.into_make_service_with_connect_info::<TailscalePeerInfo>(),
                )
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
            }));
        }

        let client = HubClient::from_unix(&paths.sock_path);
        let deadline = Instant::now() + Duration::from_secs(3);
        while client.health().await.is_err() {
            assert!(Instant::now() < deadline, "hub UDS health timed out");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        Self {
            ctx,
            paths,
            remote_addr,
            lock: Some(standalone.lock),
            tasks,
        }
    }

    async fn shutdown(mut self) {
        let _ = self.ctx.shutdown_tx.send(true);
        self.ctx.acp_manager().close_all().await;
        for t in self.tasks.drain(..) {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }
        self.lock.take();
        maybe_unlink_sockets(&self.paths.sock_path, &self.paths.peers_sock_path, false);
    }
}

fn test_theme() -> ThemeStyles {
    ThemeStyles::from_palette(default_ghostty_fallback_palette(false))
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

async fn drain_until(
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<HubEnvelope>,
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
        let _ = app.apply_envelope(env, 1_000);
    }
}

async fn http_tcp(
    addr: SocketAddr,
    method: Method,
    path: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = Request::builder().method(method).uri(path).header("host", "localhost");
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let req = builder
        .body(Full::new(Bytes::from(body.unwrap_or("").to_string())))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status().as_u16();
    let collected = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&collected).into_owned())
}

#[tokio::test]
async fn full_stack_uds_hub_acp_permission_cas_and_tui_render() {
    let base = TempBase::new("perm");
    let workspace_dir = base.0.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();

    let mock_agy = base.0.join("mock_agy.py");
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

    let srv = TestHubServer::start(&base, Some(mock_agy)).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(workspace_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);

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
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = app.select_viewed_session(&summary.id, 1_000);
    let det = client.get_session_detail(summary.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_000);

    for ch in "run check".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_000);
    }
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000);
    for cmd in cmds {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(session_id.as_str(), &req).await.unwrap();
        }
    }

    let perm_deadline = Instant::now() + Duration::from_secs(5);
    while app.replica.pending_dialogs.is_empty() {
        assert!(
            Instant::now() < perm_deadline,
            "timed out waiting for ACP permission dialog over SSE"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            let _ = app.apply_envelope(env, 2_000);
        }
    }

    let theme = test_theme();
    let mut term = Terminal::new(TestBackend::new(120, 26)).unwrap();
    let mut frame_out = None;
    term.draw(|f| {
        frame_out = Some(ui::render(
            f,
            &app.replica,
            &app.view,
            &app.modal,
            &theme,
            2_000,
        ));
    })
    .unwrap();
    app.apply_frame_output(frame_out.unwrap());
    assert!(screen_text(&term).contains("Write report.txt"));

    // Alt+A opens Session Board rather than hijacking the permission dialog.
    let board_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 2_400);
    assert!(board_cmds.is_empty());
    assert!(app.view.fullscreen_board);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT), 2_450);
    assert!(!app.view.fullscreen_board);

    // Open Toast Inbox (Alt+I) and press Enter on the first action (Allow) -> ReplyToastAction.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), 2_480);
    let allow_cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2_500);
    assert_eq!(allow_cmds.len(), 1);
    if let HubCommand::ReplyToastAction { toast_id, req } = &allow_cmds[0] {
        let first_status = client.reply_action(toast_id, req).await.unwrap();
        assert_eq!(first_status.as_u16(), 200);

        let dup_status = client
            .reply_action(
                toast_id,
                &agy_protocol::wire::ActionReplyRequest {
                    action_id: "opt_1".to_string(),
                    undo_token: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(dup_status.as_u16(), 409);
    } else {
        panic!("expected ReplyToastAction command, got {allow_cmds:?}");
    }

    let turn_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let has_verified = app
            .active_messages()
            .iter()
            .any(|m| m.text.contains("E2E_VERIFIED:allow_once"));
        if has_verified && app.replica.pending_dialogs.is_empty() {
            break;
        }
        assert!(
            Instant::now() < turn_deadline,
            "timed out waiting for E2E_VERIFIED assistant reply"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            let _ = app.apply_envelope(env, 3_000);
        }
    }

    term.draw(|f| {
        let out = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 3_000);
        app.apply_frame_output(out);
    })
    .unwrap();
    let final_screen = screen_text(&term);
    assert!(final_screen.contains("E2E_VERIFIED:allow_once"));

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn full_stack_persistent_acp_pid_mid_turn_queue_elicitation_and_zero_default_shortcuts() {
    let base = TempBase::new("pid");
    let workspace_dir = base.0.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();

    let mock_agy = base.0.join("mock_agy_persist.py");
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

    let srv = TestHubServer::start(&base, Some(mock_agy)).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(workspace_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);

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
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = app.select_viewed_session(&summary.id, 1_000);
    let det = client.get_session_detail(summary.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_000);

    let theme = test_theme();
    let mut term = Terminal::new(TestBackend::new(130, 30)).unwrap();
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_000);
    })
    .unwrap();
    let initial_screen = screen_text(&term);
    assert!(!initial_screen.contains("Alt+"));
    assert!(!initial_screen.contains("Ctrl+"));

    for ch in "start turn 1".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 1_000);
    }
    for cmd in app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_000) {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(session_id.as_str(), &req).await.unwrap();
        }
    }

    let elicit_deadline = Instant::now() + Duration::from_secs(5);
    while app.replica.pending_elicitations.is_empty() {
        assert!(
            Instant::now() < elicit_deadline,
            "timed out waiting for elicitation/create over SSE"
        );
        if let Ok(Some(env)) =
            tokio::time::timeout(Duration::from_millis(100), sse_rx.recv()).await
        {
            let _ = app.apply_envelope(env, 2_000);
        }
    }
    assert!(matches!(app.modal, AppModal::Elicitation { .. }));

    let turn2_req = SendPromptRequest {
        client_msg_id: "turn-2-msg".to_string(),
        text: "queued turn 2".to_string(),
        delivery: PromptDelivery::ImmediateOrQueue,
        attachments: Vec::new(),
    };
    client
        .send_prompt(summary.id.as_str(), &turn2_req)
        .await
        .unwrap();

    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 2_000);
    })
    .unwrap();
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
                pid2 = rest.split_whitespace().next().map(|s| s.to_string());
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
            let _ = app.apply_envelope(env, 3_000);
        }
    }

    assert_eq!(pid1, pid2, "Turn 2 must reuse the same persistent ACP child PID");
    assert!(
        app.active_messages()
            .iter()
            .any(|m| m.text.contains("ACTION=accept:BRANCH=main"))
    );

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn full_stack_uds_vim_composer_picker_search_lock_switcher_unarchive_and_r3_cas_close() {
    let base = TempBase::new("vim-r3");
    let mock_py = base.0.join("mock_acp.py");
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

    let srv = TestHubServer::start(&base, Some(mock_py)).await;
    // Seed a Gemini model so ModelPicker search (`g`) and effort/lock work deterministically.
    {
        let mut meta = srv.ctx.meta_store.write();
        meta.models.push(ModelEntry {
            id: "gemini-4-neon".into(),
            name: "Gemini 4 Neon".into(),
            family: "Gemini".into(),
            supported_efforts: vec![
                agy_protocol::session::EffortLevel::Low,
                agy_protocol::session::EffortLevel::Medium,
                agy_protocol::session::EffortLevel::High,
            ],
            ..Default::default()
        });
    }

    let client = HubClient::from_unix(&srv.paths.sock_path);
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let mut app = App::new(base.0.to_string_lossy().into_owned());
    let _ = app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<HubEnvelope>();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let s1 = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.to_string_lossy().into_owned(),
            title: Some("Alpha".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: Some("antigravity/gemini-4-neon".to_string()),
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .rename_session(
            s1.id.as_str(),
            &RenameSessionRequest {
                title: "Alpha".to_string(),
            },
        )
        .await
        .unwrap();
    let s2 = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.to_string_lossy().into_owned(),
            title: Some("Beta".to_string()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: Some("antigravity/gemini-4-neon".to_string()),
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();

    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.contains_key(&s1.id) && a.replica.sessions.contains_key(&s2.id)
    })
    .await;

    client.archive_session(s2.id.as_str()).await.unwrap();
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica
            .sessions
            .get(&s2.id)
            .is_some_and(|s| s.lifecycle.is_archived())
    })
    .await;

    let key = |code, mods| KeyEvent::new(code, mods);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::ALT), 1_000);
    assert!(app.modal.is_switcher());
    assert!(matches!(
        app.modal,
        AppModal::SessionSwitcher {
            search_mode: false,
            ..
        }
    ));

    // Closed s2 stays visible in the unified Alt+S Switcher below Opened; Shift+A does not toggle it.
    assert!(
        app.view
            .switcher
            .visible_rows()
            .0
            .iter()
            .any(|r| r.session_id == s2.id.as_str()),
        "closed session must be directly visible in unified switcher"
    );
    app.handle_key(key(KeyCode::Char('A'), KeyModifiers::SHIFT), 1_010);
    assert!(
        app.view
            .switcher
            .visible_rows()
            .0
            .iter()
            .any(|r| r.session_id == s2.id.as_str()),
        "Shift+A must not hide closed sessions"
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
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1_020);
    }
    for cmd in app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_030) {
        match cmd {
            HubCommand::UnarchiveSession(id) => {
                let updated = client.unarchive_session(id.as_str()).await.unwrap();
                app.replica.update_summary(updated);
            }
            HubCommand::LoadSessionDetail(id) => {
                let detail = client.get_session_detail(id.as_str()).await.unwrap();
                let follow = app.apply_session_detail(detail, 1_070);
                for f in follow {
                    if let HubCommand::MarkRead {
                        session_id,
                        up_to_seq,
                    } = f
                    {
                        let s = client.mark_read(session_id.as_str(), up_to_seq).await.unwrap();
                        app.replica.update_summary(s);
                    }
                }
            }
            HubCommand::MarkRead {
                session_id,
                up_to_seq,
            } => {
                let s = client.mark_read(session_id.as_str(), up_to_seq).await.unwrap();
                app.replica.update_summary(s);
            }
            _ => {}
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica
            .sessions
            .get(&s2.id)
            .is_some_and(|s| s.lifecycle.is_active() && !s.unread_done)
    })
    .await;
    assert_eq!(app.view.viewed_session_id(), Some(&s2.id));

    for ch in "draft beta wrong".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), 1_100);
    }
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), 1_110);
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE), 1_120);
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE), 1_130);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::NONE), 1_140);
    assert_eq!(app.view.composer_editor.text().trim_end(), "draft beta");

    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE), 1_150);
    assert_eq!(app.view.composer_editor.text(), "draft beta wrong");

    app.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL), 1_160);
    assert_eq!(app.view.composer_editor.text().trim_end(), "draft beta");

    app.open_switcher("", 1_170);
    assert!(app
        .view
        .switcher
        .visible_rows()
        .0
        .iter()
        .any(|r| r.session_id == s1.id.as_str()));
    while let Some(idx) = app
        .view
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s1.id.as_str())
        && app.view.switcher.selected_idx != idx
    {
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1_180);
    }
    for cmd in app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_190) {
        if let HubCommand::LoadSessionDetail(id) = cmd {
            let detail = client.get_session_detail(id.as_str()).await.unwrap();
            let _ = app.apply_session_detail(detail, 1_195);
        }
    }
    assert!(app.view.composer_editor.text().is_empty());

    app.open_switcher("", 1_200);
    while let Some(idx) = app
        .view
        .switcher
        .visible_rows()
        .0
        .iter()
        .position(|r| r.session_id == s2.id.as_str())
        && app.view.switcher.selected_idx != idx
    {
        app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1_210);
    }
    for cmd in app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_220) {
        if let HubCommand::LoadSessionDetail(id) = cmd {
            let detail = client.get_session_detail(id.as_str()).await.unwrap();
            let _ = app.apply_session_detail(detail, 1_222);
        }
    }
    assert_eq!(app.view.composer_editor.text().trim_end(), "draft beta");

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), 1_225);
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE), 1_228);
    app.handle_key(key(KeyCode::Char('A'), KeyModifiers::SHIFT), 1_230);
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE), 1_240);
    let send_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_250);
    for cmd in send_cmds {
        if let HubCommand::SendPrompt { session_id, req } = cmd {
            client.send_prompt(session_id.as_str(), &req).await.unwrap();
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.active_messages()
            .iter()
            .any(|m| m.text.contains("ECHO:draft beta!"))
            && a.active_summary()
                .is_some_and(|s| s.phase == SessionPhase::Idle)
    })
    .await;

    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::ALT), 1_300);
    assert!(matches!(app.modal, AppModal::ModelPicker(_)));
    app.handle_key(key(KeyCode::Char('/'), KeyModifiers::NONE), 1_310);
    assert!(matches!(
        app.modal,
        AppModal::ModelPicker(ref mp) if mp.search_mode
    ));
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), 1_320);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_330);
    assert!(matches!(
        app.modal,
        AppModal::ModelPicker(ref mp) if !mp.search_mode
    ));

    let effort_cmds = app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE), 1_335);
    assert!(effort_cmds.is_empty());
    let lock_cmds = app.handle_key(key(KeyCode::Char('L'), KeyModifiers::SHIFT), 1_340);
    assert!(lock_cmds.is_empty());
    let picker_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_350);
    assert_eq!(app.modal, AppModal::None);
    for cmd in picker_cmds {
        if let HubCommand::PatchModel { session_id, req } = cmd {
            let updated = client.patch_model(session_id.as_str(), &req).await.unwrap();
            app.replica.update_summary(updated);
        }
    }

    // R3: Creating a new blank untitled session and switching view back to s1 MUST keep blank alive.
    let blank = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.to_string_lossy().into_owned(),
            title: None,
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    drain_until(&mut app, &mut sse_rx, |a| a.replica.sessions.contains_key(&blank.id)).await;

    let _ = app.select_viewed_session(&blank.id, 1_360);
    let _ = app.apply_session_detail(client.get_session_detail(blank.id.as_str()).await.unwrap(), 1_365);
    let switch_cmds = app.select_viewed_session(&s1.id, 1_370);
    // Switch-away must NEVER issue a delete/archive command!
    assert!(!switch_cmds.iter().any(|c| matches!(
        c,
        HubCommand::DeleteSessionCas { .. } | HubCommand::ArchiveSession(_)
    )));
    let _ = app.apply_session_detail(client.get_session_detail(s1.id.as_str()).await.unwrap(), 1_375);

    let boot_after = client.bootstrap().await.unwrap();
    assert!(boot_after.sessions.iter().any(|s| s.id == blank.id));
    assert!(app.replica.sessions.contains_key(&blank.id));
    assert_eq!(app.view.viewed_session_id(), Some(&s1.id));
    app.open_switcher("", 1_400);
    assert!(
        app.view
            .switcher
            .visible_rows()
            .0
            .iter()
            .any(|r| r.session_id == blank.id.as_str()),
        "blank untitled session disappeared from switcher after switch-away"
    );
    app.modal = AppModal::None;

    // R3 CAS DELETE checks on Hub:
    // 1. Stale expected_rev -> 409 Conflict
    let stale_err = client
        .delete_session_cas(blank.id.as_str(), Some(blank.rev + 99), true)
        .await
        .unwrap_err();
    assert!(
        stale_err.contains("409"),
        "expected 409 Conflict on stale rev, got: {stale_err}"
    );

    // 2. Non-empty session s2 with only_if_empty=true -> 409 Conflict
    let s2_latest = client.get_session_detail(s2.id.as_str()).await.unwrap().summary;
    let non_empty_err = client
        .delete_session_cas(s2.id.as_str(), Some(s2_latest.rev), true)
        .await
        .unwrap_err();
    assert!(
        non_empty_err.contains("409"),
        "expected 409 Conflict on non-empty only_if_empty=true, got: {non_empty_err}"
    );

    // 3. Explicit close (Alt+X) on blank untitled session issues CAS DELETE ?expected_rev=<rev>&only_if_empty=true -> 200 OK
    let _ = app.select_viewed_session(&blank.id, 1_410);
    let _ = app.apply_session_detail(client.get_session_detail(blank.id.as_str()).await.unwrap(), 1_415);
    let close_cmds = app.handle_key(key(KeyCode::Char('x'), KeyModifiers::ALT), 1_420);
    match close_cmds.as_slice() {
        [HubCommand::DeleteSessionCas {
            session_id,
            expected_rev: Some(rev),
            only_if_empty: true,
        }] if session_id == &blank.id => {
            client
                .delete_session_cas(session_id.as_str(), Some(*rev), true)
                .await
                .unwrap();
        }
        other => panic!("expected DeleteSessionCas with only_if_empty=true, got {other:?}"),
    }
    drain_until(&mut app, &mut sse_rx, |a| !a.replica.sessions.contains_key(&blank.id)).await;

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn sse_burst_over_1000_turn_deltas_delivers_in_order_without_lag() {
    let base = TempBase::new("burst");
    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let mut app = App::new(base.0.display().to_string());
    let _ = app.apply_bootstrap(boot);

    let summary = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Burst".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = app.select_viewed_session(&summary.id, 1_000);
    let det = client.get_session_detail(summary.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_000);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    {
        let mut meta = srv.ctx.meta_store.write();
        meta.emit(HubPayload::MessageAppended {
            session_id: summary.id.0.clone(),
            message: ChatMessage {
                id: "burst-m1".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: 1_000,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
        });
        for i in 0..1_200u32 {
            meta.emit(HubPayload::TurnDelta {
                session_id: summary.id.0.clone(),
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
    srv.shutdown().await;
}

#[tokio::test]
async fn tailscale_remote_tcp_listener_hydrates_detail_and_marks_read_without_unarchiving() {
    let base = TempBase::new("tailscale-tcp");
    let srv = TestHubServer::start(&base, None).await;
    let uds_client = HubClient::from_unix(&srv.paths.sock_path);

    let s_arch = uds_client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Archived Session".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    uds_client.archive_session(s_arch.id.as_str()).await.unwrap();

    let s_active = uds_client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Remote Active".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();

    // Simulate a completed turn so unread_done becomes true with a valid hub seq.
    {
        let mut meta = srv.ctx.meta_store.write();
        let env = meta.emit(HubPayload::MessageAppended {
            session_id: s_active.id.0.clone(),
            message: ChatMessage {
                id: "m-remote-1".into(),
                role: MessageRole::Assistant,
                text: "Remote ready".into(),
                thought: None,
                created_at_ms: 1_000,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
        });
        if let Some(entry) = meta.sessions.get_mut(&s_active.id) {
            entry.last_completed_turn_seq = env.seq;
            entry.phase = SessionPhase::Idle;
            entry.rev += 1;
        }
    }

    // Funnel request must be rejected 403.
    let (funnel_code, _) = http_tcp(
        srv.remote_addr,
        Method::GET,
        "/v1/bootstrap",
        None,
        &[
            ("Tailscale-User-Login", "segfawlt@github"),
            ("Tailscale-Funnel-Request", "1"),
        ],
    )
    .await;
    assert_eq!(funnel_code, 403);

    // Valid remote client hydrates archived detail -> stays Archived.
    let (arch_code, arch_body) = http_tcp(
        srv.remote_addr,
        Method::GET,
        &format!("/v1/sessions/{}", s_arch.id),
        None,
        &[("Tailscale-User-Login", "segfawlt@github")],
    )
    .await;
    assert_eq!(arch_code, 200);
    let arch_det: SessionDetailEnvelope = serde_json::from_str(&arch_body).unwrap();
    assert!(matches!(arch_det.summary.lifecycle, LifecycleState::Archived { .. }));

    // Remote client hydrates active session & marks read via POST /v1/sessions/{id}/read.
    let (boot_code, boot_body) = http_tcp(
        srv.remote_addr,
        Method::GET,
        "/v1/bootstrap",
        None,
        &[("Tailscale-User-Login", "segfawlt@github")],
    )
    .await;
    assert_eq!(boot_code, 200);
    let boot: BootstrapResponse = serde_json::from_str(&boot_body).unwrap();
    let s_active_boot = boot
        .sessions
        .iter()
        .find(|s| s.id == s_active.id)
        .expect("active session present");
    assert!(s_active_boot.unread_done);

    let read_body = serde_json::to_string(&MarkReadRequest {
        up_to_seq: s_active_boot.last_completed_turn_seq,
    })
    .unwrap();
    let (read_code, read_resp) = http_tcp(
        srv.remote_addr,
        Method::POST,
        &format!("/v1/sessions/{}/read", s_active.id),
        Some(&read_body),
        &[("Tailscale-User-Login", "segfawlt@github")],
    )
    .await;
    assert_eq!(read_code, 200);
    let updated: agy_protocol::session::SessionSummaryLite =
        serde_json::from_str(&read_resp).unwrap();
    assert!(!updated.unread_done);

    // Confirm rendering works via ui::render for Remote Active as well.
    let mut app = App::new(base.0.display().to_string());
    let _ = app.apply_bootstrap(boot);
    let _ = app.select_viewed_session(&SessionId::from(s_active.id.as_str()), 1_000);
    let det_active = uds_client
        .get_session_detail(s_active.id.as_str())
        .await
        .unwrap();
    let _ = app.apply_session_detail(det_active, 1_100);
    let theme = test_theme();
    let mut term = Terminal::new(TestBackend::new(120, 28)).unwrap();
    term.draw(|f| {
        let out = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 1_100);
        assert!(!out.hit_map.left_card_hitboxes.is_empty());
    })
    .unwrap();

    srv.shutdown().await;
}

#[tokio::test]
async fn full_stack_orca_triage_hotkeys_cas_conflict_recovery_and_dag_unblock_toast_undo() {
    let base = TempBase::new("triage-e2e");
    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let mut app = App::new(base.0.display().to_string());
    let _ = app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let s1 = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Dependent Auth".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let s2 = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Upstream Blocker".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();

    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.contains_key(&s1.id) && a.replica.sessions.contains_key(&s2.id)
    })
    .await;

    // Focus left triage rail, select s1, press 'c' to edit cluster, type "auth", Tab to WaitingOn,
    // check s2, and press Enter.
    let key = |code, mods| KeyEvent::new(code, mods);
    app.handle_key(key(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE), 1_010);
    for ch in "auth".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), 1_015);
    }
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE), 1_020);
    app.handle_key(key(KeyCode::Char(' '), KeyModifiers::NONE), 1_025);
    let cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_030);
    for cmd in cmds {
        if let HubCommand::PatchTriage { session_id, req } = cmd {
            let updated = client
                .patch_triage_cas(session_id.as_str(), &req)
                .await
                .unwrap();
            app.replica.update_summary(updated);
            app.sync_frozen_slots(1_035);
        }
    }

    // Direct 'p' hotkey in left sidebar parks s1.
    let park_cmds = app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE), 1_040);
    assert_eq!(park_cmds.len(), 1);
    for cmd in park_cmds {
        if let HubCommand::PatchTriage { session_id, req } = cmd {
            let updated = client
                .patch_triage_cas(session_id.as_str(), &req)
                .await
                .unwrap();
            app.replica.update_summary(updated);
            app.sync_frozen_slots(2_600);
        }
    }

    let theme = test_theme();
    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    app.flush_expired_freezes(3_000);
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 3_000);
    })
    .unwrap();
    let rendered = screen_text(&term);
    let folder_name = base
        .0
        .file_name()
        .unwrap()
        .to_string_lossy();
    let expected_hdr: String = folder_name.chars().take(28).collect();
    assert!(rendered.contains(&expected_hdr));
    assert!(rendered.contains("⏸ parked"));
    assert!(rendered.contains("[auth]"));
    assert!(rendered.contains("wait:1"));

    // Simulate stale expected_triage_rev 409 Conflict via TriageEditor and verify reopen + retry.
    let stale_req = agy_protocol::wire::PatchTriageRequest {
        expected_triage_rev: 1,
        parked: Some(true),
        cluster: Some(Some("auth-v2".into())),
        waiting_on: Some(std::collections::BTreeSet::from([s2.id.clone()])),
        heavy_next: None,
        disposition: None,
    };
    let cas_err = client
        .patch_triage_cas(s1.id.as_str(), &stale_req)
        .await
        .unwrap_err();
    app.on_patch_triage_error(
        &s1.id,
        &stale_req,
        cas_err.latest.map(|b| *b),
        cas_err.message,
        3_100,
    );
    assert!(matches!(app.modal, AppModal::TriageEditor(_)));
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &app.modal, &theme, 3_100);
    })
    .unwrap();
    assert!(screen_text(&term).contains("stale triage_rev"));

    let retry_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 3_120);
    for cmd in retry_cmds {
        if let HubCommand::PatchTriage { session_id, req } = cmd {
            let updated = client
                .patch_triage_cas(session_id.as_str(), &req)
                .await
                .unwrap();
            assert_eq!(updated.triage.cluster.as_deref(), Some("auth-v2"));
            app.replica.update_summary(updated);
            app.sync_frozen_slots(3_130);
        }
    }

    // Archive blocker s2 -> auto-unparks s1 to NeedsDecision, and test percent-encoded undo toast_id (`undo:...`).
    client.archive_session(s2.id.as_str()).await.unwrap();
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.get(&s1.id).is_some_and(|s| {
            s.bucket == Some(agy_protocol::triage::TriageBucket::NeedsDecision)
                && !s.lifecycle.is_parked()
        }) && !a.replica.toast_inbox.is_empty()
    })
    .await;

    let undo_cmds = app.handle_key(key(KeyCode::Char('z'), KeyModifiers::ALT), 3_200);
    assert_eq!(undo_cmds.len(), 1);
    for cmd in undo_cmds {
        if let HubCommand::ReplyToastAction { toast_id, req } = cmd {
            let status = client.reply_action(&toast_id, &req).await.unwrap();
            assert_eq!(status.as_u16(), 200);
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica
            .sessions
            .get(&s2.id)
            .is_some_and(|s| s.lifecycle.is_active())
    })
    .await;

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn live_two_client_config_updated_preserves_sidebar_widths() {
    let base = TempBase::new("rf5-config-sync");
    let srv = TestHubServer::start(&base, None).await;
    let client1 = HubClient::from_unix(&srv.paths.sock_path);
    let client2 = HubClient::from_unix(&srv.paths.sock_path);

    let boot2 = client2.bootstrap().await.unwrap();
    let since2 = (boot2.hub_epoch, boot2.snapshot_seq);
    let cfg2_init = client2.get_config().await.unwrap();
    let mut app2 = App::new(base.0.display().to_string());
    app2.view.apply_incoming_ui_config(cfg2_init);
    let _ = app2.apply_bootstrap(boot2);

    let (sse_tx2, mut sse_rx2) = mpsc::unbounded_channel();
    let sse_client2 = client2.clone();
    let sse_task2 = tokio::spawn(async move {
        let _ = sse_client2.stream_events(Some(since2), sse_tx2).await;
    });

    let mut cfg1 = client1.get_config().await.unwrap();
    cfg1.session_mux.sidebar_width = Some(30);
    cfg1.margin_overview.sidebar_width = Some(40);
    let saved1 = client1.post_config(&cfg1).await.unwrap();
    assert_eq!(saved1.session_mux.sidebar_width, Some(30));
    assert_eq!(saved1.margin_overview.sidebar_width, Some(40));

    let mut saw_fetch_ui_config = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !saw_fetch_ui_config {
        let env = tokio::time::timeout(Duration::from_millis(500), sse_rx2.recv())
            .await
            .expect("SSE timeout waiting for ConfigUpdated")
            .expect("SSE channel closed");
        let cmds = app2.apply_envelope(env, 1_000);
        if cmds.contains(&HubCommand::FetchUiConfig) {
            saw_fetch_ui_config = true;
            let fetched = client2.get_config().await.unwrap();
            app2.view.apply_incoming_ui_config(fetched);
        }
    }
    assert!(saw_fetch_ui_config, "expected ConfigUpdated to emit FetchUiConfig");
    assert_eq!(app2.view.ui_config.session_mux.sidebar_width, Some(30));
    assert_eq!(app2.view.ui_config.margin_overview.sidebar_width, Some(40));

    app2.view.ui_config.auto_compact.warn_pct = Some(72);
    let _ = client2.post_config(&app2.view.ui_config).await.unwrap();

    let final_hub_cfg = client1.get_config().await.unwrap();
    assert_eq!(final_hub_cfg.auto_compact.warn_pct, Some(72));
    assert_eq!(final_hub_cfg.session_mux.sidebar_width, Some(30));
    assert_eq!(final_hub_cfg.margin_overview.sidebar_width, Some(40));

    sse_task2.abort();
    srv.shutdown().await;
}

struct CountingTlsListener {
    inner: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    accept_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl axum::serve::Listener for CountingTlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((tcp, peer_addr)) = self.inner.accept().await else {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            };
            self.accept_count.fetch_add(1, Ordering::SeqCst);
            if let Ok(tls) = self.acceptor.accept(tcp).await {
                return (tls, peer_addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

fn generate_self_signed_tls_material(
    dir: &std::path::Path,
) -> (
    rustls_pki_types::CertificateDer<'static>,
    rustls_pki_types::PrivateKeyDer<'static>,
    tokio_rustls::rustls::RootCertStore,
) {
    let cert_pem = dir.join("cert.pem");
    let key_pem = dir.join("key.pem");
    let cert_der_path = dir.join("cert.der");
    let key_der_path = dir.join("key.der");

    let req_out = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
        ])
        .arg(&key_pem)
        .arg("-out")
        .arg(&cert_pem)
        .args([
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature",
            "-addext",
            "extendedKeyUsage=serverAuth",
        ])
        .output()
        .expect("spawn openssl req");
    assert!(
        req_out.status.success(),
        "openssl req failed: {}",
        String::from_utf8_lossy(&req_out.stderr)
    );

    let cert_conv = std::process::Command::new("openssl")
        .args(["x509", "-in"])
        .arg(&cert_pem)
        .args(["-outform", "DER", "-out"])
        .arg(&cert_der_path)
        .output()
        .expect("spawn openssl x509");
    assert!(
        cert_conv.status.success(),
        "openssl x509 failed: {}",
        String::from_utf8_lossy(&cert_conv.stderr)
    );

    let key_conv = std::process::Command::new("openssl")
        .args(["pkcs8", "-topk8", "-nocrypt", "-in"])
        .arg(&key_pem)
        .args(["-outform", "DER", "-out"])
        .arg(&key_der_path)
        .output()
        .expect("spawn openssl pkcs8");
    assert!(
        key_conv.status.success(),
        "openssl pkcs8 failed: {}",
        String::from_utf8_lossy(&key_conv.stderr)
    );

    let cert_bytes = fs::read(&cert_der_path).unwrap();
    let key_bytes = fs::read(&key_der_path).unwrap();
    let cert_der = rustls_pki_types::CertificateDer::from(cert_bytes);
    let key_der = rustls_pki_types::PrivateKeyDer::Pkcs8(
        rustls_pki_types::PrivatePkcs8KeyDer::from(key_bytes),
    );
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.add(cert_der.clone()).unwrap();
    (cert_der, key_der, roots)
}

#[tokio::test]
async fn remote_https_tls_pooling_sse_isolation_and_unreachable_fail_fast() {
    let base = TempBase::new("remote-tls");
    let workspace_dir = base.0.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    let paths = base.paths();
    fs::create_dir_all(&paths.state_dir).unwrap();

    let ctx = AppContext::new(
        &paths,
        Arc::new(StaticTailscaleProvider),
        Duration::from_secs(60),
        false,
    )
    .unwrap();

    let (cert_der, key_der, roots) = generate_self_signed_tls_material(&base.0);
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let mut server_cfg = tokio_rustls::rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let accept_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = CountingTlsListener {
        inner: tcp,
        acceptor,
        accept_count: accept_count.clone(),
    };

    let router = build_remote_tcp_router(ctx.clone()).layer(axum::middleware::from_fn(
        |mut req: Request<axum::body::Body>, next: axum::middleware::Next| async move {
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                TailscalePeerInfo::new(SocketAddr::from(([127, 0, 0, 1], 1))),
            ));
            req.headers_mut().insert(
                "tailscale-user-login",
                http::HeaderValue::from_static("segfawlt@github"),
            );
            next.run(req).await
        },
    ));
    let mut shutdown_rx = ctx.shutdown_tx.subscribe();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router.into_make_service())
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            })
            .await;
    });

    let client = HubClient::from_https_with_roots(
        &format!("https://127.0.0.1:{port}"),
        roots.clone(),
        true,
    )
    .unwrap();

    client.health().await.unwrap();
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let created = client
        .create_session(&CreateSessionRequest {
            cwd: workspace_dir.display().to_string(),
            title: Some("Remote TLS".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = client.mark_read(created.id.as_str(), 1).await.unwrap();
    let mut cfg = client.get_config().await.unwrap();
    cfg.auto_compact.enabled = false;
    let saved_cfg = client.post_config(&cfg).await.unwrap();
    assert!(!saved_cfg.auto_compact.enabled);
    assert_eq!(
        accept_count.load(Ordering::SeqCst),
        1,
        "all sequential REST calls must reuse the single pooled TLS connection"
    );

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let sse_ready_deadline = Instant::now() + Duration::from_secs(3);
    while ctx.active_sse_clients.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < sse_ready_deadline,
            "timed out waiting for TLS SSE client to register"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let renamed = client
        .rename_session(
            created.id.as_str(),
            &RenameSessionRequest {
                title: "Remote TLS Renamed".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.title, "Remote TLS Renamed");

    let mut saw_rename = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !saw_rename {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for TLS SSE rename update");
        let env = tokio::time::timeout(rem, sse_rx.recv())
            .await
            .expect("SSE timeout")
            .expect("SSE closed");
        if let HubPayload::SessionUpsert { session } = env.payload
            && session.id == created.id
            && session.title == "Remote TLS Renamed"
        {
            saw_rename = true;
        }
    }

    assert_eq!(
        accept_count.load(Ordering::SeqCst),
        2,
        "expected exactly 2 TCP accepts: 1 pooled REST + 1 dedicated SSE"
    );

    sse_task.abort();
    let _ = ctx.shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;

    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let dead_client = HubClient::from_https_with_roots(
        &format!("https://127.0.0.1:{dead_port}"),
        roots,
        true,
    )
    .unwrap();
    let start = Instant::now();
    assert!(dead_client.ensure_hub_running().await.is_err());
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "unreachable remote ensure_hub_running took {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn full_stack_session_board_dual_monitor_focus_auto_reset_margin_peek_and_close_undo() {
    use agy_protocol::wire::FocusSessionRequest;
    use agy_tui::state::view::FocusPane;

    let base = TempBase::new("board-dual-e2e");
    let srv = TestHubServer::start(&base, None).await;
    let client1 = HubClient::from_unix(&srv.paths.sock_path);
    let client2 = HubClient::from_unix(&srv.paths.sock_path);

    let boot1 = client1.bootstrap().await.unwrap();
    let since1 = (boot1.hub_epoch, boot1.snapshot_seq);
    let mut mon1 = App::new(base.0.display().to_string());
    let _ = mon1.apply_bootstrap(boot1);

    let boot2 = client2.bootstrap().await.unwrap();
    let since2 = (boot2.hub_epoch, boot2.snapshot_seq);
    let mut mon2 = App::new(base.0.display().to_string());
    let _ = mon2.apply_bootstrap(boot2);
    mon2.view.board_only = true;
    mon2.view.fullscreen_board = true;

    let (sse_tx1, mut sse_rx1) = mpsc::unbounded_channel();
    let c1 = client1.clone();
    let sse_task1 = tokio::spawn(async move {
        let _ = c1.stream_events(Some(since1), sse_tx1).await;
    });
    let (sse_tx2, mut sse_rx2) = mpsc::unbounded_channel();
    let c2 = client2.clone();
    let sse_task2 = tokio::spawn(async move {
        let _ = c2.stream_events(Some(since2), sse_tx2).await;
    });

    let sa = client1
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Alpha Session".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let sb = client1
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Beta Target".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let sc = client1
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Gamma Peek".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();

    drain_until(&mut mon1, &mut sse_rx1, |a| {
        a.replica.sessions.contains_key(&sa.id)
            && a.replica.sessions.contains_key(&sb.id)
            && a.replica.sessions.contains_key(&sc.id)
    })
    .await;
    drain_until(&mut mon2, &mut sse_rx2, |a| {
        a.replica.sessions.contains_key(&sa.id)
            && a.replica.sessions.contains_key(&sb.id)
            && a.replica.sessions.contains_key(&sc.id)
    })
    .await;

    mon1.view.viewed_chat = agy_tui::state::view::ViewedChat::Session(sa.id.clone());
    mon2.view.board_cursor_id = Some(sb.id.clone());

    let theme = test_theme();
    let mut term2 = Terminal::new(TestBackend::new(160, 42)).unwrap();
    term2
        .draw(|f| {
            let out = ui::render(f, &mon2.replica, &mon2.view, &mon2.modal, &theme, 2_000);
            mon2.view.hit_map = out.hit_map;
        })
        .unwrap();
    let txt = screen_text(&term2);
    assert!(txt.contains("SESSION BOARD"));
    assert!(txt.contains("--board"));

    // Pin session B with 'f' -> [1ST] (heavy_next = true)
    let key = |code, mods| KeyEvent::new(code, mods);
    let f_cmds = mon2.handle_key(key(KeyCode::Char('f'), KeyModifiers::NONE), 2_010);
    for cmd in f_cmds {
        if let HubCommand::PatchTriage { session_id, req } = cmd {
            let updated = client2
                .patch_triage_cas(session_id.as_str(), &req)
                .await
                .unwrap();
            mon2.replica.update_summary(updated);
        }
    }
    assert!(
        mon2.replica
            .sessions
            .get(&sb.id)
            .is_some_and(|s| s.triage.heavy_next)
    );

    // Press Enter on B in Monitor-2 -> FocusSession broadcast -> Monitor-1 switches to B + focuses CenterComposer
    let enter_cmds = mon2.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 2_020);
    let mut focus_sent = false;
    for cmd in enter_cmds {
        if let HubCommand::FocusSession {
            session_id,
            focus_composer,
        } = cmd
        {
            client2
                .focus_session(
                    session_id.as_str(),
                    &FocusSessionRequest {
                        origin_client_id: mon2.view.client_id.clone(),
                        focus_composer,
                    },
                )
                .await
                .unwrap();
            focus_sent = true;
        }
    }
    assert!(focus_sent, "Enter on board should emit FocusSession");
    drain_until(&mut mon1, &mut sse_rx1, |a| {
        a.view.viewed_session_id() == Some(&sb.id)
    })
    .await;
    assert_eq!(mon1.view.focus, FocusPane::CenterComposer);
    assert!(!mon1.view.fullscreen_board);

    // Monitor-2 ignores its own echo & keeps fullscreen_board = true
    assert!(mon2.view.fullscreen_board);

    // Submit a prompt on B from Monitor-1 -> hub auto-clears heavy_next on turn start
    client1
        .send_prompt(
            sb.id.as_str(),
            &SendPromptRequest {
                client_msg_id: "board-auto-reset-1".into(),
                text: "Start work on B".into(),
                delivery: PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .expect("send_prompt on monitor 1");
    drain_until(&mut mon2, &mut sse_rx2, |a| {
        a.replica
            .sessions
            .get(&sb.id)
            .is_some_and(|s| !s.triage.heavy_next)
    })
    .await;

    // Peek Margin Overview on C from Monitor-2 without clobbering Monitor-1's viewed_session_id (B).
    // Docked Margin starts ON by default; press 'm' to hide, move to C, then press 'm' to show for C.
    assert!(mon2.view.board_margin_peek_open);
    mon2.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE), 2_090);
    assert!(!mon2.view.board_margin_peek_open);
    mon2.view.board_cursor_id = Some(sc.id.clone());
    let m_cmds = mon2.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE), 2_100);
    for cmd in m_cmds {
        if let HubCommand::LoadSessionMargin(id) = cmd {
            let margin = client2.get_session_margin(id.as_str()).await.unwrap();
            mon2.replica.update_margin(&id, margin);
        }
    }
    assert!(mon2.replica.margin_cache.contains_key(&sc.id));
    assert_eq!(mon1.view.viewed_session_id(), Some(&sb.id));

    term2
        .draw(|f| {
            let out = ui::render(f, &mon2.replica, &mon2.view, &mon2.modal, &theme, 2_110);
            mon2.view.hit_map = out.hit_map;
        })
        .unwrap();
    assert!(mon2.view.hit_map.board_margin_docked);
    let m_txt = screen_text(&term2);
    assert!(m_txt.contains("Margin"));
    assert!(m_txt.contains("m hide"));

    // Close peek with 'm', mark C Done with 'D', close all Done with 'X', undo with 'u'
    mon2.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE), 2_120);
    let e_cmds = mon2.handle_key(key(KeyCode::Char('D'), KeyModifiers::SHIFT), 2_130);
    for cmd in e_cmds {
        if let HubCommand::PatchTriage { session_id, req } = cmd {
            let updated = client2
                .patch_triage_cas(session_id.as_str(), &req)
                .await
                .unwrap();
            mon2.replica.update_summary(updated);
        }
    }
    let big_x_cmds = mon2.handle_key(key(KeyCode::Char('X'), KeyModifiers::SHIFT), 2_140);
    assert!(!big_x_cmds.is_empty());
    for cmd in big_x_cmds {
        if let HubCommand::ArchiveSession(id) = cmd {
            client2.archive_session(id.as_str()).await.unwrap();
        }
    }
    drain_until(&mut mon2, &mut sse_rx2, |a| {
        a.replica
            .sessions
            .get(&sc.id)
            .is_some_and(|s| !s.lifecycle.is_active())
    })
    .await;

    let undo_cmds = mon2.handle_key(key(KeyCode::Char('u'), KeyModifiers::NONE), 2_150);
    assert!(!undo_cmds.is_empty());
    for cmd in undo_cmds {
        if let HubCommand::UnarchiveSession(id) = cmd {
            client2.unarchive_session(id.as_str()).await.unwrap();
        }
    }
    drain_until(&mut mon2, &mut sse_rx2, |a| {
        a.replica
            .sessions
            .get(&sc.id)
            .is_some_and(|s| s.lifecycle.is_active())
    })
    .await;

    // Permanent delete via 'd' -> ConfirmDelete ('y') -> DeleteSessionCas
    mon2.view.board_cursor_id = Some(sc.id.clone());
    mon2.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE), 2_160);
    assert!(matches!(mon2.modal, AppModal::ConfirmDelete { .. }));
    let del_cmds = mon2.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE), 2_170);
    for cmd in del_cmds {
        if let HubCommand::DeleteSessionCas {
            session_id,
            expected_rev,
            only_if_empty,
        } = cmd
        {
            client2
                .delete_session_cas(session_id.as_str(), expected_rev, only_if_empty)
                .await
                .unwrap();
        }
    }
    drain_until(&mut mon2, &mut sse_rx2, |a| {
        !a.replica.sessions.contains_key(&sc.id)
    })
    .await;

    sse_task1.abort();
    sse_task2.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn live_hub_revert_redo_syncs_across_two_tui_clients() {
    let base = TempBase::new("revert-redo-sync");
    let work_dir = base.0.join("plain");
    fs::create_dir_all(&work_dir).unwrap();
    let srv = TestHubServer::start(&base, None).await;
    let client1 = HubClient::from_unix(srv.paths.sock_path.clone());
    let client2 = HubClient::from_unix(srv.paths.sock_path.clone());

    let boot1 = client1.bootstrap().await.unwrap();
    let boot2 = client2.bootstrap().await.unwrap();
    let mut app1 = App::new(work_dir.display().to_string());
    let mut app2 = App::new(work_dir.display().to_string());
    let _ = app1.apply_bootstrap(boot1);
    let _ = app2.apply_bootstrap(boot2);

    let (tx1, mut rx1) = mpsc::unbounded_channel();
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    let c1 = client1.clone();
    let c2 = client2.clone();
    let t1 = tokio::spawn(async move {
        let _ = c1.stream_events(Some((app1.replica.hub_epoch, app1.replica.last_seq)), tx1).await;
    });
    let t2 = tokio::spawn(async move {
        let _ = c2.stream_events(Some((app2.replica.hub_epoch, app2.replica.last_seq)), tx2).await;
    });

    let created = client1
        .create_session(&CreateSessionRequest {
            cwd: work_dir.display().to_string(),
            title: Some("Revert E2E".into()),
            auto_worktree_slug: None,
            parent_id: None,
            model_id: None,
            organizer_triage: false,
            ..Default::default()
        })
        .await
        .unwrap();
    drain_until(&mut app1, &mut rx1, |a| a.replica.sessions.contains_key(&created.id)).await;
    drain_until(&mut app2, &mut rx2, |a| a.replica.sessions.contains_key(&created.id)).await;

    let _ = app1.select_viewed_session(&created.id, 1_000);
    let _ = app2.select_viewed_session(&created.id, 1_000);
    let d1 = client1.get_session_detail(created.id.as_str()).await.unwrap();
    let d2 = client2.get_session_detail(created.id.as_str()).await.unwrap();
    app1.apply_session_detail(d1, 1_001);
    app2.apply_session_detail(d2, 1_001);

    client1
        .send_prompt(
            created.id.as_str(),
            &SendPromptRequest {
                client_msg_id: "e2e-p1".into(),
                text: "first question".into(),
                delivery: PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    drain_until(&mut app1, &mut rx1, |a| {
        a.replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.messages.iter().any(|m| m.text == "first question"))
    })
    .await;
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.messages.iter().any(|m| m.text == "first question"))
    })
    .await;
    // Wait for mock turn to settle idle before revert/redo.
    drain_until(&mut app1, &mut rx1, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.phase == SessionPhase::Idle)
    })
    .await;

    // Alt+U on client 1 -> revert via HTTP -> SSE TranscriptReplaced clears client 2.
    let rev_cmds = app1.handle_key(
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT),
        1_100,
    );
    assert_eq!(rev_cmds, vec![HubCommand::RevertTurn(created.id.clone())]);
    let rev_resp = client1.revert_turn(created.id.as_str()).await.unwrap();
    app1.apply_turn_revert_response(&created.id, rev_resp);
    assert_eq!(app1.view.composer_editor.text, "first question");
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.messages.is_empty())
    })
    .await;

    // /redo on client 1 -> redo via HTTP -> SSE TranscriptReplaced restores client 2.
    app1.view.composer_editor.set_text("/redo".to_string());
    app1.view.composer_editor.enter_insert_mode();
    let redo_cmds = app1.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_200);
    assert_eq!(redo_cmds, vec![HubCommand::RedoTurn(created.id.clone())]);
    let redo_resp = client1.redo_turn(created.id.as_str()).await.unwrap();
    app1.apply_turn_revert_response(&created.id, redo_resp);
    assert_eq!(app1.view.composer_editor.text, "");
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .active_detail
            .as_ref()
            .is_some_and(|d| d.messages.iter().any(|m| m.text == "first question"))
    })
    .await;

    t1.abort();
    t2.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn draft_chat_stays_local_until_send_then_materializes_atomically_on_live_hub() {
    let base = TempBase::new("draft-until-send");
    let work_dir = base.0.join("repo");
    fs::create_dir_all(&work_dir).unwrap();

    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(work_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);
    assert!(app.view.is_draft());

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    // Opening the new-chat popup and confirming choice 0 emits zero hub commands and creates zero sessions.
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::ALT), 1_000)
            .is_empty()
    );
    assert_eq!(
        app.modal,
        agy_tui::state::modal::AppModal::NewChat { selected_idx: 0 }
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_005)
            .is_empty()
    );
    assert_eq!(app.modal, agy_tui::state::modal::AppModal::None);
    app.view.composer_editor.set_text("/effort high");
    app.view.composer_editor.enter_insert_mode();
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_010)
            .is_empty()
    );
    app.view.composer_editor.set_text("/mode plan");
    app.view.composer_editor.enter_insert_mode();
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_020)
            .is_empty()
    );
    let before_boot = client.bootstrap().await.unwrap();
    assert!(before_boot.sessions.is_empty());

    // Submitting sends a single atomic POST /v1/sessions with initial_prompt.
    app.view.composer_editor.set_text("hello atomic draft");
    app.view.composer_editor.enter_insert_mode();
    let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1_030);
    assert_eq!(cmds.len(), 1);
    let (req, snap) = match cmds.into_iter().next().unwrap() {
        HubCommand::CreateSessionAndSend {
            req,
            draft_snapshot,
        } => (*req, *draft_snapshot),
        other => panic!("expected CreateSessionAndSend, got {other:?}"),
    };
    let created = client.create_session(&req).await.unwrap();
    assert!(created.touched);
    assert!(created.message_count >= 1);
    assert_eq!(created.title, "hello atomic draft");
    assert_eq!(created.mode, agy_protocol::session::PermissionMode::Plan);
    assert_eq!(
        created.desired_effort,
        agy_protocol::session::EffortLevel::High
    );
    app.complete_draft_submission(
        created.clone(),
        snap.submission_id,
        snap.home_guard_approved,
        1_040,
    );
    let det = client.get_session_detail(created.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_050);

    // Ensure zero "(empty session)" upserts and SessionUpsert precedes MessageAppended on SSE.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut saw_upsert = false;
    while let Ok(env) = sse_rx.try_recv() {
        match env.payload {
            HubPayload::SessionUpsert { session } => {
                assert_ne!(session.title, "(empty session)");
                if session.id == created.id {
                    saw_upsert = true;
                }
            }
            HubPayload::MessageAppended { session_id, .. } if session_id == created.id.0 => {
                assert!(saw_upsert, "SessionUpsert must arrive before MessageAppended");
            }
            _ => {}
        }
    }
    assert!(saw_upsert, "expected SessionUpsert for created session");
    let after_boot = client.bootstrap().await.unwrap();
    assert_eq!(after_boot.sessions.len(), 1);
    assert_eq!(after_boot.sessions[0].id, created.id);
    assert!(
        app.active_messages()
            .iter()
            .any(|m| m.text == "hello atomic draft")
    );

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn live_hub_sse_turn_renders_compact_rollup_spacing_and_persisted_footer() {
    let base = TempBase::new("compact-rollup-e2e");
    let script = base.0.join("mock-acp-rollup.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "sessionId":"acp-rollup-1",
            "configOptions":[
                {"id":"model","category":"model","currentValue":"m-neon","options":[{"value":"m-neon","name":"Neon Test"}]}
            ]
        }}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","kind":"read","title":"File src/lib.rs","status":"completed"}}}) + "\n")
        sys.stdout.flush()
        time.sleep(1.05)
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"All done."}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let srv = TestHubServer::start(&base, Some(script)).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);
    let boot = client.bootstrap().await.unwrap();
    let mut app = App::new(base.0.display().to_string());
    app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel::<HubEnvelope>();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(None, sse_tx).await;
    });

    let sess = client
        .create_session(&CreateSessionRequest {
            cwd: base.0.display().to_string(),
            title: Some("Rollup E2E".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    {
        let mut meta = srv.ctx.meta_store.write();
        let e = meta.sessions.get_mut(&sess.id).unwrap();
        e.model_id = "m-neon".into();
        e.model_name = "Neon Test".into();
    }
    let det = client.get_session_detail(sess.id.as_str()).await.unwrap();
    app.replica.sessions.insert(sess.id.clone(), det.summary.clone());
    app.view.switch_session_draft(Some(&sess.id));
    app.replica.begin_hydration(sess.id.clone());
    let _ = app.apply_session_detail(det, 1_000);

    client
        .send_prompt(
            sess.id.as_str(),
            &SendPromptRequest {
                client_msg_id: "c-rollup-1".into(),
                text: "check rollup".into(),
                delivery: PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        while let Ok(env) = sse_rx.try_recv() {
            let _ = app.apply_envelope(env, 2_000);
        }
        let idle_done = app
            .replica
            .sessions
            .get(&sess.id)
            .is_some_and(|s| s.phase == SessionPhase::Idle && s.last_completed_turn_seq > 0);
        if idle_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    while let Ok(env) = sse_rx.try_recv() {
        let _ = app.apply_envelope(env, 2_100);
    }

    let asst_id = app
        .active_messages()
        .iter()
        .find(|m| m.role == MessageRole::Assistant)
        .map(|m| m.id.clone())
        .expect("missing assistant message");
    let margin = agy_protocol::session::MarginSummary {
        turn_user_step: Some(1),
        turn_output_tokens: Some(1_400),
        ..Default::default()
    };
    srv.ctx
        .meta_store
        .write()
        .emit(HubPayload::MessageAppended {
            session_id: sess.id.0.clone(),
            message: ChatMessage {
                id: asst_id.clone(),
                role: MessageRole::Assistant,
                text: "All done.".into(),
                thought: None,
                created_at_ms: 1_000,
                tool_calls: app
                    .active_messages()
                    .iter()
                    .find(|m| m.id == asst_id)
                    .unwrap()
                    .tool_calls
                    .clone(),
                is_recovered: false,
                telemetry: Some(agy_protocol::session::TurnTelemetry {
                    duration_ms: None,
                    output_tokens: margin.turn_output_tokens,
                    model_name: None,
                }),
            },
        });
    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(env) = sse_rx.try_recv() {
        let _ = app.apply_envelope(env, 2_200);
    }

    let th = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
    let mut term = Terminal::new(TestBackend::new(120, 28)).unwrap();
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &app.modal, &th, 2_200);
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    let lines: Vec<String> = (0..28)
        .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect();
    let screen = lines.join("\n");
    assert!(screen.contains("· 1 tool ▸"), "expected compact 1-tool rollup:\n{screen}");
    let reply_y = lines.iter().position(|l| l.contains("All done.")).unwrap();
    let footer_y = lines
        .iter()
        .position(|l| l.contains("▣ Neon Test · 1s · ↓ 1.4k tok"))
        .unwrap_or_else(|| panic!("expected persisted live SSE footer:\n{screen}"));
    assert_eq!(footer_y, reply_y + 2, "expected blank separator row above footer:\n{screen}");
    let sep_center = lines[reply_y + 1].split('│').nth(1).unwrap_or("");
    assert!(
        sep_center.trim().is_empty(),
        "separator row in chat pane must be blank: {sep_center:?}\n{screen}"
    );

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn delete_trash_undo_and_permanent_delete_end_to_end() {
    let base = TempBase::new("trash-e2e");
    let work_dir = base.0.join("repo");
    fs::create_dir_all(&work_dir).unwrap();

    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(work_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    // Create a non-empty session on the live hub.
    let created = client
        .create_session(&CreateSessionRequest {
            cwd: work_dir.display().to_string(),
            title: Some("Trashable".into()),
            initial_prompt: Some(SendPromptRequest {
                client_msg_id: "trash-msg-1".into(),
                text: "keep me across trash undo".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.contains_key(&created.id)
    })
    .await;
    let det = client.get_session_detail(created.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_000);

    // Delete via Switcher 'd' -> ConfirmDelete 'y'.
    let key = |code, mods| KeyEvent::new(code, mods);
    app.open_switcher("", 1_010);
    let _ = app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE), 1_015);
    assert!(matches!(app.modal, AppModal::ConfirmDelete { .. }));
    let del_cmds = app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE), 1_020);
    for cmd in del_cmds {
        if let HubCommand::DeleteSessionCas {
            session_id,
            expected_rev,
            only_if_empty,
        } = cmd
        {
            client
                .delete_session_cas(session_id.as_str(), expected_rev, only_if_empty)
                .await
                .unwrap();
        }
    }

    drain_until(&mut app, &mut sse_rx, |a| {
        !a.replica.sessions.contains_key(&created.id)
            && a.replica
                .active_toasts
                .iter()
                .any(|t| t.title == "Moved to trash" && t.session_id.as_deref() == Some(created.id.as_str()))
    })
    .await;

    let trash_after_del = client
        .agy_command(&agy_protocol::wire::AgyCommandRequest::ListTrash)
        .await
        .unwrap();
    assert_eq!(trash_after_del.trashed_sessions.len(), 1);
    assert_eq!(trash_after_del.trashed_sessions[0].session_id, created.id);

    // Undo via Alt+Z toast action restores session metadata + transcript on live hub.
    let undo_cmds = app.handle_key(key(KeyCode::Char('z'), KeyModifiers::ALT), 1_030);
    assert!(!undo_cmds.is_empty(), "Alt+Z should emit ReplyToastAction");
    for cmd in undo_cmds {
        if let HubCommand::ReplyToastAction { toast_id, req } = cmd {
            let status = client.reply_action(&toast_id, &req).await.unwrap();
            assert!(status.is_success());
        }
    }
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.contains_key(&created.id)
    })
    .await;
    let restored_det = client.get_session_detail(created.id.as_str()).await.unwrap();
    assert!(
        restored_det
            .messages
            .iter()
            .any(|m| m.text == "keep me across trash undo")
    );
    let trash_after_undo = client
        .agy_command(&agy_protocol::wire::AgyCommandRequest::ListTrash)
        .await
        .unwrap();
    assert!(trash_after_undo.trashed_sessions.is_empty());

    // Delete again and permanently remove via DeleteTrash.
    client
        .delete_session_cas(created.id.as_str(), None, false)
        .await
        .unwrap();
    let trash_before_perm = client
        .agy_command(&agy_protocol::wire::AgyCommandRequest::ListTrash)
        .await
        .unwrap();
    assert_eq!(trash_before_perm.trashed_sessions.len(), 1);
    client
        .agy_command(&agy_protocol::wire::AgyCommandRequest::DeleteTrash {
            session_id: created.id.0.clone(),
        })
        .await
        .unwrap();
    let trash_after_perm = client
        .agy_command(&agy_protocol::wire::AgyCommandRequest::ListTrash)
        .await
        .unwrap();
    assert!(trash_after_perm.trashed_sessions.is_empty());

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn linked_worktree_git_summary_and_overview_display_end_to_end() {
    let base = TempBase::new("wt-overview-e2e");
    let repo = base.0.join("repo");
    let ext_wt = base.0.join("repo-wt-e2e");
    fs::create_dir_all(&repo).unwrap();

    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .expect("git must be installed for live worktree E2E");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    run_git(&repo, &["commit", "--allow-empty", "-m", "init"]);
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/e2e-wt",
            ext_wt.to_str().unwrap(),
        ],
    );

    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(ext_wt.display().to_string());
    app.view.home_dir = Some(base.0.clone());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);

    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let created = client
        .create_session(&CreateSessionRequest {
            cwd: ext_wt.display().to_string(),
            title: Some("WT Live".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    let canon_repo = fs::canonicalize(&repo).unwrap().display().to_string();
    assert_eq!(
        created.git.primary_repo_path.as_deref(),
        Some(canon_repo.as_str())
    );
    assert_eq!(created.git.worktree_name.as_deref(), Some("repo-wt-e2e"));
    assert_eq!(created.git.branch.as_deref(), Some("feat/e2e-wt"));

    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.git.worktree_name.as_deref() == Some("repo-wt-e2e"))
    })
    .await;

    let (code, body) = http_tcp(
        srv.remote_addr,
        Method::GET,
        "/v1/bootstrap",
        None,
        &[("Tailscale-User-Login", "segfawlt@github")],
    )
    .await;
    assert_eq!(code, 200);
    let remote_boot: BootstrapResponse = serde_json::from_str(&body).unwrap();
    let remote_sess = remote_boot
        .sessions
        .iter()
        .find(|s| s.id == created.id)
        .expect("remote bootstrap must contain created session");
    assert_eq!(
        remote_sess.git.primary_repo_path.as_deref(),
        Some(canon_repo.as_str())
    );
    assert_eq!(remote_sess.git.worktree_name.as_deref(), Some("repo-wt-e2e"));
    assert_eq!(remote_sess.git.branch.as_deref(), Some("feat/e2e-wt"));

    app.view.viewed_chat = agy_tui::state::view::ViewedChat::Session(created.id.clone());
    app.view.show_right_dock = true;
    app.view.right_dock_mode = agy_tui::state::view::RightDockMode::Margin;
    let th = test_theme();
    let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &AppModal::None, &th, 1_000);
    })
    .unwrap();
    let ov_txt = screen_text(&term);
    assert!(ov_txt.contains("PROJ  ~/repo"));
    assert!(ov_txt.contains("WT    ⎇ repo-wt-e2e"));
    assert!(ov_txt.contains("new chat"));
    assert!(!ov_txt.contains("New chat ·"));

    app.view.right_dock_mode = agy_tui::state::view::RightDockMode::History;
    term.draw(|f| {
        let _ = ui::render(f, &app.replica, &app.view, &AppModal::None, &th, 1_000);
    })
    .unwrap();
    let hist_txt = screen_text(&term);
    assert!(hist_txt.contains("New chat · ~/repo  ⎇ repo-wt-e2e"));

    app.view.right_dock_mode = agy_tui::state::view::RightDockMode::Margin;
    let mut narrow = Terminal::new(TestBackend::new(76, 24)).unwrap();
    narrow
        .draw(|f| {
            let _ = ui::render(f, &app.replica, &app.view, &AppModal::None, &th, 1_000);
        })
        .unwrap();
    let narrow_txt = screen_text(&narrow);
    assert!(narrow_txt.contains("New chat · ~/repo  ⎇ repo-wt-e2e"));

    sse_task.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn btw_close_prompt_then_patch_model_and_client_retry_recovery_e2e() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Real isolated hub: close btw-1, send Prompt, drain SSE SessionUpsert, PATCH /model -> 200.
    let base = TempBase::new("btw-rev-sync");
    let work_dir = base.0.join("repo");
    fs::create_dir_all(&work_dir).unwrap();
    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);

    let mut app = App::new(work_dir.display().to_string());
    let boot = client.bootstrap().await.unwrap();
    let since = (boot.hub_epoch, boot.snapshot_seq);
    let _ = app.apply_bootstrap(boot);
    let (sse_tx, mut sse_rx) = mpsc::unbounded_channel();
    let sse_client = client.clone();
    let sse_task = tokio::spawn(async move {
        let _ = sse_client.stream_events(Some(since), sse_tx).await;
    });

    let created = client
        .create_session(&CreateSessionRequest {
            cwd: work_dir.display().to_string(),
            title: Some("Sync".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.contains_key(&created.id)
    })
    .await;
    let det = client.get_session_detail(created.id.as_str()).await.unwrap();
    let _ = app.apply_session_detail(det, 1_000);

    let closed = client
        .btw_action(
            created.id.as_str(),
            &agy_protocol::wire::BtwActionRequest::CloseTab {
                tab_id: "btw-1".into(),
            },
        )
        .await
        .unwrap();
    app.apply_btw_action_response(&created.id, closed);

    let sent = client
        .btw_action(
            created.id.as_str(),
            &agy_protocol::wire::BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "after closing last tab".into(),
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(sent.tabs.len(), 1);
    app.apply_btw_action_response(&created.id, sent);

    drain_until(&mut app, &mut sse_rx, |a| {
        a.replica.sessions.get(&created.id).is_some_and(|s| s.rev >= created.rev + 2)
    })
    .await;
    let rev_from_replica = app.replica.sessions[&created.id].rev;
    let updated = client
        .patch_model(
            created.id.as_str(),
            &agy_protocol::wire::PatchSessionModelRequest {
                expected_rev: Some(rev_from_replica),
                mode: Some(agy_protocol::session::PermissionMode::Plan),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.mode, agy_protocol::session::PermissionMode::Plan);

    sse_task.abort();
    srv.shutdown().await;

    // 2. Legacy-hub recovery checks via local mock HTTP server.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let mut model_hits = 0usize;
        let mut btw_hits = 0usize;
        for _ in 0..6 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let (status, body) = if first.starts_with("PATCH /v1/sessions/s1/model") {
                model_hits += 1;
                if model_hits == 1 {
                    (
                        "409 Conflict",
                        r#"{"error":"rev_mismatch","latest":{"id":"s1","rev":42,"title":"T","repo_group":"r","cwd":"/tmp"}}"#.to_string(),
                    )
                } else {
                    assert!(req.contains("\"expected_rev\":42"));
                    (
                        "200 OK",
                        r#"{"id":"s1","rev":43,"title":"T","repo_group":"r","cwd":"/tmp"}"#.to_string(),
                    )
                }
            } else if first.starts_with("POST /v1/sessions/s1/btw") {
                btw_hits += 1;
                if btw_hits == 1 {
                    ("404 Not Found", "{}".to_string())
                } else if btw_hits == 2 {
                    assert!(req.contains("\"new_tab\""));
                    (
                        "200 OK",
                        r#"{"tabs":[{"id":"btw-2","index":2,"model_name":"M","messages":[],"working":false,"queued_prompts":[]}],"active_tab":"btw-2","promoted_session":null,"summary_text":null}"#.to_string(),
                    )
                } else {
                    assert!(req.contains("\"tab_id\":\"btw-2\""));
                    (
                        "200 OK",
                        r#"{"tabs":[{"id":"btw-2","index":2,"model_name":"M","messages":[],"working":true,"queued_prompts":[]}],"active_tab":"btw-2","promoted_session":null,"summary_text":null}"#.to_string(),
                    )
                }
            } else if first.starts_with("GET /v1/sessions/s1") {
                (
                    "200 OK",
                    r#"{"hub_epoch":1,"snapshot_seq":5,"summary":{"id":"s1","rev":43,"title":"T","repo_group":"r","cwd":"/tmp"},"messages":[],"btw_tabs":[],"active_btw_tab":null,"full_margin":{},"has_older":false,"total_messages":0}"#.to_string(),
                )
            } else {
                ("404 Not Found", "{}".to_string())
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let mock_client = HubClient::from_url(&format!("http://{addr}")).unwrap();
    let (seen, res) = mock_client
        .patch_model_cas_with_retry(
            "s1",
            &agy_protocol::wire::PatchSessionModelRequest {
                expected_rev: Some(10),
                mode: Some(agy_protocol::session::PermissionMode::Plan),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].rev, 42);
    assert_eq!(res.unwrap().rev, 43);

    let outcome = mock_client
        .btw_prompt_with_recovery("s1", "btw-1".into(), "recover me".into(), Vec::new())
        .await;
    assert!(outcome.refreshed_detail.is_some());
    assert!(outcome.created_tab.is_some());
    assert_eq!(outcome.result.unwrap().active_tab.as_deref(), Some("btw-2"));

    server_task.await.unwrap();
}

#[tokio::test]
async fn queue_pop_and_drop_syncs_across_clients_without_cancelling_turn() {
    let base = TempBase::new("queue-multi-client");
    let work_dir = base.0.join("repo");
    fs::create_dir_all(&work_dir).unwrap();
    let started_flag = base.0.join("started.flag");
    let release_flag = base.0.join("release.flag");
    let script = base.0.join("mock_hold_agy.py");
    fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys, time
STARTED = pathlib.Path({started:?})
RELEASE = pathlib.Path({release:?})
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"acp-q-1"}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        STARTED.write_text("1")
        while not RELEASE.exists():
            time.sleep(0.02)
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"done"}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
        sys.stdout.flush()
        break
    elif mid is not None:
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
        sys.stdout.flush()
"#,
            started = started_flag.to_string_lossy(),
            release = release_flag.to_string_lossy(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let srv = TestHubServer::start(&base, Some(script)).await;
    let client1 = HubClient::from_unix(&srv.paths.sock_path);
    let client2 = HubClient::from_unix(&srv.paths.sock_path);

    let boot1 = client1.bootstrap().await.unwrap();
    let boot2 = client2.bootstrap().await.unwrap();
    let mut app1 = App::new(work_dir.display().to_string());
    let mut app2 = App::new(work_dir.display().to_string());
    app1.apply_bootstrap(boot1.clone());
    app2.apply_bootstrap(boot2.clone());

    let (tx1, mut rx1) = mpsc::unbounded_channel::<HubEnvelope>();
    let (tx2, mut rx2) = mpsc::unbounded_channel::<HubEnvelope>();
    let c1 = client1.clone();
    let c2 = client2.clone();
    let t1 = tokio::spawn(async move {
        let _ = c1.stream_events(Some((boot1.hub_epoch, boot1.snapshot_seq)), tx1).await;
    });
    let t2 = tokio::spawn(async move {
        let _ = c2.stream_events(Some((boot2.hub_epoch, boot2.snapshot_seq)), tx2).await;
    });

    let created = client1
        .create_session(&CreateSessionRequest {
            cwd: work_dir.display().to_string(),
            title: Some("Queue Sync".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    drain_until(&mut app1, &mut rx1, |a| a.replica.sessions.contains_key(&created.id)).await;
    drain_until(&mut app2, &mut rx2, |a| a.replica.sessions.contains_key(&created.id)).await;
    let _ = app1.select_viewed_session(&created.id, 1_000);
    let _ = app2.select_viewed_session(&created.id, 1_000);

    client1
        .send_prompt(
            created.id.as_str(),
            &SendPromptRequest {
                client_msg_id: "c-hold".into(),
                text: "hold turn".into(),
                delivery: PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !started_flag.exists() {
        assert!(Instant::now() < deadline, "mock hold turn never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    for (cid, txt) in [("c-q1", "first follow-up"), ("c-q2", "second follow-up")] {
        client1
            .send_prompt(
                created.id.as_str(),
                &SendPromptRequest {
                    client_msg_id: cid.into(),
                    text: txt.into(),
                    delivery: PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap();
    }
    drain_until(&mut app1, &mut rx1, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.queued_prompts.len() == 2 && s.phase == SessionPhase::Working)
    })
    .await;
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.queued_prompts.len() == 2 && s.phase == SessionPhase::Working)
    })
    .await;

    // Client 1 presses Up on empty composer -> pops last queued prompt -> syncs to client 2.
    let up_cmds = app1.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), 1_100);
    assert_eq!(
        up_cmds,
        vec![HubCommand::QueueAction {
            session_id: created.id.clone(),
            req: agy_protocol::wire::QueueActionRequest::PopLast,
        }]
    );
    let pop_resp = client1
        .queue_action(
            created.id.as_str(),
            &agy_protocol::wire::QueueActionRequest::PopLast,
        )
        .await
        .unwrap();
    assert_eq!(pop_resp.popped_text.as_deref(), Some("second follow-up"));
    app1.apply_queue_action_response(&created.id, pop_resp);
    assert_eq!(app1.view.composer_editor.text, "second follow-up");
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.queued_prompts.len() == 1 && s.phase == SessionPhase::Working)
    })
    .await;

    // Client 1 drops remaining queued prompt via Leader 'E' -> syncs to client 2 while turn keeps running.
    app1.modal = AppModal::Leader { group_filter: None };
    let drop_cmds = app1.handle_key(
        KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT),
        1_200,
    );
    assert_eq!(
        drop_cmds,
        vec![HubCommand::QueueAction {
            session_id: created.id.clone(),
            req: agy_protocol::wire::QueueActionRequest::DropLast,
        }]
    );
    let drop_resp = client1
        .queue_action(
            created.id.as_str(),
            &agy_protocol::wire::QueueActionRequest::DropLast,
        )
        .await
        .unwrap();
    assert_eq!(drop_resp.dropped_count, 1);
    app1.apply_queue_action_response(&created.id, drop_resp);
    drain_until(&mut app2, &mut rx2, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.queued_prompts.is_empty() && s.phase == SessionPhase::Working)
    })
    .await;

    // Drain-race safety: PopLast on empty queue returns benign banner without cancelling active turn.
    let empty_resp = client1
        .queue_action(
            created.id.as_str(),
            &agy_protocol::wire::QueueActionRequest::PopLast,
        )
        .await
        .unwrap();
    assert_eq!(empty_resp.popped_text, None);
    assert_eq!(empty_resp.dropped_count, 0);
    assert_eq!(empty_resp.banner, "Queue is empty");
    assert_eq!(empty_resp.session.phase, SessionPhase::Working);

    fs::write(&release_flag, "1").unwrap();
    drain_until(&mut app1, &mut rx1, |a| {
        a.replica
            .sessions
            .get(&created.id)
            .is_some_and(|s| s.phase == SessionPhase::Idle)
    })
    .await;

    t1.abort();
    t2.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn yazi_folder_browser_uds_remote_and_new_chat_in_home_e2e() {
    let base = TempBase::new("yazi-browse-e2e");
    let projects = base.0.join("Projects");
    let alpha = projects.join("alpha");
    let beta = projects.join("beta");
    let alpha_sub = alpha.join("src");
    fs::create_dir_all(&alpha_sub).unwrap();
    fs::create_dir_all(&beta).unwrap();
    fs::write(alpha.join("Cargo.toml"), "").unwrap();

    let srv = TestHubServer::start(&base, None).await;
    let client = HubClient::from_unix(&srv.paths.sock_path);
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).expect("HOME");
    let key = KeyEvent::new;

    // 1. Live UDS browse + remote TCP browse parity.
    let mut app = App::with_home_dir(alpha.display().to_string(), Some(home.clone()));
    let boot = client.bootstrap().await.unwrap();
    let _ = app.apply_bootstrap(boot);

    let open_cmds = app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT), 1_000);
    let open_seq = match &open_cmds[0] {
        HubCommand::BrowseFolders {
            seq,
            path,
            show_hidden,
            preview,
            preview_only,
        } => {
            assert_eq!(path.as_deref(), Some(projects.display().to_string().as_str()));
            let resp = client
                .browse_folders(path.as_deref(), *show_hidden, preview.as_deref(), *preview_only)
                .await
                .unwrap();
            let follow = app.apply_browse_folders_result(*seq, *preview_only, Ok(resp));
            assert!(follow.is_empty());
            *seq
        }
        other => panic!("expected BrowseFolders, got {other:?}"),
    };
    assert!(open_seq > 0);
    assert!(matches!(
        &app.modal,
        agy_tui::state::modal::AppModal::FolderPicker(fp)
            if fp.browse_entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>() == vec!["alpha", "beta"]
                && fp.browse_selected_idx == 0
    ));

    // Remote TCP route returns the same browse data.
    let remote_path = format!(
        "/v1/folders/browse?path={}&hidden=false",
        projects.display()
    );
    let (r_code, r_body) = http_tcp(
        srv.remote_addr,
        Method::GET,
        &remote_path,
        None,
        &[("Tailscale-User-Login", "segfawlt@github")],
    )
    .await;
    assert_eq!(r_code, 200);
    let r_resp: agy_protocol::wire::BrowseFoldersResponse = serde_json::from_str(&r_body).unwrap();
    assert!(r_resp.readable);
    assert_eq!(r_resp.entries.len(), 2);

    // Move to beta, fetch live preview, press Enter (Option A) -> beta draft.
    let j_cmds = app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), 1_010);
    if let [HubCommand::BrowseFolders { seq, path, show_hidden, preview, preview_only }] =
        j_cmds.as_slice()
    {
        let pv = client
            .browse_folders(path.as_deref(), *show_hidden, preview.as_deref(), *preview_only)
            .await
            .unwrap();
        let _ = app.apply_browse_folders_result(*seq, *preview_only, Ok(pv));
    } else {
        panic!("expected preview_only fetch, got {j_cmds:?}");
    }
    let _ = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_020);
    assert_eq!(app.modal, agy_tui::state::modal::AppModal::None);
    assert_eq!(app.view.draft().unwrap().cwd, beta.display().to_string());

    // 2. New Chat -> [3] New chat in ~ skips HomeDirGuard and creates session in ~ on live hub.
    assert!(
        app.handle_key(key(KeyCode::Char('n'), KeyModifiers::ALT), 1_030)
            .is_empty()
    );
    assert!(
        app.handle_key(key(KeyCode::Char('3'), KeyModifiers::NONE), 1_035)
            .is_empty()
    );
    assert_eq!(app.modal, agy_tui::state::modal::AppModal::None);
    assert!(app.view.draft().unwrap().home_guard_approved);
    assert_eq!(app.view.draft().unwrap().cwd, home.display().to_string());

    app.view.composer_editor.set_text("hello from home quick button");
    app.view.composer_editor.enter_insert_mode();
    let send_cmds = app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), 1_040);
    let req = match send_cmds.into_iter().next().expect("CreateSessionAndSend") {
        HubCommand::CreateSessionAndSend { req, .. } => *req,
        other => panic!("expected CreateSessionAndSend, got {other:?}"),
    };
    let created = client.create_session(&req).await.unwrap();
    let canon_home = fs::canonicalize(&home).unwrap().display().to_string();
    assert_eq!(created.cwd, canon_home);
    assert_eq!(created.title, "hello from home quick button");

    srv.shutdown().await;
}
