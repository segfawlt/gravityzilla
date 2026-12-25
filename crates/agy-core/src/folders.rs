use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::types::{SessionPhase, SessionSummary};

pub const DEFAULT_PROJECT_ROOT_NAMES: &[&str] = &[
    "Projects",
    "projects",
    "code",
    "src",
    "work",
    "dev",
    "repos",
    "git",
    "github",
    "workspace",
];

pub const PROJECT_MARKERS: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    ".git",
    "package.json",
    "pyproject.toml",
    "Cargo.toml",
    "go.mod",
];

const MAX_PATH_EXPAND_ENTRIES: usize = 50;
const MAX_RECENT_TITLES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderSource {
    Current,
    Session,
    ProjectRoot,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderCandidate {
    pub cwd: String,
    pub display_path: String,
    pub name: String,
    pub source: FolderSource,
    pub session_count: usize,
    pub last_modified_ms: u64,
    pub recent_titles: Vec<String>,
    pub markers: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFolderInput {
    pub path_query: String,
    pub worktree_slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchCwdAction {
    KeepBootstrap,
    ActivateExisting(String),
    CreateIn {
        cwd: String,
        archive_idle_home_id: Option<String>,
    },
}

fn is_valid_worktree_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.chars().any(|c| c.is_whitespace() || c.is_control())
        && !slug.contains('/')
        && !slug.contains('\\')
        && !slug.contains("..")
}

pub fn parse_folder_input(raw: &str) -> ParsedFolderInput {
    let trimmed_end = raw.trim_end();
    if let Some((before_last, last_tok)) = trimmed_end.rsplit_once(char::is_whitespace) {
        if let Some(slug) = last_tok.strip_prefix('@')
            && is_valid_worktree_slug(slug)
        {
            return ParsedFolderInput {
                path_query: before_last.trim().to_string(),
                worktree_slug: Some(slug.to_string()),
            };
        }

        let before_trimmed = before_last.trim_end();
        if is_valid_worktree_slug(last_tok)
            && let Some((path_part, flag)) = before_trimmed.rsplit_once(char::is_whitespace)
            && flag == "-w"
        {
            return ParsedFolderInput {
                path_query: path_part.trim().to_string(),
                worktree_slug: Some(last_tok.to_string()),
            };
        }
    }

    ParsedFolderInput {
        path_query: raw.trim().to_string(),
        worktree_slug: None,
    }
}

pub fn normalize_clean_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }

    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp),
            },
            other => out.push(other),
        }
    }

    if out.as_os_str().is_empty() && !path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn is_home_dir(path: &Path, home: Option<&Path>) -> bool {
    let Some(h) = home else {
        return false;
    };
    if path.as_os_str().is_empty() || h.as_os_str().is_empty() {
        return false;
    }
    normalize_clean_path(path) == normalize_clean_path(h)
}

pub fn format_display_path(cwd: &str, home: Option<&Path>) -> String {
    let Some(h) = home else {
        return cwd.to_string();
    };
    if cwd.is_empty() || h.as_os_str().is_empty() {
        return cwd.to_string();
    }

    let p = Path::new(cwd);
    if let Ok(rel) = p.strip_prefix(h) {
        return if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        };
    }

    let norm_p = normalize_clean_path(p);
    let norm_h = normalize_clean_path(h);
    if let Ok(rel) = norm_p.strip_prefix(&norm_h) {
        return if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        };
    }

    cwd.to_string()
}

pub fn expand_folder_query_path(path_query: &str, current_cwd: &str, home: Option<&Path>) -> PathBuf {
    if path_query == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(current_cwd));
    }
    if let Some(rest) = path_query.strip_prefix("~/") {
        return match home {
            Some(h) => h.join(rest),
            None => Path::new(current_cwd).join(path_query),
        };
    }
    let p = Path::new(path_query);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(current_cwd).join(path_query)
    }
}

pub fn detect_project_markers(dir: &Path) -> Vec<&'static str> {
    PROJECT_MARKERS
        .iter()
        .copied()
        .filter(|marker| dir.join(marker).exists())
        .collect()
}

struct SessionStats {
    session_count: usize,
    last_modified_ms: u64,
    titles: Vec<(u64, String)>,
}

impl SessionStats {
    fn recent_titles(&self) -> Vec<String> {
        let mut sorted = self.titles.clone();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (_, title) in sorted {
            if seen.insert(title.clone()) {
                out.push(title);
                if out.len() >= MAX_RECENT_TITLES {
                    break;
                }
            }
        }
        out
    }
}

fn dir_name_or_display(path: &Path, display_path: &str) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| display_path.to_string())
}

fn make_candidate(
    norm_path: &Path,
    source: FolderSource,
    home: Option<&Path>,
    stats_map: &HashMap<PathBuf, SessionStats>,
) -> FolderCandidate {
    let cwd = norm_path.display().to_string();
    let display_path = format_display_path(&cwd, home);
    let name = dir_name_or_display(norm_path, &display_path);
    let (session_count, last_modified_ms, recent_titles) = match stats_map.get(norm_path) {
        Some(st) => (st.session_count, st.last_modified_ms, st.recent_titles()),
        None => (0, 0, Vec::new()),
    };
    let markers = detect_project_markers(norm_path);
    FolderCandidate {
        cwd,
        display_path,
        name,
        source,
        session_count,
        last_modified_ms,
        recent_titles,
        markers,
    }
}

fn sort_candidates(candidates: &mut [FolderCandidate]) {
    candidates.sort_by(|a, b| {
        let a_current = a.source == FolderSource::Current;
        let b_current = b.source == FolderSource::Current;
        b_current
            .cmp(&a_current)
            .then_with(|| (b.session_count > 0).cmp(&(a.session_count > 0)))
            .then_with(|| {
                if a.session_count > 0 && b.session_count > 0 {
                    b.last_modified_ms.cmp(&a.last_modified_ms)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.display_path.cmp(&b.display_path))
    });
}

fn push_root_subdirs(
    root: &Path,
    home: Option<&Path>,
    seen: &mut HashSet<PathBuf>,
    stats_map: &HashMap<PathBuf, SessionStats>,
    out: &mut Vec<FolderCandidate>,
) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut added = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        if file_name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if !fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false) {
            continue;
        }
        if is_home_dir(&path, home) {
            continue;
        }
        let norm = normalize_clean_path(&path);
        if seen.insert(norm.clone()) {
            out.push(make_candidate(&norm, FolderSource::ProjectRoot, home, stats_map));
            added += 1;
        }
    }
    added
}

pub fn discover_project_folders(
    current_cwd: &str,
    sessions: &[SessionSummary],
    home: Option<&Path>,
) -> Vec<FolderCandidate> {
    let mut stats_map: HashMap<PathBuf, SessionStats> = HashMap::new();
    for s in sessions {
        if s.cwd.is_empty() {
            continue;
        }
        let norm = normalize_clean_path(Path::new(&s.cwd));
        let entry = stats_map.entry(norm).or_insert(SessionStats {
            session_count: 0,
            last_modified_ms: 0,
            titles: Vec::new(),
        });
        entry.session_count += 1;
        if s.updated_at_ms > entry.last_modified_ms {
            entry.last_modified_ms = s.updated_at_ms;
        }
        let title = s.title.trim();
        if !title.is_empty() && title != "(empty session)" {
            entry.titles.push((s.updated_at_ms, title.to_string()));
        }
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out: Vec<FolderCandidate> = Vec::new();

    let cur_path = Path::new(current_cwd);
    let norm_cur = if !current_cwd.is_empty() {
        Some(normalize_clean_path(cur_path))
    } else {
        None
    };

    if cur_path.is_dir() && !is_home_dir(cur_path, home) {
        let norm = norm_cur.clone().unwrap_or_else(|| normalize_clean_path(cur_path));
        if seen.insert(norm.clone()) {
            out.push(make_candidate(&norm, FolderSource::Current, home, &stats_map));
        }
    }

    for s in sessions {
        let p = Path::new(&s.cwd);
        if s.cwd.is_empty() || !fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false) {
            continue;
        }
        if is_home_dir(p, home) {
            continue;
        }
        let norm = normalize_clean_path(p);
        if seen.insert(norm.clone()) {
            let source = if norm_cur.as_ref() == Some(&norm) {
                FolderSource::Current
            } else {
                FolderSource::Session
            };
            out.push(make_candidate(&norm, source, home, &stats_map));
        }
    }

    if let Ok(env_roots) = std::env::var("PI_FOLDER_ROOTS")
        && !env_roots.trim().is_empty()
    {
        for raw_root in env_roots.split(':') {
            let trimmed = raw_root.trim();
            if trimmed.is_empty() {
                continue;
            }
            let root = expand_folder_query_path(trimmed, current_cwd, home);
            push_root_subdirs(&root, home, &mut seen, &stats_map, &mut out);
        }
    } else if let Some(h) = home {
        let mut found = 0;
        for name in DEFAULT_PROJECT_ROOT_NAMES {
            found += push_root_subdirs(&h.join(name), home, &mut seen, &stats_map, &mut out);
        }
        if found == 0 {
            push_root_subdirs(h, home, &mut seen, &stats_map, &mut out);
        }
    }

    sort_candidates(&mut out);
    out
}

fn matches_all_tokens(candidate: &FolderCandidate, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = format!("{} {} {}", candidate.display_path, candidate.name, candidate.cwd)
        .to_lowercase();
    tokens.iter().all(|tok| haystack.contains(tok))
}

fn is_path_like_query(q: &str) -> bool {
    q == "~"
        || q.starts_with("~/")
        || q.starts_with('/')
        || q.starts_with("./")
        || q.starts_with("../")
        || q.contains('/')
}

pub fn filter_and_augment_folders(
    candidates: &[FolderCandidate],
    raw_query: &str,
    current_cwd: &str,
    home: Option<&Path>,
) -> Vec<FolderCandidate> {
    let parsed = parse_folder_input(raw_query);
    let q = parsed.path_query.trim();
    if q.is_empty() {
        return candidates.to_vec();
    }

    let tokens: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();

    if !is_path_like_query(q) {
        return candidates
            .iter()
            .filter(|c| matches_all_tokens(c, &tokens))
            .cloned()
            .collect();
    }

    let candidate_by_norm: HashMap<PathBuf, &FolderCandidate> = candidates
        .iter()
        .map(|c| (normalize_clean_path(Path::new(&c.cwd)), c))
        .collect();

    let expanded = expand_folder_query_path(q, current_cwd, home);
    let (parent_dir, prefix) = if q.ends_with('/') || q == "~" {
        (Some(expanded.as_path()), "")
    } else if q.ends_with("/.") {
        (Some(expanded.as_path()), ".")
    } else {
        let pref = expanded
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        (expanded.parent(), pref)
    };
    let prefix_lower = prefix.to_lowercase();
    let include_hidden = prefix.starts_with('.');

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out: Vec<FolderCandidate> = Vec::new();

    if fs::metadata(&expanded).map(|m| m.is_dir()).unwrap_or(false)
        && !is_home_dir(&expanded, home)
    {
        let norm = normalize_clean_path(&expanded);
        if seen.insert(norm.clone()) {
            if let Some(existing) = candidate_by_norm.get(&norm) {
                out.push((*existing).clone());
            } else {
                let cwd = norm.display().to_string();
                let display_path = format_display_path(&cwd, home);
                let name = dir_name_or_display(&norm, &display_path);
                let markers = detect_project_markers(&norm);
                out.push(FolderCandidate {
                    cwd,
                    display_path,
                    name,
                    source: FolderSource::Path,
                    session_count: 0,
                    last_modified_ms: 0,
                    recent_titles: Vec::new(),
                    markers,
                });
            }
        }
    }

    if let Some(parent) = parent_dir
        && let Ok(entries) = fs::read_dir(parent)
    {
        let mut dir_paths: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if !include_hidden && fname.starts_with('.') {
                continue;
            }
            if !prefix_lower.is_empty() && !fname.to_lowercase().starts_with(&prefix_lower) {
                continue;
            }
            let p = entry.path();
            if !fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false) {
                continue;
            }
            dir_paths.push((fname.to_lowercase(), p));
        }
        dir_paths.sort_by(|a, b| a.0.cmp(&b.0));

        let mut added = 0;
        for (_, p) in dir_paths {
            if added >= MAX_PATH_EXPAND_ENTRIES {
                break;
            }
            if is_home_dir(&p, home) {
                continue;
            }
            let norm = normalize_clean_path(&p);
            if seen.insert(norm.clone()) {
                if let Some(existing) = candidate_by_norm.get(&norm) {
                    out.push((*existing).clone());
                } else {
                    let cwd = norm.display().to_string();
                    let display_path = format_display_path(&cwd, home);
                    let name = dir_name_or_display(&norm, &display_path);
                    let markers = detect_project_markers(&norm);
                    out.push(FolderCandidate {
                        cwd,
                        display_path,
                        name,
                        source: FolderSource::Path,
                        session_count: 0,
                        last_modified_ms: 0,
                        recent_titles: Vec::new(),
                        markers,
                    });
                }
                added += 1;
            }
        }
    }

    for c in candidates {
        if matches_all_tokens(c, &tokens) {
            let norm = normalize_clean_path(Path::new(&c.cwd));
            if seen.insert(norm) {
                out.push(c.clone());
            }
        }
    }

    out
}

pub fn resolve_launch_cwd(
    launch_cwd: &str,
    home: Option<&Path>,
    boot_active_id: Option<&str>,
    sessions: &[SessionSummary],
) -> LaunchCwdAction {
    let unarchived: Vec<&SessionSummary> = sessions.iter().filter(|s| !s.archived).collect();
    if unarchived.is_empty() {
        return LaunchCwdAction::CreateIn {
            cwd: launch_cwd.to_string(),
            archive_idle_home_id: None,
        };
    }

    if is_home_dir(Path::new(launch_cwd), home) {
        return LaunchCwdAction::KeepBootstrap;
    }

    let target = normalize_clean_path(Path::new(launch_cwd));
    if let Some(active_id) = boot_active_id
        && let Some(active) = unarchived.iter().find(|s| s.id == active_id)
        && normalize_clean_path(Path::new(&active.cwd)) == target
    {
        return LaunchCwdAction::KeepBootstrap;
    }

    if let Some(existing) = unarchived
        .iter()
        .filter(|s| normalize_clean_path(Path::new(&s.cwd)) == target)
        .max_by_key(|s| (s.updated_at_ms, s.slot_number))
    {
        return LaunchCwdAction::ActivateExisting(existing.id.clone());
    }

    let archive_idle_home_id = if unarchived.len() == 1 {
        let sole = unarchived[0];
        if is_home_dir(Path::new(&sole.cwd), home)
            && sole.message_count == 0
            && !sole.touched
            && sole.phase == SessionPhase::Idle
        {
            Some(sole.id.clone())
        } else {
            None
        }
    } else {
        None
    };

    LaunchCwdAction::CreateIn {
        cwd: launch_cwd.to_string(),
        archive_idle_home_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agy_folders_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_session(
        id: &str,
        slot_number: usize,
        title: &str,
        cwd: &str,
        updated_at_ms: u64,
        message_count: usize,
    ) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            slot_number,
            title: title.to_string(),
            cwd: cwd.to_string(),
            updated_at_ms,
            message_count,
            phase: SessionPhase::Idle,
            ..Default::default()
        }
    }

    #[test]
    fn rf1_folders_symlink_scoped_path_and_launch_cwd_contracts() {
        let root = make_temp_dir("rf1");
        let home = root.join("home");
        let projects = home.join("Projects");
        let proj_a = projects.join("alpha");
        let proj_b = projects.join("beta");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::write(proj_a.join("Cargo.toml"), "").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink("/nonexistent/target", projects.join("dangling_link")).unwrap();

        let scoped = parse_folder_input("/tmp/node_modules/@scope/pkg");
        assert_eq!(scoped.path_query, "/tmp/node_modules/@scope/pkg");
        assert_eq!(scoped.worktree_slug, None);

        let trailing_slash = parse_folder_input("~/code/ -w feat-1");
        assert_eq!(trailing_slash.path_query, "~/code/");
        assert_eq!(trailing_slash.worktree_slug.as_deref(), Some("feat-1"));

        let at_slug = parse_folder_input("~/code/app @fix-2");
        assert_eq!(at_slug.path_query, "~/code/app");
        assert_eq!(at_slug.worktree_slug.as_deref(), Some("fix-2"));

        let bad_parent = parse_folder_input("~/code/app -w ../bad");
        assert_eq!(bad_parent.worktree_slug, None);
        let bad_slash = parse_folder_input("~/code/app -w a/b");
        assert_eq!(bad_slash.worktree_slug, None);
        let bad_backslash = parse_folder_input(r"~/code/app -w a\b");
        assert_eq!(bad_backslash.worktree_slug, None);
        let bad_ctrl = parse_folder_input("~/code/app @bad\x07slug");
        assert_eq!(bad_ctrl.worktree_slug, None);

        let discovered = discover_project_folders("", &[], Some(&home));
        assert!(discovered.iter().any(|c| c.name == "alpha" && c.markers == vec!["Cargo.toml"]));
        assert!(discovered.iter().any(|c| c.name == "beta"));
        assert!(!discovered.iter().any(|c| c.name == "dangling_link"));

        assert!(!is_home_dir(&home, None));
        assert!(is_home_dir(&home, Some(&home)));
        assert!(!is_home_dir(&proj_a, Some(&home)));

        let idle_home = make_session("s-home", 1, "(empty session)", &home.display().to_string(), 100, 0);
        assert_eq!(
            resolve_launch_cwd(
                &proj_a.display().to_string(),
                Some(&home),
                Some("s-home"),
                &[idle_home],
            ),
            LaunchCwdAction::CreateIn {
                cwd: proj_a.display().to_string(),
                archive_idle_home_id: Some("s-home".to_string()),
            }
        );

        let touched_home = { let mut s = make_session("s-home", 1, "notes", &home.display().to_string(), 100, 0); s.touched = true; s.archived = false; s };
        assert_eq!(
            resolve_launch_cwd(
                &proj_a.display().to_string(),
                Some(&home),
                Some("s-home"),
                &[touched_home],
            ),
            LaunchCwdAction::CreateIn {
                cwd: proj_a.display().to_string(),
                archive_idle_home_id: None,
            }
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn format_expand_and_normalize_paths() {
        let root = make_temp_dir("paths");
        let home = root.join("home");
        let sub = home.join("code/app");
        fs::create_dir_all(&sub).unwrap();

        assert_eq!(format_display_path(&home.display().to_string(), Some(&home)), "~");
        assert_eq!(format_display_path(&sub.display().to_string(), Some(&home)), "~/code/app");
        assert_eq!(format_display_path("/opt/other", Some(&home)), "/opt/other");

        assert_eq!(expand_folder_query_path("~", "/tmp", Some(&home)), home);
        assert_eq!(expand_folder_query_path("~/code/app", "/tmp", Some(&home)), sub);
        assert_eq!(expand_folder_query_path("/abs/dir", "/tmp", Some(&home)), PathBuf::from("/abs/dir"));
        assert_eq!(expand_folder_query_path("./rel", "/work", Some(&home)), PathBuf::from("/work/./rel"));

        let cleaned = normalize_clean_path(Path::new("/nonexistent/a/./b/../c"));
        assert_eq!(cleaned, PathBuf::from("/nonexistent/a/c"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_sorts_dedups_and_collects_recent_titles() {
        let root = make_temp_dir("discover");
        let home = root.join("home");
        let cur = home.join("Projects/current_app");
        let used = home.join("Projects/used_app");
        let alpha = home.join("Projects/alpha_app");
        let hidden = home.join("Projects/.secret");
        fs::create_dir_all(&cur).unwrap();
        fs::create_dir_all(&used).unwrap();
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&hidden).unwrap();
        fs::write(used.join("AGENTS.md"), "").unwrap();
        fs::write(used.join("go.mod"), "").unwrap();

        let sessions = vec![
            make_session("1", 1, "t1", &used.display().to_string(), 10, 1),
            make_session("2", 2, "(empty session)", &used.display().to_string(), 20, 0),
            make_session("3", 3, "t2", &used.display().to_string(), 30, 1),
            make_session("4", 4, "t3", &used.display().to_string(), 40, 1),
            make_session("5", 5, "t4", &used.display().to_string(), 50, 1),
            make_session("6", 6, "t5", &used.display().to_string(), 60, 1),
            make_session("7", 7, "t5", &used.display().to_string(), 70, 1),
            make_session("8", 8, "home", &home.display().to_string(), 99, 1),
        ];

        let found = discover_project_folders(&cur.display().to_string(), &sessions, Some(&home));
        assert_eq!(found[0].name, "current_app");
        assert_eq!(found[0].source, FolderSource::Current);
        assert_eq!(found[1].name, "used_app");
        assert_eq!(found[1].session_count, 7);
        assert_eq!(found[1].last_modified_ms, 70);
        assert_eq!(found[1].recent_titles, vec!["t5", "t4", "t3", "t2"]);
        assert_eq!(found[1].markers, vec!["AGENTS.md", "go.mod"]);
        assert_eq!(found[2].name, "alpha_app");
        assert!(!found.iter().any(|c| c.name == ".secret"));
        assert!(!found.iter().any(|c| c.name == "home"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filter_and_augment_handles_drilldown_hidden_and_cap() {
        let root = make_temp_dir("filter");
        let home = root.join("home");
        let base = home.join("many");
        fs::create_dir_all(base.join(".hidden")).unwrap();
        for i in 0..60 {
            fs::create_dir_all(base.join(format!("dir_{i:02}"))).unwrap();
        }

        let no_hidden = filter_and_augment_folders(&[], "~/many/", "/tmp", Some(&home));
        assert!(!no_hidden.iter().any(|c| c.name == ".hidden"));
        assert_eq!(no_hidden.len(), 51);

        let with_hidden = filter_and_augment_folders(&[], "~/many/.", "/tmp", Some(&home));
        assert!(with_hidden.iter().any(|c| c.name == ".hidden"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_launch_cwd_covers_all_five_branches() {
        let root = make_temp_dir("launch");
        let home = root.join("home");
        let proj = root.join("proj");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let archived = { let mut s = make_session("a", 1, "old", &proj.display().to_string(), 10, 1); s.touched = false; s.archived = true; s };
        assert_eq!(
            resolve_launch_cwd(&proj.display().to_string(), Some(&home), None, &[archived]),
            LaunchCwdAction::CreateIn {
                cwd: proj.display().to_string(),
                archive_idle_home_id: None,
            }
        );

        let s1 = make_session("s1", 1, "x", &proj.display().to_string(), 10, 1);
        assert_eq!(
            resolve_launch_cwd(&home.display().to_string(), Some(&home), Some("s1"), std::slice::from_ref(&s1)),
            LaunchCwdAction::KeepBootstrap
        );

        assert_eq!(
            resolve_launch_cwd(&proj.display().to_string(), Some(&home), Some("s1"), std::slice::from_ref(&s1)),
            LaunchCwdAction::KeepBootstrap
        );

        let s2 = make_session("s2", 2, "y", &proj.display().to_string(), 20, 1);
        let s3 = make_session("s3", 3, "z", &proj.display().to_string(), 20, 1);
        assert_eq!(
            resolve_launch_cwd(&proj.display().to_string(), Some(&home), Some("other"), &[s1, s2, s3]),
            LaunchCwdAction::ActivateExisting("s3".to_string())
        );

        let busy_home = make_session("sh", 1, "chat", &home.display().to_string(), 10, 2);
        assert_eq!(
            resolve_launch_cwd(&proj.display().to_string(), Some(&home), Some("sh"), &[busy_home]),
            LaunchCwdAction::CreateIn {
                cwd: proj.display().to_string(),
                archive_idle_home_id: None,
            }
        );

        let _ = fs::remove_dir_all(&root);
    }
}
