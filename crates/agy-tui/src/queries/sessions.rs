use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use agy_protocol::git::inspect_git_checkout;
pub(crate) use agy_protocol::git::split_dot_worktree;
use agy_protocol::session::{
    ChatMessage, ProviderKind, SessionId, SessionPhase, SessionSummaryLite,
};
use agy_protocol::triage::{BoardColumn, derive_board_column};
use agy_protocol::wire::{
    FolderCandidateDto, FolderSourceDto, expand_folder_query_path, format_display_path,
    normalize_lexical_path, parse_folder_input,
};

use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{BoardViewMode, ClientViewState, DisplaySwitcherItem};
use crate::widgets::details_parser::strip_ansi_and_controls;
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
    s.message_count == 0
        && !s.touched
        && s.phase == SessionPhase::Idle
        && s.quota_resume_at_ms.is_none()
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
    let id = view.viewed_session_id()?;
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
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| d.messages.as_slice())
        .unwrap_or(&[])
}

pub fn resolved_active_btw_tab_id(
    replica: &ReplicaStore,
    session_id: &SessionId,
) -> Option<String> {
    let det = replica
        .active_detail
        .as_ref()
        .filter(|d| &d.summary.id == session_id)?;
    det.active_btw_tab
        .as_deref()
        .filter(|id| det.btw_tabs.iter().any(|t| t.id == *id))
        .map(str::to_string)
        .or_else(|| det.btw_tabs.first().map(|t| t.id.clone()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDisplayInfo {
    pub project_path: Option<String>,
    pub worktree: Option<String>,
    pub is_home: bool,
    pub is_new_chat: bool,
}

fn sanitize_ws_text(raw: &str) -> Option<String> {
    let clean = strip_ansi_and_controls(raw).trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

fn resolve_cwd_primary_and_wt(cwd: &str, is_remote: bool) -> (String, Option<String>) {
    if cwd.is_empty() {
        return (String::new(), None);
    }
    let cwd_path = Path::new(cwd);
    if !is_remote
        && let Some(info) = inspect_git_checkout(cwd_path)
    {
        return if info.is_linked_worktree && info.primary_root != info.worktree_root {
            (
                info.primary_root.display().to_string(),
                info.worktree_name.or(info.branch),
            )
        } else {
            (cwd.to_string(), None)
        };
    }
    let (lex_root, lex_wt) = split_dot_worktree(cwd_path);
    if lex_wt.is_some() {
        (lex_root.display().to_string(), lex_wt)
    } else {
        (cwd.to_string(), None)
    }
}

fn finalize_workspace_display(
    cwd: &str,
    primary: &str,
    worktree: Option<String>,
    home: Option<&Path>,
    is_remote: bool,
    is_new_chat: bool,
) -> WorkspaceDisplayInfo {
    let effective_home = home.map(|h| normalize_clean_path_for_mode(h, is_remote));
    let project_path = if primary.is_empty() {
        None
    } else {
        let norm_primary = normalize_clean_path_for_mode(Path::new(primary), is_remote);
        let disp = format_display_path(&norm_primary.to_string_lossy(), effective_home.as_deref());
        sanitize_ws_text(&disp)
    };
    let worktree = worktree.as_deref().and_then(sanitize_ws_text);
    let is_home = !cwd.is_empty() && is_home_dir_for_mode(Path::new(cwd), home, is_remote);
    WorkspaceDisplayInfo {
        project_path,
        worktree,
        is_home,
        is_new_chat,
    }
}

pub fn resolve_workspace_display_for_session(
    s: &SessionSummaryLite,
    home: Option<&Path>,
    is_remote: bool,
) -> WorkspaceDisplayInfo {
    let cwd = s.cwd.trim();
    let has_git_wt = s.git.worktree_name.is_some()
        || s.git.is_auto_worktree
        || s.git.worktree_path.is_some()
        || s.git.primary_repo_path.is_some();
    let (primary, worktree) = if has_git_wt {
        let (lex_root, lex_wt) = split_dot_worktree(Path::new(cwd));
        let wt = s
            .git
            .worktree_name
            .clone()
            .or(lex_wt)
            .or_else(|| s.git.branch.clone().filter(|b| !b.trim().is_empty()))
            .or_else(|| {
                s.git
                    .worktree_path
                    .as_deref()
                    .and_then(|p| Path::new(p).file_name())
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            });
        let primary = s
            .git
            .primary_repo_path
            .clone()
            .unwrap_or_else(|| lex_root.display().to_string());
        (primary, wt)
    } else {
        resolve_cwd_primary_and_wt(cwd, is_remote)
    };
    finalize_workspace_display(
        cwd,
        &primary,
        worktree,
        home,
        is_remote,
        is_blank_untitled(s),
    )
}

pub fn resolve_active_workspace_display(
    replica: &ReplicaStore,
    view: &ClientViewState,
) -> WorkspaceDisplayInfo {
    let home = view.home_dir.as_deref();
    if let Some(s) = active_summary(replica, view) {
        return resolve_workspace_display_for_session(s, home, view.is_remote);
    }
    if let Some(draft) = view.draft() {
        let cwd = draft.cwd.trim();
        let (base_primary, detected_wt) = resolve_cwd_primary_and_wt(cwd, view.is_remote);
        let worktree = draft
            .auto_worktree_slug
            .clone()
            .or(detected_wt);
        return finalize_workspace_display(cwd, &base_primary, worktree, home, view.is_remote, true);
    }
    let cwd = view.default_cwd.trim();
    let (primary, wt) = resolve_cwd_primary_and_wt(cwd, view.is_remote);
    finalize_workspace_display(cwd, &primary, wt, home, view.is_remote, false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarFolderMeta {
    pub key: String,
    pub label: String,
    pub worktree: Option<String>,
}

fn split_dot_worktree_ref(path: &Path) -> Option<(&Path, &std::ffi::OsStr)> {
    let slug = path.file_name().filter(|s| !s.is_empty())?;
    let wt_dir = path.parent()?;
    if wt_dir.file_name() != Some(std::ffi::OsStr::new(".worktrees")) {
        return None;
    }
    let repo_root = wt_dir.parent()?;
    if repo_root.as_os_str().is_empty() || repo_root == Path::new("/") {
        return None;
    }
    Some((repo_root, slug))
}

fn sidebar_folder_identity(
    s: &SessionSummaryLite,
    view: &ClientViewState,
    cwd_cache: &mut HashMap<String, PathBuf>,
) -> (String, Option<PathBuf>, Option<String>) {
    let raw = s.cwd.trim();
    if !raw.is_empty() {
        let norm = cwd_cache
            .entry(raw.to_string())
            .or_insert_with(|| normalize_clean_path_for_mode(Path::new(raw), view.is_remote))
            .clone();
        let (repo_root, wt) = split_dot_worktree(&norm);
        let key = repo_root.to_string_lossy().into_owned();
        return (key, Some(repo_root), wt);
    }
    let rg = s.repo_group.trim();
    if !rg.is_empty() {
        return (format!("repo:{rg}"), None, None);
    }
    (String::new(), None, None)
}

pub fn resolve_sidebar_folders(
    sessions: &[&SessionSummaryLite],
    view: &ClientViewState,
) -> HashMap<SessionId, SidebarFolderMeta> {
    struct FolderBaseInfo {
        display_cwd: String,
        special: bool,
        segments: Vec<String>,
        base: String,
    }

    let effective_home: Option<PathBuf> = view
        .home_dir
        .as_deref()
        .map(|h| normalize_clean_path_for_mode(h, view.is_remote));
    let mut cwd_cache: HashMap<String, PathBuf> = HashMap::new();
    let mut per_session: Vec<(SessionId, String, Option<String>)> =
        Vec::with_capacity(sessions.len());
    let mut infos: HashMap<String, FolderBaseInfo> = HashMap::new();

    for s in sessions {
        let (key, repo_root, worktree) = sidebar_folder_identity(s, view, &mut cwd_cache);
        infos.entry(key.clone()).or_insert_with(|| {
            let (display_cwd, special) = if let Some(root) = repo_root {
                let disp = format_display_path(&root.to_string_lossy(), effective_home.as_deref());
                let sp = matches!(disp.as_str(), "~" | "/" | "(unknown folder)");
                (disp, sp)
            } else if let Some(rg) = key.strip_prefix("repo:") {
                (rg.to_string(), true)
            } else {
                ("(unknown folder)".to_string(), true)
            };
            let segments: Vec<String> = if special {
                Vec::new()
            } else {
                display_cwd
                    .split('/')
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            let base = if special {
                display_cwd.clone()
            } else {
                segments
                    .last()
                    .cloned()
                    .unwrap_or_else(|| display_cwd.clone())
            };
            FolderBaseInfo {
                display_cwd,
                special,
                segments,
                base,
            }
        });
        per_session.push((s.id.clone(), key, worktree));
    }

    let mut keys_by_base: HashMap<String, usize> = HashMap::new();
    for info in infos.values() {
        *keys_by_base.entry(info.base.clone()).or_insert(0) += 1;
    }

    let mut two_seg_by_key: HashMap<String, String> = HashMap::with_capacity(infos.len());
    let mut keys_by_two_seg: HashMap<String, usize> = HashMap::new();
    for (key, info) in &infos {
        let two_seg = if !info.special && keys_by_base.get(&info.base).copied().unwrap_or(0) > 1 {
            if info.segments.len() >= 2 {
                format!(
                    "{}/{}",
                    info.segments[info.segments.len() - 2],
                    info.segments[info.segments.len() - 1]
                )
            } else {
                info.display_cwd.clone()
            }
        } else {
            info.base.clone()
        };
        *keys_by_two_seg.entry(two_seg.clone()).or_insert(0) += 1;
        two_seg_by_key.insert(key.clone(), two_seg);
    }

    let mut label_by_key: HashMap<String, String> = HashMap::with_capacity(infos.len());
    for (key, info) in &infos {
        let two_seg = two_seg_by_key
            .remove(key)
            .unwrap_or_else(|| info.base.clone());
        let label = if !info.special && keys_by_two_seg.get(&two_seg).copied().unwrap_or(0) > 1 {
            info.display_cwd.clone()
        } else {
            two_seg
        };
        label_by_key.insert(key.clone(), label);
    }

    let mut out = HashMap::with_capacity(per_session.len());
    for (sid, key, worktree) in per_session {
        let label = label_by_key
            .get(&key)
            .cloned()
            .unwrap_or_else(|| "(unknown folder)".to_string());
        out.insert(
            sid,
            SidebarFolderMeta {
                key,
                label,
                worktree,
            },
        );
    }
    out
}

pub fn triage_ordered_active_ids(replica: &ReplicaStore, view: &ClientViewState) -> Vec<SessionId> {
    let mut cwd_cache: HashMap<String, PathBuf> = HashMap::new();
    let mut groups: HashMap<String, Vec<&SessionSummaryLite>> = HashMap::new();
    for s in replica
        .sessions
        .values()
        .filter(|s| s.lifecycle.is_active())
        .filter(|s| view.triage_bucket_filter.is_none_or(|b| s.bucket == Some(b)))
        .filter(|s| {
            view.cluster_filter
                .as_deref()
                .is_none_or(|c| s.triage.cluster.as_deref() == Some(c))
        })
    {
        let (key, _, _) = sidebar_folder_identity(s, view, &mut cwd_cache);
        groups.entry(key).or_default().push(s);
    }

    let mut grouped: Vec<(u16, String, Vec<&SessionSummaryLite>)> =
        Vec::with_capacity(groups.len());
    for (key, mut items) in groups {
        items.sort_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), &s.id));
        let min_slot = items
            .first()
            .and_then(|s| s.lifecycle.slot_number())
            .unwrap_or(u16::MAX);
        grouped.push((min_slot, key, items));
    }
    grouped.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    grouped
        .into_iter()
        .flat_map(|(_, _, items)| items.into_iter().map(|s| s.id.clone()))
        .collect()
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

pub fn active_cwd<'a>(replica: &'a ReplicaStore, view: &'a ClientViewState) -> &'a str {
    if let Some(s) = active_summary(replica, view) {
        return s.cwd.as_str();
    }
    if let Some(d) = view.draft() {
        return d.cwd.as_str();
    }
    view.default_cwd.as_str()
}

pub fn is_active_cwd_home(replica: &ReplicaStore, view: &ClientViewState) -> bool {
    let cwd = active_cwd(replica, view);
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
    let cwd = active_cwd(replica, view);
    (!cwd.is_empty()).then(|| PathBuf::from(cwd))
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
            let base_cwd = active_cwd(replica, view);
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
            let mut filtered: Vec<_> = replica
                .web_chats
                .iter()
                .filter(|w| {
                    needle.is_empty()
                        || w.title.to_ascii_lowercase().contains(&needle)
                        || w.id.to_ascii_lowercase().contains(&needle)
                        || w.account
                            .is_some_and(|a| format!("/u/{a}").contains(&needle))
                })
                .cloned()
                .collect();
            filtered.sort_by(|a, b| {
                b.is_pinned
                    .cmp(&a.is_pinned)
                    .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                    .then_with(|| a.id.cmp(&b.id))
            });
            filtered
                .into_iter()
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
                ("close", "Close active session (8s Undo)"),
                ("trash", "Browse deleted sessions in trash (7d)"),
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
                    && view.viewed_session_id() != Some(&s.id)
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
    if s.lifecycle.is_active() {
        return "Opened".to_string();
    }
    let active_cwd = normalize_clean_path_for_mode(Path::new(active_cwd(replica, view)), view.is_remote);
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

pub const BOARD_MAIN_COLUMNS: [BoardColumn; 5] = [
    BoardColumn::NeedsDecision,
    BoardColumn::Running,
    BoardColumn::Waiting,
    BoardColumn::Later,
    BoardColumn::Done,
];

pub fn board_column_index(col: BoardColumn) -> Option<usize> {
    match col {
        BoardColumn::NeedsDecision => Some(0),
        BoardColumn::Running => Some(1),
        BoardColumn::Waiting => Some(2),
        BoardColumn::Later => Some(3),
        BoardColumn::Done => Some(4),
        BoardColumn::Parked => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardConnector {
    Horizontal {
        from_col: usize,
        to_col: usize,
        subrow: usize,
    },
    BranchDown {
        from_subrow: usize,
        to_subrow: usize,
        to_col: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardSubrow {
    pub cells: [Option<SessionId>; 5],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardLTreeNode {
    pub session_id: SessionId,
    pub col: BoardColumn,
    pub depth: usize,
    pub is_last_sibling: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardRepoSection {
    pub repo_key: String,
    pub folded: bool,
    pub min_slot: u16,
    pub has_heavy_next: bool,
    pub subrows: Vec<BoardSubrow>,
    pub connectors: Vec<BoardConnector>,
    pub parked_cards: Vec<SessionId>,
    pub ltree_nodes: Vec<BoardLTreeNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardHierarchy {
    pub repos: Vec<BoardRepoSection>,
    pub counts: [usize; 5],
    pub parked_count: usize,
    pub effective_show_parked: bool,
    pub ltree_order: Vec<SessionId>,
    pub visible_ids: Vec<SessionId>,
    pub filter_query: String,
    pub transitive_dependents: HashMap<SessionId, usize>,
}

pub fn board_folder_and_worktree(s: &SessionSummaryLite) -> (String, Option<String>) {
    let raw = s.cwd.trim();
    let rg = s.repo_group.trim();
    if !raw.is_empty() {
        let is_clean = !raw.starts_with("./")
            && !raw.starts_with("../")
            && !raw.contains("/./")
            && !raw.contains("/../")
            && !raw.ends_with("/.")
            && !raw.ends_with("/..")
            && !raw.ends_with('/')
            && !raw.contains("//")
            && !raw.contains('\\');
        let norm: std::borrow::Cow<'_, Path> = if is_clean {
            std::borrow::Cow::Borrowed(Path::new(raw))
        } else {
            std::borrow::Cow::Owned(normalize_lexical_path(Path::new(raw)))
        };
        if let Some((repo_root, slug)) = split_dot_worktree_ref(&norm) {
            let folder = repo_root
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if !rg.is_empty() {
                        rg.to_string()
                    } else {
                        repo_root.to_string_lossy().into_owned()
                    }
                });
            return (folder, Some(slug.to_string_lossy().into_owned()));
        }
        if let Some(primary) = s
            .git
            .primary_repo_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let primary_norm = normalize_lexical_path(Path::new(primary));
            if primary_norm != *norm
                && let Some(folder) = primary_norm
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
            {
                let wt = s
                    .git
                    .worktree_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        norm.file_name()
                            .and_then(|n| n.to_str())
                            .filter(|n| !n.is_empty())
                            .map(str::to_string)
                    });
                return (folder.to_string(), wt);
            }
        }
        let cwd_base = norm
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty());
        if !rg.is_empty() {
            if cwd_base.is_some_and(|b| b != rg) {
                return (rg.to_string(), cwd_base.map(str::to_string));
            }
            return (rg.to_string(), None);
        }
        if let Some(base) = cwd_base {
            return (base.to_string(), None);
        }
        return (raw.to_string(), None);
    }
    if !rg.is_empty() {
        return (rg.to_string(), None);
    }
    (String::new(), None)
}

pub fn board_repo_key(s: &SessionSummaryLite) -> String {
    board_folder_and_worktree(s).0
}

pub fn board_worktree_tag(s: &SessionSummaryLite) -> Option<String> {
    board_folder_and_worktree(s).1
}

fn board_worktree_slug(s: &SessionSummaryLite) -> &str {
    Path::new(&s.cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
}

fn board_matches_filter(s: &SessionSummaryLite, query_lower: &str, repo_key: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let tokens: Vec<&str> = query_lower.split_whitespace().collect();
    let wt_slug = board_worktree_slug(s);
    let goal = s.margin_preview.goal.as_deref().unwrap_or("");
    let busy = s.busy_step.as_deref().unwrap_or("");
    let outcome = s.margin_preview.outcome_label.as_deref().unwrap_or("");
    let quota_tag = if s.quota_resume_at_ms.is_some() {
        "quota wait"
    } else {
        ""
    };
    let hay = format!(
        "{} {} {} {} {} {} {}",
        repo_key, wt_slug, s.title, goal, busy, outcome, quota_tag
    )
    .to_ascii_lowercase();
    tokens.iter().all(|tok| hay.contains(tok))
}

fn effective_slot_number(
    s: &SessionSummaryLite,
    frozen_rev_map: &HashMap<&SessionId, u16>,
    is_frozen: bool,
) -> u16 {
    if is_frozen && let Some(&slot) = frozen_rev_map.get(&s.id) {
        return slot;
    }
    s.lifecycle.slot_number().unwrap_or(u16::MAX)
}

fn compute_transitive_dependents(
    active_by_id: &HashMap<SessionId, &SessionSummaryLite>,
) -> HashMap<SessionId, usize> {
    let mut rev_edges: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
    for (waiter_id, s) in active_by_id {
        for blocker_id in &s.triage.waiting_on {
            if active_by_id.contains_key(blocker_id) && blocker_id != waiter_id {
                rev_edges
                    .entry(blocker_id.clone())
                    .or_default()
                    .push(waiter_id.clone());
            }
        }
    }
    let mut counts = HashMap::with_capacity(active_by_id.len());
    for root in active_by_id.keys() {
        if !rev_edges.contains_key(root) {
            counts.insert(root.clone(), 0);
            continue;
        }
        let mut visited: HashSet<&SessionId> = HashSet::new();
        visited.insert(root);
        let mut queue = VecDeque::new();
        queue.push_back(root);
        while let Some(cur) = queue.pop_front() {
            if let Some(children) = rev_edges.get(cur) {
                for ch in children {
                    if visited.insert(ch) {
                        queue.push_back(ch);
                    }
                }
            }
        }
        counts.insert(root.clone(), visited.len().saturating_sub(1));
    }
    counts
}

pub fn build_board_hierarchy(
    replica: &ReplicaStore,
    view: &ClientViewState,
    now_ms: u64,
) -> BoardHierarchy {
    let filter_query = view.board_filter_editor.text.trim().to_string();
    let filter_lower = filter_query.to_ascii_lowercase();
    let is_frozen = view.frozen_slots.is_frozen(now_ms);
    let frozen_rev_map: HashMap<&SessionId, u16> = if is_frozen {
        view.frozen_slots
            .slot_map()
            .iter()
            .map(|(slot, id)| (id, *slot))
            .collect()
    } else {
        HashMap::new()
    };

    let mut active_by_id: HashMap<SessionId, &SessionSummaryLite> = HashMap::new();
    let mut col_by_id: HashMap<SessionId, BoardColumn> = HashMap::new();
    let mut repo_by_id: HashMap<SessionId, String> = HashMap::new();
    for s in replica.sessions.values() {
        if let Some(col) = derive_board_column(s) {
            let rk = board_repo_key(s);
            active_by_id.insert(s.id.clone(), s);
            col_by_id.insert(s.id.clone(), col);
            repo_by_id.insert(s.id.clone(), rk);
        }
    }

    let transitive_dependents = compute_transitive_dependents(&active_by_id);

    let mut counts = [0usize; 5];
    let mut parked_count = 0usize;
    let mut by_repo: BTreeMap<String, Vec<(&SessionSummaryLite, BoardColumn)>> = BTreeMap::new();

    for (id, s) in &active_by_id {
        let col = col_by_id[id];
        let rk = &repo_by_id[id];
        if !board_matches_filter(s, &filter_lower, rk) {
            continue;
        }
        if let Some(idx) = board_column_index(col) {
            counts[idx] += 1;
        } else {
            parked_count += 1;
        }
        by_repo.entry(rk.clone()).or_default().push((s, col));
    }

    let effective_show_parked = view.board_show_parked;

    let sort_key = |s: &SessionSummaryLite| {
        let deps = transitive_dependents.get(&s.id).copied().unwrap_or(0);
        let slot = effective_slot_number(s, &frozen_rev_map, is_frozen);
        (!s.triage.heavy_next, Reverse(deps), slot, s.id.clone())
    };

    type RepoEntry<'a> = (String, Vec<(&'a SessionSummaryLite, BoardColumn)>, bool, u16);
    let mut repo_entries: Vec<RepoEntry<'_>> = Vec::with_capacity(by_repo.len());
    for (rk, mut items) in by_repo {
        items.sort_by_key(|(s, _)| sort_key(s));
        let has_heavy_next = items.iter().any(|(s, _)| s.triage.heavy_next);
        let min_slot = items
            .iter()
            .map(|(s, _)| effective_slot_number(s, &frozen_rev_map, is_frozen))
            .min()
            .unwrap_or(u16::MAX);
        repo_entries.push((rk, items, has_heavy_next, min_slot));
    }
    repo_entries.sort_by(|a, b| (!a.2, a.3, &a.0).cmp(&(!b.2, b.3, &b.0)));

    let mut repos = Vec::with_capacity(repo_entries.len());
    let mut ltree_order = Vec::new();
    let mut visible_ids = Vec::new();

    for (repo_key, items, has_heavy_next, min_slot) in repo_entries {
        let folded = view.board_folded_repos.contains(&repo_key);
        let in_repo_col: HashMap<SessionId, BoardColumn> =
            items.iter().map(|(s, c)| (s.id.clone(), *c)).collect();
        let in_repo_summary: HashMap<SessionId, &SessionSummaryLite> =
            items.iter().map(|(s, _)| (s.id.clone(), *s)).collect();

        let mut parked_cards = Vec::new();
        let mut children_by_blocker: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
        let mut primary_blocker: HashMap<SessionId, SessionId> = HashMap::new();

        for (s, col) in &items {
            if *col == BoardColumn::Parked {
                parked_cards.push(s.id.clone());
                continue;
            }
            if *col == BoardColumn::Waiting {
                let mut candidates: Vec<&SessionSummaryLite> = s
                    .triage
                    .waiting_on
                    .iter()
                    .filter(|bid| *bid != &s.id)
                    .filter_map(|bid| {
                        let bcol = in_repo_col.get(bid)?;
                        if matches!(
                            bcol,
                            BoardColumn::NeedsDecision | BoardColumn::Running | BoardColumn::Waiting
                        ) {
                            in_repo_summary.get(bid).copied()
                        } else {
                            None
                        }
                    })
                    .collect();
                candidates.sort_by_key(|bs| {
                    let rank = match in_repo_col.get(&bs.id) {
                        Some(BoardColumn::NeedsDecision) => 0u8,
                        Some(BoardColumn::Running) => 1u8,
                        _ => 2u8,
                    };
                    (rank, sort_key(bs))
                });
                if let Some(best) = candidates.first() {
                    primary_blocker.insert(s.id.clone(), best.id.clone());
                    children_by_blocker
                        .entry(best.id.clone())
                        .or_default()
                        .push(s.id.clone());
                }
            }
        }
        for kids in children_by_blocker.values_mut() {
            kids.sort_by_key(|kid| {
                in_repo_summary
                    .get(kid)
                    .map(|s| sort_key(s))
                    .unwrap_or((true, Reverse(0), u16::MAX, kid.clone()))
            });
        }

        // Cycle-safe guard: any Waiting node whose blocker chain loops back to itself is treated as a root.
        let is_paired_root = |id: &SessionId| -> bool {
            let Some(mut cur) = primary_blocker.get(id) else {
                return true;
            };
            let mut seen = HashSet::new();
            seen.insert(id);
            while seen.insert(cur) {
                let Some(next) = primary_blocker.get(cur) else {
                    return false;
                };
                cur = next;
            }
            true
        };

        let mut subrows: Vec<BoardSubrow> = Vec::new();
        let mut connectors: Vec<BoardConnector> = Vec::new();
        let mut ltree_nodes: Vec<BoardLTreeNode> = Vec::new();
        let mut placed: HashSet<SessionId> = HashSet::new();
        let mut blocked_lanes: HashSet<(usize, usize)> = HashSet::new();

        // First place blocker roots that have paired Waiting children, aligning primary waiter on the same subrow.
        for (s, col) in &items {
            if *col == BoardColumn::Parked || !is_paired_root(&s.id) || placed.contains(&s.id) {
                continue;
            }
            let has_kids = children_by_blocker.contains_key(&s.id);
            if !has_kids {
                continue;
            }
            let Some(root_col_idx) = board_column_index(*col) else {
                continue;
            };
            let root_row = subrows.len();
            let mut row = BoardSubrow::default();
            row.cells[root_col_idx] = Some(s.id.clone());
            subrows.push(row);
            placed.insert(s.id.clone());

            struct WaiterCtx<'a> {
                children_by_blocker: &'a HashMap<SessionId, Vec<SessionId>>,
                in_repo_col: &'a HashMap<SessionId, BoardColumn>,
                subrows: &'a mut Vec<BoardSubrow>,
                connectors: &'a mut Vec<BoardConnector>,
                placed: &'a mut HashSet<SessionId>,
                blocked_lanes: &'a mut HashSet<(usize, usize)>,
            }

            fn place_waiter_chain(
                parent_id: &SessionId,
                parent_row: usize,
                parent_col_idx: usize,
                ctx: &mut WaiterCtx<'_>,
            ) {
                let Some(kids) = ctx.children_by_blocker.get(parent_id) else {
                    return;
                };
                for (i, kid) in kids.iter().enumerate() {
                    if !ctx.placed.insert(kid.clone()) {
                        continue;
                    }
                    let kid_col_idx = ctx
                        .in_repo_col
                        .get(kid)
                        .and_then(|c| board_column_index(*c))
                        .unwrap_or(2);
                    if i == 0 && ctx.subrows[parent_row].cells[kid_col_idx].is_none() {
                        ctx.subrows[parent_row].cells[kid_col_idx] = Some(kid.clone());
                        if parent_col_idx < kid_col_idx {
                            ctx.connectors.push(BoardConnector::Horizontal {
                                from_col: parent_col_idx,
                                to_col: kid_col_idx,
                                subrow: parent_row,
                            });
                            for mid_col in (parent_col_idx + 1)..kid_col_idx {
                                ctx.blocked_lanes.insert((parent_row, mid_col));
                            }
                        } else {
                            ctx.connectors.push(BoardConnector::BranchDown {
                                from_subrow: parent_row,
                                to_subrow: parent_row,
                                to_col: kid_col_idx,
                            });
                        }
                        place_waiter_chain(kid, parent_row, kid_col_idx, ctx);
                    } else {
                        let new_row = ctx.subrows.len();
                        let mut br = BoardSubrow::default();
                        br.cells[kid_col_idx] = Some(kid.clone());
                        ctx.subrows.push(br);
                        ctx.connectors.push(BoardConnector::BranchDown {
                            from_subrow: parent_row,
                            to_subrow: new_row,
                            to_col: kid_col_idx,
                        });
                        place_waiter_chain(kid, new_row, kid_col_idx, ctx);
                    }
                }
            }

            let mut wctx = WaiterCtx {
                children_by_blocker: &children_by_blocker,
                in_repo_col: &in_repo_col,
                subrows: &mut subrows,
                connectors: &mut connectors,
                placed: &mut placed,
                blocked_lanes: &mut blocked_lanes,
            };
            place_waiter_chain(&s.id, root_row, root_col_idx, &mut wctx);
        }

        // Pack remaining independent cards per column into free non-connector subrow cells.
        for (s, col) in &items {
            if *col == BoardColumn::Parked || placed.contains(&s.id) {
                continue;
            }
            let Some(col_idx) = board_column_index(*col) else {
                continue;
            };
            placed.insert(s.id.clone());
            if let Some(existing) = subrows
                .iter_mut()
                .enumerate()
                .find(|(ri, r)| r.cells[col_idx].is_none() && !blocked_lanes.contains(&(*ri, col_idx)))
                .map(|(_, r)| r)
            {
                existing.cells[col_idx] = Some(s.id.clone());
            } else {
                let mut new_row = BoardSubrow::default();
                new_row.cells[col_idx] = Some(s.id.clone());
                subrows.push(new_row);
            }
        }

        if effective_show_parked {
            if parked_cards.is_empty() {
                continue;
            }
            for (i, pid) in parked_cards.iter().enumerate() {
                ltree_nodes.push(BoardLTreeNode {
                    session_id: pid.clone(),
                    col: BoardColumn::Parked,
                    depth: 0,
                    is_last_sibling: i + 1 == parked_cards.len(),
                });
            }
            if !folded {
                for pid in &parked_cards {
                    ltree_order.push(pid.clone());
                    visible_ids.push(pid.clone());
                }
            }
        } else {
            if subrows.is_empty() {
                continue;
            }
            // Build L-Tree DFS order for active non-parked items in this repo.
            let mut ltree_seen = HashSet::new();
            let root_ids: Vec<(SessionId, BoardColumn)> = items
                .iter()
                .filter(|(s, col)| *col != BoardColumn::Parked && is_paired_root(&s.id))
                .map(|(s, col)| (s.id.clone(), *col))
                .collect();
            struct LTreeCtx<'a> {
                children_by_blocker: &'a HashMap<SessionId, Vec<SessionId>>,
                in_repo_col: &'a HashMap<SessionId, BoardColumn>,
                seen: &'a mut HashSet<SessionId>,
                out: &'a mut Vec<BoardLTreeNode>,
            }
            fn push_ltree(
                id: &SessionId,
                col: BoardColumn,
                depth: usize,
                is_last_sibling: bool,
                ctx: &mut LTreeCtx<'_>,
            ) {
                if !ctx.seen.insert(id.clone()) {
                    return;
                }
                ctx.out.push(BoardLTreeNode {
                    session_id: id.clone(),
                    col,
                    depth,
                    is_last_sibling,
                });
                if let Some(kids) = ctx.children_by_blocker.get(id) {
                    for (i, kid) in kids.iter().enumerate() {
                        let kcol = ctx.in_repo_col.get(kid).copied().unwrap_or(BoardColumn::Waiting);
                        push_ltree(kid, kcol, depth + 1, i + 1 == kids.len(), ctx);
                    }
                }
            }
            let mut lctx = LTreeCtx {
                children_by_blocker: &children_by_blocker,
                in_repo_col: &in_repo_col,
                seen: &mut ltree_seen,
                out: &mut ltree_nodes,
            };
            for (i, (rid, rcol)) in root_ids.iter().enumerate() {
                push_ltree(rid, *rcol, 0, i + 1 == root_ids.len(), &mut lctx);
            }

            if !folded {
                for node in &ltree_nodes {
                    ltree_order.push(node.session_id.clone());
                }
                for row in &subrows {
                    for cid in row.cells.iter().flatten() {
                        visible_ids.push(cid.clone());
                    }
                }
            }
        }

        repos.push(BoardRepoSection {
            repo_key,
            folded,
            min_slot,
            has_heavy_next,
            subrows,
            connectors,
            parked_cards,
            ltree_nodes,
        });
    }

    BoardHierarchy {
        repos,
        counts,
        parked_count,
        effective_show_parked,
        ltree_order,
        visible_ids,
        filter_query,
        transitive_dependents,
    }
}

pub fn board_selection_order(
    replica: &ReplicaStore,
    hier: &BoardHierarchy,
    is_ltree: bool,
    cursor_id: Option<&SessionId>,
) -> Vec<SessionId> {
    if hier.effective_show_parked {
        let mut ids = Vec::new();
        for repo in &hier.repos {
            if !repo.folded {
                ids.extend(repo.parked_cards.iter().cloned());
            }
        }
        return ids;
    }
    if is_ltree {
        return hier.ltree_order.clone();
    }
    let Some(cur_col) = cursor_id
        .and_then(|cid| replica.sessions.get(cid))
        .and_then(derive_board_column)
    else {
        return hier.visible_ids.clone();
    };
    let mut ids = Vec::new();
    for repo in &hier.repos {
        if repo.folded {
            continue;
        }
        if let Some(col_idx) = board_column_index(cur_col) {
            for r in &repo.subrows {
                if let Some(ref id) = r.cells[col_idx] {
                    ids.push(id.clone());
                }
            }
        }
    }
    ids
}

pub fn initial_board_focus_id(
    replica: &ReplicaStore,
    view: &ClientViewState,
    hier: &BoardHierarchy,
) -> Option<SessionId> {
    if hier.effective_show_parked {
        return hier
            .repos
            .iter()
            .filter(|r| !r.folded)
            .find_map(|r| r.parked_cards.first().cloned())
            .or_else(|| hier.visible_ids.first().cloned());
    }
    let is_ltree = view.board_view_mode == BoardViewMode::LTree;
    let first_in_col = |target: BoardColumn, require_heavy: bool| -> Option<SessionId> {
        let matches = |id: &SessionId| {
            replica.sessions.get(id).is_some_and(|s| {
                derive_board_column(s) == Some(target) && (!require_heavy || s.triage.heavy_next)
            })
        };
        if is_ltree {
            return hier.ltree_order.iter().find(|id| matches(id)).cloned();
        }
        let col_idx = board_column_index(target)?;
        for repo in &hier.repos {
            if repo.folded {
                continue;
            }
            for sr in &repo.subrows {
                if let Some(ref id) = sr.cells[col_idx]
                    && matches(id)
                {
                    return Some(id.clone());
                }
            }
        }
        None
    };

    first_in_col(BoardColumn::NeedsDecision, true)
        .or_else(|| first_in_col(BoardColumn::Later, true))
        .or_else(|| first_in_col(BoardColumn::NeedsDecision, false))
        .or_else(|| {
            view.viewed_session_id()
                .filter(|id| hier.visible_ids.contains(id))
                .cloned()
        })
        .or_else(|| {
            if is_ltree {
                hier.ltree_order.first().cloned()
            } else {
                BOARD_MAIN_COLUMNS
                    .iter()
                    .find_map(|&col| first_in_col(col, false))
                    .or_else(|| hier.visible_ids.first().cloned())
            }
        })
}
