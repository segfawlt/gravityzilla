---
title: Wayland Socket Validation, Paste Secret Gating, and Headless Rust TUI Test Traps
category: platform-issues
module: crates/agy-tui/src/terminal_io.rs
tags: [wayland, wl-paste, xclip, tmux, bracketed-paste, secret-paths, agy-tui, testing]
problem_type: platform-issue
date: 2026-12-26
---

# Wayland Socket Validation, Paste Secret Gating, and Headless Rust TUI Test Traps

## Problem

`agy-tui` had no `Ctrl+V` or `/attach clipboard` wiring, rejected pasted screenshot paths containing `\ `-escaped spaces or percent-encoded `file://` URIs with CRLF, and broke clipboard reads inside `tmux` or after compositor restarts. Two headless test environment traps also surfaced during verification.

## Symptoms

- `read_system_clipboard_image` was never called from `handle_key` or `/attach`.
- Dragging or pasting paths like `Screenshot\ from\ 2026-12-26\ 02-37-44.png` or `file:///...%20....png\r\n` inserted literal path text instead of queueing an attachment.
- `wl-paste` inside `tmux` failed when `$WAYLAND_DISPLAY` was missing or stale after compositor restart, missed `"text/plain; charset=utf-8"` (space after semicolon), and stopped instead of falling back to X11 `xclip`.
- Overly broad lexical secret-path rejection on `looks_like_path` hijacked normal code/path pastes like `src/auth/credentials.rs` or `config/.env`.
- Running `cargo test -p agy-hub` on a host with `agy` installed caused `model_force_interrupt_cas_queued_promotion_and_auto_reap` to spawn real `agy acp` and stay `Working`, while `TERM=dumb` in non-interactive shells forced `no_bg = true` and panicked `bg.unwrap()` render tests.

## What Didn't Work

- Blocking `stdout.read()` in `run_clipboard_cmd` could hang past `CLIPBOARD_TIMEOUT` on stalled clipboard owners; switching stdout to `O_NONBLOCK` enforces the deadline without extra threads.
- Trusting `$WAYLAND_DISPLAY` without verifying it resolves to a Unix socket failed inside stale `tmux` panes.

## Solution

- Added `discover_wayland_display` to validate `$WAYLAND_DISPLAY` as a Unix socket (under `$XDG_RUNTIME_DIR` if relative) before trusting it, otherwise scanning `$XDG_RUNTIME_DIR` for `wayland-*` sockets preferring `wayland-0` / `wayland-1`.
- Updated `probe_system_clipboard` to strip MIME parameters before `;`, handle `text/uri-list`, priority-ordered image MIMEs (`png`, `webp`, `jpeg`, `gif`), and plain-text media paths, and fall through to X11 `xclip` whenever Wayland yields no usable type.
- Updated `classify_bracketed_paste_in_cwd` to handle single/double quotes, unquoted POSIX backslash escapes, localhost `file://` percent decoding, `~/`, CRLF, multi-line drops, and cwd-relative paths, gating `is_protected_attachment_path` rejection on `media_mime.is_some()` (still before `open()`/`fstat()`, extending [secret-path-symlink-guard-ordering.md](../logic-errors/secret-path-symlink-guard-ordering.md)) so non-media code paths fall through to `PlainText`.
- Set `ctx.acp_bin_override = Some(PathBuf::new())` in `model_force_interrupt_cas_queued_promotion_and_auto_reap` to use the 80ms stub, and run full workspace tests with `env -u NO_COLOR -u AGY_NO_BG TERM=xterm-256color cargo test --workspace`.

## Why This Works

Validating the Wayland socket and MIME base tokens makes `Ctrl+V` resilient inside `tmux` and mixed Wayland/X11 sessions. Gating paste rejection on `media_mime.is_some()` preserves pre-`open()` secret blocking for attachments without corrupting pasted source paths.

## Prevention

- Test `classify_bracketed_paste_in_cwd` with escaped spaces, `%20` `file://` CRLF URIs, `~/.ssh/id_rsa.png`, `.env.png`, `my_credentials.png`, and non-media code paths (`src/auth/credentials.rs`, `config/.env`).
- Always set `ctx.acp_bin_override = Some(PathBuf::new())` in `agy-hub` unit tests expecting stub turns, and pass `TERM=xterm-256color` when running `agy-tui` background-color render tests from headless shells.

## References

0
