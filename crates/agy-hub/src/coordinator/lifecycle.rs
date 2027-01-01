use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agy_core::model_catalog::{clamp_effort, is_non_reasoning_orchestrator_id};
use agy_core::security::validate_worktree_slug;
use agy_protocol::session::{
    BtwTab, ChatMessage, EffortLevel, GitSummary, LifecycleState, MarginPreview, MarginSummary,
    MessageRole, PermissionMode, ProviderKind, SessionDetailEnvelope, SessionId, SessionPhase,
    SessionSummaryLite, ToastRecord, ToastSeverity,
};
use agy_protocol::triage::{TriageActor, TriageMeta};
use agy_protocol::wire::{CreateSessionRequest, HubPayload, OpenWebChatRequest};
use http::StatusCode;

use crate::coordinator::{
    CoordinatorErr, abort_session_runtime, cleanup_session_dialogs_and_elicitations,
};
use crate::domain::triage::TriageDag;
use crate::providers::acp::{
    configure_child_safety, kill_process_group, resolve_agy_agent_command,
};
use crate::providers::acp_worker::LoadedAcpSessionSnapshot;
use crate::providers::btw_runner::spawn_clean_btw_conversation;
use crate::providers::gemini_web::{
    GwChatBinding, coalesce_consecutive_assistant_messages, fetch_web_chat_messages_for_account,
};
use crate::store::meta_store::SessionMetaEntry;
use crate::store::transcript_store::{
    TranscriptPageError, TurnCheckpoint, is_valid_session_filename,
};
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

fn backfill_missing_git_metadata(entry_git: &mut GitSummary, candidate: &GitSummary) -> bool {
    if entry_git.worktree_name.is_some() || entry_git.primary_repo_path.is_some() {
        return false;
    }
    let mut changed = false;
    if entry_git.primary_repo_path != candidate.primary_repo_path {
        entry_git.primary_repo_path = candidate.primary_repo_path.clone();
        changed = true;
    }
    if entry_git.worktree_name != candidate.worktree_name {
        entry_git.worktree_name = candidate.worktree_name.clone();
        changed = true;
    }
    if entry_git.worktree_path.is_none() && candidate.worktree_path.is_some() {
        entry_git.worktree_path = candidate.worktree_path.clone();
        changed = true;
    }
    if candidate.branch.is_some() && entry_git.branch != candidate.branch {
        entry_git.branch = candidate.branch.clone();
        changed = true;
    }
    changed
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

        if let Some(ref prompt_req) = req.initial_prompt {
            if req.parent_id.is_some() {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "cannot combine parent_id with initial_prompt",
                ));
            }
            if prompt_req.text.trim().is_empty() && prompt_req.attachments.is_empty() {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "prompt cannot be empty",
                ));
            }
            if prompt_req.attachments.len() > 4 {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "too many attachments (max 4)",
                ));
            }
            let total_att_bytes: usize = prompt_req
                .attachments
                .iter()
                .map(|a| a.base64_data.len())
                .sum();
            if total_att_bytes > 14_000_000 {
                return Err(CoordinatorErr::json(
                    StatusCode::BAD_REQUEST,
                    "attachments exceed 14MB limit",
                ));
            }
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
            if req.initial_prompt.is_some() {
                let target_id = req
                    .model_id
                    .clone()
                    .or_else(|| meta.models.first().map(|m| m.id.clone()))
                    .unwrap_or_else(|| crate::store::meta_store::default_fallback_model().id);
                let model = meta.resolve_model(&target_id);
                if model.provider == ProviderKind::External {
                    return Err(CoordinatorErr::Json(
                        StatusCode::BAD_REQUEST,
                        serde_json::json!({
                            "error": "external_provider_unsupported",
                            "provider": model.provider_slug(),
                        }),
                    ));
                }
                if let Some(ref gk) = model.quota_group_key
                    && let Some((0, _)) = agy_core::quota::primary_remaining_pct(&meta.quota, gk)
                {
                    return Err(CoordinatorErr::json(
                        StatusCode::CONFLICT,
                        "quota_exhausted",
                    ));
                }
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

        let git_seed = GitSummary {
            branch: req.auto_worktree_slug.clone(),
            is_auto_worktree: req.auto_worktree_slug.is_some(),
            worktree_path,
            worktree_name: req.auto_worktree_slug.clone(),
            ..Default::default()
        };
        let resolved_git =
            agy_protocol::git::git_summary_for_cwd(Path::new(&final_cwd), Some(&git_seed));

        let initial_prompt = req.initial_prompt;
        let pre_tree_opt = if initial_prompt.is_some() {
            Some(self.snapshot_store.capture_tree(Path::new(&final_cwd)).await)
        } else {
            None
        };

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
        let mut child_t_guard = child_t_arc.lock_owned().await;

        let req_desired_effort = req.desired_effort;
        let req_mode = req.mode;

        if let Some(prompt_req) = initial_prompt {
            let entry = {
                let meta = self.meta_store.read();
                let model_id = req.model_id.unwrap_or_else(|| {
                    meta.models
                        .first()
                        .map(|m| m.id.clone())
                        .unwrap_or_else(|| crate::store::meta_store::default_fallback_model().id)
                });
                let model = meta.resolve_model(&model_id);
                let now = now_ms();
                let repo_group = Path::new(&final_cwd)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("default")
                    .to_string();
                let next_mode = req_mode.unwrap_or(PermissionMode::Default);
                let (desired_effort, effective_effort) =
                    if is_non_reasoning_orchestrator_id(&model.id) || !model.has_reasoning() {
                        (EffortLevel::Medium, EffortLevel::Medium)
                    } else {
                        let desired = req_desired_effort.unwrap_or(EffortLevel::Medium);
                        let effective = clamp_effort(desired, &model.supported_efforts);
                        (desired, effective)
                    };
                let model_provider_slug = model.provider_slug().to_string();
                SessionMetaEntry {
                    id: child_id.clone(),
                    rev: 1,
                    title: req.title.unwrap_or_else(|| "(empty session)".to_string()),
                    repo_group,
                    cwd: final_cwd,
                    parent_id: None,
                    lifecycle: LifecycleState::Active {
                        slot_number: None,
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
                    accumulated_work_ms: 0,
                    live_turn_output_tokens: None,
                    updated_at_ms: now,
                    message_count: 0,
                    touched: false,
                    last_completed_turn_seq: 0,
                    last_read_seq: 0,
                    model_id: model.id,
                    model_name: model.name.clone(),
                    desired_effort,
                    effective_effort,
                    mode: next_mode,
                    model_locked_by: None,
                    queued_switch: None,
                    context_tokens: 0,
                    max_context_tokens: 350_000,
                    compacted_through_msg_id: None,
                    git: resolved_git.clone(),
                    margin_preview: MarginPreview::default(),
                    last_message_preview: None,
                    provider: model.provider,
                    provider_slug: Some(model_provider_slug),
                    acp_session_id: None,
                    bg_tasks: Vec::new(),
                    queued_prompts: Vec::new(),
                    post_compact_stale: false,
                    gw_status: None,
                    busy_step: None,
                    reverted_turn_count: 0,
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
                    quota_wait: None,
                    poteto_mode: req.poteto_mode,
                }
            };
            match self
                .send_prompt_locked(
                    child_id.0.clone(),
                    prompt_req,
                    pre_tree_opt.flatten(),
                    child_t_guard,
                    Some(entry),
                )
                .await
            {
                Ok((updated_summary, _)) => return Ok(updated_summary),
                Err(err) => {
                    let _ = self
                        .transcript_store
                        .remove_session_transcript(&child_id)
                        .await;
                    if let Some((dest, branch)) = created_worktree.take() {
                        cleanup_auto_worktree(&canon_cwd, &dest, &branch).await;
                    }
                    return Err(err);
                }
            }
        }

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
                        entry.poteto_mode,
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

            let (title, message_count, touched, desired_effort, effective_effort, mode, poteto_mode) =
                match parent_meta {
                    Some((ptitle, _, de, ee, md, pm)) => {
                        let count = parent_msgs.len();
                        let is_touched = !parent_msgs.is_empty();
                        let t = req.title.unwrap_or_else(|| format!("{ptitle} (fork)"));
                        (t, count, is_touched, de, ee, md, pm || req.poteto_mode)
                    }
                    None => {
                        let next_mode = req_mode.unwrap_or(PermissionMode::Default);
                        let (de, ee) = if is_non_reasoning_orchestrator_id(&model.id)
                            || !model.has_reasoning()
                        {
                            (EffortLevel::Medium, EffortLevel::Medium)
                        } else {
                            let desired = req_desired_effort.unwrap_or(EffortLevel::Medium);
                            let effective = clamp_effort(desired, &model.supported_efforts);
                            (desired, effective)
                        };
                        (
                            req.title.unwrap_or_else(|| "(empty session)".to_string()),
                            0,
                            false,
                            de,
                            ee,
                            next_mode,
                            req.poteto_mode,
                        )
                    }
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
                accumulated_work_ms: 0,
                live_turn_output_tokens: None,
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
                git: resolved_git,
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
                reverted_turn_count: 0,
                compacted_through_msg_id: None,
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
                quota_wait: None,
                poteto_mode,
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
        let synced_margin = self.sync_session_margin_from_disk(&sid, false);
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
        let Some((hub_epoch, snapshot_seq, mut summary, btw_tabs, active_btw_tab, acp_sid)) =
            meta_cut
        else {
            drop(t_guard);
            self.transcript_store.evict_cached(&sid);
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
        let reverted_prompts = t_guard.reverted_prompt_summaries();
        let compacted_through_msg_id = t_guard.effective_compacted_through_msg_id();
        drop(t_guard);

        let full_margin =
            synced_margin.unwrap_or_else(|| self.load_margin_for_session(acp_sid.as_deref()));
        if summary.compacted_through_msg_id.is_none() {
            summary.compacted_through_msg_id = compacted_through_msg_id.clone();
        }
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
            reverted_prompts,
            compacted_through_msg_id,
        };
        Ok((envelope, cursor))
    }

    pub(crate) fn refresh_session_margin_op(
        &self,
        id: &str,
    ) -> Result<MarginSummary, CoordinatorErr> {
        let sid = SessionId::from(id);
        if !self.meta_store.read().sessions.contains_key(&sid) {
            return Err(CoordinatorErr::not_found());
        }
        Ok(self
            .sync_session_margin_from_disk(&sid, false)
            .unwrap_or_default())
    }

    pub(crate) async fn delete_session_op(
        &self,
        id: String,
        expected_rev: Option<u64>,
        only_if_empty: bool,
    ) -> Result<(), CoordinatorErr> {
        let sid = SessionId::from(id.as_str());
        let now = now_ms();

        let (
            acp_sid,
            child_pid,
            btw_pids,
            btw_cids,
            gw_cancel_tx,
            persisted,
            inbox,
            should_trash,
            persisted_entry,
            acp_is_shared,
        ) = {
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
                && !(entry.message_count == 0
                    && !entry.touched
                    && entry.phase == SessionPhase::Idle
                    && entry.quota_wait.is_none())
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

            let should_trash = !only_if_empty && (entry.message_count > 0 || entry.touched);
            let persisted_entry = entry.to_persisted();
            let acp_is_shared = acp_sid.as_ref().is_some_and(|cid| {
                meta.sessions
                    .values()
                    .any(|o| o.id != sid && o.acp_session_id.as_deref() == Some(cid.as_str()))
            });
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
                inbox,
                should_trash,
                persisted_entry,
                acp_is_shared,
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
        if !should_trash
            && !btw_cids.is_empty()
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
        let removed_gw_binding = self
            .coordinator
            .with_chat_bindings_mut(|bindings| bindings.remove(&id));
        if removed_gw_binding.is_some() {
            let _ = self.save_gw_bindings();
        }
        self.persist_inbox_snapshot(&inbox);
        self.persist_meta_snapshot(&persisted);
        self.acp_manager().close_session(&id).await;
        if should_trash {
            self.transcript_store.evict_locked(&sid).await;
            let trash_cid = (!acp_is_shared).then_some(acp_sid.as_deref()).flatten();
            match self
                .trash_store
                .trash_session(persisted_entry.clone(), removed_gw_binding, trash_cid, now)
                .await
            {
                Ok(_) => {
                    let toast_now = now_ms();
                    let undo_inbox = {
                        let mut meta = self.meta_store.write();
                        let undo_token = meta.alloc_id("undo");
                        let ev = meta.toast_engine.register_undo_delete(
                            &id,
                            &persisted_entry.summary.title,
                            &undo_token,
                            UNDO_ARCHIVE_TTL_MS,
                            toast_now,
                        );
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.toast_engine.inbox()
                    };
                    self.persist_inbox_snapshot(&undo_inbox);
                }
                Err(err) => {
                    eprintln!("warn: failed to move session {id} to trash: {err}");
                    let toast_now = now_ms();
                    let err_inbox = {
                        let mut meta = self.meta_store.write();
                        let tid = meta.alloc_id("tst");
                        let ev = meta.toast_engine.upsert(ToastRecord {
                            id: tid,
                            dedupe_key: Some(format!("trash-err:{id}")),
                            session_id: Some(id.clone()),
                            severity: ToastSeverity::Error,
                            title: "Failed to move session to trash".into(),
                            body: format!("Transcript files were left on disk: {err}"),
                            progress_pct: None,
                            repeat_count: 1,
                            actions: Vec::new(),
                            created_at_ms: toast_now,
                            updated_at_ms: toast_now,
                            expires_at_ms: Some(toast_now + 8_000),
                            resolved: false,
                        });
                        meta.emit(HubPayload::Toast { event: ev });
                        meta.toast_engine.inbox()
                    };
                    self.persist_inbox_snapshot(&err_inbox);
                }
            }
        } else {
            let _ = self.transcript_store.remove_session_transcript(&sid).await;
        }
        Ok(())
    }

    pub(crate) async fn restore_trashed_session_op(
        &self,
        id: &str,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        if !is_valid_session_filename(id) {
            return Err(CoordinatorErr::not_found());
        }
        let sid = SessionId::from(id);
        if self.meta_store.read().sessions.contains_key(&sid) {
            return Err(CoordinatorErr::json(
                StatusCode::CONFLICT,
                "session already active",
            ));
        }
        let trash_store = self.trash_store.clone();
        let sid_for_io = sid.clone();
        let (persisted_meta, gw_binding) =
            tokio::task::spawn_blocking(move || trash_store.restore_session(&sid_for_io))
                .await
                .map_err(|e| CoordinatorErr::json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        CoordinatorErr::not_found()
                    } else {
                        CoordinatorErr::json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                    }
                })?;

        self.transcript_store.evict_cached(&sid);
        let refreshed_git = agy_protocol::git::git_summary_for_cwd(
            Path::new(&persisted_meta.summary.cwd),
            Some(&persisted_meta.summary.git),
        );
        let now = now_ms();
        let (summary, persisted) = {
            let mut meta = self.meta_store.write();
            if let Some(existing) = meta.to_summary_lite(&sid) {
                return Ok(existing);
            }
            let slot_number = meta.alloc_first_free_slot();
            let valid_waiting: std::collections::BTreeSet<SessionId> = persisted_meta
                .summary
                .triage
                .waiting_on
                .iter()
                .filter(|tid| {
                    meta.sessions.get(*tid).is_some_and(|t| {
                        t.lifecycle.is_active()
                            && !matches!(t.phase, SessionPhase::Failed | SessionPhase::Aborted)
                    })
                })
                .cloned()
                .collect();
            let mut entry = SessionMetaEntry::from_persisted(persisted_meta);
            entry.git = refreshed_git;
            if let Some(n) = entry
                .id
                .as_str()
                .strip_prefix("sess-")
                .and_then(|s| s.parse::<u64>().ok())
                && n >= meta.next_id
            {
                meta.next_id = n.saturating_add(1);
            }
            entry.phase = SessionPhase::Idle;
            entry.started_work_at_ms = None;
            entry.busy_step = None;
            entry.active_worker_pid = None;
            entry.queued_prompts.clear();
            entry.bg_tasks.clear();
            for tab in &mut entry.btw_tabs {
                tab.working = false;
                tab.queued_prompts.clear();
            }
            if let Some(ref cid) = entry.acp_session_id
                && meta
                    .acp_to_session
                    .get(cid)
                    .is_some_and(|owner| owner != &entry.id && meta.sessions.contains_key(owner))
            {
                entry.acp_session_id = None;
            }
            if entry.last_completed_turn_seq > meta.seq || entry.last_read_seq > meta.seq {
                if entry.last_completed_turn_seq > entry.last_read_seq {
                    entry.last_read_seq = 0;
                    entry.last_completed_turn_seq = 1;
                    meta.seq = meta.seq.max(1);
                } else {
                    entry.last_read_seq = 0;
                    entry.last_completed_turn_seq = 0;
                }
            }
            entry.lifecycle = LifecycleState::Active {
                slot_number,
                parked: false,
            };
            if entry.triage.waiting_on != valid_waiting {
                entry.triage.waiting_on = valid_waiting;
                entry.triage.rev = entry.triage.rev.saturating_add(1);
                entry.triage.updated_at_ms = now;
            }
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now;
            let summary = entry.to_summary_lite(&meta.toast_engine);
            meta.insert_session(entry);
            meta.mark_dirty(true);
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            meta.idle_notify.notify_waiters();
            let persisted = meta.to_persisted_meta_file();
            (summary, persisted)
        };
        if let Some(binding) = gw_binding {
            self.coordinator.with_chat_bindings_mut(|bindings| {
                bindings.insert(id.to_string(), binding);
            });
            let _ = self.save_gw_bindings();
        }
        self.persist_meta_snapshot(&persisted);
        Ok(summary)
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
        let (summary, child_pid, gw_cancel_tx, was_working, persisted, inbox) = {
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
                entry.quota_wait = None;
                entry.bg_tasks.clear();
                entry.gw_status = None;
                entry.external_run_anchor = None;
                if was_working {
                    entry.phase = SessionPhase::Aborted;
                    entry.started_work_at_ms = None;
                    entry.accumulated_work_ms = 0;
                    entry.live_turn_output_tokens = None;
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
            (summary, child_pid, gw_cancel_tx, was_working, persisted, inbox)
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
        Ok(summary)
    }

    pub(crate) fn unarchive_session_op(
        &self,
        id: &str,
    ) -> Result<SessionSummaryLite, CoordinatorErr> {
        let sid = SessionId::from(id);
        let now = now_ms();
        let (summary, persisted) = {
            let mut meta = self.meta_store.write();
            let Some(summary) = meta.unarchive_session(&sid, now) else {
                return Err(CoordinatorErr::not_found());
            };
            let persisted = meta.to_persisted_meta_file();
            (summary, persisted)
        };
        self.persist_meta_snapshot(&persisted);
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
        requested_title: Option<&str>,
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
        let has_acp = match &self.acp_bin_override {
            Some(p) => !p.as_os_str().is_empty(),
            None => resolve_agy_agent_command().is_some(),
        };

        let existing_sid = self
            .meta_store
            .read()
            .resolve_session_id(trimmed_acp);
        if let Some(ref ex_sid) = existing_sid {
            let needs_hydrate = if has_acp {
                match self.transcript_store.snapshot_messages(ex_sid).await {
                    Ok(msgs) => msgs.is_empty(),
                    Err(_) => false,
                }
            } else {
                false
            };
            if !needs_hydrate {
                let (summary, persisted_opt) = {
                    let mut meta = self.meta_store.write();
                    let was_archived = meta
                        .sessions
                        .get(ex_sid)
                        .is_some_and(|e| e.lifecycle.is_archived());
                    let summary = if was_archived {
                        meta.unarchive_session(ex_sid, now_ms())
                    } else {
                        meta.to_summary_lite(ex_sid)
                    };
                    let persisted = was_archived.then(|| meta.to_persisted_meta_file());
                    (summary, persisted)
                };
                if let Some(persisted) = persisted_opt {
                    self.persist_meta_snapshot(&persisted);
                }
                if let Some(summary) = summary {
                    return Ok(summary);
                }
            }
        }

        let snapshot = if has_acp {
            match self
                .acp_manager()
                .load_saved_session_snapshot(trimmed_acp, &canon_cwd)
                .await
            {
                Ok(snap) => snap,
                Err(err) => {
                    return Err(CoordinatorErr::json(StatusCode::BAD_GATEWAY, err));
                }
            }
        } else {
            LoadedAcpSessionSnapshot::default()
        };

        let imported_title = snapshot
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| {
                requested_title
                    .map(str::trim)
                    .filter(|t| !t.is_empty() && *t != trimmed_acp)
                    .map(str::to_string)
            })
            .or_else(|| {
                snapshot
                    .messages
                    .iter()
                    .find(|m| m.role == MessageRole::User && !m.text.trim().is_empty())
                    .and_then(|m| {
                        m.text
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .map(|l| l.chars().take(48).collect::<String>())
                    })
            });
        let imported_checkpoints: Vec<TurnCheckpoint> = snapshot
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| TurnCheckpoint {
                user_message_id: m.id.clone(),
                raw_text: m.text.clone(),
                attachments: Vec::new(),
                pre_tree: None,
            })
            .collect();
        let imported_last_preview = snapshot
            .messages
            .iter()
            .rev()
            .find(|m| !m.text.trim().is_empty())
            .map(|m| m.text.clone());

        let target_sid = match existing_sid {
            Some(ex_sid) if self.meta_store.read().sessions.contains_key(&ex_sid) => ex_sid,
            _ => {
                let mut meta = self.meta_store.write();
                meta.resolve_session_id(trimmed_acp)
                    .unwrap_or_else(|| SessionId::from(meta.alloc_id("sess")))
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
        let already_exists = self.meta_store.read().sessions.contains_key(&target_sid);
        if already_exists && !t_guard.messages.is_empty() {
            let existing_summary = self.meta_store.read().to_summary_lite(&target_sid);
            if let Some(summary) = existing_summary {
                drop(t_guard);
                return Ok(summary);
            }
        }

        let imported_msgs = snapshot.messages.clone();
        if already_exists && imported_msgs.is_empty() {
            let (summary, persisted_opt) = {
                let mut meta = self.meta_store.write();
                let was_archived = meta
                    .sessions
                    .get(&target_sid)
                    .is_some_and(|e| e.lifecycle.is_archived());
                let summary = if was_archived {
                    meta.unarchive_session(&target_sid, now_ms())
                } else {
                    meta.to_summary_lite(&target_sid)
                };
                let persisted = was_archived.then(|| meta.to_persisted_meta_file());
                (summary, persisted)
            };
            drop(t_guard);
            if let Some(persisted) = persisted_opt {
                self.persist_meta_snapshot(&persisted);
            }
            if let Some(summary) = summary {
                return Ok(summary);
            }
            return Err(CoordinatorErr::not_found());
        }

        let imported_len = imported_msgs.len();
        t_guard.replace_messages(imported_msgs.clone());
        t_guard.checkpoints = imported_checkpoints;
        t_guard.reverted_turns.clear();
        t_guard.needs_backend_branch = false;
        t_guard.needs_fallback_context = false;
        t_guard.acp_expected_user_turns = None;
        t_guard.acp_epoch_msg_id = None;
        t_guard.compacted_through_msg_id = None;
        if let Err(e) = self
            .transcript_store
            .rewrite_transcript_locked(&target_sid, &mut t_guard)
            .await
        {
            return Err(CoordinatorErr::json(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ));
        }

        let final_cwd = canon_cwd.display().to_string();
        let resolved_git = agy_protocol::git::git_summary_for_cwd(Path::new(&final_cwd), None);
        let existing_cwd = self
            .meta_store
            .read()
            .sessions
            .get(&target_sid)
            .map(|e| e.cwd.clone());
        let existing_backfill_git = existing_cwd
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(|c| agy_protocol::git::git_summary_for_cwd(Path::new(c), None));
        let (summary, persisted, catalog_to_persist, lost_race) = {
            let mut meta = self.meta_store.write();
            if let Some(winner_sid) = meta.resolve_session_id(trimmed_acp)
                && winner_sid != target_sid
                && let Some(winner_summary) = meta.to_summary_lite(&winner_sid)
            {
                (winner_summary, None, None, true)
            } else {
                let now = now_ms();
                let mut catalog_to_persist = None;
                if !snapshot.discovered_models.is_empty() {
                    meta.catalog_slices.antigravity = snapshot.discovered_models;
                    meta.catalog_slices.has_live_acp = true;
                    meta.models = meta
                        .catalog_slices
                        .merge_sorted(&meta.runtime_config.model_effort);
                    let (models, pins) = (meta.models.clone(), meta.pinned_model_ids.clone());
                    meta.emit(HubPayload::CatalogUpdated {
                        models,
                        pinned_model_ids: pins,
                    });
                    catalog_to_persist = Some(meta.catalog_slices.antigravity.clone());
                }

                let resolved_model_id = snapshot
                    .model_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("gemini-pro-orchestrator");
                let model = meta.resolve_model(resolved_model_id);
                let eff = if is_non_reasoning_orchestrator_id(&model.id) {
                    EffortLevel::Medium
                } else {
                    snapshot.effort.unwrap_or(EffortLevel::Medium)
                };
                let mode = snapshot.mode.unwrap_or(PermissionMode::Default);

                let was_archived = meta
                    .sessions
                    .get(&target_sid)
                    .is_some_and(|e| e.lifecycle.is_archived());
                if was_archived {
                    let _ = meta.unarchive_session(&target_sid, now);
                }
                let summary = if let Some(entry) = meta.sessions.get_mut(&target_sid) {
                    if let Some(t) = imported_title.clone() {
                        entry.title = t;
                    }
                    entry.message_count = imported_len;
                    entry.reverted_turn_count = 0;
                    entry.compacted_through_msg_id = None;
                    entry.touched = true;
                    entry.updated_at_ms = now;
                    entry.rev = entry.rev.saturating_add(1);
                    entry.model_id = model.id;
                    entry.model_name = model.name;
                    entry.desired_effort = eff;
                    entry.effective_effort = eff;
                    entry.mode = mode;
                    if let Some(ct) = snapshot.context_tokens {
                        entry.context_tokens = ct;
                    }
                    if let Some(mt) = snapshot.max_context_tokens {
                        entry.max_context_tokens = mt;
                    }
                    if imported_last_preview.is_some() {
                        entry.last_message_preview = imported_last_preview.clone();
                    }
                    if existing_cwd.as_deref() == Some(entry.cwd.as_str())
                        && let Some(ref candidate) = existing_backfill_git
                    {
                        backfill_missing_git_metadata(&mut entry.git, candidate);
                    }
                    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                        let pstack_dir = self.effective_pstack_home(&home);
                        entry.poteto_mode = agy_core::pstack::read_session_poteto_mode_at(
                            &home,
                            &pstack_dir,
                            trimmed_acp,
                        ) == Some(true);
                    }
                    let s = meta.to_summary_lite(&target_sid).unwrap();
                    meta.emit(HubPayload::TranscriptReplaced {
                        session_id: target_sid.0.clone(),
                        messages: imported_msgs,
                        reverted_prompts: Vec::new(),
                        compacted_through_msg_id: None,
                    });
                    meta.emit(HubPayload::SessionUpsert { session: s.clone() });
                    s
                } else {
                    let slot_number = meta.alloc_first_free_slot();
                    let repo_group = canon_cwd
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("default")
                        .to_string();
                    let title = imported_title.unwrap_or_else(|| format!("Saved {trimmed_acp}"));
                    let poteto_mode = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .map(|h| {
                            let pstack_dir = self.effective_pstack_home(&h);
                            agy_core::pstack::read_session_poteto_mode_at(
                                &h,
                                &pstack_dir,
                                trimmed_acp,
                            ) == Some(true)
                        })
                        .unwrap_or(false);
                    let entry = SessionMetaEntry {
                        id: target_sid.clone(),
                        rev: 1,
                        title,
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
                        message_count: imported_len,
                        touched: true,
                        model_id: model.id,
                        model_name: model.name.clone(),
                        desired_effort: eff,
                        effective_effort: eff,
                        mode,
                        context_tokens: snapshot.context_tokens.unwrap_or(0),
                        max_context_tokens: snapshot.max_context_tokens.unwrap_or(350_000),
                        git: resolved_git,
                        last_message_preview: imported_last_preview,
                        provider: ProviderKind::AntigravityAcp,
                        provider_slug: Some("antigravity".into()),
                        acp_session_id: Some(trimmed_acp.to_string()),
                        reverted_turn_count: 0,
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
                        poteto_mode,
                        ..Default::default()
                    };
                    let s = entry.to_summary_lite(&meta.toast_engine);
                    meta.insert_session(entry);
                    meta.emit(HubPayload::SessionUpsert { session: s.clone() });
                    s
                };
                meta.mark_dirty(true);
                (
                    summary,
                    Some(meta.to_persisted_meta_file()),
                    catalog_to_persist,
                    false,
                )
            }
        };
        drop(t_guard);
        if lost_race {
            let _ = self
                .transcript_store
                .remove_session_transcript(&target_sid)
                .await;
            return Ok(summary);
        }
        if let Some(agy_models) = catalog_to_persist {
            self.persist_catalog_snapshot(&agy_models);
        }
        if let Some(persisted) = persisted {
            self.persist_meta_snapshot(&persisted);
        }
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
        let (cfg, req_account, fallback_title) = {
            let meta = self.meta_store.read();
            let matched = meta
                .web_chats
                .iter()
                .find(|w| w.id == req.cid && (req.account.is_none() || w.account == req.account));
            (
                meta.runtime_config.gemini_web.clone(),
                req.account.or_else(|| matched.and_then(|w| w.account)),
                matched
                    .map(|w| w.title.clone())
                    .filter(|t| !t.trim().is_empty()),
            )
        };
        let (raw_title, raw_msgs, resolved_account) =
            fetch_web_chat_messages_for_account(&cfg, &req.cid, req_account)
                .await
                .unwrap_or_else(|_| (String::new(), Vec::new(), req_account));
        let msgs = coalesce_consecutive_assistant_messages(raw_msgs);
        let title = if !raw_title.trim().is_empty() {
            raw_title
        } else {
            fallback_title.unwrap_or_else(|| req.cid.clone())
        };

        let existing_sid = {
            let found = self.coordinator.with_chat_bindings(|bindings| {
                bindings
                    .iter()
                    .find(|(_, b)| {
                        b.active_cid.as_deref() == Some(req.cid.as_str())
                            && match (b.account.as_deref(), resolved_account) {
                                (Some(ba), Some(ra)) => ba == ra.to_string(),
                                _ => true,
                            }
                    })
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
        let mut updated_placeholder: Option<ChatMessage> = None;
        if cur_len > 0
            && let Some(last_local) = t_guard.messages.last()
            && last_local.role == MessageRole::Assistant
            && last_local.text.trim().is_empty()
            && last_local.tool_calls.is_empty()
            && let Some(remote_match) = msgs.get(cur_len.saturating_sub(1))
            && remote_match.role == MessageRole::Assistant
            && !remote_match.text.trim().is_empty()
        {
            let mut merged = last_local.clone();
            merged.text = remote_match.text.clone();
            if let Some(ref rth) = remote_match.thought
                && !rth.trim().is_empty()
            {
                match merged.thought {
                    None => merged.thought = Some(rth.clone()),
                    Some(ref mut lth) if lth.trim().is_empty() => *lth = rth.clone(),
                    Some(ref mut lth)
                        if !rth.starts_with(lth.as_str()) && !rth.starts_with(lth.trim_end()) =>
                    {
                        lth.push_str("\n\n");
                        lth.push_str(rth);
                    }
                    Some(_) => *merged.thought.as_mut().unwrap() = rth.clone(),
                }
            }
            merged.is_recovered = remote_match.is_recovered;
            updated_placeholder = Some(merged);
        }
        let last_local_asst_text = updated_placeholder
            .as_ref()
            .map(|m| m.text.trim().to_string())
            .or_else(|| {
                t_guard
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == MessageRole::Assistant && !m.text.trim().is_empty())
                    .map(|m| m.text.trim().to_string())
            });
        let mut new_msgs: Vec<ChatMessage> = if msgs.len() > cur_len {
            msgs[cur_len..].to_vec()
        } else {
            Vec::new()
        };
        if let Some(first_new) = new_msgs.first()
            && first_new.role == MessageRole::Assistant
            && !first_new.text.trim().is_empty()
            && last_local_asst_text.as_deref() == Some(first_new.text.trim())
        {
            new_msgs.remove(0);
        }
        let mut emitted_msgs: Vec<ChatMessage> = Vec::new();
        if let Some(ref ph) = updated_placeholder {
            emitted_msgs.push(ph.clone());
        }
        emitted_msgs.extend(new_msgs.iter().cloned());
        let resolved_git = agy_protocol::git::git_summary_for_cwd(Path::new(&resolved_cwd), None);
        let existing_cwd = self
            .meta_store
            .read()
            .sessions
            .get(&target_sid)
            .map(|e| e.cwd.clone());
        let existing_backfill_git = existing_cwd
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(|c| agy_protocol::git::git_summary_for_cwd(Path::new(c), None));

        let (summary, persisted, save_bindings) = {
            let mut meta = self.meta_store.write();
            let now = now_ms();
            let existed = meta.sessions.contains_key(&target_sid);
            let save_bindings;

            let summary = if existed {
                if let Some(entry) = meta.sessions.get_mut(&target_sid) {
                    if (entry.title.trim().is_empty() || entry.title == req.cid) && title != req.cid {
                        entry.title = title.clone();
                        entry.rev = entry.rev.saturating_add(1);
                    }
                    if !emitted_msgs.is_empty() {
                        entry.message_count = cur_len + new_msgs.len();
                        entry.updated_at_ms = now;
                        entry.rev = entry.rev.saturating_add(1);
                        entry.last_message_preview = emitted_msgs
                            .iter()
                            .rev()
                            .find(|m| !m.text.is_empty())
                            .map(|m| m.text.clone())
                            .or_else(|| entry.last_message_preview.clone());
                    }
                    if existing_cwd.as_deref() == Some(entry.cwd.as_str())
                        && let Some(ref candidate) = existing_backfill_git
                        && backfill_missing_git_metadata(&mut entry.git, candidate)
                    {
                        entry.rev = entry.rev.saturating_add(1);
                        entry.updated_at_ms = now;
                    }
                }
                for m in &emitted_msgs {
                    meta.emit(HubPayload::MessageAppended {
                        session_id: target_sid.0.clone(),
                        message: m.clone(),
                    });
                }
                save_bindings = self.coordinator.with_chat_bindings_mut(|bindings| {
                    let mut changed = false;
                    if let Some(b) = bindings.get_mut(target_sid.0.as_str()) {
                        let next_synced = cur_len + new_msgs.len();
                        if b.synced_message_count != next_synced {
                            b.synced_message_count = next_synced;
                            changed = true;
                        }
                        if b.account.is_none()
                            && let Some(ra) = resolved_account
                        {
                            b.account = Some(ra.to_string());
                            changed = true;
                        }
                    }
                    changed
                });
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
                    accumulated_work_ms: 0,
                    live_turn_output_tokens: None,
                    updated_at_ms: now,
                    message_count: msgs.len(),
                    touched: true,
                    model_id: "carbon:tasks".into(),
                    model_name: "Carbon Tasks".into(),
                    desired_effort: EffortLevel::Medium,
                    effective_effort: EffortLevel::Medium,
                    mode: PermissionMode::Default,
                    git: resolved_git,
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
                self.coordinator.with_chat_bindings_mut(|bindings| {
                    bindings.insert(
                        target_sid.0.clone(),
                        GwChatBinding {
                            session_id: target_sid.0.clone(),
                            gw_session_id: format!("gw-{}", target_sid.0),
                            active_cid: Some(req.cid),
                            last_request_id: None,
                            synced_message_count: msgs.len(),
                            account: resolved_account.map(|a| a.to_string()),
                        },
                    );
                });
                save_bindings = true;
                s
            };
            meta.mark_dirty(true);
            (summary, meta.to_persisted_meta_file(), save_bindings)
        };

        for m in &emitted_msgs {
            t_guard.fold_message(m.clone());
        }
        drop(t_guard);

        if !emitted_msgs.is_empty() {
            let _ = self
                .transcript_store
                .append_messages(&target_sid, &emitted_msgs)
                .await;
        }
        if save_bindings {
            let _ = self.save_gw_bindings();
        }
        self.persist_meta_snapshot(&persisted);
        Ok(summary)
    }
}
