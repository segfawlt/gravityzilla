---
title: "RightDock far-right rail swap, equalCenterSplit, and fullscreen coexistence"
category: integration-issues
module: pi/extensions/_shared/right-dock.ts
tags: [pi-tui, right-dock, far-right, suppress-left, equal-center-split, btw-chat, alt-leader, margin-overview]
problem_type: design-decision
date: 2026-12-22
---

# RightDock Far-Right Rail Swap, `equalCenterSplit`, and Fullscreen Coexistence

## Context

Opening `/btw` beside the left session rail previously left `/btw` capped at 44 columns while the main chat grew much wider. Opening `Alt+Space` (`Keys`) while `/btw` was active replaced `/btw` on the same right slot instead of staying visible beside it, and adding a fourth simultaneous pane would reflow both chats on every tap.

## Guidance

1. Bump `DOCK_VERSION` to `6` whenever `RightDock.#splitRoot` entry layout changes so `/reload` evicts stale dock instances.
2. Add a fourth `HStack` slot (`side: "far-right"`, `#farRightHost`) reserved for transient auxiliary rails (`alt-leader-aux`) with `suppressLeft: true`.
3. Resolve effective panes through `#getEffectivePanes()`, which hides `"left"` only in layout state whenever the active `"far-right"` pane sets `suppressLeft: true` and an active `"right"` pane exists. Never mutate persisted `userHidden` / `sidebarHidden` state on disk.
4. Keep `computeCompactLeftWidth(cols)` (`Math.min(25, Math.max(22, Math.floor(cols * 0.16)))`) identical across `session-mux` (when `context?.rightPaneId === "btw-chat"`), `btw-chat` (`sideRail` when `both || context?.farRightVisible`), and `alt-leader-aux`. Combined with `equalCenterSplit: true` on `btw-chat`, swapping Left for far-right `Keys` preserves exact Main and `/btw` column widths (`[25, 68, 67]` <-> `[68, 67, 25]` at 160 cols, `[22, 59, 59]` <-> `[59, 59, 22]` at 140 cols) with zero text re-wrap.
5. Keep `getHeaderRows(side)` returning `1` only for `side === "right"`. On `AltLeaderComponent`, subtract `dock.getHeaderRows("right")` only when `!btwOpen` so `far-right` uses full terminal height.
6. Preserve `#fullscreenPaneId` while `far-right` opens (reserving `farRightBasis` up to 35% of viewport width), because `activeRight` stays `"btw-chat"`. Clear `leaderPinned` before dispatching `,` or `h` while `btwOpen` is true so left-sidebar keys immediately un-suppress Left.
7. Include `#farRightHost` in `#isOwnHost()`, `#lastActiveFarRightId` in `sync()` `visibilityChanged`, and combined `rightBasis + farRightBasis` in `stack.handleMouse` center-click blur math.

## Why This Matters

Reading raw `#getActivePane("left")` instead of `#getEffectivePanes().left` lets Left steal focus while hidden. Sharing `right` instead of `far-right` hides `/btw` during `Alt+Space`, while unequal rail widths or missing `equalCenterSplit` trigger jarring chat reflow on every leader chord. Omitting `farRightBasis` from center-click blur bounds turns clicks on the right edge of `/btw` into accidental blur events.

## When to Apply

Apply when registering or resizing `left`, `right`, or `far-right` panes on `RightDock`, changing `AltLeaderComponent` dock placement, or updating `margin-overview`, `btw-chat`, or `session-mux` width callbacks.

## Examples

- See [pi/extensions/_shared/right-dock.ts](../../pi/extensions/_shared/right-dock.ts) (`#getEffectivePanes`, `#computeSideWidths`, `#buildSplitRoot`), [pi/extensions/margin-overview/index.ts](../../pi/extensions/margin-overview/index.ts) (`alt-leader-aux`), [pi/extensions/btw-chat/index.ts](../../pi/extensions/btw-chat/index.ts) (`equalCenterSplit`), and [pi/extensions/session-mux/index.ts](../../pi/extensions/session-mux/index.ts) (`computeCompactLeftWidth`).
- Related: [Margin Overview owns /btw non-docked footer width and shares RightDock defaults](./pi-margin-btw-footer-and-dock-width-coupling.md) and [Docked ScrollView Layout Delegation, Focus Ownership, and Fullscreen Sync in RightDock](./pi-right-dock-scrollview-selection-and-fullscreen.md).

## References

0
