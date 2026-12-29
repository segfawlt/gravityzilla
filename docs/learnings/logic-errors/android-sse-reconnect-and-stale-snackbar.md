---
title: Android SSE Reconnect, Pre-Bootstrap Resume, and Unmounted SnackbarHost
category: logic-errors
module: android/app/src/main/kotlin/io/github/segfawlt/gravityzilla/app/AgyViewModel.kt
tags: [android, sse, reconnect, tailscale, compose, snackbar, concurrency, network-callback]
problem_type: logic-error
date: 2026-12-29
---

# Android SSE Reconnect, Pre-Bootstrap Resume, and Unmounted SnackbarHost

## Problem

When the Android client launched offline or while Tailscale VPN was connecting, toggling Tailscale on left the header showing `Live` with an empty session drawer and popped a stale timeout snackbar when exiting Settings.

## Symptoms

- Top bar and drawer displayed green `Live`, while the drawer showed zero sessions until force-restarting the app.
- Closing Settings flashed `failed to connect to <host>/103.84.155.251 (port 9443) ... after 10000ms` over the already-live screen.
- Initial `connect()` failures stopped permanently at `DISCONNECTED` instead of retrying or reacting to VPN/network changes.
- During Wi-Fi to Cellular handoffs, an OkHttp SSE stream with `readTimeout(0)` could hang silently while `onNetworkChanged()` ignored it.

## What Didn't Work

Checking only `client != null && sseHandle == null && reconnectJob?.isActive != true` on `ON_START`/`ON_RESUME` assumed `bootstrap()` had already finished. Adding a `LIVE` early-return inside `onNetworkChanged()` assumed active SSE sockets die immediately on default-network switches.

## Solution

- Track `bootstrappedGen`, `activeSseToken`, `sseAttempt`, `resyncJob`, and `hydrationJob` under `connectionLock`, while always calling `close()` and `sharedPool.evictAll()` outside the lock to prevent callback deadlocks.
- Guard `startSseStream()` and `onOpen()` so `/v1/events` never opens without `bootstrappedGen == expectedGen && hubEpoch > 0L`; route un-bootstrapped foreground resumes back through `health()` and `bootstrap()`.
- Release `bootstrapMutex` before starting session detail hydration (`hydrationJob`), reset `bootstrappedGen = 0L` and retry when `SnapshotRequired` bootstrap fails transiently, and detach `sseHandle` on terminal HTTP `403`.
- Recycle SSE from cursor on confirmed default-network switches in `onNetworkChanged()` (seeding `lastNetwork` from `connectivityManager?.activeNetwork` so offline-to-online launches trigger recovery).
- Move `LaunchedEffect(state.snackbarMessage)` below `if (showSettings) { ...; return }` in `MainScaffold.kt` and keep transient transport failures in `connectionMessage` rather than `snackbarMessage`.

## Why This Works

On `agy-hub`, `/v1/events` without a `since` cursor returns an empty preamble (no `SnapshotRequired`) and streams future deltas only; calling `startSseStream()` before `bootstrap()` flips the UI to `LIVE` over an empty replica. Keeping `LaunchedEffect(state.snackbarMessage)` above an early `return` suspends `snackbarHostState.showSnackbar()` against an unmounted `SnackbarHost`, replaying stale errors the moment Settings closes.

## Prevention

Keep `ViewModelLifecycleTest` coverage for foreground resume after failed initial connect, resume while `health()` is in flight, `onNetworkChanged()` during both `RECONNECTING` and `LIVE`, and stale SSE failure after superseding `connect()`. Always verify `connectionGen`, `client === remote`, and `activeSseToken` inside `connectionLock` before mutating replica or UI state from async callbacks.

## References

0
