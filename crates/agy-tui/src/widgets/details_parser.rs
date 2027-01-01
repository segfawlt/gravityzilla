#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageSegment {
    Prose(String),
    Details {
        index: usize,
        summary: String,
        body: String,
        default_open: bool,
    },
}

fn consume_st_terminated_bytes(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() {
        if bytes[*i] == 0x07 {
            *i += 1;
            break;
        }
        if bytes[*i] == 0x1b && *i + 1 < bytes.len() && bytes[*i + 1] == b'\\' {
            *i += 2;
            break;
        }
        if bytes[*i] == 0xc2 && *i + 1 < bytes.len() && bytes[*i + 1] == 0x9c {
            *i += 2;
            break;
        }
        *i += 1;
    }
}

fn consume_csi_bytes(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && (0x20..=0x3f).contains(&bytes[*i]) {
        *i += 1;
    }
    if *i < bytes.len() && (0x40..=0x7e).contains(&bytes[*i]) {
        *i += 1;
    }
}

pub fn strip_ansi_and_controls(raw: &str) -> String {
    if raw
        .bytes()
        .all(|b| (0x20..=0x7e).contains(&b) || b == b'\n' || b == b'\t')
    {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    consume_csi_bytes(bytes, &mut i);
                }
                b']' | b'P' | b'X' | b'^' | b'_' => {
                    i += 1;
                    consume_st_terminated_bytes(bytes, &mut i);
                }
                _ => {
                    i += raw[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            continue;
        }

        if bytes[i] < 0x20 && bytes[i] != b'\n' && bytes[i] != b'\t' {
            i += 1;
            continue;
        }

        let ch = raw[i..].chars().next().unwrap();
        if ch == '\u{009b}' {
            i += ch.len_utf8();
            consume_csi_bytes(bytes, &mut i);
            continue;
        }
        if matches!(
            ch,
            '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}'
        ) {
            i += ch.len_utf8();
            consume_st_terminated_bytes(bytes, &mut i);
            continue;
        }
        if ch == '\x7f' || ('\u{0080}'..='\u{009f}').contains(&ch) {
            i += ch.len_utf8();
            continue;
        }
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn parse_fence_line(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == first).count();
    if count < 3 {
        return None;
    }
    if first == b'`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

/// Replaces exact-length CommonMark inline backtick code spans with equal-length
/// ASCII spaces so literal `<details>` / `</details>` mentions inside backticks
/// never disturb tag matching or byte offsets.
fn mask_inline_code_spans(line: &str) -> String {
    if !line.contains('`') {
        return line.to_string();
    }
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut pos = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let open_start = i;
        while i < len && bytes[i] == b'`' {
            i += 1;
        }
        let run_len = i - open_start;
        let mut j = i;
        let mut close_start = None;
        while j < len {
            let Some(rel) = bytes[j..].iter().position(|&b| b == b'`') else {
                break;
            };
            let next = j + rel;
            let mut k = next;
            while k < len && bytes[k] == b'`' {
                k += 1;
            }
            if k - next == run_len {
                close_start = Some(next);
                break;
            }
            j = k;
        }
        if let Some(cs) = close_start {
            let span_end = cs + run_len;
            out.push_str(&line[pos..open_start]);
            for _ in open_start..span_end {
                out.push(' ');
            }
            pos = span_end;
            i = span_end;
        }
    }

    if pos == 0 {
        line.to_string()
    } else {
        out.push_str(&line[pos..]);
        out
    }
}

fn is_closing_fence(line: &str, fence_ch: u8, fence_len: usize) -> bool {
    let Some((ch, len)) = parse_fence_line(line) else {
        return false;
    };
    if ch != fence_ch || len < fence_len {
        return false;
    }
    line.trim_start_matches(' ')[len..].trim().is_empty()
}

fn clean_summary_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            '\n' | '\r' if !in_tag => out.push(' '),
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "Details".to_string()
    } else {
        collapsed
    }
}

fn match_details_open(line: &str) -> Option<(usize, bool)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 || !trimmed.starts_with('<') {
        return None;
    }
    let after_lt = &trimmed[1..];
    if after_lt.len() < 7 || !after_lt[..7].eq_ignore_ascii_case("details") {
        return None;
    }
    let after_name = &after_lt[7..];
    let first_after = after_name.chars().next()?;
    if !first_after.is_whitespace() && first_after != '>' {
        return None;
    }
    let gt_off = after_name.find('>')?;
    let attrs = &after_name[..gt_off];
    let default_open = attrs.split_whitespace().any(|tok| {
        let lower = tok.to_ascii_lowercase();
        lower == "open" || lower.starts_with("open=")
    });
    Some((indent + 1 + 7 + gt_off + 1, default_open))
}

fn match_details_close(line: &str) -> Option<usize> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 || !trimmed.starts_with("</") {
        return None;
    }
    let after = &trimmed[2..];
    if after.len() < 7 || !after[..7].eq_ignore_ascii_case("details") {
        return None;
    }
    let tail = &after[7..];
    let gt_off = tail.find('>')?;
    if !tail[..gt_off].trim().is_empty() {
        return None;
    }
    Some(indent + 2 + 7 + gt_off + 1)
}

fn extract_summary(inner: &str) -> (String, String) {
    let trimmed_start = inner.trim_start();
    let offset = inner.len() - trimmed_start.len();
    if trimmed_start.len() >= 8 && trimmed_start[..8].eq_ignore_ascii_case("<summary") {
        let after_name = &trimmed_start[8..];
        let valid_delim = after_name
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_whitespace());
        if valid_delim
            && let Some(open_gt) = after_name.find('>')
        {
            let content_start = offset + 8 + open_gt + 1;
            let content_lower = inner[content_start..].to_ascii_lowercase();
            if let Some(close_pos) = content_lower.find("</summary") {
                let after_close = &inner[content_start + close_pos + 9..];
                if let Some(close_gt) = after_close.find('>') {
                    let summary_raw = &inner[content_start..content_start + close_pos];
                    let body_start = content_start + close_pos + 9 + close_gt + 1;
                    let summary = clean_summary_text(summary_raw);
                    let body = inner[body_start..]
                        .strip_prefix("\r\n")
                        .or_else(|| inner[body_start..].strip_prefix('\n'))
                        .unwrap_or(&inner[body_start..])
                        .trim_end()
                        .to_string();
                    return (summary, body);
                }
            }
        }
    }
    ("Details".to_string(), inner.trim().to_string())
}

pub fn parse_details_blocks(markdown: &str) -> Vec<MessageSegment> {
    let cleaned = strip_ansi_and_controls(markdown);
    if cleaned.is_empty() {
        return Vec::new();
    }

    let mut segments: Vec<MessageSegment> = Vec::new();
    let mut prose_buf = String::new();
    let mut active_fence: Option<(u8, usize)> = None;
    let mut details_depth = 0usize;
    let mut details_default_open = false;
    let mut details_inner = String::new();
    let mut details_index = 0usize;

    let mut pos = 0usize;
    while pos < cleaned.len() {
        let nl_off = cleaned[pos..].find('\n');
        let (line_no_nl, line_with_nl, next_pos) = match nl_off {
            Some(off) => {
                let end = pos + off;
                let trimmed_cr = cleaned[pos..end].strip_suffix('\r').unwrap_or(&cleaned[pos..end]);
                (trimmed_cr, &cleaned[pos..=end], end + 1)
            }
            None => {
                let trimmed_cr = cleaned[pos..].strip_suffix('\r').unwrap_or(&cleaned[pos..]);
                (trimmed_cr, &cleaned[pos..], cleaned.len())
            }
        };

        if let Some((f_ch, f_len)) = active_fence {
            if is_closing_fence(line_no_nl, f_ch, f_len) {
                active_fence = None;
            }
            if details_depth > 0 {
                details_inner.push_str(line_with_nl);
            } else {
                prose_buf.push_str(line_with_nl);
            }
            pos = next_pos;
            continue;
        }

        if let Some(fence) = parse_fence_line(line_no_nl) {
            active_fence = Some(fence);
            if details_depth > 0 {
                details_inner.push_str(line_with_nl);
            } else {
                prose_buf.push_str(line_with_nl);
            }
            pos = next_pos;
            continue;
        }

        let scan_line = mask_inline_code_spans(line_no_nl);
        if details_depth == 0 {
            if let Some((open_end, default_open)) = match_details_open(&scan_line) {
                if !prose_buf.is_empty() {
                    segments.push(MessageSegment::Prose(std::mem::take(&mut prose_buf)));
                }
                details_depth = 1;
                details_default_open = default_open;
                details_inner.clear();

                let rest_orig = &line_no_nl[open_end..];
                let rest_scan = &scan_line[open_end..];
                if let Some(close_pos) = rest_scan.to_ascii_lowercase().find("</details>") {
                    details_inner.push_str(&rest_orig[..close_pos]);
                    let (summary, body) = extract_summary(&details_inner);
                    segments.push(MessageSegment::Details {
                        index: details_index,
                        summary,
                        body,
                        default_open: details_default_open,
                    });
                    details_index += 1;
                    details_depth = 0;
                    details_inner.clear();
                    let trailing = &rest_orig[close_pos + 10..];
                    if !trailing.is_empty() {
                        prose_buf.push_str(trailing);
                        if nl_off.is_some() {
                            prose_buf.push('\n');
                        }
                    }
                } else {
                    details_inner.push_str(rest_orig);
                    if nl_off.is_some() {
                        details_inner.push('\n');
                    }
                }
                pos = next_pos;
                continue;
            }
            prose_buf.push_str(line_with_nl);
        } else if match_details_open(&scan_line).is_some() {
            details_depth += 1;
            details_inner.push_str(line_with_nl);
        } else if let Some(close_end) = match_details_close(&scan_line) {
            details_depth -= 1;
            if details_depth == 0 {
                let (summary, body) = extract_summary(&details_inner);
                segments.push(MessageSegment::Details {
                    index: details_index,
                    summary,
                    body,
                    default_open: details_default_open,
                });
                details_index += 1;
                details_inner.clear();
                let trailing = &line_no_nl[close_end..];
                if !trailing.is_empty() {
                    prose_buf.push_str(trailing);
                    if nl_off.is_some() {
                        prose_buf.push('\n');
                    }
                }
            } else {
                details_inner.push_str(line_with_nl);
            }
        } else {
            details_inner.push_str(line_with_nl);
        }

        pos = next_pos;
    }

    if details_depth > 0 {
        let (summary, body) = extract_summary(&details_inner);
        segments.push(MessageSegment::Details {
            index: details_index,
            summary,
            body,
            default_open: details_default_open,
        });
    }
    if !prose_buf.is_empty() {
        segments.push(MessageSegment::Prose(prose_buf));
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_collapsible_details_and_ignores_fenced_code_blocks() {
        let md = "\
Intro line
```html
<details open>
<summary>Inside fence</summary>
Do not collapse me!
</details>
```
<details open>
<summary><b>Build</b> Logs</summary>
line 1
line 2
</details>
Tail prose";
        let segs = parse_details_blocks(md);
        assert_eq!(segs.len(), 3);
        match &segs[0] {
            MessageSegment::Prose(p) => assert!(p.contains("<summary>Inside fence</summary>")),
            other => panic!("expected prose, got {other:?}"),
        }
        assert_eq!(
            segs[1],
            MessageSegment::Details {
                index: 0,
                summary: "Build Logs".to_string(),
                body: "line 1\nline 2".to_string(),
                default_open: true,
            }
        );
        assert_eq!(segs[2], MessageSegment::Prose("Tail prose".to_string()));
    }

    #[test]
    fn strips_ansi_csi_osc_and_control_bytes() {
        let dirty = "hello \x1b[31mred\x1b[0m \x1b]52;c;YWJj\x07world\x00\x08\x7f\u{0085}\u{009b}31mX\u{009b}0m!\n\tok";
        assert_eq!(strip_ansi_and_controls(dirty), "hello red worldX!\n\tok");
    }

    #[test]
    fn strips_dcs_apc_pm_sos_and_c1_introducers() {
        assert_eq!(strip_ansi_and_controls("\x1bP1$r0m\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\x1b_Gf=100;payload\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\x1b^secret\x1b\\ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\x1bXdata\x07ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\x1b]0;title\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\u{0090}dcs\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\u{0098}sos\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\u{009d}osc\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\u{009e}pm\u{009c}ok"), "ok");
        assert_eq!(strip_ansi_and_controls("\u{009f}apc\u{009c}ok"), "ok");
    }

    #[test]
    fn bare_esc_before_multibyte_utf8_advances_cleanly() {
        assert_eq!(strip_ansi_and_controls("\x1bé\x1b中ok"), "ok");
    }

    #[test]
    fn csi_state_machine_preserves_newlines_and_non_ascii() {
        assert_eq!(strip_ansi_and_controls("\u{009b}31mhello"), "hello");
        assert_eq!(strip_ansi_and_controls("\x1b[4:3mhello"), "hello");
        assert_eq!(strip_ansi_and_controls("\x1b[ 1mhello"), "hello");
        assert_eq!(strip_ansi_and_controls("\u{009b} 1mhello"), "hello");
        assert_eq!(strip_ansi_and_controls("\x1b[\nhello"), "\nhello");
        assert_eq!(strip_ansi_and_controls("\u{009b}\nhello"), "\nhello");
        assert_eq!(strip_ansi_and_controls("\x1b[éok"), "éok");
    }

    #[test]
    fn ignores_inline_backtick_details_and_single_line_triple_backticks() {
        let md = "\
Before ```<details>``` inline
<details open>
<summary>Notes</summary>
Mention `</details>` and `` `<details>` `` inline.
Still inside!
</details>
After";
        let segs = parse_details_blocks(md);
        assert_eq!(segs.len(), 3, "segments: {segs:?}");
        assert_eq!(
            segs[1],
            MessageSegment::Details {
                index: 0,
                summary: "Notes".to_string(),
                body: "Mention `</details>` and `` `<details>` `` inline.\nStill inside!"
                    .to_string(),
                default_open: true,
            }
        );
        assert_eq!(segs[2], MessageSegment::Prose("After".to_string()));
    }
}
