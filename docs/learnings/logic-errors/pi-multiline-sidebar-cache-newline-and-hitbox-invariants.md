---
title: "Multi-line Pi sidebar cards require single-line sanitization, group-branch cache hashing, and Line-1 close hitboxes"
category: logic-errors
module: pi/extensions/session-mux/sidebar.ts
tags: [pi-extensions, session-mux, pi-tui, multiline-cards, cache-invalidation, hit-testing, scroll]
problem_type: logic-error
date: 2026-12-21
---

# Multi-line Pi Sidebar Cards Require Single-Line Sanitization, Group-Branch Cache Hashing, and Line-1 Close Hitboxes

## Problem

Upgrading `OpenedSessionsSidebar` from 1-line rows to flush-left variable `1..3`-line cards with blank card spacers exposed four failure modes absent in single-line lists: embedded newlines in titles or active steps, stale cached repo headers after Git TTL expiry, accidental close clicks on non-title or spacer lines, and clipped bottom card lines when a directory header fills a tight viewport.

## Symptoms

- Multi-line `title` or `activeStepText` strings insert literal `\n` characters into a card line, increasing `render()` output height and shifting `#rowHitMap` y-coordinates.
- Changing repository identity or `repoLabel` after the 5-second `inspectGitCheckoutCached` TTL expires updates `this.#groups`, yet `#computeStructureSig` stays unchanged so `livePollTimer` skips `requestRender()` and serves stale `#cachedLines`.
- Reusing a full-card close column range lets clicks on continuation or status rows trigger `onClose` instead of switching sessions, while putting spacer rows in `#rowHitMap` lets gap clicks switch sessions.
- When `listBudget` equals the selected card's height (`1..3` lines) and a directory header precedes the selected card, scrolling to `selectedRange.minTop` displays the header and clips the card's bottom line.

## What Didn't Work

- Hashing only `items` inside `#computeStructureSig`: `repoKey` and `repoLabel` live on `DirectoryGroup` entries rather than `OpenedSessionItem`.
- Relying on `wrapTextWithAnsi()`, `truncateToWidth()`, and `padExact()` alone without stripping control characters first: embedded `\n`, `\r`, or `\t` breaks line-count and width assumptions.
- Treating a fixed card height as sufficient for scroll clamping or keeping `closeColEnd = innerW` after removing the leading space in `paintSidebarLine()`: variable cards need `cardHeight = selectedRange.end - selectedRange.start`, and flush-left `innerW = w - 2` places `×` at `innerW - 1` rather than `innerW`.

## Solution

1. Pass both `item.title` (inside `splitCardTitle()` before `wrapTextWithAnsi()`) and `prog.activeStepText` (inside `resolveBusyStepText()`) through `toSingleLineText()` to replace ASCII control characters (`< 32` or `127`) with spaces and collapse whitespace.
2. Hash rendered `DirectoryGroup` fields (`repoKey`, `repoLabel`) alongside rendered `items` fields (including `stepsFromPrevTurn`, `outcomeKind`, `outcomeLabel`, and `diagErrors`) inside `#computeStructureSig(items, groups)`.
3. Populate `#rowHitMap` only for `kind === "card-line"` rows (never `kind === "spacer"`), using `closeColStart: Math.max(1, innerW - 2)` and `closeColEnd: Math.max(1, innerW - 1)` only on Line 1 (`isCloseLine === true`) where flush-left `innerW = w - 2` renders `×`; set `closeColStart: Number.POSITIVE_INFINITY` and `closeColEnd: -1` on Line 2 and info rows.
4. In scroll clamping, compute `cardHeight = selectedRange.end - selectedRange.start`, and when `listBudget >= cardHeight` choose `wantTop = selectedRange.end - selectedRange.minTop <= listBudget ? selectedRange.minTop : selectedRange.start` so tight heights drop the header instead of clipping the selected card.

## Why This Works

Single-line sanitization keeps every card strictly `1..3` terminal lines tall (up to 2 wrapped title lines plus an optional dedicated info row), preserving `render()` height and mouse hit-map alignment. Hashing rendered `groups` fields ties cache invalidation to memoized repository grouping, excluding `spacer` rows keeps gap clicks inert, and per-line close bounds match the rendered `×` glyph on Line 1.

## Prevention

- Reuse these four invariants if `SessionMuxPicker` (`pi/extensions/session-mux/switcher.ts`) is later converted to multi-line cards.
- Keep regression tests in `pi/extensions/session-mux/tests/session-mux.test.mjs` covering `\n`/`\t` title and active-step sanitization, stale `stepsFromPrevTurn` suppression, `listBudget === 3` confirm scrolling for 3-line cards, inert spacer clicks, and clicking `x = innerW - 1` on Line 2/3 without triggering `onClose`.

See also: [Pi Step Progress Parity and `outcome.json` Cache Invalidation Across Overview and Brain Worker](./pi-step-progress-parity-and-outcome-cache.md).

## References

0
