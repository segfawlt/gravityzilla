---
title: Tokenless Planner Steps, Unchecked JSONL Lines, and Cross-Root DB Selection in agy-stats
category: logic-errors
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, ingestion, transcript, sqlite, deduplication, cache-write, side-question]
problem_type: logic-error
date: 2026-12-10
---

# Tokenless Planner Steps, Unchecked JSONL Lines, and Cross-Root DB Selection in agy-stats

## Problem

Four related ingestion gaps in `load_raw_telemetry()` and `_load_conv_db_tokens()` silently dropped valid telemetry, misclassified `/btw` side-question forks, and lost `cache_write` tokens or active DB rows when duplicates existed across Antigravity roots.

## Symptoms

- `410` real `PLANNER_RESPONSE` turns across Desktop (`90`) and CLI (`320`, including `custom-glm-5-3-flash`) were omitted completely because their JSONL lines lacked `input_tokens` and `output_tokens` fields even when carrying `tool_calls`, text output, or latency.
- A single truncated or corrupt JSON line inside `transcript.jsonl` raised `JSONDecodeError` inside the outer per-file `try/except Exception: pass` block, discarding every subsequent line in that session.
- `/btw` side-question forks with `trajectory_meta` type `22` (`source=1`) showed up as `"Untitled Session"` with `turns=0` whenever the prompt lacked the literal `"This is a side question"` prefix.
- Identical `<cid>.db` files synced or copied across multiple `~/.gemini/antigravity*` roots allowed a smaller copy to overwrite the fuller copy, `last_model` leaked across the `gen_metadata` query loop into the `steps` query loop, and DB reconciliation dropped `cache_write` tokens.

## Root Cause

1. Transcript parsing skipped any `PLANNER_RESPONSE` unless token counts were present, ignoring `tool_calls`, `content`, and error markers.
2. `json.loads(line)` ran unguarded inside the outer transcript `try/except` block instead of skipping malformed lines individually.
3. `_load_conv_db_tokens()` overwrote `db_paths_by_cid[cid]` in directory discovery order rather than keeping the largest SQLite file, carried `last_model` across unrelated table queries, and omitted `cache_write` from `_mu_event()` / `_merge_db_event()`.

## Solution

- Accept `PLANNER_RESPONSE` records that carry `tool_calls`, non-empty `content`, `duration_ms`, or error status in addition to token-bearing turns.
- Guard `json.loads(line)` per line with `try/except Exception: continue` so one bad JSONL row never aborts the rest of the transcript.
- Deduplicate `conversations/<cid>.db` across roots by largest `os.path.getsize`, reset `last_model = None` per `(kind, query)` loop, propagate `cache_write` through `_mu_event()` and DB reconciliation, and classify `trajectory_meta[0] == 22` sessions as `"Side question"`.

## Why This Works

Custom models and aborted tool turns frequently flush `PLANNER_RESPONSE` steps before usage metadata arrives, while mirrored roots and separate protobuf tables must stay isolated so smaller copies or prior query rows cannot corrupt newer records.

## Verification

Verified on live telemetry (`verify_agy_stats.py`) recovering all `320` `custom-glm-5-3-flash` steps and on synthetic unit fixtures containing corrupt JSONL lines, tokenless tool calls, and DB-only `cache_write` rows.

## References

0
