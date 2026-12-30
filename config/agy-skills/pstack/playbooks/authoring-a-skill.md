# Authoring a Skill Playbook

**Build concise, progressive-disclosure Antigravity skills (`<skills-root>/<name>/SKILL.md`) and prove trigger + execution behavior.**

1. **Check overlap & token budget first:**
   - Inspect existing skills in `~/.agents/skills/` and `<repo>/.agents/skills/` before creating a new folder; extend or sharpen an existing skill when overlap is high.
   - Keep YAML frontmatter `name` matching the folder name and `description` crisp (what it does + exact trigger conditions), since every active frontmatter shares Antigravity's `20,000`-token customization cap.
   - Set `disable-slash-command: true` for passive domain/review standards (`lens: domain | review | both`, per `../references/lenses.md`) that should not clutter the `/` menu.
2. **Progressive disclosure, zero-decision trim, & levers (`principle-build-the-lever`):**
   - Keep `SKILL.md` focused (`~30–120` lines, single-read friendly under `45 KiB`); push bulky catalogs into `references/*.md` and repeatable checks into executable `scripts/*`.
   - Delete sentences that change zero agent decisions, validate every referenced file path on disk, and apply `~/.agents/skills/writing-standards/SKILL.md` (`unslop`) so instructions stay concrete.
3. **Verify on a real task:** Dry-run every script and documented command verbatim; for subtle behavioral edits on existing skills (including `/reflect` proposals), validate via `playbooks/eval.md` blinded comparison on direct `Gemini Neon (High)` and `Gemini Carbon (High)` subagents.
