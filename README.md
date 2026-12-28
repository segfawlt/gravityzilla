# gravityzilla

Headless **Antigravity (`agy`) CLI/ACP harness** and **pure-Rust multi-client daemon and TUI (`crates/`)** in a single repository.
Inspired by [claudzilla](https://github.com/HT0710/claudzilla).

> **Alpha:** Expect rough edges — personal Linux tooling (`x86_64`, `aarch64`) for the `agy` harness and Rust workspace.

---

## Install

Clone once and run the interactive installer (checklist toggles `agy` plugins, RTK download, and the Rust `agy-tui` suite):

```bash
git clone https://github.com/segfawlt/gravityzilla.git ~/Projects/gravityzilla && ~/Projects/gravityzilla/install.sh
```

Or deploy non-interactively:

```bash
~/Projects/gravityzilla/install.sh --yes
```

Full flags, target paths, RTK detection, and manual steps: [docs/INSTALL.md](./docs/INSTALL.md).

---

## Repository Layout

```text
gravityzilla/
├── Cargo.toml                   # Rust workspace manifest (edition 2024, 5 crates)
├── install.sh                   # Interactive/CLI installer for agy harness and Rust binaries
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
│   ├── skills/                  # 30 portable cross-agent skills (29 core + ship; linked into ~/.agents/skills/ and agy)
│   ├── agy-skills/              # 5 Antigravity-only skills (linked into ~/.gemini/{config,antigravity-cli}/skills/)
│   └── plugins/                 # Headless agy plugins: pstack, margin, memory, watchdog, diagnostics, rtk, stats, playwright, agy-ctl
├── bin/                         # agy-pstack, agy-watch, agent-memory, agy-compound, agy-diagnostics, agy-stats, git-wt-sync
├── config-extra/                # agy-pstack, rtk, and agy-stats config templates
└── templates/                   # agy CLI settings.json template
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
| **Review Lenses (`[lens:review]`)** | `config/skills/` | `lens-concurrency-consistency`, `lens-auth-security`, `lens-data-storage`, `lens-resilience-ops`, `lens-architecture-contracts`, `lens-ui-a11y-i18n` | Orthogonal Candidate-Ledger defect checklists (`disable-slash-command: true`, auto-attached across `/pstack`, `/audit`, `/review`, and `/interrogate`) |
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

## Requirements & Verification

- **Node.js:** `>= 22.23.5` (for Margin MCP and workers)
- **Python:** `>= 3.11` (for `agy` hooks and diagnostics)
- **Rust:** `>= 1.85` (Rust 2024 edition, `cargo` and `clippy` for `crates/`)
- **Tools:** `git`, `curl`, `agy`, `sqlite3`

Run the verification suite from the repo root:

```bash
# Rust workspace
cargo clippy --workspace --all-targets -- -D warnings
TERM=xterm-256color cargo test --workspace --quiet

# Headless agy harness checks & unit suites
bash -n install.sh
./install.sh --status --json
node --test config/plugins/margin/tests/*.test.mjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/diagnostics/tests -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/memory/tests -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/watchdog/tests -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/rtk/tests -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/stats/tests -v
```
