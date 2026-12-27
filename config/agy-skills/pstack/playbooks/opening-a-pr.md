# Opening a PR Playbook

**Clean the diff, organize landable commits, run pre-PR gates (`~/.agents/skills/pr/SKILL.md`), and open a ready-for-review briefing.**

1. **Worktree & diff hygiene:** Keep unrelated edits out of the branch. Run `~/.agents/skills/review/SKILL.md` across `git diff <base>...HEAD` on `3+` code files or high-risk changes (and `~/.gemini/config/skills/no-comments/SKILL.md` when comment/suppression noise exists).
2. **Sequence landable commits (`principle-sequence-verifiable-units`):** Regroup local `wip:` fixups into small logical Conventional Commits (`<type>(<scope>): <subject <= 50 chars>` with plain-text `Why: / Impact: / Verify: / Refs:` body per `~/.agents/skills/pr/SKILL.md`) and re-run tests on final `HEAD`.
3. **Concise PR briefing (`<= 40` lines, written through `~/.agents/skills/writing-standards/SKILL.md`):**
   - Include `**Why:**`, `**Changes:**`, `**Impact:**` / `**Blast Radius:**`, `**Tradeoffs:**` (rejected alternatives a reviewer would otherwise ask about), `**Action required:**` / `**Not covered:**` (omit empty sections), and `**Test plan:**` with exact verbatim commands run. Link bulky logs/artifacts instead of pasting dumps.
4. **Open ready for review:** Use `gh pr create` (non-draft by default unless the user asked for `--draft`); stack follow-up PRs by `--base <parent-branch>` when building a dependent chain. Opening a PR does not start `babysit.md` unless requested.
