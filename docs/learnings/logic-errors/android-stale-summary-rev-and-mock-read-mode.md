---
title: Android ReplicaStore Stale Summary Revision Guard, Connection Fencing, and MockWebServer Read Parity
category: logic-errors
module: android/core/replica/src/main/kotlin/io/github/segfawlt/gravityzilla/replica/ReplicaStore.kt
tags: [android, replica, concurrency, revision, mockwebserver, permission-mode, testing]
problem_type: logic-error
date: 2026-12-29
---

# Android ReplicaStore Stale Summary Revision Guard, Connection Fencing, and MockWebServer Read Parity

## Problem

While adding transparent `PermissionMode.DEFAULT` to `PermissionMode.AUTO` upgrades on Android, out-of-order HTTP summary responses could overwrite newer session state across requests or connections, and `ViewModelLifecycleTest` failed because its mock `/read` response omitted `"mode"` and raced initial hydration.

## Symptoms

- `ViewModelLifecycleTest.defaultModeSessionUpgradesToAutoWhilePlanStaysUntouched` reported `modelPatchCalls.size == 3` instead of `2` and `expected null, but was:<AUTO>` after switching a session to `PLAN`.
- Without a revision guard, a slow HTTP `markRead`, `patchModel`, or `sendPrompt` response with a lower `rev` could overwrite a newer `SessionSummaryLite` already applied in `ReplicaStore.updateSummary`.
- Without `connectionGen` and `client === remote` fencing in `dispatchOutboxPrompt`, `patchSessionModel`, and `createSessionDirect`, a late higher-`rev` response from a previous host could overwrite a newly connected host's session.

## What Didn't Work

Only updating the `/model` mock handler in `ViewModelLifecycleTest` left two races exposed: the test did not wait for initial `activeDetail` hydration (letting `GET /v1/sessions/sess-1` overwrite `PLAN` back to `DEFAULT`), and the hardcoded `/read` mock JSON omitted `"mode"`, causing `SessionSummaryLite`'s wire default (`PermissionMode.DEFAULT`) to reset `PLAN` when background `markRead` returned.

## Solution

- Add `if (existing != null && summary.rev < existing.rev) return` inside `ReplicaStore.updateSummary` so stale responses within the same epoch are dropped while equal or newer revisions apply.
- Capture `(gen, remote)` under `connectionLock` in `dispatchOutboxPrompt`, `patchSessionModel`, and `createSessionDirect` (re-throwing `CancellationException`) and ignore write-backs or error snackbars when `connectionGen != gen || client !== remote`.
- Track `mockSessionRev` with `AtomicLong` in `ViewModelLifecycleTest`, emit `"rev"` and `"mode"` from both `/model` and `/read` mock handlers, and wait for `activeDetail` and initial `readCalls` before mutating session state via `applyEnvelope`.

## Why This Works

The Rust `agy-hub` always emits full `SessionSummaryLite` payloads with monotonic `rev` values per epoch, and `SessionWire.kt` defaults omitted `"mode"` to `DEFAULT` for backward compatibility with `agy-protocol`. Checking `summary.rev < existing.rev` drops delayed intra-epoch HTTP responses, while `(connectionGen, client)` fencing prevents cross-host overwrites after reconnects.

## Prevention

Keep `ReplicaStoreTest.updateSummaryDropsStaleRevisionsAndAppliesEqualOrNewerRevisions` covering `rev < existing`, `rev == existing`, and `rev > existing`, and ensure any new `MockWebServer` session-summary response in `ViewModelLifecycleTest` emits both monotonic `"rev"` and current `"mode"`. See also [Android SSE Reconnect, Pre-Bootstrap Resume, and Unmounted SnackbarHost](./android-sse-reconnect-and-stale-snackbar.md).

## References

0
