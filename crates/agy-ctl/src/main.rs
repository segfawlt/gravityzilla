mod client;
mod mcp;

use std::collections::BTreeSet;
use std::process::ExitCode;

use agy_protocol::session::{SessionId, SessionSummaryLite};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{PatchTriageRequest, PeerSessionView};

use crate::client::{
    PeerClient, bucket_to_str, parse_bucket, resolve_peer_token, resolve_peers_sock,
};

#[derive(Debug, PartialEq, Eq)]
enum Command {
    PeersList {
        cluster: Option<String>,
        bucket: Option<TriageBucket>,
        include_self: bool,
        limit: Option<usize>,
        json: bool,
    },
    PeersGet {
        id: String,
        json: bool,
    },
    TriageSet {
        id: String,
        expected_rev: u64,
        parked: Option<bool>,
        cluster: Option<Option<String>>,
        waiting_on: Option<BTreeSet<SessionId>>,
        json: bool,
    },
    Mcp,
    Help,
}

fn usage() -> &'static str {
    "\
Usage:
  agy-ctl peers list [--cluster <slug>] [--bucket <needs_decision|running|parked|idle>] [--include-self] [--limit <1..50>] [--json]
  agy-ctl peers get <sess-id-or-acp-uuid> [--json]
  agy-ctl triage set <sess-id-or-acp-uuid> --expected-rev <u64> [--parked <true|false>] [--cluster <slug|none>] [--wait-on <id1,id2|none>] [--json]
  agy-ctl mcp
"
}

fn next_arg<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_bool(raw: &str, flag: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!("invalid boolean '{other}' for {flag} (expected true|false)")),
    }
}

fn parse_cli(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        return Ok(Command::Help);
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "mcp" => {
            if args.len() > 1 {
                return Err(format!("unexpected argument '{}' for 'mcp'", args[1]));
            }
            Ok(Command::Mcp)
        }
        "peers" => {
            let sub = args
                .get(1)
                .map(String::as_str)
                .ok_or_else(|| "missing subcommand for 'peers' (expected list|get)".to_string())?;
            match sub {
                "list" => {
                    let mut cluster = None;
                    let mut bucket = None;
                    let mut include_self = false;
                    let mut limit = None;
                    let mut json = false;
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--cluster" => {
                                let val = next_arg(args, &mut i, "--cluster")?;
                                cluster = Some(val.to_string());
                            }
                            "--bucket" => {
                                let val = next_arg(args, &mut i, "--bucket")?;
                                bucket = Some(parse_bucket(val)?);
                            }
                            "--include-self" => include_self = true,
                            "--limit" => {
                                let val = next_arg(args, &mut i, "--limit")?;
                                let parsed: usize = val
                                    .parse()
                                    .map_err(|_| format!("invalid integer '{val}' for --limit"))?;
                                if !(1..=50).contains(&parsed) {
                                    return Err(format!(
                                        "--limit must be between 1 and 50 (got {parsed})"
                                    ));
                                }
                                limit = Some(parsed);
                            }
                            "--json" => json = true,
                            "-h" | "--help" => return Ok(Command::Help),
                            other => return Err(format!("unknown option '{other}' for 'peers list'")),
                        }
                        i += 1;
                    }
                    Ok(Command::PeersList {
                        cluster,
                        bucket,
                        include_self,
                        limit,
                        json,
                    })
                }
                "get" => {
                    let mut id: Option<String> = None;
                    let mut json = false;
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--json" => json = true,
                            "-h" | "--help" => return Ok(Command::Help),
                            other if other.starts_with('-') => {
                                return Err(format!("unknown option '{other}' for 'peers get'"));
                            }
                            pos => {
                                if id.is_some() {
                                    return Err(format!(
                                        "unexpected positional argument '{pos}' for 'peers get'"
                                    ));
                                }
                                id = Some(pos.to_string());
                            }
                        }
                        i += 1;
                    }
                    let id = id.ok_or_else(|| {
                        "missing <sess-id-or-acp-uuid> for 'peers get'".to_string()
                    })?;
                    Ok(Command::PeersGet { id, json })
                }
                "-h" | "--help" => Ok(Command::Help),
                other => Err(format!("unknown 'peers' subcommand '{other}' (expected list|get)")),
            }
        }
        "triage" => {
            let sub = args
                .get(1)
                .map(String::as_str)
                .ok_or_else(|| "missing subcommand for 'triage' (expected set)".to_string())?;
            match sub {
                "set" => {
                    let mut id: Option<String> = None;
                    let mut expected_rev: Option<u64> = None;
                    let mut parked: Option<bool> = None;
                    let mut cluster: Option<Option<String>> = None;
                    let mut waiting_on: Option<BTreeSet<SessionId>> = None;
                    let mut json = false;
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--expected-rev" => {
                                let val = next_arg(args, &mut i, "--expected-rev")?;
                                let rev: u64 = val.parse().map_err(|_| {
                                    format!("invalid u64 '{val}' for --expected-rev")
                                })?;
                                expected_rev = Some(rev);
                            }
                            "--parked" => {
                                let val = next_arg(args, &mut i, "--parked")?;
                                parked = Some(parse_bool(val, "--parked")?);
                            }
                            "--cluster" => {
                                let val = next_arg(args, &mut i, "--cluster")?;
                                let trimmed = val.trim();
                                if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                                    cluster = Some(None);
                                } else {
                                    cluster = Some(Some(trimmed.to_string()));
                                }
                            }
                            "--wait-on" => {
                                let val = next_arg(args, &mut i, "--wait-on")?;
                                let trimmed = val.trim();
                                if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                                    waiting_on = Some(BTreeSet::new());
                                } else {
                                    let mut set = BTreeSet::new();
                                    for item in trimmed.split(',') {
                                        let s = item.trim();
                                        if !s.is_empty() {
                                            set.insert(SessionId::from(s));
                                        }
                                    }
                                    waiting_on = Some(set);
                                }
                            }
                            "--json" => json = true,
                            "-h" | "--help" => return Ok(Command::Help),
                            other if other.starts_with('-') => {
                                return Err(format!("unknown option '{other}' for 'triage set'"));
                            }
                            pos => {
                                if id.is_some() {
                                    return Err(format!(
                                        "unexpected positional argument '{pos}' for 'triage set'"
                                    ));
                                }
                                id = Some(pos.to_string());
                            }
                        }
                        i += 1;
                    }
                    let id = id.ok_or_else(|| {
                        "missing <sess-id-or-acp-uuid> for 'triage set'".to_string()
                    })?;
                    let expected_rev = expected_rev
                        .ok_or_else(|| "missing required --expected-rev <u64>".to_string())?;
                    Ok(Command::TriageSet {
                        id,
                        expected_rev,
                        parked,
                        cluster,
                        waiting_on,
                        json,
                    })
                }
                "-h" | "--help" => Ok(Command::Help),
                other => Err(format!("unknown 'triage' subcommand '{other}' (expected set)")),
            }
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn print_peers_list(peers: &[PeerSessionView]) {
    if peers.is_empty() {
        println!("(no matching peer sessions)");
        return;
    }
    for p in peers {
        let bucket = p.bucket.map(bucket_to_str).unwrap_or("-");
        let cluster = p.cluster.as_deref().unwrap_or("-");
        let self_tag = if p.is_self { " [self]" } else { "" };
        println!(
            "{}{}  bucket={}  phase={:?}  rev={}  parked={}  cluster={}  title={}",
            p.id, self_tag, bucket, p.phase, p.triage_rev, p.parked, cluster, p.title
        );
    }
}

fn print_peer_detail(p: &PeerSessionView) {
    let bucket = p.bucket.map(bucket_to_str).unwrap_or("-");
    println!("id:          {}", p.id);
    if let Some(ref acp) = p.acp_session_id {
        println!("acp_id:      {acp}");
    }
    println!("title:       {}", p.title);
    println!("cwd:         {}", p.cwd);
    println!("bucket:      {bucket}");
    println!("phase:       {:?}", p.phase);
    println!("triage_rev:  {}", p.triage_rev);
    println!("parked:      {}", p.parked);
    println!("cluster:     {}", p.cluster.as_deref().unwrap_or("-"));
    if !p.waiting_on.is_empty() {
        let ids: Vec<&str> = p.waiting_on.iter().map(SessionId::as_str).collect();
        println!("waiting_on:  {}", ids.join(","));
    }
    if let Some(ref branch) = p.git_branch {
        println!("git_branch:  {branch}");
    }
    if !p.dirty_files.is_empty() {
        println!("dirty_files: {}", p.dirty_files.join(", "));
    }
    if let Some(ref goal) = p.margin_goal {
        println!("margin_goal: {goal}");
    }
    if let Some(ref outcome) = p.margin_outcome {
        println!("margin_out:  {outcome}");
    }
}

fn print_triage_summary(s: &SessionSummaryLite) {
    let bucket = s.bucket.map(bucket_to_str).unwrap_or("-");
    let waiting: Vec<&str> = s.triage.waiting_on.iter().map(SessionId::as_str).collect();
    println!(
        "{}  bucket={}  triage_rev={}  parked={}  cluster={}  waiting_on={}",
        s.id,
        bucket,
        s.triage.rev,
        s.lifecycle.is_parked(),
        s.triage.cluster.as_deref().unwrap_or("-"),
        if waiting.is_empty() {
            "-".to_string()
        } else {
            waiting.join(",")
        }
    );
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_cli(&args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };

    match cmd {
        Command::Help => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Command::Mcp => {
            if let Err(err) = mcp::serve_stdio().await {
                eprintln!("mcp error: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Command::PeersList {
            cluster,
            bucket,
            include_self,
            limit,
            json,
        } => {
            let Some(token) = resolve_peer_token() else {
                eprintln!("error: AGY_PEER_TOKEN is not set");
                return ExitCode::FAILURE;
            };
            let client = PeerClient::new(resolve_peers_sock(), token);
            match client
                .list_peers(cluster.as_deref(), bucket, include_self, limit)
                .await
            {
                Ok(peers) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&peers).unwrap());
                    } else {
                        print_peers_list(&peers);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::PeersGet { id, json } => {
            let Some(token) = resolve_peer_token() else {
                eprintln!("error: AGY_PEER_TOKEN is not set");
                return ExitCode::FAILURE;
            };
            let client = PeerClient::new(resolve_peers_sock(), token);
            match client.get_peer(&id).await {
                Ok(peer) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&peer).unwrap());
                    } else {
                        print_peer_detail(&peer);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::TriageSet {
            id,
            expected_rev,
            parked,
            cluster,
            waiting_on,
            json,
        } => {
            let Some(token) = resolve_peer_token() else {
                eprintln!("error: AGY_PEER_TOKEN is not set");
                return ExitCode::FAILURE;
            };
            let client = PeerClient::new(resolve_peers_sock(), token);
            let req = PatchTriageRequest {
                expected_triage_rev: expected_rev,
                parked,
                cluster,
                waiting_on,
                heavy_next: None,
                disposition: None,
            };
            match client.patch_triage(&id, &req).await {
                Ok(summary) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&summary).unwrap());
                    } else {
                        print_triage_summary(&summary);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cli_covers_all_subcommands() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();

        assert_eq!(parse_cli(&s(&["mcp"])).unwrap(), Command::Mcp);

        assert_eq!(
            parse_cli(&s(&[
                "peers",
                "list",
                "--cluster",
                "ops",
                "--bucket",
                "needs_decision",
                "--include-self",
                "--limit",
                "25",
                "--json"
            ]))
            .unwrap(),
            Command::PeersList {
                cluster: Some("ops".into()),
                bucket: Some(TriageBucket::NeedsDecision),
                include_self: true,
                limit: Some(25),
                json: true,
            }
        );

        assert_eq!(
            parse_cli(&s(&["peers", "get", "sess-3", "--json"])).unwrap(),
            Command::PeersGet {
                id: "sess-3".into(),
                json: true,
            }
        );

        assert_eq!(
            parse_cli(&s(&[
                "triage",
                "set",
                "sess-3",
                "--expected-rev",
                "4",
                "--parked",
                "true",
                "--cluster",
                "none",
                "--wait-on",
                "sess-1,sess-2",
                "--json"
            ]))
            .unwrap(),
            Command::TriageSet {
                id: "sess-3".into(),
                expected_rev: 4,
                parked: Some(true),
                cluster: Some(None),
                waiting_on: Some(BTreeSet::from([
                    SessionId::from("sess-1"),
                    SessionId::from("sess-2"),
                ])),
                json: true,
            }
        );

        assert_eq!(
            parse_cli(&s(&[
                "triage",
                "set",
                "sess-3",
                "--expected-rev",
                "4",
                "--wait-on",
                "none"
            ]))
            .unwrap(),
            Command::TriageSet {
                id: "sess-3".into(),
                expected_rev: 4,
                parked: None,
                cluster: None,
                waiting_on: Some(BTreeSet::new()),
                json: false,
            }
        );

        assert!(parse_cli(&s(&["peers", "list", "--limit", "51"])).is_err());
        assert!(parse_cli(&s(&["triage", "set", "sess-1"])).is_err());
    }
}
