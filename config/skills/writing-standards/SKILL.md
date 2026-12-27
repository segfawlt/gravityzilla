---
name: writing-standards
description: "[lens:domain] Anti-slop prose rules (unslop) and Diataxis/STE technical writing standards for READMEs, docs, learnings, commits, and PR descriptions, plus prompt deepening (sharpen/reframe). Scoped to persisted docs/PRs so chat replies keep GEMINI.md caveman lite."
lens: domain
disable-slash-command: true
---

# Persisted Writing Standards & Prompt Deepening (`unslop` · `technical-writing` · `sharpen` · `reframe`)

**Scope boundary:** Apply Sections 1–2 to **persisted writing** (`README.md`, `docs/**`, `SKILL.md`, `docs/learnings/**`, commit bodies, and PR descriptions). In **interactive chat replies**, always follow `GEMINI.md`'s `caveman lite` + `Tech proof` layout instead.

## 1. `unslop` — Kill AI Prose Patterns

- Cut AI vocabulary (`delve`, `crucial`, `pivotal`, `seamless`, `robust`, `leverage`, `utilize`, `comprehensive`, `landscape`, `testament`, `underscore`, `foster`, `showcase`) and abstract filler nouns (`substrate`, `flywheel`, `north star`, `paradigm`, `nexus`).
- Replace `"serves as"` / `"boasts"` / `"features"` with `"is"` or `"has"`; replace `"in order to"` with `"to"`; delete `"it is important to note that"` and trailing `-ing` participial fluff (`", ensuring..."`, `", highlighting..."`).
- Ban `"not just X, but Y"` frames, forced rule-of-three lists, decorative emojis, praise openers, and generic summary conclusions.
- Use active voice, one idea per sentence (`< 25–35` words), exact mechanism names/numbers, sentence-case headings, and one consistent term per concept throughout a document.

## 2. `technical-writing` — Diátaxis & Reader-First Structure

Pick **one** Diátaxis mode per document (split and link rather than mixing):
- **Tutorial:** Guided learning-by-doing; every step shows an observable output.
- **How-to:** Task-oriented steps for a competent reader solving a concrete problem; put conditions/warnings *before* the command they guard.
- **Reference:** Dry, complete lookup facts mirroring code structure (`--flags`, schemas, exit codes).
- **Explanation:** Bounded architectural *why*, tradeoffs, constraints, and rejected alternatives.

For **PR bodies and commit messages**: write a `< 40`-line one-minute briefing using real symbol/flag/file names, include exact commands that verify counts or claims, and link bulky logs rather than pasting dumps.

## 3. `sharpen` & `reframe` — Deepening Prompts & Domain Vocabulary

- **`sharpen` (when asked to deepen a vague task/prompt):** Identify (1) what a domain expert checks that the prompt omitted, (2) the rawest primary artifact to inspect first, (3) concrete methods/tools to apply, and (4) an external pass/fail oracle — then rewrite the prompt to prototype empirical forks automatically while reserving pure product choices for the human.
- **`reframe` (when asked for expert terminology/prior art):** Map the user's own code and description to `8–12` canonical domain terms (with plain 1-sentence definitions, verified real-system citations, and 2–3 neighboring fields that solved the same structural problem), then rewrite the spec with precise vocabulary.
