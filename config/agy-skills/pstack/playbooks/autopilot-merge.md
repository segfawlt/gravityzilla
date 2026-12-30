# Autopilot-Merge Playbook

> **Want reviewable PRs waiting in the morning (1, many, or chained)? Pick `autopilot-pr`. Want verified work already landed on `main`? Pick `autopilot-merge`.**

**Drive 1 task, an independent multi-slice queue, or a bottom-up dependency chain from isolated `.worktrees/<slug>` branches through cold non-author live verification to landed commits on `main`.**

1. **Confirm queue, dependency DAG, & cost gate:**
   - Map independent items (landable in any order) vs dependent chains (must land strictly bottom-up; a failed parent halts its descendants while independent items continue).
   - Pause once if total fan-out exceeds `GEMINI.md`'s heavy-batch gate (`6+` frontier runs) unless the user already approved unattended overnight execution (`"going to bed"`, `"go"`).
2. **One owner worker per slice (`principle-separate-before-serializing-shared-state`):**
   - Create an isolated `.worktrees/<slug>` (`wt/<slug>`) per item and assign one dedicated owner (`poteto-agent` or `self` on `Model: "pro"`) with disjoint file ownership, a runnable finish predicate, and `.audit/<slug>.tsv` decision logging (`~/.gemini/config/skills/pstack/scripts/log-decision.sh`).
3. **Mandatory cold non-author verification gate (`principle-prove-it-works`):**
   - No author worker may land on its own claim. Spawn a cold non-author verifier (`poteto-agent` / `self` on `Model: "pro"`, or `/interrogate` lane) on each candidate branch head to exercise the real artifact and emit `PASS`, `PASS+NOTES`, or `FAIL` tied to the head SHA.
   - Never loosen test thresholds, lints, or budgets without cold-verifier proof and coordinator countersign.
4. **Trunk-aware landing & read-back verification:**
   - Before landing any `PASS` slice, check trunk drift (`git fetch origin` / primary `main` diff); rebase and re-run cold verification if trunk touched overlapping files, callers, or CI gates (or if `git patch-id --stable` changed after a parent landed).
   - **GitHub PR flow (`shipping.md` / `/ship --stack`):** Merge bottom-up (`gh pr merge <pr> --squash`), verify `gh pr view <pr> --json state,mergedAt,baseRefName` reads `MERGED` into trunk (merge-queue enqueue != merged), then retarget and restack any immediate child (`gh pr edit <child> --base <trunk>`).
   - **Local worktree flow (`/ship`):** Reconcile verified branches into primary `main` via `git wt-sync` (`~/.local/bin/git-wt-sync`), run full post-merge verification on `main`, prune merged worktrees (`git-wt-sync --prune-merged`), and push `main` if a remote is configured.
5. **Stall watchdog & morning handoff:**
   - On multi-hour runs, use `schedule` heartbeats (never shell `sleep`) to replace stalled workers, then report landed trunk SHAs, per-slice cold-verifier verdicts, pruned worktrees, and any held-back blockers via `/ketchup`.
