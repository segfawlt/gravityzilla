---
title: Pi Custom Footer Shadows ctx.ui.setStatus Outside Built-In Footer
category: integration-issues
module: pi/extensions/gemini-web/index.ts
tags: [pi-extensions, footer, setStatus, margin-overview, gemini-web]
problem_type: integration-issue
date: 2026-12-18
---

# Pi Custom Footer Shadows `ctx.ui.setStatus` Outside Built-In Footer

## Problem

Status badges published with `ctx.ui.setStatus(key, text)` never appear when `margin-overview` is active in Pi TUI mode, leaving provider-specific status text invisible while the built-in Pi footer is replaced.

## Symptoms

- `pi/extensions/gemini-web/index.ts` called `ctx.ui.setStatus("gemini-web", "gw: tasks")` in `session_start` and `model_select`, yet neither the idle badge nor live task counts rendered in the terminal footer.
- Only slots registered through `pi/extensions/_shared/footer.ts` (`margin-overview:model`, `margin-overview:ctx`, `margin-overview:branch`) appeared on the bottom bar.

## What Didn't Work

Updating `ctx.ui.setStatus(STATUS_KEY, ...)` more frequently or passing themed ANSI strings did not surface the badge because `margin-overview`'s custom footer factory ignores `footerData.getExtensionStatuses()`.

## Solution

1. Register a composable footer slot via `registerFooterSlot` in [pi/extensions/gemini-web/index.ts](../../../pi/extensions/gemini-web/index.ts) (`id: "gemini-web:status"`, `side: "left"`, `priority: 20`) guarded by `if (snapshot.provider !== PROVIDER) return ""`, while continuing to update `ctx.ui.setStatus` for headless/built-in footer compatibility.
2. Call `getActiveTui()?.requestRender()` when the badge text changes and unregister the slot on `session_shutdown` (because `footerSlots` lives on `globalThis[Symbol.for("pi.extensions.footerSlots.v1")]`).

## Why This Works

In `tui` mode, [pi/extensions/margin-overview/index.ts](../../../pi/extensions/margin-overview/index.ts) installs a custom `ctx.ui.setFooter` component that delegates rendering exclusively to `renderFooterLine()` in [pi/extensions/_shared/footer.ts](../../../pi/extensions/_shared/footer.ts). Registering a prioritized slot there places the status text beside the active model pill across all terminal widths without coupling `gemini-web` to `margin-overview`.

## Prevention

- Any Pi extension displaying persistent footer state must register a `registerFooterSlot` entry (returning `""` when another provider owns the turn and cleaning up on `session_shutdown`), in addition to calling `ctx.ui.setStatus`.
- Verify footer slot output and provider gating in extension unit tests using `getFooterSlots`.

## References

0
