use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::session::GitSummary;
use crate::wire::normalize_lexical_path;

const MAX_GIT_META_BYTES: u64 = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCheckoutInfo {
    pub worktree_root: PathBuf,
    pub primary_root: PathBuf,
    pub is_linked_worktree: bool,
    pub worktree_name: Option<String>,
    pub branch: Option<String>,
}

fn read_bounded_trimmed(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_GIT_META_BYTES).read_to_string(&mut buf).ok()?;
    let trimmed = buf.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn resolve_path_clean(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical_path(path))
}

fn parse_branch_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let ref_part = trimmed
        .strip_prefix("ref:")
        .map(str::trim)
        .unwrap_or(trimmed);
    let branch = ref_part.strip_prefix("refs/heads/")?.trim();
    (!branch.is_empty()).then(|| branch.to_string())
}

fn read_head_branch(git_dir: &Path) -> Option<String> {
    for rel in ["HEAD", "rebase-merge/head-name", "rebase-apply/head-name"] {
        if let Some(raw) = read_bounded_trimmed(&git_dir.join(rel))
            && let Some(branch) = parse_branch_ref(&raw)
        {
            return Some(branch);
        }
    }
    None
}

fn is_submodule_git_dir(git_dir: &Path, has_backlink_file: bool) -> bool {
    let mut prev_was_dot_git = false;
    let mut has_dot_git_modules = false;
    let mut has_modules = false;
    for comp in git_dir.components() {
        if let Component::Normal(seg) = comp {
            if seg == OsStr::new("modules") {
                has_modules = true;
                if prev_was_dot_git {
                    has_dot_git_modules = true;
                }
            }
            prev_was_dot_git = seg == OsStr::new(".git");
        } else {
            prev_was_dot_git = false;
        }
    }
    has_dot_git_modules || (has_modules && !has_backlink_file)
}

pub fn split_dot_worktree(path: &Path) -> (PathBuf, Option<String>) {
    let norm = normalize_lexical_path(path);
    let comps: Vec<Component<'_>> = norm.components().collect();
    for idx in (0..comps.len()).rev() {
        if comps[idx] == Component::Normal(OsStr::new(".worktrees"))
            && let Some(Component::Normal(slug)) = comps.get(idx + 1)
            && !slug.is_empty()
        {
            let repo_root: PathBuf = comps[..idx].iter().collect();
            if !repo_root.as_os_str().is_empty() && repo_root != Path::new("/") {
                return (repo_root, Some(slug.to_string_lossy().into_owned()));
            }
        }
    }
    (norm, None)
}

pub fn inspect_git_checkout(cwd: &Path) -> Option<GitCheckoutInfo> {
    if !fs::metadata(cwd).map(|m| m.is_dir()).unwrap_or(false) {
        return None;
    }
    let mut cur = resolve_path_clean(cwd);
    loop {
        let dot_git = cur.join(".git");
        if let Ok(meta) = fs::metadata(&dot_git) {
            if meta.is_dir() {
                return Some(GitCheckoutInfo {
                    worktree_root: cur.clone(),
                    primary_root: cur,
                    is_linked_worktree: false,
                    worktree_name: None,
                    branch: read_head_branch(&dot_git),
                });
            }
            if meta.is_file() {
                let raw_file = read_bounded_trimmed(&dot_git)?;
                let target = raw_file
                    .lines()
                    .find_map(|line| line.trim_start().strip_prefix("gitdir:"))?
                    .trim();
                if target.is_empty() {
                    return None;
                }
                let raw_git_dir = {
                    let p = Path::new(target);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        cur.join(p)
                    }
                };
                let git_dir = resolve_path_clean(&raw_git_dir);
                if !git_dir.is_dir() {
                    return None;
                }

                let common_dir = read_bounded_trimmed(&git_dir.join("commondir"))
                    .map(|raw_c| {
                        let cp = Path::new(&raw_c);
                        let joined = if cp.is_absolute() {
                            cp.to_path_buf()
                        } else {
                            git_dir.join(cp)
                        };
                        resolve_path_clean(&joined)
                    })
                    .unwrap_or_else(|| git_dir.clone());

                let has_backlink_file = git_dir.join("gitdir").is_file();
                let parent_is_worktrees = git_dir.parent().and_then(|p| p.file_name())
                    == Some(OsStr::new("worktrees"));
                let has_worktree_backlink = has_backlink_file || parent_is_worktrees;
                let is_submodule = is_submodule_git_dir(&git_dir, has_backlink_file);
                let is_linked = !is_submodule && common_dir != git_dir && has_worktree_backlink;

                if is_linked {
                    let primary_root = if common_dir.file_name() == Some(OsStr::new(".git"))
                        && let Some(parent) = common_dir.parent()
                        && parent.join(".git").is_dir()
                    {
                        parent.to_path_buf()
                    } else {
                        common_dir.clone()
                    };
                    let worktree_name = if primary_root != cur {
                        cur.file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    } else {
                        None
                    };
                    return Some(GitCheckoutInfo {
                        worktree_root: cur,
                        primary_root,
                        is_linked_worktree: worktree_name.is_some(),
                        worktree_name,
                        branch: read_head_branch(&git_dir),
                    });
                }

                return Some(GitCheckoutInfo {
                    worktree_root: cur.clone(),
                    primary_root: cur,
                    is_linked_worktree: false,
                    worktree_name: None,
                    branch: read_head_branch(&git_dir),
                });
            }
            return None;
        }
        cur = cur.parent()?.to_path_buf();
    }
}

pub fn git_summary_for_cwd(cwd: &Path, existing: Option<&GitSummary>) -> GitSummary {
    let mut out = existing.cloned().unwrap_or_default();
    if let Some(info) = inspect_git_checkout(cwd) {
        out.branch = info.branch;
        if info.is_linked_worktree {
            out.primary_repo_path = Some(info.primary_root.display().to_string());
            out.worktree_path = Some(info.worktree_root.display().to_string());
            if !(out.is_auto_worktree && out.worktree_name.is_some()) {
                out.worktree_name = info.worktree_name;
            }
        } else if !out.is_auto_worktree {
            out.primary_repo_path = None;
            out.worktree_name = None;
            out.worktree_path = None;
        }
    } else {
        let (repo_root, slug_opt) = split_dot_worktree(cwd);
        if let Some(slug) = slug_opt
            && out.worktree_name.is_none()
        {
            out.primary_repo_path = Some(repo_root.display().to_string());
            out.worktree_name = Some(slug);
            if out.worktree_path.is_none() {
                out.worktree_path = Some(cwd.display().to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "agy-protocol-git-{tag}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn primary_checkout_preserves_slashed_branch_and_rebase_head() {
        let tmp = TempDir::new("primary");
        let repo = tmp.0.join("repo");
        let git_dir = repo.join(".git");
        let sub = repo.join("crates/app");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/auth/oauth2\n").unwrap();

        let info = inspect_git_checkout(&sub).unwrap();
        assert_eq!(info.primary_root, fs::canonicalize(&repo).unwrap());
        assert_eq!(info.worktree_root, fs::canonicalize(&repo).unwrap());
        assert!(!info.is_linked_worktree);
        assert_eq!(info.worktree_name, None);
        assert_eq!(info.branch.as_deref(), Some("feat/auth/oauth2"));

        // Detached HEAD during rebase-merge recovers head-name.
        fs::write(
            git_dir.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(inspect_git_checkout(&repo).unwrap().branch, None);

        let rebase_dir = git_dir.join("rebase-merge");
        fs::create_dir_all(&rebase_dir).unwrap();
        fs::write(rebase_dir.join("head-name"), "refs/heads/fix/rebase-me\n").unwrap();
        assert_eq!(
            inspect_git_checkout(&repo).unwrap().branch.as_deref(),
            Some("fix/rebase-me")
        );

        // rebase-apply fallback works when rebase-merge is absent.
        fs::remove_dir_all(&rebase_dir).unwrap();
        let apply_dir = git_dir.join("rebase-apply");
        fs::create_dir_all(&apply_dir).unwrap();
        fs::write(apply_dir.join("head-name"), "refs/heads/fix/apply-me\n").unwrap();
        assert_eq!(
            inspect_git_checkout(&repo).unwrap().branch.as_deref(),
            Some("fix/apply-me")
        );
    }

    #[test]
    fn linked_worktrees_dot_and_external_resolve_primary_root_and_reject_submodules() {
        let tmp = TempDir::new("linked");
        let repo = tmp.0.join("repo");
        let repo_git = repo.join(".git");
        let dot_wt = repo.join(".worktrees/feat-a");
        let dot_wt_sub = dot_wt.join("src");
        let dot_wt_git = repo_git.join("worktrees/feat-a");
        fs::create_dir_all(&dot_wt_sub).unwrap();
        fs::create_dir_all(&dot_wt_git).unwrap();
        fs::write(dot_wt.join(".git"), format!("gitdir: {}\n", dot_wt_git.display())).unwrap();
        fs::write(dot_wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(dot_wt_git.join("gitdir"), format!("{}\n", dot_wt.join(".git").display())).unwrap();
        fs::write(dot_wt_git.join("HEAD"), "ref: refs/heads/wt/feat-a\n").unwrap();

        let dot_info = inspect_git_checkout(&dot_wt_sub).unwrap();
        assert!(dot_info.is_linked_worktree);
        assert_eq!(dot_info.primary_root, fs::canonicalize(&repo).unwrap());
        assert_eq!(dot_info.worktree_root, fs::canonicalize(&dot_wt).unwrap());
        assert_eq!(dot_info.worktree_name.as_deref(), Some("feat-a"));
        assert_eq!(dot_info.branch.as_deref(), Some("wt/feat-a"));

        // External sibling linked worktree.
        let ext_wt = tmp.0.join("repo-ext-wt");
        let ext_wt_git = repo_git.join("worktrees/repo-ext-wt");
        fs::create_dir_all(&ext_wt).unwrap();
        fs::create_dir_all(&ext_wt_git).unwrap();
        fs::write(ext_wt.join(".git"), format!("gitdir: {}\n", ext_wt_git.display())).unwrap();
        fs::write(ext_wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(ext_wt_git.join("gitdir"), format!("{}\n", ext_wt.join(".git").display())).unwrap();
        fs::write(ext_wt_git.join("HEAD"), "ref: refs/heads/feat/ext\n").unwrap();

        let ext_info = inspect_git_checkout(&ext_wt).unwrap();
        assert!(ext_info.is_linked_worktree);
        assert_eq!(ext_info.primary_root, fs::canonicalize(&repo).unwrap());
        assert_eq!(ext_info.worktree_name.as_deref(), Some("repo-ext-wt"));
        assert_eq!(ext_info.branch.as_deref(), Some("feat/ext"));

        // Submodule under .git/modules must NOT be reported as a linked worktree.
        let submod = repo.join("vendor/sub");
        let submod_git = repo_git.join("modules/vendor/sub");
        fs::create_dir_all(&submod).unwrap();
        fs::create_dir_all(&submod_git).unwrap();
        fs::write(submod.join(".git"), "gitdir: ../../.git/modules/vendor/sub\n").unwrap();
        fs::write(submod_git.join("commondir"), "../../..\n").unwrap();
        fs::write(submod_git.join("gitdir"), "../../../../vendor/sub/.git\n").unwrap();
        fs::write(submod_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let sub_info = inspect_git_checkout(&submod).unwrap();
        assert!(!sub_info.is_linked_worktree);
        assert_eq!(sub_info.primary_root, fs::canonicalize(&submod).unwrap());
        assert_eq!(sub_info.worktree_name, None);
    }

    #[test]
    fn missing_pruned_worktree_does_not_walk_up_to_parent_git() {
        let tmp = TempDir::new("pruned");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        let pruned = repo.join(".worktrees/gone");
        assert!(inspect_git_checkout(&pruned).is_none());

        let summary = git_summary_for_cwd(&pruned, None);
        assert_eq!(summary.branch, None);
        assert_eq!(summary.primary_repo_path, Some(repo.display().to_string()));
        assert_eq!(summary.worktree_name.as_deref(), Some("gone"));
        assert_eq!(summary.worktree_path, Some(pruned.display().to_string()));

        assert_eq!(
            split_dot_worktree(&repo.join(".worktrees/gone/deep/dir")),
            (repo.clone(), Some("gone".to_string()))
        );
        assert_eq!(
            split_dot_worktree(Path::new("/.worktrees/nope")),
            (PathBuf::from("/.worktrees/nope"), None)
        );
    }

    #[test]
    fn git_summary_preserves_fallback_auto_worktree_slug() {
        let tmp = TempDir::new("auto-slug");
        let repo = tmp.0.join("myrepo");
        let repo_git = repo.join(".git");
        let fallback_wt = tmp.0.join("worktrees/myrepo-my-slug");
        let wt_git = repo_git.join("worktrees/myrepo-my-slug");
        fs::create_dir_all(&fallback_wt).unwrap();
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(fallback_wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(wt_git.join("gitdir"), format!("{}\n", fallback_wt.join(".git").display())).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/my-slug\n").unwrap();

        let seed = GitSummary {
            branch: Some("my-slug".into()),
            is_auto_worktree: true,
            worktree_path: Some(fallback_wt.display().to_string()),
            worktree_name: Some("my-slug".into()),
            ..Default::default()
        };
        let resolved = git_summary_for_cwd(&fallback_wt, Some(&seed));
        assert_eq!(
            resolved.primary_repo_path,
            Some(fs::canonicalize(&repo).unwrap().display().to_string())
        );
        assert_eq!(resolved.worktree_name.as_deref(), Some("my-slug"));
        assert_eq!(resolved.branch.as_deref(), Some("my-slug"));
    }

    #[test]
    fn detached_head_clears_stale_branch_and_nested_dot_worktrees_picks_inner() {
        let tmp = TempDir::new("edge");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(
            repo.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        let stale = GitSummary {
            branch: Some("old-branch".into()),
            ..Default::default()
        };
        assert_eq!(git_summary_for_cwd(&repo, Some(&stale)).branch, None);

        let nested = PathBuf::from("/home/u/repo/.worktrees/outer/sub/../.worktrees/inner/src");
        assert_eq!(
            split_dot_worktree(&nested),
            (
                PathBuf::from("/home/u/repo/.worktrees/outer"),
                Some("inner".to_string())
            )
        );

        let bare_git = tmp.0.join("bare.git");
        let bare_wt = tmp.0.join("bare-wt");
        let bare_wt_git = bare_git.join("worktrees/bare-wt");
        fs::create_dir_all(&bare_wt).unwrap();
        fs::create_dir_all(&bare_wt_git).unwrap();
        fs::write(
            bare_wt.join(".git"),
            format!("gitdir: {}\n", bare_wt_git.display()),
        )
        .unwrap();
        fs::write(bare_wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(
            bare_wt_git.join("gitdir"),
            format!("{}\n", bare_wt.join(".git").display()),
        )
        .unwrap();
        fs::write(bare_wt_git.join("HEAD"), "ref: refs/heads/bare-feat\n").unwrap();
        let bare_info = inspect_git_checkout(&bare_wt).unwrap();
        assert!(bare_info.is_linked_worktree);
        assert_eq!(bare_info.primary_root, fs::canonicalize(&bare_git).unwrap());
        assert_eq!(bare_info.worktree_name.as_deref(), Some("bare-wt"));
        assert_eq!(bare_info.branch.as_deref(), Some("bare-feat"));

        let broken_wt = tmp.0.join("broken-wt");
        fs::create_dir_all(&broken_wt).unwrap();
        fs::write(
            broken_wt.join(".git"),
            format!("gitdir: {}\n", tmp.0.join("missing-gitdir").display()),
        )
        .unwrap();
        assert!(inspect_git_checkout(&broken_wt).is_none());
    }
}
