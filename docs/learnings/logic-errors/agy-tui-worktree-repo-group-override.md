---
title: Parse .worktrees paths before repo_group so Session Board groups worktrees under parent repos
category: logic-errors
module: crates/agy-tui/src/queries/sessions.rs
tags: [agy-tui, agy-hub, session-board, worktrees, repo-group, path-normalization]
problem_type: logic-error
date: 2027-01-02
---

# Parse `.worktrees` Paths Before `repo_group` in Session Board

## Problem

Real sessions created by `agy-hub` inside `<repo>/.worktrees/<slug>` split into separate top-level folder sections on the Session Board instead of grouping under `<repo>/`.

## Symptoms

- `crates/agy-hub/src/coordinator/lifecycle.rs` sets `repo_group = Path::new(&final_cwd).file_name()`, so a worktree at `/work/dux-shell/.worktrees/wt-focus` arrives with `repo_group = "wt-focus"`.
- Unit tests used synthetic fixtures like `repo_group = "alpha", cwd = "/work/alpha/auth-fix"`, hiding the collision with real hub payloads.
- Checking `repo_group` first also caused cards to repeat `@<folder>` under every `▾ <folder>/` header.

## What Didn't Work

Trusting `s.repo_group` as the parent repository name fails on every live `.worktrees/<slug>` checkout. Adding a naive `starts_with` or partial string check for clean paths also misclassified relative `./.worktrees/<slug>` paths compared with `normalize_lexical_path`.

## Solution

In `board_folder_and_worktree` (`crates/agy-tui/src/queries/sessions.rs`), inspect the normalized `cwd` for `<repo>/.worktrees/<slug>` via `split_dot_worktree_ref` before falling back to `s.repo_group`:

```rust
let is_clean = !raw.starts_with("./")
    && !raw.starts_with("../")
    && !raw.contains("/./")
    && !raw.contains("/../")
    && !raw.ends_with("/.")
    && !raw.ends_with("/..")
    && !raw.ends_with('/')
    && !raw.contains("//")
    && !raw.contains('\\');
```

Return `(parent_folder, Some(slug))` for `.worktrees/<slug>`, `(rg, Some(cwd_base))` when `cwd_base != rg`, and `(rg, None)` otherwise so `@<folder>` is omitted when redundant.

## Why This Works

Checking `.worktrees/<slug>` first reconciles live `agy-hub` payloads (`repo_group == slug`) with legacy test fixtures (`repo_group == parent`), while guarding leading `./` and `../` keeps the borrowed fast path identical to `normalize_lexical_path`.

## Prevention

Never assume `SessionSummaryLite.repo_group` names the parent repository for worktree sessions. Derive folder and worktree identity from `cwd` via `board_folder_and_worktree`, and include real `.worktrees/<slug>` plus `./.worktrees/<slug>` cases in tests.

## References

0
