---
title: Preserve lexical symlink paths in folder browse previews and force-include hidden parents
category: logic-errors
module: crates/agy-hub/src/domain/folders.rs
tags: [agy-hub, folders, symlinks, caching, preview, dotfiles]
problem_type: logic-error
date: 2027-01-02
---

# Preserve Lexical Symlink Paths in Folder Browse Previews and Force-Include Hidden Parents

## Problem

When browsing directories via `GET /v1/folders/browse`, `list_browse_entries` emitted lexical child paths (such as `/Projects/alpha_link`) so stepping into a symlinked directory stayed anchored under the parent column. However, `build_dir_preview` and the `preview_only=true` branch of `browse_directory` canonicalized the target path before populating `preview.path`, `display_path`, and `name`. In addition, when standing inside a hidden directory like `~/.config` with `show_hidden = false`, the parent column omitted the current directory itself.

## Symptoms

- Highlighting a symlinked directory returned a `BrowseDirPreviewDto` whose `path` pointed at the resolved target (`/Projects/alpha`) instead of the browsed entry path (`/Projects/alpha_link`), missing `preview_cache` lookups keyed by `entry.path` and causing redundant `preview_only` refetches.
- Navigating into a dotfile directory (for example `~/.config`) with dotfiles hidden left the parent column without a highlighted row for the current directory.

## What Didn't Work

Canonicalizing every path inside `build_dir_preview` and `browse_directory(preview_only=true)` looked cleaner, but it silently broke key identity between `entries[i].path` and `preview.path` whenever symlinks were present.

## Solution

Split lexical identity from canonical filesystem inspection inside `crates/agy-hub/src/domain/folders.rs`:

- In `build_dir_preview`, compute `lex = normalize_lexical_path(target)` for `path`, `display_path`, and `name`, while using `norm = normalize_clean_path(target)` for `stats_map.get(&norm)`, `detect_project_markers(&norm)`, and `fs::read_dir(&norm)`.
- In `browse_directory`'s `preview_only` branch, keep `target = normalize_lexical_path(&requested)` instead of replacing it with `fs::canonicalize(&requested)`.
- In `list_browse_entries`, accept `force_include_name: Option<&str>` and pass `current_dir.file_name()` when listing `parent_entries` so the current directory stays visible even when `show_hidden` is `false`.

## Why This Works

The caller caches and matches previews by the entry path shown in the current column, while session statistics, project markers, and directory contents belong to the resolved target directory. Keeping both views distinct preserves cache hits and symlink display names without breaking marker or session enrichment. Force-including only `current_dir.file_name()` in `parent_entries` keeps the parent highlight coherent without exposing sibling dotfiles.

## Prevention

The unit test `browse_directory_handles_home_hidden_root_leaf_symlinks_errors_and_preview_only` in `crates/agy-hub/src/domain/folders.rs` asserts that:

- Previewing a symlinked directory with `preview_only=true` returns `preview.path == symlink_path` and `preview.name == "alpha_link"` while still listing the target's subdirectories and session stats.
- Browsing `~/.config` with `show_hidden=false` still includes `.config` in `parent_entries`.

## References

0
