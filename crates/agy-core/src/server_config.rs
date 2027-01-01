use crate::model_catalog::{
    clean_antigravity_model_name, is_non_reasoning_orchestrator_id, sanitize_antigravity_models,
};
pub use agy_protocol::config_dto::*;
use agy_protocol::session::{EffortLevel, ModelEntry, ProviderKind, ProviderSourceKind};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static CFG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_pi_agy_config_path_from(
    pi_coding_agent_dir: Option<&Path>,
    home: &Path,
    xdg_config_home: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = pi_coding_agent_dir.filter(|p| !p.as_os_str().is_empty()) {
        return dir.join("pi-agy.json");
    }
    let primary = home.join(".pi/agent/pi-agy.json");
    if primary.is_file() {
        return primary;
    }
    let xdg_config = xdg_config_home
        .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    let fallback = xdg_config.join("agy/pi-agy.json");
    if fallback.is_file() {
        return fallback;
    }
    if home.join(".pi/agent").is_dir() {
        return primary;
    }
    fallback
}

pub fn resolve_pi_agy_config_path() -> PathBuf {
    let pi_dir = non_empty_env_path("PI_CODING_AGENT_DIR");
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_config = non_empty_env_path("XDG_CONFIG_HOME");
    resolve_pi_agy_config_path_from(pi_dir.as_deref(), &home, xdg_config.as_deref())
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

pub fn resolve_pi_agent_dir() -> PathBuf {
    if let Some(dir) = non_empty_env_path("PI_CODING_AGENT_DIR") {
        return dir;
    }
    let home = non_empty_env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".pi/agent")
}

pub fn load_pi_agy_config_strict(path: &Path) -> Result<Option<PiAgyConfig>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {}: {err}", path.display()))?;
    if !val.is_object() {
        return Err(format!("parse {}: expected JSON object", path.display()));
    }
    serde_json::from_value::<PiAgyConfig>(val)
        .map(|cfg| Some(cfg.normalized()))
        .map_err(|err| format!("parse {}: {err}", path.display()))
}

fn classify_family_and_quota(id: &str, name: &str) -> (String, Option<String>) {
    let lower = format!("{id} {name}").to_ascii_lowercase();
    if lower.contains("claude") {
        ("Claude".into(), Some("claude".into()))
    } else if lower.contains("gpt") || lower.contains("3p") || lower.contains("third") {
        ("OpenAI".into(), Some("claude".into()))
    } else {
        ("Gemini".into(), Some("gemini".into()))
    }
}

pub fn load_antigravity_catalog_strict(path: &Path) -> Result<Option<Vec<ModelEntry>>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {}: {err}", path.display()))?;
    let Some(obj) = val.as_object() else {
        return Err(format!("parse {}: expected JSON object", path.display()));
    };
    let Some(raw_models) = obj.get("models").and_then(serde_json::Value::as_array) else {
        return Err(format!("parse {}: missing models array", path.display()));
    };
    if obj
        .get("modes")
        .is_some_and(|v| !v.is_array() && !v.is_null())
    {
        return Err(format!("parse {}: invalid modes field", path.display()));
    }
    let mut out = Vec::with_capacity(raw_models.len());
    for item in raw_models {
        let Some(id) = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(format!("parse {}: invalid model id", path.display()));
        };
        let raw_name = match item.get("name") {
            None | Some(serde_json::Value::Null) => id,
            Some(v) => match v.as_str() {
                Some(s) if !s.trim().is_empty() => s,
                Some(_) => id,
                None => return Err(format!("parse {}: invalid model name", path.display())),
            },
        };
        let raw_efforts: &[serde_json::Value] = match item.get("efforts") {
            None | Some(serde_json::Value::Null) => &[],
            Some(v) => match v.as_array() {
                Some(arr) => arr.as_slice(),
                None => return Err(format!("parse {}: invalid model efforts", path.display())),
            },
        };
        let mut supported_efforts = Vec::new();
        for eff in raw_efforts {
            let Some(eff_str) = eff.as_str() else {
                return Err(format!("parse {}: non-string effort", path.display()));
            };
            if let Some(level) = EffortLevel::parse_lossy(eff_str)
                && !supported_efforts.contains(&level)
            {
                supported_efforts.push(level);
            }
        }
        let name = clean_antigravity_model_name(id, raw_name);
        let (family, quota_group_key) = classify_family_and_quota(id, &name);
        out.push(ModelEntry {
            id: id.to_string(),
            name,
            family,
            supported_efforts,
            quota_group_key,
            leaving_soon: item
                .get("leavingSoon")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".to_string()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        });
    }
    Ok(Some(sanitize_antigravity_models(out)))
}

fn parse_models_json_efforts(item: &serde_json::Value) -> (Vec<EffortLevel>, Option<EffortLevel>) {
    let default_effort = item
        .get("defaultEffort")
        .or_else(|| item.get("thinking").and_then(|t| t.get("defaultEffort")))
        .and_then(serde_json::Value::as_str)
        .and_then(EffortLevel::parse_lossy);

    if let Some(map) = item
        .get("thinkingLevelMap")
        .and_then(serde_json::Value::as_object)
    {
        let mut supported = Vec::new();
        for level in EffortLevel::ALL {
            if map
                .get(level.as_str())
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                supported.push(level);
            }
        }
        return (supported, default_effort);
    }

    if let Some(eff_arr) = item
        .get("thinking")
        .and_then(|t| t.get("efforts"))
        .and_then(serde_json::Value::as_array)
    {
        let mut supported = Vec::new();
        for e in eff_arr {
            if let Some(level) = e.as_str().and_then(EffortLevel::parse_lossy)
                && !supported.contains(&level)
            {
                supported.push(level);
            }
        }
        return (supported, default_effort);
    }

    let enabled = item
        .get("reasoning")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || item
            .get("thinking")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || item
            .get("thinking")
            .and_then(|t| t.get("enabled"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
    let supported = if enabled {
        EffortLevel::ALL.to_vec()
    } else {
        Vec::new()
    };
    (supported, default_effort)
}

pub fn load_models_json_strict(path: &Path) -> Result<Option<Vec<ModelEntry>>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {}: {err}", path.display()))?;
    let Some(providers) = val.get("providers").and_then(serde_json::Value::as_object) else {
        return Err(format!("parse {}: missing providers object", path.display()));
    };
    let mut out = Vec::new();
    for (prov_slug, prov_val) in providers {
        let slug = prov_slug.trim();
        if slug.is_empty() || !prov_val.is_object() {
            continue;
        }
        let Some(models_val) = prov_val.get("models") else {
            continue;
        };
        let mut push_item = |fallback_id: Option<&str>, item: &serde_json::Value| {
            let Some(id) = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| fallback_id.map(str::trim).filter(|s| !s.is_empty()))
            else {
                return;
            };
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let (supported_efforts, default_effort) =
                if slug == "antigravity" && is_non_reasoning_orchestrator_id(id) {
                    (Vec::new(), None)
                } else {
                    parse_models_json_efforts(item)
                };
            let (provider, provider_source) = match slug {
                "antigravity" => (ProviderKind::AntigravityAcp, ProviderSourceKind::ModelsJson),
                "gemini-web" => (ProviderKind::GeminiWebTasks, ProviderSourceKind::ModelsJson),
                _ => (ProviderKind::External, ProviderSourceKind::ModelsJson),
            };
            out.push(ModelEntry {
                id: id.to_string(),
                name,
                family: slug.to_string(),
                supported_efforts,
                quota_group_key: None,
                leaving_soon: false,
                provider,
                provider_slug: Some(slug.to_string()),
                provider_source,
                default_effort,
            });
        };
        if let Some(arr) = models_val.as_array() {
            for item in arr {
                if item.is_object() {
                    push_item(None, item);
                }
            }
        } else if let Some(map) = models_val.as_object() {
            for (k, item) in map {
                if item.is_object() {
                    push_item(Some(k), item);
                }
            }
        }
    }
    Ok(Some(out))
}

pub fn load_saved_model_efforts_strict(
    path: &Path,
) -> Result<Option<BTreeMap<String, EffortLevel>>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {}: {err}", path.display()))?;
    if !val.is_object() {
        return Err(format!("parse {}: expected JSON object", path.display()));
    }
    let mut out = BTreeMap::new();
    let map = val
        .get("modelThinkingLevels")
        .or_else(|| val.get("thinkingLevels"))
        .and_then(serde_json::Value::as_object);
    if let Some(entries) = map {
        for (key, level_val) in entries {
            if let Some(level) = level_val.as_str().and_then(EffortLevel::parse_lossy) {
                out.insert(key.clone(), level);
            }
        }
    }
    Ok(Some(out))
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
            Some(vec!["antigravity".to_string(), "gemini-web".to_string()])
        );
        assert_eq!(loaded.model_effort.hidden_providers, vec!["foo"]);
        assert_eq!(loaded.model_effort.hidden_models, vec!["a/b"]);
        assert_eq!(loaded.model_effort.shown_models, vec!["c/d"]);
        assert_eq!(loaded.model_effort.model_order, None);
        assert_eq!(loaded.model_effort.provider_order, None);
        assert_eq!(loaded.auto_mode.default_mode, None);

        save_pi_agy_config_to_path(&path, &loaded).unwrap();
        let saved_str = fs::read_to_string(&path).unwrap();
        assert!(
            !saved_str.contains("null"),
            "serialized JSON must omit None fields: {saved_str}"
        );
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

    #[test]
    fn strict_pi_loaders_parse_variants_and_reject_corrupt() {
        let dir = std::env::temp_dir().join(format!("agy_pi_strict_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cat = dir.join("catalog.json");
        assert!(load_antigravity_catalog_strict(&cat).unwrap().is_none());
        fs::write(
            &cat,
            r#"{"models":[{"id":"gemini-4-hydrogen","name":"Hydrogen","efforts":["minimal","high","xhigh"]},{"id":"gemini-pro-orchestrator-neon","name":"Neon","efforts":[]}],"modes":[]}"#,
        )
        .unwrap();
        let parsed_cat = load_antigravity_catalog_strict(&cat).unwrap().unwrap();
        assert_eq!(parsed_cat.len(), 2);
        assert_eq!(parsed_cat[0].name, "Gemini 4 Hydrogen");
        assert_eq!(
            parsed_cat[0].supported_efforts,
            vec![EffortLevel::Minimal, EffortLevel::High, EffortLevel::Xhigh]
        );
        assert_eq!(parsed_cat[1].name, "Orchestrator (Neon)");
        assert!(parsed_cat[1].supported_efforts.is_empty());
        fs::write(&cat, r#"{"models":[{"id":"gemini-4-neon"}]}"#).unwrap();
        let minimal_cat = load_antigravity_catalog_strict(&cat).unwrap().unwrap();
        assert_eq!(minimal_cat.len(), 1);
        assert_eq!(minimal_cat[0].name, "Gemini 4 Neon");
        assert!(minimal_cat[0].supported_efforts.is_empty());
        fs::write(&cat, r#"{"models":"bad"}"#).unwrap();
        assert!(load_antigravity_catalog_strict(&cat).is_err());
        fs::write(&cat, r#"{"models":[{"id":123}]}"#).unwrap();
        assert!(load_antigravity_catalog_strict(&cat).is_err());
        fs::write(&cat, r#"{"models":[],"modes":"bad"}"#).unwrap();
        assert!(load_antigravity_catalog_strict(&cat).is_err());

        let models_path = dir.join("models.json");
        fs::write(
            &models_path,
            r#"{"providers":{
                "opencode-free":{"apiKey":"secret-do-not-store","models":[{"id":"deepseek-v4.1-flash-1214-free","name":"DeepSeek Flash","thinkingLevelMap":{"low":"low","high":"high","max":null},"defaultEffort":"high"}]},
                "map-prov":{"models":{"m-obj":{"reasoning":true,"thinking":{"efforts":["minimal","med"]}},"m-plain":{"reasoning":false}}}
            }}"#,
        )
        .unwrap();
        let parsed_models = load_models_json_strict(&models_path).unwrap().unwrap();
        assert_eq!(parsed_models.len(), 3);
        let ds = parsed_models
            .iter()
            .find(|m| m.id == "deepseek-v4.1-flash-1214-free")
            .unwrap();
        assert_eq!(ds.provider, ProviderKind::External);
        assert_eq!(ds.provider_slug(), "opencode-free");
        assert_eq!(ds.provider_source, ProviderSourceKind::ModelsJson);
        assert_eq!(ds.supported_efforts, vec![EffortLevel::Low, EffortLevel::High]);
        assert_eq!(ds.default_effort, Some(EffortLevel::High));
        assert!(!format!("{ds:?}").contains("secret-do-not-store"));
        let m_obj = parsed_models.iter().find(|m| m.id == "m-obj").unwrap();
        assert_eq!(
            m_obj.supported_efforts,
            vec![EffortLevel::Minimal, EffortLevel::Medium]
        );
        let m_plain = parsed_models.iter().find(|m| m.id == "m-plain").unwrap();
        assert!(m_plain.supported_efforts.is_empty());

        let settings_path = dir.join("settings.json");
        fs::write(
            &settings_path,
            r#"{"modelThinkingLevels":{"antigravity/gemini-4-hydrogen":"xhigh","bad/key":"bogus"}}"#,
        )
        .unwrap();
        let saved = load_saved_model_efforts_strict(&settings_path)
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.get("antigravity/gemini-4-hydrogen"),
            Some(&EffortLevel::Xhigh)
        );
        assert!(!saved.contains_key("bad/key"));

        let cfg_path = dir.join("pi-agy.json");
        assert!(load_pi_agy_config_strict(&cfg_path).unwrap().is_none());
        fs::write(&cfg_path, "[]").unwrap();
        assert!(load_pi_agy_config_strict(&cfg_path).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rf2_open_folder_and_gw_keymaps_skip_default_on_save() {
        let cfg = PiAgyConfig::default();
        assert_eq!(cfg.keymaps.open_folder, "alt+o");
        assert_eq!(cfg.keymaps.gw_action_bar, "alt+g");
        assert_eq!(cfg.keymaps.model_lock, "alt+shift+k");

        let default_json: serde_json::Value =
            serde_json::to_value(&cfg).expect("serialize default PiAgyConfig");
        assert!(default_json["keymaps"].get("openFolder").is_none());
        assert!(default_json["keymaps"].get("gwActionBar").is_none());

        let custom: PiAgyConfig = serde_json::from_str(
            r#"{
                "keymaps": {
                    "openFolder": "ctrl+o",
                    "gwActionBar": "ctrl+g"
                }
            }"#,
        )
        .expect("deserialize custom keymaps");
        let custom_json: serde_json::Value =
            serde_json::to_value(&custom).expect("serialize custom PiAgyConfig");
        assert_eq!(custom_json["keymaps"]["openFolder"], "ctrl+o");
        assert_eq!(custom_json["keymaps"]["gwActionBar"], "ctrl+g");
        let reloaded: PiAgyConfig =
            serde_json::from_value(custom_json).expect("reload custom PiAgyConfig");
        assert_eq!(reloaded.keymaps.open_folder, "ctrl+o");
        assert_eq!(reloaded.keymaps.gw_action_bar, "ctrl+g");

        let mut blank: PiAgyConfig = serde_json::from_str(
            r#"{
                "keymaps": {
                    "openFolder": "   ",
                    "gwActionBar": "\t"
                }
            }"#,
        )
        .expect("deserialize blank keymaps");
        blank.normalize();
        assert_eq!(blank.keymaps.open_folder, "alt+o");
        assert_eq!(blank.keymaps.gw_action_bar, "alt+g");
    }

    #[test]
    fn resolve_pi_agy_config_path_prefers_existing_else_xdg_when_pi_absent() {
        let dir = std::env::temp_dir().join(format!("agy-cfg-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let xdg = dir.join("xdg");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&xdg).unwrap();

        // Neither exists and no ~/.pi/agent/ dir -> defaults to XDG ~/.config/agy/pi-agy.json.
        assert_eq!(
            resolve_pi_agy_config_path_from(None, &home, Some(&xdg)),
            xdg.join("agy/pi-agy.json")
        );

        // With ~/.pi/agent/ directory present -> preserves legacy primary path.
        fs::create_dir_all(home.join(".pi/agent")).unwrap();
        assert_eq!(
            resolve_pi_agy_config_path_from(None, &home, Some(&xdg)),
            home.join(".pi/agent/pi-agy.json")
        );

        // Existing XDG fallback wins when primary file does not exist.
        let xdg_file = xdg.join("agy/pi-agy.json");
        fs::create_dir_all(xdg_file.parent().unwrap()).unwrap();
        fs::write(&xdg_file, "{}").unwrap();
        assert_eq!(
            resolve_pi_agy_config_path_from(None, &home, Some(&xdg)),
            xdg_file
        );

        // Existing primary file wins over XDG fallback.
        let primary = home.join(".pi/agent/pi-agy.json");
        fs::write(&primary, "{}").unwrap();
        assert_eq!(
            resolve_pi_agy_config_path_from(None, &home, Some(&xdg)),
            primary
        );

        // Explicit PI_CODING_AGENT_DIR always wins.
        let custom = dir.join("custom");
        assert_eq!(
            resolve_pi_agy_config_path_from(Some(&custom), &home, Some(&xdg)),
            custom.join("pi-agy.json")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_antigravity_catalog_strict_collapses_variants_and_strips_orchestrator() {
        let dir = std::env::temp_dir().join(format!("agy-cfg-cat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cat_path = dir.join("catalog.json");
        fs::write(
            &cat_path,
            r#"{
                "models": [
                    {"id": "gemini-pro-orchestrator", "name": "Orchestrator (Carbon)", "efforts": ["low", "medium"]},
                    {"id": "gemini-4-neon-high", "name": "Gemini Neon (High)", "efforts": []},
                    {"id": "gemini-4-neon-low", "name": "Gemini Neon (Low)", "efforts": []},
                    {"id": "gemini-4-neon", "name": "Gemini 4 Neon", "efforts": []}
                ]
            }"#,
        )
        .unwrap();
        let loaded = load_antigravity_catalog_strict(&cat_path)
            .unwrap()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, "gemini-pro-orchestrator");
        assert!(loaded[0].supported_efforts.is_empty());
        assert_eq!(loaded[1].id, "gemini-4-neon");
        assert_eq!(
            loaded[1].supported_efforts,
            vec![EffortLevel::Low, EffortLevel::High]
        );
    }
}
