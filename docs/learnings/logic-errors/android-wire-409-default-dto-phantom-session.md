---
title: Defaulted Kotlin Wire DTOs Decode 409 Error Payloads Into Phantom Sessions
category: logic-errors
module: android/core/net/src/main/kotlin/io/github/segfawlt/gravityzilla/net/AgyRemoteClient.kt
tags: [android, kotlinx-serialization, http-409, wire-dto, error-handling]
problem_type: logic-error
date: 2027-01-02
---

# Defaulted Kotlin Wire DTOs Decode 409 Error Payloads Into Phantom Sessions

## Problem

When `AgyRemoteClient.classifyError` handled HTTP `409` responses without a `"latest"` object, a fallback decode against `SessionSummaryLite.serializer()` turned error payloads into phantom empty sessions, and unguarded `jsonPrimitive` reads threw on nested JSON error objects.

## Symptoms

- Decoding `{"error":"quota_zero","model_id":"m2"}` or `{"error":"stale_expected_seq","current_seq":N}` as `SessionSummaryLite` succeeded and returned `SessionSummaryLite(id = SessionId(""), rev = 0L, modelId = "m2")`.
- Calling `replicaStore.updateSummary(latest)` inserted a ghost session keyed by `SessionId("")` into `replica.sessions`.
- Non-2xx responses with nested objects or arrays under `"error"` or `"reason"` threw `IllegalArgumentException` from `.jsonPrimitive` instead of returning `AgyHttpException`.

## What Didn't Work

Falling back to `AgyWireJson.decodeFromString(SessionSummaryLite.serializer(), rawBody)` failed because `AgyWireJson` enables `ignoreUnknownKeys = true` and every field on `SessionSummaryLite` (plus nested DTOs) defines defaults for backward wire compatibility.

## Solution

- Decode `latest` strictly from `parsedObj?.get("latest")` and gate it with `.takeIf { it.id.value.isNotBlank() }`.
- Wrap `parsedObj?.get("error")?.jsonPrimitive?.contentOrNull` and `parsedObj?.get("reason")?.jsonPrimitive?.contentOrNull` in `runCatching { ... }.getOrNull()`.
- Carry typed `errorCode` on `AgyHttpException.Conflict` so callers retry only `errorCode == "rev_mismatch"`, never `quota_zero` or `stale_expected_seq`.

## Why This Works

The hub wraps conflict summaries under `"latest"`. Requiring the `"latest"` key and a non-blank `id` blocks error objects from matching an all-defaulted DTO under `ignoreUnknownKeys = true`, and `runCatching` prevents malformed proxy JSON from escaping error classification.

## Prevention

Keep `AgyRemoteClientTest.patchModelDecodes409ConflictWithLatestAndQuotaZeroWithoutLatest` covering `rev_mismatch` with `"latest"`, `quota_zero` without `"latest"`, and nested non-primitive `"error"`/`"reason"` values. Keep `assertFalse(replica.sessions.containsKey(SessionId("")))` in `ViewModelLifecycleTest.patchSessionModelOn409RevMismatchRefreshesLatestAndRetriesOnceCleanly`. See also [Android ReplicaStore Stale Summary Revision Guard, Connection Fencing, and MockWebServer Read Parity](./android-stale-summary-rev-and-mock-read-mode.md).

## References

0
