use agy_protocol::session::{MessageRole, SessionPhase, ToastRecord, ToastSeverity};
use agy_protocol::wire::HubPayload;

use crate::domain::triage::TriageDag;
use crate::providers::acp::reap_orphaned_worker_pids;
use crate::providers::gemini_web::{
    AnchorRecoveryOutcome, reconcile_external_run_anchor_for_account,
};
use crate::{AppContext, now_ms};

impl AppContext {
    pub async fn run_boot_recovery(&self) {
        let orphan_pids = self.coordinator.take_pending_orphan_pids();
        if !orphan_pids.is_empty() {
            reap_orphaned_worker_pids(orphan_pids).await;
        }

        let gw_anchors = self.coordinator.take_pending_gw_anchors();
        if !gw_anchors.is_empty() {
            let gw_cfg = self.meta_store.read().runtime_config.gemini_web.clone();
            for (sid, anchor) in gw_anchors {
                let still_matches = self
                    .meta_store
                    .read()
                    .sessions
                    .get(&sid)
                    .is_some_and(|e| e.external_run_anchor.as_ref() == Some(&anchor));
                if !still_matches {
                    continue;
                }
                let t_arc = match self.transcript_store.get_or_load(&sid).await {
                    Ok(a) => a,
                    Err(_) => continue,
                };
                let local_msgs = { t_arc.lock().await.snapshot_messages() };
                let account = self.coordinator.with_chat_bindings(|bindings| {
                    bindings
                        .get(&sid.0)
                        .and_then(|b| b.account.as_deref())
                        .and_then(|s| s.trim().parse::<u32>().ok())
                });
                let outcome = reconcile_external_run_anchor_for_account(
                    &gw_cfg,
                    &anchor,
                    account,
                    &local_msgs,
                    now_ms(),
                )
                .await;

                match outcome {
                    AnchorRecoveryOutcome::Recovered(mut msgs) => {
                        let mut t_guard = t_arc.lock().await;
                        if let Some(last) = t_guard.messages.last()
                            && last.role == MessageRole::Assistant
                            && last.text.is_empty()
                            && last.tool_calls.is_empty()
                            && let Some(first) = msgs.first_mut()
                        {
                            first.id = last.id.clone();
                            if let Some(prev_th) =
                                last.thought.as_deref().filter(|s| !s.trim().is_empty())
                            {
                                match first.thought {
                                    None => first.thought = Some(prev_th.to_string()),
                                    Some(ref mut ft) if ft.trim().is_empty() => {
                                        *ft = prev_th.to_string();
                                    }
                                    Some(ref mut ft)
                                        if !ft.starts_with(prev_th)
                                            && !ft.starts_with(prev_th.trim_end()) =>
                                    {
                                        let sep = if prev_th.ends_with('\n') {
                                            "\n"
                                        } else {
                                            "\n\n"
                                        };
                                        *ft = format!("{prev_th}{sep}{ft}");
                                    }
                                    Some(_) => {}
                                }
                            }
                        }
                        let mut new_count = t_guard.messages.len();
                        for m in &msgs {
                            if !t_guard.messages.iter().any(|existing| existing.id == m.id) {
                                new_count += 1;
                            }
                        }
                        let applied = {
                            let mut meta = self.meta_store.write();
                            let next_seq = meta.seq.saturating_add(1);
                            match meta.sessions.get_mut(&sid) {
                                Some(entry)
                                    if entry.external_run_anchor.as_ref() == Some(&anchor) =>
                                {
                                    let now = now_ms();
                                    let last_preview = msgs
                                        .iter()
                                        .rev()
                                        .find(|m| !m.text.is_empty())
                                        .map(|m| m.text.clone());
                                    entry.phase = SessionPhase::Idle;
                                    entry.started_work_at_ms = None;
                                    entry.accumulated_work_ms = 0;
                                    entry.live_turn_output_tokens = None;
                                    entry.busy_step = None;
                                    entry.external_run_anchor = None;
                                    entry.gw_status = None;
                                    entry.message_count = new_count;
                                    entry.updated_at_ms = now;
                                    entry.last_completed_turn_seq = next_seq;
                                    if last_preview.is_some() {
                                        entry.last_message_preview = last_preview;
                                    }
                                    entry.rev = entry.rev.saturating_add(1);
                                    for m in &msgs {
                                        meta.emit(HubPayload::MessageAppended {
                                            session_id: sid.0.clone(),
                                            message: m.clone(),
                                        });
                                    }
                                    if let Some(summary) = meta.to_summary_lite(&sid) {
                                        meta.emit(HubPayload::SessionUpsert { session: summary });
                                    }
                                    let _ =
                                        TriageDag::settle_on_turn_completed(&mut meta, &sid, now);
                                    let tid = meta.alloc_id("tst");
                                    let ev = meta.toast_engine.upsert(ToastRecord {
                                        id: tid,
                                        dedupe_key: Some(format!("gw-rec:{}", sid.0)),
                                        session_id: Some(sid.0.clone()),
                                        severity: ToastSeverity::Info,
                                        title: "Recovered Gemini Web run".into(),
                                        body: format!(
                                            "Recovered {} message(s) after restart",
                                            msgs.len()
                                        ),
                                        progress_pct: None,
                                        repeat_count: 1,
                                        actions: Vec::new(),
                                        created_at_ms: now,
                                        updated_at_ms: now,
                                        expires_at_ms: Some(now + 3_000),
                                        resolved: false,
                                    });
                                    meta.emit(HubPayload::Toast { event: ev });
                                    meta.mark_dirty(true);
                                    Some((meta.to_persisted_meta_file(), meta.toast_engine.inbox()))
                                }
                                _ => None,
                            }
                        };
                        let Some((persisted, inbox)) = applied else {
                            continue;
                        };
                        for m in &msgs {
                            t_guard.fold_message(m.clone());
                        }
                        let final_count = t_guard.messages.len();
                        drop(t_guard);
                        let updated_binding =
                            self.coordinator.with_chat_bindings_mut(|bindings| {
                                if let Some(b) = bindings.get_mut(&sid.0) {
                                    b.synced_message_count = final_count;
                                    true
                                } else {
                                    false
                                }
                            });
                        if updated_binding {
                            let _ = self.save_gw_bindings();
                        }
                        self.append_transcript_if_exists(&sid, &msgs).await;
                        self.persist_meta_snapshot(&persisted);
                        self.persist_inbox_snapshot(&inbox);
                    }
                    AnchorRecoveryOutcome::Failed(reason) => {
                        let applied = {
                            let mut meta = self.meta_store.write();
                            let next_seq = meta.seq.saturating_add(1);
                            match meta.sessions.get_mut(&sid) {
                                Some(entry)
                                    if entry.external_run_anchor.as_ref() == Some(&anchor) =>
                                {
                                    let now = now_ms();
                                    entry.phase = SessionPhase::Failed;
                                    entry.started_work_at_ms = None;
                                    entry.accumulated_work_ms = 0;
                                    entry.live_turn_output_tokens = None;
                                    entry.busy_step = None;
                                    entry.external_run_anchor = None;
                                    entry.gw_status = None;
                                    entry.updated_at_ms = now;
                                    entry.last_completed_turn_seq = next_seq;
                                    entry.rev = entry.rev.saturating_add(1);
                                    if let Some(summary) = meta.to_summary_lite(&sid) {
                                        meta.emit(HubPayload::SessionUpsert { session: summary });
                                    }
                                    let _ = TriageDag::settle_on_blocker_failed_or_aborted(
                                        &mut meta, &sid, now,
                                    );
                                    let tid = meta.alloc_id("tst");
                                    let ev = meta.toast_engine.upsert(ToastRecord {
                                        id: tid,
                                        dedupe_key: Some(format!("gw-rec-fail:{}", sid.0)),
                                        session_id: Some(sid.0.clone()),
                                        severity: ToastSeverity::Warning,
                                        title: "Gemini Web recovery failed".into(),
                                        body: reason,
                                        progress_pct: None,
                                        repeat_count: 1,
                                        actions: Vec::new(),
                                        created_at_ms: now,
                                        updated_at_ms: now,
                                        expires_at_ms: Some(now + 3_000),
                                        resolved: false,
                                    });
                                    meta.emit(HubPayload::Toast { event: ev });
                                    meta.mark_dirty(true);
                                    Some((meta.to_persisted_meta_file(), meta.toast_engine.inbox()))
                                }
                                _ => None,
                            }
                        };
                        let Some((persisted, inbox)) = applied else {
                            continue;
                        };
                        self.persist_meta_snapshot(&persisted);
                        self.persist_inbox_snapshot(&inbox);
                    }
                }
            }
        }

        let quota_waits: Vec<(
            agy_protocol::session::SessionId,
            crate::store::meta_store::PersistedQuotaWait,
        )> = {
            let meta = self.meta_store.read();
            meta.sessions
                .iter()
                .filter_map(|(sid, entry)| {
                    if !entry.lifecycle.is_active() {
                        return None;
                    }
                    entry.quota_wait.clone().map(|wait| (sid.clone(), wait))
                })
                .collect()
        };
        for (sid, wait) in quota_waits {
            self.arm_quota_resume_timer_if_current(sid, wait);
        }
    }
}
