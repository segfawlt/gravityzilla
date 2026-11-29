---
title: Forked Antigravity Sessions Double-Count Parent DB Tokens Without Cross-DB Deduplication
category: logic-errors
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, sqlite, deduplication, forks, reconciliation]
problem_type: logic-error
date: 2026-11-30
---

# Forked Antigravity Sessions Double-Count Parent DB Tokens Without Cross-DB Deduplication

## Problem

`_load_conv_db_tokens()` in `config/plugins/stats/bin/agy-stats` deduplicated `gen_metadata` and `steps` token events inside each conversation SQLite database independently, never across databases. When a user forks a session, Antigravity copies the parent's historical `gen_metadata` and `steps` protobuf rows (keeping identical `response_id`, `provider_msg_id`, and `message_id` keys) into the new child `.db` file.

## Symptoms

- In a 5-hour window, two forked sessions (`771ba56d`, `83875285`) copied `58` historical response IDs from parent `bba36390` (`+10.74M` phantom tokens), while `6,918` duplicate events inflated all-time DB totals from `17,224` unique events (`3.09B` tokens) to `24,002` events (`4.20B` tokens).
- Transcript reconciliation (`_scale_request_bucket`) scaled the child's few new transcript turns up to match the copied parent DB total (for example, `1.06M` tokens across 4 turns scaled to `11.50M` tokens).

## What Didn't Work

Per-conversation deduplication (`_dedup_db_events`) only removes retry/step duplicates inside a single `.db` file and cannot see that the same `response:` key already exists in an older conversation `.db`.

## Solution

Split `_load_conv_db_tokens()` into two passes:

1. Parse and per-DB deduplicate every conversation `.db`, recording `owner_ts = traj_ts or earliest_event_ts or mtime_ms`.
2. Sort parsed DBs ascending by `(owner_ts, cid)` so the original parent conversation is processed first, and skip any event whose non-synthetic identity key (`response:`, `provider:`, `message:`) already appeared in `global_seen_ids`.

## Why This Works

Sorting by creation timestamp (`trajectory_metadata_blob` timestamp) assigns every shared response ID deterministically to the original session that generated it, leaving each forked child `.db` with only its newly generated turns.

## Prevention

Track `cross_db_dups` in `reconciliation` metadata and verify that forked child sessions with minimal transcripts are no longer scaled up by parent token history.

## References

0
