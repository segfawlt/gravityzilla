---
title: Margin Git branch and linked worktree resolution without spawning git
category: integration-issues
module: config/plugins/margin/lib/git.mjs
tags: [margin, git, worktree, antigravity, sidecar, sqlite, hermetic]
problem_type: design-decision
date: 2026-11-29
---

# Margin Git Branch and Linked Worktree Resolution Without Spawning Git

## Context

Margin polls `resolveOverview()` every 1000 ms for the active Antigravity conversation. Showing the live branch and linked-worktree indicator before the agent executes its first tool call requires resolving the conversation's workspace cleanly while avoiding subprocess overhead, cross-repo misattribution, deleted-worktree false positives, and test leakage into the user's host database.

## Guidance

1. **Resolve workspace roots before turn 1, scoped hermetically to `appDataDir`:**
   - Query `conversation_summaries.db` (`workspace_uris`) under `dirname(dirname(brain))` via guarded dynamic `import('node:sqlite')` (bounded mtime/WAL cache), never via a hardcoded `~/.gemini/antigravity` path so hermetic temp-home tests stay isolated.
   - Fall back through watchdog session `cwd`, `memory.db` `session_workspaces`, and host-pushed `window.sidecar.onWorkspaceChange` URIs passed via `/api/overview?workspaceUris=...`.
2. **Inspect `.git` via `node:fs` only (zero `git` subprocesses):**
   - When `.git` is a file (`gitdir: <path>`), distinguish linked worktrees from submodules by rejecting `/modules/` paths and checking for `<gitdir>/gitdir` or `/worktrees/<name>$`.
   - Preserve full branch names by stripping `refs/heads/` rather than calling `basename()` (which breaks `feat/auth/oauth2`).
   - During detached `rebase-merge` or `rebase-apply`, recover the branch from `head-name` and report `state: 'rebasing'`.
3. **Guard deleted worktrees and cross-repo reads:**
   - For bound workspace paths (`allowMissingLeafFile: false`), if the directory no longer exists on disk, return `{ missing: true }` immediately instead of walking upward into a parent repository's `.git` (which would falsely display `main`).
   - Promote a nested `.worktrees/<slug>` path from transcript tool activity (`worktree-activity`) **only** when `cand.isWorktree && cand.commonDir === baseGit.commonDir && cand.root !== baseGit.root`, preventing reads in unrelated repositories from hijacking the workspace branch.

## Why This Matters

- Spawning `git` every second on open panes adds unnecessary process churn and `.git/index.lock` contention.
- Walking up from a pruned worktree or reading `--git-common-dir` instead of the active worktree's `gitdir` causes the classic "shows `main` while working in a worktree" bug.
- Unscoped SQLite reads leak the developer's live `conversation_summaries.db` rows into automated tests.

## When to Apply

Apply whenever resolving repository, branch, or worktree state from an Antigravity conversation `brain` directory, sidecar UI, or transcript analyzer.

## Examples

See [git.mjs](../../../config/plugins/margin/lib/git.mjs) (`inspectGitDir`, `readConversationWorkspaceUris`, `resolveConversationGit`) and regression coverage in [margin.test.mjs](../../../config/plugins/margin/tests/margin.test.mjs).

## References

0
