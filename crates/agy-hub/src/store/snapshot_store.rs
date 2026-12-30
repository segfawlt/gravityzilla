use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::Command;

use crate::providers::acp::configure_child_safety;
use crate::store::ensure_dir_0700;

const GIT_META_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_ADD_TIMEOUT: Duration = Duration::from_secs(10);
const CHECKOUT_BATCH_SIZE: usize = 128;

fn fnv1a_64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn is_valid_tree_oid(oid: &str) -> bool {
    let len = oid.len();
    (len == 40 || len == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return false;
    }
    let mut saw_component = false;
    for comp in path.components() {
        match comp {
            Component::Normal(part) => {
                if part == ".git" {
                    return false;
                }
                saw_component = true;
            }
            _ => return false,
        }
    }
    saw_component
}

fn clean_git_cmd() -> Command {
    let mut cmd = Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|s| s.starts_with("GIT_")) {
            cmd.env_remove(k);
        }
    }
    cmd
}

fn parse_diff_tree_entries(bytes: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut to_delete = Vec::new();
    let mut to_checkout = Vec::new();
    let mut iter = bytes.split(|&b| b == 0).filter(|part| !part.is_empty());
    while let Some(status_raw) = iter.next() {
        let Some(path_raw) = iter.next() else {
            break;
        };
        let status = String::from_utf8_lossy(status_raw);
        let Ok(rel) = std::str::from_utf8(path_raw) else {
            continue;
        };
        if !is_safe_relative_path(rel) {
            continue;
        }
        match status.as_ref() {
            "D" => to_delete.push(rel.to_string()),
            "A" | "M" | "T" => to_checkout.push(rel.to_string()),
            _ => {}
        }
    }
    (to_delete, to_checkout)
}

struct FdGuard(RawFd);

impl Drop for FdGuard {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

fn open_dir_nofollow(parent_fd: RawFd, name: &CString) -> Option<FdGuard> {
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    (fd >= 0).then_some(FdGuard(fd))
}

fn safe_remove_file_in_worktree(toplevel: &Path, rel: &str) -> bool {
    let components: Vec<&std::ffi::OsStr> = Path::new(rel)
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return false;
    }
    let Ok(root_cstr) = CString::new(toplevel.as_os_str().as_bytes()) else {
        return false;
    };
    let root_fd = unsafe {
        libc::open(
            root_cstr.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return false;
    }
    let mut dirs: Vec<(FdGuard, CString)> = vec![(FdGuard(root_fd), root_cstr)];
    for part in &components[..components.len() - 1] {
        let Ok(name) = CString::new(part.as_bytes()) else {
            return false;
        };
        let parent_fd = dirs.last().unwrap().0.0;
        let Some(next) = open_dir_nofollow(parent_fd, &name) else {
            return false;
        };
        dirs.push((next, name));
    }
    let Ok(leaf) = CString::new(components[components.len() - 1].as_bytes()) else {
        return false;
    };
    let parent_fd = dirs.last().unwrap().0.0;
    let unlinked = unsafe { libc::unlinkat(parent_fd, leaf.as_ptr(), 0) == 0 };
    if !unlinked {
        return false;
    }
    // Prune newly empty parent directories strictly below toplevel without following symlinks.
    while dirs.len() > 1 {
        let (dir_guard, dir_name) = dirs.pop().unwrap();
        drop(dir_guard);
        let up_fd = dirs.last().unwrap().0.0;
        if unsafe { libc::unlinkat(up_fd, dir_name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            break;
        }
    }
    true
}

async fn run_git_timeout(mut cmd: Command, timeout: Duration) -> Option<std::process::Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_safety(&mut cmd);
    tokio::time::timeout(timeout, cmd.output()).await.ok()?.ok()
}

pub struct SnapshotStore {
    root_dir: PathBuf,
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

impl SnapshotStore {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            root_dir: state_dir.join("snapshots"),
            locks: Mutex::new(HashMap::new()),
        }
    }

    fn worktree_lock(&self, toplevel: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(toplevel.to_path_buf())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn shadow_dir_for(&self, toplevel: &Path) -> PathBuf {
        let key = fnv1a_64_hex(&toplevel.to_string_lossy());
        self.root_dir.join(key)
    }

    pub async fn resolve_worktree_root(&self, cwd: &Path) -> Option<PathBuf> {
        if !cwd.is_dir() {
            return None;
        }
        let mut inside_cmd = clean_git_cmd();
        inside_cmd
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--is-inside-work-tree"]);
        let inside = run_git_timeout(inside_cmd, GIT_META_TIMEOUT).await?;
        if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
            return None;
        }

        let mut top_cmd = clean_git_cmd();
        top_cmd
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--path-format=absolute", "--show-toplevel"]);
        let top_out = run_git_timeout(top_cmd, GIT_META_TIMEOUT).await?;
        if !top_out.status.success() {
            return None;
        }
        let raw_top = String::from_utf8_lossy(&top_out.stdout).trim().to_string();
        if raw_top.is_empty() {
            return None;
        }
        let canon_top = fs::canonicalize(&raw_top).ok()?;
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty())
            && let Ok(canon_home) = fs::canonicalize(home)
            && canon_top == canon_home
        {
            return None;
        }
        Some(canon_top)
    }

    async fn sync_common_exclude(&self, cwd: &Path, shadow_dir: &Path) {
        let mut common_cmd = clean_git_cmd();
        common_cmd
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
        let Some(common_out) = run_git_timeout(common_cmd, GIT_META_TIMEOUT).await else {
            return;
        };
        if !common_out.status.success() {
            return;
        }
        let common_dir = PathBuf::from(String::from_utf8_lossy(&common_out.stdout).trim());
        let src_exclude = common_dir.join("info/exclude");
        let dst_dir = shadow_dir.join("info");
        let dst_exclude = dst_dir.join("exclude");
        if let Ok(bytes) = fs::read(&src_exclude) {
            let _ = fs::create_dir_all(&dst_dir);
            let _ = fs::write(&dst_exclude, bytes);
        } else {
            let _ = fs::remove_file(&dst_exclude);
        }
    }

    async fn ensure_shadow_repo(&self, shadow_dir: &Path) -> bool {
        if shadow_dir.join("HEAD").is_file() {
            return true;
        }
        if ensure_dir_0700(&self.root_dir).is_err() || ensure_dir_0700(shadow_dir).is_err() {
            return false;
        }
        let mut init_cmd = clean_git_cmd();
        init_cmd
            .arg(format!("--git-dir={}", shadow_dir.display()))
            .args(["init", "--bare", "--quiet"]);
        if !run_git_timeout(init_cmd, GIT_META_TIMEOUT)
            .await
            .is_some_and(|o| o.status.success())
        {
            return false;
        }
        for (k, v) in [("core.autocrlf", "false"), ("gc.auto", "0")] {
            let mut cfg_cmd = clean_git_cmd();
            cfg_cmd
                .arg(format!("--git-dir={}", shadow_dir.display()))
                .args(["config", k, v]);
            let _ = run_git_timeout(cfg_cmd, GIT_META_TIMEOUT).await;
        }
        true
    }

    fn clear_stale_locks(shadow_dir: &Path) {
        let _ = fs::remove_file(shadow_dir.join("index.lock"));
        let _ = fs::remove_file(shadow_dir.join("index.restore.lock"));
    }

    pub async fn capture_tree(&self, cwd: &Path) -> Option<String> {
        let toplevel = self.resolve_worktree_root(cwd).await?;
        let lock = self.worktree_lock(&toplevel);
        let _guard = lock.lock().await;
        let shadow_dir = self.shadow_dir_for(&toplevel);
        if !self.ensure_shadow_repo(&shadow_dir).await {
            return None;
        }
        self.sync_common_exclude(cwd, &shadow_dir).await;
        Self::clear_stale_locks(&shadow_dir);
        let index_path = shadow_dir.join("index");

        let mut add_cmd = clean_git_cmd();
        add_cmd
            .env("GIT_DIR", &shadow_dir)
            .env("GIT_WORK_TREE", &toplevel)
            .env("GIT_INDEX_FILE", &index_path)
            .args(["add", "-A"]);
        let add_out = run_git_timeout(add_cmd, GIT_ADD_TIMEOUT).await?;
        if !add_out.status.success() {
            return None;
        }

        let mut write_cmd = clean_git_cmd();
        write_cmd
            .env("GIT_DIR", &shadow_dir)
            .env("GIT_WORK_TREE", &toplevel)
            .env("GIT_INDEX_FILE", &index_path)
            .args(["write-tree"]);
        let write_out = run_git_timeout(write_cmd, GIT_META_TIMEOUT).await?;
        if !write_out.status.success() {
            return None;
        }
        let oid = String::from_utf8_lossy(&write_out.stdout).trim().to_string();
        is_valid_tree_oid(&oid).then_some(oid)
    }

    pub async fn restore_between_trees(
        &self,
        cwd: &Path,
        from_tree: &str,
        to_tree: &str,
    ) -> usize {
        if from_tree == to_tree || !is_valid_tree_oid(from_tree) || !is_valid_tree_oid(to_tree) {
            return 0;
        }
        let Some(toplevel) = self.resolve_worktree_root(cwd).await else {
            return 0;
        };
        let lock = self.worktree_lock(&toplevel);
        let _guard = lock.lock().await;
        let shadow_dir = self.shadow_dir_for(&toplevel);
        if !shadow_dir.join("HEAD").is_file() {
            return 0;
        }
        Self::clear_stale_locks(&shadow_dir);

        let mut diff_cmd = clean_git_cmd();
        diff_cmd
            .arg(format!("--git-dir={}", shadow_dir.display()))
            .args([
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-status",
                from_tree,
                to_tree,
            ]);
        let Some(diff_out) = run_git_timeout(diff_cmd, GIT_META_TIMEOUT).await else {
            return 0;
        };
        if !diff_out.status.success() {
            return 0;
        }
        let (to_delete, to_checkout) = parse_diff_tree_entries(&diff_out.stdout);
        let mut restored = 0usize;

        for rel in &to_delete {
            if safe_remove_file_in_worktree(&toplevel, rel) {
                restored += 1;
            }
        }

        if !to_checkout.is_empty() {
            let restore_index = shadow_dir.join("index.restore");
            let _ = fs::remove_file(&restore_index);
            for batch in to_checkout.chunks(CHECKOUT_BATCH_SIZE) {
                Self::clear_stale_locks(&shadow_dir);
                let mut co_cmd = clean_git_cmd();
                co_cmd
                    .env("GIT_INDEX_FILE", &restore_index)
                    .arg(format!("--git-dir={}", shadow_dir.display()))
                    .arg(format!("--work-tree={}", toplevel.display()))
                    .args(["checkout", "--force", to_tree, "--"])
                    .args(batch);
                if run_git_timeout(co_cmd, GIT_ADD_TIMEOUT)
                    .await
                    .is_some_and(|o| o.status.success())
                {
                    restored += batch.len();
                }
            }
            let _ = fs::remove_file(&restore_index);
            let _ = fs::remove_file(shadow_dir.join("index.restore.lock"));
        }

        restored
    }
}
