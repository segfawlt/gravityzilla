#!/usr/bin/env python3
"""Unit tests for memory fixes: subagent detection, drift pruning, skill retirement, deduplication, and proto cleanup."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import io
import json
import os
import sqlite3
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[4]
AGENT_MEMORY_PATH = REPO_ROOT / "bin" / "agent-memory"
AGY_COMPOUND_PATH = REPO_ROOT / "bin" / "agy-compound"


def _load_script_module(name: str, path: Path) -> Any:
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


am = _load_script_module("agent_memory_fixes_mod", AGENT_MEMORY_PATH)
ac = _load_script_module("agy_compound_fixes_mod", AGY_COMPOUND_PATH)


def _encode_varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def _encode_proto_map_entry(cid: str, payload: bytes) -> bytes:
    key_bytes = cid.encode("ascii")
    inner = b"\x0a" + _encode_varint(len(key_bytes)) + key_bytes + b"\x12" + _encode_varint(len(payload)) + payload
    return b"\x0a" + _encode_varint(len(inner)) + inner


class MemoryFixesTests(unittest.TestCase):
    def test_subagent_detection_avoids_false_positives_on_normal_sibling(self) -> None:
        parent_cid = "11111111-1111-1111-1111-111111111111"
        normal_new_cid = "22222222-2222-2222-2222-222222222222"
        child_cid = "33333333-3333-3333-3333-333333333333"

        with tempfile.TemporaryDirectory(prefix="agy_subagent_det_") as tmp:
            root = Path(tmp)
            mem_root = root / "memories"
            g_root = root / ".gemini"
            repo_dir = root / "repo"
            repo_dir.mkdir(parents=True)

            with mock.patch.object(am, "MEM_ROOT", mem_root), mock.patch.object(
                am, "DB_PATH", mem_root / "memory.db"
            ), mock.patch.object(am, "LOG_PATH", mem_root / "memory.log"):
                conn = am.open_db()
                now = time.time()
                conn.execute(
                    "INSERT INTO session_workspaces VALUES (?, ?, ?, ?)",
                    (parent_cid, str(repo_dir), "--repo--", now),
                )
                conn.commit()

                tpath = g_root / "antigravity" / "brain" / parent_cid / ".system_generated" / "logs" / "transcript.jsonl"
                tpath.parent.mkdir(parents=True, exist_ok=True)
                # Case 1: sibling recently ran read_file and answered -> NOT spawning
                tpath.write_text(
                    json.dumps({"type": "USER_INPUT", "content": "check file"}) + "\n"
                    + json.dumps({
                        "type": "PLANNER_RESPONSE",
                        "content": "Done.",
                        "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}],
                    }) + "\n",
                    encoding="utf-8",
                )
                self.assertFalse(
                    am.looks_like_subagent_session(conn, normal_new_cid, repo_dir, gemini_root=g_root)
                )

                # Case 2: sibling's last PLANNER_RESPONSE invoked invoke_subagent and has not returned yet
                tpath.write_text(
                    json.dumps({"type": "USER_INPUT", "content": "check file"}) + "\n"
                    + json.dumps({
                        "type": "PLANNER_RESPONSE",
                        "content": "",
                        "tool_calls": [{"name": "invoke_subagent", "args": {"Role": "Scout"}}],
                    }) + "\n",
                    encoding="utf-8",
                )
                self.assertTrue(
                    am.looks_like_subagent_session(conn, child_cid, repo_dir, gemini_root=g_root)
                )

                # Case 3: invoke_subagent resolved for a different cid -> new tab is NOT a subagent
                tpath.write_text(
                    json.dumps({
                        "type": "PLANNER_RESPONSE",
                        "content": "",
                        "tool_calls": [{"name": "invoke_subagent", "args": {"Role": "Scout"}}],
                    }) + "\n"
                    + json.dumps({
                        "type": "TOOL_RESULT",
                        "content": 'Created the following subagent:\n{"conversationId": "44444444-4444-4444-4444-444444444444"}',
                    }) + "\n",
                    encoding="utf-8",
                )
                self.assertFalse(
                    am.looks_like_subagent_session(conn, normal_new_cid, repo_dir, gemini_root=g_root)
                )

                # Case 4: explicit subagent descriptor file on disk -> True even without sibling
                sub_meta = g_root / "antigravity" / "brain" / parent_cid / ".system_generated" / "subagents" / f"{child_cid}.json"
                sub_meta.parent.mkdir(parents=True, exist_ok=True)
                sub_meta.write_text("{}", encoding="utf-8")
                self.assertTrue(
                    am.looks_like_subagent_session(None, child_cid, repo_dir, gemini_root=g_root)
                )
                self.assertTrue(
                    am.looks_like_subagent_session(None, normal_new_cid, repo_dir, payload={"isSubagent": True}, gemini_root=g_root)
                )
                conn.close()

    def test_prune_proto_summary_map_and_annotations(self) -> None:
        stub_cid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
        keep_cid = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
        with tempfile.TemporaryDirectory(prefix="agy_proto_prune_") as tmp:
            root = Path(tmp)
            cli_dir = root / "antigravity-cli"
            cli_dir.mkdir(parents=True)
            pb_path = cli_dir / "jetbox_summaries_proto.pb"

            keep_entry = _encode_proto_map_entry(keep_cid, b"\x0a\x09keep-chat")
            stub_entry = _encode_proto_map_entry(stub_cid, b"\x0a\x00")
            trailing_field = b"\x10\x2a"  # field #2 varint 42
            raw_pb = keep_entry + stub_entry + trailing_field
            pb_path.write_bytes(raw_pb)

            ann = cli_dir / "annotations" / f"{stub_cid}.pbtxt"
            ann.parent.mkdir(parents=True)
            ann.write_text("last_view_time {}", encoding="utf-8")

            # Default purge removes non-binary artifacts without mutating live protobuf summary maps.
            purged = am.purge_ephemeral_conversations({stub_cid}, gemini_root=root, products=("antigravity-cli",))
            self.assertEqual(purged, 1)
            self.assertFalse(ann.exists())
            self.assertEqual(pb_path.read_bytes(), raw_pb)

            # Explicit opt-in prune_proto=True still prunes map entries losslessly.
            purged_opt = am.purge_ephemeral_conversations(
                {stub_cid}, gemini_root=root, products=("antigravity-cli",), prune_proto=True
            )
            self.assertEqual(purged_opt, 1)
            self.assertEqual(pb_path.read_bytes(), keep_entry + trailing_field)

            # Corrupt wire bytes must abort cleanly without touching file
            corrupt = cli_dir / "agyhub_summaries_proto.pb"
            corrupt_bytes = b"\x0a\xff\xff"
            corrupt.write_bytes(corrupt_bytes)
            self.assertEqual(ac._prune_proto_summary_map(corrupt, {keep_cid}), 0)
            self.assertEqual(corrupt.read_bytes(), corrupt_bytes)

    def test_remove_prior_thread_artifacts_and_doctor_dedupe(self) -> None:
        tid = "agy:12345678-1111-2222-3333-444444444444"
        other_tid = "agy:87654321-1111-2222-3333-444444444444"
        with tempfile.TemporaryDirectory(prefix="agy_dedupe_") as tmp:
            root = Path(tmp)
            mem_root = root / "memories"
            ws_dir = mem_root / "--repo--"
            rdir = ws_dir / "rollout_summaries"
            rdir.mkdir(parents=True)

            old_r = rdir / "2026-11-28_12345678_old-slug.md"
            new_r = rdir / "2026-11-29_12345678_new-slug.md"
            other_r = rdir / "2026-11-28_87654321_other.md"
            old_r.write_text(f"# old ({tid})\n\nold\n", encoding="utf-8")
            new_r.write_text(f"# new ({tid})\n\nnew\n", encoding="utf-8")
            other_r.write_text(f"# other ({other_tid})\n\nkeep\n", encoding="utf-8")
            os.utime(old_r, (1000, 1000))
            os.utime(new_r, (2000, 2000))

            raw = ws_dir / "raw_memories.md"
            raw.write_text(
                f"\n## 2026-11-28 ({tid} — old-slug)\n\nold note\n"
                f"\n## 2026-11-28 ({other_tid} — other)\n\nkeep note\n"
                f"\n## 2026-11-29 ({tid} — new-slug)\n\nnew note\n",
                encoding="utf-8",
            )

            with mock.patch.object(am, "MEM_ROOT", mem_root), mock.patch.object(
                am, "DB_PATH", mem_root / "memory.db"
            ), mock.patch.object(am, "LOG_PATH", mem_root / "memory.log"):
                conn = am.open_db()
                conn.execute(
                    "INSERT INTO processed_threads VALUES (?, 'agy', '--repo--', 1000, 'extracted', 1, ?, '2026-11-28')",
                    (tid, str(old_r)),
                )
                conn.commit()
                dup_r, dup_raw = am._dedupe_workspace_rollouts(ws_dir, conn, fix=False)
                self.assertEqual((dup_r, dup_raw), (1, 1))

                rem_r, rem_raw = am._dedupe_workspace_rollouts(ws_dir, conn, fix=True)
                self.assertEqual((rem_r, rem_raw), (1, 1))
                self.assertFalse(old_r.exists())
                self.assertTrue(new_r.exists())
                self.assertTrue(other_r.exists())
                raw_after = raw.read_text(encoding="utf-8")
                self.assertNotIn("old note", raw_after)
                self.assertIn("new note", raw_after)
                self.assertIn("keep note", raw_after)
                row = conn.execute("SELECT rollout_file FROM processed_threads WHERE thread_id = ?", (tid,)).fetchone()
                self.assertEqual(row[0], str(new_r))

                # Also verify _remove_prior_thread_artifacts on re-distillation
                removed = am._remove_prior_thread_artifacts(ws_dir, tid, str(new_r))
                self.assertEqual(removed, 1)
                self.assertFalse(new_r.exists())
                self.assertNotIn("new note", raw.read_text(encoding="utf-8"))
                self.assertIn("keep note", raw.read_text(encoding="utf-8"))
                conn.close()

    def test_stage2_drift_context_and_skill_retirement(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_stage2_drift_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            repo.mkdir()
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Tester"], check=True)

            (repo / "src").mkdir()
            (repo / "src" / "app.ts").write_text("export const port = 3000;\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)
            old_sha = subprocess.run(
                ["git", "-C", str(repo), "rev-parse", "--short", "HEAD"],
                capture_output=True, text=True, check=True
            ).stdout.strip()

            (repo / "src" / "app.ts").write_text("export const port = 3001;\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "bump port"], check=True)
            new_sha = subprocess.run(
                ["git", "-C", str(repo), "rev-parse", "--short", "HEAD"],
                capture_output=True, text=True, check=True
            ).stdout.strip()

            ws_dir = root / "memories" / "--repo--"
            ws_dir.mkdir(parents=True)
            (ws_dir / "MEMORY.md").write_text(
                f"# Repo\n- Server listens on 3000 in `src/app.ts` `(verified: {old_sha})`.\n",
                encoding="utf-8",
            )
            (ws_dir / "skills" / "obsolete-skill").mkdir(parents=True)
            (ws_dir / "skills" / "obsolete-skill" / "SKILL.md").write_text("---\nname: obsolete-skill\n---\nold\n", encoding="utf-8")
            (ws_dir / "skills" / "keep-skill").mkdir(parents=True)
            (ws_dir / "skills" / "keep-skill" / "SKILL.md").write_text("---\nname: keep-skill\n---\nkeep\n", encoding="utf-8")

            captured_prompts: list[str] = []

            def _fake_llm(prompt: str, schema: dict[str, Any], model: str, timeout: int = 90) -> dict[str, Any]:
                captured_prompts.append(prompt)
                return {
                    "memory_summary": "A concise canonical summary paragraph describing port 3001 and current repository invariants cleanly.",
                    "memory_md": (
                        f"# Repo\n"
                        f"- Server listens on port 3001 in `src/app.ts` `(verified: {new_sha})`.\n"
                        f"- Verified cleanly against live diff during Stage-2 consolidation."
                    ),
                    "skills": [],
                    "retire_skills": ["obsolete-skill"],
                }

            with mock.patch.object(am, "call_llm_json", side_effect=_fake_llm), mock.patch.object(
                am, "LOG_PATH", root / "memory.log"
            ):
                ok = am.run_stage2(ws_dir, model="test-model", repo_dir=repo)
            self.assertTrue(ok)
            self.assertEqual(len(captured_prompts), 1)
            self.assertIn("DRIFT & STALENESS REPORT (MUST RESOLVE)", captured_prompts[0])
            self.assertIn("export const port = 3001;", captured_prompts[0])
            self.assertFalse((ws_dir / "skills" / "obsolete-skill").exists())
            self.assertTrue((ws_dir / "skills" / "keep-skill" / "SKILL.md").is_file())
            self.assertEqual(am.load_workspace_meta(ws_dir).get("last_drift_sync_sha"), new_sha)

            # save_workspace_meta without extra must preserve last_drift_sync_sha
            am.save_workspace_meta(ws_dir, repo)
            self.assertEqual(am.load_workspace_meta(ws_dir).get("last_drift_sync_sha"), new_sha)

            # Multi-SHA line: old unreferenced sha + new verified sha for modified file must report verified
            (repo / "src" / "other.ts").write_text("export const o = 1;\n", encoding="utf-8")
            (ws_dir / "MEMORY.md").write_text(
                f"# Repo\n- Uses `src/other.ts` `(verified: {old_sha})`. Updated `src/app.ts` `(verified: {new_sha})`.\n",
                encoding="utf-8",
            )
            drift_after = am.check_memory_drift(ws_dir, repo)
            self.assertEqual(len(drift_after), 1)
            self.assertEqual(drift_after[0]["status"], "verified")

    def test_workspace_uri_parsing_untracked_fifo_and_legacy_merge(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_uris_merge_") as tmp:
            root = Path(tmp)
            home = root / "home"
            mem_root = home / ".agents" / "memories"
            g_root = home / ".gemini"
            projects = home / "Projects"
            repo = projects / "SideProject" / "scorm-assistant"
            repo.mkdir(parents=True)
            (repo / ".git").mkdir()

            canon_slug = f"--{str(repo.resolve()).strip('/').replace('/', '-')}--"
            canon_dir = mem_root / canon_slug
            canon_dir.mkdir(parents=True)
            (canon_dir / "workspace.json").write_text(json.dumps({"workspace_path": str(repo)}), encoding="utf-8")

            legacy_dir = mem_root / "--Projects-scorm-assistant--"
            (legacy_dir / "rollout_summaries").mkdir(parents=True)
            (legacy_dir / "rollout_summaries" / "2026-11-01_abcd1234_old.md").write_text("old\n", encoding="utf-8")

            desk_sum = g_root / "antigravity" / "conversation_summaries.db"
            desk_sum.parent.mkdir(parents=True)
            with sqlite3.connect(desk_sum) as sc:
                sc.execute("CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, workspace_uris TEXT NOT NULL DEFAULT '')")
                sc.execute(
                    "INSERT INTO conversation_summaries VALUES (?, ?)",
                    ("cid-desk-1", json.dumps([f"file://{repo}"])),
                )
                sc.commit()

            with mock.patch.object(am, "HOME", home), mock.patch.object(
                am, "MEM_ROOT", mem_root
            ), mock.patch.object(am, "DB_PATH", mem_root / "memory.db"), mock.patch.object(
                am, "LOG_PATH", mem_root / "memory.log"
            ):
                conn = am.open_db()
                self.assertFalse(am.should_auto_track_workspace(projects))
                with mock.patch.object(
                    am,
                    "should_auto_track_workspace",
                    side_effect=lambda p: am.resolve_workspace_root(p) != projects.resolve(),
                ):
                    ws_map = am.load_history_workspace_map(conn, gemini_root=g_root)
                self.assertEqual(ws_map.get("cid-desk-1"), str(repo.resolve()))

                dups, merged = am._merge_legacy_memory_dirs(conn, fix=True)
                self.assertEqual(merged, 1)
                self.assertEqual(dups, [f"--Projects-scorm-assistant-- -> {canon_slug}"])
                self.assertFalse(legacy_dir.exists())
                self.assertTrue((canon_dir / "rollout_summaries" / "2026-11-01_abcd1234_old.md").is_file())

                # Moved repo with existing --home-...-Projects-- container must merge into --home-...-Projects-<name>--, never container
                container_dir = mem_root / f"--{str(projects.resolve()).strip('/').replace('/', '-')}--"
                container_dir.mkdir(parents=True)
                moved_canon = mem_root / f"--{str((projects / 'agy-stats').resolve()).strip('/').replace('/', '-')}--"
                moved_canon.mkdir(parents=True)
                moved_legacy = mem_root / "--Projects-agy-stats--"
                moved_legacy.mkdir(parents=True)
                dups2, merged2 = am._merge_legacy_memory_dirs(conn, fix=True)
                self.assertEqual(merged2, 1)
                self.assertEqual(dups2, [f"--Projects-agy-stats-- -> {moved_canon.name}"])
                conn.close()

    def test_cmd_sync_fifo_untracked_and_drift_loop_guard(self) -> None:
        old_cid = "11111111-aaaa-bbbb-cccc-111111111111"
        new_cid = "22222222-aaaa-bbbb-cccc-222222222222"
        untracked_cid = "33333333-aaaa-bbbb-cccc-333333333333"
        with tempfile.TemporaryDirectory(prefix="agy_sync_fifo_") as tmp:
            root = Path(tmp)
            home = root / "home"
            mem_root = home / ".agents" / "memories"
            g_root = home / ".gemini"
            repo = home / "Projects" / "demo-app"
            repo.mkdir(parents=True)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Tester"], check=True)
            (repo / "a.ts").write_text("export const x = 1;\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)
            head_sha = subprocess.run(
                ["git", "-C", str(repo), "rev-parse", "--short", "HEAD"],
                capture_output=True, text=True, check=True,
            ).stdout.strip()

            broot = g_root / "antigravity" / "brain"
            now = time.time()
            for cid, age in ((old_cid, 7200), (new_cid, 3600), (untracked_cid, 3600)):
                t = broot / cid / ".system_generated" / "logs" / "transcript.jsonl"
                t.parent.mkdir(parents=True, exist_ok=True)
                t.write_text(
                    json.dumps({"type": "USER_INPUT", "content": f"hello {cid}"}) + "\n"
                    + json.dumps({"type": "PLANNER_RESPONSE", "content": "ok"}) + "\n"
                    + json.dumps({"type": "USER_INPUT", "content": "more"}) + "\n"
                    + json.dumps({"type": "PLANNER_RESPONSE", "content": "done"}) + "\n",
                    encoding="utf-8",
                )
                os.utime(t, (now - age, now - age))

            slug = am.cwd_to_slug(repo)
            ws_dir = mem_root / slug
            ws_dir.mkdir(parents=True)
            (ws_dir / "MEMORY.md").write_text(
                f"# Demo\n- Constant x in `a.ts` `(verified: {head_sha})`.\n" + (" " * 40),
                encoding="utf-8",
            )
            am.save_workspace_meta(ws_dir, repo)

            seen_stage1_order: list[str] = []

            def _fake_stage1(tid: str, *_args: Any, **_kwargs: Any) -> dict[str, Any]:
                seen_stage1_order.append(tid)
                return {"rollout_summary": "summary", "rollout_slug": "s", "raw_memory": "raw"}

            def _fake_stage2(wdir: Path, model: str, repo_dir: Path | None = None) -> bool:
                am.save_workspace_meta(wdir, repo, {"last_drift_sync_sha": head_sha})
                return True

            with mock.patch.object(am, "HOME", home), mock.patch.object(
                am, "MEM_ROOT", mem_root
            ), mock.patch.object(am, "DB_PATH", mem_root / "memory.db"), mock.patch.object(
                am, "LOCK_PATH", mem_root / "sync.lock"
            ), mock.patch.object(am, "STATE_PATH", mem_root / "state.json"), mock.patch.object(
                am, "LOG_PATH", mem_root / "memory.log"
            ), mock.patch.object(
                am, "PI_SESSIONS_DIR", root / "none"
            ), mock.patch.object(
                am, "_iter_agy_brain_dirs", return_value=[broot]
            ), mock.patch.object(
                am, "should_auto_track_workspace", side_effect=lambda p: am.resolve_workspace_root(p) == repo.resolve()
            ), mock.patch.object(
                am, "load_history_workspace_map", return_value={old_cid: str(repo), new_cid: str(repo)}
            ), mock.patch.object(
                am, "_find_reapable_zero_step_stubs", return_value=(set(), 0)
            ), mock.patch.object(
                am, "sync_skills_json", return_value=0
            ), mock.patch.object(
                am, "run_stage1", side_effect=_fake_stage1
            ), mock.patch.object(
                am, "run_stage2", side_effect=_fake_stage2
            ):
                args = am.argparse.Namespace(cwd=None, max_sessions=1, force=False, quiet=True)
                rc = am.cmd_sync(args)
                self.assertEqual(rc, 0)
                # FIFO: oldest idle session (old_cid) must be picked before new_cid
                self.assertEqual(seen_stage1_order, [f"agy:{old_cid}"])
                conn = am.open_db()
                row = conn.execute(
                    "SELECT stage1_status FROM processed_threads WHERE thread_id = ?",
                    (f"agy:{untracked_cid}",),
                ).fetchone()
                conn.close()
                self.assertIsNotNone(row)
                self.assertEqual(row[0], "untracked")

                # Drift loop guard: commit a change to a.ts so MEMORY.md drifts; first sync runs Stage 2, second skips
                (repo / "a.ts").write_text("export const x = 2;\n", encoding="utf-8")
                subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
                subprocess.run(["git", "-C", str(repo), "commit", "-qm", "update x"], check=True)
                new_sha = subprocess.run(
                    ["git", "-C", str(repo), "rev-parse", "--short", "HEAD"],
                    capture_output=True, text=True, check=True,
                ).stdout.strip()
                stage2_calls: list[str] = []

                def _track_stage2(wdir: Path, model: str, repo_dir: Path | None = None) -> bool:
                    stage2_calls.append(wdir.name)
                    am.save_workspace_meta(wdir, repo, {"last_drift_sync_sha": new_sha})
                    return True

                with mock.patch.object(am, "run_stage2", side_effect=_track_stage2):
                    args_no_cands = am.argparse.Namespace(cwd=slug and str(repo), max_sessions=0, force=False, quiet=True)
                    am.cmd_sync(args_no_cands)
                    self.assertEqual(stage2_calls, [slug])
                    # Second run on same HEAD must NOT re-trigger Stage 2 even though MEMORY.md still mentions old_sha
                    am.cmd_sync(args_no_cands)
                    self.assertEqual(stage2_calls, [slug])

    def test_compound_shell_parser_skips_inline_code_and_external_vars(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_comp_parse_") as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir(parents=True)
            ext_dir = Path(tmp) / "scratch"
            ext_dir.mkdir(parents=True)

            # Multiline python3 -c '...' with >=, >, >>, << bitshifts, rm, nested quotes (raw & JSON-quoted)
            py_cmd = (
                "python3 -c '\n"
                "import json\n"
                "if dt.minute >= 35 and (x >> 5) > 0 and (1 << 21):\n"
                "    print(\"ok\", 'a')\n"
                "'"
            )
            self.assertFalse(ac.is_mutating_command(py_cmd, repo))
            self.assertFalse(ac.is_mutating_command(ac._unwrap_arg_str(py_cmd), repo))
            self.assertFalse(ac.is_mutating_command(ac._unwrap_arg_str(json.dumps(py_cmd)), repo))

            py_dq = 'python3 -c "\nassert x >= 1 and y > 0\n"'
            self.assertFalse(ac.is_mutating_command(py_dq, repo))
            self.assertFalse(ac.is_mutating_command(ac._unwrap_arg_str(py_dq), repo))

            # Variable-assigned external paths & mktemp must not count as repo mutations
            ext_var_cmd = f'LOG="{ext_dir}/live.log"\nrm -f "$LOG"\npnpm dev > "$LOG" 2>&1 &'
            self.assertFalse(ac.is_mutating_command(ext_var_cmd, repo))

            mktemp_cmd = 'TMP=$(mktemp -d) && ./bin/tool --dir "$TMP" && rm -rf "$TMP"'
            self.assertFalse(ac.is_mutating_command(mktemp_cmd, repo))

            # Real repo mutations must still classify as mutating
            self.assertTrue(ac.is_mutating_command("echo hi > repo.txt", repo))
            self.assertTrue(ac.is_mutating_command('LOG=repo.log\necho x > "$LOG"', repo))
            self.assertTrue(ac.is_mutating_command("sed -i 's/a/b/' src/app.py", repo))
            self.assertTrue(ac.is_mutating_command("rm tracked.py", repo))
            self.assertTrue(ac.is_mutating_command("cp /tmp/a repo_copy.txt", repo))

    def test_memory_trivial_qa_filter_and_anti_recap_prompt(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_qa_filter_") as tmp:
            root = Path(tmp)
            home = root / "home"
            mem_root = home / ".agents" / "memories"
            g_root = home / ".gemini"
            repo = home / "Projects" / "demo-qa"
            repo.mkdir(parents=True)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Tester"], check=True)
            (repo / "a.py").write_text("print(1)\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)

            broot = g_root / "antigravity" / "brain"
            now = time.time()

            def write_tx(cid: str, rows: list[dict[str, Any]]) -> Path:
                tp = broot / cid / ".system_generated" / "logs" / "transcript.jsonl"
                tp.parent.mkdir(parents=True, exist_ok=True)
                tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
                os.utime(tp, (now - 3600, now - 3600))
                return tp

            cid_1q = "10000000-0000-0000-0000-000000000001"
            cid_2q = "20000000-0000-0000-0000-000000000002"
            cid_edit = "30000000-0000-0000-0000-000000000003"
            cid_sub = "40000000-0000-0000-0000-000000000004"
            cid_ship = "50000000-0000-0000-0000-000000000005"
            cid_rem = "60000000-0000-0000-0000-000000000006"

            tp_1q = write_tx(cid_1q, [
                {"type": "USER_INPUT", "content": "explain how foo works"},
                {"type": "PLANNER_RESPONSE", "content": "reading", "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}]},
                {"type": "SYSTEM_MESSAGE", "content": "<watchdog>reminder</watchdog>"},
                {"type": "PLANNER_RESPONSE", "content": "here is how foo works"},
            ])
            tp_2q = write_tx(cid_2q, [
                {"type": "USER_INPUT", "content": "design question 1"},
                {"type": "PLANNER_RESPONSE", "content": "ans 1"},
                {"type": "USER_INPUT", "content": "follow up decision"},
                {"type": "PLANNER_RESPONSE", "content": "ans 2"},
            ])
            tp_edit = write_tx(cid_edit, [
                {"type": "USER_INPUT", "content": "fix a.py"},
                {"type": "PLANNER_RESPONSE", "content": "ok", "tool_calls": [{"name": "edit_file", "args": {"Path": "a.py"}}]},
                {"type": "PLANNER_RESPONSE", "content": "fixed"},
            ])
            tp_sub = write_tx(cid_sub, [
                {"type": "USER_INPUT", "content": "audit repo"},
                {"type": "PLANNER_RESPONSE", "content": "spawning", "tool_calls": [{"name": "invoke_subagent", "args": {"Role": "Scout"}}]},
                {"type": "PLANNER_RESPONSE", "content": "done"},
            ])
            tp_ship = write_tx(cid_ship, [
                {"type": "USER_INPUT", "content": "push main"},
                {"type": "PLANNER_RESPONSE", "content": "pushing", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "git push origin main"}}]},
                {"type": "PLANNER_RESPONSE", "content": "pushed"},
            ])
            tp_rem = write_tx(cid_rem, [
                {"type": "USER_INPUT", "content": "remember to never mutate X"},
                {"type": "PLANNER_RESPONSE", "content": "noted"},
                {"type": "USER_INPUT", "content": "<watchdog>ignored</watchdog>"},
                {"type": "PLANNER_RESPONSE", "content": "ok"},
            ])

            self.assertTrue(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_1q)))
            self.assertFalse(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_2q)))
            self.assertFalse(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_edit)))
            self.assertFalse(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_sub)))
            self.assertFalse(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_ship)))
            self.assertFalse(am.should_skip_trivial_qa(am.classify_agy_transcript_activity(tp_rem)))

            # Verify cmd_sync skips 1-turn pure Q&A without calling run_stage1
            stage1_seen: list[str] = []

            def _fake_stage1(tid: str, *_args: Any, **_kwargs: Any) -> dict[str, Any]:
                stage1_seen.append(tid)
                return {"rollout_summary": "", "rollout_slug": "s", "raw_memory": ""}

            ws_map = {c: str(repo) for c in (cid_1q, cid_2q)}
            with mock.patch.object(am, "HOME", home), mock.patch.object(
                am, "MEM_ROOT", mem_root
            ), mock.patch.object(am, "DB_PATH", mem_root / "memory.db"), mock.patch.object(
                am, "LOCK_PATH", mem_root / "sync.lock"
            ), mock.patch.object(am, "STATE_PATH", mem_root / "state.json"), mock.patch.object(
                am, "LOG_PATH", mem_root / "memory.log"
            ), mock.patch.object(am, "PI_SESSIONS_DIR", root / "none"), mock.patch.object(
                am, "_iter_agy_brain_dirs", return_value=[broot]
            ), mock.patch.object(
                am, "should_auto_track_workspace", return_value=True
            ), mock.patch.object(
                am, "load_history_workspace_map", return_value=ws_map
            ), mock.patch.object(
                am, "_find_reapable_zero_step_stubs", return_value=(set(), 0)
            ), mock.patch.object(
                am, "sync_skills_json", return_value=0
            ), mock.patch.object(
                am, "run_stage1", side_effect=_fake_stage1
            ), mock.patch.object(
                am, "run_stage2", return_value=True
            ):
                rc = am.cmd_sync(am.argparse.Namespace(cwd=str(repo), max_sessions=10, force=False, quiet=True))
                self.assertEqual(rc, 0)
                self.assertEqual(stage1_seen, [f"agy:{cid_2q}"])
                conn = am.open_db()
                row = conn.execute(
                    "SELECT stage1_status FROM processed_threads WHERE thread_id = ?",
                    (f"agy:{cid_1q}",),
                ).fetchone()
                conn.close()
                self.assertEqual(row, ("skipped_trivial_qa",))

            # Verify run_stage1 prompt enforces anti-code-recap / anti-hypothetical guidance
            captured_prompts: list[str] = []

            def _cap_llm(prompt_text: str, *_args: Any, **_kwargs: Any) -> dict[str, Any]:
                captured_prompts.append(prompt_text)
                return {"rollout_summary": "", "rollout_slug": "s", "raw_memory": ""}

            with mock.patch.object(am, "call_llm_json", side_effect=_cap_llm):
                am.run_stage1("agy:test", "digest", model="gemini-4-hydrogen-low")
            self.assertEqual(len(captured_prompts), 1)
            self.assertIn("explained existing code/docs", captured_prompts[0])
            self.assertIn("unchosen hypothetical", captured_prompts[0])

    def test_deleted_worktree_normalization_and_transcript_fallback(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_mem_wt_") as tmp:
            root = Path(tmp)
            home = root / "home"
            repo = home / "Projects" / "demo"
            repo.mkdir(parents=True)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Tester"], check=True)
            (repo / "a.py").write_text("x = 1\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)

            mem_root = home / ".agents" / "memories"
            with mock.patch.object(am, "HOME", home), mock.patch.object(am, "MEM_ROOT", mem_root):
                # 1. Deleted .worktrees/<slug> normalizes back to parent repo
                del_wt = repo / ".worktrees" / "deleted-branch"
                self.assertEqual(am.resolve_workspace_root(del_wt), repo.resolve())

                # 2. Deleted ~/.gemini/antigravity/worktrees/<id>/<repo> resolves back to repo under ~/Projects
                del_agy_wt = home / ".gemini" / "antigravity" / "worktrees" / "dead-uuid" / "demo"
                self.assertEqual(am.resolve_workspace_root(del_agy_wt), repo.resolve())

                # 3. Deleted ~/.gemini/antigravity-cli/worktrees/<id> without repo falls back to $HOME (even when ~/.gemini exists)
                (home / ".gemini").mkdir(parents=True, exist_ok=True)
                del_cli_wt = home / ".gemini" / "antigravity-cli" / "worktrees" / "dead-uuid-2"
                self.assertEqual(am.resolve_workspace_root(del_cli_wt), home.resolve())
                self.assertFalse(am.should_auto_track_workspace(del_cli_wt))

                # 4. Transcript-path fallback when pick_primary_workspace returns None or $HOME
                tp = root / "tx.jsonl"
                tp.write_text(
                    json.dumps({
                        "type": "PLANNER_RESPONSE",
                        "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "a.py")}}],
                    }) + "\n",
                    encoding="utf-8",
                )
                with mock.patch.object(
                    am,
                    "should_auto_track_workspace",
                    side_effect=lambda p: am.resolve_workspace_root(p) != home.resolve(),
                ):
                    self.assertEqual(
                        am.resolve_hook_workspace({"workspacePaths": [str(home)], "transcriptPath": str(tp)}, "cid-1"),
                        repo.resolve(),
                    )
                    self.assertEqual(
                        am.resolve_hook_workspace({"transcriptPath": str(tp)}, "cid-2"),
                        repo.resolve(),
                    )

    def test_memory_caps_and_auth_circuit_breaker(self) -> None:
        with tempfile.TemporaryDirectory(prefix="agy_caps_cb_") as tmp:
            root = Path(tmp)
            home = root / "home"
            mem_root = home / ".agents" / "memories"
            g_root = home / ".gemini"
            repo = home / "Projects" / "cap-app"
            repo.mkdir(parents=True)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Tester"], check=True)
            (repo / "a.py").write_text("x = 1\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)

            # 1. MEMORY.md 8 KB compaction cap & raw_memories.md 64 KB cap/tail
            big_mem = "# Big Repo\n\n## Rules\n" + "\n".join(f"- Rule {i}: " + ("x" * 100) for i in range(150))
            compacted = am.compact_memory_md_text(big_mem)
            self.assertLessEqual(len(compacted.encode("utf-8")), am.MAX_MEMORY_MD_BYTES)
            self.assertIn("compacted to <= 8 KB", compacted)

            raw_p = root / "raw_memories.md"
            sections = [f"\n\n## 2026-12-0{i % 9 + 1} (agy:cid-{i} — slug-{i})\n\n" + ("y" * 1800) for i in range(60)]
            raw_p.write_text("".join(sections), encoding="utf-8")
            self.assertGreater(raw_p.stat().st_size, am.MAX_RAW_MEMORIES_BYTES)
            am.cap_raw_memories(raw_p)
            self.assertLessEqual(raw_p.stat().st_size, am.MAX_RAW_MEMORIES_BYTES)
            raw_after = raw_p.read_text(encoding="utf-8")
            self.assertIn("slug-59", raw_after)
            self.assertNotIn("slug-0)", raw_after)

            # 2. [LLM-ERR] auth/OAuth circuit breaker aborts cmd_sync batch after 2 consecutive auth failures
            broot = g_root / "antigravity" / "brain"
            cids = [f"{i}0000000-0000-0000-0000-000000000000" for i in range(1, 5)]
            now = time.time()
            for cid in cids:
                tp = broot / cid / ".system_generated" / "logs" / "transcript.jsonl"
                tp.parent.mkdir(parents=True, exist_ok=True)
                tp.write_text(
                    json.dumps({"type": "USER_INPUT", "content": "fix bug"}) + "\n"
                    + json.dumps({"type": "PLANNER_RESPONSE", "content": "ok", "tool_calls": [{"name": "edit_file", "args": {"Path": str(repo / "a.py")}}]}) + "\n"
                    + json.dumps({"type": "USER_INPUT", "content": "recheck"}) + "\n"
                    + json.dumps({"type": "PLANNER_RESPONSE", "content": "done"}) + "\n",
                    encoding="utf-8",
                )
                os.utime(tp, (now - 3600, now - 3600))

            ws_map = {c: str(repo) for c in cids}
            calls: list[str] = []

            def _auth_fail(tid: str, *_a: Any, **_kw: Any) -> dict[str, Any]:
                calls.append(tid)
                raise am.LLMAuthQuotaError("401 unauthorized oauth token expired")

            with mock.patch.object(am, "HOME", home), mock.patch.object(
                am, "MEM_ROOT", mem_root
            ), mock.patch.object(am, "DB_PATH", mem_root / "memory.db"), mock.patch.object(
                am, "LOCK_PATH", mem_root / "sync.lock"
            ), mock.patch.object(am, "STATE_PATH", mem_root / "state.json"), mock.patch.object(
                am, "LOG_PATH", mem_root / "memory.log"
            ), mock.patch.object(am, "PI_SESSIONS_DIR", root / "none"), mock.patch.object(
                am, "_iter_agy_brain_dirs", return_value=[broot]
            ), mock.patch.object(am, "should_auto_track_workspace", return_value=True), mock.patch.object(
                am, "load_history_workspace_map", return_value=ws_map
            ), mock.patch.object(am, "_find_reapable_zero_step_stubs", return_value=(set(), 0)), mock.patch.object(
                am, "sync_skills_json", return_value=0
            ), mock.patch.object(am, "run_stage1", side_effect=_auth_fail), mock.patch.object(
                am, "run_stage2", side_effect=AssertionError("Stage 2 must be skipped on batch abort")
            ):
                rc = am.cmd_sync(am.argparse.Namespace(cwd=str(repo), max_sessions=10, force=False, quiet=True))
                self.assertEqual(rc, 0)
                self.assertEqual(len(calls), 2)
                log_txt = (mem_root / "memory.log").read_text(encoding="utf-8")
                self.assertIn("LLM-CIRCUIT-BREAKER", log_txt)

    def test_memory_startup_only_hooks_and_cache_dir_exclusions(self) -> None:
        hooks_cfg = json.loads((REPO_ROOT / "config" / "plugins" / "memory" / "hooks.json").read_text(encoding="utf-8"))
        stop_cmds = [h.get("command", "") for h in (hooks_cfg.get("repo-memory", {}).get("Stop") or [])]
        self.assertNotIn("~/.local/bin/agent-memory stop-hook", stop_cmds)
        self.assertIn("~/.local/bin/agy-compound stop-hook", stop_cmds)

        with tempfile.TemporaryDirectory(prefix="agy_mem_startup_only_") as tmp:
            root = Path(tmp)
            home = root / "home"
            mem_root = home / ".agents" / "memories"
            repo = home / "Projects" / "demo-startup"
            repo.mkdir(parents=True)
            (repo / ".git").mkdir()

            # Plugin and runtime cache directories must never be auto-tracked even when they contain `.git`.
            cache_dirs = [
                home / ".claude" / "plugins" / "cache" / "claude-plugins-official" / "superpowers" / "7.0.2",
                home / ".local" / "share" / "nvim" / "lazy" / "astrocore",
                home / ".pi" / "agent",
                home / ".cache" / "pre-commit" / "repo123",
                repo / "node_modules" / "some-pkg",
            ]
            for cdir in cache_dirs:
                cdir.mkdir(parents=True, exist_ok=True)
                (cdir / ".git").mkdir(exist_ok=True)

            with mock.patch.object(am, "HOME", home), mock.patch.object(
                am, "MEM_ROOT", mem_root
            ), mock.patch.object(am, "DB_PATH", mem_root / "memory.db"), mock.patch.object(
                am, "STATE_PATH", mem_root / "state.json"
            ), mock.patch.object(am, "LOG_PATH", mem_root / "memory.log"):
                self.assertTrue(am.should_auto_track_workspace(repo))
                for cdir in cache_dirs:
                    self.assertFalse(am.should_auto_track_workspace(cdir), f"Expected False for cache dir {cdir}")

                slug = am.cwd_to_slug(repo)
                ws_dir = mem_root / slug
                ws_dir.mkdir(parents=True, exist_ok=True)
                (ws_dir / "memory_summary.md").write_text("Compact repo summary for startup.", encoding="utf-8")
                (ws_dir / "MEMORY.md").write_text("# Handbook\n- Key invariant.\n", encoding="utf-8")

                cid = "99999999-1111-2222-3333-444444444444"
                payload = json.dumps({"conversationId": cid, "workspacePaths": [str(repo)], "cwd": str(repo)})
                home_ws_payload = json.dumps({"conversationId": cid, "workspacePaths": [str(home)], "cwd": str(repo)})

                with mock.patch.object(am, "spawn_detached_sync") as mock_spawn, mock.patch.object(
                    am, "looks_like_subagent_session", return_value=False
                ):
                    out_start = io.StringIO()
                    with mock.patch("sys.stdin", io.StringIO(payload)), mock.patch("sys.stdout", out_start):
                        rc_start = am.cmd_session_start_hook(am.argparse.Namespace())
                    self.assertEqual(rc_start, 0)
                    parsed_start = json.loads(out_start.getvalue())
                    injected = parsed_start["injectSteps"][0]["systemMessage"]["systemMessage"]
                    self.assertIn("Compact repo summary for startup.", injected)
                    self.assertIn("MEMORY.md", injected)
                    mock_spawn.assert_not_called()

                    # `$HOME` in workspacePaths must fall back to `cwd` on SessionStart before any transcript exists.
                    out_home_ws = io.StringIO()
                    with mock.patch("sys.stdin", io.StringIO(home_ws_payload)), mock.patch("sys.stdout", out_home_ws):
                        rc_home_ws = am.cmd_session_start_hook(am.argparse.Namespace())
                    self.assertEqual(rc_home_ws, 0)
                    self.assertIn(
                        "Compact repo summary for startup.",
                        json.loads(out_home_ws.getvalue())["injectSteps"][0]["systemMessage"]["systemMessage"],
                    )

                    out_stop = io.StringIO()
                    with mock.patch("sys.stdin", io.StringIO(payload)), mock.patch("sys.stdout", out_stop):
                        rc_stop = am.cmd_stop_hook(am.argparse.Namespace())
                    self.assertEqual(rc_stop, 0)
                    self.assertEqual(json.loads(out_stop.getvalue()), {})
                    mock_spawn.assert_not_called()

                # Manual `agent-memory sync` must skip Stage-2 drift/consolidation on pre-existing cache folders.
                cache_target = cache_dirs[0]
                subprocess.run(["git", "-C", str(cache_target), "init", "-q"], check=True)
                subprocess.run(["git", "-C", str(cache_target), "config", "user.email", "t@example.com"], check=True)
                subprocess.run(["git", "-C", str(cache_target), "config", "user.name", "Tester"], check=True)
                (cache_target / "f.py").write_text("x = 1\n", encoding="utf-8")
                subprocess.run(["git", "-C", str(cache_target), "add", "."], check=True)
                subprocess.run(["git", "-C", str(cache_target), "commit", "-qm", "init"], check=True)
                cache_slug = am.cwd_to_slug(cache_target)
                cache_ws = mem_root / cache_slug
                cache_ws.mkdir(parents=True, exist_ok=True)
                am.save_workspace_meta(cache_ws, cache_target)
                (cache_ws / "MEMORY.md").write_text("# Cache\n- Claim (`f.py` @0000000)\n", encoding="utf-8")
                conn = am.open_db()
                conn.execute(
                    "INSERT OR REPLACE INTO processed_threads VALUES (?, 'agy', ?, 1.0, 'extracted', 0, NULL, '2026-01-01T00:00:00Z')",
                    ("agy:cache-thread", cache_slug),
                )
                conn.commit()
                conn.close()

                with mock.patch.object(am, "LOCK_PATH", mem_root / "sync.lock"), mock.patch.object(
                    am, "PI_SESSIONS_DIR", root / "none"
                ), mock.patch.object(am, "_iter_agy_brain_dirs", return_value=[]), mock.patch.object(
                    am, "sync_skills_json", return_value=0
                ), mock.patch.object(am, "_find_reapable_zero_step_stubs", return_value=(set(), 0)), mock.patch.object(
                    am, "run_stage2", return_value=True
                ) as mock_s2:
                    rc_sync = am.cmd_sync(am.argparse.Namespace(cwd=None, max_sessions=10, force=True, quiet=True))
                    self.assertEqual(rc_sync, 0)
                    called_ws = [c.args[0].name for c in mock_s2.call_args_list]
                    self.assertNotIn(cache_slug, called_ws)


if __name__ == "__main__":
    unittest.main()
