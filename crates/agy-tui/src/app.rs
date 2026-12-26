use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agy_protocol::config_dto::PiAgyConfig;
use agy_protocol::session::{
    AttachmentPayload, CANONICAL_USED_CATEGORIES, EffortLevel, ElicitFieldKind,
    ElicitationReplyAction, ElicitationReplyRequest, ModelEntry, PermissionMode, PromptDelivery,
    ProviderKind, SessionDetailEnvelope, SessionId, SessionPhase, SessionSummaryLite,
};
use agy_protocol::triage::TriageBucket;
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, BootstrapResponse, BtwActionRequest,
    CreateSessionRequest, FolderCandidateDto, FolderSourceDto, HubEnvelope, HubPayload,
    OpenWebChatRequest, PatchSessionModelRequest, PatchTriageRequest, SendPromptRequest,
    WorkspaceActionRequest, expand_folder_query_path, format_display_path, normalize_lexical_path,
    parse_folder_input,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::commands::{
    AgyCmdAction, AttachCmd, AutoCompactCmdAction, ClipTarget, DetailsCmdAction,
    GeminiWebConfigAction, GwCmdAction, KeysCmdAction, MarginCmdAction, MemoryCmdAction,
    ModeCmdAction, SlashCommand, autocomplete_composer_slash_commands, command_drains_attachments,
    expand_orchestrator_prompt, parse_slash_command,
};
use crate::state::modal::{
    AppModal, FolderPickerState, ModelPickerState, PendingFolderDraft, TriageEditorField,
    TriageEditorState,
};
use crate::state::replica::{ReplicaEffect, ReplicaStore};
use crate::state::view::{
    ClientViewState, DisplaySwitcherItem, FocusPane, FrameOutput, PaneDragSelection, PaneId,
    PickerRow, RightDockMode, RightDockTabHit, TriageEditorHit,
};
use crate::widgets::client_keymap::{ChordKey, matches_keymap_str};
use crate::widgets::picker_state::{
    PickerConfigTab, clamp_effort, group_models_by_provider, is_non_reasoning_orchestrator_id,
    matches_model_query, move_item_in_order, move_within_group_order, snap_effort, step_effort_opt,
};
use crate::widgets::switcher_state::{
    SwitcherMode, parse_switcher_query, should_auto_reap_on_switch_away,
};
use crate::widgets::word_edit::{TextEditor, VimMode};

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

pub fn spinner_frame(now_ms: u64) -> &'static str {
    SPINNER_FRAMES[((now_ms / 80) as usize) % SPINNER_FRAMES.len()]
}

pub fn model_supports_reasoning(model: &ModelEntry) -> bool {
    !is_non_reasoning_orchestrator_id(&model.id) && model.has_reasoning()
}

pub fn resolve_session_supports_reasoning(
    models: &[ModelEntry],
    model_id: &str,
    provider_slug: &str,
) -> bool {
    if is_non_reasoning_orchestrator_id(model_id) {
        return false;
    }
    models
        .iter()
        .find(|m| m.id == model_id && m.provider_slug() == provider_slug)
        .or_else(|| models.iter().find(|m| m.id == model_id))
        .is_none_or(model_supports_reasoning)
}

pub fn resolve_preview_effort(
    model_efforts: &BTreeMap<String, EffortLevel>,
    model: &ModelEntry,
    preview_effort: EffortLevel,
) -> Option<EffortLevel> {
    if !model_supports_reasoning(model) {
        return None;
    }
    let ck = model.canonical_key();
    let desired = model_efforts
        .get(&ck)
        .or_else(|| model_efforts.get(&model.id))
        .copied()
        .or(model.default_effort)
        .or(Some(preview_effort));
    snap_effort(desired, &model.supported_efforts)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPaste {
    Media(Vec<AttachmentPayload>),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOutcome {
    MediaAttachments(Vec<AttachmentPayload>),
    Rejected(String),
    PlainText(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCommand {
    RequestBootstrap,
    LoadSessionDetail(SessionId),
    LoadSessionMargin(SessionId),
    MarkRead {
        session_id: SessionId,
        up_to_seq: u64,
    },
    CreateSession(CreateSessionRequest),
    ArchiveSession(SessionId),
    UnarchiveSession(SessionId),
    DeleteSessionCas {
        session_id: SessionId,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    },
    RenameSession {
        session_id: SessionId,
        title: String,
    },
    SendPrompt {
        session_id: SessionId,
        req: SendPromptRequest,
    },
    CancelTurn(SessionId),
    PatchModel {
        session_id: SessionId,
        req: PatchSessionModelRequest,
    },
    PatchTriage {
        session_id: SessionId,
        req: PatchTriageRequest,
    },
    PinModel(String),
    UnpinModel(String),
    FetchFolders {
        query: Option<String>,
        cwd: Option<String>,
    },
    ReplyDialog {
        request_id: String,
        choice: String,
    },
    ReplyElicitation {
        request_id: String,
        req: ElicitationReplyRequest,
    },
    ReplyToastAction {
        toast_id: String,
        req: ActionReplyRequest,
    },
    PostConfig(Box<PiAgyConfig>),
    BtwAction {
        session_id: SessionId,
        req: BtwActionRequest,
    },
    OpenWebChat(OpenWebChatRequest),
    WorkspaceAction(WorkspaceActionRequest),
    AgyCommand(AgyCommandRequest),
    CopyOsc52(String),
    ReadClipboard {
        cwd: Option<PathBuf>,
        into_btw: bool,
        media_only: bool,
    },
    ReloadConfig,
    Quit,
}

pub fn coalesce_batch_commands(cmds: Vec<HubCommand>) -> Vec<HubCommand> {
    let mut has_bootstrap = false;
    let mut truncated = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let is_quit = matches!(cmd, HubCommand::Quit);
        if matches!(cmd, HubCommand::RequestBootstrap) {
            has_bootstrap = true;
        }
        truncated.push(cmd);
        if is_quit {
            break;
        }
    }
    let mut emitted_bootstrap = false;
    let mut seen_details: HashSet<SessionId> = HashSet::new();
    let mut max_mark_read: HashMap<SessionId, u64> = HashMap::new();
    for cmd in &truncated {
        if let HubCommand::MarkRead {
            session_id,
            up_to_seq,
        } = cmd
        {
            max_mark_read
                .entry(session_id.clone())
                .and_modify(|cur| *cur = (*cur).max(*up_to_seq))
                .or_insert(*up_to_seq);
        }
    }
    let mut emitted_mark_read: HashSet<SessionId> = HashSet::new();
    let mut out = Vec::with_capacity(truncated.len());
    for cmd in truncated {
        match cmd {
            HubCommand::RequestBootstrap => {
                if !emitted_bootstrap {
                    emitted_bootstrap = true;
                    out.push(cmd);
                }
            }
            HubCommand::LoadSessionDetail(ref id) => {
                if !has_bootstrap && seen_details.insert(id.clone()) {
                    out.push(cmd);
                }
            }
            HubCommand::MarkRead {
                session_id,
                up_to_seq,
            } => {
                if emitted_mark_read.insert(session_id.clone()) {
                    let best = max_mark_read
                        .get(&session_id)
                        .copied()
                        .unwrap_or(up_to_seq);
                    out.push(HubCommand::MarkRead {
                        session_id,
                        up_to_seq: best,
                    });
                }
            }
            _ => out.push(cmd),
        }
    }
    out
}

pub struct App {
    pub replica: ReplicaStore,
    pub view: ClientViewState,
    pub modal: AppModal,
    pub should_quit: bool,
    next_client_msg_seq: u64,
    last_triage_editor_focus: Option<(SessionId, TriageEditorField, usize)>,
}

impl Default for App {
    fn default() -> Self {
        let default_cwd = std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/tmp".to_string());
        Self::new(default_cwd)
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn normalize_clean_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    normalize_lexical_path(path)
}

fn is_home_dir(path: &Path, home: Option<&Path>) -> bool {
    let Some(h) = home else {
        return false;
    };
    if path.as_os_str().is_empty() || h.as_os_str().is_empty() {
        return false;
    }
    normalize_clean_path(path) == normalize_clean_path(h)
}

fn is_blank_untitled(s: &SessionSummaryLite) -> bool {
    s.message_count == 0 && !s.touched && s.phase == SessionPhase::Idle
}

fn triage_bucket_rank(bucket: Option<TriageBucket>) -> u8 {
    match bucket {
        Some(TriageBucket::NeedsDecision) => 0,
        Some(TriageBucket::Running) => 1,
        Some(TriageBucket::Parked) => 2,
        Some(TriageBucket::Idle) | None => 3,
    }
}

fn format_paste_path(raw: &str, cwd: &str) -> String {
    let trimmed_cwd = cwd.trim_end_matches('/');
    if !trimmed_cwd.is_empty()
        && let Some(rest) = raw.strip_prefix(trimmed_cwd)
        && let Some(rel) = rest.strip_prefix('/')
        && !rel.is_empty()
    {
        return rel.to_string();
    }
    raw.to_string()
}

fn key_matches(key: &KeyEvent, spec: &str) -> bool {
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let mut shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let chord_key = match key.code {
        KeyCode::Char(' ') => ChordKey::Space,
        KeyCode::Char(c) => {
            if c.is_ascii_uppercase() {
                shift = true;
            }
            ChordKey::Char(c.to_ascii_lowercase())
        }
        KeyCode::Enter => ChordKey::Enter,
        KeyCode::Esc => ChordKey::Esc,
        KeyCode::Backspace => ChordKey::Backspace,
        KeyCode::Delete => ChordKey::Delete,
        KeyCode::Tab => ChordKey::Tab,
        KeyCode::BackTab => {
            shift = true;
            ChordKey::Tab
        }
        KeyCode::Up => ChordKey::Up,
        KeyCode::Down => ChordKey::Down,
        KeyCode::Left => ChordKey::Left,
        KeyCode::Right => ChordKey::Right,
        KeyCode::Home => ChordKey::Home,
        KeyCode::End => ChordKey::End,
        KeyCode::PageUp => ChordKey::PageUp,
        KeyCode::PageDown => ChordKey::PageDown,
        _ => return false,
    };
    matches_keymap_str(spec, alt, ctrl, shift, chord_key)
}

fn apply_readline_key(editor: &mut TextEditor, key: KeyEvent, kitty_enhanced: bool) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl {
        return match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') => {
                editor.move_line_start();
                true
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                editor.move_line_end();
                true
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                editor.delete_to_line_start();
                true
            }
            KeyCode::Char('k') | KeyCode::Char('K') => {
                editor.delete_to_line_end();
                true
            }
            KeyCode::Char('w') | KeyCode::Char('W') | KeyCode::Backspace => {
                editor.delete_word_back();
                true
            }
            KeyCode::Char('h') | KeyCode::Char('H') => {
                if kitty_enhanced {
                    editor.delete_word_back();
                } else {
                    editor.backspace();
                }
                true
            }
            KeyCode::Delete => {
                editor.delete_word_fwd();
                true
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                editor.delete_forward();
                true
            }
            KeyCode::Left => {
                editor.move_word_left();
                true
            }
            KeyCode::Right => {
                editor.move_word_right();
                true
            }
            _ => false,
        };
    }

    if alt {
        return match key.code {
            KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Left => {
                editor.move_word_left();
                true
            }
            KeyCode::Char('f') | KeyCode::Char('F') | KeyCode::Right => {
                editor.move_word_right();
                true
            }
            KeyCode::Backspace => {
                editor.delete_word_back();
                true
            }
            KeyCode::Delete => {
                editor.delete_word_fwd();
                true
            }
            _ => false,
        };
    }

    match key.code {
        KeyCode::Left => {
            editor.move_left();
            true
        }
        KeyCode::Right => {
            editor.move_right();
            true
        }
        KeyCode::Up => {
            editor.move_up_or_history();
            true
        }
        KeyCode::Down => {
            editor.move_down_or_history();
            true
        }
        KeyCode::Home => {
            editor.move_line_start();
            true
        }
        KeyCode::End => {
            editor.move_line_end();
            true
        }
        KeyCode::Backspace => {
            editor.backspace();
            true
        }
        KeyCode::Delete => {
            editor.delete_forward();
            true
        }
        _ => false,
    }
}

fn canonical_used_source_keys(cat: &'static str) -> &'static [&'static str] {
    match cat {
        "files" => &["files", "edits", "search"],
        "web" => &["web", "mcp"],
        "memory" => &["memory"],
        "learnings" => &["learnings"],
        "skills" => &["skills"],
        "shell" => &["shell"],
        "agents" => &["agents"],
        _ => &["files"],
    }
}

fn is_protected_attachment_path(path: &Path, home: Option<&Path>) -> bool {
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

fn has_protected_canonical_parent(path: &Path, home: Option<&Path>) -> bool {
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

fn decode_candidate_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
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

fn classify_paste_in_cwd(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> PasteOutcome {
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

fn load_attachment_from_path_str(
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

fn fallback_folder_candidates(
    current_cwd: &str,
    sessions: &BTreeMap<SessionId, SessionSummaryLite>,
    home: Option<&Path>,
) -> Vec<FolderCandidateDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_dir = |cwd: &str, source: FolderSourceDto| {
        let trimmed = cwd.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            return;
        }
        let name = Path::new(trimmed)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed)
            .to_string();
        out.push(FolderCandidateDto {
            cwd: trimmed.to_string(),
            display_path: format_display_path(trimmed, home),
            name,
            source,
            session_count: sessions
                .values()
                .filter(|s| s.lifecycle.is_active() && s.cwd == trimmed)
                .count(),
            last_modified_ms: sessions
                .values()
                .filter(|s| s.cwd == trimmed)
                .map(|s| s.updated_at_ms)
                .max()
                .unwrap_or(0),
            recent_titles: Vec::new(),
            markers: Vec::new(),
        });
    };
    if !current_cwd.is_empty() {
        push_dir(current_cwd, FolderSourceDto::Current);
    }
    for s in sessions.values() {
        if s.lifecycle.is_active() {
            push_dir(&s.cwd, FolderSourceDto::Session);
        }
    }
    out
}

fn filter_folder_candidates_local(
    candidates: &[FolderCandidateDto],
    raw_query: &str,
) -> Vec<FolderCandidateDto> {
    let parsed = parse_folder_input(raw_query);
    let q = parsed.path_query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return candidates.to_vec();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    candidates
        .iter()
        .filter(|c| {
            let hay = format!("{} {} {}", c.name, c.display_path, c.cwd).to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .cloned()
        .collect()
}

impl App {
    pub fn new(default_cwd: String) -> Self {
        Self::with_home_dir(default_cwd, None)
    }

    pub fn with_home_dir(default_cwd: String, home_dir: Option<PathBuf>) -> Self {
        Self {
            replica: ReplicaStore::new(),
            view: ClientViewState::new(default_cwd, home_dir),
            modal: AppModal::None,
            should_quit: false,
            next_client_msg_seq: 1,
            last_triage_editor_focus: None,
        }
    }

    pub fn spinner_frame(now_ms: u64) -> &'static str {
        spinner_frame(now_ms)
    }

    pub fn set_kitty_enhanced(&mut self, enabled: bool) {
        self.view.kitty_enhanced = enabled;
    }

    pub fn apply_frame_output(&mut self, output: FrameOutput) {
        self.view.last_detail_key = output.hit_map.last_detail_key.clone();
        self.view.hit_map = output.hit_map;
        if let Some(max) = output.margin_max_scroll {
            self.view.last_margin_max_scroll = Some(max);
            self.view.margin_scroll = self.view.margin_scroll.min(max);
        }
        if let Some(max) = output.btw_max_scroll {
            self.view.last_btw_max_scroll = Some(max);
            self.view.btw_scroll = self.view.btw_scroll.min(max);
        }
        if let Some(max) = output.left_max_scroll {
            self.view.last_left_max_scroll = Some(max);
            self.view.left_scroll = self.view.left_scroll.min(max);
        }
        if let Some(rows) = output.left_row_count {
            self.clamp_left_cursor_len(rows);
        }
    }

    fn clamp_left_cursor_len(&mut self, len: usize) {
        if len == 0 {
            self.view.left_cursor_idx = 0;
        } else if self.view.left_cursor_idx >= len {
            self.view.left_cursor_idx = len - 1;
        }
    }

    fn clamp_left_cursor(&mut self, now_ms: u64) {
        let len = self.sidebar_sessions(now_ms).len();
        self.clamp_left_cursor_len(len);
    }

    pub fn next_client_msg_id(&mut self, now_ms: u64) -> String {
        let seq = self.next_client_msg_seq;
        self.next_client_msg_seq = self.next_client_msg_seq.saturating_add(1);
        format!("cli-{seq}-{now_ms}")
    }

    pub fn set_focus(&mut self, next: FocusPane) {
        if self.view.focus != next {
            if self.view.focus == FocusPane::CenterComposer {
                self.view.composer_editor.reset_transient_vim_state();
            }
            if self.view.focus == FocusPane::RightDock {
                self.view.btw_editor.reset_transient_vim_state();
            }
            self.view.focus = next;
        }
    }

    pub fn shortcuts_visible(&self) -> bool {
        self.modal.is_leader() || self.view.leader_pinned
    }

    pub fn is_detail_open(&self, key: &str, default_open: bool) -> bool {
        self.view.details_overrides.get(key).copied().unwrap_or(
            !self.view.details_force_collapsed && (self.view.details_expanded || default_open),
        )
    }

    pub fn toggle_detail(&mut self, key: &str, default_open: bool) {
        let next = !self.is_detail_open(key, default_open);
        self.view.details_overrides.insert(key.to_string(), next);
    }

    pub fn active_summary(&self) -> Option<&SessionSummaryLite> {
        let id = self.view.viewed_session_id.as_ref()?;
        self.replica
            .sessions
            .get(id)
            .filter(|s| s.lifecycle.is_active())
            .or_else(|| {
                self.replica
                    .active_detail
                    .as_ref()
                    .map(|d| &d.summary)
                    .filter(|s| &s.id == id)
            })
    }

    pub fn active_messages(&self) -> &[agy_protocol::session::ChatMessage] {
        self.replica
            .active_detail
            .as_ref()
            .filter(|d| Some(&d.summary.id) == self.view.viewed_session_id.as_ref())
            .map(|d| d.messages.as_slice())
            .unwrap_or(&[])
    }

    pub fn attributed_working_session(&self) -> Option<&SessionSummaryLite> {
        if let Some(active) = self.active_summary()
            && active.phase == SessionPhase::Working
        {
            return Some(active);
        }
        self.replica
            .sessions
            .values()
            .filter(|s| s.lifecycle.is_active() && s.phase == SessionPhase::Working)
            .min_by_key(|s| (s.lifecycle.slot_number().unwrap_or(u16::MAX), &s.id))
    }

    pub fn triage_ordered_active_ids(&self) -> Vec<SessionId> {
        let mut active: Vec<&SessionSummaryLite> = self
            .replica
            .sessions
            .values()
            .filter(|s| s.lifecycle.is_active())
            .filter(|s| {
                self.view
                    .triage_bucket_filter
                    .is_none_or(|b| s.bucket == Some(b))
            })
            .filter(|s| {
                self.view
                    .cluster_filter
                    .as_deref()
                    .is_none_or(|c| s.triage.cluster.as_deref() == Some(c))
            })
            .collect();
        active.sort_by_key(|s| {
            (
                triage_bucket_rank(s.bucket),
                s.lifecycle.slot_number().unwrap_or(u16::MAX),
                &s.id,
            )
        });
        active.into_iter().map(|s| s.id.clone()).collect()
    }

    pub fn sync_frozen_slots(&mut self, now_ms: u64) {
        let ordered = self.triage_ordered_active_ids();
        self.view
            .frozen_slots
            .sync_from_sessions(&self.replica.sessions, ordered, now_ms);
        self.clamp_left_cursor(now_ms);
    }

    pub fn force_refresh_frozen_slots(&mut self, now_ms: u64) {
        let ordered = self.triage_ordered_active_ids();
        self.view
            .frozen_slots
            .force_refresh(&self.replica.sessions, ordered);
        self.view.frozen_slots.freeze(now_ms);
        self.clamp_left_cursor(now_ms);
    }

    fn distinct_active_clusters(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for s in self.replica.sessions.values() {
            if s.lifecycle.is_active()
                && let Some(c) = s
                    .triage
                    .cluster
                    .as_deref()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
            {
                set.insert(c.to_string());
            }
        }
        set.into_iter().collect()
    }

    pub fn flush_expired_freezes(&mut self, now_ms: u64) {
        let ordered = self.triage_ordered_active_ids();
        self.view
            .frozen_slots
            .flush_if_expired(&self.replica.sessions, ordered, now_ms);
        self.clamp_left_cursor(now_ms);
        if self.modal.is_switcher()
            && !self.view.switcher.is_frozen(now_ms)
            && self.view.switcher.has_pending_updates()
        {
            self.view.switcher.flush_pending(now_ms);
        }
    }

    pub fn sidebar_sessions(&self, now_ms: u64) -> Vec<&SessionSummaryLite> {
        let ordered = self.view.frozen_slots.row_order();
        if !ordered.is_empty() {
            let is_frozen = self.view.frozen_slots.is_frozen(now_ms);
            let mut out = Vec::with_capacity(ordered.len());
            for id in ordered {
                if let Some(s) = self.replica.sessions.get(id)
                    && (s.lifecycle.is_active()
                        || (is_frozen && self.view.frozen_slots.is_tombstoned(id)))
                {
                    out.push(s);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.triage_ordered_active_ids()
            .into_iter()
            .filter_map(|id| self.replica.sessions.get(&id))
            .collect()
    }

    pub fn is_active_cwd_home(&self) -> bool {
        let cwd = self
            .active_summary()
            .map(|s| s.cwd.as_str())
            .unwrap_or(self.view.default_cwd.as_str());
        is_home_dir(Path::new(cwd), self.view.home_dir.as_deref())
    }

    pub fn is_active_session_gw(&self) -> bool {
        let Some(active) = self.active_summary() else {
            return false;
        };
        active.provider == ProviderKind::GeminiWebTasks
            || active.model_id.starts_with("gemini-web/")
            || self
                .replica
                .models
                .iter()
                .find(|m| m.canonical_key() == active.model_id || m.id == active.model_id)
                .is_some_and(|m| m.provider_slug() == "gemini-web")
    }

    fn is_untouched_home_session(&self, s: &SessionSummaryLite) -> bool {
        is_home_dir(Path::new(&s.cwd), self.view.home_dir.as_deref())
            && s.message_count == 0
            && !s.touched
            && !self.view.home_guard_approved_sessions.contains(&s.id)
    }

    fn take_unsent_home_draft_if_any(&mut self) -> Option<(String, Vec<AttachmentPayload>)> {
        let is_home_empty = self
            .active_summary()
            .is_some_and(|s| self.is_untouched_home_session(s));
        if !is_home_empty {
            return None;
        }
        if self.view.composer_editor.text.is_empty() && self.view.queued_attachments.is_empty() {
            return None;
        }
        if let Some(old_id) = self.view.viewed_session_id.clone() {
            self.view.session_drafts.remove(&old_id);
        }
        let text = self.view.composer_editor.text.clone();
        self.view.composer_editor.clear();
        self.view.composer_editor.enter_insert_mode();
        let attachments = std::mem::take(&mut self.view.queued_attachments);
        Some((text, attachments))
    }

    fn restore_carried_draft(&mut self, carried: Option<(String, Vec<AttachmentPayload>)>) {
        let Some((text, atts)) = carried else {
            return;
        };
        if self.view.composer_editor.text.is_empty() && !text.is_empty() {
            self.view.composer_editor.set_text(text);
            self.view.composer_editor.cursor = self.view.composer_editor.text.len();
            self.view.composer_editor.enter_insert_mode();
        }
        if !atts.is_empty() {
            self.view.queued_attachments.extend(atts);
        }
    }

    fn stage_pending_folder_draft(&mut self, target_cwd: PathBuf) {
        if let Some((text, attachments)) = self.take_unsent_home_draft_if_any() {
            if let Some(ref mut existing) = self.view.pending_folder_draft {
                existing.target_cwd = target_cwd;
                if existing.text.is_empty() {
                    existing.text = text;
                }
                existing.attachments.extend(attachments);
            } else {
                self.view.pending_folder_draft = Some(PendingFolderDraft {
                    target_cwd,
                    text,
                    attachments,
                });
            }
        } else if let Some(ref mut existing) = self.view.pending_folder_draft {
            existing.target_cwd = target_cwd;
        }
    }

    pub fn restore_failed_prompt(
        &mut self,
        session_id: &SessionId,
        text: String,
        attachments: Vec<AttachmentPayload>,
    ) {
        if !self.replica.sessions.contains_key(session_id) {
            return;
        }
        if self.view.viewed_session_id.as_ref() == Some(session_id) {
            if self.view.composer_editor.text.is_empty() && !text.is_empty() {
                let len = text.len();
                self.view.composer_editor.set_text(text);
                self.view.composer_editor.cursor = len;
                self.view.composer_editor.enter_insert_mode();
            }
            if !attachments.is_empty() {
                let mut restored = attachments;
                restored.append(&mut self.view.queued_attachments);
                self.view.queued_attachments = restored;
            }
        } else {
            if !text.is_empty() {
                let len = text.len();
                self.view
                    .session_drafts
                    .entry(session_id.clone())
                    .or_insert((text, len));
            }
            if !attachments.is_empty() {
                self.view
                    .attachment_drafts
                    .entry(session_id.clone())
                    .or_default()
                    .extend(attachments);
            }
        }
    }

    pub fn dismiss_stale_elicitation(&mut self, request_id: &str) {
        self.replica
            .pending_elicitations
            .retain(|e| e.request_id != request_id);
        if matches!(
            &self.modal,
            AppModal::Elicitation {
                request_id: cur_id,
                ..
            } if cur_id == request_id
        ) {
            if let Some(next_elic) = self.replica.pending_elicitations.first().cloned() {
                self.open_elicitation_modal(&next_elic);
            } else {
                self.modal = AppModal::None;
            }
        }
    }

    pub fn restore_pending_folder_draft_on_error(&mut self) {
        let Some(pending) = self.view.pending_folder_draft.take() else {
            return;
        };
        self.restore_carried_draft(Some((pending.text, pending.attachments)));
        self.view.status_banner = Some("Folder create failed; draft restored.".to_string());
    }

    fn take_pending_draft_for_session(&mut self, summary: &SessionSummaryLite) {
        if summary.message_count > 0 {
            return;
        }
        let matches = self
            .view
            .pending_folder_draft
            .as_ref()
            .is_some_and(|p| normalize_clean_path(Path::new(&summary.cwd)) == p.target_cwd);
        if matches && let Some(pending) = self.view.pending_folder_draft.take() {
            self.restore_carried_draft(Some((pending.text, pending.attachments)));
        }
    }

    pub fn select_viewed_session(
        &mut self,
        session_id: &SessionId,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        let _ = now_ms;
        // R3: Switching viewed session NEVER deletes blank sessions (`!touched && message_count == 0`).
        self.view.switch_session_draft(Some(session_id));
        self.view.scroll_offset_from_bottom = 0;
        self.view.margin_scroll = 0;
        self.view.btw_scroll = 0;
        self.replica.begin_hydration(session_id.clone());
        vec![HubCommand::LoadSessionDetail(session_id.clone())]
    }

    pub fn apply_bootstrap(&mut self, boot: BootstrapResponse) -> Vec<HubCommand> {
        self.replica.apply_bootstrap(boot);
        self.view
            .session_drafts
            .retain(|id, _| self.replica.sessions.contains_key(id));
        self.view
            .attachment_drafts
            .retain(|id, _| self.replica.sessions.contains_key(id));
        self.view
            .btw_drafts
            .retain(|id, _| self.replica.sessions.contains_key(id));
        self.view
            .home_guard_approved_sessions
            .retain(|id| self.replica.sessions.contains_key(id));
        for (k, v) in &self.replica.saved_model_efforts {
            self.view.model_efforts.entry(k.clone()).or_insert(*v);
        }
        for m in &self.replica.models {
            if let Some(def) = m.default_effort {
                self.view
                    .model_efforts
                    .entry(m.canonical_key())
                    .or_insert(def);
            }
        }
        let ordered = self.triage_ordered_active_ids();
        self.view
            .frozen_slots
            .force_refresh(&self.replica.sessions, ordered);
        self.clamp_left_cursor(0);

        let keep_viewed = self
            .view
            .viewed_session_id
            .as_ref()
            .filter(|id| {
                self.replica
                    .sessions
                    .get(*id)
                    .is_some_and(|s| s.lifecycle.is_active())
            })
            .cloned();
        let next_viewed = keep_viewed.or_else(|| {
            self.replica
                .active_sessions_sorted()
                .first()
                .map(|s| s.id.clone())
        });
        let changed_viewed = self.view.viewed_session_id != next_viewed;
        self.view.switch_session_draft(next_viewed.as_ref());
        if changed_viewed && next_viewed.is_none() {
            self.view.scroll_offset_from_bottom = 0;
            self.view.margin_scroll = 0;
            self.view.btw_scroll = 0;
        }

        if self.modal.is_switcher() {
            let all = self.replica.all_sessions_sorted();
            self.view.switcher.force_refresh(&all);
        }
        match &mut self.modal {
            AppModal::ConfirmDelete { targets } => {
                targets.retain(|(id, _, _)| self.replica.sessions.contains_key(id));
                for (id, title, rev) in targets.iter_mut() {
                    if let Some(fresh) = self.replica.sessions.get(id) {
                        *title = fresh.title.clone();
                        *rev = fresh.rev;
                    }
                }
                if targets.is_empty() {
                    self.modal = AppModal::None;
                }
            }
            AppModal::Rename { session_id, .. } => {
                if !self.replica.sessions.contains_key(session_id) {
                    self.modal = AppModal::None;
                }
            }
            AppModal::TriageEditor(state) => {
                if let Some(fresh) = self
                    .replica
                    .sessions
                    .get(&state.session_id)
                    .filter(|s| s.lifecycle.is_active())
                {
                    let fresh_rev = fresh.triage.rev;
                    let target_sid = state.session_id.clone();
                    let kept_waiting: BTreeSet<SessionId> = state
                        .waiting_on
                        .iter()
                        .filter(|id| {
                            self.replica
                                .sessions
                                .get(*id)
                                .is_some_and(|s| s.lifecycle.is_active())
                        })
                        .cloned()
                        .collect();
                    let candidates = self
                        .replica
                        .sessions
                        .values()
                        .filter(|s| {
                            s.id != target_sid
                                && (kept_waiting.contains(&s.id)
                                    || (s.lifecycle.is_active()
                                        && !matches!(
                                            s.phase,
                                            SessionPhase::Failed | SessionPhase::Aborted
                                        )))
                        })
                        .map(|s| (s.id.clone(), s.title.clone()))
                        .collect::<Vec<_>>();
                    if let AppModal::TriageEditor(ref mut st) = self.modal {
                        st.expected_triage_rev = fresh_rev;
                        st.waiting_on = kept_waiting;
                        st.candidate_sessions = candidates;
                        if st.candidate_sessions.is_empty() {
                            st.waiting_cursor_idx = 0;
                        } else if st.waiting_cursor_idx >= st.candidate_sessions.len() {
                            st.waiting_cursor_idx = st.candidate_sessions.len() - 1;
                        }
                    }
                } else {
                    self.modal = AppModal::None;
                }
            }
            AppModal::Elicitation { request_id, .. } => {
                let still_pending = self
                    .replica
                    .pending_elicitations
                    .iter()
                    .any(|e| &e.request_id == request_id);
                if !still_pending {
                    if let Some(next_elic) = self.replica.pending_elicitations.first().cloned() {
                        self.open_elicitation_modal(&next_elic);
                    } else {
                        self.modal = AppModal::None;
                    }
                }
            }
            _ => {}
        }
        if let Some(first_elic) = self.replica.pending_elicitations.first().cloned()
            && !self.modal.is_open()
        {
            self.open_elicitation_modal(&first_elic);
        }

        if let Some(vid) = self.view.viewed_session_id.clone() {
            self.replica.begin_hydration(vid.clone());
            vec![HubCommand::LoadSessionDetail(vid)]
        } else {
            Vec::new()
        }
    }

    pub fn apply_session_detail(
        &mut self,
        detail: SessionDetailEnvelope,
        now_ms: u64,
    ) -> Vec<HubCommand> {
        let switched = self.view.viewed_session_id.as_ref() != Some(&detail.summary.id);
        let summary_clone = detail.summary.clone();
        let snapshot_seq = detail.snapshot_seq;
        if !self.replica.finish_hydration(detail, now_ms) {
            return Vec::new();
        }
        self.view.switch_session_draft(Some(&summary_clone.id));
        self.take_pending_draft_for_session(&summary_clone);
        if switched {
            self.view.scroll_offset_from_bottom = 0;
            self.view.margin_scroll = 0;
            self.view.btw_scroll = 0;
        }
        self.sync_frozen_slots(now_ms);
        if !summary_clone.lifecycle.is_archived()
            && (summary_clone.unread_done
                || summary_clone.last_completed_turn_seq > summary_clone.last_read_seq)
        {
            let up_to_seq = summary_clone.last_completed_turn_seq.max(snapshot_seq);
            return vec![HubCommand::MarkRead {
                session_id: summary_clone.id,
                up_to_seq,
            }];
        }
        Vec::new()
    }

    pub fn apply_envelope(&mut self, env: HubEnvelope, now_ms: u64) -> Vec<HubCommand> {
        let env_epoch = env.hub_epoch;
        let env_seq = env.seq;
        let prev_epoch = self.replica.hub_epoch;
        let prev_seq = self.replica.last_seq;
        let upsert_prev = match &env.payload {
            HubPayload::SessionUpsert { session } => {
                let prev = self.replica.sessions.get(&session.id);
                Some((
                    session.id.clone(),
                    prev.is_some_and(|s| s.unread_done),
                    prev.map(|s| s.last_completed_turn_seq).unwrap_or(0),
                ))
            }
            _ => None,
        };
        let effect = self.replica.apply_envelope(env, now_ms);
        let mut cmds = Vec::new();

        match effect {
            ReplicaEffect::ResyncBootstrap => {
                return vec![HubCommand::RequestBootstrap];
            }
            ReplicaEffect::SessionRemoved(removed_id) => {
                self.view.remove_session_drafts(&removed_id);
                if let AppModal::ConfirmDelete { ref mut targets } = self.modal {
                    targets.retain(|(id, _, _)| id != &removed_id);
                    if targets.is_empty() {
                        self.modal = AppModal::None;
                    }
                }
                if let AppModal::Rename { ref session_id, .. } = self.modal
                    && session_id == &removed_id
                {
                    self.modal = AppModal::None;
                }
                if let AppModal::TriageEditor(ref mut state) = self.modal {
                    if state.session_id == removed_id {
                        self.modal = AppModal::None;
                    } else {
                        state.waiting_on.remove(&removed_id);
                        state.candidate_sessions.retain(|(cid, _)| cid != &removed_id);
                        if state.candidate_sessions.is_empty() {
                            state.waiting_cursor_idx = 0;
                        } else if state.waiting_cursor_idx >= state.candidate_sessions.len() {
                            state.waiting_cursor_idx = state.candidate_sessions.len() - 1;
                        }
                    }
                }
                if self.view.viewed_session_id.as_ref() == Some(&removed_id) {
                    self.replica.cancel_hydration_if(&removed_id);
                    self.view.viewed_session_id = None;
                    self.view.composer_editor.clear();
                    self.view.btw_editor.clear();
                    self.view.queued_attachments.clear();
                    self.view.scroll_offset_from_bottom = 0;
                    self.view.margin_scroll = 0;
                    self.view.btw_scroll = 0;
                    let next = self
                        .replica
                        .active_sessions_sorted()
                        .first()
                        .map(|s| s.id.clone());
                    if let Some(nid) = next {
                        cmds.extend(self.select_viewed_session(&nid, now_ms));
                    } else {
                        self.view.switch_session_draft(None);
                        self.replica.active_detail = None;
                        self.replica.live_thinking_msg_id = None;
                    }
                }
            }
            ReplicaEffect::ElicitationChanged => {
                if self.replica.pending_elicitations.is_empty() {
                    if matches!(self.modal, AppModal::Elicitation { .. }) {
                        self.modal = AppModal::None;
                    }
                } else {
                    let should_open = match &self.modal {
                        AppModal::None => true,
                        AppModal::Elicitation { request_id, .. } => !self
                            .replica
                            .pending_elicitations
                            .iter()
                            .any(|r| &r.request_id == request_id),
                        _ => false,
                    };
                    if should_open {
                        let first = self.replica.pending_elicitations[0].clone();
                        self.open_elicitation_modal(&first);
                    }
                }
            }
            ReplicaEffect::None | ReplicaEffect::ToastUpdated | ReplicaEffect::DialogChanged => {}
        }

        if self.view.viewed_session_id.is_none()
            && let Some(first) = self.replica.active_sessions_sorted().first()
        {
            let fid = first.id.clone();
            cmds.extend(self.select_viewed_session(&fid, now_ms));
        } else if let Some(ref vid) = self.view.viewed_session_id.clone() {
            if let Some(s) = self.replica.sessions.get(vid)
                && s.lifecycle.is_archived()
            {
                let archived_title = s.title.clone();
                self.replica.cancel_hydration_if(vid);
                let next = self
                    .replica
                    .active_sessions_sorted()
                    .first()
                    .map(|n| n.id.clone());
                if let Some(nid) = next {
                    cmds.extend(self.select_viewed_session(&nid, now_ms));
                } else {
                    self.view.switch_session_draft(None);
                    self.view.scroll_offset_from_bottom = 0;
                    self.view.margin_scroll = 0;
                    self.view.btw_scroll = 0;
                    self.replica.active_detail = None;
                    self.replica.live_thinking_msg_id = None;
                }
                self.view.status_banner = Some(format!(
                    "Viewed session \"{archived_title}\" was archived."
                ));
            } else if self
                .replica
                .active_detail
                .as_ref()
                .is_none_or(|d| &d.summary.id != vid)
                && !self.replica.is_hydrating(vid)
            {
                self.replica.begin_hydration(vid.clone());
                cmds.push(HubCommand::LoadSessionDetail(vid.clone()));
            }
        }

        if let Some((upsert_sid, prev_unread, prev_completed)) = upsert_prev
            && (prev_epoch == 0 || (env_epoch == prev_epoch && env_seq > prev_seq))
            && self.view.viewed_session_id.as_ref() == Some(&upsert_sid)
            && !self.replica.is_hydrating(&upsert_sid)
            && self
                .replica
                .active_detail
                .as_ref()
                .is_some_and(|d| d.summary.id == upsert_sid && d.hub_epoch == env_epoch)
            && let Some(s) = self.replica.sessions.get(&upsert_sid)
            && !s.lifecycle.is_archived()
        {
            let became_unread = s.unread_done && !prev_unread;
            let advanced_turn = s.last_completed_turn_seq > prev_completed.max(s.last_read_seq);
            if became_unread || advanced_turn {
                let up_to_seq = s.last_completed_turn_seq.max(env_seq);
                cmds.push(HubCommand::MarkRead {
                    session_id: upsert_sid,
                    up_to_seq,
                });
            }
        }

        if let AppModal::TriageEditor(ref mut state) = self.modal {
            if self
                .replica
                .sessions
                .get(&state.session_id)
                .is_none_or(|s| !s.lifecycle.is_active())
            {
                self.modal = AppModal::None;
            } else {
                state.candidate_sessions.retain(|(cid, _)| {
                    self.replica
                        .sessions
                        .get(cid)
                        .is_some_and(|s| s.lifecycle.is_active())
                });
                state.waiting_on.retain(|cid| {
                    self.replica
                        .sessions
                        .get(cid)
                        .is_some_and(|s| s.lifecycle.is_active())
                });
                if state.candidate_sessions.is_empty() {
                    state.waiting_cursor_idx = 0;
                } else if state.waiting_cursor_idx >= state.candidate_sessions.len() {
                    state.waiting_cursor_idx = state.candidate_sessions.len() - 1;
                }
            }
        }

        self.sync_frozen_slots(now_ms);
        if self.modal.is_switcher() {
            let all = self.replica.all_sessions_sorted();
            self.view.switcher.ingest_live_sessions(all, now_ms);
        }
        cmds
    }

    pub fn apply_folders_result(&mut self, candidates: Vec<FolderCandidateDto>) {
        if let AppModal::FolderPicker(ref mut fp) = self.modal {
            fp.candidates = candidates;
            fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
            if fp.filtered.is_empty() {
                fp.selected_idx = 0;
            } else if fp.selected_idx >= fp.filtered.len() {
                fp.selected_idx = fp.filtered.len() - 1;
            }
        }
    }

    fn model_matches_token(m: &ModelEntry, token: &str) -> bool {
        token == m.canonical_key() || token == m.id
    }

    fn provider_matches_token(m: &ModelEntry, token: &str) -> bool {
        token.eq_ignore_ascii_case(m.provider_slug()) || token.eq_ignore_ascii_case(&m.family)
    }

    pub fn is_model_pinned(&self, m: &ModelEntry) -> bool {
        self.replica
            .pinned_model_ids
            .iter()
            .any(|pid| Self::model_matches_token(m, pid))
    }

    pub fn is_model_explicitly_hidden(&self, m: &ModelEntry) -> bool {
        self.view
            .ui_config
            .model_effort
            .hidden_models
            .iter()
            .any(|h| Self::model_matches_token(m, h))
    }

    pub fn is_model_explicitly_shown(&self, m: &ModelEntry) -> bool {
        self.view
            .ui_config
            .model_effort
            .shown_models
            .iter()
            .any(|s| Self::model_matches_token(m, s))
    }

    pub fn is_model_provider_hidden(&self, m: &ModelEntry) -> bool {
        if self
            .view
            .ui_config
            .model_effort
            .hidden_providers
            .iter()
            .any(|p| Self::provider_matches_token(m, p))
        {
            return true;
        }
        if let Some(ref enabled) = self.view.ui_config.model_effort.enabled_providers
            && !enabled
                .iter()
                .any(|p| Self::provider_matches_token(m, p))
        {
            return true;
        }
        false
    }

    pub fn is_provider_hidden(&self, slug: &str) -> bool {
        let prov_models: Vec<&ModelEntry> = self
            .replica
            .models
            .iter()
            .filter(|m| m.provider_slug().eq_ignore_ascii_case(slug))
            .collect();
        if !prov_models.is_empty() {
            return prov_models.iter().all(|m| self.is_model_provider_hidden(m));
        }
        if self
            .view
            .ui_config
            .model_effort
            .hidden_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(slug))
        {
            return true;
        }
        if let Some(ref enabled) = self.view.ui_config.model_effort.enabled_providers
            && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
        {
            return true;
        }
        false
    }

    fn provider_order_index(&self, order: &[String], slug: &str) -> usize {
        order
            .iter()
            .position(|token| token.eq_ignore_ascii_case(slug))
            .unwrap_or(usize::MAX)
    }

    pub fn visible_providers(&self) -> Vec<(String, usize, bool)> {
        let (query, config_mode, show_hidden_providers) = match &self.modal {
            AppModal::ModelPicker(mp) => (
                mp.query.as_str(),
                mp.config_mode,
                mp.config_mode || mp.show_hidden_providers,
            ),
            _ => ("", false, false),
        };
        let _ = config_mode;
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut ranks: BTreeMap<String, u8> = BTreeMap::new();
        for m in &self.replica.models {
            let slug = m.provider_slug().to_string();
            *counts.entry(slug.clone()).or_insert(0) += 1;
            let r = m.provider_source.rank();
            ranks
                .entry(slug)
                .and_modify(|cur| *cur = (*cur).min(r))
                .or_insert(r);
        }
        let q_tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let mut entries: Vec<(String, usize, bool)> = counts
            .into_iter()
            .filter_map(|(slug, count)| {
                let hidden = self.is_provider_hidden(&slug);
                if hidden && !show_hidden_providers {
                    return None;
                }
                if !q_tokens.is_empty() {
                    let slug_lc = slug.to_ascii_lowercase();
                    let matches_all = q_tokens.iter().all(|tok| {
                        slug_lc.contains(tok.as_str())
                            || self.replica.models.iter().any(|m| {
                                m.provider_slug() == slug
                                    && m.family.to_ascii_lowercase().contains(tok.as_str())
                            })
                    });
                    if !matches_all {
                        return None;
                    }
                }
                Some((slug, count, hidden))
            })
            .collect();
        let prov_order = self.view.ui_config.model_effort.provider_order.as_deref();
        entries.sort_by(|(a, _, _), (b, _, _)| {
            if let Some(order) = prov_order {
                let ia = self.provider_order_index(order, a);
                let ib = self.provider_order_index(order, b);
                if ia != ib {
                    return ia.cmp(&ib);
                }
            }
            match (a == "antigravity", b == "antigravity") {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => {
                    let ra = ranks.get(a).copied().unwrap_or(5);
                    let rb = ranks.get(b).copied().unwrap_or(5);
                    ra.cmp(&rb).then_with(|| a.cmp(b))
                }
            }
        });
        entries
    }

    pub fn visible_models(&self) -> Vec<PickerRow> {
        match &self.modal {
            AppModal::ModelPicker(mp) => self.visible_models_with(&mp.query, mp.config_mode),
            _ => self.visible_models_with("", false),
        }
    }

    pub fn visible_models_with(&self, query: &str, config_mode: bool) -> Vec<PickerRow> {
        let filtered: Vec<ModelEntry> = self
            .replica
            .models
            .iter()
            .filter(|m| matches_model_query(m, query))
            .cloned()
            .collect();
        let groups =
            group_models_by_provider(&filtered, &self.view.ui_config.model_effort, config_mode);
        let mut rows = Vec::new();
        for g in groups {
            for m in g.models {
                let pinned = self.is_model_pinned(&m);
                rows.push(PickerRow::Model {
                    model: m,
                    section: g.provider.clone(),
                    pinned,
                });
            }
        }
        rows
    }

    pub fn canonical_used_row_summary(&self, idx: usize) -> (&'static str, u32, u32, Vec<String>) {
        let cat = CANONICAL_USED_CATEGORIES
            .get(idx)
            .copied()
            .unwrap_or("files");
        let Some(detail) = self
            .replica
            .active_detail
            .as_ref()
            .filter(|d| Some(&d.summary.id) == self.view.viewed_session_id.as_ref())
        else {
            return (cat, 0, 0, Vec::new());
        };
        let margin = &detail.full_margin;
        let mut count = 0u32;
        let mut agent_count = 0u32;
        let mut new_items = Vec::new();
        for key in canonical_used_source_keys(cat) {
            let det_cnt = margin.used_details.get(*key).map(|d| d.count).unwrap_or(0);
            let raw_cnt = margin.used_counts.get(*key).copied().unwrap_or(0);
            count = count.saturating_add(det_cnt.max(raw_cnt));
            if let Some(det) = margin.used_details.get(*key) {
                agent_count = agent_count.saturating_add(det.agent_count);
            }
            if let Some(items) = margin.used_new_items.get(*key) {
                for it in items {
                    if !new_items.contains(it) {
                        new_items.push(it.clone());
                    }
                }
            }
        }
        (cat, count, agent_count, new_items)
    }

    pub fn visible_used_indices(&self) -> Vec<usize> {
        (0..CANONICAL_USED_CATEGORIES.len())
            .filter(|&idx| self.canonical_used_row_summary(idx).1 > 0)
            .collect()
    }

    pub fn active_used_items(&self, cat_idx: usize) -> Vec<(String, String)> {
        let Some(detail) = self
            .replica
            .active_detail
            .as_ref()
            .filter(|d| Some(&d.summary.id) == self.view.viewed_session_id.as_ref())
        else {
            return Vec::new();
        };
        let cat = CANONICAL_USED_CATEGORIES
            .get(cat_idx)
            .copied()
            .unwrap_or("files");
        let mut out = Vec::new();
        for key in canonical_used_source_keys(cat) {
            if let Some(ud) = detail.full_margin.used_details.get(*key) {
                for it in &ud.items {
                    let path = it.paste_path.clone().unwrap_or_else(|| it.name.clone());
                    let pair = (it.name.clone(), path);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
        }
        out
    }

    pub fn build_switcher_items(&self) -> Vec<DisplaySwitcherItem> {
        let mode = parse_switcher_query(&self.view.switcher.query);
        match mode {
            SwitcherMode::FolderWorktree { path_query } => {
                let parsed = parse_folder_input(&path_query);
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.as_str())
                    .unwrap_or(self.view.default_cwd.as_str());
                let candidates = fallback_folder_candidates(
                    base_cwd,
                    &self.replica.sessions,
                    self.view.home_dir.as_deref(),
                );
                let filtered = filter_folder_candidates_local(&candidates, &path_query);
                let mut out: Vec<DisplaySwitcherItem> = filtered
                    .into_iter()
                    .map(|c| DisplaySwitcherItem::CreateWorktree {
                        cwd: c.cwd,
                        slug: parsed.worktree_slug.clone(),
                    })
                    .collect();
                if out.is_empty() {
                    let cwd = expand_folder_query_path(
                        parsed.path_query.trim(),
                        base_cwd,
                        self.view.home_dir.as_deref(),
                    )
                    .display()
                    .to_string();
                    out.push(DisplaySwitcherItem::CreateWorktree {
                        cwd,
                        slug: parsed.worktree_slug,
                    });
                }
                out
            }
            SwitcherMode::WebChats { query } => {
                let needle = query.trim().to_ascii_lowercase();
                self.replica
                    .web_chats
                    .iter()
                    .filter(|w| needle.is_empty() || w.title.to_ascii_lowercase().contains(&needle))
                    .cloned()
                    .map(DisplaySwitcherItem::WebChat)
                    .collect()
            }
            SwitcherMode::ActionCommand { cmd } => {
                let needle = cmd.trim().to_ascii_lowercase();
                let actions = [
                    ("new", "New session in current folder"),
                    ("folder", "Pick a project folder for a new session"),
                    ("btw", "Toggle /btw side-chat dock"),
                    ("model", "Open quota-aware Model Picker"),
                    ("triage", "Open Triage DAG editor"),
                    ("inbox", "Open persistent Toast Inbox"),
                    ("keys", "Open keymap help overlay"),
                    ("lock", "Toggle session model lock"),
                    ("archive", "Soft-archive active session (8s Undo)"),
                    ("quit", "Quit agy-tui client"),
                ];
                actions
                    .into_iter()
                    .filter(|(id, label)| {
                        needle.is_empty()
                            || id.contains(&needle)
                            || label.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|(id, label)| DisplaySwitcherItem::ActionCmd { id, label })
                    .collect()
            }
            SwitcherMode::Sessions { .. } | SwitcherMode::StatusFilter { .. } => {
                let (rows, hidden_empty) = self.view.switcher.visible_rows();
                let mut out: Vec<DisplaySwitcherItem> = rows
                    .iter()
                    .map(|r| {
                        let sid = SessionId::from(r.session_id.as_str());
                        DisplaySwitcherItem::Session {
                            row: r.clone(),
                            summary: self.replica.sessions.get(&sid).cloned().map(Box::new),
                        }
                    })
                    .collect();
                let has_inactive_empty = self.replica.sessions.values().any(|s| {
                    s.lifecycle.is_active()
                        && self.view.viewed_session_id.as_ref() != Some(&s.id)
                        && should_auto_reap_on_switch_away(s)
                });
                if hidden_empty > 0 || (self.view.switcher.empty_expanded && has_inactive_empty) {
                    out.push(DisplaySwitcherItem::HiddenEmptyToggle {
                        count: hidden_empty,
                        expanded: self.view.switcher.empty_expanded,
                    });
                }
                out
            }
        }
    }

    pub fn open_switcher(&mut self, seed: &str, now_ms: u64) {
        self.view.visual_select.clear();
        self.view.switcher.active_session_id = self
            .view
            .viewed_session_id
            .as_ref()
            .map(|id| id.0.clone());
        let all = self.replica.all_sessions_sorted();
        self.view.switcher.open_with_seed(seed, &all, now_ms);
        self.view.frozen_slots.freeze(now_ms);
        self.modal = AppModal::SessionSwitcher {
            search_mode: !seed.is_empty(),
            notice: None,
            entered_web_from_sessions: false,
            web_chat_target_cwd: None,
            last_click: None,
        };
    }

    pub fn open_folder_picker(
        &mut self,
        started_in_folder_mode: bool,
        return_to_web_chat: bool,
        _now_ms: u64,
    ) -> Vec<HubCommand> {
        self.view.visual_select.clear();
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.view.default_cwd.clone());
        let candidates = fallback_folder_candidates(
            &cur_cwd,
            &self.replica.sessions,
            self.view.home_dir.as_deref(),
        );
        self.modal = AppModal::FolderPicker(FolderPickerState {
            filtered: candidates.clone(),
            candidates,
            query: String::new(),
            selected_idx: 0,
            started_in_folder_mode,
            return_to_web_chat,
            last_click: None,
        });
        vec![HubCommand::FetchFolders {
            query: None,
            cwd: Some(cur_cwd),
        }]
    }

    pub fn open_model_picker(&mut self) {
        self.view.visual_select.clear();
        let mut mp = ModelPickerState::default();
        if let Some((desired, active_model_id)) = self
            .active_summary()
            .map(|a| (a.desired_effort, a.model_id.clone()))
        {
            mp.preview_effort = desired;
            let rows = self.visible_models_with("", false);
            if let Some(idx) = rows.iter().position(|r| {
                matches!(r, PickerRow::Model { model, .. } if model.id == active_model_id)
            }) {
                mp.selected_idx = idx;
            }
        }
        self.modal = AppModal::ModelPicker(mp);
    }

    fn triage_editor_candidates(
        &self,
        session_id: &SessionId,
        current_waiting_on: &BTreeSet<SessionId>,
    ) -> Vec<(SessionId, String)> {
        self.replica
            .sessions
            .values()
            .filter(|s| {
                s.id != *session_id
                    && (current_waiting_on.contains(&s.id)
                        || (s.lifecycle.is_active()
                            && !matches!(s.phase, SessionPhase::Failed | SessionPhase::Aborted)))
            })
            .map(|s| (s.id.clone(), s.title.clone()))
            .collect()
    }

    pub fn open_triage_editor(&mut self, session_id: SessionId) {
        self.open_triage_editor_with_field(session_id, TriageEditorField::Parked);
    }

    pub fn open_triage_editor_with_field(
        &mut self,
        session_id: SessionId,
        active_field: TriageEditorField,
    ) {
        self.last_triage_editor_focus = None;
        let Some(summary) = self
            .replica
            .sessions
            .get(&session_id)
            .filter(|s| s.lifecycle.is_active())
            .cloned()
        else {
            return;
        };
        let candidates = self.triage_editor_candidates(&session_id, &summary.triage.waiting_on);
        let cluster_editor =
            TextEditor::with_text(summary.triage.cluster.clone().unwrap_or_default());
        self.modal = AppModal::TriageEditor(TriageEditorState {
            session_id,
            expected_triage_rev: summary.triage.rev,
            parked: summary.lifecycle.is_parked(),
            cluster_editor,
            waiting_on: summary.triage.waiting_on.clone(),
            candidate_sessions: candidates,
            waiting_cursor_idx: 0,
            active_field,
            error_notice: None,
        });
    }

    pub fn clear_triage_editor_focus(&mut self, session_id: &SessionId) {
        if self
            .last_triage_editor_focus
            .as_ref()
            .is_some_and(|(id, _, _)| id == session_id)
        {
            self.last_triage_editor_focus = None;
        }
    }

    pub fn on_patch_triage_error(
        &mut self,
        session_id: &SessionId,
        req: &PatchTriageRequest,
        latest: Option<SessionSummaryLite>,
        error_message: String,
        now_ms: u64,
    ) {
        let saved_focus = self
            .last_triage_editor_focus
            .take()
            .filter(|(id, _, _)| id == session_id)
            .map(|(_, field, cursor)| (field, cursor));
        if let Some(summary) = latest {
            self.replica.update_summary(summary);
            self.sync_frozen_slots(now_ms);
        }
        let is_full_editor_submit =
            req.parked.is_some() && req.cluster.is_some() && req.waiting_on.is_some();
        if is_full_editor_submit
            && !self.modal.is_open()
            && let Some(summary) = self
                .replica
                .sessions
                .get(session_id)
                .filter(|s| s.lifecycle.is_active())
                .cloned()
        {
            let draft_waiting = req
                .waiting_on
                .clone()
                .unwrap_or_else(|| summary.triage.waiting_on.clone());
            let candidates = self.triage_editor_candidates(session_id, &draft_waiting);
            let cluster_text = match &req.cluster {
                Some(Some(c)) => c.clone(),
                Some(None) => String::new(),
                None => summary.triage.cluster.clone().unwrap_or_default(),
            };
            let (active_field, raw_cursor) =
                saved_focus.unwrap_or((TriageEditorField::Parked, 0));
            let waiting_cursor_idx = if candidates.is_empty() {
                0
            } else {
                raw_cursor.min(candidates.len() - 1)
            };
            self.modal = AppModal::TriageEditor(TriageEditorState {
                session_id: session_id.clone(),
                expected_triage_rev: summary.triage.rev,
                parked: req.parked.unwrap_or_else(|| summary.lifecycle.is_parked()),
                cluster_editor: TextEditor::with_text(cluster_text),
                waiting_on: draft_waiting,
                candidate_sessions: candidates,
                waiting_cursor_idx,
                active_field,
                error_notice: Some(error_message),
            });
            return;
        }
        self.view.status_banner = Some(format!("Error: {error_message}"));
    }

    fn open_elicitation_modal(&mut self, req: &agy_protocol::session::ElicitationRequest) {
        let mut values = BTreeMap::new();
        for field in &req.fields {
            match &field.kind {
                ElicitFieldKind::Boolean => {
                    values.insert(field.name.clone(), serde_json::Value::Bool(false));
                }
                ElicitFieldKind::Enum { options, multi } => {
                    let v = if *multi {
                        serde_json::Value::Array(Vec::new())
                    } else {
                        options
                            .first()
                            .cloned()
                            .map(serde_json::Value::String)
                            .unwrap_or(serde_json::Value::Null)
                    };
                    values.insert(field.name.clone(), v);
                }
                ElicitFieldKind::Text { .. } => {
                    values.insert(
                        field.name.clone(),
                        serde_json::Value::String(String::new()),
                    );
                }
                ElicitFieldKind::Number => {}
            }
        }
        let mut text_editor = TextEditor::new();
        if let Some(first_field) = req.fields.first()
            && let Some(serde_json::Value::String(s)) = values.get(&first_field.name)
        {
            text_editor.set_text(s.clone());
        }
        self.modal = AppModal::Elicitation {
            request_id: req.request_id.clone(),
            field_idx: 0,
            values,
            text_editor,
        };
    }

    fn open_rename_modal(&mut self, session_id: SessionId, current_title: String) {
        self.modal = AppModal::Rename {
            session_id,
            editor: TextEditor::with_text(current_title),
        };
    }

    fn open_confirm_delete(&mut self, session_id: SessionId, title: String, rev: u64) {
        self.modal = AppModal::ConfirmDelete {
            targets: vec![(session_id, title, rev)],
        };
    }

    fn open_confirm_delete_many(&mut self, targets: Vec<(SessionId, String, u64)>) {
        if targets.is_empty() {
            return;
        }
        self.modal = AppModal::ConfirmDelete { targets };
    }

    fn explicit_close_targets(&self, targets: Vec<SessionSummaryLite>) -> Vec<HubCommand> {
        let mut cmds = Vec::new();
        for s in targets {
            if is_blank_untitled(&s) {
                cmds.push(HubCommand::DeleteSessionCas {
                    session_id: s.id,
                    expected_rev: Some(s.rev),
                    only_if_empty: true,
                });
            } else {
                cmds.push(HubCommand::ArchiveSession(s.id));
            }
        }
        cmds
    }

    fn create_new_session_in_cwd(
        &mut self,
        cwd: String,
        auto_worktree_slug: Option<String>,
    ) -> Vec<HubCommand> {
        let model_id = self.active_summary().map(|s| s.model_id.clone());
        self.modal = AppModal::None;
        self.set_focus(FocusPane::CenterComposer);
        self.view.composer_editor.enter_insert_mode();
        self.view.status_banner = None;
        vec![HubCommand::CreateSession(CreateSessionRequest {
            cwd,
            title: None,
            auto_worktree_slug,
            parent_id: None,
            model_id,
            organizer_triage: false,
        })]
    }

    pub fn session_supports_reasoning(&self, s: &SessionSummaryLite) -> bool {
        resolve_session_supports_reasoning(
            &self.replica.models,
            &s.model_id,
            s.effective_provider_slug(),
        )
    }

    fn active_model_entry(&self, s: &SessionSummaryLite) -> Option<&ModelEntry> {
        self.replica
            .models
            .iter()
            .find(|m| m.id == s.model_id && m.provider_slug() == s.effective_provider_slug())
            .or_else(|| self.replica.models.iter().find(|m| m.id == s.model_id))
    }

    fn active_attachment_cwd(&self) -> Option<PathBuf> {
        self.active_summary()
            .map(|s| PathBuf::from(&s.cwd))
            .or_else(|| {
                (!self.view.default_cwd.is_empty()).then(|| PathBuf::from(&self.view.default_cwd))
            })
    }

    fn queue_media_attachments(&mut self, incoming: Vec<AttachmentPayload>) {
        if incoming.is_empty() {
            return;
        }
        const MAX_COUNT: usize = 4;
        const MAX_TOTAL_B64: usize = 14_000_000;
        let mut total_b64: usize = self
            .view
            .queued_attachments
            .iter()
            .map(|a| a.base64_data.len())
            .sum();
        let mut queued_any = false;
        let mut last_name = String::new();
        for att in incoming {
            if self.view.queued_attachments.len() >= MAX_COUNT {
                self.view.status_banner = Some("Error: Maximum 4 attachments queued.".to_string());
                return;
            }
            if total_b64.saturating_add(att.base64_data.len()) > MAX_TOTAL_B64 {
                self.view.status_banner =
                    Some("Error: Attachments exceed 14MB limit.".to_string());
                return;
            }
            total_b64 += att.base64_data.len();
            last_name = att.filename.clone();
            self.view.queued_attachments.push(att);
            queued_any = true;
        }
        if queued_any {
            self.view.status_banner = Some(format!(
                "Attached {last_name} ({} queued) · Press Enter to send.",
                self.view.queued_attachments.len()
            ));
        }
    }

    pub fn apply_clipboard_result(
        &mut self,
        into_btw: bool,
        media_only: bool,
        res: Result<ClipboardPaste, String>,
    ) {
        match res {
            Ok(ClipboardPaste::Media(atts)) => {
                self.queue_media_attachments(atts);
                if into_btw {
                    self.view.status_banner = Some(format!(
                        "{} (queued on main composer).",
                        self.view
                            .status_banner
                            .as_deref()
                            .unwrap_or("Attached media")
                    ));
                }
            }
            Ok(ClipboardPaste::Text(_)) if media_only => {
                self.view.status_banner =
                    Some("Error: No image found on system clipboard.".to_string());
            }
            Ok(ClipboardPaste::Text(text)) => {
                if into_btw {
                    self.view.btw_editor.push_undo();
                    self.view.btw_editor.insert_str(&text);
                } else {
                    self.view.composer_editor.push_undo();
                    self.view.composer_editor.insert_str(&text);
                }
            }
            Err(err) => {
                self.view.status_banner = Some(format!("Error: {err}"));
            }
        }
    }

    fn read_clipboard_cmd(&self, into_btw: bool, media_only: bool) -> Vec<HubCommand> {
        vec![HubCommand::ReadClipboard {
            cwd: self.active_attachment_cwd(),
            into_btw,
            media_only,
        }]
    }

    pub fn handle_paste(&mut self, raw: &str) {
        let cwd = self.active_attachment_cwd();
        let home = self.view.home_dir.clone();
        match classify_paste_in_cwd(raw, cwd.as_deref(), home.as_deref()) {
            PasteOutcome::MediaAttachments(atts) => {
                self.queue_media_attachments(atts);
            }
            PasteOutcome::Rejected(err) => {
                self.view.status_banner = Some(format!("Error: {err}"));
            }
            PasteOutcome::PlainText(text) => {
                if self.view.fullscreen_btw
                    || (self.view.focus == FocusPane::RightDock
                        && self.view.right_dock_mode == RightDockMode::Btw)
                {
                    self.view.btw_editor.push_undo();
                    self.view.btw_editor.insert_str(&text);
                } else {
                    self.view.composer_editor.push_undo();
                    self.view.composer_editor.insert_str(&text);
                }
            }
        }
    }

    pub fn scroll_by(&mut self, delta: isize, col: u16, row: u16) {
        if let AppModal::ModelPicker(ref mp) = self.modal {
            let on_provs = mp.config_mode && mp.config_tab == PickerConfigTab::Providers;
            let len = if on_provs {
                self.visible_providers().len()
            } else {
                self.visible_models().len()
            };
            if len > 0
                && let AppModal::ModelPicker(ref mut mp_mut) = self.modal
            {
                if on_provs {
                    mp_mut.provider_cursor_idx = (mp_mut.provider_cursor_idx as isize + delta)
                        .clamp(0, (len - 1) as isize)
                        as usize;
                } else {
                    mp_mut.selected_idx = (mp_mut.selected_idx as isize + delta)
                        .clamp(0, (len - 1) as isize)
                        as usize;
                }
            }
            return;
        }
        if let AppModal::Used { cursor_idx, .. } = self.modal {
            let len = self.active_used_items(cursor_idx).len();
            if len > 0
                && let AppModal::Used {
                    ref mut item_cursor_idx,
                    ..
                } = self.modal
            {
                *item_cursor_idx =
                    (*item_cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
            return;
        }

        match &mut self.modal {
            AppModal::FolderPicker(fp) => {
                let len = fp.filtered.len();
                if len > 0 {
                    fp.selected_idx =
                        (fp.selected_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                }
            }
            AppModal::SessionSwitcher { .. } => {
                let len = self.build_switcher_items().len();
                if len > 0 {
                    self.view.switcher.selected_idx = (self.view.switcher.selected_idx as isize
                        + delta)
                        .clamp(0, (len - 1) as isize)
                        as usize;
                }
            }
            AppModal::Topics { cursor_idx } => {
                let len = self
                    .replica
                    .active_detail
                    .as_ref()
                    .map(|d| d.full_margin.topics.len())
                    .unwrap_or(0);
                if len > 0 {
                    *cursor_idx =
                        (*cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                }
            }
            AppModal::ToastInbox { selected_idx } => {
                let len = self.replica.toast_inbox.len();
                if len > 0 {
                    *selected_idx =
                        (*selected_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                }
            }
            AppModal::SavedAcpSessions {
                entries,
                cursor_idx,
            } => {
                let len = entries.len();
                if len > 0 {
                    *cursor_idx =
                        (*cursor_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                }
            }
            _ => {
                let over_left = rect_contains(self.view.hit_map.pane_rects[0], col, row);
                let over_right = rect_contains(self.view.hit_map.pane_rects[2], col, row);
                if over_left {
                    if delta < 0 {
                        self.view.left_scroll =
                            self.view.left_scroll.saturating_sub(delta.unsigned_abs());
                    } else {
                        let next = self.view.left_scroll.saturating_add(delta as usize);
                        self.view.left_scroll = match self.view.last_left_max_scroll {
                            Some(max) => next.min(max),
                            None => next,
                        };
                    }
                } else if over_right {
                    let (target, max_opt) = if self.view.right_dock_mode == RightDockMode::Btw {
                        (&mut self.view.btw_scroll, self.view.last_btw_max_scroll)
                    } else {
                        (
                            &mut self.view.margin_scroll,
                            self.view.last_margin_max_scroll,
                        )
                    };
                    if delta < 0 {
                        *target = target.saturating_sub(delta.unsigned_abs());
                    } else {
                        let next = target.saturating_add(delta as usize);
                        *target = match max_opt {
                            Some(max) => next.min(max),
                            None => next,
                        };
                    }
                } else if delta < 0 {
                    self.view.scroll_offset_from_bottom = self
                        .view
                        .scroll_offset_from_bottom
                        .saturating_add(delta.unsigned_abs());
                } else {
                    self.view.scroll_offset_from_bottom = self
                        .view
                        .scroll_offset_from_bottom
                        .saturating_sub(delta as usize);
                }
            }
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<HubCommand> {
        self.handle_mouse_at(mouse, 0)
    }

    pub fn handle_mouse_at(&mut self, mouse: MouseEvent, now_ms: u64) -> Vec<HubCommand> {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.modal.is_open() {
                    match &mut self.modal {
                        AppModal::Leader { .. } => {
                            let hit = self
                                .view
                                .hit_map
                                .leader_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, ch)| *ch);
                            if let Some(ch) = hit {
                                return self.handle_leader_key(
                                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                                    now_ms,
                                );
                            }
                        }
                        AppModal::HomeDirGuard { selected_idx } => {
                            let hit = self
                                .view
                                .hit_map
                                .home_guard_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                *selected_idx = idx;
                                return self.confirm_home_dir_guard_choice(idx, now_ms);
                            }
                        }
                        AppModal::FolderPicker(fp) => {
                            let hit = self
                                .view
                                .hit_map
                                .switcher_row_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                let is_dbl = fp.last_click.is_some_and(|(pi, pt)| {
                                    pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                });
                                fp.selected_idx = idx;
                                fp.last_click = Some((idx, now_ms));
                                if is_dbl {
                                    return self.confirm_selected_folder_picker(now_ms);
                                }
                            }
                        }
                        AppModal::SessionSwitcher { last_click, .. } => {
                            let hit = self
                                .view
                                .hit_map
                                .switcher_row_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                let is_dbl = last_click.is_some_and(|(pi, pt)| {
                                    pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                });
                                self.view.switcher.selected_idx = idx;
                                *last_click = Some((idx, now_ms));
                                if is_dbl {
                                    let items = self.build_switcher_items();
                                    return self.activate_selected_switcher_item(&items, now_ms);
                                }
                            }
                        }
                        AppModal::ModelPicker(mp) => {
                            let hit = self
                                .view
                                .hit_map
                                .picker_row_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, idx)| *idx);
                            if let Some(idx) = hit {
                                let is_dbl = mp.last_click.is_some_and(|(pi, pt)| {
                                    pi == idx && now_ms > 0 && now_ms.saturating_sub(pt) <= 450
                                });
                                mp.last_click = Some((idx, now_ms));
                                if mp.config_mode && mp.config_tab == PickerConfigTab::Providers {
                                    mp.provider_cursor_idx = idx;
                                } else {
                                    mp.selected_idx = idx;
                                    let cm = mp.config_mode;
                                    if is_dbl && !cm {
                                        return self.handle_picker_key(KeyEvent::new(
                                            KeyCode::Enter,
                                            KeyModifiers::NONE,
                                        ));
                                    }
                                }
                            }
                        }
                        AppModal::TriageEditor(te) => {
                            let hit = self
                                .view
                                .hit_map
                                .triage_editor_hitboxes
                                .iter()
                                .find(|(r, _)| rect_contains(*r, col, row))
                                .map(|(_, h)| *h);
                            match hit {
                                Some(TriageEditorHit::Parked) => {
                                    te.active_field = TriageEditorField::Parked;
                                    te.parked = !te.parked;
                                    te.error_notice = None;
                                }
                                Some(TriageEditorHit::Cluster) => {
                                    te.active_field = TriageEditorField::Cluster;
                                }
                                Some(TriageEditorHit::WaitingRow(idx)) => {
                                    te.active_field = TriageEditorField::WaitingOn;
                                    if let Some((cid, _)) = te.candidate_sessions.get(idx) {
                                        te.waiting_cursor_idx = idx;
                                        if te.waiting_on.contains(cid) {
                                            te.waiting_on.remove(cid);
                                        } else {
                                            te.waiting_on.insert(cid.clone());
                                        }
                                        te.error_notice = None;
                                    }
                                }
                                None => {}
                            }
                        }
                        _ => {}
                    }
                    return Vec::new();
                }

                if self.view.leader_pinned {
                    let rail_hit = self
                        .view
                        .hit_map
                        .leader_hitboxes
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                        .map(|(_, ch)| *ch);
                    if let Some(ch) = rail_hit {
                        return self.handle_leader_key(
                            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                            now_ms,
                        );
                    }
                }

                if self
                    .view
                    .hit_map
                    .scroll_pill_rect
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.view.scroll_offset_from_bottom = 0;
                    return Vec::new();
                }
                if let Some((_, code)) = self
                    .view
                    .hit_map
                    .code_copy_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                {
                    return vec![HubCommand::CopyOsc52(code.clone())];
                }
                if let Some((_, key, def_open)) = self
                    .view
                    .hit_map
                    .details_hitboxes
                    .iter()
                    .find(|(r, _, _)| rect_contains(*r, col, row))
                    .cloned()
                {
                    self.toggle_detail(&key, def_open);
                    return Vec::new();
                }
                if let Some((_, hit)) = self
                    .view
                    .hit_map
                    .dock_tab_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .cloned()
                {
                    return match hit {
                        RightDockTabHit::Overview => {
                            self.view.right_dock_mode = RightDockMode::Margin;
                            self.set_focus(FocusPane::RightDock);
                            Vec::new()
                        }
                        RightDockTabHit::Btw => {
                            self.view.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            Vec::new()
                        }
                        RightDockTabHit::SelectBtwTab(ti) => {
                            self.view.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            if let Some(tab) = self
                                .replica
                                .active_detail
                                .as_ref()
                                .and_then(|d| d.btw_tabs.get(ti))
                                && let Some(sid) = self.view.viewed_session_id.clone()
                            {
                                return vec![HubCommand::BtwAction {
                                    session_id: sid,
                                    req: BtwActionRequest::SelectTab {
                                        tab_id: tab.id.clone(),
                                    },
                                }];
                            }
                            Vec::new()
                        }
                        RightDockTabHit::NewBtwTab => {
                            self.view.right_dock_mode = RightDockMode::Btw;
                            self.set_focus(FocusPane::RightDock);
                            self.view
                                .viewed_session_id
                                .clone()
                                .map(|sid| {
                                    vec![HubCommand::BtwAction {
                                        session_id: sid,
                                        req: BtwActionRequest::NewTab { model_id: None },
                                    }]
                                })
                                .unwrap_or_default()
                        }
                    };
                }
                if let Some(target_sid) = self
                    .view
                    .hit_map
                    .left_card_hitboxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                    .map(|(_, sid)| sid.clone())
                {
                    if let Some(idx) = self
                        .sidebar_sessions(now_ms)
                        .iter()
                        .position(|s| s.id == target_sid)
                    {
                        self.view.left_cursor_idx = idx;
                    }
                    self.set_focus(FocusPane::LeftSessions);
                    if self.replica.sessions.get(&target_sid).is_some_and(|s| {
                        s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                    }) {
                        return self.select_viewed_session(&target_sid, now_ms);
                    }
                    return Vec::new();
                }

                let pane_info = [
                    (0usize, PaneId::LeftSessions, FocusPane::LeftSessions),
                    (1usize, PaneId::CenterChat, FocusPane::CenterComposer),
                    (2usize, PaneId::RightMargin, FocusPane::RightDock),
                ]
                .into_iter()
                .find_map(|(i, id, fp)| {
                    let r = self.view.hit_map.pane_rects[i];
                    rect_contains(r, col, row).then_some((id, r, fp))
                });
                if let Some((pane_id, rect, fp)) = pane_info {
                    self.set_focus(fp);
                    if let Some(sel) = PaneDragSelection::begin(pane_id, rect, col, row) {
                        self.view.drag_selection = sel;
                    }
                }
                Vec::new()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.modal.is_open() {
                    return Vec::new();
                }
                if self.view.drag_selection.active {
                    let _ = self.view.drag_selection.update_drag(col, row);
                }
                Vec::new()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.view.drag_selection.active {
                    let _ = self.view.drag_selection.update_drag(col, row);
                    let pane_idx = match self.view.drag_selection.pane {
                        PaneId::LeftSessions => 0,
                        PaneId::CenterChat | PaneId::ModalPreview => 1,
                        PaneId::RightMargin | PaneId::BtwPane => 2,
                    };
                    let selected = self
                        .view
                        .drag_selection
                        .extract_text(&self.view.hit_map.pane_lines[pane_idx]);
                    self.view.drag_selection.active = false;
                    if !selected.is_empty() {
                        return vec![HubCommand::CopyOsc52(selected)];
                    }
                }
                Vec::new()
            }
            MouseEventKind::ScrollUp => {
                self.scroll_by(-3, col, row);
                Vec::new()
            }
            MouseEventKind::ScrollDown => {
                self.scroll_by(3, col, row);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        if self.view.bare_alt.on_key_event(&key, now_ms) {
            self.modal = if self.modal.is_leader() {
                AppModal::None
            } else {
                self.view.frozen_slots.freeze(now_ms);
                AppModal::Leader { group_filter: None }
            };
            return Vec::new();
        }
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }

        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        if ctrl && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')) {
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }

        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            if self.modal.is_open() {
                let elic_req_id = match &self.modal {
                    AppModal::Elicitation { request_id, .. } => Some(request_id.clone()),
                    _ => None,
                };
                self.modal = AppModal::None;
                self.view.visual_select.clear();
                if let Some(request_id) = elic_req_id {
                    return vec![HubCommand::ReplyElicitation {
                        request_id,
                        req: ElicitationReplyRequest {
                            action: ElicitationReplyAction::Cancel,
                            values: BTreeMap::new(),
                        },
                    }];
                }
                return Vec::new();
            }
            if self.view.fullscreen_btw {
                self.view.fullscreen_btw = false;
                return Vec::new();
            }
            if self.view.focus != FocusPane::CenterComposer {
                self.set_focus(FocusPane::CenterComposer);
                return Vec::new();
            }
            if matches!(
                self.view.composer_editor.vim_mode(),
                VimMode::VisualChar | VimMode::VisualLine
            ) {
                self.view.composer_editor.enter_normal_mode();
                return Vec::new();
            }
            if !self.view.composer_editor.is_empty() {
                self.view.composer_editor.push_undo();
                self.view.composer_editor.clear();
                self.view.composer_editor.enter_insert_mode();
                return Vec::new();
            }
            if let Some(active) = self.active_summary()
                && matches!(
                    active.phase,
                    SessionPhase::Working | SessionPhase::WaitingInput
                )
            {
                return vec![HubCommand::CancelTurn(active.id.clone())];
            }
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }

        let km = self.view.ui_config.keymaps.clone();
        if self.modal.is_open() {
            if key_matches(&key, &km.leader_mode) && self.modal.is_leader() {
                self.modal = AppModal::None;
                return Vec::new();
            }
            return match &self.modal {
                AppModal::ModelPicker(_) => {
                    if key_matches(&key, &km.model_picker) {
                        self.modal = AppModal::None;
                        return Vec::new();
                    }
                    if key_matches(&key, &km.model_lock)
                        || (alt && shift && matches!(key.code, KeyCode::Char('k' | 'K')))
                    {
                        return self.toggle_active_lock();
                    }
                    if key_matches(&key, &km.toast_allow) && !self.replica.pending_dialogs.is_empty()
                    {
                        return self.reply_newest_dialog(0);
                    }
                    if key_matches(&key, &km.toast_deny) && !self.replica.pending_dialogs.is_empty()
                    {
                        return self.reply_newest_dialog(1);
                    }
                    if key_matches(&key, &km.toast_undo) {
                        return self.trigger_newest_undo();
                    }
                    self.handle_picker_key(key)
                }
                AppModal::FolderPicker(_) => {
                    if key_matches(&key, &km.switch_sessions) || key_matches(&key, &km.open_folder)
                    {
                        self.modal = AppModal::None;
                        return Vec::new();
                    }
                    self.handle_folder_picker_key(key, now_ms)
                }
                AppModal::SessionSwitcher { .. } => {
                    if key_matches(&key, &km.switch_sessions) {
                        self.modal = AppModal::None;
                        return Vec::new();
                    }
                    if key_matches(&key, &km.open_folder) {
                        let from_web = matches!(
                            parse_switcher_query(&self.view.switcher.query),
                            SwitcherMode::WebChats { .. }
                        );
                        return self.open_folder_picker(false, from_web, now_ms);
                    }
                    if key_matches(&key, &km.web_chats) {
                        if matches!(
                            parse_switcher_query(&self.view.switcher.query),
                            SwitcherMode::WebChats { .. }
                        ) {
                            self.modal = AppModal::None;
                        } else {
                            self.open_switcher("@", now_ms);
                        }
                        return Vec::new();
                    }
                    if key_matches(&key, &km.new_session) {
                        let items = self.build_switcher_items();
                        let cwd = self
                            .selected_switcher_session(&items)
                            .and_then(|(id, _, _)| self.replica.sessions.get(&id))
                            .map(|s| s.cwd.clone())
                            .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                            .unwrap_or_else(|| self.view.default_cwd.clone());
                        return self.create_new_session_in_cwd(cwd, None);
                    }
                    if key_matches(&key, &km.close_session) {
                        return self.close_selected_switcher_sessions();
                    }
                    self.handle_switcher_key(key, now_ms)
                }
                AppModal::TriageEditor(_) => self.handle_triage_editor_key(key),
                AppModal::ToastInbox { .. } => {
                    if key_matches(&key, &km.toast_inbox) {
                        self.modal = AppModal::None;
                        return Vec::new();
                    }
                    self.handle_inbox_key(key)
                }
                AppModal::Leader { .. } => self.handle_leader_key(key, now_ms),
                AppModal::KeymapHelp => {
                    if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter) {
                        self.modal = AppModal::None;
                    }
                    Vec::new()
                }
                AppModal::Elicitation { .. } => self.handle_elicitation_key(key),
                AppModal::Topics { .. } => self.handle_topics_key(key),
                AppModal::Used { .. } => self.handle_used_key(key),
                AppModal::ConfirmDelete { .. } => self.handle_confirm_delete_key(key),
                AppModal::Rename { .. } => self.handle_rename_key(key),
                AppModal::AttachmentPreview { .. } => self.handle_attachment_preview_key(key),
                AppModal::SavedAcpSessions { .. } => self.handle_saved_sessions_key(key),
                AppModal::HomeDirGuard { .. } => self.handle_home_dir_guard_key(key, now_ms),
                AppModal::None => unreachable!(),
            };
        }

        if alt
            && matches!(key.code, KeyCode::Enter)
            && self.view.focus == FocusPane::CenterComposer
        {
            return self.submit_composer(PromptDelivery::SteerInterrupt, now_ms);
        }
        if ctrl
            && matches!(key.code, KeyCode::Char('l' | 'L'))
            && !(self.view.fullscreen_btw
                || (self.view.focus == FocusPane::RightDock
                    && self.view.right_dock_mode == RightDockMode::Btw))
        {
            self.open_model_picker();
            return Vec::new();
        }
        if ctrl && matches!(key.code, KeyCode::Char('o' | 'O')) {
            self.view.details_expanded = !self.view.details_expanded;
            self.view.details_force_collapsed = !self.view.details_expanded;
            self.view.details_overrides.clear();
            return Vec::new();
        }
        if ctrl
            && matches!(key.code, KeyCode::Char('d' | 'D'))
            && !self.view.fullscreen_btw
            && self.view.focus == FocusPane::CenterComposer
            && self.view.composer_editor.vim_mode() == VimMode::Insert
            && self.view.composer_editor.is_empty()
        {
            self.should_quit = true;
            return vec![HubCommand::Quit];
        }
        if key_matches(&key, &km.leader_mode) {
            self.view.frozen_slots.freeze(now_ms);
            self.modal = AppModal::Leader { group_filter: None };
            return Vec::new();
        }
        if key_matches(&key, &km.switch_sessions) {
            self.open_switcher("", now_ms);
            return Vec::new();
        }
        if key_matches(&key, &km.new_session) {
            let cwd = self
                .active_summary()
                .map(|s| s.cwd.clone())
                .unwrap_or_else(|| self.view.default_cwd.clone());
            return self.create_new_session_in_cwd(cwd, None);
        }
        if key_matches(&key, &km.web_chats) {
            self.open_switcher("@", now_ms);
            return Vec::new();
        }
        if key_matches(&key, &km.model_picker) {
            self.open_model_picker();
            return Vec::new();
        }
        if key_matches(&key, &km.toast_inbox) {
            self.modal = AppModal::ToastInbox { selected_idx: 0 };
            return Vec::new();
        }
        if key_matches(&key, &km.open_folder) {
            return self.open_folder_picker(true, false, now_ms);
        }
        if key_matches(&key, &km.gw_action_bar) {
            if self.is_active_session_gw() {
                return self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms);
            }
            self.modal = AppModal::KeymapHelp;
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_sessions_sidebar) {
            self.view.show_left_sidebar = !self.view.show_left_sidebar;
            if !self.view.show_left_sidebar && self.view.focus == FocusPane::LeftSessions {
                self.set_focus(FocusPane::CenterComposer);
                self.view.visual_select.clear();
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_margin_sidebar) {
            self.view.show_right_dock = !self.view.show_right_dock;
            if !self.view.show_right_dock
                && (self.view.focus == FocusPane::RightDock || self.view.fullscreen_btw)
            {
                self.set_focus(FocusPane::CenterComposer);
                self.view.fullscreen_btw = false;
            }
            return Vec::new();
        }
        if key_matches(&key, &km.focus_sessions_sidebar) {
            if self.view.show_left_sidebar && self.view.focus == FocusPane::LeftSessions {
                self.set_focus(FocusPane::CenterComposer);
            } else {
                self.view.show_left_sidebar = true;
                self.set_focus(FocusPane::LeftSessions);
                self.view.frozen_slots.freeze(now_ms);
                let live_len = self.sidebar_sessions(now_ms).len();
                if live_len > 0 && self.view.left_cursor_idx >= live_len {
                    self.view.left_cursor_idx = live_len - 1;
                }
            }
            return Vec::new();
        }
        if key_matches(&key, &km.focus_margin_sidebar) {
            if self.view.show_right_dock && self.view.focus == FocusPane::RightDock {
                self.set_focus(FocusPane::CenterComposer);
            } else {
                self.view.show_right_dock = true;
                self.set_focus(FocusPane::RightDock);
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toggle_btw) {
            self.view.show_right_dock = true;
            self.view.right_dock_mode = match self.view.right_dock_mode {
                RightDockMode::Margin => RightDockMode::Btw,
                RightDockMode::Btw => RightDockMode::Margin,
            };
            return Vec::new();
        }
        if key_matches(&key, &km.fullscreen_btw) {
            self.view.fullscreen_btw = !self.view.fullscreen_btw;
            if self.view.fullscreen_btw {
                self.view.right_dock_mode = RightDockMode::Btw;
            }
            return Vec::new();
        }
        if alt && shift && matches!(key.code, KeyCode::Char('k' | 'K')) {
            return self.toggle_active_lock();
        }
        if km.model_lock != km.prev_session && key_matches(&key, &km.model_lock) {
            return self.toggle_active_lock();
        }
        if key_matches(&key, &km.next_session) || (alt && matches!(key.code, KeyCode::Down)) {
            return self.cycle_session(1, now_ms);
        }
        if key_matches(&key, &km.prev_session) || (alt && matches!(key.code, KeyCode::Up)) {
            return self.cycle_session(-1, now_ms);
        }
        if key_matches(&key, &km.next_model) {
            return self.cycle_model(1);
        }
        if key_matches(&key, &km.prev_model) {
            return self.cycle_model(-1);
        }
        if key_matches(&key, &km.cycle_effort) {
            return self.cycle_active_effort();
        }
        if key_matches(&key, &km.close_session) {
            if let Some(active) = self.active_summary().cloned() {
                return self.explicit_close_targets(vec![active]);
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toast_allow) && !self.replica.pending_dialogs.is_empty() {
            return self.reply_newest_dialog(0);
        }
        if key_matches(&key, &km.toast_deny) && !self.replica.pending_dialogs.is_empty() {
            return self.reply_newest_dialog(1);
        }
        if key_matches(&key, &km.delete_session) {
            if !self.replica.pending_dialogs.is_empty() && km.delete_session == km.toast_deny {
                return self.reply_newest_dialog(1);
            }
            if let Some(active) = self.active_summary().cloned() {
                self.open_confirm_delete(active.id, active.title, active.rev);
            }
            return Vec::new();
        }
        if key_matches(&key, &km.toast_undo) {
            return self.trigger_newest_undo();
        }

        self.handle_workspace_key(key, now_ms)
    }

    fn handle_elicitation_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let AppModal::Elicitation {
            request_id,
            field_idx,
            values,
            text_editor,
        } = &mut self.modal
        else {
            return Vec::new();
        };
        let req_id = request_id.clone();
        let req_opt = self
            .replica
            .pending_elicitations
            .iter()
            .find(|r| r.request_id == req_id)
            .cloned();
        let field_count = req_opt.as_ref().map(|r| r.fields.len()).unwrap_or(0);

        if ctrl && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
            return vec![HubCommand::ReplyElicitation {
                request_id: req_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Decline,
                    values: BTreeMap::new(),
                },
            }];
        }

        let commit_editor = |fidx: usize,
                             vals: &mut BTreeMap<String, serde_json::Value>,
                             ed: &TextEditor| {
            let Some(ref req) = req_opt else {
                return;
            };
            let Some(field) = req.fields.get(fidx) else {
                return;
            };
            match field.kind {
                ElicitFieldKind::Text { .. } => {
                    vals.insert(
                        field.name.clone(),
                        serde_json::Value::String(ed.text.clone()),
                    );
                }
                ElicitFieldKind::Number => {
                    let raw = ed.text.trim();
                    if raw.is_empty() {
                        vals.remove(&field.name);
                    } else if let Ok(int_val) = raw.parse::<i64>() {
                        vals.insert(
                            field.name.clone(),
                            serde_json::Value::Number(serde_json::Number::from(int_val)),
                        );
                    } else {
                        let val = raw
                            .parse::<f64>()
                            .ok()
                            .and_then(serde_json::Number::from_f64)
                            .map(serde_json::Value::Number)
                            .unwrap_or_else(|| serde_json::Value::String(raw.to_string()));
                        vals.insert(field.name.clone(), val);
                    }
                }
                ElicitFieldKind::Boolean | ElicitFieldKind::Enum { .. } => {}
            }
        };

        let load_editor = |fidx: usize,
                           vals: &BTreeMap<String, serde_json::Value>,
                           ed: &mut TextEditor| {
            let Some(ref req) = req_opt else {
                ed.clear();
                return;
            };
            let Some(field) = req.fields.get(fidx) else {
                ed.clear();
                return;
            };
            let text = match vals.get(&field.name) {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            ed.set_text(text);
            if matches!(field.kind, ElicitFieldKind::Enum { multi: true, .. }) {
                ed.cursor = 0;
            }
        };

        match key.code {
            KeyCode::Esc => vec![HubCommand::ReplyElicitation {
                request_id: req_id,
                req: ElicitationReplyRequest {
                    action: ElicitationReplyAction::Cancel,
                    values: BTreeMap::new(),
                },
            }],
            KeyCode::Tab | KeyCode::Down => {
                commit_editor(*field_idx, values, text_editor);
                if field_count > 0 {
                    *field_idx = (*field_idx + 1) % field_count;
                    load_editor(*field_idx, values, text_editor);
                }
                Vec::new()
            }
            KeyCode::BackTab | KeyCode::Up => {
                commit_editor(*field_idx, values, text_editor);
                if field_count > 0 {
                    *field_idx = (*field_idx + field_count - 1) % field_count;
                    load_editor(*field_idx, values, text_editor);
                }
                Vec::new()
            }
            KeyCode::Enter => {
                commit_editor(*field_idx, values, text_editor);
                vec![HubCommand::ReplyElicitation {
                    request_id: req_id,
                    req: ElicitationReplyRequest {
                        action: ElicitationReplyAction::Accept,
                        values: values.clone(),
                    },
                }]
            }
            KeyCode::Char(' ') => {
                if let Some(field) = req_opt.as_ref().and_then(|r| r.fields.get(*field_idx)) {
                    match &field.kind {
                        ElicitFieldKind::Boolean => {
                            let cur = values
                                .get(&field.name)
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false);
                            values.insert(field.name.clone(), serde_json::Value::Bool(!cur));
                            return Vec::new();
                        }
                        ElicitFieldKind::Enum { options, multi } if !options.is_empty() => {
                            if *multi {
                                let opt_idx = text_editor.cursor % options.len();
                                let target_opt = &options[opt_idx];
                                let mut selected: BTreeSet<String> = values
                                    .get(&field.name)
                                    .and_then(serde_json::Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(serde_json::Value::as_str)
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if !selected.remove(target_opt) {
                                    selected.insert(target_opt.clone());
                                }
                                let ordered: Vec<serde_json::Value> = options
                                    .iter()
                                    .filter(|o| selected.contains(o.as_str()))
                                    .cloned()
                                    .map(serde_json::Value::String)
                                    .collect();
                                values
                                    .insert(field.name.clone(), serde_json::Value::Array(ordered));
                            } else {
                                let cur = values
                                    .get(&field.name)
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("");
                                let idx = options.iter().position(|o| o == cur).unwrap_or(0);
                                let next = options[(idx + 1) % options.len()].clone();
                                values.insert(field.name.clone(), serde_json::Value::String(next));
                            }
                            return Vec::new();
                        }
                        _ => {}
                    }
                }
                text_editor.insert_char(' ');
                commit_editor(*field_idx, values, text_editor);
                Vec::new()
            }
            _ => {
                if let Some(ElicitFieldKind::Enum { options, multi }) = req_opt
                    .as_ref()
                    .and_then(|r| r.fields.get(*field_idx))
                    .map(|f| &f.kind)
                    && *multi
                    && !options.is_empty()
                {
                    let field_name = req_opt.as_ref().unwrap().fields[*field_idx].name.clone();
                    match key.code {
                        KeyCode::Left | KeyCode::Char('h') => {
                            let cur = text_editor.cursor % options.len();
                            text_editor.cursor = (cur + options.len() - 1) % options.len();
                            return Vec::new();
                        }
                        KeyCode::Right | KeyCode::Char('l') => {
                            let cur = text_editor.cursor % options.len();
                            text_editor.cursor = (cur + 1) % options.len();
                            return Vec::new();
                        }
                        KeyCode::Char(ch @ '1'..='9') if !ctrl => {
                            let idx = usize::from((ch as u8) - b'1');
                            if let Some(target_opt) = options.get(idx) {
                                text_editor.cursor = idx;
                                let mut selected: BTreeSet<String> = values
                                    .get(&field_name)
                                    .and_then(serde_json::Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(serde_json::Value::as_str)
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if !selected.remove(target_opt) {
                                    selected.insert(target_opt.clone());
                                }
                                let ordered: Vec<serde_json::Value> = options
                                    .iter()
                                    .filter(|o| selected.contains(o.as_str()))
                                    .cloned()
                                    .map(serde_json::Value::String)
                                    .collect();
                                values.insert(field_name, serde_json::Value::Array(ordered));
                            }
                            return Vec::new();
                        }
                        _ => return Vec::new(),
                    }
                }
                if apply_readline_key(text_editor, key, self.view.kitty_enhanced) {
                    commit_editor(*field_idx, values, text_editor);
                    return Vec::new();
                }
                if let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    text_editor.insert_char(ch);
                    commit_editor(*field_idx, values, text_editor);
                }
                Vec::new()
            }
        }
    }

    fn handle_topics_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self
            .replica
            .active_detail
            .as_ref()
            .map(|d| d.full_margin.topics.len())
            .unwrap_or(0);
        let AppModal::Topics { cursor_idx } = &mut self.modal else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.modal = AppModal::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    *cursor_idx = (*cursor_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                *cursor_idx = cursor_idx.saturating_sub(1);
            }
            KeyCode::Char('g') => {
                *cursor_idx = 0;
            }
            KeyCode::Char('G') => {
                *cursor_idx = len.saturating_sub(1);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_used_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let cat_idx = match self.modal {
            AppModal::Used { cursor_idx, .. } => cursor_idx,
            _ => return Vec::new(),
        };
        let items = self.active_used_items(cat_idx);
        let len = items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = AppModal::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = &mut self.modal
                    && len > 0
                {
                    *item_cursor_idx = (*item_cursor_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = &mut self.modal
                {
                    *item_cursor_idx = item_cursor_idx.saturating_sub(1);
                }
            }
            KeyCode::Char('g') => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = &mut self.modal
                {
                    *item_cursor_idx = 0;
                }
            }
            KeyCode::Char('G') => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = &mut self.modal
                {
                    *item_cursor_idx = len.saturating_sub(1);
                }
            }
            KeyCode::Char('y') => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = self.modal
                {
                    let idx = item_cursor_idx.min(len.saturating_sub(1));
                    if let Some((_, raw_path)) = items.get(idx) {
                        let cwd = self
                            .active_summary()
                            .map(|s| s.cwd.as_str())
                            .unwrap_or(self.view.default_cwd.as_str());
                        return vec![HubCommand::CopyOsc52(format_paste_path(raw_path, cwd))];
                    }
                }
            }
            KeyCode::Char('@') | KeyCode::Enter => {
                if let AppModal::Used {
                    item_cursor_idx, ..
                } = self.modal
                {
                    let idx = item_cursor_idx.min(len.saturating_sub(1));
                    if let Some((_, raw_path)) = items.get(idx) {
                        let cwd = self
                            .active_summary()
                            .map(|s| s.cwd.as_str())
                            .unwrap_or(self.view.default_cwd.as_str());
                        let rel = format_paste_path(raw_path, cwd);
                        self.view.composer_editor.push_undo();
                        self.view.composer_editor.insert_str(&format!("@{rel} "));
                    }
                }
                self.modal = AppModal::None;
                self.set_focus(FocusPane::CenterComposer);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_confirm_delete_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let targets = match std::mem::replace(&mut self.modal, AppModal::None) {
                    AppModal::ConfirmDelete { targets } => targets,
                    _ => Vec::new(),
                };
                let viewed = self.view.viewed_session_id.clone();
                let mut rest = Vec::new();
                let mut last_viewed = Vec::new();
                for (sid, _, rev) in targets {
                    if self.replica.sessions.contains_key(&sid) {
                        let cmd = HubCommand::DeleteSessionCas {
                            session_id: sid.clone(),
                            expected_rev: Some(rev),
                            only_if_empty: false,
                        };
                        if viewed.as_ref() == Some(&sid) {
                            last_viewed.push(cmd);
                        } else {
                            rest.push(cmd);
                        }
                    }
                }
                rest.extend(last_viewed);
                rest
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.modal = AppModal::None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_rename_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Enter => {
                let AppModal::Rename { session_id, editor } =
                    std::mem::replace(&mut self.modal, AppModal::None)
                else {
                    return Vec::new();
                };
                let title = editor.text.trim().to_string();
                if !title.is_empty() {
                    return vec![HubCommand::RenameSession { session_id, title }];
                }
                Vec::new()
            }
            _ => {
                if let AppModal::Rename { editor, .. } = &mut self.modal
                    && !apply_readline_key(editor, key, self.view.kitty_enhanced)
                    && let KeyCode::Char(ch) = key.code
                    && !ctrl
                {
                    editor.insert_char(ch);
                }
                Vec::new()
            }
        }
    }

    fn handle_attachment_preview_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.view.queued_attachments.len();
        let AppModal::AttachmentPreview { idx } = &mut self.modal else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.modal = AppModal::None;
            }
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Right => {
                if len > 0 {
                    *idx = (*idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up | KeyCode::Left => {
                *idx = idx.saturating_sub(1);
            }
            _ => {}
        }
        Vec::new()
    }

    fn handle_saved_sessions_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let AppModal::SavedAcpSessions {
            entries,
            cursor_idx,
        } = &mut self.modal
        else {
            return Vec::new();
        };
        let len = entries.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    *cursor_idx = (*cursor_idx + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                *cursor_idx = cursor_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Enter => {
                let idx = (*cursor_idx).min(len.saturating_sub(1));
                let entry_opt = entries.get(idx).cloned();
                self.modal = AppModal::None;
                if let Some(entry) = entry_opt {
                    return vec![HubCommand::AgyCommand(
                        AgyCommandRequest::LoadSavedSession {
                            acp_session_id: entry.acp_session_id,
                            cwd: entry.cwd,
                        },
                    )];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_home_dir_guard_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let AppModal::HomeDirGuard { selected_idx } = &mut self.modal else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Char('j' | 'J') if ctrl => {
                *selected_idx = (*selected_idx + 1).min(2);
                Vec::new()
            }
            KeyCode::Char('k' | 'K') if ctrl => {
                *selected_idx = selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                *selected_idx = (*selected_idx + 1).min(2);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                *selected_idx = selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('1') => {
                *selected_idx = 0;
                self.confirm_home_dir_guard_choice(0, now_ms)
            }
            KeyCode::Char('2') => {
                *selected_idx = 1;
                self.confirm_home_dir_guard_choice(1, now_ms)
            }
            KeyCode::Char('3') => {
                *selected_idx = 2;
                self.confirm_home_dir_guard_choice(2, now_ms)
            }
            KeyCode::Enter => {
                let c = *selected_idx;
                self.confirm_home_dir_guard_choice(c, now_ms)
            }
            _ => Vec::new(),
        }
    }

    fn confirm_home_dir_guard_choice(&mut self, choice: usize, now_ms: u64) -> Vec<HubCommand> {
        match choice {
            0 => self.open_folder_picker(true, false, now_ms),
            1 => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            _ => {
                if let Some(sid) = self.view.viewed_session_id.clone() {
                    self.view.home_guard_approved_sessions.insert(sid);
                }
                self.modal = AppModal::None;
                self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms)
            }
        }
    }

    fn handle_triage_editor_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let AppModal::TriageEditor(ref mut te) = self.modal else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                self.last_triage_editor_focus = None;
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Tab => {
                te.active_field = match te.active_field {
                    TriageEditorField::Parked => TriageEditorField::Cluster,
                    TriageEditorField::Cluster => TriageEditorField::WaitingOn,
                    TriageEditorField::WaitingOn => TriageEditorField::Parked,
                };
                Vec::new()
            }
            KeyCode::BackTab => {
                te.active_field = match te.active_field {
                    TriageEditorField::Parked => TriageEditorField::WaitingOn,
                    TriageEditorField::Cluster => TriageEditorField::Parked,
                    TriageEditorField::WaitingOn => TriageEditorField::Cluster,
                };
                Vec::new()
            }
            KeyCode::Enter => {
                let trimmed_cluster = te.cluster_editor.text.trim().to_string();
                let cluster_opt = if trimmed_cluster.is_empty() {
                    Some(None)
                } else {
                    Some(Some(trimmed_cluster))
                };
                let focus = (te.session_id.clone(), te.active_field, te.waiting_cursor_idx);
                let cmd = HubCommand::PatchTriage {
                    session_id: te.session_id.clone(),
                    req: PatchTriageRequest {
                        expected_triage_rev: te.expected_triage_rev,
                        parked: Some(te.parked),
                        cluster: cluster_opt,
                        waiting_on: Some(te.waiting_on.clone()),
                    },
                };
                self.last_triage_editor_focus = Some(focus);
                self.modal = AppModal::None;
                vec![cmd]
            }
            _ => match te.active_field {
                TriageEditorField::Parked => {
                    if matches!(key.code, KeyCode::Char(' ') | KeyCode::Char('p')) {
                        te.parked = !te.parked;
                        te.error_notice = None;
                    }
                    Vec::new()
                }
                TriageEditorField::Cluster => {
                    let prev = te.cluster_editor.text.clone();
                    if !apply_readline_key(&mut te.cluster_editor, key, self.view.kitty_enhanced)
                        && let KeyCode::Char(ch) = key.code
                        && !ctrl
                    {
                        te.cluster_editor.insert_char(ch);
                    }
                    if te.cluster_editor.text != prev {
                        te.error_notice = None;
                    }
                    Vec::new()
                }
                TriageEditorField::WaitingOn => {
                    let len = te.candidate_sessions.len();
                    match key.code {
                        KeyCode::Char('j') | KeyCode::Down if len > 0 => {
                            te.waiting_cursor_idx = (te.waiting_cursor_idx + 1).min(len - 1);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            te.waiting_cursor_idx = te.waiting_cursor_idx.saturating_sub(1);
                        }
                        KeyCode::Char(' ') => {
                            if let Some((cid, _)) = te.candidate_sessions.get(te.waiting_cursor_idx) {
                                if te.waiting_on.contains(cid) {
                                    te.waiting_on.remove(cid);
                                } else {
                                    te.waiting_on.insert(cid.clone());
                                }
                                te.error_notice = None;
                            }
                        }
                        _ => {}
                    }
                    Vec::new()
                }
            },
        }
    }

    fn handle_leader_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        self.view.frozen_slots.freeze(now_ms);
        if let AppModal::Leader { group_filter } = &mut self.modal {
            match key.code {
                KeyCode::Char('?') => {
                    self.view.leader_pinned = !self.view.leader_pinned;
                    self.modal = AppModal::None;
                    return Vec::new();
                }
                KeyCode::Tab => {
                    *group_filter = match *group_filter {
                        None => Some(1),
                        Some(1) => Some(2),
                        Some(2) => Some(3),
                        _ => None,
                    };
                    return Vec::new();
                }
                KeyCode::BackTab => {
                    *group_filter = match *group_filter {
                        None => Some(3),
                        Some(3) => Some(2),
                        Some(2) => Some(1),
                        _ => None,
                    };
                    return Vec::new();
                }
                KeyCode::Char('0') => {
                    *group_filter = None;
                    return Vec::new();
                }
                _ => {}
            }
        }

        let is_gw = self.is_active_session_gw();
        self.modal = AppModal::None;
        match key.code {
            KeyCode::Char('1') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Auto)),
                now_ms,
            ),
            KeyCode::Char('2') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Plan)),
                now_ms,
            ),
            KeyCode::Char('3') => self.dispatch_slash_command(
                SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Default)),
                now_ms,
            ),
            KeyCode::Char('s') => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            KeyCode::Char('n') => {
                let cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            KeyCode::Char('r') if is_gw => {
                self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms)
            }
            KeyCode::Char('t') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Status), now_ms)
                } else {
                    if let Some(sid) = self.view.viewed_session_id.clone() {
                        self.open_triage_editor(sid);
                    }
                    Vec::new()
                }
            }
            KeyCode::Char('e') if is_gw => {
                self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Save), now_ms)
            }
            KeyCode::Char('w') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Chats), now_ms)
                } else {
                    self.open_switcher("@", now_ms);
                    Vec::new()
                }
            }
            KeyCode::Char('o') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::OpenActive), now_ms)
                } else {
                    self.open_folder_picker(true, false, now_ms)
                }
            }
            KeyCode::Char('g') => {
                if is_gw {
                    self.dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Config), now_ms)
                } else {
                    self.modal = AppModal::KeymapHelp;
                    Vec::new()
                }
            }
            KeyCode::Char('p') => {
                self.open_model_picker();
                Vec::new()
            }
            KeyCode::Char('i') => {
                self.modal = AppModal::ToastInbox { selected_idx: 0 };
                Vec::new()
            }
            KeyCode::Char('j') => self.cycle_session(1, now_ms),
            KeyCode::Char('k') => self.cycle_session(-1, now_ms),
            KeyCode::Char('K') => {
                self.modal = AppModal::KeymapHelp;
                Vec::new()
            }
            KeyCode::Char('L') => self.toggle_active_lock(),
            KeyCode::Char(']') => self.cycle_model(1),
            KeyCode::Char('[') => self.cycle_model(-1),
            KeyCode::Char('m') => self.cycle_active_effort(),
            KeyCode::Char(',') => {
                self.view.show_left_sidebar = !self.view.show_left_sidebar;
                if !self.view.show_left_sidebar && self.view.focus == FocusPane::LeftSessions {
                    self.set_focus(FocusPane::CenterComposer);
                    self.view.visual_select.clear();
                }
                Vec::new()
            }
            KeyCode::Char('.') => {
                self.view.show_right_dock = !self.view.show_right_dock;
                if !self.view.show_right_dock
                    && (self.view.focus == FocusPane::RightDock || self.view.fullscreen_btw)
                {
                    self.set_focus(FocusPane::CenterComposer);
                    self.view.fullscreen_btw = false;
                }
                Vec::new()
            }
            KeyCode::Char('h') => {
                self.view.show_left_sidebar = true;
                self.set_focus(FocusPane::LeftSessions);
                Vec::new()
            }
            KeyCode::Char('l') => {
                self.view.show_right_dock = true;
                self.set_focus(FocusPane::RightDock);
                Vec::new()
            }
            KeyCode::Char('b') => {
                self.view.show_right_dock = true;
                self.view.right_dock_mode = match self.view.right_dock_mode {
                    RightDockMode::Margin => RightDockMode::Btw,
                    RightDockMode::Btw => RightDockMode::Margin,
                };
                Vec::new()
            }
            KeyCode::Char('f') => {
                self.view.fullscreen_btw = !self.view.fullscreen_btw;
                if self.view.fullscreen_btw {
                    self.view.right_dock_mode = RightDockMode::Btw;
                }
                Vec::new()
            }
            KeyCode::Char('x') => {
                if let Some(active) = self.active_summary().cloned() {
                    self.explicit_close_targets(vec![active])
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char('y') => {
                self.dispatch_slash_command(SlashCommand::Clip(ClipTarget::LastReply), now_ms)
            }
            KeyCode::Char('v') => self.dispatch_slash_command(SlashCommand::View(None), now_ms),
            KeyCode::Char('a') => {
                if !self.replica.pending_dialogs.is_empty() {
                    self.reply_newest_dialog(0)
                } else {
                    self.set_focus(FocusPane::CenterComposer);
                    self.view.composer_editor.set_text("/attach ".to_string());
                    self.view.composer_editor.cursor = self.view.composer_editor.text.len();
                    self.view.composer_editor.enter_insert_mode();
                    Vec::new()
                }
            }
            KeyCode::Char('d') => {
                if !self.replica.pending_dialogs.is_empty() {
                    return self.reply_newest_dialog(1);
                }
                if let Some(active) = self.active_summary().cloned() {
                    self.open_confirm_delete(active.id, active.title, active.rev);
                }
                Vec::new()
            }
            KeyCode::Char('z') => self.trigger_newest_undo(),
            KeyCode::Char('q') => {
                self.should_quit = true;
                vec![HubCommand::Quit]
            }
            _ => Vec::new(),
        }
    }

    fn selected_switcher_session(
        &self,
        items: &[DisplaySwitcherItem],
    ) -> Option<(SessionId, String, u64)> {
        let idx = self
            .view
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        match items.get(idx)? {
            DisplaySwitcherItem::Session { row, summary } if !row.tombstoned => {
                let sid = SessionId::from(row.session_id.as_str());
                let (title, rev) = summary
                    .as_ref()
                    .map(|s| (s.title.clone(), s.rev))
                    .unwrap_or_default();
                Some((sid, title, rev))
            }
            _ => None,
        }
    }

    fn selected_switcher_targets(
        &mut self,
        items: &[DisplaySwitcherItem],
    ) -> Vec<(SessionId, String, u64)> {
        let idx = self
            .view
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        if self.view.visual_select.is_active() {
            let keys: Vec<String> = items
                .iter()
                .map(|it| match it {
                    DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                        row.session_id.clone()
                    }
                    _ => String::new(),
                })
                .collect();
            let indices = self.view.visual_select.resolve_indices(&keys, idx);
            let mut out = Vec::new();
            for i in indices {
                if let Some(DisplaySwitcherItem::Session { row, summary }) = items.get(i)
                    && !row.tombstoned
                {
                    let sid = SessionId::from(row.session_id.as_str());
                    let (title, rev) = summary
                        .as_ref()
                        .map(|s| (s.title.clone(), s.rev))
                        .unwrap_or_default();
                    out.push((sid, title, rev));
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.selected_switcher_session(items).into_iter().collect()
    }

    fn close_selected_switcher_sessions(&mut self) -> Vec<HubCommand> {
        let items = self.build_switcher_items();
        let targets = self.selected_switcher_targets(&items);
        self.view.visual_select.clear();
        let summaries: Vec<SessionSummaryLite> = targets
            .into_iter()
            .filter_map(|(sid, _, _)| self.replica.sessions.get(&sid).cloned())
            .collect();
        self.explicit_close_targets(summaries)
    }

    fn confirm_selected_folder_picker(&mut self, now_ms: u64) -> Vec<HubCommand> {
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.view.default_cwd.clone());
        let AppModal::FolderPicker(ref fp) = self.modal else {
            return Vec::new();
        };
        let query = fp.query.clone();
        let sel_cand = fp.filtered.get(fp.selected_idx).cloned();
        let return_to_web = fp.return_to_web_chat;

        let parsed = parse_folder_input(&query);
        let raw_trimmed = parsed.path_query.trim();
        let exact_typed = if raw_trimmed.is_empty() {
            None
        } else {
            let exp =
                expand_folder_query_path(raw_trimmed, &cur_cwd, self.view.home_dir.as_deref());
            exp.is_dir().then(|| exp.display().to_string())
        };
        let resolved_cwd = sel_cand
            .map(|c| c.cwd)
            .or(exact_typed)
            .unwrap_or_else(|| {
                if raw_trimmed.is_empty() {
                    String::new()
                } else {
                    expand_folder_query_path(raw_trimmed, &cur_cwd, self.view.home_dir.as_deref())
                        .display()
                        .to_string()
                }
            });

        if resolved_cwd.is_empty() || !Path::new(&resolved_cwd).is_dir() {
            let shown = if raw_trimmed.is_empty() {
                resolved_cwd.as_str()
            } else {
                raw_trimmed
            };
            self.view.status_banner = Some(format!("Folder not found: {shown}"));
            return Vec::new();
        }

        if return_to_web {
            self.open_switcher("@", now_ms);
            if let AppModal::SessionSwitcher {
                ref mut web_chat_target_cwd,
                ..
            } = self.modal
            {
                *web_chat_target_cwd = Some(resolved_cwd);
            }
            return Vec::new();
        }

        self.stage_pending_folder_draft(normalize_clean_path(Path::new(&resolved_cwd)));
        self.create_new_session_in_cwd(resolved_cwd, parsed.worktree_slug)
    }

    fn handle_folder_picker_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cur_cwd = self
            .active_summary()
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.view.default_cwd.clone());
        let AppModal::FolderPicker(ref mut fp) = self.modal else {
            return Vec::new();
        };
        let flen = fp.filtered.len();

        match key.code {
            KeyCode::Up => {
                fp.selected_idx = fp.selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down if flen > 0 => {
                fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
                Vec::new()
            }
            KeyCode::Char('k' | 'K') if ctrl => {
                fp.selected_idx = fp.selected_idx.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('j' | 'J') if ctrl && flen > 0 => {
                fp.selected_idx = (fp.selected_idx + 1).min(flen - 1);
                Vec::new()
            }
            KeyCode::PageUp => {
                fp.selected_idx = fp.selected_idx.saturating_sub(6);
                Vec::new()
            }
            KeyCode::PageDown if flen > 0 => {
                fp.selected_idx = (fp.selected_idx + 6).min(flen - 1);
                Vec::new()
            }
            KeyCode::Tab => {
                if let Some(c) = fp.filtered.get(fp.selected_idx) {
                    let q = format!("{}/", c.display_path.trim_end_matches('/'));
                    fp.query = q.clone();
                    fp.selected_idx = 0;
                    fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
                    return vec![HubCommand::FetchFolders {
                        query: Some(q),
                        cwd: Some(cur_cwd),
                    }];
                }
                Vec::new()
            }
            KeyCode::Enter => self.confirm_selected_folder_picker(now_ms),
            KeyCode::Esc => {
                if !fp.query.is_empty() {
                    fp.query.clear();
                    fp.selected_idx = 0;
                    fp.filtered = fp.candidates.clone();
                    return Vec::new();
                }
                let return_to_web = fp.return_to_web_chat;
                if return_to_web {
                    self.open_switcher("@", now_ms);
                } else {
                    self.modal = AppModal::None;
                }
                Vec::new()
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                fp.query.clear();
                fp.selected_idx = 0;
                fp.filtered = fp.candidates.clone();
                Vec::new()
            }
            KeyCode::Char('w' | 'W') if ctrl => {
                let mut ed = TextEditor::with_text(fp.query.clone());
                ed.delete_word_back();
                fp.query = ed.text;
                fp.selected_idx = 0;
                fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
                vec![HubCommand::FetchFolders {
                    query: (!fp.query.is_empty()).then(|| fp.query.clone()),
                    cwd: Some(cur_cwd),
                }]
            }
            KeyCode::Backspace => {
                if ctrl || alt {
                    let mut ed = TextEditor::with_text(fp.query.clone());
                    ed.delete_word_back();
                    fp.query = ed.text;
                } else {
                    fp.query.pop();
                }
                fp.selected_idx = 0;
                fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
                vec![HubCommand::FetchFolders {
                    query: (!fp.query.is_empty()).then(|| fp.query.clone()),
                    cwd: Some(cur_cwd),
                }]
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                fp.query.push(ch);
                fp.selected_idx = 0;
                fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
                vec![HubCommand::FetchFolders {
                    query: Some(fp.query.clone()),
                    cwd: Some(cur_cwd),
                }]
            }
            _ => Vec::new(),
        }
    }

    fn handle_switcher_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        self.view.frozen_slots.freeze(now_ms);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let items = self.build_switcher_items();
        let item_len = items.len();
        let all_sessions = self.replica.all_sessions_sorted();
        let search_mode = matches!(
            self.modal,
            AppModal::SessionSwitcher {
                search_mode: true,
                ..
            }
        );

        if matches!(key.code, KeyCode::Tab) {
            self.view.switcher.jump_repo_section(1, &all_sessions, now_ms);
            return Vec::new();
        }
        if matches!(key.code, KeyCode::BackTab) {
            self.view
                .switcher
                .jump_repo_section(-1, &all_sessions, now_ms);
            return Vec::new();
        }

        if ctrl {
            match key.code {
                KeyCode::Char('j' | 'J') => {
                    self.view.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('k' | 'K') => {
                    self.view.switcher.touch_interaction(now_ms);
                    self.view.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.view
                            .switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
                    return Vec::new();
                }
                KeyCode::Char('r' | 'R') => {
                    self.view.switcher.flush_pending(now_ms);
                    return Vec::new();
                }
                KeyCode::Char('e' | 'E') => {
                    self.view.switcher.toggle_empty_expanded(&all_sessions);
                    return Vec::new();
                }
                KeyCode::Char('w' | 'W') => {
                    if search_mode {
                        let mut ed = TextEditor::with_text(self.view.switcher.query.clone());
                        ed.delete_word_back();
                        self.view.switcher.set_query(ed.text, &all_sessions, now_ms);
                        return Vec::new();
                    }
                    return self.close_selected_switcher_sessions();
                }
                KeyCode::Char('h' | 'H') if search_mode => {
                    let mut q = self.view.switcher.query.clone();
                    if self.view.kitty_enhanced {
                        let mut ed = TextEditor::with_text(q);
                        ed.delete_word_back();
                        q = ed.text;
                    } else {
                        q.pop();
                    }
                    self.view.switcher.set_query(q, &all_sessions, now_ms);
                    return Vec::new();
                }
                KeyCode::Char('u' | 'U') => {
                    if search_mode {
                        self.view
                            .switcher
                            .set_query(String::new(), &all_sessions, now_ms);
                    } else {
                        self.view.switcher.selected_idx =
                            self.view.switcher.selected_idx.saturating_sub(10);
                    }
                    return Vec::new();
                }
                KeyCode::Char('d' | 'D') if !search_mode => {
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 10).min(item_len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('a' | 'A') if !search_mode => {
                    let session_rows: Vec<(usize, String)> = items
                        .iter()
                        .enumerate()
                        .filter_map(|(i, it)| match it {
                            DisplaySwitcherItem::Session { row, .. } if !row.tombstoned => {
                                Some((i, row.session_id.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    if let (Some((_, first_id)), Some((last_idx, _))) =
                        (session_rows.first(), session_rows.last())
                    {
                        self.view.visual_select.select_all(first_id.clone());
                        self.view.switcher.selected_idx = *last_idx;
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        if search_mode {
            match key.code {
                KeyCode::Esc => {
                    if !self.view.switcher.query.is_empty() {
                        self.view
                            .switcher
                            .set_query(String::new(), &all_sessions, now_ms);
                    }
                    if let AppModal::SessionSwitcher {
                        ref mut search_mode,
                        ..
                    } = self.modal
                    {
                        *search_mode = false;
                    }
                    Vec::new()
                }
                KeyCode::Up => {
                    self.view.switcher.touch_interaction(now_ms);
                    self.view.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.view
                            .switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
                    Vec::new()
                }
                KeyCode::Down => {
                    self.view.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.view.switcher.selected_idx =
                        self.view.switcher.selected_idx.saturating_sub(6);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 6).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    let mut q = self.view.switcher.query.clone();
                    if ctrl || alt {
                        let mut ed = TextEditor::with_text(q);
                        ed.delete_word_back();
                        q = ed.text;
                    } else {
                        q.pop();
                    }
                    self.view.switcher.set_query(q, &all_sessions, now_ms);
                    Vec::new()
                }
                KeyCode::Enter => {
                    let mode = parse_switcher_query(&self.view.switcher.query);
                    let lock_filter = match mode {
                        SwitcherMode::Sessions { ref query } => !query.trim().is_empty(),
                        SwitcherMode::StatusFilter { .. } => true,
                        _ => false,
                    };
                    if lock_filter {
                        if let AppModal::SessionSwitcher {
                            ref mut search_mode,
                            ..
                        } = self.modal
                        {
                            *search_mode = false;
                        }
                        Vec::new()
                    } else {
                        self.activate_selected_switcher_item(&items, now_ms)
                    }
                }
                KeyCode::Char(ch) if !ctrl => {
                    let mut q = self.view.switcher.query.clone();
                    q.push(ch);
                    self.view.switcher.set_query(q, &all_sessions, now_ms);
                    Vec::new()
                }
                _ => Vec::new(),
            }
        } else {
            match key.code {
                KeyCode::Esc => {
                    let entered_web = matches!(
                        self.modal,
                        AppModal::SessionSwitcher {
                            entered_web_from_sessions: true,
                            ..
                        }
                    );
                    if self.view.visual_select.is_active() {
                        self.view.visual_select.clear();
                    } else if entered_web
                        && matches!(
                            parse_switcher_query(&self.view.switcher.query),
                            SwitcherMode::WebChats { .. }
                        )
                    {
                        if let AppModal::SessionSwitcher {
                            ref mut entered_web_from_sessions,
                            ..
                        } = self.modal
                        {
                            *entered_web_from_sessions = false;
                        }
                        self.view
                            .switcher
                            .set_query(String::new(), &all_sessions, now_ms);
                    } else if !self.view.switcher.query.is_empty() {
                        self.view
                            .switcher
                            .set_query(String::new(), &all_sessions, now_ms);
                    } else if self.view.switcher.show_archived {
                        self.view.switcher.toggle_show_archived(&all_sessions);
                    } else {
                        self.modal = AppModal::None;
                    }
                    Vec::new()
                }
                KeyCode::Char('q') => {
                    self.view.visual_select.clear();
                    self.modal = AppModal::None;
                    Vec::new()
                }
                KeyCode::Char('/') => {
                    if let AppModal::SessionSwitcher {
                        ref mut search_mode,
                        ..
                    } = self.modal
                    {
                        *search_mode = true;
                    }
                    Vec::new()
                }
                KeyCode::Char('A') => {
                    self.view.visual_select.clear();
                    self.view.switcher.toggle_show_archived(&all_sessions);
                    Vec::new()
                }
                KeyCode::Char('v') => {
                    if let Some((sid, _, _)) = self.selected_switcher_session(&items) {
                        self.view.visual_select.toggle(sid.0);
                    }
                    Vec::new()
                }
                KeyCode::Char('u') => {
                    if let Some((sid, _, _)) = self.selected_switcher_session(&items)
                        && self
                            .replica
                            .sessions
                            .get(&sid)
                            .is_some_and(|s| s.lifecycle.is_archived())
                    {
                        return vec![HubCommand::UnarchiveSession(sid)];
                    }
                    self.activate_selected_switcher_item(&items, now_ms)
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.view.switcher.touch_interaction(now_ms);
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 1).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.view.switcher.touch_interaction(now_ms);
                    self.view.switcher.selected_idx = if item_len == 0 {
                        0
                    } else {
                        self.view
                            .switcher
                            .selected_idx
                            .min(item_len - 1)
                            .saturating_sub(1)
                    };
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if item_len > 0 {
                        self.view.switcher.selected_idx =
                            (self.view.switcher.selected_idx + 6).min(item_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.view.switcher.selected_idx =
                        self.view.switcher.selected_idx.saturating_sub(6);
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    self.view.switcher.selected_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    self.view.switcher.selected_idx = item_len.saturating_sub(1);
                    Vec::new()
                }
                KeyCode::Char('p') => {
                    self.view.switcher.preview_expanded_narrow =
                        !self.view.switcher.preview_expanded_narrow;
                    Vec::new()
                }
                KeyCode::Char('o' | 'O') => {
                    let from_web = matches!(
                        parse_switcher_query(&self.view.switcher.query),
                        SwitcherMode::WebChats { .. }
                    );
                    self.open_folder_picker(false, from_web, now_ms)
                }
                KeyCode::Char('w' | 'W') => {
                    self.view.visual_select.clear();
                    if let AppModal::SessionSwitcher {
                        ref mut entered_web_from_sessions,
                        ref mut notice,
                        ..
                    } = self.modal
                    {
                        *entered_web_from_sessions = true;
                        *notice = None;
                    }
                    self.view
                        .switcher
                        .set_query("@".to_string(), &all_sessions, now_ms);
                    Vec::new()
                }
                KeyCode::Char('n' | 'N') => {
                    let cwd = self
                        .selected_switcher_session(&items)
                        .and_then(|(id, _, _)| self.replica.sessions.get(&id))
                        .map(|s| s.cwd.clone())
                        .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                        .unwrap_or_else(|| self.view.default_cwd.clone());
                    self.create_new_session_in_cwd(cwd, None)
                }
                KeyCode::Char('f') => {
                    let parent_id = self
                        .selected_switcher_session(&items)
                        .map(|(id, _, _)| id.0)
                        .or_else(|| self.view.viewed_session_id.as_ref().map(|id| id.0.clone()));
                    let cwd = self
                        .active_summary()
                        .map(|s| s.cwd.clone())
                        .unwrap_or_else(|| self.view.default_cwd.clone());
                    self.modal = AppModal::None;
                    vec![HubCommand::CreateSession(CreateSessionRequest {
                        cwd,
                        title: None,
                        auto_worktree_slug: None,
                        parent_id,
                        model_id: self.active_summary().map(|s| s.model_id.clone()),
                        organizer_triage: false,
                    })]
                }
                KeyCode::Char('r' | 'R') => {
                    if matches!(
                        parse_switcher_query(&self.view.switcher.query),
                        SwitcherMode::WebChats { .. }
                    ) {
                        return self
                            .dispatch_slash_command(SlashCommand::Gw(GwCmdAction::Reload), now_ms);
                    }
                    if let Some((sid, title, _)) = self.selected_switcher_session(&items) {
                        self.open_rename_modal(sid, title);
                    }
                    Vec::new()
                }
                KeyCode::Char('t') => {
                    if let Some((sid, _, _)) = self.selected_switcher_session(&items) {
                        self.open_triage_editor(sid);
                    }
                    Vec::new()
                }
                KeyCode::Char('x' | 'X') => self.close_selected_switcher_sessions(),
                KeyCode::Char('a') => {
                    if self.view.switcher.show_archived {
                        self.activate_selected_switcher_item(&items, now_ms)
                    } else {
                        self.close_selected_switcher_sessions()
                    }
                }
                KeyCode::Char('d' | 'D') => {
                    let targets = self.selected_switcher_targets(&items);
                    self.view.visual_select.clear();
                    self.open_confirm_delete_many(targets);
                    Vec::new()
                }
                KeyCode::Enter => self.activate_selected_switcher_item(&items, now_ms),
                KeyCode::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
                    if let Some(slot) = ch.to_digit(10).map(|d| d as u16) {
                        let target_id = if self.view.frozen_slots.slot_map().contains_key(&slot) {
                            self.view.frozen_slots.resolve_slot(slot).cloned()
                        } else {
                            self.view
                                .switcher
                                .try_digit_jump(ch, &all_sessions)
                                .map(SessionId::from)
                        };
                        if let Some(target_id) = target_id
                            && self.replica.sessions.get(&target_id).is_some_and(|s| {
                                s.lifecycle.is_active()
                                    && !self.view.frozen_slots.is_tombstoned(&s.id)
                            })
                        {
                            let carried = self.take_unsent_home_draft_if_any();
                            self.view.visual_select.clear();
                            self.modal = AppModal::None;
                            let cmds = self.select_viewed_session(&target_id, now_ms);
                            self.restore_carried_draft(carried);
                            return cmds;
                        }
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
    }

    fn activate_selected_switcher_item(
        &mut self,
        items: &[DisplaySwitcherItem],
        now_ms: u64,
    ) -> Vec<HubCommand> {
        let idx = self
            .view
            .switcher
            .selected_idx
            .min(items.len().saturating_sub(1));
        let Some(selected) = items.get(idx) else {
            return Vec::new();
        };
        let web_target_cwd = match &self.modal {
            AppModal::SessionSwitcher {
                web_chat_target_cwd,
                ..
            } => web_chat_target_cwd.clone(),
            _ => None,
        };
        match selected {
            DisplaySwitcherItem::Session { row, .. } => {
                if row.tombstoned {
                    return Vec::new();
                }
                let sid = SessionId::from(row.session_id.as_str());
                let is_archived = self
                    .replica
                    .sessions
                    .get(&sid)
                    .is_some_and(|s| s.lifecycle.is_archived());
                let carried = if self.view.viewed_session_id.as_ref() != Some(&sid) {
                    self.take_unsent_home_draft_if_any()
                } else {
                    None
                };
                self.view.visual_select.clear();
                self.modal = AppModal::None;
                let mut cmds = Vec::new();
                if is_archived {
                    cmds.push(HubCommand::UnarchiveSession(sid.clone()));
                }
                cmds.extend(self.select_viewed_session(&sid, now_ms));
                self.restore_carried_draft(carried);
                cmds
            }
            DisplaySwitcherItem::CreateWorktree { cwd, slug } => {
                self.modal = AppModal::None;
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd: cwd.clone(),
                    title: None,
                    auto_worktree_slug: slug.clone(),
                    parent_id: None,
                    model_id: self.active_summary().map(|s| s.model_id.clone()),
                    organizer_triage: false,
                })]
            }
            DisplaySwitcherItem::WebChat(entry) => {
                self.modal = AppModal::None;
                let cwd = web_target_cwd
                    .or_else(|| {
                        self.active_summary()
                            .filter(|s| {
                                !is_home_dir(Path::new(&s.cwd), self.view.home_dir.as_deref())
                            })
                            .map(|s| s.cwd.clone())
                    })
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid: entry.id.clone(),
                    cwd,
                })]
            }
            DisplaySwitcherItem::ActionCmd { id, .. } => {
                self.modal = AppModal::None;
                match *id {
                    "new" => vec![HubCommand::CreateSession(CreateSessionRequest {
                        cwd: self.view.default_cwd.clone(),
                        title: None,
                        auto_worktree_slug: None,
                        parent_id: None,
                        model_id: None,
                        organizer_triage: false,
                    })],
                    "folder" => self.open_folder_picker(true, false, now_ms),
                    "btw" => {
                        self.view.right_dock_mode = match self.view.right_dock_mode {
                            RightDockMode::Margin => RightDockMode::Btw,
                            RightDockMode::Btw => RightDockMode::Margin,
                        };
                        Vec::new()
                    }
                    "model" => {
                        self.open_model_picker();
                        Vec::new()
                    }
                    "triage" => {
                        if let Some(sid) = self.view.viewed_session_id.clone() {
                            self.open_triage_editor(sid);
                        }
                        Vec::new()
                    }
                    "inbox" => {
                        self.modal = AppModal::ToastInbox { selected_idx: 0 };
                        Vec::new()
                    }
                    "keys" => {
                        self.modal = AppModal::KeymapHelp;
                        Vec::new()
                    }
                    "lock" => self.toggle_active_lock(),
                    "archive" => self
                        .view
                        .viewed_session_id
                        .clone()
                        .map(|sid| vec![HubCommand::ArchiveSession(sid)])
                        .unwrap_or_default(),
                    "quit" => {
                        self.should_quit = true;
                        vec![HubCommand::Quit]
                    }
                    _ => Vec::new(),
                }
            }
            DisplaySwitcherItem::HiddenEmptyToggle { .. } => {
                let all = self.replica.all_sessions_sorted();
                self.view.switcher.toggle_empty_expanded(&all);
                Vec::new()
            }
        }
    }

    fn toggle_model_visibility_in_config(&mut self, model: &ModelEntry) {
        let was_hidden = self.is_model_explicitly_hidden(model);
        let was_provider_hidden = self.is_model_provider_hidden(model);
        if was_hidden {
            self.view
                .ui_config
                .model_effort
                .hidden_models
                .retain(|k| !Self::model_matches_token(model, k));
        } else if was_provider_hidden && !self.is_model_explicitly_shown(model) {
            self.view
                .ui_config
                .model_effort
                .shown_models
                .push(model.canonical_key());
        } else if was_provider_hidden && self.is_model_explicitly_shown(model) {
            self.view
                .ui_config
                .model_effort
                .shown_models
                .retain(|k| !Self::model_matches_token(model, k));
        } else {
            self.view
                .ui_config
                .model_effort
                .shown_models
                .retain(|k| !Self::model_matches_token(model, k));
            self.view
                .ui_config
                .model_effort
                .hidden_models
                .push(model.canonical_key());
        }
    }

    fn toggle_provider_visibility_in_config(&mut self, slug: &str) {
        if self.is_provider_hidden(slug) {
            self.view
                .ui_config
                .model_effort
                .hidden_providers
                .retain(|p| !p.eq_ignore_ascii_case(slug));
            if let Some(ref mut enabled) = self.view.ui_config.model_effort.enabled_providers
                && !enabled.iter().any(|p| p.eq_ignore_ascii_case(slug))
            {
                enabled.push(slug.to_string());
            }
        } else {
            self.view
                .ui_config
                .model_effort
                .hidden_providers
                .push(slug.to_string());
        }
    }

    fn reorder_models_in_picker(
        &mut self,
        rows: &[PickerRow],
        idx: usize,
        delta: isize,
    ) -> Vec<HubCommand> {
        let Some(PickerRow::Model { model, .. }) = rows.get(idx) else {
            return Vec::new();
        };
        let slug = model.provider_slug().to_string();
        let config_mode = matches!(
            self.modal,
            AppModal::ModelPicker(ModelPickerState {
                config_mode: true,
                ..
            })
        );
        let groups = group_models_by_provider(
            &self.replica.models,
            &self.view.ui_config.model_effort,
            config_mode,
        );
        let prov_keys: Vec<String> = groups
            .into_iter()
            .find(|g| g.provider.eq_ignore_ascii_case(&slug))
            .map(|g| g.models.into_iter().map(|m| m.canonical_key()).collect())
            .unwrap_or_default();

        let targets: Vec<String> = if config_mode && self.view.visual_select.is_active() {
            let row_keys: Vec<String> = rows
                .iter()
                .map(|r| {
                    let PickerRow::Model { model: m, .. } = r;
                    m.canonical_key()
                })
                .collect();
            let mut sel: Vec<String> = self
                .view
                .visual_select
                .resolve_indices(&row_keys, idx)
                .into_iter()
                .filter_map(|i| rows.get(i))
                .filter_map(|r| {
                    let PickerRow::Model { model: m, .. } = r;
                    m.provider_slug()
                        .eq_ignore_ascii_case(&slug)
                        .then(|| m.canonical_key())
                })
                .collect();
            if delta > 0 {
                sel.reverse();
            }
            if sel.is_empty() {
                vec![model.canonical_key()]
            } else {
                sel
            }
        } else {
            vec![model.canonical_key()]
        };

        let cursor_key = model.canonical_key();
        let order = self
            .view
            .ui_config
            .model_effort
            .model_order
            .get_or_insert_with(Vec::new);
        for m in &self.replica.models {
            let ck = m.canonical_key();
            if ck != m.id
                && let Some(pos) = order.iter().position(|t| t == &m.id)
            {
                order[pos] = ck;
            }
        }
        let mut moved = false;
        for t in &targets {
            if move_within_group_order(order, &prov_keys, t, delta) {
                moved = true;
            }
        }
        if moved {
            if let Some(new_idx) = self.visible_models().iter().position(|r| {
                matches!(r, PickerRow::Model { model: m, .. } if m.canonical_key() == cursor_key)
            }) && let AppModal::ModelPicker(ref mut mp) = self.modal
            {
                mp.selected_idx = new_idx;
            }
            return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
        }
        Vec::new()
    }

    fn handle_picker_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let rows = self.visible_models();
        let row_len = rows.len();

        let (search_mode, config_mode, config_tab, sel_idx, prov_idx, preview_effort) =
            match &self.modal {
                AppModal::ModelPicker(mp) => (
                    mp.search_mode,
                    mp.config_mode,
                    mp.config_tab,
                    mp.selected_idx.min(row_len.saturating_sub(1)),
                    mp.provider_cursor_idx,
                    mp.preview_effort,
                ),
                _ => return Vec::new(),
            };

        if search_mode {
            let on_provs = config_mode && config_tab == PickerConfigTab::Providers;
            let plen = if on_provs {
                self.visible_providers().len()
            } else {
                row_len
            };
            let cur = if on_provs {
                prov_idx.min(plen.saturating_sub(1))
            } else {
                sel_idx
            };
            let AppModal::ModelPicker(ref mut mp) = self.modal else {
                return Vec::new();
            };
            return match key.code {
                KeyCode::Esc => {
                    mp.search_mode = false;
                    if !mp.query.is_empty() {
                        mp.query.clear();
                        mp.selected_idx = 0;
                        mp.provider_cursor_idx = 0;
                    }
                    Vec::new()
                }
                KeyCode::Enter => {
                    mp.search_mode = false;
                    Vec::new()
                }
                KeyCode::Up => {
                    if plen > 0 {
                        let next = (cur + plen - 1) % plen;
                        if on_provs {
                            mp.provider_cursor_idx = next;
                        } else {
                            mp.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Down => {
                    if plen > 0 {
                        let next = (cur + 1) % plen;
                        if on_provs {
                            mp.provider_cursor_idx = next;
                        } else {
                            mp.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char('k' | 'K') if ctrl => {
                    if plen > 0 {
                        let next = (cur + plen - 1) % plen;
                        if on_provs {
                            mp.provider_cursor_idx = next;
                        } else {
                            mp.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char('j' | 'J') if ctrl => {
                    if plen > 0 {
                        let next = (cur + 1) % plen;
                        if on_provs {
                            mp.provider_cursor_idx = next;
                        } else {
                            mp.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    let next = cur.saturating_sub(6);
                    if on_provs {
                        mp.provider_cursor_idx = next;
                    } else {
                        mp.selected_idx = next;
                    }
                    Vec::new()
                }
                KeyCode::PageDown => {
                    if plen > 0 {
                        let next = (cur + 6).min(plen - 1);
                        if on_provs {
                            mp.provider_cursor_idx = next;
                        } else {
                            mp.selected_idx = next;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    if ctrl || alt {
                        let mut ed = TextEditor::with_text(mp.query.clone());
                        ed.delete_word_back();
                        mp.query = ed.text;
                    } else {
                        mp.query.pop();
                    }
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('h' | 'H') if ctrl => {
                    if self.view.kitty_enhanced {
                        let mut ed = TextEditor::with_text(mp.query.clone());
                        ed.delete_word_back();
                        mp.query = ed.text;
                    } else {
                        mp.query.pop();
                    }
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('w' | 'W') if ctrl => {
                    let mut ed = TextEditor::with_text(mp.query.clone());
                    ed.delete_word_back();
                    mp.query = ed.text;
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char('u' | 'U') if ctrl => {
                    mp.query.clear();
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                    Vec::new()
                }
                KeyCode::Char(ch) if !ctrl && !alt => {
                    mp.query.push(ch);
                    mp.selected_idx = 0;
                    mp.provider_cursor_idx = 0;
                    Vec::new()
                }
                _ => Vec::new(),
            };
        }

        let reorder_delta: Option<isize> =
            if key.code == KeyCode::Char('J') || ((shift || alt) && key.code == KeyCode::Down) {
                Some(1)
            } else if key.code == KeyCode::Char('K') || ((shift || alt) && key.code == KeyCode::Up)
            {
                Some(-1)
            } else {
                None
            };

        let is_nav_down = (ctrl && matches!(key.code, KeyCode::Char('j' | 'J')))
            || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('j') | KeyCode::Down));
        let is_nav_up = (ctrl && matches!(key.code, KeyCode::Char('k' | 'K')))
            || (!ctrl && !shift && !alt && matches!(key.code, KeyCode::Char('k') | KeyCode::Up));

        if config_mode {
            match key.code {
                KeyCode::Esc => {
                    if self.view.visual_select.is_active() {
                        self.view.visual_select.clear();
                        return Vec::new();
                    }
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        if !mp.query.is_empty() {
                            mp.query.clear();
                            mp.selected_idx = 0;
                            mp.provider_cursor_idx = 0;
                            return Vec::new();
                        }
                        mp.config_mode = false;
                    }
                    return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                }
                KeyCode::Char('q') if !ctrl => {
                    self.view.visual_select.clear();
                    self.modal = AppModal::None;
                    return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                }
                KeyCode::Char('/') => {
                    self.view.visual_select.clear();
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.search_mode = true;
                    }
                    return Vec::new();
                }
                KeyCode::Enter | KeyCode::Char('c') if !ctrl => {
                    self.view.visual_select.clear();
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.config_mode = false;
                    }
                    return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                }
                KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char('h')
                | KeyCode::Char('l')
                    if !ctrl =>
                {
                    self.view.visual_select.clear();
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.config_tab = match mp.config_tab {
                            PickerConfigTab::Models => PickerConfigTab::Providers,
                            PickerConfigTab::Providers => PickerConfigTab::Models,
                        };
                    }
                    return Vec::new();
                }
                KeyCode::Char('H') => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.show_hidden_providers = !mp.show_hidden_providers;
                    }
                    return Vec::new();
                }
                _ => {}
            }

            if config_tab == PickerConfigTab::Providers {
                let provs = self.visible_providers();
                let plen = provs.len();
                let pidx = prov_idx.min(plen.saturating_sub(1));
                if let Some(delta) = reorder_delta {
                    if let Some((cursor_fam, _, _)) = provs.get(pidx).cloned() {
                        let all_fams: Vec<String> =
                            provs.iter().map(|(f, _, _)| f.clone()).collect();
                        let mut targets: Vec<String> = if self.view.visual_select.is_active() {
                            self.view
                                .visual_select
                                .resolve_indices(&all_fams, pidx)
                                .into_iter()
                                .filter_map(|i| all_fams.get(i).cloned())
                                .collect()
                        } else {
                            vec![cursor_fam.clone()]
                        };
                        if delta > 0 {
                            targets.reverse();
                        }
                        let order = self
                            .view
                            .ui_config
                            .model_effort
                            .provider_order
                            .get_or_insert_with(Vec::new);
                        let mut moved = false;
                        for fam in &targets {
                            if move_item_in_order(order, &all_fams, fam, delta) {
                                moved = true;
                            }
                        }
                        if moved
                            && let Some(npos) = self
                                .visible_providers()
                                .iter()
                                .position(|(f, _, _)| f == &cursor_fam)
                            && let AppModal::ModelPicker(ref mut mp) = self.modal
                        {
                            mp.provider_cursor_idx = npos;
                        }
                        return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                    }
                    return Vec::new();
                }
                if is_nav_down {
                    if plen > 0
                        && let AppModal::ModelPicker(ref mut mp) = self.modal
                    {
                        mp.provider_cursor_idx = if self.view.visual_select.is_active() {
                            (pidx + 1).min(plen - 1)
                        } else {
                            (pidx + 1) % plen
                        };
                    }
                    return Vec::new();
                }
                if is_nav_up {
                    if plen > 0
                        && let AppModal::ModelPicker(ref mut mp) = self.modal
                    {
                        mp.provider_cursor_idx = if self.view.visual_select.is_active() {
                            pidx.saturating_sub(1)
                        } else {
                            (pidx + plen - 1) % plen
                        };
                    }
                    return Vec::new();
                }
                return match key.code {
                    KeyCode::PageDown => {
                        if plen > 0
                            && let AppModal::ModelPicker(ref mut mp) = self.modal
                        {
                            mp.provider_cursor_idx = (pidx + 6).min(plen - 1);
                        }
                        Vec::new()
                    }
                    KeyCode::PageUp => {
                        if let AppModal::ModelPicker(ref mut mp) = self.modal {
                            mp.provider_cursor_idx = pidx.saturating_sub(6);
                        }
                        Vec::new()
                    }
                    KeyCode::Char('g') => {
                        if let AppModal::ModelPicker(ref mut mp) = self.modal {
                            mp.provider_cursor_idx = 0;
                        }
                        Vec::new()
                    }
                    KeyCode::Char('G') => {
                        if let AppModal::ModelPicker(ref mut mp) = self.modal {
                            mp.provider_cursor_idx = plen.saturating_sub(1);
                        }
                        Vec::new()
                    }
                    KeyCode::Char('v') => {
                        if let Some((fam, _, _)) = provs.get(pidx) {
                            self.view.visual_select.toggle(fam.clone());
                        }
                        Vec::new()
                    }
                    KeyCode::Char('a' | 'A') if ctrl => {
                        if let Some((first_fam, _, _)) = provs.first() {
                            self.view.visual_select.select_all(first_fam.clone());
                            if let AppModal::ModelPicker(ref mut mp) = self.modal {
                                mp.provider_cursor_idx = plen.saturating_sub(1);
                            }
                        }
                        Vec::new()
                    }
                    KeyCode::Char(' ') | KeyCode::Char('p') => {
                        if self.view.visual_select.is_active() {
                            let keys: Vec<String> =
                                provs.iter().map(|(f, _, _)| f.clone()).collect();
                            for i in self.view.visual_select.resolve_indices(&keys, pidx) {
                                if let Some(fam) = keys.get(i) {
                                    self.toggle_provider_visibility_in_config(fam);
                                }
                            }
                            self.view.visual_select.clear();
                            return vec![HubCommand::PostConfig(Box::new(
                                self.view.ui_config.clone(),
                            ))];
                        }
                        if let Some((fam, _, _)) = provs.get(pidx) {
                            let fam = fam.clone();
                            self.toggle_provider_visibility_in_config(&fam);
                            return vec![HubCommand::PostConfig(Box::new(
                                self.view.ui_config.clone(),
                            ))];
                        }
                        Vec::new()
                    }
                    KeyCode::Char('R') => {
                        self.view.ui_config.model_effort.provider_order = None;
                        vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                    }
                    _ => Vec::new(),
                };
            }

            if let Some(delta) = reorder_delta {
                return self.reorder_models_in_picker(&rows, sel_idx, delta);
            }
            if is_nav_down {
                if row_len > 0
                    && let AppModal::ModelPicker(ref mut mp) = self.modal
                {
                    mp.selected_idx = if self.view.visual_select.is_active() {
                        (sel_idx + 1).min(row_len - 1)
                    } else {
                        (sel_idx + 1) % row_len
                    };
                }
                return Vec::new();
            }
            if is_nav_up {
                if row_len > 0
                    && let AppModal::ModelPicker(ref mut mp) = self.modal
                {
                    mp.selected_idx = if self.view.visual_select.is_active() {
                        sel_idx.saturating_sub(1)
                    } else {
                        (sel_idx + row_len - 1) % row_len
                    };
                }
                return Vec::new();
            }

            return match key.code {
                KeyCode::PageDown => {
                    if row_len > 0
                        && let AppModal::ModelPicker(ref mut mp) = self.modal
                    {
                        mp.selected_idx = (sel_idx + 6).min(row_len - 1);
                    }
                    Vec::new()
                }
                KeyCode::PageUp => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.selected_idx = sel_idx.saturating_sub(6);
                    }
                    Vec::new()
                }
                KeyCode::Char('g') => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.selected_idx = 0;
                    }
                    Vec::new()
                }
                KeyCode::Char('G') => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.selected_idx = row_len.saturating_sub(1);
                    }
                    Vec::new()
                }
                KeyCode::Char('v') => {
                    if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                        self.view.visual_select.toggle(model.canonical_key());
                    }
                    Vec::new()
                }
                KeyCode::Char('a') | KeyCode::Char('A') if ctrl => {
                    let model_rows: Vec<(usize, String)> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, r)| {
                            let PickerRow::Model { model, .. } = r;
                            (i, model.canonical_key())
                        })
                        .collect();
                    if let (Some((_, first_id)), Some((last_idx, _))) =
                        (model_rows.first(), model_rows.last())
                    {
                        self.view.visual_select.select_all(first_id.clone());
                        if let AppModal::ModelPicker(ref mut mp) = self.modal {
                            mp.selected_idx = *last_idx;
                        }
                    }
                    Vec::new()
                }
                KeyCode::Char(' ') => {
                    if self.view.visual_select.is_active() {
                        let keys: Vec<String> = rows
                            .iter()
                            .map(|r| {
                                let PickerRow::Model { model, .. } = r;
                                model.canonical_key()
                            })
                            .collect();
                        for i in self.view.visual_select.resolve_indices(&keys, sel_idx) {
                            if let Some(PickerRow::Model { model, .. }) = rows.get(i) {
                                self.toggle_model_visibility_in_config(model);
                            }
                        }
                        self.view.visual_select.clear();
                        return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                    }
                    if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                        self.toggle_model_visibility_in_config(model);
                        return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                    }
                    Vec::new()
                }
                KeyCode::Char('p') => {
                    if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                        let slug = model.provider_slug().to_string();
                        self.toggle_provider_visibility_in_config(&slug);
                        return vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))];
                    }
                    Vec::new()
                }
                KeyCode::Char('R') => {
                    let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) else {
                        return Vec::new();
                    };
                    let slug = model.provider_slug().to_string();
                    if let Some(ref mut order) = self.view.ui_config.model_effort.model_order {
                        order.retain(|tok| {
                            !self.replica.models.iter().any(|m| {
                                m.provider_slug() == slug && Self::model_matches_token(m, tok)
                            })
                        });
                        if order.is_empty() {
                            self.view.ui_config.model_effort.model_order = None;
                        }
                    }
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                _ => Vec::new(),
            };
        }

        if let Some(delta) = reorder_delta {
            return self.reorder_models_in_picker(&rows, sel_idx, delta);
        }
        if is_nav_down {
            if row_len > 0
                && let AppModal::ModelPicker(ref mut mp) = self.modal
            {
                mp.selected_idx = if self.view.visual_select.is_active() {
                    (sel_idx + 1).min(row_len - 1)
                } else {
                    (sel_idx + 1) % row_len
                };
            }
            return Vec::new();
        }
        if is_nav_up {
            if row_len > 0
                && let AppModal::ModelPicker(ref mut mp) = self.modal
            {
                mp.selected_idx = if self.view.visual_select.is_active() {
                    sel_idx.saturating_sub(1)
                } else {
                    (sel_idx + row_len - 1) % row_len
                };
            }
            return Vec::new();
        }

        if ctrl {
            match key.code {
                KeyCode::Char('m') | KeyCode::Char('M') => return self.cycle_active_mode(),
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.leaving_soon_expanded = !mp.leaving_soon_expanded;
                    }
                    return Vec::new();
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    if let AppModal::ModelPicker(ref mut mp) = self.modal {
                        mp.selected_idx = sel_idx.saturating_sub(10);
                    }
                    return Vec::new();
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    if row_len > 0
                        && let AppModal::ModelPicker(ref mut mp) = self.modal
                    {
                        mp.selected_idx = (sel_idx + 10).min(row_len - 1);
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => {
                if self.view.visual_select.is_active() {
                    self.view.visual_select.clear();
                } else if let AppModal::ModelPicker(ref mut mp) = self.modal
                    && !mp.query.is_empty()
                {
                    mp.query.clear();
                    mp.selected_idx = 0;
                } else {
                    self.modal = AppModal::None;
                }
                Vec::new()
            }
            KeyCode::Char('q') => {
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Char('/') => {
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.search_mode = true;
                }
                Vec::new()
            }
            KeyCode::Char('c') => {
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.config_mode = true;
                }
                Vec::new()
            }
            KeyCode::Char('g') => {
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.selected_idx = 0;
                }
                Vec::new()
            }
            KeyCode::Char('G') => {
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.selected_idx = row_len.saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::PageDown => {
                if row_len > 0
                    && let AppModal::ModelPicker(ref mut mp) = self.modal
                {
                    mp.selected_idx = (sel_idx + 6).min(row_len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.selected_idx = sel_idx.saturating_sub(6);
                }
                Vec::new()
            }
            KeyCode::Char('L') => self.toggle_active_lock(),
            KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Char('[')
            | KeyCode::Char(']')
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab => {
                let delta = if matches!(
                    key.code,
                    KeyCode::Char('h') | KeyCode::Char('[') | KeyCode::Left | KeyCode::BackTab
                ) {
                    -1
                } else {
                    1
                };
                if let Some(PickerRow::Model { model, .. }) = rows.get(sel_idx) {
                    if !model.has_reasoning() {
                        return Vec::new();
                    }
                    let ck = model.canonical_key();
                    let cur = self
                        .view
                        .model_efforts
                        .get(&ck)
                        .or_else(|| self.view.model_efforts.get(&model.id))
                        .copied()
                        .or(model.default_effort)
                        .or(Some(preview_effort));
                    if let Some(next) = step_effort_opt(cur, &model.supported_efforts, delta) {
                        self.view.model_efforts.insert(ck, next);
                        if let AppModal::ModelPicker(ref mut mp) = self.modal {
                            mp.preview_effort = next;
                        }
                    }
                } else if let Some(next) = step_effort_opt(Some(preview_effort), &EffortLevel::ALL, delta)
                    && let AppModal::ModelPicker(ref mut mp) = self.modal
                {
                    mp.preview_effort = next;
                }
                Vec::new()
            }
            KeyCode::Char('f') => {
                if let Some(PickerRow::Model { model, pinned, .. }) = rows.get(sel_idx) {
                    let key = model.canonical_key();
                    return if *pinned {
                        vec![HubCommand::UnpinModel(key)]
                    } else {
                        vec![HubCommand::PinModel(key)]
                    };
                }
                Vec::new()
            }
            KeyCode::Enter => {
                let Some(row) = rows.get(sel_idx) else {
                    return Vec::new();
                };
                match row {
                    PickerRow::Model { model, .. } => {
                        let Some(active) = self.active_summary().cloned() else {
                            return Vec::new();
                        };
                        let eff = self.preview_effort_opt(model, preview_effort);
                        let force_seq = shift.then_some(self.replica.last_seq);
                        self.modal = AppModal::None;
                        vec![HubCommand::PatchModel {
                            session_id: active.id,
                            req: PatchSessionModelRequest {
                                expected_rev: Some(active.rev),
                                model_id: Some(model.canonical_key()),
                                desired_effort: eff,
                                mode: None,
                                locked: None,
                                force_interrupt_expected_seq: force_seq,
                            },
                        }]
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn handle_inbox_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let len = self.replica.toast_inbox.len();
        let AppModal::ToastInbox { selected_idx } = &mut self.modal else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = AppModal::None;
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if len > 0 {
                    *selected_idx = (*selected_idx).min(len - 1).saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    *selected_idx = (*selected_idx + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('g') => {
                *selected_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                *selected_idx = len.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Enter => {
                let idx = (*selected_idx).min(len.saturating_sub(1));
                if let Some(rec) = self.replica.toast_inbox.get(idx)
                    && !rec.resolved
                    && let Some(act) = rec.actions.first()
                {
                    return vec![HubCommand::ReplyToastAction {
                        toast_id: rec.id.clone(),
                        req: ActionReplyRequest {
                            action_id: act.id.clone(),
                            undo_token: act.undo_token.clone(),
                        },
                    }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_left_sidebar_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        self.view.frozen_slots.freeze(now_ms);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let live: Vec<SessionSummaryLite> =
            self.sidebar_sessions(now_ms).into_iter().cloned().collect();
        let len = live.len();
        let clamped = if len == 0 {
            0
        } else {
            self.view.left_cursor_idx.min(len - 1)
        };
        if ctrl {
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    if let Some(first) = live.first() {
                        self.view.visual_select.select_all(first.id.0.clone());
                        self.view.left_cursor_idx = len - 1;
                    }
                    return Vec::new();
                }
                KeyCode::Char('j' | 'J') => {
                    if len > 0 {
                        self.view.left_cursor_idx = (clamped + 1).min(len - 1);
                    }
                    return Vec::new();
                }
                KeyCode::Char('k' | 'K') => {
                    self.view.left_cursor_idx = clamped.saturating_sub(1);
                    return Vec::new();
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.view.left_cursor_idx = (clamped + 1).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.view.left_cursor_idx = clamped.saturating_sub(1);
                Vec::new()
            }
            KeyCode::PageDown => {
                if len > 0 {
                    self.view.left_cursor_idx = (clamped + 6).min(len - 1);
                }
                Vec::new()
            }
            KeyCode::PageUp => {
                self.view.left_cursor_idx = clamped.saturating_sub(6);
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.view.left_cursor_idx = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.view.left_cursor_idx = len.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Char('v') => {
                if let Some(s) = live.get(clamped) {
                    self.view.visual_select.toggle(s.id.0.clone());
                }
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='9') => {
                let slot = (ch as u8 - b'0') as u16;
                self.view.visual_select.clear();
                let target_id = if !self.view.frozen_slots.slot_map().is_empty() {
                    self.view.frozen_slots.resolve_slot(slot).cloned()
                } else {
                    live.get(usize::from(slot - 1)).map(|s| s.id.clone())
                };
                if let Some(target_id) = target_id
                    && self.replica.sessions.get(&target_id).is_some_and(|s| {
                        s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                    })
                {
                    self.set_focus(FocusPane::CenterComposer);
                    if let Some(pos) = live.iter().position(|s| s.id == target_id) {
                        self.view.left_cursor_idx = pos;
                    }
                    return self.select_viewed_session(&target_id, now_ms);
                }
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('l') => {
                self.view.visual_select.clear();
                if let Some(s) = live.get(clamped)
                    && s.lifecycle.is_active()
                    && !self.view.frozen_slots.is_tombstoned(&s.id)
                {
                    self.set_focus(FocusPane::CenterComposer);
                    return self.select_viewed_session(&s.id, now_ms);
                }
                Vec::new()
            }
            KeyCode::Char('t') => {
                if let Some(s) = live.get(clamped)
                    && s.lifecycle.is_active()
                    && !self.view.frozen_slots.is_tombstoned(&s.id)
                {
                    self.open_triage_editor(s.id.clone());
                }
                Vec::new()
            }
            KeyCode::Char('p' | 'P') => {
                let targets: Vec<SessionSummaryLite> = if self.view.visual_select.is_active() {
                    let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                    let out = self
                        .view
                        .visual_select
                        .resolve_indices(&keys, clamped)
                        .into_iter()
                        .filter_map(|i| live.get(i).cloned())
                        .filter(|s| {
                            s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                        })
                        .collect();
                    self.view.visual_select.clear();
                    out
                } else {
                    live.get(clamped)
                        .filter(|s| {
                            s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                        })
                        .cloned()
                        .into_iter()
                        .collect()
                };
                targets
                    .into_iter()
                    .map(|s| HubCommand::PatchTriage {
                        session_id: s.id.clone(),
                        req: PatchTriageRequest {
                            expected_triage_rev: s.triage.rev,
                            parked: Some(!s.lifecycle.is_parked()),
                            cluster: None,
                            waiting_on: None,
                        },
                    })
                    .collect()
            }
            KeyCode::Char('c') => {
                if let Some(s) = live.get(clamped)
                    && s.lifecycle.is_active()
                    && !self.view.frozen_slots.is_tombstoned(&s.id)
                {
                    self.open_triage_editor_with_field(s.id.clone(), TriageEditorField::Cluster);
                }
                Vec::new()
            }
            KeyCode::Char('w' | 'W') => {
                if let Some(s) = live.get(clamped)
                    && s.lifecycle.is_active()
                    && !self.view.frozen_slots.is_tombstoned(&s.id)
                {
                    self.open_triage_editor_with_field(s.id.clone(), TriageEditorField::WaitingOn);
                }
                Vec::new()
            }
            KeyCode::Char('b') => {
                self.view.triage_bucket_filter = match self.view.triage_bucket_filter {
                    None => Some(TriageBucket::NeedsDecision),
                    Some(TriageBucket::NeedsDecision) => Some(TriageBucket::Running),
                    Some(TriageBucket::Running) => Some(TriageBucket::Parked),
                    Some(TriageBucket::Parked) => Some(TriageBucket::Idle),
                    Some(TriageBucket::Idle) => None,
                };
                self.view.visual_select.clear();
                self.view.left_cursor_idx = 0;
                self.force_refresh_frozen_slots(now_ms);
                Vec::new()
            }
            KeyCode::Char('B') => {
                self.view.triage_bucket_filter = None;
                self.view.visual_select.clear();
                self.view.left_cursor_idx = 0;
                self.force_refresh_frozen_slots(now_ms);
                Vec::new()
            }
            KeyCode::Char('C') => {
                let clusters = self.distinct_active_clusters();
                self.view.cluster_filter = if clusters.is_empty() {
                    None
                } else {
                    match self.view.cluster_filter.as_ref() {
                        None => Some(clusters[0].clone()),
                        Some(cur) => match clusters.iter().position(|c| c == cur) {
                            Some(idx) if idx + 1 < clusters.len() => Some(clusters[idx + 1].clone()),
                            _ => None,
                        },
                    }
                };
                self.view.visual_select.clear();
                self.view.left_cursor_idx = 0;
                self.force_refresh_frozen_slots(now_ms);
                Vec::new()
            }
            KeyCode::Char('0') => {
                self.view.triage_bucket_filter = None;
                self.view.cluster_filter = None;
                self.view.visual_select.clear();
                self.view.left_cursor_idx = 0;
                self.force_refresh_frozen_slots(now_ms);
                Vec::new()
            }
            KeyCode::Char('x' | 'X' | 'a') => {
                if self.view.visual_select.is_active() {
                    let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                    let targets: Vec<SessionSummaryLite> = self
                        .view
                        .visual_select
                        .resolve_indices(&keys, clamped)
                        .into_iter()
                        .filter_map(|i| live.get(i).cloned())
                        .filter(|s| {
                            s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                        })
                        .collect();
                    self.view.visual_select.clear();
                    return self.explicit_close_targets(targets);
                }
                live.get(clamped)
                    .filter(|s| {
                        s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id)
                    })
                    .cloned()
                    .map(|s| self.explicit_close_targets(vec![s]))
                    .unwrap_or_default()
            }
            KeyCode::Char('d' | 'D') => {
                if self.view.visual_select.is_active() {
                    let keys: Vec<String> = live.iter().map(|s| s.id.0.clone()).collect();
                    let targets: Vec<(SessionId, String, u64)> = self
                        .view
                        .visual_select
                        .resolve_indices(&keys, clamped)
                        .into_iter()
                        .filter_map(|i| live.get(i).map(|s| (s.id.clone(), s.title.clone(), s.rev)))
                        .collect();
                    self.view.visual_select.clear();
                    self.open_confirm_delete_many(targets);
                    return Vec::new();
                }
                if let Some(s) = live.get(clamped) {
                    self.open_confirm_delete(s.id.clone(), s.title.clone(), s.rev);
                }
                Vec::new()
            }
            KeyCode::Char('r' | 'R') => {
                if let Some(s) = live.get(clamped) {
                    self.open_rename_modal(s.id.clone(), s.title.clone());
                }
                Vec::new()
            }
            KeyCode::Char('n' | 'N') => {
                let cwd = live
                    .get(clamped)
                    .map(|s| s.cwd.clone())
                    .or_else(|| self.active_summary().map(|s| s.cwd.clone()))
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            KeyCode::Char('s' | 'S') => {
                self.view.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                self.open_switcher("", now_ms);
                Vec::new()
            }
            KeyCode::Char('o' | 'O') => {
                self.view.visual_select.clear();
                self.set_focus(FocusPane::CenterComposer);
                self.open_folder_picker(true, false, now_ms)
            }
            KeyCode::Char('f') => {
                let (parent_id, cwd) = live
                    .get(clamped)
                    .map(|s| (Some(s.id.0.clone()), s.cwd.clone()))
                    .unwrap_or_else(|| {
                        (
                            self.view.viewed_session_id.as_ref().map(|id| id.0.clone()),
                            self.view.default_cwd.clone(),
                        )
                    });
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id,
                    model_id: self.active_summary().map(|s| s.model_id.clone()),
                    organizer_triage: false,
                })]
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.view.visual_select.is_active() {
                    self.view.visual_select.clear();
                } else {
                    self.set_focus(FocusPane::CenterComposer);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_right_dock_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        if self.view.right_dock_mode == RightDockMode::Btw || self.view.fullscreen_btw {
            return self.handle_btw_key(key);
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                let next = self.view.margin_scroll.saturating_add(1);
                self.view.margin_scroll = match self.view.last_margin_max_scroll {
                    Some(max) => next.min(max),
                    None => next,
                };
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.view.margin_scroll = self.view.margin_scroll.saturating_sub(1);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.view.margin_scroll = self.view.margin_scroll.saturating_sub(8);
                Vec::new()
            }
            KeyCode::PageDown => {
                let next = self.view.margin_scroll.saturating_add(8);
                self.view.margin_scroll = match self.view.last_margin_max_scroll {
                    Some(max) => next.min(max),
                    None => next,
                };
                Vec::new()
            }
            KeyCode::Char('g') => {
                self.view.margin_scroll = 0;
                Vec::new()
            }
            KeyCode::Char('G') => {
                self.view.margin_scroll = self
                    .view
                    .last_margin_max_scroll
                    .unwrap_or(usize::MAX / 2);
                Vec::new()
            }
            KeyCode::Char('t') => {
                self.modal = AppModal::Topics { cursor_idx: 0 };
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='7') => {
                let target = (ch as u8 - b'1') as usize;
                if self.canonical_used_row_summary(target).1 > 0 {
                    self.modal = AppModal::Used {
                        cursor_idx: target,
                        item_cursor_idx: 0,
                    };
                }
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                let visible = self.visible_used_indices();
                if let Some(&first) = visible.first() {
                    self.modal = AppModal::Used {
                        cursor_idx: first,
                        item_cursor_idx: 0,
                    };
                }
                Vec::new()
            }
            KeyCode::Char('r' | 'R') => {
                let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
                if let Some(id) = self.view.viewed_session_id.clone() {
                    cmds.push(HubCommand::LoadSessionMargin(id));
                }
                cmds
            }
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Char('q') => {
                self.set_focus(FocusPane::CenterComposer);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_btw_key(&mut self, key: KeyEvent) -> Vec<HubCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let Some(sid) = self.view.viewed_session_id.clone() else {
            return Vec::new();
        };
        let active_tab = self
            .replica
            .active_detail
            .as_ref()
            .and_then(|d| d.active_btw_tab.clone())
            .unwrap_or_else(|| "btw-1".to_string());
        let tab_working = self
            .replica
            .active_detail
            .as_ref()
            .and_then(|d| d.btw_tabs.iter().find(|t| t.id == active_tab))
            .is_some_and(|t| t.working);

        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            if let Some(tabs) = self.replica.active_detail.as_ref().map(|d| &d.btw_tabs)
                && !tabs.is_empty()
            {
                let cur = tabs.iter().position(|t| t.id == active_tab).unwrap_or(0);
                let delta = if key.code == KeyCode::Tab {
                    1
                } else {
                    tabs.len() - 1
                };
                let next_id = tabs[(cur + delta) % tabs.len()].id.clone();
                return vec![HubCommand::BtwAction {
                    session_id: sid,
                    req: BtwActionRequest::SelectTab { tab_id: next_id },
                }];
            }
            return Vec::new();
        }

        if ctrl {
            match key.code {
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.view.btw_editor.push_undo();
                    self.view.btw_editor.clear();
                    self.view.btw_editor.enter_insert_mode();
                    return Vec::new();
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some(reply) = self
                        .replica
                        .active_detail
                        .as_ref()
                        .and_then(|d| d.btw_tabs.iter().find(|t| t.id == active_tab))
                        .and_then(|t| {
                            t.messages
                                .iter()
                                .rev()
                                .find(|m| {
                                    matches!(m.role, agy_protocol::session::MessageRole::Assistant)
                                        && !m.text.trim().is_empty()
                                })
                        })
                        .map(|m| m.text.trim().to_string())
                    {
                        return vec![HubCommand::CopyOsc52(reply)];
                    }
                    return Vec::new();
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    if self.view.btw_editor.vim_mode() == VimMode::Insert
                        && !self.view.btw_editor.text.is_empty()
                    {
                        self.view.btw_editor.delete_word_back();
                        return Vec::new();
                    }
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::CloseTab { tab_id: active_tab },
                    }];
                }
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::NewTab { model_id: None },
                    }];
                }
                KeyCode::Char('p') | KeyCode::Char('P') | KeyCode::Char('s') | KeyCode::Char('S') => {
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::PromoteTab { tab_id: active_tab },
                    }];
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    if let Some(tabs) = self.replica.active_detail.as_ref().map(|d| &d.btw_tabs)
                        && !tabs.is_empty()
                    {
                        let cur = tabs.iter().position(|t| t.id == active_tab).unwrap_or(0);
                        let delta = if key.code == KeyCode::PageDown {
                            1
                        } else {
                            tabs.len() - 1
                        };
                        let next_id = tabs[(cur + delta) % tabs.len()].id.clone();
                        return vec![HubCommand::BtwAction {
                            session_id: sid,
                            req: BtwActionRequest::SelectTab { tab_id: next_id },
                        }];
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        match self.view.btw_editor.vim_mode() {
            VimMode::Insert => match key.code {
                KeyCode::Esc => {
                    if self.view.btw_editor.is_empty() {
                        if tab_working {
                            return vec![HubCommand::BtwAction {
                                session_id: sid,
                                req: BtwActionRequest::AbortTab { tab_id: active_tab },
                            }];
                        }
                        if self.view.fullscreen_btw {
                            self.view.fullscreen_btw = false;
                            return Vec::new();
                        }
                    }
                    self.view.btw_editor.enter_normal_mode();
                    Vec::new()
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.read_clipboard_cmd(true, false)
                }
                KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                    self.view.btw_editor.insert_newline();
                    Vec::new()
                }
                KeyCode::Enter if shift => {
                    self.view.btw_editor.insert_newline();
                    Vec::new()
                }
                KeyCode::Enter => {
                    let Some(text) = self.view.btw_editor.take_submitted() else {
                        return Vec::new();
                    };
                    self.view.btw_editor.enter_insert_mode();
                    vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::Prompt {
                            tab_id: active_tab,
                            text,
                            attachments: Vec::new(),
                        },
                    }]
                }
                _ => {
                    if !apply_readline_key(&mut self.view.btw_editor, key, self.view.kitty_enhanced)
                        && let KeyCode::Char(ch) = key.code
                        && !ctrl
                    {
                        self.view.btw_editor.insert_char(ch);
                    }
                    Vec::new()
                }
            },
            VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
                if ctrl {
                    return match key.code {
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            self.view.btw_editor.redo();
                            Vec::new()
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            let next = self.view.btw_scroll.saturating_add(8);
                            self.view.btw_scroll = match self.view.last_btw_max_scroll {
                                Some(max) => next.min(max),
                                None => next,
                            };
                            Vec::new()
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') => {
                            self.view.btw_scroll = self.view.btw_scroll.saturating_sub(8);
                            Vec::new()
                        }
                        _ => Vec::new(),
                    };
                }
                match key.code {
                    KeyCode::Esc => {
                        if matches!(
                            self.view.btw_editor.vim_mode(),
                            VimMode::VisualChar | VimMode::VisualLine
                        ) {
                            self.view.btw_editor.enter_normal_mode();
                        } else if tab_working {
                            return vec![HubCommand::BtwAction {
                                session_id: sid,
                                req: BtwActionRequest::AbortTab { tab_id: active_tab },
                            }];
                        } else if self.view.fullscreen_btw {
                            self.view.fullscreen_btw = false;
                        } else {
                            self.set_focus(FocusPane::CenterComposer);
                        }
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        let Some(text) = self.view.btw_editor.take_submitted() else {
                            return Vec::new();
                        };
                        self.view.btw_editor.enter_insert_mode();
                        vec![HubCommand::BtwAction {
                            session_id: sid,
                            req: BtwActionRequest::Prompt {
                                tab_id: active_tab,
                                text,
                                attachments: Vec::new(),
                            },
                        }]
                    }
                    KeyCode::Left => {
                        let _ = self.view.btw_editor.handle_vim_key('h');
                        Vec::new()
                    }
                    KeyCode::Right => {
                        let _ = self.view.btw_editor.handle_vim_key('l');
                        Vec::new()
                    }
                    KeyCode::Up => {
                        let _ = self.view.btw_editor.handle_vim_key('k');
                        Vec::new()
                    }
                    KeyCode::Down => {
                        let _ = self.view.btw_editor.handle_vim_key('j');
                        Vec::new()
                    }
                    KeyCode::Char('q')
                        if self.view.btw_editor.vim_mode() == VimMode::Normal
                            && self.view.btw_editor.pending_op.is_none()
                            && self.view.btw_editor.is_empty() =>
                    {
                        if self.view.fullscreen_btw {
                            self.view.fullscreen_btw = false;
                        } else {
                            self.set_focus(FocusPane::CenterComposer);
                        }
                        Vec::new()
                    }
                    KeyCode::Char(ch) => self
                        .view
                        .btw_editor
                        .handle_vim_key(ch)
                        .yanked_osc52
                        .map(|y| vec![HubCommand::CopyOsc52(y)])
                        .unwrap_or_default(),
                    _ => Vec::new(),
                }
            }
        }
    }

    fn dispatch_slash_command(&mut self, cmd: SlashCommand, now_ms: u64) -> Vec<HubCommand> {
        let drains = command_drains_attachments(&cmd);
        match cmd {
            SlashCommand::Agy(action) => match action {
                AgyCmdAction::Status => vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)],
                AgyCmdAction::Sessions => {
                    self.open_switcher("", now_ms);
                    vec![HubCommand::AgyCommand(AgyCommandRequest::ListSavedSessions {
                        cwd: self.view.default_cwd.clone(),
                    })]
                }
                AgyCmdAction::Login => {
                    self.view.status_banner = Some("Checking Antigravity auth status...".to_string());
                    vec![HubCommand::AgyCommand(AgyCommandRequest::AuthStatus)]
                }
                AgyCmdAction::Logout => vec![HubCommand::AgyCommand(AgyCommandRequest::Logout)],
                AgyCmdAction::Mode(m) => {
                    let Some(active) = self.active_summary().cloned() else {
                        self.view.status_banner = Some(
                            "Error: No active session. Press Alt+N or type /new.".to_string(),
                        );
                        return Vec::new();
                    };
                    vec![HubCommand::PatchModel {
                        session_id: active.id,
                        req: PatchSessionModelRequest {
                            expected_rev: Some(active.rev),
                            model_id: None,
                            desired_effort: None,
                            mode: Some(m),
                            locked: None,
                            force_interrupt_expected_seq: None,
                        },
                    }]
                }
            },
            SlashCommand::Sessions(Some(ws_req)) => vec![HubCommand::WorkspaceAction(ws_req)],
            SlashCommand::Sessions(None) => {
                self.open_switcher("", now_ms);
                Vec::new()
            }
            SlashCommand::Switch { query } => {
                self.open_switcher(&query, now_ms);
                Vec::new()
            }
            SlashCommand::Models { query } => {
                self.open_model_picker();
                if let AppModal::ModelPicker(ref mut mp) = self.modal {
                    mp.query = query;
                }
                Vec::new()
            }
            SlashCommand::OpenFolder {
                path,
                worktree_slug,
            } => {
                let Some(raw) = path else {
                    return self.open_folder_picker(true, false, now_ms);
                };
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                let expanded =
                    expand_folder_query_path(raw.trim(), &base_cwd, self.view.home_dir.as_deref());
                if expanded.is_dir() {
                    let target_str = expanded.display().to_string();
                    self.stage_pending_folder_draft(normalize_clean_path(&expanded));
                    self.create_new_session_in_cwd(target_str, worktree_slug)
                } else {
                    let mut cmds = self.open_folder_picker(true, false, now_ms);
                    if let AppModal::FolderPicker(ref mut fp) = self.modal {
                        fp.query = raw.clone();
                        fp.filtered = filter_folder_candidates_local(&fp.candidates, &fp.query);
                    }
                    self.view.status_banner = Some(format!("Folder not found: {raw}"));
                    cmds.push(HubCommand::FetchFolders {
                        query: Some(raw),
                        cwd: Some(base_cwd),
                    });
                    cmds
                }
            }
            SlashCommand::NewSession {
                path,
                worktree_slug,
            } => {
                let base_cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                let cwd = match path {
                    Some(raw) => expand_folder_query_path(
                        raw.trim(),
                        &base_cwd,
                        self.view.home_dir.as_deref(),
                    )
                    .display()
                    .to_string(),
                    None => base_cwd,
                };
                self.create_new_session_in_cwd(cwd, worktree_slug)
            }
            SlashCommand::ClearSession => {
                self.view.scroll_offset_from_bottom = 0;
                self.view.margin_scroll = 0;
                self.view.btw_scroll = 0;
                let cwd = self
                    .active_summary()
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.view.default_cwd.clone());
                self.create_new_session_in_cwd(cwd, None)
            }
            SlashCommand::Quit => {
                self.should_quit = true;
                vec![HubCommand::Quit]
            }
            SlashCommand::Rename { title } => {
                let Some(sid) = self.view.viewed_session_id.clone() else {
                    self.view.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                match title {
                    Some(t) if !t.trim().is_empty() => {
                        vec![HubCommand::RenameSession {
                            session_id: sid,
                            title: t.trim().to_string(),
                        }]
                    }
                    _ => {
                        let cur_title = self
                            .active_summary()
                            .map(|s| s.title.clone())
                            .unwrap_or_default();
                        self.open_rename_modal(sid, cur_title);
                        Vec::new()
                    }
                }
            }
            SlashCommand::ArchiveActive => {
                let Some(active) = self.active_summary().cloned() else {
                    self.view.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                self.explicit_close_targets(vec![active])
            }
            SlashCommand::DeleteActive => {
                let Some(active) = self.active_summary().cloned() else {
                    self.view.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                self.open_confirm_delete(active.id, active.title, active.rev);
                Vec::new()
            }
            SlashCommand::ForkActive => {
                let Some(active) = self.active_summary().cloned() else {
                    self.view.status_banner =
                        Some("Error: No active session. Press Alt+N or type /new.".to_string());
                    return Vec::new();
                };
                vec![HubCommand::CreateSession(CreateSessionRequest {
                    cwd: active.cwd,
                    title: None,
                    auto_worktree_slug: None,
                    parent_id: Some(active.id.0),
                    model_id: Some(active.model_id),
                    organizer_triage: false,
                })]
            }
            SlashCommand::Reload => {
                self.view.status_banner = Some("Reloading configuration...".to_string());
                vec![HubCommand::ReloadConfig]
            }
            SlashCommand::Effort(Some(effort)) => {
                let Some(active) = self.active_summary().cloned() else {
                    return Vec::new();
                };
                if !self.session_supports_reasoning(&active) {
                    self.view.status_banner = Some(format!(
                        "{} does not support reasoning effort.",
                        active.model_name
                    ));
                    return Vec::new();
                }
                let effective = match self.active_model_entry(&active) {
                    Some(model) if !model.supported_efforts.is_empty() => {
                        let clamped = clamp_effort(effort, &model.supported_efforts);
                        if clamped != effort {
                            self.view.status_banner = Some(format!(
                                "{} does not support {} effort; using {}.",
                                active.model_name,
                                effort.as_str(),
                                clamped.as_str()
                            ));
                        }
                        clamped
                    }
                    _ => effort,
                };
                vec![HubCommand::PatchModel {
                    session_id: active.id,
                    req: PatchSessionModelRequest {
                        expected_rev: Some(active.rev),
                        model_id: None,
                        desired_effort: Some(effective),
                        mode: None,
                        locked: None,
                        force_interrupt_expected_seq: None,
                    },
                }]
            }
            SlashCommand::Effort(None) => self.cycle_active_effort(),
            SlashCommand::Margin(action) => {
                match action {
                    MarginCmdAction::Toggle => {
                        self.view.show_right_dock = !self.view.show_right_dock;
                        if !self.view.show_right_dock
                            && (self.view.focus == FocusPane::RightDock
                                || self.view.fullscreen_btw)
                        {
                            self.set_focus(FocusPane::CenterComposer);
                            self.view.fullscreen_btw = false;
                        }
                    }
                    MarginCmdAction::Focus => {
                        self.view.show_right_dock = true;
                        self.view.right_dock_mode = RightDockMode::Margin;
                        self.set_focus(FocusPane::RightDock);
                    }
                    MarginCmdAction::Show => {
                        self.view.show_right_dock = true;
                        self.view.right_dock_mode = RightDockMode::Margin;
                    }
                    MarginCmdAction::Hide => {
                        self.view.show_right_dock = false;
                        if self.view.focus == FocusPane::RightDock || self.view.fullscreen_btw {
                            self.set_focus(FocusPane::CenterComposer);
                            self.view.fullscreen_btw = false;
                        }
                    }
                    MarginCmdAction::Refresh => {
                        let mut cmds = vec![HubCommand::AgyCommand(AgyCommandRequest::RefreshQuota)];
                        if let Some(sid) = self.view.viewed_session_id.clone() {
                            cmds.push(HubCommand::LoadSessionMargin(sid));
                        }
                        return cmds;
                    }
                }
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Open) => {
                self.modal = AppModal::KeymapHelp;
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Pin) => {
                self.view.leader_pinned = !self.view.leader_pinned;
                if matches!(self.modal, AppModal::KeymapHelp) {
                    self.modal = AppModal::None;
                }
                Vec::new()
            }
            SlashCommand::Keys(KeysCmdAction::Close) => {
                self.view.leader_pinned = false;
                self.modal = AppModal::None;
                Vec::new()
            }
            SlashCommand::Btw { question } => {
                self.view.show_right_dock = true;
                self.view.right_dock_mode = RightDockMode::Btw;
                if let Some(q) = question
                    && let Some(sid) = self.view.viewed_session_id.clone()
                {
                    let btw_tab = self
                        .replica
                        .active_detail
                        .as_ref()
                        .and_then(|d| d.active_btw_tab.clone())
                        .unwrap_or_else(|| "btw-1".to_string());
                    return vec![HubCommand::BtwAction {
                        session_id: sid,
                        req: BtwActionRequest::Prompt {
                            tab_id: btw_tab,
                            text: q,
                            attachments: Vec::new(),
                        },
                    }];
                }
                Vec::new()
            }
            SlashCommand::Mode(action) => match action {
                ModeCmdAction::Status => {
                    let msg = self
                        .active_summary()
                        .map(|s| format!("Mode: {:?}", s.mode))
                        .unwrap_or_else(|| "No active session".to_string());
                    self.view.status_banner = Some(msg);
                    Vec::new()
                }
                ModeCmdAction::Set(mode) => self
                    .active_summary()
                    .cloned()
                    .map(|active| {
                        vec![HubCommand::PatchModel {
                            session_id: active.id,
                            req: PatchSessionModelRequest {
                                expected_rev: Some(active.rev),
                                model_id: None,
                                desired_effort: None,
                                mode: Some(mode),
                                locked: None,
                                force_interrupt_expected_seq: None,
                            },
                        }]
                    })
                    .unwrap_or_default(),
                ModeCmdAction::Lock => {
                    if self
                        .active_summary()
                        .is_some_and(|s| s.model_locked_by.is_none())
                    {
                        self.toggle_active_lock()
                    } else {
                        self.view.status_banner = Some("Model is already locked.".to_string());
                        Vec::new()
                    }
                }
                ModeCmdAction::Unlock => {
                    if self
                        .active_summary()
                        .is_some_and(|s| s.model_locked_by.is_some())
                    {
                        self.toggle_active_lock()
                    } else {
                        self.view.status_banner = Some("Model is already unlocked.".to_string());
                        Vec::new()
                    }
                }
            },
            SlashCommand::AutoCompact(action) => match action {
                AutoCompactCmdAction::Status => {
                    self.view.status_banner = Some(format!(
                        "AutoCompact: enabled={} threshold={}",
                        self.view.ui_config.auto_compact.enabled,
                        self.view.ui_config.auto_compact.threshold_tokens
                    ));
                    Vec::new()
                }
                AutoCompactCmdAction::SetEnabled(enabled) => {
                    self.view.ui_config.auto_compact.enabled = enabled;
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                AutoCompactCmdAction::SetThreshold(tokens) => {
                    self.view.ui_config.auto_compact.threshold_tokens = tokens;
                    self.view.ui_config.normalize();
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
            },
            SlashCommand::Compact => {
                let Some(sid) = self.view.viewed_session_id.clone() else {
                    return Vec::new();
                };
                let client_msg_id = self.next_client_msg_id(now_ms);
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        client_msg_id,
                        text: "/compact".to_string(),
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
            SlashCommand::Orchestrator { kind, task } => {
                let Some(sid) = self.view.viewed_session_id.clone() else {
                    return Vec::new();
                };
                let client_msg_id = self.next_client_msg_id(now_ms);
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        client_msg_id,
                        text: expand_orchestrator_prompt(kind, &task),
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
            SlashCommand::Details(action) => {
                self.view.details_overrides.clear();
                self.view.details_expanded = match action {
                    DetailsCmdAction::Toggle => !self.view.details_expanded,
                    DetailsCmdAction::ExpandAll => true,
                    DetailsCmdAction::CollapseAll => false,
                };
                self.view.details_force_collapsed = !self.view.details_expanded;
                Vec::new()
            }
            SlashCommand::Attach(attach) => match attach {
                AttachCmd::List => {
                    self.view.status_banner = Some(format!(
                        "Queued attachments: {}",
                        self.view.queued_attachments.len()
                    ));
                    Vec::new()
                }
                AttachCmd::Clipboard => self.read_clipboard_cmd(false, true),
                AttachCmd::QueuePath(path) => {
                    let cwd = self.active_attachment_cwd();
                    let home = self.view.home_dir.clone();
                    match load_attachment_from_path_str(&path, cwd.as_deref(), home.as_deref()) {
                        Ok(att) => self.queue_media_attachments(vec![att]),
                        Err(e) => self.view.status_banner = Some(format!("Error: {e}")),
                    }
                    Vec::new()
                }
                AttachCmd::Clear => {
                    self.view.queued_attachments.clear();
                    self.view.status_banner = Some("Cleared queued attachments.".to_string());
                    Vec::new()
                }
                AttachCmd::Remove(idx) => {
                    if !self.view.queued_attachments.is_empty() {
                        let i = idx
                            .map(|n| n.saturating_sub(1))
                            .unwrap_or(self.view.queued_attachments.len() - 1)
                            .min(self.view.queued_attachments.len() - 1);
                        self.view.queued_attachments.remove(i);
                    }
                    Vec::new()
                }
                AttachCmd::Send { caption } => {
                    let Some(sid) = self.view.viewed_session_id.clone() else {
                        return Vec::new();
                    };
                    let attachments = if drains {
                        std::mem::take(&mut self.view.queued_attachments)
                    } else {
                        Vec::new()
                    };
                    if attachments.is_empty() {
                        self.view.status_banner = Some("No queued attachments to send.".to_string());
                        return Vec::new();
                    }
                    let client_msg_id = self.next_client_msg_id(now_ms);
                    vec![HubCommand::SendPrompt {
                        session_id: sid,
                        req: SendPromptRequest {
                            client_msg_id,
                            text: caption.unwrap_or_default(),
                            delivery: PromptDelivery::ImmediateOrQueue,
                            attachments,
                        },
                    }]
                }
            },
            SlashCommand::Clip(target) => {
                let text = self
                    .active_messages()
                    .iter()
                    .rev()
                    .find(|m| matches!(m.role, agy_protocol::session::MessageRole::Assistant));
                let Some(msg) = text else {
                    return Vec::new();
                };
                let payload = match target {
                    ClipTarget::LastReply => msg.text.clone(),
                    ClipTarget::CodeBlock(idx) => {
                        let blocks: Vec<&str> = msg.text.split("```").skip(1).step_by(2).collect();
                        let pick = idx
                            .map(|n| n.saturating_sub(1))
                            .unwrap_or_else(|| blocks.len().saturating_sub(1));
                        blocks
                            .get(pick)
                            .copied()
                            .unwrap_or(msg.text.as_str())
                            .to_string()
                    }
                };
                vec![HubCommand::CopyOsc52(payload)]
            }
            SlashCommand::View(idx) => {
                let count = self.view.queued_attachments.len();
                if count == 0 {
                    self.view.status_banner = Some("No queued attachments.".to_string());
                } else {
                    let i = idx
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or(count - 1)
                        .min(count - 1);
                    self.modal = AppModal::AttachmentPreview { idx: i };
                }
                Vec::new()
            }
            SlashCommand::Gw(action) => match action {
                GwCmdAction::Reload => {
                    self.view.status_banner = Some("Gemini Web reload requested.".to_string());
                    vec![HubCommand::AgyCommand(AgyCommandRequest::GwReload)]
                }
                GwCmdAction::Status => {
                    self.view.status_banner = Some(format!(
                        "Gemini Web URL: {} ({} chats)",
                        self.view.ui_config.gemini_web.effective_server_url(),
                        self.replica.web_chats.len()
                    ));
                    Vec::new()
                }
                GwCmdAction::Chats => {
                    self.open_switcher("@", now_ms);
                    Vec::new()
                }
                GwCmdAction::Open(cid) => vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                    cid,
                    cwd: self.view.default_cwd.clone(),
                })],
                GwCmdAction::OpenActive => {
                    if let Some(cid) = self.active_summary().and_then(|s| {
                        (s.provider == ProviderKind::GeminiWebTasks)
                            .then(|| s.acp_session_id.clone())
                            .flatten()
                    }) {
                        vec![HubCommand::OpenWebChat(OpenWebChatRequest {
                            cid,
                            cwd: self.view.default_cwd.clone(),
                        })]
                    } else {
                        self.open_switcher("@", now_ms);
                        Vec::new()
                    }
                }
                GwCmdAction::Save => {
                    self.view.status_banner = Some("Gemini Web save requested.".to_string());
                    vec![HubCommand::AgyCommand(AgyCommandRequest::GwSave)]
                }
                GwCmdAction::Config => {
                    self.view.status_banner = Some(format!(
                        "Gemini Web URL: {}",
                        self.view.ui_config.gemini_web.effective_server_url()
                    ));
                    Vec::new()
                }
            },
            SlashCommand::GeminiWebConfig(action) => match action {
                GeminiWebConfigAction::Show => {
                    self.view.status_banner = Some(format!(
                        "GW url={} timeout={}ms",
                        self.view.ui_config.gemini_web.effective_server_url(),
                        self.view.ui_config.gemini_web.timeout_ms
                    ));
                    Vec::new()
                }
                GeminiWebConfigAction::Url(u) => {
                    self.view.ui_config.gemini_web.server_url = u;
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                GeminiWebConfigAction::System(v) => {
                    self.view.ui_config.gemini_web.include_system_prompt = v;
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                GeminiWebConfigAction::Project(v) => {
                    self.view.ui_config.gemini_web.include_project_context = v;
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                GeminiWebConfigAction::Custom(text) => {
                    self.view.ui_config.gemini_web.custom_prompt = text;
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
                GeminiWebConfigAction::TimeoutMs(ms) => {
                    self.view.ui_config.gemini_web.timeout_ms = ms;
                    self.view.ui_config.normalize();
                    vec![HubCommand::PostConfig(Box::new(self.view.ui_config.clone()))]
                }
            },
            SlashCommand::GeminiWebStatus => {
                self.view.status_banner = Some(format!(
                    "Gemini Web URL: {} ({} chats)",
                    self.view.ui_config.gemini_web.effective_server_url(),
                    self.replica.web_chats.len()
                ));
                Vec::new()
            }
            SlashCommand::Memory(MemoryCmdAction::Status) => {
                self.view.status_banner = Some("Memory status requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::MemoryStatus)]
            }
            SlashCommand::Memory(MemoryCmdAction::Sync) => {
                self.view.status_banner = Some("Memory sync requested.".to_string());
                vec![HubCommand::AgyCommand(AgyCommandRequest::MemorySync)]
            }
            SlashCommand::DynamicAcp { raw } => {
                let Some(sid) = self.view.viewed_session_id.clone() else {
                    return Vec::new();
                };
                let client_msg_id = self.next_client_msg_id(now_ms);
                vec![HubCommand::SendPrompt {
                    session_id: sid,
                    req: SendPromptRequest {
                        client_msg_id,
                        text: raw,
                        delivery: PromptDelivery::ImmediateOrQueue,
                        attachments: Vec::new(),
                    },
                }]
            }
        }
    }

    fn submit_composer(&mut self, delivery: PromptDelivery, now_ms: u64) -> Vec<HubCommand> {
        let text = self.view.composer_editor.text.trim().to_string();
        if text.is_empty() && self.view.queued_attachments.is_empty() {
            return Vec::new();
        }
        if !text.is_empty()
            && let Some(parsed) = parse_slash_command(&text, &self.replica.available_commands)
        {
            let _ = self.view.composer_editor.take_submitted();
            self.view.composer_editor.enter_insert_mode();
            if let Some(sid) = self.view.viewed_session_id.as_ref() {
                self.view.session_drafts.remove(sid);
            }
            self.view.scroll_offset_from_bottom = 0;
            return match parsed {
                Ok(cmd) => self.dispatch_slash_command(cmd, now_ms),
                Err(err) => {
                    let msg = if err.starts_with("Error:") {
                        err
                    } else {
                        format!("Error: {err}")
                    };
                    self.view.status_banner = Some(msg);
                    Vec::new()
                }
            };
        }
        let Some(sid) = self.view.viewed_session_id.clone() else {
            self.view.status_banner =
                Some("Error: No active session. Press Alt+N or type /new.".to_string());
            return Vec::new();
        };
        if !text.starts_with('/')
            && !text.starts_with('!')
            && self
                .active_summary()
                .is_some_and(|s| self.is_untouched_home_session(s))
        {
            self.modal = AppModal::HomeDirGuard { selected_idx: 0 };
            return Vec::new();
        }
        let _ = self.view.composer_editor.take_submitted();
        self.view.composer_editor.enter_insert_mode();
        self.view.session_drafts.remove(&sid);
        self.view.scroll_offset_from_bottom = 0;
        let attachments = std::mem::take(&mut self.view.queued_attachments);
        let client_msg_id = self.next_client_msg_id(now_ms);
        vec![HubCommand::SendPrompt {
            session_id: sid,
            req: SendPromptRequest {
                client_msg_id,
                text,
                delivery,
                attachments,
            },
        }]
    }

    fn handle_workspace_key(&mut self, key: KeyEvent, now_ms: u64) -> Vec<HubCommand> {
        if self.view.fullscreen_btw {
            return self.handle_btw_key(key);
        }
        match self.view.focus {
            FocusPane::LeftSessions => return self.handle_left_sidebar_key(key, now_ms),
            FocusPane::RightDock => return self.handle_right_dock_key(key),
            FocusPane::CenterComposer => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::BackTab => return self.cycle_active_mode(),
            KeyCode::End if ctrl => {
                self.view.scroll_offset_from_bottom = 0;
                return Vec::new();
            }
            KeyCode::PageUp => {
                self.view.scroll_offset_from_bottom =
                    self.view.scroll_offset_from_bottom.saturating_add(5);
                return Vec::new();
            }
            KeyCode::PageDown => {
                self.view.scroll_offset_from_bottom =
                    self.view.scroll_offset_from_bottom.saturating_sub(5);
                return Vec::new();
            }
            _ => {}
        }

        match self.view.composer_editor.vim_mode() {
            VimMode::Insert => match key.code {
                KeyCode::Esc => {
                    if self.view.visual_select.is_active() {
                        self.view.visual_select.clear();
                        return Vec::new();
                    }
                    let cancel_id = if self.view.composer_editor.is_empty() {
                        self.active_summary().and_then(|active| {
                            matches!(
                                active.phase,
                                SessionPhase::Working | SessionPhase::WaitingInput
                            )
                            .then(|| active.id.clone())
                        })
                    } else {
                        None
                    };
                    self.view.composer_editor.enter_normal_mode();
                    cancel_id
                        .map(|id| vec![HubCommand::CancelTurn(id)])
                        .unwrap_or_default()
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if ctrl && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.read_clipboard_cmd(false, false)
                }
                KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
                    self.view.composer_editor.insert_newline();
                    Vec::new()
                }
                KeyCode::Enter if shift => {
                    self.view.composer_editor.insert_newline();
                    Vec::new()
                }
                KeyCode::Tab => {
                    let trimmed = self.view.composer_editor.text.trim_start();
                    if trimmed.starts_with('/')
                        && !trimmed.contains(char::is_whitespace)
                        && !trimmed[1..].contains('/')
                    {
                        let matches = autocomplete_composer_slash_commands(
                            trimmed,
                            &self.replica.available_commands,
                        );
                        if let Some((usage, _)) = matches.first() {
                            let cmd_name =
                                usage.split_whitespace().next().unwrap_or(usage.as_str());
                            self.view
                                .composer_editor
                                .set_text(format!("{cmd_name} "));
                            self.view.composer_editor.enter_insert_mode();
                        }
                    }
                    Vec::new()
                }
                KeyCode::Enter => self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms),
                _ => {
                    if !apply_readline_key(
                        &mut self.view.composer_editor,
                        key,
                        self.view.kitty_enhanced,
                    ) && let KeyCode::Char(ch) = key.code
                        && !ctrl
                    {
                        self.view.composer_editor.insert_char(ch);
                    }
                    Vec::new()
                }
            },
            VimMode::Normal | VimMode::VisualChar | VimMode::VisualLine => {
                if ctrl {
                    return match key.code {
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            self.view.composer_editor.redo();
                            Vec::new()
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            self.view.scroll_offset_from_bottom =
                                self.view.scroll_offset_from_bottom.saturating_add(10);
                            Vec::new()
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') => {
                            self.view.scroll_offset_from_bottom =
                                self.view.scroll_offset_from_bottom.saturating_sub(10);
                            Vec::new()
                        }
                        KeyCode::Char('b') | KeyCode::Char('B') => {
                            self.view.scroll_offset_from_bottom =
                                self.view.scroll_offset_from_bottom.saturating_add(20);
                            Vec::new()
                        }
                        KeyCode::Char('f') | KeyCode::Char('F') => {
                            self.view.scroll_offset_from_bottom =
                                self.view.scroll_offset_from_bottom.saturating_sub(20);
                            Vec::new()
                        }
                        _ => Vec::new(),
                    };
                }
                match key.code {
                    KeyCode::Esc => {
                        if matches!(
                            self.view.composer_editor.vim_mode(),
                            VimMode::VisualChar | VimMode::VisualLine
                        ) {
                            self.view.composer_editor.enter_normal_mode();
                        } else {
                            self.view.composer_editor.reset_transient_vim_state();
                            if self.view.composer_editor.is_empty()
                                && let Some(active) = self.active_summary()
                                && matches!(
                                    active.phase,
                                    SessionPhase::Working | SessionPhase::WaitingInput
                                )
                            {
                                return vec![HubCommand::CancelTurn(active.id.clone())];
                            }
                        }
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        self.submit_composer(PromptDelivery::ImmediateOrQueue, now_ms)
                    }
                    KeyCode::Left => {
                        let _ = self.view.composer_editor.handle_vim_key('h');
                        Vec::new()
                    }
                    KeyCode::Right => {
                        let _ = self.view.composer_editor.handle_vim_key('l');
                        Vec::new()
                    }
                    KeyCode::Up => {
                        let _ = self.view.composer_editor.handle_vim_key('k');
                        Vec::new()
                    }
                    KeyCode::Down => {
                        let _ = self.view.composer_editor.handle_vim_key('j');
                        Vec::new()
                    }
                    KeyCode::Char(ch) => {
                        let out = self.view.composer_editor.handle_vim_key(ch);
                        if out.center_transcript_bottom {
                            self.view.scroll_offset_from_bottom = 0;
                        }
                        if out.toggle_details {
                            if let Some((key, def_open)) = self.view.last_detail_key.clone() {
                                self.toggle_detail(&key, def_open);
                            } else {
                                self.view.details_expanded = !self.view.details_expanded;
                            }
                        }
                        out.yanked_osc52
                            .map(|y| vec![HubCommand::CopyOsc52(y)])
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                }
            }
        }
    }

    fn cycle_session(&mut self, delta: isize, now_ms: u64) -> Vec<HubCommand> {
        let live: Vec<SessionId> = self
            .sidebar_sessions(now_ms)
            .into_iter()
            .filter(|s| s.lifecycle.is_active() && !self.view.frozen_slots.is_tombstoned(&s.id))
            .map(|s| s.id.clone())
            .collect();
        if live.is_empty() {
            return Vec::new();
        }
        let cur_idx = self
            .view
            .viewed_session_id
            .as_ref()
            .and_then(|id| live.iter().position(|x| x == id))
            .unwrap_or(0);
        let next_idx = (cur_idx as isize + delta).rem_euclid(live.len() as isize) as usize;
        let target = live[next_idx].clone();
        self.select_viewed_session(&target, now_ms)
    }

    fn cycle_model(&self, delta: isize) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let mut candidates: Vec<ModelEntry> = self
            .visible_models_with("", false)
            .into_iter()
            .filter_map(|row| match row {
                PickerRow::Model { model, .. }
                    if !model.leaving_soon || model.id == active.model_id =>
                {
                    Some(model)
                }
                _ => None,
            })
            .collect();
        if !candidates.iter().any(|m| m.id == active.model_id)
            && let Some(cur_model) = self.replica.models.iter().find(|m| m.id == active.model_id)
        {
            candidates.insert(0, cur_model.clone());
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let cur = candidates
            .iter()
            .position(|m| m.id == active.model_id)
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(candidates.len() as isize) as usize;
        vec![HubCommand::PatchModel {
            session_id: active.id.clone(),
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: Some(candidates[next].canonical_key()),
                desired_effort: None,
                mode: None,
                locked: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn cycle_active_effort(&mut self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary().cloned() else {
            return Vec::new();
        };
        if !self.session_supports_reasoning(&active) {
            self.view.status_banner = Some(format!(
                "{} does not support reasoning effort.",
                active.model_name
            ));
            return Vec::new();
        }
        let Some(supported) = self
            .active_model_entry(&active)
            .map(|m| m.supported_efforts.as_slice())
            .filter(|s| !s.is_empty())
        else {
            self.view.status_banner = Some(format!(
                "Reasoning effort levels unavailable for {}.",
                active.model_name
            ));
            return Vec::new();
        };
        let idx = supported
            .iter()
            .position(|e| *e == active.desired_effort)
            .unwrap_or(0);
        let next = supported[(idx + 1) % supported.len()];
        vec![HubCommand::PatchModel {
            session_id: active.id,
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: None,
                desired_effort: Some(next),
                mode: None,
                locked: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn cycle_active_mode(&self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let next: PermissionMode = active.mode.cycle_next();
        vec![HubCommand::PatchModel {
            session_id: active.id.clone(),
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: None,
                desired_effort: None,
                mode: Some(next),
                locked: None,
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn toggle_active_lock(&self) -> Vec<HubCommand> {
        let Some(active) = self.active_summary() else {
            return Vec::new();
        };
        let next_locked = active.model_locked_by.is_none();
        vec![HubCommand::PatchModel {
            session_id: active.id.clone(),
            req: PatchSessionModelRequest {
                expected_rev: Some(active.rev),
                model_id: None,
                desired_effort: None,
                mode: None,
                locked: Some(next_locked),
                force_interrupt_expected_seq: None,
            },
        }]
    }

    fn reply_newest_dialog(&self, option_index: usize) -> Vec<HubCommand> {
        let Some(dlg) = self.replica.pending_dialogs.last() else {
            return Vec::new();
        };
        let Some(choice) = dlg.options.get(option_index) else {
            return Vec::new();
        };
        vec![HubCommand::ReplyDialog {
            request_id: dlg.request_id.clone(),
            choice: choice.clone(),
        }]
    }

    fn trigger_newest_undo(&self) -> Vec<HubCommand> {
        for toast in self.replica.active_toasts.iter().rev() {
            if toast.resolved {
                continue;
            }
            for act in &toast.actions {
                if act.undo_token.is_some() {
                    return vec![HubCommand::ReplyToastAction {
                        toast_id: toast.id.clone(),
                        req: ActionReplyRequest {
                            action_id: act.id.clone(),
                            undo_token: act.undo_token.clone(),
                        },
                    }];
                }
            }
        }
        Vec::new()
    }

    pub fn preview_effort_opt(
        &self,
        model: &ModelEntry,
        preview_effort: EffortLevel,
    ) -> Option<EffortLevel> {
        resolve_preview_effort(&self.view.model_efforts, model, preview_effort)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::config_dto::PublicRuntimeConfig;
    use agy_protocol::session::{
        BtwTab, ChatMessage, DialogRequest, GitSummary, LifecycleState, MarginPreview,
        MarginSummary, MessageRole, QuotaSnapshot,
    };
    use std::collections::BTreeSet;
    use agy_protocol::triage::TriageMeta;
    use agy_protocol::wire::HubPayload;
    use crossterm::event::ModifierKeyCode;

    fn sample_session(id: &str, slot: u16, title: &str) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 7,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: false,
            },
            title: title.to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/repo".to_string(),
            parent_id: None,
            phase: SessionPhase::Idle,
            triage: TriageMeta::default(),
            bucket: Some(TriageBucket::Idle),
            started_work_at_ms: None,
            updated_at_ms: 100,
            message_count: 2,
            touched: true,
            model_id: "m1".to_string(),
            model_name: "Model 1".to_string(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 100,
            max_context_tokens: 100_000,
            git: GitSummary {
                branch: Some("main".to_string()),
                ..Default::default()
            },
            margin_preview: MarginPreview::default(),
            last_message_preview: None,
            ..Default::default()
        }
    }

    fn seed_app(sessions: Vec<SessionSummaryLite>) -> App {
        let mut app = App::new("/tmp/repo".to_string());
        let first_id = sessions.first().map(|s| s.id.clone());
        let _ = app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 1,
            snapshot_seq: 1,
            sessions: sessions.clone(),
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: Vec::new(),
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            saved_model_efforts: BTreeMap::new(),
            runtime_config: PublicRuntimeConfig::default(),
        });
        if let Some(s) = sessions.into_iter().next() {
            let _ = app.apply_session_detail(
                SessionDetailEnvelope {
                    hub_epoch: 1,
                    snapshot_seq: 1,
                    summary: s,
                    messages: Vec::new(),
                    btw_tabs: vec![BtwTab {
                        id: "btw-1".into(),
                        index: 1,
                        model_name: "M1".into(),
                        messages: Vec::new(),
                        working: false,
                        queued_prompts: Vec::new(),
                    }],
                    active_btw_tab: Some("btw-1".into()),
                    full_margin: MarginSummary::default(),
                },
                100,
            );
        }
        assert_eq!(app.view.viewed_session_id, first_id);
        app
    }

    #[test]
    fn switching_viewed_session_never_deletes_blank_sessions_and_explicit_close_uses_cas() {
        let mut blank = sample_session("s-blank", 1, "(empty session)");
        blank.message_count = 0;
        blank.touched = false;
        blank.rev = 3;
        let pop = sample_session("s-pop", 2, "Existing");
        let mut app = seed_app(vec![blank.clone(), pop.clone()]);

        // Switch away to s-pop: MUST only load detail, NEVER delete s-blank or call /activate.
        let switch_cmds = app.select_viewed_session(&pop.id, 200);
        assert!(matches!(
            switch_cmds.as_slice(),
            [HubCommand::LoadSessionDetail(id)] if id == &pop.id
        ));
        assert!(app.replica.sessions.contains_key(&blank.id));

        // Switch back to s-blank, then press Alt+X -> CAS DELETE ?expected_rev=3&only_if_empty=true!
        let _ = app.select_viewed_session(&blank.id, 210);
        let close_cmds =
            app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), 220);
        assert!(matches!(
            close_cmds.as_slice(),
            [HubCommand::DeleteSessionCas {
                session_id,
                expected_rev: Some(3),
                only_if_empty: true,
            }] if session_id == &blank.id
        ));

        // Explicit Alt+X on non-empty session soft-archives; Alt+D opens ConfirmDelete with rev.
        let _ = app.select_viewed_session(&pop.id, 230);
        let archive_cmds =
            app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), 240);
        assert!(matches!(
            archive_cmds.as_slice(),
            [HubCommand::ArchiveSession(id)] if id == &pop.id
        ));

        let del_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 250);
        assert!(del_cmds.is_empty());
        assert!(matches!(
            app.modal,
            AppModal::ConfirmDelete { ref targets }
            if targets == &vec![(pop.id.clone(), "Existing".to_string(), 7)]
        ));
        let confirmed =
            app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), 260);
        assert!(matches!(
            confirmed.as_slice(),
            [HubCommand::DeleteSessionCas {
                session_id,
                expected_rev: Some(7),
                only_if_empty: false,
            }] if session_id == &pop.id
        ));
    }

    #[test]
    fn btw_submission_emits_btw_action_prompt_and_send_prompt_sets_client_msg_id() {
        let s1 = sample_session("s1", 1, "Main");
        let mut app = seed_app(vec![s1]);

        // Composer submit sets unique non-empty client_msg_id.
        app.view.composer_editor.set_text("hello world".to_string());
        let cmds1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);
        app.view.composer_editor.set_text("second msg".to_string());
        let cmds2 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);

        let id1 = match cmds1.as_slice() {
            [HubCommand::SendPrompt { req, .. }] => req.client_msg_id.clone(),
            other => panic!("expected SendPrompt, got {other:?}"),
        };
        let id2 = match cmds2.as_slice() {
            [HubCommand::SendPrompt { req, .. }] => req.client_msg_id.clone(),
            other => panic!("expected SendPrompt, got {other:?}"),
        };
        assert!(!id1.is_empty());
        assert!(!id2.is_empty());
        assert_ne!(id1, id2);

        // /btw <question> slash command emits BtwActionRequest::Prompt.
        app.view.composer_editor.set_text("/btw check auth".to_string());
        let btw_slash = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 110);
        assert!(matches!(
            btw_slash.as_slice(),
            [HubCommand::BtwAction {
                session_id,
                req: BtwActionRequest::Prompt { tab_id, text, attachments },
            }] if session_id == &SessionId::from("s1")
                && tab_id == "btw-1"
                && text == "check auth"
                && attachments.is_empty()
        ));

        // Btw pane Enter emits BtwActionRequest::Prompt.
        app.set_focus(FocusPane::RightDock);
        app.view.right_dock_mode = RightDockMode::Btw;
        app.view.btw_editor.set_text("side note".to_string());
        let btw_pane = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 120);
        assert!(matches!(
            btw_pane.as_slice(),
            [HubCommand::BtwAction {
                session_id,
                req: BtwActionRequest::Prompt { tab_id, text, .. },
            }] if session_id == &SessionId::from("s1")
                && tab_id == "btw-1"
                && text == "side note"
        ));
    }

    #[test]
    fn switching_session_isolates_attachment_drafts_and_empty_caption_enter_sends() {
        let s1 = sample_session("s1", 1, "One");
        let s2 = sample_session("s2", 2, "Two");
        let mut app = seed_app(vec![s1.clone(), s2.clone()]);

        app.view.queued_attachments.push(AttachmentPayload {
            filename: "shot.png".into(),
            mime_type: "image/png".into(),
            base64_data: "iVBORw0KGgo=".into(),
        });
        let _ = app.select_viewed_session(&s2.id, 100);
        assert!(app.view.queued_attachments.is_empty());
        assert_eq!(app.view.attachment_drafts.get(&s1.id).map(Vec::len), Some(1));

        let _ = app.select_viewed_session(&s1.id, 110);
        assert_eq!(app.view.queued_attachments.len(), 1);
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 120);
        assert!(matches!(
            cmds.as_slice(),
            [HubCommand::SendPrompt { session_id, req }]
            if session_id == &s1.id && req.text.is_empty() && req.attachments.len() == 1
        ));
        assert!(app.view.queued_attachments.is_empty());
    }

    #[test]
    fn triage_editor_submits_patch_triage_cas() {
        let s1 = sample_session("s1", 1, "Main");
        let mut s2 = sample_session("s2", 2, "Blocker");
        s2.phase = SessionPhase::Working;
        let mut app = seed_app(vec![s1.clone(), s2.clone()]);

        app.open_triage_editor(s1.id.clone());
        assert!(matches!(app.modal, AppModal::TriageEditor(_)));

        // Toggle parked on Parked field
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 10);
        // Tab -> Cluster, type "auth"
        let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20);
        for ch in "auth".chars() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 21);
        }
        // Tab -> WaitingOn, toggle s2
        let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 30);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 31);
        // Enter -> PatchTriage
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 40);
        assert_eq!(app.modal, AppModal::None);
        match cmds.as_slice() {
            [HubCommand::PatchTriage { session_id, req }] => {
                assert_eq!(session_id, &s1.id);
                assert_eq!(req.expected_triage_rev, 1);
                assert_eq!(req.parked, Some(true));
                assert_eq!(req.cluster, Some(Some("auth".to_string())));
                assert_eq!(req.waiting_on, Some(BTreeSet::from([s2.id.clone()])));
            }
            other => panic!("expected PatchTriage, got {other:?}"),
        }
    }

    #[test]
    fn bare_alt_toggles_leader_and_release_filtered() {
        let mut app = App::new("/tmp".to_string());
        let press_alt = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        );
        let release_alt = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        let _ = app.handle_key(press_alt, 1_000);
        assert_eq!(app.modal, AppModal::None);
        let _ = app.handle_key(release_alt, 1_200);
        assert!(app.modal.is_leader());

        let release_x =
            KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Release);
        let _ = app.handle_key(release_x, 1_210);
        assert!(app.modal.is_leader());
    }

    #[test]
    fn unread_session_emits_mark_read_when_hydrated() {
        let mut s1 = sample_session("s1", 1, "Unread");
        s1.unread_done = true;
        s1.last_completed_turn_seq = 15;
        s1.last_read_seq = 5;

        let mut app = App::new("/tmp/repo".into());
        app.replica.begin_hydration(s1.id.clone());
        let cmds = app.apply_session_detail(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 16,
                summary: s1.clone(),
                messages: vec![ChatMessage {
                    id: "m1".into(),
                    role: MessageRole::Assistant,
                    text: "done".into(),
                    thought: None,
                    created_at_ms: 100,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                }],
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
            },
            200,
        );
        assert!(matches!(
            cmds.as_slice(),
            [HubCommand::MarkRead {
                session_id,
                up_to_seq: 16,
            }] if session_id == &s1.id
        ));
    }

    #[test]
    fn model_picker_pin_emits_pin_or_unpin_and_alt_d_denies_dialog() {
        let s1 = sample_session("s1", 1, "Main");
        let mut app = seed_app(vec![s1]);
        app.replica.models = vec![ModelEntry {
            id: "m1".into(),
            name: "Model 1".into(),
            family: "Gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
            ..Default::default()
        }];
        app.open_model_picker();
        let pin_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 10);
        assert!(matches!(
            pin_cmds.as_slice(),
            [HubCommand::PinModel(k)] if k == "antigravity/m1"
        ));
        app.replica.pinned_model_ids.push("antigravity/m1".into());
        let unpin_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), 20);
        assert!(matches!(
            unpin_cmds.as_slice(),
            [HubCommand::UnpinModel(k)] if k == "antigravity/m1"
        ));

        app.modal = AppModal::None;
        app.replica.pending_dialogs.push(DialogRequest {
            request_id: "dlg1".into(),
            session_id: "s1".into(),
            toast_id: "t1".into(),
            title: "Allow?".into(),
            prompt: "Run?".into(),
            options: vec!["Allow".into(), "Deny".into()],
            created_at_ms: 1,
        });
        let deny = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), 30);
        assert!(matches!(
            deny.as_slice(),
            [HubCommand::ReplyDialog { request_id, choice }] if request_id == "dlg1" && choice == "Deny"
        ));
    }

    #[test]
    fn apply_envelope_resyncs_on_epoch_mismatch_and_prunes_deleted_modal_target() {
        let s1 = sample_session("s1", 1, "Main");
        let mut app = seed_app(vec![s1.clone()]);
        app.open_confirm_delete(s1.id.clone(), s1.title.clone(), s1.rev);

        let resync = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 99,
                seq: 1,
                payload: HubPayload::SessionRemoved {
                    session_id: "s1".into(),
                },
            },
            10,
        );
        assert!(matches!(resync.as_slice(), [HubCommand::RequestBootstrap]));

        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 5,
                payload: HubPayload::SessionRemoved {
                    session_id: "s1".into(),
                },
            },
            20,
        );
        assert_eq!(app.modal, AppModal::None);
        assert!(!app.replica.sessions.contains_key(&s1.id));
    }

    #[test]
    fn archive_during_freeze_keeps_tombstone_and_blocks_digit_jump() {
        let s1 = sample_session("s1", 1, "First");
        let s2 = sample_session("s2", 2, "Second");
        let mut app = seed_app(vec![s1.clone(), s2.clone()]);

        // Focus left sidebar at t=1_000 -> freezes FrozenSlotMap for 1,500ms.
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
        assert_eq!(app.view.focus, FocusPane::LeftSessions);
        assert!(app.view.frozen_slots.is_frozen(1_000));
        assert_eq!(app.sidebar_sessions(1_000).len(), 2);

        // Archive s1 via SSE SessionUpsert at t=1_200 (during freeze window).
        let mut s1_arch = s1.clone();
        s1_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 1_200,
            parked_before_archive: false,
        };
        s1_arch.bucket = None;
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::SessionUpsert { session: s1_arch },
            },
            1_200,
        );

        // During freeze window (t=1_200): s1 remains as a tombstone in sidebar_sessions so s2
        // does not shift up into row 0.
        let frozen_sidebar = app.sidebar_sessions(1_200);
        assert_eq!(frozen_sidebar.len(), 2);
        assert_eq!(frozen_sidebar[0].id, s1.id);
        assert_eq!(frozen_sidebar[1].id, s2.id);
        assert!(app.view.frozen_slots.is_tombstoned(&s1.id));

        // Pressing '1' in sidebar MUST NOT jump to tombstoned s1 (nor shift '1' to s2)!
        let jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_250);
        assert!(jump1.is_empty());
        assert_ne!(app.view.viewed_session_id.as_ref(), Some(&s1.id));

        // Pressing '1' in switcher MUST ALSO block jumping to tombstoned s1!
        app.open_switcher("", 1_300);
        let sw_jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_310);
        assert!(sw_jump1.is_empty());
        assert!(app.modal.is_switcher());

        // Pressing '2' in switcher jumps cleanly to active s2!
        let sw_jump2 = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), 1_320);
        assert!(matches!(
            sw_jump2.as_slice(),
            [HubCommand::LoadSessionDetail(id)] if id == &s2.id
        ));
        assert_eq!(app.view.viewed_session_id.as_ref(), Some(&s2.id));

        // Once freeze expires (t=3_000), flushing drops tombstoned s1 from sidebar_sessions.
        app.flush_expired_freezes(3_000);
        let post_sidebar = app.sidebar_sessions(3_000);
        assert_eq!(post_sidebar.len(), 1);
        assert_eq!(post_sidebar[0].id, s2.id);
    }

    #[test]
    fn left_sidebar_direct_triage_hotkeys_and_filters_preserve_slots_without_false_tombstones() {
        let mut s1 = sample_session("s1", 1, "Auth");
        s1.triage.cluster = Some("auth".into());
        s1.triage.rev = 2;
        s1.bucket = Some(TriageBucket::Idle);

        let mut s2 = sample_session("s2", 2, "Runner");
        s2.triage.cluster = Some("infra".into());
        s2.phase = SessionPhase::Working;
        s2.bucket = Some(TriageBucket::Running);

        let mut app = seed_app(vec![s1.clone(), s2.clone()]);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_000);
        assert_eq!(app.view.focus, FocusPane::LeftSessions);

        // Move cursor to s1 (Running s2 is row 0, Idle s1 is row 1) and press 'p' -> direct park toggle CAS.
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 1_010);
        let park_cmds = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), 1_020);
        assert!(matches!(
            park_cmds.as_slice(),
            [HubCommand::PatchTriage { session_id, req }]
            if session_id == &s1.id
                && req.expected_triage_rev == 2
                && req.parked == Some(true)
                && req.cluster.is_none()
                && req.waiting_on.is_none()
        ));

        // Direct 'c' opens TriageEditor on Cluster field; 'w' opens on WaitingOn field.
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), 1_030);
        assert!(matches!(
            app.modal,
            AppModal::TriageEditor(ref te)
            if te.session_id == s1.id && te.active_field == TriageEditorField::Cluster
        ));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_035);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE), 1_040);
        assert!(matches!(
            app.modal,
            AppModal::TriageEditor(ref te)
            if te.session_id == s1.id && te.active_field == TriageEditorField::WaitingOn
        ));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1_045);

        // Pressing 'C' filters immediately to first sorted cluster ("auth" -> only s1),
        // and s2 MUST NOT linger as a false tombstone!
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT), 1_050);
        assert_eq!(app.view.cluster_filter.as_deref(), Some("auth"));
        let auth_rows = app.sidebar_sessions(1_050);
        assert_eq!(auth_rows.len(), 1);
        assert_eq!(auth_rows[0].id, s1.id);
        assert!(!app.view.frozen_slots.is_tombstoned(&s2.id));

        // Pressing 'C' again cycles to "infra" (hiding s1 in slot 1, showing only s2 in slot 2).
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT), 1_060);
        assert_eq!(app.view.cluster_filter.as_deref(), Some("infra"));
        let infra_rows = app.sidebar_sessions(1_060);
        assert_eq!(infra_rows.len(), 1);
        assert_eq!(infra_rows[0].id, s2.id);

        // Pressing '1' while filtered to "infra" MUST still jump to slot-1 session s1 (not s2)!
        let jump1 = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), 1_070);
        assert!(matches!(
            jump1.as_slice(),
            [HubCommand::LoadSessionDetail(id)] if id == &s1.id
        ));

        // Refocus sidebar and press '0' -> clears filters immediately.
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), 1_080);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE), 1_090);
        assert_eq!(app.view.cluster_filter, None);
        assert_eq!(app.view.triage_bucket_filter, None);
        assert_eq!(app.sidebar_sessions(1_090).len(), 2);
    }

    #[test]
    fn triage_editor_includes_failed_existing_blocker_and_reopens_on_cas_conflict() {
        let mut s1 = sample_session("s1", 1, "Dependent");
        let mut s2 = sample_session("s2", 2, "Failed Blocker");
        s2.phase = SessionPhase::Failed;
        s1.triage.rev = 3;
        s1.triage.waiting_on = BTreeSet::from([s2.id.clone()]);

        let mut app = seed_app(vec![s1.clone(), s2.clone()]);
        app.open_triage_editor(s1.id.clone());
        match &app.modal {
            AppModal::TriageEditor(te) => {
                assert!(
                    te.candidate_sessions.iter().any(|(id, _)| id == &s2.id),
                    "existing failed blocker in waiting_on must remain visible so user can uncheck it"
                );
            }
            other => panic!("expected TriageEditor, got {other:?}"),
        }

        // Submit editor, then simulate 409 CAS conflict returning latest rev=8.
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 100);
        let req = match cmds.as_slice() {
            [HubCommand::PatchTriage { req, .. }] => req.clone(),
            other => panic!("expected PatchTriage, got {other:?}"),
        };
        assert_eq!(app.modal, AppModal::None);

        let mut latest = s1.clone();
        latest.triage.rev = 8;
        app.on_patch_triage_error(
            &s1.id,
            &req,
            Some(latest),
            "patch_triage conflict (409 Conflict): stale triage_rev (latest rev=8)".into(),
            120,
        );
        assert_eq!(app.replica.sessions[&s1.id].triage.rev, 8);
        match &app.modal {
            AppModal::TriageEditor(te) => {
                assert_eq!(te.expected_triage_rev, 8);
                assert!(
                    te.error_notice
                        .as_deref()
                        .is_some_and(|e| e.contains("latest rev=8"))
                );
            }
            other => panic!("expected reopened TriageEditor with refreshed rev, got {other:?}"),
        }
    }

    #[test]
    fn concurrent_second_elicitation_preserves_in_progress_form_input() {
        let s1 = sample_session("s1", 1, "One");
        let mut app = seed_app(vec![s1]);

        let mk_elicit = |id: &str| agy_protocol::session::ElicitationRequest {
            request_id: id.into(),
            session_id: "s1".into(),
            toast_id: format!("t-{id}"),
            title: "Input".into(),
            message: "Branch?".into(),
            url: None,
            is_url: false,
            fields: vec![agy_protocol::session::ElicitField {
                name: "branch".into(),
                label: "Branch".into(),
                required: true,
                kind: ElicitFieldKind::Text {
                    max_len: None,
                    pattern: None,
                },
            }],
            created_at_ms: 10,
        };

        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::ElicitationRequested {
                    elicitation: mk_elicit("el-1"),
                },
            },
            20,
        );
        for ch in "feat/wip".chars() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), 30);
        }

        // Second elicitation arrives while user is typing in el-1: MUST NOT wipe el-1's editor!
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 3,
                payload: HubPayload::ElicitationRequested {
                    elicitation: mk_elicit("el-2"),
                },
            },
            40,
        );
        match &app.modal {
            AppModal::Elicitation {
                request_id,
                text_editor,
                ..
            } => {
                assert_eq!(request_id, "el-1");
                assert_eq!(text_editor.text, "feat/wip");
            }
            other => panic!("expected el-1 Elicitation modal preserved, got {other:?}"),
        }
    }

    #[test]
    fn mark_read_auto_emits_on_viewed_sse_upsert_dedups_on_switch_and_skips_archived() {
        let s1 = sample_session("s1", 1, "Viewed");
        let mut s2 = sample_session("s2", 2, "Unread Switch");
        s2.unread_done = true;
        s2.last_completed_turn_seq = 12;
        s2.last_read_seq = 4;

        let mut app = seed_app(vec![s1.clone(), s2.clone()]);

        // 1. Live SSE SessionUpsert marking viewed active session unread auto-emits MarkRead.
        let mut s1_done = s1.clone();
        s1_done.unread_done = true;
        s1_done.last_completed_turn_seq = 5;
        let cmds = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 5,
                payload: HubPayload::SessionUpsert {
                    session: s1_done.clone(),
                },
            },
            200,
        );
        assert!(matches!(
            cmds.as_slice(),
            [HubCommand::MarkRead {
                session_id,
                up_to_seq: 5,
            }] if session_id == &s1.id
        ));

        // Unrelated update with same unread state must not spam MarkRead.
        let mut s1_title = s1_done;
        s1_title.title = "Renamed".into();
        let spam_cmds = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 6,
                payload: HubPayload::SessionUpsert { session: s1_title },
            },
            210,
        );
        assert!(spam_cmds.is_empty());

        // 2. Switching to unread s2 emits ONLY LoadSessionDetail; apply_session_detail emits MarkRead once.
        let switch_cmds = app.select_viewed_session(&s2.id, 220);
        assert!(matches!(
            switch_cmds.as_slice(),
            [HubCommand::LoadSessionDetail(id)] if id == &s2.id
        ));
        let detail_cmds = app.apply_session_detail(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 12,
                summary: s2.clone(),
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
            },
            230,
        );
        assert!(matches!(
            detail_cmds.as_slice(),
            [HubCommand::MarkRead {
                session_id,
                up_to_seq: 12,
            }] if session_id == &s2.id
        ));

        // 3. coalesce_batch_commands keeps only one MarkRead per session with max up_to_seq.
        let coalesced = coalesce_batch_commands(vec![
            HubCommand::MarkRead {
                session_id: s2.id.clone(),
                up_to_seq: 10,
            },
            HubCommand::MarkRead {
                session_id: s2.id.clone(),
                up_to_seq: 14,
            },
        ]);
        assert!(matches!(
            coalesced.as_slice(),
            [HubCommand::MarkRead {
                session_id,
                up_to_seq: 14,
            }] if session_id == &s2.id
        ));

        // 4. Archived session emits zero MarkRead on apply_session_detail and apply_envelope.
        let mut s_arch = sample_session("s-arch", 3, "Archived");
        s_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 240,
            parked_before_archive: false,
        };
        s_arch.unread_done = true;
        s_arch.last_completed_turn_seq = 20;
        app.replica.begin_hydration(s_arch.id.clone());
        let arch_det_cmds = app.apply_session_detail(
            SessionDetailEnvelope {
                hub_epoch: 1,
                snapshot_seq: 20,
                summary: s_arch.clone(),
                messages: Vec::new(),
                btw_tabs: Vec::new(),
                active_btw_tab: None,
                full_margin: MarginSummary::default(),
            },
            250,
        );
        assert!(arch_det_cmds.is_empty());

        let arch_sse_cmds = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 21,
                payload: HubPayload::SessionUpsert { session: s_arch },
            },
            260,
        );
        assert!(
            !arch_sse_cmds
                .iter()
                .any(|c| matches!(c, HubCommand::MarkRead { .. })),
            "archived session must never emit MarkRead, got {arch_sse_cmds:?}"
        );
    }

    #[test]
    fn bootstrap_prunes_deleted_drafts_and_restore_failed_prompt_ignores_deleted_session() {
        let s1 = sample_session("s1", 1, "Alive");
        let ghost = SessionId::from("ghost");
        let mut app = seed_app(vec![s1.clone()]);
        app.view
            .session_drafts
            .insert(ghost.clone(), ("old draft".into(), 3));
        app.view.btw_drafts.insert(ghost.clone(), ("old btw".into(), 2));
        app.view.attachment_drafts.insert(
            ghost.clone(),
            vec![AttachmentPayload {
                filename: "a.png".into(),
                mime_type: "image/png".into(),
                base64_data: "AAAA".into(),
            }],
        );
        app.view.home_guard_approved_sessions.insert(ghost.clone());

        app.restore_failed_prompt(
            &ghost,
            "should drop".into(),
            vec![AttachmentPayload {
                filename: "b.png".into(),
                mime_type: "image/png".into(),
                base64_data: "BBBB".into(),
            }],
        );
        assert_eq!(
            app.view.session_drafts.get(&ghost).map(|(t, _)| t.as_str()),
            Some("old draft")
        );

        let _ = app.apply_bootstrap(BootstrapResponse {
            hub_epoch: 2,
            snapshot_seq: 1,
            sessions: vec![s1],
            models: Vec::new(),
            pinned_model_ids: Vec::new(),
            quota: QuotaSnapshot::default(),
            active_toasts: Vec::new(),
            toast_inbox: Vec::new(),
            pending_dialogs: Vec::new(),
            pending_elicitations: Vec::new(),
            web_chats: Vec::new(),
            available_commands: Vec::new(),
            saved_model_efforts: BTreeMap::new(),
            runtime_config: PublicRuntimeConfig::default(),
        });
        assert!(!app.view.session_drafts.contains_key(&ghost));
        assert!(!app.view.btw_drafts.contains_key(&ghost));
        assert!(!app.view.attachment_drafts.contains_key(&ghost));
        assert!(!app.view.home_guard_approved_sessions.contains(&ghost));

        app.restore_failed_prompt(&ghost, "dropped".into(), Vec::new());
        assert!(!app.view.session_drafts.contains_key(&ghost));
    }

    #[test]
    fn viewed_archive_and_removal_without_fallback_cancels_hydration_and_resets_scroll() {
        let s1 = sample_session("s1", 1, "Only");
        let mut app = seed_app(vec![s1.clone()]);
        app.replica.begin_hydration(s1.id.clone());
        app.view.scroll_offset_from_bottom = 9;
        app.view.margin_scroll = 7;
        app.view.btw_scroll = 5;

        let mut s1_arch = s1.clone();
        s1_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 50,
            parked_before_archive: false,
        };
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::SessionUpsert { session: s1_arch },
            },
            50,
        );
        assert_eq!(app.view.viewed_session_id, None);
        assert!(!app.replica.is_hydrating(&s1.id));
        assert_eq!(app.view.scroll_offset_from_bottom, 0);
        assert_eq!(app.view.margin_scroll, 0);
        assert_eq!(app.view.btw_scroll, 0);
        assert!(
            app.view
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("archived"))
        );

        let mut app2 = seed_app(vec![s1.clone()]);
        app2.replica.begin_hydration(s1.id.clone());
        app2.view.scroll_offset_from_bottom = 4;
        app2.view.margin_scroll = 6;
        app2.view.btw_scroll = 3;
        let _ = app2.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::SessionRemoved {
                    session_id: s1.id.0.clone(),
                },
            },
            60,
        );
        assert_eq!(app2.view.viewed_session_id, None);
        assert!(!app2.replica.is_hydrating(&s1.id));
        assert_eq!(app2.view.scroll_offset_from_bottom, 0);
        assert_eq!(app2.view.margin_scroll, 0);
        assert_eq!(app2.view.btw_scroll, 0);
    }

    #[test]
    fn margin_dock_g_then_k_scrolls_up_immediately_after_render() {
        let s1 = sample_session("s1", 1, "Main");
        let mut app = seed_app(vec![s1]);
        if let Some(ref mut det) = app.replica.active_detail {
            det.full_margin.sess_summary = Some("Long overview".into());
            det.full_margin.diag_ok = false;
            det.full_margin.diag_errors = 4;
            det.full_margin.diag_items = (0..4)
                .map(|i| agy_protocol::session::DiagAlert {
                    file: format!("file{i}.rs"),
                    summary: "error".into(),
                })
                .collect();
            det.full_margin.watchdog_ok = false;
            det.full_margin.watchdog_alert = Some("watch alert".into());
        }
        let theme = crate::theme::ThemeStyles::from_palette(
            crate::widgets::dms_theme::default_ghostty_fallback_palette(false),
        );
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 12)).unwrap();
        let mut out = None;
        term.draw(|f| {
            out = Some(crate::ui::render(
                f,
                &app.replica,
                &app.view,
                &app.modal,
                &theme,
                100,
            ));
        })
        .unwrap();
        let frame_out = out.unwrap();
        let expected_max = frame_out.margin_max_scroll.expect("margin rendered");
        assert!(expected_max > 0);
        app.apply_frame_output(frame_out);

        app.set_focus(FocusPane::RightDock);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT), 110);
        assert_eq!(app.view.margin_scroll, expected_max);

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 120);
        assert_eq!(app.view.margin_scroll, expected_max - 1);
    }

    #[test]
    fn left_cursor_clamps_on_shrink_and_triage_editor_prunes_archived_and_preserves_focus_on_409() {
        let mut s1 = sample_session("s1", 1, "Main");
        s1.triage.rev = 2;
        let mut s2 = sample_session("s2", 2, "Blocker");
        s2.bucket = Some(TriageBucket::Running);
        s2.phase = SessionPhase::Working;
        let mut s3 = sample_session("s3", 3, "Other");
        s3.bucket = Some(TriageBucket::Idle);

        let mut app = seed_app(vec![s1.clone(), s2.clone(), s3.clone()]);
        app.view.left_cursor_idx = 2;

        // Archive s3 -> sidebar shrinks to 2 items, left_cursor_idx clamps to 1.
        let mut s3_arch = s3.clone();
        s3_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 10,
            parked_before_archive: false,
        };
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 2,
                payload: HubPayload::SessionUpsert {
                    session: s3_arch.clone(),
                },
            },
            10,
        );
        app.flush_expired_freezes(2_000);
        assert_eq!(app.view.left_cursor_idx, 1);

        // Open TriageEditor on WaitingOn field with s2 selected in waiting_on.
        app.open_triage_editor_with_field(s1.id.clone(), TriageEditorField::WaitingOn);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), 2_010);

        // Archive s2 via SSE -> removed from both candidate_sessions and waiting_on.
        let mut s2_arch = s2.clone();
        s2_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 2_020,
            parked_before_archive: false,
        };
        let _ = app.apply_envelope(
            HubEnvelope {
                hub_epoch: 1,
                seq: 3,
                payload: HubPayload::SessionUpsert { session: s2_arch },
            },
            2_020,
        );
        match &app.modal {
            AppModal::TriageEditor(te) => {
                assert!(!te.candidate_sessions.iter().any(|(id, _)| id == &s2.id));
                assert!(!te.waiting_on.contains(&s2.id));
            }
            other => panic!("expected TriageEditor, got {other:?}"),
        }

        // Submit from WaitingOn field and simulate 409 conflict -> preserves active_field.
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2_030);
        let req = match cmds.as_slice() {
            [HubCommand::PatchTriage { req, .. }] => req.clone(),
            other => panic!("expected PatchTriage, got {other:?}"),
        };
        let mut latest = s1.clone();
        latest.triage.rev = 9;
        app.on_patch_triage_error(&s1.id, &req, Some(latest), "stale rev".into(), 2_040);
        match &app.modal {
            AppModal::TriageEditor(te) => {
                assert_eq!(te.active_field, TriageEditorField::WaitingOn);
                assert_eq!(te.expected_triage_rev, 9);
            }
            other => panic!("expected reopened TriageEditor, got {other:?}"),
        }

        // Sidebar 'p' quick-park 409 surfaces status_banner.
        app.modal = AppModal::None;
        let park_req = PatchTriageRequest {
            expected_triage_rev: 2,
            parked: Some(true),
            cluster: None,
            waiting_on: None,
        };
        app.on_patch_triage_error(
            &s1.id,
            &park_req,
            None,
            "patch_triage conflict (409 Conflict)".into(),
            2_050,
        );
        assert!(
            app.view
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("409 Conflict"))
        );
    }

    #[test]
    fn orchestrator_preview_effort_returns_none_and_effort_commands_guard_capabilities() {
        let orch = ModelEntry {
            id: "gemini-pro-orchestrator-neon".into(),
            name: "Orchestrator (Neon)".into(),
            family: "Antigravity".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::High],
            default_effort: Some(EffortLevel::High),
            ..Default::default()
        };
        let limited = ModelEntry {
            id: "m-limited".into(),
            name: "Limited".into(),
            family: "Antigravity".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::Medium],
            default_effort: Some(EffortLevel::Medium),
            ..Default::default()
        };
        let mut s1 = sample_session("s1", 1, "Main");
        s1.model_id = "m-missing".into();
        s1.model_name = "Missing Caps".into();

        let mut app = seed_app(vec![s1.clone()]);
        assert_eq!(app.preview_effort_opt(&orch, EffortLevel::High), None);
        assert_eq!(
            crate::ui::preview_effort_opt(&app.view, &orch, EffortLevel::High),
            None
        );

        // Missing model capabilities: cycle_active_effort must be a safe no-op with notice.
        let cycle_cmds = app.cycle_active_effort();
        assert!(cycle_cmds.is_empty());
        assert!(
            app.view
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("unavailable"))
        );

        // SlashCommand::Effort(Some(Max)) clamps to Medium with notice.
        app.replica.models = vec![limited];
        if let Some(s) = app.replica.sessions.get_mut(&s1.id) {
            s.model_id = "m-limited".into();
            s.model_name = "Limited".into();
        }
        let clamp_cmds = app.dispatch_slash_command(SlashCommand::Effort(Some(EffortLevel::Max)), 10);
        assert!(matches!(
            clamp_cmds.as_slice(),
            [HubCommand::PatchModel { req, .. }] if req.desired_effort == Some(EffortLevel::Medium)
        ));
        assert!(
            app.view
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("using medium"))
        );
    }
}
