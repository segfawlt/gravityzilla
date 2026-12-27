---
title: Tmux modifyOtherKeys translates Ctrl+Backspace (0x08) into CSI-u ctrl+h instead of ctrl+backspace
category: platform-issues
module: pi/extensions/_shared/word-edit.ts
tags: [tmux, pi-tui, pi-extensions, ctrl-backspace, ctrl-h, csi-u, modifyOtherKeys, keybindings]
problem_type: platform-issue
date: 2026-12-21
---

# Tmux modifyOtherKeys Translates Ctrl+Backspace (`0x08`) Into CSI-u `ctrl+h` Instead of `ctrl+backspace`

## Problem

Binding only `ctrl+backspace` in Pi's `keybindings.json` and custom Pi extension input components (`btw-chat`, `model-effort`, `session-mux`) failed to trigger backward word deletion inside live `tmux 3.8a` panes, even though `extended-keys on` and `extended-keys-format csi-u` were active and `Ctrl+Delete` (`\x1b[3;5~`) worked normally.

## Symptoms

- Sending outer CSI-u `Ctrl+Backspace` (`\x1b[127;5u`) directly to Pi deleted the previous word as expected (`hello world` became `hello`).
- Pressing `Ctrl+Backspace` through a live `tmux 3.8a` client left `hello world` unchanged in Pi's editor and custom input boxes, while plain `Backspace` (`\x7f`) deleted a single character.

## What Didn't Work

Assuming `set -s extended-keys on` and `set -g extended-keys-format csi-u` would make `tmux` forward Kitty keyboard protocol negotiations (`\x1b[>7u`) to the outer terminal and relay `Ctrl+Backspace` as `\x1b[127;5u`.

A raw PTY probe showed `tmux 3.8a` asks the outer terminal for xterm `modifyOtherKeys=2` (`\x1b[>4;2m`) rather than Kitty protocol. When the outer terminal sends legacy `0x08` (`^H`) for `Ctrl+Backspace`, `tmux` re-encodes it for the pane as CSI-u `ctrl+h` (`\x1b[104;5u`), which does not match `ctrl+backspace` in `pi-tui`.

## Solution

Include `ctrl+h` alongside `ctrl+backspace` (checked ahead of plain `backspace`) in Pi's backward word-delete configuration and custom input handlers:

- In `~/.pi/agent/keybindings.json`:
  ```json
  {
    "tui.editor.deleteWordBackward": [
      "ctrl+backspace",
      "ctrl+h",
      "ctrl+w",
      "alt+backspace"
    ]
  }
  ```
- In custom Pi extension inputs (`pi/extensions/btw-chat/render.ts`, `pi/extensions/model-effort/picker.ts`, and `pi/extensions/session-mux/switcher.ts`):
  ```ts
  if (
  	matchesKey(data, "ctrl+backspace") ||
  	matchesKey(data, "ctrl+h") ||
  	matchesKey(data, "alt+backspace") ||
  	matchesKey(data, "ctrl+w")
  ) {
  	// delete previous word (btw-chat keeps ctrl+w for closing threads)
  }
  ```

## Why This Works

In `pi-tui`, `\x1b[104;5u` parses as `ctrl+h`, `\x1b[127;5u` parses as `ctrl+backspace`, and plain `Backspace` (`\x7f`) parses only as `backspace` (`matchesKey("\x7f", "ctrl+h")` is `false`). Checking `ctrl+h` ahead of `backspace` catches `0x08` forwarded by `tmux` under `modifyOtherKeys=2` without affecting plain single-character deletion or changing terminal emulator settings.

## Prevention

- When adding `ctrl+backspace` handling to any new Pi custom input box, pair it with `matchesKey(data, "ctrl+h")` ahead of `backspace` (and keep `ctrl+w` / `alt+backspace` where not already reserved).
- When debugging modified-key failures inside `tmux`, probe both the sequence `tmux` sends to the outer terminal and the bytes `tmux` delivers to the pane via a PTY test before assuming Kitty protocol is active.

## Verification

- Real `tmux 3.8a` + real `pi` PTY probe with `ctrl+h` added to `tui.editor.deleteWordBackward`: outer `0x08` turned `hello world` into `hello`, outer `0x7f` turned `hello world` into `hello worl`, and outer `\x1b[127;5u` turned `hello world` into `hello`.
- `npm run check` exited `0`, `btw-chat` + `model-effort` passed `39/39`, and `SessionMuxPicker search and rename` passed `1/1`.

## References

0
