use crate::session::PermissionMode;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const AUTO_COMPACT_MIN_TOKENS: u64 = 50_000;
pub const AUTO_COMPACT_MAX_TOKENS: u64 = 950_000;
pub const AUTO_COMPACT_DEFAULT_TOKENS: u64 = 300_000;
pub const GEMINI_WEB_MIN_TIMEOUT_MS: u64 = 5_000;
pub const GEMINI_WEB_DEFAULT_TIMEOUT_MS: u64 = 1_200_000;
pub const DEFAULT_GEMINI_WEB_URL: &str = "http://127.0.0.1:8787";
pub const SIDEBAR_LEFT_MIN_WIDTH: u16 = 18;
pub const SIDEBAR_LEFT_MAX_WIDTH: u16 = 80;
pub const SIDEBAR_RIGHT_MIN_WIDTH: u16 = 22;
pub const SIDEBAR_RIGHT_MAX_WIDTH: u16 = 90;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoCompactConfig {
    pub enabled: bool,
    pub threshold_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crit_pct: Option<u8>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for AutoCompactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_tokens: AUTO_COMPACT_DEFAULT_TOKENS,
            warn_pct: None,
            crit_pct: None,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    pub archived_sessions: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginOverviewConfig {
    pub sidebar_hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_open_folder() -> String {
    "alt+o".to_string()
}

fn is_default_open_folder(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+o")
}

fn default_gw_action_bar() -> String {
    "alt+g".to_string()
}

fn is_default_gw_action_bar(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+g")
}

fn default_toggle_session_board() -> String {
    "alt+a".to_string()
}

fn is_default_toggle_session_board(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+a")
}

fn default_keymap_help() -> String {
    "alt+shift+k".to_string()
}

fn is_default_keymap_help(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+shift+k")
}

fn default_cancel_turn() -> String {
    "alt+c".to_string()
}

fn is_default_cancel_turn(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+c")
}

fn default_revert_turn() -> String {
    "alt+u".to_string()
}

fn is_default_revert_turn(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("alt+u")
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub toast_allow: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub toast_deny: String,
    pub toast_undo: String,
    pub web_chats: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_lock: String,
    #[serde(
        default = "default_open_folder",
        skip_serializing_if = "is_default_open_folder"
    )]
    pub open_folder: String,
    #[serde(
        default = "default_gw_action_bar",
        skip_serializing_if = "is_default_gw_action_bar"
    )]
    pub gw_action_bar: String,
    #[serde(
        default = "default_toggle_session_board",
        skip_serializing_if = "is_default_toggle_session_board"
    )]
    pub toggle_session_board: String,
    #[serde(
        default = "default_keymap_help",
        skip_serializing_if = "is_default_keymap_help"
    )]
    pub keymap_help: String,
    #[serde(
        default = "default_cancel_turn",
        skip_serializing_if = "is_default_cancel_turn"
    )]
    pub cancel_turn: String,
    #[serde(
        default = "default_revert_turn",
        skip_serializing_if = "is_default_revert_turn"
    )]
    pub revert_turn: String,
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
            toast_allow: String::new(),
            toast_deny: String::new(),
            toast_undo: "alt+z".to_string(),
            web_chats: "alt+w".to_string(),
            model_lock: String::new(),
            open_folder: default_open_folder(),
            gw_action_bar: default_gw_action_bar(),
            toggle_session_board: default_toggle_session_board(),
            keymap_help: default_keymap_help(),
            cancel_turn: default_cancel_turn(),
            revert_turn: default_revert_turn(),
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

fn normalize_sorted_dedup_list(items: Vec<String>) -> Vec<String> {
    let mut out = normalize_dedup_list(items);
    out.sort();
    out
}

impl PiAgyConfig {
    pub fn normalize(&mut self) {
        self.auto_compact.threshold_tokens = self
            .auto_compact
            .threshold_tokens
            .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
        if let Some(warn) = self.auto_compact.warn_pct {
            self.auto_compact.warn_pct = Some(warn.clamp(1, 99));
        }
        if let Some(crit) = self.auto_compact.crit_pct {
            let crit_min = self
                .auto_compact
                .warn_pct
                .unwrap_or(65)
                .saturating_add(1)
                .min(100);
            self.auto_compact.crit_pct = Some(crit.clamp(crit_min, 100));
        }
        if let Some(w) = self.session_mux.sidebar_width {
            self.session_mux.sidebar_width =
                Some(w.clamp(SIDEBAR_LEFT_MIN_WIDTH, SIDEBAR_LEFT_MAX_WIDTH));
        }
        if let Some(w) = self.margin_overview.sidebar_width {
            self.margin_overview.sidebar_width =
                Some(w.clamp(SIDEBAR_RIGHT_MIN_WIDTH, SIDEBAR_RIGHT_MAX_WIDTH));
        }
        self.gemini_web.timeout_ms = self.gemini_web.timeout_ms.max(GEMINI_WEB_MIN_TIMEOUT_MS);
        self.model_effort.hidden_providers =
            normalize_sorted_dedup_list(std::mem::take(&mut self.model_effort.hidden_providers));
        self.model_effort.hidden_models =
            normalize_sorted_dedup_list(std::mem::take(&mut self.model_effort.hidden_models));
        self.model_effort.shown_models =
            normalize_sorted_dedup_list(std::mem::take(&mut self.model_effort.shown_models));
        if let Some(enabled) = self.model_effort.enabled_providers.take() {
            self.model_effort.enabled_providers = Some(normalize_sorted_dedup_list(enabled));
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
        let open_folder = self.keymaps.open_folder.trim();
        self.keymaps.open_folder = if open_folder.is_empty() {
            default_open_folder()
        } else {
            open_folder.to_string()
        };
        let gw_action_bar = self.keymaps.gw_action_bar.trim();
        self.keymaps.gw_action_bar = if gw_action_bar.is_empty() {
            default_gw_action_bar()
        } else {
            gw_action_bar.to_string()
        };
        let toggle_session_board = self.keymaps.toggle_session_board.trim();
        self.keymaps.toggle_session_board = if toggle_session_board.is_empty() {
            default_toggle_session_board()
        } else {
            toggle_session_board.to_string()
        };
        let keymap_help = self.keymaps.keymap_help.trim();
        self.keymaps.keymap_help = if keymap_help.is_empty() {
            default_keymap_help()
        } else {
            keymap_help.to_string()
        };
        let cancel_turn = self.keymaps.cancel_turn.trim();
        self.keymaps.cancel_turn = if cancel_turn.is_empty() {
            default_cancel_turn()
        } else {
            cancel_turn.to_string()
        };
        let revert_turn = self.keymaps.revert_turn.trim();
        self.keymaps.revert_turn = if revert_turn.is_empty() {
            default_revert_turn()
        } else {
            revert_turn.to_string()
        };
        self.keymaps.model_lock.clear();
        self.keymaps.toast_allow.clear();
        self.keymaps.toast_deny.clear();
    }

    pub fn normalized(mut self) -> Self {
        self.normalize();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicRuntimeConfig {
    pub auto_compact_enabled: bool,
    pub auto_compact_threshold_pct: u8,
    pub gemini_web_enabled: bool,
    pub hidden_providers: Vec<String>,
}

impl Default for PublicRuntimeConfig {
    fn default() -> Self {
        Self::from(&PiAgyConfig::default())
    }
}

impl From<&PiAgyConfig> for PublicRuntimeConfig {
    fn from(cfg: &PiAgyConfig) -> Self {
        let clamped_tokens = cfg
            .auto_compact
            .threshold_tokens
            .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
        let pct = ((clamped_tokens * 100) / 1_000_000).min(100) as u8;
        let gemini_web_hidden = cfg
            .model_effort
            .hidden_providers
            .iter()
            .any(|p| p == "gemini-web");
        let gemini_web_allowed = cfg
            .model_effort
            .enabled_providers
            .as_ref()
            .is_none_or(|enabled| enabled.iter().any(|p| p == "gemini-web"));
        Self {
            auto_compact_enabled: cfg.auto_compact.enabled,
            auto_compact_threshold_pct: pct,
            gemini_web_enabled: !gemini_web_hidden && gemini_web_allowed,
            hidden_providers: cfg.model_effort.hidden_providers.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_runtime_config_from_pi_agy_config() {
        let mut cfg = PiAgyConfig::default();
        assert_eq!(
            PublicRuntimeConfig::from(&cfg),
            PublicRuntimeConfig {
                auto_compact_enabled: true,
                auto_compact_threshold_pct: 30,
                gemini_web_enabled: true,
                hidden_providers: Vec::new(),
            }
        );

        cfg.auto_compact.enabled = false;
        cfg.auto_compact.threshold_tokens = 1_200_000;
        cfg.model_effort.hidden_providers = vec!["gemini-web".into(), "external".into()];
        let pub_cfg = PublicRuntimeConfig::from(&cfg);
        assert!(!pub_cfg.auto_compact_enabled);
        assert_eq!(pub_cfg.auto_compact_threshold_pct, 95);
        assert!(!pub_cfg.gemini_web_enabled);
        assert_eq!(pub_cfg.hidden_providers, vec!["gemini-web", "external"]);
    }

    #[test]
    fn normalize_clamps_thresholds_and_sidebar_widths() {
        let mut cfg = PiAgyConfig::default();
        cfg.auto_compact.warn_pct = Some(0);
        cfg.auto_compact.crit_pct = Some(0);
        cfg.session_mux.sidebar_width = Some(5);
        cfg.margin_overview.sidebar_width = Some(200);
        cfg.normalize();
        assert_eq!(cfg.auto_compact.warn_pct, Some(1));
        assert_eq!(cfg.auto_compact.crit_pct, Some(2));
        assert_eq!(cfg.session_mux.sidebar_width, Some(SIDEBAR_LEFT_MIN_WIDTH));
        assert_eq!(
            cfg.margin_overview.sidebar_width,
            Some(SIDEBAR_RIGHT_MAX_WIDTH)
        );

        cfg.auto_compact.warn_pct = Some(120);
        cfg.auto_compact.crit_pct = Some(50);
        cfg.session_mux.sidebar_width = Some(120);
        cfg.margin_overview.sidebar_width = Some(10);
        cfg.normalize();
        assert_eq!(cfg.auto_compact.warn_pct, Some(99));
        assert_eq!(cfg.auto_compact.crit_pct, Some(100));
        assert_eq!(cfg.session_mux.sidebar_width, Some(SIDEBAR_LEFT_MAX_WIDTH));
        assert_eq!(
            cfg.margin_overview.sidebar_width,
            Some(SIDEBAR_RIGHT_MIN_WIDTH)
        );

        let mut crit_only = PiAgyConfig::default();
        crit_only.auto_compact.crit_pct = Some(40);
        crit_only.normalize();
        assert_eq!(crit_only.auto_compact.warn_pct, None);
        assert_eq!(crit_only.auto_compact.crit_pct, Some(66));
    }

    #[test]
    fn legacy_json_round_trip_omits_unset_optional_fields() {
        let legacy = r#"{"autoCompact":{"enabled":true,"thresholdTokens":300000},"sessionMux":{"sidebarHidden":false},"marginOverview":{"sidebarHidden":true}}"#;
        let parsed: PiAgyConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.auto_compact.warn_pct, None);
        assert_eq!(parsed.auto_compact.crit_pct, None);
        assert_eq!(parsed.session_mux.sidebar_width, None);
        assert_eq!(parsed.margin_overview.sidebar_width, None);
        assert_eq!(parsed.keymaps.toggle_session_board, "alt+a");
        assert_eq!(parsed.keymaps.keymap_help, "alt+shift+k");
        assert_eq!(parsed.keymaps.cancel_turn, "alt+c");

        let serialized = serde_json::to_string(&parsed).unwrap();
        assert!(!serialized.contains("warnPct"));
        assert!(!serialized.contains("critPct"));
        assert!(!serialized.contains("sidebarWidth"));
        assert!(!serialized.contains("toggleSessionBoard"));
        assert!(!serialized.contains("keymapHelp"));
        assert!(!serialized.contains("cancelTurn"));
        assert!(!serialized.contains("toastAllow"));
        assert!(!serialized.contains("toastDeny"));

        let legacy_keymaps: PiKeymapsConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy_keymaps.toggle_session_board, "alt+a");
        assert_eq!(legacy_keymaps.keymap_help, "alt+shift+k");
        assert_eq!(legacy_keymaps.cancel_turn, "alt+c");
        assert!(legacy_keymaps.toast_allow.is_empty());
        assert!(legacy_keymaps.toast_deny.is_empty());

        let mut legacy_with_dialog_keys: PiAgyConfig = serde_json::from_str(
            r#"{"keymaps":{"toastAllow":"alt+a","toastDeny":"alt+d"}}"#,
        )
        .unwrap();
        legacy_with_dialog_keys.normalize();
        assert_eq!(legacy_with_dialog_keys.keymaps.toggle_session_board, "alt+a");
        assert!(legacy_with_dialog_keys.keymaps.toast_allow.is_empty());
        assert!(legacy_with_dialog_keys.keymaps.toast_deny.is_empty());
        let cleaned_json = serde_json::to_string(&legacy_with_dialog_keys).unwrap();
        assert!(!cleaned_json.contains("toastAllow"));
        assert!(!cleaned_json.contains("toastDeny"));

        let mut custom_non_colliding = PiAgyConfig::default();
        custom_non_colliding.keymaps.toggle_session_board = "ctrl+b".to_string();
        custom_non_colliding.normalize();
        assert_eq!(custom_non_colliding.keymaps.toggle_session_board, "ctrl+b");

        let mut custom = PiAgyConfig::default();
        custom.keymaps.cancel_turn = "ctrl+x".to_string();
        let custom_json = serde_json::to_string(&custom).unwrap();
        assert!(custom_json.contains(r#""cancelTurn":"ctrl+x""#));
        let roundtrip: PiAgyConfig = serde_json::from_str(&custom_json).unwrap();
        assert_eq!(roundtrip.keymaps.cancel_turn, "ctrl+x");

        let mut blank = PiAgyConfig::default();
        blank.keymaps.cancel_turn = "   ".to_string();
        blank.keymaps.keymap_help = "\t".to_string();
        blank.normalize();
        assert_eq!(blank.keymaps.cancel_turn, "alt+c");
        assert_eq!(blank.keymaps.keymap_help, "alt+shift+k");
    }
}
