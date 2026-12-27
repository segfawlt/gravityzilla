use agy_protocol::config_dto::ModelEffortConfig;
use agy_protocol::session::{EffortLevel, ModelEntry};
use std::collections::BTreeMap;

pub const PREFERRED_ANTIGRAVITY_ORDER: &[&str] = &[
    "gemini-4-hydrogen",
    "gemini-helium",
    "gemini-4-neon",
    "gemini-4-carbon",
    "gemini-pro-orchestrator-neon",
    "gemini-pro-orchestrator",
    "gemini-pro-orchestrator-argon",
    "claude-sonnet-5-5",
    "claude-opus-5-5",
];

pub const CLEAN_NAME_OVERRIDES: &[(&str, &str)] = &[
    ("default", "Auto"),
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-helium", "Gemini Helium"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-4-carbon", "Gemini 4 Carbon"),
    ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
    ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
    ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
    ("claude-opus-5-5", "Claude Opus 5.5"),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
];

pub fn is_non_reasoning_orchestrator_id(id: &str) -> bool {
    id.to_ascii_lowercase().contains("orchestrator")
}

pub fn clean_antigravity_model_name(id: &str, raw_name: &str) -> String {
    if let Some((_, label)) = CLEAN_NAME_OVERRIDES.iter().find(|(k, _)| *k == id) {
        return (*label).to_string();
    }
    let trimmed = raw_name.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        id.to_string()
    }
}

pub fn clean_model_name(model: &ModelEntry) -> String {
    if model.provider_slug() == "antigravity" {
        return clean_antigravity_model_name(&model.id, &model.name);
    }
    let trimmed = model.name.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        model.id.clone()
    }
}

pub fn snap_effort(current: Option<EffortLevel>, supported: &[EffortLevel]) -> Option<EffortLevel> {
    if supported.is_empty() {
        return None;
    }
    if let Some(cur) = current
        && supported.contains(&cur)
    {
        return Some(cur);
    }
    let Some(cur) = current else {
        return supported
            .iter()
            .copied()
            .find(|e| *e == EffortLevel::Medium)
            .or_else(|| supported.first().copied());
    };
    let target_idx = EffortLevel::ALL
        .iter()
        .position(|e| *e == cur)
        .unwrap_or(0) as isize;
    supported.iter().copied().min_by_key(|cand| {
        let idx = EffortLevel::ALL
            .iter()
            .position(|e| e == cand)
            .unwrap_or(0) as isize;
        (idx - target_idx).abs()
    })
}

pub fn step_effort_opt(
    current: Option<EffortLevel>,
    supported: &[EffortLevel],
    delta: isize,
) -> Option<EffortLevel> {
    if supported.is_empty() {
        return None;
    }
    let base = snap_effort(current, supported)?;
    let idx = supported.iter().position(|e| *e == base).unwrap_or(0) as isize;
    let next = (idx + delta).clamp(0, (supported.len() - 1) as isize) as usize;
    Some(supported[next])
}

pub fn is_provider_hidden(provider: &str, cfg: &ModelEffortConfig) -> bool {
    if let Some(ref enabled) = cfg.enabled_providers {
        !enabled.iter().any(|p| p == provider)
    } else {
        cfg.hidden_providers.iter().any(|p| p == provider)
    }
}

pub fn is_model_hidden(model: &ModelEntry, cfg: &ModelEffortConfig) -> bool {
    let key = model.canonical_key();
    if cfg.hidden_models.iter().any(|k| k == &key || k == &model.id) {
        return true;
    }
    if cfg.shown_models.iter().any(|k| k == &key || k == &model.id) {
        return false;
    }
    is_provider_hidden(model.provider_slug(), cfg)
}

pub fn matches_model_query(model: &ModelEntry, query: &str) -> bool {
    let trimmed = query.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {}",
        clean_model_name(model),
        model.provider_slug(),
        model.id,
        model.name
    )
    .to_ascii_lowercase();
    trimmed.split_whitespace().all(|tok| hay.contains(tok))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderGroup {
    pub provider: String,
    pub models: Vec<ModelEntry>,
}

fn order_index(order: &[String], model: &ModelEntry) -> Option<usize> {
    let key = model.canonical_key();
    order
        .iter()
        .position(|k| k == &key)
        .or_else(|| order.iter().position(|k| k == &model.id))
}

pub fn group_models_by_provider(
    models: &[ModelEntry],
    cfg: &ModelEffortConfig,
    include_hidden: bool,
) -> Vec<ProviderGroup> {
    let filtered: Vec<&ModelEntry> = models
        .iter()
        .filter(|m| include_hidden || !is_model_hidden(m, cfg))
        .collect();
    let base: Vec<&ModelEntry> = if !filtered.is_empty() || include_hidden {
        filtered
    } else {
        models.iter().collect()
    };

    let mut buckets: BTreeMap<String, Vec<ModelEntry>> = BTreeMap::new();
    let mut source_ranks: BTreeMap<String, u8> = BTreeMap::new();
    for m in base {
        let slug = m.provider_slug().to_string();
        let rank = m.provider_source.rank();
        source_ranks
            .entry(slug.clone())
            .and_modify(|r| *r = (*r).min(rank))
            .or_insert(rank);
        buckets.entry(slug).or_default().push(m.clone());
    }

    let mut providers: Vec<String> = buckets.keys().cloned().collect();
    let custom_prov = cfg.provider_order.as_deref().unwrap_or(&[]);
    providers.sort_by(|a, b| {
        if !custom_prov.is_empty() {
            match (
                custom_prov.iter().position(|p| p == a),
                custom_prov.iter().position(|p| p == b),
            ) {
                (Some(ia), Some(ib)) => return ia.cmp(&ib),
                (Some(_), None) => return std::cmp::Ordering::Less,
                (None, Some(_)) => return std::cmp::Ordering::Greater,
                (None, None) => {}
            }
        }
        match (a == "antigravity", b == "antigravity") {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        let ra = source_ranks.get(a).copied().unwrap_or(5);
        let rb = source_ranks.get(b).copied().unwrap_or(5);
        ra.cmp(&rb).then_with(|| a.cmp(b))
    });

    let custom_models = cfg.model_order.as_deref().unwrap_or(&[]);
    providers
        .into_iter()
        .map(|provider| {
            let mut list = buckets.remove(&provider).unwrap_or_default();
            list.sort_by(|a, b| {
                if !custom_models.is_empty() {
                    match (
                        order_index(custom_models, a),
                        order_index(custom_models, b),
                    ) {
                        (Some(ia), Some(ib)) => return ia.cmp(&ib),
                        (Some(_), None) => return std::cmp::Ordering::Less,
                        (None, Some(_)) => return std::cmp::Ordering::Greater,
                        (None, None) => {}
                    }
                }
                if a.provider_slug() == "antigravity" && b.provider_slug() == "antigravity" {
                    let pa = PREFERRED_ANTIGRAVITY_ORDER.iter().position(|k| *k == a.id);
                    let pb = PREFERRED_ANTIGRAVITY_ORDER.iter().position(|k| *k == b.id);
                    match (pa, pb) {
                        (Some(ia), Some(ib)) => return ia.cmp(&ib),
                        (Some(_), None) => return std::cmp::Ordering::Less,
                        (None, Some(_)) => return std::cmp::Ordering::Greater,
                        (None, None) => {}
                    }
                }
                std::cmp::Ordering::Equal
            });
            ProviderGroup {
                provider,
                models: list,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerConfigTab {
    #[default]
    Models,
    Providers,
}

pub fn clamp_effort(desired: EffortLevel, supported: &[EffortLevel]) -> EffortLevel {
    if supported.is_empty() || supported.contains(&desired) {
        return desired;
    }
    supported
        .iter()
        .copied()
        .filter(|e| *e <= desired)
        .max()
        .unwrap_or_else(|| supported.iter().copied().min().unwrap_or(desired))
}

pub fn step_effort_in_list(
    current: EffortLevel,
    supported: &[EffortLevel],
    delta: isize,
) -> EffortLevel {
    let list: &[EffortLevel] = if supported.is_empty() {
        &EffortLevel::ALL
    } else {
        supported
    };
    let clamped = clamp_effort(current, list);
    let idx = list.iter().position(|e| *e == clamped).unwrap_or(0);
    let next_idx = (idx as isize + delta).clamp(0, (list.len() - 1) as isize) as usize;
    list[next_idx]
}

pub fn toggle_string_in_vec(list: &mut Vec<String>, id: &str) -> bool {
    if let Some(pos) = list.iter().position(|x| x == id) {
        list.remove(pos);
        false
    } else {
        list.push(id.to_string());
        true
    }
}

pub fn move_item_in_order(
    order: &mut Vec<String>,
    all_ids: &[String],
    target_id: &str,
    delta: isize,
) -> bool {
    for id in all_ids {
        if !order.iter().any(|existing| existing == id) {
            order.push(id.clone());
        }
    }
    if order.len() < 2 {
        return false;
    }
    let Some(pos) = order.iter().position(|id| id == target_id) else {
        return false;
    };
    let target = (pos as isize + delta).clamp(0, (order.len() - 1) as isize) as usize;
    if target == pos {
        return false;
    }
    order.swap(pos, target);
    true
}

pub fn move_within_group_order(
    order: &mut Vec<String>,
    group_ids: &[String],
    target_id: &str,
    delta: isize,
) -> bool {
    if delta == 0 || group_ids.len() < 2 {
        return false;
    }
    for id in group_ids {
        if !order.iter().any(|existing| existing == id) {
            order.push(id.clone());
        }
    }
    let group_indices: Vec<usize> = order
        .iter()
        .enumerate()
        .filter_map(|(idx, id)| group_ids.iter().any(|g| g == id).then_some(idx))
        .collect();
    let Some(g_pos) = group_indices
        .iter()
        .position(|&idx| order[idx] == target_id)
    else {
        return false;
    };
    if (g_pos == 0 && delta < 0) || (g_pos + 1 >= group_indices.len() && delta > 0) {
        return false;
    }
    let swap_g_pos = (g_pos as isize + delta) as usize;
    order.swap(group_indices[g_pos], group_indices[swap_g_pos]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{ProviderKind, ProviderSourceKind};

    #[test]
    fn clamp_effort_preserves_desired_and_clamps_down_then_up() {
        assert_eq!(
            clamp_effort(EffortLevel::High, &[EffortLevel::Low, EffortLevel::Medium]),
            EffortLevel::Medium
        );
        assert_eq!(
            clamp_effort(EffortLevel::Off, &[EffortLevel::Low, EffortLevel::High]),
            EffortLevel::Low
        );
    }

    #[test]
    fn toggle_string_and_move_order_helpers() {
        let mut hidden = Vec::new();
        assert!(toggle_string_in_vec(&mut hidden, "m1"));
        assert_eq!(hidden, vec!["m1"]);
        assert!(!toggle_string_in_vec(&mut hidden, "m1"));
        assert!(hidden.is_empty());
        let all = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut order = vec!["b".to_string()];
        assert!(move_item_in_order(&mut order, &all, "b", 1));
        assert_eq!(order, vec!["a", "b", "c"]);
        assert!(!move_item_in_order(&mut order, &all, "a", -1));
        assert!(!move_item_in_order(&mut order, &all, "c", 1));
        assert!(!move_item_in_order(&mut order, &all, "missing", 1));
        assert!(move_item_in_order(&mut order, &all, "c", -1));
        assert_eq!(order, vec!["a", "c", "b"]);
    }

    #[test]
    fn rf4_canonical_keys_disambiguate_shared_ids() {
        let agy_shared = ModelEntry {
            id: "shared-id".into(),
            name: "Shared Agy".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: ProviderSourceKind::Extension,
            default_effort: None,
        };
        let ext_shared = ModelEntry {
            id: "shared-id".into(),
            name: "Shared Ext".into(),
            family: "opencode-free".into(),
            supported_efforts: Vec::new(),
            quota_group_key: None,
            leaving_soon: false,
            provider: ProviderKind::External,
            provider_slug: Some("opencode-free".into()),
            provider_source: ProviderSourceKind::ModelsJson,
            default_effort: None,
        };
        let cfg = ModelEffortConfig {
            model_order: Some(vec!["opencode-free/shared-id".into()]),
            ..Default::default()
        };
        let groups =
            group_models_by_provider(&[agy_shared.clone(), ext_shared.clone()], &cfg, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].provider, "antigravity");
        assert_eq!(groups[1].provider, "opencode-free");
        assert_eq!(
            snap_effort(Some(EffortLevel::Medium), &agy_shared.supported_efforts),
            Some(EffortLevel::Low)
        );
    }
}
