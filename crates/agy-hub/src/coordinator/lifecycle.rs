use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agy_core::security::validate_worktree_slug;
use agy_protocol::session::{
    BtwTab, ChatMessage, EffortLevel, GitSummary, LifecycleState, MarginPreview, MarginSummary,
    PermissionMode, ProviderKind, SessionDetailEnvelope, SessionId, SessionPhase,
    SessionSummaryLite,
};
use agy_protocol::triage::{TriageActor, TriageMeta};
use agy_protocol::wire::{CreateSessionRequest, HubPayload, OpenWebChatRequest};
use http::StatusCode;

use crate::coordinator::{
    CoordinatorErr, abort_session_runtime, cleanup_session_dialogs_and_elicitations,
};
use crate::domain::triage::TriageDag;
use crate::providers::acp::{configure_child_safety, kill_process_group};
use crate::providers::btw_runner::spawn_clean_btw_conversation;
use crate::providers::gemini_web::{
    GwChatBinding, fetch_web_chat_messages, save_chat_bindings_0600,
};
use crate::store::meta_store::SessionMetaEntry;
use crate::store::transcript_store::{TranscriptPageError, is_valid_session_filename};
use crate::{AppContext, UNDO_ARCHIVE_TTL_MS, now_ms};

async fn git_output_with_timeout(repo_cwd: &Path, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(repo_cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_safety(&mut cmd);
    tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()
}

fn ensure_worktrees_excluded(git_common_dir: &Path) {
    let info_dir = git_common_dir.join("info");
    if fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == ".worktrees/") {
        return;
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(".worktrees/\n");
    let _ = fs::write(&exclude_path, next);
}

async fn resolve_auto_worktree_dest(
    canon_cwd: &Path,
    fallback_worktrees_dir: &Path,
    slug: &str,
) -> (PathBuf, Option<PathBuf>) {
    let bare_out = git_output_with_timeout(canon_cwd, &["rev-parse", "--is-bare-repository"]).await;
    let is_non_bare = bare_out
        .as_ref()
        .is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "false");
    if is_non_bare
        && let Some(common_out) = git_output_with_timeout(
            canon_cwd,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await
        && common_out.status.success()
    {
        let common_raw = String::from_utf8_lossy(&common_out.stdout)
            .trim()
            .to_string();
        let common_dir = PathBuf::from(&common_raw);
        if common_dir.is_dir()
            && common_dir.file_name().and_then(|n| n.to_str()) == Some(".git")
            && let Some(repo_root) = common_dir.parent()
        {
            return (repo_root.join(".worktrees").join(slug), Some(common_dir));
        }
    }
    let base_repo = canon_cwd
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo");
    (fallback_worktrees_dir.join(format!("{base_repo}-{slug}")), None)
}

async fn cleanup_auto_worktree(repo_cwd: &Path, dest: &Path, branch: &str) {
    let mut rm_cmd = tokio::process::Command::new("git");
    rm_cmd
        .arg("-C")
        .arg(repo_cwd)
        .args(["worktree", "remove", "--force", "--"])
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child_safety(&mut rm_cmd);
    let _ = tokio::time::timeout(Duration::from_secs(5), rm_cmd.output()).await;
    if dest.exists() {
        let _ = fs::remove_dir_all(dest);
    }
    let _ = git_output_with_timeout(repo_cwd, &["branch", "-D", "--", branch]).await;
}

impl AppContext {
    pub(crate) async fn create_session_op(
        &self,
        req: CreateSessionRequest,
        allow_organizer_triage: bool,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        if req.organizer_triage && !allow_organizer_triage {
            return Err(CoordinatorErr::json(
                StatusCode::FORBIDDEN,
                "organizer_triage forbidden on remote surface",
            ));
        }
        if let Some(slug) = req.auto_worktree_slug.as_deref()
            && let Err(msg) = validate_worktree_slug(slug)
        {
            return Err(CoordinatorErr::json(StatusCode::BAD_REQUEST, msg));
        }

        let canon_cwd = match fs::canonicalize(&req.cwd) {
            Ok(p) if p.is_dir() => p,
            _ => {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "cwd must be an existing directory",
                ));
            }
        };
        {
            let meta = self.meta_store.read();
            if let Some(ref mid) = req.model_id
                && meta.find_model(mid).is_none()
            {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "unknown model_id",
                ));
            }
        }

        // Validate parent_id and snapshot parent messages before creating any worktree or child transcript.
        let parent_msgs: Vec<ChatMessage> = if let Some(ref pid) = req.parent_id {
            let psid = SessionId::from(pid.as_str());
            if !is_valid_session_filename(psid.as_str()) {
                return Err(CoordinatorErr::json(
                    StatusCode::NOT_FOUND,
                    "parent session not found",
                ));
            }
            let exists = self.meta_store.read().sessions.contains_key(&psid);
            if !exists {
                return Err(CoordinatorErr::json(
                    StatusCode::NOT_FOUND,
                    "parent session not found",
                ));
            }
            match self.transcript_store.snapshot_messages(&psid).await {
                Ok(msgs) => msgs,
                Err(e) => {
                    return Err(CoordinatorErr::json(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        e.to_string(),
                    ));
                }
            }
        } else {
            Vec::new()
        };

        let mut worktree_path: Option<String> = None;
        let mut created_worktree: Option<(PathBuf, String)> = None;
        let mut final_cwd = canon_cwd.display().to_string();
        if let Some(slug) = req.auto_worktree_slug.as_deref() {
            let (dest, common_dir_opt) =
                resolve_auto_worktree_dest(&canon_cwd, &self.worktrees_dir, slug).await;
            if let Some(wt_parent) = dest.parent()
                && let Err(e) = fs::create_dir_all(wt_parent)
            {
                return Err(CoordinatorErr::json(
                    StatusCode::CONFLICT,
                    format!("worktree dir creation failed: {e}"),
                ));
            }
            if let Some(ref common_dir) = common_dir_opt {
                ensure_worktrees_excluded(common_dir);
            }
            let mut cmd = tokio::process::Command::new("git");
            cmd.current_dir(&canon_cwd)
                .args(["worktree", "add", "-b", slug, "--"])
                .arg(&dest)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            configure_child_safety(&mut cmd);
            match cmd.output().await {
                Ok(out) if out.status.success() => {
                    final_cwd = dest.display().to_string();
                    worktree_path = Some(final_cwd.clone());
                    created_worktree = Some((dest, slug.to_string()));
                }
                Ok(out) => {
                    let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(CoordinatorErr::json(
                        StatusCode::CONFLICT,
                        if err_txt.is_empty() {
                            "git worktree add failed".to_string()
                        } else {
                            err_txt
                        },
                    ));
                }
                Err(e) => {
                    return Err(CoordinatorErr::json(
                        StatusCode::CONFLICT,
                        format!("git exec failed: {e}"),
                    ));
                }
            }
        }

        let child_id = {
            let mut meta = self.meta_store.write();
            SessionId::from(meta.alloc_id("sess"))
        };
        let child_t_arc = match self.transcript_store.get_or_load(&child_id).await {
            Ok(a) => a,
            Err(e) => {
                if let Some((dest, branch)) = created_worktree.take() {
                    cleanup_auto_worktree(&canon_cwd, &dest, &branch).await;
                }
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let mut child_t_guard = child_t_arc.lock().await;

        let commit_res = (|| {
            let mut meta = self.meta_store.write();
            let parent_meta = match req.parent_id.as_deref() {
                Some(pid) => match meta.sessions.get(pid) {
                    Some(entry) => Some((
                        entry.title.clone(),
                        entry.model_id.clone(),
                        entry.desired_effort,
                        entry.effective_effort,
                        entry.mode,
                    )),
                    None => return None,
                },
                None => None,
            };

            let slot_number = meta.alloc_first_free_slot();
            let model_id = req.model_id.unwrap_or_else(|| {
                parent_meta
                    .as_ref()
                    .map(|p| p.1.clone())
                    .or_else(|| meta.models.first().map(|m| m.id.clone()))
                    .unwrap_or_else(|| crate::store::meta_store::default_fallback_model().id)
            });
            let model = meta.resolve_model(&model_id);
            let now = now_ms();
            let repo_group = Path::new(&final_cwd)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("default")
                .to_string();

            let (title, message_count, touched, desired_effort, effective_effort, mode) =
                match parent_meta {
                    Some((ptitle, _, de, ee, md)) => {
                        let count = parent_msgs.len();
                        let is_touched = !parent_msgs.is_empty();
                        let t = req.title.unwrap_or_else(|| format!("{ptitle} (fork)"));
                        (t, count, is_touched, de, ee, md)
                    }
                    None => (
                        req.title.unwrap_or_else(|| "(empty session)".to_string()),
                        0,
                        false,
                        EffortLevel::Medium,
                        EffortLevel::Medium,
                        PermissionMode::Default,
                    ),
                };
            let model_provider_slug = model.provider_slug().to_string();
            let last_message_preview = parent_msgs
                .iter()
                .rev()
                .find(|m| !m.text.is_empty())
                .map(|m| m.text.clone());

            let entry = SessionMetaEntry {
                id: child_id.clone(),
                rev: 1,
                title,
                repo_group,
                cwd: final_cwd,
                parent_id: req.parent_id.map(SessionId::from),
                lifecycle: LifecycleState::Active {
                    slot_number,
                    parked: false,
                },
                phase: SessionPhase::Idle,
                triage: TriageMeta {
                    rev: 1,
                    cluster: None,
                    waiting_on: Default::default(),
                    alert: None,
                    updated_by: TriageActor::ManualTui,
                    updated_at_ms: now,
                    heavy_next: false,
                    disposition: None,
                },
                organizer_triage: req.organizer_triage,
                started_work_at_ms: None,
                updated_at_ms: now,
                message_count,
                touched,
                last_completed_turn_seq: 0,
                last_read_seq: 0,
                model_id: model.id,
                model_name: model.name.clone(),
                desired_effort,
                effective_effort,
                mode,
                model_locked_by: None,
                queued_switch: None,
                context_tokens: 0,
                max_context_tokens: 350_000,
                git: GitSummary {
                    branch: req.auto_worktree_slug.clone(),
                    is_auto_worktree: req.auto_worktree_slug.is_some(),
                    worktree_path,
                    ..Default::default()
                },
                margin_preview: MarginPreview::default(),
                last_message_preview,
                provider: model.provider,
                provider_slug: Some(model_provider_slug),
                acp_session_id: None,
                bg_tasks: Vec::new(),
                queued_prompts: Vec::new(),
                post_compact_stale: false,
                gw_status: None,
                busy_step: None,
                btw_tabs: vec![BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name: model.name,
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                    conversation_id: None,
                }],
                active_btw_tab: Some("btw-1".into()),
                external_run_anchor: None,
                active_worker_pid: None,
            };
            let summary = entry.to_summary_lite(&meta.toast_engine);
            meta.insert_session(entry);
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            let persisted = meta.to_persisted_meta_file();
            Some((summary, persisted))
        })();
        let Some((summary_res, persisted)) = commit_res else {
            drop(child_t_guard);
            let _ = self
                .transcript_store
                .remove_session_transcript(&child_id)
                .await;
            if let Some((dest, branch)) = created_worktree.take() {
                cleanup_auto_worktree(&canon_cwd, &dest, &branch).await;
            }
            return Err(CoordinatorErr::json(
                StatusCode::NOT_FOUND,
                "parent session not found",
            ));
        };

        for m in &parent_msgs {
            child_t_guard.fold_message(m.clone());
        }
        drop(child_t_guard);

        if !parent_msgs.is_empty() {
            let _ = self
                .transcript_store
                .append_messages(&child_id, &parent_msgs)
                .await;
        }
        self.persist_meta_snapshot(&persisted);
        Ok(summary_res)
    }

    pub(crate) async fn get_session_detail_op(
        &self,
        id: &str,
        limit: Option<usize>,
        before_id: Option<&str>,
    ) -> Result<(SessionDetailEnvelope, String), CoordinatorErr> {
        if !is_valid_session_filename(id) {
            return Err(CoordinatorErr::not_found());
        }
        if let Some(lim) = limit
            && !(1..=500).contains(&lim)
        {
            return Err(CoordinatorErr::json(
                StatusCode::BAD_REQUEST,
                "limit must be between 1 and 500",
            ));
        }
        let sid = SessionId::from(id);
        if !self.meta_store.read().sessions.contains_key(&sid) {
            return Err(CoordinatorErr::not_found());
        }
        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let t_guard = t_arc.lock().await;
        let meta_cut = {
            let meta = self.meta_store.read();
            meta.sessions.get(&sid).map(|entry| {
                (
                    meta.hub_epoch,
                    meta.seq,
                    entry.to_summary_lite(&meta.toast_engine),
                    entry.btw_tabs.clone(),
                    entry.active_btw_tab.clone(),
                    entry.acp_session_id.clone(),
                )
            })
        };
        let Some((hub_epoch, snapshot_seq, summary, btw_tabs, active_btw_tab, acp_sid)) = meta_cut
        else {
            drop(t_guard);
            let _ = self.transcript_store.remove_session_transcript(&sid).await;
            return Err(CoordinatorErr::not_found());
        };
        let page = match t_guard.snapshot_page(limit, before_id.filter(|s| !s.is_empty())) {
            Ok(p) => p,
            Err(TranscriptPageError::UnknownBeforeId) => {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "unknown before_id",
                ));
            }
        };
        drop(t_guard);

        let full_margin = self.load_margin_for_session(acp_sid.as_deref());
        let cursor = format!("{hub_epoch}:{snapshot_seq}");
        let envelope = SessionDetailEnvelope {
            hub_epoch,
            snapshot_seq,
            summary,
            messages: page.messages,
            btw_tabs,
            active_btw_tab,
            full_margin,
            has_older: page.has_older,
            total_messages: page.total_messages,
        };
        Ok((envelope, cursor))
    }

    pub(crate) fn refresh_session_margin_op(
        &self,
        id: &str,
    ) -> Result<MarginSummary, CoordinatorErr> {
        let sid = SessionId::from(id);
        let acp_sid = {
            let meta = self.meta_store.read();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            entry.acp_session_id.clone()
        };

        let full_margin = self.load_margin_for_session(acp_sid.as_deref());
        let preview = full_margin.to_preview();

        let persisted_opt = {
            let margin_changed = self.coordinator.with_runtime_mut(|rt_map| {
                let rt = rt_map.entry(sid.clone()).or_default();
                let ch = rt.last_margin_emitted.as_ref() != Some(&full_margin);
                if ch {
                    rt.last_margin_emitted = Some(full_margin.clone());
                }
                ch
            });

            let mut meta = self.meta_store.write();
            let mut preview_changed = false;
            if let Some(entry) = meta.sessions.get_mut(&sid)
                && entry.margin_preview != preview
            {
                entry.margin_preview = preview;
                entry.rev = entry.rev.saturating_add(1);
                preview_changed = true;
            }
            if preview_changed && let Some(summary) = meta.to_summary_lite(&sid) {
                meta.mark_dirty(false);
                meta.emit(HubPayload::SessionUpsert { session: summary });
            }
            if margin_changed {
                meta.emit(HubPayload::MarginUpdated {
                    session_id: sid.clone(),
                    margin: full_margin.clone(),
                });
            }
            preview_changed.then(|| meta.to_persisted_meta_file())
        };
        if let Some(p) = persisted_opt {
            self.persist_meta_snapshot(&p);
        }

        Ok(full_margin)
    }

    pub(crate) async fn delete_session_op(
        &self,
        id: String,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    ) -> Result<(), CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();

        let (acp_sid, child_pid, btw_pids, btw_cids, gw_cancel_tx, persisted, cfg_to_save, inbox) = {
            let mut meta = self.meta_store.write();
            let Some(entry) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            let acp_sid = entry.acp_session_id.clone();

            if let Some(exp) = expected_rev
                && exp != entry.rev
            {
                let latest = entry.to_summary_lite(&meta.toast_engine);
                return Err(CoordinatorErr::Json(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "rev_mismatch",
                        "latest": latest,
                    }),
                ));
            }

            if only_if_empty
                && !(entry.message_count == 0 && !entry.touched && entry.phase == SessionPhase::Idle)
            {
                let latest = entry.to_summary_lite(&meta.toast_engine);
                return Err(CoordinatorErr::Json(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "session_not_empty",
                        "latest": latest,
                    }),
                ));
            }

            let btw_cids: Vec<String> = entry
                .btw_tabs
                .iter()
                .filter_map(|t| t.conversation_id.clone())
                .filter(|c| !c.trim().is_empty())
                .collect();
            let btw_pids = self.coordinator.abort_all_btw_tabs(&sid);
            let (child_pid, gw_cancel_tx) = abort_session_runtime(self, &sid);
            cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
            meta.remove_session(&sid);
            let _ = TriageDag::prune_on_archive_or_delete(&mut meta, &sid, now);

            let prev_len = meta.runtime_config.session_mux.archived_sessions.len();
            meta.runtime_config
                .session_mux
                .archived_sessions
                .retain(|s| s != &id);
            let cfg_to_save = (meta.runtime_config.session_mux.archived_sessions.len() != prev_len)
                .then(|| meta.runtime_config.clone());

            meta.emit(HubPayload::SessionRemoved {
                session_id: id.clone(),
            });
            meta.idle_notify.notify_waiters();
            let persisted = meta.to_persisted_meta_file();
            let inbox = meta.toast_engine.inbox();
            (
                acp_sid,
                child_pid,
                btw_pids,
                btw_cids,
                gw_cancel_tx,
                persisted,
                cfg_to_save,
                inbox,
            )
        };

        if let Some(ref cid) = acp_sid {
            self.disk_cache.invalidate_session(cid);
        }

        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        for pid in btw_pids {
            kill_process_group(pid);
        }
        if !btw_cids.is_empty()
            && let Some(bin) = self.resolve_btw_binary()
        {
            for cid in btw_cids {
                spawn_clean_btw_conversation(bin.clone(), cid);
            }
        }
        if let Some(tx) = gw_cancel_tx {
            let _ = tx.send(true);
        }
        self.coordinator.remove_runtime(&sid);
        let removed_binding = self
            .coordinator
            .with_chat_bindings_mut(|bindings| bindings.remove(&id).is_some().then(|| bindings.clone()));
        if let Some(bindings) = removed_binding {
            let _ = save_chat_bindings_0600(&self.state_dir, &bindings);
        }
        self.persist_inbox_snapshot(&inbox);
        self.persist_meta_snapshot(&persisted);
        if cfg_to_save.is_some() {
            self.persist_latest_runtime_config();
        }
        let _ = self.transcript_store.remove_session_transcript(&sid).await;
        let mgr = self.acp_manager();
        tokio::spawn(async move {
            mgr.close_session(&id).await;
        });
        Ok(())
    }

    pub(crate) fn mark_session_read_op(
        &self,
        id: &str,
        up_to_seq: u64,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id);
        let now = now_ms();
        let (summary, persisted_opt) = {
            let mut meta = self.meta_store.write();
            let Some(summary) = meta.mark_session_read(&sid, up_to_seq, now) else {
                return Err(CoordinatorErr::not_found());
            };
            let persisted = meta.flush_pending.then(|| meta.to_persisted_meta_file());
            (summary, persisted)
        };
        if let Some(p) = persisted_opt {
            self.persist_meta_snapshot(&p);
        }
        Ok(summary)
    }

    pub(crate) fn rename_session_op(
        &self,
        id: &str,
        title: &str,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(CoordinatorErr::json(
                StatusCode::BAD_REQUEST,
                "title must not be empty",
            ));
        }
        let sid = SessionId::from(id);
        let now = now_ms();
        let (summary, persisted) = {
            let mut meta = self.meta_store.write();
            {
                let Some(entry) = meta.sessions.get_mut(&sid) else {
                    return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
                };
                entry.title = trimmed.to_string();
                entry.touched = true;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
            }
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            (summary, meta.to_persisted_meta_file())
        };
        self.persist_meta_snapshot(&persisted);
        Ok(summary)
    }

    pub(crate) fn archive_session_op(
        &self,
        id: String,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();
        let (summary, child_pid, gw_cancel_tx, was_working, persisted, cfg_to_save, inbox) = {
            let mut meta = self.meta_store.write();
            let Some(existing) = meta.sessions.get(&sid) else {
                return Err(CoordinatorErr::not_found());
            };
            let was_working = matches!(
                existing.phase,
                SessionPhase::Working | SessionPhase::WaitingInput
            );
            let (child_pid, gw_cancel_tx) = abort_session_runtime(self, &sid);
            if let Some(entry) = meta.sessions.get_mut(&sid) {
                entry.queued_prompts.clear();
                if was_working {
                    entry.phase = SessionPhase::Aborted;
                    entry.started_work_at_ms = None;
                    entry.busy_step = None;
                }
            }
            if was_working {
                cleanup_session_dialogs_and_elicitations(self, &mut meta, &id, now);
            }

            let undo_token = meta.alloc_id("undo");
            let Some(summary) = meta.archive_session(&sid, now) else {
                return Err(CoordinatorErr::Empty(StatusCode::NOT_FOUND));
            };
            let _ = TriageDag::prune_on_archive_or_delete(&mut meta, &sid, now);

            let cfg_changed = if !meta
                .runtime_config
                .session_mux
                .archived_sessions
                .iter()
                .any(|s| s == &id)
            {
                meta.runtime_config
                    .session_mux
                    .archived_sessions
                    .push(id.clone());
                true
            } else {
                false
            };
            let cfg_to_save = cfg_changed.then(|| meta.runtime_config.clone());

            let ev = meta.toast_engine.register_undo_archive(
                &id,
                &summary.title,
                &undo_token,
                UNDO_ARCHIVE_TTL_MS,
                now,
            );
            meta.emit(HubPayload::Toast { event: ev });
            meta.idle_notify.notify_waiters();
            let inbox = meta.toast_engine.inbox();
            let persisted = meta.to_persisted_meta_file();
            (
                summary,
                child_pid,
                gw_cancel_tx,
                was_working,
                persisted,
                cfg_to_save,
                inbox,
            )
        };
        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        if let Some(tx) = gw_cancel_tx {
            let _ = tx.send(true);
        }
        if was_working {
            let mgr = self.acp_manager();
            tokio::spawn(async move {
                mgr.cancel_or_steer(&id).await;
            });
        }
        self.persist_inbox_snapshot(&inbox);
        self.persist_meta_snapshot(&persisted);
        if cfg_to_save.is_some() {
            self.persist_latest_runtime_config();
        }
        Ok(summary)
    }

    pub(crate) fn unarchive_session_op(
        &self,
        id: &str,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id);
        let now = now_ms();
        let (summary, persisted, cfg_to_save) = {
            let mut meta = self.meta_store.write();
            let Some(summary) = meta.unarchive_session(&sid, now) else {
                return Err(CoordinatorErr::not_found());
            };
            let prev_len = meta.runtime_config.session_mux.archived_sessions.len();
            meta.runtime_config
                .session_mux
                .archived_sessions
                .retain(|s| s != id);
            let cfg_to_save = (meta.runtime_config.session_mux.archived_sessions.len() != prev_len)
                .then(|| meta.runtime_config.clone());
            let persisted = meta.to_persisted_meta_file();
            (summary, persisted, cfg_to_save)
        };
        self.persist_meta_snapshot(&persisted);
        if cfg_to_save.is_some() {
            self.persist_latest_runtime_config();
        }
        Ok(summary)
    }

    pub(crate) fn set_capabilities_op(
        &self,
        id: String,
        organizer_triage: bool,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();
        let (summary, persisted, changed_cap) = {
            let mut meta = self.meta_store.write();
            let changed = {
                let Some(entry) = meta.sessions.get_mut(&sid) else {
                    return Err(CoordinatorErr::not_found());
                };
                let changed = entry.organizer_triage != organizer_triage;
                entry.organizer_triage = organizer_triage;
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
                changed
            };
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            (summary, meta.to_persisted_meta_file(), changed)
        };
        self.persist_meta_snapshot(&persisted);
        if changed_cap {
            let mgr = self.acp_manager();
            tokio::spawn(async move {
                mgr.close_idle_session(&id).await;
            });
        }
        Ok(summary)
    }

    pub(crate) async fn load_saved_session_op(
        &self,
        acp_session_id: &str,
        cwd: &str,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let trimmed_acp = acp_session_id.trim();
        if trimmed_acp.is_empty() {
            return Err(CoordinatorErr::json(
                StatusCode::BAD_REQUEST,
                "acp_session_id must not be empty",
            ));
        }
        let canon_cwd = if cwd.trim().is_empty() {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .unwrap_or_else(std::env::temp_dir)
        } else {
            match fs::canonicalize(cwd) {
                Ok(p) if p.is_dir() => p,
                _ => {
                    return Err(CoordinatorErr::json(
                        StatusCode::BAD_REQUEST,
                        "cwd must be an existing directory",
                    ));
                }
            }
        };
        if let Some(existing_summary) = {
            let meta = self.meta_store.read();
            meta.resolve_session_id(trimmed_acp)
                .and_then(|sid| meta.to_summary_lite(&sid))
        } {
            return Ok(existing_summary);
        }
        let sid = {
            let mut meta = self.meta_store.write();
            SessionId::from(meta.alloc_id("sess"))
        };
        let t_arc = match self.transcript_store.get_or_load(&sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let _t_guard = t_arc.lock().await;
        let final_cwd = canon_cwd.display().to_string();
        let (summary, persisted) = {
            let mut meta = self.meta_store.write();
            if let Some(existing_sid) = meta.resolve_session_id(trimmed_acp)
                && let Some(existing_summary) = meta.to_summary_lite(&existing_sid)
            {
                return Ok(existing_summary);
            }
            let slot_number = meta.alloc_first_free_slot();
            let now = now_ms();
            let repo_group = canon_cwd
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("default")
                .to_string();
            let model = meta.resolve_model("gemini-pro-orchestrator");
            let entry = SessionMetaEntry {
                id: sid.clone(),
                rev: 1,
                title: format!("Saved {trimmed_acp}"),
                repo_group,
                cwd: final_cwd,
                lifecycle: LifecycleState::Active {
                    slot_number,
                    parked: false,
                },
                phase: SessionPhase::Idle,
                triage: TriageMeta {
                    rev: 1,
                    updated_at_ms: now,
                    ..Default::default()
                },
                started_work_at_ms: None,
                updated_at_ms: now,
                touched: true,
                model_id: model.id,
                model_name: model.name.clone(),
                desired_effort: EffortLevel::Medium,
                effective_effort: EffortLevel::Medium,
                mode: PermissionMode::Default,
                provider: ProviderKind::AntigravityAcp,
                provider_slug: Some("antigravity".into()),
                acp_session_id: Some(trimmed_acp.to_string()),
                btw_tabs: vec![BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name: model.name,
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                    conversation_id: None,
                }],
                active_btw_tab: Some("btw-1".into()),
                ..Default::default()
            };
            let summary = entry.to_summary_lite(&meta.toast_engine);
            meta.insert_session(entry);
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            (summary, meta.to_persisted_meta_file())
        };
        drop(_t_guard);
        self.persist_meta_snapshot(&persisted);
        Ok(summary)
    }

    pub(crate) async fn open_web_chat_op(
        &self,
        req: OpenWebChatRequest,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let resolved_cwd = if req.cwd.trim().is_empty() {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .unwrap_or_else(std::env::temp_dir)
                .display()
                .to_string()
        } else {
            match fs::canonicalize(&req.cwd) {
                Ok(p) if p.is_dir() => p.display().to_string(),
                _ => {
                    return Err(CoordinatorErr::json(
                        StatusCode::BAD_REQUEST,
                        "cwd must be an existing directory",
                    ));
                }
            }
        };
        let cfg = self.meta_store.read().runtime_config.gemini_web.clone();
        let (title, msgs) = fetch_web_chat_messages(&cfg, &req.cid)
            .await
            .unwrap_or_else(|_| (req.cid.clone(), Vec::new()));

        let existing_sid = {
            let found = self.coordinator.with_chat_bindings(|bindings| {
                bindings
                    .iter()
                    .find(|(_, b)| b.active_cid.as_deref() == Some(req.cid.as_str()))
                    .map(|(k, _)| SessionId::from(k.as_str()))
            });
            found.filter(|sid| self.meta_store.read().sessions.contains_key(sid))
        };

        let target_sid = match existing_sid {
            Some(sid) => sid,
            None => {
                let mut meta = self.meta_store.write();
                SessionId::from(meta.alloc_id("sess"))
            }
        };

        let t_arc = match self.transcript_store.get_or_load(&target_sid).await {
            Ok(a) => a,
            Err(e) => {
                return Err(CoordinatorErr::json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                ));
            }
        };
        let mut t_guard = t_arc.lock().await;
        let cur_len = t_guard.messages.len();
        let new_msgs: Vec<ChatMessage> = if msgs.len() > cur_len {
            msgs[cur_len..].to_vec()
        } else {
            Vec::new()
        };

        let (summary, persisted, bindings_opt) = {
            let mut meta = self.meta_store.write();
            let now = now_ms();
            let mut bindings_opt = None;

            let summary = if meta.sessions.contains_key(&target_sid) {
                if !new_msgs.is_empty()
                    && let Some(entry) = meta.sessions.get_mut(&target_sid)
                {
                    entry.message_count = cur_len + new_msgs.len();
                    entry.updated_at_ms = now;
                    entry.rev = entry.rev.saturating_add(1);
                    entry.last_message_preview = new_msgs
                        .iter()
                        .rev()
                        .find(|m| !m.text.is_empty())
                        .map(|m| m.text.clone())
                        .or_else(|| entry.last_message_preview.clone());
                }
                let s = meta.to_summary_lite(&target_sid).unwrap();
                meta.emit(HubPayload::SessionUpsert { session: s.clone() });
                s
            } else {
                let slot_number = meta.alloc_first_free_slot();
                let repo_group = Path::new(&resolved_cwd)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("web")
                    .to_string();
                let last_preview = msgs
                    .iter()
                    .rev()
                    .find(|m| !m.text.is_empty())
                    .map(|m| m.text.clone());
                let entry = SessionMetaEntry {
                    id: target_sid.clone(),
                    rev: 1,
                    title,
                    repo_group,
                    cwd: resolved_cwd,
                    lifecycle: LifecycleState::Active {
                        slot_number,
                        parked: false,
                    },
                    phase: SessionPhase::Idle,
                    triage: TriageMeta {
                        rev: 1,
                        updated_at_ms: now,
                        ..Default::default()
                    },
                    started_work_at_ms: None,
                    updated_at_ms: now,
                    message_count: msgs.len(),
                    touched: true,
                    model_id: "carbon:tasks".into(),
                    model_name: "Carbon Tasks".into(),
                    desired_effort: EffortLevel::Medium,
                    effective_effort: EffortLevel::Medium,
                    mode: PermissionMode::Default,
                    last_message_preview: last_preview,
                    provider: ProviderKind::GeminiWebTasks,
                    provider_slug: Some("gemini-web".into()),
                    btw_tabs: vec![BtwTab {
                        id: "btw-1".into(),
                        index: 1,
                        model_name: "Carbon Tasks".into(),
                        messages: Vec::new(),
                        working: false,
                        queued_prompts: Vec::new(),
                        conversation_id: None,
                    }],
                    active_btw_tab: Some("btw-1".into()),
                    ..Default::default()
                };
                let s = entry.to_summary_lite(&meta.toast_engine);
                meta.insert_session(entry);
                meta.emit(HubPayload::SessionUpsert { session: s.clone() });
                bindings_opt = Some(self.coordinator.with_chat_bindings_mut(|bindings| {
                    bindings.insert(
                        target_sid.0.clone(),
                        GwChatBinding {
                            session_id: target_sid.0.clone(),
                            gw_session_id: format!("gw-{}", target_sid.0),
                            active_cid: Some(req.cid),
                            last_request_id: None,
                            synced_message_count: msgs.len(),
                            account: None,
                        },
                    );
                    bindings.clone()
                }));
                s
            };
            meta.mark_dirty(true);
            (summary, meta.to_persisted_meta_file(), bindings_opt)
        };

        for m in &new_msgs {
            t_guard.fold_message(m.clone());
        }
        drop(t_guard);

        if !new_msgs.is_empty() {
            let _ = self
                .transcript_store
                .append_messages(&target_sid, &new_msgs)
                .await;
        }
        if let Some(bindings) = bindings_opt {
            let _ = save_chat_bindings_0600(&self.state_dir, &bindings);
        }
        self.persist_meta_snapshot(&persisted);
        Ok(summary)
    }
}
