use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use agy_core::margin::BG_TASK_STALE_MS;
use agy_protocol::session::{BgTaskInfo, SessionId};
use agy_protocol::wire::HubPayload;

use crate::providers::acp_worker::AcpWorkerHandle;
use crate::{AppContext, maybe_unlink_sockets, now_ms};

impl AppContext {
    pub async fn is_idle(&self) -> bool {
        let acp_mgr = self.acp_manager();
        acp_mgr.reap_stale_bg_tasks(Duration::from_millis(BG_TASK_STALE_MS));
        let running_terminals = acp_mgr.has_running_terminals();

        let candidates: Vec<(SessionId, Option<String>, bool)> = {
            let meta = self.meta_store.read();
            meta.sessions
                .iter()
                .filter_map(|(sid, entry)| {
                    let has_handle = acp_mgr.handle(sid.as_str()).is_some();
                    let has_existing_bg = !entry.bg_tasks.is_empty();
                    (has_handle || has_existing_bg).then(|| {
                        (
                            sid.clone(),
                            entry.acp_session_id.clone(),
                            has_existing_bg,
                        )
                    })
                })
                .collect()
        };

        let now = now_ms();
        let cutoff = now.saturating_sub(BG_TASK_STALE_MS);
        let mut reconciled: Vec<(SessionId, Option<Vec<BgTaskInfo>>)> =
            Vec::with_capacity(candidates.len());
        for (sid, acp_sid, has_existing_bg) in candidates {
            let handle = acp_mgr.handle(sid.as_str());
            if has_existing_bg && acp_sid.is_none() && handle.is_none() {
                // Synthetic/non-ACP bg_tasks without a worker: prune only stale entries.
                reconciled.push((sid, None));
                continue;
            }
            let mut merged: Vec<BgTaskInfo> = handle
                .as_ref()
                .map(AcpWorkerHandle::bg_tasks)
                .unwrap_or_default();
            if has_existing_bg && let Some(ref cid) = acp_sid {
                for disk_task in self.load_margin_and_tasks_for_session(Some(cid)).1 {
                    if !merged.iter().any(|t| t.id == disk_task.id) {
                        merged.push(disk_task);
                    }
                }
            }
            merged.retain(|t| t.updated_at_ms >= cutoff);
            reconciled.push((sid, Some(merged)));
        }

        let needs_bg_write = {
            let meta = self.meta_store.read();
            reconciled.iter().any(|(sid, replacement_opt)| {
                meta.sessions.get(sid).is_some_and(|entry| match replacement_opt {
                    Some(next_tasks) => entry.bg_tasks != *next_tasks,
                    None => entry.bg_tasks.iter().any(|t| t.updated_at_ms < cutoff),
                })
            })
        };
        if needs_bg_write {
            let mut meta = self.meta_store.write();
            let mut changed_summaries = Vec::new();
            for (sid, replacement_opt) in reconciled {
                let changed = if let Some(entry) = meta.sessions.get_mut(&sid) {
                    match replacement_opt {
                        Some(next_tasks) if entry.bg_tasks != next_tasks => {
                            entry.bg_tasks = next_tasks;
                            true
                        }
                        None => {
                            let before = entry.bg_tasks.len();
                            entry.bg_tasks.retain(|t| t.updated_at_ms >= cutoff);
                            entry.bg_tasks.len() != before
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                if changed && let Some(summary) = meta.to_summary_lite(&sid) {
                    changed_summaries.push(summary);
                }
            }
            if !changed_summaries.is_empty() {
                meta.mark_dirty(false);
                for summary in changed_summaries {
                    meta.emit(HubPayload::SessionUpsert { session: summary });
                }
            }
            drop(meta);
            self.schedule_debounced_meta_persist();
        }
        let has_rt_queued = self
            .coordinator
            .with_runtime(|rt_map| rt_map.values().any(|rt| !rt.queued_prompts.is_empty()));
        let has_active_btw = self.coordinator.has_active_btw_turns();
        let meta = self.meta_store.read();
        let running_bg = meta
            .sessions
            .values()
            .any(|r| r.bg_tasks.iter().any(|t| t.running));
        let has_meta_queued = meta.sessions.values().any(|r| !r.queued_prompts.is_empty());
        let has_btw_busy = meta
            .sessions
            .values()
            .any(|r| r.btw_tabs.iter().any(|t| t.working || !t.queued_prompts.is_empty()));
        let has_quota_wait = meta
            .sessions
            .values()
            .any(|r| r.lifecycle.is_active() && r.quota_wait.is_some());
        meta.active_turns_count() == 0
            && !running_bg
            && !running_terminals
            && !has_rt_queued
            && !has_meta_queued
            && !has_active_btw
            && !has_btw_busy
            && !has_quota_wait
            && self.active_sse_clients.load(Ordering::SeqCst) == 0
            && meta.toast_engine.pending_dialogs_count() == 0
            && meta.toast_engine.pending_elicitations_count() == 0
            && meta.toast_engine.pending_undos_count(now) == 0
    }

    pub async fn run_idle_watcher(&self) {
        let mut idle_since: Option<Instant> = None;
        let notify = { self.meta_store.read().idle_notify.clone() };
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            if self.is_idle().await {
                let start = *idle_since.get_or_insert_with(Instant::now);
                let elapsed = start.elapsed();
                if elapsed >= self.idle_timeout {
                    if !self.is_idle().await {
                        idle_since = None;
                        continue;
                    }
                    let persisted = { self.meta_store.read().to_persisted_meta_file() };
                    self.persist_meta_snapshot(&persisted);
                    self.acp_manager().close_all().await;
                    let _ = self.shutdown_tx.send(true);
                    return;
                }
                let remaining = self.idle_timeout.saturating_sub(elapsed);
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => {},
                    _ = notify.notified() => {},
                    _ = shutdown_rx.changed() => return,
                }
            } else {
                idle_since = None;
                let poll_interval = Duration::from_millis(250)
                    .min(self.idle_timeout.max(Duration::from_millis(20)));
                tokio::select! {
                    _ = tokio::time::sleep(poll_interval) => {},
                    _ = notify.notified() => {},
                    _ = shutdown_rx.changed() => return,
                }
            }
        }
    }
}

pub async fn shutdown_servers_and_flush(
    ctx: &AppContext,
    mut handles: Vec<tokio::task::JoinHandle<()>>,
) {
    let join_res = tokio::time::timeout(Duration::from_secs(2), async {
        for h in &mut handles {
            let _ = h.await;
        }
    })
    .await;
    if join_res.is_err() {
        for h in &handles {
            h.abort();
        }
    }
    for pid in ctx.coordinator.abort_all_btw_across_sessions() {
        crate::providers::acp::kill_process_group(pid);
    }
    ctx.acp_manager().close_all().await;
    let persisted = { ctx.meta_store.read().to_persisted_meta_file() };
    ctx.persist_meta_snapshot(&persisted);
    maybe_unlink_sockets(&ctx.sock_path, &ctx.peers_sock_path, ctx.systemd_managed);
}
