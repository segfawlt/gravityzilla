# Hillclimb Playbook

**Sustained iterative metric loop: one hypothesis, one measurement, keep or revert (`principle-prove-it-works`).**

1. **Ground workload & stop predicate:** Pick a realistic workload reproducing the bottleneck, one primary metric + direction, and a stop predicate pairing target gain with minimum iterations (e.g., `>= 40% faster median across >= 8 iterations`) plus a regression test gate.
2. **Build & freeze the measurement lever (`principle-build-the-lever`):** Script one deterministic benchmark command printing metric, work count, and error count. Vet it with `~/.agents/skills/benchmark-checklist/SKILL.md`, record baseline + green regression gate, and freeze the harness.
3. **Initialize decision log:** Track every iteration in `.audit/<slug>-hillclimb.tsv` via `~/.gemini/config/skills/pstack/scripts/log-decision.sh` (gitignored unless requested).
4. **Iterate one mechanism-grounded hypothesis at a time:**
   - Test independent hypotheses in isolated branch worktrees (`poteto-agent` or `run_workflow` `workspace="branch"`).
   - Run the frozen harness + regression gate. Keep (and commit selectively inside worktree) **only** when improvement clears noise AND all tests stay green; otherwise `git checkout --` revert completely.
   - Log every kept and reverted attempt in the TSV trail.
5. **Pivot on plateaus:** After 3 consecutive rejects in one category, switch mantra/mechanism before declaring plateau. Simplicity beats zero-gain complexity (`principle-laziness-protocol`).
6. **Report:** Metric target, baseline → final (`%` delta, median/spread/limiter `Measured`), iterations (`kept` vs `reverted`), accepted changes, TSV trail path, and highest-leverage next idea.
