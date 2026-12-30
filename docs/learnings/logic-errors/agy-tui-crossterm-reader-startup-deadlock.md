---
title: Spawn crossterm event reader after TerminalGuard::enter to prevent startup deadlock
category: logic-errors
module: crates/agy-tui/src/main.rs
tags: [agy-tui, crossterm, startup, deadlock, concurrency, kitty-keyboard, pty]
problem_type: concurrency-ordering
date: 2026-12-26
---

# Spawn crossterm event reader after TerminalGuard::enter to prevent startup deadlock

## Problem

`agy-tui` spawned a background thread running `crossterm::event::read()` before calling `TerminalGuard::enter()`, which calls `crossterm::terminal::supports_keyboard_enhancement()`. On startup, the reader thread raced with keyboard-enhancement detection for the terminal's response bytes and could hang startup with a blank screen.

## Symptoms

- In isolated PTY runs against `target/release/agy-tui`, startup emitted exactly 7 bytes (`\x1b[?u\x1b[c`) and stayed blank past the 8-second initial-render timeout (`raw_pty_bytes=7` on 2 of 3 runs).
- One run won the scheduling race (`raw_pty_bytes=30092`) and rendered normally, masking the bug as intermittent.

## What Didn't Work

Re-running the PTY harness without changing startup ordering only reproduced the flake intermittently, because the outcome depended on whether the spawned `event::read()` thread acquired crossterm's internal event reader before `supports_keyboard_enhancement()`.

## Solution

Initialize `TerminalGuard::enter()` and apply `app.set_kitty_enhanced(guard.caps.kitty_keyboard)` before creating and spawning the `crossterm::event::read()` thread in `crates/agy-tui/src/main.rs`:

```rust
let guard = TerminalGuard::enter()?;
app.set_kitty_enhanced(guard.caps.kitty_keyboard);

let (term_tx, mut term_rx) = mpsc::unbounded_channel::<Event>();
std::thread::spawn(move || {
    while let Ok(ev) = event::read() {
        if term_tx.send(ev).is_err() {
            break;
        }
    }
});
```

## Why This Works

In `crossterm 0.29.0`, `supports_keyboard_enhancement()` writes `\x1b[?u\x1b[c` and calls `poll_internal(Some(Duration::from_millis(2000)), &KeyboardEnhancementFlagsFilter)`, looping on `Err(_) => {}`. Its own doc warns that the call blocks and can time out while `event::read` or `event::poll` is running concurrently. Because `event::read()` uses `EventFilter` (matching only `InternalEvent::Event(_)`), a reader thread started first competes for the shared internal reader and discards or delays `PrimaryDeviceAttributes` / `KeyboardEnhancementFlags` responses. Running `TerminalGuard::enter()` to completion first guarantees exclusive access to stdin during capability probing while preserving `guard`'s drop order at exit.

## Prevention

Always finish all synchronous terminal capability queries (`supports_keyboard_enhancement`, cursor-position probes, `enable_raw_mode`) inside `TerminalGuard::enter()` before spawning any background `crossterm::event::read()` or `poll()` loop. For OSC palette probing after Kitty detection, see [Order OSC 10/11/4 palette probing after Kitty detection and avoid /dev/tty writes](../platform-issues/agy-tui-osc-palette-probe-ordering-and-pty-fd.md). Verify cold PTY startup deterministically with a real pseudo-terminal harness (`raw_pty_bytes` well above the 7-byte probe and rendered UI frame present).

## References

1
