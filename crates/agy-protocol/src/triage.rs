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
        };
        let json = serde_json::to_string(&meta).unwrap();
        let parsed: TriageMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, meta);
    }
}
