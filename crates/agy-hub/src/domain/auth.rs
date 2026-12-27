use std::fs;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use agy_core::security::verify_tailscale_http_auth;
use agy_protocol::session::SessionId;
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::serve::IncomingStream;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::Mutex;

use crate::providers::acp::{configure_child_safety, kill_process_group, read_pipe_draining};
use crate::store::atomic_write_0600;

pub const PEER_KEY_BYTES: usize = 32;
pub const TAILSCALE_CLI_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_TAILSCALE_STDOUT_BYTES: usize = 64 * 1024;
const TOKEN_PREFIX: &str = "v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PeerScope {
    #[default]
    PeerRead,
    OrganizerTriage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerTokenClaims {
    pub sid: SessionId,
    pub acp_sid: Option<String>,
    pub scope: PeerScope,
    pub iat_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAuthError {
    MalformedToken,
    InvalidSignature,
    InvalidClaims,
}

pub struct PeerTokenSigner {
    key_path: PathBuf,
    key: RwLock<hmac::Key>,
    generation: AtomicU64,
}

impl PeerTokenSigner {
    pub fn load_or_create(key_path: PathBuf) -> io::Result<Self> {
        let secret = match fs::read(&key_path) {
            Ok(bytes) => {
                if bytes.len() != PEER_KEY_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "invalid peer-hmac.key length {} (expected {PEER_KEY_BYTES})",
                            bytes.len()
                        ),
                    ));
                }
                bytes
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let raw = generate_random_key()?;
                atomic_write_0600(&key_path, &raw)?;
                raw.to_vec()
            }
            Err(e) => return Err(e),
        };
        let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
        Ok(Self {
            key_path,
            key: RwLock::new(key),
            generation: AtomicU64::new(1),
        })
    }

    pub fn key_generation(&self) -> u64 {
        self.generation.load(AtomicOrdering::Acquire)
    }

    pub fn key_path(&self) -> &std::path::Path {
        &self.key_path
    }

    pub fn mint(&self, claims: &PeerTokenClaims) -> Result<String, String> {
        let payload = serde_json::to_vec(claims).map_err(|e| format!("claims json: {e}"))?;
        let claims_b64 = URL_SAFE_NO_PAD.encode(&payload);
        let signing_input = format!("{TOKEN_PREFIX}.{claims_b64}");
        let tag = {
            let key = self.key.read().unwrap_or_else(|e| e.into_inner());
            hmac::sign(&key, signing_input.as_bytes())
        };
        let sig_b64 = URL_SAFE_NO_PAD.encode(tag.as_ref());
        Ok(format!("{signing_input}.{sig_b64}"))
    }

    pub fn verify(&self, token: &str) -> Result<PeerTokenClaims, PeerAuthError> {
        let mut parts = token.split('.');
        let prefix = parts.next().ok_or(PeerAuthError::MalformedToken)?;
        let claims_b64 = parts.next().ok_or(PeerAuthError::MalformedToken)?;
        let sig_b64 = parts.next().ok_or(PeerAuthError::MalformedToken)?;
        if parts.next().is_some() || prefix != TOKEN_PREFIX || claims_b64.is_empty() || sig_b64.is_empty() {
            return Err(PeerAuthError::MalformedToken);
        }

        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64.as_bytes())
            .map_err(|_| PeerAuthError::MalformedToken)?;
        let signing_input = format!("{TOKEN_PREFIX}.{claims_b64}");
        {
            let key = self.key.read().unwrap_or_else(|e| e.into_inner());
            hmac::verify(&key, signing_input.as_bytes(), &sig_bytes)
                .map_err(|_| PeerAuthError::InvalidSignature)?;
        }

        let claims_bytes = URL_SAFE_NO_PAD
            .decode(claims_b64.as_bytes())
            .map_err(|_| PeerAuthError::InvalidClaims)?;
        serde_json::from_slice::<PeerTokenClaims>(&claims_bytes)
            .map_err(|_| PeerAuthError::InvalidClaims)
    }

    pub fn rotate_key(&self) -> io::Result<()> {
        let raw = generate_random_key()?;
        atomic_write_0600(&self.key_path, &raw)?;
        let new_key = hmac::Key::new(hmac::HMAC_SHA256, &raw);
        let mut guard = self.key.write().unwrap_or_else(|e| e.into_inner());
        *guard = new_key;
        self.generation.fetch_add(1, AtomicOrdering::AcqRel);
        Ok(())
    }
}

fn generate_random_key() -> io::Result<[u8; PEER_KEY_BYTES]> {
    let rng = SystemRandom::new();
    let mut raw = [0u8; PEER_KEY_BYTES];
    rng.fill(&mut raw)
        .map_err(|_| io::Error::other("SystemRandom failed to generate key"))?;
    Ok(raw)
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    let (scheme, token) = trimmed.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let tok = token.trim();
    (!tok.is_empty()).then_some(tok)
}

pub fn decode_unverified_claims(token: &str) -> Option<PeerTokenClaims> {
    let mut parts = token.split('.');
    let prefix = parts.next()?;
    let claims_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() || prefix != TOKEN_PREFIX {
        return None;
    }
    let claims_bytes = URL_SAFE_NO_PAD.decode(claims_b64.as_bytes()).ok()?;
    serde_json::from_slice(&claims_bytes).ok()
}

pub struct PeerCredUnixListener {
    inner: UnixListener,
    expected_uid: u32,
}

impl PeerCredUnixListener {
    pub fn from_std(listener: StdUnixListener) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            inner: UnixListener::from_std(listener)?,
            expected_uid: unsafe { libc::geteuid() },
        })
    }

    pub fn from_tokio(listener: UnixListener) -> Self {
        Self {
            inner: listener,
            expected_uid: unsafe { libc::geteuid() },
        }
    }
}

impl axum::serve::Listener for PeerCredUnixListener {
    type Io = UnixStream;
    type Addr = String;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _addr)) => match stream.peer_cred() {
                    Ok(cred) if cred.uid() == self.expected_uid => {
                        return (stream, format!("uid:{}", cred.uid()));
                    }
                    _ => {
                        drop(stream);
                    }
                },
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self
            .inner
            .local_addr()
            .ok()
            .and_then(|a| a.as_pathname().map(|p| p.display().to_string()))
            .unwrap_or_else(|| "unix".to_string()))
    }
}

pub trait TailscaleStatusProvider: Send + Sync + 'static {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>>;

    fn whois_login(
        &self,
        peer_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>>;
}

pub fn normalize_whois_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
        v4 => v4,
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => mapped.is_loopback(),
            None => v6.is_loopback(),
        },
    }
}

async fn run_tailscale_json(args: &[&str], label: &str) -> Result<serde_json::Value, String> {
    let mut cmd = tokio::process::Command::new("tailscale");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child_safety(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("tailscale {label} exec failed: {e}"))?;
    let child_pid = child.id();
    let Some(stdout) = child.stdout.take() else {
        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        let _ = child.wait().await;
        return Err(format!("tailscale {label} missing stdout"));
    };
    let res = tokio::time::timeout(TAILSCALE_CLI_TIMEOUT, async {
        let out = read_pipe_draining(stdout, MAX_TAILSCALE_STDOUT_BYTES).await?;
        let status = child.wait().await?;
        Ok::<_, io::Error>((out, status))
    })
    .await;
    let (out, status) = match res {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return Err(format!("tailscale {label} failed: {e}"));
        }
        Err(_) => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return Err(format!(
                "tailscale {label} timed out after {TAILSCALE_CLI_TIMEOUT:?}"
            ));
        }
    };
    if !status.success() {
        return Err(format!("tailscale {label} exit {status}"));
    }
    if out.truncated {
        return Err(format!(
            "tailscale {label} stdout exceeded {MAX_TAILSCALE_STDOUT_BYTES} bytes"
        ));
    }
    serde_json::from_slice::<serde_json::Value>(&out.bytes)
        .map_err(|e| format!("invalid tailscale {label} json: {e}"))
}

pub struct SystemTailscaleProvider;

impl TailscaleStatusProvider for SystemTailscaleProvider {
    fn fetch_self_login(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async {
            let val = run_tailscale_json(&["status", "--json"], "status").await?;
            let user_id = val
                .get("Self")
                .and_then(|s| s.get("UserID"))
                .and_then(|u| {
                    u.as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| u.as_str().map(String::from))
                })
                .ok_or_else(|| "missing Self.UserID".to_string())?;
            let login = val
                .get("User")
                .and_then(|u| u.get(&user_id))
                .and_then(|entry| entry.get("LoginName"))
                .and_then(|l| l.as_str())
                .ok_or_else(|| "missing User.LoginName".to_string())?;
            Ok(login.to_string())
        })
    }

    fn whois_login(
        &self,
        peer_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        let normalized = normalize_whois_addr(peer_addr);
        Box::pin(async move {
            let addr_str = normalized.to_string();
            let val = run_tailscale_json(&["whois", "--json", &addr_str], "whois").await?;
            let login = val
                .get("UserProfile")
                .and_then(|u| u.get("LoginName"))
                .and_then(|l| l.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .ok_or_else(|| "missing UserProfile.LoginName".to_string())?;
            Ok(login.to_string())
        })
    }
}

pub struct CachedTailscaleAuth {
    provider: Arc<dyn TailscaleStatusProvider>,
    ttl: Duration,
    cache: Mutex<Option<(Instant, String)>>,
}

impl CachedTailscaleAuth {
    pub fn new(provider: Arc<dyn TailscaleStatusProvider>, ttl: Duration) -> Self {
        Self {
            provider,
            ttl,
            cache: Mutex::new(None),
        }
    }

    pub fn provider(&self) -> &dyn TailscaleStatusProvider {
        self.provider.as_ref()
    }

    pub async fn owner_login(&self) -> Option<String> {
        let mut guard = self.cache.lock().await;
        if let Some((fetched_at, ref login)) = *guard
            && fetched_at.elapsed() < self.ttl
        {
            return Some(login.clone());
        }
        match self.provider.fetch_self_login().await {
            Ok(login) if !login.trim().is_empty() => {
                *guard = Some((Instant::now(), login.clone()));
                Some(login)
            }
            _ => None,
        }
    }
}

/// Per-accepted `TcpStream` peer metadata carrying a connection-scoped mutex cache
/// for `tailscale whois --json 127.0.0.1:<peer_port>` verification (zero global port TTL map).
/// Errors are never cached so transient CLI failures cannot poison keep-alive connections.
#[derive(Clone, Debug)]
pub struct TailscalePeerInfo {
    pub peer_addr: SocketAddr,
    whois_login: Arc<Mutex<Option<String>>>,
}

impl TailscalePeerInfo {
    pub fn new(peer_addr: SocketAddr) -> Self {
        Self {
            peer_addr: normalize_whois_addr(peer_addr),
            whois_login: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn cached_or_whois_login(
        &self,
        provider: &dyn TailscaleStatusProvider,
    ) -> Result<String, String> {
        let mut guard = self.whois_login.lock().await;
        if let Some(ref cached) = *guard {
            return Ok(cached.clone());
        }
        let res = provider.whois_login(self.peer_addr).await;
        if let Ok(ref login) = res
            && !login.trim().is_empty()
        {
            *guard = Some(login.clone());
        }
        res
    }
}

impl<'a> Connected<IncomingStream<'a, TailscaleWhoisTcpListener>> for TailscalePeerInfo {
    fn connect_info(target: IncomingStream<'a, TailscaleWhoisTcpListener>) -> Self {
        target.remote_addr().clone()
    }
}

pub struct TailscaleWhoisTcpListener {
    inner: TcpListener,
}

impl TailscaleWhoisTcpListener {
    pub fn from_std(listener: std::net::TcpListener) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            inner: TcpListener::from_std(listener)?,
        })
    }

    pub fn from_tokio(listener: TcpListener) -> Self {
        Self { inner: listener }
    }
}

impl axum::serve::Listener for TailscaleWhoisTcpListener {
    type Io = TcpStream;
    type Addr = TailscalePeerInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, peer_addr)) => {
                    return (stream, TailscalePeerInfo::new(peer_addr));
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr().map(TailscalePeerInfo::new)
    }
}

pub async fn tailscale_auth_middleware(
    State(auth): State<Arc<CachedTailscaleAuth>>,
    ConnectInfo(peer): ConnectInfo<TailscalePeerInfo>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let peer_ip: IpAddr = peer.peer_addr.ip();
    if !is_loopback_ip(peer_ip) {
        return (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response();
    }
    let headers = req.headers();
    let funnel_count = headers.get_all("tailscale-funnel-request").iter().count();
    if funnel_count > 0 {
        return (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response();
    }
    let raw_logins = headers.get_all("tailscale-user-login");
    let raw_count = raw_logins.iter().count();
    if raw_count != 1 {
        return (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response();
    }
    let mut logins: Vec<String> = Vec::with_capacity(1);
    for val in raw_logins {
        let Ok(txt) = val.to_str() else {
            return (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response();
        };
        if txt.chars().any(char::is_control) || txt.trim().is_empty() {
            return (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response();
        }
        logins.push(txt.to_string());
    }

    let owner = auth.owner_login().await;
    let header_login =
        match verify_tailscale_http_auth(peer_ip, funnel_count, &logins, owner.as_deref()) {
            Ok(login) => login,
            Err(code) => {
                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::FORBIDDEN);
                return (status, JsonError("unauthorized")).into_response();
            }
        };

    match peer.cached_or_whois_login(auth.provider()).await {
        Ok(whois_user)
            if !whois_user.trim().is_empty()
                && whois_user.trim().eq_ignore_ascii_case(&header_login) =>
        {
            next.run(req).await
        }
        Ok(_) => (StatusCode::FORBIDDEN, JsonError("unauthorized")).into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, JsonError("tailscale unavailable"))
            .into_response(),
    }
}

struct JsonError(&'static str);

impl IntoResponse for JsonError {
    fn into_response(self) -> Response {
        axum::Json(serde_json::json!({ "error": self.0 })).into_response()
    }
}



#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::middleware;
    use axum::routing::get;
    use http_body_util::BodyExt;
    use hyper::Request as HyperRequest;
    use hyper_util::rt::TokioIo;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agy_auth_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn peer_token_persists_across_restarts_checks_scopes_and_rotates() {
        let dir = unique_dir("hmac");
        let key_path = dir.join("peer-hmac.key");

        let signer1 = PeerTokenSigner::load_or_create(key_path.clone()).unwrap();
        assert_eq!(fs::metadata(&key_path).unwrap().len(), 32);
        assert_eq!(
            fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let read_claims = PeerTokenClaims {
            sid: SessionId::from("sess-4"),
            acp_sid: Some("acp-uuid-4".into()),
            scope: PeerScope::PeerRead,
            iat_ms: 1_798_330_000_000,
        };
        let org_claims = PeerTokenClaims {
            sid: SessionId::from("sess-1"),
            acp_sid: None,
            scope: PeerScope::OrganizerTriage,
            iat_ms: 1_798_330_000_123,
        };

        let read_tok = signer1.mint(&read_claims).unwrap();
        let org_tok = signer1.mint(&org_claims).unwrap();
        assert!(read_tok.starts_with("v1."));
        assert_eq!(decode_unverified_claims(&org_tok), Some(org_claims.clone()));

        // Reloading signer from disk verifies tokens minted before restart.
        let signer2 = PeerTokenSigner::load_or_create(key_path.clone()).unwrap();
        let v_read = signer2.verify(&read_tok).unwrap();
        assert_eq!(v_read, read_claims);
        assert_eq!(v_read.scope, PeerScope::PeerRead);

        let v_org = signer2.verify(&org_tok).unwrap();
        assert_eq!(v_org, org_claims);
        assert_eq!(v_org.scope, PeerScope::OrganizerTriage);

        // Tampered signature or malformed tokens fail.
        let mut tampered = read_tok.clone();
        tampered.push('A');
        assert_eq!(signer2.verify(&tampered), Err(PeerAuthError::InvalidSignature));
        assert_eq!(signer2.verify("v2.abc.def"), Err(PeerAuthError::MalformedToken));

        // Rotating key invalidates old tokens immediately and persists new key.
        signer2.rotate_key().unwrap();
        assert_eq!(signer2.verify(&read_tok), Err(PeerAuthError::InvalidSignature));
        let fresh_tok = signer2.mint(&org_claims).unwrap();
        let signer3 = PeerTokenSigner::load_or_create(key_path).unwrap();
        assert_eq!(signer3.verify(&fresh_tok).unwrap(), org_claims);

        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {fresh_tok}").parse().unwrap(),
        );
        assert_eq!(extract_bearer_token(&headers), Some(fresh_tok.as_str()));

        let _ = fs::remove_dir_all(&dir);
    }

    struct MockTailscaleProvider {
        owner: String,
        whois_calls: AtomicUsize,
        whois_result: RwLock<Result<String, String>>,
    }

    impl TailscaleStatusProvider for MockTailscaleProvider {
        fn fetch_self_login(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
            let owner = self.owner.clone();
            Box::pin(async move { Ok(owner) })
        }

        fn whois_login(
            &self,
            _peer_addr: SocketAddr,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
            self.whois_calls.fetch_add(1, Ordering::SeqCst);
            let res = self.whois_result.read().unwrap().clone();
            Box::pin(async move { res })
        }
    }

    #[tokio::test]
    async fn tailscale_whois_is_cached_per_connection_and_rechecked_on_port_reuse() {
        let provider = Arc::new(MockTailscaleProvider {
            owner: "op@tail.net".into(),
            whois_calls: AtomicUsize::new(0),
            whois_result: RwLock::new(Ok("op@tail.net".into())),
        });
        let auth = Arc::new(CachedTailscaleAuth::new(
            provider.clone(),
            Duration::from_secs(60),
        ));

        let reused_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 54321));
        let conn1 = TailscalePeerInfo::new(reused_addr);
        let conn2 = TailscalePeerInfo::new(reused_addr);

        // Multiple requests on conn1 share OnceCell -> invokes whois_login only once.
        assert_eq!(
            conn1.cached_or_whois_login(auth.provider()).await.as_deref(),
            Ok("op@tail.net")
        );
        assert_eq!(
            conn1.cached_or_whois_login(auth.provider()).await.as_deref(),
            Ok("op@tail.net")
        );
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), 1);

        // New TailscalePeerInfo with the EXACT same port invokes whois_login again (zero port TTL map).
        assert_eq!(
            conn2.cached_or_whois_login(auth.provider()).await.as_deref(),
            Ok("op@tail.net")
        );
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), 2);

        // End-to-end Axum serve over TailscaleWhoisTcpListener with keep-alive + new TCP connection.
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bound_addr = std_listener.local_addr().unwrap();
        let listener = TailscaleWhoisTcpListener::from_std(std_listener).unwrap();
        let app = Router::new()
            .route("/ok", get(|| async { StatusCode::OK }))
            .layer(middleware::from_fn_with_state(
                auth.clone(),
                tailscale_auth_middleware,
            ));

        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<TailscalePeerInfo>(),
            )
            .await
            .unwrap();
        });

        // Connection A: two keep-alive requests -> only 1 new whois_login call (total 3).
        let stream_a = TcpStream::connect(bound_addr).await.unwrap();
        let (mut sender_a, conn_a) = hyper::client::conn::http1::handshake(TokioIo::new(stream_a))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn_a.await;
        });

        for _ in 0..2 {
            let req = HyperRequest::builder()
                .uri("/ok")
                .header("host", "127.0.0.1")
                .header("tailscale-user-login", "op@tail.net")
                .body(http_body_util::Empty::<bytes::Bytes>::new())
                .unwrap();
            let resp = sender_a.send_request(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let _ = resp.into_body().collect().await;
        }
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), 3);

        // Connection B: new connection where whois returns Err (CLI timeout/error) -> 503 and NOT cached.
        *provider.whois_result.write().unwrap() = Err("tailscale timeout".into());
        let stream_b = TcpStream::connect(bound_addr).await.unwrap();
        let (mut sender_b, conn_b) = hyper::client::conn::http1::handshake(TokioIo::new(stream_b))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn_b.await;
        });
        let req_b = HyperRequest::builder()
            .uri("/ok")
            .header("host", "127.0.0.1")
            .header("tailscale-user-login", "op@tail.net")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let resp_b = sender_b.send_request(req_b).await.unwrap();
        assert_eq!(resp_b.status(), StatusCode::SERVICE_UNAVAILABLE);
        let _ = resp_b.into_body().collect().await;
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), 4);

        // Because Err was not cached, recovering on the SAME keep-alive connection succeeds!
        *provider.whois_result.write().unwrap() = Ok("op@tail.net".into());
        let req_b2 = HyperRequest::builder()
            .uri("/ok")
            .header("host", "127.0.0.1")
            .header("tailscale-user-login", "op@tail.net")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let resp_b2 = sender_b.send_request(req_b2).await.unwrap();
        assert_eq!(resp_b2.status(), StatusCode::OK);
        let _ = resp_b2.into_body().collect().await;
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), 5);

        // Identity mismatch returns 403.
        *provider.whois_result.write().unwrap() = Ok("other@tail.net".into());
        let stream_c = TcpStream::connect(bound_addr).await.unwrap();
        let (mut sender_c, conn_c) = hyper::client::conn::http1::handshake(TokioIo::new(stream_c))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn_c.await;
        });
        let req_c = HyperRequest::builder()
            .uri("/ok")
            .header("host", "127.0.0.1")
            .header("tailscale-user-login", "op@tail.net")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let resp_c = sender_c.send_request(req_c).await.unwrap();
        assert_eq!(resp_c.status(), StatusCode::FORBIDDEN);
        let _ = resp_c.into_body().collect().await;

        // IPv4-mapped IPv6 normalizes to plain IPv4 loopback.
        let mapped = SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), 44444);
        assert_eq!(
            normalize_whois_addr(mapped),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44444)
        );

        // Missing header short-circuits before calling whois_login.
        let calls_before = provider.whois_calls.load(Ordering::SeqCst);
        let stream_d = TcpStream::connect(bound_addr).await.unwrap();
        let (mut sender_d, conn_d) = hyper::client::conn::http1::handshake(TokioIo::new(stream_d))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn_d.await;
        });
        let req_d = HyperRequest::builder()
            .uri("/ok")
            .header("host", "127.0.0.1")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let resp_d = sender_d.send_request(req_d).await.unwrap();
        assert_eq!(resp_d.status(), StatusCode::FORBIDDEN);
        assert_eq!(provider.whois_calls.load(Ordering::SeqCst), calls_before);

        server.abort();
    }

    #[tokio::test]
    async fn peer_cred_unix_listener_accepts_same_uid_client() {
        let dir = unique_dir("uds");
        let sock = dir.join("test.sock");
        let std_l = StdUnixListener::bind(&sock).unwrap();
        let mut listener = PeerCredUnixListener::from_std(std_l).unwrap();

        let accept_task = tokio::spawn(async move {
            use axum::serve::Listener;
            let (mut stream, addr) = listener.accept().await;
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).await.unwrap();
            stream.write_all(addr.as_bytes()).await.unwrap();
        });

        let mut client = UnixStream::connect(&sock).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).await.unwrap();
        let reply_str = String::from_utf8(reply).unwrap();
        assert!(reply_str.starts_with("uid:"));
        accept_task.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
