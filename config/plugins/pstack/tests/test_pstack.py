#!/usr/bin/env python3
"""Unit and PreInvocation hook integration tests for `agy-pstack` and `pstack` scripts."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import re
import sqlite3
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[4]
PSTACK_BIN = REPO_ROOT / "bin" / "agy-pstack"
PSTACK_HOOK = REPO_ROOT / "config" / "plugins" / "pstack" / "scripts" / "pstack-hook.py"
LOG_DECISION_SH = REPO_ROOT / "config" / "agy-skills" / "pstack" / "scripts" / "log-decision.sh"
FIND_POLLUTER_SH = REPO_ROOT / "config" / "agy-skills" / "pstack" / "scripts" / "find-polluter.sh"

loader = importlib.machinery.SourceFileLoader("agy_pstack_mod", str(PSTACK_BIN))
spec = importlib.util.spec_from_loader("agy_pstack_mod", loader)
assert spec is not None
pstack = importlib.util.module_from_spec(spec)
loader.exec_module(pstack)


class PstackPluginTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_obj = tempfile.TemporaryDirectory(prefix="agy_pstack_test_")
        self.tmp = Path(self.tmp_obj.name)
        self.pstack_home = self.tmp / "pstack_cfg"
        self.skills_dir = self.tmp / "skills"
        self.skills_dir.mkdir()
        self.art_dir = self.tmp / "artifacts"
        self.art_dir.mkdir()

        # Populate representative builtin + custom review & domain lenses
        ts_dir = self.skills_dir / "typescript-best-practices"
        ts_dir.mkdir()
        (ts_dir / "SKILL.md").write_text(
            "---\nname: typescript-best-practices\ndescription: \"[lens:domain] Strict TS\"\nlens: domain\ndisable-slash-command: true\n---\n# TS\n",
            encoding="utf-8",
        )
        conc_dir = self.skills_dir / "lens-concurrency"
        conc_dir.mkdir()
        (conc_dir / "SKILL.md").write_text(
            "---\nname: lens-concurrency\ndescription: \"Hunt lock-order races and TOCTOU bugs.\"\ndisable-slash-command: true\n---\n# Concurrency\n",
            encoding="utf-8",
        )
        rust_dir = self.skills_dir / "rust-lens"
        rust_dir.mkdir()
        (rust_dir / "SKILL.md").write_text(
            "---\nname: rust-lens\ndescription: \"Idiomatic Rust ownership and tokio patterns.\"\ndisable-slash-command: true\n---\n# Rust\n",
            encoding="utf-8",
        )
        dual_dir = self.skills_dir / "sqlite-safety"
        dual_dir.mkdir()
        (dual_dir / "SKILL.md").write_text(
            "---\nname: sqlite-safety\ndescription: \"WAL transactions\"\nlens: both\n---\n# SQLite\n",
            encoding="utf-8",
        )

        self.env = os.environ.copy()
        self.env.pop("AGY_HOOK_INTERNAL", None)
        self.env["AGY_PSTACK_HOME"] = str(self.pstack_home)
        self.env["AGY_PSTACK_SKILLS_DIR"] = str(self.skills_dir)

    def tearDown(self) -> None:
        self.tmp_obj.cleanup()

    def _run_hook(self, payload: dict[str, Any] | str, extra_env: dict[str, str] | None = None) -> dict[str, Any]:
        env = dict(self.env)
        if extra_env:
            env.update(extra_env)
        raw = payload if isinstance(payload, str) else json.dumps(payload)
        proc = subprocess.run(
            ["python3", str(PSTACK_HOOK)],
            input=raw,
            capture_output=True,
            text=True,
            env=env,
            timeout=5,
            check=True,
        )
        return json.loads(proc.stdout or "{}")

    def test_default_off_opt_in_routes_substantive_tasks_and_discovers_both_lens_types(self) -> None:
        self.assertFalse(pstack.default_config()["enabled"])
        # Plain prompt is skipped when global default is OFF
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-1",
                    "invocationNum": 0,
                    "initialNumSteps": 1,
                    "artifactDirectoryPath": str(self.art_dir),
                    "cwd": str(self.tmp),
                    "lastUserInput": "<USER_REQUEST>Fix the race condition in the session sync worker</USER_REQUEST>",
                }
            ),
            {},
        )
        # Opt in globally via `/pstack on`
        on_out = self._run_hook(
            {
                "conversationId": "cid-1",
                "invocationNum": 0,
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/pstack on</USER_REQUEST>",
            }
        )
        self.assertEqual(on_out.get("terminationBehavior"), "terminate")
        self.assertIn("**ON**", on_out["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])

        out = self._run_hook(
            {
                "conversationId": "cid-1",
                "invocationNum": 0,
                "initialNumSteps": 1,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>Fix the race condition in the session sync worker</USER_REQUEST>",
            }
        )
        steps = out.get("injectSteps") or []
        self.assertEqual(len(steps), 1)
        sys_msg = steps[0]["systemMessage"]["systemMessage"]
        self.assertIn('mode="passive"', sys_msg)
        self.assertIn("bug-fix", sys_msg)
        self.assertIn("**Workflow: bug-fix** — ", sys_msg)
        self.assertIn("lens-concurrency", sys_msg)
        self.assertIn("rust-lens", sys_msg)
        self.assertIn("sqlite-safety", sys_msg)
        self.assertNotIn("terminationBehavior", out)

        # Idempotent on duplicate invocation at same (cid, initialNumSteps, prompt)
        dup = self._run_hook(
            {
                "conversationId": "cid-1",
                "invocationNum": 0,
                "initialNumSteps": 1,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>Fix the race condition in the session sync worker</USER_REQUEST>",
            }
        )
        self.assertEqual(dup, {})

    def test_poteto_mode_toggle_one_shot_once_per_task_dedupe_and_pstack_json(self) -> None:
        pstack_json = self.art_dir / ".system_generated" / "margin" / "pstack.json"
        hook_state = self.art_dir / "scratch" / ".pstack_hook_state.json"

        # 1. One-shot `/poteto-mode <task>` works while global default is OFF
        one = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "initialNumSteps": 1,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/poteto-mode fix the broken socket parser</USER_REQUEST>",
            }
        )
        one_msg = one["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn('mode="one-shot"', one_msg)
        self.assertIn(f"**Workflow: bug-fix** — {pstack.PLAYBOOK_SUMMARIES['bug-fix']}", one_msg)
        pj = json.loads(pstack_json.read_text(encoding="utf-8"))
        self.assertEqual(pj["mode"], "one-shot")
        self.assertEqual(pj["playbook"], "bug-fix")
        self.assertEqual(pj["summary"], pstack.PLAYBOOK_SUMMARIES["bug-fix"])

        # 2. Bare `/poteto-mode` toggles session ON (0-token) and clears stale one-shot pstack.json
        tog_on = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/poteto-mode</USER_REQUEST>",
            }
        )
        self.assertEqual(tog_on.get("terminationBehavior"), "terminate")
        self.assertIn("**ON**", tog_on["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])
        self.assertFalse(pstack_json.exists())
        self.assertFalse(hook_state.exists())

        # 3. Conversational text without keywords/mutation verbs & long pure `?` do NOT blindly trigger `feature`
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-pm",
                    "invocationNum": 0,
                    "initialNumSteps": 2,
                    "artifactDirectoryPath": str(self.art_dir),
                    "cwd": str(self.tmp),
                    "lastUserInput": "<USER_REQUEST>That approach sounds reasonable overall for the next milestone.</USER_REQUEST>",
                }
            ),
            {},
        )
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-pm",
                    "invocationNum": 0,
                    "initialNumSteps": 3,
                    "artifactDirectoryPath": str(self.art_dir),
                    "cwd": str(self.tmp),
                    "lastUserInput": "<USER_REQUEST>Could you let me know whether the staging cluster or the production cluster handles the nightly backup jobs over on the western region side?</USER_REQUEST>",
                }
            ),
            {},
        )

        # 4. Turn 1 task in sticky session routes once with mode="session" and writes pstack.json
        t1 = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "initialNumSteps": 4,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>Refactor the config loader module</USER_REQUEST>",
            }
        )
        t1_msg = t1["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn('mode="session"', t1_msg)
        self.assertIn("**Workflow: refactoring** — ", t1_msg)
        self.assertEqual(json.loads(pstack_json.read_text(encoding="utf-8"))["mode"], "session")
        self.assertEqual(json.loads(pstack_json.read_text(encoding="utf-8"))["playbook"], "refactoring")

        # 5. Turn 2 follow-up task prompt does NOT re-inject inside the same task
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-pm",
                    "invocationNum": 0,
                    "initialNumSteps": 6,
                    "artifactDirectoryPath": str(self.art_dir),
                    "cwd": str(self.tmp),
                    "lastUserInput": "<USER_REQUEST>Fix the remaining edge case in that parser</USER_REQUEST>",
                }
            ),
            {},
        )

        # 6. Turn 3 "new task ..." resets dedupe and updates pstack.json
        t3 = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "initialNumSteps": 8,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>new task audit the auth boundaries</USER_REQUEST>",
            }
        )
        t3_msg = t3["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn('reset="new-task"', t3_msg)
        self.assertIn("**Workflow: audit-and-fix** — ", t3_msg)
        self.assertEqual(json.loads(pstack_json.read_text(encoding="utf-8"))["playbook"], "audit-and-fix")

        # 7. `/poteto-mode off` disables session and clears pstack.json + hook state
        off = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/poteto-mode off</USER_REQUEST>",
            }
        )
        self.assertEqual(off.get("terminationBehavior"), "terminate")
        self.assertIn("**OFF**", off["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])
        self.assertFalse(pstack_json.exists())
        self.assertFalse(hook_state.exists())

        # 8. Bare `/poteto-mode` toggles ON then OFF again
        self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/poteto-mode</USER_REQUEST>",
            }
        )
        tog_off = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "artifactDirectoryPath": str(self.art_dir),
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/poteto-mode</USER_REQUEST>",
            }
        )
        self.assertIn("**OFF**", tog_off["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])

        # 9. `/poteto-mode clear` removes only `enabled` and preserves pinned session lenses
        self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/pstack lens add lens-concurrency</USER_REQUEST>",
            }
        )
        self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/poteto-mode on</USER_REQUEST>",
            }
        )
        self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/poteto-mode clear</USER_REQUEST>",
            }
        )
        saved_after_clear = json.loads((self.pstack_home / "config.json").read_text(encoding="utf-8"))
        self.assertNotIn("enabled", saved_after_clear["sessions"]["cid-pm"])
        self.assertEqual(saved_after_clear["sessions"]["cid-pm"]["lenses"], ["lens-concurrency"])

        # 10. Partial config missing `enabled` defaults OFF, and corrupt config is never overwritten
        self.assertFalse(pstack.effective_enabled({"sessions": {}})[0])
        (self.pstack_home / "config.json").write_text("{corrupt", encoding="utf-8")
        err_out = self._run_hook(
            {
                "conversationId": "cid-pm",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/poteto-mode on</USER_REQUEST>",
            }
        )
        self.assertIn("Error updating", err_out["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])
        self.assertEqual((self.pstack_home / "config.json").read_text(encoding="utf-8"), "{corrupt")

        # 11. Non-numeric updated_at does not crash pruning past MAX_SESSION_ENTRIES
        big_sessions = {f"cid-{i}": {"enabled": False, "updated_at": "bad"} for i in range(pstack.MAX_SESSION_ENTRIES + 5)}
        orig_pstack_home = os.environ.get("AGY_PSTACK_HOME")
        os.environ["AGY_PSTACK_HOME"] = str(self.pstack_home)
        try:
            pstack.save_config({"enabled": False, "pinned_lenses": [], "sessions": big_sessions})
        finally:
            if orig_pstack_home is None:
                os.environ.pop("AGY_PSTACK_HOME", None)
            else:
                os.environ["AGY_PSTACK_HOME"] = orig_pstack_home
        pruned = json.loads((self.pstack_home / "config.json").read_text(encoding="utf-8"))
        self.assertEqual(len(pruned["sessions"]), pstack.MAX_SESSION_ENTRIES)

    def test_fast_path_bypasses_casual_qa_continuations_mid_turn_slash_and_subagents(self) -> None:
        # 1. Mid-turn tool follow-up (invocationNum > 0)
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-2",
                    "invocationNum": 2,
                    "lastUserInput": "<USER_REQUEST>Implement feature X</USER_REQUEST>",
                }
            ),
            {},
        )
        # 2. Short continuations
        for ack in ("continue", "do it", "go", "A", "looks good!"):
            self.assertEqual(
                self._run_hook(
                    {
                        "conversationId": "cid-2",
                        "invocationNum": 0,
                        "lastUserInput": f"<USER_REQUEST>{ack}</USER_REQUEST>",
                    }
                ),
                {},
            )
        # 3. Casual factual question (no mutation verb, not how/why architecture trace)
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-2",
                    "invocationNum": 0,
                    "lastUserInput": "<USER_REQUEST>What port does the local dashboard listen on?</USER_REQUEST>",
                }
            ),
            {},
        )
        # 4. Non-pstack slash commands
        for cmd in ("/stats today", "/ship --local", "/swarm build api", "/interrogate"):
            self.assertEqual(
                self._run_hook(
                    {
                        "conversationId": "cid-2",
                        "invocationNum": 0,
                        "lastUserInput": f"<USER_REQUEST>{cmd}</USER_REQUEST>",
                    }
                ),
                {},
            )
        # 5. Subagent message envelope (no <USER_REQUEST>, has [Message] timestamp=... sender=...)
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "sub-cid-1",
                    "invocationNum": 0,
                    "lastUserInput": "[Message] timestamp=2026-12-26T22:15:56Z sender=parent-1 content=Fix bug in parser",
                }
            ),
            {},
        )
        # 6. SQLite nested subagent detection via conversation_summaries.db
        prod_dir = self.tmp / "antigravity-cli"
        tpath = prod_dir / "brain" / "sub-db-cid" / ".system_generated" / "logs" / "transcript.jsonl"
        tpath.parent.mkdir(parents=True)
        tpath.write_text("", encoding="utf-8")
        db_path = prod_dir / "conversation_summaries.db"
        with sqlite3.connect(db_path) as conn:
            conn.execute(
                "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, parent_conversation_id TEXT, nesting_depth INTEGER)"
            )
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('sub-db-cid', 'parent-cid', 1)"
            )
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "sub-db-cid",
                    "invocationNum": 0,
                    "transcriptPath": str(tpath),
                    "lastUserInput": "<USER_REQUEST>Implement slice B</USER_REQUEST>",
                }
            ),
            {},
        )
        # 7. AGY_HOOK_INTERNAL=1 and malformed JSON fail-open
        self.assertEqual(
            self._run_hook(
                {"conversationId": "cid-2", "invocationNum": 0, "lastUserInput": "/pstack status"},
                extra_env={"AGY_HOOK_INTERNAL": "1"},
            ),
            {},
        )
        self.assertEqual(self._run_hook("{malformed json"), {})

    def test_zero_llm_controls_global_session_lens_and_one_shot_override(self) -> None:
        # 1. /pstack off disables passive routing globally with 0-token termination
        off_out = self._run_hook(
            {
                "conversationId": "cid-ctrl",
                "invocationNum": 0,
                "cwd": str(self.tmp),
                "lastUserInput": "<USER_REQUEST>/pstack off</USER_REQUEST>",
            }
        )
        self.assertEqual(off_out.get("terminationBehavior"), "terminate")
        md_off = off_out["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
        self.assertIn("**OFF**", md_off)

        # Normal prompt now skips passive routing
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-ctrl",
                    "invocationNum": 0,
                    "lastUserInput": "<USER_REQUEST>Refactor the auth middleware</USER_REQUEST>",
                }
            ),
            {},
        )

        # One-shot `/pstack <task>` STILL routes even while global passive mode is OFF
        oneshot = self._run_hook(
            {
                "conversationId": "cid-ctrl",
                "invocationNum": 0,
                "initialNumSteps": 4,
                "artifactDirectoryPath": str(self.art_dir),
                "lastUserInput": "<USER_REQUEST>/pstack new task refactor the auth middleware</USER_REQUEST>",
            }
        )
        one_msg = oneshot["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn('mode="one-shot"', one_msg)
        self.assertIn('reset="new-task"', one_msg)
        self.assertIn("refactoring", one_msg)

        # Per-session `/pstack session on` overrides global OFF for cid-ctrl only
        sess_on = self._run_hook(
            {
                "conversationId": "cid-ctrl",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/pstack session on</USER_REQUEST>",
            }
        )
        self.assertEqual(sess_on.get("terminationBehavior"), "terminate")
        self.assertIn("session override", sess_on["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"])

        # Pin a lens for the session and verify it appears in injected hint
        pin_out = self._run_hook(
            {
                "conversationId": "cid-ctrl",
                "invocationNum": 0,
                "lastUserInput": "<USER_REQUEST>/pstack lens add lens-concurrency</USER_REQUEST>",
            }
        )
        self.assertEqual(pin_out.get("terminationBehavior"), "terminate")

        routed = self._run_hook(
            {
                "conversationId": "cid-ctrl",
                "invocationNum": 0,
                "initialNumSteps": 8,
                "artifactDirectoryPath": str(self.art_dir),
                "lastUserInput": "<USER_REQUEST>Implement lock-free ring buffer</USER_REQUEST>",
            }
        )
        r_msg = routed["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("Pinned lenses (load `SKILL.md` now): `lens-concurrency`.", r_msg)

        # Other session cid-other still sees global OFF
        self.assertEqual(
            self._run_hook(
                {
                    "conversationId": "cid-other",
                    "invocationNum": 0,
                    "lastUserInput": "<USER_REQUEST>Implement lock-free ring buffer</USER_REQUEST>",
                }
            ),
            {},
        )

    def test_hook_latency_stays_well_under_budget(self) -> None:
        payload = json.dumps(
            {
                "conversationId": "cid-perf",
                "invocationNum": 1,
                "lastUserInput": "<USER_REQUEST>Build feature</USER_REQUEST>",
            }
        )
        samples: list[float] = []
        for _ in range(5):
            t0 = time.perf_counter()
            res = pstack.run_pre_invocation_hook(payload)
            samples.append((time.perf_counter() - t0) * 1000.0)
            self.assertEqual(res, {})
        self.assertLess(sorted(samples)[2], 5.0)

    def test_log_decision_and_find_polluter_scripts(self) -> None:
        tsv = self.tmp / ".audit" / "decisions.tsv"
        subprocess.run(
            [
                str(LOG_DECISION_SH),
                str(tsv),
                "frame",
                "=cmd\tinjection\ntest",
                "prevent formula & tab corruption",
                "commit abc1234",
                "tests green",
            ],
            check=True,
            timeout=5,
        )
        lines = tsv.read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 2)
        self.assertEqual(lines[0], "ts\tphase\tdecision\twhy\tevidence\tresult")
        cols = lines[1].split("\t")
        self.assertEqual(len(cols), 6)
        self.assertTrue(cols[2].startswith("'=cmd injection test"))

        # Test find-polluter.sh bisecting an offending test file
        proj = self.tmp / "polluter_proj"
        (proj / "tests").mkdir(parents=True)
        (proj / "tests" / "a.test.sh").write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
        (proj / "tests" / "b.test.sh").write_text(
            "#!/usr/bin/env bash\ntouch .leaked-state\nexit 0\n", encoding="utf-8"
        )
        proc = subprocess.run(
            [str(FIND_POLLUTER_SH), ".leaked-state", "tests/*.test.sh", "bash"],
            cwd=str(proj),
            capture_output=True,
            text=True,
            timeout=5,
            check=True,
        )
        self.assertIn("POLLUTER FOUND", proc.stdout)
        self.assertIn("b.test.sh", proc.stdout)

    def test_resolve_pstack_skill_dir_prefers_agy_cli_then_config_then_agents(self) -> None:
        fake_home = self.tmp / "fake_home"
        cli_pstack = fake_home / ".gemini" / "antigravity-cli" / "skills" / "pstack"
        cfg_pstack = fake_home / ".gemini" / "config" / "skills" / "pstack"
        agents_pstack = fake_home / ".agents" / "skills" / "pstack"
        for d in (agents_pstack, cfg_pstack, cli_pstack):
            d.mkdir(parents=True)
            (d / "SKILL.md").write_text("---\nname: pstack\ndescription: test\n---\n", encoding="utf-8")

        orig_home = os.environ.get("HOME")
        orig_override = os.environ.pop("AGY_PSTACK_SKILLS_DIR", None)
        os.environ["HOME"] = str(fake_home)
        try:
            self.assertEqual(pstack.resolve_pstack_skill_dir(), cli_pstack)
            (cli_pstack / "SKILL.md").unlink()
            cli_pstack.rmdir()
            self.assertEqual(pstack.resolve_pstack_skill_dir(), cfg_pstack)
            (cfg_pstack / "SKILL.md").unlink()
            cfg_pstack.rmdir()
            self.assertEqual(pstack.resolve_pstack_skill_dir(), agents_pstack)
        finally:
            if orig_home is None:
                os.environ.pop("HOME", None)
            else:
                os.environ["HOME"] = orig_home
            if orig_override is not None:
                os.environ["AGY_PSTACK_SKILLS_DIR"] = orig_override

    def test_match_playbook_hint_enforces_word_boundaries_and_proto_shorthand(self) -> None:
        # Regression for dux-shell step 25: "proto" must match prototype and "perfect" must not match perf-issue
        dux_prompt = (
            "Should be fixed when we real build. Now we just proto. "
            "Inside the pockets stage 2, this can also be interactively edited like CC, which wil be perfect."
        )
        self.assertEqual(pstack.match_playbook_hint(dux_prompt), "prototype")

        # Substring false-positive guards ("perf" in perfect/perform, "proto" in protocol/protobuf, "fix" in fixtures/prefix)
        self.assertEqual(
            pstack.match_playbook_hint("Add a button to perform the action; the layout looks perfect"),
            "feature",
        )
        self.assertEqual(
            pstack.match_playbook_hint("Add test fixtures and prefix helpers for the socket protocol and protobuf parser"),
            "feature",
        )

        # Positive matches still route to the intended playbooks
        self.assertEqual(pstack.match_playbook_hint("Investigate the CPU perf regression on startup"), "perf-issue")
        self.assertEqual(pstack.match_playbook_hint("Build a quick mockup / ui demo for the media card"), "prototype")

    def test_shipped_review_lenses_discover_cleanly_and_keep_router_compact(self) -> None:
        expected_review = {
            "lens-architecture-contracts",
            "lens-auth-security",
            "lens-concurrency-consistency",
            "lens-data-storage",
            "lens-resilience-ops",
            "lens-ui-a11y-i18n",
        }
        expected_domain = {
            "taste-skill",
            "typescript-best-practices",
            "writing-standards",
        }
        elixir_patterns = (
            r"\belixir\b",
            r"\bphoenix\b",
            r"\bbeam\b",
            r"\berlang\b",
            r"\botp\b",
            r"\bmix\b",
            r"\becto\b",
            r"\boban\b",
            r"\bliveview\b",
            r"\bheex\b",
            r"\bgenserver\b",
            r"\bdialyzer\b",
            r"\bexunit\b",
            r"\babsinthe\b",
            r"elixir\.md",
            r"\.exs\b",
        )
        hint_keys = {name for name, _ in pstack.PLAYBOOK_HINTS}
        self.assertEqual(set(pstack.PLAYBOOK_SUMMARIES.keys()), hint_keys)

        shipped_dir = REPO_ROOT / "config" / "skills"
        orig_override = os.environ.get("AGY_PSTACK_SKILLS_DIR")
        orig_resolver = pstack.resolve_pstack_skill_dir
        os.environ["AGY_PSTACK_SKILLS_DIR"] = str(shipped_dir)
        pstack.resolve_pstack_skill_dir = lambda: Path("/opt/agy/skills/pstack")
        try:
            discovered = pstack.discover_lenses(str(self.tmp))
            review_names = {item["name"] for item in discovered["review"]}
            domain_names = {item["name"] for item in discovered["domain"]}
            self.assertTrue(expected_review.issubset(review_names), f"missing: {expected_review - review_names}")
            self.assertTrue(expected_domain.issubset(domain_names), f"missing: {expected_domain - domain_names}")

            for name in sorted(expected_review):
                skill_md = shipped_dir / name / "SKILL.md"
                deep_md = shipped_dir / name / "references" / "deep-checks.md"
                self.assertTrue(skill_md.is_file(), f"missing {skill_md}")
                self.assertTrue(deep_md.is_file(), f"missing {deep_md}")
                fm = pstack._parse_frontmatter(skill_md)
                self.assertEqual(fm.get("name"), name)
                self.assertEqual(fm.get("lens"), "review")
                self.assertEqual(fm.get("disable-slash-command"), "true")
                self.assertTrue(fm.get("description", "").startswith("[lens:review]"))
                skill_txt = skill_md.read_text(encoding="utf-8")
                self.assertIn("[references/deep-checks.md](references/deep-checks.md)", skill_txt)
                self.assertTrue((skill_md.parent / "references/deep-checks.md").resolve().is_file())
                for doc in (skill_md, deep_md):
                    low = doc.read_text(encoding="utf-8").lower()
                    for pat in elixir_patterns:
                        hit = re.search(pat, low)
                        self.assertIsNone(hit, f"Elixir pattern {pat!r} found in {doc}: {hit.group(0) if hit else ''}")

            review_list = ",".join(sorted(expected_review))
            self.assertLess(len(review_list.encode("utf-8")), 200, f"review list too large: {review_list}")
            hint = pstack.build_routing_hint(
                "Audit the auth and storage layers for races",
                one_shot=False,
                cfg=pstack.default_config(),
                cid=None,
                cwd=str(self.tmp),
            )
            self.assertLess(len(hint.encode("utf-8")), 1150, f"router hint too large ({len(hint.encode('utf-8'))}B): {hint}")
            self.assertIn("**Workflow: audit-and-fix** — ", hint)
            for name in expected_review:
                self.assertIn(name, hint)
        finally:
            pstack.resolve_pstack_skill_dir = orig_resolver
            if orig_override is None:
                os.environ.pop("AGY_PSTACK_SKILLS_DIR", None)
            else:
                os.environ["AGY_PSTACK_SKILLS_DIR"] = orig_override

    def test_autopilot_pr_and_merge_routing_and_playbook_disk_parity(self) -> None:
        playbooks_dir = REPO_ROOT / "config" / "agy-skills" / "pstack" / "playbooks"
        disk_slugs = {p.stem for p in playbooks_dir.glob("*.md")}
        hint_keys = {name for name, _ in pstack.PLAYBOOK_HINTS}
        self.assertEqual(disk_slugs, hint_keys)
        self.assertEqual(set(pstack.PLAYBOOK_SUMMARIES.keys()), disk_slugs)
        self.assertIn("autopilot-pr", disk_slugs)
        self.assertIn("autopilot-merge", disk_slugs)
        self.assertNotIn("autopilot-full", disk_slugs)
        self.assertNotIn("autopilot-stack", disk_slugs)

        self.assertEqual(
            pstack.match_playbook_hint("Queue these 3 slices so I have prs waiting in the morning"),
            "autopilot-pr",
        )
        self.assertEqual(
            pstack.match_playbook_hint("Run autopilot-pr for this chained stack"),
            "autopilot-pr",
        )
        self.assertEqual(
            pstack.match_playbook_hint("Queue these fixes and have them merged by morning"),
            "autopilot-merge",
        )
        self.assertEqual(
            pstack.match_playbook_hint("Run autopilot-merge on the verified worktrees"),
            "autopilot-merge",
        )

        eval_txt = (playbooks_dir / "eval.md").read_text(encoding="utf-8")
        self.assertIn("Gemini Neon (High)", eval_txt)
        self.assertIn("Gemini Carbon (High)", eval_txt)
        self.assertIn("invoke_subagent", eval_txt)


if __name__ == "__main__":
    unittest.main()
