use std::collections::HashMap;

use agy_protocol::session::ToolCallView;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::{ThemeStyles, to_ratatui_color};

const MAX_INLINE_DEPTH: usize = 8;
const MAX_BLOCK_DEPTH: usize = 6;

const NO_DOUBLE_STAR: u16 = 1 << 0;
const NO_TRIPLE_STAR: u16 = 1 << 1;
const NO_SINGLE_STAR: u16 = 1 << 2;
const NO_DOUBLE_UNDER: u16 = 1 << 3;
const NO_TRIPLE_UNDER: u16 = 1 << 4;
const NO_SINGLE_UNDER: u16 = 1 << 5;
const NO_STRIKE: u16 = 1 << 6;
const NO_CLOSE_BRACKET: u16 = 1 << 7;
const NO_LINK_JOIN: u16 = 1 << 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    File {
        raw_path: String,
        line_start: Option<u32>,
        line_end: Option<u32>,
    },
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineLinkSpan {
    pub col_start: u16,
    pub col_width: u16,
    pub target: LinkTarget,
    pub can_open: bool,
}

#[derive(Default, Clone, Copy)]
pub struct MarkdownLinkCtx<'a> {
    pub unique_used_by_basename: Option<&'a HashMap<String, String>>,
}

#[derive(Debug, Clone)]
pub struct CodeHeaderSpec {
    pub prefix_spans: Vec<Span<'static>>,
    pub lang: String,
    pub body_w: usize,
}

#[derive(Debug, Clone)]
pub enum FormattedBlock {
    Line {
        line: Line<'static>,
        plain: String,
        links: Vec<LineLinkSpan>,
    },
    CodeHeader {
        line: Line<'static>,
        plain: String,
        copy_payload: String,
        copy_col_start: u16,
        copy_width: u16,
        spec: CodeHeaderSpec,
    },
}

fn simple_line(line: Line<'static>, plain: String) -> FormattedBlock {
    FormattedBlock::Line {
        line,
        plain,
        links: Vec::new(),
    }
}

#[derive(Debug, Clone)]
enum InlineToken {
    Span(Span<'static>, Option<LinkTarget>),
    HardBreak,
}

#[derive(Default)]
struct InlineCtx {
    no_close: u16,
    failed_bt_mask: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct ListItemCtx {
    marker_indent: usize,
    cont_width: usize,
}

/// Strips ANSI CSI/OSC/DCS/SOS/PM/APC escape sequences and non-whitespace control chars.
/// Converts `\t` to four spaces and preserves `\n`.
pub fn strip_ansi_clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();

    let consume_st_string = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        while let Some(next) = chars.next() {
            if next == '\x07' || next == '\u{009c}' {
                break;
            }
            if next == '\x1b' && chars.peek() == Some(&'\\') {
                let _ = chars.next();
                break;
            }
        }
    };

    let consume_csi = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        while chars
            .peek()
            .is_some_and(|&ch| ('\x20'..='\x3f').contains(&ch))
        {
            let _ = chars.next();
        }
        if chars
            .peek()
            .is_some_and(|&ch| ('\x40'..='\x7e').contains(&ch))
        {
            let _ = chars.next();
        }
    };

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    consume_csi(&mut chars);
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    let _ = chars.next();
                    consume_st_string(&mut chars);
                }
                Some(_) => {
                    let _ = chars.next();
                }
                None => break,
            }
            continue;
        }

        if c == '\u{009b}' {
            consume_csi(&mut chars);
            continue;
        }

        if matches!(
            c,
            '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}'
        ) {
            consume_st_string(&mut chars);
            continue;
        }

        if c == '\t' {
            out.push_str("    ");
        } else if c == '\n' || !c.is_control() {
            out.push(c);
        }
    }

    out
}

/// Propagates row background or `REVERSED` modifier onto child spans and pads
/// to `width` display columns while returning a `.trim_end()` plain string.
pub fn pad_line_full_width(
    line: Line<'static>,
    width: usize,
    row_style: Style,
    no_bg: bool,
    propagate_reverse: bool,
) -> (Line<'static>, String) {
    let raw_plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let plain = raw_plain.trim_end().to_string();
    let used_w: usize = line
        .spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();

    let mut spans: Vec<Span<'static>> = line
        .spans
        .into_iter()
        .map(|mut span| {
            if !no_bg
                && let Some(bg) = row_style.bg
            {
                span.style = span.style.bg(bg);
            }
            if no_bg && propagate_reverse && row_style.add_modifier.contains(Modifier::REVERSED) {
                span.style = span.style.add_modifier(Modifier::REVERSED);
            }
            span
        })
        .collect();

    if used_w < width {
        spans.push(Span::styled(" ".repeat(width - used_w), row_style));
    }

    (Line::from(spans).style(row_style), plain)
}

pub fn format_relative_age(updated_at_ms: u64, now_ms: u64) -> String {
    if updated_at_ms == 0 {
        return String::new();
    }
    let diff_ms = now_ms.saturating_sub(updated_at_ms);
    if diff_ms < 60_000 {
        "now".to_string()
    } else if diff_ms < 3_600_000 {
        format!("{}m", diff_ms / 60_000)
    } else if diff_ms < 86_400_000 {
        format!("{}h", diff_ms / 3_600_000)
    } else {
        format!("{}d", diff_ms / 86_400_000)
    }
}

pub fn extract_thought_summary(thought: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }

    let cleaned = strip_ansi_clean(thought);
    let Some(first_line) = cleaned.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return String::new();
    };

    let stripped_lead = first_line
        .trim_start_matches(|c: char| c == '#' || c == '-' || c.is_whitespace())
        .trim();

    let preferred = if let Some(rest) = stripped_lead.strip_prefix("**")
        && let Some(end) = rest.find("**")
    {
        let inner = rest[..end].trim();
        if !inner.is_empty() {
            inner
        } else {
            stripped_lead
        }
    } else {
        stripped_lead
    };

    let normalized = preferred
        .trim_start_matches(|c: char| c == '#' || c == '*' || c == '-' || c.is_whitespace())
        .trim_end_matches('*')
        .trim();

    truncate_display_width(normalized, max_w)
}

pub fn tool_call_glyph<'a>(
    tc: &ToolCallView,
    spinner: &'a str,
    th: &ThemeStyles,
) -> (&'a str, Style) {
    let st = tc.status.to_ascii_lowercase();
    let p = &th.palette;

    if st == "running" || st == "pending" || st == "in_progress" {
        (spinner, Style::default().fg(to_ratatui_color(p.accent_primary)))
    } else if st == "failed" || st == "error" {
        (
            "✗",
            Style::default()
                .fg(to_ratatui_color(p.alert_red))
                .add_modifier(Modifier::BOLD),
        )
    } else {
        ("·", th.faint_style())
    }
}

fn is_escapable_punct(b: u8) -> bool {
    matches!(
        b,
        b'*' | b'_'
            | b'`'
            | b'\\'
            | b'['
            | b']'
            | b'|'
            | b'~'
            | b'#'
            | b'>'
            | b'-'
            | b'+'
            | b'.'
            | b'!'
            | b'('
            | b')'
            | b'<'
            | b':'
            | b'/'
    )
}

fn match_br_tag(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' {
        return None;
    }
    if !bytes[1].eq_ignore_ascii_case(&b'b') || !bytes[2].eq_ignore_ascii_case(&b'r') {
        return None;
    }
    let mut i = 3;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'/' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'>' {
        Some(i + 1)
    } else {
        None
    }
}

fn count_run(bytes: &[u8], start: usize, ch: u8) -> usize {
    let mut n = 0;
    while start + n < bytes.len() && bytes[start + n] == ch {
        n += 1;
    }
    n
}

fn find_matching_backticks(s: &str, start_after_open: usize, run_len: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start_after_open;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let n = count_run(bytes, i, b'`');
            if n == run_len {
                return Some(i);
            }
            i += n;
        } else {
            i += 1;
        }
    }
    None
}

fn trim_code_span_padding(inner: &str) -> &str {
    if inner.len() >= 2
        && inner.starts_with(' ')
        && inner.ends_with(' ')
        && inner.bytes().any(|b| b != b' ')
    {
        &inner[1..inner.len() - 1]
    } else {
        inner
    }
}

fn style_for_inline_code(base: Style, th: &ThemeStyles) -> Style {
    let mut code_style = th.inline_code_style();
    code_style.add_modifier |= base.add_modifier
        & (Modifier::BOLD | Modifier::ITALIC | Modifier::CROSSED_OUT | Modifier::UNDERLINED);
    let canvas_bg = to_ratatui_color(th.palette.canvas_bg);
    if !th.palette.no_bg
        && let Some(bg) = base.bg
        && bg != canvas_bg
    {
        code_style = code_style.bg(bg);
    }
    code_style
}

fn skip_backtick_span(s: &str, i: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let run = count_run(bytes, i, b'`');
    if run == 0 {
        return None;
    }
    find_matching_backticks(s, i + run, run).map(|close| close + run)
}

fn parse_link_dest_and_end(after_paren: &str) -> Option<(&str, usize)> {
    let bytes = after_paren.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }

    let (dest_start, dest_end, mut pos) = if bytes[i] == b'<' {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != b'>' && bytes[i] != b'\n' {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii() {
                i += 2;
            } else {
                i += 1;
            }
        }
        if i >= bytes.len() || bytes[i] != b'>' {
            return None;
        }
        (start, i, i + 1)
    } else {
        let start = i;
        let mut depth = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii() {
                i += 2;
                continue;
            }
            if b == b'(' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                i += 1;
                continue;
            }
            if b.is_ascii_whitespace() {
                break;
            }
            i += 1;
        }
        (start, i, i)
    };

    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }

    // Optional link title: "title", 'title', or (title).
    if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'' | b'(') {
        let close_ch = if bytes[pos] == b'(' { b')' } else { bytes[pos] };
        pos += 1;
        while pos < bytes.len() {
            if bytes[pos] == b'\\' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii() {
                pos += 2;
                continue;
            }
            if bytes[pos] == close_ch {
                pos += 1;
                break;
            }
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }

    if pos >= bytes.len() || bytes[pos] != b')' {
        return None;
    }
    Some((&after_paren[dest_start..dest_end], pos + 1))
}

fn scan_link_at<'a>(
    s: &'a str,
    open_bracket: usize,
    ctx: &mut InlineCtx,
) -> Option<(&'a str, &'a str, usize)> {
    if ctx.no_close & (NO_CLOSE_BRACKET | NO_LINK_JOIN) != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = open_bracket + 1;
    let mut depth = 0usize;
    let mut saw_any_close = false;
    let mut saw_any_join = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            if let Some(after) = skip_backtick_span(s, i) {
                i = after;
                continue;
            }
            i += count_run(bytes, i, b'`');
            continue;
        }
        if b == b'[' {
            depth += 1;
            i += 1;
            continue;
        }
        if b == b']' {
            saw_any_close = true;
            if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                saw_any_join = true;
            }
            if depth == 0 {
                if i + 1 < bytes.len()
                    && bytes[i + 1] == b'('
                    && let Some((dest, rel_end)) = parse_link_dest_and_end(&s[i + 2..])
                {
                    let label = &s[open_bracket + 1..i];
                    return Some((label, dest, i + 2 + rel_end));
                }
                return None;
            }
            depth -= 1;
            i += 1;
            continue;
        }
        i += 1;
    }

    if !saw_any_close {
        ctx.no_close |= NO_CLOSE_BRACKET;
    } else if !saw_any_join {
        ctx.no_close |= NO_LINK_JOIN;
    }
    None
}

fn unescape_link_dest(dest: &str) -> String {
    let bytes = dest.as_bytes();
    let mut out = String::with_capacity(dest.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 1 < bytes.len()
            && is_escapable_punct(bytes[i + 1])
        {
            out.push(bytes[i + 1] as char);
            i += 2;
        } else if let Some(ch) = dest[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn percent_decode_link_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            let byte = ((hi << 4) | lo) as u8;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return None;
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn parse_line_numbers(spec: &str) -> Option<(u32, Option<u32>)> {
    if let Some((a, b)) = spec.split_once('-') {
        let b_num = b.strip_prefix('L').or_else(|| b.strip_prefix('l')).unwrap_or(b);
        if a.is_empty()
            || b_num.is_empty()
            || !a.bytes().all(|c| c.is_ascii_digit())
            || !b_num.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let start: u32 = a.parse().ok()?;
        let end: u32 = b_num.parse().ok()?;
        if start == 0 || end == 0 {
            return None;
        }
        Some((start, Some(end)))
    } else if !spec.is_empty() && spec.bytes().all(|c| c.is_ascii_digit()) {
        let start: u32 = spec.parse().ok()?;
        if start == 0 {
            return None;
        }
        Some((start, None))
    } else {
        None
    }
}

/// Splits an optional `#L10[-L20]`, `:10[-20]`, or `:line:col` line range suffix.
/// Rejects line `0` and ignores `::` sequences (such as Rust module paths).
pub fn parse_line_range_suffix(s: &str) -> (&str, Option<u32>, Option<u32>) {
    if let Some((base, frag)) = s.rsplit_once('#')
        && !base.is_empty()
        && let Some(after_l) = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))
        && let Some((start, end)) = parse_line_numbers(after_l)
    {
        return (base, Some(start), end);
    }
    if let Some((base, tail)) = s.rsplit_once(':')
        && !base.is_empty()
        && !base.ends_with(':')
        && let Some((start, end)) = parse_line_numbers(tail)
    {
        if end.is_none()
            && let Some((line_base, line_str)) = base.rsplit_once(':')
            && !line_base.is_empty()
            && !line_base.ends_with(':')
            && let Some((line_num, None)) = parse_line_numbers(line_str)
        {
            return (line_base, Some(line_num), None);
        }
        return (base, Some(start), end);
    }
    (s, None, None)
}

fn has_file_extension_token(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    if let Some((stem, ext)) = base.rsplit_once('.') {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 16
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    } else {
        false
    }
}

fn is_disallowed_link_scheme(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("conversation://")
}

pub fn parse_markdown_link_target(dest: &str) -> Option<LinkTarget> {
    let trimmed = dest.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if is_disallowed_link_scheme(trimmed) {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let min_len = if trimmed.starts_with("https://") {
            "https://".len()
        } else {
            "http://".len()
        };
        if trimmed.len() > min_len && !trimmed.chars().any(char::is_whitespace) {
            return Some(LinkTarget::Url(trimmed.to_string()));
        }
        return None;
    }
    if trimmed.starts_with("file://") {
        let (without_frag, frag) = match trimmed.rsplit_once('#') {
            Some((b, f)) => (b, Some(f)),
            None => (trimmed, None),
        };
        let rest = without_frag
            .strip_prefix("file://localhost/")
            .or_else(|| without_frag.strip_prefix("file:///"))
            .map(|r| format!("/{r}"))?;
        let decoded = percent_decode_link_utf8(&rest)?;
        if decoded.is_empty() || decoded.chars().any(char::is_control) {
            return None;
        }
        let (line_start, line_end) = frag
            .and_then(|f| f.strip_prefix('L').or_else(|| f.strip_prefix('l')))
            .and_then(parse_line_numbers)
            .map(|(s, e)| (Some(s), e))
            .unwrap_or((None, None));
        return Some(LinkTarget::File {
            raw_path: decoded,
            line_start,
            line_end,
        });
    }
    if trimmed.contains("://") || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let (path_part, line_start, line_end) = parse_line_range_suffix(trimmed);
    if path_part.is_empty() || path_part.chars().any(char::is_control) {
        return None;
    }
    let looks_local = path_part.starts_with('/')
        || path_part.starts_with("~/")
        || path_part.starts_with("./")
        || path_part.starts_with("../")
        || path_part.contains('/')
        || has_file_extension_token(path_part);
    if !looks_local {
        return None;
    }
    Some(LinkTarget::File {
        raw_path: path_part.to_string(),
        line_start,
        line_end,
    })
}

fn parse_backtick_file_target(inner: &str, link_ctx: &MarkdownLinkCtx<'_>) -> Option<LinkTarget> {
    let trimmed = inner.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    '\'' | '"' | '|' | '&' | ';' | '$' | '<' | '>' | '{' | '}' | '*' | '?'
                )
        })
    {
        return None;
    }
    if trimmed.starts_with("file://") {
        return parse_markdown_link_target(trimmed);
    }
    if trimmed.contains("://") {
        return None;
    }
    let (path_part, line_start, line_end) = parse_line_range_suffix(trimmed);
    if path_part.is_empty() || path_part.contains("::") {
        return None;
    }
    let explicit_path = path_part.starts_with('/')
        || path_part.starts_with("~/")
        || path_part.starts_with("./")
        || path_part.starts_with("../")
        || path_part.contains('/');
    if explicit_path {
        if path_part.ends_with('/') {
            return None;
        }
        return Some(LinkTarget::File {
            raw_path: path_part.to_string(),
            line_start,
            line_end,
        });
    }
    if let Some(map) = link_ctx.unique_used_by_basename
        && let Some(full_path) = map.get(path_part)
    {
        return Some(LinkTarget::File {
            raw_path: full_path.clone(),
            line_start,
            line_end,
        });
    }
    None
}

fn extract_line_fragment(dest: &str) -> Option<String> {
    let (_, frag) = dest.rsplit_once('#')?;
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    let (start, end) = parse_line_numbers(rest)?;
    match end {
        Some(e) => Some(format!(":{start}-{e}")),
        None => Some(format!(":{start}")),
    }
}

fn label_has_line_ref(label_plain: &str, line_ref: &str) -> bool {
    if label_plain.contains(line_ref) {
        return true;
    }
    let digits = line_ref.trim_start_matches(':');
    label_plain.contains(&format!("#L{digits}"))
        || label_plain.contains(&format!("L{digits}"))
}

fn scan_bare_url_end(rest: &str) -> usize {
    let mut end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))
        .unwrap_or(rest.len());
    while end > 0 {
        let cand = &rest[..end];
        let Some(last) = cand.chars().next_back() else {
            break;
        };
        if last == ')' {
            let opens = cand.bytes().filter(|&b| b == b'(').count();
            let closes = cand.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
                continue;
            }
            break;
        }
        if matches!(last, '.' | ',' | ';' | ':' | ']' | '"' | '\'') {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn find_delim_close(
    s: &str,
    marker: char,
    want_len: usize,
    require_word_boundary: bool,
) -> Option<usize> {
    let bytes = s.as_bytes();
    let m_byte = marker as u8;
    let mut i = 0;
    let mut single_count = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            if let Some(after) = skip_backtick_span(s, i) {
                i = after;
                continue;
            }
            i += count_run(bytes, i, b'`');
            continue;
        }
        if b == b'[' {
            let mut tmp_ctx = InlineCtx::default();
            if let Some((_, _, after)) = scan_link_at(s, i, &mut tmp_ctx) {
                i = after;
                continue;
            }
            i += 1;
            continue;
        }
        if b == m_byte {
            let run = count_run(bytes, i, m_byte);
            let prev_char = s[..i].chars().next_back();
            let next_char = s[i + run..].chars().next();
            let prev_ok = prev_char.is_some_and(|c| !c.is_whitespace());
            let boundary_ok =
                !require_word_boundary || next_char.is_none_or(|c| !c.is_alphanumeric());

            if want_len == 3 && run >= 3 && prev_ok && boundary_ok && i > 0 {
                return Some(i + run - 3);
            }
            if want_len == 2 && run >= 2 && prev_ok && boundary_ok && i > 0 {
                if run >= 3 && single_count % 2 == 1 {
                    return Some(i + run - 2);
                }
                return Some(i);
            }
            if want_len == 1 {
                if run == 1 && prev_ok && boundary_ok && i > 0 {
                    return Some(i);
                }
                if run >= 3 && prev_ok && boundary_ok && i > 0 {
                    return Some(i);
                }
                i += run;
                continue;
            }
            if want_len == 2 && run == 1 {
                single_count += 1;
            }
            i += run;
            continue;
        }
        if let Some(ch) = s[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    None
}

fn push_inline_span(
    tokens: &mut Vec<InlineToken>,
    text: String,
    style: Style,
    link: Option<LinkTarget>,
) {
    if text.is_empty() {
        return;
    }
    if let Some(InlineToken::Span(prev, prev_link)) = tokens.last_mut()
        && prev.style == style
        && *prev_link == link
    {
        let mut merged = prev.content.to_string();
        merged.push_str(&text);
        prev.content = merged.into();
        return;
    }
    tokens.push(InlineToken::Span(Span::styled(text, style), link));
}

fn flush_buf(buf: &mut String, tokens: &mut Vec<InlineToken>, style: Style) {
    if !buf.is_empty() {
        push_inline_span(tokens, std::mem::take(buf), style, None);
    }
}

fn tokens_plain_text(tokens: &[InlineToken]) -> String {
    let mut out = String::new();
    for tok in tokens {
        match tok {
            InlineToken::Span(sp, _) => out.push_str(sp.content.as_ref()),
            InlineToken::HardBreak => out.push(' '),
        }
    }
    out
}

fn parse_inline_tokens(
    text: &str,
    base: Style,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
    depth: usize,
) -> Vec<InlineToken> {
    if depth >= MAX_INLINE_DEPTH || text.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![InlineToken::Span(Span::styled(text.to_string(), base), None)]
        };
    }

    let mut tokens = Vec::new();
    let mut buf = String::new();
    let mut ctx = InlineCtx::default();
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &text[i..];
        let b = bytes[i];

        if b == b'\\' && i + 1 < bytes.len() && is_escapable_punct(bytes[i + 1]) {
            buf.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }

        if b == b'<' {
            if let Some(br_len) = match_br_tag(rest) {
                flush_buf(&mut buf, &mut tokens, base);
                tokens.push(InlineToken::HardBreak);
                i += br_len;
                continue;
            }
            if (rest.starts_with("<https://") || rest.starts_with("<http://"))
                && let Some(gt) = rest.find('>')
            {
                let url = &rest[1..gt];
                if !url.chars().any(char::is_whitespace) && url.len() > "http://".len() {
                    flush_buf(&mut buf, &mut tokens, base);
                    let target = parse_markdown_link_target(url);
                    push_inline_span(
                        &mut tokens,
                        url.to_string(),
                        base.fg(to_ratatui_color(th.palette.accent_primary))
                            .add_modifier(Modifier::UNDERLINED),
                        target,
                    );
                    i += gt + 1;
                    continue;
                }
            }
        }

        if b == b'`' {
            let run = count_run(bytes, i, b'`');
            let cached_fail = run <= 64 && (ctx.failed_bt_mask & (1u64 << (run - 1))) != 0;
            if !cached_fail
                && let Some(close) = find_matching_backticks(text, i + run, run)
            {
                flush_buf(&mut buf, &mut tokens, base);
                let inner = trim_code_span_padding(&text[i + run..close]);
                let target = parse_backtick_file_target(inner, link_ctx);
                push_inline_span(
                    &mut tokens,
                    inner.to_string(),
                    style_for_inline_code(base, th),
                    target,
                );
                i = close + run;
                continue;
            }
            if run <= 64 {
                ctx.failed_bt_mask |= 1u64 << (run - 1);
            }
            buf.push_str(&text[i..i + run]);
            i += run;
            continue;
        }

        if b == b'!'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'['
            && let Some((alt, raw_dest, end_pos)) = scan_link_at(text, i + 1, &mut ctx)
        {
            flush_buf(&mut buf, &mut tokens, base);
            let dest = unescape_link_dest(raw_dest);
            let target = parse_markdown_link_target(&dest);
            let label = if alt.trim().is_empty() {
                "[image]".to_string()
            } else {
                format!("[img: {}]", alt.trim())
            };
            push_inline_span(
                &mut tokens,
                label,
                base.fg(to_ratatui_color(th.palette.accent_secondary)),
                target,
            );
            i = end_pos;
            continue;
        }

        if b == b'['
            && let Some((label, raw_dest, end_pos)) = scan_link_at(text, i, &mut ctx)
        {
            flush_buf(&mut buf, &mut tokens, base);
            let dest = unescape_link_dest(raw_dest);
            let target = parse_markdown_link_target(&dest);
            let link_style = base
                .fg(to_ratatui_color(th.palette.accent_primary))
                .add_modifier(Modifier::UNDERLINED);
            let label_tokens = parse_inline_tokens(label, link_style, th, link_ctx, depth + 1);
            let label_plain = tokens_plain_text(&label_tokens);
            let label_trim = label_plain.trim();

            if label_tokens.is_empty() {
                push_inline_span(&mut tokens, dest, link_style, target);
            } else {
                for tok in label_tokens {
                    match tok {
                        InlineToken::Span(sp, _) => push_inline_span(
                            &mut tokens,
                            sp.content.into_owned(),
                            sp.style,
                            target.clone(),
                        ),
                        InlineToken::HardBreak => tokens.push(InlineToken::HardBreak),
                    }
                }
                let muted_suffix_style = {
                    let mut st = th.muted_style();
                    if !th.palette.no_bg
                        && let Some(bg) = base.bg
                        && bg != to_ratatui_color(th.palette.canvas_bg)
                    {
                        st = st.bg(bg);
                    }
                    st
                };
                if dest.starts_with("file://") || dest.starts_with("conversation://") {
                    if let Some(line_ref) = extract_line_fragment(&dest)
                        && !label_has_line_ref(label_trim, &line_ref)
                    {
                        push_inline_span(&mut tokens, line_ref, muted_suffix_style, target);
                    }
                } else if dest.starts_with("http://")
                    || dest.starts_with("https://")
                    || dest.starts_with("mailto:")
                {
                    let cmp = dest.strip_prefix("mailto:").unwrap_or(&dest);
                    if label_trim != dest && label_trim != cmp {
                        push_inline_span(
                            &mut tokens,
                            format!(" ({dest})"),
                            muted_suffix_style,
                            target,
                        );
                    }
                } else if !dest.is_empty() && label_trim != dest && !label_trim.contains(&dest) {
                    push_inline_span(
                        &mut tokens,
                        format!(" ({dest})"),
                        muted_suffix_style,
                        target,
                    );
                }
            }
            i = end_pos;
            continue;
        }

        if b == b'~' && rest.starts_with("~~") && ctx.no_close & NO_STRIKE == 0 {
            let after = &rest[2..];
            if let Some(rel_end) = find_delim_close(after, '~', 2, false) {
                flush_buf(&mut buf, &mut tokens, base);
                let inner_tokens = parse_inline_tokens(
                    &after[..rel_end],
                    base.add_modifier(Modifier::CROSSED_OUT),
                    th,
                    link_ctx,
                    depth + 1,
                );
                for tok in inner_tokens {
                    match tok {
                        InlineToken::Span(sp, lk) => {
                            push_inline_span(&mut tokens, sp.content.into_owned(), sp.style, lk)
                        }
                        InlineToken::HardBreak => tokens.push(InlineToken::HardBreak),
                    }
                }
                i += 2 + rel_end + 2;
                continue;
            }
            ctx.no_close |= NO_STRIKE;
        }

        if b == b'*' || b == b'_' {
            let m_ch = b as char;
            let is_under = b == b'_';
            let run = count_run(bytes, i, b);
            let prev_alnum = is_under
                && text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            let after_first_ok = |len: usize| -> bool {
                rest[len..]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace())
            };

            if !prev_alnum {
                let (no_tri, no_dbl, no_sgl) = if is_under {
                    (NO_TRIPLE_UNDER, NO_DOUBLE_UNDER, NO_SINGLE_UNDER)
                } else {
                    (NO_TRIPLE_STAR, NO_DOUBLE_STAR, NO_SINGLE_STAR)
                };

                if run >= 3 && ctx.no_close & no_tri == 0 && after_first_ok(3) {
                    let after = &rest[3..];
                    if let Some(rel_end) = find_delim_close(after, m_ch, 3, is_under) {
                        flush_buf(&mut buf, &mut tokens, base);
                        let style = base.add_modifier(Modifier::BOLD | Modifier::ITALIC);
                        for tok in parse_inline_tokens(&after[..rel_end], style, th, link_ctx, depth + 1) {
                            match tok {
                                InlineToken::Span(sp, lk) => {
                                    push_inline_span(&mut tokens, sp.content.into_owned(), sp.style, lk)
                                }
                                InlineToken::HardBreak => tokens.push(InlineToken::HardBreak),
                            }
                        }
                        i += 3 + rel_end + 3;
                        continue;
                    }
                    ctx.no_close |= no_tri;
                }

                if run >= 2 && ctx.no_close & no_dbl == 0 && after_first_ok(2) {
                    let after = &rest[2..];
                    if let Some(rel_end) = find_delim_close(after, m_ch, 2, is_under) {
                        flush_buf(&mut buf, &mut tokens, base);
                        let style = base.add_modifier(Modifier::BOLD);
                        for tok in parse_inline_tokens(&after[..rel_end], style, th, link_ctx, depth + 1) {
                            match tok {
                                InlineToken::Span(sp, lk) => {
                                    push_inline_span(&mut tokens, sp.content.into_owned(), sp.style, lk)
                                }
                                InlineToken::HardBreak => tokens.push(InlineToken::HardBreak),
                            }
                        }
                        i += 2 + rel_end + 2;
                        continue;
                    }
                    ctx.no_close |= no_dbl;
                }

                if run == 1 && ctx.no_close & no_sgl == 0 && after_first_ok(1) {
                    let after = &rest[1..];
                    if let Some(rel_end) = find_delim_close(after, m_ch, 1, is_under) {
                        flush_buf(&mut buf, &mut tokens, base);
                        let style = base.add_modifier(Modifier::ITALIC);
                        for tok in parse_inline_tokens(&after[..rel_end], style, th, link_ctx, depth + 1) {
                            match tok {
                                InlineToken::Span(sp, lk) => {
                                    push_inline_span(&mut tokens, sp.content.into_owned(), sp.style, lk)
                                }
                                InlineToken::HardBreak => tokens.push(InlineToken::HardBreak),
                            }
                        }
                        i += 1 + rel_end + 1;
                        continue;
                    }
                    ctx.no_close |= no_sgl;
                }
            }

            if run >= 2 {
                buf.push_str(&text[i..i + run]);
                i += run;
                continue;
            }
        }

        if b == b'h' && (rest.starts_with("https://") || rest.starts_with("http://")) {
            let end = scan_bare_url_end(rest);
            let min_len = if rest.starts_with("https://") {
                "https://".len()
            } else {
                "http://".len()
            };
            if end > min_len {
                flush_buf(&mut buf, &mut tokens, base);
                let url = &rest[..end];
                let target = parse_markdown_link_target(url);
                push_inline_span(
                    &mut tokens,
                    url.to_string(),
                    base.fg(to_ratatui_color(th.palette.accent_primary))
                        .add_modifier(Modifier::UNDERLINED),
                    target,
                );
                i += end;
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            buf.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    flush_buf(&mut buf, &mut tokens, base);
    tokens
}

/// Parses inline markdown (`code`, `**bold**`, `*italic*`, `~~strike~~`, links, images, URLs).
/// Leaves unmatched delimiters literal and never panics on multi-byte UTF-8.
pub fn parse_inline_md_v2(text: &str, base: Style, th: &ThemeStyles) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let link_ctx = MarkdownLinkCtx::default();
    for tok in parse_inline_tokens(text, base, th, &link_ctx, 0) {
        match tok {
            InlineToken::Span(sp, _) => push_span_merged(&mut out, sp.content.into_owned(), sp.style),
            InlineToken::HardBreak => push_span_merged(&mut out, " ".to_string(), base),
        }
    }
    out
}

fn push_span_merged(out: &mut Vec<Span<'static>>, text: String, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(prev) = out.last_mut()
        && prev.style == style
    {
        let mut merged = prev.content.to_string();
        merged.push_str(&text);
        prev.content = merged.into();
        return;
    }
    out.push(Span::styled(text, style));
}

type LinkedSpan = (Span<'static>, Option<LinkTarget>);

fn push_linked_span_merged(
    out: &mut Vec<LinkedSpan>,
    text: String,
    style: Style,
    link: Option<LinkTarget>,
) {
    if text.is_empty() {
        return;
    }
    if let Some((prev, prev_link)) = out.last_mut()
        && prev.style == style
        && *prev_link == link
    {
        let mut merged = prev.content.to_string();
        merged.push_str(&text);
        prev.content = merged.into();
        return;
    }
    out.push((Span::styled(text, style), link));
}

type StyledChar = (char, Style, Option<LinkTarget>);

fn split_styled_chars_width(chars: &[StyledChar], max_w: usize) -> Vec<Vec<LinkedSpan>> {
    let mut lines = Vec::new();
    let mut cur: Vec<LinkedSpan> = Vec::new();
    let mut used = 0usize;

    for (ch, st, lk) in chars {
        let cw = UnicodeWidthChar::width(*ch).unwrap_or(0);
        if used + cw > max_w && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            used = 0;
        }
        push_linked_span_merged(&mut cur, ch.to_string(), *st, lk.clone());
        used += cw;
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

type StyledAtom = (bool, Vec<StyledChar>, usize);

fn wrap_single_logical_line(
    spans: &[LinkedSpan],
    max_w: usize,
    base: Style,
) -> Vec<Vec<LinkedSpan>> {
    let w = max_w.max(1);
    let mut atoms: Vec<StyledAtom> = Vec::new();

    for (sp, lk) in spans {
        for ch in sp.content.chars() {
            let is_ws = ch.is_whitespace();
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if let Some((prev_ws, chars, width)) = atoms.last_mut()
                && *prev_ws == is_ws
            {
                chars.push((ch, sp.style, lk.clone()));
                *width += cw;
            } else {
                atoms.push((is_ws, vec![(ch, sp.style, lk.clone())], cw));
            }
        }
    }

    if atoms.is_empty() {
        return vec![Vec::new()];
    }

    // Preserve capped intentional leading spaces.
    let mut lines: Vec<Vec<LinkedSpan>> = Vec::new();
    let mut cur: Vec<LinkedSpan> = Vec::new();
    let mut used = 0usize;
    let mut idx = 0usize;

    if let Some((true, ws_chars, _)) = atoms.first() {
        let cap = w.saturating_sub(4);
        let keep = ws_chars.len().min(cap);
        if keep > 0 {
            push_linked_span_merged(&mut cur, " ".repeat(keep), base, None);
            used = keep;
        }
        idx = 1;
    }

    let mut pending_ws: Option<(Vec<StyledChar>, usize)> = None;

    while idx < atoms.len() {
        let (is_ws, ref chars, aw) = atoms[idx];
        idx += 1;
        if is_ws {
            if used > 0 {
                pending_ws = Some((chars.clone(), aw));
            }
            continue;
        }

        if let Some((ws_chars, ws_w)) = pending_ws.take() {
            if used + ws_w + aw <= w {
                for (ch, st, lk) in ws_chars {
                    push_linked_span_merged(&mut cur, ch.to_string(), st, lk);
                }
                used += ws_w;
            } else {
                lines.push(std::mem::take(&mut cur));
                used = 0;
            }
        }

        if used + aw <= w {
            for (ch, st, lk) in chars {
                push_linked_span_merged(&mut cur, ch.to_string(), *st, lk.clone());
            }
            used += aw;
        } else if used == 0 {
            let mut chunks = split_styled_chars_width(chars, w);
            if let Some(last) = chunks.pop() {
                lines.extend(chunks);
                used = last
                    .iter()
                    .map(|(sp, _)| UnicodeWidthStr::width(sp.content.as_ref()))
                    .sum();
                cur = last;
            }
        } else {
            lines.push(std::mem::take(&mut cur));
            if aw <= w {
                for (ch, st, lk) in chars {
                    push_linked_span_merged(&mut cur, ch.to_string(), *st, lk.clone());
                }
                used = aw;
            } else {
                let mut chunks = split_styled_chars_width(chars, w);
                if let Some(last) = chunks.pop() {
                    lines.extend(chunks);
                    used = last
                        .iter()
                        .map(|(sp, _)| UnicodeWidthStr::width(sp.content.as_ref()))
                        .sum();
                    cur = last;
                }
            }
        }
    }

    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

fn wrap_inline_tokens(
    tokens: &[InlineToken],
    max_w: usize,
    base: Style,
) -> Vec<Vec<LinkedSpan>> {
    let mut logical_lines: Vec<Vec<LinkedSpan>> = vec![Vec::new()];
    for tok in tokens {
        match tok {
            InlineToken::Span(sp, lk) => {
                if let Some(cur) = logical_lines.last_mut() {
                    push_linked_span_merged(cur, sp.content.to_string(), sp.style, lk.clone());
                }
            }
            InlineToken::HardBreak => logical_lines.push(Vec::new()),
        }
    }

    let mut out = Vec::new();
    for line in logical_lines {
        out.extend(wrap_single_logical_line(&line, max_w, base));
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

pub fn wrap_inline_markdown_with_links(
    text: &str,
    max_w: usize,
    base: Style,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
) -> Vec<(Vec<Span<'static>>, Vec<LineLinkSpan>)> {
    let tokens = parse_inline_tokens(text, base, th, link_ctx, 0);
    wrap_inline_tokens(&tokens, max_w, base)
        .into_iter()
        .map(linked_spans_to_line_parts)
        .collect()
}

pub fn wrap_inline_markdown(
    text: &str,
    max_w: usize,
    base: Style,
    th: &ThemeStyles,
) -> Vec<Vec<Span<'static>>> {
    let tokens = parse_inline_tokens(text, base, th, &MarkdownLinkCtx::default(), 0);
    wrap_inline_tokens(&tokens, max_w, base)
        .into_iter()
        .map(|row| {
            let mut spans = Vec::new();
            for (sp, _) in row {
                push_span_merged(&mut spans, sp.content.into_owned(), sp.style);
            }
            spans
        })
        .collect()
}

fn linked_spans_to_line_parts(items: Vec<LinkedSpan>) -> (Vec<Span<'static>>, Vec<LineLinkSpan>) {
    let mut spans = Vec::new();
    let mut links: Vec<LineLinkSpan> = Vec::new();
    let mut col = 0usize;

    for (sp, lk) in items {
        let w = UnicodeWidthStr::width(sp.content.as_ref());
        if let Some(target) = lk
            && w > 0
        {
            let col_u16 = col.min(u16::MAX as usize) as u16;
            let w_u16 = w.min(u16::MAX as usize) as u16;
            if let Some(prev) = links.last_mut()
                && prev.target == target
                && prev.col_start.saturating_add(prev.col_width) == col_u16
            {
                prev.col_width = prev.col_width.saturating_add(w_u16);
            } else {
                links.push(LineLinkSpan {
                    col_start: col_u16,
                    col_width: w_u16,
                    target,
                    can_open: true,
                });
            }
        }
        col = col.saturating_add(w);
        push_span_merged(&mut spans, sp.content.into_owned(), sp.style);
    }

    (spans, links)
}

fn spans_plain(spans: &[Span<'static>]) -> String {
    spans.iter().map(|s| s.content.as_ref()).collect()
}

fn spans_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

fn emit_prefixed_line(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    body_spans: Vec<LinkedSpan>,
) {
    let mut items: Vec<LinkedSpan> = prefix_spans.iter().cloned().map(|s| (s, None)).collect();
    items.extend(body_spans);
    let (spans, links) = linked_spans_to_line_parts(items);
    let plain = spans_plain(&spans).trim_end().to_string();
    out.push(FormattedBlock::Line {
        line: Line::from(spans),
        plain,
        links,
    });
}

fn emit_wrapped_tokens(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    first_spans: &[Span<'static>],
    cont_str: &str,
    tokens: &[InlineToken],
    body_w: usize,
    base: Style,
) {
    let first_w = spans_width(first_spans);
    let avail = body_w.saturating_sub(first_w).max(1);
    let wrapped = wrap_inline_tokens(tokens, avail, base);
    for (idx, body_line) in wrapped.into_iter().enumerate() {
        let mut items: Vec<LinkedSpan> = prefix_spans.iter().cloned().map(|s| (s, None)).collect();
        if idx == 0 {
            for sp in first_spans {
                push_linked_span_merged(&mut items, sp.content.to_string(), sp.style, None);
            }
        } else if !cont_str.is_empty() {
            push_linked_span_merged(&mut items, cont_str.to_string(), base, None);
        }
        items.extend(body_line);
        let (line_spans, links) = linked_spans_to_line_parts(items);
        let plain = spans_plain(&line_spans).trim_end().to_string();
        out.push(FormattedBlock::Line {
            line: Line::from(line_spans),
            plain,
            links,
        });
    }
}

fn parse_fence_open(line: &str) -> Option<(usize, u8, usize, String)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    let bytes = trimmed.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = count_run(bytes, 0, first);
    if count < 3 {
        return None;
    }
    let info = &trimmed[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("").to_string();
    Some((indent, first, count, lang))
}

fn is_fence_close(line: &str, ch: u8, open_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&ch) {
        return false;
    }
    let count = count_run(bytes, 0, ch);
    count >= open_len && trimmed[count..].trim().is_empty()
}

pub fn build_code_header_row(
    prefix_spans: &[Span<'static>],
    lang: &str,
    body_w: usize,
    copied: bool,
    th: &ThemeStyles,
) -> (Line<'static>, String, u16, u16) {
    let p = &th.palette;
    let no_bg = p.no_bg;
    let prefix_w = spans_width(prefix_spans);
    let border_st = th.border_style(false, true);
    let code_style = th.code_block_style();
    let lang_st = if no_bg {
        th.muted_style()
    } else {
        code_style.fg(to_ratatui_color(p.text_muted))
    };
    let copy_label = if copied { "[copied]" } else { "[copy]" };
    let copy_w = UnicodeWidthStr::width(copy_label);
    let btn_fg = if copied {
        p.alert_green
    } else {
        p.accent_primary
    };
    let copy_style = (if no_bg { Style::default() } else { code_style })
        .fg(to_ratatui_color(btn_fg))
        .add_modifier(Modifier::BOLD);

    let mut header_spans = prefix_spans.to_vec();
    let (copy_col_start, copy_width) = if body_w >= copy_w + 8 {
        let left_budget = body_w - (copy_w + 6);
        let left_str = if !lang.is_empty() && left_budget >= 2 {
            truncate_display_width(&format!(" {lang} "), left_budget)
        } else {
            String::new()
        };
        let left_w = UnicodeWidthStr::width(left_str.as_str());
        let fill_w = left_budget.saturating_sub(left_w);
        let fill_str = "─".repeat(fill_w);
        let col = (prefix_w + 2 + left_w + fill_w + 1) as u16;

        header_spans.push(Span::styled("╭─".to_string(), border_st));
        if !left_str.is_empty() {
            header_spans.push(Span::styled(left_str, lang_st));
        }
        if !fill_str.is_empty() {
            header_spans.push(Span::styled(fill_str, border_st));
        }
        header_spans.push(Span::styled(" ".to_string(), border_st));
        header_spans.push(Span::styled(copy_label.to_string(), copy_style));
        header_spans.push(Span::styled(" ─╮".to_string(), border_st));
        (col, copy_w as u16)
    } else if body_w >= copy_w + 4 {
        let fill_w = body_w - (copy_w + 4);
        let fill_str = "─".repeat(fill_w);
        let col = (prefix_w + 2 + fill_w) as u16;

        header_spans.push(Span::styled("╭─".to_string(), border_st));
        if !fill_str.is_empty() {
            header_spans.push(Span::styled(fill_str, border_st));
        }
        header_spans.push(Span::styled(copy_label.to_string(), copy_style));
        header_spans.push(Span::styled("─╮".to_string(), border_st));
        (col, copy_w as u16)
    } else if copied && body_w >= 10 {
        let fill_w = body_w - 10;
        let fill_str = "─".repeat(fill_w);
        let col = (prefix_w + 1 + fill_w) as u16;

        header_spans.push(Span::styled("╭".to_string(), border_st));
        if !fill_str.is_empty() {
            header_spans.push(Span::styled(fill_str, border_st));
        }
        header_spans.push(Span::styled(copy_label.to_string(), copy_style));
        header_spans.push(Span::styled("╮".to_string(), border_st));
        (col, copy_w as u16)
    } else if body_w >= 4 {
        let inner = body_w - 2;
        let lang_fit = if lang.is_empty() {
            String::new()
        } else {
            truncate_display_width(lang, inner)
        };
        let dashes = inner.saturating_sub(UnicodeWidthStr::width(lang_fit.as_str()));

        header_spans.push(Span::styled("╭".to_string(), border_st));
        if !lang_fit.is_empty() {
            header_spans.push(Span::styled(lang_fit, lang_st));
        }
        if dashes > 0 {
            header_spans.push(Span::styled("─".repeat(dashes), border_st));
        }
        header_spans.push(Span::styled("╮".to_string(), border_st));
        (0, 0)
    } else {
        let rule = "─".repeat(body_w);
        if !rule.is_empty() {
            header_spans.push(Span::styled(rule, border_st));
        }
        (0, 0)
    };

    let plain = spans_plain(&header_spans).trim_end().to_string();
    (Line::from(header_spans), plain, copy_col_start, copy_width)
}

fn emit_fence_block(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    lang: &str,
    lines: &[String],
    body_w: usize,
    th: &ThemeStyles,
) {
    let prefix_plain = spans_plain(prefix_spans);
    let border_st = th.border_style(false, true);
    let code_style = th.code_block_style();
    let (header_line, header_plain, copy_col_start, copy_width) =
        build_code_header_row(prefix_spans, lang, body_w, false, th);

    out.push(FormattedBlock::CodeHeader {
        line: header_line,
        plain: header_plain,
        copy_payload: lines.join("\n"),
        copy_col_start,
        copy_width,
        spec: CodeHeaderSpec {
            prefix_spans: prefix_spans.to_vec(),
            lang: lang.to_string(),
            body_w,
        },
    });

    if body_w < 4 {
        if body_w == 0 {
            return;
        }
        let inner_w = body_w;
        for code_line in lines {
            for chunk in wrap_hard_by_width(code_line, inner_w) {
                let mut spans = prefix_spans.to_vec();
                spans.push(Span::styled(chunk.clone(), code_style));
                let plain = format!("{prefix_plain}{chunk}").trim_end().to_string();
                out.push(simple_line(Line::from(spans), plain));
            }
        }
        return;
    }

    if body_w >= 6 {
        let inner_w = body_w - 4;
        for code_line in lines {
            for chunk in wrap_hard_by_width(code_line, inner_w) {
                let used = UnicodeWidthStr::width(chunk.as_str());
                let pad = inner_w.saturating_sub(used);
                let mut spans = prefix_spans.to_vec();
                spans.push(Span::styled("│".to_string(), border_st));
                spans.push(Span::styled(
                    format!(" {chunk}{} ", " ".repeat(pad)),
                    code_style,
                ));
                spans.push(Span::styled("│".to_string(), border_st));
                let plain = spans_plain(&spans).trim_end().to_string();
                out.push(simple_line(Line::from(spans), plain));
            }
        }
    } else {
        let inner_w = body_w - 2;
        for code_line in lines {
            for chunk in wrap_hard_by_width(code_line, inner_w) {
                let used = UnicodeWidthStr::width(chunk.as_str());
                let pad = inner_w.saturating_sub(used);
                let mut spans = prefix_spans.to_vec();
                spans.push(Span::styled("│".to_string(), border_st));
                spans.push(Span::styled(
                    format!("{chunk}{}", " ".repeat(pad)),
                    code_style,
                ));
                spans.push(Span::styled("│".to_string(), border_st));
                let plain = spans_plain(&spans).trim_end().to_string();
                out.push(simple_line(Line::from(spans), plain));
            }
        }
    }

    let mut bottom_spans = prefix_spans.to_vec();
    bottom_spans.push(Span::styled(
        format!("╰{}╯", "─".repeat(body_w - 2)),
        border_st,
    ));
    let bottom_plain = spans_plain(&bottom_spans).trim_end().to_string();
    out.push(simple_line(Line::from(bottom_spans), bottom_plain));
}

fn split_table_row(line: &str) -> (Vec<String>, bool) {
    let trimmed = line.trim();
    let bytes = trimmed.as_bytes();
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let mut saw_pipe = false;

    let start_has_pipe = bytes.first() == Some(&b'|');
    if start_has_pipe {
        saw_pipe = true;
        i = 1;
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'|' {
            cur.push('|');
            i += 2;
            continue;
        }
        if b == b'`' {
            let run = count_run(bytes, i, b'`');
            if let Some(close) = find_matching_backticks(trimmed, i + run, run) {
                cur.push_str(&trimmed[i..close + run].replace("\\|", "|"));
                i = close + run;
                continue;
            }
            cur.push_str(&trimmed[i..i + run]);
            i += run;
            continue;
        }
        if b == b'|' {
            saw_pipe = true;
            cells.push(cur.trim().to_string());
            cur.clear();
            i += 1;
            continue;
        }
        if let Some(ch) = trimmed[i..].chars().next() {
            cur.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    let trailing_pipe = bytes.last() == Some(&b'|')
        && !(bytes.len() >= 2 && bytes[bytes.len() - 2] == b'\\');
    if !trailing_pipe || !cur.trim().is_empty() {
        cells.push(cur.trim().to_string());
    }
    (cells, saw_pipe)
}

fn parse_table_delim_row(line: &str) -> Option<Vec<ColAlign>> {
    let (cells, saw_pipe) = split_table_row(line);
    if !saw_pipe || cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let t = cell.trim();
        if t.is_empty() {
            return None;
        }
        let left_colon = t.starts_with(':');
        let right_colon = t.ends_with(':');
        let inner = t
            .strip_prefix(':')
            .unwrap_or(t)
            .strip_suffix(':')
            .unwrap_or(t.strip_prefix(':').unwrap_or(t));
        if inner.is_empty() || !inner.bytes().all(|b| b == b'-') {
            return None;
        }
        aligns.push(match (left_colon, right_colon) {
            (true, true) => ColAlign::Center,
            (false, true) => ColAlign::Right,
            _ => ColAlign::Left,
        });
    }
    Some(aligns)
}

fn is_non_table_block_start(trimmed: &str) -> bool {
    parse_fence_open(trimmed).is_some()
        || is_horizontal_rule(trimmed)
        || parse_heading(trimmed).is_some()
        || trimmed.starts_with('>')
}

fn natural_cell_width(tokens: &[InlineToken]) -> usize {
    let mut max_w = 0usize;
    let mut cur_w = 0usize;
    for tok in tokens {
        match tok {
            InlineToken::Span(sp, _) => cur_w += UnicodeWidthStr::width(sp.content.as_ref()),
            InlineToken::HardBreak => {
                max_w = max_w.max(cur_w);
                cur_w = 0;
            }
        }
    }
    max_w.max(cur_w)
}

fn fit_column_widths(natural: &[usize], avail: usize) -> Vec<usize> {
    let mut widths: Vec<usize> = natural.iter().map(|&w| w.max(1)).collect();
    let mut total: usize = widths.iter().sum();
    for floor in [3usize, 1usize] {
        while total > avail {
            let Some((max_idx, &max_val)) = widths.iter().enumerate().max_by_key(|&(_, v)| *v)
            else {
                break;
            };
            if max_val <= floor {
                break;
            }
            widths[max_idx] -= 1;
            total -= 1;
        }
    }
    widths
}

fn align_cell_spans(
    cell_spans: Vec<LinkedSpan>,
    col_w: usize,
    align: ColAlign,
    pad_style: Style,
) -> Vec<LinkedSpan> {
    let used: usize = cell_spans
        .iter()
        .map(|(s, _)| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let slack = col_w.saturating_sub(used);
    let (pad_l, pad_r) = match align {
        ColAlign::Left => (0, slack),
        ColAlign::Right => (slack, 0),
        ColAlign::Center => (slack / 2, slack - slack / 2),
    };
    let mut out = Vec::new();
    if pad_l > 0 {
        push_linked_span_merged(&mut out, " ".repeat(pad_l), pad_style, None);
    }
    for (sp, lk) in cell_spans {
        push_linked_span_merged(&mut out, sp.content.into_owned(), sp.style, lk);
    }
    if pad_r > 0 {
        push_linked_span_merged(&mut out, " ".repeat(pad_r), pad_style, None);
    }
    out
}

fn emit_table_border(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    widths: &[usize],
    left: &str,
    mid: &str,
    right: &str,
    rule_st: Style,
) {
    let mut s = String::from(left);
    for (idx, &w) in widths.iter().enumerate() {
        if idx > 0 {
            s.push_str(mid);
        }
        s.push_str(&"─".repeat(w + 2));
    }
    s.push_str(right);
    emit_prefixed_line(out, prefix_spans, vec![(Span::styled(s, rule_st), None)]);
}

fn emit_table_row_lines(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    row_tokens: &[Vec<InlineToken>],
    widths: &[usize],
    aligns: &[ColAlign],
    cell_base: Style,
    rule_st: Style,
) {
    let wrapped_cells: Vec<Vec<Vec<LinkedSpan>>> = row_tokens
        .iter()
        .zip(widths.iter())
        .map(|(toks, &w)| wrap_inline_tokens(toks, w, cell_base))
        .collect();
    let row_h = wrapped_cells.iter().map(Vec::len).max().unwrap_or(1).max(1);

    for ln_idx in 0..row_h {
        let mut items: Vec<LinkedSpan> = prefix_spans.iter().cloned().map(|s| (s, None)).collect();
        push_linked_span_merged(&mut items, "│ ".to_string(), rule_st, None);
        for (col_idx, cell_lines) in wrapped_cells.iter().enumerate() {
            if col_idx > 0 {
                push_linked_span_merged(&mut items, " │ ".to_string(), rule_st, None);
            }
            let raw = cell_lines.get(ln_idx).cloned().unwrap_or_default();
            let aligned = align_cell_spans(raw, widths[col_idx], aligns[col_idx], cell_base);
            for (sp, lk) in aligned {
                push_linked_span_merged(&mut items, sp.content.into_owned(), sp.style, lk);
            }
        }
        push_linked_span_merged(&mut items, " │".to_string(), rule_st, None);
        let (line_spans, links) = linked_spans_to_line_parts(items);
        let plain = spans_plain(&line_spans).trim_end().to_string();
        out.push(FormattedBlock::Line {
            line: Line::from(line_spans),
            plain,
            links,
        });
    }
}

struct TableSpec<'a> {
    header_cells: &'a [String],
    aligns: &'a [ColAlign],
    body_rows: &'a [Vec<String>],
}

fn emit_table_block(
    out: &mut Vec<FormattedBlock>,
    prefix_spans: &[Span<'static>],
    table: &TableSpec<'_>,
    body_w: usize,
    base: Style,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
) {
    let header_cells = table.header_cells;
    let aligns = table.aligns;
    let body_rows = table.body_rows;
    let n_cols = aligns.len();
    let header_base = base.add_modifier(Modifier::BOLD);
    let rule_st = th.rule_style(false);

    let header_tokens: Vec<Vec<InlineToken>> = (0..n_cols)
        .map(|c| {
            let txt = header_cells.get(c).map(String::as_str).unwrap_or("");
            parse_inline_tokens(txt, header_base, th, link_ctx, 0)
        })
        .collect();
    let body_tokens: Vec<Vec<Vec<InlineToken>>> = body_rows
        .iter()
        .map(|row| {
            (0..n_cols)
                .map(|c| {
                    let txt = row.get(c).map(String::as_str).unwrap_or("");
                    parse_inline_tokens(txt, base, th, link_ctx, 0)
                })
                .collect()
        })
        .collect();

    if body_w < 4 * n_cols + 1 {
        // Ultra-narrow fallback: compact stacked `header: value` rows.
        for (row_idx, row_toks) in body_tokens.iter().enumerate() {
            if row_idx > 0 {
                emit_prefixed_line(
                    out,
                    prefix_spans,
                    vec![(Span::styled("─".repeat(body_w), rule_st), None)],
                );
            }
            for col in 0..n_cols {
                let mut combined = Vec::new();
                for tok in &header_tokens[col] {
                    combined.push(tok.clone());
                }
                combined.push(InlineToken::Span(Span::styled(": ".to_string(), rule_st), None));
                for tok in &row_toks[col] {
                    combined.push(tok.clone());
                }
                for wl in wrap_inline_tokens(&combined, body_w, base) {
                    emit_prefixed_line(out, prefix_spans, wl);
                }
            }
        }
        return;
    }

    let mut natural = vec![1usize; n_cols];
    for (c, toks) in header_tokens.iter().enumerate() {
        natural[c] = natural[c].max(natural_cell_width(toks));
    }
    for row in &body_tokens {
        for (c, toks) in row.iter().enumerate() {
            natural[c] = natural[c].max(natural_cell_width(toks));
        }
    }

    let overhead = 3 * n_cols + 1;
    let widths = fit_column_widths(&natural, body_w.saturating_sub(overhead));

    emit_table_border(out, prefix_spans, &widths, "┌", "┬", "┐", rule_st);
    emit_table_row_lines(
        out,
        prefix_spans,
        &header_tokens,
        &widths,
        aligns,
        header_base,
        rule_st,
    );
    emit_table_border(out, prefix_spans, &widths, "├", "┼", "┤", rule_st);
    for row_toks in &body_tokens {
        emit_table_row_lines(out, prefix_spans, row_toks, &widths, aligns, base, rule_st);
    }
    emit_table_border(out, prefix_spans, &widths, "└", "┴", "┘", rule_st);
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut content = after.trim();
    if content.ends_with('#') {
        let stripped = content.trim_end_matches('#');
        if stripped.is_empty() || stripped.ends_with(' ') || stripped.ends_with('\t') {
            content = stripped.trim_end();
        }
    }
    Some((hashes, content))
}

fn heading_style_for_level(level: usize, th: &ThemeStyles) -> Style {
    let p = &th.palette;
    match level {
        1 => Style::default()
            .fg(to_ratatui_color(p.accent_primary))
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        2 => Style::default()
            .fg(to_ratatui_color(p.accent_secondary))
            .add_modifier(Modifier::BOLD),
        3 => th.heading_style(),
        4 => Style::default()
            .fg(to_ratatui_color(p.accent_tertiary))
            .add_modifier(Modifier::BOLD),
        _ => th.muted_style().add_modifier(Modifier::BOLD),
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for c in trimmed.chars() {
        if c == ' ' || c == '\t' {
            continue;
        }
        if matches!(c, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != c {
                    return false;
                }
            } else {
                marker = Some(c);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn split_ordered_list(s: &str) -> Option<(&str, &str)> {
    let digit_end = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end == 0 || digit_end > 9 {
        return None;
    }
    let rest = &s[digit_end..];
    rest.strip_prefix(". ")
        .or_else(|| rest.strip_prefix(") "))
        .map(|after| (&s[..digit_end + 2], after))
}

fn strip_task_prefix(item: &str) -> Option<(bool, &str)> {
    if let Some(rest) = item.strip_prefix("[ ] ") {
        Some((false, rest))
    } else if let Some(rest) = item
        .strip_prefix("[x] ")
        .or_else(|| item.strip_prefix("[X] "))
    {
        Some((true, rest))
    } else {
        None
    }
}

fn parse_blockquote_line(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    let lead = line.len() - trimmed.len();
    if lead > 3 {
        return None;
    }
    let after = trimmed.strip_prefix('>')?;
    Some(after.strip_prefix(' ').unwrap_or(after))
}

fn parse_github_alert(line: &str, th: &ThemeStyles) -> Option<(&'static str, ratatui::style::Color)> {
    let p = &th.palette;
    match line.trim().to_ascii_uppercase().as_str() {
        "[!NOTE]" => Some(("Note", to_ratatui_color(p.accent_primary))),
        "[!TIP]" => Some(("Tip", to_ratatui_color(p.alert_green))),
        "[!IMPORTANT]" => Some(("Important", to_ratatui_color(p.accent_secondary))),
        "[!WARNING]" => Some(("Warning", to_ratatui_color(p.alert_amber))),
        "[!CAUTION]" => Some(("Caution", to_ratatui_color(p.alert_red))),
        _ => None,
    }
}

fn strip_up_to_indent(line: &str, indent: usize) -> &str {
    let mut byte_idx = 0usize;
    for (skipped, ch) in line.chars().enumerate() {
        if skipped >= indent || ch != ' ' {
            break;
        }
        byte_idx += 1;
    }
    &line[byte_idx..]
}

fn format_blocks_inner(
    lines: &[&str],
    prefix_spans: &[Span<'static>],
    total_w: usize,
    base_override: Option<Style>,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
    depth: usize,
) -> Vec<FormattedBlock> {
    let prefix_w = spans_width(prefix_spans);
    let body_w = total_w.saturating_sub(prefix_w).max(4);
    let base = base_override.unwrap_or_else(|| th.canvas_style());
    let p = &th.palette;
    let mut out = Vec::new();
    let mut prev_blank = false;
    let mut active_list: Option<ListItemCtx> = None;
    let mut i = 0usize;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();

        if trimmed.is_empty() {
            active_list = None;
            if !prev_blank {
                emit_prefixed_line(&mut out, prefix_spans, Vec::new());
                prev_blank = true;
            }
            i += 1;
            continue;
        }
        prev_blank = false;

        if let Some((fence_indent, fence_ch, fence_len, lang)) = parse_fence_open(raw_line)
            && fence_indent <= 3 + active_list.map_or(0, |l| l.cont_width)
        {
            let mut fence_lines = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                if is_fence_close(lines[j], fence_ch, fence_len) {
                    j += 1;
                    break;
                }
                fence_lines.push(strip_up_to_indent(lines[j], fence_indent).to_string());
                j += 1;
            }
            let code_prefix = if fence_indent > 0 && active_list.is_some() {
                let mut cp = prefix_spans.to_vec();
                let pad = fence_indent.min(body_w.saturating_sub(4));
                if pad > 0 {
                    cp.push(Span::styled(" ".repeat(pad), base));
                }
                cp
            } else {
                prefix_spans.to_vec()
            };
            let code_body_w = total_w.saturating_sub(spans_width(&code_prefix));
            emit_fence_block(&mut out, &code_prefix, &lang, &fence_lines, code_body_w, th);
            i = j;
            continue;
        }

        if i + 1 < lines.len()
            && let Some(aligns) = parse_table_delim_row(lines[i + 1])
        {
            let (header_cells, header_has_pipe) = split_table_row(raw_line);
            if header_has_pipe && header_cells.len() == aligns.len() {
                active_list = None;
                let mut body_rows = Vec::new();
                let mut j = i + 2;
                while j < lines.len() {
                    let row_trimmed = lines[j].trim();
                    if row_trimmed.is_empty() || is_non_table_block_start(row_trimmed) {
                        break;
                    }
                    let (cells, has_pipe) = split_table_row(lines[j]);
                    if !has_pipe {
                        break;
                    }
                    body_rows.push(cells);
                    j += 1;
                }
                let table = TableSpec {
                    header_cells: &header_cells,
                    aligns: &aligns,
                    body_rows: &body_rows,
                };
                emit_table_block(&mut out, prefix_spans, &table, body_w, base, th, link_ctx);
                i = j;
                continue;
            }
        }

        if is_horizontal_rule(trimmed) {
            active_list = None;
            let rule = "─".repeat(body_w);
            emit_prefixed_line(&mut out, prefix_spans, vec![(Span::styled(rule, th.rule_style(false)), None)]);
            i += 1;
            continue;
        }

        if let Some((level, heading_text)) = parse_heading(trimmed) {
            active_list = None;
            let h_style = heading_style_for_level(level, th);
            let tokens = parse_inline_tokens(heading_text, h_style, th, link_ctx, 0);
            emit_wrapped_tokens(&mut out, prefix_spans, &[], "", &tokens, body_w, h_style);
            i += 1;
            continue;
        }

        if depth < MAX_BLOCK_DEPTH && parse_blockquote_line(raw_line).is_some() {
            active_list = None;
            let mut quote_lines = Vec::new();
            let mut j = i;
            while j < lines.len() {
                if let Some(stripped) = parse_blockquote_line(lines[j]) {
                    quote_lines.push(stripped);
                    j += 1;
                } else {
                    break;
                }
            }
            let (bar_style, start_idx) = if let Some(first) = quote_lines.first()
                && let Some((label, color)) = parse_github_alert(first, th)
            {
                let bar_st = Style::default().fg(color).add_modifier(Modifier::BOLD);
                let mut hdr = prefix_spans.to_vec();
                hdr.push(Span::styled("┃ ", bar_st));
                hdr.push(Span::styled(label.to_string(), bar_st));
                let plain = spans_plain(&hdr).trim_end().to_string();
                out.push(simple_line(Line::from(hdr), plain));
                (Style::default().fg(color), 1usize)
            } else {
                (th.quote_bar_style(), 0usize)
            };
            let mut inner_prefix = prefix_spans.to_vec();
            inner_prefix.push(Span::styled("┃ ", bar_style));
            let inner_override = Some(base_override.unwrap_or_else(|| {
                if start_idx == 1 {
                    base
                } else {
                    th.muted_style().add_modifier(Modifier::ITALIC)
                }
            }));
            let nested = format_blocks_inner(
                &quote_lines[start_idx..],
                &inner_prefix,
                total_w,
                inner_override,
                th,
                link_ctx,
                depth + 1,
            );
            out.extend(nested);
            i = j;
            continue;
        }

        let lead_spaces = raw_line.chars().take_while(|&c| c == ' ').count();
        let after_indent = &raw_line[lead_spaces..];
        let clamped_indent = lead_spaces.min(body_w.saturating_sub(4));
        let indent_str = " ".repeat(clamped_indent);

        if let Some(item) = after_indent
            .strip_prefix("- ")
            .or_else(|| after_indent.strip_prefix("* "))
            .or_else(|| after_indent.strip_prefix("+ "))
        {
            let (first_spans, cont_w) = if let Some((checked, task_text)) = strip_task_prefix(item) {
                let mut fs = Vec::new();
                if !indent_str.is_empty() {
                    fs.push(Span::styled(indent_str, base));
                }
                if checked {
                    fs.push(Span::styled(
                        "[✓] ".to_string(),
                        Style::default()
                            .fg(to_ratatui_color(p.alert_green))
                            .add_modifier(Modifier::BOLD),
                    ));
                } else {
                    fs.push(Span::styled("[ ] ".to_string(), th.muted_style()));
                }
                let w = spans_width(&fs);
                let tokens = parse_inline_tokens(task_text, base, th, link_ctx, 0);
                let cont_str = " ".repeat(w);
                emit_wrapped_tokens(&mut out, prefix_spans, &fs, &cont_str, &tokens, body_w, base);
                active_list = Some(ListItemCtx {
                    marker_indent: lead_spaces,
                    cont_width: w,
                });
                i += 1;
                continue;
            } else {
                let mut fs = Vec::new();
                if !indent_str.is_empty() {
                    fs.push(Span::styled(indent_str, base));
                }
                fs.push(Span::styled("• ".to_string(), base));
                let w = spans_width(&fs);
                (fs, w)
            };
            let cont_str = " ".repeat(cont_w);
            let tokens = parse_inline_tokens(item, base, th, link_ctx, 0);
            emit_wrapped_tokens(&mut out, prefix_spans, &first_spans, &cont_str, &tokens, body_w, base);
            active_list = Some(ListItemCtx {
                marker_indent: lead_spaces,
                cont_width: cont_w,
            });
            i += 1;
            continue;
        }

        if let Some((num_prefix, item)) = split_ordered_list(after_indent) {
            let marker_style = Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD);
            let mut first_spans = Vec::new();
            if !indent_str.is_empty() {
                first_spans.push(Span::styled(indent_str, base));
            }
            first_spans.push(Span::styled(num_prefix.to_string(), marker_style));
            let cont_w = spans_width(&first_spans);
            let cont_str = " ".repeat(cont_w);
            let tokens = parse_inline_tokens(item, base, th, link_ctx, 0);
            emit_wrapped_tokens(&mut out, prefix_spans, &first_spans, &cont_str, &tokens, body_w, base);
            active_list = Some(ListItemCtx {
                marker_indent: lead_spaces,
                cont_width: cont_w,
            });
            i += 1;
            continue;
        }

        if let Some(list_ctx) = active_list
            && lead_spaces >= 2.max(list_ctx.marker_indent + 1)
        {
            let cont_str = " ".repeat(list_ctx.cont_width.min(body_w.saturating_sub(4)));
            let tokens = parse_inline_tokens(after_indent, base, th, link_ctx, 0);
            let first = vec![Span::styled(cont_str.clone(), base)];
            emit_wrapped_tokens(&mut out, prefix_spans, &first, &cont_str, &tokens, body_w, base);
            i += 1;
            continue;
        }

        active_list = None;
        let tokens = parse_inline_tokens(raw_line, base, th, link_ctx, 0);
        emit_wrapped_tokens(&mut out, prefix_spans, &[], "", &tokens, body_w, base);
        i += 1;
    }

    out
}

pub fn format_markdown_blocks_with_prefix_and_ctx(
    text: &str,
    prefix_spans: &[Span<'static>],
    total_w: usize,
    base_override: Option<Style>,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
) -> Vec<FormattedBlock> {
    let cleaned = strip_ansi_clean(text);
    let lines: Vec<&str> = cleaned.lines().collect();
    format_blocks_inner(&lines, prefix_spans, total_w, base_override, th, link_ctx, 0)
}

pub fn format_markdown_blocks_with_prefix(
    text: &str,
    prefix_spans: &[Span<'static>],
    total_w: usize,
    base_override: Option<Style>,
    th: &ThemeStyles,
) -> Vec<FormattedBlock> {
    format_markdown_blocks_with_prefix_and_ctx(
        text,
        prefix_spans,
        total_w,
        base_override,
        th,
        &MarkdownLinkCtx::default(),
    )
}

pub fn format_markdown_blocks_with_ctx(
    text: &str,
    gutter: &str,
    total_w: usize,
    th: &ThemeStyles,
    link_ctx: &MarkdownLinkCtx<'_>,
) -> Vec<FormattedBlock> {
    let prefix = [Span::styled(gutter.to_string(), th.canvas_style())];
    format_markdown_blocks_with_prefix_and_ctx(text, &prefix, total_w, None, th, link_ctx)
}

pub fn format_markdown_blocks(
    text: &str,
    gutter: &str,
    total_w: usize,
    th: &ThemeStyles,
) -> Vec<FormattedBlock> {
    format_markdown_blocks_with_ctx(text, gutter, total_w, th, &MarkdownLinkCtx::default())
}

pub fn truncate_display_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_w {
        return s.to_string();
    }
    if max_w == 1 {
        return "…".to_string();
    }
    let target = max_w - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > target {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

pub fn wrap_hard_by_width(s: &str, max_w: usize) -> Vec<String> {
    if max_w == 0 || s.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut used = 0usize;

    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > max_w && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            used = 0;
        }
        cur.push(ch);
        used += cw;
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

pub fn wrap_words_by_width(s: &str, max_w: usize) -> Vec<String> {
    if max_w == 0 {
        return vec![String::new()];
    }
    let trimmed = s.trim_end();
    if trimmed.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut used = 0usize;

    for word in trimmed.split_whitespace() {
        let ww = UnicodeWidthStr::width(word);
        if used == 0 {
            if ww <= max_w {
                cur.push_str(word);
                used = ww;
            } else {
                let mut chunks = wrap_hard_by_width(word, max_w);
                if let Some(last) = chunks.pop() {
                    lines.extend(chunks);
                    used = UnicodeWidthStr::width(last.as_str());
                    cur = last;
                }
            }
        } else if used + 1 + ww <= max_w {
            cur.push(' ');
            cur.push_str(word);
            used += 1 + ww;
        } else {
            lines.push(std::mem::take(&mut cur));
            if ww <= max_w {
                cur.push_str(word);
                used = ww;
            } else {
                let mut chunks = wrap_hard_by_width(word, max_w);
                if let Some(last) = chunks.pop() {
                    lines.extend(chunks);
                    used = UnicodeWidthStr::width(last.as_str());
                    cur = last;
                }
            }
        }
    }

    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::dms_theme::default_ghostty_fallback_palette;
    use ratatui::style::Color;

    fn test_theme(no_bg: bool) -> ThemeStyles {
        ThemeStyles::from_palette(default_ghostty_fallback_palette(no_bg))
    }

    #[test]
    fn rf4_pad_line_full_width_propagates_bg_and_reverse_with_clean_plain() {
        let row_bg = Color::Rgb(24, 34, 52);
        let row_style = Style::default().bg(row_bg);
        let base_line = Line::from(vec![
            Span::styled("› ", Style::default().fg(Color::Cyan)),
            Span::styled("hi界  ", Style::default().fg(Color::Yellow)),
        ]);

        let (padded, plain) = pad_line_full_width(base_line, 12, row_style, false, true);
        assert_eq!(plain, "› hi界");
        assert!(!plain.ends_with(' '));
        let total_w: usize = padded
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert_eq!(total_w, 12);
        for sp in &padded.spans {
            assert_eq!(sp.style.bg, Some(row_bg));
        }

        // no_bg + propagate_reverse: child spans receive REVERSED
        let rev_style = Style::default().add_modifier(Modifier::REVERSED);
        let (rev_line, rev_plain) = pad_line_full_width(
            Line::from(vec![Span::styled("row", Style::default().fg(Color::Green))]),
            8,
            rev_style,
            true,
            true,
        );
        assert_eq!(rev_plain, "row");
        for sp in &rev_line.spans {
            assert!(sp.style.add_modifier.contains(Modifier::REVERSED));
        }

        // no_bg + !propagate_reverse (e.g. OpenCode User card): child spans do NOT get REVERSED
        let (no_rev_line, _) = pad_line_full_width(
            Line::from(vec![Span::styled("┃ user", Style::default().fg(Color::Cyan))]),
            10,
            rev_style,
            true,
            false,
        );
        assert!(!no_rev_line.spans[0].style.add_modifier.contains(Modifier::REVERSED));

        // CJK code fence [copy] column accuracy & relative age
        let th = test_theme(false);
        let blocks = format_markdown_blocks("```日本語\nlet x = 1;\n```", "   ", 30, &th);
        let Some(FormattedBlock::CodeHeader {
            line,
            copy_payload,
            copy_col_start,
            copy_width,
            ..
        }) = blocks.first()
        else {
            panic!("expected CodeHeader first");
        };
        assert_eq!(copy_payload, "let x = 1;");
        assert_eq!(*copy_width, 6);
        let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let prefix_before_copy = rendered.split("[copy]").next().unwrap();
        assert_eq!(
            UnicodeWidthStr::width(prefix_before_copy) as u16,
            *copy_col_start
        );

        assert_eq!(format_relative_age(100_000, 120_000), "now");
        assert_eq!(format_relative_age(100_000, 100_000 + 30 * 60_000), "30m");
        assert_eq!(
            format_relative_age(100_000, 100_000 + 2 * 3_600_000),
            "2h"
        );
        assert_eq!(
            format_relative_age(100_000, 100_000 + 4 * 86_400_000),
            "4d"
        );
    }

    #[test]
    fn strips_dcs_apc_pm_sos_and_c1_introducers() {
        assert_eq!(strip_ansi_clean("\x1bP1$r0m\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_clean("\x1b_Gf=100;payload\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_clean("\x1b^secret\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_clean("\x1bXdata\x07ok"), "ok");
        assert_eq!(strip_ansi_clean("\x1b]0;title\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_clean("\u{0090}dcs\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_clean("\u{0098}sos\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_clean("\u{009d}osc\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_clean("\u{009e}pm\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_clean("\u{009f}apc\u{009c}ok"), "ok");
    }

    #[test]
    fn strip_ansi_clean_csi_state_machine_preserves_newlines_and_non_ascii() {
        assert_eq!(strip_ansi_clean("\u{009b}31mhello"), "hello");
        assert_eq!(strip_ansi_clean("\x1b[4:3mhello"), "hello");
        assert_eq!(strip_ansi_clean("\x1b[ 1mhello"), "hello");
        assert_eq!(strip_ansi_clean("\u{009b} 1mhello"), "hello");
        assert_eq!(strip_ansi_clean("\x1b[\nhello"), "\nhello");
        assert_eq!(strip_ansi_clean("\u{009b}\nhello"), "\nhello");
        assert_eq!(strip_ansi_clean("\x1b[éok"), "éok");
    }

    fn blocks_plain_lines(blocks: &[FormattedBlock]) -> Vec<String> {
        blocks
            .iter()
            .map(|b| match b {
                FormattedBlock::Line { plain: p, .. }
                | FormattedBlock::CodeHeader { plain: p, .. } => p.clone(),
            })
            .collect()
    }

    fn assert_plain_matches_spans(blocks: &[FormattedBlock], max_w: usize) {
        for blk in blocks {
            let (line, plain) = match blk {
                FormattedBlock::Line {
                    line: l, plain: p, ..
                }
                | FormattedBlock::CodeHeader {
                    line: l, plain: p, ..
                } => (l, p),
            };
            let span_txt: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(
                span_txt.trim_end(),
                plain.as_str(),
                "plain text diverged from rendered spans: {span_txt:?} vs {plain:?}"
            );
            assert!(
                UnicodeWidthStr::width(plain.as_str()) <= max_w,
                "row overflowed width {max_w}: {plain:?} (w={})",
                UnicodeWidthStr::width(plain.as_str())
            );
        }
    }

    #[test]
    fn wrapped_inline_formatting_never_leaks_delimiters() {
        let th = test_theme(false);
        let md = "Prefix **bold span across wrap** and *italic words here* and `inline_code_token` and [report](https://example.com/a/b)";
        let blocks = format_markdown_blocks(md, "  ", 26, &th);
        assert_plain_matches_spans(&blocks, 26);
        let joined = blocks_plain_lines(&blocks).join("\n");
        assert!(!joined.contains("**"), "dangling ** in: {joined}");
        assert!(!joined.contains('*'), "dangling * in: {joined}");
        assert!(!joined.contains('`'), "dangling ` in: {joined}");

        let bold_hits: Vec<&str> = blocks
            .iter()
            .filter_map(|b| match b {
                FormattedBlock::Line { line: l, .. } => Some(l),
                _ => None,
            })
            .flat_map(|l| l.spans.iter())
            .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
            .map(|s| s.content.as_ref())
            .collect();
        let bold_joined = bold_hits.join(" ");
        assert!(bold_joined.contains("bold"));
        assert!(bold_joined.contains("wrap"));
    }

    #[test]
    fn nested_inline_markdown_escapes_br_and_code_bg() {
        let th = test_theme(false);
        let base_canvas = th.canvas_style();
        let canvas_bg = to_ratatui_color(th.palette.canvas_bg);
        let modal_bg = to_ratatui_color(th.palette.modal_bg);
        let user_bg = to_ratatui_color(th.palette.user_msg_bg);

        let nested = parse_inline_md_v2(
            "**`code`** ***bi*** **bold *and italic*** ~~old~~ __b__ _i_ foo_bar_baz \\*lit\\* `` `details` ``",
            base_canvas,
            &th,
        );
        let flat: String = nested.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(flat, "code bi bold and italic old b i foo_bar_baz *lit* `details`");

        let code_span = nested.iter().find(|s| s.content.as_ref() == "code").unwrap();
        assert!(code_span.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(code_span.style.bg, Some(modal_bg));
        assert_ne!(code_span.style.bg, Some(canvas_bg));

        let bi_span = nested.iter().find(|s| s.content.as_ref() == "bi").unwrap();
        assert!(bi_span.style.add_modifier.contains(Modifier::BOLD));
        assert!(bi_span.style.add_modifier.contains(Modifier::ITALIC));

        let and_it = nested
            .iter()
            .find(|s| s.content.as_ref() == "and italic")
            .unwrap();
        assert!(and_it.style.add_modifier.contains(Modifier::BOLD));
        assert!(and_it.style.add_modifier.contains(Modifier::ITALIC));

        let old_span = nested.iter().find(|s| s.content.as_ref() == "old").unwrap();
        assert!(old_span.style.add_modifier.contains(Modifier::CROSSED_OUT));

        let user_code = parse_inline_md_v2("`hi`", th.user_msg_style(), &th);
        assert_eq!(user_code[0].style.bg, Some(user_bg));

        let th_nobg = test_theme(true);
        let nobg_code = parse_inline_md_v2("`hi`", th_nobg.canvas_style(), &th_nobg);
        assert_eq!(nobg_code[0].style.bg, None);
        assert!(nobg_code[0].style.add_modifier.contains(Modifier::BOLD));

        let wrapped_br = wrap_inline_markdown("a<br>b<BR />c", 40, base_canvas, &th);
        assert_eq!(wrapped_br.len(), 3);
        assert_eq!(spans_plain(&wrapped_br[0]), "a");
        assert_eq!(spans_plain(&wrapped_br[1]), "b");
        assert_eq!(spans_plain(&wrapped_br[2]), "c");
    }

    #[test]
    fn links_images_and_balanced_urls() {
        let th = test_theme(false);
        let base = th.canvas_style();

        let file_link = parse_inline_md_v2(
            "[main.rs](file:///home/u/repo/main.rs#L10-L20) **[lib.rs](file:///repo/lib.rs#L5)** [same:10-20](file:///repo/same.rs#L10-L20) [plain](file:///repo/a.rs) [a\\é](https://ex.com/\\é \"t\\é\") **bold \\é**",
            base,
            &th,
        );
        let file_txt: String = file_link.iter().map(|s| s.content.as_ref()).collect();
        assert!(file_txt.contains("main.rs:10-20"), "{file_txt}");
        assert!(file_txt.contains("lib.rs:5"), "{file_txt}");
        assert!(file_txt.contains("same:10-20"), "{file_txt}");
        assert!(!file_txt.contains("same:10-20:10-20"), "{file_txt}");
        assert!(!file_txt.contains("file://"), "{file_txt}");

        let web_img = parse_inline_md_v2(
            "[https://example.com](https://example.com) [Docs](https://example.com/d) <https://a.dev> ![shot](img.png) https://en.wikipedia.org/wiki/Rust_(programming_language).",
            base,
            &th,
        );
        let web_txt: String = web_img.iter().map(|s| s.content.as_ref()).collect();
        assert!(web_txt.contains("https://example.com "), "{web_txt}");
        assert!(!web_txt.contains("(https://example.com)"), "{web_txt}");
        assert!(web_txt.contains("Docs (https://example.com/d)"), "{web_txt}");
        assert!(web_txt.contains("https://a.dev"), "{web_txt}");
        assert!(web_txt.contains("[img: shot]"), "{web_txt}");
        assert!(
            web_img
                .iter()
                .any(|s| s.content.as_ref() == "https://en.wikipedia.org/wiki/Rust_(programming_language)"),
            "{web_img:?}"
        );
    }

    #[test]
    fn gfm_tables_align_wrap_escape_and_fallback_narrow() {
        let th = test_theme(false);
        let md = "\
| Key | Align | Note |
| :--- | :---: | ---: |
| `a\\|b` | mid | line1<br>line2 |
| long_key_name | x | `c|d` and more words |";

        let blocks = format_markdown_blocks(md, "  ", 42, &th);
        assert_plain_matches_spans(&blocks, 42);
        let plains = blocks_plain_lines(&blocks);
        assert!(plains.iter().any(|l| l.contains('┌') && l.contains('┬')));
        assert!(plains.iter().any(|l| l.contains("a|b")));
        assert!(plains.iter().any(|l| l.contains("c|d")));
        assert!(plains.iter().any(|l| l.contains("line1")));
        assert!(plains.iter().any(|l| l.contains("line2")));
        assert!(plains.iter().any(|l| l.contains('└') && l.contains('┴')));
        assert!(!plains.iter().any(|l| l.contains(":---")));

        let narrow = format_markdown_blocks(md, "", 12, &th);
        assert_plain_matches_spans(&narrow, 12);
        let narrow_txt = blocks_plain_lines(&narrow).join("\n");
        assert!(narrow_txt.contains("Key:"));
        assert!(narrow_txt.contains("a|b"));
    }

    #[test]
    fn fences_headings_alerts_tasks_lists_cjk_and_streaming() {
        let th = test_theme(false);
        let md = "\
# H1
#### H4
###### H6

- - -

````markdown
```rust
fn nested() {}
```
````

~~~sh
echo hi
~~~ close with info ignored
~~~

```inline code```

> [!WARNING]
> Watch out for **wraps**

- [x] Done task
- [ ] Open task
  continued line here
1) First ordered
2) Second ordered

```rust
let unclosed = 1;
```";

        let blocks = format_markdown_blocks(md, "  ", 48, &th);
        assert_plain_matches_spans(&blocks, 48);
        let plains = blocks_plain_lines(&blocks);
        assert!(plains.iter().any(|l| l.contains("fn nested() {}")));
        assert!(plains.iter().any(|l| l.contains("echo hi")));
        assert!(plains.iter().any(|l| l.contains("inline code") && !l.contains("```")));
        assert!(plains.iter().any(|l| l.contains("Warning")));
        assert!(plains.iter().any(|l| l.contains("[✓] Done task")));
        assert!(plains.iter().any(|l| l.contains("[ ] Open task")));
        assert!(plains.iter().any(|l| l.trim_start().starts_with("continued line here")));
        assert!(plains.iter().any(|l| l.contains("1) First ordered")));

        // Verify CodeHeader [copy] column matches custom prefix width.
        let prefix = [
            Span::styled("   ".to_string(), th.canvas_style()),
            Span::styled("┃ ".to_string(), th.quote_bar_style()),
        ];
        let prefixed = format_markdown_blocks_with_prefix("```rs\nlet a = 1;\n```", &prefix, 32, None, &th);
        assert_plain_matches_spans(&prefixed, 32);
        let Some(FormattedBlock::CodeHeader {
            line,
            copy_col_start,
            copy_width,
            ..
        }) = prefixed.first()
        else {
            panic!("expected CodeHeader");
        };
        let rendered = spans_plain(&line.spans);
        let before = rendered.split("[copy]").next().unwrap();
        assert_eq!(UnicodeWidthStr::width(before) as u16, *copy_col_start);
        assert_eq!(*copy_width, 6);

        // Unclosed fence + CJK width wrapping + pathological 100 KB line.
        let stream_blocks = format_markdown_blocks("```py\nprint('日本語')\n", "", 16, &th);
        assert_plain_matches_spans(&stream_blocks, 16);
        let huge = "*".repeat(100_000) + &" [".repeat(10_000);
        let huge_out = parse_inline_md_v2(&huge, th.canvas_style(), &th);
        assert!(!huge_out.is_empty());
    }

    #[test]
    fn fenced_code_blocks_render_rounded_borders_across_widths_and_modes() {
        for no_bg in [false, true] {
            let th = test_theme(no_bg);
            let blocks = format_markdown_blocks("```rust\nlet x = 1;\nlet y = 2;\n```", "  ", 34, &th);
            assert_plain_matches_spans(&blocks, 34);
            let plains = blocks_plain_lines(&blocks);
            assert!(plains[0].starts_with("  ╭─ rust "), "hdr={:?}", plains[0]);
            assert!(plains[0].contains("[copy]"), "hdr={:?}", plains[0]);
            assert!(plains[0].ends_with(" ─╮"), "hdr={:?}", plains[0]);
            assert!(plains[1].starts_with("  │ let x = 1;") && plains[1].ends_with('│'));
            assert!(plains[2].starts_with("  │ let y = 2;") && plains[2].ends_with('│'));
            assert_eq!(plains[3], format!("  ╰{}╯", "─".repeat(30)));
            let Some(FormattedBlock::CodeHeader {
                line,
                copy_payload,
                copy_col_start,
                copy_width,
                ..
            }) = blocks.first()
            else {
                panic!("expected CodeHeader");
            };
            assert_eq!(copy_payload, "let x = 1;\nlet y = 2;");
            let before = spans_plain(&line.spans);
            let before = before.split("[copy]").next().unwrap();
            assert_eq!(UnicodeWidthStr::width(before) as u16, *copy_col_start);
            assert_eq!(*copy_width, 6);
        }

        let th = test_theme(false);
        let compact = format_markdown_blocks("```rust\nlet x = 1;\n```", "", 12, &th);
        assert_plain_matches_spans(&compact, 12);
        let cp = blocks_plain_lines(&compact);
        assert!(cp[0].starts_with("╭─") && cp[0].contains("[copy]") && cp[0].ends_with("─╮"));
        assert!(cp[1].starts_with('│') && cp[1].ends_with('│'));
        assert!(cp[2].starts_with('│') && cp[2].ends_with('│'));
        assert_eq!(cp[3], format!("╰{}╯", "─".repeat(10)));
        if let Some(FormattedBlock::CodeHeader {
            line,
            copy_col_start,
            copy_width,
            ..
        }) = compact.first()
        {
            let before = spans_plain(&line.spans);
            let before = before.split("[copy]").next().unwrap();
            assert_eq!(UnicodeWidthStr::width(before) as u16, *copy_col_start);
            assert_eq!(*copy_width, 6);
        }

        let narrow = format_markdown_blocks("```rust\nabcd\n```", "", 6, &th);
        assert_plain_matches_spans(&narrow, 6);
        let np = blocks_plain_lines(&narrow);
        assert!(np[0].starts_with('╭') && np[0].ends_with('╮'));
        assert_eq!(np[1], "│ ab │");
        assert_eq!(np[2], "│ cd │");
        assert_eq!(np[3], "╰────╯");
        if let Some(FormattedBlock::CodeHeader { copy_width, .. }) = narrow.first() {
            assert_eq!(*copy_width, 0);
        }

        let tiny = format_markdown_blocks("```rs\nabcdef\n```", "", 3, &th);
        assert_plain_matches_spans(&tiny, 3);
        let tp = blocks_plain_lines(&tiny);
        assert_eq!(tp[0], "───");
        assert!(tp.iter().any(|l| l == "abc"));
        if let Some(FormattedBlock::CodeHeader { copy_width, .. }) = tiny.first() {
            assert_eq!(*copy_width, 0);
        }
    }

    #[test]
    fn code_header_copied_state_fits_widths_and_modes() {
        for no_bg in [false, true] {
            let th = test_theme(no_bg);
            let prefix = [Span::styled("  ".to_string(), th.canvas_style())];
            for w in [32usize, 16, 12, 10] {
                let (line, plain, col, copy_w) =
                    build_code_header_row(&prefix, "bash", w, true, &th);
                let span_txt = spans_plain(&line.spans);
                assert_eq!(span_txt.trim_end(), plain);
                assert!(UnicodeWidthStr::width(plain.as_str()) <= 2 + w, "w={w} plain={plain:?}");
                assert!(plain.contains("[copied]"), "w={w} plain={plain:?}");
                let before = span_txt.split("[copied]").next().unwrap();
                assert_eq!(UnicodeWidthStr::width(before) as u16, col, "w={w}");
                assert_eq!(copy_w, 8, "w={w}");
                let btn_span = line
                    .spans
                    .iter()
                    .find(|s| s.content.as_ref() == "[copied]")
                    .unwrap();
                assert_eq!(
                    btn_span.style.fg,
                    Some(to_ratatui_color(th.palette.alert_green))
                );
            }
            let (line_n, plain_n, col_n, copy_w_n) =
                build_code_header_row(&prefix, "bash", 6, true, &th);
            assert_eq!(spans_plain(&line_n.spans).trim_end(), plain_n);
            assert!(UnicodeWidthStr::width(plain_n.as_str()) <= 8);
            assert!(!plain_n.contains("[copied]"));
            assert_eq!((col_n, copy_w_n), (0, 0));
        }
    }

    #[test]
    fn link_targets_cover_file_uris_images_urls_backticks_and_reject_unsafe() {
        assert_eq!(
            parse_markdown_link_target("file:///home/u/repo/main%20file.rs#L10-L20"),
            Some(LinkTarget::File {
                raw_path: "/home/u/repo/main file.rs".to_string(),
                line_start: Some(10),
                line_end: Some(20),
            })
        );
        assert_eq!(
            parse_markdown_link_target("file://localhost/tmp/a.rs#L5"),
            Some(LinkTarget::File {
                raw_path: "/tmp/a.rs".to_string(),
                line_start: Some(5),
                line_end: None,
            })
        );
        assert_eq!(parse_markdown_link_target("file:///tmp/a.rs#L0"), Some(LinkTarget::File {
            raw_path: "/tmp/a.rs".to_string(),
            line_start: None,
            line_end: None,
        }));
        assert_eq!(parse_markdown_link_target("file://relative/path"), None);
        assert_eq!(parse_markdown_link_target("file:///tmp/%00bad.rs"), None);
        assert_eq!(parse_markdown_link_target("javascript:alert(1)"), None);
        assert_eq!(parse_markdown_link_target("data:text/html,hi"), None);
        assert_eq!(parse_markdown_link_target("mailto:a@b.com"), None);
        assert_eq!(parse_markdown_link_target("conversation://abc-123"), None);
        assert_eq!(parse_markdown_link_target("ftp://example.com/a"), None);
        assert_eq!(
            parse_markdown_link_target("https://example.com/docs"),
            Some(LinkTarget::Url("https://example.com/docs".to_string()))
        );
        assert_eq!(
            parse_line_range_suffix("std::io"),
            ("std::io", None, None)
        );
        assert_eq!(
            parse_line_range_suffix("AppModal::Used"),
            ("AppModal::Used", None, None)
        );
        assert_eq!(
            parse_line_range_suffix("src/lib.rs:0"),
            ("src/lib.rs:0", None, None)
        );
        assert_eq!(
            parse_line_range_suffix("src/lib.rs:12-18"),
            ("src/lib.rs", Some(12), Some(18))
        );
        assert_eq!(
            parse_line_range_suffix("src/app.rs:42:15"),
            ("src/app.rs", Some(42), None)
        );
        assert_eq!(
            parse_line_range_suffix("foo::bar:10"),
            ("foo::bar", Some(10), None)
        );

        let th = test_theme(false);
        let mut unique = HashMap::new();
        unique.insert("chat_pane.rs".to_string(), "/repo/crates/agy-tui/src/ui/chat_pane.rs".to_string());
        let link_ctx = MarkdownLinkCtx {
            unique_used_by_basename: Some(&unique),
        };

        let blocks = format_markdown_blocks_with_ctx(
            "See `crates/agy-tui/src/app.rs:15`, `chat_pane.rs:42`, `std::io`, `unknown.rs`, and ![shot](/tmp/s.png).",
            "  ",
            120,
            &th,
            &link_ctx,
        );
        assert_plain_matches_spans(&blocks, 120);
        let Some(FormattedBlock::Line { plain, links, .. }) = blocks.first() else {
            panic!("expected FormattedBlock::Line");
        };
        assert_eq!(links.len(), 3, "links={links:?} plain={plain:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::File {
                raw_path: "crates/agy-tui/src/app.rs".to_string(),
                line_start: Some(15),
                line_end: None,
            }
        );
        assert_eq!(
            links[1].target,
            LinkTarget::File {
                raw_path: "/repo/crates/agy-tui/src/ui/chat_pane.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            links[2].target,
            LinkTarget::File {
                raw_path: "/tmp/s.png".to_string(),
                line_start: None,
                line_end: None,
            }
        );
        // Verify exact column alignment for each span.
        let slice_cols = |text: &str, col_start: u16, col_width: u16| -> String {
            let mut col = 0u16;
            let end = col_start + col_width;
            let mut out = String::new();
            for ch in text.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                if col >= col_start && col + w <= end {
                    out.push(ch);
                }
                col += w;
            }
            out
        };
        assert_eq!(slice_cols(plain, links[0].col_start, links[0].col_width), "crates/agy-tui/src/app.rs:15");
        assert_eq!(slice_cols(plain, links[1].col_start, links[1].col_width), "chat_pane.rs:42");
        assert_eq!(slice_cols(plain, links[2].col_start, links[2].col_width), "[img: shot]");

        // Wrapped multi-line link produces one LineLinkSpan per row with exact bounds.
        let wrapped = format_markdown_blocks_with_ctx(
            "[very_long_file_name_token.rs](file:///repo/very_long_file_name_token.rs#L10-L20)",
            "  ",
            18,
            &th,
            &link_ctx,
        );
        assert_plain_matches_spans(&wrapped, 18);
        assert!(wrapped.len() >= 2, "expected wrap: {wrapped:?}");
        for blk in &wrapped {
            let FormattedBlock::Line { plain, links, .. } = blk else {
                panic!("expected Line");
            };
            assert_eq!(links.len(), 1, "expected link span on wrapped row: {plain:?}");
            assert_eq!(
                links[0].target,
                LinkTarget::File {
                    raw_path: "/repo/very_long_file_name_token.rs".to_string(),
                    line_start: Some(10),
                    line_end: Some(20),
                }
            );
            assert_eq!(
                slice_cols(plain, links[0].col_start, links[0].col_width),
                plain.trim()
            );
        }

        // Backtick nested inside markdown link keeps the outer link target.
        let nested = format_markdown_blocks_with_ctx(
            "[`app.rs`](file:///repo/crates/agy-tui/src/app.rs#L7)",
            "",
            80,
            &th,
            &link_ctx,
        );
        let Some(FormattedBlock::Line { plain, links, .. }) = nested.first() else {
            panic!("expected Line");
        };
        assert_eq!(links.len(), 1, "links={links:?}");
        assert_eq!(slice_cols(plain, links[0].col_start, links[0].col_width), "app.rs:7");
        assert_eq!(
            links[0].target,
            LinkTarget::File {
                raw_path: "/repo/crates/agy-tui/src/app.rs".to_string(),
                line_start: Some(7),
                line_end: None,
            }
        );

        // Bare URLs and <https://...> keep Url targets.
        let urls = format_markdown_blocks_with_ctx(
            "Check <https://a.dev> and https://b.dev/x.",
            "",
            80,
            &th,
            &MarkdownLinkCtx::default(),
        );
        let Some(FormattedBlock::Line { links, .. }) = urls.first() else {
            panic!("expected Line");
        };
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, LinkTarget::Url("https://a.dev".to_string()));
        assert_eq!(links[1].target, LinkTarget::Url("https://b.dev/x".to_string()));
    }
}
