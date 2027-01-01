"""Stdlib helper kit for interactive agy-tui tmux prototypes."""

from __future__ import annotations

import json
import math
import os
import select
import shutil
import signal
import sys
import termios
import time
import tty
import unicodedata
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path

RGB = tuple[int, int, int]

_REQUIRED_DMS_KEYS = (
    "surface",
    "surface_container_low",
    "surface_container",
    "surface_container_high",
    "surface_container_highest",
    "on_surface",
    "on_surface_variant",
    "outline",
    "outline_variant",
    "primary",
    "secondary",
    "tertiary",
    "error",
)

_GHOSTTY_SYSTEM_THEME_DIRS = (
    Path("/usr/local/share/ghostty/themes"),
    Path("/usr/share/ghostty/themes"),
)


def hex_to_rgb(raw: str) -> RGB | None:
    s = raw.strip().removeprefix("#")
    if not s.isascii():
        return None
    try:
        if len(s) == 6:
            return (int(s[0:2], 16), int(s[2:4], 16), int(s[4:6], 16))
        if len(s) == 3:
            return (int(s[0], 16) * 17, int(s[1], 16) * 17, int(s[2], 16) * 17)
    except ValueError:
        return None
    return None


def mix_rgb(a: RGB, b: RGB, weight: float) -> RGB:
    w = max(0.0, min(1.0, weight)) if math.isfinite(weight) else 0.0
    inv = 1.0 - w
    return (
        max(0, min(255, round(a[0] * inv + b[0] * w))),
        max(0, min(255, round(a[1] * inv + b[1] * w))),
        max(0, min(255, round(a[2] * inv + b[2] * w))),
    )


def luminance(c: RGB) -> float:
    return 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]


def contrast_fg(bg: RGB) -> RGB:
    return (0x0C, 0x0E, 0x12) if luminance(bg) >= 128.0 else (0xF8, 0xF7, 0xFD)


def _make_fallback_palette() -> dict[str, RGB]:
    modal_bg = (15, 17, 23)
    accent_primary = (108, 168, 255)
    alert_red = (248, 113, 113)
    alert_amber = (251, 191, 36)
    alert_green = (74, 222, 128)
    return {
        "canvas_bg": (11, 12, 15),
        "modal_bg": modal_bg,
        "selected_bg": (20, 29, 43),
        "toast_bg": (24, 34, 52),
        "user_msg_bg": (17, 20, 28),
        "focus_tint_bg": mix_rgb(modal_bg, accent_primary, 0.16),
        "rule_fg": (36, 41, 54),
        "focus_rule_fg": accent_primary,
        "accent_primary": accent_primary,
        "accent_secondary": (183, 148, 244),
        "accent_tertiary": (183, 148, 244),
        "text_primary": (226, 232, 240),
        "text_muted": (124, 133, 152),
        "text_faint": (86, 94, 112),
        "alert_red": alert_red,
        "alert_amber": alert_amber,
        "alert_green": alert_green,
        "tint_warning_bg": mix_rgb(modal_bg, alert_amber, 0.18),
        "tint_success_bg": mix_rgb(modal_bg, alert_green, 0.18),
        "tint_error_bg": mix_rgb(modal_bg, alert_red, 0.18),
    }


FALLBACK_PALETTE: dict[str, RGB] = _make_fallback_palette()


def _abs_env_path(env: Mapping[str, str], key: str, default: Path) -> Path:
    val = env.get(key, "")
    if val and os.path.isabs(val):
        return Path(val)
    return default


def _build_surface_ramp(bg: RGB, is_dark: bool) -> list[RGB]:
    lum = luminance(bg)
    ramp = [bg] * 13
    for k in range(1, 13):
        f = k / 12.0
        if is_dark and lum < 10.0:
            m = max(0, min(255, int(f * 0.4 * 255.0)))
            ramp[k] = (m, m, m)
        elif not is_dark and lum > 245.0:
            m = max(0, min(255, int(255.0 - f * 0.4 * 255.0)))
            ramp[k] = (m, m, m)
        else:
            target = lum + (255.0 - lum) * f * 0.4 if is_dark else lum * (1.0 - f * 0.4)
            factor = target / lum
            ramp[k] = (
                max(0, min(255, int(bg[0] * factor))),
                max(0, min(255, int(bg[1] * factor))),
                max(0, min(255, int(bg[2] * factor))),
            )
    return ramp


def _fill_missing_ansi(is_dark: bool, ansi: list[RGB | None]) -> list[RGB | None]:
    defaults = (
        [(248, 113, 113), (74, 222, 128), (251, 191, 36), (108, 168, 255), (183, 148, 244), (108, 168, 255)]
        if is_dark
        else [(220, 38, 38), (22, 163, 74), (217, 119, 6), (37, 99, 235), (124, 58, 237), (2, 132, 199)]
    )
    out = list(ansi)
    for idx, color in enumerate(defaults, start=1):
        if out[idx] is None:
            out[idx] = color
    return out


def _palette_from_tokens(mode: str, colors: Mapping[str, RGB], ansi: Mapping[int, RGB]) -> dict[str, RGB]:
    sc_low = colors["surface_container_low"]
    sc = colors["surface_container"]
    sc_high = colors["surface_container_high"]
    sc_highest = colors["surface_container_highest"]
    primary = colors["primary"]
    modal_bg = sc if sc != sc_high else sc_low
    toast_bg = sc_highest if sc_highest != sc_high else mix_rgb(sc_high, primary, 0.14)
    tint_w = 0.18 if mode == "dark" else 0.12
    focus_w = 0.16 if mode == "dark" else 0.14
    return {
        "canvas_bg": colors["surface"],
        "modal_bg": modal_bg,
        "selected_bg": sc_high,
        "toast_bg": toast_bg,
        "user_msg_bg": modal_bg,
        "focus_tint_bg": mix_rgb(modal_bg, primary, focus_w),
        "rule_fg": colors["outline_variant"],
        "focus_rule_fg": primary,
        "accent_primary": primary,
        "accent_secondary": ansi[4],
        "accent_tertiary": colors["tertiary"],
        "text_primary": colors["on_surface"],
        "text_muted": colors["on_surface_variant"],
        "text_faint": colors["outline"],
        "alert_red": ansi[1],
        "alert_amber": ansi[3],
        "alert_green": ansi[2],
        "tint_warning_bg": mix_rgb(modal_bg, ansi[3], tint_w),
        "tint_success_bg": mix_rgb(modal_bg, ansi[2], tint_w),
        "tint_error_bg": mix_rgb(modal_bg, ansi[1], tint_w),
    }


def _parse_dms_json(path: Path, mode_override: str | None) -> dict[str, RGB] | None:
    try:
        root = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(root, dict):
        return None
    raw_mode = mode_override if mode_override is not None else root.get("mode", "dark")
    mode = str(raw_mode).strip().lower()
    if mode not in ("dark", "light"):
        mode = "dark"
    colors_root = root.get("colors")
    dank16 = root.get("dank16")
    if not isinstance(colors_root, dict) or not isinstance(dank16, dict):
        return None
    mode_colors = colors_root.get(mode)
    if not isinstance(mode_colors, dict):
        return None
    colors: dict[str, RGB] = {}
    for key in _REQUIRED_DMS_KEYS:
        val = mode_colors.get(key)
        parsed = hex_to_rgb(val) if isinstance(val, str) else None
        if parsed is None:
            return None
        colors[key] = parsed
    ansi: dict[int, RGB] = {}
    for idx in range(1, 7):
        entry = dank16.get(f"color{idx}")
        if isinstance(entry, str):
            raw_hex = entry
        elif isinstance(entry, dict):
            raw_hex = entry.get(mode) or entry.get("default")
        else:
            return None
        parsed = hex_to_rgb(raw_hex) if isinstance(raw_hex, str) else None
        if parsed is None:
            return None
        ansi[idx] = parsed
    return _palette_from_tokens(mode, colors, ansi)


def _strip_quotes(raw: str) -> str:
    s = raw.strip()
    if len(s) >= 2 and s[0] == s[-1] and s[0] in ("'", '"'):
        return s[1:-1]
    return s


def _parse_partial_ghostty(raw: str) -> tuple[str | None, RGB | None, RGB | None, list[RGB | None]]:
    theme: str | None = None
    bg: RGB | None = None
    fg: RGB | None = None
    ansi: list[RGB | None] = [None] * 8
    for line in raw.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        key, val = stripped.split("=", 1)
        key = key.strip()
        val = _strip_quotes(val)
        if key == "theme":
            theme = val or None
        elif key == "background":
            bg = hex_to_rgb(val)
        elif key == "foreground":
            fg = hex_to_rgb(val)
        elif key == "palette" and "=" in val:
            idx_str, hex_str = val.split("=", 1)
            try:
                idx = int(idx_str.strip())
            except ValueError:
                continue
            if 0 <= idx < 8:
                ansi[idx] = hex_to_rgb(hex_str)
    return theme, bg, fg, ansi


def _select_ghostty_theme(raw_theme: str, mode_override: str | None) -> str | None:
    dark_name = light_name = None
    conditional = False
    for part in raw_theme.split(","):
        item = part.strip()
        if item.startswith("dark:"):
            conditional = True
            dark_name = item[5:].strip() or dark_name
        elif item.startswith("light:"):
            conditional = True
            light_name = item[6:].strip() or light_name
    if not conditional:
        return raw_theme.strip() or None
    pref = mode_override if mode_override in ("dark", "light") else "dark"
    return (dark_name or light_name) if pref == "dark" else (light_name or dark_name)


def _resolve_ghostty_theme_path(name: str, search_dirs: list[Path]) -> Path | None:
    if not name or "\x00" in name or ".." in Path(name).parts:
        return None
    candidates = [Path(name)] if os.path.isabs(name) else [d / name for d in search_dirs]
    for cand in candidates:
        try:
            if cand.is_file():
                return cand
        except OSError:
            continue
    return None


def _palette_from_ghostty(bg: RGB, fg: RGB, ansi_raw: list[RGB | None]) -> dict[str, RGB]:
    is_dark = luminance(bg) <= 127.5
    mode = "dark" if is_dark else "light"
    ramp = _build_surface_ramp(bg, is_dark)
    filled = _fill_missing_ansi(is_dark, ansi_raw)
    ansi = {idx: filled[idx] for idx in range(1, 7) if filled[idx] is not None}
    colors = {
        "surface": ramp[0],
        "surface_container_low": ramp[1],
        "surface_container": ramp[2],
        "surface_container_high": ramp[3],
        "surface_container_highest": ramp[4],
        "on_surface": fg,
        "on_surface_variant": mix_rgb(fg, bg, 0.32),
        "outline": ramp[7],
        "outline_variant": ramp[6],
        "primary": ansi[6],
        "secondary": ansi[4],
        "tertiary": ansi[5],
        "error": ansi[1],
    }
    return _palette_from_tokens(mode, colors, ansi)


def _load_ghostty_palette(xdg_config: Path, xdg_data: Path, mode_override: str | None) -> dict[str, RGB] | None:
    search_dirs = [
        xdg_config / "ghostty/themes",
        xdg_data / "ghostty/themes",
        *_GHOSTTY_SYSTEM_THEME_DIRS,
    ]
    config_path = xdg_config / "ghostty/config"
    if config_path.is_file():
        try:
            theme_raw, cfg_bg, cfg_fg, cfg_ansi = _parse_partial_ghostty(config_path.read_text(encoding="utf-8"))
        except OSError:
            theme_raw, cfg_bg, cfg_fg, cfg_ansi = None, None, None, [None] * 8
        merged_bg, merged_fg, merged_ansi = None, None, [None] * 8
        if theme_raw:
            chosen = _select_ghostty_theme(theme_raw, mode_override)
            tpath = _resolve_ghostty_theme_path(chosen, search_dirs) if chosen else None
            if tpath is not None:
                try:
                    _, merged_bg, merged_fg, merged_ansi = _parse_partial_ghostty(tpath.read_text(encoding="utf-8"))
                except OSError:
                    pass
        if cfg_bg is not None:
            merged_bg = cfg_bg
        if cfg_fg is not None:
            merged_fg = cfg_fg
        for idx, color in enumerate(cfg_ansi):
            if color is not None:
                merged_ansi[idx] = color
        if merged_bg is not None and merged_fg is not None:
            return _palette_from_ghostty(merged_bg, merged_fg, merged_ansi)

    dankcolors = xdg_config / "ghostty/themes/dankcolors"
    if dankcolors.is_file():
        try:
            _, bg, fg, ansi = _parse_partial_ghostty(dankcolors.read_text(encoding="utf-8"))
        except OSError:
            return None
        if bg is not None and fg is not None:
            return _palette_from_ghostty(bg, fg, ansi)
    return None


def load_palette(
    *, env: Mapping[str, str] | None = None, mode_override: str | None = None
) -> dict[str, RGB]:
    source = os.environ if env is None else env
    home_val = source.get("HOME", "")
    home = Path(home_val) if home_val else Path("/tmp")
    xdg_cache = _abs_env_path(source, "XDG_CACHE_HOME", home / ".cache")
    xdg_config = _abs_env_path(source, "XDG_CONFIG_HOME", home / ".config")
    xdg_data = _abs_env_path(source, "XDG_DATA_HOME", home / ".local/share")

    # Never read $XDG_STATE_HOME/dms/dms-colors.json (stale orphan source).
    candidates: list[Path] = []
    for cand in (
        xdg_cache / "dms/dms-colors.json",
        xdg_cache / "DankMaterialShell/dms-colors.json",
        xdg_config / "DankMaterialShell/dms-colors.json",
    ):
        if cand not in candidates:
            candidates.append(cand)

    best_mtime = -1
    best_pal: dict[str, RGB] | None = None
    for path in candidates:
        try:
            if not path.is_file():
                continue
            mtime_ns = path.stat().st_mtime_ns
        except OSError:
            continue
        parsed = _parse_dms_json(path, mode_override)
        if parsed is not None and mtime_ns > best_mtime:
            best_mtime = mtime_ns
            best_pal = parsed
    if best_pal is not None:
        return best_pal

    ghostty = _load_ghostty_palette(xdg_config, xdg_data, mode_override)
    if ghostty is not None:
        return ghostty
    return dict(FALLBACK_PALETTE)


def char_width(ch: str) -> int:
    if not ch:
        return 0
    if ord(ch) < 32 or ord(ch) == 0x7F:
        return 0
    if unicodedata.combining(ch) or unicodedata.category(ch) in ("Cc", "Cf", "Mn", "Me"):
        return 0
    if unicodedata.east_asian_width(ch) in ("W", "F"):
        return 2
    return 1


def text_width(s: str) -> int:
    return sum(char_width(ch) for ch in s)


def truncate_width(s: str, max_w: int, ellipsis: str = "…") -> str:
    if max_w <= 0:
        return ""
    if text_width(s) <= max_w:
        return s
    ew = text_width(ellipsis)
    if ew > max_w:
        limit, tail = max_w, ""
    else:
        limit, tail = max_w - ew, ellipsis
    out: list[str] = []
    used = 0
    for ch in s:
        cw = char_width(ch)
        if cw == 0:
            if out and unicodedata.category(ch) not in ("Cc", "Cf"):
                out.append(ch)
            continue
        if used + cw > limit:
            break
        out.append(ch)
        used += cw
    return "".join(out).rstrip() + tail


@dataclass(slots=True)
class _Cell:
    ch: str
    fg: RGB
    bg: RGB
    bold: bool = False
    dim: bool = False
    italic: bool = False


class Screen:
    def __init__(self, width: int, height: int, fg: RGB, bg: RGB) -> None:
        self.width = max(1, width)
        self.height = max(1, height)
        self.default_fg = fg
        self.default_bg = bg
        self.cells: list[list[_Cell]] = [
            [_Cell(" ", fg, bg) for _ in range(self.width)] for _ in range(self.height)
        ]

    def _clear_overlap(self, x: int, y: int) -> None:
        row = self.cells[y]
        cell = row[x]
        if cell.ch == "" and x > 0:
            prev = row[x - 1]
            row[x - 1] = _Cell(" ", prev.fg, prev.bg)
        elif cell.ch != "" and text_width(cell.ch) == 2 and x + 1 < self.width and row[x + 1].ch == "":
            nxt = row[x + 1]
            row[x + 1] = _Cell(" ", nxt.fg, nxt.bg)

    def set_cell(
        self,
        x: int,
        y: int,
        ch: str,
        fg: RGB,
        bg: RGB,
        *,
        bold: bool = False,
        dim: bool = False,
        italic: bool = False,
    ) -> None:
        if x < 0 or y < 0 or x >= self.width or y >= self.height or not ch:
            return
        w = text_width(ch)
        if w == 0:
            return
        self._clear_overlap(x, y)
        row = self.cells[y]
        if w >= 2:
            if x + 1 >= self.width:
                row[x] = _Cell(" ", fg, bg, bold, dim, italic)
                return
            self._clear_overlap(x + 1, y)
            row[x] = _Cell(ch, fg, bg, bold, dim, italic)
            row[x + 1] = _Cell("", fg, bg, bold, dim, italic)
        else:
            row[x] = _Cell(ch, fg, bg, bold, dim, italic)

    def fill_rect(
        self, x: int, y: int, w: int, h: int, bg: RGB, fg: RGB | None = None, ch: str = " "
    ) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x0 >= x1 or y0 >= y1:
            return
        fill_fg = self.default_fg if fg is None else fg
        fill_ch = ch if ch and text_width(ch) == 1 else " "
        for ry in range(y0, y1):
            row = self.cells[ry]
            if row[x0].ch == "" and x0 > 0:
                prev = row[x0 - 1]
                row[x0 - 1] = _Cell(" ", prev.fg, prev.bg)
            if x1 < self.width and text_width(row[x1 - 1].ch) == 2 and row[x1].ch == "":
                nxt = row[x1]
                row[x1] = _Cell(" ", nxt.fg, nxt.bg)
            for rx in range(x0, x1):
                row[rx] = _Cell(fill_ch, fill_fg, bg)

    def put_text(
        self,
        x: int,
        y: int,
        text: str,
        fg: RGB,
        bg: RGB,
        *,
        bold: bool = False,
        dim: bool = False,
        italic: bool = False,
        max_x: int | None = None,
    ) -> int:
        if y < 0 or y >= self.height:
            return x
        limit = self.width if max_x is None else min(self.width, max_x)
        row = self.cells[y]
        cx = x
        last_x: int | None = None
        for ch in text:
            cw = char_width(ch)
            if cw == 0:
                if last_x is not None and unicodedata.category(ch) not in ("Cc", "Cf"):
                    row[last_x].ch += ch
                continue
            if cx + cw > limit:
                break
            if cx >= 0:
                self.set_cell(cx, y, ch, fg, bg, bold=bold, dim=dim, italic=italic)
                last_x = cx
            else:
                if cx == -1 and cw == 2 and 0 < limit:
                    self.set_cell(0, y, " ", fg, bg, bold=bold, dim=dim, italic=italic)
                last_x = None
            cx += cw
        return cx

    def draw_hline(
        self, x: int, y: int, w: int, fg: RGB, bg: RGB, ch: str = "─", *, dim: bool = False
    ) -> None:
        if w <= 0 or y < 0 or y >= self.height:
            return
        for rx in range(x, x + w):
            self.set_cell(rx, y, ch, fg, bg, dim=dim)

    def draw_vline(
        self, x: int, y: int, h: int, fg: RGB, bg: RGB, ch: str = "│", *, dim: bool = False
    ) -> None:
        if h <= 0 or x < 0 or x >= self.width:
            return
        for ry in range(y, y + h):
            self.set_cell(x, ry, ch, fg, bg, dim=dim)

    def to_plain(self) -> str:
        return "\n".join("".join(c.ch for c in row if c.ch != "") for row in self.cells)

    def to_ansi(self) -> str:
        lines: list[str] = []
        for row in self.cells:
            parts: list[str] = []
            cur: tuple[RGB, RGB, bool, bool, bool] | None = None
            for cell in row:
                if cell.ch == "":
                    continue
                style = (cell.fg, cell.bg, cell.bold, cell.dim, cell.italic)
                if style != cur:
                    codes = ["0"]
                    if cell.bold:
                        codes.append("1")
                    if cell.dim:
                        codes.append("2")
                    if cell.italic:
                        codes.append("3")
                    r0, g0, b0 = cell.fg
                    r1, g1, b1 = cell.bg
                    codes.append(f"38;2;{r0};{g0};{b0};48;2;{r1};{g1};{b1}")
                    parts.append(f"\x1b[{';'.join(codes)}m")
                    cur = style
                parts.append(cell.ch)
            parts.append("\x1b[0m")
            lines.append("".join(parts))
        return "\x1b[H" + "\r\n".join(lines)


_CSI_ARROWS = {"A": "up", "B": "down", "C": "right", "D": "left"}
_CSI_TILDE = {"1": "home", "3": "delete", "4": "end", "5": "page_up", "6": "page_down", "7": "home", "8": "end"}
_SS3_KEYS = {"A": "up", "B": "down", "C": "right", "D": "left", "H": "home", "F": "end"}


def _apply_mods(name: str, mod: int) -> str:
    bits = max(0, mod - 1)
    prefixes: list[str] = []
    if bits & 4:
        prefixes.append("ctrl")
    if bits & 2:
        prefixes.append("alt")
    if bits & 1:
        prefixes.append("shift")
    return f"{'_'.join(prefixes)}_{name}" if prefixes else name


def _decode_csi(body: str) -> str | None:
    if not body:
        return None
    final = body[-1]
    params = body[:-1]
    if final == "Z":
        return "backtab"
    if final in _CSI_ARROWS:
        if not params:
            return _CSI_ARROWS[final]
        parts = params.split(";")
        if len(parts) == 2 and parts[1].isdigit():
            return _apply_mods(_CSI_ARROWS[final], int(parts[1]))
        return _CSI_ARROWS[final]
    if final == "H":
        return "home"
    if final == "F":
        return "end"
    if final == "~":
        parts = params.split(";")
        base = _CSI_TILDE.get(parts[0])
        if base is None:
            return None
        if len(parts) >= 2 and parts[1].isdigit():
            return _apply_mods(base, int(parts[1]))
        return base
    if final == "u":
        parts = params.split(";")
        if not parts[0].isdigit():
            return None
        code = int(parts[0])
        mod = int(parts[1]) if len(parts) >= 2 and parts[1].isdigit() else 1
        bits = max(0, mod - 1)
        if code == 9 and mod == 2:
            return "backtab"
        if code in (104, 127, 8) and (bits & 4) and not (bits & 2):
            return "ctrl_backspace"
        if code in (127, 8) and (bits & 2) and not (bits & 4):
            return "alt_backspace"
        if code == 27 and bits == 0:
            return "esc"
        if code == 13 and bits == 0:
            return "enter"
        if code == 9 and bits == 0:
            return "tab"
        if code in (127, 8) and bits == 0:
            return "backspace"
        if 32 <= code <= 0x10FFFF:
            ch = chr(code)
            if bits & (2 | 4):
                return _apply_mods(ch.lower() if "A" <= ch <= "Z" else ch, mod)
            if bits & 1 and "a" <= ch <= "z":
                return ch.upper()
            return ch
    return None


def parse_key_bytes(data: bytes) -> str | None:
    if not data:
        return "eof"
    if data == b"\x1b":
        return "esc"
    if len(data) == 1:
        b = data[0]
        if b == 0x03:
            return "ctrl_c"
        if b in (0x0D, 0x0A):
            return "enter"
        if b == 0x09:
            return "tab"
        if b in (0x7F, 0x08):
            return "backspace"
        if 0x01 <= b <= 0x1A:
            return f"ctrl_{chr(b + 96)}"
        return data.decode("utf-8", errors="ignore") or None
    if data.startswith(b"\x1b["):
        return _decode_csi(data[2:].decode("ascii", errors="ignore"))
    if data.startswith(b"\x1bO"):
        if len(data) == 2:
            return "alt_O"
        return _SS3_KEYS.get(chr(data[2]))
    if data.startswith(b"\x1b"):
        rest = data[1:]
        if rest in (b"\x7f", b"\x08"):
            return "alt_backspace"
        ch = rest.decode("utf-8", errors="ignore")
        if ch:
            return f"alt_{ch.lower() if 'A' <= ch <= 'Z' else ch}"
        return None
    return data.decode("utf-8", errors="ignore") or None


def _utf8_expected_len(lead: int) -> int:
    if 0xC2 <= lead <= 0xDF:
        return 2
    if 0xE0 <= lead <= 0xEF:
        return 3
    if 0xF0 <= lead <= 0xF4:
        return 4
    return 1


def _read_utf8(fd: int, first: bytes, step_timeout: float) -> bytes:
    buf = bytearray(first)
    need = _utf8_expected_len(first[0])
    while len(buf) < need:
        r, _, _ = select.select([fd], [], [], step_timeout)
        if not r:
            break
        nxt = os.read(fd, 1)
        if not nxt:
            break
        buf.extend(nxt)
    return bytes(buf)


def read_key(fd: int, timeout: float = 0.25) -> str | None:
    r, _, _ = select.select([fd], [], [], max(0.0, timeout))
    if not r:
        return None
    first = os.read(fd, 1)
    if not first:
        return "eof"
    if first[0] >= 0x80:
        return parse_key_bytes(_read_utf8(fd, first, 0.04))
    if first != b"\x1b":
        return parse_key_bytes(first)

    buf = bytearray(first)
    r2, _, _ = select.select([fd], [], [], 0.04)
    if not r2:
        return "esc"
    second = os.read(fd, 1)
    if not second:
        return "esc"
    buf.extend(second)
    if second == b"[":
        while len(buf) < 32:
            r3, _, _ = select.select([fd], [], [], 0.04)
            if not r3:
                break
            nb = os.read(fd, 1)
            if not nb:
                break
            buf.extend(nb)
            if 0x40 <= nb[0] <= 0x7E:
                break
    elif second == b"O":
        r3, _, _ = select.select([fd], [], [], 0.04)
        if r3:
            nb = os.read(fd, 1)
            if nb:
                buf.extend(nb)
    elif second[0] >= 0x80:
        buf = bytearray(b"\x1b" + _read_utf8(fd, second, 0.04))
    return parse_key_bytes(bytes(buf))


def dump_frame(
    render_fn: Callable[[Screen], None],
    width: int,
    height: int,
    *,
    fg: RGB,
    bg: RGB,
    ansi: bool = False,
) -> str:
    scr = Screen(width, height, fg, bg)
    render_fn(scr)
    return scr.to_ansi() if ansi else scr.to_plain()


def run_tui(
    render_fn: Callable[[Screen], None],
    on_key_fn: Callable[[str], bool | None],
    *,
    fg: RGB,
    bg: RGB,
    tick_s: float | None = None,
    on_tick_fn: Callable[[float], bool | None] | None = None,
    default_size: tuple[int, int] = (150, 38),
) -> int:
    fd = sys.stdin.fileno()
    old_attrs = termios.tcgetattr(fd)
    old_winch = signal.getsignal(signal.SIGWINCH)
    old_int = signal.getsignal(signal.SIGINT)
    old_term = signal.getsignal(signal.SIGTERM)
    need_redraw = True
    running = True

    def on_winch(_sig: int, _frame: object) -> None:
        nonlocal need_redraw
        need_redraw = True

    def on_term(_sig: int, _frame: object) -> None:
        nonlocal running
        running = False

    signal.signal(signal.SIGWINCH, on_winch)
    signal.signal(signal.SIGINT, on_term)
    signal.signal(signal.SIGTERM, on_term)

    sys.stdout.write("\x1b[?1049h\x1b[?25l\x1b[2J")
    sys.stdout.flush()

    next_tick = (time.monotonic() + tick_s) if tick_s is not None else 0.0
    try:
        tty.setraw(fd)
        while running:
            if need_redraw:
                need_redraw = False
                cols, rows = shutil.get_terminal_size(default_size)
                scr = Screen(cols, rows, fg, bg)
                render_fn(scr)
                sys.stdout.write(scr.to_ansi())
                sys.stdout.flush()

            timeout = 0.25 if tick_s is None else max(0.0, next_tick - time.monotonic())
            key = read_key(fd, timeout=timeout)
            if not running:
                break

            if key is not None:
                if key in ("eof", "ctrl_c"):
                    break
                if on_key_fn(key) is False:
                    break
                need_redraw = True

            if tick_s is not None:
                now = time.monotonic()
                if now >= next_tick:
                    next_tick = now + tick_s
                    if on_tick_fn is None or on_tick_fn(now):
                        need_redraw = True
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, old_attrs)
        sys.stdout.write("\x1b[0m\x1b[?25h\x1b[?1049l")
        sys.stdout.flush()
        signal.signal(signal.SIGWINCH, old_winch)
        signal.signal(signal.SIGINT, old_int)
        signal.signal(signal.SIGTERM, old_term)
    return 0
