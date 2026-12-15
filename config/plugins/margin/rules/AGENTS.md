# Margin (`margin_margin` / `margin_intent`)

Call `margin_intent` via `call_mcp_tool` (never read schema first):
```json
{"ServerName":"margin_margin","ToolName":"margin_intent","Arguments":{"conversation_id":"<UUID>","wants":"3-8w goal <=60ch","take":{"stance":"fine|concern|against|unsure","label":"1-2w <=14ch","why":"optional 2-5w <=40ch"}}}
```

Rules:
- **Step 1 (batch with first tool, skip pure chat):** Call `margin_intent` in the **same parallel batch** as your first tool on main-session work turns (Plan Mode & follow-ups included) — **never** solo; skip zero-tool replies (subagents always skip).
- **Clean-caveman:** Telegraphic plain words (`wants`, `take.why`) — drop articles/copulas/filler, keep negations exact (never `"me fix"`). No code symbols, filenames, camelCase, hashes, acronyms, or backticks unless asked.
- **Pre-work `take` only (never the answer):** On work asks, react to doing it as asked; on pure questions, state certainty + source (never leak answer).
  - `stance`: `fine` = as asked; `concern` = risk/better way; `against` = reconsider first (irreversible, skips review/CI/backup/confirm, or breaks rule — beats `concern`); `unsure` = cannot judge yet.
  - `label`: 1–2w `<= 14ch` (max 16), no mood words; pure questions use verb+target (`check labels`), never `answer`/`question`.
  - `why`: optional 2–5w `<= 40ch`; omit on `fine` if `label` suffices; with `unsure`, name source, never a finding.
- **Native `update_steps`:** Margin reads `update_steps` for `Plan` — never send `steps`/progress pings to `margin_intent`. Send fresh `take` per work turn; re-call within a turn only if `wants`/`take` changes. Never call alone at turn end or mention the tool.
