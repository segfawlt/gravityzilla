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
            self.assertIn("<verify-before-completion>", resp2["reason"])
            self.assertNotIn("<compound-check>", resp2["reason"])

    def test_compound_gate_narrows_to_errors_or_three_files(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_narrow_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            self._init_git_repo(repo)
            comp_home = root / "compound"

            def run_stop(cid: str, rows: list[dict[str, Any]]) -> tuple[dict[str, Any], list[dict[str, Any]]]:
                tp = root / f"{cid}.jsonl"
                tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
                payload = {
                    "conversationId": cid,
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
                audit_path = comp_home / "audit.jsonl"
                records = (
                    [json.loads(l) for l in audit_path.read_text(encoding="utf-8").splitlines() if l.strip()]
                    if audit_path.is_file()
                    else []
                )
                return json.loads(stdout.getvalue()), records

            # (a) 1-file edit + passing pytest + 0 errors -> stop & SKIPPED_ROUTINE
            res_a, recs_a = run_stop("cid-narrow-a", [
                {"step_index": 0, "type": "USER_INPUT", "content": "small tweak"},
                {"step_index": 1, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "app.py")}}]},
                {"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "ok"},
                {"step_index": 3, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "pytest -q"}}]},
                {"step_index": 4, "type": "GENERIC", "status": "DONE", "content": "Command exited with code 0"},
                {"step_index": 5, "type": "PLANNER_RESPONSE", "content": "Done."},
            ])
            self.assertEqual(res_a, {"decision": "stop"})
            self.assertEqual(recs_a[-1]["outcome"], "SKIPPED_ROUTINE")

            # (b) 1-file edit + error step -> bounces with <compound-check>
            res_b, _ = run_stop("cid-narrow-b", [
                {"step_index": 0, "type": "USER_INPUT", "content": "bug fix"},
                {"step_index": 1, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "app.py")}}]},
                {"step_index": 2, "type": "GENERIC", "status": "ERROR", "content": "failed"},
                {"step_index": 3, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "pytest -q"}}]},
                {"step_index": 4, "type": "GENERIC", "status": "DONE", "content": "Command exited with code 0"},
                {"step_index": 5, "type": "PLANNER_RESPONSE", "content": "Fixed."},
            ])
            self.assertEqual(res_b["decision"], "continue")
            self.assertIn("<compound-check>", res_b["reason"])

            # (c) 3-file verified edit with 0 errors -> bounces with <compound-check>
            res_c, _ = run_stop("cid-narrow-c", [
                {"step_index": 0, "type": "USER_INPUT", "content": "multi edit"},
                {"step_index": 1, "type": "PLANNER_RESPONSE", "tool_calls": [
                    {"name": "edit_file", "args": {"Path": str(repo / "a.py")}},
                    {"name": "edit_file", "args": {"Path": str(repo / "b.py")}},
                    {"name": "edit_file", "args": {"Path": str(repo / "c.py")}},
                ]},
                {"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "ok"},
                {"step_index": 3, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "git diff --check"}}]},
                {"step_index": 4, "type": "GENERIC", "status": "DONE", "content": "Command exited with code 0"},
                {"step_index": 5, "type": "PLANNER_RESPONSE", "content": "Updated."},
            ])
            self.assertEqual(res_c["decision"], "continue")
            self.assertIn("<compound-check>", res_c["reason"])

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

    def test_verification_whitelist_rejects_arbitrary_binaries_and_accepts_runners(self) -> None:
        recognized = [
            "pytest -q",
            "rtk pytest -q",
            "python3 -m unittest discover -s config/plugins/memory/tests -v",
            "python3 -m py_compile bin/agy-compound",
            "cargo test --workspace",
            "TERM=xterm-256color cargo +nightly nextest run",
            "cargo clippy --all-targets",
            "cargo fmt --check",
            "node --test config/plugins/margin/tests/margin.test.mjs",
            "node -c server.js",
            'node -c "config/plugins/margin/mcp/server.mjs"',
            "tsx -c 'src/index.ts'",
            'bash -c "cd pi && npm test"',
            "sh -c 'pytest -q'",
            "FOO=1 rtk cargo test",
            "timeout -k 5 30 pytest -q",
            "nice -n 10 pytest -q",
            "python3 -m json.tool config/plugins/memory/hooks.json",
            "bazel test //...",
            "meson test -C build",
            "nix flake check",
            "cmake --build build --target test",
            "(cd pi && npm test)",
            "env -u NODE_TEST_CONTEXT node --test tests/foo.test.mjs",
            "unset NODE_TEST_CONTEXT && node --test tests/foo.test.mjs",
            "npm test",
            "npm run check",
            "pnpm --filter app typecheck",
            "pnpm exec tsc --noEmit",
            "bun test",
            "npx vitest run",
            "uv run pytest",
            "./verify",
            "./verify-app --headless",
            "./verify.sh",
            "scripts/verify_e2e.py",
            "bash -n install.sh",
            "./install.sh --status --json",
            "git diff --check",
            'git -C "/tmp/my repo" --no-optional-locks diff --check',
            "gh pr checks 42",
        ]
        for cmd in recognized:
            with self.subTest(cmd=cmd):
                self.assertTrue(ac.is_verification_command(cmd), f"Expected recognized verification: {cmd}")

        rejected = [
            "./deploy.sh",
            "./setup_dev.sh",
            "./unknown_binary --flag",
            "my_custom_script",
            "/usr/local/bin/some_helper",
            "python3 scripts/seed_data.py",
            "python3 -c 'print(1)'",
            "node server.js",
            "node -e 'console.log(1)'",
            'bash -c "echo hello"',
            "~/.local/bin/agy-compound status",
            "~/.local/bin/agent-memory search foo",
            "npm install",
            "npm run dev",
            "pnpm add zod",
            "cargo fmt",
            "cargo run",
            "git status -sb",
            "git diff",
            "curl -fsSL http://127.0.0.1:8080/health",
            "test -f app.py",
            "[ -f app.py ]",
            "tmux list-sessions",
            "docker ps",
        ]
        for cmd in rejected:
            with self.subTest(cmd=cmd):
                self.assertFalse(ac.is_verification_command(cmd), f"Expected non-verification: {cmd}")

        with tempfile.TemporaryDirectory(prefix="agy_comp_subshell_end_") as sub_tmp:
            sub_repo = Path(sub_tmp)
            self.assertTrue(ac._cmd_ends_with_verification('bash -c "cd pi && npm test"', sub_repo))
            self.assertFalse(ac._cmd_ends_with_verification('bash -c "npm test && cp /tmp/a repo_file.py"', sub_repo))

        # End-to-end stop-hook: editing a file then running an arbitrary unknown script must still bounce verify gate.
        with tempfile.TemporaryDirectory(prefix="agy_comp_whitelist_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            self._init_git_repo(repo)
            comp_home = root / "compound"
            tp = root / "tx.jsonl"
            tp.write_text(
                json.dumps({"step_index": 0, "type": "USER_INPUT", "content": "tweak app"}) + "\n"
                + json.dumps({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "app.py")}}],
                }) + "\n"
                + json.dumps({"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "ok"}) + "\n"
                + json.dumps({
                    "step_index": 3,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{"name": "run_command", "args": {"CommandLine": "./unknown_helper.sh"}}],
                }) + "\n"
                + json.dumps({"step_index": 4, "type": "GENERIC", "status": "DONE", "content": "Command exited with code 0"}) + "\n"
                + json.dumps({"step_index": 5, "type": "PLANNER_RESPONSE", "content": "All done."}) + "\n",
                encoding="utf-8",
            )
            payload = {
                "conversationId": "cid-whitelist-e2e",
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
            resp = json.loads(stdout.getvalue())
            self.assertEqual(resp["decision"], "continue")
            self.assertIn("<verify-before-completion>", resp["reason"])


if __name__ == "__main__":
    unittest.main()
