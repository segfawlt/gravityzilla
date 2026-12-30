---
title: DiskCache stat_fingerprint omits Unix inode and collides on equal-length atomic flips
category: logic-errors
module: crates/agy-hub/src/store/disk_cache.rs
tags: [agy-hub, disk-cache, fingerprint, inode, atomic-rename, margin, concurrency]
problem_type: logic-error
date: 2026-12-31
---

# `DiskCache::stat_fingerprint` Omits Unix Inode and Collides on Equal-Length Atomic Flips

## Problem

`DiskCache::stat_fingerprint` keyed cached Margin telemetry solely by `(mtime_ns, meta.len())`.

## Symptoms

When an atomic temp-file rename swapped two sessions' equal-length JSON fields (for example, flipping `sessions[A].enabled` and `sessions[B].enabled` between `true` and `false` within the same filesystem timestamp tick), both `mtime_ns` and file byte length matched the previous entry. `DiskCache` served stale `MarginSummary` data for up to `DEFAULT_DISK_CACHE_TTL` (5 seconds).

## What Didn't Work

Relying only on `meta.len()` and `meta.modified()` cannot distinguish two different files replaced atomically via `rename()` inside one filesystem timestamp quantum when total byte length stays identical.

## Solution

Include the Unix inode number (`std::os::unix::fs::MetadataExt::ino()`) in `stat_fingerprint`, changing `MarginFingerprint` and `CatalogFingerprint` entries from `Option<(u128, u64)>` to `Option<(u128, u64, u64)>` (`0` on non-Unix targets).

## Why This Works

Atomic temp-file writes allocate a fresh file before replacing the target path via `rename()`. Adding the inode catches equal-length replacements even when `mtime_ns` does not advance.

## Prevention

Include inode identity in any filesystem-stat cache fingerprint that monitors atomically replaced JSON or config files, and test equal-length back-to-back flips rather than only size-changing edits.

## References

0
