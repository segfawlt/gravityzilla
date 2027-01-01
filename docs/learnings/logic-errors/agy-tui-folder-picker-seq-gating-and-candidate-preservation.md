---
title: Bump folder preview_seq on cache hits and preserve discovered candidates across queries
category: logic-errors
module: crates/agy-tui/src/reduce/server.rs
tags: [agy-tui, folder-picker, concurrency, caching, sequence-gating, search]
problem_type: logic-error
date: 2027-01-02
---

# Bump Folder `preview_seq` on Cache Hits and Preserve Discovered Candidates Across Queries

## Problem

Two state-ordering bugs affected the TUI folder picker (`FolderPicker`):

1. Rapid `h`/`j`/`k`/`l` navigation triggers asynchronous `BrowseFolders` (`preview_only=false` and `preview_only=true`) fetches. If a cursor move hits `preview_cache` without advancing `preview_seq`, an older in-flight `preview_only` response for the previously highlighted row still carries `seq == fp.preview_seq` and overwrites the newer cached preview.
2. `apply_folders_result` unconditionally replaced `fp.candidates` with the response of every `FetchFolders` call, including filtered queries. Pressing `Esc` to clear the search query then restored the filtered subset instead of the originally discovered project folders.

## Symptoms

- Moving from an uncached directory `A` to a cached directory `B` briefly showed `B`'s preview and then reverted to `A`'s preview once `A`'s delayed response arrived.
- Typing a filter query in the **Projects** tab and pressing `Esc` failed to restore the full list of discovered project directories.

## What Didn't Work

Checking only whether `seq >= fp.preview_seq` on cache misses left cache hits vulnerable to late-arriving responses from earlier misses. Keeping a single `fp.candidates` slice for both discovered results and filtered query responses conflated baseline state with transient search state.

## Solution

- In `sync_or_fetch_browse_preview`, `navigate_browse_dir`, and `apply_browse_folders_result` (`crates/agy-tui/src/input/modals.rs` and `crates/agy-tui/src/reduce/server.rs`), always allocate a fresh monotonic `pseq = app.next_folder_browse_seq()` and assign `fp.preview_seq = pseq` on every cursor change, navigation, or cache hit so older in-flight responses are strictly `< fp.preview_seq` and dropped.
- Add `apply_folders_result_for_query(app, query, candidates)` in `crates/agy-tui/src/reduce/server.rs`, overwriting `fp.candidates` only when `query` is empty/whitespace or `fp.candidates` is empty; non-empty query responses update only `fp.filtered`. Pass `query.as_deref()` from `main.rs`.

## Why This Works

Monotonic sequence numbers turn every cache hit into an explicit cancellation token for prior in-flight requests without needing per-request abort handles. Separating baseline `fp.candidates` from query-scoped `fp.filtered` ensures clearing the query always restores the full discovered project list.

## Prevention

`yazi_folder_picker_browse_cursor_memory_stale_seq_render_mouse_and_home_guard` in `crates/agy-tui/src/app_tests.rs` verifies both invariants:

- Out-of-order `browse_seq` and `preview_seq` responses leave `browse_dir` and `active_preview` unchanged.
- Receiving a filtered response for query `"a"` updates `fp.filtered` (`len == 1`) while keeping `fp.candidates` (`len == 2`), and pressing `Esc` restores both rows.

## References

0
