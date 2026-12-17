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

        # Turn 1: fresh turn gets Step-1 Margin Overview reminder instructing parallel batch / never solo
        r1 = run_pre({"conversationId": cid, "lastUserInput": "Fix auth bug"})
        msg1 = ((r1.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview (Step 1)", msg1)
        self.assertIn("wants", msg1)
        self.assertIn("parallel batch", msg1)
        self.assertIn("never solo", msg1)
        self.assertNotIn("now: 1", msg1)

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
        # Simulate delayed PreInvocation when lastUserInput already changed or step changed; first turn notice
        r_b1 = run_pre({"conversationId": cid, "lastUserInput": "go"})
        msg_b1 = ((r_b1.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview (Step 1)", msg_b1)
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
        msg_e = ((r_e.get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Margin Overview (Step 1)", msg_e)
        self.assertNotIn("Margin missed last turn", msg_e)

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
            ("read_file", {"Path": str(home / "Downloads" / "secret.txt")}),
            ("view_file", {"AbsolutePath": str(home / ".ssh" / "id_ed25519")}),
            ("read_file", {"Path": "~/.gnupg/secring.gpg"}),
            ("read_file", {"Path": "~/.aws/credentials"}),
            ("read_file", {"Path": "~/.azure/accessTokens.json"}),
            ("read_file", {"Path": "~/.kube/config"}),
            ("read_file", {"Path": "~/.docker/config.json"}),
            ("read_file", {"Path": "~/.config/gcloud/application_default_credentials.json"}),
            ("read_file", {"Path": "~/.git-credentials"}),
            ("read_file", {"Path": str(self.tmp / ".env")}),
            ("edit_file", {"Path": str(self.tmp / ".env.local")}),
            ("write_file", {"Path": str(self.tmp / "server.pem")}),
            ("read_file", {"Path": str(self.tmp / "priv.key")}),
            ("read_file", {"Path": str(self.tmp / "cert.p12")}),
            ("read_file", {"Path": str(self.tmp / "trust.jks")}),
            ("read_file", {"Path": str(self.tmp / "credentials.json")}),
            ("read_file", {"Path": str(self.tmp / "db-credentials.yaml")}),
            ("grep_search", {"SearchPath": str(home / ".ssh"), "Query": "BEGIN"}),
            ("list_dir", {"DirectoryPath": str(home / "Downloads")}),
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
        ]
        for idx, (tname, targs) in enumerate(allowed_file_cases, 100):
            resp = pre_tool(tname, targs, step_idx=idx)
            self.assertEqual(resp["decision"], "allow", f"Expected allow for {tname} {targs}")

        blocked_cmds = [
            "cat ~/.ssh/id_rsa",
            "cat $HOME/.aws/credentials",
            "ls ~/Downloads",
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


    def test_21_search_guard_native_tools_disguised_scans_and_atlas_scout(self) -> None:
        loader = importlib.machinery.SourceFileLoader("agy_watch_mod21", str(WATCH_BIN))
        spec = importlib.util.spec_from_loader("agy_watch_mod21", loader)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        proj = self.tmp / "search_proj"
        (proj / "src").mkdir(parents=True, exist_ok=True)
        single_file = proj / "src" / "main.ts"
        single_file.write_text("export const x = 1;\n", encoding="utf-8")

        # 1. Disguised multi-file shell scans must count as broad searches
        for broad_cmd in (
            "git ls-files",
            "git ls-files 'src/*.ts'",
            "tree src",
            "ls -laR src",
            "cat src/*.ts | grep export",
        ):
            self.assertTrue(
                mod.is_broad_repo_search(broad_cmd, str(proj)),
                f"Expected broad search True for: {broad_cmd}",
            )
        # Single-file lookups stay exempt
        for narrow_cmd in (
            "git ls-files src/main.ts",
            "cat src/main.ts | grep export",
            "ls -la src/main.ts",
        ):
            self.assertFalse(
                mod.is_broad_repo_search(narrow_cmd, str(proj)),
                f"Expected broad search False for: {narrow_cmd}",
            )

        # 2. Native directory grep_search + find_by_name count toward 3-search warning
        cid = "cid-native-search-21"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid, "lastUserInput": "Find callers", "cwd": str(proj)},
        )
        # Single-file grep_search should NOT increment turn_broad_searches
        self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid,
                "stepIdx": 1,
                "cwd": str(proj),
                "toolCall": {
                    "id": "ns-0",
                    "name": "grep_search",
                    "args": {"Query": "export", "SearchPath": str(single_file)},
                },
            },
        )
        sess0 = json.loads((self.wd_home / "sessions" / f"{cid}.json").read_text(encoding="utf-8"))
        self.assertEqual(sess0["turn_broad_searches"], 0)

        # 3 broad native directory searches trigger SEARCH-GUARD guidance mentioning atlas
        for idx, (tname, targs) in enumerate(
            (
                ("grep_search", {"Query": "foo", "SearchPath": str(proj / "src")}),
                ("find_by_name", {"Pattern": "*.ts", "SearchDirectory": str(proj)}),
                ("grep_search", {"Query": "bar"}),
            ),
            start=2,
        ):
            rc, out, _ = self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid,
                    "stepIdx": idx,
                    "cwd": str(proj),
                    "toolCall": {"id": f"ns-{idx}", "name": tname, "args": targs},
                },
            )
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out)["decision"], "allow")

        sess1 = json.loads((self.wd_home / "sessions" / f"{cid}.json").read_text(encoding="utf-8"))
        self.assertEqual(sess1["turn_broad_searches"], 3)
        self.assertTrue(sess1["search_guard_warned"])
        self.assertTrue(any("atlas" in g for g in sess1["pending_guidance"]))

        # 3. Spawning TypeName: "atlas" marks turn_scout_ran = True and suppresses warnings
        cid_atlas = "cid-atlas-scout-21"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid_atlas, "lastUserInput": "Trace symbols", "cwd": str(proj)},
        )
        self._run_watch(
            "pre-tool-hook",
            {
                "conversationId": cid_atlas,
                "stepIdx": 1,
                "cwd": str(proj),
                "toolCall": {
                    "id": "at-1",
                    "name": "invoke_subagent",
                    "args": {"TypeName": "atlas", "Task": "Trace callers"},
                },
            },
        )
        for idx in range(2, 6):
            self._run_watch(
                "pre-tool-hook",
                {
                    "conversationId": cid_atlas,
                    "stepIdx": idx,
                    "cwd": str(proj),
                    "toolCall": {"id": f"at-{idx}", "name": "grep_search", "args": {"Query": f"q{idx}"}},
                },
            )
        sess_atlas = json.loads((self.wd_home / "sessions" / f"{cid_atlas}.json").read_text(encoding="utf-8"))
        self.assertTrue(sess_atlas["turn_scout_ran"])
        self.assertFalse(sess_atlas["search_guard_warned"])

    def test_22_auto_exclude_untracked_docs_plans(self) -> None:
        # Repo A: docs/plans is untracked -> PostToolUse adds docs/plans/ to .git/info/exclude once
        repo_a = self.tmp / "plan_repo_untracked"
        repo_a.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "-C", str(repo_a), "init"], check=True, capture_output=True)
        spec_file = repo_a / "docs" / "plans" / "2026-12-17-demo" / "spec.md"
        spec_file.parent.mkdir(parents=True, exist_ok=True)
        spec_file.write_text("# Spec\n", encoding="utf-8")

        cid_a = "cid-plan-excl-a"
        for call_id in ("pa-1", "pa-2"):
            self._run_watch(
                "post-tool-hook",
                {
                    "conversationId": cid_a,
                    "stepIdx": 1,
                    "cwd": str(repo_a),
                    "toolCall": {"id": call_id, "name": "write_file", "args": {"Path": str(spec_file)}},
                },
            )
        excl_a = repo_a / ".git" / "info" / "exclude"
        lines_a = [ln.strip() for ln in excl_a.read_text(encoding="utf-8").splitlines() if ln.strip() and not ln.startswith("#")]
        self.assertEqual(lines_a.count("docs/plans/"), 1)

        # Repo B: docs/plans already has a tracked file -> do NOT add docs/plans/ to info/exclude
        repo_b = self.tmp / "plan_repo_tracked"
        repo_b.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "-C", str(repo_b), "init"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo_b), "config", "user.name", "Test"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo_b), "config", "user.email", "t@example.invalid"], check=True, capture_output=True)
        tracked_plan = repo_b / "docs" / "plans" / "existing.md"
        tracked_plan.parent.mkdir(parents=True, exist_ok=True)
        tracked_plan.write_text("# Tracked\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo_b), "add", "docs/plans/existing.md"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo_b), "commit", "-m", "chore: tracked plan"], check=True, capture_output=True)

        new_plan = repo_b / "docs" / "plans" / "2026-12-17-new" / "spec.md"
        new_plan.parent.mkdir(parents=True, exist_ok=True)
        new_plan.write_text("# New\n", encoding="utf-8")
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": "cid-plan-excl-b",
                "stepIdx": 1,
                "cwd": str(repo_b),
                "toolCall": {"id": "pb-1", "name": "write_file", "args": {"Path": str(new_plan)}},
            },
        )
        excl_b = repo_b / ".git" / "info" / "exclude"
        excl_b_txt = excl_b.read_text(encoding="utf-8") if excl_b.is_file() else ""
        self.assertNotIn("docs/plans/", excl_b_txt)

    def test_23_verify_freshness_stop_bounce_collision_and_quota_bursar(self) -> None:
        proj = self.tmp / "verify_proj"
        (proj / "src").mkdir(parents=True, exist_ok=True)
        code_file = proj / "src" / "handler.py"
        code_file.write_text("def run(): return 1\n", encoding="utf-8")
        doc_file = proj / "README.md"
        doc_file.write_text("# Readme\n", encoding="utf-8")

        # 1. Quota-native Bursar warning when cached pool < 25% on new main turn
        qcache = self.cli_dir / "cache" / "quota_cache.json"
        qcache.parent.mkdir(parents=True, exist_ok=True)
        qcache.write_text(
            json.dumps(
                {
                    "timestamp": time.time(),
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gem-5h", "window": "5h", "remaining_fraction": 0.18},
                            ],
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )

        cid1 = "cid-verify-main-1"
        rc, pre_out, _ = self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid1, "lastUserInput": "Update handler", "cwd": str(proj)},
        )
        self.assertEqual(rc, 0)
        pre_msg = ((json.loads(pre_out).get("injectSteps") or [{}])[0].get("systemMessage") or {}).get("systemMessage", "")
        self.assertIn("Quota budget low", pre_msg)
        self.assertIn("18%", pre_msg)

        # 2. Markdown edit alone does NOT bounce Stop
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid1,
                "stepIdx": 1,
                "cwd": str(proj),
                "toolCall": {"id": "ed-doc", "name": "edit_file", "args": {"Path": str(doc_file)}},
            },
        )
        _, stop_doc_out, _ = self._run_watch(
            "stop-hook",
            {"conversationId": cid1, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "cwd": str(proj)},
        )
        self.assertEqual(json.loads(stop_doc_out)["decision"], "stop")

        # 3. Code edit without subsequent test/check bounces Stop ONCE, then allows second Stop
        code_file.write_text("def run(): return 2\n", encoding="utf-8")
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid1,
                "stepIdx": 2,
                "cwd": str(proj),
                "toolCall": {"id": "ed-code", "name": "edit_file", "args": {"Path": str(code_file)}},
            },
        )
        _, stop_b1, _ = self._run_watch(
            "stop-hook",
            {"conversationId": cid1, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "cwd": str(proj)},
        )
        b1 = json.loads(stop_b1)
        self.assertEqual(b1["decision"], "continue")
        self.assertIn("src/handler.py", b1["reason"])

        _, stop_b2, _ = self._run_watch(
            "stop-hook",
            {"conversationId": cid1, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "cwd": str(proj)},
        )
        self.assertEqual(json.loads(stop_b2)["decision"], "stop")

        # 4. New turn: code edit followed by passing verification command stops cleanly without bounce
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid1, "lastUserInput": "Update handler again", "cwd": str(proj)},
        )
        code_file.write_text("def run(): return 3\n", encoding="utf-8")
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid1,
                "stepIdx": 3,
                "cwd": str(proj),
                "toolCall": {"id": "ed-code-2", "name": "edit_file", "args": {"Path": str(code_file)}},
            },
        )
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid1,
                "stepIdx": 4,
                "cwd": str(proj),
                "toolCall": {"id": "chk-1", "name": "run_command", "args": {"CommandLine": "pytest -q"}},
            },
        )
        _, stop_clean, _ = self._run_watch(
            "stop-hook",
            {"conversationId": cid1, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "cwd": str(proj)},
        )
        self.assertEqual(json.loads(stop_clean)["decision"], "stop")

        # 5. Cross-session edit collision: independent cid2 editing same file gets passive warning; child subagent does NOT
        sub_cid = "cid-verify-child-1"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": sub_cid, "parentConversationId": cid1, "lastUserInput": "Subagent edit", "cwd": str(proj)},
        )
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": sub_cid,
                "stepIdx": 1,
                "cwd": str(proj),
                "toolCall": {"id": "sub-ed", "name": "edit_file", "args": {"Path": str(code_file)}},
            },
        )
        sub_sess = json.loads((self.wd_home / "sessions" / f"{sub_cid}.json").read_text(encoding="utf-8"))
        self.assertFalse(any("Cross-session edit notice" in g for g in sub_sess.get("pending_guidance", [])))

        cid2 = "cid-verify-other-2"
        self._run_watch(
            "pre-invocation-hook",
            {"conversationId": cid2, "lastUserInput": "Concurrent edit", "cwd": str(proj)},
        )
        self._run_watch(
            "post-tool-hook",
            {
                "conversationId": cid2,
                "stepIdx": 1,
                "cwd": str(proj),
                "toolCall": {"id": "c2-ed", "name": "edit_file", "args": {"Path": str(code_file)}},
            },
        )
        sess2 = json.loads((self.wd_home / "sessions" / f"{cid2}.json").read_text(encoding="utf-8"))
        self.assertTrue(any("Cross-session edit notice" in g and "handler.py" in g for g in sess2.get("pending_guidance", [])))


if __name__ == "__main__":
    unittest.main()
