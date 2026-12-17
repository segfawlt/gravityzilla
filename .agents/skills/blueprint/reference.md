# Blueprint Reference & Wave Plan Template

Read only the section needed by the current task. `SKILL.md` governs the main flow.

## Wave `plan.md` Structure (`docs/plans/<YYYY-MM-DD>-<topic>/plan.md`)

Every Gear 2 `plan.md` uses explicit waves so a Thin Controller (via `invoke_subagent` SDD or `/swarm`) can dispatch workers without loading implementation details into main chat:

```markdown
# Plan: <Title>

- **Spec:** `docs/plans/<YYYY-MM-DD>-<topic>/spec.md` (immutable once approved)
- **Execution Mode:** Thin-Controller SDD (`invoke_subagent`) | `/swarm` (`3+` disjoint workers)
- **Impl Model:** `<Model (Effort)>`

## Wave 1 — <Foundation / Independent Slices> (disjoint files)

### Task 1.1: <Short imperative title>
- **Files:** Create `path/new.ts` | Modify `path/existing.ts` | Test `path/new.test.mjs`
- **Interfaces:**
  - `Consumes:` `<types/functions/files read>`
  - `Produces:` `<exact exported symbols, CLI flags, or wire shapes>`
- **Steps:**
  1. Write failing behavioral test in `path/new.test.mjs` naming the broken production case.
  2. Run `<exact single-file test command>` and confirm expected failure.
  3. Implement minimal code in `path/new.ts` + `path/existing.ts`.
  4. Re-run `<exact test + lint/typecheck command>` and confirm 0 errors.
- **Review Focus:** `<1-3 boundary cases, shared callers, or error paths>`
- **Verify:** `<exact command>` -> `<expected exit 0 / pass count>`

## Wave 2 — <Integration & End-to-End Verification> (depends on Wave 1)

### Task 2.1: ...

## Rulings & Deferred
- *(Controller appends autonomous rulings, re-graded minor deferrals, and wave SHA checkpoints here during execution.)*
```

## Non-Code Projects

- Ask where the user stores project notes and place `spec.md` + `plan.md` there (or under `docs/plans/`).
- Size by sittings: one sitting with an obvious done signal is **Gear 1**; multi-part or multi-sitting work with dependencies is **Gear 2**.
- Replace shell commands in `Verify` with a concrete tickable acceptance checklist, and fill `[DOMAIN]` in `builder-check-prompt.md` to match the craft.

## Throwaway Spikes

- Propose a time-boxed throwaway spike (inside `<artifactDir>/scratch/` or `/tmp`, never committed) when a 2-minute empirical test settles a design fork faster than debate.
- Spikes skip formal tests and `plan.md`. Keeping spike code requires promoting it through `spec.md` + `plan.md` normally.

## Scope Growth Mid-Flight

- If a Gear 1 task expands past `3` files, crosses module boundaries, or uncovers a design-changing invariant mid-edit, pause (leave WIP uncommitted), state the scope jump in one line, and step up to `blueprint` before continuing.
