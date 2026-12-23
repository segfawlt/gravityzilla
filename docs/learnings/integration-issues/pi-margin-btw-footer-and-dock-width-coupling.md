---
title: "Margin Overview owns /btw non-docked footer width and shares RightDock defaults"
category: integration-issues
module: pi/extensions/margin-overview/index.ts
tags: [pi-extensions, right-dock, margin-overview, btw-chat, session-mux, width, footer]
problem_type: integration-issue
date: 2026-12-21
last_updated: 2026-12-22
---

# Margin Overview Owns `/btw` Non-Docked Footer Width and Shares `RightDock` Defaults

## Problem

Shrinking `margin-overview` from `30%`/`34%` to `23%`/`26%` to give `session-mux` more horizontal space exposed two cross-extension width traps across `right-dock.ts`, `margin-overview/index.ts`, and `btw-chat/index.ts`.

## Symptoms

- Tightening `RightDock`'s default fallback width (`0.30` / `0.34` in `pi/extensions/_shared/right-dock.ts`) shrinks `/btw` (`btw-chat`) alongside `margin-overview` and breaks standalone `RightDock` width tests.
- Tightening `sidebarW` unconditionally inside `margin-overview/index.ts` `mountFooter()` (`Math.min(44, Math.max(28, Math.floor(cols * 0.26)))`) leaves the non-docked footer wider than `/btw`'s `34%` / `minWidth: 34` overlay, letting the footer bleed underneath `/btw`.

## What Didn't Work

- Changing `RightDock` defaults globally to fit the narrower `margin-overview` layout.
- Assuming `margin-overview/index.ts`'s non-docked `mountFooter()` width formula applies only to Margin Overview.

## Solution

1. Leave `RightDock`'s default fallback widths (`0.30` / `0.34`) unchanged so `btw-chat` and standalone `RightDock` callers keep their wider reading column.
2. Register explicit `preferredWidth` callbacks on `margin-overview` (`both ? min(36, max(26, floor(cols * 0.23))) : min(44, max(28, floor(cols * 0.26)))`) and `session-mux` (`both ? min(34, max(26, floor(cols * 0.23))) : min(36, max(26, floor(cols * 0.24)))`).
3. In `margin-overview/index.ts` `mountFooter()`, branch on `isSidebarVisibleNow(tui)` vs `btwOpen`: reserve `26%` (`28..44`) when Margin is visible, and preserve `Math.max(34, Math.floor(cols * 0.5))` when only `/btw` is open in non-docked overlay fallback mode (matching `btw-chat/index.ts` `width: "50%"`).
4. When docked, `btw-chat` opts into `equalCenterSplit: true` with `computeCompactLeftWidth` so Main and `/btw` split the space outside the compact rail 50/50 without widening `RightDock`'s default `0.30`/`0.34` fallbacks. See also [RightDock far-right rail swap, equalCenterSplit, and fullscreen coexistence](./pi-right-dock-far-right-rail-swap-and-equal-split.md).

## Why This Works

`margin-overview` owns the shared custom footer (`setFooter`), including the non-docked width reservation when `/btw` replaces the right sidebar via `margin:suspend`. Scoping width changes to per-extension `preferredWidth` and branching on `marginVisible` vs `btwFallback` decouples Margin Overview's compact density from `/btw`'s wider chat column.

## Prevention

- Before changing `RightDock` fallback ratios or `margin-overview/index.ts` `mountFooter()` width math, check `btw-chat/index.ts` (`dock.register` and `overlayOptions`) and `session-mux/index.ts` (`dock.register`).
- See also: [Pi Docked Sidebars Swallow Global Extension Shortcuts Without Forwarding to CustomEditor](./pi-right-dock-extension-shortcut-forwarding.md).

## References

1
