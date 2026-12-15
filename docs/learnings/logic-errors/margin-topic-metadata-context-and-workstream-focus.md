---
title: Margin topic summarization needs metadata skill/reference context without altering stripUserText
category: logic-errors
module: config/plugins/margin/lib/topics.mjs
tags: [margin, topics, topics-worker, transcript, metadata, skills, prompt-engineering]
problem_type: logic-error
date: 2026-11-29
---

# Margin Topic Summarization Needs Metadata Skill/Reference Context Without Altering `stripUserText`

## Problem

When a user prompt combined a short slash command or attached reference with an execution preference (for example `/ship` plus `delegate boring task to opencodeheadless`, or `@[Side question ...]` plus `fix this`), Margin's background topic worker (`lib/topics-worker.mjs`) promoted the execution preference (`delegate task to opencodeheadless`) or a generic phrase (`evaluate and implement fix`) into `Topic` instead of naming the actual workstream.

## Symptoms

- First-turn `topics.json` for `/ship` + delegation preference emitted `topics: ["delegate task to opencodeheadless"]` and `ask: "delegate boring task to opencodeheadless"`.
- First-turn `topics.json` for `@[Side question (...): Evaluating Chat Session Topic]` + `you see what's the best way to fix this, then you do it.` emitted `topics: ["evaluate and implement fix"]`.
- Follow-up prompts instructing how to delegate work could also split or duplicate topics instead of keeping the active workstream steady.

## What Didn't Work

- **Modifying `stripUserText()` in `lib/transcript.mjs`:** `stripUserText()` also feeds `facts.ask` (the UI hover tooltip `You asked: ...`) and `lib/outcome-worker.mjs`. Appending synthetic `[context: ...]` tags there would leak internal annotations into raw prompt displays.
- **Relying on the background worker to read skills at runtime:** `lib/topics-worker.mjs` intentionally runs ephemeral `agy --mode plan --disable-slash-commands` with a strict no-tool guard, so it cannot open `SKILL.md` files or inspect `<ADDITIONAL_METADATA>` unless `topics.mjs` formats that context upfront.
- **Naive full-frontmatter or raw `[Text Block]` injection:** Helper skill descriptions like `claude-headless` include parenthetical slash-command examples (`(/ship, /audit, /pr)`), which risk leaking unrelated commands into prompts, and `[Text Block]` attachments start with collapsed tool traces (`Used MCP tool:`, `Ran ...`, `Analyzed ...`, `<truncated ...>`) before the `TL;DR`.

## Solution

1. **Add `formatTopicPrompt()` inside [topics.mjs](../../../config/plugins/margin/lib/topics.mjs) only:** Keep `stripUserText()` untouched, and have `extractUserPromptsWithSteps()` call `formatTopicPrompt()` so `prompts.length` and `lastUserStep` remain unchanged for empty `<USER_REQUEST>` bodies.
2. **Extract bounded metadata hints safely:**
   - `readSkillDescription()` validates `SKILL.md` paths (blocking sensitive directories/extensions, caching up to 128 entries, reading only the first `1536` bytes), strips leading `(Preview ...)` tags and parenthetical example lists, and appends `${label} = <first sentence>`.
   - `summarizeTextBlock()` skips tool-trace lines, truncation markers, fences, and preambles to surface the `TL;DR` or first substantive line, while `formatTopicPrompt()` rewrites `@[Side question (conversation <uuid>): <Title>]` without UUID noise and extracts unseen `[Link]` `Title:` lines.
3. **Separate workstream from execution preferences in prompt templates:** Add `TOPIC_RULE` and tighten `PROMPTS_ARE`, `ASK_LINE`, `OVERVIEW_ASK`, `LATEST_ASK`, `OVERVIEW_KEEP`, and `overviewMerge` so topics name deliverables/bugs/domain questions, resolve `"fix this"` against attached references, and ignore delegation/mode instructions (`opencode`, `claude`, `swarm`, `/goal`, `/boost`).

## Why This Works

Antigravity places slash-command `<SKILL>` file paths, `[Text Block]` bodies, and `[Link]` titles inside `<ADDITIONAL_METADATA>`, outside `<USER_REQUEST>`. Formatting a compact `[context: ...]` suffix exclusively in `topics.mjs` restores the missing deliverable context for the tool-less `topics-worker` without polluting `facts.ask` or weakening `topics-worker`'s read-only guard.

## Prevention

Pinned in `topics context enrichment: skill frontmatter, reference Text Block, Link, delegation rules, and adjacent dedupe` in [margin.test.mjs](../../../config/plugins/margin/tests/margin.test.mjs), and verified live with `topics-worker.mjs` (`gemini-3.8-flash-low`) against real `/ship` + delegation and `@[Side question]` transcripts.

## References

0
