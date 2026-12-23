use std::process::Command;

pub const REMOTE_HTTPS_PORT: u16 = 9443;
pub const LOCAL_HUB_URL: &str = "http://127.0.0.1:8788";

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

fn run_tailscale(args: &[String]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("tailscale").args(args).status()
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

#[tokio::main]
async fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "on".into());
    match mode.as_str() {
        "on" => {
            let on_args = build_serve_on_args(REMOTE_HTTPS_PORT, LOCAL_HUB_URL);
            let status = run_tailscale(&on_args).expect("failed to execute tailscale serve on");
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
            eprintln!(
                "agy-remote active on https port {REMOTE_HTTPS_PORT} -> {LOCAL_HUB_URL}; press Ctrl+C or send SIGTERM to stop"
            );
            wait_for_shutdown_signal().await;
            let off_args = build_serve_off_args(REMOTE_HTTPS_PORT);
            let _ = run_tailscale(&off_args);
        }
        "off" => {
            let off_args = build_serve_off_args(REMOTE_HTTPS_PORT);
            let status = run_tailscale(&off_args).expect("failed to execute tailscale serve off");
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        "status" => {
            let status_args = build_serve_status_args();
            let status =
                run_tailscale(&status_args).expect("failed to execute tailscale serve status");
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        other => {
            eprintln!("usage: agy-remote [on|off|status] (got: {other})");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
