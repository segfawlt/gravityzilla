use crate::types::PermissionMode;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for AutoCompactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_tokens: AUTO_COMPACT_DEFAULT_TOKENS,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoModeConfig {
    pub lock: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<PermissionMode>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelEffortConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_providers: Option<Vec<String>>,
    pub hidden_providers: Vec<String>,
    pub hidden_models: Vec<String>,
    pub shown_models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_order: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_order: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GeminiWebConfig {
    pub server_url: String,
    pub include_system_prompt: bool,
    pub include_project_context: bool,
    pub custom_prompt: String,
    pub timeout_ms: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for GeminiWebConfig {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            include_system_prompt: false,
            include_project_context: false,
            custom_prompt: String::new(),
            timeout_ms: GEMINI_WEB_DEFAULT_TIMEOUT_MS,
            extra: BTreeMap::new(),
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginOverviewConfig {
    pub sidebar_hidden: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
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
            extra: BTreeMap::new(),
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn normalize_dedup_list(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

impl PiAgyConfig {
    pub fn normalize(&mut self) {
        self.auto_compact.threshold_tokens = self
            .auto_compact
            .threshold_tokens
            .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
        self.gemini_web.timeout_ms = self.gemini_web.timeout_ms.max(GEMINI_WEB_MIN_TIMEOUT_MS);
        self.model_effort.hidden_providers =
            normalize_dedup_list(std::mem::take(&mut self.model_effort.hidden_providers));
        self.model_effort.hidden_models =
            normalize_dedup_list(std::mem::take(&mut self.model_effort.hidden_models));
        self.model_effort.shown_models =
            normalize_dedup_list(std::mem::take(&mut self.model_effort.shown_models));
        if let Some(enabled) = self.model_effort.enabled_providers.take() {
            self.model_effort.enabled_providers = Some(normalize_dedup_list(enabled));
        }
        if let Some(order) = self.model_effort.model_order.take() {
            let deduped = normalize_dedup_list(order);
            self.model_effort.model_order = if deduped.is_empty() {
                None
            } else {
                Some(deduped)
            };
        }
        if let Some(order) = self.model_effort.provider_order.take() {
            let deduped = normalize_dedup_list(order);
            self.model_effort.provider_order = if deduped.is_empty() {
                None
            } else {
                Some(deduped)
            };
        }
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

pub fn try_load_pi_agy_config_from_path(path: &Path) -> Result<PiAgyConfig, String> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(PiAgyConfig::default()),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    serde_json::from_str::<PiAgyConfig>(&raw)
        .map(PiAgyConfig::normalized)
        .map_err(|err| format!("parse {}: {err}", path.display()))
}

pub fn load_pi_agy_config_from_path(path: &Path) -> PiAgyConfig {
    try_load_pi_agy_config_from_path(path).unwrap_or_default()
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
    match fs::read(path) {
        Ok(existing) => {
            let is_valid_object = serde_json::from_slice::<serde_json::Value>(&existing)
                .is_ok_and(|val| val.is_object());
            if !is_valid_object {
                let corrupt_path = path.with_extension("json.corrupt");
                match OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&corrupt_path)
                {
                    Ok(mut backup) => {
                        backup.write_all(&existing)?;
                        backup.sync_all()?;
                        drop(backup);
                        fs::set_permissions(&corrupt_path, fs::Permissions::from_mode(0o600))?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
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

    #[test]
    fn lossless_extra_fields_list_normalization_and_skip_none() {
        let dir = std::env::temp_dir().join(format!("agy_pi_extra_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pi-agy.json");

        let raw = r#"{
            "futureTop": { "a": 1 },
            "autoCompact": { "enabled": true, "thresholdTokens": 300000, "extraCompact": "keep" },
            "autoMode": { "lock": false, "extraMode": true },
            "modelEffort": {
                "enabledProviders": [" gemini-web ", "antigravity", "gemini-web"],
                "hiddenProviders": ["  foo ", "foo", ""],
                "hiddenModels": [" a/b ", "a/b"],
                "shownModels": [" c/d ", " "],
                "modelOrder": ["", " "],
                "providerOrder": [],
                "extraModelEffort": 42
            },
            "geminiWeb": { "serverUrl": "http://127.0.0.1:8787", "extraGw": "ok" },
            "sessionMux": { "sidebarHidden": false, "extraMux": [1, 2] },
            "marginOverview": { "sidebarHidden": false, "extraMargin": "yes" },
            "keymaps": { "modelPicker": "alt+p", "extraKey": "alt+q" }
        }"#;
        fs::write(&path, raw).unwrap();

        let loaded = try_load_pi_agy_config_from_path(&path).unwrap();
        assert_eq!(
            loaded.model_effort.enabled_providers,
            Some(vec!["gemini-web".to_string(), "antigravity".to_string()])
        );
        assert_eq!(loaded.model_effort.hidden_providers, vec!["foo"]);
        assert_eq!(loaded.model_effort.hidden_models, vec!["a/b"]);
        assert_eq!(loaded.model_effort.shown_models, vec!["c/d"]);
        assert_eq!(loaded.model_effort.model_order, None);
        assert_eq!(loaded.model_effort.provider_order, None);
        assert_eq!(loaded.auto_mode.default_mode, None);

        save_pi_agy_config_to_path(&path, &loaded).unwrap();
        let saved_str = fs::read_to_string(&path).unwrap();
        assert!(!saved_str.contains("null"), "serialized JSON must omit None fields: {saved_str}");
        let val: serde_json::Value = serde_json::from_str(&saved_str).unwrap();
        assert_eq!(val["futureTop"]["a"], 1);
        assert_eq!(val["autoCompact"]["extraCompact"], "keep");
        assert_eq!(val["autoMode"]["extraMode"], true);
        assert_eq!(val["modelEffort"]["extraModelEffort"], 42);
        assert_eq!(val["geminiWeb"]["extraGw"], "ok");
        assert_eq!(val["sessionMux"]["extraMux"], serde_json::json!([1, 2]));
        assert_eq!(val["marginOverview"]["extraMargin"], "yes");
        assert_eq!(val["keymaps"]["extraKey"], "alt+q");

        let whitespace_enabled = r#"{ "modelEffort": { "enabledProviders": ["  "] } }"#;
        fs::write(&path, whitespace_enabled).unwrap();
        let loaded_empty = try_load_pi_agy_config_from_path(&path).unwrap();
        assert_eq!(loaded_empty.model_effort.enabled_providers, Some(vec![]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_load_errors_and_corrupt_backup_preserved_once() {
        let dir = std::env::temp_dir().join(format!("agy_pi_corrupt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pi-agy.json");
        let corrupt_path = path.with_extension("json.corrupt");

        assert_eq!(
            try_load_pi_agy_config_from_path(&path).unwrap(),
            PiAgyConfig::default()
        );

        let first_bad = "{not valid json";
        fs::write(&path, first_bad).unwrap();
        assert!(try_load_pi_agy_config_from_path(&path).is_err());

        save_pi_agy_config_to_path(&path, &PiAgyConfig::default()).unwrap();
        assert_eq!(fs::read_to_string(&corrupt_path).unwrap(), first_bad);
        let corrupt_mode = fs::metadata(&corrupt_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(corrupt_mode, 0o600);
        assert!(try_load_pi_agy_config_from_path(&path).is_ok());

        let second_bad = "[1, 2, 3]";
        fs::write(&path, second_bad).unwrap();
        save_pi_agy_config_to_path(&path, &PiAgyConfig::default()).unwrap();
        assert_eq!(fs::read_to_string(&corrupt_path).unwrap(), first_bad);

        let _ = fs::remove_dir_all(&dir);
    }
}
