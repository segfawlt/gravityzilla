# Audit and Fix Playbook

**Correctness-first codebase or subsystem audit (`~/.agents/skills/audit/SKILL.md`) paired with execution-proven triage.**

1. **Phase 0 deterministic gates:** Run existing typecheckers, linters, and test suites inline first (`cargo check`, `pnpm typecheck`, `pytest`, `ruff`) so compiler-proven errors don't waste scout turns.
2. **Attach review & domain lenses:** Select matching `[lens:review]` and `[lens:domain]` skills from `../references/lenses.md` plus recent `git log` churn hotspots.
3. **Right-sized scouting:**
   - Read `<= 5` files inline; for wider subsystems, dispatch `2` orthogonal read-only `research` (`Model: "flash"`) scouts (Posture 1: entrypoints, contracts & data flow; Posture 2: state mutations, concurrency, auth/secret boundaries & error paths).
4. **Cold triage & disproof:**
   - Verify every candidate finding against live callers and `git log -S` / `git blame`. Drop speculative style nits (recording `Dropped: N`).
   - Separate unambiguous local bugs (**Fix now**) from contract/schema/product tradeoffs (**Escalate via `Decision <n>` table**).
   - If the user asked for an **audit only**, deliver the severity-ranked report + `Dropped: N` count and stop here.
5. **Fix & verify in brackets (`principle-sequence-verifiable-units`):**
   - Apply local root-cause fixes (`poteto-agent` for disjoint slices), add regression tests that fail without the fix, re-run full verification, and run `/interrogate` on high-risk security/concurrency fixes.
