---
name: arena
description: "Parallel N-candidate bakeoff (/arena). Runs isolated competing implementations or designs against an identical brief, scores against a held-back rubric, picks the cleanest base, and hand-grafts the best loser ideas."
---

# Arena (`/arena`)

Run parallel candidates against one shared contract when a single first attempt risks locking in the wrong architecture, algorithm, or UX shape. Populate `update_steps` with phases `Frame → Fan out → Judge & Pick → Graft → Verify`.

## Phase 1: Frame & Hold Back Rubric

1. **Shared brief:** State the exact artifact, target files/interfaces, constraints, and verification command every candidate receives. Candidates get **identical** task grounding.
2. **Held-back rubric (`3–6` concrete criteria):** Define gradeable criteria (for example: boundary simplicity, edge-case totality, zero shared-state hazards, measured latency, reader load) **without** leaking the rubric into candidate prompts.
3. **Select `2–3` runners & isolated workspaces (`principle-separate-before-serializing-shared-state`):**
   - Pair `Gemini Carbon (High)` against `Gemini Neon (XHigh)` (plus a 3rd distinct architectural angle or opt-in `~/.agents/skills/claude-headless/SKILL.md` seat on high-stakes forks).
   - Give each candidate an isolated `workspace="branch"` worktree via `run_workflow` (or `<artifactDir>/scratch/arena-<slug>/candidate-<n>/` for throwaway design/script bakeoffs).

## Phase 2: Parallel Fan-Out

Launch all candidates concurrently via `run_workflow` `parallel()` (with `with_budget`) or parallel background `poteto-agent` subagents. Require each candidate to deliver:
- Working runnable code/artifact verified inside its own isolated branch/dir.
- A short rationale naming alternatives considered and why they were rejected.
If one candidate drops out, continue with `N - 1` (minimum 2) and record the dropout.

## Phase 3: Blinded Cross-Judge & Base Selection

1. Read every candidate's full diff and test output directly. On high-stakes 3+ candidate arenas, also run one cold read-only `Model: "pro"` judge scoring candidates by anonymized label (`Candidate-1..N`) against the rubric.
2. Score criterion-by-criterion rather than holistic vibe. Pick the **base** a future maintainer can extend most safely with the smallest API and lowest reader load (`principle-laziness-protocol`, `principle-minimize-reader-load`).
3. If all candidates independently converge on the same structure, note the convergence and ship the consensus base without forced grafting. If candidates wildly diverge on product behavior, the brief was under-specified — tighten Phase 1 or escalate the product fork.

## Phase 4: First-Principles Hand-Graft

Inspect each non-winning candidate once more for `1–2` superior details (a cleaner edge-case guard, tighter type invariant, faster algorithm, or sharper test). Fold worthy grafts into the chosen base **by hand** (`principle-redesign-from-first-principles`) so the final code reads as one unified mental model — never paste conflicting abstractions together.

## Phase 5: Verify on the Real Artifact

Run the full test suite and live-surface check (`principle-prove-it-works`) on the synthesized result, then clean up temporary scratch/branch artifacts.

## Output

Report the chosen base and rubric scores, any cross-judge agreement/disagreement, each grafted improvement (with source candidate), rejected ideas, and verbatim verification output inside `Tech proof`.

## Blinded Skill & Prompt A/B Eval Mode (`eval.md`)

When benchmarking a skill, prompt, or rule change rather than synthesizing code (`~/.gemini/config/skills/pstack/playbooks/eval.md`):
1. **Zero meta-cues + negative control:** Strip all eval jargon (`eval`, `benchmark`, `rubric`, `variant`, `ablation`) from subject prompts and paths, and always include a **negative-control task** that must remain unaffected.
2. **Direct subagents on `Gemini Neon (High)` and `Gemini Carbon (High)`:** Run every `(task, arm)` cell directly via `invoke_subagent` (`TypeName: "self"`, `Workspace: "branch"`) across **both** `Model: "Gemini Neon (High)"` and `Model: "Gemini Carbon (High)"` (no Orchestrator wrapper).
3. **Order-swapped blinded judging & transcript audit:** Run deterministic probes first; for subjective rubric dimensions, spawn direct read-only judge subagents via `invoke_subagent` (`TypeName: "self"`, `Model: "Gemini Neon (High)"` and `Model: "Gemini Carbon (High)"`) across swapped `A/B` and `B/A` passes on anonymized `Arm-1`/`Arm-2` labels, then audit `transcript_full.jsonl` to confirm skill loading and zero cross-arm leakage.
