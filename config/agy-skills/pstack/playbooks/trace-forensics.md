# Trace Forensics Playbook

**Diagnose offline trace, flamegraph, crash dump, or `.jsonl` log artifacts.** Read-only diagnosis unless fix is requested.

1. **Inspect schema & bounds first:** Determine format, time window, event counts, and truncation markers (check `transcript_full.jsonl` when `transcript.jsonl` truncates content).
2. **Script reduction (`principle-build-the-lever`):** Query or aggregate large logs with a short Python/jq/sqlite script (or `research` subagent) instead of reading raw dumps into context.
3. **Resolve frames & correlate:** Map hot/failing events directly to `file:line` symbols in the repository at the matching commit SHA; call out unmapped frames explicitly rather than guessing.
4. **Compare paired captures** (good vs bad run) when available; otherwise label the conclusion as the strongest artifact-backed hypothesis (`Observed` vs `Inferred`).
5. **Report:** Artifact inspected, reduced finding, `file:line` mapping, and whether paired diffing confirmed causality.
