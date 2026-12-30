---
title: Match DMS M3 containers against live OSC/Ghostty accents and preserve semantic primary for reload gating
category: logic-errors
module: crates/agy-tui/src/widgets/dms_theme.rs
tags: [agy-tui, dms, ghostty, theme, osc, hot-reload, xdg-cache]
problem_type: theme-resolution-and-reload-gating
date: 2026-12-31
---

# Match DMS M3 containers against live OSC/Ghostty accents and preserve semantic primary for reload gating

## Problem

`agy-tui` rendered a stale purple palette instead of the user's active blue-slate Ghostty/desktop theme, and its two-second hot-reload watcher silently stopped updating when semantic `primary` differed from `dank16.color6` or when Ghostty's theme file changed.

## Symptoms

- An orphaned `$XDG_STATE_HOME/dms/dms-colors.json` (`#141218` surface, `#d0bcff` primary) overrode both `~/.cache/dms/dms-colors.json` and `~/.config/ghostty/themes/dankcolors` (`#0c0e12` surface, `#98bcfc` primary).
- `theme_fingerprint_from_paths` returned early after checking `dms_paths`, ignoring newer Ghostty config/theme updates.
- After adding OSC enrichment, overwriting `dms.primary` with `osc.ansi[6]` and comparing `osc.ansi[6]` against `disk_palette.accent_primary` turned `follow_disk_theme` to `false` whenever `dms.primary != dank16.color6` (or when an unrelated newer Ghostty config shadowed DMS in a non-Ghostty terminal).
- Partial `ghostty/config` files specifying only `background` and `foreground` (without `palette = 1..6`) were discarded instead of filling ANSI accents.

## What Didn't Work

- Picking the newest file across DMS paths including `$XDG_STATE_HOME/dms/dms-colors.json` unconditionally ahead of Ghostty.
- Comparing only background RGB distance (`<= 3`) to match DMS M3 containers (two unrelated near-black themes such as `#0b0c0f` and `#0c0e12` collide).
- Comparing `osc.ansi[6]` against `UiPalette.accent_primary` (`dms.primary`) to gate live reloads.

## Solution

In `crates/agy-tui/src/widgets/dms_theme.rs` (wired through `theme.rs` and `main.rs`):

1. Drop `$XDG_STATE_HOME/dms/dms-colors.json` from `default_theme_candidate_paths()`; `dux-shell` (`dms`) writes `$XDG_CACHE_HOME/dms/dms-colors.json`.
2. Resolve `$XDG_CONFIG_HOME/ghostty/config` (`theme = dark:X,light:Y`, user/system theme dirs, inline overrides, `..`/NUL rejection, `is_protected_attachment_path` + `read_theme_file_bounded`), filling missing ANSI `1..=6` accents via `fill_missing_ansi_accents` while keeping raw un-filled ANSI slots for matching.
3. Match DMS M3 containers via `dms_matches_palette`, checking `surface`, `ansi[6]` (`color6`), and `ansi[4]` (`color4`) within `<= 3` per channel.
4. Preserve `dms.primary` and `dms.secondary` inside `dms_input_from_osc` when `dms_matches_palette` succeeds, and expose `resolve_initial_live_palette` so `main.rs` gates `theme_tick` reloads by checking `dms_matches_palette` against the winning disk source (`resolve_disk_dms_input`).
5. Track mtimes across all DMS files, `ghostty/config`, resolved dark+light Ghostty themes, and `dankcolors` as a sorted, deduplicated `Option<Vec<(PathBuf, u128)>>` in `live_theme_fingerprint`.

## Why This Works

- Removing the obsolete XDG state path stops orphaned files from hijacking active cache/Ghostty themes.
- Checking `bg` plus `color6` and `color4` separates distinct near-black themes while preserving exact M3 container tokens when DMS and the terminal agree.
- Keeping `dms.primary`/`dms.secondary` on match ensures startup rendering and subsequent `theme_tick` reloads agree even when `dms.primary != dank16.color6`.
- Comparing `osc` directly against `resolve_disk_dms_input` prevents an unrelated newer Ghostty config from clobbering or falsely gating a matching terminal palette.

## Prevention

- Test `dms_input_from_osc` with split `primary != color6`, near-black mismatched themes, stale purple DMS JSON, and dual-mode JSON with a light-mode OSC reply.
- Test Ghostty `config` conditionals, inline overrides, partial `bg + fg` configs, `..` traversal rejection, and fingerprint edits/deletions across DMS and Ghostty files.

## References

0
