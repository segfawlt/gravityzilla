use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agy_protocol::session::{SessionId, SessionSummaryLite};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{PatchTriageRequest, PeerSessionView};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
const TOKEN_PREFIX: &str = "v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerScope {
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
pub enum ClientError {
    InvalidInput(String),
    Transport(String),
    Http { status: StatusCode, body: String },
    Decode(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::Transport(msg) => write!(f, "transport error: {msg}"),
            Self::Http { status, body } => {
                if body.trim().is_empty() {
                    write!(f, "HTTP {status}")
                } else {
                    write!(f, "HTTP {status}: {body}")
                }
            }
            Self::Decode(msg) => write!(f, "decode error: {msg}"),
        }
    }
}

impl std::error::Error for ClientError {}

pub fn resolve_peers_sock_from_env(
    agy_peers_sock: Option<&str>,
    xdg_runtime_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    if let Some(sock) = agy_peers_sock.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(sock);
    }
    if let Some(runtime) = xdg_runtime_dir
        .map(str::trim)
        .filter(|s| !s.is_empty() && Path::new(s).is_absolute())
    {
        return Path::new(runtime).join("agy/peers.sock");
    }
    if let Some(state) = xdg_state_home
        .map(str::trim)
        .filter(|s| !s.is_empty() && Path::new(s).is_absolute())
    {
        return Path::new(state).join("agy/peers.sock");
    }
    let base_home = home
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/tmp");
    Path::new(base_home).join(".local/state/agy/peers.sock")
}

pub fn resolve_peers_sock() -> PathBuf {
    let agy_peers_sock = std::env::var("AGY_PEERS_SOCK").ok();
    let xdg_runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    let xdg_state = std::env::var("XDG_STATE_HOME").ok();
    let home = std::env::var("HOME").ok();
    resolve_peers_sock_from_env(
        agy_peers_sock.as_deref(),
        xdg_runtime.as_deref(),
        xdg_state.as_deref(),
        home.as_deref(),
    )
}

pub fn resolve_peer_token() -> Option<String> {
    std::env::var("AGY_PEER_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn decode_unverified_claims(token: &str) -> Option<PeerTokenClaims> {
    let mut parts = token.trim().split('.');
    let prefix = parts.next()?;
    let claims_b64 = parts.next()?;
    let sig_b64 = parts.next()?;
    if parts.next().is_some()
        || prefix != TOKEN_PREFIX
        || claims_b64.is_empty()
        || sig_b64.is_empty()
    {
        return None;
    }
    let claims_bytes = URL_SAFE_NO_PAD.decode(claims_b64.as_bytes()).ok()?;
    serde_json::from_slice(&claims_bytes).ok()
}

pub fn bucket_to_str(bucket: TriageBucket) -> &'static str {
    match bucket {
        TriageBucket::NeedsDecision => "needs_decision",
        TriageBucket::Running => "running",
        TriageBucket::Parked => "parked",
        TriageBucket::Idle => "idle",
    }
}

pub fn parse_bucket(raw: &str) -> Result<TriageBucket, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "needs_decision" => Ok(TriageBucket::NeedsDecision),
        "running" => Ok(TriageBucket::Running),
        "parked" => Ok(TriageBucket::Parked),
        "idle" => Ok(TriageBucket::Idle),
        other => Err(format!(
            "invalid bucket '{other}' (expected needs_decision|running|parked|idle)"
        )),
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct PeerClient {
    sock_path: PathBuf,
    token: String,
}

impl PeerClient {
    pub fn new(sock_path: PathBuf, token: impl Into<String>) -> Self {
        Self {
            sock_path,
            token: token.into(),
        }
    }

    async fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path_and_query: &str,
        body_bytes: Bytes,
    ) -> Result<T, ClientError> {
        let req = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", self.token))
            .body(Full::new(body_bytes))
            .map_err(|e| ClientError::Transport(format!("request build: {e}")))?;

        let sock = self.sock_path.clone();
        let send_fut = async move {
            let stream = UnixStream::connect(&sock)
                .await
                .map_err(|e| ClientError::Transport(format!("connect {}: {e}", sock.display())))?;
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| ClientError::Transport(format!("http1 handshake: {e}")))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let resp = sender
                .send_request(req)
                .await
                .map_err(|e| ClientError::Transport(format!("request {path_and_query}: {e}")))?;
            let (parts, body) = resp.into_parts();
            Ok::<_, ClientError>((parts.status, body))
        };

        let (status, body) = tokio::time::timeout(REQUEST_TIMEOUT, send_fut)
            .await
            .map_err(|_| {
                ClientError::Transport(format!(
                    "request {path_and_query} timed out after {REQUEST_TIMEOUT:?}"
                ))
            })??;

        let collected = tokio::time::timeout(BODY_TIMEOUT, async {
            let mut body = body;
            let mut buf = Vec::new();
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| {
                    ClientError::Transport(format!("read body {path_and_query}: {e}"))
                })?;
                if let Ok(data) = frame.into_data() {
                    if buf.len().saturating_add(data.len()) > MAX_RESPONSE_BODY_BYTES {
                        return Err(ClientError::Transport(format!(
                            "response body on {path_and_query} exceeded {MAX_RESPONSE_BODY_BYTES} bytes"
                        )));
                    }
                    buf.extend_from_slice(&data);
                }
            }
            Ok::<_, ClientError>(Bytes::from(buf))
        })
        .await
        .map_err(|_| {
            ClientError::Transport(format!(
                "response body on {path_and_query} timed out after {BODY_TIMEOUT:?}"
            ))
        })??;

        if !status.is_success() {
            let body_txt = String::from_utf8_lossy(&collected).into_owned();
            return Err(ClientError::Http {
                status,
                body: body_txt,
            });
        }

        serde_json::from_slice::<T>(&collected)
            .map_err(|e| ClientError::Decode(format!("invalid JSON from {path_and_query}: {e}")))
    }

    pub async fn list_peers(
        &self,
        cluster: Option<&str>,
        bucket: Option<TriageBucket>,
        include_self: bool,
        limit: Option<usize>,
    ) -> Result<Vec<PeerSessionView>, ClientError> {
        let mut params = Vec::new();
        if include_self {
            params.push("include_self=true".to_string());
        }
        if let Some(c) = cluster.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("cluster={}", percent_encode(c)));
        }
        if let Some(b) = bucket {
            params.push(format!("bucket={}", bucket_to_str(b)));
        }
        if let Some(lim) = limit {
            if !(1..=50).contains(&lim) {
                return Err(ClientError::InvalidInput(format!(
                    "limit must be between 1 and 50 (got {lim})"
                )));
            }
            params.push(format!("limit={lim}"));
        }
        let path = if params.is_empty() {
            "/v1/peers".to_string()
        } else {
            format!("/v1/peers?{}", params.join("&"))
        };
        self.send_json(Method::GET, &path, Bytes::new()).await
    }

    pub async fn get_peer(&self, id: &str) -> Result<PeerSessionView, ClientError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(ClientError::InvalidInput(
                "session id must not be empty".to_string(),
            ));
        }
        let path = format!("/v1/peers/{}", percent_encode(trimmed));
        self.send_json(Method::GET, &path, Bytes::new()).await
    }

    pub async fn patch_triage(
        &self,
        id: &str,
        req: &PatchTriageRequest,
    ) -> Result<SessionSummaryLite, ClientError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(ClientError::InvalidInput(
                "session id must not be empty".to_string(),
            ));
        }
        let payload = serde_json::to_vec(req)
            .map(Bytes::from)
            .map_err(|e| ClientError::InvalidInput(format!("encode triage request: {e}")))?;
        let path = format!("/v1/sessions/{}/triage", percent_encode(trimmed));
        self.send_json(Method::PATCH, &path, payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_peers_sock_precedence_and_fallbacks() {
        assert_eq!(
            resolve_peers_sock_from_env(
                Some("/custom/peers.sock"),
                Some("/run/user/1000"),
                Some("/var/state"),
                Some("/home/u"),
            ),
            PathBuf::from("/custom/peers.sock")
        );
        assert_eq!(
            resolve_peers_sock_from_env(
                Some("   "),
                Some("/run/user/1000"),
                Some("/var/state"),
                Some("/home/u"),
            ),
            PathBuf::from("/run/user/1000/agy/peers.sock")
        );
        assert_eq!(
            resolve_peers_sock_from_env(
                None,
                Some("relative/run"),
                Some("/var/state"),
                Some("/home/u"),
            ),
            PathBuf::from("/var/state/agy/peers.sock")
        );
        assert_eq!(
            resolve_peers_sock_from_env(None, None, None, Some("/home/u")),
            PathBuf::from("/home/u/.local/state/agy/peers.sock")
        );
    }

    #[test]
    fn decode_claims_parses_valid_and_rejects_malformed() {
        let claims = PeerTokenClaims {
            sid: SessionId::from("sess-2"),
            acp_sid: Some("acp-123".into()),
            scope: PeerScope::OrganizerTriage,
            iat_ms: 1_700_000_000_000,
        };
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let token = format!("v1.{payload}.fakesig");
        assert_eq!(decode_unverified_claims(&token), Some(claims));

        assert_eq!(decode_unverified_claims(""), None);
        assert_eq!(decode_unverified_claims("v2.abc.def"), None);
        assert_eq!(decode_unverified_claims("v1.not-json.sig"), None);
        assert_eq!(decode_unverified_claims("v1.abc"), None);
    }

    #[tokio::test]
    async fn peer_client_caps_response_body_at_8mib() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixListener;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock = std::env::temp_dir().join(format!(
            "agy_ctl_cap_{}_{}.sock",
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let srv = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let payload_len = MAX_RESPONSE_BODY_BYTES + 1024;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {payload_len}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let chunk = vec![b' '; 64 * 1024];
            let mut sent = 0usize;
            while sent < payload_len {
                let n = chunk.len().min(payload_len - sent);
                if stream.write_all(&chunk[..n]).await.is_err() {
                    break;
                }
                sent += n;
            }
        });

        let client = PeerClient::new(sock.clone(), "v1.tok.sig");
        let err = client.list_peers(None, None, false, None).await.unwrap_err();
        assert!(
            matches!(err, ClientError::Transport(ref msg) if msg.contains("exceeded")),
            "expected body cap error, got {err:?}"
        );
        srv.abort();
        let _ = std::fs::remove_file(&sock);
    }
}
