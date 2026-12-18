---
title: Pi Session-Mux Hidden Tmux Startup Prompts and project_trust Contract
category: integration-issues
module: pi/extensions/session-mux/tmux-pool.ts
tags: [pi-extensions, session-mux, tmux, project-trust, startup-prompts]
problem_type: integration-issue
date: 2026-12-18
---

# Pi Session-Mux Hidden Tmux Startup Prompts and project_trust Contract

## Problem

When `session-mux` opens a session or new chat in an untrusted project directory inside tmux, `spawnInPoolAndSwap` starts `pi` in the detached `_pi-mux` pool session and waits for `session_start` to call `signalPaneReady()`. Any interactive startup prompt that blocks before `session_start` stalls invisibly in the background pane until the 6-second timeout kills it.

## Symptoms

- Opening a new chat in a folder containing `.agents/skills` or trust-requiring `.pi/` resources fails with:
  `Error: Session switch failed: Spawned tmux pane %25 did not signal ready before timeout.`
- Capturing the hidden `_pi-mux` pane before timeout reveals Pi's `Trust project folder?` selector waiting for keyboard input.
- Pre-extension prompts (`Session cwd does not exist:` or deprecation `Press any key to continue`) trigger the exact same invisible timeout.

## What Didn't Work

- Raising the 6-second `readyTimeoutMs` cannot solve the hang because the pane is detached in `_pi-mux` and never swaps into view for the user to answer.
- Returning `undefined` from a `pi.on("project_trust", ...)` handler breaks Pi's `emitProjectTrustEvent()`, which reads `handlerResult.trusted` unconditionally without null-chaining.
- Auto-trusting directories inside `session-mux` would silently bypass Pi's project security boundary for repositories with local `.pi/extensions` or MCP config.

## Solution

1. **Surface interactive trust prompts from `project_trust`:** Registered `pi.on("project_trust", ...)` in [index.ts](../../../pi/extensions/session-mux/index.ts) to call `signalPaneReady()` only when `ctx.hasUI` is true, `PI_MUX_READY_FILE` is set, and `willPromptForProjectTrust(event.cwd, getAgentDir())` predicts a prompt, always returning `{ trusted: "undecided" }`.
2. **Mirror Pi's trust resolution rules:** Added `willPromptForProjectTrust()` in [tmux-pool.ts](../../../pi/extensions/session-mux/tmux-pool.ts) to return `false` when `settings.json` sets `defaultProjectTrust` to `"always"` or `"never"`, or when walking canonicalized ancestors in `trust.json` hits `true` or `false` (skipping `null` overrides just like Pi's `findNearestTrustEntry`). Missing or corrupt `trust.json` falls back to `true`.
3. **Catch pre-extension startup prompts and capture timeout diagnostics:** Replaced `waitForReadyFileAsync` internals with `waitForReadyOrPromptAsync` polling `capture-pane` for `/Trust project folder\?/`, `/Session cwd does not exist:/`, and `/Press any key to continue/`, and attached the last two non-decorative captured pane lines to timeout errors before killing the pane.

## Why This Works

- Pi's `loadProjectTrustExtensions()` loads global user extensions before running `resolveProjectTrusted()` and later reuses those loaded modules in `loadFinalExtensionSet()` without reloading them. Signaling readiness only when `willPromptForProjectTrust()` predicts an interactive dialog swaps the pane into view immediately for prompts while keeping trusted folders hidden until `session_start` finishes.
- Returning `{ trusted: "undecided" }` satisfies Pi's handler contract and falls through to Pi's native `trust.json` and `showStartupSelector()` prompt.
- Polling `capture-pane` catches blocking dialogs that Pi displays before loading extensions (missing cwd, deprecation keypress pauses).

## Prevention

- Never return `undefined` from a `project_trust` extension handler in Pi; always return `{ trusted: "undecided" }` when deferring to Pi's trust store and UI prompt.
- Keep `signalPaneReady()` active across both early startup prompt points and `session_start` (paired with lifecycle cleanup in [Session-Mux Spawn Rollback, Shutdown Abort, and Ready-Env Leak](../logic-errors/session-mux-spawn-rollback-abort-and-ready-env-leak.md)).
- Test real `pi` spawning in an isolated `tmux -L <socket>` server against an untrusted folder with `.agents/skills` whenever modifying `session-mux` startup signaling.

## References

0
