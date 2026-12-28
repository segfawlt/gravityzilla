# gravityzilla

Headless **Antigravity (`agy`) CLI/ACP harness**, **pure-Rust multi-client daemon and TUI (`crates/`)**, and portable **Pi (`pi`) ACP + TUI package** in a single repository.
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
├── Cargo.toml                   # Rust workspace manifest (edition 2024, 5 crates)
├── package.json                 # Root Pi package manifest & unified verify scripts
├── install.sh                   # Interactive/CLI installer for agy harness, Rust binaries, & optional pi-setup
├── systemd/                     # Socket-activated user units: agy-hub.socket, agy-hub.service
├── crates/
│   ├── agy-protocol/            # Pure serde wire DTOs and triage schemas (zero runtime deps)
│   ├── agy-core/                # Shared config, model catalog, margin reader, quota parser, file guards
│   ├── agy-hub/                 # Session daemon (agy-hub) and Tailscale helper (agy-remote)
│   ├── agy-tui/                 # Native Ratatui client (agy-tui) talking to agy-hub over sockets
│   └── agy-ctl/                 # Scoped peer CLI and stdio MCP server (agy-ctl)
├── config/
│   ├── GEMINI.md                # Global agent rules & git/verification contract
│   ├── mcp_config.json          # Base MCP config
│   ├── skills/                  # 24 portable cross-agent skills (23 core + ship; linked into ~/.agents/skills/ and agy)
│   ├── agy-skills/              # 5 Antigravity-only skills (linked into ~/.gemini/{config,antigravity-cli}/skills/)
│   └── plugins/                 # Headless agy plugins: pstack, margin, memory, watchdog, diagnostics, rtk, stats, playwright, agy-ctl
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

## Layers 2–4: Pure-Rust Hub, Custom TUI & Peer Control (`crates/`)

The Rust workspace builds four binaries (`agy-hub`, `agy-tui`, `agy-remote`, `agy-ctl`) across five crates.
`agy-hub` multiplexes `agy acp` sessions over Unix and loopback sockets with triage state, windowed transcript pagination, live read-only multi-turn `/btw` side chats, and remote `:8788` web-chat filtering.

| Component | Path / Binary | Role |
| :--- | :--- | :--- |
| **Wire Protocol** | `crates/agy-protocol` | Pure `serde` DTOs, SSE event payloads, and triage schemas with zero async runtime deps |
| **Core Library** | `crates/agy-core` | Config paths, model catalog, margin parser, quota formatter, and `openat` `O_NOFOLLOW` file guards |
| **Session Daemon** | `crates/agy-hub` (`agy-hub`) | Coordinator, routers, stores, live `/btw` runner, and listeners on `%t/agy/hub.sock`, `%t/agy/peers.sock`, and `127.0.0.1:8788` |
| **Custom TUI** | `crates/agy-tui` (`agy-tui`) | Native Ratatui client with queries, input handlers, reducers, modal views, switcher, quota picker, and toasts |
| **Peer CLI / MCP** | `crates/agy-ctl` (`agy-ctl`) | Scoped peer-session inspection and organizer triage CLI/stdio MCP client over `peers.sock` |
| **Remote Helper** | `crates/agy-hub` (`agy-remote`) | Non-blocking Tailscale helper (`on`, `fg`, `off`, `status [--json]`) forwarding HTTPS `:9443` to `127.0.0.1:8788` |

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
- **Rust:** `>= 1.85` (Rust 2024 edition, `cargo` and `clippy` for `crates/`)
- **Tools:** `git`, `curl`, `agy`, optional `@earendil-works/pi-coding-agent >= 1.10.0`, `tmux >= 3.2`, `sqlite3`

Run the full monorepo verification suite from repo root:

```bash
# Single command: Biome/tsc, Pi ACP + extension tests, all 6 harness suites, clippy + Rust tests
npm run verify

# Or run individual checks
npm run check
npm test
npm run test:package
npm run test:harness
npm run test:rust

# Installer drift check
./install.sh --status --json
```
