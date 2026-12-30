---
name: recall
description: "Reconstruct recent working context (/recall), resume an in-flight branch without redoing settled trails (session-pickup), or checkpoint work safely (pause-safely) across workspace agy transcripts, .audit/*.tsv, docs/learnings/, and live git/gh."
---

# Recall, Session Pickup & Safe Pause (`/recall`)

Rebuild working context across recent threads, pick up an authoritative single-branch trail, or checkpoint in-flight work cleanly.

## 1. Mode & Scope Routing

- **Multi-thread catch-up (`/recall [topic]`):** Reconstruct active-workspace threads over the requested window (default: **last 7 days**; honor explicit ranges like `"all"` or `"30d"` without shrinking them; never scan unrelated workspaces unless asked).
- **Authoritative single-branch resume (`session-pickup.md`):** When the user names **one specific prior branch/session/handoff to continue**, run Section 3 (`~/.gemini/config/skills/pstack/playbooks/session-pickup.md`).
- **Atomic pause checkpoint (`pause-safely.md`):** When the user explicitly asks to pause, checkpoint, or shut down mid-task (never on `"continue"` or `"going to bed, keep going"`), run Section 4 (`~/.gemini/config/skills/pstack/playbooks/pause-safely.md`).
- **Personal mode mining:** When asked to mine personal working habits into a mode skill, route to `~/.agents/skills/figure-it-out/SKILL.md` (`automate-me`).

## 2. Parallel Context Sweep (4 Local Records)

Query workspace records in parallel (inline for 1–2 session lookups; delegate multi-session transcript grep to `research` `Model: "flash"` subagents so raw logs stay out of main context):

1. **Handoff Capsules, Decision Trails & Repo Docs:**
   - Check `<artifactDir>/scratch/*-resume.md`, `.audit/*.tsv` / `decisions.tsv`, repo `AGENTS.md`, and `<repo>/docs/learnings/README.md`.
2. **Antigravity Session Index & Transcripts (workspace-scoped):**
   - Query `~/.gemini/antigravity-cli/conversation_summaries.db` (read-only SQLite: match workspace URI/cwd, order by `last_modified_time` descending, exclude subagent `nesting_depth > 0` and the current `conversationId`).
   - Have `research` `flash` subagents inspect matching `brain/<cid>/.system_generated/logs/transcript_full.jsonl` files for user goals, decisions, reverts/dead ends, and branch/PR artifacts, citing `<cid>`.
3. **Live Git & Worktree State:**
   - Check `git worktree list`, `git branch --sort=-committerdate`, `git status -sb`, and `git log --since="<window>" --oneline`.
4. **Live Forge / Issue State (when `gh` remote exists):**
   - Verify referenced PRs and issues via `gh pr list --state all` / `gh issue list` so merged, reverted, or open threads reflect live truth.

### Recall Output Contract

- **Capsule (`<= 5` bullets):** Where the work stands overall.
- **Threads (1 line each, prefixed with exact live status tag):** `[merged #N]`, `[open PR #N]`, `[in flight <branch>]`, `[verified, uncommitted]`, `[reverted #N]`, or `[planned, not started]`.
- **Recurring Problems (`<= 5` bullets):** Unresolved blockers, reverted attempts, or repeated failure modes.
- **Next Move (1 concrete line):** Highest-leverage action to run next (put `<cid>`, SHA, and file links inside collapsed `Tech proof`).

## 3. Single-Branch Authoritative Resume (`session-pickup.md`)

1. Read the branch's resume capsule (`*-resume.md`), `.audit/*.tsv` / `decisions.tsv`, `git status -sb`, `git log <base>..HEAD`, and `git diff` to separate landed commits from uncommitted WIP.
2. **Trust verified trail artifacts:** Do not re-derive settled investigations or redo passing phases from scratch; identify the exact next unfinished unit, route to the matching execution playbook, and verify the final end-to-end goal on the real artifact.

## 4. Atomic Pause & Cold-Resume Capsule (`pause-safely.md`)

1. **Halt cleanly:** Finish or revert the current edit at an atomic boundary, start zero new tasks, and stop running background tasks/subagents (`manage_task` → `kill`, `manage_subagents` → `kill_all`).
2. **Zero external side effects:** Do not push or open PRs unless explicitly asked. Inside an isolated `.worktrees/<slug>` or feature branch, stage tracked files selectively and commit `wip(<scope>): checkpoint before pause` (noting in the body if tests are currently red); on the primary checkout, leave edits uncommitted per `GEMINI.md`.
3. **Write resume capsule:** Save `<artifactDir>/scratch/<slug>-resume.md` (linking any `.audit/*.tsv` trail) with goal, verified progress, active worktree/branch, exact next command, and open landmines.
