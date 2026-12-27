# Aspect Lens Slot Contract (`[lens:review]` & `[lens:domain]`)

`pstack`, `review`, and `/interrogate` support zero-config plug-and-play **aspect lens skills** across both user (`~/.agents/skills/`) and workspace (`<repo>/.agents/skills/`) roots.

## 1. Two Lens Categories

1. **Stack / Domain Lenses (`lens: domain`)**
   - Encode idiomatic patterns, failure modes, and runtime verification checks for a specific language, framework, storage engine, or UI layer (for example: `lens-rust`, `lens-react`, `lens-sqlite`, `typescript-best-practices`, `taste-skill`).
   - **When attached:** Loaded automatically during `feature`, `bug-fix`, `refactoring`, `perf-issue`, and `prototype` playbooks whenever touched files match the domain, and passed by path to `poteto-agent` workers.
2. **Review / Audit Lenses (`lens: review`)**
   - Encode sharp adversarial checklists for a specific defect class (for example: `lens-concurrency`, `lens-security`, `lens-migrations`, `lens-perf`, `lens-authz`).
   - **When attached:** Loaded automatically as dedicated orthogonal adversary seats in `/interrogate`, `review` Mode 1, and `playbooks/audit-and-fix.md` whenever diff risk signals match or the lens is pinned.
3. **Dual Lenses (`lens: both`)**
   - Attach during both build/design playbooks and review/interrogation passes.

## 2. How to Author a New Drop-In Lens Skill

Create `<skills-root>/<name>/SKILL.md` with concise frontmatter:

```markdown
---
name: lens-concurrency
description: "[lens:review] Hunt lock-ordering inversions, TOCTOU races, non-idempotent retries, and shared-state clobbers."
lens: review
disable-slash-command: true
---
```

- Setting `disable-slash-command: true` keeps the `/` menu clean while keeping the lens discoverable by `agy-pstack` and `<skills>`.
- Naming a folder `lens-<topic>` or `<topic>-lens` (or setting `lens: review | domain | both` in YAML frontmatter or `[lens:review]` / `[lens:domain]` in `description`) registers it automatically in `/pstack status` and the `PreInvocation` router with **zero changes to `pstack`**.
- Pin any lens explicitly for a session or globally via `/pstack lens add <name>` (clear via `/pstack lens clear`).
