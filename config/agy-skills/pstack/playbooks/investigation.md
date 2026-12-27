# Investigation Playbook

**Read-only understanding and diagnosis.** Deliver a cited architectural explanation or tradeoffs recommendation, never code edits.

1. **Right-size recon (`~/.agents/skills/how-why-teach/SKILL.md`):**
   - Read `<= 3` known files inline in one parallel batch.
   - For unfamiliar single-subsystem questions (`4+` files), spawn `1` read-only `research` (`Model: "flash"`) scout; for `"are we sure X is safe?"` safety/correctness questions, spawn `2` parallel orthogonal scouts (Posture 1: entrypoints & data flow; Posture 2: state mutations, error paths & caller seams).
   - For motivation or historical questions, run a `why` git/PR archaeology trace (`git log -S` / `git log -L`).
2. **Verify cited `file:line` claims directly** before synthesizing. Tag direct observations `Observed` and git/code deductions `Inferred`.
3. **Deliver:** Lead with the plain answer (`What matters`), followed by mechanics/tradeoffs and clickable citations inside `Tech proof`. Push back candidly if the question's premise is false in the code.
4. **Handoff:** Do not edit files or open PRs. If defects surface and the user asks to fix them, switch to `bug-fix.md`, `audit-and-fix.md`, or `feature.md`.
