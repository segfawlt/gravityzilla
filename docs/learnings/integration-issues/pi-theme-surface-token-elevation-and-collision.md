---
title: Guard Pi modal surface tokens against built-in userMessageBg and selectedBg collisions
category: integration-issues
module: pi/extensions/_shared/panel-theme.ts
tags: [pi-theme, surface-tokens, selectedBg, userMessageBg, customMessageBg, dms-matugen]
problem_type: integration-issue
date: 2026-12-16
last_updated: 2026-12-16
---

# Guard Pi Modal Surface Tokens Against Built-in `userMessageBg` and `selectedBg` Collisions

## Context

Pi's theme schema exposes seven background tokens (`toolPendingBg`, `toolSuccessBg`, `toolErrorBg`, `userMessageBg`, `customMessageBg`, `selectedBg`, `searchMatchBg`) rather than dedicated overlay surface slots. Modal popups (`model-effort` Model Picker, `session-mux` Session Picker, and `margin-overview` Topics/Used drawers) use `PanelTheme.paintSurface("modal", ...)` for darker modal fills while docked sidebars stay unpainted.

## Guidance

- Map modal overlays to `userMessageBg` only when `userMessageBg !== selectedBg`; otherwise fall back to `toolPendingBg`.
- Never use `customMessageBg` as a neutral overlay background.
- Keep `╭─╮│╰─╯` and `├─┤` rounded box borders painted inside `"modal"` fill (`modals.ts`, `picker.ts`, `switcher.ts`), because Pi lacks a full-screen dimming scrim.
- Include resolved surface ANSI strings (`selectedBgAnsi`, `modalBgAnsi`) in `PanelTheme.signature` so cached renders invalidate on theme switches.

## Why This Matters

- In `dms-matugen`, `dms-theme` supplies dark Material 3 container steps (`#111317` `toolPendingBg`, `#171a1e` `userMessageBg`, `#1d2025` `selectedBg`).
- In Pi's built-in `dark.json` and `light.json` themes, `customMessageBg` is purple and `userMessageBg` equals `selectedBg` (`blueBg`). Using `customMessageBg` turns every popup purple, while using `userMessageBg` unconditionally makes highlighted rows indistinguishable from the modal fill.

## When to Apply

Apply this mapping whenever adding or updating full-surface TUI pickers or modal overlays that consume `@earendil-works/pi-coding-agent`'s `Theme` API.

## Examples

```ts
const selectedBgAnsi = normalizeBgAnsi(theme.getBgAnsi("selectedBg"));
const fallbackModalBgAnsi = normalizeBgAnsi(theme.getBgAnsi("toolPendingBg"));
const userBgAnsi = normalizeBgAnsi(theme.getBgAnsi("userMessageBg"));
const modalBgAnsi = userBgAnsi && userBgAnsi !== selectedBgAnsi ? userBgAnsi : fallbackModalBgAnsi;
```

Related ANSI reset hygiene: [Preserving Pi TUI surface backgrounds across ANSI resets, truncation, and nested modals](./pi-tui-ansi-bg-reset-and-nested-surfaces.md).

## References

0
