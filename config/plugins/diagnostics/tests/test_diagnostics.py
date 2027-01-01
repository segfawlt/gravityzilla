#!/usr/bin/env python3
"""Unit and hook integration tests for `agy-diagnostics` (QML skip & cross-turn suppression)."""

from __future__ import annotations

import argparse
import io
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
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
            for p in (pragma_js, sibling_js):
                checked, issue = diag.check_file(p)
                self.assertFalse(checked)
                self.assertIsNone(issue)

            checked_qml, issue_qml = diag.check_file(qml_file)
            self.assertEqual(checked_qml, bool(diag.find_qmlformat_bin()))
            self.assertIsNone(issue_qml)

            with mock.patch.object(diag, "find_qmlformat_bin", return_value=None):
                checked_no_bin, issue_no_bin = diag.check_file(qml_file)
                self.assertFalse(checked_no_bin)
                self.assertIsNone(issue_no_bin)

            # Merge conflict markers must still be caught on QML and QML-JS
            qml_conflict = self.tmp / "Broken.qml"
            qml_conflict.write_text("import QtQuick\n<<<<<<< HEAD\nItem {}\n=======\nRectangle {}\n>>>>>>> feat\n", encoding="utf-8")
            with mock.patch.object(diag, "find_qmlformat_bin", return_value=None):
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
            self.assertEqual(checked, bool(diag.find_qmlformat_bin()))
            self.assertIsNone(issue)

    def test_qml_syntax_error_and_checker_disable(self) -> None:
        broken_qml = self.tmp / "Bad.qml"
        orig = "import QtQuick\nItem { width: }\n"
        broken_qml.write_text(orig, encoding="utf-8")

        checked_off, issue_off = diag.check_file(broken_qml, {"qml"})
        self.assertFalse(checked_off)
        self.assertIsNone(issue_off)

        if diag.find_qmlformat_bin() is None:
            return
        checked, issue = diag.check_file(broken_qml)
        self.assertTrue(checked)
        self.assertIsNotNone(issue)
        assert issue is not None
        self.assertEqual(issue["checker"], "qmlformat")
        self.assertIn("line 2", issue["summary"])
        self.assertEqual(broken_qml.read_text(encoding="utf-8"), orig)

    def test_rust_syntax_valid_unformatted_and_workspace_edition(self) -> None:
        if diag.find_rustfmt_bin() is None:
            self.skipTest("rustfmt unavailable")

        unfmt = self.tmp / "unfmt.rs"
        unfmt_src = "fn   main( ){let   x=1+2;let _=x;}\n"
        unfmt.write_text(unfmt_src, encoding="utf-8")
        checked_ok, issue_ok = diag.check_file(unfmt)
        self.assertTrue(checked_ok)
        self.assertIsNone(issue_ok)
        self.assertEqual(unfmt.read_text(encoding="utf-8"), unfmt_src)

        broken_rs = self.tmp / "bad.rs"
        broken_rs.write_text("fn main() { let x = ; }\n", encoding="utf-8")
        checked_off, issue_off = diag.check_file(broken_rs, {"rust"})
        self.assertFalse(checked_off)
        self.assertIsNone(issue_off)

        checked_bad, issue_bad = diag.check_file(broken_rs)
        self.assertTrue(checked_bad)
        self.assertIsNotNone(issue_bad)
        assert issue_bad is not None
        self.assertEqual(issue_bad["checker"], "rustfmt")
        self.assertIn("line 1", issue_bad["summary"])

        ws_root = self.tmp / "ws2021"
        sub_src = ws_root / "crates" / "sub" / "src"
        sub_src.mkdir(parents=True)
        (ws_root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/sub"]\n\n[workspace.package]\nedition = "2021"\n', encoding="utf-8")
        (ws_root / "crates" / "sub" / "Cargo.toml").write_text('[package]\nname = "sub"\nedition.workspace = true\n', encoding="utf-8")
        gen_rs = sub_src / "lib.rs"
        gen_rs.write_text("pub fn f() -> i32 { let gen = 7; gen }\n", encoding="utf-8")
        checked_ed, issue_ed = diag.check_file(gen_rs)
        self.assertTrue(checked_ed)
        self.assertIsNone(issue_ed)

    def test_workflow_python_top_level_await_and_real_bugs(self) -> None:
        wf_dir = self.tmp / "scratch" / "arena"
        wf_dir.mkdir(parents=True)
        wf_py = wf_dir / "workflow.py"
        wf_src = 'phase("x")\nres = await parallel(["a"], lambda x: agent(x, schema={"type": "string"}))\n'
        wf_py.write_text(wf_src, encoding="utf-8")

        checked, issue = diag.check_file(wf_py)
        self.assertTrue(checked)
        self.assertIsNone(issue)

        if shutil.which("ruff"):
            wf_py.write_text(wf_src + "print(totally_undefined_var)\n", encoding="utf-8")
            checked_u, issue_u = diag.check_file(wf_py)
            self.assertTrue(checked_u)
            self.assertIsNotNone(issue_u)
            assert issue_u is not None
            self.assertEqual(issue_u["checker"], "ruff")
            self.assertIn("F821", issue_u["summary"])

        wf_py.write_text("def bad(:\n    pass\n", encoding="utf-8")
        checked_syn, issue_syn = diag.check_file(wf_py)
        self.assertTrue(checked_syn)
        self.assertIsNotNone(issue_syn)
        assert issue_syn is not None
        self.assertEqual(issue_syn["checker"], "python-ast")

        app_dir = self.tmp / "app"
        app_dir.mkdir(parents=True)
        svc_py = app_dir / "service.py"
        svc_py.write_text("x = await foo()\n", encoding="utf-8")
        checked_app, issue_app = diag.check_file(svc_py)
        self.assertTrue(checked_app)
        self.assertIsNotNone(issue_app)
        assert issue_app is not None
        self.assertEqual(issue_app["checker"], "python-ast")
        self.assertIn("'await' outside function", issue_app["summary"])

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

    def test_relative_path_uses_payload_cwd(self) -> None:
        cid = "diag-cid-rel-cwd-1"
        sub = self.tmp / "subrepo"
        sub.mkdir()
        broken = sub / "rel_broken.py"
        broken.write_text("def broken(:\n    pass\n", encoding="utf-8")

        self._run_hook(
            "post-tool-hook",
            {"conversationId": cid, "cwd": str(sub), "toolCall": {"name": "edit_file", "args": {"Path": "rel_broken.py"}}},
        )
        inj = self._run_hook("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "fix rel"})
        self.assertIn("injectSteps", inj)
        self.assertIn(str(broken.resolve()), inj["injectSteps"][0]["ephemeralMessage"])

        cid_ws = "diag-cid-rel-ws-1"
        self._run_hook(
            "post-tool-hook",
            {"conversationId": cid_ws, "workspacePath": str(sub), "toolCall": {"name": "edit_file", "args": {"Path": "rel_broken.py"}}},
        )
        inj_ws = self._run_hook("pre-invocation-hook", {"conversationId": cid_ws, "lastUserInput": "fix rel ws"})
        self.assertIn("injectSteps", inj_ws)
        self.assertIn(str(broken.resolve()), inj_ws["injectSteps"][0]["ephemeralMessage"])

    def test_repeated_prompt_resets_stop_continuations_on_new_turn(self) -> None:
        cid = "diag-cid-repeat-prompt-1"
        broken = self.tmp / "repeat_broken.py"
        broken.write_text("def h(:\n    pass\n", encoding="utf-8")

        # Turn 1 breaks file and triggers stop-hook continue.
        self._run_hook(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "go", "initialNumSteps": 0, "invocationNum": 0},
        )
        self._run_hook("post-tool-hook", {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(broken)}}})
        stop1 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "go"},
        )
        self.assertEqual(stop1["decision"], "continue")

        # Same turn follow-up (invocationNum=1) and stop with omitted continuationActive must NOT reset stop_continuations.
        self._run_hook(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "go", "initialNumSteps": 3, "invocationNum": 1},
        )
        stop1_retry = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "go", "initialNumSteps": 4},
        )
        self.assertEqual(stop1_retry["decision"], "stop")

        # Turn 2 repeats identical "go" prompt with invocationNum=0 and higher initialNumSteps.
        self._run_hook(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "go", "initialNumSteps": 5, "invocationNum": 0},
        )
        self._run_hook("post-tool-hook", {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(broken)}}})
        stop2 = self._run_hook(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "go"},
        )
        self.assertEqual(stop2["decision"], "continue")

    def test_concurrent_post_tool_hooks_preserve_all_pending_errors(self) -> None:
        from concurrent.futures import ThreadPoolExecutor

        cid = "diag-cid-concurrent-1"
        files = []
        for idx in range(6):
            p = self.tmp / f"par_{idx}.py"
            p.write_text(f"def bad_{idx}(:\n    pass\n", encoding="utf-8")
            files.append(p)

        def call_one(path: Path) -> None:
            self._run_hook(
                "post-tool-hook",
                {"conversationId": cid, "toolCall": {"name": "edit_file", "args": {"Path": str(path)}}},
            )

        with ThreadPoolExecutor(max_workers=6) as pool:
            list(pool.map(call_one, files))

        pend = json.loads((self.diag_home / "pending" / f"{cid}.json").read_text(encoding="utf-8"))
        for p in files:
            self.assertIn(str(p.resolve()), pend["pending_inject"])
            self.assertIn(str(p.resolve()), pend["active_unfixed"])
        state = json.loads((self.diag_home / "state.json").read_text(encoding="utf-8"))
        self.assertEqual(state["issues_caught"], 6)

    def test_reconcile_does_not_resurrect_or_emit_cleared_entries(self) -> None:
        cid = "diag-cid-reconcile-clear-1"
        cleared_key = str((self.tmp / "cleared.py").resolve())
        kept_key = str((self.tmp / "kept.py").resolve())
        stale_entry = {"checker": "python-ast", "summary": "SyntaxError", "detail": "line 1"}
        now_ns = time.time_ns()

        with (
            mock.patch.object(diag, "DIAG_HOME", self.diag_home),
            mock.patch.object(diag, "STATE_FILE", self.diag_home / "state.json"),
            mock.patch.object(diag, "PENDING_DIR", self.diag_home / "pending"),
            mock.patch.object(diag, "LOG_FILE", self.diag_home / "diagnostics.log"),
            mock.patch.dict(os.environ, self.env, clear=True),
        ):
            def run_inproc(fn: Any, payload: dict[str, Any]) -> dict[str, Any]:
                out = io.StringIO()
                with (
                    mock.patch.object(sys, "stdin", io.StringIO(json.dumps(payload))),
                    mock.patch.object(sys, "stdout", out),
                ):
                    rc = fn(argparse.Namespace())
                self.assertEqual(rc, 0)
                return json.loads(out.getvalue() or "{}")

            # 1. Pre-invocation: all cleared mid-revalidation -> no inject, no resurrection.
            diag.save_pending(
                cid,
                {
                    "last_user_input": "turn 1",
                    "stop_continuations": 0,
                    "pending_inject": {cleared_key: {**stale_entry, "ts": now_ns}},
                    "active_unfixed": {cleared_key: {**stale_entry, "ts": now_ns}},
                },
            )

            def clear_all_pre(_fmap: dict[str, Any], _dis: set[str]) -> dict[str, dict[str, Any]]:
                pend = diag.load_pending(cid)
                pend["pending_inject"] = {}
                pend["active_unfixed"] = {}
                diag.save_pending(cid, pend)
                return {cleared_key: dict(stale_entry)}

            with mock.patch.object(diag, "revalidate_map", side_effect=clear_all_pre):
                res = run_inproc(diag.cmd_pre_invocation_hook, {"conversationId": cid, "lastUserInput": "turn 1"})
            self.assertEqual(res, {})
            after = diag.load_pending(cid)
            self.assertEqual(after["pending_inject"], {})
            self.assertEqual(after["active_unfixed"], {})

            # 2. Pre-invocation: partial clear -> only surviving entry is injected and tracked.
            diag.save_pending(
                cid,
                {
                    "last_user_input": "turn 1",
                    "stop_continuations": 0,
                    "pending_inject": {
                        cleared_key: {**stale_entry, "ts": now_ns},
                        kept_key: {**stale_entry, "ts": now_ns + 1},
                    },
                    "active_unfixed": {
                        cleared_key: {**stale_entry, "ts": now_ns},
                        kept_key: {**stale_entry, "ts": now_ns + 1},
                    },
                },
            )

            def clear_one_pre(_fmap: dict[str, Any], _dis: set[str]) -> dict[str, dict[str, Any]]:
                pend = diag.load_pending(cid)
                pend["pending_inject"].pop(cleared_key, None)
                pend["active_unfixed"].pop(cleared_key, None)
                diag.save_pending(cid, pend)
                return {cleared_key: dict(stale_entry), kept_key: dict(stale_entry)}

            with mock.patch.object(diag, "revalidate_map", side_effect=clear_one_pre):
                res_part = run_inproc(diag.cmd_pre_invocation_hook, {"conversationId": cid, "lastUserInput": "turn 1"})
            self.assertIn("injectSteps", res_part)
            msg = res_part["injectSteps"][0]["ephemeralMessage"]
            self.assertNotIn("cleared.py", msg)
            self.assertIn("kept.py", msg)
            after_part = diag.load_pending(cid)
            self.assertNotIn(cleared_key, after_part["active_unfixed"])
            self.assertIn(kept_key, after_part["active_unfixed"])

            # 3. Stop hook: all cleared mid-revalidation -> stop, no resurrection.
            diag.save_pending(
                cid,
                {
                    "last_user_input": "turn 1",
                    "stop_continuations": 0,
                    "pending_inject": {},
                    "active_unfixed": {cleared_key: {**stale_entry, "ts": now_ns}},
                },
            )

            def clear_all_stop(_fmap: dict[str, Any], _dis: set[str]) -> dict[str, dict[str, Any]]:
                pend = diag.load_pending(cid)
                pend["active_unfixed"] = {}
                diag.save_pending(cid, pend)
                return {cleared_key: dict(stale_entry)}

            with mock.patch.object(diag, "revalidate_map", side_effect=clear_all_stop):
                stop_all = run_inproc(
                    diag.cmd_stop_hook,
                    {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "turn 1"},
                )
            self.assertEqual(stop_all, {"decision": "stop"})
            self.assertEqual(diag.load_pending(cid)["active_unfixed"], {})

            # 4. Stop hook: partial clear -> continue with only surviving entry in reason.
            diag.save_pending(
                cid,
                {
                    "last_user_input": "turn 1",
                    "stop_continuations": 0,
                    "pending_inject": {},
                    "active_unfixed": {
                        cleared_key: {**stale_entry, "ts": now_ns},
                        kept_key: {**stale_entry, "ts": now_ns + 1},
                    },
                },
            )

            def clear_one_stop(_fmap: dict[str, Any], _dis: set[str]) -> dict[str, dict[str, Any]]:
                pend = diag.load_pending(cid)
                pend["active_unfixed"].pop(cleared_key, None)
                diag.save_pending(cid, pend)
                return {cleared_key: dict(stale_entry), kept_key: dict(stale_entry)}

            with mock.patch.object(diag, "revalidate_map", side_effect=clear_one_stop):
                stop_part = run_inproc(
                    diag.cmd_stop_hook,
                    {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "lastUserInput": "turn 1"},
                )
            self.assertEqual(stop_part["decision"], "continue")
            self.assertNotIn("cleared.py", stop_part["reason"])
            self.assertIn("kept.py", stop_part["reason"])
            after_stop_part = diag.load_pending(cid)
            self.assertNotIn(cleared_key, after_stop_part["active_unfixed"])
            self.assertIn(kept_key, after_stop_part["active_unfixed"])


if __name__ == "__main__":
    unittest.main()
