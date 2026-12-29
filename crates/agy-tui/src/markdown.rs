use agy_protocol::session::ToolCallView;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::{ThemeStyles, to_ratatui_color};

#[derive(Debug, Clone)]
pub enum FormattedBlock {
    Line(Line<'static>, String),
    CodeHeader {
        line: Line<'static>,
        plain: String,
        copy_payload: String,
        copy_col_start: u16,
        copy_width: u16,
    },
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
    let kind = tc.kind.to_ascii_lowercase();
    let p = &th.palette;

    if st == "running" || st == "pending" || st == "in_progress" {
        (
            spinner,
            Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD),
        )
    } else if st == "failed" || st == "error" {
        (
            "✗",
            Style::default()
                .fg(to_ratatui_color(p.alert_red))
                .add_modifier(Modifier::BOLD),
        )
    } else if kind.contains("search")
        || kind.contains("grep")
        || kind.contains("glob")
        || kind.contains("find")
    {
        (
            "✱",
            Style::default().fg(to_ratatui_color(p.accent_secondary)),
        )
    } else if kind.contains("read") || kind.contains("view") || kind.contains("skill") {
        ("→", th.muted_style())
    } else if kind.contains("edit")
        || kind.contains("write")
        || kind.contains("patch")
        || kind.contains("web")
        || kind.contains("fetch")
    {
        (
            "◈",
            Style::default().fg(to_ratatui_color(p.accent_primary)),
        )
    } else {
        ("✓", Style::default().fg(to_ratatui_color(p.alert_green)))
    }
}

/// Parses inline `` `code` ``, `**bold**`, `*italic*`, and `http(s)://` URLs.
/// Leaves unmatched delimiters literal and never panics on multi-byte UTF-8.
pub fn parse_inline_md_v2(text: &str, base: Style, th: &ThemeStyles) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0;

    let flush_buf = |buf: &mut String, spans: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            spans.push(Span::styled(std::mem::take(buf), base));
        }
    };

    while i < bytes.len() {
        let rest = &text[i..];

        if rest.starts_with('`')
            && let Some(rel_end) = rest[1..].find('`')
        {
            flush_buf(&mut buf, &mut spans);
            let inner = &rest[1..1 + rel_end];
            let mut code_style = th.inline_code_style();
            if !th.palette.no_bg
                && let Some(bg) = base.bg
            {
                code_style = code_style.bg(bg);
            }
            spans.push(Span::styled(inner.to_string(), code_style));
            i += 1 + rel_end + 1;
            continue;
        }

        if let Some(after_open) = rest.strip_prefix("**")
            && let Some(rel_end) = after_open.find("**")
            && rel_end > 0
        {
            flush_buf(&mut buf, &mut spans);
            let inner = &after_open[..rel_end];
            spans.push(Span::styled(
                inner.to_string(),
                base.add_modifier(Modifier::BOLD),
            ));
            i += 2 + rel_end + 2;
            continue;
        }

        if rest.starts_with('*')
            && !rest.starts_with("**")
            && let Some(first_ch) = rest[1..].chars().next()
            && !first_ch.is_whitespace()
        {
            let after_open = &rest[1..];
            let mut search_pos = 0;
            let mut found_end = None;
            while let Some(rel) = after_open[search_pos..].find('*') {
                let idx = search_pos + rel;
                if idx > 0
                    && after_open[..idx]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace())
                {
                    found_end = Some(idx);
                    break;
                }
                search_pos = idx + 1;
            }
            if let Some(rel_end) = found_end {
                flush_buf(&mut buf, &mut spans);
                let inner = &after_open[..rel_end];
                spans.push(Span::styled(
                    inner.to_string(),
                    base.add_modifier(Modifier::ITALIC),
                ));
                i += 1 + rel_end + 1;
                continue;
            }
        }

        if rest.starts_with("https://") || rest.starts_with("http://") {
            let mut end = rest
                .find(|c: char| c.is_whitespace())
                .unwrap_or(rest.len());
            while end > 0 {
                let candidate = &rest[..end];
                match candidate.chars().next_back() {
                    Some(ch @ ('.' | ',' | ';' | ':' | ')' | ']' | '>' | '"' | '\'')) => {
                        end -= ch.len_utf8();
                    }
                    _ => break,
                }
            }
            if end > "http://".len() {
                flush_buf(&mut buf, &mut spans);
                let url = &rest[..end];
                spans.push(Span::styled(
                    url.to_string(),
                    base.fg(to_ratatui_color(th.palette.accent_primary))
                        .add_modifier(Modifier::UNDERLINED),
                ));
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

    flush_buf(&mut buf, &mut spans);
    spans
}

pub fn format_markdown_blocks(
    text: &str,
    gutter: &str,
    total_w: usize,
    th: &ThemeStyles,
) -> Vec<FormattedBlock> {
    let cleaned = strip_ansi_clean(text);
    let g_w = UnicodeWidthStr::width(gutter);
    let body_w = total_w.saturating_sub(g_w).max(4);
    let p = &th.palette;
    let no_bg = p.no_bg;

    let mut out: Vec<FormattedBlock> = Vec::new();
    let mut in_fence = false;
    let mut fence_lang = String::new();
    let mut fence_lines: Vec<String> = Vec::new();

    let flush_fence = |out: &mut Vec<FormattedBlock>, lang: &str, lines: &[String]| {
        let fence_w = body_w;
        let code_style = th.code_block_style();
        let header_base = if no_bg { th.muted_style() } else { code_style };
        let copy_label = "[copy]";
        let copy_w = UnicodeWidthStr::width(copy_label);

        let mut header_spans: Vec<Span<'static>> =
            vec![Span::styled(gutter.to_string(), th.canvas_style())];

        if fence_w >= 10 {
            let right_pad = 1usize;
            let left_budget = fence_w.saturating_sub(copy_w + right_pad);
            let raw_left = if lang.is_empty() {
                " ".to_string()
            } else {
                format!(" {lang} ")
            };
            let left_str = truncate_display_width(&raw_left, left_budget);
            let left_w = UnicodeWidthStr::width(left_str.as_str());
            let fill_w = left_budget.saturating_sub(left_w);
            let fill_char = if no_bg { "─" } else { " " };
            let fill_str = fill_char.repeat(fill_w);
            let copy_col_start = (g_w + left_w + fill_w) as u16;

            header_spans.push(Span::styled(left_str.clone(), header_base));
            if !fill_str.is_empty() {
                header_spans.push(Span::styled(fill_str.clone(), header_base));
            }
            let copy_style = header_base
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD);
            header_spans.push(Span::styled(copy_label.to_string(), copy_style));
            header_spans.push(Span::styled(" ".repeat(right_pad), header_base));

            let plain = format!("{gutter}{left_str}{fill_str}{copy_label}")
                .trim_end()
                .to_string();

            out.push(FormattedBlock::CodeHeader {
                line: Line::from(header_spans),
                plain,
                copy_payload: lines.join("\n"),
                copy_col_start,
                copy_width: copy_w as u16,
            });
        } else {
            let raw_left = if lang.is_empty() {
                " ".to_string()
            } else {
                format!(" {lang}")
            };
            let left_str = truncate_display_width(&raw_left, fence_w);
            let left_w = UnicodeWidthStr::width(left_str.as_str());
            let fill_w = fence_w.saturating_sub(left_w);
            header_spans.push(Span::styled(left_str.clone(), header_base));
            if fill_w > 0 {
                header_spans.push(Span::styled(" ".repeat(fill_w), header_base));
            }
            let plain = format!("{gutter}{left_str}").trim_end().to_string();
            out.push(FormattedBlock::CodeHeader {
                line: Line::from(header_spans),
                plain,
                copy_payload: lines.join("\n"),
                copy_col_start: 0,
                copy_width: 0,
            });
        }

        let inner_w = fence_w.saturating_sub(2).max(1);
        for code_line in lines {
            let chunks = wrap_hard_by_width(code_line, inner_w);
            for chunk in chunks {
                let content = format!(" {chunk}");
                let used = UnicodeWidthStr::width(content.as_str());
                let pad = fence_w.saturating_sub(used);
                let mut spans = vec![
                    Span::styled(gutter.to_string(), th.canvas_style()),
                    Span::styled(content.clone(), code_style),
                ];
                if pad > 0 {
                    spans.push(Span::styled(" ".repeat(pad), code_style));
                }
                let plain = format!("{gutter}{content}").trim_end().to_string();
                out.push(FormattedBlock::Line(Line::from(spans), plain));
            }
        }
    };

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if let Some(after_ticks) = trimmed.strip_prefix("```") {
            if in_fence {
                flush_fence(&mut out, &fence_lang, &fence_lines);
                in_fence = false;
                fence_lang.clear();
                fence_lines.clear();
            } else {
                in_fence = true;
                fence_lang = after_ticks.trim().to_string();
                fence_lines.clear();
            }
            continue;
        }

        if in_fence {
            fence_lines.push(raw_line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            out.push(FormattedBlock::Line(Line::from(""), String::new()));
            continue;
        }

        if is_horizontal_rule(trimmed) {
            let rule = "─".repeat(body_w);
            let spans = vec![
                Span::styled(gutter.to_string(), th.canvas_style()),
                Span::styled(rule.clone(), th.rule_style(false)),
            ];
            let plain = format!("{gutter}{rule}");
            out.push(FormattedBlock::Line(Line::from(spans), plain));
            continue;
        }

        if let Some(h) = trimmed.strip_prefix("### ") {
            emit_wrapped_md(&mut out, h, gutter, "", "", body_w, th.heading_style(), th);
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("## ") {
            let style = Style::default()
                .fg(to_ratatui_color(p.accent_secondary))
                .add_modifier(Modifier::BOLD);
            emit_wrapped_md(&mut out, h, gutter, "", "", body_w, style, th);
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("# ") {
            let style = Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD);
            emit_wrapped_md(&mut out, h, gutter, "", "", body_w, style, th);
            continue;
        }

        if let Some(bq) = trimmed
            .strip_prefix("> ")
            .or_else(|| trimmed.strip_prefix('>'))
        {
            let q_style = th.muted_style().add_modifier(Modifier::ITALIC);
            let q_w = body_w.saturating_sub(2).max(1);
            for wrapped in wrap_words_by_width(bq.trim_start(), q_w) {
                let mut spans = vec![
                    Span::styled(gutter.to_string(), th.canvas_style()),
                    Span::styled("┃ ".to_string(), th.quote_bar_style()),
                ];
                let mut plain = format!("{gutter}┃ ");
                for sp in parse_inline_md_v2(&wrapped, q_style, th) {
                    plain.push_str(sp.content.as_ref());
                    spans.push(sp);
                }
                out.push(FormattedBlock::Line(
                    Line::from(spans),
                    plain.trim_end().to_string(),
                ));
            }
            continue;
        }

        let lead_spaces = raw_line.chars().take_while(|c| *c == ' ').count();
        let after_indent = &raw_line[lead_spaces..];
        let indent_str = " ".repeat(lead_spaces.min(body_w.saturating_sub(4)));
        if let Some(item) = after_indent
            .strip_prefix("- ")
            .or_else(|| after_indent.strip_prefix("* "))
            .or_else(|| after_indent.strip_prefix("+ "))
        {
            let first_prefix = format!("{indent_str}• ");
            let cont_prefix = " ".repeat(UnicodeWidthStr::width(first_prefix.as_str()));
            emit_wrapped_md(
                &mut out,
                item,
                gutter,
                &first_prefix,
                &cont_prefix,
                body_w,
                th.canvas_style(),
                th,
            );
            continue;
        }

        if let Some((num_prefix, item)) = split_ordered_list(after_indent) {
            let first_prefix = format!("{indent_str}{num_prefix}");
            let cont_prefix = " ".repeat(UnicodeWidthStr::width(first_prefix.as_str()));
            let marker_style = Style::default()
                .fg(to_ratatui_color(p.accent_primary))
                .add_modifier(Modifier::BOLD);
            let avail = body_w
                .saturating_sub(UnicodeWidthStr::width(first_prefix.as_str()))
                .max(1);
            let wrapped_lines = wrap_words_by_width(item, avail);
            for (idx, wrapped) in wrapped_lines.into_iter().enumerate() {
                let mut spans = vec![Span::styled(gutter.to_string(), th.canvas_style())];
                let mut plain = gutter.to_string();
                if idx == 0 {
                    if !indent_str.is_empty() {
                        spans.push(Span::styled(indent_str.clone(), th.canvas_style()));
                        plain.push_str(&indent_str);
                    }
                    spans.push(Span::styled(num_prefix.to_string(), marker_style));
                    plain.push_str(num_prefix);
                } else {
                    spans.push(Span::styled(cont_prefix.clone(), th.canvas_style()));
                    plain.push_str(&cont_prefix);
                }
                for sp in parse_inline_md_v2(&wrapped, th.canvas_style(), th) {
                    plain.push_str(sp.content.as_ref());
                    spans.push(sp);
                }
                out.push(FormattedBlock::Line(
                    Line::from(spans),
                    plain.trim_end().to_string(),
                ));
            }
            continue;
        }

        emit_wrapped_md(
            &mut out,
            raw_line,
            gutter,
            "",
            "",
            body_w,
            th.canvas_style(),
            th,
        );
    }

    if in_fence {
        flush_fence(&mut out, &fence_lang, &fence_lines);
    }

    out
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    let Some(first @ ('-' | '*' | '_')) = chars.next() else {
        return false;
    };
    let mut count = 1usize;
    for c in chars {
        if c == first {
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn split_ordered_list(s: &str) -> Option<(&str, &str)> {
    let digit_end = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end == 0 {
        return None;
    }
    let rest = &s[digit_end..];
    rest.strip_prefix(". ").map(|after| (&s[..digit_end + 2], after))
}

#[allow(clippy::too_many_arguments)]
fn emit_wrapped_md(
    out: &mut Vec<FormattedBlock>,
    text: &str,
    gutter: &str,
    first_prefix: &str,
    cont_prefix: &str,
    body_w: usize,
    base: Style,
    th: &ThemeStyles,
) {
    let prefix_w = UnicodeWidthStr::width(first_prefix);
    let avail = body_w.saturating_sub(prefix_w).max(1);
    let lines = wrap_words_by_width(text, avail);
    for (idx, wrapped) in lines.into_iter().enumerate() {
        let pfx = if idx == 0 { first_prefix } else { cont_prefix };
        let mut spans = vec![Span::styled(gutter.to_string(), th.canvas_style())];
        let mut plain = gutter.to_string();
        if !pfx.is_empty() {
            spans.push(Span::styled(pfx.to_string(), base));
            plain.push_str(pfx);
        }
        for sp in parse_inline_md_v2(&wrapped, base, th) {
            plain.push_str(sp.content.as_ref());
            spans.push(sp);
        }
        out.push(FormattedBlock::Line(
            Line::from(spans),
            plain.trim_end().to_string(),
        ));
    }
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
}
