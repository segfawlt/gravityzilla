use super::*;
use crate::coordinator::{abort_session_runtime, handle_acp_send_prompt_error};
use crate::providers::acp_worker::AcpPromptJob;
use agy_protocol::session::{
    BtwTab, EffortLevel, ElicitationRequest, MessageRole, PermissionMode, QueuedModelSwitch,
    SessionDetailEnvelope, SessionSummaryLite, ToastSeverity,
};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{
    BootstrapResponse, BtwActionRequest, ExternalRunAnchor, LaunchCwdAction, PeerSessionView,
};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct MockTailscale {
    login: Option<String>,
    whois_override: std::sync::RwLock<Option<Result<String, String>>>,
}

impl MockTailscale {
    fn new(login: Option<&str>) -> Self {
        Self {
            login: login.map(str::to_string),
            whois_override: std::sync::RwLock::new(None),
        }
    }
}

impl TailscaleStatusProvider for MockTailscale {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        let login = self.login.clone();
        Box::pin(async move { login.ok_or_else(|| "tailscale unavailable".into()) })
    }

    fn whois_login(
        &self,
        _peer_addr: SocketAddr,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        let ov = self.whois_override.read().unwrap().clone();
        let login = self.login.clone();
        Box::pin(async move {
            match ov {
                Some(res) => res,
                None => login.ok_or_else(|| "whois unavailable".into()),
            }
        })
    }
}

fn temp_paths(tag: &str) -> AgyHubPaths {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "agy-hub-test-{tag}-{}-{}-{seq}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&root);
    let runtime_dir = root.join("rt");
    let state_dir = root.join("st");
    let _ = fs::create_dir_all(&runtime_dir);
    let _ = fs::create_dir_all(&state_dir);
    AgyHubPaths {
        sock_path: runtime_dir.join("hub.sock"),
        peers_sock_path: runtime_dir.join("peers.sock"),
        lock_path: state_dir.join("hub.lock"),
        meta_path: state_dir.join("hub_meta.json"),
        inbox_path: state_dir.join("toast_inbox.jsonl"),
        peer_hmac_key_path: state_dir.join("peer-hmac.key"),
        worktrees_dir: state_dir.join("worktrees"),
        runtime_dir,
        state_dir,
    }
}

async fn http_req_tcp(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body_str = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_str.len()
        ));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body_str);
    s.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).await.unwrap();
    let raw = String::from_utf8_lossy(&resp).into_owned();
    let (head, body_part) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (code, body_part.to_string())
}

async fn http_req_uds(
    sock_path: &Path,
    method: &str,
    path: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let mut s = UnixStream::connect(sock_path).await.unwrap();
    let body_str = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_str.len()
        ));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body_str);
    s.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).await.unwrap();
    let raw = String::from_utf8_lossy(&resp).into_owned();
    let (head, body_part) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (code, body_part.to_string())
}

async fn spawn_remote_tcp(ctx: AppContext) -> SocketAddr {
    let std_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_l.local_addr().unwrap();
    let listener = TailscaleWhoisTcpListener::from_std(std_l).unwrap();
    let app = build_remote_tcp_router(ctx);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<TailscalePeerInfo>(),
        )
        .await;
    });
    addr
}

async fn spawn_operator_tcp(ctx: AppContext) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_operator_unix_router(ctx);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

#[tokio::test]
async fn uds_200_and_tcp_auth_matrix() {
    let paths = temp_paths("auth");
    let standalone = bind_standalone_uds(&paths).unwrap();
    let hub_listener = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
    let peers_listener = PeerCredUnixListener::from_std(standalone.peers_listener).unwrap();
    let ctx_ok = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    let hub_app = build_operator_unix_router(ctx_ok.clone());
    let peers_app = build_agent_peers_router(ctx_ok.clone());
    tokio::spawn(async move {
        let _ = axum::serve(hub_listener, hub_app).await;
    });
    tokio::spawn(async move {
        let _ = axum::serve(peers_listener, peers_app).await;
    });

    let (ucode, _) = http_req_uds(&paths.sock_path, "GET", "/v1/health", None, &[]).await;
    assert_eq!(ucode, 200);

    // Agent peers socket rejects missing token (401), allows valid token (200).
    let (pcode_no_tok, _) =
        http_req_uds(&paths.peers_sock_path, "GET", "/v1/health", None, &[]).await;
    assert_eq!(pcode_no_tok, 401);

    let tok = ctx_ok
        .peer_signer
        .mint(&PeerTokenClaims {
            sid: SessionId::from("operator-cli"),
            acp_sid: None,
            scope: PeerScope::PeerRead,
            iat_ms: now_ms(),
        })
        .unwrap();
    let auth_hdr = format!("Bearer {tok}");
    let (pcode_ok, _) = http_req_uds(
        &paths.peers_sock_path,
        "GET",
        "/v1/health",
        None,
        &[("Authorization", &auth_hdr)],
    )
    .await;
    assert_eq!(pcode_ok, 200);

    let addr = spawn_remote_tcp(ctx_ok).await;
    assert_eq!(http_req_tcp(addr, "GET", "/v1/health", None, &[]).await.0, 403);
    assert_eq!(
        http_req_tcp(
            addr,
            "GET",
            "/v1/health",
            None,
            &[
                ("Tailscale-User-Login", "owner@example.com"),
                ("Tailscale-Funnel-Request", "1"),
            ],
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(
            addr,
            "GET",
            "/v1/health",
            None,
            &[
                ("Tailscale-User-Login", "owner@example.com"),
                ("Tailscale-User-Login", "owner@example.com"),
            ],
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(
            addr,
            "GET",
            "/v1/health",
            None,
            &[("Tailscale-User-Login", "evil@example.com")],
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(
            addr,
            "GET",
            "/v1/health",
            None,
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await
        .0,
        200
    );

    let paths_503 = temp_paths("auth503");
    let ctx_503 = AppContext::new(
        &paths_503,
        Arc::new(MockTailscale::new(None)),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    let addr_503 = spawn_remote_tcp(ctx_503).await;
    assert_eq!(
        http_req_tcp(
            addr_503,
            "GET",
            "/v1/health",
            None,
            &[("Tailscale-User-Login", "owner@example.com")],
        )
        .await
        .0,
        503
    );
}

#[tokio::test]
async fn sse_zero_gap_replay_epoch_mismatch_and_overflow() {
    let paths = temp_paths("sse");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let epoch = ctx.meta_store.read().hub_epoch;

    {
        let mut meta = ctx.meta_store.write();
        for i in 1..=3 {
            meta.emit(HubPayload::SessionRemoved {
                session_id: format!("s-{i}"),
            });
        }
    }

    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /v1/events HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\nLast-Event-ID: {epoch}:1\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_millis(500), s.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&buf[..n]);
    assert!(text.contains(&format!("id: {epoch}:2")));
    assert!(text.contains(&format!("id: {epoch}:3")));
    drop(s);

    let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req2 = format!(
        "GET /v1/events?since={}:1 HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\n\r\n",
        epoch + 99
    );
    s2.write_all(req2.as_bytes()).await.unwrap();
    let n2 = tokio::time::timeout(Duration::from_millis(500), s2.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buf[..n2]).contains("snapshot_required"));
    drop(s2);

    {
        let mut meta = ctx.meta_store.write();
        for i in 0..(store::meta_store::MAX_REPLAY_EVENTS + 44) {
            meta.emit(HubPayload::SessionRemoved {
                session_id: format!("ov-{i}"),
            });
        }
    }
    let mut s3 = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req3 = format!(
        "GET /v1/events?since={epoch}:1 HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\n\r\n"
    );
    s3.write_all(req3.as_bytes()).await.unwrap();
    let n3 = tokio::time::timeout(Duration::from_millis(500), s3.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buf[..n3]).contains("snapshot_required"));
}

#[tokio::test]
async fn concurrent_dialog_reply_vs_toast_action_cas_and_archive_undo() {
    let paths = temp_paths("cas");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let dialog = ctx
        .seed_dialog(
            "s-1",
            "Approve tool?",
            "Run git reset?",
            vec!["approve".into(), "deny".into()],
        )
        .await;

    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let d_path = format!("/v1/dialogs/{}/reply", dialog.request_id);
    let t_path = format!("/v1/toasts/{}/action", dialog.toast_id);
    let (r1, r2) = tokio::join!(
        http_req_tcp(addr, "POST", &d_path, Some(r#"{"choice":"approve"}"#), &hdrs),
        http_req_tcp(addr, "POST", &t_path, Some(r#"{"action_id":"opt_1"}"#), &hdrs),
    );
    let mut codes = [r1.0, r2.0];
    codes.sort();
    assert_eq!(codes, [200, 409]);

    let (_, body) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(r#"{"cwd":"/tmp","title":"S1"}"#),
        &hdrs,
    )
    .await;
    let created: SessionSummaryLite = serde_json::from_str(&body).unwrap();
    let (acode, abody) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/archive", created.id),
        Some("{}"),
        &hdrs,
    )
    .await;
    assert_eq!(acode, 200);
    let archived: SessionSummaryLite = serde_json::from_str(&abody).unwrap();
    assert!(archived.lifecycle.is_archived());
    assert_eq!(archived.lifecycle.slot_number(), None);

    let (_, boot_json) = http_req_tcp(addr, "GET", "/v1/bootstrap", None, &hdrs).await;
    let boot: BootstrapResponse = serde_json::from_str(&boot_json).unwrap();
    let undo_toast = boot
        .active_toasts
        .iter()
        .find(|t| t.id.starts_with("undo:"))
        .unwrap();
    let tok = undo_toast.actions[0].undo_token.as_deref().unwrap();
    let (ucode, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/toasts/{}/action", undo_toast.id),
        Some(&format!(r#"{{"action_id":"undo","undo_token":"{tok}"}}"#)),
        &hdrs,
    )
    .await;
    assert_eq!(ucode, 200);
    assert!(
        ctx.meta_store.read().sessions[&created.id]
            .lifecycle
            .is_active()
    );
}

#[tokio::test]
async fn model_force_interrupt_cas_queued_promotion_and_cas_delete() {
    let paths = temp_paths("model");
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(PathBuf::new());
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
    let empty_s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
    let (_, b2) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
    let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

    // POST /v1/sessions/{id}/activate is removed (R3) -> 404.
    let (act_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/activate", s2.id),
        Some("{}"),
        &hdrs,
    )
    .await;
    assert_eq!(act_code, 404);
    assert!(ctx.meta_store.read().sessions.contains_key(&empty_s1.id));

    // CAS DELETE with wrong expected_rev -> 409; right expected_rev & only_if_empty -> 200.
    let (stale_del, _) = http_req_tcp(
        addr,
        "DELETE",
        &format!("/v1/sessions/{}?expected_rev=999&only_if_empty=true", empty_s1.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(stale_del, 409);

    let (ok_del, _) = http_req_tcp(
        addr,
        "DELETE",
        &format!(
            "/v1/sessions/{}?expected_rev={}&only_if_empty=true",
            empty_s1.id, empty_s1.rev
        ),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(ok_del, 200);

    let (p_code, p_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s2.id),
        Some(r#"{"text":"hi"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p_code, 202);
    let p_val: serde_json::Value = serde_json::from_str(&p_body).unwrap();
    let cur_seq = p_val["seq"].as_u64().unwrap();

    // DELETE with only_if_empty=true on non-empty/working s2 -> 409.
    let (non_empty_del, _) = http_req_tcp(
        addr,
        "DELETE",
        &format!("/v1/sessions/{}?only_if_empty=true", s2.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(non_empty_del, 409);

    let (q_code, q_body) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", s2.id),
        Some(r#"{"model_id":"gemini-helium","desired_effort":"high"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(q_code, 200);
    assert!(
        serde_json::from_str::<SessionSummaryLite>(&q_body)
            .unwrap()
            .queued_switch
            .is_some()
    );

    let (stale_code, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", s2.id),
        Some(&format!(
            r#"{{"model_id":"gemini-helium","desired_effort":"low","force_interrupt_expected_seq":{}}}"#,
            cur_seq.saturating_sub(1)
        )),
        &hdrs,
    )
    .await;
    assert_eq!(stale_code, 409);

    tokio::time::sleep(Duration::from_millis(160)).await;
    {
        let meta = ctx.meta_store.read();
        let after = &meta.sessions[&s2.id];
        assert_eq!(after.phase, SessionPhase::Idle);
        assert_eq!(after.model_id, "gemini-helium");
        assert!(after.queued_switch.is_none());
    }

    let (p2_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s2.id),
        Some(r#"{"text":"second"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p2_code, 202);
    let latest_seq = ctx.meta_store.read().seq;
    let (f_code, f_body) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", s2.id),
        Some(&format!(
            r#"{{"model_id":"gemini-pro-orchestrator-neon","desired_effort":"medium","force_interrupt_expected_seq":{latest_seq}}}"#
        )),
        &hdrs,
    )
    .await;
    assert_eq!(f_code, 200);
    let f_sess: SessionSummaryLite = serde_json::from_str(&f_body).unwrap();
    assert_eq!(f_sess.phase, SessionPhase::Aborted);
    assert_eq!(f_sess.model_id, "gemini-pro-orchestrator-neon");

    // Image-only prompt with empty text labels both title and user message.
    let (_, b3) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
    let s3: SessionSummaryLite = serde_json::from_str(&b3).unwrap();
    let (img_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s3.id),
        Some(r#"{"text":"","attachments":[{"filename":"shot.png","mime_type":"image/png","base64_data":"iVBORw0KGgo="}]}"#),
        &hdrs,
    )
    .await;
    assert_eq!(img_code, 202);
    {
        let meta = ctx.meta_store.read();
        assert_eq!(meta.sessions[&s3.id].title, "[attached: shot.png]");
    }
    let msgs = ctx.transcript_store.snapshot_messages(&s3.id).await.unwrap();
    assert_eq!(msgs[0].text, "[attached: shot.png]");
}

#[tokio::test]
async fn idle_drain_blocked_by_undo_and_sse_then_preserves_systemd_socket() {
    let paths = temp_paths("idle");
    fs::write(&paths.sock_path, b"placeholder").unwrap();
    fs::write(&paths.peers_sock_path, b"placeholder").unwrap();
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(80),
        true,
    )
    .unwrap();

    let (toast_id, undo_token) = ctx.seed_undo_toast("s-1", 60_000).await;
    ctx.active_sse_clients.fetch_add(1, Ordering::SeqCst);

    let drained = Arc::new(AtomicBool::new(false));
    let drained_clone = drained.clone();
    let watch_ctx = ctx.clone();
    let rx = ctx.shutdown_tx.subscribe();
    let watcher = tokio::spawn(async move {
        watch_ctx.run_idle_watcher().await;
        if *rx.borrow() {
            drained_clone.store(true, Ordering::SeqCst);
        }
    });

    tokio::time::sleep(Duration::from_millis(140)).await;
    assert!(!drained.load(Ordering::SeqCst));

    {
        let mut meta = ctx.meta_store.write();
        assert_eq!(
            meta.toast_engine
                .resolve_toast_action(&toast_id, "undo", Some(&undo_token), now_ms())
                .0,
            agy_protocol::session::CasOutcome::Applied
        );
        meta.idle_notify.notify_waiters();
    }
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert!(!drained.load(Ordering::SeqCst));

    ctx.active_sse_clients.fetch_sub(1, Ordering::SeqCst);
    ctx.meta_store.read().idle_notify.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), watcher)
        .await
        .unwrap()
        .unwrap();
    assert!(drained.load(Ordering::SeqCst));

    maybe_unlink_sockets(&ctx.sock_path, &ctx.peers_sock_path, ctx.systemd_managed);
    assert!(ctx.sock_path.exists());
    assert!(ctx.peers_sock_path.exists());
}

#[tokio::test]
async fn live_acp_ndjson_turn_fs_nofollow_and_toast_permission_roundtrip() {
    let paths = temp_paths("acp");
    let ws = paths.state_dir.join("repo");
    fs::create_dir_all(&ws).unwrap();
    let real_file = ws.join("note.txt");
    fs::write(&real_file, b"SAFE_CONTENT").unwrap();
    let sym_file = ws.join("evil_link.txt");
    std::os::unix::fs::symlink(&real_file, &sym_file).unwrap();

    let script = paths.state_dir.join("mock_agy.py");
    let py_body = format!(
        "#!/usr/bin/env python3\nimport json, sys\nfor raw in sys.stdin:\n    m = json.loads(raw)\n    if m.get('id') == 1:\n        print(json.dumps({{'jsonrpc':'2.0','id':1,'result':{{'protocolVersion':1}}}}), flush=True)\n    elif m.get('id') == 2:\n        print(json.dumps({{'jsonrpc':'2.0','id':2,'result':{{'sessionId':'12345678-aaaa-bbbb-cccc-1234567890ab'}}}}), flush=True)\n    elif m.get('id') == 3:\n        print(json.dumps({{'jsonrpc':'2.0','id':10,'method':'fs/read_text_file','params':{{'path':'note.txt'}}}}), flush=True)\n        r_ok = json.loads(sys.stdin.readline())\n        print(json.dumps({{'jsonrpc':'2.0','id':11,'method':'fs/read_text_file','params':{{'path':{sym_q}}}}}), flush=True)\n        r_sym = json.loads(sys.stdin.readline())\n        assert 'error' in r_sym\n        print(json.dumps({{'jsonrpc':'2.0','id':12,'method':'session/request_permission','params':{{'toolCall':{{'title':'Run cargo test'}},'options':[{{'optionId':'allow_once','name':'Allow'}},{{'optionId':'reject_once','name':'Deny'}}]}}}}), flush=True)\n        r_perm = json.loads(sys.stdin.readline())\n        oid = r_perm['result']['outcome']['optionId']\n        txt = f\"Read={{r_ok['result']['content']}} Perm={{oid}}\"\n        print(json.dumps({{'jsonrpc':'2.0','method':'session/update','params':{{'update':{{'sessionUpdate':'agent_message_chunk','content':{{'type':'text','text':txt}}}}}}}}), flush=True)\n        print(json.dumps({{'jsonrpc':'2.0','id':3,'result':{{'stopReason':'end_turn'}}}}), flush=True)\n        break\n",
        sym_q = serde_json::to_string(&sym_file.display().to_string()).unwrap(),
    );
    fs::write(&script, py_body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let (_, s_body) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&format!(r#"{{"cwd":"{}"}}"#, ws.display())),
        &hdrs,
    )
    .await;
    let created: SessionSummaryLite = serde_json::from_str(&s_body).unwrap();

    let (p_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", created.id),
        Some(r#"{"text":"audit files"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p_code, 202);

    let mut perm_toast_id = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let meta = ctx.meta_store.read();
        if let Some(t) = meta
            .toast_engine
            .active_stack(now_ms())
            .into_iter()
            .find(|t| t.severity == ToastSeverity::ActionRequired)
        {
            perm_toast_id = Some(t.id);
            break;
        }
    }
    let tid = perm_toast_id.expect("expected live ACP permission toast");

    let (acode, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/toasts/{tid}/action"),
        Some(r#"{"action_id":"opt_0"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(acode, 200);

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if ctx.meta_store.read().sessions[&created.id].phase == SessionPhase::Idle {
            break;
        }
    }
    let (d_code, d_raw) =
        http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", created.id), None, &hdrs).await;
    assert_eq!(d_code, 200);
    let detail: SessionDetailEnvelope = serde_json::from_str(&d_raw).unwrap();
    assert_eq!(detail.summary.phase, SessionPhase::Idle);
    assert!(
        detail
            .messages
            .iter()
            .any(|m| m.role == MessageRole::Assistant
                && m.text.contains("Read=SAFE_CONTENT Perm=allow_once")),
        "messages: {:?}",
        detail.messages
    );
}

#[tokio::test]
async fn lock_toggle_200_and_non_utf8_duplicate_tailscale_header_403() {
    let paths = temp_paths("lock_and_hdr");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut raw_req = b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nTailscale-User-Login: owner@example.com\r\nTailscale-User-Login: ".to_vec();
    raw_req.extend_from_slice(&[0xff, 0xfe]);
    raw_req.extend_from_slice(b"\r\n\r\n");
    s.write_all(&raw_req).await.unwrap();
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 403"));

    let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp"}"#), &hdrs).await;
    let sess: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
    let (l_code, l_body) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"locked":true}"#),
        &hdrs,
    )
    .await;
    assert_eq!(l_code, 200, "legacy locked field body: {l_body}");
    let ignored_lock_sess: SessionSummaryLite = serde_json::from_str(&l_body).unwrap();
    assert_eq!(ignored_lock_sess.model_locked_by, None);

    let (b_code, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"model_id":"gemini-pro-orchestrator-neon"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(b_code, 200);

    let _dlg = ctx
        .seed_dialog(
            sess.id.as_str(),
            "Perm",
            "Run?",
            vec!["Allow".into(), "Deny".into()],
        )
        .await;
    assert_eq!(ctx.meta_store.read().toast_engine.pending_dialogs_count(), 1);
    let (c_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/cancel", sess.id),
        Some("{}"),
        &hdrs,
    )
    .await;
    assert_eq!(c_code, 200);
    assert_eq!(ctx.meta_store.read().toast_engine.pending_dialogs_count(), 0);
}

#[tokio::test]
async fn persistent_acp_mid_turn_prompt_queue_autodrain_and_elicitation_cas() {
    let paths = temp_paths("w3-persist");
    fs::create_dir_all(&paths.state_dir).unwrap();
    let mock_py = paths.state_dir.join("mock_agy.py");
    fs::write(
        &mock_py,
        r#"#!/usr/bin/env python3
import json, os, sys
turn = 0
pid = os.getpid()
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-persist-1"}})
    elif m == "session/prompt":
        turn += 1
        if turn == 1:
            send({"jsonrpc": "2.0", "id": "elic-1", "method": "elicitation/create", "params": {"message": "Need name", "mode": "form", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}}})
            ans = json.loads(sys.stdin.readline())
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "acp-persist-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"t1-pid={pid}-ans={ans.get('result',{}).get('action','')}"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "acp-persist-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"t2-pid={pid}"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#,
    )
    .unwrap();
    fs::set_permissions(&mock_py, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(mock_py);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (st_c, body_c) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
    let sid = created.id.clone();

    let (st_p1, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/prompt"),
        Some(r#"{"text":"first turn"}"#),
        &[],
    )
    .await;
    assert_eq!(st_p1, 202);

    let mut req_id = None;
    for _ in 0..60 {
        let elics = ctx.meta_store.read().toast_engine.pending_elicitations();
        if let Some(e) = elics.first() {
            req_id = Some(e.request_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let req_id = req_id.expect("elicitation/create should arrive");

    let (st_p2, body_p2) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/prompt"),
        Some(r#"{"text":"second turn","delivery":"immediate_or_queue"}"#),
        &[],
    )
    .await;
    assert_eq!(st_p2, 202);
    let p2_val: serde_json::Value = serde_json::from_str(&body_p2).unwrap();
    assert_eq!(p2_val["queued"], true);

    let (st_bad, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/elicitations/{req_id}/reply"),
        Some(r#"{"action":"accept","values":{}}"#),
        &[],
    )
    .await;
    assert_eq!(st_bad, 400);

    let (st_ok, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/elicitations/{req_id}/reply"),
        Some(r#"{"action":"accept","values":{"name":"alice"}}"#),
        &[],
    )
    .await;
    assert_eq!(st_ok, 200);
    let (st_dup, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/elicitations/{req_id}/reply"),
        Some(r#"{"action":"decline","values":{}}"#),
        &[],
    )
    .await;
    assert_eq!(st_dup, 409);

    let mut t1 = String::new();
    let mut t2 = String::new();
    for _ in 0..80 {
        let msgs = ctx.transcript_store.snapshot_messages(&sid).await.unwrap();
        for m in msgs {
            if m.text.contains("t1-pid=") {
                t1 = m.text.clone();
            }
            if m.text.contains("t2-pid=") {
                t2 = m.text;
            }
        }
        if !t1.is_empty() && !t2.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(t1.contains("ans=accept"), "got t1={t1}");
    let pid1 = t1.split("t1-pid=").nth(1).unwrap().split('-').next().unwrap();
    let pid2 = t2.split("t2-pid=").nth(1).unwrap();
    assert_eq!(pid1, pid2, "Turn 2 must run on same persistent PID");
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn single_writer_config_btw_promote_rename_delete_and_workspaces() {
    let paths = temp_paths("w3-cfg");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx).await;

    let (st_cfg, _) = http_req_tcp(addr, "GET", "/v1/config", None, &[]).await;
    assert_eq!(st_cfg, 200);

    let (st_c, body_c) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "old" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
    let sid = created.id.clone();

    let (st_r, body_r) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/rename"),
        Some(r#"{"title":"renamed"}"#),
        &[],
    )
    .await;
    assert_eq!(st_r, 200);
    let renamed: SessionSummaryLite = serde_json::from_str(&body_r).unwrap();
    assert_eq!(renamed.title, "renamed");

    let (st_btw, body_btw) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/btw"),
        Some(r#"{"action":"promote_tab","tab_id":"btw-1"}"#),
        &[],
    )
    .await;
    assert_eq!(st_btw, 200);
    let btw_val: serde_json::Value = serde_json::from_str(&body_btw).unwrap();
    let child_id = btw_val["promoted_session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(btw_val["promoted_session"]["parent_id"], sid.as_str());
    assert_eq!(btw_val["promoted_session"]["touched"], true);

    let (st_ws, body_ws) = http_req_tcp(
        addr,
        "POST",
        "/v1/workspaces",
        Some(r#"{"action":"save","name":"main"}"#),
        &[],
    )
    .await;
    assert_eq!(st_ws, 200);
    let ws_val: serde_json::Value = serde_json::from_str(&body_ws).unwrap();
    assert!(ws_val["saved_sessions"].as_u64().unwrap() >= 2);

    let (st_d, _) = http_req_tcp(addr, "DELETE", &format!("/v1/sessions/{child_id}"), None, &[]).await;
    assert_eq!(st_d, 200);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn df14_update_config_rejects_non_loopback_url_with_400() {
    let paths = temp_paths("df14");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx).await;

    let mut cfg = PiAgyConfig::default();
    cfg.gemini_web.server_url = "http://100.64.0.9:8787".into();
    let (st, _) = http_req_tcp(
        addr,
        "POST",
        "/v1/config",
        Some(&serde_json::to_string(&cfg).unwrap()),
        &[],
    )
    .await;
    assert_eq!(st, 400);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn df10_failed_or_aborted_session_halts_queued_prompt_drain() {
    let paths = temp_paths("df10");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (st_c, body_c) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
    let sid = created.id.clone();

    ctx.coordinator.test_push_queued_prompt(
        &sid,
        AcpPromptJob {
            message_id: "m-queued".into(),
            text: "should stay queued".into(),
            attachments: Vec::new(),
            is_compact: false,
            ..Default::default()
        },
    );
    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&sid).unwrap().phase = SessionPhase::Failed;
    }
    ctx.dispatch_next_queued(sid.0.clone()).await;
    assert_eq!(
        ctx.coordinator.test_queued_len(&sid),
        1
    );

    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&sid).unwrap().phase = SessionPhase::Aborted;
    }
    ctx.dispatch_next_queued(sid.0.clone()).await;
    assert_eq!(
        ctx.coordinator.test_queued_len(&sid),
        1
    );
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn unarchive_restores_lifecycle_btw_abort_and_agy_commands() {
    let paths = temp_paths("b1");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (st_c, body_c) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
    let sid = created.id.clone();

    let (st_arch, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/archive"),
        Some("{}"),
        &[],
    )
    .await;
    assert_eq!(st_arch, 200);
    assert!(ctx.meta_store.read().sessions[&sid].lifecycle.is_archived());

    let (st_un, body_un) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/unarchive"),
        Some("{}"),
        &[],
    )
    .await;
    assert_eq!(st_un, 200);
    let unarchived: SessionSummaryLite = serde_json::from_str(&body_un).unwrap();
    assert!(unarchived.lifecycle.is_active());
    assert!(unarchived.lifecycle.slot_number().is_some());

    let tab_id = "btw-1".to_string();
    {
        let mut meta = ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&sid).unwrap();
        entry.btw_tabs[0].working = true;
        entry.btw_tabs[0].queued_prompts.push("queued-1".into());
    }
    let (st_b, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{sid}/btw"),
        Some(&serde_json::json!({ "action": "abort_tab", "tab_id": tab_id }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_b, 200);
    {
        let meta = ctx.meta_store.read();
        let tab = &meta.sessions[&sid].btw_tabs[0];
        assert!(!tab.working);
        assert!(tab.queued_prompts.is_empty());
    }

    for req in [
        agy_protocol::wire::AgyCommandRequest::GwReload,
        agy_protocol::wire::AgyCommandRequest::GwSave,
        agy_protocol::wire::AgyCommandRequest::RotatePeerKey,
        agy_protocol::wire::AgyCommandRequest::ReloadConfig,
    ] {
        let (st_cmd, body_cmd) = http_req_tcp(
            addr,
            "POST",
            "/v1/agy/command",
            Some(&serde_json::to_string(&req).unwrap()),
            &[],
        )
        .await;
        assert_eq!(st_cmd, 200, "cmd failed: {body_cmd}");
        let v: serde_json::Value = serde_json::from_str(&body_cmd).unwrap();
        assert!(v["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn persistence_reloads_sessions_catalog_pins_resets_working_acp_to_failed_and_recovers_corrupt() {
    let paths = temp_paths("b1b-persist");
    ensure_dir_0700(&paths.state_dir).unwrap();
    fs::write(paths.state_dir.join("sessions-meta.json"), "{not-valid-json").unwrap();
    fs::write(paths.state_dir.join("catalog.json"), "{broken").unwrap();
    fs::write(paths.state_dir.join("pinned_models.json"), "not-an-array").unwrap();

    let ctx_rec = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    {
        let meta = ctx_rec.meta_store.read();
        assert!(meta.sessions.is_empty());
        assert!(meta.pinned_model_ids.is_empty());
        assert!(!meta.models.is_empty());
    }
    drop(ctx_rec);

    let ctx1 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr1 = spawn_operator_tcp(ctx1.clone()).await;

    let cwd = paths.state_dir.display().to_string();
    let (st_c, created) = http_req_tcp(
        addr1,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd, "title": "Persisted Chat" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let (st_pin, _) = http_req_tcp(
        addr1,
        "PUT",
        "/v1/catalog/pins/claude-opus-4.6",
        Some("{}"),
        &[],
    )
    .await;
    assert_eq!(st_pin, 200);

    let msg = ChatMessage {
        id: "msg-kept".into(),
        role: MessageRole::User,
        text: "survive restart".into(),
        thought: None,
        created_at_ms: 1,
        tool_calls: Vec::new(),
        is_recovered: false,
        telemetry: None,
    };
    ctx1.transcript_store
        .append_messages(&s1.id, &[msg])
        .await
        .unwrap();

    let persisted = {
        let mut meta = ctx1.meta_store.write();
        let custom_model = ModelEntry {
            id: "acp-persisted-model".into(),
            name: "ACP Persisted".into(),
            provider: ProviderKind::AntigravityAcp,
            ..Default::default()
        };
        meta.catalog_slices.antigravity.push(custom_model);
        let agy_snap = meta.catalog_slices.antigravity.clone();
        let entry = meta.sessions.get_mut(&s1.id).unwrap();
        entry.phase = SessionPhase::Working;
        entry.queued_switch = Some(QueuedModelSwitch {
            model_id: "claude-opus-4.6".into(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::High,
            expected_seq: 1,
        });
        entry.message_count = 1;
        entry.touched = true;
        let p = meta.to_persisted_meta_file();
        drop(meta);
        ctx1.persist_catalog_snapshot(&agy_snap);
        p
    };
    ctx1.persist_meta_snapshot(&persisted);

    #[cfg(unix)]
    {
        for name in ["sessions-meta.json", "catalog.json", "pinned_models.json"] {
            let mode = fs::metadata(paths.state_dir.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name} must have mode 0600");
        }
    }

    let ctx2 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr2 = spawn_operator_tcp(ctx2.clone()).await;
    {
        let meta = ctx2.meta_store.read();
        assert_eq!(meta.pinned_model_ids, vec!["claude-opus-4.6".to_string()]);
        assert!(meta.models.iter().any(|m| m.id == "acp-persisted-model"));
        let entry = meta.sessions.get(&s1.id).expect("session reloaded");
        assert_eq!(entry.phase, SessionPhase::Failed);
        assert!(entry.last_completed_turn_seq > entry.last_read_seq);
        assert!(entry.queued_switch.is_none());
    }
    let msgs = ctx2.transcript_store.snapshot_messages(&s1.id).await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "survive restart");

    let (st_c2, created2) = http_req_tcp(
        addr2,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd, "title": "Next Chat" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c2, 201);
    let s2: SessionSummaryLite = serde_json::from_str(&created2).unwrap();
    assert_ne!(s2.id, s1.id);
    assert!(s2.lifecycle.slot_number() > s1.lifecycle.slot_number());
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn acp_send_prompt_error_transitions_to_failed_and_aborts_pending_inputs() {
    let paths = temp_paths("b1b-acp-err");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;
    let cwd = paths.state_dir.display().to_string();
    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd }).to_string()),
        &[],
    )
    .await;
    let s: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let dialog = ctx
        .seed_dialog(
            s.id.as_str(),
            "Confirm",
            "Proceed?",
            vec!["Allow".into(), "Deny".into()],
        )
        .await;
    let elic_id = "elic-b1b".to_string();
    let (etx, _erx) = oneshot::channel();
    ctx.coordinator.test_insert_elicitation_waiter(elic_id.clone(), etx);
    {
        let mut meta = ctx.meta_store.write();
        meta.toast_engine.register_elicitation(
            ElicitationRequest {
                request_id: elic_id.clone(),
                session_id: s.id.0.clone(),
                toast_id: "tst-elic-b1b".into(),
                is_url: false,
                title: "Need input".into(),
                message: "Fill in field".into(),
                url: None,
                fields: Vec::new(),
                created_at_ms: now_ms(),
            },
            now_ms(),
        );
        let entry = meta.sessions.get_mut(&s.id).unwrap();
        entry.phase = SessionPhase::Working;
    }
    ctx.coordinator.test_set_active_prompt(&s.id, Some("asst-err-1".into()));
    ctx.transcript_store
        .append_messages(
            &s.id,
            &[ChatMessage {
                id: "asst-err-1".into(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: now_ms(),
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
        )
        .await
        .unwrap();

    handle_acp_send_prompt_error(
        ctx.clone(),
        s.id.clone(),
        "asst-stale".into(),
        "stale error".into(),
    )
    .await;

    {
        let meta = ctx.meta_store.read();
        assert_eq!(meta.sessions[&s.id].phase, SessionPhase::Working);
        assert!(ctx.coordinator.test_has_elicitation_waiter(&elic_id));
        assert_eq!(meta.toast_engine.pending_dialogs_count(), 1);
        assert_eq!(meta.toast_engine.pending_elicitations_count(), 1);
    }

    handle_acp_send_prompt_error(
        ctx.clone(),
        s.id.clone(),
        "asst-err-1".into(),
        "binary exited 127".into(),
    )
    .await;

    {
        let meta = ctx.meta_store.read();
        assert_eq!(meta.sessions[&s.id].phase, SessionPhase::Failed);
        assert!(!ctx.coordinator.test_has_dialog_waiter(&dialog.request_id));
        assert!(!ctx.coordinator.test_has_elicitation_waiter(&elic_id));
        assert_eq!(meta.toast_engine.pending_dialogs_count(), 0);
        assert_eq!(meta.toast_engine.pending_elicitations_count(), 0);
        assert!(
            meta.toast_engine
                .inbox()
                .iter()
                .any(|t| t.severity == ToastSeverity::Error
                    && t.body.contains("binary exited 127"))
        );
    }
    let msgs = ctx.transcript_store.snapshot_messages(&s.id).await.unwrap();
    let msg = msgs.iter().find(|m| m.id == "asst-err-1").unwrap();
    assert_eq!(msg.text, "ACP worker error: binary exited 127");
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn warn_missing_acp_bin_emits_diagnostic_and_warning_toast_only_when_enabled() {
    let paths = temp_paths("b1b-warn-bin");
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    assert!(!ctx.warn_missing_acp_bin);
    ctx.warn_missing_acp_bin = true;
    ctx.acp_bin_override = Some(PathBuf::new());

    let addr = spawn_operator_tcp(ctx.clone()).await;
    let cwd = paths.state_dir.display().to_string();
    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd }).to_string()),
        &[],
    )
    .await;
    let s: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let (st_p, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s.id),
        Some(r#"{"text":"hello"}"#),
        &[],
    )
    .await;
    assert_eq!(st_p, 202);

    let msgs = ctx.transcript_store.snapshot_messages(&s.id).await.unwrap();
    assert!(msgs.iter().any(|m| {
        m.role == MessageRole::Assistant
            && m.text == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy."
    }));
    assert!(
        ctx.meta_store
            .read()
            .toast_engine
            .inbox()
            .iter()
            .any(|t| t.severity == ToastSeverity::Warning
                && t.body
                    == "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy.")
    );
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn create_session_fork_validates_parent_and_clones_state_with_fresh_btw() {
    let paths = temp_paths("b1b-fork");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;
    let cwd = paths.state_dir.display().to_string();

    let (st_missing, _) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd, "parent_id": "sess-does-not-exist" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_missing, 404);

    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd, "title": "Origin", "model_id": "gemini-helium" }).to_string()),
        &[],
    )
    .await;
    let parent: SessionSummaryLite = serde_json::from_str(&created).unwrap();
    {
        let mut meta = ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&parent.id).unwrap();
        entry.desired_effort = EffortLevel::High;
        entry.effective_effort = EffortLevel::High;
        entry.mode = PermissionMode::Auto;
        entry.message_count = 1;
        entry.touched = true;
        entry.btw_tabs.push(BtwTab {
            id: "btw-2".into(),
            index: 2,
            model_name: "Claude Opus 4.6".into(),
            messages: Vec::new(),
            working: false,
            queued_prompts: Vec::new(),
            conversation_id: None,
        });
    }
    ctx.transcript_store
        .append_messages(
            &parent.id,
            &[ChatMessage {
                id: "m1".into(),
                role: MessageRole::User,
                text: "seed prompt".into(),
                thought: None,
                created_at_ms: 10,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            }],
        )
        .await
        .unwrap();

    let (st_fork, fork_body) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": cwd, "parent_id": parent.id }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_fork, 201);
    let fork: SessionSummaryLite = serde_json::from_str(&fork_body).unwrap();
    assert_eq!(fork.title, "Origin (fork)");
    assert_eq!(fork.model_id, "gemini-helium");
    assert_eq!(fork.desired_effort, EffortLevel::High);
    assert_eq!(fork.effective_effort, EffortLevel::High);
    assert_eq!(fork.mode, PermissionMode::Auto);
    assert_eq!(fork.message_count, 1);
    assert!(fork.touched);

    let fmsgs = ctx.transcript_store.snapshot_messages(&fork.id).await.unwrap();
    assert_eq!(fmsgs.len(), 1);
    assert_eq!(fmsgs[0].text, "seed prompt");
    let meta = ctx.meta_store.read();
    assert_eq!(meta.sessions[&fork.id].btw_tabs.len(), 1);
    assert_eq!(meta.sessions[&fork.id].btw_tabs[0].id, "btw-1");
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn corrupt_reload_preserves_last_good_slices_and_redacts_secrets() {
    let paths = temp_paths("rf1");
    let agent = paths.state_dir.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models_path = agent.join("models.json");
    fs::write(
        &models_path,
        r#"{"providers":{"opencode-free":{"apiKey":"sk-super-secret-rf1","models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true}]}}}"#,
    )
    .unwrap();
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.agent_dir = agent;
    assert!(ctx.reload_disk_slices_into_meta().0);
    assert!(
        ctx.meta_store
            .read()
            .models
            .iter()
            .any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free")
    );

    fs::write(&models_path, r#"{"providers": "sk-super-secret-rf1-broken""#).unwrap();
    ctx.disk_cache.invalidate_all();
    let _ = ctx.reload_disk_slices_into_meta();
    let meta = ctx.meta_store.read();
    assert!(
        meta.models
            .iter()
            .any(|m| m.canonical_key() == "opencode-free/deepseek-v4.1-flash-1214-free")
    );
    assert!(!format!("{:?}", meta.models).contains("sk-super-secret-rf1"));
    assert!(!format!("{:?}", meta.toast_engine).contains("sk-super-secret-rf1"));
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn catalog_slices_isolate_refreshes_and_do_not_resurrect_deleted_external_providers() {
    let paths = temp_paths("rf2");
    let agent = paths.state_dir.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models_path = agent.join("models.json");
    fs::write(
        &models_path,
        r#"{"providers":{"opencode-free":{"models":[{"id":"ds-1","name":"DS1"}]}}}"#,
    )
    .unwrap();
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.agent_dir = agent;
    assert!(ctx.reload_disk_slices_into_meta().0);

    let agy_snap = {
        let mut meta = ctx.meta_store.write();
        meta.catalog_slices.antigravity.push(ModelEntry {
            id: "acp-fresh".into(),
            name: "ACP Fresh".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        });
        meta.models = meta
            .catalog_slices
            .merge_sorted(&meta.runtime_config.model_effort);
        assert!(meta.models.iter().any(|m| m.canonical_key() == "opencode-free/ds-1"));
        assert!(meta.models.iter().any(|m| m.id == "acp-fresh"));
        meta.catalog_slices.antigravity.clone()
    };
    ctx.persist_catalog_snapshot(&agy_snap);

    fs::remove_file(&models_path).unwrap();
    ctx.disk_cache.invalidate_all();
    assert!(ctx.reload_disk_slices_into_meta().0);
    {
        let meta = ctx.meta_store.read();
        assert!(!meta.models.iter().any(|m| m.provider_slug() == "opencode-free"));
        assert!(meta.models.iter().any(|m| m.id == "acp-fresh"));
    }
    let persisted = fs::read_to_string(paths.state_dir.join("catalog.json")).unwrap();
    assert!(!persisted.contains("opencode-free"));
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn external_provider_selection_persists_slug_skips_acp_config_and_blocks_prompt_cleanly() {
    let paths = temp_paths("rf3");
    let agent = paths.state_dir.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        r#"{"providers":{"opencode-free":{"models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek","reasoning":true},{"id":"gemini-helium","name":"Helium External","reasoning":true}]}}}"#,
    )
    .unwrap();
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.agent_dir = agent;
    let _ = ctx.reload_disk_slices_into_meta();

    let addr = spawn_operator_tcp(ctx.clone()).await;
    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Ext" }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
    let (m_code, m_body) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"model_id":"opencode-free/deepseek-v4.1-flash-1214-free","desired_effort":"high"}"#),
        &[],
    )
    .await;
    assert_eq!(m_code, 200, "model body: {m_body}");
    let updated: SessionSummaryLite = serde_json::from_str(&m_body).unwrap();
    assert_eq!(updated.provider, ProviderKind::External);
    assert_eq!(updated.provider_slug.as_deref(), Some("opencode-free"));

    let (p_code, p_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"hello external"}"#),
        &[],
    )
    .await;
    assert_eq!(p_code, 400, "prompt body: {p_body}");
    assert!(p_body.contains("external_provider_unsupported"));

    let (c_code, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"model_id":"opencode-free/gemini-helium","desired_effort":"high"}"#),
        &[],
    )
    .await;
    assert_eq!(c_code, 200);
    let (e_code, e_body) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"desired_effort":"low"}"#),
        &[],
    )
    .await;
    assert_eq!(e_code, 200);
    let eff_updated: SessionSummaryLite = serde_json::from_str(&e_body).unwrap();
    assert_eq!(eff_updated.provider, ProviderKind::External);
    assert_eq!(eff_updated.provider_slug.as_deref(), Some("opencode-free"));

    let (cp_code, cp_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"hello colliding external"}"#),
        &[],
    )
    .await;
    assert_eq!(cp_code, 400, "collide prompt body: {cp_body}");
    assert!(cp_body.contains("external_provider_unsupported"));
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn dispatch_next_queued_emits_assistant_placeholder_message() {
    let paths = temp_paths("queued-placeholder");
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(paths.state_dir.join("nonexistent-agy"));
    let addr = spawn_operator_tcp(ctx.clone()).await;
    let (code, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.display().to_string(), "title": "Q" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(code, 201, "create body: {created}");
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
    ctx.coordinator.test_push_queued_prompt(
        &sess.id,
        AcpPromptJob {
            message_id: "asst-q1".into(),
            text: "run queued".into(),
            attachments: Vec::new(),
            is_compact: false,
            ..Default::default()
        },
    );

    ctx.dispatch_next_queued(sess.id.0.clone()).await;
    let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[1].role, MessageRole::Assistant);
    assert_eq!(msgs[1].id, "asst-q1");
    let appended_asst = ctx.meta_store.read().replay.iter().any(|env| {
        matches!(
            &env.payload,
            HubPayload::MessageAppended { session_id, message }
                if session_id == sess.id.as_str()
                    && message.id == "asst-q1"
                    && message.role == MessageRole::Assistant
        )
    });
    assert!(appended_asst);
    let _ = ctx.shutdown_tx.send(true);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn idle_reaper_fires_with_idle_acp_worker_and_reaps_children() {
    let paths = temp_paths("idle-reap-worker");
    let script = paths.state_dir.join("idle_worker.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-idle-1"}}), flush=True)
    elif meth == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"done"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(80),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let (pcode, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"quick turn"}"#),
        &[],
    )
    .await;
    assert_eq!(pcode, 202);

    for _ in 0..80 {
        if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
    // Live idle acp_worker child MUST NOT block AppContext::is_idle().
    assert_eq!(ctx.acp_manager().active_worker_count(), 1);
    assert!(ctx.is_idle().await);

    let rx = ctx.shutdown_tx.subscribe();
    let watch_ctx = ctx.clone();
    let watcher = tokio::spawn(async move {
        watch_ctx.run_idle_watcher().await;
    });
    tokio::time::timeout(Duration::from_secs(4), watcher)
        .await
        .unwrap()
        .unwrap();
    assert!(*rx.borrow());
    assert_eq!(ctx.acp_manager().active_worker_count(), 0);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn per_device_focus_never_suppresses_remote_unread_or_unarchives() {
    let paths = temp_paths("focus-unread");
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(PathBuf::new());
    let addr = spawn_remote_tcp(ctx.clone()).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let (_, b1) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp","title":"S1"}"#), &hdrs).await;
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
    let (_, b2) = http_req_tcp(addr, "POST", "/v1/sessions", Some(r#"{"cwd":"/tmp","title":"S2"}"#), &hdrs).await;
    let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

    let (arch_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/archive", s1.id),
        Some("{}"),
        &hdrs,
    )
    .await;
    assert_eq!(arch_code, 200);

    // Remote GET on archived S1 must NOT unarchive it.
    let (get_s1_code, get_s1_body) =
        http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s1.id), None, &hdrs).await;
    assert_eq!(get_s1_code, 200);
    let s1_env: SessionDetailEnvelope = serde_json::from_str(&get_s1_body).unwrap();
    assert!(s1_env.summary.lifecycle.is_archived());

    // Remote client opens S2 AND S2 completes a turn -> unread_done MUST become true!
    let (get_s2_code, _) =
        http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s2.id), None, &hdrs).await;
    assert_eq!(get_s2_code, 200);

    let (p_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s2.id),
        Some(r#"{"text":"work"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p_code, 202);
    tokio::time::sleep(Duration::from_millis(160)).await;

    let (_, after_s2_body) =
        http_req_tcp(addr, "GET", &format!("/v1/sessions/{}", s2.id), None, &hdrs).await;
    let s2_env: SessionDetailEnvelope = serde_json::from_str(&after_s2_body).unwrap();
    assert!(s2_env.summary.unread_done);
    assert_eq!(s2_env.summary.bucket, Some(TriageBucket::NeedsDecision));

    // Explicit POST /v1/sessions/{id}/read clears unread_done.
    let (read_code, read_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/read", s2.id),
        Some(&format!(r#"{{"up_to_seq":{}}}"#, s2_env.summary.last_completed_turn_seq)),
        &hdrs,
    )
    .await;
    assert_eq!(read_code, 200);
    let s2_read: SessionSummaryLite = serde_json::from_str(&read_body).unwrap();
    assert!(!s2_read.unread_done);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn per_connection_tailscale_whois_and_standalone_dual_uds() {
    let paths = temp_paths("whois-dual-uds");
    let standalone = bind_standalone_uds(&paths).unwrap();
    assert!(paths.sock_path.exists());
    assert!(paths.peers_sock_path.exists());
    assert_eq!(
        classify_systemd_unix_listener(&standalone.hub_listener).unwrap(),
        SystemdUnixKind::OperatorHub
    );
    assert_eq!(
        classify_systemd_unix_listener(&standalone.peers_listener).unwrap(),
        SystemdUnixKind::AgentPeers
    );

    let unknown_sock_path = paths.runtime_dir.join("evil.sock");
    let unknown_listener = StdUnixListener::bind(&unknown_sock_path).unwrap();
    assert!(classify_systemd_unix_listener(&unknown_listener).is_err());

    let ts_provider = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let ctx = AppContext::new(
        &paths,
        ts_provider.clone(),
        Duration::from_secs(60),
        false,
    )
    .unwrap();

    let hub_l = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
    let peers_l = PeerCredUnixListener::from_std(standalone.peers_listener).unwrap();
    let hub_app = build_operator_unix_router(ctx.clone());
    let peers_app = build_agent_peers_router(ctx.clone());
    tokio::spawn(async move {
        let _ = axum::serve(hub_l, hub_app).await;
    });
    tokio::spawn(async move {
        let _ = axum::serve(peers_l, peers_app).await;
    });
    let tcp_addr = spawn_remote_tcp(ctx.clone()).await;

    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let (org_remote_code, _) = http_req_tcp(
        tcp_addr,
        "POST",
        "/v1/sessions",
        Some(r#"{"cwd":"/tmp","organizer_triage":true}"#),
        &hdrs,
    )
    .await;
    assert_eq!(org_remote_code, 403);
    assert_eq!(
        http_req_tcp(tcp_addr, "GET", "/v1/config", None, &hdrs).await.0,
        200
    );
    assert_eq!(
        http_req_tcp(tcp_addr, "GET", "/v1/peers", None, &hdrs).await.0,
        404
    );

    // Spoofed local TCP socket where tailscale whois returns mismatch -> 403.
    *ts_provider.whois_override.write().unwrap() = Some(Ok("other@example.com".into()));
    assert_eq!(
        http_req_tcp(tcp_addr, "GET", "/v1/health", None, &hdrs).await.0,
        403
    );
    *ts_provider.whois_override.write().unwrap() = None;

    // Operator hub.sock allows organizer_triage: true and creates session.
    let (op_c, op_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(r#"{"cwd":"/tmp","title":"Target","organizer_triage":true}"#),
        &[],
    )
    .await;
    assert_eq!(op_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&op_body).unwrap();
    assert!(created.organizer_triage);

    // peers.sock enforces Bearer token scopes: PeerRead -> 403 on PATCH triage, OrganizerTriage -> 200.
    let read_tok = ctx
        .peer_signer
        .mint(&PeerTokenClaims {
            sid: SessionId::from("cli-other"),
            acp_sid: None,
            scope: PeerScope::PeerRead,
            iat_ms: now_ms(),
        })
        .unwrap();
    let org_tok = ctx
        .peer_signer
        .mint(&PeerTokenClaims {
            sid: created.id.clone(),
            acp_sid: None,
            scope: PeerScope::OrganizerTriage,
            iat_ms: now_ms(),
        })
        .unwrap();

    let (pr_triage, _) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", created.id),
        Some(r#"{"expected_triage_rev":1,"parked":true}"#),
        &[("Authorization", &format!("Bearer {read_tok}"))],
    )
    .await;
    assert_eq!(pr_triage, 403);

    let (pr_prompt, _) = http_req_uds(
        &paths.peers_sock_path,
        "POST",
        &format!("/v1/sessions/{}/prompt", created.id),
        Some(r#"{"text":"hi"}"#),
        &[("Authorization", &format!("Bearer {org_tok}"))],
    )
    .await;
    assert_eq!(pr_prompt, 404);

    let (org_triage, _) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", created.id),
        Some(r#"{"expected_triage_rev":1,"parked":true,"cluster":"ops"}"#),
        &[("Authorization", &format!("Bearer {org_tok}"))],
    )
    .await;
    assert_eq!(org_triage, 200);

    let (peers_list_code, peers_list_body) = http_req_uds(
        &paths.peers_sock_path,
        "GET",
        "/v1/peers?cluster=ops",
        None,
        &[("Authorization", &format!("Bearer {read_tok}"))],
    )
    .await;
    assert_eq!(peers_list_code, 200);
    let peers: Vec<PeerSessionView> = serde_json::from_str(&peers_list_body).unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].cluster.as_deref(), Some("ops"));
    assert!(peers[0].parked);

    // Standalone shutdown unlinks BOTH hub.sock and peers.sock.
    drop(standalone.lock);
    maybe_unlink_sockets(&paths.sock_path, &paths.peers_sock_path, false);
    assert!(!paths.sock_path.exists());
    assert!(!paths.peers_sock_path.exists());
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn btw_prompt_route_and_folders_and_client_msg_id_dedup() {
    let paths = temp_paths("btw-dedup");
    let proj = paths.state_dir.join("my-proj");
    fs::create_dir_all(&proj).unwrap();
    fs::write(proj.join("Cargo.toml"), "[package]").unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(PathBuf::new());
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": proj.display().to_string(), "title": "Main" }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    // /btw prompt action appends messages and emits BtwUpdated.
    let btw_prompt = BtwActionRequest::Prompt {
        tab_id: "btw-1".into(),
        text: "side question".into(),
        attachments: Vec::new(),
    };
    let (btw_code, btw_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&btw_prompt).unwrap()),
        &[],
    )
    .await;
    assert_eq!(btw_code, 200);
    let btw_resp: agy_protocol::wire::BtwActionResponse =
        serde_json::from_str(&btw_body).unwrap();
    assert_eq!(btw_resp.tabs[0].messages.len(), 2);
    assert_eq!(btw_resp.tabs[0].messages[0].text, "side question");
    assert_eq!(btw_resp.tabs[0].messages[1].text, "[/btw] side question");

    // client_msg_id deduplicates retries; empty client_msg_id skips dedup.
    let (p1, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"client_msg_id":"cid-1","text":"once"}"#),
        &[],
    )
    .await;
    assert_eq!(p1, 202);
    let (p1_dup, p1_dup_body) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"client_msg_id":"cid-1","text":"once"}"#),
        &[],
    )
    .await;
    assert_eq!(p1_dup, 202);
    assert!(p1_dup_body.contains("\"deduplicated\":true"));

    // Folders routes work via Hub.
    let (f_code, f_body) = http_req_tcp(addr, "GET", "/v1/folders", None, &[]).await;
    assert_eq!(f_code, 200);
    assert!(f_body.contains("my-proj"));

    let browse_path = format!(
        "/v1/folders/browse?path={}&hidden=false",
        proj.parent().unwrap().display()
    );
    let (b_code, b_body) = http_req_tcp(addr, "GET", &browse_path, None, &[]).await;
    assert_eq!(b_code, 200);
    let b_resp: agy_protocol::wire::BrowseFoldersResponse = serde_json::from_str(&b_body).unwrap();
    assert!(b_resp.readable);
    assert!(b_resp.entries.iter().any(|e| e.name == "my-proj"));

    let (rl_code, rl_body) = http_req_tcp(
        addr,
        "POST",
        "/v1/folders/resolve-launch",
        Some(&serde_json::json!({ "cwd": proj.display().to_string() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(rl_code, 200);
    let action: LaunchCwdAction = serde_json::from_str(&rl_body).unwrap();
    assert_eq!(action, LaunchCwdAction::ActivateExisting(sess.id.0));
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn boot_recovery_reaps_orphan_pid_and_reconciles_gw_anchor() {
    use crate::store::meta_store::SessionMetaEntry;
    use axum::routing::get;
    use axum::{Json, Router};

    let paths = temp_paths("boot-rec");
    let app = Router::new().route(
        "/v1/chats/cid-boot",
        get(|| async {
            Json(serde_json::json!({
                "id": "cid-boot",
                "messages": [
                    { "id": "u1", "role": "user", "content": "ask" },
                    { "id": "a1", "role": "assistant", "content": "boot recovered answer" }
                ]
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = PiAgyConfig::default();
    cfg.gemini_web.server_url = format!("http://{gw_addr}");

    // Spawn a real dummy child process to simulate an orphaned worker PID.
    let mut orphan_child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let orphan_pid = orphan_child.id();
    let orphan_ticks = providers::acp::read_proc_start_ticks(orphan_pid).unwrap();

    {
        let ctx1 = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        ctx1.persist_config_snapshot(&cfg);
        let persisted = {
            let mut meta = ctx1.meta_store.write();
            meta.insert_session(SessionMetaEntry {
                id: SessionId::from("sess-acp"),
                title: "Stuck ACP".into(),
                cwd: paths.state_dir.display().to_string(),
                phase: SessionPhase::Working,
                provider: ProviderKind::AntigravityAcp,
                active_worker_pid: Some((orphan_pid, orphan_ticks)),
                ..Default::default()
            });
            meta.insert_session(SessionMetaEntry {
                id: SessionId::from("sess-gw"),
                title: "Stuck GW".into(),
                cwd: paths.state_dir.display().to_string(),
                phase: SessionPhase::Working,
                provider: ProviderKind::GeminiWebTasks,
                external_run_anchor: Some(ExternalRunAnchor {
                    version: 1,
                    provider_chat_id: "cid-boot".into(),
                    request_id: None,
                    turn_index: 1,
                    started_at_ms: now_ms().saturating_sub(5_000),
                }),
                ..Default::default()
            });
            meta.to_persisted_meta_file()
        };
        ctx1.persist_meta_snapshot(&persisted);
    }

    let ctx2 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    // Wait for orphan wait thread to reap zombie after SIGTERM.
    let reap_waiter = std::thread::spawn(move || orphan_child.wait());
    ctx2.run_boot_recovery().await;
    let wait_status = reap_waiter.join().unwrap().unwrap();
    assert!(!wait_status.success());

    {
        let meta = ctx2.meta_store.read();
        let acp = &meta.sessions[&SessionId::from("sess-acp")];
        assert_eq!(acp.phase, SessionPhase::Failed);
        assert!(acp.last_completed_turn_seq > acp.last_read_seq);
        assert!(acp.active_worker_pid.is_none());

        let gw = &meta.sessions[&SessionId::from("sess-gw")];
        assert_eq!(gw.phase, SessionPhase::Idle);
        assert!(gw.external_run_anchor.is_none());
    }
    let gw_msgs = ctx2
        .transcript_store
        .snapshot_messages(&SessionId::from("sess-gw"))
        .await
        .unwrap();
    assert_eq!(gw_msgs.len(), 1);
    assert_eq!(gw_msgs[0].text, "boot recovered answer");
    assert!(gw_msgs[0].is_recovered);

    srv.abort();
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn gw_tasks_multi_wave_e2e_harvests_wave2_and_surfaces_failures() {
    use crate::store::meta_store::SessionMetaEntry;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let status_polls = Arc::new(AtomicUsize::new(0));
    let status_polls_c = status_polls.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<serde_json::Value>| async move {
                let prompt = body["messages"][0]["content"].as_str().unwrap_or("");
                if prompt.contains("fail-me") {
                    let sse = concat!(
                        ": status {\"cid\":\"c_e2e_fail\",\"phase\":\"waiting_subagents\",\"subagents_running\":1,\"subagents_total\":1,\"account\":1}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [("content-type", "text/event-stream"), ("x-request-id", "req-fail")],
                        sse,
                    )
                } else {
                    let sse = concat!(
                        ": stream-open {\"req_id\":\"req-e2e\",\"account\":1}\n\n",
                        ": status {\"cid\":\"c_e2e_mw\",\"phase\":\"thinking\",\"request_id\":\"req-e2e\",\"account\":1}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Wave 1 thought\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [("content-type", "text/event-stream"), ("x-request-id", "req-e2e")],
                        sse,
                    )
                }
            }),
        )
        .route(
            "/v1/chats/status",
            get(move |axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| {
                let status_polls_c = status_polls_c.clone();
                async move {
                    if params.get("cid").map(String::as_str) == Some("c_e2e_fail") {
                        return Json(serde_json::json!({
                            "cid": "c_e2e_fail",
                            "running": false,
                            "failed": true,
                            "phase": "error",
                            "error": "upstream exploded",
                            "account": 1
                        }));
                    }
                    let n = status_polls_c.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Json(serde_json::json!({
                            "cid": "c_e2e_mw",
                            "running": true,
                            "phase": "thinking",
                            "awaiting_subagents": true,
                            "subagents_running": 2,
                            "subagents_total": 2,
                            "account": 1
                        }))
                    } else {
                        Json(serde_json::json!({
                            "cid": "c_e2e_mw",
                            "running": false,
                            "phase": "idle",
                            "subagents_running": 0,
                            "subagents_total": 2,
                            "latest_text_len": 29,
                            "account": 1
                        }))
                    }
                }
            }),
        )
        .route(
            "/v1/chats/{cid}",
            get(|axum::extract::Path(cid): axum::extract::Path<String>| async move {
                Json(serde_json::json!({
                    "cid": cid,
                    "title": "ValEngine E2E",
                    "account": 1,
                    "turns": [
                        {"role": "user", "text": "audit"},
                        {"role": "assistant", "text": "", "thoughts": "Wave 1 thought"},
                        {"role": "assistant", "text": "**TL;DR:** E2E audit verdict.", "thoughts": "Wave 2 thought"}
                    ]
                }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let paths = temp_paths("gw-mw-e2e");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let mut cfg = PiAgyConfig::default();
    cfg.gemini_web.server_url = format!("http://{gw_addr}");
    ctx.persist_config_snapshot(&cfg);
    ctx.meta_store.write().runtime_config = cfg;

    let sid_ok = SessionId::from("sess-gw-ok");
    let sid_fail = SessionId::from("sess-gw-fail");
    let persisted = {
        let mut meta = ctx.meta_store.write();
        for (sid, title) in [(&sid_ok, "GW OK"), (&sid_fail, "GW Fail")] {
            meta.insert_session(SessionMetaEntry {
                id: sid.clone(),
                title: title.into(),
                cwd: paths.state_dir.display().to_string(),
                phase: SessionPhase::Idle,
                provider: ProviderKind::GeminiWebTasks,
                provider_slug: Some("gemini-web".into()),
                model_id: "carbon:tasks".into(),
                model_name: "Gemini 4 Carbon (Tasks)".into(),
                ..Default::default()
            });
        }
        meta.to_persisted_meta_file()
    };
    ctx.persist_meta_snapshot(&persisted);

    ctx.send_prompt_op(
        sid_ok.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            text: "audit".into(),
            attachments: vec![],
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            client_msg_id: "c-ok".into(),
        },
    )
    .await
    .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let phase = ctx.meta_store.read().sessions[&sid_ok].phase;
        if phase == SessionPhase::Idle || phase == SessionPhase::Failed {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for GW multi-wave turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    {
        let meta = ctx.meta_store.read();
        let s = meta.to_summary_lite(&sid_ok).unwrap();
        assert_eq!(s.phase, SessionPhase::Idle);
        assert!(s.gw_status.is_none(), "gw_status must clear on completion");
        assert!(
            meta.sessions[&sid_ok].external_run_anchor.is_none(),
            "anchor must clear on completion"
        );
        assert_eq!(s.last_message_preview.as_deref(), Some("**TL;DR:** E2E audit verdict."));
    }
    let msgs_ok = ctx.transcript_store.snapshot_messages(&sid_ok).await.unwrap();
    assert_eq!(msgs_ok.len(), 2);
    assert_eq!(msgs_ok[1].text, "**TL;DR:** E2E audit verdict.");
    let th = msgs_ok[1].thought.as_deref().unwrap_or("");
    assert!(th.contains("Wave 1 thought"));
    assert!(th.contains("Wave 2 thought"));
    assert_eq!(th.matches("Wave 1 thought").count(), 1);
    assert!(msgs_ok[1].telemetry.as_ref().and_then(|t| t.duration_ms).is_some());

    // Reopening the multi-wave chat must not duplicate Wave 2 or bump synced_message_count.
    let reopened = ctx
        .open_web_chat_op(agy_protocol::wire::OpenWebChatRequest {
            cid: "c_e2e_mw".into(),
            cwd: paths.state_dir.display().to_string(),
            account: Some(1),
        })
        .await
        .unwrap();
    assert_eq!(reopened.id, sid_ok);
    let msgs_after_reopen = ctx.transcript_store.snapshot_messages(&sid_ok).await.unwrap();
    assert_eq!(msgs_after_reopen.len(), 2);
    assert_eq!(
        ctx.coordinator
            .with_chat_bindings(|b| b.get(&sid_ok.0).map(|x| x.synced_message_count)),
        Some(2)
    );

    ctx.send_prompt_op(
        sid_fail.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            text: "fail-me".into(),
            attachments: vec![],
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            client_msg_id: "c-fail".into(),
        },
    )
    .await
    .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let phase = ctx.meta_store.read().sessions[&sid_fail].phase;
        if phase == SessionPhase::Failed || phase == SessionPhase::Idle {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for GW failed turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    {
        let meta = ctx.meta_store.read();
        let s = meta.to_summary_lite(&sid_fail).unwrap();
        assert_eq!(s.phase, SessionPhase::Failed);
        assert!(s.gw_status.is_none(), "gw_status must clear on failure");
        assert!(meta.sessions[&sid_fail].external_run_anchor.is_none());
        assert!(
            meta.toast_engine
                .inbox()
                .iter()
                .any(|t| t.dedupe_key.as_deref() == Some("gw-send-err:sess-gw-fail")),
            "expected gw-send-err toast in inbox"
        );
    }
    let msgs_fail = ctx.transcript_store.snapshot_messages(&sid_fail).await.unwrap();
    assert_eq!(msgs_fail.len(), 2);
    assert!(
        msgs_fail[1].text.contains("Gemini Web error: upstream exploded"),
        "expected failure message in transcript, got {:?}",
        msgs_fail[1].text
    );

    let _ = ctx.shutdown_tx.send(true);
    srv.abort();
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn gw_stale_events_and_boot_reset_clear_status_and_anchor() {
    use crate::providers::gemini_web::{GwChatBinding, GwEvent};
    use crate::store::meta_store::SessionMetaEntry;
    use agy_protocol::session::GeminiWebStatus;

    let paths = temp_paths("gw-stale-clear");
    {
        let ctx1 = AppContext::new(
            &paths,
            Arc::new(MockTailscale::new(Some("owner@example.com"))),
            Duration::from_secs(60),
            false,
        )
        .unwrap();
        let persisted = {
            let mut meta = ctx1.meta_store.write();
            meta.insert_session(SessionMetaEntry {
                id: SessionId::from("sess-no-anchor"),
                title: "GW Crash Pre-CID".into(),
                cwd: paths.state_dir.display().to_string(),
                phase: SessionPhase::Working,
                provider: ProviderKind::GeminiWebTasks,
                gw_status: Some(GeminiWebStatus {
                    phase: "waiting_subagents".into(),
                    subagents_running: 1,
                    subagents_total: 1,
                    ..Default::default()
                }),
                external_run_anchor: None,
                ..Default::default()
            });
            meta.insert_session(SessionMetaEntry {
                id: SessionId::from("sess-stale-ev"),
                title: "GW Stale Event".into(),
                cwd: paths.state_dir.display().to_string(),
                phase: SessionPhase::Working,
                provider: ProviderKind::GeminiWebTasks,
                ..Default::default()
            });
            meta.to_persisted_meta_file()
        };
        ctx1.persist_meta_snapshot(&persisted);
        let _ = ctx1.shutdown_tx.send(true);
    }

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    // Boot reset without external_run_anchor must clear stale gw_status.
    {
        let meta = ctx.meta_store.read();
        let s = &meta.sessions[&SessionId::from("sess-no-anchor")];
        assert_eq!(s.phase, SessionPhase::Failed);
        assert!(s.gw_status.is_none(), "boot reset must clear gw_status");
    }

    ctx.ensure_pumps_started();
    let sid = SessionId::from("sess-stale-ev");
    ctx.coordinator.with_runtime_mut(|rt| {
        let e = rt.entry(sid.clone()).or_default();
        e.active_prompt_msg_id = Some("m-turn-1".into());
    });
    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&sid).unwrap().phase = SessionPhase::Working;
    }
    ctx.cancel_turn_op(sid.0.clone()).unwrap();

    let tx = ctx.coordinator.gw_tx_clone();
    let _ = tx.send(GwEvent::StatusUpdated {
        session_id: sid.0.clone(),
        message_id: "m-turn-1".into(),
        status: GeminiWebStatus {
            phase: "waiting_subagents".into(),
            subagents_running: 2,
            subagents_total: 2,
            ..Default::default()
        },
    });
    let _ = tx.send(GwEvent::AnchorUpdated {
        session_id: sid.0.clone(),
        message_id: "m-turn-1".into(),
        anchor: Some(ExternalRunAnchor {
            version: 1,
            provider_chat_id: "c_stale".into(),
            request_id: Some("req-stale".into()),
            turn_index: 1,
            started_at_ms: now_ms(),
        }),
    });
    let _ = tx.send(GwEvent::BindingUpdated {
        session_id: sid.0.clone(),
        message_id: "m-turn-1".into(),
        binding: GwChatBinding {
            session_id: sid.0.clone(),
            gw_session_id: "gw-stale".into(),
            active_cid: Some("c_stale".into()),
            last_request_id: Some("req-stale".into()),
            synced_message_count: 2,
            account: Some("1".into()),
        },
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    {
        let meta = ctx.meta_store.read();
        let s = &meta.sessions[&sid];
        assert!(s.gw_status.is_none(), "stale StatusUpdated must be ignored");
        assert!(
            s.external_run_anchor.is_none(),
            "stale AnchorUpdated must be ignored"
        );
    }
    assert!(
        ctx.coordinator
            .with_chat_bindings(|b| b.get(&sid.0).is_none()),
        "stale BindingUpdated must be ignored"
    );

    let _ = ctx.shutdown_tx.send(true);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn idle_reaper_wakes_when_undo_ttl_expires_without_extra_events() {
    let paths = temp_paths("idle-undo-ttl");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(50),
        false,
    )
    .unwrap();

    // Seed short-lived undo toast and do NOT send any extra idle_notify afterward.
    let _ = ctx.seed_undo_toast("s-1", 60).await;
    assert!(!ctx.is_idle().await);

    let rx = ctx.shutdown_tx.subscribe();
    let watch_ctx = ctx.clone();
    let watcher = tokio::spawn(async move {
        watch_ctx.run_idle_watcher().await;
    });

    tokio::time::timeout(Duration::from_secs(2), watcher)
        .await
        .expect("idle watcher must wake after undo TTL expires")
        .unwrap();
    assert!(*rx.borrow());
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn idle_reaper_wakes_when_managed_terminal_exits() {
    let paths = temp_paths("idle-managed-term");
    let script = paths.state_dir.join("term_worker.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-term-1"}}), flush=True)
    elif meth == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","id":701,"method":"terminal/create","params":{"command":"sh","args":["-c","sleep 0.15"]}}), flush=True)
        _ = sys.stdin.readline()
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"spawned"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(50),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let (pcode, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"spawn terminal"}"#),
        &[],
    )
    .await;
    assert_eq!(pcode, 202);

    for _ in 0..80 {
        if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
    // Terminal is still running -> is_idle() must be false!
    assert!(ctx.acp_manager().has_running_terminals());
    assert!(!ctx.is_idle().await);

    let rx = ctx.shutdown_tx.subscribe();
    let watch_ctx = ctx.clone();
    let watcher = tokio::spawn(async move {
        watch_ctx.run_idle_watcher().await;
    });

    // No SSE/RPC traffic occurs; terminal exit notifies idle_notify and watcher shuts down.
    tokio::time::timeout(Duration::from_secs(3), watcher)
        .await
        .expect("idle watcher must wake when managed terminal exits")
        .unwrap();
    assert!(*rx.borrow());
    assert_eq!(ctx.acp_manager().active_worker_count(), 0);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn steer_interrupt_cancels_inflight_acp_turn_without_clobbering_new_turn() {
    let paths = temp_paths("steer-acp");
    let script = paths.state_dir.join("steer_worker.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys, threading, time

cancelled = threading.Event()
active_prompt_id = None
lock = threading.Lock()

def handle_prompt(mid, text):
    global active_prompt_id
    if text == "slow":
        cancelled.wait(timeout=3.0)
        with lock:
            active_prompt_id = None
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"cancelled"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"steered:" + text}}}}), flush=True)
        with lock:
            active_prompt_id = None
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)

for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-steer-1"}}), flush=True)
    elif meth == "session/prompt":
        txt = m["params"]["prompt"][0]["text"]
        cancelled.clear()
        with lock:
            active_prompt_id = mid
        threading.Thread(target=handle_prompt, args=(mid, txt), daemon=True).start()
    elif meth == "session/cancel":
        cancelled.set()
    elif meth == "session/close":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (_, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    // Start slow turn
    let (p1, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"client_msg_id":"c1","text":"slow"}"#),
        &[],
    )
    .await;
    assert_eq!(p1, 202);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let pid_before = ctx.acp_manager().handle(sess.id.as_str()).unwrap().pid();

    // Steer-interrupt while slow turn is active!
    let (p2, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"client_msg_id":"c2","text":"fast","delivery":"steer_interrupt"}"#),
        &[],
    )
    .await;
    assert_eq!(p2, 202);

    for _ in 0..80 {
        if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);
    let pid_after = ctx.acp_manager().handle(sess.id.as_str()).unwrap().pid();
    assert_eq!(pid_after, pid_before, "steered prompt must reuse worker without 5s SIGKILL");

    let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    assert!(msgs.iter().any(|m| m.text == "steered:fast"));

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn auto_compact_single_user_msg_non_looping_and_abort_clears_deferred() {
    let paths = temp_paths("autocompact");
    let script = paths.state_dir.join("mock-cmp.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-cmp"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][0]["text"]
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":f"ok:{txt}"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (code, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(code, 201);
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    // Force context_tokens above threshold so first prompt triggers /compact.
    let threshold = {
        let mut meta = ctx.meta_store.write();
        meta.runtime_config.auto_compact.enabled = true;
        let thr = meta.runtime_config.auto_compact.threshold_tokens;
        meta.sessions.get_mut(&sess.id).unwrap().context_tokens = thr + 5_000;
        thr
    };

    let (p_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"ship it"}"#),
        &[],
    )
    .await;
    assert_eq!(p_code, 202);

    // Wait until /compact AND deferred "ship it" both finish.
    for _ in 0..100 {
        let done = {
            let meta = ctx.meta_store.read();
            let s = &meta.sessions[&sess.id];
            s.phase == SessionPhase::Idle && s.message_count >= 4
        };
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let user_texts: Vec<&str> = msgs
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(
        user_texts,
        vec!["/compact", "ship it"],
        "original prompt text must appear exactly once after /compact"
    );
    assert!(
        ctx.meta_store.read().sessions[&sess.id].context_tokens < threshold,
        "context_tokens must be reset on compact completion to prevent loop"
    );

    // Verify abort_session_runtime clears deferred_post_compact.
    ctx.coordinator.test_set_deferred_post_compact(
        &sess.id,
        Some(AcpPromptJob {
            message_id: "m-def".into(),
            text: "stale".into(),
            attachments: vec![],
            is_compact: false,
            ..Default::default()
        }),
    );
    let _ = abort_session_runtime(&ctx, &sess.id);
    assert!(!ctx.coordinator.test_has_deferred_post_compact(&sess.id));

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[test]
fn systemd_listen_matching_checks_exact_socket_path() {
    let listen = "/run/user/1000/agy/hub.sock (Stream)\n127.0.0.1:8788 (Stream)\n/run/user/1000/agy/peers.sock (Stream)\n";
    assert!(systemd_listen_contains_socket(
        listen,
        Path::new("/run/user/1000/agy/hub.sock")
    ));
    assert!(systemd_listen_contains_socket(
        listen,
        Path::new("/run/user/1000/agy/peers.sock")
    ));
    assert!(!systemd_listen_contains_socket(
        listen,
        Path::new("/tmp/isolated/agy/hub.sock")
    ));
    assert!(!systemd_listen_contains_socket(
        listen,
        Path::new("/run/user/1000/agy/hub.sock2")
    ));
}

#[tokio::test]
async fn shutdown_wait_keeps_server_alive_until_shutdown_signal_fires() {
    let paths = temp_paths("shutdown-wait");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("op@tail.net"))),
        Duration::from_secs(300),
        true,
    )
    .unwrap();
    let mut rx = ctx.shutdown_tx.subscribe();
    let alive = Arc::new(AtomicBool::new(true));
    let alive_task = alive.clone();
    let handle = tokio::spawn(async move {
        let _ = rx.changed().await;
        alive_task.store(false, Ordering::SeqCst);
    });

    let wait_ctx = ctx.clone();
    let drain_task = tokio::spawn(async move {
        wait_for_shutdown(&wait_ctx.shutdown_tx).await;
        shutdown_servers_and_flush(&wait_ctx, vec![handle]).await;
    });

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        alive.load(Ordering::SeqCst),
        "server handle must remain alive while shutdown_tx is false"
    );
    assert!(!drain_task.is_finished());

    let _ = ctx.shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(2), drain_task)
        .await
        .expect("drain task must finish after shutdown signal")
        .unwrap();
    assert!(!alive.load(Ordering::SeqCst));
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn turn_start_direct_and_queued_clears_heavy_next_and_disposition() {
    use agy_protocol::triage::BoardDisposition;
    use agy_protocol::wire::PatchTriageRequest;

    let paths = temp_paths("rf1-turn-start");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;

    // Create S1 for direct send_prompt_op.
    let (c1, b1) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let patch_body = serde_json::to_string(&PatchTriageRequest {
        expected_triage_rev: s1.triage.rev,
        parked: None,
        cluster: None,
        waiting_on: None,
        heavy_next: Some(true),
        disposition: Some(Some(BoardDisposition::Done)),
    })
    .unwrap();
    let (p1_code, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s1.id),
        Some(&patch_body),
        &[],
    )
    .await;
    assert_eq!(p1_code, 200);

    let mut rx1 = ctx.meta_store.read().tx.subscribe();
    let (send_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s1.id),
        Some(r#"{"client_msg_id":"rf1-direct","text":"go"}"#),
        &[],
    )
    .await;
    assert_eq!(send_code, 202);

    let mut saw_direct_cleared = false;
    while let Ok(env) = rx1.try_recv() {
        if let HubPayload::SessionUpsert { session } = env.payload
            && session.id == s1.id
            && session.phase == SessionPhase::Working
        {
            assert!(!session.triage.heavy_next);
            assert_eq!(session.triage.disposition, None);
            saw_direct_cleared = true;
            break;
        }
    }
    assert!(
        saw_direct_cleared,
        "expected SessionUpsert clearing heavy_next and disposition on direct turn start"
    );

    // Create S2 for queued prompt drain via dispatch_next_queued.
    let (c2, b2) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c2, 201);
    let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();
    {
        let mut meta = ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&s2.id).unwrap();
        entry.triage.heavy_next = true;
        entry.triage.disposition = Some(BoardDisposition::Done);
        entry.phase = SessionPhase::Idle;
    }
    ctx.coordinator.test_push_queued_prompt(
        &s2.id,
        AcpPromptJob {
            message_id: "msg-queued-rf1".into(),
            text: "queued follow-up".into(),
            attachments: Vec::new(),
            is_compact: false,
            ..Default::default()
        },
    );

    let mut rx2 = ctx.meta_store.read().tx.subscribe();
    ctx.dispatch_next_queued(s2.id.to_string()).await;

    let mut saw_queued_cleared = false;
    while let Ok(env) = rx2.try_recv() {
        if let HubPayload::SessionUpsert { session } = env.payload
            && session.id == s2.id
            && session.phase == SessionPhase::Working
        {
            assert!(!session.triage.heavy_next);
            assert_eq!(session.triage.disposition, None);
            saw_queued_cleared = true;
            break;
        }
    }
    assert!(
        saw_queued_cleared,
        "expected SessionUpsert clearing heavy_next and disposition on queued turn start"
    );

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, body).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

async fn wait_session_idle(ctx: &AppContext, sid: &SessionId, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let phase = ctx
            .meta_store
            .read()
            .sessions
            .get(sid)
            .map(|e| e.phase);
        if matches!(
            phase,
            Some(SessionPhase::Idle | SessionPhase::Aborted | SessionPhase::Failed)
        ) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for session {} to settle (last phase={phase:?})",
            sid.0
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn saved_acp_session_paginates_replays_history_and_resumes_same_acp_id() {
    let paths = temp_paths("saved-acp-replay");
    let work_dir = paths.state_dir.join("repo");
    fs::create_dir_all(&work_dir).unwrap();
    let log_path = paths.state_dir.join("rpc.log");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-replay.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
LOG = open({:?}, "a", buffering=1)
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/list":
        cur = params.get("cursor")
        if not cur:
            res = {{
                "sessions": [{{"sessionId": "pi-acp-1", "title": "Pi Debug Thread", "cwd": {:?}, "updatedAt": "2026-12-30T01:00:00Z"}}],
                "nextCursor": "page2"
            }}
        else:
            res = {{
                "sessions": [
                    {{"sessionId": "pi-acp-1", "title": "Duplicate Ignored", "cwd": {:?}}},
                    {{"sessionId": "pi-acp-2", "title": "Second Page Thread", "cwd": {:?}}}
                ]
            }}
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":res}}) + "\n")
    elif meth == "session/load":
        cur_sid = params.get("sessionId")
        LOG.write(f"load:{{cur_sid}}\n")
        for upd in [
            {{"sessionUpdate": "user_message_chunk", "content": {{"type": "text", "text": "hello "}}}},
            {{"sessionUpdate": "user_message_chunk", "content": {{"type": "text", "text": "pi"}}}},
            {{"sessionUpdate": "agent_thought_chunk", "content": {{"type": "text", "text": "thinking..."}}}},
            {{"sessionUpdate": "tool_call", "toolCallId": "tc-1", "kind": "read", "title": "main.rs", "status": "completed"}},
            {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "hi from agy"}}}},
            {{"sessionUpdate": "session_info_update", "title": "Replayed Real Title"}},
            {{"sessionUpdate": "usage_update", "used": 1234, "size": 200000}},
        ]:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":upd}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "sessionId": cur_sid,
            "configOptions": [
                {{"id": "model", "category": "model", "currentValue": "gemini-helium", "options": [{{"value": "gemini-helium", "name": "Gemini Helium"}}]}},
                {{"id": "thought_level", "category": "thought_level", "currentValue": "high", "options": [{{"value": "low"}}, {{"value": "high"}}]}},
                {{"id": "mode", "category": "mode", "currentValue": "plan", "options": [{{"value": "default"}}, {{"value": "plan"}}]}}
            ]
        }}}}) + "\n")
    elif meth == "session/new":
        cur_sid = "unexpected-fresh-session"
        LOG.write("new:unexpected\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        LOG.write(f"prompt:{{cur_sid}}:{{params['prompt'][0]['text']}}\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"continued cleanly"}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            log_path.display().to_string(),
            work_dir.display().to_string(),
            work_dir.display().to_string(),
            work_dir.display().to_string(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let list_resp = ctx
        .acp_manager()
        .run_agy_command(&agy_protocol::wire::AgyCommandRequest::ListSavedSessions {
            cwd: work_dir.display().to_string(),
        })
        .await
        .unwrap();
    assert_eq!(list_resp.saved_sessions.len(), 2);
    assert_eq!(list_resp.saved_sessions[0].acp_session_id, "pi-acp-1");
    assert_eq!(list_resp.saved_sessions[1].acp_session_id, "pi-acp-2");

    let loaded = ctx
        .load_saved_session_op("pi-acp-1", &work_dir.display().to_string(), Some("Fallback Title"))
        .await
        .unwrap();
    assert_eq!(loaded.title, "Replayed Real Title");
    assert_eq!(loaded.acp_session_id.as_deref(), Some("pi-acp-1"));
    assert_eq!(loaded.model_id, "gemini-helium");
    assert_eq!(loaded.effective_effort, EffortLevel::High);
    assert_eq!(loaded.mode, PermissionMode::Plan);
    assert_eq!(loaded.context_tokens, 1234);
    assert_eq!(loaded.max_context_tokens, 200000);
    assert_eq!(loaded.message_count, 2);

    let msgs = ctx.transcript_store.snapshot_messages(&loaded.id).await.unwrap();
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[0].text, "hello pi");
    assert_eq!(msgs[1].role, MessageRole::Assistant);
    assert_eq!(msgs[1].text, "hi from agy");
    assert_eq!(msgs[1].thought.as_deref(), Some("thinking..."));
    assert_eq!(msgs[1].tool_calls.len(), 1);
    assert_eq!(msgs[1].tool_calls[0].id, "tc-1");

    // Follow-up prompt must reload the exact same ACP session (no "saved state diverged" reset).
    let _ = ctx
        .send_prompt_op(
            loaded.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "c-followup".into(),
                text: "follow up".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    wait_session_idle(&ctx, &loaded.id, Duration::from_secs(5)).await;

    let log = fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("prompt:pi-acp-1:follow up"), "unexpected log: {log}");
    assert!(!log.contains("new:unexpected"), "must not reset diverged session: {log}");
    assert_eq!(
        ctx.meta_store.read().sessions[&loaded.id].acp_session_id.as_deref(),
        Some("pi-acp-1")
    );

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn revert_redo_git_worktree_multistep_mtime_and_branch_context() {
    let paths = temp_paths("revert-redo-git");
    let repo = paths.state_dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    fs::write(repo.join("keep.txt"), "unchanged\n").unwrap();
    fs::write(repo.join("target.txt"), "v0\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-q", "-m", "init"]);
    fs::write(repo.join(".git/info/exclude"), "local-only.txt\n").unwrap();
    fs::write(repo.join("local-only.txt"), "keep excluded\n").unwrap();

    let keep_mtime_before = fs::metadata(repo.join("keep.txt")).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    let log_path = paths.state_dir.join("branch.log");
    let state_json = paths.state_dir.join("acp_turns.json");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-edit.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
REPO = Path({:?})
LOG = open({:?}, "a", buffering=1)
STATE = Path({:?})
def load_state():
    return json.loads(STATE.read_text()) if STATE.exists() else {{}}
def save_state(d):
    STATE.write_text(json.dumps(d))
session_counter = 0
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/new":
        session_counter += 1
        cur_sid = f"acp-s{{session_counter}}-{{os.getpid()}}"
        LOG.write(f"new:{{cur_sid}}\n")
        d = load_state()
        d[cur_sid] = 0
        save_state(d)
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/load":
        cur_sid = params["sessionId"]
        LOG.write(f"load:{{cur_sid}}\n")
        count = load_state().get(cur_sid, 0)
        for i in range(count):
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"user_message","content":{{"type":"text","text":f"u{{i}}"}}}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":f"a{{i}}"}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        blocks = params["prompt"]
        LOG.write(f"prompt:{{cur_sid}}:{{json.dumps(blocks)}}\n")
        d = load_state()
        d[cur_sid] = d.get(cur_sid, 0) + 1
        save_state(d)
        txt = blocks[-1].get("text", "")
        if "turn1" in txt:
            (REPO / "target.txt").write_text("v1\n")
            (REPO / "turn1.txt").write_text("created in turn 1\n")
        elif "turn2" in txt:
            (REPO / "target.txt").write_text("v2\n")
            (REPO / "sub").mkdir(exist_ok=True)
            (REPO / "sub" / "turn2.txt").write_text("created in turn 2\n")
            (REPO / "excluded-new.txt").write_text("do not delete\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":f"done {{txt}}"}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            repo.display().to_string(),
            log_path.display().to_string(),
            state_json.display().to_string(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo.display().to_string(),
                title: Some("Edit Test".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // Turn 1
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "t1".into(),
                text: "turn1 edit".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    let orig_acp_id = ctx
        .meta_store
        .read()
        .sessions[&sess.id]
        .acp_session_id
        .clone()
        .unwrap();
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v1\n");
    assert!(repo.join("turn1.txt").is_file());

    // Turn 2 (also add a file excluded in .git/info/exclude during turn 2)
    fs::write(repo.join(".git/info/exclude"), "local-only.txt\nexcluded-new.txt\n").unwrap();
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "t2".into(),
                text: "turn2 edit".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
    assert!(repo.join("sub/turn2.txt").is_file());
    assert!(repo.join("excluded-new.txt").is_file());

    // Revert Turn 2
    let r1 = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(r1.restored_text.as_deref(), Some("turn2 edit"));
    assert_eq!(r1.reverted_turns_remaining, 1);
    assert_eq!(r1.messages.len(), 2);
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v1\n");
    assert!(!repo.join("sub/turn2.txt").exists());
    assert!(!repo.join("sub").exists(), "empty parent dir should be pruned");
    assert!(
        repo.join("excluded-new.txt").is_file(),
        "file excluded via .git/info/exclude must not be reverted/deleted"
    );
    assert!(repo.join("local-only.txt").is_file());
    assert_eq!(
        fs::metadata(repo.join("keep.txt")).unwrap().modified().unwrap(),
        keep_mtime_before,
        "untouched file mtime must not change"
    );

    // Revert Turn 1
    let r2 = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(r2.restored_text.as_deref(), Some("turn1 edit"));
    assert_eq!(r2.reverted_turns_remaining, 2);
    assert!(r2.messages.is_empty());
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v0\n");
    assert!(!repo.join("turn1.txt").exists());

    // Redo Turn 1 -> restores turn 1 files and leaves turn 2 prompt staged
    let d1 = ctx.redo_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(d1.reverted_turns_remaining, 1);
    assert_eq!(d1.restored_text.as_deref(), Some("turn2 edit"));
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v1\n");
    assert!(repo.join("turn1.txt").is_file());
    assert!(!repo.join("sub/turn2.txt").exists());

    // Redo Turn 2 -> restores original ACP session parity without branching
    let d2 = ctx.redo_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(d2.reverted_turns_remaining, 0);
    assert_eq!(d2.restored_text.as_deref(), Some(""));
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
    assert!(repo.join("sub/turn2.txt").is_file());
    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some(orig_acp_id.as_str())
    );

    // Revert Turn 2 again and send a brand-new prompt -> branches ACP session with surviving context
    let _ = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "t3".into(),
                text: "branched followup".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    let new_acp_id = ctx
        .meta_store
        .read()
        .sessions[&sess.id]
        .acp_session_id
        .clone()
        .unwrap();
    assert_ne!(new_acp_id, orig_acp_id, "branching must open a fresh ACP session");
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].reverted_turn_count, 0);
    let log = fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("context://conversation-so-far") && log.contains("turn1 edit"),
        "expected surviving context seeded into branched prompt, got: {log}"
    );
    assert!(
        ctx.redo_turn_op(sess.id.0.clone()).await.is_err(),
        "redo stack must be cleared once a new prompt branches"
    );

    // Respawn worker after branching -> Turn 4 must reload new_acp_id (1 replayed user turn, not 2).
    ctx.acp_manager().close_session(sess.id.as_str()).await;
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "t4".into(),
                text: "post-branch reload".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some(new_acp_id.as_str()),
        "branched session must keep same acp_session_id across worker respawn"
    );

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn revert_turn_mid_turn_cancels_active_and_handles_non_git() {
    let paths = temp_paths("revert-mid-nongit");
    let plain_dir = paths.state_dir.join("plain");
    fs::create_dir_all(&plain_dir).unwrap();
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-hang.py",
        r#"#!/usr/bin/env python3
import json, sys, threading
cancel_ev = threading.Event()
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}) + "\n")
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-hang"}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][0]["text"]
        if "hang" in txt:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-hang","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial..."}}}}) + "\n")
            def finish(tid):
                cancel_ev.wait(timeout=3.0)
                sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":tid,"result":{"stopReason":"cancelled"}}) + "\n")
                sys.stdout.flush()
            threading.Thread(target=finish, args=(mid,), daemon=True).start()
        else:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-hang","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ok"}}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
    elif meth == "session/cancel":
        cancel_ev.set()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    sys.stdout.flush()
"#,
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: plain_dir.display().to_string(),
                title: Some("Non-Git".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // Start hanging turn and revert mid-flight
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "h1".into(),
                text: "hang forever".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let rev = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(rev.restored_text.as_deref(), Some("hang forever"));
    assert_eq!(rev.files_restored, 0);
    assert!(rev.messages.is_empty());
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].phase, SessionPhase::Idle);

    // Redo restores even in non-git dir
    let redo = ctx.redo_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(redo.files_restored, 0);
    assert_eq!(redo.messages.len(), 2);
    assert_eq!(redo.reverted_turns_remaining, 0);

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn sync_margin_updates_detail_summary_mid_turn_and_post_turn_settle() {
    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME set"));
    let cid = format!(
        "test-hub-margin-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let brain = home.join(".gemini/antigravity/brain").join(&cid);
    let margin_dir = brain.join(".system_generated/margin");
    fs::create_dir_all(&margin_dir).unwrap();
    let _brain_guard = DirCleanup(brain.clone());

    let paths = temp_paths("margin_live_sync");
    let plain_dir = paths.state_dir.join("repo");
    fs::create_dir_all(&plain_dir).unwrap();
    let script = write_exec_script(
        &paths.state_dir,
        "margin_acp.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys, pathlib
cid = {cid:?}
mdir = pathlib.Path.home() / ".gemini/antigravity/brain" / cid / ".system_generated/margin"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}) + "\n")
    elif meth == "session/new":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":cid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        (mdir / "intent.json").write_text(json.dumps({{"userStep":1,"wants":"mid-turn goal","take":{{"stance":"fine","label":"ok"}}}}))
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cid,"update":{{"sessionUpdate":"tool_call","toolCallId":"tc-1","title":"edit_file foo.rs","kind":"edit","status":"completed"}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: plain_dir.display().to_string(),
                title: Some("Live Margin".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // 1. get_session_detail_op syncs summary.margin_preview directly from disk.
    fs::write(
        margin_dir.join("intent.json"),
        r#"{"userStep":1,"wants":"initial goal","take":{"stance":"fine","label":"clear"}}"#,
    )
    .unwrap();
    {
        let mut meta = ctx.meta_store.write();
        meta.bind_acp_session_id(&sess.id, Some(cid.clone()));
    }
    let (det, _) = ctx
        .get_session_detail_op(sess.id.as_str(), None, None)
        .await
        .unwrap();
    assert_eq!(det.summary.margin_preview.goal.as_deref(), Some("initial goal"));
    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id]
            .margin_preview
            .goal
            .as_deref(),
        Some("initial goal")
    );

    // 2. Active turn ToolCallUpsert syncs updated intent.json mid-turn, and delayed outcome.json settles post-turn.
    let mut rx = ctx.meta_store.read().tx.subscribe();
    let _ = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "m1".into(),
                text: "run task".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();

    let mut saw_mid_goal = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
            && let HubPayload::SessionUpsert { session } = env.payload
            && session.id == sess.id
        {
            if session.margin_preview.goal.as_deref() == Some("mid-turn goal") {
                saw_mid_goal = true;
            }
            if saw_mid_goal && session.phase == SessionPhase::Idle {
                break;
            }
        }
    }
    assert!(saw_mid_goal, "expected mid-turn/completed SessionUpsert with updated margin goal");

    // Simulate detached Stop-hook outcome-worker writing outcome.json ~80ms after TurnCompleted.
    tokio::time::sleep(Duration::from_millis(80)).await;
    fs::write(
        margin_dir.join("outcome.json"),
        r#"{"userStep":1,"running":false,"kind":"clear","label":"settled ok","summary":"done"}"#,
    )
    .unwrap();

    let mut saw_settled_outcome = false;
    let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < settle_deadline {
        if ctx.meta_store.read().sessions[&sess.id]
            .margin_preview
            .outcome_label
            .as_deref()
            == Some("settled ok")
        {
            saw_settled_outcome = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_settled_outcome,
        "expected delayed post-turn outcome.json to settle into meta_store margin_preview"
    );

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn atomic_create_and_send_skips_empty_upsert_and_persists_effort_and_mode() {
    let paths = temp_paths("atomic-create-ok");
    let work_dir = paths.runtime_dir.parent().unwrap().join("proj");
    fs::create_dir_all(&work_dir).unwrap();

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let mut rx = ctx.meta_store.read().tx.subscribe();

    let created = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: work_dir.display().to_string(),
                desired_effort: Some(EffortLevel::High),
                mode: Some(PermissionMode::Plan),
                initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                    client_msg_id: "atomic-1".into(),
                    text: "ship lazy drafts".into(),
                    delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                }),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    assert!(created.touched);
    assert!(created.message_count >= 1);
    assert_eq!(created.title, "ship lazy drafts");
    assert_eq!(created.desired_effort, EffortLevel::High);
    assert_eq!(created.mode, PermissionMode::Plan);

    let mut saw_real_upsert = false;
    let mut saw_msg_before_upsert = false;
    while let Ok(env) = rx.try_recv() {
        match env.payload {
            HubPayload::SessionUpsert { session } => {
                assert_ne!(
                    session.title, "(empty session)",
                    "must never emit intermediate (empty session) upsert"
                );
                if session.id == created.id {
                    saw_real_upsert = true;
                }
            }
            HubPayload::MessageAppended { session_id, .. }
                if session_id == created.id.0 && !saw_real_upsert =>
            {
                saw_msg_before_upsert = true;
            }
            _ => {}
        }
    }
    assert!(saw_real_upsert, "expected real SessionUpsert for created session");
    assert!(
        !saw_msg_before_upsert,
        "SessionUpsert must precede MessageAppended for atomic create-and-send"
    );

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn atomic_create_and_send_clamps_non_reasoning_orchestrator_effort_to_medium() {
    let paths = temp_paths("atomic-orch-effort");
    let work_dir = paths.runtime_dir.parent().unwrap().join("proj");
    fs::create_dir_all(&work_dir).unwrap();

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    {
        let mut meta = ctx.meta_store.write();
        meta.models.push(ModelEntry {
            id: "gemini-pro-orchestrator-neon".into(),
            name: "Orchestrator (Neon)".into(),
            family: "Gemini".into(),
            supported_efforts: Vec::new(),
            quota_group_key: None,
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        });
    }

    let created = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: work_dir.display().to_string(),
                model_id: Some("antigravity/gemini-pro-orchestrator-neon".into()),
                desired_effort: Some(EffortLevel::High),
                initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                    client_msg_id: "orch-1".into(),
                    text: "plan work".into(),
                    delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                }),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    assert_eq!(created.desired_effort, EffortLevel::Medium);
    assert_eq!(created.effective_effort, EffortLevel::Medium);

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn atomic_create_and_send_prevalidates_before_worktree_or_session_creation() {
    let paths = temp_paths("atomic-preval");
    let repo = paths.runtime_dir.parent().unwrap().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "t@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    {
        let mut meta = ctx.meta_store.write();
        meta.models.push(ModelEntry {
            id: "ext-model".into(),
            name: "Ext Model".into(),
            family: "External".into(),
            supported_efforts: Vec::new(),
            quota_group_key: None,
            leaving_soon: false,
            provider: ProviderKind::External,
            provider_slug: Some("opencode-free".into()),
            provider_source: ProviderSourceKind::ModelsJson,
            default_effort: None,
        });
    }

    let make_att = |i: usize| agy_protocol::session::AttachmentPayload {
        mime_type: "image/png".into(),
        filename: format!("a{i}.png"),
        base64_data: "AAAA".into(),
    };

    let cases = [
        // Empty prompt
        agy_protocol::wire::CreateSessionRequest {
            cwd: repo.display().to_string(),
            auto_worktree_slug: Some("wt-bad".into()),
            initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                client_msg_id: "e1".into(),
                text: "   ".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        // Too many attachments
        agy_protocol::wire::CreateSessionRequest {
            cwd: repo.display().to_string(),
            auto_worktree_slug: Some("wt-bad".into()),
            initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                client_msg_id: "e2".into(),
                text: "hi".into(),
                attachments: (0..5).map(make_att).collect(),
                ..Default::default()
            }),
            ..Default::default()
        },
        // parent_id + initial_prompt
        agy_protocol::wire::CreateSessionRequest {
            cwd: repo.display().to_string(),
            parent_id: Some("sess-parent".into()),
            auto_worktree_slug: Some("wt-bad".into()),
            initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                client_msg_id: "e3".into(),
                text: "hi".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        // External provider
        agy_protocol::wire::CreateSessionRequest {
            cwd: repo.display().to_string(),
            model_id: Some("opencode-free/ext-model".into()),
            auto_worktree_slug: Some("wt-bad".into()),
            initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                client_msg_id: "e4".into(),
                text: "hi".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    ];

    for req in cases {
        let err = ctx.create_session_op(req, true).await.unwrap_err();
        let status = match err {
            crate::coordinator::CoordinatorErr::Json(s, _)
            | crate::coordinator::CoordinatorErr::Empty(s) => s,
        };
        assert_eq!(status, http::StatusCode::BAD_REQUEST);
    }

    assert!(ctx.meta_store.read().sessions.is_empty());
    assert!(!repo.join(".worktrees/wt-bad").exists());

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn atomic_create_and_send_rolls_back_session_transcript_and_worktree_on_send_error() {
    let paths = temp_paths("atomic-rollback");
    let repo = paths.runtime_dir.parent().unwrap().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "t@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let mut rx = ctx.meta_store.read().tx.subscribe();
    {
        let mut meta = ctx.meta_store.write();
        meta.models.push(ModelEntry {
            id: "quota-zero-model".into(),
            name: "Zero Model".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Medium],
            quota_group_key: Some("zero-grp".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: Some(EffortLevel::Medium),
        });
        meta.quota.groups.push(agy_protocol::session::QuotaGroup {
            key: "zero-grp".into(),
            name: "Zero Group".into(),
            short_name: "Zero".into(),
            buckets: vec![agy_protocol::session::QuotaBucket {
                id: "b1".into(),
                window: "5h".into(),
                remaining_pct: 0,
                reset_at_ms: None,
                disabled: false,
            }],
        });
    }

    let err = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo.display().to_string(),
                model_id: Some("antigravity/quota-zero-model".into()),
                auto_worktree_slug: Some("wt-rollback".into()),
                initial_prompt: Some(agy_protocol::wire::SendPromptRequest {
                    client_msg_id: "rb-1".into(),
                    text: "should roll back".into(),
                    delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                    attachments: Vec::new(),
                }),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap_err();
    match err {
        crate::coordinator::CoordinatorErr::Json(status, body) => {
            assert_eq!(status, http::StatusCode::CONFLICT);
            assert!(body.to_string().contains("quota_exhausted"));
        }
        crate::coordinator::CoordinatorErr::Empty(status) => {
            panic!("expected quota_exhausted json error, got empty {status}");
        }
    }

    assert!(ctx.meta_store.read().sessions.is_empty());
    let transcripts_dir = paths.state_dir.join("transcripts");
    if transcripts_dir.is_dir() {
        assert_eq!(fs::read_dir(&transcripts_dir).unwrap().count(), 0);
    }
    assert!(!repo.join(".worktrees/wt-rollback").exists());
    let branch_check = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["branch", "--list", "wt-rollback"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&branch_check.stdout).trim().is_empty());

    while let Ok(env) = rx.try_recv() {
        assert!(
            !matches!(env.payload, HubPayload::SessionUpsert { .. }),
            "rolled-back session must never emit SessionUpsert"
        );
        assert!(
            !matches!(env.payload, HubPayload::Toast { .. }),
            "pre-checked quota failure must never emit dangling Toast"
        );
    }

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn compaction_floor_is_irreversible_persists_and_ignores_failed_compact() {
    let paths = temp_paths("compact-floor");
    let script = paths.state_dir.join("mock-compact-floor.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}) + "\n")
    elif meth == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-cf-1"}}) + "\n")
    elif meth == "session/load":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":msg["params"]["sessionId"]}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][-1].get("text", "")
        if "FAIL_NOW" in txt:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"error":{"code":-32000,"message":"compact failed"}}) + "\n")
        else:
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":f"ok:{txt}"}}}}) + "\n")
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
    sys.stdout.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.to_string_lossy().to_string(),
                title: Some("Compact Floor".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // Turn 1
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "c1".into(),
            text: "turn one".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    // Failed manual /compact must NOT advance compacted_through_msg_id and must NOT block reverting Turn 1.
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "c-fail".into(),
            text: "/compact FAIL_NOW".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    let (det_after_fail, _) = ctx.get_session_detail_op(&sess.id.0, None, None).await.unwrap();
    assert_eq!(det_after_fail.compacted_through_msg_id, None);
    let rev_turn1 = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    assert_eq!(rev_turn1.restored_text.as_deref(), Some("turn one"));
    assert!(rev_turn1.messages.is_empty());
    assert_eq!(rev_turn1.reverted_prompts.len(), 1);
    assert_eq!(rev_turn1.reverted_prompts[0].text, "turn one");

    // Separate clean session for successful manual /compact -> Turn 2 -> revert Turn 2 -> block Turn 1 -> redo Turn 2.
    let sess2 = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.to_string_lossy().to_string(),
                title: Some("Compact Floor 2".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    for (cid, text) in [
        ("p1", "first before compact"),
        ("p-cmp", "/compact keep architecture"),
        ("p2", "second after compact"),
    ] {
        ctx.send_prompt_op(
            sess2.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: cid.into(),
                text: text.into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
        wait_session_idle(&ctx, &sess2.id, Duration::from_secs(5)).await;
    }

    let (det_before_rev, _) = ctx
        .get_session_detail_op(&sess2.id.0, None, None)
        .await
        .unwrap();
    let floor_id = det_before_rev
        .compacted_through_msg_id
        .clone()
        .expect("successful manual /compact must seal compacted_through_msg_id");
    assert_eq!(det_before_rev.summary.compacted_through_msg_id.as_deref(), Some(floor_id.as_str()));

    // Revert Turn 2 succeeds and populates reverted_prompts.
    let rev2 = ctx.revert_turn_op(sess2.id.0.clone()).await.unwrap();
    assert_eq!(rev2.restored_text.as_deref(), Some("second after compact"));
    assert_eq!(rev2.reverted_prompts.len(), 1);
    assert_eq!(rev2.reverted_prompts[0].text, "second after compact");
    assert_eq!(rev2.compacted_through_msg_id.as_deref(), Some(floor_id.as_str()));

    // Reverting past compaction floor fails with 409 Conflict and leaves Turn 1 + /compact intact.
    let rev_cmp_err = ctx.revert_turn_op(sess2.id.0.clone()).await.unwrap_err();
    match rev_cmp_err {
        crate::coordinator::CoordinatorErr::Json(status, body) => {
            assert_eq!(status, http::StatusCode::CONFLICT);
            assert!(
                body.to_string().contains("Cannot revert compacted turns"),
                "unexpected error body: {body}"
            );
        }
        other => panic!("expected 409 json error, got {other:?}"),
    }

    // Redo restores Turn 2 cleanly even with compaction floor sealed.
    let redo2 = ctx.redo_turn_op(sess2.id.0.clone()).await.unwrap();
    assert_eq!(redo2.reverted_prompts.len(), 0);
    assert_eq!(redo2.compacted_through_msg_id.as_deref(), Some(floor_id.as_str()));

    // A trailing failed /compact after a sealed /compact still refuses revert without mutating Turn 1 or /compact OK.
    ctx.send_prompt_op(
        sess2.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "p2-fail".into(),
            text: "/compact FAIL_NOW".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess2.id, Duration::from_secs(5)).await;
    let _ = ctx.revert_turn_op(sess2.id.0.clone()).await.unwrap();
    let (det_before_block, _) = ctx.get_session_detail_op(&sess2.id.0, None, None).await.unwrap();
    let blocked_after_dead_cmp = ctx.revert_turn_op(sess2.id.0.clone()).await.unwrap_err();
    match blocked_after_dead_cmp {
        crate::coordinator::CoordinatorErr::Json(status, body) => {
            assert_eq!(status, http::StatusCode::CONFLICT);
            assert!(body.to_string().contains("Cannot revert compacted turns"));
        }
        other => panic!("expected 409 json error, got {other:?}"),
    }
    let (det_after_block, _) = ctx.get_session_detail_op(&sess2.id.0, None, None).await.unwrap();
    assert_eq!(det_after_block.messages, det_before_block.messages);
    assert_eq!(det_after_block.compacted_through_msg_id.as_deref(), Some(floor_id.as_str()));

    // Reloading TranscriptStore from disk preserves compacted_through_msg_id even when checkpoints/reverted_turns are empty.
    let fresh_store = crate::store::transcript_store::TranscriptStore::new(paths.state_dir.clone());
    let reloaded = fresh_store.get_or_load(&sess2.id).await.unwrap();
    let reloaded_guard = reloaded.lock().await;
    assert_eq!(reloaded_guard.compacted_through_msg_id.as_deref(), Some(floor_id.as_str()));
    drop(reloaded_guard);

    // Persisting only compacted_through_msg_id must NOT delete .turns.json.
    let sess3 = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.to_string_lossy().to_string(),
                title: Some("Floor Persistence".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    ctx.send_prompt_op(
        sess3.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "q1".into(),
            text: "surviving pre-compact".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess3.id, Duration::from_secs(5)).await;
    {
        let t_arc = ctx.transcript_store.get_or_load(&sess3.id).await.unwrap();
        let mut t = t_arc.lock().await;
        t.checkpoints.clear();
        t.reverted_turns.clear();
        t.needs_backend_branch = false;
        t.acp_expected_user_turns = None;
        t.compacted_through_msg_id = Some("floor-only".into());
        ctx.transcript_store
            .save_turn_state_async(&sess3.id, t.to_persisted_turn_state())
            .await
            .unwrap();
    }
    let fresh_store2 = crate::store::transcript_store::TranscriptStore::new(paths.state_dir.clone());
    let reloaded3 = fresh_store2.get_or_load(&sess3.id).await.unwrap();
    assert_eq!(
        reloaded3.lock().await.compacted_through_msg_id.as_deref(),
        Some("floor-only")
    );

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn reverted_prompts_ordered_newest_first_across_revert_redo_and_branch() {
    let paths = temp_paths("rev-prompts-order");
    let script = paths.state_dir.join("mock-rev-order.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
n = 0
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}) + "\n")
    elif meth == "session/new":
        n += 1
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":f"acp-ro-{n}"}}) + "\n")
    elif meth == "session/load":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":msg["params"]["sessionId"]}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
    elif meth == "session/prompt":
        txt = msg["params"]["prompt"][-1].get("text", "")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":f"reply:{txt}"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
        break
    sys.stdout.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.to_string_lossy().to_string(),
                title: Some("Revert Order".into()),
                auto_worktree_slug: None,
                parent_id: None,
                model_id: None,
                organizer_triage: false,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    for (cid, text) in [("r1", "turn 1"), ("r2", "turn 2"), ("r3", "turn 3")] {
        ctx.send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: cid.into(),
                text: text.into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
        wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    }

    let mut rx = ctx.meta_store.read().tx.subscribe();
    let _ = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    let rev2 = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    let rev_texts: Vec<&str> = rev2.reverted_prompts.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(rev_texts, vec!["turn 3", "turn 2"]);

    let (det, _) = ctx.get_session_detail_op(&sess.id.0, None, None).await.unwrap();
    let det_texts: Vec<&str> = det.reverted_prompts.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(det_texts, vec!["turn 3", "turn 2"]);

    // Verify SSE TranscriptReplaced carries the same newest-first reverted_prompts.
    let mut saw_sse_order = false;
    while let Ok(env) = rx.try_recv() {
        if let HubPayload::TranscriptReplaced {
            session_id,
            reverted_prompts,
            ..
        } = env.payload
            && session_id == sess.id.0
        {
            let sse_texts: Vec<&str> = reverted_prompts.iter().map(|r| r.text.as_str()).collect();
            if sse_texts == vec!["turn 3", "turn 2"] {
                saw_sse_order = true;
            }
        }
    }
    assert!(saw_sse_order, "expected SSE TranscriptReplaced with [turn 3, turn 2]");

    // Redo restores turn 2, leaving only [turn 3].
    let redo = ctx.redo_turn_op(sess.id.0.clone()).await.unwrap();
    let redo_texts: Vec<&str> = redo.reverted_prompts.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(redo_texts, vec!["turn 3"]);

    // Sending a new branching prompt clears reverted_prompts.
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "r-branch".into(),
            text: "branched turn".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    let (det_after_branch, _) = ctx.get_session_detail_op(&sess.id.0, None, None).await.unwrap();
    assert!(det_after_branch.reverted_prompts.is_empty());

    // Manual /compact while reverted turns are pending fails with 409 Conflict (prevents compacting discarded turns).
    let _ = ctx.revert_turn_op(sess.id.0.clone()).await.unwrap();
    let cmp_branch_err = ctx
        .send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: "r-cmp-blocked".into(),
                text: "/compact".into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap_err();
    match cmp_branch_err {
        crate::coordinator::CoordinatorErr::Json(status, body) => {
            assert_eq!(status, http::StatusCode::CONFLICT);
            assert!(body.to_string().contains("/redo"));
        }
        other => panic!("expected 409 conflict on /compact while branching, got {other:?}"),
    }

    // Legacy fallback: [u1, a1, /compact FAIL, u2, a2] must NOT seal /compact FAIL via u2's reply.
    let legacy = crate::store::transcript_store::SessionTranscript::from_messages(
        SessionId::from("legacy-test"),
        vec![
            ChatMessage {
                id: "u1".into(),
                role: MessageRole::User,
                text: "one".into(),
                thought: None,
                created_at_ms: 1,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                text: "ok1".into(),
                thought: None,
                created_at_ms: 2,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "uc".into(),
                role: MessageRole::User,
                text: "/compact".into(),
                thought: None,
                created_at_ms: 3,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "ac".into(),
                role: MessageRole::Assistant,
                text: "ACP worker error: boom".into(),
                thought: None,
                created_at_ms: 4,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "u2".into(),
                role: MessageRole::User,
                text: "two".into(),
                thought: None,
                created_at_ms: 5,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
            ChatMessage {
                id: "a2".into(),
                role: MessageRole::Assistant,
                text: "ok2".into(),
                thought: None,
                created_at_ms: 6,
                tool_calls: Vec::new(),
                is_recovered: false,
                telemetry: None,
            },
        ],
    );
    assert_eq!(legacy.effective_compacted_through_msg_id(), None);

    let mut legacy_cancel = legacy.clone();
    legacy_cancel.replace_messages(vec![
        ChatMessage {
            id: "uc".into(),
            role: MessageRole::User,
            text: "/compact".into(),
            thought: None,
            created_at_ms: 3,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "ac".into(),
            role: MessageRole::Assistant,
            text: "partial\n[compact cancelled]".into(),
            thought: None,
            created_at_ms: 4,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
    ]);
    assert_eq!(legacy_cancel.effective_compacted_through_msg_id(), None);

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn poteto_mode_create_and_patch_locked_persists_pstack_config() {
    let paths = temp_paths("poteto_mode_hub");
    let base = paths.runtime_dir.parent().unwrap().to_path_buf();
    let cfg_home = base.join("pstack-cfg");
    fs::create_dir_all(&cfg_home).unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.pstack_home = Some(cfg_home.clone());

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: base.display().to_string(),
                title: Some("Poteto Test".into()),
                poteto_mode: true,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    assert!(sess.poteto_mode);

    let cid = "cid-poteto-hub-1".to_string();
    {
        let mut meta = ctx.meta_store.write();
        meta.bind_acp_session_id(&sess.id, Some(cid.clone()));
    }

    // Legacy locked field is ignored and toggling poteto_mode succeeds.
    let unlocked = ctx
        .patch_model_op(
            sess.id.0.clone(),
            agy_protocol::wire::PatchSessionModelRequest {
                locked: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(unlocked.model_locked_by.is_none());

    let off = ctx
        .patch_model_op(
            sess.id.0.clone(),
            agy_protocol::wire::PatchSessionModelRequest {
                poteto_mode: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!off.poteto_mode);

    let cfg_raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(cfg_home.join("config.json")).unwrap()).unwrap();
    assert_eq!(cfg_raw["sessions"][&cid]["enabled"], false);

    let on = ctx
        .patch_model_op(
            sess.id.0.clone(),
            agy_protocol::wire::PatchSessionModelRequest {
                poteto_mode: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(on.poteto_mode);
    let cfg_on: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(cfg_home.join("config.json")).unwrap()).unwrap();
    assert_eq!(cfg_on["sessions"][&cid]["enabled"], true);

    // Global enabled=true must NOT flip an unset sibling session B to poteto_mode=true on disk sync.
    let mut global_on = cfg_on.clone();
    global_on["enabled"] = serde_json::Value::Bool(true);
    fs::write(
        cfg_home.join("config.json"),
        serde_json::to_string_pretty(&global_on).unwrap(),
    )
    .unwrap();
    let sess_b = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: base.display().to_string(),
                title: Some("Sibling B".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    {
        let mut meta = ctx.meta_store.write();
        meta.bind_acp_session_id(&sess_b.id, Some("cid-poteto-hub-2".into()));
    }
    let _ = ctx.sync_session_margin_from_disk(&sess_b.id, true);
    assert!(!ctx.meta_store.read().sessions[&sess_b.id].poteto_mode);

    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(&base);
}

fn write_mock_quota_agy_script(
    script_path: &Path,
    quota_state_path: &Path,
    prompts_log_path: &Path,
    started_flag: &Path,
    release_flag: &Path,
) {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys, time

QUOTA_FILE = pathlib.Path({quota_file:?})
PROMPTS_LOG = pathlib.Path({prompts_log:?})
STARTED_FLAG = pathlib.Path({started_flag:?})
RELEASE_FLAG = pathlib.Path({release_flag:?})

if sys.argv[1:] == ["usage", "--json"]:
    st = json.loads(QUOTA_FILE.read_text())
    print(json.dumps({{
        "status": "SUCCESS",
        "command": {{"data": {{"groups": [{{
            "name": "Gemini Models",
            "buckets": [{{
                "id": "gemini-5h",
                "window": "5h",
                "remaining_fraction": st["remaining_fraction"],
                "reset_time": str(st["reset_time"]),
            }}]
        }}]}}}}
    }}), flush=True)
    sys.exit(0)

for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":True}}}}}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"acp-quota-1"}}}}), flush=True)
    elif meth == "session/load":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":m["params"]["sessionId"]}}}}), flush=True)
    elif meth == "session/prompt":
        txt = " ".join(p.get("text", "") for p in m["params"].get("prompt", []) if isinstance(p, dict))
        with PROMPTS_LOG.open("a") as f:
            f.write(txt.replace("\n", " ") + "\n")
        if "Continue from where execution stopped" in txt:
            print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"resumed ok"}}}}}}}}), flush=True)
            print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
        elif "do big task" in txt:
            STARTED_FLAG.write_text("1")
            for _ in range(100):
                if RELEASE_FLAG.exists():
                    break
                time.sleep(0.02)
            print(json.dumps({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32001,"message":"RESOURCE_EXHAUSTED: quota exceeded"}}}}), flush=True)
        else:
            print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"queued ok"}}}}}}}}), flush=True)
            print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}), flush=True)
"#,
        quota_file = quota_state_path.to_string_lossy(),
        prompts_log = prompts_log_path.to_string_lossy(),
        started_flag = started_flag.to_string_lossy(),
        release_flag = release_flag.to_string_lossy(),
    );
    fs::write(script_path, body).unwrap();
    fs::set_permissions(script_path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn quota_exhausted_mid_turn_parks_preserves_queue_and_auto_resumes() {
    let paths = temp_paths("quota-auto-resume");
    let quota_file = paths.state_dir.join("quota_state.json");
    let prompts_log = paths.state_dir.join("prompts.log");
    let started_flag = paths.state_dir.join("started.flag");
    let release_flag = paths.state_dir.join("release.flag");
    let script = paths.state_dir.join("mock_quota_agy.py");
    write_mock_quota_agy_script(&script, &quota_file, &prompts_log, &started_flag, &release_flag);

    let reset_ms = now_ms() + 180;
    fs::write(
        &quota_file,
        serde_json::json!({ "remaining_fraction": 0.0, "reset_time": reset_ms }).to_string(),
    )
    .unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(500),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    ctx.quota_resume_buffer_ms = 40;
    ctx.quota_stale_backoff_ms = [40, 40, 40, 40, 40];
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (_, b1) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&b1).unwrap();
    let (_, bw) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "Waiter" }).to_string()),
        &[],
    )
    .await;
    let waiter: SessionSummaryLite = serde_json::from_str(&bw).unwrap();
    let patch_body = serde_json::to_string(&agy_protocol::wire::PatchTriageRequest {
        expected_triage_rev: waiter.triage.rev,
        parked: None,
        cluster: None,
        waiting_on: Some(std::collections::BTreeSet::from([sess.id.clone()])),
        heavy_next: None,
        disposition: None,
    })
    .unwrap();
    let (wc, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/triage", waiter.id),
        Some(&patch_body),
        &[],
    )
    .await;
    assert_eq!(wc, 200);

    let (p1, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"do big task"}"#),
        &[],
    )
    .await;
    assert_eq!(p1, 202);

    for _ in 0..100 {
        if started_flag.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started_flag.exists(), "first prompt never reached mock agy");

    let (p2, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"follow up step"}"#),
        &[],
    )
    .await;
    assert_eq!(p2, 202);
    fs::write(&release_flag, "1").unwrap();

    for _ in 0..100 {
        let has_wait = ctx.meta_store.read().sessions[&sess.id].quota_wait.is_some();
        if has_wait {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let meta = ctx.meta_store.read();
        let entry = &meta.sessions[&sess.id];
        assert_eq!(entry.phase, SessionPhase::Idle);
        assert!(entry.quota_wait.is_some());
        assert_eq!(entry.queued_prompts.len(), 1);
        assert!(
            !matches!(
                meta.sessions[&waiter.id].triage.alert,
                Some(agy_protocol::triage::TriageAlert::BlockerFailed { .. })
            ),
            "dependent session must not be failed while parked on quota"
        );
    }
    assert!(!ctx.is_idle().await, "quota_wait must prevent idle shutdown");

    fs::write(
        &quota_file,
        serde_json::json!({ "remaining_fraction": 0.85, "reset_time": now_ms() + 3_600_000 }).to_string(),
    )
    .unwrap();

    for _ in 0..150 {
        let done = {
            let meta = ctx.meta_store.read();
            let entry = &meta.sessions[&sess.id];
            entry.quota_wait.is_none()
                && entry.phase == SessionPhase::Idle
                && entry.queued_prompts.is_empty()
                && matches!(
                    meta.sessions[&waiter.id].triage.alert,
                    Some(agy_protocol::triage::TriageAlert::UnblockedBy { ref session_id })
                        if session_id == &sess.id
                )
        };
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let (entry_phase, wait_none, q_empty, waiter_alert) = {
        let meta = ctx.meta_store.read();
        let e = &meta.sessions[&sess.id];
        (
            e.phase,
            e.quota_wait.is_none(),
            e.queued_prompts.is_empty(),
            meta.sessions[&waiter.id].triage.alert.clone(),
        )
    };
    assert_eq!(
        entry_phase,
        SessionPhase::Idle,
        "toasts={:?}, logged={:?}",
        ctx.meta_store.read().toast_engine.inbox(),
        fs::read_to_string(&prompts_log).unwrap_or_default()
    );
    assert!(wait_none);
    assert!(q_empty);
    assert_eq!(
        waiter_alert,
        Some(agy_protocol::triage::TriageAlert::UnblockedBy {
            session_id: sess.id.clone()
        })
    );
    let logged = fs::read_to_string(&prompts_log).unwrap();
    assert!(logged.contains("Continue from where execution stopped"));
    assert!(logged.contains("follow up step"));
    let msgs = ctx
        .transcript_store
        .get_or_load(&sess.id)
        .await
        .unwrap()
        .lock()
        .await
        .snapshot_messages();
    assert!(msgs.iter().any(|m| m.text.contains("resumed ok")));
    assert!(msgs.iter().any(|m| m.text.contains("queued ok")));
    assert!(ctx.is_idle().await);

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn quota_wait_cancel_workspace_drift_and_boot_recovery() {
    let paths = temp_paths("quota-edge-cases");
    let quota_file = paths.state_dir.join("quota_state.json");
    let prompts_log = paths.state_dir.join("prompts.log");
    let started_flag = paths.state_dir.join("started.flag");
    let release_flag = paths.state_dir.join("release.flag");
    let script = paths.state_dir.join("mock_quota_agy.py");
    write_mock_quota_agy_script(&script, &quota_file, &prompts_log, &started_flag, &release_flag);
    fs::write(&release_flag, "1").unwrap();

    // Init a real git repo for workspace drift detection.
    let repo_dir = paths.state_dir.join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::write(repo_dir.join("a.txt"), "initial\n").unwrap();
    for args in [
        &["init"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "a.txt"][..],
        &["commit", "-m", "init"][..],
    ] {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    }

    fs::write(
        &quota_file,
        serde_json::json!({ "remaining_fraction": 0.0, "reset_time": now_ms() + 60_000 }).to_string(),
    )
    .unwrap();

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(500),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script.clone());
    ctx.quota_resume_buffer_ms = 40;
    ctx.quota_stale_backoff_ms = [40, 40, 40, 40, 40];

    // Sub-check A: cancel_turn_op clears armed quota_wait and sets Aborted.
    let s_cancel = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("CancelWait".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let cancel_wait = crate::store::meta_store::PersistedQuotaWait {
        resume_at_ms: now_ms() + 60_000,
        quota_group_key: "gemini".into(),
        parked_tree_oid: None,
        retry_count: 0,
        was_compact: false,
        last_user_prompt: Some("work".into()),
    };
    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&s_cancel.id).unwrap().quota_wait = Some(cancel_wait.clone());
    }
    ctx.arm_quota_resume_timer_if_current(s_cancel.id.clone(), cancel_wait);
    assert!(!ctx.is_idle().await);
    let cancelled = ctx.cancel_turn_op(s_cancel.id.0.clone()).unwrap();
    assert_eq!(cancelled.phase, SessionPhase::Aborted);
    assert_eq!(cancelled.quota_resume_at_ms, None);
    assert!(ctx.is_idle().await);

    // Sub-check B: external file edit while parked pauses auto-resume on wake.
    let s_drift = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("DriftWait".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let _ = ctx
        .send_prompt_op(
            s_drift.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                text: "do big task".into(),
                attachments: Vec::new(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                client_msg_id: String::new(),
            },
        )
        .await
        .unwrap();
    for _ in 0..100 {
        if ctx.meta_store.read().sessions[&s_drift.id].quota_wait.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        ctx.meta_store.read().sessions[&s_drift.id]
            .quota_wait
            .as_ref()
            .and_then(|w| w.parked_tree_oid.as_deref())
            .is_some(),
        "expected parked git tree oid to be captured"
    );
    fs::write(repo_dir.join("a.txt"), "edited externally\n").unwrap();
    fs::write(
        &quota_file,
        serde_json::json!({ "remaining_fraction": 0.85, "reset_time": now_ms() + 3_600_000 }).to_string(),
    )
    .unwrap();
    assert!(ctx.refresh_quota_from_cli().await);

    for _ in 0..100 {
        if ctx.meta_store.read().sessions[&s_drift.id].quota_wait.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ctx.meta_store.read().sessions[&s_drift.id].phase, SessionPhase::Idle);
    assert!(ctx.meta_store.read().sessions[&s_drift.id].quota_wait.is_none());
    let drift_toast = ctx
        .meta_store
        .read()
        .toast_engine
        .inbox()
        .iter()
        .any(|t| t.title.contains("Quota restored — auto-resume paused"));
    assert!(drift_toast);
    let logged_after_drift = fs::read_to_string(&prompts_log).unwrap();
    assert!(!logged_after_drift.contains("Continue from where execution stopped"));

    // Sub-check C: boot recovery re-arms persisted quota_wait and resumes.
    let s_rec = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("BootRec".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let rec_persisted = {
        let mut meta = ctx.meta_store.write();
        let e = meta.sessions.get_mut(&s_rec.id).unwrap();
        e.phase = SessionPhase::Idle;
        e.quota_wait = Some(crate::store::meta_store::PersistedQuotaWait {
            resume_at_ms: now_ms() + 80,
            quota_group_key: "gemini".into(),
            parked_tree_oid: None,
            retry_count: 0,
            was_compact: false,
            last_user_prompt: Some("resume after boot".into()),
        });
        meta.to_persisted_meta_file()
    };
    ctx.persist_meta_snapshot(&rec_persisted);
    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    drop(ctx);

    let mut ctx2 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_millis(500),
        false,
    )
    .unwrap();
    ctx2.acp_bin_override = Some(script);
    ctx2.quota_resume_buffer_ms = 40;
    ctx2.quota_stale_backoff_ms = [40, 40, 40, 40, 40];
    ctx2.run_boot_recovery().await;

    for _ in 0..120 {
        let done = {
            let meta = ctx2.meta_store.read();
            let e = &meta.sessions[&s_rec.id];
            e.quota_wait.is_none() && e.phase == SessionPhase::Idle
        };
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let logged_rec = fs::read_to_string(&prompts_log).unwrap();
    assert!(logged_rec.contains("resume after boot"));

    // P2-1 regression: repeated quota-resume prompts never recursively nest wrapper prefix.
    let nested_msgs = vec![
        ChatMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "fix login bug".into(),
            thought: None,
            created_at_ms: 1,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "u2".into(),
            role: MessageRole::User,
            text: format!(
                "{} Original request: fix login bug",
                crate::coordinator::QUOTA_RESUME_PREFIX
            ),
            thought: None,
            created_at_ms: 2,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
        ChatMessage {
            id: "u3".into(),
            role: MessageRole::User,
            text: format!(
                "{} Original request: {} Original request: fix login bug",
                crate::coordinator::QUOTA_RESUME_PREFIX,
                crate::coordinator::QUOTA_RESUME_PREFIX
            ),
            thought: None,
            created_at_ms: 3,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        },
    ];
    let unwrapped = crate::coordinator::extract_original_user_prompt(&nested_msgs);
    assert_eq!(unwrapped.as_deref(), Some("fix login bug"));
    let single_wrapped = &nested_msgs[..2];
    assert_eq!(
        crate::coordinator::extract_original_user_prompt(single_wrapped).as_deref(),
        Some("fix login bug")
    );

    // F1 regression: terminal error in resume_session_from_quota_wait clears quota_wait and sets Failed.
    let s_term = ctx2
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("TermErr".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    {
        let t_arc = ctx2.transcript_store.get_or_load(&s_term.id).await.unwrap();
        let mut t_guard = t_arc.lock().await;
        t_guard.needs_backend_branch = true;
    }
    let term_wait = crate::store::meta_store::PersistedQuotaWait {
        resume_at_ms: now_ms() + 60_000,
        quota_group_key: "gemini".into(),
        parked_tree_oid: None,
        retry_count: 0,
        was_compact: true,
        last_user_prompt: None,
    };
    let term_gen = {
        let mut meta = ctx2.meta_store.write();
        let e = meta.sessions.get_mut(&s_term.id).unwrap();
        e.phase = SessionPhase::Idle;
        e.quota_wait = Some(term_wait);
        ctx2.coordinator.reserve_quota_timer_gen(&s_term.id)
    };
    ctx2.resume_session_from_quota_wait(s_term.id.clone(), term_gen, "/compact".into())
        .await;
    {
        let meta = ctx2.meta_store.read();
        let e = &meta.sessions[&s_term.id];
        assert_eq!(e.phase, SessionPhase::Failed);
        assert!(e.quota_wait.is_none());
    }
    assert!(ctx2.is_idle().await);

    let _ = ctx2.shutdown_tx.send(true);
    ctx2.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn boot_recovery_clears_stale_acp_bg_tasks() {
    let paths = temp_paths("boot_clears_acp_bg");
    let repo_dir = paths.state_dir.join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let ctx1 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(None)),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let sess = ctx1
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("AndroidFix".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let sess_gw = ctx1
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("GwKeep".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let persisted = {
        let mut meta = ctx1.meta_store.write();
        let e = meta.sessions.get_mut(&sess.id).unwrap();
        e.phase = SessionPhase::Idle;
        e.last_completed_turn_seq = 10;
        e.last_read_seq = 0;
        e.bg_tasks = vec![agy_protocol::session::BgTaskInfo {
            id: "255".into(),
            description: "BUILD SUCCESSFUL".into(),
            running: true,
            updated_at_ms: now_ms(),
        }];
        let g = meta.sessions.get_mut(&sess_gw.id).unwrap();
        g.provider = agy_protocol::session::ProviderKind::GeminiWebTasks;
        g.phase = SessionPhase::Idle;
        g.bg_tasks = vec![agy_protocol::session::BgTaskInfo {
            id: "gw-1".into(),
            description: "cloud job".into(),
            running: true,
            updated_at_ms: now_ms(),
        }];
        meta.to_persisted_meta_file()
    };
    ctx1.persist_meta_snapshot(&persisted);
    let _ = ctx1.shutdown_tx.send(true);
    drop(ctx1);

    let ctx2 = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(None)),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let (summary, gw_summary) = {
        let meta = ctx2.meta_store.read();
        (
            meta.to_summary_lite(&sess.id).unwrap(),
            meta.to_summary_lite(&sess_gw.id).unwrap(),
        )
    };
    assert!(
        summary.bg_tasks.is_empty(),
        "boot recovery must clear persisted ACP bg_tasks, got {:?}",
        summary.bg_tasks
    );
    assert_eq!(summary.bucket, Some(TriageBucket::NeedsDecision));
    assert_eq!(gw_summary.bg_tasks.len(), 1);
    assert_eq!(gw_summary.bg_tasks[0].id, "gw-1");
    assert!(!ctx2.is_idle().await);

    let _ = ctx2.shutdown_tx.send(true);
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn post_turn_and_abort_reconcile_disk_bg_tasks() {
    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME set"));
    let cid = format!(
        "test-hub-bg-reconcile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let brain = home.join(".gemini/antigravity/brain").join(&cid);
    let tasks_dir = brain.join(".system_generated/tasks");
    let logs_dir = brain.join(".system_generated/logs");
    fs::create_dir_all(&tasks_dir).unwrap();
    fs::create_dir_all(&logs_dir).unwrap();
    let _brain_guard = DirCleanup(brain.clone());

    fs::write(tasks_dir.join("task-99.log"), "BUILD SUCCESSFUL\n").unwrap();
    let tx_lines = [
        serde_json::json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "gradle test"}}]
        }),
        serde_json::json!({
            "step_index": 2,
            "type": "GENERIC",
            "status": "RUNNING",
            "content": format!("Tool is running as a background task with task id: {cid}/task-99\nTask Description: gradle test\n")
        }),
    ];
    let tx_body = tx_lines
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(logs_dir.join("transcript.jsonl"), tx_body).unwrap();

    let paths = temp_paths("bg_reconcile_disk");
    let repo_dir = paths.state_dir.join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let script = write_exec_script(
        &paths.state_dir,
        "bg_reconcile_acp.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
cid = {cid:?}
turn = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    meth = msg.get("method")
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}) + "\n")
    elif meth == "session/new":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":cid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        turn += 1
        if turn == 1:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
        else:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"tool_call","toolCallId":"99","kind":"run_command","title":"gradle test","status":"running","output":"Tool is running as a background task"}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
        sys.stdout.flush()
        break
    sys.stdout.flush()
"#
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(None)),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: repo_dir.display().to_string(),
                title: Some("ReconcileTest".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // Turn 1: ends Idle while task-99.log is fresh & RUNNING in transcript.jsonl.
    ctx.send_prompt_op(
        sess.id.to_string(),
        agy_protocol::wire::SendPromptRequest {
            text: "build".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..80 {
        if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Idle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ctx.sync_session_margin_from_disk(&sess.id, true);
    let s1 = ctx.meta_store.read().to_summary_lite(&sess.id).unwrap();
    assert_eq!(s1.phase, SessionPhase::Idle);
    assert!(
        s1.bg_tasks.is_empty(),
        "idle ACP session must not load disk bg_tasks, got {:?}",
        s1.bg_tasks
    );
    assert_eq!(s1.bucket, Some(TriageBucket::NeedsDecision));
    assert!(ctx.is_idle().await);

    // Turn 2: emits ACP bg task 99 then returns cancelled (Aborted) while task-99.log stays fresh on disk.
    ctx.send_prompt_op(
        sess.id.to_string(),
        agy_protocol::wire::SendPromptRequest {
            text: "cancel-me".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..80 {
        if ctx.meta_store.read().sessions[&sess.id].phase == SessionPhase::Aborted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ctx.sync_session_margin_from_disk(&sess.id, true);
    let s2 = ctx.meta_store.read().to_summary_lite(&sess.id).unwrap();
    assert_eq!(s2.phase, SessionPhase::Aborted);
    assert!(
        s2.bg_tasks.is_empty(),
        "aborted ACP session must clear bg_tasks, got {:?}",
        s2.bg_tasks
    );
    assert_ne!(s2.bucket, Some(TriageBucket::Running));
    assert!(ctx.is_idle().await);

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn compact_and_steered_turns_reload_same_acp_session_after_worker_respawn() {
    let paths = temp_paths("compact-steered-reload");
    let state_json = paths.state_dir.join("acp_state.json");
    let log_path = paths.state_dir.join("acp.log");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-compact-reload.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
STATE = Path({:?})
LOG = open({:?}, "a", buffering=1)
def load_state():
    return json.loads(STATE.read_text()) if STATE.exists() else {{"seq": 0, "sessions": {{}}}}
def save_state(d):
    STATE.write_text(json.dumps(d))
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/new":
        st = load_state()
        st["seq"] += 1
        cur_sid = f"acp-{{st['seq']}}"
        st["sessions"][cur_sid] = []
        save_state(st)
        LOG.write(f"new:{{cur_sid}}\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/load":
        req_sid = params["sessionId"]
        st = load_state()
        if req_sid not in st["sessions"]:
            LOG.write(f"load_miss:{{req_sid}}\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"Session not found: {{req_sid}}"}}}}) + "\n")
        else:
            cur_sid = req_sid
            LOG.write(f"load_ok:{{cur_sid}}\n")
            for u_text, reply in st["sessions"][cur_sid]:
                sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"user_message_chunk","content":{{"type":"text","text":u_text}}}}}}}}) + "\n")
                if reply is not None:
                    sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        prompt_blocks = params.get("prompt") or []
        txt = "".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        st = load_state()
        LOG.write(f"prompt:{{cur_sid}}:{{txt}}\n")
        if txt.strip() == "/compact":
            st["sessions"].setdefault(cur_sid, []).append((txt, None))
            save_state(st)
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
        elif txt.strip() == "steered-empty":
            st["sessions"].setdefault(cur_sid, []).append((txt, None))
            save_state(st)
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}}) + "\n")
        else:
            reply = f"echo:{{txt}}"
            st["sessions"].setdefault(cur_sid, []).append((txt, reply))
            save_state(st)
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif meth == "session/cancel":
        pass
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            state_json.display(),
            log_path.display(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    ctx.ensure_pumps_started();

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.display().to_string(),
                title: Some("Compact Reload".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    for (cid, text) in [
        ("c1", "first task"),
        ("c2", "/compact"),
        ("c3", "commit"),
        ("c4", "steered-empty"),
        ("c5", "follow up"),
    ] {
        ctx.send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: cid.into(),
                text: text.into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
        wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    }

    let orig_acp_sid = ctx.meta_store.read().sessions[&sess.id]
        .acp_session_id
        .clone()
        .expect("bound acp session");
    assert_eq!(orig_acp_sid, "acp-1");

    // Simulate idle timeout / daemon revisit.
    ctx.acp_manager().close_all().await;

    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "c6".into(),
            text: "launch again".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some("acp-1"),
        "compact + steered-empty session must reload acp-1 without false divergence"
    );
    let warn_toasts: Vec<String> = ctx
        .meta_store
        .read()
        .toast_engine
        .inbox()
        .into_iter()
        .filter(|t| t.title.contains("Reopened fresh ACP session"))
        .map(|t| format!("{}: {}", t.title, t.body))
        .collect();
    assert!(warn_toasts.is_empty(), "unexpected reset toasts: {warn_toasts:?}");

    let log = fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("load_ok:acp-1"), "expected clean load_ok: {log}");
    assert!(log.contains("prompt:acp-1:launch again"), "expected follow-up on acp-1: {log}");
    assert!(!log.contains("new:acp-2"), "must not spawn replacement acp-2: {log}");

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn missing_or_diverged_acp_session_forwards_history_once_and_breaks_reset_loop() {
    let paths = temp_paths("missing-acp-fallback");
    let state_json = paths.state_dir.join("acp_state.json");
    let prompts_json = paths.state_dir.join("prompts.jsonl");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-fallback.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
STATE = Path({:?})
PROMPTS = open({:?}, "a", buffering=1)
def load_state():
    return json.loads(STATE.read_text()) if STATE.exists() else {{"seq": 0, "sessions": {{}}}}
def save_state(d):
    STATE.write_text(json.dumps(d))
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/new":
        st = load_state()
        st["seq"] += 1
        cur_sid = f"acp-{{st['seq']}}"
        st["sessions"][cur_sid] = []
        save_state(st)
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/load":
        req_sid = params["sessionId"]
        st = load_state()
        if req_sid not in st["sessions"]:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"Session not found: {{req_sid}}"}}}}) + "\n")
        else:
            cur_sid = req_sid
            for entry in st["sessions"][cur_sid]:
                for blk in entry["blocks"]:
                    sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"user_message_chunk","content":{{"type":"text","text":blk}}}}}}}}) + "\n")
                sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":entry["reply"]}}}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    elif meth == "session/prompt":
        prompt_blocks = params.get("prompt") or []
        ctx_texts = []
        user_texts = []
        replayed_blocks = []
        for b in prompt_blocks:
            if b.get("type") == "resource":
                res = b.get("resource") or {{}}
                if res.get("uri") == "context://conversation-so-far":
                    t = res.get("text", "")
                    ctx_texts.append(t)
                    replayed_blocks.append(f"Content of context://conversation-so-far:\n{{t}}")
            elif b.get("type") == "text":
                t = b.get("text", "")
                user_texts.append(t)
                replayed_blocks.append(t)
        reply = f"ack:{{' '.join(user_texts)}}"
        PROMPTS.write(json.dumps({{"sid": cur_sid, "ctx": ctx_texts, "text": user_texts}}) + "\n")
        st = load_state()
        st["sessions"].setdefault(cur_sid, []).append({{"blocks": replayed_blocks, "reply": reply}})
        save_state(st)
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif meth == "session/close":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            state_json.display(),
            prompts_json.display(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    ctx.ensure_pumps_started();

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.display().to_string(),
                title: Some("Fallback Test".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    for (cid, text) in [
        ("m1", "restyle ask question modal to inline bottom dock"),
        ("m2", "put preview in tmux"),
    ] {
        ctx.send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: cid.into(),
                text: text.into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
        wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
    }

    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some("acp-1")
    );

    // Delete acp-1 from backend and kill worker to simulate missing DB / diverged session.
    let mut st: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_json).unwrap()).unwrap();
    st["sessions"].as_object_mut().unwrap().remove("acp-1");
    fs::write(&state_json, serde_json::to_string(&st).unwrap()).unwrap();
    ctx.acp_manager().close_all().await;

    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "m3".into(),
            text: "launch again".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some("acp-2")
    );
    let warn_count = ctx
        .meta_store
        .read()
        .toast_engine
        .inbox()
        .into_iter()
        .filter(|t| t.title.contains("Reopened fresh ACP session"))
        .count();
    assert_eq!(warn_count, 1, "expected exactly one fallback toast");

    // Verify turn 3's user message is anchored in .turns.json.
    let msgs_after_3 = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let turn3_uid = msgs_after_3
        .iter()
        .find(|m| m.role == MessageRole::User && m.text == "launch again")
        .map(|m| m.id.clone())
        .expect("turn 3 user msg");
    let turns_raw: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(paths.state_dir.join("transcripts").join(format!("{}.turns.json", sess.id))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        turns_raw.get("acp_epoch_msg_id").and_then(|v| v.as_str()),
        Some(turn3_uid.as_str()),
        "expected acp_epoch_msg_id anchored to turn 3: {turns_raw}"
    );

    // Respawn again and verify acp-2 reloads cleanly without looping to acp-3 or resending ctx.
    ctx.acp_manager().close_all().await;
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "m4".into(),
            text: "still there?".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some("acp-2"),
        "second respawn must reload acp-2 without looping to acp-3"
    );

    let prompt_rows: Vec<serde_json::Value> = fs::read_to_string(&prompts_json)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(prompt_rows.len(), 4);
    let t3_ctx = prompt_rows[2]["ctx"].as_array().unwrap();
    assert_eq!(t3_ctx.len(), 1, "turn 3 must receive fallback context: {:?}", prompt_rows[2]);
    let t3_ctx_text = t3_ctx[0].as_str().unwrap();
    assert!(t3_ctx_text.contains("restyle ask question modal to inline bottom dock"));
    assert!(t3_ctx_text.contains("put preview in tmux"));
    assert!(
        prompt_rows[3]["ctx"].as_array().unwrap().is_empty(),
        "turn 4 must not resend fallback context: {:?}",
        prompt_rows[3]
    );

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn fallback_context_survives_compact_restart_and_rpc_drop_retry() {
    let paths = temp_paths("fallback-durable-retry");
    let state_json = paths.state_dir.join("acp_state.json");
    let prompts_json = paths.state_dir.join("prompts.jsonl");
    let drop_flag = paths.state_dir.join("drop_once.flag");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-durable-fallback.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
STATE = Path({:?})
PROMPTS = open({:?}, "a", buffering=1)
DROP_FLAG = Path({:?})
def load_state():
    return json.loads(STATE.read_text()) if STATE.exists() else {{"seq": 0, "sessions": {{}}}}
def save_state(d):
    STATE.write_text(json.dumps(d))
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/new":
        st = load_state()
        st["seq"] += 1
        cur_sid = f"acp-{{st['seq']}}"
        st["sessions"][cur_sid] = []
        save_state(st)
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/load":
        req_sid = params["sessionId"]
        st = load_state()
        if req_sid not in st["sessions"]:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"Session not found: {{req_sid}}"}}}}) + "\n")
        else:
            cur_sid = req_sid
            for entry in st["sessions"][cur_sid]:
                for blk in entry["blocks"]:
                    sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"user_message_chunk","content":{{"type":"text","text":blk}}}}}}}}) + "\n")
                if entry["reply"] is not None:
                    sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":entry["reply"]}}}}}}}}) + "\n")
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/prompt":
        prompt_blocks = params.get("prompt") or []
        ctx_texts = []
        user_texts = []
        replayed_blocks = []
        for b in prompt_blocks:
            if b.get("type") == "resource":
                res = b.get("resource") or {{}}
                if res.get("uri") == "context://conversation-so-far":
                    t = res.get("text", "")
                    ctx_texts.append(t)
                    replayed_blocks.append(f"Content of context://conversation-so-far:\n{{t}}")
            elif b.get("type") == "text":
                t = b.get("text", "")
                user_texts.append(t)
                replayed_blocks.append(t)
        joined = " ".join(user_texts)
        if joined.strip() == "follow up" and DROP_FLAG.exists():
            DROP_FLAG.unlink()
            PROMPTS.write(json.dumps({{"sid": cur_sid, "dropped": True, "ctx": ctx_texts, "text": joined}}) + "\n")
            sys.stdout.flush()
            sys.exit(1)
        reply = None if joined.strip() == "/compact" else f"ack:{{joined}}"
        PROMPTS.write(json.dumps({{"sid": cur_sid, "dropped": False, "ctx": ctx_texts, "text": joined}}) + "\n")
        st = load_state()
        st["sessions"].setdefault(cur_sid, []).append({{"blocks": replayed_blocks, "reply": reply}})
        save_state(st)
        if reply is not None:
            sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif mid is not None:
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            state_json.display(),
            prompts_json.display(),
            drop_flag.display(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    ctx.ensure_pumps_started();

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.display().to_string(),
                title: Some("Durable Fallback".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    // Establish initial history on acp-1.
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "d1".into(),
            text: "important initial requirement".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    // Delete acp-1, close workers, and run /compact (triggers fallback to acp-2 without consuming context).
    let mut st: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_json).unwrap()).unwrap();
    st["sessions"].as_object_mut().unwrap().remove("acp-1");
    fs::write(&state_json, serde_json::to_string(&st).unwrap()).unwrap();
    ctx.acp_manager().close_all().await;

    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "d2".into(),
            text: "/compact".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    let turns_path = paths
        .state_dir
        .join("transcripts")
        .join(format!("{}.turns.json", sess.id));
    let turns_after_compact: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&turns_path).unwrap()).unwrap();
    assert_eq!(
        turns_after_compact.get("needs_fallback_context").and_then(|v| v.as_bool()),
        Some(true),
        "needs_fallback_context must persist across /compact fallback: {turns_after_compact}"
    );
    assert_eq!(
        ctx.meta_store.read().sessions[&sess.id].acp_session_id.as_deref(),
        Some("acp-2")
    );

    // Close worker to simulate restart, arm one stdout drop (-32099) on "follow up".
    ctx.acp_manager().close_all().await;
    fs::write(&drop_flag, "1").unwrap();
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "d3".into(),
            text: "follow up".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    // Wait briefly for FallbackContextDelivered pump writeback.
    for _ in 0..40 {
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&turns_path).unwrap()).unwrap();
        if raw.get("needs_fallback_context").and_then(|v| v.as_bool()) != Some(true) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let turns_after_d3: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&turns_path).unwrap()).unwrap();
    assert_ne!(
        turns_after_d3.get("needs_fallback_context").and_then(|v| v.as_bool()),
        Some(true),
        "needs_fallback_context must clear after non-compact turn succeeds: {turns_after_d3}"
    );

    let fallback_toasts = ctx
        .meta_store
        .read()
        .toast_engine
        .inbox()
        .into_iter()
        .filter(|t| t.title.contains("Reopened fresh ACP session"))
        .count();
    assert_eq!(fallback_toasts, 1, "retry must not emit duplicate fallback toast");

    // Subsequent respawn must reload acp-2 cleanly without resending context.
    ctx.acp_manager().close_all().await;
    ctx.send_prompt_op(
        sess.id.0.clone(),
        agy_protocol::wire::SendPromptRequest {
            client_msg_id: "d4".into(),
            text: "after retry".into(),
            delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
            attachments: Vec::new(),
        },
    )
    .await
    .unwrap();
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    let rows: Vec<serde_json::Value> = fs::read_to_string(&prompts_json)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 5, "expected d1, d2(/compact), d3(dropped), d3(retry), d4: {rows:?}");
    assert_eq!(rows[2]["dropped"], true);
    assert_eq!(rows[3]["dropped"], false);
    assert_eq!(rows[3]["sid"], "acp-2");
    let retry_ctx = rows[3]["ctx"].as_array().unwrap();
    assert_eq!(retry_ctx.len(), 1, "retry must still carry fallback context: {:?}", rows[3]);
    assert!(retry_ctx[0].as_str().unwrap().contains("important initial requirement"));
    assert_eq!(rows[4]["sid"], "acp-2");
    assert!(rows[4]["ctx"].as_array().unwrap().is_empty(), "d4 must not resend context: {:?}", rows[4]);

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn can_load_false_skips_fallback_context_and_cancelled_bind_keeps_originating_epoch() {
    let paths = temp_paths("no-load-and-cancelled-bind");
    let prompts_json = paths.state_dir.join("prompts.jsonl");
    let script = write_exec_script(
        &paths.state_dir,
        "fake-acp-noload.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
PROMPTS = open({:?}, "a", buffering=1)
seq = 0
cur_sid = None
for raw in sys.stdin:
    msg = json.loads(raw)
    mid = msg.get("id")
    meth = msg.get("method")
    params = msg.get("params") or {{}}
    if meth == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": False, "promptCapabilities": {{"embeddedContext": True}}}}
        }}}}) + "\n")
    elif meth == "session/new":
        seq += 1
        cur_sid = f"noload-{{seq}}"
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId": cur_sid}}}}) + "\n")
    elif meth == "session/prompt":
        prompt_blocks = params.get("prompt") or []
        PROMPTS.write(json.dumps({{"sid": cur_sid, "blocks": prompt_blocks}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":cur_sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"ok"}}}}}}}}) + "\n")
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}) + "\n")
    elif mid is not None:
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}) + "\n")
    sys.stdout.flush()
"#,
            prompts_json.display(),
        ),
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("segfawlt@github"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    ctx.ensure_pumps_started();

    let sess = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: paths.state_dir.display().to_string(),
                title: Some("NoLoad".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    for (cid, text) in [("n1", "first"), ("n2", "second")] {
        ctx.send_prompt_op(
            sess.id.0.clone(),
            agy_protocol::wire::SendPromptRequest {
                client_msg_id: cid.into(),
                text: text.into(),
                delivery: agy_protocol::session::PromptDelivery::ImmediateOrQueue,
                attachments: Vec::new(),
            },
        )
        .await
        .unwrap();
        wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;
        if cid == "n1" {
            ctx.acp_manager().close_all().await;
        }
    }

    let rows: Vec<serde_json::Value> = fs::read_to_string(&prompts_json)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows[1]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b.get("type").and_then(|t| t.as_str()) != Some("resource")),
        "loadSession=false must not inject fallback context: {:?}",
        rows[1]
    );

    // Simulate a late AcpSessionBound whose active_prompt_msg_id was already cleared by cancel.
    let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let second_user_id = msgs[2].id.clone();
    let second_asst_id = msgs[3].id.clone();
    {
        let t_arc = ctx.transcript_store.get_or_load(&sess.id).await.unwrap();
        let mut t_guard = t_arc.lock().await;
        t_guard.acp_epoch_msg_id = None;
    }
    let _ = ctx
        .coordinator
        .test_acp_tx()
        .send(crate::providers::acp_worker::AcpWorkerEvent::AcpSessionBound {
            session_id: sess.id.0.clone(),
            acp_session_id: "noload-cancelled".into(),
            reloaded: false,
            replayed_user_turns: None,
            originating_turn_msg_id: Some(second_asst_id),
            fallback_triggered: false,
        });
    for _ in 0..40 {
        let t_arc = ctx.transcript_store.get_or_load(&sess.id).await.unwrap();
        if t_arc.lock().await.acp_epoch_msg_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let epoch_after = ctx
        .transcript_store
        .get_or_load(&sess.id)
        .await
        .unwrap()
        .lock()
        .await
        .acp_epoch_msg_id
        .clone();
    assert_eq!(
        epoch_after.as_deref(),
        Some(second_user_id.as_str()),
        "cancelled bind must anchor to originating user message, not sentinel"
    );

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn acp_turn_telemetry_excludes_permission_wait_persists_tokens_and_pins_model() {
    let paths = temp_paths("turn-telemetry");
    let script = write_exec_script(
        &paths.state_dir,
        "mock-acp-telemetry.py",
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
            "sessionId":"acp-tel-1",
            "configOptions":[
                {"id":"model","category":"model","currentValue":"model-a","options":[{"value":"model-a","name":"Model A"},{"value":"model-b","name":"Model B"}]}
            ]
        }}) + "\n")
        sys.stdout.flush()
    elif meth == "session/set_config_option":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        time.sleep(0.08)
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":901,"method":"session/request_permission","params":{"toolCall":{"title":"Approve run","kind":"execute"},"options":[{"optionId":"allow","name":"Allow"}]}}) + "\n")
        sys.stdout.flush()
        for rline in sys.stdin:
            rmsg = json.loads(rline)
            if rmsg.get("id") == 901:
                break
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"done"}}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
        sys.stdout.flush()
    elif meth == "session/close":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}) + "\n")
        sys.stdout.flush()
"#,
    );

    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(300),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(script);
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (code, created) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(code, 201);
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
    let initial_model = {
        let mut meta = ctx.meta_store.write();
        meta.models = vec![
            ModelEntry {
                id: "model-a".into(),
                name: "Model A".into(),
                ..Default::default()
            },
            ModelEntry {
                id: "model-b".into(),
                name: "Model B".into(),
                ..Default::default()
            },
        ];
        let e = meta.sessions.get_mut(&sess.id).unwrap();
        e.model_id = "model-a".into();
        e.model_name = "Model A".into();
        e.model_name.clone()
    };

    let (p_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", sess.id),
        Some(r#"{"text":"run check"}"#),
        &[],
    )
    .await;
    assert_eq!(p_code, 202);

    // Wait for permission dialog to pause active work timer.
    let mut dlg_id = None;
    for _ in 0..80 {
        if let Some(d) = ctx.meta_store.read().toast_engine.pending_dialogs().first() {
            dlg_id = Some(d.request_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let dlg_id = dlg_id.expect("expected permission dialog");
    {
        let meta = ctx.meta_store.read();
        let e = &meta.sessions[&sess.id];
        assert_eq!(e.phase, SessionPhase::WaitingInput);
        assert!(e.started_work_at_ms.is_none());
    }

    // Queue a model switch while waiting so it promotes when this turn finishes.
    let (sw_code, _) = http_req_tcp(
        addr,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(r#"{"model_id":"antigravity/model-b"}"#),
        &[],
    )
    .await;
    assert!(sw_code == 200 || sw_code == 202, "unexpected switch status {sw_code}");

    // Sleep 400ms while waiting on permission; this must be excluded from duration_ms.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (rep_code, _) = http_req_tcp(
        addr,
        "POST",
        &format!("/v1/dialogs/{dlg_id}/reply"),
        Some(r#"{"choice":"allow"}"#),
        &[],
    )
    .await;
    assert_eq!(rep_code, 200);
    wait_session_idle(&ctx, &sess.id, Duration::from_secs(5)).await;

    let msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let asst = msgs.iter().find(|m| m.role == MessageRole::Assistant).unwrap();
    let tel = asst.telemetry.as_ref().expect("missing persisted telemetry");
    let dur = tel.duration_ms.expect("missing duration_ms");
    assert!(dur < 350, "permission wait must be excluded from duration_ms, got {dur}ms");
    assert_eq!(tel.model_name.as_deref(), Some(initial_model.as_str()));
    assert_eq!(ctx.meta_store.read().sessions[&sess.id].model_name, "Model B");

    // Settle post-turn tokens from margin summary and verify disk reload persistence.
    let margin = agy_protocol::session::MarginSummary {
        turn_user_step: Some(1),
        recent_user_steps: vec![1],
        turn_output_tokens: Some(1_450),
        ..Default::default()
    };
    ctx.settle_turn_tokens_in_transcript(&sess.id, &asst.id, None, 1, &margin)
        .await;

    // Simulate hub restart with an unseeded runtime: stale Turn 1 step must not bleed onto Turn 2.
    ctx.coordinator.with_runtime_mut(|rt_map| {
        rt_map.remove(&sess.id);
    });
    let stale_prev = Some(1u64);
    ctx.coordinator.with_runtime_mut(|rt_map| {
        let rt = rt_map.entry(sess.id.clone()).or_default();
        rt.last_seen_turn_user_step = stale_prev;
        crate::coordinator::start_turn_timer(rt, "Model B".into(), false);
        rt.last_turn_assistant_msg_id = Some("asst-turn-2".into());
    });
    ctx.settle_turn_tokens_in_transcript(&sess.id, "asst-turn-2", stale_prev, 1, &margin)
        .await;
    assert!(
        ctx.coordinator
            .with_runtime(|rt_map| rt_map[&sess.id].last_seen_turn_user_step)
            == stale_prev
    );
    // Delayed Turn 1 step 2 arriving when need_steps == 2 must not satisfy Turn 2 either.
    let mut delayed_margin = margin.clone();
    delayed_margin.turn_user_step = Some(2);
    delayed_margin.recent_user_steps = vec![1, 2];
    delayed_margin.turn_output_tokens = Some(9_999);
    let mut t_guard = ctx
        .transcript_store
        .get_or_load(&sess.id)
        .await
        .unwrap()
        .lock_owned()
        .await;
    t_guard.fold_message(ChatMessage {
        id: "asst-turn-2".into(),
        role: MessageRole::Assistant,
        text: "Turn 2".into(),
        thought: None,
        created_at_ms: 2_000,
        tool_calls: Vec::new(),
        is_recovered: false,
        telemetry: None,
    });
    drop(t_guard);
    ctx.settle_turn_tokens_in_transcript(&sess.id, "asst-turn-2", Some(1), 2, &delayed_margin)
        .await;
    let t2_msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let t2 = t2_msgs.iter().find(|m| m.id == "asst-turn-2").unwrap();
    assert_eq!(t2.telemetry.as_ref().and_then(|t| t.output_tokens), None);

    // Once Turn 2's own step 4 arrives alongside step 2, need_steps == 2 passes cleanly.
    let mut t2_margin = delayed_margin;
    t2_margin.turn_user_step = Some(4);
    t2_margin.recent_user_steps = vec![1, 2, 4];
    t2_margin.turn_output_tokens = Some(320);
    ctx.settle_turn_tokens_in_transcript(&sess.id, "asst-turn-2", Some(1), 2, &t2_margin)
        .await;
    let t2_msgs = ctx.transcript_store.snapshot_messages(&sess.id).await.unwrap();
    let t2 = t2_msgs.iter().find(|m| m.id == "asst-turn-2").unwrap();
    assert_eq!(t2.telemetry.as_ref().and_then(|t| t.output_tokens), Some(320));

    let fresh_store = crate::store::transcript_store::TranscriptStore::new(paths.state_dir.clone());
    fresh_store.init().unwrap();
    let reloaded = fresh_store.snapshot_messages(&sess.id).await.unwrap();
    let reloaded_asst = reloaded.iter().find(|m| m.id == asst.id).unwrap();
    let reloaded_tel = reloaded_asst.telemetry.as_ref().expect("telemetry lost on reload");
    assert_eq!(reloaded_tel.duration_ms, Some(dur));
    assert_eq!(reloaded_tel.output_tokens, Some(1_450));
    assert_eq!(reloaded_tel.model_name.as_deref(), Some("Model A"));

    let _ = ctx.shutdown_tx.send(true);
    ctx.acp_manager().close_all().await;
    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn delete_moves_non_empty_to_trash_emits_undo_after_bundle_and_restores() {
    let paths = temp_paths("trash-flow");
    let mut ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    ctx.acp_bin_override = Some(PathBuf::new());
    let op_addr = spawn_operator_tcp(ctx.clone()).await;
    let rem_addr = spawn_remote_tcp(ctx.clone()).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let cwd_json = serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string();

    // Empty untouched sessions (both with and without only_if_empty) must NOT enter trash or emit undo toast.
    let (_, b_e1) = http_req_tcp(op_addr, "POST", "/v1/sessions", Some(&cwd_json), &[]).await;
    let s_e1: SessionSummaryLite = serde_json::from_str(&b_e1).unwrap();
    let (st_e1, _) = http_req_tcp(
        op_addr,
        "DELETE",
        &format!("/v1/sessions/{}?only_if_empty=true", s_e1.id),
        None,
        &[],
    )
    .await;
    assert_eq!(st_e1, 200);

    let (_, b_e2) = http_req_tcp(op_addr, "POST", "/v1/sessions", Some(&cwd_json), &[]).await;
    let s_e2: SessionSummaryLite = serde_json::from_str(&b_e2).unwrap();
    let (st_e2, _) = http_req_tcp(op_addr, "DELETE", &format!("/v1/sessions/{}", s_e2.id), None, &[]).await;
    assert_eq!(st_e2, 200);

    assert!(ctx.trash_store.list_trashed(now_ms()).is_empty());
    let (_, boot_empty_json) = http_req_tcp(op_addr, "GET", "/v1/bootstrap", None, &[]).await;
    let boot_empty: BootstrapResponse = serde_json::from_str(&boot_empty_json).unwrap();
    assert!(
        !boot_empty
            .active_toasts
            .iter()
            .any(|t| t.title == "Moved to trash")
    );

    // Non-empty session moves to trash and emits "Moved to trash" undo toast after bundle is on disk.
    let (_, b_full) = http_req_tcp(op_addr, "POST", "/v1/sessions", Some(&cwd_json), &[]).await;
    let s_full: SessionSummaryLite = serde_json::from_str(&b_full).unwrap();
    let msg = ChatMessage {
        id: "m-keep".into(),
        role: MessageRole::User,
        text: "keep me".into(),
        thought: None,
        created_at_ms: 10,
        tool_calls: Vec::new(),
        is_recovered: false,
        telemetry: None,
    };
    ctx.transcript_store
        .append_messages(&s_full.id, &[msg])
        .await
        .unwrap();
    {
        let mut meta = ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&s_full.id).unwrap();
        entry.title = "Keep Session".into();
        entry.message_count = 1;
        entry.touched = true;
    }

    let (st_del, _) = http_req_tcp(
        op_addr,
        "DELETE",
        &format!("/v1/sessions/{}", s_full.id),
        None,
        &[],
    )
    .await;
    assert_eq!(st_del, 200);
    assert!(!ctx.meta_store.read().sessions.contains_key(&s_full.id));

    let list_body = serde_json::to_string(&agy_protocol::wire::AgyCommandRequest::ListTrash).unwrap();
    let (st_list, list_json) =
        http_req_tcp(op_addr, "POST", "/v1/agy/command", Some(&list_body), &[]).await;
    assert_eq!(st_list, 200);
    let list_resp: agy_protocol::wire::AgyCommandResponse =
        serde_json::from_str(&list_json).unwrap();
    assert_eq!(list_resp.trashed_sessions.len(), 1);
    assert_eq!(list_resp.trashed_sessions[0].session_id, s_full.id);

    let (_, boot_json) = http_req_tcp(op_addr, "GET", "/v1/bootstrap", None, &[]).await;
    let boot: BootstrapResponse = serde_json::from_str(&boot_json).unwrap();
    let undo_toast = boot
        .active_toasts
        .iter()
        .find(|t| t.title == "Moved to trash" && t.session_id.as_deref() == Some(s_full.id.as_str()))
        .expect("expected Moved to trash undo toast");
    let tok = undo_toast.actions[0].undo_token.as_deref().unwrap();
    let (st_undo, _) = http_req_tcp(
        op_addr,
        "POST",
        &format!("/v1/toasts/{}/action", undo_toast.id),
        Some(&format!(r#"{{"action_id":"undo","undo_token":"{tok}"}}"#)),
        &[],
    )
    .await;
    assert_eq!(st_undo, 200);

    let (st_det, det_json) =
        http_req_tcp(op_addr, "GET", &format!("/v1/sessions/{}", s_full.id), None, &[]).await;
    assert_eq!(st_det, 200);
    let det: SessionDetailEnvelope = serde_json::from_str(&det_json).unwrap();
    assert!(det.messages.iter().any(|m| m.text == "keep me"));
    assert!(ctx.trash_store.list_trashed(now_ms()).is_empty());

    // Delete again and verify remote TCP allows ListTrash/RestoreTrash while blocking DeleteTrash/EmptyTrash with 403.
    let (st_del2, _) = http_req_tcp(
        op_addr,
        "DELETE",
        &format!("/v1/sessions/{}", s_full.id),
        None,
        &[],
    )
    .await;
    assert_eq!(st_del2, 200);

    let (st_rem_list, rem_list_json) =
        http_req_tcp(rem_addr, "POST", "/v1/agy/command", Some(&list_body), &hdrs).await;
    assert_eq!(st_rem_list, 200);
    let rem_list: agy_protocol::wire::AgyCommandResponse =
        serde_json::from_str(&rem_list_json).unwrap();
    assert_eq!(rem_list.trashed_sessions.len(), 1);

    let del_trash_body = serde_json::to_string(&agy_protocol::wire::AgyCommandRequest::DeleteTrash {
        session_id: s_full.id.0.clone(),
    })
    .unwrap();
    let empty_body = serde_json::to_string(&agy_protocol::wire::AgyCommandRequest::EmptyTrash).unwrap();
    let (st_rem_del, _) =
        http_req_tcp(rem_addr, "POST", "/v1/agy/command", Some(&del_trash_body), &hdrs).await;
    assert_eq!(st_rem_del, 403);
    let (st_rem_empty, _) =
        http_req_tcp(rem_addr, "POST", "/v1/agy/command", Some(&empty_body), &hdrs).await;
    assert_eq!(st_rem_empty, 403);

    let restore_body = serde_json::to_string(&agy_protocol::wire::AgyCommandRequest::RestoreTrash {
        session_id: s_full.id.0.clone(),
    })
    .unwrap();
    let (st_rem_rest, _) =
        http_req_tcp(rem_addr, "POST", "/v1/agy/command", Some(&restore_body), &hdrs).await;
    assert_eq!(st_rem_rest, 200);
    assert!(ctx.meta_store.read().sessions.contains_key(&s_full.id));

    // Delete again and permanently remove via local operator socket.
    let (st_del3, _) = http_req_tcp(
        op_addr,
        "DELETE",
        &format!("/v1/sessions/{}", s_full.id),
        None,
        &[],
    )
    .await;
    assert_eq!(st_del3, 200);
    let (_, boot3_json) = http_req_tcp(op_addr, "GET", "/v1/bootstrap", None, &[]).await;
    let boot3: BootstrapResponse = serde_json::from_str(&boot3_json).unwrap();
    let undo3 = boot3
        .active_toasts
        .iter()
        .find(|t| t.title == "Moved to trash" && t.session_id.as_deref() == Some(s_full.id.as_str()))
        .expect("expected third Moved to trash undo toast")
        .clone();
    let (st_op_del, _) =
        http_req_tcp(op_addr, "POST", "/v1/agy/command", Some(&del_trash_body), &[]).await;
    assert_eq!(st_op_del, 200);
    assert!(ctx.trash_store.list_trashed(now_ms()).is_empty());

    // Clicking stale UndoDelete after permanent deletion emits a "Restore failed" error toast.
    let tok3 = undo3.actions[0].undo_token.as_deref().unwrap();
    let (st_stale_undo, _) = http_req_tcp(
        op_addr,
        "POST",
        &format!("/v1/toasts/{}/action", undo3.id),
        Some(&format!(r#"{{"action_id":"undo","undo_token":"{tok3}"}}"#)),
        &[],
    )
    .await;
    assert_eq!(st_stale_undo, 200);
    let (_, boot_err_json) = http_req_tcp(op_addr, "GET", "/v1/bootstrap", None, &[]).await;
    let boot_err: BootstrapResponse = serde_json::from_str(&boot_err_json).unwrap();
    assert!(
        boot_err
            .active_toasts
            .iter()
            .any(|t| t.title == "Restore failed" && t.session_id.as_deref() == Some(s_full.id.as_str()))
    );

    // Restoring clears stale working btw/bg state, normalizes high seqs, and refuses to steal acp_to_session.
    let (_, b_live) = http_req_tcp(op_addr, "POST", "/v1/sessions", Some(&cwd_json), &[]).await;
    let s_live: SessionSummaryLite = serde_json::from_str(&b_live).unwrap();
    let (_, b_dup) = http_req_tcp(op_addr, "POST", "/v1/sessions", Some(&cwd_json), &[]).await;
    let s_dup: SessionSummaryLite = serde_json::from_str(&b_dup).unwrap();
    let shared_cid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string();
    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&s_live.id).unwrap().acp_session_id = Some(shared_cid.clone());
        meta.acp_to_session.insert(shared_cid.clone(), s_live.id.clone());
        let dup = meta.sessions.get_mut(&s_dup.id).unwrap();
        dup.acp_session_id = Some(shared_cid.clone());
        dup.touched = true;
        dup.message_count = 1;
        dup.btw_tabs[0].working = true;
        dup.btw_tabs[0].queued_prompts.push("stale-btw".into());
        dup.last_completed_turn_seq = 9_999;
        dup.last_read_seq = 9_998;
    }
    let (st_dup_del, _) = http_req_tcp(
        op_addr,
        "DELETE",
        &format!("/v1/sessions/{}", s_dup.id),
        None,
        &[],
    )
    .await;
    assert_eq!(st_dup_del, 200);
    let dup_rest_body = serde_json::to_string(&agy_protocol::wire::AgyCommandRequest::RestoreTrash {
        session_id: s_dup.id.0.clone(),
    })
    .unwrap();
    let (st_dup_rest, _) =
        http_req_tcp(op_addr, "POST", "/v1/agy/command", Some(&dup_rest_body), &[]).await;
    assert_eq!(st_dup_rest, 200);
    {
        let meta = ctx.meta_store.read();
        assert_eq!(
            meta.acp_to_session.get(&shared_cid),
            Some(&s_live.id),
            "restore must not steal acp_to_session from active owner"
        );
        let restored = &meta.sessions[&s_dup.id];
        assert_eq!(restored.acp_session_id, None);
        assert!(!restored.btw_tabs[0].working);
        assert!(restored.btw_tabs[0].queued_prompts.is_empty());
        assert!(restored.last_completed_turn_seq <= meta.seq);
    }

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn removed_session_readers_and_late_appends_preserve_disk_transcript() {
    let paths = temp_paths("removed-transcript-preserve");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let sid = SessionId::from("sess-trash-race");
    let jsonl = paths.state_dir.join("transcripts/sess-trash-race.jsonl");
    fs::create_dir_all(jsonl.parent().unwrap()).unwrap();
    fs::write(&jsonl, b"{\"id\":\"keep\"}\n").unwrap();

    let extra = ChatMessage {
        id: "m-late".into(),
        role: MessageRole::Assistant,
        text: "late".into(),
        thought: None,
        created_at_ms: 20,
        tool_calls: Vec::new(),
        is_recovered: false,
        telemetry: None,
    };
    let err = ctx
        .get_session_detail_op(sid.as_str(), Some(50), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        crate::coordinator::CoordinatorErr::Json(http::StatusCode::NOT_FOUND, _)
    ));
    ctx.append_transcript_if_exists(&sid, &[extra]).await;
    ctx.transcript_store.evict_cached(&sid);
    assert_eq!(fs::read(&jsonl).unwrap(), b"{\"id\":\"keep\"}\n");

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}

#[tokio::test]
async fn manual_linked_worktree_and_legacy_meta_populate_git_summary() {
    let paths = temp_paths("manual-wt-git");
    let root = paths.runtime_dir.parent().unwrap().to_path_buf();
    let repo = root.join("repo");
    let ext_wt = root.join("repo-manual-wt");
    fs::create_dir_all(&repo).unwrap();

    let run_git = |cwd: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .expect("git must be installed for worktree test");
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
            "feat/manual",
            ext_wt.to_str().unwrap(),
        ],
    );

    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();

    let created = ctx
        .create_session_op(
            agy_protocol::wire::CreateSessionRequest {
                cwd: ext_wt.display().to_string(),
                title: Some("Manual WT".into()),
                auto_worktree_slug: None,
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();

    let canon_repo = fs::canonicalize(&repo).unwrap().display().to_string();
    assert_eq!(
        created.git.primary_repo_path.as_deref(),
        Some(canon_repo.as_str())
    );
    assert_eq!(created.git.worktree_name.as_deref(), Some("repo-manual-wt"));
    assert_eq!(created.git.branch.as_deref(), Some("feat/manual"));
    assert!(!created.git.is_auto_worktree);

    // Legacy persisted meta without primary_repo_path/worktree_name gets backfilled on boot.
    let legacy = crate::store::meta_store::PersistedMetaFile {
        version: 1,
        next_id: 10,
        sessions: vec![crate::store::meta_store::PersistedSessionMeta {
            summary: agy_protocol::session::SessionSummaryLite {
                id: SessionId::from("sess-legacy-wt"),
                title: "Legacy WT".into(),
                cwd: ext_wt.display().to_string(),
                lifecycle: agy_protocol::session::LifecycleState::Active {
                    slot_number: Some(2),
                    parked: false,
                },
                git: agy_protocol::session::GitSummary::default(),
                ..Default::default()
            },
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            external_run_anchor: None,
            active_worker_pid: None,
            quota_wait: None,
        }],
    };
    let restored = crate::store::meta_store::MetaState::from_persisted_file(
        1,
        legacy,
        agy_core::server_config::PiAgyConfig::default(),
        1_000,
    );
    let legacy_entry = &restored.sessions[&SessionId::from("sess-legacy-wt")];
    assert_eq!(
        legacy_entry.git.primary_repo_path.as_deref(),
        Some(canon_repo.as_str())
    );
    assert_eq!(
        legacy_entry.git.worktree_name.as_deref(),
        Some("repo-manual-wt")
    );
    assert_eq!(legacy_entry.git.branch.as_deref(), Some("feat/manual"));
    assert!(restored.flush_pending, "boot backfill must mark meta dirty for persistence");

    let repo_a = root.join("repo-a");
    fs::create_dir_all(&repo_a).unwrap();
    run_git(&repo_a, &["init", "-b", "main"]);
    let web_sid = SessionId::from("sess-web-a");
    {
        let mut meta = ctx.meta_store.write();
        meta.insert_session(crate::store::meta_store::SessionMetaEntry {
            id: web_sid.clone(),
            rev: 1,
            title: "Web A".into(),
            repo_group: "repo-a".into(),
            cwd: repo_a.display().to_string(),
            provider: agy_protocol::session::ProviderKind::GeminiWebTasks,
            provider_slug: Some("gemini-web".into()),
            git: agy_protocol::session::GitSummary::default(),
            ..Default::default()
        });
    }
    ctx.coordinator.with_chat_bindings_mut(|bindings| {
        bindings.insert(
            web_sid.0.clone(),
            crate::providers::gemini_web::GwChatBinding {
                session_id: web_sid.0.clone(),
                gw_session_id: "gw-a".into(),
                active_cid: Some("cid-a".into()),
                last_request_id: None,
                synced_message_count: 0,
                account: None,
            },
        );
    });
    let opened_mismatch = ctx
        .open_web_chat_op(agy_protocol::wire::OpenWebChatRequest {
            cid: "cid-a".into(),
            cwd: ext_wt.display().to_string(),
            account: None,
        })
        .await
        .unwrap();
    assert_eq!(opened_mismatch.git.primary_repo_path, None);
    assert_eq!(opened_mismatch.git.worktree_name, None);
    assert_eq!(opened_mismatch.git.branch.as_deref(), Some("main"));
    assert!(opened_mismatch.rev >= 2, "git backfill must bump rev");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn queue_action_pop_drop_clear_and_drain_race_safety() {
    let paths = temp_paths("queue-action-safety");
    let ctx = AppContext::new(
        &paths,
        Arc::new(MockTailscale::new(Some("owner@example.com"))),
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let addr = spawn_operator_tcp(ctx.clone()).await;

    let (st_c, body_c) = http_req_tcp(
        addr,
        "POST",
        "/v1/sessions",
        Some(&serde_json::json!({ "cwd": paths.state_dir.to_string_lossy() }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st_c, 201);
    let created: SessionSummaryLite = serde_json::from_str(&body_c).unwrap();
    let sid = created.id.clone();

    let att = agy_protocol::session::AttachmentPayload {
        mime_type: "image/png".into(),
        filename: "trace.png".into(),
        base64_data: "AAAA".into(),
    };
    let seed_two = || {
        ctx.coordinator.test_push_queued_prompt(
            &sid,
            AcpPromptJob {
                message_id: "q-1".into(),
                text: "first queued".into(),
                attachments: Vec::new(),
                is_compact: false,
                ..Default::default()
            },
        );
        ctx.coordinator.test_push_queued_prompt(
            &sid,
            AcpPromptJob {
                message_id: "q-2".into(),
                text: "second queued".into(),
                attachments: vec![att.clone()],
                is_compact: false,
                ..Default::default()
            },
        );
        let mut meta = ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&sid).unwrap();
        entry.phase = SessionPhase::Working;
        entry.queued_prompts = vec!["first queued".into(), "second queued".into()];
        entry.btw_tabs[0].working = true;
        entry.btw_tabs[0].queued_prompts = vec!["btw-1".into(), "btw-2".into()];
    };
    seed_two();

    let post_queue = |action: &'static str| {
        let sid_s = sid.0.clone();
        let body = serde_json::json!({ "action": action }).to_string();
        async move {
            let (st, text) =
                http_req_tcp(addr, "POST", &format!("/v1/sessions/{sid_s}/queue"), Some(&body), &[])
                    .await;
            assert_eq!(st, 200, "queue action {action} failed: {text}");
            serde_json::from_str::<agy_protocol::wire::QueueActionResponse>(&text).unwrap()
        }
    };

    let popped = post_queue("pop_last").await;
    assert_eq!(popped.popped_text.as_deref(), Some("second queued"));
    assert_eq!(popped.popped_attachments.len(), 1);
    assert_eq!(popped.popped_attachments[0].filename, "trace.png");
    assert_eq!(popped.dropped_count, 1);
    assert_eq!(popped.session.queued_prompts.len(), 1);
    assert_eq!(popped.session.phase, SessionPhase::Working);

    let dropped = post_queue("drop_last").await;
    assert_eq!(dropped.popped_text, None);
    assert_eq!(dropped.dropped_count, 1);
    assert!(dropped.session.queued_prompts.is_empty());
    assert_eq!(dropped.session.phase, SessionPhase::Working);

    // Drain-race safety: calling pop_last/drop_last on an empty queue never cancels or reverts.
    let empty_pop = post_queue("pop_last").await;
    assert_eq!(empty_pop.popped_text, None);
    assert_eq!(empty_pop.dropped_count, 0);
    assert_eq!(empty_pop.banner, "Queue is empty");
    assert_eq!(empty_pop.session.phase, SessionPhase::Working);

    let empty_drop = post_queue("drop_last").await;
    assert_eq!(empty_drop.popped_text, None);
    assert_eq!(empty_drop.dropped_count, 0);
    assert_eq!(empty_drop.banner, "Queue is empty");
    assert_eq!(empty_drop.session.phase, SessionPhase::Working);

    // ClearAll clears multiple queued items while keeping the active turn working.
    seed_two();
    let cleared = post_queue("clear_all").await;
    assert_eq!(cleared.dropped_count, 2);
    assert!(cleared.session.queued_prompts.is_empty());
    assert_eq!(cleared.session.phase, SessionPhase::Working);

    // /btw queue actions never stop tab.working.
    let post_btw = |action: &'static str| {
        let sid_s = sid.0.clone();
        let body = serde_json::json!({ "action": action, "tab_id": "btw-1" }).to_string();
        async move {
            let (st, text) =
                http_req_tcp(addr, "POST", &format!("/v1/sessions/{sid_s}/btw"), Some(&body), &[])
                    .await;
            assert_eq!(st, 200, "btw action {action} failed: {text}");
            serde_json::from_str::<agy_protocol::wire::BtwActionResponse>(&text).unwrap()
        }
    };

    let b_pop = post_btw("pop_queued").await;
    assert_eq!(b_pop.popped_text.as_deref(), Some("btw-2"));
    assert_eq!(b_pop.banner.as_deref(), Some("Popped queued /btw prompt"));
    assert!(b_pop.tabs[0].working);
    assert_eq!(b_pop.tabs[0].queued_prompts, vec!["btw-1"]);

    let b_drop = post_btw("drop_queued").await;
    assert_eq!(b_drop.popped_text, None);
    assert_eq!(b_drop.banner.as_deref(), Some("Dropped queued /btw prompt"));
    assert!(b_drop.tabs[0].working);
    assert!(b_drop.tabs[0].queued_prompts.is_empty());

    let b_empty = post_btw("pop_queued").await;
    assert_eq!(b_empty.popped_text, None);
    assert_eq!(b_empty.banner.as_deref(), Some("/btw queue is empty"));
    assert!(b_empty.tabs[0].working);

    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&sid).unwrap().btw_tabs[0].queued_prompts =
            vec!["x".into(), "y".into()];
    }
    let b_clear = post_btw("clear_queued").await;
    assert!(b_clear.tabs[0].queued_prompts.is_empty());
    assert!(b_clear.tabs[0].working);
    assert_eq!(b_clear.banner.as_deref(), Some("Cleared 2 queued /btw prompts"));

    let _ = fs::remove_dir_all(paths.runtime_dir.parent().unwrap());
}
