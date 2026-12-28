# Concurrency & Consistency — Deep Checks

Exhaustive search leads, boundary checks, safe-refactor rules, and verification recipes for subsystem audits and `/interrogate` seats. Report findings first; edit code only when authorized.

## 1. Concurrent Writers & Lock Discipline

- **Search leads:** read-then-write on the same row; count, limit, or existence check before insert; functions named `getOrCreate`, `findOrCreate`, or `ensure`; existing locks, upserts, version columns, and bulk conditional updates; unique indexes and unique job keys; long-lived pages or workers holding records loaded earlier.
- **Six race shapes:**
  - *Check then act:* count/limit/exists followed by insert → unique index plus upsert, or conditional `UPDATE ... WHERE`.
  - *Lost update:* two writers load and write every column → patch changed fields only, or row-lock/version-check in the deciding transaction.
  - *Stale record:* write derived from a record fetched before the writer → reload inside the deciding transaction.
  - *Duplicate work:* two workers or cron nodes claim one entity → unique job key or conditional claim update that exactly one actor wins.
  - *Lock order:* two transactions lock the same rows in opposite orders → enforce one order (usually ascending ID).
  - *Read during write:* reader observes half of a two-write step → wrap the full step in one transaction.
- **Escalation ladder:** Prefer a database constraint over a lock, and a lock over a single serialized process. Never serialize through a process or advisory lock what one SQL statement decides.
- **Verification recipe:** Prove each atomic race fix on one database connection by running both branches sequentially (winner, then loser) without sleeps or flaky second connections, unless the repo supplies a real concurrency harness. Label sequential branch replays `Observed` and code-traced concurrent interleavings `Inferred`.

## 2. Idempotency & Retry Safety

- **Inventory from both ends:** Pair entry points that create, add, apply, toggle, publish, send, or import with DB writes, increments, job inserts, and existing unique indexes/predicates (inspect NULL handling and soft-delete filters). Missing protection in one layer can still be covered by an owning caller.
- **Identity rules:** Record what counts as one command, who may retry it, and its lifetime. Bind client or domain identity to owner, tenant, operation, and payload. Flag generic receipt tables, server-generated per-attempt trace UUIDs, and payload-only keys on legitimately repeatable actions (for example, two valid debits of the same amount).
- **Surface traps:**
  - API/GraphQL input mapping can drop or alter keys that UI forms pass.
  - AI/MCP tools must distinguish replay with the same key from a new tool call across auto-approval and confirmation paths.
  - Background jobs separate enqueue uniqueness from retrying the job body; webhooks separate delivery IDs from business event IDs.
  - A disabled button, pre-insert lookup, bare transaction, or set-to-value update that still emits an event does not prove replay safety.
  - External effects need a stable provider reference and reconciliation across the gap between remote success and local commit.
- **Contract checks:**

| Scenario | Evidence to Verify |
| --- | --- |
| First commit succeeds, response lost, retry arrives | Row IDs, counts, totals, response, and downstream effect counts match |
| Two attempts overlap or worker crashes mid-step | Deciding statement, loser outcome, rollback, claim recovery, remaining effects |
| Stale A replays after B, date rollover, or job pruning | A never reverses newer state, shifts expiry, or burns a new window |
| Same key reused with changed input or different tenant | Conflict or isolation returned; zero leaked data or new effects |
| Fresh intent with identical payload | Succeeds where repeatable, or enforces documented business uniqueness |

- **Verification recipe:** Use synthetic fixtures and mocked ports, reading persisted state back after each call. Never replay live payments, sends, or customer requests.

## 3. Transaction Boundaries

- **Sequence map:** List facts that must become visible together. Trace tx start, first write, locks, nested calls, connection switches, savepoints, retries, and commit. Verify the framework's actual nesting semantics.
- **Failure trace:** Follow failures after every single write. Separate returned errors from raised exceptions and explicit rollbacks; flag caught inner errors that let an outer transaction commit, and child tasks writing on a second connection.
- **Critical-section discipline:** Move waits, sleeps, and external calls out of the transaction, except never hoist a read whose decision depends on the locked snapshot. Distinguish intentionally resumable multi-step workflows from torn partial writes.
- **Verification recipe:** Force failure after each write and inspect durable state on an independent read after rollback.

## 4. Post-Commit Side Effects

An effect is anything rollback cannot undo or another process observes: broadcasts, cache invalidations, emails, pushes, analytics, provider calls, or jobs sent to a separate queue.

- **Trace callers upward:** Follow every helper that emits an effect through all callers up to the outermost commit (including savepoints) and verify which connection each write uses.
- **Five failure modes:**
  - *Before commit:* subscriber or next request reads stale row (cache invalidation lets a concurrent reader refill old data) → return facts from tx, emit after commit.
  - *Survives rollback:* later step fails after email, event, or provider call → move post-commit or insert transactional job/outbox row.
  - *Lost after commit:* process dies between commit and emit → write outbox row or transactional job in the same tx with idempotent delivery.
  - *Provider call inside tx:* holds connection during network latency and retries repeat the call → call first with idempotency key, then persist.
  - *Nested ownership:* inner helper broadcasts while caller wraps it in a tx → inner returns effects as data; outermost owner executes them.
- **Verification recipe:** Subscribe or read through cache inside the effect callback and assert the committed value is already visible.

## 5. Impossible Domain States

- **Search leads:** constructors, defaults, validation boundaries, unchecked casts, deserializers, pattern matches, and schema migrations (check before assuming legacy rows or NULLs cannot exist).
- **Invariants:** Compare states storage, providers, and users can produce against what types permit. Separate raw input from verified facts; require non-null keys where invariants demand them; enforce cross-field rules in constructors. Opaque types fail if callers inspect internals. Keep ownership checks under lock even after passing a verified DTO.
- **Verification recipe:** Test constructor and real consumer on stale auth, replay, and state transitions without fabricating records production cannot produce.

## 6. Time & Calendar Invariants

Locate the single clock/window owner and governing zone (application, tenant, or user). Keep event instants in UTC; convert only user-facing days, windows, and display strings.

- **Search leads:** system clock reads, UTC date extraction, SQL `CURRENT_DATE`/`now()`/`date_trunc`/`AT TIME ZONE`, month boundaries, additions of 28–31 or 365 days, and zone literals outside the clock owner.
- **Eight drift traps:**
  - *UTC as local day:* west of UTC, evening is already tomorrow; east of UTC, post-midnight is still yesterday.
  - *Hidden clock:* service, query, or job reads the clock internally → pass `today`/`as_of` from entrypoint.
  - *Database clock:* `CURRENT_DATE`/`now()` inside queries → pass date as a parameter.
  - *Calendar month for custom period:* breaks configurable billing/fiscal start days → call period helper.
  - *Fixed-length shifts:* `+30`, `+365`, or day `31` → shift by months and clamp to month length.
  - *Boundary mismatch:* inclusive vs. exclusive confusion or comparing timestamp against date → normalize types and state bounds explicitly.
  - *Two windows for one question:* UI, API, job, or export slice periods differently → one read owns the window.
  - *Zone literal:* hardcoded zone/offset outside owner → call owner.
- **Verification recipe:** Inject explicit dates (never patch global clocks): 23:30 and 00:30 local around month rollover, start day 29–31 in February, 31 December, custom period day 1, and DST transitions.

## 7. Money Types & Conservation

- **Trace end-to-end:** source amount, currency, scale, sign, conversion date, rounding point, and displayed text. Separate persisted prices from offers and gross amounts from signed savings. Check zero and negative values against actual policy.
- **Type rules:** Use named integer minor-unit types for established cents APIs and exact decimal arithmetic in ledgers (never floating point). Carry currency alongside amounts whenever currency varies. Type aliases alone do not stop unit confusion; add constructors where invariants can be enforced.
- **Verification recipe:** Assert independent expected amounts, smallest-unit boundaries, inverse/conservation properties (sum of parts equals total), and localized formatting through a real reader. Never alter financial policy during type cleanup.

## 8. Data Lifecycle, Reset & Erasure

- **Define the trigger first:** data reset, scheduled erasure, schedule cancellation, tenant delete, provider disconnect, soft delete, hide, and restore are distinct contracts. Reset can preserve billing and auth; hiding a record never revokes its provider link.
- **Transitive asset inventory:** Walk beyond `user_id` via schema dumps, migrations, and cleanup code:
  - Indirect tenant, account, integration, parent, and join rows; memberships in other owners' tenants; cascades, nullable/restrictive/missing FKs; IDs in JSON, job args, and webhook payloads.
  - Retained billing/audit records, identity snapshots, encrypted fields, tokens (nulling an FK or encrypting an ID is not anonymization by itself).
  - Object-storage bytes, avatars, attachments, pending uploads, orphan sweepers.
  - Provider items, tokens, contacts, subscriptions (inspect each provider adapter separately; never assume sibling parity).
  - Caches, search/derived indexes, live sessions, scheduled jobs, late webhooks that repopulate deleted state.

| Asset / Owner Path | Trigger | Expected Disposition & Policy | Cleanup Owner | Timing / Retry | Proof / Gap |
| --- | --- | --- | --- | --- | --- |
- **Disposition & interruption:** Classify each asset as deleted, anonymized, retained, intentionally recreated, or unresolved; preserve other owners' data and global catalogs. Check prerequisite IDs/blob keys vanish only after cleanup finishes. Distinguish request acceptance, local commit, and confirmed external deletion. Trace failures across chunk commits, exhausted retries, restarts after row removal, and stale deletion jobs after cancellation/reschedule. Never blanket-cancel jobs that perform revocation, blob deletion, or reconciliation.
- **Verification recipe:** Do not trust direct-FK coverage tests to prove indirect tenant, blob, or external erasure. Use isolated fixtures and mocked providers to test interrupted cleanup, late sync/webhook, preserved billing/auth on reset, retained minimal fields, and untouched neighbor owners.

## 9. Safe Refactor Ordering

Use this sequence whenever a finding proposes moving, merging, splitting, or rewriting code:

1. **Test-protection table:** For each changed function, copy, and public caller, mark status with `file:line`: `Protected` (test observes behavior and fails on break), `Partial` (branch/refusal/side effect unasserted), `Unprotected`, or `Unknown`. Line coverage or mocks never prove protection; private helpers count via public caller tests. Do not refactor until gaps are locked.
2. **Separate three buckets:** (a) *Wrong today* (reachable input, actual vs. expected, source of truth, every copy); (b) *Refactor, same behavior* (cost named, zero output change); (c) *Needs a decision* (copies disagree with no authoritative source — never pick the majority copy).
3. **Choose order per defect:** *Fix first* on active harm or large/uncertain refactors; *centralize first, then fix once* only on minor harm with small protected moves.
4. **Execute in order:** Lock passing behavior tests first (verify each can fail; skip known defects) → Refactor without editing assertions → Fix defects test-first (regression test fails before, passes after; separate commits when workflow allows). After moving, keep owner tests, regression tests, and one caller check per site.
5. **Report changes:** Log each correction as `Behavior | Before | After | Why wrong | Fix site | Regression test | Failed before / passed after`, and state `"no intended behavior change"` plus unverified paths for pure refactors.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
