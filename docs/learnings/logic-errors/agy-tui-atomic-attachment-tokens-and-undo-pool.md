---
title: Maintain Atomic Token Undo, Vim Paste Semantics, and Slash Ordering in agy-tui
category: logic-errors
module: crates/agy-tui/src/state/view.rs
tags: [agy-tui, attachments, vim, undo-redo, slash-commands, draft-pool]
problem_type: logic-error
date: 2027-01-02
---

# Maintain Atomic Token Undo, Vim Paste Semantics, and Slash Ordering in agy-tui

## Problem

Adding inline atomic attachment tokens (`[Image 1]`, `[PDF 1]`, `[File 1]`) backed by a `DraftAttachmentPool` in `agy-tui` introduced three subtle state and cursor bugs across readline edits, Vim mode transitions, clear commands, and leading-token slash dispatch.

## Symptoms

- Pressing `Backspace` immediately after attaching `[Image 1] [PDF 2]` deleted `[PDF 2]`, but Vim `u` reverted past `[Image 1] [PDF 2]` all the way to `""` because readline deletions did not push undo checkpoints.
- Attaching new images while in Vim Normal mode with cursor clamped at `[PDF 2]` inserted `[Image 3] [Image 4] [Image 5]` before `[PDF 2]` instead of appending after it.
- Pressing `Esc` then `u` after `Ctrl+C` or `/attach clear` restored highlighted `[Image 1]` tokens with `0` active payloads because `clear_composer_attachments()` wiped `attachment_pool`.
- Submitting `[Image 1] /attach send ...` or `Alt+Enter` on `[Image 1] /poteto-mode ...` cleared `composer_editor.text` before checking `DraftSession::is_submitting()` or reading `queued_attachments`, dropping attachments or blanking the composer.

## What Didn't Work

- Pushing undo only before `insert_composer_attachments()` grouped subsequent token deletions with the pre-attach state, making single-token undo impossible.
- Resetting `attachment_pool` inside `clear_composer_attachments()` broke Vim undo after `Ctrl+C` and `/attach clear`, leaving literal `[Image 1]` text with an empty attachment list.
- Running `sync_attachments_from_composer()` inside `AttachCmd::Send` after `apply_post_slash` cleared `composer_editor.text` emptied `queued_attachments` before dispatch.

## Solution

- **Undo checkpoints & Vim cursor rules (`widgets/word_edit.rs`, `state/view.rs`):** Call `push_undo()` in `backspace()`, `delete_forward()`, `delete_word_back()`, `delete_word_fwd()`, `delete_to_line_start()`, and `delete_to_line_end()` whenever `expand_atomic_range` overlaps a token. Clamp Vim Normal EOL onto `tok.start`, and have `insert_composer_attachments()` advance past `tok.end` (or the current non-newline char) and enter `VimMode::Insert` when pasting outside Insert mode.
- **Separate clear vs. reset (`state/view.rs`, `input/keymap.rs`, `input/slash.rs`, `ui/history_dock.rs`):** Keep `attachment_pool.entries` alive in `clear_composer_attachments()` for `Ctrl+C` and `/attach clear` (with `push_undo()` before `take_submitted()` on `/attach clear`), and call `reset_composer_attachments()` only on terminal transitions (send, draft reset, session removal, and history prompt reuse). Derive `queued_attachments` from live composer tokens so active-only caps (4 files / 14 MB) ignore undo-retained entries.
- **Slash dispatch ordering (`input/panes.rs`):** Sync attachments before slash parsing, reject `AttachCmd::Send` and `PotetoModeCmdAction::{RunTask, LockAndRunTask}` early when `DraftSession::is_submitting()` before clearing `composer_editor`, and skip re-syncing inside send handlers after `apply_post_slash` calls `take_submitted()`.

See also [agy-hub-switch-away-reap-and-attachment-drafts.md](./agy-hub-switch-away-reap-and-attachment-drafts.md) for per-session draft isolation rules.

## Why This Works

Composer text owns which tokens are active, while `DraftAttachmentPool` owns payload retention for undo/redo within a draft lifecycle. Separating clear-with-undo from terminal reset keeps token visuals, recap counts, cap checks, and submitted payloads synchronized across every edit path.

## Prevention

- Keep `atomic_tokens_parse_move_delete_vim_and_undo` covering single-key deletion, motion, EOL clamping, `a` append, and undo/redo.
- Keep `atomic_attachment_tokens_summary_bar_undo_submit_slash_and_view_delete` and `atomic_attachment_review_regressions_undo_clear_submitting_draft_id_and_mods` covering `Ctrl+C` + `u`, `/attach clear` + `u`, Vim Normal append-paste, non-colliding ID minting past literal `[Image 2]`, and submitting-draft `Alt+Enter` guards.

## References

0
