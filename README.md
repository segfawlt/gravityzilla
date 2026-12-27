# gravityzilla

Unified headless **Antigravity (`agy`) CLI/ACP harness** and **Pi (`pi`) ACP + TUI package** in a single repository.
Inspired by [claudzilla](https://github.com/HT0710/claudzilla).

> **Alpha:** Expect rough edges — personal Linux tooling (`x86_64`, `aarch64`) for the `agy` harness; the `pi/` package targets cross-platform Node `>= 22.23.5` and `@earendil-works/pi-coding-agent >= 1.10.0`.

---

## Install

### Option A — Full setup (`agy` harness + optional Pi package)

Clone once and run the interactive installer (checklist toggles `agy` plugins, RTK download, and `pi-setup`):

```bash
git clone https://github.com/segfawlt/gravityzilla.git ~/Projects/gravityzilla && ~/Projects/gravityzilla/install.sh
```

Or deploy non-interactively (core `agy` harness first, then Pi package):

```bash
~/Projects/gravityzilla/install.sh --yes
pi install ~/Projects/gravityzilla
```

### Option B — Pi package only (portable standalone)

If you only want the `agy acp` bridge, sidebars, session multiplexer, and TUI extensions on any machine with `pi` (`@earendil-works/pi-coding-agent`) and `agy`:

```bash
pi install git:github.com/segfawlt/gravityzilla
```

Inside `tmux`, enable CSI-u extended keys in `~/.tmux.conf` so `Alt+*` shortcuts work (and run `/sessions workspace setup` inside Pi to auto-restore multi-pane `tmux` layouts, sidebar chats, and unsent prompt drafts after `tmux kill-server`):

```tmux
set -g extended-keys on
set -g extended-keys-format csi-u
```

Full flags, target paths, RTK detection, and manual steps: [docs/INSTALL.md](./docs/INSTALL.md).

---

## Repository Layout

```text
gravityzilla/
├── package.json                 # Root Pi package manifest (@segfawlt/gravityzilla)
├── install.sh                   # Interactive/CLI installer for agy harness + optional pi-setup
├── config/
│   ├── GEMINI.md                # Global agent rules & git/verification contract
│   ├── mcp_config.json          # Base MCP config
│   ├── skills/                  # 24 portable cross-agent skills (linked into ~/.agents/skills/ and agy)
│   ├── agy-skills/              # 5 Antigravity-only skills (linked into ~/.gemini/{config,antigravity-cli}/skills/)
│   └── plugins/                 # Headless agy plugins: pstack, margin, memory, watchdog, diagnostics, rtk, stats, playwright
├── bin/                         # agy-pstack, agy-watch, agent-memory, agy-compound, agy-diagnostics, agy-stats, git-wt-sync
├── config-extra/                # agy-pstack, rtk, and agy-stats config templates
├── templates/                   # agy CLI settings.json template
└── pi/
    ├── pi-antigravity-cli-acp/  # Forked ACP bridge to `agy acp` (lazy connect, 5m idle disconnect, compact tools)
    ├── scripts/                 # Hermetic extension test runner + clean-room package smoke tests
    └── extensions/
        ├── _shared/             # Core Platform Layer: ACP bridge, split dock, footer slots, config/keymap, bins, models, shared brain worker
        ├── session-mux/         # Tmux-backed session multiplexer + left opened-sessions sidebar
        ├── margin-overview/     # Right-side Overview sidebar + live quota HUD
        ├── btw-chat/            # Read-only side chat over headless `agy`
        ├── model-effort/        # Unified model & thinking-level picker with visibility filters
        ├── agy-helpers/         # /pstack, /swarm, /boost, /teamwork aliases, auto-compact, lazy --agy-mode
        ├── details-dropdown/    # Collapsible <details> markdown blocks
        ├── dms-theme/           # Optional live DMS Matugen / Ghostty color sync
        ├── gemini-web/          # Optional local geminiweb2api proxy provider
        └── shared-memory.ts     # Async memory hook (auto-skips on ACP where agy handles memory)
```

---

## Layer 1 — Headless `agy` Harness

| Feature | Tool / Path | What it does |
| :--- | :--- | :--- |
| **Rules & Settings** | `config/GEMINI.md` | Pair-programming contract, `caveman lite` style, Git hygiene, safe `settings.json` template |
| **pstack Router** | `agy-pstack`, `config/plugins/pstack/` | `<15 ms` passive `/pstack [on\|off\|status\|lens\|<task>]` playbook & aspect-lens router + `poteto-agent` / `comment-sicko` subagents |
| **Margin Producer** | `config/plugins/margin/` | Headless `margin_intent` MCP tool + detached Flash topic/outcome workers writing `.system_generated/margin/*.json` |
| **Diagnostics** | `agy-diagnostics` | `<50 ms` post-edit syntax checks (`PreInvocation` ephemeral inject + `Stop` safety net) |
| **Memory** | `agent-memory` | 2-stage memory under `~/.agents/memories/` (`memory.db` FTS5 + `~280`-token `SessionStart`) |
| **Watchdog** | `agy-watch` | Loop circuit-breaker (`>=3` identical calls), `ABAB` oscillation, error thrash, hang cleanup |
| **RTK** | `rtk-safe-hook.py` | Reuses or downloads latest `rtk-ai/rtk` + Git/Shell safety gate (blocks `.env`, bad worktrees) |
| **Stats** *(opt-in)* | `agy-stats` | Zero-LLM `/stats` slash commands (`5h`, `today`, `days`, `quota`) + web dashboard (`:3872`) |
| **Playwright** *(opt-in)* | `config/plugins/playwright/` | On-demand browser audit MCP (disabled by default) |

### Skills

Portable cross-agent skills live in `config/skills/` and deploy into `~/.agents/skills/` (with per-skill symlinks into Antigravity). Antigravity-only orchestration skills (`run_workflow`, `update_steps`, custom `agy` subagents) live in `config/agy-skills/` and deploy only into `~/.gemini/{config,antigravity-cli}/skills/`.

| Group | Location | Skills | Purpose |
| :--- | :--- | :--- | :--- |
| **pstack (`agy`-only)** | `config/agy-skills/` | `pstack`, `interrogate`, `arena`, `fanout`, `no-comments` | Playbook router (23 playbooks, 24 principles, lens slots), execution-proven adversarial review, bakeoffs, slice/race fan-out, and cold comment/suppression sweeps |
| **Workflow & Catch-up** | `config/skills/` | `ketchup`, `recall`, `reflect`, `architect`, `benchmark-checklist`, `figure-it-out`, `how-why-teach`, `tdd`, `typescript-best-practices`, `verification-formal`, `writing-standards` | Context recall, skill reflection, hidden workflows, and `[lens:domain]` standards (`disable-slash-command: true` where passive) |
| **Learnings** | `config/skills/` | `compound`, `compound-refresh` | Capture durable fixes to `docs/learnings/`; prune dead/enforceable prose (`no-prose`) or promote 3x-hit lessons |
| **Worktrees** | `config/skills/` | `ship` (`git-wt-sync`) | Audit, ghost-conflict check, rebase/merge, test, prune, push |
| **Engineering & CLI** | `config/skills/` | `audit`, `blast-radius`, `correct`, `create-verification-skill`, `gemini-web`, `pr`, `review` | Deep audits, impact checks, pre-PR gates, tiered + lens-aware review, structural enforcement, and `geminiweb2api` CLI workflows |
| **Frontend UI** | `config/skills/` | `taste-skill`, `hallmark`, `ui-demo-prototype` | Anti-slop UI design, CDP visual inspection, multi-variant scratch port prototypes |

---

## Layer 2: Pure-Rust Hub & Custom TUI (`crates/`)

The Rust workspace replaces `InteractiveMode` and the `tmux` pool with three binaries: `agy-hub`, `agy-tui`, and `agy-remote`.
`agy-hub` runs as a single user daemon that multiplexes `agy acp` sessions over Unix and loopback sockets.

| Component | Path / Binary | Role |
| :--- | :--- | :--- |
| **Core Library** | `crates/agy-core` | Shared protocol types, state machines, quota parser, and `openat` `O_NOFOLLOW` file guards |
| **Session Daemon** | `agy-hub` | Manages ACP processes, session state, and socket listeners on `%t/agy/hub.sock` and `127.0.0.1:8788` |
| **Custom TUI** | `agy-tui` | Native Ratatui client with direct layout control, Telescope switcher, quota picker, and floating toasts |
| **Remote Exposure** | `agy-remote` | Exposes the loopback hub to Tailscale clients via `tailscale serve --https=9443` |

### Systemd Socket Activation

`install.sh` deploys `systemd/agy-hub.socket` and `systemd/agy-hub.service` to `~/.config/systemd/user/`.
Socket activation keeps idle RAM at `0 MB` until a client connects to `%t/agy/hub.sock` or `127.0.0.1:8788`.
Enable it manually on systemd hosts with:

```bash
systemctl --user daemon-reload && systemctl --user enable --now agy-hub.socket
```

### Keybindings

| Shortcut | Action |
| :--- | :--- |
| `Alt+S` | Open the prefix-sigil session switcher |
| `Alt+P` | Open the quota-aware model picker |
| `Alt+I` | Open the toast inbox |
| `Alt+A` | Accept the active permission toast action |
| `Alt+D` | Deny the active permission toast action |
| `Alt+Z` | Undo the active archive toast action |

### Verification

Run the Rust workspace tests from the repository root:

```bash
cargo test --workspace
```

---

## Legacy Layer 2: Pi Package (`pi/`)

| Extension / Module | Role | Default Shortcuts / Commands |
| :--- | :--- | :--- |
| `pi-antigravity-cli-acp` | Bridges Pi to `agy acp` with lazy startup, idle disconnect, and compact tool rendering | `/agy`, `--agy-mode`, `--agy-agent` |
| `_shared/` | Typed ACP state bridge, left/right split dock, composable footer, `pi-agy.json` config/keymap, deterministic `agy-brain` reader, shared worker | — |
| `session-mux` | Background `tmux` session pool, left sidebar, folder/session switcher, safe archive, workspace & draft restore | `Alt+S` switcher, `Alt+N` new chat, `Alt+X` close chat, `Alt+D` delete chat, `Alt+J`/`Alt+K` next/prev chat, `Alt+H` focus/open sidebar, `Alt+,` hide/show sidebar, `/sessions` (`/sessions workspace [setup\|save\|restore\|clear\|status]`) |
| `margin-overview` | Right Overview sidebar (Ask, Take, Plan, Subagents, Result, Used, Quota HUD) + Alt Leader Mode | `Alt+L` focus/open, `Alt+.` hide/show, `Alt+Space` / bare `Alt` leader, `/margin`, `/keys` |
| `btw-chat` | Read-only side chat without mutating main conversation state | `Alt+B`, `/btw` |
| `model-effort` | Unified model + thinking-level picker with configurable visibility | `Alt+P`, `Alt+[`, `Alt+]`, `Alt+M`, `/models`, `/effort` |
| `agy-helpers` | Workflow command aliases, deferred pre-prompt auto-compaction, lazy mode sync | `/swarm`, `/boost`, `/teamwork`, `/autocompact`, `/mode` |
| `details-dropdown` | Collapsible `<details>` blocks in chat output | `/details` |
| `dms-theme` | Optional live theme generator synced from DMS Matugen or Ghostty into `~/.pi/agent/themes/dms-matugen.json` | — |
| `gemini-web` | Provider integration for a local `geminiweb2api` server | `/gemini-web-config` |
| `shared-memory.ts` | Async memory context + `/memory` for direct Pi providers (no-op on ACP where `agy` handles memory) | `/memory` |

> **Alt Leader Mode in `tmux`:** Press `Alt+Space` (or run `/keys`) to open the one-shot leader overlay / `Keys` tab. Bare `Alt` taps work natively in Kitty-capable terminals; inside `tmux`, remap a tap-only Alt to `Alt+Space`:
> - **keyd:** `leftalt = overload(alt, M-space)`
> - **kanata:** `(tap-hold 180 180 M-spc lalt)`

---

## Requirements & Verification

- **Node.js:** `>= 22.23.5`
- **Python:** `>= 3.11` (for `agy` hooks and diagnostics)
- **Tools:** `git`, `curl`, `agy`, optional `@earendil-works/pi-coding-agent >= 1.10.0`, `tmux >= 3.2`, `sqlite3`

Run the full verification suite from repo root:

```bash
# Pi ACP bridge + all 10 extension suites + clean-room package smoke test
npm run check
npm test
npm run test:package

# Headless agy harness checks & unit suites
bash -n install.sh
./install.sh --status --json
node --test config/plugins/margin/tests/margin.test.mjs
python3 -m unittest discover -s config/plugins/diagnostics/tests -v
python3 -m unittest discover -s config/plugins/memory/tests -v
python3 -m unittest discover -s config/plugins/watchdog/tests -v
```
