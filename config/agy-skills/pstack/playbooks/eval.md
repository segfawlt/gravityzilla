# Eval Playbook

**Blinded empirical comparison of skill, prompt, or code variants.** Scale ceremony to stakes: use deterministic checks whenever possible and reserve LLM judging for genuinely subjective dimensions.

## Blinding Non-Negotiables

- Zero meta-cues (`eval`, `benchmark`, `rubric`, `candidate`, `variant`, `judge`, `ablation`) in prompts, directory names, or files visible to candidates.
- Use organic user prompts and neutral workspace paths; never tell a candidate other arms exist or ask it to self-report which rules/principles it followed.
- Judges score sanitized labels (`Arm-1`, `Arm-2`) blind to condition and model; swap A/B presentation order across two passes to cancel position bias and check for length/verbosity bias.

## Steps

1. **Preregister before running:** Freeze control vs treatment variants, representative tasks (including a negative-control task to catch over-triggering), deterministic pass/fail probes, 3–6 criterion rubric (held back from candidates), and the promotion rule.
2. **Prepare isolated hermetic workspaces** per `(task, arm, trial)` cell (`k >= 2` trials when stochastic variance matters).
3. **Fan out candidates** via `run_workflow` (`~/.gemini/config/skills/arena/SKILL.md` Phase B) on matched model tiers.
4. **Score deterministically first**, then run a blinded cold judge subagent (`Model: "pro"`) only if subjective quality remains undecided.
5. **Audit transcripts (`transcript_full.jsonl`)** to verify treatment actually loaded the tested file and zero cross-arm contamination occurred. Report intention-to-treat counts before any filtered slice.
6. **Report:** Variant tested, preregistered promotion threshold, deterministic + blinded scores (`Measured`), transcript adherence check, and `promote | trim | reject` call.
