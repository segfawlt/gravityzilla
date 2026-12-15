---
title: Shell mutation classifiers and git --no-optional-locks flag ordering
category: logic-errors
module: bin/agy-compound, bin/agy-watch
tags: [shell-parsing, regex, redirects, git-flags, stop-hook, pre-tool-hook]
problem_type: logic-error
date: 2026-11-19
---

# Shell Mutation Classifiers and `git --no-optional-locks` Flag Ordering

## Problem

1. `is_mutating_command()` in `bin/agy-compound` misclassified read-only commands containing `2>/dev/null`, inline `python3 -c '...'` scripts with `>=`/`>>`/`<<` bitshifts, and external variable-assigned paths (`LOG="$HOME/..."`, `TMP=$(mktemp -d)`) as repo mutations, while missing real in-repo `sed -i` commands on relative paths such as `config/GEMINI.md`.
2. Calling `git -C <dir> diff --cached --name-only --no-optional-locks` in `bin/agy-watch` failed with exit code `129` (`usage: git diff ...`).

## Symptoms

- `find <repo>/docs -maxdepth 3 2>/dev/null` triggered `<compound-check>` Stop bounces on read-only turns.
- Multiline `python3 -c '...'` inspection commands in `transcript_full.jsonl` triggered Stop bounces (~40% false positives) when containing `>=`, `>> 5`, or `1 << 21`.
- `LOG=/home/.../scratch/x.log\nrm -f "$LOG"\ncmd > "$LOG"` and `TMP=$(mktemp -d) && rm -rf "$TMP"` bounced because quoted `$LOG` collapsed to `QUOTED` before path scoping.
- `sed -i 's/a/b/' config/GEMINI.md` returned `False` in `is_mutating_command()`.
- `git diff` rejected `--no-optional-locks` as an unknown subcommand flag, whereas `git status --no-optional-locks` silently accepted it.

## What Didn't Work

- Matching `(?<![-=<&\d])[12]?>>?\s*[^\s&>]+` without excluding `/dev/*`, `/tmp/*`, and `(?!=)` caught `2>/dev/null`, `/tmp` redirects, and `>=`.
- Falling back to `s.strip('"').strip("'")` in `_unwrap_arg_str()` stripped the closing `'` from raw multiline `python3 -c '...'` commands in `transcript_full.jsonl`, breaking `-c '...'` stripping.
- Running the heredoc regex (`<<\w+`) before `-c` inline-script stripping caused bitshifts (`1 << 21`) inside inline Python scripts to match as heredocs and consume the closing quote.
- Replacing all `"..."` with `QUOTED` before extracting redirect targets and variable-expanded paths erased external path provenance in `> "$LOG"` and `rm -rf "$TMP"`.
- Running `re.findall(r"(?:/[^\s\"';&|)]+|~/[^\s\"';&|)]+)", seg)` against raw `seg` extracted `/a/b/'` from quoted `'s/a/b/'`; switching to `seg_unquoted` alone still extracted `/GEMINI.md` from `config/GEMINI.md` because the pattern lacked a left token boundary.

## Solution

1. In `bin/agy-compound`, strip `(?:[12]|&)?>>?\s*/dev/(?:null|stdout|stderr)\b`, exclude `/dev/` and `/tmp/` and add `(?!=)` in `SHELL_REDIRECT_TARGET_RE`, strip `-c`/`-e` inline code *before* heredocs (requiring `[A-Za-z_]\w*` delimiters), only unwrap matching single-quote pairs in `_unwrap_arg_str()`, expand shell variable assignments (`$VAR`/`$HOME`/`$(mktemp)`), preserve quoted redirect targets before masking non-redirect quotes, and scan `abs_paths` with a left token boundary while guarding relative tail targets (`cp /tmp/a repo_copy.txt`):
   ```python
   abs_paths = re.findall(r"(?:(?<=^)|(?<=[\s=\"']))(?:/[^\s\"';&|)]+|~/[^\s\"';&|)]+)", seg_exp)
   ```
2. In `bin/agy-watch`, pass `--no-optional-locks` as a top-level `git` option before `-C`:
   ```python
   ["git", "--no-optional-locks", "-C", git_dir, *args]
   ```

## Why This Works

Preserving outer quotes in `_unwrap_arg_str()` and stripping `-c`/`-e` bodies before heredocs prevents Python comparisons (`>=`) and bitshifts (`<<`/`>>`) from mimicking shell redirects or heredocs; expanding variable assignments before redirect/path scoping distinguishes external scratch logs from repo files; `(?:(?<=^)|(?<=[\s="']))` restricts `/...` matches to filesystem tokens rather than relative path tails; and `--no-optional-locks` is a top-level `git` binary option rather than a universal subcommand flag.

## Prevention

Keep unit tests in `test_watchdog.py` (`test_11_git_safety_guard_env_force_push_and_reset`) and `test_memory_fixes.py` (`test_compound_shell_parser_skips_inline_code_and_external_vars`) covering `2>/dev/null`, `/tmp/` redirects, multiline `python3 -c` with `>=`/`>>`/`<<`, `$LOG`/`mktemp` external vars, relative-path `sed -i` / `cp`, and `git diff --cached` with `.env` staged.

## References

1
