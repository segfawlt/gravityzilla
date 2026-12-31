use crate::widgets::dms_theme::{RgbColor, TerminalOscPalette};
use agy_protocol::session::AttachmentPayload;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    KeyboardEnhancementFlags, ModifierKeyCode, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::layout::Rect;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

static ACTIVE_TTY_GUARD: AtomicBool = AtomicBool::new(false);
static ACTIVE_KITTY_GUARD: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

pub const BARE_ALT_MAX_MS: u64 = 250;
pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
pub const OSC_PALETTE_QUERY: &[u8] = b"\x1b]10;?\x07\x1b]11;?\x07\x1b]4;0;?\x07\x1b]4;1;?\x07\x1b]4;2;?\x07\x1b]4;3;?\x07\x1b]4;4;?\x07\x1b]4;5;?\x07\x1b]4;6;?\x07\x1b]4;7;?\x07\x1b[c";
const OSC_PROBE_MIN_TIMEOUT: Duration = Duration::from_millis(250);
const OSC_PROBE_MAX_TIMEOUT: Duration = Duration::from_millis(1500);
const OSC_PROBE_MAX_BYTES: usize = 4096;
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);
const CLIPBOARD_LIST_TIMEOUT: Duration = Duration::from_secs(1);
const IMAGE_MIME_PRIORITY: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/webp", "webp"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCaps {
    pub is_tty: bool,
    pub kitty_keyboard: bool,
    pub terminal_palette: Option<TerminalOscPalette>,
}

fn parse_xparse_channel(part: &str) -> Option<u8> {
    if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u16::from_str_radix(part, 16).ok()?;
    Some(match part.len() {
        1 => (v * 17) as u8,
        2 => v as u8,
        3 => (v >> 4) as u8,
        4 => (v >> 8) as u8,
        _ => return None,
    })
}

pub fn parse_osc_color_spec(raw: &str) -> Option<RgbColor> {
    let s = raw.trim();
    if let Some(rest) = s
        .as_bytes()
        .get(..4)
        .filter(|p| p.eq_ignore_ascii_case(b"rgb:"))
        .map(|_| &s[4..])
    {
        let mut parts = rest.split('/');
        let r = parse_xparse_channel(parts.next()?)?;
        let g = parse_xparse_channel(parts.next()?)?;
        let b = parse_xparse_channel(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(RgbColor::new(r, g, b));
    }
    if let Some(rest) = s
        .as_bytes()
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case(b"rgba:"))
        .map(|_| &s[5..])
    {
        let mut parts = rest.split('/');
        let r = parse_xparse_channel(parts.next()?)?;
        let g = parse_xparse_channel(parts.next()?)?;
        let b = parse_xparse_channel(parts.next()?)?;
        let _a = parse_xparse_channel(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(RgbColor::new(r, g, b));
    }
    if s.len() == 13 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = parse_xparse_channel(&s[1..5])?;
        let g = parse_xparse_channel(&s[5..9])?;
        let b = parse_xparse_channel(&s[9..13])?;
        return Some(RgbColor::new(r, g, b));
    }
    RgbColor::from_hex(s)
}

pub fn parse_osc_palette_stream(buf: &[u8]) -> (Option<TerminalOscPalette>, bool) {
    let mut fg: Option<RgbColor> = None;
    let mut bg: Option<RgbColor> = None;
    let mut ansi: [Option<RgbColor>; 8] = [None; 8];
    let mut saw_da1 = false;
    let mut i = 0usize;

    while i < buf.len() {
        if buf[i] != 0x1b {
            i += 1;
            continue;
        }
        if i + 1 >= buf.len() {
            break;
        }
        match buf[i + 1] {
            b']' => {
                let start = i + 2;
                let mut j = start;
                let mut found: Option<(usize, usize)> = None;
                let mut aborted_at: Option<usize> = None;
                while j < buf.len() {
                    if buf[j] == 0x07 {
                        found = Some((j, j + 1));
                        break;
                    }
                    if buf[j] == 0x1b {
                        if j + 1 >= buf.len() {
                            break;
                        }
                        if buf[j + 1] == b'\\' {
                            found = Some((j, j + 2));
                            break;
                        }
                        aborted_at = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(next_esc) = aborted_at {
                    i = next_esc;
                    continue;
                }
                let Some((end, next)) = found else {
                    break;
                };
                if let Ok(payload) = std::str::from_utf8(&buf[start..end]) {
                    if let Some(spec) = payload.strip_prefix("10;") {
                        if let Some(c) = parse_osc_color_spec(spec) {
                            fg = Some(c);
                        }
                    } else if let Some(spec) = payload.strip_prefix("11;") {
                        if let Some(c) = parse_osc_color_spec(spec) {
                            bg = Some(c);
                        }
                    } else if let Some(rest) = payload.strip_prefix("4;")
                        && let Some((idx_s, spec)) = rest.split_once(';')
                        && let Ok(idx) = idx_s.parse::<usize>()
                        && idx < 8
                        && let Some(c) = parse_osc_color_spec(spec)
                    {
                        ansi[idx] = Some(c);
                    }
                }
                i = next;
            }
            b'[' => {
                if i + 2 >= buf.len() {
                    break;
                }
                if buf[i + 2] == b'?' {
                    let mut j = i + 3;
                    while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                        j += 1;
                    }
                    if j >= buf.len() {
                        break;
                    }
                    if buf[j] == b'c' {
                        saw_da1 = true;
                    }
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    let palette = fg
        .zip(bg)
        .map(|(foreground, background)| TerminalOscPalette {
            foreground,
            background,
            ansi,
        });
    (palette, saw_da1)
}

#[cfg(unix)]
fn probe_terminal_osc_palette_fds(
    read_fd: std::os::fd::RawFd,
    out: &mut impl Write,
    timeout: Duration,
) -> Option<TerminalOscPalette> {
    out.write_all(OSC_PALETTE_QUERY).ok()?;
    out.flush().ok()?;

    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];

    while buf.len() < OSC_PROBE_MAX_BYTES {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if rem.is_zero() {
            break;
        }
        let rem_ms = rem.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if prc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if prc == 0 {
            break;
        }
        let room = OSC_PROBE_MAX_BYTES.saturating_sub(buf.len()).min(tmp.len());
        let n = unsafe { libc::read(read_fd, tmp.as_mut_ptr().cast(), room) };
        if n == 0 {
            break;
        }
        if n < 0 {
            let kind = io::Error::last_os_error().kind();
            if kind == io::ErrorKind::Interrupted || kind == io::ErrorKind::WouldBlock {
                continue;
            }
            break;
        }
        buf.extend_from_slice(&tmp[..n as usize]);
        let (pal, saw_da1) = parse_osc_palette_stream(&buf);
        if saw_da1 {
            return pal;
        }
    }

    parse_osc_palette_stream(&buf).0
}

fn probe_terminal_osc_palette_with_timeout(timeout: Duration) -> Option<TerminalOscPalette> {
    if std::env::var("TERM").is_ok_and(|v| v == "dumb")
        || std::env::var("AGY_NO_OSC_QUERY").is_ok_and(|v| v == "1")
    {
        return None;
    }
    #[cfg(unix)]
    {
        probe_terminal_osc_palette_fds(libc::STDIN_FILENO, &mut io::stdout(), timeout)
    }
    #[cfg(not(unix))]
    {
        let _ = timeout;
        None
    }
}

pub struct TerminalGuard {
    pub caps: TerminalCaps,
    restored: bool,
}

pub(crate) fn restore_terminal_from_atomics() -> bool {
    let was_tty = ACTIVE_TTY_GUARD.swap(false, Ordering::SeqCst);
    let was_kitty = ACTIVE_KITTY_GUARD.swap(false, Ordering::SeqCst);
    if !was_tty {
        return false;
    }
    let mut stdout = io::stdout();
    if was_kitty {
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        stdout,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
    true
}

fn install_terminal_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = restore_terminal_from_atomics();
            prev(info);
        }));
    });
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();
        let (terminal_palette, kitty_keyboard) = if is_tty {
            install_terminal_panic_hook();
            enable_raw_mode()?;
            ACTIVE_TTY_GUARD.store(true, Ordering::SeqCst);
            let kitty_t0 = Instant::now();
            let (kitty_keyboard, terminal_answers_da1) = match supports_keyboard_enhancement() {
                Ok(supported) => (supported, true),
                Err(_) => (false, false),
            };
            let kitty_elapsed = kitty_t0.elapsed();
            let osc_timeout = kitty_elapsed
                .saturating_mul(4)
                .clamp(OSC_PROBE_MIN_TIMEOUT, OSC_PROBE_MAX_TIMEOUT);
            let terminal_palette = if terminal_answers_da1 {
                probe_terminal_osc_palette_with_timeout(osc_timeout)
            } else {
                None
            };
            let mut stdout = io::stdout();
            if let Err(e) = execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            ) {
                let _ = restore_terminal_from_atomics();
                return Err(e);
            }
            if kitty_keyboard {
                ACTIVE_KITTY_GUARD.store(true, Ordering::SeqCst);
                if let Err(e) = execute!(
                    stdout,
                    PushKeyboardEnhancementFlags(
                        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                            | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                    )
                ) {
                    let _ = restore_terminal_from_atomics();
                    return Err(e);
                }
            }
            (terminal_palette, kitty_keyboard)
        } else {
            (None, false)
        };
        Ok(Self {
            caps: TerminalCaps {
                is_tty,
                kitty_keyboard,
                terminal_palette,
            },
            restored: false,
        })
    }

    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        if self.caps.is_tty {
            ACTIVE_TTY_GUARD.store(false, Ordering::SeqCst);
            ACTIVE_KITTY_GUARD.store(false, Ordering::SeqCst);
        }
        let mut stdout = io::stdout();
        if self.caps.kitty_keyboard {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        if self.caps.is_tty {
            let _ = execute!(
                stdout,
                DisableFocusChange,
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[derive(Debug, Default, Clone)]
pub struct BareAltDetector {
    pressed_at_ms: Option<u64>,
}

impl BareAltDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&mut self) {
        self.pressed_at_ms = None;
    }

    pub fn on_key_event(&mut self, key: &KeyEvent, now_ms: u64) -> bool {
        match key.code {
            KeyCode::Modifier(ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt) => {
                match key.kind {
                    KeyEventKind::Press => {
                        if key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::SUPER,
                        ) {
                            self.pressed_at_ms = None;
                        } else {
                            self.pressed_at_ms = Some(now_ms);
                        }
                        false
                    }
                    KeyEventKind::Repeat => false,
                    KeyEventKind::Release => self
                        .pressed_at_ms
                        .take()
                        .is_some_and(|t| now_ms.saturating_sub(t) <= BARE_ALT_MAX_MS),
                }
            }
            _ => {
                self.pressed_at_ms = None;
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneId {
    LeftSessions,
    CenterChat,
    RightMargin,
    BtwPane,
    ModalPreview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneDragSelection {
    pub pane: PaneId,
    pub bounds: Rect,
    pub anchor_col: u16,
    pub anchor_row: u16,
    pub head_col: u16,
    pub head_row: u16,
    pub active: bool,
}

impl PaneDragSelection {
    pub fn begin(pane: PaneId, bounds: Rect, col: u16, row: u16) -> Option<Self> {
        if bounds.width == 0 || bounds.height == 0 {
            return None;
        }
        let max_col = bounds.x.saturating_add(bounds.width - 1);
        let max_row = bounds.y.saturating_add(bounds.height - 1);
        if col < bounds.x || col > max_col || row < bounds.y || row > max_row {
            return None;
        }
        Some(Self {
            pane,
            bounds,
            anchor_col: col,
            anchor_row: row,
            head_col: col,
            head_row: row,
            active: true,
        })
    }

    pub fn update_drag(&mut self, col: u16, row: u16) -> i16 {
        let max_col = self
            .bounds
            .x
            .saturating_add(self.bounds.width.saturating_sub(1));
        let max_row = self
            .bounds
            .y
            .saturating_add(self.bounds.height.saturating_sub(1));
        self.head_col = col.clamp(self.bounds.x, max_col);
        self.head_row = row.clamp(self.bounds.y, max_row);
        if row <= self.bounds.y {
            -1
        } else if row >= max_row {
            1
        } else {
            0
        }
    }

    fn normalized(&self) -> ((u16, u16), (u16, u16)) {
        let a = (self.anchor_row, self.anchor_col);
        let b = (self.head_row, self.head_col);
        if a <= b { (a, b) } else { (b, a) }
    }

    pub fn contains_cell(&self, col: u16, row: u16) -> bool {
        if self.bounds.width == 0 || self.bounds.height == 0 {
            return false;
        }
        let max_col = self.bounds.x.saturating_add(self.bounds.width - 1);
        let max_row = self.bounds.y.saturating_add(self.bounds.height - 1);
        if col < self.bounds.x || col > max_col || row < self.bounds.y || row > max_row {
            return false;
        }
        let ((sr, sc), (er, ec)) = self.normalized();
        if row < sr || row > er {
            return false;
        }
        if sr == er {
            col >= sc && col <= ec
        } else if row == sr {
            col >= sc
        } else if row == er {
            col <= ec
        } else {
            true
        }
    }

    pub fn extract_text(&self, rendered_pane_lines: &[String]) -> String {
        if self.bounds.width == 0 || self.bounds.height == 0 {
            return String::new();
        }
        let ((sr, sc), (er, ec)) = self.normalized();
        let pane_w = usize::from(self.bounds.width);
        let mut out = Vec::new();
        for abs_row in sr..=er {
            let rel_row = usize::from(abs_row.saturating_sub(self.bounds.y));
            let line = rendered_pane_lines
                .get(rel_row)
                .map(String::as_str)
                .unwrap_or("");
            let start_c = if abs_row == sr {
                usize::from(sc.saturating_sub(self.bounds.x))
            } else {
                0
            }
            .min(pane_w);
            let end_c = if abs_row == er {
                usize::from(ec.saturating_sub(self.bounds.x)).saturating_add(1)
            } else {
                pane_w
            }
            .min(pane_w);
            let mut segment = String::new();
            let mut col = 0usize;
            let mut last_selected = false;
            for ch in line.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if w == 0 {
                    if last_selected {
                        segment.push(ch);
                    }
                    continue;
                }
                if col >= end_c {
                    break;
                }
                let ch_end = col.saturating_add(w);
                last_selected = ch_end > start_c && col < end_c;
                if last_selected {
                    segment.push(ch);
                }
                col = ch_end;
            }
            out.push(segment.trim_end_matches(' ').to_string());
        }
        out.join("\n")
    }
}

pub fn encode_osc52(text: &str) -> String {
    let b64 = STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{b64}\x07")
}

pub fn write_osc52_to<W: Write>(out: &mut W, text: &str) -> io::Result<()> {
    out.write_all(encode_osc52(text).as_bytes())?;
    out.flush()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOutcome {
    MediaAttachments(Vec<AttachmentPayload>),
    Rejected(String),
    PlainText(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPaste {
    Media(Vec<AttachmentPayload>),
    Text(String),
}

fn env_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !path.is_absolute() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

pub fn is_protected_attachment_path(path: &Path, home: Option<&Path>) -> bool {
    let norm = lexical_normalize(path);
    if let Some(h) = home {
        let h_norm = lexical_normalize(h);
        for blocked in [
            ".ssh",
            ".gnupg",
            ".aws",
            ".azure",
            ".kube",
            ".docker",
            ".config/gcloud",
            ".git-credentials",
        ] {
            let prefix = h_norm.join(blocked);
            if norm.starts_with(&prefix) {
                return true;
            }
        }
    }

    let mut prev_lower = String::new();
    for comp in norm.components() {
        let seg = comp.as_os_str().to_string_lossy();
        let lower = seg.to_ascii_lowercase();
        let is_env_segment = lower == ".env"
            || (lower.starts_with(".env")
                && !matches!(
                    lower.as_str(),
                    ".env.example" | ".env.sample" | ".env.template"
                ));
        if (prev_lower == ".config" && lower == "gcloud")
            || is_env_segment
            || matches!(
                lower.as_str(),
                ".ssh" | ".gnupg" | ".aws" | ".azure" | ".kube" | ".docker" | ".git-credentials"
            )
            || lower.contains("credentials")
        {
            return true;
        }
        prev_lower = lower;
    }

    if let Some(name) = norm.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(".env")
            && !matches!(lower.as_str(), ".env.example" | ".env.sample" | ".env.template")
        {
            return true;
        }
        if lower.ends_with(".pem")
            || lower.ends_with(".key")
            || lower.ends_with(".p12")
            || lower.ends_with(".jks")
        {
            return true;
        }
    }
    false
}

fn media_mime_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}

fn attach_mime_for_path(path: &Path) -> Option<&'static str> {
    if let Some(m) = media_mime_for_path(path) {
        return Some(m);
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" => Some("text/plain"),
        "json" => Some("application/json"),
        "rs" => Some("text/x-rust"),
        "ts" => Some("text/typescript"),
        "py" => Some("text/x-python"),
        _ => None,
    }
}

#[derive(Debug)]
enum ReadFileErr {
    SizeOutOfBounds,
    Other(String),
}

pub(crate) fn has_protected_canonical_parent(path: &Path, home: Option<&Path>) -> bool {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    let Some(file_name) = path.file_name() else {
        return false;
    };
    let Ok(real_parent) = fs::canonicalize(parent) else {
        return false;
    };
    is_protected_attachment_path(&real_parent.join(file_name), home)
}

fn read_regular_nofollow_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ReadFileErr> {
    #[cfg(unix)]
    let file = {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ReadFileErr::Other("path contains interior NUL".to_string()))?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(ReadFileErr::Other(format!(
                "open failed: {}",
                io::Error::last_os_error()
            )));
        }
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(not(unix))]
    let file = File::open(path).map_err(|e| ReadFileErr::Other(format!("open failed: {e}")))?;

    let fmeta = file
        .metadata()
        .map_err(|e| ReadFileErr::Other(format!("fstat failed: {e}")))?;
    if !fmeta.is_file() {
        return Err(ReadFileErr::Other("target is not a regular file".to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fmeta.nlink() != 1 {
            return Err(ReadFileErr::Other(
                "refusing hardlinked media file".to_string(),
            ));
        }
    }
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ReadFileErr::Other(format!("read failed: {e}")))?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err(ReadFileErr::SizeOutOfBounds);
    }
    Ok(buf)
}

fn percent_decode_utf8(input: &str) -> Option<String> {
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

fn unescape_posix_token(raw: &str, double_quoted: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(next) = chars.next()
        {
            if !double_quoted || matches!(next, '"' | '\\' | ' ') {
                out.push(next);
            } else {
                out.push('\\');
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn decode_candidate_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<(PathBuf, bool)> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let decoded = if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        s[1..s.len() - 1].to_string()
    } else if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        unescape_posix_token(&s[1..s.len() - 1], true)
    } else if s.starts_with("file://") {
        let rest = s
            .strip_prefix("file://localhost/")
            .or_else(|| s.strip_prefix("file:///"))
            .map(|r| format!("/{r}"))?;
        percent_decode_utf8(&rest)?
    } else {
        if s.contains("://") {
            return None;
        }
        unescape_posix_token(s, false)
    };
    s = decoded.trim();
    if s.is_empty() || s.contains('\0') {
        return None;
    }
    let looks_like_path = s.starts_with('/')
        || s.starts_with("~/")
        || s == "~"
        || s.starts_with("./")
        || s.starts_with("../")
        || s.contains('/')
        || raw.trim().starts_with("file://");
    let expanded = if s == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home?.join(rest)
    } else {
        PathBuf::from(s)
    };
    let resolved = if expanded.is_relative() {
        if let Some(dir) = cwd {
            dir.join(expanded)
        } else {
            expanded
        }
    } else {
        expanded
    };
    Some((resolved, looks_like_path))
}

pub fn classify_bracketed_paste_in_cwd(raw: &str, cwd: Option<&Path>) -> PasteOutcome {
    let cleaned = raw
        .replace("\x1b[200~", "")
        .replace("\x1b[201~", "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return PasteOutcome::PlainText(raw.to_string());
    }
    let mut lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let has_file_uri = lines.iter().any(|l| l.starts_with("file://"));
    if has_file_uri {
        lines.retain(|l| !l.starts_with('#'));
    }
    if lines.is_empty() {
        return PasteOutcome::PlainText(raw.to_string());
    }

    let home = env_home_dir();
    let mut attachments = Vec::with_capacity(lines.len());
    for line in lines {
        let Some((path, _)) = decode_candidate_path(line, cwd, home.as_deref()) else {
            return PasteOutcome::PlainText(raw.to_string());
        };
        let Some(mime_type) = media_mime_for_path(&path) else {
            return PasteOutcome::PlainText(raw.to_string());
        };
        // Run lexical secret-path guard before canonicalizing parent or open()/fstat().
        if is_protected_attachment_path(&path, home.as_deref())
            || has_protected_canonical_parent(&path, home.as_deref())
        {
            return PasteOutcome::Rejected("Blocked protected path in paste.".to_string());
        }
        match read_regular_nofollow_bytes(&path, MAX_ATTACHMENT_BYTES) {
            Ok(bytes) => {
                let filename = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment")
                    .to_string();
                attachments.push(AttachmentPayload {
                    filename,
                    mime_type: mime_type.to_string(),
                    base64_data: STANDARD.encode(&bytes),
                });
            }
            Err(ReadFileErr::SizeOutOfBounds) => {
                return PasteOutcome::Rejected("Media file exceeds 10 MiB or is empty.".to_string());
            }
            Err(ReadFileErr::Other(_)) => {
                return PasteOutcome::PlainText(raw.to_string());
            }
        }
    }
    PasteOutcome::MediaAttachments(attachments)
}

pub fn classify_bracketed_paste(raw: &str) -> PasteOutcome {
    classify_bracketed_paste_in_cwd(raw, None)
}

pub fn load_attachment_from_path(path: &Path) -> Result<AttachmentPayload, String> {
    let home = env_home_dir();
    if is_protected_attachment_path(path, home.as_deref()) {
        return Err("Refusing to attach protected path.".to_string());
    }
    let mime_type =
        attach_mime_for_path(path).ok_or_else(|| "unsupported attachment extension".to_string())?;
    if has_protected_canonical_parent(path, home.as_deref()) {
        return Err("Refusing to attach protected path.".to_string());
    }
    let bytes = read_regular_nofollow_bytes(path, MAX_ATTACHMENT_BYTES).map_err(|e| match e {
        ReadFileErr::SizeOutOfBounds => "file size out of bounds".to_string(),
        ReadFileErr::Other(msg) => msg,
    })?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid filename".to_string())?
        .to_string();
    Ok(AttachmentPayload {
        filename,
        mime_type: mime_type.to_string(),
        base64_data: STANDARD.encode(&bytes),
    })
}

pub fn load_attachment_from_path_str(raw: &str, cwd: Option<&Path>) -> Result<AttachmentPayload, String> {
    let home = env_home_dir();
    let (path, _) =
        decode_candidate_path(raw, cwd, home.as_deref()).ok_or_else(|| "invalid attachment path".to_string())?;
    load_attachment_from_path(&path)
}

fn is_unix_socket(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

fn discover_wayland_display() -> Option<OsString> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if let Some(val) = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty()) {
        let cand = PathBuf::from(&val);
        let sock_path = if cand.is_absolute() {
            Some(cand)
        } else {
            runtime_dir.as_ref().map(|d| d.join(&cand))
        };
        if sock_path.as_deref().is_some_and(is_unix_socket) {
            return Some(val);
        }
    }
    let runtime_dir = runtime_dir?;
    let mut candidates: Vec<String> = fs::read_dir(runtime_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !name.starts_with("wayland-") || name.ends_with(".lock") {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;
                if !entry.file_type().ok()?.is_socket() {
                    return None;
                }
            }
            Some(name)
        })
        .collect();
    candidates.sort_by_key(|name| {
        let rank = match name.as_str() {
            "wayland-0" => 0u8,
            "wayland-1" => 1u8,
            _ => 2u8,
        };
        (rank, name.clone())
    });
    candidates.into_iter().next().map(OsString::from)
}

fn run_clipboard_cmd_with_env(
    program: &str,
    args: &[&str],
    wayland_display: Option<&OsStr>,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(wd) = wayland_display {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{program} spawn failed: {e}"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("missing stdout pipe".to_string());
    };
    #[cfg(unix)]
    unsafe {
        use std::os::fd::AsRawFd;
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
    let start = Instant::now();
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("clipboard read timed out".to_string());
        }
        match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if data.len().saturating_add(n) > MAX_ATTACHMENT_BYTES {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("clipboard image exceeds 10 MiB".to_string());
                }
                data.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("clipboard read failed: {e}"));
            }
        }
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() <= timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("clipboard read timed out".to_string());
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} wait failed: {e}"));
            }
        }
    };
    if !status.success() || data.is_empty() {
        return Err(format!("{program} returned no data"));
    }
    Ok(data)
}

pub fn probe_system_clipboard(cwd: Option<&Path>) -> Result<ClipboardPaste, String> {
    let mut wayland_empty = false;
    if let Some(wd) = discover_wayland_display()
        && let Ok(raw_types) = run_clipboard_cmd_with_env(
            "wl-paste",
            &["--list-types"],
            Some(wd.as_os_str()),
            CLIPBOARD_LIST_TIMEOUT,
        )
    {
        let type_str = String::from_utf8_lossy(&raw_types);
        let types: Vec<String> = type_str
            .lines()
            .map(|t| {
                t.split(';')
                    .next()
                    .unwrap_or(t)
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|t| !t.is_empty())
            .collect();
        if types.iter().any(|t| t == "text/uri-list")
            && let Ok(uri_bytes) = run_clipboard_cmd_with_env(
                "wl-paste",
                &["--type", "text/uri-list"],
                Some(wd.as_os_str()),
                CLIPBOARD_TIMEOUT,
            )
        {
            let uri_txt = String::from_utf8_lossy(&uri_bytes);
            match classify_bracketed_paste_in_cwd(&uri_txt, cwd) {
                PasteOutcome::MediaAttachments(atts) => return Ok(ClipboardPaste::Media(atts)),
                PasteOutcome::Rejected(msg) => return Err(msg),
                PasteOutcome::PlainText(_) => {}
            }
        }
        for &(mime, ext) in IMAGE_MIME_PRIORITY {
            if types.iter().any(|t| t == mime)
                && let Ok(bytes) = run_clipboard_cmd_with_env(
                    "wl-paste",
                    &["--type", mime],
                    Some(wd.as_os_str()),
                    CLIPBOARD_TIMEOUT,
                )
            {
                return Ok(ClipboardPaste::Media(vec![AttachmentPayload {
                    filename: format!("clipboard.{ext}"),
                    mime_type: mime.to_string(),
                    base64_data: STANDARD.encode(&bytes),
                }]));
            }
        }
        if types
            .iter()
            .any(|t| matches!(t.as_str(), "text/plain" | "utf8_string" | "string" | "text"))
            && let Ok(bytes) = run_clipboard_cmd_with_env(
                "wl-paste",
                &["--no-newline"],
                Some(wd.as_os_str()),
                CLIPBOARD_TIMEOUT,
            )
        {
            let txt = String::from_utf8_lossy(&bytes).into_owned();
            return match classify_bracketed_paste_in_cwd(&txt, cwd) {
                PasteOutcome::MediaAttachments(atts) => Ok(ClipboardPaste::Media(atts)),
                PasteOutcome::Rejected(msg) => Err(msg),
                PasteOutcome::PlainText(t) => Ok(ClipboardPaste::Text(t)),
            };
        }
        wayland_empty = true;
    }

    if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
        if let Ok(uri_bytes) = run_clipboard_cmd_with_env(
            "xclip",
            &["-selection", "clipboard", "-t", "text/uri-list", "-o"],
            None,
            CLIPBOARD_TIMEOUT,
        ) {
            let uri_txt = String::from_utf8_lossy(&uri_bytes);
            match classify_bracketed_paste_in_cwd(&uri_txt, cwd) {
                PasteOutcome::MediaAttachments(atts) => return Ok(ClipboardPaste::Media(atts)),
                PasteOutcome::Rejected(msg) => return Err(msg),
                PasteOutcome::PlainText(_) => {}
            }
        }
        for &(mime, ext) in IMAGE_MIME_PRIORITY {
            if let Ok(bytes) = run_clipboard_cmd_with_env(
                "xclip",
                &["-selection", "clipboard", "-t", mime, "-o"],
                None,
                CLIPBOARD_TIMEOUT,
            ) {
                return Ok(ClipboardPaste::Media(vec![AttachmentPayload {
                    filename: format!("clipboard.{ext}"),
                    mime_type: mime.to_string(),
                    base64_data: STANDARD.encode(&bytes),
                }]));
            }
        }
        if let Ok(bytes) = run_clipboard_cmd_with_env(
            "xclip",
            &["-selection", "clipboard", "-o"],
            None,
            CLIPBOARD_TIMEOUT,
        ) {
            let txt = String::from_utf8_lossy(&bytes).into_owned();
            return match classify_bracketed_paste_in_cwd(&txt, cwd) {
                PasteOutcome::MediaAttachments(atts) => Ok(ClipboardPaste::Media(atts)),
                PasteOutcome::Rejected(msg) => Err(msg),
                PasteOutcome::PlainText(t) => Ok(ClipboardPaste::Text(t)),
            };
        }
    }
    if wayland_empty {
        Err("System clipboard is empty.".to_string())
    } else {
        Err("No supported clipboard content (install wl-clipboard or xclip).".to_string())
    }
}

pub fn read_system_clipboard_media(cwd: Option<&Path>) -> Result<Vec<AttachmentPayload>, String> {
    match probe_system_clipboard(cwd)? {
        ClipboardPaste::Media(atts) => Ok(atts),
        ClipboardPaste::Text(_) => Err("No image found on system clipboard.".to_string()),
    }
}

pub struct OpenEnv<'a> {
    pub wayland_display: Option<OsString>,
    pub x11_display: Option<OsString>,
    pub editor: Option<String>,
    pub terminal: Option<String>,
    pub find_bin: &'a dyn Fn(&str) -> Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub wayland_display: Option<OsString>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenPlan {
    Spawn(SpawnSpec),
    HeadlessCopyFallback { copy_text: String, notice: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenLinkOutcome {
    Opened(String),
    HeadlessCopyFallback { copy_text: String, notice: String },
}

pub fn resolve_file_link_path(
    raw_path: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let s = raw_path.trim();
    if s.is_empty() || s.contains('\0') || s.chars().any(char::is_control) {
        return None;
    }
    let expanded = if s == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home?.join(rest)
    } else {
        PathBuf::from(s)
    };
    let joined = if expanded.is_relative() {
        match cwd {
            Some(dir) if !dir.as_os_str().is_empty() => dir.join(expanded),
            _ => expanded,
        }
    } else {
        expanded
    };
    Some(lexical_normalize(&joined))
}

fn format_line_suffix(line_start: Option<u32>, line_end: Option<u32>) -> String {
    match (line_start, line_end) {
        (Some(s), Some(e)) if e != s => format!(":{s}-{e}"),
        (Some(s), _) => format!(":{s}"),
        (None, _) => String::new(),
    }
}

pub fn format_link_display_text(
    target: &crate::markdown::LinkTarget,
    cwd: &str,
    home: Option<&Path>,
) -> String {
    match target {
        crate::markdown::LinkTarget::Url(u) => u.clone(),
        crate::markdown::LinkTarget::File {
            raw_path,
            line_start,
            line_end,
        } => {
            let cwd_path = (!cwd.is_empty()).then(|| lexical_normalize(Path::new(cwd)));
            let abs = resolve_file_link_path(raw_path, cwd_path.as_deref(), home)
                .unwrap_or_else(|| PathBuf::from(raw_path.replace(|c: char| c.is_control(), "")));
            let base = if let Some(ref c) = cwd_path
                && let Ok(rel) = abs.strip_prefix(c)
            {
                let rel_s = rel.to_string_lossy();
                if rel_s.is_empty() {
                    ".".to_string()
                } else {
                    rel_s.into_owned()
                }
            } else if let Some(h) = home
                && let Ok(rel) = abs.strip_prefix(lexical_normalize(h))
            {
                let rel_s = rel.to_string_lossy();
                if rel_s.is_empty() {
                    "~".to_string()
                } else {
                    format!("~/{rel_s}")
                }
            } else {
                abs.display().to_string()
            };
            format!("{base}{}", format_line_suffix(*line_start, *line_end))
        }
    }
}

pub fn format_link_copy_text(
    target: &crate::markdown::LinkTarget,
    cwd: &str,
    home: Option<&Path>,
) -> String {
    match target {
        crate::markdown::LinkTarget::Url(u) => u.clone(),
        crate::markdown::LinkTarget::File {
            raw_path,
            line_start,
            line_end,
        } => {
            let cwd_path = (!cwd.is_empty()).then(|| lexical_normalize(Path::new(cwd)));
            let abs = resolve_file_link_path(raw_path, cwd_path.as_deref(), home)
                .unwrap_or_else(|| PathBuf::from(raw_path.replace(|c: char| c.is_control(), "")));
            let base = if let Some(ref c) = cwd_path
                && let Ok(rel) = abs.strip_prefix(c)
            {
                let rel_s = rel.to_string_lossy();
                if rel_s.is_empty() {
                    ".".to_string()
                } else {
                    rel_s.into_owned()
                }
            } else {
                abs.display().to_string()
            };
            format!("{base}{}", format_line_suffix(*line_start, *line_end))
        }
    }
}

fn sniff_utf8_text_file(path: &Path) -> bool {
    #[cfg(unix)]
    let file = {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;

        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return false;
        }
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(not(unix))]
    let Ok(file) = File::open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut buf = Vec::with_capacity(512);
    if file.take(512).read_to_end(&mut buf).is_err() {
        return false;
    }
    if buf.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&buf) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

pub fn is_text_editor_file(path: &Path) -> bool {
    if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico" | "svg" | "tif"
                | "tiff" | "pdf" | "mp4" | "mkv" | "webm" | "mov" | "avi" | "mp3" | "wav"
                | "ogg" | "flac" | "opus" | "m4a" | "zip" | "tar" | "gz" | "xz" | "zst" | "7z"
                | "rar" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods"
                | "odp" | "rtf" | "epub" | "wasm" | "exe" | "dll" | "so" | "dylib" | "bin"
                | "db" | "sqlite" | "sqlite3"
        ) {
            return false;
        }
        if matches!(
            lower.as_str(),
            "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" | "json"
                | "jsonc" | "jsonl" | "toml" | "yaml" | "yml" | "md" | "markdown" | "mdx"
                | "txt" | "log" | "sh" | "bash" | "zsh" | "fish" | "py" | "pyi" | "go" | "c"
                | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "java" | "kt" | "kts" | "swift"
                | "rb" | "php" | "lua" | "vim" | "nix" | "sql" | "css" | "scss" | "sass"
                | "less" | "html" | "htm" | "xml" | "ini" | "conf" | "cfg" | "desktop"
                | "service" | "socket" | "timer" | "target" | "rules" | "gitignore"
                | "gitattributes" | "dockerignore" | "editorconfig" | "proto" | "graphql"
                | "gql" | "tf" | "tfvars" | "hcl" | "mk" | "cmake" | "csv" | "tsv" | "diff"
                | "patch" | "lock" | "zig" | "ex" | "exs" | "erl" | "hs" | "ml" | "mli" | "r"
                | "jl" | "scala" | "clj" | "cljs" | "dart" | "vue" | "svelte" | "astro"
                | "prisma"
        ) {
            return true;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "makefile" | "dockerfile" | "containerfile" | "rakefile" | "gemfile" | "procfile"
                | "justfile" | "brewfile" | "readme" | "license" | "changelog" | "authors"
                | "notice"
        ) {
            return true;
        }
    }
    sniff_utf8_text_file(path)
}

fn system_opener_program() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

fn has_gui_session(env: &OpenEnv<'_>) -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    env.wayland_display.as_ref().is_some_and(|v| !v.is_empty())
        || env.x11_display.as_ref().is_some_and(|v| !v.is_empty())
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

fn find_bin_on_path(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() {
        return None;
    }
    let p = Path::new(bin);
    if bin.contains('/') {
        return is_executable_file(p).then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn build_terminal_spawn_args(
    term_bin: &str,
    work_dir: Option<&Path>,
    editor_argv: &[String],
) -> Vec<String> {
    let base = Path::new(term_bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(term_bin)
        .to_ascii_lowercase();
    let mut args = Vec::new();
    match base.as_str() {
        "ghostty" | "foot" => {
            if let Some(dir) = work_dir {
                args.push(format!("--working-directory={}", dir.display()));
            }
            args.push("-e".to_string());
        }
        "kitty" => {
            if let Some(dir) = work_dir {
                args.push(format!("--directory={}", dir.display()));
            }
        }
        "alacritty" => {
            if let Some(dir) = work_dir {
                args.push("--working-directory".to_string());
                args.push(dir.display().to_string());
            }
            args.push("-e".to_string());
        }
        "wezterm" => {
            args.push("start".to_string());
            if let Some(dir) = work_dir {
                args.push("--cwd".to_string());
                args.push(dir.display().to_string());
            }
            args.push("--".to_string());
        }
        _ => {
            args.push("-e".to_string());
        }
    }
    args.extend(editor_argv.iter().cloned());
    args
}

pub fn plan_open_link(
    target: &crate::markdown::LinkTarget,
    cwd: Option<&Path>,
    home: Option<&Path>,
    env: &OpenEnv<'_>,
) -> Result<OpenPlan, String> {
    match target {
        crate::markdown::LinkTarget::Url(url) => {
            let min_len = if url.starts_with("https://") {
                "https://".len()
            } else if url.starts_with("http://") {
                "http://".len()
            } else {
                return Err("Unsupported or unsafe link scheme.".to_string());
            };
            if url.len() <= min_len
                || url.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err("Unsupported or unsafe link scheme.".to_string());
            }
            if !has_gui_session(env) {
                return Ok(OpenPlan::HeadlessCopyFallback {
                    copy_text: url.clone(),
                    notice: format!("Headless session — copied URL: {url}"),
                });
            }
            Ok(OpenPlan::Spawn(SpawnSpec {
                program: system_opener_program().to_string(),
                args: vec![url.clone()],
                cwd: None,
                wayland_display: env.wayland_display.clone(),
                label: url.clone(),
            }))
        }
        crate::markdown::LinkTarget::File {
            raw_path,
            line_start,
            ..
        } => {
            let abs_path = resolve_file_link_path(raw_path, cwd, home)
                .ok_or_else(|| "Invalid file path.".to_string())?;
            let cwd_str = cwd
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let display = format_link_display_text(target, &cwd_str, home);
            let copy_text = format_link_copy_text(target, &cwd_str, home);

            // Run lexical secret-path guard before any canonicalize/metadata syscall.
            if is_protected_attachment_path(&abs_path, home) {
                return Err("Blocked protected path.".to_string());
            }
            if has_protected_canonical_parent(&abs_path, home) {
                return Err("Blocked protected path.".to_string());
            }
            if let Ok(canon) = fs::canonicalize(&abs_path)
                && is_protected_attachment_path(&canon, home)
            {
                return Err("Blocked protected path.".to_string());
            }
            let meta = fs::metadata(&abs_path).map_err(|_| format!("File not found: {display}"))?;
            if !meta.is_file() && !meta.is_dir() {
                return Err("Unsupported file type.".to_string());
            }

            if !has_gui_session(env) {
                return Ok(OpenPlan::HeadlessCopyFallback {
                    copy_text,
                    notice: format!("Headless session — copied path: {display}"),
                });
            }

            let raw_abs_str = abs_path.display().to_string();
            let abs_str = if abs_path.is_relative() && raw_abs_str.starts_with(['-', '+']) {
                format!("./{raw_abs_str}")
            } else {
                raw_abs_str
            };
            if meta.is_dir() || !is_text_editor_file(&abs_path) {
                return Ok(OpenPlan::Spawn(SpawnSpec {
                    program: system_opener_program().to_string(),
                    args: vec![abs_str],
                    cwd: None,
                    wayland_display: env.wayland_display.clone(),
                    label: display,
                }));
            }

            let raw_editor = env
                .editor
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("nvim");
            let mut ed_parts = raw_editor.split_whitespace();
            let ed_bin = ed_parts.next().unwrap_or("nvim");
            let ed_extra: Vec<String> = ed_parts.map(str::to_string).collect();
            let ed_base = Path::new(ed_bin)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(ed_bin)
                .to_ascii_lowercase();
            let work_dir = cwd
                .filter(|p| p.is_dir())
                .or_else(|| abs_path.parent().filter(|p| p.is_dir()))
                .map(Path::to_path_buf);

            if ed_base == "zed" {
                let mut args = ed_extra;
                args.push("--".to_string());
                args.push(match line_start {
                    Some(l) => format!("{abs_str}:{l}"),
                    None => abs_str,
                });
                return Ok(OpenPlan::Spawn(SpawnSpec {
                    program: ed_bin.to_string(),
                    args,
                    cwd: work_dir,
                    wayland_display: env.wayland_display.clone(),
                    label: display,
                }));
            }
            if ed_base == "code" || ed_base == "codium" {
                let mut args = ed_extra;
                args.push("-g".to_string());
                args.push("--".to_string());
                args.push(match line_start {
                    Some(l) => format!("{abs_str}:{l}"),
                    None => abs_str,
                });
                return Ok(OpenPlan::Spawn(SpawnSpec {
                    program: ed_bin.to_string(),
                    args,
                    cwd: work_dir,
                    wayland_display: env.wayland_display.clone(),
                    label: display,
                }));
            }

            let mut editor_argv = Vec::with_capacity(ed_extra.len() + 4);
            editor_argv.push(ed_bin.to_string());
            editor_argv.extend(ed_extra);
            match ed_base.as_str() {
                "hx" | "helix" => {
                    editor_argv.push("--".to_string());
                    editor_argv.push(match line_start {
                        Some(l) => format!("{abs_str}:{l}"),
                        None => abs_str.clone(),
                    });
                }
                "nvim" | "vim" | "vi" | "nano" | "less" => {
                    if let Some(l) = line_start {
                        editor_argv.push(format!("+{l}"));
                    }
                    editor_argv.push("--".to_string());
                    editor_argv.push(abs_str.clone());
                }
                _ => {
                    editor_argv.push("--".to_string());
                    editor_argv.push(abs_str.clone());
                }
            }

            let term_candidates = [
                env.terminal
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                Some("ghostty"),
                Some("kitty"),
                Some("foot"),
                Some("alacritty"),
                Some("wezterm"),
                Some("xdg-terminal-exec"),
            ];
            let chosen_term = term_candidates
                .into_iter()
                .flatten()
                .find(|cand| (env.find_bin)(cand).is_some());
            if let Some(term_bin) = chosen_term {
                let args = build_terminal_spawn_args(term_bin, work_dir.as_deref(), &editor_argv);
                return Ok(OpenPlan::Spawn(SpawnSpec {
                    program: term_bin.to_string(),
                    args,
                    cwd: work_dir,
                    wayland_display: env.wayland_display.clone(),
                    label: display,
                }));
            }

            Ok(OpenPlan::Spawn(SpawnSpec {
                program: system_opener_program().to_string(),
                args: vec![abs_str],
                cwd: None,
                wayland_display: env.wayland_display.clone(),
                label: display,
            }))
        }
    }
}

pub fn open_link_detached(
    target: &crate::markdown::LinkTarget,
    cwd: Option<&Path>,
) -> Result<OpenLinkOutcome, String> {
    let home = env_home_dir();
    let env = OpenEnv {
        wayland_display: discover_wayland_display(),
        x11_display: std::env::var_os("DISPLAY").filter(|v| !v.is_empty()),
        editor: std::env::var("EDITOR").ok(),
        terminal: std::env::var("TERMINAL").ok(),
        find_bin: &find_bin_on_path,
    };
    match plan_open_link(target, cwd, home.as_deref(), &env)? {
        OpenPlan::HeadlessCopyFallback { copy_text, notice } => {
            Ok(OpenLinkOutcome::HeadlessCopyFallback { copy_text, notice })
        }
        OpenPlan::Spawn(spec) => {
            let mut cmd = Command::new(&spec.program);
            cmd.args(&spec.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(ref dir) = spec.cwd
                && dir.is_dir()
            {
                cmd.current_dir(dir);
            }
            if let Some(ref wd) = spec.wayland_display {
                cmd.env("WAYLAND_DISPLAY", wd);
            } else {
                cmd.env_remove("WAYLAND_DISPLAY");
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to launch {}: {e}", spec.program))?;
            let _ = std::thread::Builder::new()
                .name("agy-open-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
            Ok(OpenLinkOutcome::Opened(format!("Opened {}", spec.label)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_tmp(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let p = std::env::temp_dir().join(format!("agy_tio_{name}_{nanos}"));
        fs::create_dir_all(&p).expect("mkdir");
        p
    }

    #[test]
    fn bare_alt_detector_cases() {
        let mut det = BareAltDetector::new();
        let alt_press = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        );
        let alt_rel = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert!(!det.on_key_event(&alt_press, 100));
        assert!(det.on_key_event(&alt_rel, 220));

        assert!(!det.on_key_event(&alt_press, 300));
        let s_press =
            KeyEvent::new_with_kind(KeyCode::Char('s'), KeyModifiers::ALT, KeyEventKind::Press);
        assert!(!det.on_key_event(&s_press, 330));
        assert!(!det.on_key_event(&alt_rel, 350));

        assert!(!det.on_key_event(&alt_press, 500));
        assert!(!det.on_key_event(&alt_rel, 800));
    }

    #[test]
    fn pane_drag_selection_clamps_and_isolates() {
        let bounds = Rect {
            x: 26,
            y: 0,
            width: 50,
            height: 10,
        };
        let mut sel = PaneDragSelection::begin(PaneId::CenterChat, bounds, 30, 1).expect("begin");
        assert_eq!(sel.update_drag(5, 0), -1);
        assert_eq!(sel.head_col, 26);
        assert_eq!(sel.head_row, 0);
        assert_eq!(sel.update_drag(110, 2), 0);
        assert_eq!(sel.head_col, 75);
        assert_eq!(sel.head_row, 2);

        let lines = vec![
            "CENTER_0".to_string(),
            "CENTER_1_HELLO".to_string(),
            "CENTER_2_WORLD".to_string(),
        ];
        let text = sel.extract_text(&lines);
        assert!(text.contains("R_1_HELLO"));
        assert!(text.contains("CENTER_2_WORLD"));
        assert!(!text.contains("LEFT"));
        assert!(!text.contains("RIGHT"));
        assert!(encode_osc52("hi").starts_with("\x1b]52;c;"));
        assert!(encode_osc52("hi").ends_with('\x07'));
    }

    #[test]
    fn classify_bracketed_paste_enforces_allowlist_and_nofollow() {
        let dir = unique_tmp("paste");
        let png = dir.join("shot.png");
        let txt = dir.join("notes.txt");
        let link = dir.join("link.png");
        fs::write(&png, b"\x89PNG\r\n\x1a\n").expect("write png");
        fs::write(&txt, b"plain").expect("write txt");

        match classify_bracketed_paste(png.to_str().expect("utf8")) {
            PasteOutcome::MediaAttachments(atts) => {
                assert_eq!(atts.len(), 1);
                assert_eq!(atts[0].mime_type, "image/png");
                assert_eq!(atts[0].filename, "shot.png");
            }
            other => panic!("expected MediaAttachments, got {other:?}"),
        }

        // Backslash-escaped spaces, percent-encoded file:// URI with CRLF, and ~/ expansion.
        let spaced = dir.join("Screenshot from 2026-12-26 02-37-44.png");
        fs::write(&spaced, b"\x89PNG\r\n\x1a\n").expect("write spaced png");
        let escaped = spaced.to_string_lossy().replace(' ', "\\ ");
        match classify_bracketed_paste_in_cwd(&escaped, None) {
            PasteOutcome::MediaAttachments(atts) => {
                assert_eq!(atts.len(), 1);
                assert_eq!(atts[0].filename, "Screenshot from 2026-12-26 02-37-44.png");
            }
            other => panic!("expected escaped MediaAttachments, got {other:?}"),
        }
        let uri = format!(
            "file://{}\r\n",
            spaced.to_string_lossy().replace(' ', "%20")
        );
        match classify_bracketed_paste_in_cwd(&uri, None) {
            PasteOutcome::MediaAttachments(atts) => {
                assert_eq!(atts.len(), 1);
                assert_eq!(atts[0].filename, "Screenshot from 2026-12-26 02-37-44.png");
            }
            other => panic!("expected file:// MediaAttachments, got {other:?}"),
        }
        // Lexical secret-path rejection runs before open()/fstat().
        let fake_home = Path::new("/nonexistent-home-check");
        assert!(is_protected_attachment_path(
            &fake_home.join(".ssh/id_rsa.png"),
            Some(fake_home)
        ));
        assert!(is_protected_attachment_path(Path::new("/tmp/.env.png"), None));
        assert!(is_protected_attachment_path(
            Path::new("/tmp/my_credentials.png"),
            None
        ));
        assert!(!is_protected_attachment_path(
            Path::new("/tmp/.env.example"),
            None
        ));
        assert!(is_protected_attachment_path(
            Path::new("/other/.config/gcloud/token.png"),
            None
        ));
        let symlink_parent = dir.join("sym-parent");
        let ssh_like = dir.join(".ssh");
        fs::create_dir_all(&ssh_like).expect("mkdir .ssh");
        let hidden_png = ssh_like.join("key.png");
        fs::write(&hidden_png, b"\x89PNG\r\n\x1a\n").expect("write hidden png");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&ssh_like, &symlink_parent).expect("symlink parent");
            assert!(matches!(
                classify_bracketed_paste_in_cwd(
                    symlink_parent.join("key.png").to_str().expect("utf8"),
                    None
                ),
                PasteOutcome::Rejected(_)
            ));
            assert!(load_attachment_from_path(&symlink_parent.join("key.png")).is_err());
        }
        assert!(matches!(
            classify_bracketed_paste_in_cwd("~/.ssh/id_rsa.png", None),
            PasteOutcome::Rejected(_)
        ));
        assert!(matches!(
            classify_bracketed_paste_in_cwd("/tmp/.env.png", None),
            PasteOutcome::Rejected(_)
        ));
        assert!(matches!(
            classify_bracketed_paste_in_cwd("my_credentials.png", None),
            PasteOutcome::Rejected(_)
        ));
        assert!(load_attachment_from_path(Path::new("/tmp/.env.png")).is_err());

        // Relative path resolution against active cwd.
        match classify_bracketed_paste_in_cwd("shot.png", Some(&dir)) {
            PasteOutcome::MediaAttachments(atts) => {
                assert_eq!(atts.len(), 1);
                assert_eq!(atts[0].filename, "shot.png");
            }
            other => panic!("expected cwd-relative MediaAttachments, got {other:?}"),
        }

        // Plain prose or code paths with secret-looking names stay plain text.
        assert!(matches!(
            classify_bracketed_paste_in_cwd("rotate credentials soon", Some(&dir)),
            PasteOutcome::PlainText(_)
        ));
        assert!(matches!(
            classify_bracketed_paste_in_cwd("src/auth/credentials.rs", Some(&dir)),
            PasteOutcome::PlainText(_)
        ));
        assert!(matches!(
            classify_bracketed_paste_in_cwd("config/.env", Some(&dir)),
            PasteOutcome::PlainText(_)
        ));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&png, &link).expect("symlink");
            assert!(matches!(
                classify_bracketed_paste(link.to_str().expect("utf8")),
                PasteOutcome::PlainText(_)
            ));

            let hard = dir.join("hard.png");
            fs::hard_link(&png, &hard).expect("hardlink");
            assert!(matches!(
                classify_bracketed_paste(hard.to_str().expect("utf8")),
                PasteOutcome::PlainText(_)
            ));
            let _ = fs::remove_file(&hard);
        }

        assert!(matches!(
            classify_bracketed_paste("/etc/passwd"),
            PasteOutcome::PlainText(_)
        ));
        assert!(matches!(
            classify_bracketed_paste(txt.to_str().expect("utf8")),
            PasteOutcome::PlainText(_)
        ));
        assert!(matches!(
            classify_bracketed_paste("line1\nline2"),
            PasteOutcome::PlainText(_)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pane_drag_selection_slices_cjk_by_display_width() {
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 20,
            height: 2,
        };
        let lines = vec!["你好世界abc".to_string()];

        let mut sel_ascii = PaneDragSelection::begin(PaneId::CenterChat, bounds, 8, 0).unwrap();
        sel_ascii.update_drag(10, 0);
        assert_eq!(sel_ascii.extract_text(&lines), "abc");

        let mut sel_cjk = PaneDragSelection::begin(PaneId::CenterChat, bounds, 0, 0).unwrap();
        sel_cjk.update_drag(3, 0);
        assert_eq!(sel_cjk.extract_text(&lines), "你好");

        let combining = vec!["e\u{0301}x\u{0308}".to_string()];
        let sel_first = PaneDragSelection::begin(PaneId::CenterChat, bounds, 0, 0).unwrap();
        assert_eq!(sel_first.extract_text(&combining), "e\u{0301}");
        let sel_second = PaneDragSelection::begin(PaneId::CenterChat, bounds, 1, 0).unwrap();
        assert_eq!(sel_second.extract_text(&combining), "x\u{0308}");
    }

    #[test]
    fn restore_terminal_from_atomics_is_idempotent_without_tty() {
        ACTIVE_TTY_GUARD.store(false, Ordering::SeqCst);
        ACTIVE_KITTY_GUARD.store(true, Ordering::SeqCst);
        assert!(!restore_terminal_from_atomics());
        assert!(!ACTIVE_TTY_GUARD.load(Ordering::SeqCst));
        assert!(!ACTIVE_KITTY_GUARD.load(Ordering::SeqCst));
        assert!(!restore_terminal_from_atomics());
    }

    #[test]
    fn parses_osc_color_specs_and_stream_variants() {
        assert_eq!(
            parse_osc_color_spec("rgb:0c0c/0e0e/1212"),
            Some(RgbColor::new(0x0c, 0x0e, 0x12))
        );
        assert_eq!(
            parse_osc_color_spec("rgb:9800/bc00/fc00"),
            Some(RgbColor::new(0x98, 0xbc, 0xfc))
        );
        assert_eq!(
            parse_osc_color_spec("rgb:0c/0e/12"),
            Some(RgbColor::new(0x0c, 0x0e, 0x12))
        );
        assert_eq!(
            parse_osc_color_spec("rgba:1e1e/1e1e/2e2e/ffff"),
            Some(RgbColor::new(0x1e, 0x1e, 0x2e))
        );
        assert_eq!(
            parse_osc_color_spec("#98bcfc"),
            Some(RgbColor::new(0x98, 0xbc, 0xfc))
        );
        assert_eq!(
            parse_osc_color_spec("#9800bc00fc00"),
            Some(RgbColor::new(0x98, 0xbc, 0xfc))
        );

        let full = b"\x1b]10;rgb:f8f8/f7f7/fdfd\x07\x1b]11;rgb:0c0c/0e0e/1212\x1b\\\x1b]4;4;rgb:7d7d/a6a6/efef\x07\x1b]4;6;#98bcfc\x1b\\\x1b[?62;22c";
        for split in 1..full.len() {
            let (_, da1) = parse_osc_palette_stream(&full[..split]);
            assert!(!da1, "saw da1 early at split {split}");
        }
        let (pal, saw_da1) = parse_osc_palette_stream(full);
        assert!(saw_da1);
        let pal = pal.expect("full palette");
        assert_eq!(pal.foreground, RgbColor::new(0xf8, 0xf7, 0xfd));
        assert_eq!(pal.background, RgbColor::new(0x0c, 0x0e, 0x12));
        assert_eq!(pal.ansi[4], Some(RgbColor::new(0x7d, 0xa6, 0xef)));
        assert_eq!(pal.ansi[6], Some(RgbColor::new(0x98, 0xbc, 0xfc)));
        assert_eq!(pal.ansi[1], None);

        let (fg_bg_only, da1_fg_bg) =
            parse_osc_palette_stream(b"\x1b]10;#eeeeee\x07\x1b]11;#111111\x07\x1b[?62;c");
        assert!(da1_fg_bg);
        let fg_bg_only = fg_bg_only.expect("fg+bg only");
        assert_eq!(fg_bg_only.foreground, RgbColor::new(0xee, 0xee, 0xee));
        assert_eq!(fg_bg_only.background, RgbColor::new(0x11, 0x11, 0x11));
        assert!(fg_bg_only.ansi.iter().all(Option::is_none));

        let (da1_only_pal, da1_only) = parse_osc_palette_stream(b"\x1b[?62;c");
        assert!(da1_only);
        assert_eq!(da1_only_pal, None);

        let (stray_pal, stray_da1) =
            parse_osc_palette_stream(b"\x1b]\x1b]10;#f8f7fd\x07\x1b]11;#0c0e12\x07\x1b[?62;c");
        assert!(stray_da1);
        let stray_pal = stray_pal.expect("palette after stray ESC ]");
        assert_eq!(stray_pal.foreground, RgbColor::new(0xf8, 0xf7, 0xfd));
        assert_eq!(stray_pal.background, RgbColor::new(0x0c, 0x0e, 0x12));
    }

    #[cfg(unix)]
    #[test]
    fn probe_terminal_osc_palette_fds_handles_reply_da1_and_timeout() {
        let make_pipe = || -> (std::os::fd::RawFd, std::os::fd::RawFd) {
            let mut fds = [0; 2];
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            (fds[0], fds[1])
        };

        let (r, w) = make_pipe();
        let reply = b"\x1b]10;rgb:f8f8/f7f7/fdfd\x07\x1b]11;rgb:0c0c/0e0e/1212\x07\x1b]4;6;rgb:9898/bcbc/fcfc\x07\x1b[?62;c";
        assert_eq!(
            unsafe { libc::write(w, reply.as_ptr().cast(), reply.len()) },
            reply.len() as isize
        );
        let mut out = Vec::new();
        let pal = probe_terminal_osc_palette_fds(r, &mut out, Duration::from_millis(60))
            .expect("osc palette");
        assert_eq!(out, OSC_PALETTE_QUERY);
        assert_eq!(pal.background, RgbColor::new(0x0c, 0x0e, 0x12));
        assert_eq!(pal.ansi[6], Some(RgbColor::new(0x98, 0xbc, 0xfc)));
        unsafe {
            libc::close(r);
            libc::close(w);
        }

        let (r, w) = make_pipe();
        let da1 = b"\x1b[?62;c";
        assert_eq!(
            unsafe { libc::write(w, da1.as_ptr().cast(), da1.len()) },
            da1.len() as isize
        );
        let t0 = Instant::now();
        let mut out = Vec::new();
        let pal = probe_terminal_osc_palette_fds(r, &mut out, Duration::from_millis(60));
        assert_eq!(pal, None);
        assert!(t0.elapsed() < Duration::from_millis(15));
        unsafe {
            libc::close(r);
            libc::close(w);
        }

        let (r, w) = make_pipe();
        let t0 = Instant::now();
        let mut out = Vec::new();
        let pal = probe_terminal_osc_palette_fds(r, &mut out, Duration::from_millis(60));
        assert_eq!(pal, None);
        assert!(t0.elapsed() < Duration::from_millis(250));
        unsafe {
            libc::close(r);
            libc::close(w);
        }
    }

    #[test]
    fn open_link_planner_routes_editor_xdg_security_and_headless() {
        let dir = unique_tmp("open_link");
        let fake_home = dir.join("home");
        let repo = fake_home.join("repo");
        fs::create_dir_all(&repo).expect("mkdir repo");
        let rs_file = repo.join("app.rs");
        fs::write(&rs_file, "fn main() {}\n").expect("write rs");
        let png_file = repo.join("shot.png");
        fs::write(&png_file, b"\x89PNG\r\n\x1a\n").expect("write png");
        let extless_txt = repo.join("notes");
        fs::write(&extless_txt, "hello utf-8\n").expect("write notes");
        let extless_bin = repo.join("blob");
        fs::write(&extless_bin, b"\x7fELF\x00\x01").expect("write blob");
        let ssh_dir = fake_home.join(".ssh");
        fs::create_dir_all(&ssh_dir).expect("mkdir ssh");
        let secret = ssh_dir.join("id_ed25519");
        fs::write(&secret, "SECRET").expect("write secret");
        let sym_secret = repo.join("innocent.rs");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &sym_secret).expect("symlink secret");

        let target_rs = crate::markdown::LinkTarget::File {
            raw_path: rs_file.display().to_string(),
            line_start: Some(42),
            line_end: Some(50),
        };
        assert_eq!(
            format_link_display_text(&target_rs, repo.to_str().unwrap(), Some(&fake_home)),
            "app.rs:42-50"
        );
        assert_eq!(
            format_link_copy_text(&target_rs, repo.to_str().unwrap(), Some(&fake_home)),
            "app.rs:42-50"
        );
        let outside_rs = crate::markdown::LinkTarget::File {
            raw_path: fake_home.join("other.rs").display().to_string(),
            line_start: None,
            line_end: None,
        };
        assert_eq!(
            format_link_display_text(&outside_rs, repo.to_str().unwrap(), Some(&fake_home)),
            "~/other.rs"
        );
        assert_eq!(
            format_link_copy_text(&outside_rs, repo.to_str().unwrap(), Some(&fake_home)),
            fake_home.join("other.rs").display().to_string()
        );

        let has_ghostty = |bin: &str| {
            (bin == "ghostty" || bin == "nvim").then(|| PathBuf::from(format!("/usr/bin/{bin}")))
        };
        let env_gui = OpenEnv {
            wayland_display: Some(OsString::from("wayland-1")),
            x11_display: None,
            editor: None,
            terminal: None,
            find_bin: &has_ghostty,
        };
        match plan_open_link(&target_rs, Some(&repo), Some(&fake_home), &env_gui).expect("plan rs") {
            OpenPlan::Spawn(spec) => {
                assert_eq!(spec.program, "ghostty");
                assert_eq!(
                    spec.args,
                    vec![
                        format!("--working-directory={}", repo.display()),
                        "-e".to_string(),
                        "nvim".to_string(),
                        "+42".to_string(),
                        "--".to_string(),
                        rs_file.display().to_string(),
                    ]
                );
            }
            other => panic!("expected ghostty nvim spawn, got {other:?}"),
        }

        let env_zed = OpenEnv {
            wayland_display: Some(OsString::from("wayland-1")),
            x11_display: None,
            editor: Some("zed".to_string()),
            terminal: None,
            find_bin: &has_ghostty,
        };
        match plan_open_link(&target_rs, Some(&repo), Some(&fake_home), &env_zed).expect("plan zed") {
            OpenPlan::Spawn(spec) => {
                assert_eq!(spec.program, "zed");
                assert_eq!(spec.args, vec!["--".to_string(), format!("{}:42", rs_file.display())]);
            }
            other => panic!("expected zed spawn, got {other:?}"),
        }

        let env_hx = OpenEnv {
            wayland_display: Some(OsString::from("wayland-1")),
            x11_display: None,
            editor: Some("hx".to_string()),
            terminal: None,
            find_bin: &has_ghostty,
        };
        match plan_open_link(&target_rs, Some(&repo), Some(&fake_home), &env_hx).expect("plan hx") {
            OpenPlan::Spawn(spec) => {
                assert_eq!(spec.program, "ghostty");
                assert_eq!(
                    spec.args,
                    vec![
                        format!("--working-directory={}", repo.display()),
                        "-e".to_string(),
                        "hx".to_string(),
                        "--".to_string(),
                        format!("{}:42", rs_file.display()),
                    ]
                );
            }
            other => panic!("expected hx spawn, got {other:?}"),
        }

        let target_png = crate::markdown::LinkTarget::File {
            raw_path: "shot.png".to_string(),
            line_start: None,
            line_end: None,
        };
        match plan_open_link(&target_png, Some(&repo), Some(&fake_home), &env_gui).expect("plan png") {
            OpenPlan::Spawn(spec) => {
                assert_eq!(spec.program, system_opener_program());
                assert_eq!(spec.args, vec![png_file.display().to_string()]);
            }
            other => panic!("expected xdg-open for png, got {other:?}"),
        }

        assert!(is_text_editor_file(&extless_txt));
        assert!(!is_text_editor_file(&extless_bin));
        assert!(!is_text_editor_file(&repo));

        let target_url = crate::markdown::LinkTarget::Url("https://example.com".to_string());
        match plan_open_link(&target_url, Some(&repo), Some(&fake_home), &env_gui).expect("plan url") {
            OpenPlan::Spawn(spec) => {
                assert_eq!(spec.program, system_opener_program());
                assert_eq!(spec.args, vec!["https://example.com".to_string()]);
            }
            other => panic!("expected xdg-open for url, got {other:?}"),
        }

        assert!(plan_open_link(
            &crate::markdown::LinkTarget::Url("javascript:alert(1)".to_string()),
            Some(&repo),
            Some(&fake_home),
            &env_gui
        )
        .is_err());

        // Missing file error.
        assert!(plan_open_link(
            &crate::markdown::LinkTarget::File {
                raw_path: "missing.rs".to_string(),
                line_start: None,
                line_end: None,
            },
            Some(&repo),
            Some(&fake_home),
            &env_gui
        )
        .is_err());

        // Protected lexical path & symlink-to-secret blocked before spawn.
        assert!(plan_open_link(
            &crate::markdown::LinkTarget::File {
                raw_path: "~/.ssh/id_ed25519".to_string(),
                line_start: None,
                line_end: None,
            },
            Some(&repo),
            Some(&fake_home),
            &env_gui
        )
        .is_err());
        #[cfg(unix)]
        assert!(plan_open_link(
            &crate::markdown::LinkTarget::File {
                raw_path: sym_secret.display().to_string(),
                line_start: None,
                line_end: None,
            },
            Some(&repo),
            Some(&fake_home),
            &env_gui
        )
        .is_err());

        // .env/ intermediate directory segments (direct and symlinked) blocked.
        let env_dir = repo.join(".env");
        fs::create_dir_all(&env_dir).expect("mkdir .env");
        let env_cfg = env_dir.join("config.toml");
        fs::write(&env_cfg, "TOKEN=1\n").expect("write env cfg");
        assert!(is_protected_attachment_path(&env_cfg, Some(&fake_home)));
        assert!(plan_open_link(
            &crate::markdown::LinkTarget::File {
                raw_path: env_cfg.display().to_string(),
                line_start: None,
                line_end: None,
            },
            Some(&repo),
            Some(&fake_home),
            &env_gui
        )
        .is_err());
        #[cfg(unix)]
        {
            let sym_env_dir = repo.join("cfg_link");
            std::os::unix::fs::symlink(&env_dir, &sym_env_dir).expect("symlink .env dir");
            assert!(plan_open_link(
                &crate::markdown::LinkTarget::File {
                    raw_path: sym_env_dir.join("config.toml").display().to_string(),
                    line_start: None,
                    line_end: None,
                },
                Some(&repo),
                Some(&fake_home),
                &env_gui
            )
            .is_err());

            // FIFOs must be rejected before spawning editor or xdg-open.
            let fifo_rs = repo.join("pipe.rs");
            let c_fifo = std::ffi::CString::new(fifo_rs.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
            assert!(plan_open_link(
                &crate::markdown::LinkTarget::File {
                    raw_path: fifo_rs.display().to_string(),
                    line_start: None,
                    line_end: None,
                },
                Some(&repo),
                Some(&fake_home),
                &env_gui
            )
            .is_err());
        }

        // Headless fallback copies path instead of failing GUI spawn.
        let env_headless = OpenEnv {
            wayland_display: None,
            x11_display: None,
            editor: None,
            terminal: None,
            find_bin: &has_ghostty,
        };
        match plan_open_link(&target_rs, Some(&repo), Some(&fake_home), &env_headless)
            .expect("headless plan")
        {
            OpenPlan::HeadlessCopyFallback { copy_text, notice } => {
                assert_eq!(copy_text, "app.rs:42-50");
                assert!(notice.contains("Headless session"));
            }
            other => panic!("expected HeadlessCopyFallback, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn open_link_detached_spawns_ghostty_and_xdg_open_shims_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        if let Ok(log_dir_str) = std::env::var("AGY_TEST_OPEN_SHIM_DIR") {
            let log_dir = PathBuf::from(log_dir_str);
            let repo = log_dir.join("repo");
            let rs_file = repo.join("sample.rs");
            let png_file = repo.join("sample.png");
            let rs_out = open_link_detached(
                &crate::markdown::LinkTarget::File {
                    raw_path: rs_file.display().to_string(),
                    line_start: Some(42),
                    line_end: None,
                },
                Some(&repo),
            )
            .expect("open rs via shim");
            assert!(matches!(rs_out, OpenLinkOutcome::Opened(ref m) if m.contains("sample.rs:42")));

            let png_out = open_link_detached(
                &crate::markdown::LinkTarget::File {
                    raw_path: png_file.display().to_string(),
                    line_start: None,
                    line_end: None,
                },
                Some(&repo),
            )
            .expect("open png via shim");
            assert!(matches!(png_out, OpenLinkOutcome::Opened(ref m) if m.contains("sample.png")));

            let g_log = log_dir.join("ghostty.log");
            let x_log = log_dir.join("xdg.log");
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && (!g_log.exists() || !x_log.exists()) {
                std::thread::sleep(Duration::from_millis(20));
            }
            // Wait briefly for detached reaper threads to finish.
            std::thread::sleep(Duration::from_millis(120));
            let g_txt = fs::read_to_string(&g_log).expect("ghostty log");
            let x_txt = fs::read_to_string(&x_log).expect("xdg log");
            let expected_g = format!(
                "--working-directory={}\n-e\nnvim\n+42\n--\n{}\n",
                repo.display(),
                rs_file.display()
            );
            assert_eq!(g_txt, expected_g);
            assert_eq!(x_txt, format!("{}\n", png_file.display()));

            // Verify relative leading '-' path gets './' prefix and '--' separator in isolated child cwd.
            let dash_dir = log_dir.join("dash");
            fs::create_dir_all(&dash_dir).expect("mkdir dash");
            fs::write(dash_dir.join("-weird.rs"), "fn x() {}\n").expect("write dash");
            std::env::set_current_dir(&dash_dir).expect("chdir dash");
            let has_g = |bin: &str| {
                (bin == "ghostty" || bin == "nvim").then(|| PathBuf::from(format!("/usr/bin/{bin}")))
            };
            let env_dash = OpenEnv {
                wayland_display: None,
                x11_display: Some(OsString::from(":99")),
                editor: None,
                terminal: None,
                find_bin: &has_g,
            };
            match plan_open_link(
                &crate::markdown::LinkTarget::File {
                    raw_path: "-weird.rs".to_string(),
                    line_start: None,
                    line_end: None,
                },
                None,
                None,
                &env_dash,
            )
            .expect("dash plan")
            {
                OpenPlan::Spawn(spec) => {
                    assert_eq!(spec.program, "ghostty");
                    assert!(
                        spec.args.ends_with(&[
                            "nvim".to_string(),
                            "--".to_string(),
                            "./-weird.rs".to_string(),
                        ]),
                        "args={:?}",
                        spec.args
                    );
                }
                other => panic!("expected Spawn for -weird.rs, got {other:?}"),
            }
            return;
        }

        let dir = unique_tmp("open_shim");
        let bin = dir.join("bin");
        let repo = dir.join("repo");
        let fake_home = dir.join("home");
        fs::create_dir_all(&bin).expect("mkdir bin");
        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&fake_home).expect("mkdir home");
        fs::write(repo.join("sample.rs"), "fn main() {}\n").expect("write rs");
        fs::write(repo.join("sample.png"), b"\x89PNG\r\n\x1a\n").expect("write png");

        let ghostty_shim = bin.join("ghostty");
        let xdg_shim = bin.join("xdg-open");
        let nvim_shim = bin.join("nvim");
        fs::write(
            &ghostty_shim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                dir.join("ghostty.log").display()
            ),
        )
        .expect("write ghostty shim");
        fs::write(
            &xdg_shim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                dir.join("xdg.log").display()
            ),
        )
        .expect("write xdg shim");
        fs::write(&nvim_shim, "#!/bin/sh\nexit 0\n").expect("write nvim shim");
        for p in [&ghostty_shim, &xdg_shim, &nvim_shim] {
            let mut perms = fs::metadata(p).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(p, perms).expect("chmod");
        }

        let exe = std::env::current_exe().expect("current_exe");
        let status = Command::new(exe)
            .args([
                "--exact",
                "terminal_io::tests::open_link_detached_spawns_ghostty_and_xdg_open_shims_cleanly",
            ])
            .env("AGY_TEST_OPEN_SHIM_DIR", &dir)
            .env("PATH", &bin)
            .env("HOME", &fake_home)
            .env("DISPLAY", ":99")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("EDITOR")
            .env_remove("TERMINAL")
            .status()
            .expect("spawn child test");
        assert!(status.success(), "child shim test failed: {status}");
        let _ = fs::remove_dir_all(&dir);
    }
}
