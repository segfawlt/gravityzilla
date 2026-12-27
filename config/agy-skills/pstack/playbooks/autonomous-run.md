# Autonomous Run Playbook

**Hands-off goal loop (`/goal` + `/schedule` + isolated `.worktrees/<slug>`) backed by a falsifiable finish predicate and TSV decision trail.**

1. **Lock the overnight contract before looping:**
   - Isolate writes inside `.worktrees/<slug>` (`git checkout -b wt/<slug>`).
   - Require a runnable pass/fail **finish predicate** (`done means...`), explicit permission scope (reversible commits allowed; never force-push/deploy/delete external data), and a **stuck escape hatch** (stop and write up root cause rather than relaxing the finish predicate).
   - For multi-phase or ambiguous scopes, design phases via `~/.agents/skills/figure-it-out/SKILL.md` first.
2. **One change → one artifact check → one decision-log row:**
   - Initialize `decisions.tsv` (or `.audit/<slug>.tsv`) via `~/.gemini/config/skills/pstack/scripts/log-decision.sh`.
   - Every iteration tests one smallest justified change against the real artifact: commit selectively (`git add <files>`) if it advances the predicate, or revert cleanly if it fails/stalls, and append one TSV row either way.
   - Use `/goal` or event/timer wakeups via `schedule` (`DurationSeconds` / `CronExpression`, never shell `sleep`) when waiting on background builds or external checks.
3. **Morning handoff (`show-me-your-work` audit):**
   - Before declaring complete, verify `decisions.tsv` against `transcript_full.jsonl` and run one cold `Model: "pro"` trail reviewer to flag weak evidence, skipped checks, or risky calls under an `Attention` summary (or summarize via `/ketchup`).
