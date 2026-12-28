---
title: Biome vcs.useIgnoreFile skips local files listed in .git/info/exclude
category: platform-issues
module: biome.json
tags: [biome, git, info-exclude, untracked, tooling, local-only]
problem_type: tooling-workaround
date: 2026-12-29
---

# Biome `vcs.useIgnoreFile` Skips Local Files Listed in `.git/info/exclude`

## Context

To keep the Pi package (`pi/`) and Node tooling (`package.json`, `package-lock.json`, `biome.json`, `tsconfig.json`, `.npmrc`, `node_modules/`) working locally while staying absent from `origin/main`, those paths are excluded locally in `.git/info/exclude`.

## Guidance

Set `"vcs.useIgnoreFile": false` in both local Biome configs when linting files ignored via `.git/info/exclude`:

- `biome.json` — set `"useIgnoreFile": false` and explicitly add `"!!**/.worktrees"` and `"!!**/target"` under `files.includes`.
- `pi/pi-antigravity-cli-acp/biome.json` — set `"useIgnoreFile": false`.

Preserve tab indentation and omit trailing commas in both JSON files so `biome ci` still validates the config files cleanly.

## Why This Matters

As documented by `biome check --help`, `--vcs-use-ignore-file` applies patterns from `.gitignore` **and** Git's local `.git/info/exclude` (plus supported `.ignore` files). Leaving `"useIgnoreFile": true` causes Biome to silently skip every local-only Pi and Node config file once they are added to `.git/info/exclude`, breaking `npm run check`.

Turning `useIgnoreFile` off removes `.gitignore` filtering as well, so repository-specific build and worktree directories (`!!**/.worktrees`, `!!**/target`) must be excluded directly in `files.includes`.

## When to Apply

Apply whenever a repository keeps runnable tooling, source directories, or configs locally in `.git/info/exclude` and runs Biome against them. Do not disable `useIgnoreFile` in shared tracked repositories where `.gitignore` is the sole ignore source and tracked files are linted normally.

## Verification

After applying the setting in this checkout, `npm run check` validated `93` files in the root config and `66` files in `pi/pi-antigravity-cli-acp` with zero errors (only pre-existing deprecation info messages for the `recommended` field and schema version `2.3.5`).

## References

0
