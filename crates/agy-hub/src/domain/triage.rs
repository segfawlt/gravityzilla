use std::collections::{BTreeSet, HashSet};

use agy_protocol::session::{LifecycleState, SessionId, SessionPhase, SessionSummaryLite};
use agy_protocol::triage::{TriageActor, TriageAlert};
use agy_protocol::wire::{HubPayload, PatchTriageRequest};

use crate::store::meta_store::MetaState;

pub const MAX_CLUSTER_CHARS: usize = 48;
pub const MAX_WAITING_ON_TARGETS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriagePatchError {
    NotFound,
    Conflict { latest: Box<SessionSummaryLite> },
    Unprocessable(String),
}

pub struct TriageDag;

impl TriageDag {
    pub fn apply_triage_patch(
        meta: &mut MetaState,
        id: &SessionId,
        req: &PatchTriageRequest,
        actor: TriageActor,
        now_ms: u64,
    ) -> Result<SessionSummaryLite, TriagePatchError> {
        let Some(entry) = meta.sessions.get(id) else {
            return Err(TriagePatchError::NotFound);
        };

        if entry.lifecycle.is_archived() || req.expected_triage_rev != entry.triage.rev {
            let latest = entry.to_summary_lite(&meta.toast_engine);
            return Err(TriagePatchError::Conflict {
                latest: Box::new(latest),
            });
        }

        let next_cluster = match &req.cluster {
            None => None,
            Some(None) => Some(None),
            Some(Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Some(None)
                } else if trimmed.chars().count() > MAX_CLUSTER_CHARS {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "cluster exceeds {MAX_CLUSTER_CHARS} characters"
                    )));
                } else {
                    Some(Some(trimmed.to_string()))
                }
            }
        };

        let resolved_waiting_on = if let Some(ref targets) = req.waiting_on {
            if targets.len() > MAX_WAITING_ON_TARGETS {
                return Err(TriagePatchError::Unprocessable(format!(
                    "waiting_on exceeds maximum of {MAX_WAITING_ON_TARGETS} targets"
                )));
            }
            let mut canonical = BTreeSet::new();
            for raw_target in targets {
                let Some(target_id) = meta.resolve_session_id(raw_target.as_str()) else {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "missing waiting_on target: {raw_target}"
                    )));
                };
                if &target_id == id {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "self-link rejected: {id} cannot wait on itself"
                    )));
                }
                let Some(target) = meta.sessions.get(&target_id) else {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "missing waiting_on target: {raw_target}"
                    )));
                };
                if !target.lifecycle.is_active() {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "archived waiting_on target rejected: {target_id}"
                    )));
                }
                if matches!(target.phase, SessionPhase::Failed | SessionPhase::Aborted) {
                    return Err(TriagePatchError::Unprocessable(format!(
                        "target_already_settled_or_failed: {target_id} is {:?}",
                        target.phase
                    )));
                }
                canonical.insert(target_id);
            }

            if let Some(cycle_path) = detect_cycle(meta, id, &canonical) {
                let rendered = cycle_path
                    .iter()
                    .map(SessionId::as_str)
                    .collect::<Vec<_>>()
                    .join(" -> ");
                return Err(TriagePatchError::Unprocessable(format!(
                    "waiting_on cycle detected: {rendered}"
                )));
            }
            Some(canonical)
        } else {
            None
        };

        let entry = meta
            .sessions
            .get_mut(id)
            .ok_or(TriagePatchError::NotFound)?;

        let mut changed = false;
        if let Some(parked_val) = req.parked
            && let LifecycleState::Active { ref mut parked, .. } = entry.lifecycle
        {
            if *parked != parked_val {
                *parked = parked_val;
                changed = true;
            }
            if parked_val {
                if entry.triage.alert.take().is_some() {
                    changed = true;
                }
                if entry.triage.heavy_next {
                    entry.triage.heavy_next = false;
                    changed = true;
                }
            }
        }
        if let Some(disp_val) = req.disposition {
            if entry.triage.disposition != disp_val {
                entry.triage.disposition = disp_val;
                changed = true;
            }
            if disp_val.is_some()
                && req.parked.is_none()
                && let LifecycleState::Active { ref mut parked, .. } = entry.lifecycle
                && *parked
            {
                *parked = false;
                changed = true;
            }
        }
        if let Some(heavy_next_val) = req.heavy_next {
            let effective_heavy = if entry.lifecycle.is_parked() {
                false
            } else {
                heavy_next_val
            };
            if entry.triage.heavy_next != effective_heavy {
                entry.triage.heavy_next = effective_heavy;
                changed = true;
            }
        }
        if let Some(cluster_val) = next_cluster
            && entry.triage.cluster != cluster_val
        {
            entry.triage.cluster = cluster_val;
            changed = true;
        }
        if let Some(targets) = resolved_waiting_on {
            if let Some(TriageAlert::BlockerFailed { ref session_id }) = entry.triage.alert
                && !targets.contains(session_id)
            {
                entry.triage.alert = None;
                changed = true;
            } else if entry.lifecycle.is_parked()
                && !targets.is_empty()
                && matches!(entry.triage.alert, Some(TriageAlert::UnblockedBy { .. }))
            {
                entry.triage.alert = None;
                changed = true;
            }
            if entry.triage.waiting_on != targets {
                entry.triage.waiting_on = targets;
                changed = true;
            }
        }

        if !changed {
            return Ok(entry.to_summary_lite(&meta.toast_engine));
        }

        entry.triage.rev = entry.triage.rev.saturating_add(1);
        entry.triage.updated_by = actor;
        entry.triage.updated_at_ms = now_ms;
        entry.rev = entry.rev.saturating_add(1);
        entry.updated_at_ms = now_ms;

        let summary = entry.to_summary_lite(&meta.toast_engine);
        meta.mark_dirty(true);
        meta.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        Ok(summary)
    }

    pub fn on_turn_started(meta: &mut MetaState, id: &SessionId, now_ms: u64) -> bool {
        let Some(entry) = meta.sessions.get_mut(id) else {
            return false;
        };
        if !entry.triage.heavy_next && entry.triage.disposition.is_none() {
            return false;
        }
        entry.triage.heavy_next = false;
        entry.triage.disposition = None;
        entry.triage.rev = entry.triage.rev.saturating_add(1);
        entry.triage.updated_by = TriageActor::SystemDag;
        entry.triage.updated_at_ms = now_ms;
        true
    }

    pub fn settle_on_turn_completed(
        meta: &mut MetaState,
        blocker_id: &SessionId,
        now_ms: u64,
    ) -> Vec<SessionSummaryLite> {
        prune_and_unblock_dependents(meta, blocker_id, now_ms)
    }

    pub fn prune_on_archive_or_delete(
        meta: &mut MetaState,
        blocker_id: &SessionId,
        now_ms: u64,
    ) -> Vec<SessionSummaryLite> {
        prune_and_unblock_dependents(meta, blocker_id, now_ms)
    }

    pub fn settle_on_blocker_failed_or_aborted(
        meta: &mut MetaState,
        blocker_id: &SessionId,
        now_ms: u64,
    ) -> Vec<SessionSummaryLite> {
        let dependent_ids: Vec<(SessionId, bool)> = meta
            .sessions
            .iter()
            .filter(|(sid, entry)| {
                *sid != blocker_id && entry.triage.waiting_on.contains(blocker_id)
            })
            .map(|(sid, entry)| (sid.clone(), entry.lifecycle.is_active()))
            .collect();

        if dependent_ids.is_empty() {
            return Vec::new();
        }

        let mut updated = Vec::new();
        let mut any_changed = false;
        for (dep_id, is_active) in dependent_ids {
            let summary_opt = {
                let Some(entry) = meta.sessions.get_mut(&dep_id) else {
                    continue;
                };
                match entry.lifecycle {
                    LifecycleState::Active { ref mut parked, .. } => {
                        *parked = false;
                    }
                    LifecycleState::Archived {
                        ref mut parked_before_archive,
                        ..
                    } => {
                        *parked_before_archive = false;
                    }
                }
                entry.triage.alert = Some(TriageAlert::BlockerFailed {
                    session_id: blocker_id.clone(),
                });
                entry.triage.rev = entry.triage.rev.saturating_add(1);
                entry.triage.updated_by = TriageActor::SystemDag;
                entry.triage.updated_at_ms = now_ms;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now_ms;
                any_changed = true;
                is_active.then(|| entry.to_summary_lite(&meta.toast_engine))
            };
            if let Some(summary) = summary_opt {
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                updated.push(summary);
            }
        }
        if any_changed {
            meta.mark_dirty(true);
        }
        updated
    }
}

fn prune_and_unblock_dependents(
    meta: &mut MetaState,
    blocker_id: &SessionId,
    now_ms: u64,
) -> Vec<SessionSummaryLite> {
    let dependent_ids: Vec<(SessionId, bool)> = meta
        .sessions
        .iter()
        .filter(|(sid, entry)| {
            *sid != blocker_id && entry.triage.waiting_on.contains(blocker_id)
        })
        .map(|(sid, entry)| (sid.clone(), entry.lifecycle.is_active()))
        .collect();

    if dependent_ids.is_empty() {
        return Vec::new();
    }

    let mut updated = Vec::new();
    let mut any_changed = false;
    for (dep_id, is_active) in dependent_ids {
        let has_other_failed_blocker = meta.sessions.get(&dep_id).is_some_and(|e| {
            e.triage.waiting_on.iter().any(|tid| {
                tid != blocker_id
                    && meta
                        .sessions
                        .get(tid)
                        .is_some_and(|t| matches!(t.phase, SessionPhase::Failed | SessionPhase::Aborted))
            })
        });
        let summary_opt = {
            let Some(entry) = meta.sessions.get_mut(&dep_id) else {
                continue;
            };
            if !entry.triage.waiting_on.remove(blocker_id) {
                continue;
            }
            let was_failed_by_blocker = matches!(
                &entry.triage.alert,
                Some(TriageAlert::BlockerFailed { session_id }) if session_id == blocker_id
            );
            let mut promoted_unblocked = false;
            if entry.triage.waiting_on.is_empty() {
                entry.triage.disposition = None;
                match entry.lifecycle {
                    LifecycleState::Active { ref mut parked, .. } => {
                        *parked = false;
                        if !has_other_failed_blocker {
                            entry.triage.alert = Some(TriageAlert::UnblockedBy {
                                session_id: blocker_id.clone(),
                            });
                            promoted_unblocked = true;
                        }
                    }
                    LifecycleState::Archived {
                        ref mut parked_before_archive,
                        ..
                    } if *parked_before_archive => {
                        *parked_before_archive = false;
                        entry.triage.alert = Some(TriageAlert::UnblockedBy {
                            session_id: blocker_id.clone(),
                        });
                        promoted_unblocked = true;
                    }
                    _ => {}
                }
            }
            if !promoted_unblocked
                && was_failed_by_blocker
                && !has_other_failed_blocker
                && !entry.lifecycle.is_parked()
            {
                entry.triage.alert = Some(TriageAlert::UnblockedBy {
                    session_id: blocker_id.clone(),
                });
            }
            entry.triage.rev = entry.triage.rev.saturating_add(1);
            entry.triage.updated_by = TriageActor::SystemDag;
            entry.triage.updated_at_ms = now_ms;
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now_ms;
            any_changed = true;
            is_active.then(|| entry.to_summary_lite(&meta.toast_engine))
        };
        if let Some(summary) = summary_opt {
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            updated.push(summary);
        }
    }
    if any_changed {
        meta.mark_dirty(true);
    }
    updated
}

fn detect_cycle(
    meta: &MetaState,
    origin: &SessionId,
    new_targets: &BTreeSet<SessionId>,
) -> Option<Vec<SessionId>> {
    let mut visited = HashSet::new();
    let mut path = vec![origin.clone()];
    for target in new_targets {
        if dfs_reaches_origin(meta, origin, target, &mut visited, &mut path) {
            return Some(path);
        }
    }
    None
}

fn dfs_reaches_origin(
    meta: &MetaState,
    origin: &SessionId,
    current: &SessionId,
    visited: &mut HashSet<SessionId>,
    path: &mut Vec<SessionId>,
) -> bool {
    if current == origin {
        path.push(current.clone());
        return true;
    }
    if !visited.insert(current.clone()) {
        return false;
    }
    let Some(entry) = meta.sessions.get(current) else {
        return false;
    };
    if !entry.lifecycle.is_active() {
        return false;
    }
    path.push(current.clone());
    for next in &entry.triage.waiting_on {
        if dfs_reaches_origin(meta, origin, next, visited, path) {
            return true;
        }
    }
    path.pop();
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::server_config::PiAgyConfig;
    use agy_protocol::triage::TriageBucket;
    use crate::store::meta_store::SessionMetaEntry;

    fn add_session(
        meta: &mut MetaState,
        id: &str,
        slot: u16,
        phase: SessionPhase,
        parked: bool,
        message_count: usize,
    ) -> SessionId {
        let sid = SessionId::from(id);
        meta.insert_session(SessionMetaEntry {
            id: sid.clone(),
            rev: 1,
            title: id.to_string(),
            repo_group: "repo".into(),
            cwd: "/tmp/repo".into(),
            lifecycle: LifecycleState::Active {
                slot_number: Some(slot),
                parked,
            },
            phase,
            message_count,
            model_id: "gemini-helium".into(),
            model_name: "Gemini Helium".into(),
            ..Default::default()
        });
        sid
    }

    #[test]
    fn triage_dag_rejects_cycles_aborted_failed_allows_active_idle_and_auto_promotes_parked() {
        let mut meta = MetaState::new(1, PiAgyConfig::default(), 1_000);
        let mut rx = meta.tx.subscribe();

        let s_a = add_session(&mut meta, "sess-1", 1, SessionPhase::Idle, true, 1);
        let s_idle_with_msgs = add_session(&mut meta, "sess-2", 2, SessionPhase::Idle, true, 5);
        let s_working = add_session(&mut meta, "sess-3", 3, SessionPhase::Working, false, 1);
        let s_waiting = add_session(&mut meta, "sess-4", 4, SessionPhase::WaitingInput, false, 2);
        let s_failed = add_session(&mut meta, "sess-5", 5, SessionPhase::Failed, false, 1);
        let s_aborted = add_session(&mut meta, "sess-6", 6, SessionPhase::Aborted, false, 1);
        let s_archived = add_session(&mut meta, "sess-7", 7, SessionPhase::Idle, false, 0);
        meta.archive_session(&s_archived, 1_050).unwrap();

        // 1. Conflict (409) on stale expected_triage_rev, returning latest summary.
        let err_rev = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 99,
                parked: Some(false),
                cluster: None,
                waiting_on: None,
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            1_100,
        )
        .unwrap_err();
        assert!(matches!(err_rev, TriagePatchError::Conflict { latest } if latest.triage.rev == 1));

        // 2. Conflict (409) on Archived session.
        let err_arch = TriageDag::apply_triage_patch(
            &mut meta,
            &s_archived,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(false),
                cluster: None,
                waiting_on: None,
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            1_100,
        )
        .unwrap_err();
        assert!(matches!(err_arch, TriagePatchError::Conflict { .. }));

        // 3. Reject >48 char cluster, >16 waiting_on, self-link, missing, archived, failed, aborted.
        let err_cluster = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: None,
                cluster: Some(Some("x".repeat(49))),
                waiting_on: None,
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            1_100,
        )
        .unwrap_err();
        assert!(matches!(err_cluster, TriagePatchError::Unprocessable(_)));

        let many: BTreeSet<SessionId> = (1..=17)
            .map(|i| SessionId::from(format!("sess-x{i}")))
            .collect();
        let err_too_many = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: None,
                cluster: None,
                waiting_on: Some(many),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            1_100,
        )
        .unwrap_err();
        assert!(matches!(err_too_many, TriagePatchError::Unprocessable(_)));

        for bad_target in [&s_a, &SessionId::from("missing"), &s_archived, &s_failed, &s_aborted] {
            let err = TriageDag::apply_triage_patch(
                &mut meta,
                &s_a,
                &PatchTriageRequest {
                    expected_triage_rev: 1,
                    parked: None,
                    cluster: None,
                    waiting_on: Some(BTreeSet::from([bad_target.clone()])),
                    heavy_next: None,
                    disposition: None,
                },
                TriageActor::ManualTui,
                1_100,
            )
            .unwrap_err();
            assert!(
                matches!(err, TriagePatchError::Unprocessable(_)),
                "expected 422 for target {bad_target}"
            );
        }

        // 4. R2: Allows linking to Active Idle (even with message_count > 0 & parked == true), Working, and WaitingInput.
        let patched_a = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(true),
                cluster: Some(Some("  auth-flow  ".into())),
                waiting_on: Some(BTreeSet::from([
                    s_idle_with_msgs.clone(),
                    s_working.clone(),
                    s_waiting.clone(),
                ])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::OrganizerAgent {
                caller_session_id: SessionId::from("sess-99"),
            },
            1_200,
        )
        .unwrap();
        assert_eq!(patched_a.triage.rev, 2);
        assert_eq!(patched_a.triage.cluster.as_deref(), Some("auth-flow"));
        assert_eq!(patched_a.triage.waiting_on.len(), 3);
        assert_eq!(patched_a.bucket, Some(TriageBucket::Parked));

        // 5. Cycle detection: sess-2 -> sess-3 -> sess-1 when sess-1 already waits on sess-2.
        let err_cycle = TriageDag::apply_triage_patch(
            &mut meta,
            &s_idle_with_msgs,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: None,
                cluster: None,
                waiting_on: Some(BTreeSet::from([s_a.clone()])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            1_250,
        )
        .unwrap_err();
        assert!(
            matches!(err_cycle, TriagePatchError::Unprocessable(ref msg) if msg.contains("cycle")),
            "expected cycle error, got {err_cycle:?}"
        );

        // 6. Reactive settlement: completing s_idle_with_msgs removes it from s_a, keeping s_a parked because s_working & s_waiting remain.
        let u1 = TriageDag::settle_on_turn_completed(&mut meta, &s_idle_with_msgs, 1_300);
        assert_eq!(u1.len(), 1);
        assert!(u1[0].lifecycle.is_parked());
        assert_eq!(u1[0].triage.waiting_on.len(), 2);
        assert_eq!(u1[0].triage.alert, None);

        // Archiving s_waiting removes it too, leaving only s_working.
        let u2 = TriageDag::prune_on_archive_or_delete(&mut meta, &s_waiting, 1_400);
        assert_eq!(u2.len(), 1);
        assert!(u2[0].lifecycle.is_parked());
        assert_eq!(u2[0].triage.waiting_on, BTreeSet::from([s_working.clone()]));

        // Completing the final blocker s_working auto-promotes parked s_a to NeedsDecision with UnblockedBy!
        let u3 = TriageDag::settle_on_turn_completed(&mut meta, &s_working, 1_500);
        assert_eq!(u3.len(), 1);
        assert!(!u3[0].lifecycle.is_parked());
        assert!(u3[0].triage.waiting_on.is_empty());
        assert_eq!(
            u3[0].triage.alert,
            Some(TriageAlert::UnblockedBy {
                session_id: s_working.clone()
            })
        );
        assert_eq!(u3[0].bucket, Some(TriageBucket::NeedsDecision));
        assert_eq!(u3[0].triage.updated_by, TriageActor::SystemDag);

        // Verify SessionUpsert events were broadcast (no ACP prompts spawned).
        let mut saw_unblocked_upsert = false;
        while let Ok(env) = rx.try_recv() {
            if let HubPayload::SessionUpsert { session } = env.payload
                && session.id == s_a
                && matches!(session.triage.alert, Some(TriageAlert::UnblockedBy { .. }))
            {
                saw_unblocked_upsert = true;
            }
        }
        assert!(saw_unblocked_upsert);

        // 7. BlockerFailed settlement retains waiting_on, unparks, and promotes to NeedsDecision.
        let s_dep = add_session(&mut meta, "sess-8", 8, SessionPhase::Idle, true, 0);
        let s_blk = add_session(&mut meta, "sess-9", 9, SessionPhase::Working, false, 1);
        TriageDag::apply_triage_patch(
            &mut meta,
            &s_dep,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(true),
                cluster: Some(Some("   ".into())), // empty whitespace normalizes to None
                waiting_on: Some(BTreeSet::from([s_blk.clone()])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::RemoteClient,
            1_600,
        )
        .unwrap();
        assert_eq!(meta.sessions[&s_dep].triage.cluster, None);

        let failed_updates = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &s_blk, 1_700);
        assert_eq!(failed_updates.len(), 1);
        assert!(!failed_updates[0].lifecycle.is_parked());
        assert_eq!(failed_updates[0].triage.waiting_on, BTreeSet::from([s_blk.clone()]));
        assert_eq!(
            failed_updates[0].triage.alert,
            Some(TriageAlert::BlockerFailed { session_id: s_blk })
        );
        assert_eq!(failed_updates[0].bucket, Some(TriageBucket::NeedsDecision));

        // 8. waiting_on accepts ACP session UUIDs (canonicalizing to sess-*) and archived dependents
        // prune deleted/settled blockers cleanly before unarchive.
        let s_acp_dep = add_session(&mut meta, "sess-10", 10, SessionPhase::Idle, true, 0);
        let s_acp_blk = add_session(&mut meta, "sess-11", 11, SessionPhase::Working, false, 1);
        assert!(meta.bind_acp_session_id(&s_acp_blk, Some("acp-uuid-11".into())));

        let linked_by_uuid = TriageDag::apply_triage_patch(
            &mut meta,
            &s_acp_dep,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(true),
                cluster: None,
                waiting_on: Some(BTreeSet::from([SessionId::from("acp-uuid-11")])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::OrganizerAgent {
                caller_session_id: s_acp_dep.clone(),
            },
            1_800,
        )
        .unwrap();
        assert_eq!(
            linked_by_uuid.triage.waiting_on,
            BTreeSet::from([s_acp_blk.clone()])
        );

        // Archive s_acp_dep while parked waiting on s_acp_blk, then complete s_acp_blk, then unarchive s_acp_dep.
        meta.archive_session(&s_acp_dep, 1_850).unwrap();
        let _ = TriageDag::settle_on_turn_completed(&mut meta, &s_acp_blk, 1_900);
        let restored = meta.unarchive_session(&s_acp_dep, 1_950).unwrap();
        assert!(restored.triage.waiting_on.is_empty());
        assert!(!restored.lifecycle.is_parked());
        assert_eq!(restored.triage.alert, Some(TriageAlert::UnblockedBy {
            session_id: s_acp_blk
        }));
        assert_eq!(restored.bucket, Some(TriageBucket::NeedsDecision));
    }

    #[test]
    fn triage_dag_transitions_blocker_failed_to_unblocked_by_on_retry_success() {
        let mut meta = MetaState::new(1, PiAgyConfig::default(), 2_000);
        let s_a = add_session(&mut meta, "sess-a", 1, SessionPhase::Idle, true, 0);
        let s_b = add_session(&mut meta, "sess-b", 2, SessionPhase::Working, false, 1);
        let s_c = add_session(&mut meta, "sess-c", 3, SessionPhase::Working, false, 1);

        // Case 1: A waits on B only. B fails -> unparked + BlockerFailed(B). Retried B succeeds -> UnblockedBy(B).
        TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(true),
                cluster: None,
                waiting_on: Some(BTreeSet::from([s_b.clone()])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            2_100,
        )
        .unwrap();
        let failed = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &s_b, 2_200);
        assert_eq!(failed.len(), 1);
        assert!(!failed[0].lifecycle.is_parked());
        assert_eq!(
            failed[0].triage.alert,
            Some(TriageAlert::BlockerFailed {
                session_id: s_b.clone()
            })
        );

        let recovered = TriageDag::settle_on_turn_completed(&mut meta, &s_b, 2_300);
        assert_eq!(recovered.len(), 1);
        assert!(!recovered[0].lifecycle.is_parked());
        assert!(recovered[0].triage.waiting_on.is_empty());
        assert_eq!(
            recovered[0].triage.alert,
            Some(TriageAlert::UnblockedBy {
                session_id: s_b.clone()
            })
        );

        // Re-parking with non-empty waiting_on clears stale UnblockedBy alert.
        let reparked = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: recovered[0].triage.rev,
                parked: Some(true),
                cluster: None,
                waiting_on: Some(BTreeSet::from([s_b.clone(), s_c.clone()])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            2_400,
        )
        .unwrap();
        assert_eq!(reparked.triage.alert, None);

        // Case 2: If C is also Failed, completing B must NOT overwrite BlockerFailed with UnblockedBy.
        meta.sessions.get_mut(&s_c).unwrap().phase = SessionPhase::Failed;
        let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &s_b, 2_500);
        let still_failed = TriageDag::settle_on_turn_completed(&mut meta, &s_b, 2_600);
        assert_eq!(
            still_failed[0].triage.alert,
            Some(TriageAlert::BlockerFailed {
                session_id: s_b.clone()
            })
        );
    }

    #[test]
    fn board_triage_heavy_next_disposition_unpark_unblock_and_turn_start() {
        use agy_protocol::triage::BoardDisposition;

        let mut meta = MetaState::new(1, PiAgyConfig::default(), 3_000);
        let s_a = add_session(&mut meta, "sess-board-a", 1, SessionPhase::Idle, false, 0);
        let s_b = add_session(&mut meta, "sess-board-b", 2, SessionPhase::Working, false, 1);

        // Set heavy_next and disposition=Later.
        let p1 = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: None,
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: Some(Some(BoardDisposition::Later)),
            },
            TriageActor::ManualTui,
            3_100,
        )
        .unwrap();
        assert!(p1.triage.heavy_next);
        assert_eq!(p1.triage.disposition, Some(BoardDisposition::Later));
        assert_eq!(p1.triage.rev, 2);

        // No-op patch does not bump rev.
        let p_noop = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 2,
                parked: None,
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: Some(Some(BoardDisposition::Later)),
            },
            TriageActor::ManualTui,
            3_150,
        )
        .unwrap();
        assert_eq!(p_noop.triage.rev, 2);

        // Parking clears heavy_next.
        let p_parked = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 2,
                parked: Some(true),
                cluster: None,
                waiting_on: None,
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            3_200,
        )
        .unwrap();
        assert!(p_parked.lifecycle.is_parked());
        assert!(!p_parked.triage.heavy_next);
        assert_eq!(p_parked.triage.rev, 3);

        // Setting disposition=Done while parked and req.parked=None unparks cleanly.
        let p_done = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 3,
                parked: None,
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: Some(Some(BoardDisposition::Done)),
            },
            TriageActor::ManualTui,
            3_300,
        )
        .unwrap();
        assert!(!p_done.lifecycle.is_parked());
        assert!(p_done.triage.heavy_next);
        assert_eq!(p_done.triage.disposition, Some(BoardDisposition::Done));

        // Link A -> B, then settle B -> clears A's disposition.
        let p_wait = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: p_done.triage.rev,
                parked: None,
                cluster: None,
                waiting_on: Some(BTreeSet::from([s_b.clone()])),
                heavy_next: None,
                disposition: None,
            },
            TriageActor::ManualTui,
            3_400,
        )
        .unwrap();
        assert_eq!(p_wait.triage.disposition, Some(BoardDisposition::Done));
        let unblocked = TriageDag::settle_on_turn_completed(&mut meta, &s_b, 3_500);
        assert_eq!(unblocked.len(), 1);
        assert_eq!(unblocked[0].triage.disposition, None);

        // on_turn_started clears both heavy_next and disposition and bumps triage.rev.
        let p_rearm = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: unblocked[0].triage.rev,
                parked: None,
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: Some(Some(BoardDisposition::Later)),
            },
            TriageActor::ManualTui,
            3_600,
        )
        .unwrap();
        assert!(TriageDag::on_turn_started(&mut meta, &s_a, 3_700));
        let entry = &meta.sessions[&s_a];
        assert!(!entry.triage.heavy_next);
        assert_eq!(entry.triage.disposition, None);
        assert_eq!(entry.triage.rev, p_rearm.triage.rev + 1);
        assert_eq!(entry.triage.updated_by, TriageActor::SystemDag);
        // Second call is a no-op returning false.
        assert!(!TriageDag::on_turn_started(&mut meta, &s_a, 3_800));
    }

    #[test]
    fn board_triage_1000_sessions_perf_probe() {
        use agy_protocol::triage::BoardDisposition;

        let mut meta = MetaState::new(1, PiAgyConfig::default(), 4_000);
        let ids: Vec<SessionId> = (0..1_000)
            .map(|i| add_session(&mut meta, &format!("sess-p-{i}"), (i % 9) as u16 + 1, SessionPhase::Idle, false, 0))
            .collect();

        let start = std::time::Instant::now();
        for (i, sid) in ids.iter().enumerate() {
            let rev = meta.sessions[sid].triage.rev;
            let disp = if i % 2 == 0 {
                BoardDisposition::Later
            } else {
                BoardDisposition::Done
            };
            TriageDag::apply_triage_patch(
                &mut meta,
                sid,
                &PatchTriageRequest {
                    expected_triage_rev: rev,
                    parked: None,
                    cluster: None,
                    waiting_on: None,
                    heavy_next: Some(true),
                    disposition: Some(Some(disp)),
                },
                TriageActor::ManualTui,
                4_100,
            )
            .unwrap();
            assert!(TriageDag::on_turn_started(&mut meta, sid, 4_200));
        }
        let elapsed = start.elapsed();
        eprintln!("board_triage_1000_sessions_perf_probe: elapsed={elapsed:?}");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "1000-session triage patch + on_turn_started took too long: {elapsed:?}"
        );
    }

    #[test]
    fn rf3a_unparked_waiter_unblocks_to_needs_decision() {
        use agy_protocol::triage::{BoardColumn, BoardDisposition, derive_board_column};

        let mut meta = MetaState::new(1, PiAgyConfig::default(), 5_000);
        let s_w = add_session(&mut meta, "sess-rf3a-w", 1, SessionPhase::Idle, false, 0);
        let s_b = add_session(&mut meta, "sess-rf3a-b", 2, SessionPhase::Working, false, 1);

        let patched = TriageDag::apply_triage_patch(
            &mut meta,
            &s_w,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(false),
                cluster: None,
                waiting_on: Some(BTreeSet::from([s_b.clone()])),
                heavy_next: None,
                disposition: Some(Some(BoardDisposition::Done)),
            },
            TriageActor::ManualTui,
            5_100,
        )
        .unwrap();
        assert!(!patched.lifecycle.is_parked());
        assert!(!patched.unread_done);
        assert_eq!(patched.triage.disposition, Some(BoardDisposition::Done));

        let unblocked = TriageDag::settle_on_turn_completed(&mut meta, &s_b, 5_200);
        assert_eq!(unblocked.len(), 1);
        let w = &unblocked[0];
        assert!(w.triage.waiting_on.is_empty());
        assert_eq!(w.triage.disposition, None);
        assert_eq!(
            w.triage.alert,
            Some(TriageAlert::UnblockedBy {
                session_id: s_b.clone()
            })
        );
        assert_eq!(derive_board_column(w), Some(BoardColumn::NeedsDecision));
    }

    #[test]
    fn rf3b_parked_session_clamps_heavy_next_false() {
        let mut meta = MetaState::new(1, PiAgyConfig::default(), 6_000);
        let s_a = add_session(&mut meta, "sess-rf3b-a", 1, SessionPhase::Idle, false, 0);

        let res1 = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: 1,
                parked: Some(true),
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: None,
            },
            TriageActor::ManualTui,
            6_100,
        )
        .unwrap();
        assert!(res1.lifecycle.is_parked());
        assert!(!res1.triage.heavy_next);

        let res2 = TriageDag::apply_triage_patch(
            &mut meta,
            &s_a,
            &PatchTriageRequest {
                expected_triage_rev: res1.triage.rev,
                parked: None,
                cluster: None,
                waiting_on: None,
                heavy_next: Some(true),
                disposition: None,
            },
            TriageActor::ManualTui,
            6_200,
        )
        .unwrap();
        assert!(res2.lifecycle.is_parked());
        assert!(!res2.triage.heavy_next);
    }
}
