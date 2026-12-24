use crate::types::PermissionMode;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const AUTO_COMPACT_MIN_TOKENS: u64 = 50_000;
pub const AUTO_COMPACT_MAX_TOKENS: u64 = 950_000;
pub const AUTO_COMPACT_DEFAULT_TOKENS: u64 = 300_000;
pub const GEMINI_WEB_MIN_TIMEOUT_MS: u64 = 5_000;
pub const GEMINI_WEB_DEFAULT_TIMEOUT_MS: u64 = 1_200_000;
pub const DEFAULT_GEMINI_WEB_URL: &str = "http://127.0.0.1:8787";

static CFG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoCompactConfig {
    pub enabled: bool,
    pub threshold_tokens: u64,
}

impl Default for AutoCompactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_tokens: AUTO_COMPACT_DEFAULT_TOKENS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoModeConfig {
    pub lock: bool,
    pub default_mode: Option<PermissionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelEffortConfig {
    pub enabled_providers: Option<Vec<String>>,
    pub hidden_providers: Vec<String>,
    pub hidden_models: Vec<String>,
    pub shown_models: Vec<String>,
    pub model_order: Option<Vec<String>>,
    pub provider_order: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GeminiWebConfig {
    pub server_url: String,
    pub include_system_prompt: bool,
    pub include_project_context: bool,
    pub custom_prompt: String,
    pub timeout_ms: u64,
}

impl Default for GeminiWebConfig {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            include_system_prompt: false,
            include_project_context: false,
            custom_prompt: String::new(),
            timeout_ms: GEMINI_WEB_DEFAULT_TIMEOUT_MS,
        }
    }
}

impl GeminiWebConfig {
    pub fn effective_server_url(&self) -> String {
        let trimmed = self.server_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            DEFAULT_GEMINI_WEB_URL.to_string()
        } else {
            trimmed.to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionMuxConfig {
    pub sidebar_hidden: bool,
    pub archived_sessions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginOverviewConfig {
    pub sidebar_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PiKeymapsConfig {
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

impl Default for PiKeymapsConfig {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PiAgyConfig {
    pub auto_compact: AutoCompactConfig,
    pub auto_mode: AutoModeConfig,
    pub model_effort: ModelEffortConfig,
    pub gemini_web: GeminiWebConfig,
    pub session_mux: SessionMuxConfig,
    pub margin_overview: MarginOverviewConfig,
    pub keymaps: PiKeymapsConfig,
}

impl PiAgyConfig {
    pub fn normalize(&mut self) {
        self.auto_compact.threshold_tokens = self
            .auto_compact
            .threshold_tokens
            .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
        self.gemini_web.timeout_ms = self.gemini_web.timeout_ms.max(GEMINI_WEB_MIN_TIMEOUT_MS);
    }

    pub fn normalized(mut self) -> Self {
        self.normalize();
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordKey {
    Char(char),
    Space,
    Enter,
    Esc,
    Backspace,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub key: ChordKey,
}

impl KeyChord {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return None;
        }

        let mut alt = false;
        let mut ctrl = false;
        let mut shift = false;

        for modifier in &parts[..parts.len() - 1] {
            match modifier.to_ascii_lowercase().as_str() {
                "alt" | "opt" | "option" => alt = true,
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                _ => return None,
            }
        }

        let key_token = parts[parts.len() - 1];
        let key = match key_token.to_ascii_lowercase().as_str() {
            "space" => ChordKey::Space,
            "enter" | "return" => ChordKey::Enter,
            "esc" | "escape" => ChordKey::Esc,
            "backspace" => ChordKey::Backspace,
            "delete" | "del" => ChordKey::Delete,
            "tab" => ChordKey::Tab,
            "up" => ChordKey::Up,
            "down" => ChordKey::Down,
            "left" => ChordKey::Left,
            "right" => ChordKey::Right,
            "home" => ChordKey::Home,
            "end" => ChordKey::End,
            "pageup" | "pgup" => ChordKey::PageUp,
            "pagedown" | "pgdn" => ChordKey::PageDown,
            _ => {
                let mut chars = key_token.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                ChordKey::Char(ch.to_ascii_lowercase())
            }
        };

        Some(Self {
            alt,
            ctrl,
            shift,
            key,
        })
    }

    pub fn matches_key_parts(&self, alt: bool, ctrl: bool, shift: bool, key: ChordKey) -> bool {
        let norm_key = match key {
            ChordKey::Char(c) => ChordKey::Char(c.to_ascii_lowercase()),
            other => other,
        };
        self.alt == alt && self.ctrl == ctrl && self.shift == shift && self.key == norm_key
    }
}

pub fn matches_keymap_str(
    spec: &str,
    alt: bool,
    ctrl: bool,
    shift: bool,
    key: ChordKey,
) -> bool {
    KeyChord::parse(spec).is_some_and(|chord| chord.matches_key_parts(alt, ctrl, shift, key))
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_pi_agy_config_path() -> PathBuf {
    if let Some(dir) = non_empty_env_path("PI_CODING_AGENT_DIR") {
        return dir.join("pi-agy.json");
    }
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    let primary = home.join(".pi/agent/pi-agy.json");
    if primary.is_file() {
        return primary;
    }
    let fallback = fallback_pi_agy_config_path();
    if fallback.is_file() {
        return fallback;
    }
    primary
}

pub fn fallback_pi_agy_config_path() -> PathBuf {
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_config = non_empty_env_path("XDG_CONFIG_HOME")
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    xdg_config.join("agy/pi-agy.json")
}

pub fn load_pi_agy_config_from_path(path: &Path) -> PiAgyConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return PiAgyConfig::default();
    };
    serde_json::from_str::<PiAgyConfig>(&raw)
        .map(PiAgyConfig::normalized)
        .unwrap_or_default()
}

pub fn load_pi_agy_config() -> PiAgyConfig {
    let primary = resolve_pi_agy_config_path();
    if primary.is_file() {
        return load_pi_agy_config_from_path(&primary);
    }
    let fallback = fallback_pi_agy_config_path();
    if fallback.is_file() {
        return load_pi_agy_config_from_path(&fallback);
    }
    PiAgyConfig::default()
}

pub fn save_pi_agy_config_to_path(path: &Path, config: &PiAgyConfig) -> io::Result<PiAgyConfig> {
    let normalized = config.clone().normalized();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let mut payload = serde_json::to_vec_pretty(&normalized).map_err(io::Error::other)?;
    payload.push(b'\n');

    let seq = CFG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(normalized)
}

pub fn save_pi_agy_config(config: &PiAgyConfig) -> io::Result<PiAgyConfig> {
    let path = resolve_pi_agy_config_path();
    save_pi_agy_config_to_path(&path, config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_config_roundtrip_normalization_and_camel_case() {
        let dir = std::env::temp_dir().join(format!("agy_pi_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("pi-agy.json");

        let raw_json = r#"{
            "autoCompact": { "enabled": false, "thresholdTokens": 9999999 },
            "geminiWeb": { "serverUrl": "https://gw.example.com/", "timeoutMs": 100 },
            "sessionMux": { "sidebarHidden": true, "archivedSessions": ["s1"] },
            "keymaps": { "leaderMode": "alt+space", "switchSessions": "ctrl+s" }
        }"#;
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, raw_json).unwrap();

        let loaded = load_pi_agy_config_from_path(&path);
        assert!(!loaded.auto_compact.enabled);
        assert_eq!(loaded.auto_compact.threshold_tokens, AUTO_COMPACT_MAX_TOKENS);
        assert_eq!(loaded.gemini_web.timeout_ms, GEMINI_WEB_MIN_TIMEOUT_MS);
        assert_eq!(
            loaded.gemini_web.effective_server_url(),
            "https://gw.example.com"
        );
        assert!(loaded.session_mux.sidebar_hidden);
        assert_eq!(loaded.keymaps.switch_sessions, "ctrl+s");
        assert_eq!(loaded.keymaps.model_picker, "alt+p");

        let mut next = loaded;
        next.auto_compact.threshold_tokens = 10_000;
        let saved = save_pi_agy_config_to_path(&path, &next).unwrap();
        assert_eq!(saved.auto_compact.threshold_tokens, AUTO_COMPACT_MIN_TOKENS);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let reloaded = load_pi_agy_config_from_path(&path);
        assert_eq!(reloaded, saved);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_chord_parses_modifiers_and_special_keys() {
        assert_eq!(
            KeyChord::parse("alt+space"),
            Some(KeyChord {
                alt: true,
                ctrl: false,
                shift: false,
                key: ChordKey::Space,
            })
        );
        assert_eq!(
            KeyChord::parse("Ctrl+Shift+S"),
            Some(KeyChord {
                alt: false,
                ctrl: true,
                shift: true,
                key: ChordKey::Char('s'),
            })
        );
        assert_eq!(
            KeyChord::parse("alt+,"),
            Some(KeyChord {
                alt: true,
                ctrl: false,
                shift: false,
                key: ChordKey::Char(','),
            })
        );
        assert_eq!(
            KeyChord::parse("ctrl+end"),
            Some(KeyChord {
                alt: false,
                ctrl: true,
                shift: false,
                key: ChordKey::End,
            })
        );
        assert_eq!(KeyChord::parse(""), None);
        assert_eq!(KeyChord::parse("alt+unknownkey"), None);
    }

    #[test]
    fn matches_key_parts_and_keymap_str() {
        let chord = KeyChord::parse("Ctrl+Shift+S").unwrap();
        assert!(chord.matches_key_parts(false, true, true, ChordKey::Char('s')));
        assert!(chord.matches_key_parts(false, true, true, ChordKey::Char('S')));
        assert!(!chord.matches_key_parts(true, true, true, ChordKey::Char('s')));
        assert!(!chord.matches_key_parts(false, true, false, ChordKey::Char('s')));
        assert!(matches_keymap_str("alt+space", true, false, false, ChordKey::Space));
        assert!(matches_keymap_str("Alt+P", true, false, false, ChordKey::Char('P')));
        assert!(!matches_keymap_str("alt+unknownkey", true, false, false, ChordKey::Char('u')));
        assert!(!matches_keymap_str("", false, false, false, ChordKey::Enter));
    }
}
