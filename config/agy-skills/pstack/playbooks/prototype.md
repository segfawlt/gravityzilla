# Prototype Playbook

**You own the empirical or design decision, not production code.** The prototype is a fast throwaway instrument inside `<artifactDir>/scratch/`; production implementation follows `feature.md`.

1. **Name the exact decision to settle:** Which UI layout/interaction/density, or which runtime behavior, algorithm, protocol, or latency profile. If there is no open decision, skip straight to `feature.md`.
2. **Build throwaway in `<artifactDir>/scratch/<slug>/` (zero repo mutations):**
   - **UI/visual decision:** Follow `~/.agents/skills/ui-demo-prototype/SKILL.md` + `~/.agents/skills/taste-skill/SKILL.md` (real repo `DESIGN.md`/CSS tokens, multi-archetype fixtures, zero-404 scratch daemon).
   - **Behavioral, API, or timing decision:** Write the smallest standalone script or binary probe that exercises the real library, syscall, query, or wire format.
3. **Exhaust the design space behind one switcher (`principle-exhaust-the-design-space`):**
   - When comparing 2–3 alternatives, put all variants behind one keypress/pill switcher (UI) or one benchmark matrix script (code) so comparison is instant.
4. **Observe on the real surface:** Capture screenshots of each UI variant (verifying `0` console errors) or log exact outputs/timings (`Measured` / `Observed`).
5. **Recommend & hand off:** Present variants, evidence, tradeoffs, scratch path, and your recommended pick (stating plainly that the scratch prototype is throwaway), then transition to `feature.md` once approved.
