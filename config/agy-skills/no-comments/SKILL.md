---
name: no-comments
description: "Spawn the cold comment-sicko subagent to strip narrating comments, dead commented-out code, workaround alibis, and unsafe lint/TS suppressions, then reshape MUST KILL our-code surprises."
disable-slash-command: true
---

# No Comments & Suppression Sweep (`no-comments`)

Strip comment rot and fix underlying code smells that needed prose alibis.

## Workflow

1. **Cold `comment-sicko` audit:** Spawn `invoke_subagent` with `TypeName: "comment-sicko"` (`Model: "flash"` for routine diffs, `"pro"` for subtle suppression/architecture audits), passing the scoped files or `git diff <base>...HEAD` without restating its prompt.
2. **Verify findings against code & `why` history:**
   - Honor only `comment-sicko`'s 5 keep-list exceptions (license headers, proven external/OS/vendor quirks we cannot reshape, formatter/pedantic-rule ignores, external public API docstrings, RFC/issue/`docs/learnings/` links for unencodable constraints).
   - Before deleting or keeping `IMPORTANT` / `do not remove` warnings, trace callers and `git log -S` / `git log -L` (`~/.agents/skills/how-why-teach/SKILL.md`). Proven external gotchas stay; refuted or self-inflicted alibis die.
   - Audit every scoped `@ts-ignore`, `@ts-expect-error`, `eslint-disable`, `biome-ignore`, `# noqa`, `# type: ignore`, and `#[allow(...)]`: suppressions hiding real type/correctness bugs become actionable `MUST KILL` fixes.
3. **Reshape `MUST KILL` our-code surprises:**
   - Delete dead paths, rename opaque symbols, tighten types, or run `~/.agents/skills/architect/SKILL.md` for boundary fixes inside scope so the code needs zero explanation. Never replace a deleted alibi with a shorter comment or a symptom guard.
4. **Offer structural encodings for genuine constraints:** When a deleted `"do not change"` comment guarded a real invariant, propose or add the cheapest type, test, or lint check (`~/.agents/skills/correct/SKILL.md`) that enforces it mechanically.
5. **Report:** Comments removed, verified keep-list survivors, `MUST KILL` structural fixes landed, and any out-of-scope follow-ups.
