---
title: Primary-Checkout Git Hook Guards Must Parse Flag Clusters, DWIM Remotes, Force Resets, and Submodules
category: logic-errors
module: config/plugins/rtk/scripts/rtk-safe-hook.py
tags: [rtk, pre-tool-hook, git, worktree, checkout, switch, flag-parsing]
problem_type: logic-error
date: 2026-12-20
---

# Primary-Checkout Git Hook Guards Must Parse Flag Clusters, DWIM Remotes, Force Resets, and Submodules

## Problem

Guarding `git checkout` and `git switch` against moving the primary checkout off its default branch missed several valid Git CLI forms during initial implementation.

## Symptoms

- Combined short flags (`git checkout -qb feat/x`, `git switch -qc feat/x`, `git switch -qd`) bypassed create and detach checks because token matching checked only exact `-b`/`-c`/`-d` flags.
- `git checkout remote-only` (when only `refs/remotes/origin/remote-only` existed) bypassed the non-create check because `rev-parse <name>^{commit}` failed for DWIM remote branches.
- `git checkout -f main` and multi-positional `git checkout HEAD README.md` bypassed discard prompts.
- Checking `target_branch == default_br` before `is_force_reset` allowed `git checkout -B main HEAD`, `git switch -C main HEAD`, and `git checkout -B main` (while on a feature branch) to force-reset `main` without prompting.
- Checking only `git_dir == common_dir` misclassified submodules (`.git/modules/...`) as primary checkouts.

## What Didn't Work

- Checking standalone flag equality (`a in {"-b", "-B"}`) fails for clustered POSIX short options and attached values (`-cfeat`).
- Checking `has_start_point` alone missed `git checkout -B main` / `git switch -C main` resetting `main` to `HEAD` while checked out on a feature branch.

## Solution

1. Combine checkout inspection into one `git rev-parse --path-format=absolute --git-dir --git-common-dir --is-bare-repository --show-superproject-working-tree` call and bail out when bare, inside a superproject, or under `/.git/modules/`.
2. Parse short-flag clusters character-by-character across both `checkout` and `switch`, handling attached values (`-bname`, `-cname`, `-U3`), `-f`/`--force`, `-d`/`--detach`, and `--`.
3. Treat `checkout` with `-f`/`--force` or multi-positional `<tree-ish> <pathspec...>` (without `--`) as discard `"ask"` gates, and read `non_flags[1:]` in `preview_git_discard()`.
4. Gate `is_force_reset and target_branch == default_br and (has_start_point or cur_br != default_br)` before allowing `target_branch == default_br`.
5. Check `refs/remotes/origin/<target>` alongside `rev-parse <target>^{commit}` to catch DWIM remote-tracking checkouts.

## Why This Works

Parsing POSIX short-flag clusters and checking Git's DWIM/superproject semantics closes the gaps agents and users commonly hit in real repos while keeping linked-worktree branch switching and returning to `main` unprompted.

## Prevention

- Maintain subprocess regression tests in `config/plugins/rtk/tests/test_rtk_safe_hook.py` exercising real temporary Git repos, linked worktrees, remote-only refs, and submodules.

## References

0
