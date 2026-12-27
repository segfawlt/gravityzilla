---
name: compound-refresh
description: Audit and refresh docs/learnings/ and .agents/rules/ for stale guidance, broken links, duplicates, index drift, and promotion candidates after refactors or cleanup asks.
---

# Compound Refresh

Keep `docs/learnings/` (and promoted `.agents/rules/*.md` guardrails) accurate, searchable, and
aligned with current code. This workflow maintains version-controlled team knowledge; it does not
mirror lessons into auto memory (`~/.agents/memories/`) or managed skills.

## Scope

Use the scope named by the user. Without a scope hint, audit all of `docs/learnings/` plus
`.agents/rules/`.

For 20 or more learning files, triage first:

1. Read every frontmatter block and group by category or module.
2. Check whether primary referenced files and symbols still exist.
3. Start with the cluster containing the most broken or stale references.

For smaller corpora, review every learning in one pass.

## Interaction

Default to action for unambiguous Keep, Update, and broken-index repairs. Ask the user (via
`ask_question` or plain text) only when Delete, Replace, Consolidate, or Promote has materially
different valid outcomes the user must choose. Batch related questions in one call and provide a
recommendation.

If running headlessly, complete every non-destructive repair and report unresolved decisions; do not
fail the audit merely because the session is non-interactive.

## Outcomes

| Outcome         | Condition                                                                         | Action                                                                                    |
| --------------- | --------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| **Keep**        | Guidance remains correct and useful                                               | No learning edit; report it as reviewed                                                   |
| **Update**      | Core lesson is correct but paths, names, links, or examples drifted               | Edit in place and set `last_updated: <today>`                                             |
| **Consolidate** | Two correct learnings substantially overlap                                       | Merge unique content into one canonical document, then remove the duplicate with approval |
| **Replace**     | Core guidance is misleading and current architecture requires different guidance  | Write a verified successor through `compound`, then remove the old document with approval |
| **Delete**      | Implementation and problem domain are gone and no meaningful inbound link remains | Remove with approval; Git history preserves it                                            |

If the Solution, Guidance, or Why section requires substantive rewriting, classify it as Replace,
not Update.

## Audit Procedure

### 1. Validate structure

List files, search (`rg`), and read focused sections to verify:

- Every learning has `title`, `category`, `tags`, and `date` frontmatter.
- `tags` is a YAML array.
- Every document ends with `## References` and one integer.
- Category directories and slugs match the `compound` conventions.
- `last_updated` appears only on documents changed after creation.

### 2. Validate the index

For every `docs/learnings/README.md` entry:

- Confirm its relative Markdown link resolves.
- Confirm title, category, summary, and tags still describe the target.
- Remove entries whose target no longer exists.

Add missing entries for valid learning files. Replace non-portable wiki links such as `[[slug]]` with
relative Markdown links so repository renderers and file tools expose navigable targets.

### 3. Validate guidance against code

Check the learning's primary files, symbols, behavior, and examples against current implementation.
Do not treat a renamed file as deleted guidance: search for moved symbols before classifying drift.

Keep evidence separate from inference. A passing historical test alone does not prove current
architecture still follows the documented pattern.

### 4. Detect overlap

Search titles, tags, modules, root causes, and recommendations across the corpus.

- Same problem, root cause, and fix: Consolidate.
- Same area but different constraint or failure mode: keep both and add reciprocal relative links.
- Shared background only: Keep; do not merge distinct lessons into a generic document.

### 5. Guard destructive outcomes

Before recommending Delete, verify all three:

1. The implementation is gone or fully superseded.
2. The problem domain is no longer active.
3. Inbound links are absent or only decorative.

If any check fails, prefer Update, Replace, or Consolidate.

### 6. Check terms and promotions

Inspect `## Pending Terms` in the index. At five terms, recommend bootstrapping `docs/CONCEPTS.md`;
create it only with explicit user approval.

Verify every `## Promote Candidates` entry against its learning's reference count. Two or more
references (or a Day-1 fast-track flag for security, data-loss, build-trap, or user-corrected
invariants) makes a candidate, not an automatic project rule.

Promotion approvals — and destructive Replace, Delete, or Consolidate actions — always require an
explicit user decision. Present them as a reviewable proposal artifact (`learning_proposal.md` with
`RequestFeedback: true`, or an inline diff block in CLI) stating classification, scope, trigger or
target, rationale, and exact diff before editing.

When approved, prefer scoped rules or skills over growing `AGENTS.md`:

```markdown
---
trigger: glob
globs: "*.ts, apps/server/src/hono/**/*.ts, apps/server/src/bot/**/*.ts"
description: One-line summary of the guardrail
---

- DO ... (link: docs/learnings/<category>/<slug>.md)
- DO NOT ...
```

For cross-cutting domain guardrails without clean file globs, use `trigger: model_decision`:

```markdown
---
trigger: model_decision
description: Apply when writing or reviewing <domain> changes.
---

- DO ... (link: docs/learnings/<category>/<slug>.md)
- DO NOT ...
```

For reusable multi-step procedures or recovery runbooks, promote to `.agents/skills/<name>/SKILL.md`
instead of a rule.

Save rule promotions as flat `.agents/rules/<topic>.md` files (5–20 lines of imperative DO / DO NOT
bullets linking back to the full learning) and mark the source learning's `title` with `[PROMOTED]`.
Antigravity natively discovers flat `.agents/rules/*.md` files (nested subdirectories require
`.agents/rules.json`), silently discards files with missing frontmatter or invalid `trigger`
(`always_on`, `model_decision`, `glob`, `manual`), requires `globs` as a comma-separated string
(not a YAML list; quote patterns starting with `*` so YAML does not treat `*` as an alias anchor),
and enforces a 24 KB (`24,000` bytes) per-file cap plus a 20,000-token aggregate `always_on`/global
rules budget.

### 7. Validate workspace rules

For every `.agents/rules/*.md` file (and nested rules):

- Confirm valid YAML frontmatter with `trigger` in `{always_on, model_decision, glob, manual}`; warn
  on missing or invalid triggers because Antigravity silently discards those files.
- For `trigger: glob`: verify `globs` (or `glob`) is a comma-separated string (not a YAML list),
  leading `*` patterns are quoted, and at least one existing file matches (`rg --files -g '<glob>'`).
- For `trigger: model_decision`: confirm a non-empty `description` is present.
- Flag nested `.agents/rules/**/*.md` files not registered in `.agents/rules.json`.
- Confirm linked learnings still exist and the guardrail still matches current code.
- Flag rules longer than ~25 lines (move detail back into the linked learning) and hard-flag files
  approaching or exceeding 24,000 bytes.

### 7b. Prune dead or mechanically enforceable prose (`no-prose` pass)

When auditing `AGENTS.md`, `.agents/rules/*.md`, or verbose workspace instructions, classify each individual claim into one of three buckets:

1. **Restates code, types, scripts, or active linters:** Propose deleting the duplicate prose.
2. **Mechanically enforceable (`~/.agents/skills/correct/SKILL.md`):** Convert into a type signature, custom lint/check whose error message names the replacement, or regression test; verify the check fails on a real violation first, then delete the replaced prose.
3. **Irreducible operational, security, or judgment guardrail:** Keep concise (`<= 25` lines per scoped rule). Never delete runtime, security, or policy rules without verified enforcing code; for contentious prose bloat, offer a blinded ablation check via `~/.gemini/config/skills/pstack/playbooks/eval.md`.

### 8. Check discoverability integration

Verify that either global instructions (`GEMINI.md`) or the repository's `AGENTS.md` (or
`CLAUDE.md`) points agents to `docs/learnings/README.md` before relevant non-trivial work and names
the `compound` trigger. If neither covers both, report the gap rather than editing persistent
instructions implicitly.

## Completion

Report:

- Keep, Update, Consolidate, Replace, and Delete classifications.
- Files changed and destructive decisions deferred.
- Broken links, missing index entries, metadata errors, and dead rule globs repaired.
- Pending terms and promotion candidates.
- Whether global (`GEMINI.md`) or per-repo (`AGENTS.md`) discovery and trigger integration are sufficient.
