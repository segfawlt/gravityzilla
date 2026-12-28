---
name: lens-resilience-ops
description: "[lens:review] Audit outbound call timeouts and retry storms, locks held across network or subprocess I/O, queue backpressure, FD/process/timer cleanup on all exit paths, graceful shutdown, and silent failures."
lens: review
disable-slash-command: true
---

# Resilience & Operations Review Lens

Audit outbound call isolation, lock boundaries, backpressure, resource cleanup, graceful shutdown, partial-outage degradation, observability, telemetry cost, and disaster-recovery readiness.

## When to Attach

- HTTP/RPC clients, third-party SDKs, subprocess invocations, webhook handlers, or retry/backoff policies.
- Locks, mutexes, or DB transactions wrapping network calls, disk syncs, or child-process I/O.
- Queues, worker pools, fan-out loops, rate limiters, semaphores, or load-shedding paths.
- Acquired handles: sockets, DB leases, files, streams, subscriptions, timers, or spawned background tasks.
- Signal handlers, shutdown sequences, restart recovery, fallbacks, catch-all error handlers, job discard hooks, metrics/exporters, or backup/DR docs.

## Candidate-Ledger Protocol

Log every suspected timeout, retry, lock-across-I/O, overload, leak, shutdown, degradation, or operability defect in a numbered **Candidate Ledger** (`# | Hazard | Path / Scope | Status | Evidence`) before clearing any suspect.

- Mark an item `FALSIFIED` **only** with exact `file:line` proof from live adapters, config, callers, and version-specific runtime guarantees.
- Trace every exit path (success, partial init, early return, error, cancel, timeout, repeated signal) for resource cleanup, locks, and shutdown flows.
- Trace a 2-item `[A, B]` input end-to-end for queue fan-out, duplicate/reordered webhooks, tenant fairness, and cancellation propagation.
- Tag surviving findings `Observed` (stubbed failure repro, private-process signal test, synthetic saturation, or probe) or `Inferred` (`file:line` caller/config trace); mark live alert configs and DR drills `unverified` when reading code only.
- Stay safe: stub external providers, never load-test shared systems, never signal shared processes, never close shared handles, and never access or restore backup payloads.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Missing or oversized timeout | Outbound call timeout absent or `>=` caller request/job deadline | Set explicit adapter timeout strictly below caller deadline |
| Multi-layer retry storm | Client + job + UI retries stacking; non-idempotent write retried bare | Assign one retry owner; attach idempotency key or lookup-before-create |
| Webhook double-apply or rewind | Missing signature verify, event-ID dedup, or monotonic timestamp guard | Verify signature, persist event ID, reject older event timestamps |
| Rate-limit blindness | `429` or `Retry-After` ignored; fan-out exceeds provider quota | Delay/reschedule job honoring `Retry-After`; one job per external call |
| Lock or txn held across I/O | Mutex or DB transaction active during HTTP, RPC, or subprocess call | Perform I/O outside lock/txn; commit result after and reconcile gaps |
| Unbounded queue or fan-out | Admitted + retried work exceeds drain rate; concurrency cap hides unbounded queue | Bound ingress + waiting queue; shed/expire/coalesce while keeping durable work |
| Leaked handle, timer, or task | Exit path (partial init, early stream close, error, cancel, timeout) skips release | Tie release to owner scope/defer/finalizer; await child tasks before exit |
| Premature release or masked error | Borrowed handle closed early, double close, or cleanup throw hides primary error | Clarify ownership transfer; attach secondary error without replacing root error |
| Misordered or truncated shutdown | Drain + sequential cleanup exceeds hard kill deadline; work accepted post-close | Stop accept, remove readiness, pause queues, drain inside grace, close last |
| Crash loss or duplicate replay | Ack before durable commit, no lease expiry, or non-idempotent callback-less crash | Commit before ack; expire orphaned leases; make replay idempotent |
| Mandatory failure masked | Fallback turns missing auth, pricing, or settlement data into zero/success | Classify required vs optional deps; fail loud on required, label degraded optional |
| Swallowed error or silent discard | Catch-all returns null/ok; job cancels/exhausts retries with no signal | Return typed error kind; emit one structured failure signal at owner boundary |
| Stuck state or blind logs | Row stuck in `pending`/`processing`; logs lack correlation IDs or dump PII | Add age metric/sweep; log user/tenant/provider ID + kind without payloads |
| Telemetry explosion or silent drop | Unbounded label cardinality, leaked event handlers, drained != delivered buffer | Cap tag domains, detach handlers on error, track dropped vs delivered spans |
| Unverified DR or cross-store skew | Missing RTO/RPO, green backup without restore test, post-RPO replay dupes | Document timeline + restore order; run isolated drill reconciling DB/files/jobs |

## Exhaustive Reference

For exhaustive subsystem audits, search leads, boundary checks, and `/interrogate` seats, load [references/deep-checks.md](references/deep-checks.md).
