# Architecture & Contracts Deep Checks

Exhaustive subsystem audit and `/interrogate` reference covering duplicated owners, boundaries, contracts, wire behavior, configuration, flags, and read-only domain language. Read `AGENTS.md`, repo conventions, and any owner/dependency inventory before running checks. Report findings first; edit code only when authorized.

## 1. Duplicated Owners and Entrypoints

### Business-rule owners (`rule-owner-audit`)

Search for product decisions answered outside the named owner:
- Literal lists comparing `plan`, `status`, `type`, `source`, or `role`; standalone constants holding those lists.
- Predicates on `deleted`, `archived`, `hidden`, or `cancelled` state outside the data-query layer.
- Sums, fees, totals, or balance arithmetic recomputed in UI/web handlers when the domain or another transport already returns the figure.
- Date comparisons deciding `due`, `expired`, `overdue`, or `today`.
- The same condition repeated `3+` times without a named owner.

Compare each site (`file:line`, exact set/condition, layer, tenant scope, what it decides) against the owner and classify:
- **Same rule:** identical meaning and set -> call the owner (extend query step/predicate if missing).
- **Drift:** same intent, different result on one reachable input `[A, B]` -> write a failing test first, report user-visible effect, route to owner.
- **Another concept:** intentionally different set (history, docs, test fixture) -> keep and rename honestly.
- **Web recomputation:** duplicate formula in transport/UI -> read the domain value and delete the local math.

Exceptions worth keeping: injected clock, distinct tenant scope, or compile-time requirement — state why. Reject an owner parameterized by caller flags to serve two concepts, and reject a behaviorless "shared constants" module. Rank money and access rules first.

### Provider-signal owners (`provider-signal-owner-audit`)

One external payload fact (webhook field, status/event string, description phrase, metadata key, category label, fee type) gets one owner module. Search by signal, not function name:
- HTTP clients and webhook receivers, regexes, string-key lookups (`status`, `type`, `event`, `code`, `category`, `metadata`).
- Literal list comparisons, dotted event names (such as `invoice.paid`), and two-field fallback chains in code or SQL (`coalesce`).

For every module that *implements* interpretation (skip mere callers of an owner), compare: words, anchors, accents, case sensitivity, digit counts, integer-vs-string coercion, defaults for missing/unknown values, fallback order, and exclusions.

Migration traps:
- Read real provider payloads before trusting text heuristics; prefer a structured field when present, measure coverage, and keep a fallback.
- Taking the union of two copies can widen an existing caller — decide per caller whether widening is a fix or regression.
- Keep raw provider metadata verbatim at translation; keep deliberate caller policy as a named owner function, never a local regex.
- Never reclassify stored history in a migration change; report affected row counts when matching behavior shifts.

### Entrypoint centralization (`entrypoint-centralization-audit`)

Pick one business action and trace HTTP handlers, resolvers, CLI commands, background jobs, and agent tools down to the final write or emitted event. Compare synchronous and async paths for the same actor, target, and intent.

Build a step matrix per entrypoint: input translation -> auth -> validation -> reads -> transaction -> side effects -> error translation. Mark skipped or reordered steps and behavior under partial failure, replay, or resume (a job may legitimately resume a committed step rather than re-run the whole command). Propose one shared application operation preserving actor context and atomicity — never a wrapper stuffed with per-channel flags. Require a regression test per channel plus one refusal with zero side effects.

## 2. Boundaries, Schemas, and Dependencies

### Domain boundaries (`domain-boundary-audit`)

Separate five concepts: business bounded context, code namespace, public facade, aggregate, and deploy unit. A table, screen, provider name, or large file never justifies a new bounded context by itself.

Build a capability matrix (`capability | public ops | callers | invariants/lifecycle | data/writer | deps/effects | evidence`). Inventory callable operations (separating overloads, defaults, delegates, and generated APIs). Trace callers across all transports, jobs, aliases, captures, registries, serialized module names, and dynamic dispatch. Test candidate groups:
- Can its purpose and authoritative data be stated without naming a UI screen?
- Do shared rules, lifecycle, and vocabulary hold inside it (no word changing meaning across groups)?
- Which writes must commit together, and who owns the transaction?
- Would splitting remove unrelated public capabilities, or merely rename a large facade while keeping every delegate?

Compare retaining the context, extracting an internal service/read model, or splitting into a new context. Respect existing architecture guards and no-growth exception gates; declared legacy debt is not approved API. Never widen exports or exception lists to hide violations.

### Domain contracts (`domain-contract-audit`)

Classify every exported operation: public domain capability, internal collaboration protocol, simple read, transport adapter, or compatibility bridge. Record consumers, scope/actor and client-controlled ID/FK obligations, normalization, validation timing, native returns/errors, and side effects (flag unexpected writes on read paths).
- Inspect internal verbs (`lock`, `upsert`, `preload`, `*_in_transaction`): valid for narrow internal collaboration, suspect when exposed on a consumer facade or used across contexts bypassing facades.
- A zero-hit grep does not prove zero callers when external clients, serialized job payloads, or dynamic registries exist — mark reachability `unverified`.
- Keep external wire/job contracts distinct from internal APIs; add direct behavioral contract tests, not delegation assertions. Keep simple data reads direct without pass-through wrappers.

### Dependency direction (`dependency-direction-audit`)

Locate composition roots and draw both source-dependency direction and runtime-call direction for one operation (resolve aliases, generated registrations, and types leaked in public signatures). Apply the swap test: change one provider response type and list policy code forced to edit. Construction in a composition root is fine; policy importing infra, UI, framework, or provider types is a leak. Pick the smallest fix (translate at boundary, pass a value, or inject a tiny consumer-owned interface). Avoid ports around stable utilities.

### Presentation boundary (`presentation-boundary-audit`)

Search domain code, schemas, and delivery services for translation calls, labels, formatted money/dates, CSS variants, HTML markup, routes, or URL templates (exclude actual renderers/templates/mailers/AI copy modules). Classify each hit:
- **Stored text:** translated/formatted string reaches a write or bulk update -> store `{kind, native values}`; state what happens to existing rows (do not write a migration unasked).
- **Schema/read text:** label, sentence, CSS variant, or formatted figure returned -> return `{kind, native values}` and name the transport renderer.
- **Service owns copy:** module decides, delivers, and writes title/body -> move copy to a locale-aware renderer.
- **URL in domain:** route helper or URL template inside domain logic -> return the record and build links at the boundary.

Trace one caller per transport to check duplication, downstream comparisons/parsing, and untranslated literals. Reject fixes that move translation into another domain module or add a locale parameter to a calculation.

### Schema and facade responsibilities (`schema-responsibility-audit`)

Use size and recent commit churn only to rank reading order, never as findings by themselves.
- Keep in a persistence schema: fields, associations, local validation, predicates over own fields. Move out: reads of other tables/clock/settings, matching/hashing/scheduling/slot math, provider normalization, display labels.
- Group wide tables by concern (identity, billing, attribution, preferences, timestamps, transient request state) with field counts and seams (validator, embedded value, separate table — schema splits require product/migration approval).
- Flag polymorphic links unless justified (provider ID, audit log outliving target, billing/legal snapshot): `kind + id` missing a real FK for owned rows; nullable column groups per target kind; mutually exclusive nullable FKs requiring new columns per kind; copied target fields that must stay current.
- Cluster large facades/modules by helpers used and callers reached. Keep pipelines, state machines, and single transaction boundaries whole. Pure moves keep identical logic, public names, and query shapes; sub-facades that only forward calls are not a repair.

### Context dependency graphs (`context-dependency-audit`)

Check recorded dependency inventories and branch diffs first (never regenerate an inventory file to bless a bypass — only shrink reviewed entries). Build a temporary directed-edge graph from imports/build metadata if none exists. Count directed edges, reciprocal pairs, strongly connected groups (cycles), and private-module bypasses.
- Separate type/data contracts, composable queries, and literal module references from runtime calls; a reciprocal pair alone does not prove a runtime loop.
- Trace caller, callee, data owner, transaction, retries, and domain decision; prefer migrating one owning decision behind the public facade over adding repository delegates.

## 3. Adapter and Error Contracts

### Behavioral substitutability (`behavioral-contract-audit`)

Require `2+` implementations (for `1`, compare documented promise vs consumer and label substitution unproven). Follow caller -> registry/config -> adapter -> translator -> stored record -> retry path. Build an **implementation x scenario** matrix comparing:
- Success shape, units, provider identity, and defaults.
- Missing auth config and dry-run validation (must leave local and remote state unchanged).
- Partial success, repeated idempotency key, ambiguous remote result, and permanent rejection.
- Local writes, outbound calls, and optional-method probes (distinguish unsupported feature from failed module load without unloading shared code).

Run the same business assertion against every adapter (keep provider-specific checks separate). Inspect the consumer too: ensure locally confirmed records cannot bypass required checks, replay cannot double-apply effects, and validation never consumes pending work. Exercise retries with isolated fixtures/mocks, never live operations.

### Error contracts (`error-contract-audit`)

Trace returned codes, result variants, thrown exceptions, rollback reasons, retries, and transport translations across callers.
- Inspect implicit fallthrough, invalid casts, stale records, repository errors, auth refusals, and idempotent replays.
- Define closed error unions at the owner; leave external failures open only at pass-through boundaries with explicit rationale. Avoid collapsing distinct errors into one generic value.
- Keep unexpected faults observable and raw provider messages private.
- Verify one representative success, one refusal with zero writes, and one retry or partial failure. Report unreachable branches separately; demand production evidence before deleting them.

## 4. External Contracts, Serialization, Config, and Flags

### API compatibility (`api-compatibility-audit`)

Compare against the released baseline (schema, SDK, version policy, consumer versions, deprecation window) — never assume the current branch matches production. Inspect requests and responses separately: new mandatory inputs, removed fields, type ranges, nullability, enum additions (can break exhaustive clients), unknown-field handling, defaults, error codes, and ordering. Replay a previously valid request against the new contract and decode a new response with an old client fixture, including omitted optional fields and rejections. Separate confirmed breaks from strict-client risks.

### API design (`api-design-audit`)

Evaluate sibling operations for one consumer task across resource identity, action, required fields, defaults, units, empty results, and errors. Check HTTP method safety, idempotence, status codes, and async completion; check RPC/GraphQL nullability, mutation payloads, and error placement. Walk create, read, update, and rejection on one synthetic resource to spot client branching caused by inconsistent shapes or ambiguous absence (preserve meaningful distinctions like pending vs completed).

### Serialization cost (`serialization-audit`)

Call real wire producers at small, typical, and large sizes (for example `3`, `12`, and `60` records). Warm the encoder first. Separate encoding time from data loading and formatting; report measured wire bytes including envelope fields (label compression estimates separately from actual wire bytes and HTML escaping). For async transfers, compare object size before and after copy. Before trimming any field, verify exact receiver equality (including conditional fields), decimal precision, dates, locale, nulls, and authorization. Never break public fields for negligible encoder savings.

### Configuration precedence (`configuration-audit`)

Trace one setting across build flags, checked-in defaults, deployment templates, env parsing, startup, and runtime overrides (record keys and sources only — never read, dump, or print live secret/env values). Build a precedence table for dev, test, and deployment using approved synthetic inputs. Test missing, empty, malformed, zero, explicit `false`, and string `"false"` truthiness traps. Record when each reader caches the value (rebuild vs restart vs reload). Mark inaccessible deployment overrides `unverified`.

### Feature flags (`feature-flag-audit`)

Classify each flag as release flag, experiment, entitlement, or kill switch. Trace a single subject across request, queued job, and follow-up read under `on`, `off`, provider-unavailable, and mid-flight value change. Inspect interacting flags for invalid combinations. Verify disabling after new data was written still produces coherent behavior. Before recommending removal, verify every environment, active client version, queued payload, and rollback window (age or default value alone cannot prove retirement).

## 5. Domain Language (Read-Only Review)

### Ubiquitous language (`domain-language-audit`)

During code review or `/interrogate`, run strictly **read-only** — do not create or modify `docs/glossary.md`. Check four sources: declarations (tables, models, enums), locale catalogs (values, not only opaque keys), docs/help text, and surfaces returning code names (plus emails, AI/tool text, label maps, analytics properties).

Run five high-signal comparisons:
1. Same field name across transports (web, API, tools, exports): same figure?
2. Translations of one message: same concept in every locale?
3. Screen labels quoted in docs/help: matching label and figure in code?
4. Same stored column across transports: under which name is each returned?
5. Two classifiers over the same data: can one user see both?

Classify findings with two call sites `[A, B]` each: **Synonyms** (two names, one meaning in one context), **Homonym** (one name, different sets/units/lifecycles in one context), **Code-only word**, **Hidden concept**, **False friend** (code name misleads vs UI label), **Broken promise** (user copy contradicts code scope/limit/period/state), or **Vague technical name** (`data`, `info`, `item`, `manager`, `process`). Note legitimate cross-context differences as boundaries, flag contradictions against `agreed` glossary entries without rewriting them, and protect public API fields, stored enums, analytics events, and job names from style-only renames.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
