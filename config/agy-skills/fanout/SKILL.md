---
name: fanout
description: "Parallel slice coverage, verification gauntlet, or benchmark race (/fanout) backed by run_workflow with strict commit-SHA and measurement-method receipts. Leaves native /swarm untouched."
---

# Fanout (`/fanout`)

*(Adapted from `pstack`'s `swarm` skill and renamed `/fanout` so Antigravity's native `/swarm` + `Alt+S` live board stay intact.)*

Populate `update_steps` with `Frame → Fan out → Verify receipts & Aggregate → Report` before spawning workers.

## Phase 1: Frame Shape & Receipt Contract

1. **Done predicate & output schema:** State what each worker must prove or produce (`PASS | ISSUES | BLOCKED` plus structured evidence).
2. **Choose topology up front:**
   - **Slice partition:** Disjoint modules, feature-map entries (`verify-<app>`), or audit surfaces (`100%` union coverage, zero overlapping writes).
   - **Race / Gauntlet:** `N` workers run identical briefs to confirm flake/perf reproducibility or race alternative approaches; pre-declare the selection rule (`first-pass`, `rank-all`, or `best-of`) before launching.
3. **Mandatory receipt fields:** Every verification or measurement brief MUST name the exact target **commit SHA** (plus dirty-tree patch hash if applicable) and, for measurements, the exact **method** (sample count, unit definition, interleaving order). Workers must echo observed SHA and method in their JSON/report receipt.
4. **Isolated write targets:** Read-only coverage slices share the workspace; any worker that writes files runs in `workspace="branch"` via `run_workflow` or its own `<artifactDir>/scratch/fanout-<n>/` dir (`principle-separate-before-serializing-shared-state`).

## Phase 2: Parallel Dispatch (`run_workflow`)

Prefer Antigravity's native Python `run_workflow` (`parallel([...])` with JSON `schema` and `with_budget(max_agents=..., max_seconds=...)`) or one parallel batch of `research` (`Model: "flash"` for read-only slices) / `poteto-agent` (`Model: "pro"` for execution/writes) subagents. Every worker brief must stand completely alone (goal, exact slice, verification command, receipt fields) and require listing **every** proven defect in its slice, not stopping at the first.

## Phase 3: Receipt Audit & Aggregation

1. **Audit SHA & method receipts:** Reject any worker result that omits or mismatches the required commit SHA or measurement method, and respawn that slice **once**. A second miss records an explicit `GAP` — **never count a `GAP` or dropout as `PASS`**.
2. Apply the pre-declared race rule (for races) or union all slice verdicts (for coverage) without dumping raw subagent transcripts into chat.

## Phase 4: Consolidated Report

Return one compact summary table (`| **#** | **slice / arm** | **verdict** | **evidence / issues** |`), deduplicated defect one-liners (`file:line`), any `GAP`s/dropouts, and exact receipt SHAs inside `Tech proof`.
