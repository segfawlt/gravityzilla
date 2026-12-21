---
title: Intercept Pi Interactive /compact via Editor onSubmit Wrapping
category: integration-issues
module: pi/pi-antigravity-cli-acp/src/compact.ts
tags: [pi-extensions, compact, editor, setEditorComponent, onSubmit, acp]
problem_type: integration-issue
date: 2026-12-20
---

# Intercept Pi Interactive `/compact` via Editor `onSubmit` Wrapping

## Problem

Typing plain `/compact` or `/compact <focus>` in Pi's interactive TUI never reaches extension `input` hooks or ACP agents like `agy`. Users on Antigravity models had to type `/agy compact <focus>` because Pi's built-in compactor intercepted `/compact` first.

## Symptoms

- In `interactive-mode.js`, `defaultEditor.onSubmit` checks `text === "/compact" || text.startsWith("/compact ")` and calls `session.compact(customInstructions)` directly before `session.prompt` runs.
- Relying on `session_before_compact` fails on small or resumed ACP sessions because `session.compact()` calls `abort()` first and throws `"Nothing to compact (session too small)"` before emitting `session_before_compact`.
- When `session_before_compact` does cancel compaction, Pi displays `"Compaction cancelled"` as an error notice.

## What Didn't Work

- Handling `/compact` in Pi's `input` event hook cannot fire for typed `/compact` commands in interactive mode because `onSubmit` returns early before dispatching user input.
- Importing `EditorFactory` from `@earendil-works/pi-coding-agent` fails typechecking (`TS2305`) because the package root does not re-export that type.

## Solution

1. Install a wrapper editor factory via `ctx.ui.setEditorComponent` on `session_start` and `model_select` in [pi/pi-antigravity-cli-acp/src/compact.ts](../../../pi/pi-antigravity-cli-acp/src/compact.ts) and [pi/pi-antigravity-cli-acp/src/index.ts](../../../pi/pi-antigravity-cli-acp/src/index.ts), leaving `session_before_compact` intact for automatic and programmatic compaction.
2. Wrap any pre-existing editor returned by `ctx.ui.getEditorComponent()` or fall back to `new CustomEditor(tui, theme, keybindings, { embedWorkingStatus: true })`, skipping reinstallation when the installed factory is already active.
3. Intercept `editor.onSubmit` using `Object.defineProperty` while detecting pre-existing getter/setter descriptors so Pi's later assignment (`newEditor.onSubmit = this.defaultEditor.onSubmit`) and stacked wrappers both chain cleanly.
4. Derive the factory type from `NonNullable<ReturnType<ExtensionContext["ui"]["getEditorComponent"]>>` instead of importing `EditorFactory` from internal paths.
5. Guard forwarding on `selected(ctx)` and live `session.commands`, warn when `compact` is absent, record editor history, and dispatch via `pi.sendUserMessage(message, ctx.isIdle() ? {} : { deliverAs: "followUp" })`.

## Why This Works

Wrapping `editor.onSubmit` runs ahead of `InteractiveMode`'s hardcoded `/compact` branch while leaving non-compact submissions and non-Antigravity models completely untouched. Passing `{ embedWorkingStatus: true }` preserves Pi's top-border working spinner on the replacement `CustomEditor`, and `pi.sendUserMessage` sends with `source: "extension"` and `expandPromptTemplates: false` so `agy-helpers` auto-compact never intercepts the forwarded command.

## Prevention

- Do not assume Pi's `input` or `session_before_compact` hooks can reroute built-in TUI slash commands handled in `defaultEditor.onSubmit`.
- Always pass `{ embedWorkingStatus: true }` when constructing a fallback `CustomEditor` for `ctx.ui.setEditorComponent`.
- Keep descriptor-chaining tests (data property plus stacked accessor), `CustomEditor` `embedWorkingStatus` assertions, busy follow-up queueing, and a real PTY TUI smoke check in [pi/pi-antigravity-cli-acp/tests/commands.test.ts](../../../pi/pi-antigravity-cli-acp/tests/commands.test.ts).

## References

0
