---
name: interrogate
description: "Adversarial execution-proven review panel (/interrogate). Spawns isolated Carbon + Neon adversaries (plus attached review lenses) to break a diff or design; only findings proven by a rerun failing command survive."
---

# Interrogate (`/interrogate`)

Adversaries attempt to break a diff or design in isolated branches. A finding survives **only** when a runnable command proves the failure against the real code. Report findings and dropped-noise counts; do not mutate the working tree unless asked to fix afterwards.

## 1. Frame Scope & Intent

- **Scope:** Use the files, commits, or subsystem named by the user; otherwise inspect `git diff <merge-base>...HEAD` plus uncommitted working-tree changes.
- **Restate intent:** Summarize what the change promises in 2–4 plain sentences from the prompt, commits, and tests. Ask once only if core product intent is genuinely ambiguous.
- **Select lenses:** Discover active `[lens:review]` skills (`~/.local/bin/agy-pstack status --json` or `~/.gemini/config/skills/pstack/references/lenses.md`) matching the diff's risk profile (concurrency, security, authz, migrations, perf, shell/path parsing).

## 2. Orthogonal Adversarial Fan-Out

Run `2` (or `3` when a dedicated `[lens:review]` seat or explicit `--cross-vendor` `claude -p` seat applies) isolated adversaries in parallel via `run_workflow` (`workspace="branch"`, carrying uncommitted diff via `git diff` patch if working tree is dirty) or parallel cold subagents working in `<artifactDir>/scratch/interrogate-<n>/`:

- **Seat 1 (`Gemini Carbon` High — State, Concurrency, Trust & Boundary Lens):** Hunts race conditions, partial-failure/crash recovery, symlink/path/injection escapes, shared-state clobbers, and contract drift across external callers.
- **Seat 2 (`Gemini Neon` XHigh — Input Extremes, Error Paths & Regression Lens):** Hunts empty/malformed/Unicode/boundary inputs, off-by-one/truncation bugs, swallowed errors, stale caches, and contradicted spec invariants.
- **Optional Seat 3:** Attached `[lens:review]` specialist (or `~/.agents/skills/claude-headless/SKILL.md` `claude -p` cross-vendor adversary when the user asks for cross-vendor review).

Give every adversary the restated intent, exact diff/files, any matched lens `SKILL.md` path, and this mandate:

> Break this change. Prove every finding by running code against the real implementation (a failing test, minimal repro script, or CLI/API invocation demonstrating wrong behavior). Keep scratch repros isolated inside your own branch/scratch directory. For each finding report: title, exact runnable command, observed output, and required output under the stated intent. Omit style, naming, hypothetical future risks, and anything you did not execute. `"No proven findings"` is a valid result.

## 3. Coordinator Rerun Filter (Mandatory)

- Re-execute every candidate repro command (cleanup-safe, without leaving tracked repo mutations).
- **Keep** a finding only when the command reproduces the failure AND violates the stated intent. Deduplicate findings sharing one root cause.
- **Drop** unrun claims, style opinions, false premises, and non-reproducing repros — tallying exact counts and 1-line drop reasons per seat.

## 4. Output Contract

- **Intent:** Concise restatement of promised behavior.
- **Verified Findings:** Ordered by impact; for each finding show `where` (`file:line`), exact repro command, observed vs expected output (`Observed`), and which seat(s) proved it — or **`No verified findings`** if every attack failed to break the code.
- **Dropped:** Per adversary seat, `Dropped: <N> (<concise reasons>)`.
