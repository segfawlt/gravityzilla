---
name: how-why-teach
description: "Read-only codebase understanding: trace how a subsystem works (how), dig up git/PR history behind design choices (why), or teach a system progressively diagram-by-diagram (teach). Load on 'how does X work', 'why is X built this way', or 'teach me X'."
disable-slash-command: true
---

# Subsystem Understanding (`how` · `why` · `teach`)

Strictly read-only workflows (`~/.gemini/config/skills/pstack/playbooks/investigation.md`). Mutate zero files and open zero PRs; if the investigation uncovers a real defect and the user asks to fix it, switch to `bug-fix`, `audit-and-fix`, or `feature`.

- **Premise pushback & delivery contract:** Check the question's premise against live code first and push back candidly if an assumed mechanism, bottleneck, or invariant does not exist. Lead with the plain answer (`What matters`), map state owners, boundaries, invariants, and tradeoffs, and put clickable `file:line` citations plus `Observed` vs `Inferred` claim tags inside `Tech proof`.

## 1. `how` — Trace Live Mechanics

Explain how a subsystem works today so an unfamiliar senior engineer walks away with an accurate mental model:
- **Inline (`<= 3` known files):** Read directly in one parallel batch.
- **Single unfamiliar subsystem (`4+` files):** Spawn `1` read-only `research` (`Model: "flash"`) scout.
- **Open safety/correctness audit (`"are we sure X is safe?"`):** Spawn `2` orthogonal read-only `research` `flash` scouts over the full subsystem:
  - *Posture 1:* Entrypoints, module boundaries, core types, and primary control/data flow.
  - *Posture 2:* State transitions, error/retry paths, concurrency, config flags, and cross-module callers.
- Verify key `file:line` citations directly before presenting.

## 2. `why` — Git & PR Archaeology

Answer **from the historical record**, never by guessing from current code alone:
- Check `git rev-parse --is-shallow-repository`, `git config --get remote.origin.promisor`, remotes (`upstream` vs `origin`), and `git worktree list` first. Local `git log -S` / `-L` stops silently at a shallow graft boundary (query `upstream` via `gh api` or fuller local refs, else tag pre-graft claims `unverified`), and blobless partial clones (`promisor=true`) require path-scoped `-- <path>` queries run outside read-only/networkless `research` sandboxes.
- Trace `git --no-optional-locks log -S <symbol>`, `git --no-optional-locks log -L <start>,<end>:<file>`, commit bodies (`Why:` / `Refs:`), `docs/learnings/`, and `gh pr view` / `gh issue view` discussions when available (delegate deep multi-commit archaeology to `1` `research` `flash` scout).
- Separate what authors explicitly wrote (`Observed`) from your own deductions (`Inferred`), and state plainly what the record leaves unanswered.

## 3. `teach` — Progressive Explanation & Diagrams

Combine `how` (live mechanics) and `why` (historical motivation) at the reader's pace:
- Open with a plain 1–2 sentence definition of what the mechanism is and the problem it solves — no meta-headers (`"Key Insight"`, `"Pause"`) or quiz theater.
- Preserve `why`'s confidence boundaries (`Observed` vs `Inferred`).
- **Build diagrams progressively:** For any flow with `3+` moving parts, never dump one crowded end-of-reply diagram. Draw a short sequence of small Mermaid diagrams where each step adds one new part so the system assembles visually.
