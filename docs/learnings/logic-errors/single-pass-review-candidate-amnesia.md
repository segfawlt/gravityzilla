---
title: Single-pass review drops suspected bugs without a candidate ledger
category: logic-errors
module: config/skills/review/SKILL.md, config/skills/pr/SKILL.md
tags: [review, subagents, candidate-ledger, focus, event-precedence]
problem_type: logic-error
date: 2026-12-29
---

# Single-Pass Review Drops Suspected Bugs Without a Candidate Ledger

## Problem

A cold single-pass Pro reviewer simulating a repository's review workflow (`dux-shell` PR `#4827`) opened the right submodule widget files (`DActionButton.qml` and `StyledButton.qml`), hypothesized the exact event-precedence bug (`QQuickAbstractButton` vs global `Space` shortcut), and still reported `No issues found.`

## Symptoms

- In its own reasoning trace, the reviewer noted that global shortcuts intercept `Space` before buttons handle it, then ran an unrelated check on `autoRepeat` and dropped the hypothesis without verifying `focusPolicy`.
- GitHub Claude Review (`claude-opus-5-6`) caught the bug on the same commit because it finished tracing toolbar button keyboard focus.
- Pre-PR deduplication skipped the two-pass `review` skill because the single-pass workflow simulation had already run on the same diff.

## What Didn't Work

- Running a single-pass reviewer with only a repo workflow prompt that audited *removed or moved* key/focus handlers failed to hold added/widened shortcut collisions in working memory.
- Relying on model tier escalation alone was insufficient: the same Pro model (`gemini-helium-tiered-xhigh`) missed the bug without the ledger and caught it on Pass 1 with the ledger.

## Solution

Updated `config/skills/review/SKILL.md` and `config/skills/pr/SKILL.md` with three domain-agnostic structural checks:

1. **Candidate Ledger in Pass 1:** Require reviewers to list every suspected interaction, precedence, lifecycle, or state hazard, allowing `FALSIFIED` only with an exact `file:line` citation and forcing un-disproven items to be verified as findings.
2. **Pass-2 check `(e)` (input, focus, and event-precedence steals):** When a diff adds, widens, moves, or removes a shortcut, key handler, pointer grabber/overlay, or focus rule, enumerate every focusable control in the same window/surface (including base widget classes) and verify both key-steal freedom and stale-focus clearing on pointer interactions.
3. **Deduplication and tiering:** Forbid single-pass workflow simulations from satisfying the two-pass `review` gate, and escalate cross-component input/focus/shortcut/submodule-widget diffs to `Model: "pro"`.

## Why This Works

Writing each hypothesis into a numbered ledger forces explicit falsification against `file:line` instead of allowing an intervening tool call to overwrite working memory. In a blinded `n=1` comparison per model tier on `95ea905be` with zero hints, both Flash (`gemini-4-hydrogen-tiered-high`) and Pro (`gemini-helium-tiered-xhigh`) caught the `Space` vs `DActionButton` steal on Pass 1, and a subsequent scoped Pro re-review caught two remaining canvas focus-park gaps (`cornerMouse.onPressed` and outside-`drawArea` ordering).

## Prevention

- Never skip the mandatory two-pass `review` skill after a single-pass repo workflow simulation.
- Keep `review/SKILL.md`'s Candidate Ledger and Pass-2 `(e)` input/focus check intact during future skill edits.
- Re-run a blinded check via `pstack` `playbooks/eval.md` whenever tuning `review` or `pr` prompt gates.

## References

0
