use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use agy_protocol::config_dto::PiAgyConfig;
use agy_protocol::session::{
    AttachmentPayload, EffortLevel, ModelEntry, PermissionMode, SessionId, SessionPhase,
    SessionSummaryLite, ToastRecord, ToastSeverity, WebChatImportEntry,
};
use agy_protocol::triage::{BoardColumn, TriageBucket};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};
use ratatui::layout::Rect;

use crate::widgets::switcher_state::{SwitcherRow, SwitcherState};
use crate::widgets::visual_select::VisualRangeSelection;
use crate::widgets::word_edit::{
    AtomicTokenSpan, TextEditor, VimMode, clamp_char_boundary, format_attachment_token,
    parse_atomic_tokens,
};

pub const TYPING_FREEZE_WINDOW_MS: u64 = 1_500;
pub const BARE_ALT_MAX_MS: u64 = 250;
pub const NOTIFICATION_TTL_MS: u64 = 3_000;
pub const COPY_TOAST_TTL_MS: u64 = NOTIFICATION_TTL_MS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTooltipPopup {
    pub anchor_col: u16,
    pub anchor_row: u16,
    pub bounds: Rect,
    pub summary: String,
    pub repeat_count: u32,
    pub started_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftAttachmentPool {
    pub entries: Vec<(u32, AttachmentPayload)>,
    pub next_id: u32,
}

fn token_matches_payload(tok: &AtomicTokenSpan, att: &AttachmentPayload) -> bool {
    tok.kind
        == if att.mime_type.starts_with("image/") {
            "Image"
        } else if att.mime_type.eq_ignore_ascii_case("application/pdf") {
            "PDF"
        } else {
            "File"
        }
}

fn strip_token_spans_tidy(
    text: &str,
    cursor: usize,
    spans: &[AtomicTokenSpan],
) -> (String, usize) {
    let mut out = text.to_string();
    let mut cur = clamp_char_boundary(&out, cursor);
    for tok in spans.iter().rev() {
        let len = out.len();
        let bytes = out.as_bytes();
        let start = tok.start.min(len);
        let end = tok.end.min(len);
        if start >= end {
            continue;
        }
        let prev_is_space = start > 0 && bytes[start - 1] == b' ';
        let prev_is_bol = start == 0 || bytes[start - 1] == b'\n';
        let next_is_space = end < len && bytes[end] == b' ';
        let next_is_eol = end == len || bytes[end] == b'\n';
        let (rem_start, rem_end) = if (prev_is_space || prev_is_bol) && next_is_space {
            (start, end + 1)
        } else if prev_is_space && next_is_eol {
            (start - 1, end)
        } else {
            (start, end)
        };
        out.drain(rem_start..rem_end);
        if cur >= rem_end {
            cur -= rem_end - rem_start;
        } else if cur > rem_start {
            cur = rem_start;
        }
    }
    cur = clamp_char_boundary(&out, cur);
    (out, cur)
}

fn materialize_or_remap_popped_block(
    text: String,
    popped_attachments: Vec<AttachmentPayload>,
    draft_text: &str,
    pool: &mut DraftAttachmentPool,
) -> String {
    if popped_attachments.is_empty() {
        return text;
    }
    let existing = parse_atomic_tokens(&text);
    let mut unique_existing: Vec<AtomicTokenSpan> = Vec::new();
    let mut seen = HashSet::new();
    for tok in &existing {
        if seen.insert(tok.id) {
            unique_existing.push(*tok);
        }
    }
    let already_inline = unique_existing.len() == popped_attachments.len()
        && (1..=popped_attachments.len() as u32).all(|expected_id| {
            unique_existing.iter().find(|t| t.id == expected_id).is_some_and(|t| {
                token_matches_payload(t, &popped_attachments[(expected_id - 1) as usize])
            })
        });
    let max_draft_id = parse_atomic_tokens(draft_text)
        .into_iter()
        .map(|t| t.id)
        .max()
        .unwrap_or(0);
    if already_inline {
        pool.next_id = pool.next_id.max(max_draft_id);
        let mut old_to_new: HashMap<u32, String> = HashMap::with_capacity(popped_attachments.len());
        for (idx, att) in popped_attachments.into_iter().enumerate() {
            let new_id = pool.next_id.saturating_add(1).max(1);
            pool.next_id = new_id;
            old_to_new.insert((idx as u32) + 1, format_attachment_token(&att.mime_type, new_id));
            pool.entries.push((new_id, att));
        }
        let mut remapped = String::with_capacity(text.len() + 8);
        let mut last = 0usize;
        for tok in &existing {
            remapped.push_str(&text[last..tok.start]);
            if let Some(repl) = old_to_new.get(&tok.id) {
                remapped.push_str(repl);
            } else {
                remapped.push_str(&text[tok.start..tok.end]);
            }
            last = tok.end;
        }
        remapped.push_str(&text[last..]);
        return remapped;
    }
    let max_text_id = existing.iter().map(|t| t.id).max().unwrap_or(0);
    pool.next_id = pool.next_id.max(max_draft_id).max(max_text_id);
    let mut prefix_tokens = Vec::with_capacity(popped_attachments.len());
    for att in popped_attachments {
        let id = pool.next_id.saturating_add(1).max(1);
        pool.next_id = id;
        prefix_tokens.push(format_attachment_token(&att.mime_type, id));
        pool.entries.push((id, att));
    }
    let prefix = prefix_tokens.join(" ");
    if text.trim_start().is_empty() {
        prefix
    } else {
        format!("{prefix} {text}")
    }
}

fn build_restored_text_and_pool(
    text: String,
    attachments: Vec<AttachmentPayload>,
) -> (String, DraftAttachmentPool, Vec<AttachmentPayload>) {
    if attachments.is_empty() {
        return (text, DraftAttachmentPool::default(), Vec::new());
    }
    let existing = parse_atomic_tokens(&text);
    let mut unique_existing: Vec<AtomicTokenSpan> = Vec::new();
    let mut seen = HashSet::new();
    for tok in &existing {
        if seen.insert(tok.id) {
            unique_existing.push(*tok);
        }
    }
    let already_inline = unique_existing.len() == attachments.len()
        && (1..=attachments.len() as u32).all(|expected_id| {
            unique_existing
                .iter()
                .find(|t| t.id == expected_id)
                .is_some_and(|t| token_matches_payload(t, &attachments[(expected_id - 1) as usize]))
        });
    if already_inline {
        let entries: Vec<(u32, AttachmentPayload)> = (1u32..)
            .zip(attachments.iter().cloned())
            .collect();
        let next_id = entries.len() as u32;
        return (text, DraftAttachmentPool { entries, next_id }, attachments);
    }
    let max_id = existing.iter().map(|t| t.id).max().unwrap_or(0);
    let mut entries = Vec::with_capacity(attachments.len());
    let mut prefix_tokens = Vec::with_capacity(attachments.len());
    let mut next_id = max_id;
    for att in &attachments {
        next_id = next_id.saturating_add(1).max(1);
        prefix_tokens.push(format_attachment_token(&att.mime_type, next_id));
        entries.push((next_id, att.clone()));
    }
    let prefix = prefix_tokens.join(" ");
    let combined = if text.trim_start().is_empty() {
        prefix
    } else {
        format!("{prefix} {text}")
    };
    (combined, DraftAttachmentPool { entries, next_id }, attachments)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBannerTimer {
    pub text: String,
    pub started_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightDockMode {
    #[default]
    Margin,
    History,
    Btw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusPane {
    LeftSessions,
    #[default]
    CenterComposer,
    RightDock,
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
    pub anchor_doc_row: usize,
    pub anchor_row: u16,
    pub anchor_col: u16,
    pub head_doc_row: usize,
    pub head_col: u16,
    pub head_row: u16,
    pub active: bool,
    pub has_dragged: bool,
}

impl Default for PaneDragSelection {
    fn default() -> Self {
        Self {
            pane: PaneId::CenterChat,
            bounds: Rect::default(),
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 0,
            head_doc_row: 0,
            head_col: 0,
            head_row: 0,
            active: false,
            has_dragged: false,
        }
    }
}

impl PaneDragSelection {
    pub fn begin(pane: PaneId, bounds: Rect, col: u16, row: u16) -> Option<Self> {
        Self::begin_at(pane, bounds, col, row, 0)
    }

    pub fn begin_at(
        pane: PaneId,
        bounds: Rect,
        col: u16,
        row: u16,
        visible_start: usize,
    ) -> Option<Self> {
        if bounds.width == 0 || bounds.height == 0 {
            return None;
        }
        let max_col = bounds.x.saturating_add(bounds.width - 1);
        let max_row = bounds.y.saturating_add(bounds.height - 1);
        if col < bounds.x || col > max_col || row < bounds.y || row > max_row {
            return None;
        }
        let doc_row = visible_start.saturating_add(usize::from(row.saturating_sub(bounds.y)));
        Some(Self {
            pane,
            bounds,
            anchor_doc_row: doc_row,
            anchor_row: row,
            anchor_col: col,
            head_doc_row: doc_row,
            head_col: col,
            head_row: row,
            active: true,
            has_dragged: false,
        })
    }

    pub fn update_drag(&mut self, col: u16, row: u16) -> i16 {
        self.update_drag_at(col, row, 0, 0)
    }

    pub fn update_drag_at(
        &mut self,
        col: u16,
        row: u16,
        visible_start: usize,
        _doc_len: usize,
    ) -> i16 {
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
        self.head_doc_row =
            visible_start.saturating_add(usize::from(self.head_row.saturating_sub(self.bounds.y)));
        if self.head_col != self.anchor_col || self.head_doc_row != self.anchor_doc_row {
            self.has_dragged = true;
        }
        if row < self.bounds.y {
            -1
        } else if row > max_row {
            1
        } else {
            0
        }
    }

    pub fn is_dragged(&self) -> bool {
        self.active
            && self.has_dragged
            && (self.head_col != self.anchor_col || self.head_doc_row != self.anchor_doc_row)
    }

    fn normalized_doc(&self) -> ((usize, u16), (usize, u16)) {
        let a = (self.anchor_doc_row, self.anchor_col);
        let b = (self.head_doc_row, self.head_col);
        if a <= b { (a, b) } else { (b, a) }
    }

    pub fn contains_cell(&self, col: u16, row: u16) -> bool {
        self.contains_cell_at(col, row, 0)
    }

    pub fn contains_cell_at(&self, col: u16, row: u16, visible_start: usize) -> bool {
        self.contains_cell_at_in(self.bounds, col, row, visible_start)
    }

    pub fn contains_cell_at_in(
        &self,
        bounds: Rect,
        col: u16,
        row: u16,
        visible_start: usize,
    ) -> bool {
        if bounds.width == 0 || bounds.height == 0 {
            return false;
        }
        let max_col = bounds.x.saturating_add(bounds.width - 1);
        let max_row = bounds.y.saturating_add(bounds.height - 1);
        if col < bounds.x || col > max_col || row < bounds.y || row > max_row {
            return false;
        }
        let doc_row = visible_start.saturating_add(usize::from(row.saturating_sub(bounds.y)));
        let ((sr, sc), (er, ec)) = self.normalized_doc();
        if doc_row < sr || doc_row > er {
            return false;
        }
        if sr == er {
            col >= sc && col <= ec
        } else if doc_row == sr {
            col >= sc
        } else if doc_row == er {
            col <= ec
        } else {
            true
        }
    }

    pub fn extract_text(&self, doc_lines: &[String]) -> String {
        use unicode_width::UnicodeWidthChar;

        if self.bounds.width == 0 || self.bounds.height == 0 || doc_lines.is_empty() {
            return String::new();
        }
        let ((sr, sc), (er, ec)) = self.normalized_doc();
        if sr >= doc_lines.len() {
            return String::new();
        }
        let pane_w = usize::from(self.bounds.width);
        let mut out = Vec::new();
        for doc_row in sr..=er.min(doc_lines.len() - 1) {
            let line = doc_lines.get(doc_row).map(String::as_str).unwrap_or("");
            let start_c = if doc_row == sr {
                usize::from(sc.saturating_sub(self.bounds.x))
            } else {
                0
            }
            .min(pane_w);
            let end_c = if doc_row == er {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightDockTabHit {
    Overview,
    History,
    Btw,
    NewBtwTab,
    SelectBtwTab(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTurnSpan {
    pub user_msg_id: String,
    pub start_row: usize,
    pub end_row: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryHit {
    Revert,
    Redo,
    Latest,
    CueUp,
    CueDown(usize),
    Reuse(usize),
    Jump(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplaySwitcherItem {
    Session {
        row: SwitcherRow,
        summary: Option<Box<SessionSummaryLite>>,
    },
    CreateWorktree {
        cwd: String,
        slug: Option<String>,
    },
    WebChat(WebChatImportEntry),
    ActionCmd {
        id: &'static str,
        label: &'static str,
    },
    HiddenEmptyToggle {
        count: usize,
        expanded: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRow {
    Model {
        model: ModelEntry,
        section: String,
        pinned: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DividerDragSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageEditorHit {
    Parked,
    Cluster,
    WaitingRow(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElicitationHit {
    ToggleCollapse,
    Tab(usize),
    PrevTab,
    NextTab,
    Option(usize),
    CustomInput,
    Submit,
    Dismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoardViewMode {
    #[default]
    PairedColumns,
    LTree,
}

static NEXT_CLIENT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn generate_client_id() -> String {
    let pid = std::process::id();
    let seq = NEXT_CLIENT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("tui-{pid}-{seq}-{ts_ns}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkHitbox {
    pub rect: Rect,
    pub pane: PaneId,
    pub bounds: Rect,
    pub target: crate::markdown::LinkTarget,
    pub can_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredLink {
    pub rect: Rect,
    pub pane: PaneId,
    pub bounds: Rect,
    pub target: crate::markdown::LinkTarget,
    pub can_open: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UiHitMap {
    pub frame_width: u16,
    pub pane_rects: [Rect; 3],
    pub slot_left: Option<Rect>,
    pub slot_center: Rect,
    pub slot_right: Option<Rect>,
    pub pane_lines: [Vec<String>; 3],
    pub pane_doc_lines: [Vec<String>; 3],
    pub pane_visible_start: [usize; 3],
    pub code_copy_hitboxes: Vec<(Rect, String)>,
    pub code_copy_block_ids: Vec<String>,
    pub link_hitboxes: Vec<LinkHitbox>,
    pub scroll_pill_rect: Option<Rect>,
    pub usage_hud_rect: Option<Rect>,
    pub usage_modal_rect: Option<Rect>,
    pub usage_row_hitboxes: Vec<(Rect, usize)>,
    pub toast_rects: Vec<Rect>,
    pub left_rule_rect: Option<Rect>,
    pub right_rule_rect: Option<Rect>,
    pub details_hitboxes: Vec<(Rect, String, bool)>,
    pub last_detail_key: Option<(String, bool)>,
    pub left_card_hitboxes: Vec<(Rect, SessionId)>,
    pub left_close_hitboxes: Vec<(Rect, SessionId)>,
    pub dock_tab_hitboxes: Vec<(Rect, RightDockTabHit)>,
    pub chat_turn_spans: Vec<ChatTurnSpan>,
    pub chat_total_rows: usize,
    pub chat_visible_rows: usize,
    pub chat_visible_start: usize,
    pub chat_visible_end: usize,
    pub history_hitboxes: Vec<(Rect, HistoryHit)>,
    pub leader_modal_rect: Option<Rect>,
    pub leader_hitboxes: Vec<(Rect, KeyEvent)>,
    pub switcher_row_hitboxes: Vec<(Rect, usize)>,
    pub folder_modal_rect: Option<Rect>,
    pub folder_tab_hitboxes: Vec<(Rect, bool)>,
    pub folder_parent_hitboxes: Vec<(Rect, usize)>,
    pub folder_row_hitboxes: Vec<(Rect, usize)>,
    pub picker_row_hitboxes: Vec<(Rect, usize)>,
    pub home_guard_hitboxes: Vec<(Rect, usize)>,
    pub new_chat_modal_rect: Option<Rect>,
    pub new_chat_hitboxes: Vec<(Rect, usize)>,
    pub triage_editor_hitboxes: Vec<(Rect, TriageEditorHit)>,
    pub elicitation_dock_rect: Option<Rect>,
    pub elicitation_hitboxes: Vec<(Rect, ElicitationHit)>,
    pub elicitation_collapsed_rect: Option<Rect>,
    pub board_cards: Vec<(Rect, BoardColumn, SessionId)>,
    pub board_repos: Vec<(Rect, String)>,
    pub board_parked_toggle: Option<Rect>,
    pub board_margin_peek_rect: Option<Rect>,
    pub board_margin_rect: Option<Rect>,
    pub board_margin_docked: bool,
    pub board_parked_per_row: usize,
    pub board_effective_ltree: bool,
    pub board_rendered_scroll_y: u16,
    pub board_max_scroll_y: u16,
}

impl UiHitMap {
    pub fn clear_board(&mut self) {
        self.board_cards.clear();
        self.board_repos.clear();
        self.board_parked_toggle = None;
        self.board_margin_peek_rect = None;
        self.board_margin_rect = None;
        self.board_margin_docked = false;
        self.board_parked_per_row = 0;
        self.board_effective_ltree = false;
    }
}

#[derive(Debug, Clone, Default)]
pub struct FrameOutput {
    pub hit_map: UiHitMap,
    pub chat_max_scroll: Option<usize>,
    pub margin_max_scroll: Option<usize>,
    pub history_max_scroll: Option<usize>,
    pub history_prompt_count: Option<usize>,
    pub btw_max_scroll: Option<usize>,
    pub left_max_scroll: Option<usize>,
    pub left_row_count: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct FrozenSlotMap {
    slot_map: BTreeMap<u16, SessionId>,
    row_order: Vec<SessionId>,
    tombstoned: HashSet<SessionId>,
    badges: HashMap<SessionId, (SessionPhase, Option<TriageBucket>)>,
    frozen_until_ms: Option<u64>,
    pending_refresh: bool,
}

impl FrozenSlotMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn freeze(&mut self, now_ms: u64) {
        self.frozen_until_ms = Some(now_ms.saturating_add(TYPING_FREEZE_WINDOW_MS));
    }

    pub fn unfreeze(&mut self) {
        self.frozen_until_ms = None;
    }

    pub fn is_frozen(&self, now_ms: u64) -> bool {
        self.frozen_until_ms.is_some_and(|until| now_ms < until)
    }

    pub fn has_pending_updates(&self) -> bool {
        self.pending_refresh
    }

    pub fn slot_map(&self) -> &BTreeMap<u16, SessionId> {
        &self.slot_map
    }

    pub fn row_order(&self) -> &[SessionId] {
        &self.row_order
    }

    pub fn resolve_slot(&self, slot: u16) -> Option<&SessionId> {
        self.slot_map
            .get(&slot)
            .filter(|id| !self.tombstoned.contains(*id))
    }

    pub fn badge_for(&self, id: &SessionId) -> Option<(SessionPhase, Option<TriageBucket>)> {
        self.badges.get(id).copied()
    }

    pub fn is_tombstoned(&self, id: &SessionId) -> bool {
        self.tombstoned.contains(id)
    }

    pub fn sync_from_sessions(
        &mut self,
        sessions: &BTreeMap<SessionId, SessionSummaryLite>,
        ordered_ids: Vec<SessionId>,
        now_ms: u64,
    ) {
        if self.is_frozen(now_ms) && (!self.row_order.is_empty() || !self.slot_map.is_empty()) {
            if self.row_order.is_empty() && !ordered_ids.is_empty() {
                self.row_order = ordered_ids;
            }
            for sid in &self.row_order {
                if let Some(s) = sessions.get(sid)
                    && s.lifecycle.is_active()
                {
                    self.badges.insert(sid.clone(), (s.phase, s.bucket));
                    self.tombstoned.remove(sid);
                } else {
                    self.tombstoned.insert(sid.clone());
                }
            }
            let hidden_mapped: Vec<SessionId> = self
                .slot_map
                .values()
                .filter(|sid| !self.row_order.contains(*sid))
                .cloned()
                .collect();
            for sid in hidden_mapped {
                if sessions.get(&sid).is_some_and(|s| s.lifecycle.is_active()) {
                    self.tombstoned.remove(&sid);
                } else {
                    self.tombstoned.insert(sid);
                }
            }
            for s in sessions.values() {
                if s.lifecycle.is_active()
                    && let Some(slot) = s.lifecycle.slot_number().filter(|&n| (1..=99).contains(&n))
                {
                    if self.slot_map.get(&slot) == Some(&s.id) {
                        self.tombstoned.remove(&s.id);
                    } else if let std::collections::btree_map::Entry::Vacant(e) =
                        self.slot_map.entry(slot)
                    {
                        e.insert(s.id.clone());
                        self.tombstoned.remove(&s.id);
                    }
                }
            }
            self.pending_refresh = true;
            return;
        }
        self.rebuild_now(sessions, ordered_ids);
    }

    pub fn flush_if_expired(
        &mut self,
        sessions: &BTreeMap<SessionId, SessionSummaryLite>,
        ordered_ids: Vec<SessionId>,
        now_ms: u64,
    ) -> bool {
        if !self.is_frozen(now_ms) && self.pending_refresh {
            self.rebuild_now(sessions, ordered_ids);
            true
        } else {
            false
        }
    }

    pub fn force_refresh(
        &mut self,
        sessions: &BTreeMap<SessionId, SessionSummaryLite>,
        ordered_ids: Vec<SessionId>,
    ) {
        self.frozen_until_ms = None;
        self.rebuild_now(sessions, ordered_ids);
    }

    fn rebuild_now(
        &mut self,
        sessions: &BTreeMap<SessionId, SessionSummaryLite>,
        ordered_ids: Vec<SessionId>,
    ) {
        self.pending_refresh = false;
        self.tombstoned.clear();
        self.slot_map.clear();
        self.badges.clear();
        self.row_order = ordered_ids;

        for sid in &self.row_order {
            if let Some(s) = sessions.get(sid) {
                self.badges.insert(sid.clone(), (s.phase, s.bucket));
                if s.lifecycle.is_active()
                    && let Some(slot) = s.lifecycle.slot_number().filter(|&n| (1..=99).contains(&n))
                {
                    self.slot_map.entry(slot).or_insert_with(|| sid.clone());
                }
            }
        }
        for s in sessions.values() {
            if s.lifecycle.is_active()
                && let Some(slot) = s.lifecycle.slot_number().filter(|&n| (1..=99).contains(&n))
            {
                self.slot_map.entry(slot).or_insert_with(|| s.id.clone());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftSession {
    pub cwd: String,
    pub auto_worktree_slug: Option<String>,
    pub model_id: Option<String>,
    pub desired_effort: Option<EffortLevel>,
    pub mode: PermissionMode,
    pub poteto_mode: bool,
    pub home_guard_approved: bool,
    pub submission_id: Option<u64>,
}

impl DraftSession {
    pub fn is_submitting(&self) -> bool {
        self.submission_id.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ViewedChat {
    #[default]
    None,
    Session(SessionId),
    Draft(DraftSession),
}

#[derive(Debug, Clone)]
pub struct ClientViewState {
    pub viewed_chat: ViewedChat,
    pub last_viewed_session_id: Option<SessionId>,
    pub focus: FocusPane,
    pub show_left_sidebar: bool,
    pub show_right_dock: bool,
    pub right_dock_mode: RightDockMode,
    pub fullscreen_btw: bool,
    pub triage_bucket_filter: Option<TriageBucket>,
    pub cluster_filter: Option<String>,
    pub scroll_offset_from_bottom: usize,
    pub left_cursor_idx: usize,
    pub left_scroll: usize,
    pub margin_scroll: usize,
    pub history_scroll: usize,
    pub history_cursor_idx: usize,
    pub btw_scroll: usize,
    pub last_left_max_scroll: Option<usize>,
    pub last_margin_max_scroll: Option<usize>,
    pub last_history_max_scroll: Option<usize>,
    pub last_btw_max_scroll: Option<usize>,
    pub history_pinned_msg_id: Option<String>,
    pub composer_editor: TextEditor,
    pub btw_editor: TextEditor,
    pub session_drafts: HashMap<SessionId, (String, usize)>,
    pub btw_drafts: HashMap<SessionId, (String, usize)>,
    pub queued_attachments: Vec<AttachmentPayload>,
    pub attachment_drafts: HashMap<SessionId, Vec<AttachmentPayload>>,
    pub attachment_pool: DraftAttachmentPool,
    pub attachment_pool_drafts: HashMap<SessionId, DraftAttachmentPool>,
    pub visual_select: VisualRangeSelection,
    pub frozen_slots: FrozenSlotMap,
    pub switcher: SwitcherState,
    pub model_efforts: BTreeMap<String, EffortLevel>,
    pub ui_config: PiAgyConfig,
    pub ui_config_loaded: bool,
    pub details_expanded: bool,
    pub details_force_collapsed: bool,
    pub details_overrides: HashMap<String, bool>,
    pub last_detail_key: Option<(String, bool)>,
    pub leader_pinned: bool,
    pub status_banner: Option<String>,
    pub status_banner_timer: Option<StatusBannerTimer>,
    pub local_toasts: Vec<ToastRecord>,
    pub copy_tooltip: Option<CopyTooltipPopup>,
    pub pending_copy_anchor: Option<(u16, u16, Rect)>,
    pub copied_code_block: Option<(String, u64)>,
    pub pending_copied_code_block: Option<String>,
    pub hovered_link: Option<HoveredLink>,
    pub pending_link_click: Option<LinkHitbox>,
    pub last_mouse_pos: Option<(u16, u16)>,
    pub default_cwd: String,
    pub home_dir: Option<PathBuf>,
    pub is_remote: bool,
    pub home_guard_approved_sessions: HashSet<SessionId>,
    pub kitty_enhanced: bool,
    pub bare_alt: BareAltDetector,
    pub drag_selection: PaneDragSelection,
    pub divider_drag: Option<DividerDragSide>,
    pub(crate) divider_drag_origin: Option<Option<u16>>,
    pub divider_width_dirty: bool,
    pub last_divider_click: Option<(DividerDragSide, u64)>,
    pub env_thresholds: crate::queries::telemetry::EnvThresholdOverrides,
    pub hit_map: UiHitMap,
    pub client_id: String,
    pub last_applied_focus_seq: u64,
    pub board_only: bool,
    pub fullscreen_board: bool,
    pub board_view_mode: BoardViewMode,
    pub board_cursor_id: Option<SessionId>,
    pub board_prev_active_cursor_id: Option<SessionId>,
    pub board_visual: VisualRangeSelection,
    pub board_show_parked: bool,
    pub board_folded_repos: HashSet<String>,
    pub board_filter_open: bool,
    pub board_filter_editor: TextEditor,
    pub board_margin_peek_open: bool,
    pub board_margin_scroll: u16,
    pub board_scroll_y: u16,
    pub board_scroll_follow_cursor: bool,
    pub board_close_undo: Vec<Vec<SessionId>>,
    pub collapsed_elicitations: HashMap<String, crate::state::modal::ElicitationDraft>,
    pub web_chats_loading: bool,
    pub pending_unarchive_id: Option<SessionId>,
}

impl ClientViewState {
    pub fn new(default_cwd: String, home_dir: Option<PathBuf>) -> Self {
        let mut composer_editor = TextEditor::new();
        composer_editor.set_atomic_tokens_enabled(true);
        Self {
            viewed_chat: ViewedChat::None,
            last_viewed_session_id: None,
            focus: FocusPane::CenterComposer,
            show_left_sidebar: true,
            show_right_dock: true,
            right_dock_mode: RightDockMode::Margin,
            fullscreen_btw: false,
            triage_bucket_filter: None,
            cluster_filter: None,
            scroll_offset_from_bottom: 0,
            left_cursor_idx: 0,
            left_scroll: 0,
            margin_scroll: 0,
            history_scroll: 0,
            history_cursor_idx: 0,
            btw_scroll: 0,
            last_left_max_scroll: None,
            last_margin_max_scroll: None,
            last_history_max_scroll: None,
            last_btw_max_scroll: None,
            history_pinned_msg_id: None,
            composer_editor,
            btw_editor: TextEditor::new(),
            session_drafts: HashMap::new(),
            btw_drafts: HashMap::new(),
            queued_attachments: Vec::new(),
            attachment_drafts: HashMap::new(),
            attachment_pool: DraftAttachmentPool::default(),
            attachment_pool_drafts: HashMap::new(),
            visual_select: VisualRangeSelection::new(),
            frozen_slots: FrozenSlotMap::new(),
            switcher: SwitcherState::new(),
            model_efforts: BTreeMap::new(),
            ui_config: PiAgyConfig::default(),
            ui_config_loaded: true,
            details_expanded: false,
            details_force_collapsed: false,
            details_overrides: HashMap::new(),
            last_detail_key: None,
            leader_pinned: false,
            status_banner: None,
            status_banner_timer: None,
            local_toasts: Vec::new(),
            copy_tooltip: None,
            pending_copy_anchor: None,
            copied_code_block: None,
            pending_copied_code_block: None,
            hovered_link: None,
            pending_link_click: None,
            last_mouse_pos: None,
            default_cwd,
            home_dir,
            is_remote: false,
            home_guard_approved_sessions: HashSet::new(),
            kitty_enhanced: false,
            bare_alt: BareAltDetector::new(),
            drag_selection: PaneDragSelection::default(),
            divider_drag: None,
            divider_drag_origin: None,
            divider_width_dirty: false,
            last_divider_click: None,
            env_thresholds: crate::queries::telemetry::EnvThresholdOverrides::from_env(),
            hit_map: UiHitMap::default(),
            client_id: generate_client_id(),
            last_applied_focus_seq: 0,
            board_only: false,
            fullscreen_board: false,
            board_view_mode: BoardViewMode::PairedColumns,
            board_cursor_id: None,
            board_prev_active_cursor_id: None,
            board_visual: VisualRangeSelection::new(),
            board_show_parked: false,
            board_folded_repos: HashSet::new(),
            board_filter_open: false,
            board_filter_editor: TextEditor::new(),
            board_margin_peek_open: true,
            board_margin_scroll: 0,
            board_scroll_y: 0,
            board_scroll_follow_cursor: true,
            board_close_undo: Vec::new(),
            collapsed_elicitations: HashMap::new(),
            web_chats_loading: false,
            pending_unarchive_id: None,
        }
    }

    pub fn refresh_env_thresholds(&mut self) {
        self.env_thresholds = crate::queries::telemetry::EnvThresholdOverrides::from_env();
    }

    pub fn format_copy_summary(text: &str) -> String {
        let char_count = text.chars().count();
        let line_count = if text.is_empty() {
            0
        } else {
            text.lines().count().max(1)
        };
        if line_count <= 1 {
            format!("{char_count} chars")
        } else {
            format!("{line_count} lines · {char_count} chars")
        }
    }

    pub fn push_selection_copy_tooltip(
        &mut self,
        anchor_col: u16,
        anchor_row: u16,
        bounds: Rect,
        text: &str,
        now_ms: u64,
    ) {
        self.prune_expired_local_toasts(now_ms);
        self.local_toasts
            .retain(|t| t.dedupe_key.as_deref() != Some("clipboard_copy"));
        let summary = Self::format_copy_summary(text);
        let expires_at_ms = now_ms.saturating_add(COPY_TOAST_TTL_MS);
        if let Some(ref mut existing) = self.copy_tooltip
            && now_ms < existing.expires_at_ms
        {
            existing.anchor_col = anchor_col;
            existing.anchor_row = anchor_row;
            existing.bounds = bounds;
            existing.summary = summary;
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.started_at_ms = now_ms;
            existing.expires_at_ms = expires_at_ms;
            return;
        }
        self.copy_tooltip = Some(CopyTooltipPopup {
            anchor_col,
            anchor_row,
            bounds,
            summary,
            repeat_count: 1,
            started_at_ms: now_ms,
            expires_at_ms,
        });
    }

    pub fn mark_code_block_copied(&mut self, block_id: String, now_ms: u64) {
        self.prune_expired_local_toasts(now_ms);
        self.copied_code_block = Some((block_id, now_ms.saturating_add(COPY_TOAST_TTL_MS)));
    }

    pub fn is_code_block_copied(&self, block_id: &str, now_ms: u64) -> bool {
        !block_id.is_empty()
            && self
                .copied_code_block
                .as_ref()
                .is_some_and(|(id, exp)| id == block_id && now_ms < *exp)
    }

    pub fn record_clipboard_copy(&mut self, text: &str, now_ms: u64) {
        if let Some(block_id) = self.pending_copied_code_block.take() {
            self.pending_copy_anchor = None;
            self.mark_code_block_copied(block_id, now_ms);
        } else if let Some((col, row, bounds)) = self.pending_copy_anchor.take() {
            self.push_selection_copy_tooltip(col, row, bounds, text, now_ms);
        } else {
            self.copy_tooltip = None;
            self.push_copy_toast(text, now_ms);
        }
    }

    pub fn push_copy_toast(&mut self, text: &str, now_ms: u64) {
        self.prune_expired_local_toasts(now_ms);
        self.copy_tooltip = None;
        let body = Self::format_copy_summary(text);
        let expires = Some(now_ms.saturating_add(COPY_TOAST_TTL_MS));
        if let Some(existing) = self
            .local_toasts
            .iter_mut()
            .find(|t| !t.resolved && t.dedupe_key.as_deref() == Some("clipboard_copy"))
        {
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.body = body;
            existing.updated_at_ms = now_ms;
            existing.expires_at_ms = expires;
            return;
        }
        self.local_toasts.push(ToastRecord {
            id: format!("local-copy-{now_ms}"),
            dedupe_key: Some("clipboard_copy".to_string()),
            session_id: None,
            severity: ToastSeverity::Success,
            title: "Copied to clipboard".to_string(),
            body,
            progress_pct: None,
            repeat_count: 1,
            actions: Vec::new(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            expires_at_ms: expires,
            resolved: false,
        });
    }

    pub fn set_status_banner(&mut self, msg: impl Into<String>, now_ms: u64) {
        let text = msg.into();
        let persistent = text.starts_with("SSE ") && text.contains("reconnecting");
        if persistent {
            self.status_banner_timer = None;
        } else {
            self.status_banner_timer = Some(StatusBannerTimer {
                text: text.clone(),
                started_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(NOTIFICATION_TTL_MS),
            });
        }
        self.status_banner = Some(text);
    }

    pub fn sync_status_banner_timer(&mut self, now_ms: u64) {
        let Some(text) = self.status_banner.as_deref() else {
            self.status_banner_timer = None;
            return;
        };
        if text.starts_with("SSE ") && text.contains("reconnecting") {
            self.status_banner_timer = None;
            return;
        }
        let matches = self
            .status_banner_timer
            .as_ref()
            .is_some_and(|t| t.text == text);
        if !matches {
            self.status_banner_timer = Some(StatusBannerTimer {
                text: text.to_string(),
                started_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(NOTIFICATION_TTL_MS),
            });
        }
    }

    pub fn prune_expired_status_banner(&mut self, now_ms: u64) {
        if self
            .status_banner_timer
            .as_ref()
            .is_some_and(|t| now_ms >= t.expires_at_ms)
        {
            self.status_banner = None;
            self.status_banner_timer = None;
        }
    }

    pub fn prune_expired_local_toasts(&mut self, now_ms: u64) {
        self.local_toasts
            .retain(|t| !t.resolved && t.expires_at_ms.is_none_or(|exp| now_ms < exp));
        if self
            .copy_tooltip
            .as_ref()
            .is_some_and(|t| now_ms >= t.expires_at_ms)
        {
            self.copy_tooltip = None;
        }
        if self
            .copied_code_block
            .as_ref()
            .is_some_and(|(_, exp)| now_ms >= *exp)
        {
            self.copied_code_block = None;
        }
    }

    pub const fn pane_index(pane: PaneId) -> usize {
        match pane {
            PaneId::LeftSessions => 0,
            PaneId::CenterChat | PaneId::ModalPreview => 1,
            PaneId::RightMargin | PaneId::BtwPane => 2,
        }
    }

    pub fn clear_drag_and_tooltip(&mut self) {
        self.drag_selection.active = false;
        self.copy_tooltip = None;
    }

    pub fn projected_pane_visible_start(&self, pane: PaneId) -> usize {
        let idx = Self::pane_index(pane);
        let doc_len = self.hit_map.pane_doc_lines[idx].len();
        let view_h = usize::from(self.hit_map.pane_rects[idx].height);
        let max_off = doc_len.saturating_sub(view_h);
        match pane {
            PaneId::LeftSessions => self.hit_map.pane_visible_start[idx],
            PaneId::CenterChat | PaneId::ModalPreview => doc_len
                .saturating_sub(view_h)
                .saturating_sub(self.scroll_offset_from_bottom.min(max_off)),
            PaneId::RightMargin | PaneId::BtwPane => {
                if self.fullscreen_btw || self.right_dock_mode == RightDockMode::Btw {
                    doc_len
                        .saturating_sub(view_h)
                        .saturating_sub(self.btw_scroll.min(max_off))
                } else if self.right_dock_mode == RightDockMode::History {
                    0
                } else {
                    self.margin_scroll.min(max_off)
                }
            }
        }
    }

    pub fn cancel_divider_drag(&mut self) {
        self.divider_drag = None;
        self.divider_drag_origin = None;
        self.divider_width_dirty = false;
        self.last_divider_click = None;
        self.drag_selection.active = false;
        self.hovered_link = None;
        self.pending_link_click = None;
    }

    pub fn apply_incoming_ui_config(&mut self, mut incoming: PiAgyConfig) {
        incoming.normalize();
        match self.divider_drag {
            Some(DividerDragSide::Left) => {
                incoming.session_mux.sidebar_width = self.ui_config.session_mux.sidebar_width;
            }
            Some(DividerDragSide::Right) => {
                incoming.margin_overview.sidebar_width =
                    self.ui_config.margin_overview.sidebar_width;
            }
            None => {}
        }
        self.ui_config = incoming;
        self.ui_config_loaded = true;
    }

    pub fn viewed_session_id(&self) -> Option<&SessionId> {
        match &self.viewed_chat {
            ViewedChat::Session(id) => Some(id),
            ViewedChat::None | ViewedChat::Draft(_) => None,
        }
    }

    pub fn draft(&self) -> Option<&DraftSession> {
        match &self.viewed_chat {
            ViewedChat::Draft(d) => Some(d),
            ViewedChat::None | ViewedChat::Session(_) => None,
        }
    }

    pub fn draft_mut(&mut self) -> Option<&mut DraftSession> {
        match &mut self.viewed_chat {
            ViewedChat::Draft(d) => Some(d),
            ViewedChat::None | ViewedChat::Session(_) => None,
        }
    }

    pub fn is_draft(&self) -> bool {
        matches!(self.viewed_chat, ViewedChat::Draft(_))
    }

    fn save_active_session_drafts(&mut self) {
        let Some(prev_id) = self.viewed_session_id().cloned() else {
            return;
        };
        if self.composer_editor.text.is_empty() {
            self.session_drafts.remove(&prev_id);
        } else {
            self.session_drafts.insert(
                prev_id.clone(),
                (
                    self.composer_editor.text.clone(),
                    self.composer_editor.cursor,
                ),
            );
        }
        if self.btw_editor.text.is_empty() {
            self.btw_drafts.remove(&prev_id);
        } else {
            self.btw_drafts.insert(
                prev_id.clone(),
                (self.btw_editor.text.clone(), self.btw_editor.cursor),
            );
        }
        self.sync_attachments_from_composer();
        if self.queued_attachments.is_empty() {
            self.attachment_drafts.remove(&prev_id);
            self.attachment_pool = DraftAttachmentPool::default();
            self.attachment_pool_drafts.remove(&prev_id);
        } else {
            self.attachment_drafts
                .insert(prev_id.clone(), std::mem::take(&mut self.queued_attachments));
            if self.attachment_pool.entries.is_empty() {
                self.attachment_pool_drafts.remove(&prev_id);
            } else {
                self.attachment_pool_drafts
                    .insert(prev_id.clone(), std::mem::take(&mut self.attachment_pool));
            }
        }
        self.last_viewed_session_id = Some(prev_id);
    }

    pub fn active_token_attachments(&self) -> Vec<(u32, &AttachmentPayload)> {
        if self.attachment_pool.entries.is_empty() {
            return (1u32..)
                .zip(self.queued_attachments.iter())
                .collect();
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for tok in parse_atomic_tokens(&self.composer_editor.text) {
            if let Some((id, att)) = self
                .attachment_pool
                .entries
                .iter()
                .find(|(id, att)| *id == tok.id && token_matches_payload(&tok, att))
                && seen.insert(*id)
            {
                out.push((*id, att));
            }
        }
        out
    }

    pub fn sync_attachments_from_composer(&mut self) {
        if self.attachment_pool.entries.is_empty() {
            return;
        }
        self.queued_attachments = self
            .active_token_attachments()
            .into_iter()
            .map(|(_, att)| att.clone())
            .collect();
    }

    fn mint_next_attachment_id(&mut self) -> u32 {
        let min_existing = parse_atomic_tokens(&self.composer_editor.text)
            .into_iter()
            .map(|t| t.id)
            .max()
            .unwrap_or(0);
        self.attachment_pool.next_id = self.attachment_pool.next_id.max(min_existing);
        let next = self.attachment_pool.next_id.saturating_add(1).max(1);
        self.attachment_pool.next_id = next;
        next
    }

    pub fn insert_composer_attachments(&mut self, incoming: Vec<AttachmentPayload>) -> Vec<u32> {
        if incoming.is_empty() {
            return Vec::new();
        }
        self.composer_editor.push_undo();
        let mut inserted_ids = Vec::with_capacity(incoming.len());
        let mut cur = if self.composer_editor.vim_mode() != VimMode::Insert {
            let mut pos = self
                .composer_editor
                .snap_cursor_out_of_token(self.composer_editor.cursor, true);
            if let Some(tok) = parse_atomic_tokens(&self.composer_editor.text)
                .into_iter()
                .find(|t| t.start == pos)
            {
                pos = tok.end;
            } else if pos < self.composer_editor.text.len()
                && let Some(ch) = self.composer_editor.text[pos..].chars().next()
                && ch != '\n'
            {
                pos += ch.len_utf8();
            }
            self.composer_editor.enter_insert_mode();
            pos
        } else {
            self.composer_editor
                .snap_cursor_out_of_token(self.composer_editor.cursor, false)
        };
        for att in incoming {
            let id = self.mint_next_attachment_id();
            let tok = format_attachment_token(&att.mime_type, id);
            if cur > 0
                && self.composer_editor.text[..cur]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| !ch.is_whitespace())
            {
                self.composer_editor.text.insert(cur, ' ');
                cur += 1;
            }
            self.composer_editor.text.insert_str(cur, &tok);
            cur += tok.len();
            if cur < self.composer_editor.text.len()
                && self.composer_editor.text[cur..]
                    .chars()
                    .next()
                    .is_some_and(|ch| !ch.is_whitespace())
            {
                self.composer_editor.text.insert(cur, ' ');
            }
            self.attachment_pool.entries.push((id, att));
            inserted_ids.push(id);
        }
        self.composer_editor.cursor = cur;
        self.sync_attachments_from_composer();
        inserted_ids
    }

    pub fn prepend_composer_attachments(&mut self, incoming: Vec<AttachmentPayload>) -> Vec<u32> {
        if incoming.is_empty() {
            return Vec::new();
        }
        let orig_cur = self.composer_editor.cursor;
        let orig_len = self.composer_editor.text.len();
        self.composer_editor.enter_insert_mode();
        self.composer_editor.cursor = 0;
        let ids = self.insert_composer_attachments(incoming);
        let added = self.composer_editor.text.len().saturating_sub(orig_len);
        self.composer_editor.cursor = self
            .composer_editor
            .snap_cursor_out_of_token(orig_cur.saturating_add(added), false);
        ids
    }

    pub fn clear_composer_attachments(&mut self) {
        if !self.attachment_pool.entries.is_empty() {
            let spans: Vec<AtomicTokenSpan> = parse_atomic_tokens(&self.composer_editor.text)
                .into_iter()
                .filter(|tok| {
                    self.attachment_pool
                        .entries
                        .iter()
                        .any(|(id, att)| *id == tok.id && token_matches_payload(tok, att))
                })
                .collect();
            if !spans.is_empty() {
                self.composer_editor.push_undo();
                let (next_text, next_cur) =
                    strip_token_spans_tidy(&self.composer_editor.text, self.composer_editor.cursor, &spans);
                self.composer_editor.text = next_text;
                self.composer_editor.cursor = next_cur;
            }
        }
        self.queued_attachments.clear();
    }

    pub fn reset_composer_attachments(&mut self) {
        self.clear_composer_attachments();
        self.attachment_pool = DraftAttachmentPool::default();
    }

    pub fn remove_active_attachment_at(
        &mut self,
        active_idx: usize,
    ) -> Option<(u32, AttachmentPayload)> {
        if self.attachment_pool.entries.is_empty() {
            if active_idx >= self.queued_attachments.len() {
                return None;
            }
            let att = self.queued_attachments.remove(active_idx);
            return Some(((active_idx + 1) as u32, att));
        }
        let target_id = self
            .active_token_attachments()
            .get(active_idx)
            .map(|(id, _)| *id)?;
        let payload = self
            .attachment_pool
            .entries
            .iter()
            .find(|(id, _)| *id == target_id)
            .map(|(_, att)| att.clone())?;
        let spans: Vec<AtomicTokenSpan> = parse_atomic_tokens(&self.composer_editor.text)
            .into_iter()
            .filter(|tok| tok.id == target_id && token_matches_payload(tok, &payload))
            .collect();
        if !spans.is_empty() {
            self.composer_editor.push_undo();
            let (next_text, next_cur) =
                strip_token_spans_tidy(&self.composer_editor.text, self.composer_editor.cursor, &spans);
            self.composer_editor.text = next_text;
            self.composer_editor.cursor = next_cur;
        }
        self.sync_attachments_from_composer();
        Some((target_id, payload))
    }

    pub fn restore_or_prepend_queued_to_composer(
        &mut self,
        text: String,
        popped_attachments: Vec<AttachmentPayload>,
    ) {
        self.sync_attachments_from_composer();
        if self.composer_editor.text.is_empty() && self.queued_attachments.is_empty() {
            self.restore_composer_text_and_attachments(text, popped_attachments);
            return;
        }
        self.composer_editor.push_undo();
        let mut draft_text = self.composer_editor.text.clone();
        if self.attachment_pool.entries.is_empty() && !self.queued_attachments.is_empty() {
            let legacy = std::mem::take(&mut self.queued_attachments);
            let (with_tokens, pool, _) = build_restored_text_and_pool(draft_text, legacy);
            draft_text = with_tokens;
            self.attachment_pool = pool;
        }
        let popped_block = materialize_or_remap_popped_block(
            text,
            popped_attachments,
            &draft_text,
            &mut self.attachment_pool,
        );
        if draft_text.is_empty() {
            self.composer_editor.set_text(popped_block);
            self.composer_editor.cursor = self.composer_editor.text.len();
        } else if !popped_block.is_empty() {
            let cursor_pos = popped_block.len();
            self.composer_editor
                .set_text(format!("{popped_block}\n{draft_text}"));
            self.composer_editor.cursor = cursor_pos;
        } else {
            self.composer_editor.set_text(draft_text);
        }
        self.composer_editor.history_idx = None;
        self.composer_editor.enter_insert_mode();
        if !self.attachment_pool.entries.is_empty() {
            self.sync_attachments_from_composer();
        }
    }

    pub fn prepend_background_queued_draft(
        &mut self,
        session_id: &SessionId,
        text: String,
        popped_attachments: Vec<AttachmentPayload>,
    ) {
        let existing_text = self
            .session_drafts
            .get(session_id)
            .map(|(t, _)| t.clone())
            .filter(|t| !t.is_empty());
        let existing_pool = self.attachment_pool_drafts.remove(session_id);
        let existing_atts = self.attachment_drafts.remove(session_id).unwrap_or_default();
        if existing_text.is_none() && existing_atts.is_empty() {
            self.store_background_restored_draft(session_id, text, popped_attachments, false);
            return;
        }
        let mut draft_text = existing_text.unwrap_or_default();
        let mut pool = match existing_pool {
            Some(p) => p,
            None if !existing_atts.is_empty() => {
                let (with_toks, p, _) = build_restored_text_and_pool(draft_text, existing_atts);
                draft_text = with_toks;
                p
            }
            None => DraftAttachmentPool::default(),
        };
        let popped_block =
            materialize_or_remap_popped_block(text, popped_attachments, &draft_text, &mut pool);
        let (combined, cursor_pos) = if draft_text.is_empty() {
            let len = popped_block.len();
            (popped_block, len)
        } else if popped_block.is_empty() {
            let len = draft_text.len();
            (draft_text, len)
        } else {
            let cur = popped_block.len();
            (format!("{popped_block}\n{draft_text}"), cur)
        };
        if combined.is_empty() {
            self.session_drafts.remove(session_id);
        } else {
            self.session_drafts
                .insert(session_id.clone(), (combined.clone(), cursor_pos));
        }
        if pool.entries.is_empty() {
            self.attachment_drafts.remove(session_id);
            self.attachment_pool_drafts.remove(session_id);
        } else {
            let mut seen = HashSet::new();
            let mut ordered = Vec::new();
            for tok in parse_atomic_tokens(&combined) {
                if let Some((id, att)) = pool
                    .entries
                    .iter()
                    .find(|(id, att)| *id == tok.id && token_matches_payload(&tok, att))
                    && seen.insert(*id)
                {
                    ordered.push(att.clone());
                }
            }
            if ordered.is_empty() {
                self.attachment_drafts.remove(session_id);
                self.attachment_pool_drafts.remove(session_id);
            } else {
                self.attachment_drafts.insert(session_id.clone(), ordered);
                self.attachment_pool_drafts.insert(session_id.clone(), pool);
            }
        }
    }

    pub fn restore_composer_text_and_attachments(
        &mut self,
        text: String,
        attachments: Vec<AttachmentPayload>,
    ) {
        self.composer_editor.push_undo();
        let (combined, pool, _) = build_restored_text_and_pool(text, attachments);
        self.attachment_pool = pool;
        self.composer_editor.set_text(combined);
        self.composer_editor.cursor = self.composer_editor.text.len();
        self.composer_editor.history_idx = None;
        self.composer_editor.enter_insert_mode();
        if self.attachment_pool.entries.is_empty() {
            self.queued_attachments.clear();
        } else {
            self.sync_attachments_from_composer();
        }
    }

    pub fn store_background_restored_draft(
        &mut self,
        session_id: &SessionId,
        text: String,
        attachments: Vec<AttachmentPayload>,
        merge_existing: bool,
    ) {
        if !merge_existing {
            let (combined, pool, atts) = build_restored_text_and_pool(text, attachments);
            if combined.is_empty() {
                self.session_drafts.remove(session_id);
            } else {
                let len = combined.len();
                self.session_drafts.insert(session_id.clone(), (combined, len));
            }
            if atts.is_empty() {
                self.attachment_drafts.remove(session_id);
                self.attachment_pool_drafts.remove(session_id);
            } else {
                self.attachment_drafts.insert(session_id.clone(), atts);
                self.attachment_pool_drafts.insert(session_id.clone(), pool);
            }
            return;
        }
        let existing_text = self.session_drafts.get(session_id).map(|(t, _)| t.clone());
        let existing_pool = self.attachment_pool_drafts.remove(session_id);
        let existing_atts = self.attachment_drafts.remove(session_id).unwrap_or_default();
        if let Some(prev_text) = existing_text {
            if attachments.is_empty() {
                if let Some(pool) = existing_pool {
                    self.attachment_pool_drafts.insert(session_id.clone(), pool);
                }
                if !existing_atts.is_empty() {
                    self.attachment_drafts.insert(session_id.clone(), existing_atts);
                }
                return;
            }
            let mut pool = existing_pool.unwrap_or_else(|| {
                let mut entries = Vec::with_capacity(existing_atts.len());
                let mut next_id = parse_atomic_tokens(&prev_text)
                    .into_iter()
                    .map(|t| t.id)
                    .max()
                    .unwrap_or(0);
                for att in &existing_atts {
                    next_id = next_id.saturating_add(1).max(1);
                    entries.push((next_id, att.clone()));
                }
                DraftAttachmentPool { entries, next_id }
            });
            let min_id = parse_atomic_tokens(&prev_text)
                .into_iter()
                .map(|t| t.id)
                .max()
                .unwrap_or(0);
            pool.next_id = pool.next_id.max(min_id);
            let mut prefix_tokens = Vec::with_capacity(attachments.len());
            for att in &attachments {
                let next_id = pool.next_id.saturating_add(1).max(1);
                pool.next_id = next_id;
                prefix_tokens.push(format_attachment_token(&att.mime_type, next_id));
                pool.entries.push((next_id, att.clone()));
            }
            let combined = if prev_text.trim_start().is_empty() {
                prefix_tokens.join(" ")
            } else {
                format!("{} {prev_text}", prefix_tokens.join(" "))
            };
            let cur = combined.len();
            self.session_drafts.insert(session_id.clone(), (combined, cur));
            let mut merged_atts = attachments;
            merged_atts.extend(existing_atts);
            self.attachment_drafts.insert(session_id.clone(), merged_atts);
            self.attachment_pool_drafts.insert(session_id.clone(), pool);
        } else {
            let mut merged_atts = attachments;
            merged_atts.extend(existing_atts);
            self.store_background_restored_draft(session_id, text, merged_atts, false);
        }
    }

    pub fn split_leading_tokens_for_slash(&self) -> Option<(String, String)> {
        if self.attachment_pool.entries.is_empty() {
            return None;
        }
        let text = &self.composer_editor.text;
        let tokens = parse_atomic_tokens(text);
        let mut pos = 0usize;
        let mut matched_any = false;
        loop {
            let ws_len = text[pos..]
                .char_indices()
                .find(|(_, ch)| !ch.is_whitespace())
                .map(|(off, _)| off)
                .unwrap_or(text.len() - pos);
            let next = pos + ws_len;
            if let Some(tok) = tokens.iter().find(|t| {
                t.start == next
                    && self
                        .attachment_pool
                        .entries
                        .iter()
                        .any(|(id, att)| *id == t.id && token_matches_payload(t, att))
            }) {
                pos = tok.end;
                matched_any = true;
                continue;
            }
            if matched_any && text[next..].starts_with('/') {
                return Some((text[..next].to_string(), text[next..].trim_end().to_string()));
            }
            return None;
        }
    }

    pub fn preview_prompt_submission(&self) -> (String, Vec<AttachmentPayload>) {
        if self.attachment_pool.entries.is_empty() {
            return (
                self.composer_editor.text.trim().to_string(),
                self.queued_attachments.clone(),
            );
        }
        let text = &self.composer_editor.text;
        let valid_tokens: Vec<AtomicTokenSpan> = parse_atomic_tokens(text)
            .into_iter()
            .filter(|tok| {
                self.attachment_pool
                    .entries
                    .iter()
                    .any(|(id, att)| *id == tok.id && token_matches_payload(tok, att))
            })
            .collect();
        if valid_tokens.is_empty() {
            return (text.trim().to_string(), Vec::new());
        }
        let mut id_to_ordinal: HashMap<u32, u32> = HashMap::new();
        let mut ordered_atts: Vec<AttachmentPayload> = Vec::new();
        for tok in &valid_tokens {
            if !id_to_ordinal.contains_key(&tok.id)
                && let Some((_, att)) = self
                    .attachment_pool
                    .entries
                    .iter()
                    .find(|(id, att)| *id == tok.id && token_matches_payload(tok, att))
            {
                let ord = (ordered_atts.len() + 1) as u32;
                id_to_ordinal.insert(tok.id, ord);
                ordered_atts.push(att.clone());
            }
        }
        let mut pos = 0usize;
        let mut all_leading = true;
        for tok in &valid_tokens {
            if !text[pos..tok.start].chars().all(char::is_whitespace) {
                all_leading = false;
                break;
            }
            pos = tok.end;
        }
        let clean_text = if all_leading {
            let (stripped, _) = strip_token_spans_tidy(text, 0, &valid_tokens);
            stripped.trim().to_string()
        } else {
            let mut out = String::with_capacity(text.len());
            let mut last = 0usize;
            for tok in &valid_tokens {
                out.push_str(&text[last..tok.start]);
                let ord = id_to_ordinal[&tok.id];
                out.push_str(&format!("[{} {ord}]", tok.kind));
                last = tok.end;
            }
            out.push_str(&text[last..]);
            out.trim().to_string()
        };
        (clean_text, ordered_atts)
    }

    pub fn finish_prompt_submission(&mut self) {
        let _ = self.composer_editor.take_submitted();
        self.composer_editor.enter_insert_mode();
        self.queued_attachments.clear();
        self.attachment_pool = DraftAttachmentPool::default();
    }

    pub fn open_draft_chat(&mut self, draft: DraftSession, preserve_composer: bool) {
        self.clear_drag_and_tooltip();
        self.save_active_session_drafts();
        self.composer_editor.reset_transient_vim_state();
        self.btw_editor.reset_transient_vim_state();
        if !preserve_composer {
            self.composer_editor.clear();
            self.btw_editor.clear();
            self.queued_attachments.clear();
            self.attachment_pool = DraftAttachmentPool::default();
        }
        self.composer_editor.enter_insert_mode();
        self.btw_editor.enter_insert_mode();
        self.scroll_offset_from_bottom = 0;
        self.margin_scroll = 0;
        self.history_scroll = 0;
        self.history_cursor_idx = 0;
        self.history_pinned_msg_id = None;
        self.btw_scroll = 0;
        self.visual_select.clear();
        self.fullscreen_btw = false;
        self.right_dock_mode = RightDockMode::Margin;
        self.viewed_chat = ViewedChat::Draft(draft);
        self.switcher.active_session_id = None;
        self.hovered_link = None;
        self.pending_link_click = None;
    }

    pub fn switch_session_draft(&mut self, next_id: Option<&SessionId>) {
        match (&self.viewed_chat, next_id) {
            (ViewedChat::Session(cur), Some(nid)) if cur == nid => return,
            (ViewedChat::None, None) => return,
            _ => {}
        }
        self.save_active_session_drafts();
        self.composer_editor.reset_transient_vim_state();
        self.btw_editor.reset_transient_vim_state();
        if let Some(nid) = next_id
            && let Some((txt, cur)) = self.session_drafts.get(nid).cloned()
        {
            self.composer_editor.set_text(txt);
            self.composer_editor.cursor = clamp_char_boundary(&self.composer_editor.text, cur);
        } else {
            self.composer_editor.clear();
        }
        if let Some(nid) = next_id
            && let Some((txt, cur)) = self.btw_drafts.get(nid).cloned()
        {
            self.btw_editor.set_text(txt);
            self.btw_editor.cursor = clamp_char_boundary(&self.btw_editor.text, cur);
        } else {
            self.btw_editor.clear();
        }
        self.queued_attachments = next_id
            .and_then(|nid| self.attachment_drafts.remove(nid))
            .unwrap_or_default();
        self.attachment_pool = next_id
            .and_then(|nid| self.attachment_pool_drafts.remove(nid))
            .unwrap_or_default();
        if !self.attachment_pool.entries.is_empty() {
            self.sync_attachments_from_composer();
        }
        self.composer_editor.enter_insert_mode();
        self.btw_editor.enter_insert_mode();
        self.history_scroll = 0;
        self.history_cursor_idx = 0;
        self.history_pinned_msg_id = None;
        self.viewed_chat = match next_id {
            Some(nid) => {
                self.last_viewed_session_id = Some(nid.clone());
                ViewedChat::Session(nid.clone())
            }
            None => ViewedChat::None,
        };
        self.switcher.active_session_id = next_id.map(|id| id.0.clone());
        self.hovered_link = None;
        self.pending_link_click = None;
    }

    pub fn remove_session_drafts(&mut self, session_id: &SessionId) {
        self.session_drafts.remove(session_id);
        self.btw_drafts.remove(session_id);
        self.attachment_drafts.remove(session_id);
        self.attachment_pool_drafts.remove(session_id);
        self.home_guard_approved_sessions.remove(session_id);
        if self.last_viewed_session_id.as_ref() == Some(session_id) {
            self.last_viewed_session_id = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::LifecycleState;

    fn make_session(
        id: &str,
        slot: u16,
        phase: SessionPhase,
        bucket: TriageBucket,
    ) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: bucket == TriageBucket::Parked,
            },
            phase,
            bucket: Some(bucket),
            title: id.to_string(),
            cwd: "/tmp/proj".into(),
            repo_group: "proj".into(),
            message_count: 1,
            touched: true,
            ..Default::default()
        }
    }

    #[test]
    fn frozen_slot_map_holds_during_typing_window() {
        let mut sessions = BTreeMap::new();
        let s1 = make_session("s1", 1, SessionPhase::Working, TriageBucket::Running);
        let s2 = make_session("s2", 2, SessionPhase::Idle, TriageBucket::NeedsDecision);
        sessions.insert(s1.id.clone(), s1.clone());
        sessions.insert(s2.id.clone(), s2.clone());

        let mut frozen = FrozenSlotMap::new();
        // Initial triage order puts NeedsDecision (s2) first, Running (s1) second.
        frozen.sync_from_sessions(&sessions, vec![s2.id.clone(), s1.id.clone()], 1_000);
        assert_eq!(frozen.row_order(), &[s2.id.clone(), s1.id.clone()]);
        assert_eq!(frozen.resolve_slot(1), Some(&s1.id));
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));
        assert_eq!(
            frozen.badge_for(&s1.id),
            Some((SessionPhase::Working, Some(TriageBucket::Running)))
        );

        // User presses a navigation/typing key inside switcher/leader/sidebar at t=1_100.
        frozen.freeze(1_100);
        assert!(frozen.is_frozen(1_100));
        assert!(frozen.is_frozen(2_599));
        assert!(!frozen.is_frozen(2_600));

        // At t=1_500 (within 1,500ms window), s1 transitions Running -> NeedsDecision and
        // would reorder to [s1, s2], and slots would even hypothetically shift.
        let mut s1_next = s1.clone();
        s1_next.phase = SessionPhase::Idle;
        s1_next.bucket = Some(TriageBucket::NeedsDecision);
        s1_next.lifecycle = LifecycleState::Active {
            slot_number: Some(2),
            parked: false,
        };
        let mut s2_next = s2.clone();
        s2_next.lifecycle = LifecycleState::Active {
            slot_number: Some(1),
            parked: false,
        };
        sessions.insert(s1_next.id.clone(), s1_next.clone());
        sessions.insert(s2_next.id.clone(), s2_next.clone());

        frozen.sync_from_sessions(&sessions, vec![s1.id.clone(), s2.id.clone()], 1_500);
        // Row order and jump targets MUST NOT shift during the freeze window!
        assert_eq!(frozen.row_order(), &[s2.id.clone(), s1.id.clone()]);
        assert_eq!(frozen.resolve_slot(1), Some(&s1.id));
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));
        // Status badge updates in place!
        assert_eq!(
            frozen.badge_for(&s1.id),
            Some((SessionPhase::Idle, Some(TriageBucket::NeedsDecision)))
        );
        assert!(frozen.has_pending_updates());

        // Once the 1,500 ms window expires (t=2_600), pending order & slot map flush cleanly.
        assert!(frozen.flush_if_expired(&sessions, vec![s1.id.clone(), s2.id.clone()], 2_600));
        assert_eq!(frozen.row_order(), &[s1.id.clone(), s2.id.clone()]);
        assert_eq!(frozen.resolve_slot(1), Some(&s2.id));
        assert_eq!(frozen.resolve_slot(2), Some(&s1.id));
        assert!(!frozen.has_pending_updates());
    }

    #[test]
    fn archive_during_freeze_tombstones_slot_and_blocks_resolve_slot() {
        let mut sessions = BTreeMap::new();
        let s1 = make_session("s1", 1, SessionPhase::Idle, TriageBucket::Idle);
        let s2 = make_session("s2", 2, SessionPhase::Idle, TriageBucket::Idle);
        sessions.insert(s1.id.clone(), s1.clone());
        sessions.insert(s2.id.clone(), s2.clone());

        let mut frozen = FrozenSlotMap::new();
        frozen.sync_from_sessions(&sessions, vec![s1.id.clone(), s2.id.clone()], 1_000);
        assert_eq!(frozen.resolve_slot(1), Some(&s1.id));
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));

        frozen.freeze(1_100);
        // Archive s1 while frozen.
        let mut s1_arch = s1.clone();
        s1_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 1_200,
            parked_before_archive: false,
        };
        s1_arch.bucket = None;
        sessions.insert(s1_arch.id.clone(), s1_arch);

        frozen.sync_from_sessions(&sessions, vec![s2.id.clone()], 1_200);
        // Row order retains s1 as a tombstone so s2 does not shift up during freeze.
        assert_eq!(frozen.row_order(), &[s1.id.clone(), s2.id.clone()]);
        assert!(frozen.is_tombstoned(&s1.id));
        assert!(!frozen.is_tombstoned(&s2.id));
        // resolve_slot(1) MUST return None for tombstoned s1, while resolve_slot(2) stays s2.
        assert_eq!(frozen.resolve_slot(1), None);
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));

        // After freeze expiry, flush removes tombstoned s1.
        assert!(frozen.flush_if_expired(&sessions, vec![s2.id.clone()], 2_700));
        assert_eq!(frozen.row_order(), std::slice::from_ref(&s2.id));
        assert!(!frozen.is_tombstoned(&s1.id));
        assert_eq!(frozen.resolve_slot(1), None);
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));
    }

    #[test]
    fn filtered_rebuild_preserves_hidden_active_slots_without_hijacking() {
        let mut sessions = BTreeMap::new();
        let s1 = make_session("s1", 1, SessionPhase::Idle, TriageBucket::Idle);
        let s2 = make_session("s2", 2, SessionPhase::Working, TriageBucket::Running);
        let mut s_overflow = make_session("s100", 99, SessionPhase::Working, TriageBucket::Running);
        s_overflow.lifecycle = LifecycleState::Active {
            slot_number: None,
            parked: false,
        };
        sessions.insert(s1.id.clone(), s1.clone());
        sessions.insert(s2.id.clone(), s2.clone());
        sessions.insert(s_overflow.id.clone(), s_overflow.clone());

        let mut frozen = FrozenSlotMap::new();
        // Filter hides s1 (Idle), showing only Running sessions [s2, s100].
        frozen.sync_from_sessions(&sessions, vec![s2.id.clone(), s_overflow.id.clone()], 1_000);
        assert_eq!(frozen.row_order(), &[s2.id.clone(), s_overflow.id.clone()]);
        // Slot 1 MUST remain bound to active s1, and slot_number=None overflow s100
        // MUST NEVER hijack freed/unassigned 1..=99 slots (Spec Locked Design Decision #6).
        assert_eq!(frozen.resolve_slot(1), Some(&s1.id));
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));
        assert_eq!(frozen.resolve_slot(3), None);

        // If hidden s1 is archived during a freeze window, resolve_slot(1) immediately tombstones.
        frozen.freeze(1_100);
        let mut s1_arch = s1.clone();
        s1_arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 1_200,
            parked_before_archive: false,
        };
        sessions.insert(s1_arch.id.clone(), s1_arch);
        frozen.sync_from_sessions(&sessions, vec![s2.id.clone(), s_overflow.id.clone()], 1_200);
        assert_eq!(frozen.resolve_slot(1), None);
        assert_eq!(frozen.resolve_slot(2), Some(&s2.id));
    }

    #[test]
    fn btw_drafts_are_scoped_per_session_and_removed_on_eviction() {
        let s1 = SessionId::from("s1");
        let s2 = SessionId::from("s2");
        let mut view = ClientViewState::new("/tmp/proj".into(), None);

        view.switch_session_draft(Some(&s1));
        view.btw_editor.set_text("note for s1");
        view.btw_editor.cursor = 4;

        view.switch_session_draft(Some(&s2));
        assert!(view.btw_editor.text.is_empty());
        assert_eq!(
            view.btw_drafts.get(&s1).map(|(t, c)| (t.as_str(), *c)),
            Some(("note for s1", 4))
        );
        view.btw_editor.set_text("note for s2");

        view.switch_session_draft(Some(&s1));
        assert_eq!(view.btw_editor.text, "note for s1");
        assert_eq!(view.btw_editor.cursor, 4);
        assert_eq!(
            view.btw_drafts.get(&s2).map(|(t, _)| t.as_str()),
            Some("note for s2")
        );

        view.remove_session_drafts(&s2);
        assert!(!view.btw_drafts.contains_key(&s2));
        view.switch_session_draft(None);
        assert!(view.btw_editor.text.is_empty());
    }

    #[test]
    fn extract_text_handles_double_width_cjk_columns() {
        let lines = vec!["你好世界abc".to_string()];
        let bounds = Rect::new(0, 0, 20, 1);

        let sel_mid = PaneDragSelection {
            pane: PaneId::CenterChat,
            bounds,
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 2,
            head_doc_row: 0,
            head_col: 5,
            head_row: 0,
            active: true,
            has_dragged: true,
        };
        assert_eq!(sel_mid.extract_text(&lines), "好世");

        let sel_tail = PaneDragSelection {
            pane: PaneId::CenterChat,
            bounds,
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 8,
            head_doc_row: 0,
            head_col: 10,
            head_row: 0,
            active: true,
            has_dragged: true,
        };
        assert_eq!(sel_tail.extract_text(&lines), "abc");

        let sel_overlap = PaneDragSelection {
            pane: PaneId::CenterChat,
            bounds,
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 1,
            head_doc_row: 0,
            head_col: 9,
            head_row: 0,
            active: true,
            has_dragged: true,
        };
        assert_eq!(sel_overlap.extract_text(&lines), "你好世界ab");
    }

    #[test]
    fn extract_text_preserves_combining_marks() {
        let lines = vec!["e\u{0301}x\u{0308}".to_string()];
        let bounds = Rect::new(0, 0, 10, 1);

        let sel_first = PaneDragSelection {
            pane: PaneId::CenterChat,
            bounds,
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 0,
            head_doc_row: 0,
            head_col: 0,
            head_row: 0,
            active: true,
            has_dragged: true,
        };
        assert_eq!(sel_first.extract_text(&lines), "e\u{0301}");

        let sel_second = PaneDragSelection {
            pane: PaneId::CenterChat,
            bounds,
            anchor_doc_row: 0,
            anchor_row: 0,
            anchor_col: 1,
            head_doc_row: 0,
            head_col: 1,
            head_row: 0,
            active: true,
            has_dragged: true,
        };
        assert_eq!(sel_second.extract_text(&lines), "x\u{0308}");
    }

    #[test]
    fn is_dragged_requires_active_selection_moved_from_anchor() {
        let bounds = Rect::new(2, 1, 10, 5);
        let mut sel = PaneDragSelection::begin(PaneId::CenterChat, bounds, 4, 2).expect("begin");
        assert!(!sel.is_dragged());

        let _ = sel.update_drag(4, 2);
        assert!(!sel.is_dragged());

        let _ = sel.update_drag(5, 2);
        assert!(sel.is_dragged());

        let _ = sel.update_drag(4, 3);
        assert!(sel.is_dragged());

        let _ = sel.update_drag(4, 2);
        assert!(!sel.is_dragged());

        let _ = sel.update_drag(6, 2);
        sel.active = false;
        assert!(!sel.is_dragged());
    }

    #[test]
    fn unclamped_rows_past_doc_len_do_not_synthesize_drag() {
        let bounds = Rect::new(2, 1, 20, 10);
        let lines = vec!["first line".to_string(), "second line".to_string()];
        let mut sel =
            PaneDragSelection::begin_at(PaneId::CenterChat, bounds, 4, 6, 0).expect("begin");
        assert_eq!(sel.anchor_doc_row, 5);
        assert_eq!(sel.anchor_row, 6);
        assert!(!sel.has_dragged);

        let _ = sel.update_drag_at(4, 6, 0, lines.len());
        assert_eq!(sel.head_doc_row, sel.anchor_doc_row);
        assert!(!sel.is_dragged());
        assert!(!sel.has_dragged);

        let _ = sel.update_drag_at(10, 8, 0, lines.len());
        assert_eq!(sel.head_doc_row, 7);
        assert!(sel.is_dragged());
        assert_eq!(sel.extract_text(&lines), "");
    }
}
