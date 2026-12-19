---
name: gemini-web
description: Delegate research, second opinions, and multi-wave background tasks directly to Gemini Web via the geminiweb2api CLI without MCP.
---

# Gemini Web CLI Delegation

Use the `geminiweb2api` CLI directly from bash to delegate research, second opinions, and long-running background tasks. Do not configure or call any MCP server for Gemini Web.

## Quick Commands

- Start a task with the default Carbon Tasks model: `geminiweb2api task "Research X and summarize tradeoffs" --model carbon:tasks`
- Attach local files as context: `geminiweb2api task "Review this diff" -f path/to/file.ts --model carbon:tasks`
- Continue an existing named session: `geminiweb2api task "Follow up on step 2" --session <id> --model carbon:tasks`
- Request structured output for parsing: `geminiweb2api task "Audit edge cases" --model carbon:tasks --json`
- Wait for a running background job to finish: `geminiweb2api jobs wait <id>`

## Delegation Workflow

- Keep each delegated prompt self-contained with the goal, concrete constraints, and expected output format.
- Pass `--session <id>` whenever follow-up turns need the same Gemini Web conversation memory.
- Pass `-f <file>` to attach source files or notes directly rather than pasting large blocks inline.
- Pass `--json` when a script or agent needs the response text, `cid`, or job identifiers.
- Run `geminiweb2api jobs wait <id>` when a task starts background subagents that complete after the first stream ends.
- Set the `GEMINI_SERVER_URL` environment variable when targeting a non-default server URL.

## Boundaries

- Do not assume Gemini Web can edit local files or run local tests directly.
- Verify any factual claims, code snippets, or patches returned by Gemini Web against the local repository before applying changes.
- Use a dedicated Pi session for interactive `/gw` viewing and keep normal coding work in your primary provider session.
