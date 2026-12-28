---
name: lens-architecture-contracts
description: "[lens:review] Audit duplicated business-rule or provider-signal owners, leaked domain/transport boundaries, broken adapter and error contracts, breaking API/CLI/config changes, and glossary homonyms."
lens: review
disable-slash-command: true
---

# Architecture & Contracts Review Lens (`[lens:review]`)

Catch drifted rule or signal owners, leaked layer boundaries, substitutability or error-contract breaks, incompatible external interfaces, and conflicting domain terms before merge.

## When to Attach

- Changes touching shared business rules, status/plan/role lists, date cutoffs, or money/access calculations.
- New or edited parsers, regexes, webhook handlers, or field fallbacks reading external provider payloads.
- Workflows duplicated across HTTP, RPC, GraphQL, CLI, background jobs, or agent tools.
- Module/facade splits, persistence schema edits, cross-context imports, or dependency-inventory updates.
- Interfaces with multiple adapters/providers, error unions, rollback/retry paths, or transaction boundaries.
- Public API, CLI, wire-payload, serialization, config-precedence, or feature-flag changes.
- Renamed fields, new user-facing terms, or cross-transport labels that risk glossary drift (read-only).

## Candidate-Ledger Protocol

1. Read full touched files, direct callers, base boundary rules, and any owner/dependency inventory before judging.
2. Log every suspected hazard in a numbered **Candidate Ledger** (`# | Surface / Files | Hypothesis | Status | Evidence`).
3. Mark an entry `FALSIFIED` **only** with exact `file:line` proof:
   - Duplicated rule/signal/workflow owners: trace a concrete input `[A, B]` through both sites (`file:line` each).
   - Adapter parity and feature-flag combos: trace at least two implementations `[A, B]` or two flag/lifecycle states side by side.
   - Synonyms/homonyms/cross-transport drift: trace two call sites `[A, B]` and record what each returns.
4. Tag surviving findings `Observed` (executed failing repro or wire/test check) or `Inferred` (`file:line` caller trace).
5. Keep domain-language checks strictly **read-only**: report homonyms, synonyms, and broken promises without creating or editing `docs/glossary.md`.
6. Report `Dropped: N (reasons)` for falsified leads; never delete exports or reclassify stored history inside a review pass.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Duplicated business rule | Literal status/plan/role lists, state filters, or date/sum formulas in `2+` sites with divergent output on one input `[A, B]` | Route both callers to one owner function; avoid caller-mode flags and behaviorless constants files |
| Duplicated provider signal | Local regex, key read, or fallback chain re-interpreting a webhook/API field across `2+` modules (`[A, B]` diff) | Centralize in one provider translator (or pure domain owner cross-provider); keep raw metadata verbatim |
| Drifted multi-entrypoint workflow | HTTP/CLI/job/tool paths assemble auth, validation, writes, and errors separately; divergence on refusal or replay | Extract one application operation preserving actor and transaction boundary; test refusal with zero writes |
| Oversized or incoherent facade | Public delegates span unrelated lifecycles, writers, or terms; dynamic refs/aliases hide real callers | Classify retain vs internal extract vs split; never add pass-through sub-facades or widen exception lists |
| Leaked domain contract | Callers reproduce auth, calculations, multi-step writes, or internal `lock`/`upsert` orchestration across surfaces | Narrow the consumer-facing contract; separate internal collaboration protocols from public APIs |
| Inverted dependency edge | Domain policy imports infra, UI, framework, or provider response types; swapping a provider forces policy edits | Translate at the boundary, pass plain values, or inject a minimal consumer-owned interface |
| Presentation inside domain | Translation calls, formatted amounts/dates, CSS variants, URLs, or localized text enter domain returns or DB writes | Return `{kind, native values}`; render copy/links at the transport; flag existing stored rows for decision |
| Overloaded schema / polymorphic link | Model reads other tables/clock/settings; wide table blends concerns; `kind + id` lacks FK or adds nullable groups per kind | Move cross-record rules to services/translators; use real-FK join tables unless audit/snapshot/provider ID |
| Reciprocal context coupling | New edge, cycle, or private-module bypass vs recorded dependency inventory (separate runtime calls from type refs) | Move one owning decision behind the public facade; never regenerate inventory files to bless bypasses |
| Broken adapter substitutability | Implementations `[A, B]` diverge on missing config, dry-run validation, partial success, replay, or unsupported feature vs load error | Share one behavioral contract suite across adapters; enforce consumer replay safety and narrowest guarantee |
| Weak or leaked error contract | Implicit fallthrough, lost rollback reason, collapsed union, or raw provider message leaked across transport boundary | Define closed error unions at the owner; keep unexpected faults observable and provider text private |
| Breaking API/CLI compatibility | New mandatory input, removed field, range/nullability/default shift, or added enum member breaking exhaustive readers | Replay an old request and decode a new response with an old fixture; add compat bridge with retirement note |
| Inconsistent sibling API design | Parallel operations disagree on naming, idempotence, status codes, nullability, empty results, or pending-vs-done state | Align sibling semantics to consumer task and transport rules so clients drop special-case branching |
| Unmeasured payload bloat | Large or async wire payload serialized blindly, or trimmed fields altering precision, dates, locale, nulls, or auth | Measure warmed small/typical/large producers in wire bytes; assert exact receiver equality before trimming |
| Config precedence or falsy trap | Missing, empty, malformed, `0`, `false`, or string `"false"` behaves unexpectedly across build/start/runtime readers | Trace full precedence table (keys/sources only, never secret dumps); add synthetic boot/parser test |
| Unsafe feature-flag lifecycle | Flag diverges across request/job/read, flips mid-flight, breaks on disable after new writes, or proposes premature removal | Trace subject across states and rollback window; verify envs, active clients, and queued payloads first |
| Domain-language conflict (read-only) | Synonyms, homonyms, false friends, code-only terms, or broken promises across code, UI, API, and docs (`[A, B]` proof) | Flag conflict, authority question, and compat constraint in report; do not create or edit `docs/glossary.md` |

For exhaustive search leads, comparison matrices, edge-case traps, and verification recipes, read [references/deep-checks.md](references/deep-checks.md).
