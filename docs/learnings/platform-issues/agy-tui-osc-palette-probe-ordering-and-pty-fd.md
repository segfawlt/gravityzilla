---
title: Order OSC 10/11/4 palette probing after Kitty detection and avoid /dev/tty writes
category: platform-issues
module: crates/agy-tui/src/terminal_io.rs
tags: [agy-tui, osc, kitty-keyboard, crossterm, pty, ssh, startup, da1]
problem_type: terminal-probing-ordering
date: 2026-12-31
---

# Order OSC 10/11/4 palette probing after Kitty detection and avoid /dev/tty writes

## Problem

When adding startup `OSC 10`/`11`/`4` terminal color probing inside `TerminalGuard::enter()` in `crates/agy-tui/src/terminal_io.rs`, probing before `crossterm::terminal::supports_keyboard_enhancement()`, using a short fixed 60 ms timeout, opening `/dev/tty`, or stalling on an unterminated `ESC ]` caused delayed-reply corruption, lost startup keystrokes, and non-`setsid` PTY failures.

## Symptoms

- On SSH or slow PTY links (`> 60 ms` RTT), an OSC + `DA1` probe running before `supports_keyboard_enhancement()` timed out, letting its delayed `DA1` (`\x1b[?...c`) cause `supports_keyboard_enhancement()` to return `Ok(false)` and leak `\x1b]10;rgb:...` bytes as `Alt+]` keystrokes into `crossterm::event::read()`.
- Any keystrokes typed during hub `bootstrap()` sat unread on `STDIN_FILENO`; a raw `libc::read` OSC probe running before `crossterm` dropped those bytes instead of preserving them.
- A stray incomplete `\x1b]` byte sequence before the terminal's OSC reply halted `parse_osc_palette_stream` before `DA1` arrived.
- Writing queries to `/dev/tty` misses PTY slave harnesses launched without `setsid()`.

## What Didn't Work

- Running `probe_terminal_osc_palette()` with a fixed `60 ms` timeout before `supports_keyboard_enhancement()`.
- Keeping `parse_osc_palette_stream` blocked on any `ESC ]` lacking `BEL`/`ST` even when a subsequent `ESC` starts a new sequence.

## Solution

Inside `TerminalGuard::enter()` (`crates/agy-tui/src/terminal_io.rs`):

1. Enable raw mode first, then call `supports_keyboard_enhancement()` **before** probing OSC colors (and before spawning `crossterm::event::read()`, see [Spawn crossterm event reader after TerminalGuard::enter to prevent startup deadlock](../logic-errors/agy-tui-crossterm-reader-startup-deadlock.md)).
2. Skip OSC probing entirely when `supports_keyboard_enhancement()` returns `Err(_)` (silent non-answering PTY, `0 ms` extra delay).
3. Scale the OSC probe timeout from the measured Kitty round-trip: `kitty_elapsed.saturating_mul(4).clamp(250ms, 1500ms)`.
4. Write `OSC_PALETTE_QUERY` to `io::stdout()` (flushed) and poll/read `libc::STDIN_FILENO` directly instead of opening `/dev/tty`.
5. In `parse_osc_palette_stream`, when scanning inside `ESC ]` and encountering `0x1b` not followed by `\` (and not at end-of-buffer), record `aborted_at = Some(j)`, advance `i = j`, and continue scanning so a stray `Alt+]` never hides the real OSC + `DA1` reply.

## Why This Works

- `supports_keyboard_enhancement()` drains pre-existing startup typeahead into crossterm's `InternalEventReader::skipped_events`, measures whether the terminal answers `DA1` and at what RTT, and completes Kitty keyboard negotiation before any OSC bytes are put on the wire.
- Terminating the OSC query batch with `DA1` (`\x1b[c`) and waiting for the full trailing `c` byte prevents leftover `62;22c` bytes from reaching `event::read()`.
- Using `stdout`/`STDIN_FILENO` works identically in interactive terminals and PTY test harnesses spawned without `setsid()`.

## Prevention

- Run `parse_osc_palette_stream` unit tests across every byte split (`1..full.len()`) asserting `!saw_da1` before the final byte, plus a stray `\x1b]` preceding a valid OSC + `DA1` reply.
- Test `probe_terminal_osc_palette_fds` on real `libc::pipe` pairs for full reply, `DA1`-only fast exit, and silent timeout, and verify both OSC-capable and non-Kitty `DA1`-only PTYs end-to-end.

## References

0
