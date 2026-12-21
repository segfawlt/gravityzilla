---
title: Session-mux draft restore, env filtering, archive fallback, and dormant session invariants
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [session-mux, drafts, dormant, tmux, env-isolation, archive]
problem_type: logic-error
date: 2026-12-21
---

# Session-Mux Draft Restore, Env Filtering, Archive Fallback, and Dormant Session Invariants

## Problem

Adding unsent prompt draft persistence and lazy-wake dormant `_pi-mux` sidebar sessions surfaced five coupled edge cases across `index.ts`, `drafts.ts`, `switcher.ts`, and `tmux-workspace.mjs`:

1. `tmux kill-server` sends `SIGHUP`, which emits `session_shutdown` with `reason: "quit"` and may report an empty `ctx.ui.getEditorText()` during teardown.
2. Clearing a closed or deleted session's draft without its old `paneId` left `pane_<id>.json` on disk; after `kill-server` resets pane IDs from `%0`, an unrelated pane could resurrect the cleared draft.
3. `tmux-workspace.mjs` persisted agent-only and ephemeral vars (`ANTIGRAVITY_*`, `TERM=dumb`, `SSH_AUTH_SOCK`, `DISPLAY`, `WAYLAND_DISPLAY`) from `process.env` into `workspace.json` and passed them into restored panes.
4. `readArchivedSessionsSet` read only `pi-agy.json` and missed the legacy `session-mux-archive.json` fallback used by `archive.ts` when `pi-agy.json` is absent or empty.
5. `SessionMuxPicker` blocked `r` rename on every non-current `opened` session and passed `isLive: item.kind === "opened"`, making dormant `pid === 0` rename unreachable and mislabeling interrupted dormant turns as `"idle"`.

## Symptoms

- `dormant sessions` test returned `3` instead of `2` because `session-mux-archive.json` was ignored.
- `workspace.json` contained `ANTIGRAVITY_SOURCE_METADATA`, `TERM: "dumb"`, and ephemeral session socket paths.
- `session_before_switch` teardown test threw `TypeError: Cannot read properties of undefined (reading 'getEditorText')` when `ctx.hasUI` was true with `ctx.ui` undefined in a mock fixture.
- Pressing `r` on a dormant chat in `SessionMuxPicker` showed `"Switch to this session to rename it"`.

## What Didn't Work

Clearing drafts inside `session_shutdown` or overwriting saved drafts when `getEditorText()` returned `""` on `reason: "quit"` wiped unsent prompts on `SIGHUP`. Deleting `oldDraftPath` inside `buildPaneSpawnSpec` before `runTmux` succeeded risked losing blank-pane drafts on spawn failure.

## Solution

- Flush non-empty drafts with `{ shutdownSafe: event?.reason !== "reload" }` in `session_shutdown`, clearing drafts only on interactive `input` continuation (not `~` home-guard cancel), explicit `close`/`delete`, or non-empty `/reload` clear; guard reads with `typeof ctx.ui?.getEditorText !== "function"`.
- In `clearEditorDraft({ sessionFile })`, also scan `draftsDir` for `pane_*.json` files matching the raw or canonical `sessionFile`; validate `!hasRestorableSession && hasText && cwdMatches` before staging `handoff_<uuid>.json` and unlink `oldDraftPath` only after `runTmux` succeeds.
- Filter `SAFE_ENV_SKIP_KEYS` (including `ANTIGRAVITY_*`, `PI_CODING_AGENT`, `PI_BIN`, `SSH_AUTH_SOCK`, `DISPLAY`, `WAYLAND_DISPLAY`, `XDG_SESSION_ID`, `XDG_VTNR`) and `TERM=dumb` across `collectSafeEnv`, `collectMuxEnvVars`, and `collectSafeMuxEnvArgs`.
- Match `archive.ts` by falling back from `pi-agy.json` `sessionMux.archivedSessions` to `session-mux-archive.json` when empty or missing.
- Gate `SessionMuxPicker` rename blocking and `isLive` progress queries on `item.heartbeat.pid > 0`.

## Why This Works

Separating `SIGHUP`/`quit` teardown from explicit `close`/`delete` preserves unsent prompts through abrupt server kills without resurrecting cleared drafts when tmux reuses `%0`. Treating `pid === 0` dormant chats distinctly from live panes keeps rename, close, archive, and progress status consistent across both sidebars and `Alt+S`.

## Prevention

Keep draft lifecycle, symlink canonicalization, archive fallback, `OpenedSessionsSidebar` dormant close, and `SessionMuxPicker` dormant `r` rename vs live-pane block covered in `pi/extensions/session-mux/tests/session-mux.test.mjs`. Check `workspace.json` `safeEnv` keys after changing env forwarding rules.

## References

0
