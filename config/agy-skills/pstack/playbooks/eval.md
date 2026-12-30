# Eval Playbook

**Blinded empirical comparison of skill, prompt, or code variants using direct `Gemini Neon (High)` and `Gemini Carbon (High)` subagents.** Scale ceremony to stakes: use deterministic checks whenever possible and reserve LLM judging for genuinely subjective dimensions.

## Blinding Non-Negotiables

- Zero meta-cues (`eval`, `benchmark`, `rubric`, `candidate`, `variant`, `judge`, `ablation`) in prompts, directory names, or files visible to candidates.
- Use organic user prompts and neutral workspace paths; never tell a candidate other arms exist or ask it to self-report which rules or principles it followed.
- Judges score sanitized labels (`Arm-1`, `Arm-2`) blind to condition and model; swap A/B and B/A presentation order across passes to cancel position bias and check for length/verbosity bias.

## Steps

1. **Preregister before running:** Freeze control vs treatment variants, representative tasks (always including a **negative-control task** to catch over-triggering or collateral regressions), deterministic pass/fail probes, 3–6 criterion rubric (held back from candidates), and the promotion threshold.
2. **Prepare isolated hermetic workspaces** per `(task, arm, model, trial)` cell (`k >= 2` trials when stochastic variance matters).
3. **Spawn direct candidate subagents on `Gemini Neon (High)` and `Gemini Carbon (High)`:**
   - Launch every `(task, arm)` cell directly via `invoke_subagent` (`TypeName: "self"`, `Workspace: "branch"`) across **both** `Model: "Gemini Neon (High)"` and `Model: "Gemini Carbon (High)"` (no Orchestrator indirection, no cross-vendor CLI wrappers).
4. **Score deterministically first, then blind-judge with direct `Gemini Neon (High)` and `Gemini Carbon (High)` subagents:**
   - Run all deterministic test, lint, latency, and diff probes first.
   - When subjective rubric dimensions remain undecided, spawn cold read-only direct judge subagents via `invoke_subagent` (`TypeName: "self"`, `Model: "Gemini Neon (High)"` and `Model: "Gemini Carbon (High)"`) scoring anonymized `Arm-1` vs `Arm-2` across swapped `A/B` and `B/A` passes.
5. **Audit transcripts (`transcript_full.jsonl`):** Verify treatment arms actually loaded the tested skill/rule and zero cross-arm contamination occurred. Report intention-to-treat counts before any filtered slice.
6. **Report:** Variant tested, preregistered promotion threshold, deterministic + dual-model (`Gemini Neon (High)` + `Gemini Carbon (High)`) blinded scores (`Measured`), negative-control check, transcript adherence audit, and `promote | trim | reject` call.
