---
name: recall
description: "Reconstruct recent working context (/recall) across agent-memory, workspace agy transcripts, docs/learnings/, and live git/gh state into status-tagged threads and one concrete next move."
---

# Recall (`/recall`)

Rebuild recent working context before starting or resuming work and hand back a status-tagged capsule of where threads stand today.

## 1. Scope & Route First

- If the user named **one specific prior session/branch to continue immediately**, route to `~/.gemini/config/skills/pstack/playbooks/session-pickup.md`. If they asked to turn personal habits into a mode skill, route to `~/.agents/skills/figure-it-out/SKILL.md` (`automate-me`).
- Lock the search window (default: **last 7 days**; honor explicit ranges like `"all"` or `"30d"` without silently shrinking them), target topic (if named), and **active workspace only** (never scan transcripts from unrelated workspaces unless explicitly asked).

## 2. Parallel Context Sweep (4 Local Records)

Query all available workspace records in parallel (inline for narrow 1–2 session lookups; delegate transcript slices to `research` `Model: "flash"` subagents for broad multi-session sweeps so raw transcripts stay out of main context):

1. **Shared Repository Memory (`memory` plugin — query first):**
   - Run `~/.local/bin/agent-memory status` and `~/.local/bin/agent-memory search "<topic>"` (or inspect `~/.agents/memories/<workspace-slug>/MEMORY.md`) so curated cross-session notes surface immediately with zero duplicate mining.
2. **Antigravity Session Index & Transcripts (workspace-scoped):**
   - Query `~/.gemini/antigravity-cli/conversation_summaries.db` (read-only SQLite: match workspace URI/cwd, order by `last_modified_time` descending, exclude subagent `nesting_depth > 0` and the current `conversationId`).
   - Have `research` `flash` subagents grep matching `brain/<cid>/.system_generated/logs/transcript_full.jsonl` files for user goals, decisions, struggles/reverts, and branch/PR artifacts, citing `<cid>`.
3. **Repo Learnings & Git/Worktree State:**
   - Search `<repo>/docs/learnings/README.md` (when present) for matching bug/architecture postmortems.
   - Check `git worktree list`, `git branch --sort=-committerdate`, `git status -sb`, and `git log --since="<window>" --oneline`.
4. **Live Forge / Issue State (when `gh` remote exists or topic names a feature/bug):**
   - Verify referenced PRs, branches, and issues against `gh pr list --state all` / `gh issue list` so merged, reverted, or still-open threads reflect live truth rather than stale chat claims.

## 3. Output Contract

- **Capsule (`<= 5` bullets):** Where the work stands overall.
- **Threads (1 line each, prefixed with exact live status tag):**
  `[merged #N]`, `[open PR #N]`, `[in flight <branch>]`, `[verified, uncommitted]`, `[reverted #N]`, or `[planned, not started]`.
- **Recurring Problems (`<= 5` bullets):** Unresolved blockers, reverted attempts, or repeated failure modes so the next attempt starts ahead of prior dead ends.
- **Next Move (1 concrete line):** The single highest-leverage action to run next (put `<cid>`, SHA, and file links inside collapsed `Tech proof`).
