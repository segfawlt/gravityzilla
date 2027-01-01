# Gravityzilla Repository Rules (`AGENTS.md`)

Monorepo unifying the headless `agy` CLI/ACP harness (`config/`, `bin/`, `install.sh`), the Rust multi-client daemon and TUI (`crates/agy-protocol`, `crates/agy-core`, `crates/agy-hub`, `crates/agy-tui`, `crates/agy-ctl`), and local Pi packages (`pi/`, git-excluded where local).

## Architectural & Safety Boundaries

- **Default UI Target:** Unqualified UI/TUI/frontend requests target `crates/agy-tui` (Ratatui terminal app, plus `agy-hub`/`agy-protocol` when wire/state changes are needed); skip web-prototype workflows and use `.agents/skills/tui-demo-prototype/SKILL.md` for interactive tmux demos. Only touch local `pi/` or `config/plugins/stats` when explicitly named.
- **Worktree Isolation:** Develop non-trivial changes inside `.worktrees/<slug>` (`git checkout -b wt/<slug>`). Never blind-stage (`git add -A`).
- **Live Daemon Safety:** Never rebuild, restart, or bounce the user's running `agy-hub.service` / `agy-hub.socket` during commits or verification unless explicitly asked. Run live E2E checks in isolated directories overriding `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, `XDG_DATA_HOME`, `PI_CODING_AGENT_DIR`, and `AGY_HUB_URL`.
- **Frontend Disk Boundary:** Frontend clients (`agy-tui`, local `pi/`) must never import `config/plugins/*` code directly; communicate solely via runtime disk artifacts (`.system_generated/margin/{intent,topics,outcome,pstack}.json`, diagnostics) and `agy_protocol` DTOs.
- **TUI Startup & Models:** In `agy-tui`, `TerminalGuard::enter()` and `app.set_kitty_enhanced(...)` must run before `crossterm::event::read()`. Non-reasoning Orchestrator models have empty `supported_efforts` and omit effort labels.
- **Installer Safety:** Never run `./install.sh` against real `$HOME` from inside a temporary `.worktrees/<slug>` directory (symlinks would point to the worktree); verify `install.sh` against a temporary `HOME` sandbox.
- **Learnings:** Check `docs/learnings/README.md` before touching hooks, `agy-pstack` locking, `DiskCache` fingerprinting, Margin parsing, or `agy-hub` session lifecycle. `compound` runs via `~/.gemini/config/plugins/compound` (`Stop` hook) and `agy-compound`.

## Verification Commands

- **Rust workspace:** `cargo clippy --workspace --all-targets -- -D warnings && env -u NO_COLOR -u AGY_NO_BG TERM=xterm-256color cargo test --workspace --quiet`
- **Harness & plugins:** `bash -n install.sh && node --test config/plugins/margin/tests/*.test.mjs`
- **Python unit suites:** `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s config/plugins/pstack/tests -v` (plus `diagnostics`, `rtk`, and `stats` test suites when touched)
