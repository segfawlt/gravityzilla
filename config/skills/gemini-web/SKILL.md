---
name: gemini-web
description: Route prompts, code reviews, live web research, and saved-chat search/reads to Gemini Web via the geminiweb2api CLI (chat, task, jobs, chats, sessions) and manage bridge/cookie health.
---

# Gemini Web (`geminiweb2api` CLI)

Use the `geminiweb2api` CLI via `run_command` when delegating questions, code reviews, or live web research to Gemini Web. Never poll with `schedule` timers — background shell commands wake the agent automatically the instant Gemini Web settles.

---

## 1. Mode and model routing

- **Default to the running model:** Unless the prompt specifies a model, inherit the running agent's model and pass `-m` explicitly:
  - Carbon -> `carbon`
  - Neon -> `neon`
  - Helium -> `helium`
  - Unmapped -> pick from the table below.
- **Reasoning effort (`chat` only):** Inherit the running effort via `-e` / `--effort` (`low`, `medium`, or `high`; clamp `xhigh` to `high`). `geminiweb2api task` does not accept `--effort`.

| Need | Command | Model / Flags |
| --- | --- | --- |
| Full cloud PC sandbox (shell/bash, scripts, file ops, browser automation), live web search, multi-step tasks | `geminiweb2api task` | `-m carbon --auto-allow` (or `-m neon`) |
| Architecture review, debugging, static code critique | `geminiweb2api chat` | `-m carbon -e high` |
| Balanced coding or analysis follow-ups | `geminiweb2api chat` | `-m neon -e medium` |
| Fast lightweight Q&A | `geminiweb2api chat` | `-m helium -e low` |
| Super simple tasks needing the fastest speed | `geminiweb2api chat` | `-m auto -e low` |

- `chat` (Normal mode) exposes `-e` / `--effort` and runs in a Python-only sandbox with unreliable web search (no bash or browser automation).
- `task` (Tasks mode) runs in an isolated cloud PC sandbox with bash, scripts, browser automation, and reliable web search. Pass `--auto-allow` to auto-confirm up to 3 safety cards (or `--no-auto-allow`).
- Run `geminiweb2api models` only if a configured model slug is rejected.

---

## 2. Fast lightweight queries (< 10s)

For quick questions expected to finish within 10 seconds:

```bash
geminiweb2api chat -m helium -e low "concise question here"
```

- `run_command` completes inline within `WaitMsBeforeAsync=10000`.
- Every run also saves a fallback copy on disk and prints `saved_out=...` in the `stderr` trailer. If `rtk` condensed a snippet in stdout, call `read_file` on `saved_out` instead of re-running.

---

## 3. Long multi-minute reviews & cloud-PC tasks (15s to 15m)

1. **Scout locally first:** Locate the 4–10 needed file paths and line ranges with local search tools.
2. **Stage prompt + attach files cleanly:** Never paste large files or complex quoted prompts inline in bash. Write multi-line prompts to a scratch file and attach code via `-f path:start-end` (512 KiB safe-text cap, secret paths blocked) or binaries/PDFs/zips via `-u path`:

   ```bash
   geminiweb2api chat \
     -m carbon -e high \
     --session auth-review \
     -f src/server.py:531-636 \
     -f src/tracker.py:37-295 \
     --prompt-file /tmp/gw-prompt-auth.txt \
     --out /tmp/gw-out-auth.md
   ```

   For piped heredocs instead of `--prompt-file`, pass `--stdin` explicitly (`<<'EOF'`). Never omit all three prompt sources (exits `2` immediately rather than blocking on stdin).
3. **Run with `WaitMsBeforeAsync=10000` and `NotificationTimeoutSeconds=600` (ZERO polling):**
   - `run_command` auto-backgrounds after 10s and wakes you automatically when `--out` is written atomically and the CLI exits `0`.
   - While it runs in the background, continue independent local work — or end your turn cleanly and wait for wakeup. Never write `sleep` loops or `schedule` timers.
4. **Read verbatim from disk:** On wakeup (`exit 0` + compact ~11-line stdout receipt), call `read_file` on the `out` path (and `thoughts_out` if `--thoughts-out` was passed). Cross-check claims against actual workspace files and runtime tests before acting.
5. **Preserve history defaults and neutral framing:** Omit `--save-chat` / `--temporary` unless overriding for one call. Rewrite red-team/exploit phrasing to neutral defensive/architecture framing so consumer safety filters do not refuse legitimate audits:

   | Avoid | Use instead |
   | --- | --- |
   | `hunt for bypasses / ruthless audit` | `defensive architecture and multi-tenant design review` |
   | `privilege escalation` | `overly broad permissions for non-admin roles` |
   | `session hijack / credential theft` | `unexpected cross-user key or session reuse` |
   | `quota circumvention / system prompt leak` | `paths where limits could be skipped or internal prompts exposed` |

---

## 4. Multi-turn follow-ups

- Reuse `-s` / `--session <topic>` with a **new** `--out` path per turn.
- Send **deltas only** (updated git diffs, test output, or newly requested `-f` slices) — do not re-attach Turn 1 files.
- Reset before reusing a session name for a different task:

  ```bash
  geminiweb2api sessions reset <topic>
  ```

---

## 5. Searching and reading saved chats (search-then-zoom)

1. **Search first** (add `--sync-first` to pull fresh browser threads):

   ```bash
   geminiweb2api chats search "session detach" --sync-first --limit 10
   ```

2. **Read bounded slices directly to `--out`** so `rtk` never condenses transcripts:

   ```bash
   geminiweb2api chats read <cid> --around 12 --before 4 --after 4 --out /tmp/gw-chat-slice.md
   ```

   Or inspect the opening prompt and ending with `--tail 6 --include-first --out /tmp/gw-chat-tail.md` (add `--role assistant` or `--cached` for offline reads).
3. Call `read_file` on `--out` and cite `cid`, ordinal range, and `web_url`.

---

## 6. Exit codes and zero-duplicate recovery

| Exit Code | Meaning | Action |
| --- | --- | --- |
| `0` | Settled cleanly; `--out` written atomically | Read `--out` with `read_file`. |
| `2` | Invalid flags, missing prompt, bad slice, or blocked secret path | Fix command args locally; never retry unchanged. |
| `3` | Auth, cookie, extension bridge disconnected, or server unreachable | **Fail fast** and report to the user (`bridge status` / `doctor`). Never silently fall back locally unless asked. |
| `4` | Active turn already running on `--session` / `cid` | **Never re-send prompt.** Attach with `geminiweb2api jobs wait --session <topic> --out <path>` (or `<req_id>`). |
| `5` | Upstream Gemini error, empty reply, or safety filter refusal | Inspect error and reframe if safety-filtered. |
| `75` | `--timeout` reached while generation is still running on server | **Never re-send prompt.** Wait for settlement with `geminiweb2api jobs wait <req_id> --out <path>` (works even for Temporary chats). |
| `130` / `143` | Aborted via `SIGINT` / `SIGTERM` (cancels server job unless `--detach` was passed) | Treat as cancelled (or run `jobs wait` if `--detach` was used). |

---

## 7. Chrome extension bridge and cookie health

- **Recommended live-browser path (Chrome MV3 Extension Bridge):** Keep Chromium open with the unpacked extension loaded (`geminiweb2api bridge setup`), then verify connectivity with `geminiweb2api bridge status` and `geminiweb2api doctor` (checks the running server/bridge in `extension` mode without touching `cookies.json`).
- **Fallback `curl` transport cookie refresh (Linux Chromium):** Only when `pool.json` sets `transport_mode = "curl"`:
  - Never run `curl` cookie refresh while Chromium is open or `extension` mode is active.
  - Keep the backing browser profile closed (`~/.config/chromium/SingletonLock` absent) while `geminiweb2api` runs in `curl` mode so Google does not see two clients rotating `__Secure-1PSIDTS`.
  - Decrypt `.google.com` cookies (excluding `__Host-*`) with the `Chromium Safe Storage` key from GNOME Keyring (`secretstorage` + `cryptography`), stripping the 32-byte SHA-256 domain-hash prefix present in Chromium DB version `>= 24`.
  - Write `~/Projects/geminiweb2api/data/cookies.json` with `chmod 600`, then verify with `GEMINI_TRANSPORT=curl geminiweb2api doctor`.
