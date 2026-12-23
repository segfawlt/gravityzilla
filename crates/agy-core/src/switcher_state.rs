use crate::types::{SessionPhase, SessionSummary};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::collections::HashSet;

pub const TYPING_FREEZE_WINDOW_MS: u64 = 1_500;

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

pub fn should_auto_reap_on_switch_away(session: &SessionSummary) -> bool {
    session.message_count == 0 && !session.touched && session.phase == SessionPhase::Idle
}

pub struct SwitcherState {
    pub query: String,
    pub selected_idx: usize,
    pub empty_expanded: bool,
    pub preview_expanded_narrow: bool,
    rows: Vec<SwitcherRow>,
    hidden_empty_count: usize,
    last_interaction_ms: Option<u64>,
    pending_sessions: Option<Vec<SessionSummary>>,
    matcher: Matcher,
}

impl std::fmt::Debug for SwitcherState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitcherState")
            .field("query", &self.query)
            .field("selected_idx", &self.selected_idx)
            .field("empty_expanded", &self.empty_expanded)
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
            preview_expanded_narrow: self.preview_expanded_narrow,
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
            empty_expanded: false,
            preview_expanded_narrow: false,
            rows: Vec::new(),
            hidden_empty_count: 0,
            last_interaction_ms: None,
            pending_sessions: None,
            matcher: Matcher::new(Config::DEFAULT),
        }
    }

    pub fn open_with_seed(&mut self, seed: &str, sessions: &[SessionSummary], now_ms: u64) {
        self.query = seed.to_string();
        self.selected_idx = 0;
        self.pending_sessions = None;
        self.last_interaction_ms = Some(now_ms);
        self.rebuild(sessions);
    }

    pub fn set_query(&mut self, query: String, sessions: &[SessionSummary], now_ms: u64) {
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
        let max_idx = (self.rows.len() - 1) as isize;
        let next = (self.selected_idx as isize + delta).clamp(0, max_idx);
        self.selected_idx = next as usize;
    }

    pub fn is_frozen(&self, now_ms: u64) -> bool {
        self.last_interaction_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < TYPING_FREEZE_WINDOW_MS)
    }

    pub fn has_pending_updates(&self) -> bool {
        self.pending_sessions.is_some()
    }

    pub fn ingest_live_sessions(&mut self, sessions: Vec<SessionSummary>, now_ms: u64) {
        if self.is_frozen(now_ms) {
            let live_ids: HashSet<&str> = sessions
                .iter()
                .filter(|s| !s.archived)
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

    pub fn force_refresh(&mut self, sessions: &[SessionSummary]) {
        self.last_interaction_ms = None;
        self.pending_sessions = None;
        self.rebuild(sessions);
    }

    pub fn toggle_empty_expanded(&mut self, sessions: &[SessionSummary]) {
        self.empty_expanded = !self.empty_expanded;
        self.rebuild(sessions);
    }

    pub fn visible_rows(&self) -> (&[SwitcherRow], usize) {
        (&self.rows, self.hidden_empty_count)
    }

    pub fn try_digit_jump(&self, ch: char, sessions: &[SessionSummary]) -> Option<String> {
        if !self.query.is_empty() {
            return None;
        }
        let slot = ch.to_digit(10)? as usize;
        if slot == 0 {
            return None;
        }
        sessions
            .iter()
            .find(|s| !s.archived && s.slot_number == slot)
            .map(|s| s.id.clone())
    }

    fn rebuild(&mut self, sessions: &[SessionSummary]) {
        let mode = parse_switcher_query(&self.query);
        let mut needle_buf = Vec::new();
        let mut hay_buf = Vec::new();
        let mut hidden_empty = 0usize;
        let mut rows = Vec::new();

        let (needle, tag_filter) = match &mode {
            SwitcherMode::Sessions { query } => (query.as_str(), None),
            SwitcherMode::StatusFilter { tag } => ("", Some(tag.to_ascii_lowercase())),
            _ => ("", None),
        };

        for s in sessions {
            if s.archived {
                continue;
            }
            let is_empty = should_auto_reap_on_switch_away(s);
            if is_empty && !self.empty_expanded && needle.is_empty() && tag_filter.is_none() {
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
                let matches_empty = tag == "empty" && is_empty;
                if !matches_empty && !phase_str.contains(tag.as_str()) {
                    continue;
                }
            }

            let score = if needle.is_empty() {
                0
            } else {
                let hay = format!(
                    "{} {} {} {}",
                    s.title,
                    s.repo_group,
                    s.cwd,
                    s.git.branch.as_deref().unwrap_or("")
                );
                let hay_u32 = Utf32Str::new(&hay, &mut hay_buf);
                let needle_u32 = Utf32Str::new(needle, &mut needle_buf);
                let Some(sc) = self.matcher.fuzzy_match(hay_u32, needle_u32) else {
                    continue;
                };
                u32::from(sc)
            };

            rows.push(SwitcherRow {
                session_id: s.id.clone(),
                indent_fork: s.parent_id.is_some(),
                tombstoned: false,
                score,
            });
        }

        if !needle.is_empty() {
            rows.sort_by_key(|a| std::cmp::Reverse(a.score));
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
    use crate::types::{EffortLevel, GitSummary, MarginSummary, PermissionMode};

    fn make_session(
        id: &str,
        slot: usize,
        title: &str,
        msg_count: usize,
        phase: SessionPhase,
    ) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            slot_number: slot,
            title: title.to_string(),
            repo_group: "gravityzilla".to_string(),
            cwd: "/tmp/repo".to_string(),
            parent_id: None,
            phase,
            started_work_at_ms: None,
            updated_at_ms: 100,
            message_count: msg_count,
            touched: msg_count > 0,
            archived: false,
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
            margin: MarginSummary::default(),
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
            SwitcherMode::ActionCommand { cmd: "new".into() }
        );

        let empty = make_session("e", 1, "(empty)", 0, SessionPhase::Idle);
        let busy = make_session("b", 2, "busy", 0, SessionPhase::Working);
        let used = make_session("u", 3, "used", 2, SessionPhase::Idle);
        assert!(should_auto_reap_on_switch_away(&empty));
        assert!(!should_auto_reap_on_switch_away(&busy));
        assert!(!should_auto_reap_on_switch_away(&used));

        let mut st = SwitcherState::new();
        st.open_with_seed("#empty", &[empty.clone(), used.clone()], 100);
        let (rows, _) = st.visible_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, "e");
    }

    #[test]
    fn typing_freeze_tombstones_instead_of_reordering() {
        let mut st = SwitcherState::new();
        let s1 = make_session("s1", 1, "Alpha", 2, SessionPhase::Idle);
        let s2 = make_session("s2", 2, "Beta", 2, SessionPhase::Idle);
        let empty = make_session("e1", 3, "(empty)", 0, SessionPhase::Idle);

        st.open_with_seed("", &[s1.clone(), s2.clone(), empty], 1_000);
        let (rows, hidden) = st.visible_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(hidden, 1);

        st.ingest_live_sessions(vec![s1.clone()], 1_500);
        let (rows, _) = st.visible_rows();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].tombstoned);
        assert!(rows[1].tombstoned);

        st.flush_pending(3_000);
        let (rows, _) = st.visible_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, "s1");
    }
}
