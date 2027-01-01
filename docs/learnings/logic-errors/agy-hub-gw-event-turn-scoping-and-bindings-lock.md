---
title: Guard Gemini Web Turn Events, Serialize Bindings Writes, and Clear Status Across Exits
category: logic-errors
module: crates/agy-hub/src/coordinator/pumps.rs
tags: [agy-hub, gemini-web, concurrency, lock-ordering, bindings, cancellation, status-chip, compaction]
problem_type: logic-error
date: 2027-01-02
---

# Guard Gemini Web Turn Events, Serialize Bindings Writes, and Clear Status Across Exits

## Problem

Raising SSE metadata and poll frequency for Gemini Web Tasks in `agy-hub` exposed lifecycle, concurrency, and error-handling gaps: late stream events could resurrect anchors or clobber newer bindings, concurrent binding writes raced on one temp file, non-object JSON poll replies settled early, and several exit paths left `gw_status` stuck or swallowed failure text.

## Symptoms

- Late `GwEvent::AnchorUpdated` or `GwEvent::BindingUpdated` messages emitted before cancellation could re-persist `external_run_anchor` on cancelled/archived sessions or overwrite a branching Turn 2 binding.
- Concurrent `save_chat_bindings_0600` calls truncated the shared `gemini-web-chats.tmp.<PID>` path and risked stale snapshots overwriting newer mutations.
- A `200 OK` status payload like `"not-an-object-oops"` passed `serde_json::from_slice::<Value>`, reset `errs = 0`, and exited polling as `Idle` without retrying.
- Cancelled, force-interrupted, archived, and pre-anchor boot-reset sessions kept rendering `[gw: ...]` chips, and non-quota failures dropped their error text instead of appending `"Gemini Web error: <err>"`.
- Reusing `is_terminal_failure_text` alone in `effective_compacted_through_msg_id` broke legacy detection of partial `"partial\n[compact cancelled]"` replies because `is_terminal_failure_text` checks exact trimmed equality.

## What Didn't Work

- Placing a `!still_active` cleanup block after `if !message_id.is_empty() && !ctx.is_prompt_still_active(...) { continue; }` inside `GwEvent::TurnCompleted` left the cleanup unreachable for every real turn.
- Checking `pending_action` with `!v.is_null()` treated `false` and `""` as active approval cards and halted polling early.
- Passing pre-cloned snapshots directly to `save_chat_bindings_0600` outside a write mutex allowed older snapshots to land after newer ones.

## Solution

1. **Scope `GwEvent` metadata events by `message_id`:**
   - Carry `message_id` on `GwEvent::{StatusUpdated, BindingUpdated, AnchorUpdated}` and drop events in `spawn_gw_pump` whenever `!message_id.is_empty() && !ctx.is_prompt_still_active(&sid, &message_id)`.
   - Gate `StatusUpdated` and `Some(anchor)` on `entry.lifecycle.is_active() && matches!(entry.phase, SessionPhase::Working | SessionPhase::WaitingInput)` under `meta_store.write()`.
2. **Serialize binding persistence (`BINDINGS_SAVE_LOCK` and `gw_bindings_persist_lock`):**
   - Guard `save_chat_bindings_0600` with a static mutex plus `tmp.<pid>.<seq>` unique temp suffixes.
   - Add `gw_bindings_persist_lock` to `SessionCoordinator` and route `pumps.rs`, `turns.rs`, `lifecycle.rs`, and `recovery.rs` through `AppContext::save_gw_bindings()`, which clones and writes inside that lock.
3. **Validate poll JSON shape and preserve streamed replies on max retries:**
   - Match `Ok(val) if val.is_object()` before resetting `errs` and `backoff_ms`, treat non-object JSON as a poll error, and check `pending_action` for object, `true`, or non-empty string.
   - On `MAX_CONSECUTIVE_POLL_ERRORS`, emit a warning toast and return `Idle` when `!was_remote_running && !streamed_text.trim().is_empty()`, otherwise `Failed`.
4. **Clear `gw_status` on every terminal/reset path and keep compaction substring matching:**
   - Clear `entry.gw_status = None` (and `external_run_anchor = None` where aborting/failing) in `TurnCompleted`, `finalize_gw_failure_locked` (both quota and non-quota), `cancel_turn_op`, `archive_session_op`, `patch_model_op` force-interrupt, `lib.rs` boot reset without anchor, and turn starts.
   - Append `"Gemini Web error: <err>"` and emit/persist the `gw-send-err:<sid>` toast inbox entry on non-quota failures, add `"Gemini Web error:"` to `is_terminal_failure_text`, and keep `&& !after.text.contains("[compact cancelled]")` in `effective_compacted_through_msg_id`.

## Why This Works

Binding every async provider event to `message_id` ensures stale frames from cancelled or superseded turns cannot mutate current session state. Serializing snapshot read-plus-write inside `gw_bindings_persist_lock` (strictly outside `MetaStore` and async locks) eliminates both temp-file corruption and out-of-order snapshot overwrites.

## Prevention

- Keep `GwEvent` tests covering stale post-cancel event rejection (`gw_stale_events_and_boot_reset_clear_status_and_anchor`), non-object `200 OK` status retries (`probe0_transient_502_retries_and_harvests_wave2`), and partial `"[compact cancelled]"` legacy compaction checks (`reverted_prompts_ordered_newest_first_across_revert_redo_and_branch`).
- Related protocol note: [agy-hub Gemini Web Tasks SSE Metadata, Post-SSE Polling, and Multi-Wave Harvesting](../integration-issues/agy-hub-gemini-web-sse-meta-and-wave2-harvest.md).
- Related compaction invariant: [Enforce irreversible compaction floor in .turns.json, skip dead /compact stubs, and sync margin before locking transcript](./agy-hub-compaction-floor-and-dead-compact-stubs.md).

## References

0
