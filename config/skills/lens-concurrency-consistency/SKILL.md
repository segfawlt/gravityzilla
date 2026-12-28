---
name: lens-concurrency-consistency
description: "[lens:review] Audit concurrent actor interleavings, TOCTOU races, idempotency across retries, transaction and post-commit side-effect ordering, impossible domain states, and time/money invariants."
lens: review
disable-slash-command: true
---

# Concurrency & Consistency Review Lens

Find data corruption caused by overlapping actors, retried writes, broken transaction or commit ordering, impossible states, time/money drift, and incomplete lifecycle cleanup.

## When to Attach

- Writes that read, count, check limits, or `getOrCreate`/`findOrCreate`/`ensure` before mutating state.
- Endpoints, webhooks, queue workers, cron jobs, or AI/MCP tools handling retries, toggles, increments, balances, limits, invites, or external sends.
- Multi-write transactions, nested DB calls, locks, outbox rows, cache invalidations, broadcasts, or provider calls.
- Constructors, DTOs, deserializers, migrations, or legacy rows feeding state transitions.
- Date, billing period, timezone, currency, fee, discount, refund, or rounding logic.
- Account erasure, data reset, tenant deletion, soft deletion, provider disconnect, or retention cleanup.

## Candidate-Ledger Protocol

Log every suspected hazard in a numbered **Candidate Ledger** before concluding:

| # | Hazard & Site | Actor A / Actor B (or `[A, B]` Input) | Status | Proof (`file:line`) |
| --- | --- | --- | --- | --- |

- **Two-actor trace required:** For concurrency, idempotency, transaction, and post-commit candidates, write explicit steps for `Actor A` and `Actor B` (two tabs, double click, web + API, webhook + sync, two job retries, two cron nodes) and the step order that breaks state.
- **Two-item trace required:** For batch mutations, multi-row updates, or multi-consumer flows, trace a `[A, B]` input end-to-end.
- **Strict falsification:** Mark a candidate `FALSIFIED` only with exact `file:line` proof (unique index plus upsert, row lock, conditional `WHERE`, transactional outbox, invariant constructor, or verified cascade). A lock helper or policy module existing in the repo never falsifies a caller that skips it.
- **Honest evidence tags:** Tag surviving findings `Observed` (executed repro; note single-connection winner-then-loser tests prove branch contracts, not concurrent scheduling) or `Inferred` (exact `file:line` caller trace).
- **Priority order:** Rank money, limits, balances, access grants, invites, and irreversible sends first. Keep refactors separate from active defects; never lock a known defect as expected behavior.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Check-then-act / duplicate create | Count, limit, or existence lookup followed by insert | Single atomic statement: unique index plus upsert, or conditional `UPDATE ... WHERE` |
| Lost update / stale record | Two writers load full rows and overwrite all fields; long-lived UI/worker writes old snapshot | Update only changed fields, lock or version-check inside the writer, reload stored row in transaction |
| Duplicate work / lock order | Overlapping jobs/crons process one entity; two transactions lock rows in reversed order | Unique job key or conditional claim update; single documented lock order (usually by ID) |
| Retry / lost-response replay | Missing durable scoped key; fresh server UUID per attempt; payload-only key on repeatable action | Bind durable domain or client key to owner, tenant, operation, and payload; reconcile remote refs |
| Broken transaction boundary | Partial writes visible on error; swallowed inner error lets outer tx commit; child task uses another connection | Single atomic tx for coupled invariants; propagate errors/rollbacks; move slow waits outside lock |
| Side-effect vs. commit drift | Broadcast/cache bust/email/job fires before commit, survives rollback, or drops after commit; provider call holds tx | Outer owner runs effects post-commit, or write transactional outbox/job; call provider before tx with key |
| Impossible domain state | Nullable required key, raw input treated as verified fact, unchecked cast, legacy/migration nulls | Separate raw input from verified types; enforce cross-field invariants in constructors; recheck ownership under lock |
| Time / calendar drift | UTC date used as local day; hidden or DB clock (`CURRENT_DATE`/`now()`); calendar month for custom period; `+30`/`+365` | Route day/window logic through one clock owner; inject `as_of`; shift months and clamp; match bound types |
| Money type / rounding drift | Float math, missing currency/scale, wrong rounding point, confused gross vs. signed savings | Named integer minor units or exact decimals; carry currency when variable; test conservation invariants |
| Incomplete lifecycle cleanup | Indirect tenant rows, blobs, caches, or provider items survive; IDs vanish before async job runs; reset conflated with erasure | Trace transitive ownership; keep cleanup IDs until external completion; guard late webhooks and stale jobs |

## Deep Checks

For exhaustive search leads, edge-case traps, safe-refactor ordering, and verification recipes during subsystem audits or `/interrogate` seats, read [references/deep-checks.md](references/deep-checks.md).
