---
title: "Margin follow-up classification requires unclamped Next text, details stripping, and worker-gated pause flags"
category: logic-errors
module: config/plugins/margin/lib/outcome.mjs
tags: [margin, outcome, next-step, regex, details-stripping, guardrails, plan-steps]
problem_type: logic-error
date: 2026-12-21
---

# Margin Follow-Up Classification Requires Unclamped `Next:` Text, `<details>` Stripping, and Worker-Gated Pause Flags

## Problem

Splitting paused continuation prompts (`next_step`) and optional post-completion offers (`clear`) out of `needs_input` across `config/plugins/margin/lib/outcome.mjs` and `pi/extensions/_shared/agy-brain/overview.mjs` surfaced four subtle ordering and gating bugs during review and testing.

## Symptoms

- Long `**Next:**` lines dropped trailing `?`, `if you’d like`, or `or pick B` suffixes when clamped to 75 characters before classification.
- Collapsed `<details><summary>Tech proof</summary>...</details>` blocks masked real trailing questions behind `</details>` and triggered false `needs_input` guardrails on `**Picks:**` or `Decision` lines inside proof text.
- Unconditionally forwarding `heuristic.hasFollowUpPause` into `resolveTurnOutcome` held plan steps at `2/3` even after worker `outcome.json` explicitly settled the turn as `caveats` (`shared.test.mjs:1420`).
- Broad continuation regexes misclassified destructive confirmations (for example, `"Should I go ahead and force-push to main?"`) as `next_step`, while `^let me know` matched before optional-offer phrasing (`"Let me know if you want..."`).

## What Didn't Work

- Classifying the display-clamped `nextLine` string returned by `extractNextLine`.
- Stripping only fenced code blocks (`` ``` ``) while leaving `<details>` blocks in the prose scanned by `extractLastQuestionLine` and `hasDecisionBlock`.
- Passing `heuristic.hasFollowUpPause` straight through `...heuristic` in `resolveTurnOutcome` without checking whether a worker verdict overrode the heuristic.
- Matching `### Decision` headings with a trailing `\b` after em/en dashes (`[—–-]\b` fails before whitespace because both are non-word characters).

## Solution

1. **Classify unclamped `**Next:**` text, clamp only for display:** Extract `rawNextLine = stripMarkdown(m[1])` for `classifyFollowUpKind`, and push `clamp(rawNextLine, 75)` into `items` only when `followUpKind && kind !== 'clear'`.
2. **Strip `<details>` blocks alongside fenced code blocks:** Remove `/<details\b[\s\S]*?<\/details>/gi` in both `outcome.mjs` (`stripCodeBlocks`) and `overview.mjs` (`stripCodeAndDetails`).
3. **Gate `hasFollowUpPause` on worker agreement in `resolveTurnOutcome`:** Compute `const hasFollowUpPause = rawKind === "next_step" || (!same && heuristic.hasFollowUpPause)`. Worker `caveats`/`clear` verdicts release the step hold, while worker `next_step` (even when upgraded to `caveats`/`unverified` by hard guardrails) and heuristic `next_step` keep incomplete steps paused.
4. **Tighten follow-up regex ordering and destructive-verb guards:**
   - Reject destructive or deployment verbs (`RISKY_QUESTION_RE`) on continuation questions.
   - Evaluate `OPTIONAL_OFFER_RE` (supporting ASCII and curly `’d`, when `!hasIncompleteSteps` and without `OPTIONAL_CHOICE_RE`) before `DIRECTIVE_CHOICE_RE`.
   - Inspect both `nextLine` questions and `lastQuestionLine` so one cannot shadow the other.
   - Narrow `hasDecisionBlock` to numbered/dashed headings (`Decision 1`, `Decision —`), option tables, and `**Picks:**` without `\b` after the dash.

## Why This Works

Display truncation and collapsed proof blocks are presentation artifacts, not turn intent. Likewise, a heuristic pause flag is only authoritative when no worker verdict replaced it or when a hard execution guardrail upgraded a worker `next_step` to `caveats` (`unverified`).

## Prevention

- In `config/plugins/margin/tests/margin.test.mjs`, keep regressions for >75-char optional `**Next:**` lines, `Let me know if you want...`, optional `**Next:**` paired with `**Not covered:**`, `Say "A" or "B"`, `force-push`/`dropping` confirmation questions, questions before `<details>`, `**Picks:**` only inside `<details>`, and `## Decision log`.
- In `pi/extensions/_shared/tests/shared.test.mjs`, keep assertions verifying that worker `caveats` promotes `2/3` to `3/3` over a `**Next:**` line, while an unverified edit paired with `**Next:** say "go" to continue.` stays at `2/3` (`hasFollowUpPause: true`).

See also: [Zero-Tool-Call Turn Completion Must Not Force Plan Steps Done](./margin-zero-tool-done-false-green-steps.md) and [Pi Step Progress Parity and `outcome.json` Cache Invalidation](./pi-step-progress-parity-and-outcome-cache.md).

## References

0
