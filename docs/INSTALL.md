# Installation & Reference

`install.sh` (Linux) deploys selectable headless `gravityzilla` components non-destructively, with live host detection, per-skill linking, **zero** shell rc edits (`~/.bashrc`, `~/.zshrc`, `fish` untouched), and an optional step to install this repository's Pi package (`pi/`) into Pi.

---

## Modes & Flags (`install.sh`)

| Flag | Mode / Effect |
| :--- | :--- |
| `./install.sh` | Interactive TTY checklist when run in a terminal (auto non-interactive in pipes/agents) |
| `-y`, `--yes`, `--non-interactive` | Skip prompts and install default core CLI/ACP components non-interactively |
| `-i`, `--interactive` | Force interactive TTY checklist showing installed state & `(detected: ...)` probes |
| `--only <csv>` | Act only on listed components (`rules,margin,diagnostics,...`; implies `-y` unless `-i`) |
| `--skip <csv>` | Exclude listed components from default selection (implies `-y` unless `-i`) |
| `--list` | Print component inventory, selection state, and host probes (`--json` supported) |
| `--status` | Audit deployed links/copies for drift (`--json` supported) |
| `--symlink` | (Default) Symlink repo files so `git pull` updates live |
| `--copy` | Copy files instead of symlinking (tracked in `~/.local/share/gravityzilla/manifest.txt`) |
| `--download-rtk` | Force-allow downloading newest `rtk-ai/rtk` when missing/incompatible |
| `--no-download-rtk` | Never download `rtk`; reuse external binary or run safety-gate-only |
| `--uninstall` | Remove managed symlinks, wrappers, and `--copy` manifest files (keeps local configs/data) |
| `-f`, `--force` | Back up (`*.bak.<timestamp>`) and replace conflicting targets |

---

## Toggleable Components

| Component | Default | Installs |
| :--- | :--- | :--- |
| `rules` | On | `GEMINI.md`, `mcp_config.json`, `config.json`, `settings.json` |
| `skills` | On | 23 core portable `config/skills/*` under `~/.agents/skills/` (per-skill link/copy into `agy`; preserves user skills) |
| `pstack` | On | `pstack` plugin + `agy-pstack` + 5 `agy`-only `config/agy-skills/*` + `poteto-agent` / `comment-sicko` / `poteto` agents + `config.json` |
| `ship` | On | `ship` skill + `~/.local/bin/git-wt-sync` |
| `margin` | On | Headless `margin_intent` MCP + detached topic/outcome workers |
| `diagnostics` | On | `diagnostics` plugin + `agy-diagnostics` |
| `watchdog` | On | `watchdog` plugin + `agy-watch` |
| `memory` | On | `memory` plugin + `agent-memory` + `agy-compound` |
| `rtk` | On | `rtk` plugin + `config.toml`/`filters.toml` + external/latest `rtk` |
| `stats` | Opt-in | `stats` plugin + `agy-stats` + `config.json` |
| `playwright` | Opt-in | `playwright` plugin (disabled by default in `config.json`) |
| `agy-tui` | On | Builds and links `agy-hub`, `agy-tui`, `agy-remote`, `agy-ctl`, `agy-ctl` plugin, and `systemd` user socket units |
| `pi-setup` | Opt-in | Installs this repository's Pi package (`pi install <repo>` / `git:github.com/segfawlt/gravityzilla`) |

---

## Target Paths

| Target Path | Deployment | Notes |
| :--- | :--- | :--- |
| `~/.local/bin/` | Symlink or copy | Helper CLIs (`agy-pstack`, `agy-watch`, `agy-diagnostics`, `agent-memory`, `agy-compound`, `git-wt-sync`, optional `agy-stats`) and Rust binaries (`agy-hub`, `agy-tui`, `agy-remote`, `agy-ctl`) |
| `~/.config/systemd/user/` | Symlink or copy | `agy-hub.socket` and `agy-hub.service` user activation units |
| `~/.local/share/gravityzilla/` | Copy (`--copy` mode) | `manifest.txt` |
| `~/.agents/skills/<skill>` | Per-skill link or copy | Preserves user-local skills inside `~/.agents/skills/` |
| `~/.gemini/config/GEMINI.md` | Symlink or copy | Global rules |
| `~/.gemini/config/mcp_config.json` | Copied once (`0600`) | Default MCP servers (`drawio`, disabled by default) |
| `~/.gemini/config/config.json` | Copied once | Local mutable plugin toggle state |
| `~/.gemini/config/agents/<name>.md` | Symlink or copy | Custom `pstack` agents (`poteto-agent`, `comment-sicko`, `poteto`) |
| `~/.gemini/config/plugins/<name>` | Per-plugin link or copy | Preserves Marketplace plugins |
| `~/.gemini/config/skills/<skill>`, `~/.gemini/antigravity-cli/skills/<skill>` | Real per-skill dir | Symlinks to portable `~/.agents/skills/*` plus 5 `agy`-only `config/agy-skills/*` |
| `~/.gemini/antigravity-cli/settings.json` | Generated once | Templated with `$HOME` |
| `~/.config/agy-pstack/config.json` | Copied once | Passive `/pstack` default and pinned aspect lenses |
| `~/.config/agy-stats/config.json` | Copied once | `keys/` is never deployed |
| `~/.config/rtk/{config.toml,filters.toml}` | Copied once | Preserves existing configs from other harnesses |
| `~/.agents/{memories,compound,diagnostics,watchdog}/` | Local runtime dirs | Never removed by `--uninstall` |

---

## Two-Step Setup Flow (`agy` + optional Pi)

1. **Install `gravityzilla`:** Run `./install.sh` (or `./install.sh --yes` for the core CLI/ACP components).
2. **Optional Pi TUI & `agy acp` package:** Either toggle `pi-setup` in the interactive installer, or run:

```bash
pi install ~/Projects/gravityzilla   # or: pi install git:github.com/segfawlt/gravityzilla
```

If you use `session-mux` inside `tmux`, add `set -g extended-keys on` and `set -g extended-keys-format csi-u` to `~/.tmux.conf` so `Alt+*` shortcuts work cleanly.

To restore multi-window/multi-split `tmux` layouts, open sidebar chats (lazy-waking background tabs on first switch), and unsent chat prompt drafts after `tmux kill-server`, run `/sessions workspace setup` inside Pi (or `node pi/extensions/session-mux/tmux-workspace.mjs setup`). Manage snapshots with `/sessions workspace [save|restore|clear|status]`.

---

## RTK Auto-Detection & Latest Download

When `rtk` is enabled, `install.sh` and `rtk-safe-hook.py` probe for an existing binary in order:

1. `$RTK_BIN`
2. `PATH`
3. `~/.cargo/bin/rtk`
4. `/opt/homebrew/bin/rtk` and `/home/linuxbrew/.linuxbrew/bin/rtk`
5. `/usr/local/bin/rtk`
6. `~/.local/share/mise/shims/rtk`, `~/.asdf/shims/rtk`, `~/.nix-profile/bin/rtk`
7. `~/.local/bin/rtk`

Each candidate is verified with `<bin> hook antigravity --help`:

- **Compatible external `rtk` found:** Reused in place; existing `~/.config/rtk/` configs stay untouched.
- **Missing or incompatible:** In non-interactive mode (unless `--no-download-rtk`), downloads the latest SHA-256-verified Linux release (`x86_64` or `aarch64`) from `rtk-ai/rtk` into `~/.local/bin/rtk`. In `--interactive`, prompts `[Y/n]` first.
- **Offline / skipped fallback:** `rtk-safe-hook.py` continues enforcing the Git/Shell safety guard and strips `rtk bypass` prefixes cleanly without compressing output.

> **Do not run `cargo install rtk`:** crates.io `rtk` is an unrelated crate (*Rust Type Kit*). To build from source, use `cargo install --git https://github.com/rtk-ai/rtk --branch master rtk` or install via `brew install rtk-ai/tap/rtk`.

---

## Host Requirements & Optional Tools

| Tool | Used by | Purpose |
| :--- | :--- | :--- |
| `python3` (`>= 3.11`) | `agy-pstack`, `agy-diagnostics`, `agy-watch`, `agy-stats`, `agent-memory`, `agy-compound` | Core hooks & TOML diagnostics (`tomllib` degrades on `< 3.11`) |
| `rustc` / `cargo` (`>= 1.85`) | `agy-tui` component (`crates/`) | Builds Rust 2024 release binaries (`agy-hub`, `agy-tui`, `agy-remote`, `agy-ctl`) |
| `node` (`>= 22.13`) | `margin`, UI skills | `margin_intent` MCP server & background topic/outcome workers |
| `git`, `curl`, `agy` | Installer, `ship`, `agy-watch`, `agent-memory`, `agy-compound` | Git guards, RTK download, background workers |
| `sqlite3` | `margin` (`agy-worker.mjs`) | Cleans ephemeral worker DB rows |
| `npx` | `drawio`, `playwright`, `create-verification-skill` | Launches MCP / Playwright packages |
| `bun`, `ruff`, `shellcheck`, `gofmt`, `PyYAML` | `agy-diagnostics` | Fast TS/JS/JSONC/YAML/Lint checks |
| `chromium` / `google-chrome` | `playwright`, `taste-skill`, `hallmark`, `ui-demo-prototype` | Headless screenshots & CDP checks |

---

## For AI Agents & Manual Installation

### Agent Automation Flow (Recommended)

In non-TTY agent shells, `./install.sh` runs non-interactively by default and emits machine-readable JSON on `--list` / `--status`:

```bash
# 1. Inspect host probes, RTK state, and existing install drift risk
./install.sh --list --json

# 2. Deploy core headless components non-interactively (or pass --only / --skip)
./install.sh --yes

# 3. Verify zero drift and inspect detected RTK binary
./install.sh --status --json
```

Useful agent flags: `--copy` (tracked copies via `~/.local/share/gravityzilla/manifest.txt`), `--download-rtk` / `--no-download-rtk`, `--skip <csv>`, `--force` (backs up conflicts to `*.bak.<timestamp>`). Never run `./install.sh -i` inside a non-TTY subprocess.

---

## Verification

```bash
python3 -m py_compile ~/.local/bin/{agy-pstack,agy-compound,agy-diagnostics,agy-watch,agent-memory} ~/.gemini/config/plugins/pstack/scripts/pstack-hook.py ~/.gemini/config/plugins/rtk/scripts/rtk-safe-hook.py
node --test config/plugins/margin/tests/margin.test.mjs
"$REPO/install.sh" --status --json
```
