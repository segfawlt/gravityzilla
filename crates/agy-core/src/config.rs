use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyHubPaths {
    pub runtime_dir: PathBuf,
    pub sock_path: PathBuf,
    pub peers_sock_path: PathBuf,
    pub lock_path: PathBuf,
    pub state_dir: PathBuf,
    pub meta_path: PathBuf,
    pub inbox_path: PathBuf,
    pub peer_hmac_key_path: PathBuf,
    pub worktrees_dir: PathBuf,
}

pub fn resolve_hub_paths_from_env(
    xdg_runtime: Option<&Path>,
    xdg_state: Option<&Path>,
    xdg_data: Option<&Path>,
    home: &Path,
) -> AgyHubPaths {
    let state_dir = xdg_state
        .filter(|p| p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("agy");
    let runtime_dir = xdg_runtime
        .filter(|p| p.is_absolute())
        .map(|p| p.join("agy"))
        .unwrap_or_else(|| state_dir.clone());
    let worktrees_dir = xdg_data
        .filter(|p| p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".local/share"))
        .join("agy/worktrees");

    AgyHubPaths {
        sock_path: runtime_dir.join("hub.sock"),
        peers_sock_path: runtime_dir.join("peers.sock"),
        lock_path: state_dir.join("hub.lock"),
        meta_path: state_dir.join("hub_meta.json"),
        inbox_path: state_dir.join("toast_inbox.jsonl"),
        peer_hmac_key_path: state_dir.join("peer-hmac.key"),
        runtime_dir,
        state_dir,
        worktrees_dir,
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_hub_paths() -> AgyHubPaths {
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_runtime = non_empty_env_path("XDG_RUNTIME_DIR");
    let xdg_state = non_empty_env_path("XDG_STATE_HOME");
    let xdg_data = non_empty_env_path("XDG_DATA_HOME");

    resolve_hub_paths_from_env(
        xdg_runtime.as_deref(),
        xdg_state.as_deref(),
        xdg_data.as_deref(),
        &home,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_paths_fallback_and_reject_relative_xdg() {
        let p = resolve_hub_paths_from_env(
            Some(Path::new("rel/run")),
            None,
            None,
            Path::new("/home/u"),
        );
        assert_eq!(p.state_dir, PathBuf::from("/home/u/.local/state/agy"));
        assert_eq!(p.runtime_dir, p.state_dir);
        assert_eq!(p.sock_path, PathBuf::from("/home/u/.local/state/agy/hub.sock"));
        assert_eq!(
            p.peers_sock_path,
            PathBuf::from("/home/u/.local/state/agy/peers.sock")
        );
        assert_eq!(
            p.peer_hmac_key_path,
            PathBuf::from("/home/u/.local/state/agy/peer-hmac.key")
        );
        assert_eq!(p.worktrees_dir, PathBuf::from("/home/u/.local/share/agy/worktrees"));
    }

    #[test]
    fn hub_paths_respect_xdg_overrides() {
        let p = resolve_hub_paths_from_env(
            Some(Path::new("/run/user/1000")),
            Some(Path::new("/var/state")),
            Some(Path::new("/var/data")),
            Path::new("/home/u"),
        );
        assert_eq!(p.runtime_dir, PathBuf::from("/run/user/1000/agy"));
        assert_eq!(p.sock_path, PathBuf::from("/run/user/1000/agy/hub.sock"));
        assert_eq!(
            p.peers_sock_path,
            PathBuf::from("/run/user/1000/agy/peers.sock")
        );
        assert_eq!(p.state_dir, PathBuf::from("/var/state/agy"));
        assert_eq!(
            p.peer_hmac_key_path,
            PathBuf::from("/var/state/agy/peer-hmac.key")
        );
        assert_eq!(p.worktrees_dir, PathBuf::from("/var/data/agy/worktrees"));
    }
}
