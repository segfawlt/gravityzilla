---
title: Stop Switch-Away Auto-Reap on Blank Chats and Scope Queued Attachments per Session
category: logic-errors
module: crates/agy-hub/src/lib.rs
tags: [agy-hub, agy-tui, session-lifecycle, switcher, attachments, drafts, empty-session]
problem_type: logic-error
date: 2026-12-26
---

# Stop Switch-Away Auto-Reap on Blank Chats and Scope Queued Attachments per Session

## Problem

Opening a new blank chat in `agy-tui` and switching back to an existing chat immediately removed the new chat from the sidebar and switcher. Adding empty-caption `Enter` submission for queued image attachments also exposed a cross-session leak because `queued_attachments` lived globally on `App` rather than per session.

## Symptoms

- Creating a new session (`Alt+N` / `/new`) and clicking or switching back to an older session triggered `SessionRemoved` SSE, making the new chat vanish immediately.
- `SwitcherState::new()` defaulted `empty_expanded = false`, so non-active empty chats were also hidden in `Alt+S` even when still present in `agy-hub`.
- Pasting an image in session A, switching to session B, and pressing `Enter` on an empty composer sent session A's image to session B.
- Busy-queued image-only prompts displayed `""` in `queued_prompts`, `user_msg.text`, and `last_message_preview` instead of `[attached: <filename>]`.

## What Didn't Work

- Setting `touched = true` on `create_session` would break first-prompt auto-titling, `HomeDirGuard`, and `resolve_launch_cwd` idle `~` archiving, so `touched` must stay `false` on new blank sessions.

## Solution

- Removed the `should_auto_reap_on_switch_away` deletion block from `activate_session` in `crates/agy-hub/src/lib.rs`, matching Layer 1 `session-mux` behavior where empty chats are cleaned up only on explicit close/archive (see [session-mux-lazy-flush-and-close-fallback.md](./session-mux-lazy-flush-and-close-fallback.md)).
- Changed `SwitcherState::new()` to default `empty_expanded: true` and gated `HiddenEmptyToggle` in `build_switcher_items` on `hidden_empty > 0 || (empty_expanded && has_inactive_empty)`.
- Added `session_attachment_drafts: HashMap<String, Vec<AttachmentPayload>>` in `crates/agy-tui/src/app.rs`, swapping `queued_attachments` in `switch_session_draft` and clearing/evicting it in `SessionRemoved`.
- Shared `format_prompt_display_text` across immediate `send_prompt`, busy-queued `queued_prompts`, and `dispatch_next_queued` so image-only prompts title and render `[attached: <filename>]`.

## Why This Works

Session creation stays lightweight and lazy-titled (`touched = false`), switching away never destroys user state or drafts, and each session owns both its text draft and queued attachments independently.

## Prevention

- Keep the `live_hub_e2e` regression creating a blank session, activating it, switching back to an older session, and asserting the blank session stays in `bootstrap().sessions`, `app.sessions`, and `app.switcher.visible_rows()`.
- Keep the `App` unit test verifying `switch_session_draft` clears/restores `queued_attachments` per session and empty-caption `Enter` emits `SendPrompt`.

## References

0
