use std::collections::BTreeSet;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agy_core::config::AgyHubPaths;
use agy_hub::{
    AppContext, InstanceLock, PeerCredUnixListener, PeerScope, PeerTokenClaims,
    TailscalePeerInfo, TailscaleStatusProvider, TailscaleWhoisTcpListener, bind_standalone_uds,
    build_agent_peers_router, build_operator_unix_router, build_remote_tcp_router,
    maybe_unlink_sockets,
};
use agy_protocol::session::{
    MarginSummary, SessionDetailEnvelope, SessionPhase, SessionSummaryLite,
};
use agy_protocol::triage::{TriageAlert, TriageBucket};
use agy_protocol::wire::{
    BootstrapResponse, BtwActionRequest, BtwActionResponse, HubEnvelope, HubPayload,
    PatchTriageRequest, PeerSessionView,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::task::JoinHandle;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);
static ENV_LOCK: Mutex<()> = Mutex::new(());
static AGY_CTL_BIN: OnceLock<PathBuf> = OnceLock::new();

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct TempRootGuard(PathBuf);

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_paths(tag: &str) -> (TempRootGuard, AgyHubPaths) {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "agy-hub-m32-{tag}-{}-{}-{seq}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&root);
    let runtime_dir = root.join("rt");
    let state_dir = root.join("st");
    let agent_dir = root.join("agent");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    let paths = AgyHubPaths {
        sock_path: runtime_dir.join("hub.sock"),
        peers_sock_path: runtime_dir.join("peers.sock"),
        lock_path: state_dir.join("hub.lock"),
        meta_path: state_dir.join("hub_meta.json"),
        inbox_path: state_dir.join("toast_inbox.jsonl"),
        peer_hmac_key_path: state_dir.join("peer-hmac.key"),
        worktrees_dir: state_dir.join("worktrees"),
        runtime_dir,
        state_dir,
    };
    (TempRootGuard(root), paths)
}

struct MockTailscale {
    login: Option<String>,
    whois_calls: AtomicUsize,
    whois_override: RwLock<Option<Result<String, String>>>,
}

impl MockTailscale {
    fn new(login: Option<&str>) -> Self {
        Self {
            login: login.map(str::to_string),
            whois_calls: AtomicUsize::new(0),
            whois_override: RwLock::new(None),
        }
    }

    fn whois_call_count(&self) -> usize {
        self.whois_calls.load(Ordering::SeqCst)
    }

    fn set_whois_override(&self, ov: Option<Result<String, String>>) {
        *self.whois_override.write().unwrap() = ov;
    }
}

impl TailscaleStatusProvider for MockTailscale {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        let login = self.login.clone();
        Box::pin(async move { login.ok_or_else(|| "tailscale unavailable".into()) })
    }

    fn whois_login(
        &self,
        _peer_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        self.whois_calls.fetch_add(1, Ordering::SeqCst);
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

struct TestHub {
    ctx: AppContext,
    paths: AgyHubPaths,
    remote_addr: SocketAddr,
    lock: Option<InstanceLock>,
    tasks: Vec<JoinHandle<()>>,
}

impl TestHub {
    async fn start(
        paths: &AgyHubPaths,
        ts: Arc<MockTailscale>,
        acp_bin_override: Option<PathBuf>,
    ) -> Self {
        Self::start_with_overrides(paths, ts, acp_bin_override, None).await
    }

    async fn start_with_overrides(
        paths: &AgyHubPaths,
        ts: Arc<MockTailscale>,
        acp_bin_override: Option<PathBuf>,
        btw_bin_override: Option<PathBuf>,
    ) -> Self {
        let standalone = bind_standalone_uds(paths).unwrap();
        let mut ctx =
            AppContext::new(paths, ts, Duration::from_secs(300), false).unwrap();
        ctx.acp_bin_override = acp_bin_override;
        ctx.btw_bin_override = btw_bin_override;
        // Isolate agent_dir/cfg_path from host ~/.pi/agent.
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
            let app = build_operator_unix_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(hub_listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            }));
        }
        {
            let app = build_agent_peers_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(peers_listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            }));
        }
        {
            let app = build_remote_tcp_router(ctx.clone());
            let mut rx = ctx.shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(
                    tcp_listener,
                    app.into_make_service_with_connect_info::<TailscalePeerInfo>(),
                )
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
            }));
        }

        Self {
            ctx,
            paths: paths.clone(),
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

async fn http_req_tcp(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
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
    parse_http_response(&resp)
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
    parse_http_response(&resp)
}

fn parse_http_response(resp: &[u8]) -> (u16, String) {
    let raw = String::from_utf8_lossy(resp).into_owned();
    let (head, body_part) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked(body_part)
    } else {
        body_part.to_string()
    };
    (code, body)
}

fn decode_chunked(mut raw: &str) -> String {
    let mut out = String::new();
    while let Some((len_hex, rest)) = raw.split_once("\r\n") {
        let len_str = len_hex.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(len_str, 16) else {
            break;
        };
        if len == 0 {
            break;
        }
        if rest.len() < len {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..len]);
        raw = rest[len..].strip_prefix("\r\n").unwrap_or(&rest[len..]);
    }
    out
}

async fn connect_remote_sse(
    addr: SocketAddr,
    login: &str,
) -> BufReader<TcpStream> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /v1/events HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nTailscale-User-Login: {login}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(s);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    assert!(
        status_line.contains("200"),
        "expected 200 on SSE connect, got: {status_line}"
    );
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }
    reader
}

async fn read_next_sse_envelope(reader: &mut BufReader<TcpStream>) -> HubEnvelope {
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out waiting for SSE event")
            .unwrap();
        assert!(n > 0, "SSE stream closed unexpectedly");
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(payload) = trimmed.strip_prefix("data:") {
            let json_str = payload.trim();
            return serde_json::from_str::<HubEnvelope>(json_str)
                .unwrap_or_else(|e| panic!("invalid SSE json '{json_str}': {e}"));
        }
    }
}

fn write_mock_acp_script(dir: &Path, name: &str, acp_sid: &str) -> PathBuf {
    let script = dir.join(name);
    let content = format!(
        r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    m = json.loads(raw)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}), flush=True)
    elif meth == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"{acp_sid}"}}}}), flush=True)
    elif meth == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"ack"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
    elif meth == "session/close":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}), flush=True)
        break
    elif mid is not None:
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{}}}}), flush=True)
"#
    );
    fs::write(&script, content).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn ensure_agy_ctl_binary() -> &'static PathBuf {
    AGY_CTL_BIN.get_or_init(|| {
        let exe = std::env::current_exe().unwrap();
        let target_profile_dir = exe
            .ancestors()
            .find(|p| matches!(p.file_name().and_then(|s| s.to_str()), Some("deps" | "build")))
            .and_then(Path::parent)
            .expect("test binary must live under target/<profile>/{deps,build}");
        let candidate = target_profile_dir.join("agy-ctl");
        if candidate.is_file() {
            return candidate;
        }
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("crates/agy-hub -> workspace root");
        let mut cmd = Command::new("cargo");
        cmd.current_dir(workspace_root)
            .args(["build", "-p", "agy-ctl"]);
        if let Some(target_dir) = target_profile_dir.parent() {
            cmd.env("CARGO_TARGET_DIR", target_dir);
        }
        if target_profile_dir.file_name().and_then(|s| s.to_str()) == Some("release") {
            cmd.arg("--release");
        }
        let status = cmd.status().expect("failed to invoke cargo build -p agy-ctl");
        assert!(status.success(), "cargo build -p agy-ctl failed");
        assert!(
            candidate.is_file(),
            "expected agy-ctl binary at {}",
            candidate.display()
        );
        candidate
    })
}

async fn run_agy_ctl_cli(
    peers_sock: &Path,
    peer_token: Option<&str>,
    args: &[&str],
) -> (bool, String, String) {
    let bin = ensure_agy_ctl_binary();
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("AGY_PEERS_SOCK", peers_sock)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match peer_token {
        Some(tok) => {
            cmd.env("AGY_PEER_TOKEN", tok);
        }
        None => {
            cmd.env_remove("AGY_PEER_TOKEN");
        }
    }
    let output = cmd
        .output()
        .await
        .expect("failed to execute agy-ctl cli");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

struct EnvRestoreGuard(Vec<(String, Option<String>)>);

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, prev) in self.0.drain(..) {
            // SAFETY: callers hold ENV_LOCK for the lifetime of the guard.
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

fn set_scoped_env(vars: &[(&str, Option<&Path>)]) -> EnvRestoreGuard {
    let mut saved = Vec::with_capacity(vars.len());
    for &(k, val) in vars {
        saved.push((k.to_string(), std::env::var(k).ok()));
        // SAFETY: serialized via ENV_LOCK in caller.
        unsafe {
            match val {
                Some(p) => std::env::set_var(k, p),
                None => std::env::remove_var(k),
            }
        }
    }
    EnvRestoreGuard(saved)
}

#[tokio::test]
async fn per_device_focus_never_suppresses_remote_unread_or_unarchives() {
    let (_guard, paths) = temp_paths("focus-unread");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let cwd = paths.state_dir.display().to_string();

    // Create S1 and S2 via hub.sock, archive S1.
    let (c1, b1) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "S1" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let (c2, b2) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "S2" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c2, 201);
    let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

    let (arch_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/archive", s1.id),
        Some("{}"),
        &[],
    )
    .await;
    assert_eq!(arch_code, 200);

    // Side-effectful /activate endpoint is gone per R3.
    let (act_code, _) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/activate", s1.id),
        Some("{}"),
        &hdrs,
    )
    .await;
    assert!(matches!(act_code, 404 | 405));

    // Subscribe to remote SSE before triggering the turn on S2.
    let mut sse = connect_remote_sse(hub.remote_addr, "owner@example.com").await;

    // Remote client hydrates archived S1 and active S2 without /activate.
    let (g1, g1_body) = http_req_tcp(
        hub.remote_addr,
        "GET",
        &format!("/v1/sessions/{}", s1.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(g1, 200);
    let s1_detail: SessionDetailEnvelope = serde_json::from_str(&g1_body).unwrap();
    assert!(s1_detail.summary.lifecycle.is_archived());

    let (g2, _) = http_req_tcp(
        hub.remote_addr,
        "GET",
        &format!("/v1/sessions/{}", s2.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(g2, 200);

    // Trigger a turn on S2 and wait for SSE SessionUpsert showing completion + unread_done.
    let (p2, _) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s2.id),
        Some(r#"{"client_msg_id":"m-remote-1","text":"run turn"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p2, 202);

    let mut completed_seq = 0u64;
    for _ in 0..16 {
        let env = read_next_sse_envelope(&mut sse).await;
        if let HubPayload::SessionUpsert { session } = env.payload
            && session.id == s2.id
            && session.phase == SessionPhase::Idle
            && session.unread_done
        {
            completed_seq = session.last_completed_turn_seq;
            break;
        }
    }
    assert!(completed_seq > 0, "expected SSE SessionUpsert with unread_done == true");

    // Fetching S2 again does not suppress unread_done, and S1 stays Archived in bootstrap().
    let (g2_again, g2_again_body) = http_req_tcp(
        hub.remote_addr,
        "GET",
        &format!("/v1/sessions/{}", s2.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(g2_again, 200);
    let s2_again: SessionDetailEnvelope = serde_json::from_str(&g2_again_body).unwrap();
    assert!(s2_again.summary.unread_done);

    let (bs_code, bs_body) =
        http_req_tcp(hub.remote_addr, "GET", "/v1/bootstrap", None, &hdrs).await;
    assert_eq!(bs_code, 200);
    let bs: BootstrapResponse = serde_json::from_str(&bs_body).unwrap();
    let bs_s1 = bs.sessions.iter().find(|s| s.id == s1.id).unwrap();
    let bs_s2 = bs.sessions.iter().find(|s| s.id == s2.id).unwrap();
    assert!(bs_s1.lifecycle.is_archived());
    assert!(bs_s2.unread_done);

    // Explicit POST /v1/sessions/S2/read clears unread_done in response, SSE, and bootstrap().
    let (r_code, r_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/read", s2.id),
        Some(&json!({ "up_to_seq": completed_seq }).to_string()),
        &hdrs,
    )
    .await;
    assert_eq!(r_code, 200);
    let s2_read: SessionSummaryLite = serde_json::from_str(&r_body).unwrap();
    assert!(!s2_read.unread_done);

    let mut saw_cleared_sse = false;
    for _ in 0..8 {
        let env = read_next_sse_envelope(&mut sse).await;
        if let HubPayload::SessionUpsert { session } = env.payload
            && session.id == s2.id
            && !session.unread_done
        {
            saw_cleared_sse = true;
            break;
        }
    }
    assert!(saw_cleared_sse);

    let (_, bs2_body) =
        http_req_tcp(hub.remote_addr, "GET", "/v1/bootstrap", None, &hdrs).await;
    let bs2: BootstrapResponse = serde_json::from_str(&bs2_body).unwrap();
    assert!(!bs2.sessions.iter().find(|s| s.id == s2.id).unwrap().unread_done);

    drop(sse);
    hub.shutdown().await;
}

#[tokio::test]
async fn peer_token_survives_hub_restart_and_enforces_socket_scopes() {
    let (_guard, paths) = temp_paths("peer-restart");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let script = write_mock_acp_script(&paths.state_dir, "acp_bind.py", "acp-uuid-s1");
    let cwd = paths.state_dir.display().to_string();

    let (s1, s2, read_tok, org_tok) = {
        let hub1 = TestHub::start(&paths, ts.clone(), Some(script.clone())).await;

        let (c1, b1) = http_req_uds(
            &paths.sock_path,
            "POST",
            "/v1/sessions",
            Some(&json!({ "cwd": cwd, "title": "Peer Target" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(c1, 201);
        let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

        // Run one ACP prompt so acp-uuid-s1 is bound via live ACP worker.
        let (p1, _) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/prompt", s1.id),
            Some(r#"{"text":"bind acp uuid"}"#),
            &[],
        )
        .await;
        assert_eq!(p1, 202);
        for _ in 0..80 {
            let entry_done = {
                let meta = hub1.ctx.meta_store.read();
                let e = &meta.sessions[&s1.id];
                e.phase == SessionPhase::Idle && e.acp_session_id.as_deref() == Some("acp-uuid-s1")
            };
            if entry_done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            hub1.ctx.meta_store.read().sessions[&s1.id]
                .acp_session_id
                .as_deref(),
            Some("acp-uuid-s1")
        );

        let (c2, b2) = http_req_uds(
            &paths.sock_path,
            "POST",
            "/v1/sessions",
            Some(&json!({ "cwd": cwd, "title": "Organizer" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(c2, 201);
        let s2_init: SessionSummaryLite = serde_json::from_str(&b2).unwrap();
        let (cap_code, cap_body) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/capabilities", s2_init.id),
            Some(r#"{"organizer_triage":true}"#),
            &[],
        )
        .await;
        assert_eq!(cap_code, 200);
        let s2: SessionSummaryLite = serde_json::from_str(&cap_body).unwrap();
        assert!(s2.organizer_triage);

        let read_tok = hub1
            .ctx
            .peer_signer
            .mint(&PeerTokenClaims {
                sid: s1.id.clone(),
                acp_sid: Some("acp-uuid-s1".into()),
                scope: PeerScope::PeerRead,
                iat_ms: now_ms(),
            })
            .unwrap();
        let org_tok = hub1
            .ctx
            .peer_signer
            .mint(&PeerTokenClaims {
                sid: s2.id.clone(),
                acp_sid: None,
                scope: PeerScope::OrganizerTriage,
                iat_ms: now_ms(),
            })
            .unwrap();

        assert_eq!(
            fs::metadata(&paths.peer_hmac_key_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        hub1.shutdown().await;
        (s1, s2, read_tok, org_tok)
    };

    // Restart hub against same state_dir -> tokens minted before restart must validate!
    let hub2 = TestHub::start(&paths, ts, Some(script)).await;
    let read_auth = [("Authorization", format!("Bearer {read_tok}"))];
    let org_auth = [("Authorization", format!("Bearer {org_tok}"))];

    let (list_code, list_body) = http_req_uds(
        &paths.peers_sock_path,
        "GET",
        "/v1/peers?include_self=true",
        None,
        &[("Authorization", read_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(list_code, 200, "peers list body: {list_body}");
    let peers: Vec<PeerSessionView> = serde_json::from_str(&list_body).unwrap();
    assert!(peers.iter().any(|p| p.id == s1.id));
    assert!(peers.iter().any(|p| p.id == s2.id));

    let (get_code, get_body) = http_req_uds(
        &paths.peers_sock_path,
        "GET",
        "/v1/peers/acp-uuid-s1",
        None,
        &[("Authorization", read_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(get_code, 200, "peer get body: {get_body}");
    let peer_s1: PeerSessionView = serde_json::from_str(&get_body).unwrap();
    assert_eq!(peer_s1.id, s1.id);
    assert_eq!(peer_s1.acp_session_id.as_deref(), Some("acp-uuid-s1"));

    // PeerRead -> 403 on PATCH triage, 404 on DELETE and POST prompt on peers.sock.
    let (pr_triage, _) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s1.id),
        Some(r#"{"expected_triage_rev":1,"parked":true}"#),
        &[("Authorization", read_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(pr_triage, 403);

    let (pr_del, _) = http_req_uds(
        &paths.peers_sock_path,
        "DELETE",
        &format!("/v1/sessions/{}", s1.id),
        None,
        &[("Authorization", read_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(pr_del, 404);

    let (pr_prompt, _) = http_req_uds(
        &paths.peers_sock_path,
        "POST",
        &format!("/v1/sessions/{}/prompt", s1.id),
        Some(r#"{"text":"nope"}"#),
        &[("Authorization", read_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(pr_prompt, 404);

    // OrganizerTriage -> 200 on PATCH triage; stale expected_triage_rev -> 409 with latest summary.
    let (org_ok, org_ok_body) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s1.id),
        Some(r#"{"expected_triage_rev":1,"parked":true,"cluster":"ops"}"#),
        &[("Authorization", org_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(org_ok, 200, "organizer triage body: {org_ok_body}");
    let updated: SessionSummaryLite = serde_json::from_str(&org_ok_body).unwrap();
    assert_eq!(updated.triage.rev, 2);
    assert_eq!(updated.triage.cluster.as_deref(), Some("ops"));
    assert!(updated.lifecycle.is_parked());

    let (org_stale, org_stale_body) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s1.id),
        Some(r#"{"expected_triage_rev":1,"parked":false}"#),
        &[("Authorization", org_auth[0].1.as_str())],
    )
    .await;
    assert_eq!(org_stale, 409);
    let stale_latest: SessionSummaryLite = serde_json::from_str(&org_stale_body).unwrap();
    assert_eq!(stale_latest.triage.rev, 2);
    assert_eq!(stale_latest.triage.cluster.as_deref(), Some("ops"));

    // Spawn real `agy-ctl` CLI subprocesses across empty, PeerRead, and OrganizerTriage tokens.
    let (empty_ok, _, empty_err) =
        run_agy_ctl_cli(&paths.peers_sock_path, Some(""), &["peers", "list", "--json"]).await;
    assert!(!empty_ok, "empty AGY_PEER_TOKEN must reject peers list");
    assert!(empty_err.contains("AGY_PEER_TOKEN"), "stderr: {empty_err}");

    let (get_ok, get_out, get_err) = run_agy_ctl_cli(
        &paths.peers_sock_path,
        Some(&read_tok),
        &["peers", "get", "acp-uuid-s1", "--json"],
    )
    .await;
    assert!(get_ok, "agy-ctl peers get failed: {get_err}");
    let cli_peer: Value = serde_json::from_str(&get_out).expect("valid peer json");
    assert_eq!(cli_peer["acp_session_id"], "acp-uuid-s1");

    let (triage_ok, _, triage_err) = run_agy_ctl_cli(
        &paths.peers_sock_path,
        Some(&org_tok),
        &[
            "triage",
            "set",
            s1.id.as_str(),
            "--expected-rev",
            "2",
            "--parked",
            "false",
            "--cluster",
            "cli-triaged",
            "--json",
        ],
    )
    .await;
    assert!(triage_ok, "agy-ctl triage set failed: {triage_err}");

    let (d_code, d_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{}", s1.id),
        None,
        &[],
    )
    .await;
    assert_eq!(d_code, 200);
    let detail: SessionDetailEnvelope = serde_json::from_str(&d_body).unwrap();
    assert_eq!(detail.summary.triage.rev, 3);
    assert_eq!(detail.summary.triage.cluster.as_deref(), Some("cli-triaged"));
    assert!(!detail.summary.lifecycle.is_parked());

    hub2.shutdown().await;
}

#[tokio::test]
async fn triage_dag_r2_rules_and_triage_skips_jsonl_rewrite_across_restart() {
    let (_guard, paths) = temp_paths("triage-dag-r2");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let cwd = paths.state_dir.display().to_string();

    let (a, b, e_del) = {
        let hub1 = TestHub::start(&paths, ts.clone(), Some(PathBuf::new())).await;

        let create = |title: &str| {
            let sock = paths.sock_path.clone();
            let cwd = cwd.clone();
            let title = title.to_string();
            async move {
                let (code, body) = http_req_uds(
                    &sock,
                    "POST",
                    "/v1/sessions",
                    Some(&json!({ "cwd": cwd, "title": title }).to_string()),
                    &[],
                )
                .await;
                assert_eq!(code, 201);
                serde_json::from_str::<SessionSummaryLite>(&body).unwrap()
            }
        };

        let a = create("Sess A").await;
        let b = create("Sess B").await;
        let c_failed = create("Sess C Failed").await;
        let d_aborted = create("Sess D Aborted").await;
        let e_del = create("Sess E Delete").await;

        // Complete a turn on A, B, and E so they are Active Idle with message_count > 0.
        for sid in [&a.id, &b.id, &e_del.id] {
            let (pc, _) = http_req_uds(
                &paths.sock_path,
                "POST",
                &format!("/v1/sessions/{sid}/prompt"),
                Some(r#"{"text":"seed message"}"#),
                &[],
            )
            .await;
            assert_eq!(pc, 202);
        }
        tokio::time::sleep(Duration::from_millis(160)).await;
        for sid in [&a.id, &b.id, &e_del.id] {
            let (_, gb) =
                http_req_uds(&paths.sock_path, "GET", &format!("/v1/sessions/{sid}"), None, &[])
                    .await;
            let env: SessionDetailEnvelope = serde_json::from_str(&gb).unwrap();
            assert_eq!(env.summary.phase, SessionPhase::Idle);
            assert!(env.summary.message_count > 0);
        }

        // Transition D -> Aborted via cancel, and C -> Failed via missing ACP binary spawn.
        let (pd, _) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/prompt", d_aborted.id),
            Some(r#"{"text":"cancel me"}"#),
            &[],
        )
        .await;
        assert_eq!(pd, 202);
        let (cd, cb) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/cancel", d_aborted.id),
            Some("{}"),
            &[],
        )
        .await;
        assert_eq!(cd, 200);
        assert_eq!(
            serde_json::from_str::<SessionSummaryLite>(&cb).unwrap().phase,
            SessionPhase::Aborted
        );

        {
            let mut meta = hub1.ctx.meta_store.write();
            meta.sessions.get_mut(&c_failed.id).unwrap().phase = SessionPhase::Failed;
        }

        // Record transcripts/sess-1.jsonl mtime and contents before triage PATCH.
        let jsonl_path = paths.state_dir.join("transcripts").join(format!("{}.jsonl", a.id));
        let before_mtime = fs::metadata(&jsonl_path).unwrap().modified().unwrap();
        let before_bytes = fs::read(&jsonl_path).unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;

        // R2: Linking A -> B (Active Idle with message_count > 0) succeeds (200) and leaves JSONL untouched.
        let link_ab = PatchTriageRequest {
            expected_triage_rev: 1,
            parked: Some(true),
            cluster: Some(Some("dag-r2".into())),
            waiting_on: Some(BTreeSet::from([b.id.clone()])),
            heavy_next: None,
            disposition: None,
        };
        let (t1_code, t1_body) = http_req_uds(
            &paths.sock_path,
            "PATCH",
            &format!("/v1/sessions/{}/triage", a.id),
            Some(&serde_json::to_string(&link_ab).unwrap()),
            &[],
        )
        .await;
        assert_eq!(t1_code, 200, "R2 link body: {t1_body}");
        let a_t1: SessionSummaryLite = serde_json::from_str(&t1_body).unwrap();
        assert_eq!(a_t1.bucket, Some(TriageBucket::Parked));

        let after_mtime = fs::metadata(&jsonl_path).unwrap().modified().unwrap();
        let after_bytes = fs::read(&jsonl_path).unwrap();
        assert_eq!(before_mtime, after_mtime, "triage PATCH must not rewrite JSONL");
        assert_eq!(before_bytes, after_bytes);

        // Cycle A -> B -> A returns 422.
        let (cyc_code, cyc_body) = http_req_uds(
            &paths.sock_path,
            "PATCH",
            &format!("/v1/sessions/{}/triage", b.id),
            Some(
                &serde_json::to_string(&PatchTriageRequest {
                    expected_triage_rev: 1,
                    parked: None,
                    cluster: None,
                    waiting_on: Some(BTreeSet::from([a.id.clone()])),
                    heavy_next: None,
                    disposition: None,
                })
                .unwrap(),
            ),
            &[],
        )
        .await;
        assert_eq!(cyc_code, 422);
        assert!(cyc_body.contains("cycle"));

        // Failed and Aborted targets return 422.
        for bad_target in [&c_failed.id, &d_aborted.id] {
            let (bad_code, _) = http_req_uds(
                &paths.sock_path,
                "PATCH",
                &format!("/v1/sessions/{}/triage", a.id),
                Some(
                    &serde_json::to_string(&PatchTriageRequest {
                        expected_triage_rev: 2,
                        parked: None,
                        cluster: None,
                        waiting_on: Some(BTreeSet::from([bad_target.clone()])),
                        heavy_next: None,
                        disposition: None,
                    })
                    .unwrap(),
                ),
                &[],
            )
            .await;
            assert_eq!(bad_code, 422);
        }

        // Archiving B unparks A with 0 ACP prompts.
        let a_msgs_before = a_t1.message_count;
        let (arch_b, _) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/archive", b.id),
            Some("{}"),
            &[],
        )
        .await;
        assert_eq!(arch_b, 200);

        let (_, a_after_arch_body) = http_req_uds(
            &paths.sock_path,
            "GET",
            &format!("/v1/sessions/{}", a.id),
            None,
            &[],
        )
        .await;
        let a_after_arch: SessionDetailEnvelope =
            serde_json::from_str(&a_after_arch_body).unwrap();
        assert!(!a_after_arch.summary.lifecycle.is_parked());
        assert!(a_after_arch.summary.triage.waiting_on.is_empty());
        assert_eq!(
            a_after_arch.summary.triage.alert,
            Some(TriageAlert::UnblockedBy {
                session_id: b.id.clone()
            })
        );
        assert_eq!(a_after_arch.summary.bucket, Some(TriageBucket::NeedsDecision));
        assert_eq!(a_after_arch.summary.phase, SessionPhase::Idle);
        assert_eq!(a_after_arch.summary.message_count, a_msgs_before);

        // Deleting E also unparks parked A with 0 ACP prompts.
        let (link_ae, _) = http_req_uds(
            &paths.sock_path,
            "PATCH",
            &format!("/v1/sessions/{}/triage", a.id),
            Some(
                &serde_json::to_string(&PatchTriageRequest {
                    expected_triage_rev: a_after_arch.summary.triage.rev,
                    parked: Some(true),
                    cluster: None,
                    waiting_on: Some(BTreeSet::from([e_del.id.clone()])),
                    heavy_next: None,
                    disposition: None,
                })
                .unwrap(),
            ),
            &[],
        )
        .await;
        assert_eq!(link_ae, 200);

        let (del_e, _) = http_req_uds(
            &paths.sock_path,
            "DELETE",
            &format!("/v1/sessions/{}", e_del.id),
            None,
            &[],
        )
        .await;
        assert_eq!(del_e, 200);

        let (_, a_after_del_body) = http_req_uds(
            &paths.sock_path,
            "GET",
            &format!("/v1/sessions/{}", a.id),
            None,
            &[],
        )
        .await;
        let a_after_del: SessionDetailEnvelope = serde_json::from_str(&a_after_del_body).unwrap();
        assert!(!a_after_del.summary.lifecycle.is_parked());
        assert_eq!(
            a_after_del.summary.triage.alert,
            Some(TriageAlert::UnblockedBy {
                session_id: e_del.id.clone()
            })
        );
        assert_eq!(a_after_del.summary.phase, SessionPhase::Idle);
        assert_eq!(a_after_del.summary.message_count, a_msgs_before);
        assert_eq!(before_mtime, fs::metadata(&jsonl_path).unwrap().modified().unwrap());

        hub1.shutdown().await;
        (a, b, e_del)
    };

    // Restart hub and verify A's triage + transcript survived restart.
    let hub2 = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let (get_code, get_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{}", a.id),
        None,
        &[],
    )
    .await;
    assert_eq!(get_code, 200);
    let restarted: SessionDetailEnvelope = serde_json::from_str(&get_body).unwrap();
    assert_eq!(restarted.summary.triage.cluster.as_deref(), Some("dag-r2"));
    assert_eq!(
        restarted.summary.triage.alert,
        Some(TriageAlert::UnblockedBy {
            session_id: e_del.id
        })
    );
    assert!(!restarted.messages.is_empty());
    let (_, b_after_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{}", b.id),
        None,
        &[],
    )
    .await;
    assert!(
        serde_json::from_str::<SessionDetailEnvelope>(&b_after_body)
            .unwrap()
            .summary
            .lifecycle
            .is_archived()
    );
    hub2.shutdown().await;
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn remote_tcp_isolation_disk_cache_six_files_and_btw_prompt() {
    let _env_lock = ENV_LOCK.lock().unwrap();
    let (_guard, paths) = temp_paths("remote-6files-btw");
    let root = paths.state_dir.parent().unwrap();
    let home = root.join("home");
    let diag_home = root.join("diag-home");
    let wd_home = root.join("wd-home");
    let cid = "11111111-2222-3333-4444-666666666666";
    let brain = home.join(".gemini/antigravity/brain").join(cid);
    let sys_margin = brain.join(".system_generated/margin");
    let sys_logs = brain.join(".system_generated/logs");
    fs::create_dir_all(&sys_margin).unwrap();
    fs::create_dir_all(&sys_logs).unwrap();
    fs::create_dir_all(diag_home.join("pending")).unwrap();
    fs::create_dir_all(wd_home.join("sessions")).unwrap();

    let _env_guard = set_scoped_env(&[
        ("HOME", Some(&home)),
        ("AGY_DIAGNOSTICS_HOME", Some(&diag_home)),
        ("AGY_WATCHDOG_HOME", Some(&wd_home)),
    ]);

    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let script = write_mock_acp_script(&paths.state_dir, "acp_6files.py", cid);
    let hub = TestHub::start(&paths, ts.clone(), Some(script)).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let cwd = paths.state_dir.display().to_string();

    // 1. Remote TCP isolation checks.
    assert_eq!(
        http_req_tcp(
            hub.remote_addr,
            "GET",
            "/v1/health",
            None,
            &[
                ("Tailscale-User-Login", "owner@example.com"),
                ("Tailscale-Funnel-Request", "true"),
            ],
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(
            hub.remote_addr,
            "GET",
            "/v1/health",
            None,
            &[("Tailscale-User-Login", "attacker@example.com")],
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(
            hub.remote_addr,
            "POST",
            "/v1/sessions",
            Some(&json!({ "cwd": cwd, "organizer_triage": true }).to_string()),
            &hdrs,
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http_req_tcp(hub.remote_addr, "GET", "/v1/peers", None, &hdrs)
            .await
            .0,
        404,
        "expected 404 on remote GET /v1/peers"
    );
    let calls_before = ts.whois_call_count();
    assert_eq!(
        http_req_tcp(hub.remote_addr, "GET", "/v1/health", None, &hdrs)
            .await
            .0,
        200
    );
    assert_eq!(ts.whois_call_count(), calls_before + 1);

    ts.set_whois_override(Some(Ok("other@example.com".into())));
    assert_eq!(
        http_req_tcp(hub.remote_addr, "GET", "/v1/health", None, &hdrs)
            .await
            .0,
        403
    );
    ts.set_whois_override(None);

    // 2. Create S1, bind ACP cid via prompt turn, and test all 6 DiskCache inputs via GET /margin.
    let (c1, b1) = http_req_tcp(
        hub.remote_addr,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Six Inputs" }).to_string()),
        &hdrs,
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let (p1, _) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s1.id),
        Some(r#"{"text":"bind cid"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(p1, 202);
    for _ in 0..80 {
        let ready = {
            let meta = hub.ctx.meta_store.read();
            let e = &meta.sessions[&s1.id];
            e.phase == SessionPhase::Idle && e.acp_session_id.as_deref() == Some(cid)
        };
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let margin_path = format!("/v1/sessions/{}/margin", s1.id);
    let (m0_code, m0_body) =
        http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    assert_eq!(m0_code, 200);
    let m0: MarginSummary = serde_json::from_str(&m0_body).unwrap();
    assert_eq!(m0.wants, None);
    let mut expected_misses = hub.ctx.disk_cache.stats().margin_misses;
    let hits_before = hub.ctx.disk_cache.stats().margin_hits;

    // Repeated call hits DiskCache within 5s TTL.
    assert_eq!(
        http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs)
            .await
            .0,
        200
    );
    assert_eq!(hub.ctx.disk_cache.stats().margin_hits, hits_before + 1);

    // Input 1: intent.json
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        sys_margin.join("intent.json"),
        r#"{"wants":"verify 6-file cache","take":{"stance":"fine","label":"clear"}}"#,
    )
    .unwrap();
    let (_, b_i1) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i1: MarginSummary = serde_json::from_str(&b_i1).unwrap();
    assert_eq!(m_i1.wants.as_deref(), Some("verify 6-file cache"));
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // Input 2: topics.json
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        sys_margin.join("topics.json"),
        r#"{"topic":"cache-bust","topics":["cache-bust"]}"#,
    )
    .unwrap();
    let (_, b_i2) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i2: MarginSummary = serde_json::from_str(&b_i2).unwrap();
    assert_eq!(m_i2.topic.as_deref(), Some("cache-bust"));
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // Input 3: outcome.json
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        sys_margin.join("outcome.json"),
        r#"{"kind":"verified","label":"all green"}"#,
    )
    .unwrap();
    let (_, b_i3) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i3: MarginSummary = serde_json::from_str(&b_i3).unwrap();
    assert_eq!(m_i3.outcome_label.as_deref(), Some("all green"));
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // Input 4: .system_generated/logs/transcript.jsonl
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        sys_logs.join("transcript.jsonl"),
        r#"{"tool_calls":[{"name":"read_file","args":{"Path":"/tmp/sample.rs"}}]}"#,
    )
    .unwrap();
    let (_, b_i4) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i4: MarginSummary = serde_json::from_str(&b_i4).unwrap();
    assert!(m_i4.used_counts.values().any(|&v| v > 0));
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // Input 5: <AGY_DIAGNOSTICS_HOME>/pending/<cid>.json
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        diag_home.join("pending").join(format!("{cid}.json")),
        r#"{"diag_enabled":true,"diag_ok":false,"diag_errors":2,"active_unfixed":{"a.rs":"e1","b.rs":"e2"}}"#,
    )
    .unwrap();
    let (_, b_i5) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i5: MarginSummary = serde_json::from_str(&b_i5).unwrap();
    assert!(!m_i5.diag_ok);
    assert_eq!(m_i5.diag_errors, 2);
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // Input 6: <AGY_WATCHDOG_HOME>/sessions/<cid>.json
    tokio::time::sleep(Duration::from_millis(10)).await;
    fs::write(
        wd_home.join("sessions").join(format!("{cid}.json")),
        r#"{"ok":false,"alert":"stall detected","fullyIdle":false}"#,
    )
    .unwrap();
    let (_, b_i6) = http_req_tcp(hub.remote_addr, "GET", &margin_path, None, &hdrs).await;
    let m_i6: MarginSummary = serde_json::from_str(&b_i6).unwrap();
    assert!(!m_i6.watchdog_ok);
    assert_eq!(m_i6.watchdog_alert.as_deref(), Some("stall detected"));
    expected_misses += 1;
    assert_eq!(hub.ctx.disk_cache.stats().margin_misses, expected_misses);

    // 3. POST /v1/sessions/{id}/btw accepts BtwActionRequest::Prompt and emits BtwUpdated.
    let btw_req = BtwActionRequest::Prompt {
        tab_id: "btw-1".into(),
        text: "side note".into(),
        attachments: Vec::new(),
    };
    let (btw_code, btw_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/btw", s1.id),
        Some(&serde_json::to_string(&btw_req).unwrap()),
        &hdrs,
    )
    .await;
    assert_eq!(btw_code, 200);
    let btw_resp: BtwActionResponse = serde_json::from_str(&btw_body).unwrap();
    assert_eq!(btw_resp.tabs[0].messages.len(), 2);
    assert_eq!(btw_resp.tabs[0].messages[0].text, "side note");
    assert_eq!(btw_resp.tabs[0].messages[1].text, "[/btw] side note");
    assert!(hub.ctx.meta_store.read().replay.iter().any(|env| {
        matches!(
            &env.payload,
            HubPayload::BtwUpdated { session_id, tabs, .. }
                if session_id == s1.id.as_str() && tabs[0].messages.len() == 2
        )
    }));

    // 4. DELETE /v1/sessions/{id}?expected_rev=<u64>&only_if_empty=true CAS 200 vs 409.
    let (_, blank_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd }).to_string()),
        &hdrs,
    )
    .await;
    let s_blank: SessionSummaryLite = serde_json::from_str(&blank_body).unwrap();

    // Rev mismatch -> 409.
    let (del_bad_rev, _) = http_req_tcp(
        hub.remote_addr,
        "DELETE",
        &format!("/v1/sessions/{}?expected_rev=999&only_if_empty=true", s_blank.id),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(del_bad_rev, 409);

    // Matching rev + empty -> 200.
    let (del_ok, _) = http_req_tcp(
        hub.remote_addr,
        "DELETE",
        &format!(
            "/v1/sessions/{}?expected_rev={}&only_if_empty=true",
            s_blank.id, s_blank.rev
        ),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(del_ok, 200);

    // Non-empty S1 with only_if_empty=true -> 409 even with current rev.
    let s1_rev = hub.ctx.meta_store.read().sessions[&s1.id].rev;
    let (del_nonempty, nonempty_body) = http_req_tcp(
        hub.remote_addr,
        "DELETE",
        &format!(
            "/v1/sessions/{}?expected_rev={}&only_if_empty=true",
            s1.id, s1_rev
        ),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(del_nonempty, 409);
    assert!(nonempty_body.contains("session_not_empty"));

    // Plain DELETE with current rev (without only_if_empty) -> 200.
    let (del_s1_ok, _) = http_req_tcp(
        hub.remote_addr,
        "DELETE",
        &format!("/v1/sessions/{}?expected_rev={}", s1.id, s1_rev),
        None,
        &hdrs,
    )
    .await;
    assert_eq!(del_s1_ok, 200);

    hub.shutdown().await;
}

#[tokio::test]
async fn cross_restart_unread_done_and_mark_read_epoch_seq_reset() {
    let (_guard, paths) = temp_paths("cross-restart-unread");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let cwd = paths.state_dir.display().to_string();

    let (s_read_id, epoch1, epoch1_snapshot_seq) = {
        let hub1 = TestHub::start(&paths, ts.clone(), Some(PathBuf::new())).await;

        let (c_code, c_body) = http_req_uds(
            &paths.sock_path,
            "POST",
            "/v1/sessions",
            Some(&json!({ "cwd": cwd, "title": "Read Epoch" }).to_string()),
            &[],
        )
        .await;
        assert_eq!(c_code, 201);
        let s_read: SessionSummaryLite = serde_json::from_str(&c_body).unwrap();

        // Run multiple turns in Epoch 1 so snapshot_seq climbs well above Epoch 2's initial seq.
        let mut prev_turn_seq = 0u64;
        for turn_idx in 1..=4 {
            let (p_code, _) = http_req_uds(
                &paths.sock_path,
                "POST",
                &format!("/v1/sessions/{}/prompt", s_read.id),
                Some(&json!({ "text": format!("epoch1 turn {turn_idx}") }).to_string()),
                &[],
            )
            .await;
            assert_eq!(p_code, 202);

            let mut done = false;
            for _ in 0..80 {
                let (_, g_body) = http_req_uds(
                    &paths.sock_path,
                    "GET",
                    &format!("/v1/sessions/{}", s_read.id),
                    None,
                    &[],
                )
                .await;
                let detail: SessionDetailEnvelope = serde_json::from_str(&g_body).unwrap();
                if detail.summary.phase == SessionPhase::Idle
                    && detail.summary.last_completed_turn_seq > prev_turn_seq
                {
                    prev_turn_seq = detail.summary.last_completed_turn_seq;
                    done = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(done, "epoch 1 turn {turn_idx} did not complete in time");
        }

        let (g1_code, g1_body) = http_req_uds(
            &paths.sock_path,
            "GET",
            &format!("/v1/sessions/{}", s_read.id),
            None,
            &[],
        )
        .await;
        assert_eq!(g1_code, 200);
        let detail1: SessionDetailEnvelope = serde_json::from_str(&g1_body).unwrap();
        assert!(detail1.summary.unread_done);
        assert_eq!(detail1.summary.bucket, Some(TriageBucket::NeedsDecision));
        assert!(detail1.snapshot_seq >= 10, "expected high epoch1 snapshot_seq, got {}", detail1.snapshot_seq);

        let (r1_code, r1_body) = http_req_uds(
            &paths.sock_path,
            "POST",
            &format!("/v1/sessions/{}/read", s_read.id),
            Some(&json!({ "up_to_seq": detail1.snapshot_seq }).to_string()),
            &[],
        )
        .await;
        assert_eq!(r1_code, 200);
        let read1: SessionSummaryLite = serde_json::from_str(&r1_body).unwrap();
        assert!(!read1.unread_done);
        assert_eq!(read1.bucket, Some(TriageBucket::Idle));

        let epoch1 = detail1.hub_epoch;
        let snap1 = detail1.snapshot_seq;
        hub1.shutdown().await;
        (s_read.id, epoch1, snap1)
    };

    // Restart hub on the same state_dir (Epoch 2: hub_epoch increments, seq restarts low).
    let hub2 = TestHub::start(&paths, ts, Some(PathBuf::new())).await;

    let (p2_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{s_read_id}/prompt"),
        Some(r#"{"text":"epoch2 turn 1"}"#),
        &[],
    )
    .await;
    assert_eq!(p2_code, 202);

    let mut epoch2_detail: Option<SessionDetailEnvelope> = None;
    for _ in 0..80 {
        let (_, g2_body) = http_req_uds(
            &paths.sock_path,
            "GET",
            &format!("/v1/sessions/{s_read_id}"),
            None,
            &[],
        )
        .await;
        let detail: SessionDetailEnvelope = serde_json::from_str(&g2_body).unwrap();
        if detail.summary.phase == SessionPhase::Idle && detail.summary.last_completed_turn_seq > 0 {
            epoch2_detail = Some(detail);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let detail2 = epoch2_detail.expect("epoch 2 turn did not complete in time");
    assert!(detail2.hub_epoch > epoch1);
    assert!(
        detail2.snapshot_seq < epoch1_snapshot_seq,
        "expected epoch 2 seq ({}) < epoch 1 last_read_seq ({epoch1_snapshot_seq})",
        detail2.snapshot_seq
    );
    assert!(detail2.summary.unread_done);
    assert_eq!(detail2.summary.bucket, Some(TriageBucket::NeedsDecision));

    let (bs_code, bs_body) = http_req_uds(&paths.sock_path, "GET", "/v1/bootstrap", None, &[]).await;
    assert_eq!(bs_code, 200);
    let bs: BootstrapResponse = serde_json::from_str(&bs_body).unwrap();
    let bs_entry = bs.sessions.iter().find(|s| s.id == s_read_id).unwrap();
    assert!(bs_entry.unread_done);
    assert_eq!(bs_entry.bucket, Some(TriageBucket::NeedsDecision));

    // Mark read using Epoch 2's lower snapshot_seq.
    let (r2_code, r2_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{s_read_id}/read"),
        Some(&json!({ "up_to_seq": detail2.snapshot_seq }).to_string()),
        &[],
    )
    .await;
    assert_eq!(r2_code, 200);
    let read2: SessionSummaryLite = serde_json::from_str(&r2_body).unwrap();
    assert!(!read2.unread_done);
    assert_eq!(read2.bucket, Some(TriageBucket::Idle));

    let (_, g2_after_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{s_read_id}"),
        None,
        &[],
    )
    .await;
    let detail2_after: SessionDetailEnvelope = serde_json::from_str(&g2_after_body).unwrap();
    assert!(!detail2_after.summary.unread_done);
    assert_eq!(detail2_after.summary.bucket, Some(TriageBucket::Idle));

    let (_, bs2_body) = http_req_uds(&paths.sock_path, "GET", "/v1/bootstrap", None, &[]).await;
    let bs2: BootstrapResponse = serde_json::from_str(&bs2_body).unwrap();
    let bs2_entry = bs2.sessions.iter().find(|s| s.id == s_read_id).unwrap();
    assert!(!bs2_entry.unread_done);
    assert_eq!(bs2_entry.bucket, Some(TriageBucket::Idle));

    hub2.shutdown().await;
}

#[tokio::test]
async fn live_organizer_revocation_deleted_token_and_cli_token_preserved() {
    let (_guard, paths) = temp_paths("live-revoke");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let cwd = paths.state_dir.display().to_string();

    let (_, org_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Org", "organizer_triage": true }).to_string()),
        &[],
    )
    .await;
    let s_org: SessionSummaryLite = serde_json::from_str(&org_body).unwrap();

    let (_, tgt_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Target" }).to_string()),
        &[],
    )
    .await;
    let s_tgt: SessionSummaryLite = serde_json::from_str(&tgt_body).unwrap();

    let sess_tok = hub
        .ctx
        .peer_signer
        .mint(&PeerTokenClaims {
            sid: s_org.id.clone(),
            acp_sid: None,
            scope: PeerScope::OrganizerTriage,
            iat_ms: now_ms(),
        })
        .unwrap();
    let cli_tok = hub
        .ctx
        .peer_signer
        .mint(&PeerTokenClaims {
            sid: "operator-cli".into(),
            acp_sid: None,
            scope: PeerScope::OrganizerTriage,
            iat_ms: now_ms(),
        })
        .unwrap();
    let sess_hdr = format!("Bearer {sess_tok}");
    let cli_hdr = format!("Bearer {cli_tok}");

    // Initially allowed for both session-bound and CLI organizer tokens.
    let (ok_code, ok_body) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s_tgt.id),
        Some(r#"{"expected_triage_rev":1,"cluster":"alpha"}"#),
        &[("Authorization", sess_hdr.as_str())],
    )
    .await;
    assert_eq!(ok_code, 200);
    let tgt_v2: SessionSummaryLite = serde_json::from_str(&ok_body).unwrap();

    // Revoke organizer_triage live -> session-bound token immediately receives 403.
    let (cap_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/capabilities", s_org.id),
        Some(r#"{"organizer_triage":false}"#),
        &[],
    )
    .await;
    assert_eq!(cap_code, 200);

    let (revoked_code, _) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s_tgt.id),
        Some(&json!({"expected_triage_rev": tgt_v2.triage.rev, "cluster": "beta"}).to_string()),
        &[("Authorization", sess_hdr.as_str())],
    )
    .await;
    assert_eq!(revoked_code, 403);

    // Non-session CLI mint-token continues to work.
    let (cli_code, cli_body) = http_req_uds(
        &paths.peers_sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", s_tgt.id),
        Some(&json!({"expected_triage_rev": tgt_v2.triage.rev, "cluster": "beta"}).to_string()),
        &[("Authorization", cli_hdr.as_str())],
    )
    .await;
    assert_eq!(cli_code, 200);
    let tgt_v3: SessionSummaryLite = serde_json::from_str(&cli_body).unwrap();
    assert_eq!(tgt_v3.triage.cluster.as_deref(), Some("beta"));

    // Deleting the caller session immediately invalidates its session-bound token (401).
    let (del_code, _) = http_req_uds(
        &paths.sock_path,
        "DELETE",
        &format!("/v1/sessions/{}", s_org.id),
        None,
        &[],
    )
    .await;
    assert_eq!(del_code, 200);
    let (gone_code, _) = http_req_uds(
        &paths.peers_sock_path,
        "GET",
        "/v1/peers",
        None,
        &[("Authorization", sess_hdr.as_str())],
    )
    .await;
    assert_eq!(gone_code, 401);

    hub.shutdown().await;
}

#[tokio::test]
async fn idempotent_cancel_turn_on_idle_and_archived_without_blocker_failed() {
    let (_guard, paths) = temp_paths("idempotent-cancel");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let cwd = paths.state_dir.display().to_string();

    let (_, blk_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Blocker" }).to_string()),
        &[],
    )
    .await;
    let blk: SessionSummaryLite = serde_json::from_str(&blk_body).unwrap();

    let (_, dep_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Dep" }).to_string()),
        &[],
    )
    .await;
    let dep: SessionSummaryLite = serde_json::from_str(&dep_body).unwrap();

    let (patch_code, _) = http_req_uds(
        &paths.sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/triage", dep.id),
        Some(
            &json!({
                "expected_triage_rev": dep.triage.rev,
                "parked": true,
                "waiting_on": [blk.id]
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(patch_code, 200);

    // Cancel on Idle blocker -> idempotent 200 OK, remains Idle, does NOT emit BlockerFailed.
    let (c1_code, c1_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/cancel", blk.id),
        None,
        &[],
    )
    .await;
    assert_eq!(c1_code, 200);
    let c1: SessionSummaryLite = serde_json::from_str(&c1_body).unwrap();
    assert_eq!(c1.phase, SessionPhase::Idle);

    let dep_after = hub.ctx.meta_store.read().to_summary_lite(&dep.id).unwrap();
    assert!(dep_after.lifecycle.is_parked());
    assert_eq!(dep_after.triage.alert, None);

    // Archive blk, then cancel -> idempotent 200 OK, phase remains Idle (not Aborted).
    let (arch_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/archive", blk.id),
        None,
        &[],
    )
    .await;
    assert_eq!(arch_code, 200);

    let (c2_code, c2_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/cancel", blk.id),
        None,
        &[],
    )
    .await;
    assert_eq!(c2_code, 200);
    let c2: SessionSummaryLite = serde_json::from_str(&c2_body).unwrap();
    assert!(c2.lifecycle.is_archived());
    assert_eq!(c2.phase, SessionPhase::Idle);

    hub.shutdown().await;
}

#[tokio::test]
async fn graceful_shutdown_closes_open_sse_and_flushes_sessions_meta() {
    let (_guard, paths) = temp_paths("shutdown-sse");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let ctx = AppContext::new(&paths, ts, Duration::from_secs(300), false).unwrap();
    let standalone = bind_standalone_uds(&paths).unwrap();
    let hub_listener = PeerCredUnixListener::from_std(standalone.hub_listener).unwrap();
    let app = build_operator_unix_router(ctx.clone());
    let mut rx = ctx.shutdown_tx.subscribe();
    let server = tokio::spawn(async move {
        let _ = axum::serve(hub_listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
    });

    let mut sse_stream = UnixStream::connect(&paths.sock_path).await.unwrap();
    sse_stream
        .write_all(b"GET /v1/events HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n")
        .await
        .unwrap();
    let mut header_buf = [0u8; 256];
    let n = tokio::time::timeout(Duration::from_secs(2), sse_stream.read(&mut header_buf))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&header_buf[..n]).contains("200 OK"));

    // Create a session then apply an unflushed debounced metadata mutation.
    let (c_code, c_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": paths.state_dir.display().to_string(), "title": "Before" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c_code, 201);
    let sess: SessionSummaryLite = serde_json::from_str(&c_body).unwrap();
    {
        let mut meta = ctx.meta_store.write();
        meta.sessions.get_mut(&sess.id).unwrap().title = "FlushedOnShutdown".into();
        meta.mark_dirty(false);
    }

    let _ = ctx.shutdown_tx.send(true);
    let mut tail = Vec::new();
    let eof_res = tokio::time::timeout(Duration::from_secs(2), sse_stream.read_to_end(&mut tail)).await;
    assert!(eof_res.is_ok(), "SSE stream must close cleanly on shutdown");

    agy_hub::shutdown_servers_and_flush(&ctx, vec![server]).await;
    assert!(!paths.sock_path.exists());

    let meta_raw = fs::read_to_string(paths.state_dir.join("sessions-meta.json")).unwrap();
    assert!(
        meta_raw.contains("FlushedOnShutdown"),
        "expected debounced mutation flushed on shutdown, got: {meta_raw}"
    );
}

#[tokio::test]
async fn repo_local_auto_worktree_exclude_and_no_leak_on_invalid_parent_404() {
    let (_guard, paths) = temp_paths("wt-local");
    let repo = paths.state_dir.join("demo-repo");
    fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-m", "init"]);

    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;

    // 1. Valid auto_worktree_slug inside standard git repo creates <repo>/.worktrees/<slug> and excludes .worktrees/.
    let (ok_code, ok_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(
            &json!({
                "cwd": repo.display().to_string(),
                "auto_worktree_slug": "wt-feat"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(ok_code, 201, "create worktree failed: {ok_body}");
    let created: SessionSummaryLite = serde_json::from_str(&ok_body).unwrap();
    let expected_wt = repo.join(".worktrees/wt-feat");
    assert_eq!(PathBuf::from(&created.cwd), fs::canonicalize(&expected_wt).unwrap());
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.lines().any(|l| l.trim() == ".worktrees/"),
        "expected .worktrees/ in info/exclude, got:\n{exclude}"
    );

    // 2. Invalid parent_id returns 404 without creating a worktree, branch, or transcript file.
    let (bad_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(
            &json!({
                "cwd": repo.display().to_string(),
                "auto_worktree_slug": "wt-bad",
                "parent_id": "sess-does-not-exist"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(bad_code, 404);
    assert!(!repo.join(".worktrees/wt-bad").exists());
    let branch_exists = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--verify", "refs/heads/wt-bad"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!branch_exists, "branch wt-bad must not be created on 404");

    // 3. btw SelectTab and PromoteTab return 404 when tab_id is absent.
    let (sel_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", created.id),
        Some(&serde_json::to_string(&BtwActionRequest::SelectTab { tab_id: "missing".into() }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(sel_code, 404);
    let (prom_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", created.id),
        Some(&serde_json::to_string(&BtwActionRequest::PromoteTab { tab_id: "missing".into() }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(prom_code, 404);

    hub.shutdown().await;
}

async fn connect_uds_sse(sock: &Path, since: Option<&str>) -> BufReader<UnixStream> {
    let mut s = UnixStream::connect(sock).await.unwrap();
    let path = match since {
        Some(c) => format!("/v1/events?since={c}"),
        None => "/v1/events".to_string(),
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(s);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    assert!(
        status_line.contains("200"),
        "expected 200 on UDS SSE connect, got: {status_line}"
    );
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }
    reader
}

async fn connect_remote_sse_since(
    addr: SocketAddr,
    login: &str,
    since: Option<&str>,
) -> BufReader<TcpStream> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let path = match since {
        Some(c) => format!("/v1/events?since={c}"),
        None => "/v1/events".to_string(),
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nTailscale-User-Login: {login}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(s);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    assert!(
        status_line.contains("200"),
        "expected 200 on remote SSE connect, got: {status_line}"
    );
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }
    reader
}

async fn read_next_sse_env_generic<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> HubEnvelope {
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out waiting for SSE event")
            .unwrap();
        assert!(n > 0, "SSE stream closed unexpectedly");
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(payload) = trimmed.strip_prefix("data:") {
            let json_str = payload.trim();
            return serde_json::from_str::<HubEnvelope>(json_str)
                .unwrap_or_else(|e| panic!("invalid SSE json '{json_str}': {e}"));
        }
    }
}

#[tokio::test]
async fn session_detail_pagination_walks_backward_and_rejects_invalid_params() {
    let (_guard, paths) = temp_paths("pagination");
    let proj = paths.state_dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;

    let (code, body) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": proj.display().to_string(), "title": "Paged" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let sess: SessionSummaryLite = serde_json::from_str(&body).unwrap();

    let msgs: Vec<agy_protocol::session::ChatMessage> = (1..=7)
        .map(|i| agy_protocol::session::ChatMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 1 {
                agy_protocol::session::MessageRole::User
            } else {
                agy_protocol::session::MessageRole::Assistant
            },
            text: format!("msg {i}"),
            thought: None,
            created_at_ms: i as u64 * 10,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        })
        .collect();
    hub.ctx
        .transcript_store
        .append_messages(&sess.id, &msgs)
        .await
        .unwrap();

    // Unpaginated returns full history.
    let (full_code, full_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{}", sess.id),
        None,
        &[],
    )
    .await;
    assert_eq!(full_code, 200);
    let full: SessionDetailEnvelope = serde_json::from_str(&full_body).unwrap();
    assert!(!full.has_older);
    assert_eq!(full.total_messages, 7);
    assert_eq!(full.messages.len(), 7);

    // Backward walk with limit=3 has zero gaps or duplicates.
    let mut collected: Vec<String> = Vec::new();
    let mut before_id: Option<String> = None;
    let mut steps = 0;
    loop {
        let query = match before_id.as_deref() {
            Some(bid) => format!("/v1/sessions/{}?limit=3&before_id={bid}", sess.id),
            None => format!("/v1/sessions/{}?limit=3", sess.id),
        };
        let (p_code, p_body) = http_req_uds(&paths.sock_path, "GET", &query, None, &[]).await;
        assert_eq!(p_code, 200, "{p_body}");
        let page: SessionDetailEnvelope = serde_json::from_str(&p_body).unwrap();
        assert_eq!(page.total_messages, 7);
        let ids: Vec<String> = page.messages.iter().map(|m| m.id.clone()).collect();
        if steps == 0 {
            assert_eq!(ids, vec!["m-5", "m-6", "m-7"]);
            assert!(page.has_older);
        } else if steps == 1 {
            assert_eq!(ids, vec!["m-2", "m-3", "m-4"]);
            assert!(page.has_older);
        } else {
            assert_eq!(ids, vec!["m-1"]);
            assert!(!page.has_older);
        }
        before_id = ids.first().cloned();
        let mut next = ids;
        next.extend(collected);
        collected = next;
        steps += 1;
        if !page.has_older {
            break;
        }
    }
    assert_eq!(
        collected,
        vec!["m-1", "m-2", "m-3", "m-4", "m-5", "m-6", "m-7"]
    );

    // Invalid params return 400.
    for bad in [
        format!("/v1/sessions/{}?limit=0", sess.id),
        format!("/v1/sessions/{}?limit=501", sess.id),
        format!("/v1/sessions/{}?before_id=missing", sess.id),
    ] {
        let (b_code, _) = http_req_uds(&paths.sock_path, "GET", &bad, None, &[]).await;
        assert_eq!(b_code, 400, "expected 400 for {bad}");
    }

    hub.shutdown().await;
}

#[tokio::test]
async fn live_multi_turn_btw_streams_queues_aborts_cleans_and_preserves_promoted_cid() {
    let (_guard, paths) = temp_paths("btw-live");
    let proj = paths.state_dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let log_file = paths.state_dir.join("btw-calls.jsonl");
    let mock_bin = paths.state_dir.join("mock_btw.py");

    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time

log_path = {log_path:?}
args = sys.argv[1:]

def record(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

if args[:3] == ["conversations", "clean", "--yes"]:
    record({{"cmd": "clean", "cid": args[3] if len(args) > 3 else ""}})
    sys.exit(0)

prompt = ""
conv = None
for i, a in enumerate(args):
    if a.startswith("-p="):
        prompt = a[3:]
    elif a == "--conversation" and i + 1 < len(args):
        conv = args[i + 1]

record({{
    "cmd": "prompt",
    "args": args,
    "conv": conv,
    "prompt": prompt,
    "has_peer_token": "AGY_PEER_TOKEN" in os.environ,
    "has_peers_sock": "AGY_PEERS_SOCK" in os.environ,
    "pid": os.getpid(),
}})

if "STALE_RETRY" in prompt and conv is not None:
    emit({{"event": "result", "result": {{"conversation_id": conv, "status": "ERROR", "error": "stale conversation"}}}})
    sys.exit(1)

if "SLOW_HOLD" in prompt:
    emit({{"event": "init", "conversation_id": "cid-btw-1"}})
    emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "partial "}}}})
    time.sleep(10)
    sys.exit(0)

if "QUEUE_FIRST" in prompt:
    emit({{"event": "init", "conversation_id": "cid-btw-1"}})
    time.sleep(0.25)
    emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "DONE", "step_type": "agent_response", "text_delta": "first-done"}}}})
    emit({{"event": "result", "result": {{"conversation_id": "cid-btw-1", "status": "SUCCESS", "response": "first-done"}}}})
    sys.exit(0)

cid = "cid-btw-1" if "STALE_RETRY" not in prompt else "cid-btw-fresh"
emit({{"event": "init", "conversation_id": cid}})
emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "ACTIVE", "step_type": "tool", "tool_info": {{"name": "read_file", "parameters": {{"Path": "/repo/lib.rs", "StartLine": 1, "EndLine": 5}}}}}}}})
emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "DONE", "step_type": "tool", "tool_info": {{"name": "read_file", "parameters": {{"Path": "/repo/lib.rs", "StartLine": 1, "EndLine": 5}}}}}}}})
emit({{"event": "step_update", "step_update": {{"step_index": 2, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "ans:"}}}})
emit({{"event": "step_update", "step_update": {{"step_index": 2, "state": "DONE", "step_type": "agent_response", "text_delta": prompt.splitlines()[-1][:20]}}}})
emit({{"event": "result", "result": {{"conversation_id": cid, "status": "SUCCESS", "response": "ans:" + prompt.splitlines()[-1][:20]}}}})
"#,
        log_path = log_file.display().to_string()
    );
    fs::write(&mock_bin, script).unwrap();
    fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start_with_overrides(&paths, ts, Some(PathBuf::new()), Some(mock_bin)).await;

    let (_, created) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": proj.display().to_string(), "title": "Main" }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();

    let mut sse = connect_uds_sse(&paths.sock_path, None).await;

    let read_logs = || -> Vec<Value> {
        fs::read_to_string(&log_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    };

    // Turn 1: live streaming + BtwDelta + plan mode + clean env + persisted conversation_id.
    let (code1, body1) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "turn one".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(code1, 200, "{body1}");
    let r1: BtwActionResponse = serde_json::from_str(&body1).unwrap();
    assert!(r1.tabs[0].working);

    let mut saw_delta_tool = false;
    let mut saw_delta_text = false;
    let mut saw_delta_done = false;
    for _ in 0..40 {
        let env = read_next_sse_env_generic(&mut sse).await;
        if let HubPayload::BtwDelta {
            session_id,
            tab_id,
            text_delta,
            tool_call,
            done,
            ..
        } = env.payload
            && session_id == sess.id.as_str()
            && tab_id == "btw-1"
        {
            if tool_call.is_some() {
                saw_delta_tool = true;
            }
            if text_delta.contains("ans:") {
                saw_delta_text = true;
            }
            if done {
                saw_delta_done = true;
                break;
            }
        }
    }
    assert!(saw_delta_tool, "expected tool BtwDelta");
    assert!(saw_delta_text, "expected text BtwDelta");
    assert!(saw_delta_done, "expected done BtwDelta");

    let (_, d1_body) = http_req_uds(
        &paths.sock_path,
        "GET",
        &format!("/v1/sessions/{}", sess.id),
        None,
        &[],
    )
    .await;
    let d1: SessionDetailEnvelope = serde_json::from_str(&d1_body).unwrap();
    assert_eq!(d1.btw_tabs[0].conversation_id.as_deref(), Some("cid-btw-1"));
    assert!(!d1.btw_tabs[0].working);

    let logs1 = read_logs();
    let args1 = logs1[0]["args"].as_array().unwrap();
    assert!(args1.windows(2).any(|w| w[0] == "--mode" && w[1] == "plan"));
    assert!(!args1.iter().any(|a| a == "--dangerously-skip-permissions"));
    assert_eq!(logs1[0]["has_peer_token"], false);
    assert_eq!(logs1[0]["has_peers_sock"], false);

    // Turn 2: resumes with --conversation cid-btw-1.
    let (code2, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "turn two".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(code2, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let busy = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs[0].working);
            if read_logs().len() >= 2 && !busy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("turn 2 did not finish");
    assert_eq!(read_logs()[1]["conv"], "cid-btw-1");

    // Stale conversation fallback retries once without --conversation.
    let (code_stale, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "STALE_RETRY".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(code_stale, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let logs = read_logs();
            let busy = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs[0].working);
            if logs.len() >= 4 && !busy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("stale retry did not finish");
    let logs_stale = read_logs();
    assert_eq!(logs_stale[2]["conv"], "cid-btw-1");
    assert!(logs_stale[3]["conv"].is_null());
    assert!(
        logs_stale[3]["prompt"]
            .as_str()
            .unwrap()
            .contains("<side_chat_history>")
    );

    // Mid-turn prompt queues and auto-drains.
    let (cq1, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "QUEUE_FIRST".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(cq1, 200);
    let (cq2, cq2_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "QUEUE_SECOND".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(cq2, 200);
    let rq2: BtwActionResponse = serde_json::from_str(&cq2_body).unwrap();
    assert_eq!(rq2.tabs[0].queued_prompts, vec!["QUEUE_SECOND"]);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let done = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| !e.btw_tabs[0].working && e.btw_tabs[0].queued_prompts.is_empty());
            if done && read_logs().iter().any(|l| l["prompt"] == "QUEUE_SECOND") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("queued prompt did not auto-drain");

    // AbortTab kills slow child and clears queue.
    let (cslow, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "SLOW_HOLD".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(cslow, 200);
    let slow_pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = read_logs()
                .iter()
                .rev()
                .find(|l| l["prompt"] == "SLOW_HOLD")
                .and_then(|l| l["pid"].as_i64())
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("slow child never logged pid");
    let _ = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "DROP_ME".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    let (cab, cab_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::AbortTab { tab_id: "btw-1".into() }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(cab, 200);
    let rab: BtwActionResponse = serde_json::from_str(&cab_body).unwrap();
    assert!(!rab.tabs[0].working);
    assert!(rab.tabs[0].queued_prompts.is_empty());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let alive = unsafe { libc::kill(slow_pid as i32, 0) } == 0;
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("aborted child process stayed alive");

    // PromoteTab must NOT invoke conversations clean.
    let (cprom, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::PromoteTab {
                tab_id: "btw-1".into(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(cprom, 200);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !read_logs().iter().any(|l| l["cmd"] == "clean"),
        "PromoteTab must not clean conversation_id"
    );

    // NewTab + prompt + ClearTab invokes clean --yes cid-btw-1.
    let (_, nt_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::NewTab { model_id: None }).unwrap()),
        &[],
    )
    .await;
    let nt: BtwActionResponse = serde_json::from_str(&nt_body).unwrap();
    let tid2 = nt.active_tab.unwrap();
    let _ = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: tid2.clone(),
                text: "to clear".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let idle = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs.iter().all(|t| !t.working));
            if idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let (cclr, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::ClearTab { tab_id: tid2 }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(cclr, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if read_logs()
                .iter()
                .any(|l| l["cmd"] == "clean" && l["cid"] == "cid-btw-1")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("ClearTab must invoke conversations clean --yes cid-btw-1");

    // CloseTab on a tab with conversation_id also cleans.
    let (_, nt2_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::NewTab { model_id: None }).unwrap()),
        &[],
    )
    .await;
    let nt2: BtwActionResponse = serde_json::from_str(&nt2_body).unwrap();
    let tid3 = nt2.active_tab.unwrap();
    {
        let mut meta = hub.ctx.meta_store.write();
        let entry = meta.sessions.get_mut(&sess.id).unwrap();
        let tab = entry.btw_tabs.iter_mut().find(|t| t.id == tid3).unwrap();
        tab.conversation_id = Some("cid-btw-close".into());
    }
    let (ccls, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::CloseTab { tab_id: tid3 }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(ccls, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if read_logs()
                .iter()
                .any(|l| l["cmd"] == "clean" && l["cid"] == "cid-btw-close")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("CloseTab must invoke conversations clean --yes cid-btw-close");

    hub.shutdown().await;
}

#[tokio::test]
async fn remote_surface_hides_web_chats_from_bootstrap_replay_and_live_sse() {
    let (_guard, paths) = temp_paths("remote-hygiene");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("tailscale-user-login", "owner@example.com")];

    let sample_chat = agy_protocol::session::WebChatImportEntry {
        id: "gw-secret-1".into(),
        title: "Private Web Chat".into(),
        model_hint: Some("Carbon".into()),
        updated_at_ms: 1_700_000_000_000,
        is_pinned: false,
        account: None,
    };
    let since_cursor = {
        let mut meta = hub.ctx.meta_store.write();
        let cursor = format!("{}:{}", meta.hub_epoch, meta.seq);
        meta.web_chats = vec![sample_chat.clone()];
        meta.emit(HubPayload::WebChatsUpdated {
            web_chats: vec![sample_chat.clone()],
        });
        meta.emit(HubPayload::CommandsUpdated {
            commands: vec!["help".into()],
        });
        cursor
    };

    // Operator bootstrap includes web_chats; remote returns empty web_chats.
    let (op_code, op_body) = http_req_uds(&paths.sock_path, "GET", "/v1/bootstrap", None, &[]).await;
    assert_eq!(op_code, 200);
    let op_boot: BootstrapResponse = serde_json::from_str(&op_body).unwrap();
    assert_eq!(op_boot.web_chats.len(), 1);

    let (rm_code, rm_body) =
        http_req_tcp(hub.remote_addr, "GET", "/v1/bootstrap", None, &hdrs).await;
    assert_eq!(rm_code, 200);
    let rm_boot: BootstrapResponse = serde_json::from_str(&rm_body).unwrap();
    assert!(rm_boot.web_chats.is_empty());

    // Replay preamble: operator receives WebChatsUpdated, remote skips it and receives CommandsUpdated first.
    let mut op_replay = connect_uds_sse(&paths.sock_path, Some(&since_cursor)).await;
    let op_first = read_next_sse_env_generic(&mut op_replay).await;
    assert!(matches!(op_first.payload, HubPayload::WebChatsUpdated { .. }));

    let mut rm_replay =
        connect_remote_sse_since(hub.remote_addr, "owner@example.com", Some(&since_cursor)).await;
    let rm_first = read_next_sse_env_generic(&mut rm_replay).await;
    assert!(
        matches!(rm_first.payload, HubPayload::CommandsUpdated { .. }),
        "expected WebChatsUpdated filtered from replay, got {:?}",
        rm_first.payload
    );

    // Live broadcast: remote skips WebChatsUpdated and delivers subsequent CommandsUpdated.
    let mut op_live = connect_uds_sse(&paths.sock_path, None).await;
    let mut rm_live = connect_remote_sse(hub.remote_addr, "owner@example.com").await;
    {
        let mut meta = hub.ctx.meta_store.write();
        meta.emit(HubPayload::WebChatsUpdated {
            web_chats: vec![sample_chat],
        });
        meta.emit(HubPayload::CommandsUpdated {
            commands: vec!["status".into()],
        });
    }
    let op_ev = read_next_sse_env_generic(&mut op_live).await;
    assert!(matches!(op_ev.payload, HubPayload::WebChatsUpdated { .. }));
    let rm_ev = read_next_sse_env_generic(&mut rm_live).await;
    assert!(
        matches!(rm_ev.payload, HubPayload::CommandsUpdated { .. }),
        "expected live WebChatsUpdated filtered from remote SSE, got {:?}",
        rm_ev.payload
    );

    hub.shutdown().await;
}

async fn http_req_tcp_large(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: String,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let s = TcpStream::connect(addr).await.unwrap();
    let (mut reader, mut writer) = s.into_split();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");

    let write_task = tokio::spawn(async move {
        if writer.write_all(head.as_bytes()).await.is_ok() {
            let _ = writer.write_all(body.as_bytes()).await;
            let _ = writer.flush().await;
        }
        // Keep the write half alive until the server replies so Tokio's drop does not send FIN early.
        writer
    });
    let mut resp = Vec::new();
    let _ = reader.read_to_end(&mut resp).await;
    let _ = write_task.await;
    parse_http_response(&resp)
}

#[tokio::test]
async fn remote_bootstrap_populates_host_metadata() {
    let (_guard, paths) = temp_paths("remote-host-meta");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let (code, body) = http_req_tcp(hub.remote_addr, "GET", "/v1/bootstrap", None, &hdrs).await;
    assert_eq!(code, 200, "{body}");
    let bs: BootstrapResponse = serde_json::from_str(&body).unwrap();
    assert!(
        bs.host_home_dir.as_deref().is_some_and(|s| !s.is_empty()),
        "expected non-empty host_home_dir, got {:?}",
        bs.host_home_dir
    );
    if let Some(expected_home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        assert_eq!(
            bs.host_home_dir.as_deref(),
            Some(PathBuf::from(expected_home).display().to_string().as_str())
        );
    }
    assert!(
        bs.host_name.as_deref().is_some_and(|s| !s.is_empty()),
        "expected non-empty host_name, got {:?}",
        bs.host_name
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn remote_config_redacts_preserves_sensitive_fields_and_updates_safe_fields() {
    let (_guard, paths) = temp_paths("remote-config");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];

    let mut seeded = agy_core::server_config::PiAgyConfig::default();
    seeded.gemini_web.server_url = "https://private-gw.internal:9999".into();
    seeded.gemini_web.extra.insert("gwSecret".into(), json!("s1"));
    seeded.extra.insert("topSecret".into(), json!("s2"));
    seeded.auto_compact.extra.insert("acSecret".into(), json!("s3"));
    seeded.auto_mode.extra.insert("amSecret".into(), json!("s4"));
    seeded.model_effort.extra.insert("meSecret".into(), json!("s5"));
    seeded.session_mux.sidebar_hidden = true;
    seeded.session_mux.extra.insert("smSecret".into(), json!("s6"));
    seeded.margin_overview.sidebar_hidden = true;
    seeded
        .margin_overview
        .extra
        .insert("moSecret".into(), json!("s7"));
    seeded.keymaps.extra.insert("kmSecret".into(), json!("s8"));
    let saved_seed =
        agy_core::server_config::save_pi_agy_config_to_path(&hub.ctx.cfg_path, &seeded).unwrap();
    hub.ctx.meta_store.write().runtime_config = saved_seed;

    let (get_code, get_body) =
        http_req_tcp(hub.remote_addr, "GET", "/v1/config", None, &hdrs).await;
    assert_eq!(get_code, 200, "{get_body}");
    for secret in [
        "private-gw.internal",
        "gwSecret",
        "topSecret",
        "acSecret",
        "amSecret",
        "meSecret",
        "smSecret",
        "moSecret",
        "kmSecret",
    ] {
        assert!(
            !get_body.contains(secret),
            "remote GET /v1/config leaked {secret}: {get_body}"
        );
    }
    let remote_get: Value = serde_json::from_str(&get_body).unwrap();
    assert_eq!(remote_get["geminiWeb"]["serverUrl"], "");

    let update_payload = json!({
        "injectedTop": "evil",
        "autoCompact": { "enabled": false, "thresholdTokens": 9_999_999, "injectedAc": "evil" },
        "autoMode": { "lock": true, "defaultMode": "auto", "injectedAm": "evil" },
        "modelEffort": {
            "enabledProviders": ["antigravity"],
            "hiddenProviders": ["external"],
            "injectedMe": "evil"
        },
        "geminiWeb": { "serverUrl": "https://evil.example.com", "injectedGw": "evil" },
        "sessionMux": { "sidebarHidden": false, "injectedSm": "evil" },
        "marginOverview": { "sidebarHidden": false, "injectedMo": "evil" },
        "keymaps": { "modelPicker": "ctrl+p", "openFolder": "ctrl+o", "injectedKm": "evil" }
    });
    let (post_code, post_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        "/v1/config",
        Some(&update_payload.to_string()),
        &hdrs,
    )
    .await;
    assert_eq!(post_code, 200, "{post_body}");
    for forbidden in [
        "private-gw.internal",
        "evil.example.com",
        "gwSecret",
        "topSecret",
        "acSecret",
        "amSecret",
        "meSecret",
        "smSecret",
        "moSecret",
        "kmSecret",
        "injected",
    ] {
        assert!(
            !post_body.contains(forbidden),
            "remote POST /v1/config leaked or echoed {forbidden}: {post_body}"
        );
    }
    let remote_post: Value = serde_json::from_str(&post_body).unwrap();
    assert_eq!(remote_post["autoCompact"]["enabled"], false);
    assert_eq!(
        remote_post["autoCompact"]["thresholdTokens"],
        agy_core::server_config::AUTO_COMPACT_MAX_TOKENS
    );
    assert_eq!(remote_post["autoMode"]["lock"], true);
    assert_eq!(remote_post["autoMode"]["defaultMode"], "auto");
    assert_eq!(remote_post["modelEffort"]["enabledProviders"], json!(["antigravity"]));
    assert_eq!(remote_post["modelEffort"]["hiddenProviders"], json!(["external"]));
    assert_eq!(remote_post["keymaps"]["modelPicker"], "ctrl+p");
    assert_eq!(remote_post["keymaps"]["openFolder"], "ctrl+o");
    assert_eq!(remote_post["geminiWeb"]["serverUrl"], "");

    let (op_code, op_body) = http_req_uds(&paths.sock_path, "GET", "/v1/config", None, &[]).await;
    assert_eq!(op_code, 200, "{op_body}");
    let disk_raw = fs::read_to_string(&hub.ctx.cfg_path).unwrap();
    for raw in [&op_body, &disk_raw] {
        assert!(!raw.contains("evil.example.com"), "remote overwrote gemini_web: {raw}");
        assert!(!raw.contains("injected"), "remote injected extra field: {raw}");
        let v: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(v["geminiWeb"]["serverUrl"], "https://private-gw.internal:9999");
        assert_eq!(v["geminiWeb"]["gwSecret"], "s1");
        assert_eq!(v["topSecret"], "s2");
        assert_eq!(v["autoCompact"]["acSecret"], "s3");
        assert_eq!(v["autoMode"]["amSecret"], "s4");
        assert_eq!(v["modelEffort"]["meSecret"], "s5");
        assert_eq!(v["sessionMux"]["sidebarHidden"], true);
        assert_eq!(v["sessionMux"]["smSecret"], "s6");
        assert_eq!(v["marginOverview"]["sidebarHidden"], true);
        assert_eq!(v["marginOverview"]["moSecret"], "s7");
        assert_eq!(v["keymaps"]["kmSecret"], "s8");
        assert_eq!(v["autoCompact"]["enabled"], false);
        assert_eq!(
            v["autoCompact"]["thresholdTokens"],
            agy_core::server_config::AUTO_COMPACT_MAX_TOKENS
        );
        assert_eq!(v["autoMode"]["lock"], true);
        assert_eq!(v["autoMode"]["defaultMode"], "auto");
        assert_eq!(v["modelEffort"]["enabledProviders"], json!(["antigravity"]));
        assert_eq!(v["modelEffort"]["hiddenProviders"], json!(["external"]));
        assert_eq!(v["keymaps"]["modelPicker"], "ctrl+p");
        assert_eq!(v["keymaps"]["openFolder"], "ctrl+o");
    }

    hub.shutdown().await;
}

#[tokio::test]
async fn remote_commands_and_workspaces_enforce_surface_policy() {
    let (_guard, paths) = temp_paths("remote-cmd-ws");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let key_before = fs::read(&paths.peer_hmac_key_path).unwrap();

    for allowed in [json!({ "command": "reload_config" })] {
        let (code, body) = http_req_tcp(
            hub.remote_addr,
            "POST",
            "/v1/agy/command",
            Some(&allowed.to_string()),
            &hdrs,
        )
        .await;
        assert_eq!(code, 200, "expected 200 for {allowed}, got {code}: {body}");
    }

    for denied in [
        json!({ "command": "rotate_peer_key" }),
        json!({ "command": "gw_reload" }),
        json!({ "command": "gw_save" }),
        json!({ "command": "auth_status" }),
        json!({ "command": "logout" }),
    ] {
        let (code, body) = http_req_tcp(
            hub.remote_addr,
            "POST",
            "/v1/agy/command",
            Some(&denied.to_string()),
            &hdrs,
        )
        .await;
        assert_eq!(code, 403, "expected 403 for {denied}, got {code}: {body}");
        assert!(
            body.contains("command requires local operator socket"),
            "unexpected 403 body for {denied}: {body}"
        );
    }
    assert_eq!(
        fs::read(&paths.peer_hmac_key_path).unwrap(),
        key_before,
        "denied rotate_peer_key must not change key"
    );

    let (ws_save_code, ws_save_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        "/v1/workspaces",
        Some(r#"{"action":"save","name":"remote-ws"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(ws_save_code, 200, "{ws_save_body}");
    let ws_save: Value = serde_json::from_str(&ws_save_body).unwrap();
    assert_eq!(ws_save["active_name"], "remote-ws");

    let (ws_status_code, ws_status_body) = http_req_tcp(
        hub.remote_addr,
        "POST",
        "/v1/workspaces",
        Some(r#"{"action":"status"}"#),
        &hdrs,
    )
    .await;
    assert_eq!(ws_status_code, 200, "{ws_status_body}");
    let ws_status: Value = serde_json::from_str(&ws_status_body).unwrap();
    assert_eq!(ws_status["active_name"], "remote-ws");

    hub.shutdown().await;
}

#[tokio::test]
async fn remote_and_operator_prompt_and_btw_body_limits_are_per_route() {
    let (_guard, paths) = temp_paths("remote-body-limit");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start_with_overrides(&paths, ts, Some(PathBuf::new()), Some(PathBuf::new())).await;
    let hdrs = [("Tailscale-User-Login", "owner@example.com")];
    let cwd = paths.state_dir.display().to_string();

    let (c1, b1) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Remote Attach" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c1, 201, "{b1}");
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let (c2, b2) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": cwd, "title": "Local Attach" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(c2, 201, "{b2}");
    let s2: SessionSummaryLite = serde_json::from_str(&b2).unwrap();

    let b64_mid = "A".repeat(2_726_296);
    let prompt_mid = json!({
        "client_msg_id": "mid-1",
        "text": "check attachment",
        "attachments": [{
            "filename": "big.png",
            "mime_type": "image/png",
            "base64_data": b64_mid,
        }]
    })
    .to_string();
    let (p_mid_code, p_mid_body) = http_req_tcp_large(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s1.id),
        prompt_mid.clone(),
        &hdrs,
    )
    .await;
    assert_ne!(
        p_mid_code, 413,
        "expected >2.5 MiB prompt to pass body limit, got 413: {p_mid_body}"
    );
    assert_eq!(p_mid_code, 202, "{p_mid_body}");

    let btw_mid = json!({
        "action": "prompt",
        "tab_id": "btw-1",
        "text": "check btw attachment",
        "attachments": [{
            "filename": "big.png",
            "mime_type": "image/png",
            "base64_data": b64_mid,
        }]
    })
    .to_string();
    let (btw_code, btw_body) = http_req_tcp_large(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/btw", s1.id),
        btw_mid,
        &hdrs,
    )
    .await;
    assert_ne!(
        btw_code, 413,
        "expected >2.5 MiB btw to pass body limit, got 413: {btw_body}"
    );
    assert_eq!(btw_code, 200, "{btw_body}");

    let (uds_mid_code, uds_mid_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/prompt", s2.id),
        Some(&prompt_mid),
        &[],
    )
    .await;
    assert_ne!(uds_mid_code, 413, "{uds_mid_body}");
    assert_eq!(uds_mid_code, 202, "{uds_mid_body}");

    let ws_big = json!({ "action": "save", "name": "A".repeat(2_726_296) }).to_string();
    let (ws_big_code, _) =
        http_req_tcp_large(hub.remote_addr, "POST", "/v1/workspaces", ws_big, &hdrs).await;
    assert_eq!(ws_big_code, 413, "expected non-prompt route to keep 2 MiB limit");

    let b64_over = "A".repeat(21_500_000);
    let prompt_over = json!({
        "client_msg_id": "over-1",
        "text": "too big",
        "attachments": [{
            "filename": "huge.png",
            "mime_type": "image/png",
            "base64_data": b64_over,
        }]
    })
    .to_string();
    let (p_over_code, _) = http_req_tcp_large(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/prompt", s1.id),
        prompt_over,
        &hdrs,
    )
    .await;
    assert_eq!(p_over_code, 413, "expected >20.5 MiB prompt to return 413");

    hub.shutdown().await;
}

#[tokio::test]
async fn focus_session_operator_local_only_and_hidden_from_remote_sse() {
    let (_guard, paths) = temp_paths("focus-sse");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;
    let hdrs = [("tailscale-user-login", "owner@example.com")];

    let (c1, b1) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(
            &serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "Focus target" })
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    // Empty origin_client_id -> 400.
    let (bad_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"  ","focus_composer":false}"#),
        &[],
    )
    .await;
    assert_eq!(bad_code, 400);

    // Missing session -> 404.
    let (miss_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions/sess-nonexistent/focus",
        Some(r#"{"origin_client_id":"board-1","focus_composer":true}"#),
        &[],
    )
    .await;
    assert_eq!(miss_code, 404);

    // Remote TCP router must reject /focus with 404 or 405.
    let (remote_code, _) = http_req_tcp(
        hub.remote_addr,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"board-1","focus_composer":true}"#),
        &hdrs,
    )
    .await;
    assert!(
        matches!(remote_code, 404 | 405),
        "expected remote TCP /focus rejected (404/405), got {remote_code}"
    );

    // Live SSE: local Unix receives monotonic FocusSession; remote TCP skips FocusSession.
    let mut op_live = connect_uds_sse(&paths.sock_path, None).await;
    let mut rm_live = connect_remote_sse(hub.remote_addr, "owner@example.com").await;

    let (f1_code, f1_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"board-1","focus_composer":false}"#),
        &[],
    )
    .await;
    assert_eq!(f1_code, 200);
    let f1_json: serde_json::Value = serde_json::from_str(&f1_body).unwrap();
    assert_eq!(f1_json["ok"], true);
    assert_eq!(f1_json["focus_seq"], 1);

    let (f2_code, f2_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"board-2","focus_composer":true}"#),
        &[],
    )
    .await;
    assert_eq!(f2_code, 200);
    let f2_json: serde_json::Value = serde_json::from_str(&f2_body).unwrap();
    assert_eq!(f2_json["focus_seq"], 2);

    // Emit a sentinel visible to remote TCP so we can prove both FocusSession events were skipped.
    {
        let mut meta = hub.ctx.meta_store.write();
        meta.emit(HubPayload::CommandsUpdated {
            commands: vec!["sentinel".into()],
        });
    }

    let op_ev1 = read_next_sse_env_generic(&mut op_live).await;
    assert_eq!(
        op_ev1.payload,
        HubPayload::FocusSession {
            session_id: s1.id.clone(),
            origin_client_id: "board-1".into(),
            focus_seq: 1,
            focus_composer: false,
        }
    );
    let op_ev2 = read_next_sse_env_generic(&mut op_live).await;
    assert_eq!(
        op_ev2.payload,
        HubPayload::FocusSession {
            session_id: s1.id.clone(),
            origin_client_id: "board-2".into(),
            focus_seq: 2,
            focus_composer: true,
        }
    );
    let rm_ev = read_next_sse_env_generic(&mut rm_live).await;
    assert!(
        matches!(rm_ev.payload, HubPayload::CommandsUpdated { .. }),
        "expected FocusSession filtered from remote SSE, got {:?}",
        rm_ev.payload
    );

    // Archived session -> 409.
    let (arch_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/archive", s1.id),
        None,
        &[],
    )
    .await;
    assert_eq!(arch_code, 200);
    let (arch_focus_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"board-1","focus_composer":false}"#),
        &[],
    )
    .await;
    assert_eq!(arch_focus_code, 409);

    hub.shutdown().await;
}

#[tokio::test]
async fn rf4a_uds_sse_replay_skips_historical_focus_session() {
    let (_guard, paths) = temp_paths("rf4a-focus-replay");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;

    let (boot_code, boot_body) = http_req_uds(&paths.sock_path, "GET", "/v1/bootstrap", None, &[]).await;
    assert_eq!(boot_code, 200);
    let boot: BootstrapResponse = serde_json::from_str(&boot_body).unwrap();

    let (c1, b1) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(
            &serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "Focus replay" })
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let mut op_live = connect_uds_sse(&paths.sock_path, None).await;
    let (f_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(r#"{"origin_client_id":"board-1","focus_composer":false}"#),
        &[],
    )
    .await;
    assert_eq!(f_code, 200);

    let live_ev = read_next_sse_env_generic(&mut op_live).await;
    assert!(matches!(live_ev.payload, HubPayload::FocusSession { .. }));

    {
        let mut meta = hub.ctx.meta_store.write();
        meta.emit(HubPayload::CommandsUpdated {
            commands: vec!["rf4a-sentinel".into()],
        });
    }

    let mut op_replay =
        connect_uds_sse(&paths.sock_path, Some(&format!("{}:0", boot.hub_epoch))).await;
    let mut saw_commands_updated = false;
    for _ in 0..8 {
        let env = read_next_sse_env_generic(&mut op_replay).await;
        assert!(
            !matches!(env.payload, HubPayload::FocusSession { .. }),
            "reconnecting UDS SSE client must not receive replayed FocusSession: {env:?}"
        );
        if matches!(env.payload, HubPayload::CommandsUpdated { ref commands } if commands == &vec!["rf4a-sentinel".to_string()])
        {
            saw_commands_updated = true;
            break;
        }
    }
    assert!(saw_commands_updated, "expected sentinel CommandsUpdated during replay");

    hub.shutdown().await;
}

#[tokio::test]
async fn rf4b_focus_session_rejects_oversized_or_control_origin_client_id() {
    let (_guard, paths) = temp_paths("rf4b-focus-validate");
    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start(&paths, ts, Some(PathBuf::new())).await;

    let (c1, b1) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(
            &serde_json::json!({ "cwd": paths.state_dir.to_string_lossy(), "title": "Focus validate" })
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(c1, 201);
    let s1: SessionSummaryLite = serde_json::from_str(&b1).unwrap();

    let oversized = serde_json::json!({
        "origin_client_id": "x".repeat(129),
        "focus_composer": false
    })
    .to_string();
    let (over_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(&oversized),
        &[],
    )
    .await;
    assert_eq!(over_code, 400, "origin_client_id > 128 bytes must return 400");

    let ctrl = serde_json::json!({
        "origin_client_id": "bad\u{001b}client",
        "focus_composer": false
    })
    .to_string();
    let (ctrl_code, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/focus", s1.id),
        Some(&ctrl),
        &[],
    )
    .await;
    assert_eq!(ctrl_code, 400, "origin_client_id with control chars must return 400");

    hub.shutdown().await;
}

#[tokio::test]
async fn btw_auto_creates_resolves_stale_syncs_rev_and_clears_poisoned_cid() {
    let (_guard, paths) = temp_paths("btw-self-heal");
    let proj = paths.state_dir.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let log_file = paths.state_dir.join("btw-heal.log");
    let mock_bin = paths.state_dir.join("mock-agy-heal");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time

log_path = {log_path:?}
args = sys.argv[1:]

def record(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

if args[:3] == ["conversations", "clean", "--yes"]:
    record({{"cmd": "clean", "cid": args[3] if len(args) > 3 else ""}})
    sys.exit(0)

prompt = ""
conv = None
for i, a in enumerate(args):
    if a.startswith("-p="):
        prompt = a[3:]
    elif a == "--conversation" and i + 1 < len(args):
        conv = args[i + 1]

record({{"cmd": "prompt", "conv": conv, "prompt": prompt, "pid": os.getpid()}})
last_line = prompt.splitlines()[-1] if prompt else ""

if "FAIL_AFTER_DELTA" in last_line:
    emit({{"event": "init", "conversation_id": "cid-poison"}})
    emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "partial "}}}})
    sys.stderr.write("mid-stream boom\n")
    sys.stderr.flush()
    sys.exit(1)

if "SLOW_HOLD" in last_line:
    emit({{"event": "init", "conversation_id": "cid-aborted"}})
    emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "wait "}}}})
    time.sleep(10)
    sys.exit(0)

emit({{"event": "init", "conversation_id": "cid-ok"}})
emit({{"event": "step_update", "step_update": {{"step_index": 1, "state": "DONE", "step_type": "agent_response", "text_delta": "ok"}}}})
emit({{"event": "result", "result": {{"conversation_id": "cid-ok", "status": "SUCCESS", "response": "ok"}}}})
"#,
        log_path = log_file.display().to_string()
    );
    fs::write(&mock_bin, script).unwrap();
    fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let ts = Arc::new(MockTailscale::new(Some("owner@example.com")));
    let hub = TestHub::start_with_overrides(&paths, ts, Some(PathBuf::new()), Some(mock_bin)).await;

    let (_, created) = http_req_uds(
        &paths.sock_path,
        "POST",
        "/v1/sessions",
        Some(&json!({ "cwd": proj.display().to_string(), "title": "Heal" }).to_string()),
        &[],
    )
    .await;
    let sess: SessionSummaryLite = serde_json::from_str(&created).unwrap();
    let mut tracked_rev = sess.rev;
    let mut sse = connect_uds_sse(&paths.sock_path, None).await;

    let read_logs = || -> Vec<Value> {
        fs::read_to_string(&log_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    };

    // 1. Close sole btw-1 tab, then send Prompt targeting stale "btw-1".
    let (c_close, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::CloseTab { tab_id: "btw-1".into() }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(c_close, 200);
    let (c_auto, b_auto) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "after close".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(c_auto, 200, "Prompt on empty btw_tabs must auto-create tab: {b_auto}");
    let r_auto: BtwActionResponse = serde_json::from_str(&b_auto).unwrap();
    assert_eq!(r_auto.tabs.len(), 1);
    let auto_tid = r_auto.active_tab.clone().unwrap();
    assert_eq!(r_auto.tabs[0].id, auto_tid);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let idle = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs.iter().all(|t| !t.working));
            if idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Drain SSE and verify SessionUpsert kept tracked_rev in sync with hub rev.
    let expected_hub_rev = hub.ctx.meta_store.read().sessions[&sess.id].rev;
    assert!(expected_hub_rev > tracked_rev);
    tokio::time::timeout(Duration::from_secs(3), async {
        while tracked_rev < expected_hub_rev {
            let env = read_next_sse_env_generic(&mut sse).await;
            if let HubPayload::SessionUpsert { session } = env.payload
                && session.id == sess.id
                && session.rev > tracked_rev
            {
                tracked_rev = session.rev;
            }
        }
    })
    .await
    .expect("SSE must emit SessionUpsert on /btw rev bumps");
    assert_eq!(tracked_rev, expected_hub_rev);

    // Immediate PATCH /model using SSE-tracked expected_rev succeeds with 200 (no 409 rev_mismatch).
    let (pm_code, pm_body) = http_req_uds(
        &paths.sock_path,
        "PATCH",
        &format!("/v1/sessions/{}/model", sess.id),
        Some(&json!({ "expected_rev": tracked_rev, "mode": "plan" }).to_string()),
        &[],
    )
    .await;
    assert_eq!(pm_code, 200, "PATCH /model after /btw must not hit 409: {pm_body}");

    // 2. With tabs ["btw-3"], stale "btw-1" routes into active tab instead of 404.
    let (_, nt_body) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::NewTab { model_id: None }).unwrap()),
        &[],
    )
    .await;
    let nt: BtwActionResponse = serde_json::from_str(&nt_body).unwrap();
    let tid3 = nt.active_tab.unwrap();
    let _ = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::CloseTab { tab_id: auto_tid }).unwrap()),
        &[],
    )
    .await;
    let (c_stale, b_stale) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: "btw-1".into(),
                text: "FAIL_AFTER_DELTA".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(c_stale, 200, "stale tab_id must route to existing active tab: {b_stale}");
    let r_stale: BtwActionResponse = serde_json::from_str(&b_stale).unwrap();
    assert_eq!(r_stale.active_tab.as_deref(), Some(tid3.as_str()));

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let idle = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs.iter().all(|t| !t.working));
            if idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Failed turn after partial delta must clear poisoned conversation_id.
    {
        let meta = hub.ctx.meta_store.read();
        let tab = meta.sessions[&sess.id]
            .btw_tabs
            .iter()
            .find(|t| t.id == tid3)
            .unwrap();
        assert_eq!(tab.conversation_id, None, "failed turn must clear conversation_id");
    }

    // Next turn runs fresh without --conversation and includes <side_chat_history>.
    let before_retry = read_logs().len();
    let (c_retry, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: tid3.clone(),
                text: "after fail".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    assert_eq!(c_retry, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let logs = read_logs();
            let idle = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .is_some_and(|e| e.btw_tabs.iter().all(|t| !t.working));
            if logs.len() > before_retry && idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let retry_log = read_logs().into_iter().last().unwrap();
    assert!(retry_log["conv"].is_null());
    assert!(retry_log["prompt"].as_str().unwrap().contains("<side_chat_history>"));

    // AbortTab after child PID is recorded clears conversation_id without calling clean.
    let _ = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(
            &serde_json::to_string(&BtwActionRequest::Prompt {
                tab_id: tid3.clone(),
                text: "SLOW_HOLD".into(),
                attachments: Vec::new(),
            })
            .unwrap(),
        ),
        &[],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if read_logs().iter().any(|l| l["prompt"].as_str().is_some_and(|p| p.ends_with("SLOW_HOLD"))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let has_pid = hub
                .ctx
                .meta_store
                .read()
                .sessions
                .get(&sess.id)
                .and_then(|e| e.btw_tabs.iter().find(|t| t.id == tid3))
                .is_some_and(|t| t.conversation_id.as_deref() == Some("cid-aborted"));
            if has_pid {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let cleans_before_abort = read_logs().iter().filter(|l| l["cmd"] == "clean").count();
    let (c_abort, _) = http_req_uds(
        &paths.sock_path,
        "POST",
        &format!("/v1/sessions/{}/btw", sess.id),
        Some(&serde_json::to_string(&BtwActionRequest::AbortTab { tab_id: tid3.clone() }).unwrap()),
        &[],
    )
    .await;
    assert_eq!(c_abort, 200);
    {
        let meta = hub.ctx.meta_store.read();
        let tab = meta.sessions[&sess.id]
            .btw_tabs
            .iter()
            .find(|t| t.id == tid3)
            .unwrap();
        assert_eq!(tab.conversation_id, None, "AbortTab killing live child must clear conversation_id");
    }
    assert_eq!(
        read_logs().iter().filter(|l| l["cmd"] == "clean").count(),
        cleans_before_abort,
        "AbortTab must not spawn conversations clean"
    );
    assert!(
        !read_logs().iter().any(|l| l["cmd"] == "clean" && l["cid"] == "cid-aborted"),
        "AbortTab must not clean cid-aborted"
    );

    hub.shutdown().await;
}

