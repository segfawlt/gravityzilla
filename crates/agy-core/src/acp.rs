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

pub fn kill_process_group(pid: u32) {
    if pid > 1
        && let Ok(pgid) = i32::try_from(pid)
    {
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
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
}
