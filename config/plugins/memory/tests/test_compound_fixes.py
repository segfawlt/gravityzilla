#!/usr/bin/env python3
"""Unit tests for `agy-compound` stop-hook repo inference, substantive edits gate, and extract persistence."""

from __future__ import annotations

import argparse
import importlib.machinery
import importlib.util
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[4]
COMPOUND_BIN = REPO_ROOT / "bin" / "agy-compound"

loader = importlib.machinery.SourceFileLoader("agy_compound_test_mod", str(COMPOUND_BIN))
spec = importlib.util.spec_from_loader("agy_compound_test_mod", loader)
assert spec is not None
ac = importlib.util.module_from_spec(spec)
loader.exec_module(ac)


class CompoundFixesTests(unittest.TestCase):
    def _init_git_repo(self, repo: Path) -> None:
        repo.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test"], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
        (repo / "app.py").write_text("print(1)\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "app.py"], check=True)
        subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)

    def test_zero_edit_turn_not_substantive_and_no_stop_bounce(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_zero_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            self._init_git_repo(repo)
            comp_home = root / "compound"
            tp = root / "transcript.jsonl"
            tp.write_text(
                json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "Run setup check"}) + "\n"
                + json.dumps({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "content": "running command",
                    "tool_calls": [{"name": "run_command", "args": {"CommandLine": "mkdir -p tmp_out"}}],
                }) + "\n"
                + json.dumps({"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "ok"}) + "\n"
                + json.dumps({"step_index": 3, "type": "PLANNER_RESPONSE", "content": "Done checking."}) + "\n",
                encoding="utf-8",
            )
            an = ac.analyze_transcript_turns(tp, cid="cid-zero-1", repo_root=repo, cwd=str(repo))
            self.assertEqual(len(an["turns"]), 1)
            self.assertEqual(an["turns"][0]["repo_code_edits"], [])
            self.assertFalse(an["turns"][0]["substantive"])

            payload = {
                "conversationId": "cid-zero-1",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": True,
                "cwd": str(repo),
                "transcriptPath": str(tp),
            }
            stdout = io.StringIO()
            with mock.patch.object(ac, "COMPOUND_HOME", comp_home), mock.patch.object(
                ac, "STATE_FILE", comp_home / "state.json"
            ), mock.patch.object(ac, "STATE_LOCK", comp_home / "state.lock"), mock.patch.object(
                ac, "AUDIT_FILE", comp_home / "audit.jsonl"
            ), mock.patch.object(ac, "AUDIT_LOCK", comp_home / "audit.lock"), mock.patch.object(
                ac, "LOG_FILE", comp_home / "compound.log"
            ), mock.patch.object(ac, "SESSIONS_DIR", comp_home / "sessions"), mock.patch.object(
                ac, "_read_hook_payload", return_value=payload
            ), mock.patch("sys.stdout", stdout):
                rc = ac.cmd_stop_hook(argparse.Namespace())
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(stdout.getvalue()), {"decision": "stop"})

    def test_stop_hook_no_os_getcwd_fallback_infers_or_exits_cleanly(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_cwd_") as tmp:
            root = Path(tmp)
            repo = root / "repo_a"
            self._init_git_repo(repo)
            other_cwd = root / "unrelated_repo"
            self._init_git_repo(other_cwd)
            comp_home = root / "compound"

            # Case 1: No cwd in payload, transcript has no repo paths -> must NOT fall back to os.getcwd() (other_cwd)
            tp_empty = root / "empty_tx.jsonl"
            tp_empty.write_text(
                json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "hello"}) + "\n"
                + json.dumps({"step_index": 1, "type": "PLANNER_RESPONSE", "content": "hi"}) + "\n",
                encoding="utf-8",
            )
            stdout1 = io.StringIO()
            payload1 = {
                "conversationId": "cid-nocwd-1",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": True,
                "transcriptPath": str(tp_empty),
            }
            with mock.patch.object(ac, "COMPOUND_HOME", comp_home), mock.patch.object(
                ac, "STATE_FILE", comp_home / "state.json"
            ), mock.patch.object(ac, "STATE_LOCK", comp_home / "state.lock"), mock.patch.object(
                ac, "AUDIT_FILE", comp_home / "audit.jsonl"
            ), mock.patch.object(ac, "AUDIT_LOCK", comp_home / "audit.lock"), mock.patch.object(
                ac, "LOG_FILE", comp_home / "compound.log"
            ), mock.patch.object(ac, "SESSIONS_DIR", comp_home / "sessions"), mock.patch(
                "os.getcwd", side_effect=AssertionError("cmd_stop_hook must not call os.getcwd()")
            ), mock.patch.object(ac, "_read_hook_payload", return_value=payload1), mock.patch("sys.stdout", stdout1):
                rc = ac.cmd_stop_hook(argparse.Namespace())
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(stdout1.getvalue()), {"decision": "stop"})
            self.assertFalse((comp_home / "audit.jsonl").exists())

            # Case 2: No cwd in payload, transcript edits repo_a/app.py -> inferred via _infer_repo_from_transcript()
            tp_repo = root / "repo_tx.jsonl"
            tp_repo.write_text(
                json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "fix app"}) + "\n"
                + json.dumps({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "content": "editing",
                    "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "app.py")}}],
                }) + "\n"
                + json.dumps({"step_index": 2, "type": "PLANNER_RESPONSE", "content": "fixed"}) + "\n",
                encoding="utf-8",
            )
            stdout2 = io.StringIO()
            payload2 = {
                "conversationId": "cid-infer-2",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": True,
                "transcriptPath": str(tp_repo),
            }
            with mock.patch.object(ac, "COMPOUND_HOME", comp_home), mock.patch.object(
                ac, "STATE_FILE", comp_home / "state.json"
            ), mock.patch.object(ac, "STATE_LOCK", comp_home / "state.lock"), mock.patch.object(
                ac, "AUDIT_FILE", comp_home / "audit.jsonl"
            ), mock.patch.object(ac, "AUDIT_LOCK", comp_home / "audit.lock"), mock.patch.object(
                ac, "LOG_FILE", comp_home / "compound.log"
            ), mock.patch.object(ac, "SESSIONS_DIR", comp_home / "sessions"), mock.patch(
                "os.getcwd", side_effect=AssertionError("cmd_stop_hook must not call os.getcwd()")
            ), mock.patch.object(ac, "_read_hook_payload", return_value=payload2), mock.patch("sys.stdout", stdout2):
                rc2 = ac.cmd_stop_hook(argparse.Namespace())
            self.assertEqual(rc2, 0)
            resp2 = json.loads(stdout2.getvalue())
            self.assertEqual(resp2["decision"], "continue")
            self.assertIn("app.py", resp2["reason"])

    def test_cmd_extract_atomic_persistence_and_no_duplicate_slugs(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_ext_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            self._init_git_repo(repo)
            comp_home = root / "compound"
            ldir = repo / "docs" / "learnings"
            ldir.mkdir(parents=True)
            (ldir / "README.md").write_text("# Learnings Index\n\n## logic-errors/\n\n", encoding="utf-8")

            tp = root / "tx.jsonl"
            tp.write_text(
                json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "fix bug"}) + "\n"
                + json.dumps({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "content": "edit",
                    "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "app.py")}}],
                }) + "\n"
                + json.dumps({"step_index": 2, "type": "PLANNER_RESPONSE", "content": "done"}) + "\n",
                encoding="utf-8",
            )

            fake_resp = {
                "conversation_id": "eeeeeeee-1111-2222-3333-444444444444",
                "structured_output": {
                    "lessons": [
                        {
                            "qualifies": True,
                            "category": "logic-errors",
                            "slug": "avoid-cwd-fallback-in-hooks",
                            "title": "Avoid os.getcwd fallback in stop hooks",
                            "tags": ["hooks", "cwd"],
                            "summary": "Infer repository root from transcript tool paths rather than os.getcwd().",
                            "skip_reason": "",
                        },
                        {
                            "qualifies": False,
                            "category": "logic-errors",
                            "slug": "routine-tweak",
                            "title": "Routine tweak",
                            "tags": [],
                            "summary": "Not durable",
                            "skip_reason": "trivial",
                        },
                    ]
                },
            }

            class _Proc:
                returncode = 0
                stdout = json.dumps(fake_resp)
                stderr = ""

            orig_run = subprocess.run

            def _fake_run(cmd: list[str], *a: Any, **kw: Any) -> Any:
                if cmd and cmd[0] == "/usr/bin/true":
                    return _Proc()
                return orig_run(cmd, *a, **kw)

            with mock.patch.object(ac, "COMPOUND_HOME", comp_home), mock.patch.object(
                ac, "STATE_FILE", comp_home / "state.json"
            ), mock.patch.object(ac, "STATE_LOCK", comp_home / "state.lock"), mock.patch.object(
                ac, "AUDIT_FILE", comp_home / "audit.jsonl"
            ), mock.patch.object(ac, "AUDIT_LOCK", comp_home / "audit.lock"), mock.patch.object(
                ac, "LOG_FILE", comp_home / "compound.log"
            ), mock.patch.object(ac, "SESSIONS_DIR", comp_home / "sessions"), mock.patch.object(
                ac, "resolve_transcript_path", return_value=tp
            ), mock.patch.object(ac, "_find_agy_binary", return_value="/usr/bin/true"), mock.patch.object(
                ac, "_snapshot_agy_state", return_value=({}, {})
            ), mock.patch.object(ac, "_discover_new_worker_cids", return_value=set()), mock.patch.object(
                ac, "purge_ephemeral_conversations", return_value=0
            ), mock.patch("subprocess.run", side_effect=_fake_run):
                # 1. --dry-run must NOT write files
                rc_dry = ac.cmd_extract(argparse.Namespace(cid="cid-ext-1", cwd=str(repo), dry_run=True, force=False, quiet=True))
                self.assertEqual(rc_dry, 0)
                target_md = ldir / "logic-errors" / "avoid-cwd-fallback-in-hooks.md"
                self.assertFalse(target_md.exists())

                # 2. Real extract writes file with ## References\n0 and updates README.md
                rc_real = ac.cmd_extract(argparse.Namespace(cid="cid-ext-1", cwd=str(repo), dry_run=False, force=False, quiet=True))
                self.assertEqual(rc_real, 0)
                self.assertTrue(target_md.is_file())
                md_text = target_md.read_text(encoding="utf-8")
                self.assertIn("## References\n0", md_text)
                readme_text = (ldir / "README.md").read_text(encoding="utf-8")
                self.assertEqual(readme_text.count("avoid-cwd-fallback-in-hooks.md"), 1)

                # 3. Re-running extract must NOT duplicate slug in README.md or overwrite
                rc_dup = ac.cmd_extract(argparse.Namespace(cid="cid-ext-1", cwd=str(repo), dry_run=False, force=False, quiet=True))
                self.assertEqual(rc_dup, 0)
                readme_after = (ldir / "README.md").read_text(encoding="utf-8")
                self.assertEqual(readme_after.count("avoid-cwd-fallback-in-hooks.md"), 1)

                # 4. Default state mode remains "gate"
                self.assertEqual(ac.DEFAULT_STATE["mode"], "gate")

    def test_promote_candidates_threshold_two_and_status_output(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_thresh_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            self._init_git_repo(repo)
            comp_home = root / "compound"
            ldir = repo / "docs" / "learnings"
            cat = ldir / "logic-errors"
            cat.mkdir(parents=True)

            docs = [
                ("ref-zero.md", "Zero refs lesson", 0),
                ("ref-one.md", "One ref lesson", 1),
                ("ref-two.md", "Two refs lesson", 2),
                ("ref-three.md", "Three refs lesson", 3),
                ("ref-two-promoted.md", "[PROMOTED] Already promoted", 2),
            ]
            readme_lines = ["# Learnings Index", "", "## logic-errors/", ""]
            for fname, title, refs in docs:
                (cat / fname).write_text(
                    "\n".join([
                        "---",
                        f"title: {json.dumps(title)}",
                        "category: logic-errors",
                        "tags: [test]",
                        "date: 2026-12-10",
                        "---",
                        "",
                        f"# {title}",
                        "",
                        "## References",
                        "",
                        str(refs),
                        "",
                    ]),
                    encoding="utf-8",
                )
                readme_lines.append(f"- [{title}](./logic-errors/{fname}) — summary. `#test`")
            (ldir / "README.md").write_text("\n".join(readme_lines) + "\n", encoding="utf-8")

            self.assertEqual(ac.PROMOTE_MIN_REFS, 2)
            tree = ac.inspect_learnings_tree(repo)
            candidate_rels = [rel for rel, _refs, _title in tree["promote_candidates"]]
            self.assertEqual(
                sorted(candidate_rels),
                [
                    "docs/learnings/logic-errors/ref-three.md",
                    "docs/learnings/logic-errors/ref-two.md",
                ],
            )

            stdout = io.StringIO()
            with mock.patch.object(ac, "COMPOUND_HOME", comp_home), mock.patch.object(
                ac, "STATE_FILE", comp_home / "state.json"
            ), mock.patch.object(ac, "STATE_LOCK", comp_home / "state.lock"), mock.patch.object(
                ac, "AUDIT_FILE", comp_home / "audit.jsonl"
            ), mock.patch.object(ac, "AUDIT_LOCK", comp_home / "audit.lock"), mock.patch.object(
                ac, "LOG_FILE", comp_home / "compound.log"
            ), mock.patch.object(ac, "SESSIONS_DIR", comp_home / "sessions"), mock.patch(
                "sys.stdout", stdout
            ):
                rc = ac.cmd_status(argparse.Namespace(cwd=str(repo)))
            self.assertEqual(rc, 0)
            out = stdout.getvalue()
            self.assertIn("promote candidates (References >= 2):", out)
            self.assertIn("docs/learnings/logic-errors/ref-two.md", out)
            self.assertIn("docs/learnings/logic-errors/ref-three.md", out)
            self.assertNotIn("ref-one.md", out)
            self.assertNotIn("ref-two-promoted.md", out)


if __name__ == "__main__":
    unittest.main()
