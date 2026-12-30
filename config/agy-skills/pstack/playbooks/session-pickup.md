# Session Pickup Playbook

**Resume prior work from its authoritative trail without redoing completed steps.**

1. **Locate & reduce the prior trail (`principle-guard-the-context-window`):**
   - Check explicit handoff/resume capsules (`<artifactDir>/scratch/*-resume.md`), `.audit/*.tsv` / `decisions.tsv`, repo `AGENTS.md` + `docs/learnings/README.md`, or workspace-scoped `agy` transcripts (`conversation_summaries.db` + `brain/<cid>/.system_generated/logs/transcript_full.jsonl` — never scan across unrelated workspaces; delegate long transcript reads to a `research` `flash` subagent; unified with `~/.agents/skills/recall/SKILL.md`).
2. **Reconstruct live git & worktree state:** Inspect `git status -sb`, `git worktree list`, `git log <base>..HEAD`, and `git diff` to separate landed commits from uncommitted WIP.
3. **Diff done vs remaining:** Trust verified artifacts in the trail rather than re-deriving settled investigations from scratch; identify the exact next unfinished unit.
4. **Route & verify final goal:** Hand remaining execution to the matching playbook (`feature.md`, `bug-fix.md`, `refactoring.md`, etc.) and verify the final end-to-end outcome on the real artifact (`principle-prove-it-works`).
