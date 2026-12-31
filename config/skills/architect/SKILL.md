---
name: architect
description: "Sketch 2+ competing data shapes, type signatures, and module boundaries before writing boundary-crossing code. Load before multi-module features, API changes, or structural refactors."
disable-slash-command: true
---

# Architect

Before writing code that crosses function, module, or process boundaries:

1. **Trace touched seams and existing owners:** Identify callers, state owners, persistence/wire boundaries, and concurrent actors (`~/.gemini/config/skills/pstack/references/principles.md` → `principle-model-the-domain`, `principle-boundary-discipline`). Inspect existing non-deprecated helpers and recent sibling commits to see whether a clean owner already exists.
2. **Sketch at least two distinct shapes** (concrete types/discriminated unions, function signatures, and module ownership — not vague prose boxes). When the repo already has a clean, single-owner helper, include extending it (scoped to broken callers) as one candidate against a new module/boundary.
3. **Pick the cleaner invariant at honest blast radius:** Choose the shape where each piece of state has **one owner**, illegal states cannot be constructed, each operation has **one path**, and callers know the least (`principle-minimize-reader-load`, `principle-laziness-protocol`). Extend an existing owner when it keeps those invariants clean; redesign from first principles when the existing helper is tangled, boolean-soup, or accumulating workarounds — and separate fixing the active bug from migrating unaffected working callers.
4. **Escalate contested high-stakes shapes:** When two designs carry genuine non-obvious runtime or ergonomic tradeoffs on a core module, run `/arena` (`~/.gemini/config/skills/arena/SKILL.md`) or a throwaway `<artifactDir>/scratch/` prototype instead of guessing alone.
5. **Multi-PR / multi-phase decomposition (`~/.gemini/config/skills/pstack/playbooks/multi-phase-plan.md`):** When the chosen shape spans multiple PRs or milestones, open with the dependency DAG (which units branch off trunk vs wait on a parent, with disjoint owned file sets per slice), fold in `~/.agents/skills/blast-radius/SKILL.md` downstream safety invariants, and give every phase explicit gates for single behavioral delta, unit/behavioral tests, live-artifact pass predicate, and perf baseline (when perf-sensitive).
