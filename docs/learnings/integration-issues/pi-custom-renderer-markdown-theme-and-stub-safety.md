---
title: Pi Custom Message Renderers Need PanelTheme Markdown and TUI-Only Action Widgets
category: integration-issues
module: pi/extensions/gemini-web/ui.ts
tags: [pi-extensions, pi-tui, markdown, theme, widgets, gemini-web, testing]
problem_type: integration-issue
date: 2026-12-23
---

# Pi Custom Message Renderers Need PanelTheme Markdown and TUI-Only Action Widgets

## Problem

Registering a custom `registerMessageRenderer` for `gemini-web:recovered` rendered raw plain text inside a tinted `customMessageBg` box, while introducing a clickable `aboveEditor` action bar risked crashing mock-theme tests and breaking non-TUI test assertions.

## Symptoms

- Synced Gemini Web replies displayed literal `**bold**`, `##` headings, and unaligned `|` tables inside purple `customMessageBg` boxes instead of formatted Markdown.
- Calling Pi's global `getMarkdownTheme()` inside a custom renderer crashes unit tests that pass a minimal `{ fg, bg, bold }` mock theme without calling `initTheme()`.
- Importing `{ theme } from "@earendil-works/pi-coding-agent"` fails in Node ESM tests (`SyntaxError: does not provide an export named 'theme'`).
- Mounting an always-on `aboveEditor` widget without checking `ctx.mode === "tui"` breaks tests asserting `widgetCalls.at(-1)?.lines === undefined` on mock contexts that omit `mode`.
- Wrapping `AltLeaderComponent` inside `ctx.ui.custom` for narrow overlays without forwarding `handleMouse` leaves clickable hit-targets dead when `52 <= cols < 80`.

## What Didn't Work

- Using `new Text(...)` inside `registerMessageRenderer` overrides `CustomMessageComponent`'s default `Markdown` fallback, bypassing headings, tables, syntax highlighting, and `transformDetailsMarkdown`.
- Calling `setWidget` inside `renderLiveUi` on 1-second elapsed ticks recreates widget instances unnecessarily instead of invalidating a single component when state signatures change.

## Solution

1. **Use unboxed `Markdown` with `createPanelTheme(theme).buildMarkdownTheme()`** in [ui.ts](../../../pi/extensions/gemini-web/ui.ts): render assistant turns without `customMessageBg`, run `transformDetailsMarkdown` with `isExpanded: () => Boolean(options?.expanded)`, render synced user prompts (`details.role === "user"`) with `userMessageBg`/`userMessageText` Markdown, and read the live theme instance in tests from `globalThis[Symbol.for("@earendil-works/pi-coding-agent:theme")]` after `initTheme("dark")`.
2. **Gate persistent `aboveEditor` action bars on `ctx.mode === "tui"`** in [index.ts](../../../pi/extensions/gemini-web/index.ts): keep `gemini-web-actions` separate from `gemini-web-status`, reuse one `GeminiWebActionBar` component instance, call `invalidate()` only when `running|syncing|hasChat` changes, and unmount on `model_select` away and `session_shutdown`.
3. **Forward `handleMouse` on overlay wrappers and cover full inner width** in [margin-overview/index.ts](../../../pi/extensions/margin-overview/index.ts) and [alt-leader.ts](../../../pi/extensions/margin-overview/alt-leader.ts): pass `handleMouse: (event) => comp.handleMouse(event)` in `openLeaderOverlay`, and clamp `pushSegRow` `maxCol` to `Math.max(2, w)` because `paintLine` fills columns `2..w-1` with no right border.

## Why This Works

`createPanelTheme(theme)` detects live Pi `Theme` objects via `getFgAnsi`/`getBgAnsi` and falls back to its built-in dark/light stub palette for minimal mock themes. Gating `gemini-web-actions` on `ctx.mode === "tui"` aligns with `session-mux`, `margin-overview`, and `chat-media`, while reusing one component instance avoids flickering or losing widget focus during 1-second elapsed ticks.

## Prevention

- Test `renderRecoveredGeminiWebMessage` with both a minimal `{ fg, bg, bold }` mock theme and the real `initTheme("dark")` theme instance in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs), asserting no raw `**`/`##` delimiters, no `customMessageBg` on assistant turns, and `userMessageBg` on user prompts.
- Test `GeminiWebActionBar` and `AltLeaderComponent` click coordinates across wide and narrow widths, asserting trailing chips drop cleanly without stale hitboxes.
- Related: [Pi Theme Surface Token Elevation and Collision](./pi-theme-surface-token-elevation-and-collision.md) and [Pi Custom Footer Shadows ctx.ui.setStatus Outside Built-In Footer](./pi-custom-footer-shadows-set-status.md).

## References

0
