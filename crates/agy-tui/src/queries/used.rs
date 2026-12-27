use agy_protocol::session::CANONICAL_USED_CATEGORIES;

use crate::state::replica::ReplicaStore;
use crate::state::view::ClientViewState;

pub fn canonical_used_source_keys(cat: &'static str) -> &'static [&'static str] {
    match cat {
        "files" => &["files", "edits", "search"],
        "web" => &["web", "mcp"],
        "memory" => &["memory"],
        "learnings" => &["learnings"],
        "skills" => &["skills"],
        "shell" => &["shell"],
        "agents" => &["agents"],
        _ => &["files"],
    }
}

pub fn canonical_used_row_summary(
    replica: &ReplicaStore,
    view: &ClientViewState,
    idx: usize,
) -> (&'static str, u32, u32, Vec<String>) {
    let cat = CANONICAL_USED_CATEGORIES
        .get(idx)
        .copied()
        .unwrap_or("files");
    let Some(detail) = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
    else {
        return (cat, 0, 0, Vec::new());
    };
    let margin = &detail.full_margin;
    let mut count = 0u32;
    let mut agent_count = 0u32;
    let mut new_items = Vec::new();
    for key in canonical_used_source_keys(cat) {
        let det_cnt = margin.used_details.get(*key).map(|d| d.count).unwrap_or(0);
        let raw_cnt = margin.used_counts.get(*key).copied().unwrap_or(0);
        count = count.saturating_add(det_cnt.max(raw_cnt));
        if let Some(det) = margin.used_details.get(*key) {
            agent_count = agent_count.saturating_add(det.agent_count);
        }
        if let Some(items) = margin.used_new_items.get(*key) {
            for it in items {
                if !new_items.contains(it) {
                    new_items.push(it.clone());
                }
            }
        }
    }
    (cat, count, agent_count, new_items)
}

pub fn visible_used_indices(replica: &ReplicaStore, view: &ClientViewState) -> Vec<usize> {
    (0..CANONICAL_USED_CATEGORIES.len())
        .filter(|&idx| canonical_used_row_summary(replica, view, idx).1 > 0)
        .collect()
}

pub fn active_used_items(
    replica: &ReplicaStore,
    view: &ClientViewState,
    cat_idx: usize,
) -> Vec<(String, String)> {
    let Some(detail) = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
    else {
        return Vec::new();
    };
    let cat = CANONICAL_USED_CATEGORIES
        .get(cat_idx)
        .copied()
        .unwrap_or("files");
    let mut out = Vec::new();
    for key in canonical_used_source_keys(cat) {
        if let Some(ud) = detail.full_margin.used_details.get(*key) {
            for it in &ud.items {
                let path = it.paste_path.clone().unwrap_or_else(|| it.name.clone());
                let pair = (it.name.clone(), path);
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
        }
    }
    out
}

pub fn format_paste_path(raw: &str, cwd: &str) -> String {
    let trimmed_cwd = cwd.trim_end_matches('/');
    if !trimmed_cwd.is_empty()
        && let Some(rest) = raw.strip_prefix(trimmed_cwd)
        && let Some(rel) = rest.strip_prefix('/')
        && !rel.is_empty()
    {
        return rel.to_string();
    }
    raw.to_string()
}
