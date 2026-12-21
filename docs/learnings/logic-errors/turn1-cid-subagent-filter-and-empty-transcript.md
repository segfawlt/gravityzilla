---
title: "Turn-1 CID Watchdog matching must filter subagents after epoch/cwd and tolerate missing transcripts"
category: logic-errors
module: pi/extensions/_shared/cid.ts
tags: [cid, watchdog, subagents, turn1, brain-dir, ephemeral-worker]
problem_type: logic-error
date: 2026-12-20
---

# Turn-1 CID Watchdog matching must filter subagents after epoch/cwd and tolerate missing transcripts

## Problem

`resolveTurn1CidFallback()` could match a newly spawned subagent or internal worker conversation instead of the user's primary Turn-1 Antigravity session, skewing live step counts in the sidebar and switcher. A naive fix calling `isEphemeralBrain()` on Watchdog matches also broke live Turn-1 sessions whose `transcript.jsonl` had not been flushed yet.

## Symptoms

- Turn-1 sessions showed wrong progress counts while a research subagent or `[AGY_INTERNAL_WORKER]` ran in the same workspace.
- Calling `isEphemeralBrain(existingBrainDir)` inside Watchdog Step 1 returned `null` for valid Turn-1 conversations whenever `<brainDir>/.system_generated/logs/transcript.jsonl` did not exist yet (for example when only `.system_generated/subagents/` or the Watchdog JSON existed).

## What Didn't Work

- Running `isSubagentBrain()` before checking `epoch < minEpochSec` and `cwd` scanned unrelated `brain/` directories for stale or other-project Watchdog files.
- Reusing `isEphemeralBrain()` directly in Step 1: `isEphemeralBrain()` returns `true` when `transcript.jsonl` is missing or empty, which is right for Step 2's directory fallback but wrong for Step 1 where Watchdog already proves the session is live.

## Solution

- In Step 1 of `resolveTurn1CidFallback()`, check `epoch < minEpochSec` and `cwd` before calling `isSubagentBrain()`.
- Filter `is_subagent === true`, non-empty `parent_cid`/`role`, `[AGY_INTERNAL_WORKER]`, `[Margin Topics Worker]`, `[Margin Outcome Worker]`, and `<parent>/.system_generated/subagents/<cid>.json`.
- Extract `isMarginWorkerBrain(brainDir)` (returns `false` when `transcript.jsonl` is missing or empty) for Step 1, while keeping `isEphemeralBrain(brainDir)` returning `true` for missing/empty transcripts in Step 2.

## Why This Works

Cheap `epoch`/`cwd` filtering keeps `brain/` directory scanning bounded to plausible Turn-1 candidates, and splitting `isMarginWorkerBrain()` from `isEphemeralBrain()` preserves accurate worker rejection without discarding brand-new Watchdog sessions before their first transcript write.

## Prevention

- Test `resolveTurn1CidFallback()` with both Watchdog subagent fields/worker prefixes and a valid `mainCid` whose `brain/<mainCid>` directory exists without `transcript.jsonl` yet.

## References

0
