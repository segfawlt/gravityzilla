---
name: verification-formal
description: "Verification upkeep and formal invariant proving: audit and repair verify-<app> feature maps (maintain-verification-skill), prove concurrency/state invariants via TLA+ or property/fuzz checkers (create/maintain-formal-verification-skill), and render user-POV Mermaid statecharts (statechart)."
disable-slash-command: true
---

# Verification Maintenance, Formal Invariants & Statecharts

Extends `~/.agents/skills/create-verification-skill/SKILL.md`.

## 1. `maintain-verification-skill` — Keep `verify-<app>` Honest

Audit an existing project-local `verify-<app>/` skill (`SKILL.md` + `features/*.md` + helper scripts) without mutating product source code:
1. **Index & source wave:** Fix dead/duplicate `features/README.md` links, then run parallel read-only `research` `flash` scouts (one per feature slice) to detect source-vs-doc drift and sweep recent git churn for unmapped user surfaces.
2. **Mandatory live drive pass:** Health-check (`Doctor`) before driving, exercise every mapped feature on the real running app, ensure captured evidence survives teardown, and clean all spawned processes/ports afterward.
3. **Triage & outcome (`clean | changed | blocked`):** Fix doc/harness drift inside `verify-<app>/` only (re-driving updated helpers live); report real product regressions separately instead of papering over broken behavior in docs.

## 2. `create-formal-verification-skill` & Maintenance — Prove Hard Invariants

Target high-cost promises unit tests rarely reach (overlapping retries, lease expiry mid-write, lock/ordering races, parser/codec round-trip totality):
1. **Match tool to question:**
   - Interleaving / event-ordering / distributed state races → **TLA+ / TLC** bounded model over code-faithful atomic steps.
   - Input-domain / parser / reducer / math invariants → **code-level verifier or property/fuzz harness** (`proptest`, `Hypothesis`, `fast-check`, Kani/Z3) running directly against real production functions.
2. **Mutation-prove the check:** Every formal model or property test MUST demonstrably fail on a scratch broken variant of the real code before handoff (then revert the scratch break). Never weaken an invariant to hide a discovered counterexample — report real counterexamples as step-by-step code traces.
3. **Persist & maintain `.agents/skills/verify-formal-<area>/SKILL.md`:** Record covered `file:line` symbols, exact one-command runner, bounds/assumptions, and the last verified `sync_commit` SHA. When covered code moves past `sync_commit`, re-sync and mutation-test the updated check (`maintain-formal-verification-skill`).

## 3. `statechart` — User-Visible Mermaid Statecharts

Translate a TLA+ state machine, protocol reducer, or formal counterexample into a compact Mermaid `stateDiagram-v2` (`<= 20` transitions) written in **user/operator-visible states and actions** (e.g., `"Lease held, write pending"` → `"retry timer fires [while offline]"`), highlighting states that violate invariants (`breaks` / `mayBreak`) and reproducing any reported bug path against the real code before presenting it as a defect.
