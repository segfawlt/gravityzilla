---
title: Reset turn-step output-token watermark when AcpSessionBound switches cid
category: logic-errors
module: crates/agy-hub/src/coordinator/pumps.rs
tags: [agy-hub, acp, telemetry, watermark, session-resume, output-tokens]
problem_type: logic-error
date: 2027-01-01
---

# Reset turn-step output-token watermark when AcpSessionBound switches cid

## Problem

Non-branching ACP fallback (`session/load` fails or diverges, then `session/new` binds a fresh `acp_session_id`) updated `meta.bind_acp_session_id` in `AcpSessionBound` without resetting the per-session turn-step watermark on `SessionRuntime`.

## Symptoms

After an ACP session silently fell back to a new conversation ID (`cid-2`), `transcript.jsonl` restarted at `step_index = 0`, yet `sync_session_margin_from_disk` retained `max(old_step, 0)` from `cid-1`. Live and persisted `TurnTelemetry.output_tokens` stayed suppressed until `cid-2` surpassed `cid-1`'s old step index while `unflushed_completed_turns` kept growing.

## What Didn't Work

Only resetting the watermark on explicit branching (`start_turn_timer(..., true)`) missed implicit fallbacks triggered inside `spawn_and_handshake` after `send_prompt_locked_inner` had already started the timer with `reset_watermark = false`.

## Solution

In `crates/agy-hub/src/coordinator/pumps.rs` (`AcpSessionBound`), capture `prev_cid` before calling `meta.bind_acp_session_id(&sid, Some(acp_session_id.clone()))`. When `bound && prev_cid.as_deref() != Some(acp_session_id.as_str())`, clear:

- `rt.watermark_seeded_cid = None`
- `rt.last_seen_turn_user_step = None`
- `rt.watermark_floor = None`
- `rt.active_turn_prev_user_step = None`
- `rt.unflushed_completed_turns = 0`
- `rt.active_turn_need_steps = 1`

## Why This Works

Step indices in Antigravity `transcript.jsonl` are local to a single `acp_session_id`. Clearing the watermark whenever the bound conversation ID changes guarantees `count_steps_after` compares `cid-2` steps only against `cid-2` baselines.

## Prevention

Treat `acp_session_id` identity as part of any cached transcript cursor or watermark; reset all derived step cursors inside the `bind_acp_session_id` transition handler whenever the ID changes.

## References

0
