use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const MAX_CHILD_PIPE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedPipeOutput {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

pub async fn read_pipe_draining<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> std::io::Result<BoundedPipeOutput> {
    let (mut bytes, mut truncated, mut buf) = (Vec::new(), false, [0u8; 8192]);
    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let rem = max_bytes.saturating_sub(bytes.len());
        if rem > 0 {
            let take = n.min(rem);
            bytes.extend_from_slice(&buf[..take]);
            if n > take {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    Ok(BoundedPipeOutput { bytes, truncated })
}

fn is_exec(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn canonical_exec_within(candidate: &Path, root: &Path) -> Option<PathBuf> {
    let canon_root = fs::canonicalize(root).ok()?;
    let canon_cand = fs::canonicalize(candidate).ok()?;
    if canon_cand.starts_with(&canon_root) && is_exec(&canon_cand) {
        Some(canon_cand)
    } else {
        None
    }
}

fn parse_version_segments(path: &Path) -> Vec<u64> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.strip_prefix("v_")
        .unwrap_or(name)
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u64>().ok())
        .collect()
}

pub fn resolve_agy_agent_command() -> Option<(PathBuf, Vec<String>)> {
    resolve_agy_agent_command_with_env(
        std::env::var_os("AGY_AGENT_BIN").as_deref(),
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_DATA_HOME").as_deref(),
    )
}

pub fn resolve_agy_cli_binary() -> Option<PathBuf> {
    resolve_agy_agent_command().and_then(|(path, args)| (!args.is_empty()).then_some(path))
}

pub fn resolve_agy_agent_command_with_env(
    agy_agent_bin: Option<&std::ffi::OsStr>,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    xdg_data_home: Option<&std::ffi::OsStr>,
) -> Option<(PathBuf, Vec<String>)> {
    if let Some(explicit) = agy_agent_bin {
        let p = PathBuf::from(explicit);
        if is_exec(&p) {
            return Some((p, vec!["acp".into()]));
        }
    }
    if let Some(pv) = path_var {
        for d in std::env::split_paths(pv) {
            let c = d.join("agy");
            if is_exec(&c) {
                return Some((c, vec!["acp".into()]));
            }
        }
    }
    if let Some(h) = home.filter(|v| !v.is_empty()) {
        let local_bin = PathBuf::from(h).join(".local/bin/agy");
        if is_exec(&local_bin) {
            return Some((local_bin, vec!["acp".into()]));
        }
    }
    let data = xdg_data_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        })?;
    let reg_root = data.join("zed/external_agents/registry/antigravity-acp");
    let mut vers: Vec<PathBuf> = fs::read_dir(&reg_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("v_"))
        })
        .collect();
    vers.sort_by(|a, b| {
        parse_version_segments(b)
            .cmp(&parse_version_segments(a))
            .then_with(|| b.cmp(a))
    });
    for v in vers {
        if let Ok(es) = fs::read_dir(&v) {
            for e in es.flatten() {
                if let Some(safe) = canonical_exec_within(&e.path(), &reg_root) {
                    return Some((safe, Vec::new()));
                }
            }
        }
    }
    None
}

pub fn is_allowed_worker_env_key(key: &str) -> bool {
    if matches!(
        key,
        "AGY_HUB_SOCK"
            | "AGY_HUB_URL"
            | "AGY_PEERS_SOCK"
            | "AGY_PEER_TOKEN"
            | "LISTEN_FDS"
            | "LISTEN_PID"
            | "LISTEN_FDNAMES"
    ) {
        return false;
    }
    matches!(
        key,
        "PATH"
            | "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "LANG"
            | "TERM"
            | "COLORTERM"
            | "TMPDIR"
            | "SSH_AUTH_SOCK"
            | "DBUS_SESSION_BUS_ADDRESS"
            | "WAYLAND_DISPLAY"
            | "DISPLAY"
            | "EDITOR"
            | "VISUAL"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "PNPM_HOME"
            | "BUN_INSTALL"
            | "AGY_DIAGNOSTICS_HOME"
            | "AGY_COMPOUND_HOME"
            | "AGY_PSTACK_HOME"
            | "AGY_MARGIN_NO_TOPICS_WORKER"
            | "AGY_MARGIN_NO_OUTCOME_WORKER"
            | "AGY_MARGIN_LLM_WORKERS"
            | "AGY_MARGIN_TOPICS_MODEL"
            | "AGY_MARGIN_OUTCOME_MODEL"
            | "GOPATH"
            | "VIRTUAL_ENV"
            | "NVM_DIR"
            | "NODE_EXTRA_CA_CERTS"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "NO_PROXY"
            | "http_proxy"
            | "https_proxy"
            | "no_proxy"
    ) || key.starts_with("LC_")
        || key.starts_with("XDG_")
        || key.starts_with("GIT_")
        || key.starts_with("SSL_CERT_")
        || key.starts_with("GOOGLE_")
        || key.starts_with("GEMINI_")
        || key.starts_with("ANTHROPIC_")
        || key.starts_with("OPENAI_")
        || key.starts_with("MISE_")
        || key.starts_with("RTK_")
}

fn merge_required_worker_path(
    path_val: Option<&std::ffi::OsStr>,
    home_val: Option<&std::ffi::OsStr>,
    cargo_home_val: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    let home = home_val.filter(|v| !v.is_empty());
    let cargo_bin = cargo_home_val
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("bin"))
        .or_else(|| home.map(|h| PathBuf::from(h).join(".cargo/bin")));
    let mut required: Vec<PathBuf> = Vec::with_capacity(2);
    if let Some(h) = home {
        required.push(PathBuf::from(h).join(".local/bin"));
    }
    if let Some(cb) = cargo_bin
        && !required.iter().any(|p| p == &cb)
    {
        required.push(cb);
    }

    let existing: Vec<PathBuf> = match path_val.filter(|p| !p.is_empty()) {
        Some(p) => std::env::split_paths(p).collect(),
        None => vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ],
    };
    let missing: Vec<PathBuf> = required
        .into_iter()
        .filter(|req| !existing.iter().any(|p| p == req))
        .collect();
    if !missing.is_empty() {
        let mut merged = Vec::with_capacity(missing.len() + existing.len());
        merged.extend(missing);
        merged.extend(existing);
        return std::env::join_paths(merged).ok();
    }
    if path_val.is_none_or(|p| p.is_empty()) {
        return std::env::join_paths(existing).ok();
    }
    None
}

pub fn apply_terminal_env_overrides<I, K, V, J, EK, EV>(
    cmd: &mut tokio::process::Command,
    base_vars: I,
    extra_env: J,
    peers_sock: Option<&Path>,
    peer_token: Option<&str>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
    J: IntoIterator<Item = (EK, EV)>,
    EK: AsRef<std::ffi::OsStr>,
    EV: AsRef<std::ffi::OsStr>,
{
    cmd.env_clear();
    let mut home_val: Option<std::ffi::OsString> = None;
    let mut cargo_home_val: Option<std::ffi::OsString> = None;
    let mut path_val: Option<std::ffi::OsString> = None;
    let mut apply_pair = |k: &std::ffi::OsStr, v: &std::ffi::OsStr| {
        if let Some(ks) = k.to_str()
            && is_allowed_worker_env_key(ks)
        {
            match ks {
                "HOME" => home_val = (!v.is_empty()).then(|| v.to_os_string()),
                "CARGO_HOME" => cargo_home_val = (!v.is_empty()).then(|| v.to_os_string()),
                "PATH" => path_val = Some(v.to_os_string()),
                _ => {}
            }
            cmd.env(k, v);
        }
    };
    for (k, v) in base_vars {
        apply_pair(k.as_ref(), v.as_ref());
    }
    for (k, v) in extra_env {
        apply_pair(k.as_ref(), v.as_ref());
    }
    if let Some(joined) = merge_required_worker_path(
        path_val.as_deref(),
        home_val.as_deref(),
        cargo_home_val.as_deref(),
    ) {
        cmd.env("PATH", joined);
    }
    if let Some(sock) = peers_sock {
        cmd.env("AGY_PEERS_SOCK", sock);
    }
    if let Some(tok) = peer_token
        && !tok.is_empty()
    {
        cmd.env("AGY_PEER_TOKEN", tok);
    }
}

pub fn apply_clean_worker_env_from<I, K, V>(
    cmd: &mut tokio::process::Command,
    vars: I,
    peers_sock: Option<&Path>,
    peer_token: Option<&str>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    apply_terminal_env_overrides(
        cmd,
        vars,
        std::iter::empty::<(&str, &str)>(),
        peers_sock,
        peer_token,
    );
}

pub fn apply_clean_worker_env(
    cmd: &mut tokio::process::Command,
    peers_sock: Option<&Path>,
    peer_token: Option<&str>,
) {
    apply_clean_worker_env_from(cmd, std::env::vars_os(), peers_sock, peer_token);
}

pub fn configure_child_safety(cmd: &mut tokio::process::Command) {
    cmd.kill_on_drop(true);
    cmd.env_remove("LISTEN_PID")
        .env_remove("LISTEN_FDS")
        .env_remove("LISTEN_FDNAMES");
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub fn terminate_process_group(pid: u32) {
    if pid > 1
        && let Ok(pgid) = i32::try_from(pid)
    {
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGTERM);
            let _ = libc::kill(pgid, libc::SIGTERM);
        }
    }
}

pub fn kill_process_group(pid: u32) {
    if pid > 1
        && let Ok(pgid) = i32::try_from(pid)
    {
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
            let _ = libc::kill(pgid, libc::SIGKILL);
        }
    }
}

/// Parses Linux `/proc/<pid>/stat` and returns field 22 (`starttime` ticks)
/// if the process is live (not `'Z'` zombie or `'X'` dead).
pub fn parse_proc_stat_live_start_ticks(stat_line: &str) -> Option<u64> {
    let rparen = stat_line.rfind(')')?;
    let after = stat_line.get(rparen + 1..)?.trim_start();
    let mut fields = after.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // `state` is field 3; field 22 is index 18 in the remaining iterator (19th from field 3).
    fields.nth(18)?.parse::<u64>().ok()
}

pub fn read_proc_start_ticks(pid: u32) -> Option<u64> {
    if pid <= 1 {
        return None;
    }
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat_live_start_ticks(&raw)
}

pub async fn reap_orphaned_worker_pids(pids: Vec<(u32, u64)>) {
    let matched: Vec<(u32, u64)> = pids
        .into_iter()
        .filter(|&(pid, expected_ticks)| {
            pid > 1 && read_proc_start_ticks(pid) == Some(expected_ticks)
        })
        .collect();
    if matched.is_empty() {
        return;
    }
    for &(pid, _) in &matched {
        terminate_process_group(pid);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let still_alive = matched
            .iter()
            .any(|&(pid, ticks)| read_proc_start_ticks(pid) == Some(ticks));
        if !still_alive || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    for &(pid, ticks) in &matched {
        if read_proc_start_ticks(pid) == Some(ticks) {
            kill_process_group(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn drains_2mib_stdout_without_deadlock() {
        let (mut writer, reader) = tokio::io::duplex(4096);
        let producer = tokio::spawn(async move {
            let chunk = vec![b'A'; 64 * 1024];
            for _ in 0..32 {
                writer.write_all(&chunk).await.unwrap();
            }
            writer.shutdown().await.unwrap();
        });
        let out = read_pipe_draining(reader, MAX_CHILD_PIPE_BYTES).await.unwrap();
        producer.await.unwrap();
        assert_eq!(out.bytes.len(), MAX_CHILD_PIPE_BYTES);
        assert!(out.truncated);
    }

    #[test]
    fn numeric_version_sort_prefers_v10_over_v9() {
        let mut dirs = [
            PathBuf::from("/r/v_1_9_0"),
            PathBuf::from("/r/v_1_10_0"),
            PathBuf::from("/r/v_2_0_0"),
        ];
        dirs.sort_by(|a, b| {
            parse_version_segments(b)
                .cmp(&parse_version_segments(a))
                .then_with(|| b.cmp(a))
        });
        assert_eq!(dirs[0], PathBuf::from("/r/v_2_0_0"));
        assert_eq!(dirs[1], PathBuf::from("/r/v_1_10_0"));
        assert_eq!(dirs[2], PathBuf::from("/r/v_1_9_0"));
    }

    #[test]
    fn resolves_local_bin_agy_when_missing_from_path() {
        let home = std::env::temp_dir().join(format!("agy_local_bin_{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let local_bin = home.join(".local/bin");
        fs::create_dir_all(&local_bin).unwrap();
        let agy_bin = local_bin.join("agy");
        fs::write(&agy_bin, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&agy_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let resolved = resolve_agy_agent_command_with_env(
            None,
            Some(std::ffi::OsStr::new("/nonexistent/bin")),
            Some(home.as_os_str()),
            Some(home.join(".local/share").as_os_str()),
        );
        assert_eq!(resolved, Some((agy_bin, vec!["acp".into()])));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn proc_stat_parser_handles_parens_spaces_and_zombies() {
        let normal = "1234 (agy acp) S 1 1234 1234 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654 100 50";
        assert_eq!(parse_proc_stat_live_start_ticks(normal), Some(987654));

        let parens = "5678 (my ) weird (proc) R 1 5678 5678 0 -1 0 1 0 0 0 0 0 0 0 20 0 1 0 424242 100 50";
        assert_eq!(parse_proc_stat_live_start_ticks(parens), Some(424242));

        let zombie = "9999 (agy) Z 1 9999 9999 0 -1 0 1 0 0 0 0 0 0 0 20 0 1 0 11111 0 0";
        assert_eq!(parse_proc_stat_live_start_ticks(zombie), None);
    }

    #[test]
    fn worker_env_allowlist_strips_hub_sockets_and_systemd_fds() {
        assert!(is_allowed_worker_env_key("PATH"));
        assert!(is_allowed_worker_env_key("HOME"));
        assert!(is_allowed_worker_env_key("LC_ALL"));
        assert!(is_allowed_worker_env_key("XDG_RUNTIME_DIR"));
        assert!(is_allowed_worker_env_key("GIT_AUTHOR_NAME"));
        assert!(is_allowed_worker_env_key("SSL_CERT_FILE"));
        assert!(is_allowed_worker_env_key("GEMINI_API_KEY"));
        assert!(is_allowed_worker_env_key("ANTHROPIC_API_KEY"));
        assert!(is_allowed_worker_env_key("OPENAI_API_KEY"));
        assert!(is_allowed_worker_env_key("GOOGLE_CLOUD_PROJECT"));
        assert!(is_allowed_worker_env_key("DBUS_SESSION_BUS_ADDRESS"));
        assert!(is_allowed_worker_env_key("WAYLAND_DISPLAY"));
        assert!(is_allowed_worker_env_key("DISPLAY"));
        assert!(is_allowed_worker_env_key("COLORTERM"));
        assert!(is_allowed_worker_env_key("EDITOR"));
        assert!(is_allowed_worker_env_key("VISUAL"));
        assert!(is_allowed_worker_env_key("CARGO_HOME"));
        assert!(is_allowed_worker_env_key("RUSTUP_HOME"));
        assert!(is_allowed_worker_env_key("PNPM_HOME"));
        assert!(is_allowed_worker_env_key("BUN_INSTALL"));
        assert!(is_allowed_worker_env_key("GOPATH"));
        assert!(is_allowed_worker_env_key("VIRTUAL_ENV"));
        assert!(is_allowed_worker_env_key("NVM_DIR"));
        assert!(is_allowed_worker_env_key("NODE_EXTRA_CA_CERTS"));
        assert!(is_allowed_worker_env_key("MISE_SHELL"));
        assert!(is_allowed_worker_env_key("RTK_BIN"));
        assert!(is_allowed_worker_env_key("AGY_DIAGNOSTICS_HOME"));
        assert!(is_allowed_worker_env_key("AGY_COMPOUND_HOME"));
        assert!(is_allowed_worker_env_key("AGY_PSTACK_HOME"));
        assert!(is_allowed_worker_env_key("AGY_MARGIN_NO_TOPICS_WORKER"));
        assert!(is_allowed_worker_env_key("AGY_MARGIN_NO_OUTCOME_WORKER"));
        assert!(is_allowed_worker_env_key("AGY_MARGIN_LLM_WORKERS"));
        assert!(is_allowed_worker_env_key("AGY_MARGIN_TOPICS_MODEL"));
        assert!(is_allowed_worker_env_key("AGY_MARGIN_OUTCOME_MODEL"));

        assert!(!is_allowed_worker_env_key("AGY_HUB_SOCK"));
        assert!(!is_allowed_worker_env_key("AGY_HUB_URL"));
        assert!(!is_allowed_worker_env_key("AGY_PEERS_SOCK"));
        assert!(!is_allowed_worker_env_key("AGY_PEER_TOKEN"));
        assert!(!is_allowed_worker_env_key("LISTEN_FDS"));
        assert!(!is_allowed_worker_env_key("LISTEN_PID"));
        assert!(!is_allowed_worker_env_key("LISTEN_FDNAMES"));
        assert!(!is_allowed_worker_env_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!is_allowed_worker_env_key("MY_RANDOM_SECRET"));

        let mut cmd = tokio::process::Command::new("sh");
        apply_clean_worker_env_from(
            &mut cmd,
            [
                ("HOME", "/home/tester"),
                ("PATH", "/usr/bin:/bin"),
                ("AGY_HUB_SOCK", "/tmp/hub.sock"),
            ],
            Some(Path::new("/run/user/1000/agy/peers.sock")),
            Some("v1.tok.sig"),
        );
        let envs: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(
            envs.get("PATH").map(String::as_str),
            Some("/home/tester/.local/bin:/home/tester/.cargo/bin:/usr/bin:/bin")
        );
        assert_eq!(
            envs.get("AGY_PEERS_SOCK").map(String::as_str),
            Some("/run/user/1000/agy/peers.sock")
        );
        assert_eq!(envs.get("AGY_PEER_TOKEN").map(String::as_str), Some("v1.tok.sig"));
        assert!(!envs.contains_key("AGY_HUB_SOCK"));

        let mut term_cmd = tokio::process::Command::new("sh");
        apply_terminal_env_overrides(
            &mut term_cmd,
            [
                ("HOME", "/home/tester"),
                ("CARGO_HOME", "/opt/cargo"),
                ("PATH", "/usr/bin:/bin"),
            ],
            [
                ("PATH", "/custom/bin"),
                ("RUSTUP_HOME", "/opt/rustup"),
                ("MISE_DATA_DIR", "/opt/mise"),
                ("RTK_MODE", "quiet"),
                ("AGY_HUB_SOCK", "/evil.sock"),
                ("AGY_PEERS_SOCK", "/evil-peers.sock"),
                ("AGY_PEER_TOKEN", "forged"),
                ("LISTEN_FDS", "3"),
                ("AWS_ACCESS_KEY_ID", "AKIA"),
            ],
            Some(Path::new("/run/user/1000/agy/peers.sock")),
            Some("v1.real.sig"),
        );
        let tenvs: std::collections::HashMap<_, _> = term_cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(
            tenvs.get("PATH").map(String::as_str),
            Some("/home/tester/.local/bin:/opt/cargo/bin:/custom/bin")
        );
        assert_eq!(tenvs.get("RUSTUP_HOME").map(String::as_str), Some("/opt/rustup"));
        assert_eq!(tenvs.get("MISE_DATA_DIR").map(String::as_str), Some("/opt/mise"));
        assert_eq!(tenvs.get("RTK_MODE").map(String::as_str), Some("quiet"));
        assert_eq!(
            tenvs.get("AGY_PEERS_SOCK").map(String::as_str),
            Some("/run/user/1000/agy/peers.sock")
        );
        assert_eq!(tenvs.get("AGY_PEER_TOKEN").map(String::as_str), Some("v1.real.sig"));
        assert!(!tenvs.contains_key("AGY_HUB_SOCK"));
        assert!(!tenvs.contains_key("LISTEN_FDS"));
        assert!(!tenvs.contains_key("AWS_ACCESS_KEY_ID"));
    }
}
