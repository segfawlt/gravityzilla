# Feature Playbook

**Model the domain cleanly, prototype open forks, build in verifiable units, and prove live behavior.**

1. **Recon & domain lenses:** Inspect nearby sibling modules (`<= 3` inline reads, or `1` `research` `flash` scout for unfamiliar subsystems), check `docs/learnings/README.md` tags, and attach matching `[lens:domain]` skills (`~/.agents/skills/typescript-best-practices/SKILL.md`, `~/.agents/skills/taste-skill/SKILL.md`, etc.).
2. **Shape data & boundaries first (`principle-model-the-domain`):**
   - Run `~/.agents/skills/architect/SKILL.md` whenever crossing module/API boundaries: prefer discriminated unions/state machines over boolean bags and lookup tables over scattered `if/else` chains.
   - If 2+ boundary shapes or UX flows seriously compete, settle via `playbooks/prototype.md` (or `/arena` for high-stakes core modules) instead of abstract debate.
   - Check `~/.agents/skills/blast-radius/SKILL.md` before changing public schemas, wire formats, auth, or shared primitives.
3. **Subtract, then sequence verifiable units (`principle-subtract-before-you-add`, `principle-sequence-verifiable-units`):**
   - Remove dead shims first. Decompose independent multi-file slices across `poteto-agent` workers (with exact `Interfaces: Consumes / Produces` and disjoint write sets per `principle-separate-before-serializing-shared-state`), or implement sequentially when tightly coupled.
4. **Verify on the real artifact (`principle-prove-it-works`):**
   - Run behavioral tests (`principle-test-behavior-not-implementation`) **plus** drive the real CLI, server, TUI, or UI entrypoint (`verify-<app>` / `/browser` / `niri-computer-use`).
5. **Review & clean before declaring done:**
   - On `3+` touched code files or high-risk boundaries, run `~/.agents/skills/review/SKILL.md` (escalating contested/security diffs to `/interrogate`, and running `~/.gemini/config/skills/no-comments/SKILL.md` if comment/suppression debt accrued).
   - Run `opening-a-pr.md` when asked to open a PR.
