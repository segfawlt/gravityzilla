#!/usr/bin/env python3
"""
rtk-safe-hook.py: Wraps `rtk hook antigravity` with a quote/heredoc-aware Git & Shell Guard.
- Hard-blocks (`deny`) unambiguous workspace/secret mistakes (staging real `.env` files,
  creating git worktrees outside `<repo>/.worktrees/<slug>`).
- Prompts (`ask`) with a live casualty preview (exact dirty files, unmerged commits, stash
  entries, or remote commits) before destructive git discards, force-pushes, `rm` outside
  `/tmp/`, DB drops, or direct `main` commits while secondary `.worktrees/*` are active.
- Delegates normal commands to `~/.local/bin/rtk hook antigravity`.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

MAX_PREVIEW_LINES = 8

SHELL_INTERPRETERS = {"sh", "bash", "zsh", "dash", "ksh", "fish"}
SQL_CLIENTS = {"psql", "sqlite3", "mysql", "mariadb", "cockroach", "duckdb"}
COMMAND_WRAPPERS = {"sudo", "env", "command", "nohup", "time", "nice"}

SAFE_ENV_EXACT = {
    ".env.example",
    ".env.sample",
    ".env.template",
}
SAFE_ENV_SUFFIXES = (".example", ".sample", ".template")
SECRET_EXTS = frozenset({".pem", ".key", ".p12", ".jks"})

GIT_GLOBAL_VAL_FLAGS = {
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--config-env",
}
GIT_PUSH_VAL_FLAGS = {"-o", "--push-option", "--repo", "--receive-pack", "--exec"}

SQL_DROP_RE = re.compile(
    r"(?i)\b(?:DROP\s+(?:TABLE|DATABASE|SCHEMA)\b|TRUNCATE\s+TABLE\b|drizzle-kit\s+drop\b|prisma\s+migrate\s+reset\b)"
)
HEREDOC_START_RE = re.compile(r"<<(-?)\s*(?:'([^']*)'|\"([^\"]*)\"|\\?([A-Za-z0-9_.-]+))")
ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")


def run_git_out(cwd: Path, *args: str, timeout: float = 1.5) -> str | None:
    try:
        proc = subprocess.run(
            ["git", "-C", str(cwd), *args],
            capture_output=True,
            text=True,
            timeout=timeout,
            env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"},
        )
        if proc.returncode == 0:
            return proc.stdout
        return None
    except Exception:
        return None


def run_git_ok(cwd: Path, *args: str, timeout: float = 1.5) -> bool:
    return run_git_out(cwd, *args, timeout=timeout) is not None


def format_preview_list(raw: str | None, empty_label: str) -> str:
    if raw is None:
        return f"\n  ({empty_label})"
    lines = [
         re.sub(r"^Would remove\s+", "", ln.strip())
        for ln in raw.splitlines()
        if ln.strip()
    ]
    if not lines:
        return f"\n  ({empty_label})"
    shown = "\n".join(f"  {ln}" for ln in lines[:MAX_PREVIEW_LINES])
    extra = f"\n  ... +{len(lines) - MAX_PREVIEW_LINES} more" if len(lines) > MAX_PREVIEW_LINES else ""
    return f"\n{shown}{extra}"


def is_secret_env_path(rel_or_abs: str) -> bool:
    name = Path(rel_or_abs.strip()).name
    if not name:
        return False
    low = name.lower()
    if low in SAFE_ENV_EXACT or low.endswith(SAFE_ENV_SUFFIXES):
        return False
    return low in {".env", ".envrc"} or low.startswith((".env.", ".env-", ".env_"))


SECRET_DATA_EXTS = frozenset({
    ".env",
    ".json",
    ".yaml",
    ".yml",
    ".toml",
    ".ini",
    ".cfg",
    ".conf",
    ".txt",
    ".xml",
    ".csv",
    ".bak",
    ".secret",
    ".cred",
    ".pem",
    ".key",
})


def is_secret_staged_path(rel_or_abs: str) -> bool:
    raw = rel_or_abs.strip()
    if not raw or raw.startswith((":!", ":(exclude")):
        return False
    if is_secret_env_path(raw):
        return True
    p = Path(raw)
    low = p.name.lower()
    if low in SAFE_ENV_EXACT or low.endswith(SAFE_ENV_SUFFIXES):
        return False
    if low in {".git-credentials", "credentials", ".credentials"}:
        return True
    if "credentials" in low and (not p.suffix or p.suffix.lower() in SECRET_DATA_EXTS):
        return True
    return low in SECRET_EXTS or p.suffix.lower() in SECRET_EXTS


def strip_and_collect_heredocs(cmd: str) -> tuple[str, list[tuple[str, str]]]:
    """
    Strip heredoc bodies from `cmd` so multiline commit messages/files never false-trigger
    command parsers, while returning `(header_line, body)` pairs in case the header pipes
    into a shell (`bash <<EOF`) or SQL client (`psql <<EOF`).
    """
    lines = cmd.splitlines()
    kept_lines: list[str] = []
    heredocs: list[tuple[str, str]] = []
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        kept_lines.append(line)
        # Ignore heredoc markers inside single/double quotes on simple one-liners like -m "..."
        matches = list(_find_unquoted_heredocs(line))
        i += 1
        for strip_tabs, delim in matches:
            body_lines: list[str] = []
            while i < n:
                cand = lines[i]
                check = cand.lstrip("\t") if strip_tabs else cand
                if check.strip() == delim:
                    i += 1
                    break
                body_lines.append(cand)
                i += 1
            heredocs.append((line, "\n".join(body_lines)))
    return "\n".join(kept_lines), heredocs


def _find_unquoted_heredocs(line: str) -> list[tuple[bool, str]]:
    found: list[tuple[bool, str]] = []
    in_sq = False
    in_dq = False
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if ch == "\\" and not in_sq and i + 1 < n:
            i += 2
            continue
        if ch == "'" and not in_dq:
            in_sq = not in_sq
            i += 1
            continue
        if ch == '"' and not in_sq:
            in_dq = not in_dq
            i += 1
            continue
        if not in_sq and ch == "#" and (i == 0 or line[i - 1].isspace()):
            break
        # Allow heredocs outside quotes OR inside `$(cat <<EOF` command substitutions
        if not in_sq and line.startswith("<<", i) and not line.startswith("<<<", i):
            m = HEREDOC_START_RE.match(line, i)
            if m:
                strip_tabs = bool(m.group(1))
                delim = m.group(2) or m.group(3) or m.group(4) or ""
                if delim:
                    found.append((strip_tabs, delim))
                i = m.end()
                continue
        i += 1
    return found


def extract_subshells(text: str) -> list[str]:
    """Extract `$(...)` and backtick command substitutions outside single quotes."""
    subs: list[str] = []
    in_sq = False
    in_dq = False
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "\\" and not in_sq and i + 1 < n:
            i += 2
            continue
        if ch == "'" and not in_dq:
            in_sq = not in_sq
            i += 1
            continue
        if ch == '"' and not in_sq:
            in_dq = not in_dq
            i += 1
            continue
        if not in_sq and text.startswith("$(", i) and not text.startswith("$((", i):
            depth = 1
            j = i + 2
            sub_sq = False
            sub_dq = False
            while j < n and depth > 0:
                c = text[j]
                if c == "\\" and not sub_sq and j + 1 < n:
                    j += 2
                    continue
                if c == "'" and not sub_dq:
                    sub_sq = not sub_sq
                elif c == '"' and not sub_sq:
                    sub_dq = not sub_dq
                elif not sub_sq and not sub_dq:
                    if c == "(":
                        depth += 1
                    elif c == ")":
                        depth -= 1
                j += 1
            inner = text[i + 2 : max(i + 2, j - 1)].strip()
            if inner:
                subs.append(inner)
            i = j
            continue
        if not in_sq and ch == "`":
            j = i + 1
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    j += 2
                    continue
                if text[j] == "`":
                    break
                j += 1
            inner = text[i + 1 : j].strip()
            if inner:
                subs.append(inner)
            i = j + 1
            continue
        i += 1
    return subs


def split_shell_segments(text: str) -> list[list[str]]:
    """Split shell command string into tokenized argv lists per command segment."""
    segments: list[list[str]] = []
    cur_tokens: list[str] = []
    buf: list[str] = []
    token_started = False
    in_sq = False
    in_dq = False
    i = 0
    n = len(text)

    def flush_tok() -> None:
        nonlocal token_started
        if token_started or buf:
            cur_tokens.append("".join(buf))
            buf.clear()
            token_started = False

    def flush_seg() -> None:
        flush_tok()
        if cur_tokens:
            segments.append(list(cur_tokens))
            cur_tokens.clear()

    while i < n:
        ch = text[i]
        if in_sq:
            if ch == "'":
                in_sq = False
            else:
                buf.append(ch)
            i += 1
            continue
        if in_dq:
            if ch == "\\" and i + 1 < n and text[i + 1] in {'"', "\\", "$", "`"}:
                buf.append(text[i + 1])
                i += 2
                continue
            if ch == '"':
                in_dq = False
            else:
                buf.append(ch)
            i += 1
            continue

        # Unquoted context
        if ch == "\\":
            if i + 1 < n:
                if text[i + 1] != "\n":
                    buf.append(text[i + 1])
                    token_started = True
                i += 2
            else:
                i += 1
            continue
        if ch == "'":
            in_sq = True
            token_started = True
            i += 1
            continue
        if ch == '"':
            in_dq = True
            token_started = True
            i += 1
            continue
        if ch == "#" and not token_started and not buf:
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch in {";", "\n"}:
            flush_seg()
            i += 1
            continue
        if ch in {"(", ")"}:
            flush_seg()
            i += 1
            continue
        if ch in {"&", "|"}:
            # Handle &&, ||, |, & (ignore >&2 / 2>&1 redirections)
            if ch == "&" and i > 0 and text[i - 1] in {">", "<"}:
                buf.append(ch)
                token_started = True
                i += 1
                continue
            flush_seg()
            if i + 1 < n and text[i + 1] == ch:
                i += 2
            else:
                i += 1
            continue
        if ch in {">", "<"}:
            # Skip redirection operator + target filename token
            flush_tok()
            while i < n and text[i] in {">", "<", "&"}:
                i += 1
            while i < n and text[i] in {" ", "\t"}:
                i += 1
            # Consume target word of redirection so `> /tmp/out` isn't mistaken for an operand
            while i < n and text[i] not in {" ", "\t", ";", "\n", "|", "&", "(", ")"}:
                if text[i] == "'":
                    i += 1
                    while i < n and text[i] != "'":
                        i += 1
                elif text[i] == '"':
                    i += 1
                    while i < n and text[i] != '"':
                        if text[i] == "\\" and i + 1 < n:
                            i += 1
                        i += 1
                elif text[i] == "\\" and i + 1 < n:
                    i += 1
                i += 1
            continue
        if ch.isspace():
            flush_tok()
            i += 1
            continue

        buf.append(ch)
        token_started = True
        i += 1

    flush_seg()
    return segments


def unwrap_command_prefix(tokens: list[str]) -> list[str]:
    """Strip leading VAR=val assignments, sudo/env/command/rtk wrappers."""
    idx = 0
    n = len(tokens)
    while idx < n:
        tok = tokens[idx]
        if ASSIGN_RE.match(tok):
            idx += 1
            continue
        base = Path(tok).name
        if base == "rtk":
            idx += 1
            if idx < n and tokens[idx] == "bypass":
                idx += 1
            continue
        if base in COMMAND_WRAPPERS:
            idx += 1
            while idx < n:
                flag = tokens[idx]
                if base == "sudo" and flag in {"-u", "-g", "-C", "-D", "-R", "-T"}:
                    idx += 2
                elif base == "env" and flag in {"-u", "-C", "-S"}:
                    idx += 2
                elif base == "env" and ASSIGN_RE.match(flag):
                    idx += 1
                elif flag == "--":
                    idx += 1
                    break
                elif flag.startswith("-"):
                    idx += 1
                else:
                    break
            continue
        break
    return tokens[idx:]


def is_safe_tmp_rm(paths: list[str]) -> bool:
    if not paths:
        return False
    for raw in paths:
        p = raw.strip()
        if not p or "$" in p or "`" in p or "*" in p or "?" in p:
            return False
        norm = os.path.normpath(p)
        if p in ("/tmp", "/tmp/") or norm == "/tmp" or not norm.startswith("/tmp/"):
            return False
    return True


def check_rm_command(argv: list[str]) -> tuple[str, str] | None:
    has_rf = False
    paths: list[str] = []
    after_dd = False
    for tok in argv[1:]:
        if after_dd:
            paths.append(tok)
        elif tok == "--":
            after_dd = True
        elif tok in {"--recursive", "--force"}:
            has_rf = True
        elif tok.startswith("-") and not tok.startswith("--"):
            if any(c in tok[1:] for c in ("r", "R", "f")):
                has_rf = True
        elif not tok.startswith("-"):
            paths.append(tok)
    if has_rf and not is_safe_tmp_rm(paths):
        preview = "\n".join(f"  {p}" for p in paths[:MAX_PREVIEW_LINES])
        return ("ask", f"Safety gate (rm outside /tmp/): confirm before deleting:\n{preview or '  (unspecified paths)'}")
    return None


def parse_git_invocation(argv: list[str], cwd: Path) -> tuple[Path, str, list[str]] | None:
    git_cwd = cwd
    i = 1
    n = len(argv)
    while i < n:
        tok = argv[i]
        if tok in GIT_GLOBAL_VAL_FLAGS:
            if tok == "-C" and i + 1 < n:
                cand = os.path.expanduser(argv[i + 1])
                git_cwd = (git_cwd / cand).resolve(strict=False)
            i += 2
            continue
        if tok.startswith("-C") and len(tok) > 2:
            cand = os.path.expanduser(tok[2:])
            git_cwd = (git_cwd / cand).resolve(strict=False)
            i += 1
            continue
        if any(tok.startswith(f"{f}=") for f in GIT_GLOBAL_VAL_FLAGS if f.startswith("--")):
            i += 1
            continue
        if tok == "--":
            i += 1
            break
        if tok.startswith("-"):
            i += 1
            continue
        return (git_cwd, tok, argv[i + 1 :])
    return None


def resolve_primary_repo_root(git_cwd: Path) -> Path | None:
    common = run_git_out(git_cwd, "rev-parse", "--path-format=absolute", "--git-common-dir")
    if common:
        cpath = Path(common.strip()).resolve(strict=False)
        if cpath.name == ".git":
            return cpath.parent
    top = run_git_out(git_cwd, "rev-parse", "--show-toplevel")
    if top:
        return Path(top.strip()).resolve(strict=False)
    return None


def inspect_primary_checkout_default_branch(git_cwd: Path) -> tuple[bool, str, str]:
    """Return `(is_primary_checkout, default_branch, current_branch)` for `git_cwd`."""
    rev_out = run_git_out(
        git_cwd,
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
        "--is-bare-repository",
        "--show-superproject-working-tree",
    )
    if not rev_out:
        return (False, "", "")
    lines = rev_out.splitlines()
    if len(lines) < 3:
        return (False, "", "")
    git_dir = lines[0].strip()
    common_dir = lines[1].strip()
    is_bare = lines[2].strip() == "true"
    superproject = lines[3].strip() if len(lines) >= 4 else ""
    if (
        is_bare
        or bool(superproject)
        or "/.git/modules/" in git_dir.replace("\\", "/")
        or Path(git_dir).resolve(strict=False) != Path(common_dir).resolve(strict=False)
    ):
        return (False, "", "")

    orig_head = (run_git_out(git_cwd, "symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD") or "").strip()
    if orig_head.startswith("origin/"):
        default_br = orig_head.removeprefix("origin/")
    elif run_git_ok(git_cwd, "show-ref", "--verify", "--quiet", "refs/heads/main") or run_git_ok(
        git_cwd, "show-ref", "--verify", "--quiet", "refs/remotes/origin/main"
    ):
        default_br = "main"
    elif run_git_ok(git_cwd, "show-ref", "--verify", "--quiet", "refs/heads/master") or run_git_ok(
        git_cwd, "show-ref", "--verify", "--quiet", "refs/remotes/origin/master"
    ):
        default_br = "master"
    else:
        default_br = ""

    cur_br = (run_git_out(git_cwd, "symbolic-ref", "--quiet", "--short", "HEAD") or "").strip()
    return (True, default_br, cur_br)


def _check_primary_branch_target(
    git_cwd: Path,
    target_branch: str | None,
    *,
    is_detach: bool,
    is_create: bool,
    is_force_reset: bool = False,
    has_start_point: bool = False,
) -> tuple[str, str] | None:
    is_primary, default_br, cur_br = inspect_primary_checkout_default_branch(git_cwd)
    if not is_primary or not default_br:
        return None
    if is_detach:
        return (
            "ask",
            f"Safety gate (primary checkout detach): keep main folder parked on `{default_br}` and use a `.worktrees/<slug>` worktree instead. Confirm only if detaching the primary checkout is intentional.",
        )
    if not target_branch:
        return None
    if is_force_reset and target_branch == default_br and (has_start_point or cur_br != default_br):
        return (
            "ask",
            f"Safety gate (primary checkout branch reset): confirm before force-resetting `{default_br}` in the primary checkout.",
        )
    if target_branch == "-":
        prev_ref = (run_git_out(git_cwd, "rev-parse", "--symbolic-full-name", "@{-1}") or "").strip()
        if prev_ref == f"refs/heads/{default_br}":
            return None
        if cur_br != default_br and not prev_ref:
            return None
        return (
            "ask",
            f"Safety gate (primary checkout branch switch): keep main folder parked on `{default_br}` and create a linked worktree in `.worktrees/<slug>` instead. Confirm only if switching the primary checkout is intentional.",
        )
    if target_branch == default_br:
        return None
    if is_create:
        return (
            "ask",
            f"Safety gate (primary checkout branch switch): keep main folder parked on `{default_br}` and create a linked worktree via `git worktree add -b {target_branch} .worktrees/<slug> {default_br}` instead. Confirm only if switching the primary checkout is intentional.",
        )
    if run_git_ok(git_cwd, "rev-parse", "--verify", "-q", f"{target_branch}^{{commit}}") or run_git_ok(
        git_cwd, "show-ref", "--verify", "--quiet", f"refs/remotes/origin/{target_branch}"
    ):
        return (
            "ask",
            f"Safety gate (primary checkout branch switch): keep main folder parked on `{default_br}` and open `{target_branch}` in `.worktrees/<slug>` via `git worktree add .worktrees/<slug> {target_branch}` instead. Confirm only if switching the primary checkout is intentional.",
        )
    return None


def preview_git_discard(git_cwd: Path, sub: str, args: list[str]) -> str:
    if sub == "stash":
        sub_op = args[0] if args else ""
        stash_all = run_git_out(git_cwd, "stash", "list")
        if sub_op == "clear":
            return format_preview_list(stash_all, "no stash entries")
        ref_arg = next((a for a in args[1:] if not a.startswith("-")), "0")
        ref = f"stash@{{{ref_arg}}}" if ref_arg.isdigit() else ref_arg
        matched = (
            "\n".join(ln for ln in (stash_all or "").splitlines() if ln.startswith(f"{ref}:"))
            if stash_all is not None
            else None
        )
        return format_preview_list(matched, f"no entry matching {ref}")

    if sub == "clean":
        clean_args: list[str] = []
        for a in args:
            if a in {"--force", "--interactive", "--quiet", "-f", "-i", "-q"}:
                continue
            if a.startswith("-") and not a.startswith("--"):
                stripped = "-" + re.sub(r"[fiq]", "", a[1:])
                if stripped != "-":
                    clean_args.append(stripped)
            else:
                clean_args.append(a)
        out = run_git_out(git_cwd, "clean", "-n", *clean_args)
        return format_preview_list(out, "nothing untracked to remove")

    # reset / restore / checkout
    dd = args.index("--") if "--" in args else -1
    if dd != -1:
        paths = args[dd + 1 :]
    elif sub == "restore":
        paths = [
            a
            for idx, a in enumerate(args)
            if not a.startswith("-") and (idx == 0 or args[idx - 1] not in {"-s", "--source"})
        ]
    elif sub == "checkout":
        non_flags = [a for a in args if not a.startswith("-")]
        paths = non_flags[1:] if len(non_flags) >= 2 else [a for a in non_flags if (git_cwd / a).exists()]
    else:
        paths = []

    status_cmd = ["status", "--porcelain", "--untracked-files=no"]
    if paths:
        status_cmd.extend(["--", *paths])
    dirty = format_preview_list(run_git_out(git_cwd, *status_cmd), "no uncommitted tracked changes")

    if sub == "reset":
        operands = [a for a in (args[:dd] if dd != -1 else args) if not a.startswith("-")]
        ref = operands[0] if operands else None
        if ref and ref != "HEAD":
            dropped = run_git_out(git_cwd, "log", "--oneline", "--end-of-options", f"{ref}..HEAD")
            if dropped and dropped.strip():
                commits = format_preview_list(dropped, "")
                return f"{dirty}\n  Commits leaving HEAD:{commits}"
    return dirty


def preview_force_push(git_cwd: Path, args: list[str]) -> tuple[str, bool]:
    positional: list[str] = []
    i = 0
    while i < len(args):
        a = args[i]
        if a in GIT_PUSH_VAL_FLAGS:
            i += 2
            continue
        if any(a.startswith(f"{f}=") for f in GIT_PUSH_VAL_FLAGS if f.startswith("--")):
            i += 1
            continue
        if not a.startswith("-"):
            positional.append(a)
        i += 1

    remote = positional[0] if positional else ""
    spec = positional[1] if len(positional) > 1 else ""
    clean_spec = spec.lstrip("+")
    if ":" in clean_spec:
        src, dst = clean_spec.split(":", 1)
    else:
        src, dst = clean_spec, clean_spec

    branch = (dst or src or "").removeprefix("refs/heads/")
    if not branch or branch == "HEAD":
        cur = run_git_out(git_cwd, "symbolic-ref", "--quiet", "--short", "HEAD")
        branch = (cur or "HEAD").strip()

    is_main = branch in {"main", "master"}
    target = f"refs/remotes/{remote}/{branch}" if remote else "@{push}"
    label = f"{remote}/{branch}" if remote else branch

    if not run_git_ok(git_cwd, "rev-parse", "--verify", "-q", target):
        return (f"\n  (no fetched ref for {label} to compare)", is_main)

    log_out = run_git_out(git_cwd, "log", "--oneline", "--end-of-options", f"{src or 'HEAD'}..{target}")
    return (f"\n  Remote {label} loses (as of last fetch):{format_preview_list(log_out, '0 commits lacking locally')}", is_main)


def check_git_command(
    git_cwd: Path, sub: str, args: list[str], initial_cwd: Path | None = None
) -> tuple[str, str] | None:
    # 1. Hard-block staging or committing real .env or key/cert secret files
    if sub == "add":
        if not any(a in {"-n", "--dry-run"} for a in args):
            dd = args.index("--") if "--" in args else -1
            cands = args[dd + 1 :] if dd != -1 else [a for a in args if not a.startswith("-")]
            bad_secrets = [p for p in cands if is_secret_staged_path(p)]
            if bad_secrets:
                return (
                    "deny",
                    f"Blocked git add on secret file(s): {', '.join(bad_secrets)}. Keep real .env and key/cert files unstaged.",
                )
        return None

    if sub == "commit":
        if any(a in {"--dry-run", "--short", "--porcelain"} for a in args):
            return None
        staged_out = run_git_out(git_cwd, "diff", "--cached", "--name-only", "--diff-filter=ACMR") or ""
        staged = [ln.strip() for ln in staged_out.splitlines() if ln.strip()]
        has_all = any(
            a == "--all" or (a.startswith("-") and not a.startswith("--") and "a" in a[1:] and a != "--amend")
            for a in args
        )
        if has_all:
            wt_out = run_git_out(git_cwd, "diff", "--name-only", "--diff-filter=ACMR") or ""
            staged.extend(ln.strip() for ln in wt_out.splitlines() if ln.strip())
        bad_secrets = sorted({p for p in staged if is_secret_staged_path(p)})
        if bad_secrets:
            return (
                "deny",
                f"Blocked git commit: secret file staged ({', '.join(bad_secrets)}). Unstage first via `git restore --staged {' '.join(bad_secrets)}`.",
            )

        # Prompt on direct main/master commit ONLY when active secondary worktrees exist (and not finishing a merge)
        cur_branch = (run_git_out(git_cwd, "symbolic-ref", "--quiet", "--short", "HEAD") or "").strip()
        if cur_branch in {"main", "master"}:
            git_dir = (run_git_out(git_cwd, "rev-parse", "--git-dir") or "").strip()
            is_merge = bool(git_dir and (git_cwd / git_dir / "MERGE_HEAD").exists())
            if not is_merge:
                wt_raw = run_git_out(git_cwd, "worktree", "list", "--porcelain") or ""
                wt_paths = [
                    ln.removeprefix("worktree ").strip()
                    for ln in wt_raw.splitlines()
                    if ln.startswith("worktree ")
                ]
                if len(wt_paths) > 1:
                    sec = ", ".join(Path(p).name for p in wt_paths[1:4])
                    return (
                        "ask",
                        f"Direct commit on `{cur_branch}` while secondary worktrees are active ({sec}). Confirm if intentional (or commit on the feature worktree first so `git wt-sync` stays clean).",
                    )
        return None

    # 2. Hard-block `git worktree add` outside `<repo>/.worktrees/<slug>`
    if sub == "worktree" and args:
        wt_sub = args[0]
        wt_args = args[1:]
        if wt_sub == "add":
            pos: list[str] = []
            i = 0
            after_dd = False
            while i < len(wt_args):
                a = wt_args[i]
                if after_dd:
                    pos.append(a)
                elif a == "--":
                    after_dd = True
                elif a in {"-b", "-B", "--reason"}:
                    i += 1
                elif not a.startswith("-"):
                    pos.append(a)
                i += 1
            if pos:
                wt_target = (git_cwd / os.path.expanduser(pos[0])).resolve(strict=False)
                candidate_roots: list[Path] = []
                repo_root = resolve_primary_repo_root(git_cwd)
                if repo_root is not None:
                    candidate_roots.append(repo_root)
                super_root_raw = (
                    run_git_out(
                        git_cwd,
                        "rev-parse",
                        "--path-format=absolute",
                        "--show-superproject-working-tree",
                    )
                    or ""
                ).strip()
                if super_root_raw:
                    super_path = Path(super_root_raw).resolve(strict=False)
                    candidate_roots.append(super_path)
                    super_primary = resolve_primary_repo_root(super_path)
                    if super_primary is not None:
                        candidate_roots.append(super_primary)
                common_raw = (
                    run_git_out(git_cwd, "rev-parse", "--path-format=absolute", "--git-common-dir")
                    or ""
                ).strip()
                if common_raw:
                    cpath = Path(common_raw).resolve(strict=False)
                    if "/.git/modules/" in cpath.as_posix():
                        for par in cpath.parents:
                            if par.name == ".git":
                                candidate_roots.append(par.parent)
                                break
                if initial_cwd is not None and initial_cwd != git_cwd:
                    init_primary = resolve_primary_repo_root(initial_cwd)
                    if init_primary is not None:
                        candidate_roots.append(init_primary)
                if candidate_roots:
                    allowed = False
                    for root in candidate_roots:
                        allowed_dir = (root / ".worktrees").resolve(strict=False)
                        if wt_target != allowed_dir and allowed_dir in wt_target.parents:
                            allowed = True
                            break
                    if not allowed:
                        return (
                            "deny",
                            f"Blocked `git worktree add {pos[0]}`: worktrees must live inside `{candidate_roots[0]}/.worktrees/<slug>` so files stay inside Antigravity's workspace sandbox.",
                        )
            return None

        if wt_sub == "remove":
            is_force = any(
                a == "--force" or (a.startswith("-") and not a.startswith("--") and "f" in a[1:])
                for a in wt_args
            )
            if is_force:
                targets = [a for a in wt_args if not a.startswith("-")]
                wt_dir = (git_cwd / os.path.expanduser(targets[0])).resolve(strict=False) if targets else None
                preview = (
                    format_preview_list(run_git_out(wt_dir, "status", "--porcelain"), "clean worktree")
                    if wt_dir and wt_dir.is_dir()
                    else "\n  (worktree status unavailable)"
                )
                return ("ask", f"Safety gate (git worktree remove --force): confirm before removing worktree:{preview}")
        return None

    # 3. Git discards with exact casualty previews
    if sub == "reset":
        if any(a in {"--hard", "--merge"} for a in args):
            preview = preview_git_discard(git_cwd, "reset", args)
            return ("ask", f"Safety gate (git reset): confirm before discarding work:{preview}")
        return None

    if sub == "restore":
        has_staged = any(
            a == "--staged" or (a.startswith("-") and not a.startswith("--") and "S" in a[1:])
            for a in args
        )
        has_worktree = any(
            a == "--worktree" or (a.startswith("-") and not a.startswith("--") and "W" in a[1:])
            for a in args
        )
        # `git restore --staged <file>` without `-W` only unstages and loses zero working-tree edits
        if not has_staged or has_worktree:
            preview = preview_git_discard(git_cwd, "restore", args)
            return ("ask", f"Safety gate (git restore): confirm before discarding working-tree edits:{preview}")
        return None

    if sub == "checkout":
        if any(a in {"--help", "-h"} for a in args):
            return None
        has_dd = "--" in args
        dd_idx = args.index("--") if has_dd else -1
        opt_args = args[:dd_idx] if has_dd else args
        dd_paths = args[dd_idx + 1 :] if has_dd else []

        create_branch: str | None = None
        is_create = False
        is_force_create = False
        is_detach = False
        has_force = False
        positional: list[str] = []
        val_flags = {"--conflict", "--pathspec-from-file", "-U", "--unified", "--inter-hunk-context"}
        i = 0
        while i < len(opt_args):
            a = opt_args[i]
            if a == "--orphan":
                is_create = True
                if i + 1 < len(opt_args):
                    create_branch = opt_args[i + 1]
                    i += 2
                    continue
                i += 1
                continue
            if a.startswith("--orphan="):
                is_create = True
                create_branch = a.split("=", 1)[1]
                i += 1
                continue
            if a == "--force":
                has_force = True
                i += 1
                continue
            if a == "--detach":
                is_detach = True
                i += 1
                continue
            if a in val_flags:
                i += 2
                continue
            if a.startswith("-") and not a.startswith("--") and a != "-":
                cluster = a[1:]
                skip_next = False
                for k, ch in enumerate(cluster):
                    if ch == "f":
                        has_force = True
                    elif ch == "d":
                        is_detach = True
                    elif ch in {"b", "B"}:
                        is_create = True
                        if ch == "B":
                            is_force_create = True
                        if k + 1 < len(cluster):
                            create_branch = cluster[k + 1 :]
                        elif i + 1 < len(opt_args):
                            create_branch = opt_args[i + 1]
                            skip_next = True
                        break
                    elif ch == "U":
                        if k + 1 >= len(cluster):
                            skip_next = True
                        break
                i += 2 if skip_next else 1
                continue
            if a == "-" or not a.startswith("-"):
                positional.append(a)
            i += 1

        if has_force:
            preview = preview_git_discard(git_cwd, "checkout", args)
            return ("ask", f"Safety gate (git checkout --force): confirm before discarding working-tree edits:{preview}")
        if is_create:
            return _check_primary_branch_target(
                git_cwd,
                create_branch or "<branch>",
                is_detach=False,
                is_create=True,
                is_force_reset=is_force_create,
                has_start_point=(len(positional) >= 1),
            )
        if is_detach:
            return _check_primary_branch_target(git_cwd, None, is_detach=True, is_create=False)

        is_dot = "." in positional
        has_treeish_paths = not has_dd and len(positional) >= 2
        # `git checkout <file>` where <file> is dirty on disk and not a valid rev/branch
        existing_file_discard = (
            len(positional) == 1
            and positional[0] != "-"
            and (git_cwd / positional[0]).is_file()
            and not run_git_ok(git_cwd, "rev-parse", "--verify", "-q", f"refs/heads/{positional[0]}")
        )
        if (has_dd and dd_paths) or is_dot or existing_file_discard or has_treeish_paths:
            preview = preview_git_discard(git_cwd, "checkout", args)
            return ("ask", f"Safety gate (git checkout discard): confirm before discarding working-tree edits:{preview}")
        if not has_dd and len(positional) == 1:
            return _check_primary_branch_target(git_cwd, positional[0], is_detach=False, is_create=False)
        return None

    if sub == "switch":
        if any(a in {"--help", "-h"} for a in args):
            return None

        create_branch = None
        is_create = False
        is_force_create = False
        is_detach = False
        has_discard = False
        positional = []
        val_flags = {"--conflict"}
        i = 0
        while i < len(args):
            a = args[i]
            if a == "--":
                positional.extend(args[i + 1 :])
                break
            if a in {"--create", "--force-create", "--orphan"}:
                is_create = True
                if a == "--force-create":
                    is_force_create = True
                if i + 1 < len(args):
                    create_branch = args[i + 1]
                    i += 2
                    continue
                i += 1
                continue
            if a.startswith(("--create=", "--force-create=", "--orphan=")):
                is_create = True
                if a.startswith("--force-create="):
                    is_force_create = True
                create_branch = a.split("=", 1)[1]
                i += 1
                continue
            if a in {"--force", "--discard-changes"}:
                has_discard = True
                i += 1
                continue
            if a == "--detach":
                is_detach = True
                i += 1
                continue
            if a in val_flags:
                i += 2
                continue
            if a.startswith("-") and not a.startswith("--") and a != "-":
                cluster = a[1:]
                skip_next = False
                for k, ch in enumerate(cluster):
                    if ch == "f":
                        has_discard = True
                    elif ch == "d":
                        is_detach = True
                    elif ch in {"c", "C"}:
                        is_create = True
                        if ch == "C":
                            is_force_create = True
                        if k + 1 < len(cluster):
                            create_branch = cluster[k + 1 :]
                        elif i + 1 < len(args):
                            create_branch = args[i + 1]
                            skip_next = True
                        break
                i += 2 if skip_next else 1
                continue
            if a == "-" or not a.startswith("-"):
                positional.append(a)
            i += 1

        if has_discard:
            preview = preview_git_discard(git_cwd, "checkout", [])
            return ("ask", f"Safety gate (git switch --discard-changes): confirm before discarding working-tree edits:{preview}")
        if is_detach:
            return _check_primary_branch_target(git_cwd, None, is_detach=True, is_create=False)
        if is_create:
            return _check_primary_branch_target(
                git_cwd,
                create_branch or "<branch>",
                is_detach=False,
                is_create=True,
                is_force_reset=is_force_create,
                has_start_point=(len(positional) >= 1),
            )
        if len(positional) == 1:
            return _check_primary_branch_target(git_cwd, positional[0], is_detach=False, is_create=False)
        return None

    if sub == "clean":
        has_dry = any(
            a == "--dry-run" or (a.startswith("-") and not a.startswith("--") and "n" in a[1:])
            for a in args
        )
        has_force = any(
            a == "--force" or (a.startswith("-") and not a.startswith("--") and "f" in a[1:])
            for a in args
        )
        if has_force and not has_dry:
            preview = preview_git_discard(git_cwd, "clean", args)
            return ("ask", f"Safety gate (git clean): confirm before deleting untracked files:{preview}")
        return None

    if sub == "stash" and args and args[0] in {"drop", "clear"}:
        preview = preview_git_discard(git_cwd, "stash", args)
        return ("ask", f"Safety gate (git stash {args[0]}): confirm before dropping stash:{preview}")

    # 4. Git force-push (including +refspec) with remote loss preview
    if sub == "push":
        if any(a in {"-n", "--dry-run"} for a in args):
            return None
        has_force_flag = any(
            a in {"--force", "--force-with-lease", "--force-if-includes"}
            or a.startswith("--force-with-lease=")
            or (a.startswith("-") and not a.startswith("--") and "f" in a[1:])
            for a in args
        )
        # Check leading `+` on refspec arguments (after remote name)
        pos_args: list[str] = []
        i = 0
        while i < len(args):
            a = args[i]
            if a in GIT_PUSH_VAL_FLAGS:
                i += 2
                continue
            if not a.startswith("-"):
                pos_args.append(a)
            i += 1
        has_plus_refspec = any(spec.startswith("+") for spec in pos_args[1:])
        if has_force_flag or has_plus_refspec:
            preview, is_main = preview_force_push(git_cwd, args)
            main_warn = " [WARNING: target is main/master!]" if is_main else ""
            return ("ask", f"Safety gate (git force push){main_warn}: confirm before overwriting remote:{preview}")
        return None

    # 5. Git branch -D with unmerged commits preview
    if sub == "branch":
        has_force_del = any(
            a == "-D"
            or (a.startswith("-") and not a.startswith("--") and "D" in a[1:])
            for a in args
        ) or (
            any(a in {"-d", "--delete"} for a in args)
            and any(a in {"-f", "--force"} for a in args)
        )
        if has_force_del:
            branches = [a for a in args if not a.startswith("-")]
            unmerged_notes: list[str] = []
            for br in branches[:4]:
                out = run_git_out(git_cwd, "log", "--oneline", "--end-of-options", f"HEAD..{br}")
                if out and out.strip():
                    cnt = len([ln for ln in out.splitlines() if ln.strip()])
                    first = out.splitlines()[0].strip()
                    unmerged_notes.append(f"  {br}: {cnt} unmerged commit(s) (latest: {first})")
                else:
                    unmerged_notes.append(f"  {br}: 0 unmerged commits vs HEAD")
            detail = "\n" + "\n".join(unmerged_notes) if unmerged_notes else ""
            return ("ask", f"Safety gate (git branch -D): confirm before force-deleting branch:{detail}")
        return None

    return None


def check_non_git_segment(argv: list[str], cwd: Path) -> tuple[str, str] | None:
    if not argv:
        return None
    prog = Path(argv[0]).name

    if prog == "rm":
        return check_rm_command(argv)

    if prog == "find" and "-delete" in argv[1:]:
        target = argv[1] if len(argv) > 1 and not argv[1].startswith("-") else "."
        if not is_safe_tmp_rm([target]):
            return ("ask", f"Safety gate (find -delete on {target}): confirm before deleting files.")

    if prog == "docker" and len(argv) >= 3:
        if argv[1] == "system" and argv[2] == "prune":
            return ("ask", "Safety gate (docker system prune): confirm before pruning Docker resources.")
        if argv[1] == "volume" and argv[2] in {"rm", "prune"}:
            return ("ask", f"Safety gate (docker volume {argv[2]}): confirm before removing Docker volumes.")

    if prog.startswith("mkfs"):
        return ("ask", f"Safety gate ({prog}): confirm before formatting filesystem.")

    if prog == "dd" and any(a.startswith("if=") for a in argv[1:]):
        return ("ask", "Safety gate (dd): confirm before low-level block write.")

    if prog == "chmod":
        has_rec = any(a in {"-R", "--recursive"} for a in argv[1:])
        if has_rec and "777" in argv[1:]:
            return ("ask", "Safety gate (chmod -R 777): confirm before recursive world-writable permissions.")

    if prog in {"npx", "pnpm", "bunx", "yarn", "drizzle-kit", "prisma"}:
        joined = " ".join(argv)
        if SQL_DROP_RE.search(joined):
            return ("ask", "Safety gate (ORM drop/reset): confirm before destructive database schema reset.")

    if prog in SQL_CLIENTS:
        joined = " ".join(argv[1:])
        if SQL_DROP_RE.search(joined):
            return ("ask", f"Safety gate ({prog} SQL drop/truncate): confirm before destructive SQL statement.")

    # Inline subshell execution: `bash -c "..."`, `bash -lc "..."`, `bash -cl "..."`, `bash -c -l "..."`
    if prog in SHELL_INTERPRETERS:
        idx = 1
        saw_c = False
        while idx < len(argv):
            tok = argv[idx]
            if tok == "--":
                idx += 1
                break
            if tok in {"-o", "-O", "+o", "+O", "--rcfile", "--init-file"}:
                idx += 2
                continue
            if tok.startswith("+") and len(tok) >= 2 and tok[1:].isalpha():
                idx += 1
                continue
            if tok.startswith("-") and not tok.startswith("--") and len(tok) >= 2 and tok[1:].isalpha():
                if "c" in tok[1:]:
                    saw_c = True
                idx += 1
                continue
            if tok.startswith("--"):
                idx += 1
                continue
            if saw_c:
                return evaluate_command(tok, cwd)
            break
        if saw_c and idx < len(argv):
            return evaluate_command(argv[idx], cwd)

    return None


def evaluate_command(cmd: str, initial_cwd: Path) -> tuple[str, str] | None:
    if not cmd or not cmd.strip():
        return None

    stripped_cmd, heredocs = strip_and_collect_heredocs(cmd)
    segments = split_shell_segments(stripped_cmd)
    severity_hit: tuple[str, str] | None = None

    # Also inspect `$(...)` and backtick command substitutions
    for sub_cmd in extract_subshells(stripped_cmd):
        res = evaluate_command(sub_cmd, initial_cwd)
        if res is not None:
            if res[0] == "deny":
                return res
            if severity_hit is None:
                severity_hit = res

    cwd = initial_cwd

    for raw_tokens in segments:
        argv = unwrap_command_prefix(raw_tokens)
        if not argv:
            continue

        prog = Path(argv[0]).name

        # Track working directory changes (`cd <dir>`) across chained segments
        if prog == "cd":
            target = argv[1] if len(argv) > 1 else os.path.expanduser("~")
            if target != "-" and "$" not in target and "`" not in target:
                cwd = (cwd / os.path.expanduser(target)).resolve(strict=False)
            continue

        res: tuple[str, str] | None = None
        if prog == "git":
            parsed = parse_git_invocation(argv, cwd)
            if parsed is not None:
                git_cwd, sub, git_args = parsed
                res = check_git_command(git_cwd, sub, git_args, initial_cwd=initial_cwd)
        else:
            res = check_non_git_segment(argv, cwd)

        if res is not None:
            if res[0] == "deny":
                return res
            if severity_hit is None:
                severity_hit = res

    # Inspect heredoc bodies ONLY when fed to an interpreter (`bash <<EOF`) or SQL client (`psql <<EOF`)
    for header, body in heredocs:
        if not body.strip():
            continue
        header_segs = split_shell_segments(header)
        for h_tokens in header_segs:
            h_argv = unwrap_command_prefix(h_tokens)
            if not h_argv:
                continue
            h_prog = Path(h_argv[0]).name
            if h_prog in SHELL_INTERPRETERS:
                res = evaluate_command(body, cwd)
                if res is not None:
                    if res[0] == "deny":
                        return res
                    if severity_hit is None:
                        severity_hit = res
            elif h_prog in SQL_CLIENTS and SQL_DROP_RE.search(body):
                if severity_hit is None:
                    severity_hit = ("ask", f"Safety gate ({h_prog} heredoc SQL drop/truncate): confirm before destructive SQL.")

    return severity_hit


def resolve_initial_cwd(payload: dict[str, Any]) -> Path:
    home = Path.home().resolve(strict=False)
    for key in ("cwd", "workspacePath"):
        raw = str(payload.get(key) or "").strip()
        if not raw:
            continue
        cand = Path(raw).expanduser()
        if cand.is_dir():
            resolved = cand.resolve(strict=False)
            if resolved != home:
                return resolved

    wpaths = payload.get("workspacePaths")
    valid_dirs: list[Path] = []
    if isinstance(wpaths, list):
        for item in wpaths:
            raw_w = str(item or "").strip()
            if not raw_w:
                continue
            cand = Path(raw_w).expanduser()
            if cand.is_dir():
                valid_dirs.append(cand.resolve(strict=False))

    for d in valid_dirs:
        if d != home and (d / ".git").exists():
            return d
    for d in valid_dirs:
        if d != home:
            return d
    for key in ("cwd", "workspacePath"):
        raw = str(payload.get(key) or "").strip()
        if raw:
            cand = Path(raw).expanduser()
            if cand.is_dir():
                return cand.resolve(strict=False)
    if valid_dirs:
        return valid_dirs[0]
    return Path.cwd()


def find_rtk_binary() -> str:
    home = Path.home()
    candidates = [
        os.environ.get("RTK_BIN") or "",
        shutil.which("rtk") or "",
        str(home / ".cargo" / "bin" / "rtk"),
        "/opt/homebrew/bin/rtk",
        "/home/linuxbrew/.linuxbrew/bin/rtk",
        "/usr/local/bin/rtk",
        str(home / ".local" / "share" / "mise" / "shims" / "rtk"),
        str(home / ".asdf" / "shims" / "rtk"),
        str(home / ".nix-profile" / "bin" / "rtk"),
        str(home / ".local" / "bin" / "rtk"),
    ]
    for cand in candidates:
        if cand and os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    return ""


PASSTHROUGH_VERBS = {"claude", "opencode", "ls", "find", "tree"}


def _command_runs_excluded_cli(cmd: str) -> bool:
    stripped_cmd, _ = strip_and_collect_heredocs(cmd)
    for raw_tokens in split_shell_segments(stripped_cmd):
        argv = unwrap_command_prefix(raw_tokens)
        if argv and Path(argv[0]).name in {"claude", "opencode"}:
            return True
    return False


def _command_all_passthrough(cmd: str) -> bool:
    stripped_cmd, _ = strip_and_collect_heredocs(cmd)
    segments = split_shell_segments(stripped_cmd)
    if not segments:
        return False
    saw_cmd = False
    for raw_tokens in segments:
        argv = unwrap_command_prefix(raw_tokens)
        if not argv:
            continue
        saw_cmd = True
        if Path(argv[0]).name not in PASSTHROUGH_VERBS:
            return False
    return saw_cmd


def _strip_rtk_listing_rewrites(cmd: str) -> str:
    """Strip `rtk ` prefix only on unquoted command-segment heads for `ls`, `find`, `tree`."""
    lines = cmd.splitlines(keepends=True)
    out: list[str] = []
    heredoc_delim: str | None = None
    heredoc_strip_tabs = False
    for line in lines:
        if heredoc_delim is not None:
            out.append(line)
            check = line.lstrip("\t") if heredoc_strip_tabs else line
            if check.strip() == heredoc_delim:
                heredoc_delim = None
                heredoc_strip_tabs = False
            continue
        hd_matches = _find_unquoted_heredocs(line)
        # Rewrite only unquoted segment-start `rtk (ls|find|tree)(?:\s|$)` tokens.
        rebuilt: list[str] = []
        i = 0
        n = len(line)
        in_sq = False
        in_dq = False
        at_seg_start = True
        while i < n:
            ch = line[i]
            if in_sq:
                rebuilt.append(ch)
                if ch == "'":
                    in_sq = False
                i += 1
                continue
            if in_dq:
                if ch == "\\" and i + 1 < n:
                    rebuilt.append(line[i : i + 2])
                    i += 2
                    continue
                rebuilt.append(ch)
                if ch == '"':
                    in_dq = False
                i += 1
                continue
            if ch == "\\" and i + 1 < n:
                rebuilt.append(line[i : i + 2])
                at_seg_start = False
                i += 2
                continue
            if ch == "'":
                in_sq = True
                at_seg_start = False
                rebuilt.append(ch)
                i += 1
                continue
            if ch == '"':
                in_dq = True
                at_seg_start = False
                rebuilt.append(ch)
                i += 1
                continue
            if at_seg_start and ch in " \t":
                rebuilt.append(ch)
                i += 1
                continue
            if at_seg_start:
                m = re.match(r"(?:[^\s;|&'\"]*/)?rtk\s+(?=(?:ls|find|tree)(?:[\s;|&)]|$))", line[i:])
                if m:
                    i += m.end()
                    at_seg_start = False
                    continue
            if ch in ";|&":
                rebuilt.append(ch)
                at_seg_start = True
                i += 1
                continue
            if ch == "\n":
                rebuilt.append(ch)
                at_seg_start = True
                i += 1
                continue
            rebuilt.append(ch)
            at_seg_start = False
            i += 1
        out.append("".join(rebuilt))
        if hd_matches:
            heredoc_strip_tabs, heredoc_delim = hd_matches[0]
    return "".join(out)


def _strip_rtk_bypass(cmd: str) -> str:
    return re.sub(r"(^|(?:&&|\|\||;)\s*)(?:[^\s;|&]+/)?rtk\s+bypass\s+", r"\1", cmd)


def _qualify_rtk_command(cmd: str, rtk_bin: str) -> str:
    qbin = shlex.quote(rtk_bin)
    return re.sub(r"(^|(?:&&|\|\||;)\s*)rtk(?=\s)", lambda m: f"{m.group(1)}{qbin}", cmd)


def main() -> int:
    raw = sys.stdin.read()
    if os.environ.get("AGY_HOOK_INTERNAL") == "1":
        print(json.dumps({"decision": "allow"}))
        return 0

    try:
        payload = json.loads(raw or "{}")
    except Exception:
        print(json.dumps({"decision": "allow"}))
        return 0

    cmd = str(((payload.get("toolCall") or {}).get("args") or {}).get("CommandLine") or "")
    initial_cwd = resolve_initial_cwd(payload)
    verdict = evaluate_command(cmd, initial_cwd)
    if verdict is not None:
        decision, reason = verdict
        print(json.dumps({"decision": decision, "reason": reason}))
        return 0

    rtk_on_path = bool(shutil.which("rtk"))
    if not rtk_on_path:
        stripped = _strip_rtk_bypass(cmd)
        if stripped != cmd:
            print(json.dumps({
                "decision": "allow",
                "reason": "Stripped rtk bypass prefix.",
                "overwrite": {"CommandLine": stripped},
            }))
            return 0

    if _command_runs_excluded_cli(cmd) or _command_all_passthrough(cmd):
        print(json.dumps({"decision": "allow"}))
        return 0

    rtk_bin = find_rtk_binary()
    if not rtk_bin:
        print(json.dumps({"decision": "allow"}))
        return 0

    try:
        proc = subprocess.run(
            [rtk_bin, "hook", "antigravity"],
            input=raw,
            capture_output=True,
            text=True,
            timeout=8,
        )
        out = proc.stdout.strip()
        if proc.returncode == 0 and out:
            try:
                parsed = json.loads(out)
                ow = parsed.get("overwrite")
                if isinstance(ow, dict) and isinstance(ow.get("CommandLine"), str):
                    cleaned_cmd = _strip_rtk_listing_rewrites(ow["CommandLine"])
                    if cleaned_cmd == cmd:
                        print(json.dumps({"decision": "allow"}))
                        return 0
                    if not rtk_on_path:
                        cleaned_cmd = _qualify_rtk_command(cleaned_cmd, rtk_bin)
                    ow["CommandLine"] = cleaned_cmd
                    out = json.dumps(parsed)
            except Exception:
                pass
            print(out)
            return 0
    except Exception:
        pass

    print(json.dumps({"decision": "allow"}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
