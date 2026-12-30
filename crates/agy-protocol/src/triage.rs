use crate::session::{LifecycleState, SessionId, SessionPhase};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageBucket {
    NeedsDecision,
    Running,
    Parked,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardDisposition {
    Later,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardColumn {
    NeedsDecision,
    Running,
    Waiting,
    Later,
    Done,
    Parked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriageAlert {
    UnblockedBy { session_id: SessionId },
    BlockerFailed { session_id: SessionId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TriageActor {
    #[default]
    ManualTui,
    RemoteClient,
    OrganizerAgent {
        caller_session_id: SessionId,
    },
    SystemDag,
}

fn default_triage_rev() -> u64 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageMeta {
    #[serde(default = "default_triage_rev")]
    pub rev: u64,
    #[serde(default)]
    pub cluster: Option<String>,
    #[serde(default)]
    pub waiting_on: BTreeSet<SessionId>,
    #[serde(default)]
    pub alert: Option<TriageAlert>,
    #[serde(default)]
    pub updated_by: TriageActor,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub heavy_next: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<BoardDisposition>,
}

impl Default for TriageMeta {
    fn default() -> Self {
        Self {
            rev: 1,
            cluster: None,
            waiting_on: BTreeSet::new(),
            alert: None,
            updated_by: TriageActor::ManualTui,
            updated_at_ms: 0,
            heavy_next: false,
            disposition: None,
        }
    }
}

pub fn derive_triage_bucket(
    lifecycle: &LifecycleState,
    phase: SessionPhase,
    has_pending_prompt: bool,
    unread_done: bool,
    has_bg_tasks: bool,
    alert: Option<&TriageAlert>,
) -> Option<TriageBucket> {
    derive_triage_bucket_with_outcome(
        lifecycle,
        phase,
        has_pending_prompt,
        unread_done,
        has_bg_tasks,
        alert,
        None,
    )
}

pub fn derive_triage_bucket_with_outcome(
    lifecycle: &LifecycleState,
    phase: SessionPhase,
    has_pending_prompt: bool,
    unread_done: bool,
    has_bg_tasks: bool,
    alert: Option<&TriageAlert>,
    outcome_kind: Option<&str>,
) -> Option<TriageBucket> {
    let LifecycleState::Active { parked, .. } = lifecycle else {
        return None;
    };
    if has_pending_prompt
        || matches!(phase, SessionPhase::WaitingInput | SessionPhase::Failed)
        || matches!(alert, Some(TriageAlert::BlockerFailed { .. }))
    {
        return Some(TriageBucket::NeedsDecision);
    }
    if phase == SessionPhase::Working || has_bg_tasks {
        return Some(TriageBucket::Running);
    }
    if *parked {
        return Some(TriageBucket::Parked);
    }
    if unread_done
        || matches!(alert, Some(TriageAlert::UnblockedBy { .. }))
        || (phase == SessionPhase::Idle && matches!(outcome_kind, Some("needs_input" | "blocked")))
    {
        return Some(TriageBucket::NeedsDecision);
    }
    Some(TriageBucket::Idle)
}

pub fn derive_board_column(s: &crate::session::SessionSummaryLite) -> Option<BoardColumn> {
    if !s.lifecycle.is_active() {
        return None;
    }
    if s.has_pending_prompt
        || matches!(s.phase, SessionPhase::WaitingInput | SessionPhase::Failed)
        || matches!(s.triage.alert, Some(TriageAlert::BlockerFailed { .. }))
    {
        return Some(BoardColumn::NeedsDecision);
    }
    if s.phase == SessionPhase::Working || s.bg_tasks.iter().any(|t| t.running) {
        return Some(BoardColumn::Running);
    }
    if s.quota_resume_at_ms.is_some() {
        return Some(BoardColumn::Waiting);
    }
    if !s.triage.waiting_on.is_empty() {
        return Some(BoardColumn::Waiting);
    }
    if s.lifecycle.is_parked() {
        return Some(BoardColumn::Parked);
    }
    if s.triage.disposition == Some(BoardDisposition::Done) {
        return Some(BoardColumn::Done);
    }
    if s.triage.disposition == Some(BoardDisposition::Later) {
        return Some(BoardColumn::Later);
    }
    if s.unread_done
        || matches!(s.triage.alert, Some(TriageAlert::UnblockedBy { .. }))
        || (s.phase == SessionPhase::Idle
            && matches!(
                s.margin_preview.outcome_kind.as_deref(),
                Some("needs_input" | "blocked")
            ))
    {
        return Some(BoardColumn::NeedsDecision);
    }
    Some(BoardColumn::Later)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(parked: bool) -> LifecycleState {
        LifecycleState::Active {
            slot_number: Some(1),
            parked,
        }
    }

    fn archived(parked_before_archive: bool) -> LifecycleState {
        LifecycleState::Archived {
            archived_at_ms: 1_000,
            parked_before_archive,
        }
    }

    #[test]
    fn archived_always_derives_none() {
        let blocker_failed = TriageAlert::BlockerFailed {
            session_id: SessionId::from("sess-2"),
        };
        let unblocked = TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-2"),
        };

        for parked_before in [false, true] {
            for phase in [
                SessionPhase::Idle,
                SessionPhase::Working,
                SessionPhase::WaitingInput,
                SessionPhase::Aborted,
                SessionPhase::Failed,
            ] {
                assert_eq!(
                    derive_triage_bucket(
                        &archived(parked_before),
                        phase,
                        true,
                        true,
                        true,
                        Some(&blocker_failed)
                    ),
                    None
                );
                assert_eq!(
                    derive_triage_bucket(
                        &archived(parked_before),
                        phase,
                        false,
                        false,
                        false,
                        Some(&unblocked)
                    ),
                    None
                );
            }
        }
    }

    #[test]
    fn waiting_input_failed_pending_prompt_and_blocker_failed_derive_needs_decision() {
        let blocker_failed = TriageAlert::BlockerFailed {
            session_id: SessionId::from("sess-9"),
        };

        for parked in [false, true] {
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::WaitingInput,
                    false,
                    false,
                    false,
                    None,
                ),
                Some(TriageBucket::NeedsDecision)
            );
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Failed,
                    false,
                    false,
                    false,
                    None,
                ),
                Some(TriageBucket::NeedsDecision)
            );
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Idle,
                    true,
                    false,
                    false,
                    None,
                ),
                Some(TriageBucket::NeedsDecision)
            );
            // Pending prompt / BlockerFailed wins even over Working + bg tasks + parked.
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Working,
                    true,
                    false,
                    true,
                    None,
                ),
                Some(TriageBucket::NeedsDecision)
            );
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Working,
                    false,
                    false,
                    true,
                    Some(&blocker_failed),
                ),
                Some(TriageBucket::NeedsDecision)
            );
        }
    }

    #[test]
    fn working_or_bg_tasks_derive_running_even_when_parked() {
        let unblocked = TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-3"),
        };
        for parked in [false, true] {
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Working,
                    false,
                    true,
                    false,
                    Some(&unblocked),
                ),
                Some(TriageBucket::Running)
            );
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Idle,
                    false,
                    false,
                    true,
                    None,
                ),
                Some(TriageBucket::Running)
            );
            assert_eq!(
                derive_triage_bucket(
                    &active(parked),
                    SessionPhase::Aborted,
                    false,
                    true,
                    true,
                    Some(&unblocked),
                ),
                Some(TriageBucket::Running)
            );
        }
    }

    #[test]
    fn parked_overrides_unread_done_and_unblocked_by_when_idle() {
        let unblocked = TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-4"),
        };
        assert_eq!(
            derive_triage_bucket(
                &active(true),
                SessionPhase::Idle,
                false,
                false,
                false,
                None,
            ),
            Some(TriageBucket::Parked)
        );
        assert_eq!(
            derive_triage_bucket(
                &active(true),
                SessionPhase::Idle,
                false,
                true,
                false,
                Some(&unblocked),
            ),
            Some(TriageBucket::Parked)
        );
        assert_eq!(
            derive_triage_bucket(
                &active(true),
                SessionPhase::Aborted,
                false,
                false,
                false,
                None,
            ),
            Some(TriageBucket::Parked)
        );
    }

    #[test]
    fn unread_done_or_unblocked_by_when_unparked_derives_needs_decision() {
        let unblocked = TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-5"),
        };
        assert_eq!(
            derive_triage_bucket(
                &active(false),
                SessionPhase::Idle,
                false,
                true,
                false,
                None,
            ),
            Some(TriageBucket::NeedsDecision)
        );
        assert_eq!(
            derive_triage_bucket(
                &active(false),
                SessionPhase::Idle,
                false,
                false,
                false,
                Some(&unblocked),
            ),
            Some(TriageBucket::NeedsDecision)
        );
        assert_eq!(
            derive_triage_bucket(
                &active(false),
                SessionPhase::Aborted,
                false,
                true,
                false,
                None,
            ),
            Some(TriageBucket::NeedsDecision)
        );
    }

    #[test]
    fn default_unparked_idle_and_aborted_without_alerts_derive_idle() {
        assert_eq!(
            derive_triage_bucket(
                &active(false),
                SessionPhase::Idle,
                false,
                false,
                false,
                None,
            ),
            Some(TriageBucket::Idle)
        );
        assert_eq!(
            derive_triage_bucket(
                &active(false),
                SessionPhase::Aborted,
                false,
                false,
                false,
                None,
            ),
            Some(TriageBucket::Idle)
        );
    }

    #[test]
    fn outcome_kind_needs_input_or_blocked_keeps_unparked_idle_in_needs_decision() {
        for kind in ["needs_input", "blocked"] {
            assert_eq!(
                derive_triage_bucket_with_outcome(
                    &active(false),
                    SessionPhase::Idle,
                    false,
                    false,
                    false,
                    None,
                    Some(kind),
                ),
                Some(TriageBucket::NeedsDecision)
            );
            assert_eq!(
                derive_triage_bucket_with_outcome(
                    &active(true),
                    SessionPhase::Idle,
                    false,
                    false,
                    false,
                    None,
                    Some(kind),
                ),
                Some(TriageBucket::Parked)
            );
            assert_eq!(
                derive_triage_bucket_with_outcome(
                    &active(false),
                    SessionPhase::Working,
                    false,
                    false,
                    false,
                    None,
                    Some(kind),
                ),
                Some(TriageBucket::Running)
            );
            assert_eq!(
                derive_triage_bucket_with_outcome(
                    &active(false),
                    SessionPhase::Aborted,
                    false,
                    false,
                    false,
                    None,
                    Some(kind),
                ),
                Some(TriageBucket::Idle)
            );
            assert_eq!(
                derive_triage_bucket_with_outcome(
                    &archived(false),
                    SessionPhase::Idle,
                    false,
                    false,
                    false,
                    None,
                    Some(kind),
                ),
                None
            );
        }
        assert_eq!(
            derive_triage_bucket_with_outcome(
                &active(false),
                SessionPhase::Idle,
                false,
                false,
                false,
                None,
                Some("done"),
            ),
            Some(TriageBucket::Idle)
        );
    }

    #[test]
    fn triage_types_serde_roundtrip() {
        let meta = TriageMeta {
            rev: 3,
            cluster: Some("auth".to_string()),
            waiting_on: BTreeSet::from([SessionId::from("sess-1"), SessionId::from("sess-2")]),
            alert: Some(TriageAlert::UnblockedBy {
                session_id: SessionId::from("sess-1"),
            }),
            updated_by: TriageActor::OrganizerAgent {
                caller_session_id: SessionId::from("sess-9"),
            },
            updated_at_ms: 123_456,
            heavy_next: true,
            disposition: Some(BoardDisposition::Later),
        };
        let json = serde_json::to_string(&meta).unwrap();
        let parsed: TriageMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn legacy_triage_meta_json_defaults_board_fields() {
        let legacy = r#"{"rev":2,"cluster":"core","waiting_on":[],"alert":null,"updated_by":{"type":"manual_tui"},"updated_at_ms":42}"#;
        let parsed: TriageMeta = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.rev, 2);
        assert_eq!(parsed.cluster.as_deref(), Some("core"));
        assert!(!parsed.heavy_next);
        assert_eq!(parsed.disposition, None);
    }

    #[test]
    fn derive_board_column_truth_table_all_9_branches() {
        use crate::session::{BgTaskInfo, SessionSummaryLite};

        let base = || SessionSummaryLite {
            id: SessionId::from("sess-b"),
            lifecycle: active(false),
            phase: SessionPhase::Idle,
            ..Default::default()
        };

        // 1. Archived -> None (even with everything urgent set).
        let mut s = base();
        s.lifecycle = archived(false);
        s.has_pending_prompt = true;
        s.phase = SessionPhase::WaitingInput;
        assert_eq!(derive_board_column(&s), None);

        // 2. Pending prompt / WaitingInput / Failed / BlockerFailed -> NeedsDecision (even if Working/Waiting/Parked).
        let mut s = base();
        s.phase = SessionPhase::Working;
        s.triage.waiting_on.insert(SessionId::from("sess-w"));
        s.lifecycle = active(true);
        s.has_pending_prompt = true;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        let mut s = base();
        s.phase = SessionPhase::WaitingInput;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        let mut s = base();
        s.phase = SessionPhase::Failed;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        let mut s = base();
        s.phase = SessionPhase::Working;
        s.triage.alert = Some(TriageAlert::BlockerFailed {
            session_id: SessionId::from("sess-f"),
        });
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        // 3. Working or running bg task -> Running (even if waiting_on/parked/done).
        let mut s = base();
        s.phase = SessionPhase::Working;
        s.triage.waiting_on.insert(SessionId::from("sess-w"));
        s.lifecycle = active(true);
        s.triage.disposition = Some(BoardDisposition::Done);
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Running));

        let mut s = base();
        s.bg_tasks.push(BgTaskInfo {
            id: "bg-1".into(),
            description: "build".into(),
            running: true,
            updated_at_ms: 1,
        });
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Running));

        // Non-running bg task does not force Running.
        let mut s = base();
        s.bg_tasks.push(BgTaskInfo {
            id: "bg-2".into(),
            description: "done-build".into(),
            running: false,
            updated_at_ms: 1,
        });
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Later));

        // 4. Non-empty waiting_on -> Waiting (wins over Parked/Done/Later/unread_done).
        let mut s = base();
        s.triage.waiting_on.insert(SessionId::from("sess-w"));
        s.lifecycle = active(true);
        s.triage.disposition = Some(BoardDisposition::Done);
        s.unread_done = true;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Waiting));

        // 5. Parked -> Parked (wins over Done/Later/unread_done/UnblockedBy).
        let mut s = base();
        s.lifecycle = active(true);
        s.triage.disposition = Some(BoardDisposition::Done);
        s.unread_done = true;
        s.triage.alert = Some(TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-u"),
        });
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Parked));

        // 6. disposition == Some(Done) -> Done (wins over unread_done/UnblockedBy).
        let mut s = base();
        s.triage.disposition = Some(BoardDisposition::Done);
        s.unread_done = true;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Done));

        // 7. disposition == Some(Later) -> Later (wins over unread_done/needs_input).
        let mut s = base();
        s.triage.disposition = Some(BoardDisposition::Later);
        s.unread_done = true;
        s.margin_preview.outcome_kind = Some("needs_input".into());
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Later));

        // 8. unread_done / UnblockedBy / Idle+(needs_input|blocked) -> NeedsDecision.
        let mut s = base();
        s.unread_done = true;
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        let mut s = base();
        s.triage.alert = Some(TriageAlert::UnblockedBy {
            session_id: SessionId::from("sess-u"),
        });
        assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));

        for kind in ["needs_input", "blocked"] {
            let mut s = base();
            s.margin_preview.outcome_kind = Some(kind.into());
            assert_eq!(derive_board_column(&s), Some(BoardColumn::NeedsDecision));
        }

        // 9. Fallback -> Later (clean Idle or Aborted).
        assert_eq!(derive_board_column(&base()), Some(BoardColumn::Later));
        let mut s = base();
        s.phase = SessionPhase::Aborted;
        s.margin_preview.outcome_kind = Some("needs_input".into());
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Later));

        // 10. Active Idle waiting on quota reset -> Waiting (TriageBucket::Idle when unread_done=false).
        let mut s = base();
        s.quota_resume_at_ms = Some(123_456);
        assert_eq!(derive_board_column(&s), Some(BoardColumn::Waiting));
        assert_eq!(
            derive_triage_bucket(&s.lifecycle, s.phase, false, false, false, None),
            Some(TriageBucket::Idle)
        );
    }
}
