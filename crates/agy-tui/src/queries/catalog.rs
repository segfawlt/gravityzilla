use std::collections::BTreeMap;

use agy_protocol::session::{EffortLevel, ModelEntry, SessionSummaryLite};

use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, PickerRow};
use crate::widgets::picker_state::{
    group_models_by_provider, is_non_reasoning_orchestrator_id, matches_model_query, snap_effort,
};

pub fn model_supports_reasoning(model: &ModelEntry) -> bool {
    !is_non_reasoning_orchestrator_id(&model.id) && model.has_reasoning()
}

pub fn resolve_session_supports_reasoning(
    models: &[ModelEntry],
    model_id: &str,
    provider_slug: &str,
) -> bool {
    if is_non_reasoning_orchestrator_id(model_id) {
        return false;
    }
    models
        .iter()
        .find(|m| m.id == model_id && m.provider_slug() == provider_slug)
        .or_else(|| models.iter().find(|m| m.id == model_id))
        .is_none_or(model_supports_reasoning)
}

pub fn resolve_preview_effort(
    model_efforts: &BTreeMap<String, EffortLevel>,
    model: &ModelEntry,
    preview_effort: EffortLevel,
) -> Option<EffortLevel> {
    if !model_supports_reasoning(model) {
        return None;
    }
    let ck = model.canonical_key();
    let desired = model_efforts
        .get(&ck)
        .or_else(|| model_efforts.get(&model.id))
        .copied()
        .or(model.default_effort)
        .or(Some(preview_effort));
    snap_effort(desired, &model.supported_efforts)
}

pub fn session_supports_reasoning(replica: &ReplicaStore, s: &SessionSummaryLite) -> bool {
    resolve_session_supports_reasoning(&replica.models, &s.model_id, s.effective_provider_slug())
}

pub fn active_model_entry<'a>(
    replica: &'a ReplicaStore,
    s: &SessionSummaryLite,
) -> Option<&'a ModelEntry> {
    replica
        .models
        .iter()
        .find(|m| m.id == s.model_id && m.provider_slug() == s.effective_provider_slug())
        .or_else(|| replica.models.iter().find(|m| m.id == s.model_id))
}

pub fn model_matches_token(m: &ModelEntry, token: &str) -> bool {
    token == m.canonical_key() || token == m.id
}

pub fn provider_matches_token(m: &ModelEntry, token: &str) -> bool {
    token.eq_ignore_ascii_case(m.provider_slug()) || token.eq_ignore_ascii_case(&m.family)
}

pub fn is_model_pinned(replica: &ReplicaStore, m: &ModelEntry) -> bool {
    replica
        .pinned_model_ids
        .iter()
        .any(|pid| model_matches_token(m, pid))
}

pub fn is_model_explicitly_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    view.ui_config
        .model_effort
        .hidden_models
        .iter()
        .any(|h| model_matches_token(m, h))
}

pub fn is_model_explicitly_shown(view: &ClientViewState, m: &ModelEntry) -> bool {
    view.ui_config
        .model_effort
        .shown_models
        .iter()
        .any(|s| model_matches_token(m, s))
}

pub fn is_model_provider_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    if view
        .ui_config
        .model_effort
        .hidden_providers
        .iter()
        .any(|p| provider_matches_token(m, p))
    {
        return true;
    }
    if let Some(ref enabled) = view.ui_config.model_effort.enabled_providers
        && !enabled.iter().any(|p| provider_matches_token(m, p))
    {
        return true;
    }
    false
}

pub fn is_model_effectively_hidden(view: &ClientViewState, m: &ModelEntry) -> bool {
    if is_model_explicitly_hidden(view, m) {
        return true;
    }
    if is_model_explicitly_shown(view, m) {
        return false;
    }
    is_model_provider_hidden(view, m)
}

pub fn is_provider_hidden(replica: &ReplicaStore, view: &ClientViewState, slug: &str) -> bool {
    let prov_models: Vec<&ModelEntry> = replica
        .models
        .iter()
        .filter(|m| m.provider_slug().eq_ignore_ascii_case(slug))
        .collect();
    if !prov_models.is_empty() {
        return prov_models
            .iter()
            .all(|m| is_model_provider_hidden(view, m));
    }
    if view
        .ui_config
        .model_effort
        .hidden_providers
        .iter()
        .any(|p| p.eq_ignore_ascii_case(slug))
    {
        return true;
    }
    if let Some(ref enabled) = view.ui_config.model_effort.enabled_providers
        && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
    {
        return true;
    }
    false
}

pub fn provider_order_index(order: &[String], slug: &str) -> usize {
    order
        .iter()
        .position(|token| token.eq_ignore_ascii_case(slug))
        .unwrap_or(usize::MAX)
}

pub fn visible_providers(
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
) -> Vec<(String, usize, bool)> {
    let (query, show_hidden_providers) = match modal {
        AppModal::ModelPicker(mp) => (
            mp.query.as_str(),
            mp.config_mode || mp.show_hidden_providers,
        ),
        _ => ("", false),
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut ranks: BTreeMap<String, u8> = BTreeMap::new();
    for m in &replica.models {
        let slug = m.provider_slug().to_string();
        *counts.entry(slug.clone()).or_insert(0) += 1;
        let r = m.provider_source.rank();
        ranks
            .entry(slug)
            .and_modify(|cur| *cur = (*cur).min(r))
            .or_insert(r);
    }
    let q_tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let mut entries: Vec<(String, usize, bool)> = counts
        .into_iter()
        .filter_map(|(slug, count)| {
            let hidden = is_provider_hidden(replica, view, &slug);
            if hidden && !show_hidden_providers {
                return None;
            }
            if !q_tokens.is_empty() {
                let slug_lc = slug.to_ascii_lowercase();
                let matches_all = q_tokens.iter().all(|tok| {
                    slug_lc.contains(tok.as_str())
                        || replica.models.iter().any(|m| {
                            m.provider_slug() == slug
                                && m.family.to_ascii_lowercase().contains(tok.as_str())
                        })
                });
                if !matches_all {
                    return None;
                }
            }
            Some((slug, count, hidden))
        })
        .collect();
    let prov_order = view.ui_config.model_effort.provider_order.as_deref();
    entries.sort_by(|(a, _, _), (b, _, _)| {
        if let Some(order) = prov_order {
            let ia = provider_order_index(order, a);
            let ib = provider_order_index(order, b);
            if ia != ib {
                return ia.cmp(&ib);
            }
        }
        match (a == "antigravity", b == "antigravity") {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => {
                let ra = ranks.get(a).copied().unwrap_or(5);
                let rb = ranks.get(b).copied().unwrap_or(5);
                ra.cmp(&rb).then_with(|| a.cmp(b))
            }
        }
    });
    entries
}

pub fn visible_models(
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
) -> Vec<PickerRow> {
    match modal {
        AppModal::ModelPicker(mp) => visible_models_with(replica, view, &mp.query, mp.config_mode),
        _ => visible_models_with(replica, view, "", false),
    }
}

pub fn visible_models_with(
    replica: &ReplicaStore,
    view: &ClientViewState,
    query: &str,
    config_mode: bool,
) -> Vec<PickerRow> {
    let filtered: Vec<ModelEntry> = replica
        .models
        .iter()
        .filter(|m| matches_model_query(m, query))
        .cloned()
        .collect();
    let groups = group_models_by_provider(&filtered, &view.ui_config.model_effort, config_mode);
    let mut rows = Vec::new();
    for g in groups {
        for m in g.models {
            let pinned = is_model_pinned(replica, &m);
            rows.push(PickerRow::Model {
                model: m,
                section: g.provider.clone(),
                pinned,
            });
        }
    }
    rows
}

pub fn preview_effort_opt(
    view: &ClientViewState,
    model: &ModelEntry,
    preview_effort: EffortLevel,
) -> Option<EffortLevel> {
    resolve_preview_effort(&view.model_efforts, model, preview_effort)
}
