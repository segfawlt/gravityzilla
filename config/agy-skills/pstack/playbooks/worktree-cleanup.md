# Worktree & Disk Cleanup Playbook

**Reclaim disk space across stale Git worktrees and build caches with active-chat cross-checks and zero silent data loss.**

1. **Audit deterministically first (`principle-build-the-lever`):**
   - Record `df -h .` before touching anything.
   - Run `git wt-sync` (`~/.local/bin/git-wt-sync` or `~/.agents/skills/ship/scripts/git-wt-sync`, unified with `/ship --cleanup` in `~/.agents/skills/ship/SKILL.md`) plus `git worktree list` (never hand-guess worktree paths) to classify every worktree by merge/patch-equivalence state, dirty tracked edits (`wip`), untracked scratch files, and size (`du -sh`).
2. **Cross-check active & recent sessions (`principle-prove-it-works`):**
   - Query recent workspace sessions in `conversation_summaries.db` (and active subagent branches via `research` `flash` subagents if uncertain) so worktrees actively used by another live chat or background arena/interrogate worker are **held back**, even if clean.
3. **Pause on irreversible loss:**
   - Clean, merged/patch-equivalent, inactive secondary worktrees can be pruned safely (`git worktree remove <path>` + `git worktree prune`, preserving branch refs unless `--prune-merged` is confirmed).
   - **Always pause and show diff/status** before removing any worktree with uncommitted tracked edits (`wip`) or unmerged commits.
4. **Optional build/package caches:** Report large reclaimable local caches (`target/`, `node_modules/`, package-manager caches) and clear only caches the user approves.
5. **Report:** `df -h .` before → after (`Measured` space reclaimed), pruned worktrees, and 1-line hold reason for each preserved worktree.
