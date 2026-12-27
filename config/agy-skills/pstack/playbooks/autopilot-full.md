# Autopilot-Full Playbook

**Drive a queue of independent tasks from fresh `.worktrees/<slug>` branches through independent non-author verification to merged PRs.**

1. **Confirm queue & cost gate:** Pause once if total fan-out exceeds `GEMINI.md`'s heavy-batch threshold (`6+` frontier runs) unless the user already approved unattended execution (`"going to bed"`, `"go"`).
2. **One owner worker per independent item (`principle-separate-before-serializing-shared-state`):**
   - Create an isolated `.worktrees/<item-slug>` (`wt/<item-slug>`) per item and assign one `poteto-agent` owner with a runnable finish predicate and `.audit/<item-slug>.tsv` trail (`~/.gemini/config/skills/pstack/scripts/log-decision.sh`).
3. **Mandatory non-author verification gate:**
   - No owner may merge on its own claim. Spawn a cold verifier (`poteto-agent` or `/interrogate` lane) on each code-ready branch head to test the live artifact and emit `PASS`, `PASS+NOTES`, or `FAIL`.
   - Never loosen test thresholds, lints, or budgets without cold-verifier proof and coordinator countersign.
4. **Trunk-aware merge:** Before merging a `PASS` PR, check trunk drift (`git fetch origin`); rebase and re-verify if trunk touched overlapping files, callers, or CI gates, then merge (`gh pr merge --squash` or `/ship` locally) and confirm landed state.
5. **Periodic drift check & handoff:** On multi-hour queues, use `schedule` heartbeats to replace stalled workers; summarize completed merges, verdicts, and any held blockers via `/ketchup`.
