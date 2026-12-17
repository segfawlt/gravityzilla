---
name: blueprint
description: Design-before-building spec and wave-plan workflow for Gear 2 features, behavior changes, cross-module refactors, or ambiguous multi-part work (code or non-code). Produces an audited docs/plans/<date>-<topic>/spec.md and disjoint-file wave plan.md for Thin-Controller subagent execution.
---

# Blueprint (`spec.md` -> Wave `plan.md`)

Design before building on **Gear 2** work (`4+` files across `2+` modules, `3+` parallel slices, `>= ~10 min` builds, or open design choices) or when invoked explicitly via `blueprint`. Skip on **Gear 1** (`<= 3` known files, single module, settled fix) and skip inside `/teamwork` (which runs its own `prompt_draft.md` interview).

## Every Reply Rules

- Never call interactive question tools when plain-text decisions work. Emit `GEMINI.md` `Decision <n> — <topic>` tables (`| **#** | **option** | **tradeoff** |`) with lettered options (`**A**`, `**B**`), `**Recommend: <letter>**`, `**Why:**`, and `**Gives up:**` so Pi's `ballot` picker renders instant `1..9` hotkeys.
- Keep visible prose concise (`caveman lite`), never echo the user's prompt back, and put raw `file:line` links or command outputs inside `<details><summary>Tech proof</summary>` unless asked.
- Back every recommendation with verified codebase evidence (`file:line` or probe output in `Tech proof`) or the user's explicit constraint; label unchecked assumptions `*unverified*`.

## Workflow

```text
recon (atlas) -> reply 1 (TL;DR, Found/Risks, 1 why-question OR 1-2 Decisions)
-> spec.md -> cold builder-check + full spec re-read -> user approval ("go")
-> wave plan.md (disjoint files + Interfaces + Rulings ledger) -> Thin-Controller execution
```

1. **Opt-Out Shortcut:** When the user's prompt already settles the design or says to skip questions, ask zero questions and write `spec.md` directly. Still pause at the `spec.md` / `plan.md` go-ahead gate before mutating code.
2. **Context-Shield Recon (Before Reply 1):** Read only what exists, once each:
   - Repo instructions and design homes: `AGENTS.md`, `DESIGN.md`, `CONTRIBUTING*`, `README.md` dev section, `docs/learnings/README.md`, and prior specs/ADRs (`docs/adr/`, `rfcs/`, `specs/`).
   - Delegate multi-file symbol/caller/import tracing to `atlas` (`invoke_subagent` with `TypeName: "atlas"`, `Model: "flash"`) so main-chat context stays clean.
   - Never create `docs/plans/` files during initial Q&A before design forks settle.
3. **Non-Code Projects:** When no repository applies, skip code recon, ask where notes live, and size by effort/sittings instead of file count (see `reference.md`).
4. **Surface ROI & Blast-Radius Risks Early:** If an asked part costs disproportionate complexity or touches shared contracts/schemas/auth (run `blast-radius` check when cross-cutting), include a risk row in the Found table naming the cheaper or safer path.
5. **Reply 1 (`Why` Unknown):** Emit `**TL;DR**`, a compact Found/Risks table (`<= 5` rows), and **one** plain open question asking *why* or what outcome matters, stating how the answer changes the design (no lettered table yet).
6. **Reply 1 (`Why` Known):** Emit `**TL;DR**`, the Found/Risks table (`<= 5` rows citing only facts used by Decisions or risks), and `1–2` highest-leverage `Decision <n> — <topic>` tables. Put reversible defaults and Gear/Size (`Gear 2 — <N slices / ~Xm>`) on one `**Clear calls:**` line. With `2+` decisions, add `**Picks:** 1B, 2A` directly above `**Next:**`.
7. **Follow-Up Replies:** Answer any user question first, then ask at most 1 open question or `1–2` remaining Decisions. Once no design-changing fork remains, write `spec.md`.
8. **Show Visuals Before Asking:** For UI, TUI, or layout choices, render an inline ASCII/text sketch or prototype in `<artifactDir>/scratch/` (`ui-demo-prototype`) and inspect it first (via `taster` if live) before asking the user to pick.
9. **Write `spec.md`:** Save `docs/plans/<YYYY-MM-DD>-<topic>/spec.md` (unless the user named another path; Watchdog auto-adds untracked `docs/plans/` to `.git/info/exclude`). Use full reader-first sentences (no caveman shorthand in persisted docs) following the Spec Layout below.
10. **Cold `builder-check` + Full Spec Re-Read (Mandatory):**
    - Dispatch one fresh subagent (`TypeName: "research"`, `Model: "pro"` under Orchestrator or `Model: "inherit"` under Direct `Neon`) with `builder-check-prompt.md` pointed at `spec.md`.
    - Resolve questions already answered by chat or `Left to the builder` directly in `spec.md`.
    - **Re-read the entire `spec.md` top-to-bottom once** after editing — partial edits frequently leave contradictory lines. Fix any internal contradiction immediately.
    - Present `spec.md`'s path, `**Impl model:**`, any remaining user-level `builder-check` Decisions, and `**Next:** say "go" and I'll generate the wave plan and start building.` (or pause on `plan.md` first if requested).
11. **Immutable Spec -> Wave-Structured `plan.md`:**
    - Once approved, treat `spec.md` as **immutable** (any later scope change requires explicit user sign-off).
    - Materialize `docs/plans/<YYYY-MM-DD>-<topic>/plan.md` (inline if `<= 5` tasks, or via a fresh `Model: "pro"` plan-writer subagent for larger multi-wave plans) structured into **Execution Waves** (`Wave 1`, `Wave 2`, ...):
      - Each task specifies: `Goal`, exact `Files:` (create/modify/test), `Interfaces: Consumes / Produces`, bite-sized TDD + implementation steps, `Review Focus` boundaries, and exact `Verify:` command + expected pass signal.
      - Tasks inside the **same wave** must own **strictly disjoint `Files:`** so parallel subagents or `/swarm` workers never collide; tasks touching shared files go in sequential waves.
      - Append an initially empty `## Rulings & Deferred` section at the bottom of `plan.md` for Thin-Controller SDD bookkeeping.
    - If main-chat context already exceeds `~150k` tokens when `plan.md` lands, recommend starting execution in a fresh session pointing at `docs/plans/<YYYY-MM-DD>-<topic>/plan.md`.

## Spec Layout (`docs/plans/<YYYY-MM-DD>-<topic>/spec.md`)

| Section | Content |
| --- | --- |
| **TL;DR** | What gets built and why (`<= 35` words) |
| **Why** | Problem statement, root cause, or trigger with concrete sources |
| **Goals, Non-Goals & Anti-Goals** | Explicit in-scope outcomes, out-of-scope items, and behaviors to actively avoid |
| **Constraints & Assumptions** | Separate **Hard constraints** (verified `file:line` / user-mandated) from **Inherited assumptions** |
| **Approaches** | Options considered, winning pick, and who picked it (user vs default) |
| **Design** | Decided architecture, data flow, `Interfaces: Consumes / Produces`, and feedback loops touched |
| **Left to the Builder** | Local implementation choices intentionally delegated to task workers |
| **Verify** | Exact end-to-end commands, test suites, or live `taster` checks proving completion |
