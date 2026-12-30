use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use agy_core::margin::{
    margin_input_paths, margin_input_paths_with_homes, margin_input_paths_with_pstack_home,
    read_full_margin_and_tasks, read_full_margin_and_tasks_with_homes,
    read_full_margin_and_tasks_with_pstack_home, resolve_diag_home, resolve_watchdog_home,
};
use agy_core::model_catalog::sanitize_antigravity_models;
use agy_core::server_config::{
    PiAgyConfig, load_antigravity_catalog_strict, load_models_json_strict,
    load_pi_agy_config_strict, load_saved_model_efforts_strict,
};
use agy_protocol::session::{
    BgTaskInfo, EffortLevel, MarginSummary, ModelEntry, ProviderKind, ProviderSourceKind,
    QuotaSnapshot,
};

pub const DEFAULT_DISK_CACHE_TTL: Duration = Duration::from_secs(5);

pub type MarginFingerprint = [Option<(u128, u64, u64)>; 8];
pub type CatalogFingerprint = [Option<(u128, u64, u64)>; 6];
type MarginLoadResult = (MarginSummary, Vec<BgTaskInfo>, Option<bool>);
type MarginCacheGen = (u64, u64);

#[derive(Debug, Clone)]
pub struct CachedMarginEntry {
    pub fingerprint: MarginFingerprint,
    pub margin: MarginSummary,
    pub bg_tasks: Vec<BgTaskInfo>,
    pub fully_idle: Option<bool>,
    pub cached_at: Instant,
}

#[derive(Debug, Clone)]
pub struct CachedCatalogSlices {
    pub fingerprint: CatalogFingerprint,
    pub config: Option<PiAgyConfig>,
    pub antigravity: Vec<ModelEntry>,
    pub custom_models_json: Vec<ModelEntry>,
    pub saved_model_efforts: std::collections::BTreeMap<String, EffortLevel>,
    pub pinned_model_ids: Vec<String>,
    pub cached_at: Instant,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCacheStats {
    pub margin_hits: u64,
    pub margin_misses: u64,
    pub catalog_hits: u64,
    pub catalog_misses: u64,
}

#[derive(Debug, Default)]
struct CacheInner {
    margin: HashMap<(String, MarginFingerprint), CachedMarginEntry>,
    margin_by_session: HashMap<String, MarginFingerprint>,
    margin_session_gen: HashMap<String, u64>,
    invalidate_all_gen: u64,
    catalog_gen: u64,
    catalog: Option<CachedCatalogSlices>,
    quota: Option<(Instant, QuotaSnapshot)>,
    stats: DiskCacheStats,
}

fn stat_fingerprint(path: Option<&Path>) -> Option<(u128, u64, u64)> {
    let p = path?;
    let meta = fs::symlink_metadata(p).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    Some((mtime_ns, meta.len(), ino))
}

pub fn fingerprint_margin_paths(paths: &[Option<PathBuf>; 8]) -> MarginFingerprint {
    [
        stat_fingerprint(paths[0].as_deref()),
        stat_fingerprint(paths[1].as_deref()),
        stat_fingerprint(paths[2].as_deref()),
        stat_fingerprint(paths[3].as_deref()),
        stat_fingerprint(paths[4].as_deref()),
        stat_fingerprint(paths[5].as_deref()),
        stat_fingerprint(paths[6].as_deref()),
        stat_fingerprint(paths[7].as_deref()),
    ]
}

fn load_state_catalog(path: &Path) -> Vec<ModelEntry> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<ModelEntry>>(&raw).ok())
        .map(|ms| {
            let filtered = ms
                .into_iter()
                .filter(|m| m.provider == ProviderKind::AntigravityAcp)
                .map(|mut m| {
                    if m.provider_slug.is_none() {
                        m.provider_slug = Some("antigravity".to_string());
                    }
                    if m.provider_source == ProviderSourceKind::BuiltIn {
                        m.provider_source = ProviderSourceKind::Extension;
                    }
                    m
                })
                .collect();
            sanitize_antigravity_models(filtered)
        })
        .unwrap_or_default()
}

fn load_pinned_models(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

pub struct DiskCache {
    ttl: Duration,
    inner: Mutex<CacheInner>,
}

impl Default for DiskCache {
    fn default() -> Self {
        Self::new(DEFAULT_DISK_CACHE_TTL)
    }
}

impl DiskCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(CacheInner::default()),
        }
    }

    pub fn stats(&self) -> DiskCacheStats {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    pub fn invalidate_session(&self, acp_session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let g = guard
            .margin_session_gen
            .entry(acp_session_id.to_string())
            .or_insert(0);
        *g = g.saturating_add(1);
        if let Some(fp) = guard.margin_by_session.remove(acp_session_id) {
            guard.margin.remove(&(acp_session_id.to_string(), fp));
        }
        guard
            .margin
            .retain(|(sid, _), _| sid != acp_session_id);
    }

    pub fn invalidate_all(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.invalidate_all_gen = guard.invalidate_all_gen.saturating_add(1);
        guard.catalog_gen = guard.catalog_gen.saturating_add(1);
        guard.margin.clear();
        guard.margin_by_session.clear();
        guard.catalog = None;
        guard.quota = None;
    }

    pub fn invalidate_quota(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.quota = None;
    }

    pub fn cached_quota(&self) -> Option<QuotaSnapshot> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .quota
            .as_ref()
            .filter(|(at, _)| at.elapsed() < self.ttl)
            .map(|(_, q)| q.clone())
    }

    pub fn set_quota(&self, quota: QuotaSnapshot) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.quota = Some((Instant::now(), quota));
    }

    pub fn get_or_load_margin(
        &self,
        acp_session_id: &str,
        brain_dir: &Path,
        home: &Path,
        now_ms: u64,
    ) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
        let paths = margin_input_paths(brain_dir, home, acp_session_id);
        let fp = fingerprint_margin_paths(&paths);
        let expected_gen = match self.lookup_margin(acp_session_id, fp) {
            Ok(hit) => return hit,
            Err(g) => g,
        };
        let loaded = read_full_margin_and_tasks(brain_dir, Some(home), Some(acp_session_id), now_ms);
        self.store_margin_if_gen(acp_session_id, fp, expected_gen, &loaded);
        loaded
    }

    pub fn get_or_load_margin_with_pstack_home(
        &self,
        acp_session_id: &str,
        brain_dir: &Path,
        home: &Path,
        pstack_home: &Path,
        now_ms: u64,
    ) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
        let diag_home = resolve_diag_home(home);
        let watchdog_home = resolve_watchdog_home(home);
        let paths = margin_input_paths_with_pstack_home(
            brain_dir,
            home,
            &diag_home,
            &watchdog_home,
            pstack_home,
            acp_session_id,
        );
        let fp = fingerprint_margin_paths(&paths);
        let expected_gen = match self.lookup_margin(acp_session_id, fp) {
            Ok(hit) => return hit,
            Err(g) => g,
        };
        let loaded = read_full_margin_and_tasks_with_pstack_home(
            brain_dir,
            Some(home),
            Some(&diag_home),
            Some(&watchdog_home),
            Some(pstack_home),
            Some(acp_session_id),
            now_ms,
        );
        self.store_margin_if_gen(acp_session_id, fp, expected_gen, &loaded);
        loaded
    }

    pub fn get_or_load_margin_with_homes(
        &self,
        acp_session_id: &str,
        brain_dir: &Path,
        home: &Path,
        diag_home: &Path,
        watchdog_home: &Path,
        now_ms: u64,
    ) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
        let paths =
            margin_input_paths_with_homes(brain_dir, home, diag_home, watchdog_home, acp_session_id);
        let fp = fingerprint_margin_paths(&paths);
        let expected_gen = match self.lookup_margin(acp_session_id, fp) {
            Ok(hit) => return hit,
            Err(g) => g,
        };
        let loaded = read_full_margin_and_tasks_with_homes(
            brain_dir,
            Some(home),
            Some(diag_home),
            Some(watchdog_home),
            Some(acp_session_id),
            now_ms,
        );
        self.store_margin_if_gen(acp_session_id, fp, expected_gen, &loaded);
        loaded
    }

    fn lookup_margin(
        &self,
        acp_session_id: &str,
        fp: MarginFingerprint,
    ) -> Result<MarginLoadResult, MarginCacheGen> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let key = (acp_session_id.to_string(), fp);
        if let Some(entry) = guard.margin.get(&key)
            && entry.cached_at.elapsed() < self.ttl
        {
            let res = (
                entry.margin.clone(),
                entry.bg_tasks.clone(),
                entry.fully_idle,
            );
            guard.stats.margin_hits += 1;
            return Ok(res);
        }
        guard.stats.margin_misses += 1;
        let sess_gen = guard
            .margin_session_gen
            .get(acp_session_id)
            .copied()
            .unwrap_or(0);
        Err((guard.invalidate_all_gen, sess_gen))
    }

    fn store_margin_if_gen(
        &self,
        acp_session_id: &str,
        fp: MarginFingerprint,
        expected_gen: (u64, u64),
        loaded: &(MarginSummary, Vec<BgTaskInfo>, Option<bool>),
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_sess_gen = guard
            .margin_session_gen
            .get(acp_session_id)
            .copied()
            .unwrap_or(0);
        if (guard.invalidate_all_gen, cur_sess_gen) != expected_gen {
            return;
        }
        if let Some(old_fp) = guard
            .margin_by_session
            .insert(acp_session_id.to_string(), fp)
            && old_fp != fp
        {
            guard.margin.remove(&(acp_session_id.to_string(), old_fp));
        }
        guard.margin.insert(
            (acp_session_id.to_string(), fp),
            CachedMarginEntry {
                fingerprint: fp,
                margin: loaded.0.clone(),
                bg_tasks: loaded.1.clone(),
                fully_idle: loaded.2,
                cached_at: Instant::now(),
            },
        );
    }

    pub fn get_or_load_catalog(
        &self,
        cfg_path: &Path,
        agent_dir: &Path,
        state_dir: &Path,
    ) -> CachedCatalogSlices {
        let cat_path = agent_dir.join("antigravity/catalog.json");
        let models_path = agent_dir.join("models.json");
        let settings_path = agent_dir.join("settings.json");
        let state_cat_path = state_dir.join("catalog.json");
        let pins_path = state_dir.join("pinned_models.json");

        let fp: CatalogFingerprint = [
            stat_fingerprint(Some(cfg_path)),
            stat_fingerprint(Some(&cat_path)),
            stat_fingerprint(Some(&models_path)),
            stat_fingerprint(Some(&settings_path)),
            stat_fingerprint(Some(&state_cat_path)),
            stat_fingerprint(Some(&pins_path)),
        ];

        let expected_gen = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref entry) = guard.catalog
                && entry.fingerprint == fp
                && entry.cached_at.elapsed() < self.ttl
            {
                let res = entry.clone();
                guard.stats.catalog_hits += 1;
                return res;
            }
            guard.stats.catalog_misses += 1;
            guard.catalog_gen
        };

        let config = load_pi_agy_config_strict(cfg_path).ok().flatten();
        let disk_agy = load_antigravity_catalog_strict(&cat_path)
            .ok()
            .flatten()
            .unwrap_or_default();
        let antigravity = if !disk_agy.is_empty() {
            disk_agy
        } else {
            load_state_catalog(&state_cat_path)
        };
        let custom_models_json = load_models_json_strict(&models_path)
            .ok()
            .flatten()
            .unwrap_or_default();
        let saved_model_efforts = load_saved_model_efforts_strict(&settings_path)
            .ok()
            .flatten()
            .unwrap_or_default();
        let pinned_model_ids = load_pinned_models(&pins_path);

        let slices = CachedCatalogSlices {
            fingerprint: fp,
            config,
            antigravity,
            custom_models_json,
            saved_model_efforts,
            pinned_model_ids,
            cached_at: Instant::now(),
        };

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.catalog_gen == expected_gen {
            guard.catalog = Some(slices.clone());
        }
        slices
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agy_disk_cache_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mutating_any_of_the_6_margin_inputs_busts_cache_within_5s_window() {
        let root = unique_dir("6inputs");
        let home = root.join("home");
        let diag_home = root.join("diag");
        let wd_home = root.join("wd");
        let cid = "11111111-2222-3333-4444-555555555555";
        let brain = home.join(".gemini/antigravity/brain").join(cid);
        let sys_margin = brain.join(".system_generated/margin");
        let sys_logs = brain.join(".system_generated/logs");
        fs::create_dir_all(&sys_margin).unwrap();
        fs::create_dir_all(&sys_logs).unwrap();
        fs::create_dir_all(diag_home.join("pending")).unwrap();
        fs::create_dir_all(wd_home.join("sessions")).unwrap();

        let cache = DiskCache::new(Duration::from_secs(5));

        // Initial load (all 6 missing) -> miss, then immediate hit.
        let (m0, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_000);
        assert_eq!(m0.wants, None);
        assert_eq!(cache.stats().margin_misses, 1);

        let _ = cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_001);
        assert_eq!(cache.stats().margin_hits, 1);

        // 1. Mutate intent.json
        thread::sleep(Duration::from_millis(5));
        fs::write(
            sys_margin.join("intent.json"),
            r#"{"wants":"goal one","take":{"stance":"fine","label":"ok"}}"#,
        )
        .unwrap();
        let (m1, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_002);
        assert_eq!(m1.wants.as_deref(), Some("goal one"));
        assert_eq!(cache.stats().margin_misses, 2);

        // 2. Mutate topics.json
        thread::sleep(Duration::from_millis(5));
        fs::write(
            sys_margin.join("topics.json"),
            r#"{"topic":"topic-A","topics":["topic-A"]}"#,
        )
        .unwrap();
        let (m2, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_003);
        assert_eq!(m2.topic.as_deref(), Some("topic-A"));
        assert_eq!(cache.stats().margin_misses, 3);

        // 3. Mutate outcome.json
        thread::sleep(Duration::from_millis(5));
        fs::write(
            sys_margin.join("outcome.json"),
            r#"{"kind":"clear","label":"verified"}"#,
        )
        .unwrap();
        let (m3, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_004);
        assert_eq!(m3.outcome_label.as_deref(), Some("verified"));
        assert_eq!(cache.stats().margin_misses, 4);

        // 4. Mutate .system_generated/logs/transcript.jsonl
        thread::sleep(Duration::from_millis(5));
        fs::write(
            sys_logs.join("transcript.jsonl"),
            r#"{"tool":"read_file","path":"/tmp/foo.rs"}"#,
        )
        .unwrap();
        let _ = cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_005);
        assert_eq!(cache.stats().margin_misses, 5);

        // 5. Mutate diagnostics pending/<cid>.json
        thread::sleep(Duration::from_millis(5));
        fs::write(
            diag_home.join("pending").join(format!("{cid}.json")),
            r#"{"diag_enabled":true,"diag_ok":false,"diag_errors":2,"active_unfixed":{"a.rs":"err1","b.rs":"err2"}}"#,
        )
        .unwrap();
        let (m5, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_006);
        assert!(!m5.diag_ok);
        assert_eq!(m5.diag_errors, 2);
        assert_eq!(cache.stats().margin_misses, 6);

        // 6. Mutate watchdog sessions/<cid>.json
        thread::sleep(Duration::from_millis(5));
        fs::write(
            wd_home.join("sessions").join(format!("{cid}.json")),
            r#"{"ok":false,"alert":"loop detected","fullyIdle":true}"#,
        )
        .unwrap();
        let (m6, _, fully_idle) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_007);
        assert!(!m6.watchdog_ok);
        assert_eq!(m6.watchdog_alert.as_deref(), Some("loop detected"));
        assert_eq!(fully_idle, Some(true));
        assert_eq!(cache.stats().margin_misses, 7);

        // Unchanged call hits cache.
        let (m6_hit, _, _) =
            cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_008);
        assert_eq!(m6_hit.watchdog_alert.as_deref(), Some("loop detected"));
        assert_eq!(cache.stats().margin_hits, 2);

        // Explicit invalidate_session busts cache even with unchanged files.
        cache.invalidate_session(cid);
        let _ = cache.get_or_load_margin_with_homes(cid, &brain, &home, &diag_home, &wd_home, 1_009);
        assert_eq!(cache.stats().margin_misses, 8);

        // Catalog caching & invalidate_all + invalidate_quota.
        let agent_dir = root.join("agent");
        let state_dir = root.join("state");
        fs::create_dir_all(agent_dir.join("antigravity")).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let cfg_path = agent_dir.join("pi-agy.json");
        fs::write(&cfg_path, r#"{"autoCompact":{"enabled":false}}"#).unwrap();

        let c1 = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert!(!c1.config.as_ref().unwrap().auto_compact.enabled);
        assert_eq!(cache.stats().catalog_misses, 1);

        let _ = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert_eq!(cache.stats().catalog_hits, 1);

        cache.set_quota(QuotaSnapshot {
            groups: vec![],
            fetched_at_ms: 42,
        });
        assert!(cache.cached_quota().is_some());
        cache.invalidate_quota();
        assert!(cache.cached_quota().is_none());

        cache.invalidate_all();
        let _ = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert_eq!(cache.stats().catalog_misses, 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalidation_generation_guard_and_state_dir_catalog_fingerprint() {
        let root = unique_dir("gen_guard");
        let agent_dir = root.join("agent");
        let state_dir = root.join("state");
        fs::create_dir_all(agent_dir.join("antigravity")).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let cfg_path = agent_dir.join("pi-agy.json");
        fs::write(&cfg_path, r#"{"autoCompact":{"enabled":true}}"#).unwrap();

        let cache = DiskCache::new(Duration::from_secs(60));
        let c0 = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert!(c0.pinned_model_ids.is_empty());
        assert_eq!(cache.stats().catalog_misses, 1);

        // Mutating state_dir/pinned_models.json busts catalog cache within TTL.
        thread::sleep(Duration::from_millis(5));
        fs::write(state_dir.join("pinned_models.json"), r#"["gemini-helium"]"#).unwrap();
        let c1 = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert_eq!(c1.pinned_model_ids, vec!["gemini-helium".to_string()]);
        assert_eq!(cache.stats().catalog_misses, 2);

        // Mutating state_dir/catalog.json busts catalog cache within TTL.
        thread::sleep(Duration::from_millis(5));
        fs::write(
            state_dir.join("catalog.json"),
            r#"[{"id":"gemini-helium","name":"Gemini Helium","family":"Gemini","provider":"antigravity_acp"}]"#,
        )
        .unwrap();
        let c2 = cache.get_or_load_catalog(&cfg_path, &agent_dir, &state_dir);
        assert_eq!(c2.antigravity.len(), 1);
        assert_eq!(cache.stats().catalog_misses, 3);

        // Simulated concurrent margin load + invalidation: stale write is rejected.
        let fp = [None; 8];
        let stale_gen = cache.lookup_margin("cid-race", fp).unwrap_err();
        cache.invalidate_session("cid-race");
        let stale_val = (
            MarginSummary {
                wants: Some("stale".into()),
                ..Default::default()
            },
            Vec::new(),
            None,
        );
        cache.store_margin_if_gen("cid-race", fp, stale_gen, &stale_val);
        assert!(
            cache.lookup_margin("cid-race", fp).is_err(),
            "stale margin write must not overwrite newer session invalidation"
        );

        // Fresh generation write succeeds until invalidate_all bumps global gen.
        let fresh_gen = cache.lookup_margin("cid-race", fp).unwrap_err();
        cache.store_margin_if_gen("cid-race", fp, fresh_gen, &stale_val);
        assert!(cache.lookup_margin("cid-race", fp).is_ok());

        cache.invalidate_all();
        cache.store_margin_if_gen("cid-race", fp, fresh_gen, &stale_val);
        assert!(
            cache.lookup_margin("cid-race", fp).is_err(),
            "stale margin write must not overwrite invalidate_all"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
