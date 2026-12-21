---
title: Worker .mjs Imports of .ts Modules Fail Under node_modules and Biome Misresolves .d.mts
category: platform-issues
module: pi/extensions/session-mux/worktree-core.mjs
tags: [node, esm, type-stripping, node-modules, biome, d-mts, cleanup-worker, packaging]
problem_type: packaging-error
date: 2026-12-20
---

# Worker .mjs Imports of .ts Modules Fail Under node_modules and Biome Misresolves .d.mts

## Problem

`pi/extensions/session-mux/cleanup-worker.mjs` is spawned directly by `node` and initially imported `./worktree.ts`. That passed inside repo checkouts using Node type-stripping, but crashed in installed packages under `node_modules/@segfawlt/gravityzilla/`.

## Symptoms

- Running `cleanup-worker.mjs` from inside `node_modules/` threw `ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING` at startup before cleaning heartbeats, panes, session files, or auto-worktrees.
- Importing `isExistingDirectory` from `./folders.ts` inside `worktree.ts` also pulled `folders.ts -> progress.ts -> brain-worker-client.ts + cid.ts` into the standalone worker graph.
- Adding a sibling `worktree-core.d.mts` declaration file caused `biome ci` `lint/correctness/useImportExtensions` to fail and suggest `./worktree-core.mjs.mts`.

## What Didn't Work

- Importing `.ts` helpers directly from detached `.mjs` workers works only in local source checkouts and breaks once packed into a tarball and installed under `node_modules/`.
- Placing `// biome-ignore lint/correctness/useImportExtensions` above `export {` in a multi-line re-export block failed with `suppressions/unused` plus the original error; the comment must sit directly above the `from "./worktree-core.mjs";` line.

## Solution

1. Move runtime code shared by `.mjs` workers and `.ts` extensions into a pure-JS `worktree-core.mjs` importing only `node:*` built-ins (with a local 5-line `statSync(dir).isDirectory()` helper).
2. Add a sibling `worktree-core.d.mts` so `tsc --noEmit` stays strict under `NodeNext`, and re-export from `worktree.ts`.
3. Place `// biome-ignore lint/correctness/useImportExtensions: Biome misresolves sibling .d.mts as .mjs.mts` directly above the `import` line in `cleanup-worker.mjs` and directly above `} from "./worktree-core.mjs";` in `worktree.ts`.
4. Add a regression test copying `cleanup-worker.mjs` and `worktree-core.mjs` into `<tmp>/node_modules/pkg/` and executing the worker with `node`.

## Why This Works

Node allows native TypeScript stripping for user source paths, but disables it unconditionally under `node_modules/`. Pure `.mjs` worker dependency graphs stay runnable anywhere, while sibling `.d.mts` declarations preserve strict TypeScript checking for `.ts` callers.

## Prevention

- Never import `.ts` files from detached `.mjs` workers (`cleanup-worker.mjs`, `runner.mjs`, `brain-worker.mjs`).
- Whenever adding a worker-shared `.mjs` module, test spawning the copied worker from a temporary `node_modules/<pkg>/` directory.

## References

1
