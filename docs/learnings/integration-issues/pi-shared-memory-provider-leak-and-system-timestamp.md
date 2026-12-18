---
title: Pi Shared-Memory Provider Leak and System Fixture Timestamp Requirement
category: integration-issues
module: pi/extensions/shared-memory.ts
tags: [pi-extensions, shared-memory, gemini-web, before_agent_start, pi-ai, testing]
problem_type: integration-issue
date: 2026-12-17
---

# Pi Shared-Memory Provider Leak and System Fixture Timestamp Requirement

## Problem

When `gemini-web` runs in a project folder outside `$HOME`, `shared-memory.ts` appends local memory context onto the turn system prompt after `gemini-web/index.ts` cleared it. Separately, unit tests for system-prompt stripping can pass falsely if synthetic system messages omit `timestamp`.

## Symptoms

- In non-`$HOME` workspaces, `gemini-web` requests carried a `role: "system"` message containing `agent-memory` context even with all prompt toggles turned off, causing `geminiweb2api` to prepend `"System:\n..."` to user prompts.
- In `gemini-web.test.mjs`, a test passing `{ role: "system", content: "Be brief." }` without `timestamp` received `""` from `getCurrentSystemPrompt(context.messages)`, masking stripping failures.

## What Didn't Work

Returning `{ systemPrompt: "" }` from `gemini-web/index.ts` in `before_agent_start` was insufficient alone. Extension load order in `package.json` runs `shared-memory.ts` afterward, and `shared-memory.ts` reads the current `event.systemPrompt` and returns a non-empty string.

## Solution

1. Added `shouldSkipSharedMemory` in `pi/extensions/shared-memory.ts` so `session_start`, `before_agent_start`, and `session_shutdown` skip both `"antigravity"` and `"gemini-web"` providers without changing `isAgyProvider`.
2. Guarded `createTasksStreamHandler` in `pi/extensions/gemini-web/adapter.ts` to emit `systemPrompt = ""` unless `includeSystemPrompt`, `includeProjectContext`, or `customPrompt.trim()` is enabled.
3. Added `timestamp` fields to synthetic `role: "system"` messages in `pi/extensions/gemini-web/tests/gemini-web.test.mjs` and added an integration test chaining `geminiWebExtension` followed by `registerSharedMemory`.

## Why This Works

- Pi executes `before_agent_start` handlers in `package.json` declaration order, chaining each handler's `systemPrompt` into `currentOptions.forceSystemPrompt` for later handlers. Because `shared-memory.ts` previously skipped only `isAgyProvider` (`provider === "antigravity"`), self-managed providers listed earlier remained exposed in project directories where `agent-memory context` emits guidance.
- In `@earendil-works/pi-ai`, `getCurrentSystemMessage(messages)` returns `undefined` whenever `timestamp === undefined && tools.length === 0`. Including `timestamp` in test fixtures forces `getCurrentSystemPrompt` to return the injected system text so outbound adapter guards are genuinely exercised.

## Prevention

- Any extension adding a provider that owns its own prompt and memory (such as `gemini-web`) must be excluded in `shared-memory.ts` and enforce its own outbound check in its stream adapter.
- Any test exercising `getCurrentSystemPrompt(messages)` or `getCurrentSystemMessage(messages)` without tools must populate `timestamp` on synthetic `role: "system"` fixtures.

## References

0
