---
title: Enforce Lexical and Symlink Secret-Path Guards Before Filesystem Stat or Directory Reads
category: logic-errors
module: pi/extensions/chat-media/attachments.ts
tags: [security, symlinks, attachments, secret-paths, realpath, chat-media, pi-extensions]
problem_type: logic-error
date: 2026-12-22
---

# Enforce Lexical and Symlink Secret-Path Guards Before Filesystem Stat or Directory Reads

## Problem

Drag-and-drop path parsing and recent-screenshot scanning must never read, list, stat-scan, or attach blocked paths (`~/Downloads`, `~/.ssh`, `.env*`, `credentials/`, keys). Initial checks left symlink bypasses and a `statSync`-before-`realpathSync` ordering bug.

## Symptoms

- In `parseDroppedPaths`, calling `isFileFn(abs)` (`statSync`) inside the unescaped-lines pre-check and before `isProtectedMediaPath(abs)` allowed symlinks pointing into `~/Downloads` or `~/.ssh` to be `statSync`-ed before rejection.
- In `findRecentScreenshots`, checking only lexical `isProtectedPathString(dir)` before `readdirSync(dir)` allowed a symlinked `~/Pictures -> ~/Downloads` to list blocked directory contents.
- `BLOCKED_PATH_SEGMENTS` missed `"credentials"` and `".env"` directory segments, `/^\.env($|\.)/` missed `.envrc` and `.env-prod`, and malformed `file://` URIs fell back to raw normalized strings instead of failing closed.

## What Didn't Work

- Guarding only the second token-validation loop inside `parseDroppedPaths` failed the symlink regression test because the earlier `singleLineValid` check still invoked `isFileFn(abs)` first.

## Solution

- Check lexical `isProtectedPathString` first (never touching blocked directories), then run `isProtectedMediaPath` (`realpathSync` + `isProtectedPathString`) before `isFileFn(abs)` in both `singleLineValid` and the per-token loop in `parseDroppedPaths`.
- In `findRecentScreenshots`, resolve `realpathSync(dir)` and verify `!isProtectedPathString(realDir, homeDir)` before calling `readdirSync(realDir)`.
- Include `".env"` and `"credentials"` in `BLOCKED_PATH_SEGMENTS`, match `/^\.env($|[._-]|rc$)/` (exempting `.env.example`, `.env.sample`, `.env.template`), fold case on `darwin`/`win32`, and return `""` from `normalizeCandidatePath` on invalid `file://` URIs so `isProtectedMediaPath` fails closed.
- Use `fileURLToPath` in `resolveLocalImageTarget`, and check `statSync(filePath).size <= MAX_IMAGE_ATTACHMENT_BYTES` and MIME detection before `readFileSync`.

## Why This Works

Every filesystem probe (`statSync`, `readdirSync`, `readFileSync`) is gated behind both lexical and resolved-target checks, blocking direct paths, relative paths, `file://` URIs, and symlink indirections without touching blocked directories.

## Prevention

- Keep regression tests asserting `isFileFn` is never invoked for either direct protected paths (`~/Downloads/...`) or symlinks pointing into blocked directories.
- Test symlinked `~/Pictures -> ~/Downloads` against `findRecentScreenshots` and confirm an empty result.

## References

0
