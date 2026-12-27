# Visual Parity Playbook

**Pixel-verified visual equivalence against a frozen baseline.** Judged by image diff, never by eyeball alone.

1. **Freeze baseline screenshots first (blocking prerequisite):** Before editing target components, capture deterministic baseline screenshots across required viewports and states (Heavy, Clean, Edge, dark/light) using Playwright/headless Chromium or `niri-computer-use`.
2. **Anti-tamper invariants:** Never modify baseline images, loosen diff thresholds, or reshape test fixtures to hide visual drift. If a baseline screenshot itself shows a pre-existing bug, pause and ask the user rather than overwriting it.
3. **Migrate shared primitives first, then leaf components:** Isolate parallel component migrations across `.worktrees/<slug>` or `workspace="branch"` workers (`principle-separate-before-serializing-shared-state`).
4. **Verify pixel diff per unit (`principle-sequence-verifiable-units`):** Run automated pixel-diff comparison after each component; investigate and eliminate nonzero deltas before advancing.
5. **Report:** Components migrated, per-component pixel-diff scores (`Measured`), baseline artifact paths, and remaining items.
