use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use agy_core::config::resolve_hub_paths;
use agy_hub::{PeerScope, PeerTokenClaims, PeerTokenSigner};
use agy_protocol::session::SessionId;

#[derive(Debug, Clone, PartialEq, Eq)]
struct MintTokenArgs {
    scope: PeerScope,
    session_id: Option<String>,
}

fn parse_scope(raw: &str) -> Result<PeerScope, String> {
    match raw.trim() {
        "peer_read" => Ok(PeerScope::PeerRead),
        "organizer" | "organizer_triage" => Ok(PeerScope::OrganizerTriage),
        other => Err(format!(
            "invalid --scope '{other}' (expected peer_read or organizer)"
        )),
    }
}

fn parse_mint_token_args<I>(mut args: I) -> Result<MintTokenArgs, String>
where
    I: Iterator<Item = String>,
{
    let mut scope: Option<PeerScope> = None;
    let mut session_id: Option<String> = None;

    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--scope=") {
            scope = Some(parse_scope(val)?);
        } else if arg == "--scope" {
            let val = args
                .next()
                .ok_or_else(|| "missing value for --scope".to_string())?;
            scope = Some(parse_scope(&val)?);
        } else if let Some(val) = arg.strip_prefix("--session=") {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err("--session must not be empty".to_string());
            }
            session_id = Some(trimmed.to_string());
        } else if arg == "--session" {
            let val = args
                .next()
                .ok_or_else(|| "missing value for --session".to_string())?;
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err("--session must not be empty".to_string());
            }
            session_id = Some(trimmed.to_string());
        } else {
            return Err(format!("unknown argument '{arg}'"));
        }
    }

    let scope = scope.ok_or_else(|| "missing required --scope <peer_read|organizer>".to_string())?;
    Ok(MintTokenArgs { scope, session_id })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None => agy_hub::run_daemon().await,
        Some("mint-token") => {
            let parsed = match parse_mint_token_args(args) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!(
                        "error: {msg}\nusage: agy-hub mint-token --scope <peer_read|organizer> [--session <sess-id>]"
                    );
                    std::process::exit(2);
                }
            };
            let paths = resolve_hub_paths();
            let signer = PeerTokenSigner::load_or_create(paths.peer_hmac_key_path)?;
            let sid = SessionId::from(
                parsed
                    .session_id
                    .as_deref()
                    .unwrap_or("operator-cli"),
            );
            let claims = PeerTokenClaims {
                sid,
                acp_sid: None,
                scope: parsed.scope,
                iat_ms: now_ms(),
            };
            let token = signer.mint(&claims).map_err(io::Error::other)?;
            println!("{token}");
            Ok(())
        }
        Some(other) => {
            eprintln!(
                "unknown subcommand '{other}'\nusage: agy-hub [mint-token --scope <peer_read|organizer> [--session <sess-id>]]"
            );
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_token_cli_arg_parser_handles_scopes_and_optional_session() {
        let a1 = parse_mint_token_args(
            ["--scope", "peer_read"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(a1.scope, PeerScope::PeerRead);
        assert_eq!(a1.session_id, None);

        let a2 = parse_mint_token_args(
            ["--scope=organizer", "--session", "sess-4"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(a2.scope, PeerScope::OrganizerTriage);
        assert_eq!(a2.session_id.as_deref(), Some("sess-4"));

        assert!(parse_mint_token_args(std::iter::empty()).is_err());
        assert!(
            parse_mint_token_args(["--scope", "admin"].into_iter().map(String::from)).is_err()
        );
    }
}
