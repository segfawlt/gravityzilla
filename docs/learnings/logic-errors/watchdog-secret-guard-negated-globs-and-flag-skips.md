---
title: Watchdog Secret Guard Must Exempt Negated Globs Without Unconditional Flag Skips
category: logic-errors
module: bin/agy-watch
tags: [watchdog, secret-guard, pre-tool-hook, glob, find, security]
problem_type: logic-error
date: 2026-12-26
---

# Watchdog Secret Guard Must Exempt Negated Globs Without Unconditional Flag Skips

## Problem

Scanning shell arguments blindly in `_check_shell_secret_guard` false-blocked safe exclusion filters (`find -not -name '.env*'`, `rg --glob '!*.pem'`). Adding an unconditional `skip_flags` set to fix those exclusions created a bypass when flags meant something else on other tools.

## Symptoms

- Routine listing commands using `-not -name '.env*'` or `--glob '!*.pem'` were denied by Watchdog, causing 31 secret-guard blocks across 675 transcripts.
- A naive `skip_flags` entry containing `-E`, `--exclude-from`, and `--ignore-file` skipped the operand after `cat -E ~/.ssh/id_rsa`, `python3 -E .env`, and `rg --ignore-file .env foo`.

## What Didn't Work

- Token-by-token scanning without flag context cannot distinguish reading `.env*` from excluding `.env*`.
- Treating `-E`, `--exclude-from`, and `--ignore-file` as safe-to-skip flags across all verbs allows reading or executing protected files.

## Solution

- Exempt glob/pattern values only when they are negated exclusions: `!`-prefixed `Includes`/`Pattern`/`glob` values in file tools, `!`-prefixed `--glob`/`-g`/`--iglob` values in `rg`, and `find` operands preceded by `("-not" | "!", "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-regex" | "-iregex")`.
- Restrict `skip_flags` to pattern-only flags (`--exclude`, `--exclude-dir`, `--ignore`), and include `-E` only when `verb in {"fd", "fdfind"}`.
- Never skip `--exclude-from` or `--ignore-file`, because those flags actually open and read the path passed to them.

## Why This Works

Safe exclusions never open the named secret file, whereas positive patterns and `*-from` / `*-file` flags do. Scoping `-E` strictly to `fd` avoids clobbering boolean `-E` flags on `cat` and `python3`.

## Prevention

- Keep regression assertions in `config/plugins/watchdog/tests/test_watchdog.py` (`test_17`) proving `find . -not -name '.env*'`, `find . ! -name '*.pem'`, `rg foo --glob '!*.env*' --glob '!*.pem'`, and `grep -rn foo --exclude='*.pem'` return `allow`, while `find . -name '.env*'`, `rg foo --glob '*.env*'`, `cat -E ~/.ssh/id_rsa`, `python3 -E .env`, and `rg --ignore-file .env foo` return `deny`.

## References

0
