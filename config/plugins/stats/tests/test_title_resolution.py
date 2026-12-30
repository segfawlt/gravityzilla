#!/usr/bin/env python3
"""Unit tests for `agy-stats` untitled session and subagent display title resolution."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]
AGY_STATS_PATH = REPO_ROOT / "config" / "plugins" / "stats" / "bin" / "agy-stats"

loader = importlib.machinery.SourceFileLoader("agy_stats_title_mod", str(AGY_STATS_PATH))
spec = importlib.util.spec_from_loader("agy_stats_title_mod", loader)
assert spec is not None
agy_stats = importlib.util.module_from_spec(spec)
loader.exec_module(agy_stats)


class StatsTitleResolutionTests(unittest.TestCase):
    def test_agy_stats_resolve_session_display_title(self) -> None:
        parent_cid = "99999999-9999-9999-9999-999999999999"
        conv_meta = {
            parent_cid: {"title": "SmartKey Project Autocorrect Bug"},
        }

        self.assertEqual(
            agy_stats._resolve_session_display_title(
                "d3463b17-69a5-4a42-9e9e-234a801ef2a8",
                {"title": "", "parent": parent_cid, "preview": ""},
                "monitor",
                None,
                conv_meta,
            ),
            "SmartKey Project Autocorrect Bug › monitor",
        )
        self.assertEqual(
            agy_stats._resolve_session_display_title(
                "1f07fa55-aaaa-bbbb-cccc-dddddddddddd",
                {"title": "", "parent": "00000000-0000-0000-0000-000000000000", "preview": ""},
                "research",
                None,
                conv_meta,
            ),
            "research (1f07fa55)",
        )
        self.assertEqual(
            agy_stats._resolve_session_display_title(
                "462a145c-d0d9-4a4b-bd5b-833344ca6e26",
                {"title": "", "parent": "", "preview": "reply with OK only"},
                "Lead",
                None,
                conv_meta,
            ),
            "reply with OK only",
        )
        self.assertEqual(
            agy_stats._resolve_session_display_title(
                "8b11f14f-e7ab-4581-b1a4-c5d4440f488e",
                {"title": "", "parent": "", "preview": "[AGY_INTERNAL_WORKER]"},
                "Lead",
                None,
                conv_meta,
                is_internal_worker=True,
            ),
            "Internal Worker (8b11f14f)",
        )
        self.assertEqual(
            agy_stats._resolve_session_display_title(
                "e2cad943-d846-4fb1-af84-b4f68026d44d",
                {"title": "", "parent": "", "preview": "/resume"},
                "Lead",
                None,
                conv_meta,
            ),
            "Untitled Session",
        )


if __name__ == "__main__":
    unittest.main()
