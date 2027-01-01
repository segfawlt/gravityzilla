use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_UNDO_STACK: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicTokenSpan {
    pub start: usize,
    pub end: usize,
    pub id: u32,
    pub kind: &'static str,
}

pub fn format_attachment_token(mime_type: &str, id: u32) -> String {
    let kind = if mime_type.starts_with("image/") {
        "Image"
    } else if mime_type.eq_ignore_ascii_case("application/pdf") {
        "PDF"
    } else {
        "File"
    };
    format!("[{kind} {id}]")
}

pub fn parse_atomic_tokens(text: &str) -> Vec<AtomicTokenSpan> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let rest = &bytes[i + 1..];
            let matched = if let Some(r) = rest.strip_prefix(b"Image ") {
                Some(("Image", 6usize, r))
            } else if let Some(r) = rest.strip_prefix(b"PDF ") {
                Some(("PDF", 4usize, r))
            } else {
                rest.strip_prefix(b"File ").map(|r| ("File", 5usize, r))
            };
            if let Some((kind, prefix_len, digits_rest)) = matched {
                let mut d_len = 0usize;
                while d_len < digits_rest.len() && d_len < 4 && digits_rest[d_len].is_ascii_digit()
                {
                    d_len += 1;
                }
                if d_len >= 1
                    && digits_rest[0] != b'0'
                    && d_len < digits_rest.len()
                    && digits_rest[d_len] == b']'
                    && let Ok(id_str) = std::str::from_utf8(&digits_rest[..d_len])
                    && let Ok(id) = id_str.parse::<u32>()
                {
                    let end = i + 1 + prefix_len + d_len + 1;
                    out.push(AtomicTokenSpan {
                        start: i,
                        end,
                        id,
                        kind,
                    });
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn find_word_boundary_left_atomic(s: &str, cursor: usize, tokens: &[AtomicTokenSpan]) -> usize {
    let end = clamp_char_boundary(s, cursor);
    let mut pos = end;
    while pos > 0 {
        if let Some(tok) = tokens.iter().find(|t| t.start < pos && pos <= t.end) {
            return tok.start;
        }
        let Some((prev, ch)) = s[..pos].char_indices().next_back() else {
            return 0;
        };
        if ch.is_whitespace() {
            pos = prev;
        } else {
            break;
        }
    }
    if pos == 0 {
        return 0;
    }
    if let Some(tok) = tokens.iter().find(|t| t.start < pos && pos <= t.end) {
        return tok.start;
    }
    let Some((first_idx, first_ch)) = s[..pos].char_indices().next_back() else {
        return 0;
    };
    let target = CharClass::of(first_ch);
    let mut boundary = first_idx;
    while boundary > 0 {
        if tokens.iter().any(|t| t.end == boundary) {
            break;
        }
        let Some((idx, ch)) = s[..boundary].char_indices().next_back() else {
            break;
        };
        if CharClass::of(ch) == target {
            boundary = idx;
        } else {
            break;
        }
    }
    boundary
}

fn find_word_boundary_right_atomic(s: &str, cursor: usize, tokens: &[AtomicTokenSpan]) -> usize {
    let start = clamp_char_boundary(s, cursor);
    let mut pos = start;
    while pos < s.len() {
        if let Some(tok) = tokens.iter().find(|t| t.start <= pos && pos < t.end) {
            return tok.end;
        }
        let Some(ch) = s[pos..].chars().next() else {
            return s.len();
        };
        if ch.is_whitespace() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    if pos >= s.len() {
        return s.len();
    }
    if let Some(tok) = tokens.iter().find(|t| t.start <= pos && pos < t.end) {
        return tok.end;
    }
    let Some(first_ch) = s[pos..].chars().next() else {
        return s.len();
    };
    let target = CharClass::of(first_ch);
    let mut boundary = pos + first_ch.len_utf8();
    while boundary < s.len() {
        if tokens.iter().any(|t| t.start == boundary) {
            break;
        }
        let Some(ch) = s[boundary..].chars().next() else {
            break;
        };
        if CharClass::of(ch) == target {
            boundary += ch.len_utf8();
        } else {
            break;
        }
    }
    boundary
}

fn find_next_word_start_atomic(text: &str, cursor: usize, tokens: &[AtomicTokenSpan]) -> usize {
    let cur = clamp_char_boundary(text, cursor);
    if cur >= text.len() {
        return cur;
    }
    let mut pos = cur;
    if let Some(tok) = tokens.iter().find(|t| t.start <= pos && pos < t.end) {
        pos = tok.end;
        while pos < text.len() {
            let Some(ch) = text[pos..].chars().next() else {
                return text.len();
            };
            if ch.is_whitespace() {
                pos += ch.len_utf8();
            } else {
                return pos;
            }
        }
        return text.len();
    }
    let Some(first) = text[pos..].chars().next() else {
        return cur;
    };
    let first_class = CharClass::of(first);
    if first_class != CharClass::Space {
        pos += first.len_utf8();
        while pos < text.len() {
            if tokens.iter().any(|t| t.start == pos) {
                return pos;
            }
            let Some(ch) = text[pos..].chars().next() else {
                return text.len();
            };
            let c = CharClass::of(ch);
            if c == CharClass::Space {
                while pos < text.len() {
                    let Some(ws_ch) = text[pos..].chars().next() else {
                        return text.len();
                    };
                    if ws_ch.is_whitespace() {
                        pos += ws_ch.len_utf8();
                    } else {
                        return pos;
                    }
                }
                return text.len();
            } else if c != first_class {
                return pos;
            }
            pos += ch.len_utf8();
        }
        return text.len();
    }
    pos += first.len_utf8();
    while pos < text.len() {
        let Some(ch) = text[pos..].chars().next() else {
            return text.len();
        };
        if !ch.is_whitespace() {
            return pos;
        }
        pos += ch.len_utf8();
    }
    text.len()
}

fn inner_word_range_atomic(
    text: &str,
    cursor: usize,
    tokens: &[AtomicTokenSpan],
) -> Option<(usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let mut cur = clamp_char_boundary(text, cursor);
    let (line_start, line_end) = line_bounds_at(text, cur);
    if line_start == line_end {
        return None;
    }
    if cur >= line_end {
        if let Some(tok) = tokens.iter().find(|t| t.end == line_end && t.start >= line_start) {
            return Some((tok.start, tok.end));
        }
        cur = line_start + text[line_start..line_end].char_indices().next_back()?.0;
    }
    if let Some(tok) = tokens.iter().find(|t| t.start <= cur && cur < t.end) {
        return Some((tok.start, tok.end));
    }
    let ch = text[cur..line_end].chars().next()?;
    let target = CharClass::of(ch);
    let mut start = cur;
    while start > line_start {
        if tokens.iter().any(|t| t.end == start) {
            break;
        }
        let Some((off, prev)) = text[line_start..start].char_indices().next_back() else {
            break;
        };
        if CharClass::of(prev) == target {
            start = line_start + off;
        } else {
            break;
        }
    }
    let mut end = cur + ch.len_utf8();
    while end < line_end {
        if tokens.iter().any(|t| t.start == end) {
            break;
        }
        let Some(next) = text[end..line_end].chars().next() else {
            break;
        };
        if CharClass::of(next) == target {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    Some((start, end))
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VimMode {
    #[default]
    Insert,
    Normal,
    VisualChar,
    VisualLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOp {
    Delete,
    DeleteInner,
    Change,
    ChangeInner,
    Yank,
    G,
    Z,
    FindChar { till: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VimKeyOutcome {
    pub handled: bool,
    pub yanked_osc52: Option<String>,
    pub toggle_details: bool,
    pub center_transcript_bottom: bool,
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

fn line_bounds_at(text: &str, byte_idx: usize) -> (usize, usize) {
    let cur = clamp_char_boundary(text, byte_idx);
    let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[cur..]
        .find('\n')
        .map(|off| cur + off)
        .unwrap_or(text.len());
    (line_start, line_end)
}

fn inner_word_range(text: &str, cursor: usize) -> Option<(usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let mut cur = clamp_char_boundary(text, cursor);
    let (line_start, line_end) = line_bounds_at(text, cur);
    if line_start == line_end {
        return None;
    }
    if cur >= line_end {
        cur = line_start + text[line_start..line_end].char_indices().next_back()?.0;
    }
    let ch = text[cur..line_end].chars().next()?;
    let target = CharClass::of(ch);
    let mut start = cur;
    for (off, prev) in text[line_start..cur].char_indices().rev() {
        if CharClass::of(prev) == target {
            start = line_start + off;
        } else {
            break;
        }
    }
    let mut end = cur + ch.len_utf8();
    while end < line_end {
        let Some(next) = text[end..line_end].chars().next() else {
            break;
        };
        if CharClass::of(next) == target {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    Some((start, end))
}

fn find_next_word_start(text: &str, cursor: usize) -> usize {
    let cur = clamp_char_boundary(text, cursor);
    let mut chars = text[cur..].char_indices();
    let Some((_, first)) = chars.next() else {
        return cur;
    };
    let first_class = CharClass::of(first);
    if first_class != CharClass::Space {
        for (off, ch) in chars {
            let c = CharClass::of(ch);
            if c == CharClass::Space {
                let after_ws_start = cur + off;
                for (ws_off, ws_ch) in text[after_ws_start..].char_indices() {
                    if !ws_ch.is_whitespace() {
                        return after_ws_start + ws_off;
                    }
                }
                return text.len();
            } else if c != first_class {
                return cur + off;
            }
        }
        return text.len();
    }
    for (off, ch) in chars {
        if !ch.is_whitespace() {
            return cur + off;
        }
    }
    text.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedEditorChunk {
    pub byte_start: usize,
    pub text: String,
    pub absorbed_break_byte: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditor {
    pub text: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub saved_draft: String,
    pub max_history: usize,
    pub vim_mode: VimMode,
    pub pending_op: Option<PendingOp>,
    pub visual_anchor: Option<usize>,
    pub yank_register: String,
    pub atomic_tokens_enabled: bool,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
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
            vim_mode: VimMode::Insert,
            pending_op: None,
            visual_anchor: None,
            yank_register: String::new(),
            atomic_tokens_enabled: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn set_atomic_tokens_enabled(&mut self, enabled: bool) {
        self.atomic_tokens_enabled = enabled;
        if enabled {
            self.cursor = self.snap_cursor_out_of_token(self.cursor, self.vim_mode == VimMode::Normal);
        }
    }

    pub fn atomic_tokens(&self) -> Vec<AtomicTokenSpan> {
        if self.atomic_tokens_enabled {
            parse_atomic_tokens(&self.text)
        } else {
            Vec::new()
        }
    }

    pub fn snap_cursor_out_of_token(&self, idx: usize, prefer_start: bool) -> usize {
        let cur = clamp_char_boundary(&self.text, idx);
        if !self.atomic_tokens_enabled {
            return cur;
        }
        for tok in parse_atomic_tokens(&self.text) {
            if tok.start < cur && cur < tok.end {
                return if prefer_start || cur - tok.start <= tok.end - cur {
                    tok.start
                } else {
                    tok.end
                };
            }
        }
        cur
    }

    pub fn expand_atomic_range(&self, mut lo: usize, mut hi: usize) -> (usize, usize) {
        if !self.atomic_tokens_enabled || lo >= hi {
            return (lo, hi);
        }
        let tokens = parse_atomic_tokens(&self.text);
        loop {
            let mut changed = false;
            for tok in &tokens {
                if tok.start < hi && tok.end > lo {
                    if tok.start < lo {
                        lo = tok.start;
                        changed = true;
                    }
                    if tok.end > hi {
                        hi = tok.end;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        (lo, hi)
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

    pub fn vim_mode(&self) -> VimMode {
        self.vim_mode
    }

    pub fn vim_mode_badge(&self) -> Option<&'static str> {
        match self.vim_mode {
            VimMode::Insert => None,
            VimMode::Normal => Some("NORMAL"),
            VimMode::VisualChar => Some("VISUAL"),
            VimMode::VisualLine => Some("V-LINE"),
        }
    }

    pub fn reset_transient_vim_state(&mut self) {
        self.pending_op = None;
        self.visual_anchor = None;
        if matches!(self.vim_mode, VimMode::VisualChar | VimMode::VisualLine) {
            self.vim_mode = VimMode::Normal;
            self.clamp_normal_cursor_eol();
        }
    }

    pub fn enter_insert_mode(&mut self) {
        self.vim_mode = VimMode::Insert;
        self.pending_op = None;
        self.visual_anchor = None;
        self.cursor = self.snap_cursor_out_of_token(self.cursor, false);
    }

    pub fn enter_normal_mode(&mut self) {
        self.vim_mode = VimMode::Normal;
        self.pending_op = None;
        self.visual_anchor = None;
        self.clamp_normal_cursor_eol();
    }

    fn clamp_normal_cursor_eol(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, line_end) = line_bounds_at(&self.text, cur);
        if line_start == line_end {
            self.cursor = line_start;
            return;
        }
        if self.atomic_tokens_enabled {
            let tokens = parse_atomic_tokens(&self.text);
            if let Some(tok) = tokens
                .iter()
                .find(|t| t.start >= line_start && t.end == line_end)
                && cur >= tok.start
            {
                self.cursor = tok.start;
                return;
            }
            if let Some(tok) = tokens.iter().find(|t| t.start < cur && cur < t.end) {
                self.cursor = tok.start;
                return;
            }
        }
        if cur >= line_end {
            if let Some((last_off, _)) = self.text[line_start..line_end].char_indices().next_back() {
                self.cursor = line_start + last_off;
            } else {
                self.cursor = line_start;
            }
        } else {
            self.cursor = cur;
        }
    }

    pub fn push_undo(&mut self) {
        if self.undo_stack.last().is_some_and(|(t, _)| t == &self.text) {
            return;
        }
        self.redo_stack.clear();
        if self.undo_stack.len() >= MAX_UNDO_STACK {
            let overflow = self.undo_stack.len() + 1 - MAX_UNDO_STACK;
            self.undo_stack.drain(0..overflow);
        }
        self.undo_stack
            .push((self.text.clone(), clamp_char_boundary(&self.text, self.cursor)));
    }

    pub fn undo(&mut self) -> bool {
        let Some((prev_text, prev_cursor)) = self.undo_stack.pop() else {
            return false;
        };
        if self.redo_stack.len() >= MAX_UNDO_STACK {
            let overflow = self.redo_stack.len() + 1 - MAX_UNDO_STACK;
            self.redo_stack.drain(0..overflow);
        }
        self.redo_stack
            .push((self.text.clone(), clamp_char_boundary(&self.text, self.cursor)));
        self.text = prev_text;
        self.cursor = self.snap_cursor_out_of_token(prev_cursor, self.vim_mode == VimMode::Normal);
        self.reset_transient_vim_state();
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some((next_text, next_cursor)) = self.redo_stack.pop() else {
            return false;
        };
        if self.undo_stack.len() >= MAX_UNDO_STACK {
            let overflow = self.undo_stack.len() + 1 - MAX_UNDO_STACK;
            self.undo_stack.drain(0..overflow);
        }
        self.undo_stack
            .push((self.text.clone(), clamp_char_boundary(&self.text, self.cursor)));
        self.text = next_text;
        self.cursor = self.snap_cursor_out_of_token(next_cursor, self.vim_mode == VimMode::Normal);
        self.reset_transient_vim_state();
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
        true
    }

    pub fn visual_byte_range(&self) -> Option<(usize, usize)> {
        if !matches!(self.vim_mode, VimMode::VisualChar | VimMode::VisualLine) {
            return None;
        }
        let raw_anchor = self.visual_anchor?;
        let anchor = clamp_char_boundary(&self.text, raw_anchor);
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (lo, hi) = if anchor <= cur {
            (anchor, cur)
        } else {
            (cur, anchor)
        };
        match self.vim_mode {
            VimMode::VisualChar => {
                if self.text.is_empty() {
                    return Some((0, 0));
                }
                let hi_end = if hi < self.text.len() {
                    match self.text[hi..].chars().next() {
                        Some('\n') if lo == hi && line_bounds_at(&self.text, lo).0 == lo => hi + 1,
                        Some(ch) if ch != '\n' => hi + ch.len_utf8(),
                        _ => hi,
                    }
                } else {
                    hi
                };
                Some(self.expand_atomic_range(lo, hi_end))
            }
            VimMode::VisualLine => {
                let (lo_start, _) = line_bounds_at(&self.text, lo);
                let (_, hi_end) = line_bounds_at(&self.text, hi);
                let end = if hi_end < self.text.len() {
                    hi_end + 1
                } else {
                    hi_end
                };
                Some((lo_start, end))
            }
            _ => None,
        }
    }

    pub fn set_text(&mut self, s: impl Into<String>) {
        let normalized = normalize_newlines(&s.into());
        self.cursor = normalized.len();
        self.text = normalized;
        self.reset_transient_vim_state();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.history_idx = None;
        self.reset_transient_vim_state();
    }

    pub fn insert_char(&mut self, ch: char) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        let mapped = if ch == '\r' { '\n' } else { ch };
        self.text.insert(cur, mapped);
        self.cursor = cur + mapped.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        let normalized = normalize_newlines(s);
        self.text.insert_str(cur, &normalized);
        self.cursor = cur + normalized.len();
    }

    pub fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    fn expand_atomic_range_checked(&self, lo: usize, hi: usize) -> (usize, usize, bool) {
        if !self.atomic_tokens_enabled || lo >= hi {
            return (lo, hi, false);
        }
        let tokens = parse_atomic_tokens(&self.text);
        let hit_token = tokens.iter().any(|tok| tok.start < hi && tok.end > lo);
        let (exp_lo, exp_hi) = self.expand_atomic_range(lo, hi);
        (exp_lo, exp_hi, hit_token)
    }

    pub fn backspace(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        if cur == 0 {
            self.cursor = 0;
            return;
        }
        let Some((prev, _)) = self.text[..cur].char_indices().next_back() else {
            self.cursor = 0;
            return;
        };
        let (lo, hi, hit_token) = self.expand_atomic_range_checked(prev, cur);
        if hit_token {
            self.push_undo();
        }
        self.text.drain(lo..hi);
        self.cursor = lo;
    }

    pub fn delete_forward(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        if cur >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        let Some(ch) = self.text[cur..].chars().next() else {
            return;
        };
        let (lo, hi, hit_token) = self.expand_atomic_range_checked(cur, cur + ch.len_utf8());
        if hit_token {
            self.push_undo();
        }
        self.text.drain(lo..hi);
        self.cursor = lo;
    }

    pub fn delete_word_back(&mut self) {
        if self.atomic_tokens_enabled {
            let cur = self.snap_cursor_out_of_token(self.cursor, false);
            let tokens = parse_atomic_tokens(&self.text);
            let left = find_word_boundary_left_atomic(&self.text, cur, &tokens);
            let (lo, hi, hit_token) = self.expand_atomic_range_checked(left, cur);
            if hit_token {
                self.push_undo();
            }
            self.text.drain(lo..hi);
            self.cursor = lo;
            return;
        }
        let (next_text, next_cursor) = delete_word_backward(&self.text, self.cursor);
        self.text = next_text;
        self.cursor = next_cursor;
    }

    pub fn delete_word_fwd(&mut self) {
        if self.atomic_tokens_enabled {
            let cur = self.snap_cursor_out_of_token(self.cursor, false);
            let tokens = parse_atomic_tokens(&self.text);
            let right = find_word_boundary_right_atomic(&self.text, cur, &tokens);
            let (lo, hi, hit_token) = self.expand_atomic_range_checked(cur, right);
            if hit_token {
                self.push_undo();
            }
            self.text.drain(lo..hi);
            self.cursor = lo;
            return;
        }
        let (next_text, next_cursor) = delete_word_forward(&self.text, self.cursor);
        self.text = next_text;
        self.cursor = next_cursor;
    }

    pub fn move_left(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, true);
        if cur == 0 {
            self.cursor = 0;
            return;
        }
        if self.atomic_tokens_enabled
            && let Some(tok) = parse_atomic_tokens(&self.text)
                .into_iter()
                .find(|t| t.end == cur)
        {
            self.cursor = tok.start;
            return;
        }
        if let Some((prev, _)) = self.text[..cur].char_indices().next_back() {
            self.cursor = self.snap_cursor_out_of_token(prev, true);
        }
    }

    pub fn move_right(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        if cur >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        if self.atomic_tokens_enabled
            && let Some(tok) = parse_atomic_tokens(&self.text)
                .into_iter()
                .find(|t| t.start == cur)
        {
            self.cursor = tok.end;
            return;
        }
        if let Some(ch) = self.text[cur..].chars().next() {
            self.cursor = self.snap_cursor_out_of_token(cur + ch.len_utf8(), false);
        }
    }

    pub fn move_word_left(&mut self) {
        if self.atomic_tokens_enabled {
            let tokens = parse_atomic_tokens(&self.text);
            self.cursor = find_word_boundary_left_atomic(&self.text, self.cursor, &tokens);
            return;
        }
        self.cursor = find_word_boundary_left(&self.text, self.cursor);
    }

    pub fn move_word_right(&mut self) {
        if self.atomic_tokens_enabled {
            let tokens = parse_atomic_tokens(&self.text);
            self.cursor = find_word_boundary_right_atomic(&self.text, self.cursor, &tokens);
            return;
        }
        self.cursor = find_word_boundary_right(&self.text, self.cursor);
    }

    fn current_line_bounds(&self) -> (usize, usize) {
        line_bounds_at(&self.text, self.cursor)
    }

    pub fn move_line_start(&mut self) {
        let (line_start, _) = self.current_line_bounds();
        self.cursor = line_start;
    }

    pub fn move_line_end(&mut self) {
        let (_, line_end) = self.current_line_bounds();
        self.cursor = line_end;
    }

    pub fn move_first_non_blank(&mut self) {
        let (line_start, line_end) = self.current_line_bounds();
        let line = &self.text[line_start..line_end];
        if let Some((off, _)) = line.char_indices().find(|(_, ch)| !ch.is_whitespace()) {
            self.cursor = line_start + off;
        } else {
            self.cursor = line_start;
        }
    }

    pub fn move_word_end(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        if cur >= self.text.len() {
            self.clamp_normal_cursor_eol();
            return;
        }
        if self.atomic_tokens_enabled {
            let tokens = parse_atomic_tokens(&self.text);
            let mut pos = if let Some(tok) = tokens.iter().find(|t| t.start <= cur && cur < t.end) {
                tok.end
            } else {
                let Some(cur_ch) = self.text[cur..].chars().next() else {
                    return;
                };
                cur + cur_ch.len_utf8()
            };
            if pos >= self.text.len() {
                self.clamp_normal_cursor_eol();
                return;
            }
            while pos < self.text.len() {
                let Some(ch) = self.text[pos..].chars().next() else {
                    break;
                };
                if ch.is_whitespace() {
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            if pos >= self.text.len() {
                self.cursor = self.snap_cursor_out_of_token(self.text.len().saturating_sub(1), true);
                self.clamp_normal_cursor_eol();
                return;
            }
            if let Some(tok) = tokens.iter().find(|t| t.start == pos) {
                self.cursor = tok.start;
                return;
            }
            let Some(first_ch) = self.text[pos..].chars().next() else {
                return;
            };
            let target = CharClass::of(first_ch);
            let mut last_idx = pos;
            pos += first_ch.len_utf8();
            while pos < self.text.len() {
                if tokens.iter().any(|t| t.start == pos) {
                    break;
                }
                let Some(ch) = self.text[pos..].chars().next() else {
                    break;
                };
                if CharClass::of(ch) == target {
                    last_idx = pos;
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            self.cursor = last_idx;
            return;
        }
        let mut iter = self.text[cur..].char_indices().peekable();
        let Some((_, cur_ch)) = iter.next() else {
            return;
        };
        let mut last_idx = cur;
        let next_start = cur + cur_ch.len_utf8();
        if next_start >= self.text.len() {
            self.cursor = cur;
            return;
        }
        let mut iter = self.text[next_start..].char_indices().peekable();
        while let Some(&(off, ch)) = iter.peek() {
            if ch.is_whitespace() {
                iter.next();
                last_idx = next_start + off;
            } else {
                break;
            }
        }
        let Some((first_off, first_ch)) = iter.next() else {
            self.cursor = last_idx;
            self.clamp_normal_cursor_eol();
            return;
        };
        let target = CharClass::of(first_ch);
        last_idx = next_start + first_off;
        for (off, ch) in iter {
            if CharClass::of(ch) == target {
                last_idx = next_start + off;
            } else {
                break;
            }
        }
        self.cursor = last_idx;
    }

    pub fn move_buffer_top(&mut self) {
        self.cursor = 0;
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
    }

    pub fn move_buffer_bottom(&mut self) {
        let last_start = self.text.rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.cursor = last_start;
        self.move_first_non_blank();
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
    }

    pub fn move_up_line(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, _) = self.current_line_bounds();
        if line_start == 0 {
            return;
        }
        let col = self.text[line_start..cur].chars().count();
        let prev_end = line_start - 1;
        let prev_start = self.text[..prev_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let off = byte_index_for_char_col(&self.text[prev_start..prev_end], col);
        self.cursor = self.snap_cursor_out_of_token(prev_start + off, self.vim_mode == VimMode::Normal);
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
    }

    pub fn move_down_line(&mut self) {
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let (line_start, line_end) = self.current_line_bounds();
        if line_end >= self.text.len() {
            return;
        }
        let col = self.text[line_start..cur].chars().count();
        let next_start = line_end + 1;
        let next_end = self.text[next_start..]
            .find('\n')
            .map(|off| next_start + off)
            .unwrap_or(self.text.len());
        let off = byte_index_for_char_col(&self.text[next_start..next_end], col);
        self.cursor = self.snap_cursor_out_of_token(next_start + off, self.vim_mode == VimMode::Normal);
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
    }

    pub fn delete_to_line_start(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        let (line_start, _) = self.current_line_bounds();
        if line_start < cur {
            let (lo, hi, hit_token) = self.expand_atomic_range_checked(line_start, cur);
            if hit_token {
                self.push_undo();
            }
            self.text.drain(lo..hi);
            self.cursor = lo;
        }
    }

    pub fn delete_to_line_end(&mut self) {
        let cur = self.snap_cursor_out_of_token(self.cursor, false);
        let (_, line_end) = self.current_line_bounds();
        if cur < line_end {
            let (lo, hi, hit_token) = self.expand_atomic_range_checked(cur, line_end);
            if hit_token {
                self.push_undo();
            }
            self.text.drain(lo..hi);
            self.cursor = lo;
            return;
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
            self.cursor = self.snap_cursor_out_of_token(prev_start + off, self.vim_mode == VimMode::Normal);
            if self.vim_mode == VimMode::Normal {
                self.clamp_normal_cursor_eol();
            }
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
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
        }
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
            self.cursor = self.snap_cursor_out_of_token(next_start + off, self.vim_mode == VimMode::Normal);
            if self.vim_mode == VimMode::Normal {
                self.clamp_normal_cursor_eol();
            }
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
        if self.vim_mode == VimMode::Normal {
            self.clamp_normal_cursor_eol();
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
        self.reset_transient_vim_state();
        Some(submitted)
    }

    fn delete_current_line_yank(&mut self) -> String {
        let (line_start, line_end) = self.current_line_bounds();
        let yanked = self.text[line_start..line_end].to_string();
        let (del_start, del_end) = if line_end < self.text.len() {
            (line_start, line_end + 1)
        } else if line_start > 0 {
            (line_start - 1, line_end)
        } else {
            (line_start, line_end)
        };
        self.text.drain(del_start..del_end);
        self.cursor = clamp_char_boundary(&self.text, del_start);
        self.move_line_start();
        self.yank_register = format!("{yanked}\n");
        self.yank_register.clone()
    }

    fn find_char_on_line(&mut self, target: char, till: bool) {
        let cur = self.snap_cursor_out_of_token(self.cursor, true);
        let (_, line_end) = self.current_line_bounds();
        if cur >= line_end {
            return;
        }
        let tokens = self.atomic_tokens();
        let search_start = if let Some(tok) = tokens.iter().find(|t| t.start == cur) {
            tok.end
        } else {
            let Some(first) = self.text[cur..].chars().next() else {
                return;
            };
            cur + first.len_utf8()
        };
        if search_start >= line_end {
            return;
        }
        if let Some((off, _)) = self.text[search_start..line_end]
            .char_indices()
            .find(|(off, c)| {
                let abs = search_start + *off;
                *c == target && !tokens.iter().any(|t| t.start < abs && abs < t.end)
            })
        {
            let found = search_start + off;
            if till {
                if let Some((prev, _)) = self.text[..found].char_indices().next_back() {
                    self.cursor = self.snap_cursor_out_of_token(prev, true);
                }
            } else {
                self.cursor = found;
            }
        }
    }

    pub fn handle_vim_key(&mut self, ch: char) -> VimKeyOutcome {
        if self.vim_mode == VimMode::Insert {
            return VimKeyOutcome::default();
        }

        if let Some(op) = self.pending_op.take() {
            let mut outcome = VimKeyOutcome {
                handled: true,
                ..Default::default()
            };
            match (op, ch) {
                (PendingOp::FindChar { till }, target) => {
                    self.find_char_on_line(target, till);
                    return outcome;
                }
                (PendingOp::G, 'g') => {
                    self.move_buffer_top();
                    return outcome;
                }
                (PendingOp::Z, 'z') => {
                    outcome.center_transcript_bottom = true;
                    return outcome;
                }
                (PendingOp::Z, 'a') => {
                    outcome.toggle_details = true;
                    return outcome;
                }
                (PendingOp::Delete, 'd') => {
                    self.push_undo();
                    let y = self.delete_current_line_yank();
                    self.clamp_normal_cursor_eol();
                    outcome.yanked_osc52 = Some(y);
                    return outcome;
                }
                (PendingOp::Delete, 'w') => {
                    self.push_undo();
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let tokens = self.atomic_tokens();
                    let end = if self.atomic_tokens_enabled {
                        find_next_word_start_atomic(&self.text, cur, &tokens)
                    } else {
                        find_next_word_start(&self.text, cur)
                    };
                    if end > cur {
                        let (lo, hi) = self.expand_atomic_range(cur, end);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.clamp_normal_cursor_eol();
                    return outcome;
                }
                (PendingOp::Delete, '$') => {
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let (_, line_end) = self.current_line_bounds();
                    if cur < line_end {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(cur, line_end);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.clamp_normal_cursor_eol();
                    return outcome;
                }
                (PendingOp::Delete, '0') => {
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let (line_start, _) = self.current_line_bounds();
                    if line_start < cur {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(line_start, cur);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.clamp_normal_cursor_eol();
                    return outcome;
                }
                (PendingOp::Delete, 'i') => {
                    self.pending_op = Some(PendingOp::DeleteInner);
                    return outcome;
                }
                (PendingOp::DeleteInner, 'w') => {
                    let range = if self.atomic_tokens_enabled {
                        let tokens = parse_atomic_tokens(&self.text);
                        inner_word_range_atomic(&self.text, self.cursor, &tokens)
                    } else {
                        inner_word_range(&self.text, self.cursor)
                    };
                    if let Some((s, e)) = range {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(s, e);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.clamp_normal_cursor_eol();
                    return outcome;
                }
                (PendingOp::Change, 'c') => {
                    self.push_undo();
                    let (line_start, line_end) = self.current_line_bounds();
                    let y = self.text[line_start..line_end].to_string();
                    self.text.drain(line_start..line_end);
                    self.cursor = line_start;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                    self.enter_insert_mode();
                    return outcome;
                }
                (PendingOp::Change, 'w') => {
                    self.push_undo();
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let end = if self.atomic_tokens_enabled {
                        let tokens = parse_atomic_tokens(&self.text);
                        find_word_boundary_right_atomic(&self.text, cur, &tokens)
                    } else {
                        find_word_boundary_right(&self.text, cur)
                    };
                    if end > cur {
                        let (lo, hi) = self.expand_atomic_range(cur, end);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.enter_insert_mode();
                    return outcome;
                }
                (PendingOp::Change, '$') => {
                    self.push_undo();
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let (_, line_end) = self.current_line_bounds();
                    if cur < line_end {
                        let (lo, hi) = self.expand_atomic_range(cur, line_end);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.enter_insert_mode();
                    return outcome;
                }
                (PendingOp::Change, 'i') => {
                    self.pending_op = Some(PendingOp::ChangeInner);
                    return outcome;
                }
                (PendingOp::ChangeInner, 'w') => {
                    let range = if self.atomic_tokens_enabled {
                        let tokens = parse_atomic_tokens(&self.text);
                        inner_word_range_atomic(&self.text, self.cursor, &tokens)
                    } else {
                        inner_word_range(&self.text, self.cursor)
                    };
                    if let Some((s, e)) = range {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(s, e);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = lo;
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.enter_insert_mode();
                    return outcome;
                }
                (PendingOp::Yank, 'y') => {
                    let (line_start, line_end) = self.current_line_bounds();
                    let y = format!("{}\n", &self.text[line_start..line_end]);
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                    return outcome;
                }
                (PendingOp::Yank, 'w') => {
                    let cur = self.snap_cursor_out_of_token(self.cursor, true);
                    let end = if self.atomic_tokens_enabled {
                        let tokens = parse_atomic_tokens(&self.text);
                        find_word_boundary_right_atomic(&self.text, cur, &tokens)
                    } else {
                        find_word_boundary_right(&self.text, cur)
                    };
                    let y = self.text[cur..end].to_string();
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                    return outcome;
                }
                _ => {
                    return VimKeyOutcome::default();
                }
            }
        }

        let mut outcome = VimKeyOutcome {
            handled: true,
            ..Default::default()
        };

        if matches!(self.vim_mode, VimMode::VisualChar | VimMode::VisualLine) {
            match ch {
                'h' => self.move_left(),
                'j' => self.move_down_line(),
                'k' => self.move_up_line(),
                'l' => self.move_right(),
                'w' => {
                    if self.atomic_tokens_enabled {
                        let tokens = parse_atomic_tokens(&self.text);
                        self.cursor = find_next_word_start_atomic(&self.text, self.cursor, &tokens);
                    } else {
                        self.cursor = find_next_word_start(&self.text, self.cursor);
                    }
                }
                'b' => self.move_word_left(),
                'e' => self.move_word_end(),
                '0' => self.move_line_start(),
                '^' => self.move_first_non_blank(),
                '$' => self.move_line_end(),
                'G' => self.move_buffer_bottom(),
                'g' => self.pending_op = Some(PendingOp::G),
                'f' => self.pending_op = Some(PendingOp::FindChar { till: false }),
                't' => self.pending_op = Some(PendingOp::FindChar { till: true }),
                'v' => {
                    if self.vim_mode == VimMode::VisualChar {
                        self.reset_transient_vim_state();
                    } else {
                        self.vim_mode = VimMode::VisualChar;
                    }
                }
                'V' => {
                    if self.vim_mode == VimMode::VisualLine {
                        self.reset_transient_vim_state();
                    } else {
                        self.vim_mode = VimMode::VisualLine;
                    }
                }
                'y' => {
                    if let Some((s, e)) = self.visual_byte_range() {
                        let (lo, hi) = self.expand_atomic_range(s, e);
                        let y = self.text[lo..hi].to_string();
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                        self.cursor = lo;
                    }
                    self.reset_transient_vim_state();
                }
                'd' | 'x' => {
                    if let Some((s, e)) = self.visual_byte_range() {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(s, e);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = self.snap_cursor_out_of_token(lo, true);
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.reset_transient_vim_state();
                }
                'c' | 's' => {
                    if let Some((s, e)) = self.visual_byte_range() {
                        self.push_undo();
                        let (lo, hi) = self.expand_atomic_range(s, e);
                        let y = self.text[lo..hi].to_string();
                        self.text.drain(lo..hi);
                        self.cursor = self.snap_cursor_out_of_token(lo, false);
                        self.yank_register = y.clone();
                        outcome.yanked_osc52 = Some(y);
                    }
                    self.enter_insert_mode();
                }
                _ => {
                    outcome.handled = false;
                }
            }
            return outcome;
        }

        match ch {
            'h' => {
                let (line_start, _) = self.current_line_bounds();
                let cur = clamp_char_boundary(&self.text, self.cursor);
                if cur > line_start {
                    self.move_left();
                }
            }
            'l' => {
                let (_, line_end) = self.current_line_bounds();
                let cur = clamp_char_boundary(&self.text, self.cursor);
                if cur < line_end {
                    self.move_right();
                    self.clamp_normal_cursor_eol();
                }
            }
            'j' => self.move_down_or_history(),
            'k' => self.move_up_or_history(),
            'w' => {
                if self.atomic_tokens_enabled {
                    let tokens = parse_atomic_tokens(&self.text);
                    self.cursor = find_next_word_start_atomic(&self.text, self.cursor, &tokens);
                } else {
                    self.cursor = find_next_word_start(&self.text, self.cursor);
                }
                self.clamp_normal_cursor_eol();
            }
            'b' => {
                self.move_word_left();
                self.clamp_normal_cursor_eol();
            }
            'e' => self.move_word_end(),
            '0' => self.move_line_start(),
            '^' => self.move_first_non_blank(),
            '$' => {
                self.move_line_end();
                self.clamp_normal_cursor_eol();
            }
            'G' => self.move_buffer_bottom(),
            'g' => self.pending_op = Some(PendingOp::G),
            'z' => self.pending_op = Some(PendingOp::Z),
            'f' => self.pending_op = Some(PendingOp::FindChar { till: false }),
            't' => self.pending_op = Some(PendingOp::FindChar { till: true }),
            'd' => self.pending_op = Some(PendingOp::Delete),
            'c' => self.pending_op = Some(PendingOp::Change),
            'y' => self.pending_op = Some(PendingOp::Yank),
            'i' => self.enter_insert_mode(),
            'a' => {
                let (_, line_end) = self.current_line_bounds();
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                if cur < line_end {
                    self.move_right();
                }
                self.enter_insert_mode();
            }
            'I' => {
                self.move_first_non_blank();
                self.enter_insert_mode();
            }
            'A' => {
                self.move_line_end();
                self.enter_insert_mode();
            }
            'o' => {
                self.push_undo();
                self.move_line_end();
                self.insert_newline();
                self.enter_insert_mode();
            }
            'O' => {
                self.push_undo();
                self.move_line_start();
                self.insert_newline();
                self.move_left();
                self.enter_insert_mode();
            }
            's' => {
                self.push_undo();
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                let (_, line_end) = self.current_line_bounds();
                if cur < line_end
                    && let Some(c) = self.text[cur..].chars().next()
                {
                    let (lo, hi) = self.expand_atomic_range(cur, cur + c.len_utf8());
                    let y = self.text[lo..hi].to_string();
                    self.text.drain(lo..hi);
                    self.cursor = lo;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                }
                self.enter_insert_mode();
            }
            'S' => {
                self.push_undo();
                let (line_start, line_end) = self.current_line_bounds();
                let y = self.text[line_start..line_end].to_string();
                self.text.drain(line_start..line_end);
                self.cursor = line_start;
                self.yank_register = y.clone();
                outcome.yanked_osc52 = Some(y);
                self.enter_insert_mode();
            }
            'C' => {
                self.push_undo();
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                let (_, line_end) = self.current_line_bounds();
                if cur < line_end {
                    let (lo, hi) = self.expand_atomic_range(cur, line_end);
                    let y = self.text[lo..hi].to_string();
                    self.text.drain(lo..hi);
                    self.cursor = lo;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                }
                self.enter_insert_mode();
            }
            'D' => {
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                let (_, line_end) = self.current_line_bounds();
                if cur < line_end {
                    self.push_undo();
                    let (lo, hi) = self.expand_atomic_range(cur, line_end);
                    let y = self.text[lo..hi].to_string();
                    self.text.drain(lo..hi);
                    self.cursor = lo;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                }
                self.clamp_normal_cursor_eol();
            }
            'x' => {
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                let (_, line_end) = self.current_line_bounds();
                if cur < line_end
                    && let Some(c) = self.text[cur..].chars().next()
                {
                    self.push_undo();
                    let (lo, hi) = self.expand_atomic_range(cur, cur + c.len_utf8());
                    let y = self.text[lo..hi].to_string();
                    self.text.drain(lo..hi);
                    self.cursor = lo;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                    self.clamp_normal_cursor_eol();
                }
            }
            'X' => {
                let cur = self.snap_cursor_out_of_token(self.cursor, true);
                let (line_start, _) = self.current_line_bounds();
                if cur > line_start
                    && let Some((prev, _)) = self.text[line_start..cur].char_indices().next_back()
                {
                    self.push_undo();
                    let abs = line_start + prev;
                    let (lo, hi) = self.expand_atomic_range(abs, cur);
                    let y = self.text[lo..hi].to_string();
                    self.text.drain(lo..hi);
                    self.cursor = lo;
                    self.yank_register = y.clone();
                    outcome.yanked_osc52 = Some(y);
                }
            }
            'p' => {
                if !self.yank_register.is_empty() {
                    self.push_undo();
                    let paste = self.yank_register.clone();
                    if paste.ends_with('\n') {
                        self.move_line_end();
                        self.insert_newline();
                        let trimmed = paste.strip_suffix('\n').unwrap_or(&paste);
                        let start = self.cursor;
                        self.insert_str(trimmed);
                        self.cursor = start;
                    } else {
                        let (_, line_end) = self.current_line_bounds();
                        let cur = clamp_char_boundary(&self.text, self.cursor);
                        if cur < line_end {
                            self.move_right();
                        }
                        self.insert_str(&paste);
                        self.move_left();
                    }
                    self.clamp_normal_cursor_eol();
                }
            }
            'P' => {
                if !self.yank_register.is_empty() {
                    self.push_undo();
                    let paste = self.yank_register.clone();
                    if paste.ends_with('\n') {
                        self.move_line_start();
                        let start = self.cursor;
                        self.insert_str(&paste);
                        self.cursor = start;
                    } else {
                        self.insert_str(&paste);
                        self.move_left();
                    }
                    self.clamp_normal_cursor_eol();
                }
            }
            'u' => {
                self.undo();
            }
            'v' => {
                self.vim_mode = VimMode::VisualChar;
                self.visual_anchor = Some(clamp_char_boundary(&self.text, self.cursor));
            }
            'V' => {
                self.vim_mode = VimMode::VisualLine;
                self.visual_anchor = Some(clamp_char_boundary(&self.text, self.cursor));
            }
            _ => {
                self.pending_op = None;
                outcome.handled = false;
            }
        }
        outcome
    }

    pub fn wrapped_chunks(
        &self,
        width: usize,
        max_lines: usize,
    ) -> (Vec<WrappedEditorChunk>, usize, usize) {
        let w = width.max(4);
        let max_rows = max_lines.max(1);
        let cur = clamp_char_boundary(&self.text, self.cursor);
        let atomic_tokens = if self.atomic_tokens_enabled {
            parse_atomic_tokens(&self.text)
        } else {
            Vec::new()
        };

        let mut chunks: Vec<WrappedEditorChunk> = Vec::new();
        let mut cur_row = 0usize;
        let mut cur_col = 0usize;
        let mut line_start = 0usize;

        loop {
            let line_end = self.text[line_start..]
                .find('\n')
                .map(|off| line_start + off)
                .unwrap_or(self.text.len());
            let line_slice = &self.text[line_start..line_end];
            let cursor_in_line = cur >= line_start && cur <= line_end;

            if line_slice.is_empty() {
                if cursor_in_line {
                    cur_row = chunks.len();
                    cur_col = 0;
                }
                chunks.push(WrappedEditorChunk {
                    byte_start: line_start,
                    text: String::new(),
                    absorbed_break_byte: None,
                });
            } else {
                let first_chunk_row = chunks.len();
                let mut line_spans: Vec<(usize, usize, usize, Option<usize>)> = Vec::new();
                let is_break_ws = |rel_byte: usize, ch: char| -> bool {
                    if !ch.is_whitespace() {
                        return false;
                    }
                    let abs = line_start + rel_byte;
                    !atomic_tokens.iter().any(|t| abs >= t.start && abs < t.end)
                };
                let mut pos = 0usize;
                while pos < line_slice.len() {
                    let mut hard_end = pos;
                    let mut hard_width = 0usize;
                    let mut scan = pos;
                    while scan < line_slice.len() {
                        let abs = line_start + scan;
                        if !atomic_tokens.is_empty()
                            && let Some(tok) = atomic_tokens.iter().find(|t| t.start == abs)
                        {
                            let tok_end_rel = tok.end - line_start;
                            let tok_w = line_slice[scan..tok_end_rel].width();
                            if hard_width > 0 && hard_width + tok_w > w {
                                break;
                            }
                            if tok_w <= w {
                                hard_width += tok_w;
                                scan = tok_end_rel;
                                hard_end = scan;
                                continue;
                            }
                        }
                        let ch = line_slice[scan..].chars().next().unwrap();
                        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
                        if hard_width > 0 && hard_width + ch_w > w {
                            break;
                        }
                        hard_width += ch_w;
                        scan += ch.len_utf8();
                        hard_end = scan;
                    }
                    if hard_end == line_slice.len() {
                        line_spans.push((
                            line_start + pos,
                            line_start + hard_end,
                            line_start + hard_end,
                            None,
                        ));
                        break;
                    }
                    let next_ch = line_slice[hard_end..].chars().next().unwrap();
                    if is_break_ws(hard_end, next_ch) {
                        let ws_end = hard_end + next_ch.len_utf8();
                        line_spans.push((
                            line_start + pos,
                            line_start + ws_end,
                            line_start + hard_end,
                            Some(line_start + hard_end),
                        ));
                        pos = ws_end;
                        if pos == line_slice.len() {
                            line_spans.push((
                                line_start + pos,
                                line_start + pos,
                                line_start + pos,
                                None,
                            ));
                        }
                    } else if let Some((off, ch)) = line_slice[pos..hard_end]
                        .char_indices()
                        .rfind(|&(off, ch)| is_break_ws(pos + off, ch))
                    {
                        let break_end = pos + off + ch.len_utf8();
                        line_spans.push((
                            line_start + pos,
                            line_start + break_end,
                            line_start + break_end,
                            None,
                        ));
                        pos = break_end;
                    } else {
                        line_spans.push((
                            line_start + pos,
                            line_start + hard_end,
                            line_start + hard_end,
                            None,
                        ));
                        pos = hard_end;
                    }
                }
                for (idx, &(c_start, c_end, c_vis_end, absorbed_break_byte)) in
                    line_spans.iter().enumerate()
                {
                    let is_last = idx + 1 == line_spans.len();
                    if cursor_in_line && cur >= c_start && (cur < c_end || (is_last && cur == c_end))
                    {
                        cur_row = first_chunk_row + idx;
                        cur_col = self.text[c_start..cur.min(c_vis_end)].width();
                    }
                    chunks.push(WrappedEditorChunk {
                        byte_start: c_start,
                        text: self.text[c_start..c_vis_end].to_string(),
                        absorbed_break_byte,
                    });
                }
            }

            if line_end == self.text.len() {
                break;
            }
            line_start = line_end + 1;
        }

        if chunks.is_empty() {
            return (
                vec![WrappedEditorChunk {
                    byte_start: 0,
                    text: String::new(),
                    absorbed_break_byte: None,
                }],
                0,
                0,
            );
        }

        let scroll_start = if cur_row >= max_rows {
            cur_row + 1 - max_rows
        } else {
            0
        };
        let scroll_end = (scroll_start + max_rows).min(chunks.len());
        let visible = chunks[scroll_start..scroll_end].to_vec();
        let vis_row = cur_row - scroll_start;
        (visible, vis_row, cur_col)
    }

    pub fn wrapped_lines(&self, width: usize, max_lines: usize) -> (Vec<String>, usize, usize) {
        let (chunks, vis_row, cur_col) = self.wrapped_chunks(width, max_lines);
        (chunks.into_iter().map(|c| c.text).collect(), vis_row, cur_col)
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

    #[test]
    fn wrapped_lines_wraps_whole_words_and_tracks_cursor_boundaries() {
        let mut ed = TextEditor::with_text("when I reach the end");
        let (vis, row, col) = ed.wrapped_lines(18, 4);
        assert_eq!(vis, vec!["when I reach the ", "end"]);
        assert_eq!((row, col), (1, 3));

        ed.cursor = 17; // 'e' in "end"
        let (vis_word_start, row_s, col_s) = ed.wrapped_lines(18, 4);
        assert_eq!(vis_word_start, vec!["when I reach the ", "end"]);
        assert_eq!((row_s, col_s), (1, 0));

        ed.cursor = 16; // trailing space before "end"
        let (vis_space, row_sp, col_sp) = ed.wrapped_lines(18, 4);
        assert_eq!(vis_space, vec!["when I reach the ", "end"]);
        assert_eq!((row_sp, col_sp), (0, 16));
    }

    #[test]
    fn wrapped_lines_exact_width_word_absorbs_break_space() {
        let mut ed = TextEditor::with_text("1234567890 ");
        let (vis, row, col) = ed.wrapped_lines(10, 4);
        assert_eq!(vis, vec!["1234567890", ""]);
        assert_eq!((row, col), (1, 0));

        ed.cursor = 10; // at the absorbed break space
        let (vis_at_ws, row_ws, col_ws) = ed.wrapped_lines(10, 4);
        assert_eq!(vis_at_ws, vec!["1234567890", ""]);
        assert_eq!((row_ws, col_ws), (0, 10));

        let mut ed2 = TextEditor::with_text("1234567890 abc");
        let (vis2, row2, col2) = ed2.wrapped_lines(10, 4);
        assert_eq!(vis2, vec!["1234567890", "abc"]);
        assert_eq!((row2, col2), (1, 3));

        ed2.cursor = 10;
        let (_, r10, c10) = ed2.wrapped_lines(10, 4);
        assert_eq!((r10, c10), (0, 10));

        ed2.cursor = 11; // 'a' in "abc" — no leading space on row 1
        let (_, r11, c11) = ed2.wrapped_lines(10, 4);
        assert_eq!((r11, c11), (1, 0));
    }

    #[test]
    fn wrapped_lines_multi_spaces_and_overlong_word_fallback() {
        let ed_sp = TextEditor::with_text("hello       world");
        let (vis_sp, _, _) = ed_sp.wrapped_lines(10, 4);
        assert_eq!(vis_sp, vec!["hello     ", " world"]);
        assert!(vis_sp.iter().all(|l| l.width() <= 10), "got {vis_sp:?}");

        let ed_sp6 = TextEditor::with_text("hello      world");
        let (vis_sp6, _, _) = ed_sp6.wrapped_lines(10, 4);
        assert_eq!(vis_sp6, vec!["hello     ", "world"]);

        let ed_long = TextEditor::with_text("hi supercalifragilistic");
        let (vis_long, row_long, col_long) = ed_long.wrapped_lines(10, 4);
        assert_eq!(vis_long, vec!["hi ", "supercalif", "ragilistic"]);
        assert_eq!((row_long, col_long), (2, 10));
    }

    #[test]
    fn vim_utf8_normal_clamp_and_operators() {
        let mut ed = TextEditor::with_text("hi 🦀\n漢字 Phúc Thịnh");
        ed.cursor = "hi 🦀".len();
        ed.enter_normal_mode();
        assert_eq!(ed.vim_mode(), VimMode::Normal);
        assert_eq!(ed.vim_mode_badge(), Some("NORMAL"));
        assert_eq!(&ed.text()[ed.cursor()..ed.cursor() + '🦀'.len_utf8()], "🦀");

        let x_out = ed.handle_vim_key('x');
        assert!(x_out.handled);
        assert_eq!(x_out.yanked_osc52.as_deref(), Some("🦀"));
        assert_eq!(ed.text(), "hi \n漢字 Phúc Thịnh");
        assert!(ed.undo());
        assert_eq!(ed.text(), "hi 🦀\n漢字 Phúc Thịnh");
        assert!(ed.redo());
        assert_eq!(ed.text(), "hi \n漢字 Phúc Thịnh");

        ed.handle_vim_key('j');
        ed.handle_vim_key('0');
        ed.handle_vim_key('d');
        ed.handle_vim_key('w');
        assert_eq!(ed.text(), "hi \nPhúc Thịnh");

        ed.handle_vim_key('c');
        ed.handle_vim_key('i');
        ed.handle_vim_key('w');
        assert_eq!(ed.vim_mode(), VimMode::Insert);
        assert_eq!(ed.text(), "hi \n Thịnh");
        ed.insert_str("An");
        assert_eq!(ed.text(), "hi \nAn Thịnh");

        ed.enter_normal_mode();
        ed.handle_vim_key('y');
        let yy = ed.handle_vim_key('y');
        assert_eq!(yy.yanked_osc52.as_deref(), Some("An Thịnh\n"));
        ed.handle_vim_key('p');
        assert_eq!(ed.text(), "hi \nAn Thịnh\nAn Thịnh");
        ed.handle_vim_key('d');
        ed.handle_vim_key('d');
        assert_eq!(ed.text(), "hi \nAn Thịnh");

        ed.handle_vim_key('0');
        ed.handle_vim_key('v');
        assert_eq!(ed.vim_mode_badge(), Some("VISUAL"));
        ed.handle_vim_key('l');
        ed.handle_vim_key('d');
        assert_eq!(ed.vim_mode(), VimMode::Normal);
        assert_eq!(ed.text(), "hi \n Thịnh");
    }

    #[test]
    fn vim_pending_op_cancel_undo_cap_and_wide_wrap() {
        let mut ed = TextEditor::with_text("🦀漢字");
        ed.enter_normal_mode();
        ed.handle_vim_key('d');
        assert_eq!(ed.pending_op, Some(PendingOp::Delete));
        let unk = ed.handle_vim_key('?');
        assert!(!unk.handled);
        assert_eq!(ed.pending_op, None);

        assert!(ed.handle_vim_key('z').handled);
        assert!(ed.handle_vim_key('z').center_transcript_bottom);
        assert!(ed.handle_vim_key('z').handled);
        assert!(ed.handle_vim_key('a').toggle_details);

        let mut empty = TextEditor::new();
        empty.enter_normal_mode();
        assert_eq!(empty.cursor(), 0);
        empty.handle_vim_key('x');
        empty.handle_vim_key('d');
        empty.handle_vim_key('d');
        assert!(empty.text().is_empty());

        let mut capped = TextEditor::with_text("0");
        for i in 1..=120 {
            capped.push_undo();
            capped.set_text(i.to_string());
        }
        let mut undone = 0;
        while capped.undo() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO_STACK);

        let wide = TextEditor::with_text("🦀漢字");
        let (vis, row, col) = wide.wrapped_lines(4, 3);
        assert_eq!(vis, vec!["🦀漢", "字"]);
        assert_eq!((row, col), (1, 2));
    }

    #[test]
    fn diw_never_merges_across_newlines_and_visual_char_deletes_empty_line() {
        let mut ed = TextEditor::with_text("foo\nbar");
        ed.cursor = 0;
        ed.enter_normal_mode();
        assert!(ed.handle_vim_key('d').handled);
        assert!(ed.handle_vim_key('i').handled);
        assert!(ed.handle_vim_key('w').handled);
        assert_eq!(ed.text, "\nbar");

        let mut ed_empty = TextEditor::with_text("a\n\nb");
        ed_empty.cursor = 2;
        ed_empty.enter_normal_mode();
        assert!(ed_empty.handle_vim_key('v').handled);
        assert!(ed_empty.handle_vim_key('d').handled);
        assert_eq!(ed_empty.text, "a\nb");
    }

    #[test]
    fn vim_d_dollar_d_zero_c_dollar_and_noop_undo_dedup() {
        let mut ed = TextEditor::with_text("alpha beta gamma");
        ed.cursor = 6;
        ed.enter_normal_mode();
        ed.push_undo();
        ed.push_undo();
        ed.handle_vim_key('d');
        ed.handle_vim_key('$');
        assert_eq!(ed.text(), "alpha ");
        assert!(ed.undo());
        assert_eq!(ed.text(), "alpha beta gamma");
        assert!(!ed.undo());

        ed.cursor = 6;
        ed.handle_vim_key('d');
        ed.handle_vim_key('0');
        assert_eq!(ed.text(), "beta gamma");
        assert_eq!(ed.cursor(), 0);

        ed.cursor = 5;
        ed.handle_vim_key('c');
        ed.handle_vim_key('$');
        assert_eq!(ed.vim_mode(), VimMode::Insert);
        assert_eq!(ed.text(), "beta ");
    }

    #[test]
    fn vim_normal_j_k_navigates_multiline_and_history_while_visual_clamps() {
        let mut ed = TextEditor::with_text("first 🦀");
        assert_eq!(ed.take_submitted().as_deref(), Some("first 🦀"));
        ed.set_text("top\nbottom");
        assert_eq!(ed.take_submitted().as_deref(), Some("top\nbottom"));

        ed.set_text("draft 1\ndraft 2");
        ed.enter_normal_mode();
        assert_eq!(ed.cursor(), "draft 1\ndraft ".len());

        // First 'k' moves within multi-line draft before recalling history.
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.cursor(), "draft ".len());

        // Second 'k' saves draft and recalls newest entry, clamping cursor on 'm'.
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.history_idx, Some(1));
        assert_eq!(ed.saved_draft, "draft 1\ndraft 2");
        assert_eq!(ed.text(), "top\nbottom");
        assert_eq!(&ed.text()[ed.cursor()..ed.cursor() + 1], "m");

        // Third 'k' moves to top line of recalled multi-line entry.
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.history_idx, Some(1));
        assert_eq!(ed.text(), "top\nbottom");
        assert_eq!(&ed.text()[ed.cursor()..ed.cursor() + 1], "p");

        // Fourth 'k' recalls oldest entry with UTF-8 safe EOL clamping on '🦀'.
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.history_idx, Some(0));
        assert_eq!(ed.text(), "first 🦀");
        assert_eq!(&ed.text()[ed.cursor()..], "🦀");

        // Fifth 'k' stays clamped on oldest entry.
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.history_idx, Some(0));
        assert_eq!(ed.text(), "first 🦀");
        assert_eq!(&ed.text()[ed.cursor()..], "🦀");

        // 'j' steps forward to newest entry, then restores saved draft.
        assert!(ed.handle_vim_key('j').handled);
        assert_eq!(ed.history_idx, Some(1));
        assert_eq!(ed.text(), "top\nbottom");
        assert_eq!(&ed.text()[ed.cursor()..ed.cursor() + 1], "m");

        assert!(ed.handle_vim_key('j').handled);
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(&ed.text()[ed.cursor()..ed.cursor() + 1], "2");

        // VisualChar and VisualLine keep j/k clamped to buffer without recalling history.
        ed.cursor = 0;
        assert!(ed.handle_vim_key('v').handled);
        assert_eq!(ed.vim_mode(), VimMode::VisualChar);
        assert_eq!(ed.visual_anchor, Some(0));
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.visual_anchor, Some(0));
        assert!(ed.handle_vim_key('j').handled);
        assert!(ed.handle_vim_key('j').handled);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.visual_anchor, Some(0));

        ed.enter_normal_mode();
        ed.cursor = 0;
        assert!(ed.handle_vim_key('V').handled);
        assert_eq!(ed.vim_mode(), VimMode::VisualLine);
        assert_eq!(ed.visual_anchor, Some(0));
        assert!(ed.handle_vim_key('k').handled);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.visual_anchor, Some(0));
        assert!(ed.handle_vim_key('j').handled);
        assert!(ed.handle_vim_key('j').handled);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.history_idx, None);
        assert_eq!(ed.visual_anchor, Some(0));

        // Pending operator 'd' followed by 'k' cancels pending_op without recalling history.
        ed.enter_normal_mode();
        ed.cursor = 0;
        assert!(ed.handle_vim_key('d').handled);
        assert_eq!(ed.pending_op, Some(PendingOp::Delete));
        let dk = ed.handle_vim_key('k');
        assert!(!dk.handled);
        assert_eq!(ed.pending_op, None);
        assert_eq!(ed.text(), "draft 1\ndraft 2");
        assert_eq!(ed.history_idx, None);
    }

    #[test]
    fn atomic_tokens_parse_move_delete_vim_and_undo() {
        assert_eq!(format_attachment_token("image/png", 1), "[Image 1]");
        assert_eq!(format_attachment_token("application/pdf", 2), "[PDF 2]");
        assert_eq!(format_attachment_token("text/plain", 3), "[File 3]");

        let parsed = parse_atomic_tokens("a [Image 1] [PDF 12] [File 0] [Image 12345] [File 3]");
        assert_eq!(parsed.len(), 3);
        assert_eq!((parsed[0].id, parsed[0].kind), (1, "Image"));
        assert_eq!((parsed[1].id, parsed[1].kind), (12, "PDF"));
        assert_eq!((parsed[2].id, parsed[2].kind), (3, "File"));

        // Single Backspace after token removes entire token.
        let mut ed = TextEditor::new();
        ed.set_atomic_tokens_enabled(true);
        ed.insert_str("hi [Image 1]");
        ed.push_undo();
        ed.backspace();
        assert_eq!(ed.text(), "hi ");
        assert_eq!(ed.cursor(), 3);
        assert!(ed.undo());
        assert_eq!(ed.text(), "hi [Image 1]");

        // Single Delete before token removes entire token.
        ed.cursor = 3;
        ed.delete_forward();
        assert_eq!(ed.text(), "hi ");
        assert_eq!(ed.cursor(), 3);
        assert!(ed.undo());

        // Left/Right jump across token in one step.
        ed.cursor = ed.text().len();
        ed.move_left();
        assert_eq!(ed.cursor(), 3);
        ed.move_right();
        assert_eq!(ed.cursor(), ed.text().len());

        // Ctrl+W deletes whole token cleanly.
        ed.delete_word_back();
        assert_eq!(ed.text(), "hi ");
        assert!(ed.undo());

        // Vim Normal EOL clamps to '[', 'a' appends after ']', 'x'/'dw'/'diw'/Visual delete whole token.
        ed.set_text("see [Image 1]");
        ed.enter_normal_mode();
        assert_eq!(ed.cursor(), 4);
        ed.handle_vim_key('a');
        assert_eq!(ed.vim_mode(), VimMode::Insert);
        assert_eq!(ed.cursor(), ed.text().len());
        ed.insert_str(" now");
        assert_eq!(ed.text(), "see [Image 1] now");

        ed.cursor = 4;
        ed.enter_normal_mode();
        ed.handle_vim_key('x');
        assert_eq!(ed.text(), "see  now");
        assert!(ed.undo());
        assert_eq!(ed.text(), "see [Image 1] now");

        ed.cursor = 4;
        ed.handle_vim_key('d');
        ed.handle_vim_key('w');
        assert_eq!(ed.text(), "see now");
        assert!(ed.undo());

        ed.cursor = 4;
        ed.handle_vim_key('d');
        ed.handle_vim_key('i');
        ed.handle_vim_key('w');
        assert_eq!(ed.text(), "see  now");
        assert!(ed.undo());

        ed.cursor = 4;
        ed.handle_vim_key('v');
        ed.handle_vim_key('l');
        ed.handle_vim_key('d');
        assert_eq!(ed.text(), "see now");
        assert!(ed.undo());
        assert_eq!(ed.text(), "see [Image 1] now");
    }
}
