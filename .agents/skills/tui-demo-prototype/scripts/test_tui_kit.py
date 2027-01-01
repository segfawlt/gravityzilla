"""Unit tests for tui_kit.py."""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import tui_kit


def _make_dms_payload(mode: str, surface: str, primary: str, c2: str = "#7efc90") -> str:
    colors = {
        "surface": surface,
        "surface_container_low": "#14161a",
        "surface_container": "#181a1e",
        "surface_container_high": "#22252a",
        "surface_container_highest": "#2c3037",
        "on_surface": "#f8f7fd",
        "on_surface_variant": "#cccbd2",
        "outline": "#7b7c81",
        "outline_variant": "#525358",
        "primary": primary,
        "secondary": "#aabbff",
        "tertiary": "#dcc9ff",
        "error": "#ff716c",
    }
    light_colors = dict(colors, surface="#f4f5f8", on_surface="#101216", primary="#1155cc")
    return json.dumps(
        {
            "mode": mode,
            "colors": {"dark": colors, "light": light_colors},
            "dank16": {
                "color1": {"dark": "#ff716c", "light": "#cc2222"},
                "color2": {"dark": c2, "light": "#16a34a"},
                "color3": "#fff872",
                "color4": "#88aaff",
                "color5": "#cc99ff",
                "color6": "#98bcfc",
            },
        }
    )


class PaletteTests(unittest.TestCase):
    def test_color_helpers(self) -> None:
        self.assertEqual(tui_kit.hex_to_rgb("#0c0e12"), (0x0C, 0x0E, 0x12))
        self.assertEqual(tui_kit.hex_to_rgb("fff"), (255, 255, 255))
        self.assertIsNone(tui_kit.hex_to_rgb("#12345"))
        self.assertEqual(tui_kit.mix_rgb((0, 0, 0), (100, 200, 250), 0.5), (50, 100, 125))
        self.assertEqual(tui_kit.mix_rgb((10, 20, 30), (200, 200, 200), float("nan")), (10, 20, 30))
        self.assertEqual(tui_kit.contrast_fg((250, 250, 250)), (0x0C, 0x0E, 0x12))
        self.assertEqual(tui_kit.contrast_fg((10, 12, 16)), (0xF8, 0xF7, 0xFD))

    def test_dms_mtime_and_ignores_state_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {
                "HOME": str(root),
                "XDG_CACHE_HOME": str(root / "cache"),
                "XDG_CONFIG_HOME": str(root / "config"),
                "XDG_DATA_HOME": str(root / "data"),
                "XDG_STATE_HOME": str(root / "state"),
            }
            stale_state = root / "state/dms/dms-colors.json"
            stale_state.parent.mkdir(parents=True)
            stale_state.write_text(_make_dms_payload("dark", "#141218", "#d0bcff"), encoding="utf-8")
            os.utime(stale_state, (2000, 2000))

            legacy = root / "cache/DankMaterialShell/dms-colors.json"
            legacy.parent.mkdir(parents=True)
            legacy.write_text(_make_dms_payload("dark", "#010203", "#112233"), encoding="utf-8")
            os.utime(legacy, (1000, 1000))

            dms = root / "cache/dms/dms-colors.json"
            dms.parent.mkdir(parents=True)
            dms.write_text(_make_dms_payload("dark", "#0c0e12", "#98bcfc"), encoding="utf-8")
            os.utime(dms, (1500, 1500))

            pal = tui_kit.load_palette(env=env)
            self.assertEqual(pal["canvas_bg"], (0x0C, 0x0E, 0x12))
            self.assertEqual(pal["accent_primary"], (0x98, 0xBC, 0xFC))

            light = tui_kit.load_palette(env=env, mode_override="light")
            self.assertEqual(light["canvas_bg"], (0xF4, 0xF5, 0xF8))
            self.assertEqual(light["accent_primary"], (0x11, 0x55, 0xCC))
            self.assertEqual(light["alert_green"], (0x16, 0xA3, 0x4A))

            os.utime(legacy, (1800, 1800))
            newer = tui_kit.load_palette(env=env)
            self.assertEqual(newer["canvas_bg"], (0x01, 0x02, 0x03))

    def test_ghostty_conditional_override_and_traversal_reject(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_dir = root / "config/ghostty"
            themes_dir = cfg_dir / "themes"
            themes_dir.mkdir(parents=True)
            env = {
                "HOME": str(root),
                "XDG_CACHE_HOME": str(root / "cache"),
                "XDG_CONFIG_HOME": str(root / "config"),
                "XDG_DATA_HOME": str(root / "data"),
            }
            (themes_dir / "my-dark").write_text(
                "background = #101218\nforeground = #e0e4ec\npalette = 6=#44aaff\n",
                encoding="utf-8",
            )
            (themes_dir / "my-light").write_text(
                "background = #fafafa\nforeground = #111111\npalette = 6=#0066cc\n",
                encoding="utf-8",
            )
            (cfg_dir / "config").write_text(
                "theme = dark:my-dark,light:my-light\nbackground = #111319\n",
                encoding="utf-8",
            )
            pal = tui_kit.load_palette(env=env)
            self.assertEqual(pal["canvas_bg"], (0x11, 0x13, 0x19))
            self.assertEqual(pal["accent_primary"], (0x44, 0xAA, 0xFF))
            self.assertEqual(pal["alert_red"], (248, 113, 113))

            light = tui_kit.load_palette(env=env, mode_override="light")
            self.assertEqual(light["canvas_bg"], (0x11, 0x13, 0x19))
            self.assertEqual(light["accent_primary"], (0x00, 0x66, 0xCC))

            secret = root / "secret-theme"
            secret.write_text("background = #ff0000\nforeground = #ffffff\n", encoding="utf-8")
            (cfg_dir / "config").write_text("theme = ../../../secret-theme\n", encoding="utf-8")
            self.assertEqual(tui_kit.load_palette(env=env), tui_kit.FALLBACK_PALETTE)

    def test_relative_xdg_ignored_and_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env = {"HOME": tmp, "XDG_CACHE_HOME": "relative/cache", "XDG_CONFIG_HOME": "relative/cfg"}
            self.assertEqual(tui_kit.load_palette(env=env), tui_kit.FALLBACK_PALETTE)


class WidthAndScreenTests(unittest.TestCase):
    def test_width_and_truncate(self) -> None:
        self.assertEqual(tui_kit.char_width("a"), 1)
        self.assertEqual(tui_kit.char_width("漢"), 2)
        self.assertEqual(tui_kit.char_width("\u0301"), 0)
        self.assertEqual(tui_kit.char_width("⠋"), 1)
        self.assertEqual(tui_kit.text_width("cafe\u0301 漢字 ⠋"), 11)
        self.assertEqual(tui_kit.truncate_width("hello", 0), "")
        self.assertEqual(tui_kit.truncate_width("hello", 1), "…")
        self.assertEqual(tui_kit.truncate_width("漢字", 3), "漢…")
        self.assertEqual(tui_kit.truncate_width("e\u0301xy", 2), "e\u0301…")
        self.assertEqual(tui_kit.truncate_width("abc", 2, "..."), "ab")

    def test_screen_wide_overlap_combining_and_ansi_reset(self) -> None:
        fg, bg = (220, 220, 220), (10, 12, 16)
        hi_fg, hi_bg = (255, 100, 100), (30, 40, 60)
        scr = tui_kit.Screen(6, 3, fg, bg)
        end_x = scr.put_text(0, 0, "e\u0301漢字", fg, bg, bold=True, italic=True)
        self.assertEqual(end_x, 5)
        self.assertEqual(scr.to_plain().splitlines()[0], "e\u0301漢字 ")
        # Overwriting second half of '漢' (x=2) clears left half (x=1).
        scr.set_cell(2, 0, "X", hi_fg, hi_bg, dim=True)
        self.assertEqual(scr.to_plain().splitlines()[0], "e\u0301 X字 ")
        # Wide glyph at right edge cannot split.
        scr.set_cell(5, 0, "漢", fg, bg)
        self.assertEqual(scr.to_plain().splitlines()[0], "e\u0301 X字 ")

        scr.draw_hline(0, 1, 6, fg, bg)
        scr.draw_vline(2, 1, 2, hi_fg, bg)
        scr.fill_rect(3, 2, 3, 1, hi_bg)
        ansi = scr.to_ansi()
        self.assertTrue(ansi.startswith("\x1b[H"))
        self.assertFalse(ansi.endswith("\n"))
        rows = ansi[len("\x1b[H") :].split("\r\n")
        self.assertEqual(len(rows), 3)
        for row in rows:
            self.assertTrue(row.endswith("\x1b[0m"))
        self.assertIn("\x1b[0;1;3;38;2;220;220;220;48;2;10;12;16m", rows[0])
        self.assertIn("\x1b[0;2;38;2;255;100;100;48;2;30;40;60mX", rows[0])
        self.assertIn("\x1b[0;1;3;38;2;220;220;220;48;2;10;12;16m字", rows[0])
        self.assertIn("\x1b[0;38;2;220;220;220;48;2;10;12;16m ", rows[0])

    def test_dump_frame(self) -> None:
        fg, bg = (200, 200, 200), (12, 14, 18)
        plain = tui_kit.dump_frame(lambda s: s.put_text(0, 0, "hi", fg, bg), 4, 2, fg=fg, bg=bg)
        self.assertEqual(plain, "hi  \n    ")
        ansi = tui_kit.dump_frame(lambda s: s.put_text(0, 0, "hi", fg, bg), 4, 2, fg=fg, bg=bg, ansi=True)
        self.assertIn("38;2;200;200;200;48;2;12;14;18m", ansi)


class InputTests(unittest.TestCase):
    def test_parse_key_bytes(self) -> None:
        cases = [
            (b"", "eof"),
            (b"\x03", "ctrl_c"),
            (b"\t", "tab"),
            (b"\x1b[Z", "backtab"),
            (b"\x1b[9;2u", "backtab"),
            (b"\x1b", "esc"),
            (b"\x1bp", "alt_p"),
            (b"\x1b[112;3u", "alt_p"),
            (b"\x1b[80;3u", "alt_p"),
            (b"\x1b[104;5u", "ctrl_backspace"),
            (b"\x1b[127;5u", "ctrl_backspace"),
            (b"\x1b[A", "up"),
            (b"\x1bOB", "down"),
            (b"\x1b[1;5C", "ctrl_right"),
            (b"\x1bO", "alt_O"),
            (b"\x1b\x7f", "alt_backspace"),
            ("漢".encode(), "漢"),
        ]
        for raw, expected in cases:
            with self.subTest(raw=raw):
                self.assertEqual(tui_kit.parse_key_bytes(raw), expected)

    def test_read_key_pipe(self) -> None:
        r_fd, w_fd = os.pipe()
        try:
            for payload, expected in [
                (b"\x1b", "esc"),
                (b"\x1bp", "alt_p"),
                (b"\x1b[104;5u", "ctrl_backspace"),
                (b"\x1bOC", "right"),
                ("漢".encode(), "漢"),
                ("❯".encode(), "❯"),
                (b"\x03", "ctrl_c"),
            ]:
                os.write(w_fd, payload)
                self.assertEqual(tui_kit.read_key(r_fd, timeout=0.2), expected)
            os.close(w_fd)
            w_fd = -1
            self.assertEqual(tui_kit.read_key(r_fd, timeout=0.2), "eof")
        finally:
            os.close(r_fd)
            if w_fd >= 0:
                os.close(w_fd)


if __name__ == "__main__":
    unittest.main()
