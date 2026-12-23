#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharClass {
    Space,
    Word,
    Punct,
}

impl CharClass {
    pub fn of(ch: char) -> Self {
        if ch.is_whitespace() {
            Self::Space
        } else if ch.is_alphanumeric() || ch == '_' {
            Self::Word
        } else {
            Self::Punct
        }
    }
}

pub fn clamp_char_boundary(s: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub fn find_word_boundary_left(s: &str, cursor: usize) -> usize {
    let end = clamp_char_boundary(s, cursor);
    let mut iter = s[..end].char_indices().rev().peekable();

    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }

    let Some((first_idx, first_ch)) = iter.next() else {
        return 0;
    };
    let target = CharClass::of(first_ch);
    let mut boundary = first_idx;

    for (idx, ch) in iter {
        if CharClass::of(ch) == target {
            boundary = idx;
        } else {
            break;
        }
    }

    boundary
}

pub fn find_word_boundary_right(s: &str, cursor: usize) -> usize {
    let start = clamp_char_boundary(s, cursor);
    let mut iter = s[start..].char_indices().peekable();

    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }

    let Some((first_off, first_ch)) = iter.next() else {
        return s.len();
    };
    let target = CharClass::of(first_ch);
    let mut boundary = start + first_off + first_ch.len_utf8();

    for (off, ch) in iter {
        if CharClass::of(ch) == target {
            boundary = start + off + ch.len_utf8();
        } else {
            break;
        }
    }

    boundary
}

pub fn delete_word_backward(s: &str, cursor: usize) -> (String, usize) {
    let cur = clamp_char_boundary(s, cursor);
    let left = find_word_boundary_left(s, cur);
    let mut out = String::with_capacity(s.len().saturating_sub(cur - left));
    out.push_str(&s[..left]);
    out.push_str(&s[cur..]);
    (out, left)
}

pub fn delete_word_forward(s: &str, cursor: usize) -> (String, usize) {
    let cur = clamp_char_boundary(s, cursor);
    let right = find_word_boundary_right(s, cur);
    let mut out = String::with_capacity(s.len().saturating_sub(right - cur));
    out.push_str(&s[..cur]);
    out.push_str(&s[right..]);
    (out, cur)
}

fn normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn byte_index_for_char_col(line: &str, target_col: usize) -> usize {
    if target_col == 0 {
        return 0;
    }
    line.char_indices()
        .nth(target_col)
        .map(|(idx, _)| idx)
        .unwrap_or(line.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditor {
    pub text: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub saved_draft: String,
    pub max_history: usize,
}

impl Default for TextEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEditor {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            saved_draft: String::new(),
            max_history: 100,
        }
    }

    pub fn with_text(s: impl Into<String>) -> Self {
        let mut editor = Self::new();
        editor.set_text(s);
        editor
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set_text(&mut self, s: impl Into<String>) {
        let normalized = normalize_newlines(&s.into());
        self.cursor = normalized.len();
        self.text = normalized;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.history_idx = None;
    }

    pub fn insert_char(&mut self, ch: char) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let mapped = if ch == '\r' { '\n' } else { ch };
        self.text.insert(cur, mapped);
        self.cursor = cur + mapped.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let normalized = normalize_newlines(s);
        self.text.insert_str(cur, &normalized);
        self.cursor = cur + normalized.len();
    }

    pub fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    pub fn backspace(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        if cur == 0 {
            self.cursor = 0;
            return;
        }
        let Some((prev, _)) = self.text[..cur].char_indices().next_back() else {
            self.cursor = 0;
            return;
        };
        self.text.drain(prev..cur);
        self.cursor = prev;
    }

    pub fn delete_forward(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        if cur >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        let Some(ch) = self.text[cur..].chars().next() else {
            return;
        };
        self.text.drain(cur..cur + ch.len_utf8());
        self.cursor = cur;
    }

    pub fn delete_word_back(&mut self) {
        let (next_text, next_cursor) = delete_word_backward(&self.text, self.cursor);
        self.text = next_text;
        self.cursor = next_cursor;
    }

    pub fn delete_word_fwd(&mut self) {
        let (next_text, next_cursor) = delete_word_forward(&self.text, self.cursor);
        self.text = next_text;
        self.cursor = next_cursor;
    }

    pub fn move_left(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        if cur == 0 {
            self.cursor = 0;
            return;
        }
        if let Some((prev, _)) = self.text[..cur].char_indices().next_back() {
            self.cursor = prev;
        }
    }

    pub fn move_right(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        if cur >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        if let Some(ch) = self.text[cur..].chars().next() {
            self.cursor = cur + ch.len_utf8();
        }
    }

    pub fn move_word_left(&mut self) {
        self.cursor = find_word_boundary_left(&self.text, self.cursor);
    }

    pub fn move_word_right(&mut self) {
        self.cursor = find_word_boundary_right(&self.text, self.cursor);
    }

    fn current_line_bounds(&self) -> (usize, usize) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let line_start = self.text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = self.text[cur..]
            .find('\n')
            .map(|off| cur + off)
            .unwrap_or(self.text.len());
        (line_start, line_end)
    }

    pub fn move_line_start(&mut self) {
        let (line_start, _) = self.current_line_bounds();
        self.cursor = line_start;
    }

    pub fn move_line_end(&mut self) {
        let (_, line_end) = self.current_line_bounds();
        self.cursor = line_end;
    }

    pub fn delete_to_line_start(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, _) = self.current_line_bounds();
        if line_start < cur {
            self.text.drain(line_start..cur);
            self.cursor = line_start;
        }
    }

    pub fn delete_to_line_end(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (_, line_end) = self.current_line_bounds();
        if cur < line_end {
            self.text.drain(cur..line_end);
        }
        self.cursor = cur;
    }

    pub fn move_up_or_history(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, _) = self.current_line_bounds();
        if line_start > 0 {
            let col = self.text[line_start..cur].chars().count();
            let prev_end = line_start - 1;
            let prev_start = self.text[..prev_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let off = byte_index_for_char_col(&self.text[prev_start..prev_end], col);
            self.cursor = prev_start + off;
            return;
        }

        if self.history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => {
                self.saved_draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        let entry = self.history[next_idx].clone();
        self.cursor = entry.len();
        self.text = entry;
    }

    pub fn move_down_or_history(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, line_end) = self.current_line_bounds();
        if line_end < self.text.len() {
            let col = self.text[line_start..cur].chars().count();
            let next_start = line_end + 1;
            let next_end = self.text[next_start..]
                .find('\n')
                .map(|off| next_start + off)
                .unwrap_or(self.text.len());
            let off = byte_index_for_char_col(&self.text[next_start..next_end], col);
            self.cursor = next_start + off;
            return;
        }

        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 < self.history.len() {
            let next_idx = idx + 1;
            self.history_idx = Some(next_idx);
            let entry = self.history[next_idx].clone();
            self.cursor = entry.len();
            self.text = entry;
        } else {
            self.history_idx = None;
            let draft = self.saved_draft.clone();
            self.cursor = draft.len();
            self.text = draft;
        }
    }

    pub fn take_submitted(&mut self) -> Option<String> {
        if self.text.trim().is_empty() {
            return None;
        }
        let submitted = self.text.clone();
        if self.max_history > 0 && self.history.last() != Some(&submitted) {
            if self.history.len() >= self.max_history {
                let overflow = self.history.len() + 1 - self.max_history;
                self.history.drain(0..overflow);
            }
            self.history.push(submitted.clone());
        }
        self.text.clear();
        self.cursor = 0;
        self.history_idx = None;
        self.saved_draft.clear();
        Some(submitted)
    }

    pub fn wrapped_lines(&self, width: usize, max_lines: usize) -> (Vec<String>, usize, usize) {
        let w = width.max(4);
        let max_rows = max_lines.max(1);
        let cur = clamp_char_boundary(&self.text, self.cursor);

        let mut lines: Vec<String> = Vec::new();
        let mut cur_row = 0;
        let mut cur_col = 0;
        let mut line_start = 0;

        loop {
            let line_end = self.text[line_start..]
                .find('\n')
                .map(|off| line_start + off)
                .unwrap_or(self.text.len());
            let line_slice = &self.text[line_start..line_end];
            let cursor_in_line = cur >= line_start && cur <= line_end;
            let cursor_char_col = if cursor_in_line {
                self.text[line_start..cur].chars().count()
            } else {
                0
            };

            let total_chars = line_slice.chars().count();
            if total_chars == 0 {
                if cursor_in_line {
                    cur_row = lines.len();
                    cur_col = 0;
                }
                lines.push(String::new());
            } else {
                let mut col_consumed = 0;
                let mut chars = line_slice.chars().peekable();
                let mut placed_cursor = false;
                while chars.peek().is_some() {
                    let mut chunk = String::new();
                    let mut chunk_len = 0;
                    while chunk_len < w {
                        let Some(ch) = chars.next() else {
                            break;
                        };
                        chunk.push(ch);
                        chunk_len += 1;
                    }
                    if cursor_in_line && !placed_cursor {
                        let rel = cursor_char_col.saturating_sub(col_consumed);
                        let is_last_chunk = chars.peek().is_none();
                        if rel < chunk_len || (rel == chunk_len && is_last_chunk) {
                            cur_row = lines.len();
                            cur_col = rel;
                            placed_cursor = true;
                        }
                    }
                    lines.push(chunk);
                    col_consumed += chunk_len;
                }
                if cursor_in_line && !placed_cursor {
                    cur_row = lines.len().saturating_sub(1);
                    cur_col = lines.last().map(|l| l.chars().count()).unwrap_or(0);
                }
            }

            if line_end == self.text.len() {
                break;
            }
            line_start = line_end + 1;
        }

        if lines.is_empty() {
            return (vec![String::new()], 0, 0);
        }

        let scroll_start = if cur_row >= max_rows {
            cur_row + 1 - max_rows
        } else {
            0
        };
        let scroll_end = (scroll_start + max_rows).min(lines.len());
        let visible = lines[scroll_start..scroll_end].to_vec();
        let vis_row = cur_row - scroll_start;
        (visible, vis_row, cur_col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_char_boundary_clamping_and_word_boundaries() {
        let s = "hello 🦀 漢字 Phúc Thịnh!";
        let emoji_start = s.find('🦀').unwrap();
        assert_eq!(clamp_char_boundary(s, emoji_start + 1), emoji_start);
        assert_eq!(clamp_char_boundary(s, emoji_start + 3), emoji_start);
        assert_eq!(clamp_char_boundary(s, 999), s.len());

        let mut c = s.len();
        c = find_word_boundary_left(s, c);
        assert_eq!(&s[c..], "!");
        c = find_word_boundary_left(s, c);
        assert_eq!(&s[c..], "Thịnh!");
        c = find_word_boundary_left(s, c);
        assert_eq!(&s[c..], "Phúc Thịnh!");
        c = find_word_boundary_left(s, c);
        assert_eq!(&s[c..], "漢字 Phúc Thịnh!");
        c = find_word_boundary_left(s, c);
        assert_eq!(&s[c..], "🦀 漢字 Phúc Thịnh!");
        c = find_word_boundary_left(s, c);
        assert_eq!(c, 0);

        let r1 = find_word_boundary_right(s, 0);
        assert_eq!(&s[..r1], "hello");
        let r2 = find_word_boundary_right(s, r1);
        assert_eq!(&s[..r2], "hello 🦀");
        let r3 = find_word_boundary_right(s, r2);
        assert_eq!(&s[..r3], "hello 🦀 漢字");
    }

    #[test]
    fn delete_word_backward_and_forward_utf8() {
        let s = "Phúc 🦀 Thịnh";
        let (out, cur) = delete_word_backward(s, s.len());
        assert_eq!(out, "Phúc 🦀 ");
        assert_eq!(cur, out.len());

        let (out2, cur2) = delete_word_forward(s, 0);
        assert_eq!(out2, " 🦀 Thịnh");
        assert_eq!(cur2, 0);
    }

    #[test]
    fn editor_multiline_history_and_submit() {
        let mut ed = TextEditor::new();
        ed.insert_str("line one\r\nline two");
        assert_eq!(ed.text(), "line one\nline two");

        ed.move_line_start();
        assert_eq!(ed.cursor(), "line one\n".len());
        ed.delete_to_line_end();
        assert_eq!(ed.text(), "line one\n");

        ed.insert_str("🦀漢字");
        ed.move_up_or_history();
        assert_eq!(ed.cursor(), 3);
        ed.move_down_or_history();
        assert_eq!(&ed.text()[..ed.cursor()], "line one\n🦀漢字");

        let sub = ed.take_submitted().unwrap();
        assert_eq!(sub, "line one\n🦀漢字");
        assert!(ed.is_empty());
        assert_eq!(ed.take_submitted(), None);

        ed.insert_str("draft");
        ed.move_up_or_history();
        assert_eq!(ed.text(), "line one\n🦀漢字");
        ed.move_down_or_history();
        assert_eq!(ed.text(), "draft");
    }

    #[test]
    fn wrapped_lines_scrolls_to_keep_cursor_visible() {
        let mut ed = TextEditor::with_text("1234567890abcdef");
        let (vis, row, col) = ed.wrapped_lines(4, 2);
        assert_eq!(vis, vec!["90ab", "cdef"]);
        assert_eq!((row, col), (1, 4));

        ed.cursor = 0;
        let (vis2, row2, col2) = ed.wrapped_lines(4, 2);
        assert_eq!(vis2, vec!["1234", "5678"]);
        assert_eq!((row2, col2), (0, 0));
    }
}
