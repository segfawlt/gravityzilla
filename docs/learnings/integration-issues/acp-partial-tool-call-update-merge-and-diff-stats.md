---
title: ACP Partial tool_call_update Merge, Read-Body Suppression, and Full-File Diff Counts
category: integration-issues
module: crates/agy-hub/src/providers/acp_worker.rs
tags: [acp, agy-hub, agy-tui, agy-protocol, tool-calls, diff, streaming]
problem_type: integration-issue
date: 2026-12-30
---

# ACP Partial `tool_call_update` Merge, Read-Body Suppression, and Full-File Diff Counts

## Problem

Stateless tool classification and slice replacement broke live and persisted tool rows in `agy-hub` and `agy-tui`. ACP streams follow an initial `tool_call` with partial `tool_call_update` patches, send full-file `oldText`/`newText` diff payloads inside `content[]`, and mix MCP and shell stdout with edit diffs.

## Symptoms

- Partial `tool_call_update` patches omitting `kind`, `title`, `locations`, or `rawInput` (or carrying `kind: "other"`) overwrote existing `"read"` or `"edit"` rows with `"execute"`/`"Ran"` and dropped targets and line ranges.
- Identity-less completion updates blanked `entry.busy_step` to `" "` inside `pumps.rs`.
- Two-step `read` completions leaked up to 2048 characters of file text into `ToolCallView.raw_output` and `MessageAppended` events when the follow-up patch omitted `kind`.
- Naive `oldText.lines().count()` / `newText.lines().count()` reported whole-file line counts instead of changed lines on ACP `content[].type == "diff"` blocks.
- Command output lines starting with `-` or `+` (such as `ls -la` permissions or bullet lists) were colored red or green as edit diffs.
- MCP tools with names containing `"read"` (such as `read_resource`) risked reclassification as `"read"`, dropping both `ToolName` extraction and `raw_output`.

## What Didn't Work

Skipping `raw_output` solely inside `classify_tool_call` when `kind == "read"` failed on 2-step updates because the completion patch had no `kind`. Checking only `patch.kind == "run"` inside `merge_update` failed once the fallback kind changed to `"execute"`. Treating `kind == "other"` or top-level `diff`/`oldText`/`newText` asymmetrically between `has_identity` and `classify_kind_and_verbs` also dropped diff previews.

## Solution

- Add `ToolCallView::merge_update` and `ToolCallView::with_fallbacks` in `crates/agy-protocol/src/session.rs` and use them in both `SessionTranscript::upsert_tool_call` (`crates/agy-hub/src/store/transcript_store.rs`) and `ReplicaStore` `BtwDelta` (`crates/agy-tui/src/state/replica.rs`).
- Treat empty `kind` and targetless `"run" | "execute"` patches as lacking identity when the existing row already has a target, and exclude `kind == "other"` without title, location, `rawInput`, or diff data from `has_identity`.
- Guard `patch.raw_output` inside `merge_update` so non-error `"read"` rows never store file bodies even when the body arrives on a partial follow-up patch.
- Keep `title` starting with `"MCP Tool "` or non-empty `/rawInput/ToolName` unconditionally classified as `("mcp", "Used", "Using")`, and pass `has_any_diff` (including top-level `diff`/`oldText`/`newText`) into `classify_kind_and_verbs`.
- Trim matching prefix and suffix lines in `compute_text_diff_stats_and_preview`, then run a bounded LCS table (`old_mid + new_mid <= 400`) to count exact added/removed lines and emit a capped `-`/`+` preview.
- Guard `entry.busy_step` updates in `crates/agy-hub/src/coordinator/pumps.rs` on `!busy.trim().is_empty()`, and gate TUI `-`/`+` diff coloring with `colorize_diff` enabled only for `Edit` tools in `crates/agy-tui/src/ui/chat_pane.rs`.

Related: [Rust agy-tui SSE Tool Upserts, Multi-Step Thoughts, and Snapshot Hydration Dedup](../logic-errors/agy-tui-sse-upsert-replay-and-snapshot-seq.md).

## Why This Works

Separating partial patch classification from state merging keeps the hub transcript, `BtwDelta` replica, and live SSE payloads consistent regardless of which fields ACP omits on follow-up updates. Trimming common lines plus bounded LCS matches real unified diff counts without unbounded memory on large files. Scoping diff coloring and read-body suppression to semantic tool kinds prevents cross-contamination across reads, MCP tools, edits, and shell commands.

## Prevention

Keep the regression assertions in `transcript_store.rs` (2-step read `raw_output` suppression, `"execute"` and `"run"` fallback merges preserving target and line range), `acp_worker.rs` (PascalCase `rawInput`, `content[]` and top-level diff LCS counts, `kind: "other"` staying identity-less, MCP `read_resource` retaining output), and `app_tests.rs` (dimmed grouping, `Edit`-only diff expansion, error hoisting, and live spinner transitions).

## References

0
