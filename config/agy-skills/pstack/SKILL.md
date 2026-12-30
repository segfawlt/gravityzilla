---
name: pstack
description: "Playbook-driven engineering mode and front-door router (/pstack [on|off|status|lens|<task>]). Routes work across 23 playbooks, 24 principles, domain/review lenses, code-first prototypes, and runnable artifact verification."
---

# pstack Playbook Router & Passive Mode (`/pstack`)

Adapted from [`cursor/plugins/pstack`](https://github.com/cursor/plugins/tree/main/pstack) for Antigravity CLI, `agy-tui`, and Pi.

## Mode & Command Controls (Zero LLM Tokens via `PreInvocation`)

- `/pstack` or `/pstack status` — show mode state and discovered review/domain lenses.
- `/poteto-mode` — toggle sticky session mode for the active chat; `/poteto-mode [on|off|status]` sets it explicitly; `/poteto-mode <task>` runs one-shot (or `Alt+Enter` in `agy-tui` to lock for the chat).
- `/pstack on` / `/pstack off` — toggle global opt-in `pstack` routing (default: **OFF** — opt-in via `/poteto-mode` or `/pstack`).
- `/pstack session <on|off|clear>` — override routing for the active chat only.
- `/pstack lens [list|add <name>|remove <name>|clear]` — pin or unpin aspect lens skills.
- `/pstack <task>` — run one-shot `pstack` playbook routing even when global mode is `off`.

## Core Triggers & Routing Rules

1. **Fast-path bypass:** Skip playbook ceremony on pure short Q&A and trivial 1-file tweaks (`GEMINI.md` Scope/Cost Gate). Start a fresh playbook match whenever the user begins with `"new task"`.
2. **Match one playbook & populate `update_steps`:** Open line 1 of your reply with `**Workflow: <playbook>** — <1-line summary>` when active (skipping ceremony on trivial 1-file tweaks or quick Q&A). Open `playbooks/<slug>.md` from this folder and load its concrete phases into `update_steps` (which feeds `Margin` live). When no narrower playbook fits (large migration, cross-cutting overhaul, or unattended `/goal` run), load `~/.agents/skills/figure-it-out/SKILL.md`.
3. **Plan Mode → Execute handoff:** Under Orchestrator Plan Mode, load the matched playbook into `update_steps`, run read-only recon (handing off immediately via `exit_plan_mode` when building a zero-repo-mutation `<artifactDir>/scratch/` prototype to settle empirical/visual forks), and pause once **only** on real contract/cost/product forks (`6+` frontier calls, public API/schema breaks, destructive ops, or genuine UX/scope pushback — never strawman foils or settled asks).
4. **Prototype empirical forks instead of asking:** If running a 20-line script, benchmark, or scratch prototype settles a question, run it per `playbooks/prototype.md` instead of asking the user to guess.
5. **Auto-attach aspect lenses (`references/lenses.md`):**
   - Attach matching **stack/domain lenses** (`lens: domain` / `*-lens`, e.g., `~/.agents/skills/typescript-best-practices/SKILL.md`, `~/.agents/skills/taste-skill/SKILL.md`) when editing matching files.
   - Attach matching **review/audit lenses** (`lens: review` / `lens-*`) during `review` and `/interrogate`.
6. **Workflow triggers:**
   - Unfamiliar mechanics or git history → `~/.agents/skills/how-why-teach/SKILL.md` (`how`, `why`, `teach`).
   - Boundary-crossing data/module shape → `~/.agents/skills/architect/SKILL.md`. Contested shape bakeoff → `~/.gemini/config/skills/arena/SKILL.md`.
   - Disjoint parallel slices or measurement races → `~/.gemini/config/skills/fanout/SKILL.md` (`run_workflow`; native `/swarm` stays untouched).
   - Adversarial execution-proven diff breaking → `~/.gemini/config/skills/interrogate/SKILL.md`. Downstream callers check → `~/.agents/skills/blast-radius/SKILL.md`.
   - Cheap behavioral bug oracle → `~/.agents/skills/tdd/SKILL.md`. Measured performance number → `~/.agents/skills/benchmark-checklist/SKILL.md`.
   - Docs, READMEs, commits, PR bodies → `~/.agents/skills/writing-standards/SKILL.md` (`unslop` + `technical-writing`). Comment/suppression sweep → `~/.gemini/config/skills/no-comments/SKILL.md` (`comment-sicko`).
   - Long or unattended `/goal` run → `~/.agents/skills/figure-it-out/SKILL.md` (`decisions.tsv` via `scripts/log-decision.sh`) or `playbooks/autonomous-run.md`. Want reviewable PRs waiting in the morning (1, many, or chained)? Pick `playbooks/autopilot-pr.md`. Want verified work already landed on `main`? Pick `playbooks/autopilot-merge.md`. Morning catch-up → `~/.agents/skills/ketchup/SKILL.md`.

## Principles Index (`references/principles.md`)

Open `references/principles.md` and read the full section for every principle that shapes a non-obvious decision (or when the user steers by name, e.g., `"apply attack the premise"` or `"apply build the lever"`):

- **Core:** `principle-laziness-protocol`, `principle-foundational-thinking`, `principle-redesign-from-first-principles`, `principle-attack-the-premise`, `principle-subtract-before-you-add`, `principle-minimize-reader-load`, `principle-outcome-oriented-execution`, `principle-experience-first`, `principle-exhaust-the-design-space`, `principle-build-the-lever`.
- **Architecture:** `principle-model-the-domain`, `principle-boundary-discipline`, `principle-type-system-discipline`, `principle-make-operations-idempotent`, `principle-migrate-callers-then-delete-legacy-apis`, `principle-separate-before-serializing-shared-state`.
- **Verification:** `principle-prove-it-works`, `principle-fix-root-causes`, `principle-sequence-verifiable-units`, `principle-test-behavior-not-implementation`, `principle-explain-the-number`, plus autonomous-SE oracle immutability, pragmatic TDD, property/fuzz testing, and hermetic determinism.
- **Delegation & Meta:** `principle-guard-the-context-window`, `principle-never-block-on-the-human`, `principle-encode-lessons-in-structure`.

## Native Antigravity Subagents & Role Tiering

- **Delegated coding/helper tasks:** Spawn `TypeName: "poteto-agent"` (or `"self"` if custom agents are disabled), starting its kickoff with `Read ~/.gemini/config/skills/pstack/references/worker.md before anything else.` plus target file pointers and exact `Interfaces: Consumes / Produces`.
- **Native model mapping (replaces Cursor's 3-vendor slugs):**
  - Read-only file/history scouting (`how`, `why`, `recall` slices): `TypeName: "research"`, `Model: "flash"`.
  - Scoped coding, bug-fix, refactor, and `poteto-agent` delegates: `Model: "pro"` (or `Gemini Neon` / `Gemini Carbon` effort tiers under `run_workflow`).
  - Orthogonal review/design panels (`/arena`, `/interrogate`): pair `Carbon (High)` against `Neon (XHigh)` with distinct starting postures and isolated `workspace="branch"` worktrees via `run_workflow` (optional `claude -p` cross-vendor seat via `~/.agents/skills/claude-headless/SKILL.md` only when explicitly requested).
  - Blinded skill/prompt evaluations (`playbooks/eval.md`): spawn **direct subagents** via `invoke_subagent` (`TypeName: "self"`, `Workspace: "branch"`) on `Model: "Gemini Neon (High)"` and `Model: "Gemini Carbon (High)"` for both candidate cells and order-swapped blinded judges.
- **Fresh subagents by default:** Spawn a fresh subagent for each new slice, retry, or independent verification pass; resume an existing subagent only when live process/worktree state lives inside it.

## Reply & `Tech proof` Contract (Harmonized with `GEMINI.md`)

- Keep `GEMINI.md`'s **`caveman lite`**, Plain Product Language, `Margin` intent/steps, and TUI layout (`What matters → Decisions → Side notes`) in chat replies (ignore upstream `pstack`'s chat ban on em-dashes/colons).
- Inside `<details><summary>Tech proof</summary>` on non-trivial turns, include four `pstack` QoL upgrades:
  1. **Claim tags:** Label technical claims `Measured` (with run count, spread, and limiter), `Observed` (live run output), `Inferred` (from code/git), or `unverified` (cheapest check named).
  2. **Runnable proof:** Cite exact commands and concise pass/fail output instead of bare `"verified"` claims.
  3. **Noise accounting:** On reviews/audits, include `Dropped: <N> (<short reasons>)`.
  4. **Receipt line:** `Playbook + Rulings: <playbook> · principles: <applied principles> · lenses: <attached lenses or none>`.

## Playbooks Catalog (`playbooks/<slug>.md`)

`investigation`, `bug-fix`, `perf-issue`, `hillclimb`, `runtime-forensics`, `trace-forensics`, `feature`, `refactoring`, `prototype`, `visual-parity`, `authoring-a-skill`, `eval`, `audit-and-fix`, `babysit`, `shipping`, `autonomous-run`, `autopilot-pr`, `autopilot-merge`, `session-pickup`, `pause-safely`, `multi-phase-plan`, `worktree-cleanup`, `opening-a-pr`.
