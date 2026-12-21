---
title: Tmux 3.8a exact session targets need a trailing colon and split-window -d reverses pane order
category: platform-issues
module: pi/extensions/session-mux/tmux-workspace.mjs
tags: [tmux, session-mux, display-message, split-window, layout-restore]
problem_type: platform-issue
date: 2026-12-21
---

# Tmux 3.8a Exact Session Targets Need a Trailing Colon and Split-Window -d Reverses Pane Order

## Problem

Automated tmux workspace restore failed on two subtle tmux 3.8a behaviors inside `pi/extensions/session-mux/tmux-workspace.mjs`: querying window/pane formats with `-t =<session>` returned empty strings, and restoring 3+ split panes with `split-window -d -t <windowId>` inserted panes in reversed order (`[0, 2, 1]`).

## Symptoms

- `tmux display-message -t =0 -p "#{session_windows}|#{window_panes}|#{pane_start_command}"` printed `||` instead of `1|1|`, causing `on-new-session` eligibility checks and `bootWinId` capture to silently skip restore or fail to move/kill the boot window.
- After restoring a 3-pane window saved as `[proj-b, proj-a, proj-c]`, `list-panes` reported `0:proj-b`, `1:proj-c`, `2:proj-a`, breaking the `window_layout` pane mapping.

## What Didn't Work

Passing exact session target `=0` without a trailing colon works for session-level commands such as `rename-session` or `switch-client`, so we assumed `display-message -t =0` would resolve the session's active window and pane. Passing `-t <windowId>` with `-d` to `split-window` looked like it would append splits sequentially, because `-d` keeps focus off the newly created pane.

## Solution

Append a trailing colon (`-t =0:`, `-t =${sessionRef}:`) on `display-message` calls that expand window or pane format variables, and chain `split-window -d` against the previous created pane ID returned by `-P -F "#{pane_id}"`:

```js
const bootWinId = runTmux(["display-message", "-t", `=${sessionRef}:`, "-p", "#{window_id}"], tmuxSocket, 2000);
const meta = runTmux(
	["display-message", "-t", "=0:", "-p", "#{session_windows}\t#{window_panes}\t#{pane_start_command}"],
	tmuxSocket,
	2000,
);
```

```js
let prevPaneId = winId;
if (restPanes.length > 0) {
	const panesOut = runTmux(["list-panes", "-t", winId, "-F", "#{pane_id}"], spawnCtx.tmuxSocket, 2000);
	const last = panesOut.split("\n").map((s) => s.trim()).filter(Boolean).pop();
	if (last) prevPaneId = last;
}
for (const pane of restPanes) {
	const createdPaneId = runTmuxWithCleanup(
		["split-window", "-d", "-P", "-F", "#{pane_id}", "-t", prevPaneId],
		buildPaneSpawnSpec(pane, spawnCtx),
		spawnCtx.tmuxSocket,
	);
	if (createdPaneId) prevPaneId = createdPaneId;
}
```

## Why This Works

In tmux target parsing, `=<name>` matches the exact session object, whereas `=<name>:` resolves to that session's active window and pane so window/pane format strings evaluate. In `split-window -d -t <windowId>`, `-d` leaves pane `0` active, so each subsequent split inserts right after pane `0` and pushes earlier splits downward; targeting `prevPaneId` always appends at the end in saved `0, 1, 2...` order matching `window_layout`.

## Prevention

Run the live isolated `tmux -L` workspace E2E test in `pi/extensions/session-mux/tests/session-mux.test.mjs`, which asserts exact restored window names, `automatic-rename off`, and 3-pane cwd/index order (`0`, `1`, `2`) after `kill-server` and auto-restore.

## References

0
