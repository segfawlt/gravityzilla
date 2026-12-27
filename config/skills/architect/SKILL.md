---
name: architect
description: "Sketch 2+ competing data shapes, type signatures, and module boundaries before writing boundary-crossing code. Load before multi-module features, API changes, or structural refactors."
disable-slash-command: true
---

# Architect

Before writing code that crosses function, module, or process boundaries:

1. **Trace every touched seam:** Identify callers, state owners, persistence/wire boundaries, and concurrent actors (`~/.gemini/config/skills/pstack/references/principles.md` → `principle-model-the-domain`, `principle-boundary-discipline`).
2. **Sketch at least two distinct shapes** (concrete types/discriminated unions, function signatures, and module ownership — not vague prose boxes).
3. **Pick the cleaner invariant:** Choose the shape where each piece of state has **one owner**, illegal states cannot be constructed, each operation has **one path**, and callers know the least (`principle-minimize-reader-load`, `principle-laziness-protocol`). If workarounds keep recurring around an old boundary, redesign from first principles rather than adding another flag.
4. **Escalate contested high-stakes shapes:** When two designs carry genuine non-obvious runtime or ergonomic tradeoffs on a core module, run `/arena` (`~/.gemini/config/skills/arena/SKILL.md`) or a throwaway `<artifactDir>/scratch/` prototype instead of guessing alone.
