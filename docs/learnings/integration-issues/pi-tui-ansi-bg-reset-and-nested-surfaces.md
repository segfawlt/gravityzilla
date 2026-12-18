---
title: Preserving Pi TUI surface backgrounds across ANSI resets, truncation, and nested modals
category: integration-issues
module: pi/extensions/_shared/panel-theme.ts
tags: [pi-tui, ansi, background-fill, safe-reset, truncateToWidth, nested-modals]
problem_type: integration-issue
date: 2026-12-16
---

# Preserving Pi TUI Surface Backgrounds Across ANSI Resets, Truncation, and Nested Modals

## Problem

When painting full-width truecolor background fills (`userMessageBg`, `selectedBg`) across Pi TUI modal overlays nested inside unpainted sidebars or border-framed fallback pickers, two opposite ANSI background leaks occur around `SAFE_RESET` (`\x1b[39;22;23;24;27;29m`).

## Symptoms

- Inner `\x1b[0m` resets from `pi-tui`'s `truncateToWidth()` or styled Markdown blocks reset the active modal background back to the terminal default, leaving uncolored gaps across trailing padding spaces.
- Conversely, pre-converting `\x1b[0m` to `SAFE_RESET` (which intentionally omits SGR `49`) leaks nested modal or `selectedBg` fills across unpainted trailing sidebar gutters or hairline borders.

## Solution

1. **Rewrite resets inside `applySurfaceBg()` (`pi/extensions/_shared/panel-theme.ts`):**
   - When `bgAnsi` is active, rewrite `\x1b[0m` to `${SAFE_RESET}${bgAnsi}` and `\x1b[49m` to `${bgAnsi}`, wrapping the full row in `${bgAnsi}...${FULL_RESET}`.
   - When `bgAnsi` is empty (`""` or `\x1b[49m`), rewrite `\x1b[0m` to `${SAFE_RESET}\x1b[49m` instead of bare `SAFE_RESET`.
2. **Close nested modal fills on unpainted sidebar rows (`pi/extensions/margin-overview/palette.ts`):**
   - Replace `FULL_RESET` with `${SAFE_RESET}\x1b[49m` in `paintLine()` so painted modal boxes embedded inside the unpainted Margin sidebar never leak their background fill across trailing sidebar spaces.
3. **Keep `\x1b[0m` intact before `paintSurface("modal", ...)` (`pi/extensions/model-effort/picker.ts`, `pi/extensions/margin-overview/modals.ts`, `pi/extensions/session-mux/switcher.ts`):**
   - Pass truncated `selectedBg`-styled rows straight into `pt.paintSurface("modal", ...)` instead of pre-replacing `\x1b[0m` with bare `SAFE_RESET`, so narrow truncation inside empty-modal-bg themes hits rule 1 (`${SAFE_RESET}\x1b[49m`) and never bleeds onto trailing padding or right `│` borders.

## Why This Works

`SAFE_RESET` preserves the active background color by resetting only foreground (`39`) and text attributes (`22;23;24;27;29`). That property works inside a painted modal only when the painter re-injects its own `bgAnsi` at every inner reset; on an unpainted outer row (`paintLine` or `!bgAnsi`), omitting `\x1b[49m` leaves any nested background active across the rest of the row.

## Prevention

- Never pre-replace `\x1b[0m` with bare `SAFE_RESET` before rendering nested painted modal rows or `selectedBg`-styled content inside an unpainted wrapper.
- Keep unit tests covering nested painted modals inside unpainted sidebars (`margin-overview.test.mjs`), narrow `selectedBg` truncation inside hairline fallback rows (`model-effort.test.mjs`), and inner `\x1b[0m`/`\x1b[49m` sequences (`shared.test.mjs`).

Related Pi TUI theme elevation guidance: [Guard Pi modal surface tokens against built-in userMessageBg and selectedBg collisions](./pi-theme-surface-token-elevation-and-collision.md).

## References

0
