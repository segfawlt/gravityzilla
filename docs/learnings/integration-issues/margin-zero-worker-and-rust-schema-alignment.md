---
title: Margin Zero-Worker Deterministic State and Rust Overview Schema/Path Alignment
category: integration-issues
module: config/plugins/margin, crates/agy-core/src/margin.rs
tags: [margin, overview, rust, agy-core, topics, outcome, oauth-quota, security]
problem_type: integration-issue
date: 2026-12-26
---

# Margin Zero-Worker Deterministic State and Rust Overview Schema/Path Alignment

## Problem

Margin spawned two detached headless `agy --mode plan --print` workers per work turn (`topics-worker.mjs` and `outcome-worker.mjs`) purely to format sidebar labels, while `crates/agy-core/src/margin.rs` expected nested outcome JSON and legacy state paths that the active plugins never wrote.

## Symptoms

- Every work turn spawned extra headless `agy` processes (~17k prompt tokens each) and ran SQLite `DELETE` cleanup against `conversation_summaries.db`.
- `margin.rs` silently collapsed flat `outcome.json` (`{"kind":"blocked",...}`) into `kind: "done", mark: "✓"`, ignored `topics.json.ask`, and missed `~/.agents/{diagnostics/pending,watchdog/sessions}` and `.system_generated/logs/transcript.jsonl`.
- Reading `transcript.jsonl` with a 2 MiB full-file cap dropped all tool usage once a multi-turn transcript exceeded 2 MiB.
- Early `handleCall` writes before a new turn's `USER_INPUT` row flushed clobbered the prior turn's topic when `lastUserStep === prevAskUserStep`.

## What Didn't Work

- Letting `spawnOutcomeWorker` write deterministically before checking `(prev.userStep, prev.finalStep)` caused repeated rewrites on polls.
- Comparing raw `freshWants` against clamped `prev.ask` (60-character limit) caused endless freshness mismatches.

## Solution

- Export `normalizeTopicText` and `upsertDeterministicTopics` from `topics.mjs`; update `topics.json` synchronously in `mcp/server.mjs` only when `AGY_MARGIN_NO_TOPICS_WORKER !== '1'` and `AGY_MARGIN_LLM_WORKERS !== '1'`, passing `prevAnswered` so unflushed follow-up turns append instead of overwriting the previous topic.
- Default `topics-worker.mjs` and `outcome-worker.mjs` to deterministic updates (`buildHeuristicOutcome` + `mergeOutcome`) behind an opt-in `AGY_MARGIN_LLM_WORKERS=1` flag, placing `(userStep, finalStep)` idempotency checks ahead of deterministic writes.
- Add `read_regular_file_tail_nofollow` in `crates/agy-core/src/security.rs` (preserving `O_NOFOLLOW` guarantees) and update `crates/agy-core/src/margin.rs` to parse flat `outcome.json`, `topics.json.ask`, `.system_generated/logs/transcript.jsonl` tool calls, `.agents/diagnostics/pending` (`active_unfixed`), `.agents/watchdog/sessions`, and `~/.gemini/config/config.json` `plugins.playwright.enabled`.

## Why This Works

The deterministic heuristic already enforces hard execution evidence (`verifyState`, `askedQuestion`) with zero model latency or SQLite contention. Aligning the Rust reader with real producer paths and tail-bounded `O_NOFOLLOW` reads restores accurate Overview status even on long transcripts.

## Prevention

- Keep tests in `config/plugins/margin/tests/margin.test.mjs` covering synchronous zero-worker `topics.json` and `outcome.json` writes, and unit tests in `crates/agy-core/src/margin.rs` asserting flat `blocked` outcomes keep `mark: "✗"` and `.agents/*` state files parse cleanly.

## References

0
