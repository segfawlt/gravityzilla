use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapsConfig {
    pub leader_mode: String,
    pub switch_sessions: String,
    pub new_session: String,
    pub close_session: String,
    pub delete_session: String,
    pub next_session: String,
    pub prev_session: String,
    pub toggle_sessions_sidebar: String,
    pub focus_sessions_sidebar: String,
    pub toggle_margin_sidebar: String,
    pub focus_margin_sidebar: String,
    pub toggle_btw: String,
    pub fullscreen_btw: String,
    pub model_picker: String,
    pub next_model: String,
    pub prev_model: String,
    pub cycle_effort: String,
    pub toast_inbox: String,
    pub toast_allow: String,
    pub toast_deny: String,
    pub toast_undo: String,
    pub web_chats: String,
    pub model_lock: String,
}

impl Default for KeymapsConfig {
    fn default() -> Self {
        Self {
            leader_mode: "alt+space".to_string(),
            switch_sessions: "alt+s".to_string(),
            new_session: "alt+n".to_string(),
            close_session: "alt+x".to_string(),
            delete_session: "alt+d".to_string(),
            next_session: "alt+j".to_string(),
            prev_session: "alt+k".to_string(),
            toggle_sessions_sidebar: "alt+,".to_string(),
            focus_sessions_sidebar: "alt+h".to_string(),
            toggle_margin_sidebar: "alt+.".to_string(),
            focus_margin_sidebar: "alt+l".to_string(),
            toggle_btw: "alt+b".to_string(),
            fullscreen_btw: "alt+f".to_string(),
            model_picker: "alt+p".to_string(),
            next_model: "alt+]".to_string(),
            prev_model: "alt+[".to_string(),
            cycle_effort: "alt+m".to_string(),
            toast_inbox: "alt+i".to_string(),
            toast_allow: "alt+a".to_string(),
            toast_deny: "alt+d".to_string(),
            toast_undo: "alt+z".to_string(),
            web_chats: "alt+w".to_string(),
            model_lock: "alt+k".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyHubPaths {
    pub runtime_dir: PathBuf,
    pub sock_path: PathBuf,
    pub lock_path: PathBuf,
    pub state_dir: PathBuf,
    pub meta_path: PathBuf,
    pub inbox_path: PathBuf,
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
        lock_path: state_dir.join("hub.lock"),
        meta_path: state_dir.join("hub_meta.json"),
        inbox_path: state_dir.join("toast_inbox.jsonl"),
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
    fn default_keymaps_match_legacy_and_extensions() {
        let km = KeymapsConfig::default();
        assert_eq!(km.leader_mode, "alt+space");
        assert_eq!(km.switch_sessions, "alt+s");
        assert_eq!(km.model_picker, "alt+p");
        assert_eq!(km.cycle_effort, "alt+m");
        assert_eq!(km.toast_inbox, "alt+i");
        assert_eq!(km.toast_allow, "alt+a");
        assert_eq!(km.toast_deny, "alt+d");
        assert_eq!(km.toast_undo, "alt+z");
        assert_eq!(km.web_chats, "alt+w");
        assert_eq!(km.model_lock, "alt+k");
    }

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
        assert_eq!(p.state_dir, PathBuf::from("/var/state/agy"));
        assert_eq!(p.worktrees_dir, PathBuf::from("/var/data/agy/worktrees"));
    }
}
