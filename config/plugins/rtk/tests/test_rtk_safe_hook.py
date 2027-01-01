#!/usr/bin/env python3
"""Subprocess hook tests for primary-checkout branch-drift guards in `rtk-safe-hook.py`."""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]
HOOK_SCRIPT = REPO_ROOT / "config" / "plugins" / "rtk" / "scripts" / "rtk-safe-hook.py"


class RtkSafeHookBranchGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_obj = tempfile.TemporaryDirectory(prefix="rtk_safe_hook_test_")
        self.tmp = Path(self.tmp_obj.name)
        self.env = os.environ.copy()
        self.env.pop("AGY_HOOK_INTERNAL", None)
        self.env.update(
            {
                "GIT_AUTHOR_NAME": "Test",
                "GIT_AUTHOR_EMAIL": "test@example.com",
                "GIT_COMMITTER_NAME": "Test",
                "GIT_COMMITTER_EMAIL": "test@example.com",
            }
        )
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        self._git(self.repo, "init", "-b", "main")
        (self.repo / "README.md").write_text("# temp\n", encoding="utf-8")
        self._git(self.repo, "add", ".")
        self._git(self.repo, "commit", "-m", "initial")
        self._git(self.repo, "branch", "existing-feat")
        self.wt = self.repo / ".worktrees" / "feat"
        self._git(self.repo, "worktree", "add", "-b", "feat/work", str(self.wt), "main")

    def tearDown(self) -> None:
        self.tmp_obj.cleanup()

    def _git(self, cwd: Path, *args: str) -> str:
        proc = subprocess.run(
            ["git", "-C", str(cwd), *args],
            capture_output=True,
            text=True,
            env=self.env,
            check=True,
            timeout=5,
        )
        return proc.stdout.strip()

    def _run_hook(self, command: str, cwd: Path) -> dict[str, object]:
        payload = {
            "toolCall": {"args": {"CommandLine": command}},
            "workspacePaths": [str(cwd)],
        }
        proc = subprocess.run(
            ["python3", str(HOOK_SCRIPT)],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            env=self.env,
            check=True,
            timeout=10,
        )
        return json.loads(proc.stdout or "{}")

    def test_primary_checkout_prompts_on_branch_drift(self) -> None:
        for cmd in (
            "git checkout -b feat/x",
            "git switch -c feat/x",
            "git checkout existing-feat",
            "git switch existing-feat",
            "git switch --detach",
            "git checkout --detach",
        ):
            with self.subTest(cmd=cmd):
                res = self._run_hook(cmd, self.repo)
                self.assertEqual(res.get("decision"), "ask")
                self.assertIn(".worktrees", str(res.get("reason", "")))

    def test_primary_checkout_allows_returning_to_default_branch(self) -> None:
        self._git(self.repo, "checkout", "existing-feat")
        self.assertEqual(self._run_hook("git checkout main", self.repo).get("decision"), "allow")
        self.assertEqual(self._run_hook("git switch main", self.repo).get("decision"), "allow")

        self._git(self.repo, "checkout", "main")
        self._git(self.repo, "checkout", "existing-feat")
        self.assertEqual(self._run_hook("git switch -", self.repo).get("decision"), "allow")

    def test_linked_worktree_allows_branch_switches(self) -> None:
        self.assertEqual(self._run_hook("git checkout -b feat/sub", self.wt).get("decision"), "allow")
        self.assertEqual(self._run_hook("git switch -c feat/sub", self.wt).get("decision"), "allow")

    def test_existing_worktree_and_discard_guards_still_trigger(self) -> None:
        outside_res = self._run_hook("git worktree add ../outside main", self.repo)
        self.assertEqual(outside_res.get("decision"), "deny")

        discard_res = self._run_hook("git switch --discard-changes main", self.repo)
        self.assertEqual(discard_res.get("decision"), "ask")
        self.assertIn("discard", str(discard_res.get("reason", "")).lower())

    def test_combined_flags_force_pathspecs_dwim_and_submodule(self) -> None:
        for cmd in (
            "git checkout -qb feat/x",
            "git switch -qc feat/x",
            "git switch -qd",
            "git checkout -f main",
            "git checkout HEAD README.md",
            "git checkout -B main HEAD",
            "git switch -C main HEAD",
        ):
            with self.subTest(cmd=cmd):
                res = self._run_hook(cmd, self.repo)
                self.assertEqual(res.get("decision"), "ask")

        # DWIM remote-only branch checkout must still prompt.
        head_sha = self._git(self.repo, "rev-parse", "HEAD")
        self._git(self.repo, "update-ref", "refs/remotes/origin/remote-only", head_sha)
        dwim_res = self._run_hook("git checkout remote-only", self.repo)
        self.assertEqual(dwim_res.get("decision"), "ask")

        # Force-resetting default branch without <start-point> while off default must prompt.
        self._git(self.repo, "checkout", "existing-feat")
        for cmd in ("git checkout -B main", "git switch -C main"):
            with self.subTest(cmd=cmd):
                self.assertEqual(self._run_hook(cmd, self.repo).get("decision"), "ask")
        self._git(self.repo, "checkout", "main")

        # Submodule checkouts must not trigger primary-checkout .worktrees prompts.
        sub_dir = self.repo / "deps" / "submod"
        sub_git_dir = self.repo / ".git" / "modules" / "submod"
        sub_dir.mkdir(parents=True)
        sub_git_dir.mkdir(parents=True)
        self._git(sub_git_dir, "init", "--bare")
        (sub_dir / ".git").write_text(f"gitdir: {sub_git_dir}\n", encoding="utf-8")
        (sub_dir / "file.txt").write_text("sub\n", encoding="utf-8")
        self._git(sub_dir, "config", "core.bare", "false")
        self._git(sub_dir, "add", ".")
        self._git(sub_dir, "commit", "-m", "sub init")
        self._git(sub_dir, "branch", "-M", "main")
        self.assertEqual(self._run_hook("git checkout -b feat/sub", sub_dir).get("decision"), "allow")

        # Subshell `bash -c` must preserve `cd` cwd so relative worktree escapes are denied.
        sub_escape = self._run_hook(
            f'cd "{self.repo}" && bash -c "git worktree add ../outside main"',
            self.tmp,
        )
        self.assertEqual(sub_escape.get("decision"), "deny")

        # Submodule `git worktree add` inside superproject `.worktrees/` must be allowed.
        sub_wt = self.repo / ".worktrees" / "sub-wt"
        self.assertEqual(
            self._run_hook(f'git worktree add "{sub_wt}" main', sub_dir).get("decision"),
            "allow",
        )

    def test_listing_commands_passthrough_without_rewrite(self) -> None:
        for cmd in ("ls -la", "find . -maxdepth 2"):
            with self.subTest(cmd=cmd):
                res = self._run_hook(cmd, self.repo)
                self.assertEqual(res.get("decision"), "allow")
                self.assertNotIn("overwrite", res)

        # Quoted `; rtk ls` inside commit message must not be modified (run on linked worktree to avoid main-commit prompt).
        quoted_cmd = 'git commit -m "fix; rtk ls"'
        res_q = self._run_hook(quoted_cmd, self.wt)
        self.assertEqual(res_q.get("decision"), "allow")
        if "overwrite" in res_q:
            self.assertIn("fix; rtk ls", str(res_q["overwrite"]["CommandLine"]))

    def test_cwd_payload_home_workspace_and_env_secret_variants(self) -> None:
        def run_raw_payload(payload: dict[str, object]) -> dict[str, object]:
            proc = subprocess.run(
                ["python3", str(HOOK_SCRIPT)],
                input=json.dumps(payload),
                capture_output=True,
                text=True,
                env=self.env,
                cwd=str(self.tmp),
                check=True,
                timeout=10,
            )
            return json.loads(proc.stdout or "{}")

        # Stage `.env.txt` / `.envrc` / `.env-prod` in linked worktree and verify both `cwd`-only and `$HOME`-prefixed `workspacePaths` block commit.
        for secret_name in (".env", ".env.txt", ".env.schema", ".envrc", ".env-prod"):
            secret_file = self.wt / secret_name
            secret_file.write_text("SECRET=1\n", encoding="utf-8")
            self._git(self.wt, "add", "-f", secret_name)
            try:
                res_cwd_only = run_raw_payload(
                    {
                        "cwd": str(self.wt),
                        "toolCall": {"args": {"CommandLine": 'git commit -m "leak"'}},
                    }
                )
                self.assertEqual(res_cwd_only.get("decision"), "deny", f"Expected deny for {secret_name} via cwd")

                res_home_ws = run_raw_payload(
                    {
                        "cwd": str(self.wt),
                        "workspacePaths": [str(Path.home())],
                        "toolCall": {"args": {"CommandLine": 'git commit -m "leak"'}},
                    }
                )
                self.assertEqual(res_home_ws.get("decision"), "deny", f"Expected deny for {secret_name} with $HOME workspacePaths")

                res_multi_ws = run_raw_payload(
                    {
                        "workspacePaths": [str(Path.home()), str(self.wt)],
                        "toolCall": {"args": {"CommandLine": 'git commit -m "leak"'}},
                    }
                )
                self.assertEqual(res_multi_ws.get("decision"), "deny", f"Expected deny for {secret_name} with [$HOME, repo] workspacePaths")
            finally:
                self._git(self.wt, "rm", "--cached", "-f", secret_name)
                secret_file.unlink(missing_ok=True)

        # Safe template files remain allowed on `git add` and `git commit`.
        for tmpl_name in (".env.example", ".env.sample", ".env.template", ".env.local.example"):
            self.assertEqual(self._run_hook(f"git add {tmpl_name}", self.wt).get("decision"), "allow")

    def test_secret_env_and_key_staging_guards(self) -> None:
        # git add blocks .env and key/cert extensions (including uppercase & bare dot-ext)
        for cmd in (
            "git add .env",
            "git add server.key",
            "git add certs/SERVER.PEM",
            "git add keystore.p12",
            "git add trust.jks",
            "git add .key",
        ):
            with self.subTest(add_cmd=cmd):
                res = self._run_hook(cmd, self.wt)
                self.assertEqual(res.get("decision"), "deny")
                self.assertIn("secret file", str(res.get("reason", "")).lower())

        # Dry-run, negated pathspecs, and template/example files remain allowed
        for cmd in (
            "git add -n server.key",
            "git add -- . ':!*.key' ':(exclude)*.pem'",
            "git add .env.example",
            "git add server.key.example",
            'git commit -m "docs: do not commit server.key or .env"',
        ):
            with self.subTest(allow_cmd=cmd):
                self.assertEqual(self._run_hook(cmd, self.wt).get("decision"), "allow")

        # git commit blocks staged key/cert files and tracked -a modifications
        for secret_name in ("server.key", "cert.pem", "bundle.p12", "trust.jks", ".key"):
            with self.subTest(commit_secret=secret_name):
                (self.wt / secret_name).write_text("DUMMY\n", encoding="utf-8")
                self._git(self.wt, "add", "-f", secret_name)
                res = self._run_hook('git commit -m "add secret"', self.wt)
                self.assertEqual(res.get("decision"), "deny")
                self.assertIn(secret_name, str(res.get("reason", "")))
                self._git(self.wt, "restore", "--staged", secret_name)
                (self.wt / secret_name).unlink()

    def test_credentials_combined_shell_flags_and_deny_precedence(self) -> None:
        # Credential data files are blocked while source code files with "credentials" remain allowed.
        for cred_bad in (
            "credentials.json",
            "google-credentials.yaml",
            "credentials.env",
            "credentials.json.bak",
            ".credentials",
            "aws_credentials",
            ".git-credentials",
            "credentials",
        ):
            with self.subTest(cred_bad=cred_bad):
                res = self._run_hook(f"git add {cred_bad}", self.wt)
                self.assertEqual(res.get("decision"), "deny")
        for cred_ok in ("src/credentials.rs", "credentials.json.example", "auth/credentials.ts"):
            with self.subTest(cred_ok=cred_ok):
                self.assertEqual(self._run_hook(f"git add {cred_ok}", self.wt).get("decision"), "allow")

        # Combined and split short flags containing `c` recurse into shell evaluation.
        for shell_cmd in (
            'bash -lc "git worktree add /tmp/outside-wt"',
            'bash -cl "git worktree add /tmp/outside-wt"',
            'sh -ec "git worktree add /tmp/outside-wt"',
            'sh -ce "git worktree add /tmp/outside-wt"',
            'bash -c -l "git worktree add /tmp/outside-wt"',
            'bash +o pipefail -c "git worktree add /tmp/outside-wt"',
            'bash -c +e "git worktree add /tmp/outside-wt"',
        ):
            with self.subTest(shell_cmd=shell_cmd):
                self.assertEqual(self._run_hook(shell_cmd, self.wt).get("decision"), "deny")

        # `deny` takes precedence over an earlier `ask` subshell.
        ask_then_deny = 'echo "$(psql -c \'DROP TABLE users;\')" && git worktree add /tmp/outside-wt3'
        self.assertEqual(self._run_hook(ask_then_deny, self.wt).get("decision"), "deny")


if __name__ == "__main__":
    unittest.main()
