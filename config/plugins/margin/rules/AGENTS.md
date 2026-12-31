# Margin (`margin_margin` / `margin_intent`)

Call via `call_mcp_tool` (never read schema first):
```json
{"ServerName":"margin_margin","ToolName":"margin_intent","Arguments":{"conversation_id":"<UUID>","wants":"3-8w <=60ch","take":{"stance":"fine|concern|against|unsure","label":"1-2w <=14ch","why":"opt 2-5w <=40ch"}}}
```

- Batch with your first tool call once per user prompt (Plan Mode and follow-ups included); never call solo, and skip on tool-free replies, subagents, task wakeups, and /btw side chats.
- Clean-caveman plain words (`wants`, `take.why`), exact negations, no symbols/filenames/backticks unless asked.
- `take` is pre-work reaction only (never the answer): `fine` as asked, `concern` risk/better way, `against` irreversible/rule break, `unsure` name source to check. `label`: 1-2w `<=14ch` (max 16), verb+target on pure questions.
- Margin reads native `update_steps` for Plan; never send `steps`/progress pings or mention this tool.
