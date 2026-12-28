---
name: lens-data-storage
description: "[lens:review] Audit zero-downtime migration and rolling-deploy schema safety, DB integrity constraints, N+1 and loop query amplification, pagination stability, and cache or daemon memory retention."
lens: review
disable-slash-command: true
---

# Data & Storage Review Lens

Audit schema migrations, rolling-deploy crossings, persisted invariants, read amplification, pagination stability, caches, and long-lived memory retention before merge or rollout.

## When to Attach

- Database DDL, schema migrations, backfills, foreign keys, unique/check constraints, or indexes.
- Changes crossing releases: columns, enums, job payloads, queue/worker names, cache shapes, messages, tokens, API fields, or feature flags.
- Maintenance or pruning jobs, retention cutoffs, or scheduled cleanup scans.
- Data loaders, ORM associations, serializers, loop queries, aggregates, rollups, GraphQL resolvers, or multi-owner overview builders.
- Offset/cursor/keyset pagination, in-process or shared caches, queues, buffers, or long-lived session state.

## Candidate-Ledger Protocol

Log every suspected schema, query, pagination, cache, or retention hazard in a numbered **Candidate Ledger** (`# | Hazard | Path / Scope | Status | Evidence`) before clearing any suspect.

- Mark an item `FALSIFIED` **only** with exact `file:line` proof from live callers, generated DDL, and engine semantics.
- Trace a 2-item `[A, B]` input end-to-end for batch preloads, N+1 loops, pagination ties across page boundaries, aggregate buckets, and multi-owner read flows (include 1-vs-N query counts when runnable).
- Compare full equivalence keys (actor, tenant, window, timezone, currency, flags, exclusions, freshness) before declaring two reads duplicate.
- Tag surviving findings `Observed` (executed repro, query capture, or isolated test) or `Inferred` (`file:line` caller/schema trace); separate query counts, plan costs, and wall-clock latency.
- Stay read-only during discovery: never run migrations, pruning jobs, write `EXPLAIN ANALYZE`, shared-cache flushes, or index drops.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Blocking DDL or table rewrite | Generated SQL lock mode, wait queue, FK validation, implicit commit, rewrite scan | Split into expand, online index build, `NOT VALID` + validate, batched backfill |
| Dual-version deploy break | Old code reading new data or new code reading old data across all release crossings | Add nullable/default, release reader before writer, remove legacy shape later |
| One-way rollback | Post-release writes unreadable by previous release | Split into staged releases; prove old-shape parsing with a fixture test |
| Missing DB integrity constraint | Synthetic violating row across all writers (nulls, collation, soft delete, cross-tenant FK) | Add DB unique/check/composite FK; keep app rules only for cross-row policies |
| Unsafe index removal or overlap | Exact duplicate vs prefix, predicate, sort direction, covering columns, reset stats | Keep unique/rare-job coverage; validate write cost and plan parity before drop |
| Runaway maintenance backlog | Eligible vs deleted rows/run, arrival rate, lock wait, terminal timestamp, cutoff | Align partial index and bounded batch cap to arrival rate without losing history |
| N+1 or lazy association loop | Query count growing with parent count `[A, B]`, chunked ID loads, unused tree branches | Join to-one relations; batch collections with parent-ID limit before hydration |
| Repeated read in one execution | Same call tree + equal equivalence key (actor, tenant, window, flags, freshness) | Load once at operation boundary and pass down; keep post-write/auth rereads |
| Multi-owner fan-out reload | Registry/builder calling owners that reload scope or scan once per item | Preload scope once; batch per-item scans into one CTE or grouped read |
| Non-sargable filter or bad plan | Function/cast on indexed column, implicit cast, `OR` arm, tiny-fixture plan assumption | Compare bare indexed column; inspect bound `EXPLAIN (ANALYZE, BUFFERS)` read |
| Missing query-count scaling guard | No test comparing 1 vs many items, empty input, and chunk boundary | Add scoped query-capture count delta test with result parity; avoid timing asserts |
| Per-period aggregate loop | Sum/count/group inside loop over periods/categories; global top-N dropping bucket winners | Single bounded grouped scan using period-owner boundaries and per-bucket limits |
| Overlapping or stranded rollup | Crash after durable write resuming from newest row skips deferred earlier rollups | Invalidate minimal affected range; checkpoint per window with idempotent retry |
| GraphQL / resolver overfetch | Multi-part payload built when resolved selection omits fields (aliases, fragments, `@skip`) | Gate optional reads on executor-resolved selection; keep auth/errors unconditional |
| Unstable pagination traversal | Missing tie-breaker, null sort gap, mismatched seek direction, skipped lookahead `+1` row | Total-order sort + matching seek predicate + reapplied filters; verify boundary ties |
| Cache stampede or stale restore | Missing key dimension, concurrent miss fan-out, in-flight read overwriting invalidation | Scope keys fully, isolate TTL/sweep tests, guard writes with version/generation |
| Unbounded memory retention | Unique-key growth, slice retaining large buffer, missing cancel/timeout/owner-exit purge | Bound capacity + TTL sweep + owner-exit cleanup; verify delta across equal batches |

## Exhaustive Reference

For exhaustive subsystem audits, search leads, boundary checks, and `/interrogate` seats, load [references/deep-checks.md](references/deep-checks.md).
