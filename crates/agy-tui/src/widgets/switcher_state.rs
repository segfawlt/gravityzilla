use agy_protocol::session::{SessionPhase, SessionSummaryLite};
use agy_protocol::wire::normalize_lexical_path;
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const TYPING_FREEZE_WINDOW_MS: u64 = 1_500;

fn normalize_clean_path_for_mode(path: &Path, is_remote: bool) -> PathBuf {
    if !is_remote
        && let Ok(canon) = std::fs::canonicalize(path)
    {
        return canon;
    }
    normalize_lexical_path(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitcherMode {
    Sessions { query: String },
    FolderWorktree { path_query: String },
    WebChats { query: String },
    StatusFilter { tag: String },
    ActionCommand { cmd: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherRow {
    pub session_id: String,
    pub indent_fork: bool,
    pub tombstoned: bool,
    pub score: u32,
}

pub fn parse_switcher_query(raw: &str) -> SwitcherMode {
    if let Some(rest) = raw.strip_prefix('/') {
        SwitcherMode::FolderWorktree {
            path_query: rest.to_string(),
        }
    } else if let Some(rest) = raw.strip_prefix('@') {
        SwitcherMode::WebChats {
            query: rest.to_string(),
        }
    } else if let Some(rest) = raw.strip_prefix('#') {
        SwitcherMode::StatusFilter {
            tag: rest.to_string(),
        }
    } else if let Some(rest) = raw.strip_prefix('>') {
        SwitcherMode::ActionCommand {
            cmd: rest.to_string(),
        }
    } else {
        SwitcherMode::Sessions {
            query: raw.to_string(),
        }
    }
}

pub fn should_auto_reap_on_switch_away(session: &SessionSummaryLite) -> bool {
    session.message_count == 0
        && !session.touched
        && session.phase == SessionPhase::Idle
        && session.quota_resume_at_ms.is_none()
}

pub struct SwitcherState {
    pub query: String,
    pub selected_idx: usize,
    pub empty_expanded: bool,
    pub show_archived: bool,
    pub preview_expanded_narrow: bool,
    pub active_session_id: Option<String>,
    pub is_remote: bool,
    rows: Vec<SwitcherRow>,
    hidden_empty_count: usize,
    last_interaction_ms: Option<u64>,
    pending_sessions: Option<Vec<SessionSummaryLite>>,
    matcher: Matcher,
}

impl std::fmt::Debug for SwitcherState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitcherState")
            .field("query", &self.query)
            .field("selected_idx", &self.selected_idx)
            .field("empty_expanded", &self.empty_expanded)
            .field("show_archived", &self.show_archived)
            .field("preview_expanded_narrow", &self.preview_expanded_narrow)
            .field("rows", &self.rows)
            .field("hidden_empty_count", &self.hidden_empty_count)
            .finish()
    }
}

impl Clone for SwitcherState {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            selected_idx: self.selected_idx,
            empty_expanded: self.empty_expanded,
            show_archived: self.show_archived,
            preview_expanded_narrow: self.preview_expanded_narrow,
            active_session_id: self.active_session_id.clone(),
            is_remote: self.is_remote,
            rows: self.rows.clone(),
            hidden_empty_count: self.hidden_empty_count,
            last_interaction_ms: self.last_interaction_ms,
            pending_sessions: self.pending_sessions.clone(),
            matcher: Matcher::new(Config::DEFAULT),
        }
    }
}

impl Default for SwitcherState {
    fn default() -> Self {
        Self::new()
    }
}

impl SwitcherState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            selected_idx: 0,
            empty_expanded: true,
            show_archived: false,
            preview_expanded_narrow: false,
            active_session_id: None,
            is_remote: false,
            rows: Vec::new(),
            hidden_empty_count: 0,
            last_interaction_ms: None,
            pending_sessions: None,
            matcher: Matcher::new(Config::DEFAULT),
        }
    }

    pub fn open_with_seed(&mut self, seed: &str, sessions: &[SessionSummaryLite], now_ms: u64) {
        self.query = seed.to_string();
        self.selected_idx = 0;
        self.show_archived = false;
        self.pending_sessions = None;
        self.last_interaction_ms = Some(now_ms);
        self.rebuild(sessions);
    }

    pub fn set_query(&mut self, query: String, sessions: &[SessionSummaryLite], now_ms: u64) {
        self.query = query;
        self.selected_idx = 0;
        self.last_interaction_ms = Some(now_ms);
        self.rebuild(sessions);
    }

    pub fn touch_interaction(&mut self, now_ms: u64) {
        self.last_interaction_ms = Some(now_ms);
    }

    pub fn move_selection(&mut self, delta: isize, now_ms: u64) {
        self.last_interaction_ms = Some(now_ms);
        if self.rows.is_empty() {
            self.selected_idx = 0;
            return;
        }
        self.selected_idx =
            (self.selected_idx as isize + delta).clamp(0, (self.rows.len() - 1) as isize) as usize;
    }

    pub fn jump_repo_section(
        &mut self,
        delta: isize,
        sessions: &[SessionSummaryLite],
        now_ms: u64,
    ) {
        self.last_interaction_ms = Some(now_ms);
        if self.rows.is_empty() {
            self.selected_idx = 0;
            return;
        }
        let mut section_starts = Vec::new();
        let mut prev_group: Option<&str> = None;
        for (idx, row) in self.rows.iter().enumerate() {
            let group = sessions
                .iter()
                .find(|s| s.id.as_str() == row.session_id)
                .map(|s| s.repo_group.as_str())
                .unwrap_or("");
            if prev_group != Some(group) {
                section_starts.push(idx);
                prev_group = Some(group);
            }
        }
        if section_starts.len() <= 1 {
            self.selected_idx = section_starts[0];
            return;
        }
        let cur_sec = section_starts
            .iter()
            .rposition(|&start| start <= self.selected_idx)
            .unwrap_or(0);
        let next_sec = (cur_sec as isize + delta).rem_euclid(section_starts.len() as isize) as usize;
        self.selected_idx = section_starts[next_sec];
    }

    pub fn is_frozen(&self, now_ms: u64) -> bool {
        self.last_interaction_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < TYPING_FREEZE_WINDOW_MS)
    }

    pub fn has_pending_updates(&self) -> bool {
        self.pending_sessions.is_some()
    }

    pub fn ingest_live_sessions(&mut self, sessions: Vec<SessionSummaryLite>, now_ms: u64) {
        if self.is_frozen(now_ms) {
            let live_ids: HashSet<&str> = sessions
                .iter()
                .filter(|s| self.show_archived || !s.lifecycle.is_archived())
                .map(|s| s.id.as_str())
                .collect();
            for row in &mut self.rows {
                if !live_ids.contains(row.session_id.as_str()) {
                    row.tombstoned = true;
                }
            }
            self.pending_sessions = Some(sessions);
        } else {
            self.pending_sessions = None;
            self.rebuild(&sessions);
        }
    }

    pub fn flush_pending(&mut self, _now_ms: u64) {
        self.last_interaction_ms = None;
        if let Some(pending) = self.pending_sessions.take() {
            self.rebuild(&pending);
        }
    }

    pub fn force_refresh(&mut self, sessions: &[SessionSummaryLite]) {
        self.last_interaction_ms = None;
        self.pending_sessions = None;
        self.rebuild(sessions);
    }

    pub fn toggle_empty_expanded(&mut self, sessions: &[SessionSummaryLite]) {
        self.empty_expanded = !self.empty_expanded;
        self.rebuild(sessions);
    }

    pub fn toggle_show_archived(&mut self, sessions: &[SessionSummaryLite]) {
        self.show_archived = !self.show_archived;
        self.selected_idx = 0;
        self.rebuild(sessions);
    }

    pub fn visible_rows(&self) -> (&[SwitcherRow], usize) {
        (&self.rows, self.hidden_empty_count)
    }

    pub fn try_digit_jump(&self, ch: char, sessions: &[SessionSummaryLite]) -> Option<String> {
        if !self.query.is_empty() {
            return None;
        }
        let slot = ch.to_digit(10)? as u16;
        if slot == 0 {
            return None;
        }
        sessions
            .iter()
            .find(|s| {
                (self.show_archived || !s.lifecycle.is_archived())
                    && s.lifecycle.slot_number() == Some(slot)
            })
            .map(|s| s.id.0.clone())
    }

    fn rebuild(&mut self, sessions: &[SessionSummaryLite]) {
        let mode = parse_switcher_query(&self.query);
        let (mut needle_buf, mut hay_buf) = (Vec::new(), Vec::new());
        let (mut hidden_empty, mut rows) = (0usize, Vec::new());
        let (needle, tag_filter) = match &mode {
            SwitcherMode::Sessions { query } => (query.as_str(), None),
            SwitcherMode::StatusFilter { tag } => ("", Some(tag.to_ascii_lowercase())),
            _ => ("", None),
        };
        let active_id = self.active_session_id.as_deref();
        for s in sessions {
            let archived = s.lifecycle.is_archived();
            if archived && !self.show_archived {
                continue;
            }
            let is_active = active_id == Some(s.id.as_str());
            let is_empty = !archived && should_auto_reap_on_switch_away(s);
            if is_empty
                && !is_active
                && !self.empty_expanded
                && needle.is_empty()
                && tag_filter.is_none()
            {
                hidden_empty += 1;
                continue;
            }
            if let Some(ref tag) = tag_filter {
                let phase_str = match s.phase {
                    SessionPhase::Idle => "idle",
                    SessionPhase::Working => "working run",
                    SessionPhase::WaitingInput => "waiting input",
                    SessionPhase::Aborted => "aborted",
                    SessionPhase::Failed => "failed error",
                };
                if !(tag == "empty" && is_empty) && !phase_str.contains(tag.as_str()) {
                    continue;
                }
            }
            let needle_lc = needle.to_lowercase();
            let score = if needle_lc.is_empty() {
                0
            } else {
                let quota_tag = if s.quota_resume_at_ms.is_some() {
                    "quota wait"
                } else {
                    ""
                };
                let hay = format!(
                    "{} {} {} {} {}",
                    s.title,
                    s.repo_group,
                    s.cwd,
                    s.git.branch.as_deref().unwrap_or(""),
                    quota_tag
                );
                let Some(sc) = self.matcher.fuzzy_match(
                    Utf32Str::new(&hay, &mut hay_buf),
                    Utf32Str::new(&needle_lc, &mut needle_buf),
                ) else {
                    continue;
                };
                u32::from(sc)
            };
            rows.push(SwitcherRow {
                session_id: s.id.0.clone(),
                indent_fork: s.parent_id.is_some(),
                tombstoned: false,
                score,
            });
        }
        if !needle.is_empty() {
            rows.sort_by_key(|a| Reverse(a.score));
        } else if tag_filter.is_none()
            && !self.show_archived
            && let Some(aid) = active_id
        {
            let by_id: HashMap<&str, &SessionSummaryLite> =
                sessions.iter().map(|s| (s.id.as_str(), s)).collect();
            let active_cwd_norm = by_id
                .get(aid)
                .map(|s| normalize_clean_path_for_mode(Path::new(&s.cwd), self.is_remote));
            let mut folder_max: HashMap<PathBuf, u64> = HashMap::new();
            for r in &rows {
                if let Some(s) = by_id.get(r.session_id.as_str()) {
                    let norm = normalize_clean_path_for_mode(Path::new(&s.cwd), self.is_remote);
                    folder_max
                        .entry(norm)
                        .and_modify(|m| *m = (*m).max(s.updated_at_ms))
                        .or_insert(s.updated_at_ms);
                }
            }
            rows.sort_by_key(|r| {
                let Some(s) = by_id.get(r.session_id.as_str()) else {
                    return (3u8, 0u8, Reverse(0u64), String::new());
                };
                if s.id.as_str() == aid
                    || matches!(s.phase, SessionPhase::Working | SessionPhase::WaitingInput)
                {
                    let sub = u8::from(s.id.as_str() != aid);
                    (0u8, sub, Reverse(u64::MAX), String::new())
                } else {
                    let norm = normalize_clean_path_for_mode(Path::new(&s.cwd), self.is_remote);
                    if active_cwd_norm.as_ref().is_some_and(|ac| *ac == norm) {
                        (1u8, 0u8, Reverse(u64::MAX), norm.display().to_string())
                    } else {
                        let gmax = folder_max.get(&norm).copied().unwrap_or(0);
                        (2u8, 0u8, Reverse(gmax), norm.display().to_string())
                    }
                }
            });
        }
        self.rows = rows;
        self.hidden_empty_count = hidden_empty;
        if self.selected_idx >= self.rows.len() {
            self.selected_idx = self.rows.len().saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{
        EffortLevel, GitSummary, LifecycleState, MarginPreview, PermissionMode, SessionId,
    };

    fn make_session(
        id: &str,
        slot: u16,
        title: &str,
        msg_count: usize,
        phase: SessionPhase,
    ) -> SessionSummaryLite {
        SessionSummaryLite {
            id: SessionId::from(id),
            rev: 1,
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked: false,
            },
            title: title.to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/repo".to_string(),
            parent_id: None,
            phase,
            started_work_at_ms: None,
            updated_at_ms: 100,
            message_count: msg_count,
            touched: msg_count > 0,
            model_id: "m1".to_string(),
            model_name: "Gemini".to_string(),
            desired_effort: EffortLevel::Medium,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: None,
            queued_switch: None,
            context_tokens: 0,
            max_context_tokens: 100_000,
            git: GitSummary::default(),
            margin_preview: MarginPreview::default(),
            last_message_preview: None,
            ..Default::default()
        }
    }

    #[test]
    fn parse_modes_and_auto_reap() {
        assert_eq!(
            parse_switcher_query("fix"),
            SwitcherMode::Sessions {
                query: "fix".into()
            }
        );
        assert_eq!(
            parse_switcher_query("/proj"),
            SwitcherMode::FolderWorktree {
                path_query: "proj".into()
            }
        );
        assert_eq!(
            parse_switcher_query("@web"),
            SwitcherMode::WebChats {
                query: "web".into()
            }
        );
        assert_eq!(
            parse_switcher_query("#work"),
            SwitcherMode::StatusFilter {
                tag: "work".into()
            }
        );
        assert_eq!(
            parse_switcher_query(">new"),
            SwitcherMode::ActionCommand {
                cmd: "new".into()
            }
        );
        let empty = make_session("e", 1, "(empty)", 0, SessionPhase::Idle);
        let busy = make_session("b", 2, "busy", 0, SessionPhase::Working);
        let used = make_session("u", 3, "used", 2, SessionPhase::Idle);
        assert!(should_auto_reap_on_switch_away(&empty));
        assert!(!should_auto_reap_on_switch_away(&busy));
        assert!(!should_auto_reap_on_switch_away(&used));
        let mut st = SwitcherState::new();
        st.open_with_seed("#empty", &[empty, used], 100);
        assert_eq!(st.visible_rows().0.len(), 1);
        assert_eq!(st.visible_rows().0[0].session_id, "e");
    }

    #[test]
    fn typing_freeze_tombstones_instead_of_reordering() {
        let mut st = SwitcherState::new();
        let s1 = make_session("s1", 1, "Alpha", 2, SessionPhase::Idle);
        let s2 = make_session("s2", 2, "Beta", 2, SessionPhase::Idle);
        let empty = make_session("e1", 3, "(empty)", 0, SessionPhase::Idle);
        st.open_with_seed("", &[s1.clone(), s2, empty], 1_000);
        assert_eq!(st.visible_rows().0.len(), 3);
        assert_eq!(st.visible_rows().1, 0);
        st.ingest_live_sessions(vec![s1], 1_500);
        assert_eq!(st.visible_rows().0.len(), 3);
        assert!(!st.visible_rows().0[0].tombstoned);
        assert!(st.visible_rows().0[1].tombstoned);
        assert!(st.visible_rows().0[2].tombstoned);
        st.flush_pending(3_000);
        assert_eq!(st.visible_rows().0.len(), 1);
        assert_eq!(st.visible_rows().0[0].session_id, "s1");
    }

    #[test]
    fn empty_expanded_defaults_true_and_toggle_collapses_empty_rows() {
        let mut st = SwitcherState::new();
        assert!(st.empty_expanded);
        let active = make_session("s1", 1, "Active", 2, SessionPhase::Idle);
        let empty = make_session("e1", 2, "(empty)", 0, SessionPhase::Idle);
        let sessions = vec![active, empty];
        st.active_session_id = Some("s1".into());
        st.open_with_seed("", &sessions, 1_000);
        assert_eq!(st.visible_rows().0.len(), 2);
        assert_eq!(st.visible_rows().1, 0);
        st.toggle_empty_expanded(&sessions);
        assert!(!st.empty_expanded);
        assert_eq!(st.visible_rows().0.len(), 1);
        assert_eq!(st.visible_rows().0[0].session_id, "s1");
        assert_eq!(st.visible_rows().1, 1);
    }

    #[test]
    fn toggle_show_archived_includes_and_resets_on_open() {
        let s1 = make_session("s1", 1, "Active", 2, SessionPhase::Idle);
        let mut arch = make_session("s2", 2, "Archived", 2, SessionPhase::Idle);
        arch.lifecycle = LifecycleState::Archived {
            archived_at_ms: 50,
            parked_before_archive: false,
        };
        let sessions = vec![s1, arch];
        let mut st = SwitcherState::new();
        st.open_with_seed("", &sessions, 100);
        assert!(!st.show_archived);
        assert_eq!(st.visible_rows().0.len(), 1);
        assert_eq!(st.try_digit_jump('1', &sessions), Some("s1".to_string()));
        assert_eq!(st.try_digit_jump('2', &sessions), None);
        st.toggle_show_archived(&sessions);
        assert!(st.show_archived);
        assert_eq!(st.selected_idx, 0);
        assert_eq!(st.visible_rows().0.len(), 2);
        assert!(st.visible_rows().0.iter().any(|r| r.session_id == "s2"));
        assert_eq!(st.try_digit_jump('2', &sessions), None);
        st.open_with_seed("", &sessions, 200);
        assert!(!st.show_archived);
        assert_eq!(st.visible_rows().0.len(), 1);
    }

    #[test]
    fn jump_repo_section_wraps_across_groups() {
        let (mut a1, mut a2, mut b1, mut c1) = (
            make_session("a1", 1, "A1", 2, SessionPhase::Idle),
            make_session("a2", 2, "A2", 2, SessionPhase::Idle),
            make_session("b1", 3, "B1", 2, SessionPhase::Idle),
            make_session("c1", 4, "C1", 2, SessionPhase::Idle),
        );
        a1.repo_group = "alpha".into();
        a2.repo_group = "alpha".into();
        b1.repo_group = "beta".into();
        c1.repo_group = "gamma".into();
        let sessions = vec![a1, a2, b1, c1];
        let mut st = SwitcherState::new();
        st.open_with_seed("", &sessions, 100);
        st.jump_repo_section(1, &sessions, 200);
        assert_eq!(st.selected_idx, 2);
        st.jump_repo_section(1, &sessions, 300);
        assert_eq!(st.selected_idx, 3);
        st.jump_repo_section(1, &sessions, 400);
        assert_eq!(st.selected_idx, 0);
        st.jump_repo_section(-1, &sessions, 500);
        assert_eq!(st.selected_idx, 3);
    }
}
