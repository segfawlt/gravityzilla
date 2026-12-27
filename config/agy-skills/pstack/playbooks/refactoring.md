# Refactoring Playbook

**Structure changes; observable behavior stays invariant.** Split any newly discovered bug fix or feature addition into its own step rather than smuggling behavior changes inside a refactor.

1. **Pin observable behavior first:**
   - Audit public callers and existing behavioral tests. If touched entrypoints lack behavioral coverage, write passing public-interface characterization tests (or a golden-master differential script `old(x) == new(x)`) before moving code. Typecheck alone does not pin runtime behavior.
2. **Name target shape (`principle-redesign-from-first-principles`, `principle-minimize-reader-load`):**
   - Run `~/.agents/skills/architect/SKILL.md` (or `/arena` on contested boundary reshapes). Every structural change must delete branches, shrink mutable state scope, or collapse pass-through layers — never add single-implementation indirection.
3. **Subtract before adding (`principle-subtract-before-you-add`):**
   - Delete dead code, single-caller wrappers, and redundant internal validators first.
4. **Migrate all callers & delete legacy APIs in one wave (`principle-migrate-callers-then-delete-legacy-apis`):**
   - Leave zero transitional shims for internal APIs; sweep config, strings, and docs for renamed symbols.
5. **Prove equivalence & reader-load win:**
   - Run characterization/differential checks and drive the live artifact (`Observed`). Delete brittle private-helper unit tests only after public behavioral tests pass.
   - If the diff failed to reduce reader load or complexity, revert it. Run `~/.agents/skills/review/SKILL.md` on `3+` code files.
