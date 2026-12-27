# pstack Engineering Principles (All 24 Canonical Rules + Verification Oracles)

Read the full entry for every principle that applies to your current decision, and record principles that materially changed a choice in your `Playbook + Rulings:` receipt inside `Tech proof`.

## `principle-attack-the-premise`

When two or more fixes sharing one premise fail the same check, suspect the premise rather than patching again:
- Write down the single sentence every failed fix assumed.
- Test that premise directly with one observation that would come out differently if the premise were false. Check how failures are distributed, not only how large they are.
- If evidence contradicts the premise, revert the failed edits and look for what the failures share that the premise did not predict. Remove the condition rather than adding cleanup code after it.

## `principle-boundary-discipline`

Validate, narrow types, and handle raw errors strictly where data crosses a system boundary (CLI args, config files, RPC/HTTP payloads, SQLite rows, environment variables). Inside the boundary, trust internal domain types: avoid redundant re-validation, defensive `if (!x)` guards that hide upstream bugs, or framework transport types leaking into core logic. Keep core logic pure and boundary shells thin.

## `principle-build-the-lever`

When work is non-trivial, build a deterministic script, codemod, generator, or rerunnable verification harness instead of doing repetitive steps by hand:
- Do one unit manually to learn the edge cases, then script the lever and prove idempotency by rerunning it.
- Deterministic scripts beat LLM fan-out for mechanical transforms. Commit the script when future runs or reviewers benefit from rerunning it.

## `principle-encode-lessons-in-structure`

When an instruction has to be written twice, encode it mechanically as an architecture constraint, type signature, custom lint whose error names the fix, or regression test (see `~/.agents/skills/correct/SKILL.md`), and delete the duplicate prose rule. Keep prose only for irreducible judgment calls, paired with one concrete failure example.

## `principle-exhaust-the-design-space`

For novel interactions, UI layouts, or architectural seams with open tradeoffs, explore 2–3 contrasting variants cheaply (scratch prototypes behind a switcher, or `/arena` candidates) before committing production code.

## `principle-experience-first`

When implementation convenience conflicts with user or maintainer experience, choose experience. Justify every option and surface element; prototype interactions cheaply before locking production structure; keep APIs pleasant for the next engineer who imports or maintains them.

## `principle-explain-the-number`

Before trusting, reporting, or acting on any measured number (latency, throughput, token count, benchmark speedup, or eval score):
- State the decision threshold and noise floor up front.
- Answer **"why not double?"** from profiler or counter evidence — name the actual resource or code-path limiter.
- Rule out measurement artifacts (errors, cached/skipped work, untuned baseline, lazy unevaluated work, warm-up bias) using `~/.agents/skills/benchmark-checklist/SKILL.md`.
- Always report run count, median/spread, and limiter alongside the number.

## `principle-fix-root-causes`

Fix the first place the system made a wrong state transition rather than papering over the crash or symptom downstream:
- Reproduce first and trace upward until you find the origin of the invalid state.
- Distinguish legitimate edge states (handle where encountered) from impossible states (fix the producer; guards, retries, clamped values, and swallowed errors hide bugs).
- Search siblings for the same fault pattern and fix the class, not just one call site.

## `principle-foundational-thinking`

Name core data structures, ownership, and state transitions before writing procedural logic. Sequence dead-code subtraction and verification scaffolding ahead of feature logic. Ask what happens when two actors touch shared state concurrently; if the answer is not "nothing", isolate first.

## `principle-guard-the-context-window`

Context overflow degrades reasoning quality. Keep raw transcripts, large logs, wide file searches, and multi-variant experiments inside scoped subagents (`research` or `poteto-agent`) and return compact cited findings to the main thread.

## `principle-laziness-protocol`

Consolidate each decision into one source of truth and ship the smallest diff that cleanly solves the problem. Bias toward deletion over speculative abstractions, pass-through layers, or unused configuration knobs.

## `principle-make-operations-idempotent`

Design commands, installers, migrations, and loops to converge to the same valid state regardless of how many times they run or where a prior run crashed. Derive actions from observed current state rather than assumed prior state, write via atomic temp-file + rename, and make stale locks or partial artifacts self-healing.

## `principle-migrate-callers-then-delete-legacy-apis`

When reshaping an internal API with no external compatibility promise, migrate all callers and delete the legacy API/shim in the same wave, updating tests to assert the new public contract.

## `principle-minimize-reader-load`

Reader load grows along two axes: indirection layers between question and answer, and mutable/hidden state held in working memory. Inline single-caller pass-through wrappers, prefer pure return values over mutation, narrow variable scope, and state invariants once at boundaries.

## `principle-model-the-domain`

Replace scattered booleans and multi-file `if/else` chains with explicit domain structures: discriminated unions / state machines, lookup tables / registries, reducers, and branded types that make illegal states unrepresentable. Keep boring flat code when logic is local and clear.

## `principle-never-block-on-the-human`

Make reversible engineering choices autonomously, verify them on the real artifact, and explain the call concisely so the human can course-correct if needed. Pause only for irreversible external actions (force-push, deploy, data deletion, external messages) or genuine product/cost forks (`GEMINI.md` Autonomy & Scope/Cost Gate).

## `principle-outcome-oriented-execution`

On planned multi-step refactors and migrations, converge directly on the clean target architecture rather than carrying awkward transitional compatibility layers, proving full static and runtime correctness at explicit phase boundaries.

## `principle-prove-it-works`

Verify every change against the real running artifact (CLI binary, server endpoint, TUI/browser flow, persisted DB/file read-back). Green builds, mocked unit tests, file mtimes, and subagent self-reports are not proof. When a check passes suspiciously easily, audit the check first.

## `principle-redesign-from-first-principles`

When adding a requirement to existing code, ask what the module would look like if that requirement had been foundational from day one. Reshape cleanly rather than bolting on special-case flags, and propagate the updated model across types, callers, and docs.

## `principle-separate-before-serializing-shared-state`

Before adding locks or mutexes across concurrent workers, eliminate shared write targets: give each worker/actor its own branch worktree, state file, or key, and merge at a single reader boundary. Serialize structurally (flock, atomic CAS, single writer) only when a single shared target is an intrinsic domain invariant.

## `principle-sequence-verifiable-units`

Break sweeps, migrations, and features into small self-proving brackets: known-good state → one focused change → runnable check → next unit. Order history so proof precedes or accompanies behavior (failing regression test before fix; dead-code removal before reshape; baseline capture before optimization).

## `principle-subtract-before-you-add`

Remove dead code, unused shims, redundant validators, and obsolete prose before building new capability on top. Leave touched modules smaller or clearer behind the same or narrower interface.

## `principle-test-behavior-not-implementation`

Assert observable behavior through public interfaces (outputs, persisted state, externally visible effects, typed errors). Every test must **fail when observable behavior breaks** and **keep passing when private internals refactor**. Delete or rewrite mock-mirroring tests.

## `principle-type-system-discipline`

Make the compiler reject invalid states, swapped primitive IDs (use branded types), and unhandled union variants (exhaustive `never` / `match` checks). Parse external inputs at boundaries and derive types from authoritative schemas rather than duplicating interfaces.

---

## Autonomous-SE Verification Oracles

- **Oracle Immutability:** Never weaken, delete, or skip pre-existing tests or assertions inside an implementation change just to turn a gate green. Isolate and justify intentional contract test updates explicitly.
- **Pragmatic TDD & Differential Oracles:** Use red-first TDD (`~/.agents/skills/tdd/SKILL.md`) where a fast behavioral test exists; use differential/golden-master equivalence (`old(x) == new(x)`) for refactors; verify UI/CLI/glue on the live surface rather than mocking internals.
- **Property & Fuzz Testing:** For parsers, codecs, state machines, and shell/path guards, run randomized property/fuzz inputs beyond the 3 happy-path examples.
- **Hermetic Determinism:** Inject clocks, isolated temp dirs, and ephemeral ports in tests; never rely on fixed `sleep` timers or shared mutable host paths.
