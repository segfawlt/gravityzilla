---
name: lens-auth-security
description: "[lens:review] Audit principal and tenant authorization scope, IDOR and batch-mutation ownership checks, cross-surface permission parity across UI/API/CLI/workers, and secret or PII leaks."
lens: review
disable-slash-command: true
---

# Auth, Scope & Sensitive Data Review Lens

Verify who may read or mutate each resource across every reachable surface and confirm secrets, tokens, and PII never leak into logs, errors, responses, or async payloads.

## When to Attach

- Routes, GraphQL roots/nested fields, REST/API endpoints, CLI commands, UI event handlers, AI/MCP tools, or background jobs enforcing identity or permissions.
- Queries or mutations accepting client-supplied IDs, tenant keys, foreign keys, destination tenants, or batch ID arrays.
- Impersonation, delegated/support access, shared memberships, tenant switchers, confirmation/replay flows, or token/entitlement checks.
- Code handling credentials, API tokens, contact PII, financial identifiers, debug formatting, serializers, log metadata, telemetry, or exception reporting.

## Candidate-Ledger Protocol

Log every suspected hazard in a numbered **Candidate Ledger** before concluding:

| # | Operation / Surface | Principal -> Resource / Sink | Status | Proof (`file:line`) |
| --- | --- | --- | --- | --- |

- **Principal-to-resource trace required:** Trace from authentication through middleware, policy owner, query predicate, and durable effect. Evaluate five separate gates in order:
  1. Authentication (verified caller identity).
  2. Tenant access (caller membership in the governing org, account, or workspace).
  3. Operation permission (role, token scope, or delegated write grant).
  4. Paid entitlement (plan or feature gate where applicable).
  5. Record visibility (hidden, soft-deleted, shared, or owner-restricted rows).
  Passing one gate proves none of the others.
- **Two-item trace required:** For batch mutations, foreign-key attachments, or multi-root queries, trace an allowed-and-forbidden `[A, B]` input end-to-end. For confirmation or replay flows, issue in tenant `A`, switch selection to `B`, and replay with distinct IDs and amounts.
- **Strict falsification:** Mark a candidate `FALSIFIED` only with exact `file:line` proof covering the reached guard and asserting zero leaked data or side effect. A policy or scope helper existing elsewhere never falsifies a caller that skips it.
- **Honest tags & outcome classes:** Tag surviving findings `Observed` (executed negative or sink test) or `Inferred` (exact `file:line` caller trace). Classify each item as *confirmed violation*, *missing proof* (absent test alone is not a bug), *unresolved policy*, or *justified exception*. Never widen permissions solely to match another channel.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Missing or partial authz gate | AuthN runs, while tenant scope, role permission, entitlement, or visibility check is skipped | Enforce all applicable gates in the owning policy/service before data return or mutation |
| IDOR / client-supplied ID or FK | Single-entity lookup, destination tenant, or attached FK lacks ownership or membership validation | Scope read/write and verify every referenced entity and destination tenant under policy |
| Batch partial-auth leak | Batch `[A, B]` skips per-ID check or mutates `A` despite documented atomic rejection contract | Validate every ID against caller scope; enforce exact documented atomic or partial contract |
| Stale or conflated identity | Tenant switch keeps stale scope; hidden button leaves handler callable; impersonation collapsed to owner-only; job skips revocation recheck | Pass active authoritative scope; authorize server-side handlers; track principal vs. subject separately; recheck revocable grants in workers |
| Confirmation / replay drift | Preview or confirmation issued in tenant `A` replays after switch to `B` or after revocation | Bind confirmation to tenant, target ID, amount, and caller; recheck live access on execution |
| Cross-surface policy drift | UI, REST, GraphQL, CLI, chat, MCP, or worker diverge on scope, confirmation, error detail, or durable effect | Route operations through one policy owner; preserve deliberate channel restrictions |
| Unchecked MCP / nested resolver | Tool listing or confirmation hides action, yet direct call skips scope; nested field or input-object tenant ID bypasses root guard | Check capability/token scopes and entity scope on every direct entrypoint and nested resolver |
| Sensitive data leak in output | Raw record dumped; explicit map/JSON/log metadata bypasses debug redaction; exception exposes PII or tokens | Allowlist debug/serialization output; redact sensitive fields at persistence and log boundaries |
| Async / persisted secret retention | Raw credentials, tokens, or arguments copied into job payloads, outbox rows, telemetry, or analytics | Pass minimum opaque IDs only; fetch secrets inside the authorized executor; verify sink metadata |

## Deep Checks

For exhaustive search leads, authorization and cross-surface parity matrices, sensitive-data sink checks, and verification recipes during subsystem audits or `/interrogate` seats, read [references/deep-checks.md](references/deep-checks.md).
