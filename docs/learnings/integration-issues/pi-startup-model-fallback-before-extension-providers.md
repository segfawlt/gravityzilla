---
title: Pi Startup Model Resolution Falls Back Before Extension Providers Register
category: integration-issues
module: pi/extensions/model-effort/index.ts, pi/extensions/model-effort/helpers.ts
tags: [pi-extensions, model-effort, startup, provider-registration, openrouter, antigravity]
problem_type: integration-issue
date: 2026-12-20
---

# Pi Startup Model Resolution Falls Back Before Extension Providers Register

- **Date:** 2026-12-20
- **Category:** integration-issues
- **Tags:** `#pi-extensions` `#model-effort` `#startup` `#provider-registration` `#openrouter` `#antigravity`
- **Status:** Verified

## Symptom

Opening a new Pi session (for example after switching to another project folder) started on `openrouter/moonshotai/kimi-k2.7-code` instead of the saved `defaultProvider` / `defaultModel` (`antigravity/gemini-pro-orchestrator-neon`) in `~/.pi/agent/settings.json`. Sending a prompt then failed with an OpenRouter 403 key-limit error until the user manually switched models.

## Root Cause

`findInitialModel()` in `@earendil-works/pi-coding-agent` (`dist/core/sdk.js`) executes during session creation before extension providers are flushed into `modelRuntime`. When `defaultProvider` belongs to an extension (such as `antigravity`), `modelRuntime.getModel(defaultProvider, defaultModelId)` returns `undefined`, so `findInitialModel()` falls through to the first configured built-in provider default in `defaultModelPerProvider` (`openrouter` -> `moonshotai/kimi-k2.7-code`).

`model-effort`'s `session_start` hook previously only restored the saved default when `ctx.model` was `antigravity/default`, so it skipped restoration whenever Pi fell back to a built-in provider model.

## Fix / Invariant

In `pi/extensions/model-effort/index.ts` and `helpers.ts`, `shouldRestoreSavedDefaultModel()` restores `settings.json`'s saved `defaultProvider` / `defaultModel` (and snapped thinking level) on `session_start` for `reason === "new" || reason === "startup"` regardless of which fallback model Pi selected, with these guards:

- Skip if the saved default is missing or `antigravity/default`.
- Skip if `ctx.model` already matches the saved default.
- Skip if `--model`, `--models`, or `--provider` was passed on `process.argv`.
- Skip if `ctx.sessionManager.getBranch()` already contains user/assistant messages, a compaction, or a branch summary.

## Verification

- `node --test pi/extensions/model-effort/tests/model-effort.test.mjs` — 17/17 passed, including `shouldRestoreSavedDefaultModel` coverage for fallback OpenRouter models, existing conversations, CLI flags, resumes, and matching/placeholder defaults.
- `npm run check` — Biome and `tsc --noEmit` exited `0`.

## References

0
