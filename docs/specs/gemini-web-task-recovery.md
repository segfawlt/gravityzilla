# Gemini Web Task Recovery / Reattach — Implementation Spec

Status: ready for implementation  
Repo: `gravityzilla`  
Target: `pi/extensions/gemini-web/`  
Companion server: `geminiweb2api` (existing API is sufficient for the MVP; server changes are a follow-up, not a blocker)  
Date: 2026-12-12

---

## 0. TL;DR

Pi currently tracks live Gemini Web task status, but it does not recover content that was produced while the session was closed, parked, or after the initial SSE stream ended.

Implement a reattachment/reconciliation layer:

1. Persist a small **run anchor** as soon as `sessionId`, `cid`, or `requestId` is known.
2. On settle, reopen, unpark, or manual status check, query the server, fetch missing assistant turns from the saved chat transcript, and inject them into the Pi session.
3. If the chat is temporary/deleted, fall back to the local request tracker output.
4. If neither source has recoverable content, surface a visible warning with the reason instead of silently settling.
5. Deduplicate recoveries by `rid`/`rcid` and normalized text so reloads/unparks do not duplicate content or spam warnings.
6. Add `X-Detach-On-Disconnect` and request-id capture as secondary support so the tracker retains the initial stream output when Pi disconnects mid-stream.

The core design is: **Gemini Web owns the run; Pi reconciles on attach.** The SSE connection is not the run.

---

## 1. Problem

Observed behavior:

- Live status updates work while the Pi session/TUI is open.
- If the session is closed for a while and reopened, the transcript is stale even though Gemini Web produced more content.
- For Tasks mode, Gemini often closes the initial SSE response after Wave 1 while cloud subagents continue. Pi detects the remote completion (and even computes `shouldNotify`), but it only shows a notification and never fetches the missed turns.
- While a `session-mux` pane is parked, polling is paused. On unpark, only a status probe runs; content is not backfilled.

Confirmed constraints:

- Closing Pi does **not** cancel Gemini's already-submitted run. Gemini continues cloud-side.
- `X-Detach-On-Disconnect` only affects what `geminiweb2api` does when its HTTP client disappears. It lets the local server keep draining its own stream and retain `final_text` in the request tracker. It does not keep the remote Gemini task alive.
- Pi does not send `temporary`; it inherits the server's pool policy. In typical setups Gemini Web tasks are temporary (`temporary: true`) unless the server is configured otherwise.
- Saved chats are recoverable through the Gemini chat transcript. Temporary chats are not reliably recoverable through chat history.
- The request tracker is in-memory (`max_history = 50`) and is lost on server restart.
- The named session store maps the Pi logical session id (`pi-gw-...`) to `cid` on disk (`sessions.json`), including temporary sessions.

---

## 2. Goals

- Recover assistant content produced while Pi was not streaming.
- Recover the post-SSE continuation of Tasks runs when the transcript is still available.
- Prefer the complete chat transcript; fall back to tracker output.
- Make unrecoverable cases explicit and user-visible.
- Never duplicate already-present content.
- Keep the implementation local to the Pi extension; no new dependencies.
- Preserve all existing behavior and tests.

## 3. Non-goals

- Do not modify Gemini Web itself.
- Do not guarantee recovery of temporary Tasks continuation after the server restarts or the chat expires. Document that limitation and warn.
- Do not change Pi core or add unsupported session-mutation APIs.
- Do not change the `temporary` default in this task.
- Do not implement SSE resume / `Last-Event-ID`.
- Do not add server-side persistence in the MVP (listed as a follow-up).

---

## 4. Locked design decisions

1. **Transcript first, tracker second.**
   - Saved chat: `GET /v1/chats/{cid}`.
   - Temporary/deleted: `GET /v1/requests/resolve` → `GET /v1/requests/{id}` / `wait`.
2. **Explicit failure reporting.**
   - If both sources fail, or the transcript is empty despite a newer remote turn, show a warning entry + UI notification. Never silently settle with lost content.
3. **Recovered content is a custom message; warnings are custom entries.**
   - Recovered assistant text uses `pi.sendMessage({ customType: "gemini-web:recovered", ... }, { deliverAs: "nextTurn" })` so it participates in LLM context and persists.
   - Warnings use `pi.appendEntry("gemini-web:recovery-warning", data)` so they are visible in the TUI but do not pollute LLM context.
4. **No forced `temporary: false`.**
   - Keep inheriting server policy. The recovery layer supports both saved and temporary chats.
5. **Detach is secondary.**
   - Add `X-Detach-On-Disconnect: 1` so in-flight server output is retained, but do not make correctness depend on it.
6. **Idempotent, bounded persistence.**
   - Anchor updates must be safe to append; read the latest anchor from the current branch. Bound reconciliation history arrays.
7. **Feature-detect Pi APIs.**
   - Existing tests build minimal mock `pi` objects. Use optional chaining / guards for `appendEntry`, `sendMessage`, `registerMessageRenderer`, `registerEntryRenderer`, and `ctx.sessionManager.getBranch`.

---

## 5. Current code map

Read these files before changing anything:

- `pi/extensions/gemini-web/index.ts`
  - `pollStatusOnce`, `settleRemoteIdle`, `probeBranchSessionStatus`
  - `streamHandler` callbacks: `onTurnStart`, `onStatusComment`, `onTurnEnd`
  - `ensureMuxParkedSub`, `/gemini-web-status` command
  - `session_start`, `session_tree`, `model_select`, `session_shutdown` handlers
- `pi/extensions/gemini-web/stream.ts`
  - `streamGeminiWebTasks`, `buildRequestHeaders`, `parseSseStatusComment`
  - `StreamStatusComment` already has `requestId`, but `index.ts` ignores it
- `pi/extensions/gemini-web/adapter.ts`
  - `createTasksStreamHandler`, `TasksStreamAdapterDeps`, `TasksTurnStartInfo`, `TasksTurnEndInfo`
- `pi/extensions/gemini-web/status.ts`
  - `GeminiWebLiveStatus`, `GeminiWebUiState`, `normalizeLiveStatus`, `fetchChatLiveStatus`, `applyRemoteStatus`
- `pi/extensions/gemini-web/session.ts`
  - `formatAnchor`, `parseAnchor`, `planTasksTurn`
- `pi/extensions/gemini-web/tests/gemini-web.test.mjs`
  - Existing test harness, mock Pi, local HTTP server helpers

Important existing behavior to preserve:

- `settleRemoteIdle` currently detects new turns via `shouldNotify`. Replace the notify-only behavior with reconcile-then-notify.
- `probeBranchSessionStatus` currently returns early when not selected. Recovery should still run when a gemini-web anchor exists on the branch, but live polling should remain gated by selection/manual watch.
- `ensureMuxParkedSub` currently clears timers and aborts polling. See §10 for the slow parked poll.
- Existing tests expect no extra network request when there is no anchor/session id.

---

## 6. `geminiweb2api` API contract

All requests are JSON and use `Authorization: Bearer <apiKey>` only when an API key is configured.

### 6.1 Live status

```http
GET /v1/chats/status?cid=<cid>&session_id=<pi-gw-session>&limit=6
```

- Accepts `cid` and/or `session_id`. With only `session_id`, the server resolves the named session to its `cid`.
- Response includes at least:
  - `cid`, `running`, `phase`
  - `local_active`, `remote_active`
  - `turns_count`, `latest_rid`, `latest_rcid`, `latest_text_len`
  - `subagents_running`, `subagents_total`, `subagents`
  - `plan`, `steps_count`, `main_steps_count`
  - `headline`, `latest_thought`, `latest_step`
  - optional `remote_error`, `active_generation`
- Errors: `400` when neither `cid` nor `session_id` is provided; `502` on upstream failure.

### 6.2 Chat transcript

```http
GET /v1/chats/<cid>?tail=20&role=assistant&limit=200
```

- `tail` selects the newest N turns. `role=assistant` filters to assistant turns.
- Response includes:
  - `cid`, `title`, `web_url`, `account`, `cached`, `in_progress`
  - `total_turns`, `returned_turns`, `mode`
  - `turns: Array<{ role, text, thoughts?, rid?, rcid?, ordinal }>`
  - optional `live_status`, `active_generation`
- `cached=true` reads the local SQLite index and returns `404` if the chat is not indexed.
- For temporary/deleted chats this may fail or return no assistant turns. Do not treat it as the guaranteed source for temporary chats.
- The `geminiweb2api` client deliberately skips `read_chat` recovery when `use_temp` is true (`client.py` around lines 1233 and 1264). This confirms temporary chat history is best-effort.

### 6.3 Request tracker

```http
GET /v1/requests/resolve?cid=<cid>
GET /v1/requests/resolve?session_id=<pi-gw-session>
```

- Returns the latest active or historical request for the cid/session.
- `404` when no matching request exists.
- Response does **not** include output by default.

```http
GET /v1/requests/<req-id>?include_output=true
GET /v1/requests/<req-id>/wait?timeout=20&include_output=true
```

- `include_output=true` adds `text` and `thoughts`.
- `wait` returns `{ settled: boolean, request: {...} }`.
- Passing `timeout=0` means wait forever in the current server implementation. Always use a bounded positive timeout and repeat/poll.
- Request states: `running`, `done`, `error`, `cancelled`; effective state can also be `recovering` or `stalled`.
- `temporary` is present in the request record.
- Detached temporary output is retained in the tracker (there is a server test for this), but the tracker is in-memory and bounded (`max_history = 50`).

### 6.4 Streaming metadata

- Send `X-Detach-On-Disconnect: 1` on `/v1/chat/completions` for Tasks streams.
- The response includes `X-Request-Id: <req-id>`.
- SSE comments:
  - `: stream-open {"req_id":"...","account":0,"model":"...","mode":"tasks","cid":"..."}`
  - `: status {"cid":"...","phase":"...","request_id":"..."}`
- Capture `req_id`/`request_id` and `cid` as early as possible. Existing `StreamStatusComment` already has `requestId`; currently unused by `index.ts`.

### 6.5 Session store

- Named sessions are persisted to `sessions.json` (path via `GEMINI_SESSIONS_FILE` or platform config dir).
- `session_id → { cid, rid, rcid, context, temporary, mode }` survives Pi and server restart.
- The tracker does not survive server restart.

---

## 7. State model and persistence

### 7.1 Run anchor

Add a custom entry:

```ts
pi.appendEntry("gemini-web:run", {
  version: 1,
  sessionId: string,              // pi-gw-...
  cid?: string,                   // c_...
  requestId?: string,             // req-...
  temporary?: boolean,
  lastReconciledRid?: string,
  lastReconciledRcid?: string,
  lastRemoteTurns?: number,
  reconciledRids?: string[],      // bounded, e.g. last 100
  reconciledTextHashes?: string[],// bounded, e.g. last 50
  warnedKeys?: string[],          // bounded, e.g. last 20
  updatedAt: number,
});
```

Rules:

- Write only when a field changes (do not append on every poll).
- Write on:
  - turn start when `sessionId` is known
  - `cid` discovery
  - `requestId` discovery
  - reconciliation success
  - warning emission (to update `warnedKeys`)
  - settle
- Read the latest `type === "custom"` entry with `customType === "gemini-web:run"` from `ctx.sessionManager.getBranch()` (fall back to `getEntries()` when available).
- Be tolerant of missing/malformed data: ignore and start a fresh anchor.
- Keep a module-level in-memory copy for the active session; reset on `session_shutdown`.

### 7.2 Warning dedupe

Warning key:

```text
<sessionId>|<cid>|<requestId>|<latestRid>|<reason>
```

- If the key is in `warnedKeys`, do not emit another warning entry.
- Explicit `/gemini-web-status` checks may force a re-report.
- Keep `warnedKeys` bounded.

### 7.3 Recovered content identity

Use in this order:

1. `rid` (and `rcid` when present) from transcript turns.
2. Persisted `reconciledRids` set.
3. Normalized-text hashes of local assistant messages and previously recovered messages.
4. `ordinal` as a final ordering aid, never as the only identity.

Normalization for hashing:

```ts
text.replace(/\s+/g, " ").trim()
```

Use SHA-256 via `node:crypto`; do not add dependencies.

---

## 8. Reconciliation algorithm

Create a pure planning function (new `recovery.ts` is recommended) and an orchestration function in `index.ts`.

### 8.1 Types

```ts
type RecoverySource = "chat" | "tracker";
type RecoveryOutcomeKind = "none" | "running" | "recovered" | "partial" | "unrecoverable";

type RecoveryReason =
  | "no-identity"
  | "temporary-chat"
  | "chat-not-found"
  | "chat-empty"
  | "tracker-missing"
  | "tracker-history-missing"
  | "status-unavailable"
  | "server-unreachable"
  | "auth-rejected"
  | "partial-tracker"
  | "no-new-turns";

interface RecoveredTurn {
  rid?: string;
  rcid?: string;
  ordinal?: number;
  text: string;
  thoughts?: string;
}

interface RecoveryPlan {
  kind: RecoveryOutcomeKind;
  source?: RecoverySource;
  turns: RecoveredTurn[];
  reason?: RecoveryReason;
  detail?: string;
  latestRid?: string;
  latestRcid?: string;
  remoteTurns?: number;
}
```

### 8.2 CSV/transcript diff

`planTranscriptRecovery(remoteTurns, localContext, anchor): RecoveryPlan`

1. Filter to assistant turns with non-empty `text`.
2. If `anchor.lastReconciledRid` exists and is found in the remote turns:
   - candidate = all turns after that index.
3. Else if there are persisted `reconciledRids`/hashes:
   - skip turns whose `rid` or text hash is already known.
4. Else (first recovery):
   - Build a set of normalized local assistant text hashes from:
     - branch assistant messages with `provider === "gemini-web"`
     - existing recovered custom messages in the branch
   - Skip remote turns whose text hash matches.
   - For prefix-compatible turns (local text is a prefix of remote text), do not inject the full duplicate; inject only the remote suffix as a continuation turn, or skip if the suffix is empty.
5. Return `none` if no candidates.
6. Mark `latestRid`/`latestRcid` from the newest remote assistant turn.

### 8.3 Orchestration

```ts
async function reconcileRemoteRun(
  ctx: ExtensionContext,
  opts: { reason: "settle" | "session-start" | "tree" | "unpark" | "manual"; forceWarn?: boolean },
): Promise<void>
```

Steps:

1. If `disposed`, no anchor, or a reconcile is already in flight, return.
2. If `uiState.streamActive` is true, do not inject; return or schedule after settle.
3. Resolve base URL and API key using existing `resolvePollAuth()`.
4. Status probe:
   - Call `fetchChatLiveStatus(baseUrl, { cid, sessionId, limit: 6 }, { apiKey, signal })`.
   - On success:
     - Update `uiState` via `applyRemoteStatus`.
     - Update anchor `cid`, `latestRid`, `lastRemoteTurns`.
     - If `remote.running` is true: return `running` (optionally eager capture in P1).
   - On failure: record a candidate reason, continue to transcript/tracker attempts.
5. Transcript attempt (if `cid` is known and status was successful or at least cid is known):
   - `GET /v1/chats/{cid}?tail=20&role=assistant&limit=200`.
   - On success, plan missing turns and inject.
   - Empty transcript + status said newer turn → candidate `chat-empty`.
6. Tracker fallback:
   - `GET /v1/requests/resolve?cid=...` or `?session_id=...`.
   - If found:
     - If request is `running`/`recovering`/`stalled` (active), schedule a poll; do not inject yet.
     - If settled: `GET /v1/requests/{id}?include_output=true`.
     - If `text` is non-empty, plan as `partial` when the transcript failed; inject with `source: "tracker"`.
   - If 404 → `tracker-missing` or `tracker-history-missing`.
7. Failure/warning:
   - If no turns were injected and a newer remote turn is known (status/tracker) or both sources failed, emit a warning (unless deduped).
8. Persist anchor update.
9. Emit `gemini-web:busy` false only when appropriate. Do not mark idle while a local turn is active.

### 8.4 Injection

Recovered content:

```ts
pi.sendMessage(
  {
    customType: "gemini-web:recovered",
    content: turn.text,
    display: true,
    details: {
      cid,
      sessionId,
      source: "chat" | "tracker",
      rid: turn.rid,
      rcid: turn.rcid,
      ordinal: turn.ordinal,
      recoveredAt: Date.now(),
    },
  },
  { deliverAs: "nextTurn" },
);
```

- Register a renderer with `pi.registerMessageRenderer("gemini-web:recovered", ...)`.
- Render a clear label such as `Gemini Web recovered turn` plus the text. Do not pretend it was a normal live stream if the source is tracker/partial.
- If multiple turns are recovered, preserve chronological order. Each turn is one custom message.

Warning:

```ts
pi.appendEntry("gemini-web:recovery-warning", {
  version: 1,
  cid,
  sessionId,
  requestId,
  reason,
  detail,
  latestRid,
  createdAt: Date.now(),
});
```

- Register `pi.registerEntryRenderer("gemini-web:recovery-warning", ...)`.
- Also call `ctx.ui.notify(shortMessage, "warning")` when `ctx.hasUI`.
- Keep the entry TUI-only; do not send warnings to the LLM.

### 8.5 User-facing messages

Use concise templates and include `cid` when available.

- Partial tracker:
  - `Gemini Web task output recovered from the local request tracker. Later cloud-side continuation turns may be missing because the chat is temporary or was deleted.`
- Chat deleted/not found:
  - `Gemini Web task finished, but its chat (c_...) is no longer available. Pi could not recover the final turns.`
- Tracker missing after server restart:
  - `Gemini Web task finished, but the local request record is gone (the server may have restarted). Pi could not recover the final turns.`
- Server unreachable:
  - `Could not reach geminiweb2api at <url> to recover the Gemini Web task. Start the server, then run /gemini-web-status.`
- Auth rejected:
  - `Gemini Web credentials were rejected while recovering the task. Check GEMINI_WEB_API_KEY or cookies.`
- Empty transcript with newer remote turn:
  - `Gemini Web reports newer output, but no readable assistant turns were returned.`

Do not claim a task "finished" if status could not be verified. Use "could not verify" in that case.

---

## 9. Triggers

Call reconciliation from:

1. **`onTurnEnd`** after the existing post-stream polling settles (`settleRemoteIdle`). If `shouldNotify` is true, also recover.
2. **`session_start`** for the current branch anchor. Run recovery even if the current model is not gemini-web, if the branch contains a gemini-web anchor. Keep live polling gated on `selected(ctx)` or explicit config.
3. **`session_tree`** after switching branches: load that branch's anchor and reconcile.
4. **`mux:parked` false**: if a remote run is known, poll; if it has settled, reconcile.
5. **`/gemini-web-status` manual check**: after the status call, if not running, reconcile. Force warnings for manual checks.
6. **`settleRemoteIdle`** must not clear `cid`/`sessionId` before reconciliation uses them.

Do not reconcile while `uiState.streamActive` is true. Defer to after `onTurnEnd`.

---

## 10. Parked-but-alive behavior

Current `ensureMuxParkedSub` clears timers and aborts in-flight requests on park. For temporary Tasks continuation, Pi should keep watching at a low rate while the process is alive.

Requirements:

- Add a `parkedPollIntervalMs` option to `GeminiWebExtensionOptions` for tests (default ~15s).
- While parked and a remote run is known (`streamActive`, `remoteRunning`, or anchor with a pending request), schedule a slow status poll instead of stopping permanently.
- Do not render the widget/elapsed timer while parked.
- On each slow poll:
  - If still running, optionally capture new transcript turns eagerly (P1; important for temporary Tasks) and persist them, so content is not lost if the session is later killed.
  - If settled, reconcile and mark unread/busy via the existing `gemini-web:busy` event.
- On unpark, immediately poll/reconcile and restore normal UI timers.
- Provide an escape hatch (`mux:parked` still pauses UI work; polling can be disabled via config if desired).

MVP may ship with slow parked polling; eager capture can be a follow-up if it adds too much churn. The warning path must still work.

---

## 11. Edge cases

- **No identity:** no `cid`, no `sessionId`, no `requestId` → no recovery, no warning.
- **Aborted local turn:** if `outcome === "aborted"` and no cid, no recovery.
- **Error with cid:** still attempt recovery (existing behavior probes on error with cid).
- **Temporary chat:** transcript may fail or be empty. Use tracker output; warn that later continuation may be missing.
- **Chat deleted:** transcript returns 404/empty; tracker may have early output; warn.
- **Server restart:** named session survives, tracker history does not. Status may still resolve `cid`; tracker 404. If the chat is saved, transcript still works. If temporary, warn.
- **Server unreachable:** warn `server-unreachable`; do not retry in a tight loop. Retry on next trigger/manual check.
- **Auth rejected:** warn `auth-rejected`; do not retry aggressively.
- **Task still running:** do not inject partial tracker output as if final. Poll. P1 may capture live transcript turns.
- **Task finished with no new turns:** silent no-op.
- **Multiple reconcile triggers at once:** single-flight guard. Never inject the same rid twice.
- **Branch switch:** only read the anchor from the current branch; do not recover entries from other branches.
- **`resetNonce` / config change:** anchor still valid for the old session id; do not mix with a new backend thread.
- **Compaction/branch summaries:** local context may not contain old assistant text. Use `reconciledRids`/hashes from the anchor plus remote `rid` matching; avoid re-injecting old turns.
- **Blocked UI / headless:** persist warning entries; skip `ui.notify` when no UI.
- **Pi APIs missing in mocks/tests:** optional chaining; no crashes.
- **Long text:** no truncation for recovered content; warnings can truncate detail.

---

## 12. File-by-file implementation plan

### `pi/extensions/gemini-web/stream.ts`

- Add `X-Detach-On-Disconnect: 1` to Tasks request headers.
- Capture `x-request-id` from response headers.
- Expose request metadata early. Preferred:
  - Extend `StreamTasksRequest` with `onRequestMeta?: (meta: { requestId?: string; cid?: string; sessionId?: string }) => void`.
  - Call it for the response header and `: stream-open`.
- Keep `StreamStatusComment` unchanged if possible; it already carries `requestId`.
- Do not break existing header override behavior.

### `pi/extensions/gemini-web/adapter.ts`

- Thread `onRequestMeta` through `TasksStreamAdapterDeps` and into `streamGeminiWebTasks`.
- Keep `onTurnStart`/`onTurnEnd` behavior unchanged.
- Ensure `finalizeTurn` is still called exactly once.

### `pi/extensions/gemini-web/status.ts`

Add:

- `fetchChatTranscript(baseUrl, cid, { tail, role, limit, apiKey, signal, fetchImpl })`
- `resolveBackendRequest(baseUrl, { cid?, sessionId?, apiKey, signal, fetchImpl })`
- `fetchRequestOutput(baseUrl, requestId, { includeOutput, apiKey, signal, fetchImpl })`
- `waitForRequest(baseUrl, requestId, { timeout, includeOutput, apiKey, signal, fetchImpl })`
- Result types with `ok: true/false`, HTTP status, normalized error, and classified reason where possible.
- Pure helpers for hash/normalization if they belong here; otherwise put them in `recovery.ts`.

Do not change existing `fetchChatLiveStatus` behavior or normalization.

### New `pi/extensions/gemini-web/recovery.ts` (recommended)

Pure, testable logic:

- `normalizeTextForHash`
- `hashText`
- `planTranscriptRecovery(...)`
- `planTrackerRecovery(...)`
- `recoveryWarningKey(...)`
- `formatRecoveryWarning(...)`
- Types from §8.1.

No I/O in this file. This keeps `index.ts` from growing further.

### `pi/extensions/gemini-web/index.ts`

- Add anchor state, restore/persist helpers.
- Add `reconcileRemoteRun`.
- Add renderers for `gemini-web:recovered` and `gemini-web:recovery-warning`.
- Modify `onRequestMeta` / `onStatusComment` to store `requestId` and `cid`.
- Modify `settleRemoteIdle` to reconcile before resetting state.
- Modify `probeBranchSessionStatus` to restore anchor and reconcile.
- Modify `session_start`, `session_tree`, `mux:parked` handling.
- Modify `/gemini-web-status` to reconcile and force warnings.
- Add optional parked poll interval.
- Keep all existing footer/widget/working-message behavior.

### `pi/extensions/gemini-web/config.ts`

- No changes required for the MVP.
- Optional follow-up: a `temporary` tri-state if the project wants per-mode control.

### Tests

- Extend `pi/extensions/gemini-web/tests/gemini-web.test.mjs` or add `tests/recovery.test.mjs`.
- Use local `http.createServer` helpers or inject `fetchImpl`.
- Keep `PI_OFFLINE=1` test environment in mind: do not make unexpected network calls when no anchor exists.

---

## 13. Test plan

At minimum:

1. **Saved chat recovery on reopen**
   - Branch has a `gemini-web:run` anchor `{ sessionId, cid }`.
   - Status returns `{ running: false, latest_rid: "r2", turns_count: 3 }`.
   - Transcript returns assistant turns `r1` (already present locally as a normal assistant message) and `r2`.
   - Assert exactly one `sendMessage` with `r2` text, `deliverAs: "nextTurn"`, and anchor updated to `r2`.
   - Run `session_start` again; assert no duplicate `sendMessage`.

2. **Settle-time recovery while open**
   - Stream ends, status transitions `running: true` → `running: false` with a new rid.
   - Assert transcript fetch + recovered message + notification.

3. **Unpark recovery**
   - Simulate `mux:parked` true then false.
   - Assert a status/reconcile call after unpark and no duplicate injection.

4. **Temporary fallback**
   - Status/transcript unavailable (e.g. 502/404).
   - `/v1/requests/resolve` returns a settled request with `text`.
   - Assert recovered message with `source: "tracker"` and a `gemini-web:recovery-warning` entry with `partial-tracker`.

5. **Unrecoverable**
   - Status and transcript fail, tracker 404.
   - Assert warning entry + `ui.notify(..., "warning")` with a clear reason.
   - Trigger again; assert warning deduped.

6. **Server unreachable**
   - Fetch rejects with connection error.
   - Assert `server-unreachable` warning, no unhandled rejection, no tight retry loop.

7. **Detach/request-id capture**
   - Stream response includes `X-Request-Id` and `: stream-open` / `: status`.
   - Assert request includes `X-Detach-On-Disconnect: 1` and anchor includes `requestId`.
   - Existing request-body key assertions must still pass.

8. **Prefix/partial local text**
   - Local assistant text is a prefix of the remote transcript turn.
   - Assert no full duplicate; only the missing suffix is injected or the turn is skipped without duplication.

9. **Branch isolation**
   - Anchor only on one branch; switching to another branch does not recover or warn for the old anchor.

10. **No identity**
    - No anchor/cid/session: no extra fetches, no warning, no crash.

11. **Existing suite**
    - `npm run test:extensions` passes.
    - `npm run check` passes.
    - `npm test` passes.

---

## 14. Acceptance criteria

- Reopening a session after a saved-chat task finished injects the missing assistant turns exactly once, in chronological order, before the next prompt.
- Reopening after a temporary/deleted chat with a live server injects tracker output and clearly warns that later cloud continuation may be missing.
- If no source is recoverable, a visible warning with a specific reason is shown; the run is not silently marked settled.
- Repeated reloads/unparks do not duplicate recovered turns or warnings.
- `TASKS` recovery works for both `temporary: false` (transcript) and `temporary: true` (tracker best-effort).
- Existing status widget/footer/busy behavior is unchanged.
- No new dependencies, no Pi core changes, no `geminiweb2api` changes required.
- Tests and checks from §13 pass.

---

## 15. Verification commands

```bash
cd /home/domixi/Projects/gravityzilla
npm run check
npm run test:extensions
npm test
```

Focused extension run:

```bash
node --test pi/extensions/gemini-web/tests/gemini-web.test.mjs
node --test pi/extensions/gemini-web/tests/recovery.test.mjs
```

Manual smoke test (saved chat):

1. Start `geminiweb2api`.
2. Use a gemini-web Tasks model with `temporary: false` (or ensure saved chats are enabled).
3. Start a long task, close Pi after the initial plan/stream ends.
4. Reopen the session.
5. Expect recovered turns in the transcript and no duplicate on reopen.

Manual smoke test (temporary/deleted):

1. Use a temporary Tasks chat.
2. Start a long task, close Pi.
3. Reopen while the server is still running.
4. Expect tracker output if available, plus a visible partial-recovery warning.

---

## 16. Open decisions for the implementer

- Parked slow-poll interval and whether eager transcript capture is in the MVP. Recommendation: 15s poll; eager capture only when `latest_rid`/`latest_text_len` changes, and keep it best-effort.
- Whether recovered tracker output should be split into multiple custom messages or one. Recommendation: one message per assistant turn when rids are known; one message for a tracker blob.
- Visual style for recovered messages and warning entries. Keep the existing Pi TUI conventions (hairline borders, dark-filled popups only for modals).
- Whether to add a `temporary` config toggle. Not required for this task.
- Whether to try `cached=true` transcript before declaring failure. Optional P1; if added, label recovered content as potentially stale.

---

## 17. Follow-ups (not in MVP)

- Server-side background watcher for Tasks: after the SSE stream ends, keep polling remote status and persist new turns to disk, so temporary chats can be recovered even after Pi or the server restarts.
- Optional `temporary` config in the Pi extension.
- SSE resume / replay endpoint with `Last-Event-ID` (not necessary for correctness).
- Persist request tracker output to SQLite with a retention policy.

---

## 18. References

- `pi/extensions/gemini-web/index.ts`
- `pi/extensions/gemini-web/stream.ts`
- `pi/extensions/gemini-web/adapter.ts`
- `pi/extensions/gemini-web/status.ts`
- `pi/extensions/gemini-web/session.ts`
- `docs/learnings/logic-errors/pi-gemini-web-post-stream-cloud-busy-and-unread-done.md`
- `geminiweb2api/src/geminiweb2api/server.py` (`/v1/chats/status`, `/v1/chats/{cid}`, `/v1/requests/*`, `/v1/chat/completions`)
- `geminiweb2api/src/geminiweb2api/tracker.py` (`RequestTracker`, in-memory history)
- `geminiweb2api/src/geminiweb2api/client.py` (temporary-chat read-chat recovery guards)
- `geminiweb2api/tests/test_tracker.py::test_server_temporary_detach_retains_output_for_wait_and_resolve`
