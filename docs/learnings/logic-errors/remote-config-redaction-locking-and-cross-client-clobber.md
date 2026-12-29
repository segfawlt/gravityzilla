---
title: Remote Config Redaction Requires aux_persist_lock, ui_config_loaded Gating, and Coalesced ConfigUpdated Refetches
category: logic-errors
module: crates/agy-hub/src/routers/operator.rs
tags: [agy-hub, agy-tui, config, concurrency, lock-ordering, remote, redaction, sse]
problem_type: logic-error
date: 2026-12-29
last_updated: 2026-12-29
---

# Remote Config Redaction Requires aux_persist_lock, ui_config_loaded Gating, and Coalesced ConfigUpdated Refetches

## Problem

Mounting sanitized `GET`/`POST /v1/config` on `remote_tcp` introduced three subtle state-loss hazards across concurrent operator/remote saves, failed startup fetches, and multi-client updates.

## Symptoms

- `persist_and_emit_config` saved `pi-agy.json`, dropped all locks to reload disk slices, and later re-acquired `meta_store.write()` to assign `meta.runtime_config` and emit `ConfigUpdated`. Concurrent writes could leave disk on `cfg2` while memory and SSE reverted to `cfg1`.
- When remote startup `GET /v1/config` failed (transient `503` or an older hub returning `404`), `apply_bootstrap` populated only `PublicRuntimeConfig` fields, so a subsequent full-object `POST /v1/config` overwrote host `threshold_tokens`, `auto_mode`, `model_effort`, and `keymaps` with client defaults.
- `ConfigUpdated` broadcasts only `PublicRuntimeConfig` (`auto_compact_enabled`, `auto_compact_threshold_pct`, `gemini_web_enabled`, `hidden_providers`). Client B remained stale on `model_order`, `enabled_providers`, `keymaps`, and `threshold_tokens` after Client A updated them, then reverted Client A's edits on its next `PostConfig`.
- On remote `POST /v1/agy/command`, blocking `GwSave` (`403`) while allowing `MemorySync` left a parity leak because `MemorySync` called the same `sync_gw_bindings_best_effort()` writer; `MemoryStatus` also exposed hidden `bind_count`.
- Fetching `GET /v1/config` before `bootstrap()` on startup, `RequestBootstrap`, and `ReloadConfig` allowed a concurrent `ConfigUpdated` between the two requests to advance `sse_cursor` past the event while `apply_bootstrap` copied only `PublicRuntimeConfig` fields, leaving `ui_config` torn. Swallowing `get_config()` failures also printed `"Configuration reloaded."` after a failed refresh.
- `AgyCommandRequest::ReloadConfig` invalidated `disk_cache`, called `reload_disk_slices_into_meta()`, and emitted `ConfigUpdated` without `ctx.aux_persist_lock`, so racing against `update_config_remote` could revert `meta.runtime_config` to stale disk contents.

## What Didn't Work

Copying only `PublicRuntimeConfig` fields from `ConfigUpdated` into `app.view.ui_config` left list and keymap fields stale across clients. Merging `incoming` in `update_config_remote` without `ctx.aux_persist_lock` left a read-modify-write race against `persist_config_snapshot` and `persist_latest_runtime_config`.

## Solution

1. In `crates/agy-hub/src/routers/operator.rs`, hold `ctx.aux_persist_lock` synchronously across `update_config_remote` merge, `save_pi_agy_config_to_path`, `disk_cache.invalidate_all()`, `reload_disk_slices_into_meta()`, `meta_store.write()`, and event emission (matching `aux_persist_lock -> meta_store` order in `crates/agy-hub/src/lib.rs`).
2. In `agy_command_remote`, return `403` for `MemorySync` alongside `GwSave`, and omit hidden `web bindings` counts from remote `MemoryStatus`.
3. In `crates/agy-tui`, track `ui_config_loaded` (starting `false` on remote boot until `GET /v1/config` or `POST /v1/config` succeeds). If a remote user saves before config loads, fetch `GET /v1/config` first and ask them to retry instead of posting defaults.
4. Emit `HubCommand::FetchUiConfig` on accepted `HubPayload::ConfigUpdated` events in `reduce/server.rs`, and coalesce it inside `coalesce_batch_commands` (dropping it when `RequestBootstrap` runs in the same batch).
5. Reject mutating `/gw config` slash commands locally in remote mode so they do not silently no-op against `update_config_remote`.
6. Run `client.bootstrap()` and update `sse_cursor` before calling `client.get_config()` on startup, `RequestBootstrap`, and `ReloadConfig`; surface `get_config()` failures (and clear `ui_config_loaded = false` in remote mode) instead of swallowing them or printing `"Configuration reloaded."`.
7. Hold `ctx.aux_persist_lock` across `AgyCommandRequest::ReloadConfig` cache invalidation, `reload_disk_slices_into_meta()`, and `meta_store.write()` event emission.

## Why This Works

Holding `aux_persist_lock` serializes read-modify-write disk updates and aligns `meta.runtime_config` with the emitted SSE event. Refetching sanitized `GET /v1/config` on `ConfigUpdated` keeps every client aligned on fields omitted from `PublicRuntimeConfig` without introducing a breaking wire change, and gating `POST /v1/config` on `ui_config_loaded` prevents default-object clobbers.

## Prevention

- Trace two clients `[A, B]` updating different config slices (for example `hidden_providers` and `model_order`) whenever an SSE event carries a projected DTO instead of the full object.
- Hold `ctx.aux_persist_lock` before `meta_store` on every hub path that mutates `pi-agy.json`, reloads config slices from disk, or emits `ConfigUpdated`.
- Always fetch the snapshot (`bootstrap()`) and record `sse_cursor` before fetching companion side-channel state (`GET /v1/config`) so no update falls between the two calls.
- Audit sibling commands in `agy_command_remote` for shared side effects (such as `GwSave` and `MemorySync` both writing `gemini-web-chats.json`).

## References

0
