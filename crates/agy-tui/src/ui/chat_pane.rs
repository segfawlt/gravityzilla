use std::path::Path;

use agy_protocol::session::{MessageRole, PermissionMode, SessionPhase, ToolCallView};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::spinner_frame;
use crate::commands::autocomplete_composer_slash_commands;
use crate::markdown::{
    FormattedBlock, LineLinkSpan, LinkTarget, MarkdownLinkCtx, extract_thought_summary,
    format_markdown_blocks_with_ctx, format_markdown_blocks_with_prefix_and_ctx,
    pad_line_full_width, parse_line_range_suffix, strip_ansi_clean, tool_call_glyph,
    wrap_inline_markdown_with_links,
};
use crate::state::modal::AppModal;
use crate::state::replica::ReplicaStore;
use crate::state::view::{ChatTurnSpan, ClientViewState, FocusPane, LinkHitbox, PaneId, UiHitMap};
use crate::theme::{SemanticTone, ThemeStyles, to_ratatui_color};
use crate::ui::margin_dock::render_pinned_quota_hud;
use crate::queries::catalog::session_supports_reasoning;
use crate::queries::sessions::{
    active_messages, active_summary, is_detail_open, resolve_active_workspace_display,
    shortcuts_visible,
};
use crate::queries::used::unique_used_files_by_basename;
use crate::ui::{
    active_work_elapsed_ms, format_duration_ms, format_token_count, inner_h_margin,
    line_plain_text, notification_fade_and_ratio, render_editor_lines_with_visual,
    render_horizontal_rule, render_toasts, trunc_to_width,
};
use crate::widgets::details_parser::{MessageSegment, parse_details_blocks, strip_ansi_and_controls};
use crate::widgets::word_edit::VimMode;

#[derive(Clone)]
struct RenderedTranscriptRow {
    line: Line<'static>,
    plain: String,
    copy_code_payload: Option<String>,
    copy_col_start: u16,
    copy_width: u16,
    copy_block_id: String,
    details_toggle: Option<(String, bool)>,
    links: Vec<LineLinkSpan>,
}

#[allow(clippy::too_many_arguments)]
fn push_chat_formatted_block(
    rows: &mut Vec<RenderedTranscriptRow>,
    blk: FormattedBlock,
    block_id_prefix: &str,
    fence_idx: &mut usize,
    view: &ClientViewState,
    now_ms: u64,
    th: &ThemeStyles,
) {
    match blk {
        FormattedBlock::Line { line, plain, links } => {
            rows.push(RenderedTranscriptRow {
                line,
                plain,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                copy_block_id: String::new(),
                details_toggle: None,
                links,
            });
        }
        FormattedBlock::CodeHeader {
            line,
            plain,
            copy_payload,
            copy_col_start,
            copy_width,
            spec,
        } => {
            let block_id = format!("{block_id_prefix}:{}", *fence_idx);
            *fence_idx += 1;
            let (line, plain, copy_col_start, copy_width) =
                if view.is_code_block_copied(&block_id, now_ms) {
                    crate::markdown::build_code_header_row(
                        &spec.prefix_spans,
                        &spec.lang,
                        spec.body_w,
                        true,
                        th,
                    )
                } else {
                    (line, plain, copy_col_start, copy_width)
                };
            rows.push(RenderedTranscriptRow {
                line,
                plain,
                copy_code_payload: Some(copy_payload),
                copy_col_start,
                copy_width,
                copy_block_id: block_id,
                details_toggle: None,
                links: Vec::new(),
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolGroupBucket {
    Explore,
    Edit,
    Agent,
    Command,
}

enum ToolRenderItem<'a> {
    Single {
        tc_idx: usize,
        tc: &'a ToolCallView,
    },
    Group {
        bucket: ToolGroupBucket,
        first_idx: usize,
        items: Vec<(usize, &'a ToolCallView)>,
    },
}

fn is_tool_running(tc: &ToolCallView) -> bool {
    tc.status.eq_ignore_ascii_case("running")
        || tc.status.eq_ignore_ascii_case("pending")
        || tc.status.eq_ignore_ascii_case("in_progress")
}

fn is_tool_failed(tc: &ToolCallView) -> bool {
    tc.status.eq_ignore_ascii_case("failed") || tc.status.eq_ignore_ascii_case("error")
}

fn normalize_tool_verb(tc: &ToolCallView, is_running: bool) -> &'static str {
    let raw = if is_running {
        tc.verb_active.as_str()
    } else {
        tc.verb_done.as_str()
    };
    match (raw, is_running) {
        ("Analyzed", false) | ("Read", false) => "Read",
        ("Analyzing", true) | ("Reading", true) => "Reading",
        ("Edited", false) => "Edited",
        ("Editing", true) => "Editing",
        ("Deleted", false) => "Deleted",
        ("Deleting", true) => "Deleting",
        ("Moved", false) => "Moved",
        ("Moving", true) => "Moving",
        ("Searched", false) => "Searched",
        ("Searching", true) => "Searching",
        ("Fetched", false) => "Fetched",
        ("Fetching", true) => "Fetching",
        ("Delegated", false) => "Delegated",
        ("Delegating", true) => "Delegating",
        ("Thought", false) => "Thought",
        ("Thinking", true) => "Thinking",
        ("Switched", false) => "Switched",
        ("Switching", true) => "Switching",
        ("Used", false) => "Used",
        ("Using", true) => "Using",
        ("Ran", false) => "Ran",
        ("Running", true) => "Running",
        _ => match tc.kind.to_ascii_lowercase().as_str() {
            k if k.contains("read") || k.contains("view") => {
                if is_running { "Reading" } else { "Read" }
            }
            k if k.contains("edit") || k.contains("write") || k.contains("patch") => {
                if is_running { "Editing" } else { "Edited" }
            }
            k if k.contains("delete") || k.contains("remove") => {
                if is_running { "Deleting" } else { "Deleted" }
            }
            k if k.contains("move") || k.contains("rename") => {
                if is_running { "Moving" } else { "Moved" }
            }
            k if k.contains("search")
                || k.contains("grep")
                || k.contains("find")
                || k.contains("glob") =>
            {
                if is_running { "Searching" } else { "Searched" }
            }
            k if k.contains("fetch") || k.contains("web") || k.contains("browse") => {
                if is_running { "Fetching" } else { "Fetched" }
            }
            k if k.contains("subagent") => {
                if is_running { "Delegating" } else { "Delegated" }
            }
            "mcp" => {
                if is_running { "Using" } else { "Used" }
            }
            _ => {
                if is_running { "Running" } else { "Ran" }
            }
        },
    }
}

fn tool_group_bucket(tc: &ToolCallView) -> Option<ToolGroupBucket> {
    let k = tc.kind.to_ascii_lowercase();
    let v = tc.verb_done.as_str();
    if tc.added > 0
        || tc.removed > 0
        || k.contains("edit")
        || k.contains("write")
        || k.contains("patch")
        || k.contains("delete")
        || k.contains("remove")
        || k.contains("move")
        || k.contains("rename")
        || matches!(v, "Edited" | "Deleted" | "Moved")
    {
        Some(ToolGroupBucket::Edit)
    } else if k.contains("read")
        || k.contains("view")
        || k.contains("search")
        || k.contains("grep")
        || k.contains("find")
        || k.contains("glob")
        || k.contains("fetch")
        || k.contains("web")
        || k.contains("browse")
        || matches!(v, "Read" | "Analyzed" | "Searched" | "Fetched")
    {
        Some(ToolGroupBucket::Explore)
    } else if k.contains("subagent") || v == "Delegated" {
        Some(ToolGroupBucket::Agent)
    } else if k.contains("think")
        || k.contains("switch")
        || k.contains("mode")
        || matches!(v, "Thought" | "Switched")
    {
        None
    } else {
        Some(ToolGroupBucket::Command)
    }
}

fn group_tool_calls<'a>(tool_calls: &'a [ToolCallView]) -> Vec<ToolRenderItem<'a>> {
    let mut out = Vec::new();
    let mut cur_bucket: Option<ToolGroupBucket> = None;
    let mut cur_items: Vec<(usize, &'a ToolCallView)> = Vec::new();

    let flush = |out: &mut Vec<ToolRenderItem<'a>>,
                 cur_bucket: &mut Option<ToolGroupBucket>,
                 cur_items: &mut Vec<(usize, &'a ToolCallView)>| {
        if let Some(bucket) = cur_bucket.take() {
            let drained = std::mem::take(cur_items);
            if drained.len() == 1 {
                let (tc_idx, tc) = drained[0];
                out.push(ToolRenderItem::Single { tc_idx, tc });
            } else if !drained.is_empty() {
                let first_idx = drained[0].0;
                out.push(ToolRenderItem::Group {
                    bucket,
                    first_idx,
                    items: drained,
                });
            }
        }
    };

    for (idx, tc) in tool_calls.iter().enumerate() {
        if is_tool_failed(tc) {
            flush(&mut out, &mut cur_bucket, &mut cur_items);
            out.push(ToolRenderItem::Single { tc_idx: idx, tc });
            continue;
        }
        let Some(bucket) = tool_group_bucket(tc) else {
            flush(&mut out, &mut cur_bucket, &mut cur_items);
            out.push(ToolRenderItem::Single { tc_idx: idx, tc });
            continue;
        };
        if cur_bucket == Some(bucket) {
            cur_items.push((idx, tc));
        } else {
            flush(&mut out, &mut cur_bucket, &mut cur_items);
            cur_bucket = Some(bucket);
            cur_items.push((idx, tc));
        }
    }
    flush(&mut out, &mut cur_bucket, &mut cur_items);
    out
}

fn compact_tool_target(
    raw_target: &str,
    session_cwd: Option<&str>,
    home_dir: Option<&Path>,
) -> String {
    let cleaned = strip_ansi_clean(raw_target);
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = collapsed
        .strip_prefix("File ")
        .or_else(|| collapsed.strip_prefix("MCP Tool "))
        .unwrap_or(&collapsed)
        .trim();
    if stripped.is_empty() {
        return String::new();
    }
    let path = Path::new(stripped);
    if path.is_absolute() {
        if let Some(cwd) = session_cwd.filter(|c| !c.is_empty())
            && let Ok(rel) = path.strip_prefix(Path::new(cwd))
        {
            let rel_s = rel.to_string_lossy();
            return if rel_s.is_empty() {
                ".".to_string()
            } else {
                rel_s.into_owned()
            };
        }
        if let Some(home) = home_dir
            && let Ok(rel) = path.strip_prefix(home)
        {
            let rel_s = rel.to_string_lossy();
            return if rel_s.is_empty() {
                "~".to_string()
            } else {
                format!("~/{rel_s}")
            };
        }
    }
    stripped.to_string()
}

fn short_target_basename(compact_target: &str) -> String {
    if compact_target.is_empty() {
        return String::new();
    }
    let label = if compact_target.contains('/') && !compact_target.contains(' ') {
        Path::new(compact_target)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(compact_target)
    } else {
        compact_target
    };
    trunc_to_width(label, 24)
}

fn is_file_tool_call(tc: &ToolCallView) -> bool {
    let k = tc.kind.to_ascii_lowercase();
    if k.contains("search")
        || k.contains("grep")
        || k.contains("find")
        || k.contains("glob")
        || k.contains("fetch")
        || k.contains("web")
        || k.contains("browse")
        || k.contains("subagent")
        || k == "mcp"
        || matches!(
            tc.verb_done.as_str(),
            "Searched" | "Fetched" | "Delegated" | "Used" | "Ran" | "Thought" | "Switched"
        )
    {
        return false;
    }
    k.contains("read")
        || k.contains("view")
        || k.contains("edit")
        || k.contains("write")
        || k.contains("patch")
        || k.contains("delete")
        || k.contains("remove")
        || k.contains("move")
        || k.contains("rename")
        || matches!(
            tc.verb_done.as_str(),
            "Read" | "Analyzed" | "Edited" | "Deleted" | "Moved"
        )
}

fn tool_call_link_target(tc: &ToolCallView) -> Option<LinkTarget> {
    if !is_file_tool_call(tc) {
        return None;
    }
    let cleaned = strip_ansi_clean(&tc.target);
    let trimmed = cleaned.trim();
    let stripped = trimmed.strip_prefix("File ").unwrap_or(trimmed).trim();
    if stripped.is_empty() || stripped.contains("://") {
        return None;
    }
    let (path_part, inline_start, inline_end) = parse_line_range_suffix(stripped);
    if path_part.is_empty() {
        return None;
    }
    let (line_start, line_end) = if let Some(ref lr) = tc.line_range {
        let lr_clean = lr.trim().trim_start_matches('#');
        let synth_hash = format!("x#{lr_clean}");
        let (_, ls, le) = parse_line_range_suffix(&synth_hash);
        if ls.is_some() {
            (ls, le)
        } else {
            let synth_colon = format!("x:{lr_clean}");
            let (_, ls2, le2) = parse_line_range_suffix(&synth_colon);
            (ls2.or(inline_start), le2.or(inline_end))
        }
    } else {
        (inline_start, inline_end)
    };
    Some(LinkTarget::File {
        raw_path: path_part.to_string(),
        line_start,
        line_end,
    })
}

fn format_line_range_suffix(line_range: Option<&str>) -> String {
    line_range
        .map(|r| r.trim().trim_start_matches('#'))
        .filter(|r| !r.is_empty())
        .map(|r| format!("#{r}"))
        .unwrap_or_default()
}

fn format_preview_list(labels: &[String], max_shown: usize) -> String {
    let mut distinct: Vec<&str> = Vec::new();
    for label in labels {
        let s = label.as_str();
        if !s.is_empty() && !distinct.contains(&s) {
            distinct.push(s);
        }
    }
    if distinct.is_empty() {
        return String::new();
    }
    let shown = &distinct[..distinct.len().min(max_shown)];
    let rest = distinct.len().saturating_sub(shown.len());
    if rest > 0 {
        format!(" ({}, +{rest})", shown.join(", "))
    } else {
        format!(" ({})", shown.join(", "))
    }
}

fn diff_line_style(line: &str, th: &ThemeStyles, fallback: Style) -> Style {
    let p = &th.palette;
    if line.starts_with('+') && !line.starts_with("+++") {
        Style::default()
            .fg(to_ratatui_color(p.alert_green))
            .add_modifier(Modifier::DIM)
    } else if line.starts_with('-') && !line.starts_with("---") {
        Style::default()
            .fg(to_ratatui_color(p.alert_red))
            .add_modifier(Modifier::DIM)
    } else {
        fallback
    }
}

struct NestedOutputOpts<'a> {
    is_err: bool,
    colorize_diff: bool,
    first_prefix: &'a str,
    cont_prefix: &'a str,
    max_lines: usize,
}

fn append_nested_output_rows(
    rows: &mut Vec<RenderedTranscriptRow>,
    gutter: &str,
    t_w: usize,
    out_txt: &str,
    opts: NestedOutputOpts<'_>,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let base_st = if opts.is_err {
        Style::default().fg(to_ratatui_color(p.alert_red))
    } else {
        th.muted_style().add_modifier(Modifier::DIM)
    };
    let all_lns: Vec<String> = strip_ansi_clean(out_txt)
        .lines()
        .map(str::to_string)
        .collect();
    let pfx_w = opts.first_prefix.width().max(opts.cont_prefix.width());
    let bw = t_w.saturating_sub(gutter.width() + pfx_w).max(4);
    for (idx, bl) in all_lns.iter().take(opts.max_lines).enumerate() {
        let pfx = if idx == 0 {
            opts.first_prefix
        } else {
            opts.cont_prefix
        };
        let clipped = trunc_to_width(bl, bw);
        let txt_st = if opts.is_err || !opts.colorize_diff {
            base_st
        } else {
            diff_line_style(&clipped, th, base_st)
        };
        let pl = format!("{gutter}{pfx}{clipped}");
        rows.push(RenderedTranscriptRow {
            line: Line::from(vec![
                Span::raw(gutter.to_string()),
                Span::styled(pfx.to_string(), th.faint_style()),
                Span::styled(clipped, txt_st),
            ]),
            plain: pl,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            copy_block_id: String::new(),
            details_toggle: None,
            links: Vec::new(),
        });
    }
    if all_lns.len() > opts.max_lines {
        let extra = format!(
            "{gutter}{}… ({} more lines)",
            opts.cont_prefix,
            all_lns.len() - opts.max_lines
        );
        let clipped = trunc_to_width(&extra, t_w);
        rows.push(RenderedTranscriptRow {
            line: Line::from(Span::styled(clipped.clone(), th.faint_style())),
            plain: clipped,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            copy_block_id: String::new(),
            details_toggle: None,
            links: Vec::new(),
        });
    }
}

struct ToolHeaderRow<'a> {
    glyph: &'a str,
    glyph_style: Style,
    verb: &'a str,
    verb_style: Style,
    target_text: &'a str,
    target_style: Style,
    lr_suffix: &'a str,
    extra_preview: &'a str,
    added: u32,
    removed: u32,
    toggle_suffix: Option<&'a str>,
    details_toggle: Option<(String, bool)>,
    target_link: Option<LinkTarget>,
}

fn push_tool_header_row(
    rows: &mut Vec<RenderedTranscriptRow>,
    gutter: &str,
    t_w: usize,
    hdr: ToolHeaderRow<'_>,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let add_str = if hdr.added > 0 {
        format!(" +{}", hdr.added)
    } else {
        String::new()
    };
    let rem_str = if hdr.removed > 0 {
        format!(" -{}", hdr.removed)
    } else {
        String::new()
    };
    let sfx_str = hdr.toggle_suffix.unwrap_or("");
    let fixed_w = gutter.width()
        + hdr.glyph.width()
        + 1
        + hdr.verb.width()
        + hdr.lr_suffix.width()
        + add_str.width()
        + rem_str.width()
        + sfx_str.width();

    let mut rem_w = t_w.saturating_sub(fixed_w);
    let shown_target = if !hdr.target_text.is_empty() && rem_w >= 2 {
        let cut = trunc_to_width(hdr.target_text, rem_w.saturating_sub(1));
        rem_w = rem_w.saturating_sub(cut.width() + 1);
        cut
    } else {
        String::new()
    };
    let shown_preview = if !hdr.extra_preview.is_empty() && rem_w >= 4 {
        trunc_to_width(hdr.extra_preview, rem_w)
    } else {
        String::new()
    };

    let mut spans = vec![
        Span::raw(gutter.to_string()),
        Span::styled(format!("{} ", hdr.glyph), hdr.glyph_style),
        Span::styled(hdr.verb.to_string(), hdr.verb_style),
    ];
    let mut target_link_start = 0u16;
    let mut target_link_width = 0u16;
    if !shown_target.is_empty() {
        let col = spans
            .iter()
            .map(|s| s.content.as_ref().width())
            .sum::<usize>()
            + 1;
        target_link_start = col as u16;
        target_link_width = shown_target.width() as u16;
        spans.push(Span::styled(format!(" {shown_target}"), hdr.target_style));
    }
    if !hdr.lr_suffix.is_empty() && (!shown_target.is_empty() || hdr.target_text.is_empty()) {
        if target_link_width > 0 {
            target_link_width = target_link_width.saturating_add(hdr.lr_suffix.width() as u16);
        }
        spans.push(Span::styled(hdr.lr_suffix.to_string(), hdr.target_style));
    }
    let can_open = hdr.details_toggle.is_none();
    let links = match hdr.target_link {
        Some(target) if target_link_width > 0 => vec![LineLinkSpan {
            col_start: target_link_start,
            col_width: target_link_width,
            target,
            can_open,
        }],
        _ => Vec::new(),
    };
    if !shown_preview.is_empty() {
        spans.push(Span::styled(shown_preview, th.faint_style()));
    }
    if !add_str.is_empty() {
        spans.push(Span::styled(
            add_str,
            Style::default()
                .fg(to_ratatui_color(p.alert_green))
                .add_modifier(Modifier::DIM),
        ));
    }
    if !rem_str.is_empty() {
        spans.push(Span::styled(
            rem_str,
            Style::default()
                .fg(to_ratatui_color(p.alert_red))
                .add_modifier(Modifier::DIM),
        ));
    }
    if !sfx_str.is_empty() {
        spans.push(Span::styled(sfx_str.to_string(), th.faint_style()));
    }
    let line = Line::from(spans);
    let plain = line_plain_text(&line).trim_end().to_string();
    rows.push(RenderedTranscriptRow {
        line,
        plain,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle: hdr.details_toggle,
        links,
    });
}

fn explore_summary_text(items: &[(usize, &ToolCallView)], any_running: bool) -> String {
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut fetches = 0usize;
    for (_, tc) in items {
        let k = tc.kind.to_ascii_lowercase();
        let v = tc.verb_done.as_str();
        if k.contains("search")
            || k.contains("grep")
            || k.contains("find")
            || k.contains("glob")
            || v == "Searched"
        {
            searches += 1;
        } else if k.contains("fetch") || k.contains("web") || k.contains("browse") || v == "Fetched"
        {
            fetches += 1;
        } else {
            reads += 1;
        }
    }
    let mut clauses: Vec<String> = Vec::new();
    if reads > 0 {
        let verb = if any_running { "Reading" } else { "Read" };
        let noun = if reads == 1 { "file" } else { "files" };
        clauses.push(format!("{verb} {reads} {noun}"));
    }
    if searches > 0 {
        let verb = if any_running {
            if clauses.is_empty() { "Searching" } else { "searching" }
        } else if clauses.is_empty() {
            "Searched"
        } else {
            "searched"
        };
        let noun = if searches == 1 { "pattern" } else { "patterns" };
        clauses.push(format!("{verb} {searches} {noun}"));
    }
    if fetches > 0 {
        let verb = if any_running {
            if clauses.is_empty() { "Fetching" } else { "fetching" }
        } else if clauses.is_empty() {
            "Fetched"
        } else {
            "fetched"
        };
        let noun = if fetches == 1 { "source" } else { "sources" };
        clauses.push(format!("{verb} {fetches} {noun}"));
    }
    clauses.join(", ")
}

fn is_trace_child_open(
    view: &ClientViewState,
    key: &str,
    default_open: bool,
    force_honor_defaults: bool,
) -> bool {
    if force_honor_defaults {
        view.details_overrides
            .get(key)
            .copied()
            .unwrap_or(view.details_expanded || default_open)
    } else {
        is_detail_open(view, key, default_open)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_tool_rows(
    rows: &mut Vec<RenderedTranscriptRow>,
    last_detail: &mut Option<(String, bool)>,
    msg_idx: usize,
    tool_calls: &[ToolCallView],
    session_cwd: Option<&str>,
    home_dir: Option<&Path>,
    gutter: &str,
    t_w: usize,
    now_ms: u64,
    view: &ClientViewState,
    force_honor_defaults: bool,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let faint_st = th.faint_style();
    let dim_muted_st = th.muted_style().add_modifier(Modifier::DIM);
    let running_verb_st = th.muted_style();
    let running_target_st = Style::default().fg(to_ratatui_color(p.text_muted));
    let err_st = Style::default().fg(to_ratatui_color(p.alert_red));

    for item in group_tool_calls(tool_calls) {
        match item {
            ToolRenderItem::Single { tc_idx, tc } => {
                let is_running = is_tool_running(tc);
                let is_err = is_tool_failed(tc);
                let verb = normalize_tool_verb(tc, is_running);
                let target = compact_tool_target(&tc.target, session_cwd, home_dir);
                let lr = format_line_range_suffix(tc.line_range.as_deref());
                let (glyph, g_style) = tool_call_glyph(tc, spinner_frame(now_ms), th);
                let is_read_like = {
                    let k = tc.kind.to_ascii_lowercase();
                    k.contains("read")
                        || k.contains("view")
                        || matches!(tc.verb_done.as_str(), "Read" | "Analyzed")
                };
                let payload = if is_err {
                    tc.error_preview
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| tc.raw_output.as_deref().filter(|s| !s.trim().is_empty()))
                } else if is_read_like {
                    None
                } else {
                    tc.raw_output.as_deref().filter(|s| !s.trim().is_empty())
                };
                let (v_st, t_st) = if is_err {
                    (err_st, err_st)
                } else if is_running {
                    (running_verb_st, running_target_st)
                } else {
                    (faint_st, dim_muted_st)
                };
                if let Some(out_txt) = payload {
                    let default_open = is_err || tc.expanded;
                    let tkey = format!("tool:{msg_idx}:{tc_idx}:{}", tc.id);
                    let open = is_trace_child_open(view, &tkey, default_open, force_honor_defaults);
                    *last_detail = Some((tkey.clone(), default_open));
                    let sfx = if open { " ▾" } else { " ▸" };
                    push_tool_header_row(
                        rows,
                        gutter,
                        t_w,
                        ToolHeaderRow {
                            glyph,
                            glyph_style: g_style,
                            verb,
                            verb_style: v_st,
                            target_text: &target,
                            target_style: t_st,
                            lr_suffix: &lr,
                            extra_preview: "",
                            added: tc.added,
                            removed: tc.removed,
                            toggle_suffix: Some(sfx),
                            details_toggle: Some((tkey, default_open)),
                            target_link: tool_call_link_target(tc),
                        },
                        th,
                    );
                    if open {
                        let colorize_diff =
                            tool_group_bucket(tc) == Some(ToolGroupBucket::Edit);
                        append_nested_output_rows(
                            rows,
                            gutter,
                            t_w,
                            out_txt,
                            NestedOutputOpts {
                                is_err,
                                colorize_diff,
                                first_prefix: "  ⎿  ",
                                cont_prefix: "     ",
                                max_lines: 12,
                            },
                            th,
                        );
                    }
                } else {
                    push_tool_header_row(
                        rows,
                        gutter,
                        t_w,
                        ToolHeaderRow {
                            glyph,
                            glyph_style: g_style,
                            verb,
                            verb_style: v_st,
                            target_text: &target,
                            target_style: t_st,
                            lr_suffix: &lr,
                            extra_preview: "",
                            added: tc.added,
                            removed: tc.removed,
                            toggle_suffix: None,
                            details_toggle: None,
                            target_link: tool_call_link_target(tc),
                        },
                        th,
                    );
                }
            }
            ToolRenderItem::Group {
                bucket,
                first_idx,
                items,
            } => {
                let any_running = items.iter().any(|(_, tc)| is_tool_running(tc));
                let active_target = items
                    .iter()
                    .rev()
                    .find(|(_, tc)| is_tool_running(tc))
                    .map(|(_, tc)| {
                        short_target_basename(&compact_tool_target(
                            &tc.target,
                            session_cwd,
                            home_dir,
                        ))
                    })
                    .filter(|s| !s.is_empty());
                let compact_targets: Vec<String> = items
                    .iter()
                    .map(|(_, tc)| compact_tool_target(&tc.target, session_cwd, home_dir))
                    .collect();
                let preview = if let Some(ref cur) = active_target {
                    format!(" ({cur})")
                } else {
                    let basenames: Vec<String> = compact_targets
                        .iter()
                        .map(|t| short_target_basename(t))
                        .collect();
                    format_preview_list(&basenames, 3)
                };

                let (summary_text, total_added, total_removed) = match bucket {
                    ToolGroupBucket::Explore => (explore_summary_text(&items, any_running), 0, 0),
                    ToolGroupBucket::Edit => {
                        let mut uniq: Vec<&str> = Vec::new();
                        let mut add_sum = 0u32;
                        let mut rem_sum = 0u32;
                        for (idx, (_, tc)) in items.iter().enumerate() {
                            add_sum = add_sum.saturating_add(tc.added);
                            rem_sum = rem_sum.saturating_add(tc.removed);
                            let t = compact_targets[idx].as_str();
                            if !t.is_empty() && !uniq.contains(&t) {
                                uniq.push(t);
                            }
                        }
                        let file_count = if uniq.is_empty() {
                            items.len()
                        } else {
                            uniq.len()
                        };
                        let verb = if any_running { "Editing" } else { "Edited" };
                        let text = if file_count == 1 && items.len() > 1 {
                            format!("{verb} 1 file ({} edits)", items.len())
                        } else if file_count == 1 {
                            format!("{verb} 1 file")
                        } else {
                            format!("{verb} {file_count} files")
                        };
                        (text, add_sum, rem_sum)
                    }
                    ToolGroupBucket::Agent => {
                        let verb = if any_running {
                            "Delegating"
                        } else {
                            "Delegated"
                        };
                        (format!("{verb} {} subagents", items.len()), 0, 0)
                    }
                    ToolGroupBucket::Command => {
                        let all_mcp = items.iter().all(|(_, tc)| {
                            tc.kind.eq_ignore_ascii_case("mcp") || tc.verb_done == "Used"
                        });
                        let text = if all_mcp {
                            let verb = if any_running { "Using" } else { "Used" };
                            format!("{verb} {} tools", items.len())
                        } else {
                            let verb = if any_running { "Running" } else { "Ran" };
                            format!("{verb} {} commands", items.len())
                        };
                        (text, 0, 0)
                    }
                };

                let gkey = format!("toolgrp:{msg_idx}:{first_idx}:{}", items[0].1.id);
                let default_open = false;
                let open = is_trace_child_open(view, &gkey, default_open, force_honor_defaults);
                *last_detail = Some((gkey.clone(), default_open));
                let sfx = if open { " ▾" } else { " ▸" };
                let (glyph, g_style, v_st) = if any_running {
                    (
                        spinner_frame(now_ms),
                        Style::default().fg(to_ratatui_color(p.accent_primary)),
                        running_verb_st,
                    )
                } else {
                    ("·", faint_st, faint_st)
                };
                push_tool_header_row(
                    rows,
                    gutter,
                    t_w,
                    ToolHeaderRow {
                        glyph,
                        glyph_style: g_style,
                        verb: &summary_text,
                        verb_style: v_st,
                        target_text: "",
                        target_style: dim_muted_st,
                        lr_suffix: "",
                        extra_preview: &preview,
                        added: total_added,
                        removed: total_removed,
                        toggle_suffix: Some(sfx),
                        details_toggle: Some((gkey, default_open)),
                        target_link: None,
                    },
                    th,
                );
                if open {
                    for (pos, (_, tc)) in items.iter().enumerate() {
                        let child_running = is_tool_running(tc);
                        let child_verb = normalize_tool_verb(tc, child_running);
                        let child_target = &compact_targets[pos];
                        let child_lr = format_line_range_suffix(tc.line_range.as_deref());
                        let child_add = if tc.added > 0 {
                            format!(" +{}", tc.added)
                        } else {
                            String::new()
                        };
                        let child_rem = if tc.removed > 0 {
                            format!(" -{}", tc.removed)
                        } else {
                            String::new()
                        };
                        let label_budget = t_w
                            .saturating_sub(
                                gutter.width()
                                    + "  ⎿  ".width()
                                    + child_verb.width()
                                    + child_lr.width()
                                    + child_add.width()
                                    + child_rem.width()
                                    + 1,
                            )
                            .max(4);
                        let shown_target = trunc_to_width(child_target, label_budget);
                        let mut spans = vec![
                            Span::raw(gutter.to_string()),
                            Span::styled("  ⎿  ", faint_st),
                            Span::styled(
                                child_verb.to_string(),
                                if child_running { running_verb_st } else { faint_st },
                            ),
                        ];
                        let mut target_link_start = 0u16;
                        let mut target_link_width = 0u16;
                        if !shown_target.is_empty() {
                            let col = spans
                                .iter()
                                .map(|s| s.content.as_ref().width())
                                .sum::<usize>()
                                + 1;
                            target_link_start = col as u16;
                            target_link_width = shown_target.width() as u16;
                            spans.push(Span::styled(
                                format!(" {shown_target}"),
                                if child_running { running_target_st } else { dim_muted_st },
                            ));
                        }
                        if !child_lr.is_empty() {
                            if target_link_width > 0 {
                                target_link_width =
                                    target_link_width.saturating_add(child_lr.width() as u16);
                            }
                            spans.push(Span::styled(child_lr, dim_muted_st));
                        }
                        let links = match tool_call_link_target(tc) {
                            Some(target) if target_link_width > 0 => vec![LineLinkSpan {
                                col_start: target_link_start,
                                col_width: target_link_width,
                                target,
                                can_open: true,
                            }],
                            _ => Vec::new(),
                        };
                        if !child_add.is_empty() {
                            spans.push(Span::styled(
                                child_add,
                                Style::default()
                                    .fg(to_ratatui_color(p.alert_green))
                                    .add_modifier(Modifier::DIM),
                            ));
                        }
                        if !child_rem.is_empty() {
                            spans.push(Span::styled(
                                child_rem,
                                Style::default()
                                    .fg(to_ratatui_color(p.alert_red))
                                    .add_modifier(Modifier::DIM),
                            ));
                        }
                        let line = Line::from(spans);
                        let plain = line_plain_text(&line).trim_end().to_string();
                        rows.push(RenderedTranscriptRow {
                            line,
                            plain,
                            copy_code_payload: None,
                            copy_col_start: 0,
                            copy_width: 0,
                            copy_block_id: String::new(),
                            details_toggle: None,
                            links,
                        });
                        if matches!(bucket, ToolGroupBucket::Edit | ToolGroupBucket::Command)
                            && let Some(out_txt) =
                                tc.raw_output.as_deref().filter(|s| !s.trim().is_empty())
                        {
                            let max_lines = if bucket == ToolGroupBucket::Edit { 6 } else { 4 };
                            append_nested_output_rows(
                                rows,
                                gutter,
                                t_w,
                                out_txt,
                                NestedOutputOpts {
                                    is_err: false,
                                    colorize_diff: bucket == ToolGroupBucket::Edit,
                                    first_prefix: "     ",
                                    cont_prefix: "     ",
                                    max_lines,
                                },
                                th,
                            );
                        }
                    }
                }
            }
        }
    }
}

struct WorkRollupStats {
    tool_count: usize,
    edited_files: usize,
    total_added: u32,
    total_removed: u32,
    failed_count: usize,
}

fn summarize_work_tools(
    work_tools: &[&ToolCallView],
    session_cwd: Option<&str>,
    home_dir: Option<&Path>,
) -> WorkRollupStats {
    let mut edited_paths: Vec<String> = Vec::new();
    let mut edit_calls = 0usize;
    let mut total_added = 0u32;
    let mut total_removed = 0u32;
    let mut failed_count = 0usize;
    for tc in work_tools {
        if is_tool_failed(tc) {
            failed_count += 1;
        }
        if tool_group_bucket(tc) == Some(ToolGroupBucket::Edit) {
            edit_calls += 1;
            total_added = total_added.saturating_add(tc.added);
            total_removed = total_removed.saturating_add(tc.removed);
            let compact = compact_tool_target(&tc.target, session_cwd, home_dir);
            if !compact.is_empty() && !edited_paths.contains(&compact) {
                edited_paths.push(compact);
            }
        }
    }
    let edited_files = if !edited_paths.is_empty() {
        edited_paths.len()
    } else {
        edit_calls
    };
    WorkRollupStats {
        tool_count: work_tools.len(),
        edited_files,
        total_added,
        total_removed,
        failed_count,
    }
}

fn build_work_metric_spans(
    stats: &WorkRollupStats,
    has_thought: bool,
    th: &ThemeStyles,
) -> Vec<Span<'static>> {
    let p = &th.palette;
    let mut spans = Vec::new();
    if stats.tool_count > 0 {
        let noun = if stats.tool_count == 1 {
            "tool"
        } else {
            "tools"
        };
        spans.push(Span::styled(
            format!("{} {noun}", stats.tool_count),
            th.muted_style(),
        ));
    } else if has_thought {
        spans.push(Span::styled("Thought", th.muted_style()));
    }
    if stats.edited_files > 0 {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", th.faint_style()));
        }
        let noun = if stats.edited_files == 1 {
            "file"
        } else {
            "files"
        };
        spans.push(Span::styled(
            format!("{} {noun}", stats.edited_files),
            th.muted_style(),
        ));
        if stats.total_added > 0 {
            spans.push(Span::styled(
                format!(" +{}", stats.total_added),
                Style::default()
                    .fg(to_ratatui_color(p.alert_green))
                    .add_modifier(Modifier::DIM),
            ));
        }
        if stats.total_removed > 0 {
            spans.push(Span::styled(
                format!(" -{}", stats.total_removed),
                Style::default()
                    .fg(to_ratatui_color(p.alert_red))
                    .add_modifier(Modifier::DIM),
            ));
        }
    }
    if stats.failed_count > 0 {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", th.faint_style()));
        }
        spans.push(Span::styled(
            format!("✗ {} failed", stats.failed_count),
            Style::default().fg(to_ratatui_color(p.alert_red)),
        ));
    }
    spans
}

fn format_live_activity(
    work_tools: &[&ToolCallView],
    msg: &agy_protocol::session::ChatMessage,
    replica: &ReplicaStore,
    summary: Option<&agy_protocol::session::SessionSummaryLite>,
    home_dir: Option<&Path>,
) -> String {
    let session_cwd = summary.map(|s| s.cwd.as_str());
    if let Some(tc) = work_tools.iter().rev().find(|tc| is_tool_running(tc)) {
        let verb = normalize_tool_verb(tc, true);
        let compact = compact_tool_target(&tc.target, session_cwd, home_dir);
        let is_file_op = matches!(
            tool_group_bucket(tc),
            Some(ToolGroupBucket::Edit)
        ) || tc.kind.to_ascii_lowercase().contains("read");
        let label = if is_file_op {
            short_target_basename(&compact)
        } else {
            trunc_to_width(&compact, 28)
        };
        return if label.is_empty() {
            format!("{verb}…")
        } else {
            format!("{verb} {label}")
        };
    }
    if !msg.text.trim().is_empty()
        && replica.live_thinking_msg_id.as_deref() != Some(msg.id.as_str())
    {
        return "Writing response…".to_string();
    }
    if let Some(ref thought) = msg.thought
        && !thought.trim().is_empty()
    {
        let sum = extract_thought_summary(thought, 36);
        return if sum.is_empty() {
            "Thinking…".to_string()
        } else {
            format!("Thinking: {sum}")
        };
    }
    if let Some(busy) = summary
        .and_then(|s| s.busy_step.as_deref())
        .filter(|b| !b.trim().is_empty())
    {
        return trunc_to_width(&strip_ansi_clean(busy), 36);
    }
    "Thinking…".to_string()
}

#[allow(clippy::too_many_arguments)]
fn push_live_activity_rows(
    rows: &mut Vec<RenderedTranscriptRow>,
    gutter: &str,
    t_w: usize,
    spinner: &str,
    activity: &str,
    stats: &WorkRollupStats,
    elapsed_str: &str,
    live_tok: u64,
    toggle: Option<(String, bool, bool)>,
    th: &ThemeStyles,
) {
    let p = &th.palette;
    let mut line1_spans = vec![
        Span::raw(gutter.to_string()),
        Span::styled(
            format!("{spinner} "),
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            activity.to_string(),
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ),
    ];
    if stats.tool_count > 0 {
        line1_spans.push(Span::styled(" · ", th.faint_style()));
        line1_spans.extend(build_work_metric_spans(stats, false, th));
    }
    let details_toggle = if let Some((ref key, open, _)) = toggle {
        line1_spans.push(Span::styled(
            if open { " ▾" } else { " ▸" },
            th.faint_style(),
        ));
        Some((key.clone(), false))
    } else {
        None
    };
    let line1 = Line::from(clip_spans_to_width(line1_spans, t_w));
    let plain1 = line_plain_text(&line1).trim_end().to_string();
    rows.push(RenderedTranscriptRow {
        line: line1,
        plain: plain1,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle,
        links: Vec::new(),
    });

    let white_st = Style::default().fg(to_ratatui_color(p.text_primary));
    let mut line2_spans = vec![
        Span::raw(format!("{gutter}  ")),
        Span::styled(elapsed_str.to_string(), white_st),
    ];
    if live_tok > 0 {
        line2_spans.push(Span::styled(" · ", th.faint_style()));
        line2_spans.push(Span::styled(
            format!("↓ {} tok", format_token_count(live_tok)),
            white_st,
        ));
    }
    let line2 = Line::from(clip_spans_to_width(line2_spans, t_w));
    let plain2 = line_plain_text(&line2).trim_end().to_string();
    rows.push(RenderedTranscriptRow {
        line: line2,
        plain: plain2,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle: None,
        links: Vec::new(),
    });
}

#[allow(clippy::too_many_arguments)]
fn render_thought_block(
    rows: &mut Vec<RenderedTranscriptRow>,
    last_detail: &mut Option<(String, bool)>,
    msg_idx: usize,
    msg_id: &str,
    msg_text: &str,
    thought: &str,
    is_last_msg: bool,
    active_is_working: bool,
    replica: &ReplicaStore,
    gutter: &str,
    t_w: usize,
    block_id_prefix: &str,
    fence_idx: &mut usize,
    view: &ClientViewState,
    now_ms: u64,
    force_honor_defaults: bool,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
) {
    if thought.trim().is_empty() {
        return;
    }
    let key = format!("thought:{msg_idx}");
    let is_thinking_live = is_last_msg
        && active_is_working
        && (msg_text.trim().is_empty()
            || replica.live_thinking_msg_id.as_deref() == Some(msg_id));
    let expanded = is_trace_child_open(view, &key, is_thinking_live, force_honor_defaults);
    *last_detail = Some((key.clone(), is_thinking_live));
    let hdr_txt = if expanded {
        format!("{gutter}- Thought")
    } else {
        let sum = extract_thought_summary(thought, t_w.saturating_sub(gutter.len() + 14).max(8));
        format!("{gutter}+ Thought: {sum}")
    };
    rows.push(RenderedTranscriptRow {
        line: Line::from(Span::styled(
            hdr_txt.clone(),
            th.thought_header_style(is_thinking_live),
        )),
        plain: hdr_txt,
        copy_code_payload: None,
        copy_col_start: 0,
        copy_width: 0,
        copy_block_id: String::new(),
        details_toggle: Some((key, is_thinking_live)),
        links: Vec::new(),
    });
    if expanded {
        let body_st = th.muted_style().add_modifier(Modifier::ITALIC);
        let thought_prefix = [
            Span::styled(gutter.to_string(), th.canvas_style()),
            Span::styled("┃ ", th.quote_bar_style()),
        ];
        for blk in format_markdown_blocks_with_prefix_and_ctx(
            thought,
            &thought_prefix,
            t_w,
            Some(body_st),
            th,
            link_ctx,
        ) {
            push_chat_formatted_block(rows, blk, block_id_prefix, fence_idx, view, now_ms, th);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_center_chat(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    modal: &AppModal,
    th: &ThemeStyles,
    now_ms: u64,
    include_inline_quota_footer: bool,
    overview_visible: bool,
    hit_map: &mut UiHitMap,
) -> Option<usize> {
    if area.height < 6 || area.width < 4 {
        return None;
    }
    let p = &th.palette;
    let show_keys = shortcuts_visible(view, modal);
    let short_mode = area.height < 14;
    let summary = active_summary(replica, view);

    let slash_hints = if view.focus == FocusPane::CenterComposer
        && view.composer_editor.vim_mode() == VimMode::Insert
    {
        let slash_candidate = match view.split_leading_tokens_for_slash() {
            Some((_, slash)) => slash,
            None => view.composer_editor.text.trim_start().to_string(),
        };
        if slash_candidate.starts_with('/')
            && !slash_candidate.contains(char::is_whitespace)
            && !slash_candidate[1..].contains('/')
        {
            autocomplete_composer_slash_commands(&slash_candidate, &replica.available_commands)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let visible_banner = view.status_banner.as_deref().filter(|banner| {
        !view
            .status_banner_timer
            .as_ref()
            .is_some_and(|t| t.text == *banner && now_ms >= t.expires_at_ms)
    });
    let is_draft_submitting = view.draft().is_some_and(|d| d.is_submitting());
    let status_chips_h = u16::from(
        visible_banner.is_some()
            || !view.active_token_attachments().is_empty()
            || !slash_hints.is_empty()
            || is_draft_submitting
            || summary.is_some_and(|s| {
                !s.queued_prompts.is_empty()
                    || s.gw_status.is_some()
                    || s.reverted_turn_count > 0
                    || s.quota_resume_at_ms.is_some()
            }),
    );
    let max_editor_lines = if short_mode { 2usize } else { 4usize };
    let inner_w = inner_h_margin(area).width as usize;
    let (comp_lines, ed_cur_row, ed_cur_col) = render_editor_lines_with_visual(
        &view.composer_editor,
        inner_w.saturating_sub(3).max(6),
        max_editor_lines,
        "› ",
        "  ",
        "Ask agy or type /btw …",
        th,
    );
    let composer_h = (comp_lines.len() as u16).clamp(1, max_editor_lines as u16);
    let dock_expanded = matches!(modal, AppModal::Elicitation { .. });
    let collapsed_dock_h = u16::from(
        !dock_expanded
            && crate::ui::question_dock::active_collapsed_elicitation(replica, view).is_some(),
    );
    let expanded_dock_h = if dock_expanded {
        crate::ui::question_dock::desired_dock_height(
            inner_w as u16,
            area.height,
            replica,
            view,
            modal,
            th,
        )
    } else {
        0
    };
    let inline_quota_h = if include_inline_quota_footer { 4u16 } else { 0u16 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(collapsed_dock_h),
            Constraint::Length(u16::from(!dock_expanded)),
            Constraint::Length(if dock_expanded { 0 } else { status_chips_h }),
            Constraint::Length(if dock_expanded {
                expanded_dock_h
            } else {
                composer_h
            }),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(inline_quota_h),
        ])
        .split(area);

    let transcript_rect = inner_h_margin(chunks[0]);
    let t_w = transcript_rect.width as usize;
    let gutter = if t_w < 20 { " " } else { "   " };
    let user_pad_y = usize::from(area.height >= 16 && !p.no_bg);
    let active_mode = summary.map(|s| s.mode);
    let active_is_working = summary.is_some_and(|s| {
        matches!(
            s.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        )
    });
    let used_basenames = unique_used_files_by_basename(replica, view);
    let link_ctx = MarkdownLinkCtx {
        unique_used_by_basename: Some(&used_basenames),
    };
    let mut rows: Vec<RenderedTranscriptRow> = Vec::new();
    let mut turn_starts: Vec<(String, usize)> = Vec::new();
    let mut last_detail: Option<(String, bool)> = None;
    let msgs = active_messages(replica, view);

    let is_hydrating_active = view
        .viewed_session_id()
        .is_some_and(|id| replica.is_hydrating(id))
        && replica
            .active_detail
            .as_ref()
            .is_none_or(|d| Some(&d.summary.id) != view.viewed_session_id());

    if is_hydrating_active {
        let pl = format!("{gutter}{} Loading session…", spinner_frame(now_ms));
        rows.push(RenderedTranscriptRow {
            line: Line::from(Span::styled(pl.clone(), th.muted_style())),
            plain: pl,
            copy_code_payload: None,
            copy_col_start: 0,
            copy_width: 0,
            copy_block_id: String::new(),
            details_toggle: None,
            links: Vec::new(),
        });
    } else if msgs.is_empty() && !overview_visible {
        let ws = resolve_active_workspace_display(replica, view);
        let hint = if ws.is_home {
            if show_keys {
                "   Working in ~ (no project rules loaded) · Press Alt+O or type /folder to pick a project folder".to_string()
            } else {
                "   Working in ~ (no project rules loaded) · Type /folder to pick a project folder".to_string()
            }
        } else if ws.is_new_chat {
            let folder = ws.project_path.as_deref().unwrap_or("(unknown folder)");
            if let Some(ref wt) = ws.worktree {
                format!("   New chat · {folder}  ⎇ {wt} · Send a message to start")
            } else {
                format!("   New chat · {folder} · Send a message to start")
            }
        } else {
            String::new()
        };
        if !hint.is_empty() {
            let clipped = trunc_to_width(&strip_ansi_and_controls(&hint), t_w);
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(clipped.clone(), th.muted_style())),
                plain: clipped,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                copy_block_id: String::new(),
                details_toggle: None,
                links: Vec::new(),
            });
        }
    }

    let sid = view
        .viewed_session_id()
        .map(|s| s.as_str())
        .unwrap_or("draft");
    for (msg_idx, m) in msgs.iter().enumerate() {
        let mut fence_idx = 0usize;
        let block_id_prefix = format!("chat:{sid}:{msg_idx}:{}", m.id);
        if msg_idx > 0
            && (m.role == MessageRole::User || msgs[msg_idx - 1].role == MessageRole::User)
        {
            rows.push(RenderedTranscriptRow {
                line: Line::from(""),
                plain: String::new(),
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                copy_block_id: String::new(),
                details_toggle: None,
                links: Vec::new(),
            });
        }

        if m.role == MessageRole::User {
            turn_starts.push((m.id.clone(), rows.len()));
            let bar_st = th.user_bar_style(active_mode, m.is_recovered);
            let card_st = th.user_msg_style();
            let h_pad = if t_w < 30 { " " } else { "  " };
            let prefix_cols = (1 + h_pad.len()) as u16;
            let body_w = t_w.saturating_sub(1 + h_pad.len() + 1).max(4);
            if user_pad_y > 0 {
                let (ln, pl) = pad_line_full_width(
                    Line::from(vec![Span::styled("┃", bar_st)]),
                    t_w,
                    card_st,
                    p.no_bg,
                    false,
                );
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    copy_block_id: String::new(),
                    details_toggle: None,
                    links: Vec::new(),
                });
            }
            let cleaned_user = strip_ansi_clean(&m.text);
            let raw_lines: Vec<&str> = if cleaned_user.is_empty() {
                vec![""]
            } else {
                cleaned_user.lines().collect()
            };
            for raw_ln in raw_lines {
                for (wrapped_spans, mut wrapped_links) in
                    wrap_inline_markdown_with_links(raw_ln, body_w, card_st, th, &link_ctx)
                {
                    for lk in &mut wrapped_links {
                        lk.col_start = lk.col_start.saturating_add(prefix_cols);
                    }
                    let mut sp = vec![Span::styled("┃", bar_st), Span::styled(h_pad, card_st)];
                    sp.extend(wrapped_spans);
                    let (ln, pl) =
                        pad_line_full_width(Line::from(sp), t_w, card_st, p.no_bg, false);
                    rows.push(RenderedTranscriptRow {
                        line: ln,
                        plain: pl,
                        copy_code_payload: None,
                        copy_col_start: 0,
                        copy_width: 0,
                        copy_block_id: String::new(),
                        details_toggle: None,
                        links: wrapped_links,
                    });
                }
            }
            if user_pad_y > 0 {
                let (ln, pl) = pad_line_full_width(
                    Line::from(vec![Span::styled("┃", bar_st)]),
                    t_w,
                    card_st,
                    p.no_bg,
                    false,
                );
                rows.push(RenderedTranscriptRow {
                    line: ln,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    copy_block_id: String::new(),
                    details_toggle: None,
                    links: Vec::new(),
                });
            }
            continue;
        }

        let work_tools: Vec<&ToolCallView> = m
            .tool_calls
            .iter()
            .filter(|tc| !tc.is_housekeeping())
            .collect();
        let has_thought = m.thought.as_deref().is_some_and(|t| !t.trim().is_empty());
        let has_work_trace = !work_tools.is_empty() || has_thought;
        let is_live_turn = msg_idx + 1 == msgs.len() && active_is_working;
        let stats = summarize_work_tools(
            &work_tools,
            summary.map(|s| s.cwd.as_str()),
            view.home_dir.as_deref(),
        );
        let rollup_key = format!("turn:{msg_idx}:{}", m.id);
        let turn_trace_open = is_detail_open(view, &rollup_key, false);

        if is_live_turn {
            let activity =
                format_live_activity(&work_tools, m, replica, summary, view.home_dir.as_deref());
            let elapsed_str = format_duration_ms(
                summary.map_or(0, |s| active_work_elapsed_ms(s, now_ms)),
            );
            let reported_tok = m
                .telemetry
                .as_ref()
                .and_then(|t| t.output_tokens)
                .or_else(|| summary.and_then(|s| s.live_turn_output_tokens))
                .unwrap_or(0);
            let streamed_est =
                ((m.text.len() + m.thought.as_ref().map_or(0, String::len)) as u64).div_ceil(4);
            let live_tok = reported_tok.max(streamed_est);

            if !view.details_expanded {
                let toggle = has_work_trace.then(|| {
                    last_detail = Some((rollup_key.clone(), false));
                    (rollup_key.clone(), turn_trace_open, false)
                });
                push_live_activity_rows(
                    &mut rows,
                    gutter,
                    t_w,
                    spinner_frame(now_ms),
                    &activity,
                    &stats,
                    &elapsed_str,
                    live_tok,
                    toggle,
                    th,
                );
                if turn_trace_open && has_work_trace {
                    if let Some(ref thought) = m.thought {
                        render_thought_block(
                            &mut rows,
                            &mut last_detail,
                            msg_idx,
                            &m.id,
                            &m.text,
                            thought,
                            msg_idx + 1 == msgs.len(),
                            active_is_working,
                            replica,
                            gutter,
                            t_w,
                            &block_id_prefix,
                            &mut fence_idx,
                            view,
                            now_ms,
                            true,
                            th,
                            &link_ctx,
                        );
                    }
                    if !work_tools.is_empty() {
                        let work_owned: Vec<ToolCallView> =
                            work_tools.iter().map(|tc| (*tc).clone()).collect();
                        render_tool_rows(
                            &mut rows,
                            &mut last_detail,
                            msg_idx,
                            &work_owned,
                            summary.map(|s| s.cwd.as_str()),
                            view.home_dir.as_deref(),
                            gutter,
                            t_w,
                            now_ms,
                            view,
                            true,
                            th,
                        );
                    }
                }
            } else {
                if let Some(ref thought) = m.thought {
                    render_thought_block(
                        &mut rows,
                        &mut last_detail,
                        msg_idx,
                        &m.id,
                        &m.text,
                        thought,
                        msg_idx + 1 == msgs.len(),
                        active_is_working,
                        replica,
                        gutter,
                        t_w,
                        &block_id_prefix,
                        &mut fence_idx,
                        view,
                        now_ms,
                        false,
                        th,
                        &link_ctx,
                    );
                }
                if !work_tools.is_empty() {
                    let work_owned: Vec<ToolCallView> =
                        work_tools.iter().map(|tc| (*tc).clone()).collect();
                    render_tool_rows(
                        &mut rows,
                        &mut last_detail,
                        msg_idx,
                        &work_owned,
                        summary.map(|s| s.cwd.as_str()),
                        view.home_dir.as_deref(),
                        gutter,
                        t_w,
                        now_ms,
                        view,
                        false,
                        th,
                    );
                }
            }
        } else if !view.details_expanded {
            if has_work_trace {
                last_detail = Some((rollup_key.clone(), false));
                let mut rollup_spans = vec![
                    Span::raw(gutter.to_string()),
                    Span::styled("· ", th.faint_style()),
                ];
                rollup_spans.extend(build_work_metric_spans(&stats, has_thought, th));
                rollup_spans.push(Span::styled(
                    if turn_trace_open { " ▾" } else { " ▸" },
                    th.faint_style(),
                ));
                let line = Line::from(clip_spans_to_width(rollup_spans, t_w));
                let plain = line_plain_text(&line).trim_end().to_string();
                rows.push(RenderedTranscriptRow {
                    line,
                    plain,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    copy_block_id: String::new(),
                    details_toggle: Some((rollup_key.clone(), false)),
                    links: Vec::new(),
                });
                if turn_trace_open {
                    if let Some(ref thought) = m.thought {
                        render_thought_block(
                            &mut rows,
                            &mut last_detail,
                            msg_idx,
                            &m.id,
                            &m.text,
                            thought,
                            false,
                            false,
                            replica,
                            gutter,
                            t_w,
                            &block_id_prefix,
                            &mut fence_idx,
                            view,
                            now_ms,
                            true,
                            th,
                            &link_ctx,
                        );
                    }
                    if !work_tools.is_empty() {
                        let work_owned: Vec<ToolCallView> =
                            work_tools.iter().map(|tc| (*tc).clone()).collect();
                        render_tool_rows(
                            &mut rows,
                            &mut last_detail,
                            msg_idx,
                            &work_owned,
                            summary.map(|s| s.cwd.as_str()),
                            view.home_dir.as_deref(),
                            gutter,
                            t_w,
                            now_ms,
                            view,
                            true,
                            th,
                        );
                    }
                }
            }
        } else {
            if let Some(ref thought) = m.thought {
                render_thought_block(
                    &mut rows,
                    &mut last_detail,
                    msg_idx,
                    &m.id,
                    &m.text,
                    thought,
                    false,
                    false,
                    replica,
                    gutter,
                    t_w,
                    &block_id_prefix,
                    &mut fence_idx,
                    view,
                    now_ms,
                    false,
                    th,
                    &link_ctx,
                );
            }
            if !work_tools.is_empty() {
                let work_owned: Vec<ToolCallView> =
                    work_tools.iter().map(|tc| (*tc).clone()).collect();
                render_tool_rows(
                    &mut rows,
                    &mut last_detail,
                    msg_idx,
                    &work_owned,
                    summary.map(|s| s.cwd.as_str()),
                    view.home_dir.as_deref(),
                    gutter,
                    t_w,
                    now_ms,
                    view,
                    false,
                    th,
                );
            }
        }

        let segments = parse_details_blocks(&m.text);
        if segments.is_empty() && !has_work_trace && !is_live_turn {
            let pl = format!("{gutter}…");
            rows.push(RenderedTranscriptRow {
                line: Line::from(Span::styled(pl.clone(), th.muted_style())),
                plain: pl,
                copy_code_payload: None,
                copy_col_start: 0,
                copy_width: 0,
                copy_block_id: String::new(),
                details_toggle: None,
                links: Vec::new(),
            });
        } else {
            for (seg_idx, seg) in segments.into_iter().enumerate() {
                match seg {
                    MessageSegment::Prose(text) => {
                        for blk in format_markdown_blocks_with_ctx(&text, gutter, t_w, th, &link_ctx) {
                            push_chat_formatted_block(
                                &mut rows,
                                blk,
                                &block_id_prefix,
                                &mut fence_idx,
                                view,
                                now_ms,
                                th,
                            );
                        }
                    }
                    MessageSegment::Details {
                        summary,
                        body,
                        default_open,
                        ..
                    } => {
                        let summary_clean = strip_ansi_and_controls(&summary);
                        let key = format!("{msg_idx}:{seg_idx}:{summary_clean}");
                        let expanded = is_detail_open(view, &key, default_open);
                        last_detail = Some((key.clone(), default_open));
                        let arrow = if expanded { "▾" } else { "▸" };
                        let hdr = format!("{gutter}{arrow} {summary_clean}");
                        rows.push(RenderedTranscriptRow {
                            line: Line::from(Span::styled(
                                hdr.clone(),
                                Style::default()
                                    .fg(to_ratatui_color(p.accent_secondary))
                                    .add_modifier(Modifier::BOLD),
                            )),
                            plain: hdr,
                            copy_code_payload: None,
                            copy_col_start: 0,
                            copy_width: 0,
                            copy_block_id: String::new(),
                            details_toggle: Some((key, default_open)),
                            links: Vec::new(),
                        });
                        if expanded {
                            let detail_prefix = [
                                Span::styled(gutter.to_string(), th.canvas_style()),
                                Span::styled("┃ ", th.quote_bar_style()),
                            ];
                            for blk in format_markdown_blocks_with_prefix_and_ctx(
                                &body,
                                &detail_prefix,
                                t_w,
                                None,
                                th,
                                &link_ctx,
                            ) {
                                push_chat_formatted_block(
                                    &mut rows,
                                    blk,
                                    &block_id_prefix,
                                    &mut fence_idx,
                                    view,
                                    now_ms,
                                    th,
                                );
                            }
                        }
                    }
                }
            }
        }

        if is_live_turn && view.details_expanded {
            let activity =
                format_live_activity(&work_tools, m, replica, summary, view.home_dir.as_deref());
            let elapsed_str = format_duration_ms(
                summary.map_or(0, |s| active_work_elapsed_ms(s, now_ms)),
            );
            let reported_tok = m
                .telemetry
                .as_ref()
                .and_then(|t| t.output_tokens)
                .or_else(|| summary.and_then(|s| s.live_turn_output_tokens))
                .unwrap_or(0);
            let streamed_est =
                ((m.text.len() + m.thought.as_ref().map_or(0, String::len)) as u64).div_ceil(4);
            let live_tok = reported_tok.max(streamed_est);
            push_live_activity_rows(
                &mut rows,
                gutter,
                t_w,
                spinner_frame(now_ms),
                &activity,
                &stats,
                &elapsed_str,
                live_tok,
                None,
                th,
            );
        }

        if m.role == MessageRole::Assistant && area.height >= 16 {
            let next_is_user_or_end = msgs
                .get(msg_idx + 1)
                .is_none_or(|nm| nm.role == MessageRole::User);
            let model_opt = m
                .telemetry
                .as_ref()
                .and_then(|t| t.model_name.as_deref())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    summary
                        .map(|s| s.model_name.as_str())
                        .filter(|s| !s.trim().is_empty())
                });
            if next_is_user_or_end
                && !is_live_turn
                && let Some(raw_model) = model_opt
            {
                if !m.text.trim().is_empty() || has_work_trace {
                    rows.push(RenderedTranscriptRow {
                        line: Line::from(""),
                        plain: String::new(),
                        copy_code_payload: None,
                        copy_col_start: 0,
                        copy_width: 0,
                        copy_block_id: String::new(),
                        details_toggle: None,
                        links: Vec::new(),
                    });
                }
                let bar_fg = th
                    .user_bar_style(summary.map(|s| s.mode), m.is_recovered)
                    .fg
                    .unwrap_or(Color::Reset);
                let model_clean = strip_ansi_and_controls(raw_model);
                let white_st = Style::default().fg(to_ratatui_color(p.text_primary));
                let mut f_spans = vec![
                    Span::raw(gutter.to_string()),
                    Span::styled("▣ ", Style::default().fg(bar_fg)),
                    Span::styled(model_clean, th.muted_style()),
                ];
                if let Some(dur_ms) = m.telemetry.as_ref().and_then(|t| t.duration_ms) {
                    f_spans.push(Span::styled(" · ", th.faint_style()));
                    f_spans.push(Span::styled(format_duration_ms(dur_ms), white_st));
                }
                if let Some(tok) = m
                    .telemetry
                    .as_ref()
                    .and_then(|t| t.output_tokens)
                    .filter(|&t| t > 0)
                {
                    f_spans.push(Span::styled(" · ", th.faint_style()));
                    f_spans.push(Span::styled(
                        format!("↓ {} tok", format_token_count(tok)),
                        white_st,
                    ));
                }
                let line = Line::from(clip_spans_to_width(f_spans, t_w));
                let pl = line_plain_text(&line).trim_end().to_string();
                rows.push(RenderedTranscriptRow {
                    line,
                    plain: pl,
                    copy_code_payload: None,
                    copy_col_start: 0,
                    copy_width: 0,
                    copy_block_id: String::new(),
                    details_toggle: None,
                    links: Vec::new(),
                });
            }
        }
    }

    if active_is_working && msgs.last().is_none_or(|m| m.role != MessageRole::Assistant) {
        let elapsed_str =
            format_duration_ms(summary.map_or(0, |s| active_work_elapsed_ms(s, now_ms)));
        let live_tok = summary
            .and_then(|s| s.live_turn_output_tokens)
            .unwrap_or(0);
        let empty_stats = WorkRollupStats {
            tool_count: 0,
            edited_files: 0,
            total_added: 0,
            total_removed: 0,
            failed_count: 0,
        };
        push_live_activity_rows(
            &mut rows,
            gutter,
            t_w,
            spinner_frame(now_ms),
            "Thinking…",
            &empty_stats,
            &elapsed_str,
            live_tok,
            None,
            th,
        );
    }
    hit_map.last_detail_key = last_detail;

    let visible_h = transcript_rect.height as usize;
    let total_lines = rows.len();
    let max_offset = total_lines.saturating_sub(visible_h);
    let clamped_offset = view.scroll_offset_from_bottom.min(max_offset);
    let start_line = total_lines
        .saturating_sub(visible_h)
        .saturating_sub(clamped_offset);
    let end_line = (start_line + visible_h).min(total_lines);

    let mut slice_lines = Vec::with_capacity(end_line.saturating_sub(start_line));
    let mut copy_hitboxes = Vec::new();
    let mut copy_block_ids = Vec::new();
    let mut details_hitboxes = Vec::new();
    let mut link_hitboxes = Vec::new();
    let mut plain_lines = Vec::with_capacity(end_line.saturating_sub(start_line));

    for (rel_y, row) in rows[start_line..end_line].iter().enumerate() {
        if let Some(ref payload) = row.copy_code_payload
            && row.copy_width > 0
            && row.copy_col_start < transcript_rect.width
        {
            copy_hitboxes.push((
                Rect {
                    x: transcript_rect.x + row.copy_col_start,
                    y: transcript_rect.y + rel_y as u16,
                    width: row
                        .copy_width
                        .min(transcript_rect.width.saturating_sub(row.copy_col_start)),
                    height: 1,
                },
                payload.clone(),
            ));
            copy_block_ids.push(row.copy_block_id.clone());
        }
        if let Some((ref key, def_open)) = row.details_toggle {
            details_hitboxes.push((
                Rect {
                    x: transcript_rect.x,
                    y: transcript_rect.y + rel_y as u16,
                    width: transcript_rect.width,
                    height: 1,
                },
                key.clone(),
                def_open,
            ));
        }
        for lk in &row.links {
            if lk.col_width > 0 && lk.col_start < transcript_rect.width {
                let width = lk
                    .col_width
                    .min(transcript_rect.width.saturating_sub(lk.col_start));
                if width > 0 {
                    link_hitboxes.push(LinkHitbox {
                        rect: Rect {
                            x: transcript_rect.x + lk.col_start,
                            y: transcript_rect.y + rel_y as u16,
                            width,
                            height: 1,
                        },
                        pane: PaneId::CenterChat,
                        bounds: transcript_rect,
                        target: lk.target.clone(),
                        can_open: lk.can_open,
                    });
                }
            }
        }
        plain_lines.push(row.plain.clone());
        slice_lines.push(row.line.clone());
    }

    hit_map.pane_rects[1] = transcript_rect;
    hit_map.pane_visible_start[1] = start_line;
    hit_map.pane_lines[1] = plain_lines;
    hit_map.pane_doc_lines[1] = rows.into_iter().map(|r| r.plain).collect();
    hit_map.code_copy_hitboxes.extend(copy_hitboxes);
    hit_map.code_copy_block_ids.extend(copy_block_ids);
    hit_map.details_hitboxes.extend(details_hitboxes);
    hit_map.link_hitboxes.extend(link_hitboxes);
    hit_map.chat_total_rows = total_lines;
    hit_map.chat_visible_rows = visible_h;
    hit_map.chat_visible_start = start_line;
    hit_map.chat_visible_end = end_line;
    hit_map.chat_turn_spans = turn_starts
        .iter()
        .enumerate()
        .map(|(i, (uid, start_row))| {
            let end_row = turn_starts
                .get(i + 1)
                .map(|(_, next_start)| next_start.saturating_sub(1).max(start_row + 1))
                .unwrap_or_else(|| total_lines.max(start_row + 1));
            ChatTurnSpan {
                user_msg_id: uid.clone(),
                start_row: *start_row,
                end_row,
            }
        })
        .collect();

    frame.render_widget(
        Paragraph::new(slice_lines).style(th.canvas_style()),
        transcript_rect,
    );
    render_toasts(frame, chunks[0], replica, view, modal, th, now_ms, hit_map);

    let gutter_rect = inner_h_margin(chunks[1]);
    if clamped_offset > 0 && gutter_rect.width > 0 {
        let label = if show_keys {
            " ↓ Jump to latest message · Ctrl+End "
        } else {
            " ↓ Jump to latest message "
        };
        let pill_w = (label.width() as u16).min(gutter_rect.width);
        let pill_rect = Rect {
            x: gutter_rect.x,
            y: gutter_rect.y,
            width: pill_w,
            height: 1,
        };
        hit_map.scroll_pill_rect = Some(pill_rect);
        let pill_style = if p.no_bg {
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .bg(to_ratatui_color(p.selected_bg))
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(label, pill_style))),
            pill_rect,
        );
    }

    if collapsed_dock_h > 0 {
        crate::ui::question_dock::render_question_dock_collapsed(
            frame,
            inner_h_margin(chunks[2]),
            replica,
            view,
            th,
            hit_map,
        );
    }

    let comp_focused = !dock_expanded && view.focus == FocusPane::CenterComposer;
    if !dock_expanded {
        render_horizontal_rule(frame, chunks[3], th.rule_style(comp_focused));
    }

    if !dock_expanded && status_chips_h > 0 {
        let chips_inner = inner_h_margin(chunks[4]);
        let mut chip_spans = Vec::new();
        if let Some(s) = summary {
            if let Some(ref gw) = s.gw_status {
                chip_spans.push(Span::styled(
                    format!(
                        "[gw: {} {}/{}] ",
                        gw.phase, gw.subagents_running, gw.subagents_total
                    ),
                    Style::default().fg(to_ratatui_color(p.accent_tertiary)),
                ));
            }
            if let Some(resume_ms) = s.quota_resume_at_ms {
                let cd = crate::widgets::quota_fmt::format_quota_reset(
                    Some(resume_ms),
                    0,
                    now_ms,
                    false,
                );
                chip_spans.push(Span::styled(
                    format!("[◷ quota {cd} · Ctrl+C cancel] "),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
            if !s.queued_prompts.is_empty() {
                chip_spans.push(Span::styled(
                    format!("[{} queued] ", s.queued_prompts.len()),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
                if visible_banner.is_none()
                    && slash_hints.is_empty()
                    && chips_inner.width >= 26
                    && let Some(last) = s.queued_prompts.last()
                {
                    let clean = strip_ansi_and_controls(last)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let budget = (chips_inner.width as usize).saturating_sub(24).clamp(8, 48);
                    let preview = trunc_to_width(&clean, budget);
                    if !preview.is_empty() {
                        chip_spans.push(Span::styled(
                            format!("\"{preview}\" "),
                            Style::default().fg(to_ratatui_color(p.text_primary)),
                        ));
                    }
                    if show_keys {
                        chip_spans.push(Span::styled("· ↑ edit ", th.muted_style()));
                    }
                }
            }
            if s.reverted_turn_count > 0 {
                chip_spans.push(Span::styled(
                    format!("[↶ {} reverted · /redo] ", s.reverted_turn_count),
                    Style::default().fg(to_ratatui_color(p.alert_amber)),
                ));
            }
        }
        if is_draft_submitting {
            chip_spans.push(Span::styled(
                format!("[{} starting chat…] ", spinner_frame(now_ms)),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ));
        }
        let active_atts = view.active_token_attachments();
        if !active_atts.is_empty() {
            let count = active_atts.len();
            let prefix = format!("[{count} attached");
            let max_chip_w = (chips_inner.width as usize).saturating_sub(2);
            let chip_label = if max_chip_w < 22 {
                format!("{prefix}] ")
            } else {
                let raw_list = active_atts
                    .iter()
                    .map(|(id, att)| format!("{id}: {}", strip_ansi_and_controls(&att.filename)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let list_budget = max_chip_w.saturating_sub(prefix.len() + 5);
                if list_budget == 0 {
                    format!("{prefix}] ")
                } else {
                    let fitted = trunc_to_width(&raw_list, list_budget);
                    format!("{prefix} · {fitted}] ")
                }
            };
            chip_spans.push(Span::styled(
                chip_label,
                Style::default().fg(to_ratatui_color(p.accent_secondary)),
            ));
        }
        if let Some(banner) = visible_banner {
            let clean = strip_ansi_and_controls(banner);
            let is_err = clean.starts_with("Error:");
            let base_fg = if is_err {
                p.alert_red
            } else {
                p.text_muted
            };
            let accent_fg = if is_err {
                p.alert_red
            } else {
                p.accent_primary
            };
            if let Some(timer) = view
                .status_banner_timer
                .as_ref()
                .filter(|t| t.text == banner)
            {
                let (bar_ratio, fade_alpha) =
                    notification_fade_and_ratio(timer.started_at_ms, timer.expires_at_ms, now_ms);
                let rem_ms = timer.expires_at_ms.saturating_sub(now_ms);
                let bar_cells = 6usize;
                let filled = ((bar_ratio * bar_cells as f64).ceil() as usize)
                    .clamp(usize::from(rem_ms > 0), bar_cells);
                let empty = bar_cells.saturating_sub(filled);
                let (bar_st, track_st, txt_st) = if p.no_bg {
                    let dim = if fade_alpha < 0.74 {
                        Modifier::DIM
                    } else {
                        Modifier::empty()
                    };
                    (
                        Style::default()
                            .fg(to_ratatui_color(accent_fg))
                            .add_modifier(Modifier::BOLD | dim),
                        th.muted_style().add_modifier(dim),
                        Style::default()
                            .fg(to_ratatui_color(base_fg))
                            .add_modifier(dim),
                    )
                } else {
                    (
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(accent_fg, fade_alpha)))
                            .add_modifier(Modifier::BOLD),
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(p.rule_fg, fade_alpha))),
                        Style::default()
                            .fg(to_ratatui_color(p.canvas_bg.mix(base_fg, fade_alpha))),
                    )
                };
                chip_spans.push(Span::styled("━".repeat(filled), bar_st));
                chip_spans.push(Span::styled("─".repeat(empty), track_st));
                chip_spans.push(Span::raw(" "));
                chip_spans.push(Span::styled(clean, txt_st));
            } else {
                let st = if is_err {
                    Style::default().fg(to_ratatui_color(p.alert_red))
                } else {
                    th.muted_style()
                };
                chip_spans.push(Span::styled(clean, st));
            }
            if !slash_hints.is_empty() {
                chip_spans.push(Span::raw("  "));
            }
        }
        if !slash_hints.is_empty() {
            let preview: Vec<String> = slash_hints
                .iter()
                .take(4)
                .map(|(cmd, hint)| {
                    if hint.is_empty() {
                        cmd.clone()
                    } else {
                        format!("{cmd} {hint}")
                    }
                })
                .collect();
            chip_spans.push(Span::styled(
                preview.join(" · "),
                Style::default().fg(to_ratatui_color(p.accent_primary)),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(chip_spans)).style(th.canvas_style()),
            chips_inner,
        );
    }

    if let AppModal::Elicitation {
        request_id,
        values,
        text_editor,
        ui,
        ..
    } = modal
    {
        crate::ui::question_dock::render_question_dock_expanded(
            frame,
            inner_h_margin(chunks[5]),
            replica,
            view,
            request_id,
            values,
            text_editor,
            ui,
            th,
            hit_map,
        );
    } else {
        let comp_inner = inner_h_margin(chunks[5]);
        frame.render_widget(
            Paragraph::new(comp_lines).style(th.canvas_style()),
            comp_inner,
        );
        if !modal.is_open() && comp_focused && comp_inner.width > 2 {
            let cx = comp_inner.x + 2 + (ed_cur_col as u16).min(comp_inner.width.saturating_sub(3));
            let cy = comp_inner.y + (ed_cur_row as u16).min(comp_inner.height.saturating_sub(1));
            frame.set_cursor_position((cx, cy));
        }
    }

    render_horizontal_rule(frame, chunks[6], th.rule_style(comp_focused));
    render_footer_bar(frame, inner_h_margin(chunks[7]), replica, view, th);

    if include_inline_quota_footer && chunks[8].height >= 4 {
        let f_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(3)])
            .split(chunks[8]);
        render_horizontal_rule(frame, f_chunks[0], th.rule_style(false));
        render_pinned_quota_hud(
            frame,
            inner_h_margin(f_chunks[1]),
            replica,
            view,
            th,
            now_ms,
            hit_map,
        );
    }

    (!is_hydrating_active).then_some(max_offset)
}

fn render_footer_bar(
    frame: &mut Frame,
    area: Rect,
    replica: &ReplicaStore,
    view: &ClientViewState,
    th: &ThemeStyles,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = &th.palette;
    let vim_badge = match view.composer_editor.vim_mode() {
        VimMode::Insert => None,
        _ => view.composer_editor.vim_mode_badge(),
    };
    let w = area.width as usize;
    let summary = active_summary(replica, view);
    let detail_margin = replica
        .active_detail
        .as_ref()
        .filter(|d| Some(&d.summary.id) == view.viewed_session_id())
        .map(|d| &d.full_margin);

    let mut left_spans: Vec<Span<'static>> = Vec::new();
    let mut right_spans: Vec<Span<'static>> = Vec::new();

    if let Some(b) = vim_badge {
        left_spans.push(Span::styled(
            format!("[{b}] "),
            th.tone_style(SemanticTone::AccentPrimary, true),
        ));
    }
    if view.is_remote {
        left_spans.push(Span::styled("remote: ", th.muted_style()));
        left_spans.push(Span::styled(
            "ON",
            th.tone_style(SemanticTone::HealthyGreen, true),
        ));
        left_spans.push(Span::styled(" │ ", th.muted_style()));
    }

    if let Some(s) = summary {
        let model_clean = strip_ansi_and_controls(&s.model_name);
        let mode_tone = match s.mode {
            PermissionMode::Auto => SemanticTone::AccentPrimary,
            PermissionMode::Plan => SemanticTone::WarningAmber,
            PermissionMode::Default => SemanticTone::AccentSecondary,
        };
        left_spans.push(Span::styled(
            s.mode.as_str().to_string(),
            th.tone_style(mode_tone, false),
        ));
        left_spans.push(Span::styled(" · ", th.muted_style()));
        left_spans.push(Span::styled(
            model_clean,
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ));
        if session_supports_reasoning(replica, s) {
            left_spans.push(Span::styled(" · ", th.muted_style()));
            left_spans.push(Span::styled(
                s.effective_effort.as_str().to_string(),
                th.tone_style(SemanticTone::AccentPrimary, false),
            ));
        }
        if let Some(ref sw) = s.queued_switch {
            left_spans.push(Span::styled(
                format!(" -> next:{}", strip_ansi_and_controls(&sw.model_id)),
                th.muted_style(),
            ));
        }

        let ctx = crate::queries::telemetry::context_telemetry(
            s,
            &view.ui_config.auto_compact,
            &view.env_thresholds,
        );
        let health = crate::queries::telemetry::health_telemetry(Some(s), detail_margin);

        if health.pw_on {
            right_spans.push(Span::styled(
                "pw: ON",
                th.tone_style(SemanticTone::AccentSecondary, false),
            ));
            right_spans.push(Span::styled(" │ ", th.muted_style()));
        }
        right_spans.push(Span::styled("ctx: ", th.muted_style()));
        right_spans.push(Span::styled(
            format!("{}k/{}k ({}%)", ctx.used_k, ctx.denom_k, ctx.pct),
            th.tone_style(ctx.tone, ctx.tone == SemanticTone::CriticalRed),
        ));
    } else if let Some(draft) = view.draft() {
        let resolved_model =
            crate::reduce::action::find_draft_model(&replica.models, draft.model_id.as_deref());
        let model_clean = resolved_model
            .map(|m| strip_ansi_and_controls(&m.name))
            .or_else(|| draft.model_id.as_deref().map(strip_ansi_and_controls))
            .unwrap_or_else(|| "default".to_string());
        let mode_tone = match draft.mode {
            PermissionMode::Auto => SemanticTone::AccentPrimary,
            PermissionMode::Plan => SemanticTone::WarningAmber,
            PermissionMode::Default => SemanticTone::AccentSecondary,
        };
        left_spans.push(Span::styled(
            draft.mode.as_str().to_string(),
            th.tone_style(mode_tone, false),
        ));
        left_spans.push(Span::styled(" · ", th.muted_style()));
        left_spans.push(Span::styled(
            model_clean,
            Style::default().fg(to_ratatui_color(p.text_primary)),
        ));
        let supports_reasoning = resolved_model
            .is_some_and(crate::queries::catalog::model_supports_reasoning);
        if supports_reasoning && let Some(eff) = draft.desired_effort {
            left_spans.push(Span::styled(" · ", th.muted_style()));
            left_spans.push(Span::styled(
                eff.as_str().to_string(),
                th.tone_style(SemanticTone::AccentPrimary, false),
            ));
        }
        right_spans.push(Span::styled("ctx: 0%", th.muted_style()));
    } else {
        left_spans.push(Span::styled("idle", th.muted_style()));
        right_spans.push(Span::styled("ctx: 0%", th.muted_style()));
    }

    let left_w: usize = left_spans.iter().map(|s| s.content.width()).sum();
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    let line_spans = if right_w == 0 {
        clip_spans_to_width(left_spans, w)
    } else if left_w + 1 + right_w <= w {
        let mut out = left_spans;
        out.push(Span::raw(" ".repeat(w - left_w - right_w)));
        out.extend(right_spans);
        out
    } else if right_w + 9 <= w {
        let mut out = clip_spans_to_width(left_spans, w - right_w - 1);
        let fit_w: usize = out.iter().map(|s| s.content.width()).sum();
        out.push(Span::raw(" ".repeat(w.saturating_sub(fit_w + right_w).max(1))));
        out.extend(right_spans);
        out
    } else {
        let left_budget = if w <= 1 { w } else { (w / 2).max(1) };
        let mut out = clip_spans_to_width(left_spans, left_budget);
        let fit_w: usize = out.iter().map(|s| s.content.width()).sum();
        let right_fit = clip_spans_to_width(right_spans, w.saturating_sub(fit_w + 1));
        if !right_fit.is_empty() {
            let rfit_w: usize = right_fit.iter().map(|s| s.content.width()).sum();
            out.push(Span::raw(" ".repeat(w.saturating_sub(fit_w + rfit_w).max(1))));
            out.extend(right_fit);
        }
        out
    };

    frame.render_widget(
        Paragraph::new(Line::from(line_spans)).style(th.canvas_style()),
        area,
    );
}

fn clip_spans_to_width(spans: Vec<Span<'static>>, max_w: usize) -> Vec<Span<'static>> {
    let mut rem = max_w;
    let mut out = Vec::with_capacity(spans.len());
    for sp in spans {
        if rem == 0 {
            break;
        }
        let sw = sp.content.width();
        if sw <= rem {
            out.push(sp);
            rem -= sw;
        } else {
            let cut = trunc_to_width(&sp.content, rem);
            if !cut.is_empty() {
                out.push(Span::styled(cut, sp.style));
            }
            break;
        }
    }
    out
}
