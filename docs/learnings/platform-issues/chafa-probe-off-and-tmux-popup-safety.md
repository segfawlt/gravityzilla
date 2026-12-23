---
title: Chafa --probe=off Requirement and Non-Blocking Escaped-Safe Tmux Display-Popup Previews
category: platform-issues
module: pi/extensions/chat-media/preview.ts
tags: [chafa, tmux, display-popup, ansi, escape-injection, pi-extensions, chat-media]
problem_type: platform-issue
date: 2026-12-22
---

# Chafa --probe=off Requirement and Non-Blocking Escaped-Safe Tmux Display-Popup Previews

## Problem

Rendering inline terminal previews with `chafa` and opening full-resolution previews in `tmux display-popup` introduced three platform hazards: terminal probing hangs, event-loop freezes, and raw escape injection via filenames or alt text.

## Symptoms

- Calling `chafa -f symbols -` failed immediately with status `2`: `chafa: Failed to open '-': Unknown file format`.
- Spawning `chafa` without `--probe=off` hung for over `2000ms` (hitting timeout) because `chafa` opens `/dev/tty` and waits for terminal capability query responses.
- Running `spawnSync("tmux", ["display-popup", ...])` froze Pi's Node event loop (halting streaming and heartbeats) until the user dismissed the popup.
- Interpolating `JSON.stringify(item.label).slice(1, -1)` into a `-e` script string decoded `\u001b` back into raw `ESC` inside `process.stdout.write`, allowing untrusted filenames or alt text to emit terminal escapes.

## What Didn't Work

- Relying on `stdio: ["ignore", "pipe", "pipe"]` alone did not stop `chafa` from probing `/dev/tty`.
- Using `cmd /c start "" <filePath>` on Windows exposed filenames containing `&`, `|`, `%`, or `^` to `cmd.exe` metacharacter parsing.

## Solution

- Always pass `"--probe=off"`, `"--animate=off"`, `"--polite=on"`, and a real file path (never `"-"`) to `chafa` with `stdio: ["ignore", "pipe", "pipe"]` and a `2000ms` timeout.
- Strip `\r` and non-SGR ANSI sequences and rewrite `\x1b[0m` to `${SAFE_RESET}\x1b[49m` in `sanitizeChafaOutput`.
- Pass viewer parameters (`file`, `bin`, `useKittyFlag`, `label`) via `process.argv` into a static `POPUP_VIEWER_SCRIPT`, strip control characters (`code < 0x20 || code === 0x7f`) via `sanitizeViewerLabel`, and spawn `tmux display-popup` asynchronously with `.on("error", fallback)` and `.on("exit", ...)` fallback.
- Use `spawn("explorer.exe", [filePath])` on Windows instead of `cmd /c start`, and attach `.on("error", () => {})` to viewer children.

## Why This Works

`--probe=off` disables `/dev/tty` escape probing so `chafa` completes in ~16 ms inside non-interactive pipes. Passing arguments via `process.argv` eliminates nested JS string escaping bugs, and async `spawn` keeps Pi responsive while a popup is open.

## Prevention

- Assert `--probe=off` and a real file path in unit tests wrapping `renderChafaSymbols`.
- Test `sanitizeViewerLabel` with embedded `\x1b[31m`, `\n`, and `\t` to confirm raw control bytes never reach the terminal.

## References

0
