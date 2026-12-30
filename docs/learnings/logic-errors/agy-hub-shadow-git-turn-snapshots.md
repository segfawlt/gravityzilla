---
title: Shadow bare Git turn snapshots require GIT_* scrubbing, info/exclude sync, O_NOFOLLOW unlinks, and temp index restores
category: logic-errors
module: crates/agy-hub/src/store/snapshot_store.rs
tags: [agy-hub, git, snapshots, revert, redo, symlinks, mtime, info-exclude]
problem_type: design-decision
date: 2026-12-30
---

# Shadow Bare Git Turn Snapshots Require `GIT_*` Scrubbing, `info/exclude` Sync, `O_NOFOLLOW` Unlinks, and Temp Index Restores

## Context

Turn-level revert (`Alt+U` / `/undo`) and `/redo` in `agy-hub` must roll back both tracked and untracked workspace files changed during a turn without mutating the user's real `.git` index, staging area, commit history, or untouched file timestamps.

## Guidance

Store turn snapshots in a per-worktree bare shadow Git repository under `<state_dir>/snapshots/<16-hex-fnv1a>` and enforce these invariants on every capture and restore:

- **Guard invalid roots:** Skip snapshotting when `cwd` is not inside a Git work tree or when its canonicalized `--show-toplevel` equals canonicalized `$HOME`.
- **Strip inherited `GIT_*` environment variables:** Remove every `GIT_*` key from spawned `git` processes (`clean_git_cmd`) before setting `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_INDEX_FILE` so caller hooks or environment overrides cannot redirect writes into the user's repo.
- **Mirror `<git-common-dir>/info/exclude`:** Copy `<git-common-dir>/info/exclude` into `<shadow_dir>/info/exclude` (and remove the shadow copy when the source file disappears) before `git add -A`. Bare shadow repos do not read the real repository's `info/exclude`, so omitting this step snapshots and later deletes local-only ignored files.
- **Serialize per worktree and clear stale locks:** Hold a per-worktree async mutex around shadow operations and clear leftover `index.lock` and `index.restore.lock` files before running `git`.
- **Unlink turn-added files safely without following symlinks:** Parse `git diff-tree -r -z --no-renames --name-status <from> <to>`, reject absolute paths, `..`, `\0`, and `.git` components, then delete `"D"` entries using `openat(..., O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` and `unlinkat`, pruning newly empty parent directories strictly below the worktree root with `AT_REMOVEDIR`.
- **Restore modified and deleted files with a temporary index:** Run batched `git checkout --force <to_tree> -- <paths>` against a throwaway `index.restore` (removing it afterward) instead of checking out the whole tree. This preserves exact `mtime` values on untouched files and leaves the main worktree's `.git/index` unmodified.

## Why This Matters

A naive `git checkout <tree>` touches timestamps across the entire workspace, breaks incremental builds, and risks overwriting local files listed in `.git/info/exclude`. Naive recursive deletion on `"D"` paths follows symlinks outside the worktree if an agent swapped a directory for a symlink during the turn.

## When to Apply

Apply this pattern whenever implementing non-destructive workspace snapshots, undo/redo file checkpoints, or shadow-Git diff/restore helpers over arbitrary user Git repositories and linked worktrees.

## Examples

- `SnapshotStore::capture_tree` runs `sync_common_exclude`, `clear_stale_locks`, `git add -A`, and `git write-tree` with a stripped environment and 40/64-hex OID validation.
- `SnapshotStore::restore_between_trees` splits `diff-tree -r -z --no-renames --name-status` into `safe_remove_file_in_worktree` (for `"D"`) and batched `CHECKOUT_BATCH_SIZE = 128` `git checkout --force` using `index.restore` (for `"A" | "M" | "T"`).

See also [agy-hub-acp-staged-revert-expected-user-turns.md](./agy-hub-acp-staged-revert-expected-user-turns.md) and [agy-hub-turn-state-lock-ordering-and-pump-guard.md](./agy-hub-turn-state-lock-ordering-and-pump-guard.md).

## References

0
