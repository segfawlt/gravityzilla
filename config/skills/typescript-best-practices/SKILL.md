---
name: typescript-best-practices
description: "[lens:domain] Strict TypeScript modeling and boundary rules: discriminated unions, branded IDs, unknown over any, schema-derived boundary parsing, exhaustive never checks, and zero unsafe casts. Auto-load when writing or reviewing .ts/.tsx/.mts files."
lens: domain
disable-slash-command: true
---

# TypeScript Best Practices (`[lens:domain]`)

Ground every `.ts` / `.tsx` / `.mts` change in `principle-type-system-discipline` and `principle-boundary-discipline`. Open `references/patterns.md` for concrete code shapes.

| Rule | Standard |
| --- | --- |
| **Discriminated unions** | Model state machines and variants with a single literal discriminant (`kind` / `type`); never use optional-field boolean bags. |
| **Exhaustiveness** | End `switch` / variant dispatch with `const _exhaustive: never = x;` so adding a union arm fails compilation immediately. |
| **Branded primitives** | Brand easily swapped primitive IDs (`string & { readonly __brand: "SessionId" }`) validated once via a verifying type guard at the boundary, never via `as`. |
| **Constructive modeling** | Represent invariants structurally (`[T, ...T[]]` for non-empty when partiality forces `!`; `{ startMs, durationMs }` instead of `start <= end` comments). Keep plain `T[]` when operations are already total. |
| **`unknown` over `any`** | Treat `JSON.parse`, RPC/IPC payloads, CLI args, env vars, and SQLite rows as `unknown` until parsed at the boundary. |
| **Schemas over hand-rolled guards** | Reuse the repo's existing schema library (`zod`, TypeBox, Valibot) and derive types (`z.infer`) from one source of truth rather than maintaining parallel interfaces. Do not add a new schema dependency for one check. |
| **No unverified `as` casts** | Prefer discriminant narrowing > `in` > `typeof`/`instanceof` > verifying `isX` guard > `satisfies` (to check literals without widening). |
| **Options objects** | Use named options objects for `3+` or boolean/same-typed parameters (except tight hot-path inner loops). |
| **`import type` & ESM hygiene** | Use `import type` for type-only imports and honor repo file-extension conventions (`.ts` / `.mjs` / `.js`). |
| **Behavioral tests & telemetry** | Test public behavior with real primitives instead of mock-mirroring stubs; use structured loggers rather than stray `console.log` in shipped modules. |
