---
name: tdd
description: "Pragmatic failing-test-first workflow for bug fixes and pure behavioral logic with a cheap local test path. Skips brittle mock bloat in favor of live-surface checks when unit tests are impractical."
disable-slash-command: true
---

# Pragmatic Red-First TDD (`tdd`)

Make broken or newly specified behavior executable **before** editing production code whenever a fast, behavioral test path exists.

## Workflow

1. **Pin intended vs actual behavior** on the smallest observable input.
2. **Pick the narrowest behavioral oracle:** Extend the existing test file covering that public entrypoint (`GEMINI.md` Coding Craft). Skip creating a unit test when doing so requires heavy mock wiring, brittle private-helper stubs, or slow external infra — verify on the real running surface instead (`prefer no new test over a mock-mirroring test`).
3. **Write the failing test first:** Assert observable behavior (outputs, state transitions, typed errors), never private call order.
4. **Run and observe RED:** Confirm the new test fails **for the exact expected reason** before touching production code. Fix the test first if it passes prematurely or errors on setup.
5. **Implement the minimal production fix** without weakening pre-existing assertions (Oracle Immutability).
6. **Run and observe GREEN:** Re-run the new test plus surrounding suite, and cite both failing-before and passing-after outputs (`Observed`) inside `Tech proof`.
