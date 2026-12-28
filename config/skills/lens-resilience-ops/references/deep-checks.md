# Resilience & Operations Deep Checks

Exhaustive search leads, boundary comparisons, edge-case traps, and verification recipes distilled for subsystem audits and `/interrogate` seats.

## 1. External Calls & I/O Isolation (`external-call-resilience-audit`)

- **Search leads:** HTTP clients, provider SDKs, subprocess/RPC wrappers, timeout and retry options, adapter interfaces, job retry settings, and webhook endpoints.
- **Inventory:** record each adapter's port, callers (request path, background job, async task), and read vs write effect. Rank money movement and outbound messages first, then request-path reads.

| Check | Question to Trace | Structural Repair |
| --- | --- | --- |
| Timeout | Explicit limit strictly shorter than caller deadline? | Set at adapter; shortest budget on request path |
| Retry owner | Do client, job runner, and user/UI layers multiply retries? | One retry owner per call; no bare retry of non-idempotent writes |
| Idempotency | Does a repeat create a second charge, message, or record? | Pass provider idempotency key, or lookup by internal ref first |
| Error shape | Does every provider failure map to a domain kind? | Translate at adapter (rate limited, unavailable, rejected, unknown) |
| Rate limits | Are `429` and `Retry-After` honored across fan-out? | Delay job by `Retry-After`; one job per external call |
| Webhooks | Signature checked, event deduplicated, old events blocked? | Verify signature, store event ID, compare provider timestamp |
| Degradation | What renders while the provider is unavailable? | Show stored data with age and retry; never blank or crash |
| Lock / txn | Is the external call outside DB transactions and mutexes? | Call outside txn/lock, commit result after, reconcile gaps |

- **Failure matrix:** trace and stub timeout, `5xx`, `429`, malformed body, and **success whose response is lost** (proves idempotency).
- **Verification:** prove one translated case per failure kind plus one repeated write using HTTP/port stubs. Never call live providers during discovery.

## 2. Backpressure & Flow Regulation (`backpressure-audit`)

- **Search leads:** request ingress handlers, per-item fan-out loops, in-memory/broker queue definitions, worker pool sizes, connection pools, semaphores, rate limiters, and retry policies.
- **Unit alignment:** record units, time windows, and limit scope (per request, tenant, process, node, or cluster) for ingress, queues, workers, and downstream pools.
- **Flow check:**
  - Compare admitted work (including retries and abandoned requests) against completions over matching windows.
  - Flag concurrency limits that still hide an unbounded waiting queue.
  - Trace three regimes: sudden burst, sustained excess, and recovery drain.
  - Identify what blocks, expires, sheds, coalesces, or retries at the first unbounded edge.
  - Check tenant fairness so one noisy actor cannot starve others.
  - Confirm upstream cancellation stops downstream work instead of draining discarded requests.
  - Preserve durable obligations when proposing load shedding.
- **Verification:** report first unbounded edge with `file:line`, assumed vs measured rates, user-visible outcome, and a bounded synthetic saturation-and-drain test on an isolated instance. Never generate load against shared systems.

## 3. Resource Lifecycle & Cleanup (`resource-lifecycle-audit`)

- **Search leads:** file opens, sockets, HTTP response bodies, DB connections/cursors, streams, event subscriptions, timers, intervals, and spawned subprocesses or async tasks.
- **Ownership check:** trace acquisition, ownership transfer, last use, and release. Separate borrowed handles, pooled leases, and owned resources; verify version-specific library cleanup guarantees.
- **Exit-path matrix (trace every branch):**
  - **Success:** single release after final read/flush; no double close.
  - **Partial initialization:** handles acquired before an error still close in reverse order.
  - **Early return / exception:** scope guard, `defer`, or `try/finally` releases without swallowing root error.
  - **Cancellation / timeout:** pending reads abort and timers clear before owner returns.
  - **Early stream stop:** lazy iterators/streams close upstream handle when consumer stops early.
  - **Async handoff:** cleanup waits for the last active child user without leaking abandoned tasks.
- **Traps:** premature release while borrowed, cleanup error replacing the original failure, and mistaking delayed pool reuse for a leak. Escalate retained heap objects to `lens-data-storage`.
- **Verification:** compare outstanding handles before and after repeated bounded operations with local fakes or metrics, including failure right after acquisition. Never close shared resources as a probe.

## 4. Graceful Shutdown & Crash Recovery (`graceful-shutdown-audit`)

- **Search leads:** signal handlers (`SIGTERM`/`SIGINT`), supervisor/container stop configs, readiness probes, HTTP/RPC server close calls, queue pause hooks, drain timeouts, and worker lease TTLs.
- **Ordered timeline:** trace the actual signal from process manager to app:
  1. Remove readiness from load balancer / orchestrator.
  2. Stop accepting new requests or connections.
  3. Pause queue/stream consumers from fetching new jobs.
  4. Drain in-flight requests and jobs within the grace window.
  5. Close connection pools, buffers, and telemetry exporters last.
  6. Compare total sequential wait budgets against the hard kill deadline.
- **Crash-point matrix:**
  - **Before write:** caller receives retryable failure; no partial record.
  - **After commit, before ack:** redelivery hits idempotent handler without duplicating side effects.
  - **During cleanup:** pool closes only after active workers stop; no new work enters post-close.
  - **Callbacks never run (`SIGKILL` / power loss):** lease expires, job retries, orphaned state recovers.
  - **Repeated signals:** second `SIGTERM`/`SIGINT` does not corrupt cleanup or hang exit.
- **Verification:** run deterministic shutdown tests against a private process and report handler/config paths, ordered timeline, and unfinished work. Never signal shared processes or restart deployed services.

## 5. Graceful Degradation (`graceful-degradation-audit`)

- **Contract split:** define the minimum correct user outcome and its required facts. Classify each dependency as mandatory (auth, permissions, pricing, settlement) or optional (cosmetic enrichment).
- **Per-dependency matrix:** trace timeout, unavailable, malformed, and stale responses alongside shared deadlines, cancellation propagation, cache scope, and user-facing/API indicators.
- **Common traps:**
  - Fallback turns an unknown value into a misleading zero, empty list, or apparent success.
  - Temporary fallback payload persists into storage as canonical data.
  - Missing degraded sections render identically to valid empty results.
  - Mandatory failure downgraded to best-effort success.
- **Verification:** exercise isolated doubles across normal, degraded, and recovered transitions. Confirm mandatory work commits accurately, missing sections stay labeled, and recovery clears degraded state.

## 6. Operability & Silent Failures (`operability-audit`)

- Core question per flow: *if this broke tonight, who would know, from which signal, and what would they do?* Rank money movement, data sync, and user messages first.
- **Search leads:** catch-all handlers returning success/null/empty, error/warn logs lacking IDs, job cancel/discard branches, stuck `pending`/`processing` states, metrics, monitors, and runbooks.

| Check | Question to Trace | Structural Repair |
| --- | --- | --- |
| Swallowed | Catch-all or default turns failure into success? | Propagate, or return typed error kind and log once at boundary |
| Signal | Emits log at right level, error event, or metric? | One signal at owner; expected outcomes log at info |
| Context | Carries user, tenant, provider ID, and kind? | Structured metadata only; zero PII or raw payloads |
| Noise | Expected case pages someone or floods logs? | Lower log level or aggregate as a metric counter |
| Silent job | Job cancels, discards, or exhausts retries unseen? | Translate outcome; wire failure hook for exhausted retries |
| Stuck state | Row remains in `pending`/`processing` forever? | Sweep job, timeout transition, or age metric |
| Diagnosis | Can support explain state without raw SQL? | Admin view or event history recording transitions |
| Repair | Can operator retry or fix without a deploy? | Safe admin action or documented console command |
| Alert | Threshold separates broken flow from quiet flow? | Monitor failure rate or absence of expected success |

- Emit one signal per failure at the owner that knows the outcome (never log on every branch). Label monitors/dashboards as proposals when reading code without live alert config.

## 7. Telemetry Cost & Exporter Health (`telemetry-cost-audit`)

- **Search leads:** telemetry/metrics SDK setup, event-handler registration, metric label/tag maps, trace samplers, structured log formatters, and exporter queue/buffer configs.
- **Cardinality:** count handlers on each exact event; inspect tag/label dimensions and compare series counts for stable inputs vs bounded distinct synthetic values. Strip identifying labels and span payloads.
- **Probe overhead:** measure the same read with and without a temporary probe in alternating order; verify handler counts return to baseline after both successful and failed reads. Leave existing exporters, sampling, and log levels intact.
- **Exporter buffers:** sample queue depth and memory bytes across batches and after a full export interval (include both halves of rotating double buffers). Separate drained, dropped, and remotely delivered spans — a drained local buffer does not establish remote delivery. Escalate sustained retention to `lens-data-storage`.

## 8. Disaster Recovery Readiness (`disaster-recovery-audit`)

- **Documentary scope only:** read approved architecture records, backup policies, recovery runbooks, and sanitized drill results. Never access backup payloads, initiate restores, fail over systems, or alter retention.
- **Inventory:** list critical stores, externally managed state, restore dependency order, and stated RTO/RPO targets (mark missing targets `unknown`).
- **Timeline trace:** follow a documented failure from detection through provisioning, restore, validation, and return to service. Compare latest demonstrated restorable point against incident time, including detection, provisioning, and validation overhead.
- **Cross-store consistency:** check alignment across databases, object storage, and queued effects; verify reconciliation of writes after the recovery point and guard against duplicate payments or notifications on replay.
- **Proof gap:** a green backup job alone never establishes recoverability. Report evidence dates, tested scope, objective gaps, and acceptance criteria for an isolated drill.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
