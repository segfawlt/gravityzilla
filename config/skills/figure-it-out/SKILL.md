---
name: figure-it-out
description: "Design an auditable scientific-loop playbook with an append-only decisions.tsv trail (show-me-your-work) for large migrations, ambiguous overhauls, or unattended /goal runs, plus personal mode mining (automate-me)."
disable-slash-command: true
---

# Figure It Out, Decision Trails & Mode Mining

## 1. Custom Scientific-Loop Playbook (`figure-it-out`)

Use when a task is too cross-cutting, novel, or long-running for any single `pstack` playbook:

1. **Frame before coding:** Read `~/.gemini/config/skills/pstack/references/principles.md`, state a falsifiable **finish predicate** (`principle-prove-it-works`), quantify scope + blockers, and pick rigor proportional to blast radius. Pause once for confirmation before multi-hour runs unless unattended execution was already requested.
2. **Design verifiable phases (`principle-foundational-thinking`, `principle-sequence-verifiable-units`):**
   - Build the baseline verification harness first (`old vs new`).
   - Order riskiest unknown first; run `~/.agents/skills/architect/SKILL.md` (and `/arena` on one-way-door seams); isolate parallel slices in separate `.worktrees/<slug>` or `workspace="branch"` workers (`principle-separate-before-serializing-shared-state`).
   - Populate `update_steps` with the designed phases.
3. **Hypothesis loop (`autonomous-run.md`):** Isolate edits inside `.worktrees/<slug>`, lock a pass/fail finish predicate (never weaken it on plateaus — stop and document root cause instead), and test one smallest change per iteration against the real artifact: commit selectively if it advances the predicate, revert immediately if it stalls or regresses, use `schedule` timers instead of shell `sleep`, and log a TSV row either way. Never label `INCONCLUSIVE` as `VERIFIED`.
4. **Overnight multi-slice queues (`autopilot-pr` vs `autopilot-merge`):**
   - **Want reviewable PRs waiting in the morning (1, many, or chained)?** Pick `~/.gemini/config/skills/pstack/playbooks/autopilot-pr.md` (per-item `.worktrees/<slug>`, cold non-author live verifier, smart trunk-drift/restack check, `<= 40`-line PRs frozen at green without merging).
   - **Want verified work already landed on `main`?** Pick `~/.gemini/config/skills/pstack/playbooks/autopilot-merge.md` (per-item `.worktrees/<slug>`, cold non-author live verifier, trunk-drift/patch-id gate, and bottom-up merge read-back onto `main`).

## 2. Reviewable Decision Trail (`show-me-your-work`)

Keep one append-only TSV log (`decisions.tsv` or `.audit/<slug>.tsv`, gitignored unless the PR requires an auditable trail) via:

```bash
~/.gemini/config/skills/pstack/scripts/log-decision.sh <tsv_path> <phase> <decision> <why> <evidence> <result>
```

- Columns: `ts`, `phase`, `decision`, `why`, `evidence` (`SHA`, `file:line`, or artifact path), `result`.
- New session resuming an existing TSV writes a `start` row first. Never edit or delete prior rows; supersede reversed calls with a new row.
- **Pre-handoff trail audit:** Reconcile `decisions.tsv` against this session's `transcript_full.jsonl` (fixing missing pivots via superseding rows), then spawn one cold `Model: "pro"` reviewer to flag weak evidence, skipped artifact checks, or risky shortcuts in a closing **`Attention`** note (`reviewed by <model>`).

## 3. Personal Mode Mining (`automate-me`)

When asked to mine the user's own working conventions into a personal `<handle>-mode` skill:
1. Check `.agents/skills/` and `~/.agents/skills/` for an existing `*-mode/SKILL.md` (update incrementally if present).
2. Fan `2–3` `research` `flash` subagents across **active-workspace-only** transcripts (`conversation_summaries.db` → `brain/<cid>/.system_generated/logs/transcript_full.jsonl`), requiring patterns to appear across `2+` time slices (response preferences, delegation habits, verification bar, git/PR conventions).
3. Ask `1–2` concise structured questions for unstated preferences, draft `<handle>-mode/SKILL.md` (`disable-slash-command: false`), clean prose via `~/.agents/skills/writing-standards/SKILL.md`, and iterate with the user before saving.
