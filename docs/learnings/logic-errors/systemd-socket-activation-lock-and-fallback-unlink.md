---
title: Systemd Socket-Activated Daemon Shutdown Wait, Lock Ordering, and Fallback Socket Clobber
category: logic-errors
module: crates/agy-hub/src/lib.rs
tags: [agy-hub, agy-tui, systemd, socket-activation, flock, shutdown, recovery]
problem_type: logic-error
date: 2026-12-29
---

# Systemd Socket-Activated Daemon Shutdown Wait, Lock Ordering, and Fallback Socket Clobber

## Problem

Three interacting lifecycle bugs caused `agy-hub` to terminate every 2 seconds, broke desktop `agy-tui` streams, and allowed a fallback spawn to unlink systemd's live Unix sockets.

## Symptoms

- `journalctl --user -u agy-hub.service` showed 30+ consecutive runs lasting `2.027s–2.051s` with `status=0/SUCCESS`, incrementing `hub_epoch` to `348`.
- `agy-tui` dropped SSE streams and timed out during `ensure_hub_running()` (`HEALTH_TIMEOUT = 500ms`), spawning a standalone `agy-hub` that unlinked `/run/user/1000/agy/hub.sock` and `peers.sock`.
- `systemctl --user status agy-hub.socket` stayed `active (listening)`, yet `curl --unix-socket /run/user/1000/agy/hub.sock http://localhost/v1/health` returned `curl: (7) Could not connect to server`.

## What Didn't Work

Integration tests (`TestHub`) spawned `axum::serve` routers directly and awaited `shutdown_tx` inside their own harness, masking the missing wait inside `run_daemon()`. Raising `HEALTH_TIMEOUT` alone broke `health_times_out_on_stalled_uds_socket` (which asserted `< 1500ms`) and allowed cold-start retries to kill an active daemon when polling counts multiplied by `HEALTH_TIMEOUT`.

## Solution

1. In `crates/agy-hub/src/lib.rs`, extract `wait_for_shutdown(&ctx.shutdown_tx)` (`borrow_and_update()` plus `changed().await`) and call it in `run_daemon()` before `shutdown_servers_and_flush(&ctx, handles).await` (which aborts listeners after 2 seconds).
2. Acquire `hub.lock` (`acquire_instance_lock` or `bind_standalone_uds`) before calling `AppContext::new()` so contending startups cannot bump `hub_meta.json`, fail live sessions, or reap active workers.
3. Run `ctx.run_boot_recovery().await` inside a background task after listeners start so slow Gemini Web anchor checks cannot block `/v1/health`, and gate recovery mutations and toasts in `crates/agy-hub/src/coordinator/recovery.rs` on `entry.external_run_anchor.as_ref() == Some(&anchor)`.
4. Guard `bind_standalone_uds()` with `systemd_manages_any_unix_socket()` (`systemctl --user is-active` plus exact whitespace-token match against `show -p Listen --value agy-hub.socket`), returning `AddrInUse` instead of unlinking systemd sockets.
5. In `crates/agy-tui/src/client.rs`, raise `HEALTH_TIMEOUT` to `1500ms` (updating the stalled-socket test bound to `2500ms`), use 3-second wall-clock deadlines, skip `systemctl` when `sock_path` differs from the canonical default socket, bound `systemctl` with a 2-second timeout and `kill_on_drop(true)`, and trigger `systemctl --user restart agy-hub.socket` only when the socket file is missing or `"uds connect "` fails with `ENOENT`/`ECONNREFUSED`.

## Why This Works

Waiting on `shutdown_tx` keeps the daemon alive until idle timeout or `SIGINT`/`SIGTERM`. Acquiring `hub.lock` before loading or mutating state prevents split-brain recovery loops. Checking `Listen` tokens ensures hermetic `/tmp` test sockets keep standalone fallback behavior while real systemd sockets are never unlinked or restarted on slow HTTP responses.

## Prevention

- Test `wait_for_shutdown` via the shared helper in `crates/agy-hub/src/tests.rs` and verify `hub_epoch` stays unchanged across a 4-second live SSE hold on `/run/user/1000/agy/hub.sock`.
- Smoke-test `~/.local/bin/agy-tui` in tmux after rebuilding `agy-hub` and `agy-tui` to confirm the daemon stays healthy across client startup and exit.
- Keep `systemctl --user restart agy-hub.socket` strictly gated on missing socket or `"uds connect "` `ENOENT`/`ECONNREFUSED` errors because `agy-hub.service` uses `Requires=agy-hub.socket`.

## References

0
