use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agy_protocol::session::{
    ChatMessage, ProviderKind, SessionId, SessionPhase, SessionSummaryLite,
};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{
    FolderCandidateDto, FolderSourceDto, expand_folder_query_path, format_display_path,
    normalize_lexical_path, parse_folder_input,
};

use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ClientViewState, DisplaySwitcherItem};
use crate::widgets::switcher_state::{
    SwitcherMode, parse_switcher_query, should_auto_reap_on_switch_away,
};

pub fn normalize_clean_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    normalize_lexical_path(path)
}

pub fn normalize_clean_path_for_mode(path: &Path, is_remote: bool) -> PathBuf {
    if is_remote {
        normalize_lexical_path(path)
    } else {
        normalize_clean_path(path)
    }
}

pub fn is_home_dir(path: &Path, home: Option<&Path>) -> bool {
    is_home_dir_for_mode(path, home, false)
}

pub fn is_home_dir_for_mode(path: &Path, home: Option<&Path>, is_remote: bool) -> bool {
    let Some(h) = home else {
        return false;
    };
    if path.as_os_str().is_empty() || h.as_os_str().is_empty() {
        return false;
    }
    normalize_clean_path_for_mode(path, is_remote)
        == normalize_clean_path_for_mode(h, is_remote)
}

pub fn is_blank_untitled(s: &SessionSummaryLite) -> bool {
    s.message_count == 0 && !s.touched && s.phase == SessionPhase::Idle
}

pub fn triage_bucket_rank(bucket: Option<TriageBucket>) -> u8 {
    match bucket {
        Some(TriageBucket::NeedsDecision) => 0,
        Some(TriageBucket::Running) => 1,
        Some(TriageBucket::Parked) => 2,
        Some(TriageBucket::Idle) | None => 3,
    }
}

pub fn shortcuts_visible(view: &ClientViewState, modal: &AppModal) -> bool {
    modal.is_leader() || view.leader_pinned
}

pub fn is_detail_open(view: &ClientViewState, key: &str, default_open: bool) -> bool {
    view.details_overrides.get(key).copied().unwrap_or(
        !view.details_force_collapsed && (view.details_expanded || default_open),
    )
}

pub fn active_summary<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> Option<&'a SessionSummaryLite> {
    let id = view.viewed_session_id.as_ref()?;
    replica
        .sessions
        .get(id)
        .filter(|s| s.lifecycle.is_active())
        .or_else(|| {
            replica
                .active_detail
                .as_ref()
                .map(|d| &d.summary)
                .filter(|s| &s.id == id)
        })
}

pub fn active_messages<'a>(replica: &'a ReplicaStore, view: &ClientViewState) -> &'a [ChatMessage] {
    replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id.as_ref())
        .map(|d| d.messages.as_slice())
        .unwrap_or(&[])
}

pub fn attributed_working_session<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
) -> Option<&'a SessionSummaryLite> {
    if let Some(active) = active_summary(replica, view)
        && active.phase == SessionPhase::Working
    {
        return Some(active);
    }
    replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active() && s.phase == SessionPhase::Working)
        .min_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), &s.id))
}

pub fn triage_ordered_active_ids(replica: &ReplicaStore, view: &ClientViewState) -> Vec<SessionId> {
    let mut active: Vec<&SessionSummaryLite> = replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active())
        .filter(|s| view.triage_bucket_filter.is_none_or(|b| s.bucket == Some(b)))
        .filter(|s| {
            view.cluster_filter
                .as_deref()
                .is_none_or(|c| s.triage.cluster.as_deref() == Some(c))
        })
        .collect();
    active.sort_by_key(|s| {
        (
            triage_bucket_rank(s.bucket),
            s.lifecycle.slot_number().unwrap_or(u16::MAX),
            &s.id,
        )
    });
    active.into_iter().map(|s| s.id.clone()).collect()
}

pub fn distinct_active_clusters(replica: &ReplicaStore) -> Vec<String> {
    let mut set = BTreeSet::new();
    for s in replica.sessions.values() {
        if s.lifecycle.is_active()
            && let Some(c) = s
                .triage
                .cluster
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
        {
            set.insert(c.to_string());
        }
    }
    set.into_iter().collect()
}

pub fn sidebar_sessions<'a>(
    replica: &'a ReplicaStore,
    view: &ClientViewState,
    now_ms: u64,
) -> Vec<&'a SessionSummaryLite> {
    let ordered = view.frozen_slots.row_order();
    if !ordered.is_empty() {
        let is_frozen = view.frozen_slots.is_frozen(now_ms);
        let mut out = Vec::with_capacity(ordered.len());
        for id in ordered {
            if let Some(s) = replica.sessions.get(id)
                && (s.lifecycle.is_active() || (is_frozen && view.frozen_slots.is_tombstoned(id)))
            {
                out.push(s);
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    triage_ordered_active_ids(replica, view)
        .into_iter()
        .filter_map(|id| replica.sessions.get(&id))
        .collect()
}

pub fn is_active_cwd_home(replica: &ReplicaStore, view: &ClientViewState) -> bool {
    let cwd = active_summary(replica, view)
        .map(|s| s.cwd.as_str())
        .unwrap_or(view.default_cwd.as_str());
    is_home_dir_for_mode(Path::new(cwd), view.home_dir.as_deref(), view.is_remote)
}

pub fn is_active_session_gw(replica: &ReplicaStore, view: &ClientViewState) -> bool {
    let Some(active) = active_summary(replica, view) else {
        return false;
    };
    active.provider == ProviderKind::GeminiWebTasks
        || active.model_id.starts_with("gemini-web/")
        || replica
            .models
            .iter()
            .find(|m| m.canonical_key() == active.model_id || m.id == active.model_id)
            .is_some_and(|m| m.provider_slug() == "gemini-web")
}

pub fn is_untouched_home_session(view: &ClientViewState, s: &SessionSummaryLite) -> bool {
    is_home_dir_for_mode(Path::new(&s.cwd), view.home_dir.as_deref(), view.is_remote)
        && s.message_count == 0
        && !s.touched
        && !view.home_guard_approved_sessions.contains(&s.id)
}

pub fn active_attachment_cwd(replica: &ReplicaStore, view: &ClientViewState) -> Option<PathBuf> {
    active_summary(replica, view)
        .map(|s| PathBuf::from(&s.cwd))
        .or_else(|| (!view.default_cwd.is_empty()).then(|| PathBuf::from(&view.default_cwd)))
}

pub fn triage_editor_candidates(
    replica: &ReplicaStore,
    session_id: &SessionId,
    current_waiting_on: &BTreeSet<SessionId>,
) -> Vec<(SessionId, String)> {
    replica
        .sessions
        .values()
        .filter(|s| {
            s.id != *session_id
                && (current_waiting_on.contains(&s.id)
                    || (s.lifecycle.is_active()
                        && !matches!(s.phase, SessionPhase::Failed | SessionPhase::Aborted)))
        })
        .map(|s| (s.id.clone(), s.title.clone()))
        .collect()
}

pub fn fallback_folder_candidates(
    current_cwd: &str,
    sessions: &BTreeMap<SessionId, SessionSummaryLite>,
    home: Option<&Path>,
) -> Vec<FolderCandidateDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_dir = |cwd: &str, source: FolderSourceDto| {
        let trimmed = cwd.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            return;
        }
        let name = Path::new(trimmed)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed)
            .to_string();
        out.push(FolderCandidateDto {
            cwd: trimmed.to_string(),
            display_path: format_display_path(trimmed, home),
            name,
            source,
            session_count: sessions
                .values()
                .filter(|s| s.lifecycle.is_active() && s.cwd == trimmed)
                .count(),
            last_modified_ms: sessions
                .values()
                .filter(|s| s.cwd == trimmed)
                .map(|s| s.updated_at_ms)
                .max()
                .unwrap_or(0),
            recent_titles: Vec::new(),
            markers: Vec::new(),
        });
    };
    if !current_cwd.is_empty() {
        push_dir(current_cwd, FolderSourceDto::Current);
    }
    for s in sessions.values() {
        if s.lifecycle.is_active() {
            push_dir(&s.cwd, FolderSourceDto::Session);
        }
    }
    out
}

pub fn filter_folder_candidates_local(
    candidates: &[FolderCandidateDto],
    raw_query: &str,
) -> Vec<FolderCandidateDto> {
    let parsed = parse_folder_input(raw_query);
    let q = parsed.path_query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return candidates.to_vec();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    candidates
        .iter()
        .filter(|c| {
            let hay = format!("{} {} {}", c.name, c.display_path, c.cwd).to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .cloned()
        .collect()
}

pub fn build_switcher_items(
    replica: &ReplicaStore,
    view: &ClientViewState,
) -> Vec<DisplaySwitcherItem> {
    let mode = parse_switcher_query(&view.switcher.query);
    match mode {
        SwitcherMode::FolderWorktree { path_query } => {
            let parsed = parse_folder_input(&path_query);
            let base_cwd = active_summary(replica, view)
                .map(|s| s.cwd.as_str())
                .unwrap_or(view.default_cwd.as_str());
            let candidates =
                fallback_folder_candidates(base_cwd, &replica.sessions, view.home_dir.as_deref());
            let filtered = filter_folder_candidates_local(&candidates, &path_query);
            let mut out: Vec<DisplaySwitcherItem> = filtered
                .into_iter()
                .map(|c| DisplaySwitcherItem::CreateWorktree {
                    cwd: c.cwd,
                    slug: parsed.worktree_slug.clone(),
                })
                .collect();
            if out.is_empty() {
                let cwd = expand_folder_query_path(
                    parsed.path_query.trim(),
                    base_cwd,
                    view.home_dir.as_deref(),
                )
                .display()
                .to_string();
                out.push(DisplaySwitcherItem::CreateWorktree {
                    cwd,
                    slug: parsed.worktree_slug,
                });
            }
            out
        }
        SwitcherMode::WebChats { query } => {
            let needle = query.trim().to_ascii_lowercase();
            replica
                .web_chats
                .iter()
                .filter(|w| needle.is_empty() || w.title.to_ascii_lowercase().contains(&needle))
                .cloned()
                .map(DisplaySwitcherItem::WebChat)
                .collect()
        }
        SwitcherMode::ActionCommand { cmd } => {
            let needle = cmd.trim().to_ascii_lowercase();
            let actions = [
                ("new", "New session in current folder"),
                ("folder", "Pick a project folder for a new session"),
                ("btw", "Toggle /btw side-chat dock"),
                ("model", "Open quota-aware Model Picker"),
                ("triage", "Open Triage DAG editor"),
                ("inbox", "Open persistent Toast Inbox"),
                ("keys", "Open keymap help overlay"),
                ("lock", "Toggle session model lock"),
                ("archive", "Soft-archive active session (8s Undo)"),
                ("quit", "Quit agy-tui client"),
            ];
            actions
                .into_iter()
                .filter(|(id, label)| {
                    needle.is_empty()
                        || id.contains(&needle)
                        || label.to_ascii_lowercase().contains(&needle)
                })
                .map(|(id, label)| DisplaySwitcherItem::ActionCmd { id, label })
                .collect()
        }
        SwitcherMode::Sessions { .. } | SwitcherMode::StatusFilter { .. } => {
            let (rows, hidden_empty) = view.switcher.visible_rows();
            let mut out: Vec<DisplaySwitcherItem> = rows
                .iter()
                .map(|r| {
                    let sid = SessionId::from(r.session_id.as_str());
                    DisplaySwitcherItem::Session {
                        row: r.clone(),
                        summary: replica.sessions.get(&sid).cloned().map(Box::new),
                    }
                })
                .collect();
            let has_inactive_empty = replica.sessions.values().any(|s| {
                s.lifecycle.is_active()
                    && view.viewed_session_id.as_ref() != Some(&s.id)
                    && should_auto_reap_on_switch_away(s)
            });
            if hidden_empty > 0 || (view.switcher.empty_expanded && has_inactive_empty) {
                out.push(DisplaySwitcherItem::HiddenEmptyToggle {
                    count: hidden_empty,
                    expanded: view.switcher.empty_expanded,
                });
            }
            out
        }
    }
}

pub fn switcher_section_label(
    replica: &ReplicaStore,
    view: &ClientViewState,
    s: &SessionSummaryLite,
) -> String {
    let is_active = view.viewed_session_id.as_ref() == Some(&s.id);
    if is_active || matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput) {
        return "Opened".to_string();
    }
    let active_cwd = active_summary(replica, view)
        .map(|a| normalize_clean_path_for_mode(Path::new(&a.cwd), view.is_remote))
        .unwrap_or_else(|| normalize_clean_path_for_mode(Path::new(&view.default_cwd), view.is_remote));
    if normalize_clean_path_for_mode(Path::new(&s.cwd), view.is_remote) == active_cwd {
        let name = Path::new(&s.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&s.repo_group);
        return name.to_string();
    }
    s.repo_group.clone()
}
