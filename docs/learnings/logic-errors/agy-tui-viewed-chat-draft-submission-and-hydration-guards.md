---
title: ViewedChat Draft state needs submission_id, hydration cancel, modal-safe fallback, and board_only ordering
category: logic-errors
module: crates/agy-tui/src/state/view.rs
tags: [agy-tui, state-machine, drafts, concurrency, hydration, sse, board-only]
problem_type: logic-error
date: 2026-12-30
---

# ViewedChat Draft state needs submission_id, hydration cancel, modal-safe fallback, and board_only ordering

## Problem

Lazy blank-chat drafts ("draft until Send") must coexist with background SSE events, in-flight detail hydration, in-flight `CreateSessionAndSend` requests, open modals, older un-restarted `agy-hub` daemons, and `--board` mode.

## Symptoms

- Reusing `viewed_session_id = None` for blank drafts lets `apply_bootstrap` and `apply_envelope` auto-select the first active session whenever background SSE arrives.
- Calling `open_draft_session_in_cwd` on last-session remove/archive unconditionally cleared `app.modal` (closing `AppModal::Usage` in tests) and exited `fullscreen_board`.
- Setting `app.view.board_only = true` after `apply_bootstrap(boot)` in `main.rs` let 0-session startup open a hidden `ViewedChat::Draft` inside a `--board` client.
- Without cancelling `hydrating_session` when opening a Draft (and checking `app.view.is_draft()` inside `apply_session_detail`), an in-flight `LoadSessionDetail` for the previous session overwrote the active Draft and fired `MarkRead`.
- Without a monotonic `submission_id` on `DraftSession`, switching drafts or clearing `submitting` via `Alt+O` / `/close` allowed a stale `CreateSessionAndSend` failure to overwrite `viewed_chat` and prepend old attachments, or allowed a stale completion to hijack the view.
- In the older-hub fallback, ignoring `patch_model_cas` errors silently downgraded `mode`/`desired_effort`, and stale `get_session_detail` fallback could overwrite newer SSE summaries if `ReplicaStore::update_summary` did not guard `rev`.

## What Didn't Work

- Using a boolean `is_draft` or `PendingFolderDraft` side-channel alongside `viewed_session_id: Option<SessionId>` allows illegal combinations and leaves stale-response hijacks open.
- Relying on `submitting: bool` alone breaks when a user navigates to a second draft or edits folder/worktree while the first request is in flight.

## Solution

- Replace `viewed_session_id: Option<SessionId>` with `ViewedChat::{None, Session(SessionId), Draft(DraftSession)}` plus `last_viewed_session_id: Option<SessionId>`, removing `PendingFolderDraft` and its shims (see also [agy-hub-switch-away-reap-and-attachment-drafts.md](./agy-hub-switch-away-reap-and-attachment-drafts.md)).
- Store monotonic `submission_id: Option<u64>` (`is_submitting()`) on `DraftSession`; gate both `complete_draft_submission` and `restore_failed_draft_send` on matching `Some(submission_id)` so stale completions only update `replica` and stale failures never clobber another chat.
- Call `app.replica.cancel_hydration()` in `open_draft_session_in_cwd`, return early in `apply_session_detail` when `app.view.is_draft()`, and filter `scroll_by` (`AppModal::Topics`) by `viewed_session_id()`.
- Extract `build_draft_session` so background `apply_bootstrap` / `SessionRemoved` / archived transitions call `app.view.open_draft_chat(...)` without closing open modals; capture `removed_cwd_hint` before `replica.apply_envelope` removes the session.
- Set `board_only` and `fullscreen_board` before `apply_bootstrap` in `main.rs`.
- In `main.rs` older-hub fallback, abort and delete the empty session if `patch_model_cas` fails, surface `delete_session_cas_sync` errors, and guard `ReplicaStore::update_summary` against `summary.rev < existing.rev`.
- Route `km.close_session` and `km.delete_session` to `close_active_draft` on Draft, and require `Some(parent_id)` on fork `f` in both sidebar and switcher.

## Why This Works

Explicit state variants make impossible states unrepresentable, `submission_id` correlates async create-and-send results with the exact draft that initiated them, and separating user-initiated draft opens from background 0-session fallbacks preserves modal and board invariants.

## Prevention

- Keep regression checks in `crates/agy-tui/src/app_tests.rs` covering SSE/bootstrap draft stability, `submission_id` mismatch rejection, in-flight `LoadSessionDetail` ignored on Draft, `km.close_session` / fork `f` on Draft, `HomeDirGuard` choices 1/2/3, 0-session startup, `board_only` isolation, and `rf3_usage_modal_clamps_on_session_remove_archive_and_supports_page_keys`.

## References

0
