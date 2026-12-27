---
name: compound
description: "Capture a verified, durable bug fix, workaround, or decision in docs/learnings/. Trigger after \"that worked\", \"it's fixed\", \"working now\", or solving non-obvious bugs."
---

# Compound Learning

Capture verified project knowledge so future agents do not repeat the investigation. This workflow
writes version-controlled team knowledge under `<repo>/docs/learnings/`.

Layer boundaries (do not duplicate a lesson across them):

| Layer | Holds |
| --- | --- |
| `AGENTS.md` | Static project contract: map, stack, commands, invariants |
| `.agents/rules/*.md` | Short scoped DO / DO NOT guardrails (`trigger: glob` or `model_decision`; promoted learnings or `/learn`) |
| `.agents/skills/<name>/SKILL.md` | Reusable multi-step procedures and runbooks (on-demand or `/<skill-name>`, via promotion or `/learn`) |
| `docs/learnings/` (this skill) | Full technical postmortems, root causes, dead ends, patterns |
| `/learn` (built-in) | Immediate workspace or global rule/skill creation or update after an explicit correction or tricky setup (mandatory proposal artifact) |
| `/correct` | Structural enforcement (architecture, types, lint, tests) for repeated mistake classes |
| Auto memory (`~/.agents/memories/`) | Non-code only: user, feedback, project status, references |

Never write a technical lesson into auto memory, and never write personal preferences here.

## Strict Gate

Write a learning only when all three conditions hold:

1. The problem or decision is solved and verified.
2. The lesson is non-trivial; not a typo or obvious one-line correction.
3. The lesson is durable; a future agent could plausibly repeat the mistake.

Then require at least two "yes" answers:

- Would a future agent likely make the same mistake without this document?
- Is this a non-obvious library, framework, platform, or project workaround?
- Does it contradict a likely assumption?
- Will the pattern recur in the same module or area?

If either gate fails, do not write. Report: `No learning captured — <reason>.`

### Multi-Lesson Sessions (Capture All Distinct Lessons)

When a session solves **multiple** distinct bugs, invariants, workarounds, or design decisions:

1. Enumerate every substantive change made during the session before judging any of them.
2. Evaluate the Strict Gate **independently per distinct root cause or pattern** — never stop after writing just one file or fold unrelated fixes into a single vague note.
3. Write or update one `docs/learnings/<category>/<slug>.md` file per qualifying distinct lesson (`1..N` files), updating `docs/learnings/README.md` once for all additions/updates.
4. For each fix that did not qualify, state its specific skip reason (`agy-compound skip "<item>: <reason>"` when recording routine skips).

## Storage

Write `docs/learnings/<category>/<slug>.md` at the repository root. Use a descriptive 3–6 word
kebab-case slug with no date; frontmatter `date` is canonical.

**Categories:** if `docs/learnings/README.md` already lists categories, use those (first match
wins). Otherwise use the first matching default:

- `build-errors/` — compiler, bundler, package manager, toolchain
- `test-failures/` — test runner, mocks, fixtures, assertions
- `runtime-errors/` — crashes, unhandled rejections, resource leaks
- `database-issues/` — schema, migrations, queries, transactions
- `security/` — auth, permissions, secrets, injection, trust boundaries
- `integration-issues/` — HTTP routes, APIs, IPC, streaming, middleware
- `platform-issues/` — OS, desktop environment, drivers, shells, packaging
- `logic-errors/` — state machines, ordering, concurrency, business logic
- `performance/` — latency, memory, scaling
- `architecture-patterns/` — module boundaries and architecture decisions
- `design-patterns/` — reusable non-architectural patterns
- `conventions/` — team-agreed practices
- `tooling-decisions/` — durable tool or library choices
- `best-practices/` — fallback only when no narrower category fits

**Bootstrap:** if `docs/learnings/` does not exist, create `docs/learnings/README.md` with this
skeleton before writing the first learning:

```markdown
# Learnings Index

Indexed catalog of durable lessons captured by the `compound` skill. Check entries with relevant
tags before non-trivial work.

## Pending Terms

## Promote Candidates

Lessons referenced 2+ times (or flagged Day-1 fast-track). Promotion is a user decision.
```

## Document Tracks

### Bug track

```markdown
---
title: Short searchable title
category: logic-errors
module: src/path/to/module.ts
tags: [area, invariant]
problem_type: logic-error
date: YYYY-MM-DD
---

# Short Searchable Title

## Problem

What was broken and where.

## Symptoms

Observable behavior and exact errors.

## What Didn't Work

Failed approaches and why they failed.

## Solution

The verified fix, with focused code when useful.

## Why This Works

The root cause and why the fix addresses it.

## Prevention

A behavioral check, invariant, or regression scenario that prevents recurrence.

## References

0
```

### Knowledge track

```markdown
---
title: Short searchable title
category: architecture-patterns
module: src/area
tags: [architecture, boundary]
problem_type: design-decision
date: YYYY-MM-DD
---

# Short Searchable Title

## Context

What prompted the guidance.

## Guidance

The durable practice or decision.

## Why This Matters

The consequences of following or ignoring it.

## When to Apply

Concrete applicability boundaries.

## Examples

Focused examples when useful.

## References

0
```

Required frontmatter: `title`, `category`, `tags`, and `date`. `module` and `problem_type` are
recommended. Add `last_updated` only when updating an existing learning. `tags` must be a YAML
array. Quote YAML values containing `: ` or ` #`.

Every learning ends with `## References` followed by one integer. New learnings start at `0`;
creation is not a consultation reference.

## Workflow

### 1. Detect overlap

Before writing:

- List the files in the target `docs/learnings/<category>/` directory.
- Search (`rg`) category titles, tags, modules, and `docs/learnings/README.md`.
- Check active rules and skills (`AGENTS.md`, `.agents/rules/*.md`, `.agents/skills/*/SKILL.md`) for overlapping guidance.
- Read the closest matches.

Classify overlap:

- **Existing rule or skill failed/drifted:** An active rule or skill already covers this area, but was outdated, incomplete, or missed an edge case. Flag it for immediate update via a reviewable proposal (or escalate to `/correct` if a prose rule was violated again) rather than burying the fix only in a new learning doc.
- **High:** same problem, root cause, and fix. Update the existing document and add
  `last_updated: <today>`.
- **Moderate:** same area, different lesson. Create a new document and add standard relative
  Markdown links in both documents.
- **Low or none:** create the new document.

Never create two documents for the same lesson.

### 2. Write or update the learning

Use the appropriate track. Include observed evidence, the verified fix or decision, its limits, and
prevention. Do not record speculation as durable guidance.

### 3. Update the index

Add or update the matching category bullet in `docs/learnings/README.md` (create the `## <category>/`
heading if missing):

```markdown
- [Title](./category/slug.md) — one-sentence retrieval summary. `#tag1 #tag2`
```

Keep the index link, title, summary, tags, and target synchronized. Remove stale index entries whose
targets no longer exist.

### 4. Surface project terms

Identify terms whose project meaning is not obvious from ordinary usage. If `docs/CONCEPTS.md`
exists, add a one-line definition; otherwise add the term under `## Pending Terms` in the learning
index. Self-explanatory UI names do not qualify.

At five pending terms, report that `docs/CONCEPTS.md` should be bootstrapped. Create that separate
glossary only with explicit user approval.

### 5. Check discoverability

Verify that either global instructions (`GEMINI.md`) or the repository's `AGENTS.md` (or `CLAUDE.md`)
points agents to `docs/learnings/README.md` and names the `compound` trigger. If neither does,
report the integration gap and suggest adding the two lines below (in `GEMINI.md` for all repos or
`AGENTS.md` when repo portability is needed). Do not edit persistent instructions unless the user
explicitly asks.

```markdown
- Before non-trivial work, inspect `docs/learnings/README.md` for matching tags.
- After a durable non-obvious fix, workaround, or design decision, use the `compound` skill.
```

### 6. Track consultations

When an existing learning materially guides current work, increment its `## References` integer by
one. Reading for inventory, audit, or overlap detection does not count.

At two references (`References >= 2`, meaning the third total occurrence after creation at `0`),
add or update its `## Promote Candidates` bullet in `docs/learnings/README.md`.

**Day-1 fast-track (`0` refs):** Immediately flag security or data-loss footguns, broken-build
traps, or explicit user corrections under `## Promote Candidates` rather than waiting for two
consultations.

Promotion is always a user decision. Targets in priority order:

1. Structural enforcement via `/correct` (architecture, stronger types, lint/CI check whose error
   names the fix, or regression test) when the repeated pitfall can be made impossible in code.
2. A file-scoped guardrail in `.agents/rules/<topic>.md` (`trigger: glob`, with `globs` as a
   comma-separated string and leading `*` patterns quoted) when tied to specific file patterns.
3. A domain-scoped guardrail in `.agents/rules/<topic>.md` (`trigger: model_decision` with a
   required `description`) when cross-cutting and not cleanly expressed by file globs.
4. A project skill in `.agents/skills/<name>/SKILL.md` when the lesson is a reusable multi-step
   procedure or recovery runbook.
5. A one-line rule in `AGENTS.md` only when it applies project-wide on every turn (conserving the
   20,000-token always-on rules budget).

Never promote automatically. Present every promotion as a reviewable proposal artifact
(`learning_proposal.md` with `RequestFeedback: true`, or an inline diff block in CLI) stating
classification, scope, trigger or target, rationale, and exact diff before writing.

## Completion Output

After writing/updating learnings (or determining none qualify), if `~/.local/bin/agy-compound` is installed, record or skip so the audit trail stays complete:

```bash
# After writing/updating 1..N learning files:
test -x ~/.local/bin/agy-compound && ~/.local/bin/agy-compound record --files docs/learnings/<cat>/<slug1>.md ... --summary "<concise note>"

# Or if all fixes were strictly routine/trivial:
test -x ~/.local/bin/agy-compound && ~/.local/bin/agy-compound skip "<item>: <reason>"
```

CLI debugging subcommands (`~/.local/bin/agy-compound`):

- `status` — show gate mode, learnings index health, promote candidates, and audit tallies
- `audit [-n 15] [--all]` — audit turns (read-only vs substantive edits vs captured/skipped/missed)
- `doctor` — verify `Stop` hook wiring, frontmatter/reference format, and index completeness
- `extract [--dry-run]` — manually extract `1..N` candidate learnings from a transcript
- `logs [-n 40]` — tail `compound.log`
- `on` / `off` / `mode <gate|auto>` — toggle Stop-hook compound check

New document:

```text
Learning captured: docs/learnings/<category>/<slug>.md — <title>.
Term surfaced: <term or "none">.
References: 0.
```

Updated document:

```text
Learning updated: docs/learnings/<category>/<slug>.md — <title>.
References: <n>.
```
