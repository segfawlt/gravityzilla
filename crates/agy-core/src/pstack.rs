use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::margin::is_valid_cid;
use crate::security::read_regular_file_nofollow;

const MAX_PSTACK_CONFIG_BYTES: usize = 256 * 1024;
const MAX_SESSION_ENTRIES: usize = 200;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_home_path(raw: PathBuf, home: &Path) -> PathBuf {
    let s = raw.to_string_lossy();
    if s == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home.join(rest);
    }
    raw
}

pub fn resolve_pstack_config_dir(home: &Path) -> PathBuf {
    if let Some(dir) = non_empty_env_path("AGY_PSTACK_HOME") {
        return expand_home_path(dir, home);
    }
    if let Some(xdg) = non_empty_env_path("XDG_CONFIG_HOME") {
        return expand_home_path(xdg, home).join("agy-pstack");
    }
    home.join(".config/agy-pstack")
}

pub fn resolve_pstack_config_path(home: &Path) -> PathBuf {
    resolve_pstack_config_dir(home).join("config.json")
}

fn refuse_symlink(path: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!("refusing symlinked {label}")),
        _ => Ok(()),
    }
}

fn read_config_object_strict(
    home: &Path,
    cfg_dir: &Path,
    cfg_path: &Path,
) -> Result<Option<Map<String, Value>>, String> {
    refuse_symlink(cfg_dir, "pstack config directory")?;
    match fs::symlink_metadata(cfg_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat pstack config: {e}")),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err("refusing symlinked pstack config file".to_string());
        }
        Ok(meta) if !meta.is_file() => {
            return Err("pstack config path is not a regular file".to_string());
        }
        Ok(_) => {}
    }
    let allowed_roots = [cfg_dir.to_path_buf(), home.to_path_buf()];
    let raw = read_regular_file_nofollow(cfg_path, &allowed_roots, MAX_PSTACK_CONFIG_BYTES)
        .map_err(|e| format!("read pstack config: {e}"))?;
    match serde_json::from_str::<Value>(&raw).map_err(|e| format!("parse pstack config: {e}"))? {
        Value::Object(map) => Ok(Some(map)),
        _ => Err("pstack config root must be a JSON object".to_string()),
    }
}

pub fn read_session_poteto_mode_at(home: &Path, cfg_dir: &Path, cid: &str) -> Option<bool> {
    if !is_valid_cid(cid) {
        return None;
    }
    let cfg_path = cfg_dir.join("config.json");
    let map = read_config_object_strict(home, cfg_dir, &cfg_path).ok()??;
    map.get("sessions")
        .and_then(Value::as_object)
        .and_then(|s| s.get(cid))
        .and_then(Value::as_object)
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
}

pub fn read_session_poteto_mode(home: &Path, cid: &str) -> Option<bool> {
    let cfg_dir = resolve_pstack_config_dir(home);
    read_session_poteto_mode_at(home, &cfg_dir, cid)
}

struct FlockGuard {
    #[cfg(unix)]
    file: fs::File,
}

impl FlockGuard {
    fn acquire(cfg_dir: &Path) -> Result<Self, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::io::AsRawFd;
            let lock_path = cfg_dir.join(".config.lock");
            refuse_symlink(&lock_path, "pstack config lock file")?;
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&lock_path)
                .map_err(|e| format!("open pstack lock: {e}"))?;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc != 0 {
                return Err(format!("lock pstack config: {}", io::Error::last_os_error()));
            }
            Ok(Self { file })
        }
        #[cfg(not(unix))]
        {
            let _ = cfg_dir;
            Ok(Self {})
        }
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

pub fn set_session_poteto_mode_at(
    home: &Path,
    cfg_dir: &Path,
    cid: &str,
    enabled: bool,
    now_sec: f64,
) -> Result<(), String> {
    if !is_valid_cid(cid) {
        return Err("invalid session id".to_string());
    }
    refuse_symlink(cfg_dir, "pstack config directory")?;
    fs::create_dir_all(cfg_dir).map_err(|e| format!("create pstack config dir: {e}"))?;
    let _lock = FlockGuard::acquire(cfg_dir)?;

    let cfg_path = cfg_dir.join("config.json");
    let mut root = read_config_object_strict(home, cfg_dir, &cfg_path)?.unwrap_or_else(|| {
        let mut m = Map::new();
        m.insert("enabled".to_string(), Value::Bool(false));
        m.insert("pinned_lenses".to_string(), Value::Array(Vec::new()));
        m.insert("sessions".to_string(), Value::Object(Map::new()));
        m
    });
    if !root.contains_key("enabled") {
        root.insert("enabled".to_string(), Value::Bool(false));
    }
    if !root.contains_key("pinned_lenses") {
        root.insert("pinned_lenses".to_string(), Value::Array(Vec::new()));
    }

    let sessions_val = root
        .entry("sessions".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !sessions_val.is_object() {
        *sessions_val = Value::Object(Map::new());
    }
    let sessions = sessions_val.as_object_mut().expect("sessions object");
    let entry_val = sessions
        .entry(cid.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry_val.is_object() {
        *entry_val = Value::Object(Map::new());
    }
    let entry = entry_val.as_object_mut().expect("session entry object");
    entry.insert("enabled".to_string(), Value::Bool(enabled));
    entry.insert("updated_at".to_string(), json!(now_sec));

    if sessions.len() > MAX_SESSION_ENTRIES {
        let mut ordered: Vec<(String, f64)> = sessions
            .iter()
            .map(|(k, v)| {
                let ts = v.get("updated_at").and_then(Value::as_f64).unwrap_or(0.0);
                (k.clone(), ts)
            })
            .collect();
        ordered.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (old_k, _) in ordered.into_iter().skip(MAX_SESSION_ENTRIES) {
            sessions.remove(&old_k);
        }
    }

    let mut payload = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("serialize pstack config: {e}"))?;
    payload.push('\n');

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cfg_dir.join(format!(".config.{}.{}.tmp", std::process::id(), seq));
    let write_res = (|| -> Result<(), io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        f.write_all(payload.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &cfg_path)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("write pstack config: {e}"));
    }
    Ok(())
}

pub fn set_session_poteto_mode(
    home: &Path,
    cid: &str,
    enabled: bool,
    now_sec: f64,
) -> Result<(), String> {
    let cfg_dir = resolve_pstack_config_dir(home);
    set_session_poteto_mode_at(home, &cfg_dir, cid, enabled, now_sec)
}

fn remove_regular_file_if_present(brain_dir: &Path, rel_parts: &[&str]) {
    let mut cur = brain_dir.to_path_buf();
    for (idx, part) in rel_parts.iter().enumerate() {
        cur.push(part);
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        if idx + 1 < rel_parts.len() {
            if !meta.is_dir() {
                return;
            }
        } else if meta.is_file() {
            let _ = fs::remove_file(&cur);
        }
    }
}

pub fn clear_brain_pstack_state(brain_dir: &Path) {
    remove_regular_file_if_present(brain_dir, &[".system_generated", "margin", "pstack.json"]);
    remove_regular_file_if_present(brain_dir, &["pstack.json"]);
    remove_regular_file_if_present(brain_dir, &["scratch", ".pstack_hook_state.json"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "agy_pstack_core_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn set_and_read_preserves_pinned_lenses_and_global_flag_is_not_session_lock() {
        let home = tmp_dir("preserve");
        let cfg_home = home.join("pstack-cfg");
        fs::create_dir_all(&cfg_home).unwrap();

        fs::write(
            cfg_home.join("config.json"),
            r#"{"enabled":true,"pinned_lenses":["lens-auth-security"],"sessions":{"cid-a":{"enabled":false,"lenses":["rust-lens"],"updated_at":1.0}}}"#,
        )
        .unwrap();

        // Global enabled=true must NOT return Some(true) for unset sibling session cid-b.
        assert_eq!(read_session_poteto_mode_at(&home, &cfg_home, "cid-b"), None);
        assert_eq!(
            read_session_poteto_mode_at(&home, &cfg_home, "cid-a"),
            Some(false)
        );

        set_session_poteto_mode_at(&home, &cfg_home, "cid-a", true, 2.0).unwrap();
        assert_eq!(
            read_session_poteto_mode_at(&home, &cfg_home, "cid-a"),
            Some(true)
        );
        let raw: Value =
            serde_json::from_str(&fs::read_to_string(cfg_home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(raw["enabled"], true);
        assert_eq!(raw["pinned_lenses"][0], "lens-auth-security");
        assert_eq!(raw["sessions"]["cid-a"]["lenses"][0], "rust-lens");
        assert_eq!(raw["sessions"]["cid-a"]["enabled"], true);

        let brain = home.join(".gemini/antigravity/brain/cid-a");
        let pstack_json = brain.join(".system_generated/margin/pstack.json");
        let hook_state = brain.join("scratch/.pstack_hook_state.json");
        fs::create_dir_all(pstack_json.parent().unwrap()).unwrap();
        fs::create_dir_all(hook_state.parent().unwrap()).unwrap();
        fs::write(&pstack_json, r#"{"mode":"session","playbook":"bug-fix"}"#).unwrap();
        fs::write(&hook_state, r#"{"task_injected":true}"#).unwrap();

        set_session_poteto_mode_at(&home, &cfg_home, "cid-a", false, 3.0).unwrap();
        assert_eq!(
            read_session_poteto_mode_at(&home, &cfg_home, "cid-a"),
            Some(false)
        );
        clear_brain_pstack_state(&brain);
        assert!(!pstack_json.exists());
        assert!(!hook_state.exists());

        // Corrupt config must return Err and never overwrite existing bytes.
        fs::write(cfg_home.join("config.json"), "{corrupt").unwrap();
        assert!(set_session_poteto_mode_at(&home, &cfg_home, "cid-a", true, 4.0).is_err());
        assert_eq!(
            fs::read_to_string(cfg_home.join("config.json")).unwrap(),
            "{corrupt"
        );

        let _ = fs::remove_dir_all(&home);
    }
}
