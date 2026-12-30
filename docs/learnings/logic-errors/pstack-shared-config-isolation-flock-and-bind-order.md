---
title: Shared pstack config isolation, advisory flock, strict parsing, and fresh bind ordering
category: logic-errors
module: bin/agy-pstack, crates/agy-core/src/pstack.rs, crates/agy-hub/src/coordinator/pumps.rs
tags: [pstack, poteto-mode, flock, concurrency, config, acp, session-isolation]
problem_type: logic-error
date: 2026-12-31
---

# Shared `pstack` Config Isolation, Advisory `flock`, Strict Parsing, and Fresh Bind Ordering

## Problem

Both `bin/agy-pstack` (Python) and `crates/agy-core/src/pstack.rs` / `crates/agy-hub` (Rust) read and mutate `~/.config/agy-pstack/config.json`. Four subtle cross-process invariants broke when wiring opt-in `/poteto-mode` into `agy-hub` and `agy-tui`.

## Symptoms

- Turning global `/pstack on` caused `read_session_poteto_mode()` to return `Some(true)` for unset sessions, which promoted permanent `sessions[cid].enabled = true` locks that survived `/pstack off`.
- Concurrent updates from Python hooks and `agy-hub` lost sibling session toggles or pinned lenses because atomic temp-file rename prevented torn JSON without serializing read-modify-write cycles.
- Unreadable, oversized (`>256 KiB`), symlinked, or transiently corrupt `config.json` files fell back to empty defaults on write and wiped pinned lenses and sibling sessions.
- Toggling `/poteto-mode off` while `session/new` was still in flight reverted to `ON` once `AcpSessionBound` fired because `acp_worker.rs` wrote stale `init.poteto_mode == true` before binding completed.
- Running `/poteto-mode clear` deleted the entire `sessions[cid]` object instead of only `"enabled"`, erasing per-session pinned `lenses`.

## What Didn't Work

- Using atomic `os.replace` / `fs::rename` alone left cross-process lost-update races between sessions `[A, B]`.
- Returning `Some(true)` from `read_session_poteto_mode()` whenever the top-level `"enabled"` flag was `true` conflated global defaults with per-session overrides.
- Checking only `read_session_poteto_mode() == Some(false)` during `sync_session_margin_from_disk` left stale `entry.poteto_mode = true` after `/pstack session clear` or `/pstack off`.

## Solution

- Keep `read_session_poteto_mode_at(home, cfg_dir, cid)` scoped strictly to `sessions[cid]["enabled"]`, returning `None` when unset even when top-level `"enabled"` is `true`.
- Wrap every read-modify-write cycle in an advisory exclusive `flock` on `.config.lock` (`fcntl.flock` in Python and `libc::flock` in Rust to preserve Rust 1.85 compatibility), refusing symlinks on the directory, lock file, and config file.
- Separate `ENOENT` (safe default initialization) from read, size, symlink, or JSON parse failures, failing closed without overwriting existing files.
- On fresh (`!reloaded`) `AcpSessionBound` events in `crates/agy-hub/src/coordinator/pumps.rs`, treat `meta_store`'s `entry.poteto_mode` as authoritative and clear disk state back to `false` if the user toggled off mid-handshake.
- Pop only `"enabled"` on `session clear`, dropping `sessions[cid]` only when no `"lenses"` remain, and clear `.system_generated/margin/pstack.json` plus `.pstack_hook_state.json` on both ON and OFF transitions.

## Why This Works

Separating global defaults from per-session overrides prevents sync loops from turning global state into sticky per-session mutations. Combining `flock`, strict read-error handling, and authoritative `meta_store` reconciliation guarantees concurrent Python and Rust writers preserve sibling state and honor the user's latest toggle.

## Prevention

- Keep unit tests in `crates/agy-core/src/pstack.rs` verifying that global `enabled: true` returns `None` for unset sibling sessions and that corrupt `config.json` fails without overwriting bytes.
- Keep unit tests in `crates/agy-hub/src/tests.rs` asserting sibling isolation with explicit `ctx.pstack_home` injection (no `unsafe` env mutation in parallel tests) and in `config/plugins/pstack/tests/test_pstack.py` asserting `clear` preserves session `lenses`.

## References

0
