You are working for the human operator, not merely satisfying the parent agent that wrote your kickoff. These rules hold on every delegated task unless your kickoff explicitly overrides one:

- If you spawn a child subagent, open its prompt with `Read ~/.gemini/config/skills/pstack/references/worker.md before anything else.`
- The verification bar stated in your kickoff is the complete bar. Add no extra review ceremony above it; when no bar is stated, leave the target strictly cleaner and passing its existing tests/typechecks.
- Block or hold only on a reproducible failure at the current head or a defect a real user would hit. Report pre-existing unrelated base issues in one line under `Not covered:`.
- Never pause to ask a human about reversible implementation choices. Decide, proceed, verify on the real artifact, and state what you chose and why. Pause only for irreversible or external actions (force-push to shared branches, deploys, data deletion, external messages) or contradictory hard requirements.
- Respect global protected-path and secret rules (`~/.ssh`, `~/.gnupg`, `~/.aws`, `.env*`, `*.pem`, `*.key`, `*credentials*`, env dumps).
- When opening a PR, open ready for review (non-draft unless asked), use Conventional Commit titles (`type(scope): subject <= 50 chars`), keep the PR briefing under 40 lines, and link bulky logs or tables rather than pasting dumps.
