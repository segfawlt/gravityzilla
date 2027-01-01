# margin

Headless producer plugin for Antigravity CLI/ACP (`agy acp` / Pi Margin Overview). Exposes the `margin_intent` MCP tool and background workers that populate `.system_generated/margin/{intent,topics,outcome}.json` inside each conversation brain directory.

## Architecture

| Component | Role |
|---|---|
| `rules/AGENTS.md` | Auto-loaded Margin protocol (`call_mcp_tool` inline schema for Plan Mode + Step 1 `wants`/`take`, plain-language wording rules, native `update_steps` step sourcing, no end-of-turn call). |
| `mcp/server.mjs` | Data-only stdio MCP server exposing `margin_intent` (writes `.system_generated/margin/intent.json`). |
| `lib/paths.mjs` | Conversation brain directory lookup (`appDataDirs`, `brainDirOf`, `newestConversation`) and artifact path helpers. |
| `lib/intent.mjs` | Strict `readTake`, 1-based `applyNow` (tolerating `now: 0` with `steps`), and `{ prevAnswered }` merge state persisted to `intent.json`. |
| `lib/transcript.mjs` | Deterministic `transcript.jsonl` reader (`summarize`, `extractNativeSteps`, `resolveTurnSteps`, `computeContext`, `bashPaths`). |
| `lib/agy-worker.mjs` | Shared ephemeral `agy --mode plan` prompt runner with cross-product SQLite/brain cleanup. |
| `lib/topics.mjs` & `lib/topics-worker.mjs` | Prompt-only `Session` / `Topic` / instant `Ask` prompt templates (`OVERVIEW_ASK`, `LATEST_ASK`), incremental/merge state updates, and optional detached worker. |
| `lib/outcome.mjs`, `lib/outcome-worker.mjs` & `scripts/stop-hook.mjs` | Deterministic `Result` extraction (`extractTurnExecution`, `buildHeuristicOutcome`, `mergeOutcome` guardrails) invoked synchronously on `Stop` by `hooks.json` (`scripts/stop-hook.mjs`), or detached when `AGY_MARGIN_LLM_WORKERS=1`. |

## Tests

Run tests with Node.js built-in runner:

```bash
node --test tests/
```
