---
title: Diagnostics Hook Must Keep Pending and Unfixed Alerts Across Queued User Input Before Stop
category: logic-errors
module: bin/agy-diagnostics
tags: [diagnostics, pre-invocation, stop-hook, queued-turns, state-machine]
problem_type: logic-error
date: 2026-12-26
---

# Diagnostics Hook Must Keep Pending and Unfixed Alerts Across Queued User Input Before Stop

## Problem

In `bin/agy-diagnostics`, `cmd_pre_invocation_hook` cleared both `pending_inject` and `active_unfixed` whenever `lastUserInput` changed, even when the previous turn had never reached `cmd_stop_hook`.

## Symptoms

- When a user sent a queued follow-up message after an edit introduced a syntax error and before `stop-hook` ran, both the one-shot ephemeral injection and the stop-hook safety net for that broken file were wiped silently.
- Applying the same guard inside `cmd_stop_hook` would instead break Turn-4 direct-stop suppression where `lastUserInput` changes and hits `stop-hook` without calling `pre-invocation-hook`.

## What Didn't Work

- Clearing only `pending_inject` while still unconditionally clearing `active_unfixed` dropped stop-hook protection for already-injected unfixed files from the interrupted turn.
- Replacing both `cmd_pre_invocation_hook` and `cmd_stop_hook` via an unanchored text edit changed `cmd_stop_hook` unintentionally.

## Solution

- In `cmd_pre_invocation_hook` only, capture `prev_stops = int(pend.get("stop_continuations", 0))` before resetting `stop_continuations = 0`, and clear `active_unfixed` and `pending_inject` only when `prev_user_in and prev_stops > 0`.
- Leave `cmd_stop_hook` clearing unconditionally when `lastUserInput` changes so unrelated subsequent turns that jump straight to Stop stay suppressed.

## Why This Works

`prev_stops == 0` distinguishes an interrupted in-flight turn (queued user follow-up before Stop ever ran) from a fresh turn after the previous turn already received its Stop-hook chance (`prev_stops > 0`).

## Prevention

- Keep both `test_cross_turn_unedited_stop_block_suppression` and `test_queued_user_input_preserves_pending_inject_before_stop` in `config/plugins/diagnostics/tests/test_diagnostics.py`.

## References

0
