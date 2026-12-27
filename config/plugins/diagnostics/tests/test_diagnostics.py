#!/usr/bin/env python3
"""Unit and hook integration tests for `agy-diagnostics` (QML skip & cross-turn suppression)."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[4]
DIAG_BIN = REPO_ROOT / "bin" / "agy-diagnostics"

loader = importlib.machinery.SourceFileLoader("agy_diagnostics_mod", str(DIAG_BIN))
spec = importlib.util.spec_from_loader("agy_diagnostics_mod", loader)
assert spec is not None
diag = importlib.util.module_from_spec(spec)
loader.exec_module(diag)


class DiagnosticsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_obj = tempfile.TemporaryDirectory(prefix="agy_diag_test_")
        self.tmp = Path(self.tmp_obj.name)
        self.diag_home = self.tmp / "diag_home"
        self.env = os.environ.copy()
        self.env.pop("AGY_HOOK_INTERNAL", None)
        self.env["AGY_DIAGNOSTICS_HOME"] = str(self.diag_home)

    def tearDown(self) -> None:
        self.tmp_obj.cleanup()

    def _run_hook(self, subcmd: str, payload: dict[str, Any]) -> dict[str, Any]:
        proc = subprocess.run(
            [str(DIAG_BIN), subcmd],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            env=self.env,
            timeout=5,
            check=True,
        )
        return json.loads(proc.stdout or "{}")

    def test_qml_and_qml_js_skip_bun_js_but_catch_merge_conflicts(self) -> None:
        qml_file = self.tmp / "BarOverlay.qml"
        qml_file.write_text("import QtQuick\nItem { width: 10 }\n", encoding="utf-8")

        pragma_js = self.tmp / "InputBinding.js"
        pragma_js.write_text("\n\n.pragma library\n.import QtQuick 2.0 as QQ\nfunction f() { return 1; }\n", encoding="utf-8")

        qmldir_dir = self.tmp / "mod"
        qmldir_dir.mkdir()
        (qmldir_dir / "qmldir").write_text("module Mod\n", encoding="utf-8")
        sibling_js = qmldir_dir / "helper.js"
        sibling_js.write_text("function x() { return 42; }\n", encoding="utf-8")

        with mock.patch.object(diag, "check_ts_js", side_effect=AssertionError("bun-js must not run on QML")) as _:
            for p in (qml_file, pragma_js, sibling_js):
                checked, issue = diag.check_file(p)
                self.assertFalse(checked)
                self.assertIsNone(issue)

            # Merge conflict markers must still be caught on QML and QML-JS
            qml_conflict = self.tmp / "Broken.qml"
            qml_conflict.write_text("import QtQuick\n<<<<<<< HEAD\nItem {}\n=======\nRectangle {}\n>>>>>>> feat\n", encoding="utf-8")
            checked, issue = diag.check_file(qml_conflict)
            self.assertTrue(checked)
            self.assertIsNotNone(issue)
            assert issue is not None
            self.assertEqual(issue["checker"], "merge-conflict")

            pragma_conflict = self.tmp / "Conflict.js"
            pragma_conflict.write_text(".pragma library\n=======\nfunction x() {}\n", encoding="utf-8")
            checked2, issue2 = diag.check_file(pragma_conflict)
            self.assertTrue(checked2)
            self.assertIsNotNone(issue2)
            assert issue2 is not None
            self.assertEqual(issue2["checker"], "merge-conflict")

    def test_qml_non_conflict_comment_allowed(self) -> None:
        qml_ok = self.tmp / "CleanComment.qml"
        qml_ok.write_text("// ======= section =======\nimport QtQuick\nItem {}\n", encoding="utf-8")
        with mock.patch.object(diag, "check_ts_js", side_effect=AssertionError("bun-js must not run on QML")):
            checked, issue = diag.check_file(qml_ok)
            self.assertFalse(checked)
            self.assertIsNone(issue)

    def test_cross_turn_unedited_stop_block_suppression(self) -> None:
        cid = "diag-cid-cross-turn-1"
        broken = self.tmp / "broken.py"
        broken.write_text("def f(:\n    pass\n", encoding="utf-8")

        # Turn 1 edits broken.py and stops without fixing it -> STOP-BLOCK fires
        self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 1: break python"})
        self._run_hook("post-tool-hook", {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(broken)}}})
        inj = self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 1: break python"})
        self.assertIn("injectSteps", inj)

        stop1 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "Turn 1: break python"},
        )
        self.assertEqual(stop1["decision"], "continue")

        # Turn 2 is an unrelated user message that does NOT edit broken.py -> must NOT STOP-BLOCK
        inj2 = self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 2: unrelated question"})
        self.assertEqual(inj2, {})
        stop2 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "Turn 2: unrelated question"},
        )
        self.assertEqual(stop2["decision"], "stop")

        # Turn 3 edits broken.py again while still broken -> STOP-BLOCK fires again for Turn 3
        self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 3: touch broken again"})
        self._run_hook("post-tool-hook", {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(broken)}}})
        stop3 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "Turn 3: touch broken again"},
        )
        self.assertEqual(stop3["decision"], "continue")

        # Turn 4 skips pre-invocation and hits stop directly with new userInput -> suppressed cleanly
        stop4 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "Turn 4: direct stop"},
        )
        self.assertEqual(stop4["decision"], "stop")

    def test_queued_user_input_preserves_pending_inject_before_stop(self) -> None:
        cid = "diag-cid-queued-inject-1"
        broken = self.tmp / "queued_broken.py"
        broken.write_text("def g(:\n    pass\n", encoding="utf-8")

        self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 1: edit"})
        self._run_hook("post-tool-hook", {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(broken)}}})
        inj = self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Turn 2: queued follow-up"})
        self.assertIn("injectSteps", inj)
        self.assertIn("queued_broken.py", inj["injectSteps"][0]["ephemeralMessage"])
        # Still protected by stop-hook because Turn 1 never hit Stop yet.
        stop = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "Turn 2: queued follow-up"},
        )
        self.assertEqual(stop["decision"], "continue")


if __name__ == "__main__":
    unittest.main()
