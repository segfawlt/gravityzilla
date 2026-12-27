---
title: RTK Subshell cwd Propagation, Submodule Worktree Roots, and Unquoted Listing Passthrough
category: logic-errors
module: config/plugins/rtk/scripts/rtk-safe-hook.py
tags: [rtk, pre-tool-hook, bash-c, submodule, worktree, shell-parsing]
problem_type: logic-error
date: 2026-12-26
---

# RTK Subshell cwd Propagation, Submodule Worktree Roots, and Unquoted Listing Passthrough

## Problem

Three gaps in `rtk-safe-hook.py` caused false denials, missed subshell escapes, and wasted retry turns on directory listings:

1. `check_non_git_segment` passed `Path.cwd()` instead of the tracked segment `cwd` into `bash -c` recursion.
2. `git worktree add` inside a submodule checked only the submodule root instead of the superproject's `.worktrees/` directory (including index-less `.git/modules/` layouts).
3. Condensing `ls`, `find`, and `tree` hid exact paths and drove 427 `rtk bypass`/`recall` recovery commands across 675 transcripts.

## Symptoms

- `cd <repo> && bash -c "git worktree add ../outside main"` evaluated against the hook process directory rather than `<repo>`.
- Creating a submodule worktree under `<superproject>/.worktrees/<slug>` was denied.
- A naive regex stripping `rtk ls` from `overwrite.CommandLine` risked mutating `; rtk ls` inside quoted commit messages or heredocs.

## What Didn't Work

- Relying only on `git rev-parse --show-superproject-working-tree` fails when a submodule directory points into `<repo>/.git/modules/<name>` without a registered superproject index entry.
- Using `re.sub` on the whole `CommandLine` string hits quoted text and heredoc bodies.

## Solution

- Pass the tracked segment `cwd` into `check_non_git_segment(argv, cwd)` and `evaluate_command(argv[idx + 1], cwd)`.
- Allow `git worktree add` targets under `.worktrees/` of the primary repo root, `--show-superproject-working-tree`, the `.git` ancestor of any `/.git/modules/` `git-common-dir`, or `initial_cwd`.
- Exclude `ls`, `find`, and `tree` in `config.toml` and `PASSTHROUGH_VERBS`, and strip `rtk ` prefixes in mixed commands using a quote- and heredoc-aware segment-start scanner (`_strip_rtk_listing_rewrites`).

## Why This Works

Tracking `cwd` through `bash -c` preserves relative-path checks, checking all superproject roots respects Antigravity's workspace sandbox for submodules, and skipping quotes/heredocs prevents rewriting command payloads such as commit messages.

## Prevention

- Keep regression tests in `config/plugins/rtk/tests/test_rtk_safe_hook.py` covering `cd <repo> && bash -c "git worktree add ../outside main"` (`deny`), submodule worktrees inside superproject `.worktrees/` (`allow`), `ls -la` / `find . -maxdepth 2` passthrough (no `overwrite`), and quoted `git commit -m "fix; rtk ls"`.

## References

0
