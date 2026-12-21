---
title: "Pi step progress parity and outcome.json cache invalidation across overview and brain-worker"
category: logic-errors
module: pi/extensions/_shared/brain-worker.mjs
tags: [pi-extensions, margin, brain-worker, step-progress, outcome, cache-invalidation, compaction]
problem_type: logic-error
date: 2026-12-20
last_updated: 2026-12-21
---

# Pi Step Progress Parity and `outcome.json` Cache Invalidation Across Overview and Brain Worker

## Problem

When a turn finishes without a final `update_steps` call, Margin Overview (`pi/extensions/_shared/agy-brain/overview.mjs`) promoted remaining active steps to `completed` once `outcome.json` settled to a non-blocking verdict (`clear` or `caveats`). Two sibling readers did not apply the same rule: `handlePollSessionsProgress` in `pi/extensions/_shared/brain-worker.mjs` (backing the left sessions sidebar and switcher) and the `previous.steps` preview in `buildOverview` (shown during `/compact` or taskless follow-ups). In addition, `progressResultCache` in `brain-worker.mjs` fingerprinted only `transcript.jsonl` and `intent.json`, ignoring `outcome.json` updates written after the reply ended.

## Symptoms

- The right Margin Overview showed `3/3 steps` after `outcome.json` settled, while the left `session-mux` sidebar and switcher stayed stuck at `2/3`.
- Running `/compact` logged a new explicit user prompt with no planner response, placing `buildOverview` into `planning` and reverting `previous.steps` back to raw `2/3` (`completed, completed, in_progress`).
- Even when `outcome.json` changed from `needs_input` to `caveats` or `clear`, `pollSessionsProgress` returned the stale cached `2/3` count because neither `transcript.jsonl` nor `intent.json` changed.

## What Didn't Work

- Unconditionally promoting all steps to `completed` on `status === "done"` in `brain-worker.mjs`: this violates the guardrail documented in [Zero-Tool-Call Turn Completion Must Not Force Plan Steps Done](./margin-zero-tool-done-false-green-steps.md), hiding paused questions (`needs_input`) and failed checks (`blocked`).
- Relying only on `stored.steps` without verifying the turn step index: after a new turn or compaction, `stored.steps` can belong to a different turn than `prevTurnRows`.

## Solution

1. **Expose `prevUserStep` in `summarize()`** (`pi/extensions/_shared/agy-brain/transcript.mjs`) alongside `userStep`, `prevTurnDone`, and `prevTurnRows`.
2. **Extract shared `resolveTurnOutcome` and `finalizeTurnSteps` helpers** (`pi/extensions/_shared/agy-brain/overview.mjs`) and reuse them for live turns in `buildOverview`, `previous.steps` in `buildOverview` (checking `prevStepsMatchPrevTurn` before promoting `stored.steps`), and `handlePollSessionsProgress` in `pi/extensions/_shared/brain-worker.mjs`.
3. **Include `outcomePath(brainDir)` in `progressResultCache` fingerprints** in `brain-worker.mjs`, while keeping builtin helper fallbacks for custom `PI_AGY_MARGIN_LIB` overrides.
4. **Guard against busy and aborted turns** in `brain-worker.mjs` (`!isBusy && tail.lastStopReason !== "aborted" && summary?.status === "done"` for current turns; `!isBusy && Boolean(summary?.prevTurnDone)` for previous turns).
5. **Decouple `latestTurnOutcome` from step finalization** in `brain-worker.mjs`: always resolve `latestTurnOutcome` from `summary.turnRows` when `latestTurnDone`, even on 0-step turns or when `stepsFromPrevTurn` is `true`, so 0-step questions still report `outcomeKind: "needs_input"`.
6. **Gate `activeStepText` on `!prog.stepsFromPrevTurn`** in sidebar detail views so 0-step follow-up turns do not display stale interrupted prior-turn step titles when settled.
7. **Fingerprint `topics.json` and diagnostics** (`state.json` plus `pending/<cid>.json`) inside `progressResultCache`, keeping a `builtinReadTopicsState` fallback when `PI_AGY_MARGIN_LIB` points to an older override.

## Why This Works

Sharing `resolveTurnOutcome` and `finalizeTurnSteps` guarantees that the right overview, left sessions sidebar, switcher, and post-compaction `previous.steps` preview all compute the same completion state from the same evidence. Fingerprinting `outcome.json` ensures cached progress results invalidate as soon as the asynchronous outcome worker settles, without changing `formatPill()` suppression for taskless follow-ups.

## Prevention

- In `pi/extensions/_shared/tests/shared.test.mjs`, verify that `buildOverview` and `BrainWorkerClient.pollSessionsProgress` stay at `2/3` on `**Next:**` (`needs_input`), flip to `3/3` after writing `outcome.json` (`caveats`) without modifying `transcript.jsonl`, keep `isBusy` and `aborted` sessions at `2/3`, promote `previous.steps` after `/compact` when the prior turn settled to `caveats`, and leave `previous.steps` at `2/3` when the prior turn settled to `needs_input`.
- In `pi/extensions/session-mux/tests/session-mux.test.mjs`, keep explicit `needs_input` reply text on partial-step fixtures (`cidPartial`, `cids.part3`) so the guardrail stays tested alongside auto-completed turns (`cidAutoDone`).
- Verify 0-step `needs_input` turns, stale `stepsFromPrevTurn` `activeStepText` suppression, and `topics.json`/diagnostics cache invalidation in `session-mux.test.mjs`.

See also: [Zero-Tool-Call Turn Completion Must Not Force Plan Steps Done](./margin-zero-tool-done-false-green-steps.md), [OpenedSessionsSidebar Misses Post-Turn Progress Updates Under rename-Only Heartbeat Watching](../integration-issues/session-mux-sidebar-utimes-watcher-settle-poll.md), and [Multi-line Pi Sidebar Cards Require Single-Line Sanitization, Group-Branch Cache Hashing, and Line-1 Close Hitboxes](./pi-multiline-sidebar-cache-newline-and-hitbox-invariants.md).

## References

0
