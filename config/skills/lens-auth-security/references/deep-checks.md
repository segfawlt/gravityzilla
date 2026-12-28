# Auth, Scope & Sensitive Data — Deep Checks

Exhaustive search leads, inventory matrices, cross-surface replay checks, sensitive-data sink rules, and verification recipes for subsystem audits and `/interrogate` seats. Report findings by default; edit code only when authorized.

## 1. Scope & Inventory Rules

- **Pin the tenant key first:** Identify whether isolation keys on organization, account, workspace, or user before judging any query. Define the capability, read/write operations, surfaces, and principal types up front. Mark omitted or uninspected surfaces `unknown`; never infer a route, resolver, or worker from an operation name.
- **No unauthorized probing:** Use source, schemas, and isolated local fixtures. Never probe production with another user's identity, mutate shared dev databases, or copy raw credentials or customer data into reports.
- **Search leads:**
  - *Entry points:* route declarations and auth middleware; UI event handlers; GraphQL roots and nested fields; REST and personal API endpoints; CLI subcommands; AI/MCP tool registries; background job handlers; operator/support callers.
  - *Data access:* lookups by client-supplied ID (`findById`, `getById`, `where(id:)`, batch `IN (...)`), create/update payloads carrying foreign keys or destination tenant IDs.
  - *Identity carriers:* `current_user`, `currentUser`, `actor`, `subject`, `scope`, `tenant_id`, `tenantId`, `org_id`, `account_id`, `workspace_id`, `claims`, `session`.
  - *Policy owners:* policy, guard, permission, entitlement, visibility, and scope modules. Follow aliases, delegated calls, middleware chains, and registry dispatch — raw search hits are only starting points.
- **Inventory matrix (one row per reachable operation):**

| Surface / Operation | Principal & Subject | Scope Source | Permission & Entity/FK Checks | Stored / External Effects | Proof / Gap |
| --- | --- | --- | --- | --- | --- |
| `<channel:op>` | `<authN actor vs data subject>` | `<session/token/arg>` | `<gates + FK validation>` | `<rows/jobs/events/sends>` | `<test file:line or gap>` |

- **Four outcome classes:**
  - *Confirmed violation:* reachable path skips a required gate, leaks data, or mutates out-of-scope state.
  - *Missing proof:* no test asserts the guard (absent tests alone do not prove a defect).
  - *Unresolved policy:* intended access rule conflicts or is undocumented; escalate for decision.
  - *Justified exception:* documented, reachable unscoped or operator path verified safe.

## 2. Authorization Decision Checks

- **Five independent gates:** Trace authentication, tenant access, operation permission, paid entitlement, and record visibility separately. Passing one proves none of the others.
- **Collection vs. single-entity access:** Compare list/create scope with single-entity fetch. Apply the repo's scoping rule: do not blindly reject an owned entity solely because its tenant differs from the currently selected one. Validate destination tenants and attached foreign keys on writes.
- **Batch `[A, B]` mutations:** Trace every ID (allowed `A`, forbidden `B`) and inspect stored state when `B` fails. Enforce the documented atomic or partial-result contract; never invent a new batch policy during review.
- **GraphQL & nested resolution:** Check middleware, nested resolvers, tenant IDs inside input objects, multi-root operations, and justified exceptions. Read guard exclusion lists before assuming roots without an explicit tenant argument are protected.
- **UI state & tenant switches:** Inspect scope retained by a page after switching tenants and passed to child components. Trace direct event invocation even when buttons are hidden or views are read-only.
- **Principal vs. subject:** Preserve authenticated principal distinct from data subject for impersonation, support, and delegated access. Trace shared membership, consent, admin permissions, and delegated writes through actual policy rules; never substitute an owner-only check.
- **AI/MCP & transport gates:** AI/MCP tools can share domain code while keeping separate transport permission gates. Check capability/token scopes independently of entity access, and trace direct tool invocation beyond listing or confirmation UI.
- **Delayed work:** For queued jobs, separate durable authorization decisions from checks that must rerun after revocation, tenant change, or deletion; a job carrying an ID proves neither.
- **Temporary unscoped lookups:** An unscoped lookup is not a leak when authorization finishes before any response or side effect. Keep legacy exceptions only when reachable.

## 3. Cross-Surface Policy Parity

- **Search every spelling:** Grep snake_case, camelCase, kebab-case, and public names (`delete_invoice`, `deleteInvoice`, `delete-invoice`) across source and tests plus identity and scope carriers.
- **Channels to compare:** Web UI events, GraphQL roots/nested fields, REST/personal API, CLI, chat commands, AI/MCP tools, and delayed workers. Mark unavailable channels explicitly instead of skipping them silently.
- **Parity matrix (identical actor, target, membership, amount, and date; cover read/preview and write/replay):**

| Channel | Actor | Scope Source | Policy Owner | Native Result | Translated Error | Durable Effects |
| --- | --- | --- | --- | --- | --- | --- |
| `<ui/api/cli/mcp/job>` | `<role/state>` | `<source>` | `<module/fn>` | `<return/row>` | `<error/code>` | `<writes/events>` |

- **Scenario matrix:**

| Scenario | Required Negative Outcome |
| --- | --- |
| Owner vs. invited member vs. revoked member vs. stranger | Only permitted roles succeed; denied calls leave state unchanged |
| Selected tenant vs. other accessible tenant | Follow repo scoping rule; never leak sibling-tenant fields |
| User-created vs. externally synced record | Enforce sync-origin restrictions consistently across channels |
| Omitted inputs, explicit `null`, heterogeneous `[A, B]` ownership | Reject or scope per contract with zero protected detail leaked |

- **Confirmation & explanation replay:** Issue a confirmation or preview in tenant `A`, switch the same user's selection to `B`, and replay using distinct amounts and IDs (matching values mask bugs). Recheck access after revocation.
- **Deliberate channel restrictions:** Preserve intentional consent, idempotency, or restricted-grant rules. When product intent conflicts across channels, log a decision needed; never widen permissions merely for consistency.
- **Divergence & consolidation:** Report the first point of divergence, callers, policy owner, and tests (`file:line`). When proposing to merge diverged copies, first classify each changed function's caller test protection (`Protected`, `Partial`, `Unprotected`, `Unknown`) and separate active defects from same-behavior refactors; fix defects test-first before or after protected consolidation.

## 4. Sensitive Data & Leak Paths

Identify sensitive fields (credentials, API keys, tokens, session IDs, contact PII, financial identifiers) plus repo redaction config, log formatters, and serialization allowlists before scanning.

- **End-to-end field trace:** Follow each field from parsing through validation, nested containers, exceptions, telemetry/analytics, logs, API/UI serializers, and persistence. Record each intended recipient and the minimum fields needed.
- **Synthetic markers only:** Use synthetic marker values and local sinks during verification; keep raw sensitive values out of reports, diffs, and screenshots.
- **Sink-by-sink bypass audit:**

| Sink | Common Bypass Trap | Minimal Fix |
| --- | --- | --- |
| Debug / inspect formatter | Default dump includes nested structs or newly added fields | Switch input records to an explicit debug allowlist |
| Explicit map / JSON serialization | Manual map or encoder bypasses debug redaction | Allowlist serialized response keys; omit secrets |
| Structured log metadata | Metadata keys bypass message-level scrubbing | Scrub/allowlist metadata keys at logger boundary |
| Exception / error reporting | Stack frames or invalid-input payloads carry raw values | Redact context before emission; keep benign diagnostic fields |
| Analytics / telemetry | Request params or entity snapshots attached wholesale | Send opaque IDs and enum tags only |
| Persistence / audit records | Raw tokens or PII stored in plaintext columns or JSON blobs | Redact or encrypt at persistence layer; check retention |
| Async jobs / outbox / webhooks | Raw credentials or full args persisted for retries or DLQs | Pass minimum opaque IDs; load secrets inside executor |

- **Preserve diagnostics:** Avoid globally muting logs or hiding unrelated errors. Keep non-sensitive correlation IDs, status codes, and field names readable.

## 5. Verification Recipes & Proof Traps

- **Allowed + two-actor denied pair:** Map every claim to an allowed companion and a denied actor at the exact same operation. Where reachable, include:
  - owned but unselected tenant;
  - accessible shared tenant;
  - allowed-and-forbidden `[A, B]` foreign-key or batch call;
  - read-only principal;
  - revoked access after prior grant or confirmation.
  Assert the denied call hits the intended guard and produces zero unauthorized data or side effects.
- **Static guard traps:** Read exclusion lists of architecture or schema authorization guard tests before relying on them. A registration guard does not prove result-level authorization.
- **Exact sink assertion with positive control:** Assert decoded output or captured log/telemetry metadata at the exact sink shows synthetic sensitive markers absent, AND pair it with a positive control proving the sink ran and emitted readable non-sensitive diagnostic fields. Name any checks left to CI.
- **Route lifecycle gaps cleanly:** Findings about what survives deletion or reset belong to `lens-concurrency-consistency` (data lifecycle), not an expanded access review.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
