---
name: tui-demo-prototype
description: Build and verify interactive agy-tui prototypes in isolated tmux sessions using tui_kit.py or an isolated mock hub. Trigger on tmux/TUI demo requests, layout comparisons, or visual widget previews in this repository.
---

# Interactive TUI demo prototyping (`tui-demo-prototype`)

Build throwaway `agy-tui` demos inside `<artifactDir>/scratch/<slug>/` without mutating repository files until the user approves the design.

## 1. Pick the prototype track

- **Track A — Python `tui_kit.py` mockup:** Use for new layouts, highlight styles, board density comparisons, or keybinding experiments. Never edit `crates/agy-tui` during design exploration.
- **Track B — Isolated mock HTTP+SSE hub + real `agy-tui` binary:** Use when previewing tweaks to an existing Ratatui widget (for example Question Dock spacing or modal copy). Override `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, `XDG_DATA_HOME`, `PI_CODING_AGENT_DIR`, and `AGY_HUB_URL`. Never rebuild, stop, or bounce the live `agy-hub.service` or `agy-hub.socket`.

## 2. Use `scripts/tui_kit.py` (Track A)

Import the stdlib kit directly from this skill directory:

```python
import sys
from pathlib import Path

sys.path.insert(0, str(Path("/home/domixi/Projects/gravityzilla/.agents/skills/tui-demo-prototype/scripts")))
from tui_kit import Screen, contrast_fg, dump_frame, load_palette, mix_rgb, run_tui, truncate_width
```

If running inside a worktree where this skill lives, point `sys.path` to that worktree's `.agents/skills/tui-demo-prototype/scripts`.

Public API:
- **Palette:** `load_palette(*, env=None, mode_override=None)`, `FALLBACK_PALETTE`, `hex_to_rgb`, `mix_rgb`, `luminance`, `contrast_fg`. Reads `$XDG_CACHE_HOME/dms/dms-colors.json` and DankMaterialShell candidates by newest mtime (never `$XDG_STATE_HOME/dms/dms-colors.json`), falls back through Ghostty `config`/themes, then `FALLBACK_PALETTE`.
- **Width-safe text:** `char_width`, `text_width`, `truncate_width`. Preserves combining marks and wide glyphs.
- **Cell canvas:** `Screen(width, height, fg, bg)` with `set_cell`, `fill_rect`, `put_text`, `draw_hline`, `draw_vline`, `to_plain`, and `to_ansi`. Every line emits explicit truecolor SGR (`\x1b[0;...;38;2;...;48;2;...m`) and ends with `\x1b[0m`.
- **Input:** `read_key(fd, timeout=0.25)` and `parse_key_bytes(data)`. Decodes UTF-8, `Esc` vs `Alt+<ch>`, CSI/SS3 arrows, CSI-u, `Ctrl+Backspace`, and `Tab`/`BackTab`.
- **Rendering & loop:** `dump_frame(render_fn, width, height, *, fg, bg, ansi=False)` and `run_tui(render_fn, on_key_fn, *, fg, bg, tick_s=None, on_tick_fn=None)`. Restores `termios`, screen buffer, and signal handlers on exit.

Always add a `--dump WxH` CLI flag (using `dump_frame`) so you can inspect text layout before starting tmux.

## 3. Fixtures and variant switching

- Ship at least 3 contrasting fixtures: **heavy/busy**, **quiet/clean**, and **narrow/overflow**.
- Put competing layout or highlight options behind a single keypress switcher (`1`/`2`/`3` or `Tab`).
- Drive every surface, rule, and accent from `load_palette()` rather than hardcoded RGB tuples.
- Keep spinners (`⠋`) and wide glyphs (`漢字`) intact; do not replace them with ASCII fallbacks.

## 4. Tmux launch, persistence, and collision safety

1. Check active sessions first: `tmux list-sessions 2>&1 || true`.
2. Pick a unique session name: `demo-<slug>` (never reuse generic names like `board-demo`).
3. Never kill, resize, or send keys to sessions belonging to other chats or the user.
4. Set `TERM=xterm-256color COLORTERM=truecolor` and enable truecolor in tmux (`terminal-features` / `terminal-overrides`) when spawning the session.
5. When starting a fresh tmux server (no prior sessions), launch it detached with `IsDaemon: true` so the harness does not reap it between turns, then confirm it appears in `tmux list-sessions`.

## 5. Mandatory verification before handoff

Run these checks on your script and session before giving the user `tmux attach -t demo-<slug>`:

1. Syntax check: `PYTHONDONTWRITEBYTECODE=1 python3 -m py_compile <demo.py>`.
2. Headless layout dumps: run `--dump 150x38` and `--dump 90x24` and inspect alignment and truncation.
3. Truecolor and bleed check: `rtk bypass tmux capture-pane -t demo-<slug> -p -e` and verify `38;2;`/`48;2;` escapes plus clean per-line background fill.
4. Interactive check: send keys across variants/toggles with `tmux send-keys -t demo-<slug>` and inspect `capture-pane -p`.
5. Resize check: test a narrow/short pane with `tmux resize-window -t demo-<slug> -x 80 -y 18`, inspect clipping, then resize back to the default size (for example `150x38`).

## 6. Cleanup

When transitioning from prototype to production code, kill only your own `demo-<slug>` session (`tmux kill-session -t demo-<slug> 2>/dev/null || true`).
