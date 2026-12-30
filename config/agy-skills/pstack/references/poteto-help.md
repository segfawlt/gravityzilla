# pstack Quick Reference (`/pstack`)

## Visible `/` Commands

| Command | Purpose |
| --- | --- |
| `/poteto-mode [on\|off\|status\|<task>]` | Toggle sticky session `pstack` mode (`Alt+Enter` locks per chat in `agy-tui`) or run a one-shot task |
| `/pstack [on\|off\|status\|session\|lens\|<task>]` | Toggle global opt-in `pstack` mode, inspect/pin aspect lenses, or route a one-shot task |
| `/interrogate [scope]` | Adversarial break-test panel (`Carbon` + `Neon` + review lenses); keeps only findings proven by a runnable failing command |
| `/arena <task>` | Parallel N-candidate implementation or design bakeoff in isolated branches; rubric-scored base + hand-grafted winner ideas |
| `/fanout <task>` | Slice coverage or measurement race across parallel workers (`run_workflow` with SHA/method receipts; leaves native `/swarm` intact) |
| `/ketchup` | Plain-English read-only catch-up since your last message plus concrete calls waiting on you |
| `/recall [topic]` | Reconstruct recent working context from workspace `agy` transcripts, `.audit/*.tsv`, `docs/learnings/`, and live `git`/`gh` |
| `/reflect` | Mine the active transcript for durable workflow gaps and propose concrete edits to existing skills |

## Passive Auto-Loaded Sub-Skills (`disable-slash-command: true`)

Loaded automatically by passive `pstack` playbooks or when named in plain text:
- `how-why-teach` (`how` mechanics trace, `why` git/PR archaeology, `teach` progressive diagrams)
- `architect` (sketch 2+ competing data/type/module shapes before boundary-crossing code)
- `tdd` (pragmatic failing-test-first bug & domain-logic workflow)
- `benchmark-checklist` (7-question performance measurement vetter)
- `no-comments` (`comment-sicko` cold comment & lint/TS-suppression sweep)
- `figure-it-out` (custom scientific-loop playbook + `decisions.tsv` audit trail + `automate-me` mode mining)
- `typescript-best-practices` (`[lens:domain]` strict TypeScript boundary & union patterns)
- `writing-standards` (`unslop` + Diátaxis/STE technical writing for docs/commits/PRs + `sharpen`/`reframe`)
- `verification-formal` (`maintain-verification-skill`, formal TLA+/property invariants, `statechart`)

## Prompting Habits

- State intent, finish predicate (`done means...`), and proof artifact wanted — avoid chaining skill names manually.
- Overnight queues: want reviewable PRs waiting in the morning (1, many, or chained)? Pick `autopilot-pr`. Want verified work already landed on `main`? Pick `autopilot-merge`.
- Use short continuations (`do it`, `continue`) inside an active task; start with `"new task ..."` to force a fresh playbook match.
- Steer mid-run by principle name (e.g., `"apply attack the premise"`, `"apply subtract before you add"`, `"apply build the lever"`).
