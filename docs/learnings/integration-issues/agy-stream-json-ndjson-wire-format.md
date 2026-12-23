---
title: agy CLI --output-format stream-json NDJSON Wire Format and Exit Guards
category: integration-issues
module: pi/extensions/btw-chat/backend.ts
tags: [agy, stream-json, ndjson, streaming, tool-steps, btw-chat]
problem_type: wire-contract
date: 2026-12-22
---

# agy CLI --output-format stream-json NDJSON Wire Format and Exit Guards

## Context

`/btw` side chat previously spawned `agy --output-format json`, which buffered silently until process exit and hid tool calls, subagents, and streamed text.

## Guidance

Parse `agy --output-format stream-json` as newline-delimited JSON using top-level `event` names (verified from `https://antigravity.google/docs/cli/headless.md`):

- `{"event":"init","conversation_id":"...","init":{...}}`
- `{"event":"step_update","step_update":{"step_index","state":"ACTIVE"|"DONE","step_type":"user_input"|"agent_response"|"tool"|"checkpoint","tool_name?","text_delta?","duration_seconds?","tool_info":{"name","parameters","output","error?"},"subagent_info":{"subagents":[{"type_name","role"}]}}}`
- `{"event":"result","result":{"conversation_id","status","response","error?"}}`

Decode stdout chunks through `StringDecoder("utf8")` so multi-byte characters split across pipe boundaries stay intact, ignore non-JSON banner/warning lines, and handle legacy flat JSON fallback only while no `stream-json` result has arrived. Reject on any non-zero exit code when no terminal `result` event arrived, even if partial `text_delta` lines were streamed.

## Why This Matters

Third-party web posts describe Gemini CLI's incompatible `{"type":"tool_use"}` schema. Using that schema drops every event silently, and accepting partial text on non-zero exits hides crashes and leaves `ACTIVE` tool rows stuck in the UI.

## When to Apply

Any Pi extension or helper invoking `agy --output-format stream-json` directly instead of ACP.

## Examples

```ts
if (eventName === "step_update" && stepType === "agent_response") {
  return { kind: "text_delta", stepIndex, state, delta };
}
if (eventName === "result") {
  const resObj = isRecord(obj.result) ? obj.result : isFlatResult(obj) ? obj : null;
  return resObj ? { kind: "result", result: toAgyTurnResult(resObj, cid) } : null;
}
```

## References

0
