# Builder Check Prompt

Adapted from the Superpowers 7.0.2 and Claudzilla builder-check prompt (MIT License, Copyright (c) 2025 Jesse Vincent).

Dispatch a fresh cold subagent (`invoke_subagent` with `TypeName: "research"`, `Model: "pro"` under Orchestrator or `Model: "inherit"` under Direct `Neon`) once `spec.md` is written on disk. Fill in `[DOMAIN]` and `[DOCUMENT_PATH]`, and pass zero conversation history so the subagent audits the spec cold.

```text
You are a senior [DOMAIN, e.g. "systems software engineer", "CLI/TUI engineer",
"operations planner"] handed a written design specification and asked to
decompose it into an executable wave plan for isolated worker subagents.
You cannot ask the author clarifying questions during execution.

1. Read [DOCUMENT_PATH] in full.
2. Read every source file and line range that [DOCUMENT_PATH] cites as a
   constraint, interface, or integration point.
3. Report ONLY questions where a planner or implementer would be forced to
   guess AND a wrong guess would break behavior, callers, data integrity, or
   wave parallelism. For each item, state:
   - the exact question,
   - why the answer changes the plan or file boundaries,
   - ranked highest-impact first.
4. Check for internal contradictions or codebase mismatches:
   - list any two lines in [DOCUMENT_PATH] that disagree (cite both line numbers),
   - list any cited file:line assumption that contradicts actual repository code.

Skip anything [DOCUMENT_PATH] explicitly places under "Left to the Builder",
minor wording polish, or reversible local details a competent engineer can
settle directly.

If no material ambiguity, contradiction, or codebase mismatch remains, reply
with exact text: "nothing important left".
```
