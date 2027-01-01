---
title: Override CARGO_TARGET_DIR for Parallel Worktrees Under Root Relative target-dir Config
category: platform-issues
module: .cargo/config.toml
tags: [cargo, worktrees, target-dir, parallel-builds, testing]
problem_type: environment-collision
date: 2027-01-02
---

# Override CARGO_TARGET_DIR for Parallel Worktrees Under Root Relative target-dir Config

## Problem

Running `cargo test` against a linked worktree under `.worktrees/<slug>` executed tests that existed only in a sibling worktree (`.worktrees/fix-composer-word-wrap`). It also triggered transient frame-budget failures in unrelated rendering tests.

## Symptoms

- Running `cargo test --workspace --quiet` inside `.worktrees/atomic-attachments` compiled cleanly, then reported 4 failures from tests absent in that worktree (`wrapped_lines_wraps_whole_words_and_tracks_cursor_boundaries` and `chat_composer_word_wraps_and_preserves_visual_selection`).
- Re-running with `--manifest-path .worktrees/atomic-attachments/Cargo.toml` from the repository root still hit `chat_composer_word_wraps_and_preserves_visual_selection` and a 15.101 ms spike in `rf5_perf_180x50_24_sessions_100_frames`.
- `git status` inside `.worktrees/atomic-attachments` showed none of those tests.

## What Didn't Work

- Using `cd .worktrees/<slug> && cargo test` failed when a command hook or root invocation resolved back to the primary checkout's shared target directory.
- Passing `--manifest-path` without `CARGO_TARGET_DIR` still resolved Cargo's `[build] target-dir = "target"` relative to the root workspace config in `.cargo/config.toml`, sharing binaries across concurrent worktrees.

## Solution

Pass an explicit absolute `CARGO_TARGET_DIR` inside the target worktree alongside `--manifest-path` on every `cargo clippy`, `cargo test`, and `cargo build` invocation:

```bash
CARGO_TARGET_DIR=/abs/path/.worktrees/<slug>/target \
  cargo test --manifest-path /abs/path/.worktrees/<slug>/Cargo.toml --workspace --quiet
```

Because the root `.gitignore` ignores `target/`, the worktree-local target directory stays untracked.

## Why This Works

`.cargo/config.toml` sets `[build] target-dir = "target"`. When another agent or command builds a sibling worktree against the same shared `target/` path, the compiled test binary can be overwritten between link and execution. `CARGO_TARGET_DIR` overrides `config.toml` and isolates each worktree's artifacts.

## Prevention

- Always specify both `CARGO_TARGET_DIR=<abs-worktree>/target` and `--manifest-path <abs-worktree>/Cargo.toml` when verifying code in `.worktrees/<slug>`.
- Suspect target-directory clobbering whenever `cargo test` reports test names absent from the current worktree.

## References

0
