---
title: Session-Mux Auto-Worktree Cleanup, Symlink Canonicalization, and Repo Grouping Invariants
category: logic-errors
module: pi/extensions/session-mux/worktree-core.mjs
tags: [session-mux, git, worktree, cleanup, symlinks, sidebar, stub-safety]
problem_type: logic-error
date: 2026-12-20
---

# Session-Mux Auto-Worktree Cleanup, Symlink Canonicalization, and Repo Grouping Invariants

## Problem

Auto-creating linked worktrees when `Alt+N` fires on a drifted primary checkout introduces four subtle failure modes across cleanup, symlinks, sidebar labels, and shutdown stubs.

## Symptoms

- Switching or creating a branch inside an auto-worktree without committing leaves `HEAD === baseSha` and a clean status, so cleanup would delete the user's new branch worktree on close.
- Active panes inside a deleted subdirectory under a symlinked root caused `realpathSync()` to throw `ENOENT`, falling back to an unresolved path that broke occupied-worktree prefix checks and skipped removing empty `.worktrees/`.
- Opening both `<repo>` and `<repo>/.worktrees/feat-a` incremented basename collision counts twice, turning `<repo>` into `<parent>/<repo>`.
- Direct-shell `session_shutdown` tests pass stub `sessionManager` objects without `getBranch()`, throwing `TypeError: sm.getBranch is not a function`.
- Spawn failures after `Alt+N` created an auto-worktree, and `deleteAnySession` on background/closed sessions left untouched `chat-*` worktrees behind.

## What Didn't Work

- Checking only `HEAD === baseSha` and clean `git status` cannot detect branch switches inside an empty worktree.
- Calling `realpathSync(path)` with a plain `resolve(path)` fallback breaks comparisons whenever any trailing segment no longer exists under a symlinked parent.
- Counting `groups` per basename instead of unique parent `repoKey` values falsely disambiguates a repo against its own linked worktrees.

## Solution

1. Require `typeof marker?.branch === "string" && marker.branch.startsWith("wt/") && info.branch === marker.branch` before running `git worktree remove` (without `--force`) and `git branch -d` (lowercase).
2. Implement ancestor-walking `canonicalizePath()` that resolves the deepest existing ancestor via `realpathSync()` and re-appends missing trailing segments; reuse it for `activeCwds` prefix checks, `inspectGitCheckout()`, empty `.worktrees/` removal, and `sidebar.ts` `homeDir` collapsing.
3. Deduplicate `seenRepoKeysByBase` and `seenRepoKeysByTwoSeg` by parent `repoKey` in `buildGroupedOrder()` so `<repo>` stays concise while `<repo> ⎇ <wt>` groups beside it.
4. Guard `hasUserMessages()` with `typeof sm?.getBranch === "function"`, and return `false` for missing/unflushed session files when `getBranch` is unavailable.
5. Guard `Alt+N` with `newSessionInFlight`, roll back newly created auto-worktrees on launch failure or cancellation, and call `tryCleanupUntouchedAutoWorktree()` after `deleteAnySession()` succeeds.

## Why This Works

Every destructive auto-worktree deletion now requires positive proof that the checkout is still on its original `wt/chat-*` branch, at `baseSha`, clean, marked, and unoccupied across canonicalized paths.

## Prevention

- Test auto-worktree cleanup against switched branches, symlinked occupied deleted subdirectories, manual worktrees, and spawn rollback in `session-mux.test.mjs`.
- Note `RightDock.#createHost().handleInput()` invokes `onExtensionShortcut` ahead of pane `handleInput`, so `Alt+N` routes through `index.ts` even when the left sidebar is focused.

## References

0
