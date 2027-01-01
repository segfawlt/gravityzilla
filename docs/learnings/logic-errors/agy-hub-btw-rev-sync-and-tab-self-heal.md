---
title: Sync SessionUpsert on /btw Rev Bumps and Self-Heal Poisoned /btw Tabs
category: logic-errors
module: crates/agy-hub/src/coordinator/turns.rs
tags: [agy-hub, agy-tui, btw, rev-mismatch, sse, conversation-id]
problem_type: logic-error
date: 2027-01-02
---

# Sync SessionUpsert on /btw Rev Bumps and Self-Heal Poisoned /btw Tabs

## Problem

Sending a `/btw` follow-up failed with `404` or forced users to close and reopen the tab, and changing the model right after `/btw` failed with `409 Conflict: rev_mismatch`.

## Symptoms

- Closing or promoting the last `/btw` tab leaves `btw_tabs: []` and `active_btw_tab: None`, and closing `btw-1` leaves `["btw-2", "btw-3"]`. Unscoped terminal handlers sent hardcoded `"btw-1"` and hit `404`.
- Mid-stream `/btw` errors or live aborts kept the `conversation_id` saved at `init`, breaking follow-up turns until the user manually closed and recreated the tab.
- Every `/btw` mutation bumped `entry.rev` without emitting `HubPayload::SessionUpsert`, so client `summary.rev` drifted behind hub `entry.rev` and `PATCH /v1/sessions/{id}/model` returned `409 rev_mismatch`.

## What Didn't Work

Spawning `agy conversations clean --yes` from `Err` or `AbortTab` would violate the existing invariant checked by `multi_client_and_peers.rs` (`AbortTab` followed by `PromoteTab` asserts no `clean` invocation runs). Treating `PATCH /model` failures as locked also hid the stale revision root cause.

## Solution

- In `crates/agy-hub/src/coordinator/turns.rs`, emit `HubPayload::SessionUpsert` alongside `BtwUpdated` at every `/btw` `entry.rev` bump site (`spawn_live_btw_turn`, `PromoteTab`, and `btw_action_op` when `dirty` is true).
- In `btw_action_op` (`Prompt`), resolve `tab_id` against existing tabs, then valid `active_btw_tab`, then `btw_tabs[0]`, and auto-create `btw-{idx}` using `rt.next_btw_idx.max(1)` when `btw_tabs` is empty.
- Clear `tab.conversation_id = None` in memory (without setting `clean_cid`) when a `/btw` CLI turn returns `Err` or when `AbortTab` kills a live child (`kill_pid.is_some()`).
- In `crates/agy-tui`, filter all `/btw` tab lookups to `d.summary.id == sid` via `resolved_active_btw_tab_id`, restore failed prompts into `btw_editor` or `btw_drafts`, and retry once on `409 rev_mismatch` or legacy-hub `404`.

## Why This Works

Clients rely on `SessionUpsert` to keep `summary.rev` aligned with hub `entry.rev` for CAS endpoints. Clearing `conversation_id` in memory forces the next turn to start fresh with `<side_chat_history>` embedded while keeping `AbortTab` free of `clean` subprocesses. Auto-resolving or creating tabs on the hub prevents stale-tab `404` errors across both new and older clients.

## Prevention

Keep `btw_auto_creates_resolves_stale_syncs_rev_and_clears_poisoned_cid` in `crates/agy-hub/tests/multi_client_and_peers.rs`, `btw_tab_resolution_scopes_to_viewed_session_falls_back_and_restores_failed_prompt` in `crates/agy-tui/src/app_tests.rs`, and `btw_close_prompt_then_patch_model_and_client_retry_recovery_e2e` in `crates/agy-tui/tests/live_hub_e2e.rs`. In mock CLI tests matching prompt directives, check only the last line because post-failure prompts embed `<side_chat_history>`.

## References

0
