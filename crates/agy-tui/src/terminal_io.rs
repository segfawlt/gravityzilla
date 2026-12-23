use agy_core::types::AttachmentPayload;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode,
    KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, ModifierKeyCode,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::layout::Rect;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const BARE_ALT_MAX_MS: u64 = 250;
pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCaps {
    pub is_tty: bool,
    pub kitty_keyboard: bool,
}

pub struct TerminalGuard {
    pub caps: TerminalCaps,
    restored: bool,
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();
        let kitty_keyboard = if is_tty {
            supports_keyboard_enhancement().unwrap_or(false)
        } else {
            false
        };
        if is_tty {
            enable_raw_mode()?;
            let mut stdout = io::stdout();
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste
            )?;
            if kitty_keyboard {
                execute!(
                    stdout,
                    PushKeyboardEnhancementFlags(
                        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                            | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                    )
                )?;
            }
        }
        Ok(Self {
            caps: TerminalCaps {
                is_tty,
                kitty_keyboard,
            },
            restored: false,
        })
    }

    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let mut stdout = io::stdout();
        if self.caps.kitty_keyboard {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        if self.caps.is_tty {
            let _ = execute!(
                stdout,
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
            let chars: Vec<char> = line.chars().collect();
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
            let slice_end = end_c.min(chars.len());
            let slice_start = start_c.min(slice_end);
            let segment: String = chars[slice_start..slice_end].iter().collect();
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
    MediaAttachment(AttachmentPayload),
    PlainText(String),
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

fn read_regular_nofollow_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    #[cfg(unix)]
    let file = {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "path contains interior NUL".to_string())?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!("open failed: {}", io::Error::last_os_error()));
        }
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(not(unix))]
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;

    let fmeta = file.metadata().map_err(|e| format!("fstat failed: {e}"))?;
    if !fmeta.is_file() {
        return Err("target is not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fmeta.nlink() != 1 {
            return Err("refusing hardlinked media file".to_string());
        }
    }
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err("file size out of bounds".to_string());
    }
    Ok(buf)
}

fn candidate_paste_path(raw: &str) -> Option<PathBuf> {
    if raw.contains('\n') || raw.contains('\r') {
        return None;
    }
    let mut s = raw.trim();
    if (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
    {
        s = &s[1..s.len() - 1];
    }
    if let Some(rest) = s.strip_prefix("file://localhost") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("file://") {
        s = rest;
    }
    if s.is_empty() || s.contains("://") {
        return None;
    }
    Some(PathBuf::from(s))
}

pub fn classify_bracketed_paste(raw: &str) -> PasteOutcome {
    if let Some(path) = candidate_paste_path(raw)
        && let Some(mime_type) = media_mime_for_path(&path)
        && let Ok(bytes) = read_regular_nofollow_bytes(&path, MAX_ATTACHMENT_BYTES)
    {
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("attachment")
            .to_string();
        return PasteOutcome::MediaAttachment(AttachmentPayload {
            filename,
            mime_type: mime_type.to_string(),
            base64_data: STANDARD.encode(&bytes),
        });
    }
    PasteOutcome::PlainText(raw.to_string())
}

pub fn load_attachment_from_path(path: &Path) -> Result<AttachmentPayload, String> {
    let mime_type =
        attach_mime_for_path(path).ok_or_else(|| "unsupported attachment extension".to_string())?;
    let bytes = read_regular_nofollow_bytes(path, MAX_ATTACHMENT_BYTES)?;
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

fn run_clipboard_cmd(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program} spawn failed: {e}"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("missing stdout pipe".to_string());
    };
    let start = Instant::now();
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if start.elapsed() > CLIPBOARD_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("clipboard read timed out".to_string());
        }
        let n = stdout
            .read(&mut buf)
            .map_err(|e| format!("clipboard read failed: {e}"))?;
        if n == 0 {
            break;
        }
        if data.len().saturating_add(n) > MAX_ATTACHMENT_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return Err("clipboard image exceeds 10 MiB".to_string());
        }
        data.extend_from_slice(&buf[..n]);
    }
    let status = child
        .wait()
        .map_err(|e| format!("{program} wait failed: {e}"))?;
    if !status.success() || data.is_empty() {
        return Err(format!("{program} returned no image"));
    }
    Ok(data)
}

pub fn read_system_clipboard_image() -> Result<AttachmentPayload, String> {
    let bytes = run_clipboard_cmd("wl-paste", &["--type", "image/png"]).or_else(|_| {
        run_clipboard_cmd(
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        )
    })?;
    Ok(AttachmentPayload {
        filename: "clipboard.png".to_string(),
        mime_type: "image/png".to_string(),
        base64_data: STANDARD.encode(&bytes),
    })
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
            PasteOutcome::MediaAttachment(att) => {
                assert_eq!(att.mime_type, "image/png");
                assert_eq!(att.filename, "shot.png");
            }
            PasteOutcome::PlainText(_) => panic!("expected MediaAttachment"),
        }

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
}
