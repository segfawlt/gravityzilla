use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agy_protocol::session::AttachmentPayload;
use agy_protocol::wire::normalize_lexical_path;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::app::{App, ClipboardPaste, HubCommand, PasteOutcome};
use crate::state::view::{FocusPane, RightDockMode};

const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn is_protected_attachment_path(path: &Path, home: Option<&Path>) -> bool {
    let norm = normalize_lexical_path(path);
    if let Some(h) = home {
        let h_norm = normalize_lexical_path(h);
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
            if norm.starts_with(h_norm.join(blocked)) {
                return true;
            }
        }
    }
    let mut prev_lower = String::new();
    for comp in norm.components() {
        if let Component::Normal(os) = comp {
            let lower = os.to_string_lossy().to_ascii_lowercase();
            if (prev_lower == ".config" && lower == "gcloud")
                || matches!(
                    lower.as_str(),
                    ".ssh"
                        | ".gnupg"
                        | ".aws"
                        | ".azure"
                        | ".kube"
                        | ".docker"
                        | ".git-credentials"
                )
                || lower.contains("credentials")
            {
                return true;
            }
            prev_lower = lower;
        }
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

pub(crate) fn media_mime_for_path(path: &Path) -> Option<&'static str> {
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

pub(crate) fn attach_mime_for_path(path: &Path) -> Option<&'static str> {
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

pub(crate) fn read_regular_nofollow_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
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
            return Err(format!("open failed: {}", std::io::Error::last_os_error()));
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

pub(crate) fn percent_decode_utf8(input: &str) -> Option<String> {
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

pub(crate) fn unescape_posix_token(raw: &str, double_quoted: bool) -> String {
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

pub(crate) fn decode_candidate_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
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
    let expanded = if s == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home?.join(rest)
    } else {
        PathBuf::from(s)
    };
    Some(if expanded.is_relative() {
        match cwd {
            Some(dir) => dir.join(expanded),
            None => expanded,
        }
    } else {
        expanded
    })
}

pub(crate) fn classify_paste_in_cwd(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> PasteOutcome {
    let cleaned = raw.replace("\x1b[200~", "").replace("\x1b[201~", "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return PasteOutcome::PlainText(raw.to_string());
    }
    let mut lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.iter().any(|l| l.starts_with("file://")) {
        lines.retain(|l| !l.starts_with('#'));
    }
    if lines.is_empty() {
        return PasteOutcome::PlainText(raw.to_string());
    }

    let mut attachments = Vec::with_capacity(lines.len());
    for line in lines {
        let Some(path) = decode_candidate_path(line, cwd, home) else {
            return PasteOutcome::PlainText(raw.to_string());
        };
        let Some(mime_type) = media_mime_for_path(&path) else {
            return PasteOutcome::PlainText(raw.to_string());
        };
        if is_protected_attachment_path(&path, home)
            || has_protected_canonical_parent(&path, home)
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
            Err(msg) if msg.contains("bounds") => {
                return PasteOutcome::Rejected("Media file exceeds 10 MiB or is empty.".to_string());
            }
            Err(_) => {
                return PasteOutcome::PlainText(raw.to_string());
            }
        }
    }
    PasteOutcome::MediaAttachments(attachments)
}

pub(crate) fn load_attachment_from_path_str(
    raw: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> Result<AttachmentPayload, String> {
    let path =
        decode_candidate_path(raw, cwd, home).ok_or_else(|| "invalid attachment path".to_string())?;
    if is_protected_attachment_path(&path, home) || has_protected_canonical_parent(&path, home) {
        return Err("Refusing to attach protected path.".to_string());
    }
    let mime_type =
        attach_mime_for_path(&path).ok_or_else(|| "unsupported attachment extension".to_string())?;
    let bytes = read_regular_nofollow_bytes(&path, MAX_ATTACHMENT_BYTES)?;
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

pub(crate) fn queue_media_attachments(app: &mut App, incoming: Vec<AttachmentPayload>) {
    if incoming.is_empty() {
        return;
    }
    const MAX_COUNT: usize = 4;
    const MAX_TOTAL_B64: usize = 14_000_000;
    let mut total_b64: usize = app
        .view
        .queued_attachments
        .iter()
        .map(|a| a.base64_data.len())
        .sum();
    let mut queued_any = false;
    let mut last_name = String::new();
    for att in incoming {
        if app.view.queued_attachments.len() >= MAX_COUNT {
            app.view.status_banner = Some("Error: Maximum 4 attachments queued.".to_string());
            return;
        }
        if total_b64.saturating_add(att.base64_data.len()) > MAX_TOTAL_B64 {
            app.view.status_banner =
                Some("Error: Attachments exceed 14MB limit.".to_string());
            return;
        }
        total_b64 += att.base64_data.len();
        last_name = att.filename.clone();
        app.view.queued_attachments.push(att);
        queued_any = true;
    }
    if queued_any {
        app.view.status_banner = Some(format!(
            "Attached {last_name} ({} queued) · Press Enter to send.",
            app.view.queued_attachments.len()
        ));
    }
}

pub fn apply_clipboard_result(app: &mut App,
    into_btw: bool,
    media_only: bool,
    res: Result<ClipboardPaste, String>,
) {
    match res {
        Ok(ClipboardPaste::Media(atts)) => {
            queue_media_attachments(app, atts);
            if into_btw {
                app.view.status_banner = Some(format!(
                    "{} (queued on main composer).",
                    app.view
                        .status_banner
                        .as_deref()
                        .unwrap_or("Attached media")
                ));
            }
        }
        Ok(ClipboardPaste::Text(_)) if media_only => {
            app.view.status_banner =
                Some("Error: No image found on system clipboard.".to_string());
        }
        Ok(ClipboardPaste::Text(text)) => {
            if into_btw {
                app.view.btw_editor.push_undo();
                app.view.btw_editor.insert_str(&text);
            } else {
                app.view.composer_editor.push_undo();
                app.view.composer_editor.insert_str(&text);
            }
        }
        Err(err) => {
            app.view.status_banner = Some(format!("Error: {err}"));
        }
    }
}

pub(crate) fn read_clipboard_cmd(app: &App, into_btw: bool, media_only: bool) -> Vec<HubCommand> {
    vec![HubCommand::ReadClipboard {
        cwd: crate::queries::sessions::active_attachment_cwd(&app.replica, &app.view),
        into_btw,
        media_only,
    }]
}

pub fn handle_paste(app: &mut App, raw: &str) {
    let cwd = crate::queries::sessions::active_attachment_cwd(&app.replica, &app.view);
    let home = app.view.home_dir.clone();
    match classify_paste_in_cwd(raw, cwd.as_deref(), home.as_deref()) {
        PasteOutcome::MediaAttachments(atts) => {
            queue_media_attachments(app, atts);
        }
        PasteOutcome::Rejected(err) => {
            app.view.status_banner = Some(format!("Error: {err}"));
        }
        PasteOutcome::PlainText(text) => {
            if app.view.fullscreen_btw
                || (app.view.focus == FocusPane::RightDock
                    && app.view.right_dock_mode == RightDockMode::Btw)
            {
                app.view.btw_editor.push_undo();
                app.view.btw_editor.insert_str(&text);
            } else {
                app.view.composer_editor.push_undo();
                app.view.composer_editor.insert_str(&text);
            }
        }
    }
}
