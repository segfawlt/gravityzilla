use std::process::{Command, Stdio};

use serde_json::Value;

pub const REMOTE_HTTPS_PORT: u16 = 9443;
pub const LOCAL_HUB_URL: &str = "http://127.0.0.1:8788";
const USAGE: &str = "usage: agy-remote [on|fg|off|status [--json]]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCmd {
    On,
    Fg,
    Off,
    Status { json: bool },
}

pub fn parse_cli_args(args: &[String]) -> Result<RemoteCmd, String> {
    match args {
        [] => Ok(RemoteCmd::On),
        [cmd] if cmd == "on" => Ok(RemoteCmd::On),
        [cmd] if cmd == "fg" => Ok(RemoteCmd::Fg),
        [cmd] if cmd == "off" => Ok(RemoteCmd::Off),
        [cmd] if cmd == "status" => Ok(RemoteCmd::Status { json: false }),
        [cmd, flag] if cmd == "status" && flag == "--json" => Ok(RemoteCmd::Status { json: true }),
        _ => Err(USAGE.to_string()),
    }
}

pub fn build_serve_on_args(port: u16, target_url: &str) -> Vec<String> {
    vec![
        "serve".into(),
        "--bg".into(),
        format!("--https={port}"),
        target_url.into(),
    ]
}

pub fn build_serve_off_args(port: u16) -> Vec<String> {
    vec!["serve".into(), format!("--https={port}"), "off".into()]
}

pub fn build_serve_status_args() -> Vec<String> {
    vec!["serve".into(), "status".into()]
}

pub fn build_serve_status_json_args() -> Vec<String> {
    vec!["serve".into(), "status".into(), "--json".into()]
}

fn target_matches(proxy: &str, target_url: &str) -> bool {
    let norm_proxy = proxy.trim().trim_end_matches('/');
    let norm_target = target_url.trim().trim_end_matches('/');
    norm_proxy == norm_target
}

fn web_entry_matches(host_port: &str, entry: &Value, port: u16, target_url: &str) -> bool {
    let port_suffix = format!(":{port}");
    if !host_port.ends_with(&port_suffix) {
        return false;
    }
    let Some(handlers) = entry.get("Handlers").and_then(Value::as_object) else {
        return false;
    };
    handlers.values().any(|h| {
        h.get("Proxy")
            .and_then(Value::as_str)
            .is_some_and(|p| target_matches(p, target_url))
    })
}

pub fn is_serve_active(tailscale_status: &Value, port: u16, target_url: &str) -> bool {
    let has_port_tcp = tailscale_status
        .get("TCP")
        .and_then(Value::as_object)
        .is_some_and(|tcp| tcp.contains_key(&port.to_string()));
    let has_web_proxy = tailscale_status
        .get("Web")
        .and_then(Value::as_object)
        .is_some_and(|web| {
            web.iter()
                .any(|(host_port, entry)| web_entry_matches(host_port, entry, port, target_url))
        });
    if has_web_proxy {
        return true;
    }
    has_port_tcp
        && tailscale_status
            .get("TCP")
            .and_then(Value::as_object)
            .and_then(|tcp| tcp.get(&port.to_string()))
            .and_then(|cfg| cfg.get("TCPForward").and_then(Value::as_str))
            .is_some_and(|fwd| {
                let target_host_port = target_url
                    .trim_start_matches("http://")
                    .trim_start_matches("https://")
                    .trim_end_matches('/');
                fwd.trim() == target_host_port
            })
}

pub fn format_status_json(raw_stdout: &str, port: u16, target_url: &str) -> String {
    let parsed: Value = serde_json::from_str(raw_stdout.trim()).unwrap_or(Value::Null);
    let active = is_serve_active(&parsed, port, target_url);
    serde_json::json!({
        "active": active,
        "https_port": port,
        "target": target_url,
        "tailscale_status": parsed,
    })
    .to_string()
}

fn run_tailscale(args: &[String]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("tailscale").args(args).status()
}

fn run_tailscale_capture(args: &[String]) -> std::io::Result<std::process::Output> {
    Command::new("tailscale")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn run_on() -> i32 {
    let on_args = build_serve_on_args(REMOTE_HTTPS_PORT, LOCAL_HUB_URL);
    match run_tailscale(&on_args) {
        Ok(status) if status.success() => {
            eprintln!("agy-remote enabled on https port {REMOTE_HTTPS_PORT} -> {LOCAL_HUB_URL}");
            0
        }
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("failed to execute tailscale serve on: {err}");
            1
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_cli_args(&args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };

    match cmd {
        RemoteCmd::On => {
            let code = run_on();
            if code != 0 {
                std::process::exit(code);
            }
        }
        RemoteCmd::Fg => {
            let code = run_on();
            if code != 0 {
                std::process::exit(code);
            }
            eprintln!("agy-remote running in foreground; press Ctrl+C or send SIGTERM to stop");
            wait_for_shutdown_signal().await;
            let off_args = build_serve_off_args(REMOTE_HTTPS_PORT);
            let _ = run_tailscale(&off_args);
        }
        RemoteCmd::Off => {
            let off_args = build_serve_off_args(REMOTE_HTTPS_PORT);
            match run_tailscale(&off_args) {
                Ok(status) if status.success() => {}
                Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                Err(err) => {
                    eprintln!("failed to execute tailscale serve off: {err}");
                    std::process::exit(1);
                }
            }
        }
        RemoteCmd::Status { json: false } => {
            let status_args = build_serve_status_args();
            match run_tailscale(&status_args) {
                Ok(status) if status.success() => {}
                Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                Err(err) => {
                    eprintln!("failed to execute tailscale serve status: {err}");
                    std::process::exit(1);
                }
            }
        }
        RemoteCmd::Status { json: true } => {
            let status_args = build_serve_status_json_args();
            let output = match run_tailscale_capture(&status_args) {
                Ok(out) => out,
                Err(err) => {
                    eprintln!("failed to execute tailscale serve status --json: {err}");
                    std::process::exit(1);
                }
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            println!(
                "{}",
                format_status_json(&stdout, REMOTE_HTTPS_PORT, LOCAL_HUB_URL)
            );
            if !output.status.success() {
                std::process::exit(output.status.code().unwrap_or(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_subcommands_and_rejects_unknown_flags() {
        assert_eq!(parse_cli_args(&[]), Ok(RemoteCmd::On));
        assert_eq!(parse_cli_args(&["on".into()]), Ok(RemoteCmd::On));
        assert_eq!(parse_cli_args(&["fg".into()]), Ok(RemoteCmd::Fg));
        assert_eq!(parse_cli_args(&["off".into()]), Ok(RemoteCmd::Off));
        assert_eq!(
            parse_cli_args(&["status".into()]),
            Ok(RemoteCmd::Status { json: false })
        );
        assert_eq!(
            parse_cli_args(&["status".into(), "--json".into()]),
            Ok(RemoteCmd::Status { json: true })
        );
        assert_eq!(
            parse_cli_args(&["bogus".into()]),
            Err("usage: agy-remote [on|fg|off|status [--json]]".into())
        );
        assert_eq!(
            parse_cli_args(&["status".into(), "--yaml".into()]),
            Err("usage: agy-remote [on|fg|off|status [--json]]".into())
        );
    }

    #[test]
    fn exact_tailscale_serve_argv() {
        assert_eq!(
            build_serve_on_args(9443, "http://127.0.0.1:8788"),
            vec!["serve", "--bg", "--https=9443", "http://127.0.0.1:8788"]
        );
        assert_eq!(
            build_serve_off_args(9443),
            vec!["serve", "--https=9443", "off"]
        );
        assert_eq!(build_serve_status_args(), vec!["serve", "status"]);
        assert_eq!(
            build_serve_status_json_args(),
            vec!["serve", "status", "--json"]
        );
    }

    #[test]
    fn status_json_detects_active_port_and_target_without_false_positives() {
        let active_raw = r#"{
            "TCP": {"9443": {"HTTPS": true}},
            "Web": {
                "host.ts.net:9443": {
                    "Handlers": {"/": {"Proxy": "http://127.0.0.1:8788"}}
                }
            }
        }"#;
        let out: Value =
            serde_json::from_str(&format_status_json(active_raw, 9443, "http://127.0.0.1:8788"))
                .unwrap();
        assert_eq!(out["active"], true);
        assert_eq!(out["https_port"], 9443);
        assert_eq!(out["target"], "http://127.0.0.1:8788");
        assert!(out["tailscale_status"]["Web"].is_object());

        let wrong_port = r#"{
            "TCP": {"8443": {"HTTPS": true}},
            "Web": {
                "host.ts.net:8443": {
                    "Handlers": {"/": {"Proxy": "http://127.0.0.1:8788"}}
                }
            }
        }"#;
        let out_wp: Value =
            serde_json::from_str(&format_status_json(wrong_port, 9443, "http://127.0.0.1:8788"))
                .unwrap();
        assert_eq!(out_wp["active"], false);

        let wrong_target = r#"{
            "TCP": {"9443": {"HTTPS": true}},
            "Web": {
                "host.ts.net:9443": {
                    "Handlers": {"/": {"Proxy": "http://127.0.0.1:9999"}}
                }
            }
        }"#;
        let out_wt: Value =
            serde_json::from_str(&format_status_json(wrong_target, 9443, "http://127.0.0.1:8788"))
                .unwrap();
        assert_eq!(out_wt["active"], false);

        let empty: Value =
            serde_json::from_str(&format_status_json("", 9443, "http://127.0.0.1:8788")).unwrap();
        assert_eq!(empty["active"], false);
        assert!(empty["tailscale_status"].is_null());
    }
}
