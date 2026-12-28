# Data & Storage Deep Checks

Exhaustive search leads, boundary comparisons, edge-case traps, and verification recipes distilled for subsystem audits and `/interrogate` seats.

## 1. Schema Safety, Deploy Compatibility & Maintenance

### Migration safety (`migration-safety-audit`)
- Identify engine/version, migration runner transaction mode, generated SQL, affected table sizes, and traffic evidence without running migrations or taking locks.
- Per statement: record lock mode, acquisition wait, conflicting workload, hold duration, row scans or rewrites, FK validation, index builds, and implicit commits.
- Backfills: inspect batch-key stability, progress checkpoints, retry behavior, and concurrent writers; trace interruption after a partial batch and what a rerun overwrites across empty, large, and partial tables.
- Prefer staged DDL (online index build, separate constraint validation); check runner limits, partial failures, lock timeouts, and recovery. Separate reversible DDL from recoverable data and write an isolated rehearsal plan.

### Deploy compatibility (`deploy-compatibility-audit`)
- Detect deploy strategy (rolling, blue-green, stop-and-start, long-lived mobile/desktop/API clients) from release manifests and scripts; scan diff for schema, jobs, messages, caches, types, enums, tokens, flags, and API fields.
- Check every release crossing where old code meets new data or new code meets old data:
  - **Column:** add nullable/default, deploy, backfill, enforce; drop in a later release after readers stop.
  - **Enum/status:** ship reader first, writer second.
  - **Job arguments:** add optional keys; accept old shape until queues drain.
  - **Worker/queue name:** keep old name delegating for one release.
  - **Cached value:** version key or accept both shapes for one release.
  - **Published message:** add new shape; handle old shape for one release.
  - **Long-lived process state / open connection:** rebuild from source; never assume new shape.
  - **Session/token/signed payload:** accept old and new until old tokens expire.
  - **GraphQL/public API:** additive only; gate new behavior on client capabilities.
  - **Feature flag payload:** default missing keys in code before flag provider publishes them.
- Answer rollback explicitly: if previous release cannot read new writes, mark the change one-way and split into one PR per step. Prove job/message crossings with a test feeding the old shape to new code.

### Database integrity (`database-integrity-audit`)
- Start from a domain invariant; compare model, migrations, and live constraint validation status; list every writer (commands, imports, bulk operations, maintenance).
- Build a synthetic violating row or pair checking `NULL` semantics, collation, soft deletes, and tenant-scoped uniqueness (a single-column FK on record ID can still link across tenants).
- Trace concurrent writes, parent deletions, and conflict handling; separate DB-enforceable invariants from transaction/app rules; preserve deliberate snapshots, external refs, and historical exceptions; label existing bad data `unverified` without authorized reads.

### Index efficiency (`index-efficiency-audit`)
- Inventory every definition per table: key order, direction, expressions, predicates, uniqueness, included columns, collation, and index method; map constraints and query families.
- Compare exact duplicates vs leading prefixes (shorter can be cheaper; partial predicates, sort direction, covering columns, and uniqueness alter semantics); name one query the proposed survivor cannot serve.
- Check usage/size stats with observation window, reset timestamp, replica coverage, and rare reporting jobs; weigh reads against write amplification; zero recorded scans alone fail to justify removal; never drop or disable during discovery.

### Database maintenance (`database-maintenance-audit`)
- Record job/plugin, execution role, interval, batch limit, retention policy, and deployed vs installed version; verify actual predicates, terminal-state timestamps, queue filters, cutoff, and limit.
- Separate work/run, rows eligible vs removed, growth/interval, oldest eligible age, and overlapping retries; estimate whether capacity clears incoming work; separate lock wait, storage pressure, churn, and plan cost (p95 links need matching windows).
- Review valid indexes, partial predicates, stale stats, and write amp on matched empty vs backlogged distributions. Never run pruning jobs, mutate prod, or run write `EXPLAIN ANALYZE`; preserve dedup and support history.

## 2. Read Amplification, Plans & Budgets

### Preload & association loading (`preload-audit`)
- Search eager loads, lazy relation reads in loops/serializers, and explicit joins; trace helpers and nested loads from real callers; check already-loaded, refreshed, or mutated relations.
- Compare filters, selected columns, and soft deletes (a filtering join may still need a separate full-children read); flag unused branches, high fan-out, per-parent limits, and chunked ID batching.
- Measure 1 vs multiple parents (awaiting parallel loads, separating detached work). Compare to-one join hydration (`LEFT JOIN` for optional parents) vs collection row multiplication; apply parent-ID limits before hydrating collections. Verify parity on order, missing/multiple children, tenant exclusions, soft-deleted/hidden rows, currencies, totals, and pagination.

### Repeated reads (`repeated-read-audit`)
- Trace one entrypoint and one concrete branch (mutually exclusive paths are not duplicates). Record equivalence keys for each candidate pair: actor, tenant, accessible rows, calculation basis, period boundaries, today, horizon, currency/rates, flags, requested detail, exclusions, freshness, and hidden defaults.
- Shorter windows can miss rows; post-lock or post-write rereads may be mandatory. Share one prepared result within the operation (never process/global caches); extract shared query/normalization only when meanings match. Add a negative fixture proving distinct scopes or dates stay separate.

### Multi-owner reads (`multi-owner-read-audit`)
- Search registries (`sources`, `providers`, `sections`, `steps`), loops over them, and overview/summary/recap/dashboard/report builders. Build a fixture where every costly owner clears its early exit.
- Measure each owner alone vs whole operation by table; grow every row kind to detect N+1; inspect SQL text for constant counts hiding growing scans (`UNION ALL` arms, `LATERAL`, per-item `OR`).
- Classify: scope reload -> preload completely once; duplicate composition -> build once and pass down; per-item query -> batch and group in memory; per-item scan -> single CTE; different actor/date/horizon -> keep and document; access recheck -> keep. Read lazily; never mask repeats with caches or parallel tasks (holds more connections). Guard with scaling + single-shared-read tests and confirm reverting the fix fails the test.

### Runtime query tracing (`runtime-query-audit`)
- Start capture after fixture setup; tag request/connection; count awaited child tasks separately and note detached work. Group by call site and statement shape, separating exact repeats from same shape with different bindings.
- Compare bindings locally and output counts/durations with units only (never raw SQL, binds, or PII). Verify listener removal on both success and failure, reject runs missing expected events, and run a clean uninstrumented timing pass separately.

### Query plans (`query-plan-audit`)
- Start from measured expensive reads with original bound typed parameters. Check joins, tenant constraints, implicit casts, `OR` branches, and pagination; keep filters sargable (compare bare indexed columns, not wrapped functions/casts).
- Run plain `EXPLAIN` first. Use `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF)` only on bounded, side-effect-free local reads without locks or volatile functions; extract estimates, actual rows, loops, planning/execution ms, buffer hits/reads, and temp blocks. Compare warm caches, representative cardinality, prepared-query planning overhead, and index write cost (never infer index needs from tiny fixtures).

### Query budgets (`query-budget-audit`)
- Define counted boundary, read sources, fixed setup, and growth dimension (explain legitimate per-window txns or per-changed-row writes; exclude warm caches).
- Capture inside fixture-ready scope: compare 1 vs many distinct items, empty input, just above chunk boundaries, 1 vs 10 populated weeks on initial rollup, and retry-only budgets. Assert a derived ceiling or query delta plus result parity (constant count with missing rows fails); confirm the old path breaches the guard; keep wall-clock assertions out of count tests.

## 3. Aggregates, Incremental Work, Overfetch & Pagination

### Aggregate batching (`aggregate-batching-audit`)
- Search sums, counts, and grouped queries inside loops over months, weeks, or categories. Compare bounded grouped scan, conditional aggregates, or in-memory derivation over one bounded range (disjoint periods share a scan; overlapping intervals can put one row in multiple buckets).
- Use the period-boundary owner module (no naive calendar truncation for fiscal/fixed-day/business-day periods). Preserve endpoint inclusion, timezone, refunds, partial amounts, signs, exclusions, currency, and decimal precision; filter before aggregating and avoid many-side join multiplication.
- Preserve requested order, repeated keys, missing buckets, nulls, zeroes, ties, and per-bucket limits (global or truncated monthly top-N drops winners). Parity-test gaps, year boundary, reassigned record, refund, first/last eligible day, and empty request.

### Incremental computation (`incremental-computation-audit`)
- Search `backfill`, `rebuild`, `recompute`, `refresh`, `rollup`, `aggregate`, and `window`; trace range, checkpoint, and transaction boundaries through facade, worker, and persistence owner.
- Map affected inputs/periods for late, moved, or deleted rows (old and new positions, neighbors, custom boundaries, all affected years, config/auth/label/exclusion/fingerprint changes). Calculate overlap as reread rows, recomputed periods, unchanged writes, and SQL/window.
- Prove fingerprints cover every aggregate value (including amounts and full top-N, rather than membership alone). Simulate crashes after each durable write (resuming from newest persisted row strands deferred earlier rollups); keep bounded transactions, owner rechecks, and idempotent retries. Parity-test single build, split windows, replay, cross-year, emptied period, and second tenant.

### GraphQL / API overfetch (`graphql-overfetch-audit`)
- Compare real client documents with narrow selections through the real execution pipeline; map fields to resolvers, DTOs, batch loaders, and multi-part builders (dashboard, report, wizard).
- Inspect executor-resolved selections (aliases, repeated fields, named/inline fragments, unions, variable `@skip`/`@include`), never raw query text; fall back to full path if selection info is missing. Keep auth, validation, non-null propagation, errors, mutation effects, and hidden inputs unconditional. Verify authorized, denied, empty, alias, conditional fragment, and many-parent cases.

### Pagination (`pagination-audit`)
- Define traversal contract, page size, direction, and scope; trace filters, joins, sort order, limit, cursor encoding, and next-page flag. Require total order including deterministic tie-breakers and `NULL` placement.
- Match seek predicate to full sort order across differing directions and timestamp precision; reapply filters and tenant scope; ensure lookahead `+1` row is never skipped.
- Test bounded fixtures with ties spanning page boundaries (concatenated IDs equal full ordered list), zero rows, exact multiples, short final page, and backward traversal. Reason about concurrent inserts, deletes, and sort-key edits (cursors do not guarantee snapshots); measure deep-offset plans.

## 4. Caches & Memory Retention

### Cache efficiency (`cache-efficiency-audit`)
- Locate cache clients, in-process maps, fetch wrappers, TTL config, and invalidators; record owner, key dimensions (tenant, currency, locale, auth), negative entries, and invalidation path. Never read live values or flush shared caches.
- Isolate a private instance/namespace with injected clock and counted synthetic fetch (no shared invalidation subscription); clean up on failure or flag unisolatable cache as a proof gap.
- Test cold read, hit, exact-expiry read, invalidation, and synchronous sweep barrier. Hold the first fetch in a miss burst until waiters arrive, release with bounded timeout, count upstream loads, and verify stale in-flight reads cannot overwrite invalidated entries. Report requests, upstream loads, and cleanup separately; recommend coalescing only when concurrent identical misses are proven.

### Memory retention (`memory-retention-audit`)
- Identify retaining object, process, or cache, lifetime, key cardinality, and cleanup on cancel, timeout, disconnect, and owner exit; confirm deletion after expiry and check small slices pinning large backing buffers.
- Warm up paths first; run equal bounded synthetic batches against an idle control; sample pre-work, post-work, and post-cleanup, separating RSS, live heap, native buffers, and queue depth. Record restarts/reloads/noise; skip payload dumps, customer heaps, and forced GC in shared runtimes.
- Separate unique-key growth from same-key repeats (single sample or cold load proves nothing). Guard fixes with deterministic lifecycle assertions (e.g., removal after owner exit) instead of brittle absolute VM memory ceilings.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
