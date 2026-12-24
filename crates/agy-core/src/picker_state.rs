use crate::pi_config::ModelEffortConfig;
use crate::quota::primary_remaining_pct;
use crate::types::{
    EffortLevel, ModelEntry, QueuedModelSwitch, QuotaSnapshot, SessionPhase, SessionSummary,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchDecision {
    AppliedImmediate {
        model_id: String,
        effective_effort: EffortLevel,
    },
    QueuedNextTurn(QueuedModelSwitch),
    BlockedLocked {
        locked_by: String,
    },
    BlockedQuotaZero {
        model_id: String,
    },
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

pub fn evaluate_model_switch(
    session: &SessionSummary,
    target_model: &ModelEntry,
    desired_effort: EffortLevel,
    quota: &QuotaSnapshot,
    current_seq: u64,
    force_interrupt_expected_seq: Option<u64>,
) -> Result<SwitchDecision, &'static str> {
    if let Some(ref locked_by) = session.model_locked_by {
        return Ok(SwitchDecision::BlockedLocked {
            locked_by: locked_by.clone(),
        });
    }
    if let Some(ref group_key) = target_model.quota_group_key
        && let Some((0, _)) = primary_remaining_pct(quota, group_key)
    {
        return Ok(SwitchDecision::BlockedQuotaZero {
            model_id: target_model.id.clone(),
        });
    }
    let effective_effort = clamp_effort(desired_effort, &target_model.supported_efforts);
    if let Some(expected_seq) = force_interrupt_expected_seq {
        if expected_seq != current_seq {
            return Err("stale_expected_seq");
        }
        return Ok(SwitchDecision::AppliedImmediate {
            model_id: target_model.id.clone(),
            effective_effort,
        });
    }
    if session.phase == SessionPhase::Working {
        return Ok(SwitchDecision::QueuedNextTurn(QueuedModelSwitch {
            model_id: target_model.id.clone(),
            desired_effort,
            effective_effort,
            expected_seq: current_seq,
        }));
    }
    Ok(SwitchDecision::AppliedImmediate {
        model_id: target_model.id.clone(),
        effective_effort,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GitSummary, MarginSummary, PermissionMode, QuotaBucket, QuotaGroup};

    fn make_session(phase: SessionPhase, locked_by: Option<&str>) -> SessionSummary {
        SessionSummary {
            id: "s1".to_string(),
            slot_number: 1,
            title: "Test".to_string(),
            repo_group: "repo".to_string(),
            cwd: "/tmp".to_string(),
            parent_id: None,
            phase,
            started_work_at_ms: None,
            updated_at_ms: 0,
            message_count: 1,
            touched: true,
            archived: false,
            model_id: "m1".to_string(),
            model_name: "M1".to_string(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: locked_by.map(str::to_string),
            queued_switch: None,
            context_tokens: 0,
            max_context_tokens: 100_000,
            git: GitSummary::default(),
            margin: MarginSummary::default(),
            last_message_preview: None,
            ..Default::default()
        }
    }
    fn make_model(id: &str, efforts: Vec<EffortLevel>, group: Option<&str>) -> ModelEntry {
        ModelEntry {
            id: id.to_string(),
            name: id.to_string(),
            family: "gemini".to_string(),
            supported_efforts: efforts,
            quota_group_key: group.map(str::to_string),
            leaving_soon: false,
            ..Default::default()
        }
    }
    fn quota_with(group: &str, pct: u8) -> QuotaSnapshot {
        QuotaSnapshot {
            groups: vec![QuotaGroup {
                key: group.to_string(),
                name: group.to_string(),
                short_name: "G".to_string(),
                buckets: vec![QuotaBucket {
                    id: "wk".to_string(),
                    window: "weekly".to_string(),
                    remaining_pct: pct,
                    reset_at_ms: None,
                }],
            }],
            fetched_at_ms: 0,
        }
    }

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
        assert_eq!(
            clamp_effort(
                EffortLevel::Medium,
                &[EffortLevel::Low, EffortLevel::Medium, EffortLevel::High]
            ),
            EffortLevel::Medium
        );
    }

    #[test]
    fn step_effort_clamps_without_wraparound() {
        let supported = [EffortLevel::Low, EffortLevel::High];
        assert_eq!(
            step_effort_in_list(EffortLevel::Medium, &supported, 1),
            EffortLevel::High
        );
        assert_eq!(
            step_effort_in_list(EffortLevel::High, &supported, 1),
            EffortLevel::High
        );
        assert_eq!(
            step_effort_in_list(EffortLevel::Low, &supported, -1),
            EffortLevel::Low
        );
        assert_eq!(
            step_effort_in_list(EffortLevel::Off, &[], 1),
            EffortLevel::Minimal
        );
        assert_eq!(step_effort_in_list(EffortLevel::Off, &[], -1), EffortLevel::Off);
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
    fn evaluate_switch_covers_lock_quota_queue_and_cas_interrupt() {
        let model = make_model("m2", vec![EffortLevel::Low, EffortLevel::Medium], Some("gemini"));
        let ok_quota = quota_with("gemini", 20);
        let zero_quota = quota_with("gemini", 0);
        let locked = make_session(SessionPhase::Idle, Some("desktop"));
        assert_eq!(
            evaluate_model_switch(&locked, &model, EffortLevel::High, &ok_quota, 5, None),
            Ok(SwitchDecision::BlockedLocked {
                locked_by: "desktop".into()
            })
        );
        let idle = make_session(SessionPhase::Idle, None);
        assert_eq!(
            evaluate_model_switch(&idle, &model, EffortLevel::High, &zero_quota, 5, None),
            Ok(SwitchDecision::BlockedQuotaZero {
                model_id: "m2".into()
            })
        );
        let working = make_session(SessionPhase::Working, None);
        assert_eq!(
            evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 7, None),
            Ok(SwitchDecision::QueuedNextTurn(QueuedModelSwitch {
                model_id: "m2".into(),
                desired_effort: EffortLevel::High,
                effective_effort: EffortLevel::Medium,
                expected_seq: 7
            }))
        );
        assert!(evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 8, Some(7)).is_err());
        assert_eq!(
            evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 7, Some(7)),
            Ok(SwitchDecision::AppliedImmediate {
                model_id: "m2".into(),
                effective_effort: EffortLevel::Medium
            })
        );
    }

    #[test]
    fn rf4_canonical_keys_disambiguate_shared_ids_and_non_reasoning_returns_none() {
        let agy_shared = ModelEntry {
            id: "shared-id".into(),
            name: "Shared Agy".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
            quota_group_key: Some("gemini".into()),
            leaving_soon: false,
            provider: crate::types::ProviderKind::AntigravityAcp,
            provider_slug: Some("antigravity".into()),
            provider_source: crate::types::ProviderSourceKind::Extension,
            default_effort: None,
        };
        let ext_shared = ModelEntry {
            id: "shared-id".into(),
            name: "Shared Ext".into(),
            family: "opencode-free".into(),
            supported_efforts: Vec::new(),
            quota_group_key: None,
            leaving_soon: false,
            provider: crate::types::ProviderKind::External,
            provider_slug: Some("opencode-free".into()),
            provider_source: crate::types::ProviderSourceKind::ModelsJson,
            default_effort: None,
        };
        assert_eq!(agy_shared.canonical_key(), "antigravity/shared-id");
        assert_eq!(ext_shared.canonical_key(), "opencode-free/shared-id");
        assert_ne!(agy_shared.canonical_key(), ext_shared.canonical_key());
        assert_eq!(snap_effort(Some(EffortLevel::High), &[]), None);
        assert_eq!(step_effort_opt(Some(EffortLevel::Low), &[], 1), None);
        let cfg = crate::pi_config::ModelEffortConfig {
            model_order: Some(vec!["opencode-free/shared-id".into()]),
            ..Default::default()
        };
        let groups = group_models_by_provider(&[agy_shared.clone(), ext_shared.clone()], &cfg, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].provider, "antigravity");
        assert_eq!(groups[1].provider, "opencode-free");
        assert_eq!(
            snap_effort(Some(EffortLevel::Medium), &agy_shared.supported_efforts),
            Some(EffortLevel::Low)
        );
    }
}
