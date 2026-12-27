# Bug Fix Playbook

**Every shipped line must trace to runtime evidence.** Belt-and-suspenders code that "might help" is an unverified hypothesis and never ships; revert refuted hypotheses immediately.

1. **Reproduce on the matching surface first:**
   - Read full stack traces, stderr, and recent `git diff`/`git log` delta.
   - Lock a deterministic repro on the real surface (CLI binary, running service, or UI via `verify-<app>` / `/browser` / `niri-computer-use`). Ask the user to reproduce only after driving the surface as far as possible, naming the concrete blocker.
   - **Suite pollution ("passes alone, fails together"):** Bisect leaked files, DB state, or env pollution with `~/.gemini/config/skills/pstack/scripts/find-polluter.sh <polluted_path> '<test_glob>' [runner_cmd...]`.
2. **Binary-search the cause & probe boundaries in one pass:**
   - Form candidate falsifiable hypotheses seeded by subsystem reads and `~/.agents/skills/how-why-teach/SKILL.md` (`why` git blame/history).
   - **Single-pass multi-boundary probing:** When failure crosses layers (`UI → API → service → DB`, `hook → CLI → subprocess`), instrument inputs/status at **each boundary in one diagnostic run** (tagged `[DEBUG-PROBE]` for clean removal) instead of guessing one layer per turn.
   - **Backward call-chain tracing:** Never paper over deep crash sites (`if (!val) return`); trace callers upward to fix where invalid state originated (`principle-fix-root-causes`).
   - **Async/flaky tests:** Wait on observable state transitions (`waitFor`), never arbitrary `sleep` bumps.
3. **2-Strike Circuit Breaker (`principle-attack-the-premise`):**
   - If **2 consecutive fix attempts** fail the same check, **stop patching and revert both**.
   - Write down the single premise both fixes assumed, run one direct observation that tests whether that premise is false, and pivot or re-architect before any third attempt.
4. **Shape & implement the smallest root-cause fix:**
   - Attach matching `[lens:domain]` skills. If the fix reshapes a module or function boundary, run `~/.agents/skills/architect/SKILL.md` first.
   - When a cheap behavioral test exists, follow `~/.agents/skills/tdd/SKILL.md` (failing test red before production fix). Delegate isolated multi-file slices to `poteto-agent` (`Model: "pro"`).
   - Strip all `[DEBUG-PROBE]` instrumentation before finishing.
5. **Verify Red → Green on the original surface:**
   - Confirm the original live repro and regression suite pass (`Observed`). Unit mocks never prove UI/CLI bug absence.
   - On `3+` touched code files or high-risk surfaces, run `~/.agents/skills/review/SKILL.md` (or `/interrogate` on contested/security fixes).
6. **Report:** State what broke, root cause, minimal fix, and paste concise failing-before / passing-after output inside `Tech proof`. Run `opening-a-pr.md` when asked to open a PR.
