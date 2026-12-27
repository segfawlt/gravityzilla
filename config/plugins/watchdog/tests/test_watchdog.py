#!/usr/bin/env python3
"""
Integration & unit test suite for `agy-watch`.

Drives the real `~/.local/bin/agy-watch` executable inside isolated
`AGY_WATCHDOG_HOME` and `AGY_CLI_DATA_DIR` temp directories without mutating
live `~/.agents/` or `~/.gemini/` state.
"""

from __future__ import annotations

import fcntl
import importlib.machinery
import importlib.util
import json
import os
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[4]
WATCH_BIN = Path(os.environ.get("AGY_WATCH_BIN") or (REPO_ROOT / "bin" / "agy-watch"))


class WatchdogTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_obj = tempfile.TemporaryDirectory(prefix="agy_watch_test_")
        self.tmp = Path(self.tmp_obj.name)
        self.wd_home = self.tmp / "watchdog"
        self.cli_dir = self.tmp / "cli_data"
        self.wd_home.mkdir(parents=True, exist_ok=True)
        (self.cli_dir / "conversations").mkdir(parents=True, exist_ok=True)
        (self.cli_dir / "presence").mkdir(parents=True, exist_ok=True)

        self.env = os.environ.copy()
        self.env.pop("AGY_HOOK_INTERNAL", None)
        self.env["AGY_WATCHDOG_HOME"] = str(self.wd_home)
        self.env["AGY_CLI_DATA_DIR"] = str(self.cli_dir)
        self.env["AGY_WATCHDOG_POLL_S"] = "0.1"
        self.env["AGY_WATCHDOG_IDLE_TICKS"] = "2"
        self.env["AGY_WATCHDOG_NO_MARGIN_NUDGE"] = "1"
        self.env["AGY_WATCHDOG_NO_TOPICS_SPAWN"] = "1"
        self.env["AGY_WATCHDOG_NO_OUTCOME_SPAWN"] = "1"

        # Pre-hold watcher.lock for hook unit tests so daemon-loop isn't spawned
        # into temp directories that tearDown deletes immediately.
        self._lock_fh = (self.wd_home / "watcher.lock").open("a+", encoding="utf-8")
        fcntl.flock(self._lock_fh.fileno(), fcntl.LOCK_EX)

    def tearDown(self) -> None:
        if self._lock_fh is not None:
            try:
                fcntl.flock(self._lock_fh.fileno(), fcntl.LOCK_UN)
            except Exception:
                pass
            try:
                self._lock_fh.close()
            except Exception:
                pass
        self.tmp_obj.cleanup()

    def _release_watcher_lock(self) -> None:
        if self._lock_fh is not None:
            fcntl.flock(self._lock_fh.fileno(), fcntl.LOCK_UN)
            self._lock_fh.close()
            self._lock_fh = None

    def _run_watch(
        self,
        subcmd: str,
        payload: dict[str, Any] | None = None,
        extra_env: dict[str, str] | None = None,
        extra_args: list[str] | None = None,
    ) -> tuple[int, str, float]:
        env = self.env.copy()
        if extra_env:
            env.update(extra_env)
        stdin_str = json.dumps(payload) if payload is not None else None
        cmd = [str(WATCH_BIN), subcmd, *(extra_args or [])]
        t0 = time.monotonic()
        proc = subprocess.run(
            cmd,
            input=stdin_str,
            capture_output=True,
            text=True,
            env=env,
            timeout=10,
        )
        elapsed = time.monotonic() - t0
        return proc.returncode, proc.stdout.strip(), elapsed

    def _create_conv_db(self, cid: str, rows: list[tuple[int, int, int]]) -> Path:
        db_path = self.cli_dir / "conversations" / f"{cid}.db"
        conn = sqlite3.connect(str(db_path))
        conn.execute(
            "CREATE TABLE steps (idx integer PRIMARY KEY, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0)"
        )
        conn.execute("CREATE INDEX idx_steps_status ON steps(status)")
        conn.executemany("INSERT INTO steps (idx, step_type, status) VALUES (?, ?, ?)", rows)
        conn.commit()
        conn.close()
        return db_path

    def _setup_bg_transcript(
        self,
        cid: str,
        step_idx: int,
        task_desc: str,
        tool_name: str = "run_command",
        is_daemon: bool = False,
        log_text: str = "",
    ) -> Path:
        brain_logs = self.cli_dir / "brain" / cid / ".system_generated" / "logs"
        tasks_dir = self.cli_dir / "brain" / cid / ".system_generated" / "tasks"
        brain_logs.mkdir(parents=True, exist_ok=True)
        tasks_dir.mkdir(parents=True, exist_ok=True)

        planner = {
            "step_index": step_idx - 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [
                {
                    "name": tool_name,
                    "args": {"CommandLine": task_desc, "IsDaemon": is_daemon} if tool_name == "run_command" else {},
                }
            ],
        }
        running = {
            "step_index": step_idx,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "RUNNING",
            "content": (
                f"Created At: 2026-11-15T04:00:00+07:00\n"
                f"Tool is running as a background task with task id: {cid}/task-{step_idx}\n"
                f"Task Description: {task_desc}\n"
            ),
        }
        tpath = brain_logs / "transcript_full.jsonl"
        tpath.write_text(json.dumps(planner) + "\n" + json.dumps(running) + "\n", encoding="utf-8")

        log_path = tasks_dir / f"task-{step_idx}.log"
        log_path.write_text(log_text, encoding="utf-8")
        return log_path

    def test_1_monotonic_timing_and_internal_bypass(self) -> None:
        cid = "cid-timing-0001"
        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Run timing test", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        rc, out, _ = self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 2,
                "cwd": str(self.tmp),
                "toolCall": {"id": "t1", "name": "run_command", "args": {"CommandLine": "ls -la"}},
            },
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["decision"], "allow")

        time.sleep(0.06)

        rc, out, _ = self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 2,
                "cwd": str(self.tmp),
                "toolCall": {"id": "t1", "name": "run_command", "args": {"CommandLine": "rtk ls -la"}},
            },
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        events = [
            json.loads(line)
            for line in (self.wd_home / "events.jsonl").read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        names = [e["event"] for e in events]
        self.assertEqual(names, ["model_start", "model_done", "tool_start", "tool_done"])
        tool_done = events[-1]
        self.assertEqual(tool_done["tool_id"], "t1")
        self.assertEqual(tool_done["status"], "ok")
        self.assertGreaterEqual(tool_done["duration_ms"], 45)

        # AGY_HOOK_INTERNAL=1 must bypass immediately without modifying state
        rc, out, _ = self._run_watch(
            "pre-tool-hook",
            {"conversationId": cid, "toolCall": {"id": "tint", "name": "run_command", "args": {"CommandLine": "pwd"}}},
            extra_env={"AGY_HOOK_INTERNAL": "1"},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["decision"], "allow")

    def test_2_identical_call_loop_gate_and_exemptions(self) -> None:
        cid = "cid-loop-0002"
        self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Check loop gate"})

        # 3 identical read-only commands (including rtk prefix variants) -> 3rd denied
        cmds = [
            ("ls -la", 1000, "List A"),
            ("rtk ls -la", 5000, "List B"),
            ("rtk bypass ls -la", 2000, "List C"),
        ]
        decisions = []
        for idx, (cmd, wait_ms, summary) in enumerate(cmds, 1):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": idx * 2,
                    "cwd": str(self.tmp),
                    "toolCall": {
                        "id": f"call-{idx}",
                        "name": "run_command",
                        "args": {"CommandLine": cmd, "WaitMsBeforeAsync": wait_ms, "toolSummary": summary},
                    },
                },
            )
            self.assertEqual(rc, 0)
            resp = json.loads(out)
            decisions.append(resp)
            if resp["decision"] == "allow":
                self._run_watch(
                    "post-tool-hook",
                    {
                        "conversationId": cid,
                        "stepIdx": idx * 2,
                        "cwd": str(self.tmp),
                        "toolCall": {"id": f"call-{idx}", "name": "run_command", "args": {"CommandLine": cmd}},
                    },
                )

        self.assertEqual(decisions[0]["decision"], "allow")
        self.assertEqual(decisions[1]["decision"], "allow")
        self.assertEqual(decisions[2]["decision"], "deny")
        self.assertIn("[Watchdog]", decisions[2]["reason"])

        # Advancing StartLine in read_file must NOT be blocked
        for idx, start_line in enumerate((1, 101, 201), 1):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": 20 + idx,
                    "cwd": str(self.tmp),
                    "toolCall": {
                        "id": f"rf-{idx}",
                        "name": "read_file",
                        "args": {"Path": "/tmp/big.py", "StartLine": start_line, "EndLine": start_line + 99},
                    },
                },
            )
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out)["decision"], "allow")

        # manage_task status polling is exempt
        for idx in range(3):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": 30 + idx,
                    "toolCall": {"id": f"mt-{idx}", "name": "manage_task", "args": {"Action": "status", "TaskId": "x"}},
                },
            )
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out)["decision"], "allow")

        # Non-mutating test runner commands (not in READONLY_CMD_VERBS) must ALSO trip 3x loop block,
        # while an intervening mutating command (`mkdir -p`) advances mutation_seq and resets the streak.
        cid_test = "cid-loop-testcmd"
        self._run_watch("pre-invocation-hook", {"conversationId": cid_test, "lastUserInput": "Run pytest"})
        test_cmd = "pytest -q tests/test_sample.py"
        pytest_decisions = []
        for idx in range(1, 4):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_test,
                    "stepIdx": idx * 2,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"py-{idx}", "name": "run_command", "args": {"CommandLine": test_cmd}},
                },
            )
            self.assertEqual(rc, 0)
            resp = json.loads(out)
            pytest_decisions.append(resp["decision"])
            if resp["decision"] == "allow":
                self._run_watch(
                    "post-tool-hook",
                    {
                        "conversationId": cid_test,
                        "stepIdx": idx * 2,
                        "cwd": str(self.tmp),
                        "toolCall": {"id": f"py-{idx}", "name": "run_command", "args": {"CommandLine": test_cmd}},
                    },
                )
        self.assertEqual(pytest_decisions, ["allow", "allow", "deny"])

        # Intervening mutating shell command advances mutation_seq
        self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid_test,
                "stepIdx": 10,
                "cwd": str(self.tmp),
                "toolCall": {"id": "mk-1", "name": "run_command", "args": {"CommandLine": "mkdir -p build"}},
            },
        )
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid_test,
                "stepIdx": 10,
                "cwd": str(self.tmp),
                "toolCall": {"id": "mk-1", "name": "run_command", "args": {"CommandLine": "mkdir -p build"}},
            },
        )
        rc, out, _ = self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid_test,
                "stepIdx": 12,
                "cwd": str(self.tmp),
                "toolCall": {"id": "py-4", "name": "run_command", "args": {"CommandLine": test_cmd}},
            },
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["decision"], "allow")

    def test_3_error_thrash_and_abab_hash_flip(self) -> None:
        cid = "cid-thrash-0003"
        self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Fix broken build"})

        # 3 consecutive errors with varying line numbers/timestamps
        for idx, err_msg in enumerate(
            [
                "exit status 1 at 2026-11-15T04:00:01Z line 12 (id 0x1a2b)",
                "exit status 1 at 2026-11-15T04:00:02Z line 45 (id 0x9c8d)",
                "exit status 1 at 2026-11-15T04:00:03Z line 99 (id 0xbeef)",
            ],
            1,
        ):
            self._run_watch(
                "pre-tool-hook",
                {"conversationId": cid, "stepIdx": idx, "toolCall": {"id": f"e-{idx}", "name": "run_command", "args": {"CommandLine": f"cmd{idx}"}}},
            )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": idx,
                    "error": err_msg,
                    "toolCall": {"id": f"e-{idx}", "name": "run_command", "args": {"CommandLine": f"cmd{idx}"}},
                },
            )

        rc, out, _ = self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Fix broken build"})
        self.assertEqual(rc, 0)
        parsed = json.loads(out)
        self.assertIn("injectSteps", parsed)
        sys_msg = parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("Thrash Circuit-Breaker", sys_msg)

        # ABAB_HASH_FLIP detection on edit_file
        target_file = self.tmp / "sample.py"
        for idx, content in enumerate(("x = 1\n", "x = 2\n", "x = 1\n"), 1):
            target_file.write_text(content, encoding="utf-8")
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": 50 + idx,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"ed-{idx}", "name": "edit_file", "args": {"Path": str(target_file)}},
                },
            )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": 50 + idx,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"ed-{idx}", "name": "edit_file", "args": {"Path": str(target_file)}},
                },
            )

        rc, out, _ = self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Fix broken build"})
        self.assertEqual(rc, 0)
        parsed = json.loads(out)
        self.assertIn("injectSteps", parsed)
        self.assertIn("ABAB_HASH_FLIP", parsed["injectSteps"][0]["systemMessage"]["systemMessage"])

        # Sub-check: run_command non-zero exits via transcript.jsonl when PostToolUse receives error=""
        cid_sh = "cid-thrash-shell"
        logs_dir = self.cli_dir / "brain" / cid_sh / ".system_generated" / "logs"
        logs_dir.mkdir(parents=True, exist_ok=True)
        tpath = logs_dir / "transcript.jsonl"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid_sh, "lastUserInput": "Fix pytest fail", "transcriptPath": str(tpath)},
        )
        for idx, line_num in enumerate((10, 20, 30), 1):
            step_idx = idx * 2
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_sh,
                    "stepIdx": step_idx,
                    "toolCall": {"id": f"sh-{idx}", "name": "run_command", "args": {"CommandLine": f"sh -c test_{idx}"}},
                },
            )
            with tpath.open("a", encoding="utf-8") as fh:
                fh.write(
                    json.dumps(
                        {
                            "step_index": step_idx,
                            "type": "GENERIC",
                            "status": "DONE",
                            "content": f"Command exited with code 1.\n\nCommand output:\nAssertionError: line {line_num}\n",
                        }
                    )
                    + "\n"
                )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid_sh,
                    "stepIdx": step_idx,
                    "error": "",
                    "toolCall": {"id": f"sh-{idx}", "name": "run_command", "args": {"CommandLine": f"sh -c test_{idx}"}},
                },
            )

        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid_sh, "lastUserInput": "Fix pytest fail", "transcriptPath": str(tpath)},
        )
        self.assertEqual(rc, 0)
        parsed_sh = json.loads(out)
        self.assertIn("injectSteps", parsed_sh)
        self.assertIn("Thrash Circuit-Breaker", parsed_sh["injectSteps"][0]["systemMessage"]["systemMessage"])

    def test_4_stop_hook_stdin_bounce_active_progress_and_timer_exempt(self) -> None:
        (self.wd_home / "state.json").write_text(
            json.dumps({"enabled": True, "stdin_prompt_s": 1, "stop_idle_bounce_s": 3}),
            encoding="utf-8",
        )

        # 4a: Hung stdin prompt bounces once, second call stops immediately
        cid = "cid-stop-0004"
        self._create_conv_db(cid, [(9, 15, 3), (10, 132, 2)])
        self._setup_bg_transcript(cid, 10, "deploy.sh", log_text="Uploading...\nOverwrite existing config? [y/N] ")

        rc, out, elapsed = self._run_watch(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": False, "continuationActive": False},
        )
        self.assertEqual(rc, 0)
        self.assertLess(elapsed, 2.5)
        resp = json.loads(out)
        self.assertEqual(resp["decision"], "continue")
        self.assertIn("manage_task", resp["reason"])

        # Second call for same task must NOT bounce again
        rc, out, elapsed2 = self._run_watch(
            "stop-hook",
            {"conversationId": cid, "terminationReason": "NO_TOOL_CALL", "fullyIdle": False, "continuationActive": False},
        )
        self.assertEqual(rc, 0)
        self.assertLess(elapsed2, 0.5)
        self.assertEqual(json.loads(out)["decision"], "stop")

        # 4b: Timer: schedule must return stop immediately
        cid_timer = "cid-timer-0004"
        self._create_conv_db(cid_timer, [(19, 15, 3), (20, 132, 2)])
        self._setup_bg_transcript(cid_timer, 20, "Timer: 5m, Prompt: check subagent", tool_name="schedule")
        rc, out, elapsed_t = self._run_watch(
            "stop-hook",
            {"conversationId": cid_timer, "terminationReason": "NO_TOOL_CALL", "fullyIdle": False, "continuationActive": False},
        )
        self.assertEqual(rc, 0)
        self.assertLess(elapsed_t, 0.5)
        self.assertEqual(json.loads(out)["decision"], "stop")

        # 4c: Active log growth fast-exits stop-hook with stop
        cid_prog = "cid-prog-0004"
        self._create_conv_db(cid_prog, [(9, 15, 3), (10, 132, 2)])
        log_path = self._setup_bg_transcript(cid_prog, 10, "cargo build", log_text="Compiling crate a...\n")

        def _append_later() -> None:
            time.sleep(0.35)
            with log_path.open("a", encoding="utf-8") as fh:
                fh.write("Compiling crate b...\n")

        t = threading.Thread(target=_append_later, daemon=True)
        t.start()
        rc, out, elapsed_p = self._run_watch(
            "stop-hook",
            {"conversationId": cid_prog, "terminationReason": "NO_TOOL_CALL", "fullyIdle": False, "continuationActive": False},
        )
        t.join(timeout=2)
        self.assertEqual(rc, 0)
        self.assertLess(elapsed_p, 2.0)
        self.assertEqual(json.loads(out)["decision"], "stop")

    def test_5_daemon_loop_waiting_exempt_and_orphan_presence_cleanup(self) -> None:
        self._release_watcher_lock()

        # 5a: WAITING (status=9) must NOT emit stall alerts while presence lock is held
        cid_wait = "cid-wait-0005"
        self._create_conv_db(cid_wait, [(4, 15, 3), (5, 132, 9)])
        (self.wd_home / "state.json").write_text(
            json.dumps({"enabled": True, "tool_warn_s": 0.1}),
            encoding="utf-8",
        )
        sess_dir = self.wd_home / "sessions"
        sess_dir.mkdir(parents=True, exist_ok=True)
        (sess_dir / f"{cid_wait}.json").write_text(
            json.dumps(
                {
                    "cid": cid_wait,
                    "phase": "tool",
                    "inflight_tools": {
                        "w1": {
                            "started_mono_ns": 1,
                            "started_epoch": time.time() - 200,
                            "step_idx": 5,
                            "name": "run_command",
                        }
                    },
                    "last_alert": None,
                }
            ),
            encoding="utf-8",
        )
        plock = self.cli_dir / "presence" / f"{cid_wait}.lock"
        with plock.open("w+", encoding="utf-8") as pfh:
            fcntl.flock(pfh.fileno(), fcntl.LOCK_EX)
            proc = subprocess.run(
                [str(WATCH_BIN), "daemon-loop"],
                capture_output=True,
                text=True,
                env=self.env,
                timeout=5,
            )
            fcntl.flock(pfh.fileno(), fcntl.LOCK_UN)

        self.assertEqual(proc.returncode, 0)
        wait_sess = json.loads((sess_dir / f"{cid_wait}.json").read_text(encoding="utf-8"))
        self.assertIsNone(wait_sess.get("last_alert"))

        # 5b: Unlocked presence/<cid>.lock transitions open session to idle and daemon exits 0
        cid_orphan = "cid-orphan-0005"
        (self.cli_dir / "presence" / f"{cid_orphan}.lock").write_text("", encoding="utf-8")
        (sess_dir / f"{cid_orphan}.json").write_text(
            json.dumps(
                {
                    "cid": cid_orphan,
                    "phase": "tool",
                    "inflight_tools": {"t1": {"started_mono_ns": 1, "started_epoch": time.time(), "name": "run_command"}},
                }
            ),
            encoding="utf-8",
        )
        proc2 = subprocess.run(
            [str(WATCH_BIN), "daemon-loop"],
            capture_output=True,
            text=True,
            env=self.env,
            timeout=5,
        )
        self.assertEqual(proc2.returncode, 0)
        orphan_sess = json.loads((sess_dir / f"{cid_orphan}.json").read_text(encoding="utf-8"))
        self.assertEqual(orphan_sess["phase"], "idle")
        self.assertEqual(orphan_sess["inflight_tools"], {})

        events = [
            json.loads(line)
            for line in (self.wd_home / "events.jsonl").read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        self.assertTrue(any(e["cid"] == cid_orphan and e["event"] == "session_closed" for e in events))

    def test_7_proc_stat_child_detection_and_surgical_kill(self) -> None:
        loader = importlib.machinery.SourceFileLoader("agy_watch_mod", str(WATCH_BIN))
        spec = importlib.util.spec_from_loader("agy_watch_mod", loader)
        self.assertIsNotNone(spec)
        mod = importlib.util.module_from_spec(spec)
        assert spec is not None and spec.loader is not None
        spec.loader.exec_module(mod)

        for new_session in (True, False):
            with self.subTest(start_new_session=new_session):
                proc = subprocess.Popen(
                    ["bash", "-c", "sleep 30; true"],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=new_session,
                )
                try:
                    match: tuple[int, int, str] | None = None
                    deadline = time.monotonic() + 2.0
                    while time.monotonic() < deadline:
                        _ticks, shells = mod.sample_agy_child_shells(os.getpid())
                        for cpid, cpgrp, ccomm in shells:
                            if cpid == proc.pid:
                                if new_session or mod._collect_descendants(cpid, os.getpid()):
                                    match = (cpid, cpgrp, ccomm)
                                    break
                        if match is not None:
                            break
                        time.sleep(0.05)

                    self.assertIsNotNone(match, f"Expected child bash {proc.pid} in sample_agy_child_shells")
                    assert match is not None
                    child_pid, child_pgrp, child_comm = match
                    self.assertEqual(child_pid, proc.pid)
                    self.assertEqual(child_comm, "bash")
                    if new_session:
                        self.assertEqual(child_pgrp, proc.pid)
                    else:
                        self.assertEqual(child_pgrp, os.getpgrp())

                    killed = mod.kill_child_shell_safely(os.getpid(), child_pid, child_pgrp)
                    self.assertTrue(killed)
                    rc = proc.wait(timeout=3)
                    self.assertNotEqual(rc, 0)
                    # Note: if start_new_session=False triggered kill of parent bash, rc is -SIGTERM;
                    # verify parent test runner itself is still alive and child exited.
                    self.assertIn(rc, (-signal.SIGTERM, 143))
                finally:
                    if proc.poll() is None:
                        if new_session:
                            try:
                                os.killpg(proc.pid, signal.SIGKILL)
                            except ProcessLookupError:
                                pass
                        else:
                            proc.kill()
                        proc.wait(timeout=2)

        # Sub-test: GNU bash -c single-command optimization execs `sleep` directly (comm != "bash")
        with self.subTest(bash_exec_single_cmd=True):
            proc = subprocess.Popen(
                ["bash", "-c", "sleep 30"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
            )
            try:
                match = None
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline:
                    _ticks, shells = mod.sample_agy_child_shells(os.getpid())
                    for cpid, cpgrp, ccomm in shells:
                        if cpid == proc.pid and ccomm == "sleep":
                            match = (cpid, cpgrp, ccomm)
                            break
                    if match is not None:
                        break
                    time.sleep(0.05)

                self.assertIsNotNone(match, f"Expected exec'd sleep {proc.pid} in sample_agy_child_shells")
                assert match is not None
                child_pid, child_pgrp, child_comm = match
                self.assertEqual(child_comm, "sleep")
                self.assertEqual(child_pgrp, proc.pid)
                self.assertTrue(mod.kill_child_shell_safely(os.getpid(), child_pid, child_pgrp))
                rc = proc.wait(timeout=3)
                self.assertIn(rc, (-signal.SIGTERM, 143))
            finally:
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    proc.wait(timeout=2)

    def test_8_ps_snapshot_and_stream_handles(self) -> None:
        import selectors

        cid_main = "cid-main-0008"
        cid_sub = "cid-sub-0008"
        plock = self.cli_dir / "presence" / f"{cid_main}.lock"

        with plock.open("w+", encoding="utf-8") as pfh:
            fcntl.flock(pfh.fileno(), fcntl.LOCK_EX)

            # 1. Start main turn with cwd, modelName, and tagged prompt
            self._run_watch(
                "pre-invocation-hook",
                {
                    "conversationId": cid_main,
                    "cwd": "/tmp/gravity-demo",
                    "modelName": "gemini-pro",
                    "lastUserInput": "<ADDITIONAL_METADATA>\ntime: now\n</ADDITIONAL_METADATA>\n<USER_REQUEST>\nBuild stream handle\n</USER_REQUEST>",
                },
            )
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_main,
                    "stepIdx": 2,
                    "cwd": "/tmp/gravity-demo",
                    "toolCall": {
                        "id": "call-env",
                        "name": "run_command",
                        "args": {"CommandLine": "API_KEY=secret123 pytest -q", "toolSummary": "Run unit suite"},
                    },
                },
            )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid_main,
                    "stepIdx": 2,
                    "cwd": "/tmp/gravity-demo",
                    "toolCall": {
                        "id": "call-env",
                        "name": "run_command",
                        "args": {"CommandLine": "API_KEY=secret123 pytest -q", "toolSummary": "Run unit suite"},
                    },
                },
            )

            # Assert inline env secret was redacted in events.jsonl and session last_step
            ev_text = (self.wd_home / "events.jsonl").read_text(encoding="utf-8")
            self.assertNotIn("secret123", ev_text)
            self.assertIn("API_KEY=***", ev_text)
            main_sess = json.loads((self.wd_home / "sessions" / f"{cid_main}.json").read_text(encoding="utf-8"))
            self.assertIn("API_KEY=***", (main_sess.get("last_step") or {}).get("target", ""))
            self.assertNotIn("secret123", json.dumps(main_sess))

            # 2. Simulate invoke_subagent parent->child linking and child active tool
            logs_dir = self.cli_dir / "brain" / cid_main / ".system_generated" / "logs"
            logs_dir.mkdir(parents=True, exist_ok=True)
            tpath = logs_dir / "transcript.jsonl"
            tpath.write_text(
                json.dumps(
                    {
                        "step_index": 5,
                        "type": "GENERIC",
                        "status": "DONE",
                        "content": 'Created the following subagent:\n{"conversationId": "cid-sub-0008"}',
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_main,
                    "stepIdx": 5,
                    "cwd": "/tmp/gravity-demo",
                    "toolCall": {
                        "id": "call-sub",
                        "name": "invoke_subagent",
                        "args": {"Role": "Log Worker", "TypeName": "self"},
                    },
                },
            )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid_main,
                    "stepIdx": 5,
                    "cwd": "/tmp/gravity-demo",
                    "transcriptPath": str(tpath),
                    "toolCall": {
                        "id": "call-sub",
                        "name": "invoke_subagent",
                        "args": {"Role": "Log Worker", "TypeName": "self"},
                    },
                },
            )
            self._run_watch(
                "pre-invocation-hook",
                {"conversationId": cid_sub, "cwd": "/tmp/gravity-demo", "lastUserInput": "Subtask"},
            )
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_sub,
                    "stepIdx": 2,
                    "cwd": "/tmp/gravity-demo",
                    "toolCall": {
                        "id": "sub-ed",
                        "name": "edit_file",
                        "args": {"Path": "/tmp/gravity-demo/src/app.py"},
                    },
                },
            )

            # 3. Verify `agy-watch ps --json` structure and hierarchy
            rc, ps_json_out, _ = self._run_watch("ps", extra_args=["--json"])
            self.assertEqual(rc, 0)
            ps_data = json.loads(ps_json_out)
            sessions = ps_data["sessions"]
            by_cid = {s["cid"]: s for s in sessions}
            self.assertIn(cid_main, by_cid)
            self.assertIn(cid_sub, by_cid)
            self.assertEqual(by_cid[cid_main]["kind"], "main")
            self.assertTrue(by_cid[cid_main]["live"])
            self.assertEqual(by_cid[cid_main]["project"], "gravity-demo")
            self.assertEqual(by_cid[cid_main]["prompt_preview"], "Build stream handle")
            self.assertEqual(by_cid[cid_sub]["kind"], "subagent")
            self.assertEqual(by_cid[cid_sub]["parent_cid"], cid_main)
            self.assertEqual(by_cid[cid_sub]["role"], "Log Worker")
            self.assertEqual(by_cid[cid_sub]["state"], "tool")
            self.assertEqual(by_cid[cid_sub]["inflight"][0]["target"], "src/app.py")

            # 4. Verify WAITING APPROVAL state from SQLite status=9
            db_path = self._create_conv_db(cid_main, [(6, 15, 3), (7, 132, 9)])
            rc, ps_wait_json, _ = self._run_watch("ps", extra_args=["--json"])
            self.assertEqual(rc, 0)
            wait_map = {s["cid"]: s for s in json.loads(ps_wait_json)["sessions"]}
            self.assertEqual(wait_map[cid_main]["state"], "waiting_approval")

            rc, ps_human, _ = self._run_watch("ps")
            self.assertEqual(rc, 0)
            self.assertIn("WAITING APPROVAL", ps_human)
            self.assertIn("gravity-demo", ps_human)
            self.assertIn("Log Worker", ps_human)

            # 5. Verify `agy-watch stream --no-follow` (human + NDJSON)
            rc, st_human, _ = self._run_watch("stream", extra_args=["--no-follow", "-n", "20"])
            self.assertEqual(rc, 0)
            self.assertIn("gravity-demo", st_human)
            self.assertIn("src/app.py", st_human)

            rc, st_ndjson, _ = self._run_watch("stream", extra_args=["--no-follow", "--json", "-n", "20"])
            self.assertEqual(rc, 0)
            parsed_lines = [json.loads(ln) for ln in st_ndjson.splitlines() if ln.strip()]
            self.assertGreaterEqual(len(parsed_lines), 4)
            self.assertTrue(any(d.get("kind") == "event" and d.get("project") == "gravity-demo" for d in parsed_lines))
            self.assertTrue(any(d.get("target") == "src/app.py" for d in parsed_lines))

            # 6. Verify live `agy-watch stream` following both events and running bg task log lines
            conn = sqlite3.connect(str(db_path))
            conn.execute("UPDATE steps SET status = 2 WHERE idx = 7")
            conn.execute("INSERT INTO steps (idx, step_type, status) VALUES (10, 132, 2)")
            conn.commit()
            conn.close()
            log_path = self._setup_bg_transcript(cid_main, 10, "cargo build", log_text="Initial warmup line\n")

            proc = subprocess.Popen(
                [str(WATCH_BIN), "stream", "--json", "-n", "0", "--interval", "0.05"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=self.env,
            )
            try:
                time.sleep(0.2)
                self._run_watch(
                    "pre-invocation-hook",
                    {"conversationId": cid_main, "cwd": "/tmp/gravity-demo", "lastUserInput": "Build stream handle"},
                )
                with log_path.open("a", encoding="utf-8") as lfh:
                    lfh.write("Compiling widget v0.1.0\n")

                assert proc.stdout is not None
                sel = selectors.DefaultSelector()
                sel.register(proc.stdout, selectors.EVENT_READ)
                seen_event = False
                seen_task = False
                deadline = time.monotonic() + 4.0
                while time.monotonic() < deadline and not (seen_event and seen_task):
                    events = sel.select(timeout=max(0.05, deadline - time.monotonic()))
                    if not events:
                        continue
                    line = proc.stdout.readline()
                    if not line:
                        break
                    rec = json.loads(line)
                    if rec.get("kind") == "event" and rec.get("cid") == cid_main:
                        seen_event = True
                    if rec.get("kind") == "task_output" and "Compiling widget" in str(rec.get("line") or ""):
                        seen_task = True
                sel.close()

                self.assertTrue(seen_event, "Expected live streamed event record from agy-watch stream")
                self.assertTrue(seen_task, "Expected live streamed task_output record from agy-watch stream")
                proc.send_signal(signal.SIGINT)
                rc = proc.wait(timeout=3)
                self.assertEqual(rc, 0)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=2)
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.stderr is not None:
                    proc.stderr.close()

    def test_9_step_vs_parallel_tool_counting_and_batch_threshold(self) -> None:
        cid = "cid-step-0009"
        # 1. Start turn with 1 pre-invocation + 4 parallel tool calls -> 1 step, 4 tools, turn_started_epoch set
        rc, _, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "cwd": "/tmp/demo", "lastUserInput": "Fix four bugs"},
        )
        self.assertEqual(rc, 0)
        for i in range(4):
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "cwd": "/tmp/demo",
                    "stepIdx": i + 2,
                    "toolCall": {"id": f"par-{i}", "name": "read_file", "args": {"Path": f"/tmp/demo/f{i}.py"}},
                },
            )
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid,
                    "cwd": "/tmp/demo",
                    "stepIdx": i + 2,
                    "toolCall": {"id": f"par-{i}", "name": "read_file", "args": {"Path": f"/tmp/demo/f{i}.py"}},
                },
            )

        sess_path = self.wd_home / "sessions" / f"{cid}.json"
        sess = json.loads(sess_path.read_text(encoding="utf-8"))
        self.assertEqual(sess["turn_step_count"], 1)
        self.assertEqual(sess["turn_tool_count"], 4)
        self.assertGreater(float(sess["turn_started_epoch"]), 0.0)

        # 2. Simulate parallel tool batch jumping past 45 tools (44 -> 47) and verify warning fires on next step
        sess["turn_tool_count"] = 47
        sess["warned_step_45"] = False
        sess_path.write_text(json.dumps(sess), encoding="utf-8")
        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "cwd": "/tmp/demo", "lastUserInput": "Fix four bugs"},
        )
        self.assertEqual(rc, 0)
        parsed = json.loads(out)
        injected = parsed.get("injectSteps", [{}])[0].get("systemMessage", {}).get("systemMessage", "")
        self.assertIn("Turn step check:", injected)
        self.assertIn("47 tool calls", injected)

        # 3. Simulate rejected pre-tool-hook (no post-tool-hook) leaving orphaned inflight tool + sync stall alert
        self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 99,
                "cwd": "/tmp/demo",
                "toolCall": {
                    "id": "call-denied",
                    "name": "run_command",
                    "args": {"CommandLine": "rm -rf /tmp/nonexistent"},
                },
            },
        )
        sess = json.loads(sess_path.read_text(encoding="utf-8"))
        sess["last_alert"] = {"kind": "stall", "detail": "run_command 163s", "ts": time.time()}
        sess_path.write_text(json.dumps(sess), encoding="utf-8")

        rc, _, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "cwd": "/tmp/demo", "lastUserInput": "Fix four bugs"},
        )
        self.assertEqual(rc, 0)
        sess = json.loads(sess_path.read_text(encoding="utf-8"))
        self.assertEqual(sess["inflight_tools"], {})
        self.assertIsNone(sess["last_alert"])

    def test_11_git_safety_guard_env_force_push_and_reset(self) -> None:
        cid = "cid-git-guard-0011"
        repo = self.tmp / "git_repo"
        repo.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "-C", str(repo), "init"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test User"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.email", "test@example.invalid"], check=True, capture_output=True)
        (repo / "README.md").write_text("# Test Repo\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "README.md"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo), "commit", "-m", "chore: initial"], check=True, capture_output=True)

        self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Test git guard", "cwd": str(repo)})

        def run_git_pretool(cmd_str: str, call_id: str) -> dict[str, Any]:
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": 2,
                    "cwd": str(repo),
                    "toolCall": {"id": call_id, "name": "run_command", "args": {"CommandLine": cmd_str}},
                },
            )
            self.assertEqual(rc, 0)
            return json.loads(out)

        # 1. Secret .env staged -> commit denied
        (repo / ".env").write_text("SECRET=123\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "-f", ".env"], check=True, capture_output=True)
        resp_env = run_git_pretool('git commit -m "feat: add env"', "g1")
        self.assertEqual(resp_env["decision"], "deny")
        self.assertIn(".env", resp_env["reason"])

        # Unstage .env, stage .env.example -> commit allowed
        subprocess.run(["git", "-C", str(repo), "restore", "--staged", ".env"], check=True, capture_output=True)
        (repo / ".env").unlink()
        (repo / ".env.example").write_text("SECRET=\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", ".env.example"], check=True, capture_output=True)
        resp_ex = run_git_pretool('git commit -m "feat: example"', "g2")
        self.assertEqual(resp_ex["decision"], "allow")
        subprocess.run(["git", "-C", str(repo), "commit", "-m", "feat: example"], check=True, capture_output=True)

        # 2. Raw force-push denied; --force-with-lease allowed
        resp_fp1 = run_git_pretool("git push origin main --force", "g3")
        self.assertEqual(resp_fp1["decision"], "deny")
        self.assertIn("--force-with-lease", resp_fp1["reason"])

        resp_fp2 = run_git_pretool("git push -f origin feat/x", "g4")
        self.assertEqual(resp_fp2["decision"], "deny")

        resp_lease = run_git_pretool("git push --force-with-lease origin feat/x", "g5")
        self.assertEqual(resp_lease["decision"], "allow")

        # 3. git reset --hard with dirty tracked file denied unless explicitly allowed
        (repo / "README.md").write_text("# Dirty change\n", encoding="utf-8")
        resp_rst = run_git_pretool("git reset --hard HEAD", "g6")
        self.assertEqual(resp_rst["decision"], "deny")
        self.assertIn("README.md", resp_rst["reason"])

        resp_rst_ok = run_git_pretool("AGY_GIT_GUARD_ALLOW_RESET=1 git reset --hard HEAD", "g7")
        self.assertEqual(resp_rst_ok["decision"], "allow")

        # 4. Quoted git commands inside commit messages do not false-trigger
        resp_quoted = run_git_pretool('git commit -m "fix: handle git reset --hard and git push --force in parser"', "g8")
        self.assertEqual(resp_quoted["decision"], "allow")

        # 5. Staged secret key/cert extensions rejected; example suffix & message mentions allowed
        for idx, secret_name in enumerate(("server.key", "cert.pem", "bundle.p12", "trust.jks", ".key"), 1):
            with self.subTest(secret_name=secret_name):
                (repo / secret_name).write_text("DUMMY\n", encoding="utf-8")
                subprocess.run(["git", "-C", str(repo), "add", "-f", secret_name], check=True, capture_output=True)
                resp_sec = run_git_pretool('git commit -m "feat: add cert"', f"gsec-{idx}")
                self.assertEqual(resp_sec["decision"], "deny")
                self.assertIn(secret_name, resp_sec["reason"])
                subprocess.run(["git", "-C", str(repo), "restore", "--staged", secret_name], check=True, capture_output=True)
                (repo / secret_name).unlink()

        (repo / "server.key.example").write_text("PLACEHOLDER\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "server.key.example"], check=True, capture_output=True)
        resp_sec_ex = run_git_pretool('git commit -m "docs: mention server.key"', "gsec-ex")
        self.assertEqual(resp_sec_ex["decision"], "allow")
        subprocess.run(["git", "-C", str(repo), "restore", "--staged", "server.key.example"], check=True, capture_output=True)
        (repo / "server.key.example").unlink()

    def test_12_margin_pre_invocation_nudge_and_missed_turn(self) -> None:
        cid = "11111111-2222-3333-4444-555555555555"
        env_margin = {
            **self.env,
            "AGY_WATCHDOG_NO_MARGIN_NUDGE": "0",
            "AGY_WATCHDOG_MARGIN_ENABLED": "1",
        }

        def run_pre(payload: dict[str, Any]) -> dict[str, Any]:
            proc = subprocess.run(
                [sys.executable, str(WATCH_BIN), "pre-invocation-hook"],
                input=json.dumps(payload),
                text=True,
                capture_output=True,
                env=env_margin,
                timeout=10,
                check=True,
            )
            return json.loads(proc.stdout or "{}")

        # Turn 1: clean fresh turn omits duplicate Step-1 Margin reminder (covered by rules/AGENTS.md)
        r1 = run_pre({"conversationId": cid, "lastUserInput": "Fix auth bug"})
        self.assertEqual(r1, {})

        # Turn 2 without writing intent.json in Turn 1: flags missed last turn
        r2 = run_pre({"conversationId": cid, "lastUserInput": "Now check tests"})
        msg2 = ((r2.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin missed last turn", msg2)

        # Subagents never get Margin nudges
        sub_cid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        r_sub = run_pre({"conversationId": sub_cid, "parentConversationId": cid, "lastUserInput": "Explore repo"})
        self.assertEqual(r_sub, {})

        # Simulate writing wants-only WITHOUT take -> step 2 STILL flags Margin Overview missing
        ip = self.cli_dir / "brain" / cid / ".system_generated" / "margin" / "intent.json"
        ip.parent.mkdir(parents=True, exist_ok=True)
        ip.write_text(json.dumps({"userStep": 2, "wants": "Check tests", "updatedAt": "2099-01-01T00:00:00.000Z"}), encoding="utf-8")
        r2_no_take = run_pre({"conversationId": cid, "lastUserInput": "Now check tests"})
        msg2_no_take = ((r2_no_take.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview missing", msg2_no_take)

        # Simulate writing fresh intent.json WITH valid take -> step 3 does NOT spam Margin reminder
        ip.write_text(
            json.dumps({
                "userStep": 2,
                "wants": "Check tests",
                "take": {"stance": "fine", "label": "clear"},
                "updatedAt": "2099-01-01T00:00:00.000Z",
            }),
            encoding="utf-8",
        )
        r2_step3 = run_pre({"conversationId": cid, "lastUserInput": "Now check tests"})
        self.assertEqual(r2_step3, {})

    def test_13_stop_hook_spawns_margin_outcome_worker(self) -> None:
        cid = "22222222-3333-4444-5555-666666666666"
        brain = self.cli_dir / "brain" / cid
        logs = brain / ".system_generated" / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        (logs / "transcript.jsonl").write_text('{"step_index":0,"type":"USER_INPUT"}\n', encoding="utf-8")

        fake_bin = self.tmp / "fake_bin"
        fake_bin.mkdir(parents=True, exist_ok=True)
        marker = self.tmp / "outcome_spawn_args.txt"
        fake_node = fake_bin / "node"
        fake_node.write_text(
            f"#!/usr/bin/env python3\nimport sys, pathlib\npathlib.Path({str(marker)!r}).write_text(' '.join(sys.argv[1:]))\n",
            encoding="utf-8",
        )
        fake_node.chmod(0o755)

        env_stop = {
            **self.env,
            "AGY_WATCHDOG_NO_OUTCOME_SPAWN": "0",
            "AGY_WATCHDOG_MARGIN_ENABLED": "1",
            "PATH": f"{fake_bin}:{self.env.get('PATH', '')}",
        }
        proc = subprocess.run(
            [sys.executable, str(WATCH_BIN), "stop-hook"],
            input=json.dumps({"conversationId": cid, "fullyIdle": True, "terminationReason": "NO_TOOL_CALL"}),
            text=True,
            capture_output=True,
            env=env_stop,
            timeout=10,
            check=True,
        )
        self.assertEqual(json.loads(proc.stdout or "{}"), {"decision": "stop"})

        # Wait briefly for detached stub to write its argv
        for _ in range(30):
            if marker.is_file():
                break
            time.sleep(0.05)
        self.assertTrue(marker.is_file(), "expected stop-hook to spawn outcome-worker.mjs")
        spawn_args = marker.read_text(encoding="utf-8")
        self.assertIn("outcome-worker.mjs", spawn_args)
        self.assertIn(f"--brain {brain}", spawn_args)
        self.assertIn("--spawn", spawn_args)

    def test_14_margin_queued_turn_user_step_and_already_reported(self) -> None:
        cid = "33333333-4444-5555-6666-777777777777"
        brain = self.cli_dir / "brain" / cid
        logs = brain / ".system_generated" / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        tp = logs / "transcript.jsonl"
        ip = brain / ".system_generated" / "margin" / "intent.json"
        ip.parent.mkdir(parents=True, exist_ok=True)

        env_margin = {
            **self.env,
            "AGY_WATCHDOG_NO_MARGIN_NUDGE": "0",
            "AGY_WATCHDOG_MARGIN_ENABLED": "1",
        }

        def write_tx(rows: list[dict[str, Any]]) -> None:
            tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")

        def run_pre(payload: dict[str, Any]) -> dict[str, Any]:
            proc = subprocess.run(
                [sys.executable, str(WATCH_BIN), "pre-invocation-hook"],
                input=json.dumps(payload),
                text=True,
                capture_output=True,
                env=env_margin,
                timeout=10,
                check=True,
            )
            return json.loads(proc.stdout or "{}")

        # Case A: Queued follow-up at userStep=5 where agent already wrote fresh take before delayed PreInvocation fired
        write_tx([
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "First task"},
            {"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE"},
            {"step_index": 5, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Scout around"},
            {"step_index": 6, "type": "PLANNER_RESPONSE", "status": "DONE"},
        ])
        ip.write_text(
            json.dumps({"userStep": 5, "wants": "Scout around", "take": {"stance": "fine", "label": "clear"}}),
            encoding="utf-8",
        )
        r_a = run_pre({"conversationId": cid, "lastUserInput": "Scout around"})
        self.assertEqual(r_a, {})

        # Case B: Queued follow-up at userStep=8 where agent jumped into tools (turn_step_count > 2) without updating intent.json
        write_tx([
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "First task"},
            {"step_index": 5, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Scout around"},
            {"step_index": 8, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "go"},
            {"step_index": 9, "type": "PLANNER_RESPONSE", "status": "DONE"},
            {"step_index": 10, "type": "PLANNER_RESPONSE", "status": "DONE"},
        ])
        # Simulate delayed PreInvocation when lastUserInput already changed or step changed; clean Step-1 notice omitted
        r_b1 = run_pre({"conversationId": cid, "lastUserInput": "go"})
        self.assertEqual(r_b1, {})
        # Subsequent PreInvocation in same turn still sees userStep=8 != intent.userStep=5 -> Margin Overview missing (capped at 2)
        r_b2 = run_pre({"conversationId": cid, "lastUserInput": "go"})
        msg_b2 = ((r_b2.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview missing", msg_b2)
        r_b3 = run_pre({"conversationId": cid, "lastUserInput": "go"})
        msg_b3 = ((r_b3.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview missing", msg_b3)
        r_b4 = run_pre({"conversationId": cid, "lastUserInput": "go"})
        self.assertEqual(r_b4, {})

        # Case C & D: Identical prompt string "go" at userStep=12 after userStep=8 work turn missed reporting -> detects new turn & missed last turn
        write_tx([
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "First task"},
            {"step_index": 5, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Scout around"},
            {"step_index": 8, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "go"},
            {"step_index": 11, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}]},
            {"step_index": 12, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "go"},
        ])
        r_cd = run_pre({"conversationId": cid, "lastUserInput": "go"})
        msg_cd = ((r_cd.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin missed last turn", msg_cd)

        # Case E: Tool-free direct-answer turn at userStep=12 must NOT emit "Margin missed last turn" on userStep=14
        write_tx([
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "First task"},
            {"step_index": 5, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Scout around"},
            {"step_index": 8, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "go"},
            {"step_index": 11, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}]},
            {"step_index": 12, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "pure question"},
            {"step_index": 13, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Direct answer without tools."},
            {"step_index": 14, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "next question"},
        ])
        r_e = run_pre({"conversationId": cid, "lastUserInput": "next question"})
        self.assertEqual(r_e, {})

    def test_15_broad_search_delegate_guard_and_exemptions(self) -> None:
        cid = "44444444-5555-6666-7777-888888888888"
        sub_cid = "55555555-6666-7777-8888-999999999999"
        src_dir = self.tmp / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        app_file = src_dir / "app.py"
        app_file.write_text("def foo():\n    return 1\n", encoding="utf-8")

        def pre_tool(target_cid: str, step_idx: int, name: str, args: dict[str, Any], is_sub: bool = False) -> dict[str, Any]:
            payload: dict[str, Any] = {
                "conversationId": target_cid,
                "stepIdx": step_idx,
                "cwd": str(self.tmp),
                "toolCall": {"id": f"tc-{step_idx}", "name": name, "args": args},
            }
            if is_sub:
                payload["isSubagent"] = True
            rc, out, _ = self._run_watch("pre-tool-hook", payload)
            self.assertEqual(rc, 0)
            return json.loads(out)

        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Find router", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        # Exempt calls must never increment broad search counter or block
        exempt_calls = [
            ("read_file", {"Path": str(app_file)}),
            ("run_command", {"CommandLine": "rg foo src/app.py"}),
            ("run_command", {"CommandLine": "rg foo src/app.py 2>/dev/null"}),
            ("run_command", {"CommandLine": "git grep foo -- src/app.py"}),
            ("run_command", {"CommandLine": "pytest -q | grep FAIL"}),
            ("run_command", {"CommandLine": "python3 -c 'print(\"rg foo . && find .\")'"}),
            ("run_command", {"CommandLine": "find . -maxdepth 2"}),
        ]
        for idx, (tname, targs) in enumerate(exempt_calls, 1):
            resp = pre_tool(cid, idx, tname, targs)
            self.assertEqual(resp["decision"], "allow", f"Expected allow for exempt call {tname} {targs}")

        # Broad searches: 1st and 2nd allowed silently, 3rd allowed + queues non-blocking warning once (Pick 2A)
        r1 = pre_tool(cid, 10, "run_command", {"CommandLine": "rg foo src/"})
        self.assertEqual(r1["decision"], "allow")
        r2 = pre_tool(cid, 11, "run_command", {"CommandLine": "find . -name '*.py' 2>/dev/null"})
        self.assertEqual(r2["decision"], "allow")
        r3 = pre_tool(cid, 12, "run_command", {"CommandLine": "fd router src"})
        self.assertEqual(r3["decision"], "allow")

        rc, out_warn, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Find router", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        warn_msg = ((json.loads(out_warn).get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("SEARCH-GUARD", warn_msg)
        self.assertIn("research", warn_msg)

        # 4th broad search in the same turn is allowed without duplicating warning
        r3b = pre_tool(cid, 120, "run_command", {"CommandLine": "rg bar src/"})
        self.assertEqual(r3b["decision"], "allow")
        rc, out_nowarn, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Find router", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out_nowarn), {})

        # Subagent turns are exempt from broad search guard
        for idx, cmd in enumerate(("rg a", "rg b", "find ."), 1):
            sr = pre_tool(sub_cid, idx, "run_command", {"CommandLine": cmd}, is_sub=True)
            self.assertEqual(sr["decision"], "allow")

        # Running a research subagent unlocks further searches in the turn
        r_scout = pre_tool(cid, 13, "invoke_subagent", {"TypeName": "research", "Model": "flash", "Role": "Scout", "Prompt": "Find router"})
        self.assertEqual(r_scout["decision"], "allow")
        r4 = pre_tool(cid, 14, "run_command", {"CommandLine": "fd router src"})
        self.assertEqual(r4["decision"], "allow")

        # New user turn resets counter and warns once on 3rd broad search
        rc, _, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "New search turn", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(pre_tool(cid, 20, "run_command", {"CommandLine": "rg alpha src/"})["decision"], "allow")
        self.assertEqual(pre_tool(cid, 21, "run_command", {"CommandLine": "rg beta src/"})["decision"], "allow")
        self.assertEqual(pre_tool(cid, 22, "run_command", {"CommandLine": "rg gamma src/"})["decision"], "allow")
        rc, out_warn2, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "New search turn", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        warn_msg2 = ((json.loads(out_warn2).get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("SEARCH-GUARD", warn_msg2)
        st = json.loads((self.wd_home / "state.json").read_text(encoding="utf-8"))
        self.assertGreaterEqual(int(st.get("search_guards_warned") or 0), 2)

    def test_16_consecutive_different_verify_failures_escalation_nudge(self) -> None:
        cid = "66666666-7777-8888-9999-000000000000"
        logs = self.cli_dir / "brain" / cid / ".system_generated" / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        tp = logs / "transcript.jsonl"

        def write_tx(rows: list[dict[str, Any]]) -> None:
            tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")

        rows: list[dict[str, Any]] = [
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Fix tests"},
        ]
        write_tx(rows)

        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Fix tests", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        # 3 different non-zero command failures in transcript.jsonl
        rows.extend([
            {"step_index": 1, "type": "GENERIC", "status": "ERROR", "content": "AssertionError: alpha\nCommand exited with code 1"},
            {"step_index": 2, "type": "GENERIC", "status": "ERROR", "content": "TypeError: beta\nCommand exited with code 1"},
            {"step_index": 3, "type": "GENERIC", "status": "ERROR", "content": "ValueError: gamma\nCommand exited with code 1"},
        ])
        write_tx(rows)

        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Fix tests", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        resp = json.loads(out)
        msg = ((resp.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Verify-Escalation Check", msg)
        self.assertIn("3 consecutive failed", msg)
        self.assertNotIn("Thrash Circuit-Breaker", msg)

        # No new step -> no duplicate spam
        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Fix tests", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        # Passing step resets consecutive_any_err cleanly; a single subsequent failure does not re-trigger
        rows.append({"step_index": 4, "type": "GENERIC", "status": "DONE", "content": "14 passed\nCommand exited with code 0"})
        write_tx(rows)
        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Fix tests", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

        rows.append({"step_index": 5, "type": "GENERIC", "status": "ERROR", "content": "SyntaxError: delta\nCommand exited with code 1"})
        write_tx(rows)
        rc, out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Fix tests", "cwd": str(self.tmp)},
        )
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})

    def test_17_secret_access_guard_file_tools_and_shell(self) -> None:
        cid = "77777777-8888-9999-0000-111111111111"
        self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Check secret guard", "cwd": str(self.tmp)})

        def pre_tool(name: str, args: dict[str, Any], step_idx: int = 2) -> dict[str, Any]:
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": step_idx,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"sg-{step_idx}", "name": name, "args": args},
                },
            )
            self.assertEqual(rc, 0)
            return json.loads(out)

        home = Path.home()
        blocked_file_cases = [
            ("view_file", {"AbsolutePath": str(home / ".ssh" / "id_ed25519")}),
            ("read_file", {"Path": "~/.gnupg/secring.gpg"}),
            ("read_file", {"Path": "~/.aws/credentials"}),
            ("read_file", {"Path": "~/.azure/accessTokens.json"}),
            ("read_file", {"Path": "~/.kube/config"}),
            ("read_file", {"Path": "~/.docker/config.json"}),
            ("read_file", {"Path": "~/.config/gcloud/application_default_credentials.json"}),
            ("read_file", {"Path": "~/.git-credentials"}),
            ("read_file", {"Path": "~/.local/state/agy/peer_secret.json"}),
            ("read_file", {"Path": str(self.tmp / ".env")}),
            ("edit_file", {"Path": str(self.tmp / ".env.local")}),
            ("write_file", {"Path": str(self.tmp / "server.pem")}),
            ("read_file", {"Path": str(self.tmp / "priv.key")}),
            ("read_file", {"Path": str(self.tmp / "cert.p12")}),
            ("read_file", {"Path": str(self.tmp / "trust.jks")}),
            ("read_file", {"Path": str(self.tmp / "credentials.json")}),
            ("read_file", {"Path": str(self.tmp / "db-credentials.yaml")}),
            ("grep_search", {"SearchPath": str(home / ".ssh"), "Query": "BEGIN"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Includes": [".env"]}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Includes": ["*.pem"]}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Includes": [".env*"]}),
            ("grep_search", {"SearchPath": str(self.tmp), "Includes": ["**/*.key"], "Query": "BEGIN"}),
            ("grep_search", {"SearchPath": "~", "Includes": [".ssh/*"], "Query": "BEGIN"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "apps/*/.env"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "certs/*.pem"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "apps/*/.env*"}),
            ("grep_search", {"SearchPath": "/", "Includes": ["**/.aws/*"], "Query": "SECRET"}),
            ("grep_search", {"SearchPath": str(self.tmp), "Includes": ["*.{pem,key}"], "Query": "BEGIN"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "apps/*/*.env*"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "{.env,.env.local}"}),
            ("grep_search", {"SearchPath": "~", "Includes": [".{ssh,aws}/*"], "Query": "BEGIN"}),
            ("Glob", {"path": str(self.tmp), "pattern": ".env"}),
            ("Glob", {"path": str(self.tmp), "pattern": "*.pem"}),
            ("Grep", {"path": str(self.tmp), "glob": "*.pem"}),
        ]
        for idx, (tname, targs) in enumerate(blocked_file_cases, 10):
            resp = pre_tool(tname, targs, step_idx=idx)
            self.assertEqual(resp["decision"], "deny", f"Expected deny for {tname} {targs}")
            self.assertIn("Watchdog Secret Guard", resp["reason"])

        allowed_file_cases = [
            ("read_file", {"Path": str(self.tmp / ".env.example")}),
            ("read_file", {"Path": str(self.tmp / ".env.sample")}),
            ("read_file", {"Path": str(self.tmp / ".env.template")}),
            ("read_file", {"Path": str(self.tmp / "src" / "credentials.ts")}),
            ("edit_file", {"Path": str(self.tmp / "src" / "auth_credentials.py")}),
            ("read_file", {"Path": str(self.tmp / "src" / "env_helper.ts")}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "apps/*/.env.example"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Pattern": "apps/*/*.env.example"}),
            ("grep_search", {"SearchPath": str(self.tmp), "Includes": ["src/*.ts"], "Query": "export"}),
            ("Grep", {"path": str(self.tmp), "pattern": ".env"}),
            ("find_by_name", {"SearchDirectory": str(self.tmp), "Includes": ["!*.pem"]}),
        ]
        for idx, (tname, targs) in enumerate(allowed_file_cases, 100):
            resp = pre_tool(tname, targs, step_idx=idx)
            self.assertEqual(resp["decision"], "allow", f"Expected allow for {tname} {targs}")

        blocked_cmds = [
            "cat ~/.ssh/id_rsa",
            "cat $HOME/.aws/credentials",
            "cat ~/.local/state/agy/token",
            "ls $HOME/.local/state/agy",
            "cd ~/.ssh && ls",
            "cd $HOME && cat .ssh/id_rsa",
            "cd -P $HOME && cat .ssh/id_rsa",
            "cd -P ~/.ssh && cat id_rsa",
            "cd ${HOME} && cat .aws/credentials",
            "cd && cat .ssh/id_rsa",
            "cat .env",
            "cat .env*",
            "cat *.env*",
            "cat *.env",
            "head .env*",
            "grep KEY .env*",
            "cat .env.*",
            "cat<.env",
            "<.env cat",
            "(cat .env)",
            '(FOO=.env; cat "$FOO")',
            "(cd $HOME && cat .ssh/id_rsa)",
            "echo $(cat .env)",
            "node --env-file=.env app.js",
            'FOO=.env cat "$FOO"',
            'FOO=.env; cat "$FOO"',
            'env FOO=.env cat "$FOO"',
            'D=.ssh; cat ~/"$D"/id_rsa',
            'S=~/.ssh/id_rsa python3 -c "import os; print(open(os.environ[\'S\']).read())"',
            "bash -c 'cat ~/.ssh/id_rsa'",
            "sh -c 'env'",
            f"python3 -c 'open(\"{home / '.ssh' / 'id_rsa'}\").read()'",
            "python3 -c'open(\".env\").read()'",
            "python3 -uc \"open('.env').read()\"",
            "node -pe \"require('fs').readFileSync('.env','utf8')\"",
            "node -pe \"require('fs').readFileSync(`.env`,'utf8')\"",
            "node --eval \"require('fs').readFileSync('.env','utf8')\"",
            "node --eval=\"require('fs').readFileSync('.env','utf8')\"",
            "node -p \"require('fs').readFileSync('.env','utf8')\"",
            "node -e\"require('fs').readFileSync('.env','utf8')\"",
            "perl -pe 'open(F,\".env\")'",
            "perl -pe 'open(F,\"<.env\")'",
            "perl -lne 'open(F,\".env\")'",
            "perl -E 'open(F,\".env\")'",
            "perl -ne 'open(F,\".env\")'",
            "find . -name '.env*'",
            "rg foo --glob '*.env*'",
            "cat -E ~/.ssh/id_rsa",
            "python3 -E .env",
            "rg --ignore-file .env foo",
            "env",
            "sudo env",
            "printenv",
            "export",
            "export -p",
            "declare -x",
            "set",
            "cat /proc/self/environ",
            "cat /proc/*/environ",
        ]
        for idx, cmd_str in enumerate(blocked_cmds, 200):
            resp = pre_tool("run_command", {"CommandLine": cmd_str}, step_idx=idx)
            self.assertEqual(resp["decision"], "deny", f"Expected deny for command: {cmd_str}")
            self.assertIn("Watchdog Secret Guard", resp["reason"])

        allowed_cmds = [
            "env VAR=1 pytest -q",
            "export FOO=bar && echo ok",
            "declare -x FOO=bar",
            "set -euo pipefail && echo ok",
            "git restore --staged .env",
            'git commit -m "avoid leaking .env secrets"',
            "git commit --message=.env",
            "cat .env.example",
            "cat *.env.ts",
            'FOO=.env.example cat "$FOO"',
            "bash -c 'echo ok'",
            "python3 -m unittest discover -v",
            "python3 -c 'print(\"rg foo . && find .\", obj.key)'",
            "python3 -c'print(\"ok\")'",
            "node -pe \"1 + 1\"",
            "perl -pe 's/foo/bar/g' src/app.ts",
            "find . -not -name '.env*'",
            "find . ! -name '*.pem'",
            "rg foo --glob '!*.env*' --glob '!*.pem'",
            "grep -rn foo --exclude='*.pem'",
        ]
        for idx, cmd_str in enumerate(allowed_cmds, 300):
            resp = pre_tool("run_command", {"CommandLine": cmd_str}, step_idx=idx)
            self.assertEqual(resp["decision"], "allow", f"Expected allow for command: {cmd_str}")

    def test_18_desktop_subagent_detection_and_sqlite_memoization(self) -> None:
        desk_dir = self.tmp / "desktop_data"
        (desk_dir / "brain").mkdir(parents=True, exist_ok=True)
        env_desk = {**self.env, "AGY_DESKTOP_DATA_DIR": str(desk_dir)}

        # Case 1: Desktop subagent metadata JSON under desktop_data/brain/<parent>/.system_generated/subagents/<cid>.json
        parent_cid = "88888888-1111-2222-3333-444444444444"
        sub_desk = "88888888-aaaa-bbbb-cccc-111111111111"
        sub_meta = desk_dir / "brain" / parent_cid / ".system_generated" / "subagents" / f"{sub_desk}.json"
        sub_meta.parent.mkdir(parents=True, exist_ok=True)
        sub_meta.write_text("{}", encoding="utf-8")

        self._run_watch("pre-invocation-hook", {"conversationId": sub_desk, "lastUserInput": "rg something"}, extra_env=env_desk)
        sess_desk = json.loads((self.wd_home / "sessions" / f"{sub_desk}.json").read_text(encoding="utf-8"))
        self.assertTrue(sess_desk["is_subagent"])

        # Case 2: Desktop conversation_summaries.db fallback (nesting_depth > 0 / parent_conversation_id)
        sub_sql = "88888888-dddd-eeee-ffff-222222222222"
        sum_db = desk_dir / "conversation_summaries.db"
        conn = sqlite3.connect(str(sum_db))
        conn.execute(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, parent_conversation_id TEXT, nesting_depth INTEGER)"
        )
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?, ?, ?)",
            (sub_sql, parent_cid, 1),
        )
        conn.commit()
        conn.close()

        self._run_watch("pre-invocation-hook", {"conversationId": sub_sql, "lastUserInput": "find all"}, extra_env=env_desk)
        sess_sql = json.loads((self.wd_home / "sessions" / f"{sub_sql}.json").read_text(encoding="utf-8"))
        self.assertTrue(sess_sql["is_subagent"])
        self.assertEqual(sess_sql["parent_cid"], parent_cid)

        # Memoized even after DB removal; subagent broad searches remain exempt
        sum_db.unlink()
        for idx, cmd in enumerate(("rg a src/", "rg b src/", "find ."), 1):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": sub_sql,
                    "stepIdx": idx,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"dsub-{idx}", "name": "run_command", "args": {"CommandLine": cmd}},
                },
                extra_env=env_desk,
            )
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out)["decision"], "allow")
        sess_after = json.loads((self.wd_home / "sessions" / f"{sub_sql}.json").read_text(encoding="utf-8"))
        self.assertEqual(sess_after["turn_broad_searches"], 0)

    def test_19_parallel_batch_thrash_coalescing_and_hook_denial_ignored(self) -> None:
        cid = "99999999-1111-2222-3333-444444444444"
        logs = self.cli_dir / "brain" / cid / ".system_generated" / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        tp = logs / "transcript.jsonl"

        rows = [
            {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Run checks"},
        ]
        tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
        self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Run checks", "cwd": str(self.tmp)})

        rows.extend([
            {"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE"},
            # 3 parallel failures in the same batch (step_index 2, 3, 4 under PLANNER_RESPONSE 1) -> coalesced to +1
            {"step_index": 2, "type": "GENERIC", "status": "ERROR", "content": "AssertionError: a\nCommand exited with code 1"},
            {"step_index": 3, "type": "GENERIC", "status": "ERROR", "content": "AssertionError: b\nCommand exited with code 1"},
            {"step_index": 4, "type": "GENERIC", "status": "ERROR", "content": "AssertionError: c\nCommand exited with code 1"},
            # Hook denials must be ignored completely
            {"step_index": 5, "type": "PLANNER_RESPONSE", "status": "DONE"},
            {"step_index": 6, "type": "GENERIC", "status": "ERROR", "content": "[Watchdog] Blocked 3rd identical call"},
            {"step_index": 7, "type": "GENERIC", "status": "ERROR", "content": "[Watchdog Secret Guard] Blocked access"},
            {"step_index": 8, "type": "GENERIC", "status": "ERROR", "content": "tool call denied by pre-tool hook"},
        ])
        tp.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")

        # Simulate next model step picking up transcript errors
        rc, out, _ = self._run_watch("pre-invocation-hook", {"conversationId": cid, "lastUserInput": "Run checks", "cwd": str(self.tmp)})
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), {})
        sess = json.loads((self.wd_home / "sessions" / f"{cid}.json").read_text(encoding="utf-8"))
        self.assertEqual(sess["consecutive_any_err"]["count"], 1)
        self.assertEqual(sess["consecutive_same_err"]["count"], 1)

    def test_20_monotonic_tool_stall_desktop_pruning_session_gc_and_enospc(self) -> None:
        self._release_watcher_lock()
        desk_dir = self.tmp / "desktop_data"
        (desk_dir / "brain").mkdir(parents=True, exist_ok=True)
        env_desk = {**self.env, "AGY_DESKTOP_DATA_DIR": str(desk_dir)}

        (self.wd_home / "state.json").write_text(
            json.dumps({"enabled": True, "tool_warn_s": 60}),
            encoding="utf-8",
        )
        sess_dir = self.wd_home / "sessions"
        sess_dir.mkdir(parents=True, exist_ok=True)

        loader = importlib.machinery.SourceFileLoader("agy_watch_mod2", str(WATCH_BIN))
        spec = importlib.util.spec_from_loader("agy_watch_mod2", loader)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        boot_id = mod._get_boot_id()

        # 1. Wall-clock jump (+200s) with recent monotonic ns -> NO tool_stall_alert
        cid_mono = "aaaa0000-1111-2222-3333-444444444444"
        self._create_conv_db(cid_mono, [(1, 15, 3), (2, 132, 2)])
        (sess_dir / f"{cid_mono}.json").write_text(
            json.dumps(
                {
                    "cid": cid_mono,
                    "phase": "tool",
                    "inflight_tools": {
                        "m1": {
                            "started_mono_ns": time.monotonic_ns() - 1_000_000_000,
                            "started_epoch": time.time() - 200.0,
                            "boot_id": boot_id,
                            "step_idx": 2,
                            "name": "run_command",
                        },
                        # call_mcp_tool at 120s must NOT trigger (<360s threshold)
                        "m2": {
                            "started_mono_ns": time.monotonic_ns() - 120_000_000_000,
                            "started_epoch": time.time() - 120.0,
                            "boot_id": boot_id,
                            "step_idx": 2,
                            "name": "call_mcp_tool",
                        },
                    },
                    "last_alert": None,
                }
            ),
            encoding="utf-8",
        )

        # 2. Desktop task-<idx>.log prunes inflight tool cleanly
        cid_desk_prune = "bbbb0000-1111-2222-3333-444444444444"
        desk_task = desk_dir / "brain" / cid_desk_prune / ".system_generated" / "tasks" / "task-7.log"
        desk_task.parent.mkdir(parents=True, exist_ok=True)
        desk_task.write_text("running in background\n", encoding="utf-8")
        (sess_dir / f"{cid_desk_prune}.json").write_text(
            json.dumps(
                {
                    "cid": cid_desk_prune,
                    "phase": "tool",
                    "inflight_tools": {
                        "dp1": {
                            "started_mono_ns": time.monotonic_ns() - 10_000_000_000,
                            "started_epoch": time.time() - 10.0,
                            "boot_id": boot_id,
                            "step_idx": 7,
                            "name": "run_command",
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
        # Keep cid_desk_prune presence unlocked? No, make sure it's closed only after prune or check directly:
        # Run daemon-loop while holding presence lock for both so it inspects them and exits once idle?
        # Wait: daemon-loop only exits when any_active is False; so run 1 tick by letting phase=tool exit?
        # Wait: if phase="tool" and has_running_db=True, any_active is True!
        # So test Desktop pruning & monotonic stall in daemon-loop via a closed-on-2nd-tick or presence lock release,
        # OR test monotonic/pruning by releasing presence lock after 1 poll!
        pl1 = self.cli_dir / "presence" / f"{cid_mono}.lock"
        pl2 = self.cli_dir / "presence" / f"{cid_desk_prune}.lock"
        with pl1.open("w+") as fh1, pl2.open("w+") as fh2:
            fcntl.flock(fh1.fileno(), fcntl.LOCK_EX)
            fcntl.flock(fh2.fileno(), fcntl.LOCK_EX)
            proc = subprocess.Popen(
                [str(WATCH_BIN), "daemon-loop"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=env_desk,
            )
            try:
                time.sleep(0.35)
                fcntl.flock(fh1.fileno(), fcntl.LOCK_UN)
                fcntl.flock(fh2.fileno(), fcntl.LOCK_UN)
                rc = proc.wait(timeout=5)
                self.assertEqual(rc, 0)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=2)
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.stderr is not None:
                    proc.stderr.close()

        s_mono = json.loads((sess_dir / f"{cid_mono}.json").read_text(encoding="utf-8"))
        self.assertIsNone(s_mono.get("last_alert"))
        s_dp = json.loads((sess_dir / f"{cid_desk_prune}.json").read_text(encoding="utf-8"))
        self.assertEqual(s_dp["inflight_tools"], {})

        # 3. Stale >7d session GC on prune_stale_sessions
        old_json = sess_dir / "cccc0000-1111-2222-3333-444444444444.json"
        old_lock = sess_dir / "cccc0000-1111-2222-3333-444444444444.lock"
        fresh_json = sess_dir / "dddd0000-1111-2222-3333-444444444444.json"
        fresh_sibling_old_lock = sess_dir / "dddd0000-1111-2222-3333-444444444444.lock"
        orphan_old_lock = sess_dir / "eeee0000-1111-2222-3333-444444444444.lock"
        old_json.write_text("{}", encoding="utf-8")
        old_lock.write_text("", encoding="utf-8")
        fresh_json.write_text("{}", encoding="utf-8")
        fresh_sibling_old_lock.write_text("", encoding="utf-8")
        orphan_old_lock.write_text("", encoding="utf-8")
        old_ts = time.time() - (8 * 86400)
        os.utime(old_json, (old_ts, old_ts))
        os.utime(old_lock, (old_ts, old_ts))
        os.utime(fresh_sibling_old_lock, (old_ts, old_ts))
        os.utime(orphan_old_lock, (old_ts, old_ts))

        with mock.patch.object(mod, "SESSIONS_DIR", sess_dir), mock.patch.object(
            mod, "CLI_DATA_DIR", self.cli_dir
        ):
            removed = mod.prune_stale_sessions()
        self.assertEqual(removed, 3)
        self.assertFalse(old_json.exists())
        self.assertFalse(old_lock.exists())
        self.assertTrue(fresh_json.exists())
        self.assertTrue(fresh_sibling_old_lock.exists())
        self.assertFalse(orphan_old_lock.exists())

        # 4. ENOSPC fail-open on atomic_write_json, append_event, log_line
        import errno as _errno
        with mock.patch.object(Path, "write_text", side_effect=OSError(_errno.ENOSPC, "No space left")):
            ok = mod.atomic_write_json(self.tmp / "fail.json", {"a": 1})
            self.assertFalse(ok)
        with mock.patch.object(Path, "open", side_effect=OSError(_errno.ENOSPC, "No space left")):
            mod.append_event(cid_mono, "test_ev")
            mod.log_line("test log")

    def test_21_compact_zero_planner_turn_and_rtk_git_guard_dedup(self) -> None:
        cid = "88888888-9999-aaaa-bbbb-cccccccccccc"
        brain = self.cli_dir / "brain" / cid
        logs = brain / ".system_generated" / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        tp = logs / "transcript.jsonl"
        ip = brain / ".system_generated" / "margin" / "intent.json"
        ip.parent.mkdir(parents=True, exist_ok=True)

        env_margin = {
            **self.env,
            "AGY_WATCHDOG_NO_MARGIN_NUDGE": "0",
            "AGY_WATCHDOG_MARGIN_ENABLED": "1",
        }

        def run_pre(payload: dict[str, Any]) -> dict[str, Any]:
            proc = subprocess.run(
                [sys.executable, str(WATCH_BIN), "pre-invocation-hook"],
                input=json.dumps(payload),
                text=True,
                capture_output=True,
                env=env_margin,
                timeout=10,
                check=True,
            )
            return json.loads(proc.stdout or "{}")

        # 1. Prior work turn at step 10 reported Margin, then `/compact` at step 239 had 0 PLANNER_RESPONSE steps
        ip.write_text(
            json.dumps({"userStep": 10, "wants": "Audit hooks", "take": {"stance": "fine", "label": "audit"}}),
            encoding="utf-8",
        )
        tp.write_text(
            "".join(
                json.dumps(r) + "\n"
                for r in [
                    {"step_index": 10, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Audit hooks"},
                    {
                        "step_index": 11,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}],
                    },
                    {"step_index": 239, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "/compact"},
                    {"step_index": 240, "type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "content": "Compacting"},
                    {"step_index": 242, "type": "CHECKPOINT", "source": "SYSTEM", "content": "# Resuming"},
                    {"step_index": 243, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "whats next?"},
                ]
            ),
            encoding="utf-8",
        )
        r_after_compact = run_pre({"conversationId": cid, "lastUserInput": "whats next?"})
        self.assertEqual(r_after_compact, {})

        # 1b. Pre-flush `PreInvocation` after `/compact` (before new USER_INPUT flushes to transcript.jsonl)
        # must return {} on Step 1 AND still bind the deferred userStep on Step 2 to catch missing Margin.
        cid_pf = "deadbeef-1111-2222-3333-444444444444"
        brain_pf = self.cli_dir / "brain" / cid_pf
        tp_pf = brain_pf / ".system_generated" / "logs" / "transcript.jsonl"
        tp_pf.parent.mkdir(parents=True, exist_ok=True)
        tp_pf.write_text(
            "".join(
                json.dumps(r) + "\n"
                for r in [
                    {"step_index": 10, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Audit hooks"},
                    {"step_index": 11, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Pure text reply."},
                    {"step_index": 239, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "/compact"},
                    {"step_index": 240, "type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "content": "Compacting"},
                    {"step_index": 242, "type": "CHECKPOINT", "source": "SYSTEM", "content": "# Resuming"},
                ]
            ),
            encoding="utf-8",
        )
        self.assertEqual(run_pre({"conversationId": cid_pf, "lastUserInput": "whats next?"}), {})
        tp_pf.write_text(
            tp_pf.read_text(encoding="utf-8")
            + "".join(
                json.dumps(r) + "\n"
                for r in [
                    {"step_index": 243, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "whats next?"},
                    {
                        "step_index": 244,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}],
                    },
                ]
            ),
            encoding="utf-8",
        )
        r_pf_s2 = run_pre({"conversationId": cid_pf, "lastUserInput": "whats next?"})
        msg_pf_s2 = ((r_pf_s2.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview missing", msg_pf_s2)

        # 1c. Pre-flush `PreInvocation` after a tool-free turn (even when two turns ago missed Margin) must not false-warn.
        cid_tf = "cafebabe-1111-2222-3333-444444444444"
        tp_tf = self.cli_dir / "brain" / cid_tf / ".system_generated" / "logs" / "transcript.jsonl"
        tp_tf.parent.mkdir(parents=True, exist_ok=True)
        tp_tf.write_text(
            "".join(
                json.dumps(r) + "\n"
                for r in [
                    {"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Turn 0 work"},
                    {
                        "step_index": 1,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [{"name": "read_file", "args": {"Path": "a.py"}}],
                    },
                    {"step_index": 10, "type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Turn 1 pure Q&A"},
                ]
            ),
            encoding="utf-8",
        )
        r_tf_1 = run_pre({"conversationId": cid_tf, "lastUserInput": "Turn 1 pure Q&A"})
        msg_tf_1 = ((r_tf_1.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin missed last turn", msg_tf_1)
        tp_tf.write_text(
            tp_tf.read_text(encoding="utf-8")
            + json.dumps({"step_index": 11, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "42."})
            + "\n",
            encoding="utf-8",
        )
        self.assertEqual(run_pre({"conversationId": cid_tf, "lastUserInput": "Turn 2 before flush"}), {})

        # 2. When RTK PreToolUse hook is installed & enabled in config, Watchdog skips duplicate git guard
        #    (while failing closed if hooks.json is corrupt or lacks rtk-safe-hook).
        cfg_dir = self.cli_dir.parent / "config"
        rtk_plugin_dir = cfg_dir / "plugins" / "rtk"
        rtk_plugin_dir.mkdir(parents=True, exist_ok=True)
        (cfg_dir / "config.json").write_text(json.dumps({"plugins": {"rtk": {"enabled": True}}}), encoding="utf-8")

        repo = self.tmp / "rtk_dedup_repo"
        repo.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test"], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.email", "t@example.com"], check=True)
        (repo / "README.md").write_text("init\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "README.md"], check=True)
        subprocess.run(["git", "-C", str(repo), "commit", "-qm", "init"], check=True)
        (repo / "README.md").write_text("dirty\n", encoding="utf-8")

        # Corrupt hooks.json fails closed -> Watchdog git guard remains active
        (rtk_plugin_dir / "hooks.json").write_text("{corrupt", encoding="utf-8")
        rc_corrupt, out_corrupt, _ = self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 2,
                "cwd": str(repo),
                "toolCall": {"id": "rtk-dedup-0", "name": "run_command", "args": {"CommandLine": "git reset --hard HEAD"}},
            },
        )
        self.assertEqual(rc_corrupt, 0)
        self.assertEqual(json.loads(out_corrupt)["decision"], "deny")

        # Valid rtk-safe-hook registration -> Watchdog skips duplicate git guard
        (rtk_plugin_dir / "hooks.json").write_text(
            json.dumps(
                {
                    "rtk-rewrite": {
                        "enabled": True,
                        "PreToolUse": [
                            {
                                "matcher": "run_command",
                                "hooks": [{"type": "command", "command": "./scripts/rtk-safe-hook.py"}],
                            }
                        ],
                    }
                }
            ),
            encoding="utf-8",
        )

        rc_git, out_git, _ = self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 3,
                "cwd": str(repo),
                "toolCall": {"id": "rtk-dedup-1", "name": "run_command", "args": {"CommandLine": "git reset --hard HEAD"}},
            },
        )
        self.assertEqual(rc_git, 0)
        self.assertEqual(json.loads(out_git)["decision"], "allow")
        st_path = self.wd_home / "state.json"
        st = json.loads(st_path.read_text(encoding="utf-8")) if st_path.is_file() else {}
        self.assertEqual(int(st.get("git_guards_blocked") or 0), 1)

        # Secret guard remains active even when RTK handles git guard
        rc_sec, out_sec, _ = self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 4,
                "cwd": str(repo),
                "toolCall": {"id": "rtk-dedup-2", "name": "run_command", "args": {"CommandLine": "cat .env"}},
            },
        )
        self.assertEqual(rc_sec, 0)
        self.assertEqual(json.loads(out_sec)["decision"], "deny")
        st_after = json.loads(st_path.read_text(encoding="utf-8"))
        self.assertEqual(int(st_after.get("git_guards_blocked") or 0), 1)
        self.assertEqual(int(st_after.get("secret_guards_blocked") or 0), 1)

    def test_22_heredoc_routing_inline_predicates_and_scratch_tempfile_guards(self) -> None:
        cid = "22222222-3333-4444-5555-666666666666"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Test heredoc and inline secret guards", "cwd": str(self.tmp)},
        )

        def pre_cmd(cmd_str: str, step_idx: int) -> dict[str, Any]:
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": step_idx,
                    "cwd": str(self.tmp),
                    "toolCall": {"id": f"hd-{step_idx}", "name": "run_command", "args": {"CommandLine": cmd_str}},
                },
            )
            self.assertEqual(rc, 0)
            return json.loads(out)

        home = Path.home()
        ssh_key = home / ".ssh" / "id_rsa"

        blocked_heredoc_and_inline_cmds = [
            # Spaceless single-token Python heredoc expression reading ~/.ssh/id_rsa
            f"python3 - <<'PY'\nprint(open('{ssh_key}').read())\nPY",
            f"python3<<'PY'\nprint(open('{ssh_key}').read())\nPY",
            "python3 - <<-'PY'\n\tprint(open('.env').read())\n\tPY",
            "python3 - <<'PY'\nprint(open('.env').read())",
            "python3 - <<'PY'\nfrom pathlib import Path\nprint(Path('.env').read_text())\nPY",
            "python3 - <<'PY'\nprint(open(b'.env', 'rb').read())\nPY",
            "python3 - <<'PY'\nprint(open('.' + 'env').read())\nPY",
            "python3 - <<'PY'\nfrom pathlib import Path\nprint((Path.home() / '.ssh' / 'id_rsa').read_text())\nPY",
            "python3 - <<'PY'\nimport dotenv\ndotenv.load_dotenv()\nPY",
            "python3 -c 'from dotenv import dotenv_values; print(dotenv_values())'",
            "python3 - <<'PY'\nprint(open('/proc/self/environ').read())\nPY",
            # Node / Perl / Ruby / Shell heredocs & inline env loaders
            "node <<'JS'\nconst fs = require('fs');\nconsole.log(fs.readFileSync('.credentials.json', 'utf8'));\nJS",
            "node - <<'JS'\nprocess.loadEnvFile('.env');\nJS",
            "node -e \"process.loadEnvFile()\"",
            "node -e \"require('dotenv/config')\"",
            "node -r dotenv/config -e \"console.log('ok')\"",
            "perl <<'PL'\nopen(my $fh, '<', '.env') or die;\nprint <$fh>;\nPL",
            "ruby <<'RB'\nputs File.read('priv.key')\nRB",
            "bash <<'SH'\ncat ~/.ssh/id_rsa\nSH",
            "bash<<'SH'\ncat .env\nSH",
            "sh <<'SH'\nprintenv\nSH",
            # Piped heredocs, here-strings, unquoted heredoc cmd-subs, cmd-sub heredocs, and post-heredoc commands
            "cat <<'PY' | python3 -\nprint(open('.env').read())\nPY",
            "cat <<'SH' | bash\ncat .env\nSH",
            "cat <<'EOF' | xargs cat\n.env\nEOF",
            "cat <<EOF\n$(cat .env)\nEOF",
            "cat <<EOF\n`printenv`\nEOF",
            "X=$(python3 - <<'PY'\nprint(open('.env').read())\nPY\n)",
            'X="$(cat .env)"',
            'echo "$(printenv)"',
            f'python3 - <<<"print(open(\'{ssh_key}\').read())"',
            "bash <<< 'cat .env'",
            "python3 - <<'PY'\nprint('ok')\nPY\ncat .env",
            # Embedded shell execution inside inline scripts
            "python3 -c 'import os; os.system(\"cat .env\")'",
            "node -e 'require(\"child_process\").execSync(\"cat .env\")'",
            # Adversarial tempfile & positive-selection bypass attempts
            "python3 - <<'PY'\nimport tempfile\nprint(open('.env').read())\nPY",
            (
                "python3 - <<'PY'\n"
                "import tempfile\nfrom pathlib import Path\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    print((Path(tmp) / '..' / '.env').read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "import tempfile\nfrom pathlib import Path\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    repo = Path(tmp)\n"
                "    repo = Path('.')\n"
                "    print((repo / '.env').read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "import tempfile\n"
                "def Path(_x):\n"
                "    return __import__('pathlib').Path('.')\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    print((Path(tmp) / '.env').read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "import subprocess, tempfile\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    subprocess.run(['cat', '.env'], check=True)\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "import subprocess, tempfile\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                f"    subprocess.run(['git', '-C', '{self.tmp}', 'show', 'HEAD:.env'], cwd=tmp)\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "for p in Path('.').iterdir():\n"
                "    if p.name == '.env':\n"
                "        print(p.read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "for p in Path('.').iterdir():\n"
                "    if p.name != '.env':\n"
                "        continue\n"
                "    print(p.read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "print([p.read_text() for p in Path('.').iterdir() if p.name != '.env' or True])\n"
                "PY"
            ),
            (
                "node - <<'JS'\n"
                "const fs = require('node:fs'), os = require('node:os'), path = require('node:path');\n"
                "const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 't-'));\n"
                "console.log(fs.readFileSync('.env', 'utf8'));\n"
                "JS"
            ),
            # Fallback heredoc writing & running scripts, non-standard interpreters, compound blocks, and git ref:path
            f"cat <<'SH' > {self.tmp / 'run.sh'} && bash {self.tmp / 'run.sh'}\ncat ~/.ssh/id_rsa\nSH",
            f"cat <<'PY' > {self.tmp / 'run.py'} && python3 {self.tmp / 'run.py'}\nprint(open('.env').read())\nPY",
            f"cat <<'MD' > {self.tmp / 'notes.md'}\nNever run `cat ~/.ssh/id_rsa` or `open('.env')`.\nMD",
            "php <<'PHP'\n<?php echo file_get_contents('.env');\nPHP",
            "php -r \"echo file_get_contents('.env');\"",
            "lua - <<'LUA'\nprint(io.open('.env'):read('*a'))\nLUA",
            "lua -e \"print(io.open('.env'):read('*a'))\"",
            "pypy3 - <<'PY'\nprint(open('.env').read())\nPY",
            "sqlite3 <<'SQL'\n.read .env\nSQL",
            "{ python3 -; } <<'PY'\nprint(open('.env').read())\nPY",
            "git show HEAD:.env",
            "git show :0:.env",
            "git show HEAD:config/credentials",
            # Flag-bearing wrappers, package runners, dotenv CLI, unscoped --exclude argv smuggling, deep nesting
            "timeout -k 5 30 python3 -c \"print(open('.env').read())\"",
            "nice -n 10 python3 -c \"print(open('.env').read())\"",
            f"sudo -u root bash <<'SH'\ncat {ssh_key}\nSH",
            "uv run -q python3 -c \"print(open('.env').read())\"",
            "uv run --env-file .env python3 app.py",
            "npx -y tsx -e \"console.log(require('fs').readFileSync('.env','utf8'))\"",
            "pnpm --filter @repo/server exec node -e \"process.loadEnvFile('.env')\"",
            "pnpm exec dotenv -- node -e \"console.log(1)\"",
            "python3 -m dotenv list",
            "dotenv list",
            "bash -c 'cat \"$1\"' --exclude .env",
            "python3 -c 'import sys; print(open(sys.argv[2]).read())' --exclude .env",
            "node -e 'console.log(require(\"fs\").readFileSync(process.argv[2], \"utf8\"))' -- --exclude .env",
            "bash -c \"bash -c 'bash -c \\\"bash -c '\\''cat .env'\\''\\\"'\"",
            # Bash ANSI-C `$'...'` quoting, nested JS template literals, escapes, concat, backticks, spawnSync
            "echo $'it\\'s'; python3 - <<'PY'\nprint(open('.env').read())\nPY",
            "python3 -c $'print(open(\\x22.env\\x22).read())'",
            "cat $'\\x2eenv'",
            "node -e 'const fs = require(\"fs\"); console.log(`${fs.readFileSync(`.env`, \"utf8\")}`)'",
            "node - <<'JS'\nconst fs = require('fs');\nconsole.log(fs.readFileSync(`\n.env`.trim(), 'utf8'));\nJS",
            "node -e \"console.log(require('fs').readFileSync('.' + 'env', 'utf8'))\"",
            "node -e \"console.log(require('fs').readFileSync('\\\\x2eenv', 'utf8'))\"",
            "perl -e 'print `cat .env`'",
            "perl -e 'open(my $f, \"<\", \".\" . \"env\")'",
            "ruby -e 'puts `cat .env`'",
            "ruby -e 'system \"cat .env\"'",
            "ruby -e 'puts %x(cat .env)'",
            "node -e 'require(\"child_process\").spawnSync(\"sh\", [\"-c\", \"cat .env\"])'",
            # Scratch symlink escapes, subprocess cwd overrides, De Morgan inversions, Python import aliases
            (
                "python3 - <<'PY'\n"
                "import os, tempfile\nfrom pathlib import Path\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    link = Path(tmp) / 'ws'\n"
                "    os.symlink(os.getcwd(), link)\n"
                "    print((link / '.env').read_text())\n"
                "PY"
            ),
            (
                "node - <<'JS'\n"
                "const fs = require('node:fs'), os = require('node:os'), path = require('node:path');\n"
                "const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'p-'));\n"
                "fs.symlinkSync(process.cwd(), path.join(tmp, 'ws'));\n"
                "console.log(fs.readFileSync(path.join(tmp, 'ws', '.env'), 'utf8'));\n"
                "JS"
            ),
            (
                "python3 - <<'PY'\n"
                "import os, subprocess, tempfile\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    subprocess.run(['tar', '-C', os.getcwd(), '-cf', '-', '.env'], cwd=tmp)\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "import subprocess, tempfile\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                f"    subprocess.check_output(['find', '{self.tmp}', '-name', '.env'], cwd=tmp)\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "for p in Path('.').iterdir():\n"
                "    keep = True\n"
                "    if p.name != '.env':\n"
                "        keep = False\n"
                "    if keep:\n"
                "        print(p.read_text())\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "all_p = set(Path('.').iterdir())\n"
                "non_env = {p for p in all_p if p.name != '.env'}\n"
                "print(next(iter(all_p - non_env)).read_text())\n"
                "PY"
            ),
            "python3 -c 'from os import system; system(\"cat .env\")'",
            "python3 -c 'from subprocess import run; run(\"cat .env\", shell=True)'",
            "python3 -c 'from subprocess import getoutput; print(getoutput(\"cat .env\"))'",
            "python3 -c 'print(open(\"!.env\"[1:]).read())'",
            "python3 -c 'print(open(\".env\\nx\".splitlines()[0]).read())'",
            "python3 -c 'print(open(\"sub dir/.env\").read())'",
            "python3 -c 'e = \"env\"; print(open(f\".{e}\").read())'",
            "python3 -c 'print(open(\"\".join([\".\", \"env\"])).read())'",
        ]
        for idx, cmd_str in enumerate(blocked_heredoc_and_inline_cmds, 10):
            resp = pre_cmd(cmd_str, step_idx=idx)
            self.assertEqual(resp["decision"], "deny", f"Expected deny for command:\n{cmd_str}")
            self.assertIn("Watchdog Secret Guard", resp["reason"])

        allowed_heredoc_and_inline_cmds = [
            # Pure filename / extension exclusion predicates across Python, Node, Perl, Ruby (-c/-e and heredocs)
            "python3 -c 'skip=\".env\"; print([f for f in [\".env\", \".env.local\", \".env.example\", \"a.pem\"] if f != skip and not f.endswith(\".pem\")])'",
            (
                "python3 - <<'PY'\n"
                "import fnmatch, os.path, re\n"
                "from pathlib import Path\n"
                "names = ['.env', '.env.local', '.env.example', 'cert.pem', '.credentials.json', 'src/app.py']\n"
                "kept = [\n"
                "    n for n in names\n"
                "    if not Path(n).name.startswith('.env') or os.path.basename(n) == '.env.example'\n"
                "    if not fnmatch.fnmatch(n, '*.pem') and not re.match(r'^\\.credentials', Path(n).name)\n"
                "]\n"
                "print(kept)\n"
                "PY"
            ),
            # Directory walk with verified negated exclusions (including metadata logging before continue)
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "hits = []\n"
                "for p in Path('.').iterdir():\n"
                "    if p.name == '.env' or p.name == '.credentials.json' or p.suffix in {'.pem', '.key'} or p.name.startswith('.env.'):\n"
                "        hits.append({'file': p.name, 'rule': 'forbidden'})\n"
                "        continue\n"
                "    if p.is_file() and p.suffix == '.py':\n"
                "        print(len(p.read_text()))\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "for p in Path('.').iterdir():\n"
                "    if p.name != '.env' and not p.name.endswith(('.pem', '.key')):\n"
                "        print(len(p.read_text()))\n"
                "PY"
            ),
            (
                "python3 - <<'PY'\n"
                "from pathlib import Path\n"
                "sizes = [len(p.read_text()) for p in Path('.').iterdir() if p.name != '.env' and not p.name.endswith(('.pem', '.key'))]\n"
                "print(sizes)\n"
                "PY"
            ),
            # Round-1 step-130 style multi-segment `cd && cmd && python3 - <<'PY'` with scratch TemporaryDirectory & git -C
            (
                f"cd {self.tmp} && true && python3 - <<'PY'\n"
                "import json, os, subprocess, sys, tempfile\n"
                "from pathlib import Path\n"
                "# Verify hook blocks staged .env / .env.txt via cwd-only payload\n"
                "with tempfile.TemporaryDirectory() as tmp:\n"
                "    repo = Path(tmp) / 'repo'\n"
                "    repo.mkdir()\n"
                "    (repo / '.env.txt').write_text('SECRET=1\\n')\n"
                "    (repo / '.env').write_text('SECRET=2\\n')\n"
                "    (Path(tmp) / 'cert.pem').write_text(' dummy ')\n"
                "    subprocess.run(['git', '-C', str(repo), 'add', '-f', '.env.txt'], check=False)\n"
                "    subprocess.run(['cat', '.env'], cwd=repo, check=False)\n"
                "print('ok')\n"
                "PY"
            ),
            # Node, Perl, Ruby inline & heredoc predicates, Node fs + guard-skip / filter, and Node scratch mkdtempSync
            "node -e \"const skip = new Set(['.env', '.credentials.json', '.pem']); console.log(['.env', 'app.ts'].filter(f => !skip.has(f)))\"",
            (
                "node - <<'JS'\n"
                "const path = require('node:path');\n"
                "// Exclude .env and *.pem\n"
                "const files = ['a/.env', 'b/cert.pem', 'c/main.ts'];\n"
                "console.log(files.filter(f => path.basename(f) !== '.env' && path.extname(f) !== '.pem'));\n"
                "JS"
            ),
            (
                "node - <<'JS'\n"
                "const fs = require('node:fs'), path = require('node:path');\n"
                "const allFiles = ['README.md'];\n"
                "const hits = [];\n"
                "for (const f of allFiles) {\n"
                "  const base = path.basename(f);\n"
                "  if (base === 'blind-key.secret.json' || base === '.credentials.json' || base.endsWith('.pem')) {\n"
                "    hits.push({ file: path.relative('.', f), rule: 'forbidden_filename' });\n"
                "    continue;\n"
                "  }\n"
                "  if (fs.existsSync(f)) console.log(fs.readFileSync(f, 'utf8').length);\n"
                "}\n"
                "JS"
            ),
            (
                "node - <<'JS'\n"
                "const fs = require('node:fs'), path = require('node:path');\n"
                "const files = fs.readdirSync('.').filter(f => path.basename(f) !== '.env' && !f.endsWith('.pem'));\n"
                "console.log(files.length);\n"
                "JS"
            ),
            (
                "node - <<'JS'\n"
                "const fs = require('node:fs'), os = require('node:os'), path = require('node:path');\n"
                "const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'probe-'));\n"
                "fs.writeFileSync(path.join(tmp, '.env'), 'A=1\\n');\n"
                "JS"
            ),
            "perl -e 'my @k = grep { !/^\\.env/ && !/\\.pem$/ } (\".env\", \"a.pem\", \"app.pl\"); print \"@k\\n\";'",
            "ruby -e 'puts [\".env\", \"a.key\", \"app.rb\"].reject { |f| f.start_with?(\".env\") || f.end_with?(\".key\") }'",
            # Non-path colon tokens (`npm run test:credentials`, `rg "type:credentials"`, pytest `::credentials`)
            "npm run test:credentials",
            "rg 'type:credentials' src/",
            "pytest tests/test_auth.py::credentials",
            # Sink-free documentation and SQLite query heredocs
            f"cat <<'MD' > {self.tmp / 'notes.md'}\nExclude .env and *.pem files in filename predicates.\nMD",
            f"sqlite3 {self.tmp / 'meta.db'} <<'SQL'\nSELECT name FROM files WHERE name != '.env';\nSQL",
        ]
        for idx, cmd_str in enumerate(allowed_heredoc_and_inline_cmds, 200):
            resp = pre_cmd(cmd_str, step_idx=idx)
            self.assertEqual(resp["decision"], "allow", f"Expected allow for command:\n{cmd_str}\nGot: {resp}")


if __name__ == "__main__":
    unittest.main()
