# Autopilot-PR Playbook

> **Want reviewable PRs waiting in the morning (1, many, or chained)? Pick `autopilot-pr`. Want verified work already landed on `main`? Pick `autopilot-merge`.**

**Build and independently cold-verify 1 PR, a parallel multi-PR queue, or a dependent PR stack overnight inside isolated `.worktrees/<slug>` branches, freezing at green for morning review without merging.**

1. **Confirm queue, dependency DAG, & cost gate:**
   - Map which items are independent (branch directly off trunk) vs genuinely code-dependent (branch off immediate parent PR via `--base <parent-branch>`; never chain independent tasks).
   - Pause once if total fan-out exceeds `GEMINI.md`'s heavy-batch gate (`6+` frontier runs) unless the user already approved unattended overnight execution (`"going to bed"`, `"go"`).
2. **One owner worker per slice (`principle-separate-before-serializing-shared-state`):**
   - Create an isolated `.worktrees/<slug>` (`wt/<slug>`) per item with disjoint owned files (or explicit parent → child interface contracts when chained).
   - Assign one dedicated owner worker (`poteto-agent` or `self` on `Model: "pro"`) with a runnable pass/fail finish predicate (`done means...`) and an append-only `.audit/<slug>.tsv` trail (`~/.gemini/config/skills/pstack/scripts/log-decision.sh`).
3. **Mandatory cold non-author verification gate (`principle-prove-it-works`):**
   - Authors never self-approve. Spawn a cold verifier (`poteto-agent` / `self` on `Model: "pro"`, or `/interrogate` on high-risk slices) against the code-ready branch head to drive the real artifact (`verify-<app>`, CLI, server, browser) and record `PASS`, `PASS+NOTES`, or `FAIL` against the exact head SHA.
   - Never loosen test thresholds, lints, or perf budgets without cold-verifier proof and coordinator countersign.
4. **Smart trunk-drift & stack restack hygiene:**
   - **Independent PRs:** Skip rebasing against unrelated trunk moves; rebase and re-verify only when trunk touches overlapping files, callers, or CI gates.
   - **Chained PRs:** When a lower PR updates, rebase dependent children (`git push --force-with-lease`) and compare `git patch-id --stable` against the verified SHA; re-run live verification whenever runtime paths or `patch-id` changed.
   - Open or update concise `<= 40`-line ready-for-review PR briefings via `~/.agents/skills/pr/SKILL.md` (`opening-a-pr.md`).
5. **Stall watchdog & morning freeze:**
   - On multi-hour queues, use `schedule` heartbeats (never shell `sleep`) to replace hung workers.
   - **Stop at verified-and-green without merging:** push zero commits after recording `PASS` + green CI, and summarize the ready PR queue/stack, verifier SHAs, and any held blockers via `/ketchup` (ready to land on command via `shipping.md` or `/ship --stack`).
