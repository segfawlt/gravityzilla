# Pause Safely Playbook

**Create a clean, cold-resumable checkpoint on explicit user pause/shutdown requests.** Never trigger on `"continue"` or `"going to bed, keep going"`.

1. **Halt cleanly at an atomic boundary:** Finish or revert the in-flight edit; start no new tasks and cancel running background tasks/subagents (`manage_task` → `kill`).
2. **Zero external side effects:** Open no new PRs and do not push unless explicitly asked.
3. **Persist state safely:** Inside an isolated `.worktrees/<slug>` or feature branch, selectively stage and commit tracked WIP as `wip(<scope>): checkpoint before pause` (noting in the body if tests are currently red); on the primary checkout, hold edits uncommitted (or `git stash` only if asked) per `GEMINI.md`.
4. **Write compact resume capsule:** Save `<artifactDir>/scratch/<slug>-resume.md` (linking any `.audit/*.tsv` trail) recording goal, verified progress, active branch/worktree, exact next step, and open gotchas, and report those paths concisely.
