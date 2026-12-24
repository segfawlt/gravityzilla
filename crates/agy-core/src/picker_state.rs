use crate::quota::primary_remaining_pct;
use crate::types::{
    EffortLevel, ModelEntry, QueuedModelSwitch, QuotaSnapshot, SessionPhase, SessionSummary,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerConfigTab {
    #[default]
    Models,
    Providers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchDecision {
    AppliedImmediate {
        model_id: String,
        effective_effort: EffortLevel,
    },
    QueuedNextTurn(QueuedModelSwitch),
    BlockedLocked {
        locked_by: String,
    },
    BlockedQuotaZero {
        model_id: String,
    },
}

pub fn clamp_effort(desired: EffortLevel, supported: &[EffortLevel]) -> EffortLevel {
    if supported.is_empty() || supported.contains(&desired) {
        return desired;
    }
    supported
        .iter()
        .copied()
        .filter(|e| *e <= desired)
        .max()
        .unwrap_or_else(|| supported.iter().copied().min().unwrap_or(desired))
}

pub fn step_effort_in_list(
    current: EffortLevel,
    supported: &[EffortLevel],
    delta: isize,
) -> EffortLevel {
    let list: &[EffortLevel] = if supported.is_empty() {
        &EffortLevel::ALL
    } else {
        supported
    };
    let clamped = clamp_effort(current, list);
    let idx = list.iter().position(|e| *e == clamped).unwrap_or(0);
    let next_idx = (idx as isize + delta).clamp(0, (list.len() - 1) as isize) as usize;
    list[next_idx]
}

pub fn toggle_string_in_vec(list: &mut Vec<String>, id: &str) -> bool {
    if let Some(pos) = list.iter().position(|x| x == id) {
        list.remove(pos);
        false
    } else {
        list.push(id.to_string());
        true
    }
}

pub fn move_item_in_order(
    order: &mut Vec<String>,
    all_ids: &[String],
    target_id: &str,
    delta: isize,
) -> bool {
    for id in all_ids {
        if !order.iter().any(|existing| existing == id) {
            order.push(id.clone());
        }
    }
    if order.len() < 2 {
        return false;
    }
    let Some(pos) = order.iter().position(|id| id == target_id) else {
        return false;
    };
    let target = (pos as isize + delta).clamp(0, (order.len() - 1) as isize) as usize;
    if target == pos {
        return false;
    }
    order.swap(pos, target);
    true
}

pub fn evaluate_model_switch(
    session: &SessionSummary,
    target_model: &ModelEntry,
    desired_effort: EffortLevel,
    quota: &QuotaSnapshot,
    current_seq: u64,
    force_interrupt_expected_seq: Option<u64>,
) -> Result<SwitchDecision, &'static str> {
    if let Some(ref locked_by) = session.model_locked_by {
        return Ok(SwitchDecision::BlockedLocked {
            locked_by: locked_by.clone(),
        });
    }
    if let Some(ref group_key) = target_model.quota_group_key
        && let Some((0, _)) = primary_remaining_pct(quota, group_key)
    {
        return Ok(SwitchDecision::BlockedQuotaZero {
            model_id: target_model.id.clone(),
        });
    }
    let effective_effort = clamp_effort(desired_effort, &target_model.supported_efforts);
    if let Some(expected_seq) = force_interrupt_expected_seq {
        if expected_seq != current_seq {
            return Err("stale_expected_seq");
        }
        return Ok(SwitchDecision::AppliedImmediate {
            model_id: target_model.id.clone(),
            effective_effort,
        });
    }
    if session.phase == SessionPhase::Working {
        return Ok(SwitchDecision::QueuedNextTurn(QueuedModelSwitch {
            model_id: target_model.id.clone(),
            desired_effort,
            effective_effort,
            expected_seq: current_seq,
        }));
    }
    Ok(SwitchDecision::AppliedImmediate {
        model_id: target_model.id.clone(),
        effective_effort,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GitSummary, MarginSummary, PermissionMode, QuotaBucket, QuotaGroup};

    fn make_session(phase: SessionPhase, locked_by: Option<&str>) -> SessionSummary {
        SessionSummary {
            id: "s1".to_string(),
            slot_number: 1,
            title: "Test".to_string(),
            repo_group: "repo".to_string(),
            cwd: "/tmp".to_string(),
            parent_id: None,
            phase,
            started_work_at_ms: None,
            updated_at_ms: 0,
            message_count: 1,
            touched: true,
            archived: false,
            model_id: "m1".to_string(),
            model_name: "M1".to_string(),
            desired_effort: EffortLevel::High,
            effective_effort: EffortLevel::Medium,
            mode: PermissionMode::Default,
            model_locked_by: locked_by.map(str::to_string),
            queued_switch: None,
            context_tokens: 0,
            max_context_tokens: 100_000,
            git: GitSummary::default(),
            margin: MarginSummary::default(),
            last_message_preview: None,
            ..Default::default()
        }
    }
    fn make_model(id: &str, efforts: Vec<EffortLevel>, group: Option<&str>) -> ModelEntry {
        ModelEntry {
            id: id.to_string(),
            name: id.to_string(),
            family: "gemini".to_string(),
            supported_efforts: efforts,
            quota_group_key: group.map(str::to_string),
            leaving_soon: false,
            ..Default::default()
        }
    }
    fn quota_with(group: &str, pct: u8) -> QuotaSnapshot {
        QuotaSnapshot {
            groups: vec![QuotaGroup {
                key: group.to_string(),
                name: group.to_string(),
                short_name: "G".to_string(),
                buckets: vec![QuotaBucket {
                    id: "wk".to_string(),
                    window: "weekly".to_string(),
                    remaining_pct: pct,
                    reset_at_ms: None,
                }],
            }],
            fetched_at_ms: 0,
        }
    }

    #[test]
    fn clamp_effort_preserves_desired_and_clamps_down_then_up() {
        assert_eq!(
            clamp_effort(EffortLevel::High, &[EffortLevel::Low, EffortLevel::Medium]),
            EffortLevel::Medium
        );
        assert_eq!(
            clamp_effort(EffortLevel::Off, &[EffortLevel::Low, EffortLevel::High]),
            EffortLevel::Low
        );
        assert_eq!(
            clamp_effort(
                EffortLevel::Medium,
                &[EffortLevel::Low, EffortLevel::Medium, EffortLevel::High]
            ),
            EffortLevel::Medium
        );
    }

    #[test]
    fn step_effort_clamps_without_wraparound() {
        let supported = [EffortLevel::Low, EffortLevel::High];
        assert_eq!(
            step_effort_in_list(EffortLevel::Medium, &supported, 1),
            EffortLevel::High
        );
        assert_eq!(
            step_effort_in_list(EffortLevel::High, &supported, 1),
            EffortLevel::High
        );
        assert_eq!(
            step_effort_in_list(EffortLevel::Low, &supported, -1),
            EffortLevel::Low
        );
        assert_eq!(step_effort_in_list(EffortLevel::Off, &[], 1), EffortLevel::Low);
        assert_eq!(step_effort_in_list(EffortLevel::Off, &[], -1), EffortLevel::Off);
    }

    #[test]
    fn toggle_string_and_move_order_helpers() {
        let mut hidden = Vec::new();
        assert!(toggle_string_in_vec(&mut hidden, "m1"));
        assert_eq!(hidden, vec!["m1"]);
        assert!(!toggle_string_in_vec(&mut hidden, "m1"));
        assert!(hidden.is_empty());
        let all = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut order = vec!["b".to_string()];
        assert!(move_item_in_order(&mut order, &all, "b", 1));
        assert_eq!(order, vec!["a", "b", "c"]);
        assert!(!move_item_in_order(&mut order, &all, "a", -1));
        assert!(!move_item_in_order(&mut order, &all, "c", 1));
        assert!(!move_item_in_order(&mut order, &all, "missing", 1));
        assert!(move_item_in_order(&mut order, &all, "c", -1));
        assert_eq!(order, vec!["a", "c", "b"]);
    }

    #[test]
    fn evaluate_switch_covers_lock_quota_queue_and_cas_interrupt() {
        let model = make_model("m2", vec![EffortLevel::Low, EffortLevel::Medium], Some("gemini"));
        let ok_quota = quota_with("gemini", 20);
        let zero_quota = quota_with("gemini", 0);
        let locked = make_session(SessionPhase::Idle, Some("desktop"));
        assert_eq!(
            evaluate_model_switch(&locked, &model, EffortLevel::High, &ok_quota, 5, None),
            Ok(SwitchDecision::BlockedLocked {
                locked_by: "desktop".into()
            })
        );
        let idle = make_session(SessionPhase::Idle, None);
        assert_eq!(
            evaluate_model_switch(&idle, &model, EffortLevel::High, &zero_quota, 5, None),
            Ok(SwitchDecision::BlockedQuotaZero {
                model_id: "m2".into()
            })
        );
        let working = make_session(SessionPhase::Working, None);
        assert_eq!(
            evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 7, None),
            Ok(SwitchDecision::QueuedNextTurn(QueuedModelSwitch {
                model_id: "m2".into(),
                desired_effort: EffortLevel::High,
                effective_effort: EffortLevel::Medium,
                expected_seq: 7
            }))
        );
        assert!(evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 8, Some(7)).is_err());
        assert_eq!(
            evaluate_model_switch(&working, &model, EffortLevel::High, &ok_quota, 7, Some(7)),
            Ok(SwitchDecision::AppliedImmediate {
                model_id: "m2".into(),
                effective_effort: EffortLevel::Medium
            })
        );
    }
}
