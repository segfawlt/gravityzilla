# Multi-Phase or Multi-PR Plan Playbook

**Deliver an auditable, prototype-grounded execution checklist across ordered PRs or milestones — do not implement production code yet.**

1. **Skip ceremony on small tasks:** If the ask fits in 1–2 files with a clear shape, say so plainly and skip multi-phase planning.
2. **Settle empirical forks first:** Run read-only probes or throwaway `<artifactDir>/scratch/` prototypes (`prototype.md`) so the plan rests on observed facts; escalate only genuine product/contract tradeoffs via `GEMINI.md` `Decision <n>` tables.
3. **Structure verifiable units (`principle-sequence-verifiable-units`):**
   - Separate **Hard constraints** from **Inherited assumptions** (`verified` vs `*unverified*`) and include `blast-radius` safety invariants + `Review Focus` top 3–5 boundary/failure tests.
   - Open with the dependency graph (which units branch from trunk vs wait on predecessors, plus disjoint owned file sets).
   - Give each phase/PR checkboxes for: dependencies, touched files, single behavioral delta, unit/behavioral tests, live-artifact verification scenario + pass predicate, and perf baseline/gate (when perf-sensitive).
4. **Hand back & wait:** Emit `**Impl model:**` and `**Next:**` per `GEMINI.md` and wait for explicit go-ahead.
